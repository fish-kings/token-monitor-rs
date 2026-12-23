//! Home's Trends module (upstream `renderHomeTrendsModule`,
//! `homeTrendGhostParts`, `animateHomeHistoryVisuals` and
//! `moveHomeActivityTooltip` in `renderer/app.js`; `home/activityHeatmap.js`,
//! `home/trendTooltip.js`; the heatmap / area-line helpers of
//! `usageCharts.js`; `homeOverview.js` (`patchDailyToday`,
//! `homeTrendSummary`, `longRangePeakDayTokens`, `homeActiveDaysPresentation`,
//! `homeActivityHeatmapLayout`, `homeActivityScrollTarget/Record`);
//! `.home-activity-*` / `.home-trend-*` / `.area-line-*` in `styles.css`).
//!
//! The rolling-year heatmap scrolls sideways (drag or horizontal wheel),
//! follows the newest week unless the user scrolled away, lights the cells
//! under a pointer spotlight and shows the day's tokens; below it the last
//! 45 days draw as a smoothed area line with a crosshair tooltip. Everything
//! lays out from the available width.

use std::cell::RefCell;
use std::time::Instant;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::history::Day;

use crate::app::{DataState, TokenMonitor};
use crate::dashboard::model;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::View;

/// `homeActivityHeatmapLayout()`
const CELL: f32 = 9.;
const GAP: f32 = 3.;
const RADIUS: f32 = 2.;
const PITCH: f32 = CELL + GAP;
/// `heatmapSvg` bottom padding for the month labels.
const BOT_PAD: f32 = 16.;
/// `spotlightRadius: 82`
const SPOTLIGHT: f32 = 82.;
/// `HOME_HISTORY_MOTION_MS`, `HOME_HEATMAP_MOTION_MS`, `HOME_HEAT_CELL_MOTION_MS`.
const HISTORY_MOTION_MS: f32 = 920.;
const HEATMAP_MOTION_MS: f32 = 640.;
const HEAT_CELL_MOTION_MS: f32 = 240.;
/// `areaLineChart` viewBox.
const CHART_W: f32 = 300.;
const CHART_H: f32 = 70.;

/// The module's interaction state (one Home window).
struct Activity {
    /// The applied `scrollLeft`.
    scroll: f32,
    /// `state.homeActivityScrollLeft` / `homeActivityFollowEnd`.
    saved: Option<f32>,
    follow_end: bool,
    /// Drag-to-scroll: pointer x and the scroll it started from.
    drag: Option<(f32, f32)>,
    /// The cell under the pointer (`activeCell`).
    active: Option<String>,
    /// The spotlight centre (svg coordinates) and its eased position.
    spot_target: Option<(f32, f32)>,
    spot_current: (f32, f32),
    /// Whether the pointer is over the scroller, and since when
    /// (`.heat-bright-layer` 180ms fade).
    layer: (bool, Option<Instant>),
    /// `animateChartsOnRender` waiting for a measured layout, then running.
    reveal_pending: bool,
    reveal: Option<(Instant, usize, usize)>,
    /// Last painted geometry (window coordinates).
    origin: Point<Pixels>,
    width: f32,
    viewport: Size<Pixels>,
    /// Measured tooltip sizes (heatmap, trend).
    tip_size: [Size<Pixels>; 2],
    /// Trend tooltip: the selected point, pointer and focus.
    trend_selected: Option<usize>,
    trend_pointer: bool,
    trend_focused: bool,
    trend_bounds: Bounds<Pixels>,
    focus: Option<FocusHandle>,
    /// Ghost pulse clock (`ghost-pending`).
    pulse_epoch: Instant,
}

impl Default for Activity {
    fn default() -> Self {
        Self {
            scroll: 0.,
            saved: None,
            follow_end: true,
            drag: None,
            active: None,
            spot_target: None,
            spot_current: (-200., -200.),
            layer: (false, None),
            reveal_pending: false,
            reveal: None,
            origin: Point::default(),
            width: 0.,
            viewport: size(px(0.), px(0.)),
            tip_size: [size(px(72.), px(30.)); 2],
            trend_selected: None,
            trend_pointer: false,
            trend_focused: false,
            trend_bounds: Bounds::default(),
            focus: None,
            pulse_epoch: Instant::now(),
        }
    }
}

thread_local! {
    static ACTIVITY: RefCell<Activity> = RefCell::new(Activity::default());
}

fn with<R>(f: impl FnOnce(&mut Activity) -> R) -> R {
    ACTIVITY.with(|a| f(&mut a.borrow_mut()))
}

/// `patchDailyToday(daily, todayDate, todayTotal, todayCost, todayUnpricedTokens)`
pub fn patch_daily_today(daily: &[Day], today: &str, tokens: u64, cost: f64, unpriced: u64) -> Vec<Day> {
    let mut rows = daily.to_vec();
    if today.is_empty() {
        return rows;
    }
    match rows.iter_mut().find(|r| r.date.get(..10) == Some(today)) {
        Some(row) => {
            row.tokens = tokens;
            row.cost = cost;
            row.unpriced = unpriced;
        }
        None => rows.push(Day { date: today.to_string(), tokens, cost, unpriced, ..Day::default() }),
    }
    rows
}

/// `homeTrendSummary(points).dates`: first, middle and last.
fn trend_dates(points: &[Day]) -> Vec<String> {
    if points.is_empty() {
        return Vec::new();
    }
    vec![points[0].date.clone(), points[(points.len() - 1) / 2].date.clone(), points[points.len() - 1].date.clone()]
}

