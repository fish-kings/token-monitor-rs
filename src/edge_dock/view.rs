//! The dock's three pages (upstream `renderer/edgeDock/dock.js` + `dock.css`,
//! reduced): the handle tab, the rail of rings and readouts, and the card.
//! Each surface paints its silhouette from [`super::shapes`] and lays its
//! content out on the controller's geometry, scaled by the dock size.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::cells::{CardAccount, CardBody, DockCell};
use super::controller::{PeekMode, RailPaint, Surface};
use super::geometry::{CellKind, Point as DockPoint, Side};
use super::shapes::{self, Cmd};
use super::window::DockState;
use crate::i18n::{t, t_with};
use crate::theme;

/// `RING_RADIUS` in the 42px ring box.
const RING_RADIUS: f32 = 18.5;

pub struct SurfaceView {
    dock: Entity<DockState>,
    surface: Surface,
    /// The window's native material and the display scale its mask uses.
    material: std::cell::RefCell<super::material::SurfaceMaterial>,
    scale: std::cell::Cell<f64>,
    _observe: Subscription,
}

impl SurfaceView {
    pub fn new(dock: Entity<DockState>, surface: Surface, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&dock, |_, _, cx| cx.notify());
        SurfaceView { dock, surface, material: Default::default(), scale: std::cell::Cell::new(2.0), _observe: observe }
    }

    /// Commit this frame's silhouette to the native material; returns
    /// (`payload.glass`, `payload.liquidGlass`).
    fn shape(&self, cmds: &[Cmd], width: f64, height: f64, cx: &App) -> (bool, bool) {
        let liquid = self.dock.read(cx).liquid.clone();
        let mut m = self.material.borrow_mut();
        m.shape(self.surface, cmds, width, height, self.scale.get(), liquid.as_ref());
        (m.native(), m.liquid(self.surface))
    }
}

/// The fill and outline a surface paints over its material
/// (`edge-dock-no-material` / `edge-dock-liquid-glass`).
fn surface_paint(material: (bool, bool)) -> (Rgba, Option<Rgba>) {
    match material {
        (_, true) => (Rgba { a: 0.0, ..theme::glass() }, None),
        (native, false) => (surface_fill(native), Some(theme::line())),
    }
}

/// `.edge-dock-shape-fill`: the glass tint over the native material, or
/// (`edge-dock-no-material`) at least 90% opaque so the surface stays
/// legible over anything.
fn surface_fill(material: bool) -> Rgba {
    let glass = theme::glass();
    if material { glass } else { Rgba { a: glass.a.max(0.9), ..glass } }
}

fn paint_commands(
    window: &mut Window,
    origin: gpui_kit::Point<Pixels>,
    cmds: &[Cmd],
    fill_color: Rgba,
    line: Option<Rgba>,
) {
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
        window.paint_path(path, fill_color);
    }
    if let Some(line) = line
        && let Ok(path) = build(PathBuilder::stroke(px(1.)), false)
    {
        window.paint_path(path, line);
    }
}

/// An arc of the ring from 12 o'clock, clockwise, as a stroked polyline.
fn paint_arc(window: &mut Window, center: gpui_kit::Point<Pixels>, r: f32, share: f32, width: f32, color: Rgba) {
    let share = share.clamp(0.0, 1.0);
    if share <= 0.0 {
        return;
    }
    let steps = ((share * 72.0).ceil() as usize).max(2);
    let mut path = PathBuilder::stroke(px(width));
    for i in 0..=steps {
        let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * share * i as f32 / steps as f32;
        let p = point(center.x + px(r * a.cos()), center.y + px(r * a.sin()));
        if i == 0 { path.move_to(p) } else { path.line_to(p) }
    }
    if let Ok(path) = path.build() {
        window.paint_path(path, color);
    }
}

fn severity_color(severity: &str, warn: bool) -> Rgba {
    match severity {
        "unknown" => theme::muted(),
        "critical" if warn => theme::red(),
        "low" if warn => theme::orange(),
        _ => theme::text(),
    }
}

