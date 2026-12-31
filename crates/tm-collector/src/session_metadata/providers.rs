//! Catalog resolvers that read one store per provider: CatPaw
//! (`providers/catpaw/sessionMetadata.js` + `sessionContext.js`), Cursor
//! (`cursor/sessionMetadata.js`), Devin (`devin/sessionMetadata.js`), Droid
//! (`droid/sessionMetadata.js`), Grok (`grok/sessionMetadata.js` +
//! `sessionContext.js`), Kimi (`kimi/sessionMetadata.js`), ZCode
//! (`zcode/sessionMetadata.js`) and the Claude Desktop / Cowork sidebar
//! titles (`claude/desktopSessionTitles.js`).

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use sha2::Digest;

use super::common::{
    clean_title_cut, clean_title_ellipsis, db_stamp, env_nonempty, iso_ms, json_num, json_time_ms, normalize_context,
    open_ro, read_json, row_f64, row_text, should_read_context, table_columns,
};
use super::latest_model::model_name;
use super::{Ctx, Due, ResolvedMeta, last_jsonl_timestamp};
use crate::claude_replies::{Stamp, stamp};
use crate::session_detail::{droid, newest_files};

fn cache<T: Default>(cell: &'static OnceLock<Mutex<T>>) -> std::sync::MutexGuard<'static, T> {
    cell.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

// ------------------------------------------------------------------ catpaw

/// `catpawDataSources`: `catpaw-memory-<scope>.db` under each edition.
pub fn catpaw_db_paths(home: &Path) -> Vec<PathBuf> {
    let support = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else if cfg!(windows) {
        home.join("AppData/Roaming")
    } else {
        return Vec::new();
    };
    let re = regex::Regex::new(r"^catpaw-memory-([A-Za-z0-9_-]+)\.db$").expect("regex");
    let mut out: Vec<PathBuf> = ["catpaw-moon", "catpaw-overseas"]
        .iter()
        .flat_map(|edition| {
            let root = support.join(edition);
            std::fs::read_dir(&root)
                .into_iter()
                .flatten()
                .flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    re.captures(&name).is_some_and(|c| &c[1] != "anon")
                })
                .map(|e| e.path())
                .collect::<Vec<_>>()
        })
        .collect();
    out.sort();
    out
}

fn short_hash(value: &str) -> String {
    let digest = sha2::Sha256::digest(value.as_bytes());
    digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
}

/// `contextFromPayload`: the reply's `extra.contextInfo`.
fn catpaw_context(payload: &str) -> Option<(u64, u64)> {
    let v: Value = serde_json::from_str(payload).ok()?;
    let info = v.get("extra")?.get("contextInfo")?;
    let usage = info.get("usage").filter(|u| u.is_object())?;
    let n = |k: &str| usage.get(k).and_then(Value::as_f64).filter(|f| *f > 0.0).map_or(0.0, f64::round);
    normalize_context(
        n("promptTokens") + n("cacheReadTokens") + n("cacheWriteTokens"),
        json_num(info.get("contextWindowTokens")),
    )
}

/// CatPaw only reports a context pair for a live conversation.
pub fn resolve_catpaw(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, HashMap<String, Option<(u64, u64)>>)>>> = OnceLock::new();
    let pattern = regex::Regex::new(r"^catpaw:([0-9a-f]{12}:[^:]+:[0-9a-f]{12}):(.+)$").expect("regex");
    let mut wanted: HashMap<String, Vec<(String, String)>> = HashMap::new();
    for (key, id, _) in sessions {
        if !ctx.live("catpaw", id) {
            continue;
        }
        if let Some(c) = pattern.captures(id) {
            wanted.entry(c[1].to_string()).or_default().push((key.clone(), c[2].to_string()));
        }
    }
    let mut out = HashMap::new();
    if wanted.is_empty() {
        return out;
    }
    for db in catpaw_db_paths(ctx.home) {
        let edition =
            db.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let support = db.parent().and_then(Path::parent).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        let db_key = format!("{}:{edition}:{}", short_hash(&support), short_hash(&db.to_string_lossy()));
        let Some(targets) = wanted.get(&db_key) else { continue };
        let stamp = db_stamp(&db);
        if stamp.is_empty() {
            continue;
        }
        let mut guard = cache(&CACHE);
        let entry = guard.entry(db.clone()).or_default();
        if entry.0 != stamp {
            *entry = (stamp, HashMap::new());
        }
        let missing: Vec<&String> = targets.iter().map(|(_, c)| c).filter(|c| !entry.1.contains_key(*c)).collect();
        if !missing.is_empty()
            && let Some(conn) = open_ro(&db)
            && let Ok(mut stmt) = conn.prepare(
                "SELECT payload FROM ui_sdk_messages WHERE conversation_id = ? AND role = 'assistant' ORDER BY seq DESC LIMIT 20",
            )
        {
            for conversation in missing {
                let found = stmt
                    .query_map([conversation], |r| Ok(row_text(r, 0)))
                    .map(|rows| rows.flatten().find_map(|p| catpaw_context(&p)))
                    .unwrap_or(None);
                entry.1.insert(conversation.clone(), found);
            }
        }
        for (key, conversation) in targets {
            if let Some(Some(context)) = entry.1.get(conversation) {
                out.insert(key.clone(), ResolvedMeta { context: Some(*context), ..Default::default() });
            }
        }
    }
    out
}

// ------------------------------------------------------------------ cursor

