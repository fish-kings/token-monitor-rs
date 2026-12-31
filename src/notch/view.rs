//! The notch's page (upstream `renderer/notch/renderer.js`, `panel.js` and
//! `notch.css`): the shell outline, the collapsed summary in its ears and the
//! open panel with its band (page tabs, live rate, refresh) and the Home,
//! Limits, Sessions and Breakdown pages. Lengths are CSS pixels scaled by
//! the notch size (`--notch-zoom`).

use std::borrow::Cow;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controller::{Frame, Layout};
use super::data::{
    BREAKDOWN_ROWS, FitItem, LimitColumn, NotchData, PeriodModel, SessionModel, Summary, SummaryItem, allocate_summary,
    breakdown_rows, fit_summary_items, month_long, weekday_narrow,
};
use super::geometry::{HANDOFF_OUTSET, PANEL_PADDING, Slots, content_clip, handoff_corners, metrics as m};
use super::number_roll::{self, Rolls};
use super::window::NotchState;
use crate::edge_dock::shapes::Cmd;
use crate::i18n::{t, t_with};
use crate::theme;

/// `LIMIT_COLUMNS`
const LIMIT_COLUMNS: usize = 3;
/// Opacity steps across the limits strip's 64px edge fade over glass.
const FADE_SLICES: usize = 16;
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

/// Draws a reading through [`number_roll`]: `(key, text, value, format,
/// font size, animate)`.
type Roller<'a> = dyn Fn(&str, &str, Option<f64>, &dyn Fn(f64) -> String, f32, bool) -> AnyElement + 'a;

pub struct NotchView {
    state: Entity<NotchState>,
    /// The shell's native material (vibrancy or shaped Liquid Glass).
    material: super::material::NotchMaterial,
    rolls: std::cell::RefCell<Rolls>,
    wave_bars: Vec<super::native::WaveBar>,
    _observe: Subscription,
}

impl NotchView {
    pub fn new(state: Entity<NotchState>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&state, |_, _, cx| cx.notify());
        NotchView {
            state,
            material: Default::default(),
            rolls: Default::default(),
            wave_bars: Vec::new(),
            _observe: observe,
        }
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

fn build_path(origin: gpui_kit::Point<Pixels>, cmds: &[Cmd], builder: PathBuilder, close: bool) -> Option<Path> {
    let at = |x: f64, y: f64| point(origin.x + px(x as f32), origin.y + px(y as f32));
    let mut builder = builder;
    for c in cmds {
        match *c {
            Cmd::M(x, y) => builder.move_to(at(x, y)),
            Cmd::L(x, y) => builder.line_to(at(x, y)),
            Cmd::C(a, b, c2, d, e, f) => builder.cubic_bezier_to(at(e, f), at(a, b), at(c2, d)),
            Cmd::Z if close => builder.close(),
            Cmd::Z => {}
        }
    }
    builder.build().ok()
}

/// Paint `cmds` with a vertical multi-stop gradient (`gradientUnits:
/// userSpaceOnUse`): one clipped two-stop gradient per stop interval, with
/// the end colours extended beyond the first and last stop.
fn paint_vertical_gradient(
    window: &mut Window,
    bounds: Bounds<Pixels>,
    cmds: &[Cmd],
    stroke: Option<f32>,
    stops: &[(f64, Rgba)],
) {
    let ys = cmds.iter().filter_map(|c| match *c {
        Cmd::M(_, y) | Cmd::L(_, y) | Cmd::C(_, _, _, _, _, y) => Some(y),
        Cmd::Z => None,
    });
    let (top, bottom) = ys.fold((f64::INFINITY, f64::NEG_INFINITY), |(t, b), y| (t.min(y), b.max(y)));
    if bottom.partial_cmp(&top) != Some(std::cmp::Ordering::Greater) || stops.is_empty() {
        return;
    }
    let span = bottom - top;
    let build = || match stroke {
        Some(w) => build_path(bounds.origin, cmds, PathBuilder::stroke(px(w)), false),
        None => build_path(bounds.origin, cmds, PathBuilder::fill(), true),
    };
    let band = |window: &mut Window, from: f64, to: f64, background: Background| {
        let (from, to) = (from.max(top - 2.0), to.min(bottom + 2.0));
        if to <= from {
            return;
        }
        let clip = Bounds::from_corners(
            point(bounds.origin.x - px(2.), bounds.origin.y + px(from as f32)),
            point(bounds.origin.x + bounds.size.width + px(2.), bounds.origin.y + px(to as f32)),
        );
        if let Some(path) = build() {
            window.with_content_mask(Some(ContentMask { bounds: clip }), |window| window.paint_path(path, background));
        }
    };
    let first = stops[0];
    let last = stops[stops.len() - 1];
    band(window, f64::NEG_INFINITY, first.0, first.1.into());
    for pair in stops.windows(2) {
        let ((ya, ca), (yb, cb)) = (pair[0], pair[1]);
        if yb <= ya {
            continue;
        }
        let pa = ((ya - top) / span) as f32;
        let pb = ((yb - top) / span) as f32;
        band(window, ya, yb, linear_gradient(180., linear_color_stop(ca, pa), linear_color_stop(cb, pb)));
    }
    band(window, last.0, f64::INFINITY, last.1.into());
}

/// `.notch-hardware-shade` + `.notch-glass-rim` (`paintHardwareShade`):
/// a black scrim from the camera band fading as the panel opens, and a
/// faint white rim fading in with it.
fn paint_hardware_shade(window: &mut Window, bounds: Bounds<Pixels>, cmds: &[Cmd], h: (f64, f64, f64, f64, f64)) {
    let (cap_end, fade_end, rim_top, rim_bottom, progress) = h;
    let shade: Vec<(f64, Rgba)> = crate::native::glass::hardware_shade_stops(progress)
        .iter()
        .map(|&(offset, alpha)| {
            (cap_end + (fade_end - cap_end) * offset, Rgba { r: 0., g: 0., b: 0., a: alpha as f32 })
        })
        .collect();
    paint_vertical_gradient(window, bounds, cmds, None, &shade);
    if progress > 0.0 {
        let white = |a: f64| Rgba { r: 1., g: 1., b: 1., a: (a * progress) as f32 };
        let rim: Vec<(f64, Rgba)> = [(0.0, 0.0), (0.45, 0.025), (0.8, 0.1), (1.0, 0.22)]
            .iter()
            .map(|&(offset, alpha)| (rim_top + (rim_bottom - rim_top) * offset, white(alpha)))
            .collect();
        paint_vertical_gradient(window, bounds, cmds, Some(0.75), &rim);
    }
}

/// `markNode`: a provider / client brand mark, or a dot without one.
fn mark(id: &str, size: f32, ink: Ink) -> AnyElement {
    match mark_icon(id) {
        Some(icon) => svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(ink.text)
            .into_any_element(),
        None => div()
            .size(px(size * DOT_SHARE))
            .flex_none()
            .rounded_full()
            .bg(crate::views::limits::provider_color(id))
            .into_any_element(),
    }
}

/// The dot standing in for a missing mark, as a share of the mark's size.
const DOT_SHARE: f32 = 0.6;

fn mark_icon(id: &str) -> Option<&'static str> {
    tm_core::catalog::client(id).map(|v| v.icon).or_else(|| {
        let p = crate::views::limits::provider_icon(id);
        (p != "token-monitor").then_some(p)
    })
}

/// `clientColor`
fn client_color(id: &str) -> Rgba {
    crate::ui::vendor_fill(id)
}

/// `fitTokenFigure(number, size)`: the font size at which a tabular
/// figure fits `width` CSS px (never below 18px).
fn fit_figure(text: &str, size: f32, width: f32) -> f32 {
    // Tabular digits are about .6em; separators about .3em.
    let em: f32 = text.chars().map(|c| if c.is_ascii_digit() { 0.6 } else { 0.3 }).sum();
    let natural = em * size;
    if natural <= width || natural <= 0. { size } else { (size * width / natural).floor().max(18.) }
}

