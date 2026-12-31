//! WSL usage (upstream `src/shared/wslUsage.js`, architecture.md "WSL").
//!
//! Windows only and opt-in: after the read-only registry check for the Lxss
//! key, only *running* distros are listed (never start a stopped one, never
//! invoke the install-prompt `wsl.exe` stub), homes under `\\wsl$\<distro>`
//! with a tracked client's data marker are scanned **serially** with
//! `--home`. On other OSes every entry point is a no-op.
//!
//! The engine refreshes WSL only on full ticks and keeps the result frozen
//! (its `wslAnchor`) between them; merge before deriving client status.
//!
//! The host interaction goes through [`WslHost`] so the discovery logic is
//! unit-tested on any OS; [`RealHost`] is the Windows implementation.

/// `SOURCE_MARKERS` from `clientSourceRegistration.js` (home-relative Linux
/// paths, scan order) → tracked client id. Generated from upstream.
pub const WSL_DATA_MARKERS: &[(&str, &str)] = &[
    (".claude/projects", "claude"),
    (".claude/transcripts", "claude"),
    (".codex/sessions", "codex"),
    (".local/share/opencode", "opencode"),
    (".openclaw/agents", "openclaw"),
    (".clawdbot/agents", "openclaw"),
    (".moltbot/agents", "openclaw"),
    (".moldbot/agents", "openclaw"),
    (".local/share/goose/sessions/sessions.db", "goose"),
    (".local/share/Block/goose/sessions/sessions.db", "goose"),
    (".hermes", "hermes"),
    (".kimi/sessions", "kimi"),
    (".kimi-code/sessions", "kimi"),
    (".qwen/projects", "qwen"),
    (".grok/sessions", "grok"),
    (".copilot/otel", "copilot"),
    (".copilot/session-state", "copilot"),
    (".gemini/antigravity-cli/conversations", "antigravity"),
    (".gemini/antigravity/conversations", "antigravity"),
    (".gemini/antigravity-insiders/conversations", "antigravity"),
    (".gemini/tmp", "gemini"),
    (".config/Code/User/globalStorage/saoudrizwan.claude-dev/tasks", "cline"),
    (".vscode-server/data/User/globalStorage/saoudrizwan.claude-dev/tasks", "cline"),
    (".local/share/amp/threads", "amp"),
    (".config/tokscale/amp-cache/threads", "amp"),
    (".pi/agent/sessions", "pi"),
    (".omp/agent/sessions", "omp"),
    (".omo/agent/projects", "senpi"),
    (".omo/memory", "senpi"),
    (".config/Code/User/globalStorage/emptyWindowChatSessions", "copilot"),
    (".omo/agent/sessions", "senpi"),
    (".senpi/agent/sessions", "senpi"),
    (".omo/senpi-task", "senpi"),
    (".local/share/zed/threads/threads.db", "zed"),
    (".local/share/kilo/kilo.db", "kilo"),
    (".config/Code/User/globalStorage/kilocode.kilo-code/tasks", "kilo"),
    ("Library/Application Support/Code/User/globalStorage/kilocode.kilo-code/tasks", "kilo"),
    ("AppData/Roaming/Code/User/globalStorage/kilocode.kilo-code/tasks", "kilo"),
    (".vscode-server/data/User/globalStorage/kilocode.kilo-code/tasks", "kilo"),
    (".commandcode/projects", "commandcode"),
    (".dsh/sessions", "dsh"),
    (".factory/sessions", "droid"),
    (".local/share/mimocode/mimocode.db", "mimo"),
    (".local/share/muse/sessions", "muse"),
    (".zcode/projects", "zcode"),
    (".zcode/cli/db", "zcode"),
    (".kiro/sessions", "kiro"),
    (".local/share/kiro-cli/data.sqlite3", "kiro"),
    (".config/Kiro/User/globalStorage/kiro.kiroagent", "kiro"),
    (".config/kiro/User/globalStorage/kiro.kiroagent", "kiro"),
    (".codebuddy/projects", "codebuddy"),
    (".workbuddy", "workbuddy"),
    (".workbuddy-ai", "workbuddy"),
    (".proma/agent-sessions", "proma"),
    (".proma/sdk-config/sessions", "proma"),
    (".proma/sdk-config/projects", "proma"),
    (".proma-dev/agent-sessions", "proma"),
    (".proma-dev/sdk-config/sessions", "proma"),
    (".proma-dev/sdk-config/projects", "proma"),
    (".lmstudio/server-logs", "lmstudio"),
    (".unsloth/studio/studio.db", "unsloth"),
    (".local/share/devin/cli/sessions.db", "devin"),
    (".local/share/devin/cli/sessions", "devin"),
    ("AppData/Roaming/devin/cli/sessions.db", "devin"),
    ("AppData/Roaming/devin/cli/sessions", "devin"),
    ("Library/Application Support/Devin/User/acp-events", "devin"),
    ("Library/Application Support/Devin/User/acp-messages", "devin"),
    ("Library/Application Support/devin/User/acp-events", "devin"),
    ("Library/Application Support/devin/User/acp-messages", "devin"),
    (".config/Devin/User/acp-events", "devin"),
    (".config/Devin/User/acp-messages", "devin"),
    (".config/devin/User/acp-events", "devin"),
    (".config/devin/User/acp-messages", "devin"),
    ("AppData/Roaming/Devin/User/acp-events", "devin"),
    ("AppData/Roaming/Devin/User/acp-messages", "devin"),
    ("AppData/Roaming/devin/User/acp-events", "devin"),
    ("AppData/Roaming/devin/User/acp-messages", "devin"),
    (".fx/sessions", "fx"),
    (".minimax/v2/sessions", "mcode"),
    (".mavis/v2/sessions", "mcode"),
    (".vibe/logs/session", "mistral"),
    (".prime/agent/sessions", "prime-agent"),
    (".prime/agent/session-artifacts", "prime-agent"),
    (".qoder/projects", "qoder"),
    (".qoder-cn/projects", "qodercn"),
    (".jcode/sessions", "jcode"),
    (".junie/sessions", "junie"),
    (".opencodereview/sessions", "opencodereview"),
    ("Library/Application Support/Claude/local-agent-mode-sessions", "claude"),
    ("Library/Application Support/Claude/claude-code-sessions", "claude"),
    ("Library/Application Support/Claude/IndexedDB/https_claude.ai_0.indexeddb.leveldb", "claude"),
    ("Library/Application Support/Claude/IndexedDB/https_claude.ai_0.indexeddb.blob", "claude"),
    ("AppData/Roaming/Claude/local-agent-mode-sessions", "claude"),
    ("AppData/Roaming/Claude/claude-code-sessions", "claude"),
    ("AppData/Roaming/Claude/IndexedDB/https_claude.ai_0.indexeddb.leveldb", "claude"),
    ("AppData/Roaming/Claude/IndexedDB/https_claude.ai_0.indexeddb.blob", "claude"),
    (".config/Claude/local-agent-mode-sessions", "claude"),
    (".config/Claude/claude-code-sessions", "claude"),
    (".config/Claude/IndexedDB/https_claude.ai_0.indexeddb.leveldb", "claude"),
    (".config/Claude/IndexedDB/https_claude.ai_0.indexeddb.blob", "claude"),
];

