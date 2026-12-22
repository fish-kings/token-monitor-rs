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
//! - `icloud`: reserved for the iCloud Drive runtime (tm-sync `icloud`),
//!   not started yet.
//!
//! Background threads report through one channel drained on the UI thread;
//! every event carries the runtime generation, so a stopped runtime cannot
//! repaint a newer one. Secrets come only from the rewrite's credential
//! store ([`secrets`]) and are never logged.
//!
//! `TOKEN_MONITOR_DEMO=1` never touches the network or the credential
//! store: `local` mode shows the demo fleet aggregated in-process, `host`
//! mode starts the embedded Hub on loopback (temporary data file) and
//! ingests the fleet into it, `client` mode stays "not configured".

pub mod coordinator;
pub mod demo;
pub mod host;
pub mod period;
pub mod secrets;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use gpui_kit::*;
use serde_json::{Value, json};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary};
use tm_limits::credentials::Secret;
use tm_sync::client::build_status::{HubBuildProbe, StreamFailure, probe_hub_build};
use tm_sync::client::scheduler::SyncUploadScheduler;
use tm_sync::client::stream::{StatsStream, StreamUpdate};
use tm_sync::client::uploader::{SyncUploader, UploadOptions};
use tm_sync::client::{HubEndpoint, default_transport};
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
        _stream: StatsStream,
    },
    Host {
        handle: Arc<tm_hub::HubHandle>,
        listener: u64,
        /// The loopback demo Hub's temporary data file.
        demo_path: Option<std::path::PathBuf>,
    },
}

impl Runtime {
    /// Stop on a background thread: joins network workers and flushes the
    /// Hub, which must not block the UI.
    fn shutdown(self) {
        std::thread::spawn(move || match self {
            Runtime::Client { mut scheduler, _stream } => {
                scheduler.stop();
                drop(_stream);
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
        });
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
    sender: Option<async_channel::Sender<(u64, SyncEvent)>>,
    _task: Option<Task<()>>,
    /// The latest Hub aggregate (`/api/stats` shape).
    pub hub_stats: Option<Value>,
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
    pub last_upload_at: Option<i64>,
    pub upload_failed: bool,
    pub save_error: Option<&'static str>,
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
            history: None,
            period_windows: Some(compute_period_windows(collected)),
            sync_upload_interval_ms: Some(interval),
        };
        Some(tm_sync::record::device_record(&self.summary, &ctx))
    }

