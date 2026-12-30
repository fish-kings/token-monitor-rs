//! Live session evidence for [`tm_core::session_live`]: the transcript turn
//! readers and the provider activity registries upstream projects into each
//! session (`turnEnded`, Codex `waitingForInput`, `liveActivity`, context
//! headroom, Claude prompt cache).
//!
//! Ports:
//! - `providers/codex/sessionContext.js` `readCodexSessionState` (rollout
//!   tail: `task_started` / `task_complete` / `turn_aborted`, open
//!   `request_user_input` calls, `token_count` context), with
//!   `transcript.js` zstd rollouts and `sessionIdentity.js` native ids;
//! - `providers/claude/sessionMetadata.js` transcript index (`stop_reason`,
//!   `userSinceStop`, turn interrupts, prompts, context usage, oversized
//!   records) + `subagentWorkingAfter`, and `sessionPromptCache.js`;
//! - `providers/claude/sessionActivity.js` (the `~/.claude/sessions/<pid>.json`
//!   registry, validated against `processStarts.js`);
//! - `t3/sessionActivity.js` (T3 Code's `statev2.sqlite` live runs) and the
//!   Codex `transcriptReading` fallback in `providers/codex/sessionActivity.js`.
//!
//! Every read is bounded and read-only; caches keep only per-file indexes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;
use tm_core::session_live::{
    ActivityState, LiveActivity, LiveFacts, LiveFactsMap, ObservedState, RUNNING_WINDOW_MS, SessionRef, activity_state,
    normalize_reasoning_effort,
};

const TAIL_READ_BUDGETS: [u64; 2] = [256 * 1024, 1024 * 1024];
const TURN_READ_MAX_BYTES: u64 = 8 * 1024 * 1024;
const MAX_METADATA_LINE_BYTES: usize = 64 * 1024;
const MAX_PENDING_INPUT_CALLS: usize = 32;
const LONG_LINE_HEAD_BYTES: usize = 64 * 1024;
const LONG_LINE_TAIL_BYTES: usize = 8 * 1024;
const MAX_COMPRESSED_BYTES: u64 = 32 * 1024 * 1024;
const MAX_DECODED_BYTES: usize = 64 * 1024 * 1024;
const MAX_REGISTRY_BYTES: u64 = 64 * 1024;
const MAX_SESSIONS: usize = 256;
const CACHE_LIMIT: usize = 512;

/// A session the caller wants evidence for.
#[derive(Debug, Clone)]
pub struct SessionQuery {
    /// `client:sessionId`
    pub key: String,
    pub client: String,
    pub session_id: String,
    pub last_used_ms: i64,
}

/// Where the readers look (`homeDir`, `CODEX_HOME`, `CLAUDE_CONFIG_DIR`,
/// `T3CODE_HOME`).
#[derive(Debug, Clone)]
pub struct Roots {
    pub codex_home: PathBuf,
    pub claude_config: PathBuf,
    pub t3_home: PathBuf,
}

impl Roots {
    pub fn from_env() -> Option<Roots> {
        let home = std::env::var_os("HOME").map(PathBuf::from)?;
        let env_dir = |key: &str| std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty());
        let expand = |v: String| match v.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None if v == "~" => home.clone(),
            None => PathBuf::from(v),
        };
        Some(Roots {
            codex_home: env_dir("CODEX_HOME").map(expand).unwrap_or_else(|| home.join(".codex")),
            claude_config: env_dir("CLAUDE_CONFIG_DIR").map(expand).unwrap_or_else(|| home.join(".claude")),
            t3_home: env_dir("T3CODE_HOME").map(expand).unwrap_or_else(|| home.join(".t3")),
        })
    }
}

/// `isSafeSessionId`: one path segment.
pub fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['\0', '/', '\\'])
}

fn iso_ms(value: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(value.trim()).ok().map(|d| d.timestamp_millis())
}

fn file_mtime_ms(meta: &std::fs::Metadata) -> f64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0)
}

#[cfg(unix)]
fn identity(meta: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("{}:{}", meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn identity(meta: &std::fs::Metadata) -> String {
    format!("{}", meta.len())
}

// ------------------------------------------------------------------ codex

/// `readCodexSessionState` result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexState {
    pub turn_ended: Option<bool>,
    pub waiting_for_input: bool,
    pub context_tokens: u64,
    pub context_window: u64,
    pub latest_model: Option<Option<String>>,
    pub reasoning_effort: Option<Option<String>>,
}

#[derive(Debug, Clone, Default)]
struct CodexIndex {
    state: CodexState,
    pending: Vec<String>,
    trailing: Vec<u8>,
    dropping: bool,
    identity: String,
    size: u64,
    mtime: f64,
}

fn turn_context_prefix(prefix: &str) -> bool {
    // `{"timestamp":"…","ordinal":N,"type":"turn_context"`, type first or
    // after timestamp and an optional root ordinal.
    let re = regex_lite_turn_context();
    re.is_match(prefix)
}

fn regex_lite_turn_context() -> &'static regex::Regex {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(
            r#"^\s*\{\s*(?:"timestamp"\s*:\s*"(?:\\.|[^"\\])*"\s*,\s*)?(?:"ordinal"\s*:\s*(?:0|[1-9]\d*)\s*,\s*)?"type"\s*:\s*"turn_context"\s*[,}]"#,
        )
        .expect("turn_context regex")
    })
}

pub(crate) fn codex_context(info: &Value) -> Option<(u64, u64)> {
    let usage = info.get("last_token_usage").or_else(|| info.get("lastTokenUsage"));
    let tokens = usage
        .and_then(|u| u.get("total_tokens").or_else(|| u.get("totalTokens")))
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    let window = ["model_context_window", "modelContextWindow", "context_window", "contextWindow"]
        .iter()
        .find_map(|k| info.get(*k).and_then(Value::as_f64))
        .unwrap_or(0.0);
    (tokens >= 1.0 && window >= 1.0).then_some((tokens.floor() as u64, window.floor() as u64))
}