/// `homeActiveDaysPresentation(...)`: `(window_is_year, count)`.
fn active_days_presentation(
    requested: &str,
    lifetime: Option<u64>,
    cells: &[model::HeatCell],
    rolling_complete: bool,
) -> (bool, Option<u64>) {
    if requested == "all"
        && let Some(count) = lifetime
    {
        return (false, Some(count));
    }
    let rolling = cells.iter().filter(|c| c.tokens > 0).count() as u64;
    (true, rolling_complete.then_some(rolling))
}

/// `rollingYearHeatmap(daily, { endDate })`: from the first of the month
/// eleven months back.
fn rolling_year(daily: &[Day], today: &str, cost: bool) -> model::Heatmap {
    use chrono::Datelike;
    let end = chrono::NaiveDate::parse_from_str(today, "%Y-%m-%d").unwrap_or_default();
    let months = end.year() * 12 + end.month0() as i32 - 11;
    let start = format!("{:04}-{:02}-01", months.div_euclid(12), months.rem_euclid(12) + 1);
    model::contrib_heatmap(daily, &start, today, cost)
}

/// `compactMonthLabel(label)`: `Intl.DateTimeFormat(locale, { month: 'short' })`.
fn compact_month_label(ym: &str) -> String {
    let month: u32 = ym.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1).clamp(1, 12);
    let lang = crate::i18n::current_language();
    if lang.starts_with("zh") || lang.starts_with("ja") {
        return format!("{month}月");
    }
    if lang.starts_with("ko") {
        return format!("{month}월");
    }
    const ES: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic"];
    const PT: [&str; 12] =
        ["jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez."];
    if lang.starts_with("es") {
        return ES[month as usize - 1].into();
    }
    if lang.starts_with("pt") {
        return PT[month as usize - 1].into();
    }
    chrono::NaiveDate::from_ymd_opt(2000, month, 1).map(|d| d.format("%b").to_string()).unwrap_or_default()
}

/// `trendShortLabel(date, 'date')`: `M/D`.
fn short_label(key: &str) -> String {
    tm_core::history::trend_short_label(key, false)
}

/// `.home-activity-canvas .heat.lvl-N` fills.
fn heat_fill(level: u8) -> Rgba {
    match level {
        0 => alpha(theme::overlay_rgb(), 0.03),
        1 => alpha(theme::chart_heat_rgb(1), 0.18),
        2 => alpha(theme::chart_heat_rgb(2), 0.45),
        3 => alpha(theme::chart_heat_rgb(3), 0.8),
        _ => alpha(theme::chart_heat_rgb(4), 1.),
    }
}

/// `.heat-bright.lvl-N` fills (`--chart-heat-bright-N-rgb`, which follows a
/// custom chart colour and otherwise keeps the shipped bright ramp).
fn bright_fill(level: u8) -> Rgba {
    let custom = theme::chart_rgb() != tm_core::theme_presets::DEFAULT_THEME.chart;
    let ramp = |l: usize, fallback: u32| if custom { theme::chart_heat_rgb(l) } else { fallback };
    match level {
        0 => alpha(theme::overlay_rgb(), 0.12),
        1 => alpha(ramp(1, 0x63b7ff), 0.38),
        2 => alpha(ramp(2, 0x70c4ff), 0.66),
        3 => alpha(ramp(3, 0x92d8ff), 0.9),
        _ => alpha(ramp(4, 0xc8eeff), 1.),
    }
}

/// The spotlight mask (`radialGradient`: 0 → 1, .35 → .62, .75 → 0).
fn spotlight(distance: f32) -> f32 {
    let r = distance / SPOTLIGHT;
    if r <= 0.35 {
        1. - (1. - 0.62) * r / 0.35
    } else if r <= 0.75 {
        0.62 * (1. - (r - 0.35) / 0.4)
    } else {
        0.
    }
}

/// `homeActivityScrollRecord`: `(scrollLeft, followEnd)`, or nothing before
/// the heatmap overflows.
fn scroll_record(left: f32, max: f32) -> Option<(f32, bool)> {
    if max <= 0. {
        return None;
    }
    let left = left.clamp(0., max);
    Some((left, left >= max - 2.))
}

/// `homeActivityScrollTarget`
fn scroll_target(max: f32, follow_end: bool, saved: Option<f32>) -> f32 {
    match saved {
        Some(saved) if !follow_end && saved.is_finite() => saved.clamp(0., max.max(0.)),
        _ => max.max(0.),
    }
}

fn ease(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.22, 1.0, 0.36, 1.0, t.clamp(0., 1.))
}

/// One line of chart text with its top-left at `origin`.
fn paint_text(window: &mut Window, cx: &mut App, text: &str, origin: Point<Pixels>, size: Pixels, color: Rgba) {
    let run = TextRun {
        len: text.len(),
        font: Font { family: theme::ui_font(), ..Font::default() },
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None);
    let _ = shaped.paint(origin, size * 1.2, TextAlign::Left, None, window, cx);
}

/// `areaLineChart(points, { width: 300, height: 70, pad 4/3/4/3, curve })`
/// point positions in viewBox units.
fn area_points(points: &[Day]) -> Vec<(f32, f32)> {
    let (pad_top, pad_right, pad_bottom, pad_left) = (4., 3., 4., 3.);
    let max = points.iter().map(|p| p.tokens).max().unwrap_or(0).max(1) as f32;
    let inner_w = (CHART_W - pad_left - pad_right).max(0.);
    let inner_h = (CHART_H - pad_top - pad_bottom).max(0.);
    let n = points.len();
    points
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let x = pad_left + if n <= 1 { inner_w / 2. } else { inner_w * i as f32 / (n - 1) as f32 };
            (x, pad_top + inner_h - inner_h * p.tokens as f32 / max)
        })
        .collect()
}

