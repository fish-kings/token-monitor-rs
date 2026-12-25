//! The Overview tab (`#activityPane`): the hero and Live Velocity band,
//! the activity stage with the Limits card, the stat capsule and the lower
//! band (`renderHero`, `renderVelocity`, `renderActivity`, `renderQuotas`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::ip_check::{NetworkTable, network_lines};
use super::model::{self, Metric};
use super::ui::{self, SegItem, SegSize};
use super::work::{Accounting, Overview};
use super::{Tip, compact, cost, cost_compact, duration_compact, exact};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// `--dash-primary-cols`: `minmax(0, 1.85fr) minmax(292px, 0.95fr)`.
fn primary_band(left: AnyElement, right: Option<AnyElement>, narrow: bool) -> Div {
    if narrow {
        // `@media (max-width: 960px)`: one column.
        return div().flex().flex_col().gap(px(10.)).child(left).children(right);
    }
    div()
        .flex()
        .gap(px(14.))
        .items_stretch()
        .child(
            div()
                .flex()
                .flex_col()
                .flex_grow(1.)
                .flex_shrink(1.)
                .flex_basis(relative(0.))
                .min_w_0()
                .size_full()
                .map(|el| {
                    // 1.85fr against 0.95fr.
                    if right.is_some() { el.flex_grow(1.85) } else { el }
                })
                .child(left),
        )
        .children(right.map(|r| div().flex().flex_col().w(relative(0.95 / 2.8)).min_w(px(292.)).flex_none().child(r)))
}

/// The `.dash-token-swatch.kind-*` colours.
pub(super) fn token_kind_color(key: &str) -> Rgba {
    match key {
        "cacheMiss" => theme::blue(),
        "cacheRead" => theme::success(),
        "cacheWrite" => theme::purple(),
        "output" => theme::orange(),
        _ => {
            let mut c = theme::readable_muted();
            c.a *= 0.6;
            c
        }
    }
}

/// A digit of the hero figure, as a share of its size.
const NUMBER_ADVANCE: f32 = 0.6;

/// Where the TOTAL TOKENS card shows the network block, and how wide.
#[derive(Debug, Clone, Copy, PartialEq)]
enum NetworkPlace {
    /// The labelled table, between the number and the stats.
    Table(f32),
    /// The compact lines, above the stats.
    Lines(f32),
    /// The compact lines, below the number.
    Below,
}

/// On either side of the table: from the number, and around the divider.
const TABLE_MARGIN: f32 = 12.;
const DIVIDER_MARGIN: f32 = 10.;
const LINES_MARGIN: f32 = 16.;

/// Picks the block's place from the `room` right of the number, the width of
/// the stats, and the least and the wanted width of the table.
fn network_place(room: f32, stats: f32, least: f32, wanted: f32) -> NetworkPlace {
    let table = room - TABLE_MARGIN - stats - 2. * DIVIDER_MARGIN - 1.;
    if table >= least {
        return NetworkPlace::Table(table.min(wanted));
    }
    let lines = room - LINES_MARGIN;
    if lines >= 170. { NetworkPlace::Lines(lines.min(300.)) } else { NetworkPlace::Below }
}

impl TokenMonitor {
    /// `#activityPane`
    pub(super) fn render_dashboard_overview(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let o = self.dashboard_overview();
        let show_velocity = self.settings.dashboard.show_velocity;
        let show_quotas = self.settings.dashboard.show_quotas;
        let hero = self.render_dashboard_hero(&o, window, cx);
        let velocity = show_velocity.then(|| self.render_dashboard_velocity(&o, cx));
        let stage = self.render_dashboard_stage(&o, window, cx);
        let quotas = show_quotas.then(|| self.render_dashboard_quotas(cx));
        let cards = render_stat_cards(&o, window, self.dashboard.cards_width.clone(), self.dashboard_narrow());
        let work = self.render_dashboard_work(&o, cx);
        let attribution = self.render_dashboard_attribution(&o, cx);
        let narrow = self.dashboard_narrow();
        div()
            .flex()
            .flex_col()
            .gap(px(if narrow { 10. } else { 14. }))
            .child(primary_band(hero, velocity, narrow))
            .child(primary_band(stage, quotas, narrow))
            .child(cards)
            .child(if narrow {
                div().flex().flex_col().gap(px(10.)).child(work).child(attribution)
            } else {
                // `.dash-lower-band`: two equal columns.
                div()
                    .flex()
                    .gap(px(14.))
                    .items_stretch()
                    .child(div().flex_1().min_w_0().flex().flex_col().child(work))
                    .child(div().flex_1().min_w_0().flex().flex_col().child(attribution))
            })
            .into_any_element()
    }

    /// The inner width of the TOTAL TOKENS card.
    fn hero_width(&self) -> f32 {
        let page = self.viewport_width - 28.;
        let card = if self.dashboard_narrow() || !self.settings.dashboard.show_velocity {
            page
        } else {
            // `primary_band`: the right column is a share, but at least 292px.
            page - 14. - (page * 0.95 / 2.8).max(292.)
        };
        card - 38.
    }

