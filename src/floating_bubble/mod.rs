//! Floating bubble (upstream `src/electron/floatingBubble.mts`, the
//! `floatingBubble:*` handlers in `main.js` and the renderer's
//! `floatingBubbleBoot.js` / `.floating-bubble-tab`). When the widget loses
//! focus (or Escape is pressed) it collapses into a slim draggable pill at
//! the nearer screen edge; clicking the pill (or hovering it, with the
//! `hover` trigger) brings the widget back where the pill sits.
//!
//! As upstream, the main window itself becomes the pill: collapsing applies
//! the bubble profile (`applyBubbleProfile`: handle-sized min/max, not
//! resizable, floating level) and sets its bounds, and the window's root view
//! renders the pill ([`collapsed_root`]); expanding unlocks it, restores
//! `WINDOW_LIMITS` and the bounds (`restoreFloatingBubbleWindow`) and
//! re-applies the widget profile (`applyWindowSettings`).

pub mod content;
pub mod geometry;
pub mod native;
pub mod settings;
pub mod settings_panel;
pub mod view;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui_kit::*;

use crate::app::TokenMonitor;
use content::BubbleContent;
use geometry::{DragOffset, Point, Rect, Side};
use native::NativeWindow;

/// `scheduleFloatingBubbleAutoCollapse`'s delay after blur.
const AUTO_COLLAPSE_MS: u64 = 180;
/// `suppressNextCollapse` lifetime after an expansion.
const SUPPRESS_MS: u64 = 300;
/// `HOVER_REVEAL_DELAY_MS`
const HOVER_REVEAL_DELAY_MS: u64 = 250;
/// `HOVER_COLLAPSE_GRACE_MS`
const HOVER_COLLAPSE_GRACE_MS: u64 = 200;
/// How often the hover trigger reads the cursor against the expanded widget
/// (the renderer's `mouseleave` on the document).
const HOVER_POLL_MS: u64 = 100;
/// `--floating-bubble-radius`
pub const BUBBLE_RADIUS: f64 = 17.0;
/// `WINDOW_LIMITS` (main.js): min width/height, max width/height.
const WINDOW_LIMITS: (f64, f64, f64, f64) = (240.0, 140.0, 1200.0, 1400.0);
/// How often generated content (live rate expiry, reset countdowns) is
/// recomposed while collapsed (`TRAY_LIVE_RATE_REPAINT_MS`).
const CONTENT_REPAINT_MS: u64 = 1000;

/// Whether the main window is currently the pill (read by the window-bounds
/// persistence, which must not save the pill as `windowBounds`).
static COLLAPSED: AtomicBool = AtomicBool::new(false);

pub fn is_collapsed() -> bool {
    COLLAPSED.load(Ordering::Relaxed)
}

/// The controller and the pill view, for the app's lifetime.
struct FloatingBubbleGlobal {
    bubble: Entity<FloatingBubble>,
    view: Entity<view::BubbleView>,
}
impl Global for FloatingBubbleGlobal {}

/// Start the controller beside the main window (hook in `main.rs`, inside
/// the main window's `open_window` callback).
pub fn install(monitor: &Entity<TokenMonitor>, window: &mut Window, cx: &mut App) {
    // The pill is the main window: its root (created right after this build
    // closure) and every later window's must stay clear around the shapes.
    crate::native::glass::install_transparent_roots(cx);
    let bubble = cx.new(|cx| FloatingBubble::new(monitor, window, cx));
    let view = cx.new(|cx| view::BubbleView::new(bubble.clone(), cx));
    cx.set_global(FloatingBubbleGlobal { bubble, view });
    // "Most recently active tool" also reads the local native sessions.
    crate::native::native_sessions::install(monitor, cx);
}

/// The main window's root content while it is the pill (hook at the top of
/// `TokenMonitor::render`).
pub fn collapsed_root(cx: &App) -> Option<AnyElement> {
    let global = cx.try_global::<FloatingBubbleGlobal>()?;
    global.bubble.read(cx).state.collapsed.then(|| global.view.clone().into_any_element())
}

/// `windowToggleShortcutAction` → `expandFloatingBubble` and the tray's
/// show path: a collapsed widget expands instead (hook in
/// `show_main_window` / `toggle_from_shortcut`). Returns whether it did.
pub fn expand_if_collapsed(window: &mut Window, cx: &mut App) -> bool {
    let Some(bubble) = cx.try_global::<FloatingBubbleGlobal>().map(|g| g.bubble.clone()) else { return false };
    if !bubble.read(cx).state.collapsed {
        return false;
    }
    bubble.update(cx, |b, cx| b.expand(true, window, cx))
}

