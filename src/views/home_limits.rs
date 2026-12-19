//! Home's Limits module (upstream `renderHomeLimitModule`, the default
//! `rows` layout, and `homeLimitAccounts` in `homeOverview.js`): the
//! accounts closest to running out, one line per window with its name,
//! reset countdown, a monochrome meter and the remaining share.
//!
//! A child module of `home` so it can use the Home module shell and list
//! helpers.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::provider_label;
use tm_core::limits::display::format_money;
use tm_core::limits::util::now_ms;
use tm_core::limits::{LimitWindow, WindowKind};

use super::{Mark, list_name, neutral_mark, render_mark};
use crate::app::TokenMonitor;
use crate::assets::brand_icon;
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;
use crate::views::View;
use crate::views::limits::{
    account_title, format_percent, ordered_limit_providers, provider_plan, remaining_percent, reset_remaining_ms,
};

/// `homeLimitAccountCount` default.
const ACCOUNT_LIMIT: usize = 3;

/// One window line of an account.
struct WindowLine {
    label: String,
    reset: String,
    /// Remaining share for the meter, when the window is metered.
    remaining: Option<f64>,
    value: String,
}

/// One account block (`homeLimitAccounts` row).
struct AccountRow {
    key: String,
    provider: &'static str,
    name: String,
    plan: String,
    lowest: f64,
    windows: Vec<WindowLine>,
}

/// `homeLimitWindowLabel`.
fn window_line_label(window: &LimitWindow, provider: &str, siblings: &[&LimitWindow]) -> String {
    let label = window.label.trim();
    if window.kind == WindowKind::Billing {
        if provider == "cursor" && label == "Included usage" {
            return t("home.limit.monthly").to_string();
        }
        if !label.is_empty() {
            return label.to_string();
        }
    }
    let period = t(match window.kind {
        WindowKind::Session => "home.limit.session",
        WindowKind::Daily => "home.limit.daily",
        WindowKind::Weekly => "home.limit.weekly",
        WindowKind::Billing => "home.limit.monthly",
    })
    .to_string();
    let generic = ["", "session", "5-hour", "5h", "daily", "weekly", "monthly", "billing"];
    let lower = label.to_lowercase();
    let named = !generic.contains(&lower.as_str()) && lower != period.to_lowercase();
    let shares = siblings.iter().any(|w| !std::ptr::eq(*w, window) && w.kind == window.kind);
    if named && shares { format!("{label} {period}") } else { period }
}

/// `homeLimitResetText(…).text`: a bare countdown for timed boundaries.
fn reset_line(window: &LimitWindow, now: i64) -> String {
    if window.resets_at.is_some() {
        return match reset_remaining_ms(window, now) {
            Some(ms) if ms > 0 => crate::views::limits::duration_text(ms),
            _ => crate::views::limits::boundary_text(window, now),
        };
    }
    window.reset_description.clone()
}

/// `compactWindowRank`.
fn window_rank(provider: &str, window: &LimitWindow) -> usize {
    if provider == "antigravity" {
        return 0;
    }
    match window.kind {
        WindowKind::Session => 0,
        WindowKind::Daily => 1,
        WindowKind::Weekly => 2,
        WindowKind::Billing => 3,
    }
}

impl TokenMonitor {
    /// `homeLimitRows`: accounts sorted by their lowest remaining share.
    fn home_limit_rows(&self, now: i64) -> Vec<AccountRow> {
        let icons = self.settings.show_tool_icons;
        let ordered = ordered_limit_providers(&self.limits.summary, self.settings.limit_providers.as_deref());
        let mut rows: Vec<(usize, AccountRow)> = Vec::new();
        for (id, entries) in &ordered {
            for (i, provider) in entries.iter().enumerate() {
                let mut windows: Vec<&LimitWindow> = provider.windows.iter().collect();
                windows.sort_by_key(|w| (w.additional, window_rank(id, w)));
                let lines: Vec<WindowLine> = windows
                    .iter()
                    .filter_map(|w| {
                        let remaining = remaining_percent(w);
                        let value = if let Some(r) = remaining {
                            format_percent(r)
                        } else if w.is_credits() && w.remaining.is_some() {
                            format_money(w.remaining, w.currency.as_deref())
                        } else {
                            return None;
                        };
                        Some(WindowLine {
                            label: window_line_label(w, id, &windows),
                            reset: reset_line(w, now),
                            remaining,
                            value,
                        })
                    })
                    .collect();
                if lines.is_empty() {
                    continue;
                }
                let title = provider_label(id).to_string();
                let name = if entries.len() > 1 {
                    let account = account_title(provider, i);
                    if icons { account } else { format!("{title} · {account}") }
                } else {
                    title
                };
                let lowest = lines.iter().map(|l| l.remaining.unwrap_or(100.0)).fold(100.0, f64::min);
                let index = rows.len();
                rows.push((
                    index,
                    AccountRow {
                        key: format!("{id}-{i}"),
                        provider: id,
                        name,
                        plan: provider_plan(provider),
                        lowest,
                        windows: lines,
                    },
                ));
            }
        }
        rows.sort_by(|(ia, a), (ib, b)| a.lowest.total_cmp(&b.lowest).then(ia.cmp(ib)));
        rows.into_iter().take(ACCOUNT_LIMIT).map(|(_, row)| row).collect()
    }

