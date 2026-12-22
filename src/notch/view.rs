//! The notch's page (upstream `renderer/notch/renderer.js`, `panel.js` and
//! `notch.css`): the shell outline, the collapsed summary in its ears and the
//! open panel with its band (page tabs, live rate, refresh) and the Home,
//! Limits, Sessions and Breakdown pages. Lengths are CSS pixels scaled by
//! the notch size (`--notch-zoom`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controller::{Frame, Layout};
use super::data::{
    BREAKDOWN_ROWS, FitItem, LimitColumn, NotchData, PeriodModel, SessionModel, Summary, SummaryItem, allocate_summary,
    breakdown_rows, fit_summary_items, month_long, weekday_narrow,
};
use super::geometry::{Slots, metrics as m};
use super::window::NotchState;
use crate::edge_dock::shapes::Cmd;
use crate::i18n::{t, t_with};
use crate::theme;

/// `LIMIT_COLUMNS`
const LIMIT_COLUMNS: usize = 3;
/// `.notch-wave i` heights.
const WAVE: [f32; 5] = [7., 13., 9., 15., 6.];

/// The ink the shell's content uses: the widget theme, or the dark palette
/// on a camera-attached or pure-black shell (`notch-black`,
/// `.is-notch-attached`, `notch-hardware-light`).
#[derive(Clone, Copy)]
struct Ink {
    text: Rgba,
    muted: Rgba,
    faint: Rgba,
    overlay: u32,
}

impl Ink {
    fn new(dark: bool) -> Self {
        let (text, muted, overlay) = if dark {
            (rgba(0xffffffff), rgba(0xffffff94), 0xffffff)
        } else {
            (theme::text(), theme::muted(), theme::overlay_rgb())
        };
        Ink { text, muted, faint: Rgba { a: muted.a * 0.82, ..muted }, overlay }
    }
    fn fill(&self) -> Rgba {
        theme::alpha(self.overlay, 0.055)
    }
    fn fill_strong(&self) -> Rgba {
        theme::alpha(self.overlay, 0.13)
    }
    fn rule(&self) -> Rgba {
        theme::alpha(self.overlay, 0.085)
    }
}

pub struct NotchView {
    state: Entity<NotchState>,
    reported: Option<Slots>,
    _observe: Subscription,
}

impl NotchView {
    pub fn new(state: Entity<NotchState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        NotchView { state, reported: None, _observe: observe }
    }
}

fn text_width(window: &Window, text: &str, family: SharedString, weight: FontWeight, size: f32) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    let run = TextRun {
        len: text.len(),
        font: Font { family, weight, ..font(theme::ui_font()) },
        color: theme::text().into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(window.text_system().shape_line(SharedString::from(text.to_string()), px(size), &[run], None).width)
}

fn paint_commands(window: &mut Window, origin: gpui_kit::Point<Pixels>, cmds: &[Cmd], fill: Rgba, line: Option<Rgba>) {
    let at = |x: f64, y: f64| point(origin.x + px(x as f32), origin.y + px(y as f32));
    let build = |mut builder: PathBuilder, close: bool| {
        for c in cmds {
            match *c {
                Cmd::M(x, y) => builder.move_to(at(x, y)),
                Cmd::L(x, y) => builder.line_to(at(x, y)),
                Cmd::C(a, b, c2, d, e, f) => builder.cubic_bezier_to(at(e, f), at(a, b), at(c2, d)),
                Cmd::Z if close => builder.close(),
                Cmd::Z => {}
            }
        }
        builder.build()
    };
    if let Ok(path) = build(PathBuilder::fill(), true) {
        window.paint_path(path, fill);
    }
    if let Some(line) = line
        && let Ok(path) = build(PathBuilder::stroke(px(1.)), false)
    {
        window.paint_path(path, line);
    }
}

/// `markNode`: a provider / client brand mark, or a dot without one.
fn mark(id: &str, size: f32, ink: Ink) -> AnyElement {
    let icon = tm_core::catalog::client(id).map(|v| v.icon).or_else(|| {
        let p = crate::views::limits::provider_icon(id);
        (p != "token-monitor").then_some(p)
    });
    match icon {
        Some(icon) => svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(ink.text)
            .into_any_element(),
        None => div()
            .size(px(size * 0.6))
            .flex_none()
            .rounded_full()
            .bg(crate::views::limits::provider_color(id))
            .into_any_element(),
    }
}

/// `clientColor`
fn client_color(id: &str) -> Rgba {
    crate::ui::vendor_fill(id)
}

/// `.notch-wave`: five static bars.
fn wave(scale: f32, accent: Rgba) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(2.5 * scale))
        .h(px(16. * scale))
        .children(WAVE.iter().map(|h| div().w(px(3. * scale)).h(px(h * scale)).rounded(px(2.)).bg(accent)))
}

fn tokens(value: u64) -> String {
    crate::native::tray_text::format_compact_tray(value as f64)
}

fn breakdown_tokens(value: u64) -> String {
    let (units, locale) = tm_core::compact::active();
    tm_core::compact::format_tokens(value as f64, units, &locale)
}

fn money(usd: f64) -> String {
    tm_core::currency::format_active(usd)
}

/// `formatRate`
fn rate_text(value: f64) -> String {
    let v = value.max(0.0);
    if v > 0.0 && v < 0.1 {
        "<0.1".into()
    } else if v > 0.0 && v < 1.0 {
        format!("{v:.1}")
    } else {
        tokens(v.round() as u64)
    }
}