fn codex_apply_line(index: &mut CodexIndex, line: &[u8], position: u64, context_start: u64) {
    let prefix = String::from_utf8_lossy(&line[..line.len().min(512)]);
    static CONFIG: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let configuration = prefix.contains("\"turn_context\"")
        && CONFIG.get_or_init(|| regex::Regex::new(r#""type"\s*:\s*"turn_context""#).expect("regex")).is_match(&prefix);
    if configuration && position >= context_start {
        index.state.reasoning_effort = Some(None);
    }
    if position >= context_start && turn_context_prefix(&prefix) {
        index.state.latest_model = Some(None);
    }
    if line.is_empty() || line.len() > MAX_METADATA_LINE_BYTES {
        return;
    }
    let Ok(entry) = serde_json::from_slice::<Value>(line) else { return };
    if !entry.is_object() {
        return;
    }
    let payload = entry.get("payload").filter(|p| p.is_object()).unwrap_or(&entry);
    let kind = |v: &Value| v.get("type").and_then(Value::as_str).map(str::to_string);
    if kind(&entry).as_deref() == Some("turn_context") && position >= context_start {
        index.state.latest_model = Some(payload.get("model").and_then(Value::as_str).map(str::to_string));
        let effort =
            if payload.get("effort").is_some() { payload.get("effort") } else { payload.get("reasoning_effort") };
        index.state.reasoning_effort = Some(normalize_reasoning_effort(effort.and_then(Value::as_str)));
    }
    let payload_type = kind(payload);
    if payload_type.as_deref() == Some("token_count")
        && position >= context_start
        && let Some(info) = payload.get("info")
        && let Some((tokens, window)) = codex_context(info)
    {
        index.state.context_tokens = tokens;
        index.state.context_window = window;
    }
    match payload_type.as_deref() {
        Some("task_complete") | Some("turn_aborted") => {
            index.state.turn_ended = Some(true);
            index.pending.clear();
        }
        Some("task_started") => {
            index.state.reasoning_effort = Some(None);
            index.state.turn_ended = Some(false);
            index.pending.clear();
        }
        _ => {}
    }
    let call_id = payload.get("call_id").and_then(Value::as_str).filter(|c| c.len() <= 256).unwrap_or("");
    if !call_id.is_empty()
        && payload_type.as_deref() == Some("function_call")
        && payload.get("name").and_then(Value::as_str) == Some("request_user_input")
    {
        if index.pending.len() < MAX_PENDING_INPUT_CALLS && !index.pending.iter().any(|c| c == call_id) {
            index.pending.push(call_id.to_string());
        }
    } else if !call_id.is_empty() && payload_type.as_deref() == Some("function_call_output") {
        index.pending.retain(|c| c != call_id);
    }
}

fn codex_consume(index: &mut CodexIndex, chunk: &[u8], start: u64, context_start: u64) {
    let mut bytes = std::mem::take(&mut index.trailing);
    let base = start - bytes.len() as u64;
    bytes.extend_from_slice(chunk);
    let mut line_start = 0;
    for i in 0..bytes.len() {
        if bytes[i] != b'\n' {
            continue;
        }
        if !index.dropping {
            codex_apply_line(index, &bytes[line_start..i], base + line_start as u64, context_start);
        }
        index.dropping = false;
        line_start = i + 1;
    }
    let remainder = &bytes[line_start..];
    if index.dropping || remainder.len() > MAX_METADATA_LINE_BYTES {
        if !index.dropping {
            let r = remainder.to_vec();
            codex_apply_line(index, &r, base + line_start as u64, context_start);
        }
        index.trailing.clear();
        index.dropping = true;
    } else {
        index.trailing = remainder.to_vec();
    }
}

fn codex_finish(index: &mut CodexIndex, end: u64, context_start: u64) {
    if !index.dropping {
        let t = index.trailing.clone();
        codex_apply_line(index, &t, end - t.len() as u64, context_start);
    }
    index.state.waiting_for_input = index.state.turn_ended != Some(true) && !index.pending.is_empty();
}

/// `readCompressedCodexTranscript`: every zstd frame, bounded.
fn read_compressed(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_COMPRESSED_BYTES {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut decoder = zstd::stream::read::Decoder::new(file).ok()?;
    let mut out = Vec::new();
    (&mut decoder).take(MAX_DECODED_BYTES as u64 + 1).read_to_end(&mut out).ok()?;
    (out.len() <= MAX_DECODED_BYTES).then_some(out)
}

fn codex_cache() -> &'static Mutex<HashMap<PathBuf, CodexIndex>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<PathBuf, CodexIndex>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// `readCodexSessionState(filePath)`: context, turn state and effort from
/// the rollout's tail; append-only updates read only the new bytes.
pub fn read_codex_session_state(path: &Path) -> CodexState {
    read_codex_inner(path).unwrap_or_default()
}

fn read_codex_inner(path: &Path) -> Option<CodexState> {
    let meta = std::fs::metadata(path).ok()?;
    let (size, mtime, id) = (meta.len(), file_mtime_ms(&meta), identity(&meta));
    let cached = codex_cache().lock().ok()?.get(path).cloned();
    if let Some(c) = &cached
        && c.identity == id
        && c.size == size
        && c.mtime == mtime
    {
        return Some(c.state.clone());
    }
    let compressed = path.to_string_lossy().ends_with(".jsonl.zst");
    let append = !compressed && cached.as_ref().is_some_and(|c| c.identity == id && size > c.size);
    let mut index = match (append, cached) {
        (true, Some(c)) => c,
        _ => CodexIndex::default(),
    };
    if compressed {
        let bytes = read_compressed(path)?;
        let len = bytes.len() as u64;
        let start = len.saturating_sub(TURN_READ_MAX_BYTES);
        let context_start = len.saturating_sub(TAIL_READ_BUDGETS[1]);
        index.dropping = start > 0;
        let mut position = start;
        while position < len {
            let end = (position + TAIL_READ_BUDGETS[0]).min(len);
            codex_consume(&mut index, &bytes[position as usize..end as usize], position, context_start);
            position = end;
        }
        codex_finish(&mut index, len, context_start);
    } else {
        let mut file = File::open(path).ok()?;
        let (start, context_start) = if append {
            (index.size, 0)
        } else {
            // Widen only for an absent turn boundary; context uses the newest 1 MiB.
            let boundary =
                regex::bytes::Regex::new(r#""type"\s*:\s*"(?:task_complete|task_started|turn_aborted)""#).ok()?;
            let mut start = size;
            let mut first = true;
            let mut found = false;
            while start > 0 && size - start < TURN_READ_MAX_BYTES {
                let length = (if first { TAIL_READ_BUDGETS[1] } else { TAIL_READ_BUDGETS[0] }).min(start);
                first = false;
                start -= length;
                let mut buf = vec![0; (length + 128).min(size - start) as usize];
                file.seek(SeekFrom::Start(start)).ok()?;
                file.read_exact(&mut buf).ok()?;
                found = found || boundary.is_match(&buf);
                if size - start >= TAIL_READ_BUDGETS[1] && found {
                    break;
                }
            }
            index.dropping = start > 0;
            (start, size.saturating_sub(TAIL_READ_BUDGETS[1]))
        };
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut position = start;
        let mut buf = vec![0; TAIL_READ_BUDGETS[0] as usize];
        while position < size {
            let length = (size - position).min(TAIL_READ_BUDGETS[0]) as usize;
            file.read_exact(&mut buf[..length]).ok()?;
            let chunk = buf[..length].to_vec();
            codex_consume(&mut index, &chunk, position, context_start);
            position += length as u64;
        }
        codex_finish(&mut index, size, context_start);
    }
    index.identity = id;
    index.size = size;
    index.mtime = mtime;
    let state = index.state.clone();
    if let Ok(mut cache) = codex_cache().lock() {
        if cache.len() >= CACHE_LIMIT
            && !cache.contains_key(path)
            && let Some(k) = cache.keys().next().cloned()
        {
            cache.remove(&k);
        }
        cache.insert(path.to_path_buf(), index);
    }
    Some(state)
}

/// `codexSessionFile(home, sessionId)`: `sessions/YYYY/MM/DD/<id>.jsonl`,
/// then the archived spellings, plain before `.zst`.
pub fn codex_session_file(roots: &Roots, session_id: &str) -> Option<PathBuf> {
    if !is_safe_session_id(session_id) {
        return None;
    }
    let re = regex::Regex::new(r"^rollout-(\d{4})-(\d{2})-(\d{2})T").ok()?;
    let caps = re.captures(session_id)?;
    let (y, m, d) = (&caps[1], &caps[2], &caps[3]);
    let name = format!("{session_id}.jsonl");
    let dated = roots.codex_home.join("sessions").join(y).join(m).join(d).join(&name);
    let archived_root = roots.codex_home.join("archived_sessions");
    let archived = archived_root.join(y).join(m).join(d).join(&name);
    let flat = archived_root.join(&name);
    for suffix in ["", ".zst"] {
        for candidate in [&dated, &archived, &flat] {
            let path = PathBuf::from(format!("{}{suffix}", candidate.display()));
            let meta = if suffix.is_empty() { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
            if meta.is_ok_and(|m| m.is_file()) {
                return Some(path);
            }
        }
    }
    None
}

/// `nativeIdForFile`: the `session_meta` header's id (first line).
pub fn codex_native_id(path: &Path) -> Option<String> {
    let first: Vec<u8> = if path.to_string_lossy().ends_with(".zst") {
        let bytes = read_compressed(path)?;
        bytes.split(|b| *b == b'\n').next()?.to_vec()
    } else {
        let mut file = File::open(path).ok()?;
        let mut out = Vec::new();
        let mut buf = vec![0; 64 * 1024];
        loop {
            let n = file.read(&mut buf).ok()?;
            if n == 0 {
                break;
            }
            if let Some(nl) = buf[..n].iter().position(|b| *b == b'\n') {
                out.extend_from_slice(&buf[..nl]);
                break;
            }
            out.extend_from_slice(&buf[..n]);
            if out.len() > 8 * 1024 * 1024 {
                return None;
            }
        }
        out
    };
    let v: Value = serde_json::from_slice(&first).ok()?;
    (v.get("type").and_then(Value::as_str) == Some("session_meta"))
        .then(|| v.get("payload")?.get("id")?.as_str().map(str::to_string))
        .flatten()
}

// ------------------------------------------------------------------ claude

#[derive(Debug, Clone, Default)]
pub(crate) struct ClaudeIndex {
    stop_reason: String,
    user_since_stop: bool,
    local_command_caveat: bool,
    trailing: Vec<u8>,
    dropping: bool,
    head: Vec<u8>,
    tail: Vec<u8>,
    context_observed: bool,
    pub(crate) context_tokens: u64,
    context_window: u64,
    prompt_cache: Option<Option<(i64, u32)>>,
    previous_message: String,
    /// `customTitle` / `aiTitle` (`readSessionTitle`).
    custom_title: String,
    ai_title: String,
    /// `latestModel` / `reasoningEffort`: `None` until a record states one,
    /// `Some(None)` for an explicit clear.
    latest_model: Option<String>,
    reasoning_effort: Option<Option<String>>,
    identity: String,
    size: u64,
    mtime: f64,
}

/// `claudeContextWindow(model)`
pub fn claude_context_window(model: &str) -> u64 {
    let value = model.to_lowercase();
    if value.is_empty() {
        return 0;
    }
    if value.contains("[1m]") {
        return 1_000_000;
    }
    static RE: std::sync::OnceLock<(regex::Regex, regex::Regex)> = std::sync::OnceLock::new();
    let (native, provider) = RE.get_or_init(|| {
        let end = r"(?:$|[-@:\[])";
        (
            regex::Regex::new(&format!(
                r"^claude-(?:opus-(?:5{end}|4-(?:7|8){end})|sonnet-5{end}|fable-5(?:[.-]1)?{end}|mythos-(?:5(?:[.-]1)?{end}|preview{end}))"
            ))
            .expect("claude 1m regex"),
            regex::Regex::new(&format!(r"^(?:(?:global|us|eu|apac|au|jp)\.)?anthropic\.claude-sonnet-5{end}"))
                .expect("claude provider regex"),
        )
    });
    if native.is_match(&value) || provider.is_match(&value) { 1_000_000 } else { 200_000 }
}

pub(crate) fn token_count(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse::<u64>().ok(),
        _ => None,
    }
}

/// `currentContextUsage`: the last serving iteration.
pub(crate) fn current_usage(usage: &Value) -> &Value {
    if let Some(iterations) = usage.get("iterations").and_then(Value::as_array) {
        for it in iterations.iter().rev() {
            let t = it.get("type").and_then(Value::as_str);
            if t == Some("message") || t == Some("fallback_message") {
                return it;
            }
        }
    }
    usage
}

pub(crate) fn claude_apply_context(index: &mut ClaudeIndex, model: &str, usage: &Value) {
    if !usage.is_object() {
        return;
    }
    let m = current_usage(usage);
    let Some(input) = token_count(m.get("input_tokens")) else { return };
    let optional = |k: &str| if m.get(k).is_none() { Some(0) } else { token_count(m.get(k)) };
    let (Some(creation), Some(read)) = (optional("cache_creation_input_tokens"), optional("cache_read_input_tokens"))
    else {
        return;
    };
    let total = input + creation + read;
    if total == 0 {
        return;
    }
    index.context_observed = true;
    index.context_tokens = total;
    index.context_window = claude_context_window(model);
}

fn clear_context(index: &mut ClaudeIndex) {
    index.context_observed = true;
    index.context_tokens = 0;
    index.context_window = 0;
}

/// `applyPromptCacheEntry(state, entry, 'claude')`
fn apply_prompt_cache(index: &mut ClaudeIndex, entry: &Value) {
    let Some(at) = entry.get("timestamp").and_then(Value::as_str).and_then(iso_ms).filter(|a| *a > 0) else { return };
    if entry.get("isSidechain") == Some(&Value::Bool(true)) {
        return;
    }
    if entry.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        || entry.get("isCompactSummary") == Some(&Value::Bool(true))
    {
        index.prompt_cache = Some(None);
        index.previous_message.clear();
        return;
    }
    if entry.get("type").and_then(Value::as_str) != Some("assistant") {
        return;
    }
    let message = entry.get("message");
    let Some(usage) = message.and_then(|m| m.get("usage")).filter(|u| u.is_object()) else { return };
    if entry.get("isApiErrorMessage") == Some(&Value::Bool(true)) {
        return;
    }
    let id = message.and_then(|m| m.get("id")).and_then(Value::as_str).unwrap_or("");
    if !id.is_empty() && id == index.previous_message {
        return;
    }
    index.previous_message = id.to_string();
    let measurement = current_usage(usage);
    let count = |v: Option<&Value>| v.and_then(Value::as_u64);
    let (read, write) =
        (count(measurement.get("cache_read_input_tokens")), count(measurement.get("cache_creation_input_tokens")));
    let (Some(read), Some(write)) = (read, write) else {
        index.prompt_cache = Some(None);
        return;
    };
    if read + write == 0 {
        index.prompt_cache = Some(None);
        return;
    }
    let tiers = measurement.get("cache_creation");
    let short = count(tiers.and_then(|t| t.get("ephemeral_5m_input_tokens"))).unwrap_or(0);
    let long = count(tiers.and_then(|t| t.get("ephemeral_1h_input_tokens"))).unwrap_or(0);
    let ttl = if short > 0 {
        300
    } else if long > 0 {
        3600
    } else {
        0
    };
    index.prompt_cache = Some((ttl > 0).then_some((at, ttl)));
}

fn content_text(entry: &Value) -> Option<&str> {
    let content = entry.get("message")?.get("content")?;
    content.as_str().or_else(|| content.as_array()?.first()?.get("text")?.as_str())
}

/// `isTurnInterrupt`
fn is_turn_interrupt(entry: &Value) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("user") || entry.get("isMeta") == Some(&Value::Bool(true)) {
        return false;
    }
    content_text(entry).is_some_and(|t| t.trim_start().starts_with("[Request interrupted by user"))
}

fn is_local_command_output(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<local-command-stdout>") || t.starts_with("<local-command-stderr>")
}

/// `isUserPrompt`
/// `cleanTitle`: one line, at most 96 code points.
pub fn clean_title(value: &str) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 96 { text } else { format!("{}…", chars[..95].iter().collect::<String>()) }
}

/// `applyLatestModel`
fn claude_apply_latest_model(index: &mut ClaudeIndex, entry: &Value) {
    if entry.get("isSidechain") == Some(&Value::Bool(true))
        || entry.get("isApiErrorMessage") == Some(&Value::Bool(true))
    {
        return;
    }
    if let Some(model) = entry.get("message").and_then(|m| m.get("model")).and_then(Value::as_str)
        && !model.trim().is_empty()
        && model != "<synthetic>"
    {
        index.latest_model = Some(model.to_string());
    }
}

/// `applyReasoningEffort`: a per-turn override wins over the session setting.
fn claude_apply_effort(index: &mut ClaudeIndex, entry: &Value) {
    if entry.get("isSidechain") == Some(&Value::Bool(true))
        || entry.get("isApiErrorMessage") == Some(&Value::Bool(true))
    {
        return;
    }
    let per_turn = entry.get("perTurnEffort").filter(|v| !v.is_null());
    let configured = entry.get("effort").is_some() || per_turn.is_some();
    let stop = entry.get("message").and_then(|m| m.get("stop_reason")).and_then(Value::as_str).unwrap_or("");
    if !configured && stop.is_empty() {
        return;
    }
    let value = per_turn.or_else(|| entry.get("effort"));
    index.reasoning_effort = Some(normalize_reasoning_effort(value.and_then(Value::as_str)));
}

fn is_user_prompt(entry: &Value) -> bool {
    if entry.get("isMeta") == Some(&Value::Bool(true)) || entry.get("isCompactSummary") == Some(&Value::Bool(true)) {
        return false;
    }
    let Some(content) = entry.get("message").and_then(|m| m.get("content")) else { return false };
    if let Some(s) = content.as_str() {
        return !s.trim().is_empty() && !is_local_command_output(s);
    }
    let Some(blocks) = content.as_array() else { return false };
    let mut asked = false;
    for block in blocks {
        match block.get("type").and_then(Value::as_str) {
            Some("tool_result") => return false,
            Some("text") | Some("image") => asked = true,
            _ => {}
        }
    }
    asked
}

/// `applyMetadataLine`
fn claude_apply_line(index: &mut ClaudeIndex, line: &[u8]) {
    if line.is_empty() {
        return;
    }
    let Ok(entry) = serde_json::from_slice::<Value>(line) else { return };
    apply_prompt_cache(index, &entry);
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
    let local_command = index.local_command_caveat;
    if kind == "user" || kind == "assistant" {
        index.local_command_caveat = entry.get("isMeta") == Some(&Value::Bool(true))
            && entry
                .get("message")
                .and_then(|m| m.get("content"))
                .and_then(Value::as_str)
                .is_some_and(|c| c.trim_start().starts_with("<local-command-caveat>"));
    }
    if kind == "custom-title" {
        let title = clean_title(entry.get("customTitle").and_then(Value::as_str).unwrap_or(""));
        if !title.is_empty() {
            index.custom_title = title;
        }
    } else if kind == "ai-title" {
        let title = clean_title(entry.get("aiTitle").and_then(Value::as_str).unwrap_or(""));
        if !title.is_empty() {
            index.ai_title = title;
        }
    } else if kind == "assistant" {
        claude_apply_latest_model(index, &entry);
        claude_apply_effort(index, &entry);
        let message = entry.get("message");
        if let Some(reason) =
            message.and_then(|m| m.get("stop_reason")).and_then(Value::as_str).filter(|r| !r.is_empty())
        {
            index.stop_reason = reason.to_string();
            index.user_since_stop = false;
        }
        if let Some(usage) = message.and_then(|m| m.get("usage")) {
            let model = message.and_then(|m| m.get("model")).and_then(Value::as_str).unwrap_or("");
            claude_apply_context(index, model, usage);
        }
    } else if entry.get("subtype").and_then(Value::as_str) == Some("compact_boundary")
        || entry.get("isCompactSummary") == Some(&Value::Bool(true))
    {
        clear_context(index);
    } else if is_turn_interrupt(&entry) {
        index.stop_reason = "interrupted".into();
        index.user_since_stop = false;
    } else if !local_command && is_user_prompt(&entry) {
        index.user_since_stop = true;
        if kind == "user" && entry.get("isSidechain") != Some(&Value::Bool(true)) {
            index.reasoning_effort = Some(None);
        }
    }
}

fn find_last(haystack: &str, re: &regex::Regex) -> Option<String> {
    re.captures_iter(haystack).last().map(|c| c[1].to_string())
}

/// `closedUsageObject`: the usage object once its braces close.
fn closed_usage_object(text: &str) -> Option<&str> {
    let header = regex::Regex::new(r#""usage"\s*:\s*\{"#).ok()?.find(text)?;
    let start = header.end() - 1;
    let (mut depth, mut in_string, mut escaped) = (0i32, false, false);
    for (i, ch) in text[start..].char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..start + i + 1]);
                }
            }
            _ => {}
        }
    }
    None
}