fn brand_mark(provider: &str, size: f32) -> AnyElement {
    let icon = crate::views::limits::provider_icon(provider);
    if icon != "token-monitor" {
        svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(theme::text())
            .into_any_element()
    } else {
        // `.edge-dock-mark.is-fallback`: a 9px dot in the ring colour.
        div()
            .size(px(9.))
            .flex_none()
            .rounded_full()
            .bg(crate::views::limits::provider_color(provider))
            .into_any_element()
    }
}

fn client_mark(client: &str, size: f32) -> AnyElement {
    match tm_core::catalog::client(client) {
        Some(v) => svg()
            .path(crate::assets::brand_icon(v.icon))
            .size(px(size))
            .flex_none()
            .text_color(theme::text())
            .into_any_element(),
        None => div().size(px(size * 0.7)).flex_none().rounded_full().bg(theme::muted()).into_any_element(),
    }
}

/// `runningMarksNode`: the tools with work in flight, `+n` past the limit.
fn running_marks(cell: &DockCell, s: f32) -> Div {
    let limit = super::cells::CELL_MARK_LIMIT;
    let rest = cell.running_clients.len().saturating_sub(limit);
    div()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(3. * s))
        .h(px(13. * s))
        .children(cell.running_clients.iter().take(limit).map(|c| client_mark(c, 11. * s)))
        .when(rest > 0, |el| {
            el.child(
                div()
                    .text_size(px(8.5 * s))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::muted())
                    .child(format!("+{rest}")),
            )
        })
}

/// Linear sRGB mix, like a CSS `color` transition between opaque colours.
fn mix(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let l = |x: f32, y: f32| x + (y - x) * t;
    Rgba { r: l(a.r, b.r), g: l(a.g, b.g), b: l(a.b, b.b), a: l(a.a, b.a) }
}

/// `filter: drop-shadow(0 0 3px var(--mark-glow-color))` on the ring's fill
/// (`styles.css` `.edge-dock-cell.is-focused .edge-dock-ring-fill`, the colour
/// at 0.55 alpha): a 3px blur approximated by wider, fainter strokes behind
/// the arc, scaled by the focus transition `glow` (0…1).
fn paint_arc_glow(
    window: &mut Window,
    center: gpui_kit::Point<Pixels>,
    r: f32,
    share: f32,
    s: f32,
    color: Rgba,
    glow: f32,
) {
    if glow <= 0.0 {
        return;
    }
    // Outer → inner, so the strongest layer hugs the stroke.
    for (spread, a) in [(6.0, 0.03), (4.0, 0.05), (2.0, 0.08)] {
        let alpha = color.a * a * glow;
        paint_arc(window, center, r, share, (4. + spread) * s, Rgba { a: alpha, ..color });
    }
}

/// `ringNode`: a 42px ring (track + remaining arc) with the brand mark;
/// `glow` is the focus cue's progress (0…1).
fn ring(cell: &DockCell, s: f32, show_running: bool, glow: f32) -> AnyElement {
    let color = crate::views::limits::provider_color(&cell.provider);
    let share = cell.remaining.unwrap_or(0.0) as f32 / 100.0;
    let dim = cell.dim;
    let running = cell.running > 0 && show_running;
    let overlay = theme::overlay_rgb();
    div()
        .relative()
        .size(px(42. * s))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .child(
            canvas(
                |_, _, _| {},
                move |b, _, window, _| {
                    let center = b.center();
                    let r = RING_RADIUS * s;
                    paint_arc(window, center, r, 1.0, 4. * s, theme::alpha(overlay, 0.12));
                    let fill = if dim { Rgba { a: color.a * 0.35, ..color } } else { color };
                    paint_arc_glow(window, center, r, share, s, fill, glow);
                    paint_arc(window, center, r, share, 4. * s, fill);
                    // `.edge-dock-ring-spinner`: work in flight, inside the quota ring.
                    if running {
                        paint_arc(window, center, r - 5. * s, 0.25, 1.5 * s, theme::text());
                    }
                },
            )
            .absolute()
            .size_full(),
        )
        .child(brand_mark(&cell.provider, 17. * s))
        .into_any_element()
}

