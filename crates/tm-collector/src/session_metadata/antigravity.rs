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

/// `tokscaleHomeDir`: a native Windows `HOME` redirects the scanner's home.
fn tokscale_home(profile: &Path) -> PathBuf {
    if cfg!(windows)
        && let Some(home) = env_nonempty("HOME")
        && regex::Regex::new(r"^(?:[A-Za-z]:[\\/]|[\\/]{2}[^\\/]+[\\/][^\\/]+)").is_ok_and(|r| r.is_match(&home))
    {
        return PathBuf::from(home);
    }
    profile.to_path_buf()
}

/// `acpHomes` (`acpPaths.js:17`): the scanner's home, then the profile.
fn acp_homes(profile: &Path) -> Vec<PathBuf> {
    let native = tokscale_home(profile);
    if native == profile { vec![native] } else { vec![native, profile.to_path_buf()] }
}

/// `orcaUserDataDirs` (`acpPaths.js:24`).
fn orca_user_data_dirs(profile: &Path) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    for home in acp_homes(profile) {
        for rel in ["AppData/Roaming/orca", "Library/Application Support/orca", ".config/orca"] {
            let p = home.join(rel);
            if !roots.contains(&p) {
                roots.push(p);
            }
        }
    }
    let base = if cfg!(windows) {
        env_nonempty("APPDATA")
    } else if cfg!(target_os = "linux") {
        env_nonempty("XDG_CONFIG_HOME")
    } else {
        None
    };
    if let Some(base) = base.map(PathBuf::from).filter(|b| b.is_absolute()) {
        let p = base.join("orca");
        if !roots.contains(&p) {
            roots.push(p);
        }
    }
    if let Some(o) = env_nonempty("ORCA_USER_DATA_PATH").map(PathBuf::from).filter(|p| p.is_absolute())
        && !roots.contains(&o)
    {
        roots.push(o);
    }
    roots
}

/// `discoverAntigravityAcpPaths` (`acpPaths.js:117`): the direct ACP homes,
/// then each T3 profile and Orca session container
/// (`ORCA_ANTIGRAVITY_SESSION_CONTAINERS`), existing directories only,
/// deduplicated by canonical path.
fn acp_dirs(profile: &Path, t3_home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut push = |dir: PathBuf, out: &mut Vec<PathBuf>| {
        if dir.is_dir()
            && let Ok(canonical) = std::fs::canonicalize(&dir)
            && seen.insert(canonical)
        {
            out.push(dir);
        }
    };
    let explicit = env_nonempty("GEMINI_CLI_HOME").map(PathBuf::from);
    let mut direct: Vec<PathBuf> = Vec::new();
    for home in acp_homes(profile) {
        let d = explicit.clone().unwrap_or_else(|| home.join(".gemini")).join("antigravity-acp/conversations");
        if !direct.contains(&d) {
            direct.push(d);
        }
    }
    for d in direct {
        push(d, &mut out);
    }
    // Layouts: `<t3>/userdata/providers/antigravity/<profile>/antigravity-acp/conversations`
    // and `<orca>/<container>/<profile>/conversations`.
    let mut t3_homes = vec![t3_home.to_path_buf()];
    for home in acp_homes(profile) {
        let t = if env_nonempty("T3CODE_HOME").is_some() { t3_home.to_path_buf() } else { home.join(".t3") };
        if !t3_homes.contains(&t) {
            t3_homes.push(t);
        }
    }
    let mut layouts: Vec<(PathBuf, &[&str])> = t3_homes
        .into_iter()
        .map(|t| (t.join("userdata/providers/antigravity"), &["antigravity-acp", "conversations"][..]))
        .collect();
    for dir in orca_user_data_dirs(profile) {
        for container in ["agy-sessions", "antigravity-chat"] {
            layouts.push((dir.join(container), &["conversations"][..]));
        }
    }
    for (root, suffix) in layouts {
        let mut profiles: Vec<String> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        profiles.sort();
        for name in profiles {
            let mut dir = root.join(name);
            for part in suffix {
                dir = dir.join(part);
            }
            push(dir, &mut out);
        }
    }
    out
}

