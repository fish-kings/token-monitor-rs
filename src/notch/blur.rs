//! The progressive blur behind the open panel (upstream `notch/blur.js`,
//! `notch/macProgressiveBlur.js` and the controller's `paintBlur`): a
//! click-through material window under the shell whose mask is opaque under
//! the panel and fades out over `feather` points around it, so the desktop
//! softens toward the panel instead of ending at a hard edge. The material's
//! backdrop swaps its filters for Core Animation's variable blur (private
//! `CABackdropLayer` / `CAFilter`); anything missing drops the blur rather
//! than showing a tinted rectangle.

use crate::edge_dock::geometry::Rect;

/// `NOTCH_BLUR_RADIUS`: peak radius beside the panel.
pub const NOTCH_BLUR_RADIUS: f64 = 1.0;
/// Give up after this many failed mask attempts (`blurAttempts > 30`).
pub const MAX_ATTEMPTS: u32 = 30;

/// `NOTCH_BLUR_ALPHA`: the visible fade reaches full strength halfway out.
pub fn alpha_curve(value: f64) -> f64 {
    (value * 2.0).min(1.0)
}

/// `NOTCH_BLUR_STRENGTH`
pub fn strength_curve(value: f64) -> f64 {
    value
}

/// `notchBlurMask`: a grey bitmap (every channel equal) in device pixels.
/// Alpha is 1 inside the panel rectangle (rounded at its lower corners) and
/// eases to 0 `feather` points outside it; the top edge is open.
pub fn blur_mask(
    width: f64,
    height: f64,
    panel: Rect,
    radius: f64,
    feather: f64,
    scale: f64,
    curve: fn(f64) -> f64,
) -> (Vec<u8>, u32, u32) {
    let pw = ((width * scale).round() as u32).max(1);
    let ph = ((height * scale).round() as u32).max(1);
    let mut buffer = vec![0u8; (pw * ph * 4) as usize];
    let r = radius.min(panel.width / 2.0).min(panel.height).max(0.0);
    let (left, right, bottom) = (panel.x, panel.x + panel.width, panel.y + panel.height);
    for py in 0..ph {
        let y = (f64::from(py) + 0.5) / scale;
        for px in 0..pw {
            let x = (f64::from(px) + 0.5) / scale;
            let dx = (left + r - x).max(0.0).max(x - (right - r));
            let dy = (y - (bottom - r)).max(0.0);
            let distance =
                if dy > 0.0 && dx > 0.0 { dx.hypot(dy) - r } else { (left - x).max(x - right).max(y - bottom) };
            let t = (distance / feather).clamp(0.0, 1.0);
            let alpha = if distance <= 0.0 { 1.0 } else { 1.0 - t * t * (3.0 - 2.0 * t) };
            let value = (curve(alpha).clamp(0.0, 1.0) * 255.0).round() as u8;
            let offset = ((py * pw + px) * 4) as usize;
            buffer[offset..offset + 4].fill(value);
        }
    }
    (buffer, pw, ph)
}

