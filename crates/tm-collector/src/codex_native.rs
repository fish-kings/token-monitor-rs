//! Codex native sessions (upstream `providers/codex/sessionActivity.js`
//! `discoverFiles` + the native rows of `readSessionActivity`): live Codex
//! rollouts that have no accounting row today yet — a new session before its
//! first token, or a historical one resumed without new tokens. They feed the
//! "most recently active tool" choice (`stats.nativeSessions`).
//!
//! Every read is read-only and bounded: the threads catalog
//! (`state_<n>.sqlite`), today's and yesterday's date folders, at most
//! [`MAX_SESSIONS`] rollouts.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use tm_core::session_live::{
    ActivityState, LiveActivity, LiveFacts, ObservedState, RUNNING_WINDOW_MS, SessionRef, activity_state,
};

use crate::session_activity::{CodexState, Roots, codex_native_id, read_codex_session_state, read_t3_activity};

/// `MAX_SESSIONS`
pub const MAX_SESSIONS: usize = 256;

/// One native row (`sessions['codex:<id>']`).
#[derive(Debug, Clone, PartialEq)]
pub struct NativeSession {
    pub session_id: String,
    pub native_id: String,
    /// `lastUsedAt` / `lastMessageAt`: the rollout's mtime.
    pub last_used_ms: i64,
    pub state: ActivityState,
}

/// A discovered rollout (`files.get(id)`).
#[derive(Debug, Clone)]
struct Found {
    file: PathBuf,
    native_id: Option<String>,
    last_used_ms: i64,
}

fn is_rollout_name(name: &str) -> bool {
    name.starts_with("rollout-") && (name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")) && name.len() > 14
}

/// `preferredCodexSessionFile`: plain JSONL wins over its `.zst` sibling.
fn preferred_file(file: &Path) -> Option<PathBuf> {
    let text = file.to_string_lossy();
    let plain = text.strip_suffix(".zst").unwrap_or(&text).to_string();
    if !plain.ends_with(".jsonl") {
        return None;
    }
    let plain_path = PathBuf::from(&plain);
    if std::fs::metadata(&plain_path).is_ok_and(|m| m.is_file()) {
        return Some(plain_path);
    }
    let zst = PathBuf::from(format!("{plain}.zst"));
    std::fs::symlink_metadata(&zst).is_ok_and(|m| m.is_file()).then_some(zst)
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
}

/// `versionedDbFiles(dir)`: `state_<n>.sqlite`, newest version first.
fn versioned_db_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut found: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            let version = name.strip_prefix("state_")?.strip_suffix(".sqlite")?.parse().ok()?;
            Some((version, e.path()))
        })
        .collect();
    found.sort_by_key(|e| std::cmp::Reverse(e.0));
    found.into_iter().map(|(_, p)| p).collect()
}

/// `localDayParts(clock, offset)`
fn day_dir(root: &Path, now_ms: i64, offset: i64) -> Option<PathBuf> {
    use chrono::{Datelike, TimeZone};
    let local = chrono::Local.timestamp_millis_opt(now_ms).single()? - chrono::Duration::days(offset);
    Some(
        root.join(format!("{:04}", local.year()))
            .join(format!("{:02}", local.month()))
            .join(format!("{:02}", local.day())),
    )
}

/// Where native Codex sessions are looked for.
#[derive(Debug, Clone)]
pub struct CodexNativeRoots {
    pub roots: Roots,
    /// `codexSessionHomes`: the primary home plus custom / `TOKSCALE_EXTRA_DIRS`
    /// Codex homes (their catalogs).
    pub homes: Vec<PathBuf>,
    /// `sessionRoots`: `<CODEX_HOME>/sessions` plus custom Codex source roots.
    pub session_roots: Vec<PathBuf>,
}

impl CodexNativeRoots {
    /// From the environment and the custom Codex scan paths.
    pub fn new(roots: Roots, custom_codex_dirs: &[String]) -> Self {
        let mut homes = vec![roots.codex_home.clone()];
        let inherited = std::env::var("TOKSCALE_EXTRA_DIRS").unwrap_or_default();
        let extra = inherited.split(',').filter_map(|entry| {
            let (client, dir) = entry.split_once(':')?;
            (client.trim() == "codex" && !dir.trim().is_empty()).then(|| dir.trim().to_string())
        });
        for dir in custom_codex_dirs.iter().cloned().chain(extra) {
            let path = PathBuf::from(dir);
            if !homes.contains(&path) {
                homes.push(path);
            }
        }
        let mut session_roots = vec![roots.codex_home.join("sessions")];
        for dir in custom_codex_dirs {
            let path = PathBuf::from(dir);
            if !session_roots.contains(&path) {
                session_roots.push(path);
            }
        }
        CodexNativeRoots { roots, homes, session_roots }
    }
}

