//! OpenCode (`providers/opencode/session.js`, `goLimits.js`
//! `discoverDbPaths`): session metadata (title, directory, bounds and the
//! last message's turn boundary) and the Session Details events, from the
//! current (`session_v2` / `session_message`) and legacy (`session` /
//! `message` / `part`) schemas, including migrated legacy usage
//! (`readMigratedUsage`).
//!
//! A session the task tool started names the session it works for in
//! `parent_id`; the scan does not report it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::Connection;
use serde_json::Value;

use super::common::{db_stamp, env_nonempty, open_ro, row_f64, row_text, table_columns};
use super::{Ctx, Due, ResolvedMeta};

/// `discoverDbPaths`: `OPENCODE_DB`, else `opencode.db` / `opencode-<channel>.db`.
pub fn db_paths(home: &Path) -> Vec<PathBuf> {
    if let Some(db) = env_nonempty("OPENCODE_DB")
        && Path::new(&db).is_file()
    {
        return vec![PathBuf::from(db)];
    }
    named_dbs(&data_dir(home, "opencode"), "opencode")
}

/// Kilo's CLI, a fork of OpenCode that keeps its tables.
pub fn kilo_db_paths(home: &Path) -> Vec<PathBuf> {
    named_dbs(&data_dir(home, "kilo"), "kilo")
}

/// MiMo Code, another fork: its own store, then the one it has under Orca.
pub fn mimo_db_paths(home: &Path) -> Vec<PathBuf> {
    let mut out = named_dbs(&data_dir(home, "mimocode"), "mimocode");
    out.extend(named_dbs(&home.join("Library/Application Support/orca/mimocode-hooks/shared/data"), "mimocode"));
    out
}

fn data_dir(home: &Path, app: &str) -> PathBuf {
    env_nonempty("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share")).join(app)
}

/// `<name>.db` and `<name>-<channel>.db`.
fn named_dbs(data: &Path, name: &str) -> Vec<PathBuf> {
    let re = regex::Regex::new(&format!(r"^{name}(?:-[A-Za-z0-9._-]+)?\.db$")).expect("regex");
    let mut names: Vec<String> = std::fs::read_dir(data)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| re.is_match(n))
        .collect();
    names.sort();
    names.into_iter().map(|n| data.join(n)).collect()
}

struct Shape {
    session_table: &'static str,
    message_table: &'static str,
    session_columns: HashSet<String>,
    message_columns: HashSet<String>,
    role: &'static str,
    content_in_row: bool,
    reads_messages: bool,
}

/// `openCodeShapes`
fn shapes(conn: &Connection) -> Vec<Shape> {
    let mut out = Vec::new();
    let v2 = table_columns(conn, "session_v2");
    let sm = table_columns(conn, "session_message");
    if v2.contains("id") {
        let reads = ["id", "session_id", "data", "type", "seq", "time_created"].iter().all(|c| sm.contains(*c));
        out.push(Shape {
            session_table: "session_v2",
            message_table: "session_message",
            session_columns: v2,
            message_columns: sm,
            role: "type",
            content_in_row: true,
            reads_messages: reads,
        });
    }
    let s = table_columns(conn, "session");
    let m = table_columns(conn, "message");
    if s.contains("id") {
        let reads = m.contains("session_id") && m.contains("data");
        out.push(Shape {
            session_table: "session",
            message_table: "message",
            session_columns: s,
            message_columns: m,
            role: "json_extract(data,'$.role')",
            content_in_row: false,
            reads_messages: reads,
        });
    }
    out
}

/// `createdMsExpr`
fn created_ms_expr(columns: &HashSet<String>) -> String {
    let json = "CASE WHEN json_valid(data) THEN CAST(json_extract(data,'$.time.created') AS INTEGER) END";
    format!(
        "CAST(COALESCE({json}, {}) AS INTEGER)",
        if columns.contains("time_created") { "time_created" } else { "NULL" }
    )
}

fn placeholders(n: usize) -> String {
    vec!["?"; n].join(",")
}

