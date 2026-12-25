//! WidgetKit timeline reloads (`reloader.js`): the packaged app carries
//! `Contents/Frameworks/libTokenMonitorWidgetReload.dylib`, built from
//! `native/macos/WidgetTimelineReload.swift`. Without it (development builds,
//! packages without the Widget, macOS 13) nothing happens and WidgetKit picks
//! the snapshot up on its own timeline policy.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const LIBRARY: &str = "libTokenMonitorWidgetReload.dylib";
/// The kind the extension is built with (`scripts/package-macos.sh`).
const WIDGET_KIND: &std::ffi::CStr = c"com.tokenmonitor-rs.dashboard";
/// `DEFAULT_MIN_INTERVAL_MS`
const MIN_INTERVAL: Duration = Duration::from_secs(30);

type ReloadFn = unsafe extern "C" fn(*const std::ffi::c_char);

pub struct Reloader {
    reload: Option<ReloadFn>,
    last: Option<Instant>,
}

impl Reloader {
    /// The helper of the running app bundle, if there is one.
    pub fn from_bundle() -> Self {
        let library = std::env::current_exe().ok().and_then(|exe| library_path(&exe));
        let reload = library.as_deref().and_then(load);
        eprintln!("[mac-widget] timeline reload helper: {}", if reload.is_some() { "loaded" } else { "none" });
        Reloader { reload, last: None }
    }

    /// Time left until the next reload may run.
    pub fn wait(&self, now: Instant) -> Duration {
        self.last.map_or(Duration::ZERO, |last| MIN_INTERVAL.saturating_sub(now.saturating_duration_since(last)))
    }

    pub fn reload(&mut self) {
        let Some(reload) = self.reload else { return };
        // SAFETY: `token_monitor_reload_widget_timelines` copies the string.
        unsafe { reload(WIDGET_KIND.as_ptr()) };
        self.last = Some(Instant::now());
    }
}

/// `<App>.app/Contents/Frameworks/<LIBRARY>` for `<App>.app/Contents/MacOS/<exe>`.
fn library_path(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let in_app = macos.ends_with("Contents/MacOS") && contents.parent()?.extension().is_some_and(|e| e == "app");
    let path = contents.join("Frameworks").join(LIBRARY);
    (in_app && path.is_file()).then_some(path)
}

/// Load the helper; it stays loaded for the life of the process.
#[cfg(target_os = "macos")]
fn load(path: &Path) -> Option<ReloadFn> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: plain dlopen/dlsym; the symbol has the `ReloadFn` signature
    // (`WidgetTimelineReload.swift`).
    unsafe {
        let library = libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL);
        let symbol = if library.is_null() {
            std::ptr::null_mut()
        } else {
            libc::dlsym(library, c"token_monitor_reload_widget_timelines".as_ptr())
        };
        if symbol.is_null() {
            let error = libc::dlerror();
            let reason =
                if error.is_null() { "unknown".into() } else { std::ffi::CStr::from_ptr(error).to_string_lossy() };
            eprintln!("[mac-widget] timeline reload helper unavailable: {reason}");
            return None;
        }
        Some(std::mem::transmute::<*mut std::ffi::c_void, ReloadFn>(symbol))
    }
}

#[cfg(not(target_os = "macos"))]
fn load(_: &Path) -> Option<ReloadFn> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reloads_are_throttled_and_a_missing_helper_is_harmless() {
        let now = Instant::now();
        let mut reloader = Reloader { reload: None, last: None };
        assert_eq!(reloader.wait(now), Duration::ZERO, "the first reload runs at once");
        reloader.reload();
        assert!(reloader.last.is_none(), "nothing was reloaded");
        reloader.last = Some(now);
        assert_eq!(reloader.wait(now + Duration::from_secs(10)), Duration::from_secs(20));
        assert_eq!(reloader.wait(now + Duration::from_secs(31)), Duration::ZERO);
    }

    #[test]
    fn the_helper_is_only_taken_from_an_app_bundle() {
        let dir = std::env::temp_dir().join(format!("tm-rs-reload-{}", std::process::id()));
        for (root, found) in [("A.app", true), ("plain", false)] {
            let contents = dir.join(root).join("Contents");
            std::fs::create_dir_all(contents.join("Frameworks")).unwrap();
            let exe = contents.join("MacOS/token-monitor");
            assert_eq!(library_path(&exe), None, "no helper");
            std::fs::write(contents.join("Frameworks").join(LIBRARY), b"not a library").unwrap();
            let path = library_path(&exe);
            assert_eq!(path.is_some(), found);
            assert!(path.as_deref().and_then(load).is_none(), "a broken helper is ignored");
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
