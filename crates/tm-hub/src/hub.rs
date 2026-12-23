//! The Hub core — transport-agnostic state and operations from upstream
//! `src/hub/server.js` (`createHub`): ingest, device deletion, stats,
//! subscriptions, shared settings, title policies, project pages,
//! persistence and the SSE fan-out bookkeeping. The HTTP layer lives in
//! `server.rs`; a host-mode app calls these methods directly (the
//! equivalent of upstream's worker-message path).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use anyhow::Result;
use bytes::Bytes;
use indexmap::IndexMap;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;

use crate::json::{now_iso, now_ms, truthy};
use crate::store::{DocName, Loaded, Store};
use crate::subscriptions::{
    empty_subscription_document, find_unsupported_currency, is_stale_subscription_write, subscription_document,
};
use tm_sync::aggregate::{aggregate_device_records, normalize_device_record};
use tm_sync::content::{
    ContentError, SHARED_SYNC_KINDS, TitlePolicyRequest, accepts_session_titles, empty_shared_sync_document,
    next_shared_sync_document, next_title_policy, normalize_title_policy, suspend_title_policy,
    sync_content_capability,
};
use tm_sync::delta::{UploadBaselines, UploadError};
use tm_sync::fixed_range::{
    DetailRow, daily_range_keys, decode_fixed_range_period, legacy_fixed_range_view, page_json, page_rows,
    ranges_match_device_day, redact_daily_range_snapshot, removed_paged_clients, restore_paged_client_sessions,
    snapshot_pages,
};
use tm_sync::fixed_range_uploads::{
    FixedRangeUploads, PublishedSnapshot, fixed_range_request_pages, has_current_fixed_range_observation,
    remember_fixed_range_observation, retire_fixed_range_snapshot, staged_page_json, without_fixed_range_observation,
};
use tm_sync::history::{aggregate_history, device_history_revision, history_preview, history_revision};
use tm_sync::limits::project_limit_plan_labels;
use tm_sync::merge::{has_session_titles, merge_sync_device_record, restore_device_history, strip_record_titles};
use tm_sync::payload::strip_session_text_from_device_record;
use tm_sync::project_pages::{ProjectUploads, expand_project_page, project_snapshot_matches, verify_project_rows};
use tm_sync::protocol::{
    FanoutInput, SSE_BACKLOG_LIMIT_BYTES, SseClientKinds, SseFrames, encode_sse_event, hub_stats_content_key,
    prepare_sse_fanout, sse_frame_for_client,
};

/// Default file name inside the app's data directory.
pub const DEFAULT_DATA_FILE: &str = "rs-hub.sqlite";
pub const DEFAULT_PORT: u16 = 17321;
/// `DEFAULT_STALE_AFTER_MS`: ten minutes.
pub const DEFAULT_STALE_AFTER_MS: i64 = 10 * 60 * 1000;
/// Node `res.write()` reports backpressure past its high-water mark.
const SSE_HIGH_WATER_BYTES: usize = 64 * 1024;
const HEARTBEAT: Duration = Duration::from_secs(30);

/// Latest `hubBuildRegistry.json` entries for `core` and `node-hub`.
const HUB_BUILD_SCHEMA_VERSION: i64 = 1;
const HUB_BUILD_CORE: (i64, &str) = (177, "sha256:9f006c92e598694d118fbac6f8002f7583891ce24c18855acb4838442f37a8d3");
const HUB_BUILD_NODE: (i64, &str) = (23, "sha256:186c872a71cfe16d2c5abc24f20cd38cf6d2e49d15339a694a3b2562a6e16abb");

/// `currentHubBuild('node-hub')`
pub fn current_hub_build() -> Value {
    json!({
        "schemaVersion": HUB_BUILD_SCHEMA_VERSION, "runtime": "node-hub",
        "coreRevision": HUB_BUILD_CORE.0, "coreBuildId": HUB_BUILD_CORE.1,
        "runtimeRevision": HUB_BUILD_NODE.0, "runtimeBuildId": HUB_BUILD_NODE.1
    })
}

/// Hub settings. `host`/`port` are the listener; `https_url` selects the
/// same-machine HTTPS reverse proxy (loopback listener, advertised URL).
#[derive(Debug, Clone)]
pub struct HubConfig {
    pub host: String,
    pub port: u16,
    pub secret: String,
    pub data_path: PathBuf,
    pub https_url: String,
    /// `app` (Host mode) or `standalone`; reported by `/api/health`.
    pub deployment: Option<String>,
    pub sync_session_titles: bool,
    pub stale_after_ms: i64,
    pub broadcast_delay_ms: u64,
    /// 0 persists every write; otherwise usage uploads batch with a fixed
    /// first-upload deadline.
    pub persist_interval_ms: u64,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".into(),
            port: DEFAULT_PORT,
            secret: String::new(),
            data_path: PathBuf::from(DEFAULT_DATA_FILE),
            https_url: String::new(),
            deployment: Some("app".into()),
            sync_session_titles: false,
            stale_after_ms: DEFAULT_STALE_AFTER_MS,
            broadcast_delay_ms: 100,
            persist_interval_ms: 0,
        }
    }
}

/// A rejected Hub operation, mapped to upstream's status codes by the HTTP
/// layer.
#[derive(Debug)]
pub enum HubError {
    Stopping,
    DeviceIdRequired,
    BadRequest(String),
    /// `409 stale_write` with the current document.
    Stale(Value),
    Forbidden(&'static str, String),
    Upload(UploadError),
    Storage(anyhow::Error),
}

impl std::fmt::Display for HubError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HubError::Stopping => f.write_str("Hub is stopping"),
            HubError::DeviceIdRequired => f.write_str("deviceId_required"),
            HubError::BadRequest(m) => f.write_str(m),
            HubError::Stale(_) => f.write_str("stale_write"),
            HubError::Forbidden(_, m) => f.write_str(m),
            HubError::Upload(e) => f.write_str(e.code),
            HubError::Storage(e) => write!(f, "{e:#}"),
        }
    }
}

impl std::error::Error for HubError {}

impl From<ContentError> for HubError {
    fn from(error: ContentError) -> Self {
        match error.code {
            "bad_request" => HubError::BadRequest(error.message),
            "stale_write" => HubError::Stale(error.current.unwrap_or(Value::Null)),
            "title_owner_changed" => HubError::Forbidden("title_owner_changed", error.message),
            // Exhausted revisions/generations: upstream throws (500).
            _ => HubError::Storage(anyhow::anyhow!(error.message)),
        }
    }
}

/// `(client id, frame receiver, queued bytes, blocked flag)`
pub(crate) type SseSubscription = (u64, mpsc::UnboundedReceiver<Bytes>, Arc<AtomicUsize>, Arc<AtomicBool>);

pub type StatsListener = Arc<dyn Fn(&Value, &str, &str) + Send + Sync>;

pub(crate) struct SseClient {
    pub id: u64,
    pub tx: mpsc::UnboundedSender<Bytes>,
    pub queued: Arc<AtomicUsize>,
    pub blocked_flag: Arc<AtomicBool>,
    pub freshness: bool,
    pub delta: bool,
    pub stream_revision: Option<i64>,
    pub blocked: bool,
    pub backlog_limit: usize,
    pub needs_snapshot: bool,
}

