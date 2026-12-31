//! The dock's windows (upstream `createEdgeDockController` +
//! `createDisplayDock` window plumbing). [`EdgeDock`] follows the app's
//! settings and data and keeps one [`DockState`] per display (all-displays
//! mode) or one for the chosen display. Each `DockState` owns three
//! non-activating, transparent pop-up windows (handle, rail, card) and the
//! cursor poll that drives its [`DockController`].

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::cells::{CellInputs, DockCell, build_cells};
use super::controller::{DockController, Dropped, FRAME_MS, Haptic, RailPaint, Surface};
use super::geometry::{BubbleBounds, Point as DockPoint, Rect};
use super::history::{HOVER_MS, InlineHistory};
use super::material::DockGlass;
use super::motion;
use super::native::{self, Display, NativeWindow};
use super::settings::{EdgeDockSettings, can_use_edge_dock};
use crate::app::TokenMonitor;
use std::collections::HashMap;
use std::sync::Arc;
use tm_core::limits::LimitProvider;
use tm_limits::history::{LimitsHistoryStore, history_row_key};

/// How often the display list is re-read (`display-metrics-changed`).
const DISPLAY_POLL_MS: f64 = 1000.0;
/// How often the cells are re-projected without a data push.
const CLOCK_MS: u64 = 1000;
/// `FULL_SCREEN_POLL_MS`
const FULL_SCREEN_POLL_MS: f64 = 500.0;

/// Handles a dock's requests (placement saves, limits refreshes).
type OnEvent = Rc<dyn Fn(DockEvent, &mut App)>;

/// What a dock asks of the app.
pub enum DockEvent {
    /// `onPlacementChange`
    Dropped(Dropped),
    /// `onRefreshLimits` (the refresh button).
    Refresh,
    /// `onToggleRateMode` (the live-rate card's figure).
    ToggleRateMode,
    /// `edgeDock:rememberLimitHistoryWindow` (controller.js:1972–1975).
    RememberHistoryWindow(String, String),
}
/// One window's pending frame / alpha / click-through change.
type NativeOp = (NativeWindow, Option<Rect>, Option<f64>, Option<bool>);

/// The limits records and store the inline history reads.
#[derive(Clone, Default)]
pub struct HistorySource {
    pub providers: Rc<Vec<LimitProvider>>,
    pub store: Option<Arc<LimitsHistoryStore>>,
    pub demo: bool,
    /// `currentHubStatsIdentity()` the read queries (main.js:2481).
    pub scope: String,
    /// Changes whenever a snapshot is published (`limitHistoryChanged`).
    pub stamp: String,
    /// `settings.limitsHistoryWindows` (the `preferredWindow` of each read).
    pub windows: HashMap<String, String>,
}

/// Keeps the dock alive for the app's lifetime.
struct EdgeDockGlobal(#[allow(dead_code)] Entity<EdgeDock>);
impl Global for EdgeDockGlobal {}

/// Start the dock beside the main window (hook in `main.rs`).
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    // Only the shaped surface paints; the rest of the window stays clear.
    crate::native::glass::install_transparent_roots(cx);
    let dock = cx.new(|cx| EdgeDock::new(monitor, cx));
    cx.set_global(EdgeDockGlobal(dock));
}

pub struct EdgeDock {
    monitor: WeakEntity<TokenMonitor>,
    docks: Vec<Entity<DockState>>,
    settings: Option<EdgeDockSettings>,
    cells: Rc<Vec<DockCell>>,
    /// The material last pushed to the docks (`glass`, shaped-glass options).
    material: Option<(bool, Option<DockGlass>)>,
    /// Skips a notify that moved nothing the dock projects.
    gate: super::inputs::SyncGate<EdgeDockSettings>,
    _observe: Subscription,
    /// Re-projects on a clock: running sessions and the live rate expire.
    _clock: Task<()>,
}

