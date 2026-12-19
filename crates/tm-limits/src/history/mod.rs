//! Quota history (upstream `electron/limits/historyStore.js`,
//! `historyDatabase.js`, `historyIdentity.js`, `historyWorker.js`, the
//! logic of `historyController.js` and `docs/limits-history.md`).
//!
//! Successful, non-stale readings are recorded into `rs-limits-history.sqlite`
//! in the data dir, on a dedicated worker thread. Consecutive unchanged
//! readings compress into one interval with hourly coverage summaries;
//! daily net changes are summarised in the same transaction. Detail keeps
//! 180 local days, summaries 730. Readings of one account from several
//! observers merge into one timeline by observation time.
//!
//! When the rs file is still empty it is seeded once from the upstream
//! app's `limits-history.sqlite`, opened read-only and never written. Stream
//! ids depend on the *scope* string the caller passes (upstream uses
//! `"<hubMode>|<hub url or none>"`, e.g. `"local|none"`); use the same
//! format so seeded histories keep matching.

pub mod database;
pub mod identity;
pub mod model;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::json;
use tm_core::limits::util::{now_ms, sha256_hex};
use tm_core::limits::{LimitProvider, LimitStatus, LimitsSummary};

pub use database::{HistoryDatabase, HistoryQuery, HistoryRange, QueryEntry, WindowHistory};
pub use identity::{history_account_key, history_row_key, portable_history_account};
pub use model::{Bucket, Distribution, Grain, Point, TrendBounds, day_key, history_window, segments, trend_bounds};

/// The rewrite's history database file.
pub const HISTORY_FILE_NAME: &str = "rs-limits-history.sqlite";
/// Upstream's file: read-only seed source, never written.
pub const UPSTREAM_HISTORY_FILE_NAME: &str = "limits-history.sqlite";
/// Normal exit waits this long for queued writes.
pub const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

type Callback = Arc<dyn Fn() + Send + Sync>;
type ErrorCallback = Arc<dyn Fn(&str) + Send + Sync>;
type LegacyScopes = Arc<dyn Fn() -> Vec<String> + Send + Sync>;
type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// Options for [`LimitsHistoryStore::open`].
#[derive(Clone)]
pub struct HistoryOptions {
    /// `None` keeps history in memory (tests).
    pub path: Option<PathBuf>,
    /// Upstream database to seed an empty store from (read-only).
    pub seed_from: Option<PathBuf>,
    pub now: Clock,
    pub on_error: ErrorCallback,
    /// Called (on the worker thread) after every record.
    pub on_change: Callback,
    /// Earlier backend scopes whose histories a verified account adopts
    /// (upstream: `<mode>|<url>` for local/client/host/icloud × known URLs).
    pub legacy_scopes: LegacyScopes,
}

impl HistoryOptions {
    /// `rs-limits-history.sqlite` in `data_dir`, seeded from upstream's file
    /// in `upstream_dir` when given.
    pub fn in_dir(data_dir: &Path, upstream_dir: Option<&Path>) -> Self {
        HistoryOptions {
            path: Some(data_dir.join(HISTORY_FILE_NAME)),
            seed_from: upstream_dir.map(|d| d.join(UPSTREAM_HISTORY_FILE_NAME)),
            ..Self::memory()
        }
    }

    pub fn memory() -> Self {
        HistoryOptions {
            path: None,
            seed_from: None,
            now: Arc::new(now_ms),
            on_error: Arc::new(|_| {}),
            on_change: Arc::new(|| {}),
            legacy_scopes: Arc::new(Vec::new),
        }
    }
}

/// Upstream's `legacyScopes` list for the given hub URLs.
pub fn legacy_scopes_for(hub_urls: &[&str]) -> Vec<String> {
    let mut urls: Vec<String> = Vec::new();
    for url in std::iter::once("none").chain(hub_urls.iter().copied()) {
        let url = url.trim_end_matches('/').to_string();
        if !url.is_empty() && !urls.contains(&url) {
            urls.push(url);
        }
    }
    ["local", "client", "host", "icloud"]
        .iter()
        .flat_map(|mode| urls.iter().map(move |url| format!("{mode}|{url}")))
        .collect()
}

/// The payload `source` of a scope (`sha256(scope)` hex).
pub fn history_source(scope: &str) -> String {
    sha256_hex(scope)
}