#[derive(Default)]
struct SseState {
    clients: Vec<SseClient>,
    last_content_key: String,
    last_stats: Option<Value>,
    stream_revision: i64,
    /// Bumped to cancel a queued broadcast.
    broadcast_generation: u64,
    broadcast_armed: bool,
    next_id: u64,
}

pub(crate) struct State {
    devices: IndexMap<String, Value>,
    subscriptions: Value,
    sync_settings: IndexMap<String, Value>,
    title_policies: IndexMap<String, Value>,
    /// Published rollups: `{revision, pageCount, pages}`.
    project_pages: IndexMap<String, Value>,
    /// Published fixed-range snapshots:
    /// `{observedAt, revision, ranges, pages, titleGeneration, retiredRevisions}`.
    fixed_ranges: IndexMap<String, Value>,
    fixed_range_uploads: FixedRangeUploads,
    /// `legacyRangeViews`: the four-name view of a daily publication, per
    /// `(device, revision)`.
    legacy_range_views: IndexMap<(String, String), Value>,
    store: Option<Store>,
    pending: IndexMap<DocName, ()>,
    persist_armed: bool,
    persist_generation: u64,
    pub(crate) stopping: bool,
    uploads: UploadBaselines,
    project_uploads: ProjectUploads,
    sse: SseState,
    listeners: Vec<(u64, StatsListener)>,
    next_listener: u64,
}

pub(crate) struct Inner {
    pub(crate) config: HubConfig,
    pub(crate) server_titles: bool,
    pub(crate) state: Mutex<State>,
    pub(crate) runtime: Mutex<Option<tokio::runtime::Runtime>>,
    pub(crate) handle: tokio::runtime::Handle,
}

impl Drop for Inner {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.lock().ok().and_then(|mut r| r.take()) {
            runtime.shutdown_background();
        }
    }
}

/// A Hub instance. Cheap to clone; all clones share one store.
#[derive(Clone)]
pub struct Hub {
    pub(crate) inner: Arc<Inner>,
}

fn device_docs(id: &str) -> DocName {
    DocName::Section("devices", id.to_string())
}

impl Hub {
    /// Opens the store and prepares the in-process Hub without a listener.
    pub fn open(config: HubConfig) -> Result<Hub> {
        let runtime =
            tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("tm-hub").enable_all().build()?;
        let handle = runtime.handle().clone();
        let server_titles = config.sync_session_titles;
        let (store, loaded) = Store::open(&config.data_path)?;
        let mut state = State {
            devices: IndexMap::new(),
            subscriptions: empty_subscription_document(),
            sync_settings: IndexMap::new(),
            title_policies: IndexMap::new(),
            project_pages: IndexMap::new(),
            fixed_ranges: IndexMap::new(),
            fixed_range_uploads: FixedRangeUploads::new(),
            legacy_range_views: IndexMap::new(),
            store: Some(store),
            pending: IndexMap::new(),
            persist_armed: false,
            persist_generation: 0,
            stopping: false,
            uploads: UploadBaselines::default(),
            project_uploads: ProjectUploads::default(),
            sse: SseState::default(),
            listeners: Vec::new(),
            next_listener: 0,
        };
        let changed = prepare_store(&mut state, loaded, server_titles);
        if !changed.is_empty() {
            let mut docs: Vec<(DocName, Option<Value>)> =
                changed.into_iter().map(|name| (name.clone(), doc_value(&state, &name))).collect();
            docs.push((DocName::Root, Some(root_doc())));
            state.store.as_mut().expect("store").write(&docs)?;
        }
        Ok(Hub {
            inner: Arc::new(Inner {
                config,
                server_titles,
                state: Mutex::new(state),
                runtime: Mutex::new(Some(runtime)),
                handle,
            }),
        })
    }

    pub fn config(&self) -> &HubConfig {
        &self.inner.config
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, State> {
        self.inner.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn weak(&self) -> Weak<Inner> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn from_weak(weak: &Weak<Inner>) -> Option<Hub> {
        weak.upgrade().map(|inner| Hub { inner })
    }

    // -- reads -------------------------------------------------------------

    /// `getStats()`
    pub fn get_stats(&self) -> Value {
        let state = self.lock();
        self.stats_locked(&state)
    }

    fn stats_locked(&self, state: &State) -> Value {
        let stale = self.inner.config.stale_after_ms;
        let now = now_ms();
        let mut stats = aggregate_device_records(state.devices.values(), stale.max(0) as u64, now);
        let history = aggregate_history(state.devices.values(), None, now);
        stats["staleAfterMs"] = json!(stale);
        stats["historyPreview"] = history_preview(&history);
        stats["historyRevision"] = json!(history_revision(&history));
        stats["deviceHistoryRevision"] = json!(device_history_revision(state.devices.values()));
        let revisions: Map<String, Value> = state
            .project_pages
            .iter()
            .filter(|(id, snapshot)| project_snapshot_matches(state.devices.get(*id), Some(snapshot)))
            .map(|(id, snapshot)| (id.clone(), snapshot["revision"].clone()))
            .collect();
        stats["allTimeProjectRevisions"] = Value::Object(revisions);
        let revisions: Map<String, Value> = state
            .fixed_ranges
            .keys()
            .filter_map(|id| fixed_ranges_for(state, id).map(|s| (id.clone(), s["revision"].clone())))
            .collect();
        stats["fixedRangeRevisions"] = Value::Object(revisions);
        stats["subscriptionsUpdatedAt"] =
            state.subscriptions.get("updatedAt").filter(|v| truthy(Some(v))).cloned().unwrap_or_else(|| json!(""));
        let mut markers = Map::new();
        for kind in SHARED_SYNC_KINDS {
            markers.insert(kind.into(), settings_doc(state, kind)["revision"].clone());
        }
        stats["syncSettingsRevisions"] = Value::Object(markers);
        project_limit_plan_labels(&mut stats, settings_doc(state, "limitAccountPresentation").get("value"));
        stats
    }

    /// `getHistory()`
    pub fn get_history(&self) -> Value {
        let state = self.lock();
        aggregate_history(state.devices.values(), None, now_ms())
    }

    /// `getDevices()` with shared plan labels projected (`GET /api/devices`).
    pub fn get_devices(&self) -> Value {
        let state = self.lock();
        let devices: Vec<Value> = state.devices.values().map(without_fixed_range_observation).collect();
        let mut out = json!({ "devices": devices });
        project_limit_plan_labels(&mut out, settings_doc(&state, "limitAccountPresentation").get("value"));
        out
    }

    pub fn device_count(&self) -> usize {
        self.lock().devices.len()
    }

    pub fn get_subscriptions(&self) -> Value {
        self.lock().subscriptions.clone()
    }

    pub fn get_sync_content(&self) -> Value {
        sync_content_capability(self.inner.server_titles)
    }

    /// `getSyncSettings(kind)`
    pub fn get_sync_settings(&self, kind: &str) -> Result<Value, HubError> {
        if !SHARED_SYNC_KINDS.contains(&kind) {
            return Err(HubError::BadRequest("unknown shared settings kind".into()));
        }
        Ok(settings_doc(&self.lock(), kind))
    }

    /// `getProjectPages(id)`: the readable published rollup.
    pub fn get_project_pages(&self, device_id: &str) -> Option<Value> {
        let state = self.lock();
        project_pages_for(&state, device_id).cloned()
    }

    pub(crate) fn fixed_ranges_locked<'a>(&self, state: &'a State, device_id: &str) -> Option<&'a Value> {
        fixed_ranges_for(state, device_id)
    }

