//! macOS Widget feed (upstream `src/electron/macWidget/` + `bridge.js`):
//! writes the schema-v10 snapshot ([`snapshot`]) into the rewrite's own App
//! Group container, where the WidgetKit extension in `native/macos/` reads
//! it. Inert unless an App Group is configured, exactly like upstream's
//! unpackaged builds.
//!
//! Configuration (the rewrite's own names, so the installed upstream widget
//! and its App Group are never touched):
//! - `TOKEN_MONITOR_RS_APP_GROUP`, else `appGroup` in
//!   `<App>.app/Contents/Resources/token-monitor-rs-widget.json`;
//! - the identifier must have upstream's syntax (`group.<name>` or
//!   `<TEAMID>.<name>`) **and** be rs-namespaced (last segment ends in
//!   `-rs` or is `rs`), e.g. `group.com.example.token-monitor-rs`.
//!
//! Demand markers (`demand.js`): the extension touches `widget-demand` on
//! every timeline request (and `widget-demand-provisional` while a Widget is
//! being placed) beside the snapshot; with neither marker fresh, no snapshot
//! work runs. A lease that appears primes the first snapshot at once.
//!
//! After a changed snapshot [`reload`] asks WidgetKit for new timelines
//! (`reloader.js`). See `native/macos/README.md`.

mod reload;
pub mod snapshot;

use std::path::{Path, PathBuf};
use std::time::Duration;

use gpui_kit::*;
use serde_json::Value;

use crate::app::TokenMonitor;

/// The snapshot file name inside the App Group container.
pub const SNAPSHOT_FILE: &str = "snapshot.json";
/// `WIDGET_DEMAND_MARKER` / `WIDGET_DEMAND_PROVISIONAL_MARKER`.
pub const WIDGET_DEMAND_MARKER: &str = "widget-demand";
pub const WIDGET_DEMAND_PROVISIONAL_MARKER: &str = "widget-demand-provisional";
/// `DEFAULT_DEMAND_LEASE_MS` (72h) / `DEFAULT_PROVISIONAL_LEASE_MS` (10min).
pub const DEMAND_LEASE_MS: u128 = 72 * 60 * 60 * 1000;
pub const PROVISIONAL_LEASE_MS: u128 = 10 * 60 * 1000;
/// The marker check interval. Upstream watches the directory and reconciles
/// every 30s; a stat every 2s gives the same "moments after placement".
const DEMAND_POLL_MS: u64 = 2000;

/// `createMacWidgetDemandState`: whether a Widget is on screen.
pub struct Demand {
    dir: PathBuf,
    /// Fail-open until a probe confirms otherwise.
    installed: bool,
}

impl Demand {
    pub fn new(dir: PathBuf) -> Self {
        let mut demand = Demand { dir, installed: true };
        demand.refresh();
        demand
    }

