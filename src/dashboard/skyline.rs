//! The 3D activity skyline (upstream `renderer/dashboard/activitySkyline3d.js`,
//! wired by `ensureSkylineController`, `renderSkylineToolLegend` and the 3D
//! branch of `renderActivity` in `dashboard.js`; `.dash-skyline-*` in
//! `dashboard.css`; the stage markup in `dashboard.html`).
//!
//! The same math as upstream's Canvas 2D renderer, painted with GPUI paths on
//! a `canvas`: a camera-space yaw/pitch perspective projection auto-fitted to
//! the iso preset, analytic back-face culling of the walls, a painter's sort
//! by camera depth, ray-cast hit testing of the painted polygons, drag orbit
//! with inertia, pan, wheel/pinch zoom, keyboard orbit, eased camera presets
//! and the column-wave entry, all advanced once per frame (`tick`).

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::model::{self, Metric};
use super::ui::{self, SegItem, SegSize};
use super::work::Overview;
use super::{Tip, compact, cost};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};

const MIN_PITCH: f64 = 0.22;
const MAX_PITCH: f64 = 1.34;
const MIN_ZOOM: f64 = 0.65;
const MAX_ZOOM: f64 = 2.35;

const MAX_H: f64 = 3.55;
const MIN_H: f64 = 0.52;
const PAD_H: f64 = 0.14;
const HALF_S: f64 = 0.39;
const PIVOT_Y: f64 = 1.2;
const MAX_PAN_X: f64 = 320.;
const MAX_PAN_Y: f64 = 200.;
const ORBIT_YAW_SPEED: f64 = 0.0055;
const ORBIT_PITCH_SPEED: f64 = 0.0048;

/// `.dash-skyline-hint` opacity transition.
const HINT_FADE_MS: f32 = 260.;

/// `CameraState`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera {
    pub yaw: f64,
    pub pitch: f64,
    pub zoom: f64,
    pub pan_x: f64,
    pub pan_y: f64,
}

/// `CAMERA_PRESETS`
pub fn preset(name: &str) -> Camera {
    match name {
        "skyline" => Camera { yaw: 0.22, pitch: 0.26, zoom: 1.12, pan_x: 0., pan_y: 0. },
        "top" => Camera { yaw: 0.04, pitch: 1.24, zoom: 1.0, pan_x: 0., pan_y: 0. },
        _ => Camera { yaw: 0.26, pitch: 0.54, zoom: 1.0, pan_x: 0., pan_y: 0. },
    }
}

/// `CRYSTAL_LEVELS[1..=4]`: `(topA, topB, zA, zB, xA, xB)`.
const CRYSTAL_LEVELS: [[f64; 6]; 4] = [
    [0.48, 0.30, 0.32, 0.14, 0.20, 0.08],
    [0.78, 0.54, 0.56, 0.28, 0.38, 0.18],
    [0.96, 0.80, 0.78, 0.44, 0.56, 0.30],
    [1.00, 0.92, 0.90, 0.58, 0.68, 0.38],
];

fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

/// `normalizeYaw(yaw)`
fn normalize_yaw(yaw: f64) -> f64 {
    let y = yaw % (std::f64::consts::PI * 2.);
    if !y.is_finite() {
        return 0.;
    }
    if y > std::f64::consts::PI {
        y - std::f64::consts::PI * 2.
    } else if y < -std::f64::consts::PI {
        y + std::f64::consts::PI * 2.
    } else {
        y
    }
}

/// `clampCamera(cam)`
pub fn clamp_camera(cam: Camera) -> Camera {
    let iso = preset("iso");
    let finite = |v: f64, fallback: f64| if v.is_finite() { v } else { fallback };
    let zoom = clamp(finite(cam.zoom, iso.zoom), MIN_ZOOM, MAX_ZOOM);
    let pan_scale = zoom.max(1.);
    let max_pan_x = (MAX_PAN_X * pan_scale).round();
    let max_pan_y = (MAX_PAN_Y * pan_scale).round();
    Camera {
        yaw: normalize_yaw(cam.yaw),
        pitch: clamp(finite(cam.pitch, iso.pitch), MIN_PITCH, MAX_PITCH),
        zoom,
        pan_x: clamp(finite(cam.pan_x, 0.), -max_pan_x, max_pan_x),
        pan_y: clamp(finite(cam.pan_y, 0.), -max_pan_y, max_pan_y),
    }
}

/// `applyOrbitDelta(cam, dx, dy)`: dragging right moves the front geometry
/// right, dragging down tilts downward (Three.js OrbitControls).
pub fn apply_orbit_delta(cam: Camera, dx: f64, dy: f64) -> (Camera, f64, f64) {
    let d_yaw = -dx * ORBIT_YAW_SPEED;
    let d_pitch = dy * ORBIT_PITCH_SPEED;
    (clamp_camera(Camera { yaw: cam.yaw + d_yaw, pitch: cam.pitch + d_pitch, ..cam }), d_yaw, d_pitch)
}

/// `projectUnit(...)`: unscaled camera-space perspective projection
/// `(x, y, depth, p)`.
fn project_unit(wx: f64, wy: f64, wz: f64, cam: &Camera, weeks: f64) -> (f64, f64, f64, f64) {
    let (sin_y, cos_y) = cam.yaw.sin_cos();
    let (sin_p, cos_p) = cam.pitch.sin_cos();
    let x1 = wx * cos_y - wz * sin_y;
    let z1 = wx * sin_y + wz * cos_y;
    let py = wy - PIVOT_Y;
    let y2 = py * cos_p - z1 * sin_p;
    let z2 = py * sin_p + z1 * cos_p;
    let cam_dist = (weeks * 2.2).max(96.);
    let depth = (cam_dist - z2).max(8.);
    let p = cam_dist / depth;
    (x1 * p, -y2 * p, depth, p)
}

/// `heroViewportFit(width, height, weeks)`: a fixed scale for the iso preset
/// centred on `(0, PIVOT_Y, 0)`, so a full orbit never wobbles.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fit {
    cx: f64,
    cy: f64,
    base_scale: f64,
}

fn hero_viewport_fit(width: f64, height: f64, weeks: f64) -> Fit {
    let (bx0, bx1) = (-weeks / 2. - 0.5, weeks / 2. + 0.5);
    let (bz0, bz1) = (-4.0, 4.0);
    let hero = preset("iso");
    let bounds = [
        [bx0, 0., bz0],
        [bx1, 0., bz0],
        [bx1, 0., bz1],
        [bx0, 0., bz1],
        [bx0, MAX_H, bz0],
        [bx1, MAX_H, bz0],
        [bx1, MAX_H, bz1],
        [bx0, MAX_H, bz1],
        [bx0, 0., 5.2],
        [bx1, 0., 5.2],
    ];
    let (mut min_x, mut max_x, mut min_y, mut max_y) =
        (f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY);
    for [x, y, z] in bounds {
        let (px_, py_, _, _) = project_unit(x, y, z, &hero, weeks);
        min_x = min_x.min(px_);
        max_x = max_x.max(px_);
        min_y = min_y.min(py_);
        max_y = max_y.max(py_);
    }
    let pad_x = (width * 0.04).min(20.);
    let pad_top = (height * 0.06).min(14.);
    let pad_bot = (height * 0.11).min(30.);
    let avail_w = (width - pad_x * 2.).max(40.);
    let avail_h = (height - pad_top - pad_bot).max(40.);
    let max_abs_x = min_x.abs().max(max_x.abs());
    let max_abs_y = min_y.abs().max(max_y.abs());
    let base_scale = ((avail_w * 0.5) / max_abs_x.max(1e-6)).min((avail_h * 0.5) / max_abs_y.max(1e-6));
    Fit { cx: width * 0.5, cy: pad_top + avail_h * 0.5, base_scale }
}

/// The viewport `projectPoint` fits into.
#[derive(Debug, Clone, Copy)]
struct Viewport {
    weeks: f64,
    fit: Fit,
}

impl Viewport {
    fn new(width: f64, height: f64, weeks: f64) -> Self {
        let width = width.max(1.);
        let height = height.max(1.);
        let weeks = weeks.max(1.);
        Self { weeks, fit: hero_viewport_fit(width, height, weeks) }
    }
}

/// A projected point (`projectPoint` output).
#[derive(Debug, Clone, Copy)]
struct Projected {
    x: f64,
    y: f64,
}