/// `relativeAgo`: "now", minutes, hours or days ago.
fn relative_ago(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let now = chrono::Utc::now().timestamp_millis();
    let minutes = ((now - ms).max(0) as f64 / 60_000.0).round() as i64;
    if minutes < 1 {
        return t("edgeDock.agoNow").to_string();
    }
    if minutes < 60 {
        return t_with("edgeDock.agoMinutes", &[("count", &minutes.to_string())]).to_string();
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 {
        return t_with("edgeDock.agoHours", &[("count", &hours.to_string())]).to_string();
    }
    t_with("edgeDock.agoDays", &[("count", &((hours as f64 / 24.0).round() as i64).to_string())]).to_string()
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
    fn measure<'a>(
        &mut self,
        summary: &'a Summary,
        layout: &Layout,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Ear<'a>, Ear<'a>) {
        let device = window.scale_factor();
        let metrics = Metrics {
            zoom: layout.summary_zoom as f32,
            // GPUI snaps lengths to device pixels (halves down) and rounds
            // every text's width up.
            snap: &|v| ((v * device - 0.5).ceil() / device).max(0.),
            text: &|text, family, weight, size| text_width(window, text, family, weight, size).ceil(),
        };
        let (left, right, slots) = metrics.ears(summary, layout.geometry.gap_width > 0.0, layout.summary_budget);
        if self.state.read(cx).ctrl.wants_slots(slots) {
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
        let summary_measured = st.ctrl.summary_measured();
        let refreshing = st.refreshing(cx);
        if st.ctrl.moving() {
            // `startNotchAnimation`: the next spring step lands right before
            // the next display frame draws, one frame in flight.
            let state = self.state.clone();
            window.on_next_frame(move |_, cx| state.update(cx, |s, cx| s.advance_frame(cx)));
        }
        let view_state = st.view.clone();
        let show_used = st.show_used;
        let attached = layout.geometry.notched && layout.geometry.gap_width > 0.0;
        let notched = layout.geometry.notched;
        let style_black = settings.style == "black";
        // `.is-notch-attached` / `notch-black`: the camera housing keeps light ink.
        let ink = Ink::new(style_black || notched);
        // The native material under the outline (`shape('notch', ...)`).
        let appearance = st.appearance.clone();
        let viewport = st.ctrl.viewport();
        let shell_hidden = st.ctrl.shell_hidden();
        self.material.sync(window, &appearance, &settings.style);
        let paint = viewport
            .map(|v| {
                let scale = f64::from(window.scale_factor());
                self.material.shape(
                    &appearance,
                    &settings.style,
                    &layout,
                    &frame,
                    v.width,
                    v.height,
                    scale,
                    shell_hidden,
                )
            })
            .unwrap_or_default();
        // `.edge-dock-shape-fill`: pure black for `notch-black`; clear over
        // Liquid Glass; the widget glass over vibrancy, at least 90% opaque
        // without a material. An attached light palette uses the dark
        // surface (`notch-hardware-light`).
        let glass = theme::glass();
        let glass =
            if notched && !style_black && theme::tokens().light { Rgba { a: glass.a, ..rgb(0x303438) } } else { glass };
        let fill = if style_black {
            rgba(0x000000ff)
        } else if paint.liquid {
            Rgba { a: 0.0, ..glass }
        } else if paint.native {
            glass
        } else {
            Rgba { a: glass.a.max(0.9), ..glass }
        };
        let line = (!style_black && !paint.liquid && !notched).then(theme::line);
        // The SVG camera scrim and rim for vibrancy; native glass paints its own.
        let hardware = (notched && !style_black && !paint.native_hardware_shade).then(|| {
            let (cap_end, fade_end, rim_top, rim_bottom) =
                crate::native::glass::notch_glass_geometry(layout.geometry.height, frame.body_height);
            (cap_end, fade_end, rim_top, rim_bottom, frame.progress.clamp(0.0, 1.0))
        });
        let commands = frame.commands.clone();
        let shell = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                paint_commands(window, b.origin, &commands, fill, line);
                if let Some(h) = hardware {
                    paint_hardware_shade(window, b, &commands, h);
                }
            },
        )
        .absolute()
        .size_full();
        let shadow = style_black.then(|| shell_shadow(&frame, notched, settings.zoom())).flatten();
        let mut root = div()
            .id("notch-root")
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(theme::ui_font())
            .text_color(ink.text)
            .children(shadow)
            .child(shell);
        let measured = data.summary.as_ref().filter(|_| summary_visible).map(|s| self.measure(s, &layout, window, cx));
        let reduced = self.state.read(cx).ctrl.settings_reduced_motion();
        let mode = settings.number_animation;
        self.rolls.borrow_mut().begin_frame();
        let rolls = &self.rolls;
        let roller =
            |key: &str, text: &str, value: Option<f64>, format: &dyn Fn(f64) -> String, size: f32, animate: bool| {
                let count_ms =
                    if key.starts_with("summary:") { number_roll::SUMMARY_COUNT_MS } else { number_roll::DURATION_MS };
                let reading = rolls.borrow_mut().reading(key, text, value, mode, count_ms, animate && !reduced, format);
                number_roll::render(reading, size)
            };
        let native_wave = self.state.read(cx).native_wave_active();
        NATIVE_WAVE.with(|n| n.set(native_wave));
        // Bars are collected during prepaint and reported next frame.
        let bars = WAVE_BARS.with(|w| std::mem::take(&mut *w.borrow_mut()));
        if bars != self.wave_bars {
            self.wave_bars = bars.clone();
            let state = self.state.clone();
            cx.defer(move |cx| state.update(cx, |s, _| s.set_wave_bars(bars)));
        }
        // The first summary is measured before it shows.
        if let (Some(summary), Some((left, right))) =
            (data.summary.as_ref().filter(|_| summary_visible && summary_measured), measured)
        {
            let animate = !expanded;
            root = root.child(render_summary(
                summary, &left, &right, &layout, &frame, ink, notched, &roller, animate, reduced,
            ));
        }
        let mut moving = false;
        if frame.progress > 0.0 || expanded {
            let state = self.state.clone();
            let (body, animating) = render_body(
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
                &roller,
                expanded,
                reduced,
            );
            moving = animating;
            root = root.child(body);
        }
        self.rolls.borrow_mut().end_frame();
        // Keep painting while numbers roll, pages move or the wave runs.
        let wave_running = !reduced
            && data.summary.as_ref().is_some_and(|s| {
                s.items.iter().any(|i| matches!(i, SummaryItem::Activity { running: 1, waiting: 0, .. }))
            });
        if self.rolls.borrow().animating()
            || moving
            || (wave_running && !expanded && !native_wave)
            || (expanded && data.panel.sessions.iter().any(|s| s.running()))
        {
            window.request_animation_frame();
        }
        let state = self.state.clone();
        let wheel_state = self.state.clone();
        root.on_mouse_down(MouseButton::Left, move |_, _, cx| {
            state.update(cx, |s, cx| s.press(cx));
        })
        .on_scroll(move |e: &ScrollEvent, window, cx| {
            // DOM `deltaY`: positive scrolls content down.
            let d = e.delta.pixel_delta(window.line_height());
            wheel_state.update(cx, |s, cx| s.wheel(-f64::from(f32::from(d.x)), -f64::from(f32::from(d.y)), cx));
        })
        .into_any_element()
    }
}

// ------------------------------------------------------------------ summary

/// `trayTypography.iconGap(20)`
const STACK_ICON_GAP: f32 = 2.0;

/// `trayTypography.font(item, size, defaultWeight)`: the family and weight.
fn summary_font(style: &str, default: FontWeight) -> (SharedString, FontWeight) {
    match style {
        "compactMono" => ("Menlo".into(), FontWeight::SEMIBOLD),
        "menubar" => (theme::display_font(), FontWeight::BOLD),
        _ => (theme::display_font(), default),
    }
}

/// Whether a reading needs the rasterized run: `scaleX(0.86 | 0.92)` for
/// condensed / menubar and `word-spacing: -.45ch` for compact mono
/// (`notchText`, `trayTypography.horizontalScale` / `spaceScale`).
fn styled_run(style: &str) -> bool {
    matches!(style, "condensed" | "menubar" | "compactMono")
}

fn text_font(style: &str, size: f32, default_weight: u16) -> crate::native::tray_compose::TextFont {
    crate::native::tray_compose::TextFont::for_style(style, size, default_weight)
}

/// The styled run's logical width (`measureTrayText`).
fn styled_width(text: &str, style: &str, size: f32, default_weight: u16) -> f32 {
    // As `text_pixmap` sizes it: whole backing pixels and one of padding a side.
    let font = text_font(style, size * RUN_RATIO, default_weight);
    (crate::native::tray_compose::measure(text, &font).ceil() + 2.0) / RUN_RATIO
}

/// Backing pixels per point of a rasterized run.
const RUN_RATIO: f32 = 2.0;

/// A rasterized run and its logical size.
type StyledRun = (std::sync::Arc<Image>, f32, f32);

thread_local! {
    static RUNS: std::cell::RefCell<std::collections::HashMap<String, StyledRun>> = std::cell::RefCell::default();
}

/// The styled run as an image (2× backing), cached by content.
fn styled_run_element(text: &str, style: &str, size: f32, default_weight: u16, color: Rgba) -> AnyElement {
    let c =
        ((color.r * 255.0).round() as u8, (color.g * 255.0).round() as u8, (color.b * 255.0).round() as u8, color.a);
    let key = format!("{text}|{style}|{size}|{default_weight}|{c:?}");
    let entry = RUNS.with(|runs| {
        let mut runs = runs.borrow_mut();
        if runs.len() > 256 {
            runs.clear();
        }
        if let Some(e) = runs.get(&key) {
            return Some(e.clone());
        }
        let font = text_font(style, size, default_weight);
        let pixmap = crate::native::tray_compose::text_pixmap(text, &font, c, RUN_RATIO, size * 1.3)?;
        let png = crate::native::tray_image::png(&pixmap)?;
        let e = (
            std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, png)),
            pixmap.width() as f32 / RUN_RATIO,
            pixmap.height() as f32 / RUN_RATIO,
        );
        runs.insert(key, e.clone());
        Some(e)
    });
    match entry {
        Some((image, w, h)) => img(image).w(px(w)).h(px(h)).flex_none().into_any_element(),
        None => div().child(text.to_string()).into_any_element(),
    }
}

/// `trayTypography.spacerWidth(item, 20)`
fn spacer_width(dot: bool, size: &str) -> f32 {
    let ratio = match (dot, size) {
        (true, "narrow") => 0.18,
        (true, "wide") => 0.34,
        (true, _) => 0.24,
        (false, "narrow") => 0.07,
        (false, "wide") => 0.27,
        (false, _) => 0.14,
    };
    (20.0f32 * ratio).round().max(2.0)
}

/// The gap between an ear's items (`.notch-slot-content`).
const ITEM_GAP: f32 = 6.;
/// The mark beside a reading, and the bars' distance from theirs.
const MARK: f32 = 17.;
const BARS_ICON_GAP: f32 = 6.;
/// `.notch-session-icons`: 21px discs, each 9px over the previous one.
const SESSION_DISC: f32 = 21.;
const SESSION_OVERLAP: f32 = 9.;
/// `.notch-overflow`: the `⋯` after an ear that dropped items.
const OVERFLOW: f32 = 12.;
/// `.notch-reading-unit`: its size and its distance from the reading.
const UNIT_SIZE: f32 = 10.;
const UNIT_GAP: f32 = 3.;

