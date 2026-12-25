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
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;
use crate::views::View;
use crate::views::limits::render::with_tooltip;
use crate::views::limits::{
    account_title, fill_percent, format_percent, ordered_limit_providers, provider_plan, remaining_percent,
    reset_remaining_ms,
};

/// One window line of an account.
struct WindowLine {
    label: String,
    /// The classic layouts' label (`classicHomeLimitWindowLabel`).
    classic_label: String,
    reset: String,
    /// The classic layouts' reset line (`formatLimitBoundary` / `home.reset`).
    boundary: String,
    /// Remaining share for the meter, when the window is metered.
    remaining: Option<f64>,
    value: String,
    /// A money/amount reading: its meter stays on "remaining".
    fixed: bool,
    kind: WindowKind,
    /// `data-limit-motion-key`.
    key: String,
    /// `remainingPercent` as read (the low/exhausted warning).
    raw_remaining: Option<f64>,
    /// `limitWindowPaceRemainingPercent`.
    pace: Option<f64>,
    resets_at: String,
}

/// `limitWarning`.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Warning {
    Low,
    Exhausted,
}

fn limit_warning(remaining: Option<f64>) -> Option<Warning> {
    let r = remaining.filter(|r| r.is_finite())?;
    if r <= 0.0 {
        Some(Warning::Exhausted)
    } else if r < 20.0 {
        Some(Warning::Low)
    } else {
        None
    }
}

/// `limitWindowPaceRemainingPercent` (`homeOverview.js:140`): where an even
/// burn through a rolling window would leave the remaining share now.
fn pace_remaining_percent(window: &LimitWindow, now: i64) -> Option<f64> {
    if !window.show_meter || window.is_credits() {
        return None;
    }
    if window.boundary_kind.as_deref().is_some_and(|k| k != "reset") {
        return None;
    }
    let minutes = window.window_minutes.filter(|m| m.is_finite() && *m > 0.0)?;
    let reset = window.resets_at_ms()?;
    let left = (reset - now) as f64;
    let duration = minutes * 60_000.0;
    if left < 0.0 || left > duration {
        return None;
    }
    Some((left / duration * 100.0).clamp(0.0, 100.0))
}

