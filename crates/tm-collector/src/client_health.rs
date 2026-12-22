//! Per-client diagnostics: why a tracked tool shows the number it shows.
//!
//! Port of upstream `src/shared/clientHealth.js` (the closed enums,
//! `deriveClientOverall`, `deriveLegacyClientStatus`), the probe half of
//! `clientSources.js` (`clientSourceRoots` with its stable check ids) and
//! `clientSourceObservations.js` (`clientSourceChecks`), plus the
//! collector's `deriveClientStatus`, `clientActivityDaysFromHistory`,
//! `mergeClientActivityDays` and `deriveClientHealth`
//! (`collector.js:1897–2122`).
//!
//! Wire rules kept from upstream: no paths and no stderr leave this module —
//! a source root is identified by its id from [`CLIENT_SOURCE_CHECK_IDS`]
//! and a failed self-sync by stage / detail / exit codes; every tracked
//! client sends the same fixed core; detail is attached only to clients that
//! are not healthy.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Map, Value, json};
use tm_core::history::History;
use tm_core::usage::{Period, normalize_client_name};

use crate::selfsync::{SelfSyncKind, SelfSyncThrottle, SyncState};
use crate::tokscale_config::Platform;

/// `CLIENT_HEALTH_VERSION`.
pub const CLIENT_HEALTH_VERSION: u64 = 1;
/// `MAX_DIAGNOSTICS_PER_CLIENT`.
pub const MAX_DIAGNOSTICS_PER_CLIENT: usize = 4;
/// `ANTIGRAVITY_ACP_SOURCE_ID`.
pub const ANTIGRAVITY_ACP_SOURCE_ID: &str = "t3-antigravity-acp";

/// `CLIENT_SOURCE_CHECK_IDS`.
pub const CLIENT_SOURCE_CHECK_IDS: &[&str] = &[
    "wsl-home",
    "amp-threads",
    "antigravity-cli-data",
    "antigravity-extension-data",
    "antigravity-ide-source",
    "augment-sessions",
    "catpaw-data",
    "catpaw-db",
    "cherrystudio-db",
    "cherrystudio-transcripts",
    "claude-desktop-cache",
    "claude-desktop-transcripts",
    "claude-projects",
    "claude-transcripts",
    "cline-cli-sessions",
    "cline-tasks",
    "codebuddy-extension-logs",
    "codebuddy-projects",
    "codex-sessions",
    "commandcode-projects",
    "custom-scan-path",
    "copilot-data",
    "copilot-otel",
    "copilot-otel-exporter",
    "copilot-session-store",
    "copilot-session-state",
    "devin-cli-db",
    "devin-cli-sessions",
    "devin-desktop-acp",
    "droid-sessions",
    "dsh-sessions",
    "fx-sessions",
    "gemini-sessions",
    "goose-db",
    "grok-sessions",
    "grok-unified-log",
    "hermes-home",
    "hermes-profile",
    "jcode-sessions",
    "junie-sessions",
    "kilo-db",
    "kilocode-tasks",
    "kimi-code-sessions",
    "kimi-sessions",
    "kiro-cli-data",
    "kiro-ide-globalstorage",
    "kiro-sessions",
    "lmstudio-server-logs",
    "mcode-sessions",
    "mimocode-data",
    "mimocode-orca-data",
    "mistral-sessions",
    "muse-sessions",
    "omp-sessions",
    "opencode-data",
    "opencodereview-sessions",
    "openclaw-agents",
    "pi-sessions",
    "prime-agent-artifacts",
    "prime-agent-sessions",
    "proma-sessions",
    "qoder-projects",
    "qodercn-db",
    "qodercn-projects",
    "reasonix-stats",
    "qwen-projects",
    "raven-telemetry",
    "senpi-omo-memory",
    "senpi-omo-sessions",
    "senpi-sessions",
    "senpi-task-children",
    "tokscale-antigravity-cache",
    "t3-antigravity-acp",
    "tokscale-cursor-cache",
    "unsloth-db",
    "vscode-empty-window-sessions",
    "vscode-workspace-storage",
    "workbuddy-projects",
    "zcode-cli-db",
    "zcode-projects",
    "zed-threads",
];

/// `CLIENT_HEALTH_DIAGNOSTIC_CODES`.
pub const CLIENT_HEALTH_DIAGNOSTIC_CODES: &[&str] = &[
    "source-missing",
    "sync-failed",
    "sync-timeout",
    "sync-spawn-failed",
    "sync-exit-error",
    "sync-lock-present",
    "no-usage-observed",
    "wsl-detected-no-data",
];

/// Where the probes resolve: the user's home, the process environment and
/// the target platform (injectable so tests state the filesystem).
#[derive(Debug, Clone)]
pub struct HealthEnv {
    pub home: PathBuf,
    pub vars: BTreeMap<String, String>,
    pub platform: Platform,
    pub cwd: PathBuf,
}

impl HealthEnv {
    pub fn current() -> Option<Self> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
        Some(Self {
            home,
            vars: std::env::vars().collect(),
            platform: Platform::host(),
            cwd: std::env::current_dir().unwrap_or_default(),
        })
    }

    fn var(&self, key: &str) -> Option<&str> {
        self.vars.get(key).map(String::as_str)
    }

    /// `nonBlankEnvPath`.
    fn non_blank(&self, key: &str, fallback: PathBuf) -> PathBuf {
        self.var(key).filter(|v| !v.trim().is_empty()).map(PathBuf::from).unwrap_or(fallback)
    }

    fn non_blank_opt(&self, key: &str) -> Option<PathBuf> {
        self.var(key).filter(|v| !v.trim().is_empty()).map(PathBuf::from)
    }

    /// `tokscaleHomeDir`.
    fn tokscale_home(&self) -> PathBuf {
        let env = |k: &str| self.var(k).map(String::from);
        crate::tokscale_config::home_dir_from(&env, &self.home, self.platform)
    }

    /// `tokscaleConfigDir`.
    fn tokscale_config(&self) -> PathBuf {
        let env = |k: &str| self.var(k).map(String::from);
        crate::tokscale_config::config_dir_from(&env, &self.home, self.platform)
    }

    /// `xdgDataHome`.
    fn xdg_data(&self, home: &Path) -> PathBuf {
        self.non_blank("XDG_DATA_HOME", home.join(".local").join("share"))
    }

    fn app_data(&self) -> PathBuf {
        self.non_blank("APPDATA", self.home.join("AppData").join("Roaming"))
    }
}

/// One probed root (`clientSourceRoots` entry).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckRoot {
    pub id: &'static str,
    pub dir: PathBuf,
    /// An exact file source; existence is the file's.
    pub source_path: Option<PathBuf>,
    pub optional: bool,
    pub custom: bool,
}

fn root(id: &'static str, dir: PathBuf) -> CheckRoot {
    CheckRoot { id, dir, source_path: None, optional: false, custom: false }
}

fn file_root(id: &'static str, dir: PathBuf, file: PathBuf) -> CheckRoot {
    CheckRoot { id, dir, source_path: Some(file), optional: false, custom: false }
}

fn optional(mut r: CheckRoot) -> CheckRoot {
    r.optional = true;
    r
}

