//! Per-client source roots and the watch policy applied to them.
//!
//! Port of the watch half of upstream `clientSources.js`
//! (`clientSourceRoots`), `watchPolicy.js` (`clientWatchCandidates`,
//! `watchClientRootsForClients`, `clientsForWatchPath`, the per-client
//! bounded policies and `isSelfWatchSqliteSidecarEvent`) and
//! `clientSourceObservations.dirExists`. Only roots the scanner reads for a
//! client are watched; a path a client's own policy rejects never targets it.
//!
//! Self-synced clients (Cursor, Antigravity) are not watched here: their
//! built-in roots are caches written by our own self-sync, and their native
//! source roots belong to the self-sync module, which can add them through
//! [`WatchRoots::add_root`].

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Clients whose cache directories only our own self-sync writes
/// (`SELF_SYNC_KINDS`). Watching them would make every tick trigger the next.
pub const SELF_SYNCED_CLIENTS: &[&str] = &["cursor", "antigravity", "amp"];

/// `SELF_WATCHED_SQLITE_SIDECAR_CLIENTS`: clients whose SQLite stores a
/// read-only scan touches, so their `-shm` / empty `-wal` sidecars are noise.
const SQLITE_SIDECAR_CLIENTS: &[&str] = &[
    "antigravity",
    "catpaw",
    "cherrystudio",
    "copilot",
    "cursor",
    "devin",
    "goose",
    "hermes",
    "kilo",
    "kiro",
    "mimo",
    "mcode",
    "opencode",
    "openclaw",
    "qoder",
    "unsloth",
    "zcode",
    "zed",
];

/// How a root's events are filtered (the bounded policies in
/// `watchPolicyEntries`). `ignored(relative parts, absolute path)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// Everything under the root is a source.
    All,
    /// Claude: `*.jsonl`, `*.jsonl.zst` transcripts and same-stem `.meta.json`.
    ClaudeTranscripts,
    /// Codex: finished `.jsonl.zst` archives can never grow again.
    CodexRollouts,
    /// Gemini: `*.json` / `*.jsonl`.
    JsonFiles,
    /// A database opened directly under the root (plus its WAL).
    DirectDb(&'static str),
    /// OpenCode: `opencode*.db(-wal)` directly, and legacy `storage/**.json`.
    OpenCode,
    /// Hermes: `state.db(-wal)` and `logs/agent.log*`.
    Hermes,
    /// A root the user added: prune dependency / VCS trees.
    Custom,
    /// Antigravity's data roots: `annotations/`, `conversations/` and the
    /// first level of `brain/` (`ANTIGRAVITY_SOURCE_DIRS`).
    Antigravity,
}

/// `CUSTOM_ROOT_PRUNED_DIRS`
const CUSTOM_ROOT_PRUNED_DIRS: &[&str] =
    &[".git", ".hg", ".svn", "node_modules", ".venv", "venv", "__pycache__", ".tox"];

fn db_name_matches(stem: &str, name: &str) -> bool {
    name == stem || name.strip_prefix(stem).is_some_and(|rest| rest == "-wal")
}

/// `opencode(?:-[A-Za-z0-9._-]+)?\.db(?:-wal)?`
fn opencode_db(name: &str) -> bool {
    let base = name.strip_suffix("-wal").unwrap_or(name);
    let Some(stem) = base.strip_suffix(".db") else { return false };
    stem == "opencode"
        || stem.strip_prefix("opencode-").is_some_and(|tag| {
            !tag.is_empty() && tag.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        })
}