/// `readMessageActivity`: last message time and the newest boundary.
fn message_activity(conn: &Connection, shape: &Shape, ids: &[String]) -> (HashMap<String, f64>, HashMap<String, bool>) {
    let mut last = HashMap::new();
    let mut ended = HashMap::new();
    let c = &shape.message_columns;
    if !c.contains("session_id") || !c.contains("data") || (shape.content_in_row && !c.contains("type")) {
        return (last, ended);
    }
    let created = created_ms_expr(c);
    let ph = placeholders(ids.len());
    let filter = if shape.content_in_row {
        "AND type NOT IN ('model-switched', 'agent-switched', 'location-switched')"
    } else {
        ""
    };
    let sql = format!(
        "SELECT session_id, MAX({created}) FROM {} WHERE session_id IN ({ph}) {filter} GROUP BY session_id",
        shape.message_table
    );
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) =
            stmt.query_map(rusqlite::params_from_iter(ids.iter()), |r| Ok((row_text(r, 0), row_f64(r, 1))))
    {
        for (id, ms) in rows.flatten() {
            if let Some(ms) = ms {
                last.insert(id, ms);
            }
        }
    }
    let order_id = if c.contains("id") { "id" } else { "rowid" };
    let order = if shape.content_in_row && c.contains("seq") {
        "seq DESC".to_string()
    } else {
        format!("{created} DESC, {order_id} DESC")
    };
    let boundary = if shape.content_in_row {
        "AND (type IN ('user', 'assistant', 'idle') OR (type = 'compaction' AND json_extract(data,'$.status') = 'running'))"
    } else {
        ""
    };
    let sql = format!(
        "SELECT sessionId, role, finish FROM (
           SELECT session_id AS sessionId, {} AS role, json_extract(data,'$.finish') AS finish,
                  ROW_NUMBER() OVER (PARTITION BY session_id ORDER BY {order}) AS rank
           FROM {} WHERE session_id IN ({ph}) AND json_valid(data) {boundary}
         ) WHERE rank = 1",
        shape.role, shape.message_table
    );
    if let Ok(mut stmt) = conn.prepare(&sql)
        && let Ok(rows) = stmt
            .query_map(rusqlite::params_from_iter(ids.iter()), |r| Ok((row_text(r, 0), row_text(r, 1), row_text(r, 2))))
    {
        for (id, role, finish) in rows.flatten() {
            match role.as_str() {
                "assistant" if finish.is_empty() => {
                    if shape.content_in_row {
                        ended.insert(id, false);
                    }
                }
                "assistant" => {
                    ended.insert(id, finish != "tool-calls");
                }
                "user" => {
                    ended.insert(id, false);
                }
                "compaction" if shape.content_in_row => {
                    ended.insert(id, false);
                }
                "idle" => {
                    ended.insert(id, true);
                }
                _ => {}
            }
        }
    }
    (last, ended)
}

/// `readSessionMeta` result for one session.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenCodeMeta {
    pub title: String,
    pub directory: String,
    /// The session a subagent works for; empty for one the user started.
    pub parent_id: String,
    pub started_ms: Option<i64>,
    pub last_used_ms: Option<i64>,
    pub turn_ended: Option<bool>,
}

/// The parent of a subagent session. OpenCode leaves `parent_id` null in a
/// fork the user made and names its origin in `fork_session_id`; a parent
/// that is only that origin is not one either.
fn subagent_parent(id: &str, parent: &str, forked_from: &str) -> String {
    let parent = parent.trim();
    if parent == id || parent == forked_from.trim() { String::new() } else { parent.to_string() }
}

/// `readSessionMeta`, cached per database fingerprint.
pub fn read_session_meta(home: &Path, ids: &[String]) -> HashMap<String, OpenCodeMeta> {
    type DbCache = (String, HashMap<String, OpenCodeMeta>, HashSet<String>);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, DbCache>>> = OnceLock::new();
    let mut out: HashMap<String, OpenCodeMeta> = HashMap::new();
    for db in db_paths(home) {
        let remaining: Vec<String> = ids.iter().filter(|id| !out.contains_key(*id)).cloned().collect();
        if remaining.is_empty() {
            break;
        }
        let stamp = db_stamp(&db);
        let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
        let entry = guard.entry(db.clone()).or_default();
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new(), HashSet::new());
        }
        let mut query = Vec::new();
        for id in remaining {
            if let Some(m) = entry.1.get(&id) {
                out.insert(id, m.clone());
            } else if !entry.2.contains(&id) {
                query.push(id);
            }
        }
        if query.is_empty() {
            continue;
        }
        let Some(conn) = open_ro(&db) else { continue };
        let mut found: HashMap<String, OpenCodeMeta> = HashMap::new();
        for shape in shapes(&conn) {
            let missing: Vec<String> = query.iter().filter(|id| !found.contains_key(*id)).cloned().collect();
            if missing.is_empty() {
                break;
            }
            let c = &shape.session_columns;
            let title = if c.contains("title") { "COALESCE(title,'')" } else { "''" };
            let directory = if c.contains("directory") { "COALESCE(directory,'')" } else { "''" };
            let created = if c.contains("time_created") { "time_created" } else { "NULL" };
            let parent = if c.contains("parent_id") { "parent_id" } else { "NULL" };
            let fork = if c.contains("fork_session_id") { "fork_session_id" } else { "NULL" };
            let (last, ended) = message_activity(&conn, &shape, &missing);
            let sql = format!(
                "SELECT id, {title}, {directory}, {created}, {parent}, {fork} FROM {} WHERE id IN ({})",
                shape.session_table,
                placeholders(missing.len())
            );
            let Ok(mut stmt) = conn.prepare(&sql) else { continue };
            let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(missing.iter()), |r| {
                let id = row_text(r, 0);
                let parent = subagent_parent(&id, &row_text(r, 4), &row_text(r, 5));
                Ok((id, row_text(r, 1), row_text(r, 2), row_f64(r, 3), parent))
            }) else {
                continue;
            };
            for (id, title, dir, created, parent_id) in rows.flatten() {
                if found.contains_key(&id) {
                    continue;
                }
                let started = created.filter(|v| *v > 0.0).map(|v| v as i64);
                let last_used = last.get(&id).filter(|v| **v > 0.0).map(|v| *v as i64).or(started);
                found.insert(
                    id.clone(),
                    OpenCodeMeta {
                        title,
                        directory: dir,
                        parent_id,
                        started_ms: started,
                        last_used_ms: last_used,
                        turn_ended: ended.get(&id).copied(),
                    },
                );
            }
        }
        for id in &query {
            match found.get(id) {
                Some(m) => {
                    entry.1.insert(id.clone(), m.clone());
                }
                None => {
                    entry.2.insert(id.clone());
                }
            }
        }
        out.extend(found);
    }
    out
}