/// `transcriptReading(state, lastUsedAt, clock)`
fn transcript_reading(state: &CodexState, last_used_ms: i64, now_ms: i64) -> Option<LiveActivity> {
    if last_used_ms > now_ms || now_ms - last_used_ms > RUNNING_WINDOW_MS {
        return None;
    }
    if state.turn_ended.is_none() && !state.waiting_for_input {
        return None;
    }
    let session = SessionRef { client: "codex", last_used_ms, ..SessionRef::default() };
    let facts = LiveFacts {
        turn_ended: state.turn_ended,
        waiting_for_input: Some(state.waiting_for_input),
        ..LiveFacts::default()
    };
    let native = activity_state(&session, &facts, now_ms);
    let idle = matches!(native, ActivityState::Ended | ActivityState::Idle);
    let observed = match native {
        ActivityState::Running => ObservedState::Running,
        ActivityState::Waiting => ObservedState::Waiting,
        _ => ObservedState::Idle,
    };
    Some(LiveActivity { state: observed, observed_at_ms: if idle { last_used_ms } else { now_ms } })
}

/// `discoverFilesUncached(options, activity, summary)`
fn discover(
    where_: &CodexNativeRoots,
    activity: &HashMap<String, LiveActivity>,
    known_today: &HashSet<String>,
    now_ms: i64,
) -> HashMap<String, Found> {
    let real_roots: Vec<PathBuf> = where_.session_roots.iter().filter_map(|r| std::fs::canonicalize(r).ok()).collect();
    let mut files: HashMap<String, Found> = HashMap::new();
    let mut accepted: HashSet<PathBuf> = HashSet::new();
    let mut accept = |file: &Path, catalog_active: bool, files: &mut HashMap<String, Found>| {
        if files.len() >= MAX_SESSIONS {
            return;
        }
        let Some(name) = file.file_name().map(|n| n.to_string_lossy().to_string()) else { return };
        if !is_rollout_name(&name) {
            return;
        }
        let Some(file) = preferred_file(file) else { return };
        let base = file.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let id = base.trim_end_matches(".zst").trim_end_matches(".jsonl").to_string();
        // Today's usage rows get native metadata through the collector.
        if activity.is_empty() && known_today.contains(&id) {
            return;
        }
        let Ok(real) = std::fs::canonicalize(&file) else { return };
        if !real_roots.iter().any(|root| real.starts_with(root) && real != *root) || !accepted.insert(real.clone()) {
            return;
        }
        let Ok(meta) = std::fs::metadata(&real) else { return };
        let modified = mtime_ms(&meta);
        if !meta.is_file() || modified > now_ms + 1000 {
            return;
        }
        let stale = now_ms - modified > RUNNING_WINDOW_MS;
        if stale && !catalog_active && !activity.keys().any(|native| id.contains(native.as_str())) {
            return;
        }
        let native_id = codex_native_id(&real);
        let reading = native_id.as_ref().and_then(|n| activity.get(n));
        let live = reading.is_some_and(|r| matches!(r.state, ObservedState::Running | ObservedState::Waiting));
        if stale && !live {
            return;
        }
        files.insert(id, Found { file: real, native_id, last_used_ms: modified });
    };

    // The native threads catalog.
    for home in &where_.homes {
        for db_path in versioned_db_files(home).into_iter().chain(versioned_db_files(&home.join("sqlite"))) {
            let rows = (|| -> rusqlite::Result<Vec<(String, String)>> {
                use rusqlite::{Connection, OpenFlags};
                let db = Connection::open_with_flags(
                    &db_path,
                    OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
                )?;
                let ids: Vec<&String> = activity.keys().collect();
                let in_ids = if ids.is_empty() {
                    String::new()
                } else {
                    format!(" OR id IN ({})", vec!["?"; ids.len()].join(","))
                };
                let sql = format!(
                    "SELECT id, rollout_path FROM threads WHERE updated_at >= ?{in_ids} ORDER BY updated_at DESC LIMIT ?"
                );
                let mut stmt = db.prepare(&sql)?;
                let mut params: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new((now_ms - RUNNING_WINDOW_MS) / 1000)];
                for id in ids {
                    params.push(Box::new(id.clone()));
                }
                params.push(Box::new(MAX_SESSIONS as i64));
                let refs: Vec<&dyn rusqlite::ToSql> = params.iter().map(|p| p.as_ref()).collect();
                let mapped = stmt.query_map(refs.as_slice(), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?.unwrap_or_default()))
                })?;
                Ok(mapped.flatten().collect())
            })();
            for (id, path) in rows.unwrap_or_default() {
                if !path.is_empty() {
                    accept(Path::new(&path), activity.contains_key(&id), &mut files);
                }
            }
        }
    }
    // New sessions need not be in usage or the catalog yet: today's and
    // yesterday's date folders.
    for root in &where_.session_roots {
        for offset in [0, 1] {
            let Some(dir) = day_dir(root, now_ms, offset) else { continue };
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            let mut names: Vec<String> = entries
                .flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| is_rollout_name(n))
                .map(|n| n.trim_end_matches(".zst").to_string())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect();
            names.sort();
            names.reverse();
            names.truncate(MAX_SESSIONS);
            for name in names {
                accept(&dir.join(name), false, &mut files);
            }
        }
    }
    files
}

