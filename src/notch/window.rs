//! The notch's window (upstream `createNotchController` window plumbing +
//! `buildNotchData` wiring in `main.js`). [`Notch`] follows the app's
//! settings and data; while enabled it owns one [`NotchState`]: a frameless,
//! transparent, non-activating pop-up window on the camera housing and the
//! cursor poll that drives its [`NotchController`].

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::controller::{Effect, NotchController};
use super::data::{HistoryDays, NotchData, NotchInputs, PanelRate, build_notch_data, summary_rate_items};
use super::geometry::Slots;
use super::screen::read_screens;
use super::settings::{NotchSettings, notch_supported};
use crate::app::TokenMonitor;
use crate::edge_dock::geometry::{Point, Rect};
use crate::edge_dock::native::{self as dock_native, NativeWindow};
use tm_collector::session_activity::SessionQuery;
use tm_core::session_live::LiveFactsMap;

/// `readGeometry` cadence (`now - geometryReadAt >= 2000`).
const GEOMETRY_POLL_MS: f64 = 2000.0;
/// `FULL_SCREEN_POLL_MS`
const FULL_SCREEN_POLL_MS: f64 = 500.0;
/// How often the data is re-projected without a push (running sessions and
/// the live rate expire).
const CLOCK_MS: u64 = 1000;
/// How often live session evidence is re-read.
const LIVE_READ_MS: u64 = 2000;

/// Keeps the notch alive for the app's lifetime.
struct NotchGlobal(#[allow(dead_code)] Entity<Notch>);
impl Global for NotchGlobal {}

/// Start the notch beside the main window (hook in `main.rs`).
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    // Only the shaped surface paints; the rest of the window stays clear.
    crate::native::glass::install_transparent_roots(cx);
    let notch = cx.new(|cx| Notch::new(monitor, cx));
    cx.set_global(NotchGlobal(notch));
}

pub struct Notch {
    monitor: WeakEntity<TokenMonitor>,
    state: Option<Entity<NotchState>>,
    /// `notchRateTrackers`: the summary's own live-rate trackers.
    rates: crate::live_rate::ScopedRates,
    /// Live session evidence and when it was last read (`refreshSessionActivity`).
    live: Rc<LiveFactsMap>,
    live_read_at: Option<Instant>,
    live_reading: bool,
    /// Skips a notify that moved nothing the panel projects.
    gate: crate::edge_dock::inputs::SyncGate<NotchSettings>,
    _observe: Subscription,
    _clock: Task<()>,
}

impl Notch {
    fn new(monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) -> Self {
        // Stats pushes / settings changes: re-project when an input moved.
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
        let mut this = Notch {
            monitor: monitor.downgrade(),
            state: None,
            rates: crate::live_rate::ScopedRates::notch(),
            live: Rc::new(LiveFactsMap::new()),
            live_read_at: None,
            live_reading: false,
            gate: Default::default(),
            _observe: observe,
            _clock: clock,
        };
        this.sync(monitor, true, cx);
        this
    }