/// OpenCode sessions.
pub fn resolve(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let ids: Vec<String> = sessions.iter().map(|(_, id, _)| id.clone()).collect();
    let metas = read_session_meta(ctx.home, &ids);
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(m) = metas.get(id) else { continue };
        let meta = ResolvedMeta {
            title: m.title.trim().to_string(),
            project_path: m.directory.clone(),
            parent_session_id: m.parent_id.clone(),
            started_ms: m.started_ms,
            last_used_ms: m.last_used_ms.or(m.started_ms),
            turn_ended: m.turn_ended,
            ..Default::default()
        };
        if meta.started_ms.is_some()
            || meta.last_used_ms.is_some()
            || !meta.project_path.is_empty()
            || !meta.title.is_empty()
            || !meta.parent_session_id.is_empty()
        {
            out.insert(key.clone(), meta);
        }
    }
    out
}

/// The model of the last reply with usage. The agents that sum up and name
/// sessions are no replies, nor is, in the legacy tables, a subagent's to a
/// command that runs one.
pub(super) fn latest_model(conn: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    for shape in shapes(conn) {
        let c = &shape.message_columns;
        if !shape.reads_messages || !c.contains("id") || !c.contains("time_created") {
            continue;
        }
        let (table, newest) = (shape.message_table, if shape.content_in_row { "seq" } else { "time_created" });
        let subtask = if !shape.content_in_row && table_columns(conn, "part").contains("message_id") {
            "AND NOT EXISTS (SELECT 1 FROM part WHERE part.message_id = json_extract(message.data,'$.parentID')
                AND json_valid(part.data) AND json_extract(part.data,'$.type') = 'subtask')"
        } else {
            ""
        };
        // The newest rows come first by the index; reading stops at the first
        // that fits.
        let mut stmt = conn.prepare(&format!(
            "SELECT COALESCE(json_extract(data,'$.model.id'), json_extract(data,'$.modelID')), {USAGE_COLUMNS}
             FROM {table} WHERE session_id = ? AND json_valid(data) AND {} = 'assistant'
               AND COALESCE(json_extract(data,'$.agent'), '') NOT IN ('compaction', 'summary', 'title')
               AND json_extract(data,'$.summary') IS NOT 1 {subtask}
             ORDER BY {newest} DESC, id DESC",
            shape.role
        ))?;
        let mut rows = stmt.query([session])?;
        while let Some(row) = rows.next()? {
            let model = row_text(row, 0).trim().to_string();
            if !model.is_empty() && usage_of(row, 1).1.iter().any(|tokens| *tokens > 0) {
                return Ok(Some(model));
            }
        }
    }
    Ok(None)
}

// ------------------------------------------------------------------ events

/// One OpenCode transcript event (`buildEvents`).
#[derive(Debug, Clone, PartialEq)]
pub enum OpenCodeEvent {
    Prompt { timestamp_ms: i64, text: String },
    Turn { timestamp_ms: i64, kind: Option<String>, tokens: [u64; 5], tools: Vec<String>, cost: f64 },
}

const USAGE_COLUMNS: &str = "json_extract(data,'$.cost') AS cost,
    json_extract(data,'$.tokens.input') AS tInput,
    json_extract(data,'$.tokens.output') AS tOutput,
    json_extract(data,'$.tokens.reasoning') AS tReasoning,
    json_extract(data,'$.tokens.cache.read') AS tCacheRead,
    json_extract(data,'$.tokens.cache.write') AS tCacheWrite";

#[derive(Debug, Clone, Default)]
struct Message {
    id: String,
    created_ms: i64,
    role: String,
    kind: Option<String>,
    cost: f64,
    tokens: [u64; 5],
    tools: Vec<String>,
    text: Option<String>,
    parent_id: String,
}

fn n(v: Option<f64>) -> u64 {
    v.filter(|f| f.is_finite() && *f > 0.0).map_or(0, |f| f as u64)
}

