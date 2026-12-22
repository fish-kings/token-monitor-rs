//! Shared provider helpers (upstream `limits/providerHelpers.js`): plan
//! label text, loose-JSON lookups, the environment-aware home/config
//! paths, and a bounded, cancellable CLI runner.
//!
//! Everything here reads `ctx.env` (never the process environment directly)
//! so tests can point a provider at a scratch `HOME`.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::Env;
use crate::error::ProbeError;
use crate::probe::CancelToken;

// ---------------------------------------------------------------------------
// Plan labels
// ---------------------------------------------------------------------------

/// `PLAN_LABEL_ALIASES`.
pub fn plan_label_alias(raw: &str) -> Option<&'static str> {
    Some(match raw {
        "free" => "Free",
        "plus" => "Plus",
        "pro" => "Pro",
        "max" => "Max",
        "team" | "teams" => "Team",
        "enterprise" => "Enterprise",
        "ultra" => "Ultra",
        _ => return None,
    })
}

/// The default `cleanPlanText` prefixes.
pub const DEFAULT_PLAN_PREFIXES: &[&str] = &["claude", "chatgpt", "openai"];

/// `cleanPlanText(text, prefixes)`: lowercase words with vendor prefixes,
/// `_`/`-` separators and an email removed.
pub fn clean_plan_text(text: &str, prefixes: &[&str]) -> String {
    let raw = text.trim();
    if raw.is_empty() || raw.contains('@') {
        return String::new();
    }
    let mut clean = raw.to_string();
    // `^(?:a|b)[\s_-]+`, case-insensitive, repeated.
    'outer: loop {
        for prefix in prefixes {
            let head = clean.as_bytes().get(..prefix.len());
            if head.is_some_and(|h| h.eq_ignore_ascii_case(prefix.as_bytes())) && clean.is_char_boundary(prefix.len()) {
                let rest = &clean[prefix.len()..];
                let trimmed = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-');
                if trimmed.len() < rest.len() {
                    clean = trimmed.to_string();
                    continue 'outer;
                }
            }
        }
        break;
    }
    let spaced: String = clean.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    spaced.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// `displayPlanWord`.
pub fn display_plan_word(word: &str) -> String {
    let lower = word.to_lowercase();
    if ["ai", "api", "cbp", "gpt", "k12"].contains(&lower.as_str()) {
        return lower.to_uppercase();
    }
    let mut chars = word.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// `displayPlanText(raw, maxWords)`; `None` shows every word.
pub fn display_plan_text(raw: &str, max_words: Option<usize>) -> String {
    let words = raw.split_whitespace();
    let visible: Vec<String> = match max_words {
        Some(n) => words.take(n).map(display_plan_word).collect(),
        None => words.map(display_plan_word).collect(),
    };
    visible.join(" ")
}

/// `planLabelFromParts(...parts)`: the first non-empty part as a plan label.
pub fn plan_label_from_parts(parts: &[&str]) -> String {
    let text = parts.iter().find(|p| !p.is_empty()).copied().unwrap_or("");
    let raw = clean_plan_text(text, DEFAULT_PLAN_PREFIXES);
    if raw.is_empty() {
        return String::new();
    }
    if let Some(alias) = plan_label_alias(&raw) {
        return alias.to_string();
    }
    display_plan_text(&raw, Some(3))
}

// ---------------------------------------------------------------------------
// Loose JSON
// ---------------------------------------------------------------------------

/// `valueFromAliases`: the first alias that is present and not null.
pub fn alias<'a>(object: &'a Value, aliases: &[&str]) -> Option<&'a Value> {
    let map = object.as_object()?;
    aliases.iter().find_map(|k| map.get(*k).filter(|v| !v.is_null()))
}

/// `String(a || b || …)`: the first truthy string/number field, trimmed.
pub fn text_of(object: &Value, keys: &[&str]) -> String {
    for key in keys {
        match object.get(*key) {
            Some(Value::String(s)) if !s.is_empty() => return s.trim().to_string(),
            Some(Value::Number(n)) if n.as_f64() != Some(0.0) => return n.to_string(),
            _ => {}
        }
    }
    String::new()
}

/// A field that is an object, or `Null`.
pub fn object_or_null<'a>(value: &'a Value, key: &str) -> &'a Value {
    match value.get(key) {
        Some(v) if v.is_object() => v,
        _ => &Value::Null,
    }
}