    /// Age of a marker in ms, `None` when missing; `Err` when unreadable.
    fn age(&self, name: &str) -> std::io::Result<Option<u128>> {
        match std::fs::symlink_metadata(self.dir.join(name)) {
            Ok(meta) => {
                let modified = meta.modified()?;
                Ok(Some(std::time::SystemTime::now().duration_since(modified).map(|d| d.as_millis()).unwrap_or(0)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `refresh()`; returns true when the lease was just acquired
    /// (`onActivation`).
    pub fn refresh(&mut self) -> bool {
        let fresh = match (self.age(WIDGET_DEMAND_MARKER), self.age(WIDGET_DEMAND_PROVISIONAL_MARKER)) {
            (Ok(full), Ok(provisional)) => {
                full.is_some_and(|a| a < DEMAND_LEASE_MS) || provisional.is_some_and(|a| a < PROVISIONAL_LEASE_MS)
            }
            // A broken marker must not read as "no widgets".
            _ => true,
        };
        let activated = fresh && !self.installed;
        if activated {
            eprintln!("[mac-widget] widget demand lease acquired; priming the first snapshot");
        }
        self.installed = fresh;
        activated
    }

    pub fn is_installed(&self) -> bool {
        self.installed
    }
}

/// Debounce between a data change and the write.
const WRITE_DEBOUNCE_MS: u64 = 1500;

/// `validateAppGroupSyntax` + the rewrite's namespace rule.
pub fn valid_app_group(value: &str) -> bool {
    let id = value.trim();
    let segment_ok = |s: &str| {
        !s.is_empty()
            && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            && !s.starts_with('-')
            && !s.ends_with('-')
    };
    let segments: Vec<&str> = id.split('.').collect();
    if segments.len() < 2 || !segments.iter().all(|s| segment_ok(s)) {
        return false;
    }
    let head = segments[0];
    let syntax =
        head == "group" || (head.len() == 10 && head.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()));
    let rest = &segments[1..];
    let last = rest[rest.len() - 1].to_ascii_lowercase();
    syntax && (head != "group" || !rest.is_empty()) && (last == "rs" || last.ends_with("-rs"))
}

/// The configured App Group, if any (`macWidgetConfiguration`).
pub fn configured_app_group() -> Option<String> {
    let from_env = std::env::var("TOKEN_MONITOR_RS_APP_GROUP").ok().map(|s| s.trim().to_string());
    let from_bundle = || {
        let exe = std::env::current_exe().ok()?;
        let resources = exe.parent()?.parent()?.join("Resources").join("token-monitor-rs-widget.json");
        let config: Value = serde_json::from_slice(&std::fs::read(resources).ok()?).ok()?;
        config["appGroup"].as_str().map(|s| s.trim().to_string())
    };
    let group = from_env.filter(|s| !s.is_empty()).or_else(from_bundle)?;
    if valid_app_group(&group) {
        Some(group)
    } else {
        eprintln!("[mac-widget] ignoring App Group {group:?}: needs group.<name> / <TEAMID>.<name> ending in -rs");
        None
    }
}

/// `resolveMacAppGroupContainerPath`: ask `NSFileManager` for the container.
#[cfg(target_os = "macos")]
pub fn container_path(app_group: &str) -> Option<PathBuf> {
    use objc2::msg_send;
    use objc2::runtime::AnyObject;
    use objc2_foundation::NSString;
    unsafe {
        let manager: *mut AnyObject = msg_send![objc2::class!(NSFileManager), defaultManager];
        if manager.is_null() {
            return None;
        }
        let id = NSString::from_str(app_group);
        let url: *mut AnyObject = msg_send![manager, containerURLForSecurityApplicationGroupIdentifier: &*id];
        if url.is_null() {
            return None;
        }
        let path: *const std::ffi::c_char = msg_send![url, fileSystemRepresentation];
        if path.is_null() {
            return None;
        }
        let path = std::ffi::CStr::from_ptr(path).to_string_lossy().into_owned();
        (!path.trim().is_empty()).then(|| PathBuf::from(path))
    }
}

#[cfg(not(target_os = "macos"))]
pub fn container_path(_: &str) -> Option<PathBuf> {
    None
}

/// `writeMacWidgetSnapshot`: compare with the file on disk
/// (`macWidgetSnapshotNeedsWrite`), then write a 0600 temp file, fsync and
/// rename it over the snapshot. `Ok(false)` = unchanged.
pub fn write_snapshot(path: &Path, snapshot: &Value, now: chrono::DateTime<chrono::Utc>) -> std::io::Result<bool> {
    let previous: Option<Value> = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok());
    if !snapshot::needs_write(snapshot, previous.as_ref(), now) {
        return Ok(false);
    }
    let dir = path.parent().ok_or_else(|| std::io::Error::other("no snapshot directory"))?;
    std::fs::create_dir_all(dir)?;
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|e| std::io::Error::other(e.to_string()))?;
    let tmp = path.with_extension(format!(
        "json.{}.{}.tmp",
        std::process::id(),
        nonce.iter().map(|b| format!("{b:02x}")).collect::<String>()
    ));
    let text = format!("{}\n", serde_json::to_string(snapshot).map_err(std::io::Error::other)?);
    let result = (|| {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&tmp)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(true)
}

/// The snapshot input from the app's current state.
pub fn snapshot_of(m: &TokenMonitor, now: chrono::DateTime<chrono::Utc>) -> Value {
    let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
    let (code, rate) = tm_core::currency::active();
    let a = &m.settings.appearance;
    let input = snapshot::Input {
        today: &m.summary.today,
        month: &m.summary.month,
        all_time: &m.summary.all_time,
        providers: &limits.providers,
        history: m.trends.history.as_ref(),
        updated_at: m.collected_at.map(|t| t.with_timezone(&chrono::Utc)),
        stale: false,
        presentation: snapshot::Presentation {
            currency_code: code.to_string(),
            currency_rate: rate,
            compact_numbers: a.show_compact_total_tokens,
            compact_token_units: a.compact_token_units.clone(),
            locale: m.settings.language.clone(),
            custom_theme: !a.theme_colors.is_empty(),
        },
        // `macWidgetActiveCodexAccount`: this machine's live Codex row.
        active_codex_account: m
            .limits
            .summary
            .providers
            .iter()
            .find(|p| p.provider == "codex" && p.source_device_id.is_empty())
            .map(|p| (p.account_key.clone(), p.account_email.clone())),
        now,
    };
    snapshot::build(&input)
}

struct MacWidgetGlobal(#[allow(dead_code)] Entity<MacWidget>);
impl Global for MacWidgetGlobal {}

/// Start the feed when an App Group is configured (hook in `main.rs`).
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    if !cfg!(target_os = "macos") || crate::native::driver_session() {
        return;
    }
    let Some(group) = configured_app_group() else { return };
    let Some(path) = container_path(&group).map(|d| d.join(SNAPSHOT_FILE)) else {
        eprintln!("[mac-widget] no container for {group}");
        return;
    };
    eprintln!("[mac-widget] snapshot → {}", path.display());
    let feed = cx.new(|cx| MacWidget::new(monitor, path, cx));
    cx.set_global(MacWidgetGlobal(feed));
}

struct MacWidget {
    path: PathBuf,
    demand: Demand,
    pending: Option<Task<()>>,
    reloader: reload::Reloader,
    /// A throttled reload waiting for its turn.
    trailing_reload: Option<Task<()>>,
    _observe: Subscription,
    _demand_poll: Task<()>,
}

impl MacWidget {
    fn new(monitor: &Entity<TokenMonitor>, path: PathBuf, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(monitor, |this, monitor, cx| this.schedule(monitor.downgrade(), cx));
        let weak = monitor.downgrade();
        let demand_poll = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(DEMAND_POLL_MS)).await;
                let alive = this.update(cx, |this, cx| {
                    if this.demand.refresh() {
                        this.schedule(weak.clone(), cx);
                    }
                });
                if alive.is_err() {
                    break;
                }
            }
        });
        let demand = Demand::new(path.parent().map(Path::to_path_buf).unwrap_or_default());
        let mut this = MacWidget {
            path,
            demand,
            pending: None,
            reloader: reload::Reloader::from_bundle(),
            trailing_reload: None,
            _observe: observe,
            _demand_poll: demand_poll,
        };
        this.schedule(monitor.downgrade(), cx);
        this
    }

    fn schedule(&mut self, monitor: WeakEntity<TokenMonitor>, cx: &mut Context<Self>) {
        // No Widget on screen: skip the whole snapshot pipeline.
        if self.pending.is_some() || !self.demand.is_installed() {
            return;
        }
        let path = self.path.clone();
        self.pending = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(WRITE_DEBOUNCE_MS)).await;
            let now = chrono::Utc::now();
            let Ok(snapshot) = monitor.read_with(cx, |m, _| (!m.scanner_missing()).then(|| snapshot_of(m, now))) else {
                return;
            };
            let Some(snapshot) = snapshot else {
                this.update(cx, |this, _| this.pending = None).ok();
                return;
            };
            let written = cx.background_executor().spawn(async move { write_snapshot(&path, &snapshot, now) }).await;
            let changed = written.unwrap_or_else(|err| {
                eprintln!("[mac-widget] snapshot write failed: {err}");
                false
            });
            this.update(cx, |this, cx| {
                this.pending = None;
                if changed {
                    this.request_reload(cx);
                }
            })
            .ok();
        }));
    }

    /// `requestMacWidgetReload`: at once, or when the interval since the last
    /// reload is over (one trailing request covers every change until then).
    fn request_reload(&mut self, cx: &mut Context<Self>) {
        if self.trailing_reload.is_some() {
            return;
        }
        let wait = self.reloader.wait(std::time::Instant::now());
        if wait.is_zero() {
            self.reloader.reload();
            return;
        }
        self.trailing_reload = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, _| {
                this.trailing_reload = None;
                this.reloader.reload();
            })
            .ok();
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn app_group_must_be_valid_and_rs_namespaced() {
        assert!(valid_app_group("group.com.example.token-monitor-rs"));
        assert!(valid_app_group("ABCDE12345.token-monitor.rs"));
        assert!(!valid_app_group("group.com.javis603.token-monitor"), "upstream-style group");
        assert!(!valid_app_group("com.example.token-monitor-rs"), "no group. / team prefix");
        assert!(!valid_app_group("group.-rs"));
        assert!(!valid_app_group(""));
    }

    #[::core::prelude::v1::test]
    fn demand_markers_gate_and_activate() {
        let dir = std::env::temp_dir().join(format!("tm-rs-demand-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut demand = Demand::new(dir.clone());
        assert!(!demand.is_installed(), "no markers: no widget");
        std::fs::write(dir.join(WIDGET_DEMAND_PROVISIONAL_MARKER), b"").unwrap();
        assert!(demand.refresh(), "a fresh lease activates");
        assert!(demand.is_installed());
        assert!(!demand.refresh(), "activation fires once");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[::core::prelude::v1::test]
    fn writes_atomically_and_skips_unchanged() {
        let dir = std::env::temp_dir().join(format!("tm-rs-widget-{}", std::process::id()));
        let path = dir.join(SNAPSHOT_FILE);
        let f = snapshot::tests::fixture();
        let input = snapshot::tests::input(&f);
        let s = snapshot::build(&input);
        assert!(write_snapshot(&path, &s, input.now).unwrap());
        assert!(!write_snapshot(&path, &s, input.now).unwrap(), "unchanged");
        let back: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(back["schemaVersion"], 10);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // `TM_WIDGET_FIXTURE_OUT=<file>` keeps a copy for the Swift decoder check
        // (`native/macos/scripts/verify-snapshot.sh`).
        if let Some(out) = std::env::var_os("TM_WIDGET_FIXTURE_OUT") {
            std::fs::copy(&path, out).unwrap();
        }
        let leftovers = std::fs::read_dir(&dir).unwrap().count();
        assert_eq!(leftovers, 1, "no temp files left");
        std::fs::remove_dir_all(&dir).ok();
    }
}
