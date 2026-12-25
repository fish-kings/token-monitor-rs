//! Native surfaces and app behaviour (M7a): the tray item, window
//! behaviours, the global shortcut and start at login, wired to the main
//! window through [`NativeState`] and the `impl TokenMonitor` block below.

pub mod autostart;
mod controls;
pub(crate) use controls::view_switcher_min;
pub mod glass;
pub mod glass_chrome;
pub mod native_sessions;
pub mod scanner;
pub mod shortcuts;
pub mod single_instance;
pub mod traffic_lights;
pub mod tray;
pub mod tray_compose;
pub mod tray_image;
pub mod tray_layout;
pub mod tray_text;
pub mod window_behavior;

use std::time::{Duration, Instant};

use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::views::View;
use tray::{MenuState, Tray, TrayEvent, TrayImage};
use window_behavior::CloseAction;

/// `persistBoundsSoon`'s 400ms debounce.
const PERSIST_BOUNDS_MS: u64 = 400;
/// `popoverBlurMatchesPress`'s window for a blur caused by the tray press.
const BLUR_PRESS_MS: u128 = 750;

/// True under the GPUI Kit driver: the window must stay where screenshots
/// expect it (no restored bounds, no hidden tray-mode start).
pub fn driver_session() -> bool {
    std::env::var_os("GPUI_KIT_DRIVER").is_some()
}

#[derive(Default)]
pub struct NativeState {
    tray: Option<Tray>,
    tray_tx: Option<async_channel::Sender<TrayEvent>>,
    /// The key of the last composed tray image (skips re-rasterizing).
    tray_key: String,
    tray_image: Option<TrayImage>,
    shortcut: Option<shortcuts::Registration>,
    /// `recentPopoverBlur`: when the popover hid on blur.
    hidden_by_blur_at: Option<Instant>,
    pub(crate) persist_bounds: Option<Task<()>>,
    /// `.footer-update-actions.is-disclosed`: the pointer entered
    /// `.utility-actions` and has not left the group since.
    utility_hovered: bool,
    /// Whether the secondary footer action is (being) revealed, and since when.
    utility_reveal: (bool, Option<Instant>),
    /// The settings the window was last configured from.
    applied: Option<crate::settings::window::WindowSettings>,
    /// The renderer's display live-rate trackers
    /// (`observeDisplayLiveTokenRates`): shared by the tray, the floating
    /// bubble and the notch's custom layout.
    live_rate: std::cell::RefCell<crate::live_rate::ScopedRates>,
    _tasks: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl TokenMonitor {
    /// The display live rates (`displayLiveTokenRateSamples()`).
    /// Observing first is idempotent: unchanged counters keep the sample.
    pub(crate) fn display_live_rates(&self, now_ms: i64) -> crate::native::tray_layout::LiveRates {
        let input = self.live_rate_input(now_ms);
        let items = self.display_live_rate_items();
        let mut rates = self.native.live_rate.borrow_mut();
        rates.observe(&input, &items, now_ms);
        rates.samples(input.hub_mode, now_ms)
    }

    pub(crate) fn native_utility_hovered(&self) -> bool {
        self.native.utility_hovered
    }

    pub(crate) fn set_native_utility_hovered(&mut self, hovered: bool) {
        self.native.utility_hovered = hovered;
    }

    /// `windowToggleShortcutStatus(shortcut, registered)`.
    pub(crate) fn native_shortcut_status(&self, shortcut: &str) -> &'static str {
        match &self.native.shortcut {
            Some(reg) => reg.status(shortcut),
            None if shortcut.is_empty() => "off",
            None => "unregistered",
        }
    }

    /// `startAtLogin` change from Settings (`applyLoginItem`).
    pub(crate) fn set_start_at_login(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.window.start_at_login = on;
        self.window_settings_changed(window, cx);
    }

