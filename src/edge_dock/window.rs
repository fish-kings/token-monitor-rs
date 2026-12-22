//! The dock's windows (upstream `createEdgeDockController` +
//! `createDisplayDock` window plumbing). [`EdgeDock`] follows the app's
//! settings and data and keeps one [`DockState`] per display (all-displays
//! mode) or one for the chosen display. Each `DockState` owns three
//! non-activating, transparent pop-up windows (handle, rail, card) and the
//! cursor poll that drives its [`DockController`].

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::cells::{DockCell, build_cells};
use super::controller::{DockController, Dropped, RailPaint, Surface};
use super::geometry::{Point as DockPoint, Rect};
use super::native::{self, Display, NativeWindow};
use super::settings::{EdgeDockSettings, can_use_edge_dock};
use crate::app::TokenMonitor;

/// How often the display list is re-read (`display-metrics-changed`).
const DISPLAY_POLL_MS: f64 = 1000.0;

/// Persists a dropped placement.
type OnDrop = Rc<dyn Fn(Dropped, &mut App)>;
/// One window's pending frame / alpha / click-through change.
type NativeOp = (NativeWindow, Option<Rect>, Option<f64>, Option<bool>);

/// Keeps the dock alive for the app's lifetime.
struct EdgeDockGlobal(#[allow(dead_code)] Entity<EdgeDock>);
impl Global for EdgeDockGlobal {}

/// Start the dock beside the main window (hook in `main.rs`).
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    let dock = cx.new(|cx| EdgeDock::new(monitor, cx));
    cx.set_global(EdgeDockGlobal(dock));
}

pub struct EdgeDock {
    monitor: WeakEntity<TokenMonitor>,
    docks: Vec<Entity<DockState>>,
    settings: Option<EdgeDockSettings>,
    cells: Rc<Vec<DockCell>>,
    _observe: Subscription,
}

impl EdgeDock {
    fn new(monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(monitor, |this, monitor, cx| this.sync(&monitor, cx));
        let mut this = EdgeDock {
            monitor: monitor.downgrade(),
            docks: Vec::new(),
            settings: None,
            cells: Rc::new(Vec::new()),
            _observe: observe,
        };
        this.sync(monitor, cx);
        this
    }

    /// `controller.sync()` / `setCells`: follow settings and data.
    fn sync(&mut self, monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) {
        let (settings, cells) = {
            let m = monitor.read(cx);
            let s = &m.settings;
            let items = s.edge_dock.items.as_deref();
            let now = chrono::Utc::now().timestamp_millis();
            // The shared aggregate when it carries limits, else this machine's.
            let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
            (s.edge_dock.clone(), build_cells(items, limits, &m.summary, s.show_limit_used, now))
        };
        if !can_use_edge_dock(&settings) {
            self.stop(cx);
            self.settings = Some(settings);
            return;
        }
        let settings_changed = self.settings.as_ref() != Some(&settings);
        let cells_changed = *self.cells != cells;
        if !settings_changed && !cells_changed && !self.docks.is_empty() {
            return;
        }
        if cells_changed {
            self.cells = Rc::new(cells);
        }
        let displays = native::displays();
        // `syncDisplays`: one dock per display, or one for the chosen display.
        let wanted: Vec<Option<Display>> =
            if settings.all_displays { displays.iter().cloned().map(Some).collect() } else { vec![None] };
        let wanted_ids: Vec<Option<String>> = wanted.iter().map(|d| d.as_ref().map(|d| d.id.clone())).collect();
        let mut kept = Vec::new();
        for dock in self.docks.drain(..) {
            let id = dock.read(cx).ctrl.fixed_display_id().map(str::to_string);
            if wanted_ids.contains(&id) {
                kept.push(dock);
            } else {
                dock.update(cx, |d, cx| d.close(cx));
            }
        }
        for fixed in wanted {
            let id = fixed.as_ref().map(|d| d.id.clone());
            let existing = kept.iter().find(|d| d.read(cx).ctrl.fixed_display_id().map(str::to_string) == id).cloned();
            match existing {
                Some(dock) => {
                    let (s, c) = (settings.clone(), self.cells.clone());
                    dock.update(cx, |d, cx| d.update_inputs(s, c, settings_changed, cx));
                }
                None => {
                    let monitor = self.monitor.clone();
                    let on_drop: OnDrop = Rc::new(move |dropped, cx| save_drop(&monitor, dropped, cx));
                    let (s, c, all) = (settings.clone(), self.cells.clone(), displays.clone());
                    kept.push(cx.new(|cx| DockState::new(s, all, fixed, c, on_drop, cx)));
                }
            }
        }
        self.docks = kept;
        self.settings = Some(settings);
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        for dock in self.docks.drain(..) {
            dock.update(cx, |d, cx| d.close(cx));
        }
    }
}

