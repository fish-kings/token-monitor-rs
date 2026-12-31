//! Reasonix native sessions (`providers/reasonix/sessions.js`
//! `readReasonixNativeSessions`, `paths.js` `resolveReasonixHome`,
//! `fileIo.js`, `sessionDetail.js` event replay and
//! `readReasonixSessionEvents`; listed by `main.js:8246 session:listReasonix`).
//!
//! Reasonix keeps one branch per conversation under `<state>/sessions` and
//! `<state>/projects/*/sessions`: `<stem>.jsonl.meta` (title, model, bounds),
//! `<stem>.jsonl.telemetry.json` (usage) and `<stem>.events.jsonl` (the
//! transcript: native `replace` / `append` snapshots, or legacy typed
//! events). Its sessions are not Tokscale accounting rows; the list shows
//! them beside the period's sessions (`nativeSessionRow`).

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use sha2::Digest;
use tm_core::usage::{Session, Totals};

use super::common::env_nonempty;

const META_SUFFIX: &str = ".jsonl.meta";
const LEGACY_META_SUFFIX: &str = ".meta.json";
const TELEMETRY_SUFFIX: &str = ".jsonl.telemetry.json";
const EVENTS_SUFFIX: &str = ".events.jsonl";
const META_MAX_BYTES: u64 = 1 << 20;
const TELEMETRY_MAX_BYTES: u64 = 4 << 20;
const TELEMETRY_TAIL_OVERHEAD: u64 = 64 << 10;
/// `REASONIX_EVENT_REPLAY_LIMITS`
const MAX_EVENT_BYTES: u64 = 128 << 20;
const MAX_RECORDS: usize = 100_000;
const MAX_MESSAGES: usize = 100_000;
const MAX_COLLECTION_ITEMS: usize = 100_000;

const TRANSIENT_TAGS: [&str; 9] = [
    "response-language",
    "reasoning-language",
    "memory-update",
    "background-jobs",
    "active-goal",
    "autoresearch-runtime",
    "hook-context",
    "capability-route",
    "interrupted-turn-recovery",
];
const SYNTHETIC_PREFIXES: [&str; 13] = [
    "<reasoning-language>",
    "Plan approved — plan mode is off",
    "Host final-answer readiness check failed",
    "You are already in the executor phase",
    "The previous assistant response was interrupted while a tool call",
    "The previous assistant response was interrupted during streaming",
    "The previous assistant response was interrupted before visible",
    "The previous assistant response finished without any visible answer",
    "<compaction-summary>",
    "Summary of the later conversation (compacted from here on):",
    "Summary of earlier conversation (compacted up to here):",
    "Continue pursuing the active goal",
    "The agent signaled goal completion and all tasks are marked done.",
];

// ------------------------------------------------------------------- paths

fn expand_env(value: &str) -> String {
    let re = regex::Regex::new(r"\$\{([A-Za-z_][A-Za-z0-9_]*)(?::-(.*?))?\}").expect("regex");
    re.replace_all(value, |c: &regex::Captures<'_>| {
        env_nonempty(&c[1]).unwrap_or_else(|| c.get(2).map(|m| m.as_str().to_string()).unwrap_or_default())
    })
    .into_owned()
}

fn normalize(path: PathBuf) -> PathBuf {
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `cleanEnvDir`: `${VAR:-fallback}` expansion, `~`, relative to the cwd.
fn clean_env_dir(value: &str, home: &Path) -> Option<PathBuf> {
    let v = expand_env(value.trim());
    let v = v.trim();
    if v.is_empty() {
        return None;
    }
    let p = if v == "~" {
        home.to_path_buf()
    } else if let Some(rest) = v.strip_prefix("~/").or_else(|| v.strip_prefix("~\\")) {
        home.join(rest)
    } else {
        PathBuf::from(v)
    };
    let p = if p.is_absolute() { p } else { std::env::current_dir().map(|c| c.join(&p)).unwrap_or(p) };
    Some(normalize(p))
}

/// `resolveReasonixHome`
pub fn reasonix_home(home: &Path) -> PathBuf {
    for key in ["REASONIX_STATE_HOME", "REASONIX_HOME"] {
        if let Some(dir) = env_nonempty(key).and_then(|v| clean_env_dir(&v, home)) {
            return dir;
        }
    }
    if cfg!(windows) {
        let app = env_nonempty("APPDATA")
            .and_then(|v| clean_env_dir(&v, home))
            .unwrap_or_else(|| home.join("AppData/Roaming"));
        return normalize(app.join("reasonix"));
    }
    normalize(home.join(".reasonix"))
}

/// `reasonixSessionDirectories`: legacy `sessions`, then each project's.
fn session_directories(state: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let legacy = state.join("sessions");
    if legacy.is_dir() {
        dirs.push(legacy);
    }
    let mut projects: Vec<std::fs::DirEntry> =
        std::fs::read_dir(state.join("projects")).into_iter().flatten().flatten().collect();
    projects.sort_by_key(|e| e.file_name());
    for p in projects {
        if p.file_type().is_ok_and(|t| t.is_dir()) {
            let s = p.path().join("sessions");
            if s.is_dir() {
                dirs.push(s);
            }
        }
    }
    dirs
}

// ----------------------------------------------------------------- file io

/// `readBoundedJson`: an object no larger than `max` bytes.
fn read_bounded_json(path: &Path, max: u64) -> Option<Map<String, Value>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 > max {
        return None;
    }
    match serde_json::from_slice::<Value>(&bytes).ok()? {
        Value::Object(o) => Some(o),
        _ => None,
    }
}

