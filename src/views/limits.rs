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
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::{empty_message, tabular_nums, vendor_fill};
use crate::views::View;

/// The quota history card (`src/views/limits_history.rs`).
#[path = "limits_history.rs"]
pub(crate) mod history;
use history::{HistoryHooks, HistoryState};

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
    /// The quota history card and store.
    pub(crate) history: HistoryState,
}

/// Brand marks that exist under `assets/icons/brands`, by provider id.
pub(crate) fn provider_icon(id: &str) -> &'static str {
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

/// A provider's colour (the history card's accent).
pub(crate) fn provider_color(id: &str) -> Rgba {
    vendor_fill(provider_fill_id(id))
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
pub(crate) fn duration_text(ms: i64) -> String {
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

/// `limitResetRemainingMs`: a minute of grace reads as "now" (`Some(0)`).
pub(crate) fn reset_remaining_ms(window: &LimitWindow, now: i64) -> Option<i64> {
    let at = window.resets_at.as_deref().and_then(parse_iso_ms)?;
    let remaining = at - now;
    if remaining > 0 {
        Some(remaining)
    } else if remaining >= -60_000 {
        Some(0)
    } else {
        None
    }
}

/// `limitBoundaryText`: when the window turns over (or expires). Upstream
/// hardcodes English here; the rewrite uses its closest i18n keys
/// (`home.reset`, `settings.thirdparty.expires`) so other locales read.
pub(crate) fn boundary_text(window: &LimitWindow, now: i64) -> String {
    if window.resets_at.is_none() {
        return window.reset_description.clone();
    }
    let Some(diff) = reset_remaining_ms(window, now) else {
        return window.reset_description.clone();
    };
    let value = if diff == 0 { t("settings.age.justNow").to_string() } else { duration_text(diff) };
    match window.boundary_kind.as_deref() {
        Some("expiry") => format!("{} {value}", t("settings.thirdparty.expires")),
        Some("mixed") if diff == 0 => "Changes now".into(),
        Some("mixed") => format!("Changes in {value}"),
        _ if diff == 0 => t_with("home.reset", &[("value", "now")]).to_string(),
        _ => t_with("home.reset", &[("value", &value)]).to_string(),
    }
}

/// Home's `remainingPercent`: the share left, 0–100, for a metered window.
pub(crate) fn remaining_percent(window: &LimitWindow) -> Option<f64> {
    if !window.show_meter {
        return None;
    }
    window.remaining_percent.or_else(|| window.used_percent.map(|u| 100.0 - u)).map(|p| p.clamp(0.0, 100.0))
}

/// `limitFillPercent`: the remaining share, or the used one with
/// `showLimitUsed`.
pub(crate) fn fill_percent(window: &LimitWindow, show_used: bool) -> f64 {
    if show_used {
        return window.remaining_percent.map(|r| 100.0 - r).or(window.used_percent).unwrap_or(0.0);
    }
    window.remaining_percent.or_else(|| window.used_percent.map(|u| 100.0 - u)).unwrap_or(0.0)
}

/// `limitModeSuffix`: "left" / "used" (upstream's `notch.*` words).
pub(crate) fn mode_suffix(show_used: bool) -> SharedString {
    t(if show_used { "notch.used" } else { "notch.left" })
}

/// `formatPercent`.
pub(crate) fn format_percent(value: f64) -> String {
    format!("{}%", value.round() as i64)
}

/// `formatLimitAmount`.
fn format_amount(value: f64) -> String {
    if value.fract() == 0.0 { format!("{}", value as i64) } else { format!("{value:.1}") }
}

/// `formatLimitWindowValue` (remaining mode).
fn window_value(window: &LimitWindow, has_percent: bool, show_used: bool) -> String {
    if has_percent {
        return format!("{} {}", format_percent(fill_percent(window, show_used)), mode_suffix(show_used));
    }
    if window.detail.eq_ignore_ascii_case("unlimited") {
        return t("settings.thirdparty.unlimited").to_string();
    }
    if let Some(remaining) = window.remaining {
        return if window.show_meter {
            format!("{} {}", format_amount(remaining), t("notch.left"))
        } else {
            format_amount(remaining)
        };
    }
    if let Some(limit) = window.limit {
        return format!("{} cap", format_amount(limit));
    }
    window.detail.clone()
}

/// `limitStatusLabel`, through upstream's `settings.limits.status.*` keys.
pub(crate) fn status_label(status: LimitStatus) -> String {
    t(match status {
        LimitStatus::Ok => "settings.limits.status.live",
        LimitStatus::Disabled => "settings.limits.status.disabled",
        LimitStatus::Unauthorized => "settings.limits.status.signInAgain",
        LimitStatus::RateLimited => "settings.limits.status.limited",
        LimitStatus::SourceRateLimited => "settings.limits.status.usageApiLimited",
        LimitStatus::Unavailable => "settings.limits.status.unavailable",
        LimitStatus::NotConfigured => "settings.limits.status.signIn",
        LimitStatus::Error => "settings.limits.status.error",
    })
    .to_string()
}

/// `limitProviderFreshness(…).text`.
fn freshness_text(provider: &LimitProvider, now: i64) -> String {
    let stale = t("settings.limits.status.stale");
    let Some(at) = provider.updated_at_ms() else {
        return if provider.stale {
            stale.to_string()
        } else {
            t_with("settings.slots.deviceUpdated", &[("time", &t("serviceStatus.unknown"))]).to_string()
        };
    };
    let diff = (now - at).max(0);
    let age = if diff < 45_000 {
        t("settings.age.justNow")
    } else {
        let minutes = (diff as f64 / 60_000.0).round() as i64;
        if minutes < 60 {
            t_with("settings.age.minutesAgo", &[("minutes", &minutes.to_string())])
        } else {
            let hours = (minutes as f64 / 60.0).round() as i64;
            if hours < 24 {
                t_with("settings.age.hoursAgo", &[("hours", &hours.to_string())])
            } else {
                t_with("settings.age.daysAgo", &[("days", &((hours as f64 / 24.0).round() as i64).to_string())])
            }
        }
    };
    if provider.stale {
        format!("{stale} · {age}")
    } else {
        t_with("settings.slots.deviceUpdated", &[("time", &age)]).to_string()
    }
}

/// `limitProviderMeta`: the line under the name (only for live/stale rows).
fn provider_meta(provider: &LimitProvider, now: i64) -> Option<String> {
    (provider.status == LimitStatus::Ok || provider.stale).then(|| freshness_text(provider, now))
}

/// `limitProviderPlan`: the plan, or the failure in its place.
pub(crate) fn provider_plan(provider: &LimitProvider) -> String {
    if provider.status != LimitStatus::Ok && !provider.stale {
        return status_label(provider.status);
    }
    let plan = provider.plan_label.trim();
    if !plan.is_empty() {
        return plan.to_string();
    }
    if provider.status != LimitStatus::Ok { status_label(provider.status) } else { String::new() }
}

/// `accountTitleLabel` (unmasked): email, then name, then label.
pub(crate) fn account_title(provider: &LimitProvider, index: usize) -> String {
    [&provider.account_email, &provider.account_name, &provider.account_label]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| {
            t_with("settings.limits.accountFallback", &[("number", &(index + 1).to_string())]).to_string()
        })
}

/// The providers the views list, in order (`orderedLimitProviders` over
/// the enabled set), each with its accounts. An explicitly enabled provider
/// with no reading yet gets a status row; the implicit "every provider"
/// default only lists providers that reported something.
pub(crate) fn ordered_limit_providers<'a>(
    summary: &'a LimitsSummary,
    selection: Option<&[String]>,
) -> Vec<(&'static str, Vec<std::borrow::Cow<'a, LimitProvider>>)> {
    use std::borrow::Cow;
    tm_core::limits::catalog::parse_limit_providers(selection)
        .into_iter()
        .filter_map(|id| {
            let entries: Vec<Cow<LimitProvider>> =
                summary.providers.iter().filter(|p| p.provider == id).map(Cow::Borrowed).collect();
            if !entries.is_empty() {
                Some((id, entries))
            } else if selection.is_some() {
                Some((id, vec![Cow::Owned(LimitProvider::status_row(id, LimitStatus::NotConfigured, None))]))
            } else {
                None
            }
        })
        .collect()
}
/// The rewrite's own credential store (keychain service `Token Monitor RS`,
/// else `rs-credentials.json`), opened once on first use. Opening may ask
/// the keychain, so call it from a background thread.
pub(crate) fn credential_store() -> Option<&'static tm_limits::credentials::CredentialStore> {
    static STORE: std::sync::OnceLock<Option<tm_limits::credentials::CredentialStore>> = std::sync::OnceLock::new();
    STORE
        .get_or_init(|| crate::settings::shared_data_dir().map(|d| tm_limits::credentials::CredentialStore::open(&d)))
        .as_ref()
}