fn usage_of(r: &rusqlite::Row<'_>, at: usize) -> (f64, [u64; 5]) {
    // input, output, reasoning, cacheRead, cacheWrite
    (
        row_f64(r, at).unwrap_or(0.0),
        [
            n(row_f64(r, at + 1)),
            n(row_f64(r, at + 2)),
            n(row_f64(r, at + 3)),
            n(row_f64(r, at + 4)),
            n(row_f64(r, at + 5)),
        ],
    )
}

fn tools_json(text: &str) -> Vec<String> {
    serde_json::from_str::<Vec<Value>>(text)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| v.as_str().map(String::from))
        .filter(|s| !s.is_empty())
        .collect()
}

/// `readMigratedUsage`: legacy assistant usage (summaries, subtasks) left
/// in `message` after a migration, anchored after its current message.
fn migrated_usage(conn: &Connection, session: &str) -> HashMap<Option<String>, Vec<Message>> {
    let mut supplements: HashMap<Option<String>, Vec<Message>> = HashMap::new();
    let columns = table_columns(conn, "message");
    if !["id", "session_id", "data", "time_created"].iter().all(|c| columns.contains(*c)) {
        return supplements;
    }
    let parts = table_columns(conn, "part");
    let current_id = "(SELECT current.id FROM session_message AS current WHERE current.session_id = message.session_id AND current.id = message.id)";
    let compaction_id = "(SELECT current.id FROM session_message AS current WHERE current.session_id = message.session_id AND current.type = 'compaction' AND current.id = json_extract(message.data,'$.parentID'))";
    let has_parts = ["message_id", "session_id", "data"].iter().all(|c| parts.contains(*c));
    let parent_has_part = |kind: &str| {
        if has_parts {
            format!(
                "EXISTS (SELECT 1 FROM message AS parent JOIN part ON part.message_id = parent.id AND part.session_id = parent.session_id
                  WHERE parent.session_id = message.session_id AND parent.id = json_extract(message.data,'$.parentID')
                    AND json_valid(parent.data) AND json_extract(parent.data,'$.role') = 'user'
                    AND json_valid(part.data) AND json_extract(part.data,'$.type') = '{kind}')"
            )
        } else {
            "0".into()
        }
    };
    let is_summary = format!(
        "(json_extract(data,'$.summary') = 1 AND ({compaction_id} IS NOT NULL OR {}))",
        parent_has_part("compaction")
    );
    let is_subtask = if has_parts {
        format!(
            "({} AND EXISTS (SELECT 1 FROM part AS owned WHERE owned.session_id = message.session_id AND owned.message_id = message.id AND json_valid(owned.data) AND json_extract(owned.data,'$.type') = 'tool' AND json_extract(owned.data,'$.tool') = 'task'))",
            parent_has_part("subtask")
        )
    } else {
        "0".into()
    };
    let tools = if has_parts {
        "(SELECT json_group_array(json_extract(owned.data,'$.tool')) FROM part AS owned WHERE owned.session_id = message.session_id AND owned.message_id = message.id AND json_valid(owned.data) AND json_extract(owned.data,'$.type') = 'tool')"
    } else {
        "'[]'"
    };
    let sql = format!(
        "SELECT id, time_created AS orderMs, json_extract(data,'$.parentID') AS parentId,
                {current_id} AS currentId, {compaction_id} AS compactionId,
                CASE WHEN {is_summary} THEN 'compaction-summary' END AS type,
                CASE WHEN {current_id} IS NULL THEN {tools} ELSE '[]' END AS toolsJson,
                {} AS createdMs, {USAGE_COLUMNS}
         FROM message
         WHERE session_id = ? AND json_valid(data)
           AND ({current_id} IS NOT NULL OR (json_extract(data,'$.role') = 'assistant' AND ({is_summary} OR {is_subtask})))",
        created_ms_expr(&columns)
    );
    let Ok(mut stmt) = conn.prepare(&sql) else { return supplements };
    let Ok(rows) = stmt.query_map([session], |r| {
        let (cost, tokens) = usage_of(r, 8);
        Ok((
            row_f64(r, 1).unwrap_or(0.0),
            row_text(r, 3),
            row_text(r, 4),
            Message {
                id: row_text(r, 0),
                parent_id: row_text(r, 2),
                kind: Some(row_text(r, 5)).filter(|s| !s.is_empty()),
                tools: tools_json(&row_text(r, 6)),
                created_ms: row_f64(r, 7).unwrap_or(0.0) as i64,
                role: "assistant".into(),
                cost,
                tokens,
                text: None,
            },
        ))
    }) else {
        return supplements;
    };
    let mut entries: Vec<(f64, String, String, Message)> = rows.flatten().collect();
    entries.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.3.id.cmp(&b.3.id)));
    let mut anchor: Option<String> = None;
    for (_, current, compaction, message) in entries {
        if !current.is_empty() {
            anchor = Some(current);
            continue;
        }
        let position = if message.kind.as_deref() == Some("compaction-summary") && !compaction.is_empty() {
            Some(compaction)
        } else {
            anchor.clone()
        };
        supplements.entry(position).or_default().push(message);
    }
    supplements
}

