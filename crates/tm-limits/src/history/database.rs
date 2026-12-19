//! The quota history SQLite store (upstream `historyDatabase.js`): schema,
//! interval compression, daily summaries, multi-observer merge rules,
//! interruptions, alias/backend adoption, retention and the chart query.
//!
//! Runs on the history worker thread only. Daily totals and detailed
//! observations commit together; retention cannot erase a detail that has
//! not already contributed to its daily summary.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Duration;
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params, types::Value as SqlValue};
use serde::Serialize;
use tm_core::limits::LimitWindow;
use tm_core::limits::util::sha256_hex;

use super::identity::{Action, Adoption, WindowPoint};
use super::model::{
    Coverage, Distribution, Grain, Point, RunCoverage, day_key, day_string, distribution, hour_start, local_midnight,
    local_time, observation_points, parse_day, retention_start, same_cycle, trend_bounds,
};

/// Independent flags: an ordinary interruption must still break the visible
/// curve even when the same interval also lost its allowance.
pub const BREAK_INTERRUPTED: i64 = 1;
pub const BREAK_ALLOWANCE_MISSING: i64 = 2;
/// Providers round used percentages; observers can disagree by under a point.
const JITTER_PP: f64 = 1.0;
/// Detailed observations: the last 180 local days, including today.
pub const DETAIL_DAYS: i64 = 180;
/// Daily summaries: the last 730 local days.
pub const SUMMARY_DAYS: i64 = 730;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS streams (
  id TEXT PRIMARY KEY, account TEXT NOT NULL, source TEXT NOT NULL DEFAULT '',
  guarded INTEGER NOT NULL DEFAULT 0, failed INTEGER NOT NULL DEFAULT 0
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS streams_account ON streams(account);
CREATE TABLE IF NOT EXISTS runs (
  id INTEGER PRIMARY KEY, stream TEXT NOT NULL REFERENCES streams(id) ON DELETE CASCADE,
  at INTEGER NOT NULL, until INTEGER NOT NULL, value REAL NOT NULL, unit TEXT NOT NULL,
  balance INTEGER NOT NULL, reset INTEGER, interval INTEGER NOT NULL, break_after INTEGER NOT NULL DEFAULT 0,
  uncertain_before INTEGER NOT NULL DEFAULT 0, uncertain_until INTEGER
);
CREATE INDEX IF NOT EXISTS runs_stream_until ON runs(stream, until);
CREATE TABLE IF NOT EXISTS coverage (
  run INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE, hour INTEGER NOT NULL,
  at INTEGER NOT NULL, until INTEGER NOT NULL, samples INTEGER NOT NULL, max_gap INTEGER NOT NULL,
  PRIMARY KEY(run, hour)
) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS coverage_until ON coverage(until);
CREATE TABLE IF NOT EXISTS daily (
  stream TEXT NOT NULL REFERENCES streams(id) ON DELETE CASCADE, day TEXT NOT NULL,
  value REAL, observations INTEGER NOT NULL DEFAULT 0, uncertain INTEGER NOT NULL DEFAULT 0,
  unallocated REAL NOT NULL DEFAULT 0, resets INTEGER NOT NULL DEFAULT 0,
  first_at INTEGER, last_at INTEGER, first_value REAL, last_value REAL,
  PRIMARY KEY(stream, day)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS history_origins (
  stream TEXT NOT NULL REFERENCES streams(id) ON DELETE CASCADE, source TEXT NOT NULL,
  at INTEGER NOT NULL, PRIMARY KEY(stream, source)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS history_run_sources (
  run INTEGER NOT NULL REFERENCES runs(id) ON DELETE CASCADE, source TEXT NOT NULL,
  first_at INTEGER NOT NULL, last_at INTEGER NOT NULL, samples INTEGER NOT NULL,
  PRIMARY KEY(run, source)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS run_basis (
  run INTEGER PRIMARY KEY REFERENCES runs(id) ON DELETE CASCADE, basis TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS history_adoptions (
  legacy TEXT PRIMARY KEY, canonical TEXT NOT NULL
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS history_pending_interruptions (
  stream TEXT NOT NULL REFERENCES streams(id) ON DELETE CASCADE, source TEXT NOT NULL,
  reason INTEGER NOT NULL, at INTEGER NOT NULL, day TEXT NOT NULL,
  PRIMARY KEY(stream, source, reason)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS rs_meta (key TEXT PRIMARY KEY, value TEXT NOT NULL) WITHOUT ROWID;
PRAGMA user_version = 1;";

/// Upstream tables, in foreign-key order (for the one-time seed).
const SEED_TABLES: [&str; 9] = [
    "streams",
    "runs",
    "coverage",
    "daily",
    "history_origins",
    "history_run_sources",
    "run_basis",
    "history_adoptions",
    "history_pending_interruptions",
];

#[derive(Debug, Clone)]
struct RunRow {
    id: i64,
    at: i64,
    until: i64,
    value: f64,
    unit: String,
    balance: bool,
    reset: Option<i64>,
    interval: i64,
    break_after: i64,
    uncertain_before: bool,
    uncertain_until: Option<i64>,
    basis: Option<String>,
}

const RUN_COLUMNS: &str = "r.id, r.at, r.until, r.value, r.unit, r.balance, r.reset, r.interval, r.break_after, \
     r.uncertain_before, r.uncertain_until, b.basis";

fn run_row(row: &Row) -> rusqlite::Result<RunRow> {
    Ok(RunRow {
        id: row.get(0)?,
        at: row.get(1)?,
        until: row.get(2)?,
        value: row.get(3)?,
        unit: row.get(4)?,
        balance: row.get::<_, i64>(5)? != 0,
        reset: row.get(6)?,
        interval: row.get(7)?,
        break_after: row.get(8)?,
        uncertain_before: row.get::<_, i64>(9)? != 0,
        uncertain_until: row.get(10)?,
        basis: row.get(11)?,
    })
}

/// `pointOf(run)`.
fn point_of(run: &RunRow) -> Point {
    Point {
        at: run.until,
        value: run.value,
        unit: run.unit.clone(),
        balance: run.balance,
        basis: run.basis.clone(),
        reset: run.reset,
        interval: run.interval,
        // A compressed owner interval may continue past a competing conflict.
        // Its latest successful endpoint is a recovered accounting baseline.
        uncertain_until: run.uncertain_until.filter(|u| *u >= run.until),
        ..Default::default()
    }
}

struct Head {
    source: String,
    failed: bool,
}

struct TailRef {
    id: i64,
    until: i64,
    stream: String,
}

#[derive(Debug, Clone)]
struct DailyRow {
    day: String,
    value: Option<f64>,
    observations: i64,
    uncertain: bool,
    unallocated: f64,
    resets: i64,
    first_at: Option<i64>,
    last_at: Option<i64>,
    first_value: Option<f64>,
    last_value: Option<f64>,
}

fn daily_row(row: &Row) -> rusqlite::Result<DailyRow> {
    Ok(DailyRow {
        day: row.get("day")?,
        value: row.get("value")?,
        observations: row.get("observations")?,
        uncertain: row.get::<_, i64>("uncertain")? != 0,
        unallocated: row.get("unallocated")?,
        resets: row.get("resets")?,
        first_at: row.get("first_at")?,
        last_at: row.get("last_at")?,
        first_value: row.get("first_value")?,
        last_value: row.get("last_value")?,
    })
}

fn gap_limit(a: i64, b: i64) -> f64 {
    a.max(b) as f64 * 2.5
}

/// The query's date range.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct HistoryRange {
    pub grain: Grain,
    /// Local `YYYY-MM-DD`.
    pub day: String,
}

impl HistoryRange {
    /// The default: daily buckets ending today.
    pub fn today(now: i64) -> Self {
        HistoryRange { grain: Grain::Day, day: day_key(now) }
    }
}

/// A window to read (stream id plus what the result echoes back).
#[derive(Debug, Clone)]
pub struct QueryEntry {
    pub id: String,
    pub key: String,
    pub window: LimitWindow,
    pub provider: String,
    pub unit: String,
    pub balance: bool,
}

/// One window's history.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowHistory {
    pub key: String,
    pub window: LimitWindow,
    pub unit: String,
    pub balance: bool,
    /// Trend observations of the current cycle (or the last 14 days).
    pub points: Vec<Point>,
    /// Daily (or hourly) consumption buckets; absent when the read failed.
    pub distribution: Option<Distribution>,
    pub summary_only: bool,
}

/// The read API result (`query`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryQuery {
    pub persistent: bool,
    pub range: HistoryRange,
    pub detail_since: Option<i64>,
    pub since: Option<i64>,
    pub windows: Vec<WindowHistory>,
}

/// A run row with one coverage part (`part_at`, `part_until`, samples, max gap).
type ReplayRow = (RunRow, Option<i64>, Option<i64>, Option<i64>, Option<i64>);

struct Event {
    stream: String,
    source: String,
    point: Point,
    interruption: Option<i64>,
    failed: bool,
}

struct Span {
    stream: String,
    at: i64,
    until: i64,
}

pub type ErrorSink = Box<dyn Fn(&str) + Send>;

/// The database handle. Falls back to memory (non-persistent) when the file
/// cannot be opened; the file is then preserved untouched.
pub struct HistoryDatabase {
    conn: Connection,
    persistent: bool,
    save_failed: bool,
    maintained_day: String,
    on_error: ErrorSink,
}

fn prepare_file(path: &Path) -> Result<()> {
    if let Some(dir) = path.parent() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)?;
        }
        #[cfg(not(unix))]
        std::fs::create_dir_all(dir)?;
    }
    let mut open = std::fs::OpenOptions::new();
    open.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    let file = open.open(path).context("Quota history could not be opened")?;
    if !file.metadata()?.is_file() {
        bail!("Quota history must be a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

fn open_connection(location: Option<&Path>) -> Result<Connection> {
    let conn = match location {
        Some(path) => Connection::open(path)?,
        None => Connection::open_in_memory()?,
    };
    let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version != 0 && version != 1 {
        bail!("Unsupported quota history database");
    }
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", 2000)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "synchronous", "FULL")?;
    conn.pragma_update(None, "auto_vacuum", "INCREMENTAL")?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

impl HistoryDatabase {
    /// Open (or create) the store at `path`; `None` opens in memory.
    pub fn open(path: Option<&Path>, on_error: ErrorSink) -> Self {
        let opened = match path {
            Some(path) => prepare_file(path).and_then(|_| open_connection(Some(path))),
            None => open_connection(None),
        };
        match opened {
            Ok(conn) => HistoryDatabase {
                conn,
                persistent: path.is_some(),
                save_failed: false,
                maintained_day: String::new(),
                on_error,
            },
            Err(error) => {
                on_error(&error.to_string());
                let conn = open_connection(None).expect("in-memory SQLite");
                HistoryDatabase { conn, persistent: false, save_failed: false, maintained_day: String::new(), on_error }
            }
        }
    }

    pub fn is_persistent(&self) -> bool {
        self.persistent
    }

    /// Seed this (empty) store once from the upstream app's
    /// `limits-history.sqlite`, opened read-only and never written.
    /// Returns the number of seeded streams.
    pub fn seed_from(&mut self, upstream: &Path) -> Result<usize> {
        if !self.persistent || !upstream.exists() {
            return Ok(0);
        }
        let seeded: Option<String> =
            self.conn.query_row("SELECT value FROM rs_meta WHERE key = 'seeded-from'", [], |r| r.get(0)).optional()?;
        let streams: i64 = self.conn.query_row("SELECT COUNT(*) FROM streams", [], |r| r.get(0))?;
        if seeded.is_some() || streams > 0 {
            return Ok(0);
        }
        let source =
            Connection::open_with_flags(upstream, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .with_context(|| format!("open {} read-only", upstream.display()))?;
        let version: i64 = source.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if version != 1 {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        for table in SEED_TABLES {
            let exists: Option<String> = source
                .query_row("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?", [table], |r| r.get(0))
                .optional()?;
            if exists.is_none() {
                continue;
            }
            let upstream_columns: HashSet<String> = {
                let mut stmt = source.prepare(&format!("PRAGMA table_info({table})"))?;
                stmt.query_map([], |r| r.get::<_, String>(1))?.collect::<rusqlite::Result<_>>()?
            };
            let columns: Vec<String> = {
                let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
                stmt.query_map([], |r| r.get::<_, String>(1))?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|c| upstream_columns.contains(c))
                    .collect()
            };
            let list = columns.join(", ");
            let marks = vec!["?"; columns.len()].join(", ");
            let mut select = source.prepare(&format!("SELECT {list} FROM {table}"))?;
            let mut insert = tx.prepare(&format!("INSERT OR IGNORE INTO {table} ({list}) VALUES ({marks})"))?;
            let mut rows = select.query([])?;
            while let Some(row) = rows.next()? {
                let values: Vec<SqlValue> = (0..columns.len()).map(|i| row.get(i)).collect::<rusqlite::Result<_>>()?;
                insert.execute(rusqlite::params_from_iter(values))?;
            }
        }
        tx.execute("INSERT OR REPLACE INTO rs_meta VALUES ('seeded-from', ?)", [upstream.display().to_string()])?;
        let count: i64 = tx.query_row("SELECT COUNT(*) FROM streams", [], |r| r.get(0))?;
        tx.commit()?;
        Ok(count as usize)
    }

    // -- statements -------------------------------------------------------

    fn latest(&self, stream: &str) -> Result<Option<RunRow>> {
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM runs r LEFT JOIN run_basis b ON b.run = r.id WHERE r.stream = ? ORDER BY r.until DESC LIMIT 1"
        );
        Ok(self.conn.prepare_cached(&sql)?.query_row([stream], run_row).optional()?)
    }

    fn stream_insert(&self, id: &str, account: &str) -> Result<()> {
        self.conn.prepare_cached("INSERT OR IGNORE INTO streams(id, account) VALUES (?, ?)")?.execute([id, account])?;
        Ok(())
    }

    fn head_for(&self, id: &str) -> Result<Option<Head>> {
        Ok(self
            .conn
            .prepare_cached("SELECT source, failed FROM streams WHERE id = ?")?
            .query_row([id], |r| Ok(Head { source: r.get(0)?, failed: r.get::<_, i64>(1)? != 0 }))
            .optional()?)
    }

    /// streams.guarded is a retired column: observers are merged by time.
    fn set_head(&self, source: &str, id: &str) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE streams SET source = ?, guarded = 0, failed = 0 WHERE id = ?")?
            .execute([source, id])?;
        Ok(())
    }

    fn origin_for(&self, stream: &str, source: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT at FROM history_origins WHERE stream = ? AND source = ?")?
            .query_row([stream, source], |r| r.get(0))
            .optional()?)
    }

    fn note_origin(&self, stream: &str, source: &str, at: i64) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO history_origins VALUES (?, ?, ?) ON CONFLICT(stream, source) DO UPDATE SET at = excluded.at",
            )?
            .execute(params![stream, source, at])?;
        Ok(())
    }

    fn note_source(&self, run: i64, source: &str, at: i64) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO history_run_sources VALUES (?, ?, ?, ?, 1)
                 ON CONFLICT(run, source) DO UPDATE SET last_at = excluded.last_at, samples = samples + 1",
            )?
            .execute(params![run, source, at, at])?;
        Ok(())
    }

    fn break_run(&self, id: i64) -> Result<()> {
        self.conn
            .prepare_cached("UPDATE runs SET break_after = break_after | ? WHERE id = ?")?
            .execute(params![BREAK_INTERRUPTED, id])?;
        Ok(())
    }

    fn mark_failed(&self, stream: &str) -> Result<()> {
        self.conn.prepare_cached("UPDATE streams SET failed = 1 WHERE id = ?")?.execute([stream])?;
        Ok(())
    }

    fn adopted(&self, id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM history_adoptions WHERE legacy = ?")?
            .query_row([id], |_| Ok(()))
            .optional()?
            .is_some())
    }

    fn fail_account(&self, account: &str, source: &str) -> Result<Vec<TailRef>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT r.id, r.until, s.id AS stream FROM streams s
             JOIN runs r ON r.id = (SELECT id FROM runs WHERE stream = s.id ORDER BY until DESC LIMIT 1)
             WHERE s.account = ? AND s.source = ?",
        )?;
        let rows = stmt
            .query_map([account, source], |r| Ok(TailRef { id: r.get(0)?, until: r.get(1)?, stream: r.get(2)? }))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn day_with_last_at(&self, stream: &str, last_at: i64) -> Result<Option<String>> {
        Ok(self
            .conn
            .prepare_cached("SELECT day FROM daily WHERE stream = ? AND last_at = ?")?
            .query_row(params![stream, last_at], |r| r.get(0))
            .optional()?)
    }

    fn daily_unknown(&self, stream: &str, day: &str) -> Result<()> {
        self.conn
            .prepare_cached(
                "INSERT INTO daily(stream, day, uncertain) VALUES (?, ?, 1) ON CONFLICT(stream, day) DO UPDATE SET uncertain = 1",
            )?
            .execute([stream, day])?;
        Ok(())
    }

    // -- recording --------------------------------------------------------

    fn mark_unknown_days(&self, stream: &str, from: &str, until: &str, now: i64) -> Result<()> {
        let (first, last) = if from <= until { (from, until) } else { (until, from) };
        let floor = day_key(retention_start(now, SUMMARY_DAYS));
        let start = if first < floor.as_str() { floor.as_str() } else { first };
        let (Some(mut date), Some(_)) = (parse_day(start), parse_day(last)) else { return Ok(()) };
        loop {
            let key = day_string(date);
            if key.as_str() > last {
                break;
            }
            self.daily_unknown(stream, &key)?;
            date += Duration::days(1);
        }
        Ok(())
    }

    fn note_daily(
        &self,
        stream: &str,
        previous: Option<&Point>,
        point: &Point,
        interruption: i64,
        now: i64,
        ambiguous: bool,
    ) -> Result<()> {
        let day = point.collected_day.clone().unwrap_or_else(|| day_key(point.at));
        let previous_day = match previous {
            Some(prev) => {
                let saved = if point.collected_day.is_some() { self.day_with_last_at(stream, prev.at)? } else { None };
                Some(saved.unwrap_or_else(|| day_key(prev.at)))
            }
            None => None,
        };
        self.conn
            .prepare_cached(
                "INSERT INTO daily(stream, day, observations, first_at, last_at, first_value, last_value)
                 VALUES (?, ?, 1, ?, ?, ?, ?) ON CONFLICT(stream, day) DO UPDATE SET observations = observations + 1,
                 last_at = excluded.last_at, last_value = excluded.last_value",
            )?
            .execute(params![stream, day, point.at, point.at, point.value, point.value])?;
        let (Some(previous), Some(previous_day)) = (previous, previous_day) else { return Ok(()) };
        let cycle = same_cycle(previous, point);
        let reset = !ambiguous && !cycle;
        let allowance_recovered = interruption == BREAK_ALLOWANCE_MISSING && cycle;
        let comparable = cycle && (previous.uncertain_until.is_none() || allowance_recovered);
        let covered = point.covered_from == Some(previous.at);
        let span = if covered { point.max_gap.unwrap_or(0) } else { point.at - previous.at };
        let gap = ambiguous || interruption != 0 || span as f64 > gap_limit(previous.interval, point.interval);
        let delta = if reset || (ambiguous && !cycle) {
            0.0
        } else {
            (if point.balance { previous.value - point.value } else { point.value - previous.value }).max(0.0)
        };
        let cross_day = previous_day != day;
        if !reset && (!gap || comparable || (covered && delta == 0.0 && cycle)) && !cross_day {
            self.conn
                .prepare_cached("UPDATE daily SET value = COALESCE(value, 0) + ? WHERE stream = ? AND day = ?")?
                .execute(params![delta, stream, day])?;
        }
        if reset || gap || (cross_day && delta > 0.0) {
            self.mark_unknown_days(stream, &previous_day, &day, now)?;
        }
        let unallocated = if !reset && (cross_day || (gap && !comparable)) { delta } else { 0.0 };
        self.conn
            .prepare_cached(
                "UPDATE daily SET unallocated = unallocated + ?, resets = resets + ? WHERE stream = ? AND day = ?",
            )?
            .execute(params![unallocated, if reset { 1 } else { 0 }, stream, day])?;
        Ok(())
    }

    fn interrupt(
        &self,
        stream: &str,
        tail_id: i64,
        tail_until: i64,
        point: &Point,
        now: i64,
        reason: i64,
    ) -> Result<()> {
        self.conn
            .prepare_cached(
                "UPDATE runs SET break_after = break_after | ?, uncertain_until = MAX(COALESCE(uncertain_until, until), ?) WHERE id = ?",
            )?
            .execute(params![reason, point.at, tail_id])?;
        let previous_day =
            if point.collected_day.is_some() { self.day_with_last_at(stream, tail_until)? } else { None };
        let from = previous_day.unwrap_or_else(|| day_key(tail_until));
        let to = point.collected_day.clone().unwrap_or_else(|| day_key(point.at));
        self.mark_unknown_days(stream, &from, &to, now)
    }

    fn record_actions(&self, actions: &[Action], now: i64) -> Result<()> {
        let floor = retention_start(now, SUMMARY_DAYS);
        let detail_floor = retention_start(now, DETAIL_DAYS);
        for action in actions {
            let source = action.source.as_str();
            if action.failed {
                for row in self.fail_account(&action.account, source)? {
                    self.break_run(row.id)?;
                    self.mark_failed(&row.stream)?;
                }
                continue;
            }
            if let Some(snapshot_at) = action.snapshot_at {
                if snapshot_at < floor || snapshot_at > now + 60_000 {
                    continue;
                }
                let present: HashSet<&str> = action.windows.iter().map(|w| w.id.as_str()).collect();
                for tail in self.fail_account(&action.account, source)? {
                    let origin = self.origin_for(&tail.stream, source)?;
                    if present.contains(tail.stream.as_str())
                        || snapshot_at <= tail.until
                        || origin.is_some_and(|o| snapshot_at <= o)
                    {
                        continue;
                    }
                    self.note_origin(&tail.stream, source, snapshot_at)?;
                    let point = Point { at: snapshot_at, ..Default::default() };
                    self.interrupt(&tail.stream, tail.id, tail.until, &point, now, BREAK_INTERRUPTED)?;
                    self.mark_failed(&tail.stream)?;
                }
            }
            for WindowPoint { id, point } in &action.windows {
                self.record_point(&action.account, source, id, point, now, floor, detail_floor)?;
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn record_point(
        &self,
        account: &str,
        source: &str,
        id: &str,
        point: &Point,
        now: i64,
        floor: i64,
        detail_floor: i64,
    ) -> Result<()> {
        if point.at < floor || point.at > now + 60_000 {
            return Ok(());
        }
        if self.origin_for(id, source)?.is_some_and(|o| point.at <= o) {
            return Ok(());
        }
        if point.missing {
            if let Some(tail) = self.latest(id)?
                && point.at > tail.until
            {
                let head = self.head_for(id)?.unwrap_or(Head { source: String::new(), failed: false });
                // The owner stays current through ignored rounding readings.
                let owner_seen = tail.until.max(self.origin_for(id, &head.source)?.unwrap_or(0));
                let healthy =
                    !head.failed && (point.at - owner_seen) as f64 <= gap_limit(tail.interval, point.interval);
                if head.source != source && healthy {
                    return Ok(());
                }
                self.note_origin(id, source, point.at)?;
                self.interrupt(id, tail.id, tail.until, point, now, BREAK_ALLOWANCE_MISSING)?;
                // The accepted replacement owns subsequent missing/failure reports.
                self.set_head(source, id)?;
                self.mark_failed(id)?;
            }
            return Ok(());
        }
        self.stream_insert(id, account)?;
        self.note_origin(id, source, point.at)?;
        let tail = self.latest(id)?;
        let head = self.head_for(id)?.unwrap_or(Head { source: String::new(), failed: false });
        let previous = tail.as_ref().map(point_of);
        let missing_basis_only = previous.as_ref().is_some_and(|prev| {
            prev.basis.is_some()
                && point.basis.is_none()
                && same_cycle(prev, &Point { basis: prev.basis.clone(), ..point.clone() })
        });
        // Every observer reads the same upstream quota. Merge them by
        // observation time: an older or same-time reading adds nothing.
        if let (Some(tail), Some(prev)) = (&tail, &previous)
            && point.at <= tail.until
        {
            if point.at == tail.until && tail.value == point.value && same_cycle(prev, point) {
                self.note_source(tail.id, source, point.at)?;
            }
            return Ok(());
        }
        let switched = tail.is_some() && head.source != source;
        let consistent = previous.as_ref().is_none_or(|prev| same_cycle(prev, point));
        let owner_seen = if switched { self.origin_for(id, &head.source)? } else { None };
        let current = match (owner_seen, &tail) {
            (Some(seen), Some(tail)) => {
                !head.failed && (point.at - seen) as f64 <= gap_limit(tail.interval, point.interval)
            }
            _ => false,
        };
        // Another observer's reading without the allowance adds nothing while
        // the merged series is current.
        if switched && current && missing_basis_only {
            return Ok(());
        }
        let basis_returned = previous.as_ref().is_some_and(|prev| {
            prev.basis.is_none()
                && point.basis.is_some()
                && same_cycle(&Point { basis: point.basis.clone(), ..prev.clone() }, point)
        });
        let mut baseline = false;
        if let Some(prev) = &previous
            && !consistent
            && !missing_basis_only
            && !basis_returned
        {
            // A lagging observer still reporting a passed deadline: a late
            // report, not a new cycle.
            if let (Some(pr), Some(r)) = (prev.reset, point.reset)
                && pr - r > 1000
                && r <= point.at
            {
                return Ok(());
            }
            // Within one deadline, a used percentage dipping by less than a
            // point is rounding jitter or a stale observer, not a reset.
            if point.reset.is_some()
                && point.unit == "pp"
                && prev.value - point.value < JITTER_PP
                && same_cycle(prev, &Point { value: prev.value, ..point.clone() })
            {
                if !switched {
                    self.set_head(source, id)?;
                }
                return Ok(());
            }
            let later_deadline = matches!((prev.reset, point.reset), (Some(pr), Some(r)) if r - pr > 1000);
            if switched && !later_deadline {
                if current {
                    return Ok(());
                }
                baseline = true;
            }
        }
        let basis_changed =
            tail.as_ref().is_some_and(|t| t.basis.as_deref().unwrap_or("") != point.basis.as_deref().unwrap_or(""));
        let ambiguous = point.uncertain_before || basis_changed || baseline;
        self.note_daily(
            id,
            previous.as_ref(),
            point,
            tail.as_ref().map(|t| t.break_after).unwrap_or(0),
            now,
            ambiguous,
        )?;
        let extend = match (&tail, &previous) {
            (Some(tail), Some(prev)) => {
                let covered = point.covered_from == Some(prev.at);
                let span = if covered { point.max_gap.unwrap_or(0) } else { point.at - prev.at };
                !ambiguous
                    && (tail.break_after == 0 || covered)
                    && tail.value == point.value
                    && tail.reset == point.reset
                    && tail.interval == point.interval
                    && consistent
                    && span as f64 <= point.interval as f64 * 2.5
            }
            _ => false,
        };
        let run = if extend {
            let run = tail.as_ref().unwrap().id;
            self.conn.prepare_cached("UPDATE runs SET until = ? WHERE id = ?")?.execute(params![point.at, run])?;
            run
        } else {
            self.conn
                .prepare_cached(
                    "INSERT INTO runs(stream, at, until, value, unit, balance, reset, interval) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )?
                .execute(params![
                    id,
                    point.at,
                    point.at,
                    point.value,
                    point.unit,
                    point.balance as i64,
                    point.reset,
                    point.interval
                ])?;
            let run = self.conn.last_insert_rowid();
            if let Some(basis) = &point.basis {
                self.conn.prepare_cached("INSERT INTO run_basis VALUES (?, ?)")?.execute(params![run, basis])?;
            }
            if ambiguous {
                self.conn.prepare_cached("UPDATE runs SET uncertain_before = 1 WHERE id = ?")?.execute([run])?;
            }
            run
        };
        self.note_source(run, source, point.at)?;
        self.set_head(source, id)?;
        let samples = point.samples.unwrap_or(1);
        if point.at >= detail_floor {
            let gap = if point.covered_from.is_some() {
                point.max_gap.unwrap_or(0)
            } else {
                previous.as_ref().map(|p| point.at - p.at).unwrap_or(0)
            };
            self.conn
                .prepare_cached(
                    "INSERT INTO coverage VALUES (?, ?, ?, ?, 1, 0) ON CONFLICT(run, hour) DO UPDATE SET
                     until = excluded.until, samples = samples + 1, max_gap = MAX(max_gap, ?)",
                )?
                .execute(params![run, hour_start(point.at), point.at, point.at, gap])?;
            if samples > 1 || point.max_gap.unwrap_or(0) != 0 {
                self.conn
                    .prepare_cached(
                        "UPDATE coverage SET samples = samples + ?, max_gap = MAX(max_gap, ?) WHERE run = ? AND hour = ?",
                    )?
                    .execute(params![(samples - 1).max(0), point.max_gap.unwrap_or(0), run, hour_start(point.at)])?;
            }
        }
        if samples > 1 {
            let day = point.collected_day.clone().unwrap_or_else(|| day_key(point.at));
            self.conn
                .prepare_cached("UPDATE daily SET observations = observations + ? WHERE stream = ? AND day = ?")?
                .execute(params![samples - 1, id, day])?;
            self.conn
                .prepare_cached("UPDATE history_run_sources SET samples = samples + ? WHERE run = ? AND source = ?")?
                .execute(params![samples - 1, run, source])?;
        }
        if point.break_after != 0 {
            // Adoption replays this saved break; the owner's failure state is
            // restored only after replay, since the failure itself is undated.
            match point.uncertain_until {
                None => {
                    self.conn
                        .prepare_cached("UPDATE runs SET break_after = break_after | ? WHERE id = ?")?
                        .execute(params![point.break_after, run])?;
                }
                Some(until) => {
                    self.conn
                        .prepare_cached(
                            "UPDATE runs SET break_after = break_after | ?,
                             uncertain_until = MAX(COALESCE(uncertain_until, ?), ?) WHERE id = ?",
                        )?
                        .execute(params![point.break_after, until, until, run])?;
                }
            }
        }
        Ok(())
    }

    /// Window ids cannot be recovered from an account hash alone. Keep only
    /// the first interruption of each kind for unadopted streams until a
    /// quota returns; replay it with the readings.
    fn remember_interruptions(&self, actions: &[Action], mappings: &[Adoption], now: i64) -> Result<()> {
        for action in actions {
            let Some(legacy) = &action.legacy else { continue };
            let at = if action.failed { now } else { action.snapshot_at.unwrap_or(i64::MIN) };
            if at < retention_start(now, SUMMARY_DAYS) || at > now + 60_000 {
                continue;
            }
            for tail in self.fail_account(&legacy.account, &legacy.source)? {
                if self.adopted(&tail.stream)? {
                    continue;
                }
                let mapping = mappings.iter().find(|m| m.legacy.contains(&tail.stream));
                let window = mapping.and_then(|m| action.windows.iter().find(|w| w.id == m.id));
                if window.is_some_and(|w| !w.point.missing) {
                    continue;
                }
                let origin = self.origin_for(&tail.stream, &legacy.source)?;
                if !action.failed && (at <= tail.until || origin.is_some_and(|o| at <= o)) {
                    continue;
                }
                let reason = if action.failed {
                    0
                } else if window.is_some() {
                    BREAK_ALLOWANCE_MISSING
                } else {
                    BREAK_INTERRUPTED
                };
                self.conn
                    .prepare_cached(
                        "INSERT INTO history_pending_interruptions VALUES (?, ?, ?, ?, ?)
                         ON CONFLICT(stream, source, reason) DO NOTHING",
                    )?
                    .execute(params![tail.stream, legacy.source, reason, at, day_key(at)])?;
            }
        }
        Ok(())
    }

    fn prune(&self, now: i64) -> Result<()> {
        if self.maintained_day == day_key(now) {
            return Ok(());
        }
        let detail_start = retention_start(now, DETAIL_DAYS);
        let summary_start = retention_start(now, SUMMARY_DAYS);
        self.conn.execute("DELETE FROM daily WHERE day < ?", [day_key(summary_start)])?;
        self.conn.execute("DELETE FROM coverage WHERE until < ?", [detail_start])?;
        // Keep one last actual reading for gap/reset detection when an idle
        // account returns. It is a baseline, not queryable detail.
        self.conn.execute(
            "DELETE FROM runs WHERE NOT EXISTS (SELECT 1 FROM coverage WHERE run = runs.id)
             AND EXISTS (SELECT 1 FROM runs newer WHERE newer.stream = runs.stream AND newer.until > runs.until)",
            [],
        )?;
        self.conn.execute(
            "UPDATE runs SET uncertain_before = 0, at = (SELECT MIN(at) FROM coverage WHERE run = runs.id)
             WHERE at < ? AND EXISTS (SELECT 1 FROM coverage WHERE run = runs.id)",
            [detail_start],
        )?;
        self.conn.execute(
            "DELETE FROM streams WHERE NOT EXISTS (SELECT 1 FROM daily WHERE stream = streams.id)
             AND NOT EXISTS (SELECT 1 FROM runs WHERE stream = streams.id)",
            [],
        )?;
        self.conn.execute("DELETE FROM history_origins WHERE at < ?", [summary_start])?;
        self.conn.execute("DELETE FROM history_pending_interruptions WHERE at < ?", [summary_start])?;
        self.conn.execute("DELETE FROM history_run_sources WHERE last_at < ?", [detail_start])?;
        self.conn.execute(
            "DELETE FROM streams WHERE NOT EXISTS (SELECT 1 FROM daily WHERE stream = streams.id)
             AND NOT EXISTS (SELECT 1 FROM runs WHERE stream = streams.id AND until >= ?)",
            [summary_start],
        )?;
        Ok(())
    }

    fn transaction(&mut self, now: i64, action: impl FnOnce(&Self) -> Result<()>) -> Result<()> {
        let result = (|| -> Result<()> {
            self.conn.execute_batch("BEGIN IMMEDIATE")?;
            let inner =
                action(self).and_then(|_| self.prune(now)).and_then(|_| Ok(self.conn.execute_batch("COMMIT")?));
            if inner.is_err() {
                let _ = self.conn.execute_batch("ROLLBACK");
            }
            inner
        })();
        match result {
            Ok(()) => {
                self.maintained_day = day_key(now);
                Ok(())
            }
            Err(error) => {
                self.save_failed = true;
                (self.on_error)(&error.to_string());
                Err(error)
            }
        }
    }

    /// Record a snapshot's actions (after adopting `mappings`). Returns
    /// whether history is persistent and the last save succeeded.
    pub fn record(&mut self, actions: &[Action], now: i64, mappings: &[Adoption]) -> Result<bool> {
        // The adoption transaction reports and rolls back its own error.
        let adoption_failed = self.adopt(mappings, now).is_err();
        self.transaction(now, |db| {
            db.record_actions(actions, now)?;
            db.remember_interruptions(actions, mappings, now)
        })?;
        self.save_failed = adoption_failed;
        Ok(self.persistent && !self.save_failed)
    }

    /// Old ids were one-way hashes of backend + account + quota. Merge the
    /// legacy streams of each mapping into its canonical stream by replaying
    /// their observations under the normal rules. Original rows remain as a
    /// recovery archive; adoption and its marker commit together.
    pub fn adopt(&mut self, mappings: &[Adoption], now: i64) -> Result<()> {
        struct Group {
            id: String,
            account: String,
            legacy: Vec<String>,
            sources: Vec<super::identity::AliasSource>,
        }
        let mut groups: Vec<Group> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for mapping in mappings {
            let i = *index.entry(mapping.id.clone()).or_insert_with(|| {
                groups.push(Group {
                    id: mapping.id.clone(),
                    account: mapping.account.clone(),
                    legacy: Vec::new(),
                    sources: Vec::new(),
                });
                groups.len() - 1
            });
            for id in &mapping.legacy {
                if !groups[i].legacy.contains(id) {
                    groups[i].legacy.push(id.clone());
                }
            }
            groups[i].sources.extend(mapping.sources.iter().cloned());
        }
        let mut pending = Vec::new();
        for mut group in groups {
            let mut kept = Vec::new();
            for id in std::mem::take(&mut group.legacy) {
                if id != group.id && !self.adopted(&id)? && self.head_for(&id)?.is_some() {
                    kept.push(id);
                }
            }
            if !kept.is_empty() {
                group.legacy = kept;
                pending.push(group);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        self.transaction(now, |db| {
            for mapping in &pending {
                let source_for = |id: &str, source: &str| -> String {
                    let alias = mapping.sources.iter().find(|e| e.id == id && (e.keep || e.scope.is_some()));
                    match alias {
                        Some(a) if a.keep => source.to_string(),
                        Some(a) => {
                            sha256_hex(&serde_json::json!([a.scope.as_deref().unwrap_or(""), source]).to_string())
                        }
                        None if id == mapping.id => source.to_string(),
                        None => format!("{id}:{source}"),
                    }
                };
                db.adopt_one(mapping.id.as_str(), &mapping.account, &mapping.legacy, &source_for, now)?;
            }
            Ok(())
        })
    }

    fn adopt_one(
        &self,
        canonical: &str,
        account: &str,
        legacy: &[String],
        source_for: &dyn Fn(&str, &str) -> String,
        now: i64,
    ) -> Result<()> {
        let mut ids = vec![canonical.to_string()];
        ids.extend(legacy.iter().cloned());
        let mut events: Vec<Event> = Vec::new();
        let mut spans: Vec<Span> = Vec::new();
        let mut origins: BTreeMap<String, i64> = BTreeMap::new();
        let mut older_days: BTreeMap<String, DailyRow> = BTreeMap::new();
        let mut uncertain_days: Vec<String> = Vec::new();
        let detail_day = day_key(retention_start(now, DETAIL_DAYS));
        for id in &ids {
            let head = self.head_for(id)?;
            let tail_id = self.latest(id)?.map(|t| t.id);
            let daily_rows: Vec<DailyRow> = {
                let mut stmt = self.conn.prepare_cached("SELECT * FROM daily WHERE stream = ? ORDER BY day")?;
                stmt.query_map([id], daily_row)?.collect::<rusqlite::Result<_>>()?
            };
            // Daily summaries retain the original collection calendar; do not
            // rebucket replayed points.
            let collected_day = |at: i64| -> Option<String> {
                daily_rows
                    .iter()
                    .find(|r| r.last_at.is_some_and(|l| at <= l) && r.first_at.is_none_or(|f| f <= at))
                    .map(|r| r.day.clone())
            };
            {
                let mut stmt = self.conn.prepare_cached("SELECT source, at FROM history_origins WHERE stream = ?")?;
                let rows = stmt
                    .query_map([id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (source, at) in rows {
                    let mapped = source_for(id, &source);
                    let entry = origins.entry(mapped).or_insert(0);
                    *entry = (*entry).max(at);
                }
            }
            let rows: Vec<ReplayRow> = {
                let sql = format!(
                    "SELECT {RUN_COLUMNS}, c.at, c.until, c.samples, c.max_gap
                     FROM runs r LEFT JOIN coverage c ON c.run = r.id LEFT JOIN run_basis b ON b.run = r.id
                     WHERE r.stream = ? ORDER BY r.at, c.at"
                );
                let mut stmt = self.conn.prepare_cached(&sql)?;
                stmt.query_map([id], |r| Ok((run_row(r)?, r.get(12)?, r.get(13)?, r.get(14)?, r.get(15)?)))?
                    .collect::<rusqlite::Result<_>>()?
            };
            for (row, part_at, part_until, samples, max_gap) in rows {
                let head_source = head.as_ref().map(|h| h.source.clone()).unwrap_or_default();
                let start = part_at.unwrap_or(row.until);
                let end = part_until.unwrap_or(row.until);
                let original_source = if Some(row.id) == tail_id {
                    head_source.clone()
                } else {
                    self.run_source(row.id, "last_at DESC")?.unwrap_or_else(|| head_source.clone())
                };
                let first_source = self.run_source(row.id, "first_at")?.unwrap_or_else(|| original_source.clone());
                let source =
                    source_for(id, if start == row.at && start != end { &first_source } else { &original_source });
                let point = Point {
                    at: start,
                    collected_day: collected_day(start),
                    samples: Some(if start == end { samples.filter(|s| *s != 0).unwrap_or(1) } else { 1 }),
                    max_gap: Some(max_gap.unwrap_or(0)),
                    uncertain_before: start == row.at && row.uncertain_before,
                    ..point_of(&row)
                };
                events.push(Event {
                    stream: id.clone(),
                    source,
                    point: point.clone(),
                    interruption: None,
                    failed: false,
                });
                if end > start {
                    spans.push(Span { stream: id.clone(), at: start, until: end });
                    events.push(Event {
                        stream: id.clone(),
                        source: source_for(id, &original_source),
                        point: Point {
                            at: end,
                            collected_day: collected_day(end),
                            uncertain_before: false,
                            covered_from: Some(start),
                            samples: Some((samples.unwrap_or(0) - 1).max(1)),
                            ..point
                        },
                        interruption: None,
                        failed: false,
                    });
                }
                if end == row.until {
                    let last = events.last_mut().expect("pushed");
                    last.point.break_after = row.break_after;
                    last.point.uncertain_until = row.uncertain_until;
                    if Some(row.id) == tail_id {
                        last.failed = head.as_ref().is_some_and(|h| h.failed);
                    }
                }
            }
            {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT source, reason, at, day FROM history_pending_interruptions WHERE stream = ?",
                )?;
                let rows = stmt
                    .query_map([id], |r| {
                        Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                for (source, reason, at, day) in rows {
                    events.push(Event {
                        stream: id.clone(),
                        source: source_for(id, &source),
                        point: Point { at, collected_day: Some(day), ..Default::default() },
                        interruption: Some(reason),
                        failed: false,
                    });
                }
            }
            // Detail retention cannot reconstruct older daily accounting. Keep
            // disjoint summaries; overlapping legacy summaries remain unknown.
            for row in daily_rows.iter() {
                if row.uncertain && !uncertain_days.contains(&row.day) {
                    uncertain_days.push(row.day.clone());
                }
                if row.day >= detail_day {
                    continue;
                }
                match older_days.get_mut(&row.day) {
                    Some(previous) => {
                        previous.value = None;
                        previous.uncertain = true;
                        previous.observations += row.observations;
                        previous.unallocated = 0.0;
                        previous.resets = 0;
                    }
                    None => {
                        older_days.insert(row.day.clone(), row.clone());
                    }
                }
            }
        }
        self.conn.execute("DELETE FROM streams WHERE id = ?", [canonical])?;
        events.sort_by_key(|e| e.point.at);
        spans.sort_by_key(|s| s.at);
        let mut span_index = 0;
        let mut active: Vec<usize> = Vec::new();
        let mut owner_stream: Option<String> = None;
        let mut owner_failed = false;
        for event in &events {
            let at = event.point.at;
            active.retain(|&i| spans[i].until >= at);
            while span_index < spans.len() && spans[span_index].at <= at {
                if spans[span_index].until >= at {
                    active.push(span_index);
                }
                span_index += 1;
            }
            let head = self.head_for(canonical)?;
            if let Some(reason) = event.interruption {
                let tail = self.latest(canonical)?;
                let (Some(head), Some(tail)) = (head, tail) else { continue };
                if head.source != event.source {
                    continue;
                }
                if reason == 0 {
                    self.break_run(tail.id)?;
                } else {
                    if at <= tail.until {
                        continue;
                    }
                    self.note_origin(canonical, &event.source, at)?;
                    self.interrupt(canonical, tail.id, tail.until, &event.point, now, reason)?;
                }
                self.mark_failed(canonical)?;
                continue;
            }
            // Compressed coverage proves the accepted stream's unchanged
            // reading across this time; another stream's reading inside it
            // adds nothing and cannot take the interval over.
            if let Some(owner) = &owner_stream
                && owner != &event.stream
                && active.iter().any(|&i| &spans[i].stream == owner)
            {
                continue;
            }
            // Readings already accepted by one saved stream keep its source.
            if let Some(head) = &head
                && owner_stream.as_deref() == Some(event.stream.as_str())
                && head.source != event.source
            {
                self.conn.execute("UPDATE streams SET source = ? WHERE id = ?", [&event.source, canonical])?;
            }
            let action = Action {
                account: account.to_string(),
                source: event.source.clone(),
                windows: vec![WindowPoint { id: canonical.to_string(), point: event.point.clone() }],
                ..Default::default()
            };
            self.record_actions(std::slice::from_ref(&action), now)?;
            if self.head_for(canonical)?.is_some_and(|h| h.source == event.source)
                && self.latest(canonical)?.is_some_and(|t| t.until == at)
            {
                owner_stream = Some(event.stream.clone());
                owner_failed = event.failed;
            }
        }
        // A saved failure has no time of its own; it applies only after replay.
        if owner_failed {
            self.mark_failed(canonical)?;
        }
        self.stream_insert(canonical, account)?;
        for (source, at) in &origins {
            if *at > self.origin_for(canonical, source)?.unwrap_or(0) {
                self.note_origin(canonical, source, *at)?;
            }
        }
        for row in older_days.values() {
            self.conn.execute(
                "INSERT OR REPLACE INTO daily
                 (stream, day, value, observations, uncertain, unallocated, resets, first_at, last_at, first_value, last_value)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                params![
                    canonical,
                    row.day,
                    row.value,
                    row.observations,
                    row.uncertain as i64,
                    row.unallocated,
                    row.resets,
                    row.first_at,
                    row.last_at,
                    row.first_value,
                    row.last_value
                ],
            )?;
        }
        for day in &uncertain_days {
            self.daily_unknown(canonical, day)?;
        }
        for id in legacy {
            self.conn.execute("INSERT INTO history_adoptions VALUES (?, ?)", [id.as_str(), canonical])?;
            self.conn.execute("DELETE FROM history_pending_interruptions WHERE stream = ?", [id])?;
        }
        Ok(())
    }

    fn run_source(&self, run: i64, order: &str) -> Result<Option<String>> {
        let sql = format!("SELECT source FROM history_run_sources WHERE run = ? ORDER BY {order} LIMIT 1");
        Ok(self.conn.prepare_cached(&sql)?.query_row([run], |r| r.get(0)).optional()?)
    }

    // -- reading ----------------------------------------------------------

    fn points(&self, stream: &str, from: i64, to: i64, baseline: bool) -> Result<Vec<Point>> {
        let columns = format!("{RUN_COLUMNS}, c.at, c.until, c.hour, c.samples, c.max_gap");
        let read = |r: &Row| -> rusqlite::Result<(RunRow, Coverage)> {
            Ok((
                run_row(r)?,
                Coverage {
                    at: r.get(12)?,
                    until: r.get(13)?,
                    hour: r.get(14)?,
                    samples: r.get(15)?,
                    max_gap: r.get(16)?,
                },
            ))
        };
        let mut rows: Vec<(RunRow, Coverage)> = {
            let sql = format!(
                "SELECT {columns} FROM runs r JOIN coverage c ON c.run = r.id LEFT JOIN run_basis b ON b.run = r.id
                 WHERE r.stream = ? AND r.until >= ? AND c.until >= ? AND c.at <= ? ORDER BY c.at"
            );
            let mut stmt = self.conn.prepare_cached(&sql)?;
            stmt.query_map(params![stream, from, from, to], read)?.collect::<rusqlite::Result<_>>()?
        };
        if baseline {
            let sql = format!(
                "SELECT {columns} FROM runs r JOIN coverage c ON c.run = r.id LEFT JOIN run_basis b ON b.run = r.id
                 WHERE r.stream = ? AND c.until < ? ORDER BY c.until DESC LIMIT 1"
            );
            if let Some(before) = self.conn.prepare_cached(&sql)?.query_row(params![stream, from], read).optional()? {
                rows.insert(0, before);
            }
        }
        let mut runs: Vec<(i64, RunCoverage)> = Vec::new();
        for (row, part) in rows {
            if runs.last().is_none_or(|(id, _)| *id != row.id) {
                let base = point_of(&row);
                runs.push((
                    row.id,
                    RunCoverage {
                        at: base.at,
                        value: base.value,
                        unit: base.unit,
                        balance: base.balance,
                        basis: base.basis,
                        reset: base.reset,
                        interval: base.interval,
                        break_after: row.break_after != 0,
                        allowance_missing_after: row.break_after == BREAK_ALLOWANCE_MISSING,
                        uncertain_before: row.uncertain_before && part.at == row.at,
                        uncertain_until: row.uncertain_until,
                        coverage: Vec::new(),
                    },
                ));
            }
            runs.last_mut().unwrap().1.coverage.push(part);
        }
        let runs: Vec<RunCoverage> = runs.into_iter().map(|(_, r)| r).collect();
        Ok(observation_points(&runs))
    }

    /// The chart read: trend points of each window's current cycle and its
    /// daily (or hourly) distribution for `range`.
    pub fn query(
        &mut self,
        windows: &[QueryEntry],
        range: &HistoryRange,
        now: i64,
        mappings: &[Adoption],
    ) -> Result<HistoryQuery> {
        // The adoption transaction reports its error; keep shared history readable.
        let _ = self.adopt(mappings, now);
        if self.maintained_day != day_key(now) {
            self.transaction(now, |_| Ok(()))?;
        }
        let date = parse_day(&range.day).unwrap_or_else(|| super::model::date_of(now));
        let anchor = local_time(date, 23, 59, 59, 999);
        let view_now = now.min(anchor);
        let detail_since = retention_start(now, DETAIL_DAYS);
        let day_start = local_midnight(date);
        let mut out = Vec::new();
        for entry in windows {
            let result = match range.grain {
                Grain::Hour => {
                    let points = if day_start < detail_since {
                        Vec::new()
                    } else {
                        self.points(&entry.id, day_start, view_now, true)?
                    };
                    distribution(&points, Grain::Hour, Some(&range.day), view_now, 14)
                }
                Grain::Day => {
                    let mut result = distribution(&[], Grain::Day, Some(&range.day), view_now, 14);
                    let first = result.buckets.first().map(|b| b.key.clone()).unwrap_or_else(|| range.day.clone());
                    let rows: Vec<DailyRow> = {
                        let mut stmt = self
                            .conn
                            .prepare_cached("SELECT * FROM daily WHERE stream = ? AND day >= ? AND day <= ?")?;
                        stmt.query_map(params![entry.id, first, range.day], daily_row)?
                            .collect::<rusqlite::Result<_>>()?
                    };
                    let by_day: HashMap<&str, &DailyRow> = rows.iter().map(|r| (r.day.as_str(), r)).collect();
                    for bucket in result.buckets.iter_mut() {
                        let Some(row) = by_day.get(bucket.key.as_str()) else { continue };
                        bucket.value = row.value;
                        bucket.observations = row.observations;
                        bucket.uncertain = row.uncertain;
                        result.unallocated += row.unallocated;
                        result.resets += row.resets;
                    }
                    result
                }
            };
            let trend_start = trend_bounds(&entry.window, now, &entry.provider).start;
            out.push(WindowHistory {
                key: entry.key.clone(),
                window: entry.window.clone(),
                unit: entry.unit.clone(),
                balance: entry.balance,
                points: self.points(&entry.id, detail_since.max(trend_start), now, false)?,
                distribution: Some(result),
                summary_only: day_start < detail_since,
            });
        }
        Ok(HistoryQuery {
            persistent: self.persistent && !self.save_failed,
            range: range.clone(),
            detail_since: Some(detail_since),
            since: Some(retention_start(now, SUMMARY_DAYS)),
            windows: out,
        })
    }

    /// Raw connection for tests.
    #[cfg(test)]
    pub(crate) fn conn(&self) -> &Connection {
        &self.conn
    }
}