/// `onPlacementChange`: persist a drop.
fn save_drop(monitor: &WeakEntity<TokenMonitor>, dropped: Dropped, cx: &mut App) {
    monitor
        .update(cx, |m, cx| {
            m.settings.edge_dock.apply_placement(dropped.placement, dropped.display_id, dropped.all_displays);
            if let Err(err) = m.settings.save() {
                eprintln!("[edge-dock] placement save failed: {err}");
            }
            cx.notify();
        })
        .ok();
}

/// One display's dock: its controller, windows and poll.
pub struct DockState {
    pub ctrl: DockController,
    pub cells: Rc<Vec<DockCell>>,
    windows: Vec<AnyWindowHandle>,
    natives: [Option<NativeWindow>; 3],
    applied: [Option<(Rect, f64, bool)>; 3],
    last_paint: Option<(Option<RailPaint>, Option<usize>, Option<Rect>)>,
    epoch: Instant,
    displays_read_at: f64,
    on_drop: OnDrop,
    _poll: Task<()>,
}

impl DockState {
    fn new(
        settings: EdgeDockSettings,
        displays: Vec<Display>,
        fixed: Option<Display>,
        cells: Rc<Vec<DockCell>>,
        on_drop: OnDrop,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut ctrl = DockController::new(settings, displays, fixed);
        ctrl.set_cells(cells.iter().map(|c| c.kind).collect(), 0.0);
        ctrl.start(0.0);
        let entity = cx.entity();
        for surface in [Surface::Peek, Surface::Rail, Surface::Bubble] {
            open_surface(entity.clone(), surface, cx);
        }
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(delay) = this.update(cx, |s, cx| s.tick(cx)) else { break };
                cx.background_executor().timer(Duration::from_millis(delay)).await;
            }
        });
        DockState {
            ctrl,
            cells,
            windows: Vec::new(),
            natives: [None, None, None],
            applied: [None; 3],
            last_paint: None,
            epoch: Instant::now(),
            displays_read_at: 0.0,
            on_drop,
            _poll: poll,
        }
    }

    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * 1000.0
    }

    fn attach(&mut self, surface: Surface, handle: AnyWindowHandle, native: Option<NativeWindow>) {
        if let Some(n) = &native {
            n.set_alpha(0.0);
            n.set_ignores_mouse(true);
            n.prepare();
        }
        self.windows.push(handle);
        self.natives[surface as usize] = native;
        self.applied[surface as usize] = None;
    }

    fn update_inputs(
        &mut self,
        settings: EdgeDockSettings,
        cells: Rc<Vec<DockCell>>,
        settings_changed: bool,
        cx: &mut Context<Self>,
    ) {
        let now = self.now();
        if settings_changed {
            self.ctrl.set_settings(settings, now);
        }
        let kinds: Vec<_> = cells.iter().map(|c| c.kind).collect();
        let kinds_changed = kinds != self.cells.iter().map(|c| c.kind).collect::<Vec<_>>();
        self.cells = cells;
        if kinds_changed {
            self.ctrl.set_cells(kinds, now);
        }
        if let Some(cell) = self.ctrl.bubble_cell().and_then(|i| self.cells.get(i)) {
            self.ctrl.set_bubble_height(cell.card_height(), now);
        }
        self.apply(now);
        cx.notify();
    }

    /// One poll: read the cursor, advance the controller, apply the frame.
    fn tick(&mut self, cx: &mut Context<Self>) -> u64 {
        let now = self.now();
        if now - self.displays_read_at >= DISPLAY_POLL_MS {
            self.displays_read_at = now;
            let displays = native::displays();
            if !displays.is_empty() {
                self.ctrl.set_displays(displays);
            }
        }
        let open_before = self.ctrl.bubble_cell();
        let (cursor, button) = scripted_pointer().unwrap_or_else(|| (native::cursor(), native::primary_button_down()));
        self.ctrl.poll(cursor, button, now);
        if let Some(dropped) = self.ctrl.take_dropped() {
            (self.on_drop)(dropped, cx);
        }
        if let Some(cell) = self.ctrl.bubble_cell()
            && open_before != Some(cell)
            && let Some(c) = self.cells.get(cell)
        {
            self.ctrl.set_bubble_height(c.card_height(), now);
        }
        self.apply(now);
        let paint = (self.ctrl.rail_paint(now), self.ctrl.bubble_cell(), self.ctrl.handle_paint().map(|h| h.2));
        if self.last_paint.as_ref() != Some(&paint) {
            self.last_paint = Some(paint);
            cx.notify();
        }
        self.ctrl.poll_delay_ms(now)
    }

    /// Push bounds, opacity and pointer pass-through to the native windows,
    /// on the main queue's next turn (see [`native::on_main_later`]).
    fn apply(&mut self, now: f64) {
        let Some(frames) = self.ctrl.frame(now) else { return };
        let mut ops: Vec<NativeOp> = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            let Some(native) = &self.natives[i] else { continue };
            let next = (frame.bounds, frame.opacity, frame.takes_pointer && frame.opacity > 0.0);
            let prev = self.applied[i];
            let bounds = (prev.map(|p| p.0) != Some(next.0)).then_some(next.0);
            let alpha = (prev.map(|p| p.1) != Some(next.1)).then_some(next.1);
            let ignore = (prev.map(|p| p.2) != Some(next.2)).then_some(!next.2);
            if bounds.is_some() || alpha.is_some() || ignore.is_some() {
                ops.push((native.clone(), bounds, alpha, ignore));
            }
            self.applied[i] = Some(next);
        }
        if ops.is_empty() {
            return;
        }
        native::on_main_later(Box::new(move || {
            for (native, bounds, alpha, ignore) in ops {
                if let Some(b) = bounds {
                    native.set_frame(b);
                }
                if let Some(a) = alpha {
                    native.set_alpha(a);
                }
                if let Some(i) = ignore {
                    native.set_ignores_mouse(i);
                }
            }
        }));
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self._poll = Task::ready(());
        for handle in self.windows.drain(..) {
            handle.update(cx, |_, window, _| window.remove_window()).ok();
        }
        self.natives = [None, None, None];
    }

    pub fn click_cell(&mut self, index: usize, cx: &mut Context<Self>) {
        let now = self.now();
        self.ctrl.click_cell(index, now);
        if let Some(c) = self.cells.get(index) {
            self.ctrl.set_bubble_height(c.card_height(), now);
        }
        self.apply(now);
        cx.notify();
    }

    pub fn click_peek(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        self.ctrl.click_peek(now);
        self.apply(now);
        cx.notify();
    }

    pub fn press(&mut self, grab: DockPoint) {
        self.ctrl.press(grab.x, grab.y);
    }
}

