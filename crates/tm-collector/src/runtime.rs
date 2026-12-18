//! The resident collector: watching, scheduling, delta ticks against the
//! full-scan anchor, and the restart file.
//!
//! Port of upstream `startCollector` (`collector.js`: `loop`, `runTick`,
//! `performTick`, `scheduleTick`, `setupWatchers`, `handleWatchEvent`,
//! `handleWatchError`, `restoreAnchor`, `queueAnchorWrite`, `stop`) with the
//! publication guard of `usage/deviceRuntime.js` (a stopped runtime never
//! publishes) and the schedule of `settings/collection.mts`.
//!
//! One control thread owns all state and never blocks on a scan; each tick
//! runs on its own worker thread and reports back. Results reach the owner
//! through an async channel ([`CollectorHandle::events`]).
//!
//! Extension points for the modules wired in later (session archive,
//! self-sync, pricing, WSL, project roots) are the [`CollectorHook`] trait
//! and [`RuntimeConfig::pricing_revision`].

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};
use tm_core::UsageSummary;

use crate::anchor::{ANCHOR_FILE, Anchor, AnchorWriter, Trust, anchor_trust, read_anchor};
use crate::delta::{CalendarChanged, Partitions, TickCalendar, can_target, delta_scan, full_scan};
use crate::sources::{SourceEnv, WatchRoots};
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
    /// Extra pricing / binary revision from the pricing module; any change
    /// invalidates the anchor (pricing authority).
    pub pricing_revision: String,
    /// Start with a full scan even when a fresh anchor exists (Settings →
    /// Collection → Full scan).
    pub force_full_scan: bool,
    /// Explicit polling preference (`watchUsePolling`); `None` = native.
    pub watch_use_polling: bool,
    pub source_env: Option<SourceEnv>,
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
            pricing_revision: String::new(),
            force_full_scan: false,
            watch_use_polling: false,
            source_env: SourceEnv::current(),
        }
    }

    pub fn with_anchor_dir(mut self, dir: Option<PathBuf>) -> Self {
        self.anchor_path = dir.map(|d| d.join(ANCHOR_FILE));
        self
    }

    /// `configFingerprint`: clients, window, projects and pricing.
    fn fingerprint(&self, binary_revision: &str) -> String {
        format!(
            "{}|{}|projects:{}|pricing:{}{}",
            self.options.clients.join(","),
            self.options.all_time_since,
            if self.options.projects { "on" } else { "off" },
            binary_revision,
            self.pricing_revision,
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
}

/// Plug-in points for the modules wired into the engine later. Every method
/// runs on the tick's worker thread, so blocking work is fine.
pub trait CollectorHook: Send + Sync {
    /// Before the tick's scans (self-sync of Cursor/Antigravity/Amp).
    fn before_scan(&self, _tick: &TickInfo) {}
    /// After the scans, before publication: may transform the published
    /// summary (session archive retention, WSL merge, project roots). The
    /// anchor keeps the untransformed scan.
    fn after_scan(&self, _tick: &TickInfo, _summary: &mut UsageSummary) {}
    /// Extra watch roots (native self-sync sources, custom scan paths).
    fn watch_roots(&self, _roots: &mut WatchRoots) {}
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
    Error {
        reason: String,
        message: String,
    },
    Watch(WatchStatus),
}

enum Command {
    Watch(WatchSignal),
    TickDone(u64, Box<TickOutcome>),
    Refresh { full: bool },
    Stop,
}

struct TickOutcome {
    kind: TickKind,
    reason: String,
    watch_tick: bool,
    result: anyhow::Result<TickSuccess>,
}

struct TickSuccess {
    report: TickReport,
    /// New anchor (full ticks).
    anchor: Option<Arc<Anchor>>,
    partitions: Partitions,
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
}

impl TickRequest {
    fn merge(&mut self, other: TickRequest) {
        self.today_only &= other.today_only;
        self.explicit_full |= other.explicit_full;
        self.from_interval |= other.from_interval;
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
        let thread = std::thread::Builder::new()
            .name("tm-collector".into())
            .spawn(move || {
                if let Some(previous) = predecessor {
                    let _ = previous.join();
                }
                Control::new(tokscale, config, hooks, control_tx, event_tx).run(rx);
            })
            .expect("spawn collector");
        Self { commands, events, thread: Some(thread) }
    }

    pub fn events(&self) -> async_channel::Receiver<CollectorEvent> {
        self.events.clone()
    }

    /// Manual refresh: `full` rescans every window, otherwise a Today tick
    /// reusing a valid anchor (App/tray refresh).
    pub fn refresh(&self, full: bool) {
        let _ = self.commands.send(Command::Refresh { full });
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

struct Control {
    tokscale: Arc<Tokscale>,
    config: RuntimeConfig,
    hooks: Arc<Vec<Arc<dyn CollectorHook>>>,
    commands: Sender<Command>,
    events: async_channel::Sender<CollectorEvent>,
    writer: Option<AnchorWriter>,
    binary_revision: String,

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
        Self {
            tokscale,
            hooks: Arc::new(hooks),
            commands,
            events,
            writer,
            binary_revision,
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
            config,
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
        self.config.fingerprint(&self.binary_revision)
    }

    fn run(mut self, rx: Receiver<Command>) {
        self.restore_anchor();
        self.setup_watchers();
        self.interval_loop();
        loop {
            let wake = [self.debounce.due(), self.next_interval].into_iter().flatten().min();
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
                Some(Command::TickDone(..)) => {}
                Some(Command::Refresh { full }) => self.request(TickRequest {
                    reason: if full { "full-scan".into() } else { "refresh".into() },
                    today_only: !full,
                    targets: None,
                    explicit_full: full,
                    from_interval: false,
                }),
                None => self.fire_timers(),
            }
        }
        self.stop();
    }

    /// `stop()`: flush a deferred anchor write and close the watcher. A tick
    /// still running finishes on its own thread; its result is discarded.
    fn stop(&mut self) {
        self.generation += 1;
        self.watcher = None;
        if self.deferred_anchor_write {
            self.queue_anchor_write();
        }
        if let Some(writer) = &self.writer {
            writer.close();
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
                self.emit(CollectorEvent::Preview { summary: saved.summary(), full_scan_at });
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

    fn fire_timers(&mut self) {
        let now = Instant::now();
        if self.debounce.due().is_some_and(|due| due <= now) && self.debounce.on_timer(now, self.in_flight.is_some()) {
            let targets = self.live_batch.targets(&[]);
            self.live_batch.claim(&[]);
            self.request(TickRequest {
                reason: "watch".into(),
                today_only: true,
                targets: Some(targets),
                explicit_full: false,
                from_interval: false,
            });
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
    fn interval_loop(&mut self) {
        let full_due = self.full_scan_due() || self.config.force_full_scan;
        let smart_gated = self.config.mode == CollectionMode::Smart && !self.interval_fallback;
        if smart_gated && self.initial_complete && !full_due && !self.interval_activity.has_activity() {
            self.next_interval = Some(Instant::now() + self.config.interval);
            return;
        }
        let today_key = crate::anchor::local_day_key(Local::now());
        let anchor_today = !full_due && self.anchor.as_ref().is_some_and(|a| a.date_key == today_key);
        let targets = if smart_gated { self.interval_activity.targets(&[]) } else { Vec::new() };
        let explicit_full = std::mem::take(&mut self.config.force_full_scan);
        self.request(TickRequest {
            reason: if explicit_full { "full-scan".into() } else { "interval".into() },
            today_only: anchor_today,
            targets: Some(targets),
            explicit_full,
            from_interval: true,
        });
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

    // ---- ticks ----

    fn start_tick(&mut self, request: TickRequest) {
        // Pricing / binary changes and calendar changes drop the anchor.
        let revision = binary_revision(&self.tokscale);
        if revision != self.binary_revision {
            self.binary_revision = revision;
            self.anchor = None;
            self.partitions = None;
            self.last_full_scan_at = 0;
            self.deferred_anchor_write = false;
        }
        let zone = iana_time_zone::get_timezone().unwrap_or_else(|_| "UTC".into());
        if zone != self.tokscale.bucket_time_zone() {
            // The scanner's `--bucket-timezone` is fixed per instance.
            self.tokscale = Arc::new(Tokscale::new(self.tokscale.path().to_path_buf()));
        }
        let cal = TickCalendar::capture(self.tokscale.bucket_time_zone());
        if self.anchor.as_ref().is_some_and(|a| a.calendar_key != cal.calendar_key) {
            self.anchor = None;
            self.partitions = None;
            self.last_full_scan_at = 0;
            self.deferred_anchor_write = false;
        }
        let anchored = request.today_only
            && !request.explicit_full
            && self.anchor.as_ref().is_some_and(|a| a.date_key == cal.day_key);
        let requested = request.targets.clone().unwrap_or_default();
        let targets =
            if anchored && can_target(self.partitions.as_deref(), &requested) { requested } else { Vec::new() };
        if self.config.mode == CollectionMode::Smart {
            self.claimed_activity = self.interval_activity.claim(&targets);
        }
        let kind = if anchored { TickKind::Delta } else { TickKind::Full };
        let info = TickInfo {
            kind,
            reason: request.reason.clone(),
            targets: targets.clone(),
            day_key: cal.day_key.clone(),
            calendar_key: cal.calendar_key.clone(),
            explicit_full: request.explicit_full,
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
        self.in_flight = Some(request);
        let spawned = std::thread::Builder::new().name("tm-collector-tick".into()).spawn(move || {
            let started = Instant::now();
            let collected_at = Local::now();
            for hook in hooks.iter() {
                hook.before_scan(&info);
            }
            let result = (|| -> anyhow::Result<TickSuccess> {
                let (mut summary, new_anchor, partitions, scanned) = match &anchor {
                    Some(anchor) => {
                        let scan = delta_scan(&tokscale, &options, &cal, anchor, partitions.as_deref(), &info.targets)?;
                        (scan.summary, None, scan.partitions, scan.scanned)
                    }
                    None => {
                        let scan = full_scan(&tokscale, &options, &cal)?;
                        let anchor = Anchor {
                            date_key: cal.day_key.clone(),
                            calendar_key: cal.calendar_key.clone(),
                            today: scan.summary.today.clone(),
                            month: scan.summary.month.clone(),
                            all_time: scan.summary.all_time.clone(),
                            config_fingerprint: fingerprint,
                            full_scan_at_ms: now_ms(),
                        };
                        (scan.summary, Some(Arc::new(anchor)), scan.partitions, Vec::new())
                    }
                };
                for hook in hooks.iter() {
                    hook.after_scan(&info, &mut summary);
                }
                Ok(TickSuccess {
                    report: TickReport {
                        kind: info.kind,
                        reason: info.reason.clone(),
                        summary,
                        collected_at,
                        duration: started.elapsed(),
                        scanned,
                    },
                    anchor: new_anchor,
                    partitions,
                })
            })();
            let outcome = TickOutcome { kind: info.kind, reason: info.reason.clone(), watch_tick, result };
            let _ = tx.send(Command::TickDone(generation, Box::new(outcome)));
        });
        if let Err(error) = spawned {
            self.in_flight = None;
            self.emit(CollectorEvent::Error { reason: "tick".into(), message: error.to_string() });
        }
    }

    fn finish_tick(&mut self, outcome: TickOutcome) {
        self.in_flight = None;
        let mut retry_full = false;
        match outcome.result {
            Ok(success) => {
                let anchor_changed = success.anchor.is_some();
                if let Some(anchor) = success.anchor {
                    self.anchor = Some(anchor);
                    self.last_full_scan_at = now_ms();
                }
                self.partitions = Some(Arc::new(success.partitions));
                self.initial_complete = true;
                if std::env::var_os("TOKEN_MONITOR_COLLECTOR_LOG").is_some() {
                    let r = &success.report;
                    eprintln!(
                        "[collector] {:?} {} {}ms scope={} today={} month={} allTime={}",
                        r.kind,
                        r.reason,
                        r.duration.as_millis(),
                        if r.scanned.is_empty() { "all".to_string() } else { r.scanned.join(",") },
                        r.summary.today.totals.tokens,
                        r.summary.month.totals.tokens,
                        r.summary.all_time.totals.tokens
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
            let retry = TickRequest {
                reason: "calendar-change".into(),
                today_only: false,
                targets: None,
                explicit_full: false,
                from_interval: false,
            };
            match &mut self.pending {
                Some(pending) => pending.merge(retry),
                None => self.pending = Some(retry),
            }
        }
        if let Some(next) = self.pending.take() {
            self.start_tick(next);
        }
        // The interval timer runs whenever no interval tick is in flight.
        if self.next_interval.is_none() && self.in_flight.as_ref().is_none_or(|r| !r.from_interval) {
            self.next_interval = Some(Instant::now() + self.config.interval);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let req = |today_only, targets: Option<Vec<&str>>| TickRequest {
            reason: "watch".into(),
            today_only,
            targets: targets.map(|t| t.into_iter().map(String::from).collect()),
            explicit_full: false,
            from_interval: false,
        };
        let mut a = req(true, Some(vec!["claude"]));
        a.merge(req(true, Some(vec!["codex"])));
        assert!(a.today_only);
        assert_eq!(a.targets, Some(vec!["claude".to_string(), "codex".to_string()]));
        a.merge(req(true, Some(vec![])));
        assert_eq!(a.targets, None);
        a.merge(req(false, Some(vec!["claude"])));
        assert!(!a.today_only);
    }

    #[test]
    fn fingerprint_covers_clients_window_projects_and_pricing() {
        let mut c = RuntimeConfig::new(CollectOptions::default(), "live", 300_000);
        let a = c.fingerprint("bin:1");
        assert_ne!(a, c.fingerprint("bin:2"));
        c.options.projects = false;
        assert_ne!(a, c.fingerprint("bin:1"));
    }
}