/// `additionalAntigravityExtensionDirs` (`customScanPaths.js:175`): the
/// IDE / Insiders extension conversation stores (and the stable one when
/// the scanner's home is not the profile), under `~/.gemini` and a
/// distinct `GEMINI_CLI_HOME`.
fn extension_dirs(profile: &Path) -> Vec<PathBuf> {
    let home = tokscale_home(profile);
    let base = home.join(".gemini");
    let mut dirs = Vec::new();
    if home != profile {
        dirs.push(base.join("antigravity/conversations"));
    }
    for app in ["antigravity-ide", "antigravity-insiders"] {
        dirs.push(base.join(app).join("conversations"));
    }
    if let Some(configured) = env_nonempty("GEMINI_CLI_HOME") {
        let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if canon(Path::new(&configured)) != canon(&base) {
            for app in ["antigravity", "antigravity-ide", "antigravity-insiders"] {
                dirs.push(PathBuf::from(&configured).join(app).join("conversations"));
            }
        }
    }
    dirs
}

/// `antigravityConversationSummaryCandidates` (`sessionMetadata.js:60`).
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
    for dir in extension_dirs(home).into_iter().chain(acp_dirs(home, t3_home)) {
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

/// `fileStamp` / `databaseStamp` in three states: a fingerprint, `Ok(None)`
/// for a missing database, `Err` for an unreadable one.
fn stamp3(db: &Path) -> Result<Option<String>, ()> {
    match std::fs::metadata(db) {
        Ok(_) => Ok(Some(db_stamp(db))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(()),
    }
}

#[derive(Debug, Clone, Default)]
struct DbCache {
    stamp: String,
    /// `None` = a summary known to have disappeared.
    summaries: HashMap<String, Option<Summary>>,
    validated: HashSet<String>,
    misses: HashSet<String>,
}

/// Antigravity sessions (`sessionMetadata.js:226 resolveSessionMetadata`):
/// catalog titles with retention across unreadable / missing stores, the
/// selected source per session, T3 overrides with their own retention and
/// revocation, the CLI / T3 context reading and the run boundary.
pub fn resolve(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, DbCache>>> = OnceLock::new();
    let candidates = summary_candidates(ctx.home, &ctx.roots.t3_home);
    let ids: Vec<&String> = sessions.iter().map(|(_, id, _)| id).collect();
    let key_of = |id: &str| format!("antigravity:{id}");
    let native_source = |id: &str| ctx.previous.get(&key_of(id)).and_then(|m| m.catalog_source_native.clone());
    let mut result: HashMap<String, ResolvedMeta> = HashMap::new();
    let mut priorities: HashMap<String, u8> = HashMap::new();
    let mut turns: HashMap<String, (bool, i64)> = HashMap::new();
    let mut unresolved: HashSet<String> = HashSet::new();
    let mut unresolved_native: HashSet<String> = HashSet::new();
    let mut guard = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    for db in &candidates {
        let can_read_turn = db.parent().and_then(Path::file_name).is_none_or(|n| n != "antigravity-backup");
        let stamp = stamp3(db);
        let had_cache = guard.contains_key(db);
        let live = matches!(&stamp, Ok(Some(_)));
        if !live {
            for id in &ids {
                let selected = native_source(id).as_deref() == Some(db.as_path());
                if selected {
                    unresolved_native.insert((*id).clone());
                }
                if had_cache || stamp.is_err() || selected {
                    unresolved.insert((*id).clone());
                }
            }
            if !had_cache {
                continue;
            }
        }
        let entry = guard.entry(db.clone()).or_default();
        if let Ok(Some(st)) = &stamp
            && entry.stamp != *st
        {
            *entry =
                DbCache { stamp: st.clone(), summaries: std::mem::take(&mut entry.summaries), ..Default::default() };
        }
        let wanted: Vec<&String> =
            ids.iter().copied().filter(|id| !entry.validated.contains(*id) && !entry.misses.contains(*id)).collect();
        if live
            && !wanted.is_empty()
            && let Some((rows, misses)) = read_summaries(db, &wanted)
        {
            for (id, row) in rows {
                entry.summaries.insert(id.clone(), Some(row));
                entry.validated.insert(id);
            }
            for id in misses {
                if entry.summaries.contains_key(&id) {
                    entry.summaries.insert(id.clone(), None);
                }
                entry.misses.insert(id);
            }
        }
        for id in &wanted {
            if live && !entry.validated.contains(*id) && !entry.misses.contains(*id) {
                unresolved.insert((*id).clone());
                if native_source(id).as_deref() == Some(db.as_path()) {
                    unresolved_native.insert((*id).clone());
                }
            }
        }
        for id in &ids {
            if entry.misses.contains(*id) {
                continue;
            }
            let Some(Some(row)) = entry.summaries.get(*id) else { continue };
            let validated = live && entry.validated.contains(*id);
            if validated
                && can_read_turn
                && let Some(turn) = read_turn(&row.status, row.not_fully_idle, &row.input_time)
                && turns.get(*id).is_none_or(|t| turn.1 > t.1)
            {
                turns.insert((*id).clone(), turn);
            }
            let selected = native_source(id).as_deref() == Some(db.as_path());
            let priority =
                u8::from(validated) * 2 + if row.title.is_empty() { 0 } else { 4 } + u8::from(!validated && selected);
            if priorities.get(*id).is_some_and(|p| *p >= priority) {
                continue;
            }
            priorities.insert((*id).clone(), priority);
            result.insert(
                (*id).clone(),
                ResolvedMeta {
                    catalog_only: true,
                    catalog_title: Some(Some(row.title.clone()).filter(|t| !t.is_empty())),
                    catalog_project_resolved: true,
                    catalog_source_native: Some(db.clone()),
                    title: row.title.clone(),
                    parent_session_id: if !row.parent.is_empty() && row.parent != **id {
                        row.parent.clone()
                    } else {
                        String::new()
                    },
                    project_path: project_from_uris(&row.workspace_uris),
                    ..Default::default()
                },
            );
        }
    }
    let confirmed_missing = |id: &str, guard: &HashMap<PathBuf, DbCache>| {
        !unresolved.contains(id) && candidates.iter().any(|db| guard.get(db).is_some_and(|c| c.misses.contains(id)))
    };
    let id_set: HashSet<String> = ids.iter().map(|s| (*s).clone()).collect();
    let t3 = super::t3::read_t3_relation_result(ctx.roots, &id_set, true);
    let cli = read_cli_context(ctx.home, &ids, ctx.now_ms);
    let recent = read_recent_turns(&candidates, ctx.now_ms);
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let previous = ctx.previous.get(key);
        let retained: Option<Option<String>> = previous.and_then(|p| p.catalog_title.clone());
        let previous_t3_store = previous.and_then(|p| p.catalog_source_t3.clone());
        if let Some(meta) = result.get_mut(id)
            && meta.catalog_title == Some(None)
            && unresolved.contains(id)
            && let Some(Some(title)) = retained.as_ref().filter(|r| r.as_ref().is_some_and(|t| !t.is_empty()))
            && previous_t3_store.is_none()
        {
            meta.catalog_title = Some(Some(title.clone()));
            meta.title = title.clone();
            meta.catalog_project_resolved = false;
            meta.catalog_source_native = None;
            meta.project_path.clear();
        }
        if !result.contains_key(id) {
            let known = candidates.iter().any(|db| guard.get(db).is_some_and(|c| c.summaries.contains_key(id)));
            if confirmed_missing(id, &guard) && (retained.is_some() || known) {
                for db in &candidates {
                    if let Some(c) = guard.get_mut(db)
                        && c.misses.contains(id)
                    {
                        c.summaries.insert(id.clone(), None);
                    }
                }
                result.insert(
                    id.clone(),
                    ResolvedMeta {
                        catalog_only: true,
                        catalog_title: Some(None),
                        catalog_project_resolved: true,
                        ..Default::default()
                    },
                );
            } else if let Some(Some(title)) = retained.as_ref().filter(|_| previous_t3_store.is_none())
                && !title.is_empty()
            {
                result.insert(
                    id.clone(),
                    ResolvedMeta {
                        catalog_only: true,
                        catalog_title: Some(Some(title.clone())),
                        title: title.clone(),
                        ..Default::default()
                    },
                );
            } else if retained == Some(None) {
                result.insert(
                    id.clone(),
                    ResolvedMeta { catalog_only: true, catalog_title: Some(None), ..Default::default() },
                );
            }
        }
        let previous_native = previous.and_then(|p| p.catalog_source_native.clone());
        if let Some(meta) = result.get_mut(id)
            && let Some(prev) = &previous_native
            && unresolved_native.contains(id)
            && meta.project_path.is_empty()
            && meta.catalog_source_native.as_ref() != Some(prev)
        {
            meta.catalog_project_resolved = false;
            meta.catalog_source_native = Some(prev.clone());
        }
        let previous_t3_title = previous_t3_store.as_ref().and(retained.clone().flatten());
        let fact = t3.facts.get(key);
        let ambiguous = t3.ambiguous.contains(key);
        let retain_t3 = previous_t3_title.is_some()
            && !ambiguous
            && (t3.retryable
                || (fact.and_then(|f| f.title_store.clone()) != previous_t3_store
                    && !previous_t3_store.as_ref().is_some_and(|s| t3.completed_stores.contains(s))));
        let fact_title = fact.and_then(|f| f.title.clone()).filter(|t| !t.is_empty());
        let t3_title = fact_title.clone().or_else(|| if retain_t3 { previous_t3_title.clone() } else { None });
        if let Some(title) = t3_title {
            let native = result.get(id).cloned().unwrap_or_default();
            result.insert(
                id.clone(),
                ResolvedMeta {
                    catalog_only: true,
                    catalog_title: Some(Some(title.clone())),
                    catalog_source_native: native.catalog_source_native.clone().or(previous_native.clone()),
                    catalog_source_t3: if fact_title.is_some() {
                        fact.and_then(|f| f.title_store.clone())
                    } else {
                        previous_t3_store.clone()
                    },
                    title,
                    ..native
                },
            );
        } else if previous_t3_title.is_some() && result.get(id).is_none_or(|m| m.title.is_empty()) {
            let native = result.get(id).cloned().unwrap_or_default();
            result.insert(id.clone(), ResolvedMeta { catalog_only: true, catalog_title: Some(None), ..native });
        }
        if ambiguous
            || (t3.ownership_complete
                && fact.is_none()
                && previous_t3_store.as_ref().is_none_or(|s| t3.completed_stores.contains(s)))
        {
            let m =
                result.entry(id.clone()).or_insert_with(|| ResolvedMeta { catalog_only: true, ..Default::default() });
            m.t3_thread_revoked = true;
        }
        let mut reading = if fact.is_none() && !ambiguous { cli.get(id).copied() } else { None };
        if let Some(f) = fact
            && f.context.is_some()
        {
            reading = f.context;
        }
        if reading.is_some() || previous.is_some_and(|p| p.context.is_some()) {
            let m =
                result.entry(id.clone()).or_insert_with(|| ResolvedMeta { catalog_only: true, ..Default::default() });
            m.context = Some(reading.unwrap_or((0, 0)));
        }
        // The run boundary, plus the retained-turn projection's recent runs.
        let turn = match (turns.get(id), recent.get(id)) {
            (Some(a), Some(b)) => Some(if b.1 > a.1 { *b } else { *a }),
            (a, b) => a.or(b).copied(),
        };
        if let Some((ended, input)) = turn {
            let m =
                result.entry(id.clone()).or_insert_with(|| ResolvedMeta { catalog_only: true, ..Default::default() });
            m.turn_ended = Some(ended);
            if input > 0 {
                m.last_used_ms = Some(input);
            }
        }
        if let Some(meta) = result.remove(id) {
            out.insert(key.clone(), meta);
        }
    }
    out
}

// ------------------------------------------------------------------ detail

pub(crate) const MAX_RECORD_BYTES: i64 = 16 * 1024 * 1024;
const MAX_TEXT_LENGTH: usize = 8192;

/// A decoded protobuf field.
#[derive(Debug, Clone)]
pub(crate) enum Field {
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

/// A field's value where it is in the message.
enum Raw<'a> {
    Int(u64),
    Bytes(&'a [u8]),
}

/// Calls `each` with every integer and length-delimited field in order;
/// `false` on a malformed message.
fn walk_fields<'a>(bytes: &'a [u8], mut each: impl FnMut(u64, Raw<'a>)) -> bool {
    let mut at = 0;
    while at < bytes.len() {
        let Some((tag, next)) = read_varint(bytes, at) else { return false };
        at = next;
        let number = tag / 8;
        if !(1..=0x1fff_ffff).contains(&number) {
            return false;
        }
        match tag % 8 {
            0 => {
                let Some((v, next)) = read_varint(bytes, at) else { return false };
                at = next;
                each(number, Raw::Int(v));
            }
            2 => {
                let Some((len, next)) = read_varint(bytes, at) else { return false };
                at = next;
                let len = len as usize;
                if len > bytes.len() - at {
                    return false;
                }
                each(number, Raw::Bytes(&bytes[at..at + len]));
                at += len;
            }
            1 => at += 8,
            5 => at += 4,
            _ => return false,
        }
    }
    at == bytes.len()
}

/// `protoFields`: the first value of each field number (empty on a
/// malformed message).
pub(crate) fn proto_fields(bytes: Option<&[u8]>) -> HashMap<u64, Field> {
    let mut fields = HashMap::new();
    let whole = walk_fields(bytes.unwrap_or_default(), |number, value| {
        fields.entry(number).or_insert_with(|| match value {
            Raw::Int(v) => Field::Int(v),
            Raw::Bytes(b) => Field::Bytes(b.to_vec()),
        });
    });
    if whole { fields } else { HashMap::new() }
}

/// Every value of a repeated message field (none on a malformed message).
pub(crate) fn repeated(bytes: &[u8], n: u64) -> Vec<&[u8]> {
    let mut values = Vec::new();
    let whole = walk_fields(bytes, |number, value| match value {
        Raw::Bytes(b) if number == n => values.push(b),
        _ => {}
    });
    if whole { values } else { Vec::new() }
}

/// The values of a repeated integer field, packed or not.
pub(crate) fn repeated_ints(bytes: &[u8], n: u64) -> Vec<u64> {
    let mut values = Vec::new();
    walk_fields(bytes, |number, value| match value {
        _ if number != n => {}
        Raw::Int(v) => values.push(v),
        Raw::Bytes(packed) => {
            let mut at = 0;
            while let Some((v, next)) = read_varint(packed, at) {
                values.push(v);
                at = next;
            }
        }
    });
    values
}

pub(crate) fn msg(fields: &HashMap<u64, Field>, n: u64) -> HashMap<u64, Field> {
    match fields.get(&n) {
        Some(Field::Bytes(b)) => proto_fields(Some(b)),
        _ => HashMap::new(),
    }
}

pub(crate) fn text(fields: &HashMap<u64, Field>, n: u64) -> String {
    match fields.get(&n) {
        Some(Field::Bytes(b)) => String::from_utf8_lossy(b).trim().to_string(),
        _ => String::new(),
    }
}

pub(crate) fn int(fields: &HashMap<u64, Field>, n: u64) -> Option<u64> {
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
    model: String,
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
        model: text(&model, 19),
    })
}