    /// `getFixedRanges(id)`: the device's current fixed-range publication.
    pub fn get_fixed_ranges(&self, device_id: &str) -> Option<Value> {
        fixed_ranges_for(&self.lock(), device_id).cloned()
    }

    /// `GET /api/fixed-ranges?deviceId=…[&daily=1][&revision=…&page=n]`:
    /// the index (no `page`) or one page's rows. A daily publication is
    /// projected into the four legacy names unless `daily=1`.
    pub fn fixed_range_response(
        &self,
        device_id: &str,
        daily: bool,
        revision: Option<&str>,
        page: Option<&str>,
    ) -> (u16, Value) {
        let mut state = self.lock();
        let Some(snapshot) = fixed_ranges_for(&state, device_id).cloned() else {
            return (404, json!({"error": "not_found"}));
        };
        let day =
            state.devices.get(device_id).and_then(|d| d.pointer("/periodWindows/today/key")).and_then(Value::as_str);
        let mut view = snapshot.clone();
        if !daily
            && let Some(day) = day.map(str::to_string)
            && snapshot["ranges"].as_object().is_some_and(|r| r.contains_key(&day))
        {
            let key = (device_id.to_string(), snapshot["revision"].as_str().unwrap_or("").to_string());
            let legacy = match state.legacy_range_views.get(&key) {
                Some(legacy) => Some(legacy.clone()),
                None => {
                    let ranges = snapshot["ranges"].as_object().cloned().unwrap_or_default();
                    let pages = snapshot_pages(&snapshot).unwrap_or_default();
                    legacy_fixed_range_view(&ranges, &pages, &day).ok().map(|legacy| {
                        let pages: Vec<Value> = legacy.pages.iter().map(|p| page_json(p)).collect();
                        let value = json!({ "ranges": legacy.ranges, "pages": pages });
                        state.legacy_range_views.retain(|(id, _), _| id != device_id);
                        state.legacy_range_views.insert(key, value.clone());
                        value
                    })
                }
            };
            if let Some(legacy) = legacy {
                view["ranges"] = legacy["ranges"].clone();
                view["pages"] = legacy["pages"].clone();
            }
        }
        let Some(page) = page else {
            if let Some(index) = view.as_object_mut() {
                index.shift_remove("pages");
                index.shift_remove("retiredRevisions");
            }
            return (200, view);
        };
        if revision != snapshot["revision"].as_str() {
            return (409, json!({"error": "fixed_range_revision_mismatch"}));
        }
        let digits =
            !page.is_empty() && page.bytes().all(|b| b.is_ascii_digit()) && (page == "0" || !page.starts_with('0'));
        let rows = digits.then(|| page.parse::<usize>().ok()).flatten().and_then(|n| view["pages"].get(n));
        match rows {
            Some(rows) => (200, json!({ "rows": rows })),
            None => (404, json!({"error": "not_found"})),
        }
    }

    /// `readFixedRange(id, name, window, revision)`: one decoded range (a
    /// legacy name, or the merged days of a daily publication).
    pub fn read_fixed_range(
        &self,
        device_id: &str,
        name: &str,
        start: &str,
        end: &str,
        revision: &str,
    ) -> Option<Value> {
        let state = self.lock();
        let snapshot = fixed_ranges_for(&state, device_id)?;
        if snapshot["revision"].as_str() != Some(revision) {
            return None;
        }
        let ranges = snapshot["ranges"].as_object()?;
        let pages = snapshot_pages(snapshot)?;
        let daily = !ranges.contains_key(name);
        let names = if daily { daily_range_keys(start, end) } else { vec![name.to_string()] };
        if names.is_empty() {
            return None;
        }
        let mut periods = Vec::new();
        for key in &names {
            let range = ranges.get(key)?;
            let (want_start, want_end) = if daily { (key.as_str(), key.as_str()) } else { (start, end) };
            if range["start"].as_str() != Some(want_start) || range["end"].as_str() != Some(want_end) {
                return None;
            }
            let first = range["firstPage"].as_u64()? as usize;
            let count = range["pageCount"].as_u64()? as usize;
            let slice = pages.get(first..first + count)?;
            periods.push(decode_fixed_range_period(ranges, slice, key)?);
        }
        if daily { Some(tm_sync::normalize::merge_periods(periods.iter())) } else { periods.pop() }
    }

    /// `acceptFixedRange(deviceId, payload)` → `(status, complete)`.
    pub fn accept_fixed_range(&self, device_id: &str, payload: &Value) -> Result<(u16, Option<bool>), HubError> {
        let Some(pages) = fixed_range_request_pages(payload) else { return Ok((400, None)) };
        let mut state = self.lock();
        let preserve = accepts_session_titles(
            self.inner.server_titles,
            state.title_policies.get(device_id),
            crate::json::safe_integer(pages.first().and_then(|p| p.get("sessionTitleSyncGeneration"))),
        );
        let previous = state.fixed_ranges.get(device_id).cloned();
        let device = state.devices.get(device_id).cloned();
        let now = now_ms();
        let mut outcome = None;
        for page in &pages {
            let published = previous.as_ref().map(|p| published_snapshot(p, page));
            let result =
                state.fixed_range_uploads.accept(device_id, page, device.as_ref(), preserve, published.as_ref(), now);
            if result.status != 200 {
                return Ok((result.status, result.complete));
            }
            outcome = Some(result);
        }
        let Some(outcome) = outcome else { return Ok((400, None)) };
        if let Some(snapshot) = &outcome.snapshot {
            let value = json!({
                "observedAt": snapshot.observed_at,
                "revision": snapshot.revision,
                "ranges": snapshot.ranges,
                "pages": snapshot.pages.iter().map(staged_page_json).collect::<Vec<_>>(),
                "titleGeneration": snapshot.title_generation,
                "retiredRevisions": snapshot.retired_revisions,
            });
            self.publish_fixed_ranges(state, device_id, value)?;
        }
        Ok((outcome.status, outcome.complete))
    }

    /// `publishFixedRanges(id, snapshot)`
    fn publish_fixed_ranges(
        &self,
        state: MutexGuard<'_, State>,
        device_id: &str,
        snapshot: Value,
    ) -> Result<(), HubError> {
        let mut state = state;
        let previous = state.fixed_ranges.insert(device_id.into(), snapshot.clone());
        let docs = vec![(DocName::Section("fixedRanges", device_id.into()), Some(snapshot))];
        if let Err(error) = self.queue_persist(&mut state, docs) {
            match previous {
                Some(p) => state.fixed_ranges.insert(device_id.into(), p),
                None => state.fixed_ranges.shift_remove(device_id),
            };
            return Err(HubError::Storage(error));
        }
        self.queue_stats_broadcast(&mut state);
        self.notify(state, "fixed-ranges", None);
        Ok(())
    }

