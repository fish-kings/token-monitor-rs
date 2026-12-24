//! The About card's Star on GitHub button motion (`styles.css` 1796–1937,
//! `app.js` `renderAboutStarOdometer` / `playAboutStarsIntro` /
//! `celebrateAboutStar`):
//!
//! - `::before`: a 1px ring of `linear-gradient(120deg, accent .8, gold .6
//!   45%, accent .2)` under a `conic-gradient(from --about-star-orbit,
//!   transparent 0 62%, #fff .95 74%, gold .9 80%, transparent 90%)` comet
//!   that orbits (2.6 s linear) only while hovered and rests where it stopped.
//! - `::after`: a 105deg sheen (`transparent 35%, #fff .14 50%, transparent
//!   65%`) swept from -120% to 120% on hover (800 ms ease) and once in the
//!   intro (1.2 s ease after 400 ms).
//! - box-shadow `0 6px 16px -10px accent .6` → hover `0 6px 20px -8px .75`
//!   (250 ms), and the intro's two breaths (`about-star-breathe`, 2.4 s
//!   ease-in-out × 2).
//! - The star icon turns gold, rotates 72deg and grows 1.15 on hover (350 ms
//!   overshoot); a click pops it (`about-star-pop`) and throws eight gold
//!   sparks (650 ms ease-out).
//! - The count's odometer: each digit column slides to its value (1.2 s,
//!   90 ms stagger) the first time the button is fully on screen.
//!
//! GPUI has no conic gradients, masks or pseudo elements: like
//! `dashboard/sweep.rs`, the ring is GPUI's own 1px rounded border clipped
//! into small cells, each painted with the composed gradient colour at that
//! point of the ring; the sheen is two-stop gradient quads clipped per stop
//! interval in row bands; the shadow is painted only outside the button
//! (CSS never draws a box-shadow under its box). `:active { scale(.985) }`
//! has no counterpart: GPUI cannot scale a laid-out element.

use std::cell::RefCell;
use std::time::Instant;

use gpui_kit::*;

use crate::theme;

/// `--about-star-gold-rgb: 241, 217, 115`
const GOLD: u32 = 0xf1d973;
/// `.about-settings-star { border-radius: 9px }`
const RADIUS: f32 = 9.;
const ORBIT: f32 = 2.6;
const HOVER_SWEEP: f32 = 0.8;
const INTRO_SWEEP: f32 = 1.2;
const INTRO_SWEEP_DELAY: f32 = 0.4;
const BREATHE: f32 = 2.4;
const ODOMETER: f32 = 1.2;
const ODOMETER_STAGGER: f32 = 0.09;
const POP: f32 = 0.5;
const POPPING: f32 = 0.6;
const SPARK: f32 = 0.65;

/// A CSS transition between two values of one property.
#[derive(Clone, Copy)]
struct Transition {
    from: f32,
    to: f32,
    at: Option<Instant>,
}

impl Default for Transition {
    fn default() -> Self {
        Transition { from: 0., to: 0., at: None }
    }
}

impl Transition {
    fn value(&self, dur: f32, ease: impl Fn(f32) -> f32) -> f32 {
        let Some(at) = self.at else { return self.to };
        if dur <= 0. || theme::reduce_motion() {
            return self.to;
        }
        let p = (at.elapsed().as_secs_f32() / dur).min(1.);
        self.from + (self.to - self.from) * ease(p)
    }

    fn running(&self, dur: f32) -> bool {
        self.at.is_some_and(|at| at.elapsed().as_secs_f32() < dur) && !theme::reduce_motion()
    }

    fn set(&mut self, to: f32, dur: f32, ease: impl Fn(f32) -> f32) {
        self.from = self.value(dur, ease);
        self.to = to;
        self.at = Some(Instant::now());
    }
}