/// One account block (`homeLimitAccounts` row).
struct AccountRow {
    key: String,
    provider: &'static str,
    name: String,
    plan: String,
    lowest: f64,
    windows: Vec<WindowLine>,
    /// A provider without a quota (OpenCode Free): the head alone, its
    /// models in the tooltip.
    models: Vec<crate::views::limits::nodes::Entry>,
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

/// `classicHomeLimitWindowLabel`: the window's own billing label, else the
/// kind's word.
fn classic_window_label(window: &LimitWindow, provider: &str) -> String {
    let label = window.label.trim();
    if window.kind == WindowKind::Billing {
        if provider == "cursor" && label == "Included usage" {
            return t("home.limit.monthly").to_string();
        }
        if !label.is_empty() {
            return label.to_string();
        }
    }
    t(match window.kind {
        WindowKind::Session => "home.limit.session",
        WindowKind::Daily => "home.limit.daily",
        WindowKind::Weekly => "home.limit.weekly",
        WindowKind::Billing => "home.limit.billing",
    })
    .to_string()
}

/// The classic layouts' reset line.
fn classic_boundary(window: &LimitWindow, now: i64) -> String {
    if window.resets_at.is_some() {
        return crate::views::limits::boundary_text(window, now);
    }
    let description = window.reset_description.trim();
    if description.is_empty() { String::new() } else { t_with("home.reset", &[("value", description)]).to_string() }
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
    /// `homeLimitRows`: accounts sorted by their lowest remaining share, or
    /// in `homeLimitProviderOrder` once one is saved; providers hidden from
    /// Home are left out and `homeLimitAccountCount` caps the list.
    fn home_limit_rows(&self, now: i64, compact: bool) -> Vec<AccountRow> {
        let home = &self.settings.home;
        let hidden = home.hidden_limit_providers();
        let names = home.provider_names_shown(self.settings.show_tool_icons);
        let order = home.home_limit_provider_order.clone();
        self.limit_account_rows(now, compact, home.home_limit_account_count, &order, &hidden, names)
    }

    /// `homeLimitRows`, or the Dashboard's quota list (M8a: every account,
    /// least remaining first unless `dashboardQuotaProviderOrder` sets one).
    fn limit_account_rows(
        &self,
        now: i64,
        compact: bool,
        limit: usize,
        order: &str,
        hidden: &[&str],
        names: bool,
    ) -> Vec<AccountRow> {
        let used = self.settings.show_limit_used;
        let ordered = ordered_limit_providers(self.displayed_limits(), self.settings.limit_providers.as_deref());
        let mut rows: Vec<(usize, AccountRow)> = Vec::new();
        for (id, entries) in ordered.iter().filter(|(id, _)| !hidden.contains(id)) {
            for (i, provider) in entries.iter().enumerate() {
                let mut windows: Vec<&LimitWindow> = provider.windows.iter().collect();
                // The classic layouts keep their compact pick: rank only, at
                // most two windows (`compactAccountWindows`).
                windows.sort_by_key(|w| (!compact && w.additional, window_rank(id, w)));
                let mut lines: Vec<WindowLine> = windows
                    .iter()
                    .filter_map(|w| {
                        let remaining = remaining_percent(w);
                        let (value, fixed) = if w.is_credits() && w.remaining.is_some() {
                            (format_money(w.remaining, w.currency.as_deref()), true)
                        } else if remaining.is_some() {
                            (format_percent(fill_percent(w, used)), false)
                        } else {
                            return None;
                        };
                        Some(WindowLine {
                            key: format!(
                                "{}\0{}",
                                crate::views::limits::motion::provider_key(provider),
                                crate::views::limits::motion::window_key("", w)
                            ),
                            raw_remaining: w.remaining_percent.or(w.used_percent.map(|u| 100.0 - u)),
                            pace: if w.is_credits() { None } else { pace_remaining_percent(w, now) },
                            resets_at: w.resets_at.clone().unwrap_or_default(),
                            label: window_line_label(w, id, &windows),
                            classic_label: classic_window_label(w, id),
                            reset: reset_line(w, now),
                            boundary: classic_boundary(w, now),
                            remaining,
                            value,
                            fixed,
                            kind: w.kind,
                        })
                    })
                    .collect();
                if compact {
                    lines.truncate(2);
                }
                let listed = provider.free_models.is_some();
                if lines.is_empty() && !listed {
                    continue;
                }
                let title = provider_label(id).to_string();
                let name = if entries.len() > 1 {
                    let account = account_title(provider, i);
                    if names { format!("{title} · {account}") } else { account }
                } else {
                    title
                };
                let lowest = if listed {
                    // No quota: behind every account that has one.
                    f64::INFINITY
                } else {
                    lines.iter().map(|l| l.remaining.unwrap_or(100.0)).fold(100.0, f64::min)
                };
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
                        models: crate::views::limits::free_models::list_entries(provider),
                    },
                ));
            }
        }
        let custom: Vec<&str> = order.split(',').map(str::trim).filter(|s| !s.is_empty()).collect();
        if custom.is_empty() {
            rows.sort_by(|(ia, a), (ib, b)| a.lowest.total_cmp(&b.lowest).then(ia.cmp(ib)));
        } else {
            rows.sort_by_key(|(i, row)| (tm_core::limits::catalog::custom_rank(&custom, row.provider), *i));
        }
        rows.into_iter().take(limit).map(|(_, row)| row).collect()
    }

    /// `renderHomeLimitModule`: the rows layout, or a classic one
    /// (`homeLimitDisplayMode` `text` / `bars`).
    pub(super) fn home_limits_module(&self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        let now = now_ms();
        let mode = crate::settings::resolve_home_limit_display_mode(&self.settings.home_limit_display_mode);
        let used = self.settings.show_limit_used;
        let rows = self.home_limit_rows(now, mode != "rows");
        if rows.is_empty() {
            let reason = if loading || !self.limits.received { "home.limitsInitializing" } else { "home.noLimits" };
            return self.home_ghost_module("limits", "home.limits", View::Limits, &t(reason), 2, cx);
        }
        let icons = self.settings.show_tool_icons;
        let heading =
            Some(t(if used { "settings.limits.barsUsed" } else { "settings.limits.barsRemaining" }).to_string());
        if mode != "rows" {
            let body = classic_limits_body(rows, icons, mode == "bars", used, self.settings.home.show_home_limit_bars);
            return self.home_module_shell("limits", "home.limits", View::Limits, heading, body, cx);
        }
        let highlight = self.settings.home.show_home_limit_bars;
        let body = self.limit_rows_body(rows, highlight, cx);
        self.home_module_shell("limits", "home.limits", View::Limits, heading, body, cx)
    }

    /// The Dashboard's Limits card body (`renderQuotas`, which draws Home's
    /// `.home-module-limits` rows): `None` when no account has a reading.
    pub(crate) fn dashboard_limits_body(&self, highlight: bool, order: &str, cx: &mut Context<Self>) -> Option<Div> {
        let names = !self.settings.show_tool_icons;
        let rows = self.limit_account_rows(now_ms(), false, usize::MAX, order, &[], names);
        (!rows.is_empty()).then(|| self.limit_rows_body(rows, highlight, cx))
    }

    /// The `rows` layout's accounts and window lines.
    fn limit_rows_body(&self, rows: Vec<AccountRow>, highlight: bool, cx: &mut Context<Self>) -> Div {
        let icons = self.settings.show_tool_icons;
        let used = self.settings.show_limit_used;
        let count = rows.len();
        let mut motion = self.limits.home_motion.borrow_mut();
        motion.begin();
        let mut rolls = self.limits.home_rolls.borrow_mut();
        rolls.begin_frame();
        let roll_mode = crate::notch::number_roll::normalize(self.limits.prefs.token_number_animation.as_deref());
        // `homeVendorColors`: the meters take each account's colour.
        let vendor_colors = self.settings.home.home_vendor_colors;
        let animate = !self.limits.prefs.reduce_motion;
        let body = div().flex().flex_col().min_w_0().children(rows.into_iter().enumerate().map(|(i, row)| {
            let head = account_head(&row, icons);
            let group = SharedString::from(format!("home-limit-hover-{}", row.key));
            let vendor = crate::ui::vendor_fill(row.provider);
            let models = row.models;
            div()
                .id(SharedString::from(format!("home-limit-{}", row.key)))
                .group(group.clone())
                .relative()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(if row.windows.is_empty() { 0. } else { 6. }))
                .when(i > 0, |el| el.pt(px(9.)).child(home_feathered_rule()))
                .when(i + 1 < count, |el| el.pb(px(10.)))
                .map(|el| with_tooltip(el, models, None, false))
                .child(head)
                .child(div().flex().flex_col().gap(px(3.)).children(row.windows.into_iter().map(|line| {
                    let frame = if line.remaining.is_some() {
                        let percent_used = used && !line.fixed;
                        let fill = line.remaining.map(|r| if percent_used { 100.0 - r } else { r }).unwrap_or(0.0);
                        motion.frame(&line.key, line.raw_remaining, &line.resets_at, fill.clamp(0.0, 100.0))
                    } else {
                        Default::default()
                    };
                    let value = home_reading(&mut rolls, &line, used, roll_mode, animate);
                    home_limit_window(line, used, highlight, frame, &group, vendor, vendor_colors, value)
                })))
        }));
        motion.end();
        rolls.end_frame();
        let animating = motion.animating() || rolls.animating();
        drop(motion);
        drop(rolls);
        self.schedule_home_limit_frames(animating, cx);
        body
    }
}

