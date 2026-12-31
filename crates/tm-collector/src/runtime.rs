//! The resident collector: watching, scheduling, delta ticks against the
//! full-scan anchor, the restart file, native ranges, History
//! reconciliation, pricing authority and the Cursor/Amp self-syncs.
//!
//! Port of upstream `startCollector` (`collector.js`: `loop`, `runTick`,
//! `performTick`, `scheduleTick`, `setupWatchers`, `handleWatchEvent`,
//! `handleWatchError`, `restoreAnchor`, `queueAnchorWrite`, `startAmpImport`,
//! the History baseline and `stop`) with the publication guard of
//! `usage/deviceRuntime.js` (a stopped runtime never publishes) and the
//! schedule of `settings/collection.mts`.
//!
//! One control thread owns all state and never blocks on a scan; each tick
//! runs on its own worker thread and reports back. Results reach the owner
//! through an async channel ([`CollectorHandle::events`]).
//!
//! The usage transform (session archive, project roots, WSL) plugs in
//! through [`CollectorHook`]s (see [`crate::hooks`]).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use tm_core::UsageSummary;
use tm_core::history::{self, Graph, History};
use tm_core::ranges::{NativePastRanges, compose_native_ranges};
use tm_core::usage::Period;

use crate::anchor::{ANCHOR_FILE, Anchor, AnchorWriter, Trust, anchor_trust, read_anchor};
use crate::delta::{CalendarChanged, Partitions, TickCalendar, can_target, delta_scan, full_scan};
use crate::pricing::{PricingCatalogRefresher, pricing_revision};
use crate::selfsync::{
    AmpFollowUp, AmpImporter, AmpSyncResult, CATCH_UP_BUSY_RETRY, SelfSyncKind, SelfSyncThrottle, SourceSyncQueue,
    SyncSelection, sync_antigravity,
};
use crate::sources::{SourceEnv, WatchRoots, self_sync_roots};
use crate::subprocess::CancelToken;
use crate::watch::{
    Debounce, WATCH_DEBOUNCE, WATCH_MAX_WAIT, WATCH_POLLING_ENTRY_LIMIT, WatchBackend, WatchBatch, WatchHost,
    WatchRefusal, WatchSignal, open_watch,
};
use crate::{CollectOptions, Tokscale};

/// Upstream `FULL_SCAN_INTERVAL_MS`: a full scan at least hourly so the
/// anchor cannot drift from reality.
pub const FULL_SCAN_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Smart mode's batch interval (`collectionSchedule`).
pub const SMART_INTERVAL: Duration = Duration::from_secs(10 * 60);
/// Upstream `FULL_HISTORY_INTERVAL_MS`: the History baseline is reconciled
/// with a full graph at least every six hours.
pub const FULL_HISTORY_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// `collectionMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionMode {
    /// Debounced watch ticks (3–5 s) plus the interval reconciliation.
    Live,
    /// Watch events batched by client, scanned on a 10-minute interval.
    Smart,
    /// Timer only, no watcher.
    Interval,
}