enum Job {
    Record {
        actions: Vec<identity::Action>,
        stamp: i64,
        adoptions: Vec<identity::Adoption>,
        key: Option<String>,
        generation: u64,
    },
    Query {
        windows: Vec<QueryEntry>,
        range: HistoryRange,
        now: i64,
        adoptions: Vec<identity::Adoption>,
        reply: Sender<anyhow::Result<HistoryQuery>>,
    },
    Flush(Sender<()>),
    Close(Sender<()>),
}

#[derive(Default)]
struct RecordState {
    last_key: Option<String>,
    generation: u64,
}

/// The history store: a worker thread owning the SQLite connection.
/// `record` never blocks; `query`/`flush` block the calling (background)
/// thread until the worker answers.
pub struct LimitsHistoryStore {
    sender: Mutex<Option<Sender<Job>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
    state: Arc<Mutex<RecordState>>,
    closed: AtomicBool,
    options: HistoryOptions,
}

fn worker_loop(jobs: Receiver<Job>, options: HistoryOptions, state: Arc<Mutex<RecordState>>) {
    let mut database: Option<HistoryDatabase> = None;
    let open = |options: &HistoryOptions| {
        let on_error = options.on_error.clone();
        let mut db = HistoryDatabase::open(options.path.as_deref(), Box::new(move |e| on_error(e)));
        if let Some(seed) = &options.seed_from
            && let Err(error) = db.seed_from(seed)
        {
            (options.on_error)(&format!("history seed skipped: {error}"));
        }
        db
    };
    while let Ok(job) = jobs.recv() {
        let db = database.get_or_insert_with(|| open(&options));
        match job {
            Job::Record { actions, stamp, adoptions, key, generation } => {
                match db.record(&actions, stamp, &adoptions) {
                    Ok(persistent) => {
                        let mut state = state.lock().unwrap();
                        if generation == state.generation && key.is_some() && persistent {
                            state.last_key = key;
                        }
                    }
                    Err(error) => (options.on_error)(&error.to_string()),
                }
                (options.on_change)();
            }
            Job::Query { windows, range, now, adoptions, reply } => {
                let _ = reply.send(db.query(&windows, &range, now, &adoptions));
            }
            Job::Flush(reply) => {
                let _ = reply.send(());
            }
            Job::Close(reply) => {
                drop(database.take());
                let _ = reply.send(());
                return;
            }
        }
    }
}

impl LimitsHistoryStore {
    /// Create the store. The worker (and the database) start lazily on the
    /// first call, like upstream's worker thread.
    pub fn open(options: HistoryOptions) -> Self {
        LimitsHistoryStore {
            sender: Mutex::new(None),
            worker: Mutex::new(None),
            state: Arc::new(Mutex::new(RecordState::default())),
            closed: AtomicBool::new(false),
            options,
        }
    }

    fn send(&self, job: Job) -> bool {
        let mut sender = self.sender.lock().unwrap();
        if self.closed.load(Ordering::SeqCst) {
            return false;
        }
        if sender.is_none() {
            let mut worker = self.worker.lock().unwrap();
            let (tx, rx) = mpsc::channel();
            let options = self.options.clone();
            let state = self.state.clone();
            let spawned = std::thread::Builder::new()
                .name("tm-limits-history".into())
                .spawn(move || worker_loop(rx, options, state));
            match spawned {
                Ok(handle) => {
                    *worker = Some(handle);
                    *sender = Some(tx);
                }
                Err(error) => {
                    (self.options.on_error)(&error.to_string());
                    return false;
                }
            }
        }
        sender.as_ref().is_some_and(|tx| tx.send(job).is_ok())
    }

    /// Record a limits snapshot under `scope`. Unchanged snapshots within a
    /// day are skipped. Non-blocking.
    pub fn record(&self, scope: &str, limits: &LimitsSummary) {
        let providers = &limits.providers;
        if providers.is_empty() {
            return;
        }
        let stamp = (self.options.now)();
        let legacy = (self.options.legacy_scopes)();
        let future = providers
            .iter()
            .any(|p| p.status == LimitStatus::Ok && !p.stale && p.updated_at_ms().is_some_and(|at| at > stamp));
        let key = (!future).then(|| {
            json!([
                scope,
                day_key(stamp),
                legacy,
                limits.refresh_ms,
                serde_json::to_value(providers).unwrap_or_default()
            ])
            .to_string()
        });
        {
            let state = self.state.lock().unwrap();
            if key.is_some() && key == state.last_key {
                return;
            }
        }
        let actions = identity::record_actions(scope, limits);
        if actions.is_empty() {
            return;
        }
        let adoptions = identity::adoptions(scope, providers, &legacy);
        let generation = {
            let mut state = self.state.lock().unwrap();
            state.generation += 1;
            state.last_key = None;
            state.generation
        };
        self.send(Job::Record { actions, stamp, adoptions, key, generation });
    }

