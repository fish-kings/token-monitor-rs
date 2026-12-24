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

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFRunLoopCommonModes: *const std::ffi::c_void;
        fn CFRunLoopGetMain() -> *mut std::ffi::c_void;
        fn CFRunLoopPerformBlock(
            run_loop: *mut std::ffi::c_void,
            mode: *const std::ffi::c_void,
            block: &block2::Block<dyn Fn()>,
        );
        fn CFRunLoopWakeUp(run_loop: *mut std::ffi::c_void);
    }

    /// Run `f` on the main run loop as soon as the current callout returns,
    /// outside any GPUI borrow: a frame change re-enters GPUI's resize
    /// callback, which must not find the app already borrowed by the poll
    /// or the frame that moved the window.
    ///
    /// A run-loop block, not the main dispatch queue: while a window
    /// animates, GPUI's display-link frames keep the run loop busy and the
    /// main queue was only drained after the motion settled, so the card's
    /// window held its old bounds (stale height and arrow position) for the
    /// whole spring. Blocks run on every run-loop pass, right after the
    /// frame that queued them, before Core Animation commits.
    pub fn on_main_later(f: Box<dyn FnOnce()>) {
        let slot = std::cell::Cell::new(Some(f));
        let block = block2::RcBlock::new(move || {
            if let Some(f) = slot.take() {
                f();
            }
        });
        unsafe {
            let main = CFRunLoopGetMain();
            CFRunLoopPerformBlock(main, kCFRunLoopCommonModes, &block);
            CFRunLoopWakeUp(main);
        }
    }

    /// `NSHapticFeedbackManager.defaultPerformer`
    /// `performFeedbackPattern:performanceTime:` (`macHaptics.js`).
    pub fn perform_haptic(pattern: isize, time: usize) {
        unsafe {
            let Some(class) = objc2::runtime::AnyClass::get(c"NSHapticFeedbackManager") else { return };
            let performer: *mut AnyObject = msg_send![class, defaultPerformer];
            if !performer.is_null() {
                let _: () = msg_send![performer, performFeedbackPattern: pattern, performanceTime: time];
            }
        }
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGSMainConnectionID() -> i32;
        fn CGSCopyManagedDisplaySpaces(connection: i32) -> *mut AnyObject;
        fn CGMainDisplayID() -> u32;
    }

    #[link(name = "ColorSync", kind = "framework")]
    unsafe extern "C" {
        fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *const std::ffi::c_void;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFUUIDCreateString(alloc: *const std::ffi::c_void, uuid: *const std::ffi::c_void) -> *mut AnyObject;
        fn CFRelease(value: *const std::ffi::c_void);
    }

    fn ns_string(value: *mut AnyObject) -> Option<String> {
        if value.is_null() {
            return None;
        }
        let utf8: *const std::ffi::c_char = unsafe { msg_send![value, UTF8String] };
        (!utf8.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(utf8) }.to_string_lossy().into_owned())
    }

    fn display_uuid(id: u32) -> Option<String> {
        unsafe {
            let uuid = CGDisplayCreateUUIDFromDisplayID(id);
            if uuid.is_null() {
                return None;
            }
            let text = CFUUIDCreateString(std::ptr::null(), uuid);
            let out = ns_string(text);
            if !text.is_null() {
                CFRelease(text as *const _);
            }
            CFRelease(uuid);
            out
        }
    }

    /// `fullScreenProbe.js` (macOS): whether the current Space on the display
    /// is a full-screen Space (type 4), read from WindowServer's managed
    /// display spaces. Best effort: anything missing reads as "not full screen".
    pub fn is_full_screen(display_id: &str) -> bool {
        let Ok(id) = display_id.parse::<u32>() else { return false };
        let wanted = display_uuid(id);
        unsafe {
            let list = CGSCopyManagedDisplaySpaces(CGSMainConnectionID());
            if list.is_null() {
                return false;
            }
            let key = |k: &str| NSString::from_str(k);
            let (display_key, current_key, type_key) = (key("Display Identifier"), key("Current Space"), key("type"));
            let count: usize = msg_send![list, count];
            let mut spaces: Vec<(Option<String>, i64)> = Vec::new();
            for i in 0..count {
                let entry: *mut AnyObject = msg_send![list, objectAtIndex: i];
                if entry.is_null() {
                    continue;
                }
                let display: *mut AnyObject = msg_send![entry, objectForKey: &*display_key];
                let mut name = ns_string(display);
                if name.as_deref() == Some("Main") {
                    name = display_uuid(CGMainDisplayID());
                }
                let current: *mut AnyObject = msg_send![entry, objectForKey: &*current_key];
                let kind: *mut AnyObject =
                    if current.is_null() { std::ptr::null_mut() } else { msg_send![current, objectForKey: &*type_key] };
                let kind: i64 = if kind.is_null() { -1 } else { msg_send![kind, longLongValue] };
                spaces.push((name, kind));
            }
            CFRelease(list as *const _);
            // `macCurrentSpaceIsFullScreen`: the display's entry, or the only
            // one ("Displays have separate Spaces" off).
            let entry = spaces
                .iter()
                .find(|(d, _)| d.is_some() && *d == wanted)
                .or_else(|| if spaces.len() == 1 { spaces.first() } else { None });
            entry.is_some_and(|(_, kind)| *kind == 4)
        }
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

        /// Run `f` inside one Core Animation transaction with implicit
        /// actions off: everything it changes (the window frame, the
        /// material's mask, a frame GPUI presents with the transaction)
        /// reaches the screen in the same commit.
        pub fn in_transaction(&self, f: impl FnOnce()) {
            unsafe {
                let _: () = msg_send![objc2::class!(CATransaction), begin];
                let _: () = msg_send![objc2::class!(CATransaction), setDisableActions: true];
            }
            f();
            unsafe {
                let _: () = msg_send![objc2::class!(CATransaction), commit];
            }
        }

        /// [`Self::set_frame`], then draw the GPUI view at once
        /// (`displayLayer:`, which GPUI presents with the transaction)
        /// instead of on the next display-link tick, so the new bounds
        /// never show the previous frame's content.
        pub fn set_frame_and_draw(&self, rect: Rect) {
            let layer = self.gpui_layer();
            unsafe {
                if !layer.is_null() {
                    let _: () = msg_send![layer, setNeedsDisplay];
                }
            }
            self.set_frame(rect);
            unsafe {
                if !layer.is_null() {
                    let _: () = msg_send![layer, displayIfNeeded];
                }
            }
        }

        /// The layer of GPUI's view (a subview of the content view).
        fn gpui_layer(&self) -> *mut AnyObject {
            unsafe {
                let content: *mut AnyObject = msg_send![&*self.0, contentView];
                if content.is_null() {
                    return std::ptr::null_mut();
                }
                let subviews: *mut AnyObject = msg_send![content, subviews];
                let count: usize = if subviews.is_null() { 0 } else { msg_send![subviews, count] };
                for i in 0..count {
                    let view: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                    let name = std::ffi::CStr::from_ptr(objc2::ffi::object_getClassName(view as *const _));
                    if name.to_bytes() == b"GPUIView" {
                        return msg_send![view, layer];
                    }
                }
                std::ptr::null_mut()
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

        /// Drop the titled style GPUI gives a `titlebar: None` window
        /// (`Titled | FullSizeContentView`): its theme frame draws the
        /// rounded window rim, a rectangular system shadow and a titlebar
        /// material over the whole bounds. Upstream's panels (`frame: false`,
        /// `roundedCorners: false`, `controller.js` `createSurface`) are
        /// borderless, so only the masked material and the shadow traced
        /// from its alpha show. Called before the first render, so the
        /// material is attached to the final frame view.
        pub fn make_borderless(&self) {
            unsafe {
                // Borderless | NonactivatingPanel | FullSizeContentView
                let mask: usize = (1 << 7) | (1 << 15);
                let current: usize = msg_send![&*self.0, styleMask];
                if current != mask {
                    let _: () = msg_send![&*self.0, setStyleMask: mask];
                }
            }
        }

        /// `win.setHasShadow(on)`
        pub fn set_has_shadow(&self, on: bool) {
            unsafe {
                let _: () = msg_send![&*self.0, setHasShadow: on];
            }
        }

        /// A non-activating surface that stays on every Space (upstream
        /// `keepStationaryAcrossSpaces`). The shadow is left to the
        /// material (`hasShadow: macMaterial`), which sets it on build.
        pub fn prepare(&self) {
            unsafe {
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
    pub fn perform_haptic(_: isize, _: usize) {}
    pub fn is_full_screen(_: &str) -> bool {
        false
    }
    #[derive(Clone)]
    pub struct NativeWindow;
    impl NativeWindow {
        pub fn of(_: &gpui_kit::Window) -> Option<NativeWindow> {
            None
        }
        pub fn set_frame(&self, _: Rect) {}
        pub fn in_transaction(&self, f: impl FnOnce()) {
            f();
        }
        pub fn set_frame_and_draw(&self, _: Rect) {}
        pub fn set_alpha(&self, _: f64) {}
        pub fn set_ignores_mouse(&self, _: bool) {}
        pub fn make_borderless(&self) {}
        pub fn set_has_shadow(&self, _: bool) {}
        pub fn prepare(&self) {}
    }
}

pub use imp::{NativeWindow, cursor, displays, is_full_screen, on_main_later, perform_haptic, primary_button_down};