    /// `#dashHero`
    fn render_dashboard_hero(&mut self, o: &Overview, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let active = if self.settings.dashboard.show_velocity { 0 } else { o.running };
        let unavailable = o.accounting == Accounting::Unavailable;
        let tokens = if unavailable { "—".to_string() } else { exact(o.tokens) };
        let approx = (!unavailable && o.tokens >= 1000).then(|| format!("≈ {}", compact(o.tokens as f64)));
        let cost_text = if unavailable { "—".to_string() } else { cost(o.cost, o.unpriced) };
        let active_time = o.active_time_ms.map(duration_compact).unwrap_or_else(|| "—".into());
        let messages = o.messages.map(exact).unwrap_or_else(|| "—".into());
        let cache = o.anatomy.cache_hit_rate.map(format_hero_percent);

        // `.dash-ribbon`: tools by share (top 8) or token types.
        let by_type = self.settings.dashboard.ribbon_mode == "tokens";
        let ribbon: Vec<(String, f32, Rgba, String, String)> = if by_type {
            o.anatomy
                .segments
                .iter()
                .map(|s| {
                    (
                        s.key.to_string(),
                        s.tokens as f32,
                        token_kind_color(s.key),
                        t(s.label_key).to_string(),
                        exact(s.tokens),
                    )
                })
                .collect()
        } else {
            o.tools
                .iter()
                .filter(|r| r.tokens > 0)
                .take(8)
                .map(|r| {
                    (
                        r.id.clone(),
                        (r.share * 1000.).round().max(1.) as f32,
                        ui::display_color(ui::client_color(&r.id)),
                        r.label.clone(),
                        compact(r.tokens as f64),
                    )
                })
                .collect()
        };
        let ribbon_total: f32 = ribbon.iter().map(|r| r.1).sum::<f32>().max(1.);
        // Hero figure: `clamp(30px, 3.6vw, 46px)`, smaller only where the
        // card is too narrow for the whole number.
        let ems = NUMBER_ADVANCE * tokens.chars().count() as f32;
        let figure = (self.viewport_width * 0.036).clamp(30., 46.).min(self.hero_width().max(60.) / ems);
        // The widths the network block has to leave alone.
        let measure = |text: &str, family: SharedString, size: Pixels| {
            let font = Font { family, weight: FontWeight::SEMIBOLD, features: tabular_nums(), ..Font::default() };
            f32::from(crate::app::text_width(window, text, font, size))
        };
        let number_width = {
            // As if "≈ 3B" were "≈ 3.0B": the total grows without flicker.
            let approx = approx.as_ref().map_or(0., |text| {
                8. + measure(text, theme::ui_font(), ts(12.)).max(measure("≈ 8.8B", theme::ui_font(), ts(12.)))
            });
            (measure(&tokens, theme::display_font(), px(figure)) + approx).ceil() + 2.
        };
        let stats_width = [(&messages, "dashboard.stat.messages"), (&active_time, "trends.activeTime")]
            .map(|(value, label)| {
                let label = 11. + 4. + measure(&t(label), theme::ui_font(), ts(11.));
                measure(value, theme::display_font(), ts(15.)).max(label)
            })
            .into_iter()
            .fold(0., f32::max)
            .ceil();
        let anatomy_tip = Tip {
            head: None,
            rows: o.anatomy.segments.iter().map(|s| (None, t(s.label_key).to_string(), exact(s.tokens))).collect(),
            subs: Vec::new(),
            flow: None,
        };

        // `.dash-hero-reading`
        let reading = div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(5.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap(px(8.))
                    .child(
                        div()
                            .id("dash-hero-tokens")
                            .test_support()
                            .font_family(theme::display_font())
                            .text_size(px(figure))
                            .line_height(px(figure * 1.05))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::number())
                            .font_features(tabular_nums())
                            // `updateHeroTokens`: the total rolls to its new value.
                            .child(crate::shell::rolled_number(
                                "dash-hero-tokens",
                                &tokens,
                                (!unavailable).then_some(o.tokens as f64),
                                1000.,
                                px(figure),
                                &|v| exact(v.max(0.).round() as u64),
                            )),
                    )
                    .children(approx.map(|a| {
                        div()
                            .text_size(ts(12.))
                            .text_color(theme::readable_muted())
                            .font_features(tabular_nums())
                            .child(a)
                    })),
            )
            .child(
                // `.dash-hero-sub-row`
                div()
                    .flex()
                    .flex_wrap()
                    .items_baseline()
                    .gap(px(8.))
                    .text_size(ts(12.))
                    .text_color(theme::readable_muted())
                    .font_features(tabular_nums())
                    // `animateMetricText(els.heroCost, …)`
                    .child(crate::shell::rolled_number("dash-hero-cost", &cost_text, None, 1000., ts(12.), &|_| {
                        String::new()
                    }))
                    // `.dash-hero-coverage`
                    .when(o.accounting == Accounting::Partial, |el| {
                        el.child(div().text_size(ts(11.)).child(t("dashboard.accounting.partial")))
                    }),
            );
        // `.dash-hero-activity`
        let activity = div()
            .flex()
            .items_end()
            .justify_end()
            .flex_wrap()
            .gap_x(px(16.))
            .gap_y(px(6.))
            .text_size(ts(11.))
            .text_color(theme::readable_muted())
            .child(hero_metric(messages, "views", "message", t("dashboard.stat.messages")))
            .child(hero_metric(active_time, "actions", "clock", t("trends.activeTime")));
        // `.dash-hero-eyebrow`
        let eyebrow = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_h(px(18.))
            .child(
                div()
                    .text_size(ts(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::readable_muted())
                    .child("TOTAL TOKENS"),
            )
            .when(active > 0, |el| {
                el.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_size(ts(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .opacity(0.88)
                        .child(div().size(px(6.)).rounded_full().bg(theme::success()))
                        .child(t_with("dashboard.fleet.activeAgents", &[("count", &active.to_string())])),
                )
            });
        // Rewrite only: the network block, a table where one fits.
        let state = &self.dashboard.ip_check;
        let left =
            div().flex_1().min_w_0().flex().flex_col().justify_between().gap(px(9.)).child(eyebrow).child(reading);
        let table = NetworkTable::new(state, window);
        let head = match network_place(self.hero_width() - number_width, stats_width, table.least, table.wanted) {
            NetworkPlace::Table(width) => {
                // The stats stand on each other, as high as the table.
                let activity = activity.flex_none().flex_col().flex_nowrap().justify_between();
                let rule = div().w(px(1.)).flex_none().bg(theme::row_divider());
                let side = div().flex().flex_none().gap(px(DIVIDER_MARGIN));
                let side = side.child(table.render().flex_none().w(px(width))).child(rule).child(activity);
                div().flex().gap(px(TABLE_MARGIN)).child(left).child(side)
            }
            NetworkPlace::Lines(width) => div().flex().gap(px(LINES_MARGIN)).child(left).child(
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .justify_between()
                    .gap(px(5.))
                    .child(network_lines(state, true).w_full())
                    .child(activity.w_full())
                    .w(px(width)),
            ),
            NetworkPlace::Below => {
                let below = div()
                    .flex()
                    .flex_wrap()
                    .items_end()
                    .gap_x(px(24.))
                    .gap_y(px(10.))
                    .child(network_lines(state, false).flex_grow(1.).flex_basis(px(210.)))
                    .child(activity.flex_none().max_w_full().justify_start());
                div().flex().flex_col().gap(px(9.)).child(left).child(below)
            }
        };

        ui::glass_card()
            .id("dash-hero")
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(9.))
            .h_full()
            .child(head)
            .child(
                // `.dash-hero-tracks`
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .mt(px(2.))
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .h(px(6.5))
                            .rounded_full()
                            .overflow_hidden()
                            .gap(px(2.))
                            .bg(alpha(theme::overlay_rgb(), 0.05))
                            .children(ribbon.into_iter().map(|(key, weight, color, label, value)| {
                                let tip = Tip {
                                    head: None,
                                    rows: vec![(Some(color), label, value)],
                                    subs: Vec::new(),
                                    flow: None,
                                };
                                let hover_key = format!("ribbon:{key}");
                                div()
                                    .id(SharedString::from(format!("dash-ribbon-{key}")))
                                    .h_full()
                                    .min_w(px(3.))
                                    .rounded(px(2.))
                                    .flex_basis(relative(weight / ribbon_total))
                                    .flex_grow(1.)
                                    .bg(color)
                                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                        this.set_dashboard_hover(*hovered, &hover_key, tip.clone(), window, cx)
                                    }))
                            })),
                    )
                    .child(
                        // `.dash-hero-legend`
                        div()
                            .flex()
                            .items_center()
                            .flex_wrap()
                            .gap_x(px(14.))
                            .gap_y(px(4.))
                            .text_size(ts(11.))
                            .text_color(theme::readable_muted())
                            .child(
                                div()
                                    .id("dash-hero-anatomy")
                                    .flex()
                                    .items_center()
                                    .flex_wrap()
                                    .gap(px(14.))
                                    .min_h(px(16.))
                                    .on_hover(cx.listener(move |this, hovered: &bool, window, cx| {
                                        this.set_dashboard_hover(*hovered, "anatomy", anatomy_tip.clone(), window, cx)
                                    }))
                                    .children(o.anatomy.segments.iter().map(|s| {
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(5.))
                                            .font_features(tabular_nums())
                                            .child(
                                                div()
                                                    .size(px(6.))
                                                    .rounded(px(2.))
                                                    .flex_none()
                                                    .bg(token_kind_color(s.key)),
                                            )
                                            .child(t(s.label_key))
                                            .child(
                                                div()
                                                    .text_color(theme::text())
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(compact(s.tokens as f64)),
                                            )
                                    })),
                            )
                            .children(cache.map(|c| {
                                div()
                                    .ml_auto()
                                    .flex()
                                    .items_center()
                                    .gap(px(5.))
                                    .child(metric_label(t("dashboard.hero.cacheHit"), "actions", "zap"))
                                    .child(div().text_color(theme::text()).font_weight(FontWeight::SEMIBOLD).child(c))
                            })),
                    ),
            )
            .into_any_element()
    }

    /// `#dashVelocity` (`renderVelocity`).
    fn render_dashboard_velocity(&mut self, o: &Overview, cx: &mut Context<Self>) -> AnyElement {
        let vel = self.dashboard_live_rate().unwrap_or_default();
        let burn = self.token_rate_burn();
        let live = vel.has_sample && !vel.idle;
        let unit = |b: bool| t(if b { "edgeDock.rate.burnUnit" } else { "edgeDock.rate.speedUnit" });
        let running = o.running;
        let status = if running > 0 {
            t_with("dashboard.fleet.activeAgents", &[("count", &running.to_string())])
        } else if !vel.has_sample {
            t("dashboard.velocity.noSample")
        } else if live {
            t("dashboard.velocity.live")
        } else {
            t("dashboard.velocity.idle")
        };
        let lit = running > 0 || live;
        let format_rate = |v: f64| tm_core::compact::format(v);
        let value = if vel.has_sample { format_rate(vel.primary_value) } else { "—".into() };
        let secondary = match (vel.has_sample, vel.secondary_value) {
            (true, Some(v)) => format!("≈ {} {}", format_rate(v), unit(!burn)),
            _ => "—".into(),
        };
        let points = vel.points.clone();
        let spark = canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                let sx = |x: f32| bounds.origin.x + px((x + 3.) / 150. * w);
                let sy = |y: f32| bounds.origin.y + px(y / 64. * h);
                // `.dash-velocity-baseline`
                let mut base = PathBuilder::stroke(px(1.));
                base.move_to(point(sx(0.), sy(59.)));
                base.line_to(point(sx(144.), sy(59.)));
                if let Ok(p) = base.build() {
                    window.paint_path(p, alpha(theme::line_rgb(), 0.14));
                }
                if points.len() > 1 {
                    let mut line = PathBuilder::stroke(px(1.75));
                    line.move_to(point(sx(points[0].0), sy(points[0].1)));
                    for p in &points[1..] {
                        line.line_to(point(sx(p.0), sy(p.1)));
                    }
                    if let Ok(p) = line.build() {
                        window.paint_path(p, theme::text());
                    }
                }
            },
        )
        .w_full()
        .h(px(54.));
        ui::glass_card()
            .flex()
            .flex_col()
            .justify_between()
            .gap(px(8.))
            .h_full()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(ui::section_label(t("dashboard.velocity.title")))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .text_size(ts(10.5))
                            .text_color(if lit { theme::text() } else { theme::readable_muted() })
                            .when(lit, |el| el.opacity(0.88))
                            .child(
                                div()
                                    .size(px(6.))
                                    .rounded_full()
                                    .bg(if lit { theme::success() } else { theme::readable_muted() })
                                    .opacity(if lit { 1. } else { 0.5 }),
                            )
                            .child(status),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(14.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .id("dash-velocity-figure")
                                    .flex()
                                    .items_baseline()
                                    .gap(px(6.))
                                    .rounded(px(8.))
                                    .px(px(6.))
                                    .mx(px(-6.))
                                    .py(px(2.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                                    .when(!live, |el| el.opacity(0.68))
                                    // `els.velocityFigure` click saves `tokenRateMode`
                                    // (dashboard.js:5655), shared with every surface.
                                    .on_click(
                                        cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_token_rate_mode(cx)),
                                    )
                                    .child(
                                        div()
                                            .font_family(theme::display_font())
                                            .text_size(ts(30.))
                                            .line_height(ts(30.))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::number())
                                            .font_features(tabular_nums())
                                            // `animateMetricText(els.velocityValue, …)`
                                            .child(crate::shell::rolled_number(
                                                "dash-velocity",
                                                &value,
                                                None,
                                                1000.,
                                                ts(30.),
                                                &|_| String::new(),
                                            )),
                                    )
                                    .child(
                                        div()
                                            .text_size(ts(12.5))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::readable_muted())
                                            .child(unit(burn)),
                                    ),
                            )
                            .child(
                                div()
                                    .text_size(ts(11.))
                                    .text_color(theme::readable_muted())
                                    .font_features(tabular_nums())
                                    .truncate()
                                    .child(secondary),
                            ),
                    )
                    .child(div().w(relative(0.46)).min_w(px(110.)).when(!live, |el| el.opacity(0.68)).child(spark)),
            )
            .child(
                // `.dash-velocity-models`: three rows tall.
                div()
                    .id("dash-velocity-models")
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .h(px(3. * 11. * 1.3 + 2. * 5.))
                    .overflow_y_scroll()
                    .children(vel.models.iter().map(|m| {
                        div()
                            .flex()
                            .items_center()
                            .gap(px(7.))
                            .text_size(ts(11.))
                            .line_height(relative(1.3))
                            .child(ui::model_mark(&m.id, 12., self.settings.show_tool_icons))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(6.))
                                    .child(div().truncate().opacity(0.9).child(m.id.clone()))
                                    .children(m.device.clone().map(|d| {
                                        div().truncate().text_size(ts(10.)).text_color(theme::readable_muted()).child(d)
                                    })),
                            )
                            .child(
                                div().text_color(theme::readable_muted()).font_features(tabular_nums()).child(format!(
                                    "{} {}",
                                    format_rate(m.value),
                                    unit(burn)
                                )),
                            )
                    })),
            )
            .into_any_element()
    }

    /// `#dashActivityCol`: Live Flow, the 3D skyline (M8b) or the 2D heatmap.
    fn render_dashboard_stage(&mut self, o: &Overview, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let view = self.settings.dashboard.stage_view.clone();
        let is_flow = view == "flow";
        let narrow = self.dashboard_narrow();
        let views = [
            ("flow", "dashboard.stage.flow"),
            ("3d", "dashboard.stage.activity3d"),
            ("2d", "dashboard.stage.activity2d"),
        ];
        let stage_seg = ui::seg(
            "dash-stage-view",
            views
                .into_iter()
                .map(|(id, key)| {
                    SegItem::new(format!("dash-stage-{id}"), t(key), view == id).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            if this.settings.dashboard.stage_view != id {
                                this.settings.dashboard.stage_view = id.into();
                                this.save_settings();
                                this.dashboard.motion_started = Some(std::time::Instant::now());
                                cx.notify();
                            }
                        },
                    ))
                })
                .collect(),
            SegSize::Sm,
        );
        let metric = self.dashboard.heatmap_metric;
        let metric_seg = (!is_flow).then(|| {
            ui::seg(
                "dash-heatmap-metric",
                [(Metric::Tokens, "tokens"), (Metric::Cost, "cost")]
                    .into_iter()
                    .map(|(m, id)| {
                        SegItem::new(format!("dash-heat-{id}"), t(&format!("dashboard.heatmap.{id}")), metric == m)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.dashboard.heatmap_metric = m;
                                this.settings.dashboard.heatmap_metric = Some(id.into());
                                this.save_settings();
                                cx.notify();
                            }))
                    })
                    .collect(),
                SegSize::Sm,
            )
        });
        let peak = o.summary.peak_day_tokens;
        let meta = (!is_flow && peak > 0).then(|| format!("{}: {}", t("trends.peakDay"), compact(peak as f64)));
        let body: AnyElement = match view.as_str() {
            "flow" => self.render_dashboard_topology(o, window, cx),
            "3d" => {
                self.render_dashboard_skyline(o, window, cx).unwrap_or_else(|| self.render_dashboard_heatmap(o, cx))
            }
            _ => self.render_dashboard_heatmap(o, cx),
        };
        ui::glass_card()
            .flex()
            .flex_col()
            .h_full()
            .when(view != "2d", |el| el.min_h(px(368.)))
            .child(
                ui::section_head()
                    // Narrow view: the switches wrap under the title.
                    .when(narrow, |el| el.flex_wrap().gap_y(px(6.)))
                    .child(
                        // The flow stage hides its title visually (`[data-stage="flow"]`).
                        div().flex().flex_wrap().items_baseline().gap_x(px(10.)).when(!narrow, |el| el.min_w_0()).when(
                            !is_flow,
                            |el| {
                                el.child(ui::section_title(t("dashboard.heatmap.title")))
                                    .children(meta.map(ui::surface_sub))
                            },
                        ),
                    )
                    .child(div().flex().items_center().gap(px(7.)).flex_none().children(metric_seg).child(stage_seg)),
            )
            .child(body)
            .into_any_element()
    }

    /// The 2D activity heatmap (`contribHeatmap` + `heatmapSvg`) with its
    /// summary and legend.
    fn render_dashboard_heatmap(&mut self, o: &Overview, cx: &mut Context<Self>) -> AnyElement {
        let today = tm_collector::graph::local_today_key();
        let start = {
            use chrono::Datelike;
            let end = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").unwrap_or_default();
            let months = end.year() * 12 + end.month0() as i32 - 11;
            format!("{:04}-{:02}-01", months.div_euclid(12), months.rem_euclid(12) + 1)
        };
        let cost_metric = self.dashboard.heatmap_metric == Metric::Cost;
        let heat = model::contrib_heatmap(&o.history_daily, &start, &today, cost_metric);
        if heat.cells.is_empty() {
            return div().flex_1().min_h(px(296.)).into_any_element();
        }
        let insights = model::build_activity_insights(&o.history_daily, &start, &today);
        let ledger: std::collections::HashMap<String, (String, Rgba)> = {
            let rows = model::filter_trend_daily(&o.history_daily, model::Axis::Client, &Default::default());
            model::build_daily_ledger(&rows, model::Axis::Client)
                .into_iter()
                .filter_map(|r| r.top.map(|top| (r.date, (top.label, ui::client_color(&top.id)))))
                .collect()
        };
        let weeks = heat.weeks;
        let cells = heat.cells.clone();
        // `animateHeatmapEntry`: on entry the cells fade in column by column.
        let span = weeks.saturating_sub(1).max(1) as f32;
        let column_alpha: Vec<f32> =
            (0..weeks).map(|col| super::motion::heat_cell(&col.to_string(), col as f32 / span)).collect();
        let entry_alpha: Vec<f32> = cells.iter().map(|c| column_alpha.get(c.col).copied().unwrap_or(1.)).collect();
        let months = heat.month_labels.clone();
        // Narrow view: the whole year still fits (smaller cells, tighter gap).
        let narrow = self.dashboard_narrow();
        let gap = if narrow { 1.5f32 } else { 3. };
        let min_cell = if narrow { 2. } else { 8. };
        let last_pitch = self.dashboard.heat_geometry.get().1;
        let hovered = self.dashboard.hover.as_ref().and_then(|(k, _)| k.strip_prefix("heat:").map(str::to_string));
        let geometry = self.dashboard.heat_geometry.clone();
        let paint_geometry = geometry.clone();
        let grid = canvas(
            |_, _, _| {},
            move |bounds, _, window, cx| {
                let avail = f32::from(bounds.size.width) - 4.;
                let cell = ((avail - weeks as f32 * gap) / weeks as f32).clamp(min_cell, 20.);
                let pitch = cell + gap;
                let grid_w = weeks as f32 * pitch - gap;
                let ox = bounds.origin.x + px(((f32::from(bounds.size.width) - grid_w) / 2.).max(0.));
                let oy = bounds.origin.y + px(6.);
                paint_geometry.set((point(ox, oy), pitch, cell));
                for (c, entry) in cells.iter().zip(&entry_alpha) {
                    let color = match c.intensity {
                        0 => alpha(theme::overlay_rgb(), 0.03),
                        1 => alpha(theme::chart_heat_rgb(1), 0.18),
                        2 => alpha(theme::chart_heat_rgb(2), 0.45),
                        3 => alpha(theme::chart_heat_rgb(3), 0.8),
                        _ => alpha(theme::chart_heat_rgb(4), 1.),
                    };
                    let origin = point(ox + px(c.col as f32 * pitch), oy + px(c.row as f32 * pitch));
                    let mut color = color;
                    color.a *= *entry;
                    let mut q = fill(Bounds::new(origin, size(px(cell), px(cell))), color);
                    q.corner_radii = Corners::all(px(2.5));
                    if hovered.as_deref() == Some(c.date.as_str()) {
                        q.border_widths = Edges::all(px(1.));
                        q.border_color = theme::text().into();
                    }
                    window.paint_quad(q);
                }
                let label_y = oy + px(7. * pitch - gap + 3.);
                for (col, ym) in &months {
                    let text = super::month_label(ym);
                    ui::paint_text(
                        window,
                        cx,
                        &text,
                        point(ox + px(*col as f32 * pitch), label_y),
                        ts(10.),
                        theme::readable_muted(),
                        TextAlign::Left,
                    );
                }
            },
        )
        .w_full()
        // Seven rows at the last frame's pitch (wide: up to 20px cells).
        .h(px(if narrow && last_pitch > 1. { 7. * last_pitch + 24. } else { 7. * 23. + 24. }));
        let summary = (insights.active_days > 0).then(|| {
            let avg =
                if cost_metric { cost_compact(insights.daily_avg_cost, 0) } else { compact(insights.daily_avg_tokens) };
            format!(
                "{} · {}",
                t_with("dashboard.heatmap.activeSummary", &[("days", &insights.active_days.to_string())]),
                t_with("dashboard.heatmap.dailyAvg", &[("value", &avg)])
            )
        });
        // `showHeatTooltip` / `openHeatmapDay`: the cell under the pointer.
        let days: std::collections::HashMap<String, (u64, f64, u64)> =
            o.history_daily.iter().map(|d| (d.date.clone(), (d.tokens, d.cost, d.unpriced))).collect();
        let cell_at = {
            let cells = heat.cells.clone();
            move |pos: Point<Pixels>| -> Option<String> {
                let (origin, pitch, cell) = geometry.get();
                let x = f32::from(pos.x - origin.x);
                let y = f32::from(pos.y - origin.y);
                if x < 0. || y < 0. || x % pitch > cell || y % pitch > cell {
                    return None;
                }
                let (col, row) = ((x / pitch) as usize, (y / pitch) as usize);
                cells.iter().find(|c| c.col == col && c.row == row).map(|c| c.date.clone())
            }
        };
        let click_at = cell_at.clone();
        let grid = div()
            .id("dash-heatmap")
            .w_full()
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, window, cx| match cell_at(e.position) {
                Some(date) => {
                    let key = format!("heat:{date}");
                    if this.dashboard.hover.as_ref().is_some_and(|(k, _)| *k == key) {
                        return;
                    }
                    let day = days.get(&date);
                    let mut tip = Tip { head: Some(super::long_date(&date)), ..Tip::default() };
                    match day {
                        Some((tokens, usd, unpriced)) => {
                            tip.rows.push((None, t("dashboard.heatmap.tokens").to_string(), compact(*tokens as f64)));
                            if *usd > 0. || *unpriced > 0 {
                                tip.rows.push((None, t("dashboard.heatmap.cost").to_string(), cost(*usd, *unpriced)));
                            }
                            if let Some((label, color)) = ledger.get(&date) {
                                tip.rows.push((Some(*color), t("dashboard.ledger.topTool").to_string(), label.clone()));
                            }
                            if *unpriced > 0 {
                                tip.subs.push(
                                    t_with("usage.excludedFromCost", &[("tokens", &super::exact(*unpriced))])
                                        .to_string(),
                                );
                            }
                        }
                        None => tip.subs.push(t("dashboard.noRecord").to_string()),
                    }
                    this.set_dashboard_hover(true, &key, tip, window, cx);
                }
                None => {
                    if this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("heat:")) {
                        this.dashboard.hover = None;
                        cx.notify();
                    }
                }
            }))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if !*hovered && this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("heat:")) {
                    this.dashboard.hover = None;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, e: &ClickEvent, _, cx| {
                if let Some(date) = click_at(e.position()) {
                    this.dashboard.drawer = Some(super::Drawer::Day { date, axis: model::Axis::Client });
                    cx.notify();
                }
            }))
            .child(grid);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .child(div().flex_1().flex().items_center().py(px(6.)).child(grid))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .mt(px(8.))
                    .child(
                        div()
                            .text_size(ts(10.5))
                            .text_color(theme::readable_muted())
                            .font_features(tabular_nums())
                            .truncate()
                            .child(summary.unwrap_or_default()),
                    )
                    .child(heat_legend()),
            )
            .into_any_element()
    }

    /// `#dashQuotasCard`
    fn render_dashboard_quotas(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let used = self.settings.show_limit_used;
        let highlight = self.settings.dashboard.highlight_low_limits;
        let order = self.settings.dashboard.quota_provider_order.clone();
        let body = if self.settings.limits_enabled { self.dashboard_limits_body(highlight, &order, cx) } else { None };
        let count = if body.is_some() {
            t(if used { "settings.limits.barsUsed" } else { "settings.limits.barsRemaining" })
        } else {
            t("dashboard.quotas.empty")
        };
        ui::glass_card()
            .flex()
            .flex_col()
            .h_full()
            .child(ui::section_head().child(ui::section_title(t("home.limits"))).child(ui::surface_sub(count)))
            .child(div().id("dash-quotas").flex_1().min_h(px(152.)).overflow_y_scroll().pr(px(2.)).child(
                body.map(|b| b.into_any_element()).unwrap_or_else(|| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(12.))
                        .children((0..3).map(|_| {
                            div().flex().flex_col().gap(px(6.)).child(ui::ghost_bar(90., 9.)).child(
                                div()
                                    .flex()
                                    .gap(px(8.))
                                    .child(ui::ghost_bar(40., 7.))
                                    .child(div().flex_1().child(ui::ghost_bar(160., 4.))),
                            )
                        }))
                        .into_any_element()
                }),
            ))
            .into_any_element()
    }

    /// Show or clear the Dashboard tooltip (`positionTooltip`).
    pub(super) fn set_dashboard_hover(
        &mut self,
        hovered: bool,
        key: &str,
        tip: Tip,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            self.dashboard.hover = Some((key.to_string(), tip));
            self.dashboard.hover_at = window.mouse_position();
        } else if self.dashboard.hover.as_ref().is_some_and(|(k, _)| k == key) {
            self.dashboard.hover = None;
        }
        cx.notify();
    }
}