#[derive(Default)]
struct Fx {
    hovered: bool,
    shadow: Transition,
    icon: Transition,
    color: Transition,
    /// `--about-star-orbit` while paused, and when it started running.
    orbit_deg: f32,
    orbit_since: Option<Instant>,
    /// The hover sheen's transition start (reset when the pointer leaves).
    sweep_since: Option<Instant>,
    /// `aboutStarsIntroPlayed` / `is-arriving`.
    intro_played: bool,
    intro_since: Option<Instant>,
    pop_since: Option<Instant>,
    sparks_since: Option<Instant>,
    icon_bounds: Option<Bounds<Pixels>>,
}

thread_local! {
    static FX: RefCell<Fx> = RefCell::new(Fx::default());
}

fn with<R>(f: impl FnOnce(&mut Fx) -> R) -> R {
    FX.with(|s| f(&mut s.borrow_mut()))
}

fn bezier(x1: f32, y1: f32, x2: f32, y2: f32) -> impl Fn(f32) -> f32 {
    move |t| crate::shell::cubic_bezier(x1, y1, x2, y2, t)
}
fn ease(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.25, 0.1, 0.25, 1., t)
}
fn ease_in_out(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.42, 0., 0.58, 1., t)
}
fn ease_out(t: f32) -> f32 {
    crate::shell::cubic_bezier(0., 0., 0.58, 1., t)
}
fn overshoot(t: f32) -> f32 {
    crate::shell::cubic_bezier(0.34, 1.56, 0.64, 1., t)
}

fn since(at: Option<Instant>) -> Option<f32> {
    at.map(|at| at.elapsed().as_secs_f32())
}

/// The pointer entered or left the button.
pub fn set_hovered(hovered: bool) {
    with(|fx| {
        if fx.hovered == hovered {
            return;
        }
        fx.hovered = hovered;
        let to = if hovered { 1. } else { 0. };
        fx.shadow.set(to, 0.25, ease);
        fx.icon.set(to, 0.35, overshoot);
        fx.color.set(to, 0.2, ease);
        if hovered {
            fx.orbit_since = Some(Instant::now());
            fx.sweep_since = Some(Instant::now());
        } else {
            if let Some(t) = since(fx.orbit_since.take()) {
                fx.orbit_deg = (fx.orbit_deg + t / ORBIT * 360.) % 360.;
            }
            fx.sweep_since = None;
        }
    });
}

/// `celebrateAboutStar()`: the pop always; sparks with motion and a count.
pub fn celebrate(has_count: bool) {
    with(|fx| {
        fx.pop_since = Some(Instant::now());
        fx.sparks_since = (!theme::reduce_motion() && has_count).then(Instant::now);
    });
}

/// `--about-star-orbit` now (degrees).
fn orbit_deg(fx: &Fx) -> f32 {
    if theme::reduce_motion() {
        return fx.orbit_deg;
    }
    let running = since(fx.orbit_since).map_or(0., |t| t / ORBIT * 360.);
    (fx.orbit_deg + running) % 360.
}

/// Whether anything still moves (keeps frames coming).
fn animating(fx: &Fx) -> bool {
    if theme::reduce_motion() {
        return false;
    }
    fx.orbit_since.is_some()
        || fx.shadow.running(0.25)
        || fx.icon.running(0.35)
        || fx.color.running(0.2)
        || since(fx.sweep_since).is_some_and(|t| t < HOVER_SWEEP)
        || since(fx.intro_since).is_some_and(|t| t < BREATHE * 2.)
        || since(fx.pop_since).is_some_and(|t| t < POPPING)
        || since(fx.sparks_since).is_some_and(|t| t < SPARK)
}

