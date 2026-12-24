//! Notch shell geometry (upstream `notch/geometry.js`), its springs
//! (`notch/controller.js`) and the blur bounds (`notch/blur.js`). Logical
//! screen points, Electron-style global space (y down).

use crate::edge_dock::geometry::{Rect, js_round};
use crate::edge_dock::shapes::{Cmd, bubble_commands, to_polygons};

/// `NOTCH_METRICS`
pub mod metrics {
    pub const OPEN_WIDTH: f64 = 640.0;
    pub const OPEN_HEIGHT: f64 = 240.0;
    pub const OPEN_RADIUS: f64 = 40.5;
    pub const OPEN_FLARE: f64 = 18.0;
    pub const RESTING_RADIUS: f64 = 12.0;
    pub const RESTING_FLARE: f64 = 8.0;
    pub const CAMERA_CLEARANCE: f64 = 4.0;
    pub const PEEK_GROW: f64 = 10.0;
    pub const PEEK_DROP: f64 = 5.0;
    pub const OVERSHOOT: f64 = 0.12;
    pub const SHADOW_BLUR: f64 = 19.5;
    pub const SHADOW_DROP: f64 = 6.5;
}
use metrics as m;

/// An AppKit rectangle (bottom-up global coordinates).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NsRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One `readMacNotchScreens` entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NativeScreen {
    pub display_id: String,
    pub frame: NsRect,
    pub safe_top: f64,
    pub left: Option<NsRect>,
    pub right: Option<NsRect>,
}

/// The display fields the notch reads (`screen.getAllDisplays()` entry).
#[derive(Debug, Clone, PartialEq)]
pub struct NotchDisplay {
    pub id: String,
    pub bounds: Rect,
    pub work_area: Option<Rect>,
    pub scale_factor: f64,
}

/// `notchGeometry` output (`summaryZoom` / `summaryRingSize` are added by
/// the controller's layout).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Geometry {
    pub notched: bool,
    pub center_x: f64,
    pub y: f64,
    pub gap_width: f64,
    pub height: f64,
}

/// `notchGeometry(display, native, shape)`
pub fn notch_geometry(display: &NotchDisplay, native: Option<&NativeScreen>, shape: &str) -> Geometry {
    let bounds = display.bounds;
    let frame = native.map(|n| n.frame);
    let left = native.and_then(|n| n.left);
    let right = native.and_then(|n| n.right);
    let gap_left = left.map_or(0.0, |l| l.x + l.width);
    let gap_right = right.map_or(0.0, |r| r.x);
    let width = gap_right - gap_left;
    let height = native.map_or(0.0, |n| if n.safe_top.is_finite() { n.safe_top } else { 0.0 });
    let valid =
        |r: &NsRect| [r.x, r.y, r.width, r.height].iter().all(|v| v.is_finite()) && r.width > 0.0 && r.height > 0.0;
    let notched = match frame {
        Some(frame) => {
            let top_band = |r: Option<NsRect>| {
                r.is_some_and(|r| {
                    valid(&r)
                        && (r.y + r.height - (frame.y + frame.height)).abs() <= 1.0
                        && (r.height - height).abs() <= 1.0
                })
            };
            valid(&frame)
                && (frame.width - bounds.width).abs() <= 1.0
                && (frame.height - bounds.height).abs() <= 1.0
                && top_band(left)
                && top_band(right)
                && height > 0.0
                && height < bounds.height / 4.0
                && width > 0.0
                && gap_left >= frame.x
                && gap_right <= frame.x + frame.width
        }
        None => false,
    };
    let frame_x = frame.map_or(0.0, |f| f.x);
    let geometry = Geometry {
        notched,
        center_x: bounds.x + if notched { (gap_left + gap_right) / 2.0 - frame_x } else { bounds.width / 2.0 },
        y: bounds.y + if notched { 0.0 } else { 6.0 },
        gap_width: if notched { width } else { 0.0 },
        height: if notched { height } else { 32.0 },
    };
    match shape {
        "pill" => Geometry {
            notched: false,
            gap_width: 0.0,
            y: bounds.y + if notched { height } else { 0.0 } + 6.0,
            ..geometry
        },
        "notch" => Geometry { notched: true, y: bounds.y, ..geometry },
        _ => geometry,
    }
}

/// `notchMaxHeight`
pub fn notch_max_height(display: &NotchDisplay, geometry: &Geometry) -> f64 {
    let b = display.bounds;
    let area = display.work_area.unwrap_or(b);
    let top = b.y.max(area.y);
    let bottom = (b.y + b.height).min(area.y + area.height);
    let usable = (bottom - top).max(0.0);
    geometry.height.max(480f64.min(js_round(usable * 0.382)).min((bottom - geometry.y - 12.0).floor()))
}

