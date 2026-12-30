//! Session usage archive store (SQLite).
//!
//! Port of upstream `src/shared/usage/sessionUsageArchiveStore.js`. The rules
//! (what a scan replaces, clears or retains; how retained sessions replay)
//! live in [`tm_core::archive`]; this module persists them in
//! `rs-session-usage-archive.sqlite` with upstream's schema (version 1):
//! `metadata(key, value)`, `sessions(session_key, entry_json, revision)` and
//! `zero_period_confirmations(session_key, today_captured_at,
//! month_captured_at, revision)`. Rows hold upstream's entry JSON shape.
//!
//! Every mutation runs under `BEGIN IMMEDIATE`, catches up with rows another
//! writer committed (by the global `revision`), respects the persisted prune
//! frontiers and writes only the keys that changed. The upstream app's own
//! `session-usage-archive.sqlite` is only ever opened read-only, to seed a new
//! store ([`SessionUsageArchive::open_seeded`]).
//!
//! The provider links that need the filesystem live here: the Cursor usage
//! event index (`providers/cursor/usageEvents.js`
//! `createCursorUsageEventIndex`) and the OMP fork-parent resolution
//! (`providers/omp/archiveReconciliation.js`).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, TimeZone};
use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use serde_json::Value;
use tm_core::PeriodKind;
use tm_core::archive::{
    Changes, ProjectTarget, Projection, RangeTarget, ScanRecord, SessionArchive, Stamp, entry_from_json, entry_to_json,
    iso_to_ms, ms_to_iso,
};

pub use tm_core::archive::ScanKind;

// ---------------------------------------------------------------- Cursor events

/// One indexed Cursor cache (`{ signature, sessionsAt }`).
#[derive(Debug, Clone, Default)]
pub struct CursorEventIndex {
    signature: String,
    by_time: std::collections::BTreeMap<i64, Vec<(String, u64)>>,
}

impl CursorEventIndex {
    /// Conversations with an event at `time` carrying `total_tokens`.
    pub fn sessions_at(&self, time: i64, total_tokens: u64) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for (id, tokens) in self.by_time.get(&time).into_iter().flatten() {
            if *tokens == total_tokens && !out.contains(id) {
                out.push(id.clone());
            }
        }
        out
    }
}

/// `createCursorUsageEventIndex`: re-indexes only when a cache file changed;
/// returns the last complete index while a Cursor sync holds the lane.
pub struct CursorUsageEvents {
    dir: PathBuf,
    cached: std::sync::Mutex<Option<std::sync::Arc<CursorEventIndex>>>,
}

impl CursorUsageEvents {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, cached: std::sync::Mutex::new(None) }
    }

    /// `cursorCacheDir`: `TOKSCALE_CONFIG_DIR` or `<home>/.config/tokscale`.
    pub fn default_dir() -> PathBuf {
        std::env::var("TOKSCALE_CONFIG_DIR")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| crate::tokscale_config::tokscale_home_dir().join(".config").join("tokscale"))
            .join("cursor-cache")
    }

    fn files(&self) -> Vec<(PathBuf, String, bool, String)> {
        let mut files = Vec::new();
        let mut add = |folder: &Path, archived: bool| {
            let Ok(names) = std::fs::read_dir(folder) else { return };
            for entry in names.flatten() {
                let Ok(name) = entry.file_name().into_string() else { continue };
                let ok = if archived {
                    name.starts_with("usage") && name.ends_with(".json")
                } else {
                    name == "usage.json"
                        || (name.starts_with("usage.")
                            && name.ends_with(".json")
                            && !name[6..name.len() - 5].contains(['/', '\\'])
                            && name.len() > 11)
                };
                if !ok {
                    continue;
                }
                let path = folder.join(&name);
                if let Ok(meta) = std::fs::metadata(&path)
                    && meta.is_file()
                {
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    files.push((path.clone(), name, archived, format!("{}:{}:{}", path.display(), meta.len(), mtime)));
                }
            }
        };
        add(&self.dir, false);
        add(&self.dir.join("archive"), true);
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }

    pub fn read(&self) -> Option<std::sync::Arc<CursorEventIndex>> {
        let mut cached = self.cached.lock().unwrap_or_else(|e| e.into_inner());
        if crate::selfsync::cursor_lifecycle_busy() {
            return cached.clone();
        }
        let files = self.files();
        let signature = files.iter().map(|f| f.3.as_str()).collect::<Vec<_>>().join("\n");
        if let Some(c) = cached.as_ref().filter(|c| c.signature == signature) {
            return Some(c.clone());
        }
        let mut index = CursorEventIndex { signature, ..Default::default() };
        for (path, name, archived, _) in &files {
            let Some(rows) = std::fs::read_to_string(path)
                .ok()
                .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                .and_then(|v| v.get("usageEventsDisplay").and_then(Value::as_array).cloned())
            else {
                continue;
            };
            // `accountIdForCacheFile` (live files only).
            let account = (!archived).then(|| {
                if name == "usage.json" {
                    "active".to_string()
                } else {
                    let stem: String = name["usage.".len()..name.len() - ".json".len()]
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '-' })
                        .collect();
                    if stem.is_empty() { "unknown".into() } else { stem }
                }
            });
            for event in rows {
                let time = millisecond_timestamp(event.get("timestamp"));
                let model = event
                    .get("model")
                    .map(|m| m.as_str().map(String::from).unwrap_or_else(|| m.to_string()))
                    .unwrap_or_default();
                if time == 0 || model.trim().is_empty() || model == "null" {
                    continue;
                }
                let conversation = event.get("conversationId").and_then(Value::as_str).map(str::trim).unwrap_or("");
                let session = if !conversation.is_empty() {
                    conversation.to_string()
                } else if let Some(account) = &account {
                    let day = chrono::DateTime::from_timestamp_millis(time)
                        .map(|d| d.format("%Y-%m-%d").to_string())
                        .unwrap_or_default();
                    format!("cursor-{account}-{day}")
                } else {
                    continue;
                };
                let usage = event.get("tokenUsage").cloned().unwrap_or(Value::Null);
                let count = |k: &str| {
                    usage
                        .get(k)
                        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.parse().ok())))
                        .filter(|x| x.is_finite())
                        .map(|x| x.trunc().max(0.0) as u64)
                        .unwrap_or(0)
                };
                let total =
                    count("inputTokens") + count("outputTokens") + count("cacheReadTokens") + count("cacheWriteTokens");
                index.by_time.entry(time).or_default().push((session, total));
            }
        }
        let index = std::sync::Arc::new(index);
        *cached = Some(index.clone());
        Some(index)
    }
}

