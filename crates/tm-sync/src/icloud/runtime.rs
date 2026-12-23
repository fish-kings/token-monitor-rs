//! `createIcloudSyncRuntime`: drives an [`IcloudSyncStore`] — watching (a
//! native recursive watcher, upstream's `fs.watch(root, {recursive})`, with
//! a directory poll for roots that do not exist yet), debounced and periodic
//! reconciliation, throttled device publication, identity handoff, manual
//! deletion and subscription saves — and reduces the discovered records with
//! [`aggregate_devices`] into the stats the UI shows.
//!
//! Upstream's promise lifecycle maps to one worker thread per generation;
//! `start`/`stop` bump the generation so a late read or write from a stopped
//! generation cannot repaint a restarted runtime.

use std::io;
use std::path::PathBuf;
use std::sync::mpsc;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Map, Value};

use super::fsio::{IcloudError, descriptor_exhausted};
use super::store::{DeletedDevice, DiscoveredSubscriptions, IcloudSyncStore};
use crate::aggregate::{aggregate_devices, normalize_device_record};
use crate::normalize::iso;

/// `DEFAULT_RECONCILE_MS`.
pub const DEFAULT_RECONCILE_MS: u64 = 60_000;
/// `DISCOVERY_WAIT_MS`: lifecycle wait for a pending discovery.
pub const DISCOVERY_WAIT_MS: u64 = 15_000;
/// `DEFAULT_DEBOUNCE_MS`.
pub const DEFAULT_DEBOUNCE_MS: u64 = 1_000;
/// `ICLOUD_DEVICE_PUBLISH_INTERVAL_MS`.
pub const ICLOUD_DEVICE_PUBLISH_INTERVAL_MS: u64 = 60_000;
/// How often the runtime checks its watcher; a native change event wakes
/// it immediately, so this only paces the poll of roots created later.
pub const DEFAULT_WATCH_POLL_MS: u64 = 2_000;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;
/// An observer callback.
pub type Callback<T> = Arc<dyn Fn(&T) + Send + Sync>;
/// An override for the History stats fields (`historyPreview`,
/// `historyRevision`, `deviceHistoryRevision`). By default (`None`) the
/// runtime adds [`crate::history::history_stats`], as upstream's
/// `buildStats` does. An override is called with no records when History is
/// disabled.
pub type HistoryStats = Arc<dyn Fn(&[Value]) -> Map<String, Value> + Send + Sync>;

/// A change detector over the sync directories (`fs.watch`).
pub trait SyncWatcher: Send {
    /// `Ok(true)` when something changed since the previous poll.
    fn poll(&mut self) -> io::Result<bool>;
    /// Called once with a callback that wakes the runtime to poll now (a
    /// native watcher calls it on every change event).
    fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        let _ = wake;
    }
}

/// Creates a watcher over the given sync roots.
pub type WatchFactory = Arc<dyn Fn(&[PathBuf]) -> io::Result<Box<dyn SyncWatcher>> + Send + Sync>;

/// The default watcher: a signature over the names, sizes and mtimes of the
/// device, deletion and subscription directories. Missing directories are
/// empty; any other listing error fails the watcher.
pub struct PollWatcher {
    roots: Vec<PathBuf>,
    last: Option<Vec<(String, u64, i128)>>,
}

impl PollWatcher {
    pub fn new(roots: &[PathBuf]) -> Self {
        Self { roots: roots.to_vec(), last: None }
    }

    fn signature(&self) -> io::Result<Vec<(String, u64, i128)>> {
        let mut out = Vec::new();
        for root in &self.roots {
            for sub in ["devices", "deletions", "subscriptions"] {
                let dir = root.join(sub);
                let entries = match std::fs::read_dir(&dir) {
                    Ok(entries) => entries,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                for entry in entries {
                    let entry = entry?;
                    let Ok(meta) = entry.metadata() else { continue };
                    let mtime = meta
                        .modified()
                        .ok()
                        .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_nanos() as i128);
                    out.push((dir.join(entry.file_name()).to_string_lossy().into_owned(), meta.len(), mtime));
                }
            }
        }
        out.sort();
        Ok(out)
    }
}

impl SyncWatcher for PollWatcher {
    fn poll(&mut self) -> io::Result<bool> {
        let next = self.signature()?;
        let changed = self.last.as_ref().is_some_and(|last| *last != next);
        self.last = Some(next);
        Ok(changed)
    }
}

/// The default watcher: `fs.watch(root, {recursive: true})` over every sync
/// root that exists (native FSEvents / inotify / ReadDirectoryChangesW via
/// `notify`); roots that do not exist yet are polled until they appear.
/// A watch error (descriptor budget exhausted, watcher failure) surfaces
/// from the next [`SyncWatcher::poll`], which retires the watcher like
/// upstream's `onWatcherError`.
pub struct NativeWatcher {
    _watcher: notify::RecommendedWatcher,
    shared: Arc<NativeShared>,
    missing: Option<PollWatcher>,
}