impl NotchView {
    /// Measure the summary's ears and report them (`reportNotchSlots`).
    fn measure(
        &mut self,
        summary: &Summary,
        layout: &Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Vec<usize>, Vec<usize>) {
        let display = theme::display_font();
        let ui = theme::ui_font();
        let ring = false;
        let widths: Vec<(f32, f32)> = summary
            .items
            .iter()
            .map(|item| match item {
                SummaryItem::Icon { provider, .. } if provider == "app" || provider == "?" => {
                    let w = text_width(window, "Σ", display.clone(), FontWeight(650.), 18.);
                    (w, w)
                }
                SummaryItem::Icon { .. } => (if ring { 28. } else { 17. }, 17.),
                SummaryItem::Text { text, unit, .. } => {
                    let w = text_width(window, text, display.clone(), FontWeight::MEDIUM, 12.);
                    let u = unit.map_or(0., |u| {
                        3. + text_width(window, &t(&format!("notch.{u}")), ui.clone(), FontWeight::MEDIUM, 10.)
                    });
                    let ellipsis = text_width(window, "…", display.clone(), FontWeight::MEDIUM, 12.);
                    (w + u, ellipsis + u)
                }
                SummaryItem::Bars { icon, .. } => {
                    let layout = crate::native::tray_image::bars_layout(20, true);
                    let w = layout.bars_width as f32 + if icon.is_some() { 17. + 6. } else { 0. };
                    (w, w)
                }
                SummaryItem::Activity { running, waiting, .. } => {
                    let w = if *running == 1 && *waiting == 0 {
                        5. * 3. + 4. * 2.5
                    } else {
                        text_width(window, &running.to_string(), display.clone(), FontWeight::SEMIBOLD, 12. * 1.3)
                    };
                    (w, w)
                }
            })
            .collect();
        let alloc = allocate_summary(&summary.items, layout.geometry.gap_width > 0.0);
        let zoom = layout.summary_zoom as f32;
        let compact = layout.geometry.gap_width == 0.0;
        let budget = layout.summary_budget as f32;
        let gap = 6.;
        let group = |indices: &[usize]| -> Vec<FitItem> {
            if summary.session_only && indices.len() > 1 && indices.iter().all(|i| !summary.items[*i].is_reading()) {
                let w = (21. + (indices.len() - 1) as f32 * 12.) * zoom;
                return vec![FitItem { width: w as f64, minimum: w as f64, spacer: false }];
            }
            indices
                .iter()
                .map(|i| FitItem {
                    width: (widths[*i].0 * zoom) as f64,
                    minimum: (widths[*i].1 * zoom) as f64,
                    spacer: false,
                })
                .collect()
        };
        let fit = |indices: &[usize], budget: f32, optional: bool| {
            let items = group(indices);
            let primary = alloc.primary.and_then(|p| indices.iter().position(|i| *i == p));
            let f =
                fit_summary_items(&items, budget as f64, (gap * zoom) as f64, (12. * zoom) as f64, primary, optional);
            let width: f64 = f.visible.iter().map(|i| f.widths[*i]).sum::<f64>()
                + f.visible.len().saturating_sub(1) as f64 * (gap * zoom) as f64;
            let visible: Vec<usize> = if items.len() == indices.len() {
                f.visible.iter().map(|i| indices[*i]).collect()
            } else if f.visible.is_empty() {
                Vec::new()
            } else {
                indices.to_vec()
            };
            (width, f.minimum, visible)
        };
        let primary_right =
            if compact { fit(&alloc.right, f32::INFINITY, alloc.optional_right).1.min(budget as f64) } else { 0.0 };
        let left_budget =
            if compact { (budget as f64 - primary_right - (12. * zoom) as f64).max(0.0) as f32 } else { budget };
        let (left_w, _, left) = fit(&alloc.left, left_budget, false);
        let right_budget =
            if compact { (budget as f64 - left_w - (12. * zoom) as f64).max(0.0) as f32 } else { budget };
        let (right_w, _, right) = fit(&alloc.right, right_budget, alloc.optional_right);
        let slots = Slots { left: left_w.ceil(), right: right_w.ceil(), icon_inset: 0.0 };
        if self.reported != Some(slots) {
            self.reported = Some(slots);
            let state = self.state.clone();
            cx.defer(move |cx| state.update(cx, |s, cx| s.report_slots(slots, cx)));
        }
        (left, right)
    }
}

impl Render for NotchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let st = self.state.read(cx);
        let (Some(layout), Some(frame)) = (st.ctrl.layout(), st.ctrl.frame().cloned()) else {
            return div().id("notch-root").size_full().into_any_element();
        };
        let data = st.data.clone();
        let settings = st.ctrl.settings.clone();
        let expanded = st.ctrl.expanded();
        let summary_visible = st.ctrl.summary_visible();
        let refreshing = st.refreshing(cx);
        let view_state = st.view.clone();
        let show_used = st.show_used;
        let attached = layout.geometry.notched && layout.geometry.gap_width > 0.0;
        let black = settings.style == "black" || layout.geometry.notched;
        let ink = Ink::new(black);
        let notched = layout.geometry.notched;
        // `.edge-dock-shape-fill`: pure black joins the camera housing; other
        // styles paint the widget glass, opaque enough without a material.
        let fill = if black {
            rgba(0x000000ff)
        } else {
            let g = theme::glass();
            Rgba { a: g.a.max(0.9), ..g }
        };
        let line = (!black).then(theme::line);
        let commands = frame.commands.clone();
        let shell =
            canvas(|_, _, _| {}, move |b, _, window, _| paint_commands(window, b.origin, &commands, fill, line))
                .absolute()
                .size_full();
        let mut root = div()
            .id("notch-root")
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(theme::ui_font())
            .text_color(ink.text)
            .child(shell);
        if let Some(summary) = data.summary.as_ref().filter(|_| summary_visible) {
            let (left, right) = self.measure(summary, &layout, window, cx);
            root = root.child(render_summary(summary, &left, &right, &layout, &frame, ink, notched));
        }
        if frame.progress > 0.0 || expanded {
            let state = self.state.clone();
            root = root.child(render_body(
                &data,
                &layout,
                &frame,
                &settings,
                &view_state,
                ink,
                attached,
                refreshing,
                show_used,
                state,
            ));
        }
        let state = self.state.clone();
        root.on_mouse_down(MouseButton::Left, move |_, _, cx| {
            state.update(cx, |s, cx| s.press(cx));
        })
        .into_any_element()
    }
}

// ------------------------------------------------------------------ summary