fn dir_exists(dir: &Path) -> bool {
    std::fs::metadata(dir).is_ok_and(|m| m.is_dir())
}

fn file_exists(file: &Path) -> bool {
    std::fs::metadata(file).is_ok_and(|m| m.is_file())
}

fn sorted_dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .map(|it| it.flatten().filter_map(|e| e.file_name().into_string().ok()).collect())
        .unwrap_or_default();
    names.sort();
    names
}

fn dedup_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `simpleHostSourceRoots`: the markers with a `hostCheckId`.
fn simple_host_roots(client: &str, home: &Path) -> Vec<CheckRoot> {
    const MARKERS: &[(&str, &str, &str)] = &[
        ("qwen", ".qwen/projects", "qwen-projects"),
        ("pi", ".pi/agent/sessions", "pi-sessions"),
        ("omp", ".omp/agent/sessions", "omp-sessions"),
        ("senpi", ".omo/memory", "senpi-omo-memory"),
        ("senpi", ".omo/agent/sessions", "senpi-omo-sessions"),
        ("senpi", ".senpi/agent/sessions", "senpi-sessions"),
        ("senpi", ".omo/senpi-task", "senpi-task-children"),
        ("commandcode", ".commandcode/projects", "commandcode-projects"),
        ("droid", ".factory/sessions", "droid-sessions"),
        ("fx", ".fx/sessions", "fx-sessions"),
        ("junie", ".junie/sessions", "junie-sessions"),
        ("opencodereview", ".opencodereview/sessions", "opencodereview-sessions"),
        ("augment", ".augment/sessions", "augment-sessions"),
    ];
    let mut roots: Vec<CheckRoot> = MARKERS
        .iter()
        .filter(|(c, _, _)| *c == client)
        .map(|(_, marker, id)| root(id, marker.split('/').fold(home.to_path_buf(), |p, s| p.join(s))))
        .collect();
    if client == "claude" {
        // CLAUDE_DESKTOP_SOURCES.
        for app in ["Library/Application Support/Claude", "AppData/Roaming/Claude", ".config/Claude"] {
            let base = app.split('/').fold(home.to_path_buf(), |p, s| p.join(s));
            for lane in ["local-agent-mode-sessions", "claude-code-sessions"] {
                roots.push(root("claude-desktop-transcripts", base.join(lane)));
            }
            for ext in ["leveldb", "blob"] {
                roots.push(root(
                    "claude-desktop-cache",
                    base.join("IndexedDB").join(format!("https_claude.ai_0.indexeddb.{ext}")),
                ));
            }
        }
    }
    roots
}

/// `tokscaleHeadlessRoots`: `(dir, optional)`.
fn headless_roots(env: &HealthEnv) -> Vec<(PathBuf, bool)> {
    if let Some(dir) = env.non_blank_opt("TOKSCALE_HEADLESS_DIR") {
        return vec![(dir, false)];
    }
    vec![
        (env.home.join(".config/tokscale/headless"), true),
        (env.home.join("Library/Application Support/tokscale/headless"), true),
    ]
}

/// `resolveHermesHome`.
fn hermes_home(env: &HealthEnv) -> PathBuf {
    if let Some(dir) = env.var("HERMES_HOME").map(str::trim).filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    let dot = env.home.join(".hermes");
    if dot.join("state.db").exists() {
        return dot;
    }
    if env.platform == Platform::Windows {
        let local = env.var("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| env.home.join("AppData/Local"));
        let native = local.join("hermes");
        if native.join("state.db").exists() {
            return native;
        }
    }
    dot
}

/// `discoverHermesProfileScanPaths`.
fn hermes_profiles(hermes: &Path) -> Vec<PathBuf> {
    let profiles = hermes.join("profiles");
    let mut out: Vec<PathBuf> = std::fs::read_dir(&profiles)
        .map(|it| {
            it.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|p| p.join("state.db").exists())
                .collect()
        })
        .unwrap_or_default();
    out.sort();
    out
}

/// `primeAgentSessionRoots`.
fn prime_agent_roots(home: &Path, env: &HealthEnv) -> [PathBuf; 2] {
    let expand = |v: &str| -> PathBuf {
        if v == "~" {
            home.to_path_buf()
        } else if let Some(rest) = v.strip_prefix("~/") {
            home.join(rest)
        } else {
            PathBuf::from(v)
        }
    };
    let with_artifacts = |s: PathBuf| {
        let parent = s.parent().map(Path::to_path_buf).unwrap_or_default();
        [s, parent.join("session-artifacts")]
    };
    if let Some(o) = env.var("PRIME_AGENT_SESSION_DIR").or(env.var("PRIME_AGENT_CODING_AGENT_SESSION_DIR"))
        && !o.is_empty()
    {
        return with_artifacts(expand(o));
    }
    let agent_dir = env
        .var("PRIME_AGENT_CODING_AGENT_DIR")
        .filter(|v| !v.is_empty())
        .map(expand)
        .unwrap_or_else(|| home.join(".prime/agent"));
    let mut session_dir: Option<Option<String>> = None;
    for file in [agent_dir.join("settings.json"), env.cwd.join(".prime/agent/settings.json")] {
        if let Some(settings) = std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            match settings.get("sessionDir") {
                Some(Value::Null) => session_dir = Some(None),
                Some(Value::String(s)) => session_dir = Some(Some(s.clone())),
                _ => {}
            }
        }
    }
    match session_dir {
        Some(Some(s)) if s.is_empty() => [env.cwd.clone(), env.cwd.join("session-artifacts")],
        Some(Some(s)) => with_artifacts(expand(&s)),
        _ => [agent_dir.join("sessions"), agent_dir.join("session-artifacts")],
    }
}

