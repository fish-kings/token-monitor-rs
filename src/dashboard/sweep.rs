//! The Live Flow card sweeps (`dashboard.css`):
//!
//! - `.topo-sweep-border` (1196–1222): a 1px ring lit by a 95deg band,
//!   `transparent 34%, accent 55% 44%, mix(accent 70%, #fff) 50%, accent 55%
//!   56%, transparent 66%`, `--sweep-peak: 1`.
//! - `.topo-sweep-sheen` (1224–1238): the card face lit by a 105deg band,
//!   `transparent 38%, mix(accent 10%, rgba(255,255,255,.04)) 50%,
//!   transparent 62%`, peak 0.85 (hubs 0.9).
//! - The band is 280% of the card wide and moves by `translateX` with the
//!   column's keyframes (`topoSweepEmit` / `Pass` / `Arrive`, 1631–1650),
//!   `cubic-bezier(0.35, 0.05, 0.25, 1)` per segment (1206).
//! - `.topo-workspace-border` (1271–1295, dashboard.js:2905): a hub with
//!   several live tools gets a static 115deg ring of its tool colours at 54%,
//!   and a highlight of the same ring (`brightness(1.75) saturate(1.28)`)
//!   plus a 0.22 face wash, both revealed by a moving 95deg mask
//!   (`transparent 28%, #000 50%, transparent 72%`, `mask-size: 280%`,
//!   `topoWorkspaceSweep` 1652–1657).
//!
//! GPUI has no border masks, so the ring is drawn as GPUI's own 1px rounded
//! border, clipped into 2px columns each painted with the band's colour at
//! that column (top and bottom halves separately, for the tilt). Faces are
//! rounded quads with two-stop gradients clipped to each stop interval, in
//! 4px row bands so the band's angle carries over.

use gpui_kit::*;

/// `.topo-node { border-radius: 10px }`
const RADIUS: f32 = 10.;
const COLUMN: f32 = 2.;
const ROW: f32 = 4.;

/// Which keyframes the card's band follows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Column {
    Device,
    Hub,
    Endpoint,
}

/// What to draw on one card this frame.
#[derive(Debug, Clone)]
pub struct NodeSweep {
    pub column: Column,
    /// Position in the `--topo-dur` cycle (`None`: no animation).
    pub phase: Option<f32>,
    pub accent: Rgba,
    /// A hub's live tool colours when it has more than one
    /// (`has-tool-gradient`).
    pub workspace: Vec<Rgba>,
}

impl NodeSweep {
    /// Whether anything is drawn (the sweep only moves while live; a
    /// workspace ring is drawn while live with or without motion).
    pub fn visible(&self) -> bool {
        self.workspace.len() > 1 || self.phase.is_some()
    }
}

/// `cubic-bezier(0.35, 0.05, 0.25, 1)` keyframes `(offset, value)` at `p`.
fn frames(p: f32, keys: &[(f32, f32)]) -> f32 {
    for pair in keys.windows(2) {
        let ((a, va), (b, vb)) = (pair[0], pair[1]);
        if p >= a && p <= b {
            let t = if b > a { (p - a) / (b - a) } else { 1. };
            return va + (vb - va) * crate::shell::cubic_bezier(0.35, 0.05, 0.25, 1., t);
        }
    }
    keys.last().map_or(0., |k| k.1)
}

/// The band's `translateX` (fraction of its own width) and opacity.
pub fn band_motion(column: Column, p: f32) -> (f32, f32) {
    let k = 9. / 14.;
    match column {
        Column::Device => (
            frames(p, &[(0., -0.55 * k), (0.15, -0.18 * k), (0.21, 0.), (1., 0.)]),
            frames(p, &[(0., 0.), (0.05, 1.), (0.15, 1.), (0.21, 0.), (1., 0.)]),
        ),
        Column::Hub => (
            frames(
                p,
                &[
                    (0., -0.92 * k),
                    (0.38, -0.92 * k),
                    (0.43, -0.74 * k),
                    (0.58, -0.24 * k),
                    (0.62, -0.04 * k),
                    (1., -0.04 * k),
                ],
            ),
            frames(p, &[(0., 0.), (0.38, 0.), (0.43, 1.), (0.58, 1.), (0.62, 0.), (1., 0.)]),
        ),
        Column::Endpoint => (
            frames(p, &[(0., -0.92 * k), (0.84, -0.92 * k), (0.88, -0.74 * k), (0.96, -0.24 * k), (1., -0.04 * k)]),
            frames(p, &[(0., 0.), (0.84, 0.), (0.88, 1.), (0.96, 1.), (1., 0.)]),
        ),
    }
}

