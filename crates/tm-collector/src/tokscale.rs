//! Locating and running the `tokscale` scanner.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, RwLock};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;

use crate::CollectOptions;

/// Group-by used when project tracking is on/off
/// (`TOKSCALE_WORKSPACE_GROUP_BY` / `TOKSCALE_SESSION_GROUP_BY`).
const WORKSPACE_GROUP_BY: &str = "client,workspace,session,model";
const SESSION_GROUP_BY: &str = "client,session,model";
const WINDOW_SCHEMA_VERSION: u64 = 1;
/// `TOKSCALE_UNKNOWN_CLIENT_EXIT_CODE`
const UNKNOWN_CLIENT_EXIT_CODE: i32 = 2;

/// Token Monitor client id → the ids Tokscale scans for it
/// (`tokscaleClientMapping.tokscaleScanClientIds`).
fn scan_client_ids(client: &str) -> &[&str] {
    match client {
        "mistral" => &["vibe"],
        "mimo" => &["micode", "micode-desktop"],
        "devin" => &["devin-cli", "devin-desktop"],
        "antigravity" => &["antigravity", "antigravity-cli", "antigravity-extension"],
        "kilo" => &["kilo", "kilocode"],
        // Cursor merged into Grok (`tm_core::catalog::MERGED_CLIENTS`): a
        // tracked Grok scans the former Cursor usage too.
        "grok" => &["grok", "cursor"],
        _ => &[],
    }
}

pub struct Tokscale {
    bin: PathBuf,
    time_zone: String,
    /// Client ids this binary accepts, learned from a rejection.
    supported: Mutex<Option<Vec<String>>>,
    /// `Some(false)` once the binary rejected `--window`.
    windows: Mutex<Option<bool>>,
    /// Extra environment for every scanner run (`TOKSCALE_EXTRA_DIRS` from
    /// the custom scan paths).
    extra_env: RwLock<Vec<(String, String)>>,
}

impl Tokscale {
    /// Find a scanner: `TOKSCALE_BIN`, the pinned copy shipped inside our own
    /// `.app`, an installed upstream Token Monitor bundle, then `PATH`.
    pub fn locate() -> Option<Self> {
        let bin = std::env::var_os("TOKSCALE_BIN")
            .map(PathBuf::from)
            .filter(|p| p.is_file())
            .or_else(own_bundled)
            .or_else(bundled_candidates)
            .or_else(|| on_path("tokscale"))?;
        Some(Self::new(bin))
    }