impl CollectionMode {
    pub fn parse(mode: &str) -> Self {
        match mode {
            "smart" => Self::Smart,
            "interval" => Self::Interval,
            _ => Self::Live,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RuntimeConfig {
    pub options: CollectOptions,
    pub mode: CollectionMode,
    /// The loop interval: `collectionIntervalMs`, or 10 minutes in Smart.
    pub interval: Duration,
    pub watch_debounce: Duration,
    pub watch_max_wait: Duration,
    /// `rs-collector-anchor.json`; `None` disables anchor persistence.
    pub anchor_path: Option<PathBuf>,
    /// Extra configuration folded into the anchor fingerprint (custom scan
    /// paths). The pricing revision is computed by the runtime itself.
    pub extra_fingerprint: String,
    /// Start with a full scan even when a fresh anchor exists.
    pub force_full_scan: bool,
    /// Explicit polling preference (`watchUsePolling`); `None` = native.
    pub watch_use_polling: bool,
    pub source_env: Option<SourceEnv>,
    /// `historyEnabled`: reconcile the History graph inside the ticks.
    pub history_enabled: bool,
    /// `historyIntervalMs`.
    pub history_interval: Duration,
    /// Run the Cursor / Amp self-syncs (the app; off in examples/tests).
    pub self_sync: bool,
    /// Keep the pricing catalogs fresh in the background.
    pub pricing_refresh: bool,
    /// Where the client-health probes resolve; `None` skips them.
    pub health_env: Option<crate::client_health::HealthEnv>,
    /// `dailyHistoryArchiveEnabled` (upstream: `sessionUsageArchiveEnabled
    /// !== false`): `rs-daily-history-calendars.json`. Set by
    /// [`RuntimeConfig::with_anchor_dir`]; `None` disables it.
    pub daily_archive: Option<crate::daily_archive::DailyHistoryArchive>,
    /// Where each tick leaves the past days' sessions for daily fixed-range
    /// publication (`summary.dailySessionPeriods`, minus Today).
    pub daily_sessions: DailySessionsSlot,
}

/// `dailySessionPeriods` without Today: every past day of the daily
/// publication window, for the local day `today_key`.
#[derive(Debug, Clone)]
pub struct DailySessions {
    pub today_key: String,
    pub days: Arc<BTreeMap<String, Period>>,
}

/// The latest [`DailySessions`], shared with the app.
pub type DailySessionsSlot = Arc<std::sync::Mutex<Option<DailySessions>>>;

/// `summary.dailySessionPeriods` (`collector.js:1787–1808`): only when every
/// past day of the window was scanned and All Time reaches back to it.
fn daily_sessions_for(
    days: Option<&BTreeMap<String, Period>>,
    today_key: &str,
    all_time_since: &str,
) -> Option<DailySessions> {
    let days = days?;
    let past = tm_core::ranges::native_range_past_days(today_key);
    let mut keys = past.clone();
    keys.push(tm_core::history::day_key_add_days(today_key, -(past.len() as i64 + 1)));
    let oldest = keys.last()?;
    if !keys.iter().all(|k| days.contains_key(k)) || all_time_since > oldest.as_str() {
        return None;
    }
    let days = keys.iter().filter_map(|k| days.get(k).map(|p| (k.clone(), p.clone()))).collect();
    Some(DailySessions { today_key: today_key.to_string(), days: Arc::new(days) })
}

impl RuntimeConfig {
    /// `collectionSchedule(settings)` with upstream's watch timings.
    pub fn new(options: CollectOptions, mode: &str, collection_interval_ms: u64) -> Self {
        let mode = CollectionMode::parse(mode);
        let interval = if mode == CollectionMode::Smart {
            SMART_INTERVAL
        } else {
            Duration::from_millis(collection_interval_ms.max(1000))
        };
        Self {
            options,
            mode,
            interval,
            watch_debounce: WATCH_DEBOUNCE,
            watch_max_wait: WATCH_MAX_WAIT,
            anchor_path: None,
            extra_fingerprint: String::new(),
            force_full_scan: false,
            watch_use_polling: false,
            source_env: SourceEnv::current(),
            history_enabled: false,
            history_interval: Duration::from_millis(crate::graph::DEFAULT_HISTORY_INTERVAL_MS),
            self_sync: false,
            pricing_refresh: false,
            health_env: crate::client_health::HealthEnv::current(),
            daily_archive: None,
            daily_sessions: DailySessionsSlot::default(),
        }
    }

    pub fn with_anchor_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.daily_archive = dir.as_deref().map(crate::daily_archive::DailyHistoryArchive::in_data_dir);
        self.anchor_path = dir.map(|d| d.join(ANCHOR_FILE));
        self
    }

    /// `configFingerprint`: clients, window, projects, custom scan paths and
    /// pricing (binary + catalogs + custom pricing).
    fn fingerprint(&self, binary_revision: &str, pricing: &str) -> String {
        format!(
            "{}|{}|projects:{}|pricing:{}{}|{}",
            self.options.clients.join(","),
            self.options.all_time_since,
            if self.options.projects { "on" } else { "off" },
            binary_revision,
            pricing,
            self.extra_fingerprint,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickKind {
    /// Today, Month and All Time scanned; a new anchor.
    Full,
    /// Today scanned; Month and All Time derived from the anchor.
    Delta,
}

/// What a hook learns about the tick it runs in.
#[derive(Debug, Clone)]
pub struct TickInfo {
    pub kind: TickKind,
    pub reason: String,
    /// Clients scanned (empty: all tracked clients).
    pub targets: Vec<String>,
    pub day_key: String,
    pub calendar_key: String,
    /// An explicit full scan (forces self-sync upstream, #717).
    pub explicit_full: bool,
    /// When the tick's calendar was captured (the archive's clock).
    pub collected_at: DateTime<Local>,
    /// A full tick's past days (`nativeRangeDays`), for the session archive.
    pub native_days: Option<Arc<BTreeMap<String, Period>>>,
}

/// Plug-in points for the usage transform. Every method runs on a worker
/// or the control thread, never the UI thread, so blocking work is fine.
pub trait CollectorHook: Send + Sync {
    /// Before the tick's scans.
    fn before_scan(&self, _tick: &TickInfo) {}
    /// After the scans, before publication: may transform the published
    /// summary (WSL merge, project roots, session archive retention). The
    /// anchor keeps the untransformed scan.
    fn after_scan(&self, _tick: &TickInfo, _summary: &mut UsageSummary) {}
    /// The restored anchor's summary before the first scan: read-only
    /// projection (no capture).
    fn preview(&self, _summary: &mut UsageSummary) {}
    /// After every hook's `after_scan` or `preview`: what depends on the rows
    /// the others added.
    fn finish(&self, _summary: &mut UsageSummary) {}
    /// Extra watch roots (custom scan paths).
    fn watch_roots(&self, _roots: &mut WatchRoots) {}
    /// The normalized custom scan paths (`custom-scan-path` health checks).
    fn custom_scan_paths(&self) -> Option<Vec<(String, Vec<String>)>> {
        None
    }
    /// The last WSL observation (`wslStatus` for the health record).
    fn wsl_observation(&self) -> Option<crate::client_health::WslObservation> {
        None
    }
}

#[derive(Debug, Clone)]
pub struct TickReport {
    pub kind: TickKind,
    pub reason: String,
    pub summary: UsageSummary,
    /// The instant the tick's calendar was captured (`updatedAt`).
    pub collected_at: DateTime<Local>,
    pub duration: Duration,
    /// Clients scanned (empty: all).
    pub scanned: Vec<String>,
    /// `clientStatus`: `active` / `waiting` / `missing` per tracked client.
    pub client_status: BTreeMap<String, &'static str>,
    /// `clientHealth` (upstream wire shape; uploaded with the device record).
    pub client_health: Option<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchStatus {
    Native {
        dirs: usize,
    },
    Polling {
        dirs: usize,
    },
    /// No watchable directories; the interval loop covers everything.
    NoSources,
    /// Watching refused or failed; collecting on the interval instead.
    IntervalFallback(String),
    Disabled,
}

#[derive(Debug, Clone)]
pub enum CollectorEvent {
    /// The restored anchor's periods, shown before the first scan (cold start).
    Preview {
        summary: UsageSummary,
        full_scan_at: Option<DateTime<Local>>,
    },
    Tick(TickReport),
    /// A History graph: `full` is a reconciliation, otherwise Today's bucket
    /// refreshed over the baseline.
    History {
        history: History,
        full: bool,
    },
    Error {
        reason: String,
        message: String,
    },
    Watch(WatchStatus),
}

enum Command {
    Watch(WatchSignal),
    TickDone(u64, Box<TickOutcome>),
    HistoryDone(u64, Box<HistoryOutcome>),
    Refresh {
        full: bool,
    },
    /// A client's own source reported new usage (the Codex Dots observer's
    /// `onChange`): a Today tick targeted at it.
    ClientChanged(String),
    /// `refreshClient(clientId, { forceSync })` (`collector.js:4016–4038`).
    RefreshClient {
        client: String,
        force_sync: bool,
    },
    PricingChanged,
    AmpDone(u64, Option<AmpSyncResult>),
    Stop,
}

struct TickOutcome {
    kind: TickKind,
    reason: String,
    watch_tick: bool,
    /// A History run follows on the same worker (the tick stays in flight).
    history_follows: bool,
    amp_snapshot: Option<crate::selfsync::AmpCacheState>,
    /// The source events this tick consumed and the self-syncs that failed
    /// (`onSelfSyncFailed` → `sourceSyncQueue.restore`).
    consumed_sync: SyncSelection,
    failed_syncs: Vec<SelfSyncKind>,
    result: anyhow::Result<TickSuccess>,
}

struct TickSuccess {
    report: TickReport,
    /// New anchor (full ticks).
    anchor: Option<Arc<Anchor>>,
    partitions: Partitions,
}

/// What a tick's History run should do (`includeHistory` /
/// `refreshTodayHistory`).
#[derive(Clone)]
enum HistoryPlan {
    Full,
    Today(Arc<HistoryBaseline>),
}

/// The last full graph (`historyBaseline`): Today-only runs replace its
/// Today bucket until the next reconciliation.
struct HistoryBaseline {
    graph: Graph,
    day_key: String,
    reconciled_at_ms: i64,
}

struct HistoryOutcome {
    full: bool,
    day_key: String,
    result: anyhow::Result<(Graph, History)>,
}

/// A queued request, coalesced while a tick is in flight (`runTick`'s
/// pending flags): it stays a full scan unless every folded request asked
/// for Today only, and its client scope only widens.
#[derive(Debug, Clone)]
struct TickRequest {
    reason: String,
    today_only: bool,
    /// `None` = all clients.
    targets: Option<Vec<String>>,
    explicit_full: bool,
    from_interval: bool,
    force_history: bool,
    /// Self-synced clients that saw a source event (`sourceSelfSync`).
    source_sync: SyncSelection,
    /// `forceSelfSync`: syncs to run regardless of the throttle (a full
    /// scan forces all of them).
    force_sync: SyncSelection,
}

impl TickRequest {
    fn new(reason: &str, today_only: bool, targets: Option<Vec<String>>) -> Self {
        Self {
            reason: reason.into(),
            today_only,
            targets,
            explicit_full: false,
            from_interval: false,
            force_history: false,
            source_sync: SyncSelection::None,
            force_sync: SyncSelection::None,
        }
    }

    fn merge(&mut self, other: TickRequest) {
        self.today_only &= other.today_only;
        self.explicit_full |= other.explicit_full;
        self.from_interval |= other.from_interval;
        self.force_history |= other.force_history;
        self.source_sync = self.source_sync.merge(&other.source_sync);
        // `pendingForceSelfSync = mergeSelfSyncSelection(...)`
        self.force_sync = self.force_sync.merge(&other.force_sync);
        self.targets = match (self.targets.take(), other.targets) {
            (Some(mut a), Some(b)) if !a.is_empty() && !b.is_empty() => {
                a.extend(b);
                a.sort();
                a.dedup();
                Some(a)
            }
            _ => None,
        };
        self.reason = "coalesced".into();
    }
}

/// Owner's handle. Dropping it stops the runtime.
pub struct CollectorHandle {
    commands: Sender<Command>,
    events: async_channel::Receiver<CollectorEvent>,
    thread: Option<JoinHandle<()>>,
    daily_sessions: DailySessionsSlot,
}

impl CollectorHandle {
    /// Start collecting. A `predecessor` is stopped first and its thread
    /// joined (so its final anchor write lands) before this one restores the
    /// anchor — the replacement barrier of a settings restart.
    pub fn start(
        tokscale: Arc<Tokscale>,
        config: RuntimeConfig,
        hooks: Vec<Arc<dyn CollectorHook>>,
        predecessor: Option<CollectorHandle>,
    ) -> Self {
        let (commands, rx) = channel();
        let (event_tx, events) = async_channel::unbounded();
        let predecessor = predecessor.and_then(|mut p| {
            p.stop();
            p.thread.take()
        });
        let control_tx = commands.clone();
        let daily_sessions = config.daily_sessions.clone();
        let thread = std::thread::Builder::new()
            .name("tm-collector".into())
            .spawn(move || {
                if let Some(previous) = predecessor {
                    let _ = previous.join();
                }
                Control::new(tokscale, config, hooks, control_tx, event_tx).run(rx);
            })
            .expect("spawn collector");
        Self { commands, events, thread: Some(thread), daily_sessions }
    }

    /// The past days' sessions of the latest tick (`dailySessionPeriods`
    /// minus Today), when daily session sync is on and complete.
    pub fn daily_sessions(&self) -> Option<DailySessions> {
        self.daily_sessions.lock().ok()?.clone()
    }

    pub fn events(&self) -> async_channel::Receiver<CollectorEvent> {
        self.events.clone()
    }

    /// Manual refresh: `full` rescans every window, reconciles History and
    /// forces the self-syncs (Settings → Full scan); otherwise a Today tick
    /// reusing a valid anchor (App/tray refresh).
    pub fn refresh(&self, full: bool) {
        let _ = self.commands.send(Command::Refresh { full });
    }

    /// A callback asking for a Today tick targeted at `client`
    /// (`intervalActivity.record([client])` + `scheduleTick`).
    pub fn client_waker(&self, client: &str) -> Box<dyn Fn() + Send + Sync> {
        let tx = std::sync::Mutex::new(self.commands.clone());
        let client = client.to_string();
        Box::new(move || {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Command::ClientChanged(client.clone()));
        })
    }

    /// `refreshClient(clientId, { forceSync })`: a Today tick targeted at a
    /// tracked client; `force_sync` forces its self-sync (Settings → re-scan,
    /// `rescanClient` → `refreshUsageClient(client, { forceSync: true })`,
    /// `main.js:8360`, `collector.js:4016`). Untracked clients are ignored.
    pub fn refresh_client(&self, client: &str, force_sync: bool) {
        let client = client.trim().to_lowercase();
        if client.is_empty() {
            return;
        }
        let _ = self.commands.send(Command::RefreshClient { client, force_sync });
    }

    pub fn stop(&self) {
        let _ = self.commands.send(Command::Stop);
    }

    /// Stop and wait for the final anchor write.
    pub fn stop_and_join(mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for CollectorHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

fn binary_revision(tokscale: &Tokscale) -> String {
    let path = tokscale.path();
    match std::fs::metadata(path) {
        Ok(meta) => {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            format!("{}:{}:{}", path.display(), meta.len(), mtime)
        }
        Err(_) => format!("{}:missing", path.display()),
    }
}

fn now_ms() -> i64 {
    Local::now().timestamp_millis()
}

fn log_enabled() -> bool {
    std::env::var_os("TOKEN_MONITOR_COLLECTOR_LOG").is_some()
}

/// Graph rows of `day` from a fresh Today-only run over the baseline
/// (`withLocalHistory`'s baseline branch).
fn merge_today_graph(baseline: &Graph, fresh: Graph, day: &str) -> Graph {
    let mut contributions: Vec<_> = baseline.contributions.iter().filter(|d| d.date != day).cloned().collect();
    contributions.extend(fresh.contributions.into_iter().filter(|d| d.date == day));
    contributions.sort_by(|a, b| a.date.cmp(&b.date));
    Graph { contributions, time_metrics: baseline.time_metrics }
}

struct Control {
    tokscale: Arc<Tokscale>,
    config: RuntimeConfig,
    hooks: Arc<Vec<Arc<dyn CollectorHook>>>,
    commands: Sender<Command>,
    events: async_channel::Sender<CollectorEvent>,
    writer: Option<AnchorWriter>,
    binary_revision: String,
    pricing_revision: String,
    cancel: CancelToken,
    pricing_refresher: Option<PricingCatalogRefresher>,

    anchor: Option<Arc<Anchor>>,
    partitions: Option<Arc<Partitions>>,
    /// Wall-clock ms of the last full scan; 0 = none trusted.
    last_full_scan_at: i64,
    deferred_anchor_write: bool,
    initial_complete: bool,

    generation: u64,
    in_flight: Option<TickRequest>,
    pending: Option<TickRequest>,
    /// Smart claimed this activity for the in-flight tick.
    claimed_activity: bool,

    debounce: Debounce,
    live_batch: WatchBatch,
    interval_activity: WatchBatch,
    next_interval: Option<Instant>,

    roots: WatchRoots,
    watcher: Option<WatchHost>,
    polling_sticky: bool,
    interval_fallback: bool,
    last_watch_status: Option<WatchStatus>,

    history_baseline: Option<Arc<HistoryBaseline>>,
    /// Last full / Today-only History run (wall ms).
    last_history_at: i64,
    last_today_history_at: i64,
    history_failed: bool,
    force_history: bool,

    amp: Option<Arc<AmpImporter>>,
    amp_in_flight: bool,
    /// `lastActivityDays`: newest usage day per client, merged forward from
    /// History runs and Today's period.
    activity_days: Arc<std::sync::Mutex<BTreeMap<String, String>>>,
    /// `sourceSyncQueue`: self-synced clients with a source event not yet
    /// paid for by a sync, and its single catch-up timer.
    source_queue: SourceSyncQueue<'static>,
    catch_up_at: Option<Instant>,
    /// `liveDailyHistoryDays`: the in-memory live-day maximum.
    live_days: Arc<std::sync::Mutex<serde_json::Map<String, serde_json::Value>>>,
}

impl Control {
    fn new(
        tokscale: Arc<Tokscale>,
        config: RuntimeConfig,
        hooks: Vec<Arc<dyn CollectorHook>>,
        commands: Sender<Command>,
        events: async_channel::Sender<CollectorEvent>,
    ) -> Self {
        let debounce = Debounce::new(config.watch_debounce, config.watch_max_wait);
        let writer = config.anchor_path.clone().map(AnchorWriter::new);
        let binary_revision = binary_revision(&tokscale);
        let pricing_revision = pricing_revision(&tokscale);
        let amp = (config.self_sync && config.options.clients.iter().any(|c| c == "amp"))
            .then(|| Arc::new(AmpImporter::new()));
        Self {
            hooks: Arc::new(hooks),
            commands,
            events,
            writer,
            binary_revision,
            pricing_revision,
            cancel: CancelToken::new(),
            pricing_refresher: None,
            anchor: None,
            partitions: None,
            last_full_scan_at: 0,
            deferred_anchor_write: false,
            initial_complete: false,
            generation: 0,
            in_flight: None,
            pending: None,
            claimed_activity: false,
            debounce,
            live_batch: WatchBatch::default(),
            interval_activity: WatchBatch::default(),
            next_interval: None,
            roots: WatchRoots::default(),
            watcher: None,
            polling_sticky: config.watch_use_polling,
            interval_fallback: false,
            last_watch_status: None,
            history_baseline: None,
            last_history_at: 0,
            last_today_history_at: 0,
            history_failed: false,
            force_history: false,
            amp,
            amp_in_flight: false,
            activity_days: Arc::default(),
            live_days: Arc::default(),
            source_queue: SourceSyncQueue::new(SelfSyncThrottle::global()),
            catch_up_at: None,
            config,
            tokscale,
        }
    }

    fn emit(&mut self, event: CollectorEvent) {
        if let CollectorEvent::Watch(status) = &event {
            if self.last_watch_status.as_ref() == Some(status) {
                return;
            }
            self.last_watch_status = Some(status.clone());
        }
        let _ = self.events.try_send(event);
    }

    fn fingerprint(&self) -> String {
        self.config.fingerprint(&self.binary_revision, &self.pricing_revision)
    }

    fn run(mut self, rx: Receiver<Command>) {
        self.restore_anchor();
        self.setup_watchers();
        if self.config.pricing_refresh {
            let tx = self.commands.clone();
            self.pricing_refresher = Some(PricingCatalogRefresher::start(
                self.tokscale.clone(),
                move || {
                    let _ = tx.send(Command::PricingChanged);
                },
                |error| {
                    if log_enabled() {
                        eprintln!("[collector] pricing refresh failed: {error:#}");
                    }
                },
            ));
        }
        self.interval_loop();
        loop {
            let wake = [self.debounce.due(), self.next_interval, self.catch_up_at].into_iter().flatten().min();
            let command = match wake {
                Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => break,
                },
                None => match rx.recv() {
                    Ok(command) => Some(command),
                    Err(_) => break,
                },
            };
            match command {
                Some(Command::Stop) => break,
                Some(Command::Watch(signal)) => self.handle_watch(signal),
                Some(Command::TickDone(generation, outcome)) if generation == self.generation => {
                    self.finish_tick(*outcome)
                }
                Some(Command::HistoryDone(generation, outcome)) if generation == self.generation => {
                    self.finish_history(*outcome)
                }
                Some(Command::TickDone(..) | Command::HistoryDone(..)) => {}
                Some(Command::Refresh { full }) => {
                    let mut request = TickRequest::new(if full { "full-scan" } else { "refresh" }, !full, None);
                    request.explicit_full = full;
                    request.force_history = full;
                    self.request(request);
                }
                Some(Command::ClientChanged(client)) => {
                    let targets = vec![client.clone()];
                    // `intervalActivity.record` (Smart) / `scheduleTick` (Live).
                    match self.config.mode {
                        CollectionMode::Smart => self.interval_activity.record(&targets),
                        CollectionMode::Live => {
                            self.live_batch.record(&targets);
                            self.debounce.on_event(Instant::now(), self.in_flight.is_some());
                        }
                        CollectionMode::Interval => {}
                    }
                }
                Some(Command::RefreshClient { client, force_sync })
                    if self.config.options.clients.iter().any(|c| c.eq_ignore_ascii_case(&client)) =>
                {
                    // `runTick('client:<id>', { todayOnly, targetClients,
                    // forceSelfSync })`: only self-synced clients have a sync
                    // to force (`collector.js:4031–4037`).
                    let mut request = TickRequest::new(&format!("client:{client}"), true, Some(vec![client.clone()]));
                    if force_sync
                        && crate::sources::SELF_SYNCED_CLIENTS.contains(&client.as_str())
                        && let Some(kind) = SelfSyncKind::from_id(&client)
                    {
                        request.force_sync = SyncSelection::Kinds(vec![kind]);
                    }
                    self.request(request);
                }
                // `Unsupported targeted usage client`: not tracked.
                Some(Command::RefreshClient { .. }) => {}
                Some(Command::PricingChanged) => {
                    let mut request = TickRequest::new("pricing-change", false, None);
                    request.force_history = true;
                    self.request(request);
                }
                Some(Command::AmpDone(generation, result)) if generation == self.generation => self.finish_amp(result),
                Some(Command::AmpDone(..)) => {}
                None => self.fire_timers(),
            }
        }
        self.stop();
    }

    /// `stop()`: flush a deferred anchor write and close the watcher. A tick
    /// still running finishes on its own thread; its result is discarded and
    /// its side subprocesses are cancelled.
    fn stop(&mut self) {
        self.generation += 1;
        self.source_queue.stop();
        self.catch_up_at = None;
        self.cancel.cancel();
        self.watcher = None;
        if let Some(mut refresher) = self.pricing_refresher.take() {
            refresher.stop();
        }
        if self.deferred_anchor_write {
            self.queue_anchor_write();
        }
        if let Some(writer) = &self.writer {
            writer.close();
        }
    }

    fn compose_ranges(&self, summary: &mut UsageSummary, past: Option<&NativePastRanges>, day_key: &str) {
        summary.ranges.clear();
        summary.range_windows.clear();
        let options = &self.config.options;
        if !options.native_ranges {
            return;
        }
        if let Some(past) = past.filter(|p| p.matches(day_key, options.week_starts_on))
            && let Some((ranges, windows)) = compose_native_ranges(past, &summary.today, &options.all_time_since)
        {
            summary.ranges = ranges;
            summary.range_windows = windows;
        }
    }

    fn restore_anchor(&mut self) {
        let Some(path) = &self.config.anchor_path else { return };
        let Some(saved) = read_anchor(path) else { return };
        let cal = TickCalendar::capture(self.tokscale.bucket_time_zone());
        let current_zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        let cal = TickCalendar { calendar_key: crate::anchor::calendar_key(&current_zone, Local::now()), ..cal };
        match anchor_trust(&saved, &cal.day_key, &cal.calendar_key, &self.fingerprint(), now_ms()) {
            Trust::Rejected => {}
            Trust::Trusted { captured_at_ms } => {
                if !self.config.force_full_scan {
                    self.last_full_scan_at = captured_at_ms.unwrap_or(0);
                }
                let full_scan_at =
                    DateTime::from_timestamp_millis(saved.full_scan_at_ms).map(|d| d.with_timezone(&Local));
                let mut summary = saved.summary();
                self.compose_ranges(&mut summary, saved.native_past.as_ref(), &cal.day_key);
                for hook in self.hooks.iter() {
                    hook.preview(&mut summary);
                }
                for hook in self.hooks.iter() {
                    hook.finish(&mut summary);
                }
                self.emit(CollectorEvent::Preview { summary, full_scan_at });
                // `archivedHistory`: the archive alone until the first graph.
                if self.config.history_enabled
                    && let Some(archive) = &self.config.daily_archive
                    && let Some(history) = archive.archived_history(self.tokscale.bucket_time_zone(), &cal.day_key)
                {
                    self.emit(CollectorEvent::History { history, full: false });
                }
                // Partitions are rebuilt by the first all-client Today tick.
                self.anchor = Some(Arc::new(saved));
                self.partitions = None;
            }
        }
    }

    fn queue_anchor_write(&mut self) {
        self.deferred_anchor_write = false;
        if let (Some(writer), Some(anchor)) = (&self.writer, &self.anchor) {
            writer.queue(anchor);
        }
    }

    // ---- watching ----

    fn setup_watchers(&mut self) {
        if self.config.mode == CollectionMode::Interval {
            self.emit(CollectorEvent::Watch(WatchStatus::Disabled));
            return;
        }
        if self.interval_fallback {
            return;
        }
        let Some(env) = &self.config.source_env else {
            self.emit(CollectorEvent::Watch(WatchStatus::NoSources));
            return;
        };
        let mut roots = WatchRoots::for_clients(&self.config.options.clients, env);
        for root in self_sync_roots(&self.config.options.clients, env) {
            roots.add_root(&root.client, root.dir, root.policy);
        }
        for hook in self.hooks.iter() {
            hook.watch_roots(&mut roots);
        }
        if self.watcher.is_some() && roots.key() == self.roots.key() {
            return;
        }
        self.watcher = None;
        self.roots = roots;
        let dirs = self.roots.watch_dirs();
        if dirs.is_empty() {
            self.emit(CollectorEvent::Watch(WatchStatus::NoSources));
            return;
        }
        let tx = self.commands.clone();
        let sink = move |signal: WatchSignal| {
            let _ = tx.send(Command::Watch(signal));
        };
        match open_watch(&dirs, self.polling_sticky, WATCH_POLLING_ENTRY_LIMIT, sink) {
            Ok(host) => {
                let status = match host.backend {
                    WatchBackend::Native => WatchStatus::Native { dirs: dirs.len() },
                    WatchBackend::Polling => {
                        self.polling_sticky = true;
                        WatchStatus::Polling { dirs: dirs.len() }
                    }
                };
                self.watcher = Some(host);
                self.emit(CollectorEvent::Watch(status));
            }
            Err(refusal) => self.enter_interval_fallback(refusal),
        }
    }

    /// `enterIntervalFallback`: no watcher from now on; Smart stops waiting
    /// for activity that can never arrive.
    fn enter_interval_fallback(&mut self, refusal: WatchRefusal) {
        self.interval_fallback = true;
        self.watcher = None;
        let detail = match refusal {
            WatchRefusal::PollingLimit => "watch-polling-limit".to_string(),
            WatchRefusal::PollingUnavailable => "watch-polling-unavailable".to_string(),
            WatchRefusal::Failed(message) => message,
        };
        self.emit(CollectorEvent::Watch(WatchStatus::IntervalFallback(detail)));
    }

    fn handle_watch(&mut self, signal: WatchSignal) {
        match signal {
            WatchSignal::Error { message, descriptors_exhausted } => {
                if descriptors_exhausted && !self.polling_sticky {
                    // `handleWatchError`: sticky polling, rebuilt next turn.
                    self.polling_sticky = true;
                    self.watcher = None;
                    self.roots = WatchRoots::default();
                    self.setup_watchers();
                } else {
                    self.emit(CollectorEvent::Error { reason: "watch".into(), message });
                }
            }
            WatchSignal::Paths { paths, removed } => {
                let mut clients: Vec<String> = Vec::new();
                let mut unattributed = false;
                let mut relevant = false;
                for path in &paths {
                    if self.roots.is_self_sqlite_sidecar(path, removed) {
                        continue;
                    }
                    let matched = self.roots.clients_for_path(path);
                    if matched.is_empty() {
                        // Inside a watched root but every policy rejected it:
                        // drop, don't widen to an all-client scan.
                        if self.roots.clients_containing(path).is_empty() {
                            unattributed = true;
                            relevant = true;
                        }
                        continue;
                    }
                    relevant = true;
                    for client in matched {
                        // A raw source event: that client's synced cache is
                        // stale (`sourceSyncQueue.record`).
                        if let Some(kind) = SelfSyncKind::from_id(&client)
                            && kind != SelfSyncKind::Amp
                        {
                            self.source_queue.record(kind);
                        }
                        if !clients.contains(&client) {
                            clients.push(client);
                        }
                    }
                }
                if !relevant {
                    return;
                }
                if unattributed {
                    clients.clear();
                }
                match self.config.mode {
                    CollectionMode::Smart => self.interval_activity.record(&clients),
                    CollectionMode::Live => {
                        self.live_batch.record(&clients);
                        self.debounce.on_event(Instant::now(), self.in_flight.is_some());
                    }
                    CollectionMode::Interval => {}
                }
            }
        }
    }

    // ---- scheduling ----

    /// Self-synced clients among a watch batch's targets (`sourceSelfSync`).
    #[cfg(test)]
    fn source_sync_for(targets: &[String]) -> SyncSelection {
        let kinds: Vec<SelfSyncKind> = targets.iter().filter_map(|c| SelfSyncKind::from_id(c)).collect();
        if kinds.is_empty() { SyncSelection::None } else { SyncSelection::Kinds(kinds) }
    }

    /// `sourceSyncQueue.takeDue(targetClients)`: the pending source events
    /// whose floor elapsed; the rest arm the catch-up.
    fn take_due_sources(&mut self, targets: &[String]) -> SyncSelection {
        let kinds: Vec<SelfSyncKind> = targets.iter().filter_map(|c| SelfSyncKind::from_id(c)).collect();
        if !targets.is_empty() && kinds.is_empty() {
            self.rearm_catch_up();
            return SyncSelection::None;
        }
        let due = self.source_queue.take_due(&kinds);
        self.rearm_catch_up();
        match due {
            Some(kinds) => SyncSelection::Kinds(kinds),
            None => SyncSelection::None,
        }
    }

    /// `rearm()`: the catch-up fires at the earliest pending deadline.
    fn rearm_catch_up(&mut self) {
        self.catch_up_at = self.source_queue.catch_up_delay().map(|d| Instant::now() + d);
    }

    /// The catch-up timer: busy → retry shortly; otherwise a targeted Today
    /// tick that syncs the due clients and rescans them (`source-sync`).
    fn fire_catch_up(&mut self) {
        self.catch_up_at = None;
        if self.in_flight.is_some() {
            self.catch_up_at = Some(Instant::now() + CATCH_UP_BUSY_RETRY);
            return;
        }
        let due = self.source_queue.take_due(&[]);
        self.rearm_catch_up();
        if let Some(kinds) = due {
            let targets: Vec<String> = kinds.iter().map(|k| k.id().to_string()).collect();
            let mut request = TickRequest::new("source-sync", true, Some(targets));
            request.source_sync = SyncSelection::Kinds(kinds);
            self.request(request);
        }
    }

    fn fire_timers(&mut self) {
        let now = Instant::now();
        if self.debounce.due().is_some_and(|due| due <= now) && self.debounce.on_timer(now, self.in_flight.is_some()) {
            let targets = self.live_batch.targets(&[]);
            self.live_batch.claim(&[]);
            let mut request = TickRequest::new("watch", true, Some(targets.clone()));
            request.source_sync = self.take_due_sources(&targets);
            self.request(request);
        }
        if self.catch_up_at.is_some_and(|at| at <= now) {
            self.fire_catch_up();
        }
        if self.next_interval.is_some_and(|at| at <= now) {
            self.next_interval = None;
            self.interval_loop();
        }
    }

    fn full_scan_due(&self) -> bool {
        let zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        let calendar_changed =
            self.anchor.as_ref().is_some_and(|a| a.calendar_key != crate::anchor::calendar_key(&zone, Local::now()));
        calendar_changed
            || self.last_full_scan_at == 0
            || now_ms() - self.last_full_scan_at >= FULL_SCAN_INTERVAL.as_millis() as i64
    }

    /// `loop()`: the interval tick — a Today tick against a valid anchor, a
    /// full scan when one is due; Smart skips it without pending activity.
    /// Amp's import starts here on its own, independent of local activity.
    fn interval_loop(&mut self) {
        self.start_amp_import();
        let amp_changed = !self.amp_in_flight && self.amp.as_ref().is_some_and(|a| a.history_changed());
        let full_due = self.full_scan_due() || self.config.force_full_scan || (self.initial_complete && amp_changed);
        let smart_gated = self.config.mode == CollectionMode::Smart && !self.interval_fallback;
        if smart_gated && self.initial_complete && !full_due && !self.interval_activity.has_activity() {
            self.next_interval = Some(Instant::now() + self.config.interval);
            return;
        }
        let today_key = crate::anchor::local_day_key(Local::now());
        let anchor_today = !full_due && self.anchor.as_ref().is_some_and(|a| a.date_key == today_key);
        let targets = if smart_gated { self.interval_activity.targets(&[]) } else { Vec::new() };
        let explicit_full = std::mem::take(&mut self.config.force_full_scan);
        let mut request =
            TickRequest::new(if explicit_full { "full-scan" } else { "interval" }, anchor_today, Some(targets));
        request.explicit_full = explicit_full;
        request.force_history = explicit_full || amp_changed;
        request.from_interval = true;
        self.request(request);
    }

    fn request(&mut self, request: TickRequest) {
        if self.in_flight.is_some() {
            match &mut self.pending {
                Some(pending) => pending.merge(request),
                None => self.pending = Some(request),
            }
            return;
        }
        self.start_tick(request);
    }

    // ---- Amp ----

    /// `startAmpImport` from the loop: one import at a time on its own thread.
    fn start_amp_import(&mut self) {
        let Some(amp) = self.amp.clone() else { return };
        if self.amp_in_flight {
            return;
        }
        self.amp_in_flight = true;
        let tokscale = self.tokscale.clone();
        let cancel = self.cancel.clone();
        let tx = self.commands.clone();
        let generation = self.generation;
        let spawned = std::thread::Builder::new().name("tm-amp-sync".into()).spawn(move || {
            let throttle = SelfSyncThrottle::global();
            let result =
                amp.run(&tokscale, throttle, &SyncSelection::None, &SyncSelection::None, &cancel).and_then(Result::ok);
            let _ = tx.send(Command::AmpDone(generation, result.flatten()));
        });
        if spawned.is_err() {
            self.amp_in_flight = false;
        }
    }

    /// The loop's follow-up: threads written → full usage + History scan;
    /// otherwise a Today tick targeted at Amp publishes its sync health.
    fn finish_amp(&mut self, result: Option<AmpSyncResult>) {
        self.amp_in_flight = false;
        let Some(amp) = self.amp.clone() else { return };
        if log_enabled() {
            eprintln!("[collector] amp sync: {:?}", result.as_ref().map(|r| r.changed));
        }
        match amp.follow_up(result.as_ref()) {
            AmpFollowUp::FullScan => {
                let mut request = TickRequest::new("source-sync", false, None);
                request.force_history = true;
                self.request(request);
            }
            AmpFollowUp::TargetedToday => {
                self.request(TickRequest::new("client:amp", true, Some(vec!["amp".into()])));
            }
            AmpFollowUp::Nothing => {}
        }
    }

    // ---- ticks ----

    /// `includeHistory` / `refreshTodayHistory` for a tick starting now.
    fn plan_history(&mut self, request: &TickRequest, day_key: &str, pricing_changed: bool) -> Option<HistoryPlan> {
        if !self.config.history_enabled {
            return None;
        }
        let now = now_ms();
        let rolled_over = self.history_baseline.as_ref().is_some_and(|b| b.day_key != day_key);
        let force =
            request.force_history || request.explicit_full || self.force_history || pricing_changed || rolled_over;
        if force {
            self.history_baseline = None;
        }
        let needs_reconcile = self.history_baseline.as_ref().is_none_or(|b| {
            self.history_failed || now - b.reconciled_at_ms >= FULL_HISTORY_INTERVAL.as_millis() as i64
        });
        let interval = self.config.history_interval.as_millis() as i64;
        if force || (needs_reconcile && now - self.last_history_at >= interval) {
            self.force_history = false;
            self.last_history_at = now;
            return Some(HistoryPlan::Full);
        }
        let baseline = self.history_baseline.clone()?;
        if now - self.last_today_history_at >= interval || request.reason == "refresh" {
            self.last_today_history_at = now;
            return Some(HistoryPlan::Today(baseline));
        }
        None
    }

    fn start_tick(&mut self, request: TickRequest) {
        // Pricing / binary changes and calendar changes drop the anchor.
        let revision = binary_revision(&self.tokscale);
        let pricing = pricing_revision(&self.tokscale);
        let pricing_changed = pricing != self.pricing_revision;
        if revision != self.binary_revision || pricing_changed {
            self.binary_revision = revision;
            self.pricing_revision = pricing;
            self.anchor = None;
            self.partitions = None;
            self.last_full_scan_at = 0;
            self.deferred_anchor_write = false;
        }
        let zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        if zone != self.tokscale.bucket_time_zone() {
            // The scanner's `--bucket-timezone` is fixed per instance.
            let fresh = Tokscale::new(self.tokscale.path().to_path_buf());
            fresh.set_extra_env(self.tokscale.extra_env());
            self.tokscale = Arc::new(fresh);
        }
        let cal = TickCalendar::capture(self.tokscale.bucket_time_zone());
        if self.anchor.as_ref().is_some_and(|a| a.calendar_key != cal.calendar_key) {
            self.anchor = None;
            self.partitions = None;
            self.last_full_scan_at = 0;
            self.deferred_anchor_write = false;
        }
        // An anchor without past ranges for this calendar (another week
        // start, or saved by a collector without ranges) cannot compose them:
        // rescan once rather than serve History-derived ranges all day.
        let options = &self.config.options;
        let ranges_stale = |a: &Anchor| {
            options.native_ranges
                && self.tokscale.windows_supported()
                && (a.native_past.as_ref().is_none_or(|p| !p.matches(&cal.day_key, options.week_starts_on))
                    // `needsDailyRescan`: a saved range has no daily days.
                    || (options.daily_session_sync && a.daily_past.is_none()))
        };
        let anchored = request.today_only
            && !request.explicit_full
            && self.anchor.as_ref().is_some_and(|a| a.date_key == cal.day_key && !ranges_stale(a));
        let requested = request.targets.clone().unwrap_or_default();
        let targets =
            if anchored && can_target(self.partitions.as_deref(), &requested) { requested } else { Vec::new() };
        if self.config.mode == CollectionMode::Smart {
            self.claimed_activity = self.interval_activity.claim(&targets);
        }
        let kind = if anchored { TickKind::Delta } else { TickKind::Full };
        let history = self.plan_history(&request, &cal.day_key, pricing_changed);
        let mut info = TickInfo {
            kind,
            reason: request.reason.clone(),
            targets: targets.clone(),
            day_key: cal.day_key.clone(),
            calendar_key: cal.calendar_key.clone(),
            explicit_full: request.explicit_full,
            collected_at: Local::now(),
            native_days: None,
        };
        let watch_tick = request.reason == "watch";
        let generation = self.generation;
        let tx = self.commands.clone();
        let tokscale = self.tokscale.clone();
        let options = self.config.options.clone();
        let anchor = if anchored { self.anchor.clone() } else { None };
        let partitions = self.partitions.clone();
        let hooks = self.hooks.clone();
        let fingerprint = self.fingerprint();
        let self_sync = self.config.self_sync;
        let cancel = self.cancel.clone();
        let amp = self.amp.clone();
        let amp_snapshot =
            (kind == TickKind::Full && !self.amp_in_flight).then(|| self.amp.as_ref().map(|a| a.snapshot())).flatten();
        let force_sync = if request.explicit_full { SyncSelection::All } else { request.force_sync.clone() };
        // A forced sync satisfies the source events already waiting on it.
        let acknowledged = self.source_queue.acknowledge(&force_sync);
        if !acknowledged.is_empty() {
            self.rearm_catch_up();
        }
        let source_sync = request.source_sync.clone();
        let consumed_sync = source_sync.merge(&if acknowledged.is_empty() {
            SyncSelection::None
        } else {
            SyncSelection::Kinds(acknowledged)
        });
        let native_ranges = options.native_ranges;
        let daily_session_sync = native_ranges && options.daily_session_sync;
        let daily_slot = self.config.daily_sessions.clone();
        let week_starts_on = options.week_starts_on;
        let all_time_since = options.all_time_since.clone();
        let health_env = self.config.health_env.clone();
        let daily_archive = self.config.daily_archive.clone().filter(|_| self.config.history_enabled);
        let live_days = self.live_days.clone();
        let history_planned = history.is_some();
        let anchored_today = anchored;
        let pricing = self.pricing_revision.clone();
        let reconcile_qoder = options.clients.iter().any(|c| c == "qoder")
            && self
                .config
                .source_env
                .as_ref()
                .is_some_and(|e| crate::daily_archive::qoder_migration_ledger_present(&e.home));
        let activity_days = self.activity_days.clone();
        self.in_flight = Some(request);
        let spawned = std::thread::Builder::new().name("tm-collector-tick".into()).spawn(move || {
            let started = Instant::now();
            let collected_at = info.collected_at;
            let failed_syncs = if self_sync {
                run_self_syncs(&tokscale, &options, &info, &force_sync, &source_sync, amp.as_deref(), &cancel)
            } else {
                Vec::new()
            };
            for hook in hooks.iter() {
                hook.before_scan(&info);
            }
            let result = (|| -> anyhow::Result<TickSuccess> {
                let (mut summary, new_anchor, partitions, scanned, past) = match &anchor {
                    Some(anchor) => {
                        let scan = delta_scan(&tokscale, &options, &cal, anchor, partitions.as_deref(), &info.targets)?;
                        (scan.summary, None, scan.partitions, scan.scanned, anchor.native_past.clone())
                    }
                    None => {
                        let scan = full_scan(&tokscale, &options, &cal)?;
                        let past =
                            scan.days.as_ref().map(|d| NativePastRanges::from_days(d, &cal.day_key, week_starts_on));
                        info.native_days = scan.days.clone().map(Arc::new);
                        let anchor = Anchor {
                            date_key: cal.day_key.clone(),
                            calendar_key: cal.calendar_key.clone(),
                            today: scan.summary.today.clone(),
                            month: scan.summary.month.clone(),
                            all_time: scan.summary.all_time.clone(),
                            config_fingerprint: fingerprint,
                            full_scan_at_ms: now_ms(),
                            native_past: past.clone(),
                            daily_past: scan.days.clone().filter(|_| daily_session_sync),
                        };
                        (scan.summary, Some(Arc::new(anchor)), scan.partitions, Vec::new(), past)
                    }
                };
                if daily_session_sync {
                    let days = new_anchor.as_ref().or(anchor.as_ref()).and_then(|a| a.daily_past.as_ref());
                    let daily = daily_sessions_for(days, &cal.day_key, &all_time_since);
                    *daily_slot.lock().unwrap_or_else(|e| e.into_inner()) = daily;
                }
                if native_ranges
                    && let Some(past) = past.as_ref().filter(|p| p.matches(&cal.day_key, week_starts_on))
                    && let Some((ranges, windows)) = compose_native_ranges(past, &summary.today, &all_time_since)
                {
                    summary.ranges = ranges;
                    summary.range_windows = windows;
                }
                for hook in hooks.iter() {
                    hook.after_scan(&info, &mut summary);
                }
                for hook in hooks.iter() {
                    hook.finish(&mut summary);
                }
                if let Some(archive) = &daily_archive {
                    // Watch ticks update the in-memory maximum; full,
                    // History and rollover ticks write it.
                    let write = info.kind == TickKind::Full || history_planned || !anchored_today;
                    let opts = crate::daily_archive::ArchiveOptions {
                        time_zone: Some(tokscale.bucket_time_zone().to_string()),
                        today_key: info.day_key.clone(),
                        pricing_revision: Some(pricing.clone()),
                        ..Default::default()
                    };
                    let known = live_days.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    match archive.retain_live(&summary.today, &known, &opts, write) {
                        Ok(days) => *live_days.lock().unwrap_or_else(|e| e.into_inner()) = days,
                        Err(error) if log_enabled() => {
                            eprintln!("[collector] daily live history archive failed: {error:#}")
                        }
                        Err(_) => {}
                    }
                }
                let (client_status, client_health) = health_env
                    .as_ref()
                    .map(|env| tick_health(env, &options, &hooks, &summary, &activity_days, &info))
                    .unwrap_or_default();
                Ok(TickSuccess {
                    report: TickReport {
                        kind: info.kind,
                        reason: info.reason.clone(),
                        summary,
                        collected_at,
                        duration: started.elapsed(),
                        scanned,
                        client_status,
                        client_health,
                    },
                    anchor: new_anchor,
                    partitions,
                })
            })();
            let scan_ok = result.is_ok();
            let history = history.filter(|_| scan_ok);
            let outcome = TickOutcome {
                kind: info.kind,
                reason: info.reason.clone(),
                watch_tick,
                history_follows: history.is_some(),
                amp_snapshot,
                consumed_sync,
                failed_syncs,
                result,
            };
            let _ = tx.send(Command::TickDone(generation, Box::new(outcome)));
            if let Some(plan) = history {
                let archive = daily_archive.as_ref().map(|a| HistoryArchive {
                    store: a,
                    live_days: &live_days,
                    pricing_revision: &pricing,
                    reconcile_qoder,
                });
                let outcome = run_history(&tokscale, &options.clients, &cal.day_key, plan, archive);
                let _ = tx.send(Command::HistoryDone(generation, Box::new(outcome)));
            }
        });
        if let Err(error) = spawned {
            self.in_flight = None;
            self.emit(CollectorEvent::Error { reason: "tick".into(), message: error.to_string() });
        }
    }

    fn finish_tick(&mut self, outcome: TickOutcome) {
        let mut retry_full = false;
        // A failed sync did not refresh the cache: put back the source event
        // the tick consumed for it, and let the catch-up retry.
        for kind in &outcome.failed_syncs {
            self.source_queue.restore(&outcome.consumed_sync, *kind);
        }
        if !outcome.failed_syncs.is_empty() {
            self.rearm_catch_up();
        }
        match outcome.result {
            Ok(success) => {
                let anchor_changed = success.anchor.is_some();
                if let Some(anchor) = success.anchor {
                    self.anchor = Some(anchor);
                    self.last_full_scan_at = now_ms();
                    if let (Some(amp), Some(snapshot)) = (&self.amp, outcome.amp_snapshot) {
                        amp.mark_published(snapshot);
                    }
                }
                self.partitions = Some(Arc::new(success.partitions));
                self.initial_complete = true;
                if log_enabled() {
                    let r = &success.report;
                    eprintln!(
                        "[collector] {:?} {} {}ms scope={} today={} month={} allTime={} ranges={}",
                        r.kind,
                        r.reason,
                        r.duration.as_millis(),
                        if r.scanned.is_empty() { "all".to_string() } else { r.scanned.join(",") },
                        r.summary.today.totals.tokens,
                        r.summary.month.totals.tokens,
                        r.summary.all_time.totals.tokens,
                        r.summary
                            .ranges
                            .iter()
                            .map(|(k, p)| format!("{}:{}", k.id(), p.totals.tokens))
                            .collect::<Vec<_>>()
                            .join(","),
                    );
                }
                self.emit(CollectorEvent::Tick(success.report));
                // Restart anchor writes: full / explicit ticks flush now;
                // anchored watch-tick changes wait for the next non-watch tick
                // or a graceful stop.
                if anchor_changed {
                    if outcome.watch_tick && outcome.kind == TickKind::Delta {
                        self.deferred_anchor_write = true;
                    } else {
                        self.queue_anchor_write();
                    }
                } else if !outcome.watch_tick && self.deferred_anchor_write {
                    self.queue_anchor_write();
                }
            }
            Err(error) => {
                // A failed scan of pending Smart activity needs all clients.
                if self.claimed_activity {
                    self.interval_activity.record(&[]);
                }
                retry_full = error.downcast_ref::<CalendarChanged>().is_some();
                self.emit(CollectorEvent::Error { reason: outcome.reason, message: format!("{error:#}") });
            }
        }
        self.claimed_activity = false;
        // Watch roots can appear between ticks (a client's first run).
        if self.watcher.is_none() && !self.interval_fallback && self.config.mode != CollectionMode::Interval {
            self.setup_watchers();
        }
        if retry_full {
            let retry = TickRequest::new("calendar-change", false, None);
            match &mut self.pending {
                Some(pending) => pending.merge(retry),
                None => self.pending = Some(retry),
            }
        }
        if !outcome.history_follows {
            self.complete_tick();
        }
    }

    fn finish_history(&mut self, outcome: HistoryOutcome) {
        match outcome.result {
            Ok((graph, history)) => {
                self.history_failed = false;
                if outcome.full {
                    self.history_baseline =
                        Some(Arc::new(HistoryBaseline { graph, day_key: outcome.day_key, reconciled_at_ms: now_ms() }));
                }
                if log_enabled() {
                    eprintln!(
                        "[collector] history {} days={} total={}",
                        if outcome.full { "full" } else { "today" },
                        history.daily.len(),
                        history.summary.total_tokens
                    );
                }
                {
                    let mut days = self.activity_days.lock().unwrap_or_else(|e| e.into_inner());
                    *days =
                        crate::client_health::merge_client_activity_days(&days, Some(&history), &Period::default(), "");
                }
                self.emit(CollectorEvent::History { history, full: outcome.full });
            }
            Err(error) => {
                self.history_failed = true;
                self.emit(CollectorEvent::Error { reason: "history".into(), message: format!("{error:#}") });
            }
        }
        self.complete_tick();
    }

    /// The tick (and its History run) is over: start what queued meanwhile.
    fn complete_tick(&mut self) {
        self.in_flight = None;
        if let Some(next) = self.pending.take() {
            self.start_tick(next);
        }
        // The interval timer runs whenever no interval tick is in flight.
        if self.next_interval.is_none() && self.in_flight.as_ref().is_none_or(|r| !r.from_interval) {
            self.next_interval = Some(Instant::now() + self.config.interval);
        }
    }
}

/// `maybeSyncCursor` (and the explicit Amp import of a full scan) before a
/// tick's scans, on the shared throttle: forced by an explicit full scan,
/// at the source floor after a source event, else on the idle cadence.
fn run_self_syncs(
    tokscale: &Tokscale,
    options: &CollectOptions,
    info: &TickInfo,
    force: &SyncSelection,
    source: &SyncSelection,
    amp: Option<&AmpImporter>,
    cancel: &CancelToken,
) -> Vec<SelfSyncKind> {
    let mut failed = Vec::new();
    let throttle = SelfSyncThrottle::global();
    let tracked = |id: &str| options.clients.iter().any(|c| c == id);
    let scoped = |id: &str| info.targets.is_empty() || info.targets.iter().any(|c| c == id);
    if tracked("amp")
        && force.selects(SelfSyncKind::Amp)
        && let Some(amp) = amp
    {
        // `runTick` joins the import a manual refresh asked for.
        let _ = amp.run(tokscale, throttle, force, source, cancel);
    }
    // No `maybeSyncCursor`: Cursor merged into Grok (user decision), so the
    // Cursor API self-sync no longer runs; an existing Cursor cache still
    // scans under Grok (`tokscale::scan_client_ids`).
    // `maybeSyncAntigravity`.
    if tracked("antigravity") && scoped("antigravity") {
        let kind = SelfSyncKind::Antigravity;
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
        if let Some(home) = home {
            let min = throttle.min_interval_for_tick(force, source, kind);
            let outcome = sync_antigravity(tokscale, throttle, min, &home, cancel);
            if log_enabled() {
                eprintln!("[collector] antigravity sync: {outcome:?}");
            }
            if matches!(outcome, Ok(Some(false))) {
                failed.push(kind);
            }
        }
    }
    failed
}

/// `deriveClientStatus` + `deriveClientHealth` for a finished scan: one
/// source probe shared by both, after the transform (WSL merged).
fn tick_health(
    env: &crate::client_health::HealthEnv,
    options: &CollectOptions,
    hooks: &[Arc<dyn CollectorHook>],
    summary: &UsageSummary,
    activity_days: &std::sync::Mutex<BTreeMap<String, String>>,
    info: &TickInfo,
) -> (BTreeMap<String, &'static str>, Option<serde_json::Value>) {
    use crate::client_health as health;
    let custom = hooks.iter().find_map(|h| h.custom_scan_paths()).unwrap_or_default();
    let wsl = hooks.iter().find_map(|h| h.wsl_observation());
    let wsl_detected = wsl.as_ref().map(|w| w.detected.clone()).unwrap_or_default();
    let checks = health::client_source_checks(&options.clients, env, &custom, &wsl_detected);
    let status = health::derive_client_status(&options.clients, &summary.all_time, &checks);
    let days = {
        let mut days = activity_days.lock().unwrap_or_else(|e| e.into_inner());
        *days = health::merge_client_activity_days(&days, None, &summary.today, &info.day_key);
        days.clone()
    };
    let inputs = health::HealthInputs {
        checks: &checks,
        wsl: wsl.as_ref(),
        observed_at_ms: Some(info.collected_at.timestamp_millis()),
        activity_days: &days,
        throttle: SelfSyncThrottle::global(),
    };
    (status, health::derive_client_health(&options.clients, &summary.all_time, &inputs))
}

/// One History graph: the whole history, or Today's bucket over the
/// baseline (`collectHistoryOnce`).
/// The daily archive a History run retains its graph in.
struct HistoryArchive<'a> {
    store: &'a crate::daily_archive::DailyHistoryArchive,
    live_days: &'a std::sync::Mutex<serde_json::Map<String, serde_json::Value>>,
    pricing_revision: &'a str,
    reconcile_qoder: bool,
}

fn run_history(
    tokscale: &Tokscale,
    clients: &[String],
    day_key: &str,
    plan: HistoryPlan,
    archive: Option<HistoryArchive<'_>>,
) -> HistoryOutcome {
    let full = matches!(plan, HistoryPlan::Full);
    let result = (|| {
        let mut raw = crate::graph::run_graph(tokscale, clients, (!full).then_some(day_key))?;
        if !full && !raw.get("contributions").is_some_and(serde_json::Value::is_array) {
            anyhow::bail!("Tokscale graph is missing contributions");
        }
        // `retainDailyHistory`: a full graph is captured and overlaid with
        // every archived / live day (the baseline keeps the overlay, so
        // Today-only runs inherit it).
        if full && let Some(a) = &archive {
            let options = crate::daily_archive::ArchiveOptions {
                time_zone: Some(tokscale.bucket_time_zone().to_string()),
                today_key: day_key.to_string(),
                pricing_revision: Some(a.pricing_revision.to_string()),
                reprice: false,
                reconcile_qoder_history: a.reconcile_qoder,
            };
            let known = a.live_days.lock().unwrap_or_else(|e| e.into_inner()).clone();
            match a.store.retain(std::slice::from_ref(&raw), &known, &options, true) {
                Ok((graph, live)) => {
                    raw = graph;
                    if a.reconcile_qoder {
                        *a.live_days.lock().unwrap_or_else(|e| e.into_inner()) = live;
                    }
                }
                Err(error) if log_enabled() => eprintln!("[collector] daily history archive failed: {error:#}"),
                Err(_) => {}
            }
        }
        let fresh = history::parse_graph(&raw);
        let graph = match &plan {
            HistoryPlan::Full => fresh,
            HistoryPlan::Today(baseline) => merge_today_graph(&baseline.graph, fresh, day_key),
        };
        let normalized = history::normalize_history(&graph, day_key, history::DEFAULT_CAP_DAYS);
        Ok((graph, normalized))
    })();
    HistoryOutcome { full, day_key: day_key.to_string(), result }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn targeted_requests_merge_forced_syncs() {
        let mut a = TickRequest::new("client:antigravity", true, Some(vec!["antigravity".into()]));
        a.force_sync = SyncSelection::Kinds(vec![SelfSyncKind::Antigravity]);
        let b = TickRequest::new("client:claude", true, Some(vec!["claude".into()]));
        a.merge(b);
        assert_eq!(a.force_sync, SyncSelection::Kinds(vec![SelfSyncKind::Antigravity]));
        assert_eq!(a.targets, Some(vec!["antigravity".to_string(), "claude".to_string()]));
        assert!(a.today_only);
    }
    #[test]
    fn daily_sessions_need_every_day_and_an_all_time_boundary_before_them() {
        let today = "2026-12-20";
        let days: BTreeMap<String, Period> =
            (1..=30).map(|i| (tm_core::history::day_key_add_days(today, -i), Period::default())).collect();
        let daily = daily_sessions_for(Some(&days), today, "2024-01-01").expect("complete");
        assert_eq!(daily.days.len(), 30);
        assert!(daily.days.contains_key("2026-11-20"));
        assert!(daily_sessions_for(Some(&days), today, "2026-12-01").is_none());
        let mut partial = days.clone();
        partial.remove("2026-11-20");
        assert!(daily_sessions_for(Some(&partial), today, "2024-01-01").is_none());
        assert!(daily_sessions_for(None, today, "2024-01-01").is_none());
    }

    use tm_core::history::Day;

    #[test]
    fn schedule_follows_collection_mode() {
        let live = RuntimeConfig::new(CollectOptions::default(), "live", 300_000);
        assert_eq!((live.mode, live.interval), (CollectionMode::Live, Duration::from_secs(300)));
        let smart = RuntimeConfig::new(CollectOptions::default(), "smart", 300_000);
        assert_eq!((smart.mode, smart.interval), (CollectionMode::Smart, SMART_INTERVAL));
        assert_eq!(RuntimeConfig::new(CollectOptions::default(), "x", 900_000).mode, CollectionMode::Live);
        assert_eq!(CollectionMode::parse("interval"), CollectionMode::Interval);
    }

    #[test]
    fn coalesced_requests_stay_full_unless_all_today_only() {
        let req = |today_only, targets: Option<Vec<&str>>| {
            TickRequest::new("watch", today_only, targets.map(|t| t.into_iter().map(String::from).collect()))
        };
        let mut a = req(true, Some(vec!["claude"]));
        a.merge(req(true, Some(vec!["codex"])));
        assert!(a.today_only);
        assert_eq!(a.targets, Some(vec!["claude".to_string(), "codex".to_string()]));
        a.merge(req(true, Some(vec![])));
        assert_eq!(a.targets, None);
        let mut forced = req(false, Some(vec!["claude"]));
        forced.force_history = true;
        forced.source_sync = SyncSelection::Kinds(vec![SelfSyncKind::Cursor]);
        a.merge(forced);
        assert!(!a.today_only);
        assert!(a.force_history);
        assert!(a.source_sync.selects(SelfSyncKind::Cursor));
    }

    #[test]
    fn fingerprint_covers_clients_window_projects_and_pricing() {
        let mut c = RuntimeConfig::new(CollectOptions::default(), "live", 300_000);
        let a = c.fingerprint("bin:1", "p1");
        assert_ne!(a, c.fingerprint("bin:2", "p1"));
        assert_ne!(a, c.fingerprint("bin:1", "p2"));
        c.extra_fingerprint = "custom".into();
        assert_ne!(a, c.fingerprint("bin:1", "p1"));
        c.extra_fingerprint.clear();
        c.options.projects = false;
        assert_ne!(a, c.fingerprint("bin:1", "p1"));
    }

    #[test]
    fn today_history_replaces_only_todays_bucket() {
        let day = |date: &str, tokens| Day { date: date.into(), tokens, ..Day::default() };
        let baseline = Graph { contributions: vec![day("2026-12-16", 5), day("2026-12-18", 1)], time_metrics: None };
        let fresh = Graph { contributions: vec![day("2026-12-18", 9), day("2026-12-17", 99)], time_metrics: None };
        let merged = merge_today_graph(&baseline, fresh, "2026-12-18");
        let rows: Vec<(&str, u64)> = merged.contributions.iter().map(|d| (d.date.as_str(), d.tokens)).collect();
        assert_eq!(rows, vec![("2026-12-16", 5), ("2026-12-18", 9)]);
    }

    #[test]
    fn watch_batches_name_their_self_synced_clients() {
        let s = Control::source_sync_for(&["claude".into(), "cursor".into()]);
        assert!(s.selects(SelfSyncKind::Cursor));
        assert!(!s.selects(SelfSyncKind::Amp));
        assert_eq!(Control::source_sync_for(&["claude".into()]), SyncSelection::None);
    }
}
