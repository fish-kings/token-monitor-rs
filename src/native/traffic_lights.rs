//! The main window's standard close / minimise / zoom buttons (macOS).
//!
//! A deliberate difference from upstream, whose frameless window draws its
//! own "−" and "×" (`.window-actions`): here the window keeps AppKit's own
//! buttons, always visible at the left of the title row, so hover glyphs, the
//! inactive state, the accent setting and VoiceOver come from the system.
//! GPUI holds the position across resizes, activation, appearance changes and
//! Spaces (`move_traffic_light`); [`sync`] repairs what it does not see
//! (style-mask changes) and sets which buttons are enabled. Windows and Linux
//! keep the drawn buttons, so everything here is inert there.

use gpui_kit::*;

/// The centre of the title row: the shell's 12px padding plus half of the
/// row's 30px.
const ROW_CENTER: f64 = 12. + 15.;
/// The close button's origin. Its disc sits 1px inside, which lines it up with
/// the shell's 14px padding.
const LEFT: f64 = 13.;
/// Between the zoom button and the title.
const TITLE_GAP: f64 = 9.;
/// The shell's horizontal padding, where the title would otherwise start.
const SHELL_PADDING: f64 = 14.;

/// Which buttons are enabled. Closing always is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Enabled {
    pub minimize: bool,
    pub zoom: bool,
}

impl Enabled {
    /// `maximizable: false` for the tray popover (main.js:6823); a window that
    /// cannot be resized (`desktop`) cannot be zoomed either. Upstream leaves
    /// both minimizable.
    pub fn for_settings(w: &crate::settings::window::WindowSettings) -> Self {
        let resizable = super::window_behavior::profile(&w.window_behavior).resizable;
        Self { minimize: true, zoom: !w.tray_mode && resizable }
    }
}

/// How far the title starts right of the shell's padding for buttons whose
/// right edge is `width` after [`LEFT`].
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn title_inset_for(width: f64) -> f32 {
    (LEFT + width + TITLE_GAP - SHELL_PADDING) as f32
}

/// The close button's distance from the window's top and left edges when the
/// buttons are `height` tall (GPUI's `traffic_light_position`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn position_for(height: f64) -> Point<Pixels> {
    point(px(LEFT as f32), px((ROW_CENTER - height / 2.) as f32))
}