/// `gooseSessionFiles`.
fn goose_files(env: &HealthEnv, tokscale_home: &Path) -> Vec<PathBuf> {
    if let Some(root) = env.var("GOOSE_PATH_ROOT").filter(|r| Path::new(r).is_absolute()) {
        return vec![Path::new(root).join("data/sessions/sessions.db")];
    }
    let mut files = Vec::new();
    if env.platform == Platform::Windows {
        if let Some(app) = env.var("APPDATA").filter(|v| !v.is_empty()) {
            files.push(Path::new(app).join("Block/goose/data/sessions/sessions.db"));
        } else {
            let roaming = env.home.join("AppData/Roaming");
            let desktop = env.var("HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or(env.home.clone());
            files.push(roaming.join("Block/goose/data/sessions/sessions.db"));
            files.push(desktop.join("AppData/Roaming/Block/goose/data/sessions/sessions.db"));
        }
    }
    files.push(env.xdg_data(tokscale_home).join("goose/sessions/sessions.db"));
    files.push(tokscale_home.join("Library/Application Support/goose/sessions/sessions.db"));
    files.push(tokscale_home.join("Library/Application Support/Block/goose/sessions/sessions.db"));
    files.push(tokscale_home.join(".local/share/Block/goose/sessions/sessions.db"));
    dedup_paths(files)
}

/// `orcaUserDataDirs`.
fn orca_dirs(env: &HealthEnv) -> Vec<PathBuf> {
    let mut homes = vec![env.tokscale_home()];
    if homes[0] != env.home {
        homes.push(env.home.clone());
    }
    let mut roots: Vec<PathBuf> = homes
        .iter()
        .flat_map(|h| {
            [h.join("AppData/Roaming/orca"), h.join("Library/Application Support/orca"), h.join(".config/orca")]
        })
        .collect();
    let base = match env.platform {
        Platform::Windows => env.var("APPDATA"),
        Platform::Other => env.var("XDG_CONFIG_HOME"),
        Platform::Mac => None,
    };
    if let Some(b) = base.filter(|b| Path::new(b).is_absolute()) {
        roots.push(Path::new(b).join("orca"));
    }
    if let Some(o) = env.var("ORCA_USER_DATA_PATH").filter(|o| Path::new(o).is_absolute()) {
        roots.push(PathBuf::from(o));
    }
    dedup_paths(roots)
}

fn push_existing_canonical(dir: PathBuf, out: &mut Vec<PathBuf>, seen: &mut Vec<PathBuf>) {
    if !dir_exists(&dir) {
        return;
    }
    let canonical = std::fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
    if !seen.contains(&canonical) {
        out.push(dir);
    }
    seen.push(canonical);
}

/// `discoverOrcaOpenCodeDataDirs`.
fn orca_opencode_dirs(env: &HealthEnv) -> Vec<PathBuf> {
    let (mut out, mut seen) = (Vec::new(), Vec::new());
    for orca in orca_dirs(env) {
        let accounts = orca.join("managed-data-accounts/opencode");
        for account in sorted_dir_names(&accounts) {
            push_existing_canonical(accounts.join(account).join("data/opencode"), &mut out, &mut seen);
        }
    }
    out
}

/// `discoverAntigravityAcpPaths`.
fn antigravity_acp_paths(env: &HealthEnv) -> Vec<PathBuf> {
    let mut homes = vec![env.tokscale_home()];
    if homes[0] != env.home {
        homes.push(env.home.clone());
    }
    let explicit = env.non_blank_opt("GEMINI_CLI_HOME");
    let direct = dedup_paths(
        homes
            .iter()
            .map(|h| explicit.clone().unwrap_or_else(|| h.join(".gemini")).join("antigravity-acp/conversations"))
            .collect(),
    );
    let t3 = |h: &Path| -> PathBuf {
        env.var("T3CODE_HOME")
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(|v| v.strip_prefix("~/").map(|r| h.join(r)).unwrap_or_else(|| PathBuf::from(v)))
            .unwrap_or_else(|| h.join(".t3"))
    };
    let mut layouts: Vec<(PathBuf, &[&str])> = dedup_paths(homes.iter().map(|h| t3(h)).collect())
        .into_iter()
        .map(|d| (d.join("userdata/providers/antigravity"), &["antigravity-acp", "conversations"][..]))
        .collect();
    for orca in orca_dirs(env) {
        for container in ["agy-sessions", "antigravity-chat"] {
            layouts.push((orca.join(container), &["conversations"][..]));
        }
    }
    let (mut out, mut seen) = (Vec::new(), Vec::new());
    for dir in direct {
        push_existing_canonical(dir, &mut out, &mut seen);
    }
    for (root, suffix) in layouts {
        for profile in sorted_dir_names(&root) {
            let dir = suffix.iter().fold(root.join(profile), |p, s| p.join(s));
            push_existing_canonical(dir, &mut out, &mut seen);
        }
    }
    out
}

/// `additionalAntigravityExtensionDirs`.
fn antigravity_extension_dirs(env: &HealthEnv) -> Vec<PathBuf> {
    let home = env.tokscale_home();
    let base = home.join(".gemini");
    let mut dirs = Vec::new();
    if home != env.home {
        dirs.push(base.join("antigravity/conversations"));
    }
    for app in ["antigravity-ide", "antigravity-insiders"] {
        dirs.push(base.join(app).join("conversations"));
    }
    if let Some(configured) = env.non_blank_opt("GEMINI_CLI_HOME") {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if canon(&configured) != canon(&base) {
            for app in ["antigravity", "antigravity-ide", "antigravity-insiders"] {
                dirs.push(configured.join(app).join("conversations"));
            }
        }
    }
    dirs
}

/// `antigravityCliDataDir`.
pub fn antigravity_cli_data_dir(env: &HealthEnv) -> PathBuf {
    env.non_blank("GEMINI_CLI_HOME", env.home.join(".gemini")).join("antigravity-cli/conversations")
}

/// `antigravityDataRoots` (`ANTIGRAVITY_DATA_ROOTS`).
pub fn antigravity_data_roots(home: &Path) -> Vec<PathBuf> {
    ["antigravity", "antigravity-ide", "antigravity-backup"].iter().map(|n| home.join(".gemini").join(n)).collect()
}

/// `senpiTopology(...).roots`.
fn senpi_roots(home: &Path, env: &HealthEnv) -> Vec<CheckRoot> {
    let sessions = env
        .non_blank_opt("SENPI_CODING_AGENT_DIR")
        .map(|d| d.join("sessions"))
        .unwrap_or_else(|| home.join(".senpi/agent/sessions"));
    let mut roots = vec![
        root("senpi-sessions", sessions),
        root("senpi-omo-sessions", home.join(".omo/agent/sessions")),
        root("senpi-omo-memory", home.join(".omo/memory")),
    ];
    let mut task_dirs = vec![home.join(".omo/senpi-task/children")];
    let projects = home.join(".omo/agent/projects");
    for name in sorted_dir_names(&projects) {
        let children = projects.join(name).join("senpi-task/children");
        if dir_exists(&children) {
            task_dirs.push(children);
        }
    }
    task_dirs.sort();
    task_dirs.dedup();
    roots.extend(task_dirs.into_iter().map(|d| root("senpi-task-children", d)));
    if let Some(extra) = env.non_blank_opt("SENPI_CODING_AGENT_SESSION_DIR") {
        roots.push(root("senpi-sessions", extra));
    }
    roots
}

/// `catpawDataSources` (macOS / Windows only).
fn catpaw_roots(env: &HealthEnv) -> Vec<CheckRoot> {
    let support = match env.platform {
        Platform::Mac => env.tokscale_home().join("Library/Application Support"),
        Platform::Windows => env.tokscale_home().join("AppData/Roaming"),
        Platform::Other => return Vec::new(),
    };
    let dirs: Vec<PathBuf> = ["catpaw-moon", "catpaw-overseas"].iter().map(|e| support.join(e)).collect();
    let mut dbs: Vec<PathBuf> = dirs
        .iter()
        .flat_map(|d| {
            sorted_dir_names(d).into_iter().filter(|n| catpaw_database_name(n)).map(|n| d.join(n)).collect::<Vec<_>>()
        })
        .collect();
    dbs.sort();
    let mut roots: Vec<CheckRoot> = dirs.into_iter().map(|d| root("catpaw-data", d)).collect();
    roots.extend(
        dbs.into_iter().map(|f| file_root("catpaw-db", f.parent().map(Path::to_path_buf).unwrap_or_default(), f)),
    );
    roots
}

fn catpaw_database_name(name: &str) -> bool {
    name.strip_prefix("catpaw-memory-").and_then(|r| r.strip_suffix(".db")).is_some_and(|scope| {
        !scope.is_empty() && scope != "anon" && scope.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

/// `mcodeSessionDirs`.
fn mcode_session_dirs(env: &HealthEnv, home: &Path) -> Vec<PathBuf> {
    for key in ["MINIMAX_DATA_DIR", "MAVIS_DATA_DIR"] {
        if let Some(v) = env.var(key).map(str::trim).filter(|v| !v.is_empty()) {
            return vec![Path::new(v).join("v2/sessions")];
        }
    }
    let bases = [".minimax", ".mavis"];
    let mut profiles: Vec<String> = std::fs::read_dir(home)
        .map(|it| {
            it.flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| bases.iter().any(|b| n.starts_with(&format!("{b}-")) && n.len() > b.len() + 1))
                .collect()
        })
        .unwrap_or_default();
    profiles.sort();
    let mut seen: Vec<PathBuf> = Vec::new();
    bases
        .iter()
        .map(|s| s.to_string())
        .chain(profiles)
        .map(|n| home.join(n))
        .filter(|d| {
            let key = std::fs::canonicalize(d).unwrap_or_else(|_| d.clone());
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .map(|d| d.join("v2/sessions"))
        .collect()
}

/// `devinCliDbDirs` / `devinDesktopAcpDirs`.
fn devin_dirs(env: &HealthEnv, home: &Path) -> (Vec<PathBuf>, Vec<PathBuf>) {
    let xdg = env.non_blank("XDG_DATA_HOME", home.join(".local/share"));
    let mut cli = vec![xdg.join("devin/cli")];
    if env.platform == Platform::Windows
        && let Some(app) = env.non_blank_opt("APPDATA")
    {
        cli.push(app.join("devin/cli"));
    }
    cli.push(home.join("AppData/Roaming/devin/cli"));
    let mut roots = vec![home.join("Library/Application Support"), home.join(".config")];
    if let Some(x) = env.non_blank_opt("XDG_CONFIG_HOME") {
        roots.push(x);
    }
    if env.platform == Platform::Windows
        && let Some(app) = env.non_blank_opt("APPDATA")
    {
        roots.push(app);
    }
    roots.push(home.join("AppData/Roaming"));
    let mut desktop = Vec::new();
    for r in roots {
        for app in ["Devin", "devin"] {
            for store in ["acp-events", "acp-messages"] {
                desktop.push(r.join(app).join("User").join(store));
            }
        }
    }
    (dedup_paths(cli), dedup_paths(desktop))
}

/// `resolveReasonixStatsDir`.
fn reasonix_stats_dir(env: &HealthEnv) -> PathBuf {
    let clean = |k: &str| env.non_blank_opt(k);
    let home = clean("REASONIX_STATE_HOME").or_else(|| clean("REASONIX_HOME")).unwrap_or_else(|| {
        if env.platform == Platform::Windows { env.app_data().join("reasonix") } else { env.home.join(".reasonix") }
    });
    home.join("stats")
}

/// `clineCliSessionRoot`.
fn cline_cli_root(env: &HealthEnv) -> PathBuf {
    if let Some(d) = env.non_blank_opt("CLINE_SESSION_DATA_DIR") {
        return d;
    }
    if let Some(d) = env.non_blank_opt("CLINE_DATA_DIR") {
        return d.join("sessions");
    }
    if let Some(d) = env.non_blank_opt("CLINE_DIR") {
        return d.join("data/sessions");
    }
    env.home.join(".cline/data/sessions")
}

/// `cherryStudioTranscriptRoots`.
fn cherry_roots(env: &HealthEnv) -> [PathBuf; 2] {
    let app_data = match env.platform {
        Platform::Windows => env.app_data(),
        Platform::Mac => env.home.join("Library/Application Support"),
        Platform::Other => env
            .var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| env.home.join(".config")),
    };
    [app_data.join("CherryStudio/Data/Agents/.claude/projects"), app_data.join("CherryStudio/.claude/projects")]
}

/// `kimiWorkSessionsRoots` (the share-dir variant on Windows is not probed).
fn kimi_work_roots(env: &HealthEnv) -> Vec<PathBuf> {
    let suffix = Path::new("kimi-desktop/daimon-share/daimon/runtime/kimi-code/home/sessions");
    match env.platform {
        Platform::Mac => vec![env.home.join("Library/Application Support").join(suffix)],
        Platform::Windows => {
            let mut roots = vec![env.home.join("AppData/Roaming").join(suffix)];
            if let Some(app) = env.var("APPDATA").filter(|v| !v.is_empty()) {
                roots.push(Path::new(app).join(suffix));
            }
            dedup_paths(roots)
        }
        Platform::Other => Vec::new(),
    }
}

/// `clientSourceRoots`: per tracked client, every probed root with its id.
/// `custom_scan_paths` are the normalized custom scan paths.
pub fn client_source_roots(
    clients: &[String],
    env: &HealthEnv,
    custom_scan_paths: &[(String, Vec<String>)],
) -> BTreeMap<String, Vec<CheckRoot>> {
    let enabled = |c: &str| clients.iter().any(|x| x.trim().eq_ignore_ascii_case(c));
    let home = env.home.clone();
    let mut by: BTreeMap<String, Vec<CheckRoot>> = BTreeMap::new();
    let mut add = |client: &str, roots: Vec<CheckRoot>| {
        if enabled(client) {
            by.insert(client.to_string(), roots);
        }
    };
    let th = env.tokscale_home();
    let xdg = env.xdg_data(&th);
    let config = env.tokscale_config();

    let claude_home = env.non_blank("CLAUDE_CONFIG_DIR", home.join(".claude"));
    let mut claude = vec![
        root("claude-projects", claude_home.join("projects")),
        root("claude-transcripts", claude_home.join("transcripts")),
    ];
    claude.extend(simple_host_roots("claude", &th).into_iter().map(optional));
    add("claude", claude);

    let codex_home = env.non_blank("CODEX_HOME", home.join(".codex"));
    let mut codex = vec![
        root("codex-sessions", codex_home.join("sessions")),
        root("codex-sessions", codex_home.join("archived_sessions")),
    ];
    for (dir, opt) in headless_roots(env) {
        let r = root("codex-sessions", dir.join("codex"));
        codex.push(if opt { optional(r) } else { r });
    }
    add("codex", codex);

    if enabled("hermes") {
        let hermes = hermes_home(env);
        let mut roots = vec![root("hermes-home", hermes.clone())];
        roots.extend(hermes_profiles(&hermes).into_iter().map(|d| root("hermes-profile", d)));
        add("hermes", roots);
    }
    add("jcode", vec![root("jcode-sessions", env.non_blank("JCODE_HOME", th.join(".jcode")).join("sessions"))]);
    if enabled("prime-agent") {
        let [sessions, artifacts] = prime_agent_roots(&th, env);
        add("prime-agent", vec![root("prime-agent-sessions", sessions), root("prime-agent-artifacts", artifacts)]);
    }
    add("junie", simple_host_roots("junie", &th));
    add("opencodereview", simple_host_roots("opencodereview", &th));
    add("raven", vec![root("raven-telemetry", env.non_blank("RAVEN_HOME", th.join(".raven")).join("telemetry"))]);
    add("augment", simple_host_roots("augment", &th));
    if enabled("goose") {
        let files = goose_files(env, &th);
        add(
            "goose",
            files
                .into_iter()
                .map(|f| file_root("goose-db", f.parent().map(Path::to_path_buf).unwrap_or_default(), f))
                .collect(),
        );
    }
    add("mistral", vec![root("mistral-sessions", env.non_blank("VIBE_HOME", th.join(".vibe")).join("logs/session"))]);
    if enabled("opencode") {
        let mut roots = vec![root("opencode-data", xdg.join("opencode"))];
        roots.extend(orca_opencode_dirs(env).into_iter().map(|d| optional(root("opencode-data", d))));
        add("opencode", roots);
    }
    add("openclaw", vec![root("openclaw-agents", home.join(".openclaw/agents"))]);
    add(
        "amp",
        vec![
            root("amp-threads", xdg.join("amp/threads")),
            optional(root("amp-threads", config.join("amp-cache/threads"))),
        ],
    );
    add("droid", simple_host_roots("droid", &home));
    let cursor_cache =
        env.non_blank_opt("TOKSCALE_CONFIG_DIR").unwrap_or_else(|| th.join(".config/tokscale")).join("cursor-cache");
    add("cursor", vec![root("tokscale-cursor-cache", cursor_cache)]);
    if enabled("antigravity") {
        let mut roots = vec![
            root("tokscale-antigravity-cache", config.join("antigravity-cache")),
            root("antigravity-extension-data", home.join(".gemini/antigravity/conversations")),
        ];
        roots.extend(
            antigravity_extension_dirs(env).into_iter().map(|d| optional(root("antigravity-extension-data", d))),
        );
        roots.extend(antigravity_acp_paths(env).into_iter().map(|d| optional(root(ANTIGRAVITY_ACP_SOURCE_ID, d))));
        add("antigravity", roots);
    }
    add("gemini", vec![root("gemini-sessions", env.non_blank("GEMINI_CLI_HOME", th.join(".gemini")).join("tmp"))]);
    let kimi_code = env.non_blank("KIMI_CODE_HOME", home.join(".kimi-code")).join("sessions");
    let mut kimi = vec![root("kimi-sessions", home.join(".kimi/sessions")), root("kimi-code-sessions", kimi_code)];
    kimi.extend(kimi_work_roots(env).into_iter().map(|d| optional(root("kimi-code-sessions", d))));
    add("kimi", kimi);
    add("qwen", simple_host_roots("qwen", &home));
    let grok = env.non_blank("GROK_HOME", th.join(".grok"));
    add(
        "grok",
        vec![
            root("grok-sessions", grok.join("sessions")),
            optional(root("grok-sessions", grok.join("agent-host/sessions"))),
            file_root("grok-unified-log", grok.join("logs"), grok.join("logs/unified.jsonl")),
        ],
    );
    if enabled("copilot") {
        let mut ws = vec![
            home.join("Library/Application Support/Code/User/workspaceStorage"),
            home.join(".config/Code/User/workspaceStorage"),
        ];
        if env.platform == Platform::Windows {
            ws.push(env.app_data().join("Code/User/workspaceStorage"));
        }
        ws.push(home.join("AppData/Roaming/Code/User/workspaceStorage"));
        let ws = dedup_paths(ws);
        let copilot_home = env.non_blank("COPILOT_HOME", th.join(".copilot"));
        let otel = copilot_home.join("otel");
        let mut roots = vec![
            root("copilot-otel", otel.clone()),
            root("copilot-session-state", copilot_home.join("session-state")),
            file_root("copilot-data", copilot_home.clone(), copilot_home.join("data.db")),
            file_root("copilot-session-store", copilot_home.clone(), copilot_home.join("session-store.db")),
        ];
        roots.extend(ws.iter().map(|d| root("vscode-workspace-storage", d.clone())));
        roots.extend(ws.iter().map(|d| {
            let parent = d.parent().map(Path::to_path_buf).unwrap_or_default();
            root("vscode-empty-window-sessions", parent.join("globalStorage/emptyWindowChatSessions"))
        }));
        // `copilotExporterWatch`: the exact exporter file, unless it already
        // lives under the recursive otel root.
        if let Some(file) = env.var("COPILOT_OTEL_FILE_EXPORTER_PATH").map(str::trim).filter(|v| !v.is_empty()) {
            let file = if Path::new(file).is_absolute() { PathBuf::from(file) } else { env.cwd.join(file) };
            let canon_otel = std::fs::canonicalize(&otel).unwrap_or(otel);
            let parent = file.parent().map(Path::to_path_buf).unwrap_or_default();
            let canon_file = std::fs::canonicalize(&parent)
                .map(|p| p.join(file.file_name().unwrap_or_default()))
                .unwrap_or(file.clone());
            if parent.parent().is_some() && !canon_file.starts_with(&canon_otel) {
                roots.push(file_root("copilot-otel-exporter", parent, file));
            }
        }
        add("copilot", roots);
    }
    add("pi", simple_host_roots("pi", &home));
    add("omp", simple_host_roots("omp", &home));
    if enabled("senpi") {
        add("senpi", senpi_roots(&th, env));
    }
    let local = env.non_blank("LOCALAPPDATA", home.join("AppData/Local"));
    add(
        "zed",
        vec![
            root("zed-threads", xdg.join("zed/threads")),
            root("zed-threads", home.join("Library/Application Support/Zed/threads")),
            root("zed-threads", local.join("Zed/threads")),
        ],
    );
    let kilo_suffix = Path::new("Code/User/globalStorage/kilocode.kilo-code/tasks");
    let mut kilo = vec![
        file_root("kilo-db", xdg.join("kilo"), xdg.join("kilo/kilo.db")),
        root("kilocode-tasks", th.join(".config").join(kilo_suffix)),
        root("kilocode-tasks", th.join(".vscode-server/data/User/globalStorage/kilocode.kilo-code/tasks")),
        root("kilocode-tasks", th.join("Library/Application Support").join(kilo_suffix)),
        root("kilocode-tasks", th.join("AppData/Roaming").join(kilo_suffix)),
    ];
    if env.platform == Platform::Windows
        && let Some(app) = env.var("APPDATA").filter(|v| !v.is_empty())
    {
        kilo.push(root("kilocode-tasks", Path::new(app).join(kilo_suffix)));
    }
    add("kilo", kilo);
    add("commandcode", simple_host_roots("commandcode", &home));
    add(
        "mimo",
        vec![
            root("mimocode-data", xdg.join("mimocode")),
            root("mimocode-orca-data", home.join("Library/Application Support/orca/mimocode-hooks/shared/data")),
        ],
    );
    add("muse", vec![root("muse-sessions", xdg.join("muse/sessions"))]);
    let zcode_db = home.join(".zcode/cli/db");
    add(
        "zcode",
        vec![
            root("zcode-projects", home.join(".zcode/projects")),
            file_root("zcode-cli-db", zcode_db.clone(), zcode_db.join("db.sqlite")),
        ],
    );
    let codebuddy_logs = dedup_paths(vec![
        home.join("AppData/Local/CodeBuddyExtension/Logs"),
        match env.platform {
            Platform::Windows => local.join("CodeBuddyExtension/Logs"),
            Platform::Mac => home.join("Library/Application Support/CodeBuddyExtension/Logs"),
            Platform::Other => xdg.join("CodeBuddyExtension/Logs"),
        },
    ]);
    let mut codebuddy = vec![root("codebuddy-projects", home.join(".codebuddy/projects"))];
    codebuddy.extend(codebuddy_logs.into_iter().map(|d| root("codebuddy-extension-logs", d)));
    add("codebuddy", codebuddy);
    add(
        "workbuddy",
        vec![
            root("workbuddy-projects", home.join(".workbuddy/projects")),
            root("workbuddy-projects", home.join(".workbuddy-ai/projects")),
        ],
    );
    add(
        "proma",
        [".proma", ".proma-dev"]
            .iter()
            .flat_map(|b| {
                ["agent-sessions", "sdk-config/sessions", "sdk-config/projects"]
                    .map(|d| root("proma-sessions", th.join(b).join(d)))
            })
            .collect(),
    );
    if enabled("catpaw") {
        add("catpaw", catpaw_roots(env));
    }
    add("qoder", vec![root("qoder-projects", env.non_blank("QODER_CONFIG_DIR", th.join(".qoder")).join("projects"))]);
    let qcn_projects = env.var("TOKEN_MONITOR_QODER_CN_PROJECTS_PATH").map(str::trim).filter(|v| !v.is_empty());
    let qcn_config = env.var("QODERCN_CONFIG_DIR").map(str::trim).filter(|v| !v.is_empty());
    let resolve = |p: &str| if Path::new(p).is_absolute() { PathBuf::from(p) } else { env.cwd.join(p) };
    add(
        "qodercn",
        vec![root(
            "qodercn-projects",
            qcn_projects
                .map(resolve)
                .or_else(|| qcn_config.map(|c| resolve(c).join("projects")))
                .unwrap_or_else(|| th.join(".qoder-cn/projects")),
        )],
    );
    if enabled("mcode") {
        let mut roots: Vec<CheckRoot> = mcode_session_dirs(env, &th)
            .into_iter()
            .enumerate()
            .map(|(i, d)| if i > 0 { optional(root("mcode-sessions", d)) } else { root("mcode-sessions", d) })
            .collect();
        for (dir, opt) in headless_roots(env) {
            let r = root("mcode-sessions", dir.join("mcode"));
            roots.push(if opt { optional(r) } else { r });
        }
        add("mcode", roots);
    }
    add("reasonix", vec![root("reasonix-stats", reasonix_stats_dir(env))]);
    let dsh_home = env
        .var("DSH_HOME")
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".dsh"));
    add("dsh", vec![root("dsh-sessions", dsh_home.join("sessions"))]);
    let kiro_gs = "User/globalStorage/kiro.kiroagent";
    add(
        "kiro",
        vec![
            root("kiro-sessions", home.join(".kiro/sessions")),
            root("kiro-ide-globalstorage", home.join("Library/Application Support/Kiro").join(kiro_gs)),
            root("kiro-ide-globalstorage", home.join(".config/Kiro").join(kiro_gs)),
            root("kiro-ide-globalstorage", home.join(".config/kiro").join(kiro_gs)),
            root("kiro-ide-globalstorage", env.app_data().join("Kiro").join(kiro_gs)),
            root("kiro-cli-data", home.join(".local/share/kiro-cli")),
            root("kiro-cli-data", home.join("Library/Application Support/kiro-cli")),
        ],
    );
    let cline_suffix = "globalStorage/saoudrizwan.claude-dev/tasks";
    add(
        "cline",
        vec![
            root("cline-tasks", home.join(".config/Code/User").join(cline_suffix)),
            root("cline-tasks", home.join("Library/Application Support/Code/User").join(cline_suffix)),
            root("cline-tasks", env.app_data().join("Code/User").join(cline_suffix)),
            root("cline-tasks", home.join(".vscode-server/data/User").join(cline_suffix)),
            root("cline-cli-sessions", cline_cli_root(env)),
        ],
    );
    if enabled("cherrystudio") {
        let [v2, legacy] = cherry_roots(env);
        let data = legacy.parent().and_then(Path::parent).map(|p| p.join("Data")).unwrap_or_default();
        add(
            "cherrystudio",
            vec![
                root("cherrystudio-transcripts", v2),
                root("cherrystudio-transcripts", legacy),
                file_root("cherrystudio-db", data.clone(), data.join("cherrystudio.sqlite")),
            ],
        );
    }
    add(
        "lmstudio",
        vec![root("lmstudio-server-logs", env.non_blank("LM_STUDIO_HOME", home.join(".lmstudio")).join("server-logs"))],
    );
    let unsloth = env.non_blank("UNSLOTH_STUDIO_HOME", home.join(".unsloth/studio"));
    add("unsloth", vec![file_root("unsloth-db", unsloth.clone(), unsloth.join("studio.db"))]);
    if enabled("devin") {
        let (cli, desktop) = devin_dirs(env, &th);
        let mut roots: Vec<CheckRoot> =
            cli.iter().map(|d| file_root("devin-cli-db", d.clone(), d.join("sessions.db"))).collect();
        roots.extend(cli.iter().map(|d| root("devin-cli-sessions", d.join("sessions"))));
        roots.extend(desktop.into_iter().map(|d| root("devin-desktop-acp", d)));
        add("devin", roots);
    }
    add("fx", simple_host_roots("fx", &home));
    for (client, dirs) in custom_scan_paths {
        if !enabled(client) {
            continue;
        }
        let list = by.entry(client.clone()).or_default();
        list.extend(dirs.iter().map(|d| CheckRoot {
            id: "custom-scan-path",
            dir: PathBuf::from(d),
            source_path: None,
            optional: false,
            custom: true,
        }));
    }
    by
}

/// `sourceRootExists`.
fn source_root_exists(root: &CheckRoot) -> bool {
    if let Some(file) = &root.source_path {
        return file_exists(file);
    }
    if root.id == "vscode-workspace-storage" {
        // `hasCopilotChatSessions`.
        return std::fs::read_dir(&root.dir).is_ok_and(|it| {
            it.flatten().any(|e| e.file_type().is_ok_and(|t| t.is_dir()) && dir_exists(&e.path().join("chatSessions")))
        });
    }
    dir_exists(&root.dir)
}

/// One collapsed check (`{ id, exists }`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceCheck {
    pub id: &'static str,
    pub exists: bool,
}

pub type SourceChecks = BTreeMap<String, Vec<SourceCheck>>;

fn push_check(list: &mut Vec<SourceCheck>, id: &'static str, exists: bool) {
    match list.iter_mut().find(|c| c.id == id) {
        Some(found) => found.exists |= exists,
        None => list.push(SourceCheck { id, exists }),
    }
}

/// `clientSourceChecks`: one probe per tick, shared by the legacy status and
/// the health record.
pub fn client_source_checks(
    clients: &[String],
    env: &HealthEnv,
    custom_scan_paths: &[(String, Vec<String>)],
    wsl_detected: &[String],
) -> SourceChecks {
    let mut checks: SourceChecks = BTreeMap::new();
    for (client, roots) in client_source_roots(clients, env, custom_scan_paths) {
        let list = checks.entry(client).or_default();
        for r in &roots {
            push_check(list, r.id, source_root_exists(r));
        }
    }
    if let Some(list) = checks.get_mut("antigravity") {
        push_check(list, "antigravity-ide-source", antigravity_data_roots(&env.home).iter().any(|d| dir_exists(d)));
        push_check(list, "antigravity-cli-data", dir_exists(&antigravity_cli_data_dir(env)));
    }
    for client in wsl_detected {
        if let Some(list) = checks.get_mut(client) {
            push_check(list, "wsl-home", true);
        }
    }
    checks
}

fn normalized_clients(clients: &[String]) -> Vec<String> {
    clients.iter().map(|c| c.trim().to_lowercase()).filter(|c| !c.is_empty()).collect()
}

/// `deriveClientStatus` / `statusFromSignals`: `active`, `waiting` or `missing`.
pub fn derive_client_status(
    clients: &[String],
    all_time: &Period,
    checks: &SourceChecks,
) -> BTreeMap<String, &'static str> {
    normalized_clients(clients)
        .into_iter()
        .map(|c| {
            let status = if all_time.clients.get(&c).is_some_and(|t| t.tokens > 0) {
                "active"
            } else if checks.get(&c).is_some_and(|l| l.iter().any(|x| x.exists)) {
                "waiting"
            } else {
                "missing"
            };
            (c, status)
        })
        .collect()
}