fn rgba_of(hex: u32, a: f32) -> Rgba {
    Rgba { a, ..rgb(hex) }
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

/// Source-over of `top` on `bottom`.
fn over(top: Rgba, bottom: Rgba) -> Rgba {
    let a = top.a + bottom.a * (1. - top.a);
    if a <= 1e-6 {
        return Rgba { a: 0., ..top };
    }
    let ch = |t: f32, b: f32| (t * top.a + b * bottom.a * (1. - top.a)) / a;
    Rgba { r: ch(top.r, bottom.r), g: ch(top.g, bottom.g), b: ch(top.b, bottom.b), a }
}

fn sample(stops: &[(f32, Rgba)], u: f32) -> Rgba {
    if u <= stops[0].0 {
        return stops[0].1;
    }
    for pair in stops.windows(2) {
        let ((a, ca), (b, cb)) = (pair[0], pair[1]);
        if u <= b {
            return lerp(ca, cb, if b > a { (u - a) / (b - a) } else { 1. });
        }
    }
    stops[stops.len() - 1].1
}

/// A CSS `linear-gradient(angle)` laid over a box: the stop position `u`.
#[derive(Clone, Copy)]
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
    fn x_at(&self, u: f32, y: f32) -> f32 {
        self.cx + ((u - 0.5) * self.len - (y - self.cy) * self.dy) / self.dx
    }
}

fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Bounds<Pixels> {
    Bounds { origin: point(px(x0), px(y0)), size: size(px((x1 - x0).max(0.)), px((y1 - y0).max(0.))) }
}

fn masked(window: &mut Window, bounds: Bounds<Pixels>, f: impl FnOnce(&mut Window)) {
    window.with_content_mask(Some(ContentMask { bounds }), f);
}

fn parts(b: Bounds<Pixels>) -> (f32, f32, f32, f32) {
    (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height))
}

/// The nearest point of the ring's centre line to `(x, y)`.
fn ring_point(b: Bounds<Pixels>, x: f32, y: f32) -> (f32, f32) {
    let (x0, y0, w, h) = parts(b);
    let r = RADIUS.min(w / 2.).min(h / 2.);
    let qx = x.clamp(x0 + r, x0 + w - r);
    let qy = y.clamp(y0 + r, y0 + h - r);
    let (dx, dy) = (x - qx, y - qy);
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-3 {
        // Inside the straight part: the nearer horizontal edge.
        return (x, if y - y0 < h / 2. { y0 + 0.5 } else { y0 + h - 0.5 });
    }
    (qx + dx / len * (r - 0.5), qy + dy / len * (r - 0.5))
}

/// The 1px rounded ring coloured by `color(x, y)`: 2px columns, split into
/// 2px rows near the rounded ends where the colour changes along `y`.
fn paint_ring(window: &mut Window, b: Bounds<Pixels>, color: impl Fn(f32, f32) -> Rgba) {
    let (x0, y0, w, h) = parts(b);
    const CELL: f32 = 2.;
    let mut x = x0;
    while x < x0 + w {
        let x1 = (x + CELL).min(x0 + w);
        let near_end = x < x0 + RADIUS + 1. || x1 > x0 + w - RADIUS - 1.;
        let mut rows: Vec<(f32, f32)> = Vec::new();
        if near_end {
            let mut y = y0;
            while y < y0 + h {
                rows.push((y, (y + CELL).min(y0 + h)));
                y += CELL;
            }
        } else {
            rows.push((y0, y0 + h / 2.));
            rows.push((y0 + h / 2., y0 + h));
        }
        for (top, bottom) in rows {
            let (px_, py_) = ring_point(b, (x + x1) / 2., (top + bottom) / 2.);
            let c = color(px_, py_);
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

/// The rounded face filled by a CSS gradient (`stops` along `g`).
fn paint_face(window: &mut Window, b: Bounds<Pixels>, g: Gradient, stops: &[(f32, Rgba)]) {
    let (x0, y0, w, h) = parts(b);
    const ROW: f32 = 4.;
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
            let (from_x, to_x) = (xa.max(x0), xb.min(x0 + w));
            if to_x <= from_x {
                continue;
            }
            let (from, to) = (sample(stops, g.u(from_x, yc)), sample(stops, g.u(to_x, yc)));
            let bg = linear_gradient(
                90.,
                linear_color_stop(from, (from_x - x0) / w),
                linear_color_stop(to, (to_x - x0) / w),
            );
            masked(window, rect(from_x, y, to_x, y1), |window| {
                window.paint_quad(fill(b, bg).corner_radii(px(RADIUS)));
            });
        }
        y = y1;
    }
}

/// One `box-shadow` layer `(x, y, blur, spread, colour)`.
type Shadow = (f32, f32, f32, f32, Rgba);

fn mix_shadow(a: Shadow, b: Shadow, t: f32) -> Shadow {
    let m = |p: f32, q: f32| p + (q - p) * t;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2), m(a.3, b.3), lerp(a.4, b.4, t))
}