/// `.edge-dock-stat-value`; focused it eases to the accent with a soft
/// accent halo (`color: var(--accent); text-shadow: 0 0 6px
/// rgba(accent, 0.25)`, both `180ms ease`). The halo's 6px blur is drawn as
/// faint copies around the figure.
fn stat_value(cell: &DockCell, s: f32, glow: f32) -> Div {
    let base = if cell.dim { theme::muted() } else { theme::text() };
    let accent = theme::accent();
    let text = |color: Rgba| {
        div()
            .max_w(px(56. * s))
            .text_size(px(12. * s))
            .font_weight(FontWeight(650.))
            .line_height(px(12. * s))
            .text_color(color)
            .whitespace_nowrap()
            .overflow_hidden()
            .child(cell.value.clone())
    };
    let mut el = div().relative().flex().justify_center();
    if glow > 0.0 {
        let halo = Rgba { a: 0.25 * 0.16 * glow, ..accent };
        for (dx, dy) in [(-2., 0.), (2., 0.), (0., -2.), (0., 2.), (-1.4, -1.4), (1.4, -1.4), (-1.4, 1.4), (1.4, 1.4)] {
            el = el.child(
                div().absolute().top(px(dy * s)).left(px(dx * s)).size_full().flex().justify_center().child(text(halo)),
            );
        }
    }
    el.child(text(mix(base, accent, glow)))
}