impl TokenMonitor {
    /// Keep Home painting while its meters move.
    fn schedule_home_limit_frames(&self, animating: bool, cx: &mut Context<Self>) {
        let mut task = self.limits.home_frame_task.borrow_mut();
        if !animating {
            *task = None;
            return;
        }
        if task.is_some() {
            return;
        }
        *task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
            let _ = this.update(cx, |this, cx| {
                *this.limits.home_frame_task.borrow_mut() = None;
                if this.view == View::Home || this.dashboard.open {
                    cx.notify();
                }
            });
        }));
    }
}

/// The reading (`homeMotion.js playReading`): a plain percentage rolls its
/// digits (`numbers.beginRoll`, `tokenNumberAnimation: roll`) or counts
/// (`count`) when it changes; plan states and amounts stay put.
fn home_reading(
    rolls: &mut crate::notch::number_roll::Rolls,
    line: &WindowLine,
    used: bool,
    mode: &'static str,
    animate: bool,
) -> AnyElement {
    use crate::notch::number_roll::{DURATION_MS, render};
    use crate::views::limits::format_percent;
    let reading = line.remaining.filter(|_| !line.fixed).map(|r| if used { 100.0 - r } else { r });
    let reading = reading.filter(|r| format_percent(*r) == line.value);
    let shown = rolls.reading(&line.key, &line.value, reading, mode, DURATION_MS, animate, &|v| format_percent(v));
    render(shown, f32::from(theme::ts(10.)))
}

