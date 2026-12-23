//! Main-window behaviour on the native window (upstream `windowBehavior.mts`
//! `WINDOW_BEHAVIOR_PROFILES`, `windowPresentation.mts` `applyWidgetProfile`,
//! `tray.js` `popoverBounds`, and the show / hide paths in `main.js`).

use gpui_kit::*;

/// `WINDOW_BEHAVIOR_PROFILES[mode]`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub always_on_top: bool,
    pub draggable: bool,
    pub resizable: bool,
    pub mouse_passthrough: bool,
}

pub fn profile(mode: &str) -> Profile {
    match mode {
        "normal" => Profile { always_on_top: false, draggable: true, resizable: true, mouse_passthrough: false },
        "desktop" => Profile { always_on_top: false, draggable: false, resizable: false, mouse_passthrough: false },
        _ => Profile { always_on_top: true, draggable: true, resizable: true, mouse_passthrough: false },
    }
}

/// `macActivationPolicyMode(settings, { mainWindowVisible })`
pub fn activation_accessory(w: &crate::settings::window::WindowSettings, main_window_visible: bool) -> bool {
    w.tray_mode || w.hide_app_icon || (w.show_tray_icon && !main_window_visible)
}

/// `mainWindowCloseAction(settings)`
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseAction {
    HidePopover,
    HideWindow,
    CloseWindow,
}

pub fn close_action(w: &crate::settings::window::WindowSettings) -> CloseAction {
    if w.tray_mode {
        CloseAction::HidePopover
    } else if w.show_tray_icon {
        CloseAction::HideWindow
    } else {
        CloseAction::CloseWindow
    }
}

