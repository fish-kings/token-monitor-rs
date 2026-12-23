//! Antigravity (`providers/antigravity/sessionMetadata.js`, `cliContext.js`,
//! `sessionDetail.js`; the retained-turn projection of `collector.js:741`
//! `projectRetainedAntigravityTurns`).
//!
//! Metadata is catalog-only (`catalogOnly`): `conversation_summaries.db`
//! titles (title, preview or agent name), workspace URIs, parent
//! conversations and the run status as the turn boundary, the CLI status
//! line's context reading, and T3 Code's thread title when T3 owns the
//! conversation. A recent turn also moves the session's last use to its
//! last user input, which reaches the Month / All Time rows the Today scan
//! no longer lists (the retained-turn projection).
//!
//! Session Details decode the conversation's own SQLite (`steps` +
//! `gen_metadata` protobuf records).

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::OptionalExtension;

use super::common::{
    CONTEXT_READ_WINDOW_MS, clean_title_cut, db_stamp, env_nonempty, iso_ms, normalize_context, open_ro, row_f64,
    row_text, table_columns,
};
use super::{Ctx, Due, ResolvedMeta};

/// `antigravityCliDataDir`
fn cli_data_dir(home: &Path) -> PathBuf {
    env_nonempty("GEMINI_CLI_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".gemini"))
        .join("antigravity-cli/conversations")
}

/// `discoverAntigravityAcpPaths` (direct and T3 profile layouts).
fn acp_dirs(home: &Path, t3_home: &Path) -> Vec<PathBuf> {
    let gemini = env_nonempty("GEMINI_CLI_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".gemini"));
    let mut out = Vec::new();
    let direct = gemini.join("antigravity-acp/conversations");
    if direct.is_dir() {
        out.push(direct);
    }
    let root = t3_home.join("userdata/providers/antigravity");
    let mut profiles: Vec<PathBuf> =
        std::fs::read_dir(&root).into_iter().flatten().flatten().map(|e| e.path()).collect();
    profiles.sort();
    for p in profiles {
        let dir = p.join("antigravity-acp/conversations");
        if dir.is_dir() {
            out.push(dir);
        }
    }
    out
}

/// `antigravityConversationSummaryCandidates`
pub fn summary_candidates(home: &Path, t3_home: &Path) -> Vec<PathBuf> {
    let mut c = Vec::new();
    for key in ["ANTIGRAVITY_HOME", "ANTIGRAVITY_DATA_DIR"] {
        if let Some(dir) = env_nonempty(key) {
            c.push(PathBuf::from(dir).join("conversation_summaries.db"));
        }
    }
    for name in ["antigravity", "antigravity-ide", "antigravity-backup"] {
        c.push(home.join(".gemini").join(name).join("conversation_summaries.db"));
    }
    if let Some(parent) = cli_data_dir(home).parent() {
        c.push(parent.join("conversation_summaries.db"));
    }
    for dir in acp_dirs(home, t3_home) {
        if let Some(parent) = dir.parent() {
            c.push(parent.join("conversation_summaries.db"));
        }
    }
    let mut seen = HashSet::new();
    c.retain(|p| seen.insert(p.clone()));
    c
}

/// `projectFromWorkspaceUris`: the first `file:` URI's path.
fn project_from_uris(raw: &str) -> String {
    let Ok(uris) = serde_json::from_str::<Vec<serde_json::Value>>(raw) else { return String::new() };
    for uri in uris.iter().filter_map(|u| u.as_str()) {
        if let Some(rest) = uri.trim().strip_prefix("file://") {
            let path = percent_decode(rest);
            let path = if cfg!(windows) { path.trim_start_matches('/').to_string() } else { path };
            if !path.is_empty() {
                return path;
            }
        }
    }
    String::new()
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `readTurn`: running, or a fully idle run with a known last input.
fn read_turn(status: &str, not_fully_idle: Option<f64>, input_time: &str) -> Option<(bool, i64)> {
    let input = iso_ms(input_time).unwrap_or(0);
    match status {
        "CASCADE_RUN_STATUS_RUNNING" => Some((false, input)),
        "CASCADE_RUN_STATUS_IDLE" if not_fully_idle == Some(0.0) && input > 0 => Some((true, input)),
        _ => None,
    }
}

#[derive(Debug, Clone, Default)]
struct Summary {
    title: String,
    workspace_uris: String,
    parent: String,
    status: String,
    not_fully_idle: Option<f64>,
    input_time: String,
}

/// `readSummaries`
fn read_summaries(db: &Path, ids: &[&String]) -> Option<(HashMap<String, Summary>, HashSet<String>)> {
    let conn = open_ro(db)?;
    let columns = table_columns(&conn, "conversation_summaries");
    if columns.is_empty() {
        return None;
    }
    let optional: Vec<&str> =
        ["parent_conversation_id", "agent_name", "status", "not_fully_idle", "last_user_input_time"]
            .into_iter()
            .filter(|c| columns.contains(*c))
            .collect();
    let mut select = vec!["title", "preview", "workspace_uris"];
    select.extend(&optional);
    let sql = format!("SELECT {} FROM conversation_summaries WHERE conversation_id = ?", select.join(", "));
    let mut stmt = conn.prepare(&sql).ok()?;
    let mut rows = HashMap::new();
    let mut misses = HashSet::new();
    for id in ids {
        let row = stmt
            .query_row([id.as_str()], |r| {
                let mut values: HashMap<&str, (String, Option<f64>)> = HashMap::new();
                for (i, name) in select.iter().enumerate() {
                    values.insert(name, (row_text(r, i), row_f64(r, i)));
                }
                Ok(values)
            })
            .optional();
        match row {
            Ok(Some(v)) => {
                let t = |k: &str| v.get(k).map(|x| x.0.clone()).unwrap_or_default();
                let title = [t("title"), t("preview"), t("agent_name")]
                    .iter()
                    .map(|s| clean_title_cut(s))
                    .find(|s| !s.is_empty())
                    .unwrap_or_default();
                rows.insert(
                    (*id).clone(),
                    Summary {
                        title,
                        workspace_uris: t("workspace_uris"),
                        parent: t("parent_conversation_id").trim().to_string(),
                        status: t("status"),
                        not_fully_idle: v.get("not_fully_idle").and_then(|x| x.1),
                        input_time: t("last_user_input_time"),
                    },
                );
            }
            Ok(None) => {
                misses.insert((*id).clone());
            }
            Err(_) => {}
        }
    }
    Some((rows, misses))
}

/// `readRecentTurns`: runs active or finished within the running window
/// (the backup store never answers turns).
fn read_recent_turns(candidates: &[PathBuf], now_ms: i64) -> HashMap<String, (bool, i64)> {
    let since = now_ms - tm_core::session_live::RUNNING_WINDOW_MS;
    let since_iso = chrono::DateTime::from_timestamp_millis(since).map(|d| d.to_rfc3339()).unwrap_or_default();
    let mut turns: HashMap<String, (bool, i64)> = HashMap::new();
    for db in candidates {
        if db.parent().and_then(Path::file_name).is_some_and(|n| n == "antigravity-backup") {
            continue;
        }
        let Some(conn) = open_ro(db) else { continue };
        let Ok(mut stmt) = conn.prepare(
            "SELECT conversation_id, status, not_fully_idle, last_user_input_time, last_modified_time
             FROM conversation_summaries
             WHERE status = 'CASCADE_RUN_STATUS_RUNNING'
               OR julianday(last_user_input_time) >= julianday(?1)
               OR (status = 'CASCADE_RUN_STATUS_IDLE' AND not_fully_idle = 0 AND julianday(last_modified_time) >= julianday(?1))",
        ) else {
            continue;
        };
        let Ok(rows) = stmt.query_map([&since_iso], |r| {
            Ok((row_text(r, 0), row_text(r, 1), row_f64(r, 2), row_text(r, 3), row_text(r, 4)))
        }) else {
            continue;
        };
        for (id, status, idle, input, modified) in rows.flatten() {
            let Some(turn) = read_turn(&status, idle, &input) else { continue };
            if (!turn.0 || turn.1 >= since || iso_ms(&modified).unwrap_or(0) >= since)
                && turns.get(&id).is_none_or(|t| turn.1 > t.1)
            {
                turns.insert(id, turn);
            }
        }
    }
    turns
}

/// `readCliContext`: status-line readings from the last 30 minutes.
fn read_cli_context(home: &Path, ids: &[&String], now_ms: i64) -> HashMap<String, (u64, u64)> {
    let mut out = HashMap::new();
    let Some(file) = cli_data_dir(home).parent().map(|p| p.join("token-monitor-context.sqlite")) else { return out };
    let Some(conn) = open_ro(&file) else { return out };
    let ids_json = serde_json::to_string(ids).unwrap_or_default();
    let Ok(mut stmt) = conn.prepare(
        "SELECT session_id, used, capacity FROM context_readings WHERE session_id IN (SELECT value FROM json_each(?)) AND observed_at >= ?",
    ) else {
        return out;
    };
    if let Ok(rows) = stmt.query_map(rusqlite::params![ids_json, now_ms - CONTEXT_READ_WINDOW_MS], |r| {
        Ok((row_text(r, 0), row_f64(r, 1).unwrap_or(0.0), row_f64(r, 2).unwrap_or(0.0)))
    }) {
        for (id, used, cap) in rows.flatten() {
            out.insert(id, normalize_context(used, cap).unwrap_or((0, 0)));
        }
    }
    out
}

/// Antigravity sessions (catalog only).
pub fn resolve(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    type DbCache = (String, HashMap<String, Summary>, HashSet<String>);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, DbCache>>> = OnceLock::new();
    let candidates = summary_candidates(ctx.home, &ctx.roots.t3_home);
    let ids: Vec<&String> = sessions.iter().map(|(_, id, _)| id).collect();
    let mut best: HashMap<String, (u8, Summary, bool)> = HashMap::new();
    for db in &candidates {
        let stamp = db_stamp(db);
        if stamp.is_empty() {
            continue;
        }
        let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(db.clone()).or_default();
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new(), HashSet::new());
        }
        let wanted: Vec<&String> =
            ids.iter().copied().filter(|id| !entry.1.contains_key(*id) && !entry.2.contains(*id)).collect();
        if !wanted.is_empty()
            && let Some((rows, misses)) = read_summaries(db, &wanted)
        {
            entry.1.extend(rows);
            entry.2.extend(misses);
        }
        let turns_ok = db.parent().and_then(Path::file_name).is_none_or(|n| n != "antigravity-backup");
        for id in &ids {
            let Some(row) = entry.1.get(*id) else { continue };
            let priority = 2 + if row.title.is_empty() { 0 } else { 4 };
            if best.get(*id).is_some_and(|(p, _, _)| *p >= priority) {
                continue;
            }
            best.insert((*id).clone(), (priority, row.clone(), turns_ok));
        }
    }
    let turns = read_recent_turns(&candidates, ctx.now_ms);
    let cli = read_cli_context(ctx.home, &ids, ctx.now_ms);
    let id_set: HashSet<String> = ids.iter().map(|s| (*s).clone()).collect();
    let t3 = super::t3::read_t3_relations(ctx.roots, &id_set, true);
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let mut meta = ResolvedMeta { catalog_only: true, ..Default::default() };
        let mut any = false;
        if let Some((_, row, turns_ok)) = best.get(id) {
            any = true;
            meta.title = row.title.clone();
            meta.project_path = project_from_uris(&row.workspace_uris);
            if !row.parent.is_empty() && row.parent != *id {
                meta.parent_session_id = row.parent.clone();
            }
            if *turns_ok && let Some((ended, _)) = read_turn(&row.status, row.not_fully_idle, &row.input_time) {
                meta.turn_ended = Some(ended);
            }
        }
        // The retained-turn projection: a recent run's boundary and input time.
        if let Some((ended, input)) = turns.get(id) {
            any = true;
            meta.turn_ended = Some(*ended);
            if *input > 0 {
                meta.last_used_ms = Some(*input);
            }
        }
        if let Some(fact) = t3.get(&format!("antigravity:{id}")) {
            if let Some(title) = fact.title.as_ref().filter(|t| !t.is_empty()) {
                meta.title.clone_from(title);
                any = true;
            }
            if let Some(context) = fact.context {
                meta.context = Some(context);
                any = true;
            }
        }
        if let Some(context) = cli.get(id) {
            meta.context = Some(*context);
            any = true;
        }
        if any {
            out.insert(key.clone(), meta);
        }
    }
    out
}