impl EdgeDock {
    fn new(monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) -> Self {
        // `pushDockStats` / settings changes: re-project when an input moved.
        let observe = cx.observe(monitor, |this, monitor, cx| this.sync(&monitor, false, cx));
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(CLOCK_MS)).await;
                let ok = this.update(cx, |this, cx| {
                    if let Some(m) = this.monitor.upgrade() {
                        this.sync(&m, true, cx);
                    }
                });
                if ok.is_err() {
                    break;
                }
            }
        });
        let mut this = EdgeDock {
            monitor: monitor.downgrade(),
            docks: Vec::new(),
            settings: None,
            cells: Rc::new(Vec::new()),
            material: None,
            gate: Default::default(),
            _observe: observe,
            _clock: clock,
        };
        this.sync(monitor, true, cx);
        this
    }

    /// `controller.sync()` / `setCells`: follow settings and data. A notify
    /// (`force` false) that moved none of the dock's inputs is skipped.
    fn sync(&mut self, monitor: &Entity<TokenMonitor>, force: bool, cx: &mut Context<Self>) {
        self.settle_refresh(monitor, cx);
        let m = monitor.read(cx);
        if !self.gate.should_sync(m, &m.settings.edge_dock, force) {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let (settings, cells, show_used, glass, liquid, source) = {
            let m = monitor.read(cx);
            // `desktopLiveRate`: the shared desktop projection.
            let rate = m.desktop_live_rate(now);
            let s = &m.settings;
            // The shared aggregate when it carries limits, else this machine's.
            let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
            // M8c: the records the widget holds (`appearance().subscriptions`).
            let subscriptions = m.subscription_cards_snapshot();
            let input = CellInputs {
                subscriptions: subscriptions.as_ref(),
                items: s.edge_dock.items.as_deref(),
                limits,
                usage: &m.summary,
                limit_providers: s.limit_providers.as_deref(),
                show_used: s.show_limit_used,
                now_ms: now,
                utc_offset_secs: chrono::Local::now().offset().local_minus_utc(),
                live_rate: rate.sample.as_ref(),
                rate_burn: m.token_rate_burn(),
                rate_history: &rate.history,
                titles_enabled: s.home.session_titles_enabled,
            };
            let own =
                if cfg!(target_os = "windows") { &s.edge_dock.windows_backdrop } else { &s.edge_dock.mac_backdrop };
            let glass = if own == "inherit" { s.appearance.system_glass } else { own != "transparent" };
            let liquid = dock_glass(&s.appearance, &s.edge_dock.mac_backdrop);
            let source = HistorySource {
                providers: Rc::new(limits.providers.clone()),
                store: m.limit_history_store(),
                demo: crate::app::demo_mode_requested() || matches!(m.data, crate::app::DataState::Demo),
                scope: crate::views::limits::history::hub_stats_identity(&s.sync),
                stamp: format!(
                    "{:?}|{}|{}",
                    limits.updated_at,
                    limits.providers.len(),
                    crate::views::limits::history::hub_stats_identity(&s.sync)
                ),
                windows: s.view_state.limits_history_windows.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            };
            (s.edge_dock.clone(), build_cells(&input), s.show_limit_used, glass, liquid, source)
        };
        // `suspendScreenUi`: stopped while the screen is locked.
        if !can_use_edge_dock(&settings) || monitor.read(cx).screen_ui_suspended {
            self.stop(cx);
            self.settings = Some(settings);
            return;
        }
        let settings_changed = self.settings.as_ref() != Some(&settings);
        let cells_changed = *self.cells != cells;
        // The material follows the widget's appearance too (`updateGlassAppearance`).
        let material = (glass, liquid.clone());
        let material_changed = self.material.as_ref() != Some(&material);
        if material_changed {
            self.material = Some(material);
            for dock in &self.docks {
                dock.update(cx, |d, cx| {
                    d.glass = glass;
                    d.liquid = liquid.clone();
                    cx.notify();
                });
            }
        }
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
                    dock.update(cx, |d, cx| {
                        d.show_used = show_used;
                        d.glass = glass;
                        d.liquid = liquid.clone();
                        d.set_history_source(source.clone(), cx);
                        d.update_inputs(s, c, settings_changed, cx)
                    });
                }
                None => {
                    let monitor = self.monitor.clone();
                    let on_event: OnEvent = Rc::new(move |event, cx| handle_event(&monitor, event, cx));
                    let (s, c, all) = (settings.clone(), self.cells.clone(), displays.clone());
                    let dock = cx.new(|cx| DockState::new(s, all, fixed, c, on_event, cx));
                    dock.update(cx, |d, cx| {
                        d.show_used = show_used;
                        d.glass = glass;
                        d.liquid = liquid.clone();
                        d.set_history_source(source.clone(), cx);
                    });
                    kept.push(dock);
                }
            }
        }
        self.docks = kept;
        self.settings = Some(settings);
    }

    /// A refresh the button started has settled once nothing is probing.
    fn settle_refresh(&mut self, monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) {
        let probing = monitor.read(cx).limits.probing > 0;
        for dock in &self.docks {
            dock.update(cx, |d, _| {
                let now = d.now();
                if !probing && d.refresh_started.is_some_and(|at| now - at > 300.0) {
                    d.refresh_started = None;
                    d.ctrl.refresh_finished(now);
                }
            });
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        for dock in self.docks.drain(..) {
            dock.update(cx, |d, cx| d.close(cx));
        }
    }
}

