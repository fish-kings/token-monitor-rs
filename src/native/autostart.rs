//! Start at login (upstream `loginItemEnabledHere` / `currentLoginItemState` /
//! `applyLoginItem` in `main.js`, and `linuxAutostart.js`).
//!
//! Like upstream (`app.isPackaged`), the login item is only offered from a
//! packaged build: on macOS a running `.app` bundle registered through
//! `SMAppService.mainAppService` (what Electron's `setLoginItemSettings`
//! uses), on Linux an AppImage (`$APPIMAGE`) with an XDG autostart entry, on
//! Windows the per-user `Run` key. A development binary never registers one.

/// `loginItemEnabledHere()`
pub fn supported() -> bool {
    imp::supported()
}

/// `currentLoginItemState()`
pub fn enabled() -> bool {
    supported() && imp::enabled()
}

/// `applyLoginItem(startAtLogin)`: returns the state actually observed.
pub fn apply(start_at_login: bool) -> bool {
    if !supported() {
        return false;
    }
    imp::set(start_at_login);
    enabled()
}

#[cfg(target_os = "macos")]
mod imp {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject};
    use objc2::{msg_send, sel};

    #[link(name = "ServiceManagement", kind = "framework")]
    unsafe extern "C" {}

    /// The running executable lives in `<name>.app/Contents/MacOS/`.
    pub fn supported() -> bool {
        let in_bundle = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.to_string_lossy().ends_with(".app/Contents/MacOS")))
            .unwrap_or(false);
        in_bundle && service().is_some()
    }

    fn service() -> Option<Retained<AnyObject>> {
        let class = AnyClass::get(c"SMAppService")?;
        if !class.responds_to(sel!(mainAppService)) {
            return None;
        }
        unsafe { msg_send![class, mainAppService] }
    }

    /// `SMAppServiceStatusEnabled` = 1.
    pub fn enabled() -> bool {
        service().is_some_and(|s| {
            let status: isize = unsafe { msg_send![&*s, status] };
            status == 1
        })
    }

    pub fn set(on: bool) {
        let Some(s) = service() else { return };
        let mut error: *mut AnyObject = std::ptr::null_mut();
        let ok: bool = if on {
            unsafe { msg_send![&*s, registerAndReturnError: &mut error] }
        } else {
            unsafe { msg_send![&*s, unregisterAndReturnError: &mut error] }
        };
        if !ok {
            eprintln!("[login-item] could not set openAtLogin={on}");
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::path::PathBuf;

    const DESKTOP_FILE_NAME: &str = "token-monitor.desktop";

    pub fn supported() -> bool {
        std::env::var_os("APPIMAGE").is_some_and(|v| !v.is_empty())
    }

    /// `desktopFilePath`
    pub fn desktop_file_path() -> PathBuf {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"));
        config.join("autostart").join(DESKTOP_FILE_NAME)
    }

    pub fn enabled() -> bool {
        let Some(image) = std::env::var_os("APPIMAGE") else { return false };
        let Ok(contents) = std::fs::read_to_string(desktop_file_path()) else { return false };
        let expected = format!("Exec={}", super::quote_exec_argument(&image.to_string_lossy()));
        contents.lines().find(|l| l.starts_with("Exec=")) == Some(expected.as_str())
    }

    pub fn set(on: bool) {
        let path = desktop_file_path();
        if on {
            let Some(image) = std::env::var_os("APPIMAGE") else { return };
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(&path, super::desktop_file_contents(&image.to_string_lossy()));
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
}

#[cfg(target_os = "windows")]
mod imp {
    const RUN_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "Token Monitor RS";

    /// An installed build (not a `target\` development binary).
    pub fn supported() -> bool {
        std::env::current_exe().is_ok_and(|p| !p.components().any(|c| c.as_os_str() == "target"))
    }

    pub fn enabled() -> bool {
        std::process::Command::new("reg")
            .args(["query", RUN_KEY, "/v", VALUE])
            .output()
            .is_ok_and(|o| o.status.success())
    }

    pub fn set(on: bool) {
        let mut cmd = std::process::Command::new("reg");
        if on {
            let Ok(exe) = std::env::current_exe() else { return };
            cmd.args(["add", RUN_KEY, "/v", VALUE, "/t", "REG_SZ", "/f", "/d"]).arg(format!("\"{}\"", exe.display()));
        } else {
            cmd.args(["delete", RUN_KEY, "/v", VALUE, "/f"]);
        }
        let _ = cmd.output();
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod imp {
    pub fn supported() -> bool {
        false
    }
    pub fn enabled() -> bool {
        false
    }
    pub fn set(_: bool) {}
}

/// `quoteExecArgument` (Desktop Entry quoting).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn quote_exec_argument(value: &str) -> String {
    let mut quoted = String::new();
    for c in value.replace('%', "%%").chars() {
        if matches!(c, '\\' | '"' | '`' | '$') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    format!("\"{}\"", quoted.replace('\\', "\\\\"))
}

/// `desktopFileContents`
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn desktop_file_contents(app_image: &str) -> String {
    ["[Desktop Entry]", "Type=Application", "Name=Token Monitor"]
        .into_iter()
        .map(String::from)
        .chain([
            format!("Exec={}", quote_exec_argument(app_image)),
            "X-GNOME-Autostart-enabled=true".into(),
            String::new(),
        ])
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn desktop_entry_quoting() {
        assert_eq!(quote_exec_argument("/a b/T$M%.AppImage"), r#""/a b/T\\$M%%.AppImage""#);
        assert!(desktop_file_contents("/x").contains("Exec=\"/x\"\nX-GNOME-Autostart-enabled=true\n"));
    }

    #[::core::prelude::v1::test]
    fn development_binary_never_registers() {
        // `cargo test` runs from target/, never a packaged build.
        assert!(!supported());
        assert!(!apply(true));
    }
}