/// The button's shadows now (hover transition and intro breaths).
fn shadows(fx: &Fx, accent: u32) -> Vec<Shadow> {
    let rest: Shadow = (0., 6., 16., -10., rgba_of(accent, 0.6));
    let hover: Shadow = (0., 6., 20., -8., rgba_of(accent, 0.75));
    let base = mix_shadow(rest, hover, fx.shadow.value(0.25, ease));
    let none: Shadow = (0., 0., 0., 0., rgba_of(accent, 0.));
    let breath = since(fx.intro_since).filter(|t| *t < BREATHE * 2. && !theme::reduce_motion()).map(|t| {
        let f = (t % BREATHE) / BREATHE;
        if f < 0.5 { ease_in_out(f / 0.5) } else { ease_in_out((1. - f) / 0.5) }
    });
    match breath {
        Some(e) => vec![
            mix_shadow(base, (0., 0., 0., 3., rgba_of(accent, 0.14)), e),
            mix_shadow(none, (0., 0., 22., -2., rgba_of(accent, 0.55)), e),
        ],
        None => vec![base],
    }
}

/// The sheen's `translateX` (fraction of the button width), if visible.
fn sheen_offset(fx: &Fx) -> Option<f32> {
    if theme::reduce_motion() {
        return None;
    }
    let hover = since(fx.sweep_since).map(|t| (t / HOVER_SWEEP).min(1.));
    let intro = since(fx.intro_since)
        .map(|t| t - INTRO_SWEEP_DELAY)
        .filter(|t| (0.0..INTRO_SWEEP).contains(t))
        .map(|t| t / INTRO_SWEEP);
    hover.filter(|p| *p < 1.).or(intro).map(|p| -1.2 + 2.4 * ease(p))
}