/// `topoWorkspaceSweep`: mask position (fraction) and opacity factor.
pub fn workspace_motion(p: f32) -> (f32, f32) {
    (
        frames(p, &[(0., 0.92), (0.38, 0.92), (0.43, 0.74), (0.58, 0.24), (0.62, 0.04), (1., 0.04)]),
        frames(p, &[(0., 0.), (0.38, 0.), (0.43, 1.), (0.58, 1.), (0.62, 0.), (1., 0.)]),
    )
}

fn with_alpha(c: Rgba, a: f32) -> Rgba {
    Rgba { a, ..c }
}

/// `color-mix(in srgb, c share, #fff)`
fn mix_white(c: Rgba, share: f32) -> Rgba {
    let m = |v: f32| v * share + (1. - share);
    Rgba { r: m(c.r), g: m(c.g), b: m(c.b), a: 1. }
}

/// `color-mix(in srgb, accent 10%, rgba(255,255,255,.04))` (premultiplied).
fn sheen_color(c: Rgba) -> Rgba {
    let a = 0.1 + 0.9 * 0.04;
    let m = |v: f32| (0.1 * v + 0.9 * 0.04) / a;
    Rgba { r: m(c.r), g: m(c.g), b: m(c.b), a }
}

/// `brightness(1.75) saturate(1.28)` (Filter Effects matrices).
fn filtered(c: Rgba) -> Rgba {
    let (r, g, b) = ((c.r * 1.75).min(1.), (c.g * 1.75).min(1.), (c.b * 1.75).min(1.));
    let s = 1.28;
    let cl = |v: f32| v.clamp(0., 1.);
    Rgba {
        r: cl((0.213 + 0.787 * s) * r + (0.715 - 0.715 * s) * g + (0.072 - 0.072 * s) * b),
        g: cl((0.213 - 0.213 * s) * r + (0.715 + 0.285 * s) * g + (0.072 - 0.072 * s) * b),
        b: cl((0.213 - 0.213 * s) * r + (0.715 - 0.715 * s) * g + (0.072 + 0.928 * s) * b),
        a: c.a,
    }
}

/// Premultiplied interpolation (CSS gradients), returned straight.
fn lerp(a: Rgba, b: Rgba, t: f32) -> Rgba {
    let alpha = a.a + (b.a - a.a) * t;
    if alpha <= 1e-6 {
        return Rgba { a: 0., ..b };
    }
    let ch = |x: f32, y: f32| (x * a.a + (y * b.a - x * a.a) * t) / alpha;
    Rgba { r: ch(a.r, b.r), g: ch(a.g, b.g), b: ch(a.b, b.b), a: alpha }
}

/// A CSS `linear-gradient(angle, stops)` laid over `box_`: the stop
/// position `u` of a point.
#[derive(Debug, Clone, Copy)]
struct Gradient {
    cx: f32,
    cy: f32,
    dx: f32,
    dy: f32,
    len: f32,
}

impl Gradient {
    fn new(angle: f32, left: f32, top: f32, width: f32, height: f32) -> Self {
        let rad = angle.to_radians();
        let (dx, dy) = (rad.sin(), -rad.cos());
        Gradient { cx: left + width / 2., cy: top + height / 2., dx, dy, len: (width * dx).abs() + (height * dy).abs() }
    }

    fn u(&self, x: f32, y: f32) -> f32 {
        ((x - self.cx) * self.dx + (y - self.cy) * self.dy) / self.len + 0.5
    }

    /// The `x` where row `y` reaches stop `u`.
    fn x_at(&self, u: f32, y: f32) -> f32 {
        self.cx + ((u - 0.5) * self.len - (y - self.cy) * self.dy) / self.dx
    }
}

/// The colour of `stops` at `u` (clamped at the ends).
fn sample(stops: &[(f32, Rgba)], u: f32) -> Rgba {
    let first = stops[0];
    if u <= first.0 {
        return first.1;
    }
    for pair in stops.windows(2) {
        let ((a, ca), (b, cb)) = (pair[0], pair[1]);
        if u <= b {
            return lerp(ca, cb, if b > a { (u - a) / (b - a) } else { 1. });
        }
    }
    stops[stops.len() - 1].1
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Bounds<Pixels> {
    Bounds { origin: point(px(x0), px(y0)), size: size(px((x1 - x0).max(0.)), px((y1 - y0).max(0.))) }
}

fn masked(window: &mut Window, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Window)) {
    window.with_content_mask(Some(ContentMask { bounds }), f);
}

