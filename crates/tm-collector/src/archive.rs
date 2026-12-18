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
//! Not ported: the legacy `session-usage-archive.json` migration (the Rust
//! store starts directly in SQLite and is marked `legacy-migrated`).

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

/// The Rust app's archive file in the shared data directory.
pub const FILE_NAME: &str = "rs-session-usage-archive.sqlite";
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
        if let Some(dir) = path.parent() {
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
        let Some(upstream) = upstream.filter(|p| p.exists()) else { return Ok((store, 0)) };
        if store.revision > 0 || metadata(&store.conn, "seeded-from")?.is_some() {
            return Ok((store, 0));
        }
        let source =
            Connection::open_with_flags(upstream, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .with_context(|| format!("open {} read-only", upstream.display()))?;
        let version = metadata(&source, "schema-version")?;
        if version.and_then(|v| v.parse::<i64>().ok()) != Some(DATABASE_VERSION)
            || metadata(&source, "legacy-migrated")?.as_deref() != Some("1")
        {
            return Ok((store, 0));
        }
        let seed = load_archive(&source)?;
        drop(source);
        let count = seed.sessions.len();
        let tx = store.conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stored_revision(&tx)? == 0 {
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
            set_metadata(&tx, "seeded-from", &upstream.display().to_string())?;
            tx.commit()?;
            store.reload()?;
            Ok((store, count))
        } else {
            tx.commit()?;
            store.reload()?;
            Ok((store, 0))
        }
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
}