/// Paints the shadow (outside the box), the ring and the sheen; starts the
/// intro the first time the button is wholly visible with a count.
pub fn paint_back(window: &mut Window, b: Bounds<Pixels>, accent: u32, has_count: bool) {
    let (x0, y0, w, h) = parts(b);
    if w <= 0. || h <= 0. {
        return;
    }
    with(|fx| {
        // `scheduleAboutStarsIntro`: IntersectionObserver threshold 1.
        if has_count && !fx.intro_played {
            let clip = window.content_mask().bounds;
            let inside = clip.origin.x <= b.origin.x
                && clip.origin.y <= b.origin.y
                && clip.origin.x + clip.size.width >= b.origin.x + b.size.width
                && clip.origin.y + clip.size.height >= b.origin.y + b.size.height;
            if inside {
                fx.intro_played = true;
                if !theme::reduce_motion() {
                    fx.intro_since = Some(Instant::now());
                }
            }
        }
        // box-shadow, never under the box: four strips around it.
        let list: Vec<BoxShadow> = shadows(fx, accent)
            .into_iter()
            .filter(|s| s.4.a > 0.004)
            .map(|(x, y, blur, spread, color)| BoxShadow {
                color: color.into(),
                offset: point(px(x), px(y)),
                blur_radius: px(blur),
                spread_radius: px(spread),
                inset: false,
            })
            .collect();
        let m = 60.;
        let mut strips = vec![
            rect(x0 - m, y0 - m, x0 + w + m, y0),
            rect(x0 - m, y0 + h, x0 + w + m, y0 + h + m),
            rect(x0 - m, y0, x0, y0 + h),
            rect(x0 + w, y0, x0 + w + m, y0 + h),
        ];
        // The rounded corners' outside, one pixel row at a time.
        let r = RADIUS.min(w / 2.).min(h / 2.);
        let mut row = 0.;
        while row < r {
            let dy = r - (row + 0.5);
            let inset = r - (r * r - dy * dy).max(0.).sqrt();
            strips.push(rect(x0, y0 + row, x0 + inset, y0 + row + 1.));
            strips.push(rect(x0 + w - inset, y0 + row, x0 + w, y0 + row + 1.));
            strips.push(rect(x0, y0 + h - row - 1., x0 + inset, y0 + h - row));
            strips.push(rect(x0 + w - inset, y0 + h - row - 1., x0 + w, y0 + h - row));
            row += 1.;
        }
        for strip in strips {
            masked(window, strip, |window| window.paint_drop_shadows(b, Corners::all(px(RADIUS)), &list));
        }
        // `::after` sheen.
        if let Some(t) = sheen_offset(fx) {
            let white = rgba_of(0xffffff, 0.14);
            let clear = rgba_of(0xffffff, 0.);
            let stops = [(0.35, clear), (0.5, white), (0.65, clear)];
            masked(window, b, |window| paint_face(window, b, Gradient::new(105., x0 + t * w, y0, w, h), &stops));
        }
        // `::before` ring: conic comet over the static two-tone edge.
        let linear = [(0., rgba_of(accent, 0.8)), (0.45, rgba_of(GOLD, 0.6)), (1., rgba_of(accent, 0.2))];
        let clear = rgba_of(0xffffff, 0.);
        let conic = [
            (0., clear),
            (0.62, clear),
            (0.74, rgba_of(0xffffff, 0.95)),
            (0.8, rgba_of(GOLD, 0.9)),
            (0.9, rgba_of(GOLD, 0.)),
            (1., rgba_of(GOLD, 0.)),
        ];
        let g = Gradient::new(120., x0, y0, w, h);
        let orbit = orbit_deg(fx);
        let (cx, cy) = (x0 + w / 2., y0 + h / 2.);
        paint_ring(window, b, |x, y| {
            let angle = (x - cx).atan2(-(y - cy)).to_degrees();
            let pos = ((angle - orbit).rem_euclid(360.)) / 360.;
            over(sample(&conic, pos), sample(&linear, g.u(x, y)))
        });
        if animating(fx) {
            window.request_animation_frame();
        }
    });
}

/// Paints the sparks over the label (`.about-settings-star-spark`), clipped
/// to the button (`overflow: hidden`).
pub fn paint_front(window: &mut Window, b: Bounds<Pixels>) {
    with(|fx| {
        let (Some(t), Some(icon)) = (since(fx.sparks_since), fx.icon_bounds) else { return };
        if t >= SPARK {
            fx.sparks_since = None;
            return;
        }
        let e = ease_out(t / SPARK);
        let (cx, cy) = (
            f32::from(icon.origin.x) + f32::from(icon.size.width) / 2.,
            f32::from(icon.origin.y) + f32::from(icon.size.height) / 2.,
        );
        masked(window, b, |window| {
            for index in 0..8 {
                let angle = std::f32::consts::TAU * index as f32 / 8.;
                let distance = 14. + (index % 3) as f32 * 3.;
                let (x, y) = (cx + angle.cos() * distance * e, cy + angle.sin() * distance * e);
                let r = 2. * (1. - 0.7 * e);
                window.paint_quad(fill(rect(x - r, y - r, x + r, y + r), rgba_of(GOLD, 1. - e)).corner_radii(px(r)));
            }
        });
        window.request_animation_frame();
    });
}

