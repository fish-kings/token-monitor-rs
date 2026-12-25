//! Multi-device sync service (upstream `main.js` hub-mode runtime:
//! `startHostCollector`/`startHostStats`, the client upload sink and SSE
//! stream, `composeLocalSyncStats`, `getHubInfo`, `getHubBuildStatus`).
//!
//! Per `hubMode`:
//! - `local`: nothing runs; the views show this machine only.
//! - `client`: collector snapshots (+ limits) go through the tm-sync upload
//!   scheduler to the configured Hub, and its `/api/stats/stream` feeds the
//!   remote devices. The local device in the stats is always the live local
//!   record (`composeLocalSyncStats`).
//! - `host`: an embedded tm-hub listens on the LAN (or loopback behind an
//!   HTTPS proxy) and ingests the local device in-process.
//! - `icloud`: the local record goes to the file-backed iCloud Drive
//!   runtime (tm-sync `icloud`, see [`icloud`]); its reconciled stats feed
//!   the views. `TOKEN_MONITOR_ICLOUD_ROOT` redirects the container.
//!
//! Background threads report through one channel drained on the UI thread;
//! every event carries the runtime generation, so a stopped runtime cannot
//! repaint a newer one. Secrets come only from the rewrite's credential
//! store ([`secrets`]) and are never logged.
//!
//! `TOKEN_MONITOR_DEMO=1` never touches the network or the credential
//! store: `local` mode shows the demo fleet aggregated in-process, `host`
//! mode starts the embedded Hub on loopback at the configured port
//! (temporary data file) and
//! ingests the fleet into it, `client` mode stays "not configured".

pub mod content;
pub mod coordinator;
pub mod demo;
pub mod fixed_ranges;
pub mod host;
pub mod icloud;
pub mod period;
pub(crate) mod posted;
pub mod profiles;
mod removal;
pub mod secrets;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use gpui_kit::*;
use serde_json::{Value, json};
use tm_core::limits::model::LimitsSummary;
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary};
use tm_limits::credentials::Secret;
use tm_sync::client::build_status::{HubBuildProbe, StreamFailure, probe_hub_build};
use tm_sync::client::scheduler::SyncUploadScheduler;
use tm_sync::client::stream::{StatsStream, StreamUpdate};
use tm_sync::client::uploader::{SyncUploader, UploadOptions};
use tm_sync::client::{HubEndpoint, default_transport};
use tm_sync::icloud::RuntimeStatus;
use tm_sync::interval::DEFAULT_STALE_AFTER_MS;

use crate::app::TokenMonitor;
use crate::settings::sync::HubMode;
use crate::views::devices::{local_device, now_ms};
use host::LanAddress;
use secrets::HubSecret;

/// `probeHubBuild` timeout.
const BUILD_PROBE_TIMEOUT_MS: u64 = 5_000;

/// What the Host-mode Hub is doing (`getHubInfo`).
#[derive(Debug, Clone, Default)]
pub struct HostStatus {
    pub starting: bool,
    pub listening_port: Option<u16>,
    /// `(code, message)`: `EADDRINUSE`, `EINVAL`, …
    pub error: Option<(String, String)>,
    pub https_url: String,
    pub lan_addresses: Vec<LanAddress>,
}

enum Runtime {
    Client {
        scheduler: SyncUploadScheduler,
        stream: StatsStream,
        endpoint: HubEndpoint,
        /// The stream reconnects: the next upload reconciles History.
        reset_history: Arc<AtomicBool>,
    },
    Host {
        handle: Arc<tm_hub::HubHandle>,
        listener: u64,
        /// The loopback demo Hub's temporary data file.
        demo_path: Option<std::path::PathBuf>,
    },
    Icloud(icloud::Started),
}

impl Runtime {
    /// Stop on a background thread: joins network workers and flushes the
    /// Hub, which must not block the UI.
    fn shutdown(self) -> JoinHandle<()> {
        std::thread::spawn(move || match self {
            Runtime::Client { mut scheduler, stream, .. } => {
                scheduler.stop();
                drop(stream);
            }
            Runtime::Host { handle, listener, demo_path } => {
                handle.off_stats(listener);
                let _ = handle.stop();
                if let Some(path) = demo_path {
                    let _ = std::fs::remove_file(&path);
                    for suffix in ["-wal", "-shm"] {
                        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
                    }
                }
            }
            Runtime::Icloud(started) => icloud::stop(started),
        })
    }
}

enum SyncEvent {
    Stats(Value),
    Connected,
    Offline(StreamFailure),
    Uploaded {
        ok: bool,
        at: i64,
    },
    /// A post was accepted: `lastPostedDeviceId` may have changed.
    Posted(Arc<posted::Posted>),
    HostStarted {
        handle: Arc<tm_hub::HubHandle>,
        listener: u64,
        demo_path: Option<std::path::PathBuf>,
    },
    HostFailed {
        code: String,
        message: String,
    },
    Build(HubBuildProbe),
    /// The client secret was read (`Some(true)`) / missing; the endpoint
    /// starts with it.
    ClientReady {
        endpoint: HubEndpoint,
    },
    HostSecret(Secret),
    /// A sync-content status (`onSyncContentPush` / request result).
    ContentStatus {
        status: Value,
        message: String,
    },
    IcloudStarted(Box<icloud::Started>),
    IcloudStatus(Box<RuntimeStatus>),
    /// The iCloud record under the current id is visible; these former
    /// identities were tombstoned.
    RetiredPublished(Vec<String>),
    /// Fixed ranges read for the stats identified by `key`.
    FixedRanges {
        key: String,
        resolved: Box<fixed_ranges::Resolved>,
    },
    SecretSaved {
        which: HubSecret,
        ok: bool,
    },
}

/// Sync state on `TokenMonitor` (`self.sync`).
#[derive(Default)]
pub struct SyncState {
    /// The mode the running runtime was started for.
    pub running: HubMode,
    runtime: Option<Runtime>,
    generation: u64,
    /// Cleared when the runtime is over: its queued posts are not sent.
    live: Arc<AtomicBool>,
    /// What was last posted to the current destination.
    posted: Option<Arc<posted::Posted>>,
    /// Runtimes still stopping; a hosted Hub waits for the one before it.
    stopping: Vec<JoinHandle<()>>,
    sender: Option<async_channel::Sender<(u64, SyncEvent)>>,
    _task: Option<Task<()>>,
    /// The latest Hub aggregate (`/api/stats` shape).
    pub hub_stats: Option<Value>,
    /// `statsPushRevision`: counts the aggregates pushed.
    stats_revision: u64,
    /// What the views show: the Hub aggregate with the live local device.
    pub stats: Option<Value>,
    /// `stats.periods` as the app's usage model.
    pub summary: Option<UsageSummary>,
    /// Synced ranges derived from every device's History.
    pub ranges: BTreeMap<PeriodKind, Period>,
    /// Per-device rows of those ranges (`[{deviceId, period, range}]`).
    pub range_devices: BTreeMap<PeriodKind, Vec<Value>>,
    pub stream_connected: bool,
    pub stream_failure: Option<StreamFailure>,
    pub host: HostStatus,
    pub build: Option<HubBuildProbe>,
    /// Whether a client secret is stored (`None` while unknown).
    pub client_secret_set: Option<bool>,
    /// The hosted Hub's secret, kept in memory for the copy button.
    pub host_secret: Option<Secret>,
    /// The latest local device record (uploaded / ingested).
    pub local_record: Option<Value>,
    /// The `daily_session_sync` the running collector was started with.
    collector_daily: Option<bool>,
    /// `publishRanges` memo for the hosted Hub.
    host_ranges: Arc<fixed_ranges::HostRangePublisher>,
    /// Remote fixed-range reads (`createFixedRangeReadCache`).
    range_cache: Arc<Mutex<tm_sync::synced_fixed_period::FixedRangeReadCache>>,
    /// The resolution in flight or applied: `(key, result)`.
    range_resolution: Option<(String, Option<fixed_ranges::Resolved>)>,
    pub last_upload_at: Option<i64>,
    pub upload_failed: bool,
    pub save_error: Option<&'static str>,
    /// The iCloud runtime's status (`getStatus()`), in iCloud mode.
    pub icloud: Option<RuntimeStatus>,
    /// `devicesBeingDeleted`
    pub removing: BTreeSet<String>,
    /// The aggregate's limits (`stats.limits`), what the Limits view shows
    /// in a shared mode.
    pub limits: Option<LimitsSummary>,
    /// `historyEnabled` as the iCloud runtime reads it.
    history_enabled: Arc<AtomicBool>,
    /// Additional sync (created on first use).
    content: Option<content::Content>,
    /// `getSyncContentStatus()` for the current destination.
    pub content_status: Option<Value>,
    /// A sync-content request is running (`busy`).
    pub content_busy: bool,
    /// `message`: the last sync-content error key.
    pub content_message: String,
}

