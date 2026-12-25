mod app;
mod assets;
mod dashboard;
mod diagnostics;
mod discord_rpc;
mod edge_dock;
mod export;
mod floating_bubble;
mod i18n;
mod ip_check;
mod live_rate;
mod mac_widget;
mod native;
mod notch;
mod onboarding;
mod service_status;
mod settings;
mod settings_panel;
mod shell;
mod subscriptions;
mod sync;
mod theme;
mod ui;
mod updater;
mod views;

use gpui_kit::*;

/// Upstream `DEFAULT_WINDOW` and `WINDOW_LIMITS` (src/electron/main.js).
const DEFAULT_WINDOW: (f32, f32) = (340.0, 650.0);
const MIN_WINDOW: (f32, f32) = (240.0, 140.0);

fn main() {
    // `requestSingleInstanceLock()`: a second launch focuses the first.
    let instance = settings::shared_data_dir().map(|dir| native::single_instance::acquire(&dir));
    let (focus_rx, instance_guard) = match instance {
        Some(native::single_instance::Instance::Primary { focus, _guard }) => (Some(focus), Some(_guard)),
        Some(native::single_instance::Instance::Secondary) => {
            eprintln!("[single-instance] already running; focusing the existing window");
            return;
        }
        None => (None, None),
    };
    gpui_kit::application().with_assets(assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        // `shouldShowFirstLaunchOnboarding`, read before the load writes anything.
        let onboarding_inputs = onboarding::gate_inputs();
        let mut settings = settings::Settings::load();
        // `claimCollector('widget')`: never collect alongside a `tm` Agent.
        if !native::driver_session() {
            i18n::set_language(&settings.language);
            if let Err(message) = native::scanner::claim_collector() {
                COLLECTOR_BUSY.store(true, std::sync::atomic::Ordering::SeqCst);
                native::scanner::show_busy_and_quit(message, cx);
                return;
            }
        }
        let onboarding_mode = onboarding::decide(&mut settings, &onboarding_inputs);
        // `onboardingDeferredInitialReveal`: a first launch shows the main
        // window only after onboarding.
        let defer_main = onboarding_mode == Some(onboarding::state::Mode::FirstLaunch);
        // `restoredBounds(settings.windowBounds)`; the driver keeps the default.
        let saved = if native::driver_session() { None } else { settings.window.window_bounds };
        let bounds = native::window_behavior::restored_bounds(saved, DEFAULT_WINDOW, MIN_WINDOW, cx);
        // A tray-only popover starts hidden (`enterTrayMode`).
        let show = !(settings.window.tray_mode && !native::driver_session()) && !defer_main;
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Token Monitor".into()),
                appears_transparent: true,
                traffic_light_position: native::traffic_lights::initial_position(),
            }),
            app_owns_titlebar_drag: true,
            window_background: WindowBackgroundAppearance::Transparent,
            window_min_size: Some(size(px(MIN_WINDOW.0), px(MIN_WINDOW.1))),
            app_id: Some("com.llmeiflower.token-monitor-rs".into()),
            show,
            focus: show,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            // The widget draws its own title row; macOS keeps the native
            // buttons in it (`native::traffic_lights`).
            #[cfg(not(target_os = "macos"))]
            window.set_native_titlebar_visibility(false);
            settings.appearance.install(window, cx);
            let monitor = cx.new(|cx| app::TokenMonitor::new(settings, window, cx));
            // The red button is the "×": hide or close, as the settings say.
            #[cfg(target_os = "macos")]
            {
                let main = monitor.downgrade();
                window.on_window_should_close(cx, move |window, cx| {
                    main.update(cx, |this, cx| this.native_close_requested(window, cx)).unwrap_or(true)
                });
            }
            // `restoreMaximized` on the first reveal (main.js:6957–6960, 7038).
            if show {
                monitor.read(cx).restore_window_maximized(window);
            }
            if let Some(mode) = onboarding_mode {
                let (source, main) = (monitor.clone(), window.window_handle());
                cx.defer(move |cx| onboarding::open(source, main, mode, cx));
            }
            if let Some(focus) = focus_rx {
                monitor.update(cx, |this, cx| this.listen_second_instance(focus, window, cx));
            }
            // `attachNativeMaterialVisibility`: re-sync on show / hide / focus.
            monitor.update(cx, |_, cx| {
                cx.observe_window_activation(window, |_, window, _| {
                    settings::appearance::AppearanceSettings::sync_current_material(window)
                })
                .detach()
            });
            // M7b: the edge dock follows the app's settings and data.
            let dock_source = monitor.clone();
            cx.defer(move |cx| edge_dock::install(&dock_source, cx));
            // M7c: the notch panel follows the same settings and data.
            let notch_source = monitor.clone();
            cx.defer(move |cx| notch::install(&notch_source, cx));
            // M7d: the floating bubble collapses this window into a pill.
            floating_bubble::install(&monitor, window, cx);
            settings::appearance::extra::install_zoom_shortcuts(&monitor, window, cx);
            dashboard::install_escape(&monitor, window, cx);
            // M7d: the macOS Widget snapshot (inert without an rs App Group).
            let widget_source = monitor.clone();
            cx.defer(move |cx| mac_widget::install(&widget_source, cx));
            // M7d: update checks against this rewrite's own releases.
            let update_source = monitor.clone();
            cx.defer(move |cx| updater::install(&update_source, cx));
            monitor
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        if show {
            cx.activate(true);
        }
    });
    drop(instance_guard);
    if COLLECTOR_BUSY.load(std::sync::atomic::Ordering::SeqCst) {
        std::process::exit(1);
    }
}

/// The collector lock was held by another process (`app.exit(1)`).
static COLLECTOR_BUSY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