fn millisecond_timestamp(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|x| x.is_finite()).map(|x| x.trunc() as i64).unwrap_or(0),
        Some(Value::String(s)) => {
            let t = s.trim();
            if let Ok(n) = t.parse::<i64>() {
                return n;
            }
            iso_to_ms(t).unwrap_or(0)
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------- OMP forks

/// `readOmpSessionHeader`: the `session` record among the first lines.
fn read_omp_header(path: &Path) -> Option<Value> {
    use std::io::Read;
    let mut buf = vec![0u8; 64 * 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut buf).ok()?;
    let mut lines = 0;
    for raw in buf[..n].split(|b| *b == b'\n') {
        if lines >= 8 {
            break;
        }
        if raw.is_empty() {
            continue;
        }
        lines += 1;
        let record: Value = serde_json::from_slice(raw).ok()?;
        match record.get("type").and_then(Value::as_str) {
            Some("title") => continue,
            Some("session") => return record.get("id").and_then(Value::as_str).is_some().then_some(record),
            _ => {}
        }
    }
    None
}

fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty() && id != "." && id != ".." && !id.contains(['\0', '/', '\\'])
}

/// `findTimestampedSessionFiles` + `findOmpSubagentSessionFiles`: a main
/// session is named by its id, a subagent by its task (the id is in its
/// header).
pub(crate) fn find_omp_session_files(
    root: &Path,
    ids: &std::collections::BTreeSet<String>,
) -> std::collections::BTreeMap<String, PathBuf> {
    let mut found = std::collections::BTreeMap::new();
    let wanted: Vec<&String> = ids.iter().filter(|id| is_safe_session_id(id)).collect();
    fn walk(dir: &Path, depth: usize, f: &mut dyn FnMut(&Path, &str, usize) -> bool) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let path = e.path();
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                walk(&path, depth + 1, f);
            } else if t.is_file() && !f(&path, &e.file_name().to_string_lossy(), depth) {
                return;
            }
        }
    }
    walk(root, 0, &mut |path, name, _| {
        // `<id>.jsonl` or `<stamp>_<id>.jsonl`.
        if let Some(stem) = name.strip_suffix(".jsonl")
            && let Some(id) = std::iter::once(stem)
                .chain(stem.match_indices('_').map(|(i, _)| &stem[i + 1..]))
                .find(|id| is_safe_session_id(id) && ids.contains(*id) && !found.contains_key(*id))
        {
            found.insert(id.to_string(), path.to_path_buf());
        }
        found.len() < wanted.len()
    });
    let unnamed: std::collections::BTreeSet<&String> =
        wanted.iter().copied().filter(|id| !found.contains_key(*id)).collect();
    if !unnamed.is_empty() {
        let mut sub = std::collections::BTreeMap::new();
        walk(root, 0, &mut |path, name, depth| {
            if depth >= 2
                && name.ends_with(".jsonl")
                && let Some(id) =
                    read_omp_header(path).and_then(|h| h.get("id").and_then(Value::as_str).map(String::from))
                && unnamed.contains(&id)
                && !sub.contains_key(&id)
            {
                sub.insert(id, path.to_path_buf());
            }
            sub.len() < unnamed.len()
        });
        found.extend(sub);
    }
    found
}