/// What a live-activity item shows, left to right. Measuring and drawing both
/// follow this list, so an ear reserves exactly what it draws.
#[derive(Debug, Clone, Copy, PartialEq)]
enum ActivityPart {
    /// `.notch-wave`: one session at work.
    Wave,
    /// `.notch-waiting-dot`
    Dot,
    /// `.notch-activity-count` and its font size.
    Count(usize, f32),
    /// `.notch-reading-unit`
    Unit,
    /// `.notch-activity-waiting`
    Waiting,
    /// `.notch-waiting-badge`
    Badge(usize),
}

/// The parts of an activity item and the gap between them: the count stands
/// alone beside the session marks (`notchSessionActivity`) and takes its unit
/// everywhere else, on every shell.
fn activity_parts(running: usize, waiting: usize, session_only: bool) -> (f32, Vec<ActivityPart>) {
    use ActivityPart::*;
    let some = |part: ActivityPart, count: usize| (count > 0).then_some(part);
    if running == 1 && waiting == 0 {
        (0., vec![Wave])
    } else if session_only {
        let parts = [some(Count(running, 12. * 1.3), running), some(Badge(waiting), waiting)];
        (6., parts.into_iter().flatten().collect())
    } else if running == 0 {
        (4., some(Dot, waiting).into_iter().chain([Waiting]).collect())
    } else {
        (4., some(Dot, waiting).into_iter().chain([Count(running, 12.), Unit]).collect())
    }
}

impl ActivityPart {
    /// The lengths it takes besides its text.
    fn lengths(self) -> &'static [f32] {
        match self {
            ActivityPart::Wave => &[3., 2.5, 3., 2.5, 3., 2.5, 3., 2.5, 3.],
            ActivityPart::Dot => &[6.],
            ActivityPart::Count(..) | ActivityPart::Waiting => &[],
            ActivityPart::Unit => &[UNIT_GAP],
            ActivityPart::Badge(_) => &[4., 11., 3., 4.],
        }
    }

    /// Its text, face, weight and size.
    fn text(self) -> Option<(SharedString, SharedString, FontWeight, f32)> {
        let display = theme::display_font();
        match self {
            ActivityPart::Wave | ActivityPart::Dot => None,
            ActivityPart::Count(n, size) => Some((n.to_string().into(), display, FontWeight::SEMIBOLD, size)),
            ActivityPart::Unit => Some((t("notch.runningUnit"), theme::ui_font(), FontWeight::MEDIUM, UNIT_SIZE)),
            ActivityPart::Waiting => Some((t("notch.waiting"), display, FontWeight::MEDIUM, 12.)),
            ActivityPart::Badge(n) => Some((n.to_string().into(), display, FontWeight::SEMIBOLD, 12.)),
        }
    }
}

/// One ear after fitting (`fitNotchSlot`): its items by summary index, a
/// reading that had to shrink already cut to its ellipsis, and whether the
/// `⋯` marker closes it.
#[derive(Debug, Default)]
struct Ear<'a> {
    items: Vec<(usize, Cow<'a, SummaryItem>)>,
    overflow: bool,
}

/// The drawn width of a text: `(text, face, weight, size)`.
type TextWidth<'a> = dyn Fn(&str, SharedString, FontWeight, f32) -> f32 + 'a;

/// Widths of the summary's items as [`summary_part`] draws them at rest.
struct Metrics<'m> {
    zoom: f32,
    /// A drawn length on the device's pixel grid.
    snap: &'m dyn Fn(f32) -> f32,
    text: &'m TextWidth<'m>,
}

impl Metrics<'_> {
    fn len(&self, v: f32) -> f32 {
        (self.snap)(v * self.zoom)
    }

    fn text(&self, text: &str, family: SharedString, weight: FontWeight, size: f32) -> f32 {
        if text.is_empty() { 0. } else { (self.text)(text, family, weight, size * self.zoom) }
    }

    /// A reading's run in its typeface.
    fn run(&self, text: &str, style: &str, size: f32, default: FontWeight) -> f32 {
        if styled_run(style) {
            return (self.snap)(styled_width(text, style, size * self.zoom, default.0 as u16));
        }
        let (family, weight) = summary_font(style, default);
        self.text(text, family, weight, size)
    }

    fn mark(&self, id: &str) -> f32 {
        self.len(if mark_icon(id).is_some() { MARK } else { MARK * DOT_SHARE })
    }

    fn unit(&self, unit: Option<&str>) -> f32 {
        unit.map_or(0., |u| {
            let label = t(&format!("notch.{u}"));
            self.len(UNIT_GAP) + self.text(&label, theme::ui_font(), FontWeight::MEDIUM, UNIT_SIZE)
        })
    }

    /// A field's mark and the gap after it.
    fn field_mark(&self, icon: Option<&String>, gap: f32) -> f32 {
        icon.map_or(0., |id| self.mark(id) + self.len(gap))
    }

    /// An item's width, and the least it can shrink to: readings give way to
    /// their ellipsis, marks and bars keep their size.
    fn item(&self, item: &SummaryItem, session_only: bool) -> (f32, f32) {
        let fixed = |w: f32| (w, w);
        match item {
            SummaryItem::Icon { provider, .. } if app_glyph(provider).is_some() => {
                fixed(self.text(app_glyph(provider).unwrap_or_default(), theme::display_font(), FontWeight(650.), 18.))
            }
            SummaryItem::Icon { provider, .. } => fixed(self.mark(provider)),
            SummaryItem::Text { text, unit, font_style, .. } => {
                let run = |text: &str| self.run(text, font_style, 12., FontWeight::MEDIUM);
                let (width, unit) = (run(text), self.unit(*unit));
                (width + unit, width.min(run("…")) + unit)
            }
            SummaryItem::Bars { icon, .. } => {
                let bars = crate::native::tray_image::bars_layout(20, true).bars_width as f32;
                fixed(self.field_mark(icon.as_ref(), BARS_ICON_GAP) + self.len(bars))
            }
            SummaryItem::Stack { icon, font_style, rows, .. } => {
                let run = |text: &str| self.run(text, font_style, 9., FontWeight::SEMIBOLD);
                let mark = self.field_mark(icon.as_ref(), STACK_ICON_GAP);
                let width = rows.iter().map(|(text, _)| run(text)).fold(1., f32::max);
                (mark + width, mark + width.min(run("…")))
            }
            SummaryItem::Spacer { dot, size } => fixed(self.len(spacer_width(*dot, size))),
            SummaryItem::Activity { running, waiting, .. } => {
                let (gap, parts) = activity_parts(*running, *waiting, session_only);
                let gaps = parts.len().saturating_sub(1) as f32 * self.len(gap);
                let part = |part: &ActivityPart| {
                    let text =
                        part.text().map_or(0., |(text, family, weight, size)| self.text(&text, family, weight, size));
                    part.lengths().iter().map(|v| self.len(*v)).sum::<f32>() + text
                };
                fixed(parts.iter().map(part).sum::<f32>() + gaps)
            }
        }
    }

    /// `item` cut to `width`, its text ending in an ellipsis. The cut text
    /// stands still: a clipped reading neither rolls nor counts.
    fn shrunk(&self, item: &SummaryItem, width: f32) -> SummaryItem {
        let mut item = item.clone();
        match &mut item {
            SummaryItem::Text { text, unit, font_style, measure, .. } => {
                let run = |text: &str| self.run(text, font_style, 12., FontWeight::MEDIUM);
                *text = ellipsized(text, width - self.unit(*unit), &run);
                *measure = None;
            }
            SummaryItem::Stack { icon, font_style, rows, .. } => {
                let run = |text: &str| self.run(text, font_style, 9., FontWeight::SEMIBOLD);
                let width = width - self.field_mark(icon.as_ref(), STACK_ICON_GAP);
                for (text, _) in rows {
                    *text = ellipsized(text, width, &run);
                }
            }
            _ => {}
        }
        item
    }

    /// Fit both ears into `budget` and measure them (`reportNotchSlots`).
    fn ears<'a>(&self, summary: &'a Summary, camera_gap: bool, budget: f64) -> (Ear<'a>, Ear<'a>, Slots) {
        let alloc = allocate_summary(&summary.items, camera_gap);
        let (gap, marker) = (f64::from(self.len(ITEM_GAP)), f64::from(self.len(OVERFLOW)));
        let fit = |indices: &[usize], budget: f64, optional: bool| {
            // The session marks are one measured group.
            let group =
                summary.session_only && indices.len() > 1 && indices.iter().all(|i| !summary.items[*i].is_reading());
            let items: Vec<FitItem> = if group {
                let disc = self.len(SESSION_DISC);
                let width = disc + (indices.len() - 1) as f32 * (disc - self.len(SESSION_OVERLAP));
                vec![FitItem { width: width.into(), minimum: width.into(), spacer: false }]
            } else {
                let item = |i: &usize| {
                    let item = &summary.items[*i];
                    let (width, minimum) = self.item(item, summary.session_only);
                    let spacer = matches!(item, SummaryItem::Spacer { .. });
                    FitItem { width: width.into(), minimum: minimum.into(), spacer }
                };
                indices.iter().map(item).collect()
            };
            let primary = alloc.primary.and_then(|p| indices.iter().position(|i| *i == p));
            let f = fit_summary_items(&items, budget, gap, marker, primary, optional);
            let shown = f.visible.len() + usize::from(f.overflow);
            let width = f.visible.iter().map(|i| f.widths[*i]).sum::<f64>()
                + if f.overflow { marker } else { 0. }
                + shown.saturating_sub(1) as f64 * gap;
            let visible: Vec<_> = if group && !f.visible.is_empty() {
                indices.iter().map(|i| (*i, Cow::Borrowed(&summary.items[*i]))).collect()
            } else {
                let item = |at: &usize| {
                    let item = &summary.items[indices[*at]];
                    let cut = f.widths[*at] < items[*at].width;
                    let item =
                        if cut { Cow::Owned(self.shrunk(item, f.widths[*at] as f32)) } else { Cow::Borrowed(item) };
                    (indices[*at], item)
                };
                f.visible.iter().map(item).collect()
            };
            (width, f.minimum, Ear { items: visible, overflow: f.overflow })
        };
        // Without a camera both ears share one budget, 12px apart.
        let apart = 12. * f64::from(self.zoom);
        let left_budget = if camera_gap {
            budget
        } else {
            let primary_right = fit(&alloc.right, f64::INFINITY, alloc.optional_right).1.min(budget);
            (budget - primary_right - apart).max(0.)
        };
        let (left_width, _, left) = fit(&alloc.left, left_budget, false);
        let right_budget = if camera_gap { budget } else { (budget - left_width - apart).max(0.) };
        let (right_width, _, right) = fit(&alloc.right, right_budget, alloc.optional_right);
        (left, right, Slots { left: left_width.ceil(), right: right_width.ceil(), icon_inset: 0.0 })
    }
}