    /// `syncNotch` / `controller.sync()`: follow settings and data.
    /// A notify (`force` false) that moved none of the panel's inputs is
    /// skipped; the clock and fresh session evidence always re-project.
    fn sync(&mut self, monitor: &Entity<TokenMonitor>, force: bool, cx: &mut Context<Self>) {
        let settings = monitor.read(cx).settings.notch.clone();
        // `suspendScreenUi` / `setLocked`: stopped while the screen is locked.
        if !notch_supported() || !settings.enabled || monitor.read(cx).screen_ui_suspended {
            if let Some(state) = self.state.take() {
                state.update(cx, |s, cx| s.close(cx));
            }
            // Opening again projects at once.
            self.gate = Default::default();
            return;
        }
        if !self.gate.should_sync(monitor.read(cx), &settings, force || self.state.is_none()) {
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let data = {
            let m = monitor.read(cx);
            let s = &m.settings;
            // `notchDataFor`: the summary trackers, then the desktop reading.
            let rate_input = m.live_rate_input(now);
            let rate_items = if settings.summary_enabled {
                summary_rate_items(&settings, &s.window.tray_content, &s.window.tray_custom_layout)
            } else {
                Vec::new()
            };
            self.rates.observe(&rate_input, &rate_items, now);
            let summary_rates = self.rates.samples(rate_input.hub_mode, now);
            let burn = m.token_rate_burn();
            let desktop = m.desktop_live_rate(now);
            let live_rate = PanelRate {
                rate: desktop.sample.as_ref().map(|s| s.value(burn)),
                idle: desktop.sample.as_ref().is_none_or(|s| s.idle),
                burn,
            };
            let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
            let history = if s.history_enabled {
                m.trends.history.as_ref().map(|h| HistoryDays { days: &h.daily, complete: true })
            } else {
                None
            };
            let local = chrono::Local::now();
            let input = NotchInputs {
                settings: &settings,
                usage: &m.summary,
                limits,
                limits_enabled: s.limits_enabled,
                limit_providers: s.limit_providers.as_deref(),
                show_used: s.show_limit_used,
                tray_content: &s.window.tray_content,
                tray_custom_layout: &s.window.tray_custom_layout,
                history,
                live_rate,
                summary_rates,
                now_ms: now,
                utc_offset_secs: local.offset().local_minus_utc(),
                today_key: local.format("%Y-%m-%d").to_string(),
                live: &self.live,
                titles_enabled: s.home.session_titles_enabled,
            };
            build_notch_data(&input)
        };
        self.refresh_live(monitor, now, cx);
        let show_used = monitor.read(cx).settings.show_limit_used;
        let appearance = monitor.read(cx).settings.appearance.clone();
        match &self.state {
            Some(state) => state.update(cx, |s, cx| {
                s.show_used = show_used;
                if s.appearance != appearance {
                    s.appearance = appearance;
                    cx.notify();
                }
                s.update_inputs(settings, data, cx)
            }),
            None => {
                let weak = self.monitor.clone();
                let state = cx.new(|cx| NotchState::new(settings, data, weak, cx));
                state.update(cx, |s, _| {
                    s.show_used = show_used;
                    s.appearance = appearance;
                });
                self.state = Some(state);
            }
        }
    }
}

impl Notch {
    /// Re-read the transcript / registry evidence off the main thread, at
    /// most every [`LIVE_READ_MS`] (`RENEW_INTERVAL_MS` is 10s upstream; the
    /// collector's watcher reacts within seconds, so this stays close).
    fn refresh_live(&mut self, monitor: &Entity<TokenMonitor>, now: i64, cx: &mut Context<Self>) {
        if self.live_reading || self.live_read_at.is_some_and(|at| at.elapsed() < Duration::from_millis(LIVE_READ_MS)) {
            return;
        }
        let m = monitor.read(cx);
        // Demo data names no real transcripts.
        if m.tokscale.is_none() {
            return;
        }
        let Some(roots) = tm_collector::session_activity::Roots::from_env() else { return };
        let period = m.summary.period(tm_core::PeriodKind::Month);
        let queries: Vec<SessionQuery> = period
            .sessions
            .iter()
            .filter(|(_, s)| !s.archived && tm_core::session_live::is_session_activity_client(&s.client))
            .map(|(key, s)| SessionQuery {
                key: key.clone(),
                client: s.client.clone(),
                session_id: s.session_id.clone(),
                last_used_ms: s.last_active_ms.unwrap_or(0),
            })
            .collect();
        self.live_reading = true;
        self.live_read_at = Some(Instant::now());
        let task = cx
            .background_executor()
            .spawn(async move { tm_collector::session_activity::read_live_facts(&roots, &queries, now) });
        cx.spawn(async move |this, cx| {
            let facts = task.await;
            this.update(cx, |this, cx| {
                this.live_reading = false;
                if *this.live != facts {
                    this.live = Rc::new(facts);
                    if let Some(m) = this.monitor.upgrade() {
                        this.sync(&m, true, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }
}

/// The open panel's own view state (`view` in `renderer/notch/panel.js`).
#[derive(Debug, Clone, PartialEq)]
pub struct PanelView {
    pub page: String,
    pub limit_page: usize,
    pub breakdown_period: &'static str,
    /// `view.scrub`: the hovered past day's index in the week.
    pub scrub: Option<usize>,
    /// The hovered breakdown row (`column`, `index`).
    pub highlight: Option<(&'static str, usize)>,
    /// Window page per limits column key.
    pub window_pages: Vec<(String, usize)>,
    /// A native horizontal swipe in progress (`gesture`).
    pub swipe: Option<Swipe>,
    /// The last page change, for the `.notch-page` transition:
    /// `(when, previous page, forward)`.
    pub page_motion: Option<(Instant, String, bool)>,
    /// Limits strip wheel stepping (`limitWheel`): `(sum, stepped, last at)`.
    pub limit_wheel: (f64, bool, Option<Instant>),
    /// Entrance motion (`is-entering`): when the panel last opened.
    pub opened_at: Option<Instant>,
    /// The limits strip's smooth scroll: `(from position, started)`.
    pub limit_motion: Option<(f32, Instant)>,
}

/// Which lane a swipe moves (`swipeDestination`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lane {
    /// The limits strip's account pages.
    Strip,
    /// The panel's pages.
    Outer,
}

/// A swipe in flight (`gesture` in `renderer/notch/panel.js`).
#[derive(Debug, Clone, PartialEq)]
pub struct Swipe {
    pub id: u64,
    /// The origin page's index in the page order.
    pub page: usize,
    /// The limits strip's `(origin page, page count)` when it takes part.
    pub strip: Option<(usize, usize)>,
    pub destination: Option<(Lane, usize, usize)>,
    pub amount: f64,
    /// `decision`: the committed direction once fingers lift.
    pub decision: i32,
}

/// `swipeDestination(page, count, strip, direction)`: account pages first
/// while that direction has another; an edge passes on to the main pages.
pub fn swipe_destination(
    page: usize,
    count: usize,
    strip: Option<(usize, usize)>,
    direction: f64,
) -> (Lane, usize, usize) {
    let step: i64 = if direction > 0.0 {
        1
    } else if direction < 0.0 {
        -1
    } else {
        0
    };
    if let Some((origin, pages)) = strip
        && step != 0
    {
        let target = origin as i64 + step;
        if target >= 0 && (target as usize) < pages {
            return (Lane::Strip, origin, target as usize);
        }
    }
    let target = (page as i64 + step).clamp(0, count.saturating_sub(1) as i64) as usize;
    (Lane::Outer, page, target)
}

impl Default for PanelView {
    fn default() -> Self {
        PanelView {
            page: "home".into(),
            limit_page: 0,
            breakdown_period: "today",
            scrub: None,
            highlight: None,
            window_pages: Vec::new(),
            swipe: None,
            page_motion: None,
            limit_wheel: (0.0, false, None),
            opened_at: None,
            limit_motion: None,
        }
    }
}

/// The notch window and its poll.
pub struct NotchState {
    pub ctrl: NotchController,
    pub data: Rc<NotchData>,
    pub view: PanelView,
    pub show_used: bool,
    /// The widget appearance the shell's material follows.
    pub appearance: crate::settings::appearance::AppearanceSettings,
    monitor: WeakEntity<TokenMonitor>,
    window: Option<AnyWindowHandle>,
    native: Option<NativeWindow>,
    applied: Option<(Rect, f64, bool)>,
    epoch: Instant,
    screens_read_at: f64,
    full_screen_read_at: f64,
    /// `fullScreenDisplayId`: the display `full_screen_read_at` is about.
    full_screen_display: Option<String>,
    /// The progressive blur window and its mask state (`paintBlur`).
    blur: Option<super::blur::BlurWindow>,
    blur_key: String,
    blur_opacity: f64,
    blur_attempts: u32,
    blur_failed: bool,
    blur_masks: Option<(String, Vec<u8>, Vec<u8>)>,
    reduce_transparency: bool,
    shell: Option<super::blur::ShellWindow>,
    /// Core Animation's summary wave (`createMacNotchWave`) and its bars.
    native_wave: Option<super::native::NativeWave>,
    wave_bars: Vec<super::native::WaveBar>,
    /// The native swipe tracker and whether it may track now.
    swipe_monitor: Option<super::native::SwipeMonitor>,
    pub swipe_allowed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The last frame / summary drawn, to skip redundant repaints.
    painted: Option<(Option<super::controller::Frame>, bool, bool)>,
    _poll: Task<()>,
}

impl NotchState {
    fn new(
        settings: NotchSettings,
        data: NotchData,
        monitor: WeakEntity<TokenMonitor>,
        cx: &mut Context<Self>,
    ) -> Self {
        let screens = read_screens();
        if std::env::var_os("TOKEN_MONITOR_NOTCH_DEBUG").is_some() {
            eprintln!("[notch] screens {screens:?}");
        }
        let mut ctrl = NotchController::new(settings, screens);
        ctrl.set_summary(data.summary.is_some(), true, 0.0);
        let entity = cx.entity();
        open_window(entity, cx);
        let poll = cx.spawn(async move |this, cx| {
            loop {
                let Ok(delay) = this.update(cx, |s, cx| s.tick(cx)) else { break };
                cx.background_executor().timer(Duration::from_millis(delay)).await;
            }
        });
        NotchState {
            ctrl,
            data: Rc::new(data),
            view: PanelView::default(),
            show_used: false,
            appearance: Default::default(),
            monitor,
            window: None,
            native: None,
            applied: None,
            epoch: Instant::now(),
            screens_read_at: 0.0,
            full_screen_read_at: f64::NEG_INFINITY,
            full_screen_display: None,
            painted: None,
            swipe_monitor: None,
            native_wave: None,
            wave_bars: Vec::new(),
            blur: None,
            blur_key: String::new(),
            blur_opacity: -1.0,
            blur_attempts: 0,
            blur_failed: false,
            blur_masks: None,
            reduce_transparency: false,
            shell: None,
            swipe_allowed: Default::default(),
            _poll: poll,
        }
    }

    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * 1000.0
    }

    fn update_inputs(&mut self, settings: NotchSettings, data: NotchData, cx: &mut Context<Self>) {
        let now = self.now();
        self.ctrl.set_settings(settings, now);
        if *self.data != data {
            let summary_changed = self.data.summary != data.summary;
            self.ctrl.set_summary(data.summary.is_some(), summary_changed, now);
            if !data.panel.pages.contains(&self.view.page) {
                self.view.page = data.panel.pages.first().cloned().unwrap_or_default();
            }
            self.data = Rc::new(data);
            cx.notify();
        }
        self.apply();
    }

    /// The view's measured ear widths (`topNotch:size` slots).
    pub fn report_slots(&mut self, slots: Slots, cx: &mut Context<Self>) {
        let now = self.now();
        self.ctrl.set_slots(slots, now);
        self.apply();
        cx.notify();
    }

    /// One poll: geometry, full screen, cursor, motion; then the window.
    fn tick(&mut self, cx: &mut Context<Self>) -> u64 {
        let now = self.now();
        if now - self.screens_read_at >= GEOMETRY_POLL_MS {
            self.screens_read_at = now;
            self.ctrl.set_reduced_motion(crate::theme::reduce_motion());
            self.reduce_transparency = super::blur::reduce_transparency();
            let screens = read_screens();
            if !screens.displays.is_empty() {
                self.ctrl.set_screens(screens, now);
            }
        }
        if self.ctrl.settings.hide_summary_in_full_screen {
            // Another display is asked at once, not after the old one's answer expires.
            let display = self.ctrl.layout().map(|l| l.display.id);
            if display != self.full_screen_display || now - self.full_screen_read_at >= FULL_SCREEN_POLL_MS {
                self.full_screen_read_at = now;
                let full = display.as_deref().is_some_and(dock_native::is_full_screen);
                self.full_screen_display = display;
                self.ctrl.set_full_screen(full, now);
            }
        } else {
            self.ctrl.set_full_screen(false, now);
        }
        let (cursor, button) =
            scripted_pointer().unwrap_or_else(|| (dock_native::cursor(), dock_native::primary_button_down()));
        self.ctrl.poll(cursor, button, now);
        #[cfg(feature = "driver")]
        self.scripted_swipe(cx);
        self.ctrl.advance(now);
        for effect in self.ctrl.take_effects() {
            match effect {
                Effect::Haptic => dock_native::perform_haptic(0, 0),
            }
        }
        let was_open = self.view.opened_at.is_some();
        if !self.ctrl.expanded() {
            self.view.scrub = None;
            self.view.highlight = None;
            self.view.opened_at = None;
            if self.view.swipe.take().is_some()
                && let Some(m) = &self.swipe_monitor
            {
                m.cancel();
            }
        } else if !was_open {
            // Entrance motion plays once per reveal, never on a data push.
            self.view.opened_at = Some(Instant::now());
        }
        self.swipe_allowed
            .store(self.ctrl.settings.swipe_gestures && self.ctrl.expanded(), std::sync::atomic::Ordering::Relaxed);
        self.apply();
        self.paint_blur();
        self.sync_native_wave();
        // An unanswered measurement needs a draw even when no frame moved.
        let paint = (self.ctrl.frame().cloned(), self.ctrl.expanded(), self.ctrl.summary_visible());
        if self.painted.as_ref() != Some(&paint) || self.ctrl.measurement_pending() {
            self.painted = Some(paint);
            cx.notify();
        }
        self.ctrl.poll_delay_ms()
    }

    /// `topNotch:frame` → `advanceMotion(elapsed)`: one spring step per
    /// display frame, run just before the frame draws (the page's
    /// `requestAnimationFrame` with one frame in flight).
    pub fn advance_frame(&mut self, cx: &mut Context<Self>) {
        if !self.ctrl.moving() {
            return;
        }
        let now = self.now();
        self.ctrl.advance(now);
        self.apply();
        self.paint_blur();
        self.sync_native_wave();
        let paint = (self.ctrl.frame().cloned(), self.ctrl.expanded(), self.ctrl.summary_visible());
        if self.painted.as_ref() != Some(&paint) {
            self.painted = Some(paint);
            cx.notify();
        }
    }

    /// `syncNativeWave`: only at rest, with the measured summary showing.
    fn native_wave_allowed(&self) -> bool {
        self.native_wave.is_some()
            && !self.ctrl.expanded()
            && !self.ctrl.moving()
            && self.ctrl.frame().is_none_or(|f| f.progress <= 0.0)
            && !self.ctrl.shell_hidden()
            && self.ctrl.summary_measured()
            && !self.ctrl.settings_reduced_motion()
            && self.ctrl.summary_visible()
    }

    /// Whether Core Animation draws the summary wave now.
    pub fn native_wave_active(&self) -> bool {
        self.native_wave_allowed() && !self.wave_bars.is_empty()
    }

    pub fn set_wave_bars(&mut self, bars: Vec<super::native::WaveBar>) {
        self.wave_bars = bars;
        self.sync_native_wave();
    }

    fn sync_native_wave(&mut self) {
        let allowed = self.native_wave_allowed();
        let bars = if allowed { self.wave_bars.clone() } else { Vec::new() };
        if let Some(wave) = self.native_wave.as_mut() {
            wave.update(&bars);
        }
    }

    /// `paintBlur(current, progress)`: the blur fades with the open
    /// progress; its mask stays fixed during motion.
    fn paint_blur(&mut self) {
        use super::blur;
        use super::geometry::{NOTCH_BLUR_FEATHER, metrics, notch_blur_bounds};
        // A blur given up on stays off until the setting or Reduce
        // Transparency turns it off and on again.
        if !self.ctrl.settings.progressive_blur || self.reduce_transparency {
            self.blur_failed = false;
        }
        let enabled = cfg!(target_os = "macos") && self.ctrl.settings.progressive_blur && !self.reduce_transparency;
        // Never without the shell it belongs to.
        let progress = if self.native.is_some() { self.ctrl.blur_progress() } else { 0.0 };
        let opacity = (progress * 100.0).round() / 100.0;
        let layout = self.ctrl.layout();
        let Some(layout) = layout.filter(|_| enabled && !self.blur_failed) else {
            self.blur = None;
            return;
        };
        if opacity == 0.0 && self.blur.is_none() {
            return;
        }
        if self.blur.is_none() {
            self.blur = blur::BlurWindow::new();
            self.blur_key.clear();
            self.blur_opacity = -1.0;
        }
        let Some(win) = self.blur.as_ref() else { return };
        let zoom = self.ctrl.settings.zoom();
        let flare = if layout.geometry.notched { metrics::OPEN_FLARE * zoom } else { 0.0 };
        let o = layout.open;
        let panel = Rect::new(o.x + flare, o.y, o.width - 2.0 * flare, o.height);
        let bounds = notch_blur_bounds(&layout.display.bounds, &panel, NOTCH_BLUR_FEATHER);
        let scale = if layout.display.scale_factor > 0.0 { layout.display.scale_factor } else { 2.0 };
        let key = format!("{bounds:?}|{panel:?}|{scale}|{zoom}");
        if opacity > 0.0 && !win.visible() {
            // The material builds its layers only once on screen: show it
            // transparent, mask it, then fade.
            self.blur_key.clear();
            self.blur_opacity = 0.0;
            self.blur_attempts = 0;
            win.set_alpha(0.0);
            win.set_frame(bounds);
            win.show_below(self.shell.as_ref());
        }
        if win.visible() && key != self.blur_key {
            win.set_frame(bounds);
            if self.blur_masks.as_ref().is_none_or(|m| m.0 != key) {
                let relative = Rect::new(panel.x - bounds.x, panel.y - bounds.y, panel.width, panel.height);
                let radius = metrics::OPEN_RADIUS * zoom;
                let png = |scale: f64, curve: fn(f64) -> f64| {
                    let (buf, w, h) = blur::blur_mask(
                        bounds.width,
                        bounds.height,
                        relative,
                        radius,
                        NOTCH_BLUR_FEATHER,
                        scale,
                        curve,
                    );
                    blur::mask_png(buf, w, h).unwrap_or_default()
                };
                // The blur mask is sampled per point; the visible fade at device scale.
                self.blur_masks = Some((key.clone(), png(scale, blur::alpha_curve), png(1.0, blur::strength_curve)));
            }
            let masked = self.blur_masks.as_ref().is_some_and(|(_, alpha, strength)| {
                win.apply_mask(alpha, strength, bounds.width, bounds.height, blur::NOTCH_BLUR_RADIUS)
            });
            if !masked {
                if self.blur_opacity != 0.0 {
                    win.set_alpha(0.0);
                    self.blur_opacity = 0.0;
                }
                self.blur_key.clear();
                self.blur_attempts += 1;
                if self.blur_attempts > blur::MAX_ATTEMPTS {
                    self.blur_failed = true;
                    self.blur = None;
                    eprintln!("[top-notch] progressive blur unavailable");
                }
                return;
            }
            self.blur_key = key;
        }
        if self.blur_key.is_empty() || opacity == self.blur_opacity {
            return;
        }
        self.blur_opacity = opacity;
        win.set_alpha(opacity);
        if opacity == 0.0 {
            win.hide();
        }
    }

    /// Push frame, opacity and pointer pass-through on the main queue's
    /// next turn (as the edge dock does).
    fn apply(&mut self) {
        let Some(native) = &self.native else { return };
        let Some(bounds) = self.ctrl.viewport() else { return };
        let hidden = self.ctrl.window_hidden();
        let next = (bounds, if hidden { 0.0 } else { 1.0 }, self.ctrl.capturing() && !hidden);
        let prev = self.applied;
        if prev == Some(next) {
            return;
        }
        let frame = (prev.map(|p| p.0) != Some(next.0)).then_some(next.0);
        let alpha = (prev.map(|p| p.1) != Some(next.1)).then_some(next.1);
        let ignore = (prev.map(|p| p.2) != Some(next.2)).then_some(!next.2);
        self.applied = Some(next);
        let native = native.clone();
        dock_native::on_main_later(Box::new(move || {
            if let Some(b) = frame {
                native.set_frame(b);
            }
            if let Some(a) = alpha {
                native.set_alpha(a);
            }
            if let Some(i) = ignore {
                native.set_ignores_mouse(i);
            }
        }));
    }

    fn attach(&mut self, handle: AnyWindowHandle, native: Option<NativeWindow>) {
        if let Some(n) = &native {
            n.set_alpha(0.0);
            n.set_ignores_mouse(true);
            // `hasShadow: false` (`controller.js` `createWindow`).
            n.set_has_shadow(false);
            n.prepare();
        }
        self.window = Some(handle);
        self.native = native;
        self.applied = None;
        self.apply();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self._poll = Task::ready(());
        self.swipe_monitor = None;
        self.native_wave = None;
        self.blur = None;
        if let Some(handle) = self.window.take() {
            handle.update(cx, |_, window, _| window.remove_window()).ok();
        }
        self.native = None;
    }

    /// A press on the painted shell (`topNotch:press`).
    pub fn press(&mut self, cx: &mut Context<Self>) {
        let now = self.now();
        let cursor = scripted_pointer().map(|p| p.0).unwrap_or_else(dock_native::cursor);
        self.ctrl.press(cursor, now);
        self.apply();
        cx.notify();
    }

    pub fn select_page(&mut self, page: &str, cx: &mut Context<Self>) {
        if self.view.page != page {
            self.view.swipe = None;
            self.commit_page(page);
            cx.notify();
        }
    }

    /// `commitPage(page)`: the outgoing page slides out the way the order runs.
    fn commit_page(&mut self, page: &str) {
        let pages = &self.data.panel.pages;
        let from = pages.iter().position(|p| *p == self.view.page);
        let to = pages.iter().position(|p| p == page);
        let forward = to > from;
        let previous = std::mem::replace(&mut self.view.page, page.to_string());
        self.view.scrub = None;
        self.view.page_motion = (!self.ctrl.settings_reduced_motion()).then(|| (Instant::now(), previous, forward));
    }

    /// A wheel event on the page (`topNotch:wheel`).
    pub fn wheel(&mut self, delta_x: f64, delta_y: f64, cx: &mut Context<Self>) {
        let now = self.now();
        let cursor = scripted_pointer().map(|p| p.0).unwrap_or_else(dock_native::cursor);
        let natural = super::native::natural_scrolling();
        self.ctrl.wheel(delta_x, delta_y, cursor, natural, now);
        self.apply();
        cx.notify();
    }

    /// The limits strip's vertical wheel: one page per gesture
    /// (`limitWheel`, 24pt threshold, 180ms quiet resets).
    pub fn limits_wheel(&mut self, delta_x: f64, delta_y: f64, page_count: usize, cx: &mut Context<Self>) {
        if page_count <= 1 || delta_x.abs() >= delta_y.abs() {
            return;
        }
        let w = &mut self.view.limit_wheel;
        if w.2.is_none_or(|at| at.elapsed() > Duration::from_millis(180)) {
            *w = (0.0, false, None);
        }
        w.2 = Some(Instant::now());
        if w.1 {
            return;
        }
        w.0 += delta_y;
        if w.0.abs() < 24.0 {
            return;
        }
        w.1 = true;
        let step = w.0.signum() as i64;
        let next = (self.view.limit_page as i64 + step).clamp(0, page_count as i64 - 1) as usize;
        self.go_to_limit_page(next, cx);
    }

    /// `goTo(index)`: scroll the strip to an account page (smooth unless
    /// Reduce Motion).
    pub fn go_to_limit_page(&mut self, page: usize, cx: &mut Context<Self>) {
        if page != self.view.limit_page {
            let from = self.view.limit_page as f32;
            self.view.limit_page = page;
            self.view.limit_motion = (!self.ctrl.settings_reduced_motion()).then(|| (from, Instant::now()));
            cx.notify();
        }
    }

    /// `applyScroll(record)`: a native horizontal swipe step.
    pub fn apply_swipe(&mut self, record: super::native::SwipeRecord, cx: &mut Context<Self>) {
        use super::native::SwipePhase;
        let pages = self.data.panel.pages.clone();
        if !self.ctrl.expanded() || pages.is_empty() {
            return;
        }
        if record.phase == SwipePhase::Began {
            self.finish_swipe();
            let columns = self.data.panel.columns.len();
            let strip_pages = columns.div_ceil(3);
            let strip = (self.view.page == "limits" && strip_pages > 1).then_some((self.view.limit_page, strip_pages));
            let page = pages.iter().position(|p| *p == self.view.page).unwrap_or(0);
            self.view.swipe = Some(Swipe { id: record.id, page, strip, destination: None, amount: 0.0, decision: 0 });
        }
        let reduced = self.ctrl.settings_reduced_motion();
        let Some(swipe) = self.view.swipe.as_mut().filter(|s| s.id == record.id) else { return };
        let amount = record.amount.clamp(-1.0, 1.0);
        if amount != 0.0 {
            swipe.destination = Some(swipe_destination(swipe.page, pages.len(), swipe.strip, amount));
        }
        swipe.amount = amount;
        if matches!(record.phase, SwipePhase::Ended | SwipePhase::Cancelled) {
            swipe.decision = if record.phase == SwipePhase::Ended { amount.signum() as i32 } else { 0 };
            if reduced {
                self.finish_swipe();
                cx.notify();
                return;
            }
        }
        if record.complete {
            self.finish_swipe();
        }
        cx.notify();
    }

    /// Driver builds only: `TOKEN_MONITOR_NOTCH_SWIPE=<file>` holds a swipe at
    /// the signed amount read from that file on every poll (an empty file
    /// cancels it), so each offset can be captured.
    #[cfg(feature = "driver")]
    fn scripted_swipe(&mut self, cx: &mut Context<Self>) {
        use super::native::{SwipePhase, SwipeRecord};
        let Some(path) = std::env::var_os("TOKEN_MONITOR_NOTCH_SWIPE") else { return };
        let amount = std::fs::read_to_string(path).ok().and_then(|t| t.trim().parse::<f64>().ok());
        let held = self.view.swipe.as_ref().map(|s| (s.id, s.amount));
        let (id, amount, phase) = match (amount, held) {
            (Some(a), Some((_, held))) if a == held => return,
            (Some(a), Some((id, _))) => (id, a, SwipePhase::Changed),
            (Some(a), None) => (u64::MAX, a, SwipePhase::Began),
            (None, Some((id, _))) => (id, 0.0, SwipePhase::Cancelled),
            (None, None) => return,
        };
        let complete = phase == SwipePhase::Cancelled;
        self.apply_swipe(SwipeRecord { id, amount, phase, complete, x: 0.0, y: 0.0 }, cx);
    }

    /// `finishSwipe()`: commit the decided page or account page.
    fn finish_swipe(&mut self) {
        let Some(swipe) = self.view.swipe.take() else { return };
        let pages = self.data.panel.pages.clone();
        match swipe.destination {
            Some((Lane::Strip, origin, target)) => {
                self.view.limit_page = if swipe.decision != 0 { target } else { origin };
            }
            Some((Lane::Outer, _, target)) if swipe.decision != 0 => {
                if let Some(page) = pages.get(target).cloned()
                    && page != self.view.page
                {
                    // The drag already moved the page; no second transition.
                    self.view.page = page;
                    self.view.scrub = None;
                    self.view.page_motion = None;
                }
            }
            _ => {}
        }
    }

    /// `onRefreshLimits` (the panel's refresh button).
    pub fn refresh_limits(&mut self, cx: &mut Context<Self>) {
        self.monitor.update(cx, |m, _| m.refresh_limits()).ok();
    }

    /// `bridge.toggleRateMode()` → `toggleDockRateMode()`
    pub fn toggle_rate_mode(&mut self, cx: &mut Context<Self>) {
        self.monitor.update(cx, |m, cx| m.toggle_token_rate_mode(cx)).ok();
    }

    /// Whether a limits refresh is in flight (the refresh button spins).
    pub fn refreshing(&self, cx: &App) -> bool {
        self.monitor.upgrade().is_some_and(|m| m.read(cx).limits.probing > 0)
    }
}

/// Driver builds only: `TOKEN_MONITOR_NOTCH_POINTER=<file>` replaces the
/// cursor with `x y [down]` read from that file on every poll, so the
/// notch's states can be verified without moving the user's pointer.
#[cfg(feature = "driver")]
fn scripted_pointer() -> Option<(Point, Option<bool>)> {
    let path = std::env::var_os("TOKEN_MONITOR_NOTCH_POINTER")?;
    let text = std::fs::read_to_string(path).ok()?;
    let mut parts = text.split_whitespace();
    let x = parts.next()?.parse().ok()?;
    let y = parts.next()?.parse().ok()?;
    Some((Point { x, y }, Some(parts.next() == Some("down"))))
}

#[cfg(not(feature = "driver"))]
fn scripted_pointer() -> Option<(Point, Option<bool>)> {
    None
}

/// The notch's frameless, transparent, non-activating pop-up window.
fn open_window(state: Entity<NotchState>, cx: &mut Context<NotchState>) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.), px(0.)),
            size: size(px(360.), px(32.)),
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
        // The panel never becomes key, so GPUI's default inactive cap (~30
        // fps) would hold every spring frame; upstream's page runs at the
        // display rate (`requestAnimationFrame`).
        inactive_frame_interval: None,
        ..Default::default()
    };
    let view_state = state.clone();
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title("Notch Panel");
        // Borderless and shadowless before the first frame attaches the material.
        super::screen::make_borderless(window);
        if let Some(native) = NativeWindow::of(window) {
            native.set_has_shadow(false);
        }
        cx.new(|cx| super::view::NotchView::new(view_state, cx))
    });
    let weak = state.downgrade();
    cx.spawn(async move |_, cx| {
        let Ok((handle, _view)) = task.await else { return };
        let native = handle
            .update(cx, |_, window, _| {
                (NativeWindow::of(window), super::blur::ShellWindow::of(window), super::native::NativeWave::of(window))
            })
            .ok();
        // `startScrollMonitor`: steps arrive on a channel, outside AppKit's
        // event dispatch.
        let (tx, rx) = async_channel::unbounded::<super::native::SwipeRecord>();
        let allowed = weak.update(cx, |s, _| s.swipe_allowed.clone()).ok();
        let monitor = allowed.and_then(|allowed| {
            handle
                .update(cx, |_, window, _| {
                    let send: Rc<dyn Fn(super::native::SwipeRecord)> = Rc::new(move |r| {
                        let _ = tx.try_send(r);
                    });
                    super::native::install(window, send, allowed)
                })
                .ok()
                .flatten()
        });
        let (native, shell, wave) = match native {
            Some((n, s, w)) => (n, s, w),
            None => (None, None, None),
        };
        weak.update(cx, |s, cx| {
            s.attach(handle, native);
            s.shell = shell;
            s.native_wave = wave;
            s.swipe_monitor = monitor;
            cx.notify();
        })
        .ok();
        while let Ok(record) = rx.recv().await {
            if weak.update(cx, |s, cx| s.apply_swipe(record, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}