/// `cursorDesktopStateCandidates`
fn cursor_state_dbs(home: &Path) -> Vec<PathBuf> {
    if cfg!(target_os = "macos") {
        return vec![home.join("Library/Application Support/Cursor/User/globalStorage/state.vscdb")];
    }
    if cfg!(windows) {
        let mut out = Vec::new();
        if let Some(app) = env_nonempty("APPDATA") {
            out.push(PathBuf::from(app).join("Cursor/User/globalStorage/state.vscdb"));
        }
        out.push(home.join("AppData/Roaming/Cursor/User/globalStorage/state.vscdb"));
        out.dedup();
        return out;
    }
    vec![home.join(".config/Cursor/User/globalStorage/state.vscdb")]
}

#[derive(Default)]
struct CursorDb {
    stamp: String,
    titles: HashMap<String, String>,
    misses: HashSet<String>,
    legacy: Option<HashMap<String, String>>,
    /// `None` = a known non-answer.
    turns: HashMap<String, Option<(bool, Option<i64>)>>,
}

/// `readTurnEnds`: `composerData:<id>` status (+ `unfinishedRunAt`).
fn cursor_turn(conn: &Connection, id: &str, now_ms: i64) -> Option<(bool, Option<i64>)> {
    let row = conn
        .query_row(
            "SELECT json_extract(value, '$.composerId'), json_extract(value, '$.status'),
                    json_extract(value, '$.unfinishedRunAt'), json_extract(value, '$.lastUpdatedAt')
             FROM cursorDiskKV WHERE key = ? AND json_valid(value)",
            [format!("composerData:{id}")],
            |r| Ok((row_text(r, 0), row_text(r, 1), row_f64(r, 2), row_f64(r, 3))),
        )
        .optional()
        .ok()
        .flatten()?;
    if row.0 != id {
        return None;
    }
    let unfinished = row.2.filter(|v| *v > 0.0);
    match row.1.as_str() {
        "completed" => Some((true, None)),
        "aborted" if unfinished.is_none() => Some((true, None)),
        "generating" | "aborted" => {
            let active = unfinished.or(row.3).filter(|v| *v > 0.0 && *v as i64 <= now_ms).map(|v| v as i64);
            Some((false, active))
        }
        _ => None,
    }
}

/// Cursor's sidebar titles (`composerHeaders`, then the legacy
/// `composer.composerHeaders` key) and the composer turn state for
/// sessions with recent usage.
pub fn resolve_cursor(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CursorDb>>> = OnceLock::new();
    let running = tm_core::session_live::RUNNING_WINDOW_MS;
    let recent = |last: i64| last >= ctx.now_ms - running && last <= ctx.now_ms;
    let mut out: HashMap<String, ResolvedMeta> = HashMap::new();
    for db in cursor_state_dbs(ctx.home) {
        let stamp = db_stamp(&db);
        if stamp.is_empty() {
            continue;
        }
        let mut guard = cache(&CACHE);
        let entry = guard.entry(db.clone()).or_default();
        if entry.stamp != stamp {
            *entry = CursorDb { stamp, ..Default::default() };
        }
        let wanted: Vec<&Due> = sessions
            .iter()
            .filter(|(_, id, last)| {
                (!entry.titles.contains_key(id) && !entry.misses.contains(id))
                    || (recent(*last) && !entry.turns.contains_key(id))
            })
            .collect();
        if !wanted.is_empty()
            && let Some(conn) = open_ro(&db)
        {
            let has_headers = conn
                .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'composerHeaders'", [], |_| {
                    Ok(())
                })
                .optional()
                .ok()
                .flatten()
                .is_some();
            for (_, id, last) in &wanted {
                if entry.titles.contains_key(id) || entry.misses.contains(id) {
                    // title known
                } else {
                    let header = has_headers
                        .then(|| {
                            conn.query_row("SELECT value FROM composerHeaders WHERE composerId = ?", [id], |r| {
                                Ok(row_text(r, 0))
                            })
                            .optional()
                            .ok()
                            .flatten()
                        })
                        .flatten();
                    let parsed = header.as_deref().and_then(|h| serde_json::from_str::<Value>(h).ok());
                    let title =
                        parsed.as_ref().and_then(|h| h.get("name")).and_then(Value::as_str).map(clean_title_cut);
                    match title.filter(|t| !t.is_empty()) {
                        Some(title) => {
                            entry.titles.insert(id.clone(), title);
                        }
                        None => {
                            if entry.legacy.is_none() {
                                let mut map = HashMap::new();
                                let raw = conn
                                    .query_row(
                                        "SELECT value FROM ItemTable WHERE key = ?",
                                        ["composer.composerHeaders"],
                                        |r| Ok(row_text(r, 0)),
                                    )
                                    .optional()
                                    .ok()
                                    .flatten();
                                if let Some(v) = raw.and_then(|r| serde_json::from_str::<Value>(&r).ok()) {
                                    for h in v.get("allComposers").and_then(Value::as_array).into_iter().flatten() {
                                        let cid = h
                                            .get("composerId")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .trim()
                                            .to_string();
                                        let t = clean_title_cut(h.get("name").and_then(Value::as_str).unwrap_or(""));
                                        if !cid.is_empty() && !t.is_empty() {
                                            map.insert(cid, t);
                                        }
                                    }
                                }
                                entry.legacy = Some(map);
                            }
                            match entry.legacy.as_ref().and_then(|m| m.get(id)) {
                                Some(t) => {
                                    entry.titles.insert(id.clone(), t.clone());
                                }
                                None => {
                                    entry.misses.insert(id.clone());
                                }
                            }
                        }
                    }
                }
                if recent(*last) {
                    let turn = cursor_turn(&conn, id, ctx.now_ms);
                    entry.turns.insert(id.clone(), turn);
                }
            }
        }
        for (key, id, _) in sessions {
            let title = entry.titles.get(id).cloned();
            let turn = entry.turns.get(id).copied().flatten();
            if title.is_none() && turn.is_none() {
                continue;
            }
            let meta = out.entry(key.clone()).or_default();
            if meta.title.is_empty()
                && let Some(t) = title
            {
                meta.title = t;
            }
            if meta.turn_ended.is_none()
                && let Some((ended, active)) = turn
            {
                meta.turn_ended = Some(ended);
                if active.is_some() {
                    meta.last_used_ms = active;
                }
            }
        }
    }
    out
}