/// `applyLongLineFragments`: the boundary inside a record too large to parse.
fn claude_apply_fragments(index: &mut ClaudeIndex, terminated: bool) {
    let head = String::from_utf8_lossy(&std::mem::take(&mut index.head)).into_owned();
    let tail = String::from_utf8_lossy(&std::mem::take(&mut index.tail)).into_owned();
    let role = regex::Regex::new(r#""role"\s*:\s*"(user|assistant)""#)
        .ok()
        .and_then(|r| r.captures(&head))
        .map(|c| c[1].to_string());
    let typed = |k: &str| {
        let re = regex::Regex::new(&format!(r#""type"\s*:\s*"{k}""#)).ok();
        re.is_some_and(|r| r.is_match(&head) || r.is_match(&tail))
    };
    let kind = role.unwrap_or_else(|| {
        if typed("assistant") {
            "assistant".into()
        } else if typed("user") {
            "user".into()
        } else {
            String::new()
        }
    });
    let local_command = index.local_command_caveat;
    if !kind.is_empty() {
        index.local_command_caveat = false;
    }
    if kind == "assistant" {
        if terminated {
            // `assistantMetadataFromTail` + the closed head prefix: the root
            // flags and the response model, never the content itself.
            let flags = format!("{head}\n{tail}");
            let flag =
                |name: &str| regex::Regex::new(&format!(r#""{name}"\s*:\s*true"#)).is_ok_and(|r| r.is_match(&flags));
            let string_field = |name: &str| {
                regex::Regex::new(&format!(r#""{name}"\s*:\s*"([^"]*)""#))
                    .ok()
                    .and_then(|r| find_last(&tail, &r).or_else(|| find_last(&head, &r)))
            };
            let content_at = head.find("\"content\"").unwrap_or(head.len());
            let model = regex::Regex::new(r#""model"\s*:\s*"([^"]+)""#)
                .ok()
                .and_then(|r| find_last(&tail, &r).or_else(|| find_last(&head[..content_at], &r)));
            let mut entry = serde_json::json!({ "message": { "model": model } });
            if flag("isSidechain") {
                entry["isSidechain"] = Value::Bool(true);
            }
            if flag("isApiErrorMessage") {
                entry["isApiErrorMessage"] = Value::Bool(true);
            }
            if let Some(effort) = string_field("perTurnEffort") {
                entry["perTurnEffort"] = Value::String(effort);
            }
            if let Some(effort) = string_field("effort") {
                entry["effort"] = Value::String(effort);
            }
            if let Some(reason) = string_field("stop_reason") {
                entry["message"]["stop_reason"] = Value::String(reason);
            }
            claude_apply_latest_model(index, &entry);
            claude_apply_effort(index, &entry);
        }
        if let Some(at) = tail.rfind("\"usage\"")
            && let Some(json) = closed_usage_object(&tail[at..])
            && let Ok(usage) = serde_json::from_str::<Value>(json)
        {
            let model_re = regex::Regex::new(r#""model"\s*:\s*"([^"]+)""#).ok();
            let content_at = head.find("\"content\"");
            let head_model = head.find("\"model\"").filter(|m| content_at.is_none_or(|c| *m < c));
            let model = head_model
                .and_then(|m| model_re.as_ref()?.captures(&head[m..]).map(|c| c[1].to_string()))
                .or_else(|| model_re.as_ref().and_then(|r| find_last(&tail[..at], r)))
                .unwrap_or_default();
            claude_apply_context(index, &model, &usage);
        }
        let reason = regex::Regex::new(r#""stop_reason"\s*:\s*"([^"]*)""#).ok().and_then(|r| find_last(&tail, &r));
        if let Some(reason) = reason.filter(|r| !r.is_empty()) {
            index.stop_reason = reason;
            index.user_since_stop = false;
        }
        return;
    }
    if kind != "user" {
        return;
    }
    let flags = format!("{head}\n{tail}");
    if regex::Regex::new(r#""isMeta"\s*:\s*true"#).is_ok_and(|r| r.is_match(&flags)) {
        return;
    }
    if regex::Regex::new(r#""isCompactSummary"\s*:\s*true"#).is_ok_and(|r| r.is_match(&flags)) {
        clear_context(index);
        index.prompt_cache = Some(None);
        index.previous_message.clear();
        return;
    }
    if local_command {
        return;
    }
    let Some(content_at) = head.find("\"content\"") else { return };
    let after = &head[content_at..];
    if let Some(c) = regex::Regex::new(r#"^"content"\s*:\s*"([^"]*)"#).ok().and_then(|r| r.captures(after)) {
        if !c[1].trim().is_empty() && !is_local_command_output(&c[1]) {
            index.user_since_stop = true;
            if terminated && !flags.contains("\"isSidechain\":true") {
                index.reasoning_effort = Some(None);
            }
        }
        return;
    }
    let window = &after[..after.len().min(400)];
    if regex::Regex::new(r#""type"\s*:\s*"tool_result""#).is_ok_and(|r| r.is_match(window)) {
        return;
    }
    if regex::Regex::new(r#""type"\s*:\s*"(text|image)""#).is_ok_and(|r| r.is_match(window)) {
        index.user_since_stop = true;
        if terminated && !flags.contains("\"isSidechain\":true") {
            index.reasoning_effort = Some(None);
        }
    }
}

fn keep_tail(index: &mut ClaudeIndex, bytes: &[u8]) {
    index.tail.extend_from_slice(bytes);
    if index.tail.len() > LONG_LINE_TAIL_BYTES {
        let cut = index.tail.len() - LONG_LINE_TAIL_BYTES;
        index.tail.drain(..cut);
    }
}

/// `consumeMetadataBytes`
fn claude_consume(index: &mut ClaudeIndex, chunk: &[u8]) {
    let mut bytes = std::mem::take(&mut index.trailing);
    bytes.extend_from_slice(chunk);
    let mut line_start = 0;
    for i in 0..bytes.len() {
        if bytes[i] != b'\n' {
            continue;
        }
        if index.dropping {
            keep_tail(index, &bytes[line_start..i]);
            claude_apply_fragments(index, true);
            index.dropping = false;
        } else {
            let mut end = i;
            if end > line_start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            claude_apply_line(index, &bytes[line_start..end]);
        }
        line_start = i + 1;
    }
    let remainder = &bytes[line_start..];
    if index.dropping {
        let r = remainder.to_vec();
        keep_tail(index, &r);
    } else if remainder.len() > MAX_METADATA_LINE_BYTES {
        index.head = remainder[..LONG_LINE_HEAD_BYTES].to_vec();
        index.tail = remainder[remainder.len() - LONG_LINE_TAIL_BYTES..].to_vec();
        index.trailing.clear();
        index.dropping = true;
    } else {
        index.trailing = remainder.to_vec();
    }
}

fn claude_cache() -> &'static Mutex<HashMap<PathBuf, ClaudeIndex>> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<PathBuf, ClaudeIndex>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(Default::default)
}

/// The Claude transcript's reading.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeState {
    /// `readSessionTurnEnded` before the subagent / window checks.
    pub turn_ended: Option<bool>,
    pub context: Option<(u64, u64)>,
    pub prompt_cache: Option<(i64, u32)>,
    pub mtime_ms: f64,
    /// `customTitle || aiTitle`
    pub title: String,
    /// `latestModel` (`None` when no main reply named one).
    pub latest_model: Option<String>,
    /// `reasoningEffort`: `None` = never stated, `Some(None)` = cleared.
    pub reasoning_effort: Option<Option<String>>,
}

/// `readSessionTitle`'s index pass (append-only) for the turn boundary.
pub fn read_claude_session_state(path: &Path) -> Option<ClaudeState> {
    let meta = std::fs::metadata(path).ok()?;
    let (size, mtime, id) = (meta.len(), file_mtime_ms(&meta), identity(&meta));
    let cached = claude_cache().lock().ok()?.get(path).cloned();
    let index = match cached {
        Some(c) if c.identity == id && c.size == size && c.mtime == mtime => c,
        cached => {
            let append = cached.as_ref().is_some_and(|c| c.identity == id && size > c.size);
            let mut index = if append { cached.unwrap_or_default() } else { ClaudeIndex::default() };
            let start = if append { index.size } else { 0 };
            let mut file = File::open(path).ok()?;
            file.seek(SeekFrom::Start(start)).ok()?;
            let mut buf = vec![0; 256 * 1024];
            loop {
                let n = file.read(&mut buf).ok()?;
                if n == 0 {
                    break;
                }
                claude_consume(&mut index, &buf[..n]);
            }
            // `scanRange` EOF: a final record without a newline is read, but
            // kept so a later append can complete it.
            let caveat = index.local_command_caveat;
            if index.dropping {
                let (head, tail) = (index.head.clone(), index.tail.clone());
                claude_apply_fragments(&mut index, false);
                index.head = head;
                index.tail = tail;
            } else if !index.trailing.is_empty() {
                let t = index.trailing.clone();
                claude_apply_line(&mut index, &t);
            }
            index.local_command_caveat = caveat;
            index.identity = id;
            index.size = size;
            index.mtime = mtime;
            if let Ok(mut cache) = claude_cache().lock() {
                if cache.len() >= CACHE_LIMIT
                    && !cache.contains_key(path)
                    && let Some(k) = cache.keys().next().cloned()
                {
                    cache.remove(&k);
                }
                cache.insert(path.to_path_buf(), index.clone());
            }
            index
        }
    };
    Some(ClaudeState {
        turn_ended: (!index.stop_reason.is_empty()).then(|| index.stop_reason != "tool_use" && !index.user_since_stop),
        context: index.context_observed.then_some((index.context_tokens, index.context_window)),
        prompt_cache: index.prompt_cache.flatten(),
        mtime_ms: mtime,
        title: if index.custom_title.is_empty() { index.ai_title.clone() } else { index.custom_title.clone() },
        latest_model: index.latest_model.clone(),
        reasoning_effort: index.reasoning_effort.clone(),
    })
}

/// `subagentWorkingAfter`: a subagent transcript newer than the main one
/// whose `.meta.json` does not say `finished: true`.
pub fn subagent_working_after(path: &Path, session_id: &str, main_written_at: f64) -> bool {
    let Some(parent) = path.parent() else { return false };
    let dir = parent.join(session_id).join("subagents");
    let Ok(entries) = std::fs::read_dir(&dir) else { return false };
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(stem) = name.strip_suffix(".jsonl") else { return false };
        let Ok(meta) = entry.metadata() else { return false };
        if file_mtime_ms(&meta) <= main_written_at {
            return false;
        }
        match std::fs::read_to_string(dir.join(format!("{stem}.meta.json"))) {
            Ok(text) => serde_json::from_str::<Value>(&text)
                .map(|v| v.get("finished") != Some(&Value::Bool(true)))
                .unwrap_or(true),
            Err(_) => true,
        }
    })
}

/// `findSessionFiles(roots.projects | roots.transcripts, ids)`.
/// The private directories Token Monitor runs Claude Code's `/usage` probe
/// in (`claudeProbeDir`): this app's `rs-claude-probe`, the installed app's
/// `claude-probe`, and the legacy shared temp directory. Their sessions are
/// the probe's own, never the user's.
pub fn claude_probe_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let shared = std::env::var_os("TOKEN_MONITOR_SHARED_DIR").map(PathBuf::from).or_else(|| {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
        Some(if cfg!(target_os = "macos") {
            home.join("Library/Application Support/Token Monitor")
        } else if cfg!(windows) {
            std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home.join("AppData/Roaming")).join("Token Monitor")
        } else {
            std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home.join(".config")).join("Token Monitor")
        })
    });
    if let Some(shared) = shared {
        dirs.push(shared.join("rs-claude-probe"));
        dirs.push(shared.join("claude-probe"));
    }
    if cfg!(windows)
        && let Some(home) = std::env::var_os("USERPROFILE").map(PathBuf::from)
    {
        dirs.push(home.join("AppData/Local/Token Monitor/rs-claude-probe"));
        dirs.push(home.join("AppData/Local/Token Monitor/claude-probe"));
    }
    dirs.push(std::env::temp_dir().join("token-monitor-claude-probe"));
    dirs
}

/// `/var` and `/tmp` are `/private/...` on macOS (`macAlias`).
fn mac_alias(path: &str) -> String {
    for prefix in ["/var", "/tmp"] {
        if path == prefix || path.starts_with(&format!("{prefix}/")) {
            return format!("/private{path}");
        }
    }
    path.to_string()
}

fn canonical_text(path: &Path) -> String {
    std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| mac_alias(&path.to_string_lossy()))
}

/// `isClaudeProbeCwd`: a session that ran in a probe directory.
pub fn is_claude_probe_cwd(cwd: &str, probe_dirs: &[PathBuf]) -> bool {
    if cwd.is_empty() {
        return false;
    }
    let cwd = canonical_text(Path::new(cwd));
    probe_dirs.iter().any(|d| canonical_text(d) == cwd || mac_alias(&d.to_string_lossy()) == cwd)
}

/// Claude Code's project directory name for a cwd (every character outside
/// `[A-Za-z0-9]` becomes `-`).
fn claude_project_dir_name(path: &str) -> String {
    path.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Whether a `~/.claude/projects/<name>` directory holds probe sessions.
pub fn is_claude_probe_project(name: &str, probe_dirs: &[PathBuf]) -> bool {
    probe_dirs.iter().any(|d| {
        let raw = d.to_string_lossy();
        [
            claude_project_dir_name(&raw),
            claude_project_dir_name(&mac_alias(&raw)),
            claude_project_dir_name(&canonical_text(d)),
        ]
        .iter()
        .any(|n| n == name)
    })
}

pub fn claude_session_files(roots: &Roots, ids: &HashSet<String>) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    let wanted: HashSet<String> = ids.iter().filter(|i| is_safe_session_id(i)).map(|i| format!("{i}.jsonl")).collect();
    if wanted.is_empty() {
        return found;
    }
    let mut budget = 100_000usize;
    fn walk(
        dir: &Path,
        depth: usize,
        wanted: &HashSet<String>,
        found: &mut HashMap<String, PathBuf>,
        budget: &mut usize,
    ) {
        if depth > 6 || *budget == 0 || found.len() == wanted.len() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                // Subagent transcripts live under `<session>/subagents`.
                if name != "subagents" {
                    walk(&entry.path(), depth + 1, wanted, found, budget);
                }
            } else if kind.is_file() && wanted.contains(&name) {
                let id = name.trim_end_matches(".jsonl").to_string();
                found.entry(id).or_insert_with(|| entry.path());
            }
        }
    }
    // Probe sessions (Token Monitor's own `/usage` runs) are never the user's.
    let probes = claude_probe_dirs();
    let projects = roots.claude_config.join("projects");
    if let Ok(entries) = std::fs::read_dir(&projects) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type().is_ok_and(|t| t.is_dir()) && !is_claude_probe_project(&name, &probes) {
                walk(&entry.path(), 1, &wanted, &mut found, &mut budget);
            }
        }
    }
    walk(&roots.claude_config.join("transcripts"), 0, &wanted, &mut found, &mut budget);
    found
}