/// `.home-limit-window`: label, reset, meter, reading on shared columns;
/// with `showHomeLimitBars` a low (< 20 %) window reads yellow and an
/// exhausted one red (`app.js:7436–7452`).
#[allow(clippy::too_many_arguments)]
fn home_limit_window(
    line: WindowLine,
    used: bool,
    highlight: bool,
    frame: crate::views::limits::motion::HomeFrame,
    group: &SharedString,
    vendor: Rgba,
    vendor_colors: bool,
    value: AnyElement,
) -> AnyElement {
    let untouched = line.remaining == Some(100.0) && !line.fixed;
    let percent_used = used && !line.fixed;
    let warning = if highlight { limit_warning(line.raw_remaining) } else { None };
    let value_color = match warning {
        Some(Warning::Exhausted) => theme::red(),
        Some(Warning::Low) => mix(theme::yellow(), theme::text(), 0.62),
        None if untouched => theme::readable_muted(),
        None => theme::text(),
    };
    let bar = match warning {
        Some(Warning::Exhausted) => Some(theme::red()),
        Some(Warning::Low) => Some(theme::yellow()),
        None => None,
    };
    let _ = frame.number;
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
            Some(_) => {
                let pace = line.pace.filter(|_| !line.fixed).map(|p| if percent_used { 100.0 - p } else { p });
                home_limit_track(
                    frame,
                    untouched,
                    bar,
                    warning == Some(Warning::Low),
                    pace,
                    group,
                    vendor,
                    vendor_colors,
                )
            }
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
                .text_color(value_color)
                .font_features(tabular_nums())
                // The rolling glyphs travel inside the reading's box.
                .overflow_hidden()
                .child(value),
        )
        .into_any_element()
}

/// `.home-limit-account-head` shared by every layout.
fn account_head(row: &AccountRow, icons: bool) -> Div {
    let mark = match crate::views::limits::provider_icon(row.provider) {
        icon if icons && icon != "token-monitor" => Mark::Icon(brand_icon(icon)),
        _ => Mark::Dot(neutral_mark()),
    };
    div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(8.))
        .child(div().w(px(10.)).flex_none().flex().justify_center().child(render_mark(mark)))
        .child(list_name(row.name.clone()))
        .when(!row.plan.is_empty(), |el| {
            el.child(
                div()
                    .flex_none()
                    .max_w(relative(0.42))
                    .truncate()
                    .text_size(theme::ts(10.))
                    .line_height(theme::ts(11.))
                    .text_color(theme::readable_muted())
                    .child(row.plan.clone()),
            )
        })
}