/// Measured summary ear widths (`slots`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Slots {
    pub left: f64,
    pub right: f64,
    pub icon_inset: f64,
}

impl Slots {
    pub const DEFAULT: Slots = Slots { left: 17.0, right: 42.0, icon_inset: 0.0 };
}

/// `notchBounds(display, geometry, expanded, contentHeight, slots, zoom, maxWidth)`
pub fn notch_bounds(
    display: &NotchDisplay,
    geometry: &Geometry,
    expanded: bool,
    content_height: f64,
    slots: Option<Slots>,
    zoom: f64,
    max_width: Option<f64>,
) -> Rect {
    let max_width = max_width.unwrap_or(display.bounds.width);
    let ear = slots.map_or(0.0, |s| (0f64.max(s.left).max(s.right) + 8.0 + m::CAMERA_CLEARANCE).ceil());
    let closed_shoulder = if geometry.notched { m::RESTING_FLARE } else { 0.0 };
    let base_width = (m::OPEN_WIDTH + if geometry.notched { 2.0 * m::OPEN_FLARE } else { 0.0 }) * zoom;
    let compact_width = (geometry.height * 2.0)
        .max(slots.map_or(0.0, |s| s.left + s.right + 12.0 * zoom + 2.0 * (closed_shoulder + 8.0)));
    let closed_width =
        if geometry.gap_width > 0.0 { geometry.gap_width + 2.0 * (ear + closed_shoulder) } else { compact_width };
    let expanded_required = match slots {
        Some(s) if geometry.gap_width > 0.0 => {
            geometry.gap_width + 2.0 * (s.left.max(s.right) + 8.0 + (m::OPEN_FLARE + 14.0) * zoom)
        }
        _ => 0.0,
    };
    let list_width = base_width.max(expanded_required).max(closed_width);
    let limit = if expanded {
        display.bounds.width
    } else {
        geometry.gap_width.max(display.bounds.width.min(max_width.floor()))
    };
    let raw = limit.min(if expanded { list_width } else { closed_width });
    let mut width = if expanded { raw.ceil() } else { js_round(raw) };
    let parity = if geometry.gap_width > 0.0 && geometry.gap_width.fract() == 0.0 {
        geometry.gap_width % 2.0
    } else {
        (geometry.center_x * 2.0).abs() % 2.0
    };
    if width > 0.0 && (geometry.center_x * 2.0).fract() == 0.0 && width % 2.0 != parity {
        width += if width + 1.0 <= limit { 1.0 } else { -1.0 };
    }
    let max_height = notch_max_height(display, geometry);
    let height = js_round(if expanded {
        max_height
            .min(m::OPEN_HEIGHT * zoom)
            .min(content_height + if geometry.gap_width > 0.0 { geometry.height } else { 0.0 })
    } else {
        geometry.height
    });
    let scale = if display.scale_factor > 0.0 { display.scale_factor } else { 1.0 };
    let x = js_round((geometry.center_x - width / 2.0) * scale) / scale;
    Rect::new(x, js_round(geometry.y), width, height)
}

/// `notchPeekBounds`: the resting shell grown outward and downward.
pub fn notch_peek_bounds(closed: &Rect) -> Rect {
    Rect::new(closed.x - m::PEEK_GROW, closed.y, closed.width + 2.0 * m::PEEK_GROW, closed.height + m::PEEK_DROP)
}

/// `notchCanvasBounds`: the open outline plus overshoot and drop shadow.
pub fn notch_canvas_bounds(open: &Rect, closed: &Rect, zoom: f64) -> Rect {
    let reach = m::SHADOW_BLUR * 3.0 * zoom;
    let x = ((open.width - closed.width).max(0.0) / 2.0 * m::OVERSHOOT).max(reach).ceil() + 2.0;
    let y = ((open.height - closed.height).max(0.0) * m::OVERSHOOT).max(reach + m::SHADOW_DROP * zoom).ceil() + 2.0;
    let left = (open.x - x).floor();
    Rect::new(left, open.y, (open.x + open.width + x).ceil() - left, open.height + y)
}

