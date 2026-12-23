//! Helpers the provider resolvers share: read-only SQLite opens, database
//! fingerprints (`databaseStamp`), title cleaning and timestamp parsing.

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use serde_json::Value;

/// `sessionContext.CONTEXT_READ_WINDOW_MS`
pub const CONTEXT_READ_WINDOW_MS: i64 = 30 * 60 * 1000;

/// `shouldReadSessionContext`: only a session written in the last 30 min.
pub fn should_read_context(last_used_ms: i64, now_ms: i64) -> bool {
    last_used_ms > 0 && last_used_ms >= now_ms - CONTEXT_READ_WINDOW_MS
}

/// `normalizeSessionContext`: both halves positive.
pub fn normalize_context(tokens: f64, window: f64) -> Option<(u64, u64)> {
    let t = if tokens.is_finite() && tokens > 0.0 { tokens.round() as u64 } else { 0 };
    let w = if window.is_finite() && window > 0.0 { window.round() as u64 } else { 0 };
    (t > 0 && w > 0).then_some((t, w))
}

/// A JSON scalar as a positive number (`positiveInteger`; strings allowed).
pub fn json_num(v: Option<&Value>) -> f64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    }
}

fn stat_stamp(path: &Path) -> String {
    match std::fs::metadata(path) {
        Ok(m) => {
            let mtime = m
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            format!("{}:{mtime}", m.len())
        }
        Err(_) => String::new(),
    }
}

/// `databaseStamp`: the database and its WAL (empty when the db is absent).
pub fn db_stamp(path: &Path) -> String {
    let main = stat_stamp(path);
    if main.is_empty() {
        return main;
    }
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    format!("{main}|{}", stat_stamp(Path::new(&wal)))
}

/// `openDb` / `new DatabaseSync(path, { readOnly: true })` with a 250 ms busy
/// timeout.
pub fn open_ro(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let conn =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()?;
    let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
    Some(conn)
}

/// The column names of a table (empty when absent).
pub fn table_columns(conn: &Connection, table: &str) -> std::collections::HashSet<String> {
    let Ok(mut stmt) = conn.prepare(&format!("PRAGMA table_info({table})")) else { return Default::default() };
    stmt.query_map([], |r| r.get::<_, String>(1)).map(|rows| rows.flatten().collect()).unwrap_or_default()
}

/// A row value as text (numbers stringified, null empty).
pub fn row_text(row: &rusqlite::Row<'_>, i: usize) -> String {
    match row.get_ref(i) {
        Ok(rusqlite::types::ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
        Ok(rusqlite::types::ValueRef::Integer(n)) => n.to_string(),
        Ok(rusqlite::types::ValueRef::Real(f)) => f.to_string(),
        _ => String::new(),
    }
}

/// A row value as a number.
pub fn row_f64(row: &rusqlite::Row<'_>, i: usize) -> Option<f64> {
    match row.get_ref(i) {
        Ok(rusqlite::types::ValueRef::Integer(n)) => Some(n as f64),
        Ok(rusqlite::types::ValueRef::Real(f)) => Some(f),
        Ok(rusqlite::types::ValueRef::Text(t)) => std::str::from_utf8(t).ok()?.trim().parse().ok(),
        _ => None,
    }
}

/// Collapse whitespace; at most 96 code points with a trailing `…`.
pub fn clean_title_ellipsis(value: &str) -> String {
    let text = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= 96 { text } else { format!("{}…", chars[..95].iter().collect::<String>()) }
}

/// Collapse whitespace; the first 96 code points (no ellipsis: Cursor,
/// Antigravity).
pub fn clean_title_cut(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(96).collect()
}

/// An ISO / RFC 3339 timestamp in ms.
pub fn iso_ms(value: &str) -> Option<i64> {
    let v = value.trim();
    if v.is_empty() {
        return None;
    }
    chrono::DateTime::parse_from_rfc3339(v)
        .map(|d| d.timestamp_millis())
        .ok()
        .or_else(|| {
            chrono::NaiveDateTime::parse_from_str(&v.replace(' ', "T"), "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|d| d.and_utc().timestamp_millis())
        })
        .filter(|ms| *ms > 0)
}

/// A JSON timestamp that may be epoch ms or an ISO string
/// (`timestampValue`).
pub fn json_time_ms(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map(|f| f as i64),
        Value::String(s) => iso_ms(s),
        _ => None,
    }
}

/// The user's home directory.
pub fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)
}

/// A non-empty, trimmed environment variable.
pub fn env_nonempty(key: &str) -> Option<String> {
    std::env::var(key).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// Read a whole file as JSON (bounded to `max` bytes).
pub fn read_json(path: &Path, max: u64) -> Option<Value> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > max {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// File modification time in ms.
pub fn mtime_ms(path: &Path) -> Option<i64> {
    let m = std::fs::metadata(path).ok()?;
    m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_millis() as i64)
}

/// `findSessionFiles`: `<id>.jsonl` anywhere under `root` (bounded walk).
pub fn find_session_files(
    root: &Path,
    ids: &std::collections::HashSet<String>,
) -> std::collections::HashMap<String, PathBuf> {
    let mut found = std::collections::HashMap::new();
    let wanted: std::collections::HashSet<String> = ids.iter().map(|i| format!("{i}.jsonl")).collect();
    if wanted.is_empty() {
        return found;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut budget = 200_000usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if budget == 0 || found.len() == wanted.len() {
                return found;
            }
            budget -= 1;
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && wanted.contains(&name) {
                found.entry(name.trim_end_matches(".jsonl").to_string()).or_insert_with(|| entry.path());
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_times_and_contexts() {
        assert_eq!(clean_title_ellipsis("  a   b "), "a b");
        assert_eq!(clean_title_ellipsis(&"x".repeat(100)).chars().count(), 96);
        assert_eq!(clean_title_cut(&"x".repeat(100)).chars().count(), 96);
        assert_eq!(iso_ms("2026-01-01T00:00:00Z"), Some(1_767_225_600_000));
        assert_eq!(iso_ms("2026-01-01 00:00:00"), Some(1_767_225_600_000));
        assert_eq!(normalize_context(10.0, 0.0), None);
        assert_eq!(normalize_context(10.4, 100.0), Some((10, 100)));
        assert!(should_read_context(1_000_000, 1_000_000 + CONTEXT_READ_WINDOW_MS));
        assert!(!should_read_context(0, 5));
    }
}