/// `projectPoint(wx, wy, wz, cam, viewport)`
fn project_point(wx: f64, wy: f64, wz: f64, cam: &Camera, vp: &Viewport) -> Projected {
    let (x, y, _, _) = project_unit(wx, wy, wz, cam, vp.weeks);
    let scale = vp.fit.base_scale * cam.zoom;
    Projected { x: vp.fit.cx + x * scale + cam.pan_x, y: vp.fit.cy + y * scale + cam.pan_y }
}

/// `visibleSideFaces(yaw)`: whether the `+z` and `+x` walls face the camera.
fn visible_side_faces(yaw: f64) -> (bool, bool) {
    (yaw.cos() >= 0., yaw.sin() >= 0.)
}

/// `cameraDepth(...)`: larger is farther.
fn camera_depth(wx: f64, wy: f64, wz: f64, cam: &Camera, weeks: f64) -> f64 {
    let (sin_y, cos_y) = cam.yaw.sin_cos();
    let (sin_p, cos_p) = cam.pitch.sin_cos();
    let z1 = wx * sin_y + wz * cos_y;
    let py = wy - PIVOT_Y;
    let z2 = py * sin_p + z1 * cos_p;
    (weeks * 2.2).max(96.) - z2
}

/// `pointInPolygon(px, py, polygon)`: ray casting.
pub fn point_in_polygon(px_: f64, py_: f64, polygon: &[[f64; 2]]) -> bool {
    if polygon.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut j = polygon.len() - 1;
    for i in 0..polygon.len() {
        let [xi, yi] = polygon[i];
        let [xj, yj] = polygon[j];
        let dy = if yj - yi == 0. { 1e-9 } else { yj - yi };
        if (yi > py_) != (yj > py_) && px_ < ((xj - xi) * (py_ - yi)) / dy + xi {
            inside = !inside;
        }
        j = i;
    }
    inside
}

type Rgb3 = [f64; 3];

fn rgb_of(triplet: u32) -> Rgb3 {
    [((triplet >> 16) & 0xff) as f64, ((triplet >> 8) & 0xff) as f64, (triplet & 0xff) as f64]
}

fn rgb_of_color(c: Rgba) -> Rgb3 {
    [(c.r * 255.).round() as f64, (c.g * 255.).round() as f64, (c.b * 255.).round() as f64]
}

/// `mixWhite(rgb, amount)`
fn mix_white(rgb: Rgb3, amount: f64) -> Rgb3 {
    let t = clamp(amount, 0., 1.);
    rgb.map(|c| (c + (255. - c) * t).round())
}

/// `scaleRgb(rgb, factor)`
fn scale_rgb(rgb: Rgb3, factor: f64) -> Rgb3 {
    rgb.map(|c| clamp(c * factor, 0., 255.).round())
}