/// The subagent transcripts of one Claude session, as `(agent id, path)`:
/// `<session dir>/subagents/**/agent-*.jsonl`.
///
/// A resumed session links to the transcripts of the one it continues. Links
/// are skipped: the scan counts that usage once, where the file really is.
pub fn claude_subagents_of(session_dir: &Path) -> Vec<(String, PathBuf)> {
    fn walk(dir: &Path, depth: usize, found: &mut Vec<(String, PathBuf)>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                if depth < 4 {
                    walk(&entry.path(), depth + 1, found);
                }
            } else if kind.is_file()
                && let Some(id) = name.strip_suffix(".jsonl")
                && id.starts_with("agent-")
            {
                found.push((id.to_string(), entry.path()));
            }
        }
    }
    let mut found = Vec::new();
    walk(&session_dir.join("subagents"), 0, &mut found);
    found
}

/// Claude subagent transcripts by id, in any session.
///
/// Kept apart from [`claude_session_files`]: its callers read a main
/// session's title and turn state, which a subagent transcript has none of.
pub fn claude_subagent_files(roots: &Roots, ids: &HashSet<String>) -> HashMap<String, PathBuf> {
    let mut found = HashMap::new();
    if !ids.iter().any(|id| id.starts_with("agent-")) {
        return found;
    }
    let probes = claude_probe_dirs();
    let Ok(projects) = std::fs::read_dir(roots.claude_config.join("projects")) else { return found };
    for project in projects.flatten() {
        if is_claude_probe_project(&project.file_name().to_string_lossy(), &probes) {
            continue;
        }
        let Ok(sessions) = std::fs::read_dir(project.path()) else { continue };
        for session in sessions.flatten().filter(|s| s.file_type().is_ok_and(|t| t.is_dir())) {
            found.extend(claude_subagents_of(&session.path()).into_iter().filter(|(id, _)| ids.contains(id)));
        }
    }
    found
}