// ------------------------------------------------------------------- devin

/// `devinCliDbPaths`
pub(super) fn devin_db_paths(home: &Path) -> Vec<PathBuf> {
    let xdg = env_nonempty("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".local/share"));
    let mut dirs = vec![xdg.join("devin/cli")];
    if cfg!(windows)
        && let Some(app) = env_nonempty("APPDATA")
    {
        dirs.push(PathBuf::from(app).join("devin/cli"));
    }
    dirs.push(home.join("AppData/Roaming/devin/cli"));
    dirs.dedup();
    dirs.into_iter().map(|d| d.join("sessions.db")).collect()
}

type DevinRow = (String, String, Option<f64>, Option<f64>);

/// Devin CLI's `sessions` table: title, working directory and bounds.
pub fn resolve_devin(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (String, HashMap<String, DevinRow>)>>> = OnceLock::new();
    let mut out = HashMap::new();
    for db in devin_db_paths(ctx.home) {
        let stamp = db_stamp(&db);
        if stamp.is_empty() {
            continue;
        }
        let mut guard = cache(&CACHE);
        let fresh = guard.get(&db).is_some_and(|(s, _)| *s == stamp);
        if !fresh {
            let Some(conn) = open_ro(&db) else { continue };
            let mut rows = HashMap::new();
            let wide = conn.prepare("SELECT id, title, working_directory, created_at, last_activity_at FROM sessions");
            let ok = match wide {
                Ok(mut stmt) => stmt
                    .query_map([], |r| {
                        Ok((row_text(r, 0), row_text(r, 1), row_text(r, 2), row_f64(r, 3), row_f64(r, 4)))
                    })
                    .map(|it| {
                        for (id, title, dir, created, last) in it.flatten() {
                            rows.insert(id.trim().to_string(), (title, dir, created, last));
                        }
                    })
                    .is_ok(),
                Err(e) if e.to_string().contains("no such column") => conn
                    .prepare("SELECT id, created_at, last_activity_at FROM sessions")
                    .and_then(|mut stmt| {
                        stmt.query_map([], |r| Ok((row_text(r, 0), row_f64(r, 1), row_f64(r, 2)))).map(|it| {
                            for (id, created, last) in it.flatten() {
                                rows.insert(id.trim().to_string(), (String::new(), String::new(), created, last));
                            }
                        })
                    })
                    .is_ok(),
                Err(_) => false,
            };
            if !ok {
                continue;
            }
            guard.insert(db.clone(), (stamp, rows));
        }
        let Some((_, rows)) = guard.get(&db) else { continue };
        for (key, id, _) in sessions {
            if out.contains_key(key) {
                continue;
            }
            let Some((title, dir, created, last)) = rows.get(id) else { continue };
            let meta = ResolvedMeta {
                title: title.trim().to_string(),
                project_path: dir.trim().to_string(),
                started_ms: created.filter(|v| *v > 0.0).map(|v| (v * 1000.0) as i64),
                last_used_ms: last.filter(|v| *v > 0.0).map(|v| (v * 1000.0) as i64),
                ..Default::default()
            };
            if meta != ResolvedMeta::default() {
                out.insert(key.clone(), meta);
            }
        }
    }
    out
}

/// The model of the last reply with usage in Devin's message log; one that
/// names none used the session's.
pub(super) fn devin_latest_model(conn: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare(
        "SELECT m.chat_message, s.model FROM message_nodes m JOIN sessions s ON s.id = m.session_id
         WHERE m.session_id = ? ORDER BY m.row_id DESC",
    )?;
    let mut rows = stmt.query([session])?;
    while let Some(row) = rows.next()? {
        let Ok(message) = serde_json::from_str::<Value>(&row_text(row, 0)) else { continue };
        // `num_tokens` is all there is without metrics.
        let used = ["metrics/input_tokens", "metrics/output_tokens", "metrics/cache_read_tokens"]
            .into_iter()
            .chain(["metrics/cache_creation_tokens", "num_tokens"])
            .any(|field| json_num(message.pointer(&format!("/metadata/{field}"))) > 0.0);
        if !used || message.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let session_model = Value::String(row_text(row, 1));
        let model = model_name(message.pointer("/metadata/generation_model")).or(model_name(Some(&session_model)));
        return Ok(model.map(str::to_string));
    }
    Ok(None)
}

// ------------------------------------------------------------------- droid

/// `sessionIndexPaths`: the discovery cache, then the legacy index. What
/// neither has comes from the session's own record; upstream stops at the
/// indexes, which Droid does not always write.
pub fn resolve_droid(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let wanted: HashMap<&str, &str> = sessions.iter().map(|(k, id, _)| (id.as_str(), k.as_str())).collect();
    let mut out: HashMap<String, ResolvedMeta> = HashMap::new();
    for path in
        [ctx.home.join(".factory/cache/session-discovery-index.json"), ctx.home.join(".factory/sessions-index.json")]
    {
        let Some(v) = read_json(&path, 64 * 1024 * 1024) else { continue };
        let entries: Vec<&Value> = match v.get("entries") {
            Some(Value::Array(a)) => a.iter().collect(),
            Some(Value::Object(m)) => m.values().collect(),
            _ => Vec::new(),
        };
        for entry in entries {
            let text = |k: &str| entry.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let id = Some(text("id")).filter(|s| !s.is_empty()).unwrap_or_else(|| text("sessionId"));
            let Some(key) = wanted.get(id.as_str()) else { continue };
            let started = json_time_ms(entry.get("createdTimeMs"));
            let meta = ResolvedMeta {
                title: Some(text("title")).filter(|title| !droid::is_placeholder(title)).unwrap_or_default(),
                project_path: text("cwd"),
                started_ms: started,
                last_used_ms: json_time_ms(entry.get("modifiedTimeMs").or_else(|| entry.get("mtime"))).or(started),
                ..Default::default()
            };
            // An earlier (current) index entry wins field by field.
            let merged = match out.remove(*key) {
                Some(existing) => ResolvedMeta {
                    title: if existing.title.is_empty() { meta.title } else { existing.title },
                    project_path: if existing.project_path.is_empty() {
                        meta.project_path
                    } else {
                        existing.project_path
                    },
                    started_ms: existing.started_ms.or(meta.started_ms),
                    last_used_ms: existing.last_used_ms.or(meta.last_used_ms),
                    ..existing
                },
                None => meta,
            };
            if merged != ResolvedMeta::default() {
                out.insert(key.to_string(), merged);
            }
        }
    }
    let incomplete = |meta: &ResolvedMeta| {
        meta.title.is_empty()
            || meta.project_path.is_empty()
            || meta.started_ms.is_none()
            || meta.last_used_ms.is_none()
    };
    let ids: HashSet<&str> =
        wanted.iter().filter(|(_, k)| out.get(**k).is_none_or(incomplete)).map(|(id, _)| *id).collect();
    if ids.is_empty() {
        return out;
    }
    for (id, path) in newest_files(&ctx.home.join(".factory/sessions"), &ids) {
        let Some(opening) = droid_opening(&path) else { continue };
        let meta = out.entry(wanted[id.as_str()].to_string()).or_default();
        if meta.title.is_empty() {
            meta.title = clean_title_ellipsis(&opening.title);
        }
        if meta.project_path.is_empty() {
            meta.project_path = opening.folder;
        }
        meta.started_ms = meta.started_ms.or(opening.started_ms);
        meta.last_used_ms = meta.last_used_ms.or_else(|| last_jsonl_timestamp(&path)).or(meta.started_ms);
    }
    out.retain(|_, meta| *meta != ResolvedMeta::default());
    out
}

/// [`droid::opening`], read again when the file has changed.
fn droid_opening(path: &Path) -> Option<droid::Opening> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Stamp, Option<droid::Opening>)>>> = OnceLock::new();
    let now = stamp(&std::fs::metadata(path).ok()?);
    let mut known = cache(&CACHE);
    if let Some((_, opening)) = known.get(path).filter(|(then, _)| *then == now) {
        return opening.clone();
    }
    if known.len() > 4096 {
        known.clear();
    }
    let opening = droid::opening(path);
    known.insert(path.to_path_buf(), (now, opening.clone()));
    opening
}