impl SurfaceView {
    fn render_rail(
        &self,
        paint: RailPaint,
        cells: &[DockCell],
        warn: bool,
        running_indicator: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = paint.scale as f32;
        let m = paint.metrics;
        let (width, height) = (paint.width, paint.height);
        let left = paint.side == Side::Left;
        let body = paint.body_length;
        let dy = (height - body) / 2.0;
        let cmds = shapes::offset_y(
            &shapes::rail_commands(width, body, left, m.shoulder, m.rail_radius, false, paint.floating_progress),
            dy,
        );
        let outline = shapes::offset_y(
            &shapes::rail_commands(width, body, left, m.shoulder, m.rail_radius, true, paint.floating_progress),
            dy,
        );
        let (fill, line) = surface_paint(self.shape(&cmds, width, height, cx));
        let shape = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                paint_commands(window, b.origin, &cmds, fill, None);
                if let Some(line) = line {
                    paint_commands(window, b.origin, &outline, Rgba { a: 0.0, ..line }, Some(line));
                }
            },
        )
        .absolute()
        .size_full();
        // Cells fade in with the grown body (`railBody`).
        let inset = m.shoulder.min(body / 2.0);
        let (body_top, body_bottom) = (dy + inset, dy + body - inset);
        let dock = self.dock.clone();
        let mut root = div()
            .id("edge-dock-rail")
            .relative()
            .size_full()
            .overflow_hidden()
            .font_family(theme::display_font())
            .child(shape)
            .on_mouse_down(MouseButton::Left, {
                let dock = dock.clone();
                move |e: &MouseDownEvent, window, cx| {
                    let scale = paint.scale as f32;
                    let grab = DockPoint {
                        x: f64::from(f32::from(e.position.x) / scale),
                        y: f64::from(f32::from(e.position.y) / scale),
                    };
                    let _ = window;
                    dock.update(cx, |d, _| d.press(grab));
                }
            });
        for (i, cell) in cells.iter().enumerate().take(paint.cells.tops.len()) {
            let top = paint.cells.tops[i];
            let h = paint.cells.heights[i];
            let visible = top + h / 2.0 >= body_top && top + h / 2.0 <= body_bottom;
            // `.is-focused` (the open card's cell): no selection box, the mark
            // itself glows / the readout takes the accent, eased over 180ms.
            let glow = paint.focus.get(i).copied().unwrap_or(0.0) as f32;
            let content = match cell.kind {
                CellKind::Provider => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(7. * s))
                    .child(ring(cell, s, running_indicator, glow))
                    .child(
                        div()
                            .text_size(px(12. * s))
                            .font_weight(FontWeight(650.))
                            .line_height(px(12. * s))
                            .text_color(severity_color(cell.severity, warn))
                            .whitespace_nowrap()
                            .child(cell.value.clone()),
                    ),
                CellKind::Stat => div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(3. * s))
                    .child(
                        div()
                            .max_w(px(54. * s))
                            .text_size(px(9. * s))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(px(9. * s))
                            .text_color(theme::muted())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(cell.short.clone()),
                    )
                    .child(stat_value(cell, s, glow))
                    .when(
                        cell.provider == "sessions" && cell.sub.is_empty() && !cell.running_clients.is_empty(),
                        |el| el.child(running_marks(cell, s)),
                    )
                    .when(!cell.sub.is_empty() && cell.sub_unit.is_empty(), |el| {
                        el.child(
                            div()
                                .max_w(px(56. * s))
                                .text_size(px(9.5 * s))
                                .line_height(px(9.5 * s))
                                .text_color(theme::muted())
                                .whitespace_nowrap()
                                .overflow_hidden()
                                .child(cell.sub.clone()),
                        )
                    })
                    // `.edge-dock-cell-rate`: the sessions cell's live rate.
                    .when(!cell.sub_unit.is_empty(), |el| {
                        el.child(
                            div()
                                .flex()
                                .items_baseline()
                                .justify_center()
                                .gap(px(3. * s))
                                .max_w_full()
                                .overflow_hidden()
                                .text_size(px(9. * s))
                                .line_height(px(9. * s))
                                .whitespace_nowrap()
                                .child(
                                    div()
                                        .font_weight(FontWeight(650.))
                                        .text_color(if cell.sub_idle { theme::muted() } else { theme::text() })
                                        .child(cell.sub.clone()),
                                )
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(theme::muted())
                                        .child(cell.sub_unit.clone()),
                                ),
                        )
                    }),
            };
            let dock = dock.clone();
            root = root.child(
                div()
                    .id(SharedString::from(format!("edge-dock-cell-{i}")))
                    .absolute()
                    .left(px(m.padding as f32))
                    .right(px(m.padding as f32))
                    .top(px(top as f32))
                    .h(px(h as f32))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(12. * s))
                    .opacity(if visible { 1.0 } else { 0.0 })
                    .child(content)
                    .on_click(move |_, _, cx| dock.update(cx, |d, cx| d.click_cell(i, cx))),
            );
        }
        let _ = cx;
        root.into_any_element()
    }

    fn render_peek(&self, cx: &mut Context<Self>) -> AnyElement {
        let dock = self.dock.read(cx);
        let entity = self.dock.clone();
        if dock.ctrl.peek_mode == PeekMode::Refresh {
            // `.edge-dock-refresh`: a round button under the rail.
            let size = dock.ctrl.metrics().refresh_size;
            let cmds = shapes::refresh_commands(size, size);
            let (fill, line) = surface_paint(self.shape(&cmds, size, size, cx));
            return div()
                .id("edge-dock-refresh")
                .relative()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .child(
                    canvas(|_, _, _| {}, move |b, _, window, _| paint_commands(window, b.origin, &cmds, fill, line))
                        .absolute()
                        .size_full(),
                )
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "refresh"))
                        .size(px((size * 0.45) as f32))
                        .text_color(theme::text()),
                )
                .on_click(move |_, _, cx| entity.update(cx, |d, cx| d.click_peek(cx)))
                .into_any_element();
        }
        let Some((side, peek, handle)) = dock.ctrl.handle_paint() else { return div().into_any_element() };
        let cmds =
            shapes::peek_commands(peek.width, peek.height, side == Side::Left, false, handle.width, handle.height);
        let (fill, line) = surface_paint(self.shape(&cmds, peek.width, peek.height, cx));
        div()
            .id("edge-dock-handle")
            .size_full()
            .child(
                canvas(|_, _, _| {}, move |b, _, window, _| paint_commands(window, b.origin, &cmds, fill, line))
                    .size_full(),
            )
            .on_click(move |_, _, cx| entity.update(cx, |d, cx| d.click_peek(cx)))
            .into_any_element()
    }

    fn render_bubble(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // The card springs and crossfades on the display's clock: each frame
        // places the window on the spring's sample and paints that frame.
        let (now, moving) = {
            let dock = self.dock.read(cx);
            (dock.now(), dock.ctrl.bubble_moving() || dock.card_switch.is_some())
        };
        if moving {
            self.dock.update(cx, |d, _| d.apply(now));
            window.request_animation_frame();
        }
        let dock = self.dock.read(cx);
        let Some(layout) = dock.ctrl.layout() else { return div().into_any_element() };
        let Some(cell) = dock.ctrl.bubble_cell().and_then(|i| dock.cells.get(i)).cloned() else {
            return div().into_any_element();
        };
        let Some(target) = layout.bubble else { return div().into_any_element() };
        // The silhouette follows the spring; the content keeps the target's
        // size and is clipped by the moving outline (`contentBounds` /
        // `contentTarget`).
        // The frame the window holds (see `DockState::commit_bubble_frame`):
        // the body and the material's mask follow the window's bounds, so a
        // frame drawn before the window moves never meets a mismatched mask.
        let frame = dock.bubble_committed.get().or_else(|| dock.ctrl.bubble_paint(now)).unwrap_or(target);
        let bm = super::geometry::scaled_metrics(dock.ctrl.bubble_scale());
        let left = layout.side == Side::Left;
        let (fw, fh) = (frame.rect.width, frame.rect.height);
        let cmds =
            shapes::bubble_commands(fw, fh, left, bm.bubble_tail, frame.tail_y, bm.bubble_neck, bm.bubble_radius);
        let (fill, line) = surface_paint(self.shape(&cmds, fw, fh, cx));
        let shape = canvas(|_, _, _| {}, move |b, _, window, _| paint_commands(window, b.origin, &cmds, fill, line))
            .absolute()
            .top_0()
            .left_0()
            .w(px(fw as f32))
            .h(px(fh as f32));
        let content_w = (target.rect.width - bm.bubble_tail) as f32;
        let content_h = target.rect.height as f32;
        let switch = dock.card_switch.clone();
        let card_scroll = dock.card_scroll.clone();
        let card = self.card(&cell, true, cx);
        // `animateCardSwitch`: the outgoing reading, inert, fades out over
        // the incoming one (160ms `ease-in-out`, no scaling).
        let (incoming, ghost) = match switch {
            Some(sw) => {
                let e = super::motion::card_switch_progress(now - sw.started) as f32;
                let ghost = div()
                    .id("edge-dock-card-ghost")
                    .absolute()
                    .top_0()
                    .when(left, |el| el.left(px(bm.bubble_tail as f32)))
                    .when(!left, |el| el.left_0())
                    .w(px(content_w))
                    .h(px(content_h))
                    .overflow_hidden()
                    .opacity(1.0 - e)
                    .child(div().absolute().left_0().w_full().top(sw.scroll.y).child(self.card(&sw.ghost, false, cx)));
                (e, Some(ghost))
            }
            None => (1.0, None),
        };
        // A card taller than the work area scrolls (`overflow-y: auto`).
        let scroller = div()
            .id("edge-dock-card-scroll")
            .absolute()
            .top_0()
            .when(left, |el| el.left(px(bm.bubble_tail as f32)))
            .when(!left, |el| el.left_0())
            .w(px(content_w))
            .h(px(content_h))
            .overflow_y_scroll()
            .track_scroll(&card_scroll)
            .opacity(incoming)
            .child(card);
        div()
            .id("edge-dock-card")
            .relative()
            .size_full()
            .overflow_hidden()
            .child(shape)
            .child(scroller)
            .children(ghost)
            .into_any_element()
    }

    /// `statCard` / `providerCard`: one card's reading. `live` is the card on
    /// screen (interactive, measured); otherwise an inert outgoing copy.
    fn card(&self, cell: &DockCell, live: bool, cx: &mut Context<Self>) -> Div {
        let dock = self.dock.read(cx);
        let show_used = dock.show_used;
        let s = dock.ctrl.bubble_scale() as f32;
        let mut card = div()
            .relative()
            .w_full()
            .px(px(14. * s))
            .pt(px(12. * s))
            .pb(px(10. * s))
            .flex()
            .flex_col()
            .gap(px(10. * s))
            .text_size(px(12. * s))
            .text_color(theme::text())
            // `statCard`: the live-rate card brings its own header.
            .when(!matches!(cell.body, CardBody::LiveRate { .. }), |el| el.child(card_head(cell, s)));
        // The outgoing copy is inert: no unfolded history, no hover or clicks.
        let history = dock.history.clone().filter(|_| live);
        let mode = if live { dock.ctrl.settings.history_open_mode.clone() } else { "off".into() };
        card = match &cell.body {
            CardBody::Provider => {
                for (i, account) in cell.accounts.iter().enumerate() {
                    let mut block = account_block(&cell.provider, account, show_used, s);
                    let open = history.as_ref().filter(|h| Some(&h.key) == account.history_key.as_ref());
                    if let Some(open) = open {
                        let (select, bucket) = (self.dock.clone(), self.dock.clone());
                        block = block.child(super::history::render(
                            open,
                            crate::views::limits::provider_color(&cell.provider),
                            s,
                            super::history::HistoryActions {
                                select: Box::new(move |key, cx| select.update(cx, |d, cx| d.history_select(key, cx))),
                                hover_bucket: Box::new(move |key, cx| {
                                    bucket.update(cx, |d, cx| d.history_bucket(key, cx))
                                }),
                            },
                        ));
                    }
                    // `[data-limit-history]`: hover / click unfolds the history.
                    let row = match (&account.history_key, mode.as_str()) {
                        (Some(key), "hover" | "click") => {
                            let (hover, click) = (self.dock.clone(), self.dock.clone());
                            let (hover_key, click_key) = (key.clone(), key.clone());
                            div()
                                .id(SharedString::from(format!("edge-dock-account-{i}")))
                                .test_support()
                                .cursor_pointer()
                                .on_hover(move |hovered, _, cx| {
                                    hover.update(cx, |d, cx| d.history_hover(&hover_key, *hovered, cx))
                                })
                                .on_click(move |_, _, cx| click.update(cx, |d, cx| d.history_click(&click_key, cx)))
                                .child(block)
                                .into_any_element()
                        }
                        _ => block.into_any_element(),
                    };
                    card = card.child(row);
                }
                if !cell.sessions.is_empty() {
                    card = card.child(sessions_block(cell, s));
                }
                if !cell.usage.is_empty() {
                    card = card.child(usage_tiles(&cell.usage, s));
                }
                card
            }
            CardBody::Sessions => card.child(sessions_block(cell, s)),
            CardBody::Usage { total, cost, rows } => card
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2. * s))
                        .child(div().text_size(px(20. * s)).font_weight(FontWeight::SEMIBOLD).child(total.clone()))
                        .child(div().text_color(theme::muted()).child(cost.clone())),
                )
                .children(rows.iter().map(|(label, tokens)| {
                    div()
                        .flex()
                        .justify_between()
                        .child(div().text_color(theme::muted()).child(label.clone()))
                        .child(tokens.clone())
                })),
            CardBody::LiveRate { details, history } => {
                // `appendLiveRate`: the figure toggles tok/s ↔ TPM.
                let toggle = self.dock.clone();
                let now = chrono::Utc::now().timestamp_millis();
                card.child(crate::live_rate::card::render(
                    "edge-dock-live-rate",
                    details,
                    history,
                    now,
                    s,
                    move |_, cx| {
                        if live {
                            toggle.update(cx, |d, cx| d.toggle_rate_mode(cx))
                        }
                    },
                ))
            }
            CardBody::CacheHit { rate, detail } => card
                .child(div().text_size(px(20. * s)).font_weight(FontWeight::SEMIBOLD).child(rate.clone()))
                .child(div().text_color(theme::muted()).child(detail.clone()))
                .child(
                    div().text_size(px(11. * s)).text_color(theme::muted()).child(t("edgeDock.cacheHit.description")),
                ),
        };
        if !live {
            return card;
        }
        // `edgeDock:bubbleSize`: report the laid-out content height (page
        // units) so the window fits the card, as the page's ResizeObserver does.
        let entity = self.dock.clone();
        let cell_id = cell.id.clone();
        let marker = canvas(
            move |b, _, cx| {
                // The column's natural height, whatever the scroll offset.
                let height = f32::from(b.size.height) / s;
                let (entity, cell_id) = (entity.clone(), cell_id.clone());
                cx.defer(move |cx| entity.update(cx, |d, cx| d.report_card_height(&cell_id, height as f64, cx)));
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();
        card.child(marker)
    }
}

