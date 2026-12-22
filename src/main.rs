mod app;
mod assets;
mod edge_dock;
mod floating_bubble;
mod i18n;
mod mac_widget;
mod native;
mod notch;
mod settings;
mod settings_panel;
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
    gpui_kit::application().with_assets(assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        let settings = settings::Settings::load();
        // `restoredBounds(settings.windowBounds)`; the driver keeps the default.
        let saved = if native::driver_session() { None } else { settings.window.window_bounds };
        let bounds = native::window_behavior::restored_bounds(saved, DEFAULT_WINDOW, MIN_WINDOW, cx);
        // A tray-only popover starts hidden (`enterTrayMode`).
        let show = !(settings.window.tray_mode && !native::driver_session());
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Token Monitor".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            app_owns_titlebar_drag: true,
            window_background: WindowBackgroundAppearance::Transparent,
            window_min_size: Some(size(px(MIN_WINDOW.0), px(MIN_WINDOW.1))),
            app_id: Some("com.javis603.token-monitor".into()),
            show,
            focus: show,
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            // The widget draws its own title row and window buttons.
            window.set_native_titlebar_visibility(false);
            settings.appearance.install(window, cx);
            let monitor = cx.new(|cx| app::TokenMonitor::new(settings, window, cx));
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
}