/// `onPlacementChange`: persist a drop.
fn handle_event(monitor: &WeakEntity<TokenMonitor>, event: DockEvent, cx: &mut App) {
    let dropped = match event {
        DockEvent::Dropped(dropped) => dropped,
        DockEvent::Refresh => {
            monitor.update(cx, |m, _| m.refresh_limits()).ok();
            return;
        }
        // `toggleDockRateMode()`
        DockEvent::ToggleRateMode => {
            monitor.update(cx, |m, cx| m.toggle_token_rate_mode(cx)).ok();
            return;
        }
        DockEvent::RememberHistoryWindow(provider, window_key) => {
            monitor.update(cx, |m, _| m.remember_limits_history_window(&provider, &window_key)).ok();
            return;
        }
    };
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

/// What the pages last painted, to repaint only on change.
type LastPaint = (Option<RailPaint>, Option<usize>, Option<Rect>, Option<BubbleBounds>, bool);

/// A card switch in flight (`createCardSwitch`): the previous reading is
/// kept as an inert copy fading out over the incoming one.
#[derive(Clone)]
pub struct CardSwitch {
    pub ghost: DockCell,
    pub started: f64,
    /// The outgoing card's scroll offset when it was captured.
    pub scroll: gpui_kit::Point<Pixels>,
}

/// One display's dock: its controller, windows and poll.
pub struct DockState {
    pub ctrl: DockController,
    /// `showLimitUsed` (card readings show the used share).
    pub show_used: bool,
    /// The unfolded account history in the card (`inlineHistory`).
    pub history: Option<InlineHistory>,
    history_hovered: Option<String>,
    history_task: Option<Task<()>>,
    history_fold: Option<Task<()>>,
    /// `rememberLimitHistoryWindow`: the window last chosen per provider.
    history_windows: HashMap<String, String>,
    /// What the history is read from (`readLimitHistory`).
    pub history_source: HistorySource,
    /// Native material behind the surfaces (`buildWindows` material key):
    /// the dock's own style, or the widget's System Glass on `inherit`.
    pub glass: bool,
    /// Shaped Liquid Glass options, or `None` for the masked vibrancy.
    pub liquid: Option<DockGlass>,
    full_screen_read_at: f64,
    /// When the refresh button started a limits refresh still in flight.
    pub refresh_started: Option<f64>,
    pub cells: Rc<Vec<DockCell>>,
    windows: Vec<AnyWindowHandle>,
    natives: [Option<NativeWindow>; 3],
    applied: [Option<(Rect, f64, bool)>; 3],
    /// The card frame its window last took: the card paints and masks this
    /// frame, so the window bounds, the material's mask and GPUI's body
    /// always agree (upstream `positionSurface` sets bounds and mask in
    /// one step).
    pub bubble_committed: Rc<std::cell::Cell<Option<BubbleBounds>>>,
    /// A card frame change is queued and not yet applied.
    bubble_pending: Rc<std::cell::Cell<bool>>,
    bubble_window: Option<AnyWindowHandle>,
    async_cx: AsyncApp,
    last_paint: Option<LastPaint>,
    /// The card being crossfaded out after a switch (`cardSwitch.js`).
    pub card_switch: Option<CardSwitch>,
    /// The card last placed and whether its history was unfolded
    /// (`bubblePlaced`), to animate an unfold or fold.
    placed: Option<(String, bool)>,
    /// The card's scroll position (kept by the switch's outgoing copy).
    pub card_scroll: ScrollHandle,
    epoch: Instant,
    displays_read_at: f64,
    on_event: OnEvent,
    _poll: Task<()>,
}

impl DockState {
    fn new(
        settings: EdgeDockSettings,
        displays: Vec<Display>,
        fixed: Option<Display>,
        cells: Rc<Vec<DockCell>>,
        on_event: OnEvent,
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
            show_used: false,
            history: None,
            history_hovered: None,
            history_task: None,
            history_fold: None,
            history_windows: HashMap::new(),
            history_source: HistorySource::default(),
            glass: true,
            liquid: None,
            cells,
            windows: Vec::new(),
            natives: [None, None, None],
            applied: [None; 3],
            bubble_committed: Rc::default(),
            bubble_pending: Rc::default(),
            bubble_window: None,
            async_cx: cx.to_async(),
            last_paint: None,
            card_switch: None,
            placed: None,
            card_scroll: ScrollHandle::new(),
            epoch: Instant::now(),
            displays_read_at: 0.0,
            on_event,
            full_screen_read_at: 0.0,
            refresh_started: None,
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
        if surface == Surface::Bubble {
            self.bubble_window = Some(handle);
        }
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
        // `prefersReducedMotion` (the `reduceMotion` setting, else the OS).
        if now - self.displays_read_at < 1.0 {
            self.ctrl.reduced_motion = crate::theme::reduce_motion();
        }
        let open_before = self.ctrl.bubble_cell();
        let shown_before = self.ctrl.bubble_shown();
        let (cursor, button) = scripted_pointer().unwrap_or_else(|| (native::cursor(), native::primary_button_down()));
        self.ctrl.poll(cursor, button, now);
        // `refreshFullScreen`: polled while the mode depends on it.
        if self.ctrl.wants_full_screen_probe() && now - self.full_screen_read_at >= FULL_SCREEN_POLL_MS {
            self.full_screen_read_at = now;
            let full = self.ctrl.display().is_some_and(|d| native::is_full_screen(&d.id));
            self.ctrl.set_full_screen(full, now);
        } else if !self.ctrl.wants_full_screen_probe() {
            self.ctrl.set_full_screen(false, now);
        }
        for haptic in self.ctrl.take_haptics() {
            match haptic {
                Haptic::Generic => native::perform_haptic(0, 0),
                Haptic::Alignment => native::perform_haptic(1, 1),
            }
        }
        if self.ctrl.take_refresh_request() {
            self.refresh_started = Some(now);
            (self.on_event)(DockEvent::Refresh, cx);
        }
        if let Some(dropped) = self.ctrl.take_dropped() {
            (self.on_event)(DockEvent::Dropped(dropped), cx);
        }
        if open_before != self.ctrl.bubble_cell() {
            self.prune_history();
            self.note_card_switch(open_before, shown_before, now);
        }
        if self.card_switch.as_ref().is_some_and(|c| now - c.started >= motion::CARD_SWITCH_MS) {
            self.card_switch = None;
        }
        if let Some(cell) = self.ctrl.bubble_cell()
            && open_before != Some(cell)
            && let Some(c) = self.cells.get(cell)
        {
            self.ctrl.set_bubble_height(c.card_height(), now);
        }
        self.apply(now);
        let paint = (
            self.ctrl.rail_paint(now),
            self.ctrl.bubble_cell(),
            self.ctrl.handle_paint().map(|h| h.2),
            self.ctrl.bubble_paint(now),
            self.card_switch.is_some(),
        );
        if self.last_paint.as_ref() != Some(&paint) {
            self.last_paint = Some(paint);
            cx.notify();
        }
        let delay = self.ctrl.poll_delay_ms(now);
        if self.card_switch.is_some() { delay.min(FRAME_MS) } else { delay }
    }

    /// `captureCardSwitch`: a switch between two cards while one is showing
    /// crossfades them; a new opening, reduced motion, or a switch while one
    /// is still fading (a rapid selection takes over at once) does not.
    fn note_card_switch(&mut self, before: Option<usize>, was_shown: bool, now: f64) {
        let after = self.ctrl.bubble_cell();
        if before == after {
            return;
        }
        // On Windows the incoming reading replaces the card directly.
        let allowed = was_shown && after.is_some() && !self.ctrl.reduced_motion && !cfg!(target_os = "windows");
        let ghost = before.and_then(|i| self.cells.get(i)).cloned();
        self.card_switch = match ghost {
            Some(ghost) if allowed && self.card_switch.is_none() => {
                Some(CardSwitch { ghost, started: now, scroll: self.card_scroll.offset() })
            }
            _ => None,
        };
        self.card_scroll.set_offset(point(px(0.), px(0.)));
    }

    /// Push bounds, opacity and pointer pass-through to the native windows,
    /// on the main queue's next turn (see [`native::on_main_later`]).
    pub(super) fn apply(&mut self, now: f64) {
        self.ctrl.sync_bubble(now);
        let Some(frames) = self.ctrl.frame(now) else { return };
        let mut ops: Vec<NativeOp> = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            let Some(native) = self.natives[i].clone() else { continue };
            let mut next = (frame.bounds, frame.opacity, frame.takes_pointer && frame.opacity > 0.0);
            let prev = self.applied[i];
            let old = prev.map(|p| p.0);
            if i == Surface::Bubble as usize && self.bubble_window.is_some() && old != Some(next.0) {
                // The card's bounds take their own committed step (alpha
                // and pointer still go below). One at a time: while one is
                // queued, a newer frame retries on the next apply.
                if !self.bubble_pending.get() {
                    self.commit_bubble_frame(native.clone(), next.0, now);
                    self.applied[i] = Some((next.0, prev.map_or(next.1, |p| p.1), prev.map_or(next.2, |p| p.2)));
                } else if let Some(old) = old {
                    next.0 = old;
                }
            }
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

    /// Move the card's window to `bounds` the way upstream's
    /// `positionSurface` does: in one main-thread step outside any GPUI
    /// borrow, the window takes the frame, GPUI draws the card for exactly
    /// that frame (which masks the material to it), and one Core Animation
    /// transaction commits the bounds, the mask and the drawn frame
    /// together, so no composite ever pairs a mask with other bounds.
    fn commit_bubble_frame(&self, native: NativeWindow, bounds: Rect, now: f64) {
        let Some(handle) = self.bubble_window else { return };
        let paint = self.ctrl.bubble_paint(now).filter(|b| b.rect == bounds);
        let (committed, pending, mut cx) =
            (self.bubble_committed.clone(), self.bubble_pending.clone(), self.async_cx.clone());
        pending.set(true);
        native::on_main_later(Box::new(move || {
            native.in_transaction(|| {
                committed.set(paint);
                // The card re-renders for the committed frame.
                handle.update(&mut cx, |_, window, _| window.refresh()).ok();
                native.set_frame_and_draw(bounds);
            });
            pending.set(false);
        }));
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self._poll = Task::ready(());
        for handle in self.windows.drain(..) {
            handle.update(cx, |_, window, _| window.remove_window()).ok();
        }
        self.natives = [None, None, None];
    }

    /// `edgeDock:limitHistoryChanged`: a published snapshot re-reads the
    /// unfolded history.
    fn set_history_source(&mut self, source: HistorySource, cx: &mut Context<Self>) {
        let changed = source.stamp != self.history_source.stamp;
        // The saved map replaces the dock's copy (picks are saved at once).
        self.history_windows = source.windows.clone();
        self.history_source = source;
        if changed && let Some(open) = &self.history {
            let (key, interactive) = (open.key.clone(), open.interactive);
            self.read_history(key, interactive, cx);
        }
    }

    fn history_mode(&self) -> &str {
        self.ctrl.settings.history_open_mode.as_str()
    }

    /// `dockHistory.enter` / `leave` on an account row.
    pub fn history_hover(&mut self, key: &str, hovered: bool, cx: &mut Context<Self>) {
        if self.history_mode() == "off" {
            return;
        }
        if hovered {
            self.history_hovered = Some(key.to_string());
            self.history_fold = None;
            if self.history_mode() != "hover" || self.history.as_ref().is_some_and(|h| h.key == key || h.interactive) {
                return;
            }
            // Another account's history is open: switch at once; else rest first.
            if self.history.is_some() {
                self.read_history(key.to_string(), false, cx);
                return;
            }
            let key = key.to_string();
            self.history_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(HOVER_MS)).await;
                this.update(cx, |d, cx| {
                    if d.history_hovered.as_deref() == Some(key.as_str()) {
                        d.read_history(key.clone(), false, cx);
                    }
                })
                .ok();
            }));
            return;
        }
        if self.history_hovered.as_deref() == Some(key) {
            self.history_hovered = None;
        }
        // Only leaving folds a hover expansion away; a clicked one stays.
        if self.history.as_ref().is_some_and(|h| h.key == key && !h.interactive) {
            let key = key.to_string();
            self.history_fold = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(HOVER_MS)).await;
                this.update(cx, |d, cx| {
                    if d.history.as_ref().is_some_and(|h| h.key == key && !h.interactive)
                        && d.history_hovered.as_deref() != Some(key.as_str())
                    {
                        d.history = None;
                        cx.notify();
                    }
                })
                .ok();
            }));
        }
    }

    /// `openDockHistory(key, interactive)`: a click pins or folds it.
    pub fn history_click(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.history_mode() == "off" {
            return;
        }
        self.history_task = None;
        match &mut self.history {
            Some(open) if open.key == key => {
                if open.interactive {
                    self.history = None;
                    cx.notify();
                } else {
                    open.interactive = true;
                }
            }
            _ => self.read_history(key.to_string(), true, cx),
        }
    }

    /// `readDockHistory`: read off the UI thread, then unfold or refresh.
    fn read_history(&mut self, key: String, interactive: bool, cx: &mut Context<Self>) {
        let Some(provider) = self.history_source.providers.iter().find(|p| history_row_key(p) == key).cloned() else {
            if self.history.as_ref().is_some_and(|h| h.key == key) {
                self.history = None;
                cx.notify();
            }
            return;
        };
        let (store, demo) = (self.history_source.store.clone(), self.history_source.demo);
        let scope = self.history_source.scope.clone();
        let read = cx.background_spawn(async move { super::history::read(store, demo, &scope, &provider) });
        let provider_id = self
            .history_source
            .providers
            .iter()
            .find(|p| history_row_key(p) == key)
            .map(|p| p.provider.clone())
            .unwrap_or_default();
        self.history_task = Some(cx.spawn(async move |this, cx| {
            let data = read.await;
            this.update(cx, |d, cx| {
                match (data, &mut d.history) {
                    (Some((windows, persistent)), Some(open)) if open.key == key => {
                        open.replace(windows, persistent, &d.history_windows);
                    }
                    (Some((windows, persistent)), _) => {
                        d.history = Some(InlineHistory::new(
                            key,
                            interactive,
                            &provider_id,
                            windows,
                            persistent,
                            &d.history_windows,
                        ));
                    }
                    (None, Some(open)) if open.key == key => d.history = None,
                    (None, _) => return,
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// A card without the unfolded account drops it (`keys.has(...)`).
    fn prune_history(&mut self) {
        let keys: Vec<&String> = self
            .ctrl
            .bubble_cell()
            .and_then(|i| self.cells.get(i))
            .map(|c| c.accounts.iter().filter_map(|a| a.history_key.as_ref()).collect())
            .unwrap_or_default();
        if self.history.as_ref().is_some_and(|h| !keys.contains(&&h.key)) {
            self.history = None;
            self.history_task = None;
        }
    }

    /// The history's window selector (`rememberWindow`).
    pub fn history_select(&mut self, window_key: String, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.history {
            self.history_windows.insert(open.provider.clone(), window_key.clone());
            (self.on_event)(DockEvent::RememberHistoryWindow(open.provider.clone(), window_key.clone()), cx);
            if open.selected != window_key {
                open.selected = window_key;
                open.hovered_bucket = None;
                cx.notify();
            }
        }
    }

    pub fn history_bucket(&mut self, bucket: Option<String>, cx: &mut Context<Self>) {
        if let Some(open) = &mut self.history
            && open.hovered_bucket != bucket
        {
            open.hovered_bucket = bucket;
            cx.notify();
        }
    }

    /// The card measured its content (`edgeDock:bubbleSize`).
    pub fn report_card_height(&mut self, cell_id: &str, height: f64, cx: &mut Context<Self>) {
        let current = self.ctrl.bubble_cell().and_then(|i| self.cells.get(i)).map(|c| c.id.as_str());
        if current != Some(cell_id) || (self.ctrl.bubble_height() - height).abs() < 1.0 {
            return;
        }
        let now = self.now();
        // `wasExpanded !== expanded`: an unfold or fold of the same card springs.
        let expanded = self.history.is_some();
        if self.placed.as_ref().is_some_and(|(id, was)| id == cell_id && *was != expanded) {
            self.ctrl.animate_next_placement();
        }
        self.placed = Some((cell_id.to_string(), expanded));
        self.ctrl.set_bubble_height(height, now);
        self.apply(now);
        cx.notify();
    }

    pub fn click_cell(&mut self, index: usize, cx: &mut Context<Self>) {
        let now = self.now();
        let (before, shown) = (self.ctrl.bubble_cell(), self.ctrl.bubble_shown());
        self.ctrl.click_cell(index, now);
        self.prune_history();
        self.note_card_switch(before, shown, now);
        if let Some(c) = self.cells.get(index) {
            self.ctrl.set_bubble_height(c.card_height(), now);
        }
        self.apply(now);
        cx.notify();
    }

    /// `bridge.toggleRateMode()`
    pub fn toggle_rate_mode(&mut self, cx: &mut Context<Self>) {
        (self.on_event)(DockEvent::ToggleRateMode, cx);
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
        app_id: Some("com.llmeiflower.token-monitor-rs".into()),
        // The dock never becomes key, so GPUI's default inactive cap (~30
        // fps) would hold the card spring and glow fades; upstream's page
        // runs at the display rate (`requestAnimationFrame`).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let view_dock = dock.clone();
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title(surface_title(surface));
        if let Some(native) = NativeWindow::of(window) {
            native.make_borderless();
        }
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

/// `liquidGlass()` for the dock (`main.js`): shaped Liquid Glass when the
/// dock's style resolves to one, Reduce Transparency is off and macOS 26+.
pub fn dock_glass(appearance: &crate::settings::appearance::AppearanceSettings, own: &str) -> Option<DockGlass> {
    use crate::native::glass;
    let mode = glass::edge_dock_backdrop_mode(&appearance.mac_backdrop, own);
    let wanted = cfg!(target_os = "macos")
        && glass::is_liquid_glass_backdrop(mode)
        && !glass::reduce_transparency()
        && glass::liquid_glass_supported();
    wanted.then(|| {
        let bg = appearance.palette_bg(crate::settings::appearance::applied_scheme());
        DockGlass {
            dark: !tm_core::theme_presets::is_light(bg),
            style: glass::liquid_glass_style(mode),
            tint_opacity: appearance.liquid_glass_tint(mode),
            tint_background: tm_core::theme_presets::hex(bg),
        }
    })
}
