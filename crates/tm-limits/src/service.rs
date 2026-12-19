//! The limits runtime on a background thread: owns a [`LimitsRuntime`],
//! sleeps until its next timer, runs every dispatch on a worker thread with
//! the real HTTP client, and publishes snapshots on an async channel the UI
//! can await. Nothing here touches the UI thread.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tm_core::limits::model::normalize_limits_summary;
use tm_core::limits::{LimitsSummary, RefreshScope};

use crate::Env;
use crate::collector::{PROVIDER_CLEANUP_GRACE_MS, probe_limit_provider, provider_physical_bound_ms};
use crate::error::ProbeError;
use crate::probe::ProbeObserver;
use crate::provider::{ProbeContext, ProviderRuntimeState, SlotResolvedHook};
use crate::registry::Registry;
use crate::runtime::{DispatchRequest, Effect, LimitsConfig, LimitsRuntime, ProbeOutcome, RuntimeDeps, RuntimeEvent};

/// Resolves the config a dispatch reads (upstream `resolveConfigSnapshot`):
/// called on the worker thread with the dispatch scope and the settings,
/// e.g. to merge credentials from the store. Must not block for long.
pub type ConfigResolver =
    Arc<dyn Fn(&RefreshScope, Map<String, Value>) -> Result<Map<String, Value>, ProbeError> + Send + Sync>;

/// What the UI receives.
#[derive(Debug, Clone)]
pub enum LimitsUpdate {
    Snapshot(LimitsSummary),
    Event(RuntimeEvent),
}

enum Command {
    Refresh(RefreshScope, String),
    Clear(RefreshScope, String),
    Reconfigure(Box<LimitsConfig>),
    Demand(String, bool),
    Started(u64, u64),
    Done(u64, ProbeOutcome),
    Stop,
}

/// Options for [`LimitsService::start`].
pub struct ServiceOptions {
    pub registry: Arc<Registry>,
    pub config: LimitsConfig,
    pub env: Env,
    pub resolver: Option<ConfigResolver>,
    pub on_slot_resolved: Option<SlotResolvedHook>,
    /// Where the last snapshot is kept between sessions (an `rs-` file in
    /// the data dir); it seeds retention on the next start.
    pub snapshot_path: Option<PathBuf>,
    /// Owners demanding limits at start (empty = paused until demanded).
    pub initial_demand: Vec<String>,
}

/// A handle to the running service. Dropping it stops the thread.
pub struct LimitsService {
    tx: Sender<Command>,
    updates: async_channel::Receiver<LimitsUpdate>,
}

/// `rs-limits-snapshot.json`: this app's own retained snapshot.
pub const SNAPSHOT_FILE: &str = "rs-limits-snapshot.json";

/// Read a retained snapshot.
pub fn load_snapshot(path: &std::path::Path) -> Option<LimitsSummary> {
    let bytes = std::fs::read(path).ok()?;
    let value: Value = serde_json::from_slice(&bytes).ok()?;
    Some(normalize_limits_summary(&value))
}

fn save_snapshot(path: &std::path::Path, snapshot: &LimitsSummary) {
    let Ok(bytes) = serde_json::to_vec(&snapshot.to_value()) else { return };
    let tmp = path.with_extension("json.tmp");
    if std::fs::write(&tmp, bytes).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

impl LimitsService {
    pub fn start(options: ServiceOptions) -> Self {
        let (tx, rx) = mpsc::channel::<Command>();
        let (update_tx, updates) = async_channel::unbounded();
        let worker_tx = tx.clone();
        std::thread::Builder::new()
            .name("limits-runtime".into())
            .spawn(move || run(options, rx, worker_tx, update_tx))
            .expect("spawn limits runtime thread");
        LimitsService { tx, updates }
    }

    /// Snapshots and diagnostic events, in order.
    pub fn updates(&self) -> async_channel::Receiver<LimitsUpdate> {
        self.updates.clone()
    }

    /// `refresh(scope, reason)`; an empty provider refreshes everything.
    pub fn refresh(&self, scope: RefreshScope, reason: &str) {
        let _ = self.tx.send(Command::Refresh(scope, reason.to_string()));
    }

    pub fn clear(&self, scope: RefreshScope, reason: &str) {
        let _ = self.tx.send(Command::Clear(scope, reason.to_string()));
    }

    pub fn reconfigure(&self, config: LimitsConfig) {
        let _ = self.tx.send(Command::Reconfigure(Box::new(config)));
    }

    /// Whether `owner` (a surface) currently shows limits.
    pub fn demand(&self, owner: &str, demanded: bool) {
        let _ = self.tx.send(Command::Demand(owner.to_string(), demanded));
    }

    pub fn stop(&self) {
        let _ = self.tx.send(Command::Stop);
    }
}

impl Drop for LimitsService {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
    }
}