impl Policy {
    /// True when an event at `parts` (relative to the root) is not a source.
    /// Directories always pass so that new subtrees are discovered.
    pub fn ignored(self, parts: &[&str], resolved: &Path) -> bool {
        let Some(name) = parts.last().copied() else { return false };
        let is_dir = resolved.is_dir();
        match self {
            Policy::All => false,
            Policy::ClaudeTranscripts => {
                !is_dir && !(name.ends_with(".jsonl") || name.ends_with(".jsonl.zst") || name.ends_with(".meta.json"))
            }
            Policy::CodexRollouts => name.ends_with(".jsonl.zst"),
            Policy::JsonFiles => !is_dir && !(name.ends_with(".json") || name.ends_with(".jsonl")),
            Policy::DirectDb(file) => parts.len() > 1 || !db_name_matches(file, name),
            Policy::OpenCode => {
                if parts.len() == 1 {
                    !(opencode_db(name) || name == "storage")
                } else {
                    parts[0] != "storage" || (!is_dir && !name.ends_with(".json"))
                }
            }
            Policy::Hermes => match parts {
                [file] => !db_name_matches("state.db", file) && *file != "logs",
                ["logs", file] => !file.starts_with("agent.log"),
                _ => true,
            },
            Policy::Custom => parts.iter().any(|p| CUSTOM_ROOT_PRUNED_DIRS.contains(p)),
            Policy::Antigravity => {
                const SOURCE_DIRS: [&str; 3] = ["annotations", "brain", "conversations"];
                match parts {
                    [first] => !SOURCE_DIRS.contains(first),
                    [first, ..] if !SOURCE_DIRS.contains(first) => true,
                    ["brain", ..] => parts.len() > 2,
                    _ => false,
                }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceRoot {
    pub client: String,
    pub dir: PathBuf,
    pub policy: Policy,
}

/// Where the scanner's home-relative paths resolve.
#[derive(Debug, Clone)]
pub struct SourceEnv {
    pub home: PathBuf,
    pub vars: BTreeMap<String, String>,
}

impl SourceEnv {
    pub fn current() -> Option<Self> {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
        let keys = [
            "CODEX_HOME",
            "GEMINI_CLI_HOME",
            "XDG_DATA_HOME",
            "XDG_CONFIG_HOME",
            "HERMES_HOME",
            "JCODE_HOME",
            "VIBE_HOME",
            "GROK_HOME",
            "QODER_CONFIG_DIR",
            "LM_STUDIO_HOME",
            "APPDATA",
            "LOCALAPPDATA",
            "CLAUDE_CONFIG_DIR",
        ];
        let vars = keys
            .iter()
            .filter_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()).map(|v| (k.to_string(), v)))
            .collect();
        Some(Self { home, vars })
    }

    fn var_or(&self, key: &str, fallback: PathBuf) -> PathBuf {
        self.vars.get(key).map(PathBuf::from).unwrap_or(fallback)
    }

    fn xdg_data(&self) -> PathBuf {
        self.var_or("XDG_DATA_HOME", self.home.join(".local/share"))
    }
}

/// `clientSourceRoots` → `clientWatchCandidates` for the watchable clients:
/// every candidate root, existing or not.
pub fn client_source_roots(clients: &[String], env: &SourceEnv) -> Vec<SourceRoot> {
    let home = &env.home;
    let xdg = env.xdg_data();
    let mut roots = Vec::new();
    let mut add = |client: &str, dir: PathBuf, policy: Policy| {
        if clients.iter().any(|c| c == client) {
            roots.push(SourceRoot { client: client.into(), dir, policy });
        }
    };
    // Claude Code: projects + transcripts; Claude Desktop's retained trees.
    let claude_home = env.var_or("CLAUDE_CONFIG_DIR", home.join(".claude"));
    add("claude", claude_home.join("projects"), Policy::ClaudeTranscripts);
    add("claude", claude_home.join("transcripts"), Policy::ClaudeTranscripts);
    for app in ["Library/Application Support/Claude", "AppData/Roaming/Claude", ".config/Claude"] {
        for lane in ["local-agent-mode-sessions", "claude-code-sessions"] {
            add("claude", home.join(app).join(lane), Policy::ClaudeTranscripts);
        }
    }
    let codex_home = env.var_or("CODEX_HOME", home.join(".codex"));
    add("codex", codex_home.join("sessions"), Policy::CodexRollouts);
    add("codex", codex_home.join("archived_sessions"), Policy::CodexRollouts);
    add("hermes", env.var_or("HERMES_HOME", home.join(".hermes")), Policy::Hermes);
    add("jcode", env.var_or("JCODE_HOME", home.join(".jcode")).join("sessions"), Policy::All);
    add("junie", home.join(".junie/sessions"), Policy::All);
    add("opencodereview", home.join(".opencodereview/sessions"), Policy::All);
    add("mistral", env.var_or("VIBE_HOME", home.join(".vibe")).join("logs/session"), Policy::All);
    add("opencode", xdg.join("opencode"), Policy::OpenCode);
    add("openclaw", home.join(".openclaw/agents"), Policy::All);
    add("amp", xdg.join("amp/threads"), Policy::All);
    add("droid", home.join(".factory/sessions"), Policy::All);
    add("gemini", env.var_or("GEMINI_CLI_HOME", home.join(".gemini")).join("tmp"), Policy::JsonFiles);
    add("kimi", home.join(".kimi/sessions"), Policy::All);
    add("kimi", home.join(".kimi-code/sessions"), Policy::All);
    add("qwen", home.join(".qwen/projects"), Policy::All);
    let grok_home = env.var_or("GROK_HOME", home.join(".grok"));
    add("grok", grok_home.join("sessions"), Policy::All);
    add("grok", grok_home.join("logs"), Policy::DirectDb("unified.jsonl"));
    add("copilot", home.join(".copilot/otel"), Policy::All);
    add("copilot", home.join(".copilot/session-state"), Policy::All);
    add("pi", home.join(".pi/agent/sessions"), Policy::All);
    add("omp", home.join(".omp/agent/sessions"), Policy::All);
    add("zed", xdg.join("zed/threads"), Policy::DirectDb("threads.db"));
    add("zed", home.join("Library/Application Support/Zed/threads"), Policy::DirectDb("threads.db"));
    add("kilo", xdg.join("kilo"), Policy::DirectDb("kilo.db"));
    for base in [".config", "Library/Application Support", "AppData/Roaming"] {
        add("kilo", home.join(base).join("Code/User/globalStorage/kilocode.kilo-code/tasks"), Policy::All);
    }
    add("commandcode", home.join(".commandcode/projects"), Policy::All);
    add("mimo", xdg.join("mimocode"), Policy::All);
    add("muse", xdg.join("muse/sessions"), Policy::All);
    add("zcode", home.join(".zcode/projects"), Policy::All);
    add("zcode", home.join(".zcode/cli/db"), Policy::DirectDb("db.sqlite"));
    add("codebuddy", home.join(".codebuddy/projects"), Policy::All);
    add("workbuddy", home.join(".workbuddy/projects"), Policy::All);
    add("workbuddy", home.join(".workbuddy-ai/projects"), Policy::All);
    for base in [".proma", ".proma-dev"] {
        for lane in ["agent-sessions", "sdk-config/sessions", "sdk-config/projects"] {
            add("proma", home.join(base).join(lane), Policy::All);
        }
    }
    add("qoder", env.var_or("QODER_CONFIG_DIR", home.join(".qoder")).join("projects"), Policy::All);
    add("qodercn", home.join(".qoder-cn/projects"), Policy::All);
    add("dsh", home.join(".dsh/sessions"), Policy::All);
    // Kiro's IDE globalStorage stays interval-only (INTERVAL_ONLY_SOURCE_CHECK_IDS).
    add("kiro", home.join(".kiro/sessions"), Policy::All);
    add("kiro", home.join(".local/share/kiro-cli"), Policy::DirectDb("data.sqlite3"));
    add("kiro", home.join("Library/Application Support/kiro-cli"), Policy::DirectDb("data.sqlite3"));
    for base in [".config", "Library/Application Support", "AppData/Roaming", ".vscode-server/data"] {
        let user = if base == ".vscode-server/data" { "User" } else { "Code/User" };
        add("cline", home.join(base).join(user).join("globalStorage/saoudrizwan.claude-dev/tasks"), Policy::All);
    }
    add("cline", home.join(".cline/data/sessions"), Policy::All);
    add("lmstudio", env.var_or("LM_STUDIO_HOME", home.join(".lmstudio")).join("server-logs"), Policy::All);
    add("fx", home.join(".fx/sessions"), Policy::All);
    add("prime-agent", home.join(".prime/agent/sessions"), Policy::All);
    add("prime-agent", home.join(".prime/agent/session-artifacts"), Policy::All);
    add("mcode", home.join(".minimax/v2/sessions"), Policy::All);
    roots
}

/// Native source roots of the self-synced clients (`watchPolicy.js`
/// `cursorDesktopWatchRoots` / `antigravityDataRoots`): an event there means
/// the client wrote new usage that a self-sync must import.
pub fn self_sync_roots(clients: &[String], env: &SourceEnv) -> Vec<SourceRoot> {
    let home = &env.home;
    let mut roots = Vec::new();
    if clients.iter().any(|c| c == "cursor") {
        let mut dirs = Vec::new();
        if cfg!(target_os = "macos") {
            dirs.push(home.join("Library/Application Support/Cursor/User/globalStorage"));
        } else if cfg!(windows) {
            if let Some(app_data) = env.vars.get("APPDATA") {
                dirs.push(PathBuf::from(app_data).join("Cursor/User/globalStorage"));
            }
            dirs.push(home.join("AppData/Roaming/Cursor/User/globalStorage"));
        } else {
            dirs.push(home.join(".config/Cursor/User/globalStorage"));
        }
        dirs.dedup();
        // Only `state.vscdb` and its WAL; never extension storage.
        roots.extend(dirs.into_iter().map(|dir| SourceRoot {
            client: "cursor".into(),
            dir,
            policy: Policy::DirectDb("state.vscdb"),
        }));
    }
    if clients.iter().any(|c| c == "antigravity") {
        for name in ["antigravity", "antigravity-ide", "antigravity-backup"] {
            roots.push(SourceRoot {
                client: "antigravity".into(),
                dir: home.join(".gemini").join(name),
                policy: Policy::Antigravity,
            });
        }
    }
    roots
}

/// The watched roots, attributed per client.
#[derive(Debug, Clone, Default)]
pub struct WatchRoots {
    pub roots: Vec<SourceRoot>,
}

impl WatchRoots {
    /// `watchClientRootsForClients`: existing candidate roots, without the
    /// self-synced caches.
    pub fn for_clients(clients: &[String], env: &SourceEnv) -> Self {
        let mut seen = std::collections::BTreeSet::new();
        let roots = client_source_roots(clients, env)
            .into_iter()
            .filter(|r| !SELF_SYNCED_CLIENTS.contains(&r.client.as_str()) || r.client == "amp")
            .filter(|r| r.dir.is_dir())
            .filter(|r| seen.insert((r.client.clone(), r.dir.clone())))
            .collect();
        Self { roots }
    }

    /// Add an external root (self-sync sources, custom scan paths).
    pub fn add_root(&mut self, client: &str, dir: PathBuf, policy: Policy) {
        if dir.is_dir() && !self.roots.iter().any(|r| r.client == client && r.dir == dir) {
            self.roots.push(SourceRoot { client: client.into(), dir, policy });
        }
    }

    /// Distinct directories to hand the watcher, without a root nested under
    /// another (one recursive watch covers it).
    pub fn watch_dirs(&self) -> Vec<PathBuf> {
        let mut dirs: Vec<PathBuf> = self.roots.iter().map(|r| r.dir.clone()).collect();
        dirs.sort();
        dirs.dedup();
        let all = dirs.clone();
        dirs.retain(|d| !all.iter().any(|other| other != d && d.starts_with(other)));
        dirs
    }

    /// A stable key of the watched set (`watchedDirectoryKey`).
    pub fn key(&self) -> String {
        self.roots.iter().map(|r| format!("{}={}", r.client, r.dir.display())).collect::<Vec<_>>().join("\n")
    }

    /// Clients under whose roots `path` lies, regardless of policy.
    pub fn clients_containing(&self, path: &Path) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in &self.roots {
            if path.starts_with(&r.dir) && !out.contains(&r.client) {
                out.push(r.client.clone());
            }
        }
        out
    }

    /// `clientsForWatchPath` with each client's own ignore policy.
    pub fn clients_for_path(&self, path: &Path) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for r in &self.roots {
            if out.contains(&r.client) {
                continue;
            }
            let Ok(rel) = path.strip_prefix(&r.dir) else { continue };
            let parts: Vec<&str> = rel.iter().filter_map(|p| p.to_str()).collect();
            if !r.policy.ignored(&parts, path) {
                out.push(r.client.clone());
            }
        }
        out
    }