#[derive(Default)]
struct NativeShared {
    dirty: std::sync::atomic::AtomicBool,
    error: Mutex<Option<io::Error>>,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

fn notify_io_error(error: notify::Error) -> io::Error {
    match error.kind {
        notify::ErrorKind::Io(io) => io,
        notify::ErrorKind::MaxFilesWatch => io::Error::from_raw_os_error(28),
        other => io::Error::other(format!("{other:?}")),
    }
}

impl NativeWatcher {
    pub fn new(roots: &[PathBuf]) -> io::Result<Self> {
        use notify::Watcher as _;
        let shared = Arc::new(NativeShared::default());
        let sink = shared.clone();
        let mut watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            match result {
                Ok(event) if matches!(event.kind, notify::EventKind::Access(_)) => return,
                Ok(_) => sink.dirty.store(true, std::sync::atomic::Ordering::SeqCst),
                Err(error) => *lock(&sink.error) = Some(notify_io_error(error)),
            }
            let wake = lock(&sink.wake).clone();
            if let Some(wake) = wake {
                wake();
            }
        })
        .map_err(notify_io_error)?;
        let mut missing = Vec::new();
        for root in roots {
            if root.is_dir() {
                watcher.watch(root, notify::RecursiveMode::Recursive).map_err(notify_io_error)?;
            } else {
                missing.push(root.clone());
            }
        }
        let missing = (!missing.is_empty()).then(|| PollWatcher::new(&missing));
        Ok(Self { _watcher: watcher, shared, missing })
    }
}

impl SyncWatcher for NativeWatcher {
    fn poll(&mut self) -> io::Result<bool> {
        if let Some(error) = lock(&self.shared.error).take() {
            return Err(error);
        }
        let mut changed = self.shared.dirty.swap(false, std::sync::atomic::Ordering::SeqCst);
        if let Some(missing) = self.missing.as_mut() {
            changed |= missing.poll()?;
        }
        Ok(changed)
    }

    fn set_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.shared.wake) = Some(wake);
    }
}

/// The default [`WatchFactory`]: [`NativeWatcher`].
pub fn default_watch_factory() -> WatchFactory {
    Arc::new(|roots| Ok(Box::new(NativeWatcher::new(roots)?) as Box<dyn SyncWatcher>))
}

/// A [`WatchFactory`] that only polls ([`PollWatcher`]).
pub fn poll_watch_factory() -> WatchFactory {
    Arc::new(|roots| Ok(Box::new(PollWatcher::new(roots)) as Box<dyn SyncWatcher>))
}

/// `createIcloudSyncRuntime(options)`.
#[derive(Clone)]
pub struct RuntimeOptions {
    pub store: Arc<IcloudSyncStore>,
    pub now: Clock,
    pub debounce_ms: u64,
    pub reconcile_ms: u64,
    pub stale_after_ms: u64,
    /// `devicePublishIntervalMs` (0 publishes every write immediately).
    pub device_publish_interval_ms: u64,
    pub watch_poll_ms: u64,
    pub discovery_wait_ms: u64,
    pub watch_factory: WatchFactory,
    pub history_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    pub history_stats: Option<HistoryStats>,
    pub on_stats: Option<Callback<Value>>,
    pub on_status: Option<Callback<RuntimeStatus>>,
    pub on_error: Option<Callback<IcloudError>>,
    pub on_subscriptions: Option<Callback<Value>>,
    /// The current Device ID and former identities awaiting cleanup.
    pub device_id: Option<String>,
    pub retired_device_ids: Vec<String>,
}

impl RuntimeOptions {
    pub fn new(store: Arc<IcloudSyncStore>) -> Self {
        Self {
            store,
            now: Arc::new(|| chrono::Utc::now().timestamp_millis()),
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            reconcile_ms: DEFAULT_RECONCILE_MS,
            stale_after_ms: 0,
            device_publish_interval_ms: 0,
            watch_poll_ms: DEFAULT_WATCH_POLL_MS,
            discovery_wait_ms: DISCOVERY_WAIT_MS,
            watch_factory: default_watch_factory(),
            history_enabled: Arc::new(|| true),
            history_stats: None,
            on_stats: None,
            on_status: None,
            on_error: None,
            on_subscriptions: None,
            device_id: None,
            retired_device_ids: Vec::new(),
        }
    }
}

/// `getStatus()`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub state: String,
    pub availability: String,
    pub supported: bool,
    pub reason: String,
    pub root: String,
    pub device_count: usize,
    pub last_successful_reconciliation: String,
    pub last_write_at: String,
    pub last_error_category: String,
    pub last_reconcile_error_category: String,
    pub last_subscription_reconcile_error_category: String,
    pub watcher: String,
    pub reconciliation: String,
    pub subscription_revision: String,
}

/// The result of [`IcloudSyncRuntime::write_device`].
pub struct DeviceWrite(mpsc::Receiver<bool>);