#[allow(clippy::too_many_arguments)]
fn summary_part(
    item: &SummaryItem,
    scale: f32,
    ink: Ink,
    notched: bool,
    session_only: bool,
    multi: bool,
    automatic_alert: bool,
) -> AnyElement {
    match item {
        SummaryItem::Icon { provider, limit } => {
            if provider == "app" || provider == "?" {
                div()
                    .text_size(px(18. * scale))
                    .font_weight(FontWeight(650.))
                    .line_height(px(18. * scale))
                    .font_family(theme::display_font())
                    .child(if provider == "app" { "Σ" } else { "?" })
                    .into_any_element()
            } else {
                let _ = (limit, automatic_alert);
                mark(provider, 17. * scale, ink)
            }
        }
        SummaryItem::Text { text, unit, alert, available } => div()
            .flex()
            .items_baseline()
            .font_family(theme::display_font())
            .text_size(px(12. * scale))
            .font_weight(FontWeight::MEDIUM)
            .whitespace_nowrap()
            .child(
                div()
                    .text_color(if *alert {
                        theme::red()
                    } else if *available {
                        ink.text
                    } else {
                        theme::alpha(ink.overlay, 0.32)
                    })
                    .child(text.clone()),
            )
            .when_some(*unit, |el, u| {
                el.child(
                    div()
                        .ml(px(3. * scale))
                        .text_size(px(10. * scale))
                        .font_family(theme::ui_font())
                        .text_color(if notched { rgba(0xffffffad) } else { ink.muted })
                        .child(t(&format!("notch.{u}"))),
                )
            })
            .into_any_element(),
        SummaryItem::Bars { icon, rows } => {
            let l = crate::native::tray_image::bars_layout(20, true);
            div()
                .flex()
                .items_center()
                .gap(px(6. * scale))
                .when_some(icon.as_ref(), |el, p| el.child(mark(p, 17. * scale, ink)))
                .child(div().flex().flex_col().gap(px(l.bar_gap as f32 * scale)).children(rows.iter().map(|p| {
                    div()
                        .w(px(l.bars_width as f32 * scale))
                        .h(px(l.bar_height as f32 * scale))
                        .rounded(px(l.radius * scale))
                        .bg(theme::alpha(ink.overlay, 0.18))
                        .overflow_hidden()
                        .child(div().h_full().w(relative((*p as f32 / 100.).clamp(0., 1.))).bg(ink.text))
                })))
                .into_any_element()
        }
        SummaryItem::Activity { running, waiting, provider } => {
            let accent = client_color(provider);
            if *running == 1 && *waiting == 0 {
                return wave(scale, accent).into_any_element();
            }
            let count = div()
                .font_family(theme::display_font())
                .font_weight(FontWeight::SEMIBOLD)
                .text_size(px(12. * if session_only { 1.3 } else { 1.0 } * scale))
                .line_height(px(16. * scale))
                .text_color(if session_only && !multi { accent } else { ink.text })
                .child(running.to_string());
            if session_only {
                count.into_any_element()
            } else {
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(4. * scale))
                    .child(count)
                    .child(
                        div()
                            .ml(px(3. * scale))
                            .text_size(px(10. * scale))
                            .text_color(ink.muted)
                            .child(t("notch.runningUnit")),
                    )
                    .into_any_element()
            }
        }
    }
}

fn render_summary(
    summary: &Summary,
    left: &[usize],
    right: &[usize],
    layout: &Layout,
    frame: &Frame,
    ink: Ink,
    notched: bool,
) -> AnyElement {
    let zoom = layout.summary_zoom as f32;
    let scale = (frame.summary_scale as f32) * zoom;
    let height = frame.summary_height as f32;
    let multi = summary.items.iter().filter(|i| matches!(i, SummaryItem::Icon { .. })).count() > 1;
    let alert = summary.automatic == Some("alert");
    let part = |i: &usize| summary_part(&summary.items[*i], scale, ink, notched, summary.session_only, multi, alert);
    let left_content: AnyElement = if summary.session_only && left.len() > 1 {
        // `.notch-session-icons`: overlapping 21px discs.
        div()
            .flex()
            .items_center()
            .children(left.iter().enumerate().map(|(order, i)| {
                div()
                    .size(px(21. * scale))
                    .flex_none()
                    .rounded_full()
                    .bg(if notched { rgba(0x000000ff) } else { theme::glass() })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(order > 0, |el| el.ml(px(-9. * scale)))
                    .child(part(i))
            }))
            .into_any_element()
    } else {
        div().flex().items_center().gap(px(6. * scale)).children(left.iter().map(part)).into_any_element()
    };
    let right_content = div().flex().items_center().gap(px(6. * scale)).children(right.iter().map(part));
    let opacity = (1.0 - frame.progress.clamp(0.0, 1.0)) as f32;
    div()
        .absolute()
        .left_0()
        .top_0()
        .size_full()
        .opacity(opacity)
        .child(
            div()
                .absolute()
                .left(px(frame.summary_left as f32))
                .top_0()
                .h(px(height))
                .flex()
                .items_center()
                .child(left_content),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .top_0()
                .h(px(height))
                .w(px(frame.summary_right as f32))
                .flex()
                .items_center()
                .justify_end()
                .child(right_content),
        )
        .into_any_element()
}

// ------------------------------------------------------------------ panel

#[allow(clippy::too_many_arguments)]
fn render_body(
    data: &NotchData,
    layout: &Layout,
    frame: &Frame,
    settings: &super::settings::NotchSettings,
    view: &super::window::PanelView,
    ink: Ink,
    attached: bool,
    refreshing: bool,
    show_used: bool,
    state: Entity<NotchState>,
) -> AnyElement {
    let z = settings.zoom() as f32;
    let opacity = (frame.progress * 1.4 - 0.2).clamp(0.0, 1.0) as f32;
    let pad = (m::OPEN_FLARE as f32 * if attached { 1. } else { 0. } + 24.) * z;
    let band_h = if attached { layout.geometry.height as f32 } else { 34. * z };
    let gap_w = if attached { layout.geometry.gap_width as f32 } else { 0. };
    let open_w = layout.open.width as f32;
    let body_h = (frame.header_height + frame.body_height) as f32;
    let p = Panel { ink, z, data, view, show_used, warn: settings.warn_colors, state: state.clone() };
    let band = div()
        .h(px(band_h))
        .flex()
        .items_center()
        .child(div().flex_1().min_w_0().mr(px(6. * z)).child(p.tabs()))
        .child(div().w(px(gap_w)).flex_none())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .justify_end()
                .child(p.status(settings.refresh_enabled, refreshing)),
        );
    let page = match view.page.as_str() {
        "limits" => p.limits(),
        "sessions" => p.sessions(),
        "breakdown" => p.breakdown(),
        _ => p.home(),
    };
    div()
        .absolute()
        .top_0()
        .left(px(frame.body_x as f32))
        .w(px(frame.body_width as f32))
        .h(px(body_h))
        .overflow_hidden()
        .opacity(opacity)
        .child(
            div()
                .id("notch-panel")
                .absolute()
                .top_0()
                .left(px((frame.body_width as f32 - open_w) / 2.))
                .w(px(open_w))
                .h(px(layout.open.height as f32))
                .px(px(pad))
                .flex()
                .flex_col()
                .font_family(theme::ui_font())
                .text_color(ink.text)
                .child(band)
                .child(div().mt(px(6. * z)).h(px(176. * z)).flex_none().child(page)),
        )
        .into_any_element()
}