/// `renderClassicHomeLimits` (`.home-module-limits-classic`): each
/// account's compact pick two to a row, the reading beside its label and
/// the reset underneath, with (`bars`) or without a meter.
fn classic_limits_body(rows: Vec<AccountRow>, icons: bool, bars: bool, used: bool, highlight: bool) -> Div {
    let count = rows.len();
    div().flex().flex_col().min_w_0().children(rows.into_iter().enumerate().map(|(i, row)| {
        let color = crate::ui::vendor_fill(row.provider);
        let head = account_head(&row, icons);
        let lone = row.windows.len() == 1;
        let mut cells: Vec<AnyElement> =
            row.windows.into_iter().map(|line| classic_window(line, color, bars, used, highlight)).collect();
        let mut grid = Vec::new();
        while !cells.is_empty() {
            let first = cells.remove(0);
            let second = (!cells.is_empty()).then(|| cells.remove(0));
            grid.push(
                div()
                    .flex()
                    .items_start()
                    .gap(px(if bars { 10. } else { 16. }))
                    .child(div().flex_1().min_w_0().child(first))
                    .when_some(second, |el, second| el.child(div().flex_1().min_w_0().child(second)))
                    .when(lone, |el| el.w_full()),
            );
        }
        div()
            .id(SharedString::from(format!("home-limit-{}", row.key)))
            .relative()
            .flex()
            .flex_col()
            .min_w_0()
            .gap(px(8.))
            .when(i > 0, |el| el.pt(px(9.)).child(home_feathered_rule()))
            .when(i + 1 < count, |el| el.pb(px(10.)))
            .map(|el| with_tooltip(el, row.models, None, false))
            .child(head)
            .when(!grid.is_empty(), |el| {
                el.child(div().flex().flex_col().gap(px(8.)).when(!bars, |el| el.ml(px(18.))).children(grid))
            })
    }))
}

/// One classic `.home-limit-window`: label and reading, the meter (bars),
/// then the period's reset line.
fn classic_window(line: WindowLine, color: Rgba, bars: bool, used: bool, highlight: bool) -> AnyElement {
    let value_color = match limit_warning(line.raw_remaining).filter(|_| highlight) {
        Some(Warning::Exhausted) => theme::red(),
        Some(Warning::Low) => mix(theme::yellow(), theme::text(), 0.62),
        None => theme::text(),
    };
    let meter = line.remaining.filter(|_| bars).map(|remaining| {
        let fill = if used && !line.fixed { 100.0 - remaining } else { remaining };
        let tone = if matches!(line.kind, WindowKind::Session | WindowKind::Daily) { 0.95 } else { 0.68 };
        div().w_full().h(px(6.)).rounded(px(3.)).overflow_hidden().bg(Rgba { a: 0.16, ..color }).child(
            div().h_full().w(relative((fill / 100.0).clamp(0.0, 1.0) as f32)).rounded(px(3.)).bg(color).opacity(tone),
        )
    });
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .gap(px(4.))
        .child(
            // `.home-limit-window-line`
            div()
                .flex()
                .min_w_0()
                .items_baseline()
                .justify_between()
                .gap(px(4.))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::ts(10.))
                        .line_height(theme::ts(11.))
                        .text_color(theme::readable_muted())
                        .child(line.classic_label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::ts(10.))
                        .line_height(theme::ts(11.))
                        .text_color(value_color)
                        .font_features(tabular_nums())
                        .child(line.value),
                ),
        )
        .children(meter)
        .when(!line.boundary.is_empty(), |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(theme::ts(9.))
                    .line_height(theme::ts(9.9))
                    .text_color(theme::readable_muted())
                    .font_features(tabular_nums())
                    .child(line.boundary),
            )
        })
        .into_any_element()
}

/// `color-mix(in srgb, a p, b)`.
fn mix(a: Rgba, b: Rgba, p: f32) -> Rgba {
    Rgba {
        r: a.r * p + b.r * (1. - p),
        g: a.g * p + b.g * (1. - p),
        b: a.b * p + b.b * (1. - p),
        a: a.a * p + b.a * (1. - p),
    }
}