/// The text mark of the app (`.notch-app-mark`) or of an unknown tool.
fn app_glyph(provider: &str) -> Option<&'static str> {
    match provider {
        "app" => Some("Σ"),
        "?" => Some("?"),
        _ => None,
    }
}

/// The longest start of `text` that fits `width` with an ellipsis.
fn ellipsized(text: &str, width: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= width {
        return text.to_string();
    }
    let cut = |end: usize| format!("{}…", text[..end].trim_end());
    let ends: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
    let fitting = ends.partition_point(|end| measure(&cut(*end)) <= width);
    cut(ends.get(fitting.saturating_sub(1)).copied().unwrap_or(0))
}

/// `.notch-reading-unit`
fn unit_label(label: SharedString, scale: f32, ink: Ink, notched: bool) -> Div {
    div()
        .ml(px(UNIT_GAP * scale))
        .text_size(px(UNIT_SIZE * scale))
        .font_family(theme::ui_font())
        .font_weight(FontWeight::MEDIUM)
        .text_color(if notched { rgba(0xffffffad) } else { ink.muted })
        .child(label)
}

#[allow(clippy::too_many_arguments)]
fn summary_part(
    item: &SummaryItem,
    scale: f32,
    ink: Ink,
    notched: bool,
    session_only: bool,
    multi: bool,
    automatic_alert: bool,
    roll: &Roller,
    key: String,
    animate: bool,
    reduced: bool,
) -> AnyElement {
    match item {
        SummaryItem::Icon { provider, limit } => {
            if let Some(glyph) = app_glyph(provider) {
                div()
                    .text_size(px(18. * scale))
                    .font_weight(FontWeight(650.))
                    .line_height(px(18. * scale))
                    .font_family(theme::display_font())
                    .child(glyph)
                    .into_any_element()
            } else {
                let _ = (limit, automatic_alert);
                mark(provider, MARK * scale, ink)
            }
        }
        SummaryItem::Text { text, unit, alert, available, measure, font_style } => div()
            .flex()
            .items_baseline()
            .font_family(summary_font(font_style, FontWeight::MEDIUM).0)
            .text_size(px(12. * scale))
            .font_weight(summary_font(font_style, FontWeight::MEDIUM).1)
            .whitespace_nowrap()
            .child({
                let color = if *alert {
                    theme::red()
                } else if *available {
                    ink.text
                } else {
                    theme::alpha(ink.overlay, 0.32)
                };
                if styled_run(font_style) {
                    // `scaleX` / word spacing: the rasterized run.
                    styled_run_element(text, font_style, 12. * scale, 500, color)
                } else {
                    div()
                        .text_color(color)
                        .child({
                            let m = *measure;
                            let format = move |v: f64| m.map_or_else(String::new, |m| m.format(v));
                            roll(&key, text, measure.map(|m| m.value), &format, 12. * scale, animate)
                        })
                        .into_any_element()
                }
            })
            .when_some(*unit, |el, u| el.child(unit_label(t(&format!("notch.{u}")), scale, ink, notched)))
            .into_any_element(),
        SummaryItem::Bars { icon, rows } => {
            let l = crate::native::tray_image::bars_layout(20, true);
            div()
                .flex()
                .items_center()
                .gap(px(BARS_ICON_GAP * scale))
                .when_some(icon.as_ref(), |el, p| el.child(mark(p, MARK * scale, ink)))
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
        SummaryItem::Stack { icon, font_style, left, rows } => {
            // `.notch-stack`: two 9px rows beside the mark.
            let (family, weight) = summary_font(font_style, FontWeight::SEMIBOLD);
            div()
                .flex()
                .items_center()
                .gap(px(STACK_ICON_GAP * scale))
                .when_some(icon.as_ref(), |el, p| el.child(mark(p, MARK * scale, ink)))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .map(|el| if *left { el.items_start() } else { el.items_end() })
                        .font_family(family)
                        .font_weight(weight)
                        .text_size(px(9. * scale))
                        .line_height(px(10. * scale))
                        .whitespace_nowrap()
                        .children(rows.iter().map(|(text, available)| {
                            let color = if *available { ink.text } else { theme::alpha(ink.overlay, 0.32) };
                            if styled_run(font_style) {
                                styled_run_element(text, font_style, 9. * scale, 600, color)
                            } else {
                                div().text_color(color).child(text.clone()).into_any_element()
                            }
                        })),
                )
                .into_any_element()
        }
        SummaryItem::Spacer { dot, size } => div()
            .w(px(spacer_width(*dot, size) * scale))
            .flex()
            .justify_center()
            .text_size(px(12. * scale))
            .text_color(ink.text)
            .child(if *dot { "·" } else { " " })
            .into_any_element(),
        SummaryItem::Activity { running, waiting, provider } => {
            let accent = client_color(provider);
            let (gap, parts) = activity_parts(*running, *waiting, session_only);
            if parts == [ActivityPart::Wave] {
                return summary_wave(scale, accent, !reduced).into_any_element();
            }
            let label = |part: ActivityPart| {
                let (text, family, weight, size) = part.text().unwrap_or_default();
                div().font_family(family).font_weight(weight).text_size(px(size * scale)).child(text)
            };
            let count_color = if session_only && !multi { accent } else { ink.text };
            div()
                .flex()
                .items_center()
                .gap(px(gap * scale))
                .whitespace_nowrap()
                .children(parts.into_iter().map(|part| match part {
                    ActivityPart::Wave => summary_wave(scale, accent, !reduced),
                    ActivityPart::Dot => waiting_dot(scale),
                    ActivityPart::Count(..) => label(part).line_height(px(16. * scale)).text_color(count_color),
                    ActivityPart::Unit => unit_label(t("notch.runningUnit"), scale, ink, notched),
                    ActivityPart::Waiting => label(part).text_color(theme::yellow()),
                    ActivityPart::Badge(count) => waiting_badge(count, scale),
                }))
                .into_any_element()
        }
    }
}

/// `.notch-waiting-dot`
fn waiting_dot(scale: f32) -> Div {
    div().size(px(6. * scale)).flex_none().rounded_full().bg(theme::yellow())
}

/// `.notch-waiting-badge`: a speech bubble and the waiting count.
fn waiting_badge(count: usize, scale: f32) -> Div {
    let color = rgba(0xe7b764ff);
    div()
        .flex()
        .items_center()
        .gap(px(3. * scale))
        .flex_none()
        .px(px(4. * scale))
        .py(px(3. * scale))
        .rounded(px(5. * scale))
        .bg(Rgba { a: 0.14, ..color })
        .text_color(color)
        .font_family(theme::display_font())
        .font_weight(FontWeight::SEMIBOLD)
        .text_size(px(12. * scale))
        .line_height(px(12. * scale))
        .child(
            canvas(
                |_, _, _| {},
                move |b, _, window, _| {
                    // `M4 2.5h8a1.5 1.5 0 0 1 1.5 1.5v5a1.5 1.5 0 0 1-1.5 1.5H7l-3.5 3v-3A1.5 1.5 0 0 1 2 9V4A1.5 1.5 0 0 1 4 2.5Z`
                    let k = f32::from(b.size.width) / 16.;
                    let at = |x: f32, y: f32| point(b.origin.x + px(x * k), b.origin.y + px(y * k));
                    let mut p = PathBuilder::stroke(px(1.4 * k));
                    p.move_to(at(4., 2.5));
                    p.line_to(at(12., 2.5));
                    p.line_to(at(13.5, 4.));
                    p.line_to(at(13.5, 9.));
                    p.line_to(at(12., 10.5));
                    p.line_to(at(7., 10.5));
                    p.line_to(at(3.5, 13.5));
                    p.line_to(at(3.5, 10.5));
                    p.line_to(at(2., 9.));
                    p.line_to(at(2., 4.));
                    p.line_to(at(4., 2.5));
                    p.move_to(at(5.5, 6.5));
                    p.line_to(at(10.5, 6.5));
                    if let Ok(path) = p.build() {
                        window.paint_path(path, color);
                    }
                },
            )
            .size(px(11. * scale))
            .flex_none(),
        )
        .child(count.to_string())
}

/// `--edge-dock-card-enter-shift` (edgeDock/dock.css).
const SUMMARY_ENTER_SHIFT: f32 = 3.0;