/// The tools a reply used, for the replies whose content is in `session_part`
/// (newer ones since version 2.6); empty without the table.
fn part_tools(conn: &Connection, session: &str) -> HashMap<String, Vec<String>> {
    let mut tools: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT message_id, json_extract(data,'$.name') FROM session_part
         WHERE session_id = ? AND type = 'tool' AND json_valid(data) ORDER BY message_id, ordinal",
    ) && let Ok(rows) = stmt.query_map([session], |r| Ok((row_text(r, 0), row_text(r, 1))))
    {
        for (message, tool) in rows.flatten().filter(|(_, tool)| !tool.is_empty()) {
            tools.entry(message).or_default().push(tool);
        }
    }
    tools
}

/// `readSessionEventsCurrent`, and the tools in `session_part`, which upstream
/// does not read.
fn events_current(conn: &Connection, session: &str) -> Option<Vec<Message>> {
    let supplements = migrated_usage(conn, session);
    let mut part_tools = part_tools(conn, session);
    let sql = format!(
        "SELECT id, CAST(COALESCE(json_extract(data,'$.time.created'), time_created) AS INTEGER) AS createdMs,
                type AS role, json_type(data) AS payloadType,
                CASE WHEN type = 'user' THEN json_extract(data,'$.text') END AS text,
                {USAGE_COLUMNS},
                (json_extract(data,'$.tokens') IS NOT NULL OR json_extract(data,'$.cost') IS NOT NULL) AS hasUsage,
                CASE WHEN type = 'assistant' THEN (
                  SELECT json_group_array(json_extract(item.value,'$.name'))
                  FROM json_each(CASE WHEN json_type(session_message.data,'$.content') = 'array'
                    THEN json_extract(session_message.data,'$.content') ELSE '[]' END) AS item
                  WHERE CASE WHEN item.type = 'object' THEN json_extract(item.value,'$.type') = 'tool' ELSE 0 END
                ) ELSE '[]' END AS toolsJson
         FROM session_message WHERE session_id = ? AND json_valid(data) ORDER BY seq ASC"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let rows: Vec<(Message, String, bool)> = stmt
        .query_map([session], |r| {
            let (cost, tokens) = usage_of(r, 5);
            Ok((
                Message {
                    id: row_text(r, 0),
                    created_ms: row_f64(r, 1).unwrap_or(0.0) as i64,
                    role: row_text(r, 2),
                    text: Some(row_text(r, 4)).filter(|s| !s.is_empty()),
                    cost,
                    tokens,
                    tools: tools_json(&row_text(r, 12)),
                    ..Default::default()
                },
                row_text(r, 3),
                row_f64(r, 11).unwrap_or(0.0) != 0.0,
            ))
        })
        .ok()?
        .flatten()
        .collect();
    if rows.is_empty() {
        return None;
    }
    let mut messages: Vec<Message> = supplements.get(&None).cloned().unwrap_or_default();
    for (mut row, payload, has_usage) in rows {
        if !matches!(payload.as_str(), "object" | "array") {
            continue;
        }
        // OpenCode, too, puts these before the content in the message itself.
        if let Some(tools) = part_tools.remove(&row.id).filter(|_| row.role == "assistant") {
            row.tools.splice(0..0, tools);
        }
        let id = row.id.clone();
        let role = row.role.clone();
        match role.as_str() {
            "user" | "assistant" => messages.push(row),
            "compaction" if has_usage => {
                messages.push(Message { role: "assistant".into(), kind: Some("compaction-summary".into()), ..row })
            }
            _ => {}
        }
        for s in supplements.get(&Some(id.clone())).into_iter().flatten() {
            if role == "compaction" && has_usage && s.kind.as_deref() == Some("compaction-summary") && s.parent_id == id
            {
                continue;
            }
            messages.push(s.clone());
        }
    }
    Some(messages)
}

/// `readSessionEventsLegacy`
fn events_legacy(conn: &Connection, session: &str) -> Option<Vec<Message>> {
    let sql = format!(
        "SELECT id, CAST(COALESCE(json_extract(data,'$.time.created'), time_created) AS INTEGER) AS createdMs,
                json_extract(data,'$.role') AS role, {USAGE_COLUMNS}
         FROM message WHERE session_id = ? AND json_valid(data) ORDER BY createdMs ASC, id ASC"
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let mut messages: Vec<Message> = stmt
        .query_map([session], |r| {
            let (cost, tokens) = usage_of(r, 3);
            Ok(Message {
                id: row_text(r, 0),
                created_ms: row_f64(r, 1).unwrap_or(0.0) as i64,
                role: row_text(r, 2),
                cost,
                tokens,
                ..Default::default()
            })
        })
        .ok()?
        .flatten()
        .collect();
    if messages.is_empty() {
        return None;
    }
    let mut texts: HashMap<String, Vec<String>> = HashMap::new();
    let mut tools: HashMap<String, Vec<String>> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(
        "SELECT message_id, json_extract(data,'$.type'), json_extract(data,'$.text'), json_extract(data,'$.tool')
         FROM part WHERE session_id = ? AND json_valid(data) ORDER BY time_created ASC, id ASC",
    ) && let Ok(rows) =
        stmt.query_map([session], |r| Ok((row_text(r, 0), row_text(r, 1), row_text(r, 2), row_text(r, 3))))
    {
        for (mid, kind, text, tool) in rows.flatten() {
            if kind == "text" && !text.is_empty() {
                texts.entry(mid).or_default().push(text);
            } else if kind == "tool" && !tool.is_empty() {
                tools.entry(mid).or_default().push(tool);
            }
        }
    }
    for m in &mut messages {
        if let Some(t) = texts.remove(&m.id) {
            m.text = Some(t.join(" "));
        }
        m.tools = tools.remove(&m.id).unwrap_or_default();
    }
    Some(messages)
}

/// `readSessionEvents`: `(found, events, reported session cost)`.
pub fn read_session_events(home: &Path, session: &str) -> (bool, Vec<OpenCodeEvent>, f64) {
    if session.is_empty() {
        return (false, Vec::new(), 0.0);
    }
    for db in db_paths(home) {
        let Some(conn) = open_ro(&db) else { continue };
        for shape in shapes(&conn) {
            if !shape.reads_messages {
                continue;
            }
            let messages =
                if shape.content_in_row { events_current(&conn, session) } else { events_legacy(&conn, session) };
            let Some(messages) = messages else { continue };
            let mut events = Vec::new();
            let mut cost = 0.0;
            for m in messages {
                match m.role.as_str() {
                    "user" => events.push(OpenCodeEvent::Prompt {
                        timestamp_ms: m.created_ms,
                        text: m.text.unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" "),
                    }),
                    "assistant" => {
                        cost += m.cost;
                        let mut seen = HashSet::new();
                        let tools = m.tools.into_iter().filter(|t| seen.insert(t.clone())).collect();
                        events.push(OpenCodeEvent::Turn {
                            timestamp_ms: m.created_ms,
                            kind: m.kind,
                            tokens: m.tokens,
                            tools,
                            cost: m.cost,
                        });
                    }
                    _ => {}
                }
            }
            return (true, events, cost);
        }
    }
    (false, Vec::new(), 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_schema_meta_and_events() {
        let home = std::env::temp_dir().join(format!("tm-oc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".local/share/opencode");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = rusqlite::Connection::open(dir.join("opencode.db")).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE session (id TEXT, title TEXT, directory TEXT, time_created INTEGER);
               CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               INSERT INTO session VALUES ('s1', 'Refactor', '/srv/x', 1000);
               INSERT INTO message VALUES ('m1', 's1', '{"role":"user","time":{"created":2000}}', 2000);
               INSERT INTO message VALUES ('m2', 's1', '{"role":"assistant","finish":"stop","cost":0.5,"tokens":{"input":10,"output":5,"cache":{"read":3}},"time":{"created":3000}}', 3000);
               INSERT INTO part VALUES ('p1', 'm1', 's1', '{"type":"text","text":"do it"}', 2000);
               INSERT INTO part VALUES ('p2', 'm2', 's1', '{"type":"tool","tool":"bash"}', 3000);"#,
        )
        .unwrap();
        drop(conn);
        // SAFETY of env: XDG_DATA_HOME may be set on the host; use the db explicitly.
        let metas = {
            let ids = vec!["s1".to_string()];
            let saved = std::env::var_os("XDG_DATA_HOME");
            if saved.is_some() {
                return;
            }
            read_session_meta(&home, &ids)
        };
        let m = &metas["s1"];
        assert_eq!(
            (m.title.as_str(), m.directory.as_str(), m.started_ms, m.last_used_ms, m.turn_ended),
            ("Refactor", "/srv/x", Some(1000), Some(3000), Some(true))
        );
        let (found, events, cost) = read_session_events(&home, "s1");
        assert!(found);
        assert_eq!(cost, 0.5);
        assert_eq!(events[0], OpenCodeEvent::Prompt { timestamp_ms: 2000, text: "do it".into() });
        assert!(
            matches!(&events[1], OpenCodeEvent::Turn { tokens, tools, .. } if tokens == &[10, 5, 0, 3, 0] && tools == &vec!["bash".to_string()])
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A home whose `opencode.db` holds `schema`; `None` when the host points
    /// OpenCode's data elsewhere.
    fn home_with(name: &str, schema: &str) -> Option<PathBuf> {
        if ["XDG_DATA_HOME", "OPENCODE_DB"].iter().any(|k| std::env::var_os(k).is_some()) {
            return None;
        }
        let home = std::env::temp_dir().join(format!("tm-oc-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".local/share/opencode");
        std::fs::create_dir_all(&dir).unwrap();
        rusqlite::Connection::open(dir.join("opencode.db")).unwrap().execute_batch(schema).unwrap();
        Some(home)
    }

    const MESSAGES: &str = "CREATE TABLE session_v2 (id TEXT, title TEXT);
        CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, data TEXT);
        INSERT INTO session_v2 VALUES ('s1', 'Refactor');";
    const PARTS: &str = "CREATE TABLE session_part (message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
        call_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);";

    /// A prompt and three replies of `s1`: the tools of `r1` are in its
    /// content, `r2` has none there, `r3` has some.
    fn replies() -> String {
        let reply = |id: &str, seq: i64, tools: &[&str]| {
            let content: Vec<String> =
                tools.iter().map(|name| format!(r#"{{"type":"tool","id":"c","name":"{name}"}}"#)).collect();
            format!(
                r#"INSERT INTO session_message VALUES ('{id}', 's1', 'assistant', {seq}, {seq}000,
                   '{{"finish":"stop","cost":0.25,"tokens":{{"input":10,"output":5,"reasoning":2,"cache":{{"read":3,"write":1}}}},"content":[{{"type":"text","text":"ok"}}{}{}]}}');"#,
                if content.is_empty() { "" } else { "," },
                content.join(",")
            )
        };
        [
            r#"INSERT INTO session_message VALUES ('u1', 's1', 'user', 1, 1000, '{"text":"do it"}');"#.to_string(),
            reply("r1", 2, &["bash", "read", "bash"]),
            reply("r2", 3, &[]),
            reply("r3", 4, &["edit", "read"]),
        ]
        .concat()
    }

    /// The tools of each reply, after checking that prompt, tokens and cost
    /// are those of [`replies`].
    fn tools_of_replies(home: &Path) -> Vec<Vec<String>> {
        let (found, events, cost) = read_session_events(home, "s1");
        assert_eq!((found, events.len(), cost), (true, 4, 0.75));
        assert_eq!(events[0], OpenCodeEvent::Prompt { timestamp_ms: 1000, text: "do it".into() });
        let turns = events.into_iter().skip(1).map(|event| match event {
            OpenCodeEvent::Turn { tokens, tools, cost, kind: None, .. } => {
                assert_eq!((tokens, cost), ([10, 5, 2, 3, 1], 0.25));
                tools
            }
            other => panic!("{other:?}"),
        });
        turns.collect()
    }

    #[test]
    fn replies_name_their_tools_without_a_table_of_parts() {
        let Some(home) = home_with("parts-none", &format!("{MESSAGES}{}", replies())) else { return };
        assert_eq!(tools_of_replies(&home), [vec!["bash", "read"], vec![], vec!["edit", "read"]]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn tools_in_the_table_of_parts_count_too() {
        let parts = r#"
            INSERT INTO session_part VALUES ('r2', 's1', 3, 'tool', 'c4', 0, 0, '{"type":"tool","name":"shell"}');
            INSERT INTO session_part VALUES ('r2', 's1', 2, 'tool', 'c3', 0, 0, '{"type":"tool","name":"grep"}');
            INSERT INTO session_part VALUES ('r2', 's1', 1, 'tool', 'c2', 0, 0, '{"type":"tool","name":"shell"}');
            INSERT INTO session_part VALUES ('r2', 's1', 0, 'text', NULL, 0, 0, '{"type":"text","text":"ok","name":"no"}');
            INSERT INTO session_part VALUES ('r2', 's1', 4, 'tool', 'c5', 0, 0, '{"type":"tool"}');
            INSERT INTO session_part VALUES ('r2', 's1', 5, 'tool', 'c6', 0, 0, '{"type":"tool","name":"cut');
            INSERT INTO session_part VALUES ('r3', 's1', 0, 'tool', 'c7', 0, 0, '{"type":"tool","name":"read"}');
            INSERT INTO session_part VALUES ('r3', 's1', 1, 'tool', 'c8', 0, 0, '{"type":"tool","name":"glob"}');
            INSERT INTO session_part VALUES ('u1', 's1', 0, 'tool', 'c9', 0, 0, '{"type":"tool","name":"no"}');
            INSERT INTO session_part VALUES ('gone', 's1', 0, 'tool', 'c0', 0, 0, '{"type":"tool","name":"no"}');
            INSERT INTO session_part VALUES ('r9', 's2', 0, 'tool', 'c0', 0, 0, '{"type":"tool","name":"no"}');"#;
        let Some(home) = home_with("parts", &format!("{MESSAGES}{PARTS}{}{parts}", replies())) else { return };
        assert_eq!(
            tools_of_replies(&home),
            [vec!["bash", "read"], vec!["shell", "grep"], vec!["read", "glob", "edit"]],
            "in their order, each once, with those in the reply itself last"
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    fn parents(home: &Path, ids: &[&str]) -> Vec<String> {
        let ids: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
        let metas = read_session_meta(home, &ids);
        ids.iter().map(|id| metas[id].parent_id.clone()).collect()
    }

    #[test]
    fn subagents_name_their_parent_in_the_current_schema() {
        let Some(home) = home_with(
            "parent-v2",
            r#"CREATE TABLE session_v2 (id TEXT, title TEXT, directory TEXT, time_created INTEGER, parent_id TEXT, fork_session_id TEXT);
               CREATE TABLE session (id TEXT, title TEXT, directory TEXT, time_created INTEGER, parent_id TEXT);
               INSERT INTO session_v2 VALUES ('root', 'Main', '/srv/x', 1000, NULL, NULL);
               INSERT INTO session_v2 VALUES ('kid', 'Explore', '/srv/x', 2000, 'root', NULL);
               INSERT INTO session_v2 VALUES ('grandkid', 'Search', '/srv/x', 3000, 'kid', NULL);
               INSERT INTO session_v2 VALUES ('fork', 'Main (fork #1)', '/srv/x', 4000, NULL, 'root');
               INSERT INTO session_v2 VALUES ('linked-fork', 'Main (fork #2)', '/srv/x', 5000, 'root', 'root');
               INSERT INTO session_v2 VALUES ('self', 'Loop', '/srv/x', 6000, 'self', NULL);
               INSERT INTO session_v2 VALUES ('blank', 'Blank', '/srv/x', 7000, ' ', '');
               INSERT INTO session VALUES ('old-kid', 'Not migrated', '/srv/x', 500, 'root');"#,
        ) else {
            return;
        };
        assert_eq!(
            parents(&home, &["root", "kid", "grandkid", "fork", "linked-fork", "self", "blank", "old-kid"]),
            ["", "root", "kid", "", "", "", "", "root"]
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn subagents_name_their_parent_in_the_legacy_schema() {
        let Some(home) = home_with(
            "parent-v1",
            r#"CREATE TABLE session (id TEXT, title TEXT, directory TEXT, time_created INTEGER, parent_id TEXT);
               INSERT INTO session VALUES ('root', 'Main', '/srv/x', 1000, NULL);
               INSERT INTO session VALUES ('kid', 'Explore', '/srv/x', 2000, 'root');
               INSERT INTO session VALUES ('self', 'Loop', '/srv/x', 3000, 'self');"#,
        ) else {
            return;
        };
        assert_eq!(parents(&home, &["root", "kid", "self"]), ["", "root", ""]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_schema_without_parents_still_reads() {
        let Some(home) = home_with(
            "parent-none",
            r#"CREATE TABLE session_v2 (id TEXT, title TEXT);
               INSERT INTO session_v2 VALUES ('s1', 'Refactor');"#,
        ) else {
            return;
        };
        let metas = read_session_meta(&home, &["s1".to_string()]);
        assert_eq!((metas["s1"].title.as_str(), metas["s1"].parent_id.as_str()), ("Refactor", ""));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn nested_subagents_fold_under_the_topmost_session() {
        use tm_core::sessions::{Clock, ListOptions, SortOrder, list_rows};
        use tm_core::usage::{Period, Session, Totals};
        let Some(home) = home_with(
            "parent-rows",
            r#"CREATE TABLE session_v2 (id TEXT, title TEXT, directory TEXT, time_created INTEGER, parent_id TEXT, fork_session_id TEXT);
               INSERT INTO session_v2 VALUES ('root', 'Main', '/srv/x', 1000, NULL, NULL);
               INSERT INTO session_v2 VALUES ('kid', 'Explore', '/srv/x', 2000, 'root', NULL);
               INSERT INTO session_v2 VALUES ('grandkid', 'Search', '/srv/x', 3000, 'kid', NULL);
               INSERT INTO session_v2 VALUES ('fork', 'Main (fork #1)', '/srv/x', 4000, NULL, 'root');"#,
        ) else {
            return;
        };
        let mut period = Period::default();
        for id in ["root", "kid", "grandkid", "fork"] {
            let session = Session {
                client: "opencode".into(),
                session_id: id.into(),
                totals: Totals { tokens: 10, ..Default::default() },
                ..Default::default()
            };
            period.sessions.insert(format!("opencode:{id}"), session);
        }
        let mut summary = tm_core::UsageSummary { all_time: period, ..Default::default() };
        let roots = crate::session_activity::Roots {
            codex_home: home.join(".codex"),
            claude_config: home.join(".claude"),
            t3_home: home.join(".t3"),
        };
        crate::session_metadata::SessionMetadataHook::with_home(Some(roots), home.clone()).apply(
            &mut summary,
            10_000,
            true,
        );
        let clock = Clock { now_ms: 10_000, utc_offset_secs: 0 };
        let rows = list_rows(&summary.all_time, &ListOptions::new(clock, SortOrder::Newest));
        assert_eq!(rows.len(), 2, "the main session and the user's fork of it");
        let folder = rows.iter().find(|r| r.subagent_group).unwrap();
        assert_eq!(folder.folder_main().map(|r| r.key.as_str()), Some("opencode:root"));
        assert_eq!((folder.subagent_count, folder.value), (2, 30));
        assert!(rows.iter().any(|r| r.key == "opencode:fork" && !r.subagent));
        let _ = std::fs::remove_dir_all(&home);
    }
}