/// `clientActivityDaysFromHistory`.
pub fn client_activity_days_from_history(history: Option<&History>) -> BTreeMap<String, String> {
    let mut days: BTreeMap<String, String> = BTreeMap::new();
    for day in history.map(|h| h.daily.as_slice()).unwrap_or_default() {
        let key: String = day.date.chars().take(10).collect();
        if key.is_empty() {
            continue;
        }
        for (raw, usage) in &day.per_client {
            if usage.tokens == 0 {
                continue;
            }
            let Some(client) = normalize_client_name(raw) else { continue };
            if days.get(&client).is_none_or(|d| key > *d) {
                days.insert(client, key.clone());
            }
        }
    }
    days
}

/// `mergeClientActivityDays`: newest day per client wins.
pub fn merge_client_activity_days(
    previous: &BTreeMap<String, String>,
    history: Option<&History>,
    today: &Period,
    today_key: &str,
) -> BTreeMap<String, String> {
    let mut merged = previous.clone();
    let mut candidates = client_activity_days_from_history(history);
    let current: String = today_key.chars().take(10).collect();
    if !current.is_empty() {
        for (raw, totals) in &today.clients {
            if totals.tokens == 0 {
                continue;
            }
            if let Some(client) = normalize_client_name(raw)
                && candidates.get(&client).is_none_or(|d| current > *d)
            {
                candidates.insert(client, current.clone());
            }
        }
    }
    for (client, day) in candidates {
        if merged.get(&client).is_none_or(|d| day > *d) {
            merged.insert(client, day);
        }
    }
    merged
}