/// `smoothLinePath(points)` (straight below three points) into `builder`.
fn line_path(builder: &mut PathBuilder, pts: &[Point<Pixels>]) {
    builder.move_to(pts[0]);
    if pts.len() < 3 {
        for p in &pts[1..] {
            builder.line_to(*p);
        }
        return;
    }
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        let c1 = point(p1.x + (p2.x - p0.x) / 6., p1.y + (p2.y - p0.y) / 6.);
        let c2 = point(p2.x - (p3.x - p1.x) / 6., p2.y - (p3.y - p1.y) / 6.);
        builder.cubic_bezier_to(p2, c1, c2);
    }
}

/// `.home-activity-tooltip`
fn tooltip(index: usize, count: String, cost: Option<String>, date: String) -> Div {
    div()
        .on_children_prepainted(move |bounds, window, _| {
            if let Some(b) = bounds.first() {
                let changed = with(|a| {
                    let old = a.tip_size[index];
                    a.tip_size[index] = b.size;
                    old != b.size
                });
                if changed {
                    window.request_animation_frame();
                }
            }
        })
        .child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.))
                .min_w(px(72.))
                .py(px(6.))
                .px(px(9.))
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.16))
                .rounded(px(8.))
                .bg(alpha(theme::panel_rgb(), 0.58))
                .shadow(vec![BoxShadow::new(px(0.), px(10.), rgba(0x0000002e).into()).blur_radius(px(24.))])
                .text_color(theme::text())
                .text_size(ts(10.))
                .line_height(relative(1.1))
                .whitespace_nowrap()
                .child(
                    div()
                        .flex()
                        .items_baseline()
                        .gap(px(4.))
                        .font_weight(FontWeight::BOLD)
                        .child(div().text_color(theme::number()).font_features(tabular_nums()).child(count))
                        .child(div().text_color(theme::muted()).font_weight(FontWeight::MEDIUM).child("tokens")),
                )
                .children(
                    cost.map(|c| {
                        div().text_color(theme::muted()).font_features(tabular_nums()).text_size(ts(9.)).child(c)
                    }),
                )
                .child(div().text_color(theme::muted()).font_weight(FontWeight::MEDIUM).text_size(ts(9.)).child(date)),
        )
}