/// The model of a conversation's last request with usage. A subagent has a
/// conversation of its own.
pub(super) fn latest_model(conn: &rusqlite::Connection, _: &str) -> rusqlite::Result<Option<String>> {
    let mut stmt = conn.prepare("SELECT data FROM gen_metadata WHERE length(data) <= ? ORDER BY idx DESC")?;
    let mut rows = stmt.query([MAX_RECORD_BYTES])?;
    while let Some(row) = rows.next()? {
        let model = row.get_ref(0)?.as_blob().ok().and_then(parse_generation).map(|g| g.model);
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            return Ok(Some(model));
        }
    }
    Ok(None)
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

/// `resolveConversationDb` (`sessionDetail.js:28`): `<uuid>.db` (canonical,
/// exactly named) in the CLI, data, extension and ACP conversation roots,
/// then a bounded walk of the custom Antigravity scan roots.
pub(crate) fn conversation_db(home: &Path, t3_home: &Path, id: &str, custom_roots: &[PathBuf]) -> Option<PathBuf> {
    let uuid = regex::Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").expect("regex");
    if !uuid.is_match(id) {
        return None;
    }
    let name = format!("{id}.db");
    let mut roots = vec![cli_data_dir(home)];
    for r in ["antigravity", "antigravity-ide", "antigravity-backup"] {
        roots.push(home.join(".gemini").join(r).join("conversations"));
    }
    roots.extend(extension_dirs(home));
    roots.extend(acp_dirs(home, t3_home));
    for root in roots {
        let Ok(canonical_root) = std::fs::canonicalize(&root) else { continue };
        let Ok(file) = std::fs::canonicalize(canonical_root.join(&name)) else { continue };
        let named = file
            .strip_prefix(&canonical_root)
            .ok()
            .is_some_and(|rel| rel.to_string_lossy().eq_ignore_ascii_case(&name));
        if named && file.is_file() {
            return Some(file);
        }
    }
    let mut entries_left = 100_000usize;
    for root in custom_roots {
        let mut pending = vec![(root.clone(), 0usize)];
        while entries_left > 0 {
            let Some((dir, depth)) = pending.pop() else { break };
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                if entries_left == 0 {
                    break;
                }
                entries_left -= 1;
                let Ok(kind) = entry.file_type() else { continue };
                if entry.file_name().to_string_lossy() == name {
                    let file = entry.path();
                    if kind.is_file() || (kind.is_symlink() && file.is_file()) {
                        return Some(file);
                    }
                }
                if kind.is_dir() && depth < 32 {
                    pending.push((entry.path(), depth + 1));
                }
            }
        }
    }
    None
}