/// `popoverBounds` (macOS): centred under the tray item, 4px below the menu
/// bar, kept 4px inside the work area. Rectangles are `(x, y, w, h)` in
/// top-left screen coordinates; returns the window's top-left origin.
pub fn popover_origin(tray: (f64, f64, f64, f64), work_area: (f64, f64, f64, f64), size: (f64, f64)) -> (f64, f64) {
    let (wx, wy, ww, wh) = work_area;
    let icon_x = tray.0 + tray.2 / 2.0;
    let on_tray = tray.2 > 0.0 && icon_x >= wx && icon_x < wx + ww;
    let x = (icon_x - size.0 / 2.0).round().min(wx + ww - size.0 - 4.0).max(wx + 4.0);
    let top = if on_tray { tray.1 + tray.3 } else { wy };
    let y = (top + 4.0).round().min(wy + wh - size.1 - 4.0).max(wy + 4.0);
    (x, y)
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::MainThreadMarker;
    use objc2::rc::Retained;
    use objc2_app_kit::{NSApplication, NSView, NSWindow, NSWindowStyleMask};
    use objc2_foundation::NSPoint;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::Profile;

    /// `NSNormalWindowLevel` / `NSFloatingWindowLevel`.
    const NORMAL_LEVEL: isize = 0;
    const FLOATING_LEVEL: isize = 3;

    pub fn ns_window(window: &gpui_kit::Window) -> Option<Retained<NSWindow>> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
        let view: &NSView = unsafe { appkit.ns_view.cast::<NSView>().as_ref() };
        view.window()
    }

    /// `applyWidgetProfile`: level, movable, resizable, mouse passthrough.
    pub fn apply_profile(window: &gpui_kit::Window, profile: Profile) {
        let Some(ns) = ns_window(window) else { return };
        ns.setLevel(if profile.always_on_top { FLOATING_LEVEL } else { NORMAL_LEVEL });
        ns.setMovable(profile.draggable);
        let mut mask = ns.styleMask();
        mask.set(NSWindowStyleMask::Resizable, profile.resizable);
        ns.setStyleMask(mask);
        ns.setIgnoresMouseEvents(profile.mouse_passthrough);
    }

    pub fn is_shown(window: &gpui_kit::Window) -> bool {
        ns_window(window).is_some_and(|ns| ns.isVisible())
    }

    pub fn is_minimized(window: &gpui_kit::Window) -> bool {
        ns_window(window).is_some_and(|ns| ns.isMiniaturized())
    }

    pub fn hide(window: &gpui_kit::Window) {
        if let Some(ns) = ns_window(window) {
            ns.orderOut(None);
        }
    }

    /// `focusExistingWindow` / `showPopover`: order front, deminiaturize and
    /// activate the app.
    pub fn show(window: &gpui_kit::Window) {
        let Some(ns) = ns_window(window) else { return };
        if ns.isMiniaturized() {
            ns.deminiaturize(None);
        }
        ns.makeKeyAndOrderFront(None);
        if let Some(mtm) = MainThreadMarker::new() {
            #[allow(deprecated)]
            NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
        }
    }

    /// `NSWindowCollectionBehavior` bits used by `applyMacSpaceBehavior`.
    const CAN_JOIN_ALL_SPACES: usize = 1 << 0;
    const MOVE_TO_ACTIVE_SPACE: usize = 1 << 1;
    const TRANSIENT: usize = 1 << 3;
    const FULL_SCREEN_AUXILIARY: usize = 1 << 8;

    /// `applyMacSpaceBehavior(trayMode)`: the tray popover is on every Space
    /// (full-screen ones too) and hidden in Mission Control; a normal window
    /// moves to the active Space when shown (applied last, as upstream).
    pub fn apply_space_behavior(window: &gpui_kit::Window, tray_mode: bool) {
        use objc2::msg_send;
        let Some(ns) = ns_window(window) else { return };
        unsafe {
            let mut behavior: usize = msg_send![&*ns, collectionBehavior];
            if tray_mode {
                behavior &= !MOVE_TO_ACTIVE_SPACE;
                behavior |= CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY | TRANSIENT;
            } else {
                behavior &= !(CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY | TRANSIENT);
                behavior |= MOVE_TO_ACTIVE_SPACE;
            }
            let _: () = msg_send![&*ns, setCollectionBehavior: behavior];
            let applied: usize = msg_send![&*ns, collectionBehavior];
            eprintln!(
                "[space] tray_mode={tray_mode} collectionBehavior={applied:#x} (all-spaces={} move-to-active={} transient={} fullscreen-aux={})",
                applied & CAN_JOIN_ALL_SPACES != 0,
                applied & MOVE_TO_ACTIVE_SPACE != 0,
                applied & TRANSIENT != 0,
                applied & FULL_SCREEN_AUXILIARY != 0
            );
        }
    }

    /// `powerMonitor.on('lock-screen' | 'unlock-screen')`: the distributed
    /// `com.apple.screenIsLocked` / `screenIsUnlocked` notifications (what
    /// Electron's power monitor observes). Sends `true` on lock.
    pub fn observe_screen_lock(tx: async_channel::Sender<bool>) {
        use block2::RcBlock;
        use objc2::msg_send;
        use objc2::runtime::AnyObject;
        use objc2_foundation::NSString;
        unsafe {
            let center: *mut AnyObject = msg_send![objc2::class!(NSDistributedNotificationCenter), defaultCenter];
            if center.is_null() {
                return;
            }
            // `TOKEN_MONITOR_RS_SCREEN_LOCK_PREFIX` swaps `com.apple` for a
            // private prefix so the path can be exercised without locking
            // the screen or telling every other app it was locked.
            let prefix = std::env::var("TOKEN_MONITOR_RS_SCREEN_LOCK_PREFIX").unwrap_or_else(|_| "com.apple".into());
            for (name, locked) in
                [(format!("{prefix}.screenIsLocked"), true), (format!("{prefix}.screenIsUnlocked"), false)]
            {
                let tx = tx.clone();
                let block = RcBlock::new(move |_note: *mut AnyObject| {
                    let _ = tx.try_send(locked);
                });
                let name = NSString::from_str(&name);
                let nil: *mut AnyObject = std::ptr::null_mut();
                let observer: *mut AnyObject =
                    msg_send![center, addObserverForName: &*name, object: nil, queue: nil, usingBlock: &*block];
                // The observer lives for the process.
                let _: *mut AnyObject = msg_send![observer, retain];
                std::mem::forget(block);
            }
        }
    }

    /// Place the window under the tray item (`popoverBounds`).
    pub fn position_popover(window: &gpui_kit::Window, tray_frame: objc2_foundation::NSRect) {
        let Some(ns) = ns_window(window) else { return };
        let Some(screen) =
            ns.screen().or_else(|| MainThreadMarker::new().and_then(objc2_app_kit::NSScreen::mainScreen))
        else {
            return;
        };
        // Cocoa's bottom-left coordinates flipped against the screen frame.
        let full = screen.frame();
        let flip = |y: f64, h: f64| full.origin.y + full.size.height - (y + h);
        let vf = screen.visibleFrame();
        let work = (vf.origin.x, flip(vf.origin.y, vf.size.height), vf.size.width, vf.size.height);
        let tray = (
            tray_frame.origin.x,
            flip(tray_frame.origin.y, tray_frame.size.height),
            tray_frame.size.width,
            tray_frame.size.height,
        );
        let frame = ns.frame();
        let (x, top) = super::popover_origin(tray, work, (frame.size.width, frame.size.height));
        let bottom = full.origin.y + full.size.height - top - frame.size.height;
        ns.setFrameOrigin(NSPoint::new(x, bottom));
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Profile;
    pub fn apply_profile(_: &gpui_kit::Window, _: Profile) {}
    pub fn is_shown(_: &gpui_kit::Window) -> bool {
        true
    }
    pub fn is_minimized(_: &gpui_kit::Window) -> bool {
        false
    }
    pub fn hide(window: &gpui_kit::Window) {
        window.minimize_window();
    }
    pub fn show(window: &gpui_kit::Window) {
        window.activate_window();
    }
    pub fn apply_space_behavior(_: &gpui_kit::Window, _: bool) {}
    /// Electron reports lock-screen on Windows too; unverified here.
    pub fn observe_screen_lock(_: async_channel::Sender<bool>) {}
}

