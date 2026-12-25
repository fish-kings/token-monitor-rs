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
    /// The green button zooms instead of entering full screen: upstream's
    /// frameless window offers no full-screen control, tracks and restores only
    /// `maximize` (`windowState.js`), and caps the size at `WINDOW_LIMITS`.
    const FULL_SCREEN_NONE: usize = 1 << 9;

    /// `applyMacSpaceBehavior(trayMode)`: the tray popover is on every Space
    /// (full-screen ones too) and hidden in Mission Control; a normal window
    /// moves to the active Space when shown (applied last, as upstream).
    pub fn apply_space_behavior(window: &gpui_kit::Window, tray_mode: bool) {
        use objc2::msg_send;
        let Some(ns) = ns_window(window) else { return };
        unsafe {
            let mut behavior: usize = msg_send![&*ns, collectionBehavior];
            if tray_mode {
                behavior &= !(MOVE_TO_ACTIVE_SPACE | FULL_SCREEN_NONE);
                behavior |= CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY | TRANSIENT;
            } else {
                behavior &= !(CAN_JOIN_ALL_SPACES | FULL_SCREEN_AUXILIARY | TRANSIENT);
                behavior |= MOVE_TO_ACTIVE_SPACE | FULL_SCREEN_NONE;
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
    /// `applyWidgetProfile` on Windows: the topmost band follows the mode,
    /// then the taskbar keeper re-checks (`applyWindowSettings` →
    /// `syncTaskbarZOrder`). Unverified: no Windows machine here.
    #[cfg(target_os = "windows")]
    pub fn apply_profile(window: &gpui_kit::Window, profile: Profile) {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let Ok(handle) = HasWindowHandle::window_handle(window) else { return };
        let RawWindowHandle::Win32(win32) = handle.as_raw() else { return };
        let hwnd = win32.hwnd.get();
        super::taskbar::set_topmost(hwnd, profile.always_on_top);
        super::taskbar::sync(hwnd);
    }
    #[cfg(not(target_os = "windows"))]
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

/// `taskbarZOrderEnabled(settings)`, pushed by `WindowSettings::normalize`
/// (the first step of every `applyWindowSettings`).
pub fn set_taskbar_keeper_enabled(enabled: bool) {
    #[cfg(target_os = "windows")]
    taskbar::set_enabled(enabled);
    #[cfg(not(target_os = "windows"))]
    let _ = enabled;
}

/// A rectangle as `{ x, y, width, height }` (`windowsTaskbarZOrder.js`).
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
impl Rect {
    fn valid(&self) -> bool {
        [self.x, self.y, self.width, self.height].iter().all(|v| v.is_finite()) && self.width > 0.0 && self.height > 0.0
    }
    fn intersects(&self, b: &Rect) -> bool {
        self.x < b.x + b.width && self.x + self.width > b.x && self.y < b.y + b.height && self.y + self.height > b.y
    }
    fn contains(&self, inner: &Rect) -> bool {
        inner.x >= self.x
            && inner.y >= self.y
            && inner.x + inner.width <= self.x + self.width
            && inner.y + inner.height <= self.y + self.height
    }
    fn intersection(&self, b: &Rect) -> Rect {
        let x = self.x.max(b.x);
        let y = self.y.max(b.y);
        Rect {
            x,
            y,
            width: (self.x + self.width).min(b.x + b.width) - x,
            height: (self.y + self.height).min(b.y + b.height) - y,
        }
    }
}

/// `overlapsReservedArea(bounds, display)`: any part of the window on its
/// display but outside the work area (a taskbar on any edge) can be covered.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub fn overlaps_reserved_area(bounds: Rect, screen: Rect, work_area: Rect) -> bool {
    if !bounds.valid() || !screen.valid() || !work_area.valid() || !bounds.intersects(&screen) {
        return false;
    }
    !work_area.contains(&bounds.intersection(&screen))
}

/// Windows-only: keep an always-on-top widget above the taskbar
/// (`windowsTaskbarZOrder.js` + `windowsForegroundHook.js`).
///
/// One thread owns a message queue: a 250 ms timer re-asserts
/// (`SetWindowPos(HWND_TOP, SWP_NOACTIVATE)`) while the window overlaps the
/// area the taskbar reserves, an `EVENT_SYSTEM_FOREGROUND` out-of-context
/// hook nudges on every foreground change (immediately and again after
/// 60/200/400/800 ms), and both are released whenever the opt-in is off or
/// the window stops overlapping, is hidden, minimized or no longer topmost.
/// The upstream move/show/hide events are replaced by that per-tick check.
/// Compile-checked only: no Windows machine here.
#[cfg(target_os = "windows")]
mod taskbar {
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

    const INTERVAL_MS: u32 = 250;
    const NUDGE_DELAYS_MS: [u32; 4] = [60, 200, 400, 800];
    const WM_TIMER: u32 = 0x0113;
    const WM_APP_WAKE: u32 = 0x8000 + 0x71;
    const PM_NOREMOVE: u32 = 0;
    const GWL_EXSTYLE: i32 = -20;
    const WS_EX_TOPMOST: i32 = 0x0000_0008;
    const HWND_TOP: isize = 0;
    const HWND_TOPMOST: isize = -1;
    const HWND_NOTOPMOST: isize = -2;
    const SWP_NOSIZE: u32 = 0x0001;
    const SWP_NOMOVE: u32 = 0x0002;
    const SWP_NOACTIVATE: u32 = 0x0010;
    const MONITOR_DEFAULTTONULL: u32 = 0;
    const EVENT_SYSTEM_FOREGROUND: u32 = 0x0003;
    const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
    const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct WinRect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MonitorInfo {
        cb_size: u32,
        rc_monitor: WinRect,
        rc_work: WinRect,
        flags: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Msg {
        hwnd: isize,
        message: u32,
        wparam: usize,
        lparam: isize,
        time: u32,
        pt_x: i32,
        pt_y: i32,
    }

    type WinEventProc = unsafe extern "system" fn(isize, u32, isize, i32, i32, u32, u32);

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowPos(hwnd: isize, after: isize, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
        fn IsWindow(hwnd: isize) -> i32;
        fn IsWindowVisible(hwnd: isize) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
        fn GetWindowLongW(hwnd: isize, index: i32) -> i32;
        fn GetWindowRect(hwnd: isize, rect: *mut WinRect) -> i32;
        fn MonitorFromRect(rect: *const WinRect, flags: u32) -> isize;
        fn GetMonitorInfoW(monitor: isize, info: *mut MonitorInfo) -> i32;
        fn SetTimer(hwnd: isize, id: usize, elapse: u32, func: Option<unsafe extern "system" fn()>) -> usize;
        fn KillTimer(hwnd: isize, id: usize) -> i32;
        fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
        fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
        fn PostThreadMessageW(thread: u32, msg: u32, wparam: usize, lparam: isize) -> i32;
        fn SetWinEventHook(
            min: u32,
            max: u32,
            module: isize,
            proc_: Option<WinEventProc>,
            process: u32,
            thread: u32,
            flags: u32,
        ) -> isize;
        fn UnhookWinEvent(hook: isize) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThreadId() -> u32;
    }

    static ENABLED: AtomicBool = AtomicBool::new(false);
    static TARGET: AtomicIsize = AtomicIsize::new(0);
    /// The keeper thread's id once its queue exists (0 before).
    static THREAD: AtomicU32 = AtomicU32::new(0);
    static STARTED: AtomicBool = AtomicBool::new(false);

    fn log(message: &str) {
        if std::env::var("TOKEN_MONITOR_TASKBAR_ZORDER_DEBUG").as_deref() == Ok("1") {
            eprintln!("[taskbar-zorder] {message}");
        }
    }

    pub fn set_topmost(hwnd: isize, on: bool) {
        unsafe {
            SetWindowPos(
                hwnd,
                if on { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    pub fn set_enabled(enabled: bool) {
        ENABLED.store(enabled, Ordering::SeqCst);
        wake();
    }

    /// `syncTaskbarZOrder()`: remember the window and let the keeper decide.
    pub fn sync(hwnd: isize) {
        TARGET.store(hwnd, Ordering::SeqCst);
        if ENABLED.load(Ordering::SeqCst) && !STARTED.swap(true, Ordering::SeqCst) {
            std::thread::Builder::new().name("taskbar-zorder".into()).spawn(run).ok();
        }
        wake();
    }

    fn wake() {
        let thread = THREAD.load(Ordering::SeqCst);
        if thread != 0 {
            unsafe { PostThreadMessageW(thread, WM_APP_WAKE, 0, 0) };
        }
    }

    fn to_rect(r: WinRect) -> super::Rect {
        super::Rect {
            x: f64::from(r.left),
            y: f64::from(r.top),
            width: f64::from(r.right - r.left),
            height: f64::from(r.bottom - r.top),
        }
    }

    /// `shouldKeep(window)`, re-checked on every tick.
    fn should_keep(hwnd: isize) -> bool {
        if !ENABLED.load(Ordering::SeqCst) || hwnd == 0 {
            return false;
        }
        unsafe {
            if IsWindow(hwnd) == 0 || IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return false;
            }
            if GetWindowLongW(hwnd, GWL_EXSTYLE) & WS_EX_TOPMOST == 0 {
                return false;
            }
            let mut rect = WinRect::default();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return false;
            }
            let monitor = MonitorFromRect(&rect, MONITOR_DEFAULTTONULL);
            if monitor == 0 {
                return false;
            }
            let mut info = MonitorInfo { cb_size: std::mem::size_of::<MonitorInfo>() as u32, ..Default::default() };
            if GetMonitorInfoW(monitor, &mut info) == 0 {
                return false;
            }
            super::overlaps_reserved_area(to_rect(rect), to_rect(info.rc_monitor), to_rect(info.rc_work))
        }
    }

    /// Per-thread keeper state: the interval, the hook and pending nudges.
    #[derive(Default)]
    struct Keeper {
        interval: usize,
        hook: isize,
        nudges: Vec<usize>,
    }

    thread_local! {
        static KEEPER: std::cell::RefCell<Keeper> = std::cell::RefCell::default();
    }

    fn stop(k: &mut Keeper) {
        unsafe {
            if k.interval != 0 {
                KillTimer(0, k.interval);
                log("stop");
            }
            for id in k.nudges.drain(..) {
                KillTimer(0, id);
            }
            if k.hook != 0 {
                UnhookWinEvent(k.hook);
            }
        }
        k.interval = 0;
        k.hook = 0;
    }

    /// `tick(reason)`: re-assert while the window still needs it.
    fn tick(k: &mut Keeper, reason: &str) -> bool {
        let hwnd = TARGET.load(Ordering::SeqCst);
        if !should_keep(hwnd) {
            stop(k);
            return false;
        }
        if k.interval == 0 {
            unsafe {
                k.hook = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    0,
                    Some(on_foreground),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                k.interval = SetTimer(0, 0, INTERVAL_MS, None);
            }
            log(&format!("start hook={} interval={INTERVAL_MS}ms", if k.hook != 0 { "installed" } else { "none" }));
        }
        log(&format!("moveTop {reason}"));
        unsafe { SetWindowPos(hwnd, HWND_TOP, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE) };
        true
    }

    /// `nudge()`: re-assert now and over the next 800 ms; only the newest
    /// burst's follow-ups are kept.
    fn nudge(k: &mut Keeper) {
        if !tick(k, "foreground+0") {
            return;
        }
        for id in k.nudges.drain(..) {
            unsafe { KillTimer(0, id) };
        }
        for delay in NUDGE_DELAYS_MS {
            let id = unsafe { SetTimer(0, 0, delay, None) };
            if id != 0 {
                k.nudges.push(id);
            }
        }
    }

    unsafe extern "system" fn on_foreground(_: isize, _: u32, _: isize, _: i32, _: i32, _: u32, _: u32) {
        log("foreground-event");
        KEEPER.with(|k| {
            if let Ok(mut k) = k.try_borrow_mut() {
                nudge(&mut k);
            }
        });
    }

    fn run() {
        let mut msg = Msg::default();
        unsafe {
            // Create the queue before anyone can post to it.
            PeekMessageW(&mut msg, 0, 0, 0, PM_NOREMOVE);
            THREAD.store(GetCurrentThreadId(), Ordering::SeqCst);
        }
        KEEPER.with(|k| tick(&mut k.borrow_mut(), "sync"));
        while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {
            KEEPER.with(|k| {
                let mut k = k.borrow_mut();
                match msg.message {
                    WM_TIMER if msg.wparam == k.interval => {
                        tick(&mut k, "tick");
                    }
                    WM_TIMER => {
                        if let Some(at) = k.nudges.iter().position(|id| *id == msg.wparam) {
                            let id = k.nudges.remove(at);
                            unsafe { KillTimer(0, id) };
                            tick(&mut k, "foreground+delay");
                        }
                    }
                    WM_APP_WAKE => {
                        tick(&mut k, "sync");
                    }
                    _ => {}
                }
            });
        }
    }
}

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
    fn taskbar_overlap_follows_the_reserved_area() {
        let r = |x, y, width, height| Rect { x, y, width, height };
        let screen = r(0.0, 0.0, 1920.0, 1080.0);
        let work = r(0.0, 0.0, 1920.0, 1040.0);
        // Inside the work area: the taskbar can never cover it.
        assert!(!overlaps_reserved_area(r(100.0, 100.0, 340.0, 600.0), screen, work));
        // Dragged onto a bottom taskbar.
        assert!(overlaps_reserved_area(r(100.0, 1000.0, 340.0, 60.0), screen, work));
        // A left taskbar counts too.
        assert!(overlaps_reserved_area(r(0.0, 100.0, 300.0, 300.0), screen, r(48.0, 0.0, 1872.0, 1080.0)));
        // Another display entirely, or a degenerate rectangle.
        assert!(!overlaps_reserved_area(r(2000.0, 100.0, 300.0, 300.0), screen, work));
        assert!(!overlaps_reserved_area(r(100.0, 1000.0, 0.0, 60.0), screen, work));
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
