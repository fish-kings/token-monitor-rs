//! Window-server calls for the bubble and the main window it replaces
//! (macOS, objc2), in the y-down global DIP space of
//! [`crate::edge_dock::native`]. Other platforms get inert fallbacks.

use super::geometry::Rect;
pub use crate::edge_dock::native::{Display, cursor, displays, on_main_later};

/// `screen.getDisplayMatching(bounds)`: the display with the largest overlap,
/// else the nearest one.
pub fn display_matching(bounds: &Rect, displays: &[Display]) -> Option<Display> {
    let overlap = |d: &Display| {
        let b = &d.bounds;
        let w = (bounds.x + bounds.width.max(1.0)).min(b.right()) - bounds.x.max(b.x);
        let h = (bounds.y + bounds.height.max(1.0)).min(b.bottom()) - bounds.y.max(b.y);
        w.max(0.0) * h.max(0.0)
    };
    let distance = |d: &Display| {
        let (cx, cy) = (bounds.x + bounds.width / 2.0, bounds.y + bounds.height / 2.0);
        let b = &d.bounds;
        let dx = (b.x - cx).max(cx - b.right()).max(0.0);
        let dy = (b.y - cy).max(cy - b.bottom()).max(0.0);
        dx * dx + dy * dy
    };
    let best = displays.iter().max_by(|a, b| overlap(a).total_cmp(&overlap(b)))?;
    if overlap(best) > 0.0 {
        return Some(best.clone());
    }
    displays.iter().min_by(|a, b| distance(a).total_cmp(&distance(b))).cloned()
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Rect;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2_foundation::{NSPoint, NSRect, NSSize};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    fn primary_height() -> f64 {
        unsafe {
            let list: *mut AnyObject = msg_send![objc2::class!(NSScreen), screens];
            if list.is_null() {
                return 0.0;
            }
            let count: usize = msg_send![list, count];
            if count == 0 {
                return 0.0;
            }
            let first: *mut AnyObject = msg_send![list, objectAtIndex: 0usize];
            let frame: NSRect = msg_send![first, frame];
            frame.size.height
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

        pub fn frame(&self) -> Rect {
            let f: NSRect = unsafe { msg_send![&*self.0, frame] };
            Rect::new(f.origin.x, primary_height() - (f.origin.y + f.size.height), f.size.width, f.size.height)
        }

        pub fn set_frame(&self, rect: Rect) {
            let frame = NSRect::new(
                NSPoint::new(rect.x, primary_height() - rect.y - rect.height),
                NSSize::new(rect.width.max(1.0), rect.height.max(1.0)),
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

        pub fn is_visible(&self) -> bool {
            unsafe { msg_send![&*self.0, isVisible] }
        }

        pub fn is_key(&self) -> bool {
            unsafe { msg_send![&*self.0, isKeyWindow] }
        }

        pub fn order_out(&self) {
            unsafe {
                let _: () = msg_send![&*self.0, orderOut: std::ptr::null_mut::<AnyObject>()];
            }
        }

        /// Shown without activating the app (`showInactive`).
        pub fn order_front_inactive(&self) {
            unsafe {
                let _: () = msg_send![&*self.0, orderFrontRegardless];
            }
        }

        /// The bubble's chrome: the window level of its window behaviour,
        /// every Space, no shadow, and the 17px radius
        /// (`--floating-bubble-radius`) clipping the native blur too.
        pub fn prepare_bubble(&self, floating: bool, radius: f64) {
            unsafe {
                let level: isize = if floating { 3 } else { 0 };
                let _: () = msg_send![&*self.0, setLevel: level];
                let _: () = msg_send![&*self.0, setHasShadow: false];
                let _: () = msg_send![&*self.0, setOpaque: false];
                // CanJoinAllSpaces | FullScreenAuxiliary | IgnoresCycle
                let behavior: usize = 1 | (1 << 8) | (1 << 6);
                let _: () = msg_send![&*self.0, setCollectionBehavior: behavior];
                let view: *mut AnyObject = msg_send![&*self.0, contentView];
                if !view.is_null() {
                    let _: () = msg_send![view, setWantsLayer: true];
                    let layer: *mut AnyObject = msg_send![view, layer];
                    if !layer.is_null() {
                        let _: () = msg_send![layer, setCornerRadius: radius];
                        let _: () = msg_send![layer, setMasksToBounds: true];
                    }
                }
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::Rect;

    #[derive(Clone)]
    pub struct NativeWindow;
    impl NativeWindow {
        pub fn of(_: &gpui_kit::Window) -> Option<NativeWindow> {
            None
        }
        pub fn frame(&self) -> Rect {
            Rect::default()
        }
        pub fn set_frame(&self, _: Rect) {}
        pub fn set_alpha(&self, _: f64) {}
        pub fn is_visible(&self) -> bool {
            true
        }
        pub fn is_key(&self) -> bool {
            false
        }
        pub fn order_out(&self) {}
        pub fn order_front_inactive(&self) {}
        pub fn prepare_bubble(&self, _: bool, _: f64) {}
    }
}

pub use imp::NativeWindow;

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn matching_display_prefers_overlap_then_distance() {
        let a = Display { id: "1".into(), bounds: Rect::new(0.0, 0.0, 1440.0, 900.0), work_area: Rect::default() };
        let b = Display { id: "2".into(), bounds: Rect::new(1440.0, 0.0, 1920.0, 1080.0), work_area: Rect::default() };
        let list = vec![a, b];
        assert_eq!(display_matching(&Rect::new(1400.0, 10.0, 340.0, 650.0), &list).unwrap().id, "2");
        assert_eq!(display_matching(&Rect::new(-500.0, 10.0, 34.0, 34.0), &list).unwrap().id, "1");
    }
}
