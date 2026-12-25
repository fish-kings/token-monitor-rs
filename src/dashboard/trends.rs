//! The Trends tab (`#trendsPane`): bars / K-line chart, legend, series
//! filter and the Daily Breakdown ledger (`renderTrends`, `renderLegend`,
//! `renderTrendFilter`, `renderDailyLedger`; chart models from
//! `usageCharts.js`).

use std::collections::BTreeMap;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;

use super::model::{self, Axis, ChartDay, Metric, Pad};
use super::ui::{self, SegItem, SegSize};
use super::{RANGES, Tip, compact, cost, cost_compact, long_date, short_date};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// `.dash-chart-wrap { height: 290px }`
const CHART_H: f32 = 290.;
/// Ledger page size.
const LEDGER_PAGE: usize = 60;

/// `colorFor(key)`: a client's colour, else a model's.
fn color_for(key: &str, axis: Axis) -> Rgba {
    ui::display_color(match axis {
        Axis::Client => ui::client_color(key),
        Axis::Model => ui::model_color(key),
    })
}

/// A control button: key, label, active, and what clicking applies.
type SegChoice = (&'static str, String, bool, Box<dyn Fn(&mut TokenMonitor) + 'static>);

/// `axisEvery(list)`
fn axis_every(len: usize) -> usize {
    len.div_ceil(9).max(1)
}

impl TokenMonitor {
    /// `#trendsPane`
    pub(super) fn render_dashboard_trends(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let axis = self.dashboard.stack_by;
        let metric = self.dashboard.trend_metric;
        let history: Vec<tm_core::history::Day> = self
            .trends
            .history
            .as_ref()
            .filter(|_| self.settings.history_enabled)
            .map(|h| h.daily.clone())
            .unwrap_or_default();
        let has_history = self.trends.history.is_some();
        let selection = self.dashboard.trend_selection().clone();
        let projected = model::filter_trend_daily(&history, axis, &selection);
        let today = tm_collector::graph::local_today_key();
        let days = if self.dashboard.range == "all" { 0 } else { self.dashboard.range.parse().unwrap_or(30) };
        let daily = model::daily_window(&projected, days, &today);
        let ledger = model::build_daily_ledger(&projected, axis);

        let controls = self.render_trend_controls(&history, window, cx);
        let chart = self.render_trend_chart(&daily, metric, axis, cx);
        let legend = (!self.dashboard.kline).then(|| self.render_trend_legend(&daily, metric, axis, cx));
        let ledger_card = self.render_ledger(ledger, &today, axis, has_history, cx);
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .child(ui::glass_card().flex().flex_col().gap(px(12.)).child(controls).child(chart).children(legend))
            .child(ledger_card)
            .into_any_element()
    }