    /// Called once from `TokenMonitor::new`.
    pub(crate) fn start_native(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Tray clicks and menu rows.
        let (tx, rx) = async_channel::unbounded::<TrayEvent>();
        self.native.tray_tx = Some(tx);
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(event) = rx.recv().await {
                if this.update_in(cx, |this, window, cx| this.handle_tray_event(event, window, cx)).is_err() {
                    break;
                }
            }
        });
        self.native._tasks.push(task);

        // The global shortcut.
        let (registration, presses) = shortcuts::Registration::new();
        self.native.shortcut = Some(registration);
        let task = cx.spawn_in(window, async move |this, cx| {
            while presses.recv().await.is_ok() {
                if this.update_in(cx, |this, window, cx| this.toggle_from_shortcut(window, cx)).is_err() {
                    break;
                }
            }
        });
        self.native._tasks.push(task);

        // The tray follows the numbers even while the window is hidden (and so
        // not rendering); unchanged images are not recomposed.
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let tick = this.update(cx, |this, cx| {
                    this.update_tray(cx);
                    this.tick_live_rates(cx);
                    this.tick_auto_export(cx);
                    this.tick_discord_rpc();
                });
                if tick.is_err() {
                    break;
                }
            }
        });
        self.native._tasks.push(task);

        // `powerMonitor` lock-screen / unlock-screen.
        let (lock_tx, lock_rx) = async_channel::unbounded::<bool>();
        window_behavior::observe_screen_lock(lock_tx);
        let task = cx.spawn_in(window, async move |this, cx| {
            while let Ok(locked) = lock_rx.recv().await {
                let alive = this.update_in(cx, |this, window, cx| {
                    if locked { this.suspend_screen_ui(window, cx) } else { this.resume_screen_ui(window, cx) }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        self.native._tasks.push(task);

        // `syncLoginItemSettingFromOs`
        let actual = autostart::enabled();
        if self.settings.window.start_at_login != actual {
            self.settings.window.start_at_login = actual;
            self.save_settings();
        }

        // Hide on blur (tray mode), remember bounds.
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() || !this.settings.window.tray_mode {
                return;
            }
            if window_behavior::is_shown(window) {
                window_behavior::hide(window);
                this.native.hidden_by_blur_at = Some(Instant::now());
                this.apply_activation_policy(false, cx);
            }
        });
        self.native._subscriptions.push(sub);
        let sub = cx.observe_window_bounds(window, |this, window, cx| {
            this.persist_bounds_soon(window, cx);
            this.track_window_maximized(window);
        });
        self.native._subscriptions.push(sub);

        self.apply_window_settings(window, cx);
        if self.settings.window.tray_mode && !driver_session() {
            // `enterTrayMode`: the popover starts hidden.
            cx.defer_in(window, |this, window, cx| {
                window_behavior::hide(window);
                this.apply_activation_policy(false, cx);
            });
        }
    }

    /// `applyWindowSettings` + tray create/destroy + activation policy +
    /// shortcut registration + login item, after any window setting change.
    pub(crate) fn apply_window_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.window.normalize();
        let w = self.settings.window.clone();
        // `enterTrayMode` / `exitTrayMode` (main.js:5742–5746, 5776).
        match self.native.applied.as_ref().map(|a| a.tray_mode) {
            Some(false) if w.tray_mode => self.suspend_window_maximized(window),
            Some(true) if !w.tray_mode && window_behavior::is_shown(window) => self.restore_window_maximized(window),
            _ => {}
        }
        window_behavior::apply_profile(window, window_behavior::profile(&w.window_behavior));
        if w.show_tray_icon && self.native.tray.is_none() {
            self.native.tray = self.native.tray_tx.clone().and_then(Tray::new);
            self.native.tray_key.clear();
            eprintln!("[tray] created: {}", self.native.tray.is_some());
        } else if !w.show_tray_icon && self.native.tray.take().is_some() {
            eprintln!("[tray] removed");
        }
        let shown = window_behavior::is_shown(window);
        self.apply_activation_policy(shown, cx);
        // `applyMacSpaceBehavior` (after the activation policy, as upstream).
        window_behavior::apply_space_behavior(window, w.tray_mode);
        if let Some(reg) = self.native.shortcut.as_mut() {
            reg.configure(&w.window_toggle_shortcut);
        }
        let previous_login = self.native.applied.as_ref().map(|a| a.start_at_login);
        if previous_login.is_some_and(|p| p != w.start_at_login) {
            self.settings.window.start_at_login = autostart::apply(w.start_at_login);
        }
        self.native.applied = Some(self.settings.window.clone());
        self.update_tray(cx);
    }

    /// `applyMacActivationPolicy`: Dock icon shown or hidden.
    fn apply_activation_policy(&self, main_window_visible: bool, cx: &mut App) {
        let accessory = window_behavior::activation_accessory(&self.settings.window, main_window_visible);
        cx.set_activation_policy(if accessory { ActivationPolicy::Accessory } else { ActivationPolicy::Regular });
    }

    /// Save a window-settings edit and apply it.
    pub(crate) fn window_settings_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_window_settings(window, cx);
        self.save_settings();
        cx.notify();
    }

    /// `persistBoundsSoon`: 400ms after the last move/resize. Tray popovers
    /// keep only their size (the origin follows the tray icon).
    fn persist_bounds_soon(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // M7d: the collapsed pill persists as `floatingBubbleBounds` instead.
        if driver_session() || window.is_maximized() || window.is_fullscreen() || crate::floating_bubble::is_collapsed()
        {
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(PERSIST_BOUNDS_MS)).await;
            let _ = this.update_in(cx, |this, window, _| {
                if crate::floating_bubble::is_collapsed() {
                    return;
                }
                let b = window.bounds();
                let prev = this.settings.window.window_bounds;
                let (width, height) = (f64::from(b.size.width), f64::from(b.size.height));
                let next = if this.settings.window.tray_mode {
                    crate::settings::window::SavedBounds {
                        x: prev.and_then(|p| p.x),
                        y: prev.and_then(|p| p.y),
                        width,
                        height,
                    }
                } else {
                    crate::settings::window::SavedBounds {
                        x: Some(f64::from(b.origin.x)),
                        y: Some(f64::from(b.origin.y)),
                        width,
                        height,
                    }
                };
                if prev != Some(next) {
                    this.settings.window.window_bounds = Some(next);
                    this.save_settings();
                }
            });
        });
        self.native.persist_bounds = Some(task);
    }

    /// `suspendScreenUi`: on lock, a tray-mode app drops its screen UI (edge
    /// dock, notch, popover) until unlock (macOS only, like upstream).
    fn suspend_screen_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("[screen] locked");
        if self.screen_ui_suspended || !self.settings.window.tray_mode || !cfg!(target_os = "macos") {
            return;
        }
        self.screen_ui_suspended = true;
        self.hide_main_window(window, cx);
        eprintln!("[screen] screen UI suspended (popover shown: {})", window_behavior::is_shown(window));
        cx.notify();
    }

    /// `resumeScreenUi`: rebuild the dock surfaces and refresh the tray; a
    /// non-tray window is focused again.
    fn resume_screen_ui(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("[screen] unlocked");
        let was = std::mem::replace(&mut self.screen_ui_suspended, false);
        if !was {
            return;
        }
        self.update_tray(cx);
        if !self.settings.window.tray_mode {
            self.focus_existing_window(window, cx);
        }
        cx.notify();
    }

    /// `app.on('second-instance', () => setImmediate(focusExistingWindow))`.
    pub(crate) fn listen_second_instance(
        &mut self,
        focus: async_channel::Receiver<()>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let task = cx.spawn_in(window, async move |this, cx| {
            while focus.recv().await.is_ok() {
                eprintln!("[single-instance] second launch: focusing");
                if this.update_in(cx, |this, window, cx| this.focus_existing_window(window, cx)).is_err() {
                    break;
                }
            }
        });
        self.native._tasks.push(task);
    }

    /// `focusExistingWindow`: an open onboarding window takes the focus;
    /// otherwise the popover / main window is shown (and restored).
    pub(crate) fn focus_existing_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.screen_ui_suspended || crate::onboarding::focus_if_open(cx) {
            return;
        }
        if !self.settings.window.tray_mode {
            window_behavior::apply_space_behavior(window, false);
        }
        self.show_main_window(window, cx);
    }

    /// `showPopover` / `focusExistingWindow`.
    pub(crate) fn show_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // M7d: `if (floatingBubbleState.collapsed) expandFloatingBubble()`.
        if crate::floating_bubble::expand_if_collapsed(window, cx) {
            return;
        }
        if self.settings.window.tray_mode {
            #[cfg(target_os = "macos")]
            if let Some(frame) = self.native.tray.as_ref().and_then(|t| t.frame()) {
                window_behavior::position_popover(window, frame);
            }
        }
        self.apply_activation_policy(true, cx);
        window_behavior::show(window);
        // `restoreWindowMaximized` after `mainWindow.show()` (main.js:4488, 5776).
        self.restore_window_maximized(window);
        cx.notify();
    }

    pub(crate) fn hide_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window_behavior::hide(window);
        self.apply_activation_policy(false, cx);
    }

    /// The titlebar close button (`mainWindowCloseAction`): the drawn "×".
    /// On macOS the native red button asks [`Self::native_close_requested`].
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn close_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match window_behavior::close_action(&self.settings.window) {
            CloseAction::HidePopover | CloseAction::HideWindow => self.hide_main_window(window, cx),
            CloseAction::CloseWindow => window.remove_window(),
        }
    }

    /// `windowShouldClose:`: hide as [`Self::close_main_window`] does and keep
    /// the window, or let AppKit close it.
    #[cfg(target_os = "macos")]
    pub(crate) fn native_close_requested(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match window_behavior::close_action(&self.settings.window) {
            CloseAction::HidePopover | CloseAction::HideWindow => {
                self.hide_main_window(window, cx);
                false
            }
            CloseAction::CloseWindow => true,
        }
    }

    /// The pin button: `saveSettings({ windowBehavior: nextWindowBehavior(...) })`.
    pub(crate) fn cycle_window_behavior(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let next = crate::settings::window::next_window_behavior(&self.settings.window.window_behavior);
        self.settings.window.window_behavior = next.into();
        self.window_settings_changed(window, cx);
    }

    /// `windowToggleShortcutAction`
    fn toggle_from_shortcut(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("[shortcut] pressed");
        if self.settings.window.tray_mode {
            self.toggle_popover(window, cx, false);
        } else if crate::floating_bubble::expand_if_collapsed(window, cx) {
            // `expandFloatingBubble`
        } else if window_behavior::is_shown(window) && !window_behavior::is_minimized(window) {
            self.hide_main_window(window, cx);
        } else {
            self.show_main_window(window, cx);
        }
    }

    /// `popoverToggleAction`: a tray press whose blur already hid the
    /// popover closes it rather than reopening it.
    fn toggle_popover(&mut self, window: &mut Window, cx: &mut Context<Self>, from_tray: bool) {
        let blur_matched = from_tray
            && self.native.hidden_by_blur_at.take().is_some_and(|at| at.elapsed().as_millis() <= BLUR_PRESS_MS);
        let visible = window_behavior::is_shown(window);
        let focused = window.is_window_active();
        let hide = if from_tray { visible || blur_matched } else { visible && focused };
        if hide {
            if visible {
                self.hide_main_window(window, cx);
            }
        } else {
            self.show_main_window(window, cx);
        }
    }

    fn handle_tray_event(&mut self, event: TrayEvent, window: &mut Window, cx: &mut Context<Self>) {
        eprintln!("[tray] event {event:?}");
        match event {
            // `trayToggleAction`
            TrayEvent::Toggle => {
                if self.settings.window.tray_mode {
                    self.toggle_popover(window, cx, true);
                } else {
                    self.show_main_window(window, cx);
                }
            }
            TrayEvent::Refresh => self.refresh_now(cx),
            TrayEvent::OpenView(id) => {
                let view = View::ALL.into_iter().find(|v| crate::settings_panel::main_screen::view_id(*v) == id);
                if let Some(view) = view {
                    self.settings_open = false;
                    self.set_view(view, false, cx);
                }
                self.show_main_window(window, cx);
            }
            // `openDashboardFromTray`: the Dashboard renders in the main window (M8a).
            TrayEvent::OpenDashboard => {
                if !self.screen_ui_suspended {
                    self.open_dashboard(window, cx);
                }
            }
            TrayEvent::SetTrayContent(value) => {
                self.settings.window.tray_content = crate::settings::window::normalize_tray_content(&value).into();
                self.window_settings_changed(window, cx);
            }
            // `onSetWindowPresentation`
            TrayEvent::SetPresentation(value) => {
                let w = &mut self.settings.window;
                if value == "tray" {
                    w.show_tray_icon = true;
                    w.tray_mode = true;
                } else {
                    w.tray_mode = false;
                    w.window_behavior = crate::settings::window::normalize_window_behavior(&value, "floating").into();
                }
                self.window_settings_changed(window, cx);
            }
            TrayEvent::SetNotch(key, value) => {
                // `notchMenuPatch`: one key, normalized like a load.
                let mut saved = serde_json::Map::new();
                self.settings.notch.write_json(&mut saved);
                saved.insert(key.into(), value);
                let animation = self.settings.notch.number_animation;
                self.settings.notch = crate::notch::settings::NotchSettings::from_json(&saved);
                self.settings.notch.number_animation = animation;
                self.save_settings();
                cx.notify();
            }
            TrayEvent::OpenSettings => {
                if !self.settings_open {
                    self.settings_open = true;
                    self.view_menu_open = false;
                    self.open_settings_panel(window, cx);
                }
                self.show_main_window(window, cx);
            }
            TrayEvent::OpenNotchSettings => {
                // `openSettingsPanel('notch')`: Window expanded on the Notch page.
                self.view_menu_open = false;
                self.open_settings_on_display_surface(crate::settings_panel::window::DisplaySurface::Notch, window, cx);
                self.show_main_window(window, cx);
            }
            TrayEvent::Quit => cx.quit(),
        }
    }

    /// The footer's Refresh button / the tray's Refresh now
    /// (`refreshStats({ force: true })`).
    pub(crate) fn refresh_now(&mut self, cx: &mut Context<Self>) {
        // M8d: the Status view's refresh re-checks the status pages.
        if self.view == crate::views::View::Status && !self.settings_open {
            self.refresh_status_view_manually(cx);
            return;
        }
        if let Some(collector) = &self.collector {
            collector.refresh(false);
        }
        self.refresh_limits();
        cx.notify();
    }

    /// `updateTray`: title, image and menu from the current numbers.
    pub(crate) fn update_tray(&mut self, _cx: &mut Context<Self>) {
        if self.native.tray.is_none() {
            return;
        }
        let w = &self.settings.window;
        let mode = w.tray_content.clone();
        let stats = tray_text::TrayStats {
            today: &self.summary.today,
            month: &self.summary.month,
            all_time: &self.summary.all_time,
            // `formatTrayText(desktopQuotaStats(...latestStats))`: the
            // aggregated `stats.limits` (main.js:4096-4100).
            providers: &self.displayed_limits().providers,
        };
        let options = tray_text::TrayTextOptions {
            limit_providers: self.settings.limit_providers.clone(),
            show_limit_used: self.settings.show_limit_used,
        };
        let text = tray_text::format_tray_text(&stats, &mode, &options);
        let now = chrono::Utc::now().timestamp_millis();
        let live = self.display_live_rates(now);
        let (key, compose): (String, Box<dyn Fn() -> Option<tiny_skia::Pixmap>>) =
            if matches!(mode.as_str(), "liveTokenRate" | "custom" | "limitsAllSessions") {
                // M7d: `trayDataUrlForMode(mode, 44, colors, { trayInk: true })`.
                let image = crate::floating_bubble::content::tray_generated_image(
                    &mode,
                    &w.tray_custom_layout,
                    w.show_tray_provider_badge,
                    &stats,
                    &options,
                    live,
                    now,
                );
                let key =
                    format!("{mode}|{}", image.as_ref().map_or(String::new(), |p| format!("{:x}", fnv(p.data()))));
                (key, Box::new(move || image.clone()))
            } else if tray_text::is_bars_mode(&mode) && text.is_empty() {
                let selection = match mode.as_str() {
                    "barsSession" => tray_text::pick_by_kind_priority(
                        stats.providers,
                        &[tm_core::limits::model::WindowKind::Session, tm_core::limits::model::WindowKind::Weekly],
                    ),
                    "barsWeekly" => tray_text::pick_worst_limit_provider(
                        stats.providers,
                        Some(tm_core::limits::model::WindowKind::Weekly),
                    )
                    .map(|(s, _)| s),
                    "barsAllSessions" => None,
                    _ => tray_text::pick_worst_limit_provider(stats.providers, None).map(|(s, _)| s),
                };
                let show_used = options.show_limit_used;
                if mode == "barsAllSessions" {
                    let picks = tray_text::pick_configured_limit_providers(stats.providers, &options);
                    let key = format!(
                        "{mode}|{show_used}|{}",
                        picks
                            .iter()
                            .map(|p| format!(
                                "{}:{:?}:{:?}",
                                p.selection.provider.provider, p.remaining, p.selection.secondary_percent
                            ))
                            .collect::<Vec<_>>()
                            .join(",")
                    );
                    let image = tray_image::all_sessions_icon(&picks, show_used);
                    (key, Box::new(move || image.clone()))
                } else {
                    let key = selection.as_ref().map(|s| {
                        format!(
                            "{mode}|{show_used}|{}:{:?}:{:?}",
                            s.provider.provider, s.primary_percent, s.secondary_percent
                        )
                    });
                    let image = selection.as_ref().and_then(|s| tray_image::bars_icon(s, show_used));
                    (key.unwrap_or_default(), Box::new(move || image.clone()))
                }
            } else {
                // Usage modes show the top provider's mark; everything else the
                // app mark (`getDefaultTrayIcon`), which is also upstream's
                // fallback while a generated image is unavailable.
                let provider = tray_text::pick_usage_provider_id(&stats, &mode);
                let badge = w.show_tray_provider_badge;
                let key = format!("usage|{provider:?}|{badge}");
                (key, Box::new(move || provider.as_deref().and_then(|id| tray_image::provider_icon(id, badge))))
            };
        if key != self.native.tray_key {
            // `shouldUseTemplateTrayIcon(id)`: generated images always, marks unless badged.
            let template = tray_text::is_generated_mode(&mode) || !w.show_tray_provider_badge;
            self.native.tray_image = compose().and_then(|p| {
                Some(TrayImage { png: tray_image::png(&p)?, width: p.width(), height: p.height(), template })
            });
            self.native.tray_key = key;
        }
        let menu_state = MenuState {
            refreshing: self.limits.probing > 0,
            views: tray::OPEN_VIEW_MENU_ITEMS
                .iter()
                .map(|(id, _)| {
                    let view = View::ALL.into_iter().find(|v| crate::settings_panel::main_screen::view_id(*v) == *id);
                    (*id, view.is_some_and(|v| !self.view_disabled(v)))
                })
                .collect(),
            tray_content: mode.clone(),
            presentation: if w.tray_mode { "tray".into() } else { w.window_behavior.clone() },
            version: env!("CARGO_PKG_VERSION").into(),
            codex_accounts: codex_menu_accounts(&self.limits.summary.providers),
            notch: crate::notch::settings::notch_supported().then(|| {
                let n = &self.settings.notch;
                tray::NotchMenuState {
                    enabled: n.enabled,
                    hover_action: n.hover_action.clone(),
                    summary_enabled: n.summary_enabled,
                    hide_summary_in_full_screen: n.hide_summary_in_full_screen,
                }
            }),
        };
        let menu = tray::build_menu(&menu_state, &|k| t(k).to_string(), &|v| {
            t_with("trayMenu.version", &[("version", v)]).to_string()
        });
        let image = self.native.tray_image.clone();
        if let Some(tray) = self.native.tray.as_mut() {
            let before = tray.title();
            tray.set_appearance(&text, image);
            if before != text {
                eprintln!("[tray] title {text:?} ({mode})");
            }
            tray.set_menu(menu);
        }
    }
}

