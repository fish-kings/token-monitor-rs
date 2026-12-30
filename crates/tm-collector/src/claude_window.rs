//! The window a Claude Code session's context is measured against.
//!
//! Claude Code compacts a conversation before it fills the model's window, and
//! its own percentage is a share of that smaller auto-compact window. How large
//! it is depends on the model of the last request and on the settings, so a
//! transcript's index keeps the model ([`ClaudeContext`]) and the window is
//! worked out on every read: a changed setting needs no new record.
//!
//! What a session was started with (`--autocompact`, `--settings`, a shell
//! variable this app does not have) is not on record and stays unknown.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde_json::Value;

use crate::project_root::linked_worktree_root;
use crate::session_activity::claude_project_dir_name;

const WINDOW_1M: u64 = 1_000_000;
const WINDOW_200K: u64 = 200_000;
/// `auto` on a model that has the 1M window without asking for it.
const AUTO_WINDOW: u64 = 400_000;
/// The smallest window Claude Code accepts.
const MIN_WINDOW: u64 = 100_000;
/// From here on the percentage is a share of the auto-compact window; before,
/// of the model's.
const SHARE_OF_AUTO_COMPACT: [u32; 3] = [2, 1, 336];

const ENV_WINDOW: &str = "CLAUDE_CODE_AUTO_COMPACT_WINDOW";
const ENV_NO_1M: &str = "CLAUDE_CODE_DISABLE_1M_CONTEXT";
const ENV_NO_AUTO_COMPACT: &str = "DISABLE_AUTO_COMPACT";
const ENV_NO_COMPACT: &str = "DISABLE_COMPACT";
const ENV_PERCENT: &str = "CLAUDE_AUTOCOMPACT_PCT_OVERRIDE";
const ENV_KEYS: [&str; 5] = [ENV_WINDOW, ENV_NO_1M, ENV_NO_AUTO_COMPACT, ENV_NO_COMPACT, ENV_PERCENT];

/// What counts as a number of tokens.
const TOKENS: std::ops::Range<f64> = 1. ..1e12;

const MAX_SETTINGS_BYTES: u64 = 4 * 1024 * 1024;
const CACHE_LIMIT: usize = 512;

/// What a transcript says about its context window.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeContext {
    /// Tokens the last request sent; 0 after a compaction.
    pub used: u64,
    /// The largest request to this model since the last compaction.
    pub peak: u64,
    /// The model of the last request.
    pub model: String,
    /// The Claude Code version of the last record.
    pub version: String,
    /// The first working directory on record.
    pub cwd: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ClaudeWindow {
    /// What the percentage is a share of; 0 = no request yet.
    pub window: u64,
    /// The model's own window.
    pub model: u64,
}

/// The window of the session whose transcript is at `transcript`. `config` is
/// the Claude configuration directory it belongs to.
pub fn claude_window(config: &Path, transcript: &Path, context: &ClaudeContext) -> ClaudeWindow {
    if context.model.is_empty() {
        return ClaudeWindow::default();
    }
    let project = project_dir(transcript, &context.cwd);
    Settings::read(config, project.as_deref(), &Machine::this()).window(context)
}

// ------------------------------------------------------------------ models

/// A Claude model name anywhere in an id (`us.anthropic.claude-opus-4-8-v1:0`,
/// `anthropic/claude-sonnet-5`, `claude-haiku-5-5-20261001`): its family and
/// version. `None` for names Claude Code would not know either.
fn known_model(id: &str) -> Option<(String, u32, u32)> {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"(?:^|[^a-z0-9])claude-(opus|sonnet|haiku|fable|mythos)-(?:preview|(\d{1,2})(?:[.-](\d{1,2}))?)(?:$|[^a-z0-9])",
        )
        .expect("claude model regex")
    });
    let id = id.to_lowercase();
    let found = re.captures(&id)?;
    let number = |i: usize| found.get(i).and_then(|n| n.as_str().parse().ok()).unwrap_or(0);
    Some((found[1].to_string(), number(2), number(3)))
}