impl Render for SurfaceView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The native material behind the silhouette (`buildWindows`,
        // `setPeekMode`); each surface masks it to its own outline below.
        {
            let dock = self.dock.read(cx);
            let refresh = dock.ctrl.peek_mode == PeekMode::Refresh;
            self.scale.set(f64::from(window.scale_factor()));
            self.material.borrow_mut().sync(window, self.surface, dock.glass, dock.liquid.as_ref(), refresh);
        }
        match self.surface {
            Surface::Peek => self.render_peek(cx),
            Surface::Rail => {
                let dock = self.dock.read(cx);
                let now = dock.now();
                // The focus cue eases on the display's clock, not the poll's.
                if dock.ctrl.focus_animating(now) {
                    window.request_animation_frame();
                }
                let warn = dock.ctrl.settings.warn_colors;
                let running = dock.ctrl.settings.running_indicator_enabled;
                let cells = dock.cells.clone();
                match dock.ctrl.rail_paint(now) {
                    Some(paint) => self.render_rail(paint, &cells, warn, running, cx),
                    None => div().into_any_element(),
                }
            }
            Surface::Bubble => self.render_bubble(window, cx),
        }
    }
}

/// `.edge-dock-card-head`: mark + name, account count / running count right.
fn card_head(cell: &DockCell, s: f32) -> Div {
    let mut head = div().flex().items_center().gap(px(8. * s));
    if cell.kind == CellKind::Provider {
        head = head.child(brand_mark(&cell.provider, 16. * s));
    }
    head = head.child(div().text_size(px(14. * s)).font_weight(FontWeight::SEMIBOLD).child(cell.label.clone()));
    let right = if cell.accounts.len() > 1 {
        Some(t_with("settings.limits.nAccounts", &[("count", &cell.accounts.len().to_string())]))
    } else if matches!(cell.body, CardBody::Sessions) && cell.running > 0 {
        Some(t_with("edgeDock.runningCount", &[("count", &cell.running.to_string())]))
    } else {
        None
    };
    head.child(div().flex_1()).children(right.map(|r| div().text_color(theme::muted()).child(r)))
}