// -------------------------------------------------------------------- grok

/// `grokSessionsRoot` + custom scan roots (`TOKSCALE_EXTRA_DIRS` `grok:`).
pub(crate) fn grok_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = vec![match env_nonempty("GROK_HOME") {
        Some(h) => PathBuf::from(h).join("sessions"),
        None => home.join(".grok/sessions"),
    }];
    for entry in std::env::var("TOKSCALE_EXTRA_DIRS").unwrap_or_default().split(',') {
        if let Some((client, dir)) = entry.split_once(':')
            && client.trim() == "grok"
            && !dir.trim().is_empty()
        {
            let p = PathBuf::from(dir.trim());
            roots.push(if p.join("sessions").exists() {
                p.join("sessions")
            } else {
                p.ancestors()
                    .find(|a| a.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("sessions")))
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| p.join("sessions"))
            });
        }
    }
    roots
}

/// `readGrokUpdatesTokens`: the newest token reading in `updates.jsonl`'s
/// bounded tail.
fn grok_updates_tokens(path: &Path) -> Option<u64> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let size = file.metadata().ok()?.len();
    if size == 0 {
        return None;
    }
    for budget in [64 * 1024u64, 1024 * 1024] {
        let start = size.saturating_sub(budget);
        file.seek(SeekFrom::Start(start)).ok()?;
        let mut buf = Vec::new();
        (&mut file).take(size - start).read_to_end(&mut buf).ok()?;
        let text = String::from_utf8_lossy(&buf);
        let lines: Vec<&str> = text.split('\n').collect();
        let skip_first = start > 0;
        for (i, line) in lines.iter().enumerate().rev() {
            if skip_first && i == 0 {
                break;
            }
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else { continue };
            let update = v.get("params").and_then(|p| p.get("update"));
            if update.and_then(|u| u.get("sessionUpdate")).and_then(Value::as_str) == Some("auto_compact_completed")
                && let Some(t) = update.and_then(|u| u.get("tokens_after")).and_then(Value::as_u64)
            {
                return Some(t);
            }
            if let Some(t) =
                v.get("params").and_then(|p| p.get("_meta")).and_then(|m| m.get("totalTokens")).and_then(Value::as_u64)
                && t > 0
            {
                return Some(t);
            }
        }
        if start == 0 {
            break;
        }
    }
    None
}