/// `formatHeroPercent(share)`
fn format_hero_percent(share: f64) -> String {
    let pct = share * 100.;
    if pct > 0. && pct < 1. { "<1%".into() } else { format!("{}%", pct.round()) }
}

/// `.dash-hero-metric-label` with its icon.
fn metric_label(label: SharedString, group: &str, icon: &str) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(4.))
        .child(svg().path(ui_icon(group, icon)).size(px(11.)).flex_none().text_color(theme::readable_muted()))
        .child(label)
}

/// One `.dash-hero-activity` entry: value above its label.
fn hero_metric(value: String, group: &str, icon: &str, label: SharedString) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(3.))
        .min_w_0()
        .child(
            div()
                .font_family(theme::display_font())
                .text_size(ts(15.))
                .line_height(relative(1.15))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .font_features(tabular_nums())
                .child(value),
        )
        .child(metric_label(label, group, icon))
}

/// `#dashHeatLegend`: Less, five swatches, More.
fn heat_legend() -> Div {
    let swatch = |c: Rgba| div().size(px(10.)).rounded(px(2.5)).flex_none().bg(c);
    div()
        .flex()
        .items_center()
        .justify_end()
        .gap(px(5.))
        .text_size(ts(10.))
        .text_color(theme::readable_muted())
        .opacity(0.78)
        .child(div().px(px(2.)).child(t("home.less")))
        .child(swatch(alpha(theme::overlay_rgb(), 0.03)))
        .child(swatch(alpha(theme::chart_heat_rgb(1), 0.18)))
        .child(swatch(alpha(theme::chart_heat_rgb(2), 0.45)))
        .child(swatch(alpha(theme::chart_heat_rgb(3), 0.8)))
        .child(swatch(alpha(theme::chart_heat_rgb(4), 1.)))
        .child(div().px(px(2.)).child(t("home.more")))
}