/// `readAntigravitySessionEvents`: `Err` carries `read-failed` /
/// `line-too-large`; `Ok(None)` is not found.
pub fn read_session_events(
    home: &Path,
    t3_home: &Path,
    id: &str,
    custom_roots: &[PathBuf],
) -> Result<Option<Vec<AgEvent>>, &'static str> {
    let Some(file) = conversation_db(home, t3_home, id, custom_roots) else { return Ok(None) };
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
pub(crate) mod tests {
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
    pub(crate) fn field_int(n: u64, v: u64, out: &mut Vec<u8>) {
        varint(n * 8, out);
        varint(v, out);
    }
    pub(crate) fn field_bytes(n: u64, b: &[u8], out: &mut Vec<u8>) {
        varint(n * 8 + 2, out);
        varint(b.len() as u64, out);
        out.extend_from_slice(b);
    }
    /// A `gen_metadata` record that names its model.
    pub(crate) fn generation(name: &str, input: u64) -> Vec<u8> {
        let (mut usage, mut model, mut root) = (Vec::new(), Vec::new(), Vec::new());
        field_int(2, input, &mut usage);
        field_bytes(4, &usage, &mut model);
        field_bytes(19, name.as_bytes(), &mut model);
        field_bytes(1, &model, &mut root);
        root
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
        assert_eq!(repeated(&root, 1), [&model[..]]);
        assert!(repeated(&root[..root.len() - 1], 1).is_empty(), "malformed");
        field_bytes(2, &[8, 200, 1], &mut root);
        assert_eq!(repeated_ints(&root, 2), [7, 8, 200]);
        assert_eq!(read_turn("CASCADE_RUN_STATUS_RUNNING", None, ""), Some((false, 0)));
        assert_eq!(read_turn("CASCADE_RUN_STATUS_IDLE", Some(0.0), "2026-01-01 00:00:00").map(|t| t.0), Some(true));
        assert_eq!(
            project_from_uris(r#"["file:///Users/me/My%20App"]"#),
            if cfg!(windows) { "Users/me/My App" } else { "/Users/me/My App" }
        );
    }

    #[test]
    fn catalog_titles_are_retained_and_invalidated() {
        let home = std::env::temp_dir().join(format!("tm-ag-ret-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".gemini/antigravity");
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("conversation_summaries.db");
        let id = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE conversation_summaries (conversation_id TEXT, title TEXT, preview TEXT, workspace_uris TEXT);
             INSERT INTO conversation_summaries VALUES ('{id}', 'Ship it', '', '[\"file:///srv/app\"]');"
        ))
        .unwrap();
        drop(conn);
        let roots = crate::session_activity::Roots {
            codex_home: home.join(".codex"),
            claude_config: home.join(".claude"),
            t3_home: home.join(".t3"),
        };
        let last = HashMap::new();
        let key = format!("antigravity:{id}");
        let due = vec![(key.clone(), id.to_string(), 0)];
        let none = HashMap::new();
        let ctx = Ctx { roots: &roots, home: &home, now_ms: 1_800_000_000_000, last_used: &last, previous: &none };
        let first = resolve(&ctx, &due);
        assert_eq!(first[&key].title, "Ship it");
        assert_eq!(first[&key].catalog_title, Some(Some("Ship it".into())));
        assert_eq!(first[&key].project_path, "/srv/app");
        // The selected store disappears: the title is retained (unresolved).
        std::fs::rename(&db, dir.join("moved.db")).unwrap();
        let previous: HashMap<String, ResolvedMeta> = first.clone();
        let ctx = Ctx { previous: &previous, ..ctx };
        let second = resolve(&ctx, &due);
        assert_eq!(second[&key].title, "Ship it");
        // The store returns without the conversation: confirmed missing.
        std::fs::rename(dir.join("moved.db"), &db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("DELETE FROM conversation_summaries;").unwrap();
        drop(conn);
        let third = resolve(&ctx, &due);
        assert_eq!(third[&key].catalog_title, Some(None));
        assert!(third[&key].title.is_empty());
        let _ = std::fs::remove_dir_all(&home);
    }
}