use std::time::Duration;

use anyhow::Result;
use serde_json::Value;
use tm_core::UsageSummary;
use tm_core::usage::{merge_periods, period_from_report};

use crate::subprocess::{CancelToken, RunError};
use crate::{CollectOptions, Tokscale};

/// `LXSS_KEY`.
pub const LXSS_KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Lxss";
/// `WSL_EXCLUDED_CLIENTS`: Reasonix's Windows root conflicts with the Linux
/// path inside WSL; CatPaw is fork-only.
pub const WSL_EXCLUDED_CLIENTS: [&str; 2] = ["reasonix", "catpaw"];
/// `execFileSync` timeout for `reg` / `wsl.exe`.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// What discovery needs from the machine.
pub trait WslHost {
    /// Whether this is Windows (`process.platform === 'win32'`).
    fn is_windows(&self) -> bool;
    /// Run a probe with stdin closed; `None` on spawn failure, timeout or a
    /// non-zero exit.
    fn exec(&self, program: &str, args: &[&str]) -> Option<Vec<u8>>;
    fn exists(&self, path: &str) -> bool;
    /// Entry names, `None` when missing or unreadable.
    fn read_dir(&self, path: &str) -> Option<Vec<String>>;
}

/// The real machine. Probes run only on Windows.
#[derive(Debug, Clone, Copy, Default)]
pub struct RealHost;

impl WslHost for RealHost {
    fn is_windows(&self) -> bool {
        cfg!(windows)
    }

    fn exec(&self, program: &str, args: &[&str]) -> Option<Vec<u8>> {
        if !cfg!(windows) {
            return None;
        }
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        let out = crate::subprocess::run(cmd, PROBE_TIMEOUT, &CancelToken::new(), false).ok()?;
        out.success().then_some(out.stdout)
    }

