//! Shared paths and process helpers (upstream `src/shared/config.js` as the
//! agent uses it): the shared data directory, `parseArgs`, `.env` loading,
//! the default device id, and the PID file.
//!
//! The rewrite shares upstream's data directory but only ever writes its own
//! `rs-*` files there.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// The environment as a map (tests pass their own).
pub type Env = BTreeMap<String, String>;

pub fn process_env() -> Env {
    std::env::vars().collect()
}

/// `sharedDataDir({env})`: `TOKEN_MONITOR_SHARED_DIR`, else the platform's
/// `Token Monitor` application-data directory.
pub fn shared_data_dir(env: &Env) -> PathBuf {
    if let Some(dir) = env.get("TOKEN_MONITOR_SHARED_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(dir);
    }
    let home =
        env.get("HOME").or_else(|| env.get("USERPROFILE")).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join("Token Monitor")
    } else if cfg!(target_os = "windows") {
        env.get("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Token Monitor")
    } else {
        env.get("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")).join("Token Monitor")
    }
}

/// A parsed flag value (`parseArgs`): a string, or `true` for a bare flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Arg {
    Flag,
    Value(String),
}

impl Arg {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Arg::Value(v) => Some(v),
            Arg::Flag => None,
        }
    }

    /// JavaScript truthiness of the parsed value.
    pub fn truthy(&self) -> bool {
        match self {
            Arg::Flag => true,
            Arg::Value(v) => !v.is_empty(),
        }
    }
}

/// `parseArgs(argv)`: `--key value`, `--key=value`, bare `--key` = true.
/// Positionals are ignored.
pub fn parse_args(argv: &[String]) -> BTreeMap<String, Arg> {
    let mut args = BTreeMap::new();
    let mut index = 0;
    while index < argv.len() {
        let token = &argv[index];
        index += 1;
        let Some(stripped) = token.strip_prefix("--") else { continue };
        if stripped.is_empty() {
            continue;
        }
        if let Some((key, value)) = stripped.split_once('=') {
            args.insert(key.to_string(), Arg::Value(value.to_string()));
            continue;
        }
        match argv.get(index) {
            Some(next) if !next.is_empty() && !next.starts_with("--") => {
                args.insert(stripped.to_string(), Arg::Value(next.clone()));
                index += 1;
            }
            _ => {
                args.insert(stripped.to_string(), Arg::Flag);
            }
        }
    }
    args
}

/// `defaultDeviceId()`: the hostname as a slug.
pub fn default_device_id() -> String {
    tm_core::device::default_device_id(&hostname())
}

pub fn hostname() -> String {
    let mut buf = [0u8; 256];
    // SAFETY: gethostname writes at most `buf.len()` bytes into the buffer.
    #[cfg(unix)]
    unsafe {
        if libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) == 0 {
            let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
            return String::from_utf8_lossy(&buf[..end]).into_owned();
        }
    }
    let _ = &mut buf;
    std::env::var("COMPUTERNAME").or_else(|_| std::env::var("HOSTNAME")).unwrap_or_default()
}

/// `loadDotEnv()`: upstream loads `.env` from the package root without
/// overriding variables already set. The rewrite's package root is the
/// directory that holds the `tm` executable.
pub fn load_dot_env(env: &mut Env) {
    let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else { return };
    load_dot_env_file(&dir.join(".env"), env);
}

pub fn load_dot_env_file(path: &Path, env: &mut Env) {
    let Ok(text) = std::fs::read_to_string(path) else { return };
    for (key, value) in parse_dot_env(&text) {
        if let std::collections::btree_map::Entry::Vacant(slot) = env.entry(key.clone()) {
            // SAFETY: called on the main thread before any worker starts.
            unsafe { std::env::set_var(&key, &value) };
            slot.insert(value);
        }
    }
}

/// A `dotenv`-compatible parser: `KEY=value`, optional `export `, quotes,
/// `#` comments.
pub fn parse_dot_env(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else { continue };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.' || c == '-') {
            continue;
        }
        let value = value.trim();
        let value = if let Some(q) = value.chars().next().filter(|c| matches!(c, '"' | '\'' | '`')) {
            match value[1..].find(q) {
                Some(end) => {
                    let inner = &value[1..1 + end];
                    if q == '"' { inner.replace("\\n", "\n") } else { inner.to_string() }
                }
                None => value.to_string(),
            }
        } else {
            value.split(" #").next().unwrap_or("").trim().to_string()
        };
        out.push((key.to_string(), value));
    }
    out
}

/// `pidFilePath()`: the rewrite's own `rs-agent.pid`.
pub fn pid_file_path(env: &Env) -> PathBuf {
    shared_data_dir(env).join("rs-agent.pid")
}

/// `readJson(path, fallback)`.
pub fn read_json(path: &Path) -> Option<Value> {
    let text = std::fs::read_to_string(path).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&text).ok()
}

/// `writeJsonAtomic(path, value)`.
pub fn write_json_atomic(path: &Path, value: &Value) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let temp = PathBuf::from(format!("{}.tmp", path.display()));
    std::fs::write(&temp, format!("{}\n", serde_json::to_string_pretty(value).unwrap_or_default()))?;
    std::fs::rename(&temp, path)
}

/// Upstream's `appVersion()` for this binary.
pub fn app_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// `process.stdin.isTTY && process.stdout.isTTY && !process.env.CI`.
pub fn interactive(env: &Env) -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal() && env.get("CI").is_none_or(|v| v.is_empty())
}

/// `parseBoolean(value, fallback)` (`limits/collector.js`).
pub fn parse_boolean(value: Option<&str>, fallback: bool) -> bool {
    match value.map(|v| v.trim().to_lowercase()) {
        Some(v) if ["1", "true", "yes", "on"].contains(&v.as_str()) => true,
        Some(v) if ["0", "false", "no", "off"].contains(&v.as_str()) => false,
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_args_matches_upstream() {
        let a = parse_args(&argv(&["run", "--hub", "http://x", "--watch=false", "--once", "--secret="]));
        assert_eq!(a.get("hub"), Some(&Arg::Value("http://x".into())));
        assert_eq!(a.get("watch"), Some(&Arg::Value("false".into())));
        assert_eq!(a.get("once"), Some(&Arg::Flag));
        assert_eq!(a.get("secret"), Some(&Arg::Value(String::new())));
        assert!(!a.contains_key("run"));
    }

    #[test]
    fn dot_env_parsing() {
        let parsed = parse_dot_env("# c\nexport A=1\nB=\"two words\"\nC='x' \nD=v # note\n");
        assert_eq!(
            parsed,
            vec![
                ("A".into(), "1".into()),
                ("B".into(), "two words".into()),
                ("C".into(), "x".into()),
                ("D".into(), "v".into())
            ]
        );
    }

    #[test]
    fn shared_dir_override() {
        let env: Env = [("TOKEN_MONITOR_SHARED_DIR".to_string(), "/tmp/x".to_string())].into();
        assert_eq!(shared_data_dir(&env), PathBuf::from("/tmp/x"));
    }
}