/// The session that started the subagent whose transcript is at `path`;
/// `None` for a main session's transcript.
pub fn claude_subagent_parent(roots: &Roots, path: &Path) -> Option<String> {
    let relative = path.strip_prefix(roots.claude_config.join("projects")).ok()?;
    let mut parts = relative.components().skip(1).map(|c| c.as_os_str().to_string_lossy());
    let parent = parts.next()?;
    (parts.next()? == "subagents").then(|| parent.into_owned())
}

/// `processStarts(pids)`: each live pid's start time (UTC ms) from `ps`.
pub fn process_starts(pids: &[i64]) -> HashMap<i64, i64> {
    let mut out = HashMap::new();
    if pids.is_empty() || !cfg!(unix) {
        return out;
    }
    let list = pids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
    let Ok(output) = std::process::Command::new("ps")
        .args(["-p", &list, "-o", "pid=", "-o", "stat=", "-o", "lstart="])
        .env("LC_ALL", "C")
        .env("TZ", "UTC")
        .output()
    else {
        return out;
    };
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let mut parts = line.split_whitespace();
        let (Some(pid), Some(stat)) = (parts.next(), parts.next()) else { continue };
        if stat.starts_with(['Z', 'X', 'x']) {
            continue;
        }
        let rest = parts.collect::<Vec<_>>().join(" ");
        let (Ok(pid), Ok(time)) =
            (pid.parse::<i64>(), chrono::NaiveDateTime::parse_from_str(&rest, "%a %b %e %H:%M:%S %Y"))
        else {
            continue;
        };
        out.insert(pid, time.and_utc().timestamp_millis());
    }
    out
}

