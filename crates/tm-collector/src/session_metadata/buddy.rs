//! CodeBuddy / WorkBuddy (`providers/codebuddy/sessionMetadata.js`,
//! `transcript.js`, `extension.js`, `paths.js`; `providers/workbuddy/
//! sessionMetadata.js` + `sessionContext.js`).
//!
//! One bounded pass over a transcript answers the title (`custom-title`
//! outranks the newest `ai-title`) and the turn boundary (assistant
//! `status`, reopened by a later user prompt). Sessions from the VS Code
//! extension store read their title, workspace and request state from its
//! two index levels.

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use super::common::{
    clean_title_ellipsis, db_stamp, env_nonempty, find_session_files, normalize_context, open_ro, row_f64,
};
use super::latest_model::model_name;
use super::{Ctx, Due, ResolvedMeta, file_session_metadata};

const MAX_LINE_BYTES: usize = 64 * 1024;

const NON_PROMPT_FLAGS: [&str; 6] =
    ["skipRun", "isMeta", "isCompactInternal", "isSummary", "isCompacted", "isSubAgent"];

/// `contentText`: string content, or the concatenated `input_text` parts.
pub fn content_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(parts)) => parts
            .iter()
            .map(|p| match p {
                Value::String(s) => s.clone(),
                _ if p.get("type").and_then(Value::as_str) == Some("input_text") => {
                    p.get("text").and_then(Value::as_str).unwrap_or("").to_string()
                }
                _ => String::new(),
            })
            .collect(),
        _ => String::new(),
    }
}

/// `userPromptText`: the `<user_query>` body when present.
pub fn user_prompt_text(entry: &Value) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let text = content_text(entry.get("content"));
    let re = RE.get_or_init(|| regex::Regex::new(r"(?s)<user_query>(.*?)</user_query>").expect("regex"));
    let body = re.captures(&text).map(|c| c[1].to_string()).unwrap_or(text);
    body.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn is_synthetic_prompt(text: &str) -> bool {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let t = text.trim();
    t.is_empty()
        || RE
            .get_or_init(|| {
                regex::Regex::new(r"^</?(?:command-name|command-message|command-args|local-command-stdout|local-command-caveat|bash-input|bash-stdout|bash-stderr|system-reminder|task-notification|teammate-message|conversation_history_summary|cb_summary)\b").expect("regex")
            })
            .is_match(t)
}

/// `isUserPromptRecord`
pub fn is_user_prompt_record(entry: &Value) -> bool {
    if entry.get("type").and_then(Value::as_str) != Some("message")
        || entry.get("role").and_then(Value::as_str) != Some("user")
    {
        return false;
    }
    if let Some(data) = entry.get("providerData").filter(|d| d.is_object())
        && NON_PROMPT_FLAGS.iter().any(|f| data.get(*f) == Some(&Value::Bool(true)))
    {
        return false;
    }
    !is_synthetic_prompt(&user_prompt_text(entry))
}

/// `assistantStatus`
fn assistant_status(entry: &Value) -> Option<&str> {
    if entry.get("type").and_then(Value::as_str) != Some("message")
        || entry.get("role").and_then(Value::as_str) != Some("assistant")
    {
        return None;
    }
    entry.get("status").and_then(Value::as_str).filter(|s| matches!(*s, "completed" | "incomplete"))
}

/// `messageIdOf`
pub fn message_id_of(entry: &Value) -> String {
    entry.get("providerData").and_then(|d| d.get("messageId")).and_then(Value::as_str).unwrap_or("").to_string()
}

/// A Buddy usage triple-plus (`buddyUsageTokens`): reasoning is additive.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BuddyTokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub total: u64,
}

fn int(v: Option<&Value>) -> Option<i64> {
    v.and_then(|v| v.as_i64().or_else(|| v.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64)))
}