// ------------------------------------------------------------------ detail

const MAX_RECORD_BYTES: i64 = 16 * 1024 * 1024;
const MAX_TEXT_LENGTH: usize = 8192;

/// A decoded protobuf field.
#[derive(Debug, Clone)]
enum Field {
    Int(u64),
    Bytes(Vec<u8>),
}

fn read_varint(bytes: &[u8], mut at: usize) -> Option<(u64, usize)> {
    let mut value: u64 = 0;
    let mut shift = 0u32;
    while at < bytes.len() && shift <= 63 {
        let byte = bytes[at];
        at += 1;
        if shift == 63 && byte > 1 {
            return None;
        }
        value |= u64::from(byte & 127) << shift;
        if byte < 128 {
            return Some((value, at));
        }
        shift += 7;
    }
    None
}

/// `protoFields`: the first value of each field number (empty on a
/// malformed message).
fn proto_fields(bytes: Option<&[u8]>) -> HashMap<u64, Field> {
    let mut fields = HashMap::new();
    let Some(bytes) = bytes else { return fields };
    let mut at = 0;
    while at < bytes.len() {
        let Some((tag, next)) = read_varint(bytes, at) else { return HashMap::new() };
        at = next;
        let number = tag / 8;
        if !(1..=0x1fff_ffff).contains(&number) {
            return HashMap::new();
        }
        match tag % 8 {
            0 => {
                let Some((v, next)) = read_varint(bytes, at) else { return HashMap::new() };
                at = next;
                fields.entry(number).or_insert(Field::Int(v));
            }
            2 => {
                let Some((len, next)) = read_varint(bytes, at) else { return HashMap::new() };
                at = next;
                let len = len as usize;
                if len > bytes.len() - at {
                    return HashMap::new();
                }
                fields.entry(number).or_insert_with(|| Field::Bytes(bytes[at..at + len].to_vec()));
                at += len;
            }
            1 => at += 8,
            5 => at += 4,
            _ => return HashMap::new(),
        }
    }
    if at == bytes.len() { fields } else { HashMap::new() }
}