/// A grey bitmap as PNG (equal channels are already premultiplied).
pub fn mask_png(buffer: Vec<u8>, width: u32, height: u32) -> Option<Vec<u8>> {
    let size = tiny_skia::IntSize::from_wh(width, height)?;
    tiny_skia::Pixmap::from_vec(buffer, size)?.encode_png().ok()
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};

    use crate::edge_dock::geometry::Rect;

    /// `CGImageRef` (opaque).
    #[repr(C)]
    struct CGImage {
        _private: [u8; 0],
    }

    // SAFETY: an opaque Core Graphics struct, referenced by pointer only.
    unsafe impl objc2::encode::RefEncode for CGImage {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGImage", &[]));
    }

    fn primary_height() -> f64 {
        unsafe {
            let screens: *mut AnyObject = msg_send![objc2::class!(NSScreen), screens];
            if screens.is_null() {
                return 0.0;
            }
            let count: usize = msg_send![screens, count];
            if count == 0 {
                return 0.0;
            }
            let first: *mut AnyObject = msg_send![screens, objectAtIndex: 0usize];
            let frame: NSRect = msg_send![first, frame];
            frame.size.height
        }
    }

    fn ns_rect(rect: Rect) -> NSRect {
        NSRect::new(
            NSPoint::new(rect.x, primary_height() - rect.y - rect.height),
            NSSize::new(rect.width.max(1.0), rect.height.max(1.0)),
        )
    }

    /// The notch shell's `NSWindow`, for ordering it above its blur.
    #[derive(Clone)]
    pub struct ShellWindow(Retained<AnyObject>);

    impl ShellWindow {
        pub fn of(window: &gpui_kit::Window) -> Option<ShellWindow> {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            let handle = HasWindowHandle::window_handle(window).ok()?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
            unsafe {
                let view = appkit.ns_view.as_ptr() as *mut AnyObject;
                let win: *mut AnyObject = msg_send![view, window];
                Retained::retain(win).map(ShellWindow)
            }
        }

        /// `moveAbove(blur)`: `orderWindow:NSWindowAbove relativeTo:`.
        pub fn order_above(&self, number: isize) {
            unsafe {
                let _: () = msg_send![&*self.0, orderWindow: 1isize, relativeTo: number];
            }
        }
    }

    /// `NSWorkspace.accessibilityDisplayShouldReduceTransparency`
    /// (`blurAvailable`).
    pub fn reduce_transparency() -> bool {
        unsafe {
            let ws: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return false;
            }
            let on: Bool = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
            on.as_bool()
        }
    }

    /// The blur window (`ensureBlur`): a borderless, non-activating,
    /// click-through panel whose content is an `NSVisualEffectView`.
    pub struct BlurWindow {
        window: Retained<AnyObject>,
        effect: Retained<AnyObject>,
    }

    fn responds(target: *mut AnyObject, name: &str) -> bool {
        if target.is_null() {
            return false;
        }
        let sel = objc2::runtime::Sel::register(&std::ffi::CString::new(name).unwrap_or_default());
        let ok: Bool = unsafe { msg_send![target, respondsToSelector: sel] };
        ok.as_bool()
    }

    fn image(png: &[u8], width: f64, height: f64) -> Option<Retained<AnyObject>> {
        unsafe {
            let data: *mut AnyObject = msg_send![objc2::class!(NSData), dataWithBytes: png.as_ptr() as *const std::ffi::c_void, length: png.len()];
            if data.is_null() {
                return None;
            }
            let alloc: *mut AnyObject = msg_send![objc2::class!(NSImage), alloc];
            let img: *mut AnyObject = msg_send![alloc, initWithData: data];
            let img = Retained::from_raw(img)?;
            let _: () = msg_send![&*img, setSize: NSSize::new(width, height)];
            Some(img)
        }
    }

    impl BlurWindow {
        pub fn new() -> Option<BlurWindow> {
            unsafe {
                let alloc: *mut AnyObject = msg_send![objc2::class!(NSPanel), alloc];
                let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(100.0, 40.0));
                // Borderless | NonactivatingPanel; NSBackingStoreBuffered
                let style: usize = 1 << 7;
                let window: *mut AnyObject =
                    msg_send![alloc, initWithContentRect: rect, styleMask: style, backing: 2usize, defer: false];
                let window = Retained::from_raw(window)?;
                let _: () = msg_send![&*window, setReleasedWhenClosed: false];
                let _: () = msg_send![&*window, setOpaque: false];
                let clear: *mut AnyObject = msg_send![objc2::class!(NSColor), clearColor];
                let _: () = msg_send![&*window, setBackgroundColor: clear];
                let _: () = msg_send![&*window, setHasShadow: false];
                let _: () = msg_send![&*window, setIgnoresMouseEvents: true];
                // `setAlwaysOnTop(true, 'status')` + all Spaces, stationary.
                let _: () = msg_send![&*window, setLevel: 25isize];
                let behavior: usize = 1 | (1 << 4) | (1 << 8) | (1 << 6);
                let _: () = msg_send![&*window, setCollectionBehavior: behavior];
                let _: () = msg_send![&*window, setAlphaValue: 0.0f64];
                let effect_alloc: *mut AnyObject = msg_send![objc2::class!(NSVisualEffectView), alloc];
                let effect: *mut AnyObject = msg_send![effect_alloc, initWithFrame: rect];
                let effect = Retained::from_raw(effect)?;
                // `vibrancy: 'hud'`, `visualEffectState: 'active'`, behind window.
                let _: () = msg_send![&*effect, setMaterial: 13isize];
                let _: () = msg_send![&*effect, setState: 1isize];
                let _: () = msg_send![&*effect, setBlendingMode: 0isize];
                let _: () = msg_send![&*effect, setWantsLayer: true];
                let _: () = msg_send![&*window, setContentView: &*effect];
                Some(BlurWindow { window, effect })
            }
        }

        pub fn set_frame(&self, rect: Rect) {
            unsafe {
                let _: () = msg_send![&*self.window, setFrame: ns_rect(rect), display: true];
            }
        }

        pub fn set_alpha(&self, alpha: f64) {
            unsafe {
                let _: () = msg_send![&*self.window, setAlphaValue: alpha];
            }
        }

        pub fn visible(&self) -> bool {
            let on: Bool = unsafe { msg_send![&*self.window, isVisible] };
            on.as_bool()
        }

        /// `showInactive()`, then keep the panel shell above its blur (the
        /// shell is a GPUI window: reorder it on the main queue's next turn).
        pub fn show_below(&self, shell: Option<&ShellWindow>) {
            unsafe {
                let _: () = msg_send![&*self.window, orderFrontRegardless];
            }
            if let Some(shell) = shell.cloned() {
                let number: isize = unsafe { msg_send![&*self.window, windowNumber] };
                crate::edge_dock::native::on_main_later(Box::new(move || shell.order_above(number)));
            }
        }

        pub fn hide(&self) {
            unsafe {
                let _: () = msg_send![&*self.window, orderOut: std::ptr::null::<AnyObject>()];
            }
        }

        /// `applyProgressiveBlur`: variable blur through `blur_png` (sampled
        /// per point), faded by `alpha_png` (device scale).
        pub fn apply_mask(&self, alpha_png: &[u8], blur_png: &[u8], width: f64, height: f64, radius: f64) -> bool {
            unsafe {
                let filter_class = objc2::runtime::AnyClass::get(c"CAFilter");
                let Some(filter_class) = filter_class else { return false };
                let effect = &*self.effect as *const AnyObject as *mut AnyObject;
                let layer: *mut AnyObject = msg_send![effect, layer];
                if layer.is_null() {
                    return false;
                }
                let sublayers: *mut AnyObject = msg_send![layer, sublayers];
                let count: usize = if sublayers.is_null() { 0 } else { msg_send![sublayers, count] };
                if count == 0 {
                    return false;
                }
                let container: *mut AnyObject = msg_send![sublayers, objectAtIndex: 0usize];
                let inner: *mut AnyObject = msg_send![container, sublayers];
                let inner_count: usize = if inner.is_null() { 0 } else { msg_send![inner, count] };
                let mut layers = Vec::new();
                for i in 0..inner_count {
                    let l: *mut AnyObject = msg_send![inner, objectAtIndex: i];
                    layers.push(l);
                }
                let backdrop = layers.iter().copied().find(|l| {
                    let name = std::ffi::CStr::from_ptr(objc2::ffi::object_getClassName(*l as *const _));
                    name.to_bytes() == b"CABackdropLayer"
                });
                let Some(backdrop) = backdrop else { return false };
                if !responds(backdrop, "setScale:")
                    || !responds(backdrop, "setFilters:")
                    || !responds(effect, "setMaskImage:")
                {
                    return false;
                }
                let (Some(mask), Some(alpha)) = (image(blur_png, width, height), image(alpha_png, width, height))
                else {
                    return false;
                };
                let cg_mask: *mut CGImage = msg_send![&*mask, CGImageForProposedRect: std::ptr::null_mut::<NSRect>(), context: std::ptr::null::<AnyObject>(), hints: std::ptr::null::<AnyObject>()];
                let kind = NSString::from_str("variableBlur");
                let filter: *mut AnyObject = msg_send![filter_class, filterWithType: &*kind];
                if cg_mask.is_null() || !responds(filter, "setValue:forKey:") {
                    return false;
                }
                let number: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithDouble: radius];
                let _: () = msg_send![filter, setValue: number, forKey: &*NSString::from_str("inputRadius")];
                let _: () = msg_send![filter, setValue: cg_mask as *mut AnyObject, forKey: &*NSString::from_str("inputMaskImage")];
                let yes: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithBool: true];
                let _: () = msg_send![filter, setValue: yes, forKey: &*NSString::from_str("inputNormalizeEdges")];
                // Full-resolution sampling keeps the edge of the fade crisp.
                let _: () = msg_send![backdrop, setScale: 1.0f64];
                let filters: *mut AnyObject = msg_send![objc2::class!(NSArray), arrayWithObject: filter];
                let _: () = msg_send![backdrop, setFilters: filters];
                for l in layers {
                    if l != backdrop {
                        let _: () = msg_send![l, setHidden: true];
                    }
                }
                let _: () = msg_send![effect, setMaskImage: &*alpha];
                true
            }
        }
    }

    impl Drop for BlurWindow {
        fn drop(&mut self) {
            unsafe {
                let _: () = msg_send![&*self.window, orderOut: std::ptr::null::<AnyObject>()];
                let _: () = msg_send![&*self.window, close];
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use crate::edge_dock::geometry::Rect;

    pub fn reduce_transparency() -> bool {
        false
    }
    #[derive(Clone)]
    pub struct ShellWindow;
    impl ShellWindow {
        pub fn of(_: &gpui_kit::Window) -> Option<ShellWindow> {
            None
        }
    }
    pub struct BlurWindow;
    impl BlurWindow {
        pub fn new() -> Option<BlurWindow> {
            None
        }
        pub fn set_frame(&self, _: Rect) {}
        pub fn set_alpha(&self, _: f64) {}
        pub fn visible(&self) -> bool {
            false
        }
        pub fn show_below(&self, _: Option<&ShellWindow>) {}
        pub fn hide(&self) {}
        pub fn apply_mask(&self, _: &[u8], _: &[u8], _: f64, _: f64, _: f64) -> bool {
            false
        }
    }
}

pub use imp::{BlurWindow, ShellWindow, reduce_transparency};

#[cfg(test)]
mod tests {
    use super::*;

    // notchBlur.test.js: opaque under the panel, fading outward.
    #[::core::prelude::v1::test]
    fn mask_is_opaque_under_the_panel_and_fades_out() {
        let panel = Rect::new(20.0, 0.0, 60.0, 30.0);
        let (buf, w, h) = blur_mask(100.0, 60.0, panel, 10.0, 20.0, 1.0, strength_curve);
        assert_eq!((w, h), (100, 60));
        let at = |x: u32, y: u32| buf[((y * w + x) * 4) as usize];
        assert_eq!(at(50, 5), 255, "inside");
        assert_eq!(at(50, 59), 0, "past the feather");
        let near = at(50, 35);
        assert!(near > 0 && near < 255, "fading below the panel");
        assert_eq!(at(0, 0), 0);
        let (doubled, w2, _) = blur_mask(100.0, 60.0, panel, 10.0, 20.0, 2.0, alpha_curve);
        assert_eq!(w2, 200);
        assert!(doubled[((70 * w2 + 100) * 4) as usize] >= near, "the visible fade reaches full strength sooner");
        assert!(mask_png(buf, w, h).is_some());
    }
}