impl SyncState {
    /// Shared modes present the multi-device aggregate (`state.mode === 'sync'`).
    pub fn active(&self) -> bool {
        self.stats.is_some()
    }

    /// The aggregate's device rows.
    pub fn device_rows(&self) -> &[Value] {
        self.stats.as_ref().and_then(|s| s["devices"].as_array()).map(Vec::as_slice).unwrap_or(&[])
    }
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// `computePeriodWindows(now)`: Today and Month keys with their local ends.
pub fn compute_period_windows(now: chrono::DateTime<chrono::Local>) -> Value {
    use chrono::{Datelike, Duration, TimeZone};
    let date = now.date_naive();
    let next_day = date + Duration::days(1);
    let (y, m) = if date.month() == 12 { (date.year() + 1, 1) } else { (date.year(), date.month() + 1) };
    let next_month = chrono::NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(next_day);
    let at = |d: chrono::NaiveDate| {
        chrono::Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default())
            .earliest()
            .map(|t| iso(t.timestamp_millis()))
            .unwrap_or_default()
    };
    let mut windows = json!({
        "today": { "key": date.format("%Y-%m-%d").to_string(), "endsAt": at(next_day) },
        "month": { "key": date.format("%Y-%m").to_string(), "endsAt": at(next_month) },
    });
    if let Ok(zone) = iana_time_zone::get_timezone() {
        windows["timeZone"] = json!(zone);
    }
    windows
}

/// `dailySessionSyncEnabled: synced && hubMode !== 'icloud'`
/// (`main.js:601`): daily session ranges go to a Hub, not to iCloud.
pub(crate) fn daily_session_sync(sync: &crate::settings::sync::SyncSettings) -> bool {
    matches!(sync.hub_mode, HubMode::Client | HubMode::Host)
}

/// `composeLocalSyncStats(hubStats, localDevice)`: the Hub's devices with
/// this device replaced by its live record, re-aggregated. The Hub's own
/// copy's `receivedAt` survives as `hubReceivedAt` (when the upload landed).
pub fn compose_local_sync_stats(hub_stats: &Value, local: Option<&Value>, now: i64) -> Value {
    let Some(local) = local.filter(|l| l["deviceId"].as_str().is_some_and(|id| !id.is_empty())) else {
        return hub_stats.clone();
    };
    let Some(hub_devices) = hub_stats.get("devices").and_then(Value::as_array) else { return hub_stats.clone() };
    let local_id = local["deviceId"].as_str().unwrap_or("");
    let hub_copy = hub_devices.iter().find(|d| d["deviceId"].as_str() == Some(local_id));
    let mut local = local.clone();
    local["receivedAt"] = json!(iso(now));
    let mut devices: Vec<Value> =
        hub_devices.iter().filter(|d| d["deviceId"].as_str() != Some(local_id)).cloned().collect();
    devices.push(local);
    let stale_after = hub_stats.get("staleAfterMs").and_then(Value::as_u64).unwrap_or(DEFAULT_STALE_AFTER_MS);
    let mut stats = tm_sync::aggregate::aggregate_devices(&devices, stale_after, now);
    let hub_received = hub_copy.and_then(|d| d.get("receivedAt")).cloned().unwrap_or(Value::Null);
    for row in stats["devices"].as_array_mut().into_iter().flatten() {
        if row["deviceId"].as_str() == Some(local_id) {
            row["hubReceivedAt"] = hub_received.clone();
        }
    }
    for key in ["staleAfterMs", "historyRevision", "syncSettingsRevisions"] {
        if let Some(v) = hub_stats.get(key) {
            stats[key] = v.clone();
        }
    }
    stats
}

/// `postToHub(summary)`: delete the record under a former Device ID, then
/// upload. A failed deletion is logged and the upload goes on. `None`: the
/// connection is over.
fn post_to_hub(
    posted: &posted::Posted,
    live: &AtomicBool,
    uploader: &mut SyncUploader,
    transport: &dyn tm_limits::http::Transport,
    endpoint: &HubEndpoint,
    summary: &Value,
    permission: &dyn Fn() -> (bool, Option<i64>),
) -> Option<anyhow::Result<()>> {
    let mut result = None;
    posted.post(summary["deviceId"].as_str().unwrap_or(""), live, |former| {
        if let Some(former) = former {
            if let Err(error) = tm_sync::client::delete_device(transport, endpoint, former) {
                eprintln!("[sync] cleanup of the former device ID failed: {error}");
            }
            if !live.load(Ordering::SeqCst) {
                return false;
            }
        }
        // `prepareUpload()`: titles only with this device's consent.
        let (titles, generation) = permission();
        let options = UploadOptions {
            sync_session_titles: titles,
            session_title_sync_generation: generation,
            ..UploadOptions::default()
        };
        let uploaded = uploader.upload(transport, endpoint, summary, &options, &|_| {}, now_ms());
        let uploaded = match uploaded {
            Ok(outcome) if outcome.response.ok() => Ok(()),
            Ok(outcome) => Err(anyhow::anyhow!("Hub upload failed with HTTP {}", outcome.response.status)),
            Err(_) => Err(anyhow::anyhow!("Hub upload failed")),
        };
        result.insert(uploaded).is_ok()
    });
    result
}

/// `embeddedHubWorker.ingest`'s start: a deletion that fails there fails the
/// ingest, and the next record tries both again.
fn ingest_into_host(
    posted: &posted::Posted,
    live: &AtomicBool,
    hub: &tm_hub::Hub,
    payload: &Value,
) -> Option<Result<Value, tm_hub::HubError>> {
    let mut result = None;
    posted.post(payload["deviceId"].as_str().unwrap_or(""), live, |former| {
        let accepted = former.map_or(Ok(()), |former| hub.delete_device(former)).and_then(|()| hub.ingest(payload));
        if let Err(error) = &accepted {
            eprintln!("[host-ingest] failed: {error}");
        }
        result.insert(accepted).is_ok()
    });
    result
}

impl TokenMonitor {
    /// This machine's id (`settings.deviceId`, else derived from the hostname).
    pub(crate) fn local_device_id(&self) -> Option<String> {
        self.settings.device_id.clone().or_else(|| local_device().map(|d| d.record(None).device_id))
    }