    // -- listeners ---------------------------------------------------------

    /// `onStats(listener)`; returns an id for [`Hub::off_stats`].
    pub fn on_stats(&self, listener: impl Fn(&Value, &str, &str) + Send + Sync + 'static) -> u64 {
        let mut state = self.lock();
        state.next_listener += 1;
        let id = state.next_listener;
        state.listeners.push((id, Arc::new(listener)));
        id
    }

    pub fn off_stats(&self, id: u64) {
        self.lock().listeners.retain(|(lid, _)| *lid != id);
    }

    fn notify(&self, state: MutexGuard<'_, State>, reason: &str, stats: Option<Value>) {
        if state.listeners.is_empty() {
            return;
        }
        let stats = stats.unwrap_or_else(|| self.stats_locked(&state));
        let listeners: Vec<StatsListener> = state.listeners.iter().map(|(_, l)| l.clone()).collect();
        drop(state);
        let at = now_iso();
        for listener in listeners {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| listener(&stats, reason, &at)));
        }
    }

    // -- mutations ---------------------------------------------------------

    /// `ingest(payload)`: the direct in-process ingest for the local device.
    pub fn ingest(&self, payload: &Value) -> Result<Value, HubError> {
        let mut payload = payload.clone();
        crate::json::js_normalize(&mut payload);
        let mut state = self.lock();
        if state.stopping {
            return Err(HubError::Stopping);
        }
        let record = self.ingest_record(&mut state, &payload, false)?;
        self.after_ingest(state);
        Ok(record)
    }

    /// `restoreHistory(payload)`
    pub fn restore_history(&self, payload: &Value) -> Result<Value, HubError> {
        let mut state = self.lock();
        let record = self.ingest_record(&mut state, payload, true)?;
        self.after_ingest(state);
        Ok(record)
    }

    pub(crate) fn after_ingest(&self, state: MutexGuard<'_, State>) {
        let mut state = state;
        self.queue_stats_broadcast(&mut state);
        self.notify(state, "ingest", None);
    }

    pub(crate) fn ingest_record(
        &self,
        state: &mut State,
        payload: &Value,
        history_only: bool,
    ) -> Result<Value, HubError> {
        let id = payload
            .get("deviceId")
            .filter(|v| truthy(Some(v)))
            .or_else(|| payload.get("id").filter(|v| truthy(Some(v))));
        let Some(id) = id else { return Err(HubError::DeviceIdRequired) };
        let device_id = tm_sync::delta::js_string(id);
        if !history_only {
            state.uploads.forget(&device_id);
        }
        let previous = state.devices.get(&device_id).cloned();
        let mut record = if history_only {
            restore_device_history(previous.as_ref(), payload)
                .ok_or_else(|| HubError::BadRequest("device not found".into()))?
        } else {
            // A removed tracked client keeps its paged sessions as untracked
            // usage (`restorePagedClientSessions`).
            let removed = removed_paged_clients(previous.as_ref(), payload);
            let published = (!removed.is_empty()).then(|| fixed_ranges_for(state, &device_id).cloned()).flatten();
            let previous_with_sessions = match (&previous, &published) {
                (Some(prev), Some(snapshot)) => Some(restore_paged_client_sessions(
                    prev,
                    snapshot["ranges"].as_object().unwrap_or(&Map::new()),
                    &snapshot_pages(snapshot).unwrap_or_default(),
                    &removed,
                )),
                _ => previous.clone(),
            };
            let mut incoming = payload.as_object().cloned().unwrap_or_default();
            incoming.insert("receivedAt".into(), json!(now_iso()));
            let preserve = accepts_session_titles(
                self.inner.server_titles,
                state.title_policies.get(&device_id),
                crate::json::safe_integer(payload.get("sessionTitleSyncGeneration")),
            );
            merge_sync_device_record(previous_with_sessions.as_ref(), &Value::Object(incoming), preserve, now_ms())
        };
        remember_fixed_range_observation(&mut record, previous.as_ref());
        let projects_on = |r: Option<&Value>| r.and_then(|r| r.get("projectsEnabled")) != Some(&Value::Bool(false));
        let projects_changed = projects_on(previous.as_ref()) != projects_on(Some(&record));
        let day = |r: Option<&Value>| r.and_then(|r| r.pointer("/periodWindows/today/key")).cloned();
        let day_changed = day(previous.as_ref()) != day(Some(&record));
        let previous_ranges = state.fixed_ranges.get(&device_id).cloned();
        let previous_pages = state.project_pages.get(&device_id).cloned();
        let key = record.get("deviceId").and_then(Value::as_str).unwrap_or("unknown").to_string();
        let mut docs = vec![(device_docs(&key), Some(record.clone()))];
        if projects_changed && let Some(snapshot) = previous_ranges.as_ref().filter(|s| truthy(s.get("revision"))) {
            let retired = retire_fixed_range_snapshot(snapshot);
            state.fixed_ranges.insert(device_id.clone(), retired.clone());
            docs.push((DocName::Section("fixedRanges", device_id.clone()), Some(retired)));
        }
        if record.get("projectsEnabled") == Some(&Value::Bool(false))
            && state.project_pages.shift_remove(&device_id).is_some()
        {
            docs.push((DocName::Section("projectPages", device_id.clone()), None));
        }
        state.devices.insert(key.clone(), record.clone());
        if let Err(error) = self.queue_persist(state, docs) {
            match &previous {
                Some(p) => {
                    state.devices.insert(device_id.clone(), p.clone());
                }
                None => {
                    state.devices.shift_remove(&device_id);
                }
            }
            if let Some(ranges) = previous_ranges {
                state.fixed_ranges.insert(device_id.clone(), ranges);
            }
            if let Some(pages) = previous_pages {
                state.project_pages.insert(device_id.clone(), pages);
            }
            return Err(HubError::Storage(error));
        }
        if previous.as_ref().and_then(|p| p.get("updatedAt")) != record.get("updatedAt")
            || day_changed
            || projects_changed
        {
            state.fixed_range_uploads.discard(&device_id);
        }
        let old_revision = previous.as_ref().and_then(|p| p.get("allTimeProjectsRevision")).cloned();
        if old_revision.as_ref() != record.get("allTimeProjectsRevision") {
            state.project_uploads.discard(&device_id);
        }
        Ok(without_fixed_range_observation(&record))
    }

    /// `deleteDevice(id)`: commits deletion with a disabled title-policy
    /// tombstone.
    pub fn delete_device(&self, device_id: &str) -> Result<(), HubError> {
        let mut state = self.lock();
        state.uploads.forget(device_id);
        let previous_policy = state.title_policies.get(device_id).cloned();
        let previous_device = state.devices.get(device_id).cloned();
        let previous_pages = state.project_pages.get(device_id).cloned();
        let previous_ranges = state.fixed_ranges.get(device_id).cloned();
        let tombstone = next_title_policy(previous_policy.as_ref(), false)?;
        state.title_policies.insert(device_id.into(), tombstone.clone());
        state.devices.shift_remove(device_id);
        state.project_pages.shift_remove(device_id);
        state.fixed_ranges.shift_remove(device_id);
        let docs = vec![
            (DocName::Section("syncTitlePolicies", device_id.into()), Some(tombstone)),
            (device_docs(device_id), None),
            (DocName::Section("projectPages", device_id.into()), None),
            (DocName::Section("fixedRanges", device_id.into()), None),
        ];
        if let Err(error) = self.persist_now(&mut state, docs) {
            match previous_policy {
                Some(p) => state.title_policies.insert(device_id.into(), p),
                None => state.title_policies.shift_remove(device_id),
            };
            if let Some(d) = previous_device {
                state.devices.insert(device_id.into(), d);
            }
            if let Some(p) = previous_pages {
                state.project_pages.insert(device_id.into(), p);
            }
            if let Some(r) = previous_ranges {
                state.fixed_ranges.insert(device_id.into(), r);
            }
            return Err(HubError::Storage(error));
        }
        state.fixed_range_uploads.discard(device_id);
        state.project_uploads.discard(device_id);
        self.broadcast_stats(state, "delete");
        Ok(())
    }

    /// `setSyncSettings(kind, payload)`
    pub fn set_sync_settings(&self, kind: &str, payload: &Value) -> Result<Value, HubError> {
        if !SHARED_SYNC_KINDS.contains(&kind) {
            return Err(HubError::BadRequest("unknown shared settings kind".into()));
        }
        let mut state = self.lock();
        let next = next_shared_sync_document(kind, &settings_doc(&state, kind), payload, &now_iso())?;
        let previous = state.sync_settings.insert(kind.into(), next.clone());
        if let Err(error) =
            self.persist_now(&mut state, vec![(DocName::Section("syncSettings", kind.into()), Some(next.clone()))])
        {
            match previous {
                Some(p) => state.sync_settings.insert(kind.into(), p),
                None => state.sync_settings.shift_remove(kind),
            };
            return Err(HubError::Storage(error));
        }
        self.broadcast_stats(state, "sync-settings");
        Ok(next)
    }

    /// `setSyncTitlePolicy(deviceId, enabled, owner, claim)`
    pub fn set_sync_title_policy(&self, device_id: &str, request: &TitlePolicyRequest) -> Result<Value, HubError> {
        if request.enabled && !self.inner.server_titles {
            return Err(HubError::Forbidden("forbidden", "session title sync is disabled on the server".into()));
        }
        let mut state = self.lock();
        let previous = state.title_policies.get(device_id).cloned();
        let (next, changed) = request.apply(previous.as_ref())?;
        if !changed {
            return Ok(next);
        }
        state.uploads.forget(device_id);
        let previous_device = state.devices.get(device_id).cloned();
        state.title_policies.insert(device_id.into(), next.clone());
        let previous_owner = previous.as_ref().and_then(|p| p.get("owner")).and_then(Value::as_str);
        let scrub = !request.enabled || (request.claim && previous_owner != request.owner.as_deref());
        let mut docs = vec![(DocName::Section("syncTitlePolicies", device_id.into()), Some(next.clone()))];
        if scrub && let Some(device) = state.devices.get_mut(device_id) {
            strip_record_titles(device);
            docs.push((device_docs(device_id), Some(device.clone())));
        }
        let previous_ranges = state.fixed_ranges.get(device_id).cloned();
        if scrub && let Some(ranges) = previous_ranges.as_ref().filter(|r| truthy(r.get("titleGeneration"))) {
            let day =
                previous_device.as_ref().and_then(|d| d.pointer("/periodWindows/today/key")).and_then(Value::as_str);
            let next = redact_daily_range_snapshot(ranges, day).unwrap_or_else(|| retire_fixed_range_snapshot(ranges));
            state.fixed_ranges.insert(device_id.into(), next.clone());
            docs.push((DocName::Section("fixedRanges", device_id.into()), Some(next)));
        }
        if let Err(error) = self.persist_now(&mut state, docs) {
            match previous {
                Some(p) => state.title_policies.insert(device_id.into(), p),
                None => state.title_policies.shift_remove(device_id),
            };
            if let Some(d) = previous_device {
                state.devices.insert(device_id.into(), d);
            }
            if let Some(r) = previous_ranges {
                state.fixed_ranges.insert(device_id.into(), r);
            }
            return Err(HubError::Storage(error));
        }
        state.fixed_range_uploads.discard(device_id);
        self.broadcast_stats(state, "sync-titles");
        Ok(next)
    }

    /// `setSubscriptions(list, baseUpdatedAt)`
    pub fn set_subscriptions(
        &self,
        subscriptions: Option<&Value>,
        base_updated_at: Option<&Value>,
    ) -> Result<Value, HubError> {
        let Some(list) = subscriptions.and_then(Value::as_array) else {
            return Err(HubError::BadRequest("subscriptions must be an array".into()));
        };
        let mut state = self.lock();
        if is_stale_subscription_write(&state.subscriptions, base_updated_at) {
            return Err(HubError::Stale(state.subscriptions.clone()));
        }
        if let Some(code) = find_unsupported_currency(list) {
            return Err(HubError::BadRequest(format!("unsupported currency: {code}")));
        }
        let previous_at = state.subscriptions.get("updatedAt").and_then(Value::as_str).unwrap_or("").to_string();
        let next = subscription_document(list, &previous_at);
        let previous = std::mem::replace(&mut state.subscriptions, next.clone());
        if let Err(error) = self.persist_now(&mut state, vec![(DocName::Subscriptions, Some(next.clone()))]) {
            state.subscriptions = previous;
            return Err(HubError::Storage(error));
        }
        self.broadcast_stats(state, "subscriptions");
        Ok(next)
    }

    /// `acceptProjectPage(id, payload)` → `(status, complete)`
    pub fn accept_project_page(&self, device_id: &str, payload: &Value) -> Result<(u16, bool), HubError> {
        let mut state = self.lock();
        let published = state.project_pages.get(device_id).cloned();
        let page = payload.get("page").and_then(Value::as_u64).map(|p| p as usize);
        let base_rows = published
            .as_ref()
            .zip(page)
            .and_then(|(p, i)| p.get("pages").and_then(|pages| pages.get(i)))
            .and_then(Value::as_array);
        let base_revision = published.as_ref().and_then(|p| p.get("revision")).and_then(Value::as_str);
        let Some(expanded) = expand_project_page(payload, base_revision, base_rows.map(Vec::as_slice)) else {
            return Ok((409, false));
        };
        let device = state.devices.get(device_id).cloned();
        let result = state.project_uploads.accept(device_id, &expanded, device.as_ref(), published.as_ref(), now_ms());
        let complete = result.complete.unwrap_or(false);
        let Some(snapshot) = result.snapshot else { return Ok((result.status, complete)) };
        let flat: Vec<Value> = snapshot["pages"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|p| p.as_array().cloned().unwrap_or_default())
            .collect();
        if verify_project_rows(&flat, snapshot["revision"].as_str().unwrap_or_default()).is_none() {
            return Ok((400, false));
        }
        state.project_pages.insert(device_id.into(), snapshot.clone());
        let docs = vec![(DocName::Section("projectPages", device_id.into()), Some(snapshot))];
        if let Err(error) = self.queue_persist(&mut state, docs) {
            match published {
                Some(p) => state.project_pages.insert(device_id.into(), p),
                None => state.project_pages.shift_remove(device_id),
            };
            return Err(HubError::Storage(error));
        }
        self.queue_stats_broadcast(&mut state);
        self.notify(state, "all-time-projects", None);
        Ok((result.status, complete))
    }

    // -- upload deltas ------------------------------------------------------

    pub(crate) fn prepare_upload(&self, state: &State, payload: &Value) -> Result<Value, HubError> {
        state.uploads.prepare(payload).map_err(HubError::Upload)
    }

    pub(crate) fn commit_upload(&self, state: &mut State, device_id: &str, payload: &Value) -> Option<Value> {
        let preserve = accepts_session_titles(
            self.inner.server_titles,
            state.title_policies.get(device_id),
            crate::json::safe_integer(payload.get("sessionTitleSyncGeneration")),
        );
        let stripped = strip_session_text_from_device_record(payload, preserve);
        state.uploads.commit(device_id, &stripped)
    }

    pub(crate) fn project_revision_for(&self, state: &State, device_id: &str) -> Value {
        project_pages_for(state, device_id).map_or(Value::Null, |p| p["revision"].clone())
    }

    pub(crate) fn stats_for_response(&self, state: &State) -> Value {
        self.stats_locked(state)
    }

    // -- persistence --------------------------------------------------------

    /// `persist()`: writes the given documents plus any pending batch now.
    fn persist_now(&self, state: &mut State, docs: Vec<(DocName, Option<Value>)>) -> Result<()> {
        let mut all: Vec<(DocName, Option<Value>)> = state
            .pending
            .keys()
            .filter(|name| !docs.iter().any(|(n, _)| n == *name))
            .map(|name| (name.clone(), doc_value(state, name)))
            .collect();
        all.extend(docs);
        all.push((DocName::Root, Some(root_doc())));
        let Some(store) = state.store.as_mut() else { return Ok(()) };
        store.write(&all)?;
        state.pending.clear();
        state.persist_generation += 1;
        state.persist_armed = false;
        Ok(())
    }

    /// `queuePersist()`: immediate unless batching is configured.
    fn queue_persist(&self, state: &mut State, docs: Vec<(DocName, Option<Value>)>) -> Result<()> {
        let interval = self.inner.config.persist_interval_ms;
        if interval == 0 {
            return self.persist_now(state, docs);
        }
        for (name, _) in docs {
            state.pending.insert(name, ());
        }
        if state.stopping || state.persist_armed {
            return Ok(());
        }
        self.arm_persist_timer(state);
        Ok(())
    }

    fn arm_persist_timer(&self, state: &mut State) {
        state.persist_armed = true;
        let generation = state.persist_generation;
        let weak = self.weak();
        let delay = Duration::from_millis(self.inner.config.persist_interval_ms);
        self.inner.handle.spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(hub) = Hub::from_weak(&weak) else { return };
            let mut state = hub.lock();
            if state.persist_generation != generation || !state.persist_armed {
                return;
            }
            state.persist_armed = false;
            if let Err(error) = hub.persist_now(&mut state, Vec::new()) {
                eprintln!("Hub failed to save pending device records: {error:#}");
            }
        });
    }

    /// Saves batched uploads now (an in-process Hub without a listener has
    /// no `stop()`; call this before dropping it).
    pub fn flush(&self) -> Result<()> {
        let mut state = self.lock();
        self.flush_pending(&mut state)
    }

    /// Saves any batched writes (used by shutdown).
    pub(crate) fn flush_pending(&self, state: &mut State) -> Result<()> {
        if state.pending.is_empty() {
            return Ok(());
        }
        self.persist_now(state, Vec::new())
    }

    pub(crate) fn close_store(&self, state: &mut State) {
        state.store = None;
    }

    // -- streaming ----------------------------------------------------------

    fn client_kinds(state: &State) -> SseClientKinds {
        let mut kinds = SseClientKinds::default();
        for client in &state.sse.clients {
            if client.delta {
                kinds.has_delta_clients = true;
            } else if client.freshness {
                kinds.has_freshness_clients = true;
            } else {
                kinds.has_legacy_clients = true;
            }
        }
        kinds
    }

    /// `writeSseFrame` with Node's backpressure semantics.
    fn write_frame(client: &mut SseClient, frame: &str) -> bool {
        if frame.is_empty() {
            return false;
        }
        let queued = client.queued.load(Ordering::SeqCst);
        if client.blocked && (client.needs_snapshot || queued + frame.len() > client.backlog_limit) {
            client.needs_snapshot = true;
            return false;
        }
        client.queued.fetch_add(frame.len(), Ordering::SeqCst);
        if client.tx.send(Bytes::from(frame.to_string())).is_err() {
            return false;
        }
        let queued = client.queued.load(Ordering::SeqCst);
        if queued > SSE_HIGH_WATER_BYTES && !client.blocked {
            client.blocked = true;
            client.blocked_flag.store(true, Ordering::SeqCst);
            client.backlog_limit = queued + SSE_BACKLOG_LIMIT_BYTES;
        }
        true
    }

    fn fanout(state: &mut State, frames: &SseFrames) {
        for client in &mut state.sse.clients {
            let kind = tm_sync::protocol::SseClient {
                freshness_events: client.freshness,
                delta_events: client.delta,
                stream_revision: client.stream_revision,
            };
            let frame = sse_frame_for_client(frames, &kind).to_string();
            if Self::write_frame(client, &frame) && client.delta {
                client.stream_revision = frames.revision;
            }
        }
    }

    fn run_fanout(&self, state: &mut State, reason: &str, stats: &Value, allow_freshness: bool) {
        state.sse.stream_revision += 1;
        let at = now_iso();
        let frames = prepare_sse_fanout(&FanoutInput {
            reason,
            stats,
            at: &at,
            last_content_key: &state.sse.last_content_key,
            kinds: Self::client_kinds(state),
            allow_freshness,
            previous_stats: state.sse.last_stats.as_ref(),
            revision: state.sse.stream_revision,
        });
        state.sse.last_content_key = frames.content_key.clone();
        state.sse.last_stats = Some(stats.clone());
        Self::fanout(state, &frames);
    }

    /// `broadcastStats(reason)`: explicit mutations send full snapshots.
    fn broadcast_stats(&self, state: MutexGuard<'_, State>, reason: &str) {
        let mut state = state;
        state.sse.broadcast_generation += 1;
        state.sse.broadcast_armed = false;
        if state.sse.clients.is_empty() && state.listeners.is_empty() {
            return;
        }
        let stats = self.stats_locked(&state);
        if !state.sse.clients.is_empty() {
            self.run_fanout(&mut state, reason, &stats, false);
        }
        self.notify(state, reason, Some(stats));
    }

    /// `queueStatsBroadcast()`: coalesce ingests within the broadcast delay.
    fn queue_stats_broadcast(&self, state: &mut State) {
        if state.sse.clients.is_empty() || state.sse.broadcast_armed {
            return;
        }
        state.sse.broadcast_armed = true;
        let generation = state.sse.broadcast_generation;
        let weak = self.weak();
        let delay = Duration::from_millis(self.inner.config.broadcast_delay_ms);
        self.inner.handle.spawn(async move {
            tokio::time::sleep(delay).await;
            let Some(hub) = Hub::from_weak(&weak) else { return };
            let mut state = hub.lock();
            if state.sse.broadcast_generation != generation || !state.sse.broadcast_armed {
                return;
            }
            state.sse.broadcast_armed = false;
            if state.sse.clients.is_empty() {
                return;
            }
            let stats = hub.stats_locked(&state);
            hub.run_fanout(&mut state, "ingest", &stats, true);
        });
    }

    /// Registers an SSE subscriber and writes its initial snapshot.
    pub(crate) fn add_sse_client(&self, freshness: bool, delta: bool) -> Option<SseSubscription> {
        let mut state = self.lock();
        if state.stopping {
            return None;
        }
        let stats = self.stats_locked(&state);
        let (tx, rx) = mpsc::unbounded_channel();
        state.sse.next_id += 1;
        let id = state.sse.next_id;
        let queued = Arc::new(AtomicUsize::new(0));
        let blocked_flag = Arc::new(AtomicBool::new(false));
        let mut client = SseClient {
            id,
            tx,
            queued: queued.clone(),
            blocked_flag: blocked_flag.clone(),
            freshness,
            delta,
            stream_revision: None,
            blocked: false,
            backlog_limit: 0,
            needs_snapshot: false,
        };
        if state.sse.clients.is_empty() {
            state.sse.last_content_key = hub_stats_content_key(&stats);
            state.sse.last_stats = Some(stats.clone());
            if delta {
                client.stream_revision = Some(state.sse.stream_revision);
            }
        }
        let mut data = json!({"type": "stats", "reason": "snapshot", "stats": stats, "at": now_iso()});
        if let Some(revision) = client.stream_revision {
            data["revision"] = json!(revision);
        }
        Self::write_frame(&mut client, &encode_sse_event("snapshot", &data));
        state.sse.clients.push(client);
        drop(state);
        let weak = self.weak();
        self.inner.handle.spawn(async move {
            let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
            loop {
                interval.tick().await;
                let Some(hub) = Hub::from_weak(&weak) else { return };
                let mut state = hub.lock();
                let Some(client) = state.sse.clients.iter_mut().find(|c| c.id == id) else { return };
                if !client.blocked {
                    Self::write_frame(client, ": hb\n\n");
                }
            }
        });
        Some((id, rx, queued, blocked_flag))
    }

    /// `client.onDrain`: resync a client that skipped frames.
    pub(crate) fn on_drain(&self, id: u64) {
        let mut state = self.lock();
        let revision = state.sse.stream_revision;
        let last = state.sse.last_stats.clone();
        let Some(client) = state.sse.clients.iter_mut().find(|c| c.id == id) else { return };
        client.blocked = false;
        client.blocked_flag.store(false, Ordering::SeqCst);
        if !client.needs_snapshot {
            return;
        }
        client.needs_snapshot = false;
        client.stream_revision = None;
        let mut data = json!({"type": "stats", "reason": "snapshot", "stats": last, "at": now_iso()});
        if client.delta {
            data["revision"] = json!(revision);
        }
        if Self::write_frame(client, &encode_sse_event("stats", &data)) && client.delta {
            client.stream_revision = Some(revision);
        }
    }

    /// `client.cleanup()`
    pub(crate) fn remove_sse_client(&self, id: u64) {
        let mut state = self.lock();
        state.sse.clients.retain(|c| c.id != id);
        if state.sse.clients.is_empty() {
            state.sse.last_content_key.clear();
            state.sse.last_stats = None;
            state.sse.broadcast_generation += 1;
            state.sse.broadcast_armed = false;
        }
    }

    /// Shutdown step: close admission, end every SSE stream.
    pub(crate) fn begin_stop(&self) {
        let mut state = self.lock();
        state.stopping = true;
        state.persist_generation += 1;
        state.persist_armed = false;
        state.sse.broadcast_generation += 1;
        state.sse.broadcast_armed = false;
        state.sse.clients.clear();
        state.sse.last_content_key.clear();
        state.sse.last_stats = None;
    }

    pub fn is_stopping(&self) -> bool {
        self.lock().stopping
    }
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