/// `deriveClientOverall` from the fixed core.
pub fn derive_client_overall(source_state: &str, collection_state: &str, live_tokens: u64) -> &'static str {
    if !["detected", "missing"].contains(&source_state) {
        return "unknown";
    }
    if !["direct", "idle", "pending", "ok", "failed"].contains(&collection_state) {
        return "unknown";
    }
    if collection_state == "failed" {
        return "attention";
    }
    if source_state == "missing" {
        return "unavailable";
    }
    if live_tokens > 0 { "healthy" } else { "waiting" }
}

/// `deriveLegacyClientStatus`.
pub fn derive_legacy_client_status(source_state: &str, live_tokens: u64) -> &'static str {
    if live_tokens > 0 {
        "active"
    } else if source_state == "detected" {
        "waiting"
    } else {
        "missing"
    }
}

fn sync_state_id(state: SyncState) -> &'static str {
    match state {
        SyncState::Idle => "idle",
        SyncState::Pending => "pending",
        SyncState::Ok => "ok",
        SyncState::Failed => "failed",
    }
}

fn iso_ms(ms: i64) -> Option<String> {
    DateTime::<Utc>::from_timestamp_millis(ms).map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
}

/// WSL observation for the health record (`wslStatus.detected` /
/// `wslStatus.withData`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WslObservation {
    pub detected: Vec<String>,
    pub with_data: Vec<String>,
}