/// Driver builds only: `TOKEN_MONITOR_EDGE_DOCK_POINTER=<file>` replaces the
/// cursor with `x y [down]` read from that file on every poll, so the dock's
/// states can be verified without moving the user's pointer.
#[cfg(feature = "driver")]
fn scripted_pointer() -> Option<(DockPoint, Option<bool>)> {
    let path = std::env::var_os("TOKEN_MONITOR_EDGE_DOCK_POINTER")?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    let x = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    Some((DockPoint { x, y }, Some(parts.next() == Some("down"))))
}

#[cfg(not(feature = "driver"))]
fn scripted_pointer() -> Option<(DockPoint, Option<bool>)> {
    None
}

fn surface_title(surface: Surface) -> &'static str {
    match surface {
        Surface::Peek => "Edge Dock Handle",
        Surface::Rail => "Edge Dock",
        Surface::Bubble => "Edge Dock Card",
    }
}

/// `createSurface`: a frameless, transparent, non-activating pop-up window.
fn open_surface(dock: Entity<DockState>, surface: Surface, cx: &mut Context<DockState>) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(10.), px(10.)),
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
    let view_dock = dock.clone();
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(surface_title(surface));
        cx.new(|cx| super::view::SurfaceView::new(view_dock, surface, cx))
    });
    let weak = dock.downgrade();
    cx.spawn(async move |_, cx| {
        let Ok((handle, _view)) = task.await else { return };
        let native = handle.update(cx, |_, window, _| NativeWindow::of(window)).ok().flatten();
        weak.update(cx, |d, cx| {
            d.attach(surface, handle, native);
            let now = d.now();
            d.apply(now);
            cx.notify();
        })
        .ok();
    })
    .detach();
}