/// `registryState(record)`
fn registry_state(record: &Value) -> Option<ObservedState> {
    let s = |k: &str| record.get(k).and_then(Value::as_str);
    if matches!(s("entrypoint"), Some("claude-desktop") | Some("claude-desktop-3p")) {
        return None;
    }
    if s("tempo") == Some("blocked") || s("status") == Some("waiting") {
        Some(ObservedState::Waiting)
    } else if s("tempo") == Some("active") || s("status") == Some("busy") {
        Some(ObservedState::Running)
    } else if s("tempo") == Some("idle") || s("status") == Some("idle") {
        Some(ObservedState::Idle)
    } else {
        None
    }
}

/// `readSessionActivity` (Claude registry): `sessionId → observation`.
pub fn read_claude_registry(roots: &Roots, ids: &HashSet<String>, now_ms: i64) -> HashMap<String, LiveActivity> {
    let mut result = HashMap::new();
    if ids.is_empty() || !cfg!(target_os = "macos") {
        // `pidDomain` is the platform on macOS/Windows and a machine id on
        // Linux; only the macOS domain is read here.
        return result;
    }
    let root = roots.claude_config.join("sessions");
    let Ok(entries) = std::fs::read_dir(&root) else { return result };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| {
            n.strip_suffix(".json").is_some_and(|p| !p.starts_with('0') && p.chars().all(|c| c.is_ascii_digit()))
        })
        .collect();
    names.sort();
    names.truncate(MAX_SESSIONS);
    let probes = claude_probe_dirs();
    let mut candidates = Vec::new();
    for name in names {
        let path = root.join(&name);
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.is_file() || meta.len() > MAX_REGISTRY_BYTES {
            continue;
        }
        let Ok(record) = std::fs::read_to_string(&path).map(|t| serde_json::from_str::<Value>(&t)) else { continue };
        let Ok(record) = record else { continue };
        if is_claude_probe_cwd(record.get("cwd").and_then(Value::as_str).unwrap_or(""), &probes) {
            continue;
        }
        let Some(pid) = record.get("pid").and_then(Value::as_i64).filter(|p| *p > 0 && *p <= 2_147_483_647) else {
            continue;
        };
        let session = record.get("sessionId").and_then(Value::as_str).unwrap_or("");
        if format!("{pid}.json") != name
            || !is_safe_session_id(session)
            || !ids.contains(session)
            || record.get("pidDomain").and_then(Value::as_str) != Some("darwin")
        {
            continue;
        }
        let Some(state) = registry_state(&record) else { continue };
        let Some(start) = record
            .get("procStart")
            .and_then(Value::as_str)
            .and_then(|s| chrono::NaiveDateTime::parse_from_str(s.trim(), "%a %b %e %H:%M:%S %Y").ok())
            .map(|t| t.and_utc().timestamp_millis())
        else {
            continue;
        };
        candidates.push((pid, session.to_string(), state, start));
    }
    let pids: Vec<i64> = candidates.iter().map(|c| c.0).collect::<HashSet<_>>().into_iter().collect();
    let starts = process_starts(&pids);
    let mut newest: HashMap<String, i64> = HashMap::new();
    for (pid, session, state, start) in candidates {
        let Some(actual) = starts.get(&pid).copied() else { continue };
        if (actual - start).abs() > 1000 {
            continue;
        }
        if newest.get(&session).is_some_and(|n| *n >= actual) {
            continue;
        }
        newest.insert(session.clone(), actual);
        result.insert(session, LiveActivity { state, observed_at_ms: now_ms });
    }
    result
}

/// `REQUEST_KINDS`
const T3_REQUEST_KINDS: [&str; 6] =
    ["command", "file-read", "file-change", "permission", "mcp-elicitation", "user_input"];

/// `readT3Activities`: `driver → nativeId → observation` from T3 Code's
/// `statev2.sqlite`, only while its server process is the one that wrote
/// `server-runtime.json`.
pub fn read_t3_activity(
    roots: &Roots,
    drivers: &[&str],
    now_ms: i64,
) -> HashMap<String, HashMap<String, LiveActivity>> {
    let mut results: HashMap<String, HashMap<String, LiveActivity>> =
        drivers.iter().map(|d| (d.to_string(), HashMap::new())).collect();
    for dir in [roots.t3_home.join("userdata"), roots.t3_home.join("dev").join("userdata"), roots.t3_home.join("dev")] {
        let file = dir.join("statev2.sqlite");
        if !file.is_file() {
            continue;
        }
        let runtime_file = dir.join("server-runtime.json");
        let Ok(meta) = std::fs::metadata(&runtime_file) else { continue };
        if meta.len() > 8192 {
            continue;
        }
        let Ok(runtime) = std::fs::read_to_string(&runtime_file).map(|t| serde_json::from_str::<Value>(&t)) else {
            continue;
        };
        let Ok(runtime) = runtime else { continue };
        let started_at_text = runtime.get("startedAt").and_then(Value::as_str).unwrap_or("").to_string();
        let Some(started_at) = iso_ms(&started_at_text) else { continue };
        let pid = runtime.get("pid").and_then(Value::as_i64).unwrap_or(0);
        if runtime.get("version").and_then(Value::as_i64) != Some(1)
            || pid <= 0
            || pid > 2_147_483_647
            || started_at > now_ms
        {
            continue;
        }
        let actual = process_starts(&[pid]).get(&pid).copied();
        if actual.is_none_or(|a| a > started_at + 1000) {
            continue;
        }
        let _ = read_t3_db(&file, &started_at_text, drivers, now_ms, &mut results);
    }
    results
}