    /// The local device record (`summary` in upstream's sink), built from the
    /// latest collection and limits snapshot.
    fn build_local_record(&self) -> Option<Value> {
        let local = local_device()?;
        let device_id = self.local_device_id()?;
        let collected = self.collected_at.unwrap_or_else(chrono::Local::now);
        let updated_at = iso(collected.timestamp_millis());
        let interval = self.settings.sync.sync_upload_interval_ms;
        let ctx = tm_sync::record::RecordContext {
            device_id: &device_id,
            local: Some(local),
            agent_version: env!("CARGO_PKG_VERSION"),
            agent_runtime: tm_sync::record::DESKTOP_AGENT_RUNTIME,
            updated_at: &updated_at,
            projects_enabled: self.settings.collect.projects,
            tracked_clients: &self.settings.collect.clients,
            limits: self.limits.received.then_some(&self.limits.summary),
            history: self
                .trends
                .history
                .as_ref()
                .filter(|_| self.settings.history_enabled)
                .map(tm_sync::record::history_json),
            history_disabled: !self.settings.history_enabled,
            period_windows: Some(compute_period_windows(collected)),
            sync_upload_interval_ms: Some(interval),
            client_status: (!self.client_status.is_empty()).then(|| serde_json::json!(self.client_status)),
            client_health: self.client_health.clone(),
        };
        let mut record = tm_sync::record::device_record(&self.summary, &ctx);
        // `composeNativeRanges`: local only; payloads keep them off the wire.
        if let Some((ranges, windows)) = fixed_ranges::native_ranges(&self.summary) {
            record["nativeRanges"] = ranges;
            record["nativeRangeWindows"] = windows;
            // `dailySessionPeriods` (`collector.js:1787–1808`): each past
            // day of the daily window plus Today, for daily publication.
            let today = record.pointer("/periodWindows/today/key").and_then(Value::as_str).map(str::to_string);
            if daily_session_sync(&self.settings.sync)
                && let Some(daily) = self.collector.as_ref().and_then(|c| c.daily_sessions())
                && today.as_deref() == Some(daily.today_key.as_str())
            {
                let mut days: serde_json::Map<String, Value> =
                    daily.days.iter().map(|(k, p)| (k.clone(), tm_sync::record::period_json(p, true))).collect();
                days.insert(daily.today_key.clone(), tm_sync::record::period_json(&self.summary.today, true));
                record["dailySessionPeriods"] = Value::Object(days);
            }
        }
        Some(record)
    }

    /// (Re)start the runtime for the saved mode (`applyHubMode`).
    /// M8c: the transport the shared subscription list uses right now.
    pub(crate) fn subscription_source(&self) -> crate::subscriptions::store::Source {
        use crate::subscriptions::store::Source;
        match &self.sync.runtime {
            Some(Runtime::Client { endpoint, .. }) => Source::Remote(endpoint.clone()),
            Some(Runtime::Host { handle, demo_path: None, .. }) => Source::Embedded(handle.clone()),
            Some(Runtime::Icloud(started)) if started.temp_root.is_none() => Source::Icloud(started.runtime.clone()),
            _ => Source::Unavailable,
        }
    }

    pub(crate) fn start_sync(&mut self, cx: &mut Context<Self>) {
        self.sync.live.store(false, Ordering::SeqCst);
        self.sync.live = Arc::new(AtomicBool::new(true));
        self.sync.stopping.retain(|stop| !stop.is_finished());
        if let Some(runtime) = self.sync.runtime.take() {
            self.sync.stopping.push(runtime.shutdown());
        }
        let destination = posted::destination(&self.settings.sync);
        if self.sync.posted.as_ref().map(|p| &p.destination) != destination.as_ref() {
            let last = &self.settings.sync.last_posted_device_id;
            self.sync.posted = destination.map(|d| posted::Posted::new(d, last));
        }
        // The collector's `dailySessionSyncEnabled` follows the mode
        // (`electronUsageConfig({synced})`): restart it when that flips.
        let daily = daily_session_sync(&self.settings.sync);
        if self.sync.collector_daily.replace(daily).is_some_and(|was| was != daily) && self.collector.is_some() {
            self.restart_collector(cx);
        }
        self.sync.generation += 1;
        let generation = self.sync.generation;
        let mode = self.settings.sync.hub_mode;
        self.sync.running = mode;
        self.sync.hub_stats = None;
        self.sync.stats = None;
        self.sync.summary = None;
        self.usage_revision += 1;
        self.sync.ranges.clear();
        self.sync.range_devices.clear();
        self.sync.stream_connected = false;
        self.sync.stream_failure = None;
        self.sync.host = HostStatus::default();
        self.sync.build = None;
        self.sync.last_upload_at = None;
        self.sync.upload_failed = false;
        self.sync.icloud = None;
        self.sync.removing.clear();
        self.settings_panel.sync.remove_confirm.reset();
        self.sync.limits = None;
        self.sync.content_status = None;
        self.sync.content_message.clear();
        if !matches!(mode, HubMode::Client | HubMode::Host) && self.sync.content.is_some() {
            self.set_sync_content_context(Value::Null, cx);
        }
        self.sync.history_enabled.store(self.settings.history_enabled, Ordering::Relaxed);
        self.ensure_sync_channel(cx);
        let Some(sender) = self.sync.sender.clone() else { return };
        let demo = crate::app::demo_mode_requested();
        match mode {
            HubMode::Local if demo => self.apply_demo_fleet(),
            HubMode::Local => {}
            HubMode::Icloud => self.start_icloud(generation, sender, demo, cx),
            HubMode::Client => {
                if demo {
                    self.sync.client_secret_set.get_or_insert(false);
                } else {
                    // `initializeHubProfiles`: adopt the live connection.
                    let ops = profiles::initialize(&mut self.settings.sync, &self.settings.device_id);
                    if !ops.is_empty() {
                        self.save_settings();
                        cx.background_executor().spawn(async move { profiles::run(&ops) }).detach();
                    }
                    let url = self.settings.sync.hub_url.trim().to_string();
                    cx.background_executor()
                        .spawn(async move {
                            let secret = secrets::read(HubSecret::Client);
                            let set = secret.is_some();
                            let endpoint = HubEndpoint::new(&url, secret.as_ref().map(Secret::expose));
                            let _ = sender
                                .send((generation, SyncEvent::SecretSaved { which: HubSecret::Client, ok: set }))
                                .await;
                            if endpoint.is_configured() {
                                let _ = sender.send((generation, SyncEvent::ClientReady { endpoint })).await;
                            }
                        })
                        .detach();
                }
            }
            HubMode::Host => self.start_host(generation, sender, demo, cx),
        }
        self.publish_local_device(false);
        self.await_local_device(generation, cx);
        cx.notify();
    }