/// `buddyUsageTokens`
pub fn buddy_usage_tokens(usage: Option<&Value>) -> Option<BuddyTokens> {
    let usage = usage.filter(|u| u.is_object())?;
    let first_option = |keys: &[&str]| keys.iter().find_map(|k| int(usage.get(*k)));
    let first_present = |keys: &[&str]| first_option(keys).unwrap_or(0).max(0);
    let first_positive = |keys: &[&str]| {
        keys.iter()
            .find_map(|k| int(usage.get(*k)).filter(|v| *v > 0))
            .or_else(|| first_option(keys))
            .unwrap_or(0)
            .max(0)
    };
    let cache_read = first_positive(&[
        "cache_read_input_tokens",
        "cacheReadInputTokens",
        "cacheTokens",
        "prompt_cache_hit_tokens",
        "cached_tokens",
    ]);
    let output = first_present(&["output_tokens", "outputTokens", "completion_tokens"]);
    let cache_write = first_positive(&[
        "cache_creation_input_tokens",
        "cacheCreationInputTokens",
        "cachedWriteTokens",
        "prompt_cache_write_tokens",
    ]);
    let reasoning = first_present(&["completion_thinking_tokens", "completionThinkingTokens", "reasoningTokens"]);
    let miss = first_option(&["cachedMissTokens", "cacheMissTokens"]);
    let mut input = match miss {
        Some(m) => m.max(0),
        None => first_present(&["input_tokens", "inputTokens", "prompt_tokens"]),
    };
    let reported = first_option(&["total_tokens", "totalTokens"]);
    if miss.is_none() && reported.is_some_and(|t| t.max(0) == input + output) && cache_read > 0 {
        input -= cache_read;
    }
    let total = input + output + cache_read + cache_write + reasoning;
    (total > 0).then(|| BuddyTokens {
        input: input.max(0) as u64,
        output: output as u64,
        cache_read: cache_read as u64,
        cache_write: cache_write as u64,
        reasoning: reasoning as u64,
        total: total.max(0) as u64,
    })
}

/// `usageTokens`: a completed (or status-less) response's usage.
pub fn usage_tokens(entry: &Value) -> Option<BuddyTokens> {
    if let Some(status) = entry.get("status").filter(|s| !s.is_null())
        && status.as_str() != Some("completed")
    {
        return None;
    }
    let usage = [
        entry.get("message").and_then(|m| m.get("usage")),
        entry.get("providerData").and_then(|d| d.get("usage")),
        entry.get("providerData").and_then(|d| d.get("rawUsage")),
    ]
    .into_iter()
    .flatten()
    .find(|u| u.is_object());
    buddy_usage_tokens(usage)
}

/// The model of a reply, named by the record that states its usage. What
/// CodeBuddy does on its own (`NON_PROMPT_FLAGS`) is no reply.
pub(super) fn reply_model(entry: &Value) -> Option<&str> {
    let kind = entry.get("type").and_then(Value::as_str)?;
    let message = kind == "message" && entry.get("role").and_then(Value::as_str) == Some("assistant");
    let data = entry.get("providerData").filter(|_| message || kind == "function_call")?;
    if NON_PROMPT_FLAGS.iter().any(|flag| data.get(*flag) == Some(&Value::Bool(true))) {
        return None;
    }
    usage_tokens(entry)?;
    model_name(data.get("model")).or_else(|| model_name(data.get("requestModelId")))
}

#[derive(Debug, Clone, Default)]
struct TranscriptState {
    custom_title: String,
    title: String,
    status: String,
    user_since_stop: bool,
}

fn apply_line(state: &mut TranscriptState, line: &[u8]) {
    let Ok(entry) = serde_json::from_slice::<Value>(line) else { return };
    let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "custom-title" || kind == "ai-title" {
        let raw = entry.get("customTitle").or_else(|| entry.get("aiTitle")).and_then(Value::as_str).unwrap_or("");
        let title = clean_title_ellipsis(raw);
        if !title.is_empty() {
            if kind == "custom-title" {
                state.custom_title = title;
            } else {
                state.title = title;
            }
        }
        return;
    }
    if let Some(status) = assistant_status(&entry) {
        state.status = status.to_string();
        state.user_since_stop = false;
        return;
    }
    if is_user_prompt_record(&entry) {
        state.user_since_stop = true;
    }
}

