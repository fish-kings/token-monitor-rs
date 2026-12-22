//! The notch's window (upstream `createNotchController` window plumbing +
//! `buildNotchData` wiring in `main.js`). [`Notch`] follows the app's
//! settings and data; while enabled it owns one [`NotchState`]: a frameless,
//! transparent, non-activating pop-up window on the camera housing and the
//! cursor poll that drives its [`NotchController`].

use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::*;

use super::controller::{Effect, NotchController};
use super::data::{HistoryDays, NotchData, NotchInputs, build_notch_data};
use super::geometry::Slots;
use super::screen::{Screens, read_screens};
use super::settings::{NotchSettings, notch_supported};
use crate::app::TokenMonitor;
use crate::edge_dock::cells::LiveRate;
use crate::edge_dock::geometry::{Point, Rect};
use crate::edge_dock::native::{self as dock_native, NativeWindow};

/// `readGeometry` cadence (`now - geometryReadAt >= 2000`).
const GEOMETRY_POLL_MS: f64 = 2000.0;
/// `FULL_SCREEN_POLL_MS`
const FULL_SCREEN_POLL_MS: f64 = 500.0;
/// How often the data is re-projected without a push (running sessions and
/// the live rate expire).
const CLOCK_MS: u64 = 1000;

/// Keeps the notch alive for the app's lifetime.
struct NotchGlobal(#[allow(dead_code)] Entity<Notch>);
impl Global for NotchGlobal {}

/// Start the notch beside the main window (hook in `main.rs`).
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    let notch = cx.new(|cx| Notch::new(monitor, cx));
    cx.set_global(NotchGlobal(notch));
}

pub struct Notch {
    monitor: WeakEntity<TokenMonitor>,
    state: Option<Entity<NotchState>>,
    live_rate: LiveRate,
    rate_seen: (u64, u64),
    _observe: Subscription,
    _clock: Task<()>,
}

impl Notch {
    fn new(monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(monitor, |this, monitor, cx| this.sync(&monitor, cx));
        let clock = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(CLOCK_MS)).await;
                let ok = this.update(cx, |this, cx| {
                    if let Some(m) = this.monitor.upgrade() {
                        this.sync(&m, cx);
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
            live_rate: LiveRate::default(),
            rate_seen: (0, 0),
            _observe: observe,
            _clock: clock,
        };
        this.sync(monitor, cx);
        this
    }

    /// `syncNotch` / `controller.sync()`: follow settings and data.
    fn sync(&mut self, monitor: &Entity<TokenMonitor>, cx: &mut Context<Self>) {
        let settings = monitor.read(cx).settings.notch.clone();
        if !notch_supported() || !settings.enabled {
            if let Some(state) = self.state.take() {
                state.update(cx, |s, cx| s.close(cx));
            }
            return;
        }
        let now = chrono::Utc::now().timestamp_millis();
        let data = {
            let m = monitor.read(cx);
            let today = m.summary.period(tm_core::PeriodKind::Today);
            let counters = (today.timed_output_tokens, today.timed_duration_ms);
            if counters != self.rate_seen {
                self.rate_seen = counters;
                self.live_rate.observe(&m.summary, now);
            }
            let s = &m.settings;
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
                history,
                live_rate: self.live_rate.reading(now),
                now_ms: now,
                utc_offset_secs: local.offset().local_minus_utc(),
                today_key: local.format("%Y-%m-%d").to_string(),
            };
            build_notch_data(&input)
        };
        let show_used = monitor.read(cx).settings.show_limit_used;
        match &self.state {
            Some(state) => state.update(cx, |s, cx| {
                s.show_used = show_used;
                s.update_inputs(settings, data, cx)
            }),
            None => {
                let weak = self.monitor.clone();
                let state = cx.new(|cx| NotchState::new(settings, data, weak, cx));
                state.update(cx, |s, _| s.show_used = show_used);
                self.state = Some(state);
            }
        }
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
        }
    }
}

/// The notch window and its poll.
pub struct NotchState {
    pub ctrl: NotchController,
    pub data: Rc<NotchData>,
    pub view: PanelView,
    pub show_used: bool,
    monitor: WeakEntity<TokenMonitor>,
    window: Option<AnyWindowHandle>,
    native: Option<NativeWindow>,
    applied: Option<(Rect, f64, bool)>,
    epoch: Instant,
    screens_read_at: f64,
    full_screen_read_at: f64,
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
            monitor,
            window: None,
            native: None,
            applied: None,
            epoch: Instant::now(),
            screens_read_at: 0.0,
            full_screen_read_at: f64::NEG_INFINITY,
            painted: None,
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
            let screens = read_screens();
            if !screens.displays.is_empty() {
                self.ctrl.set_screens(screens, now);
            }
        }
        if self.ctrl.settings.hide_summary_in_full_screen {
            if now - self.full_screen_read_at >= FULL_SCREEN_POLL_MS {
                self.full_screen_read_at = now;
                let full = self.ctrl.layout().is_some_and(|l| dock_native::is_full_screen(&l.display.id));
                self.ctrl.set_full_screen(full, now);
            }
        } else {
            self.ctrl.set_full_screen(false, now);
        }
        let (cursor, button) =
            scripted_pointer().unwrap_or_else(|| (dock_native::cursor(), dock_native::primary_button_down()));
        self.ctrl.poll(cursor, button, now);
        self.ctrl.advance(now);
        for effect in self.ctrl.take_effects() {
            match effect {
                Effect::Haptic => dock_native::perform_haptic(0, 0),
            }
        }
        if !self.ctrl.expanded() {
            self.view.scrub = None;
            self.view.highlight = None;
        }
        self.apply();
        let paint = (self.ctrl.frame().cloned(), self.ctrl.expanded(), self.ctrl.summary_visible());
        if self.painted.as_ref() != Some(&paint) {
            self.painted = Some(paint);
            cx.notify();
        }
        self.ctrl.poll_delay_ms()
    }

    /// Push frame, opacity and pointer pass-through on the main queue's
    /// next turn (as the edge dock does).
    fn apply(&mut self) {
        let Some(native) = &self.native else { return };
        let Some(bounds) = self.ctrl.viewport() else { return };
        let hidden = self.ctrl.shell_hidden() || self.ctrl.awaiting_measurement();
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
            n.prepare();
        }
        self.window = Some(handle);
        self.native = native;
        self.applied = None;
        self.apply();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        self._poll = Task::ready(());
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
            self.view.page = page.to_string();
            self.view.scrub = None;
            cx.notify();
        }
    }

    /// `onRefreshLimits` (the panel's refresh button).
    pub fn refresh_limits(&mut self, cx: &mut Context<Self>) {
        self.monitor.update(cx, |m, _| m.refresh_limits()).ok();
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
        app_id: Some("com.javis603.token-monitor".into()),
        ..Default::default()
    };
    let view_state = state.clone();
    let task = gpui_kit::open_window(options, cx, move |window, cx| {
        window.set_window_title("Notch Panel");
        cx.new(|cx| super::view::NotchView::new(view_state, cx))
    });
    let weak = state.downgrade();
    cx.spawn(async move |_, cx| {
        let Ok((handle, _view)) = task.await else { return };
        let native = handle
            .update(cx, |_, window, _| {
                super::screen::make_borderless(window);
                NativeWindow::of(window)
            })
            .ok()
            .flatten();
        weak.update(cx, |s, cx| {
            s.attach(handle, native);
            cx.notify();
        })
        .ok();
    })
    .detach();
}

#[allow(dead_code)]
fn _screens_type_check(_: Screens) {}
