//! The former Cursor CLI chats, listed as Grok sessions.
//!
//! User decision (a deliberate deviation from upstream): Cursor merged into
//! Grok. The Grok CLI (`~/.grok/bin/agent-host`, also installed as
//! `cursor-agent`) still lists the conversations the Cursor CLI kept in
//! `~/.cursor/chats/<md5(cwd)>/<agentId>/` (`meta.json` + a content-addressed
//! `store.db`). Tokscale reports no usage for them (the Cursor CLI never wrote
//! token counts locally), so they become native display rows
//! (`tokenDataUnavailable`) like Reasonix's, and their transcript opens in
//! Session Details.
//!
//! Strictly read-only: the store is opened `immutable=1` (no WAL/SHM writes,
//! no locks) and nothing under `~/.cursor` is ever written.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::{Map, Value};
use tm_core::usage::Session;

use super::reasonix::NativeSessions;

/// The client the chats display under (`tm_core::catalog::MERGED_CLIENTS`).
pub const CLIENT: &str = "grok";
/// Larger `meta.json` files are not chat metadata.
const META_MAX_BYTES: u64 = 64 * 1024;
/// Prompt / title previews are cut to this many characters.
const PREVIEW_CHARS: usize = 240;

/// `~/.cursor/chats` (`CURSOR_CONFIG_DIR` overrides `~/.cursor`).
pub fn chats_root(home: &Path) -> PathBuf {
    match std::env::var_os("CURSOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("chats"),
        None => home.join(".cursor/chats"),
    }
}

/// One chat directory: `<root>/<workspace hash>/<agent id>/`.
struct Chat {
    id: String,
    dir: PathBuf,
    meta: Map<String, Value>,
}

fn is_chat_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn read_meta(path: &Path) -> Option<Map<String, Value>> {
    let len = std::fs::metadata(path).ok()?.len();
    if len > META_MAX_BYTES {
        return None;
    }
    match serde_json::from_slice::<Value>(&std::fs::read(path).ok()?).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

fn chats(home: &Path) -> Vec<Chat> {
    let mut out = Vec::new();
    for workspace in std::fs::read_dir(chats_root(home)).into_iter().flatten().flatten() {
        if !workspace.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        for entry in std::fs::read_dir(workspace.path()).into_iter().flatten().flatten() {
            let id = entry.file_name().to_string_lossy().into_owned();
            if !is_chat_id(&id) || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let dir = entry.path();
            let Some(meta) = read_meta(&dir.join("meta.json")) else { continue };
            out.push(Chat { id, dir, meta });
        }
    }
    out
}

fn find_chat(home: &Path, id: &str) -> Option<Chat> {
    if !is_chat_id(id) {
        return None;
    }
    for workspace in std::fs::read_dir(chats_root(home)).into_iter().flatten().flatten() {
        let dir = workspace.path().join(id);
        if let Some(meta) = read_meta(&dir.join("meta.json")) {
            return Some(Chat { id: id.to_string(), dir, meta });
        }
    }
    None
}

/// `store.db` opened immutable: SQLite never writes, locks or replays a WAL.
fn open_store(dir: &Path) -> Option<Connection> {
    let path = dir.join("store.db");
    if !path.is_file() {
        return None;
    }
    let mut uri = url_path(&path);
    uri.insert_str(0, "file:");
    uri.push_str("?immutable=1");
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    Connection::open_with_flags(uri, flags).ok()
}

/// A filesystem path as a `file:` URI path (percent-encoding `?`, `#`, `%`).
fn url_path(path: &Path) -> String {
    let mut out = String::new();
    for c in path.to_string_lossy().chars() {
        match c {
            '?' => out.push_str("%3f"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            _ => out.push(c),
        }
    }
    out
}

fn ms(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_f64).filter(|n| n.is_finite() && *n > 0.0).map(|n| n as i64)
}

fn cut(text: &str, max: usize) -> String {
    let collapsed = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(max).collect()
}

/// The store's agent record (`meta` row `0`, hex-encoded JSON): only the
/// display fields are kept.
fn store_meta(conn: &Connection) -> Map<String, Value> {
    let hex: Option<String> = conn.query_row("SELECT value FROM meta WHERE key = '0'", [], |r| r.get(0)).ok();
    let bytes: Option<Vec<u8>> = hex.and_then(|h| {
        (h.len() % 2 == 0)
            .then(|| (0..h.len()).step_by(2).map(|i| u8::from_str_radix(&h[i..i + 2], 16).ok()).collect())
            .flatten()
    });
    let Some(Value::Object(map)) = bytes.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
        return Map::new();
    };
    map.into_iter().filter(|(k, _)| matches!(k.as_str(), "name" | "lastUsedModel" | "createdAt")).collect()
}

