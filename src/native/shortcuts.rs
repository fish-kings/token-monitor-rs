//! The global show/hide shortcut (upstream `windowShortcutRegistration.mts`
//! over Electron's `globalShortcut`, accelerators from `windowShortcut.js`).
//!
//! macOS registers through Carbon's `RegisterEventHotKey` (what Electron's
//! `globalShortcut` uses). The registration belongs to this process and ends
//! with it. Other platforms report the shortcut as unregistered for now.

use std::sync::Mutex;

/// Fired on the main thread when the registered shortcut is pressed.
static PRESSED: Mutex<Option<async_channel::Sender<()>>> = Mutex::new(None);

/// `createWindowShortcutRegistration`: at most one active accelerator.
pub struct Registration {
    active: String,
    handle: Option<imp::Handle>,
}

impl Registration {
    /// A registration whose presses arrive on the returned receiver.
    pub fn new() -> (Self, async_channel::Receiver<()>) {
        let (tx, rx) = async_channel::unbounded();
        if let Ok(mut slot) = PRESSED.lock() {
            *slot = Some(tx);
        }
        (Self { active: String::new(), handle: None }, rx)
    }

    /// `configure(shortcut, ready)`: an unchanged working shortcut is kept,
    /// anything else is released and registered again. Returns whether
    /// `shortcut` is registered.
    pub fn configure(&mut self, shortcut: &str) -> bool {
        if !self.active.is_empty() && shortcut == self.active && self.handle.is_some() {
            return true;
        }
        self.unregister();
        if shortcut.is_empty() {
            return false;
        }
        match imp::register(shortcut) {
            Some(handle) => {
                self.handle = Some(handle);
                self.active = shortcut.to_string();
                true
            }
            None => {
                eprintln!("[shortcut] failed to register {shortcut}");
                false
            }
        }
    }

    pub fn unregister(&mut self) {
        if let Some(handle) = self.handle.take() {
            imp::unregister(handle);
        }
        self.active.clear();
    }

    /// `windowToggleShortcutStatus(shortcut, registered)`: `off`,
    /// `registered` or `unregistered`.
    pub fn status(&self, shortcut: &str) -> &'static str {
        if shortcut.is_empty() {
            "off"
        } else if shortcut == self.active {
            "registered"
        } else {
            "unregistered"
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.unregister();
    }
}

fn notify_pressed() {
    if let Ok(slot) = PRESSED.lock()
        && let Some(tx) = slot.as_ref()
    {
        let _ = tx.try_send(());
    }
}

/// Carbon virtual key code for a normalized accelerator key.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn mac_key_code(key: &str) -> Option<u32> {
    const LETTERS: [u32; 26] =
        [0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6];
    const DIGITS: [u32; 10] = [29, 18, 19, 20, 21, 23, 22, 26, 28, 25];
    const FKEYS: [u32; 20] =
        [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111, 105, 107, 113, 106, 64, 79, 80, 90];
    let mut chars = key.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        if c.is_ascii_uppercase() {
            return Some(LETTERS[(c as u8 - b'A') as usize]);
        }
        if c.is_ascii_digit() {
            return Some(DIGITS[(c as u8 - b'0') as usize]);
        }
    }
    match key {
        "Space" => Some(49),
        "Tab" => Some(48),
        "Enter" => Some(36),
        _ => key
            .strip_prefix('F')
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| FKEYS.get(n.wrapping_sub(1)))
            .copied(),
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::c_void;
    use std::sync::Once;

    #[repr(C)]
    struct EventTypeSpec {
        event_class: u32,
        event_kind: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EventHotKeyId {
        signature: u32,
        id: u32,
    }

    type Handler = extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> i32;

    #[link(name = "Carbon", kind = "framework")]
    unsafe extern "C" {
        fn GetApplicationEventTarget() -> *mut c_void;
        fn InstallEventHandler(
            target: *mut c_void,
            handler: Handler,
            count: u32,
            list: *const EventTypeSpec,
            user: *mut c_void,
            out: *mut *mut c_void,
        ) -> i32;
        fn RegisterEventHotKey(
            code: u32,
            modifiers: u32,
            id: EventHotKeyId,
            target: *mut c_void,
            options: u32,
            out: *mut *mut c_void,
        ) -> i32;
        fn UnregisterEventHotKey(hotkey: *mut c_void) -> i32;
    }

    /// `kEventClassKeyboard` / `kEventHotKeyPressed`
    const CLASS_KEYBOARD: u32 = u32::from_be_bytes(*b"keyb");
    const HOT_KEY_PRESSED: u32 = 5;
    const SIGNATURE: u32 = u32::from_be_bytes(*b"TMRS");

    pub struct Handle(*mut c_void);
    // The handle is only an opaque Carbon reference.
    unsafe impl Send for Handle {}

    extern "C" fn on_hot_key(_: *mut c_void, _: *mut c_void, _: *mut c_void) -> i32 {
        super::notify_pressed();
        0
    }

    fn install_handler() {
        static INSTALL: Once = Once::new();
        INSTALL.call_once(|| {
            let spec = EventTypeSpec { event_class: CLASS_KEYBOARD, event_kind: HOT_KEY_PRESSED };
            let mut out = std::ptr::null_mut();
            let status = unsafe {
                InstallEventHandler(GetApplicationEventTarget(), on_hot_key, 1, &spec, std::ptr::null_mut(), &mut out)
            };
            if status != 0 {
                eprintln!("[shortcut] InstallEventHandler failed: {status}");
            }
        });
    }

    pub fn register(shortcut: &str) -> Option<Handle> {
        let mut parts: Vec<&str> = shortcut.split('+').collect();
        let key = parts.pop()?;
        let code = super::mac_key_code(key)?;
        let mut modifiers = 0u32;
        for part in parts {
            modifiers |= match part {
                // On macOS CommandOrControl and Super are Command.
                "CommandOrControl" | "Command" | "Super" => 0x0100,
                "Shift" => 0x0200,
                "Alt" => 0x0800,
                "Control" => 0x1000,
                _ => return None,
            };
        }
        install_handler();
        let mut out = std::ptr::null_mut();
        let id = EventHotKeyId { signature: SIGNATURE, id: 1 };
        let status = unsafe { RegisterEventHotKey(code, modifiers, id, GetApplicationEventTarget(), 0, &mut out) };
        (status == 0 && !out.is_null()).then_some(Handle(out))
    }

    pub fn unregister(handle: Handle) {
        unsafe {
            UnregisterEventHotKey(handle.0);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub struct Handle;
    pub fn register(_: &str) -> Option<Handle> {
        None
    }
    pub fn unregister(_: Handle) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn key_codes() {
        assert_eq!(mac_key_code("A"), Some(0));
        assert_eq!(mac_key_code("K"), Some(40));
        assert_eq!(mac_key_code("0"), Some(29));
        assert_eq!(mac_key_code("F19"), Some(80));
        assert_eq!(mac_key_code("F24"), None);
        assert_eq!(mac_key_code("Space"), Some(49));
    }

    /// Registers an unlikely combination and releases it again; the
    /// registration never outlives this process.
    #[cfg(target_os = "macos")]
    #[::core::prelude::v1::test]
    fn register_and_release() {
        let (mut reg, _rx) = Registration::new();
        let shortcut = "Command+Control+Alt+Shift+F19";
        assert!(reg.configure(shortcut));
        assert_eq!(reg.status(shortcut), "registered");
        assert!(reg.configure(shortcut));
        reg.unregister();
        assert_eq!(reg.status(shortcut), "unregistered");
        assert_eq!(reg.status(""), "off");
    }
}