    /// `.dash-control-row`
    fn render_trend_controls(
        &mut self,
        history: &[tm_core::history::Day],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let d = &self.dashboard;
        let seg = |id: &'static str, items: Vec<SegChoice>, cx: &mut Context<Self>| {
            ui::seg(
                id,
                items
                    .into_iter()
                    .map(|(key, label, active, apply)| {
                        let apply = std::rc::Rc::new(apply);
                        SegItem::new(format!("{id}-{key}"), label, active).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                apply(this);
                                this.dashboard.hover = None;
                                this.dashboard.motion_started = Some(std::time::Instant::now());
                                cx.notify();
                            },
                        ))
                    })
                    .collect(),
                SegSize::Md,
            )
        };
        let kline = d.kline;
        let metric = d.trend_metric;
        let stack = d.stack_by;
        let range = d.range;
        let mode = seg(
            "dash-trend-mode",
            vec![
                (
                    "bars",
                    t("dashboard.mode.bars").to_string(),
                    !kline,
                    Box::new(|this: &mut TokenMonitor| {
                        // `previousKind !== 'bars'`: the bars grow from zero.
                        if this.dashboard.kline {
                            super::motion::reset("trend-");
                        }
                        this.dashboard.kline = false
                    }),
                ),
                (
                    "kline",
                    t("dashboard.mode.kline").to_string(),
                    kline,
                    Box::new(|this: &mut TokenMonitor| this.dashboard.kline = true),
                ),
            ],
            cx,
        );
        let metric_seg = seg(
            "dash-trend-metric",
            vec![
                (
                    "tokens",
                    t("dashboard.heatmap.tokens").to_string(),
                    metric == Metric::Tokens,
                    Box::new(|this: &mut TokenMonitor| this.dashboard.trend_metric = Metric::Tokens),
                ),
                (
                    "cost",
                    t("dashboard.heatmap.cost").to_string(),
                    metric == Metric::Cost,
                    Box::new(|this: &mut TokenMonitor| this.dashboard.trend_metric = Metric::Cost),
                ),
            ],
            cx,
        );
        let stack_seg = seg(
            "dash-trend-stack",
            vec![
                (
                    "client",
                    t("dashboard.stack.client").to_string(),
                    stack == Axis::Client,
                    Box::new(|this: &mut TokenMonitor| {
                        this.dashboard.stack_by = Axis::Client;
                        this.dashboard.solo_key = None;
                    }),
                ),
                (
                    "model",
                    t("dashboard.stack.model").to_string(),
                    stack == Axis::Model,
                    Box::new(|this: &mut TokenMonitor| {
                        this.dashboard.stack_by = Axis::Model;
                        this.dashboard.solo_key = None;
                    }),
                ),
            ],
            cx,
        );
        let range_seg = seg(
            "dash-trend-range",
            RANGES
                .iter()
                .map(|r| {
                    let r: &'static str = r;
                    (
                        r,
                        t(&format!("dashboard.range.{r}")).to_string(),
                        range == r,
                        Box::new(move |this: &mut TokenMonitor| this.dashboard.range = r)
                            as Box<dyn Fn(&mut TokenMonitor)>,
                    )
                })
                .collect(),
            cx,
        );
        // `#dashTrendFilterTrigger`
        let selection = self.dashboard.trend_selection();
        let label_for = |id: &str| if stack == Axis::Model { id.to_string() } else { model::client_label(id) };
        let label = match selection.len() {
            0 => t(if stack == Axis::Model { "dashboard.filter.allModels" } else { "dashboard.filter.allTools" })
                .to_string(),
            1 => label_for(selection.iter().next().map(String::as_str).unwrap_or_default()),
            n => t_with("dashboard.filter.selected", &[("count", &n.to_string())]).to_string(),
        };
        let filtered = !selection.is_empty();
        let open = self.dashboard.trend_filter_open;
        let trigger = div()
            .id("dash-trend-filter-trigger")
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, "dash-trend-filter"))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .w(px(96.))
            .py(px(4.))
            .px(px(9.))
            .rounded(px(9.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.085))
            .bg(if filtered || open { alpha(theme::overlay_rgb(), 0.11) } else { alpha(theme::overlay_rgb(), 0.045) })
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.11)))
            .text_size(ts(11.))
            .font_weight(FontWeight::MEDIUM)
            .cursor_pointer()
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                this.dashboard.trend_filter_open = !this.dashboard.trend_filter_open;
                if this.dashboard.trend_filter_open {
                    this.ensure_trend_filter_input(window, cx);
                } else {
                    this.close_trend_filter(window, cx);
                }
                cx.notify();
            }))
            .child(div().min_w_0().truncate().child(label))
            .child(
                svg()
                    .path(crate::assets::ui_icon("actions", "chevron-down"))
                    .size(px(9.))
                    .flex_none()
                    .text_color(theme::text()),
            );
        let popover = open.then(|| self.render_trend_filter(history, window, cx));
        div()
            .flex()
            .items_center()
            .flex_wrap()
            .gap(px(8.))
            .child(mode)
            .child(metric_seg)
            .child(
                div()
                    .relative()
                    .flex()
                    .items_stretch()
                    .gap(px(6.))
                    .child(stack_seg)
                    .child(div().relative().flex().child(trigger).children(popover)),
            )
            .child(div().ml_auto().child(range_seg))
            .into_any_element()
    }

    fn ensure_trend_filter_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = match &self.dashboard.trend_filter_input {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("dashboard.filter.search")));
                cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.dashboard.trend_filter_query = input.read(cx).value().to_string();
                        cx.notify();
                    }
                })
                .detach();
                self.dashboard.trend_filter_input = Some(input.clone());
                input
            }
        };
        input.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Closing the popover clears its search (`toggle` → closed).
    pub(super) fn close_trend_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.dashboard.trend_filter_open = false;
        self.dashboard.trend_filter_query.clear();
        if let Some(input) = &self.dashboard.trend_filter_input {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
    }

    /// `#dashTrendFilter` (`renderTrendFilter`).
    fn render_trend_filter(
        &mut self,
        history: &[tm_core::history::Day],
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let axis = self.dashboard.stack_by;
        let selection = self.dashboard.trend_selection().clone();
        let mut keys: std::collections::BTreeSet<String> = selection.clone();
        for day in history {
            for (k, v) in model::trend_series_map(day, axis) {
                if v.tokens > 0 || v.cost > 0. {
                    keys.insert(k);
                }
            }
        }
        let query = self.dashboard.trend_filter_query.trim().to_lowercase();
        let label_for = |id: &str| if axis == Axis::Model { id.to_string() } else { model::client_label(id) };
        let mut options: Vec<(String, String)> = keys
            .into_iter()
            .map(|id| (label_for(&id), id))
            .filter(|(label, id)| label.to_lowercase().contains(&query) || id.to_lowercase().contains(&query))
            .collect();
        options.sort_by(|a, b| tm_core::projects::locale_cmp(&a.0, &b.0).then_with(|| a.1.cmp(&b.1)));
        let input = self.dashboard.trend_filter_input.clone();
        deferred(
            anchored().snap_to_window_with_margin(px(10.)).child(
                div()
                    .id("dash-trend-filter")
                    .occlude()
                    .mt(px(30.))
                    .w(px(280.))
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.18))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .text_size(ts(11.))
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            "dash-trend-filter",
                            cx.listener(|this, _, window, cx| {
                                this.close_trend_filter(window, cx);
                                cx.notify();
                            }),
                        )
                    })
                    .children(input.map(|input| {
                        div()
                            .py(px(6.))
                            .px(px(8.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(theme::line())
                            .bg(alpha(theme::overlay_rgb(), 0.06))
                            .child(crate::ui::field_input(&input, ts(14.)))
                    }))
                    .child(
                        div()
                            .id("dash-trend-filter-options")
                            .max_h(px(235.))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .when(options.is_empty(), |el| el.child(ui::empty_note(t("settings.search.noMatches"))))
                            .children(options.into_iter().enumerate().map(|(i, (label, id))| {
                                let checked = selection.contains(&id);
                                div()
                                    .id(("dash-trend-option", i))
                                    .flex()
                                    .items_center()
                                    .gap(px(7.))
                                    .py(px(5.))
                                    .px(px(4.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        let sel = this.dashboard.trend_selection_mut();
                                        if !sel.remove(&id) {
                                            sel.insert(id.clone());
                                        }
                                        // `updateTrendSelection`
                                        this.dashboard.solo_key = None;
                                        this.dashboard.hover = None;
                                        this.dashboard.motion_started = Some(std::time::Instant::now());
                                        cx.notify();
                                    }))
                                    .child(checkbox(checked))
                                    .child(label)
                            })),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                ui::seg(
                                    "dash-trend-filter-clear",
                                    vec![
                                        SegItem::new("dash-trend-clear", t("dashboard.filter.clear"), false).on_click(
                                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.dashboard.trend_selection_mut().clear();
                                                this.dashboard.solo_key = None;
                                                cx.notify();
                                            }),
                                        ),
                                    ],
                                    SegSize::Md,
                                )
                                .when(selection.is_empty(), |el| el.opacity(0.5)),
                            )
                            .child(ui::seg(
                                "dash-trend-filter-done",
                                vec![SegItem::new("dash-trend-done", t("dashboard.filter.done"), false).on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.close_trend_filter(window, cx);
                                        cx.notify();
                                    }),
                                )],
                                SegSize::Md,
                            )),
                    ),
            ),
        )
        .with_priority(2)
        .into_any_element()
    }

    /// `#dashChart`: the bars or candles, or the ghost chart.
    fn render_trend_chart(
        &mut self,
        daily: &[ChartDay],
        metric: Metric,
        axis: Axis,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selection_empty = self.dashboard.trend_selection().is_empty();
        let no_match = !selection_empty && !daily.iter().any(|d| d.tokens > 0 || d.cost > 0.);
        let has_recorded = daily.iter().any(|d| d.has_record);
        if no_match {
            return div()
                .h(px(CHART_H))
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::readable_muted())
                .child(t("dashboard.filter.empty"))
                .into_any_element();
        }
        let kline = self.dashboard.kline;
        let ghost = daily.is_empty() || !has_recorded;
        let width_cell = self.dashboard.chart_width.clone();
        // The measured chart width (the first frame guesses).
        let measured = width_cell.get();
        let w = if measured > 0. { measured.max(160.) } else { 320. };
        let pad = if ghost {
            Pad { top: 10., right: 14., bottom: 24., left: 18. }
        } else {
            Pad { top: 10., right: 14., bottom: 24., left: 56. }
        };
        let solo = self.dashboard.solo_key.clone();
        let hovered = self
            .dashboard
            .hover
            .as_ref()
            .and_then(|(k, _)| k.strip_prefix("chart:").and_then(|i| i.parse::<usize>().ok()));
        let format_tick = move |v: f64| if metric == Metric::Cost { cost_compact(v, 0) } else { compact(v) };
        let format_val = move |v: f64| if metric == Metric::Cost { cost(v, 0) } else { compact(v) };
        // Entry / update motion (`animateBarGeometry`, `animateCandles`).
        let progress = match self.dashboard.motion_started {
            Some(s) if !theme::reduce_motion() => {
                let p = crate::shell::bar_progress(
                    s,
                    0.,
                    if kline { super::motion::KLINE_MS } else { super::motion::DATA_MS },
                );
                if p < 1. {
                    super::request_frame(cx);
                }
                p
            }
            _ => 1.,
        };

        enum Plot {
            Ghost(usize),
            Bars(model::BarsModel),
            Candles(model::CandleModel),
        }
        let plot = if ghost {
            let span = if self.dashboard.range == "all" {
                30
            } else {
                self.dashboard.range.parse::<usize>().unwrap_or(30).max(7)
            };
            Plot::Ghost(if span <= 7 { 7 } else { 24 })
        } else if kline {
            let span = daily.len();
            let target = (((w - pad.left - pad.right) / 24.).round() as usize).max(8);
            let bucket = if span <= 10 { 2 } else { ((span as f32 / target as f32).round() as usize).max(3) };
            Plot::Candles(model::candle_chart(daily, w, CHART_H, 0.4, metric, bucket, pad))
        } else {
            Plot::Bars(model::daily_bars_chart(daily, w, CHART_H, 0.3, metric, pad))
        };
        // `animateBarGeometry` tweens, advanced here in render so their
        // frame requests reach this frame: `(k, x, width)` per bar.
        let bar_motion: Vec<(f32, f32, f32)> = match &plot {
            Plot::Bars(m) => m
                .bars
                .iter()
                .enumerate()
                .map(|(i, bar)| {
                    let stack_h: f32 = bar.segments.iter().map(|s| s.height).sum();
                    let anim_h =
                        super::motion::grow(&format!("trend-h/{}", bar.label), stack_h, i.min(18) as f32 * 12.);
                    let k = if stack_h > 0. { anim_h / stack_h } else { 1. };
                    let x = super::motion::follow(&format!("trend-x/{}", bar.label), bar.x, super::motion::DATA_MS);
                    let bw =
                        super::motion::follow(&format!("trend-w/{}", bar.label), bar.width, super::motion::DATA_MS);
                    (k, x, bw)
                })
                .collect(),
            _ => Vec::new(),
        };
        // Hit slots for the hover tooltip.
        let (slots, plot_x, plot_w): (usize, f32, f32) = match &plot {
            Plot::Ghost(_) => (0, 0., 0.),
            Plot::Bars(m) => (m.bars.len(), m.plot.0, m.plot.2),
            Plot::Candles(m) => (m.candles.len(), m.plot.0, m.plot.2),
        };
        let tips: Vec<Tip> = match &plot {
            Plot::Bars(m) => m
                .bars
                .iter()
                .map(|b| {
                    if !b.has_record {
                        return Tip {
                            head: Some(format!("{} · {}", short_date(&b.label), t("dashboard.noRecord"))),
                            ..Tip::default()
                        };
                    }
                    Tip {
                        head: Some(format!("{} · {}", short_date(&b.label), format_val(b.total))),
                        rows: b
                            .segments
                            .iter()
                            .rev()
                            .map(|s| (Some(color_for(&s.key, axis)), s.key.clone(), format_val(s.value)))
                            .collect(),
                        subs: Vec::new(),
                        flow: None,
                    }
                })
                .collect(),
            Plot::Candles(m) => m
                .candles
                .iter()
                .map(|c| {
                    let head = if c.end_key != c.key {
                        format!("{} – {}", long_date(&c.key), long_date(&c.end_key))
                    } else {
                        long_date(&c.key)
                    };
                    if !c.has_record {
                        return Tip {
                            head: Some(head),
                            rows: vec![(None, t("dashboard.noRecord").to_string(), String::new())],
                            subs: Vec::new(),
                            flow: None,
                        };
                    }
                    Tip {
                        head: Some(head),
                        rows: [("O", c.open), ("H", c.high), ("L", c.low), ("C", c.close)]
                            .into_iter()
                            .map(|(k, v)| (None, k.to_string(), format_val(v)))
                            .collect(),
                        subs: Vec::new(),
                        flow: None,
                    }
                })
                .collect(),
            Plot::Ghost(_) => Vec::new(),
        };
        let today = tm_collector::graph::local_today_key();
        let range = self.dashboard.range;
        let chart = canvas(
            move |bounds, _, _| width_cell.set(f32::from(bounds.size.width)),
            move |bounds, _, window, cx| {
                let o = bounds.origin;
                let at = |x: f32, y: f32| point(o.x + px(x), o.y + px(y));
                let line = |window: &mut Window, x1: f32, y1: f32, x2: f32, y2: f32, w: f32, c: Rgba| {
                    let mut b = PathBuilder::stroke(px(w));
                    b.move_to(at(x1, y1));
                    b.line_to(at(x2, y2));
                    if let Ok(p) = b.build() {
                        window.paint_path(p, c);
                    }
                };
                let rect = |window: &mut Window, x: f32, y: f32, w: f32, h: f32, r: f32, c: Rgba| {
                    let mut q = fill(Bounds::new(at(x, y), size(px(w.max(0.)), px(h.max(0.)))), c);
                    q.corner_radii = Corners::all(px(r));
                    window.paint_quad(q);
                };
                let label_c = alpha(theme::line_rgb(), 0.55);
                let grid_c = alpha(theme::line_rgb(), 0.07);
                let base_c = alpha(theme::line_rgb(), 0.18);
                let width = f32::from(bounds.size.width);
                // `yAxisSvg(p, max, 4, formatTick)`
                let y_axis = |window: &mut Window, cx: &mut App, p: (f32, f32, f32, f32), max: f64| {
                    for i in 0..=4 {
                        let y = p.1 + p.3 - p.3 * i as f32 / 4.;
                        line(window, p.0, y, p.0 + p.2, y, 1., grid_c);
                        ui::paint_text(
                            window,
                            cx,
                            &format_tick(max * i as f64 / 4.),
                            at(p.0 - 8., y - 9.),
                            ts(10.),
                            label_c,
                            TextAlign::Right,
                        );
                    }
                };
                match &plot {
                    Plot::Ghost(count) => {
                        let (pl, pr, pt, pb) = (18., 14., 10., 24.);
                        let inner_w = (width - pl - pr).max(1.);
                        let inner_h = CHART_H - pt - pb;
                        for f in [0.25, 0.5, 0.75, 1.] {
                            let y = pt + inner_h * (1. - f);
                            line(window, pl, y, pl + inner_w, y, 1., grid_c);
                        }
                        line(window, pl, pt + inner_h, pl + inner_w, pt + inner_h, 1., base_c);
                        let span = if range == "all" { 30 } else { range.parse::<i64>().unwrap_or(30).max(7) };
                        let step = if *count > 1 { (span - 1) as f32 / (*count - 1) as f32 } else { 1. };
                        let slot = inner_w / *count as f32;
                        let every = axis_every(*count);
                        let ratios: [f32; 24] = [
                            0.24, 0.36, 0.3, 0.48, 0.42, 0.56, 0.38, 0.62, 0.5, 0.44, 0.68, 0.54, 0.4, 0.58, 0.46,
                            0.34, 0.52, 0.64, 0.48, 0.38, 0.56, 0.44, 0.52, 0.36,
                        ];
                        for i in 0..*count {
                            let cx_ = pl + i as f32 * slot + slot / 2.;
                            if i % every == 0 {
                                let day = tm_core::history::day_key_add_days(
                                    &today,
                                    -((((*count - 1 - i) as f32) * step).round() as i64),
                                );
                                ui::paint_text(
                                    window,
                                    cx,
                                    &short_date(&day),
                                    at(cx_, CHART_H - 14.),
                                    ts(10.),
                                    label_c,
                                    TextAlign::Center,
                                );
                            }
                            let r = ratios[i % ratios.len()];
                            if kline {
                                let body_w = (slot * 0.44).max(6.);
                                let high = r;
                                let low = (high - 0.24).max(0.08);
                                let top = (high - 0.05).max(low + 0.06);
                                let bottom = (top - 0.04).min(low + 0.06);
                                line(
                                    window,
                                    cx_,
                                    pt + inner_h * (1. - high),
                                    cx_,
                                    pt + inner_h * (1. - low),
                                    1.5,
                                    alpha(theme::line_rgb(), 0.14),
                                );
                                rect(
                                    window,
                                    cx_ - body_w / 2.,
                                    pt + inner_h * (1. - top),
                                    body_w,
                                    ((top - bottom) * inner_h).max(6.),
                                    2.,
                                    alpha(theme::line_rgb(), 0.06),
                                );
                            } else {
                                let bw = (slot * 0.58).max(6.);
                                let bh = (inner_h * r).max(6.);
                                rect(
                                    window,
                                    cx_ - bw / 2.,
                                    pt + inner_h - bh,
                                    bw,
                                    bh,
                                    3.,
                                    alpha(theme::line_rgb(), 0.06),
                                );
                            }
                        }
                    }
                    Plot::Bars(m) => {
                        y_axis(window, cx, m.plot, m.max_total);
                        let p = m.plot;
                        line(window, p.0, p.1 + p.3, p.0 + p.2, p.1 + p.3, 1., base_c);
                        let every = axis_every(m.bars.len())
                            .max((m.bars.len() as f32 * 44. / m.plot.2.max(1.)).ceil() as usize);
                        let base_y = p.1 + p.3;
                        let slot = p.2 / m.bars.len().max(1) as f32;
                        for (i, bar) in m.bars.iter().enumerate() {
                            if hovered == Some(i) {
                                rect(
                                    window,
                                    p.0 + i as f32 * slot,
                                    p.1,
                                    slot,
                                    p.3,
                                    0.,
                                    alpha(theme::overlay_rgb(), 0.08),
                                );
                            }
                            let top = bar.segments.len().saturating_sub(1);
                            // `animateBarGeometry`: a stack that stays morphs from
                            // its old place and height; a new one grows from the
                            // baseline, staggered 12ms per bar (max 18).
                            let (k, bar_x, bar_w) = bar_motion.get(i).copied().unwrap_or((1., bar.x, bar.width));
                            let bar = &model::Bar { x: bar_x, width: bar_w, ..bar.clone() };
                            for (j, s) in bar.segments.iter().enumerate() {
                                let y = base_y - (base_y - s.y) * k;
                                let h = s.height * k;
                                let mut c = color_for(&s.key, axis);
                                if solo.as_ref().is_some_and(|k| k != &s.key) {
                                    c.a *= 0.16;
                                }
                                let r = if j == top && h > 0. { 3f32.min(bar.width / 2.).min(h) } else { 0. };
                                let mut q = fill(Bounds::new(at(bar.x, y), size(px(bar.width), px(h.max(0.)))), c);
                                q.corner_radii = Corners {
                                    top_left: px(r),
                                    top_right: px(r),
                                    bottom_left: px(0.),
                                    bottom_right: px(0.),
                                };
                                window.paint_quad(q);
                            }
                            if i % every == 0 {
                                ui::paint_text(
                                    window,
                                    cx,
                                    &short_date(&bar.label),
                                    at(bar.x + bar.width / 2., CHART_H - 14.),
                                    ts(10.),
                                    label_c,
                                    TextAlign::Center,
                                );
                            }
                        }
                    }
                    Plot::Candles(m) => {
                        y_axis(window, cx, m.plot, m.max_val);
                        let every = axis_every(m.candles.len())
                            .max((m.candles.len() as f32 * 44. / m.plot.2.max(1.)).ceil() as usize);
                        for (i, c) in m.candles.iter().enumerate() {
                            if hovered == Some(i) {
                                rect(window, c.x, m.plot.1, c.width, m.plot.3, 0., alpha(theme::overlay_rgb(), 0.08));
                            }
                            if c.has_record {
                                let col = if c.up { rgb(0x4ec77f) } else { rgb(0xf06a7b) };
                                let mid = c.body_y + c.body_height / 2.;
                                let wick = |to: f32| mid + (to - mid) * progress;
                                line(window, c.wick_x, mid, c.wick_x, wick(c.y_high), 1.5, col);
                                line(window, c.wick_x, mid, c.wick_x, wick(c.y_low), 1.5, col);
                                let h = c.body_height * progress.max(0.05);
                                rect(window, c.x, mid - h / 2., c.width, h, 1., col);
                            }
                            if i % every == 0 {
                                ui::paint_text(
                                    window,
                                    cx,
                                    &short_date(&c.key),
                                    at(c.wick_x, CHART_H - 14.),
                                    ts(10.),
                                    label_c,
                                    TextAlign::Center,
                                );
                            }
                        }
                    }
                }
            },
        )
        .size_full();
        div()
            .id("dash-chart")
            .test_support()
            .relative()
            .h(px(CHART_H))
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, window, cx| {
                if slots == 0 {
                    return;
                }
                // Map the pointer to a slot inside the plot.
                let bounds = this.dashboard.chart_origin.get();
                let x = f32::from(e.position.x - bounds) - plot_x;
                let index = (x / (plot_w / slots as f32)).floor();
                if index < 0. || index as usize >= slots {
                    if this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("chart:")) {
                        this.dashboard.hover = None;
                        cx.notify();
                    }
                    return;
                }
                let i = index as usize;
                let key = format!("chart:{i}");
                if this.dashboard.hover.as_ref().is_none_or(|(k, _)| k != &key) {
                    if let Some(tip) = tips.get(i) {
                        this.set_dashboard_hover(true, &key, tip.clone(), window, cx);
                    }
                } else {
                    this.dashboard.hover_at = window.mouse_position();
                    cx.notify();
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("chart:")) {
                    this.dashboard.hover = None;
                    cx.notify();
                }
            }))
            .child(chart)
            .child({
                let origin = self.dashboard.chart_origin.clone();
                canvas(move |bounds, _, _| origin.set(bounds.origin.x), |_, _, _, _| {}).absolute().inset_0()
            })
            .into_any_element()
    }

    /// `#dashLegend` (`renderLegend`): series totals, click to solo.
    fn render_trend_legend(
        &mut self,
        daily: &[ChartDay],
        metric: Metric,
        axis: Axis,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let mut totals: BTreeMap<String, f64> = BTreeMap::new();
        for d in daily {
            for (k, v) in &d.series {
                *totals.entry(k.clone()).or_default() += metric.of_bucket(v);
            }
        }
        let grand: f64 = totals.values().sum::<f64>().max(f64::MIN_POSITIVE);
        let mut rows: Vec<(String, f64)> = totals.into_iter().filter(|(_, v)| *v > 0.).collect();
        rows.sort_by(|a, b| b.1.total_cmp(&a.1));
        let solo = self.dashboard.solo_key.clone();
        div()
            .id("dash-legend")
            .flex()
            .flex_wrap()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .max_h(px(150.))
            .overflow_y_scroll()
            .children(rows.into_iter().enumerate().map(|(i, (key, value))| {
                let k = key.clone();
                let dimmed = solo.as_ref().is_some_and(|s| s != &key);
                let is_solo = solo.as_ref() == Some(&key);
                div()
                    .id(("dash-legend-row", i))
                    .w(px(220.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .py(px(5.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(ts(12.))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)))
                    .when(is_solo, |el| el.bg(alpha(theme::overlay_rgb(), 0.1)))
                    .when(dimmed, |el| el.opacity(0.4))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.dashboard.solo_key =
                            if this.dashboard.solo_key.as_ref() == Some(&k) { None } else { Some(k.clone()) };
                        cx.notify();
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .opacity(0.92)
                            .child(div().size(px(10.)).rounded(px(3.)).flex_none().bg(color_for(&key, axis)))
                            .child(div().truncate().child(key.clone())),
                    )
                    .child(div().font_features(tabular_nums()).opacity(0.84).child(if metric == Metric::Cost {
                        cost(value, 0)
                    } else {
                        compact(value)
                    }))
                    .child(
                        div()
                            .min_w(px(44.))
                            .text_right()
                            .font_features(tabular_nums())
                            .opacity(0.56)
                            .child(format!("{:.1}%", value / grand * 100.)),
                    )
            }))
            .into_any_element()
    }

    /// `.dash-ledger-open` (`renderDailyLedger`).
    fn render_ledger(
        &mut self,
        all: Vec<model::LedgerRow>,
        today: &str,
        axis: Axis,
        has_history: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selection = self.dashboard.trend_selection().clone();
        let mut rows = all.clone();
        if self.dashboard.range != "all" {
            let days: usize = self.dashboard.range.parse().unwrap_or(30);
            let as_days: Vec<ChartDay> = all
                .iter()
                .map(|r| ChartDay { date: r.date.clone(), has_record: true, ..ChartDay::default() })
                .collect();
            let window = model::daily_window(&as_days, days, today);
            rows = match (window.first(), window.last()) {
                (Some(a), Some(b)) => all.iter().filter(|r| r.date >= a.date && r.date <= b.date).cloned().collect(),
                _ => Vec::new(),
            };
        }
        if !selection.is_empty() && !rows.iter().any(|r| r.tokens > 0 || r.cost > 0.) {
            rows.clear();
        }
        let confirmed_empty = rows.is_empty() && selection.is_empty() && all.is_empty() && has_history;
        let meta = if !rows.is_empty() {
            format!("{}d", rows.len())
        } else if confirmed_empty {
            t("dashboard.empty").to_string()
        } else {
            String::new()
        };
        // Narrow view: the five columns condense so the amounts stay visible.
        let narrow = self.dashboard_narrow();
        let w = |wide: f32, slim: f32| px(if narrow { slim } else { wide });
        let cols = move |a: AnyElement, b: AnyElement, c: AnyElement, d: AnyElement, e: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(px(if narrow { 6. } else { 10. }))
                .child(div().w(w(92., 40.)).flex_none().child(a))
                .child(div().flex_1().min_w(w(110., 0.)).overflow_hidden().child(b))
                .child(div().w(w(90., 50.)).flex_none().flex().justify_end().child(c))
                .child(div().w(w(84., 58.)).flex_none().flex().justify_end().child(d))
                .child(div().w(w(70., 38.)).flex_none().flex().justify_end().child(e))
        };
        let txt = |s: String| div().child(s).into_any_element();
        let head = cols(
            txt(t("dashboard.ledger.date").to_uppercase()),
            txt(t(if axis == Axis::Model { "dashboard.filter.topModel" } else { "dashboard.ledger.topTool" })
                .to_uppercase()),
            txt(t("dashboard.heatmap.tokens").to_uppercase()),
            txt(t("dashboard.heatmap.cost").to_uppercase()),
            txt(t("dashboard.ledger.delta").to_uppercase()),
        )
        .py(px(6.))
        .px(px(8.))
        .text_size(ts(10.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::readable_muted())
        .border_b_1()
        .border_color(theme::row_divider());
        let body: AnyElement = if rows.is_empty() {
            if !selection.is_empty() {
                ui::empty_note(t("dashboard.filter.empty")).into_any_element()
            } else {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(head)
                    .children((0..5).map(|_| {
                        cols(
                            ui::ghost_bar(40., 9.).into_any_element(),
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .child(ui::ghost_bar(8., 8.))
                                .child(ui::ghost_bar(90., 9.))
                                .into_any_element(),
                            ui::ghost_bar(48., 9.).into_any_element(),
                            ui::ghost_bar(48., 9.).into_any_element(),
                            ui::ghost_bar(30., 9.).into_any_element(),
                        )
                        .min_h(px(29.))
                        .px(px(8.))
                    }))
                    .into_any_element()
            }
        } else {
            let scope = format!("{}|{}|{:?}|{:?}", self.dashboard.range, self.dashboard.device, axis, selection);
            let last_page = rows.len().div_ceil(LEDGER_PAGE) - 1;
            let page = match &self.dashboard.ledger_page {
                Some((s, i)) if *s == scope => (*i).min(last_page),
                _ => 0,
            };
            let start = page * LEDGER_PAGE;
            let total = rows.len();
            let nav = (last_page > 0).then(|| {
                let (prev_scope, next_scope) = (scope.clone(), scope.clone());
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .py(px(6.))
                    .child(
                        ui::seg(
                            "dash-ledger-prev",
                            vec![SegItem::new("dash-ledger-prev-btn", t("sessions.pagePrevious"), false).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.dashboard.ledger_page = Some((prev_scope.clone(), page.saturating_sub(1)));
                                    cx.notify();
                                }),
                            )],
                            SegSize::Md,
                        )
                        .when(page == 0, |el| el.opacity(0.4)),
                    )
                    .child(t_with(
                        "sessions.pageRange",
                        &[
                            ("start", &(start + 1).to_string()),
                            ("end", &(start + LEDGER_PAGE).min(total).to_string()),
                            ("total", &total.to_string()),
                        ],
                    ))
                    .child(
                        ui::seg(
                            "dash-ledger-next",
                            vec![SegItem::new("dash-ledger-next-btn", t("sessions.pageNext"), false).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.dashboard.ledger_page = Some((next_scope.clone(), (page + 1).min(last_page)));
                                    cx.notify();
                                }),
                            )],
                            SegSize::Md,
                        )
                        .when(page == last_page, |el| el.opacity(0.4)),
                    )
            });
            div()
                .id("dash-ledger")
                .flex()
                .flex_col()
                .gap(px(2.))
                .max_h(px(260.))
                .overflow_y_scroll()
                .child(head)
                .children(rows.into_iter().skip(start).take(LEDGER_PAGE).enumerate().map(|(i, row)| {
                    let (delta, delta_color) = match row.delta_percent {
                        None => ("—".to_string(), theme::readable_muted()),
                        Some(d) => (
                            format!("{}{}%", if d > 0. { "+" } else { "" }, d.round()),
                            if d > 0. {
                                theme::success()
                            } else if d < 0. {
                                theme::red()
                            } else {
                                theme::readable_muted()
                            },
                        ),
                    };
                    let tool: AnyElement = match &row.top {
                        Some(top) => div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .child(ui::swatch(color_for(&top.id, axis)))
                            .child(div().truncate().child(top.label.clone()))
                            .into_any_element(),
                        None => txt("—".into()),
                    };
                    let date = row.date.clone();
                    cols(
                        txt(short_date(&row.date)),
                        tool,
                        txt(compact(row.tokens as f64)),
                        txt(cost(row.cost, row.unpriced)),
                        div().text_size(ts(11.)).text_color(delta_color).child(delta).into_any_element(),
                    )
                    .id(SharedString::from(format!("dash-ledger-row-{i}")))
                    .test_support()
                    .py(px(6.))
                    .px(px(8.))
                    .rounded(px(7.))
                    .text_size(ts(12.))
                    .font_features(tabular_nums())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.045)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.dashboard.drawer = Some(super::Drawer::Day { date: date.clone(), axis });
                        cx.notify();
                    }))
                }))
                .children(nav)
                .into_any_element()
        };
        ui::glass_card()
            .flex()
            .flex_col()
            .gap(px(12.))
            .child(
                ui::section_head()
                    .mb_0()
                    .child(ui::section_title(t("dashboard.ledger.title")))
                    .child(ui::surface_sub(meta)),
            )
            .child(body)
            .into_any_element()
    }
}

/// A native-looking checkbox for the filter options.
fn checkbox(checked: bool) -> Div {
    div()
        .size(px(13.))
        .flex_none()
        .rounded(px(3.))
        .border_1()
        .border_color(if checked { theme::accent() } else { alpha(theme::line_rgb(), 0.35) })
        .bg(if checked { theme::accent() } else { alpha(theme::overlay_rgb(), 0.04) })
        .flex()
        .items_center()
        .justify_center()
        .when(checked, |el| {
            el.child(svg().path(crate::assets::ui_icon("actions", "check")).size(px(10.)).text_color(theme::glass()))
        })
}