/// Where a provider's credential field lives in the store (upstream
/// `field.storePath`, e.g. `deepseekApiKey` → `providers.deepseek.apiKey`).
/// tm-limits does not declare store paths yet, so the leaf is the settings
/// key without its provider prefix, which is upstream's naming for every
/// provider.
pub(crate) fn credential_path(provider: &str, key: &str) -> Option<tm_limits::credentials::CredentialPath> {
    let segment = if provider == "zaiteam" { "zaiTeam" } else { provider };
    let rest = if key.len() > segment.len() && key[..segment.len()].eq_ignore_ascii_case(segment) {
        &key[segment.len()..]
    } else {
        key
    };
    let mut chars = rest.chars();
    let leaf: String = chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default();
    tm_limits::credentials::CredentialPath::provider_field(segment, &leaf)
}

/// The string credential fields a provider declares (secrets the user can
/// paste; profile lists and managed accounts are not single fields).
pub(crate) fn credential_fields(provider: &std::sync::Arc<dyn tm_limits::LimitsProvider>) -> Vec<&'static str> {
    provider
        .declaration()
        .fields
        .iter()
        .filter(|f| f.kind == tm_limits::accounts::FieldKind::Credential && f.config)
        .map(|f| f.key)
        .collect()
}

/// `resolveConfigSnapshot`'s credential merge: each dispatch reads the
/// provider's stored credentials (never kept in settings).
#[allow(clippy::result_large_err)] // `ConfigResolver`'s error type is tm-limits' `ProbeError`.
fn credential_resolver(registry: std::sync::Arc<Registry>) -> tm_limits::service::ConfigResolver {
    std::sync::Arc::new(move |scope, mut settings| {
        let Some(store) = credential_store() else { return Ok(settings) };
        for provider in registry.iter() {
            if !scope.provider.is_empty() && scope.provider != provider.id() {
                continue;
            }
            for key in credential_fields(provider) {
                let present = settings.get(key).and_then(serde_json::Value::as_str).is_some_and(|v| !v.is_empty());
                if present {
                    continue;
                }
                if let Some(path) = credential_path(provider.id(), key)
                    && let Ok(Some(secret)) = store.read(&path)
                {
                    settings.insert(key.into(), serde_json::Value::String(secret.expose().to_string()));
                }
            }
        }
        Ok(settings)
    })
}