/// Inputs of [`derive_client_health`] beyond the clients and All Time.
pub struct HealthInputs<'a> {
    pub checks: &'a SourceChecks,
    pub wsl: Option<&'a WslObservation>,
    pub observed_at_ms: Option<i64>,
    pub activity_days: &'a BTreeMap<String, String>,
    pub throttle: &'a SelfSyncThrottle,
}

/// `deriveClientHealth`: the `clientHealth` document, or `None` when no
/// client is tracked.
pub fn derive_client_health(clients: &[String], all_time: &Period, inputs: &HealthInputs<'_>) -> Option<Value> {
    let clients = normalized_clients(clients);
    if clients.is_empty() {
        return None;
    }
    let empty = Vec::new();
    let wsl_detected = inputs.wsl.map(|w| w.detected.as_slice()).unwrap_or_default();
    let wsl_with_data = inputs.wsl.map(|w| w.with_data.as_slice()).unwrap_or_default();
    let mut result = Map::new();
    for client in clients {
        let checks = inputs.checks.get(&client).unwrap_or(&empty);
        let detected = checks.iter().filter(|c| c.exists).count();
        let live_tokens = all_time.clients.get(&client).map(|t| t.tokens).unwrap_or(0);
        let sync = crate::sources::SELF_SYNCED_CLIENTS
            .contains(&client.as_str())
            .then(|| SelfSyncKind::from_id(&client))
            .flatten()
            .map(|k| inputs.throttle.sync_status(k));
        let source_state = if checks.is_empty() {
            "unknown"
        } else if detected > 0 {
            "detected"
        } else {
            "missing"
        };
        let collection_state = sync.as_ref().map(|s| sync_state_id(s.state)).unwrap_or("direct");
        let mut collection = Map::new();
        collection.insert("state".into(), json!(collection_state));
        if let Some(s) = &sync {
            if s.last_attempt_at > 0
                && let Some(at) = iso_ms(s.last_attempt_at)
            {
                collection.insert("lastAttemptAt".into(), json!(at));
            }
            if s.last_success_at > 0
                && let Some(at) = iso_ms(s.last_success_at)
            {
                collection.insert("lastSuccessAt".into(), json!(at));
            }
            if s.state == SyncState::Failed {
                if !s.failure_stage.is_empty() {
                    collection.insert("syncFailureStage".into(), json!(s.failure_stage));
                }
                if !s.detail_code.is_empty() {
                    collection.insert("syncDetailCode".into(), json!(s.detail_code));
                }
                if let Some(code) = s.exit_code {
                    collection.insert("syncExitCode".into(), json!(code));
                }
            }
        }
        let mut data = Map::new();
        data.insert("liveTokens".into(), json!(live_tokens));
        if let Some(day) = inputs.activity_days.get(&client) {
            data.insert("lastActivityDay".into(), json!(day));
        }
        let overall = derive_client_overall(source_state, collection_state, live_tokens);
        let mut source = Map::new();
        source.insert("state".into(), json!(source_state));
        source.insert("detectedCount".into(), json!(detected));
        source.insert("checkedCount".into(), json!(checks.len()));
        if (overall != "healthy" && detected < checks.len()) || checks.iter().any(|c| c.id == ANTIGRAVITY_ACP_SOURCE_ID)
        {
            source.insert(
                "checks".into(),
                Value::Array(checks.iter().map(|c| json!({ "id": c.id, "exists": c.exists })).collect()),
            );
        }
        let mut entry = Map::new();
        entry.insert("source".into(), Value::Object(source));
        entry.insert("collection".into(), Value::Object(collection));
        entry.insert("data".into(), Value::Object(data));
        if overall != "healthy" {
            let mut codes: Vec<String> = Vec::new();
            if !checks.is_empty() && detected == 0 {
                codes.push("source-missing".into());
            }
            if let Some(s) = &sync {
                if s.detail_code == "sync-lock-present" {
                    codes.push("sync-lock-present".into());
                } else if !s.failure_code.is_empty() {
                    codes.push(s.failure_code.clone());
                }
            }
            if detected > 0 && live_tokens == 0 {
                codes.push("no-usage-observed".into());
            }
            if wsl_detected.contains(&client) && !wsl_with_data.contains(&client) {
                codes.push("wsl-detected-no-data".into());
            }
            if !codes.is_empty() {
                entry.insert(
                    "diagnostics".into(),
                    Value::Array(
                        codes.into_iter().take(MAX_DIAGNOSTICS_PER_CLIENT).map(|c| json!({ "code": c })).collect(),
                    ),
                );
            }
        }
        entry.insert("overall".into(), json!(overall));
        result.insert(client, Value::Object(entry));
    }
    let mut health = Map::new();
    health.insert("version".into(), json!(CLIENT_HEALTH_VERSION));
    health.insert("clients".into(), Value::Object(result));
    if let Some(at) = inputs.observed_at_ms.and_then(iso_ms) {
        health.insert("observedAt".into(), json!(at));
    }
    Some(Value::Object(health))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tm_core::usage::period_from_report;

    fn env_at(home: &Path) -> HealthEnv {
        HealthEnv { home: home.to_path_buf(), vars: BTreeMap::new(), platform: Platform::Mac, cwd: home.to_path_buf() }
    }

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-health-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn every_root_id_is_a_known_check_id() {
        let home = tmp("ids");
        let clients: Vec<String> = tm_core::catalog::default_client_ids().into_iter().map(String::from).collect();
        let all: Vec<String> = clients
            .into_iter()
            .chain(
                ["senpi", "catpaw", "devin", "goose", "raven", "augment", "unsloth", "mcode", "prime-agent"]
                    .map(String::from),
            )
            .collect();
        for (client, roots) in client_source_roots(&all, &env_at(&home), &[("claude".into(), vec!["/x".into()])]) {
            for r in roots {
                assert!(CLIENT_SOURCE_CHECK_IDS.contains(&r.id), "{client}: {}", r.id);
            }
        }
    }

    #[test]
    fn health_core_and_diagnostics_follow_upstream() {
        let home = tmp("core");
        std::fs::create_dir_all(home.join(".codex/sessions")).unwrap();
        let clients = vec!["claude".to_string(), "codex".to_string(), "gemini".to_string()];
        let checks = client_source_checks(&clients, &env_at(&home), &[], &[]);
        assert_eq!(checks["codex"][0], SourceCheck { id: "codex-sessions", exists: true });
        let all_time = period_from_report(&json!({ "entries": [{ "client": "claude", "model": "m", "input": 5 }] }));
        let days = BTreeMap::from([("claude".to_string(), "2026-12-20".to_string())]);
        let throttle = SelfSyncThrottle::new();
        let inputs = HealthInputs {
            checks: &checks,
            wsl: None,
            observed_at_ms: Some(0),
            activity_days: &days,
            throttle: &throttle,
        };
        let health = derive_client_health(&clients, &all_time, &inputs).unwrap();
        assert_eq!(health["version"], 1);
        assert_eq!(health["observedAt"], "1970-01-01T00:00:00.000Z");
        // Claude has usage but no source root in the temp home: collection
        // direct, source missing → unavailable (sources outrank usage).
        assert_eq!(health["clients"]["claude"]["overall"], "unavailable");
        assert_eq!(health["clients"]["claude"]["data"]["lastActivityDay"], "2026-12-20");
        assert_eq!(health["clients"]["codex"]["overall"], "waiting");
        assert_eq!(health["clients"]["codex"]["diagnostics"][0]["code"], "no-usage-observed");
        assert_eq!(health["clients"]["gemini"]["diagnostics"][0]["code"], "source-missing");
        assert_eq!(health["clients"]["codex"]["collection"]["state"], "direct");
        let status = derive_client_status(&clients, &all_time, &checks);
        assert_eq!((status["claude"], status["codex"], status["gemini"]), ("active", "waiting", "missing"));
    }

    #[test]
    fn overall_order_matches_upstream() {
        assert_eq!(derive_client_overall("detected", "failed", 9), "attention");
        assert_eq!(derive_client_overall("missing", "direct", 9), "unavailable");
        assert_eq!(derive_client_overall("detected", "ok", 9), "healthy");
        assert_eq!(derive_client_overall("detected", "idle", 0), "waiting");
        assert_eq!(derive_client_overall("unknown", "direct", 0), "unknown");
        assert_eq!(derive_legacy_client_status("missing", 3), "active");
    }

    #[test]
    fn activity_days_only_move_forward() {
        let prev = BTreeMap::from([("codex".to_string(), "2026-12-22".to_string())]);
        let today = period_from_report(&json!({ "entries": [{ "client": "claude", "model": "m", "input": 1 }] }));
        let merged = merge_client_activity_days(&prev, None, &today, "2026-12-23");
        assert_eq!(merged["claude"], "2026-12-23");
        assert_eq!(merged["codex"], "2026-12-22");
    }
}

/// `cargo test -p tm-collector real_client_health -- --ignored --nocapture`:
/// probe this machine's source roots (read-only) and print the record.
#[cfg(test)]
#[test]
#[ignore]
fn real_client_health() {
    let env = HealthEnv::current().expect("home");
    let clients: Vec<String> = tm_core::catalog::default_client_ids().into_iter().map(String::from).collect();
    let checks = client_source_checks(&clients, &env, &[], &[]);
    let throttle = SelfSyncThrottle::new();
    let days = BTreeMap::new();
    let inputs =
        HealthInputs { checks: &checks, wsl: None, observed_at_ms: None, activity_days: &days, throttle: &throttle };
    let health = derive_client_health(&clients, &Period::default(), &inputs).expect("tracked");
    for (client, entry) in health["clients"].as_object().unwrap() {
        println!(
            "{client:14} {} {}/{}",
            entry["overall"], entry["source"]["detectedCount"], entry["source"]["checkedCount"]
        );
    }
}
