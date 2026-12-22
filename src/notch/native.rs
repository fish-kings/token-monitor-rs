//! The notch's own AppKit calls: the natural-scrolling preference and the
//! horizontal swipe tracker (upstream `notch/macScrollGesture.js`): a local
//! scroll-event monitor that hands precise, phase-carrying horizontal
//! gestures in the notch window to `-[NSEvent trackSwipeEventWithOptions:…]`
//! and reports each step as a [`SwipeRecord`]. Vertical scrolling, zoom and
//! other windows keep their events.

/// One `trackSwipeEvent` callback (`{ id, amount, phase, complete }`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SwipeRecord {
    pub id: u64,
    /// Signed progress, toward the hand (`amount * direction`).
    pub amount: f64,
    pub phase: SwipePhase,
    pub complete: bool,
    /// Where the gesture started, in global top-down points.
    pub x: f64,
    pub y: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SwipePhase {
    Began,
    Changed,
    Ended,
    Cancelled,
    None,
}

/// `PHASES`: NSEventPhase bits, cancelled first.
pub fn phase_name(bits: u64) -> SwipePhase {
    if bits & 16 != 0 {
        SwipePhase::Cancelled
    } else if bits & 8 != 0 {
        SwipePhase::Ended
    } else if bits & 4 != 0 {
        SwipePhase::Changed
    } else if bits & 1 != 0 {
        SwipePhase::Began
    } else {
        SwipePhase::None
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use block2::RcBlock;
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2_foundation::{NSPoint, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::{SwipePhase, SwipeRecord, phase_name};

    /// `naturalScrolling()`: `com.apple.swipescrolldirection`, on by default.
    pub fn natural_scrolling() -> bool {
        unsafe {
            let defaults: *mut AnyObject = msg_send![objc2::class!(NSUserDefaults), standardUserDefaults];
            if defaults.is_null() {
                return true;
            }
            let key = NSString::from_str("com.apple.swipescrolldirection");
            let value: *mut AnyObject = msg_send![defaults, objectForKey: &*key];
            if value.is_null() {
                return true;
            }
            let on: Bool = msg_send![value, boolValue];
            on.as_bool()
        }
    }

    /// `prefersReducedMotion`: `NSWorkspace.accessibilityDisplayShouldReduceMotion`.
    pub fn prefers_reduced_motion() -> bool {
        unsafe {
            let ws: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return false;
            }
            let on: Bool = msg_send![ws, accessibilityDisplayShouldReduceMotion];
            on.as_bool()
        }
    }

    /// One wave bar in the window's content coordinates (top-left origin)
    /// and its sRGB colour.
    pub type WaveBar = (f64, f64, f64, f64, [f64; 4]);

    /// `createMacNotchWave(win)`: Core Animation bars over the content
    /// layer that run the summary wave without repainting the window.
    pub struct NativeWave {
        window: Retained<AnyObject>,
        container: Option<Retained<AnyObject>>,
        bars: Vec<Retained<AnyObject>>,
        visible: bool,
        key: String,
    }

    /// `CGColorRef` (opaque).
    #[repr(C)]
    struct CGColor {
        _private: [u8; 0],
    }

    // SAFETY: an opaque Core Graphics struct, referenced by pointer only.
    unsafe impl objc2::encode::RefEncode for CGColor {
        const ENCODING_REF: objc2::encode::Encoding =
            objc2::encode::Encoding::Pointer(&objc2::encode::Encoding::Struct("CGColor", &[]));
    }

    const WAVE_DURATION: f64 = 0.525;
    const WAVE_MIN_SCALE: f64 = 0.4;
    const WAVE_DELAYS: [f64; 5] = [0.2, 0.55, 0.85, 0.35, 0.7];

    fn without_animation(f: impl FnOnce()) {
        unsafe {
            let tx = objc2::class!(CATransaction);
            let _: () = msg_send![tx, begin];
            let _: () = msg_send![tx, setDisableActions: true];
            f();
            let _: () = msg_send![tx, commit];
        }
    }

    impl NativeWave {
        pub fn of(window: &gpui_kit::Window) -> Option<NativeWave> {
            let handle = HasWindowHandle::window_handle(window).ok()?;
            let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
            let win = unsafe {
                let view = appkit.ns_view.as_ptr() as *mut AnyObject;
                let win: *mut AnyObject = msg_send![view, window];
                Retained::retain(win)?
            };
            objc2::runtime::AnyClass::get(c"CABasicAnimation")?;
            Some(NativeWave { window: win, container: None, bars: Vec::new(), visible: false, key: String::new() })
        }

        fn attach_animation(layer: &AnyObject, index: usize) {
            unsafe {
                let key_path = NSString::from_str("transform.scale.y");
                let anim: *mut AnyObject = msg_send![objc2::class!(CABasicAnimation), animationWithKeyPath: &*key_path];
                if anim.is_null() {
                    return;
                }
                let from: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithDouble: 1.0f64];
                let to: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithDouble: WAVE_MIN_SCALE];
                let _: () = msg_send![anim, setFromValue: from];
                let _: () = msg_send![anim, setToValue: to];
                let _: () = msg_send![anim, setDuration: WAVE_DURATION];
                let _: () = msg_send![anim, setTimeOffset: WAVE_DELAYS[index % WAVE_DELAYS.len()]];
                let _: () = msg_send![anim, setAutoreverses: true];
                let _: () = msg_send![anim, setRemovedOnCompletion: false];
                let _: () = msg_send![anim, setRepeatCount: f32::MAX];
                let name = NSString::from_str("easeInEaseOut");
                let timing: *mut AnyObject = msg_send![objc2::class!(CAMediaTimingFunction), functionWithName: &*name];
                if !timing.is_null() {
                    let _: () = msg_send![anim, setTimingFunction: timing];
                }
                let key = NSString::from_str("notch-wave");
                let _: () = msg_send![layer, addAnimation: anim, forKey: &*key];
            }
        }

        /// `hide()`
        pub fn hide(&mut self) {
            if !self.visible {
                return;
            }
            self.visible = false;
            self.key.clear();
            if let Some(container) = &self.container {
                without_animation(|| unsafe {
                    for bar in &self.bars {
                        let _: () = msg_send![&**bar, removeAllAnimations];
                    }
                    let _: () = msg_send![&**container, setHidden: true];
                });
            }
        }

        /// `update(bars)`: place, colour and (newly shown) animate the bars.
        pub fn update(&mut self, bars: &[WaveBar]) {
            if bars.is_empty() {
                self.hide();
                return;
            }
            unsafe {
                let content: *mut AnyObject = msg_send![&*self.window, contentView];
                if content.is_null() {
                    return;
                }
                let root: *mut AnyObject = msg_send![content, layer];
                if root.is_null() {
                    return;
                }
                let bounds: objc2_foundation::NSRect = msg_send![content, bounds];
                let flipped: Bool = msg_send![root, isGeometryFlipped];
                let scale: f64 = msg_send![&*self.window, backingScaleFactor];
                let key = format!("{bars:?}|{}|{}|{scale}", bounds.size.height, flipped.as_bool());
                let attached = self.container.as_ref().is_some_and(|c| {
                    let parent: *mut AnyObject = msg_send![&**c, superlayer];
                    parent == root
                });
                if self.visible && attached && key == self.key {
                    return;
                }
                let was_visible = self.visible;
                without_animation(|| {
                    if self.container.is_none() {
                        let layer: *mut AnyObject = msg_send![objc2::class!(CALayer), layer];
                        if let Some(layer) = Retained::retain(layer) {
                            let _: () = msg_send![&*layer, setZPosition: 1000.0f64];
                            let _: () = msg_send![&*layer, setHidden: true];
                            self.container = Some(layer);
                        }
                    }
                    let Some(container) = self.container.clone() else { return };
                    let parent: *mut AnyObject = msg_send![&*container, superlayer];
                    if parent != root {
                        let _: () = msg_send![root, addSublayer: &*container];
                    }
                    let previous = self.bars.len();
                    while self.bars.len() > bars.len() {
                        if let Some(extra) = self.bars.pop() {
                            let _: () = msg_send![&*extra, removeAllAnimations];
                            let _: () = msg_send![&*extra, removeFromSuperlayer];
                        }
                    }
                    while self.bars.len() < bars.len() {
                        let layer: *mut AnyObject = msg_send![objc2::class!(CALayer), layer];
                        let Some(layer) = Retained::retain(layer) else { return };
                        let _: () = msg_send![&*container, addSublayer: &*layer];
                        self.bars.push(layer);
                    }
                    for (i, (x, y, w, h, color)) in bars.iter().enumerate() {
                        let layer = &self.bars[i];
                        let y = if flipped.as_bool() { *y } else { bounds.size.height - (y + h) };
                        let frame =
                            objc2_foundation::NSRect::new(NSPoint::new(*x, y), objc2_foundation::NSSize::new(*w, *h));
                        let _: () = msg_send![&**layer, setFrame: frame];
                        let _: () = msg_send![&**layer, setCornerRadius: w.min(*h) / 2.0];
                        let _: () = msg_send![&**layer, setContentsScale: scale];
                        let ns_color: *mut AnyObject = msg_send![objc2::class!(NSColor), colorWithSRGBRed: color[0], green: color[1], blue: color[2], alpha: color[3]];
                        let cg: *mut CGColor = msg_send![ns_color, CGColor];
                        let _: () = msg_send![&**layer, setBackgroundColor: cg];
                        if !was_visible || i >= previous {
                            Self::attach_animation(layer, i);
                        }
                    }
                    let _: () = msg_send![&*container, setHidden: false];
                });
                self.key = key;
            }
            self.visible = true;
        }
    }

    impl Drop for NativeWave {
        fn drop(&mut self) {
            if let Some(container) = self.container.take() {
                without_animation(|| unsafe {
                    for bar in &self.bars {
                        let _: () = msg_send![&**bar, removeAllAnimations];
                    }
                    let _: () = msg_send![&*container, removeFromSuperlayer];
                });
            }
        }
    }

    struct Token {
        id: u64,
        direction: f64,
        cancelled: Cell<bool>,
        lifted: Cell<bool>,
    }

    /// A live monitor; dropping it removes the monitor (`dispose`).
    pub struct SwipeMonitor {
        monitor: Option<Retained<AnyObject>>,
        active: Rc<RefCell<Option<Rc<Token>>>>,
        disposed: Rc<Cell<bool>>,
    }

    impl SwipeMonitor {
        /// `cancel()`: drop the gesture in flight.
        pub fn cancel(&self) {
            if let Some(t) = self.active.borrow().as_ref() {
                t.cancelled.set(true);
            }
        }
    }

    impl Drop for SwipeMonitor {
        fn drop(&mut self) {
            self.disposed.set(true);
            self.cancel();
            if let Some(m) = self.monitor.take() {
                unsafe {
                    let _: () = msg_send![objc2::class!(NSEvent), removeMonitor: &*m];
                }
            }
        }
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
            let frame: objc2_foundation::NSRect = msg_send![first, frame];
            frame.size.height
        }
    }

    /// `subscribe(onEvent, { view, shouldTrack })`
    pub fn install(
        window: &gpui_kit::Window,
        on_event: Rc<dyn Fn(SwipeRecord)>,
        should_track: Arc<AtomicBool>,
    ) -> Option<SwipeMonitor> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
        let native_window: usize = unsafe {
            let view = appkit.ns_view.as_ptr() as *mut AnyObject;
            let win: *mut AnyObject = msg_send![view, window];
            win as usize
        };
        if native_window == 0 {
            return None;
        }
        let event_class = objc2::class!(NSEvent);
        let tracks: Bool = unsafe {
            msg_send![event_class, instancesRespondToSelector: objc2::sel!(trackSwipeEventWithOptions:dampenAmountThresholdMin:max:usingHandler:)]
        };
        if !tracks.as_bool() {
            return None;
        }
        let active: Rc<RefCell<Option<Rc<Token>>>> = Rc::default();
        let disposed = Rc::new(Cell::new(false));
        let sequence = Rc::new(Cell::new(0u64));
        let (active2, disposed2) = (active.clone(), disposed.clone());
        let block = RcBlock::new(move |event: *mut AnyObject| -> *mut AnyObject {
            if event.is_null() || disposed2.get() {
                return event;
            }
            unsafe {
                let win: *mut AnyObject = msg_send![event, window];
                if win as usize != native_window {
                    return event;
                }
                if active2.borrow().as_ref().is_some_and(|t| !t.lifted.get()) {
                    return std::ptr::null_mut();
                }
                let phase: usize = msg_send![event, phase];
                let momentum: usize = msg_send![event, momentumPhase];
                let precise: Bool = msg_send![event, hasPreciseScrollingDeltas];
                let flags: usize = msg_send![event, modifierFlags];
                if phase & 5 == 0 || momentum != 0 || !precise.as_bool() || flags & (1 << 18) != 0 {
                    return event;
                }
                let dx: f64 = msg_send![event, scrollingDeltaX];
                let dy: f64 = msg_send![event, scrollingDeltaY];
                let enabled: Bool = msg_send![objc2::class!(NSEvent), isSwipeTrackingFromScrollEventsEnabled];
                if dx.abs() <= dy.abs() || !should_track.load(Ordering::Relaxed) || !enabled.as_bool() {
                    return event;
                }
                if let Some(t) = active2.borrow().as_ref() {
                    t.cancelled.set(true);
                }
                let location: NSPoint = msg_send![objc2::class!(NSEvent), mouseLocation];
                let (x, y) = (location.x, primary_height() - location.y);
                let inverted: Bool = msg_send![event, isDirectionInvertedFromDevice];
                sequence.set(sequence.get() + 1);
                let token = Rc::new(Token {
                    id: sequence.get(),
                    direction: if inverted.as_bool() { -1.0 } else { 1.0 },
                    cancelled: Cell::new(false),
                    lifted: Cell::new(false),
                });
                *active2.borrow_mut() = Some(token.clone());
                let (active3, disposed3, on_event, should) =
                    (active2.clone(), disposed2.clone(), on_event.clone(), should_track.clone());
                let handler = RcBlock::new(move |amount: f64, phase_bits: usize, complete: Bool, stop: *mut Bool| {
                    let clear = |active: &RefCell<Option<Rc<Token>>>| {
                        let mine = active.borrow().as_ref().is_some_and(|a| Rc::ptr_eq(a, &token));
                        if mine {
                            *active.borrow_mut() = None;
                        }
                        mine
                    };
                    if disposed3.get() || token.cancelled.get() || !should.load(Ordering::Relaxed) {
                        if !stop.is_null() {
                            *stop = Bool::YES;
                        }
                        if clear(&active3) && !disposed3.get() {
                            on_event(SwipeRecord {
                                id: token.id,
                                amount: 0.0,
                                phase: SwipePhase::Cancelled,
                                complete: true,
                                x,
                                y,
                            });
                        }
                        return;
                    }
                    let phase = phase_name(phase_bits as u64);
                    if matches!(phase, SwipePhase::Ended | SwipePhase::Cancelled) {
                        token.lifted.set(true);
                    }
                    on_event(SwipeRecord {
                        id: token.id,
                        amount: amount * token.direction,
                        phase,
                        complete: complete.as_bool(),
                        x,
                        y,
                    });
                    if complete.as_bool() {
                        clear(&active3);
                    }
                });
                // NSEventSwipeTrackingClampGestureAmount = 2
                let _: () = msg_send![event, trackSwipeEventWithOptions: 2usize, dampenAmountThresholdMin: -1.0f64, max: 1.0f64, usingHandler: &*handler];
                std::ptr::null_mut()
            }
        });
        // NSEventMaskScrollWheel
        let mask: u64 = 1 << 22;
        let monitor: Option<Retained<AnyObject>> =
            unsafe { msg_send![event_class, addLocalMonitorForEventsMatchingMask: mask, handler: &*block] };
        // The monitor retains (copies) the handler block.
        monitor.map(|m| SwipeMonitor { monitor: Some(m), active, disposed })
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::rc::Rc;
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    use super::SwipeRecord;

    pub fn natural_scrolling() -> bool {
        true
    }
    pub fn prefers_reduced_motion() -> bool {
        false
    }
    pub type WaveBar = (f64, f64, f64, f64, [f64; 4]);
    pub struct NativeWave;
    impl NativeWave {
        pub fn of(_: &gpui_kit::Window) -> Option<NativeWave> {
            None
        }
        pub fn hide(&mut self) {}
        pub fn update(&mut self, _: &[WaveBar]) {}
    }
    pub struct SwipeMonitor;
    impl SwipeMonitor {
        pub fn cancel(&self) {}
    }
    pub fn install(_: &gpui_kit::Window, _: Rc<dyn Fn(SwipeRecord)>, _: Arc<AtomicBool>) -> Option<SwipeMonitor> {
        None
    }
}

pub use imp::{NativeWave, SwipeMonitor, WaveBar, install, natural_scrolling, prefers_reduced_motion};

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn phases_prefer_terminal_bits() {
        assert_eq!(phase_name(1), SwipePhase::Began);
        assert_eq!(phase_name(4), SwipePhase::Changed);
        assert_eq!(phase_name(8 | 4), SwipePhase::Ended);
        assert_eq!(phase_name(16 | 8), SwipePhase::Cancelled);
        assert_eq!(phase_name(0), SwipePhase::None);
    }
}