#[allow(clippy::too_many_arguments)]
fn render_summary(
    summary: &Summary,
    left: &Ear,
    right: &Ear,
    layout: &Layout,
    frame: &Frame,
    ink: Ink,
    notched: bool,
    roll: &Roller,
    animate: bool,
    reduced: bool,
) -> AnyElement {
    let zoom = layout.summary_zoom as f32;
    let scale = (frame.summary_scale as f32) * zoom;
    let height = frame.summary_height as f32;
    let multi = summary.items.iter().filter(|i| matches!(i, SummaryItem::Icon { .. })).count() > 1;
    let alert = summary.automatic == Some("alert");
    let part = |(i, item): &(usize, Cow<SummaryItem>)| {
        let key = format!(
            "summary:{i}:{}",
            match item.as_ref() {
                SummaryItem::Text { measure: Some(m), unit, .. } => format!("{}:{unit:?}", m.kind),
                _ => String::new(),
            }
        );
        summary_part(item, scale, ink, notched, summary.session_only, multi, alert, roll, key, animate, reduced)
    };
    // `.notch-overflow`
    let more = |ear: &Ear| {
        ear.overflow.then(|| {
            div()
                .w(px(OVERFLOW * scale))
                .flex_none()
                .flex()
                .justify_center()
                .font_family(theme::display_font())
                .text_size(px(12. * scale))
                .child("⋯")
        })
    };
    let slot = || div().flex().flex_none().items_center().gap(px(ITEM_GAP * scale));
    let left_content: AnyElement = if summary.session_only && left.items.len() > 1 {
        // `.notch-session-icons`: overlapping 21px discs.
        div()
            .flex()
            .items_center()
            .children(left.items.iter().enumerate().map(|(order, i)| {
                div()
                    .size(px(SESSION_DISC * scale))
                    .flex_none()
                    .rounded_full()
                    .bg(if notched { rgba(0x000000ff) } else { theme::glass() })
                    .flex()
                    .items_center()
                    .justify_center()
                    .when(order > 0, |el| el.ml(px(-SESSION_OVERLAP * scale)))
                    .child(part(i))
            }))
            .into_any_element()
    } else {
        slot().children(left.items.iter().map(part)).children(more(left)).into_any_element()
    };
    let right_content = slot().children(right.items.iter().map(part)).children(more(right));
    let opacity = (1.0 - frame.progress.clamp(0.0, 1.0)) as f32;
    // `.notch-summary { transform: translate3d(0, calc(-1 * var(--notch-progress)
    // * var(--edge-dock-card-enter-shift)), 0) }` with the 3px shift.
    let lift = -(frame.progress as f32) * SUMMARY_ENTER_SHIFT;
    div()
        .absolute()
        .left_0()
        .top(px(lift))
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

/// `html.notch-black .edge-dock-shape { filter: drop-shadow(0 6.5px 19.5px
/// rgba(0,0,0,.59 * content-progress)) }` (zoomed). GPUI cannot blur an
/// arbitrary path, so the shadow is cast by the shell's body box: the
/// outline's bounds less the attached shoulders, with its corner radius.
fn shell_shadow(frame: &Frame, notched: bool, zoom: f64) -> Option<Div> {
    let alpha = 0.59 * frame.progress.clamp(0.0, 1.0);
    if alpha <= 0.0 {
        return None;
    }
    let (x0, y0, x1, y1) = command_bounds(&frame.commands)?;
    let inset = if notched { m::OPEN_FLARE * zoom } else { 0.0 };
    let (w, h) = ((x1 - x0 - 2.0 * inset).max(0.0), (y1 - y0).max(0.0));
    let r = (m::OPEN_RADIUS * zoom).min(w / 2.0).min(h / 2.0) as f32;
    let z = zoom as f32;
    Some(
        div()
            .absolute()
            .left(px((x0 + inset) as f32))
            .top(px(y0 as f32))
            .w(px(w as f32))
            .h(px(h as f32))
            .rounded_b(px(r))
            .when(!notched, |el| el.rounded_t(px(r)))
            .shadow(vec![BoxShadow {
                color: Hsla { h: 0., s: 0., l: 0., a: alpha as f32 },
                offset: point(px(0.), px(6.5 * z)),
                blur_radius: px(19.5 * z),
                spread_radius: px(0.),
                inset: false,
            }]),
    )
}

/// The outline's control-point bounds (`minX, minY, maxX, maxY`).
fn command_bounds(cmds: &[Cmd]) -> Option<(f64, f64, f64, f64)> {
    let mut b: Option<(f64, f64, f64, f64)> = None;
    let mut add = |x: f64, y: f64| {
        let v = b.get_or_insert((x, y, x, y));
        *v = (v.0.min(x), v.1.min(y), v.2.max(x), v.3.max(y));
    };
    for c in cmds {
        match *c {
            Cmd::M(x, y) | Cmd::L(x, y) => add(x, y),
            Cmd::C(a, b1, c1, d, e, f) => {
                add(a, b1);
                add(c1, d);
                add(e, f);
            }
            Cmd::Z => {}
        }
    }
    b
}

/// `--notch-content-opacity`: content shows early while opening and is
/// gone before the shell settles when closing.
fn content_opacity(progress: f64) -> f32 {
    (progress * 1.4 - 0.2).clamp(0.0, 1.0) as f32
}

/// `--notch-content-scale` (`frame.contentScale`), guarded like the page's
/// `Number.isFinite` fallback. The scale becomes text sizes here (no
/// compositor transform), so it is stepped by 1/200: consecutive settling
/// frames reuse shaped lines and the glyph atlas holds a bounded set of sizes.
fn content_scale(frame: &Frame) -> f32 {
    if frame.content_scale.is_finite() && frame.content_scale > 0.0 {
        ((frame.content_scale * 200.0).round() / 200.0) as f32
    } else {
        1.0
    }
}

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
    roll: &Roller,
    expanded: bool,
    reduced: bool,
) -> (AnyElement, bool) {
    // `.notch-panel { zoom; transform: scale(var(--notch-content-scale)) }`
    // with `transform-origin: 50% 0`: content is laid out at its open size
    // and scaled with the shell's width, overshoot included, so it grows
    // and shrinks inside the outline. GPUI has no element transform, so
    // the scale folds into the panel's zoom (every length is `z`-based).
    let s = content_scale(frame);
    let z = settings.zoom() as f32 * s;
    let opacity = content_opacity(frame.progress);
    // `.is-notch-attached .notch-panel { padding: 0 calc(24px + 18px) }`: the
    // class follows `geometry.notched`, camera or not, as the shoulders do.
    let notched = layout.geometry.notched;
    let flare = if notched { m::OPEN_FLARE as f32 * z } else { 0. };
    let pad = flare + PANEL_PADDING as f32 * z;
    let band_h = if attached { layout.geometry.height as f32 * s } else { 34. * z };
    let gap_w = if attached { layout.geometry.gap_width as f32 * s } else { 0. };
    let open_w = layout.open.width as f32 * s;
    let entering = view.opened_at.filter(|_| !reduced).map(|at| at.elapsed().as_secs_f32());
    let p = Panel {
        ink,
        z,
        data,
        view,
        show_used,
        warn: settings.warn_colors,
        state: state.clone(),
        roll,
        animate: expanded,
        reduced,
        entering,
        inner_width: open_w - 2. * pad,
        black: settings.style == "black",
        notched,
    };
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
    let (pages, moving) = p.pages();
    let panel_x = frame.body_x as f32 + (frame.body_width as f32 - open_w) / 2.;
    let clip = content_clip(&frame.commands, panel_x.into(), open_w.into(), flare.into(), z.into());
    let body = div()
        .absolute()
        .top(px(clip.y as f32))
        .left(px(clip.x as f32))
        .w(px(clip.width as f32))
        .h(px(clip.height as f32))
        .overflow_hidden()
        .opacity(opacity)
        .child(
            div()
                .id("notch-panel")
                .absolute()
                .top(px(-clip.y as f32))
                .left(px(panel_x - clip.x as f32))
                .w(px(open_w))
                .h(px(layout.open.height as f32 * s))
                .px(px(pad))
                .flex()
                .flex_col()
                .font_family(theme::ui_font())
                .text_color(ink.text)
                .child(band)
                .child(pages),
        )
        .into_any_element();
    // The bar entrance runs .12s + 6 × 40ms delay + .7s.
    let entering_moves = entering.is_some_and(|t| t < 1.1);
    (body, moving || entering_moves)
}