/// Whether the model has the 1M window without the `[1m]` suffix.
fn is_native_1m(id: &str) -> bool {
    known_model(id).is_some_and(|(family, major, minor)| match family.as_str() {
        "opus" => (major, minor) >= (4, 7),
        "sonnet" => major >= 5,
        "haiku" => (major, minor) == (5, 5),
        _ => true,
    })
}

fn without_suffix(id: &str) -> String {
    id.trim().to_lowercase().replace("[1m]", "")
}

/// Whether two ids name the same model version.
fn same_model(a: &str, b: &str) -> bool {
    match (known_model(a), known_model(b)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => without_suffix(a) == without_suffix(b),
        _ => false,
    }
}

/// `claudeContextWindow(model)`: the model's own window. A name nobody knows
/// counts as 200K.
pub fn claude_context_window(model: &str) -> u64 {
    if model.is_empty() {
        0
    } else if model.to_lowercase().contains("[1m]") || is_native_1m(model) {
        WINDOW_1M
    } else {
        WINDOW_200K
    }
}

/// `2.1.336` and later; an unknown version counts as an old one.
fn shares_auto_compact_window(version: &str) -> bool {
    let mut parts = version.trim().split('.').map(|part| {
        let digits = part.find(|c: char| !c.is_ascii_digit()).unwrap_or(part.len());
        part[..digits].parse::<u32>().unwrap_or(0)
    });
    let version: [u32; 3] = std::array::from_fn(|_| parts.next().unwrap_or(0));
    version >= SHARE_OF_AUTO_COMPACT
}

// ---------------------------------------------------------------- settings

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Size {
    Auto,
    Tokens(u64),
}

/// `200000`, `500k`, `1M`; `None` when it is no positive number.
fn parse_tokens(text: &str) -> Option<u64> {
    let text = text.trim().to_lowercase();
    let (number, unit) = match text.strip_suffix(['k', 'm']) {
        Some(number) => (number, if text.ends_with('k') { 1e3 } else { 1e6 }),
        None => (text.as_str(), 1.),
    };
    let number = number.trim_end();
    if !number.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let tokens = number.parse::<f64>().ok()? * unit;
    TOKENS.contains(&tokens).then_some(tokens as u64)
}

/// An `autoCompactWindow` value; `None` for one Claude Code would reject.
fn parse_size(value: &Value) -> Option<Size> {
    let tokens = match value {
        Value::String(text) if text.trim().eq_ignore_ascii_case("auto") => return Some(Size::Auto),
        Value::String(text) => parse_tokens(text)?,
        Value::Number(number) => number.as_f64().filter(|n| TOKENS.contains(n))? as u64,
        _ => return None,
    };
    (tokens >= MIN_WINDOW).then_some(Size::Tokens(tokens))
}

/// The few fields of one settings file that decide the window. The rest of the
/// file, which may hold secrets, is dropped as soon as it is parsed.
#[derive(Debug, Default)]
struct Layer {
    /// `modelSettings.<model>.autoCompactWindow`
    models: Vec<(String, Size)>,
    /// `autoCompactWindow`
    every_model: Option<Size>,
    /// `autoCompactEnabled`
    enabled: Option<bool>,
    env: HashMap<&'static str, String>,
}