/// One transcript message of a chat, in store order.
#[derive(Debug, Clone, PartialEq)]
pub enum ChatEvent {
    /// A user query and its `<timestamp>` (RFC 3339, empty when absent).
    Prompt { timestamp: String, text: String },
    /// An assistant reply and the tools it called.
    Reply { tools: Vec<String> },
}

/// `<tag>…</tag>`'s inner text.
fn tagged<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = text.find(&open)? + open.len();
    let end = text[start..].find(&close)? + start;
    Some(text[start..end].trim())
}

/// `Monday, Nov 30, 2026, 11:32 AM (UTC+8)` → RFC 3339.
fn parse_prompt_time(value: &str) -> Option<String> {
    let (stamp, zone) = value.rsplit_once(" (UTC")?;
    let zone = zone.strip_suffix(')')?;
    let offset_secs = if zone.is_empty() {
        0
    } else {
        let (sign, rest) = zone.split_at(1);
        let (h, m) = rest.split_once(':').unwrap_or((rest, "0"));
        let secs = h.parse::<i32>().ok()? * 3600 + m.parse::<i32>().ok()? * 60;
        if sign == "-" { -secs } else { secs }
    };
    let stamp = stamp.split_once(", ").map_or(stamp, |(_, rest)| rest);
    let naive = chrono::NaiveDateTime::parse_from_str(stamp, "%b %d, %Y, %I:%M %p").ok()?;
    let offset = chrono::FixedOffset::east_opt(offset_secs)?;
    let at = naive.and_local_timezone(offset).single()?;
    Some(at.with_timezone(&chrono::Utc).to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
}

/// When a user message was sent, by the `<timestamp>` in it.
pub(crate) fn prompt_time(text: &str) -> Option<String> {
    tagged(text, "timestamp").and_then(parse_prompt_time)
}

pub(crate) fn content_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .filter(|i| i.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|i| i.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A user message as a prompt: the `<user_query>` text (messages without
/// one are context injections, not prompts).
fn prompt_event(content: &Value) -> Option<ChatEvent> {
    let text = content_text(content);
    let query = tagged(&text, "user_query")?;
    let timestamp = prompt_time(&text).unwrap_or_default();
    Some(ChatEvent::Prompt { timestamp, text: cut(query, PREVIEW_CHARS) })
}

fn reply_event(content: &Value) -> ChatEvent {
    let mut tools: Vec<String> = Vec::new();
    for item in content.as_array().into_iter().flatten() {
        if item.get("type").and_then(Value::as_str) == Some("tool-call")
            && let Some(name) = item.get("toolName").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty())
            && !tools.iter().any(|t| t == name)
        {
            tools.push(name.to_string());
        }
    }
    ChatEvent::Reply { tools }
}

/// The chat's user prompts and assistant replies in store (insertion) order.
fn store_events(conn: &Connection) -> Vec<ChatEvent> {
    let Ok(mut stmt) = conn.prepare("SELECT data FROM blobs ORDER BY rowid") else { return Vec::new() };
    let Ok(rows) = stmt.query_map([], |r| r.get::<_, Vec<u8>>(0)) else { return Vec::new() };
    let mut out = Vec::new();
    for data in rows.flatten() {
        // Message blobs are JSON objects; tree nodes are binary.
        if !data.starts_with(b"{\"role\":\"user\"") && !data.starts_with(b"{\"role\":\"assistant\"") {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&data) else { continue };
        let content = message.get("content").cloned().unwrap_or(Value::Null);
        match message.get("role").and_then(Value::as_str) {
            Some("user") => out.extend(prompt_event(&content)),
            Some("assistant") => out.push(reply_event(&content)),
            _ => {}
        }
    }
    out
}

/// The transcript of chat `id` (`grok:` prefix allowed), or `None` when no
/// such chat exists.
pub fn read_session_events(home: &Path, id: &str) -> Option<Vec<ChatEvent>> {
    let id = id.trim();
    let chat = find_chat(home, id.strip_prefix("grok:").unwrap_or(id))?;
    Some(open_store(&chat.dir).map(|conn| store_events(&conn)).unwrap_or_default())
}

/// A chat as a native Grok session row (no token data), with its activity
/// time for period bucketing.
fn native_session(chat: &Chat) -> Option<Session> {
    let meta = &chat.meta;
    let conn = open_store(&chat.dir);
    let store = conn.as_ref().map(store_meta).unwrap_or_default();
    let events = conn.as_ref().map(store_events).unwrap_or_default();
    let prompts: Vec<&str> = events
        .iter()
        .filter_map(|e| match e {
            ChatEvent::Prompt { text, .. } => Some(text.as_str()),
            ChatEvent::Reply { .. } => None,
        })
        .collect();
    let has_conversation = meta.get("hasConversation").and_then(Value::as_bool).unwrap_or(false);
    if !has_conversation && prompts.is_empty() {
        return None;
    }
    let created = ms(meta.get("createdAtMs")).or_else(|| ms(store.get("createdAt")))?;
    let updated = ms(meta.get("updatedAtMs")).filter(|u| *u >= created).unwrap_or(created);
    let title = [meta.get("title"), store.get("name")]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(|t| cut(t, PREVIEW_CHARS))
        .find(|t| !t.is_empty() && t != "New Agent")
        .or_else(|| prompts.first().map(|p| cut(p, 96)))
        .unwrap_or_default();
    let cwd = meta.get("cwd").and_then(Value::as_str).unwrap_or_default().trim().to_string();
    let project_label = Path::new(&cwd).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let model = store.get("lastUsedModel").and_then(Value::as_str).map(str::trim).filter(|m| !m.is_empty());
    let replies = events.iter().filter(|e| matches!(e, ChatEvent::Reply { .. })).count() as u64;
    Some(Session {
        client: CLIENT.into(),
        session_id: chat.id.clone(),
        title,
        project_label,
        project_path: cwd,
        message_count: replies,
        first_active_ms: Some(created),
        last_active_ms: Some(updated),
        meta: tm_core::sessions::SessionMeta {
            native_row: true,
            detail_available: !events.is_empty(),
            token_data_unavailable: true,
            latest_model: model.map(str::to_lowercase),
            ..Default::default()
        },
        ..Default::default()
    })
}

/// Every former Cursor CLI chat as a native Grok row (`grok:<agentId>`),
/// bucketed like Reasonix's: Today / Month by the last activity, All Time
/// from `all_time_since` by creation.
pub fn read_native_sessions(home: &Path, all_time_since: &str, now_ms: i64) -> NativeSessions {
    use chrono::{Datelike, TimeZone};
    let mut by_key: BTreeMap<String, Session> = BTreeMap::new();
    for chat in chats(home) {
        if let Some(session) = native_session(&chat) {
            by_key.insert(format!("{CLIENT}:{}", session.session_id), session);
        }
    }
    let local = |ms: i64| chrono::Local.timestamp_millis_opt(ms).single();
    let since = chrono::NaiveDate::parse_from_str(all_time_since.trim(), "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .and_then(|t| chrono::Local.from_local_datetime(&t).single())
        .map_or(i64::MIN, |t| t.timestamp_millis());
    let now = local(now_ms);
    let mut out = NativeSessions::default();
    for (key, session) in by_key {
        let created = session.first_active_ms.unwrap_or(0);
        if let (Some(now), Some(at)) = (now, session.last_active_ms.and_then(local)) {
            if at.date_naive() == now.date_naive() {
                out.today.insert(key.clone(), session.clone());
            }
            if at.year() == now.year() && at.month() == now.month() {
                out.month.insert(key.clone(), session.clone());
            }
        }
        if created >= since {
            out.all_time.insert(key, session);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prompt_timestamps() {
        assert_eq!(
            parse_prompt_time("Monday, Nov 30, 2026, 11:32 AM (UTC+8)").as_deref(),
            Some("2026-11-30T03:32:00.000Z")
        );
        assert_eq!(
            parse_prompt_time("Friday, Dec 4, 2026, 1:05 PM (UTC)").as_deref(),
            Some("2026-12-04T13:05:00.000Z")
        );
        assert_eq!(parse_prompt_time("nope"), None);
    }

    #[test]
    fn lists_chats_as_grok_rows_and_reads_their_transcript() {
        let home = std::env::temp_dir().join(format!("tm-cursor-chats-{}", std::process::id()));
        let dir = home.join(".cursor/chats/abc/0d1c5d72-99bf-4e36-b430-5a4070f03709");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            r#"{"schemaVersion":1,"createdAtMs":1796009451365,"hasConversation":true,"title":"Masking","updatedAtMs":1796010091718,"cwd":"/w/proj"}"#,
        )
        .unwrap();
        let conn = Connection::open(dir.join("store.db")).unwrap();
        conn.execute_batch("CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB); CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);")
            .unwrap();
        let agent: String = br#"{"name":"Masking","lastUsedModel":"default","createdAt":1796009451365}"#
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        conn.execute("INSERT INTO meta VALUES ('0', ?1)", [&agent]).unwrap();
        for (id, data) in [
            ("a", r#"{"role":"system","content":"sys"}"#),
            ("b", r#"{"role":"user","content":"<user_info>ctx</user_info>"}"#),
            (
                "c",
                r#"{"role":"user","content":[{"type":"text","text":"<timestamp>Monday, Nov 30, 2026, 11:32 AM (UTC+8)</timestamp>\n<user_query>\nfix it\n</user_query>"}]}"#,
            ),
            (
                "d",
                r#"{"role":"assistant","content":[{"type":"tool-call","toolName":"Shell"},{"type":"text","text":"ok"}]}"#,
            ),
        ] {
            conn.execute("INSERT INTO blobs VALUES (?1, ?2)", rusqlite::params![id, data.as_bytes()]).unwrap();
        }
        drop(conn);
        let natives = read_native_sessions(&home, "", 1796010091718);
        let s = &natives.all_time["grok:0d1c5d72-99bf-4e36-b430-5a4070f03709"];
        assert_eq!((s.client.as_str(), s.title.as_str(), s.project_label.as_str()), ("grok", "Masking", "proj"));
        assert_eq!(s.message_count, 1);
        assert!(s.meta.native_row && s.meta.token_data_unavailable && s.meta.detail_available);
        assert_eq!(s.meta.latest_model.as_deref(), Some("default"));
        let events = read_session_events(&home, "grok:0d1c5d72-99bf-4e36-b430-5a4070f03709").unwrap();
        assert_eq!(
            events,
            vec![
                ChatEvent::Prompt { timestamp: "2026-11-30T03:32:00.000Z".into(), text: "fix it".into() },
                ChatEvent::Reply { tools: vec!["Shell".into()] },
            ]
        );
        std::fs::remove_dir_all(&home).ok();
    }
}