    /// The local device is detected on a background thread; until it is
    /// known no local record exists, so the aggregate would hold only the
    /// remote devices (and none of this machine's sessions). Publish the
    /// record as soon as detection finishes, whichever view is open.
    fn await_local_device(&mut self, generation: u64, cx: &mut Context<Self>) {
        if local_device().is_some() || !self.sync.running.is_shared() && !crate::app::demo_mode_requested() {
            return;
        }
        cx.spawn(async move |this, cx| {
            while local_device().is_none() {
                cx.background_executor().timer(std::time::Duration::from_millis(100)).await;
            }
            let _ = this.update(cx, |this, cx| {
                if this.sync.generation == generation {
                    this.ensure_local_sync_record();
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn ensure_sync_channel(&mut self, cx: &mut Context<Self>) {
        if self.sync.sender.is_some() {
            return;
        }
        let (tx, rx) = async_channel::unbounded::<(u64, SyncEvent)>();
        self.sync.sender = Some(tx);
        self.sync._task = Some(cx.spawn(async move |this, cx| {
            while let Ok((generation, event)) = rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if let SyncEvent::Posted(posted) = event {
                            // Also from a runtime a rename has just replaced.
                            this.note_posted_device(&posted);
                        } else if generation == this.sync.generation {
                            this.handle_sync_event(event, cx);
                        } else if let SyncEvent::HostStarted { handle, listener, demo_path } = event {
                            let stop = Runtime::Host { handle, listener, demo_path }.shutdown();
                            this.sync.stopping.push(stop);
                        } else if let SyncEvent::IcloudStarted(started) = event {
                            Runtime::Icloud(*started).shutdown();
                        }
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    fn handle_sync_event(&mut self, event: SyncEvent, cx: &mut Context<Self>) {
        match event {
            SyncEvent::Posted(posted) => self.note_posted_device(&posted),
            SyncEvent::FixedRanges { key, resolved } => {
                if self.sync.range_resolution.as_ref().is_some_and(|(k, _)| *k == key) {
                    self.apply_fixed_ranges(&resolved);
                    self.sync.range_resolution = Some((key, Some(*resolved)));
                }
            }
            SyncEvent::Stats(stats) => {
                self.notify_sync_content_stats(&stats, cx);
                // M8c `maybeAdoptSharedSubscriptionRevision`.
                self.subscriptions_on_stats(&stats, cx);
                self.sync.hub_stats = Some(stats);
                self.sync.stats_revision += 1;
                crate::diagnostics::note_hub_stats();
                self.recompose_sync_stats();
                // A Hub stats push records history too (main.js:3912-3914).
                self.record_limit_history(cx);
            }
            SyncEvent::Connected => {
                let was = self.sync.stream_connected;
                self.sync.stream_connected = true;
                self.sync.stream_failure = None;
                self.note_stream_status(was, true);
            }
            SyncEvent::Offline(failure) => {
                let was = self.sync.stream_connected;
                self.sync.stream_connected = false;
                self.sync.stream_failure = Some(failure);
                self.note_stream_status(was, false);
            }
            SyncEvent::Uploaded { ok, at } => {
                self.sync.upload_failed = !ok;
                if ok {
                    self.sync.last_upload_at = Some(at);
                }
            }
            SyncEvent::HostStarted { handle, listener, demo_path } => {
                self.sync.host.starting = false;
                self.sync.host.listening_port = Some(handle.local_addr().port());
                self.sync.host.https_url = handle.config().https_url.clone();
                self.sync.host.lan_addresses = if self.sync.host.https_url.is_empty() && demo_path.is_none() {
                    host::lan_ipv4_addresses()
                } else {
                    Vec::new()
                };
                let stats = handle.get_stats();
                let device = self.local_device_id().unwrap_or_default();
                let url = format!("http://127.0.0.1:{}", handle.local_addr().port());
                let secret = self.sync.host_secret.as_ref().map(|s| s.expose().to_string());
                self.set_sync_content_context(content::context("host", &url, secret.as_deref(), &device), cx);
                self.sync.runtime = Some(Runtime::Host { handle, listener, demo_path });
                self.sync.hub_stats = Some(stats);
                crate::diagnostics::note_hub_stats();
                self.publish_local_device(false);
                self.recompose_sync_stats();
                self.record_limit_history(cx);
                self.refresh_subscriptions(true, cx);
            }
            SyncEvent::HostFailed { code, message } => {
                self.sync.host.starting = false;
                self.sync.host.error = Some((code, message));
            }
            SyncEvent::Build(probe) => self.sync.build = Some(probe),
            SyncEvent::ClientReady { endpoint } => {
                let device = self.local_device_id().unwrap_or_default();
                let ctx = content::context("client", &endpoint.url, endpoint.secret.as_deref(), &device);
                self.set_sync_content_context(ctx, cx);
                self.start_client(endpoint, cx);
                self.refresh_subscriptions(true, cx);
            }
            SyncEvent::HostSecret(secret) => self.sync.host_secret = Some(secret),
            SyncEvent::ContentStatus { status, message } => {
                self.sync.content_busy = false;
                self.sync.content_message = message;
                if self.sync.content_status.as_ref().is_none_or(|s| s["identity"] != status["identity"]) {
                    self.close_sync_title_help(cx);
                }
                self.sync.content_status = Some(status);
                self.apply_shared_sync_values(cx);
            }
            SyncEvent::IcloudStarted(started) => {
                if self.settings.sync.icloud_writer_id.is_empty() {
                    self.settings.sync.icloud_writer_id = started.writer_id.clone();
                    if !crate::app::demo_mode_requested() {
                        self.save_settings();
                    }
                }
                self.sync.icloud = Some(started.runtime.status());
                self.sync.stream_connected = self.sync.icloud.as_ref().is_some_and(|s| s.state == "available");
                let stats = started.runtime.stats();
                self.sync.runtime = Some(Runtime::Icloud(*started));
                if let Some(stats) = stats {
                    self.sync.hub_stats = Some(stats);
                    crate::diagnostics::note_hub_stats();
                }
                self.publish_local_device(false);
                self.refresh_subscriptions(true, cx);
            }
            SyncEvent::IcloudStatus(status) => {
                self.sync.stream_connected = status.state == "available";
                self.sync.icloud = Some(*status);
                // M8c `receiveCloud`: a reconciliation may have found a newer list.
                self.subscriptions_on_icloud(cx);
            }
            SyncEvent::RetiredPublished(retired) => {
                let before = self.settings.sync.icloud_retired_device_ids.len();
                self.settings.sync.icloud_retired_device_ids.retain(|id| !retired.contains(id));
                if before != self.settings.sync.icloud_retired_device_ids.len() && !crate::app::demo_mode_requested() {
                    self.save_settings();
                }
            }
            SyncEvent::SecretSaved { which, ok } => match which {
                HubSecret::Client => self.sync.client_secret_set = Some(ok),
                HubSecret::Host => {
                    if !ok {
                        self.sync.save_error = Some("settings.sync.saveFailed");
                    }
                }
            },
        }
        cx.notify();
    }

    /// Client mode with an endpoint: the upload scheduler and the stream.
    fn start_client(&mut self, endpoint: HubEndpoint, cx: &mut Context<Self>) {
        let Some(sender) = self.sync.sender.clone() else { return };
        let Some(posted) = self.sync.posted.clone() else { return };
        let live = self.sync.live.clone();
        let generation = self.sync.generation;
        let transport = default_transport();
        let uploader = Arc::new(Mutex::new(SyncUploader::new()));
        let upload_endpoint = endpoint.clone();
        let upload_sender = sender.clone();
        let upload_transport = transport.clone();
        // `prepareUpload()`: titles only with this device's consent for this Hub.
        let content = self.sync_content().clone();
        let reset_history = Arc::new(AtomicBool::new(false));
        let upload_reset = reset_history.clone();
        let scheduler = SyncUploadScheduler::new(
            self.settings.sync.sync_upload_interval_ms,
            Box::new(move |summary: &Value| {
                let mut uploader = uploader.lock().unwrap_or_else(|e| e.into_inner());
                if upload_reset.swap(false, Ordering::SeqCst) {
                    uploader.reset_history(true);
                }
                let result = post_to_hub(
                    &posted,
                    &live,
                    &mut uploader,
                    upload_transport.as_ref(),
                    &upload_endpoint,
                    summary,
                    &|| content.upload_permission(),
                );
                let Some(result) = result else { return Err(anyhow::anyhow!("hub_changed")) };
                let ok = result.is_ok();
                if ok {
                    let _ = upload_sender.send_blocking((generation, SyncEvent::Posted(posted.clone())));
                }
                let _ = upload_sender.send_blocking((generation, SyncEvent::Uploaded { ok, at: now_ms() }));
                result
            }),
            None,
        );
        let stream_sender = sender.clone();
        let stream_reset = reset_history.clone();
        let stream = StatsStream::start(endpoint.clone(), move |update| {
            let event = match update {
                StreamUpdate::Connected => SyncEvent::Connected,
                StreamUpdate::Stats { stats, .. } => SyncEvent::Stats(stats),
                StreamUpdate::Offline(failure) => {
                    // `startStatsStream`: a reconnect follows, and History
                    // may be gone on the other side.
                    stream_reset.store(true, Ordering::SeqCst);
                    SyncEvent::Offline(failure)
                }
                StreamUpdate::Event(_) => return,
            };
            let _ = stream_sender.send_blocking((generation, event));
        });
        self.sync.runtime = Some(Runtime::Client { scheduler, stream, endpoint: endpoint.clone(), reset_history });
        // `getHubBuildStatus`: the unauthenticated health probe.
        let url = endpoint.url.clone();
        cx.background_executor()
            .spawn(async move {
                let probe = probe_hub_build(transport.as_ref(), &url, BUILD_PROBE_TIMEOUT_MS);
                let _ = sender.send((generation, SyncEvent::Build(probe))).await;
            })
            .detach();
        self.publish_local_device(false);
    }

    /// The proxy setting changed: the running stream reconnects over the new
    /// route (`settings:update`'s `startStatsStream()`).
    pub(crate) fn restart_stats_stream(&self) {
        if let Some(Runtime::Client { stream, reset_history, .. }) = &self.sync.runtime {
            reset_history.store(true, Ordering::SeqCst);
            stream.restart();
        }
    }

    /// Host mode: start the embedded Hub (secret from the credential store,
    /// generated and stored on first use) off the UI thread.
    fn start_host(
        &mut self,
        generation: u64,
        sender: async_channel::Sender<(u64, SyncEvent)>,
        demo: bool,
        cx: &mut Context<Self>,
    ) {
        self.sync.host.starting = true;
        // `await stopHost()`: the last Hub still owes its store a flush.
        let stopping = std::mem::take(&mut self.sync.stopping);
        let settings = self.settings.sync.clone();
        let data_dir = crate::settings::shared_data_dir();
        let demo_seed = demo.then(|| {
            let s = &self.summary;
            demo::remote_records([s.today.totals.tokens, s.month.totals.tokens, s.all_time.totals.tokens], now_ms())
        });
        cx.background_executor()
            .spawn(async move {
                let secret = if demo {
                    secrets::generate()
                } else {
                    match secrets::read(HubSecret::Host) {
                        Some(secret) => secret.expose().to_string(),
                        None => {
                            let fresh = secrets::generate();
                            let ok = !fresh.is_empty() && secrets::write(HubSecret::Host, Some(&fresh)).is_ok();
                            let _ =
                                sender.send((generation, SyncEvent::SecretSaved { which: HubSecret::Host, ok })).await;
                            fresh
                        }
                    }
                };
                if secret.is_empty() {
                    let _ = sender
                        .send((
                            generation,
                            SyncEvent::HostFailed { code: "EINVAL".into(), message: "No shared secret".into() },
                        ))
                        .await;
                    return;
                }
                let _ = sender.send((generation, SyncEvent::HostSecret(Secret::new(secret.clone())))).await;
                let demo_path = demo.then(|| {
                    std::env::temp_dir().join(format!("tm-rs-demo-hub-{}-{generation}.sqlite", std::process::id()))
                });
                let data_path = match (&demo_path, &data_dir) {
                    (Some(path), _) => path.clone(),
                    (None, Some(dir)) => dir.join(tm_hub::DEFAULT_DATA_FILE),
                    (None, None) => {
                        let _ = sender
                            .send((
                                generation,
                                SyncEvent::HostFailed { code: "ENOENT".into(), message: "No data directory".into() },
                            ))
                            .await;
                        return;
                    }
                };
                let config = tm_hub::HubConfig {
                    // The demo Hub never leaves loopback.
                    host: if demo { "127.0.0.1".into() } else { "0.0.0.0".into() },
                    // The configured port in every mode, so the status row
                    // (`info.listeningPort`) and the Port field agree.
                    port: settings.hub_host_port,
                    secret,
                    data_path,
                    https_url: if demo { String::new() } else { settings.hub_host_https_url.clone() },
                    deployment: Some("app".into()),
                    sync_session_titles: settings.hub_sync_session_titles,
                    ..tm_hub::HubConfig::default()
                };
                for stop in stopping {
                    let _ = stop.join();
                }
                match tm_hub::Hub::start(config) {
                    Ok(handle) => {
                        let handle = Arc::new(handle);
                        for record in demo_seed.into_iter().flatten() {
                            let _ = handle.ingest(&record);
                        }
                        let stats_sender = sender.clone();
                        let listener = handle.on_stats(move |stats, _reason, _at| {
                            let _ = stats_sender.send_blocking((generation, SyncEvent::Stats(stats.clone())));
                        });
                        let _ = sender.send((generation, SyncEvent::HostStarted { handle, listener, demo_path })).await;
                    }
                    Err(error) => {
                        let text = format!("{error:#}");
                        let code = if text.contains("Address already in use") || text.contains("address in use") {
                            "EADDRINUSE"
                        } else if text.contains("HTTPS") {
                            "EINVAL"
                        } else {
                            "ERROR"
                        };
                        let _ =
                            sender.send((generation, SyncEvent::HostFailed { code: code.into(), message: text })).await;
                    }
                }
            })
            .detach();
    }

    /// iCloud mode (`startIcloudCollector`): persist the writer identity,
    /// then start the file-backed runtime off the UI thread.
    fn start_icloud(
        &mut self,
        generation: u64,
        sender: async_channel::Sender<(u64, SyncEvent)>,
        demo: bool,
        cx: &mut Context<Self>,
    ) {
        if !cfg!(target_os = "macos") {
            return;
        }
        // The local device may still be detecting: resolve the id off the UI
        // thread. The writer owns deletion snapshots across Device ID edits
        // and is persisted once known (`IcloudStarted`).
        let configured_id = self.settings.device_id.clone();
        let writer_id = self.settings.sync.icloud_writer_id.clone();
        let demo_seed = demo.then(|| {
            let s = &self.summary;
            demo::remote_records([s.today.totals.tokens, s.month.totals.tokens, s.all_time.totals.tokens], now_ms())
        });
        let mut request = icloud::StartRequest {
            device_id: String::new(),
            writer_id,
            retired_device_ids: self.settings.sync.icloud_retired_device_ids.clone(),
            history_enabled: self.sync.history_enabled.clone(),
            demo_seed,
            generation,
        };
        self.sync.icloud = None;
        cx.background_executor()
            .spawn(async move {
                let mut detected = configured_id;
                for _ in 0..100 {
                    if detected.is_some() {
                        break;
                    }
                    detected = local_device().map(|d| d.record(None).device_id);
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                let Some(device_id) = detected.filter(|id| !id.is_empty()) else { return };
                if request.writer_id.is_empty() {
                    request.writer_id = device_id.clone();
                }
                request.device_id = device_id;
                let stats_sender = sender.clone();
                let status_sender = sender.clone();
                let started = icloud::start(
                    request,
                    Arc::new(move |stats: &Value| {
                        let _ = stats_sender.send_blocking((generation, SyncEvent::Stats(stats.clone())));
                    }),
                    Arc::new(move |status: &RuntimeStatus| {
                        let _ = status_sender
                            .send_blocking((generation, SyncEvent::IcloudStatus(Box::new(status.clone()))));
                    }),
                );
                let _ = sender.send((generation, SyncEvent::IcloudStarted(Box::new(started)))).await;
            })
            .detach();
    }

    /// `retainIcloudDeviceIdentity(previous, next)`: leaving iCloud mode or
    /// changing the Device ID there retires the former identity.
    pub(crate) fn retain_icloud_identity(&mut self, previous_mode: HubMode, previous_id: Option<String>) {
        if previous_mode != HubMode::Icloud {
            return;
        }
        let changed = previous_id != self.settings.device_id || self.settings.sync.hub_mode != HubMode::Icloud;
        let previous = previous_id.or_else(|| local_device().map(|d| d.record(None).device_id));
        if let Some(id) = previous.filter(|id| changed && !id.is_empty())
            && !self.settings.sync.icloud_retired_device_ids.contains(&id)
        {
            self.settings.sync.icloud_retired_device_ids.push(id);
        }
    }

    /// Demo `local` mode: the fleet aggregated in-process, like the Hub would.
    fn apply_demo_fleet(&mut self) {
        let s = &self.summary;
        let records =
            demo::remote_records([s.today.totals.tokens, s.month.totals.tokens, s.all_time.totals.tokens], now_ms());
        let mut stats = tm_sync::aggregate::aggregate_devices(&records, DEFAULT_STALE_AFTER_MS, now_ms());
        stats["staleAfterMs"] = json!(DEFAULT_STALE_AFTER_MS);
        self.sync.hub_stats = Some(stats);
        crate::diagnostics::note_hub_stats();
    }

    /// A new collection or limits snapshot: refresh the local record, queue
    /// it for the Hub (client), ingest it (host) and recompose the stats.
    /// `limits_only` marks a limits-only change the scheduler may defer.
    pub(crate) fn publish_local_device(&mut self, limits_only: bool) {
        if matches!(self.data, crate::app::DataState::Loading) || self.placeholder_data() {
            return;
        }
        if !self.sync.running.is_shared() && !crate::app::demo_mode_requested() {
            return;
        }
        if let Some(record) = self.build_local_record() {
            self.send_local_record(record, limits_only);
        }
        self.recompose_sync_stats();
    }

    /// Queue (client) or ingest (host) the local record.
    fn send_local_record(&mut self, record: Value, limits_only: bool) {
        self.sync.local_record = Some(record.clone());
        match &self.sync.runtime {
            Some(Runtime::Client { scheduler, .. }) => scheduler.enqueue(record, None, limits_only),
            Some(Runtime::Host { handle, .. }) => {
                let handle = handle.clone();
                let summary = record;
                let content = self.sync.content.clone();
                let publisher = self.sync.host_ranges.clone();
                let generation = self.sync.generation;
                let sender = self.sync.sender.clone();
                let Some(posted) = self.sync.posted.clone() else { return };
                let live = self.sync.live.clone();
                std::thread::spawn(move || {
                    // `embeddedHubWorker.ingest`: the wire payload, then the
                    // native ranges in-process (`publishRanges`).
                    let (titles, title_generation) = content.map_or((false, None), |c| c.upload_permission());
                    let options = tm_sync::payload::PayloadOptions {
                        sync_session_titles: titles,
                        session_title_sync_generation: title_generation,
                        ..Default::default()
                    };
                    let payload = tm_sync::payload::sync_payload(&summary, &options);
                    let Some(accepted) = ingest_into_host(&posted, &live, &handle, &payload) else { return };
                    let ok = accepted.is_ok();
                    if ok && let Some(sender) = &sender {
                        let _ = sender.send_blocking((generation, SyncEvent::Posted(posted.clone())));
                    }
                    if let Ok(accepted) = accepted
                        && publisher.publish(&handle, &summary, titles, title_generation)
                        && summary.get("dailySessionPeriods").is_some()
                        && payload.pointer("/history/dailyTotalsOmitted").and_then(Value::as_f64).unwrap_or(0.0) > 0.0
                        && accepted.pointer("/history/summary/activeDaysComplete") != Some(&Value::Bool(true))
                    {
                        // The calendar the payload omitted comes back from
                        // the daily pages (`restoreHistory`).
                        let paged = tm_sync::payload::PayloadOptions { paged_sessions: true, ..options };
                        let _ = handle.restore_history(&tm_sync::payload::sync_payload(&summary, &paged));
                    }
                    if let Some(sender) = sender {
                        let _ = sender.send_blocking((generation, SyncEvent::Uploaded { ok, at: now_ms() }));
                    }
                });
            }
            Some(Runtime::Icloud(started)) => {
                // `visibleSummary`: iCloud has no upload cadence.
                let mut summary = record;
                summary["syncUploadIntervalMs"] = json!(0);
                let local_id = summary["deviceId"].as_str().unwrap_or("").to_string();
                let retired = self.settings.sync.icloud_retired_device_ids.clone();
                let write = started.runtime.write_device(&summary, &retired);
                let generation = self.sync.generation;
                let sender = self.sync.sender.clone();
                std::thread::spawn(move || {
                    let ok = write.wait();
                    if let Some(sender) = sender {
                        let _ = sender.send_blocking((generation, SyncEvent::Uploaded { ok, at: now_ms() }));
                        if ok && !retired.is_empty() && !local_id.is_empty() {
                            let _ = sender.send_blocking((generation, SyncEvent::RetiredPublished(retired)));
                        }
                    }
                });
            }
            None => {}
        }
    }

    /// Save `lastPostedDeviceId`, unless the settings already point at another
    /// destination than the one `posted` is about.
    fn note_posted_device(&mut self, posted: &posted::Posted) {
        let id = posted.last();
        if self.settings.sync.last_posted_device_id != id
            && posted::destination(&self.settings.sync).as_ref() == Some(&posted.destination)
            && !crate::app::demo_mode_requested()
        {
            self.settings.sync.last_posted_device_id = id;
            self.save_settings();
        }
    }

    /// Model lists (OpenCode Free) are never uploaded, so the Hub's limits
    /// lack them: show this device's own beside the synced accounts.
    fn keep_model_lists(&mut self) {
        let Some(synced) = &mut self.sync.limits else { return };
        let local = self.limits.local_display.as_ref().unwrap_or(&self.limits.summary);
        crate::views::limits::free_models::keep_local_lists(synced, local);
    }

    /// Recompose the display stats (live local device over the Hub's) and
    /// the derived periods/ranges.
    pub(crate) fn recompose_sync_stats(&mut self) {
        let Some(hub) = self.sync.hub_stats.as_ref() else {
            self.sync.stats = None;
            self.sync.summary = None;
            self.usage_revision += 1;
            self.sync.limits = None;
            self.sync.ranges.clear();
            self.sync.range_devices.clear();
            return;
        };
        let now = now_ms();
        // Host mode ingests the local device into the Hub itself; client and
        // demo views overlay the live record.
        let overlay = !matches!(self.sync.runtime, Some(Runtime::Host { .. }));
        let stats =
            if overlay { compose_local_sync_stats(hub, self.sync.local_record.as_ref(), now) } else { hub.clone() };
        let mut stats = stats;
        if crate::app::demo_mode_requested() {
            // The website demo names each device by its hostname.
            for row in stats["devices"].as_array_mut().into_iter().flatten() {
                if demo::is_demo_device(row["deviceId"].as_str().unwrap_or("")) {
                    row["displayName"] = row["hostname"].clone();
                }
            }
        }
        // `projectSessionDeviceStats` (WP2 A2.7): each synced session's source device.
        let mut projected = tm_sync::aggregate::project_session_device_stats(&stats);
        self.overlay_all_time_sessions(&mut projected);
        self.sync.summary = Some(period::summary_from_stats(&projected));
        self.usage_revision += 1;
        self.sync.limits = stats.get("limits").filter(|l| l.is_object()).map(LimitsSummary::from_value);
        self.keep_model_lists();
        let ranges = self.synced_history_ranges(&stats, now);
        self.sync.ranges = ranges.iter().map(|(k, rows)| (*k, coordinator::merged_fallback_period(rows))).collect();
        self.sync.range_devices = ranges.clone();
        self.sync.stats = Some(stats);
        // A confirmation ends with the row's Remove button.
        let local = self.local_device_id().unwrap_or_default();
        let rows = self.sync.device_rows();
        self.settings_panel.sync.remove_confirm.keep_if(|id| removal::check_eligible(rows, id, &local).is_ok());
        self.resolve_fixed_ranges(ranges, now);
    }

    /// `resolveSyncedPeriodForStats`: published fixed ranges (and paged
    /// Today/Month sessions) replace the History fallback once read. Reads
    /// run on a background thread; an unchanged key reuses the last result.
    fn resolve_fixed_ranges(&mut self, fallback: BTreeMap<PeriodKind, Vec<Value>>, now: i64) {
        let Some(stats) = self.sync.stats.as_ref() else { return };
        let today = tm_collector::graph::local_today_key();
        let local = self.sync.local_record.as_ref();
        let Some(key) = fixed_ranges::resolution_key(stats, local, self.week_starts_on, &today) else {
            self.sync.range_resolution = None;
            return;
        };
        match &self.sync.range_resolution {
            Some((k, Some(resolved))) if *k == key => {
                let resolved = resolved.clone();
                self.apply_fixed_ranges(&resolved);
                return;
            }
            Some((k, None)) if *k == key => return,
            _ => {}
        }
        let reader = match &self.sync.runtime {
            Some(Runtime::Client { endpoint, .. }) => fixed_ranges::RangeReader::Client {
                transport: tm_sync::client::default_transport(),
                endpoint: endpoint.clone(),
            },
            Some(Runtime::Host { handle, .. }) => fixed_ranges::RangeReader::Host(handle.clone()),
            Some(Runtime::Icloud(started)) => fixed_ranges::RangeReader::Icloud(started.runtime.clone()),
            None => return,
        };
        let Some(sender) = self.sync.sender.clone() else { return };
        self.sync.range_resolution = Some((key.clone(), None));
        let (stats, local) = (stats.clone(), local.cloned());
        let cache = self.sync.range_cache.clone();
        let generation = self.sync.generation;
        let week_starts_on = self.week_starts_on;
        std::thread::spawn(move || {
            let resolved =
                fixed_ranges::resolve(&stats, local.as_ref(), &fallback, &reader, &cache, now, week_starts_on);
            let _ = sender.send_blocking((generation, SyncEvent::FixedRanges { key, resolved: Box::new(resolved) }));
        });
    }

    fn apply_fixed_ranges(&mut self, resolved: &fixed_ranges::Resolved) {
        for (kind, (period, rows)) in &resolved.ranges {
            self.sync.ranges.insert(*kind, period::period_from_json(period));
            self.sync.range_devices.insert(*kind, rows.clone());
        }
        if let Some(summary) = self.sync.summary.as_mut() {
            for (kind, paged) in &resolved.sessions {
                let paged = period::period_from_json(paged).sessions;
                let target = match kind {
                    PeriodKind::Today => &mut summary.today.sessions,
                    PeriodKind::Month => &mut summary.month.sessions,
                    _ => continue,
                };
                *target = merge_paged_sessions(target, paged);
            }
        }
    }

    /// `rendererAllTimeSessions`: uploads carry no all-time session detail,
    /// so the synced TOTAL list is the Hub's month sessions plus this
    /// machine's full all-time list (`mergedLocalAllTimeSessions`), each
    /// labeled with its single source device over Month and All Time.
    fn overlay_all_time_sessions(&self, stats: &mut Value) {
        let local_id = self.local_device_id().unwrap_or_default();
        let local_sessions: serde_json::Map<String, Value> = self
            .summary
            .all_time
            .sessions
            .iter()
            .map(|(key, session)| (key.clone(), tm_sync::record::session_json(session)))
            .collect();
        let local_sessions = Value::Object(local_sessions);
        let merged = tm_sync::aggregate::merged_local_all_time_sessions(&stats["periods"], Some(&local_sessions));
        let mut devices: Vec<Value> = stats["devices"].as_array().cloned().unwrap_or_default();
        if let Some(local) = devices.iter_mut().find(|d| d["deviceId"].as_str() == Some(local_id.as_str())) {
            local["periods"]["allTime"]["sessions"] = local_sessions;
        }
        let sourced =
            tm_sync::aggregate::project_session_device_sessions(&merged, &devices, &["month", "allTime"], true);
        if stats["periods"]["allTime"].is_object() {
            stats["periods"]["allTime"]["sessions"] = sourced;
        }
    }

    /// `historyFallbackForDevices` for every range: the local device's own
    /// History plus each remote device's synced History.
    fn synced_history_ranges(&self, stats: &Value, now: i64) -> BTreeMap<PeriodKind, Vec<Value>> {
        let local_id = self.local_device_id().unwrap_or_default();
        let today = tm_collector::graph::local_today_key();
        let sources: Vec<coordinator::HistorySource> = stats["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| {
                let id = row["deviceId"].as_str().unwrap_or("").to_string();
                let participates = row["periods"]["allTime"]["totalTokens"].as_f64().unwrap_or(0.0) > 0.0;
                if id == local_id {
                    return coordinator::HistorySource {
                        device_id: id,
                        history: self.trends.history.clone().filter(|_| self.settings.history_enabled),
                        today_key: today.clone(),
                        live_today: Some(self.summary.today.clone()),
                        participates,
                    };
                }
                let today_key = tm_sync::synced_fixed_period::device_day_state(row, now)
                    .map(|(current, _)| current)
                    .unwrap_or_else(|| today.clone());
                coordinator::HistorySource {
                    device_id: id,
                    history: row.get("history").and_then(coordinator::history_from_json),
                    today_key,
                    live_today: Some(period::period_from_json(&row["periods"]["today"])),
                    participates,
                }
            })
            .collect();
        PeriodKind::RANGES
            .into_iter()
            .filter_map(|kind| {
                let rows = coordinator::history_fallback_for_devices(kind, &sources, self.week_starts_on)?;
                Some((kind, rows))
            })
            .collect()
    }

    /// The local device is detected in the background; once it is known,
    /// put its record into the aggregate.
    pub(crate) fn ensure_local_sync_record(&mut self) {
        if self.sync.hub_stats.is_some() && self.sync.local_record.is_none() && local_device().is_some() {
            self.publish_local_device(false);
        }
    }

    /// The Additional sync runtime (one per app run).
    pub(crate) fn sync_content(&mut self) -> &content::Content {
        let content = self.sync.content.get_or_insert_with(|| content::Content::new(crate::app::demo_mode_requested()));
        // `getLocalValue('modelAliases')` reads the current settings.
        content.set_local_aliases(&self.settings.model_aliases, &self.settings.model_alias_grouping);
        content.set_local_pricing(&self.settings.collection.pricing_value());
        content
    }

    /// `applyLocalValue`: shared documents the runtime adopted from the Hub
    /// become this device's settings.
    fn apply_shared_sync_values(&mut self, cx: &mut Context<Self>) {
        let Some(content) = self.sync.content.as_ref() else { return };
        let applied = content.take_applied();
        if applied.is_empty() {
            return;
        }
        for (kind, value) in applied {
            if kind == "customPricing" {
                self.apply_shared_custom_pricing(&value, cx);
                continue;
            }
            if kind != "modelAliases" {
                continue;
            }
            if let Some(aliases) = value.get("modelAliases").filter(|v| v.is_object()) {
                self.settings.model_aliases = aliases.clone();
            }
            let grouping = value.get("modelAliasGrouping").and_then(Value::as_str).unwrap_or("");
            self.settings.model_alias_grouping = tm_core::model_alias::normalize_grouping(grouping).to_string();
        }
        if !crate::app::demo_mode_requested() {
            self.save_settings();
        }
        cx.notify();
    }

    /// `notifyStats`: a Hub snapshot whose shared-document revisions moved
    /// makes the sync-content runtime catch up (off the UI thread).
    fn notify_sync_content_stats(&mut self, stats: &Value, cx: &mut Context<Self>) {
        if self.sync.content.is_none() || stats.get("syncSettingsRevisions").is_none() {
            return;
        }
        let content = self.sync_content().clone();
        let generation = self.sync.generation;
        let Some(sender) = self.sync.sender.clone() else { return };
        let stats = json!({ "syncSettingsRevisions": stats["syncSettingsRevisions"].clone() });
        cx.background_executor()
            .spawn(async move {
                if content.notify_stats(&stats, false, false) {
                    let status = content.status(false);
                    let _ =
                        sender.send((generation, SyncEvent::ContentStatus { status, message: String::new() })).await;
                }
            })
            .detach();
    }

    /// `syncContentContext()` changed: rebind and refresh the status.
    fn set_sync_content_context(&mut self, ctx: Value, cx: &mut Context<Self>) {
        let content = self.sync_content().clone();
        let generation = self.sync.generation;
        let Some(sender) = self.sync.sender.clone() else { return };
        let refresh = !ctx.is_null();
        cx.background_executor()
            .spawn(async move {
                let status = content.set_context(ctx);
                let status = if refresh { content.status(true) } else { status };
                let _ = sender.send((generation, SyncEvent::ContentStatus { status, message: String::new() })).await;
            })
            .detach();
    }

    /// Run one sync-content request off the UI thread and report its status
    /// (`run(action)`); `{ok, status, error}` results carry the error key.
    pub(crate) fn run_sync_content(
        &mut self,
        action: impl FnOnce(&content::Content) -> Value + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.sync.content_busy {
            return;
        }
        let content = self.sync_content().clone();
        let generation = self.sync.generation;
        let Some(sender) = self.sync.sender.clone() else { return };
        self.sync.content_busy = true;
        self.sync.content_message.clear();
        cx.notify();
        cx.background_executor()
            .spawn(async move {
                let result = action(&content);
                let (status, message) = if result.get("status").is_some() {
                    let ok = result["ok"] == Value::Bool(true);
                    let error = result["error"].as_str().unwrap_or("unreachable").to_string();
                    (result["status"].clone(), if ok { String::new() } else { error })
                } else {
                    (result, String::new())
                };
                let _ = sender.send((generation, SyncEvent::ContentStatus { status, message })).await;
            })
            .detach();
    }

    /// Run a Hub profile change's secret moves, then reconnect.
    pub(crate) fn apply_secret_ops(&mut self, ops: Vec<profiles::SecretOp>, cx: &mut Context<Self>) {
        if crate::app::demo_mode_requested() {
            // The demo never touches the credential store.
            for op in &ops {
                if let profiles::SecretOp::SetClient(value) = op {
                    self.sync.client_secret_set = Some(value.is_some());
                }
            }
            self.start_sync(cx);
            return;
        }
        // The settings name another connection already; the runtime of the old
        // one must not post this device's new record to it.
        self.sync.live.store(false, Ordering::SeqCst);
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { profiles::run(&ops) }).await;
            let _ = this.update(cx, |this, cx| {
                this.sync.save_error = result.is_err().then_some("settings.sync.saveFailed");
                this.start_sync(cx);
            });
        })
        .detach();
    }

    /// `hubSecretRegenButton`: a fresh host secret, then restart the Hub.
    pub(crate) fn regenerate_host_secret(&mut self, cx: &mut Context<Self>) {
        if crate::app::demo_mode_requested() {
            self.start_sync(cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    let fresh = secrets::generate();
                    !fresh.is_empty() && secrets::write(HubSecret::Host, Some(&fresh)).is_ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if ok {
                    this.start_sync(cx);
                } else {
                    this.sync.save_error = Some("settings.sync.saveFailed");
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// `hasPendingSyncedOwnership(stats, periodKey)`: a synced period whose
    /// session pages (Today / Month with omitted details, or a fixed range)
    /// have not been read yet, so session owners are not final.
    pub(crate) fn synced_session_pages_pending(&self, kind: PeriodKind) -> bool {
        if !self.sync.active() || kind == PeriodKind::AllTime {
            return false;
        }
        let Some(stats) = self.sync.stats.as_ref() else { return false };
        let has_revisions = stats.get("fixedRangeRevisions").and_then(Value::as_object).is_some_and(|r| !r.is_empty());
        let paged = if kind.is_range() {
            has_revisions
        } else {
            stats
                .pointer(&format!("/sessionDetailsOmitted/{}", kind.id()))
                .and_then(Value::as_f64)
                .is_some_and(|n| n > 0.0)
                && has_revisions
        };
        paged && !matches!(&self.sync.range_resolution, Some((_, Some(_))))
    }

    /// The current period's numbers in a shared mode (`None` when sync is
    /// not presenting an aggregate).
    pub(crate) fn synced_period(&self, kind: PeriodKind) -> Option<&Period> {
        if kind.is_range() {
            return self.sync.ranges.get(&kind);
        }
        self.sync.summary.as_ref().map(|s| s.period(kind))
    }
}

/// `attachSyncedSessionPages`: each paged session over its inline row; an
/// ambiguous source device (paged first, then inline) wins over a single one.
fn merge_paged_sessions(
    inline: &std::collections::BTreeMap<String, tm_core::usage::Session>,
    paged: std::collections::BTreeMap<String, tm_core::usage::Session>,
) -> std::collections::BTreeMap<String, tm_core::usage::Session> {
    paged
        .into_iter()
        .map(|(key, mut session)| {
            let paged_ambiguous = session.meta.source_device.as_ref().is_some_and(|d| d.ambiguous);
            if !paged_ambiguous
                && let Some(device) =
                    inline.get(&key).and_then(|i| i.meta.source_device.as_ref()).filter(|d| d.ambiguous)
            {
                session.meta.source_device = Some(device.clone());
            }
            (key, session)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, tokens: u64, at: &str) -> Value {
        json!({ "deviceId": id, "hostname": id, "platform": "darwin-arm64", "updatedAt": at, "receivedAt": at,
            "today": { "totalTokens": tokens, "clients": { "codex": tokens } },
            "month": { "totalTokens": tokens }, "allTime": { "totalTokens": tokens } })
    }

    #[::core::prelude::v1::test]
    fn local_overlay_replaces_the_hub_copy() {
        let now = now_ms();
        let at = iso(now - 1_000);
        let hub = tm_sync::aggregate::aggregate_devices(&[record("a", 10, &at), record("me", 5, &at)], 600_000, now);
        let live = record("me", 7, &iso(now));
        let stats = compose_local_sync_stats(&hub, Some(&live), now);
        assert_eq!(stats["periods"]["allTime"]["totalTokens"], 17);
        let me = stats["devices"].as_array().unwrap().iter().find(|d| d["deviceId"] == "me").unwrap();
        assert_eq!(me["hubReceivedAt"], json!(at));
    }

    #[::core::prelude::v1::test]
    fn period_windows_shape() {
        let windows = compute_period_windows(chrono::Local::now());
        assert_eq!(windows["today"]["key"].as_str().unwrap().len(), 10);
        assert_eq!(windows["month"]["key"].as_str().unwrap().len(), 7);
        assert!(tm_sync::aggregate::normalize_period_windows(&windows).is_some());
    }

    /// Loopback only: a Host-mode Hub ingests one device in-process and a
    /// client uploads another over HTTP; the client's SSE stream sees both.
    #[::core::prelude::v1::test]
    fn loopback_host_and_client_round_trip() {
        let dir = std::env::temp_dir().join(format!("tm-rs-sync-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = tm_hub::HubConfig {
            host: "127.0.0.1".into(),
            port: 0,
            secret: secrets::generate(),
            data_path: dir.join("hub.sqlite"),
            ..tm_hub::HubConfig::default()
        };
        let secret = config.secret.clone();
        let handle = tm_hub::Hub::start(config).unwrap();
        let now = now_ms();
        handle.ingest(&record("host", 3, &iso(now))).unwrap();
        let endpoint = HubEndpoint::new(&format!("http://127.0.0.1:{}", handle.local_addr().port()), Some(&secret));
        let transport = default_transport();
        let mut uploader = SyncUploader::new();
        let outcome = uploader
            .upload(
                transport.as_ref(),
                &endpoint,
                &record("client", 4, &iso(now)),
                &UploadOptions::default(),
                &|_| {},
                now,
            )
            .unwrap();
        assert!(outcome.response.ok(), "status {}", outcome.response.status);
        let (tx, rx) = std::sync::mpsc::channel();
        let mut stream = StatsStream::start(endpoint, move |update| {
            if let StreamUpdate::Stats { stats, .. } = update {
                let _ = tx.send(stats);
            }
        });
        let stats = rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
        stream.stop();
        assert_eq!(stats["devices"].as_array().unwrap().len(), 2);
        assert_eq!(stats["periods"]["allTime"]["totalTokens"], 7);
        let probe =
            probe_hub_build(transport.as_ref(), &format!("http://127.0.0.1:{}", handle.local_addr().port()), 2000);
        assert_eq!(probe.runtime, "node-hub");
        assert_eq!(probe.deployment.as_deref(), Some("app"));
        // `deleteDeviceFromHub`: DELETE /api/devices/:id (404 counts as done).
        let base = format!("http://127.0.0.1:{}", handle.local_addr().port());
        let endpoint = HubEndpoint::new(&base, Some(&secret));
        tm_sync::client::delete_device(transport.as_ref(), &endpoint, "client").unwrap();
        tm_sync::client::delete_device(transport.as_ref(), &endpoint, "client").unwrap();
        assert_eq!(handle.get_stats()["devices"].as_array().unwrap().len(), 1);
        let wrong = HubEndpoint::new(&base, Some("wrong"));
        assert!(tm_sync::client::delete_device(transport.as_ref(), &wrong, "host").is_err());
        handle.stop().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