    /// (Re)start the runtime for the saved mode (`applyHubMode`).
    pub(crate) fn start_sync(&mut self, cx: &mut Context<Self>) {
        if let Some(runtime) = self.sync.runtime.take() {
            runtime.shutdown();
        }
        self.sync.generation += 1;
        let generation = self.sync.generation;
        let mode = self.settings.sync.hub_mode;
        self.sync.running = mode;
        self.sync.hub_stats = None;
        self.sync.stats = None;
        self.sync.summary = None;
        self.sync.ranges.clear();
        self.sync.range_devices.clear();
        self.sync.stream_connected = false;
        self.sync.stream_failure = None;
        self.sync.host = HostStatus::default();
        self.sync.build = None;
        self.sync.last_upload_at = None;
        self.sync.upload_failed = false;
        self.ensure_sync_channel(cx);
        let Some(sender) = self.sync.sender.clone() else { return };
        let demo = crate::app::demo_mode_requested();
        match mode {
            HubMode::Local if demo => self.apply_demo_fleet(),
            HubMode::Local | HubMode::Icloud => {}
            HubMode::Client => {
                if demo {
                    self.sync.client_secret_set = Some(false);
                } else {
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
        cx.notify();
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
                        if generation == this.sync.generation {
                            this.handle_sync_event(event, cx);
                        } else if let SyncEvent::HostStarted { handle, listener, demo_path } = event {
                            Runtime::Host { handle, listener, demo_path }.shutdown();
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
            SyncEvent::Stats(stats) => {
                self.sync.hub_stats = Some(stats);
                self.recompose_sync_stats();
            }
            SyncEvent::Connected => {
                self.sync.stream_connected = true;
                self.sync.stream_failure = None;
            }
            SyncEvent::Offline(failure) => {
                self.sync.stream_connected = false;
                self.sync.stream_failure = Some(failure);
            }
            SyncEvent::Uploaded { ok, at } => {
                self.sync.upload_failed = !ok;
                if ok {
                    self.sync.last_upload_at = Some(at);
                    self.note_posted_device();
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
                self.sync.runtime = Some(Runtime::Host { handle, listener, demo_path });
                self.sync.hub_stats = Some(stats);
                self.publish_local_device(false);
                self.recompose_sync_stats();
            }
            SyncEvent::HostFailed { code, message } => {
                self.sync.host.starting = false;
                self.sync.host.error = Some((code, message));
            }
            SyncEvent::Build(probe) => self.sync.build = Some(probe),
            SyncEvent::ClientReady { endpoint } => self.start_client(endpoint, cx),
            SyncEvent::HostSecret(secret) => self.sync.host_secret = Some(secret),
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
        let generation = self.sync.generation;
        let transport = default_transport();
        let uploader = Arc::new(Mutex::new(SyncUploader::new()));
        let upload_endpoint = endpoint.clone();
        let upload_sender = sender.clone();
        let upload_transport = transport.clone();
        let titles = self.settings.sync.hub_sync_session_titles;
        let scheduler = SyncUploadScheduler::new(
            self.settings.sync.sync_upload_interval_ms,
            Box::new(move |summary: &Value| {
                let mut uploader = uploader.lock().unwrap_or_else(|e| e.into_inner());
                let options = UploadOptions { sync_session_titles: titles, ..UploadOptions::default() };
                let result =
                    uploader.upload(upload_transport.as_ref(), &upload_endpoint, summary, &options, &|_| {}, now_ms());
                let ok = matches!(&result, Ok(outcome) if outcome.response.ok());
                let _ = upload_sender.send_blocking((generation, SyncEvent::Uploaded { ok, at: now_ms() }));
                match result {
                    Ok(outcome) if outcome.response.ok() => Ok(()),
                    Ok(outcome) => Err(anyhow::anyhow!("Hub upload failed with HTTP {}", outcome.response.status)),
                    Err(_) => Err(anyhow::anyhow!("Hub upload failed")),
                }
            }),
            None,
        );
        let stream_sender = sender.clone();
        let stream = StatsStream::start(endpoint.clone(), move |update| {
            let event = match update {
                StreamUpdate::Connected => SyncEvent::Connected,
                StreamUpdate::Stats { stats, .. } => SyncEvent::Stats(stats),
                StreamUpdate::Offline(failure) => SyncEvent::Offline(failure),
                StreamUpdate::Event(_) => return,
            };
            let _ = stream_sender.send_blocking((generation, event));
        });
        self.sync.runtime = Some(Runtime::Client { scheduler, _stream: stream });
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
                    port: if demo { 0 } else { settings.hub_host_port },
                    secret,
                    data_path,
                    https_url: if demo { String::new() } else { settings.hub_host_https_url.clone() },
                    deployment: Some("app".into()),
                    sync_session_titles: settings.hub_sync_session_titles,
                    ..tm_hub::HubConfig::default()
                };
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

    /// Demo `local` mode: the fleet aggregated in-process, like the Hub would.
    fn apply_demo_fleet(&mut self) {
        let s = &self.summary;
        let records =
            demo::remote_records([s.today.totals.tokens, s.month.totals.tokens, s.all_time.totals.tokens], now_ms());
        let mut stats = tm_sync::aggregate::aggregate_devices(&records, DEFAULT_STALE_AFTER_MS, now_ms());
        stats["staleAfterMs"] = json!(DEFAULT_STALE_AFTER_MS);
        self.sync.hub_stats = Some(stats);
    }

    /// A new collection or limits snapshot: refresh the local record, queue
    /// it for the Hub (client), ingest it (host) and recompose the stats.
    /// `limits_only` marks a limits-only change the scheduler may defer.
    pub(crate) fn publish_local_device(&mut self, limits_only: bool) {
        if matches!(self.data, crate::app::DataState::Loading) {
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
                let mut summary = record;
                if let Some(sessions) = summary["allTime"].get_mut("sessions") {
                    *sessions = json!({});
                }
                let generation = self.sync.generation;
                let sender = self.sync.sender.clone();
                std::thread::spawn(move || {
                    let ok = handle.ingest(&summary).is_ok();
                    if let Some(sender) = sender {
                        let _ = sender.send_blocking((generation, SyncEvent::Uploaded { ok, at: now_ms() }));
                    }
                });
            }
            None => {}
        }
    }

    /// `lastPostedDeviceId`: remember where this device's record went.
    fn note_posted_device(&mut self) {
        let Some(id) = self.local_device_id() else { return };
        if self.settings.sync.last_posted_device_id != id && !crate::app::demo_mode_requested() {
            self.settings.sync.last_posted_device_id = id;
            self.save_settings();
        }
    }

    /// Recompose the display stats (live local device over the Hub's) and
    /// the derived periods/ranges.
    pub(crate) fn recompose_sync_stats(&mut self) {
        let Some(hub) = self.sync.hub_stats.as_ref() else {
            self.sync.stats = None;
            self.sync.summary = None;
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
        self.sync.summary = Some(period::summary_from_stats(&stats));
        let ranges = self.synced_history_ranges(&stats, now);
        self.sync.ranges = ranges.iter().map(|(k, rows)| (*k, coordinator::merged_fallback_period(rows))).collect();
        self.sync.range_devices = ranges;
        self.sync.stats = Some(stats);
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

    /// Save a client secret (`None` clears it) and reconnect.
    pub(crate) fn save_hub_secret(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        if crate::app::demo_mode_requested() {
            self.sync.client_secret_set = Some(value.is_some());
            cx.notify();
            return;
        }
        let generation = self.sync.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { secrets::write(HubSecret::Client, value.as_deref()).map(|_| value.is_some()) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match result {
                    Ok(set) => {
                        this.sync.client_secret_set = Some(set);
                        this.sync.save_error = None;
                        if this.sync.generation == generation && this.settings.sync.hub_mode == HubMode::Client {
                            this.start_sync(cx);
                        }
                    }
                    Err(_) => this.sync.save_error = Some("settings.sync.saveFailed"),
                }
                cx.notify();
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

    /// The current period's numbers in a shared mode (`None` when sync is
    /// not presenting an aggregate).
    pub(crate) fn synced_period(&self, kind: PeriodKind) -> Option<&Period> {
        if kind.is_range() {
            return self.sync.ranges.get(&kind);
        }
        self.sync.summary.as_ref().map(|s| s.period(kind))
    }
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
        handle.stop().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