impl DeviceWrite {
    fn ready(value: bool) -> Self {
        let (tx, rx) = mpsc::channel();
        let _ = tx.send(value);
        Self(rx)
    }

    /// Wait for publication: `true` when the write is visible, `false` when it
    /// failed, was superseded by a newer queued write or the runtime stopped.
    pub fn wait(self) -> bool {
        self.0.recv().unwrap_or(false)
    }
}

struct Handoff {
    new_id: String,
    retired: Vec<String>,
}

struct PendingWrite {
    record: Value,
    retired: Vec<String>,
    tx: mpsc::Sender<bool>,
}

struct State {
    active: bool,
    stopping: bool,
    needs_teardown: bool,
    generation: u64,
    watcher: Option<Box<dyn SyncWatcher>>,
    watcher_state: &'static str,
    watcher_failed: bool,
    next_watch_poll: Option<Instant>,
    next_periodic: Option<Instant>,
    debounce_at: Option<Instant>,
    reconcile_running: bool,
    reconcile_token: u64,
    reconcile_again: bool,
    reconcile_epoch: u64,
    local_record: Option<Value>,
    pending_handoff: Option<Handoff>,
    overlay_allowed: bool,
    successful_device_writes: u64,
    last_device_write_settled_at: Option<Instant>,
    device_write_deadline: Option<Instant>,
    pending_device_write: Option<PendingWrite>,
    publish_in_flight: bool,
    records: Vec<Value>,
    stats: Option<Value>,
    subscription_document: Option<Value>,
    last_subscription_revision: Option<String>,
    last_successful_reconciliation: String,
    last_write_at: String,
    last_error_category: String,
    last_reconcile_error_category: String,
    last_subscription_reconcile_error_category: String,
    reconcile_state: &'static str,
}

enum Effect {
    Stats(Value),
    Status,
    Error(IcloudError),
    Subscriptions(Value),
}

struct Inner {
    options: RuntimeOptions,
    state: Mutex<State>,
    cv: Condvar,
    /// A native watch event arrived: poll the watcher now.
    watch_signal: std::sync::atomic::AtomicBool,
}