fn msg(fields: &HashMap<u64, Field>, n: u64) -> HashMap<u64, Field> {
    match fields.get(&n) {
        Some(Field::Bytes(b)) => proto_fields(Some(b)),
        _ => HashMap::new(),
    }
}

fn text(fields: &HashMap<u64, Field>, n: u64) -> String {
    match fields.get(&n) {
        Some(Field::Bytes(b)) => String::from_utf8_lossy(b).trim().to_string(),
        _ => String::new(),
    }
}

fn int(fields: &HashMap<u64, Field>, n: u64) -> Option<u64> {
    match fields.get(&n) {
        Some(Field::Int(v)) if *v <= (1u64 << 53) => Some(*v),
        _ => None,
    }
}

fn iso_timestamp(ts: &HashMap<u64, Field>) -> String {
    let Some(seconds) = int(ts, 1).filter(|s| *s > 0) else { return String::new() };
    let nanos = int(ts, 2).unwrap_or(0);
    if nanos >= 1_000_000_000 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(seconds as i64 * 1000 + (nanos / 1_000_000) as i64)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// `[input, output, cacheRead, cacheWrite, reasoning]`.
pub type Tok = [u64; 5];

#[derive(Debug, Clone)]
struct Generation {
    response_id: String,
    step: Option<u64>,
    timestamp: String,
    tokens: Tok,
}

fn parse_generation(bytes: &[u8]) -> Option<Generation> {
    let root = proto_fields(Some(bytes));
    let model = msg(&root, 1);
    let usage = msg(&model, 4);
    let input = int(&usage, 2).unwrap_or(0);
    let reasoning = int(&usage, 9).unwrap_or(0);
    let output = int(&usage, 3).unwrap_or(0).max(int(&usage, 10).unwrap_or(0) + reasoning);
    let cache_write = int(&usage, 4).unwrap_or(0);
    let cache_read = int(&usage, 5).unwrap_or(0);
    if input + output + cache_read + cache_write == 0 {
        return None;
    }
    let step = match root.get(&2) {
        Some(Field::Int(v)) => Some(*v),
        Some(Field::Bytes(b)) => read_varint(b, 0).map(|(v, _)| v),
        None => None,
    };
    Some(Generation {
        response_id: text(&usage, 11),
        step,
        timestamp: iso_timestamp(&msg(&msg(&model, 9), 4)),
        tokens: [input, output, cache_read, cache_write, reasoning],
    })
}

fn user_prompt(payload: &HashMap<u64, Field>) -> String {
    static RE: OnceLock<(regex::Regex, regex::Regex)> = OnceLock::new();
    let (wrap, t3) = RE.get_or_init(|| {
        (
            regex::Regex::new(r"(?is)(?:^|\r?\n)<USER_REQUEST>\s*(.*)</USER_REQUEST>(?:\s|$)").expect("regex"),
            regex::Regex::new(r#"(?i)^\[t3 [^\r\n\]]*\btask "[^"\r\n]+"[^\r\n\]]*\]\r?\n\s*"#).expect("regex"),
        )
    });
    let input = msg(payload, 19);
    let content = Some(text(&msg(&input, 3), 1)).filter(|s| !s.is_empty()).unwrap_or_else(|| text(&input, 2));
    match wrap.captures(&content) {
        Some(c) => t3.replace(&c[1], "").trim().to_string(),
        None => content,
    }
}

fn preview(value: &str) -> String {
    if value.chars().count() > MAX_TEXT_LENGTH {
        format!("{}…", value.chars().take(MAX_TEXT_LENGTH).collect::<String>())
    } else {
        value.to_string()
    }
}

/// One decoded Antigravity event.
#[derive(Debug, Clone, PartialEq)]
pub enum AgEvent {
    Prompt { timestamp: String, text: String },
    Turn { timestamp: String, reply_text: String, usage_only: bool, tokens: Tok, tokens_available: bool },
}

/// `resolveConversationDb`: `<uuid>.db` in the conversation roots.
fn conversation_db(home: &Path, t3_home: &Path, id: &str) -> Option<PathBuf> {
    let uuid = regex::Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").expect("regex");
    if !uuid.is_match(id) {
        return None;
    }
    let name = format!("{id}.db");
    let mut roots = vec![cli_data_dir(home)];
    for r in ["antigravity", "antigravity-ide", "antigravity-backup"] {
        roots.push(home.join(".gemini").join(r).join("conversations"));
    }
    roots.extend(acp_dirs(home, t3_home));
    roots.into_iter().map(|r| r.join(&name)).find(|p| p.is_file())
}

/// `readAntigravitySessionEvents`: `Err` carries `read-failed` /
/// `line-too-large`; `Ok(None)` is not found.
pub fn read_session_events(home: &Path, t3_home: &Path, id: &str) -> Result<Option<Vec<AgEvent>>, &'static str> {
    let Some(file) = conversation_db(home, t3_home, id) else { return Ok(None) };
    let conn = open_ro(&file).ok_or("read-failed")?;
    let tables: HashSet<String> = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type = 'table' AND name IN ('steps', 'gen_metadata', 'trajectory_metadata_blob')")
        .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()))
        .map_err(|_| "read-failed")?;
    if !tables.contains("steps") {
        return Ok(None);
    }
    let trajectory: Option<Vec<u8>> = if tables.contains("trajectory_metadata_blob") {
        conn.query_row(
            "SELECT data FROM trajectory_metadata_blob WHERE length(data) <= ? LIMIT 1",
            [MAX_RECORD_BYTES],
            |r| r.get(0),
        )
        .optional()
        .ok()
        .flatten()
    } else {
        None
    };
    let session_ts = Some(iso_timestamp(&msg(&proto_fields(trajectory.as_deref()), 2)))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            super::common::mtime_ms(&file)
                .and_then(chrono::DateTime::from_timestamp_millis)
                .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default()
        });
    let mut gens: Vec<Generation> = Vec::new();
    let mut by_index: HashMap<i64, usize> = HashMap::new();
    let mut by_response: HashMap<String, usize> = HashMap::new();
    let mut by_step: HashMap<u64, Option<usize>> = HashMap::new();
    if tables.contains("gen_metadata")
        && let Ok(mut stmt) = conn.prepare("SELECT idx, data FROM gen_metadata WHERE length(data) <= ? ORDER BY idx")
        && let Ok(rows) = stmt.query_map([MAX_RECORD_BYTES], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Vec<u8>>(1)?)))
    {
        for (idx, data) in rows.flatten() {
            let Some(g) = parse_generation(&data) else { continue };
            let canonical = match by_response.get(&g.response_id).filter(|_| !g.response_id.is_empty()) {
                Some(i) => *i,
                None => {
                    gens.push(g.clone());
                    let i = gens.len() - 1;
                    if !g.response_id.is_empty() {
                        by_response.insert(g.response_id.clone(), i);
                    }
                    i
                }
            };
            by_index.insert(idx, canonical);
            if let Some(step) = g.step {
                let prior = by_step.get(&step).copied();
                by_step.insert(
                    step,
                    match prior {
                        None => Some(canonical),
                        Some(Some(p)) if p == canonical => Some(canonical),
                        _ => None,
                    },
                );
            }
        }
    }
    let has_metadata = table_columns(&conn, "steps").iter().any(|c| c.eq_ignore_ascii_case("metadata"));
    let meta_col = if has_metadata { "metadata" } else { "NULL" };
    let sql = format!(
        "SELECT idx, step_type, CASE WHEN length({meta_col}) <= ?1 THEN {meta_col} END,
                CASE WHEN length(step_payload) <= ?1 THEN step_payload END,
                length(step_payload) > ?1 OR length({meta_col}) > ?1
         FROM steps WHERE step_type IN (14, 15) ORDER BY idx"
    );
    let mut stmt = conn.prepare(&sql).map_err(|_| "read-failed")?;
    let rows: Vec<(i64, i64, Option<Vec<u8>>, Option<Vec<u8>>, bool)> = stmt
        .query_map([MAX_RECORD_BYTES], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2).ok(), r.get(3).ok(), r.get::<_, Option<bool>>(4)?.unwrap_or(false)))
        })
        .map_err(|_| "read-failed")?
        .flatten()
        .collect();
    let mut events: Vec<AgEvent> = Vec::new();
    let mut assigned: HashMap<usize, usize> = HashMap::new();
    for (idx, kind, metadata, payload, oversized) in rows {
        if oversized {
            return Err("line-too-large");
        }
        let payload = proto_fields(payload.as_deref());
        let metadata = match metadata {
            Some(m) => proto_fields(Some(&m)),
            None => msg(&payload, 5),
        };
        let timestamp = iso_timestamp(&msg(&metadata, 1));
        if kind == 14 {
            let prompt = user_prompt(&payload);
            if !prompt.is_empty() {
                events.push(AgEvent::Prompt { timestamp, text: preview(&prompt) });
            }
            continue;
        }
        let response = msg(&payload, 20);
        let reply = Some(text(&response, 8)).filter(|s| !s.is_empty()).unwrap_or_else(|| text(&response, 1));
        let response_id = text(&msg(&metadata, 9), 11);
        let gen_index = int(&msg(&metadata, 20), 3).map(|v| v as i64);
        let indexed = gen_index.and_then(|i| by_index.get(&i).copied());
        let linked = by_step.get(&(idx as u64)).copied().flatten();
        let matched = by_response.get(&response_id).filter(|_| !response_id.is_empty()).copied().or_else(|| {
            [linked, indexed].into_iter().flatten().find(|c| response_id.is_empty() || gens[*c].response_id.is_empty())
        });
        let previous = matched.and_then(|m| assigned.get(&m).copied());
        let takes = matched.is_some()
            && match previous {
                None => true,
                Some(p) => {
                    !reply.is_empty() && matches!(&events[p], AgEvent::Turn { reply_text, .. } if reply_text.is_empty())
                }
            };
        if reply.is_empty() && !takes {
            continue;
        }
        let (ts, tokens) = match matched.filter(|_| takes) {
            Some(m) => (
                Some(gens[m].timestamp.clone())
                    .filter(|s| !s.is_empty())
                    .or(Some(timestamp.clone()).filter(|s| !s.is_empty()))
                    .unwrap_or_else(|| session_ts.clone()),
                gens[m].tokens,
            ),
            None => (timestamp, [0; 5]),
        };
        if takes {
            if let Some(p) = previous
                && let AgEvent::Turn { tokens_available, .. } = &mut events[p]
            {
                *tokens_available = false;
            }
            assigned.insert(matched.expect("takes"), events.len());
        }
        events.push(AgEvent::Turn {
            timestamp: ts,
            reply_text: preview(&reply),
            usage_only: reply.is_empty(),
            tokens,
            tokens_available: takes,
        });
    }
    events.retain(|e| match e {
        AgEvent::Prompt { .. } => true,
        AgEvent::Turn { reply_text, tokens_available, .. } => !reply_text.is_empty() || *tokens_available,
    });
    Ok(Some(events))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn varint(mut v: u64, out: &mut Vec<u8>) {
        loop {
            let b = (v & 127) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                break;
            }
            out.push(b | 128);
        }
    }
    fn field_int(n: u64, v: u64, out: &mut Vec<u8>) {
        varint(n * 8, out);
        varint(v, out);
    }
    fn field_bytes(n: u64, b: &[u8], out: &mut Vec<u8>) {
        varint(n * 8 + 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }

    #[test]
    fn protobuf_generation_and_turns() {
        let mut usage = Vec::new();
        field_int(2, 100, &mut usage);
        field_int(3, 20, &mut usage);
        field_int(5, 50, &mut usage);
        let mut model = Vec::new();
        field_bytes(4, &usage, &mut model);
        let mut root = Vec::new();
        field_bytes(1, &model, &mut root);
        field_int(2, 7, &mut root);
        let g = parse_generation(&root).unwrap();
        assert_eq!(g.tokens, [100, 20, 50, 0, 0]);
        assert_eq!(g.step, Some(7));
        assert_eq!(read_turn("CASCADE_RUN_STATUS_RUNNING", None, ""), Some((false, 0)));
        assert_eq!(read_turn("CASCADE_RUN_STATUS_IDLE", Some(0.0), "2026-01-01 00:00:00").map(|t| t.0), Some(true));
        assert_eq!(
            project_from_uris(r#"["file:///Users/me/My%20App"]"#),
            if cfg!(windows) { "Users/me/My App" } else { "/Users/me/My App" }
        );
    }
}
