//! Silhouettes for the edge dock surfaces as plain command lists (upstream
//! `renderer/edgeDock/shapes.js`). The rail view paints them as GPUI paths.

/// One path command: `M x y`, `L x y`, `C x1 y1 x2 y2 x y`, `Z`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Cmd {
    M(f64, f64),
    L(f64, f64),
    C(f64, f64, f64, f64, f64, f64),
    Z,
}

impl Cmd {
    fn map(self, f: impl Fn(f64, f64) -> (f64, f64)) -> Cmd {
        match self {
            Cmd::M(x, y) => {
                let (x, y) = f(x, y);
                Cmd::M(x, y)
            }
            Cmd::L(x, y) => {
                let (x, y) = f(x, y);
                Cmd::L(x, y)
            }
            Cmd::C(a, b, c, d, e, g) => {
                let (a, b) = f(a, b);
                let (c, d) = f(c, d);
                let (e, g) = f(e, g);
                Cmd::C(a, b, c, d, e, g)
            }
            Cmd::Z => Cmd::Z,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn values(&self) -> Vec<f64> {
        match *self {
            Cmd::M(x, y) | Cmd::L(x, y) => vec![x, y],
            Cmd::C(a, b, c, d, e, g) => vec![a, b, c, d, e, g],
            Cmd::Z => vec![],
        }
    }
}

/// Distance from a corner to its cubic control point, as a share of the radius.
const ARC: f64 = 0.448;

fn mirror_x(commands: Vec<Cmd>, width: f64) -> Vec<Cmd> {
    commands.into_iter().map(|c| c.map(|x, y| (width - x, y))).collect()
}

/// `cardCommands({ width, height, y, radius })`: a rounded card outline.
pub fn card_commands(width: f64, height: f64, y: f64, radius: f64) -> Vec<Cmd> {
    let r = radius.min(width / 2.0).min(height / 2.0).max(0.0);
    vec![
        Cmd::M(r, y),
        Cmd::L(width - r, y),
        Cmd::C(width - r * ARC, y, width, y + r * ARC, width, y + r),
        Cmd::L(width, y + height - r),
        Cmd::C(width, y + height - r * ARC, width - r * ARC, y + height, width - r, y + height),
        Cmd::L(r, y + height),
        Cmd::C(r * ARC, y + height, 0.0, y + height - r * ARC, 0.0, y + height - r),
        Cmd::L(0.0, y + r),
        Cmd::C(0.0, y + r * ARC, r * ARC, y, r, y),
        Cmd::Z,
    ]
}

/// Shift every y by `dy` (controller `offsetY`).
pub fn offset_y(commands: &[Cmd], dy: f64) -> Vec<Cmd> {
    commands.iter().map(|c| c.map(|x, y| (x, y + dy))).collect()
}

fn lerp_cmd(a: Cmd, b: Cmd, t: f64) -> Cmd {
    let l = |p: f64, q: f64| p + (q - p) * t;
    match (a, b) {
        (Cmd::M(x, y), Cmd::M(p, q)) => Cmd::M(l(x, p), l(y, q)),
        (Cmd::L(x, y), Cmd::L(p, q)) => Cmd::L(l(x, p), l(y, q)),
        (Cmd::C(a1, a2, a3, a4, a5, a6), Cmd::C(b1, b2, b3, b4, b5, b6)) => {
            Cmd::C(l(a1, b1), l(a2, b2), l(a3, b3), l(a4, b4), l(a5, b5), l(a6, b6))
        }
        (a, _) => a,
    }
}

/// `railCommands`: a rail flush with the screen edge flowing into it through
/// two concave shoulders; morphs to a capsule while floating.
#[allow(clippy::too_many_arguments)]
pub fn rail_commands(
    width: f64,
    height: f64,
    left: bool,
    shoulder: f64,
    radius: f64,
    open: bool,
    floating_progress: f64,
) -> Vec<Cmd> {
    let (w, h) = (width, height);
    let s = shoulder.min(h / 2.0).max(0.0);
    let spread = (w * 0.53).min(w - radius);
    let r = radius.min((h - 2.0 * s) / 2.0).min(w - spread).max(0.0);
    let mut commands = vec![
        Cmd::M(w, 0.0),
        Cmd::C(w, s * 0.76, w - w * 0.25, s, w - spread, s),
        Cmd::L(r, s),
        Cmd::C(r * ARC, s, 0.0, s + r * ARC, 0.0, s + r),
        Cmd::L(0.0, h - s - r),
        Cmd::C(0.0, h - s - r * ARC, r * ARC, h - s, r, h - s),
        Cmd::L(w - spread, h - s),
        Cmd::C(w - w * 0.25, h - s, w, h - s * 0.76, w, h),
    ];
    let cap = (w / 2.0).min((h - 2.0 * s) / 2.0);
    let capsule = [
        Cmd::M(w, s + cap),
        Cmd::C(w, s + cap * ARC, w - cap * ARC, s, w - cap, s),
        Cmd::L(cap, s),
        Cmd::C(cap * ARC, s, 0.0, s + cap * ARC, 0.0, s + cap),
        Cmd::L(0.0, h - s - cap),
        Cmd::C(0.0, h - s - cap * ARC, cap * ARC, h - s, cap, h - s),
        Cmd::L(w - cap, h - s),
        Cmd::C(w - cap * ARC, h - s, w, h - s - cap * ARC, w, h - s - cap),
    ];
    let progress = floating_progress.clamp(0.0, 1.0);
    if progress > 0.0 {
        for (c, target) in commands.iter_mut().zip(capsule) {
            *c = lerp_cmd(*c, target, progress);
        }
    }
    if !open || progress > 0.0 {
        commands.push(Cmd::Z);
    }
    if left { mirror_x(commands, w) } else { commands }
}

/// `peekCommands`: the handle tab, rounded on the side facing the desktop.
pub fn peek_commands(
    width: f64,
    height: f64,
    left: bool,
    open: bool,
    handle_width: f64,
    handle_length: f64,
) -> Vec<Cmd> {
    let w = width;
    let x = w - handle_width.min(w);
    let top = ((height - handle_length) / 2.0).max(0.0);
    let bottom = height - top;
    let r = (w - x).min((bottom - top) / 2.0).min(5.0);
    let mut commands = vec![
        Cmd::M(w, top),
        Cmd::L(x + r, top),
        Cmd::C(x + r * ARC, top, x, top + r * ARC, x, top + r),
        Cmd::L(x, bottom - r),
        Cmd::C(x, bottom - r * ARC, x + r * ARC, bottom, x + r, bottom),
        Cmd::L(w, bottom),
    ];
    if !open {
        commands.push(Cmd::Z);
    }
    if left { mirror_x(commands, w) } else { commands }
}

/// `bubbleCommands`: a rounded card with a broad-necked tail at `tail_y`.
#[allow(clippy::too_many_arguments)]
pub fn bubble_commands(
    width: f64,
    height: f64,
    left: bool,
    tail: f64,
    tail_y: f64,
    neck: f64,
    radius: f64,
) -> Vec<Cmd> {
    let bw = width - tail;
    let tip_x = bw.max(width - 1.0);
    let h = height;
    let r = radius.min(h / 2.0).min(bw / 2.0).max(0.0);
    let n = neck.min((h - 2.0 * r) / 2.0).max(0.0);
    let wanted = if tail_y.is_finite() && tail_y != 0.0 { tail_y } else { h / 2.0 };
    let ty = (r + n).max((h - r - n).min(wanted));
    let commands = vec![
        Cmd::M(r, 0.0),
        Cmd::L(bw - r, 0.0),
        Cmd::C(bw - r * ARC, 0.0, bw, r * ARC, bw, r),
        Cmd::L(bw, ty - n),
        Cmd::C(bw, ty - n * 0.4, bw + tail * 0.5, ty - 1.5, tip_x, ty),
        Cmd::C(bw + tail * 0.5, ty + 1.5, bw, ty + n * 0.4, bw, ty + n),
        Cmd::L(bw, h - r),
        Cmd::C(bw, h - r * ARC, bw - r * ARC, h, bw - r, h),
        Cmd::L(r, h),
        Cmd::C(r * ARC, h, 0.0, h - r * ARC, 0.0, h - r),
        Cmd::L(0.0, r),
        Cmd::C(0.0, r * ARC, r * ARC, 0.0, r, 0.0),
        Cmd::Z,
    ];
    if left { mirror_x(commands, width) } else { commands }
}
/// `refreshCommands`: a circle inset by half a pixel.
pub fn refresh_commands(width: f64, height: f64) -> Vec<Cmd> {
    let (x, y) = (width / 2.0, height / 2.0);
    let r = x.min(y) - 0.5;
    let k = r * 0.552_284_749_8;
    vec![
        Cmd::M(x, y - r),
        Cmd::C(x + k, y - r, x + r, y - k, x + r, y),
        Cmd::C(x + r, y + k, x + k, y + r, x, y + r),
        Cmd::C(x - k, y + r, x - r, y + k, x - r, y),
        Cmd::C(x - r, y - k, x - k, y - r, x, y - r),
        Cmd::Z,
    ]
}

#[cfg_attr(not(test), allow(dead_code))]
fn round2(v: f64) -> f64 {
    super::geometry::js_round(v * 100.0) / 100.0
}

#[cfg_attr(not(test), allow(dead_code))]
fn fmt_num(v: f64) -> String {
    let v = round2(v);
    if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v}") }
}

#[cfg_attr(not(test), allow(dead_code))]
/// `toSvgPath`
pub fn to_svg_path(commands: &[Cmd]) -> String {
    commands
        .iter()
        .map(|c| {
            let op = match c {
                Cmd::M(..) => "M",
                Cmd::L(..) => "L",
                Cmd::C(..) => "C",
                Cmd::Z => "Z",
            };
            format!("{op}{}", c.values().into_iter().map(fmt_num).collect::<Vec<_>>().join(" "))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg_attr(not(test), allow(dead_code))]
/// `toPolygons`: flattens the commands into closed polygons.
pub fn to_polygons(commands: &[Cmd], segments: usize) -> Vec<Vec<(f64, f64)>> {
    let mut polygons: Vec<Vec<(f64, f64)>> = Vec::new();
    let (mut x, mut y) = (0.0, 0.0);
    for c in commands {
        match *c {
            Cmd::M(px, py) => {
                polygons.push(vec![(px, py)]);
                (x, y) = (px, py);
            }
            Cmd::L(px, py) => {
                if let Some(p) = polygons.last_mut() {
                    p.push((px, py));
                }
                (x, y) = (px, py);
            }
            Cmd::C(a, b, cc, d, e, g) => {
                if let Some(p) = polygons.last_mut() {
                    for step in 1..=segments {
                        let t = step as f64 / segments as f64;
                        let u = 1.0 - t;
                        p.push((
                            u * u * u * x + 3.0 * u * u * t * a + 3.0 * u * t * t * cc + t * t * t * e,
                            u * u * u * y + 3.0 * u * u * t * b + 3.0 * u * t * t * d + t * t * t * g,
                        ));
                    }
                }
                (x, y) = (e, g);
            }
            Cmd::Z => {}
        }
    }
    polygons
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn rail_silhouette_starts_and_ends_on_edge_and_mirrors() {
        let right = rail_commands(64.0, 300.0, false, 28.0, 20.0, false, 0.0);
        assert_eq!(right[0], Cmd::M(64.0, 0.0));
        match right[right.len() - 2] {
            Cmd::C(.., x, y) => assert_eq!((x, y), (64.0, 300.0)),
            other => panic!("{other:?}"),
        }
        assert_eq!(*right.last().unwrap(), Cmd::Z);
        assert_ne!(*rail_commands(64.0, 300.0, false, 28.0, 20.0, true, 0.0).last().unwrap(), Cmd::Z);
        let left = rail_commands(64.0, 300.0, true, 28.0, 20.0, false, 0.0);
        assert_eq!(left[0], Cmd::M(0.0, 0.0));
        assert!(to_svg_path(&right).starts_with("M64 0 C"));
    }

    #[::core::prelude::v1::test]
    fn handle_tab_is_flush_with_either_edge() {
        let right = peek_commands(10.0, 88.0, false, false, 6.0, 72.0);
        assert_eq!(right[0], Cmd::M(10.0, 8.0));
        assert_eq!(right[right.len() - 2], Cmd::L(10.0, 80.0));
        assert_eq!(*right.last().unwrap(), Cmd::Z);
        assert_ne!(*peek_commands(10.0, 88.0, false, true, 10.0, 88.0).last().unwrap(), Cmd::Z);
        assert_eq!(peek_commands(10.0, 88.0, true, false, 6.0, 72.0)[0], Cmd::M(0.0, 8.0));
    }

    #[::core::prelude::v1::test]
    fn bubble_tail_tip_lands_on_tail_y_clear_of_corners() {
        let tip = |cmds: &[Cmd]| {
            cmds.iter()
                .find_map(|c| match *c {
                    Cmd::C(_, _, _, _, 291.0, y) => Some(y),
                    _ => None,
                })
                .unwrap()
        };
        assert_eq!(tip(&bubble_commands(292.0, 160.0, false, 12.0, 90.0, 18.0, 18.0)), 90.0);
        assert_eq!(tip(&bubble_commands(292.0, 160.0, false, 12.0, 2.0, 18.0, 18.0)), 36.0);
        let left = bubble_commands(292.0, 160.0, true, 12.0, 90.0, 18.0, 18.0);
        assert!(left.iter().any(|c| matches!(*c, Cmd::C(_, _, _, _, x, y) if x == 1.0 && y == 90.0)));
    }

    #[::core::prelude::v1::test]
    fn floating_outline_is_closed_capsule() {
        let cmds = rail_commands(64.0, 300.0, false, 28.0, 20.0, false, 1.0);
        assert_eq!(cmds, rail_commands(64.0, 300.0, false, 28.0, 20.0, true, 1.0));
        assert_eq!(*cmds.last().unwrap(), Cmd::Z);
        assert_eq!(cmds[0], Cmd::M(64.0, 60.0));
        let points = &to_polygons(&cmds, 24)[0];
        let min = points.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
        let max = points.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
        assert_eq!((min, max), (28.0, 272.0));
    }
}