fn read_t3_db(
    file: &Path,
    started_at: &str,
    drivers: &[&str],
    now_ms: i64,
    results: &mut HashMap<String, HashMap<String, LiveActivity>>,
) -> rusqlite::Result<()> {
    use rusqlite::{Connection, OpenFlags};
    let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(std::time::Duration::from_millis(250))?;
    db.execute_batch("PRAGMA query_only = ON; PRAGMA temp_store = MEMORY;")?;
    let has_completed = {
        let mut s = db.prepare("PRAGMA table_info(orchestration_v2_projection_runs)")?;
        let names: Vec<String> = s.query_map([], |r| r.get::<_, String>(1))?.flatten().collect();
        names.iter().any(|n| n == "completed_at")
    };
    let kinds = T3_REQUEST_KINDS.iter().map(|_| "?").collect::<Vec<_>>().join(",");
    let sql = format!(
        "SELECT json_extract(c.payloadJson, '$.nativeThreadRef.nativeId') AS nativeId,
               c.providerStatus, c.runStatus, c.requestedAt, c.completedAt, c.deleted,
               EXISTS (
                 SELECT 1 FROM orchestration_v2_projection_runtime_requests q
                 JOIN orchestration_v2_projection_nodes n ON n.node_id = q.node_id
                 WHERE n.provider_thread_id = c.providerThreadId AND n.run_id = c.runId
                   AND q.thread_id = c.threadId AND q.status = 'pending' AND q.resolved_at IS NULL
                   AND n.status = 'waiting' AND n.completed_at IS NULL
                   AND q.kind IN ({kinds})
                   AND json_valid(q.payload_json)
                   AND json_extract(q.payload_json, '$.responseCapability.type') IN ('live', 'message')
                   AND q.created_at >= ?
                   AND (c.runStatus = 'running' OR
                     (c.runStatus = 'completed' AND q.kind = 'user_input'
                       AND json_extract(q.payload_json, '$.responseCapability.type') = 'message'))
               ) AS waiting,
               CASE WHEN c.runStatus = 'completed' THEN (
                 SELECT MAX(q.resolved_at) FROM orchestration_v2_projection_runtime_requests q
                 JOIN orchestration_v2_projection_nodes n ON n.node_id = q.node_id
                 WHERE n.provider_thread_id = c.providerThreadId AND n.run_id = c.runId
                   AND q.thread_id = c.threadId AND q.kind = 'user_input'
                   AND q.status IN ('resolved', 'cancelled', 'expired') AND q.resolved_at IS NOT NULL
                   AND json_valid(q.payload_json)
                   AND json_extract(q.payload_json, '$.responseCapability.type') = 'message'
                   AND q.created_at >= ?
               ) END AS resolvedAt
        FROM (
          SELECT p.provider_thread_id AS providerThreadId, p.thread_id AS threadId,
                 p.payload_json AS payloadJson, p.status AS providerStatus,
                 r.run_id AS runId, r.status AS runStatus, r.requested_at AS requestedAt,
                 {} AS completedAt,
                 t.deleted_at AS deleted
          FROM orchestration_v2_projection_provider_threads p
          JOIN orchestration_v2_projection_threads t ON t.thread_id = p.thread_id
          JOIN orchestration_v2_projection_runs r ON r.provider_thread_id = p.provider_thread_id
            AND r.ordinal = p.last_run_ordinal
          WHERE COALESCE(p.driver, p.provider) = ? AND json_valid(p.payload_json)
            AND r.requested_at >= ?
          ORDER BY p.updated_at DESC LIMIT ?
        ) c",
        if has_completed { "r.completed_at" } else { "NULL" }
    );
    let mut statement = db.prepare(&sql)?;
    for driver in drivers {
        let mut params: Vec<Box<dyn rusqlite::ToSql>> =
            T3_REQUEST_KINDS.iter().map(|k| Box::new(k.to_string()) as Box<dyn rusqlite::ToSql>).collect();
        params.push(Box::new(started_at.to_string()));
        params.push(Box::new(started_at.to_string()));
        params.push(Box::new(driver.to_string()));
        params.push(Box::new(started_at.to_string()));
        params.push(Box::new(MAX_SESSIONS as i64));
        let rows = statement.query_map(rusqlite::params_from_iter(params.iter()), |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<i64>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        let result = results.entry(driver.to_string()).or_default();
        for (native, provider_status, run_status, requested, completed, deleted, waiting, resolved) in rows.flatten() {
            let Some(native) = native.filter(|n| !n.is_empty()) else { continue };
            let requested_ms = requested.as_deref().and_then(iso_ms).unwrap_or(i64::MAX);
            if result.contains_key(&native) || requested_ms > now_ms {
                continue;
            }
            let run = run_status.as_deref().unwrap_or("");
            let terminal = ["completed", "cancelled", "interrupted", "failed", "rolled_back"].contains(&run);
            let state = if deleted.is_some() {
                ObservedState::Idle
            } else if waiting.unwrap_or(0) != 0 && (run == "running" || run == "completed") {
                ObservedState::Waiting
            } else if terminal {
                ObservedState::Idle
            } else if provider_status.as_deref() == Some("active") && run == "running" {
                ObservedState::Running
            } else {
                continue;
            };
            let mut observed = now_ms;
            if state == ObservedState::Idle {
                let a = deleted.as_deref().or(completed.as_deref()).and_then(iso_ms).unwrap_or(i64::MIN);
                let b = resolved.as_deref().and_then(iso_ms).unwrap_or(i64::MIN);
                observed = a.max(b);
            }
            if observed == i64::MIN
                || observed > now_ms
                || observed < requested_ms
                || observed + tm_core::session_live::LIVE_ACTIVITY_TTL_MS <= now_ms
            {
                continue;
            }
            result.insert(native, LiveActivity { state, observed_at_ms: observed });
        }
    }
    Ok(())
}

/// `transcriptReading`: a live Codex observation from the rollout itself
/// when T3 has nothing newer.
fn transcript_reading(state: &CodexState, last_used_ms: i64, now_ms: i64) -> Option<LiveActivity> {
    if last_used_ms <= 0 || last_used_ms > now_ms || now_ms - last_used_ms > RUNNING_WINDOW_MS {
        return None;
    }
    if state.turn_ended.is_none() && !state.waiting_for_input {
        return None;
    }
    let facts = LiveFacts {
        turn_ended: state.turn_ended,
        waiting_for_input: Some(state.waiting_for_input),
        ..Default::default()
    };
    let session = SessionRef { client: "codex", last_used_ms, ..Default::default() };
    let native = activity_state(&session, &facts, now_ms);
    let idle = matches!(native, ActivityState::Ended | ActivityState::Idle);
    Some(LiveActivity {
        state: match native {
            ActivityState::Running => ObservedState::Running,
            ActivityState::Waiting => ObservedState::Waiting,
            _ => ObservedState::Idle,
        },
        observed_at_ms: if idle { last_used_ms } else { now_ms },
    })
}

/// `shouldReadSessionContext`: only a session that may still be open.
fn may_be_open(last_used_ms: i64, now_ms: i64) -> bool {
    last_used_ms > 0 && now_ms - last_used_ms <= 24 * 60 * 60 * 1000
}

/// Read every piece of live evidence for `sessions` (the
/// `sessionMetadata` turn fields + `refreshSessionActivity` projection).
pub fn read_live_facts(roots: &Roots, sessions: &[SessionQuery], now_ms: i64) -> LiveFactsMap {
    let mut out: LiveFactsMap = BTreeMap::new();
    let recent: Vec<&SessionQuery> =
        sessions.iter().filter(|s| may_be_open(s.last_used_ms, now_ms)).take(MAX_SESSIONS).collect();
    // Claude: transcript index + registry.
    let claude_ids: HashSet<String> =
        recent.iter().filter(|s| s.client == "claude").map(|s| s.session_id.clone()).collect();
    let files = claude_session_files(roots, &claude_ids);
    let registry = read_claude_registry(roots, &claude_ids, now_ms);
    let t3 = read_t3_activity(roots, &["codex", "claudeAgent", "antigravity"], now_ms);
    for s in &recent {
        let mut facts = LiveFacts::default();
        match s.client.as_str() {
            "claude" => {
                if let Some(path) = files.get(&s.session_id)
                    && let Some(state) = read_claude_session_state(path)
                {
                    let past_window = now_ms - s.last_used_ms > RUNNING_WINDOW_MS;
                    facts.turn_ended = state.turn_ended.map(|ended| {
                        ended && (past_window || !subagent_working_after(path, &s.session_id, state.mtime_ms))
                    });
                    if let Some((tokens, window)) = state.context {
                        facts.context_tokens = tokens;
                        facts.context_window = window;
                    }
                    facts.prompt_cache = state.prompt_cache;
                }
                facts.live_activity = registry
                    .get(&s.session_id)
                    .copied()
                    .or_else(|| t3.get("claudeAgent").and_then(|m| m.get(&s.session_id)).copied());
            }
            "codex" => {
                if let Some(path) = codex_session_file(roots, &s.session_id) {
                    let state = read_codex_session_state(&path);
                    facts.turn_ended = state.turn_ended;
                    facts.waiting_for_input = Some(state.waiting_for_input);
                    facts.context_tokens = state.context_tokens;
                    facts.context_window = state.context_window;
                    let native = codex_native_id(&path);
                    let mut reading = native.as_ref().and_then(|n| t3.get("codex")?.get(n).copied());
                    if reading.is_some_and(|r| r.state == ObservedState::Idle && s.last_used_ms > r.observed_at_ms) {
                        reading = transcript_reading(&state, s.last_used_ms, now_ms);
                    }
                    facts.live_activity = reading.or_else(|| transcript_reading(&state, s.last_used_ms, now_ms));
                }
            }
            "antigravity" => {
                facts.live_activity = t3.get("antigravity").and_then(|m| m.get(&s.session_id)).copied();
            }
            _ => {}
        }
        if facts != LiveFacts::default() {
            out.insert(s.key.clone(), facts);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_sessions_are_excluded() {
        let base = std::env::temp_dir().join(format!("tm-probe-excl-{}", std::process::id()));
        let probe = base.join("Token Monitor").join("rs-claude-probe");
        std::fs::create_dir_all(&probe).unwrap();
        let dirs = vec![probe.clone()];
        assert!(is_claude_probe_cwd(&probe.to_string_lossy(), &dirs));
        assert!(!is_claude_probe_cwd(&base.to_string_lossy(), &dirs));
        let canonical = std::fs::canonicalize(&probe).unwrap();
        assert!(is_claude_probe_project(&claude_project_dir_name(&canonical.to_string_lossy()), &dirs));
        assert!(!is_claude_probe_project("-Users-me-project", &dirs));
        let _ = std::fs::remove_dir_all(&base);
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-activity-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn line(v: Value) -> String {
        format!("{v}\n")
    }

    // codex sessionContext tests: turn boundary and pending user input.
    #[test]
    fn codex_turns_and_waiting() {
        let dir = temp_dir("codex");
        let path = dir.join("rollout-2026-12-22T10-00-00-abc.jsonl");
        let mut text = line(serde_json::json!({"type":"session_meta","payload":{"id":"abc"}}));
        text += &line(serde_json::json!({"type":"event_msg","payload":{"type":"task_started"}}));
        text += &line(
            serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"request_user_input","call_id":"c1"}}),
        );
        text += &line(
            serde_json::json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":5000},"model_context_window":200000}}}),
        );
        std::fs::write(&path, &text).unwrap();
        let s = read_codex_session_state(&path);
        assert_eq!(s.turn_ended, Some(false));
        assert!(s.waiting_for_input);
        assert_eq!((s.context_tokens, s.context_window), (5000, 200000));
        assert_eq!(codex_native_id(&path).as_deref(), Some("abc"));
        // An append answering the call and finishing the turn.
        text +=
            &line(serde_json::json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"c1"}}));
        text += &line(serde_json::json!({"type":"event_msg","payload":{"type":"task_complete"}}));
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, &text).unwrap();
        let s = read_codex_session_state(&path);
        assert_eq!(s.turn_ended, Some(true));
        assert!(!s.waiting_for_input);
        let roots = Roots { codex_home: dir.clone(), claude_config: dir.clone(), t3_home: dir.clone() };
        let dated = dir.join("sessions/2026/12/22");
        std::fs::create_dir_all(&dated).unwrap();
        std::fs::copy(&path, dated.join("rollout-2026-12-22T10-00-00-abc.jsonl")).unwrap();
        assert!(codex_session_file(&roots, "rollout-2026-12-22T10-00-00-abc").is_some());
        assert!(codex_session_file(&roots, "../x").is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    // claude sessionMetadata tests: stop reasons, prompts and interrupts.
    #[test]
    fn claude_turn_boundary() {
        let dir = temp_dir("claude");
        let path = dir.join("s1.jsonl");
        let assistant = |reason: &str| {
            line(
                serde_json::json!({"type":"assistant","timestamp":"2026-12-22T10:00:00Z","message":{"id":reason,"model":"claude-opus-4-1","stop_reason":reason,
                "usage":{"input_tokens":10,"cache_read_input_tokens":90,"cache_creation_input_tokens":0}}}),
            )
        };
        let mut text = line(serde_json::json!({"type":"user","message":{"content":"hello"}}));
        text += &assistant("tool_use");
        std::fs::write(&path, &text).unwrap();
        assert_eq!(read_claude_session_state(&path).unwrap().turn_ended, Some(false));
        text += &line(serde_json::json!({"type":"user","message":{"content":[{"type":"tool_result","content":"x"}]}}));
        text += &assistant("end_turn");
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, &text).unwrap();
        let s = read_claude_session_state(&path).unwrap();
        assert_eq!(s.turn_ended, Some(true));
        assert_eq!(s.context, Some((100, 200_000)));
        text += &line(serde_json::json!({"type":"user","message":{"content":"next please"}}));
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, &text).unwrap();
        assert_eq!(read_claude_session_state(&path).unwrap().turn_ended, Some(false), "a new prompt reopens the turn");
        text += &line(serde_json::json!({"type":"user","message":{"content":"[Request interrupted by user]"}}));
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, &text).unwrap();
        assert_eq!(read_claude_session_state(&path).unwrap().turn_ended, Some(true));
        // An oversized assistant record still yields its stop reason.
        let big = "x".repeat(200 * 1024);
        text += &format!(
            "{{\"type\":\"user\",\"message\":{{\"content\":\"go\"}}}}\n{{\"message\":{{\"role\":\"assistant\",\"content\":\"{big}\",\"stop_reason\":\"tool_use\"}},\"type\":\"assistant\"}}\n"
        );
        std::thread::sleep(std::time::Duration::from_millis(5));
        std::fs::write(&path, &text).unwrap();
        assert_eq!(read_claude_session_state(&path).unwrap().turn_ended, Some(false));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_windows_and_registry_states() {
        assert_eq!(claude_context_window("claude-opus-4-8"), 1_000_000);
        assert_eq!(claude_context_window("claude-sonnet-4-5"), 200_000);
        assert_eq!(claude_context_window("x[1m]"), 1_000_000);
        assert_eq!(claude_context_window(""), 0);
        assert_eq!(registry_state(&serde_json::json!({"tempo":"blocked"})), Some(ObservedState::Waiting));
        assert_eq!(registry_state(&serde_json::json!({"status":"busy"})), Some(ObservedState::Running));
        assert_eq!(registry_state(&serde_json::json!({"entrypoint":"claude-desktop","status":"busy"})), None);
    }

    #[test]
    fn transcript_reading_follows_the_window() {
        let now = 1_800_000_000_000;
        let waiting = CodexState { turn_ended: Some(false), waiting_for_input: true, ..Default::default() };
        assert_eq!(transcript_reading(&waiting, now - 1000, now).map(|r| r.state), Some(ObservedState::Waiting));
        let ended = CodexState { turn_ended: Some(true), ..Default::default() };
        assert_eq!(
            transcript_reading(&ended, now - 1000, now),
            Some(LiveActivity { state: ObservedState::Idle, observed_at_ms: now - 1000 })
        );
        assert_eq!(transcript_reading(&waiting, now - RUNNING_WINDOW_MS - 1, now), None);
    }
}
