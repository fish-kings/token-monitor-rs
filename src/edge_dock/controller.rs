//! One display's dock (upstream `createDisplayDock` in
//! `edgeDock/controller.js`) as a window-free state machine: it owns the
//! intent, the reveal/retract/card state, handle growth, rail unfurl and
//! placement morph, and the drag. Each poll feeds it one cursor read; the
//! window layer then reads [`DockController::frame`] and applies the bounds,
//! opacity and pointer pass-through of the three surfaces (peek, rail, card).

use super::geometry::{self as g, CellKind, Effect, Intent, IntentInput, Metrics, Placement, Point, Rect, Side};
use super::motion::{self, CardMotion, Easing, Transition};
use super::native::Display;
use super::settings::EdgeDockSettings;

/// `CARD_FADE_IN_MS` / `CARD_FADE_OUT_MS` / `CARD_FRAME_MS` (`cardWindow.js`).
pub const FADE_IN_MS: f64 = 150.0;
pub const FADE_OUT_MS: f64 = 120.0;
pub const FRAME_MS: u64 = 16;
/// `RAIL_MORPH_MS`, `RAIL_UNFURL_MS`
const RAIL_MORPH_MS: f64 = 160.0;
const RAIL_UNFURL_MS: f64 = 600.0;
/// `.edge-dock-ring-fill` `filter 180ms ease`, `.edge-dock-stat-value`
/// `color 180ms ease, text-shadow 180ms ease` (`dock.css`).
const FOCUS_MS: f64 = 180.0;
/// Pointer travel (DIPs) that turns a rail press into a drag.
const DRAG_SLOP: f64 = 4.0;
/// `REFRESH_RESULT_HOLD_MS` / `REFRESH_FADE_OUT_MS`
const REFRESH_RESULT_HOLD_MS: f64 = 900.0;
const REFRESH_FADE_OUT_MS: f64 = 200.0;

/// What the handle window is currently showing (`peekMode`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeekMode {
    Handle,
    Refresh,
}

/// `NSHapticFeedbackPattern` (`HAPTIC_FEEDBACK_PATTERNS`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Haptic {
    /// A reveal the pointer asked for (performance time `default`).
    Generic,
    /// Entering a new cell or the refresh button (performance time `now`).
    Alignment,
}

/// The three dock windows (`SURFACES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Surface {
    Peek,
    Rail,
    Bubble,
}

/// An opacity fade between two values (`createCardWindowVisibility`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fade {
    from: f64,
    to: f64,
    start: f64,
    duration: f64,
}

impl Fade {
    fn at(&self, now: f64) -> f64 {
        if self.duration <= 0.0 {
            return self.to;
        }
        // `from + (to - from) * (1 - (1 - t)^3)`, like every card window fade.
        let t = ((now - self.start) / self.duration).clamp(0.0, 1.0);
        self.from + (self.to - self.from) * motion::ease_out_cubic(t)
    }
    fn done(&self, now: f64) -> bool {
        now - self.start >= self.duration
    }
}

/// What one surface should look like right now.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceFrame {
    pub bounds: Rect,
    pub opacity: f64,
    /// Whether the window takes the pointer (else it is click-through).
    pub takes_pointer: bool,
}