    fn exists(&self, path: &str) -> bool {
        std::path::Path::new(path).exists()
    }

    fn read_dir(&self, path: &str) -> Option<Vec<String>> {
        Some(
            std::fs::read_dir(path)
                .ok()?
                .filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect(),
        )
    }
}

/// `parseRunningWslDistros`: `wsl.exe` prints UTF-16LE by default (UTF-8
/// with `WSL_UTF8=1`); NUL bytes can only come from UTF-16.
pub fn parse_running_distros(output: &[u8]) -> Vec<String> {
    let utf16 = output.contains(&0) || output.starts_with(&[0xff, 0xfe]);
    let text = if utf16 {
        let units: Vec<u16> = output.chunks(2).map(|c| u16::from_le_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(output).into_owned()
    };
    text.split('\n')
        .map(|line| line.trim_end_matches('\r').replace(['\0', '\u{feff}'], "").trim().to_string())
        .filter(|line| !line.is_empty())
        .collect()
}

/// `isWslInstalled`: read-only `reg query` of the Lxss key.
pub fn is_wsl_installed(host: &dyn WslHost) -> bool {
    host.is_windows() && host.exec("reg", &["query", LXSS_KEY]).is_some()
}

/// `listRunningWslDistros`.
pub fn list_running_distros(host: &dyn WslHost) -> Vec<String> {
    if !is_wsl_installed(host) {
        return Vec::new();
    }
    host.exec("wsl.exe", &["--list", "--quiet", "--running"]).map(|o| parse_running_distros(&o)).unwrap_or_default()
}

/// `wslHomePath`.
pub fn wsl_home_path(home: &str, relative: &str) -> String {
    format!("{home}\\{}", relative.replace('/', "\\"))
}

/// `isMcodeProfileDir`.
fn is_mcode_profile_dir(name: &str) -> bool {
    [".minimax", ".mavis"].iter().any(|base| name.len() > base.len() + 1 && name.starts_with(&format!("{base}-")))
}

/// `homeHasData`: tracked-client ids whose marker exists in this home.
pub fn home_has_data(host: &dyn WslHost, home: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let add = |id: &str, ids: &mut Vec<String>| {
        if !ids.iter().any(|i| i == id) {
            ids.push(id.to_string());
        }
    };
    for (rel, client) in WSL_DATA_MARKERS {
        if host.exists(&wsl_home_path(home, rel)) {
            add(client, &mut ids);
        }
    }
    // workspaceStorage is not Copilot-specific: require a chatSessions dir.
    let workspace_root = wsl_home_path(home, ".config/Code/User/workspaceStorage");
    if let Some(workspaces) = host.read_dir(&workspace_root)
        && workspaces.iter().any(|w| host.exists(&format!("{workspace_root}\\{w}\\chatSessions")))
    {
        add("copilot", &mut ids);
    }
    if !ids.iter().any(|i| i == "mcode")
        && let Some(names) = host.read_dir(home)
        && names
            .iter()
            .any(|n| is_mcode_profile_dir(n) && host.exists(&wsl_home_path(home, &format!("{n}/v2/sessions"))))
    {
        add("mcode", &mut ids);
    }
    ids
}

/// `wslUsageHomes`: homes in running distros that hold any client's data.
pub fn wsl_usage_homes(host: &dyn WslHost) -> Vec<String> {
    let mut homes = Vec::new();
    for distro in list_running_distros(host) {
        let home_root = format!(r"\\wsl$\{distro}\home");
        let mut candidates: Vec<String> = host
            .read_dir(&home_root)
            .unwrap_or_default()
            .into_iter()
            .map(|user| format!("{home_root}\\{user}"))
            .collect();
        candidates.push(format!(r"\\wsl$\{distro}\root"));
        homes.extend(candidates.into_iter().filter(|home| !home_has_data(host, home).is_empty()));
    }
    homes
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WslState {
    NotInstalled,
    NotRunning,
    Ok,
}

impl WslState {
    pub fn id(self) -> &'static str {
        match self {
            WslState::NotInstalled => "not-installed",
            WslState::NotRunning => "not-running",
            WslState::Ok => "ok",
        }
    }
}

/// `probeWslState`: cheap readiness probe (no tokscale).
pub fn probe_wsl_state(host: &dyn WslHost) -> WslState {
    if !is_wsl_installed(host) {
        WslState::NotInstalled
    } else if list_running_distros(host).is_empty() {
        WslState::NotRunning
    } else {
        WslState::Ok
    }
}

/// `detectWslClientsAsync`: tracked clients (all when `targets` is `None`)
/// with data in a running distro.
pub fn detect_wsl_clients(host: &dyn WslHost, targets: Option<&[String]>) -> Vec<String> {
    if targets.is_some_and(|t| t.is_empty()) {
        return Vec::new();
    }
    let mut ids: Vec<String> = Vec::new();
    for home in wsl_usage_homes_all(host) {
        for id in home_has_data(host, &home) {
            if targets.is_none_or(|t| t.iter().any(|x| x.eq_ignore_ascii_case(&id))) && !ids.contains(&id) {
                ids.push(id);
            }
        }
    }
    ids
}

/// Every candidate home (with or without data).
fn wsl_usage_homes_all(host: &dyn WslHost) -> Vec<String> {
    let mut homes = Vec::new();
    for distro in list_running_distros(host) {
        let home_root = format!(r"\\wsl$\{distro}\home");
        homes.extend(host.read_dir(&home_root).unwrap_or_default().into_iter().map(|u| format!("{home_root}\\{u}")));
        homes.push(format!(r"\\wsl$\{distro}\root"));
    }
    homes
}

/// The WSL contribution of one full tick.
#[derive(Debug, Clone, Default)]
pub struct WslUsage {
    pub summary: UsageSummary,
    /// Tracked clients with a data marker in a scanned home (marker-based,
    /// independent of whether the parser returned rows).
    pub detected: Vec<String>,
    /// `(home, error)` for homes whose scan failed (logged upstream).
    pub failures: Vec<(String, String)>,
}

/// Base report flags (the collector's scan shape).
fn report_args(tokscale: &Tokscale, projects: bool) -> Vec<String> {
    let group_by = if projects { "client,workspace,session,model" } else { "client,session,model" };
    ["--offline", "--bucket-timezone", tokscale.bucket_time_zone(), "--json", "--group-by", group_by, "--no-spinner"]
        .into_iter()
        .map(String::from)
        .collect()
}

/// `collectWslUsage`: scan every discovered home with `--today`, `--month`
/// and `--since <allTimeSince>`, one subprocess at a time (issue #15), and
/// merge. `clients` are the tracked ids to scan; `tracked` decides which
/// detected markers count. A no-op off Windows. Blocking.
pub fn collect_wsl_usage(
    tokscale: &Tokscale,
    host: &dyn WslHost,
    options: &CollectOptions,
    tracked: &[String],
    cancel: &CancelToken,
) -> Result<WslUsage, RunError> {
    let mut usage = WslUsage::default();
    if cancel.is_cancelled() {
        return Err(RunError::Cancelled);
    }
    if !host.is_windows() {
        return Ok(usage);
    }
    let clients: Vec<String> =
        options.clients.iter().filter(|c| !WSL_EXCLUDED_CLIENTS.contains(&c.as_str())).cloned().collect();
    let (mut today, mut month, mut all_time) = (Vec::new(), Vec::new(), Vec::new());
    for home in wsl_usage_homes(host) {
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        for id in home_has_data(host, &home) {
            if tracked.contains(&id) && !usage.detected.contains(&id) {
                usage.detected.push(id);
            }
        }
        // An empty --client would expand to every client.
        if clients.is_empty() {
            continue;
        }
        let windows: [Vec<String>; 3] =
            [vec!["--today".into()], vec!["--month".into()], vec!["--since".into(), options.all_time_since.clone()]];
        let mut reports: Vec<Value> = Vec::new();
        let mut failed = None;
        for flags in windows {
            if cancel.is_cancelled() {
                return Err(RunError::Cancelled);
            }
            let run = tokscale.run_json_with_filter(&clients, |filter| {
                let mut args = report_args(tokscale, options.projects);
                args.extend(flags.iter().cloned());
                args.extend(["--home".to_string(), home.clone(), "--client".to_string(), filter.to_string()]);
                args
            });
            match run {
                Ok(Some(json)) => reports.push(json),
                Ok(None) => reports.push(Value::Object(Default::default())),
                Err(e) => {
                    failed = Some(e.to_string());
                    break;
                }
            }
        }
        if cancel.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        match failed {
            Some(error) => usage.failures.push((home, error)),
            None => {
                let mut scanned = UsageSummary {
                    today: period_from_report(&reports[0]),
                    month: period_from_report(&reports[1]),
                    all_time: period_from_report(&reports[2]),
                    ..Default::default()
                };
                crate::session_metadata::subagents::count_in_home(std::path::Path::new(&home), &mut scanned);
                today.push(scanned.today);
                month.push(scanned.month);
                all_time.push(scanned.all_time);
            }
        }
    }
    usage.summary = UsageSummary {
        today: merge_periods(&today),
        month: merge_periods(&month),
        all_time: merge_periods(&all_time),
        ..Default::default()
    };
    Ok(usage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    struct FakeHost {
        windows: bool,
        lxss: bool,
        running: Vec<u8>,
        files: Vec<String>,
        dirs: BTreeMap<String, Vec<String>>,
    }

    impl WslHost for FakeHost {
        fn is_windows(&self) -> bool {
            self.windows
        }
        fn exec(&self, program: &str, _args: &[&str]) -> Option<Vec<u8>> {
            match program {
                "reg" => self.lxss.then(Vec::new),
                "wsl.exe" => Some(self.running.clone()),
                _ => None,
            }
        }
        fn exists(&self, path: &str) -> bool {
            self.files.iter().any(|f| f == path) || self.dirs.contains_key(path)
        }
        fn read_dir(&self, path: &str) -> Option<Vec<String>> {
            self.dirs.get(path).cloned()
        }
    }

    fn utf16(text: &str) -> Vec<u8> {
        let mut out = vec![0xff, 0xfe];
        for unit in text.encode_utf16() {
            out.extend(unit.to_le_bytes());
        }
        out
    }

    #[test]
    fn parses_utf16_and_utf8_listings() {
        assert_eq!(parse_running_distros(&utf16("Ubuntu\r\nDebian\r\n")), ["Ubuntu", "Debian"]);
        assert_eq!(parse_running_distros(b"Ubuntu-22.04\n\n"), ["Ubuntu-22.04"]);
        assert!(parse_running_distros(b"").is_empty());
    }

    fn host() -> FakeHost {
        let mut dirs = BTreeMap::new();
        dirs.insert(r"\\wsl$\Ubuntu\home".to_string(), vec!["me".to_string(), "empty".to_string()]);
        dirs.insert(r"\\wsl$\Ubuntu\home\me".to_string(), vec![".minimax-work".to_string()]);
        dirs.insert(
            r"\\wsl$\Ubuntu\home\me\.config\Code\User\workspaceStorage".to_string(),
            vec!["abc".to_string(), "def".to_string()],
        );
        FakeHost {
            windows: true,
            lxss: true,
            running: utf16("Ubuntu\r\n"),
            files: vec![
                r"\\wsl$\Ubuntu\home\me\.claude\projects".into(),
                r"\\wsl$\Ubuntu\home\me\.codex\sessions".into(),
                r"\\wsl$\Ubuntu\home\me\.config\Code\User\workspaceStorage\def\chatSessions".into(),
                r"\\wsl$\Ubuntu\home\me\.minimax-work\v2\sessions".into(),
            ],
            dirs,
        }
    }

    #[test]
    fn discovers_homes_and_clients() {
        let h = host();
        assert_eq!(probe_wsl_state(&h), WslState::Ok);
        assert_eq!(home_has_data(&h, r"\\wsl$\Ubuntu\home\me"), ["claude", "codex", "copilot", "mcode"]);
        assert_eq!(wsl_usage_homes(&h), [r"\\wsl$\Ubuntu\home\me"]);
        assert_eq!(detect_wsl_clients(&h, Some(&["codex".to_string()])), ["codex"]);
    }

    #[test]
    fn gated_by_platform_registry_and_running() {
        let mut h = host();
        h.lxss = false;
        assert_eq!(probe_wsl_state(&h), WslState::NotInstalled);
        assert!(wsl_usage_homes(&h).is_empty());
        let mut h = host();
        h.running = Vec::new();
        assert_eq!(probe_wsl_state(&h), WslState::NotRunning);
        let mut h = host();
        h.windows = false;
        assert_eq!(probe_wsl_state(&h), WslState::NotInstalled);
    }

    #[test]
    fn collect_is_a_noop_off_windows() {
        let mut h = host();
        h.windows = false;
        let t = Tokscale::new("/nonexistent/tokscale".into());
        let usage =
            collect_wsl_usage(&t, &h, &CollectOptions::default(), &["claude".into()], &CancelToken::new()).unwrap();
        assert!(usage.detected.is_empty() && usage.failures.is_empty());
    }

    #[test]
    fn marker_table_matches_upstream_shape() {
        assert_eq!(WSL_DATA_MARKERS.len(), 100);
        assert!(WSL_DATA_MARKERS.contains(&(".local/share/amp/threads", "amp")));
    }
}
