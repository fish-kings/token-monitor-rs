//! Floating bubble (upstream `src/electron/floatingBubble.mts`, the
//! `floatingBubble:*` handlers in `main.js` and the renderer's
//! `floatingBubbleBoot.js` / `.floating-bubble-tab`). When the widget loses
//! focus (or Escape is pressed) it collapses into a slim draggable pill at
//! the nearer screen edge; clicking the pill (or hovering it, with the
//! `hover` trigger) brings the widget back where the pill sits.
//!
//! Upstream shrinks the main window itself into the pill. Here the main
//! window is hidden and the pill is its own small GPUI window, placed and
//! sized by the same geometry ([`geometry`]); persistence, triggers and
//! timings are upstream's.

pub mod content;
pub mod geometry;
pub mod native;
pub mod settings;
pub mod settings_panel;
pub mod view;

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

/// Keeps the bubble controller alive for the app's lifetime.
struct FloatingBubbleGlobal(#[allow(dead_code)] Entity<FloatingBubble>);
impl Global for FloatingBubbleGlobal {}

/// Start the controller beside the main window (hook in `main.rs`, inside
/// the main window's `open_window` callback).
pub fn install(monitor: &Entity<TokenMonitor>, window: &mut Window, cx: &mut App) {
    let bubble = cx.new(|cx| FloatingBubble::new(monitor, window, cx));
    cx.set_global(FloatingBubbleGlobal(bubble));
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
    floating: bool,
    pill: Option<AnyWindowHandle>,
    pill_native: Option<NativeWindow>,
    pill_opening: bool,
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
            if window.is_window_active() {
                this.auto_collapse = None;
                // Shown by the tray or the shortcut while collapsed
                // (`windowToggleShortcutAction` → `expandFloatingBubble`).
                if this.state.collapsed {
                    this.expand(true, window, cx);
                }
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
        let mut this = FloatingBubble {
            monitor: monitor.downgrade(),
            main: window.window_handle(),
            main_native: NativeWindow::of(window),
            state: BubbleState::default(),
            content: BubbleContent::Icon,
            usable: false,
            hover_mode: false,
            floating: true,
            pill: None,
            pill_native: None,
            pill_opening: false,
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
        let (usable, hover, floating, content) = {
            let m = monitor.read(cx);
            let s = &m.settings;
            let usable = geometry::can_use_floating_bubble(
                s.floating_bubble.enabled,
                s.window.tray_mode,
                &s.window.window_behavior,
            );
            let content = if self.state.collapsed { content::bubble_content(m) } else { self.content.clone() };
            (
                usable,
                s.floating_bubble.enabled && s.floating_bubble.hover(),
                s.window.window_behavior == "floating",
                content,
            )
        };
        self.hover_mode = hover;
        if floating != self.floating {
            self.floating = floating;
            if let Some(n) = &self.pill_native {
                n.prepare_bubble(floating, BUBBLE_RADIUS);
            }
        }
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
        if content != self.content {
            self.content = content;
            if let Some(pill) = self.pill {
                pill.update(cx, |_, window, _| window.refresh()).ok();
            }
        }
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
            self.content = content::bubble_content(m.read(cx));
        }
        self.save(cx);
        eprintln!("[floating-bubble] collapse {:?} at {:?}", plan.side, plan.collapsed);
        crate::native::window_behavior::hide(window);
        self.show_pill(plan.collapsed, cx);
    }

    fn show_pill(&mut self, bounds: Rect, cx: &mut Context<Self>) {
        match (&self.pill, &self.pill_native) {
            (Some(_), Some(native)) => {
                let (native, floating) = (native.clone(), self.floating);
                native::on_main_later(Box::new(move || {
                    native.set_frame(bounds);
                    native.prepare_bubble(floating, BUBBLE_RADIUS);
                    native.set_alpha(1.0);
                    native.order_front_inactive();
                }));
            }
            (Some(_), None) => {}
            (None, _) if self.pill_opening => {}
            (None, _) => self.open_pill(cx),
        }
    }

    fn hide_pill(&mut self) {
        if let Some(native) = self.pill_native.clone() {
            native::on_main_later(Box::new(move || {
                native.set_alpha(0.0);
                native.order_out();
            }));
        }
    }

    /// A frameless, transparent, non-activating window for the pill.
    fn open_pill(&mut self, cx: &mut Context<Self>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(0.), px(0.)),
                size: size(
                    px(geometry::FLOATING_BUBBLE_HANDLE_HEIGHT as f32),
                    px(geometry::FLOATING_BUBBLE_HANDLE_HEIGHT as f32),
                ),
            })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            app_id: Some("com.javis603.token-monitor".into()),
            ..Default::default()
        };
        let entity = cx.entity();
        let view_entity = entity.clone();
        let task = gpui_kit::open_window(options, cx, move |window, cx| {
            window.set_window_title("Floating Bubble");
            cx.new(|cx| view::BubbleView::new(view_entity, cx))
        });
        // A second collapse before the window exists must not open another.
        self.pill_opening = true;
        let weak = entity.downgrade();
        cx.spawn(async move |_, cx| {
            let Ok((handle, _view)) = task.await else { return };
            let native = handle.update(cx, |_, window, _| NativeWindow::of(window)).ok().flatten();
            weak.update(cx, |this, cx| {
                if let Some(n) = &native {
                    n.set_alpha(0.0);
                }
                this.pill = Some(handle);
                this.pill_native = native;
                this.pill_opening = false;
                match (this.state.collapsed, this.state.collapsed_bounds) {
                    (true, Some(bounds)) => this.show_pill(bounds, cx),
                    _ => this.hide_pill(),
                }
            })
            .ok();
        })
        .detach();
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
        let current = self.pill_native.as_ref().map(NativeWindow::frame).or(self.state.collapsed_bounds);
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
        self.hide_pill();
        eprintln!("[floating-bubble] expand (focus: {focus}) to {target:?}");
        if let Some(target) = target {
            self.state.suppress_next_collapse = true;
            if let Some(native) = &self.main_native {
                native.set_frame(target);
            }
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(SUPPRESS_MS)).await;
                this.update(cx, |this, _| this.state.suppress_next_collapse = false).ok();
            })
            .detach();
        }
        if focus {
            crate::native::window_behavior::show(window);
        } else if let Some(native) = &self.main_native {
            native.order_front_inactive();
        }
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
        self.show_pill(target, cx);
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
        if let Some(native) = self.pill_native.clone() {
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