/// `resolveOmpForkParents`: archived pre-split `pi` session id → the live
/// `omp:` session it was forked from, read from OMP session headers under
/// `root` (`~/.omp/agent/sessions`).
pub fn resolve_omp_fork_parents(
    ids: &[String],
    live: &std::collections::BTreeMap<String, tm_core::usage::Session>,
    root: &Path,
) -> std::collections::BTreeMap<String, String> {
    let wanted: std::collections::BTreeSet<String> = ids.iter().cloned().collect();
    let files = find_omp_session_files(root, &wanted);
    let mut headers = Vec::new();
    let mut parent_ids = std::collections::BTreeSet::new();
    for (id, file) in &files {
        let Some(header) = read_omp_header(file) else { continue };
        let Some(parent) = header.get("parentSession").and_then(Value::as_str).map(String::from) else { continue };
        if header.get("id").and_then(Value::as_str) != Some(id.as_str()) {
            continue;
        }
        if is_safe_session_id(&parent) && live.contains_key(&format!("omp:{parent}")) {
            parent_ids.insert(parent.clone());
        }
        headers.push((id.clone(), parent, file.clone()));
    }
    let parent_files = find_omp_session_files(root, &parent_ids);
    let mut parents = std::collections::BTreeMap::new();
    for (id, parent, file) in headers {
        let parent_file = parent_files
            .get(&parent)
            .cloned()
            .unwrap_or_else(|| file.parent().map(|d| d.join(&parent)).unwrap_or_default());
        // Must stay inside the sessions root.
        let inside = parent_file.starts_with(root) && parent_file != root && !parent.contains("..");
        if !inside {
            continue;
        }
        if let Some(p) =
            read_omp_header(&parent_file).and_then(|h| h.get("id").and_then(Value::as_str).map(String::from))
            && p != id
            && live.contains_key(&format!("omp:{p}"))
        {
            parents.insert(id, format!("omp:{p}"));
        }
    }
    parents
}

/// The Rust app's archive file in the shared data directory.
pub const FILE_NAME: &str = "rs-session-usage-archive.sqlite";
/// `session-usage-archive.json` beside a `….sqlite` store: the pre-SQLite
/// legacy archive (`sessionUsageArchivePath`).
pub fn legacy_json_path(sqlite: &Path) -> PathBuf {
    let name = sqlite.file_name().and_then(|n| n.to_str()).unwrap_or("session-usage-archive.sqlite");
    sqlite.with_file_name(format!("{}.json", name.strip_suffix(".sqlite").unwrap_or(name)))
}

/// The upstream Electron app's archive (read-only for us).
pub const UPSTREAM_FILE_NAME: &str = "session-usage-archive.sqlite";
pub const DATABASE_VERSION: i64 = 1;

const SESSION_ROWS: &str = "SELECT session_key, entry_json, today_captured_at, month_captured_at
     FROM sessions LEFT JOIN zero_period_confirmations USING (session_key)";

/// `data_dir/rs-session-usage-archive.sqlite`.
pub fn archive_path(data_dir: &Path) -> PathBuf {
    data_dir.join(FILE_NAME)
}

/// A capture/replay clock in the system's local calendar.
pub fn stamp_now() -> Stamp {
    stamp_at(&chrono::Local::now())
}

/// A capture/replay clock for `at` in its own timezone (use the scan's
/// collection time, `sessionUsageArchiveDate` upstream).
pub fn stamp_at<Tz: TimeZone>(at: &DateTime<Tz>) -> Stamp
where
    Tz::Offset: std::fmt::Display,
{
    Stamp::new(at.timestamp_millis(), at.format("%Y-%m-%d").to_string())
}

pub struct SessionUsageArchive {
    path: PathBuf,
    conn: Connection,
    archive: SessionArchive,
    revision: i64,
    reload_required: bool,
}

fn metadata(conn: &Connection, key: &str) -> Result<Option<String>> {
    Ok(conn.query_row("SELECT value FROM metadata WHERE key = ?", [key], |r| r.get(0)).optional()?)
}

fn set_metadata(conn: &Connection, key: &str, value: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO metadata (key, value) VALUES (?, ?) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![key, value],
    )?;
    Ok(())
}

fn stored_revision(conn: &Connection) -> Result<i64> {
    Ok(metadata(conn, "revision")?.and_then(|v| v.parse().ok()).unwrap_or(0))
}

fn has_table(conn: &Connection, name: &str) -> Result<bool> {
    Ok(conn
        .query_row("SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?", [name], |_| Ok(()))
        .optional()?
        .is_some())
}

/// Every parseable row (`parseArchiveRow`); malformed rows are skipped.
fn load_archive(conn: &Connection) -> Result<SessionArchive> {
    let mut archive = SessionArchive::default();
    let sql = if has_table(conn, "zero_period_confirmations")? {
        SESSION_ROWS
    } else {
        "SELECT session_key, entry_json, NULL, NULL FROM sessions"
    };
    let mut stmt = conn.prepare(sql)?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let json: String = row.get(1)?;
        let Ok(value) = serde_json::from_str::<Value>(&json) else { continue };
        let Some(mut entry) = entry_from_json(&key, &value) else { continue };
        for (i, kind) in [(2, PeriodKind::Today), (3, PeriodKind::Month)] {
            let confirmed: Option<String> = row.get(i)?;
            if let Some(ms) = confirmed.as_deref().and_then(iso_to_ms) {
                entry.confirm_window(kind, ms);
            }
        }
        archive.insert_row(&key, entry);
    }
    archive.pruned_day = metadata(conn, "pruned-day")?;
    archive.pruned_month = metadata(conn, "pruned-month")?;
    Ok(archive)
}