impl TokenMonitor {
    /// What the Limits surfaces show (`state.stats.limits`): the multi-device
    /// aggregate (`aggregateLimits`) in a shared sync mode, else this
    /// machine's snapshot. Account settings keep reading the local one.
    pub(crate) fn displayed_limits(&self) -> &tm_core::limits::model::LimitsSummary {
        self.sync.limits.as_ref().filter(|_| self.sync.active()).unwrap_or(&self.limits.summary)
    }

    /// Push changed limits settings (providers, refresh) to the runtime.
    pub(crate) fn reconfigure_limits(&mut self) {
        if let Some(service) = &self.limits.service {
            service.reconfigure(self.settings.limits_config());
        }
    }

    /// A credential change (`settingsLimitInvalidationPlan` with
    /// `ensureLimitProvider`, then `runLimitInvalidation`): drop the
    /// provider's readings unless preserved, then refresh it.
    pub(crate) fn refresh_limit_provider(&mut self, provider: &str, reason: &str) {
        let Some(service) = &self.limits.service else { return };
        for step in crate::sync::coordinator::settings_limit_invalidation_plan(&[], provider) {
            let mut scope = RefreshScope::provider(&step.provider);
            if let Some(source) = step.source {
                scope.source = source.to_string();
            }
            if step.clear {
                service.clear(scope.clone(), reason);
            }
            service.refresh(scope, reason);
        }
    }