/// `readReasonixTelemetryUsage`: the whole file, or the trailing `usage`
/// object of an oversized one.
fn read_telemetry_usage(path: &Path) -> Option<Map<String, Value>> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    let obj = |v: Value| match v {
        Value::Object(o) => Some(o),
        _ => None,
    };
    if size <= TELEMETRY_MAX_BYTES {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).ok()?;
        let root = obj(serde_json::from_slice(&bytes).ok()?)?;
        return match root.get("usage") {
            Some(Value::Object(u)) => Some(u.clone()),
            _ => Some(root),
        };
    }
    let window = size.min(TELEMETRY_MAX_BYTES + TELEMETRY_TAIL_OVERHEAD);
    file.seek(SeekFrom::Start(size - window)).ok()?;
    let mut bytes = Vec::new();
    file.take(window).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let mut search = text.len();
    while let Some(index) = text[..search].rfind("\"usage\"") {
        let before = text[..index].trim_end();
        if (before.ends_with(',') || before.ends_with('{'))
            && let Ok(Value::Object(projected)) = serde_json::from_str::<Value>(&format!("{{{}", &text[index..]))
            && let Some(Value::Object(u)) = projected.get("usage")
        {
            return Some(u.clone());
        }
        search = index;
    }
    None
}

fn text(v: Option<&Value>, max: usize) -> String {
    v.and_then(Value::as_str).map(str::trim).map(|s| s.chars().take(max).collect()).unwrap_or_default()
}

fn first_value<'a>(sources: &[Option<&'a Map<String, Value>>], keys: &[&str]) -> Option<&'a Value> {
    for source in sources.iter().flatten() {
        for k in keys {
            if let Some(v) = source.get(*k) {
                return Some(v);
            }
        }
    }
    None
}

fn number(v: Option<&Value>) -> Option<f64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) if !s.trim().is_empty() => {
            s.replace(['$', ','], "").trim().parse().ok().filter(|f: &f64| f.is_finite())
        }
        _ => None,
    }
}

fn first_number(sources: &[Option<&Map<String, Value>>], keys: &[&str]) -> f64 {
    number(first_value(sources, keys)).map_or(0.0, |n| n.max(0.0))
}

fn first_text(source: Option<&Map<String, Value>>, keys: &[&str], max: usize) -> String {
    let Some(s) = source else { return String::new() };
    keys.iter().map(|k| text(s.get(*k), max)).find(|t| !t.is_empty()).unwrap_or_default()
}

fn timestamp(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_f64().map(|f| f as i64),
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() {
                None
            } else if let Ok(ms) = t.parse::<i64>() {
                Some(ms)
            } else {
                super::common::iso_ms(t)
            }
        }
        _ => None,
    }
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// `reasonixBranchId`
pub fn branch_id(meta: &Map<String, Value>) -> String {
    let nested: Vec<Option<&Map<String, Value>>> = ["BranchMeta", "branchMeta", "branch_meta", "branch"]
        .iter()
        .map(|k| meta.get(*k).and_then(Value::as_object))
        .collect();
    std::iter::once(Some(meta))
        .chain(nested)
        .flatten()
        .map(|s| Some(text(s.get("id"), 256)).filter(|t| !t.is_empty()).unwrap_or_else(|| text(s.get("ID"), 256)))
        .find(|t| !t.is_empty())
        .unwrap_or_default()
}