/// `floatingBubbleState`
#[derive(Debug, Default, Clone)]
pub struct BubbleState {
    pub collapsed: bool,
    pub side: Option<Side>,
    pub collapsed_bounds: Option<Rect>,
    pub expanded_bounds: Option<Rect>,
    pub suppress_next_collapse: bool,
    /// The pill's measured content size (`setFloatingBubbleCollapsedSize`).
    pub content_size: Option<(f64, f64)>,
}

/// A press on the pill (`floatingBubbleDrag`).
#[derive(Debug, Clone, Copy)]
pub struct Drag {
    pub start: Point,
    pub offset: DragOffset,
    pub moved: bool,
}

pub struct FloatingBubble {
    monitor: WeakEntity<TokenMonitor>,
    main: AnyWindowHandle,
    main_native: Option<NativeWindow>,
    pub state: BubbleState,
    pub content: BubbleContent,
    /// `canUseFloatingBubble(settings)`
    usable: bool,
    hover_mode: bool,
    /// `windowBehavior`, re-applied on expansion.
    behavior: String,
    /// The window layer's (radius, masks) before collapsing.
    expanded_layer: (f64, bool),
    /// `devicePixelRatio` (generated images are drawn at 24px × this).
    scale: f32,
    _content_tick: Task<()>,
    pub drag: Option<Drag>,
    /// `suppressHoverRevealUntilReentry`
    pub suppress_hover_reveal: bool,
    pub hovered: bool,
    auto_collapse: Option<Task<()>>,
    hover_reveal: Option<Task<()>>,
    /// When the cursor left the expanded widget (hover trigger).
    left_at: Option<std::time::Instant>,
    _hover_poll: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl FloatingBubble {
    fn new(monitor: &Entity<TokenMonitor>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![cx.observe(monitor, |this, monitor, cx| this.sync(&monitor, cx))];
        // `win.on('focus' | 'blur')`
        subscriptions.push(cx.observe_window_activation(window, |this, window, cx| {
            // `win.on('focus')` only stops the auto-collapse timer: a press on
            // the pill focuses the window without expanding it (a drag).
            if window.is_window_active() {
                this.auto_collapse = None;
            } else {
                this.schedule_auto_collapse(cx);
            }
        }));
        // `handleZoomShortcut`: a bare Escape in the widget collapses it.
        let main_id = window.window_handle().window_id();
        subscriptions.push(cx.observe_keystrokes(move |this, event, window, cx| {
            let k = &event.keystroke;
            if window.window_handle().window_id() != main_id || k.key != "escape" {
                return;
            }
            let m = &k.modifiers;
            if m.control || m.platform || m.alt || m.shift || !this.usable {
                return;
            }
            this.maybe_collapse(window, cx);
        }));
        let hover_poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(HOVER_POLL_MS)).await;
                if this.update(cx, |this, cx| this.hover_poll(cx)).is_err() {
                    break;
                }
            }
        });
        let content_tick = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(CONTENT_REPAINT_MS)).await;
                if this.update(cx, |this, cx| this.refresh_generated(cx)).is_err() {
                    break;
                }
            }
        });
        let mut this = FloatingBubble {
            monitor: monitor.downgrade(),
            main: window.window_handle(),
            main_native: NativeWindow::of(window),
            state: BubbleState::default(),
            content: BubbleContent::Icon,
            usable: false,
            hover_mode: false,
            behavior: String::new(),
            expanded_layer: (0.0, false),
            scale: window.scale_factor(),
            _content_tick: content_tick,
            drag: None,
            suppress_hover_reveal: false,
            hovered: false,
            auto_collapse: None,
            hover_reveal: None,
            left_at: None,
            _hover_poll: hover_poll,
            _subscriptions: subscriptions,
        };
        this.sync(monitor, cx);
        this
    }

    /// Follow settings and data (`syncFloatingBubbleAvailability`,
    /// `renderFloatingBubbleContent`).
    fn sync(&mut self, monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) {
        let now = chrono::Utc::now().timestamp_millis();
        let (usable, hover, behavior, content) = {
            let m = monitor.read(cx);
            let s = &m.settings;
            let usable = geometry::can_use_floating_bubble(
                s.floating_bubble.enabled,
                s.window.tray_mode,
                &s.window.window_behavior,
            );
            let content = if self.state.collapsed { self.compose(m, now) } else { self.content.clone() };
            (usable, s.floating_bubble.enabled && s.floating_bubble.hover(), s.window.window_behavior.clone(), content)
        };
        self.hover_mode = hover;
        self.behavior = behavior;
        if usable != self.usable {
            self.usable = usable;
            if !usable {
                if self.state.collapsed {
                    self.expand_deferred(false, cx);
                } else {
                    self.state = BubbleState { content_size: self.state.content_size, ..BubbleState::default() };
                    self.auto_collapse = None;
                }
            }
        }
        self.set_content(content, cx);
    }

    fn compose(&self, m: &TokenMonitor, now: i64) -> BubbleContent {
        content::bubble_content(m, self.scale, m.display_live_rates(now), now)
    }

    fn set_content(&mut self, content: BubbleContent, cx: &mut Context<Self>) {
        if content != self.content {
            self.content = content;
            cx.notify();
        }
    }

    /// `scheduleDisplayLiveTokenRateExpiry` / `syncCustomTrayClockTimer`:
    /// live-rate and countdown images follow the clock while collapsed.
    fn refresh_generated(&mut self, cx: &mut Context<Self>) {
        if !self.state.collapsed {
            return;
        }
        let Some(monitor) = self.monitor.upgrade() else { return };
        let now = chrono::Utc::now().timestamp_millis();
        let content = {
            let m = monitor.read(cx);
            if !content::follows_clock(m) {
                return;
            }
            self.compose(m, now)
        };
        self.set_content(content, cx);
    }

    fn main_frame(&self) -> Option<Rect> {
        self.main_native.as_ref().map(NativeWindow::frame)
    }

    fn main_shown(&self) -> bool {
        self.main_native.as_ref().is_none_or(NativeWindow::is_visible)
    }

    fn save(&self, cx: &mut Context<Self>) {
        let bounds = self.state.collapsed_bounds;
        if let Some(m) = self.monitor.upgrade() {
            m.update(cx, |m, _| {
                if m.settings.floating_bubble.bounds != bounds {
                    m.settings.floating_bubble.bounds = bounds;
                    m.save_settings();
                }
            });
        }
    }

    /// `scheduleFloatingBubbleAutoCollapse`
    fn schedule_auto_collapse(&mut self, cx: &mut Context<Self>) {
        self.auto_collapse = None;
        if !self.usable || self.state.collapsed {
            return;
        }
        let main = self.main;
        self.auto_collapse = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(AUTO_COLLAPSE_MS)).await;
            let _ = main.update(cx, |_, window, cx| {
                this.update(cx, |this, cx| {
                    this.auto_collapse = None;
                    if !window.is_window_active() && this.main_shown() {
                        this.maybe_collapse(window, cx);
                    }
                })
            });
        }));
    }

    /// `maybeCollapseFloatingBubble(mainWindow.getBounds())`
    pub fn maybe_collapse(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let suppressed = std::mem::take(&mut self.state.suppress_next_collapse);
        if suppressed || self.state.collapsed || !self.usable {
            return false;
        }
        let Some(bounds) = self.main_frame() else { return false };
        let displays = native::displays();
        let Some(display) = native::display_matching(&bounds, &displays) else { return false };
        let area = collapsed_area(&display);
        let previous = self
            .monitor
            .upgrade()
            .and_then(|m| m.read(cx).settings.floating_bubble.bounds)
            .or(self.state.collapsed_bounds);
        let handle = (self.state.content_size.map(|s| s.0), self.state.content_size.map(|s| s.1));
        let Some(plan) = geometry::collapse_plan(
            &bounds,
            &display.work_area,
            &area,
            geometry::collapsed_margin(),
            previous.as_ref(),
            handle,
        ) else {
            return false;
        };
        self.collapse(plan, window, cx);
        true
    }

    /// `collapseFloatingBubble(plan)`
    fn collapse(&mut self, plan: geometry::CollapsePlan, window: &mut Window, cx: &mut Context<Self>) {
        self.auto_collapse = None;
        self.state.collapsed = true;
        self.state.side = Some(plan.side);
        self.state.collapsed_bounds = Some(plan.collapsed);
        self.state.expanded_bounds = Some(plan.expanded);
        self.left_at = None;
        if let Some(m) = self.monitor.upgrade() {
            let now = chrono::Utc::now().timestamp_millis();
            self.content = self.compose(m.read(cx), now);
        }
        self.save(cx);
        eprintln!("[floating-bubble] collapse {:?} at {:?}", plan.side, plan.collapsed);
        COLLAPSED.store(true, Ordering::Relaxed);
        // The pill is not minimizable, maximizable or fullscreenable.
        crate::native::traffic_lights::set_shown(window, false);
        // `applyCollapsedFloatingBubbleLimits(collapsedBounds)` +
        // `mainWindow.setBounds(collapsedBounds)`, outside GPUI's borrow.
        if let Some(native) = self.main_native.clone() {
            let weak = cx.entity().downgrade();
            let bounds = plan.collapsed;
            let (async_cx, previous) = (cx.to_async(), self.expanded_layer);
            native::on_main_later(Box::new(move || {
                let layer = native.apply_bubble_profile((bounds.width, bounds.height), BUBBLE_RADIUS);
                native.set_frame(bounds);
                let mut async_cx = async_cx;
                let _ = weak.update(&mut async_cx, |this, _| {
                    this.expanded_layer = if this.state.collapsed { layer } else { previous };
                });
            }));
        }
        window.refresh();
        cx.notify();
    }

    /// The pill's size or position changed while collapsed.
    fn place_collapsed(&self, bounds: Rect) {
        if let Some(native) = self.main_native.clone() {
            native::on_main_later(Box::new(move || {
                native.apply_bubble_profile((bounds.width, bounds.height), BUBBLE_RADIUS);
                native.set_frame(bounds);
            }));
        }
    }

    /// `expandFloatingBubble` from a context without the main window.
    fn expand_deferred(&mut self, focus: bool, cx: &mut Context<Self>) {
        let main = self.main;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            main.update(cx, |_, window, cx| {
                weak.update(cx, |this, cx| this.expand(focus, window, cx)).ok();
            })
            .ok();
        });
    }

    /// `expandFloatingBubble({ focus })`
    pub fn expand(&mut self, focus: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.state.collapsed {
            return false;
        }
        self.auto_collapse = None;
        self.hover_reveal = None;
        let current = self.main_frame().or(self.state.collapsed_bounds);
        let displays = native::displays();
        let target = match (current, self.state.expanded_bounds) {
            (Some(current), Some(expanded)) => native::display_matching(&expanded, &displays)
                .or_else(|| native::display_matching(&current, &displays))
                .and_then(|d| geometry::expanded_bounds(&current, &d.work_area, &expanded))
                .or(Some(expanded)),
            (_, expanded) => expanded,
        };
        if let Some(c) = current {
            self.state.collapsed_bounds = Some(c);
        }
        self.state.expanded_bounds = target;
        self.state.collapsed = false;
        self.state.side = None;
        COLLAPSED.store(false, Ordering::Relaxed);
        eprintln!("[floating-bubble] expand (focus: {focus}) to {target:?}");
        if target.is_some() {
            self.state.suppress_next_collapse = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(SUPPRESS_MS)).await;
                this.update(cx, |this, _| this.state.suppress_next_collapse = false).ok();
            })
            .detach();
        }
        // `restoreFloatingBubbleWindow` + `applyWindowSettings()`.
        if let Some(native) = self.main_native.clone() {
            let profile = crate::native::window_behavior::profile(&self.behavior);
            let bounds = target.unwrap_or_else(|| native.frame());
            let layer = self.expanded_layer;
            let (main, async_cx) = (self.main, cx.to_async());
            native::on_main_later(Box::new(move || {
                native.restore_widget(bounds, WINDOW_LIMITS, profile, layer);
                // The window buttons return with the widget's size.
                let mut async_cx = async_cx;
                let _ = main.update(&mut async_cx, |_, window, _| {
                    if !is_collapsed() {
                        crate::native::traffic_lights::set_shown(window, true);
                    }
                });
            }));
        }
        if focus {
            crate::native::window_behavior::show(window);
        } else if let Some(native) = &self.main_native {
            native.order_front_inactive();
        }
        window.refresh();
        cx.notify();
        true
    }

    /// `floatingBubbleNativeGlassEnabled(settings)`: System Glass on.
    pub fn native_glass(&self, cx: &App) -> bool {
        self.monitor.upgrade().is_none_or(|m| m.read(cx).settings.appearance.system_glass)
    }

    /// A press cancels a pending hover reveal (`clearHoverRevealTimer`).
    pub fn hover_reveal_cancel(&mut self) {
        self.hover_reveal = None;
    }

    /// The pill was clicked (`floatingBubble:expand`).
    pub fn request_expand(&mut self, focus: bool, cx: &mut Context<Self>) {
        self.expand_deferred(focus, cx);
    }

    /// `setFloatingBubbleCollapsedSize`: keep the docked edge fixed while the
    /// content width changes.
    pub fn set_content_size(&mut self, width: f64, height: f64, cx: &mut Context<Self>) {
        if !self.usable || !(width > 0.0 && height > 0.0) {
            return;
        }
        let size = (width.round(), height.round());
        if self.state.content_size == Some(size) {
            return;
        }
        self.state.content_size = Some(size);
        if self.drag.is_some() || !self.state.collapsed {
            return;
        }
        let Some(current) = self.state.collapsed_bounds else { return };
        if (current.width, current.height) == size {
            return;
        }
        let Some(display) = native::display_matching(&current, &native::displays()) else { return };
        let area = collapsed_area(&display);
        let Some(target) = geometry::collapsed_bounds(
            &current,
            &area,
            (Some(size.0), Some(size.1)),
            Some(&current),
            Some(geometry::collapsed_margin()),
            None,
        ) else {
            return;
        };
        self.state.collapsed_bounds = Some(target);
        self.place_collapsed(target);
        self.save(cx);
    }

    /// `floatingBubble:move` with a drag offset: follow the cursor.
    pub fn drag_to(&mut self, cursor: Point, offset: DragOffset, cx: &mut Context<Self>) {
        if !self.state.collapsed {
            return;
        }
        let Some(current) = self.state.collapsed_bounds else { return };
        let layout = geometry::layout_bounds(&current, self.state.content_size, Some(&current));
        let displays = native::displays();
        let display = displays
            .iter()
            .find(|d| crate::edge_dock::geometry::rect_contains(Some(&d.bounds), cursor))
            .cloned()
            .or_else(|| native::display_matching(&current, &displays));
        let Some(display) = display else { return };
        let area = collapsed_area(&display);
        let Some(target) = geometry::drag_bounds(&layout, &area, cursor, offset, geometry::collapsed_margin()) else {
            return;
        };
        self.state.collapsed_bounds = Some(target);
        self.state.side = Some(geometry::floating_bubble_side(&target, &area));
        if let Some(native) = self.main_native.clone() {
            native::on_main_later(Box::new(move || native.set_frame(target)));
        }
        cx.notify();
    }

    /// The drag ended: persist (`persistBoundsSoon` → `floatingBubbleBounds`).
    pub fn drag_finished(&mut self, cx: &mut Context<Self>) {
        self.suppress_hover_reveal = true;
        self.save(cx);
    }

    /// `handleFloatingBubbleHoverEnter` / `Leave`.
    pub fn set_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.hovered = hovered;
        if !hovered {
            self.hover_reveal = None;
            self.suppress_hover_reveal = false;
            return;
        }
        if !self.hover_mode || !self.state.collapsed || self.suppress_hover_reveal {
            return;
        }
        self.hover_reveal = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(HOVER_REVEAL_DELAY_MS)).await;
            this.update(cx, |this, cx| {
                this.hover_reveal = None;
                if this.hover_mode && this.state.collapsed && this.drag.is_none() {
                    // `floatingBubble:peek`
                    this.expand_deferred(false, cx);
                }
            })
            .ok();
        }));
    }

    /// `handleDocumentHoverLeave` → `floatingBubble:collapseIfIdle`: with the
    /// hover trigger, an unfocused widget the cursor has left collapses.
    fn hover_poll(&mut self, cx: &mut Context<Self>) {
        if !self.hover_mode || self.state.collapsed || !self.usable || !self.main_shown() {
            self.left_at = None;
            return;
        }
        let Some(bounds) = self.main_frame() else { return };
        let p = native::cursor();
        let inside = crate::edge_dock::geometry::rect_contains(Some(&bounds), p);
        let focused = self.main_native.as_ref().is_some_and(NativeWindow::is_key);
        if inside || focused {
            self.left_at = None;
            return;
        }
        let left_at = *self.left_at.get_or_insert_with(std::time::Instant::now);
        if left_at.elapsed() < Duration::from_millis(HOVER_COLLAPSE_GRACE_MS) {
            return;
        }
        self.left_at = None;
        // A hover peek never receives focus, so a stale suppress flag must
        // not wedge it open.
        self.state.suppress_next_collapse = false;
        let main = self.main;
        let weak = cx.entity().downgrade();
        cx.defer(move |cx| {
            main.update(cx, |_, window, cx| {
                weak.update(cx, |this, cx| {
                    if !window.is_window_active() {
                        this.maybe_collapse(window, cx);
                    }
                })
                .ok();
            })
            .ok();
        });
    }
}

/// `collapsedAreaForDisplay`: the work area (Windows: the full bounds).
fn collapsed_area(display: &native::Display) -> Rect {
    if cfg!(target_os = "windows") { display.bounds } else { display.work_area }
}