    /// Start the limits runtime on its background thread (not in demo
    /// mode). Snapshots arrive on `self.limits.summary`; probing only runs
    /// while a limits surface is visible (see [`Self::sync_limits_demand`]).
    pub(crate) fn start_limits(&mut self, cx: &mut Context<Self>) {
        // Demo data (no usage source, or `TOKEN_MONITOR_DEMO=1`) gets demo
        // limits too, and never probes real accounts.
        if crate::app::demo_mode_requested() || matches!(self.data, crate::app::DataState::Demo) {
            self.limits.summary = tm_core::limits::demo::demo_limits_summary(now_ms());
            self.limits.received = true;
            return;
        }
        let registry = std::sync::Arc::new(Registry::builtin());
        let service = LimitsService::start(ServiceOptions {
            registry: registry.clone(),
            config: self.settings.limits_config(),
            env: tm_limits::process_env(),
            resolver: Some(credential_resolver(registry.clone())),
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
                                this.record_limit_history(cx);
                                this.publish_local_device(true);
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

    /// `#limitsPanel` (`renderLimits`): one row per provider in order; a
    /// provider with several accounts is a group of account rows.
    pub(crate) fn render_limits(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.settings.limits_enabled || self.settings.limit_providers.as_ref().is_some_and(|list| list.is_empty()) {
            return empty_message(t("settings.views.limitsUnavailable"));
        }
        let now = now_ms();
        let rc = RowCtx { icons: self.settings.show_tool_icons, now, used: self.settings.show_limit_used };
        let ordered = ordered_limit_providers(self.displayed_limits(), self.settings.limit_providers.as_deref());
        if ordered.is_empty() {
            return empty_message(t(if self.limits.received { "home.noLimits" } else { "home.limitsInitializing" }));
        }
        let hooks = self.limit_history_hooks(cx);
        let rows = ordered.iter().map(|(id, entries)| {
            if entries.len() > 1 {
                limit_group(id, entries, rc, &hooks)
            } else {
                let head =
                    RowHead { title: provider_label(id).to_string(), plan: provider_plan(&entries[0]), meta: true };
                limit_row(SharedString::from(format!("limit-row-{id}")), id, &entries[0], head, false, rc, &hooks)
            }
        });
        div()
            .id("limits-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .pr(px(2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.limit_history_mouse_down(event.position, cx)),
            )
            .children(rows)
            .into_any_element()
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

/// Per-render inputs every row needs.
#[derive(Clone, Copy)]
struct RowCtx {
    icons: bool,
    now: i64,
    /// `showLimitUsed`.
    used: bool,
}

/// What a row's head shows.
struct RowHead {
    title: String,
    plan: String,
    /// Whether the "Updated …" line shows (a group header omits it).
    meta: bool,
}

/// `.limit-row` frame: the provider divider under every top-level row.
fn row_frame(id: SharedString, stale: bool) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .gap(px(10.))
        .pb(px(13.))
        .border_b_1()
        .border_color(theme::row_divider())
        .when(stale, |el| el.opacity(0.85))
}

/// `renderLimitProviderMark`: the brand mark in text colour, else a dot.
fn provider_mark(id: &str, icons: bool, size: f32) -> AnyElement {
    let icon = provider_icon(id);
    if icons && icon != "token-monitor" {
        svg().path(brand_icon(icon)).size(px(size)).flex_none().text_color(theme::text()).into_any_element()
    } else {
        div().size(px(8.)).flex_none().rounded_full().bg(vendor_fill(provider_fill_id(id))).into_any_element()
    }
}

/// `renderLimitProviderHead`: mark + title over the meta line, plan right.
fn limit_head(id: &str, provider: &LimitProvider, head: &RowHead, account_row: bool, icons: bool, now: i64) -> Div {
    let stale = provider.stale;
    let meta = if head.meta { provider_meta(provider, now) } else { None };
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(if account_row { 10. } else { 8. }))
        .child(
            // `.limit-title`
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    // `.limit-name`
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .text_size(theme::ts(if account_row { 11. } else { 12. }))
                        .line_height(theme::ts(if account_row { 13.2 } else { 14.4 }))
                        .text_color(if stale { theme::muted() } else { theme::text() })
                        .when(!account_row, |el| el.child(provider_mark(id, icons, 12.)))
                        .child(div().min_w_0().truncate().child(head.title.clone())),
                )
                .when_some(meta, |el, meta| {
                    // `.limit-meta`
                    el.child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(10.))
                            .line_height(theme::ts(12.))
                            .text_color(theme::muted())
                            .child(meta),
                    )
                }),
        )
        .when(!head.plan.is_empty(), |el| {
            // `.limit-plan`
            el.child(
                div()
                    .flex_none()
                    .max_w(relative(0.42))
                    .truncate()
                    .text_size(theme::ts(10.))
                    .line_height(theme::ts(12.))
                    .text_color(theme::muted())
                    .child(head.plan.clone()),
            )
        })
}