/// `parseBoolean(value, fallback)`.
pub fn parse_boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        None | Some(Value::Null) => fallback,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) if s.is_empty() => fallback,
        Some(other) => {
            let text = match other {
                Value::String(s) => s.trim().to_lowercase(),
                v => v.to_string(),
            };
            !["0", "false", "no", "off"].contains(&text.as_str())
        }
    }
}

/// `nowIso(ms)`.
pub fn now_iso(ms: i64) -> String {
    tm_core::limits::util::iso_from_ms(ms)
}

// ---------------------------------------------------------------------------
// Environment and paths
// ---------------------------------------------------------------------------

/// `envValue(env, name)`: exact name first, then case-insensitive.
pub fn env_value<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).or_else(|| env.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v)).map(String::as_str)
}

/// A non-blank env value.
pub fn env_text(env: &Env, name: &str) -> Option<String> {
    env_value(env, name).map(str::trim).filter(|v| !v.is_empty()).map(str::to_string)
}

/// `os.homedir()` as the probe's environment sees it.
pub fn home_dir(env: &Env) -> Option<PathBuf> {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env_text(env, var).map(PathBuf::from).or_else(crate::credentials::sources::home_dir)
}

/// `env[var] || path.join(home, rel)`.
pub fn config_dir(env: &Env, var: &str, rel: &str) -> Option<PathBuf> {
    match env_value(env, var).filter(|v| !v.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => home_dir(env).map(|h| h.join(rel)),
    }
}

/// Upstream's `platform` names (`darwin`, `linux`, `win32`).
pub fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        "linux"
    }
}

/// `uniqueStrings`.
pub fn unique_strings(values: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !value.is_empty() && !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

/// `with<Tool>PathHints`: prepend install directories to `PATH`.
pub fn with_path_hints(env: &Env, hints: &[String]) -> Env {
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    let key = env.keys().find(|k| k.eq_ignore_ascii_case("path")).cloned().unwrap_or_else(|| "PATH".into());
    let current = env.get(&key).cloned().unwrap_or_default();
    let joined = unique_strings(hints.iter().cloned().chain(current.split(delimiter).map(str::to_string)))
        .join(&delimiter.to_string());
    let mut out = env.clone();
    out.insert(key, joined);
    out
}

/// `existing<Tool>CommandCandidates`: absolute candidates must exist; bare
/// names are resolved through `PATH` at spawn time.
pub fn existing_command_candidates(candidates: &[String]) -> Vec<String> {
    candidates
        .iter()
        .filter(|c| !Path::new(c.as_str()).is_absolute() || Path::new(c.as_str()).exists())
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------

/// A finished child process.
#[derive(Debug, Clone, Default)]
pub struct ProcessOutput {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<i32>,
}

impl ProcessOutput {
    pub fn success(&self) -> bool {
        self.code == Some(0)
    }
}

/// How to run a CLI.
#[derive(Debug, Clone)]
pub struct ProcessSpec<'a> {
    pub command: &'a str,
    pub args: Vec<String>,
    /// The child's complete environment.
    pub env: Env,
    pub cwd: Option<&'a Path>,
    pub timeout: Duration,
    /// Cap on captured stdout (`maxBuffer`).
    pub max_output: usize,
}

/// Run a child to completion with stdin closed: killed (with its process
/// group on Unix) on timeout or cancellation. Spawn failure keeps the OS
/// error code (`ENOENT`) so callers can try the next candidate.
pub fn run_process(spec: &ProcessSpec<'_>, cancel: &CancelToken) -> Result<ProcessOutput, ProbeError> {
    cancel.check()?;
    let mut command = Command::new(spec.command);
    command
        .args(&spec.args)
        .env_clear()
        .envs(&spec.env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = spec.cwd {
        command.current_dir(cwd);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    let mut child = command.spawn().map_err(|e| {
        let code = if e.kind() == std::io::ErrorKind::NotFound { "ENOENT" } else { "ESPAWN" };
        ProbeError::unavailable(format!("{} could not start", spec.command)).with_code(code)
    })?;
    let max = spec.max_output.max(1024);
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out = std::thread::spawn(move || read_capped(stdout.as_mut(), max));
    let err = std::thread::spawn(move || read_capped(stderr.as_mut(), 64 * 1024));
    let started = Instant::now();
    let kill = |child: &mut std::process::Child| {
        #[cfg(unix)]
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    };
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(_) => {
                kill(&mut child);
                return Err(ProbeError::unavailable(format!("{} could not be awaited", spec.command)));
            }
        }
        if cancel.is_cancelled() {
            kill(&mut child);
            return Err(ProbeError::aborted("cancelled"));
        }
        if started.elapsed() >= spec.timeout {
            kill(&mut child);
            return Err(ProbeError::request_timeout(format!("{} timed out", spec.command)));
        }
        std::thread::sleep(Duration::from_millis(25));
    };
    let (stdout, overflow) = out.join().unwrap_or_default();
    let (stderr, _) = err.join().unwrap_or_default();
    if overflow {
        return Err(
            ProbeError::unavailable("output exceeded its buffer").with_code("ERR_CHILD_PROCESS_STDIO_MAXBUFFER")
        );
    }
    Ok(ProcessOutput { stdout, stderr, code: status.code() })
}

fn read_capped(pipe: Option<&mut impl Read>, max: usize) -> (String, bool) {
    let Some(pipe) = pipe else { return (String::new(), false) };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut overflow = false;
    loop {
        match pipe.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if buf.len() + n > max {
                    overflow = true;
                    // Keep draining so the child is never blocked on a full pipe.
                    continue;
                }
                buf.extend_from_slice(&chunk[..n]);
            }
        }
    }
    (String::from_utf8_lossy(&buf).into_owned(), overflow)
}