fn root_doc() -> Value {
    json!({"version": 1, "savedAt": now_iso(), "devices": {}, "syncTitlePolicies": {}, "syncSettings": {}, "fixedRanges": {}, "projectPages": {}})
}

fn settings_doc(state: &State, kind: &str) -> Value {
    state.sync_settings.get(kind).cloned().unwrap_or_else(empty_shared_sync_document)
}

fn project_pages_for<'a>(state: &'a State, device_id: &str) -> Option<&'a Value> {
    let snapshot = state.project_pages.get(device_id)?;
    project_snapshot_matches(state.devices.get(device_id), Some(snapshot)).then_some(snapshot)
}

/// `getFixedRanges(id)`: a publication is readable only while it matches the
/// device's current observation and day.
fn fixed_ranges_for<'a>(state: &'a State, device_id: &str) -> Option<&'a Value> {
    let snapshot = state.fixed_ranges.get(device_id)?;
    let device = state.devices.get(device_id);
    let day = device.and_then(|d| d.pointer("/periodWindows/today/key")).and_then(Value::as_str).unwrap_or("");
    let ranges = snapshot.get("ranges").and_then(Value::as_object)?;
    (snapshot.get("revision").is_some_and(|r| truthy(Some(r)))
        && has_current_fixed_range_observation(device)
        && device.and_then(|d| d.get("updatedAt")).is_some_and(|u| snapshot.get("observedAt") == Some(u))
        && ranges_match_device_day(ranges, day))
    .then_some(snapshot)
}