/// `.about-settings-star-icon`: outline star, gold and filled on hover or
/// while popping, turned and grown on hover, popped on click.
pub fn icon() -> impl IntoElement {
    let (turn, tint, popping, pop) = with(|fx| {
        let pop_t = since(fx.pop_since).filter(|t| *t < POPPING);
        if since(fx.pop_since).is_some_and(|t| t >= POPPING) {
            fx.pop_since = None;
        }
        (fx.icon.value(0.35, overshoot), fx.color.value(0.2, ease), pop_t.is_some(), pop_t)
    });
    // Hover transform: rotate(72deg) scale(1.15).
    let (mut deg, mut scale) = (72. * turn, 1. + 0.15 * turn);
    if let Some(t) = pop.filter(|t| *t < POP && !theme::reduce_motion()) {
        // `about-star-pop`: 40% scale(1.6) rotate(-14deg).
        let f = t / POP;
        let (k, from, to) = if f < 0.4 {
            (overshoot(f / 0.4), (deg, scale), (-14., 1.6))
        } else {
            (overshoot((f - 0.4) / 0.6), (-14., 1.6), (deg, scale))
        };
        deg = from.0 + (to.0 - from.0) * k;
        scale = from.1 + (to.1 - from.1) * k;
    }
    let gold_share = if popping { 1. } else { tint.clamp(0., 1.) };
    let text = theme::text();
    let color = lerp(text, rgba_of(GOLD, 1.), gold_share);
    let transform = Transformation::scale(size(scale, scale)).with_rotation(radians(deg.to_radians()));
    div()
        .relative()
        .size(px(12.))
        .flex_none()
        .child(
            svg()
                .absolute()
                .inset_0()
                .size(px(12.))
                .path(crate::assets::ui_icon("actions", "star-filled"))
                .text_color(rgba_of(GOLD, gold_share))
                .with_transformation(transform),
        )
        .child(
            svg()
                .absolute()
                .inset_0()
                .size(px(12.))
                .path(crate::assets::ui_icon("actions", "star"))
                .text_color(color)
                .with_transformation(transform),
        )
        .child(canvas(|_, _, _| {}, |bounds, _, _, _| with(|fx| fx.icon_bounds = Some(bounds))).absolute().inset_0())
}

/// `renderAboutStarOdometer(text)`: while the intro rolls, each digit is a
/// column of 0–9 sliding to its value (`translateY(-digit × 1.2em)`), the
/// n-th column 90 ms after the previous; then the plain number.
pub fn count_value(text: &str, font_size: Pixels) -> AnyElement {
    let t = with(|fx| since(fx.intro_since));
    let rolling = t.filter(|t| {
        let digits = text.chars().filter(char::is_ascii_digit).count() as f32;
        *t < ODOMETER + ODOMETER_STAGGER * digits.max(1.)
    });
    let Some(t) = rolling else { return div().child(text.to_string()).into_any_element() };
    let line = f32::from(font_size) * 1.2;
    let curve = bezier(0.2, 0.8, 0.2, 1.);
    let mut column = 0;
    div()
        .flex()
        .h(px(line))
        .line_height(px(line))
        .overflow_hidden()
        .children(text.chars().map(|ch| {
            let Some(digit) = ch.to_digit(10) else { return div().child(ch.to_string()).into_any_element() };
            let p = ((t - column as f32 * ODOMETER_STAGGER) / ODOMETER).clamp(0., 1.);
            column += 1;
            let offset = digit as f32 * curve(p) * line;
            div()
                .relative()
                .h(px(line))
                .overflow_hidden()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .mt(px(-offset))
                        .children((0..10).map(|d| div().h(px(line)).child(d.to_string()))),
                )
                .into_any_element()
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn ring_points_follow_the_rounded_edge() {
        let b = rect(0., 0., 200., 32.);
        assert_eq!(ring_point(b, 100., 4.), (100., 0.5));
        assert_eq!(ring_point(b, 100., 30.), (100., 31.5));
        let (x, y) = ring_point(b, 0., 16.);
        assert!((x - 0.5).abs() < 1e-3 && (y - 16.).abs() < 1e-3);
        // Source-over keeps an opaque top.
        let top = rgba_of(0xffffff, 1.);
        assert_eq!(over(top, rgba_of(0x000000, 1.)), top);
        let half = over(rgba_of(0xffffff, 0.), rgba_of(0x102030, 0.5));
        assert!((half.a - 0.5).abs() < 1e-4);
    }
}