impl TokenMonitor {
    /// `renderHomeTrendsModule()` (and its ghost while there is no history).
    pub(super) fn home_trends_module(&mut self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_demo_history();
        let enabled = self.settings.history_enabled;
        let history = self.trends.history.clone();
        let raw = history.as_ref().map(|h| h.daily.clone()).unwrap_or_default();
        let active_days = history.as_ref().map(|h| h.summary.active_days).unwrap_or(0);
        if loading {
            // Before the first snapshot the module waits on it.
            return self.home_trends_ghost(&t("home.usageCollecting"), true, false, cx);
        }
        if !enabled || (raw.is_empty() && active_days == 0) {
            let pending = enabled && (self.trends.pending || matches!(self.data, DataState::Loading));
            let reason = t(if !enabled {
                "home.historyDisabled"
            } else if pending {
                "home.historyLoading"
            } else {
                "home.noHistory"
            });
            return self.home_trends_ghost(&reason, pending, !enabled, cx);
        }

        let today = tm_collector::graph::local_today_key();
        let live = &self.summary.today.totals;
        let points = patch_daily_today(&raw, &today, live.tokens, live.cost_usd, live.unpriced);
        let heat = rolling_year(&points, &today, self.settings.heatmap_metric != "tokens");
        let (year, count) = active_days_presentation(
            &self.settings.home_active_days_window,
            history.as_ref().map(|h| h.summary.active_days),
            &heat.cells,
            history.is_some(),
        );
        let meta = count.map(|n| {
            t_with(if year { "home.activeDaysYear" } else { "home.activeDays" }, &[("count", &n.to_string())])
                .to_string()
        });
        let line_points: Vec<Day> = points[points.len().saturating_sub(45)..].to_vec();
        let peak = history
            .as_ref()
            .map(|h| h.summary.peak_day_tokens)
            .unwrap_or(0)
            .max(points.iter().map(|p| p.tokens).max().unwrap_or(0));
        // `animateChartsOnRender`: Home's first render and each switch back to
        // it (the same flag the Trends bars consume).
        if self.trends.drawn.is_none() {
            self.trends.drawn = Some(("home".into(), Default::default(), Instant::now()));
            with(|a| a.reveal_pending = !theme::reduce_motion());
        }
        let focus = with(|a| a.focus.get_or_insert_with(|| cx.focus_handle().tab_stop(true)).clone());

        let activity = self.home_activity_scroll(heat, cx);
        let trend_head = div()
            .flex()
            .min_w_0()
            .items_baseline()
            .justify_between()
            .gap(px(8.))
            .mt(px(4.))
            .text_color(theme::text())
            .text_size(ts(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(relative(1.2))
            .child(t("home.trend").to_uppercase())
            .child(
                div()
                    .truncate()
                    .text_size(ts(10.))
                    .font_weight(FontWeight::NORMAL)
                    .text_color(theme::muted())
                    .font_features(tabular_nums())
                    .child(t_with("home.peakTokens", &[("value", &tm_core::device::compact_tokens(peak))])),
            );
        let chart = self.home_trend_chart(&line_points, focus.clone(), cx);
        let dates = trend_dates(&line_points);
        let date_row = div()
            .flex()
            .min_w_0()
            .mt(px(-1.))
            .text_color(theme::muted())
            .text_size(ts(9.))
            .line_height(relative(1.))
            .font_features(tabular_nums())
            .children(dates.iter().enumerate().map(|(i, d)| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .when(i == 1, |el| el.text_center())
                    .when(i == 2, |el| el.text_right())
                    .child(short_label(d))
            }));
        let key_points = line_points.clone();
        let body = div()
            .id("home-trends-body")
            .flex()
            .flex_col()
            .gap(px(7.))
            .min_w_0()
            .track_focus(&focus)
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                // `homeModuleShell` keydown and `trendTooltip` arrows.
                let n = key_points.len();
                let key = ev.keystroke.key.as_str();
                if key == "enter" || key == "space" {
                    this.set_view(View::Trends, true, cx);
                    return;
                }
                if n == 0 {
                    return;
                }
                let index = with(|a| {
                    let selected = a.trend_selected.unwrap_or(n - 1);
                    match key {
                        "left" => Some(selected.saturating_sub(1)),
                        "right" => Some((selected + 1).min(n - 1)),
                        "home" => Some(0),
                        "end" => Some(n - 1),
                        _ => None,
                    }
                });
                if let Some(index) = index {
                    with(|a| {
                        a.trend_selected = Some(index);
                        a.trend_pointer = false;
                        a.trend_focused = true;
                    });
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(activity)
            .child(trend_head)
            .child(chart)
            .child(date_row);
        self.home_module_shell("trends", "home.activity", View::Trends, meta, body, cx)
    }

    /// `homeGhostModule('trends', …)` with `homeTrendGhostParts()`.
    fn home_trends_ghost(&mut self, reason: &str, pending: bool, disabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let today = tm_collector::graph::local_today_key();
        let heat = rolling_year(&[], &today, true);
        let width = heat.weeks as f32 * PITCH - GAP;
        let months = heat.month_labels.clone();
        let cells = heat.cells.clone();
        // `ghost-pending`: 1.4s ease-in-out alternate to 0.45.
        let pulse = if pending && !theme::reduce_motion() {
            crate::shell::request_frame();
            let phase = (with(|a| a.pulse_epoch.elapsed().as_secs_f32()) / 1.4) % 2.;
            let p = if phase > 1. { 2. - phase } else { phase };
            1. - 0.55 * (0.5 - 0.5 * (p * std::f32::consts::PI).cos())
        } else {
            1.
        };
        // `.ghost-list` mask: opaque to 35% of its height, then down to 0.3.
        let mask = |y: f32, total: f32| {
            let r = (y / total).clamp(0., 1.);
            if r <= 0.35 { 1. } else { 1. - 0.7 * (r - 0.35) / 0.65 }
        };
        let total = 90. + 22. + 70. + 10.;
        let grid = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                // `.home-ghost-activity`: the newest months sit at the end.
                let ox = bounds.origin.x + bounds.size.width - px(width);
                let oy = bounds.origin.y;
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    for c in &cells {
                        let y = c.row as f32 * PITCH;
                        let mut color = heat_fill(0);
                        color.a *= mask(y + CELL / 2., total);
                        let mut q = fill(
                            Bounds::new(point(ox + px(c.col as f32 * PITCH), oy + px(y)), size(px(CELL), px(CELL))),
                            color,
                        );
                        q.corner_radii = Corners::all(px(RADIUS));
                        window.paint_quad(q);
                    }
                    let mut label = alpha(theme::line_rgb(), 0.5);
                    label.a *= mask(93., total);
                    for (col, ym) in &months {
                        let at = point(ox + px(*col as f32 * PITCH), oy + px(7. * PITCH - GAP + 12.) - ts(9.) * 0.95);
                        paint_text(window, cx, &compact_month_label(ym), at, ts(9.), label);
                    }
                });
            },
        )
        .w_full()
        .h(px(7. * PITCH - GAP + BOT_PAD));
        let ghost_bar = |w: f32| div().w(px(w)).h(px(6.)).rounded(px(4.)).bg(alpha(theme::line_rgb(), 0.09));
        let list = div()
            .flex()
            .flex_col()
            .gap(px(7.))
            .opacity(pulse)
            .child(div().min_h(px(90.)).mt(px(1.)).overflow_hidden().child(grid))
            .child(
                div()
                    .mt(px(4.))
                    .text_color(theme::text())
                    .text_size(ts(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .opacity(mask(100., total))
                    .child(t("home.trend").to_uppercase()),
            )
            .child(
                // `.home-ghost-plot`
                div()
                    .h(px(70.))
                    .border_b_1()
                    .border_color(alpha(theme::line_rgb(), 0.12))
                    .bg(linear_gradient(
                        0.,
                        linear_color_stop(alpha(theme::line_rgb(), 0.06), 0.),
                        linear_color_stop(alpha(theme::line_rgb(), 0.), 0.7),
                    ))
                    .opacity(mask(145., total)),
            )
            .child(
                div()
                    .flex()
                    .mt(px(-1.))
                    .opacity(mask(185., total))
                    .child(div().flex_1().child(ghost_bar(24.)))
                    .child(div().flex_1().flex().justify_center().child(ghost_bar(24.)))
                    .child(div().flex_1().flex().justify_end().child(ghost_bar(24.))),
            );
        let action = disabled.then(|| {
            // `.home-module-empty-action` → `openTrendCollectionSettings()`
            div()
                .id("home-trends-enable-history")
                .test_support()
                .flex()
                .items_center()
                .h(px(18.))
                .px(px(7.))
                .rounded(px(5.))
                .border_1()
                .border_color(alpha(theme::accent_rgb(), 0.24))
                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                .text_color(theme::accent())
                .text_size(ts(10.))
                .cursor_pointer()
                .child(t("home.enableHistory"))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    cx.stop_propagation();
                    this.view_menu_open = false;
                    this.settings_open = true;
                    this.open_settings_panel(window, cx);
                    this.settings_panel.expanded = Some(crate::settings_panel::Section::Collection);
                    cx.notify();
                }))
                .into_any_element()
        });
        self.home_module_shell_with("trends", "home.activity", View::Trends, Some(reason.to_string()), action, list, cx)
    }

    /// `.home-activity-scroll` with the heatmap canvas and its tooltip.
    fn home_activity_scroll(&mut self, heat: model::Heatmap, cx: &mut Context<Self>) -> AnyElement {
        let svg_w = if heat.weeks > 0 { heat.weeks as f32 * PITCH - GAP } else { 0. };
        let svg_h = 7. * PITCH - GAP;
        let cells = heat.cells.clone();
        let months = heat.month_labels.clone();
        let hit_cells = heat.cells.clone();
        let canvas_el = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let width = f32::from(bounds.size.width);
                let max = (svg_w - width).max(0.);
                let now = Instant::now();
                let (scroll, active, layer_alpha, spot, reveal) = with(|a| {
                    a.origin = bounds.origin;
                    a.viewport = window.viewport_size();
                    if a.drag.is_none() {
                        // `restore()` after every layout.
                        a.scroll = scroll_target(max, a.follow_end, a.saved);
                    }
                    a.width = width;
                    if a.reveal_pending && width > 0. {
                        // `animateHomeHistoryVisuals`: the visible columns.
                        let first = (a.scroll / PITCH).floor().max(0.) as usize;
                        let last = (((a.scroll + width) / PITCH).ceil() as usize).saturating_sub(1).max(first);
                        a.reveal = Some((now, first, last));
                        a.reveal_pending = false;
                    }
                    // Spotlight easing (0.32 per frame).
                    if let Some(target) = a.spot_target {
                        let (dx, dy) = (target.0 - a.spot_current.0, target.1 - a.spot_current.1);
                        if dx.abs() < 0.12 && dy.abs() < 0.12 {
                            a.spot_current = target;
                        } else {
                            a.spot_current = (a.spot_current.0 + dx * 0.32, a.spot_current.1 + dy * 0.32);
                            window.request_animation_frame();
                        }
                    }
                    let layer_alpha = match a.layer {
                        (on, Some(at)) => {
                            let p = (at.elapsed().as_secs_f32() * 1000. / 180.).min(1.);
                            if p < 1. {
                                window.request_animation_frame();
                            }
                            if on { p } else { 1. - p }
                        }
                        (on, None) => on as u8 as f32,
                    };
                    let spot = a.spot_target.map(|_| a.spot_current);
                    (a.scroll, a.active.clone(), layer_alpha, spot, a.reveal)
                });
                let ox = bounds.origin.x - px(scroll);
                let oy = bounds.origin.y;
                let mut reveal_running = false;
                let column_alpha = |col: usize, reveal_running: &mut bool| -> f32 {
                    let Some((start, first, last)) = reveal else { return 1. };
                    if col < first || col > last {
                        return 1.;
                    }
                    let delay = (HEATMAP_MOTION_MS - HEAT_CELL_MOTION_MS) / (last - first).max(1) as f32;
                    let elapsed = now.duration_since(start).as_secs_f32() * 1000. - (col - first) as f32 * delay;
                    let p = (elapsed / HEAT_CELL_MOTION_MS).clamp(0., 1.);
                    if p < 1. {
                        *reveal_running = true;
                    }
                    ease(p)
                };
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let rect = |c: &model::HeatCell| {
                        Bounds::new(
                            point(ox + px(c.col as f32 * PITCH), oy + px(c.row as f32 * PITCH)),
                            size(px(CELL), px(CELL)),
                        )
                    };
                    // `.is-scrolled`: a 9px fade at the left edge.
                    let edge = |b: &Bounds<Pixels>| {
                        if scroll <= 2. {
                            return 1.;
                        }
                        (f32::from(b.center().x - bounds.origin.x) / 9.).clamp(0., 1.)
                    };
                    for c in &cells {
                        let b = rect(c);
                        let k = column_alpha(c.col, &mut reveal_running) * edge(&b);
                        let is_active = active.as_deref() == Some(c.date.as_str());
                        if is_active {
                            // `#homeActivityHeatGlow`: two heat-2 drop shadows.
                            let glow = |a: f32, blur: f32| {
                                BoxShadow::new(px(0.), px(0.), alpha(theme::chart_heat_rgb(2), a * k).into())
                                    .blur_radius(px(blur))
                            };
                            window.paint_drop_shadows(b, Corners::all(px(RADIUS)), &[glow(0.95, 4.2), glow(0.42, 8.4)]);
                        }
                        let mut color = heat_fill(c.intensity);
                        color.a *= k;
                        let mut q = fill(b, color);
                        q.corner_radii = Corners::all(px(RADIUS));
                        if is_active {
                            q.border_widths = Edges::all(px(1.));
                            q.border_color = alpha(theme::line_rgb(), 0.9 * k).into();
                        }
                        window.paint_quad(q);
                    }
                    // `.heat-bright-layer` under the spotlight mask.
                    if let Some((sx, sy)) = spot
                        && layer_alpha > 0.
                    {
                        for c in &cells {
                            let cx_ = c.col as f32 * PITCH + CELL / 2.;
                            let cy_ = c.row as f32 * PITCH + CELL / 2.;
                            let m = spotlight((cx_ - sx).hypot(cy_ - sy));
                            if m <= 0. {
                                continue;
                            }
                            let b = rect(c);
                            let mut color = bright_fill(c.intensity);
                            color.a *= m * layer_alpha * edge(&b);
                            let mut q = fill(b, color);
                            q.corner_radii = Corners::all(px(RADIUS));
                            window.paint_quad(q);
                        }
                    }
                    // `.heat-month`: below the grid, left-anchored at its column.
                    let label = alpha(theme::line_rgb(), 0.5);
                    for (col, ym) in &months {
                        let at = point(ox + px(*col as f32 * PITCH), oy + px(svg_h + 12.) - ts(9.) * 0.95);
                        paint_text(window, cx, &compact_month_label(ym), at, ts(9.), label);
                    }
                });
                if reveal_running {
                    window.request_animation_frame();
                } else if reveal.is_some() {
                    with(|a| a.reveal = None);
                }
                let dragging = with(|a| a.drag.is_some());
                window.set_cursor_style(if dragging { CursorStyle::ClosedHand } else { CursorStyle::Arrow }, &hitbox);

                let origin = bounds.origin;
                let to_svg = move |p: Point<Pixels>, scroll: f32| {
                    (f32::from(p.x - origin.x) + scroll, f32::from(p.y - origin.y))
                };
                let cells = hit_cells.clone();
                // `showAtPoint`: spotlight and the cell under the pointer.
                let show_at = move |p: Point<Pixels>| {
                    with(|a| {
                        if a.drag.is_some() {
                            a.active = None;
                            a.spot_target = None;
                            return;
                        }
                        let (x, y) = to_svg(p, a.scroll);
                        if a.spot_target.is_none() {
                            a.spot_current = (x, y);
                        }
                        a.spot_target = Some((x, y));
                        let (col, row) = ((x / PITCH).floor(), (y / PITCH).floor());
                        let inside = x >= 0. && y >= 0. && x - col * PITCH <= CELL && y - row * PITCH <= CELL;
                        a.active = inside
                            .then(|| cells.iter().find(|c| c.col == col as usize && c.row == row as usize))
                            .flatten()
                            .map(|c| c.date.clone());
                        if a.active.is_none() {
                            // `hide()` resets the spotlight too.
                            a.spot_target = None;
                            a.spot_current = (-200., -200.);
                        }
                    });
                };
                let hide = || {
                    with(|a| {
                        a.active = None;
                        a.spot_target = None;
                        a.spot_current = (-200., -200.);
                    })
                };
                let h = hitbox.clone();
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !h.is_hovered(window) {
                        return;
                    }
                    // The scroller swallows clicks (no jump to Trends).
                    cx.stop_propagation();
                    if ev.button != MouseButton::Left {
                        return;
                    }
                    with(|a| a.drag = Some((f32::from(ev.position.x), a.scroll)));
                    hide();
                    window.refresh();
                });
                let h = hitbox.clone();
                let show = show_at.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let hovered = h.is_hovered(window);
                    let dragged = with(|a| {
                        let Some((x0, left)) = a.drag else { return false };
                        let next = (left - (f32::from(ev.position.x) - x0)).clamp(0., max);
                        if next != a.scroll {
                            a.scroll = next;
                            if let Some((l, follow)) = scroll_record(next, max) {
                                a.saved = Some(l);
                                a.follow_end = follow;
                            }
                        }
                        true
                    });
                    let entered = with(|a| {
                        if a.layer.0 != hovered {
                            a.layer = (hovered, Some(Instant::now()));
                            true
                        } else {
                            false
                        }
                    });
                    if hovered {
                        show(ev.position);
                    } else if entered || dragged {
                        // `pointerleave`
                        hide();
                    } else {
                        return;
                    }
                    window.refresh();
                });
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || ev.button != MouseButton::Left {
                        return;
                    }
                    if with(|a| a.drag.take()).is_some() {
                        cx.stop_propagation();
                        window.refresh();
                    }
                });
                let h = hitbox.clone();
                window.on_mouse_event(move |ev: &ScrollEvent, phase, window, _| {
                    if phase != DispatchPhase::Bubble || !h.is_hovered(window) {
                        return;
                    }
                    // `overflow-x: auto`: the horizontal part scrolls the
                    // heatmap; the vertical part stays with the Home panel.
                    let dx = match ev.delta {
                        ScrollDelta::Pixels(d) => -f32::from(d.x),
                        ScrollDelta::Lines(d) => -d.x * 16.,
                    };
                    if dx == 0. {
                        return;
                    }
                    with(|a| {
                        let next = (a.scroll + dx).clamp(0., max);
                        if next != a.scroll {
                            a.scroll = next;
                            if let Some((l, follow)) = scroll_record(next, max) {
                                a.saved = Some(l);
                                a.follow_end = follow;
                            }
                        }
                    });
                    hide();
                    window.refresh();
                });
            },
        )
        .w_full()
        .h(px(svg_h + BOT_PAD));

        // The tooltip, from the last painted geometry (`moveHomeActivityTooltip`).
        let tip = with(|a| {
            let date = a.active.clone()?;
            let cell = heat.cells.iter().find(|c| c.date == date)?;
            let left = a.origin.x - px(a.scroll) + px(cell.col as f32 * PITCH);
            let top = a.origin.y + px(cell.row as f32 * PITCH);
            let (w, hgt) = (f32::from(a.tip_size[0].width), f32::from(a.tip_size[0].height));
            let (vw, vh) = (f32::from(a.viewport.width), f32::from(a.viewport.height));
            let (gap, pad) = (9., 6.);
            let desired = f32::from(left) + CELL / 2.;
            let x = desired.min(vw - pad - w / 2.).max(pad + w / 2.);
            let above = f32::from(top) - hgt - gap;
            let y = if above >= pad { above } else { (vh - pad - hgt).min(f32::from(top) + CELL + gap) };
            Some((point(px(x - w / 2.), px(y)), cell.tokens, date))
        });
        let mut scroll = div()
            .id("home-activity-scroll")
            .test_support()
            .w_full()
            .min_h(px(90.))
            .mt(px(1.))
            .overflow_hidden()
            .child(canvas_el);
        if let Some((at, tokens, date)) = tip {
            scroll = scroll.child(
                deferred(anchored().position(at).child(tooltip(
                    0,
                    tm_core::device::compact_tokens(tokens),
                    None,
                    date,
                )))
                .with_priority(5),
            );
        }
        let _ = cx;
        scroll.into_any_element()
    }

    /// `.home-trend-plot` / `.home-area-chart` with the crosshair, marker
    /// and `homeTrendTooltip`.
    fn home_trend_chart(&mut self, points: &[Day], focus: FocusHandle, _cx: &mut Context<Self>) -> AnyElement {
        let model = area_points(points);
        let n = model.len();
        let reveal = with(|a| a.reveal.map(|(start, _, _)| start));
        let wipe = match reveal {
            Some(start) if !theme::reduce_motion() => {
                let p = (start.elapsed().as_secs_f32() * 1000. / HISTORY_MOTION_MS).clamp(0., 1.);
                if p < 1. {
                    crate::shell::request_frame();
                }
                ease(p)
            }
            _ => 1.,
        };
        let paint_model = model.clone();
        let chart = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, _| {
                let focused = focus.is_focused(window);
                let selected = with(|a| {
                    a.trend_bounds = bounds;
                    // `focusin` selects the last (or kept) point; `focusout`
                    // dismisses unless the pointer holds it.
                    if focused && !a.trend_focused {
                        a.trend_focused = true;
                        if a.trend_selected.is_none() && n > 0 {
                            a.trend_selected = Some(n - 1);
                        }
                    } else if !focused && a.trend_focused {
                        a.trend_focused = false;
                        if !a.trend_pointer {
                            a.trend_selected = None;
                        }
                    }
                    a.trend_selected.filter(|i| *i < n)
                });
                let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
                let at = |(x, y): (f32, f32)| {
                    point(bounds.origin.x + px(x / CHART_W * w), bounds.origin.y + px(y / CHART_H * h))
                };
                if n > 0 {
                    let pts: Vec<Point<Pixels>> = paint_model.iter().map(|p| at(*p)).collect();
                    // The line and its fill wipe in together (`clip-path` inset).
                    let clip = Bounds::new(bounds.origin, size(px(w * wipe), bounds.size.height));
                    window.with_content_mask(Some(ContentMask { bounds: clip }), |window| {
                        let baseline = at((0., CHART_H - 4.)).y;
                        let mut area = PathBuilder::fill();
                        line_path(&mut area, &pts);
                        area.line_to(point(pts[n - 1].x, baseline));
                        area.line_to(point(pts[0].x, baseline));
                        area.close();
                        if let Ok(path) = area.build() {
                            window.paint_path(
                                path,
                                linear_gradient(
                                    180.,
                                    linear_color_stop(alpha(theme::chart_rgb(), 0.22), 0.),
                                    linear_color_stop(alpha(theme::chart_rgb(), 0.), 1.),
                                ),
                            );
                        }
                        let mut line = PathBuilder::stroke(px(2.));
                        line_path(&mut line, &pts);
                        if let Ok(path) = line.build() {
                            window.paint_path(path, theme::chart());
                        }
                    });
                    if let Some(i) = selected {
                        // `.home-trend-crosshair` (1px dashed) and `.home-trend-marker`.
                        let x = pts[i].x;
                        let mut y = bounds.origin.y;
                        let dash = alpha(theme::chart_rgb(), 0.55);
                        while y < bounds.origin.y + bounds.size.height {
                            let seg = px(3.).min(bounds.origin.y + bounds.size.height - y);
                            window.paint_quad(fill(Bounds::new(point(x, y), size(px(1.), seg)), dash));
                            y += px(6.);
                        }
                        let mut q = fill(Bounds::centered_at(pts[i], size(px(7.), px(7.))), theme::chart());
                        q.corner_radii = Corners::all(px(3.5));
                        q.border_widths = Edges::all(px(1.));
                        q.border_color = gpui_kit::rgb(theme::panel_rgb()).into();
                        window.paint_quad(q);
                    }
                }
                // `pointerenter` / `pointermove` → `showAt(clientX)`; `pointerleave` → hide.
                let h = hitbox.clone();
                let model = paint_model.clone();
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, _| {
                    if phase != DispatchPhase::Bubble || model.is_empty() {
                        return;
                    }
                    let hovered = h.is_hovered(window);
                    let changed = with(|a| {
                        if !hovered {
                            if !a.trend_pointer {
                                return false;
                            }
                            a.trend_pointer = false;
                            a.trend_focused = false;
                            a.trend_selected = None;
                            return true;
                        }
                        let x = f32::from(ev.position.x - bounds.origin.x) / w.max(1.) * CHART_W;
                        let (first, last) = (model[0].0, model[model.len() - 1].0);
                        let index = if last == first {
                            0
                        } else {
                            (((x - first) / (last - first) * (model.len() - 1) as f32).round().max(0.) as usize)
                                .min(model.len() - 1)
                        };
                        let changed = a.trend_selected != Some(index) || !a.trend_pointer;
                        a.trend_pointer = true;
                        a.trend_selected = Some(index);
                        changed
                    });
                    if changed {
                        window.refresh();
                    }
                });
                let h = hitbox.clone();
                window.on_mouse_event(move |_: &ScrollEvent, phase, window, _| {
                    // The panel scrolling hides the tooltip.
                    if phase == DispatchPhase::Capture && h.is_hovered(window) {
                        with(|a| {
                            a.trend_pointer = false;
                            a.trend_selected = None;
                        });
                        window.refresh();
                    }
                });
            },
        )
        .size_full();

        let exact = self.settings.show_exact_home_trend_tokens;
        let tip = with(|a| {
            let i = a.trend_selected.filter(|i| *i < n)?;
            let day = &points[i];
            let b = a.trend_bounds;
            let (px_, py_) = model[i];
            let ax = f32::from(b.origin.x) + px_ / CHART_W * f32::from(b.size.width);
            let ay = f32::from(b.origin.y) + py_ / CHART_H * f32::from(b.size.height);
            let (w, hgt) = (f32::from(a.tip_size[1].width), f32::from(a.tip_size[1].height));
            let (vw, vh) = (f32::from(a.viewport.width), f32::from(a.viewport.height));
            let (pad, gap) = (6., 9.);
            let x = (ax - w / 2.).min(vw - pad - w).max(pad);
            let above = ay - gap - hgt;
            let y = (if above >= pad { above } else { ay + gap }).min(vh - pad - hgt).max(pad);
            Some((point(px(x.round()), px(y.round())), day.clone()))
        });
        let mut plot =
            div().id("home-area-chart").test_support().relative().w_full().h(px(70.)).min_h(px(56.)).child(chart);
        if let Some((at, day)) = tip {
            let count =
                if exact { tm_core::format::number(day.tokens) } else { tm_core::device::compact_tokens(day.tokens) };
            // `compactUsageCostLabel(cost, unpricedTokens)`
            let cost = if day.unpriced > 0 {
                if day.cost > 0. { format!("{} + ?", tm_core::currency::format_active(day.cost)) } else { "—".into() }
            } else {
                tm_core::currency::format_active(day.cost)
            };
            plot = plot.child(
                deferred(anchored().position(at).child(tooltip(1, count, Some(cost), day.date))).with_priority(5),
            );
        }
        plot.into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn patches_today() {
        let daily = vec![Day { date: "2026-12-22".into(), tokens: 5, ..Day::default() }];
        let rows = patch_daily_today(&daily, "2026-12-23", 9, 1.5, 0);
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[1].tokens, rows[1].cost), (9, 1.5));
        let rows = patch_daily_today(&rows, "2026-12-22", 7, 0., 3);
        assert_eq!((rows[0].tokens, rows[0].unpriced), (7, 3));
    }

    #[::core::prelude::v1::test]
    fn scroll_follows_the_end() {
        assert_eq!(scroll_target(100., true, Some(10.)), 100.);
        assert_eq!(scroll_target(100., false, Some(140.)), 100.);
        assert_eq!(scroll_target(100., false, Some(10.)), 10.);
        assert_eq!(scroll_record(99., 100.), Some((99., true)));
        assert_eq!(scroll_record(50., 100.), Some((50., false)));
        assert_eq!(scroll_record(5., 0.), None);
    }

    #[::core::prelude::v1::test]
    fn active_days_window() {
        let cells = vec![
            model::HeatCell { date: "a".into(), intensity: 1, tokens: 3, cost: 0., col: 0, row: 0 },
            model::HeatCell { date: "b".into(), intensity: 0, tokens: 0, cost: 0., col: 0, row: 1 },
        ];
        assert_eq!(active_days_presentation("all", Some(40), &cells, true), (false, Some(40)));
        assert_eq!(active_days_presentation("year", Some(40), &cells, true), (true, Some(1)));
        assert_eq!(active_days_presentation("year", None, &cells, false), (true, None));
    }

    #[::core::prelude::v1::test]
    fn spotlight_stops() {
        assert_eq!(spotlight(0.), 1.);
        assert!((spotlight(SPOTLIGHT * 0.35) - 0.62).abs() < 1e-5);
        assert_eq!(spotlight(SPOTLIGHT), 0.);
    }

    #[::core::prelude::v1::test]
    fn area_points_fit_the_viewbox() {
        let days: Vec<Day> = (0..3).map(|i| Day { tokens: i * 10, ..Day::default() }).collect();
        let p = area_points(&days);
        assert_eq!(p[0], (3., 66.));
        assert_eq!(p[2], (297., 4.));
    }
}