/// `lerpRgb(a, b, t)`
fn lerp_rgb(a: Rgb3, b: Rgb3, t: f64) -> Rgb3 {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// `rgba(rgb, alpha)`
fn rgba(rgb: Rgb3, a: f64) -> Rgba {
    Rgba { r: (rgb[0] / 255.) as f32, g: (rgb[1] / 255.) as f32, b: (rgb[2] / 255.) as f32, a: clamp(a, 0., 1.) as f32 }
}

/// `readThemePalette()`
#[derive(Debug, Clone, PartialEq)]
struct Palette {
    is_light: bool,
    line: Rgb3,
    text: Rgb3,
    levels: [Rgb3; 5],
    bright_levels: [Rgb3; 5],
    bright4: Rgb3,
}

fn read_palette() -> Palette {
    let glass = rgb_of(theme::glass_rgb());
    let heat = [1, 2, 3, 4].map(|l| rgb_of(theme::chart_heat_rgb(l)));
    // `--chart-heat-bright-N-rgb` is only set for a custom chart colour (to the
    // heat ramp itself); otherwise the fallback lifts the ramp 18% to white.
    let custom_chart = theme::chart_rgb() != tm_core::theme_presets::DEFAULT_THEME.chart;
    let bright = heat.map(|h| if custom_chart { h } else { mix_white(h, 0.18) });
    let is_light = glass[0] * 0.299 + glass[1] * 0.587 + glass[2] * 0.114 > 140.;
    let zero = if is_light { [168., 178., 192.] } else { [48., 56., 68.] };
    Palette {
        is_light,
        line: rgb_of(theme::line_rgb()),
        text: rgb_of_color(theme::text()),
        levels: [zero, heat[0], heat[1], heat[2], heat[3]],
        bright_levels: [zero, bright[0], bright[1], bright[2], bright[3]],
        bright4: bright[3],
    }
}

/// `SkylineCellInput` (the enriched heatmap cell).
#[derive(Debug, Clone, PartialEq)]
pub struct Cell {
    pub date: String,
    pub col: usize,
    pub row: usize,
    pub intensity: u8,
    pub tokens: u64,
    pub cost: f64,
    /// `topClient`: id, label, colour.
    pub top: Option<(String, String, Rgba)>,
}

struct Tower {
    date: String,
    col: usize,
    wx: f64,
    wz: f64,
    current_h: f64,
    target_h: f64,
    current_rgb: Rgb3,
    target_rgb: Rgb3,
    delay_ms: f64,
    level: u8,
    active: bool,
    cell: Cell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragMode {
    Orbit,
    Pan,
}

struct Drag {
    mode: DragMode,
    button: MouseButton,
    moved: bool,
    down: (f64, f64),
    last: (f64, f64),
    last_move: Instant,
}

/// A painted hit target: its polygons (canvas-local), date and anchor.
type Target = (Vec<Vec<[f64; 2]>>, String, (f64, f64));

/// Delivers controller events to the Dashboard at a canvas origin.
type EmitFn = Rc<dyn Fn(Vec<Emit>, Point<Pixels>, &mut App)>;

/// What the stage reports to the Dashboard (`callbacks`).
enum Emit {
    /// `onHover(hit)`: a date and its anchor (canvas-local), or nothing.
    Hover(Option<(String, (f64, f64))>),
    /// `onSelect(cell)`
    Select(String),
    /// `onInteract()`
    Interact,
}

/// `createSkylineController` state.
pub struct Skyline {
    camera: Camera,
    target: Camera,
    preset_active: bool,
    vel_yaw: f64,
    vel_pitch: f64,
    drag: Option<Drag>,
    hovered: String,
    peak: String,
    weeks: f64,
    tool_mode: bool,
    reduced: bool,
    month_labels: Vec<(usize, String)>,
    by_date: HashMap<String, Tower>,
    order: Vec<String>,
    /// `lastPaintedTargets`: polygons (canvas-local), date, anchor.
    painted: Vec<Target>,
    width: f64,
    height: f64,
    palette: Palette,
    last_tick: Option<Instant>,
    /// What the last `setData` drew from.
    signature: Option<u64>,
    /// The Dashboard motion and period the last data arrived with.
    seen_motion: Option<(Option<Instant>, tm_core::PeriodKind)>,
    pointer_inside: bool,
    /// `skylineHintDismissed` and when it began to fade.
    hint_dismissed: Option<Instant>,
    focus: Option<FocusHandle>,
    /// `state.skylineColorMode === 'tool'`
    pub color_tool: bool,
}

impl Default for Skyline {
    fn default() -> Self {
        Self {
            camera: preset("iso"),
            target: preset("iso"),
            preset_active: true,
            vel_yaw: 0.,
            vel_pitch: 0.,
            drag: None,
            hovered: String::new(),
            peak: String::new(),
            weeks: 53.,
            tool_mode: false,
            reduced: false,
            month_labels: Vec::new(),
            by_date: HashMap::new(),
            order: Vec::new(),
            painted: Vec::new(),
            width: 640.,
            height: 312.,
            palette: read_palette(),
            last_tick: None,
            signature: None,
            seen_motion: None,
            pointer_inside: false,
            hint_dismissed: None,
            focus: None,
            color_tool: false,
        }
    }
}

thread_local! {
    static SKYLINE: Rc<RefCell<Skyline>> = Rc::new(RefCell::new(Skyline::default()));
}

fn controller() -> Rc<RefCell<Skyline>> {
    SKYLINE.with(Rc::clone)
}

impl Skyline {
    /// `resolveTargetColor(level, cell)`
    fn resolve_target_color(&self, level: u8, cell: &Cell) -> Rgb3 {
        if level == 0 {
            return self.palette.levels[0];
        }
        if self.tool_mode
            && let Some((_, _, color)) = &cell.top
        {
            let parsed = rgb_of_color(*color);
            let lift = if level >= 4 {
                0.16
            } else if level == 3 {
                0.06
            } else {
                0.
            };
            return if lift > 0. { mix_white(parsed, lift) } else { parsed };
        }
        self.palette.levels[level.clamp(1, 4) as usize]
    }

    /// `setData(data)`
    #[allow(clippy::too_many_arguments)]
    fn set_data(
        &mut self,
        cells: &[Cell],
        month_labels: Vec<(usize, String)>,
        weeks: usize,
        metric_cost: bool,
        tool_mode: bool,
        reduced: bool,
        animate_entry: bool,
    ) {
        self.palette = read_palette();
        self.weeks = if weeks > 0 {
            weeks as f64
        } else if cells.is_empty() {
            53.
        } else {
            cells.iter().map(|c| c.col).max().unwrap_or(0) as f64 + 1.
        };
        self.tool_mode = tool_mode;
        self.reduced = reduced;
        if reduced {
            self.vel_yaw = 0.;
            self.vel_pitch = 0.;
        }
        self.month_labels = month_labels;
        let value = |c: &Cell| if metric_cost { c.cost } else { c.tokens as f64 };
        let mut max_val = 0.;
        let mut max_date = String::new();
        for c in cells {
            if value(c) > max_val {
                max_val = value(c);
                max_date = c.date.clone();
            }
        }
        self.peak = max_date;
        let wave = animate_entry && !reduced;
        let weeks = self.weeks;
        let mut order = Vec::with_capacity(cells.len());
        for c in cells {
            let val = value(c);
            let level = c.intensity.min(4);
            let active = level > 0 || val > 0.;
            let ratio = if !active {
                0.
            } else if max_val > 0. && val > 0. {
                (val / max_val).min(1.)
            } else {
                (level as f64 / 4.).max(0.14)
            };
            let target_h = if active { MIN_H + ratio.powf(0.65) * (MAX_H - MIN_H) } else { PAD_H };
            let target_rgb = self.resolve_target_color(level, c);
            let wx = c.col as f64 + 0.5 - weeks / 2.;
            let wz = c.row as f64 + 0.5 - 3.5;
            let delay = (c.col as f64 / weeks.max(1.)) * 220.;
            match self.by_date.get_mut(&c.date) {
                None => {
                    self.by_date.insert(
                        c.date.clone(),
                        Tower {
                            date: c.date.clone(),
                            col: c.col,
                            wx,
                            wz,
                            current_h: if reduced || !wave { target_h } else { PAD_H },
                            target_h,
                            current_rgb: target_rgb,
                            target_rgb,
                            delay_ms: if wave { delay } else { 0. },
                            level,
                            active,
                            cell: c.clone(),
                        },
                    );
                }
                Some(entry) => {
                    entry.col = c.col;
                    entry.wx = wx;
                    entry.wz = wz;
                    entry.level = level;
                    entry.active = active;
                    entry.cell = c.clone();
                    entry.target_h = target_h;
                    entry.target_rgb = target_rgb;
                    if wave {
                        entry.current_h = PAD_H;
                        entry.delay_ms = delay;
                    }
                    if reduced {
                        entry.current_h = target_h;
                        entry.current_rgb = target_rgb;
                        entry.delay_ms = 0.;
                    }
                }
            }
            order.push(c.date.clone());
        }
        self.order = order;
        if !self.hovered.is_empty() && !self.order.contains(&self.hovered) {
            self.hovered.clear();
        }
    }

    /// `setPreset(name)`
    fn set_preset(&mut self, name: &str) -> Vec<Emit> {
        self.target = clamp_camera(preset(name));
        self.preset_active = true;
        self.vel_yaw = 0.;
        self.vel_pitch = 0.;
        let out = self.clear_hover();
        if self.reduced {
            self.camera = self.target;
        }
        out
    }

    /// `resetCamera()`
    fn reset_camera(&mut self) -> Vec<Emit> {
        self.set_preset("iso")
    }

    /// `clearHover()`
    fn clear_hover(&mut self) -> Vec<Emit> {
        self.hovered.clear();
        vec![Emit::Hover(None)]
    }

    /// `panLimits(zoom)`
    fn pan_limits(&self, zoom: f64) -> (f64, f64) {
        let z = zoom.max(1.);
        (
            (MAX_PAN_X * z).round().min((self.width * (0.42 + (z - 1.) * 0.52)).round()),
            (MAX_PAN_Y * z).round().min((self.height * (0.42 + (z - 1.) * 0.52)).round()),
        )
    }

    /// `zoomBy(delta)`
    fn zoom_by(&mut self, delta: f64) -> Vec<Emit> {
        let base = if self.preset_active { self.target } else { self.camera };
        let zoomed = clamp_camera(Camera { zoom: base.zoom + delta, ..base });
        let (lim_x, lim_y) = self.pan_limits(zoomed.zoom);
        self.target = clamp_camera(Camera {
            pan_x: clamp(zoomed.pan_x, -lim_x, lim_x),
            pan_y: clamp(zoomed.pan_y, -lim_y, lim_y),
            ..zoomed
        });
        self.preset_active = true;
        let out = self.clear_hover();
        if self.reduced {
            self.camera = self.target;
        }
        out
    }

    /// `tick(ts)`: one animation step; whether another frame is needed.
    fn tick(&mut self, now: Instant) -> bool {
        let dt_ms = match self.last_tick {
            Some(last) => (now.duration_since(last).as_secs_f64() * 1000.).clamp(4., 48.),
            None => 16.,
        };
        self.last_tick = Some(now);
        let dt = dt_ms / 16.667;
        let mut needs_more = false;
        if self.drag.is_none() {
            if self.preset_active {
                let (c, tg) = (self.camera, self.target);
                let dyaw = (tg.yaw - c.yaw).sin().atan2((tg.yaw - c.yaw).cos());
                let dpitch = tg.pitch - c.pitch;
                let dzoom = tg.zoom - c.zoom;
                let dpan_x = tg.pan_x - c.pan_x;
                let dpan_y = tg.pan_y - c.pan_y;
                if dyaw.abs() > 0.0012
                    || dpitch.abs() > 0.0012
                    || dzoom.abs() > 0.0012
                    || dpan_x.abs() > 0.4
                    || dpan_y.abs() > 0.4
                {
                    let ease = 1. - 0.8f64.powf(dt);
                    self.camera = clamp_camera(Camera {
                        yaw: c.yaw + dyaw * ease,
                        pitch: c.pitch + dpitch * ease,
                        zoom: c.zoom + dzoom * ease,
                        pan_x: c.pan_x + dpan_x * ease,
                        pan_y: c.pan_y + dpan_y * ease,
                    });
                    needs_more = true;
                } else {
                    self.camera = tg;
                }
            } else if self.vel_yaw.abs() > 0.0005 || self.vel_pitch.abs() > 0.0005 {
                let c = self.camera;
                self.camera =
                    clamp_camera(Camera { yaw: c.yaw + self.vel_yaw * dt, pitch: c.pitch + self.vel_pitch * dt, ..c });
                let damp = 0.84f64.powf(dt);
                self.vel_yaw *= damp;
                self.vel_pitch *= damp;
                if self.vel_yaw.abs() > 0.0005 || self.vel_pitch.abs() > 0.0005 {
                    needs_more = true;
                } else {
                    self.vel_yaw = 0.;
                    self.vel_pitch = 0.;
                }
            }
        }
        let h_ease = 1. - 0.82f64.powf(dt);
        let c_ease = 1. - 0.82f64.powf(dt);
        for date in &self.order {
            let Some(t) = self.by_date.get_mut(date) else { continue };
            if t.delay_ms > 0. {
                t.delay_ms = (t.delay_ms - dt_ms).max(0.);
                needs_more = true;
                continue;
            }
            let dh = t.target_h - t.current_h;
            if dh.abs() > 0.004 {
                t.current_h += dh * h_ease;
                needs_more = true;
            } else {
                t.current_h = t.target_h;
            }
            let dc = (t.target_rgb[0] - t.current_rgb[0]).abs()
                + (t.target_rgb[1] - t.current_rgb[1]).abs()
                + (t.target_rgb[2] - t.current_rgb[2]).abs();
            if dc > 1.5 {
                t.current_rgb = lerp_rgb(t.current_rgb, t.target_rgb, c_ease);
                needs_more = true;
            } else {
                t.current_rgb = t.target_rgb;
            }
        }
        if !(needs_more || self.drag.is_some()) {
            self.last_tick = None;
        }
        needs_more
    }

    /// `drawFrame()`, painted at `origin` (window coordinates).
    fn draw(&mut self, origin: Point<Pixels>, window: &mut Window, cx: &mut App) {
        let vp = Viewport::new(self.width, self.height, self.weeks);
        let cam = self.camera;
        let weeks = self.weeks;
        let palette = self.palette.clone();
        let hovered = self.by_date.get(&self.hovered).map(|t| (t.wx, t.wz, t.date.clone()));
        let proj = |wx: f64, wy: f64, wz: f64| project_point(wx, wy, wz, &cam, &vp);
        let pt = |p: Projected| [p.x, p.y];

        // 1. The hairline smoked-glass deck.
        let (bx0, bx1, bz0, bz1) = (-weeks / 2. - 0.5, weeks / 2. + 0.5, -4.0, 4.0);
        let deck = [proj(bx0, 0., bz0), proj(bx1, 0., bz0), proj(bx1, 0., bz1), proj(bx0, 0., bz1)].map(pt).to_vec();
        let (z_plus, x_plus) = visible_side_faces(cam.yaw);
        let deck_fill = if palette.is_light { rgba([18., 24., 38.], 0.028) } else { rgba([255., 255., 255.], 0.022) };
        fill_poly(
            window,
            origin,
            &deck,
            deck_fill.into(),
            Some((rgba(palette.line, if palette.is_light { 0.12 } else { 0.09 }), 0.7)),
        );
        // Week grid lines and the hover crosshair (inside the deck, so the
        // deck clip never cuts them).
        let grid = rgba(palette.line, if palette.is_light { 0.07 } else { 0.045 });
        let mut w = 0.;
        while w <= weeks {
            let wx = w - weeks / 2.;
            stroke_line(window, origin, &[pt(proj(wx, 0., -3.5)), pt(proj(wx, 0., 3.5))], grid, 0.6, false);
            w += 4.;
        }
        if let Some((hx, hz, _)) = &hovered {
            let (c0, c1, r0, r1) = (hx - 0.42, hx + 0.42, hz - 0.42, hz + 0.42);
            let hl: Background = rgba(palette.levels[3], 0.12).into();
            let row_strip = [
                proj(-weeks / 2., 0., r0),
                proj(weeks / 2., 0., r0),
                proj(weeks / 2., 0., r1),
                proj(-weeks / 2., 0., r1),
            ]
            .map(pt);
            let col_strip = [proj(c0, 0., -3.5), proj(c1, 0., -3.5), proj(c1, 0., 3.5), proj(c0, 0., 3.5)].map(pt);
            fill_poly(window, origin, &row_strip, hl, None);
            fill_poly(window, origin, &col_strip, hl, None);
        }

        // 2. The towers, back to front (`sortTowersBackToFront`).
        let mut sorted: Vec<(&Tower, f64)> = self
            .order
            .iter()
            .filter_map(|d| self.by_date.get(d))
            .map(|t| (t, camera_depth(t.wx, 0., t.wz, &cam, weeks)))
            .collect();
        sorted.sort_by(|a, b| b.1.total_cmp(&a.1));
        let has_hover = hovered.is_some();
        let mut painted = Vec::with_capacity(sorted.len());
        for (t, _) in sorted {
            let is_hovered = has_hover && t.date == self.hovered;
            let is_dimmed = has_hover && !is_hovered;
            let is_peak = !self.peak.is_empty() && t.date == self.peak && t.active;
            let lift = if is_hovered { if t.active { 0.24 } else { 0.08 } } else { 0. };
            let h = t.current_h + lift;
            let (x0, x1, z0, z1) = (t.wx - HALF_S, t.wx + HALF_S, t.wz - HALF_S, t.wz + HALF_S);
            let t0 = proj(x0, h, z0);
            let t1 = proj(x1, h, z0);
            let t2 = proj(x1, h, z1);
            let t3 = proj(x0, h, z1);
            let b0 = proj(x0, 0., z0);
            let b1 = proj(x1, 0., z0);
            let b2 = proj(x1, 0., z1);
            let b3 = proj(x0, 0., z1);
            let top_poly = vec![pt(t0), pt(t1), pt(t2), pt(t3)];
            let z_poly =
                if z_plus { vec![pt(t3), pt(t2), pt(b2), pt(b3)] } else { vec![pt(t0), pt(t1), pt(b1), pt(b0)] };
            let x_poly =
                if x_plus { vec![pt(t1), pt(t2), pt(b2), pt(b1)] } else { vec![pt(t0), pt(t3), pt(b3), pt(b0)] };
            let alpha_scale = if is_dimmed { if t.active { 0.38 } else { 0.32 } } else { 1. };

            if !t.active {
                let pad = if palette.is_light { [100., 115., 135.] } else { [255., 255., 255.] };
                let pad_za = (if palette.is_light { 0.045 } else { 0.024 }) * alpha_scale;
                let pad_xa = (if palette.is_light { 0.028 } else { 0.015 }) * alpha_scale;
                let pad_top_a = (if palette.is_light { 0.085 } else { 0.045 }) * alpha_scale;
                let pad_stroke_a = (if is_hovered {
                    0.45
                } else if palette.is_light {
                    0.08
                } else {
                    0.06
                }) * alpha_scale;
                fill_poly(window, origin, &z_poly, rgba(pad, pad_za).into(), None);
                fill_poly(window, origin, &x_poly, rgba(pad, pad_xa).into(), None);
                fill_poly(
                    window,
                    origin,
                    &top_poly,
                    rgba(pad, pad_top_a).into(),
                    Some((rgba(palette.line, pad_stroke_a), if is_hovered { 0.9 } else { 0.4 })),
                );
                let cap = proj(t.wx, h, t.wz);
                painted.push((vec![top_poly], t.date.clone(), (cap.x, cap.y)));
                continue;
            }

            let lvl = t.level.clamp(1, 4) as usize;
            let [top_a0, top_b0, za, zb, xa, xb] = CRYSTAL_LEVELS[lvl - 1];
            let base = t.current_rgb.map(f64::round);
            let z_grad = gradient(
                &z_poly,
                z_poly[0],
                z_poly[3],
                rgba(scale_rgb(base, 0.94), za * alpha_scale),
                rgba(scale_rgb(base, 0.88), zb * alpha_scale),
            );
            fill_poly(window, origin, &z_poly, z_grad, None);
            let x_grad = gradient(
                &x_poly,
                x_poly[0],
                x_poly[3],
                rgba(scale_rgb(base, 0.78), xa * alpha_scale),
                rgba(scale_rgb(base, 0.72), xb * alpha_scale),
            );
            fill_poly(window, origin, &x_poly, x_grad, None);
            let base_bright = if !self.tool_mode { palette.bright_levels[lvl] } else { mix_white(base, 0.22) };
            let top_bright = if is_hovered { mix_white(base_bright, 0.28) } else { base_bright };
            let top_a = (if is_hovered { (top_a0 + 0.1).min(1.) } else { top_a0 }) * alpha_scale;
            let top_b = (if is_hovered { (top_b0 + 0.1).min(1.) } else { top_b0 }) * alpha_scale;
            let top_grad = gradient(&top_poly, pt(t0), pt(t2), rgba(top_bright, top_a), rgba(base, top_b));
            fill_poly(window, origin, &top_poly, top_grad, None);

            if t.level >= 3 || is_hovered || is_peak {
                let (ra, rm, rb) = match (z_plus, x_plus) {
                    (true, true) => (t3, t2, t1),
                    (true, false) => (t2, t3, t0),
                    (false, true) => (t0, t1, t2),
                    (false, false) => (t1, t0, t3),
                };
                let color = if is_hovered {
                    rgba([255., 255., 255.], 0.92)
                } else {
                    rgba([255., 255., 255.], (if t.level == 4 || is_peak { 0.72 } else { 0.48 }) * alpha_scale)
                };
                stroke_line(
                    window,
                    origin,
                    &[pt(ra), pt(rm), pt(rb)],
                    color,
                    if is_hovered { 1.15 } else { 0.65 },
                    false,
                );
                if is_hovered {
                    stroke_line(window, origin, &top_poly, rgba(palette.bright4, 0.9), 1.0, true);
                }
            }
            let cap = proj(t.wx, h, t.wz);
            let anchor_y = t0.y.min(t1.y).min(t2.y).min(t3.y);
            painted.push((vec![top_poly, z_poly, x_poly], t.date.clone(), (cap.x, anchor_y)));
        }
        self.painted = painted;

        // 3. Floor month labels along whichever z edge sits lower on screen.
        let mid_plus = proj(0., 0., bz1 + 0.85);
        let mid_minus = proj(0., 0., bz0 - 0.85);
        let label_z = if mid_plus.y >= mid_minus.y { bz1 + 1.0 } else { bz0 - 1.0 };
        let hovered_month = hovered.as_ref().map(|(_, _, d)| d.get(..7).unwrap_or(d).to_string());
        let mut projected: Vec<(&(usize, String), Projected)> =
            self.month_labels.iter().map(|m| (m, proj(m.0 as f64 + 1.5 - weeks / 2., 0., label_z))).collect();
        if projected.len() >= 2 && projected[0].1.x > projected[projected.len() - 1].1.x {
            projected.reverse();
        }
        let size = ts(10.);
        let mut last_x = f64::NEG_INFINITY;
        for ((_, ym), p) in projected {
            if p.x - last_x < 30. {
                continue;
            }
            last_x = p.x;
            let active = hovered_month.as_deref() == Some(ym.as_str());
            let color = if active {
                rgba(palette.text, 0.94)
            } else {
                rgba(palette.line, if palette.is_light { 0.56 } else { 0.44 })
            };
            paint_label(window, cx, &super::month_label(ym), origin, p.x, p.y, size, color);
        }
    }

    /// `hitTestPolygons(px, py, lastPaintedTargets)`: the topmost (last
    /// painted) target under the point.
    fn hit(&self, x: f64, y: f64) -> Option<(String, (f64, f64))> {
        self.painted.iter().rev().find_map(|(polys, date, anchor)| {
            polys.iter().any(|p| point_in_polygon(x, y, p)).then(|| (date.clone(), *anchor))
        })
    }

    /// `emitHoverAt(ev)`
    fn hover_at(&mut self, x: f64, y: f64) -> Vec<Emit> {
        let hit = self.hit(x, y);
        let next = hit.as_ref().map(|(d, _)| d.clone()).unwrap_or_default();
        if next != self.hovered {
            self.hovered = next;
        }
        vec![Emit::Hover(hit)]
    }

    /// `onPointerDown(ev)`
    fn pointer_down(&mut self, x: f64, y: f64, button: MouseButton, shift: bool) -> Vec<Emit> {
        if self.drag.is_some() {
            return Vec::new();
        }
        let is_pan =
            matches!(button, MouseButton::Right | MouseButton::Middle) || (button == MouseButton::Left && shift);
        if !is_pan && button != MouseButton::Left {
            return Vec::new();
        }
        self.drag = Some(Drag {
            mode: if is_pan { DragMode::Pan } else { DragMode::Orbit },
            button,
            moved: false,
            down: (x, y),
            last: (x, y),
            last_move: Instant::now(),
        });
        self.preset_active = false;
        self.vel_yaw = 0.;
        self.vel_pitch = 0.;
        self.hovered.clear();
        vec![Emit::Hover(None)]
    }

    /// `onPointerMove(ev)` while dragging.
    fn drag_move(&mut self, x: f64, y: f64) -> Vec<Emit> {
        let mut out = Vec::new();
        let Some(drag) = self.drag.as_mut() else { return out };
        let (dx, dy) = (x - drag.last.0, y - drag.last.1);
        drag.last = (x, y);
        drag.last_move = Instant::now();
        if !drag.moved && (x - drag.down.0).hypot(y - drag.down.1) >= 4. {
            drag.moved = true;
            out.push(Emit::Interact);
        }
        let mode = drag.mode;
        let c = self.camera;
        if mode == DragMode::Pan {
            let (lim_x, lim_y) = self.pan_limits(c.zoom);
            self.camera = clamp_camera(Camera {
                pan_x: clamp(c.pan_x + dx, -lim_x, lim_x),
                pan_y: clamp(c.pan_y + dy, -lim_y, lim_y),
                ..c
            });
            self.vel_yaw = 0.;
            self.vel_pitch = 0.;
        } else {
            let (cam, d_yaw, d_pitch) = apply_orbit_delta(c, dx, dy);
            self.camera = cam;
            self.vel_yaw = if self.reduced { 0. } else { d_yaw * 0.42 };
            self.vel_pitch = if self.reduced { 0. } else { d_pitch * 0.38 };
        }
        out
    }

    /// `onPointerUp(ev)`; `dblclick` when it ends a double click.
    fn pointer_up(&mut self, x: f64, y: f64, button: MouseButton, click_count: usize) -> Vec<Emit> {
        let mut out = Vec::new();
        let Some(drag) = self.drag.take_if(|d| d.button == button) else { return out };
        if drag.last_move.elapsed() > Duration::from_millis(55) {
            self.vel_yaw = 0.;
            self.vel_pitch = 0.;
        }
        if !drag.moved && drag.mode == DragMode::Orbit {
            if let Some((date, _)) = self.hit(x, y) {
                out.push(Emit::Select(date));
            }
            out.extend(self.hover_at(x, y));
        }
        if button == MouseButton::Left && click_count == 2 {
            // `onDblClick`
            out.push(Emit::Interact);
            out.extend(self.reset_camera());
        }
        out
    }

    /// `onPointerLeave()`
    fn pointer_leave(&mut self) -> Vec<Emit> {
        if self.drag.is_some() {
            return Vec::new();
        }
        self.hovered.clear();
        vec![Emit::Hover(None)]
    }

    /// `onWheel(ev)` with DOM deltas (`deltaY > 0` scrolls down) in pixels.
    /// `None` when the stage leaves the wheel to the page.
    fn wheel(&mut self, dx: f64, dy: f64, ctrl: bool, meta: bool, shift: bool) -> Option<Vec<Emit>> {
        let base = if self.preset_active { self.target } else { self.camera };
        let mut out = vec![Emit::Interact];
        if ctrl || meta {
            let coeff = if ctrl && !meta { 0.01 } else { 0.0038 };
            let delta = clamp(-dy * coeff, -0.18, 0.18);
            self.zoom_to(base, delta);
            out.extend(self.clear_hover());
            return Some(out);
        }
        let zoomed_in = base.zoom > 1.02;
        let horizontal = dx.abs() > dy.abs() && dx.abs() > 0.;
        let shift_pan = shift && (dx.abs() > 0. || dy.abs() > 0.);
        if !(zoomed_in || horizontal || shift_pan) {
            return None;
        }
        let shift_axis = shift && dx.abs() == 0.;
        let px_ = if shift_axis { -dy } else { -dx };
        let py_ = if zoomed_in && !shift_axis { -dy } else { 0. };
        let (lim_x, lim_y) = self.pan_limits(base.zoom);
        self.target = clamp_camera(Camera {
            pan_x: clamp(base.pan_x + px_, -lim_x, lim_x),
            pan_y: clamp(base.pan_y + py_, -lim_y, lim_y),
            ..base
        });
        self.preset_active = false;
        self.vel_yaw = 0.;
        self.vel_pitch = 0.;
        self.camera = self.target;
        out.extend(self.clear_hover());
        Some(out)
    }

    /// The ctrl/meta-wheel zoom step (`targetCamera` applied at once).
    fn zoom_to(&mut self, base: Camera, delta: f64) {
        let zoomed = clamp_camera(Camera { zoom: base.zoom + delta, ..base });
        let (lim_x, lim_y) = self.pan_limits(zoomed.zoom);
        self.target = clamp_camera(Camera {
            pan_x: clamp(zoomed.pan_x, -lim_x, lim_x),
            pan_y: clamp(zoomed.pan_y, -lim_y, lim_y),
            ..zoomed
        });
        self.preset_active = false;
        self.camera = self.target;
    }

    /// `onKeyDown(ev)`: arrows orbit (shift: pan), +/- zoom, 0 resets.
    fn key(&mut self, key: &str, shift: bool, other_mods: bool) -> Option<Vec<Emit>> {
        if other_mods || self.drag.is_some() {
            return None;
        }
        let dx = match key {
            "left" => -18.,
            "right" => 18.,
            _ => 0.,
        };
        let dy = match key {
            "up" => -18.,
            "down" => 18.,
            _ => 0.,
        };
        if dx == 0. && dy == 0. && !["+", "=", "-", "0"].contains(&key) {
            return None;
        }
        let mut out = vec![Emit::Interact];
        if key == "0" {
            out.extend(self.reset_camera());
            return Some(out);
        }
        if dx == 0. && dy == 0. {
            out.extend(self.zoom_by(if key == "-" { -0.15 } else { 0.15 }));
            return Some(out);
        }
        let base = if self.preset_active { self.target } else { self.camera };
        let (lim_x, lim_y) = self.pan_limits(base.zoom);
        self.camera = if shift {
            clamp_camera(Camera {
                pan_x: clamp(base.pan_x + dx, -lim_x, lim_x),
                pan_y: clamp(base.pan_y + dy, -lim_y, lim_y),
                ..base
            })
        } else {
            apply_orbit_delta(base, dx, dy).0
        };
        self.target = self.camera;
        self.preset_active = false;
        self.vel_yaw = 0.;
        self.vel_pitch = 0.;
        out.extend(self.clear_hover());
        Some(out)
    }
}

/// `fillPoly(pts, fillStyle, strokeStyle, lineWidth)`
fn fill_poly(
    window: &mut Window,
    origin: Point<Pixels>,
    pts: &[[f64; 2]],
    fill: Background,
    stroke: Option<(Rgba, f64)>,
) {
    if pts.len() < 3 {
        return;
    }
    let at = |p: [f64; 2]| point(origin.x + px(p[0] as f32), origin.y + px(p[1] as f32));
    let mut builder = PathBuilder::fill();
    builder.move_to(at(pts[0]));
    for p in &pts[1..] {
        builder.line_to(at(*p));
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, fill);
    }
    if let Some((color, width)) = stroke {
        stroke_line(window, origin, pts, color, width, true);
    }
}

/// `ctx.stroke()` of an open (or closed) polyline.
fn stroke_line(window: &mut Window, origin: Point<Pixels>, pts: &[[f64; 2]], color: Rgba, width: f64, close: bool) {
    if pts.len() < 2 {
        return;
    }
    let at = |p: [f64; 2]| point(origin.x + px(p[0] as f32), origin.y + px(p[1] as f32));
    let mut builder = PathBuilder::stroke(px(width as f32));
    builder.move_to(at(pts[0]));
    for p in &pts[1..] {
        builder.line_to(at(*p));
    }
    if close {
        builder.line_to(at(pts[0]));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// `ctx.createLinearGradient(a, b)` with stops at 0 and 1, expressed as the
/// GPUI gradient GPUI paints over the polygon's bounding box: the angle is
/// chosen so the shader's aspect-warped direction runs along `a → b`, and
/// the stops sit where `a` and `b` project on it.
fn gradient(poly: &[[f64; 2]], a: [f64; 2], b: [f64; 2], from: Rgba, to: Rgba) -> Background {
    let (mut min_x, mut min_y, mut max_x, mut max_y) =
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in poly {
        min_x = min_x.min(p[0]);
        min_y = min_y.min(p[1]);
        max_x = max_x.max(p[0]);
        max_y = max_y.max(p[1]);
    }
    let (w, h) = (max_x - min_x, max_y - min_y);
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    if w < 1e-6 || h < 1e-6 || dx.hypot(dy) < 1e-6 {
        return from.into();
    }
    // Undo the shader's "expand the short side" warp.
    let pre = if w > h { (dx, dy * w / h) } else { (dx * h / w, dy) };
    let angle = pre.0.atan2(-pre.1).to_degrees();
    let dir = {
        let len = pre.0.hypot(pre.1);
        let (mut x, mut y) = (pre.0 / len, pre.1 / len);
        if w > h {
            y *= h / w;
        } else {
            x *= w / h;
        }
        (x, y)
    };
    let extent = if dir.0.abs() > dir.1.abs() { w } else { h };
    let len = dir.0.hypot(dir.1);
    let (cx, cy) = (min_x + w / 2., min_y + h / 2.);
    let s = |p: [f64; 2]| ((p[0] - cx) * dir.0 + (p[1] - cy) * dir.1) / (len * extent) + 0.5;
    let (sa, sb) = (s(a), s(b));
    if (sb - sa).abs() < 1e-6 {
        return from.into();
    }
    linear_gradient(angle as f32, linear_color_stop(from, sa as f32), linear_color_stop(to, sb as f32))
}

/// `ctx.fillText` with `500 10px`, centred on `(x, y)` (`textBaseline:
/// middle`).
#[allow(clippy::too_many_arguments)]
fn paint_label(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    x: f64,
    y: f64,
    size: Pixels,
    color: Rgba,
) {
    if text.is_empty() {
        return;
    }
    let run = TextRun {
        len: text.len(),
        font: Font { family: theme::ui_font(), weight: FontWeight::MEDIUM, ..Font::default() },
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None);
    let line_height = size * 1.2;
    let at = point(origin.x + px(x as f32) - shaped.width / 2., origin.y + px(y as f32) - line_height / 2.);
    let _ = shaped.paint(at, line_height, TextAlign::Left, None, window, cx);
}

/// Day tooltip content (`showHeatTooltip(date, day)`).
fn heat_tip(date: &str, day: Option<&(u64, f64, u64)>, top: Option<&(String, String, Rgba)>) -> Tip {
    let mut tip = Tip { head: Some(super::long_date(date)), ..Tip::default() };
    match day {
        Some((tokens, _, _)) => {
            tip.rows.push((None, t("dashboard.heatmap.tokens").to_string(), compact(*tokens as f64)))
        }
        None => tip.subs.push(t("dashboard.noRecord").to_string()),
    }
    let (usd, missing) = day.map(|d| (d.1, d.2)).unwrap_or((0., 0));
    if usd > 0. || missing > 0 {
        tip.rows.push((None, t("dashboard.heatmap.cost").to_string(), cost(usd, missing)));
    }
    if let Some((_, label, color)) = top {
        tip.rows.push((Some(ui::display_color(*color)), t("dashboard.ledger.topTool").to_string(), label.clone()));
    }
    if missing > 0 {
        tip.subs.push(t_with("usage.excludedFromCost", &[("tokens", &super::exact(missing))]).to_string());
    }
    tip
}

/// A stable hash of what `setData` reads.
fn data_signature(
    cells: &[Cell],
    weeks: usize,
    metric_cost: bool,
    tool: bool,
    reduced: bool,
    palette: &Palette,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (weeks, metric_cost, tool, reduced).hash(&mut h);
    format!("{palette:?}").hash(&mut h);
    for c in cells {
        (&c.date, c.col, c.row, c.intensity, c.tokens, c.cost.to_bits()).hash(&mut h);
        c.top.as_ref().map(|(id, label, _)| (id, label)).hash(&mut h);
    }
    h.finish()
}

impl TokenMonitor {
    /// `#dashSkylineStage`: the 3D stage view of the activity card.
    pub(super) fn render_dashboard_skyline(
        &mut self,
        o: &Overview,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ctl = controller();
        let today = tm_collector::graph::local_today_key();
        let start = {
            use chrono::Datelike;
            let end = chrono::NaiveDate::parse_from_str(&today, "%Y-%m-%d").unwrap_or_default();
            let months = end.year() * 12 + end.month0() as i32 - 11;
            format!("{:04}-{:02}-01", months.div_euclid(12), months.rem_euclid(12) + 1)
        };
        let metric_cost = self.dashboard.heatmap_metric == Metric::Cost;
        let heat = model::contrib_heatmap(&o.history_daily, &start, &today, metric_cost);
        // `state.dayMap` with the ledger's `topClient`.
        let ledger_rows = {
            let rows = model::filter_trend_daily(&o.history_daily, model::Axis::Client, &Default::default());
            model::build_daily_ledger(&rows, model::Axis::Client)
        };
        let ledger_dates: HashSet<String> = ledger_rows.iter().map(|r| r.date.clone()).collect();
        let top_by_date: HashMap<String, (String, String, Rgba)> = ledger_rows
            .into_iter()
            .filter_map(|r| r.top.map(|top| (r.date, (top.id.clone(), top.label, ui::client_color(&top.id)))))
            .collect();
        let day_map: HashMap<String, (u64, f64, u64)> = o
            .history_daily
            .iter()
            .map(|d| (d.date.get(..10).unwrap_or(&d.date).to_string(), (d.tokens, d.cost, d.unpriced)))
            .collect();
        let cells: Vec<Cell> = heat
            .cells
            .iter()
            .map(|c| {
                let day = day_map.get(&c.date);
                Cell {
                    date: c.date.clone(),
                    col: c.col,
                    row: c.row,
                    intensity: c.intensity,
                    tokens: day.map(|d| d.0).unwrap_or(c.tokens),
                    cost: day.map(|d| d.1).unwrap_or(c.cost),
                    top: top_by_date.get(&c.date).cloned(),
                }
            })
            .collect();

        let reduced = theme::reduce_motion();
        let (tool_mode, hint_opacity, legend) = {
            let mut s = ctl.borrow_mut();
            let tool_mode = s.color_tool;
            // `state.motion === 'entry'`: a fresh Dashboard motion on the same
            // period (open, tab or stage switch); a period switch updates.
            let motion = (self.dashboard.motion_started, self.dashboard.period);
            let entry = match s.seen_motion {
                None => true,
                Some((seen, period)) => seen != motion.0 && period == motion.1,
            };
            s.seen_motion = Some(motion);
            let palette = read_palette();
            let signature = data_signature(&cells, heat.weeks, metric_cost, tool_mode, reduced, &palette);
            if entry || s.signature != Some(signature) {
                s.signature = Some(signature);
                s.set_data(&cells, heat.month_labels.clone(), heat.weeks, metric_cost, tool_mode, reduced, entry);
            }
            if s.focus.is_none() {
                s.focus = Some(cx.focus_handle());
            }
            let hint_opacity = match s.hint_dismissed {
                None => 0.4,
                Some(at) => {
                    let p = at.elapsed().as_secs_f32() * 1000. / HINT_FADE_MS;
                    if p < 1. {
                        super::request_frame(cx);
                    }
                    0.4 * (1. - p.min(1.))
                }
            };
            (tool_mode, hint_opacity, skyline_tool_legend(&cells, tool_mode))
        };
        let focus = ctl.borrow().focus.clone()?;

        // The Dashboard side of the controller's callbacks.
        let entity = cx.entity().downgrade();
        let emit: EmitFn = Rc::new({
            let ctl = ctl.clone();
            move |events: Vec<Emit>, origin: Point<Pixels>, cx: &mut App| {
                if events.is_empty() {
                    return;
                }
                let _ = entity.update(cx, |this, cx| {
                    for event in events {
                        match event {
                            Emit::Hover(Some((date, (ax, ay)))) => {
                                if this.dashboard.tab != super::Tab::Activity
                                    || this.settings.dashboard.stage_view != "3d"
                                {
                                    continue;
                                }
                                let key = format!("skyline:{date}");
                                let tip = heat_tip(&date, day_map.get(&date), top_by_date.get(&date));
                                this.dashboard.hover = Some((key, tip));
                                // `anchorRect`: an 8px box around the cap.
                                this.dashboard.hover_at =
                                    point(origin.x + px(ax as f32 - 4.), origin.y + px(ay as f32 - 2.));
                            }
                            Emit::Hover(None) => {
                                if this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("skyline:")) {
                                    this.dashboard.hover = None;
                                }
                            }
                            Emit::Select(date) => {
                                if ledger_dates.contains(&date) {
                                    this.dashboard.drawer =
                                        Some(super::Drawer::Day { date, axis: model::Axis::Client });
                                }
                            }
                            Emit::Interact => {
                                // `dismissSkylineHint()`
                                let mut s = ctl.borrow_mut();
                                if s.hint_dismissed.is_none() {
                                    s.hint_dismissed = Some(Instant::now());
                                }
                            }
                        }
                    }
                    cx.notify();
                });
            }
        });

        let paint_ctl = ctl.clone();
        let paint_emit = emit.clone();
        let paint_focus = focus.clone();
        let stage = canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                let origin = bounds.origin;
                let needs_more = {
                    let mut s = paint_ctl.borrow_mut();
                    s.width = f64::from(f32::from(bounds.size.width)).round().max(1.);
                    s.height = f64::from(f32::from(bounds.size.height)).round().max(1.);
                    let more = if s.reduced { false } else { s.tick(Instant::now()) };
                    s.draw(origin, window, cx);
                    let cursor = match s.drag.as_ref().map(|d| d.mode) {
                        // `.is-dragging` grabbing; `.is-panning` has no
                        // `move` cursor in GPUI, so it keeps the grip.
                        Some(_) => CursorStyle::ClosedHand,
                        None => CursorStyle::OpenHand,
                    };
                    window.set_cursor_style(cursor, &hitbox);
                    more || s.drag.is_some()
                };
                if needs_more {
                    window.request_animation_frame();
                }
                let local = move |p: Point<Pixels>| {
                    (f64::from(f32::from(p.x - origin.x)), f64::from(f32::from(p.y - origin.y)))
                };

                // `pointerdown`
                let (c, e, h, f) = (paint_ctl.clone(), paint_emit.clone(), hitbox.clone(), paint_focus.clone());
                window.on_mouse_event(move |ev: &MouseDownEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !h.is_hovered(window) {
                        return;
                    }
                    window.focus(&f, cx);
                    let (x, y) = local(ev.position);
                    let out = c.borrow_mut().pointer_down(x, y, ev.button, ev.modifiers.shift);
                    e(out, origin, cx);
                    window.refresh();
                });
                // `pointermove` (captured while dragging) / `pointerleave`
                let (c, e, h) = (paint_ctl.clone(), paint_emit.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let (x, y) = local(ev.position);
                    let dragging = c.borrow().drag.is_some();
                    let out = if dragging {
                        c.borrow_mut().drag_move(x, y)
                    } else if h.is_hovered(window) {
                        c.borrow_mut().pointer_inside = true;
                        let before = c.borrow().hovered.clone();
                        let out = c.borrow_mut().hover_at(x, y);
                        if before == c.borrow().hovered {
                            return;
                        }
                        out
                    } else {
                        let mut s = c.borrow_mut();
                        if !std::mem::take(&mut s.pointer_inside) {
                            return;
                        }
                        s.pointer_leave()
                    };
                    e(out, origin, cx);
                    window.refresh();
                });
                // `pointerup` / `pointercancel`
                let (c, e) = (paint_ctl.clone(), paint_emit.clone());
                window.on_mouse_event(move |ev: &MouseUpEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || c.borrow().drag.is_none() {
                        return;
                    }
                    let (x, y) = local(ev.position);
                    let out = c.borrow_mut().pointer_up(x, y, ev.button, ev.click_count);
                    e(out, origin, cx);
                    window.refresh();
                });
                // `wheel`
                let (c, e, h) = (paint_ctl.clone(), paint_emit.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !h.is_hovered(window) {
                        return;
                    }
                    // DOM wheel deltas run opposite to GPUI's scroll deltas;
                    // line deltas use `deltaMode === 1` (16px).
                    let (dx, dy) = match ev.delta {
                        ScrollDelta::Pixels(d) => (-f64::from(f32::from(d.x)), -f64::from(f32::from(d.y))),
                        ScrollDelta::Lines(d) => (-f64::from(d.x) * 16., -f64::from(d.y) * 16.),
                    };
                    let m = ev.modifiers;
                    let Some(out) = c.borrow_mut().wheel(dx, dy, m.control, m.platform, m.shift) else { return };
                    cx.stop_propagation();
                    e(out, origin, cx);
                    window.refresh();
                });
                // A trackpad pinch (Chromium's ctrl+wheel zoom).
                let (c, e, h) = (paint_ctl.clone(), paint_emit.clone(), hitbox.clone());
                window.on_mouse_event(move |ev: &PinchEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble || !h.is_hovered(window) {
                        return;
                    }
                    let out = {
                        let mut s = c.borrow_mut();
                        let base = if s.preset_active { s.target } else { s.camera };
                        s.zoom_to(base, clamp(f64::from(ev.delta), -0.18, 0.18));
                        let mut out = vec![Emit::Interact];
                        out.extend(s.clear_hover());
                        out
                    };
                    cx.stop_propagation();
                    e(out, origin, cx);
                    window.refresh();
                });
            },
        )
        .size_full();

        let key_ctl = ctl.clone();
        let key_emit = emit.clone();
        let host = div()
            .id("dash-skyline-canvas")
            .test_support()
            .absolute()
            .inset_0()
            .track_focus(&focus)
            .on_key_down(move |ev: &KeyDownEvent, window, cx| {
                let k = &ev.keystroke;
                let key = match k.key_char.as_deref() {
                    Some(c @ ("+" | "=" | "-" | "0")) => c.to_string(),
                    _ => k.key.clone(),
                };
                let m = k.modifiers;
                let Some(out) = key_ctl.borrow_mut().key(&key, m.shift, m.control || m.platform || m.alt) else {
                    return;
                };
                cx.stop_propagation();
                // Keys only clear the hover, so no anchor origin is needed.
                key_emit(out, point(px(0.), px(0.)), cx);
                window.refresh();
            })
            .child(stage);

        let color_seg = ui::seg(
            "dash-skyline-color",
            [(false, "heat", "dashboard.skyline.colorHeat"), (true, "tool", "dashboard.skyline.colorTool")]
                .into_iter()
                .map(|(tool, id, key)| {
                    SegItem::new(format!("dash-skyline-color-{id}"), t(key), tool_mode == tool).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            let ctl = controller();
                            if ctl.borrow().color_tool == tool {
                                return;
                            }
                            ctl.borrow_mut().color_tool = tool;
                            if this.dashboard.hover.as_ref().is_some_and(|(k, _)| k.starts_with("skyline:")) {
                                this.dashboard.hover = None;
                            }
                            cx.notify();
                        },
                    ))
                })
                .collect(),
            SegSize::Xs,
        );
        let reset_emit = emit.clone();
        let reset = div()
            .id("dash-skyline-reset")
            .test_support()
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.085))
            .bg(alpha(theme::overlay_rgb(), 0.045))
            .text_color(theme::readable_muted())
            .text_size(px(11.))
            .line_height(relative(1.))
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()).bg(alpha(theme::overlay_rgb(), 0.1)))
            .child("↺")
            .on_click(move |_, window, cx| {
                let out = {
                    let ctl = controller();
                    let mut s = ctl.borrow_mut();
                    let mut out = vec![Emit::Interact];
                    out.extend(s.reset_camera());
                    out
                };
                reset_emit(out, point(px(0.), px(0.)), cx);
                window.refresh();
            });
        let hud = div()
            .id("dash-skyline-hud")
            .absolute()
            .right(px(2.))
            .bottom(px(2.))
            .flex()
            .items_center()
            .gap(px(5.))
            .opacity(0.78)
            .hover(|s| s.opacity(1.))
            .child(color_seg)
            .child(reset);
        // Narrow view: the hint sits above the HUD instead of beside it.
        let narrow = self.dashboard_narrow();
        let hint = div()
            .absolute()
            .left(px(2.))
            .when(narrow, |el| el.right(px(2.)))
            .bottom(px(if narrow { 30. } else { 5. }))
            .text_size(ts(9.5))
            .text_color(theme::readable_muted())
            .opacity(hint_opacity)
            .child(t("dashboard.skyline.hint"));
        Some(
            div()
                .relative()
                .flex_1()
                .min_h(px(312.))
                .w_full()
                .overflow_hidden()
                .child(host)
                .children(legend)
                .child(hint)
                .child(hud)
                .into_any_element(),
        )
    }
}