/// The 1px rounded ring coloured by `color(x, y)`, in 2px columns.
fn paint_ring(window: &mut Window, b: Bounds<Pixels>, color: impl Fn(f32, f32) -> Rgba) {
    let (x0, y0) = (f32::from(b.origin.x), f32::from(b.origin.y));
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let mut x = x0;
    while x < x0 + w {
        let x1 = (x + COLUMN).min(x0 + w);
        let mid = (x + x1) / 2.;
        for (top, bottom, edge_y) in [(y0, y0 + h / 2., y0 + 0.5), (y0 + h / 2., y0 + h, y0 + h - 0.5)] {
            let c = color(mid, edge_y);
            if c.a <= 0.004 {
                continue;
            }
            masked(window, rect(x, top, x1, bottom), |window| {
                window.paint_quad(quad(b, px(RADIUS), transparent_black(), px(1.), c, BorderStyle::Solid));
            });
        }
        x = x1;
    }
}

/// The rounded card face filled by a CSS gradient (`stops` along `g`),
/// times `alpha`.
fn paint_face(window: &mut Window, b: Bounds<Pixels>, g: Gradient, stops: &[(f32, Rgba)], alpha: f32) {
    let (x0, y0) = (f32::from(b.origin.x), f32::from(b.origin.y));
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    let mut y = y0;
    while y < y0 + h {
        let y1 = (y + ROW).min(y0 + h);
        let yc = (y + y1) / 2.;
        for pair in stops.windows(2) {
            let ((ua, ca), (ub, cb)) = (pair[0], pair[1]);
            if ca.a <= 0.004 && cb.a <= 0.004 {
                continue;
            }
            let (mut xa, mut xb) = (g.x_at(ua, yc), g.x_at(ub, yc));
            if xa > xb {
                std::mem::swap(&mut xa, &mut xb);
            }
            let (ca_x, cb_x) = (xa.max(x0), xb.min(x0 + w));
            if cb_x <= ca_x {
                continue;
            }
            let at = |x: f32| {
                let mut c = sample(stops, g.u(x, yc));
                c.a *= alpha;
                c
            };
            let (from, to) = (at(ca_x), at(cb_x));
            let bg =
                linear_gradient(90., linear_color_stop(from, (ca_x - x0) / w), linear_color_stop(to, (cb_x - x0) / w));
            masked(window, rect(ca_x, y, cb_x, y1), |window| {
                window.paint_quad(fill(b, bg).corner_radii(px(RADIUS)));
            });
        }
        y = y1;
    }
}