pub use imp::*;

/// `restoredBounds(settings.windowBounds)` clamped to the window limits; the
/// origin is kept only when the rectangle is on a display.
pub fn restored_bounds(
    saved: Option<crate::settings::window::SavedBounds>,
    default: (f32, f32),
    min: (f32, f32),
    cx: &App,
) -> Bounds<Pixels> {
    let Some(saved) = saved else {
        return Bounds::centered(None, size(px(default.0), px(default.1)), cx);
    };
    let (w, h) = ((saved.width as f32).max(min.0), (saved.height as f32).max(min.1));
    let sz = size(px(w), px(h));
    if let (Some(x), Some(y)) = (saved.x, saved.y) {
        let rect = Bounds::new(point(px(x as f32), px(y as f32)), sz);
        let on_screen = cx.displays().iter().any(|d| d.bounds().intersects(&rect));
        if on_screen {
            return rect;
        }
    }
    Bounds::centered(None, sz, cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn profiles_and_actions() {
        assert!(profile("floating").always_on_top);
        assert!(!profile("desktop").draggable && !profile("desktop").resizable);
        let mut w = crate::settings::window::WindowSettings::default();
        assert_eq!(close_action(&w), CloseAction::HideWindow);
        assert!(!activation_accessory(&w, true));
        assert!(activation_accessory(&w, false));
        w.tray_mode = true;
        assert_eq!(close_action(&w), CloseAction::HidePopover);
        w.show_tray_icon = false;
        w.normalize();
        assert_eq!(close_action(&w), CloseAction::CloseWindow);
    }

    #[::core::prelude::v1::test]
    fn popover_hangs_under_the_icon() {
        // Tray icon at x=1000 (24 wide) in a 25px menu bar on a 1512-wide display.
        let origin = popover_origin((1000.0, 0.0, 24.0, 24.0), (0.0, 25.0, 1512.0, 900.0), (340.0, 650.0));
        assert_eq!(origin, (842.0, 29.0));
        // Near the right edge it is kept 4px inside.
        let origin = popover_origin((1490.0, 0.0, 20.0, 24.0), (0.0, 25.0, 1512.0, 900.0), (340.0, 650.0));
        assert_eq!(origin.0, 1512.0 - 340.0 - 4.0);
    }
}