/// `renderLimitProviderRow`: head plus the provider's windows.
fn limit_row(
    id: SharedString,
    provider_id: &str,
    provider: &LimitProvider,
    head: RowHead,
    account_row: bool,
    rc: RowCtx,
    hooks: &HistoryHooks,
) -> AnyElement {
    let head = limit_head(provider_id, provider, &head, account_row, rc.icons, rc.now);
    let windows = limit_windows(provider_id, provider, account_row, rc);
    let row = if account_row { div().id(id).flex().flex_col().gap(px(10.)) } else { row_frame(id, provider.stale) };
    hooks.attach(row, provider).test_support().child(head).children(windows).into_any_element()
}

/// `renderLimitProviderGroup`: a header ("2 accounts") over account rows
/// separated by hairlines.
fn limit_group(id: &str, entries: &[std::borrow::Cow<LimitProvider>], rc: RowCtx, hooks: &HistoryHooks) -> AnyElement {
    let count = entries.len().to_string();
    let key = format!("settings.{id}.nAccounts");
    let text = t_with(&key, &[("count", &count)]);
    let plan =
        if text.as_ref() == key { t_with("settings.limits.nAccounts", &[("count", &count)]) } else { text }.to_string();
    let header = LimitProvider::status_row(id, LimitStatus::Ok, None);
    let head = RowHead { title: provider_label(id).to_string(), plan, meta: false };
    let stale = entries.iter().any(|p| p.stale);
    let accounts = entries.iter().enumerate().map(|(i, provider)| {
        let head = RowHead { title: account_title(provider, i), plan: provider_plan(provider), meta: true };
        let row = limit_row(SharedString::from(format!("limit-account-{id}-{i}")), id, provider, head, true, rc, hooks);
        // `.limit-account-row + .limit-account-row`: a feathered rule above.
        div()
            .flex()
            .flex_col()
            .relative()
            .when(i > 0, |el| el.mt(px(10.)).pt(px(10.)).child(feathered_rule()))
            .child(row)
    });
    row_frame(SharedString::from(format!("limit-row-{id}")), stale)
        .child(limit_head(id, &header, &head, false, rc.icons, rc.now))
        .child(div().flex().flex_col().children(accounts))
        .into_any_element()
}

/// The feathered account divider (fades out at both ends).
fn feathered_rule() -> AnyElement {
    let line = theme::row_divider();
    let clear = Rgba { a: 0., ..line };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(1.))
        .flex()
        .child(div().h_full().w(relative(0.22)).flex_none().bg(linear_gradient(
            90.,
            linear_color_stop(clear, 0.),
            linear_color_stop(line, 1.),
        )))
        .child(div().h_full().flex_1().bg(line))
        .child(div().h_full().w(relative(0.22)).flex_none().bg(linear_gradient(
            90.,
            linear_color_stop(line, 0.),
            linear_color_stop(clear, 1.),
        )))
        .into_any_element()
}

/// `.limit-windows`: a two-column grid; a lone last window spans the row.
fn limit_windows(provider_id: &str, provider: &LimitProvider, account_row: bool, rc: RowCtx) -> Vec<AnyElement> {
    let fill = vendor_fill(provider_fill_id(provider_id));
    let options = WindowTextOptions { show_used: rc.used, ..Default::default() };
    let mut windows: Vec<&LimitWindow> = provider.windows.iter().collect();
    // Shortest cycle first, extras after (`renderGenericWindows`).
    windows.sort_by_key(|w| (w.additional, w.kind.order()));
    let nodes: Vec<AnyElement> = windows
        .iter()
        .map(|window| {
            let tone = match window.kind {
                tm_core::limits::WindowKind::Session => 0.95,
                tm_core::limits::WindowKind::Weekly => 0.68,
                _ => 1.0,
            };
            limit_window(provider, window, fill, tone, &options, rc.now)
        })
        .collect();
    let gap = if account_row { 8. } else { 10. };
    let mut rows = Vec::new();
    let mut iter = nodes.into_iter().peekable();
    while let Some(first) = iter.next() {
        let second = iter.next();
        rows.push(
            div()
                .flex()
                .gap(px(gap))
                .child(div().flex_1().min_w_0().child(first))
                .when_some(second, |el, second| el.child(div().flex_1().min_w_0().child(second)))
                .into_any_element(),
        );
    }
    rows
}