/// `readSessionMetadata`: `(title, turnEnded)`, cached by identity + size +
/// mtime.
pub fn read_transcript_metadata(path: &Path) -> (String, Option<bool>) {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, String, Option<bool>)>>> = OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else { return (String::new(), None) };
    let key = format!("{}:{:?}", meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, t, e)) = cache.lock().ok().and_then(|c| c.get(path).cloned())
        && k == key
    {
        return (t, e);
    }
    let mut state = TranscriptState::default();
    let mut bytes = Vec::new();
    if std::fs::File::open(path).and_then(|mut f| f.read_to_end(&mut bytes)).is_err() {
        return (String::new(), None);
    }
    for line in bytes.split(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if !line.is_empty() && line.len() <= MAX_LINE_BYTES {
            apply_line(&mut state, line);
        }
    }
    let title = if state.custom_title.is_empty() { state.title.clone() } else { state.custom_title.clone() };
    let ended = (!state.status.is_empty()).then(|| !state.user_since_stop && state.status == "completed");
    if let Ok(mut c) = cache.lock() {
        if c.len() > 1024 {
            c.clear();
        }
        c.insert(path.to_path_buf(), (key, title.clone(), ended));
    }
    (title, ended)
}

fn resolve_projects(roots: &[PathBuf], sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let ids: HashSet<String> = sessions.iter().map(|(_, id, _)| id.clone()).collect();
    let mut files: HashMap<String, PathBuf> = HashMap::new();
    for root in roots {
        for (id, path) in find_session_files(root, &ids) {
            files.entry(id).or_insert(path);
        }
    }
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(path) = files.get(id) else { continue };
        let (title, turn_ended) = read_transcript_metadata(path);
        out.insert(key.clone(), ResolvedMeta { title, turn_ended, ..file_session_metadata(id, path) });
    }
    out
}

// --------------------------------------------------------------- extension

/// `codebuddyExtensionDataRoots`
pub fn extension_data_roots(home: &Path) -> Vec<PathBuf> {
    let mut bases = vec![home.join("AppData/Local/CodeBuddyExtension")];
    if cfg!(target_os = "macos") {
        bases.push(home.join("Library/Application Support/CodeBuddyExtension"));
    } else if cfg!(target_os = "linux") {
        let xdg = env_nonempty("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
        bases.push(xdg.join("CodeBuddyExtension"));
    } else {
        let local = env_nonempty("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Local"));
        bases.push(local.join("CodeBuddyExtension"));
    }
    bases.dedup();
    bases.into_iter().map(|b| b.join("Data")).collect()
}

/// One message of an extension conversation.
#[derive(Debug, Clone, Default)]
pub struct ExtensionEntry {
    pub role: String,
    pub display_text: String,
    pub text: String,
    pub created_at: Option<Value>,
}

/// `findExtensionSessions` result for one request (trace id).
#[derive(Debug, Clone, Default)]
pub struct ExtensionSession {
    pub title: String,
    pub workspace_folder: String,
    pub state: String,
    pub started_at: Option<Value>,
    pub usage: Option<Value>,
    pub entries: Vec<ExtensionEntry>,
}

fn dirs(path: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .map(|e| e.path())
        .collect();
    out.sort();
    out
}