/// The iCloud sync runtime.
#[derive(Clone)]
pub struct IcloudSyncRuntime {
    inner: Arc<Inner>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn record_id(record: &Value) -> String {
    ["deviceId", "id"]
        .iter()
        .filter_map(|k| record.get(*k))
        .map(crate::delta::js_string)
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// `mergeByDeviceId(records, localRecord, {includeLocalRecord})`.
pub fn merge_by_device_id(records: &[Value], local: Option<&Value>, include_local: bool) -> Vec<Value> {
    let mut out: Vec<(String, Value)> = Vec::new();
    let mut put = |record: &Value| {
        let id = record_id(record);
        if id.is_empty() || !record.is_object() {
            return;
        }
        match out.iter_mut().find(|(k, _)| *k == id) {
            Some(slot) => slot.1 = record.clone(),
            None => out.push((id, record.clone())),
        }
    };
    records.iter().for_each(&mut put);
    if include_local && let Some(local) = local {
        put(local);
    }
    out.into_iter().map(|(_, v)| v).collect()
}

fn stopped() -> IcloudError {
    IcloudError::new("icloud_stopped", "iCloud sync is stopped")
}

impl IcloudSyncRuntime {
    /// `createIcloudSyncRuntime(options)`.
    pub fn new(options: RuntimeOptions) -> Self {
        let state = State {
            active: false,
            stopping: false,
            needs_teardown: false,
            generation: 0,
            watcher: None,
            watcher_state: "inactive",
            watcher_failed: false,
            next_watch_poll: None,
            next_periodic: None,
            debounce_at: None,
            reconcile_running: false,
            reconcile_token: 0,
            reconcile_again: false,
            reconcile_epoch: 0,
            local_record: None,
            pending_handoff: None,
            overlay_allowed: true,
            successful_device_writes: 0,
            last_device_write_settled_at: None,
            device_write_deadline: None,
            pending_device_write: None,
            publish_in_flight: false,
            records: Vec::new(),
            stats: None,
            subscription_document: None,
            last_subscription_revision: None,
            last_successful_reconciliation: String::new(),
            last_write_at: String::new(),
            last_error_category: String::new(),
            last_reconcile_error_category: String::new(),
            last_subscription_reconcile_error_category: String::new(),
            reconcile_state: "idle",
        };
        Self {
            inner: Arc::new(Inner {
                options,
                state: Mutex::new(state),
                cv: Condvar::new(),
                watch_signal: std::sync::atomic::AtomicBool::new(false),
            }),
        }
    }

    fn store(&self) -> &IcloudSyncStore {
        &self.inner.options.store
    }

    fn now(&self) -> i64 {
        (self.inner.options.now)()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        lock(&self.inner.state)
    }

    fn public_status(&self, state: &State) -> RuntimeStatus {
        let source = self.store().status();
        let mut status = if source.state.is_empty() {
            if source.supported { "waiting".into() } else { "unavailable".into() }
        } else {
            source.state.clone()
        };
        if !state.active && status != "unsupported" {
            status = "stopped".into();
        }
        let root = if source.root.is_empty() { "[redacted]/Token Monitor/rs-sync-v1".into() } else { source.root };
        let last_error = if state.last_error_category.is_empty() {
            source.last_error_category
        } else {
            state.last_error_category.clone()
        };
        RuntimeStatus {
            state: status,
            availability: if source.available { "available" } else { "unavailable" }.into(),
            supported: source.supported,
            reason: source.reason,
            root,
            device_count: state.records.len(),
            last_successful_reconciliation: state.last_successful_reconciliation.clone(),
            last_write_at: state.last_write_at.clone(),
            last_error_category: last_error,
            last_reconcile_error_category: state.last_reconcile_error_category.clone(),
            last_subscription_reconcile_error_category: state.last_subscription_reconcile_error_category.clone(),
            watcher: state.watcher_state.into(),
            reconciliation: state.reconcile_state.into(),
            subscription_revision: state.last_subscription_revision.clone().unwrap_or_default(),
        }
    }

    fn emit(&self, effects: Vec<Effect>) {
        let o = &self.inner.options;
        for effect in effects {
            match effect {
                Effect::Stats(stats) => {
                    if let Some(cb) = &o.on_stats {
                        cb(&stats);
                    }
                }
                Effect::Status => {
                    if let Some(cb) = &o.on_status {
                        let status = self.status();
                        cb(&status);
                    }
                }
                Effect::Error(error) => {
                    if let Some(cb) = &o.on_error {
                        cb(&error);
                    }
                }
                Effect::Subscriptions(doc) => {
                    if let Some(cb) = &o.on_subscriptions {
                        cb(&doc);
                    }
                }
            }
        }
    }

    fn build_stats(&self, records: &[Value]) -> Value {
        let o = &self.inner.options;
        let now = self.now();
        let mut stats = aggregate_devices(records, o.stale_after_ms, now);
        let enabled = (o.history_enabled)();
        let history = match &o.history_stats {
            Some(history) => history(if enabled { records } else { &[] }),
            None => crate::history::history_stats(records, enabled, now),
        };
        if let Some(map) = stats.as_object_mut() {
            map.extend(history);
        }
        stats["fixedRangeRevisions"] = Value::Object(self.store().fixed_range_revisions());
        stats
    }

    /// `updateRecords(nextRecords, {publish, includeLocalRecord})`.
    fn update_records(&self, state: &mut State, next: &[Value], publish: bool, effects: &mut Vec<Effect>) {
        let include = state.overlay_allowed;
        let mut records = merge_by_device_id(next, state.local_record.as_ref(), include);
        if let Some(handoff) = &state.pending_handoff
            && let Some(former) = records.iter().find(|r| handoff.retired.contains(&record_id(r))).map(record_id)
        {
            // Use one former record until cleanup succeeds.
            records.retain(|r| {
                let id = record_id(r);
                id == former || (id != handoff.new_id && !handoff.retired.contains(&id))
            });
        }
        let stats = self.build_stats(&records);
        state.records = records;
        state.stats = Some(stats.clone());
        if publish {
            effects.push(Effect::Stats(stats));
        }
        effects.push(Effect::Status);
    }

    fn report_error(&self, state: &mut State, error: IcloudError, category: &str, effects: &mut Vec<Effect>) {
        state.last_error_category = if category.is_empty() { "icloud-sync-error".into() } else { category.into() };
        effects.push(Effect::Error(IcloudError { code: state.last_error_category.clone(), ..error }));
        effects.push(Effect::Status);
    }

    fn schedule_reconcile(&self, state: &mut State) {
        if !state.active {
            return;
        }
        state.debounce_at = Some(Instant::now() + Duration::from_millis(self.inner.options.debounce_ms));
        self.inner.cv.notify_all();
    }

    fn on_watcher_error(&self, state: &mut State, error: &io::Error, effects: &mut Vec<Effect>) {
        if !state.active {
            return;
        }
        // Keep polling via reconciliation once watching failed.
        state.watcher_state = "unavailable";
        state.watcher_failed = true;
        state.watcher = None;
        state.next_watch_poll = None;
        let category = if descriptor_exhausted(error) { "watcher-descriptor-exhausted" } else { "watcher-failed" };
        self.report_error(state, IcloudError::io(error), category, effects);
        self.schedule_reconcile(state);
    }

    fn start_watcher(&self, state: &mut State, effects: &mut Vec<Effect>) {
        if !state.active {
            return;
        }
        let source = self.store().status();
        if !source.available || (!source.state.is_empty() && source.state != "available") {
            state.watcher_state = "unavailable";
            return;
        }
        let paths = self.store().paths();
        let roots = vec![paths.rs.sync_root, paths.upstream.sync_root];
        match (self.inner.options.watch_factory)(&roots) {
            Ok(mut watcher) => {
                // Never takes the state lock: the watcher is dropped under
                // it, and dropping a native watcher joins its event thread.
                let weak = Arc::downgrade(&self.inner);
                watcher.set_wake(Arc::new(move || {
                    if let Some(inner) = weak.upgrade() {
                        inner.watch_signal.store(true, std::sync::atomic::Ordering::SeqCst);
                        inner.cv.notify_all();
                    }
                }));
                state.watcher = Some(watcher);
                state.watcher_state = "active";
                state.next_watch_poll = Some(Instant::now());
                self.inner.cv.notify_all();
            }
            Err(error) => self.on_watcher_error(state, &error, effects),
        }
    }

    /// `reconcile(reason)`: discover devices and subscriptions and republish.
    /// Concurrent calls within a generation coalesce into one queued rerun.
    pub fn reconcile(&self) -> Option<Value> {
        let mut state = self.lock();
        if !state.active {
            return state.stats.clone();
        }
        if state.reconcile_running {
            state.reconcile_again = true;
            let epoch = state.reconcile_epoch;
            while state.reconcile_running && state.reconcile_epoch == epoch {
                state = self.inner.cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            return state.stats.clone();
        }
        state.reconcile_token += 1;
        let token = state.reconcile_token;
        state.reconcile_running = true;
        state.reconcile_state = "running";
        let generation = state.generation;
        drop(state);
        self.emit(vec![Effect::Status]);
        loop {
            let writes_at_start = self.lock().successful_device_writes;
            self.reconcile_once(generation, writes_at_start);
            let mut state = self.lock();
            if state.reconcile_token != token {
                break;
            }
            if state.reconcile_again && state.active && state.generation == generation {
                state.reconcile_again = false;
                continue;
            }
            state.reconcile_again = false;
            state.reconcile_running = false;
            state.reconcile_epoch += 1;
            self.inner.cv.notify_all();
            break;
        }
        self.lock().stats.clone()
    }

    fn reconcile_once(&self, generation: u64, writes_at_start: u64) {
        let store = self.store();
        let fenced = |s: &State| !s.active || s.generation != generation;
        let discovered = store.discover_devices();
        if fenced(&self.lock()) {
            return;
        }
        let subscriptions = store.discover_subscriptions();
        let mut effects = Vec::new();
        let mut state = self.lock();
        if fenced(&state) {
            return;
        }
        if state.watcher.is_none() && !state.watcher_failed && store.status().available {
            self.start_watcher(&mut state, &mut effects);
        }
        state.last_subscription_reconcile_error_category =
            subscriptions.errors.first().map(|e| e.category.clone()).unwrap_or_default();
        state.last_reconcile_error_category = discovered
            .errors
            .first()
            .map(|e| e.category.clone())
            .unwrap_or_else(|| state.last_subscription_reconcile_error_category.clone());
        if state.last_reconcile_error_category.is_empty() {
            // A clean reconciliation clears the live error.
            state.last_error_category.clear();
            store.clear_error();
        } else {
            state.last_error_category = state.last_reconcile_error_category.clone();
        }
        let local_id = state.local_record.as_ref().map(record_id).unwrap_or_default();
        let discovered_local = !local_id.is_empty() && discovered.records.iter().any(|r| record_id(r) == local_id);
        let discovery_succeeded = discovered.status.available && discovered.errors.is_empty();
        let local_visible = (!local_id.is_empty()).then(|| store.is_device_visible(&local_id, None));
        // A known tombstone stays authoritative during unrelated read errors.
        if local_visible == Some(false) {
            state.overlay_allowed = false;
        } else if !local_id.is_empty() && discovery_succeeded && !discovered_local {
            if writes_at_start != state.successful_device_writes {
                state.reconcile_again = true;
            } else if local_visible.is_none() {
                state.overlay_allowed = false;
            }
        }
        let records = store.last_good_devices();
        self.update_records(&mut state, &records, false, &mut effects);
        let winner_token = subscriptions.revision_token.clone();
        if state.last_subscription_revision.as_deref() != Some(winner_token.as_str()) {
            state.last_subscription_revision = Some(winner_token.clone());
            state.subscription_document = subscriptions.winner.as_ref().map(|w| {
                let mut doc = w.to_json();
                doc["revisionToken"] = Value::String(winner_token.clone());
                doc
            });
            // An absent writer file is not an authoritative empty list.
            if let Some(doc) = &state.subscription_document {
                effects.push(Effect::Subscriptions(doc.clone()));
            }
        }
        state.last_successful_reconciliation = iso(self.now());
        state.reconcile_state = "idle";
        if let Some(stats) = state.stats.clone() {
            effects.push(Effect::Stats(stats));
        }
        effects.push(Effect::Status);
        drop(state);
        self.emit(effects);
    }

    /// `start()`: begin watching and reconciling; waits up to
    /// [`DISCOVERY_WAIT_MS`] for the first discovery.
    pub fn start(&self) -> RuntimeStatus {
        let mut state = self.lock();
        while state.stopping {
            state = self.inner.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        if state.active {
            return self.public_status(&state);
        }
        let o = &self.inner.options;
        state.needs_teardown = true;
        if let Some(id) = o.device_id.as_ref().filter(|_| !o.retired_device_ids.is_empty()) {
            state.pending_handoff = Some(Handoff {
                new_id: id.clone(),
                retired: o.retired_device_ids.iter().filter(|r| *r != id).cloned().collect(),
            });
        }
        state.active = true;
        state.generation += 1;
        let generation = state.generation;
        state.reconcile_state = "idle";
        state.last_error_category.clear();
        state.watcher_failed = false;
        state.watcher_state = if self.store().status().available { "starting" } else { "unavailable" };
        let mut effects = Vec::new();
        self.start_watcher(&mut state, &mut effects);
        state.next_periodic = (o.reconcile_ms > 0).then(|| Instant::now() + Duration::from_millis(o.reconcile_ms));
        drop(state);
        effects.push(Effect::Status);
        self.emit(effects);

        let worker = self.clone();
        std::thread::Builder::new()
            .name("icloud-sync".into())
            .spawn(move || worker.worker_loop(generation))
            .expect("spawn iCloud sync worker");

        let (tx, rx) = mpsc::channel();
        let startup = self.clone();
        std::thread::spawn(move || {
            startup.reconcile();
            let _ = tx.send(());
        });
        let finished = rx.recv_timeout(Duration::from_millis(o.discovery_wait_ms)).is_ok();
        let mut state = self.lock();
        if !finished && state.active && state.generation == generation {
            let mut effects = Vec::new();
            state.last_reconcile_error_category = "icloud-discovery-timeout".into();
            let error = IcloudError::new("icloud-discovery-timeout", "iCloud discovery timed out");
            self.report_error(&mut state, error, "icloud-discovery-timeout", &mut effects);
            drop(state);
            self.emit(effects);
            return self.status();
        }
        self.public_status(&state)
    }

    fn worker_loop(&self, generation: u64) {
        loop {
            let mut state = self.lock();
            if !state.active || state.generation != generation {
                return;
            }
            let now = Instant::now();
            let o = &self.inner.options;
            if state.debounce_at.is_some_and(|at| at <= now) {
                state.debounce_at = None;
                drop(state);
                self.reconcile();
                continue;
            }
            if state.next_periodic.is_some_and(|at| at <= now) {
                state.next_periodic = Some(now + Duration::from_millis(o.reconcile_ms.max(1)));
                drop(state);
                self.reconcile();
                continue;
            }
            if state.pending_device_write.is_some() && !state.publish_in_flight {
                let due = match state.last_device_write_settled_at {
                    None => now,
                    Some(at) => at + Duration::from_millis(o.device_publish_interval_ms),
                };
                if due <= now {
                    state.device_write_deadline = None;
                    drop(state);
                    self.drain_device_write(generation);
                    continue;
                }
                // Keep the first deadline during continuous activity.
                state.device_write_deadline.get_or_insert(due);
            }
            if self.inner.watch_signal.swap(false, std::sync::atomic::Ordering::SeqCst)
                && state.next_watch_poll.is_some()
            {
                state.next_watch_poll = Some(now);
            }
            if state.next_watch_poll.is_some_and(|at| at <= now)
                && let Some(mut watcher) = state.watcher.take()
            {
                state.next_watch_poll = Some(now + Duration::from_millis(o.watch_poll_ms.max(1)));
                drop(state);
                let result = watcher.poll();
                let mut state = self.lock();
                if !state.active || state.generation != generation {
                    return;
                }
                let mut effects = Vec::new();
                match result {
                    Ok(changed) => {
                        if state.watcher.is_none() && !state.watcher_failed {
                            state.watcher = Some(watcher);
                        }
                        if changed {
                            self.schedule_reconcile(&mut state);
                        }
                    }
                    Err(error) => self.on_watcher_error(&mut state, &error, &mut effects),
                }
                drop(state);
                self.emit(effects);
                continue;
            }
            let deadline = [state.debounce_at, state.next_periodic, state.device_write_deadline, state.next_watch_poll]
                .into_iter()
                .flatten()
                .min();
            let wait = deadline
                .map_or(Duration::from_secs(1), |d| d.saturating_duration_since(now))
                .max(Duration::from_millis(1));
            let _unused = self.inner.cv.wait_timeout(state, wait.min(Duration::from_secs(1)));
        }
    }

    fn drain_device_write(&self, generation: u64) {
        let mut state = self.lock();
        if !state.active || state.generation != generation || state.publish_in_flight {
            return;
        }
        let Some(entry) = state.pending_device_write.take() else { return };
        state.publish_in_flight = true;
        drop(state);
        let visible = self.publish_device(&entry.record, &entry.retired, generation);
        let mut state = self.lock();
        state.publish_in_flight = false;
        if state.active {
            state.last_device_write_settled_at = Some(Instant::now());
        }
        self.inner.cv.notify_all();
        drop(state);
        let _ = entry.tx.send(visible);
    }

    /// `stop()`: fence the generation, wait for a pending discovery (bounded),
    /// an in-flight publication and the store's accepted mutations.
    pub fn stop(&self) {
        let mut state = self.lock();
        if state.stopping {
            while state.stopping {
                state = self.inner.cv.wait(state).unwrap_or_else(|e| e.into_inner());
            }
            return;
        }
        if !state.active && !state.needs_teardown {
            return;
        }
        state.needs_teardown = false;
        state.stopping = true;
        state.active = false;
        state.generation += 1;
        state.debounce_at = None;
        state.next_periodic = None;
        state.next_watch_poll = None;
        state.reconcile_again = false;
        state.device_write_deadline = None;
        if let Some(pending) = state.pending_device_write.take() {
            let _ = pending.tx.send(false);
        }
        state.last_device_write_settled_at = None;
        state.watcher = None;
        state.watcher_state = "inactive";
        state.reconcile_state = "idle";
        // Last-good records stay; only the writer overlay belongs to the old lifetime.
        state.local_record = None;
        state.pending_handoff = None;
        state.overlay_allowed = true;
        self.inner.cv.notify_all();
        drop(state);
        self.emit(vec![Effect::Status]);

        let deadline = Instant::now() + Duration::from_millis(self.inner.options.discovery_wait_ms);
        let mut state = self.lock();
        while state.reconcile_running {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            state = self.inner.cv.wait_timeout(state, deadline - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        while state.publish_in_flight {
            state = self.inner.cv.wait(state).unwrap_or_else(|e| e.into_inner());
        }
        drop(state);
        self.store().close();
        let mut state = self.lock();
        state.stopping = false;
        self.inner.cv.notify_all();
    }

    /// `writeDevice(record, {retiredDeviceIds})`.
    pub fn write_device(&self, record: &Value, retired_device_ids: &[String]) -> DeviceWrite {
        let mut state = self.lock();
        if !state.active {
            return DeviceWrite::ready(false);
        }
        let local = normalize_device_record(record, self.now());
        let local_id = record_id(&local);
        state.local_record = Some(local);
        // Until the handoff succeeds the former identity supplies usage;
        // overlaying the new ID after a failed publish would double count.
        if retired_device_ids.iter().any(|id| *id != local_id) {
            state.overlay_allowed = false;
            state.pending_handoff = Some(Handoff {
                new_id: local_id.clone(),
                retired: retired_device_ids.iter().filter(|id| **id != local_id).cloned().collect(),
            });
        }
        let generation = state.generation;
        if self.inner.options.device_publish_interval_ms == 0 {
            drop(state);
            return DeviceWrite::ready(self.publish_device(record, retired_device_ids, generation));
        }
        let (tx, rx) = mpsc::channel();
        if let Some(previous) = state.pending_device_write.replace(PendingWrite {
            record: record.clone(),
            retired: retired_device_ids.to_vec(),
            tx,
        }) {
            let _ = previous.tx.send(false);
        }
        if !self.store().is_device_visible(&local_id, None) {
            state.overlay_allowed = false;
        }
        let mut effects = Vec::new();
        let records = self.store().last_good_devices();
        self.update_records(&mut state, &records, true, &mut effects);
        self.inner.cv.notify_all();
        drop(state);
        self.emit(effects);
        DeviceWrite(rx)
    }

    fn publish_device(&self, record: &Value, retired: &[String], generation: u64) -> bool {
        let Some(device_id) = self.lock().local_record.as_ref().map(record_id) else { return false };
        let result = self.store().write_device(record, retired);
        let mut state = self.lock();
        if !state.active || state.generation != generation {
            return false;
        }
        let mut effects = Vec::new();
        let visible = match result {
            Ok(written) => {
                let visible = self.store().is_device_visible(&device_id, Some(written.document.revision));
                if !visible {
                    state.overlay_allowed = false;
                } else if retired.iter().any(|id| *id != device_id) {
                    state.overlay_allowed = true;
                }
                if !written.skipped {
                    // Only a real publish may lift a tombstone's suppression.
                    state.overlay_allowed = visible;
                    state.last_write_at = iso(self.now());
                    if visible {
                        state.successful_device_writes += 1;
                    }
                }
                if visible
                    && state
                        .pending_handoff
                        .as_ref()
                        .is_some_and(|h| h.new_id == device_id && h.retired.iter().all(|id| retired.contains(id)))
                {
                    state.pending_handoff = None;
                }
                state.last_error_category = if state.last_reconcile_error_category.is_empty() {
                    state.last_subscription_reconcile_error_category.clone()
                } else {
                    state.last_reconcile_error_category.clone()
                };
                let cached = self.store().last_good_devices();
                let next: Vec<Value> = if state.overlay_allowed {
                    cached
                } else {
                    cached.into_iter().filter(|r| record_id(r) != device_id).collect()
                };
                self.update_records(&mut state, &next, true, &mut effects);
                visible
            }
            Err(error) => {
                let code = if error.code.is_empty() { "device-write-failed".to_string() } else { error.code.clone() };
                self.report_error(&mut state, error, &code, &mut effects);
                // The collected record stays visible while iCloud is down.
                let records = self.store().last_good_devices();
                self.update_records(&mut state, &records, true, &mut effects);
                false
            }
        };
        drop(state);
        self.emit(effects);
        visible
    }

    fn fenced_error(&self, generation: u64) -> Option<IcloudError> {
        let state = self.lock();
        (!state.active || state.generation != generation).then(stopped)
    }

    fn fail(&self, generation: u64, error: IcloudError, fallback: &str) -> IcloudError {
        let mut state = self.lock();
        if !state.active || state.generation != generation {
            return error;
        }
        let mut effects = Vec::new();
        let code = if error.code.is_empty() { fallback.to_string() } else { error.code.clone() };
        self.report_error(&mut state, error.clone(), &code, &mut effects);
        drop(state);
        self.emit(effects);
        error
    }

    /// `deleteDevice(deviceId)`: manual removal of a confirmed-stale device.
    pub fn delete_device(&self, device_id: &str) -> Result<DeletedDevice, IcloudError> {
        let generation = {
            let state = self.lock();
            if !state.active {
                return Err(stopped());
            }
            state.generation
        };
        let result = match self.store().delete_device(device_id, true) {
            Ok(result) => result,
            Err(error) => return Err(self.fail(generation, error, "device-delete-failed")),
        };
        if let Some(error) = self.fenced_error(generation) {
            return Err(error);
        }
        {
            let mut state = self.lock();
            if state.local_record.as_ref().map(record_id).as_deref() == Some(device_id) {
                state.local_record = None;
                state.overlay_allowed = false;
            }
        }
        self.reconcile();
        if let Some(error) = self.fenced_error(generation) {
            return Err(error);
        }
        Ok(result)
    }

    /// `saveSubscriptions(subscriptions, baseRevision)`.
    pub fn save_subscriptions(
        &self,
        subscriptions: &[Value],
        base_revision: &str,
    ) -> Result<DiscoveredSubscriptions, IcloudError> {
        let generation = {
            let state = self.lock();
            if !state.active {
                return Err(stopped());
            }
            state.generation
        };
        let result = match self.store().write_subscriptions(subscriptions, base_revision) {
            Ok(result) => result,
            Err(error) => {
                if self.fenced_error(generation).is_none() && error.code == "stale_write" {
                    // Anchor the renderer's re-read to the deterministic winner.
                    self.reconcile();
                }
                return Err(self.fail(generation, error, "subscription-write-failed"));
            }
        };
        if let Some(error) = self.fenced_error(generation) {
            return Err(error);
        }
        {
            let mut state = self.lock();
            state.last_write_at = iso(self.now());
            state.last_error_category.clear();
        }
        self.reconcile();
        if let Some(error) = self.fenced_error(generation) {
            return Err(error);
        }
        if let Some(winner) = &result.winner {
            let mut doc = winner.to_json();
            doc["revisionToken"] = Value::String(result.revision_token.clone());
            {
                let mut state = self.lock();
                state.last_subscription_revision = Some(result.revision_token.clone());
                state.subscription_document = Some(doc.clone());
            }
            self.emit(vec![Effect::Subscriptions(doc)]);
        }
        Ok(result)
    }

    /// `getDevices()`.
    pub fn devices(&self) -> Vec<Value> {
        self.lock().records.clone()
    }

    /// `getHistory()`: the merged History of every record (none when History
    /// is disabled).
    pub fn history(&self) -> Value {
        let records = self.devices();
        let enabled = (self.inner.options.history_enabled)();
        crate::history::aggregate_history(if enabled { records.as_slice() } else { &[] }, None, self.now())
    }

    /// `getStats()`.
    pub fn stats(&self) -> Option<Value> {
        self.lock().stats.clone()
    }

    /// `getStatus()`.
    pub fn status(&self) -> RuntimeStatus {
        let state = self.lock();
        self.public_status(&state)
    }

    /// `getSubscriptions()`.
    pub fn subscriptions(&self) -> Option<Value> {
        self.lock().subscription_document.clone()
    }

    /// `readFixedRange(...)`.
    pub fn read_fixed_range(&self, device_id: &str, name: &str, window: &Value, revision: &str) -> Option<Value> {
        self.store().read_fixed_range(device_id, name, window, revision)
    }

    /// `flush()`.
    pub fn flush(&self) -> Option<Value> {
        self.reconcile()
    }
}