impl Layer {
    fn parse(text: &[u8]) -> Self {
        let Ok(value) = serde_json::from_slice::<Value>(text) else { return Self::default() };
        let size = |v: &Value| v.get("autoCompactWindow").and_then(parse_size);
        let models = value.get("modelSettings").and_then(Value::as_object);
        let env = |key: &'static str| {
            let text = match value.get("env")?.get(key)? {
                Value::String(text) => text.trim().to_string(),
                Value::Number(number) => number.to_string(),
                Value::Bool(on) => on.to_string(),
                _ => return None,
            };
            Some((key, text))
        };
        Self {
            models: models.into_iter().flatten().filter_map(|(id, v)| Some((id.clone(), size(v)?))).collect(),
            every_model: size(&value),
            enabled: value.get("autoCompactEnabled").and_then(Value::as_bool),
            env: ENV_KEYS.into_iter().filter_map(env).collect(),
        }
    }

    /// Reads `path` again only when it changed; `None` without such a file.
    fn read(path: &Path) -> Option<Arc<Self>> {
        type Stamp = (Option<SystemTime>, u64);
        type Cache = HashMap<PathBuf, (Stamp, Arc<Layer>)>;
        static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && m.len() <= MAX_SETTINGS_BYTES)?;
        let stamp = (meta.modified().ok(), meta.len());
        let cache = CACHE.get_or_init(Default::default);
        if let Some((_, layer)) = cache.lock().ok()?.get(path).filter(|(known, _)| *known == stamp) {
            return Some(layer.clone());
        }
        let layer = Arc::new(Self::parse(&std::fs::read(path).ok()?));
        let mut cache = cache.lock().ok()?;
        if cache.len() >= CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(path.to_path_buf(), (stamp, layer.clone()));
        Some(layer)
    }

    /// A size saved for this model wins over the one for every model.
    fn size(&self, model: &str) -> Option<Size> {
        let saved = |same: &dyn Fn(&str) -> bool| self.models.iter().find(|(id, _)| same(id)).map(|(_, size)| *size);
        saved(&|id| id == model).or_else(|| saved(&|id| same_model(id, model))).or(self.every_model)
    }
}

/// What applies on this computer besides the user's and the project's files.
struct Machine {
    managed: PathBuf,
    env: fn(&str) -> Option<String>,
}

impl Machine {
    fn this() -> Self {
        // Tests must not depend on the computer they run on.
        if cfg!(test) {
            return Self { managed: PathBuf::new(), env: |_| None };
        }
        let managed = if cfg!(target_os = "macos") {
            "/Library/Application Support/ClaudeCode/managed-settings.json"
        } else if cfg!(windows) {
            r"C:\Program Files\ClaudeCode\managed-settings.json"
        } else {
            "/etc/claude-code/managed-settings.json"
        };
        Self { managed: managed.into(), env: |key| std::env::var(key).ok() }
    }
}

/// The directory the session was started in, whose settings it reads. The
/// transcript's folder is named after it; a record's working directory may
/// already be further down.
fn project_dir(transcript: &Path, cwd: &str) -> Option<PathBuf> {
    if cwd.is_empty() {
        return None;
    }
    let folders: Vec<_> = transcript.ancestors().skip(1).filter_map(|dir| dir.file_name()?.to_str()).collect();
    let started_in = |dir: &&Path| folders.contains(&claude_project_dir_name(&dir.to_string_lossy()).as_str());
    Path::new(cwd).ancestors().find(started_in).map(Path::to_path_buf)
}

/// Where a repository keeps `settings.local.json` for all its directories and
/// worktrees; `None` where the file stays in the project directory.
fn repository_root(project: &Path, config: &Path) -> Option<PathBuf> {
    if cfg!(windows) {
        return None;
    }
    let checkout = project.ancestors().find(|dir| dir.join(".git").symlink_metadata().is_ok())?;
    // A home directory under version control: those are the user's settings.
    linked_worktree_root(checkout).filter(|root| root.join(".claude") != config)
}

/// The settings files of a session, the most important first.
struct Settings {
    layers: Vec<Arc<Layer>>,
    env: fn(&str) -> Option<String>,
}

impl Settings {
    fn read(config: &Path, project: Option<&Path>, machine: &Machine) -> Self {
        let mut files = vec![machine.managed.clone()];
        if let Some(project) = project {
            let root = repository_root(project, config).filter(|root| root != project);
            files.extend(root.map(|root| root.join(".claude/settings.local.json")));
            files.push(project.join(".claude/settings.local.json"));
            files.push(project.join(".claude/settings.json"));
        }
        files.push(config.join("settings.json"));
        Self { layers: files.iter().filter_map(|file| Layer::read(file)).collect(), env: machine.env }
    }