/// A cheap content hash for the tray image key.
fn fnv(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3))
}

/// The local Codex accounts for the tray (`state.codexAccounts`): one per
/// Codex limits row, labelled `email || name || Account N`; the live login
/// (`isCodexLiveAccount`) is the active one.
fn codex_menu_accounts(providers: &[tm_core::limits::model::LimitProvider]) -> Vec<(String, bool)> {
    let rows: Vec<&tm_core::limits::model::LimitProvider> =
        providers.iter().filter(|p| p.provider.trim().eq_ignore_ascii_case("codex")).collect();
    let live = rows.iter().position(|p| {
        p.status == tm_core::limits::model::LimitStatus::Ok && !p.source_detail.trim().eq_ignore_ascii_case("managed")
    });
    let mut seen = std::collections::HashSet::new();
    rows.iter()
        .enumerate()
        .filter(|(_, p)| {
            seen.insert(if p.account_key.is_empty() { p.account_email.clone() } else { p.account_key.clone() })
        })
        .map(|(i, p)| {
            let label = [&p.account_email, &p.account_name, &p.account_label]
                .into_iter()
                .map(|s| s.trim().to_string())
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    t_with("trayMenu.codexAccountFallback", &[("number", &(i + 1).to_string())]).to_string()
                });
            (label, Some(i) == live)
        })
        .collect()
}