    /// `isSelfWatchSqliteSidecarEvent`: a `-shm` index, or an empty `-wal`
    /// that a read-only scan creates, inside a SQLite client's root.
    pub fn is_self_sqlite_sidecar(&self, path: &Path, removed: bool) -> bool {
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { return false };
        let Some((base, kind)) = name.rsplit_once('-') else { return false };
        if !(kind == "shm" || kind == "wal")
            || !["db", "sqlite", "sqlite3", "vscdb"].iter().any(|ext| base.ends_with(&format!(".{ext}")))
        {
            return false;
        }
        let inside = self
            .roots
            .iter()
            .any(|r| SQLITE_SIDECAR_CLIENTS.contains(&r.client.as_str()) && path.starts_with(&r.dir) && path != r.dir);
        if !inside {
            return false;
        }
        if kind == "shm" {
            return true;
        }
        !removed && std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() == 0)
    }
}

/// `watchEntriesExceed`: would polling these roots cover more than `limit`
/// entries? Stops counting as soon as it does.
pub fn watch_entries_exceed(dirs: &[PathBuf], limit: usize) -> bool {
    let mut count = 0usize;
    let mut pending: Vec<PathBuf> = dirs.to_vec();
    let mut visited = std::collections::BTreeSet::new();
    while let Some(dir) = pending.pop() {
        if !visited.insert(dir.clone()) {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            count += 1;
            if count > limit {
                return true;
            }
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(home: &Path) -> SourceEnv {
        SourceEnv { home: home.to_path_buf(), vars: BTreeMap::new() }
    }

    #[test]
    fn claude_policy_keeps_transcripts_and_metadata_only() {
        let p = Policy::ClaudeTranscripts;
        let path = Path::new("/nonexistent/x");
        assert!(!p.ignored(&["proj", "abc.jsonl"], path));
        assert!(!p.ignored(&["proj", "abc.meta.json"], path));
        assert!(p.ignored(&["proj", "abc.lock"], path));
        assert!(Policy::CodexRollouts.ignored(&["2026", "r.jsonl.zst"], path));
        assert!(!Policy::CodexRollouts.ignored(&["2026", "r.jsonl"], path));
        assert!(!Policy::DirectDb("kilo.db").ignored(&["kilo.db-wal"], path));
        assert!(Policy::DirectDb("kilo.db").ignored(&["sub", "kilo.db"], path));
        assert!(!Policy::OpenCode.ignored(&["opencode-beta.db"], path));
        assert!(Policy::OpenCode.ignored(&["log", "x.txt"], path));
        assert!(!Policy::OpenCode.ignored(&["storage", "message", "a", "m.json"], path));
        assert!(Policy::Custom.ignored(&["node_modules", "a.jsonl"], path));
    }

    #[test]
    fn attribution_respects_each_clients_policy() {
        let dir = std::env::temp_dir().join(format!("tm-sources-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".claude/projects/p")).unwrap();
        std::fs::create_dir_all(dir.join(".codex/sessions")).unwrap();
        std::fs::create_dir_all(dir.join(".local/share/opencode")).unwrap();
        let clients: Vec<String> = ["claude", "codex", "opencode", "cursor"].map(String::from).to_vec();
        let roots = WatchRoots::for_clients(&clients, &env(&dir));
        assert_eq!(roots.roots.len(), 3);
        assert_eq!(roots.clients_for_path(&dir.join(".claude/projects/p/a.jsonl")), ["claude"]);
        assert!(roots.clients_for_path(&dir.join(".claude/projects/p/a.tmp")).is_empty());
        assert_eq!(roots.clients_containing(&dir.join(".claude/projects/p/a.tmp")), ["claude"]);
        assert_eq!(roots.clients_for_path(&dir.join(".codex/sessions/r.jsonl")), ["codex"]);
        // A read-only scan's SQLite index is not activity.
        let shm = dir.join(".local/share/opencode/opencode.db-shm");
        assert!(roots.is_self_sqlite_sidecar(&shm, false));
        let wal = dir.join(".local/share/opencode/opencode.db-wal");
        std::fs::write(&wal, b"").unwrap();
        assert!(roots.is_self_sqlite_sidecar(&wal, false));
        std::fs::write(&wal, b"0123456789").unwrap();
        assert!(!roots.is_self_sqlite_sidecar(&wal, false));
        assert!(!watch_entries_exceed(&roots.watch_dirs(), 100));
        assert!(watch_entries_exceed(std::slice::from_ref(&dir), 2));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