/// `readGrokSessionContext`
fn grok_context(dir: &Path, window: Option<&Value>) -> Option<(u64, u64)> {
    let tokens = grok_updates_tokens(&dir.join("updates.jsonl"));
    if tokens == Some(0) {
        return Some((0, 0));
    }
    if let Some(c) = normalize_context(tokens.unwrap_or(0) as f64, json_num(window)) {
        return Some(c);
    }
    let signals = read_json(&dir.join("signals.json"), 4 * 1024 * 1024)?;
    let used = tokens.map(|t| t as f64).unwrap_or_else(|| json_num(signals.get("contextTokensUsed")));
    normalize_context(used, json_num(signals.get("contextWindowTokens")))
}

/// Grok's per-session `summary.json`: generated title, model, workspace,
/// bounds; the context pair while live.
pub fn resolve_grok(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let wanted: HashMap<&str, &str> = sessions.iter().map(|(k, id, _)| (id.as_str(), k.as_str())).collect();
    let mut candidates: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut visited = HashSet::new();
    for root in grok_roots(ctx.home) {
        let canonical = std::fs::canonicalize(&root).unwrap_or(root);
        if !visited.insert(canonical.clone()) {
            continue;
        }
        for workspace in std::fs::read_dir(&canonical).into_iter().flatten().flatten() {
            if !workspace.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            for session in std::fs::read_dir(workspace.path()).into_iter().flatten().flatten() {
                let name = session.file_name().to_string_lossy().into_owned();
                if !session.file_type().is_ok_and(|t| t.is_dir()) || !wanted.contains_key(name.as_str()) {
                    continue;
                }
                let summary = session.path().join("summary.json");
                if std::fs::symlink_metadata(&summary).is_ok_and(|m| m.is_file()) {
                    candidates.entry(name).or_default().push(summary);
                }
            }
        }
    }
    let mut out = HashMap::new();
    for (id, paths) in candidates {
        // An id in two workspaces is ambiguous: no answer.
        let [path] = paths.as_slice() else { continue };
        let Some(summary) = read_json(path, 16 * 1024 * 1024).filter(Value::is_object) else { continue };
        let claimed = summary.get("info").and_then(|i| i.get("id")).and_then(Value::as_str).unwrap_or("").trim();
        if !claimed.is_empty() && claimed != id {
            continue;
        }
        let time = |k: &str| summary.get(k).and_then(Value::as_str).and_then(iso_ms);
        let last = time("last_active_at").or_else(|| time("updated_at")).or_else(|| time("created_at"));
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").trim().to_string();
        let source = text(summary.get("source_workspace_dir"));
        let mut meta = ResolvedMeta {
            title: clean_title_ellipsis(summary.get("generated_title").and_then(Value::as_str).unwrap_or("")),
            started_ms: time("created_at"),
            last_used_ms: last,
            project_path: if source.is_empty() { text(summary.get("info").and_then(|i| i.get("cwd"))) } else { source },
            ..Default::default()
        };
        let model = text(summary.get("current_model_id"));
        if !model.is_empty() {
            meta.latest_model = Some(Some(model));
        }
        if should_read_context(last.unwrap_or(0), ctx.now_ms) || ctx.live("grok", &id) {
            meta.context = grok_context(path.parent().unwrap_or(Path::new("")), summary.get("context_window"));
        }
        if meta != ResolvedMeta::default()
            && let Some(key) = wanted.get(id.as_str())
        {
            out.insert(key.to_string(), meta);
        }
    }
    out
}

// -------------------------------------------------------------------- kimi

/// `kimiWorkSessionsRoots` + `kimiCodeSessionsHome`.
fn kimi_roots(home: &Path) -> Vec<PathBuf> {
    let suffix = "kimi-desktop/daimon-share/daimon/runtime/kimi-code/home/sessions";
    let mut roots = Vec::new();
    if cfg!(target_os = "macos") {
        roots.push(home.join("Library/Application Support").join(suffix));
    } else if cfg!(windows) {
        roots.push(home.join("AppData/Roaming").join(suffix));
        if let Some(app) = env_nonempty("APPDATA") {
            let app = PathBuf::from(app);
            let share = read_json(&app.join("kimi-desktop/daimon-storage.json"), 1024 * 1024)
                .and_then(|c| {
                    c.get("shareDir").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from)
                })
                .map(|d| PathBuf::from(d).join("daimon/runtime/kimi-code/home/sessions"));
            roots.push(share.unwrap_or_else(|| app.join(suffix)));
        }
        roots.dedup();
    }
    let code = env_nonempty("KIMI_CODE_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".kimi-code"));
    roots.push(code.join("sessions"));
    roots
}

/// `file` in the folder of each wanted session that has it, by session id.
pub(super) fn kimi_session_files(home: &Path, file: &str, wanted: impl Fn(&str) -> bool) -> HashMap<String, PathBuf> {
    let mut found: HashMap<String, PathBuf> = HashMap::new();
    for root in kimi_roots(home) {
        for workspace in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            if !workspace.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            for session in std::fs::read_dir(workspace.path()).into_iter().flatten().flatten() {
                let name = session.file_name().to_string_lossy().into_owned();
                if !wanted(&name) || found.contains_key(&name) {
                    continue;
                }
                let path = session.path().join(file);
                if path.is_file() {
                    found.insert(name, path);
                }
            }
        }
    }
    found
}

