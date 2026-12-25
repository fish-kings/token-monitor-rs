//! Trends view: the daily/monthly token bars and activity stat cards
//! (upstream `renderTrends`, `bindTrendTooltip` and `trendsGhostNodes` in
//! `renderer/app.js`, `usageCharts.sparklinePreview`, `.trends-*` in
//! `styles.css`). Clicking the chart or the ↗ hint opens the Dashboard
//! (rendered in the main window, `src/dashboard/`).
//!
//! History comes from the resident collector (`tm_collector::runtime`):
//! a full graph on startup and every six hours (or after a Full scan, a
//! pricing change or an Amp import), Today's bucket on the History interval —
//! the reconciliation upstream's collector does. Demo mode builds a demo
//! history instead.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::graph::local_today_key;
use tm_core::PeriodKind;
use tm_core::history::{self, History, TrendSeries};

use crate::app::{DataState, TokenMonitor};
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;

#[derive(Default)]
pub struct TrendsState {
    /// Normalized history: the collector's latest graph (or the demo).
    pub history: Option<History>,
    /// The collector has not delivered a graph yet.
    pub pending: bool,
    pub error: Option<SharedString>,
    /// Bar under the pointer (the tooltip's selection).
    pub hovered: Option<usize>,
    /// `animateTrendBarsFrom`: the running bar motion.
    pub motion: Option<BarMotion>,
    /// What the last frame drew: series signature, per-key fractions, when.
    pub drawn: Option<(String, std::collections::HashMap<String, f32>, std::time::Instant)>,
}

/// The bars' entry / retarget motion (`scaleY(from)` → 1, 420ms
/// `cubic-bezier(0.22, 1, 0.36, 1)`, new bars staggered 14ms apart).
pub struct BarMotion {
    pub started: std::time::Instant,
    /// The previous fraction of each key; `None` = grow from zero.
    pub from: Option<std::collections::HashMap<String, f32>>,
}

impl TokenMonitor {
    /// Demo mode: a history shaped like the demo totals.
    pub(crate) fn ensure_demo_history(&mut self) {
        if !crate::app::demo_mode_requested() || self.trends.history.is_some() || !self.settings.history_enabled {
            return;
        }
        let month = self.summary.month.totals.tokens;
        let today = self.summary.today.totals.tokens;
        let today_key = local_today_key();
        let graph = history::demo_graph(&today_key, month, today);
        self.trends.history = Some(history::normalize_history(&graph, &today_key, history::DEFAULT_CAP_DAYS));
        self.usage_revision += 1;
    }