/// `.home-limit-track`: a 4px groove with a fill that brightens into its
/// tail (status colour when highlighted, vendor colour while the account is
/// hovered), the draining ghost, the refill sheen, the lit tip, and the
/// even-pace tick shown on hover.
#[allow(clippy::too_many_arguments)]
fn home_limit_track(
    frame: crate::views::limits::motion::HomeFrame,
    untouched: bool,
    status: Option<Rgba>,
    low: bool,
    pace: Option<f64>,
    group: &SharedString,
    vendor: Rgba,
    vendor_colors: bool,
) -> AnyElement {
    let bar = status.unwrap_or(if vendor_colors { vendor } else { theme::text() });
    let fraction = (frame.fill / 100.0).clamp(0.0, 1.0) as f32;
    let gradient = |bar: Rgba| {
        linear_gradient(90., linear_color_stop(Rgba { a: bar.a * 0.72, ..bar }, 0.7), linear_color_stop(bar, 1.))
    };
    let glow = |a: f32| {
        vec![BoxShadow {
            color: Hsla::from(Rgba { a: a * 0.55, ..bar }),
            offset: point(px(5.), px(0.)),
            blur_radius: px(9.),
            spread_radius: px(-2.),
            inset: false,
        }]
    };
    let tip = (low || frame.flare > 0.0).then(|| glow(if low { 1.0 } else { frame.flare }));
    div()
        .flex_1()
        .min_w(px(28.))
        .h(px(4.))
        .relative()
        .when(untouched, |el| el.opacity(0.72))
        .child(
            // `.home-limit-meter`
            div()
                .absolute()
                .inset_0()
                .rounded(px(2.))
                .overflow_hidden()
                .bg(alpha(theme::overlay_rgb(), 0.085))
                .group_hover(group.clone(), move |s| s.bg(Rgba { a: 0.16, ..vendor }))
                .children(frame.ghost.map(|(width, opacity)| {
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(relative((width / 100.0).clamp(0.0, 1.0) as f32))
                        .rounded(px(2.))
                        .bg(Rgba { a: 0.5 * opacity, ..bar })
                }))
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left_0()
                        .w(relative(fraction))
                        .rounded(px(2.))
                        .overflow_hidden()
                        .bg(gradient(bar))
                        .when(status.is_none(), |el| el.group_hover(group.clone(), move |s| s.bg(gradient(vendor))))
                        .children(frame.sheen.map(|x| {
                            div().absolute().top_0().bottom_0().left(relative(x)).w(relative(0.3)).bg(linear_gradient(
                                90.,
                                linear_color_stop(Rgba { r: 1., g: 1., b: 1., a: 0. }, 0.),
                                linear_color_stop(Rgba { r: 1., g: 1., b: 1., a: 0.6 }, 0.5),
                            ))
                        })),
                ),
        )
        .when_some(tip, |el, shadow| {
            el.child(
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(relative((fraction - 0.0).max(0.0)))
                    .ml(px(-14.))
                    .w(px(14.))
                    .rounded(px(2.))
                    .shadow(shadow),
            )
        })
        .when_some(pace, |el, pace| {
            // `.home-limit-pace`: the tick above the groove, on hover.
            el.child(
                div()
                    .absolute()
                    .top(px(-4.))
                    .left(relative((pace / 100.0).clamp(0.0, 1.0) as f32))
                    .ml(px(-0.5))
                    .w(px(1.))
                    .h(px(3.))
                    .rounded(px(1.))
                    .bg(theme::readable_muted())
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.)),
            )
            .child(
                // The notch cut through the groove (`mask-image`): a 2px gap
                // in the panel's colour.
                div()
                    .absolute()
                    .top_0()
                    .h_full()
                    .left(relative((pace / 100.0).clamp(0.0, 1.0) as f32))
                    .ml(px(-1.))
                    .w(px(2.))
                    .bg(alpha(theme::glass_rgb(), 1.))
                    .opacity(0.)
                    .group_hover(group.clone(), |s| s.opacity(1.)),
            )
        })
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