/// Kimi's per-session `state.json`: generated / custom titles, workspace
/// and bounds.
pub fn resolve_kimi(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let wanted: HashMap<&str, &str> = sessions.iter().map(|(k, id, _)| (id.as_str(), k.as_str())).collect();
    let mut out = HashMap::new();
    for (id, path) in kimi_session_files(ctx.home, "state.json", |id| wanted.contains_key(id)) {
        let Some(state) = read_json(&path, 16 * 1024 * 1024).filter(Value::is_object) else { continue };
        let text = |v: Option<&Value>| v.and_then(Value::as_str).unwrap_or("").trim().to_string();
        let custom = state.get("custom");
        let project = [
            text(state.get("cwd")),
            text(state.get("workDir")),
            text(custom.and_then(|c| c.get("cwd"))),
            text(custom.and_then(|c| c.get("workspacePath"))),
        ]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
        let kind = Some(text(state.get("titleKind"))).filter(|k| !k.is_empty()).unwrap_or_else(|| {
            if state.get("isCustomTitle") == Some(&Value::Bool(true)) { "custom".into() } else { String::new() }
        });
        let title = if kind == "generated" || kind == "custom" {
            clean_title_ellipsis(state.get("title").and_then(Value::as_str).unwrap_or(""))
        } else {
            String::new()
        };
        let meta = ResolvedMeta {
            title,
            project_path: project,
            started_ms: json_time_ms(state.get("createdAt")),
            last_used_ms: json_time_ms(state.get("updatedAt")),
            ..Default::default()
        };
        if meta != ResolvedMeta::default()
            && let Some(key) = wanted.get(id.as_str())
        {
            out.insert(key.to_string(), meta);
        }
    }
    out
}

// ------------------------------------------------------------------- zcode

pub(super) fn zcode_db(home: &Path) -> PathBuf {
    home.join(".zcode/cli/db/db.sqlite")
}

/// The model of ZCode's last request with usage, but for those that sum up or
/// name the session. A subagent has a session of its own.
pub(super) fn zcode_latest_model(conn: &Connection, session: &str) -> rusqlite::Result<Option<String>> {
    let agent = if table_columns(conn, "model_usage").contains("agent") { "COALESCE(agent, '')" } else { "''" };
    let sql = format!(
        "SELECT TRIM(model_id) FROM model_usage
         WHERE session_id = ? AND TRIM(COALESCE(model_id, '')) <> ''
           AND {agent} NOT IN ('compaction', 'summary', 'title')
           AND COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0) + COALESCE(reasoning_tokens, 0)
             + COALESCE(cache_read_input_tokens, 0) + COALESCE(cache_creation_input_tokens, 0) > 0
         ORDER BY COALESCE(completed_at, started_at, 0) DESC, id DESC LIMIT 1"
    );
    conn.query_row(&sql, [session], |row| Ok(row_text(row, 0))).optional()
}

/// ZCode CLI's `session` table: title and the subagent / workflow parent.
pub fn resolve_zcode(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    type Row = (String, String);
    static CACHE: OnceLock<Mutex<(String, HashMap<String, Row>, HashSet<String>)>> = OnceLock::new();
    let db = zcode_db(ctx.home);
    let stamp = db_stamp(&db);
    let mut out = HashMap::new();
    if stamp.is_empty() {
        return out;
    }
    let mut guard = cache(&CACHE);
    if guard.0 != stamp {
        *guard = (stamp, HashMap::new(), HashSet::new());
    }
    let wanted: Vec<&String> = sessions
        .iter()
        .map(|(_, id, _)| id)
        .filter(|id| !guard.1.contains_key(*id) && !guard.2.contains(*id))
        .collect();
    if !wanted.is_empty()
        && let Some(conn) = open_ro(&db)
    {
        let columns = table_columns(&conn, "session");
        if columns.contains("id") && columns.contains("title") {
            let parents = columns.contains("parent_id") && columns.contains("task_type");
            let sql = if parents {
                "SELECT title, task_type, parent_id FROM session WHERE id = ?"
            } else {
                "SELECT title, '', '' FROM session WHERE id = ?"
            };
            if let Ok(mut stmt) = conn.prepare(sql) {
                for id in wanted {
                    match stmt.query_row([id], |r| Ok((row_text(r, 0), row_text(r, 1), row_text(r, 2)))).optional() {
                        Ok(Some((title, kind, parent))) => {
                            let parent = parent.trim().to_string();
                            let parent =
                                if matches!(kind.as_str(), "subagent_child" | "workflow_child") && parent != *id {
                                    parent
                                } else {
                                    String::new()
                                };
                            guard.1.insert(id.clone(), (clean_title_ellipsis(&title), parent));
                        }
                        Ok(None) => {
                            guard.2.insert(id.clone());
                        }
                        Err(_) => {}
                    }
                }
            }
        }
    }
    for (key, id, _) in sessions {
        if let Some((title, parent)) = guard.1.get(id)
            && (!title.is_empty() || !parent.is_empty())
        {
            out.insert(
                key.clone(),
                ResolvedMeta { title: title.clone(), parent_session_id: parent.clone(), ..Default::default() },
            );
        }
    }
    out
}

// ---------------------------------------------------------- claude desktop

/// One Desktop / Cowork sidebar entry.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopEntry {
    pub title: String,
    pub cowork: bool,
    /// The first user-selected folder (a Cowork workspace).
    pub selected_folder: Option<String>,
}