    /// `#trendsPanel`
    pub(crate) fn render_trends(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_demo_history();
        let today_key = local_today_key();
        let today_total = self.summary.today.totals.tokens;
        let series = self
            .trends
            .history
            .as_ref()
            .map(|h| history::trend_series(h, self.period, &today_key, today_total))
            .filter(|s| !s.points.is_empty());

        // `.trends-panel`
        let panel = div().flex_1().min_h_0().flex().flex_col().gap(px(10.)).pr(px(2.)).overflow_hidden();
        let (Some(series), Some(history)) = (series, self.trends.history.as_ref()) else {
            let pending =
                self.settings.history_enabled && (self.trends.pending || matches!(self.data, DataState::Loading));
            let reason: SharedString = match (&self.trends.error, pending) {
                (Some(error), false) => error.clone(),
                (_, true) => t(self.scanner_message_key().unwrap_or("home.historyLoading")),
                _ => t("trends.empty"),
            };
            return panel.children(trends_ghost(reason)).into_any_element();
        };
        let mut stats = history::activity_stats(history, self.period, &today_key);
        // A fixed range keeps the lifetime days/streak; its active time and
        // peak describe the selected range (`activityStatsForPeriod`).
        if let Some(range) = tm_core::ranges::history_range(
            history,
            self.period,
            &today_key,
            self.week_starts_on,
            Some(&self.summary.today),
        ) {
            stats.active_time_ms = range.summary.active_time_ms;
            stats.peak_day_tokens = range.summary.peak_day_tokens;
        }
        let first = history::trend_short_label(&series.points[0].key, series.monthly);
        let last = history::trend_short_label(&series.points[series.points.len() - 1].key, series.monthly);
        let cards = [
            (tm_core::format::number(stats.active_days), t("trends.activeDays")),
            (tm_core::format::number(stats.current_streak), t("trends.currentStreak")),
            (history::format_active_duration(stats.active_time_ms), t("trends.activeTime")),
            (history::format_compact(stats.peak_day_tokens as f64), t("trends.peakDay")),
        ];

        panel
            .child(
                // `.trends-cap`
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .text_size(theme::ts(11.))
                    .opacity(0.6)
                    .child(TrendSeries::range_label(self.period).to_uppercase())
                    .child(
                        // `.trends-open-hint`
                        div()
                            .id("trends-open-hint")
                            .opacity(0.75)
                            .text_size(theme::ts(13.))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_dashboard(window, cx)))
                            .child("↗"),
                    ),
            )
            .child({
                self.track_bar_motion(&series);
                self.render_trends_spark(&series, cx)
            })
            .child(
                // `.trends-axis`
                div()
                    .flex_none()
                    .flex()
                    .justify_between()
                    .px(px(4.))
                    .text_size(theme::ts(10.))
                    .opacity(0.45)
                    .font_features(tabular_nums())
                    .child(first)
                    .child(last),
            )
            .child(stat_grid(cards.into_iter().map(|(v, k)| stat_card(v.into_any_element(), k)).collect()))
            .into_any_element()
    }

    /// Start a bar motion when the series changes (`captureTrendBarMotion`,
    /// then `animateTrendBarsFrom`); a view entry grows from zero
    /// (`animateChartsOnRender`). Reduce Motion skips it.
    fn track_bar_motion(&mut self, series: &TrendSeries) {
        let max = series.points.iter().map(|p| p.tokens).max().unwrap_or(0).max(1) as f32;
        let signature: String =
            series.points.iter().map(|p| format!("{}={};", p.key, p.tokens)).collect::<String>() + self.period.id();
        let fractions: std::collections::HashMap<String, f32> =
            series.points.iter().map(|p| (p.key.clone(), p.tokens as f32 / max)).collect();
        let now = std::time::Instant::now();
        let fresh_entry = self.trends.drawn.is_none();
        let changed = self.trends.drawn.as_ref().is_none_or(|(sig, _, _)| *sig != signature);
        if crate::theme::reduce_motion() {
            self.trends.motion = None;
        } else if fresh_entry {
            self.trends.motion = Some(BarMotion { started: now, from: None });
        } else if changed {
            let from = self.trends.drawn.as_ref().map(|(_, f, _)| f.clone());
            self.trends.motion = Some(BarMotion { started: now, from });
        } else if self.trends.motion.as_ref().is_some_and(|m| m.started.elapsed().as_millis() > 650) {
            self.trends.motion = None;
        }
        self.trends.drawn = Some((signature, fractions, now));
    }

    /// `.trends-spark` with the bars of `sparklinePreview(points, { gap: 0.3 })`
    /// and the hover tooltip.
    fn render_trends_spark(&self, series: &TrendSeries, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let points = &series.points;
        let max = points.iter().map(|p| p.tokens).max().unwrap_or(0).max(1) as f32;
        let count = points.len();
        let hovered = self.trends.hovered.filter(|i| *i < count);
        // Zero markers only for the rolling 7-day window (`showZeroMarkers`).
        let zero_markers = self.period == PeriodKind::Today;

        let motion = self.trends.motion.as_ref();
        let columns = points.iter().enumerate().map(|(i, point)| {
            let last = i + 1 == count;
            let active = hovered == Some(i) || last;
            let target = point.tokens as f32 / max;
            // `animateTrendBarsFrom`: scale from the previous height (or 0).
            let fraction = match motion {
                Some(m) => {
                    let previous = m.from.as_ref().and_then(|f| f.get(&point.key).copied());
                    let from_scale = match previous {
                        Some(p) if target > 0. => p / target,
                        Some(_) => 1.,
                        None => 0.,
                    };
                    let delay = if previous.is_some() { 0. } else { i.min(14) as f32 * 14. };
                    let p = crate::shell::bar_progress(m.started, delay, 420.);
                    target * (from_scale + (1. - from_scale) * p)
                }
                None => target,
            };
            let bar: AnyElement = if point.tokens == 0 && zero_markers {
                // `.spark-zero-marker`
                div()
                    .w(relative(0.7))
                    .h(px(1.))
                    .bg(alpha(theme::chart_bar_rgb(), if last { 0.32 } else { 0.24 }))
                    .into_any_element()
            } else {
                // `.spark-bar` (opacity 0.5; the last and the hovered bar 1)
                div()
                    .w(relative(0.7))
                    .h(relative(fraction))
                    .rounded_t(px(2.))
                    .rounded_b(px(1.))
                    .bg(alpha(theme::chart_bar_rgb(), if active { 1.0 } else { 0.5 }))
                    .into_any_element()
            };
            let tooltip = (hovered == Some(i)).then(|| {
                let justify = if count > 1 && i == 0 {
                    Div::justify_start
                } else if count > 1 && last {
                    Div::justify_end
                } else {
                    Div::justify_center
                };
                let date = point.key.clone();
                // `.home-activity-tooltip.trends-tooltip`, anchored above the bar top.
                justify(div().absolute().left(px(-60.)).right(px(-60.)).bottom(relative(fraction)).mb(px(8.)).flex())
                    .when(count > 1 && i == 0, |el| el.left_0())
                    .when(count > 1 && last, |el| el.right_0())
                    .child(trends_tooltip(history::format_compact(point.tokens as f64), date))
            });
            div()
                .id(("trends-bar", i))
                .test_support()
                .relative()
                .flex_1()
                .h_full()
                .flex()
                .flex_col()
                .justify_end()
                .items_center()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.trends.hovered = Some(i);
                    } else if this.trends.hovered == Some(i) {
                        this.trends.hovered = None;
                    }
                    cx.notify();
                }))
                .child(bar)
                .children(tooltip)
        });

        div()
            .id("trends-spark")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .rounded(px(8.))
            .py(px(6.))
            .px(px(4.))
            .cursor_pointer()
            .when(hovered.is_some(), |el| el.bg(alpha(theme::overlay_rgb(), 0.05)))
            // `.trends-spark` click opens the Dashboard (M8a, in-window).
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.open_dashboard(window, cx)))
            .child(div().size_full().flex().children(columns.collect::<Vec<_>>()))
    }
}