/// `#dashCards` (`statsCards(summary)` + `statsCardsHtml`).
fn render_stat_cards(
    o: &Overview,
    window: &Window,
    width: std::rc::Rc<std::cell::Cell<f32>>,
    narrow: bool,
) -> AnyElement {
    let s = &o.summary;
    let cards: [(&str, String); 8] = [
        ("dashboard.stat.totalTokens", compact(s.total_tokens as f64)),
        ("dashboard.stat.totalCost", cost_compact(s.total_cost, s.unpriced)),
        ("trends.activeDays", compact(s.active_days as f64)),
        ("trends.currentStreak", compact(s.current_streak as f64)),
        ("trends.activeTime", duration_compact(s.active_time_ms)),
        ("trends.peakDay", compact(s.peak_day_tokens as f64)),
        (
            "dashboard.stat.favoriteModel",
            if s.favorite_model.is_empty() { "—".into() } else { s.favorite_model.clone() },
        ),
        ("dashboard.stat.messages", compact(s.messages as f64)),
    ];
    let count = cards.len();
    // `balanceStatCards`: each column fits its value and label
    // (`statCardColumnWidths`, 24px padding as safety).
    let measure = |text: &str, size: f32, weight: FontWeight, family: SharedString| {
        let run = TextRun {
            len: text.len(),
            font: Font { family, weight, ..Font::default() },
            color: theme::text().into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        f32::from(window.text_system().shape_line(SharedString::from(text.to_string()), px(size), &[run], None).width)
    };
    let contents: Vec<f32> = cards
        .iter()
        .map(|(key, value)| {
            measure(value, f32::from(ts(17.)), FontWeight(650.), theme::display_font()).max(measure(
                &t(key),
                f32::from(ts(10.5)),
                FontWeight::MEDIUM,
                theme::ui_font(),
            ))
        })
        .collect();
    let total = width.get();
    let columns = model::stat_card_column_widths(&contents, total, None, 24.);
    let measure_cell = width.clone();
    div()
        .id("dash-cards")
        .relative()
        .child(canvas(move |b, _, _| measure_cell.set(f32::from(b.size.width)), |_, _, _, _| {}).absolute().inset_0())
        .flex_none()
        .flex()
        // Narrow: two per row; the favourite model and messages take a row
        // each so the model name is not cut.
        .when(narrow, |el| el.flex_wrap().gap_y(px(12.)))
        .py(px(13.))
        .rounded(px(14.))
        .border_1()
        .border_color(ui::card_border())
        .bg(ui::card_bg())
        .children(cards.into_iter().enumerate().map(|(i, (key, value))| {
            div()
                .relative()
                .map(|el| match columns.get(i) {
                    _ if narrow => el.flex_none().w(relative(if i >= 6 { 1. } else { 0.5 })),
                    Some(w) if total > 0. => el.w(px(*w)).flex_none(),
                    _ => el.flex_1(),
                })
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(5.))
                .py(px(2.))
                .px(px(12.))
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .font_family(theme::display_font())
                        .text_size(ts(17.))
                        .line_height(relative(1.15))
                        .font_weight(FontWeight(650.))
                        .font_features(tabular_nums())
                        // `animateMetricText(valText, formatStatCard(c))`
                        .child(crate::shell::rolled_number(
                            &format!("dash-card-{i}"),
                            &value,
                            None,
                            1000.,
                            ts(17.),
                            &|_| String::new(),
                        )),
                )
                .child(
                    div()
                        .max_w_full()
                        .truncate()
                        .text_size(ts(10.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(theme::readable_muted())
                        .child(t(key)),
                )
                .when(i + 1 < count && (!narrow || (i < 6 && i % 2 == 0)), |el| {
                    el.child(
                        div()
                            .absolute()
                            .right_0()
                            .top(relative(0.5))
                            .mt(px(-14.))
                            .w(px(1.))
                            .h(px(28.))
                            .bg(alpha(theme::line_rgb(), 0.075)),
                    )
                })
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[::core::prelude::v1::test]
    fn the_network_block_is_a_table_where_one_fits() {
        use super::{NetworkPlace::*, network_place};
        let place = |room| network_place(room, 58., 250., 290.);
        // 12 + 250 + 10 + 1 + 10 + 58: one point less and it is the lines.
        assert_eq!((place(341.), place(340.)), (Table(250.), Lines(300.)));
        // It takes the room up to what it wants.
        assert_eq!((place(360.), place(900.)), (Table(269.), Table(290.)));
        assert_eq!(network_place(900., 58., 250., 420.), Table(420.));
        // Longer stats leave it less.
        assert_eq!(network_place(341., 59., 250., 290.), Lines(300.));
        assert_eq!((place(186.), place(185.)), (Lines(170.), Below));
        // What a check brings changes the width it wants, never the place.
        for room in (0..900).map(|room| room as f32) {
            let kind = |wanted| std::mem::discriminant(&network_place(room, 58., 250., wanted));
            assert_eq!(kind(290.), kind(500.));
        }
    }
}