/// `notchCommands(width, height, notched, expanded, notchHeight, zoom)`
pub fn notch_commands(
    width: f64,
    height: f64,
    notched: bool,
    expanded: bool,
    notch_height: f64,
    zoom: f64,
) -> Vec<Cmd> {
    if !notched {
        let radius = if expanded { m::OPEN_RADIUS * zoom } else { height / 2.0 };
        return bubble_commands(width, height, false, 0.0, 0.0, 0.0, radius);
    }
    let hover = if notch_height > 0.0 { height / notch_height } else { 1.0 };
    let f = (if expanded { m::OPEN_FLARE * zoom } else { m::RESTING_FLARE * hover })
        .min(width / 4.0)
        .min(height / 3.0)
        .max(0.0);
    let r = (if expanded { m::OPEN_RADIUS * zoom } else { m::RESTING_RADIUS * hover })
        .min(height - f)
        .min((width - 2.0 * f) / 2.0)
        .max(0.0);
    let k = if expanded { 0.32 } else { 0.448 };
    let (lead, tail) = (0.35, 0.15);
    vec![
        Cmd::M(0.0, 0.0),
        Cmd::C(f * lead, 0.0, f, f * tail, f, f),
        Cmd::L(f, height - r),
        Cmd::C(f, height - r * k, f + r * k, height, f + r, height),
        Cmd::L(width - f - r, height),
        Cmd::C(width - f - r * k, height, width - f, height - r * k, width - f, height - r),
        Cmd::L(width - f, f),
        Cmd::C(width - f, f * tail, width - f * lead, 0.0, width, 0.0),
        Cmd::Z,
    ]
}

fn map_points(c: Cmd, f: impl Fn(usize, f64) -> f64) -> Cmd {
    match c {
        Cmd::M(x, y) => Cmd::M(f(0, x), f(1, y)),
        Cmd::L(x, y) => Cmd::L(f(0, x), f(1, y)),
        Cmd::C(a, b, c, d, e, g) => Cmd::C(f(0, a), f(1, b), f(2, c), f(3, d), f(4, e), f(5, g)),
        Cmd::Z => Cmd::Z,
    }
}

fn points(c: &Cmd) -> [f64; 6] {
    match *c {
        Cmd::M(x, y) | Cmd::L(x, y) => [x, y, 0.0, 0.0, 0.0, 0.0],
        Cmd::C(a, b, c, d, e, g) => [a, b, c, d, e, g],
        Cmd::Z => [0.0; 6],
    }
}

/// `translateCommands`
pub fn translate_commands(commands: &[Cmd], x: f64, y: f64) -> Vec<Cmd> {
    commands.iter().map(|c| map_points(*c, |i, v| v + if i % 2 == 1 { y } else { x })).collect()
}

/// `interpolateCommands`: linear, extrapolating past either end.
pub fn interpolate_commands(from: &[Cmd], to: &[Cmd], progress: f64) -> Vec<Cmd> {
    to.iter()
        .enumerate()
        .map(|(index, c)| {
            let a = from.get(index).map(points).unwrap_or_else(|| points(c));
            map_points(*c, |i, v| a[i] + (v - a[i]) * progress)
        })
        .collect()
}

/// Whether two command lists share one topology (`changedShape`).
pub fn same_topology(a: &[Cmd], b: &[Cmd]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(p, q)| std::mem::discriminant(p) == std::mem::discriminant(q))
}

/// `.notch-panel { padding: 0 24px }`
pub const PANEL_PADDING: f64 = 24.0;
/// `.notch-pages.is-handoff { clip-path: inset(0 -8px) }`: how far a swipe's
/// clip reaches past the content on either side.
pub const HANDOFF_OUTSET: f64 = 8.0;
/// Content never sits further than this outside the panel padding
/// (`.notch-recent-list { margin-right: -12px }`).
const BODY_OUTSET: f64 = 12.0;
/// The tabs' rounded corner starts this far inside the padding.
const BAND_INSET: f64 = 6.0;

/// The outline's vertical extent at `x`.
fn vertical_span(polygons: &[Vec<(f64, f64)>], x: f64) -> Option<(f64, f64)> {
    let mut span: Option<(f64, f64)> = None;
    for polygon in polygons {
        for (i, &(bx, by)) in polygon.iter().enumerate() {
            let (ax, ay) = polygon[(i + polygon.len() - 1) % polygon.len()];
            if (ax > x) != (bx > x) {
                let y = ay + (by - ay) * (x - ax) / (bx - ax);
                let v = span.get_or_insert((y, y));
                *v = (v.0.min(y), v.1.max(y));
            }
        }
    }
    span
}

/// The open content's clip inside the painted outline. Upstream's
/// `.notch-body { overflow: hidden }` is the outline's bounding box, which
/// also holds the attached shoulders and the corner cut-outs; this rectangle
/// lies between the side walls and stops where the lower (and, detached, the
/// upper) corners reach the content. `panel_x` / `panel_width` are the scaled
/// panel's box, `flare` its attached shoulder and `zoom` its total scale.
pub fn content_clip(commands: &[Cmd], panel_x: f64, panel_width: f64, flare: f64, zoom: f64) -> Rect {
    let polygons = to_polygons(commands, 24);
    let pad = flare + PANEL_PADDING * zoom;
    let (x0, x1) = (panel_x + pad - BODY_OUTSET * zoom, panel_x + panel_width - pad + BODY_OUTSET * zoom);
    let across = |inset: f64| {
        let a = vertical_span(&polygons, panel_x + inset)?;
        let b = vertical_span(&polygons, panel_x + panel_width - inset)?;
        Some((a.0.max(b.0), a.1.min(b.1)))
    };
    let top = across(pad + BAND_INSET * zoom).map_or(0.0, |v| v.0);
    let bottom = across(pad - BODY_OUTSET * zoom).map_or(top, |v| v.1);
    Rect::new(x0, top, (x1 - x0).max(0.0), (bottom - top).max(0.0))
}

