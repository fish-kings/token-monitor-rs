//! The notch's state machine (upstream `notch/controller.js`
//! `createNotchController`): layout from the screen and the measured
//! summary, hover / click / leave intent, the spring that morphs the shell
//! between its resting, peek and open outlines, and what the window shows.
//! No window calls happen here; [`super::window`] applies the result.

use crate::edge_dock::geometry::{EDGE_DOCK_METRICS, Point, Rect, poll_delay_ms};
use crate::edge_dock::shapes::{Cmd, to_polygons};

use super::data::panel_content_height;
use super::geometry::{
    self as g, Geometry, NotchDisplay, Slots, Spring, interpolate_commands, metrics as m, notch_bounds,
    notch_canvas_bounds, notch_commands, notch_geometry, notch_peek_bounds, same_topology, spring_duration,
    spring_state, springs, translate_commands,
};
use super::screen::Screens;
use super::settings::NotchSettings;

/// `NEAR_TOP_POLL_MS` / `NEAR_TOP_IDLE_MS` / `NEAR_TOP_DEPTH`
const NEAR_TOP_POLL_MS: u64 = 16;
const NEAR_TOP_IDLE_MS: f64 = 250.0;
const NEAR_TOP_DEPTH: f64 = 120.0;
/// `NOTCH_HIDE_DELAY_MS`
const NOTCH_HIDE_DELAY_MS: f64 = 100.0;
/// Curve segments when flattening the shell for hit tests.
const HIT_SEGMENTS: usize = 12;

/// `layout()` output.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub display: NotchDisplay,
    pub geometry: Geometry,
    pub summary_zoom: f64,
    pub summary_budget: f64,
    pub summary_icon_inset: f64,
    pub closed: Rect,
    pub peek: Rect,
    pub open: Rect,
    pub canvas: Rect,
}

/// One painted frame (`frame` / `topNotch:motion`), canvas-relative.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub commands: Vec<Cmd>,
    pub progress: f64,
    pub moving: bool,
    pub content_scale: f64,
    pub body_height: f64,
    pub header_height: f64,
    pub summary_height: f64,
    pub summary_scale: f64,
    /// `summaryEdges`: the ears' outer content edges.
    pub summary_left: f64,
    pub summary_right: f64,
    /// `bodyBox`
    pub body_x: f64,
    pub body_width: f64,
}

#[derive(Debug, Clone)]
struct Motion {
    layout: Layout,
    from: Vec<Cmd>,
    to: Vec<Cmd>,
    from_progress: f64,
    target: f64,
    from_height: f64,
    to_height: f64,
    spring: Spring,
    velocity: f64,
    rate: f64,
    peek: bool,
    from_summary: (f64, f64, f64, f64),
    to_summary: (f64, f64, f64, f64),
    from_box: (f64, f64),
    to_box: (f64, f64),
    started: f64,
    duration: f64,
}

/// The flattened shell per painted frame (`hitCommands` / `hitPolygons`).
type HitCache = (Vec<Cmd>, Vec<Vec<(f64, f64)>>);

/// What a summary measurement depends on (`measurementKey`): the summary's
/// revision, the zoom, the display and its geometry.
type MeasurementKey = (u64, f64, String, Geometry);

/// Side effects the window performs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Haptic,
}

pub struct NotchController {
    pub settings: NotchSettings,
    screens: Screens,
    has_summary: bool,
    slots: Slots,
    /// `summaryMeasured`: whether any summary was measured yet. Later
    /// measurements replace the widths without clearing this.
    summary_measured: bool,
    /// Counts the summary's content changes.
    summary_revision: u64,
    /// `summaryMeasurement`: what the last request was for, and whether the
    /// view still owes it an answer.
    measurement_key: Option<MeasurementKey>,
    measurement_pending: bool,
    /// Whether the window was ever let on screen (`win.isVisible()`): from
    /// then on a measurement never hides it.
    revealed: bool,
    expanded: bool,
    peeked: bool,
    hover_ticked: bool,
    full_screen: bool,
    enter_at: Option<f64>,
    leave_at: Option<f64>,
    near_top: bool,
    last_cursor: Option<Point>,
    last_cursor_move_at: f64,
    pointer_inside: bool,
    capturing: bool,
    motion: Option<Motion>,
    commands: Option<Vec<Cmd>>,
    progress: f64,
    frame: Option<Frame>,
    layout_key: Option<Layout>,
    viewport: Option<Rect>,
    viewport_display: Option<String>,
    hit: Option<HitCache>,
    effects: Vec<Effect>,
    /// A scrolled-away summary stays hidden until a scroll down or an open.
    summary_dismissed: bool,
    scroll: ScrollGesture,
    reduced_motion: bool,
}

/// `SCROLL_GESTURE_*`: one action per vertical swipe, with Lethargy-style
/// momentum rejection (`scrollRearms`).
const SCROLL_GESTURE_GAP_MS: f64 = 250.0;
const SCROLL_GESTURE_DISTANCE: f64 = 24.0;
const SCROLL_REVERSAL_MIN: f64 = 4.0;
const SCROLL_DECAY: f64 = 0.5;
const SCROLL_RISE: f64 = 3.0;
const SCROLL_RISE_MIN: f64 = 8.0;
/// `NOTCH_BAND_HEIGHT`
const NOTCH_BAND_HEIGHT: f64 = 34.0;

#[derive(Debug, Clone, Copy)]
struct ScrollGesture {
    at: f64,
    travel: f64,
    done: bool,
    natural: bool,
    direction: f64,
    peak: f64,
    decayed: bool,
    low: f64,
}

impl Default for ScrollGesture {
    fn default() -> Self {
        ScrollGesture {
            at: f64::NEG_INFINITY,
            travel: 0.0,
            done: false,
            natural: true,
            direction: 0.0,
            peak: 0.0,
            decayed: false,
            low: f64::INFINITY,
        }
    }
}

impl ScrollGesture {
    /// `scrollRearms(hand)`: after an action the stream must decay to half
    /// its peak before a rise can count; a reversal always rearms.
    fn rearms(&mut self, hand: f64) -> bool {
        let size = hand.abs();
        if hand.signum() == -self.direction && size >= SCROLL_REVERSAL_MIN {
            return true;
        }
        self.peak = self.peak.max(size);
        if !self.decayed {
            self.decayed = size <= self.peak * SCROLL_DECAY;
            self.low = size;
            return false;
        }
        self.low = self.low.min(size);
        size >= (self.low * SCROLL_RISE).max(self.low + SCROLL_RISE_MIN)
    }
}