    /// A variable from the `env` of a settings file, which replaces the
    /// shell's; an empty one counts as not set.
    fn env(&self, key: &str) -> Option<String> {
        let set = self.layers.iter().find_map(|layer| layer.env.get(key).cloned());
        set.or_else(|| (self.env)(key)).filter(|value| !value.trim().is_empty())
    }

    fn flag(&self, key: &str) -> bool {
        self.env(key).is_some_and(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
    }

    fn auto_compacts(&self) -> bool {
        !self.flag(ENV_NO_COMPACT)
            && !self.flag(ENV_NO_AUTO_COMPACT)
            && self.layers.iter().find_map(|layer| layer.enabled) != Some(false)
    }

    /// The auto-compact window, before the model's own limits it.
    fn auto_compact_window(&self, model: &str, model_window: u64) -> u64 {
        if let Some(tokens) = self.env(ENV_WINDOW).and_then(|v| parse_tokens(&v)) {
            return tokens.max(MIN_WINDOW);
        }
        match self.layers.iter().find_map(|layer| layer.size(model)) {
            Some(Size::Tokens(tokens)) => tokens,
            Some(Size::Auto) | None => {
                let percent = self.env(ENV_PERCENT).and_then(|v| v.trim().parse::<f64>().ok());
                let moved = percent.is_some_and(|p| (1. ..=100.).contains(&p));
                if is_native_1m(model) && !moved { AUTO_WINDOW } else { model_window }
            }
        }
    }

    fn window(&self, context: &ClaudeContext) -> ClaudeWindow {
        let mut model = claude_context_window(&context.model);
        if self.flag(ENV_NO_1M) {
            model = model.min(WINDOW_200K);
        }
        // A request says more than the name, which lacks the `[1m]` a session
        // was started with.
        if context.peak > model {
            model = WINDOW_1M;
        }
        let mut window = model;
        if shares_auto_compact_window(&context.version) && self.auto_compacts() {
            window = self.auto_compact_window(&context.model, model).min(model);
        }
        // A conversation resumed beyond its window has the model's until it is
        // compacted.
        if context.peak > window {
            window = model;
        }
        ClaudeWindow { window, model }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_activity::read_claude_session_state;
    use serde_json::json;

    const NEW: &str = "2.1.358";

    /// A computer: `config` is `~/.claude`, `app` the project.
    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tm-window-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("app")).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn user(&self, settings: Value) {
            self.write(".claude/settings.json", &settings.to_string());
        }

        fn app(&self) -> PathBuf {
            self.0.join("app")
        }

        fn settings(&self) -> Settings {
            let machine = Machine { managed: self.0.join("managed.json"), env: |_| None };
            Settings::read(&self.0.join(".claude"), Some(&self.app()), &machine)
        }

        /// The window of a session that has used little of it.
        fn window(&self, model: &str) -> u64 {
            self.settings().window(&context(model, 10_000)).window
        }

        /// The window as the app reads it, from a transcript of the project.
        fn session(&self, records: &[Value]) -> ClaudeWindow {
            let folder = claude_project_dir_name(&self.app().to_string_lossy());
            let path = format!(".claude/projects/{folder}/s.jsonl");
            self.write(&path, &records.iter().map(|r| format!("{r}\n")).collect::<String>());
            let path = self.0.join(path);
            let context = read_claude_session_state(&path).unwrap().context.unwrap();
            claude_window(&self.0.join(".claude"), &path, &context)
        }

        fn request(&self, version: &str, model: &str, used: u64) -> Value {
            json!({"type":"assistant","version":version,"cwd":self.app().join("src"),"message":{"model":model,
                "stop_reason":"end_turn","usage":{"input_tokens":used}}})
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn context(model: &str, used: u64) -> ClaudeContext {
        ClaudeContext { used, peak: used, model: model.into(), version: NEW.into(), cwd: String::new() }
    }

    fn compaction() -> Value {
        json!({"type":"system","subtype":"compact_boundary","version":NEW,"compactMetadata":{"trigger":"auto"}})
    }

    #[test]
    fn each_model_has_its_own_window() {
        for model in [
            "claude-opus-5-6",
            "claude-opus-5",
            "claude-opus-4-7",
            "claude-opus-4-8",
            "claude-sonnet-5",
            "claude-sonnet-5-6",
            "claude-fable-5",
            "claude-fable-5-2",
            "claude-fable-5.1",
            "claude-mythos-preview",
            "claude-haiku-5-5",
            "claude-haiku-5-5-20261001",
            "claude-opus-4-8[1m]",
            "Claude-Opus-4-7-20260301",
            "anthropic/claude-opus-4-8",
            "us.anthropic.claude-opus-5-5-20260901-v1:0",
            "anthropic.claude-sonnet-5",
            "claude-opus-5-5@20260901",
        ] {
            assert_eq!(claude_context_window(model), 1_000_000, "{model}");
            assert!(is_native_1m(model), "{model}");
        }
        for model in [
            "claude-opus-4-6",
            "claude-sonnet-4-6",
            "claude-sonnet-4-5-20250929",
            "claude-opus-4-20250514",
            "claude-opus-4-1-20250805",
            "claude-haiku-4-5-20251001",
            "claude-3-5-sonnet-20241022",
            "claude-sonnet-latest",
            "glm-5",
        ] {
            assert_eq!(claude_context_window(model), 200_000, "{model}");
            let long = format!("{model}[1m]");
            assert_eq!(claude_context_window(&long), 1_000_000, "{long}");
            assert!(!is_native_1m(&long), "{long}");
        }
        assert_eq!(claude_context_window(""), 0);
    }

    #[test]
    fn the_default_is_tuned_only_for_models_with_a_native_1m_window() {
        let home = Home::new("default");
        for auto in [json!({}), json!({"autoCompactWindow":"auto"})] {
            home.user(auto);
            assert_eq!(home.window("claude-opus-5-6"), 400_000);
            assert_eq!(home.window("claude-haiku-5-5-20261001"), 400_000);
            assert_eq!(home.window("claude-opus-4-6"), 200_000);
            assert_eq!(home.window("claude-opus-4-6[1m]"), 1_000_000);
            assert_eq!(home.window("claude-haiku-4-5"), 200_000);
            assert_eq!(home.window("glm-5"), 200_000);
            assert_eq!(home.window("glm-5[1m]"), 1_000_000);
        }
        let window = home.settings().window(&context("claude-opus-5-6", 123_162));
        assert_eq!(window, ClaudeWindow { window: 400_000, model: 1_000_000 });
        assert_eq!(home.settings().window(&ClaudeContext::default()), ClaudeWindow::default());
    }

    #[test]
    fn older_versions_measure_against_the_model() {
        let home = Home::new("version");
        home.user(json!({"autoCompactWindow":300_000}));
        let window = |version: &str| {
            let context = ClaudeContext { version: version.into(), ..context("claude-opus-5-5", 10_000) };
            home.settings().window(&context).window
        };
        for old in ["", "x", "1.0.128", "2.0.400", "2.1.281", "2.1.334", "2.1.335"] {
            assert_eq!(window(old), 1_000_000, "{old}");
        }
        for new in ["2.1.336", "2.1.336-beta.1", "2.1.358", "2.2.0", "3.0"] {
            assert_eq!(window(new), 300_000, "{new}");
        }
    }

    #[test]
    fn one_settings_file_gives_each_model_its_own_window() {
        let home = Home::new("models");
        home.user(json!({
            "model": "claude-sonnet-5-6",
            "autoCompactWindow": 250_000,
            "modelSettings": {
                "claude-opus-5-6": {"autoCompactWindow": "auto", "effortLevel": "high"},
                "claude-opus-5-5": {"autoCompactWindow": 1_000_000},
                "claude-sonnet-5-6": {"autoCompactWindow": "600k"},
                "claude-haiku-5-5": {"effortLevel": "low"},
                "claude-opus-4-6[1m]": {"autoCompactWindow": 500_000},
                "my-gateway-model": {"autoCompactWindow": 150_000},
            },
        }));
        assert_eq!(home.window("claude-opus-5-6"), 400_000);
        assert_eq!(home.window("claude-opus-5-5"), 1_000_000);
        assert_eq!(home.window("claude-sonnet-5-6"), 600_000);
        assert_eq!(home.window("claude-haiku-5-5"), 250_000, "no size of its own");
        assert_eq!(home.window("claude-opus-4-6"), 200_000, "never above the model's");
        assert_eq!(home.window("claude-opus-4-6[1m]"), 500_000);
        assert_eq!(home.window("claude-haiku-4-5"), 200_000);
        // Other spellings of the same version.
        assert_eq!(home.window("us.anthropic.claude-opus-5-5-20260901-v1:0"), 1_000_000);
        assert_eq!(home.window("anthropic/claude-sonnet-5-6[1m]"), 600_000);
        assert_eq!(home.window("claude-opus-5-5@20260901"), 1_000_000);
        assert_eq!(home.window("My-Gateway-Model"), 150_000);
        // Another version, and a name nobody knows.
        assert_eq!(home.window("claude-opus-5"), 250_000);
        assert_eq!(home.window("other-model"), 200_000);
    }

    #[test]
    fn a_higher_settings_file_wins() {
        let home = Home::new("scopes");
        let model = "claude-opus-5-5";
        home.user(json!({"modelSettings":{model:{"autoCompactWindow":900_000}}}));
        assert_eq!(home.window(model), 900_000);
        home.write("app/.claude/settings.json", r#"{"autoCompactWindow":800000}"#);
        assert_eq!(home.window(model), 800_000);
        // The repository's local file, read beside one left in the project.
        home.write("app/.claude/settings.local.json", r#"{"autoCompactWindow":700000}"#);
        assert_eq!(home.window(model), 700_000);
        home.write(".git/HEAD", "ref: refs/heads/main\n");
        home.write(".claude/settings.local.json", r#"{"autoCompactWindow":600000}"#);
        assert_eq!(home.window(model), 700_000, "`~/.claude` is not a project's");
        std::fs::rename(home.0.join(".git"), home.0.join("app/.git")).unwrap();
        assert_eq!(home.window(model), 700_000);
        home.write("managed.json", r#"{"autoCompactWindow":"auto"}"#);
        assert_eq!(home.window(model), 400_000);
    }

    #[test]
    fn local_settings_are_kept_at_the_root_of_the_main_checkout() {
        if cfg!(windows) {
            return;
        }
        let home = Home::new("worktree");
        let read = |project: &str| {
            let machine = Machine { managed: PathBuf::new(), env: |_| None };
            let settings = Settings::read(&home.0.join(".claude"), Some(&home.0.join(project)), &machine);
            settings.window(&context("claude-opus-5-5", 1)).window
        };
        home.write("repo/.git/worktrees/w/commondir", "../..\n");
        home.write("repo/.claude/settings.local.json", r#"{"autoCompactWindow":300000}"#);
        home.write("repo/sub/.claude/settings.local.json", r#"{"autoCompactWindow":500000}"#);
        home.write("w/.git", &format!("gitdir: {}\n", home.0.join("repo/.git/worktrees/w").display()));
        assert_eq!(read("repo"), 300_000);
        assert_eq!(read("repo/sub"), 300_000, "the root's file comes first");
        assert_eq!(read("w"), 300_000);
        assert_eq!(read("app"), 400_000);
    }

    #[test]
    fn the_variable_wins_over_every_setting() {
        let home = Home::new("env");
        let model = "claude-opus-5-5";
        home.write("managed.json", r#"{"autoCompactWindow":900000}"#);
        let with = |value: Value| {
            home.user(json!({"env":{"CLAUDE_CODE_AUTO_COMPACT_WINDOW":value}}));
            home.window(model)
        };
        assert_eq!(with(json!("200000")), 200_000);
        assert_eq!(with(json!(210_000)), 210_000);
        assert_eq!(with(json!("300k")), 300_000);
        assert_eq!(with(json!("0.5M")), 500_000);
        assert_eq!(with(json!("3M")), 1_000_000, "at most the model's");
        assert_eq!(with(json!("200")), 100_000, "a bare number is tokens");
        for unusable in ["", "auto", "-5", "0", "lots", "inf", "k"] {
            assert_eq!(with(json!(unusable)), 900_000, "{unusable:?}");
        }
        assert_eq!(home.window("claude-haiku-4-5"), 200_000);
    }

    #[test]
    fn a_settings_file_replaces_the_shells_variable() {
        let home = Home::new("shell");
        let shell = |key: &str| (key == ENV_WINDOW).then(|| "350k".to_string());
        let read = || {
            let machine = Machine { managed: PathBuf::new(), env: shell };
            let settings = Settings::read(&home.0.join(".claude"), None, &machine);
            settings.window(&context("claude-opus-5-5", 1)).window
        };
        assert_eq!(read(), 350_000);
        home.user(json!({"env":{ENV_WINDOW:"250k"}}));
        assert_eq!(read(), 250_000);
        home.user(json!({"env":{ENV_WINDOW:""}}));
        assert_eq!(read(), 400_000);
    }

    #[test]
    fn without_auto_compaction_the_model_window_counts() {
        let home = Home::new("off");
        for off in [
            json!({"autoCompactEnabled":false}),
            json!({"env":{"DISABLE_AUTO_COMPACT":"1"}}),
            json!({"env":{"DISABLE_COMPACT":"true"}}),
        ] {
            let mut settings = off.clone();
            settings["autoCompactWindow"] = json!(300_000);
            home.user(settings);
            assert_eq!(home.window("claude-opus-5-6"), 1_000_000, "{off}");
            assert_eq!(home.window("claude-opus-4-6"), 200_000, "{off}");
        }
        home.user(json!({"autoCompactEnabled":true,"env":{"DISABLE_AUTO_COMPACT":"0"}}));
        assert_eq!(home.window("claude-opus-5-6"), 400_000);
        home.user(json!({"env":{"CLAUDE_AUTOCOMPACT_PCT_OVERRIDE":"80"}}));
        assert_eq!(home.window("claude-opus-5-6"), 1_000_000);
    }

    #[test]
    fn a_disabled_1m_window_is_200k() {
        let home = Home::new("no-1m");
        home.user(json!({"autoCompactWindow":500_000,"env":{"CLAUDE_CODE_DISABLE_1M_CONTEXT":"1"}}));
        for model in ["claude-opus-5-6", "claude-opus-4-6[1m]", "claude-haiku-4-5"] {
            let window = home.settings().window(&context(model, 1));
            assert_eq!(window, ClaudeWindow { window: 200_000, model: 200_000 }, "{model}");
        }
    }

    #[test]
    fn missing_or_broken_settings_leave_the_default() {
        let home = Home::new("broken");
        assert_eq!(home.window("claude-opus-5-6"), 400_000);
        for text in [
            "",
            "{\"autoCompactWindow\": 300",
            "[]",
            "null",
            r#"{"autoCompactWindow":50000}"#,
            r#"{"autoCompactWindow":true,"modelSettings":[1],"env":"x"}"#,
            r#"{"modelSettings":{"claude-opus-5-6":null}}"#,
        ] {
            home.write(".claude/settings.json", text);
            assert_eq!(home.window("claude-opus-5-6"), 400_000, "{text}");
        }
        // A rejected value does not take the rest of the file with it.
        home.write(
            ".claude/settings.json",
            r#"{"autoCompactWindow":300000,"modelSettings":{"claude-opus-5-6":{"autoCompactWindow":5}}}"#,
        );
        assert_eq!(home.window("claude-opus-5-6"), 300_000);
    }

    #[test]
    fn a_changed_setting_counts_on_the_next_read() {
        let home = Home::new("change");
        let records = [home.request(NEW, "claude-opus-5-6", 123_162)];
        assert_eq!(home.session(&records).window, 400_000);
        home.user(json!({"modelSettings":{"claude-opus-5-6":{"autoCompactWindow":600_000}}}));
        assert_eq!(home.session(&records).window, 600_000);
        home.user(json!({"modelSettings":{"claude-opus-5-6":{"autoCompactWindow":"auto"}}}));
        assert_eq!(home.session(&records).window, 400_000);
        home.write("app/.claude/settings.json", r#"{"autoCompactWindow":300000}"#);
        assert_eq!(home.session(&records).window, 300_000, "found although the last command ran in a subdirectory");
        std::fs::remove_file(home.0.join("app/.claude/settings.json")).unwrap();
        assert_eq!(home.session(&records).window, 400_000);
    }

    #[test]
    fn the_last_requests_model_decides() {
        let home = Home::new("switch");
        home.user(json!({"modelSettings":{"claude-sonnet-5":{"autoCompactWindow":300_000}}}));
        let mut records = vec![home.request(NEW, "claude-opus-5-6", 150_000)];
        let mut then = |model: &str, used: u64| {
            records.push(home.request(NEW, model, used));
            home.session(&records)
        };
        assert_eq!(then("claude-sonnet-5", 150_000), ClaudeWindow { window: 300_000, model: 1_000_000 });
        assert_eq!(then("claude-haiku-4-5-20251001", 150_000), ClaudeWindow { window: 200_000, model: 200_000 });
        assert_eq!(then("claude-opus-5-6", 390_000), ClaudeWindow { window: 400_000, model: 1_000_000 });
        // What the other model had room for says nothing about this one.
        assert_eq!(then("claude-haiku-4-5-20251001", 90_000), ClaudeWindow { window: 200_000, model: 200_000 });
    }

    #[test]
    fn a_conversation_beyond_its_window_has_the_models_until_compacted() {
        let home = Home::new("beyond");
        let model = "claude-opus-5-5";
        let mut records = vec![home.request("2.1.281", model, 450_000)];
        assert_eq!(home.session(&records).window, 1_000_000);
        // Resumed with a version that compacts at 400K.
        records.push(home.request(NEW, model, 460_000));
        assert_eq!(home.session(&records).window, 1_000_000);
        records.push(home.request(NEW, model, 380_000));
        assert_eq!(home.session(&records).window, 1_000_000, "smaller, but not compacted");
        records.push(compaction());
        assert_eq!(home.session(&records), ClaudeWindow::default());
        records.push(home.request(NEW, model, 40_000));
        assert_eq!(home.session(&records).window, 400_000);
        // The same for a window set by hand.
        home.user(json!({"autoCompactWindow":200_000}));
        assert_eq!(home.session(&records).window, 200_000);
        records.push(home.request(NEW, model, 201_000));
        assert_eq!(home.session(&records).window, 1_000_000);
    }

    #[test]
    fn a_request_beyond_the_known_window_shows_the_1m_variant() {
        let home = Home::new("variant");
        let mut records = vec![home.request(NEW, "claude-opus-4-6", 180_000)];
        assert_eq!(home.session(&records), ClaudeWindow { window: 200_000, model: 200_000 });
        records.push(home.request(NEW, "claude-opus-4-6", 260_000));
        assert_eq!(home.session(&records), ClaudeWindow { window: 1_000_000, model: 1_000_000 });
    }
}