/// The lower corners an attached swipe clip cuts away (`.is-notch-attached
/// .notch-pages.is-handoff { clip-path: shape(…) }`): the shell's own corner
/// arc moved in by 16px. In the clip's box (`width` includes the outsets).
pub fn handoff_corners(width: f64, height: f64, zoom: f64) -> [Vec<Cmd>; 2] {
    let (r, a, b) = (24.5 * zoom, 16.66 * zoom, 7.84 * zoom);
    let (y, foot) = (height - 22.5 * zoom, height + 2.0 * zoom);
    let corner = |x: &dyn Fn(f64) -> f64| {
        vec![Cmd::M(x(0.0), y), Cmd::C(x(0.0), y + a, x(b), foot, x(r), foot), Cmd::L(x(0.0), foot), Cmd::Z]
    };
    [corner(&|v| v), corner(&|v| width - v)]
}

/// A SwiftUI-style spring: `response` is the undamped period in seconds and
/// `damping` the damping fraction (`NOTCH_SPRINGS`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    pub response: f64,
    pub damping: f64,
}

pub mod springs {
    use super::Spring;
    pub const OPEN: Spring = Spring { response: 0.45, damping: 0.62 };
    pub const CLOSE: Spring = Spring { response: 0.42, damping: 1.0 };
    pub const PEEK: Spring = Spring { response: 0.32, damping: 0.68 };
    pub const UNPEEK: Spring = Spring { response: 0.3, damping: 1.0 };
}

/// `springState(t, spec, velocity)`: position from 0 toward 1 and its rate.
pub fn spring_state(t: f64, spec: Spring, velocity: f64) -> (f64, f64) {
    let w = 2.0 * std::f64::consts::PI / spec.response;
    let d = spec.damping;
    if d < 1.0 {
        let wd = w * (1.0 - d * d).sqrt();
        let b = (velocity - d * w) / wd;
        let decay = (-d * w * t).exp();
        let (cos, sin) = ((wd * t).cos(), (wd * t).sin());
        return (1.0 + decay * (-cos + b * sin), decay * ((d * w + b * wd) * cos + (wd - b * d * w) * sin));
    }
    let b = velocity - w;
    let decay = (-w * t).exp();
    (1.0 + decay * (-1.0 + b * t), decay * (w + b - b * w * t))
}

/// `springDuration`: ms until the spring stays within 0.1% of its target.
pub fn spring_duration(spec: Spring, velocity: f64) -> f64 {
    let step = 1.0 / 120.0;
    let mut t = 0.05;
    while t < 3.0 {
        let mut settled = true;
        let mut u = t;
        while u < t + 0.25 {
            if (1.0 - spring_state(u, spec, velocity).0).abs() > 0.001 {
                settled = false;
                break;
            }
            u += step;
        }
        if settled {
            return js_round(t * 1000.0);
        }
        t += step;
    }
    3000.0
}

/// `NOTCH_BLUR_FEATHER`
#[cfg_attr(not(test), allow(dead_code))]
pub const NOTCH_BLUR_FEATHER: f64 = 84.0;

/// `notchBlurBounds`: around the open panel, clamped to the display (the
/// progressive blur window itself is not ported).
#[cfg_attr(not(test), allow(dead_code))]
pub fn notch_blur_bounds(display: &Rect, panel: &Rect, feather: f64) -> Rect {
    let x = display.x.max((panel.x - feather).floor());
    let right = (display.x + display.width).min((panel.x + panel.width + feather).ceil());
    let bottom = (display.y + display.height).min((panel.y + panel.height + feather).ceil());
    Rect::new(x, panel.y, (right - x).max(1.0), (bottom - panel.y).max(1.0))
}

/// Point-in-polygon on the flattened shell (`shellContains`).
pub fn polygons_contain(polygons: &[Vec<(f64, f64)>], x: f64, y: f64) -> bool {
    polygons.iter().any(|polygon| {
        let mut inside = false;
        let n = polygon.len();
        let mut j = n.wrapping_sub(1);
        for i in 0..n {
            let (xi, yi) = polygon[i];
            let (xj, yj) = polygon[j];
            if (yi > y) != (yj > y) && x < (xj - xi) * (y - yi) / (yj - yi) + xi {
                inside = !inside;
            }
            j = i;
        }
        inside
    })
}

#[cfg(test)]
#[path = "geometry_tests.rs"]
mod tests;