thread_local! {
    /// The summary wave's bars as laid out this frame, for the native wave.
    static WAVE_BARS: std::cell::RefCell<Vec<super::native::WaveBar>> = std::cell::RefCell::default();
    /// Whether the native wave draws the summary wave (`has-native-notch-wave`).
    static NATIVE_WAVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The summary's single-session wave: hidden while Core Animation draws it
/// (`has-native-notch-wave`), and measured for it (`syncNativeWave`) either way.
fn summary_wave(scale: f32, accent: Rgba, animate: bool) -> Div {
    let native = NATIVE_WAVE.with(|n| n.get());
    let color = [f64::from(accent.r), f64::from(accent.g), f64::from(accent.b), f64::from(accent.a)];
    animated_wave(scale, accent, animate && !native).relative().when(native, |el| el.opacity(0.)).child(
        canvas(
            move |b, _, _| {
                // `.notch-summary .notch-wave { scale: 1 1.15 }`
                let (x0, y0) = (f64::from(f32::from(b.origin.x)), f64::from(f32::from(b.origin.y)));
                let mid = y0 + f64::from(f32::from(b.size.height)) / 2.0;
                let s = f64::from(scale);
                let bars = WAVE.iter().enumerate().map(|(i, h)| {
                    let height = f64::from(*h) * s * 1.15;
                    (x0 + i as f64 * 5.5 * s, mid - height / 2.0, 3.0 * s, height, color)
                });
                WAVE_BARS.with(|w| w.borrow_mut().extend(bars));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full(),
    )
}

/// `.notch-wave` with its `notch-wave` keyframes: each bar shrinks to 40%
/// at mid-cycle (1.05s, ease-in-out, staggered delays).
fn animated_wave(scale: f32, accent: Rgba, animate: bool) -> Div {
    static EPOCH: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let now = EPOCH.get_or_init(std::time::Instant::now).elapsed().as_secs_f32();
    const DELAYS: [f32; 5] = [-0.2, -0.55, -0.85, -0.35, -0.7];
    div().flex().items_center().gap(px(2.5 * scale)).h(px(16. * scale)).children(WAVE.iter().zip(DELAYS).map(
        move |(h, delay)| {
            let factor = if animate {
                let phase = ((now - delay) / 1.05).rem_euclid(1.0);
                // ease-in-out between 1 → .4 → 1
                let half = if phase < 0.5 { phase * 2. } else { (1. - phase) * 2. };
                let eased = half * half * (3. - 2. * half);
                1. - 0.6 * eased
            } else {
                1.
            };
            div().w(px(3. * scale)).h(px(h * scale * factor)).rounded(px(2.)).bg(accent)
        },
    ))
}

struct Panel<'a> {
    ink: Ink,
    z: f32,
    data: &'a NotchData,
    view: &'a super::window::PanelView,
    show_used: bool,
    warn: bool,
    state: Entity<NotchState>,
    roll: &'a Roller<'a>,
    /// Panel readings roll only while open.
    animate: bool,
    reduced: bool,
    /// Seconds since the panel opened (`is-entering`).
    entering: Option<f32>,
    /// The pages' width inside the panel padding.
    inner_width: f32,
    /// The shell is opaque black, so painting black equals masking content
    /// out; over glass the material has to stay visible.
    black: bool,
    /// The shell has shoulders and long corners (`is-notch-attached`).
    notched: bool,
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
        let waiting = self.data.panel.sessions.iter().any(|s| s.waiting());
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
        let idle = rate.rate.is_none() || rate.idle;
        let unit = t(if rate.burn { "edgeDock.rate.burnUnit" } else { "edgeDock.rate.speedUnit" });
        let state = self.state.clone();
        let toggle = self.state.clone();
        // `.notch-rate-probe` + `reserveStatus()`: the widest compact readings
        // size an invisible copy of the reading; the live reading sits over it,
        // right-aligned (`justify-content: flex-end`), so ordinary changes
        // never squeeze the tabs.
        let probes = [0.01, 0.99, 999., 9999., 88888., 99999., 999999., 9999999., 99999999., 999999999.]
            .into_iter()
            .map(|v| div().h(px(0.)).overflow_hidden().child(rate_text(v)));
        let reading = |value: AnyElement| {
            div()
                .flex()
                .items_center()
                .gap(self.px(6.))
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "zap"))
                        .size(self.px(12.))
                        .flex_none()
                        .text_color(if idle { ink.faint } else { ink.text }),
                )
                .child(value)
                .child(div().child(unit.clone()))
        };
        let sizer = reading(div().flex().flex_col().children(probes).into_any_element()).invisible();
        let live = reading(
            div()
                .text_color(if idle { ink.muted } else { ink.text })
                .child(rate.rate.map_or("—".into(), rate_text))
                .into_any_element(),
        )
        .absolute()
        .top_0()
        .bottom_0()
        .right_0();
        div()
            .flex()
            .items_center()
            .justify_end()
            .gap(self.px(10.))
            .text_size(self.px(11.))
            .text_color(ink.muted)
            .whitespace_nowrap()
            .child(
                // `.notch-rate`: a button that toggles tok/s ↔ TPM.
                div()
                    .id("notch-rate")
                    .test_support()
                    .relative()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| toggle.update(cx, |s, cx| s.toggle_rate_mode(cx)))
                    .child(sizer)
                    .child(live),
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
        let (label, big, big_value, cost) = match scrub {
            Some(day) => (
                weekday_narrow(&day.date),
                day.tokens.map_or("—".into(), tm_core::format::number),
                day.tokens.map(|v| v as f64),
                day.cost_usd.map(money).unwrap_or_default(),
            ),
            None => (
                t("notch.today").to_string(),
                if panel.today.available { tm_core::format::number(panel.today.tokens) } else { "—".into() },
                panel.today.available.then_some(panel.today.tokens as f64),
                if panel.today.available { money(panel.today.cost_usd) } else { String::new() },
            ),
        };
        // `fitTokenFigure(big, 40)`: shrink a long figure to its column.
        let column = self.inner_width / self.z - 236. - 34.;
        let size = fit_figure(&big, 40., column);
        let format = |v: f64| tm_core::format::number(v.round().max(0.0) as u64);
        let big = (self.roll)("today", &big, big_value, &format, size * self.z, self.animate);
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
                    .text_size(self.px(size))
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
        let waiting_count = sessions.iter().filter(|s| s.waiting()).count();
        let picked = sessions.iter().find(|s| s.running()).or_else(|| sessions.iter().find(|s| s.waiting()));
        let Some(row) = picked.or(sessions.first()) else {
            return wrap.text_size(self.px(11.)).text_color(ink.faint).child(t("notch.noSessions"));
        };
        let live = picked.is_some();
        let running = live && row.running();
        let extra = if running { waiting_count } else { waiting_count.saturating_sub(1) };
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
            .when(running, |el| el.child(animated_wave(self.z * 0.66, accent, !self.reduced)))
            .when(live && !running, |el| {
                el.child(div().flex_none().text_color(theme::yellow()).child(t("notch.waiting")))
            })
            .child(self.session_meta(row, live, true))
            .when(extra > 0, |el| {
                el.child(
                    div()
                        .flex_none()
                        .text_color(theme::yellow())
                        .child(t_with("notch.moreWaiting", &[("count", &extra.to_string())])),
                )
            });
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
                    .flex()
                    .flex_col()
                    .items_end()
                    .gap(self.px(5.))
                    .child(
                        div()
                            .text_size(self.px(14.))
                            .text_color(ink.text)
                            .whitespace_nowrap()
                            .child(self.session_tokens(row, false, 14.)),
                    )
                    .children(self.session_status(row)),
            )
    }

    /// `sessionTokens`: a rolling session total (compact on Recent).
    fn session_tokens(&self, row: &SessionModel, compact: bool, size: f32) -> AnyElement {
        let text = if compact { breakdown_tokens(row.tokens) } else { tm_core::format::number(row.tokens) };
        let format = move |v: f64| {
            let v = v.round().max(0.0) as u64;
            if compact { breakdown_tokens(v) } else { tm_core::format::number(v) }
        };
        let key = format!("session:{}:{}", self.view.page, row.key);
        (self.roll)(&key, &text, Some(row.tokens as f64), &format, size * self.z, self.animate)
    }

    /// `sessionStatusNode`: the context meter, else the prompt cache.
    fn session_status(&self, row: &SessionModel) -> Option<Div> {
        let ink = self.ink;
        let base = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(self.px(4.))
                .whitespace_nowrap()
                .text_size(self.px(10.))
                .line_height(self.px(12.))
                .text_color(ink.muted)
        };
        let Some(context) = row.context else {
            let minutes = row.cache_minutes?;
            return Some(base().child(t_with("session.cacheEstimate", &[("minutes", &minutes.to_string())])));
        };
        let percent = context.percent_used;
        let tone = match context.tone {
            "caution" => Some(theme::yellow()),
            "low" => Some(theme::orange()),
            _ => None,
        };
        Some(
            base()
                .when_some(tone, |el, c| el.text_color(c))
                .child(
                    div()
                        .w(self.px(20.))
                        .h(self.px(3.))
                        .flex_none()
                        .rounded(self.px(2.))
                        .overflow_hidden()
                        .bg(theme::alpha(ink.overlay, 0.18))
                        .child(
                            div()
                                .h_full()
                                .w(relative(percent as f32 / 100.))
                                .bg(tone.unwrap_or(theme::alpha(ink.overlay, 0.5))),
                        ),
                )
                .child(div().min_w(self.px(18.)).text_right().child(format!("{percent}%"))),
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
                    // `notch-bar-rise`: .7s from scaleY(.02), .12s + 40ms per bar.
                    let rise = self.entering.map_or(1., |t| {
                        let local = (t - 0.12 - index as f32 * 0.04).max(0.);
                        if local >= 0.7 {
                            1.
                        } else {
                            0.02 + 0.98 * number_roll::response(f64::from(local), 0.7, 0.42) as f32
                        }
                    });
                    let mut bar = div()
                        .w_full()
                        .h(relative(share as f32 / 100. * rise))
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
        // `.notch-limits`: three columns a page; past one page the strip
        // scrolls a page at a time and the next column peeks in under a fade.
        let gap = 40. * self.z;
        let peek = if pages > 1 { 64. * self.z } else { 0. };
        let column_w = (self.inner_width - 2. * gap - peek) / 3.;
        let page_w = 3. * (column_w + gap);
        let position = match self.view.swipe.as_ref().and_then(|s| s.destination) {
            Some((super::window::Lane::Strip, origin, target)) => {
                let amount = self.view.swipe.as_ref().map_or(0., |s| s.amount.abs() as f32);
                origin as f32 + (target as f32 - origin as f32) * amount.min(1.)
            }
            _ => match self.view.limit_motion {
                Some((from, at)) => {
                    let t = (at.elapsed().as_secs_f32() / 0.3).min(1.);
                    let eased = 1. - (1. - t).powi(3);
                    from + (page as f32 - from) * eased
                }
                None => page as f32,
            },
        };
        let scrolled = position * page_w;
        let total = if pages > 1 { pages * LIMIT_COLUMNS } else { columns.len() };
        // The columns that show between `from` and `to` of the strip, laid
        // out in a box starting at `from`; rules sit mid-gap.
        let row = |from: f32, to: f32| {
            let mut row = div().absolute().top_0().left_0().size_full();
            for (i, column) in columns.iter().enumerate().take(total) {
                let x = i as f32 * (column_w + gap) - scrolled;
                if x + column_w < from || x - gap / 2. > to {
                    continue;
                }
                if i > 0 {
                    let rule = div().absolute().top_0().h_full().w(px(1.)).bg(ink.rule());
                    row = row.child(rule.left(px(x - gap / 2. - from)));
                }
                let cell = div().absolute().top_0().h_full().left(px(x - from)).w(px(column_w));
                row = row.child(cell.child(self.limit_column(column)));
            }
            row
        };
        // `.has-after` (`limitPage`, the nearest page, is not the last):
        // `mask-image: linear-gradient(to right, #000 calc(100% - peek), transparent)`.
        let fades = pages > 1 && position.round() < (pages - 1) as f32;
        let sliced = fades && !self.black;
        let solid = if sliced { self.inner_width - peek } else { self.inner_width };
        let row_solid = div().absolute().top_0().left_0().h_full().w(px(solid)).overflow_hidden().child(row(0., solid));
        let state = self.state.clone();
        let mut strip =
            div().id("notch-limits").relative().h(self.px(160.)).w_full().overflow_hidden().child(row_solid).on_scroll(
                move |e: &ScrollEvent, window, cx| {
                    let d = e.delta.pixel_delta(window.line_height());
                    let (dx, dy) = (-f64::from(f32::from(d.x)), -f64::from(f32::from(d.y)));
                    state.update(cx, |s, cx| s.limits_wheel(dx, dy, pages, cx));
                },
            );
        if fades && self.black {
            let black = rgba(0x000000ff);
            strip = strip.child(div().absolute().top_0().right_0().h_full().w(px(peek)).bg(linear_gradient(
                90.,
                linear_color_stop(Rgba { a: 0., ..black }, 0.),
                linear_color_stop(black, 1.),
            )));
        } else if sliced {
            // GPUI has no mask images: step the opacity across thin slices.
            let w = peek / FADE_SLICES as f32;
            strip = strip.children((0..FADE_SLICES).map(|i| {
                let x = solid + i as f32 * w;
                div()
                    .id(("notch-limits-fade", i))
                    .absolute()
                    .top_0()
                    .left(px(x))
                    .w(px(w))
                    .h_full()
                    .overflow_hidden()
                    .opacity(1. - (i as f32 + 0.5) / FADE_SLICES as f32)
                    .child(row(x, x + w))
            }));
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
                                state.update(cx, |s, cx| s.go_to_limit_page(i, cx));
                            })
                    }),
                ),
            );
        }
        root.into_any_element()
    }

    /// The page stack (`.notch-pages`): the selected page, the page a swipe
    /// drags in beside it, or the outgoing page of a tab change
    /// (`.notch-page` transitions: opacity .22s, translateX 12px .38s).
    fn pages(&self) -> (Div, bool) {
        let z = self.z;
        let order = &self.data.panel.pages;
        let page = |name: &str| match name {
            "limits" => self.limits(),
            "sessions" => self.sessions(),
            "breakdown" => self.breakdown(),
            _ => self.home(),
        };
        let container = div().relative().mt(px(6. * z)).h(px(176. * z)).flex_none().w_full();
        let layer = |el: AnyElement, x: f32, opacity: f32| {
            div().absolute().top_0().left(px(x)).w(px(self.inner_width)).h_full().opacity(opacity).child(el)
        };
        let step = self.inner_width + 40. * z;
        // `is-handoff`: a swipe clips the pages, and each page, 8px outside
        // the content, well inside the shell's side walls.
        let handoff = |layers: Vec<(AnyElement, f32)>| {
            let out = HANDOFF_OUTSET as f32 * z;
            let width = self.inner_width + 2. * out;
            let height = 176. * z;
            // Attached, the lower corners follow the shell's arc. GPUI clips
            // to rectangles only: black shells paint the cut-outs black.
            let corners = (self.notched && self.black).then(|| {
                let corners = handoff_corners(width.into(), height.into(), z.into());
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        for corner in &corners {
                            paint_commands(window, b.origin, corner, rgba(0x000000ff), None);
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full()
            });
            div()
                .absolute()
                .top_0()
                .left(px(-out))
                .w(px(width))
                .h_full()
                .overflow_hidden()
                .children(layers.into_iter().map(|(el, x)| {
                    let page = div().absolute().top_0().left(px(out)).w(px(self.inner_width)).h_full().child(el);
                    div().absolute().top_0().left(px(x)).w(px(width)).h_full().overflow_hidden().child(page)
                }))
                .children(corners)
        };
        match self.view.swipe.as_ref().and_then(|s| Some((s.amount as f32, s.destination?))) {
            Some((amount, (super::window::Lane::Outer, origin, target)))
                if origin != target && order.get(origin).is_some() && order.get(target).is_some() =>
            {
                let travel = amount.abs().min(1.);
                let sign = if target > origin { 1. } else { -1. };
                let layers =
                    vec![(page(&order[origin]), -amount * step), (page(&order[target]), sign * (1. - travel) * step)];
                return (container.child(handoff(layers)), true);
            }
            // The strip's own swipe, or a pull past the first or last page.
            Some(_) => return (container.child(handoff(vec![(page(&self.view.page), 0.)])), true),
            None => {}
        }
        if let Some((at, previous, forward)) = &self.view.page_motion
            && !self.reduced
        {
            let t = at.elapsed().as_secs_f32();
            if t < 0.38 {
                let fade = (t / 0.22).min(1.);
                let slide = number_roll::response(f64::from(t), 0.7, 0.42).min(1.15) as f32;
                let dir = if *forward { 1. } else { -1. };
                let mut stack = container;
                if order.contains(previous) {
                    stack = stack.child(layer(page(previous), -dir * 12. * z * slide, 1. - fade));
                }
                return (stack.child(layer(page(&self.view.page), dir * 12. * z * (1. - slide), fade)), true);
            }
        }
        let limit_moving = self.view.limit_motion.is_some_and(|(_, at)| at.elapsed().as_secs_f32() < 0.3);
        (container.child(layer(page(&self.view.page), 0., 1.)), limit_moving)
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
        // `line-height: normal` (about 1.19) unless the rows tighten.
        let label_line = if n >= 3 { 11.5 } else { 12.5 };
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
            .line_height(self.px(16.))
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
                        .line_height(self.px(10.))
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
            .flex_none()
            .flex()
            .items_center()
            .gap(self.px(6.))
            .text_size(self.px(10.5))
            .line_height(self.px(12.5))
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
                                    .line_height(self.px(label_line))
                                    .text_color(ink.muted)
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .child(w.label.clone()),
                            )
                            .child(
                                div()
                                    .text_size(self.px(label_size))
                                    .line_height(self.px(label_line))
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
        let active: Vec<&SessionModel> = sessions.iter().filter(|s| s.live()).collect();
        let recent: Vec<&SessionModel> = sessions.iter().filter(|s| !s.live()).collect();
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
            let last = sessions.first().map(|s| relative_ago(s.last_ms)).filter(|a| !a.is_empty());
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
                    // `margin: 0 -12px 0 -8px` and the same padding: the scroll
                    // clip leaves room for the rows' own bleed.
                    .id("notch-active-list")
                    .flex_1()
                    .min_h_0()
                    .ml(self.px(-8.))
                    .pl(self.px(8.))
                    .mr(self.px(-12.))
                    .pr(self.px(12.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(self.px(8.))
                    .children(active.iter().map(|row| {
                        let accent = client_color(&row.client);
                        let running = row.running();
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(self.px(6.))
                            .px(self.px(8.))
                            .py(self.px(12.))
                            .ml(self.px(-8.))
                            .rounded(self.px(14.))
                            .when(running, |el| {
                                el.bg(linear_gradient(
                                    100.,
                                    linear_color_stop(Rgba { a: 0.18, ..accent }, 0.),
                                    linear_color_stop(Rgba { a: 0.0, ..accent }, 0.74),
                                ))
                            })
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(self.px(12.))
                                    .child(div().flex_1().min_w_0().child(self.session_heading(row, 12., ink.text)))
                                    .child(div().text_size(self.px(13.)).child(self.session_tokens(row, false, 13.))),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(self.px(6.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(self.px(6.))
                                            .min_w_0()
                                            .text_size(self.px(9.5))
                                            .line_height(self.px(13.))
                                            .text_color(ink.muted)
                                            .whitespace_nowrap()
                                            .overflow_hidden()
                                            .when(running, |el| {
                                                el.child(animated_wave(self.z * 0.66, accent, !self.reduced))
                                            })
                                            .when(!running, |el| {
                                                // `.notch-pill`
                                                el.child(
                                                    div()
                                                        .flex_none()
                                                        .px(self.px(6.))
                                                        .py(self.px(3.))
                                                        .rounded(self.px(5.))
                                                        .bg(theme::yellow())
                                                        .text_color(rgba(0x1b1600ff))
                                                        .font_weight(FontWeight::SEMIBOLD)
                                                        .child(t("notch.waiting")),
                                                )
                                            })
                                            .child(self.session_meta(row, true, true)),
                                    )
                                    .children(self.session_status(row)),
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
                    .mr(self.px(-12.))
                    .pr(self.px(12.))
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
                                    .flex()
                                    .flex_col()
                                    .items_end()
                                    .gap(self.px(5.))
                                    .child(
                                        div()
                                            .text_size(self.px(11.5))
                                            .line_height(self.px(15.))
                                            .child(self.session_tokens(row, true, 11.5)),
                                    )
                                    .children(self.session_status(row)),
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
                    .child({
                        let text = if period.available { tm_core::format::number(period.tokens) } else { "—".into() };
                        // `fitTokenFigure(tokens, 30)` beside the cost and period switch.
                        let size = fit_figure(&text, 30., self.inner_width / self.z - 260.);
                        let format = |v: f64| tm_core::format::number(v.round().max(0.0) as u64);
                        let key = format!("breakdown:{}", self.view.breakdown_period);
                        let value = period.available.then_some(period.tokens as f64);
                        div()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(self.px(size))
                            .overflow_hidden()
                            .child((self.roll)(&key, &text, value, &format, size * self.z, self.animate))
                    })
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

#[cfg(test)]
mod motion_tests {
    use super::{command_bounds, content_opacity};
    use crate::edge_dock::shapes::Cmd;

    // renderer.js applyNotchMotion: `progress * 1.4 - 0.2`, clamped.
    #[::core::prelude::v1::test]
    fn content_fades_in_early_and_out_before_the_shell_settles() {
        assert_eq!(content_opacity(0.0), 0.0);
        assert_eq!(content_opacity(1.0 / 7.0), 0.0);
        assert!((content_opacity(0.5) - 0.5).abs() < 1e-6);
        assert_eq!(content_opacity(6.0 / 7.0), 1.0);
        assert_eq!(content_opacity(1.08), 1.0, "overshoot stays opaque");
    }

    #[::core::prelude::v1::test]
    fn outline_bounds_cover_control_points() {
        let cmds = [Cmd::M(2.0, 0.0), Cmd::L(10.0, 0.0), Cmd::C(12.0, 1.0, 12.0, 8.0, 6.0, 9.0), Cmd::Z];
        assert_eq!(command_bounds(&cmds), Some((2.0, 0.0, 12.0, 9.0)));
        assert_eq!(command_bounds(&[]), None);
    }
}

#[cfg(test)]
mod summary_tests {
    use super::*;
    use crate::notch::geometry::{Geometry, NotchDisplay, notch_bounds};

    /// Monospaced stand-in: half an em per letter, a whole one per CJK glyph,
    /// rounded up as GPUI does.
    fn text(text: &str, _: SharedString, _: FontWeight, size: f32) -> f32 {
        let em: f32 = text.chars().map(|c| if c as u32 >= 0x1100 && c != '…' { 1. } else { 0.5 }).sum();
        (em * size).ceil()
    }

    fn metrics(zoom: f32) -> Metrics<'static> {
        Metrics { zoom, snap: &|v| v, text: &text }
    }

    fn activity(running: usize, waiting: usize) -> SummaryItem {
        SummaryItem::Activity { running, waiting, provider: "claude".into() }
    }

    fn icon(id: &str) -> SummaryItem {
        SummaryItem::Icon { provider: id.into(), limit: false }
    }

    fn reading(text: &str, unit: Option<&'static str>) -> SummaryItem {
        SummaryItem::Text {
            text: text.into(),
            unit,
            alert: false,
            available: true,
            measure: Some(super::super::data::Measure { value: 1., kind: "tokens" }),
            font_style: "normal",
        }
    }

    // renderer.js notchSummary / notchSessionActivity: the unit follows the
    // count unless the session marks carry it, with or without a camera.
    #[::core::prelude::v1::test]
    fn activity_shows_the_unit_except_beside_session_marks() {
        use ActivityPart::*;
        for session_only in [false, true] {
            assert_eq!(activity_parts(1, 0, session_only).1, [Wave], "one session is only the wave");
        }
        assert_eq!(activity_parts(4, 0, false), (4., vec![Count(4, 12.), Unit]));
        assert_eq!(activity_parts(1, 2, false).1, [Dot, Count(1, 12.), Unit]);
        assert_eq!(activity_parts(0, 2, false).1, [Dot, Waiting]);
        assert_eq!(activity_parts(4, 0, true), (6., vec![Count(4, 12. * 1.3)]));
        assert_eq!(activity_parts(4, 2, true).1, [Count(4, 12. * 1.3), Badge(2)]);
        assert_eq!(activity_parts(0, 2, true).1, [Badge(2)]);
    }

    #[::core::prelude::v1::test]
    fn activity_width_counts_every_part() {
        let m = metrics(1.);
        let unit = text(&t("notch.runningUnit"), theme::ui_font(), FontWeight::MEDIUM, 10.);
        let waiting = text(&t("notch.waiting"), theme::display_font(), FontWeight::MEDIUM, 12.);
        let width = |running, wait, session_only| m.item(&activity(running, wait), session_only).0;
        assert_eq!(width(1, 0, false), 25.);
        assert_eq!(width(4, 0, false), 6. + 4. + 3. + unit);
        assert_eq!(width(12, 3, false), 6. + 4. + 12. + 4. + 3. + unit);
        assert_eq!(width(0, 3, false), 6. + 4. + waiting);
        assert_eq!(width(4, 0, true), 8., "1.3em, no unit");
        assert_eq!(width(4, 2, true), 8. + 6. + (4. + 11. + 3. + 6. + 4.));
        assert!(metrics(1.2).item(&activity(4, 0), false).0 > width(4, 0, false));
    }

    // The reported overlap: three marks and "4 running" on a display without
    // a camera housing. The capsule holds both ears, 12px apart.
    #[::core::prelude::v1::test]
    fn the_capsule_holds_the_marks_the_count_and_its_unit() {
        let summary = Summary {
            items: vec![icon("claude"), icon("codex"), icon("antigravity"), activity(4, 0)],
            session_only: false,
            automatic: Some("activity"),
        };
        let m = metrics(1.);
        let (left, right, slots) = m.ears(&summary, false, 1904.);
        assert_eq!((left.items.len(), right.items.len()), (3, 1));
        assert_eq!(slots.left, 3. * 17. + 2. * 6.);
        assert_eq!(slots.right, f64::from(m.item(&summary.items[3], false).0));
        let display = NotchDisplay {
            id: "3".into(),
            bounds: crate::edge_dock::geometry::Rect::new(0., 0., 1920., 1080.),
            work_area: None,
            scale_factor: 1.,
        };
        let geometry = Geometry { notched: false, center_x: 960., y: 6., gap_width: 0., height: 32. };
        let closed = notch_bounds(&display, &geometry, false, 200., Some(slots), 1., None);
        assert!(closed.width >= 8. + slots.left + 12. + slots.right + 8.);
        // Beside the camera each ear has its own budget.
        assert_eq!(m.ears(&summary, true, 640.).2, slots);
    }

    #[::core::prelude::v1::test]
    fn items_are_measured_as_drawn() {
        let m = metrics(1.);
        assert_eq!(m.item(&icon("claude"), false), (17., 17.));
        assert_eq!(m.item(&icon("no-such-tool"), false).0, MARK * DOT_SHARE, "a dot stands in");
        assert_eq!(m.item(&icon("?"), false).0, 9.);
        assert_eq!(m.item(&SummaryItem::Spacer { dot: true, size: "regular" }, false).0, 5.);
        let bars = |icon: Option<&str>| SummaryItem::Bars { icon: icon.map(str::to_string), rows: vec![50.] };
        assert_eq!(m.item(&bars(Some("claude")), false).0 - m.item(&bars(None), false).0, 23.);
        let unit = text(&t("notch.left"), theme::ui_font(), FontWeight::MEDIUM, 10.);
        assert_eq!(m.item(&reading("92%", Some("left")), false), (18. + 3. + unit, 6. + 3. + unit));
        let stack = SummaryItem::Stack {
            icon: Some("claude".into()),
            font_style: "normal",
            left: true,
            rows: vec![("92%".into(), true), ("1234567".into(), true)],
        };
        assert_eq!(m.item(&stack, false), (17. + 2. + 32., 17. + 2. + 5.));
    }

    // renderer.js fitNotchSlot: the first reading shrinks to an ellipsis, later
    // ones are dropped behind a `⋯` when it fits.
    #[::core::prelude::v1::test]
    fn a_narrow_ear_cuts_the_reading_and_marks_dropped_items() {
        let m = metrics(1.);
        let summary = |items| Summary { items, session_only: false, automatic: None };
        let long = summary(vec![reading("A long custom reading", Some("left"))]);
        let (_, right, slots) = m.ears(&long, false, 80.);
        assert!(slots.right <= 80.);
        let SummaryItem::Text { text, measure, .. } = right.items[0].1.as_ref() else { panic!("text") };
        assert!(text.starts_with("A l") && text.ends_with('…') && measure.is_none(), "{text}");
        assert!(m.item(right.items[0].1.as_ref(), false).0 <= 80., "the cut text fits what was reserved");

        let many = summary(vec![reading("12345", None), reading("12345", None), reading("12345", None)]);
        let (_, right, slots) = m.ears(&many, false, 90.);
        assert_eq!(right.items.len(), 2);
        assert!(!right.overflow, "no room for the marker: {slots:?}");
        let (_, right, slots) = m.ears(&many, false, 100.);
        assert_eq!((right.items.len(), right.overflow, slots.right), (2, true, 30. + 6. + 30. + 6. + 12.));
        let (_, right, _) = m.ears(&many, false, 200.);
        assert_eq!((right.items.len(), right.overflow), (3, false));
    }

    #[::core::prelude::v1::test]
    fn an_ellipsis_keeps_the_longest_start_that_fits() {
        let width = |s: &str| s.chars().count() as f32;
        assert_eq!(ellipsized("运行中的会话", 4., &width), "运行中…");
        assert_eq!(ellipsized("short", 5., &width), "short");
        assert_eq!(ellipsized("one two", 5., &width), "one…", "no space before the ellipsis");
        assert_eq!(ellipsized("abc", 1., &width), "…");
    }
}
