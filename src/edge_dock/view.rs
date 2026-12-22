//! The dock's three pages (upstream `renderer/edgeDock/dock.js` + `dock.css`,
//! reduced): the handle tab, the rail of rings and readouts, and the card.
//! Each surface paints its silhouette from [`super::shapes`] and lays its
//! content out on the controller's geometry, scaled by the dock size.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::cells::DockCell;
use super::controller::{RailPaint, Surface};
use super::geometry::{CellKind, Point as DockPoint, Side};
use super::shapes::{self, Cmd};
use super::window::DockState;
use crate::i18n::t_with;
use crate::theme;

/// `RING_RADIUS` in the 42px ring box.
const RING_RADIUS: f32 = 18.5;

pub struct SurfaceView {
    dock: Entity<DockState>,
    surface: Surface,
    _observe: Subscription,
}

impl SurfaceView {
    pub fn new(dock: Entity<DockState>, surface: Surface, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&dock, |_, _, cx| cx.notify());
        SurfaceView { dock, surface, _observe: observe }
    }
}

/// `.edge-dock-shape-fill` without native material: the glass tint, at
/// least 90% opaque so the surface stays legible over anything.
fn surface_fill() -> Rgba {
    let glass = theme::glass();
    Rgba { a: glass.a.max(0.9), ..glass }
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

/// `ringNode`: a 42px ring (track + remaining arc) with the brand mark.
fn ring(cell: &DockCell, s: f32) -> AnyElement {
    let color = crate::views::limits::provider_color(&cell.provider);
    let share = cell.remaining.unwrap_or(0.0) as f32 / 100.0;
    let dim = cell.dim;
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
                    paint_arc(window, center, r, share, 4. * s, fill);
                },
            )
            .absolute()
            .size_full(),
        )
        .child(brand_mark(&cell.provider, 17. * s))
        .into_any_element()
}