impl SessionUsageArchive {
    /// Open (creating) the store at `path` and load every row.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        let conn = Connection::open(path).with_context(|| format!("open {}", path.display()))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS metadata (
               key TEXT PRIMARY KEY,
               value TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS sessions (
               session_key TEXT PRIMARY KEY,
               entry_json TEXT NOT NULL,
               revision INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS sessions_revision_idx ON sessions(revision, session_key);
             CREATE TABLE IF NOT EXISTS zero_period_confirmations (
               session_key TEXT PRIMARY KEY,
               today_captured_at TEXT,
               month_captured_at TEXT,
               revision INTEGER NOT NULL
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS zero_period_confirmations_revision_idx
               ON zero_period_confirmations(revision);",
        )?;
        match metadata(&conn, "schema-version")? {
            Some(v) if v.parse::<i64>().ok() != Some(DATABASE_VERSION) => {
                bail!("unsupported session archive database version: {v}")
            }
            Some(_) => {}
            None => set_metadata(&conn, "schema-version", &DATABASE_VERSION.to_string())?,
        }
        // No legacy JSON for the Rust store: it is born migrated.
        if metadata(&conn, "legacy-migrated")?.as_deref() != Some("1") {
            set_metadata(&conn, "legacy-migrated", "1")?;
        }
        let revision = stored_revision(&conn)?;
        let archive = load_archive(&conn)?;
        Ok(Self { path: path.to_path_buf(), conn, archive, revision, reload_required: false })
    }