/// `.home-activity-tooltip`: compact count + "tokens", then the date.
fn trends_tooltip(count: String, date: String) -> impl IntoElement {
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
        .bg(alpha(theme::panel_rgb(), 0.9))
        .shadow_md()
        .text_size(theme::ts(10.))
        .line_height(theme::ts(11.))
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
        .child(div().text_size(theme::ts(9.)).text_color(theme::muted()).font_weight(FontWeight::MEDIUM).child(date))
}

/// `.trends-stats`: a 2×2 grid.
fn stat_grid(mut cards: Vec<AnyElement>) -> impl IntoElement {
    let second_row = cards.split_off(2.min(cards.len()));
    let row = |cards: Vec<AnyElement>| div().flex().gap(px(8.)).children(cards);
    div().flex_none().flex().flex_col().gap(px(8.)).child(row(cards)).child(row(second_row))
}

/// `.trends-stat`: value over label.
fn stat_card(value: AnyElement, label: SharedString) -> AnyElement {
    div()
        .flex_1()
        .min_w_0()
        .flex()
        .flex_col()
        .gap(px(2.))
        .py(px(8.))
        .px(px(10.))
        .rounded(px(8.))
        .bg(alpha(theme::overlay_rgb(), 0.04))
        .child(
            // `.trends-stat-v`
            div()
                .text_size(theme::ts(16.))
                .line_height(theme::ts(20.))
                .font_weight(FontWeight::SEMIBOLD)
                .font_features(tabular_nums())
                .child(value),
        )
        .child(
            // `.trends-stat-k`
            div().text_size(theme::ts(10.)).opacity(0.55).child(label),
        )
        .into_any_element()
}

/// `ghostBar`: a placeholder reading.
fn ghost_bar(width: f32, height: f32) -> AnyElement {
    div().w(px(width)).h(px(height)).my(px(2.)).rounded(px(3.)).bg(alpha(theme::overlay_rgb(), 0.07)).into_any_element()
}

/// `trendsGhostNodes`: the populated layout with the reason in the caption,
/// an empty plot and stat cards without readings.
fn trends_ghost(reason: SharedString) -> Vec<AnyElement> {
    let cap = div()
        .id("trends-reason")
        .test_support()
        .flex_none()
        .text_size(theme::ts(11.))
        .opacity(0.6)
        .truncate()
        .child(reason)
        .into_any_element();
    let plot = div()
        .flex_1()
        .min_h_0()
        .my(px(6.))
        .mx(px(4.))
        .border_b_1()
        .border_color(alpha(theme::line_rgb(), 0.12))
        .bg(linear_gradient(
            0.,
            linear_color_stop(alpha(theme::line_rgb(), 0.06), 0.),
            linear_color_stop(alpha(theme::line_rgb(), 0.0), 0.7),
        ))
        .into_any_element();
    let axis = div()
        .flex_none()
        .flex()
        .justify_between()
        .px(px(4.))
        .child(ghost_bar(24., 8.))
        .child(ghost_bar(24., 8.))
        .into_any_element();
    let labels = ["trends.activeDays", "trends.currentStreak", "trends.activeTime", "trends.peakDay"];
    let stats = stat_grid(labels.iter().map(|k| stat_card(ghost_bar(44., 16.), t(k))).collect()).into_any_element();
    vec![cap, plot, axis, stats]
}
