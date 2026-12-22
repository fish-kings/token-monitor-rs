mod app;
mod assets;
mod i18n;
mod settings;
mod settings_panel;
mod sync;
mod theme;
mod ui;
mod views;

use gpui_kit::*;

/// Upstream `DEFAULT_WINDOW` and `WINDOW_LIMITS` (src/electron/main.js).
const DEFAULT_WINDOW: (f32, f32) = (340.0, 650.0);
const MIN_WINDOW: (f32, f32) = (240.0, 140.0);

fn main() {
    gpui_kit::application().with_assets(assets::Assets).run(|cx| {
        gpui_kit::init(cx);
        let settings = settings::Settings::load();
        let bounds = Bounds::centered(None, size(px(DEFAULT_WINDOW.0), px(DEFAULT_WINDOW.1)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("Token Monitor".into()),
                appears_transparent: true,
                traffic_light_position: None,
            }),
            app_owns_titlebar_drag: true,
            window_background: WindowBackgroundAppearance::Blurred,
            window_min_size: Some(size(px(MIN_WINDOW.0), px(MIN_WINDOW.1))),
            app_id: Some("com.javis603.token-monitor".into()),
            ..Default::default()
        };
        gpui_kit::open_window(options, cx, move |window, cx| {
            // The widget draws its own title row and window buttons.
            window.set_native_titlebar_visibility(false);
            settings.appearance.install(window, cx);
            cx.new(|cx| app::TokenMonitor::new(settings, window, cx))
        })
        .detach_and_log_err(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}
