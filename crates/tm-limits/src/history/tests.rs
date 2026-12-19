use std::sync::atomic::{AtomicI64, Ordering};

use chrono::NaiveDate;
use serde_json::{Value, json};
use tm_core::limits::{LimitsSummary, normalize_limits_summary};

use super::database::{BREAK_INTERRUPTED, HistoryDatabase};
use super::identity::{adoptions, query_windows, record_actions};
use super::model::{local_time, retention_start};
use super::*;

struct TempDir(PathBuf);
impl TempDir {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("tm-history-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const SCOPE: &str = "local|none";

fn day() -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 6, 15).unwrap()
}

/// A local time on the test day.
fn at(h: u32, m: u32) -> i64 {
    local_time(day(), h, m, 0, 0)
}

fn iso(ms: i64) -> String {
    tm_core::limits::util::iso_from_ms(ms)
}

fn snapshot(updated: i64, used: f64, status: &str, extra: Value) -> LimitsSummary {
    let mut provider = json!({
        "provider": "codex", "accountKey": "acct-1", "status": status, "updatedAt": iso(updated),
        "windows": [{ "kind": "weekly", "usedPercent": used, "resetsAt": iso(at(0, 0) + 5 * 86_400_000) }]
    });
    if let Value::Object(extra) = extra {
        for (k, v) in extra {
            provider[k] = v;
        }
    }
    normalize_limits_summary(&json!({ "refreshMs": 300000, "providers": [provider] }))
}

fn db() -> HistoryDatabase {
    HistoryDatabase::open(None, Box::new(|_| {}))
}

fn record(db: &mut HistoryDatabase, limits: &LimitsSummary, now: i64) {
    let actions = record_actions(SCOPE, limits);
    let maps = adoptions(SCOPE, &limits.providers, &[]);
    db.record(&actions, now, &maps).unwrap();
}

fn read(db: &mut HistoryDatabase, limits: &LimitsSummary, now: i64, range: Option<HistoryRange>) -> HistoryQuery {
    let provider = &limits.providers[0];
    let entries: Vec<QueryEntry> = query_windows(SCOPE, provider)
        .into_iter()
        .map(|w| QueryEntry {
            id: w.id,
            key: w.key,
            window: w.window,
            provider: w.provider,
            unit: w.unit,
            balance: w.balance,
        })
        .collect();
    let range = range.unwrap_or_else(|| HistoryRange::today(now));
    db.query(&entries, &range, now, &[]).unwrap()
}