    /// The history of one provider row's windows. Blocking: call it off the
    /// UI thread. A failed read returns `persistent: false` and empty points.
    pub fn query(&self, scope: &str, provider: &LimitProvider, range: Option<HistoryRange>) -> HistoryQuery {
        let now = (self.options.now)();
        let range = range.unwrap_or_else(|| HistoryRange::today(now));
        let windows: Vec<QueryEntry> = identity::query_windows(scope, provider)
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
        let fallback = |windows: &[QueryEntry], range: &HistoryRange| HistoryQuery {
            persistent: false,
            range: range.clone(),
            detail_since: None,
            since: None,
            windows: windows
                .iter()
                .map(|w| WindowHistory {
                    key: w.key.clone(),
                    window: w.window.clone(),
                    unit: w.unit.clone(),
                    balance: w.balance,
                    points: Vec::new(),
                    distribution: None,
                    summary_only: false,
                })
                .collect(),
        };
        let legacy = (self.options.legacy_scopes)();
        let adoptions = identity::adoptions(scope, std::slice::from_ref(provider), &legacy);
        let (reply, answer) = mpsc::channel();
        let sent = self.send(Job::Query { windows: windows.clone(), range: range.clone(), now, adoptions, reply });
        let result = if sent { answer.recv().ok() } else { None };
        match result {
            Some(Ok(result)) => {
                if !result.persistent {
                    self.state.lock().unwrap().last_key = None;
                }
                result
            }
            Some(Err(error)) => {
                self.state.lock().unwrap().last_key = None;
                (self.options.on_error)(&error.to_string());
                fallback(&windows, &range)
            }
            None => {
                self.state.lock().unwrap().last_key = None;
                fallback(&windows, &range)
            }
        }
    }

    /// Wait until every queued write has committed.
    pub fn flush(&self) {
        let (reply, done) = mpsc::channel();
        let started = self.sender.lock().unwrap().is_some();
        if started && self.send(Job::Flush(reply)) {
            let _ = done.recv();
        }
    }

    /// Close the store, waiting up to [`CLOSE_TIMEOUT`] for queued writes.
    pub fn close(&self) {
        let sender = {
            let mut sender = self.sender.lock().unwrap();
            self.closed.store(true, Ordering::SeqCst);
            sender.take()
        };
        let Some(sender) = sender else { return };
        let (reply, done) = mpsc::channel();
        if sender.send(Job::Close(reply)).is_ok() {
            match done.recv_timeout(CLOSE_TIMEOUT) {
                Ok(()) => {
                    if let Some(handle) = self.worker.lock().unwrap().take() {
                        let _ = handle.join();
                    }
                }
                Err(_) => (self.options.on_error)("Quota history shutdown timed out"),
            }
        }
    }
}

impl Drop for LimitsHistoryStore {
    fn drop(&mut self) {
        self.close();
    }
}

/// A screen rectangle (logical pixels).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// `historyBounds(owner, rect, workArea, zoom)`: where the history card
/// opens beside the owner window — right of it unless the owner sits in the
/// right half, flipping at screen edges, aligned 22px above the row.
pub fn history_bounds(owner: Rect, row: Rect, work_area: Rect, zoom: f64) -> Rect {
    let width = (310.0 * zoom).round().min(work_area.width - 16.0);
    let height = (420.0 * zoom).round().min(work_area.height - 16.0);
    let right = owner.x + owner.width + 8.0;
    let left = owner.x - width - 8.0;
    let prefer_left = owner.x + owner.width / 2.0 >= work_area.x + work_area.width / 2.0;
    let candidates = if prefer_left { [left, right] } else { [right, left] };
    let x = candidates
        .into_iter()
        .find(|c| *c >= work_area.x + 8.0 && c + width <= work_area.x + work_area.width - 8.0)
        .unwrap_or(owner.x + owner.width - width);
    Rect {
        x: (work_area.x + 8.0).max(x.min(work_area.x + work_area.width - width - 8.0)).round(),
        y: (work_area.y + 8.0)
            .max((owner.y + row.y * zoom - 22.0).min(work_area.y + work_area.height - height - 8.0))
            .round(),
        width,
        height,
    }
}

#[cfg(test)]
mod tests;