/// `limitWindowNode`: name and value, the meter, then the reset line.
fn limit_window(
    provider: &LimitProvider,
    window: &LimitWindow,
    fill: Rgba,
    tone: f32,
    options: &WindowTextOptions,
    now: i64,
) -> AnyElement {
    let text = window_text(provider, window, options);
    let has_percent = window.show_meter && (window.remaining_percent.is_some() || window.used_percent.is_some());
    // A fixed (money/amount) reading keeps its meter on "remaining"; only
    // percent readings follow the used-mode flip.
    let used = options.show_used && text.value.is_none();
    let value = text.value.clone().unwrap_or_else(|| window_value(window, has_percent, used));
    let percent = fill_percent(window, used).clamp(0.0, 100.0);
    let label = window_label(&provider.provider, window, "");
    let reset = boundary_text(window, now);
    let stale = provider.stale;
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(if window.show_meter { 5. } else { 3. }))
        .child(
            // `.limit-window-text`
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::readable_muted())
                .child(div().min_w_0().truncate().child(label))
                .child(
                    div()
                        .flex_none()
                        .text_color(if stale { theme::muted() } else { theme::text() })
                        .font_features(tabular_nums())
                        .child(value),
                ),
        )
        .when(window.show_meter, |el| {
            // `.limit-meter` / `.limit-meter-fill`
            el.child(
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(Rgba { a: 0.16, ..fill })
                    .child(div().h_full().w(relative((percent / 100.0) as f32)).rounded(px(3.)).bg(fill).opacity(tone)),
            )
        })
        .child(
            // `.limit-reset` (`.limit-reset-split` with a detail)
            div()
                .flex()
                .justify_between()
                .gap(px(8.))
                .min_h(px(11.))
                .text_size(theme::ts(if window.show_meter { 9. } else { 10. }))
                .line_height(theme::ts(11.))
                .text_color(theme::readable_muted())
                .child(div().min_w_0().truncate().child(reset))
                .when(!text.detail.is_empty(), |el| {
                    el.child(div().flex_none().text_color(theme::text()).opacity(0.7).child(text.detail.clone()))
                }),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob exports its own `test` attribute.
    use super::{
        LimitStatus, LimitWindow, boundary_text, duration_text, ordered_limit_providers, parse_iso_ms,
        remaining_percent, window_value,
    };

    #[test]
    fn durations_and_boundaries_follow_upstream() {
        assert_eq!(duration_text(4 * 3_600_000 + 26 * 60_000), "4h 26m");
        assert_eq!(duration_text(3 * 86_400_000 + 5 * 3_600_000), "3d 5h");
        assert_eq!(duration_text(20_000), "<1m");
        let mut w = LimitWindow::new(tm_core::limits::WindowKind::Session);
        w.resets_at = Some("2026-01-01T05:00:00.000Z".into());
        let now = parse_iso_ms("2026-01-01T00:30:00.000Z").unwrap();
        // Words are translated (and the i18n tests switch locale in parallel),
        // so only the locale-independent parts are pinned.
        assert!(boundary_text(&w, now).ends_with(" 4h 30m"));
        w.boundary_kind = Some("expiry".into());
        assert!(boundary_text(&w, now).ends_with(" 4h 30m"));
        let late = parse_iso_ms("2026-01-01T05:00:30.000Z").unwrap();
        w.boundary_kind = Some("mixed".into());
        assert_eq!(boundary_text(&w, late), "Changes now");
        w.used_percent = Some(75.0);
        assert_eq!(remaining_percent(&w), Some(25.0));
        assert!(window_value(&w, true, false).starts_with("25% "));
        assert!(window_value(&w, true, true).starts_with("75% "));
    }

    #[test]
    fn providers_follow_catalog_order_and_selection() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_765_000_000_000);
        let ordered = ordered_limit_providers(&summary, None);
        let ids: Vec<&str> = ordered.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["claude", "codex", "opencode", "cursor", "antigravity", "copilot", "gemini"]);
        assert_eq!(ordered[1].1.len(), 2);
        let selection = vec!["kimi".to_string(), "claude".into()];
        let picked = ordered_limit_providers(&summary, Some(&selection));
        assert_eq!(picked[0].0, "kimi");
        assert_eq!(picked[0].1[0].status, LimitStatus::NotConfigured);
    }
}