    /// Open the store; when it is still empty, seed it once from the upstream
    /// app's archive at `upstream` (opened read-only, never written), so
    /// sessions whose sources were already deleted keep their history.
    /// Returns the store and the number of seeded rows.
    pub fn open_seeded(path: &Path, upstream: Option<&Path>) -> Result<(Self, usize)> {
        let mut store = Self::open(path)?;
        // `legacy-migrated`: our own pre-SQLite JSON beside the database is
        // imported once and then deleted (`sessionUsageArchiveStore.js`).
        let own_legacy = legacy_json_path(path);
        let in_memory = path == Path::new(":memory:");
        if !in_memory && store.revision == 0 && metadata(&store.conn, "seeded-from")?.is_none() && own_legacy.exists() {
            let value: Value = serde_json::from_str(&std::fs::read_to_string(&own_legacy)?)
                .with_context(|| format!("parse {}", own_legacy.display()))?;
            let seed = SessionArchive::from_json(&value);
            let count = store.seed_rows(&seed, &own_legacy.display().to_string())?;
            let _ = std::fs::remove_file(&own_legacy);
            return Ok((store, count));
        }
        let Some(upstream) = upstream else { return Ok((store, 0)) };
        if store.revision > 0 || metadata(&store.conn, "seeded-from")?.is_some() {
            return Ok((store, 0));
        }
        // The installed app's SQLite archive, else its legacy JSON (an app
        // that never migrated), both opened read-only.
        let seed = if upstream.exists() {
            let source = Connection::open_with_flags(
                upstream,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .with_context(|| format!("open {} read-only", upstream.display()))?;
            let version = metadata(&source, "schema-version")?;
            if version.and_then(|v| v.parse::<i64>().ok()) != Some(DATABASE_VERSION)
                || metadata(&source, "legacy-migrated")?.as_deref() != Some("1")
            {
                None
            } else {
                Some((load_archive(&source)?, upstream.to_path_buf()))
            }
        } else {
            None
        };
        let seed = match seed {
            Some(seed) => Some(seed),
            None => {
                let legacy = legacy_json_path(upstream);
                std::fs::read_to_string(&legacy)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
                    .filter(|v| v.is_object() && v.get("version").is_none_or(|x| x.as_i64() == Some(DATABASE_VERSION)))
                    .map(|v| (SessionArchive::from_json(&v), legacy))
            }
        };
        let Some((seed, source)) = seed else { return Ok((store, 0)) };
        let count = store.seed_rows(&seed, &source.display().to_string())?;
        Ok((store, count))
    }

    /// A private in-memory copy for dry runs (`readSessionUsageArchiveSnapshot`
    /// and `updateSessionUsageArchive` upstream): seeded read-only from the
    /// first of `sources` that holds an archive; captures and replay work
    /// as usual but nothing reaches a file.
    pub fn open_in_memory(sources: &[&Path]) -> Result<(Self, usize)> {
        for source in sources {
            if source.exists() {
                return Self::open_seeded(Path::new(":memory:"), Some(source));
            }
        }
        Ok((Self::open(Path::new(":memory:"))?, 0))
    }

    /// Write `seed` into an empty store (revision 0) and mark its origin.
    fn seed_rows(&mut self, seed: &SessionArchive, source: &str) -> Result<usize> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stored_revision(&tx)? != 0 {
            tx.commit()?;
            self.reload()?;
            return Ok(0);
        }
        let next = 1;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO sessions (session_key, entry_json, revision) VALUES (?, ?, ?)
                 ON CONFLICT(session_key) DO UPDATE SET entry_json = excluded.entry_json, revision = excluded.revision",
            )?;
            for (key, entry) in &seed.sessions {
                upsert.execute(params![key, entry_to_json(entry).to_string(), next])?;
            }
        }
        set_metadata(&tx, "revision", &next.to_string())?;
        set_metadata(&tx, "seeded-from", source)?;
        tx.commit()?;
        self.reload()?;
        Ok(seed.sessions.len())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The materialized archive.
    pub fn archive(&self) -> &SessionArchive {
        &self.archive
    }

    pub fn revision(&self) -> i64 {
        self.revision
    }

    fn reload(&mut self) -> Result<()> {
        let revision = stored_revision(&self.conn)?;
        self.archive = load_archive(&self.conn)?;
        self.revision = revision;
        self.reload_required = false;
        Ok(())
    }

    /// Pick up rows another writer committed (`refresh`). True when reloaded.
    pub fn refresh(&mut self) -> Result<bool> {
        if self.reload_required || stored_revision(&self.conn)? > self.revision {
            self.reload()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn mutate(&mut self, f: impl FnOnce(&mut SessionArchive) -> Changes) -> Result<Changes> {
        let result = self.mutate_inner(f);
        if result.is_err() {
            // The in-memory rows may hold a mutation SQLite did not commit.
            self.reload_required = true;
        }
        result
    }

    fn mutate_inner(&mut self, f: impl FnOnce(&mut SessionArchive) -> Changes) -> Result<Changes> {
        let tx = self.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored = stored_revision(&tx)?;
        if self.reload_required || stored > self.revision {
            self.archive = load_archive(&tx)?;
            self.revision = stored;
            self.reload_required = false;
        }
        let stored_day = metadata(&tx, "pruned-day")?;
        let stored_month = metadata(&tx, "pruned-month")?;
        if stored_day.as_ref().is_some_and(|d| self.archive.pruned_day.as_ref().is_none_or(|a| a < d)) {
            self.archive.pruned_day.clone_from(&stored_day);
        }
        if stored_month.as_ref().is_some_and(|m| self.archive.pruned_month.as_ref().is_none_or(|a| a < m)) {
            self.archive.pruned_month.clone_from(&stored_month);
        }
        let changes = f(&mut self.archive);
        let changed: Vec<&String> = changes.changed.iter().filter(|k| self.archive.sessions.contains_key(*k)).collect();
        let confirmed: Vec<&String> = changes
            .confirmed_zero
            .iter()
            .filter(|k| !changes.changed.contains(*k) && self.archive.sessions.contains_key(*k))
            .collect();
        let mut next = stored;
        if !changed.is_empty() || !confirmed.is_empty() {
            next = stored + 1;
            let mut upsert = tx.prepare(
                "INSERT INTO sessions (session_key, entry_json, revision) VALUES (?, ?, ?)
                 ON CONFLICT(session_key) DO UPDATE SET entry_json = excluded.entry_json, revision = excluded.revision",
            )?;
            let mut clear = tx.prepare("DELETE FROM zero_period_confirmations WHERE session_key = ?")?;
            for key in &changed {
                upsert.execute(params![key, entry_to_json(&self.archive.sessions[*key]).to_string(), next])?;
                clear.execute([key])?;
            }
            let mut confirm = tx.prepare(
                "INSERT INTO zero_period_confirmations (session_key, today_captured_at, month_captured_at, revision)
                 VALUES (?, ?, ?, ?)
                 ON CONFLICT(session_key) DO UPDATE SET
                   today_captured_at = excluded.today_captured_at,
                   month_captured_at = excluded.month_captured_at,
                   revision = excluded.revision",
            )?;
            for key in &confirmed {
                let entry = &self.archive.sessions[*key];
                let at = |kind| entry.window(kind).map(|w| ms_to_iso(w.captured_ms));
                confirm.execute(params![key, at(PeriodKind::Today), at(PeriodKind::Month), next])?;
            }
            set_metadata(&tx, "revision", &next.to_string())?;
        }
        if let Some(day) = &self.archive.pruned_day
            && stored_day.as_ref() != Some(day)
        {
            set_metadata(&tx, "pruned-day", day)?;
        }
        if let Some(month) = &self.archive.pruned_month
            && stored_month.as_ref() != Some(month)
        {
            set_metadata(&tx, "pruned-month", month)?;
        }
        tx.commit()?;
        self.revision = next;
        // A fully pruned row is a tombstone: a reload would drop it too.
        self.archive.sessions.retain(|_, entry| !entry.is_empty());
        Ok(changes)
    }

    /// Record one completed scan (upstream `store.capture`): prunes expired
    /// windows, then applies the retention rules for `scan.kind`. Call it
    /// only for a finished collection, never for a progressive preview.
    pub fn capture(&mut self, scan: &ScanRecord<'_>, now: &Stamp) -> Result<Changes> {
        self.mutate(|archive| archive.capture(scan, now))
    }

    /// Expire Today/Month observations and past days outside the 31-day
    /// window (upstream `store.read(now)`).
    pub fn prune(&mut self, now: &Stamp) -> Result<Changes> {
        self.mutate(|archive| {
            let mut changes = Changes::default();
            archive.prune(now, &mut changes);
            changes
        })
    }

    /// Replay retained sessions into the scanned periods.
    pub fn project(&self, target: ProjectTarget<'_>, now: &Stamp) -> Projection {
        self.archive.project(target, now)
    }

    /// Replay with the inherited Pi fork parents of this scan.
    pub fn project_with(
        &self,
        target: ProjectTarget<'_>,
        now: &Stamp,
        fork_parents: &std::collections::BTreeMap<String, String>,
    ) -> Projection {
        self.archive.project_with(target, now, fork_parents)
    }

    /// After a capture: link legacy Cursor CSV rows (when the cache can
    /// answer) and, on a full scan, record inherited Pi fork parents.
    /// Returns the fork parents for this scan's projection.
    pub fn link_legacy_rows(
        &mut self,
        full_all_time: Option<&tm_core::usage::Period>,
        scan_ms: i64,
        cursor_events: &CursorUsageEvents,
        omp_root: &Path,
    ) -> Result<std::collections::BTreeMap<String, String>> {
        if self.archive.has_unlinked_legacy_cursor()
            && let Some(index) = cursor_events.read()
        {
            self.mutate(|archive| archive.link_legacy_cursor(&|time, tokens| index.sessions_at(time, tokens)))?;
        }
        let Some(all_time) = full_all_time else { return Ok(Default::default()) };
        let candidates = self.archive.legacy_pi_fork_candidates(all_time, scan_ms);
        if candidates.is_empty() {
            return Ok(Default::default());
        }
        let parents = resolve_omp_fork_parents(&candidates, &all_time.sessions, omp_root);
        if !parents.is_empty() {
            self.mutate(|archive| archive.set_pi_fork_parents(&parents))?;
        }
        Ok(parents)
    }

    /// Replay retained days into native ranges.
    pub fn project_ranges(
        &self,
        ranges: &mut [RangeTarget<'_>],
        active_clients: Option<&std::collections::BTreeSet<String>>,
        now: &Stamp,
    ) {
        self.archive.project_ranges(ranges, active_clients, now)
    }

    /// Delete the database and its sidecars (`clear`). True when anything
    /// was removed.
    pub fn clear(self) -> Result<bool> {
        let path = self.path.clone();
        drop(self.conn);
        let mut removed = false;
        for suffix in ["", "-wal", "-shm"] {
            let file = PathBuf::from(format!("{}{suffix}", path.display()));
            match std::fs::remove_file(&file) {
                Ok(()) => removed = true,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::UsageSummary;
    use tm_core::usage::{Period, Session, Totals};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let dir = std::env::temp_dir().join(format!("tm-archive-{name}-{}-{nanos}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn db(&self) -> PathBuf {
            self.0.join(FILE_NAME)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    const AT: i64 = 1_789_459_200_000; // 2026-09-15T08:00:00Z

    #[test]
    fn legacy_json_archives_seed_the_store() {
        let dir = TempDir::new("legacy");
        let row = serde_json::json!({ "version": 1, "sessions": { "claude:a": {
            "client": "claude", "sessionId": "a", "capturedAt": "2026-09-01T00:00:00.000Z", "day": "2026-09-01",
            "month": "2026-09", "periods": { "allTime": { "client": "claude", "sessionId": "a", "totalTokens": 9 } }
        }}});
        // The installed app never migrated: its JSON seeds us read-only.
        let upstream_json = dir.0.join("session-usage-archive.json");
        std::fs::write(&upstream_json, row.to_string()).unwrap();
        let upstream = dir.0.join(UPSTREAM_FILE_NAME);
        let (store, seeded) = SessionUsageArchive::open_seeded(&dir.db(), Some(&upstream)).unwrap();
        assert_eq!(seeded, 1);
        assert!(upstream_json.exists(), "upstream's file is never touched");
        assert!(!upstream.exists());
        drop(store);
        // Our own legacy JSON is imported once and removed.
        let dir2 = TempDir::new("legacy-own");
        let own = legacy_json_path(&dir2.db());
        assert_eq!(own.file_name().unwrap(), "rs-session-usage-archive.json");
        std::fs::write(&own, row.to_string()).unwrap();
        let (store, seeded) = SessionUsageArchive::open_seeded(&dir2.db(), None).unwrap();
        assert_eq!((seeded, store.archive().sessions.len()), (1, 1));
        assert!(!own.exists());
    }

    fn stamp(minutes: i64) -> Stamp {
        Stamp::utc(AT + minutes * 60_000)
    }

    fn period(id: &str, tokens: u64) -> Period {
        let mut p = Period::default();
        let totals = Totals { tokens, cost_usd: tokens as f64 / 100.0, ..Default::default() };
        p.totals = totals.clone();
        p.sessions.insert(
            format!("codex:{id}"),
            Session {
                client: "codex".into(),
                session_id: id.into(),
                totals: totals.clone(),
                models: [("gpt-5".to_string(), totals)].into(),
                ..Default::default()
            },
        );
        p
    }

    fn summary(tokens: u64) -> UsageSummary {
        UsageSummary {
            today: period("one", tokens),
            month: period("one", tokens),
            all_time: period("one", tokens),
            ..Default::default()
        }
    }

    fn tokens(store: &SessionUsageArchive, kind: PeriodKind) -> Option<u64> {
        store.archive().sessions.get("codex:one").and_then(|e| e.period(kind)).map(|s| s.totals.tokens)
    }

    #[test]
    fn schema_matches_upstream_and_rows_survive_reopen() {
        let dir = TempDir::new("schema");
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        let s = summary(100);
        let changes = store.capture(&ScanRecord::summary(ScanKind::Full, &s), &stamp(0)).unwrap();
        assert!(changes.changed.contains("codex:one"));
        assert_eq!(store.revision(), 1);
        drop(store);
        let conn = Connection::open(dir.db()).unwrap();
        let meta: Vec<(String, String)> = conn
            .prepare("SELECT key, value FROM metadata ORDER BY key")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        let get = |k: &str| meta.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
        assert_eq!(get("schema-version"), Some("1"));
        assert_eq!(get("legacy-migrated"), Some("1"));
        assert_eq!(get("revision"), Some("1"));
        assert_eq!(get("pruned-day"), Some("2026-09-15"));
        let json: String = conn
            .query_row("SELECT entry_json FROM sessions WHERE session_key = 'codex:one'", [], |r| r.get(0))
            .unwrap();
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["periods"]["allTime"]["totalTokens"], 100);
        assert_eq!(value["periodWindows"]["today"]["day"], "2026-09-15");
        assert_eq!(value["periodWindows"]["allTime"]["capturedAt"], "2026-09-15T08:00:00.000Z");
        drop(conn);
        let store = SessionUsageArchive::open(&dir.db()).unwrap();
        assert_eq!(tokens(&store, PeriodKind::AllTime), Some(100));
        let mut shown = UsageSummary::default();
        store.project(ProjectTarget::summary(&mut shown), &stamp(1));
        assert_eq!(shown.all_time.totals.tokens, 100);
        assert_eq!(shown.today.totals.tokens, 100);
    }

    #[test]
    fn unchanged_scans_write_nothing() {
        let dir = TempDir::new("noop");
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        let s = summary(100);
        store.capture(&ScanRecord::summary(ScanKind::Full, &s), &stamp(0)).unwrap();
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        assert!(store.capture(&ScanRecord::summary(ScanKind::Full, &s), &stamp(1)).unwrap().is_empty());
        assert_eq!(store.revision(), 1);
    }

    #[test]
    fn an_older_capture_cannot_overwrite_a_newer_snapshot_across_handles() {
        let dir = TempDir::new("order");
        let mut first = SessionUsageArchive::open(&dir.db()).unwrap();
        let mut second = SessionUsageArchive::open(&dir.db()).unwrap();
        first.capture(&ScanRecord::summary(ScanKind::Full, &summary(100)), &stamp(0)).unwrap();
        let newer = period("one", 150);
        second
            .capture(&ScanRecord { all_time: Some(&newer), ..ScanRecord::new(ScanKind::Partial) }, &stamp(2))
            .unwrap();
        let older = period("one", 125);
        first.capture(&ScanRecord { all_time: Some(&older), ..ScanRecord::new(ScanKind::Partial) }, &stamp(1)).unwrap();
        first.refresh().unwrap();
        assert_eq!(tokens(&first, PeriodKind::AllTime), Some(150));
        // The second handle's write was absorbed before the first wrote, so
        // the earlier today/month rows are still there.
        assert_eq!(tokens(&first, PeriodKind::Today), Some(100));
        assert_eq!(first.revision(), 2);
    }

    #[test]
    fn confirmed_zeros_persist_their_clock_and_reject_a_delayed_capture() {
        let dir = TempDir::new("zero");
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        let initial = summary(500);
        store.capture(&ScanRecord::summary(ScanKind::Full, &initial), &stamp(0)).unwrap();
        let zero = UsageSummary {
            today: Period::default(),
            month: Period::default(),
            all_time: initial.all_time.clone(),
            ..Default::default()
        };
        store.capture(&ScanRecord::summary(ScanKind::Full, &zero), &stamp(1)).unwrap();
        let row = |conn: &Connection| -> (String, i64) {
            conn.query_row("SELECT entry_json, revision FROM sessions WHERE session_key = 'codex:one'", [], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap()
        };
        let before = row(&store.conn);
        let confirmed = store.capture(&ScanRecord::summary(ScanKind::Full, &zero), &stamp(3)).unwrap();
        assert!(confirmed.changed.is_empty());
        assert_eq!(confirmed.confirmed_zero.len(), 1);
        assert_eq!(row(&store.conn), before, "the session payload is not rewritten");
        drop(store);

        // A fresh handle sees the confirmation clock and rejects the late row.
        let mut delayed = SessionUsageArchive::open(&dir.db()).unwrap();
        let entry = &delayed.archive().sessions["codex:one"];
        assert_eq!(entry.window(PeriodKind::Today).unwrap().captured_ms, stamp(3).ms);
        let late = period("one", 200);
        let scan = ScanRecord { today: Some(&late), month: Some(&late), ..ScanRecord::new(ScanKind::Partial) };
        delayed.capture(&scan, &stamp(2)).unwrap();
        let reopened = SessionUsageArchive::open(&dir.db()).unwrap();
        assert_eq!(tokens(&reopened, PeriodKind::Today), Some(0));
        assert_eq!(tokens(&reopened, PeriodKind::Month), Some(0));
        assert_eq!(tokens(&reopened, PeriodKind::AllTime), Some(500));
        let newer = period("one", 300);
        delayed
            .capture(
                &ScanRecord { today: Some(&newer), month: Some(&newer), ..ScanRecord::new(ScanKind::Partial) },
                &stamp(4),
            )
            .unwrap();
        let reopened = SessionUsageArchive::open(&dir.db()).unwrap();
        assert_eq!(tokens(&reopened, PeriodKind::Today), Some(300));
        assert!(
            !has_table(&reopened.conn, "zero_period_confirmations").unwrap()
                || reopened
                    .conn
                    .query_row("SELECT COUNT(*) FROM zero_period_confirmations", [], |r| r.get::<_, i64>(0))
                    .unwrap()
                    == 0,
            "an upserted row clears its confirmation"
        );
    }

    #[test]
    fn persisted_prune_frontiers_stop_stale_writers_restoring_expired_periods() {
        let dir = TempDir::new("prune");
        let mut current = SessionUsageArchive::open(&dir.db()).unwrap();
        let mut stale = SessionUsageArchive::open(&dir.db()).unwrap();
        let old = Stamp::new(AT, "2026-09-30");
        let new = Stamp::new(AT + 86_400_000, "2026-10-01");
        current.capture(&ScanRecord::summary(ScanKind::Full, &summary(100)), &old).unwrap();
        current.prune(&new).unwrap();
        assert_eq!(tokens(&current, PeriodKind::Today), None);
        assert_eq!(tokens(&current, PeriodKind::Month), None);
        stale.capture(&ScanRecord::summary(ScanKind::Full, &summary(125)), &old.plus_ms(3_600_000)).unwrap();
        current.refresh().unwrap();
        assert_eq!(tokens(&current, PeriodKind::Today), None);
        assert_eq!(tokens(&current, PeriodKind::Month), None);
        assert_eq!(tokens(&current, PeriodKind::AllTime), Some(125));
    }

    #[test]
    fn fully_pruned_rows_are_tombstones() {
        let dir = TempDir::new("tomb");
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        let today = period("one", 100);
        store
            .capture(
                &ScanRecord { today: Some(&today), ..ScanRecord::new(ScanKind::Partial) },
                &Stamp::new(AT, "2026-09-15"),
            )
            .unwrap();
        // Past the 31-day window, so the ended Today is not kept as a day.
        store.prune(&Stamp::new(AT + 35 * 86_400_000, "2026-10-20")).unwrap();
        assert!(store.archive().sessions.is_empty());
        assert!(SessionUsageArchive::open(&dir.db()).unwrap().archive().sessions.is_empty());
    }

    #[test]
    fn malformed_rows_are_skipped_and_clear_removes_sidecars() {
        let dir = TempDir::new("clear");
        let mut store = SessionUsageArchive::open(&dir.db()).unwrap();
        store.capture(&ScanRecord::summary(ScanKind::Full, &summary(100)), &stamp(0)).unwrap();
        store.conn.execute("INSERT INTO sessions VALUES ('bad:row', '{not json', 9)", []).unwrap();
        store.conn.execute("INSERT INTO sessions VALUES ('codex:empty', '{}', 9)", []).unwrap();
        let reopened = SessionUsageArchive::open(&dir.db()).unwrap();
        assert_eq!(reopened.archive().sessions.len(), 1);
        drop(store);
        assert!(reopened.clear().unwrap());
        assert!(!dir.db().exists());
        assert!(!PathBuf::from(format!("{}-wal", dir.db().display())).exists());
    }

    #[test]
    fn seeds_once_from_a_read_only_upstream_archive() {
        let dir = TempDir::new("seed");
        let upstream = dir.0.join(UPSTREAM_FILE_NAME);
        {
            let mut up = SessionUsageArchive::open(&upstream).unwrap();
            up.capture(&ScanRecord::summary(ScanKind::Full, &summary(100)), &stamp(0)).unwrap();
            // Upstream's own extra fields must not break parsing.
            up.conn
                .execute(
                    "INSERT INTO sessions VALUES ('claude:x', ?, 1)",
                    [r#"{"client":"claude","sessionId":"x","capturedAt":"2026-09-15T08:00:00.000Z","day":"2026-09-15","month":"2026-09","periodWindows":{"allTime":{"capturedAt":"2026-09-15T08:00:00.000Z"}},"periods":{"allTime":{"client":"claude","sessionId":"x","totalTokens":7,"costUsd":0.07,"promptCache":{"ttlSeconds":300},"turnEnded":true,"models":{"opus":7}}}}"#],
                )
                .unwrap();
        }
        let upstream_bytes = std::fs::read(&upstream).unwrap();
        let (store, seeded) = SessionUsageArchive::open_seeded(&dir.db(), Some(&upstream)).unwrap();
        assert_eq!(seeded, 2);
        assert_eq!(tokens(&store, PeriodKind::AllTime), Some(100));
        assert_eq!(store.archive().sessions["claude:x"].period(PeriodKind::AllTime).unwrap().totals.tokens, 7);
        drop(store);
        assert_eq!(std::fs::read(&upstream).unwrap(), upstream_bytes, "upstream file untouched");
        let (_, again) = SessionUsageArchive::open_seeded(&dir.db(), Some(&upstream)).unwrap();
        assert_eq!(again, 0);
    }

    #[test]
    fn stamps_use_the_given_timezone_calendar() {
        let tz = chrono::FixedOffset::east_opt(9 * 3600).unwrap();
        let at = tz.timestamp_millis_opt(AT + 16 * 3_600_000).unwrap(); // 2026-09-16T00:00+09:00
        let s = stamp_at(&at);
        assert_eq!((s.day.as_str(), s.month.as_str()), ("2026-09-16", "2026-09"));
    }

    #[test]
    fn in_memory_copy_never_writes_its_source() {
        let dir = TempDir::new("memcopy");
        let own = dir.0.join(FILE_NAME);
        {
            let mut store = SessionUsageArchive::open(&own).unwrap();
            store.capture(&ScanRecord::summary(ScanKind::Full, &summary(100)), &stamp(0)).unwrap();
        }
        let before = std::fs::read(&own).unwrap();
        let (mut copy, seeded) = SessionUsageArchive::open_in_memory(&[own.as_path()]).unwrap();
        assert!(seeded > 0);
        copy.capture(&ScanRecord::summary(ScanKind::Full, &summary(250)), &stamp(1)).unwrap();
        drop(copy);
        assert_eq!(std::fs::read(&own).unwrap(), before);
        assert!(!dir.0.join(":memory:").exists());
    }
}
