//! Public AppKit screen geometry (upstream `notch/screen.js`
//! `readMacNotchScreens`): each `NSScreen`'s frame, `safeAreaInsets.top` and
//! `auxiliaryTopLeftArea` / `auxiliaryTopRightArea`, plus the display list in
//! the Electron-style global space (`screen.getAllDisplays()`).

use super::geometry::{NativeScreen, NotchDisplay};

/// `readMacNotchScreens()` result plus the displays it was read with.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Screens {
    pub displays: Vec<NotchDisplay>,
    pub native: Vec<NativeScreen>,
    /// `NSScreen.mainScreen`'s display id.
    pub main_display_id: Option<String>,
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::encode::{Encode, Encoding};
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{msg_send, sel};
    use objc2_foundation::{NSRect, NSString};

    use super::Screens;
    use crate::edge_dock::geometry::Rect;
    use crate::notch::geometry::{NativeScreen, NotchDisplay, NsRect};

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct EdgeInsets {
        top: f64,
        left: f64,
        bottom: f64,
        right: f64,
    }

    // SAFETY: matches `NSEdgeInsets` (four CGFloat fields, 64-bit).
    unsafe impl Encode for EdgeInsets {
        const ENCODING: Encoding = Encoding::Struct("NSEdgeInsets", &[f64::ENCODING; 4]);
    }

    fn ns(r: NSRect) -> NsRect {
        NsRect { x: r.origin.x, y: r.origin.y, width: r.size.width, height: r.size.height }
    }

    fn display_id(screen: *mut AnyObject) -> Option<String> {
        if screen.is_null() {
            return None;
        }
        unsafe {
            let desc: *mut AnyObject = msg_send![screen, deviceDescription];
            if desc.is_null() {
                return None;
            }
            let key = NSString::from_str("NSScreenNumber");
            let number: *mut AnyObject = msg_send![desc, objectForKey: &*key];
            if number.is_null() {
                return None;
            }
            let id: u32 = msg_send![number, unsignedIntValue];
            Some(id.to_string())
        }
    }

    fn responds(screen: *mut AnyObject, selector: objc2::runtime::Sel) -> bool {
        let ok: Bool = unsafe { msg_send![screen, respondsToSelector: selector] };
        ok.as_bool()
    }

    pub fn read() -> Screens {
        let mut out = Screens::default();
        unsafe {
            let list: *mut AnyObject = msg_send![objc2::class!(NSScreen), screens];
            if list.is_null() {
                return out;
            }
            let count: usize = msg_send![list, count];
            let mut primary_h = 0.0;
            for i in 0..count {
                let s: *mut AnyObject = msg_send![list, objectAtIndex: i];
                if s.is_null() {
                    continue;
                }
                let frame: NSRect = msg_send![s, frame];
                let visible: NSRect = msg_send![s, visibleFrame];
                let scale: f64 = msg_send![s, backingScaleFactor];
                if i == 0 {
                    primary_h = frame.size.height;
                }
                let flip = |r: NSRect| {
                    Rect::new(r.origin.x, primary_h - (r.origin.y + r.size.height), r.size.width, r.size.height)
                };
                let id = display_id(s).unwrap_or_default();
                let supported = responds(s, sel!(safeAreaInsets))
                    && responds(s, sel!(auxiliaryTopLeftArea))
                    && responds(s, sel!(auxiliaryTopRightArea));
                let (safe_top, left, right) = if supported {
                    let insets: EdgeInsets = msg_send![s, safeAreaInsets];
                    let left: NSRect = msg_send![s, auxiliaryTopLeftArea];
                    let right: NSRect = msg_send![s, auxiliaryTopRightArea];
                    (insets.top, Some(ns(left)), Some(ns(right)))
                } else {
                    (0.0, None, None)
                };
                out.displays.push(NotchDisplay {
                    id: id.clone(),
                    bounds: flip(frame),
                    work_area: Some(flip(visible)),
                    scale_factor: scale,
                });
                out.native.push(NativeScreen { display_id: id, frame: ns(frame), safe_top, left, right });
            }
            let main: *mut AnyObject = msg_send![objc2::class!(NSScreen), mainScreen];
            out.main_display_id = display_id(main);
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod win {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    /// Drop the titled style GPUI gives frameless windows: AppKit keeps a
    /// titled window below the menu bar, while the shell must sit on the
    /// camera housing (Electron's `frame: false` panel is borderless).
    pub fn make_borderless(window: &gpui_kit::Window) {
        let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return };
        unsafe {
            let view = appkit.ns_view.as_ptr() as *mut AnyObject;
            let win: *mut AnyObject = msg_send![view, window];
            if win.is_null() {
                return;
            }
            // Borderless | NonactivatingPanel | FullSizeContentView
            let mask: usize = (1 << 7) | (1 << 15);
            let _: () = msg_send![win, setStyleMask: mask];
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Screens;
    pub fn read() -> Screens {
        Screens::default()
    }
}

#[cfg(not(target_os = "macos"))]
mod win {
    pub fn make_borderless(_: &gpui_kit::Window) {}
}

pub use win::make_borderless;

/// Read the screens. Camera geometry only changes with the display
/// configuration; the caller decides how often to re-read.
pub fn read_screens() -> Screens {
    imp::read()
}