fn parse_object(v: Option<&Value>) -> Value {
    match v {
        Some(o @ Value::Object(_)) => o.clone(),
        Some(Value::String(s)) => serde_json::from_str::<Value>(s).ok().filter(Value::is_object).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

fn block_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|b| match b {
                Value::String(s) => s.trim().to_string(),
                _ => b.get("text").and_then(Value::as_str).unwrap_or("").trim().to_string(),
            })
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `findExtensionSessions`: requests keyed by their trace (= session) id.
pub fn find_extension_sessions(home: &Path, ids: &HashSet<String>) -> HashMap<String, ExtensionSession> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let mut history = Vec::new();
    for base in extension_data_roots(home) {
        let mut level = vec![base];
        for _ in 0..4 {
            let mut next = Vec::new();
            for dir in &level {
                for child in dirs(dir) {
                    if child.file_name().is_some_and(|n| n == "history") {
                        history.push(child);
                    } else {
                        next.push(child);
                    }
                }
            }
            level = next;
        }
    }
    let ws_re = regex::Regex::new(r"Workspace Folder: (.+)").expect("regex");
    for history_dir in history {
        for workspace in dirs(&history_dir) {
            let workspace_titles: Option<HashMap<String, String>> =
                super::common::read_json(&workspace.join("index.json"), 16 << 20).map(|v| {
                    v.get("conversations")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|c| {
                            Some((
                                c.get("id")?.as_str()?.to_string(),
                                clean_title_ellipsis(c.get("name").and_then(Value::as_str).unwrap_or("")),
                            ))
                        })
                        .collect()
                });
            for conversation in dirs(&workspace) {
                let Some(index) = super::common::read_json(&conversation.join("index.json"), 16 << 20) else {
                    continue;
                };
                let requests: Vec<Value> = index.get("requests").and_then(Value::as_array).cloned().unwrap_or_default();
                let mut files: Vec<PathBuf> = std::fs::read_dir(conversation.join("messages"))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .map(|e| e.path())
                    .filter(|p| p.extension().is_some_and(|e| e == "json"))
                    .collect();
                files.sort();
                let mut by_message: HashMap<String, (String, ExtensionEntry)> = HashMap::new();
                let mut workspace_folder = String::new();
                for file in files {
                    let Some(record) = super::common::read_json(&file, 16 << 20) else { continue };
                    let id = record
                        .get("id")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| {
                            file.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
                        });
                    let extra = parse_object(record.get("extra"));
                    let message = parse_object(record.get("message"));
                    let text = block_text(message.get("content"));
                    if workspace_folder.is_empty()
                        && let Some(c) = ws_re.captures(&text)
                    {
                        workspace_folder = c[1].trim().to_string();
                    }
                    let display = extra
                        .get("sourceContentBlocks")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(|b| b.get("text").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
                        .collect::<Vec<_>>()
                        .join(" ");
                    let trace = extra.get("traceId").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    by_message.insert(
                        id,
                        (
                            trace,
                            ExtensionEntry {
                                role: record.get("role").and_then(Value::as_str).unwrap_or("").to_string(),
                                display_text: display.split_whitespace().collect::<Vec<_>>().join(" "),
                                text: text.split_whitespace().collect::<Vec<_>>().join(" "),
                                created_at: record.get("createdAt").cloned(),
                            },
                        ),
                    );
                }
                let mut seen_traces = HashSet::new();
                for request in &requests {
                    let messages: Vec<String> = request
                        .get("messages")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(String::from)
                        .collect();
                    for message_id in &messages {
                        let Some((trace, _)) = by_message.get(message_id) else { continue };
                        let trace = if trace.is_empty() { message_id.trim().to_string() } else { trace.clone() };
                        if trace.is_empty() || !seen_traces.insert(trace.clone()) {
                            continue;
                        }
                        if !ids.contains(&trace) || out.contains_key(&trace) {
                            continue;
                        }
                        let conversation_id =
                            conversation.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        out.insert(
                            trace,
                            ExtensionSession {
                                title: workspace_titles
                                    .as_ref()
                                    .and_then(|t| t.get(&conversation_id))
                                    .cloned()
                                    .unwrap_or_default(),
                                workspace_folder: workspace_folder.clone(),
                                state: request.get("state").and_then(Value::as_str).unwrap_or("").trim().to_string(),
                                started_at: request.get("startedAt").cloned(),
                                usage: request.get("usage").filter(|u| u.is_object()).cloned(),
                                entries: messages
                                    .iter()
                                    .filter_map(|m| by_message.get(m).map(|(_, e)| e.clone()))
                                    .collect(),
                            },
                        );
                        if out.len() == ids.len() {
                            return out;
                        }
                    }
                }
            }
        }
    }
    out
}