/// `layout()`: every rectangle the dock uses on its display.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub display_id: String,
    pub side: Side,
    pub work_area: Rect,
    pub rail: g::RailBounds,
    pub peek: Rect,
    pub handle: Rect,
    pub resting_handle: Rect,
    pub trigger: Option<Rect>,
    pub overshoot: Option<Rect>,
    pub wake: Option<Rect>,
    pub approach: Option<Rect>,
    pub bubble: Option<g::BubbleBounds>,
    pub bubble_width: f64,
    pub refresh: Rect,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Drag {
    grab_x: f64,
    grab_y: f64,
    started: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RailMotion {
    from: f64,
    from_x: f64,
    started: f64,
}

/// What the rail page needs to paint (`renderPayload('rail')` subset).
#[derive(Debug, Clone, PartialEq)]
pub struct RailPaint {
    pub side: Side,
    pub scale: f64,
    pub metrics: Metrics,
    pub cells: g::CellLayout,
    pub width: f64,
    pub height: f64,
    /// The silhouette's grown length while unfurling (`railBodyLength`).
    pub body_length: f64,
    /// 0 attached … 1 floating capsule (`railMorphProgress`).
    pub floating_progress: f64,
    pub open_cell: Option<usize>,
    /// Each cell's focus cue, 0…1 (`.is-focused`'s 180ms `ease` transitions).
    pub focus: Vec<f64>,
    pub dragging: bool,
}

/// A placement the user dropped, to persist (`onPlacementChange`).
#[derive(Debug, Clone, PartialEq)]
pub struct Dropped {
    pub placement: Placement,
    pub display_id: Option<String>,
    pub all_displays: bool,
}

pub struct DockController {
    pub settings: EdgeDockSettings,
    /// `fixedDisplay`: set in all-displays mode.
    fixed_display: Option<Display>,
    displays: Vec<Display>,
    cells: Vec<CellKind>,
    cells_received: bool,
    held_reveal: bool,
    pub intent: Intent,
    rail_visible: bool,
    bubble_cell: Option<usize>,
    bubble_visible: bool,
    /// The card's content height in page units (`bubbleHeight`).
    bubble_height: f64,
    /// The card's painted frame at rest (`bubbleFrame`) and its spring.
    bubble_frame: Option<g::BubbleBounds>,
    bubble_motion: Option<CardMotion>,
    /// A card switch asked the next placement to animate (`placeBubble({ animate })`).
    bubble_animate: bool,
    /// The focus cue per cell (`focusCellId`, eased in and out).
    focus: Vec<Transition>,
    peek_near: bool,
    handle_growth: f64,
    handle_fade: Option<Fade>,
    pointer_on_rail: bool,
    hovered_cell: Option<usize>,
    drag: Option<Drag>,
    placement_override: Option<(Placement, Option<String>)>,
    rail_motion: Option<RailMotion>,
    rail_unfurl: Option<f64>,
    /// `railReveal`: counts real reveals, for the page's entrance.
    pub rail_reveal: u32,
    fades: [Fade; 3],
    pub reduced_motion: bool,
    /// The last drop, taken by the window layer to save.
    dropped: Option<Dropped>,
    /// A rail press not yet past the drag slop: grab offsets, first cursor.
    press: Option<(f64, f64, Option<Point>)>,
    /// Whether another app is full screen on the dock's display.
    full_screen: bool,
    pub peek_mode: PeekMode,
    refresh_visible: bool,
    refresh_hovered: bool,
    /// Keeps the button up while a refresh runs and briefly after.
    refresh_hold_until: f64,
    refresh_requested: bool,
    /// The cell (or the refresh button, `usize::MAX`) last ticked.
    haptic_target: Option<usize>,
    haptics: Vec<Haptic>,
}

impl DockController {
    pub fn new(settings: EdgeDockSettings, displays: Vec<Display>, fixed_display: Option<Display>) -> Self {
        let hidden = Fade { from: 0.0, to: 0.0, start: 0.0, duration: 0.0 };
        DockController {
            settings,
            fixed_display,
            displays,
            cells: Vec::new(),
            cells_received: false,
            held_reveal: false,
            intent: Intent::new(),
            rail_visible: false,
            bubble_cell: None,
            bubble_visible: false,
            bubble_height: 0.0,
            bubble_frame: None,
            bubble_motion: None,
            bubble_animate: false,
            focus: Vec::new(),
            peek_near: false,
            handle_growth: 0.0,
            handle_fade: None,
            pointer_on_rail: false,
            hovered_cell: None,
            drag: None,
            placement_override: None,
            rail_motion: None,
            rail_unfurl: None,
            rail_reveal: 0,
            fades: [hidden; 3],
            reduced_motion: false,
            dropped: None,
            press: None,
            full_screen: false,
            peek_mode: PeekMode::Handle,
            refresh_visible: false,
            refresh_hovered: false,
            refresh_hold_until: 0.0,
            refresh_requested: false,
            haptic_target: None,
            haptics: Vec::new(),
        }
    }

    pub fn fixed_display_id(&self) -> Option<&str> {
        self.fixed_display.as_ref().map(|d| d.id.as_str())
    }

    fn placement(&self) -> (Placement, Option<String>) {
        if let Some(p) = &self.placement_override {
            return p.clone();
        }
        let s = &self.settings;
        if let Some(fixed) = &self.fixed_display {
            let saved = s.display_placements.iter().find(|(id, _)| *id == fixed.id).map(|(_, p)| *p);
            let placement = saved.unwrap_or(Placement {
                side: s.side_for_mode(true),
                offset: g::EDGE_DOCK_DEFAULT_OFFSET,
                floating_x: None,
            });
            return (placement, Some(fixed.id.clone()));
        }
        (
            Placement {
                side: s.side_for_mode(false),
                offset: s.offset.unwrap_or(g::EDGE_DOCK_DEFAULT_OFFSET),
                floating_x: s.floating_x,
            },
            s.display_id.clone(),
        )
    }

    /// `display()`: the fixed display, the saved one, else the primary.
    pub fn display(&self) -> Option<&Display> {
        if let Some(fixed) = &self.fixed_display {
            return Some(fixed);
        }
        let (_, id) = self.placement();
        id.and_then(|id| self.displays.iter().find(|d| d.id == id)).or_else(|| self.displays.first())
    }

    fn always_visible(&self) -> bool {
        if self.placement().0.floating_x.is_some() {
            return true;
        }
        // `alwaysExceptFullScreen` is `always` on the desktop and `autoHide`
        // while a full-screen app covers the dock's display.
        match self.settings.mode.as_str() {
            "always" => true,
            "alwaysExceptFullScreen" => !self.full_screen,
            _ => false,
        }
    }

    /// `dockScale()`: the asked size, or the largest that fits the display.
    pub fn dock_scale(&self) -> f64 {
        g::fitting_scale(self.display().map(|d| &d.work_area), &self.cells, self.settings.scale())
    }

    pub fn bubble_scale(&self) -> f64 {
        self.settings.bubble_scale(self.dock_scale())
    }

    pub fn metrics(&self) -> Metrics {
        g::scaled_metrics(self.dock_scale())
    }

    fn handle_size(&self, m: &Metrics) -> (f64, f64) {
        let lerp = |a: f64, b: f64| ((a + (b - a) * self.handle_growth) * 4.0).round() / 4.0;
        (lerp(m.handle_width, m.handle_near_width), lerp(m.handle_length, m.handle_near_length))
    }

    fn max_card_height(&self) -> Option<f64> {
        let wa = self.display()?.work_area;
        Some(((wa.height - g::EDGE_DOCK_METRICS.screen_margin * 2.0) / self.bubble_scale()).floor())
    }

    /// `layout()`
    pub fn layout(&self) -> Option<Layout> {
        let current = self.display()?;
        let (Placement { side: dock_side, offset, floating_x }, _) = self.placement();
        let wa = current.work_area;
        let m = self.metrics();
        let rail = g::rail_bounds(&wa, dock_side, offset, floating_x, &self.cells, &m);
        let side = match floating_x {
            None => dock_side,
            Some(_) if rail.rect.x + rail.rect.width / 2.0 < wa.x + wa.width / 2.0 => Side::Left,
            Some(_) => Side::Right,
        };
        let card_space = if side == Side::Left { wa.right() - rail.rect.right() } else { rail.rect.x - wa.x };
        let bm = g::scaled_metrics(self.bubble_scale());
        let bubble_width = bm.bubble_width.min(card_space - bm.bubble_gap - bm.bubble_tail - bm.screen_margin);
        let peek = g::peek_bounds(&wa, side, &rail.rect, &m);
        let handle = g::handle_bounds(side, &peek, Some(self.handle_size(&m)), &m);
        let resting_handle = g::handle_bounds(side, &peek, None, &m);
        let trigger = g::trigger_bounds(&wa, Some(&current.bounds), side, &rail.rect, &m);
        let overshoot = g::overshoot_bounds(side, &trigger, &m);
        let (wake, approach) = g::handle_zones(side, &peek, &m);
        let bubble_scale = self.bubble_scale();
        let height =
            g::js_round(self.bubble_height.min(self.max_card_height().unwrap_or(f64::INFINITY)) * bubble_scale);
        let bubble = self
            .bubble_cell
            .map(|cell| g::bubble_bounds(&rail, cell, height, None, &wa, side, &Metrics { bubble_width, ..bm }));
        let refresh = g::refresh_bounds(&current.bounds, &rail.rect, &m);
        let docked = floating_x.is_none();
        Some(Layout {
            display_id: current.id.clone(),
            side,
            work_area: wa,
            rail,
            peek,
            handle,
            resting_handle,
            trigger: docked.then_some(trigger),
            overshoot: docked.then_some(overshoot),
            wake: docked.then_some(wake),
            approach: docked.then_some(approach),
            bubble,
            bubble_width,
            refresh,
        })
    }

    fn set_visible(&mut self, surface: Surface, visible: bool, duration: f64, now: f64) {
        let i = surface as usize;
        let current = self.fades[i].at(now);
        let to = if visible { 1.0 } else { 0.0 };
        if self.fades[i].to == to && (current == to || !self.fades[i].done(now)) {
            return;
        }
        let duration = if self.reduced_motion { 0.0 } else { duration };
        self.fades[i] = Fade { from: current, to, start: now, duration };
    }

    /// `setCells`: the cell list changed (a provider appeared or went away).
    pub fn set_cells(&mut self, cells: Vec<CellKind>, now: f64) {
        self.cells = cells;
        self.cells_received = true;
        let effects = self.intent.clamp_cell(self.cells.len());
        self.apply(effects, now);
        if self.held_reveal {
            self.reveal_rail(now);
        }
    }

    /// `sync()`: settings changed.
    pub fn set_settings(&mut self, settings: EdgeDockSettings, now: f64) {
        self.settings = settings;
        self.sync_always_visible(now);
        if !self.rail_visible {
            self.show_peek(now);
        }
    }

    pub fn set_displays(&mut self, displays: Vec<Display>) {
        if let Some(fixed) = &self.fixed_display
            && let Some(next) = displays.iter().find(|d| d.id == fixed.id)
        {
            self.fixed_display = Some(next.clone());
        }
        self.displays = displays;
    }

    /// Start: an always-visible dock reveals at once.
    pub fn start(&mut self, now: f64) {
        self.sync_always_visible(now);
        self.show_peek(now);
    }

    fn sync_always_visible(&mut self, now: f64) {
        let always = self.always_visible();
        if always == self.intent.always {
            return;
        }
        let effects = self.intent.set_always(always);
        self.apply(effects, now);
        if !always && !self.intent.pinned {
            let effects = self.intent.retract();
            self.apply(effects, now);
        }
    }

    fn show_peek(&mut self, now: f64) {
        if self.rail_visible {
            return;
        }
        self.set_peek_mode(PeekMode::Handle, now);
        let visible = !self.always_visible();
        self.set_visible(Surface::Peek, visible, FADE_IN_MS, now);
    }

    /// `setPeekMode`: swap the hidden peek's role in place.
    fn set_peek_mode(&mut self, mode: PeekMode, now: f64) {
        if self.peek_mode == mode {
            return;
        }
        self.set_visible(Surface::Peek, false, 0.0, now);
        self.peek_mode = mode;
        self.refresh_visible = false;
    }

    /// `syncRefresh`: the refresh button sits under a visible rail.
    fn sync_refresh(&mut self, now: f64) {
        let visible = self.settings.refresh_enabled
            && self.rail_visible
            && self.drag.is_none()
            && self.rail_motion.is_none()
            && self.rail_unfurl.is_none()
            && (!self.always_visible() || self.refresh_hovered || now < self.refresh_hold_until);
        if !visible {
            if self.refresh_visible {
                let fade = if self.always_visible() { REFRESH_FADE_OUT_MS } else { FADE_OUT_MS };
                self.set_visible(Surface::Peek, false, fade, now);
            }
            self.refresh_visible = false;
            return;
        }
        self.set_peek_mode(PeekMode::Refresh, now);
        if !self.refresh_visible {
            self.set_visible(Surface::Peek, true, FADE_IN_MS, now);
        }
        self.refresh_visible = true;
    }

    /// Set by the full-screen probe (`refreshFullScreen`).
    pub fn set_full_screen(&mut self, full_screen: bool, now: f64) {
        if full_screen == self.full_screen {
            return;
        }
        self.full_screen = full_screen;
        self.sync_always_visible(now);
        if !self.rail_visible {
            self.show_peek(now);
        }
    }

    pub fn wants_full_screen_probe(&self) -> bool {
        self.settings.mode == "alwaysExceptFullScreen"
    }

    /// The haptic ticks since the last call (`hapticTick`), when enabled.
    pub fn take_haptics(&mut self) -> Vec<Haptic> {
        let ticks = std::mem::take(&mut self.haptics);
        if self.settings.haptic { ticks } else { Vec::new() }
    }

    /// Whether the refresh button was pressed since the last call.
    pub fn take_refresh_request(&mut self) -> bool {
        std::mem::take(&mut self.refresh_requested)
    }

    /// `refreshInFlight` settled: hold the result briefly, then let it go.
    pub fn refresh_finished(&mut self, now: f64) {
        self.refresh_hold_until = now + REFRESH_RESULT_HOLD_MS;
    }

    fn reveal_rail(&mut self, now: f64) {
        if !self.cells_received {
            self.held_reveal = true;
            return;
        }
        self.held_reveal = false;
        let entering = !self.rail_visible;
        self.rail_visible = true;
        if entering {
            self.rail_reveal += 1;
            // Only a rail that appears by itself takes the time to unfurl.
            if self.always_visible() && !self.reduced_motion {
                self.rail_unfurl = Some(now);
            }
            let duration = if self.rail_unfurl.is_some() { 0.0 } else { FADE_IN_MS };
            self.set_visible(Surface::Rail, true, duration, now);
            self.haptic_target = None;
        }
        if self.peek_mode == PeekMode::Handle {
            self.set_visible(Surface::Peek, false, 0.0, now);
        }
        self.sync_refresh(now);
    }

    fn retract_rail(&mut self, now: f64) {
        self.held_reveal = false;
        self.rail_unfurl = None;
        self.hide_bubble(now);
        if self.rail_visible {
            self.rail_visible = false;
            self.set_visible(Surface::Rail, false, FADE_OUT_MS, now);
        }
        self.show_peek(now);
    }

    fn show_bubble(&mut self, cell: usize, now: f64) {
        if !self.bubble_visible {
            self.set_visible(Surface::Bubble, false, 0.0, now);
        } else if self.bubble_cell != Some(cell) {
            // Card switches animate (`placeBubble({ animate: switched })`).
            self.bubble_animate = true;
        }
        self.bubble_cell = Some(cell);
        self.sync_focus(now);
        // GPUI paints synchronously, so the card shows once it has a height.
        if self.bubble_height > 0.0 {
            self.bubble_visible = true;
            self.set_visible(Surface::Bubble, true, FADE_IN_MS, now);
        }
    }

    fn hide_bubble(&mut self, now: f64) {
        self.bubble_cell = None;
        self.sync_focus(now);
        // `cancelBubbleMotion`
        self.bubble_motion = None;
        self.bubble_animate = false;
        if self.bubble_visible {
            self.bubble_visible = false;
            self.set_visible(Surface::Bubble, false, FADE_OUT_MS, now);
        }
    }

    /// `edgeDock:bubbleSize`: the card reports its content height (page units).
    pub fn set_bubble_height(&mut self, height: f64, now: f64) {
        self.bubble_height = height;
        if let Some(cell) = self.bubble_cell
            && !self.bubble_visible
            && height > 0.0
        {
            self.show_bubble(cell, now);
        }
    }

    fn apply(&mut self, effects: Vec<Effect>, now: f64) {
        for effect in effects {
            match effect {
                Effect::Reveal => self.reveal_rail(now),
                Effect::Retract => self.retract_rail(now),
                Effect::Bubble(None) => self.hide_bubble(now),
                Effect::Bubble(Some(cell)) => self.show_bubble(cell, now),
            }
        }
    }

    /// `edgeDock:click` on the handle: reveal.
    pub fn click_peek(&mut self, now: f64) {
        if self.peek_mode == PeekMode::Refresh {
            // `edgeDock:refreshLimits`: the button stays up until it settles.
            self.refresh_requested = true;
            self.refresh_hold_until = now + 60_000.0;
            return;
        }
        let effects = self.intent.reveal(false);
        self.apply(effects, now);
    }

    /// `edgeDock:click` on a rail cell: open its card at once.
    pub fn click_cell(&mut self, index: usize, now: f64) {
        if index >= self.cells.len() || self.bubble_cell == Some(index) {
            return;
        }
        self.intent.focus_cell(Some(index));
        self.show_bubble(index, now);
    }

    /// A press on the rail (page units). It becomes a drag once the held
    /// pointer travels past the slop, as the page's pointer handler does;
    /// a release before that is a plain click.
    pub fn press(&mut self, grab_x: f64, grab_y: f64) {
        if self.rail_visible && self.drag.is_none() {
            self.press = Some((grab_x, grab_y, None));
        }
    }

    /// `handleDragStart`; offsets in page units.
    fn drag_start(&mut self, grab_x: f64, grab_y: f64, now: f64) {
        if !self.rail_visible {
            return;
        }
        self.drag = Some(Drag { grab_x: grab_x.max(0.0), grab_y: grab_y.max(0.0), started: now });
        self.placement_override = Some(self.placement());
        self.hide_bubble(now);
        self.intent.tick(IntentInput { dragging: true, ..Default::default() }, now);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn dragging(&self) -> bool {
        self.drag.is_some()
    }

    fn rail_morph_progress(&self, now: f64) -> f64 {
        let target = if self.placement().0.floating_x.is_none() { 0.0 } else { 1.0 };
        match self.rail_motion {
            Some(m) => {
                let t = ((now - m.started) / RAIL_MORPH_MS).min(1.0);
                m.from + (target - m.from) * (1.0 - (1.0 - t).powi(3))
            }
            None => target,
        }
    }

    fn follow_drag(&mut self, point: Point, now: f64) {
        let Some(drag) = self.drag else { return };
        let target = if self.fixed_display.is_some() {
            self.fixed_display.clone()
        } else {
            nearest_display(&self.displays, point).cloned().or_else(|| self.display().cloned())
        };
        let Some(target) = target else { return };
        let scale = g::fitting_scale(Some(&target.work_area), &self.cells, self.settings.scale());
        let next = g::placement_for_drop(
            &target.work_area,
            point,
            &g::scaled_metrics(scale),
            Some(drag.grab_x * scale),
            drag.grab_y * scale,
            &self.cells,
        );
        let (previous, _) = self.placement();
        let changed_mode = next.floating_x.is_none() != previous.floating_x.is_none();
        let from = self.rail_morph_progress(now);
        let from_x = self.layout().map(|l| l.rail.rect.x).unwrap_or(0.0);
        self.placement_override = Some((next, Some(target.id.clone())));
        if changed_mode && !self.reduced_motion {
            self.rail_motion = Some(RailMotion { from, from_x, started: now });
        }
    }

    /// `handleDragEnd`
    pub fn drag_end(&mut self, point: Option<Point>, cancelled: bool, now: f64) {
        if self.drag.is_none() {
            return;
        }
        if let (false, Some(p)) = (cancelled, point) {
            self.follow_drag(p, now);
        }
        let last = self.placement_override.take();
        self.drag = None;
        if cancelled {
            self.rail_motion = None;
        }
        if let (false, Some((placement, display_id))) = (cancelled, last) {
            let all_displays = self.fixed_display.is_some();
            self.settings.apply_placement(placement, display_id.clone(), all_displays);
            self.dropped = Some(Dropped { placement, display_id, all_displays });
        }
        let effects = self.intent.set_always(self.always_visible());
        self.apply(effects, now);
    }

    /// The drop to persist, once.
    pub fn take_dropped(&mut self) -> Option<Dropped> {
        self.dropped.take()
    }

    /// `poll()`: one cursor observation.
    pub fn poll(&mut self, point: Point, primary_down: Option<bool>, now: f64) {
        if let Some((gx, gy, origin)) = self.press {
            if primary_down != Some(true) {
                self.press = None;
            } else if let Some(o) = origin {
                if (point.x - o.x).abs().max((point.y - o.y).abs()) > DRAG_SLOP {
                    self.press = None;
                    self.drag_start(gx, gy, now);
                }
            } else {
                self.press = Some((gx, gy, Some(point)));
            }
        }
        if self.drag.is_some() {
            self.tick_drag(point, primary_down, now);
            self.advance(now);
            return;
        }
        let Some(current) = self.layout() else { return };
        let Intent { revealed, always, pinned, .. } = self.intent.clone();
        let trigger =
            if revealed && self.fixed_display.as_ref().is_none_or(|d| g::rect_contains(Some(&d.bounds), point)) {
                current.overshoot
            } else {
                current.trigger
            };
        let bubble_rect = self.bubble_visible.then(|| current.bubble.map(|b| b.rect)).flatten();
        let in_refresh = self.refresh_visible && g::rect_contains(Some(&current.refresh), point);
        let in_refresh_corridor = self.refresh_visible
            && g::rect_contains(Some(&g::refresh_corridor(&current.rail.rect, &current.refresh)), point);
        if in_refresh {
            // The action takes precedence over a card it overlaps.
            self.intent.focus_cell(None);
            self.hide_bubble(now);
        }
        let input = IntentInput {
            dragging: false,
            in_trigger: !always
                && !pinned
                && (revealed || self.settings.trigger_range != "handle")
                && g::rect_contains(trigger.as_ref(), point),
            in_peek: !revealed && g::rect_contains(Some(&current.resting_handle), point),
            in_wake: !revealed && g::rect_contains(current.wake.as_ref(), point) && primary_down == Some(false),
            in_rail: revealed
                && (g::rect_contains(Some(&current.rail.rect), point) || in_refresh || in_refresh_corridor),
            in_bubble: g::rect_contains(bubble_rect.as_ref(), point),
            in_corridor: g::rect_contains(
                g::corridor_bounds(Some(&current.rail.rect), bubble_rect.as_ref(), 6.0).as_ref(),
                point,
            ),
            cell_index: if revealed {
                g::cell_at(point, &current.rail, self.cells.len(), &self.metrics())
            } else {
                None
            },
        };
        self.pointer_on_rail = input.in_rail;
        self.hovered_cell = input.cell_index;
        // The readouts' and the refresh button's enter-once tick.
        let target = if in_refresh { Some(usize::MAX) } else { input.cell_index };
        if target != self.haptic_target {
            if target.is_some() {
                self.haptics.push(Haptic::Alignment);
            }
            self.haptic_target = target;
        }
        // trackHandlePointer
        let near = !revealed && g::rect_contains(current.approach.as_ref(), point);
        if near != self.peek_near {
            self.peek_near = near;
            let to = if near { 1.0 } else { 0.0 };
            let duration = if self.reduced_motion { 0.0 } else { FADE_IN_MS };
            self.handle_fade = Some(Fade { from: self.handle_growth, to, start: now, duration });
        }
        let effects = self.intent.tick(input, now);
        // A reveal the pointer asked for answers with a tick.
        if effects.contains(&Effect::Reveal) && !self.always_visible() {
            self.haptics.push(Haptic::Generic);
        }
        self.apply(effects, now);
        self.refresh_hovered = input.in_rail || input.in_bubble || input.in_corridor;
        self.sync_refresh(now);
        self.advance(now);
    }

    fn tick_drag(&mut self, point: Point, primary_down: Option<bool>, now: f64) {
        let Some(drag) = self.drag else { return };
        if primary_down == Some(false) && now - drag.started > 80.0 {
            self.drag_end(Some(point), false, now);
        } else if primary_down.is_none() && now - drag.started > 80.0 {
            self.drag_end(None, true, now);
        } else {
            self.follow_drag(point, now);
        }
    }

    /// Steps the timed motions (handle growth, unfurl, morph).
    fn advance(&mut self, now: f64) {
        if let Some(f) = self.handle_fade {
            // Eased like the window fades.
            let t = if f.duration <= 0.0 { 1.0 } else { ((now - f.start) / f.duration).clamp(0.0, 1.0) };
            self.handle_growth = f.from + (f.to - f.from) * (1.0 - (1.0 - t).powi(3));
            if t >= 1.0 {
                self.handle_fade = None;
            }
        }
        if self.rail_unfurl.is_some_and(|s| now - s >= RAIL_UNFURL_MS) {
            self.rail_unfurl = None;
        }
        if self.rail_motion.is_some_and(|m| now - m.started >= RAIL_MORPH_MS) {
            self.rail_motion = None;
        }
        self.sync_bubble(now);
    }

    /// Whether anything is mid-motion (the window layer polls at frame rate).
    pub fn animating(&self, now: f64) -> bool {
        self.handle_fade.is_some()
            || self.rail_unfurl.is_some()
            || self.rail_motion.is_some()
            || self.bubble_motion.is_some()
            || self.fades.iter().any(|f| !f.done(now))
            || self.focus.iter().any(|f| !f.done(now))
    }

    /// `.is-focused` follows `focusCellId` (the open card's cell): the ring's
    /// glow (`filter 180ms ease`) and the readout's accent (`color,
    /// text-shadow 180ms ease`) ease in and out instead of switching.
    fn sync_focus(&mut self, now: f64) {
        let count = self.cells.len().max(self.bubble_cell.map_or(0, |c| c + 1));
        self.focus.resize(count, Transition::resting(0.0, FOCUS_MS, Easing::Ease));
        for (i, t) in self.focus.iter_mut().enumerate() {
            t.retarget(if self.bubble_cell == Some(i) { 1.0 } else { 0.0 }, now, self.reduced_motion);
        }
    }

    /// Whether any cell's focus cue is still easing.
    pub fn focus_animating(&self, now: f64) -> bool {
        self.focus.iter().any(|f| !f.done(now))
    }

    /// Cell `index`'s focus cue at `now`, 0…1.
    pub fn focus_progress(&self, index: usize, now: f64) -> f64 {
        self.focus.get(index).map_or(0.0, |t| t.at(now))
    }

    /// Ask the next card placement to animate (a history section unfolding
    /// or folding: `wasExpanded !== expanded`).
    pub fn animate_next_placement(&mut self) {
        if self.bubble_visible {
            self.bubble_animate = true;
        }
    }

    /// `placeBubble`: follow the card's target. Card switches spring from the
    /// painted frame; a target that moves mid-spring retargets from the frame
    /// on screen with its velocity, never from the old destination. Live
    /// size updates at rest are placed directly.
    pub fn sync_bubble(&mut self, now: f64) {
        let target = if self.bubble_visible { self.layout().and_then(|l| l.bubble) } else { None };
        let Some(target) = target else {
            self.bubble_motion = None;
            self.bubble_animate = false;
            if let Some(b) = self.layout().and_then(|l| l.bubble) {
                self.bubble_frame = Some(b);
            }
            return;
        };
        let to = card_keys(&target);
        let animate = std::mem::take(&mut self.bubble_animate);
        if let Some(m) = self.bubble_motion
            && m.to == to
        {
            if m.done(now) || self.reduced_motion {
                self.bubble_motion = None;
                self.bubble_frame = Some(target);
            }
            return;
        }
        let (from, velocity) = match self.bubble_motion {
            Some(m) => m.sample(now),
            None => (self.bubble_frame.as_ref().map_or(to, card_keys), [0.0; 5]),
        };
        let moving = (animate || self.bubble_motion.is_some()) && !self.reduced_motion && from != to;
        self.bubble_motion = moving.then_some(CardMotion { from, to, initial_velocity: velocity, started: now });
        if !moving {
            self.bubble_frame = Some(target);
        }
    }

    /// The card's frame on screen at `now` (the spring's sample mid-motion).
    pub fn bubble_paint(&self, now: f64) -> Option<g::BubbleBounds> {
        match self.bubble_motion {
            Some(m) => {
                let (k, _) = m.sample(now);
                Some(g::BubbleBounds { rect: Rect::new(k[0], k[1], k[2], k[3]), tail_y: k[4] })
            }
            None => self.bubble_frame.or_else(|| self.layout().and_then(|l| l.bubble)),
        }
    }

    /// Whether the card is springing (the page paints every display frame).
    pub fn bubble_moving(&self) -> bool {
        self.bubble_motion.is_some()
    }

    /// `edgeDockPollDelay`
    pub fn poll_delay_ms(&self, now: f64) -> u64 {
        if self.animating(now) {
            return FRAME_MS;
        }
        g::poll_delay_ms(self.drag.is_some(), self.intent.revealed, self.peek_near)
    }

    fn rail_body_length(&self, height: f64, now: f64) -> f64 {
        let Some(started) = self.rail_unfurl else { return height };
        let m = self.metrics();
        let seed = height.min((m.shoulder + m.rail_radius) * 2.0);
        let t = ((now - started) / RAIL_UNFURL_MS).min(1.0);
        ((seed + (height - seed) * (1.0 - (1.0 - t).powi(3))) * 4.0).round() / 4.0
    }

    /// The rail page's paint state.
    pub fn rail_paint(&self, now: f64) -> Option<RailPaint> {
        let l = self.layout()?;
        Some(RailPaint {
            side: l.side,
            scale: self.dock_scale(),
            metrics: self.metrics(),
            width: l.rail.rect.width,
            height: l.rail.rect.height,
            body_length: self.rail_body_length(l.rail.rect.height, now),
            floating_progress: self.rail_morph_progress(now),
            focus: (0..l.rail.cells.tops.len()).map(|i| self.focus_progress(i, now)).collect(),
            cells: l.rail.cells,
            open_cell: self.bubble_cell,
            dragging: self.drag.is_some(),
        })
    }

    pub fn bubble_height(&self) -> f64 {
        self.bubble_height
    }

    pub fn bubble_cell(&self) -> Option<usize> {
        self.bubble_cell
    }

    /// Whether the card window is showing (`bubbleVisible`).
    pub fn bubble_shown(&self) -> bool {
        self.bubble_visible
    }

    /// Every surface's bounds, opacity and pointer state at `now`.
    pub fn frame(&self, now: f64) -> Option<[SurfaceFrame; 3]> {
        let l = self.layout()?;
        let mut rail = l.rail.rect;
        if let Some(m) = self.rail_motion {
            let t = ((now - m.started) / RAIL_MORPH_MS).min(1.0);
            rail.x = g::js_round(m.from_x + (rail.x - m.from_x) * (1.0 - (1.0 - t).powi(3)));
        }
        let opacity = |s: Surface| self.fades[s as usize].at(now);
        let bubble = match self.bubble_paint(now) {
            Some(b) if l.bubble.is_some() => b.rect,
            _ => l.bubble.map(|b| b.rect).unwrap_or(Rect::new(rail.x, rail.y, 1.0, 1.0)),
        };
        let (peek, peek_pointer) = match self.peek_mode {
            PeekMode::Handle => (l.peek, self.fades[0].to > 0.0 && !self.intent.revealed),
            PeekMode::Refresh => (l.refresh, self.refresh_visible),
        };
        Some([
            SurfaceFrame { bounds: peek, opacity: opacity(Surface::Peek), takes_pointer: peek_pointer },
            SurfaceFrame { bounds: rail, opacity: opacity(Surface::Rail), takes_pointer: self.rail_visible },
            SurfaceFrame { bounds: bubble, opacity: opacity(Surface::Bubble), takes_pointer: self.bubble_visible },
        ])
    }

    /// The handle's current size inside the peek window.
    pub fn handle_paint(&self) -> Option<(Side, Rect, Rect)> {
        let l = self.layout()?;
        Some((l.side, l.peek, l.handle))
    }
}

fn card_keys(b: &g::BubbleBounds) -> motion::CardKeys {
    [b.rect.x, b.rect.y, b.rect.width, b.rect.height, b.tail_y]
}

/// `screen.getDisplayNearestPoint`
pub fn nearest_display(displays: &[Display], point: Point) -> Option<&Display> {
    displays.iter().min_by(|a, b| distance(&a.bounds, point).total_cmp(&distance(&b.bounds, point)))
}

fn distance(r: &Rect, p: Point) -> f64 {
    let dx = (r.x - p.x).max(0.0).max(p.x - r.right());
    let dy = (r.y - p.y).max(0.0).max(p.y - r.bottom());
    dx * dx + dy * dy
}

#[cfg(test)]
mod tests {
    use super::*;

    fn display() -> Display {
        Display {
            id: "1".into(),
            bounds: Rect::new(0.0, 0.0, 1440.0, 900.0),
            work_area: Rect::new(0.0, 25.0, 1440.0, 875.0),
        }
    }

    fn dock(mode: &str) -> DockController {
        let settings = EdgeDockSettings { enabled: true, mode: mode.into(), ..Default::default() };
        let mut d = DockController::new(settings, vec![display()], None);
        d.reduced_motion = true;
        d.set_cells(vec![CellKind::Provider; 3], 0.0);
        d.start(0.0);
        d
    }

    #[::core::prelude::v1::test]
    fn auto_hide_shows_handle_then_reveals_on_edge_dwell_and_retracts() {
        let mut d = dock("autoHide");
        let [peek, rail, _] = d.frame(0.0).unwrap();
        assert_eq!((peek.opacity, rail.opacity), (1.0, 0.0));
        assert_eq!(peek.bounds.right(), 1440.0);
        // In the trigger strip but away from the handle (whose fast path is 60ms).
        let edge = Point { x: 1439.0, y: rail.bounds.y + 4.0 };
        d.poll(edge, Some(false), 0.0);
        d.poll(edge, Some(false), 100.0);
        assert!(!d.intent.revealed);
        d.poll(edge, Some(false), 200.0);
        let [peek, rail, _] = d.frame(200.0).unwrap();
        assert_eq!((peek.opacity, rail.opacity), (0.0, 1.0));
        assert!(rail.takes_pointer);
        let away = Point { x: 500.0, y: 500.0 };
        d.poll(away, Some(false), 300.0);
        d.poll(away, Some(false), 300.0 + g::timing::HIDE_DELAY_MS);
        let [peek, rail, _] = d.frame(1000.0).unwrap();
        assert_eq!((peek.opacity, rail.opacity), (1.0, 0.0));
    }

    #[::core::prelude::v1::test]
    fn always_visible_reveals_without_handle_and_hover_opens_card() {
        let mut d = dock("always");
        let [peek, rail, bubble] = d.frame(0.0).unwrap();
        assert_eq!((peek.opacity, rail.opacity, bubble.opacity), (0.0, 1.0, 0.0));
        let m = g::EDGE_DOCK_METRICS;
        let cell = Point { x: rail.bounds.x + 32.0, y: rail.bounds.y + m.shoulder + m.padding + 10.0 };
        d.poll(cell, Some(false), 0.0);
        d.poll(cell, Some(false), g::timing::BUBBLE_DELAY_MS);
        assert_eq!(d.bubble_cell(), Some(0));
        d.set_bubble_height(200.0, 100.0);
        let [_, rail, bubble] = d.frame(100.0).unwrap();
        assert_eq!(bubble.opacity, 1.0);
        assert_eq!(bubble.bounds.right() + m.bubble_gap, rail.bounds.x);
    }

    #[::core::prelude::v1::test]
    fn card_switch_springs_retargets_mid_flight_and_focus_eases() {
        let mut d = dock("always");
        d.reduced_motion = false;
        d.click_cell(0, 0.0);
        d.set_bubble_height(200.0, 0.0);
        d.sync_bubble(0.0);
        // Opening places the card directly (only a visible card springs).
        assert!(!d.bubble_moving());
        let first = d.bubble_paint(0.0).unwrap();
        // The focus cue eases in over 180ms `ease`.
        let half = d.focus_progress(0, 90.0);
        assert!(half > 0.5 && half < 1.0);
        assert_eq!(d.focus_progress(0, 180.0), 1.0);
        // A switch springs from the painted frame toward the new cell.
        d.click_cell(2, 1000.0);
        d.sync_bubble(1000.0);
        assert!(d.bubble_moving());
        let target = d.layout().unwrap().bubble.unwrap();
        assert_eq!(d.bubble_paint(1000.0).unwrap(), first);
        let mid = d.bubble_paint(1080.0).unwrap();
        assert!(mid.rect.y > first.rect.y && mid.rect.y < target.rect.y);
        // The old cell fades out while the new one fades in.
        assert!(d.focus_progress(0, 1090.0) < 1.0 && d.focus_progress(2, 1090.0) > 0.0);
        // A rapid move back retargets from the frame on screen: no jump.
        d.click_cell(0, 1080.0);
        d.sync_bubble(1080.0);
        assert_eq!(d.bubble_paint(1080.0).unwrap(), mid);
        // Momentum carries it on briefly before it turns back.
        assert!(d.bubble_paint(1090.0).unwrap().rect.y >= mid.rect.y);
        d.sync_bubble(1080.0 + motion::CARD_MOVE_MS);
        assert!(!d.bubble_moving());
        assert_eq!(d.bubble_paint(2000.0).unwrap(), first);
        assert_eq!(d.frame(2000.0).unwrap()[2].bounds, first.rect);
        // Reduced motion: switches land at once.
        d.reduced_motion = true;
        d.click_cell(2, 3000.0);
        d.sync_bubble(3000.0);
        assert!(!d.bubble_moving());
        assert_eq!(d.bubble_paint(3000.0).unwrap(), target);
        assert_eq!(d.focus_progress(2, 3000.0), 1.0);
    }

    #[::core::prelude::v1::test]
    fn dragging_to_the_left_edge_persists_the_placement() {
        let mut d = dock("always");
        let on_rail = Point { x: 1410.0, y: 300.0 };
        // A press released in place is a click, not a drag.
        d.press(32.0, 40.0);
        d.poll(on_rail, Some(true), 0.0);
        d.poll(on_rail, Some(false), 10.0);
        assert!(!d.dragging() && d.take_dropped().is_none());
        d.press(32.0, 40.0);
        d.poll(on_rail, Some(true), 20.0);
        d.poll(Point { x: 1300.0, y: 300.0 }, Some(true), 30.0);
        assert!(d.dragging());
        d.poll(Point { x: 20.0, y: 300.0 }, Some(true), 50.0);
        d.poll(Point { x: 20.0, y: 300.0 }, Some(false), 200.0);
        assert!(!d.dragging());
        let dropped = d.take_dropped().unwrap();
        assert_eq!(dropped.placement.side, Side::Left);
        assert_eq!(dropped.placement.floating_x, None);
        assert_eq!(d.settings.side, Side::Left);
        assert_eq!(d.frame(300.0).unwrap()[1].bounds.x, 0.0);
    }

    #[::core::prelude::v1::test]
    fn saved_display_is_used_when_present() {
        let second = Display {
            id: "2".into(),
            bounds: Rect::new(1440.0, 0.0, 1920.0, 1080.0),
            work_area: Rect::new(1440.0, 0.0, 1920.0, 1080.0),
        };
        let settings = EdgeDockSettings { display_id: Some("2".into()), ..Default::default() };
        let d = DockController::new(settings, vec![display(), second], None);
        assert_eq!(d.layout().unwrap().rail.rect.right(), 1440.0 + 1920.0);
        let missing = EdgeDockSettings { display_id: Some("9".into()), ..Default::default() };
        let d = DockController::new(missing, vec![display()], None);
        assert_eq!(d.layout().unwrap().display_id, "1");
    }

    #[::core::prelude::v1::test]
    fn fullscreen_auto_hide_retracts_over_a_full_screen_app() {
        let mut d = dock("alwaysExceptFullScreen");
        assert_eq!(d.frame(0.0).unwrap()[1].opacity, 1.0);
        d.set_full_screen(true, 10.0);
        let [peek, rail, _] = d.frame(1000.0).unwrap();
        assert_eq!((peek.opacity, rail.opacity), (1.0, 0.0));
        d.set_full_screen(false, 1000.0);
        assert_eq!(d.frame(2000.0).unwrap()[1].opacity, 1.0);
    }

    #[::core::prelude::v1::test]
    fn refresh_button_takes_the_handle_window_under_a_revealed_rail() {
        let settings = EdgeDockSettings { enabled: true, refresh_enabled: true, ..Default::default() };
        let mut d = DockController::new(settings, vec![display()], None);
        d.reduced_motion = true;
        d.set_cells(vec![CellKind::Provider; 3], 0.0);
        d.start(0.0);
        assert_eq!(d.peek_mode, PeekMode::Handle);
        d.click_peek(0.0);
        assert_eq!(d.peek_mode, PeekMode::Refresh);
        let refresh = d.layout().unwrap().refresh;
        let [peek, _, _] = d.frame(100.0).unwrap();
        assert_eq!((peek.bounds, peek.opacity, peek.takes_pointer), (refresh, 1.0, true));
        // Hovering the button keeps the rail and ticks once.
        let on = Point { x: refresh.x + 4.0, y: refresh.y + 4.0 };
        d.poll(on, Some(false), 100.0);
        d.poll(on, Some(false), 1000.0);
        assert!(d.intent.revealed);
        assert_eq!(d.haptics, vec![Haptic::Alignment]);
        d.click_peek(1000.0);
        assert!(d.take_refresh_request());
        // Leaving retracts the rail and hands the window back to the handle.
        let away = Point { x: 300.0, y: 300.0 };
        d.poll(away, Some(false), 1100.0);
        d.poll(away, Some(false), 1100.0 + g::timing::HIDE_DELAY_MS);
        assert_eq!(d.peek_mode, PeekMode::Handle);
    }
}
