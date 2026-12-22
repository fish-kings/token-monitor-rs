//! The few window-server calls GPUI does not expose (macOS, objc2): display
//! work areas, the global cursor, the primary button, and moving / fading /
//! click-through on the dock's own windows. Coordinates are converted to the
//! Electron-style global space the geometry uses: DIPs, origin at the primary
//! display's top-left, y down. Other platforms get inert fallbacks.

use super::geometry::{Point, Rect};

/// One display (`screen.getAllDisplays()` entry).
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    /// `CGDirectDisplayID`, the same id Electron reports on macOS.
    pub id: String,
    pub bounds: Rect,
    pub work_area: Rect,
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{Display, Point, Rect};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSPoint, NSRect, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    fn screens() -> Vec<*mut AnyObject> {
        unsafe {
            let list: *mut AnyObject = msg_send![objc2::class!(NSScreen), screens];
            if list.is_null() {
                return Vec::new();
            }
            let count: usize = msg_send![list, count];
            (0..count).map(|i| msg_send![list, objectAtIndex: i]).collect()
        }
    }

    fn primary_height() -> f64 {
        screens()
            .first()
            .map(|s| unsafe {
                let frame: NSRect = msg_send![*s, frame];
                frame.size.height
            })
            .unwrap_or(0.0)
    }

    fn flip(r: NSRect, primary_h: f64) -> Rect {
        Rect::new(r.origin.x, primary_h - (r.origin.y + r.size.height), r.size.width, r.size.height)
    }

    pub fn displays() -> Vec<Display> {
        let primary_h = primary_height();
        screens()
            .into_iter()
            .map(|s| unsafe {
                let frame: NSRect = msg_send![s, frame];
                let visible: NSRect = msg_send![s, visibleFrame];
                let desc: *mut AnyObject = msg_send![s, deviceDescription];
                let key = NSString::from_str("NSScreenNumber");
                let number: *mut AnyObject =
                    if desc.is_null() { std::ptr::null_mut() } else { msg_send![desc, objectForKey: &*key] };
                let id: u32 = if number.is_null() { 0 } else { msg_send![number, unsignedIntValue] };
                Display { id: id.to_string(), bounds: flip(frame, primary_h), work_area: flip(visible, primary_h) }
            })
            .collect()
    }

    pub fn cursor() -> Point {
        let p: NSPoint = unsafe { msg_send![objc2::class!(NSEvent), mouseLocation] };
        Point { x: p.x, y: primary_height() - p.y }
    }

    pub fn primary_button_down() -> Option<bool> {
        let buttons: usize = unsafe { msg_send![objc2::class!(NSEvent), pressedMouseButtons] };
        Some(buttons & 1 == 1)
    }

    unsafe extern "C" {
        static _dispatch_main_q: std::ffi::c_void;
        fn dispatch_async_f(
            queue: *const std::ffi::c_void,
            context: *mut std::ffi::c_void,
            work: extern "C" fn(*mut std::ffi::c_void),
        );
    }

    extern "C" fn run_boxed(context: *mut std::ffi::c_void) {
        let f = unsafe { Box::from_raw(context as *mut Box<dyn FnOnce()>) };
        f();
    }

    /// Run `f` on the main queue's next turn, outside any GPUI borrow: a
    /// frame change re-enters GPUI's resize callback, which must not find
    /// the app already borrowed by the poll that moved the window.
    pub fn on_main_later(f: Box<dyn FnOnce()>) {
        let context = Box::into_raw(Box::new(f)) as *mut std::ffi::c_void;
        unsafe { dispatch_async_f(&raw const _dispatch_main_q, context, run_boxed) };
    }

    /// The `NSWindow` behind a GPUI window.
    #[derive(Clone)]
    pub struct NativeWindow(Retained<AnyObject>);

    impl NativeWindow {
        pub fn of(window: &gpui_kit::Window) -> Option<NativeWindow> {
            let handle = HasWindowHandle::window_handle(window).ok()?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
            unsafe {
                let view = appkit.ns_view.as_ptr() as *mut AnyObject;
                let win: *mut AnyObject = msg_send![view, window];
                Retained::retain(win).map(NativeWindow)
            }
        }

        pub fn set_frame(&self, rect: Rect) {
            let primary_h = primary_height();
            let frame = NSRect::new(
                NSPoint::new(rect.x, primary_h - rect.y - rect.height),
                objc2_foundation::NSSize::new(rect.width.max(1.0), rect.height.max(1.0)),
            );
            unsafe {
                let current: NSRect = msg_send![&*self.0, frame];
                if current != frame {
                    let _: () = msg_send![&*self.0, setFrame: frame, display: true];
                }
            }
        }

        pub fn set_alpha(&self, alpha: f64) {
            unsafe {
                let _: () = msg_send![&*self.0, setAlphaValue: alpha];
            }
        }

        pub fn set_ignores_mouse(&self, ignore: bool) {
            unsafe {
                let _: () = msg_send![&*self.0, setIgnoresMouseEvents: ignore];
            }
        }

        /// A borderless, shadowless surface that never activates the app and
        /// stays on every Space (upstream `keepStationaryAcrossSpaces`).
        pub fn prepare(&self) {
            unsafe {
                let _: () = msg_send![&*self.0, setHasShadow: false];
                let _: () = msg_send![&*self.0, setOpaque: false];
                // CanJoinAllSpaces | Stationary | FullScreenAuxiliary | IgnoresCycle
                let behavior: usize = 1 | (1 << 4) | (1 << 8) | (1 << 6);
                let _: () = msg_send![&*self.0, setCollectionBehavior: behavior];
                let _: () = msg_send![&*self.0, orderFrontRegardless];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{Display, Point, Rect};

    pub fn displays() -> Vec<Display> {
        Vec::new()
    }
    pub fn cursor() -> Point {
        Point::default()
    }
    pub fn primary_button_down() -> Option<bool> {
        None
    }
    pub fn on_main_later(f: Box<dyn FnOnce()>) {
        f();
    }
    #[derive(Clone)]
    pub struct NativeWindow;
    impl NativeWindow {
        pub fn of(_: &gpui_kit::Window) -> Option<NativeWindow> {
            None
        }
        pub fn set_frame(&self, _: Rect) {}
        pub fn set_alpha(&self, _: f64) {}
        pub fn set_ignores_mouse(&self, _: bool) {}
        pub fn prepare(&self) {}
    }
}

pub use imp::{NativeWindow, cursor, displays, on_main_later, primary_button_down};