/// `renderSkylineToolLegend(cells)`: the five tools that top the most days.
fn skyline_tool_legend(cells: &[Cell], tool_mode: bool) -> Option<Div> {
    if !tool_mode || cells.is_empty() {
        return None;
    }
    let mut counts: Vec<(String, String, Rgba, usize)> = Vec::new();
    for c in cells {
        let Some((id, label, color)) = &c.top else { continue };
        if !(c.tokens > 0 || c.cost > 0.) {
            continue;
        }
        match counts.iter_mut().find(|e| e.0 == *id) {
            Some(e) => e.3 += 1,
            None => counts.push((id.clone(), label.clone(), *color, 1)),
        }
    }
    counts.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.1.cmp(&b.1)));
    counts.truncate(5);
    if counts.is_empty() {
        return None;
    }
    Some(div().absolute().top(px(6.)).left(px(4.)).flex().flex_wrap().items_center().gap(px(10.)).children(
        counts.into_iter().map(|(_, label, color, _)| {
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(ts(9.5))
                .text_color(theme::readable_muted())
                .child(ui::swatch(ui::display_color(color)))
                .child(label)
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn camera_clamps_and_wraps() {
        let c = clamp_camera(Camera { yaw: 7., pitch: 3., zoom: 9., pan_x: 9999., pan_y: -9999. });
        assert!((c.yaw - (7. - std::f64::consts::PI * 2.)).abs() < 1e-9);
        assert_eq!(c.pitch, MAX_PITCH);
        assert_eq!(c.zoom, MAX_ZOOM);
        assert_eq!(c.pan_x, (MAX_PAN_X * MAX_ZOOM).round());
        assert_eq!(c.pan_y, -(MAX_PAN_Y * MAX_ZOOM).round());
    }

    #[::core::prelude::v1::test]
    fn orbit_delta_matches_upstream_speeds() {
        let (cam, d_yaw, d_pitch) = apply_orbit_delta(preset("iso"), 10., -10.);
        assert!((d_yaw + 0.055).abs() < 1e-12);
        assert!((d_pitch + 0.048).abs() < 1e-12);
        assert!((cam.yaw - (0.26 - 0.055)).abs() < 1e-12);
        assert!((cam.pitch - (0.54 - 0.048)).abs() < 1e-12);
    }

    #[::core::prelude::v1::test]
    fn iso_fit_centres_the_deck() {
        let vp = Viewport::new(640., 310., 53.);
        let c = project_point(0., PIVOT_Y, 0., &preset("iso"), &vp);
        assert!((c.x - 320.).abs() < 1e-6);
        // The deck's far corners stay inside the padded viewport.
        for (x, z) in [(-27., -4.), (27., -4.), (27., 4.), (-27., 4.)] {
            let p = project_point(x, 0., z, &preset("iso"), &vp);
            assert!(p.x >= 0. && p.x <= 640. && p.y >= 0. && p.y <= 310., "{x},{z}: {p:?}");
        }
    }

    #[::core::prelude::v1::test]
    fn faces_and_depth_order() {
        assert_eq!(visible_side_faces(0.26), (true, true));
        assert_eq!(visible_side_faces(-2.), (false, false));
        let cam = preset("iso");
        // A tower nearer the camera (+z) sorts after (paints over) one behind.
        assert!(camera_depth(0., 0., 3., &cam, 53.) < camera_depth(0., 0., -3., &cam, 53.));
    }

    #[::core::prelude::v1::test]
    fn polygon_hits() {
        let square = [[0., 0.], [10., 0.], [10., 10.], [0., 10.]];
        assert!(point_in_polygon(5., 5., &square));
        assert!(!point_in_polygon(15., 5., &square));
        assert!(!point_in_polygon(5., 5., &square[..2]));
    }

    #[::core::prelude::v1::test]
    fn wave_entry_and_heights() {
        let mut s = Skyline::default();
        let cells = vec![
            Cell { date: "2026-01-04".into(), col: 0, row: 0, intensity: 4, tokens: 100, cost: 2., top: None },
            Cell { date: "2026-01-05".into(), col: 0, row: 1, intensity: 0, tokens: 0, cost: 0., top: None },
        ];
        s.set_data(&cells, Vec::new(), 2, true, false, false, true);
        let peak = &s.by_date["2026-01-04"];
        assert_eq!(peak.current_h, PAD_H);
        assert!((peak.target_h - MAX_H).abs() < 1e-9);
        assert_eq!(s.by_date["2026-01-05"].target_h, PAD_H);
        assert_eq!(s.peak, "2026-01-04");
        // The wave settles.
        let mut now = Instant::now();
        for _ in 0..400 {
            now += Duration::from_millis(16);
            s.tick(now);
        }
        assert!((s.by_date["2026-01-04"].current_h - MAX_H).abs() < 1e-9);
    }
}
