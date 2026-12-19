//! Limits view (upstream `#limitsPanel`, `renderer/limits/windowsView.js`):
//! a minimal reading of the limits runtime — one row per provider window
//! with its mark, label, used percentage and reset text. The full card
//! layout (accounts, balances, history, account panels) is the Limits UI
//! task's; this file also owns the runtime wiring on `TokenMonitor`.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::provider_label;
use tm_core::limits::display::{WindowTextOptions, window_label, window_text};
use tm_core::limits::util::{now_ms, parse_iso_ms};
use tm_core::limits::{LimitProvider, LimitStatus, LimitWindow, LimitsSummary, RefreshScope};
use tm_limits::service::{LimitsUpdate, SNAPSHOT_FILE};
use tm_limits::{LimitsService, Registry, ServiceOptions};

use crate::app::TokenMonitor;
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::{empty_message, tabular_nums, vendor_fill};
use crate::views::View;

/// The demand owner for the main window's limits surfaces.
const MAIN_DEMAND: &str = "main.limits";

/// Limits state on `TokenMonitor` (`self.limits`).
#[derive(Default)]
pub struct LimitsState {
    /// The latest published snapshot.
    pub summary: LimitsSummary,
    /// Whether the runtime has published at least once this session.
    pub received: bool,
    /// Probes in flight (from runtime events), for the refresh spinner.
    pub probing: usize,
    service: Option<LimitsService>,
    demanded: bool,
    _task: Option<Task<()>>,
}

/// Brand marks that exist under `assets/icons/brands`, by provider id.
fn provider_icon(id: &str) -> &'static str {
    match id {
        "hermes" => "hermes-agent",
        "factory" => "droid",
        "mimo" => "xiaomi",
        "zaiteam" => "zai",
        "claude" | "codex" | "opencode" | "cursor" | "antigravity" | "cline" | "kimi" | "grok" | "copilot" | "zed"
        | "commandcode" | "zai" | "kiro" | "workbuddy" | "qoder" | "deepseek" | "devin" | "minimax" | "mistral"
        | "gemini" | "typesafe" | "openrouter" | "volcengine" | "ollama" | "trae" | "alibaba" | "stepfun"
        | "notion" | "manus" | "hark" | "opendesign" | "thirdparty" => {
            tm_core::limits::catalog::catalog_entry(id).map(|e| e.id).unwrap_or("token-monitor")
        }
        _ => "token-monitor",
    }
}

/// The client id whose bar colour a provider uses.
fn provider_fill_id(id: &str) -> &str {
    match id {
        "factory" => "droid",
        "zaiteam" => "zai",
        other => other,
    }
}

/// `limitDurationText`: "4h 26m", coarse on purpose.
fn duration_text(ms: i64) -> String {
    let total = ((ms.max(0) as f64) / 60_000.0).round() as i64;
    let (days, hours, minutes) = (total / 1440, (total % 1440) / 60, total % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        "<1m".into()
    }
}

/// `limitBoundaryText`: when the window turns over (or expires).
fn boundary_text(window: &LimitWindow, now: i64) -> String {
    let Some(at) = window.resets_at.as_deref().and_then(parse_iso_ms) else {
        return window.reset_description.clone();
    };
    let remaining = at - now;
    // `limitResetRemainingMs`: a minute of grace reads as "now".
    let diff = if remaining > 0 {
        remaining
    } else if remaining >= -60_000 {
        0
    } else {
        return window.reset_description.clone();
    };
    let mixed = window.boundary_kind.as_deref() == Some("mixed");
    let prefix = match window.boundary_kind.as_deref() {
        Some("expiry") => "Expires",
        Some("mixed") => "Changes in",
        _ => "Reset",
    };
    if diff == 0 {
        return if mixed { "Changes now".into() } else { format!("{prefix} now") };
    }
    format!("{prefix} {}", duration_text(diff))
}

/// The used share a meter shows, 0–100.
fn used_percent(window: &LimitWindow) -> Option<f64> {
    window
        .used_percent
        .or_else(|| window.remaining_percent.map(|r| 100.0 - r))
        .or_else(|| match (window.used, window.limit) {
            (Some(u), Some(l)) if l > 0.0 => Some(u / l * 100.0),
            _ => None,
        })
        .map(|p| p.clamp(0.0, 100.0))
}