    pub fn new(bin: PathBuf) -> Self {
        let time_zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        Self {
            bin,
            time_zone,
            supported: Mutex::new(None),
            windows: Mutex::new(None),
            extra_env: RwLock::new(Vec::new()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.bin
    }

    fn client_filter(&self, clients: &[String]) -> String {
        let supported = self.supported.lock().unwrap();
        let mut ids: Vec<&str> = Vec::new();
        for client in clients {
            let mapped = scan_client_ids(client);
            let candidates: Vec<&str> = if mapped.is_empty() { vec![client.as_str()] } else { mapped.to_vec() };
            for id in candidates {
                let accepted = supported.as_ref().is_none_or(|s| s.iter().any(|k| k == id));
                if accepted && !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids.join(",")
    }

    fn base_args(&self, options: &CollectOptions) -> Vec<String> {
        let group_by = if options.projects { WORKSPACE_GROUP_BY } else { SESSION_GROUP_BY };
        vec![
            "--offline".into(),
            "--bucket-timezone".into(),
            self.time_zone.clone(),
            "--json".into(),
            "--group-by".into(),
            group_by.into(),
            "--no-spinner".into(),
        ]
    }

    /// Run with the client filter, learning the binary's client list from an
    /// unknown-client rejection and retrying once.
    fn run_json(&self, extra: &[String], options: &CollectOptions) -> Result<Value> {
        for attempt in 0..2 {
            let filter = self.client_filter(&options.clients);
            if filter.is_empty() {
                return Ok(Value::Object(Default::default()));
            }
            let mut args = self.base_args(options);
            args.extend(extra.iter().cloned());
            args.push("--client".into());
            args.push(filter);
            // `tokscaleProcess.js`: report scans run below normal priority,
            // with a deadline (`commandTimeoutMs` / `allTimeTimeoutMs`)
            // after which the scanner's process tree is killed.
            let reaches_all_time = extra.iter().any(|a| a == "--since")
                || extra.iter().any(|a| a.starts_with("allTime:") || a.starts_with("all:"));
            let timeout = if reaches_all_time { options.all_time_timeout() } else { options.command_timeout() };
            let mut command = self.command();
            command.args(&args);
            let output = match crate::subprocess::run(command, timeout, &crate::subprocess::CancelToken::new(), true) {
                Ok(output) => output,
                Err(crate::subprocess::RunError::Spawn(e)) => {
                    return Err(anyhow::Error::new(e).context(format!("failed to start {}", self.bin.display())));
                }
                Err(other) => bail!("{other}"),
            };
            if output.code == Some(0) {
                return serde_json::from_slice(&output.stdout).context("tokscale returned malformed JSON");
            }
            let stderr = output.stderr.clone();
            if attempt == 0
                && output.code == Some(UNKNOWN_CLIENT_EXIT_CODE)
                && let Some(values) = possible_client_values(&stderr)
            {
                *self.supported.lock().unwrap() = Some(values);
                continue;
            }
            bail!(TokscaleError { stderr });
        }
        Err(anyhow!("tokscale rejected the client list twice"))
    }

    /// The IANA zone passed as `--bucket-timezone`.
    pub(crate) fn bucket_time_zone(&self) -> &str {
        &self.time_zone
    }

    /// Run a non-report subcommand (e.g. `graph`) whose arguments are built
    /// around the client filter, with the same unknown-client learning and
    /// retry as the report scans. `None` when no tracked client is scannable.
    pub(crate) fn run_json_with_filter(
        &self,
        clients: &[String],
        args_for: impl Fn(&str) -> Vec<String>,
    ) -> Result<Option<Value>> {
        for attempt in 0..2 {
            let filter = self.client_filter(clients);
            if filter.is_empty() {
                return Ok(None);
            }
            let output = crate::subprocess::output_lowered(self.command().args(args_for(&filter)))
                .with_context(|| format!("failed to start {}", self.bin.display()))?;
            if output.status.success() {
                return serde_json::from_slice(&output.stdout).map(Some).context("tokscale returned malformed JSON");
            }
            let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
            if attempt == 0
                && output.status.code() == Some(UNKNOWN_CLIENT_EXIT_CODE)
                && let Some(values) = possible_client_values(&stderr)
            {
                *self.supported.lock().unwrap() = Some(values);
                continue;
            }
            bail!(TokscaleError { stderr });
        }
        Err(anyhow!("tokscale rejected the client list twice"))
    }

    /// Replace the extra scanner environment (custom scan paths). Applies to
    /// every later run, including the side tasks.
    pub fn set_extra_env(&self, env: Vec<(String, String)>) {
        *self.extra_env.write().unwrap_or_else(|e| e.into_inner()) = env;
    }

    pub fn extra_env(&self) -> Vec<(String, String)> {
        self.extra_env.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// `false` once this binary rejected `--window` (serial scans only).
    pub fn windows_supported(&self) -> bool {
        *self.windows.lock().unwrap() != Some(false)
    }

    /// One `--window` run, or `Ok(None)` when the binary has no windowed
    /// mode (never falls back to serial scans: the caller decides).
    pub fn try_scan_windows(
        &self,
        windows: &[(&str, &str, &str)],
        options: &CollectOptions,
    ) -> Result<Option<Vec<Value>>> {
        if !self.windows_supported() {
            return Ok(None);
        }
        let flags: Vec<String> = windows
            .iter()
            .flat_map(|(name, since, until)| ["--window".to_string(), format!("{name}:{since}:{until}")])
            .collect();
        match self.run_json(&flags, options) {
            Ok(json) => read_windows(json, windows).map(Some),
            Err(error) if is_unknown_window_error(&error) => {
                *self.windows.lock().unwrap() = Some(false);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Reports for each `(name, since, until)` window, in order.
    pub fn scan_windows(&self, windows: &[(&str, &str, &str)], options: &CollectOptions) -> Result<Vec<Value>> {
        if *self.windows.lock().unwrap() != Some(false) {
            let flags: Vec<String> = windows
                .iter()
                .flat_map(|(name, since, until)| ["--window".to_string(), format!("{name}:{since}:{until}")])
                .collect();
            match self.run_json(&flags, options) {
                Ok(json) => return read_windows(json, windows),
                Err(error) if is_unknown_window_error(&error) => *self.windows.lock().unwrap() = Some(false),
                Err(error) => return Err(error),
            }
        }
        // Older binaries: serial scans, never parallel (peak CPU/IO).
        windows
            .iter()
            .map(|(name, since, until)| {
                let flags: Vec<String> = match *name {
                    "today" => vec!["--today".into()],
                    "month" => vec!["--month".into()],
                    _ => {
                        let mut f = vec!["--since".to_string(), since.to_string()];
                        if !until.is_empty() {
                            f.extend(["--until".to_string(), until.to_string()]);
                        }
                        f
                    }
                };
                self.run_json(&flags, options)
            })
            .collect()
    }
}

/// Side-task subprocesses (self-sync, pricing, WSL): added for M4 by the
/// self-sync/pricing modules; existing scan methods are unchanged.
impl Tokscale {
    /// A `Command` for this binary with the collector's environment: the CLI's
    /// implicit Cursor desktop import is off, and blank XDG/headless roots are
    /// not inherited (upstream `tokscaleCommand()`).
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(&self.bin);
        cmd.env("TOKSCALE_CURSOR_SKIP_DESKTOP_IMPORT", "1");
        for name in crate::tokscale_config::blank_env_removals() {
            cmd.env_remove(name);
        }
        for (key, value) in self.extra_env.read().unwrap_or_else(|e| e.into_inner()).iter() {
            cmd.env(key, value);
        }
        cmd
    }

    /// Run `tokscale <args>` with a deadline and cancellation (blocking).
    pub fn run_subcommand(
        &self,
        args: &[&str],
        timeout: std::time::Duration,
        cancel: &crate::subprocess::CancelToken,
        kill_tree: bool,
    ) -> std::result::Result<crate::subprocess::ProcessOutput, crate::subprocess::RunError> {
        let mut cmd = self.command();
        cmd.args(args);
        crate::subprocess::run(cmd, timeout, cancel, kill_tree)
    }
}

#[derive(Debug)]
pub struct TokscaleError {
    pub stderr: String,
}

impl std::fmt::Display for TokscaleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let first = self.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("tokscale failed");
        f.write_str(first.trim())
    }
}

impl std::error::Error for TokscaleError {}

fn is_unknown_window_error(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<TokscaleError>()
        .is_some_and(|e| e.stderr.to_lowercase().contains("unexpected argument '--window'"))
}

fn read_windows(json: Value, windows: &[(&str, &str, &str)]) -> Result<Vec<Value>> {
    if json.get("schemaVersion").and_then(Value::as_u64) != Some(WINDOW_SCHEMA_VERSION) {
        bail!("tokscale --window output has an unsupported shape");
    }
    let reports = json.get("windows").and_then(Value::as_object).context("tokscale --window output has no windows")?;
    windows
        .iter()
        .map(|(name, ..)| {
            reports
                .get(*name)
                .filter(|r| r.get("entries").is_some_and(Value::is_array))
                .cloned()
                .with_context(|| format!("tokscale --window output is missing {name}"))
        })
        .collect()
}

/// The enum clap lists after rejecting a `--client` value.
fn possible_client_values(stderr: &str) -> Option<Vec<String>> {
    let start = stderr.find("[possible values:")? + "[possible values:".len();
    let end = start + stderr[start..].find(']')?;
    Some(stderr[start..end].split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect())
}

/// The scanner `scripts/package-macos.sh` puts beside our executable.
fn own_bundled() -> Option<PathBuf> {
    bundled_beside(&std::env::current_exe().ok()?)
}

/// `tokscale` beside `exe`, only inside an `.app/Contents/MacOS` directory: a
/// stray binary next to a development build is not ours.
pub fn bundled_beside(exe: &Path) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let contents = dir.parent()?;
    let app = contents.parent()?;
    let in_app = dir.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app";
    Some(dir.join("tokscale")).filter(|p| in_app && p.is_file())
}

fn bundled_candidates() -> Option<PathBuf> {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if cfg!(target_os = "macos") {
        let rel = format!("Contents/Resources/app.asar.unpacked/node_modules/@tokscale/cli-darwin-{arch}/bin/tokscale");
        candidates.push(PathBuf::from("/Applications/Token Monitor.app").join(&rel));
        if let Some(home) = std::env::var_os("HOME") {
            candidates.push(PathBuf::from(home).join("Applications/Token Monitor.app").join(&rel));
        }
    } else if cfg!(target_os = "windows")
        && let Some(local) = std::env::var_os("LOCALAPPDATA")
    {
        candidates.push(PathBuf::from(local).join(format!(
                "Programs/Token Monitor/resources/app.asar.unpacked/node_modules/@tokscale/cli-win32-{arch}-msvc/bin/tokscale.exe"
            )));
    }
    candidates.into_iter().find(|p| p.is_file())
}

fn on_path(name: &str) -> Option<PathBuf> {
    let exe = if cfg!(windows) { format!("{name}.exe") } else { name.to_string() };
    std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join(&exe)).find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_scanner_is_only_taken_from_an_app_bundle() {
        let root = std::env::temp_dir().join(format!("tm-bundled-{}", std::process::id()));
        let app = root.join("Token Monitor RS.app/Contents/MacOS");
        let bare = root.join("target/release");
        for dir in [&app, &bare] {
            std::fs::create_dir_all(dir).unwrap();
        }
        std::fs::write(bare.join("tokscale"), "x").unwrap();
        assert_eq!(bundled_beside(&bare.join("token-monitor")), None);
        assert_eq!(bundled_beside(&app.join("token-monitor")), None, "not shipped");
        std::fs::write(app.join("tokscale"), "x").unwrap();
        assert_eq!(bundled_beside(&app.join("token-monitor")), Some(app.join("tokscale")));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn parses_clap_possible_values() {
        let stderr =
            "error: invalid value 'x' for '--client <CLIENTS>'\n  [possible values: opencode, claude, codex]\n";
        assert_eq!(possible_client_values(stderr).unwrap(), ["opencode", "claude", "codex"]);
    }

    #[test]
    fn filter_maps_and_drops_unsupported_ids() {
        let t = Tokscale::new(PathBuf::from("/bin/false"));
        *t.supported.lock().unwrap() = Some(vec!["claude".into(), "micode".into()]);
        let clients = vec!["claude".into(), "mimo".into(), "catpaw".into()];
        assert_eq!(t.client_filter(&clients), "claude,micode");
    }

    #[cfg(unix)]
    #[test]
    fn a_scan_past_its_deadline_is_killed() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tm-tokscale-timeout-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let bin = dir.join("tokscale");
        std::fs::write(&bin, "#!/bin/sh\nsleep 30\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let t = Tokscale::new(bin);
        let options = CollectOptions {
            clients: vec!["claude".into()],
            command_timeout_ms: Some(200),
            all_time_timeout_ms: Some(300),
            ..CollectOptions::default()
        };
        let start = std::time::Instant::now();
        let err = t.run_json(&["--today".into()], &options).unwrap_err().to_string();
        assert_eq!(err, "tokscale timed out after 200ms");
        let err = t.run_json(&["--since".into(), "2024-01-01".into()], &options).unwrap_err().to_string();
        assert_eq!(err, "tokscale timed out after 300ms");
        assert!(start.elapsed() < std::time::Duration::from_secs(10));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn all_time_timeout_defaults() {
        let o = CollectOptions::default();
        assert_eq!(o.command_timeout().as_millis(), 120_000);
        if std::env::var_os("TOKEN_MONITOR_ALL_TIME_TIMEOUT_MS").is_none() {
            assert_eq!(o.all_time_timeout().as_millis(), 300_000);
            let long = CollectOptions { command_timeout_ms: Some(600_000), ..CollectOptions::default() };
            assert_eq!(long.all_time_timeout().as_millis(), 600_000);
        }
    }
}