#[cfg(target_os = "macos")]
mod imp {
    use gpui_kit::*;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSButton, NSView, NSWindow, NSWindowButton};
    use objc2_foundation::NSString;

    use super::Enabled;
    use crate::native::window_behavior::ns_window;

    struct Lights {
        window: Retained<NSWindow>,
        close: Retained<NSButton>,
        minimize: Retained<NSButton>,
        zoom: Retained<NSButton>,
    }

    impl Lights {
        fn of(window: &Window) -> Option<Self> {
            let window = ns_window(window)?;
            Some(Self {
                close: window.standardWindowButton(NSWindowButton::CloseButton)?,
                minimize: window.standardWindowButton(NSWindowButton::MiniaturizeButton)?,
                zoom: window.standardWindowButton(NSWindowButton::ZoomButton)?,
                window,
            })
        }

        /// The view GPUI resizes and hides (`titlebar_container`).
        fn container(&self) -> Option<Retained<NSView>> {
            unsafe { self.close.superview()?.superview() }
        }

        /// From the close button's left edge to the zoom button's right edge.
        fn width(&self) -> f64 {
            let step = self.minimize.frame().origin.x - self.close.frame().origin.x;
            2. * step + self.zoom.frame().size.width
        }

        /// Whether AppKit has moved the buttons from `at`.
        fn displaced(&self, at: Point<Pixels>, container: &NSView) -> bool {
            let off = |a: f64, b: f64| (a - b).abs() > 0.5;
            let (x, y) = (f64::from(at.x), f64::from(at.y));
            let (close, frame) = (self.close.frame(), container.frame());
            let height = close.size.height + 2. * y;
            off(close.origin.x, x)
                || [&self.close, &self.minimize, &self.zoom].iter().any(|b| off(b.frame().origin.y, y))
                || off(frame.size.height, height)
                || off(frame.origin.y + height, self.window.frame().size.height)
        }
    }

    pub fn initial_position() -> Option<Point<Pixels>> {
        Some(super::position_for(16.))
    }

    pub fn title_inset(window: &Window) -> f32 {
        Lights::of(window).map_or(0., |lights| super::title_inset_for(lights.width()))
    }

    pub fn sync(window: &Window, dark: bool, enabled: Enabled) {
        let Some(lights) = Lights::of(window) else { return };
        let Some(container) = lights.container() else { return };
        for (button, on) in [(&lights.minimize, enabled.minimize), (&lights.zoom, enabled.zoom)] {
            if button.isEnabled() != on {
                button.setEnabled(on);
            }
        }
        // The greys of an inactive window follow the app's theme, which can
        // differ from the system's.
        unsafe {
            let wanted = NSString::from_str(if dark { "NSAppearanceNameDarkAqua" } else { "NSAppearanceNameAqua" });
            let current: *mut AnyObject = msg_send![&*container, appearance];
            let same = !current.is_null() && {
                let name: *mut NSString = msg_send![current, name];
                name.as_ref().is_some_and(|name| name.isEqualToString(&wanted))
            };
            if !same {
                let appearance: *mut AnyObject = msg_send![objc2::class!(NSAppearance), appearanceNamed: &*wanted];
                let _: () = msg_send![&*container, setAppearance: appearance];
            }
        }
        let position = super::position_for(lights.close.frame().size.height);
        if !window.is_fullscreen() && lights.displaced(position, &container) {
            window.set_traffic_light_position(position);
        }
    }

    pub fn set_shown(window: &Window, shown: bool) {
        window.set_native_titlebar_visibility(shown);
    }

    /// GPUI's double-click obeys the system preference but always zooms; a
    /// window that may not zoom only keeps the "Minimise" choice.
    pub fn titlebar_double_click(window: &Window, enabled: Enabled) {
        if enabled.zoom {
            window.titlebar_double_click();
            return;
        }
        let action: *mut NSString = unsafe {
            let defaults: *mut AnyObject = msg_send![objc2::class!(NSUserDefaults), standardUserDefaults];
            msg_send![defaults, stringForKey: &*NSString::from_str("AppleActionOnDoubleClick")]
        };
        if unsafe { action.as_ref() }.is_some_and(|a| a.to_string() == "Minimize") {
            window.minimize_window();
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use gpui_kit::*;

    use super::Enabled;

    pub fn initial_position() -> Option<Point<Pixels>> {
        None
    }
    pub fn title_inset(_: &Window) -> f32 {
        0.
    }
    pub fn sync(_: &Window, _: bool, _: Enabled) {}
    pub fn set_shown(_: &Window, _: bool) {}
    pub fn titlebar_double_click(window: &Window, _: Enabled) {
        window.titlebar_double_click();
    }
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn buttons_are_centred_and_leave_room() {
        // 14x16 buttons 20px apart (macOS 15).
        let at = position_for(16.);
        assert_eq!((f32::from(at.x), f32::from(at.y)), (13., 19.));
        assert_eq!(f32::from(at.y) + 8., 27.);
        assert_eq!(title_inset_for(54.), 62.);
    }

    #[::core::prelude::v1::test]
    fn only_a_resizable_normal_window_zooms() {
        let mut w =
            crate::settings::window::WindowSettings { window_behavior: "floating".into(), ..Default::default() };
        assert_eq!(Enabled::for_settings(&w), Enabled { minimize: true, zoom: true });
        w.window_behavior = "desktop".into();
        assert!(!Enabled::for_settings(&w).zoom);
        w.window_behavior = "normal".into();
        w.tray_mode = true;
        assert_eq!(Enabled::for_settings(&w), Enabled { minimize: true, zoom: false });
    }
}