fn run(
    options: ServiceOptions,
    rx: mpsc::Receiver<Command>,
    worker_tx: Sender<Command>,
    updates: async_channel::Sender<LimitsUpdate>,
) {
    let ServiceOptions { registry, mut config, env, resolver, on_slot_resolved, snapshot_path, initial_demand } =
        options;
    if config.previous_limits.is_none() {
        config.previous_limits = snapshot_path.as_deref().and_then(load_snapshot);
    }
    let env = Arc::new(env);
    let runtime_state = ProviderRuntimeState::default();
    let deps = RuntimeDeps { env: env.clone(), runtime_state: runtime_state.clone(), ..RuntimeDeps::default() };
    let mut runtime = LimitsRuntime::new(registry.clone(), config, deps);
    let mut demands: std::collections::BTreeSet<String> = initial_demand.into_iter().collect();
    runtime.set_demand(!demands.is_empty());
    runtime.start();
    let worker = Worker { registry, env, resolver, on_slot_resolved, runtime_state, tx: worker_tx };
    loop {
        // Effects first, so the first snapshot goes out before any wait.
        for effect in runtime.take_effects() {
            match effect {
                Effect::Dispatch(request) => worker.spawn(*request),
                Effect::Update { snapshot, .. } => {
                    if let Some(path) = &snapshot_path {
                        save_snapshot(path, &snapshot);
                    }
                    let _ = updates.try_send(LimitsUpdate::Snapshot(snapshot));
                }
                Effect::Event(event) => {
                    let _ = updates.try_send(LimitsUpdate::Event(event));
                }
            }
        }
        let wait = runtime
            .next_deadline()
            .map(|at| Duration::from_millis((at - tm_core::limits::util::now_ms()).max(0) as u64))
            .unwrap_or(Duration::from_secs(3600));
        match rx.recv_timeout(wait) {
            Ok(Command::Stop) | Err(RecvTimeoutError::Disconnected) => {
                runtime.stop();
                break;
            }
            Ok(Command::Refresh(scope, reason)) => {
                runtime.refresh(&scope, &reason);
            }
            Ok(Command::Clear(scope, reason)) => runtime.clear(&scope, &reason),
            Ok(Command::Reconfigure(config)) => runtime.reconfigure(*config),
            Ok(Command::Demand(owner, on)) => {
                if on {
                    demands.insert(owner);
                } else {
                    demands.remove(&owner);
                }
                runtime.set_demand(!demands.is_empty());
            }
            Ok(Command::Started(id, deadline_ms)) => runtime.probe_started(id, deadline_ms),
            Ok(Command::Done(id, outcome)) => runtime.complete(id, outcome),
            Err(RecvTimeoutError::Timeout) => {}
        }
        runtime.fire_due();
    }
}

struct Worker {
    registry: Arc<Registry>,
    env: Arc<Env>,
    resolver: Option<ConfigResolver>,
    on_slot_resolved: Option<SlotResolvedHook>,
    runtime_state: ProviderRuntimeState,
    tx: Sender<Command>,
}

impl Worker {
    fn spawn(&self, request: DispatchRequest) {
        let dispatch_id = request.id;
        let registry = self.registry.clone();
        let env = self.env.clone();
        let resolver = self.resolver.clone();
        let on_slot_resolved = self.on_slot_resolved.clone();
        let runtime_state = self.runtime_state.clone();
        let tx = self.tx.clone();
        let spawned = std::thread::Builder::new().name(format!("limits-{}", request.provider)).spawn(move || {
            let DispatchRequest { id, provider, mut options, scope, reason, cancel, deadline_ms } = request;
            let observer = ProbeObserver::new();
            let outcome = (|| {
                if let Some(resolve) = &resolver {
                    options.settings = resolve(&scope, std::mem::take(&mut options.settings))?;
                }
                let build = |deadline_ms: u64| {
                    let mut ctx = ProbeContext::with_http_client(
                        env.clone(),
                        cancel.clone(),
                        Some(Instant::now() + Duration::from_millis(deadline_ms)),
                        observer.clone(),
                    );
                    ctx.reason = reason.clone();
                    ctx.scope = scope.clone();
                    ctx.runtime_state = runtime_state.clone();
                    ctx.on_slot_resolved = on_slot_resolved.clone();
                    ctx
                };
                let mut ctx = build(deadline_ms);
                // The account count is only known now; move the deadline.
                let bound =
                    provider_physical_bound_ms(&registry, &provider, &options, &ctx, None) + PROVIDER_CLEANUP_GRACE_MS;
                if bound != deadline_ms {
                    let _ = tx.send(Command::Started(id, bound));
                    ctx = build(bound);
                }
                cancel.check()?;
                Ok(probe_limit_provider(&registry, &provider, &options, &ctx))
            })();
            let _ = tx.send(Command::Done(id, ProbeOutcome { rows: outcome, observations: observer.snapshot() }));
        });
        if spawned.is_err() {
            // Out of threads: fail this dispatch rather than wedge the lane.
            let _ = self.tx.send(Command::Done(
                dispatch_id,
                ProbeOutcome::error(ProbeError::unavailable("could not start a probe thread")),
            ));
        }
    }
}