fn account_block(provider: &str, account: &CardAccount, show_used: bool, s: f32) -> Div {
    let suffix = crate::views::limits::mode_suffix(show_used);
    let color = crate::views::limits::provider_color(provider);
    let mut rows = div().flex().flex_col().gap(px(6. * s)).child(
        div()
            .flex()
            .justify_between()
            .gap(px(8. * s))
            .child(div().min_w_0().font_weight(FontWeight::MEDIUM).truncate().child(account.name.clone()))
            .child({
                let plan = div()
                    .id(SharedString::from(format!("edge-dock-plan-{provider}-{}", account.name)))
                    .flex_none()
                    .text_color(theme::muted())
                    .child(account.plan.clone());
                // M8c `decoratePlanWithSubscription` on the dock's card.
                if account.subscription.is_empty() {
                    plan.into_any_element()
                } else {
                    crate::views::limits::render::with_tooltip(
                        plan.hover(|st| st.text_color(theme::text())),
                        account.subscription.clone(),
                        None,
                        false,
                    )
                    .into_any_element()
                }
            }),
    );
    for win in &account.windows {
        let share = win.remaining.unwrap_or(0.0) as f32 / 100.0;
        let shown = win.remaining.map(|r| if show_used { 100.0 - r } else { r });
        rows = rows.child(
            div()
                .flex()
                .flex_col()
                .gap(px(4. * s))
                .child(
                    div().flex().justify_between().child(win.label.clone()).child(
                        shown
                            .map(|r| format!("{} {}", crate::views::limits::format_percent(r), suffix))
                            .unwrap_or_else(|| "--".into()),
                    ),
                )
                .child(
                    div()
                        .h(px(5. * s))
                        .rounded_full()
                        .bg(theme::alpha(theme::overlay_rgb(), 0.12))
                        .child(div().h_full().rounded_full().w(relative(share)).bg(color)),
                )
                .when(!win.reset.is_empty(), |el| {
                    el.child(div().text_size(px(11. * s)).text_color(theme::muted()).child(win.reset.clone()))
                }),
        );
    }
    rows
}