/// CodeBuddy: the CLI projects tree, then the extension store.
pub fn resolve_codebuddy(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let mut out = resolve_projects(&[ctx.home.join(".codebuddy/projects")], sessions);
    let unresolved: HashSet<String> =
        sessions.iter().filter(|(k, _, _)| !out.contains_key(k)).map(|(_, id, _)| id.clone()).collect();
    if unresolved.is_empty() {
        return out;
    }
    let found = find_extension_sessions(ctx.home, &unresolved);
    for (key, id, _) in sessions {
        let Some(ext) = found.get(id) else { continue };
        out.insert(
            key.clone(),
            ResolvedMeta {
                title: ext.title.clone(),
                project_path: ext.workspace_folder.clone(),
                turn_ended: (!ext.state.is_empty()).then(|| ext.state == "complete"),
                ..Default::default()
            },
        );
    }
    out
}

/// WorkBuddy: both homes' projects trees, plus the live `session_usage`
/// context pair from `workbuddy.db`.
pub fn resolve_workbuddy(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, HashMap<String, Option<Option<(u64, u64)>>>)>>> =
        OnceLock::new();
    let mut out =
        resolve_projects(&[ctx.home.join(".workbuddy/projects"), ctx.home.join(".workbuddy-ai/projects")], sessions);
    let live: Vec<&Due> = sessions
        .iter()
        .filter(|(key, id, _)| {
            out.get(key).is_some_and(|m| {
                super::common::should_read_context(m.last_used_ms.or(m.started_ms).unwrap_or(0), ctx.now_ms)
            }) || ctx.live("workbuddy", id)
        })
        .collect();
    let mut remaining: Vec<&Due> = live;
    for dir in [".workbuddy-ai", ".workbuddy"] {
        if remaining.is_empty() {
            break;
        }
        let db = ctx.home.join(dir).join("workbuddy.db");
        let stamp = db_stamp(&db);
        if stamp.is_empty() {
            continue;
        }
        let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(db.clone()).or_default();
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new());
        }
        let missing: Vec<&String> =
            remaining.iter().map(|(_, id, _)| id).filter(|id| !entry.1.contains_key(*id)).collect();
        if !missing.is_empty() {
            let Some(conn) = open_ro(&db) else { continue };
            let Ok(mut stmt) = conn.prepare("SELECT used, size FROM session_usage WHERE session_id = ?") else {
                continue;
            };
            for id in missing {
                let row = stmt.query_row([id], |r| Ok((row_f64(r, 0), row_f64(r, 1)))).ok();
                entry.1.insert(
                    id.clone(),
                    row.map(|(used, size)| normalize_context(used.unwrap_or(0.0), size.unwrap_or(0.0))),
                );
            }
        }
        remaining.retain(|(key, id, _)| match entry.1.get(id) {
            Some(Some(context)) => {
                if let Some(c) = context {
                    out.entry(key.clone()).or_default().context = Some(*c);
                }
                false
            }
            _ => true,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_turns() {
        let dir = std::env::temp_dir().join(format!("tm-buddy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.jsonl");
        let lines = [
            serde_json::json!({"type":"ai-title","aiTitle":"First"}),
            serde_json::json!({"type":"message","role":"assistant","status":"completed"}),
            serde_json::json!({"type":"custom-title","customTitle":"Renamed"}),
            serde_json::json!({"type":"message","role":"user","content":"next please"}),
        ];
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        assert_eq!(read_transcript_metadata(&path), ("Renamed".into(), Some(false)));
        assert_eq!(
            buddy_usage_tokens(Some(
                &serde_json::json!({"input_tokens": 100, "output_tokens": 10, "cache_read_input_tokens": 60, "total_tokens": 110})
            )),
            Some(BuddyTokens { input: 40, output: 10, cache_read: 60, cache_write: 0, reasoning: 0, total: 110 })
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