struct Panel<'a> {
    ink: Ink,
    z: f32,
    data: &'a NotchData,
    view: &'a super::window::PanelView,
    show_used: bool,
    warn: bool,
    state: Entity<NotchState>,
}

impl Panel<'_> {
    fn px(&self, v: f32) -> Pixels {
        px(v * self.z)
    }

    fn kicker(&self, text: impl Into<SharedString>) -> Div {
        div()
            .text_size(self.px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.ink.muted)
            .child(text.into().to_uppercase())
    }

    fn tabs(&self) -> Div {
        let ink = self.ink;
        let icons = [("home", "home"), ("limits", "limits"), ("sessions", "session"), ("breakdown", "model")];
        let waiting = false;
        div()
            .flex()
            .gap(self.px(2.))
            .p(self.px(2.))
            .rounded(self.px(11.))
            .bg(ink.fill())
            .w_auto()
            .max_w_full()
            .flex_none()
            .children(self.data.panel.pages.iter().map(|page| {
                let icon = icons.iter().find(|(p, _)| p == page).map_or("home", |(_, i)| *i);
                let selected = self.view.page == *page;
                let state = self.state.clone();
                let target = page.clone();
                div()
                    .id(SharedString::from(format!("notch-tab-{page}")))
                    .test_support()
                    .w(self.px(34.))
                    .h(self.px(24.))
                    .flex_none()
                    .rounded(self.px(9.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .relative()
                    .when(selected, |el| el.bg(ink.fill_strong()))
                    .child(
                        svg().path(crate::assets::ui_icon("views", icon)).size(self.px(15.)).text_color(if selected {
                            ink.text
                        } else {
                            ink.faint
                        }),
                    )
                    .when(page == "sessions" && waiting, |el| {
                        el.child(
                            div()
                                .absolute()
                                .top(self.px(3.))
                                .right(self.px(5.))
                                .size(self.px(5.))
                                .rounded_full()
                                .bg(theme::yellow()),
                        )
                    })
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        state.update(cx, |s, cx| s.select_page(&target, cx));
                    })
            }))
    }

    fn status(&self, refresh: bool, refreshing: bool) -> Div {
        let ink = self.ink;
        let rate = self.data.panel.live_rate;
        let idle = rate.is_none();
        let state = self.state.clone();
        div()
            .flex()
            .items_center()
            .gap(self.px(10.))
            .text_size(self.px(11.))
            .text_color(ink.muted)
            .whitespace_nowrap()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(self.px(6.))
                    .child(
                        svg().path(crate::assets::ui_icon("actions", "zap")).size(self.px(12.)).text_color(if idle {
                            ink.faint
                        } else {
                            ink.text
                        }),
                    )
                    .child(
                        div()
                            .text_color(if idle { ink.muted } else { ink.text })
                            .child(rate.map_or("—".into(), rate_text)),
                    )
                    .child(div().child(t("edgeDock.rate.speedUnit"))),
            )
            .when(refresh, |el| {
                el.child(div().w(px(1.)).h(self.px(12.)).bg(ink.rule())).child(
                    div()
                        .id("notch-refresh")
                        .test_support()
                        .size(self.px(24.))
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .bg(ink.fill())
                        .child(
                            svg()
                                .path(crate::assets::ui_icon("actions", "rotate-cw"))
                                .size(self.px(12.))
                                .text_color(if refreshing { ink.faint } else { ink.text }),
                        )
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            state.update(cx, |s, cx| s.refresh_limits(cx));
                        }),
                )
            })
    }

    // ---- Home -------------------------------------------------------------

    fn home(&self) -> AnyElement {
        let ink = self.ink;
        let panel = &self.data.panel;
        let week = &panel.week;
        let scrub = self.view.scrub.and_then(|i| week.days.get(i)).filter(|d| !d.today && d.tokens.is_some());
        let (label, big, cost) = match scrub {
            Some(day) => (
                weekday_narrow(&day.date),
                day.tokens.map_or("—".into(), tm_core::format::number),
                day.cost_usd.map(money).unwrap_or_default(),
            ),
            None => (
                t("notch.today").to_string(),
                if panel.today.available { tm_core::format::number(panel.today.tokens) } else { "—".into() },
                if panel.today.available { money(panel.today.cost_usd) } else { String::new() },
            ),
        };
        let kicker = div()
            .flex()
            .items_center()
            .gap(self.px(8.))
            .h(self.px(12.))
            .child(self.kicker(label).when(scrub.is_some(), |el| el.text_color(theme::blue())))
            .when_some(scrub, |el, d| {
                let date = format!(
                    "{}/{}",
                    d.date.get(5..7).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0),
                    d.date.get(8..10).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0)
                );
                el.child(div().text_size(self.px(10.5)).text_color(theme::blue()).child(date))
            });
        let left = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .h_full()
            .child(kicker)
            .child(
                div()
                    .mt(self.px(12.))
                    .font_family(theme::display_font())
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(self.px(40.))
                    .line_height(self.px(42.))
                    .text_color(ink.text)
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .child(big),
            )
            .child(div().mt(self.px(9.)).min_h(self.px(12.)).text_size(self.px(12.)).text_color(ink.muted).child(cost))
            .child(self.home_now())
            .child(self.home_fuel());
        div().size_full().flex().gap(self.px(34.)).child(left).child(self.week()).into_any_element()
    }

    fn home_now(&self) -> Div {
        let ink = self.ink;
        let sessions = &self.data.panel.sessions;
        let wrap = div().mt_auto().py(self.px(9.)).border_t_1().border_color(ink.rule());
        let row = sessions.iter().find(|s| s.running).or(sessions.first());
        let Some(row) = row else {
            return wrap.text_size(self.px(11.)).text_color(ink.faint).child(t("notch.noSessions"));
        };
        let live = row.running;
        let accent = client_color(&row.client);
        let meta = div()
            .mt(self.px(5.))
            .flex()
            .items_center()
            .gap(self.px(7.))
            .text_size(self.px(10.5))
            .text_color(ink.muted)
            .whitespace_nowrap()
            .overflow_hidden()
            .when(live, |el| el.child(wave(self.z * 0.66, accent)))
            .child(self.session_meta(row, live, true));
        wrap.flex()
            .items_center()
            .gap(self.px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(self.session_heading(row, 12., if live { ink.text } else { ink.muted }))
                    .child(meta),
            )
            .child(
                div()
                    .text_size(self.px(14.))
                    .text_color(ink.text)
                    .whitespace_nowrap()
                    .child(tm_core::format::number(row.tokens)),
            )
    }

    fn home_fuel(&self) -> Div {
        let ink = self.ink;
        let mut row = div()
            .flex()
            .items_center()
            .gap(self.px(12.))
            .pt(self.px(10.))
            .border_t_1()
            .border_color(ink.rule())
            .text_size(self.px(11.5))
            .text_color(ink.muted)
            .whitespace_nowrap()
            .overflow_hidden();
        if self.data.panel.fuel.is_empty() {
            return row.child(div().text_color(ink.faint).child(t("notch.noLimits")));
        }
        for item in &self.data.panel.fuel {
            let mut group =
                div().flex().items_center().gap(self.px(6.)).flex_none().child(mark(&item.provider, 12. * self.z, ink));
            for (i, r) in item.readings.iter().enumerate() {
                if i > 0 {
                    group = group.child(div().text_color(ink.faint).child("·"));
                }
                let text = r.map_or("—".into(), |r| format!("{}%", if self.show_used { 100.0 - r } else { r }));
                group = group.child(div().text_color(self.tone(*r).unwrap_or(ink.text)).child(text));
            }
            row = row.child(group);
        }
        row
    }

    /// `severity(remaining)` with warning colours on.
    fn tone(&self, remaining: Option<f64>) -> Option<Rgba> {
        if !self.warn {
            return None;
        }
        match crate::edge_dock::cells::remaining_severity(remaining) {
            "critical" => Some(theme::red()),
            "low" => Some(theme::yellow()),
            _ => None,
        }
    }

    fn week(&self) -> Div {
        let ink = self.ink;
        let week = &self.data.panel.week;
        let max = week.days.iter().filter_map(|d| d.tokens).max().unwrap_or(0).max(1);
        let total: u64 = week.days.iter().filter_map(|d| d.tokens).sum();
        let cost: f64 = week.days.iter().filter_map(|d| d.cost_usd).sum();
        let month = self
            .view
            .scrub
            .and_then(|i| week.days.get(i))
            .or(week.days.last())
            .and_then(|d| d.date.get(5..7)?.parse::<u32>().ok())
            .unwrap_or(1);
        let partial = !week.complete || week.days.iter().any(|d| d.tokens.is_none());
        let state = self.state.clone();
        let bars =
            div().id("notch-week-bars").mt(self.px(14.)).h(self.px(76.)).flex().items_end().gap(self.px(8.)).children(
                week.days.iter().enumerate().map(|(index, day)| {
                    let share =
                        day.tokens.map_or(0.0, |v| if v == 0 { 0.0 } else { (v as f64 / max as f64 * 100.0).max(8.0) });
                    let hovered = self.view.scrub == Some(index);
                    let colors = day.today || hovered;
                    let mut bar = div()
                        .w_full()
                        .h(relative(share as f32 / 100.))
                        .rounded(self.px(6.))
                        .overflow_hidden()
                        .flex()
                        .flex_col_reverse()
                        .bg(if day.today && day.clients.is_empty() {
                            theme::blue()
                        } else if hovered {
                            theme::alpha(ink.overlay, 0.32)
                        } else {
                            theme::alpha(ink.overlay, 0.15)
                        });
                    if colors && day.tokens.unwrap_or(0) > 0 {
                        let attributed: u64 = day.clients.iter().map(|c| c.1).sum();
                        for (client, v) in &day.clients {
                            bar = bar
                                .child(div().w_full().flex_grow(*v as f32).flex_basis(px(0.)).bg(client_color(client)));
                        }
                        let rest = day.tokens.unwrap_or(0).saturating_sub(attributed);
                        if rest > 0 && !day.clients.is_empty() {
                            bar = bar.child(
                                div()
                                    .w_full()
                                    .flex_grow(rest as f32)
                                    .flex_basis(px(0.))
                                    .bg(theme::alpha(ink.overlay, 0.28)),
                            );
                        }
                    }
                    let state = state.clone();
                    div()
                        .id(SharedString::from(format!("notch-day-{index}")))
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .flex()
                        .flex_col()
                        .justify_end()
                        .when(day.tokens.is_none(), |el| {
                            el.child(div().mx_auto().w(self.px(8.)).h(self.px(2.)).bg(theme::alpha(ink.overlay, 0.25)))
                        })
                        .child(bar)
                        .on_hover(move |hover, _, cx| {
                            let on = *hover;
                            state.update(cx, |s, cx| {
                                let next = if on {
                                    Some(index)
                                } else if s.view.scrub == Some(index) {
                                    None
                                } else {
                                    s.view.scrub
                                };
                                if s.view.scrub != next {
                                    s.view.scrub = next;
                                    cx.notify();
                                }
                            });
                        })
                }),
            );
        let names = div().mt(self.px(9.)).flex().gap(self.px(8.)).children(week.days.iter().map(|d| {
            div()
                .flex_1()
                .text_center()
                .font_family(theme::display_font())
                .text_size(self.px(10.5))
                .text_color(if d.today { ink.text } else { ink.faint })
                .child(weekday_narrow(&d.date))
        }));
        let dates = div().mt(self.px(7.)).flex().gap(self.px(8.)).children(week.days.iter().map(|d| {
            let day = d.date.get(8..10).and_then(|s| s.parse::<u32>().ok()).unwrap_or(0).to_string();
            div().flex_1().flex().justify_center().child(
                div()
                    .font_family(theme::display_font())
                    .text_size(self.px(11.5))
                    .line_height(self.px(18.))
                    .text_center()
                    .when(d.today, |el| {
                        el.w(self.px(22.))
                            .rounded(self.px(9.))
                            .bg(ink.text)
                            .text_color(rgba(0x000000ff))
                            .font_weight(FontWeight::BOLD)
                    })
                    .when(!d.today, |el| el.text_color(ink.muted))
                    .child(day),
            )
        }));
        let foot = div()
            .mt_auto()
            .flex()
            .justify_between()
            .items_baseline()
            .gap(self.px(16.))
            .text_size(self.px(11.5))
            .whitespace_nowrap()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(self.px(5.))
                    .child(div().text_color(ink.text).child(tokens(total)))
                    .when(partial, |el| {
                        el.child(
                            svg()
                                .path(crate::assets::ui_icon("actions", "circle-exclamation-point"))
                                .size(self.px(11.))
                                .text_color(ink.faint),
                        )
                    }),
            )
            .when(cost > 0.0, |el| el.child(div().text_color(ink.muted).child(money(cost))));
        div()
            .w(self.px(236.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_baseline()
                    .child(
                        div()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(self.px(16.))
                            .child(month_long(month)),
                    )
                    .child(div().text_size(self.px(10.5)).text_color(ink.faint).child(t("notch.last7"))),
            )
            .child(bars)
            .child(names)
            .child(dates)
            .child(foot)
    }

    // ---- Limits -----------------------------------------------------------

    fn limits(&self) -> AnyElement {
        let ink = self.ink;
        let columns = &self.data.panel.columns;
        if columns.is_empty() {
            return div().text_size(self.px(11.)).text_color(ink.faint).child(t("notch.noLimits")).into_any_element();
        }
        let pages = columns.len().div_ceil(LIMIT_COLUMNS);
        let page = self.view.limit_page.min(pages - 1);
        let shown: Vec<&LimitColumn> = columns.iter().skip(page * LIMIT_COLUMNS).take(LIMIT_COLUMNS).collect();
        let gap = 40. * self.z;
        let mut strip = div().h(self.px(160.)).flex();
        for i in 0..LIMIT_COLUMNS {
            let cell = match shown.get(i) {
                Some(c) => self.limit_column(c).into_any_element(),
                None => div().into_any_element(),
            };
            if i > 0 {
                let rule = if shown.get(i).is_some() { ink.rule() } else { Rgba { a: 0., ..ink.rule() } };
                strip = strip
                    .child(div().w(px(gap / 2.)).flex_none())
                    .child(div().w(px(1.)).h_full().bg(rule))
                    .child(div().w(px(gap / 2. - 1.)).flex_none());
            }
            strip = strip.child(div().flex_1().min_w_0().h_full().child(cell));
        }
        let mut root = div().relative().size_full().child(strip);
        if pages > 1 {
            let state = self.state.clone();
            root = root.child(
                div().absolute().bottom_0().left_0().right_0().flex().justify_center().gap(self.px(5.)).children(
                    (0..pages).map(|i| {
                        let state = state.clone();
                        div()
                            .id(SharedString::from(format!("notch-limits-page-{i}")))
                            .test_support()
                            .w(self.px(22.))
                            .h(self.px(18.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(
                                div()
                                    .h(self.px(5.))
                                    .w(self.px(if i == page { 12. } else { 5. }))
                                    .rounded(self.px(3.))
                                    .bg(if i == page { ink.text } else { theme::alpha(ink.overlay, 0.35) }),
                            )
                            .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                                cx.stop_propagation();
                                state.update(cx, |s, cx| {
                                    s.view.limit_page = i;
                                    cx.notify();
                                });
                            })
                    }),
                ),
            );
        }
        root.into_any_element()
    }

    fn limit_column(&self, c: &LimitColumn) -> Div {
        let ink = self.ink;
        let count = c.windows.len();
        let per_page = if count > 4 { 3 } else { 4 };
        let window_pages = count.div_ceil(per_page).max(1);
        let wpage =
            self.view.window_pages.iter().find(|(k, _)| *k == c.key).map_or(0, |(_, p)| *p).min(window_pages - 1);
        let readings: Vec<_> = c.windows.iter().skip(wpage * per_page).take(per_page).collect();
        let n = (readings.len() + usize::from(window_pages > 1)).max(1);
        let (top, gap, value_size, label_size) = match n {
            3 => (14., 8., 24., 10.),
            4 => (10., 4., 20., 10.),
            _ => (24., 16., 30., 10.5),
        };
        let head = div()
            .flex()
            .items_center()
            .gap(self.px(8.))
            .font_family(theme::display_font())
            .font_weight(FontWeight::SEMIBOLD)
            .text_size(self.px(13.5))
            .whitespace_nowrap()
            .child(mark(&c.provider, 14. * self.z, ink))
            .child(div().flex_shrink(1.).min_w_0().overflow_hidden().text_ellipsis().child(c.name.clone()))
            .when(!c.plan.is_empty(), |el| {
                el.child(
                    div()
                        .ml_auto()
                        .flex_none()
                        .font_family(theme::ui_font())
                        .font_weight(FontWeight::MEDIUM)
                        .text_size(self.px(10.))
                        .text_color(ink.faint)
                        .px(self.px(6.))
                        .py(self.px(3.))
                        .rounded(self.px(5.))
                        .bg(ink.fill())
                        .child(c.plan.clone()),
                )
            });
        let sub = div()
            .mt(self.px(8.))
            .flex()
            .items_center()
            .gap(self.px(6.))
            .text_size(self.px(10.5))
            .text_color(ink.faint)
            .whitespace_nowrap()
            .overflow_hidden()
            .when_some(c.account.clone(), |el, a| el.child(div().overflow_hidden().text_ellipsis().child(a)))
            .when(!c.freshness.is_empty(), |el| {
                el.child(
                    div()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_color(if c.stale { ink.muted } else { ink.faint })
                        .child(c.freshness.clone()),
                )
            });
        let mut list = div().mt(self.px(top)).flex().flex_col().gap(self.px(gap));
        for w in &readings {
            let shown = w.remaining.map(|r| if self.show_used { 100.0 - r } else { r });
            let tone = self.tone(w.remaining);
            let value: AnyElement = if let Some(detail) = &w.detail {
                div()
                    .max_w(self.px(110.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(self.px(if n >= 3 { 12. } else { 14. }))
                    .child(detail.clone())
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .items_baseline()
                    .child(
                        div()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::LIGHT)
                            .text_size(self.px(value_size))
                            .line_height(self.px(value_size * 0.85))
                            .text_color(tone.unwrap_or(ink.text))
                            .when(c.stale, |el| el.opacity(0.55))
                            .child(shown.map_or("—".into(), |v| format!("{}", v as i64))),
                    )
                    .when(shown.is_some(), |el| {
                        el.child(
                            div()
                                .ml(px(1.))
                                .font_family(theme::display_font())
                                .text_size(self.px(if n >= 3 { 11. } else { 13. }))
                                .text_color(ink.muted)
                                .child("%"),
                        )
                    })
                    .into_any_element()
            };
            list = list.child(
                div()
                    .flex()
                    .items_end()
                    .gap(self.px(8.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(self.px(if n >= 3 { 1. } else { 6. }))
                            .child(
                                div()
                                    .text_size(self.px(label_size))
                                    .text_color(ink.muted)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(w.label.clone()),
                            )
                            .child(
                                div()
                                    .text_size(self.px(label_size))
                                    .text_color(ink.faint)
                                    .whitespace_nowrap()
                                    .child(w.reset.clone()),
                            ),
                    )
                    .child(value),
            );
        }
        if let Some(note) = c.note.clone().filter(|_| readings.is_empty()) {
            list = list.child(div().text_size(self.px(11.)).text_color(ink.faint).child(note));
        }
        let mut column = div().flex().flex_col().h_full().min_w_0().child(head).child(sub).child(list);
        if window_pages > 1 {
            let state = self.state.clone();
            let key = c.key.clone();
            column = column.child(
                div()
                    .id(SharedString::from(format!("notch-window-page-{}", c.key)))
                    .mt_auto()
                    .self_end()
                    .px(self.px(6.))
                    .py(self.px(2.))
                    .text_size(self.px(10.))
                    .text_color(ink.muted)
                    .child(format!("{} / {}", wpage + 1, window_pages))
                    .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                        cx.stop_propagation();
                        state.update(cx, |s, cx| {
                            let next = (wpage + 1) % window_pages;
                            s.view.window_pages.retain(|(k, _)| *k != key);
                            s.view.window_pages.push((key.clone(), next));
                            cx.notify();
                        });
                    }),
            );
        }
        column
    }

    // ---- Sessions ---------------------------------------------------------

    fn session_heading(&self, row: &SessionModel, size: f32, color: Rgba) -> Div {
        let title = if row.title.is_empty() { "—".to_string() } else { row.title.clone() };
        div().flex().items_center().gap(self.px(7.)).min_w_0().child(mark(&row.client, 13. * self.z, self.ink)).child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(self.px(size))
                .line_height(self.px(size * 1.25))
                .text_color(color)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(title),
        )
    }

    /// `appendSessionMetadata`: model · cache hit · age.
    fn session_meta(&self, row: &SessionModel, live: bool, show_cache: bool) -> Div {
        let mut parts: Vec<String> = Vec::new();
        if !row.model.is_empty() {
            parts.push(row.model.clone());
        }
        if show_cache && !row.cache_hit.is_empty() {
            parts.push(format!("{}{}", if live { "Cache " } else { "" }, row.cache_hit));
        }
        if !row.age_short.is_empty() && (!live || row.age_short != "<1m") {
            parts.push(row.age_short.clone());
        }
        div().min_w_0().overflow_hidden().text_ellipsis().whitespace_nowrap().child(parts.join(" · "))
    }

    fn sessions(&self) -> AnyElement {
        let ink = self.ink;
        let sessions = &self.data.panel.sessions;
        let active: Vec<&SessionModel> = sessions.iter().filter(|s| s.running).collect();
        let recent: Vec<&SessionModel> = sessions.iter().filter(|s| !s.running).collect();
        let head = |label: SharedString, count: String| {
            div()
                .flex()
                .items_center()
                .justify_between()
                .h(self.px(18.))
                .flex_none()
                .child(self.kicker(label))
                .child(div().text_size(self.px(10.5)).text_color(ink.muted).child(count))
        };
        let mut left = div().flex_1().min_w_0().h_full().flex().flex_col().gap(self.px(8.)).child(
            head(
                t("notch.active"),
                if active.is_empty() {
                    String::new()
                } else {
                    t_with("notch.activeCount", &[("count", &active.len().to_string())]).to_string()
                },
            )
            .mb(self.px(2.)),
        );
        if active.is_empty() {
            let last = sessions.first().map(|s| s.age_short.clone()).filter(|a| !a.is_empty());
            left = left.child(
                div()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(self.px(6.))
                    .text_size(self.px(11.))
                    .text_color(ink.faint)
                    .child(
                        div()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(self.px(14.))
                            .text_color(ink.muted)
                            .child(t("notch.idle")),
                    )
                    .when_some(last, |el, time| el.child(t_with("notch.lastActive", &[("time", &time)]))),
            );
        } else {
            left = left.child(
                div()
                    .id("notch-active-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(self.px(8.))
                    .children(active.iter().map(|row| {
                        let accent = client_color(&row.client);
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(self.px(6.))
                            .px(self.px(8.))
                            .py(self.px(12.))
                            .ml(self.px(-8.))
                            .rounded(self.px(14.))
                            .bg(Rgba { a: 0.12, ..accent })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(self.px(12.))
                                    .child(div().flex_1().min_w_0().child(self.session_heading(row, 12., ink.text)))
                                    .child(div().text_size(self.px(13.)).child(tm_core::format::number(row.tokens))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(self.px(6.))
                                    .text_size(self.px(9.5))
                                    .line_height(self.px(13.))
                                    .text_color(ink.muted)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .child(wave(self.z * 0.66, accent))
                                    .child(self.session_meta(row, true, true)),
                            )
                    })),
            );
        }
        let right = div()
            .w(self.px(264.))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .child(
                head(t("notch.recent"), if recent.is_empty() { String::new() } else { recent.len().to_string() })
                    .mb(self.px(10.)),
            )
            .child(
                div()
                    .id("notch-recent-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(self.px(3.))
                    .when(recent.is_empty(), |el| {
                        el.child(div().text_size(self.px(11.)).text_color(ink.faint).child(t("notch.noSessions")))
                    })
                    .children(recent.iter().map(|row| {
                        div()
                            .flex_none()
                            .min_h(self.px(46.))
                            .py(self.px(6.))
                            .flex()
                            .items_start()
                            .gap(self.px(12.))
                            .child(
                                div().flex_1().min_w_0().child(self.session_heading(row, 11.5, ink.text)).child(
                                    div()
                                        .mt(self.px(5.))
                                        .text_size(self.px(9.5))
                                        .line_height(self.px(12.))
                                        .text_color(ink.faint)
                                        .child(self.session_meta(row, false, false)),
                                ),
                            )
                            .child(
                                div()
                                    .text_size(self.px(11.5))
                                    .line_height(self.px(15.))
                                    .child(breakdown_tokens(row.tokens)),
                            )
                    })),
            );
        div()
            .size_full()
            .flex()
            .gap(self.px(18.))
            .child(left)
            .child(div().w(px(1.)).h_full().bg(ink.rule()))
            .child(right)
            .into_any_element()
    }

    // ---- Breakdown --------------------------------------------------------

    fn breakdown(&self) -> AnyElement {
        let ink = self.ink;
        let period: &PeriodModel =
            if self.view.breakdown_period == "month" { &self.data.panel.month } else { &self.data.panel.today };
        let state = self.state.clone();
        let segmented =
            div().flex().gap(self.px(2.)).p(self.px(2.)).rounded(self.px(8.)).bg(ink.fill()).flex_none().children(
                [("today", t("notch.today")), ("month", t("notch.month"))].into_iter().map(|(value, label)| {
                    let selected = self.view.breakdown_period == value;
                    let state = state.clone();
                    div()
                        .id(SharedString::from(format!("notch-breakdown-{value}")))
                        .test_support()
                        .px(self.px(8.))
                        .py(self.px(5.))
                        .rounded(self.px(6.))
                        .text_size(self.px(9.5))
                        .line_height(self.px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if selected { ink.text } else { ink.faint })
                        .when(selected, |el| el.bg(ink.fill_strong()))
                        .child(label.to_uppercase())
                        .on_mouse_down(MouseButton::Left, move |_, _, cx| {
                            cx.stop_propagation();
                            state.update(cx, |s, cx| {
                                s.view.breakdown_period = value;
                                cx.notify();
                            });
                        })
                }),
            );
        let head = div()
            .h(self.px(46.))
            .flex_none()
            .flex()
            .items_center()
            .justify_between()
            .gap(self.px(20.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_baseline()
                    .gap(self.px(24.))
                    .whitespace_nowrap()
                    .child(
                        div()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(self.px(30.))
                            .overflow_hidden()
                            .child(if period.available {
                                tm_core::format::number(period.tokens)
                            } else {
                                "—".into()
                            }),
                    )
                    .child(
                        div().flex_none().text_size(self.px(11.)).text_color(ink.muted).child(if period.available {
                            money(period.cost_usd)
                        } else {
                            String::new()
                        }),
                    ),
            )
            .child(segmented);
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(head)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .mt(self.px(8.))
                    .flex()
                    .gap(self.px(22.))
                    .child(self.breakdown_column("tool", period))
                    .child(div().w(px(1.)).h_full().bg(ink.rule()))
                    .child(self.breakdown_column("model", period)),
            )
            .into_any_element()
    }

    fn breakdown_column(&self, by: &'static str, period: &PeriodModel) -> Div {
        let ink = self.ink;
        let entries = if by == "tool" { &period.clients } else { &period.models };
        let rows = breakdown_rows(entries, BREAKDOWN_ROWS);
        let total = period.tokens;
        let label = t(if by == "tool" { "notch.tools" } else { "notch.models" });
        let highlight = self.view.highlight.filter(|(b, _)| *b == by).map(|(_, i)| i);
        let color_for = |key: &Option<String>| match key {
            None => ink.faint,
            Some(k) if by == "tool" => client_color(k),
            Some(k) => crate::ui::vendor_fill(tm_core::model_vendor::model_vendor_for(k).unwrap_or(k)),
        };
        let mut column = div().flex_1().min_w_0().flex().flex_col().child(
            div()
                .h(self.px(12.))
                .text_size(self.px(10.))
                .line_height(self.px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(ink.muted)
                .child(label.to_uppercase()),
        );
        if rows.is_empty() {
            return column.child(
                div()
                    .flex_1()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(self.px(11.))
                    .text_color(ink.faint)
                    .child(t(if period.available { "notch.noUsage" } else { "edgeDock.unavailable" })),
            );
        }
        column = column.child(
            div()
                .flex_none()
                .flex()
                .gap(px(2.))
                .h(self.px(5.))
                .mt(self.px(6.))
                .mb(self.px(3.))
                .rounded(self.px(3.))
                .overflow_hidden()
                .children(rows.iter().enumerate().map(|(i, (key, v))| {
                    let dim = highlight.is_some_and(|h| h != i);
                    div().min_w(px(2.)).flex_grow(*v as f32).flex_basis(px(0.)).bg(color_for(key)).opacity(if dim {
                        0.28
                    } else {
                        1.0
                    })
                })),
        );
        for (i, (key, v)) in rows.iter().enumerate() {
            let name = match key {
                None => t("notch.other").to_string(),
                Some(k) if by == "tool" => tm_core::catalog::client(k).map_or(k.clone(), |c| c.label.to_string()),
                Some(k) => k.clone(),
            };
            let has_mark = by == "tool" && key.as_ref().is_some_and(|k| tm_core::catalog::client(k).is_some());
            let lead: AnyElement = if has_mark {
                mark(key.as_deref().unwrap_or(""), 13. * self.z, ink)
            } else {
                div().size(self.px(8.)).rounded(self.px(3.)).bg(color_for(key)).into_any_element()
            };
            let state = self.state.clone();
            column = column.child(
                div()
                    .id(SharedString::from(format!("notch-rank-{by}-{i}")))
                    .h(self.px(24.))
                    .flex()
                    .items_center()
                    .gap(self.px(8.))
                    .opacity(if highlight.is_some_and(|h| h != i) { 0.45 } else { 1.0 })
                    .child(div().w(self.px(13.)).flex_none().flex().justify_center().child(lead))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(self.px(12.))
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .child(name),
                    )
                    .child(div().text_size(self.px(12.)).child(breakdown_tokens(*v)))
                    .child(
                        div()
                            .w(self.px(33.))
                            .flex_none()
                            .text_right()
                            .text_size(self.px(10.))
                            .text_color(ink.muted)
                            .child(if total > 0 {
                                format!("{}%", (*v as f64 / total as f64 * 100.0).round())
                            } else {
                                String::new()
                            }),
                    )
                    .on_hover(move |hover, _, cx| {
                        let on = *hover;
                        state.update(cx, |s, cx| {
                            let next = if on {
                                Some((by, i))
                            } else if s.view.highlight == Some((by, i)) {
                                None
                            } else {
                                s.view.highlight
                            };
                            if s.view.highlight != next {
                                s.view.highlight = next;
                                cx.notify();
                            }
                        });
                    }),
            );
        }
        column
    }
}