/// `topNotch:size` accepts finite widths up to 10000.
fn sanitize_slots(slots: Slots) -> Slots {
    let width = |v: f64| if v.is_finite() { v.clamp(0.0, 10000.0) } else { 0.0 };
    Slots { left: width(slots.left), right: width(slots.right), icon_inset: width(slots.icon_inset) }
}

impl NotchController {
    pub fn new(settings: NotchSettings, screens: Screens) -> Self {
        NotchController {
            settings,
            screens,
            has_summary: false,
            slots: Slots::DEFAULT,
            summary_measured: false,
            summary_revision: 0,
            measurement_key: None,
            measurement_pending: false,
            revealed: false,
            expanded: false,
            peeked: false,
            hover_ticked: false,
            full_screen: false,
            enter_at: None,
            leave_at: None,
            near_top: false,
            last_cursor: None,
            last_cursor_move_at: f64::NEG_INFINITY,
            pointer_inside: false,
            capturing: false,
            motion: None,
            commands: None,
            progress: 0.0,
            frame: None,
            layout_key: None,
            viewport: None,
            viewport_display: None,
            hit: None,
            effects: Vec::new(),
            summary_dismissed: false,
            scroll: ScrollGesture::default(),
            reduced_motion: false,
        }
    }

    fn zoom(&self) -> f64 {
        self.settings.zoom()
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn peeked(&self) -> bool {
        self.peeked
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn full_screen(&self) -> bool {
        self.full_screen
    }

    pub fn moving(&self) -> bool {
        self.motion.is_some()
    }

    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// `summaryVisible()`
    pub fn summary_visible(&self) -> bool {
        self.has_summary && (!(self.full_screen || self.summary_dismissed) || self.expanded)
    }

    /// `summaryMeasured`
    pub fn summary_measured(&self) -> bool {
        self.summary_measured
    }

    /// Whether the window waits for the first measurement: it appears only
    /// once the summary's width is known (`visibility()`), and never hides
    /// for a measurement again.
    fn awaiting_measurement(&self) -> bool {
        self.summary_visible() && !self.summary_measured && !self.revealed
    }

    /// Whether the window shows nothing: a hidden shell, or one still
    /// waiting to appear for the first time.
    pub fn window_hidden(&self) -> bool {
        self.shell_hidden() || self.awaiting_measurement()
    }

    /// The progressive blur's strength (`paintBlur(current, progress)`): the
    /// open progress, and nothing without a visible shell above it.
    pub fn blur_progress(&self) -> f64 {
        if self.window_hidden() { 0.0 } else { self.progress.clamp(0.0, 1.0) }
    }

    /// Whether the view owes a measurement, so it has to draw once more.
    pub fn measurement_pending(&self) -> bool {
        self.measurement_pending
    }

    /// Whether the view reports `slots`: they moved, or a request waits for
    /// its answer, which may well be the widths already in use.
    pub fn wants_slots(&self, slots: Slots) -> bool {
        self.measurement_pending || sanitize_slots(slots) != self.slots
    }

    /// `summaryMeasurement`: a new summary, zoom, display or geometry is
    /// measured again.
    fn request_measurement(&mut self, current: &Layout) {
        let key = self
            .summary_visible()
            .then(|| (self.summary_revision, self.zoom(), current.display.id.clone(), current.geometry));
        if self.measurement_key != key {
            self.measurement_pending = key.is_some();
            self.measurement_key = key;
        }
    }

    /// `layout()`
    pub fn layout(&self) -> Option<Layout> {
        let id = self.settings.display_id.clone().or_else(|| self.screens.main_display_id.clone());
        let display = self
            .screens
            .displays
            .iter()
            .find(|d| Some(&d.id) == id.as_ref())
            .or_else(|| self.screens.displays.first())?
            .clone();
        let native = self.screens.native.iter().find(|s| s.display_id == display.id);
        let geometry = notch_geometry(&display, native, &self.settings.shape);
        let zoom = self.zoom();
        let summary_zoom = zoom.min((geometry.height - 8.0) / 20.0);
        let active = self.summary_visible().then_some(self.slots);
        let compact = geometry.gap_width == 0.0;
        crate::notch::settings_panel::set_notch_rings_capability(compact); // `publishCapabilities`
        let b = display.bounds;
        let max_width = (2.0 * (geometry.center_x - b.x).min(b.x + b.width - geometry.center_x)).floor();
        let shoulder = if geometry.notched { m::RESTING_FLARE } else { 0.0 };
        let summary_budget = if compact {
            max_width - 2.0 * (shoulder + 8.0)
        } else {
            (max_width - geometry.gap_width) / 2.0 - 8.0 - m::CAMERA_CLEARANCE - m::RESTING_FLARE
        }
        .floor()
        .max(0.0);
        let bounded = match active {
            Some(s) if !compact => {
                Some(Slots { left: s.left.min(summary_budget), right: s.right.min(summary_budget), ..s })
            }
            other => other,
        };
        let attached = geometry.notched && geometry.gap_width > 0.0;
        let content_height = panel_content_height(attached, zoom);
        let closed = notch_bounds(&display, &geometry, false, content_height, bounded, zoom, Some(max_width));
        let open = notch_bounds(&display, &geometry, true, content_height, bounded, zoom, None);
        Some(Layout {
            summary_icon_inset: active.map_or(0.0, |s| s.icon_inset),
            peek: notch_peek_bounds(&closed),
            canvas: notch_canvas_bounds(&open, &closed, zoom),
            display,
            geometry,
            summary_zoom,
            summary_budget,
            closed,
            open,
        })
    }

    // ------------------------------------------------------------ inputs

    pub fn set_settings(&mut self, settings: NotchSettings, now: f64) {
        if self.settings == settings {
            return;
        }
        self.settings = settings;
        // Turning swipes off, or the mode they need, brings a hidden summary back.
        if self.summary_dismissed && !self.vertical_swipes_enabled() {
            self.summary_dismissed = false;
        }
        self.refresh_layout(now);
    }

    pub fn set_screens(&mut self, screens: Screens, now: f64) {
        if self.screens == screens {
            return;
        }
        self.screens = screens;
        self.refresh_layout(now);
    }

    /// `setData`: whether a summary exists. A new summary is measured again.
    pub fn set_summary(&mut self, has_summary: bool, changed: bool, now: f64) {
        if self.has_summary == has_summary && !changed {
            return;
        }
        self.has_summary = has_summary;
        if changed {
            self.summary_revision += 1;
        }
        self.refresh_layout(now);
    }

    /// `topNotch:size` with measured slots.
    pub fn set_slots(&mut self, slots: Slots, now: f64) {
        let slots = sanitize_slots(slots);
        let first = !self.summary_measured;
        self.summary_measured = true;
        self.measurement_pending = false;
        if slots == self.slots && !first {
            return;
        }
        self.slots = slots;
        if first && !self.expanded {
            // The first measurement lands directly (`settleSummary`).
            self.motion = None;
            self.viewport = None;
            self.layout_key = None;
        }
        self.refresh_layout(now);
    }

    /// `refreshFullScreen` result for the entry's display.
    pub fn set_full_screen(&mut self, full: bool, now: f64) {
        let full = full && self.settings.hide_summary_in_full_screen;
        if full == self.full_screen {
            return;
        }
        self.full_screen = full;
        if full {
            self.set_expanded(false, now);
            self.enter_at = None;
            self.leave_at = None;
        }
        self.refresh_layout(now);
    }

    // ------------------------------------------------------------ layout

    fn rest_bounds(&self, l: &Layout) -> Rect {
        if self.expanded {
            l.open
        } else if self.peeked {
            l.peek
        } else {
            l.closed
        }
    }

    fn origin_x(&self, l: &Layout) -> f64 {
        self.viewport.unwrap_or(l.canvas).x
    }

    fn target_commands(&self, l: &Layout) -> Vec<Cmd> {
        let b = self.rest_bounds(l);
        let cmds = notch_commands(b.width, b.height, l.geometry.notched, self.expanded, l.geometry.height, self.zoom());
        translate_commands(&cmds, b.x - self.origin_x(l), 0.0)
    }

    fn closed_commands(&self, l: &Layout) -> Vec<Cmd> {
        let b = l.closed;
        let cmds = notch_commands(b.width, b.height, l.geometry.notched, false, l.geometry.height, self.zoom());
        translate_commands(&cmds, b.x - self.origin_x(l), 0.0)
    }

    /// `summaryEdges`
    fn summary_edges(&self, l: &Layout) -> (f64, f64) {
        let b = if self.peeked && !self.expanded { l.peek } else { l.closed };
        let scale = b.height / l.closed.height;
        let shoulder = if l.geometry.notched && self.summary_visible() { m::RESTING_FLARE * scale } else { 0.0 };
        let origin = self.origin_x(l);
        (b.x + shoulder + 8.0 * scale - origin, b.x + b.width - shoulder - 8.0 * scale - origin)
    }

    fn summary_target(&self, l: &Layout) -> (f64, f64, f64, f64) {
        let (left, right) = self.summary_edges(l);
        let peek = self.peeked && !self.expanded;
        (
            if peek { l.peek.height } else { l.geometry.height },
            if peek { l.peek.height / l.closed.height } else { 1.0 },
            left,
            right,
        )
    }

    /// `paint(current, points, value, height, extra)`
    fn paint(
        &mut self,
        l: &Layout,
        points: Vec<Cmd>,
        value: f64,
        height: f64,
        summary: (f64, f64, f64, f64),
        body: (f64, f64),
    ) {
        let canvas = self.viewport.unwrap_or(l.canvas);
        let header_height =
            if l.geometry.gap_width > 0.0 { l.geometry.height } else { l.geometry.height * (1.0 - value).max(0.0) };
        let xs: Vec<f64> = points
            .iter()
            .flat_map(|c| match *c {
                Cmd::M(x, _) | Cmd::L(x, _) => vec![x],
                Cmd::C(a, _, c, _, e, _) => vec![a, c, e],
                Cmd::Z => vec![],
            })
            .collect();
        let span =
            xs.iter().cloned().fold(f64::NEG_INFINITY, f64::max) - xs.iter().cloned().fold(f64::INFINITY, f64::min);
        let content_scale = if l.open.width > 0.0 && span.is_finite() { span / l.open.width } else { 1.0 };
        let (summary_height, mut summary_scale, left, right) = summary;
        if l.geometry.gap_width > 0.0 && self.summary_visible() {
            // Bound every frame by the camera clearance on either side.
            let gap_left = l.geometry.center_x - l.geometry.gap_width / 2.0 - canvas.x;
            let gap_right = gap_left + l.geometry.gap_width;
            let left_scale = if self.slots.left > 0.0 {
                (gap_left - m::CAMERA_CLEARANCE - left) / self.slots.left
            } else {
                f64::INFINITY
            };
            let right_scale = if self.slots.right > 0.0 {
                (right - gap_right - m::CAMERA_CLEARANCE) / self.slots.right
            } else {
                f64::INFINITY
            };
            summary_scale = summary_scale.min(left_scale).min(right_scale).max(0.0);
        }
        self.frame = Some(Frame {
            commands: points.clone(),
            progress: value,
            moving: self.motion.is_some(),
            content_scale,
            body_height: (height - header_height).max(0.0),
            header_height,
            summary_height,
            summary_scale,
            summary_left: left,
            summary_right: right,
            body_x: body.0,
            body_width: body.1,
        });
        self.commands = Some(points);
        self.progress = value;
    }

    /// `refreshLayout()`
    fn refresh_layout(&mut self, now: f64) {
        let Some(current) = self.layout() else { return };
        self.request_measurement(&current);
        self.revealed |= !self.awaiting_measurement();
        // The first summary keeps the quiet shell until its widths return.
        // An open panel never waits for them.
        if self.summary_visible() && !self.summary_measured && self.frame.is_some() && !self.expanded {
            return;
        }
        if self.layout_key.as_ref() == Some(&current) {
            return;
        }
        self.layout_key = Some(current.clone());
        let previous = self.viewport;
        let closed_shape = notch_commands(
            current.closed.width,
            current.closed.height,
            current.geometry.notched,
            false,
            current.geometry.height,
            self.zoom(),
        );
        let changed_shape = self.commands.as_ref().is_some_and(|c| {
            previous.map(|p| p.y) != Some(current.open.y)
                || !same_topology(c, &closed_shape)
                || self.viewport_display.as_deref() != Some(current.display.id.as_str())
        });
        self.viewport_display = Some(current.display.id.clone());
        if previous.is_none() || changed_shape || self.motion.is_none() && self.frame.is_none() {
            self.motion = None;
            self.viewport = Some(current.canvas);
            let value = if self.expanded { 1.0 } else { 0.0 };
            let target = self.target_commands(&current);
            let height = self.rest_bounds(&current).height;
            let summary = self.summary_target(&current);
            let body = (current.open.x - current.canvas.x, current.open.width);
            self.paint(&current, target, value, height, summary, body);
        } else {
            // Keep both endpoints inside the canvas until the shell settles.
            let previous = previous.unwrap_or(current.canvas);
            let left = previous.x.min(current.canvas.x);
            let right = previous.right().max(current.canvas.right());
            let viewport = Rect::new(left, current.canvas.y, right - left, previous.height.max(current.canvas.height));
            let shift = previous.x - viewport.x;
            self.viewport = Some(viewport);
            if let Some(c) = self.commands.take() {
                self.commands = Some(translate_commands(&c, shift, 0.0));
            }
            if let Some(f) = self.frame.as_mut() {
                f.summary_left += shift;
                f.summary_right += shift;
                f.body_x += shift;
            }
            self.animate_shell(&current, now);
        }
    }

    // ------------------------------------------------------------ motion

    /// `animateShell(current)`
    fn animate_shell(&mut self, l: &Layout, now: f64) {
        let from_progress = self.progress;
        let target = if self.expanded { 1.0 } else { 0.0 };
        let spring = if self.expanded {
            springs::OPEN
        } else if from_progress > 0.0 {
            springs::CLOSE
        } else if self.peeked {
            springs::PEEK
        } else {
            springs::UNPEEK
        };
        let from_height = self.frame.as_ref().map_or(l.geometry.height, |f| f.body_height + f.header_height);
        let to_height = self.rest_bounds(l).height;
        let travel = to_height - from_height;
        let velocity = match &self.motion {
            Some(m) if travel.abs() > 0.5 => (m.rate / travel).clamp(-30.0, 30.0),
            _ => 0.0,
        };
        let from = self.commands.clone().unwrap_or_else(|| self.closed_commands(l));
        let viewport_x = self.origin_x(l);
        let to_summary = self.summary_target(l);
        let from_summary = self
            .frame
            .as_ref()
            .map_or(to_summary, |f| (f.summary_height, f.summary_scale, f.summary_left, f.summary_right));
        let to_box = (l.open.x - viewport_x, l.open.width);
        let from_box = self.frame.as_ref().map_or(to_box, |f| (f.body_x, f.body_width));
        let motion = Motion {
            layout: l.clone(),
            to: self.target_commands(l),
            from: from.clone(),
            from_progress,
            target,
            from_height,
            to_height,
            spring,
            velocity,
            rate: 0.0,
            peek: self.peeked,
            from_summary,
            to_summary,
            from_box,
            to_box,
            started: now,
            duration: spring_duration(spring, velocity),
        };
        let duration = motion.duration;
        self.motion = Some(motion);
        self.paint(l, from, from_progress, from_height, from_summary, from_box);
        // `prefersReducedMotion`: land at once.
        if self.reduced_motion {
            self.advance(now + duration);
        }
    }

    /// `prefersReducedMotion()` (System Settings → Accessibility).
    pub fn set_reduced_motion(&mut self, value: bool) {
        self.reduced_motion = value;
    }

    pub fn settings_reduced_motion(&self) -> bool {
        self.reduced_motion
    }

    /// `advanceMotion(elapsed)`: the frame at `now`.
    pub fn advance(&mut self, now: f64) {
        let Some(held) = self.motion.as_mut() else { return };
        let elapsed = (now - held.started).max(0.0);
        let done = elapsed >= held.duration;
        let (eased, vel) = if done { (1.0, 0.0) } else { spring_state(elapsed / 1000.0, held.spring, held.velocity) };
        held.rate = vel * (held.to_height - held.from_height);
        let held = held.clone();
        let value = if done { held.target } else { held.from_progress + (held.target - held.from_progress) * eased };
        let mix = |a: f64, b: f64| a + (b - a) * eased;
        let summary = (
            mix(held.from_summary.0, held.to_summary.0),
            mix(held.from_summary.1, held.to_summary.1),
            mix(held.from_summary.2, held.to_summary.2),
            mix(held.from_summary.3, held.to_summary.3),
        );
        let body = (mix(held.from_box.0, held.to_box.0), mix(held.from_box.1, held.to_box.1));
        let points = interpolate_commands(&held.from, &held.to, eased);
        self.paint(&held.layout, points, value, mix(held.from_height, held.to_height), summary, body);
        if done {
            self.motion = None;
            let target = held.layout.canvas;
            let shift = self.viewport.map_or(0.0, |v| v.x - target.x);
            self.viewport = Some(target);
            let points = translate_commands(self.commands.as_deref().unwrap_or(&[]), shift, 0.0);
            let summary = (summary.0, summary.1, summary.2 + shift, summary.3 + shift);
            self.paint(&held.layout, points, value, held.to_height, summary, (body.0 + shift, body.1));
        }
    }

    // ------------------------------------------------------------ intent

    fn haptic(&mut self) {
        if self.settings.haptic {
            self.effects.push(Effect::Haptic);
        }
    }

    /// `setExpanded(value)`
    pub fn set_expanded(&mut self, value: bool, now: f64) {
        if self.expanded == value {
            return;
        }
        self.expanded = value;
        self.enter_at = None;
        self.leave_at = None;
        if value {
            self.peeked = false;
            self.summary_dismissed = false;
        }
        let Some(current) = self.layout() else { return };
        if self.layout_key.as_ref() != Some(&current) {
            self.refresh_layout(now);
        } else {
            self.animate_shell(&current, now);
        }
        if value && !self.hover_ticked {
            self.hover_ticked = true;
            self.haptic();
        }
        if !value && !self.peeked {
            self.hover_ticked = false;
        }
    }

    /// `setPeeked(value)`
    fn set_peeked(&mut self, value: bool, now: f64) {
        if self.peeked == value {
            return;
        }
        self.peeked = value;
        if value && !self.hover_ticked {
            self.hover_ticked = true;
            self.haptic();
        }
        if !value && !self.expanded {
            self.hover_ticked = false;
        }
        if self.expanded {
            return;
        }
        let Some(current) = self.layout() else { return };
        if self.layout_key.as_ref() != Some(&current) {
            self.refresh_layout(now);
        } else {
            self.animate_shell(&current, now);
        }
    }

    /// `verticalSwipesEnabled`: open/close gestures in click-to-open mode.
    fn vertical_swipes_enabled(&self) -> bool {
        self.settings.swipe_gestures && self.settings.hover_action == "peek"
    }

    /// `setSummaryDismissed`
    fn set_summary_dismissed(&mut self, value: bool, now: f64) {
        if self.summary_dismissed == value {
            return;
        }
        self.summary_dismissed = value;
        self.haptic();
        self.refresh_layout(now);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn summary_dismissed(&self) -> bool {
        self.summary_dismissed
    }

    /// `wheeled(event)`: down steps closed → summary → panel, up steps back.
    /// `delta_y` follows the page (`WheelEvent.deltaY`); `natural` is the
    /// system scrolling direction. The open panel only takes the gesture on
    /// its band, so lists and the limits strip keep theirs.
    pub fn wheel(&mut self, delta_x: f64, delta_y: f64, point: Point, natural: bool, now: f64) {
        if !self.vertical_swipes_enabled() || !delta_x.is_finite() || !delta_y.is_finite() {
            return;
        }
        if now - self.scroll.at > SCROLL_GESTURE_GAP_MS {
            self.scroll = ScrollGesture { at: now, natural, ..ScrollGesture::default() };
        }
        self.scroll.at = now;
        if delta_y.abs() <= delta_x.abs() {
            return;
        }
        let hand = if self.scroll.natural { -delta_y } else { delta_y };
        if self.scroll.done {
            if !self.scroll.rearms(hand) {
                return;
            }
            self.scroll = ScrollGesture { at: now, natural: self.scroll.natural, ..ScrollGesture::default() };
        }
        let Some(current) = self.layout() else { return };
        let band = Rect::new(
            current.open.x,
            current.open.y,
            current.open.width,
            if current.geometry.notched && current.geometry.gap_width > 0.0 {
                current.geometry.height
            } else {
                NOTCH_BAND_HEIGHT * self.zoom()
            },
        );
        let on_band = crate::edge_dock::geometry::rect_contains(Some(&band), point);
        if !self.shell_contains(&current, point) || (self.expanded && !on_band) {
            self.scroll.travel = 0.0;
            return;
        }
        self.scroll.travel += hand;
        if self.scroll.travel.abs() < SCROLL_GESTURE_DISTANCE {
            return;
        }
        let down = self.scroll.travel > 0.0;
        self.scroll.done = true;
        self.scroll.direction = if down { 1.0 } else { -1.0 };
        self.scroll.peak = hand.abs();
        self.scroll.decayed = false;
        self.scroll.low = f64::INFINITY;
        if self.expanded {
            if !down {
                self.set_expanded(false, now);
            }
        } else if down && self.summary_dismissed && self.has_summary {
            self.set_summary_dismissed(false, now);
        } else if down {
            self.set_expanded(true, now);
        } else if self.has_summary && !self.summary_dismissed && !self.full_screen {
            self.set_summary_dismissed(true, now);
        }
    }

    /// `shellContains(current, point)` on the painted (flattened) shell.
    pub fn shell_contains(&mut self, l: &Layout, point: Point) -> bool {
        if !self.expanded && l.closed.width == 0.0 {
            let entry = if self.peeked { l.peek } else { l.closed };
            return crate::edge_dock::geometry::rect_contains(Some(&entry), point);
        }
        let Some(commands) = self.commands.clone() else { return false };
        if self.hit.as_ref().is_none_or(|(c, _)| *c != commands) {
            let polygons = to_polygons(&commands, HIT_SEGMENTS);
            self.hit = Some((commands, polygons));
        }
        let canvas = self.viewport.unwrap_or(l.canvas);
        let polygons = &self.hit.as_ref().map(|h| &h.1).cloned().unwrap_or_default();
        g::polygons_contain(polygons, point.x - canvas.x, point.y - canvas.y)
    }

    /// `pressed()`: a press reached the page on the entry.
    pub fn press(&mut self, point: Point, now: f64) {
        if self.expanded {
            return;
        }
        let Some(l) = self.layout() else { return };
        if self.shell_contains(&l, point) {
            self.set_expanded(true, now);
        }
    }

    /// `poll()`: one cursor read.
    pub fn poll(&mut self, point: Point, button: Option<bool>, now: f64) {
        let Some(current) = self.layout() else { return };
        if self.last_cursor != Some(point) {
            self.last_cursor = Some(point);
            self.last_cursor_move_at = now;
        }
        let approach = self.full_screen;
        let entry = if current.closed.width > 0.0 {
            current.closed
        } else if self.peeked {
            current.peek
        } else {
            current.closed
        };
        let trigger =
            Rect { height: entry.height + if approach { EDGE_DOCK_METRICS.wake_depth / 2.0 } else { 0.0 }, ..entry };
        let on_entry = self.shell_contains(&current, point);
        let near_candidate = approach
            && point.y >= entry.y + entry.height
            && crate::edge_dock::geometry::rect_contains(Some(&trigger), point);
        let button = if on_entry || near_candidate { button } else { None };
        let near_entry = near_candidate && button != Some(true);
        let inside = on_entry || (!self.expanded && near_entry);
        let depth = point.y - current.display.bounds.y;
        let in_band = (0.0..NEAR_TOP_DEPTH).contains(&depth)
            && (point.x - current.geometry.center_x).abs() < current.canvas.width;
        self.near_top = in_band && (self.enter_at.is_some() || now - self.last_cursor_move_at < NEAR_TOP_IDLE_MS);
        self.set_peeked(!self.expanded && (on_entry || near_entry), now);
        let current = self.layout().unwrap_or(current);
        self.pointer_inside = self.shell_contains(&current, point);
        // `syncCapture(button)`: only a poll that read the button up may
        // start taking input.
        let may_start = button != Some(true);
        self.capturing = self.pointer_inside && !self.shell_hidden() && (self.capturing || may_start);
        if inside {
            self.leave_at = None;
            if !self.expanded && self.settings.hover_action == "open" {
                let at = *self.enter_at.get_or_insert(now);
                if now - at >= self.settings.hover_delay as f64 {
                    self.set_expanded(true, now);
                }
            }
        } else {
            self.enter_at = None;
            if self.expanded {
                let at = *self.leave_at.get_or_insert(now);
                if now - at >= NOTCH_HIDE_DELAY_MS {
                    self.set_expanded(false, now);
                }
            }
        }
    }

    /// `schedulePoll` delay.
    pub fn poll_delay_ms(&self) -> u64 {
        if self.near_top || self.motion.is_some() {
            NEAR_TOP_POLL_MS
        } else {
            poll_delay_ms(false, self.expanded, self.enter_at.is_some())
        }
    }

    // ------------------------------------------------------------ outputs

    /// `shellHidden()`
    pub fn shell_hidden(&self) -> bool {
        let attached = self.layout().is_some_and(|l| l.geometry.notched && l.geometry.gap_width > 0.0);
        let empty = self.summary_measured && self.slots.left == 0.0 && self.slots.right == 0.0;
        (!self.summary_visible() || empty)
            && !attached
            && !self.expanded
            && !self.peeked
            && !self.motion.as_ref().is_some_and(|m| m.from_progress > 0.0 || m.target > 0.0 || m.peek)
    }

    /// The window's frame (the stable canvas).
    pub fn viewport(&self) -> Option<Rect> {
        self.viewport
    }

    pub fn frame(&self) -> Option<&Frame> {
        self.frame.as_ref()
    }

    /// Whether the window takes pointer input (`syncCapture`).
    pub fn capturing(&self) -> bool {
        self.capturing
    }

    /// `isInteracting()`
    #[allow(dead_code)]
    pub fn interacting(&self) -> bool {
        self.expanded || self.peeked || self.motion.is_some() || self.pointer_inside
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::notch::geometry::{NativeScreen, NsRect};

    fn screens() -> Screens {
        Screens {
            displays: vec![NotchDisplay {
                id: "1".into(),
                bounds: Rect::new(0.0, 0.0, 1470.0, 956.0),
                work_area: Some(Rect::new(0.0, 33.0, 1470.0, 923.0)),
                scale_factor: 2.0,
            }],
            native: vec![NativeScreen {
                display_id: "1".into(),
                frame: NsRect { x: 0.0, y: 0.0, width: 1470.0, height: 956.0 },
                safe_top: 32.0,
                left: Some(NsRect { x: 0.0, y: 924.0, width: 646.0, height: 32.0 }),
                right: Some(NsRect { x: 825.0, y: 924.0, width: 645.0, height: 32.0 }),
            }],
            main_display_id: Some("1".into()),
        }
    }

    fn controller(hover: &str) -> NotchController {
        let settings =
            NotchSettings { enabled: true, hover_action: hover.into(), hover_delay: 200, ..Default::default() };
        let mut c = NotchController::new(settings, screens());
        c.set_summary(true, true, 0.0);
        c.set_slots(Slots { left: 17.0, right: 30.0, icon_inset: 0.0 }, 0.0);
        c
    }

    fn settle(c: &mut NotchController, from: f64) -> f64 {
        let mut t = from;
        while c.moving() {
            t += 16.0;
            c.advance(t);
        }
        t
    }

    // notch.test.js: hover grows the entry by default and opens on click;
    // open mode waits for the hover duration.
    #[::core::prelude::v1::test]
    fn hover_grows_and_click_opens() {
        let mut c = controller("peek");
        let center = Point { x: 735.5, y: 10.0 };
        c.poll(center, Some(false), 10.0);
        assert!(c.peeked() && !c.expanded());
        c.poll(center, Some(false), 1000.0);
        assert!(!c.expanded(), "grow mode never opens on hover");
        c.press(center, 1010.0);
        assert!(c.expanded());
        let t = settle(&mut c, 1010.0);
        assert_eq!(c.frame().unwrap().progress, 1.0);
        // Leaving closes after the hide delay.
        let away = Point { x: 100.0, y: 600.0 };
        c.poll(away, Some(false), t + 10.0);
        assert!(c.expanded());
        c.poll(away, Some(false), t + 120.0);
        assert!(!c.expanded());
        assert_eq!(c.take_effects(), vec![Effect::Haptic], "one tick per visit");
    }

    #[::core::prelude::v1::test]
    fn open_mode_waits_for_the_hover_duration() {
        let mut c = controller("open");
        let center = Point { x: 735.5, y: 10.0 };
        c.poll(center, Some(false), 0.0);
        assert!(!c.expanded());
        c.poll(center, Some(false), 150.0);
        assert!(!c.expanded());
        c.poll(center, Some(false), 210.0);
        assert!(c.expanded());
    }

    // notch.test.js: transparent resting corners neither hover nor capture.
    #[::core::prelude::v1::test]
    fn transparent_corners_do_not_capture() {
        let mut c = controller("peek");
        let l = c.layout().unwrap();
        // The bottom-left corner of the closed rectangle lies outside the shell.
        let corner = Point { x: l.closed.x + 1.0, y: l.closed.bottom() - 1.0 };
        c.poll(corner, Some(false), 0.0);
        assert!(!c.peeked() && !c.capturing());
        let center = Point { x: l.geometry.center_x, y: 5.0 };
        c.poll(center, Some(false), 10.0);
        assert!(c.peeked() && c.capturing());
    }

    // notch.test.js: a drag arriving held from elsewhere is not taken.
    #[::core::prelude::v1::test]
    fn held_button_does_not_start_capture() {
        let mut c = controller("peek");
        let center = Point { x: 735.5, y: 5.0 };
        c.poll(center, Some(true), 0.0);
        assert!(!c.capturing());
        c.poll(center, Some(false), 10.0);
        assert!(c.capturing());
        c.poll(center, Some(true), 20.0);
        assert!(c.capturing(), "a press that started inside keeps input");
    }

    #[::core::prelude::v1::test]
    fn reversal_starts_from_the_visible_frame() {
        let mut c = controller("peek");
        let center = Point { x: 735.5, y: 5.0 };
        c.poll(center, Some(false), 0.0);
        c.press(center, 0.0);
        c.advance(120.0);
        let mid = c.frame().unwrap().clone();
        assert!(mid.progress > 0.0 && mid.progress < 1.2);
        c.set_expanded(false, 120.0);
        assert_eq!(c.frame().unwrap().commands, mid.commands, "no jump on reversal");
        settle(&mut c, 120.0);
        assert_eq!(c.frame().unwrap().progress, 0.0);
    }

    // controller.js animateShell: an interrupted motion hands its vertical
    // speed to the new spring, so a reversal bends the path instead of
    // restarting from rest.
    #[::core::prelude::v1::test]
    fn reversal_hands_over_the_vertical_speed() {
        let height = |c: &NotchController| c.frame().map(|f| f.body_height + f.header_height).unwrap();
        let mut c = controller("peek");
        let center = Point { x: 735.5, y: 5.0 };
        c.poll(center, Some(false), 0.0);
        c.press(center, 0.0);
        c.advance(80.0);
        let mid = height(&c);
        c.set_expanded(false, 80.0);
        assert_eq!(height(&c), mid, "the close spring starts at the visible height");
        // Still rising when interrupted, the shell keeps growing for a moment.
        c.advance(88.0);
        assert!(height(&c) > mid, "{} > {mid}", height(&c));
        let t = settle(&mut c, 88.0);
        assert_eq!(c.frame().unwrap().progress, 0.0);
        assert!(t < 88.0 + 3000.0 + 16.0);
        // A spring that settled hands over nothing: reopening starts from rest.
        let rest = height(&c);
        c.set_expanded(true, t);
        c.advance(t + 1.0);
        assert!((height(&c) - rest).abs() < 1.0, "from rest, the first millisecond barely moves");
    }

    // Frames sampled at any display rate land on the same spring curve.
    #[::core::prelude::v1::test]
    fn frames_follow_the_spring_at_any_rate() {
        // 120 Hz and 60 Hz frames, read every 50ms.
        let sample = |per_50ms: u32| {
            let mut c = controller("peek");
            c.set_expanded(true, 0.0);
            let mut out = Vec::new();
            for i in 1..=8 * per_50ms {
                c.advance(f64::from(i) * 50.0 / f64::from(per_50ms));
                if i % per_50ms == 0 {
                    out.push(c.frame().unwrap().progress);
                }
            }
            out
        };
        let (a, b) = (sample(6), sample(3));
        assert_eq!(a.len(), 8);
        for (x, y) in a.iter().zip(&b) {
            assert!((x - y).abs() < 1e-9);
        }
        // Open overshoots past 1 before settling, as upstream's spring does.
        assert!(a.iter().cloned().fold(0.0, f64::max) > 1.0);
    }

    #[::core::prelude::v1::test]
    fn full_screen_hides_the_summary_and_closes() {
        let mut c = controller("peek");
        c.set_expanded(true, 0.0);
        c.set_full_screen(true, 10.0);
        assert!(!c.expanded() && !c.summary_visible());
        c.settings.hide_summary_in_full_screen = false;
        c.set_full_screen(false, 20.0);
        c.set_full_screen(true, 30.0);
        assert!(!c.full_screen(), "the switch turns quiet mode off");
    }

    // notch.test.js: vertical swipes open, close, dismiss and restore.
    #[::core::prelude::v1::test]
    fn vertical_swipes_step_through_the_states() {
        let mut c = controller("peek");
        let on = Point { x: 735.5, y: 5.0 };
        // Fingers toward the user (natural: negative page deltaY).
        c.wheel(0.0, -30.0, on, true, 0.0);
        assert!(c.expanded());
        c.wheel(0.0, -30.0, on, true, 10.0);
        assert!(c.expanded(), "one swipe acts once");
        c.wheel(0.0, 30.0, on, true, 400.0);
        assert!(!c.expanded(), "up on the band closes");
        settle(&mut c, 400.0);
        c.wheel(0.0, 30.0, on, true, 1000.0);
        assert!(c.summary_dismissed() && !c.summary_visible());
        c.wheel(0.0, -30.0, on, true, 1500.0);
        assert!(!c.summary_dismissed() && !c.expanded());
        // Open mode has no vertical gestures.
        let mut o = controller("open");
        o.wheel(0.0, -30.0, on, true, 0.0);
        assert!(!o.expanded());
        // Horizontal and small travel do nothing.
        let mut h = controller("peek");
        h.wheel(40.0, -30.0, on, true, 0.0);
        h.wheel(0.0, -10.0, on, true, 10.0);
        assert!(!h.expanded());
    }

    #[::core::prelude::v1::test]
    fn momentum_cannot_act_twice() {
        let mut g = ScrollGesture { direction: 1.0, peak: 20.0, low: f64::INFINITY, ..Default::default() };
        assert!(!g.rearms(18.0));
        assert!(!g.rearms(9.0), "decaying");
        assert!(!g.rearms(8.0));
        assert!(g.rearms(30.0), "a rise well above the decayed stream");
        let mut r = ScrollGesture { direction: 1.0, ..Default::default() };
        assert!(r.rearms(-5.0), "a reversal");
    }

    #[::core::prelude::v1::test]
    fn canvas_is_stable_across_hover_and_open() {
        let mut c = controller("peek");
        let canvas = c.viewport().unwrap();
        let center = Point { x: 735.5, y: 5.0 };
        c.poll(center, Some(false), 0.0);
        c.press(center, 0.0);
        settle(&mut c, 0.0);
        assert_eq!(c.viewport(), Some(canvas));
        assert!(!c.shell_hidden());
    }

    /// The built-in display (2x, camera housing) and an external one (1x,
    /// none); `main` is where the notch lives without a pinned display.
    fn two_screens(main: &str) -> Screens {
        let mut s = screens();
        s.displays.push(NotchDisplay {
            id: "3".into(),
            bounds: Rect::new(1470.0, 0.0, 1920.0, 1080.0),
            work_area: Some(Rect::new(1470.0, 25.0, 1920.0, 1055.0)),
            scale_factor: 1.0,
        });
        s.native.push(NativeScreen {
            display_id: "3".into(),
            frame: NsRect { x: 1470.0, y: -124.0, width: 1920.0, height: 1080.0 },
            ..Default::default()
        });
        s.main_display_id = Some(main.into());
        s
    }

    const SLOTS: Slots = Slots { left: 17.0, right: 30.0, icon_inset: 0.0 };

    /// One draw of the view: it measures a visible summary and reports the
    /// widths when the controller wants them. Whether it reported.
    fn draw(c: &mut NotchController, slots: Slots, now: f64) -> bool {
        let report = c.summary_visible() && c.wants_slots(slots);
        if report {
            c.set_slots(slots, now);
        }
        report
    }

    /// A controller on `main` whose first summary is measured.
    fn shown_on(main: &str) -> NotchController {
        let settings =
            NotchSettings { enabled: true, hover_action: "open".into(), hover_delay: 200, ..Default::default() };
        let mut c = NotchController::new(settings, two_screens(main));
        c.set_summary(true, true, 0.0);
        assert!(draw(&mut c, SLOTS, 0.0));
        c
    }

    fn open_by_hover(c: &mut NotchController, now: f64) -> f64 {
        let l = c.layout().unwrap();
        let center = Point { x: l.geometry.center_x, y: l.geometry.y + 5.0 };
        c.poll(center, Some(false), now);
        c.poll(center, Some(false), now + 210.0);
        assert!(c.expanded());
        settle(c, now + 210.0)
    }

    // controller.js visibility(): the window waits for the first widths only.
    #[::core::prelude::v1::test]
    fn the_first_measurement_reveals_the_window() {
        for main in ["1", "3"] {
            let settings = NotchSettings { enabled: true, ..Default::default() };
            let mut c = NotchController::new(settings, two_screens(main));
            c.set_summary(true, true, 0.0);
            assert!(c.window_hidden() && c.measurement_pending());
            // The default widths are an answer too.
            assert!(draw(&mut c, Slots::DEFAULT, 1.0));
            assert!(!c.window_hidden() && !c.measurement_pending() && !c.moving());
        }
    }

    // The reported bug: a new summary of the same width (92% to 91%) was
    // never answered and left the window hidden, with only the blur opening.
    #[::core::prelude::v1::test]
    fn a_summary_of_the_same_width_stays_visible_and_is_answered() {
        for main in ["1", "3"] {
            let mut c = shown_on(main);
            let frame = c.frame().cloned();
            c.set_summary(true, true, 100.0);
            assert!(!c.window_hidden(), "measuring again never hides the shell");
            assert!(c.measurement_pending());
            assert!(draw(&mut c, SLOTS, 101.0), "the same widths are reported");
            assert!(!c.measurement_pending() && !c.moving());
            assert_eq!(c.frame().cloned(), frame);
            assert!(!draw(&mut c, SLOTS, 102.0), "and only once");
            open_by_hover(&mut c, 200.0);
            assert!(!c.window_hidden());
            assert_eq!(c.blur_progress(), 1.0);
        }
    }

    #[::core::prelude::v1::test]
    fn a_wider_summary_springs_the_visible_shell() {
        let mut c = shown_on("3");
        let before = c.layout().unwrap().closed.width;
        c.set_summary(true, true, 100.0);
        assert!(draw(&mut c, Slots { right: 60.0, ..SLOTS }, 101.0));
        assert!(c.moving() && !c.window_hidden());
        settle(&mut c, 101.0);
        assert_eq!(c.layout().unwrap().closed.width, before + 30.0);
        assert!(!c.window_hidden() && c.blur_progress() == 0.0);
    }

    #[::core::prelude::v1::test]
    fn a_zoom_change_measures_again() {
        let mut c = shown_on("3");
        let settings = NotchSettings { size: "custom".into(), custom_scale: 1.3, ..c.settings.clone() };
        assert_ne!(settings.zoom(), c.settings.zoom());
        c.set_settings(settings, 100.0);
        assert!(c.measurement_pending() && !c.window_hidden());
        assert!(draw(&mut c, SLOTS, 101.0));
        assert!(!c.measurement_pending() && !c.window_hidden());
    }

    // Following the main screen from the camera housing to a plain display and
    // back: other geometry, scale and outline, the same widths.
    #[::core::prelude::v1::test]
    fn another_display_measures_again_and_opens() {
        let mut c = shown_on("1");
        let mut now = 100.0;
        for main in ["3", "1", "3", "1"] {
            c.set_screens(two_screens(main), now);
            assert_eq!(c.layout().unwrap().display.id, main);
            assert_eq!(c.viewport(), Some(c.layout().unwrap().canvas), "the window moves at once");
            assert!(c.measurement_pending() && !c.window_hidden());
            assert!(draw(&mut c, SLOTS, now + 1.0));
            assert!(!c.measurement_pending() && !c.window_hidden());
            now = open_by_hover(&mut c, now + 10.0);
            assert!(!c.window_hidden() && c.blur_progress() == 1.0);
            c.set_expanded(false, now);
            now = settle(&mut c, now) + 10.0;
            assert!(!c.window_hidden() && c.blur_progress() == 0.0);
        }
        // Nothing changed: nothing is measured.
        c.set_screens(two_screens("1"), now);
        c.set_summary(true, false, now);
        assert!(!c.measurement_pending() && !draw(&mut c, SLOTS, now));
    }

    #[::core::prelude::v1::test]
    fn an_open_panel_is_not_disturbed_by_a_new_summary() {
        let mut c = shown_on("3");
        let mut now = open_by_hover(&mut c, 0.0);
        for right in [30.0, 44.0] {
            c.set_summary(true, true, now);
            assert!(c.expanded() && !c.window_hidden() && c.blur_progress() == 1.0);
            assert!(draw(&mut c, Slots { right, ..SLOTS }, now + 1.0));
            assert!(c.expanded() && !c.window_hidden());
            assert_eq!(c.frame().unwrap().progress, 1.0);
            now = settle(&mut c, now + 1.0);
        }
    }

    // A full-screen app hides the summary; the readings change meanwhile and
    // hovering brings the panel up with the same widths as before.
    #[::core::prelude::v1::test]
    fn a_summary_changed_in_full_screen_does_not_hide_the_opened_panel() {
        let mut c = shown_on("3");
        c.set_full_screen(true, 10.0);
        assert!(c.window_hidden() && !c.measurement_pending());
        c.set_summary(true, true, 20.0);
        assert!(!c.measurement_pending(), "nothing to measure while it is hidden");
        open_by_hover(&mut c, 1000.0);
        assert!(!c.window_hidden() && c.blur_progress() == 1.0);
        assert!(draw(&mut c, SLOTS, 2000.0));
        assert!(!c.window_hidden());
    }

    // "Sessions" shows nothing until a tool works: the first summary appears
    // on a window that has long been up.
    #[::core::prelude::v1::test]
    fn the_first_summary_keeps_the_quiet_shell_until_measured() {
        for main in ["1", "3"] {
            let settings = NotchSettings { enabled: true, ..Default::default() };
            let mut c = NotchController::new(settings, two_screens(main));
            c.set_summary(false, true, 0.0);
            assert_eq!(c.window_hidden(), main == "3", "only the camera housing shows without a summary");
            let quiet = c.frame().cloned();
            c.set_summary(true, true, 100.0);
            assert!(!c.summary_measured() && c.measurement_pending());
            assert_eq!(c.frame().cloned(), quiet);
            assert!(draw(&mut c, SLOTS, 101.0));
            assert!(!c.window_hidden() && !c.moving());
            assert_ne!(c.frame().cloned(), quiet);
        }
    }

    // The blur belongs to the shell: it never shows on its own.
    #[::core::prelude::v1::test]
    fn no_blur_without_a_visible_shell() {
        let settings =
            NotchSettings { enabled: true, hover_action: "open".into(), hover_delay: 200, ..Default::default() };
        let mut c = NotchController::new(settings, two_screens("3"));
        c.set_summary(true, true, 0.0);
        open_by_hover(&mut c, 0.0);
        assert_eq!(c.frame().unwrap().progress, 1.0);
        assert!(c.window_hidden() && c.blur_progress() == 0.0, "still waiting for the first widths");
        assert!(draw(&mut c, SLOTS, 2000.0));
        assert!(c.expanded() && !c.window_hidden() && c.blur_progress() == 1.0);
    }
}