fn count(db: &HistoryDatabase, table: &str) -> i64 {
    db.conn().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

#[test]
fn unchanged_readings_compress_into_one_interval() {
    let mut db = db();
    for (i, m) in [0, 5, 10, 15].iter().enumerate() {
        let _ = i;
        record(&mut db, &snapshot(at(9, *m), 20.0, "ok", json!({})), at(9, *m));
    }
    assert_eq!(count(&db, "runs"), 1);
    assert_eq!(count(&db, "coverage"), 1);
    let samples: i64 = db.conn().query_row("SELECT samples FROM coverage", [], |r| r.get(0)).unwrap();
    assert_eq!(samples, 4);
    let q = read(&mut db, &snapshot(at(9, 15), 20.0, "ok", json!({})), at(12, 0), None);
    assert!(!q.persistent, "memory store is not persistent");
    let w = &q.windows[0];
    assert_eq!(w.unit, "pp");
    // One interval → its first and last observation.
    assert_eq!(w.points.len(), 2);
    assert_eq!(w.points[1].covered_from, Some(at(9, 0)));
    let today = w.distribution.as_ref().unwrap().buckets.last().unwrap();
    assert_eq!(today.key, day_key(at(9, 0)));
    assert_eq!(today.value, Some(0.0), "a measured zero");
    assert_eq!(today.observations, 4);
}

#[test]
fn daily_summary_records_net_change_and_resets() {
    let mut db = db();
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
    record(&mut db, &snapshot(at(9, 5), 23.0, "ok", json!({})), at(9, 5));
    record(&mut db, &snapshot(at(9, 10), 26.5, "ok", json!({})), at(9, 10));
    let q = read(&mut db, &snapshot(at(9, 10), 26.5, "ok", json!({})), at(12, 0), None);
    let today = q.windows[0].distribution.as_ref().unwrap().buckets.last().unwrap().clone();
    assert_eq!(today.value, Some(6.5));
    assert!(!today.uncertain);
    assert_eq!(q.windows[0].points.len(), 3);

    // A drop within the same deadline (more than the jitter) from the
    // same observer is a reset: no consumption, counted as a reset.
    record(&mut db, &snapshot(at(9, 15), 2.0, "ok", json!({})), at(9, 15));
    let q = read(&mut db, &snapshot(at(9, 15), 2.0, "ok", json!({})), at(12, 0), None);
    let d = q.windows[0].distribution.as_ref().unwrap();
    assert_eq!(d.resets, 1);
    assert_eq!(d.buckets.last().unwrap().value, Some(6.5));
    assert!(d.buckets.last().unwrap().uncertain);
}

#[test]
fn rounding_jitter_and_older_readings_are_ignored() {
    let mut db = db();
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
    record(&mut db, &snapshot(at(9, 5), 19.5, "ok", json!({})), at(9, 5));
    record(&mut db, &snapshot(at(8, 0), 50.0, "ok", json!({})), at(9, 6));
    assert_eq!(count(&db, "runs"), 1);
    let value: f64 = db.conn().query_row("SELECT value FROM runs", [], |r| r.get(0)).unwrap();
    assert_eq!(value, 20.0);
}

#[test]
fn failures_interrupt_the_interval() {
    let mut db = db();
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
    record(&mut db, &snapshot(at(9, 5), 20.0, "error", json!({})), at(9, 5));
    let flags: i64 = db.conn().query_row("SELECT break_after FROM runs", [], |r| r.get(0)).unwrap();
    assert_eq!(flags & BREAK_INTERRUPTED, BREAK_INTERRUPTED);
    let failed: i64 = db.conn().query_row("SELECT failed FROM streams", [], |r| r.get(0)).unwrap();
    assert_eq!(failed, 1);
    // The next success starts a new interval even with the same value.
    record(&mut db, &snapshot(at(9, 10), 20.0, "ok", json!({})), at(9, 10));
    assert_eq!(count(&db, "runs"), 2);
    let q = read(&mut db, &snapshot(at(9, 10), 20.0, "ok", json!({})), at(12, 0), None);
    assert!(q.windows[0].points.last().unwrap().break_before);
}

#[test]
fn snapshot_without_a_window_interrupts_it() {
    let mut db = db();
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
    let empty = snapshot(at(9, 5), 20.0, "ok", json!({ "windows": [] }));
    record(&mut db, &empty, at(9, 5));
    let (flags, until): (i64, Option<i64>) = db
        .conn()
        .query_row("SELECT break_after, uncertain_until FROM runs", [], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap();
    assert_eq!(flags, BREAK_INTERRUPTED);
    assert_eq!(until, Some(at(9, 5)));
}

#[test]
fn hourly_range_and_retention() {
    let mut db = db();
    record(&mut db, &snapshot(at(9, 0), 10.0, "ok", json!({})), at(9, 0));
    record(&mut db, &snapshot(at(9, 30), 12.0, "ok", json!({})), at(9, 30));
    let range = HistoryRange { grain: Grain::Hour, day: day_key(at(9, 0)) };
    let q = read(&mut db, &snapshot(at(9, 30), 12.0, "ok", json!({})), at(23, 0), Some(range));
    let d = q.windows[0].distribution.as_ref().unwrap();
    assert_eq!(d.buckets.len(), 24);
    assert_eq!(d.buckets[9].value, Some(2.0));

    // 200 days later the detail is gone, the daily summary is kept and the
    // last reading stays as a baseline.
    let later = at(12, 0) + 200 * 86_400_000;
    let q = read(&mut db, &snapshot(at(9, 30), 12.0, "ok", json!({})), later, None);
    assert_eq!(count(&db, "coverage"), 0);
    assert_eq!(count(&db, "daily"), 1);
    assert_eq!(count(&db, "runs"), 1, "baseline kept");
    assert!(q.windows[0].points.is_empty());
    assert_eq!(q.detail_since, Some(retention_start(later, 180)));
    // After 730 days everything is gone.
    let _ = read(&mut db, &snapshot(at(9, 30), 12.0, "ok", json!({})), at(12, 0) + 800 * 86_400_000, None);
    assert_eq!(count(&db, "streams"), 0);
}

#[test]
fn observers_merge_by_time_and_stale_contradictions_are_ignored() {
    let mut db = db();
    let a = json!({ "sourceDeviceId": "dev-a" });
    let b = json!({ "sourceDeviceId": "dev-b" });
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", a.clone()), at(9, 0));
    record(&mut db, &snapshot(at(9, 5), 25.0, "ok", b.clone()), at(9, 5));
    // dev-a still reports the old value while dev-b is current: ignored.
    record(&mut db, &snapshot(at(9, 6), 20.0, "ok", a.clone()), at(9, 6));
    let latest: f64 =
        db.conn().query_row("SELECT value FROM runs ORDER BY until DESC LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(latest, 25.0);
    assert_eq!(count(&db, "streams"), 1, "one timeline for a verified account");
}

#[test]
fn alias_histories_are_adopted_once() {
    let mut db = db();
    // Recorded under the account's earlier key.
    let old = snapshot(at(9, 0), 20.0, "ok", json!({ "accountKey": "old-key" }));
    record(&mut db, &old, at(9, 0));
    let old_stream: String = db.conn().query_row("SELECT id FROM streams", [], |r| r.get(0)).unwrap();
    // The provider moves to a stable key and reports the old one as alias.
    let new = snapshot(at(9, 5), 22.0, "ok", json!({ "accountKeyAliases": ["old-key"] }));
    record(&mut db, &new, at(9, 5));
    let adopted: String = db
        .conn()
        .query_row("SELECT canonical FROM history_adoptions WHERE legacy = ?", [&old_stream], |r| r.get(0))
        .unwrap();
    let q = read(&mut db, &new, at(12, 0), None);
    assert_eq!(query_windows(SCOPE, &new.providers[0])[0].id, adopted);
    let w = &q.windows[0];
    assert_eq!(w.points.iter().map(|p| p.value).collect::<Vec<_>>(), vec![20.0, 22.0]);
    assert_eq!(w.distribution.as_ref().unwrap().buckets.last().unwrap().value, Some(2.0));
    // Original rows remain as an archive.
    assert!(db.conn().query_row("SELECT 1 FROM streams WHERE id = ?", [&old_stream], |_| Ok(())).is_ok());
    let runs_before = count(&db, "runs");
    record(&mut db, &snapshot(at(9, 10), 22.0, "ok", json!({ "accountKeyAliases": ["old-key"] })), at(9, 10));
    assert_eq!(count(&db, "runs"), runs_before, "no second adoption");
}

#[test]
fn file_store_is_private_and_seeds_read_only_from_upstream() {
    let dir = TempDir::new("seed");
    let upstream_dir = dir.0.join("upstream");
    let upstream = upstream_dir.join(UPSTREAM_HISTORY_FILE_NAME);
    {
        let mut up = HistoryDatabase::open(Some(&upstream), Box::new(|e| panic!("{e}")));
        assert!(up.is_persistent());
        record(&mut up, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
        record(&mut up, &snapshot(at(9, 5), 24.0, "ok", json!({})), at(9, 5));
        up.conn().execute_batch("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
    }
    let digest = |p: &Path| sha256_hex(&format!("{:?}", std::fs::read(p).unwrap()));
    let before = digest(&upstream);

    let path = dir.0.join(HISTORY_FILE_NAME);
    let mut db = HistoryDatabase::open(Some(&path), Box::new(|e| panic!("{e}")));
    assert_eq!(db.seed_from(&upstream).unwrap(), 1);
    assert_eq!(db.seed_from(&upstream).unwrap(), 0, "seeds once");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let q = read(&mut db, &snapshot(at(9, 5), 24.0, "ok", json!({})), at(12, 0), None);
    assert!(q.persistent);
    assert_eq!(q.windows[0].distribution.as_ref().unwrap().buckets.last().unwrap().value, Some(4.0));
    drop(db);
    assert_eq!(digest(&upstream), before, "upstream database unchanged");
}

#[test]
fn unopenable_file_falls_back_to_memory() {
    let dir = TempDir::new("dir");
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = errors.clone();
    // A directory where the file should be.
    let path = dir.0.join(HISTORY_FILE_NAME);
    std::fs::create_dir_all(&path).unwrap();
    let mut db = HistoryDatabase::open(Some(&path), Box::new(move |e| sink.lock().unwrap().push(e.into())));
    assert!(!db.is_persistent());
    assert_eq!(errors.lock().unwrap().len(), 1);
    record(&mut db, &snapshot(at(9, 0), 20.0, "ok", json!({})), at(9, 0));
    assert_eq!(count(&db, "runs"), 1);
}

#[test]
fn store_records_on_its_worker_and_skips_duplicates() {
    let dir = TempDir::new("store");
    let now = Arc::new(AtomicI64::new(at(9, 0)));
    let clock = now.clone();
    let changes = Arc::new(AtomicI64::new(0));
    let counter = changes.clone();
    let options = HistoryOptions {
        now: Arc::new(move || clock.load(Ordering::SeqCst)),
        on_change: Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }),
        on_error: Arc::new(|e| panic!("{e}")),
        ..HistoryOptions::in_dir(&dir.0, None)
    };
    let store = LimitsHistoryStore::open(options);
    let first = snapshot(at(9, 0), 20.0, "ok", json!({}));
    store.record(SCOPE, &first);
    store.flush();
    store.record(SCOPE, &first); // identical: skipped
    store.flush();
    assert_eq!(changes.load(Ordering::SeqCst), 1);
    now.store(at(9, 5), Ordering::SeqCst);
    let second = snapshot(at(9, 5), 21.0, "ok", json!({}));
    store.record(SCOPE, &second);
    let q = store.query(SCOPE, &second.providers[0], None);
    assert!(q.persistent);
    assert_eq!(q.windows[0].points.len(), 2);
    assert_eq!(changes.load(Ordering::SeqCst), 2);
    store.close();
    // Closed: reads fall back without touching the file.
    let q = store.query(SCOPE, &second.providers[0], None);
    assert!(!q.persistent);
    assert!(q.windows[0].points.is_empty());
    assert!(dir.0.join(HISTORY_FILE_NAME).exists());
}

#[test]
fn legacy_scopes_and_bounds() {
    assert_eq!(
        legacy_scopes_for(&["https://hub/", "https://hub"]),
        vec![
            "local|none",
            "local|https://hub",
            "client|none",
            "client|https://hub",
            "host|none",
            "host|https://hub",
            "icloud|none",
            "icloud|https://hub"
        ]
    );
    let work = Rect { x: 0.0, y: 0.0, width: 1440.0, height: 900.0 };
    let owner = Rect { x: 100.0, y: 100.0, width: 360.0, height: 600.0 };
    let b = history_bounds(owner, Rect { x: 0.0, y: 200.0, width: 360.0, height: 60.0 }, work, 1.0);
    assert_eq!(b, Rect { x: 468.0, y: 278.0, width: 310.0, height: 420.0 });
    let right_owner = Rect { x: 1000.0, ..owner };
    assert_eq!(history_bounds(right_owner, Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, work, 1.0).x, 682.0);
    assert_eq!(history_source("local|none").len(), 64);
}

/// Opt-in check against a real upstream database (opened read-only):
/// `TM_HISTORY_SEED_CHECK=/path/to/limits-history.sqlite cargo test -p tm-limits seed_check -- --nocapture`.
#[test]
fn seed_check_against_real_upstream() {
    let Ok(upstream) = std::env::var("TM_HISTORY_SEED_CHECK") else { return };
    let dir = TempDir::new("seed-check");
    let mut db = HistoryDatabase::open(Some(&dir.0.join(HISTORY_FILE_NAME)), Box::new(|e| panic!("{e}")));
    let seeded = db.seed_from(Path::new(&upstream)).unwrap();
    println!("seeded streams={seeded} runs={} daily={}", count(&db, "runs"), count(&db, "daily"));
}