/// Paints the card's sweep layers inside `b`.
pub fn paint(window: &mut Window, b: Bounds<Pixels>, s: &NodeSweep) {
    let (x0, y0) = (f32::from(b.origin.x), f32::from(b.origin.y));
    let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
    if w <= 0. || h <= 0. {
        return;
    }
    if s.workspace.len() > 1 {
        // `--workspace-gradient`: 115deg, tool colours at 54%, evenly spaced.
        let n = (s.workspace.len() - 1) as f32;
        let stops: Vec<(f32, Rgba)> =
            s.workspace.iter().enumerate().map(|(i, c)| (i as f32 / n, with_alpha(*c, 0.54))).collect();
        let g = Gradient::new(115., x0, y0, w, h);
        paint_ring(window, b, |x, y| sample(&stops, g.u(x, y)));
        let Some(p) = s.phase else { return };
        let (pos, op) = workspace_motion(p);
        if op <= 0.004 {
            return;
        }
        // `mask-size: 280% 100%; mask-position: pos 0`.
        let mask_left = x0 + (w - 2.8 * w) * pos;
        let mg = Gradient::new(95., mask_left, y0, 2.8 * w, h);
        let mask = [(0.28, 0.), (0.5, 1.), (0.72, 0.)];
        let mask_at = |x: f32, y: f32| {
            let u = mg.u(x, y);
            frames_linear(u, &mask)
        };
        // The ring highlight (`::after`, filtered, opacity 1).
        let bright: Vec<(f32, Rgba)> = stops.iter().map(|(u, c)| (*u, filtered(*c))).collect();
        paint_ring(window, b, |x, y| {
            let mut c = sample(&bright, g.u(x, y));
            c.a *= mask_at(x, y) * op;
            c
        });
        // `.has-tool-gradient::after`: the face at 0.22, same mask.
        let mut y = y0;
        while y < y0 + h {
            let y1 = (y + ROW * 2.).min(y0 + h);
            let mut x = x0;
            while x < x0 + w {
                let x1 = (x + ROW).min(x0 + w);
                let (xc, yc) = ((x + x1) / 2., (y + y1) / 2.);
                let a = mask_at(xc, yc) * op * 0.22;
                if a > 0.004 {
                    let mut c = sample(&stops, g.u(xc, yc));
                    c.a *= a;
                    masked(window, rect(x, y, x1, y1), |window| {
                        window.paint_quad(fill(b, c).corner_radii(px(RADIUS)));
                    });
                }
                x = x1;
            }
            y = y1;
        }
        return;
    }
    let Some(p) = s.phase else { return };
    let (tx, op) = band_motion(s.column, p);
    if op <= 0.004 {
        return;
    }
    // The 280%-wide band, moved by `translateX(tx * its width)`.
    let band_w = 2.8 * w;
    let left = x0 + tx * band_w;
    // `.topo-sweep-sheen` (peak 0.85, hubs 0.9).
    let sheen = sheen_color(s.accent);
    let clear = with_alpha(sheen, 0.);
    let sheen_stops = [(0.38, clear), (0.5, sheen), (0.62, clear)];
    let peak = if s.column == Column::Hub { 0.9 } else { 0.85 };
    paint_face(window, b, Gradient::new(105., left, y0, band_w, h), &sheen_stops, op * peak);
    // `.topo-sweep-border` (peak 1).
    let edge = with_alpha(s.accent, 0.55);
    let hot = mix_white(s.accent, 0.7);
    let clear = with_alpha(s.accent, 0.);
    let ring_stops = [(0.34, clear), (0.44, edge), (0.5, hot), (0.56, edge), (0.66, clear)];
    let g = Gradient::new(95., left, y0, band_w, h);
    paint_ring(window, b, |x, y| {
        let mut c = sample(&ring_stops, g.u(x, y));
        c.a *= op;
        c
    });
}

/// Piecewise-linear `(offset, value)` at `u` (a mask's stops).
fn frames_linear(u: f32, keys: &[(f32, f32)]) -> f32 {
    if u <= keys[0].0 {
        return keys[0].1;
    }
    for pair in keys.windows(2) {
        let ((a, va), (b, vb)) = (pair[0], pair[1]);
        if u <= b {
            return va + (vb - va) * if b > a { (u - a) / (b - a) } else { 1. };
        }
    }
    keys[keys.len() - 1].1
}

/// The layer as an element over the card (`inset: -1px` ring and face).
pub fn element(s: NodeSweep) -> impl IntoElement {
    canvas(|_, _, _| {}, move |bounds, _, window, _| paint(window, bounds, &s)).absolute().inset_0()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn gradient_positions() {
        // 90deg over a 100px box: u runs 0..1 left to right.
        let g = Gradient::new(90., 0., 0., 100., 20.);
        assert!((g.u(0., 10.) - 0.).abs() < 1e-4 && (g.u(100., 10.) - 1.).abs() < 1e-4);
        assert!((g.x_at(0.5, 10.) - 50.).abs() < 1e-3);
        // 95deg tilts: lower rows reach a stop further left.
        let t = Gradient::new(95., 0., 0., 100., 20.);
        assert!(t.x_at(0.5, 20.) < t.x_at(0.5, 0.));
    }

    #[::core::prelude::v1::test]
    fn keyframes_follow_upstream() {
        // `topoSweepPass` is idle until 38%, peaks 43–58%.
        assert_eq!(band_motion(Column::Hub, 0.2).1, 0.);
        assert!((band_motion(Column::Hub, 0.5).1 - 1.).abs() < 1e-4);
        assert!((band_motion(Column::Device, 0.21).0).abs() < 1e-4);
        assert!((workspace_motion(0.5).1 - 1.).abs() < 1e-4);
        // Premultiplied: fading to transparent keeps the hue.
        let c = lerp(Rgba { r: 1., g: 0., b: 0., a: 1. }, Rgba { r: 1., g: 0., b: 0., a: 0. }, 0.5);
        assert!((c.r - 1.).abs() < 1e-4 && (c.a - 0.5).abs() < 1e-4);
        let f = filtered(Rgba { r: 0.4, g: 0.4, b: 0.4, a: 1. });
        assert!((f.r - 0.7).abs() < 1e-3, "grey only brightens: {f:?}");
    }
}