    /// `renderHomeLimitModule` (rows layout).
    pub(super) fn home_limits_module(&self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        let rows = self.home_limit_rows(now);
        if rows.is_empty() {
            let reason = if loading || !self.limits.received { "home.limitsInitializing" } else { "home.noLimits" };
            return self.home_ghost_module("limits", "home.limits", View::Limits, &t(reason), 2, cx);
        }
        let icons = self.settings.show_tool_icons;
        let count = rows.len();
        let body = div().flex().flex_col().min_w_0().children(rows.into_iter().enumerate().map(|(i, row)| {
            let mark = match crate::views::limits::provider_icon(row.provider) {
                icon if icons && icon != "token-monitor" => Mark::Icon(brand_icon(icon)),
                _ => Mark::Dot(neutral_mark()),
            };
            div()
                .id(SharedString::from(format!("home-limit-{}", row.key)))
                .relative()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(6.))
                .when(i > 0, |el| el.pt(px(9.)).child(home_feathered_rule()))
                .when(i + 1 < count, |el| el.pb(px(10.)))
                .child(
                    // `.home-limit-account-head`
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(8.))
                        .child(div().w(px(10.)).flex_none().flex().justify_center().child(render_mark(mark)))
                        .child(list_name(row.name))
                        .when(!row.plan.is_empty(), |el| {
                            el.child(
                                div()
                                    .flex_none()
                                    .max_w(relative(0.42))
                                    .truncate()
                                    .text_size(theme::ts(10.))
                                    .line_height(theme::ts(11.))
                                    .text_color(theme::readable_muted())
                                    .child(row.plan),
                            )
                        }),
                )
                .child(div().flex().flex_col().gap(px(3.)).children(row.windows.into_iter().map(home_limit_window)))
        }));
        self.home_module_shell(
            "limits",
            "home.limits",
            View::Limits,
            Some(t("settings.limits.barsRemaining").to_string()),
            body,
            cx,
        )
    }
}

/// `.home-limit-window`: label, reset, meter, reading on shared columns.
fn home_limit_window(line: WindowLine) -> AnyElement {
    let untouched = line.remaining == Some(100.0);
    div()
        .flex()
        .min_w_0()
        .min_h(px(16.))
        .items_center()
        .gap(px(8.))
        .child(div().w(px(10.)).flex_none())
        .child(
            // `.home-limit-window-label`
            div()
                .w(px(56.))
                .flex_none()
                .truncate()
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::readable_muted())
                .child(line.label),
        )
        .child(
            // `.home-limit-reset`
            div()
                .w(px(44.))
                .flex_none()
                .flex()
                .justify_end()
                .truncate()
                .text_size(theme::ts(9.))
                .line_height(theme::ts(10.8))
                .text_color(theme::readable_muted())
                .font_features(tabular_nums())
                .child(line.reset),
        )
        .child(match line.remaining {
            Some(remaining) => home_limit_track(remaining, untouched),
            None => div().flex_1().into_any_element(),
        })
        .child(
            // `.home-list-value`
            div()
                .min_w(px(30.))
                .flex_none()
                .flex()
                .justify_end()
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(if untouched { theme::readable_muted() } else { theme::text() })
                .font_features(tabular_nums())
                .child(line.value),
        )
        .into_any_element()
}

/// `.home-limit-track`: a 4px groove with a monochrome fill that brightens
/// into its tail.
fn home_limit_track(remaining: f64, untouched: bool) -> AnyElement {
    let bar = theme::text();
    let fraction = (remaining / 100.0).clamp(0.0, 1.0) as f32;
    div()
        .flex_1()
        .min_w(px(28.))
        .h(px(4.))
        .rounded(px(2.))
        .bg(alpha(theme::overlay_rgb(), 0.085))
        .when(untouched, |el| el.opacity(0.72))
        .child(div().h_full().w(relative(fraction)).rounded(px(2.)).bg(linear_gradient(
            90.,
            linear_color_stop(Rgba { a: bar.a * 0.72, ..bar }, 0.7),
            linear_color_stop(bar, 1.),
        )))
        .into_any_element()
}

/// The feathered hairline between Home's limit accounts.
fn home_feathered_rule() -> AnyElement {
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