impl SurfaceView {
    fn render_rail(&self, paint: RailPaint, cells: &[DockCell], warn: bool, cx: &mut Context<Self>) -> AnyElement {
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
        let shape = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                paint_commands(window, b.origin, &cmds, surface_fill(), None);
                paint_commands(window, b.origin, &outline, Rgba { a: 0.0, ..theme::line() }, Some(theme::line()));
            },
        )
        .absolute()
        .size_full();
        // Cells fade in with the grown body (`railBody`).
        let inset = m.shoulder.min(body / 2.0);
        let (body_top, body_bottom) = (dy + inset, dy + body - inset);
        let overlay = theme::overlay_rgb();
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
            let active = paint.open_cell == Some(i) || paint.hovered_cell == Some(i);
            let content = match cell.kind {
                CellKind::Provider => {
                    div().flex().flex_col().items_center().gap(px(7. * s)).child(ring(cell, s)).child(
                        div()
                            .text_size(px(12. * s))
                            .font_weight(FontWeight(650.))
                            .line_height(px(12. * s))
                            .text_color(severity_color(cell.severity, warn))
                            .whitespace_nowrap()
                            .child(cell.value.clone()),
                    )
                }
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
                            .child(cell.label.to_uppercase()),
                    )
                    .child(
                        div()
                            .max_w(px(56. * s))
                            .text_size(px(12. * s))
                            .font_weight(FontWeight(650.))
                            .line_height(px(12. * s))
                            .text_color(theme::text())
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .child(cell.value.clone()),
                    )
                    .when(!cell.sub.is_empty(), |el| {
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
                    .when(active, |el| el.bg(theme::alpha(overlay, 0.06)))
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
        let Some((side, peek, handle)) = dock.ctrl.handle_paint() else { return div().into_any_element() };
        let cmds =
            shapes::peek_commands(peek.width, peek.height, side == Side::Left, false, handle.width, handle.height);
        let entity = self.dock.clone();
        div()
            .id("edge-dock-handle")
            .size_full()
            .child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| paint_commands(window, b.origin, &cmds, surface_fill(), Some(theme::line())),
                )
                .size_full(),
            )
            .on_click(move |_, _, cx| entity.update(cx, |d, cx| d.click_peek(cx)))
            .into_any_element()
    }

    fn render_bubble(&self, cx: &mut Context<Self>) -> AnyElement {
        let dock = self.dock.read(cx);
        let now = dock.now();
        let Some(layout) = dock.ctrl.layout() else { return div().into_any_element() };
        let Some(cell) = dock.ctrl.bubble_cell().and_then(|i| dock.cells.get(i)).cloned() else {
            return div().into_any_element();
        };
        let Some(bubble) = layout.bubble else { return div().into_any_element() };
        let _ = now;
        let s = dock.ctrl.bubble_scale() as f32;
        let bm = super::geometry::scaled_metrics(dock.ctrl.bubble_scale());
        let left = layout.side == Side::Left;
        let (w, h) = (bubble.rect.width, bubble.rect.height);
        let cmds = shapes::bubble_commands(w, h, left, bm.bubble_tail, bubble.tail_y, bm.bubble_neck, bm.bubble_radius);
        let shape = canvas(
            |_, _, _| {},
            move |b, _, window, _| paint_commands(window, b.origin, &cmds, surface_fill(), Some(theme::line())),
        )
        .absolute()
        .size_full();
        let show_used = false;
        let suffix = crate::views::limits::mode_suffix(show_used);
        let mut card = div()
            .absolute()
            .top_0()
            .bottom_0()
            .when(left, |el| el.left(px(bm.bubble_tail as f32)))
            .when(!left, |el| el.left_0())
            .w(px((w - bm.bubble_tail) as f32))
            .px(px(14. * s))
            .pt(px(12. * s))
            .pb(px(10. * s))
            .flex()
            .flex_col()
            .gap(px(10. * s))
            .text_size(px(12. * s))
            .text_color(theme::text())
            .overflow_hidden();
        // `.edge-dock-card-head`: mark + name, account count right.
        let mut head = div().flex().items_center().gap(px(8. * s));
        if cell.kind == CellKind::Provider {
            head = head.child(brand_mark(&cell.provider, 16. * s));
        }
        head = head.child(div().text_size(px(14. * s)).font_weight(FontWeight::SEMIBOLD).child(cell.label.clone()));
        if cell.accounts.len() > 1 {
            head = head.child(div().flex_1()).child(
                div()
                    .text_color(theme::muted())
                    .child(t_with("settings.limits.nAccounts", &[("count", &cell.accounts.len().to_string())])),
            );
        }
        card = card.child(head);
        for account in &cell.accounts {
            let mut rows = div().flex().flex_col().gap(px(6. * s)).child(
                div()
                    .flex()
                    .justify_between()
                    .child(div().font_weight(FontWeight::MEDIUM).overflow_hidden().child(account.name.clone()))
                    .child(div().text_color(theme::muted()).child(account.plan.clone())),
            );
            for win in &account.windows {
                let share = win.remaining.unwrap_or(0.0) as f32 / 100.0;
                let color = crate::views::limits::provider_color(&cell.provider);
                rows = rows.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4. * s))
                        .child(
                            div().flex().justify_between().child(win.label.clone()).child(
                                win.remaining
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
            card = card.child(rows);
        }
        if !cell.usage.is_empty() {
            let mut tiles = div().flex().gap(px(8. * s));
            for (label, tokens, cost) in &cell.usage {
                tiles = tiles.child(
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
                        .child(div().text_size(px(11. * s)).text_color(theme::muted()).child(cost.clone())),
                );
            }
            card = card.child(tiles);
        }
        let _ = h;
        div().id("edge-dock-card").relative().size_full().child(shape).child(card).into_any_element()
    }
}

impl Render for SurfaceView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.surface {
            Surface::Peek => self.render_peek(cx),
            Surface::Rail => {
                let dock = self.dock.read(cx);
                let now = dock.now();
                let warn = dock.ctrl.settings.warn_colors;
                let cells = dock.cells.clone();
                match dock.ctrl.rail_paint(now) {
                    Some(paint) => self.render_rail(paint, &cells, warn, cx),
                    None => div().into_any_element(),
                }
            }
            Surface::Bubble => self.render_bubble(cx),
        }
    }
}