/// The published snapshot as `accept` sees it for one request page
/// (`{...previous, pageCount, rows}` for a same-revision replay).
fn published_snapshot(previous: &Value, page: &Value) -> PublishedSnapshot {
    let pages: Option<Vec<Vec<DetailRow>>> = snapshot_pages(previous);
    let revision = previous.get("revision").and_then(Value::as_str).map(str::to_string);
    let same = revision.is_some() && revision.as_deref() == page.get("revision").and_then(Value::as_str);
    let page_no = page.get("page").and_then(Value::as_u64).map(|p| p as usize);
    let rows = same
        .then(|| {
            let all = previous.get("pages").and_then(Value::as_array)?;
            if all.is_empty() && page_no == Some(0) {
                return Some(Vec::new());
            }
            page_rows(all.get(page_no?)?)
        })
        .flatten();
    PublishedSnapshot {
        observed_at: previous.get("observedAt").and_then(Value::as_str).map(str::to_string),
        revision,
        ranges: previous.get("ranges").and_then(Value::as_object).cloned().unwrap_or_default(),
        page_count: pages.as_ref().map(Vec::len),
        pages,
        base_rows: None,
        rows,
        page_hashes: Vec::new(),
        title_generation: previous.get("titleGeneration").cloned().unwrap_or(Value::Null),
        retired_revisions: previous
            .get("retiredRevisions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|r| r.as_str().map(str::to_string))
            .collect(),
    }
}

fn doc_value(state: &State, name: &DocName) -> Option<Value> {
    match name {
        DocName::Root => Some(root_doc()),
        DocName::Subscriptions => Some(state.subscriptions.clone()),
        DocName::Section(section, id) => match *section {
            "devices" => state.devices.get(id).cloned(),
            "projectPages" => state.project_pages.get(id).cloned(),
            "syncSettings" => state.sync_settings.get(id).cloned(),
            "syncTitlePolicies" => state.title_policies.get(id).cloned(),
            "fixedRanges" => state.fixed_ranges.get(id).cloned(),
            _ => None,
        },
    }
}

/// `prepareStore`: load documents and apply startup title cleanup. Returns
/// the documents that changed.
fn prepare_store(state: &mut State, loaded: Loaded, server_titles: bool) -> Vec<DocName> {
    let mut changed = Vec::new();
    let mut sections = loaded.sections;
    if let Some(subscriptions) = loaded.subscriptions.filter(Value::is_object) {
        state.subscriptions = subscriptions;
    }
    for (id, policy) in sections.remove("syncTitlePolicies").unwrap_or_default() {
        let policy = if !server_titles && policy.get("enabled") == Some(&Value::Bool(true)) {
            changed.push(DocName::Section("syncTitlePolicies", id.clone()));
            suspend_title_policy(Some(&policy)).unwrap_or(policy)
        } else {
            policy
        };
        state.title_policies.insert(id, policy);
    }
    let now = now_ms();
    for (id, value) in sections.remove("devices").unwrap_or_default() {
        let mut record = normalize_device_record(&value, now);
        if let Some(observed) = value.get("fixedRangeObservedAt").filter(|v| truthy(Some(v))) {
            record["fixedRangeObservedAt"] = observed.clone();
        }
        let keep_titles = server_titles && normalize_title_policy(state.title_policies.get(&id))["enabled"] == true;
        if !keep_titles && has_session_titles(&record) {
            strip_record_titles(&mut record);
            changed.push(device_docs(&id));
        }
        state.devices.insert(id, record);
    }
    for (id, value) in sections.remove("syncSettings").unwrap_or_default() {
        state.sync_settings.insert(id, value);
    }
    for (id, value) in sections.remove("projectPages").unwrap_or_default() {
        // A stored rollup is `{revision, pageCount, pages}`; `pageCount`
        // always follows the pages actually kept.
        let (Some(revision), Some(pages)) =
            (value.get("revision").and_then(Value::as_str), value.get("pages").and_then(Value::as_array))
        else {
            continue;
        };
        let pages: Vec<Value> = pages.iter().map(|p| Value::Array(p.as_array().cloned().unwrap_or_default())).collect();
        state.project_pages.insert(id, json!({"revision": revision, "pageCount": pages.len(), "pages": pages}));
    }
    for (id, snapshot) in sections.remove("fixedRanges").unwrap_or_default() {
        let title_generation = snapshot.get("titleGeneration").filter(|g| truthy(Some(g)));
        let snapshot = match title_generation {
            Some(generation)
                if !accepts_session_titles(
                    server_titles,
                    state.title_policies.get(&id),
                    crate::json::safe_integer(Some(generation)),
                ) =>
            {
                changed.push(DocName::Section("fixedRanges", id.clone()));
                let day =
                    state.devices.get(&id).and_then(|d| d.pointer("/periodWindows/today/key")).and_then(Value::as_str);
                redact_daily_range_snapshot(&snapshot, day).unwrap_or_else(|| retire_fixed_range_snapshot(&snapshot))
            }
            _ => snapshot,
        };
        state.fixed_ranges.insert(id, snapshot);
    }
    changed
}

/// `resolveBindHost`: without a secret the Hub binds to loopback only.
pub fn resolve_bind_host(host: &str, secret: &str) -> String {
    let requested = if host.trim().is_empty() { "0.0.0.0".to_string() } else { host.trim().to_string() };
    if !secret.is_empty() {
        return requested;
    }
    if ["127.0.0.1", "localhost", "::1"].contains(&requested.to_lowercase().as_str()) {
        requested
    } else {
        "127.0.0.1".into()
    }
}

/// `normalizeHubHostHttpsUrl`: blank selects direct LAN hosting; anything
/// but `https://host[:port]` is refused so a typo cannot expose a plaintext
/// LAN listener.
pub fn normalize_hub_host_https_url(value: &str) -> Result<String, String> {
    let address = value.trim();
    if address.is_empty() {
        return Ok(String::new());
    }
    let error = || "Enter an HTTPS Hub address with only a hostname and optional port.".to_string();
    let lower = address.to_lowercase();
    let rest = lower.strip_prefix("https://").ok_or_else(error)?;
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if rest.is_empty() || rest.chars().any(|c| c.is_whitespace() || "\\/?#@".contains(c)) {
        return Err(error());
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((h, p)) if !h.ends_with(']') || rest.starts_with('[') => (h, Some(p)),
        _ => (rest, None),
    };
    if host.is_empty() {
        return Err(error());
    }
    let port = match port {
        None | Some("") => 443,
        Some(p) => match p.parse::<u32>() {
            Ok(443) => 443,
            Ok(n) if (1..=65535).contains(&n) => n,
            _ => return Err(error()),
        },
    };
    Ok(format!("https://{host}:{port}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bind_host_rules() {
        assert_eq!(resolve_bind_host("0.0.0.0", "s3cret"), "0.0.0.0");
        assert_eq!(resolve_bind_host("192.168.1.10", "s3cret"), "192.168.1.10");
        assert_eq!(resolve_bind_host("0.0.0.0", ""), "127.0.0.1");
        assert_eq!(resolve_bind_host("192.168.1.10", ""), "127.0.0.1");
        assert_eq!(resolve_bind_host("", ""), "127.0.0.1");
        assert_eq!(resolve_bind_host("localhost", ""), "localhost");
        assert_eq!(resolve_bind_host("::1", ""), "::1");
    }

    #[test]
    fn https_address_rules() {
        assert_eq!(normalize_hub_host_https_url(" ").unwrap(), "");
        assert_eq!(normalize_hub_host_https_url("https://hub.example.com/").unwrap(), "https://hub.example.com:443");
        assert_eq!(
            normalize_hub_host_https_url("HTTPS://Hub.Example.com:8443").unwrap(),
            "https://hub.example.com:8443"
        );
        for bad in ["http://hub", "https://hub/path", "https://user@hub", "https://hub:0", "https://hub:99999", "hub"] {
            assert!(normalize_hub_host_https_url(bad).is_err(), "{bad}");
        }
    }
}