/// `reasonixSessionFileRef`: a stable opaque handle to the meta file.
pub fn session_file_ref(meta_path: &Path) -> String {
    sha2::Sha256::digest(meta_path.to_string_lossy().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

// ------------------------------------------------------------ event replay

/// One replayed transcript event.
#[derive(Debug, Clone, PartialEq)]
pub enum RxEvent {
    Prompt {
        timestamp: String,
        text: String,
    },
    /// `[input, output, cacheRead, cacheWrite, reasoning]`
    Turn {
        timestamp: String,
        tokens: [u64; 5],
        available: bool,
        tools: Vec<String>,
    },
}

fn unwrap_memory_compiler(value: &str) -> String {
    let re =
        regex::Regex::new(r"(?is)<memory-compiler-execution>\s*(.*?)\s*</memory-compiler-execution>").expect("regex");
    let mut text = value.to_string();
    for _ in 0..24 {
        let Some(c) = re.captures(&text) else { break };
        let whole = c.get(0).expect("match");
        let source = serde_json::from_str::<Value>(&c[1])
            .ok()
            .map(|v| {
                let s = v.get("planner_ir").and_then(|p| p.get("source_event")).or_else(|| v.get("source_event"));
                text_value(s, 20000)
            })
            .unwrap_or_default();
        text = format!("{}{}{}", &text[..whole.start()], source, &text[whole.end()..]);
    }
    if let Some(i) = text.find("<memory-compiler-execution>") {
        text.truncate(i);
    }
    text
}

fn text_value(v: Option<&Value>, max: usize) -> String {
    text(v, max)
}

/// `cleanPromptText`
fn clean_prompt(value: &str) -> String {
    let mut text = unwrap_memory_compiler(value);
    let tags = TRANSIENT_TAGS.join("|");
    let leading = regex::Regex::new(&format!(r"(?is)^\s*<(?:{tags})(?:\s+[^>]*)?>.*?</(?:{tags})>\s*")).expect("regex");
    for _ in 0..24 {
        let next = leading.replace(&text, "").into_owned();
        if next == text {
            break;
        }
        text = next;
    }
    let delivery = regex::Regex::new(r"(?is)\s*<delivery-runtime>.*?</delivery-runtime>\s*$").expect("regex");
    let recall = regex::Regex::new(r"(?is)\s*<memory-recall>.*?</memory-recall>\s*$").expect("regex");
    text = delivery.replace(&text, "").into_owned();
    text = recall.replace(&text, "").into_owned();
    text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(20000).collect()
}

fn is_synthetic(text: &str) -> bool {
    let t = text.trim();
    SYNTHETIC_PREFIXES.iter().any(|p| t.starts_with(p))
}

fn content_text(v: &Value) -> String {
    match v {
        Value::String(s) => clean_prompt(s),
        Value::Array(a) => {
            clean_prompt(&a.iter().map(content_text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "))
        }
        Value::Object(o) => o
            .get("text")
            .or_else(|| o.get("content"))
            .or_else(|| o.get("value"))
            .and_then(Value::as_str)
            .map(clean_prompt)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// `messageText`
fn message_text(v: &Value) -> String {
    match v {
        Value::String(s) => clean_prompt(s),
        Value::Array(a) => {
            clean_prompt(&a.iter().map(message_text).filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" "))
        }
        Value::Object(o) => ["raw_content", "rawContent", "content", "text"]
            .iter()
            .filter_map(|k| o.get(*k))
            .map(content_text)
            .find(|t| !t.is_empty())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn tool_name(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().chars().take(256).collect(),
        Some(Value::Object(o)) => {
            let direct = first_text(Some(o), &["name", "tool_name", "toolName", "tool"], 256);
            if !direct.is_empty() {
                return direct;
            }
            let nested = first_text(o.get("tool").and_then(Value::as_object), &["name", "tool_name", "toolName"], 256);
            if !nested.is_empty() {
                return nested;
            }
            first_text(o.get("function").and_then(Value::as_object), &["name"], 256)
        }
        _ => String::new(),
    }
}

fn uniq(tools: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for t in tools.into_iter().map(|t| t.trim().chars().take(256).collect::<String>()).filter(|t| !t.is_empty()) {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

fn tool_names(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array).map(|a| uniq(a.iter().map(|i| tool_name(Some(i))))).unwrap_or_default()
}

fn usage_object<'a>(record: &'a Map<String, Value>, payload: &'a Map<String, Value>) -> Option<&'a Map<String, Value>> {
    first_value(&[Some(payload), Some(record)], &["usage", "token_usage", "tokenUsage"]).and_then(Value::as_object)
}

/// `reasonixTokens`
fn reasonix_tokens(record: &Map<String, Value>, payload: &Map<String, Value>) -> [u64; 5] {
    let usage = usage_object(record, payload);
    let sources = [usage, Some(payload), Some(record)];
    let prompt = first_number(&sources, &["promptTokens", "prompt_tokens", "inputTokens", "input_tokens"]);
    let cache_read = first_number(
        &sources,
        &[
            "cacheHitTokens",
            "cache_hit_tokens",
            "promptCacheHitTokens",
            "prompt_cache_hit_tokens",
            "cacheReadTokens",
            "cache_read_tokens",
            "cachedInputTokens",
            "cached_input_tokens",
        ],
    );
    let miss = number(first_value(
        &sources,
        &[
            "cacheMissTokens",
            "cache_miss_tokens",
            "promptCacheMissTokens",
            "prompt_cache_miss_tokens",
            "cacheMiss",
            "cache_miss",
        ],
    ))
    .map_or((prompt - cache_read).max(0.0), |n| n.max(0.0));
    let output = first_number(&sources, &["completionTokens", "completion_tokens", "outputTokens", "output_tokens"]);
    let cache_write = first_number(
        &sources,
        &["cacheWriteTokens", "cache_write_tokens", "promptCacheWriteTokens", "prompt_cache_write_tokens"],
    );
    let reasoning = first_number(
        &sources,
        &["reasoningTokens", "reasoning_tokens", "reasoningOutputTokens", "reasoning_output_tokens"],
    );
    [miss as u64, output as u64, cache_read as u64, cache_write as u64, reasoning as u64]
}

fn has_usage(record: &Map<String, Value>, payload: &Map<String, Value>) -> bool {
    usage_object(record, payload).is_some_and(|u| {
        [
            "promptTokens",
            "prompt_tokens",
            "inputTokens",
            "input_tokens",
            "completionTokens",
            "completion_tokens",
            "outputTokens",
            "output_tokens",
            "totalTokens",
            "total_tokens",
            "cacheHitTokens",
            "cache_hit_tokens",
            "cacheReadTokens",
            "cache_read_tokens",
            "cacheWriteTokens",
            "cache_write_tokens",
            "reasoningTokens",
            "reasoning_tokens",
            "reasoningOutputTokens",
            "reasoning_output_tokens",
        ]
        .iter()
        .any(|k| u.contains_key(*k))
    })
}

fn record_timestamp(sources: &[Option<&Map<String, Value>>], fallback: &str) -> String {
    timestamp(first_value(sources, &["ts", "timestamp", "created_at", "createdAt", "updated_at", "updatedAt"]))
        .map(iso)
        .unwrap_or_else(|| fallback.to_string())
}

/// `snapshotEvents`: a native snapshot's messages.
fn snapshot_events(messages: &[(Value, String)]) -> Vec<RxEvent> {
    let mut events = Vec::new();
    for (message, fallback) in messages {
        let Some(m) = message.as_object() else { continue };
        let role = text(m.get("role").or_else(|| m.get("kind")), 32).to_lowercase();
        let ts = record_timestamp(&[Some(m)], fallback);
        if role == "user" {
            let t = message_text(message);
            if !t.is_empty()
                && m.get("internal") != Some(&Value::Bool(true))
                && m.get("synthetic") != Some(&Value::Bool(true))
                && !is_synthetic(&t)
            {
                events.push(RxEvent::Prompt { timestamp: ts, text: t });
            }
        } else if role == "assistant" || role == "model" {
            if m.get("local_only") == Some(&Value::Bool(true)) || m.get("localOnly") == Some(&Value::Bool(true)) {
                continue;
            }
            let tools = uniq(
                tool_names(m.get("tool_calls"))
                    .into_iter()
                    .chain(tool_names(m.get("toolCalls")))
                    .chain(tool_names(m.get("tools"))),
            );
            events.push(RxEvent::Turn { timestamp: ts, tokens: [0; 5], available: false, tools });
        }
    }
    events
}

fn event_payload(record: &Map<String, Value>) -> &Map<String, Value> {
    record
        .get("payload")
        .and_then(Value::as_object)
        .or_else(|| record.get("data").and_then(Value::as_object))
        .unwrap_or(record)
}

fn event_type(record: &Map<String, Value>, payload: &Map<String, Value>) -> String {
    let keys = ["event_type", "eventType", "kind", "type"];
    let direct = first_text(Some(record), &keys, 4096).to_lowercase();
    if !direct.is_empty() && direct != "event" {
        return direct;
    }
    first_text(Some(payload), &keys, 4096).to_lowercase()
}

fn count_collections(v: &Value, inside_message: bool, messages: &mut usize, items: &mut usize, key_messages: bool) {
    match v {
        Value::Array(a) => {
            for item in a {
                if key_messages && !inside_message {
                    *messages += 1;
                    count_collections(item, true, messages, items, false);
                } else {
                    *items += 1;
                    count_collections(item, inside_message, messages, items, false);
                }
            }
        }
        Value::Object(o) => {
            for (k, item) in o {
                count_collections(item, inside_message, messages, items, k == "messages" && !inside_message);
            }
        }
        _ => {}
    }
}

/// `readReasonixEventLog`: `(ok, events)`; replay stops on a damaged or
/// unsafe record and fails on a resource limit.
pub fn read_event_log(path: &Path) -> (bool, Vec<RxEvent>) {
    let Ok(meta) = std::fs::metadata(path) else { return (false, Vec::new()) };
    if !meta.is_file() || meta.len() > MAX_EVENT_BYTES {
        return (false, Vec::new());
    }
    let Ok(bytes) = std::fs::read(path) else { return (false, Vec::new()) };
    let text = String::from_utf8_lossy(&bytes);
    let mut records = 0usize;
    let mut damaged = false;
    let mut unsafe_log = false;
    let mut format = "";
    let (mut snap_saw, mut snap_applied, mut snap_stopped) = (false, false, false);
    let mut snapshot: Vec<(Value, String)> = Vec::new();
    let mut snap_items = 0usize;
    let mut typed: Vec<RxEvent> = Vec::new();
    let mut tools_by_turn: HashMap<String, Vec<String>> = HashMap::new();
    let mut pending: Vec<String> = Vec::new();
    for line in text.split('\n') {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if records >= MAX_RECORDS {
            return (false, Vec::new());
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            damaged = true;
            break;
        };
        let (mut messages, mut items) = (0, 0);
        count_collections(&value, false, &mut messages, &mut items, false);
        if messages > MAX_MESSAGES || items > MAX_COLLECTION_ITEMS {
            return (false, Vec::new());
        }
        let Some(record) = value.as_object() else {
            damaged = true;
            break;
        };
        let root_type = event_type(record, record);
        if snap_saw
            && root_type == "append"
            && (snapshot.len() + messages > MAX_MESSAGES || snap_items + items > MAX_COLLECTION_ITEMS)
        {
            return (false, Vec::new());
        }
        records += 1;
        if snap_stopped {
            continue;
        }
        let payload = event_payload(record);
        let kind = event_type(record, payload);
        let schema =
            |s: &Map<String, Value>| ["schema_version", "schemaVersion"].iter().find_map(|k| s.get(*k).cloned());
        let root_schema = schema(record);
        let nested_schema = if std::ptr::eq(payload, record) { None } else { schema(payload) };
        let native_type = root_type == "replace" || root_type == "append";
        let legacy_type = matches!(
            kind.as_str(),
            "model.final" | "model_final" | "model.turn.started" | "user.message" | "user_message"
        ) || kind.starts_with("tool.");
        let this_format = if root_schema.is_some() || native_type {
            "native"
        } else if nested_schema.is_none() && legacy_type {
            "legacy"
        } else {
            ""
        };
        if this_format.is_empty()
            || (this_format == "native" && (!native_type || root_schema.as_ref().and_then(Value::as_i64) != Some(1)))
            || (!format.is_empty() && format != this_format)
        {
            unsafe_log = true;
            break;
        }
        format = this_format;
        let ts = record_timestamp(&[Some(if format == "native" { record } else { payload })], "");
        if format == "native" {
            snap_saw = true;
            let incoming = match record.get("messages") {
                None => Vec::new(),
                Some(Value::Array(a)) => a.clone(),
                Some(_) => {
                    damaged = true;
                    snap_stopped = true;
                    continue;
                }
            };
            if root_type == "replace" {
                snapshot = incoming.into_iter().map(|m| (m, String::new())).collect();
                snap_items = items;
                snap_applied = true;
                continue;
            }
            let index = record.get("message_index").and_then(Value::as_u64);
            if index != Some(snapshot.len() as u64) {
                damaged = true;
                snap_stopped = true;
                continue;
            }
            snapshot.extend(incoming.into_iter().map(|m| (m, ts.clone())));
            snap_items += items;
            snap_applied = true;
            continue;
        }
        // Legacy typed events (`consumeTypedRecord`).
        let turn = first_value(&[Some(record), Some(payload)], &["turn", "turn_id", "turnId"])
            .filter(|v| !v.is_null())
            .map(|v| v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))
            .unwrap_or_default();
        let ts = record_timestamp(&[Some(record), Some(payload)], &ts);
        if kind == "user.message" || kind == "user_message" {
            let raw = first_value(
                &[Some(payload), Some(record)],
                &["raw_content", "rawContent", "content", "text", "message"],
            );
            let t = match raw {
                Some(Value::String(s)) => clean_prompt(s),
                Some(v) => clean_prompt(&message_text(v)),
                None => String::new(),
            };
            if !t.is_empty()
                && payload.get("internal") != Some(&Value::Bool(true))
                && payload.get("synthetic") != Some(&Value::Bool(true))
                && !is_synthetic(&t)
            {
                typed.push(RxEvent::Prompt { timestamp: ts, text: t });
            }
            continue;
        }
        if kind.starts_with("tool.") {
            let names = uniq([
                tool_name(Some(&Value::Object(payload.clone()))),
                tool_name(payload.get("toolCall")),
                tool_name(payload.get("tool_call")),
            ]);
            if !names.is_empty() {
                let key = if turn.is_empty() { "__pending__".to_string() } else { turn.clone() };
                let current = tools_by_turn.entry(key).or_default();
                *current = uniq(current.iter().cloned().chain(names.iter().cloned()));
                if turn.is_empty() {
                    pending.extend(names);
                }
            }
            continue;
        }
        if kind == "model.final" || kind == "model_final" {
            let mut final_tools =
                tool_names(first_value(&[Some(payload), Some(record)], &["toolCalls", "tool_calls", "tools"]));
            let single = Some(tool_name(payload.get("toolCall")))
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| tool_name(payload.get("tool_call")));
            if !single.is_empty() {
                final_tools.push(single);
            }
            let key = if turn.is_empty() { "__pending__".to_string() } else { turn.clone() };
            let turn_tools = tools_by_turn.get(&key).cloned().unwrap_or_default();
            typed.push(RxEvent::Turn {
                timestamp: ts,
                tokens: reasonix_tokens(record, payload),
                available: has_usage(record, payload),
                tools: uniq(turn_tools.into_iter().chain(pending.iter().cloned()).chain(final_tools)),
            });
            if !turn.is_empty() {
                tools_by_turn.remove(&turn);
            }
            tools_by_turn.remove("__pending__");
            pending.clear();
        }
    }
    let events = if snap_saw { if snap_applied { snapshot_events(&snapshot) } else { Vec::new() } } else { typed };
    let ok = !unsafe_log && !(damaged && records == 0);
    (ok, events)
}

// ------------------------------------------------------------------- list

/// Native Reasonix sessions by period (`readReasonixNativeSessions`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NativeSessions {
    pub today: BTreeMap<String, Session>,
    pub month: BTreeMap<String, Session>,
    pub all_time: BTreeMap<String, Session>,
}

#[derive(Default)]
struct Sidecars {
    meta: Option<PathBuf>,
    telemetry: Option<PathBuf>,
    events: Option<PathBuf>,
}

/// `readReasonixNativeSession`
fn native_session(meta_path: &Path, telemetry: Option<&Path>, events: Option<&Path>) -> Option<(Session, i64)> {
    let meta = read_bounded_json(meta_path, META_MAX_BYTES)?;
    let id = branch_id(&meta);
    if id.is_empty() {
        return None;
    }
    let usage = telemetry
        .and_then(read_telemetry_usage)
        .filter(|u| number(first_value(&[Some(u)], &["totalTokens", "total_tokens"])).is_some());
    let event_present = events.is_some_and(Path::is_file);
    let transcript = events.filter(|_| event_present).and_then(|p| {
        let (ok, events) = read_event_log(p);
        ok.then(|| {
            let latest = events
                .iter()
                .filter_map(|e| match e {
                    RxEvent::Prompt { timestamp, .. } | RxEvent::Turn { timestamp, .. } => {
                        super::common::iso_ms(timestamp)
                    }
                })
                .max();
            (events.iter().filter(|e| matches!(e, RxEvent::Turn { .. })).count() as u64, latest)
        })
    });
    if event_present && transcript.is_none() {
        return None;
    }
    if usage.is_none() && transcript.is_none() {
        return None;
    }
    let schema = number(first_value(&[Some(&meta)], &["schema_version", "schemaVersion"])).map(|n| n.max(0.0) as u64);
    let trusted = schema.is_some_and(|s| s >= 1);
    let raw_model = text(first_value(&[Some(&meta)], &["model"]), 256);
    let model = tm_core::usage::normalize_latest_model(&raw_model, "reasonix").unwrap_or(raw_model);
    let u = usage.as_ref();
    let total = first_number(&[u], &["totalTokens", "total_tokens"]).round() as u64;
    let explicit_usd = number(first_value(&[u], &["sessionCostUsd", "session_cost_usd"]));
    let currency = text(first_value(&[u], &["sessionCurrency", "session_currency"]), 16).to_uppercase();
    let reported = explicit_usd.map(|v| v.max(0.0)).or_else(|| {
        (currency == "USD")
            .then(|| number(first_value(&[u], &["sessionCost", "session_cost"])).map(|v| v.max(0.0)))
            .flatten()
    });
    let cache_read = first_number(&[u], &["cacheHitTokens", "cache_hit_tokens"]) as u64;
    let completion = first_number(&[u], &["completionTokens", "completion_tokens"]) as u64;
    let cache_write = first_number(&[u], &["cacheWriteTokens", "cache_write_tokens"]) as u64;
    let created = timestamp(first_value(&[Some(&meta)], &["created_at", "createdAt"]));
    let updated = timestamp(first_value(&[Some(&meta)], &["updated_at", "updatedAt"]));
    let preview = if trusted {
        Some(first_text(Some(&meta), &["preview"], 256)).filter(|t| !t.is_empty()).unwrap_or_else(|| {
            first_text(meta.get("preview").and_then(Value::as_object), &["text", "content", "value"], 256)
        })
    } else {
        String::new()
    };
    let title = [
        first_text(Some(&meta), &["custom_title", "customTitle", "name"], 512),
        first_text(Some(&meta), &["topic_title", "topicTitle"], 512),
        preview,
    ]
    .into_iter()
    .find(|t| !t.is_empty())
    .unwrap_or_else(|| "Reasonix Session".into());
    let mut models = BTreeMap::new();
    if !model.is_empty() && usage.is_some() {
        models.insert(
            model.clone(),
            Totals {
                tokens: total,
                cost_usd: reported.unwrap_or(0.0),
                cache_read,
                cache_write,
                output: completion,
                unpriced: 0,
            },
        );
    }
    let (message_count, last_message) = transcript.unwrap_or((0, None));
    let session = Session {
        client: "reasonix".into(),
        session_id: format!("reasonix:{id}"),
        title,
        totals: Totals {
            tokens: total,
            cost_usd: reported.unwrap_or(0.0),
            cache_read,
            cache_write,
            output: completion,
            unpriced: 0,
        },
        message_count,
        models,
        first_active_ms: created,
        last_active_ms: updated,
        meta: tm_core::sessions::SessionMeta {
            native_row: true,
            detail_available: message_count > 0,
            session_ref: session_file_ref(meta_path),
            token_data_unavailable: usage.is_none(),
            parent_session_id: String::new(),
            // A branch has one model.
            latest_model: Some(model).filter(|model| !model.is_empty() && usage.is_some()),
            ..Default::default()
        },
        ..Default::default()
    };
    // `sessionPeriodKeys` reads activity from the last transcript message.
    Some((session, last_message.or(created).unwrap_or(0)))
}

/// `readReasonixNativeSessions` for `home`, bucketed by the local day /
/// month of the last activity, All Time from `allTimeSince`.
pub fn read_native_sessions(home: &Path, all_time_since: &str, now_ms: i64) -> NativeSessions {
    use chrono::{Datelike, TimeZone};
    let state = reasonix_home(home);
    let mut by_stem: BTreeMap<PathBuf, Sidecars> = BTreeMap::new();
    for dir in session_directories(&state) {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_file()) {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let (stem, slot) = if let Some(s) = name.strip_suffix(META_SUFFIX) {
                (s, 0)
            } else if let Some(s) = name.strip_suffix(TELEMETRY_SUFFIX) {
                (s, 1)
            } else if let Some(s) = name.strip_suffix(EVENTS_SUFFIX) {
                (s, 2)
            } else {
                continue;
            };
            if stem.is_empty() {
                continue;
            }
            let c = by_stem.entry(dir.join(stem)).or_default();
            match slot {
                0 => c.meta = Some(entry.path()),
                1 => c.telemetry = Some(entry.path()),
                _ => c.events = Some(entry.path()),
            }
        }
    }
    let mut candidates: Vec<Sidecars> = by_stem.into_values().collect();
    candidates.sort_by_key(|c| c.meta.clone().or(c.telemetry.clone()).unwrap_or_default());
    let mut by_id: BTreeMap<String, (Session, i64)> = BTreeMap::new();
    for c in candidates {
        let Some(meta) = &c.meta else { continue };
        if c.telemetry.is_none() && c.events.is_none() {
            continue;
        }
        let Some((session, activity)) = native_session(meta, c.telemetry.as_deref(), c.events.as_deref()) else {
            continue;
        };
        let sort = |s: &Session| s.last_active_ms.or(s.first_active_ms).unwrap_or(0);
        if by_id.get(&session.session_id).is_none_or(|(prev, _)| sort(&session) >= sort(prev)) {
            by_id.insert(session.session_id.clone(), (session, activity));
        }
    }
    let local = |ms: i64| chrono::Local.timestamp_millis_opt(ms).single();
    let now = local(now_ms);
    let since = if all_time_since.trim().is_empty() {
        Some(i64::MIN)
    } else if let Ok(d) = chrono::NaiveDate::parse_from_str(all_time_since.trim(), "%Y-%m-%d") {
        d.and_hms_opt(0, 0, 0)
            .and_then(|t| chrono::Local.from_local_datetime(&t).single())
            .map(|t| t.timestamp_millis())
    } else {
        super::common::iso_ms(all_time_since)
    };
    let mut out = NativeSessions::default();
    for (key, (session, activity)) in by_id {
        let Some(created) = session.first_active_ms.and_then(local) else { continue };
        let at = local(activity).unwrap_or(created);
        if let Some(now) = now {
            if at.date_naive() == now.date_naive() {
                out.today.insert(key.clone(), session.clone());
            }
            if at.year() == now.year() && at.month() == now.month() {
                out.month.insert(key.clone(), session.clone());
            }
        }
        if since.is_some_and(|s| created.timestamp_millis() >= s) {
            out.all_time.insert(key, session);
        }
    }
    out
}

/// `findSessionEventFile` + `readReasonixSessionEvents`: the branch whose
/// meta names the id (and matches the row's file ref), its replayed events.
pub fn read_session_events(home: &Path, session_id: &str, session_ref: Option<&str>) -> Option<Vec<RxEvent>> {
    let id = session_id.trim().strip_prefix("reasonix:")?.trim();
    if id.is_empty() {
        return None;
    }
    let state = reasonix_home(home);
    for dir in session_directories(&state) {
        let mut names: Vec<(String, String, u8)> = std::fs::read_dir(&dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                if let Some(s) = name.strip_suffix(META_SUFFIX) {
                    Some((name.clone(), s.to_string(), 0))
                } else {
                    name.strip_suffix(LEGACY_META_SUFFIX).map(|s| (name.clone(), s.to_string(), 1))
                }
            })
            .collect();
        names.sort_by(|a, b| a.0.cmp(&b.0).then(a.2.cmp(&b.2)));
        for (name, stem, _) in names {
            let meta_path = dir.join(&name);
            if session_ref.is_some_and(|r| r != session_file_ref(&meta_path)) {
                continue;
            }
            let Some(meta) = read_bounded_json(&meta_path, META_MAX_BYTES) else { continue };
            if branch_id(&meta) != id {
                continue;
            }
            let events = dir.join(format!("{stem}{EVENTS_SUFFIX}"));
            if events.is_file() {
                let (ok, events) = read_event_log(&events);
                return ok.then_some(events);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_replays_native_sessions() {
        let home = std::env::temp_dir().join(format!("tm-rx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".reasonix/projects/p1/sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        std::fs::write(
            dir.join("b1.jsonl.meta"),
            serde_json::json!({"id":"br-1","custom_title":"Refactor","model":"deepseek-chat","created_at":now - 1000,"updated_at":now,"schema_version":1}).to_string(),
        )
        .unwrap();
        std::fs::write(
            dir.join("b1.jsonl.telemetry.json"),
            r#"{"usage":{"totalTokens":120,"cacheHitTokens":20,"completionTokens":30,"sessionCostUsd":0.25}}"#,
        )
        .unwrap();
        let events = [
            serde_json::json!({"type":"replace","schema_version":1,"messages":[{"role":"user","content":"<response-language>en</response-language> do it","ts":now - 900}]}),
            serde_json::json!({"type":"append","schema_version":1,"message_index":1,"ts":now - 800,"messages":[{"role":"assistant","tool_calls":[{"function":{"name":"edit"}}]}]}),
        ];
        std::fs::write(dir.join("b1.events.jsonl"), events.iter().map(|e| format!("{e}\n")).collect::<String>())
            .unwrap();
        let sessions = read_native_sessions(&home, "", now);
        let s = &sessions.today["reasonix:br-1"];
        assert_eq!((s.title.as_str(), s.totals.tokens, s.message_count), ("Refactor", 120, 1));
        assert!(s.meta.native_row && s.meta.detail_available);
        let replay = read_session_events(&home, "reasonix:br-1", Some(&s.meta.session_ref)).unwrap();
        assert_eq!(replay[0], RxEvent::Prompt { timestamp: iso(now - 900), text: "do it".into() });
        assert!(
            matches!(&replay[1], RxEvent::Turn { available: false, tools, .. } if tools == &vec!["edit".to_string()])
        );
        assert!(read_session_events(&home, "reasonix:br-1", Some("other")).is_none());
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn legacy_typed_events_carry_usage() {
        let dir = std::env::temp_dir().join(format!("tm-rx-legacy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("x.events.jsonl");
        let lines = [
            serde_json::json!({"type":"user.message","text":"hello","ts":"2026-01-01T00:00:00Z"}),
            serde_json::json!({"type":"tool.call","turn":1,"name":"bash"}),
            serde_json::json!({"type":"model.final","turn":1,"usage":{"prompt_tokens":10,"cache_hit_tokens":4,"completion_tokens":3}}),
        ];
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        let (ok, events) = read_event_log(&path);
        assert!(ok);
        assert!(
            matches!(&events[1], RxEvent::Turn { tokens, available: true, tools, .. } if *tokens == [6, 3, 4, 0, 0] && tools == &vec!["bash".to_string()])
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