/// `stripAnsiCodes`.
pub fn strip_ansi(text: &str) -> String {
    let bytes: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != '\u{1b}' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        let next = bytes.get(i + 1).copied();
        match next {
            // CSI: ESC [ params intermediates final
            Some('[') => {
                let mut j = i + 2;
                while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == ';' || bytes[j] == '?') {
                    j += 1;
                }
                while j < bytes.len() && (' '..='/').contains(&bytes[j]) {
                    j += 1;
                }
                if j < bytes.len() && ('@'..='~').contains(&bytes[j]) {
                    i = j + 1;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            Some('(') | Some(')') if bytes.get(i + 2).is_some_and(|c| c.is_ascii_alphanumeric()) => i += 3,
            Some('7') | Some('8') | Some('=') | Some('>') => {
                let mut j = i + 2;
                while j < bytes.len() && bytes[j] != '\u{1b}' {
                    j += 1;
                }
                i = j;
            }
            _ => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Base64
// ---------------------------------------------------------------------------

/// Lenient base64 / base64url engine: either alphabet (normalised to the
/// URL-safe one by [`base64_decode_lenient`]), padding optional, trailing
/// bits ignored -- like Node's `Buffer.from(text, 'base64url')`.
const LENIENT_B64: base64::engine::GeneralPurpose = base64::engine::GeneralPurpose::new(
    &base64::alphabet::URL_SAFE,
    base64::engine::GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
);

/// Decode base64 or base64url text (padding optional, alphabets mixable).
/// A dangling final sextet is dropped as Node does; any other invalid
/// character gives `None`.
pub fn base64_decode_lenient(text: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let mut clean: String = text
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '+' => '-',
            '/' => '_',
            c => c,
        })
        .collect();
    if clean.len() % 4 == 1 {
        clean.pop();
    }
    LENIENT_B64.decode(clean).ok()
}

/// Base64url without padding (`digest('base64url')`).
pub fn base64url_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn plan_text_follows_provider_helpers() {
        assert_eq!(clean_plan_text("claude_max", DEFAULT_PLAN_PREFIXES), "max");
        assert_eq!(clean_plan_text("ChatGPT-Plus", DEFAULT_PLAN_PREFIXES), "plus");
        assert_eq!(clean_plan_text("a@b.c", DEFAULT_PLAN_PREFIXES), "");
        assert_eq!(plan_label_from_parts(&["", "pro"]), "Pro");
        assert_eq!(plan_label_from_parts(&["default_claude_max_5x"]), "Default Claude Max");
        assert_eq!(display_plan_text("self serve api tier", None), "Self Serve API Tier");
    }

    #[test]
    fn json_and_boolean_helpers() {
        let v = json!({ "a": null, "b": 2, "c": "x" });
        assert_eq!(alias(&v, &["a", "b"]), Some(&json!(2)));
        assert_eq!(text_of(&v, &["a", "c"]), "x");
        assert!(!parse_boolean(Some(&json!("off")), true));
        assert!(parse_boolean(Some(&json!("")), true));
        assert!(!parse_boolean(None, false));
    }

    #[test]
    fn strips_ansi_sequences() {
        assert_eq!(strip_ansi("\u{1b}[1;32mCurrent\u{1b}[0m session"), "Current session");
    }
}