/// `limitProviderStatusLabel` (generic part).
fn status_label(status: LimitStatus) -> &'static str {
    match status {
        LimitStatus::Ok => "Live",
        LimitStatus::Disabled => "Disabled",
        LimitStatus::Unauthorized => "Sign in again",
        LimitStatus::RateLimited => "Limited",
        LimitStatus::SourceRateLimited => "Usage API limited",
        LimitStatus::Unavailable => "Unavailable",
        LimitStatus::NotConfigured => "Not set up",
        LimitStatus::Error => "Error",
    }
}

impl TokenMonitor {
    /// Start the limits runtime on its background thread (not in demo
    /// mode). Snapshots arrive on `self.limits.summary`; probing only runs
    /// while a limits surface is visible (see [`Self::sync_limits_demand`]).
    pub(crate) fn start_limits(&mut self, cx: &mut Context<Self>) {
        if crate::app::demo_mode_requested() {
            return;
        }
        let registry = std::sync::Arc::new(Registry::builtin());
        let service = LimitsService::start(ServiceOptions {
            registry,
            config: self.settings.limits_config(),
            env: tm_limits::process_env(),
            resolver: None,
            on_slot_resolved: None,
            snapshot_path: crate::settings::shared_data_dir().map(|d| d.join(SNAPSHOT_FILE)),
            initial_demand: Vec::new(),
        });
        let updates = service.updates();
        self.limits.service = Some(service);
        self.limits.demanded = false;
        self.limits._task = Some(cx.spawn(async move |this, cx| {
            while let Ok(update) = updates.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        match update {
                            LimitsUpdate::Snapshot(summary) => {
                                this.limits.summary = summary;
                                this.limits.received = true;
                            }
                            LimitsUpdate::Event(event) => {
                                use tm_limits::runtime::RuntimeEvent;
                                match event {
                                    RuntimeEvent::ProbeStart { probes, .. }
                                    | RuntimeEvent::ProbeFinish { probes, .. } => {
                                        this.limits.probing = probes.len();
                                    }
                                    RuntimeEvent::RetryScheduled { .. } => return,
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    /// `syncPluginLimitsDemand`: limits are demanded while the Limits view
    /// or Home's limits module is on screen and Settings is closed.
    pub(crate) fn sync_limits_demand(&mut self) {
        let home =
            self.view == View::Home && !self.settings.hidden_home_modules.split(',').any(|m| m.trim() == "limits");
        let wants = (self.view == View::Limits || home) && !self.settings_open;
        if wants == self.limits.demanded {
            return;
        }
        self.limits.demanded = wants;
        if let Some(service) = &self.limits.service {
            service.demand(MAIN_DEMAND, wants);
        }
    }

    /// Manual refresh of every provider (the refresh button).
    pub(crate) fn refresh_limits(&mut self) {
        if let Some(service) = &self.limits.service {
            service.refresh(RefreshScope::default(), "manual");
        }
    }

    /// `#limitsPanel`.
    pub(crate) fn render_limits(&mut self, _cx: &mut Context<Self>) -> AnyElement {
        let summary = &self.limits.summary;
        if !self.settings.limits_enabled || self.settings.limit_providers.as_ref().is_some_and(|list| list.is_empty()) {
            return empty_message(t("settings.views.limitsUnavailable"));
        }
        let now = now_ms();
        let rows: Vec<AnyElement> =
            summary.providers.iter().enumerate().flat_map(|(i, p)| self.render_limit_provider(i, p, now)).collect();
        if rows.is_empty() {
            return empty_message(t("home.noLimits"));
        }
        div()
            .id("limits-panel")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .pr(px(2.))
            .children(rows)
            .into_any_element()
    }

    /// One provider account: a row per window, or a status row.
    fn render_limit_provider(&self, index: usize, provider: &LimitProvider, now: i64) -> Vec<AnyElement> {
        let id = provider.provider.as_str();
        let mut name = provider_label(id).to_string();
        let account = [&provider.account_name, &provider.account_email, &provider.account_label]
            .into_iter()
            .find(|s| !s.is_empty());
        if let Some(account) = account {
            name = format!("{name} · {account}");
        }
        let fill = vendor_fill(provider_fill_id(id));
        let icon = brand_icon(provider_icon(id));
        let options = WindowTextOptions::default();
        if provider.windows.is_empty() {
            return vec![limit_row(
                SharedString::from(format!("limit-row-{index}")),
                icon,
                self.settings.show_tool_icons,
                fill,
                name,
                status_label(provider.status).to_string(),
                None,
                String::new(),
                String::new(),
            )];
        }
        provider
            .windows
            .iter()
            .enumerate()
            .map(|(w, window)| {
                let label = format!("{name} · {}", window_label(id, window, ""));
                let text = window_text(provider, window, &options);
                let percent = used_percent(window);
                let value = text
                    .value
                    .clone()
                    .unwrap_or_else(|| percent.map(|p| format!("{}%", p.round() as i64)).unwrap_or_else(|| "—".into()));
                let stale = (provider.status != LimitStatus::Ok).then(|| status_label(provider.status).to_string());
                limit_row(
                    SharedString::from(format!("limit-row-{index}-{w}")),
                    icon.clone(),
                    self.settings.show_tool_icons,
                    fill,
                    label,
                    value,
                    window.show_meter.then_some(percent.unwrap_or(0.0)),
                    boundary_text(window, now),
                    stale
                        .map(|s| if text.detail.is_empty() { s.clone() } else { format!("{} · {s}", text.detail) })
                        .unwrap_or(text.detail),
                )
            })
            .collect()
    }

    /// Footer control on the Limits view: refresh every provider now.
    pub(crate) fn limits_footer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let busy = self.limits.probing > 0;
        Some(
            // `.refresh-button`
            div()
                .id("limits-refresh-button")
                .test_support()
                .w(px(34.))
                .h(px(30.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .border_1()
                .rounded(px(7.))
                .cursor_pointer()
                .border_color(theme::line())
                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.refresh_limits();
                    cx.notify();
                }))
                .child(
                    svg()
                        .path(ui_icon("actions", if busy { "spinner" } else { "refresh" }))
                        .size(px(14.))
                        .text_color(theme::muted()),
                )
                .into_any_element(),
        )
    }
}

/// `.limit-row` with one `.limit-window`: name and value, meter, reset line.
#[allow(clippy::too_many_arguments)]
fn limit_row(
    id: SharedString,
    icon: SharedString,
    show_icon: bool,
    fill: Rgba,
    label: String,
    value: String,
    meter: Option<f64>,
    reset: String,
    detail: String,
) -> AnyElement {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(5.))
        .pb(px(13.))
        .border_b_1()
        .border_color(theme::row_divider())
        .child(
            // `.limit-head` / `.limit-name`
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .text_size(theme::ts(12.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .text_color(theme::text())
                        .child(if show_icon {
                            svg().path(icon).size(px(12.)).flex_none().text_color(theme::text()).into_any_element()
                        } else {
                            div().size(px(8.)).flex_none().rounded_full().bg(fill).into_any_element()
                        })
                        .child(div().min_w_0().truncate().child(label)),
                )
                .child(div().flex_none().text_color(theme::text()).font_features(tabular_nums()).child(value)),
        )
        .when_some(meter, |el, percent| {
            // `.limit-meter` / `.limit-meter-fill`
            el.child(
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(alpha(theme::sunken_rgb(), 0.44))
                    .child(div().h_full().w(relative((percent / 100.0) as f32)).rounded(px(3.)).bg(fill)),
            )
        })
        .when(!reset.is_empty() || !detail.is_empty(), |el| {
            // `.limit-reset` (`.limit-reset-split` with a detail)
            el.child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(8.))
                    .min_h(px(11.))
                    .text_size(theme::ts(9.))
                    .text_color(theme::readable_muted())
                    .child(div().min_w_0().truncate().child(reset))
                    .child(div().flex_none().child(detail)),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob exports its own `test` attribute.
    use super::{LimitWindow, boundary_text, duration_text, parse_iso_ms, used_percent};

    #[test]
    fn durations_and_boundaries_follow_upstream() {
        assert_eq!(duration_text(4 * 3_600_000 + 26 * 60_000), "4h 26m");
        assert_eq!(duration_text(3 * 86_400_000 + 5 * 3_600_000), "3d 5h");
        assert_eq!(duration_text(20_000), "<1m");
        let mut w = LimitWindow::new(tm_core::limits::WindowKind::Session);
        w.resets_at = Some("2026-01-01T05:00:00.000Z".into());
        let now = parse_iso_ms("2026-01-01T00:30:00.000Z").unwrap();
        assert_eq!(boundary_text(&w, now), "Reset 4h 30m");
        w.boundary_kind = Some("expiry".into());
        assert_eq!(boundary_text(&w, now), "Expires 4h 30m");
        let late = parse_iso_ms("2026-01-01T05:00:30.000Z").unwrap();
        w.boundary_kind = Some("mixed".into());
        assert_eq!(boundary_text(&w, late), "Changes now");
        w.remaining_percent = Some(25.0);
        assert_eq!(used_percent(&w), Some(75.0));
    }
}