/// `.edge-dock-sessions`: heading, then one row per session.
fn sessions_block(cell: &DockCell, s: f32) -> Div {
    let heading = if matches!(cell.body, CardBody::Sessions) {
        None
    } else {
        Some(
            div()
                .flex()
                .justify_between()
                .child(div().font_weight(FontWeight::SEMIBOLD).text_color(theme::muted()).child(t("edgeDock.sessions")))
                .when(cell.running > 0, |el| {
                    el.child(
                        div()
                            .text_color(theme::muted())
                            .child(t_with("edgeDock.runningCount", &[("count", &cell.running.to_string())])),
                    )
                }),
        )
    };
    let empty = cell.sessions.is_empty().then(|| div().text_color(theme::muted()).child(t("edgeDock.sessionsNone")));
    div().flex().flex_col().gap(px(8. * s)).children(heading).children(empty).children(cell.sessions.iter().map(
        |row| {
            div()
                .flex()
                .items_start()
                .gap(px(6. * s))
                .child(
                    // `.edge-dock-session-state`: a filled dot while running.
                    div()
                        .mt(px(4. * s))
                        .size(px(7. * s))
                        .flex_none()
                        .rounded_full()
                        .border_1()
                        .border_color(theme::muted())
                        .when(row.running, |el| el.bg(theme::text()).border_color(theme::text())),
                )
                .child(client_mark(&row.client, 12. * s))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(2. * s))
                        .child(div().truncate().child(row.title.clone()))
                        .child(
                            div().truncate().text_size(px(11. * s)).text_color(theme::muted()).child(row.meta.clone()),
                        ),
                )
                .child(div().flex_none().font_weight(FontWeight::MEDIUM).child(row.tokens.clone()))
        },
    ))
}

fn usage_tiles(usage: &[(String, String, String)], s: f32) -> Div {
    div().flex().gap(px(8. * s)).children(usage.iter().map(|(label, tokens, cost)| {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(2. * s))
            .p(px(10. * s))
            .rounded(px(10. * s))
            .bg(theme::alpha(theme::overlay_rgb(), 0.06))
            .child(div().text_size(px(11. * s)).text_color(theme::muted()).child(label.clone()))
            .child(div().text_size(px(16. * s)).font_weight(FontWeight::SEMIBOLD).child(tokens.clone()))
            .child(div().text_size(px(11. * s)).text_color(theme::muted()).child(cost.clone()))
    }))
}