/// `readSessionActivity(summary).sessions`: the live native Codex rows.
/// `known_today` holds today's unarchived Codex usage session ids
/// (`hasKnownSession(summary, 'codex', id, 'today', false)`).
pub fn read_codex_native_sessions(
    where_: &CodexNativeRoots,
    known_today: &HashSet<String>,
    now_ms: i64,
) -> Vec<NativeSession> {
    let activity: HashMap<String, LiveActivity> =
        read_t3_activity(&where_.roots, &["codex"], now_ms).remove("codex").unwrap_or_default();
    let files = discover(where_, &activity, known_today, now_ms);
    let mut out = Vec::new();
    for (id, found) in &files {
        let Some(native_id) = found.native_id.clone() else { continue };
        if known_today.contains(id) {
            continue;
        }
        let state = read_codex_session_state(&found.file);
        let t3 = activity.get(&native_id).copied();
        // The candidates' reading: T3's, refreshed from a newer transcript.
        let mut reading = t3;
        if let Some(r) = t3.filter(|r| r.state == ObservedState::Idle)
            && found.last_used_ms > r.observed_at_ms
        {
            reading = transcript_reading(&state, found.last_used_ms, now_ms);
        }
        if reading.is_none()
            && let Some(r) = t3
            && !(r.state == ObservedState::Idle && found.last_used_ms > r.observed_at_ms)
        {
            reading = Some(r);
        }
        if state.turn_ended != Some(false) && reading.is_none() {
            continue;
        }
        let session =
            SessionRef { client: "codex", session_id: id, last_used_ms: found.last_used_ms, ..SessionRef::default() };
        let facts = LiveFacts {
            turn_ended: state.turn_ended,
            waiting_for_input: Some(state.waiting_for_input),
            live_activity: reading,
            ..LiveFacts::default()
        };
        let activity_now = activity_state(&session, &facts, now_ms);
        if !activity_now.is_live() {
            continue;
        }
        out.push(NativeSession {
            session_id: id.clone(),
            native_id,
            last_used_ms: found.last_used_ms,
            state: activity_now,
        });
    }
    out.sort_by(|a, b| b.last_used_ms.cmp(&a.last_used_ms).then(a.session_id.cmp(&b.session_id)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn finds_a_live_rollout_in_todays_folder() {
        let tmp = std::env::temp_dir().join(format!("tm-codex-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let codex = tmp.join(".codex");
        let now = chrono::Utc::now().timestamp_millis();
        let day = day_dir(&codex.join("sessions"), now, 0).unwrap();
        std::fs::create_dir_all(&day).unwrap();
        let id = "rollout-2026-01-01T00-00-00-0198a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let header = r#"{"type":"session_meta","payload":{"id":"0198a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"}}"#;
        let started = r#"{"type":"event_msg","payload":{"type":"task_started"}}"#;
        std::fs::write(day.join(format!("{id}.jsonl")), format!("{header}\n{started}\n")).unwrap();
        let roots = Roots { codex_home: codex.clone(), claude_config: tmp.join(".claude"), t3_home: tmp.join(".t3") };
        let where_ = CodexNativeRoots::new(roots, &[]);
        let found = read_codex_native_sessions(&where_, &HashSet::new(), now);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].session_id, id);
        assert_eq!(found[0].state, ActivityState::Running);
        // Known today: the usage row owns it.
        let known: HashSet<String> = [id.to_string()].into();
        assert!(read_codex_native_sessions(&where_, &known, now).is_empty());
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