/// `sessionRoots`: the app roots (and their `-3p` twins) plus MSIX stores.
fn desktop_roots(home: &Path) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for app in ["Library/Application Support/Claude", "AppData/Roaming/Claude", ".config/Claude"] {
        let root = home.join(app);
        roots.push(root.clone());
        roots.push(PathBuf::from(format!("{}-3p", root.display())));
    }
    let local = env_nonempty("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData/Local"));
    for dir in std::fs::read_dir(local.join("Claude-Data")).into_iter().flatten().flatten() {
        if dir.file_name().to_string_lossy().starts_with("claude_") && dir.file_type().is_ok_and(|t| t.is_dir()) {
            roots.push(dir.path());
        }
    }
    roots
}

/// `readDesktopSessionMetadata`: `local_*.json` session records under
/// `local-agent-mode-sessions` (Cowork) and, for sessions still untitled,
/// `claude-code-sessions` (Code). Records are matched by `cliSessionId`.
pub fn read_claude_desktop_titles(
    home: &Path,
    ids: &HashSet<String>,
    titled: &HashSet<String>,
) -> HashMap<String, DesktopEntry> {
    let mut out: HashMap<String, DesktopEntry> = HashMap::new();
    let roots = desktop_roots(home);
    let read_store = |store: &str, wanted: &HashSet<String>, cowork: bool, out: &mut HashMap<String, DesktopEntry>| {
        for root in &roots {
            let base = root.join(store);
            for account in std::fs::read_dir(&base).into_iter().flatten().flatten() {
                for org in std::fs::read_dir(account.path()).into_iter().flatten().flatten() {
                    for file in std::fs::read_dir(org.path()).into_iter().flatten().flatten() {
                        let name = file.file_name().to_string_lossy().into_owned();
                        if !(name.starts_with("local_") && name.ends_with(".json")) {
                            continue;
                        }
                        let Some(v) = read_json(&file.path(), 2 * 1024 * 1024) else { continue };
                        let id = v.get("cliSessionId").and_then(Value::as_str).unwrap_or("").trim().to_string();
                        if id.is_empty() || !wanted.contains(&id) {
                            continue;
                        }
                        let title = v.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
                        let entry = out.entry(id).or_default();
                        if cowork {
                            entry.cowork = true;
                            entry.selected_folder = v
                                .get("userSelectedFolders")
                                .and_then(Value::as_array)
                                .into_iter()
                                .flatten()
                                .filter_map(Value::as_str)
                                .map(str::trim)
                                .find(|f| {
                                    f.starts_with('/')
                                        || regex::Regex::new(r"(?i)^(?:[a-z]:[\\/]|\\\\)").is_ok_and(|r| r.is_match(f))
                                })
                                .map(String::from);
                        }
                        if !cowork || !title.is_empty() {
                            entry.title = title;
                        }
                    }
                }
            }
        }
    };
    read_store("local-agent-mode-sessions", ids, true, &mut out);
    let missing: HashSet<String> = ids
        .iter()
        .filter(|id| !titled.contains(*id) && out.get(*id).is_none_or(|e| e.title.is_empty()))
        .cloned()
        .collect();
    if !missing.is_empty() {
        read_store("claude-code-sessions", &missing, false, &mut out);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_activity::Roots;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-prov-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ctx<'a>(roots: &'a Roots, home: &'a Path, last: &'a HashMap<String, i64>) -> Ctx<'a> {
        Ctx { roots, home, now_ms: 1_800_000_000_000, last_used: last, previous: Box::leak(Box::default()) }
    }

    fn roots(home: &Path) -> Roots {
        Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") }
    }

    #[test]
    fn devin_zcode_kimi_droid_grok() {
        let home = tmp("cat");
        let r = roots(&home);
        let last = HashMap::new();
        let c = ctx(&r, &home, &last);
        // Devin
        std::fs::create_dir_all(home.join(".local/share/devin/cli")).unwrap();
        let conn = rusqlite::Connection::open(home.join(".local/share/devin/cli/sessions.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions (id TEXT, title TEXT, working_directory TEXT, created_at INTEGER, last_activity_at INTEGER);
             INSERT INTO sessions VALUES ('lavender-flock', 'Fix CI', '/srv/app', 100, 200);",
        )
        .unwrap();
        drop(conn);
        let m = resolve_devin(&c, &[("devin:lavender-flock".into(), "lavender-flock".into(), 0)]);
        let d = &m["devin:lavender-flock"];
        assert_eq!(
            (d.title.as_str(), d.project_path.as_str(), d.started_ms, d.last_used_ms),
            ("Fix CI", "/srv/app", Some(100_000), Some(200_000))
        );
        // ZCode
        std::fs::create_dir_all(home.join(".zcode/cli/db")).unwrap();
        let conn = rusqlite::Connection::open(home.join(".zcode/cli/db/db.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE session (id TEXT, title TEXT, task_type TEXT, parent_id TEXT);
             INSERT INTO session VALUES ('kid', 'Child', 'subagent_child', 'root');",
        )
        .unwrap();
        drop(conn);
        let z = resolve_zcode(&c, &[("zcode:kid".into(), "kid".into(), 0)]);
        assert_eq!(z["zcode:kid"].parent_session_id, "root");
        // Kimi
        let dir = home.join(".kimi-code/sessions/ws/k1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("state.json"),
            r#"{"title":"Plan it","titleKind":"generated","cwd":"/w","createdAt":5}"#,
        )
        .unwrap();
        let k = resolve_kimi(&c, &[("kimi:k1".into(), "k1".into(), 0)]);
        assert_eq!((k["kimi:k1"].title.as_str(), k["kimi:k1"].project_path.as_str()), ("Plan it", "/w"));
        // Droid
        std::fs::create_dir_all(home.join(".factory/cache")).unwrap();
        std::fs::write(
            home.join(".factory/cache/session-discovery-index.json"),
            r#"{"entries":{"a":{"id":"d1","title":"Droid run","cwd":"/d","createdTimeMs":7}}}"#,
        )
        .unwrap();
        let dr = resolve_droid(&c, &[("droid:d1".into(), "d1".into(), 0)]);
        assert_eq!(dr["droid:d1"].title, "Droid run");
        assert_eq!((dr["droid:d1"].started_ms, dr["droid:d1"].last_used_ms), (Some(7), Some(7)));
        // Grok
        let gdir = home.join(".grok/sessions/ws/g1");
        std::fs::create_dir_all(&gdir).unwrap();
        std::fs::write(
            gdir.join("summary.json"),
            r#"{"generated_title":"Grok it","current_model_id":"grok-4","created_at":"2026-01-01T00:00:00Z"}"#,
        )
        .unwrap();
        let g = resolve_grok(&c, &[("grok:g1".into(), "g1".into(), 0)]);
        assert_eq!(g["grok:g1"].title, "Grok it");
        assert_eq!(g["grok:g1"].latest_model, Some(Some("grok-4".into())));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_droid_session_the_indexes_do_not_have_is_titled_by_its_record() {
        let home = tmp("droid");
        let r = roots(&home);
        let last = HashMap::new();
        let c = ctx(&r, &home, &last);
        let sessions = home.join(".factory/sessions/-srv-app");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::create_dir_all(home.join(".factory/cache")).unwrap();
        let record = |id: &str, title: &str| {
            let ask = |day: u32| {
                serde_json::json!({"type":"message","id":day,"timestamp":format!("2025-03-0{day}T04:00:00Z"),
                    "message":{"role":"user","content":[{"type":"text","text":format!("{} {day}", "word ".repeat(30))}]}})
            };
            let start = serde_json::json!({"type":"session_start","id":id,"title":title,"cwd":"/srv/app"});
            std::fs::write(sessions.join(format!("{id}.jsonl")), format!("{start}\n{}\n{}\n", ask(1), ask(2))).unwrap();
        };
        let resolve = |id: &str| {
            let key = format!("droid:{id}");
            resolve_droid(&c, &[(key.clone(), id.to_string(), 0)]).remove(&key)
        };
        let (day1, day2) = (1_740_801_600_000, 1_740_888_000_000);
        let is = |title: &str, project: &str, started: i64, last: i64| {
            Some(ResolvedMeta {
                title: title.into(),
                project_path: project.into(),
                started_ms: Some(started),
                last_used_ms: Some(last),
                ..Default::default()
            })
        };

        for id in ["both", "folder", "waiting", "alone"] {
            record(id, "From the record");
        }
        std::fs::write(
            home.join(".factory/cache/session-discovery-index.json"),
            r#"{"entries":[{"id":"both","title":"From the index","cwd":"/d","createdTimeMs":7,"modifiedTimeMs":9},
                {"id":"folder","cwd":"/d"},{"id":"waiting","title":"New Session","modifiedTimeMs":9},
                {"id":"lost","title":"New Session"}]}"#,
        )
        .unwrap();
        assert_eq!(resolve("both"), is("From the index", "/d", 7, 9));
        assert_eq!(resolve("folder"), is("From the record", "/d", day1, day2));
        assert_eq!(resolve("waiting"), is("From the record", "/srv/app", day1, 9));
        assert_eq!(resolve("alone"), is("From the record", "/srv/app", day1, day2));
        assert_eq!((resolve("lost"), resolve("gone")), (None, None));
        let legacy = r#"{"entries":[{"sessionId":"lost","title":"From the older index"}]}"#;
        std::fs::write(home.join(".factory/sessions-index.json"), legacy).unwrap();
        assert_eq!(resolve("lost").unwrap().title, "From the older index");

        // A title that changes, and one that is only a placeholder.
        record("alone", "Renamed by the user");
        assert_eq!(resolve("alone").unwrap().title, "Renamed by the user");
        record("alone", "New Session");
        let title = resolve("alone").unwrap().title;
        assert!(title.starts_with("word word") && title.ends_with('…') && title.chars().count() == 96);

        // The copy written last counts, as in the details.
        std::fs::write(home.join(".factory/sessions/both.jsonl"), "").unwrap();
        std::fs::write(home.join(".factory/sessions/alone.jsonl"), "").unwrap();
        assert!(resolve("alone").unwrap().title.starts_with("word"));
        for damaged in ["", "{\"type\":\"session_start\",\"ti", "[]\n\n{\"type\":\"message\"}\n"] {
            std::fs::write(sessions.join("alone.jsonl"), damaged).unwrap();
            assert_eq!(resolve("alone"), None, "{damaged}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn claude_desktop_cowork_titles() {
        let home = tmp("desk");
        let base = if cfg!(target_os = "macos") { "Library/Application Support/Claude" } else { ".config/Claude" };
        let dir = home.join(base).join("local-agent-mode-sessions/acct/org");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("local_1.json"),
            r#"{"cliSessionId":"s1","title":"Cowork task","userSelectedFolders":["/proj"]}"#,
        )
        .unwrap();
        let ids: HashSet<String> = ["s1".to_string()].into_iter().collect();
        let t = read_claude_desktop_titles(&home, &ids, &HashSet::new());
        assert_eq!(t["s1"].title, "Cowork task");
        assert!(t["s1"].cowork);
        assert_eq!(t["s1"].selected_folder.as_deref(), Some("/proj"));
        let _ = std::fs::remove_dir_all(&home);
    }
}
