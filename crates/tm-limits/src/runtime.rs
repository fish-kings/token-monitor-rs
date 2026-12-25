//! The limits runtime (`limits/runtime.js`): per-provider lanes that
//! serialise probes, identity-keyed retention of the last good reading,
//! commit fencing (runtime epoch, provider epoch, account revisions),
//! retry backoff, reset-boundary and burn-rate refreshes, the interval
//! schedule, and on-demand pausing.
//!
//! This type is a deterministic state machine: it owns no threads and no
//! real timers. The driver ([`crate::service`]) feeds it the clock,
//! commands and probe completions, executes the [`Effect::Dispatch`]
//! requests it emits on worker threads and forwards [`Effect::Update`]
//! snapshots. Tests drive it with a fake clock and complete dispatches by
//! hand.
//!
//! Provider-specific retention quirks upstream hard-codes here (Alibaba
//! plan variants, Antigravity's OAuth/CLI/RPC readers, MiniMax's API lane,
//! Muse sources, OpenCode's Console account) are added with those providers.

use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tm_core::limits::catalog::provider_ids;
use tm_core::limits::failure::{FailureDetail, failure_detail};
use tm_core::limits::model::{LimitProvider, LimitStatus, LimitsSummary, normalize_limit_provider};
use tm_core::limits::schedule::{
    BurnState, DEFAULT_RETRY_BASE_MS, DEFAULT_RETRY_MAX_MS, RefreshMode, ResetBoundary, URGENCY_FLOOR_MS,
    URGENCY_SAMPLES_AHEAD, UrgencyRefresh, compute_retry_delay_ms, is_retryable_status, next_reset_boundary,
    next_urgency_refresh, prune_attempted_reset_boundaries,
};
use tm_core::limits::scope::{
    ActiveProbe, RefreshScope, identity_descriptor, probe_account, row_identity_descriptor, row_matches_scope,
};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms};

use crate::Env;
use crate::account_slots::{
    RowOrigin, account_values_fingerprint, default_account_values, has_multiple_accounts, normalize_ambient_accounts,
    order_account_rows, saved_slots,
};
use crate::collector::PROVIDER_CLEANUP_GRACE_MS;
use crate::error::ProbeError;
use crate::probe::{CancelToken, Observations, add_failure_detail};
use crate::provider::{DEFAULT_PROVIDER_PHYSICAL_BOUND_MS, ProbeOptions, ProviderRuntimeState};
use crate::registry::Registry;

/// `DEFAULT_LIMITS_MAX_CONCURRENCY`.
pub const DEFAULT_MAX_CONCURRENCY: usize = 3;
/// `MAX_FAILURE_DETAIL_ENTRIES`.
pub const MAX_FAILURE_DETAIL_ENTRIES: usize = 4;

/// `COOLDOWN_BYPASS_REASONS`: refreshes the user caused, which skip a
/// lane's retry backoff.
pub const COOLDOWN_BYPASS_REASONS: [&str; 14] = [
    "account-added",
    "account-state",
    "credential-change",
    "credential-edit",
    "credential-save",
    "enabled",
    "identity-switch",
    "login",
    "profile-rename",
    "profile-save",
    "profile-state",
    "provider-added",
    "settings-change",
    "system-account-switch",
];

fn bypasses_cooldown(reason: &str) -> bool {
    COOLDOWN_BYPASS_REASONS.contains(&reason)
}

/// `TRANSIENT_STATUSES` (the runtime-only `timeout` included).
fn is_transient(status: &str) -> bool {
    is_retryable_status(status)
}

/// `publicAttemptStatus`.
fn public_attempt_status(status: &str) -> LimitStatus {
    match status {
        "timeout" => LimitStatus::Error,
        "" => LimitStatus::Unavailable,
        s => LimitStatus::normalize(s),
    }
}

fn non_failure(status: LimitStatus) -> bool {
    matches!(status, LimitStatus::Ok | LimitStatus::NotConfigured | LimitStatus::Disabled)
}

/// `accountIdentityPart(scope)`.
fn scope_identity_part(scope: &RefreshScope) -> String {
    identity_descriptor(scope).map(|d| d.part()).unwrap_or_default()
}

/// `isAccountScope`.
pub fn is_account_scope(scope: &RefreshScope) -> bool {
    identity_descriptor(scope).is_some()
}

/// `scopeIdentityKey`.
pub fn scope_identity_key(scope: &RefreshScope) -> String {
    let provider = scope.provider.trim().to_lowercase();
    let part = scope_identity_part(scope);
    if part.is_empty() { format!("{provider}:*") } else { format!("{provider}:{part}") }
}

/// `rowIdentityKey`.
pub fn row_identity_key(row: &LimitProvider) -> String {
    match row_identity_descriptor(row) {
        Some(d) => format!("{}:{}", row.provider, d.part()),
        None => format!("{}:*", row.provider),
    }
}

/// `normalizedScope`.
fn normalized_scope(scope: &RefreshScope) -> RefreshScope {
    let mut s = scope.clone();
    s.provider = scope.provider.trim().to_lowercase();
    s
}

fn anonymous_key(provider: &str) -> String {
    format!("{provider}:*")
}

/// The runtime's configuration (upstream's flat `config` object).
#[derive(Debug, Clone)]
pub struct LimitsConfig {
    /// `limitsEnabled`.
    pub enabled: bool,
    /// `limitsRefreshMs` as stored (normalized to the offered intervals).
    pub refresh_ms: Option<u64>,
    /// `limitsRefreshMode`.
    pub refresh_mode: RefreshMode,
    /// `limitProviders`; `None` means every registered provider.
    pub providers: Option<Vec<String>>,
    /// Provider-owned settings and credentials by upstream key.
    pub settings: Map<String, Value>,
    pub device_id: Option<String>,
    /// Rows to seed retention with (`previousLimits`), e.g. the last
    /// snapshot of a previous session.
    pub previous_limits: Option<LimitsSummary>,
}

impl Default for LimitsConfig {
    fn default() -> Self {
        LimitsConfig {
            enabled: true,
            refresh_ms: None,
            refresh_mode: RefreshMode::Fixed,
            providers: None,
            settings: Map::new(),
            device_id: None,
            previous_limits: None,
        }
    }
}

/// Clock in epoch milliseconds.
pub type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

/// One job's physical bound per provider.
pub type PhysicalBound = Arc<dyn Fn(&str) -> u64 + Send + Sync>;

/// Injected dependencies (upstream `deps`).
pub struct RuntimeDeps {
    pub now: Clock,
    /// A draw in `[0, 1)` for retry jitter.
    pub random: Box<dyn FnMut() -> f64 + Send>,
    pub max_concurrency: usize,
    pub retry_base_ms: f64,
    pub retry_max_ms: f64,
    /// Schedule retry timers (off for one-shot collectors).
    pub auto_retry: bool,
    pub cleanup_grace_ms: u64,
    /// Override one job's physical bound per provider (tests).
    pub physical_bound_ms: Option<PhysicalBound>,
    pub env: Arc<Env>,
    pub runtime_state: ProviderRuntimeState,
}

impl Default for RuntimeDeps {
    fn default() -> Self {
        let mut seed = (now_ms() as u64) ^ 0x9E37_79B9_7F4A_7C15;
        RuntimeDeps {
            now: Arc::new(now_ms),
            random: Box::new(move || {
                // xorshift64*: jitter only, no cryptographic use.
                seed ^= seed >> 12;
                seed ^= seed << 25;
                seed ^= seed >> 27;
                (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
            }),
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            retry_base_ms: DEFAULT_RETRY_BASE_MS,
            retry_max_ms: DEFAULT_RETRY_MAX_MS,
            auto_retry: true,
            cleanup_grace_ms: PROVIDER_CLEANUP_GRACE_MS,
            physical_bound_ms: None,
            env: Arc::new(Env::new()),
            runtime_state: ProviderRuntimeState::default(),
        }
    }
}

/// A probe the driver must run.
#[derive(Debug, Clone)]
pub struct DispatchRequest {
    pub id: u64,
    pub provider: String,
    pub options: ProbeOptions,
    pub scope: RefreshScope,
    pub reason: String,
    pub cancel: CancelToken,
    /// The runtime's deadline for this dispatch (physical bound + grace).
    pub deadline_ms: u64,
}

/// A probe's result.
#[derive(Debug, Clone)]
pub struct ProbeOutcome {
    /// Raw rows, or a failure of the dispatch itself (deadline, resolver).
    pub rows: Result<Vec<Value>, ProbeError>,
    pub observations: Observations,
}

impl ProbeOutcome {
    pub fn rows(rows: Vec<Value>) -> Self {
        ProbeOutcome { rows: Ok(rows), observations: Observations::default() }
    }

    pub fn error(error: ProbeError) -> Self {
        ProbeOutcome { rows: Err(error), observations: Observations::default() }
    }
}

/// Diagnostic events (`onEvent`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", tag = "type")]
pub enum RuntimeEvent {
    #[serde(rename = "probe-start")]
    ProbeStart { provider: String, reason: String, probes: Vec<ActiveProbe> },
    #[serde(rename = "probe-finish")]
    ProbeFinish { provider: String, reason: String, probes: Vec<ActiveProbe> },
    #[serde(rename = "retry-scheduled", rename_all = "camelCase")]
    RetryScheduled { provider: String, attempt: u32, delay_ms: f64, reason: String, retry_after: bool },
}

/// What the runtime asks its driver to do.
#[derive(Debug, Clone)]
pub enum Effect {
    Dispatch(Box<DispatchRequest>),
    /// A new snapshot (`onUpdate`); `defer_upload` marks a change that did
    /// not retire an identity.
    Update {
        snapshot: LimitsSummary,
        defer_upload: bool,
    },
    Event(RuntimeEvent),
    /// A queued refresh intent settled (upstream's per-intent promise
    /// resolving with `finishIntent(intent, result)`).
    Settled {
        sequence: u64,
        result: IntentResult,
    },
}

/// How a queued refresh intent ended (`finishIntent`'s result).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct IntentResult {
    /// A newer refresh, a clear or a fence replaced this one.
    pub superseded: bool,
    /// Why it was superseded (`superseded`, `disabled`, `stopped`, …).
    pub reason: String,
    /// The probe threw (message only, for the UI's failure tooltip).
    pub error: Option<String>,
}

impl IntentResult {
    fn superseded(reason: &str) -> Self {
        IntentResult { superseded: true, reason: reason.to_string(), error: None }
    }
}

/// What happened to a refresh request.
#[derive(Debug, Clone, PartialEq)]
pub enum QueueResult {
    Queued,
    /// The lane is backing off until `retry_at` (ISO).
    Deferred {
        provider: String,
        retry_at: String,
    },
    /// Limits disabled, provider not configured, or the runtime stopped.
    Disabled,
    /// Nothing demands limits right now.
    Paused,
}

#[derive(Debug, Clone)]
struct Intent {
    sequence: u64,
    key: String,
    identity_key: String,
    account_scoped: bool,
    scope: RefreshScope,
    reason: String,
    /// A burn-rate identity released from `in_flight` when this settles.
    burn_key: Option<String>,
}

#[derive(Debug, Clone)]
struct Dispatch {
    id: u64,
    runtime_epoch: u64,
    provider_epoch: u64,
    account_scoped: bool,
    scope: RefreshScope,
    identity_key: String,
    account_revision: u64,
    account_revisions: HashMap<String, u64>,
    expected_identity_keys: Vec<String>,
    failures: Vec<FailureDetail>,
    http_statuses: Vec<u16>,
    network_codes: Vec<String>,
}

#[derive(Debug)]
struct Active {
    intent: Intent,
    cancel: CancelToken,
    dispatch: Dispatch,
    deadline_at: i64,
    deadline_ms: u64,
}

#[derive(Debug, Clone)]
struct Attempt {
    status: String,
    at: String,
    row: LimitProvider,
}

#[derive(Debug, Clone)]
struct IdentityState {
    identity_key: String,
    last_good: Option<LimitProvider>,
    last_attempt: Option<Attempt>,
}

/// The diagnostic record of a lane's latest committed attempt.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailureRecord {
    pub at: String,
    pub failures: Vec<FailureDetail>,
    pub http_statuses: Vec<u16>,
    pub network_codes: Vec<String>,
}

#[derive(Debug)]
struct Lane {
    epoch: u64,
    account_revisions: HashMap<String, u64>,
    pending: Vec<Intent>,
    active: Option<Active>,
    /// Insertion-ordered (a JS `Map`).
    identities: Vec<IdentityState>,
    retry_attempt: u32,
    retry_not_before: i64,
    retry_scope: Option<RefreshScope>,
    retry_timer_at: Option<i64>,
    failure_detail: Option<FailureRecord>,
}

impl Lane {
    fn new() -> Self {
        Lane {
            epoch: 0,
            account_revisions: HashMap::new(),
            pending: Vec::new(),
            active: None,
            identities: Vec::new(),
            retry_attempt: 0,
            retry_not_before: 0,
            retry_scope: None,
            retry_timer_at: None,
            failure_detail: None,
        }
    }

    fn identity(&self, key: &str) -> Option<&IdentityState> {
        self.identities.iter().find(|s| s.identity_key == key)
    }

    fn set_identity(&mut self, state: IdentityState) {
        match self.identities.iter_mut().find(|s| s.identity_key == state.identity_key) {
            Some(slot) => *slot = state,
            None => self.identities.push(state),
        }
    }

    fn delete_identity(&mut self, key: &str) -> bool {
        let before = self.identities.len();
        self.identities.retain(|s| s.identity_key != key);
        before != self.identities.len()
    }

    fn revision(&self, key: &str) -> u64 {
        *self.account_revisions.get(key).unwrap_or(&0)
    }

    fn bump_revision(&mut self, key: &str) {
        *self.account_revisions.entry(key.to_string()).or_insert(0) += 1;
    }

    fn pending_index(&self, key: &str) -> Option<usize> {
        self.pending.iter().position(|i| i.key == key)
    }
}

/// Per-provider diagnostics (`getDiagnostics().providers[]`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderDiagnostics {
    pub provider: String,
    pub configured: bool,
    pub active: bool,
    pub pending: usize,
    pub account_count: usize,
    pub retry_attempt: u32,
    pub retry_at: Option<String>,
    pub last_attempt_at: Option<String>,
    pub last_success_at: Option<String>,
    pub last_failure_code: Option<String>,
    pub last_failure_detail: Option<FailureRecord>,
}

/// `getDiagnostics()`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeDiagnostics {
    pub enabled: bool,
    pub active: usize,
    pub max_concurrency: usize,
    pub queued: usize,
    pub providers: Vec<ProviderDiagnostics>,
}

/// The limits runtime state machine.
pub struct LimitsRuntime {
    registry: Arc<Registry>,
    deps: RuntimeDeps,
    config: LimitsConfig,
    enabled: bool,
    refresh_mode: RefreshMode,
    refresh_ms: u64,
    /// Configured providers, in configured order.
    configured: Vec<String>,
    runtime_epoch: u64,
    stopped: bool,
    started: bool,
    demanded: bool,
    sequence: u64,
    dispatch_seq: u64,
    executor_active: usize,
    interval_at: Option<i64>,
    reset_timer: Option<(i64, ResetBoundary)>,
    urgency_timer: Option<(i64, UrgencyRefresh)>,
    last_scheduled_full_at: i64,
    burn: BurnState,
    lanes: HashMap<String, Lane>,
    provider_queue: VecDeque<String>,
    queued: HashSet<String>,
    attempted_reset_boundaries: HashSet<String>,
    snapshot: LimitsSummary,
    effects: Vec<Effect>,
    pump_needed: bool,
}

impl LimitsRuntime {
    /// `createLimitsRuntime(config, { autoStart: false })`: seeds retention
    /// from `config.previous_limits` and publishes the first snapshot. Call
    /// [`start`](Self::start) to begin polling.
    pub fn new(registry: Arc<Registry>, config: LimitsConfig, deps: RuntimeDeps) -> Self {
        let mut rt = LimitsRuntime {
            registry,
            deps,
            enabled: config.enabled,
            refresh_mode: config.refresh_mode,
            refresh_ms: config.refresh_mode.effective_refresh_ms(config.refresh_ms),
            configured: Vec::new(),
            config,
            runtime_epoch: 1,
            stopped: false,
            started: false,
            demanded: true,
            sequence: 0,
            dispatch_seq: 0,
            executor_active: 0,
            interval_at: None,
            reset_timer: None,
            urgency_timer: None,
            last_scheduled_full_at: 0,
            burn: BurnState::new(),
            lanes: HashMap::new(),
            provider_queue: VecDeque::new(),
            queued: HashSet::new(),
            attempted_reset_boundaries: HashSet::new(),
            snapshot: LimitsSummary::default(),
            effects: Vec::new(),
            pump_needed: false,
        };
        rt.configured = rt.registry.parse_providers(rt.config.providers.as_deref());
        rt.snapshot.refresh_ms = rt.refresh_ms;
        let seed: Vec<LimitProvider> = rt.config.previous_limits.take().map(|s| s.providers).unwrap_or_default();
        for row in seed {
            if !rt.configured.contains(&row.provider) {
                continue;
            }
            let provider = row.provider.clone();
            let identity_key = row_identity_key(&row);
            let at = row.updated_at.clone().unwrap_or_else(|| iso_from_ms(rt.now()));
            let lane = rt.lanes.entry(provider.clone()).or_insert_with(Lane::new);
            if row.status.is_transient() && (!row.windows.is_empty() || row.free_models.is_some()) {
                let mut good = row.clone();
                good.status = LimitStatus::Ok;
                lane.set_identity(IdentityState {
                    identity_key,
                    last_good: Some(good),
                    last_attempt: Some(Attempt { status: row.status.as_str().into(), at, row }),
                });
            } else {
                let status = row.status.as_str().to_string();
                rt.apply_attempt(&provider, &identity_key, row, &status, &at, None);
            }
        }
        rt.rebuild_snapshot(false);
        rt
    }

    fn now(&self) -> i64 {
        (self.deps.now)()
    }

    fn running(&self) -> bool {
        self.started && self.demanded && !self.stopped
    }

    fn is_configured(&self, provider: &str) -> bool {
        self.configured.iter().any(|p| p == provider)
    }

    /// Drain the effects produced since the last call.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    /// `getSnapshot()`.
    pub fn snapshot(&self) -> &LimitsSummary {
        &self.snapshot
    }

    pub fn refresh_ms(&self) -> u64 {
        self.refresh_ms
    }

    pub fn is_demanded(&self) -> bool {
        self.demanded
    }

    fn emit(&mut self, event: RuntimeEvent) {
        self.effects.push(Effect::Event(event));
    }

    fn active_probes(&self) -> Vec<ActiveProbe> {
        let mut probes: Vec<ActiveProbe> = self
            .lanes
            .iter()
            .filter_map(|(provider, lane)| {
                lane.active.as_ref().map(|a| ActiveProbe {
                    provider: provider.clone(),
                    account: a.intent.account_scoped.then(|| probe_account(&a.intent.scope)),
                })
            })
            .collect();
        probes.sort_by(|a, b| a.provider.cmp(&b.provider));
        probes
    }

    /// Every probe in flight (for row spinners).
    pub fn active(&self) -> Vec<ActiveProbe> {
        self.active_probes()
    }

    fn flush(&mut self) {
        while self.pump_needed {
            self.pump_needed = false;
            self.pump();
        }
    }

    // ---------------------------------------------------------------------
    // Intents and lanes
    // ---------------------------------------------------------------------

    fn finish_intent(&mut self, intent: &Intent, result: IntentResult) {
        if let Some(key) = &intent.burn_key {
            self.burn.in_flight.remove(key);
            self.schedule_urgency_timer();
        }
        self.effects.push(Effect::Settled { sequence: intent.sequence, result });
    }

    /// The sequence number of the most recently queued intent; a refresh
    /// that queued `n` intents numbered them `last_sequence() - n + 1 ..=`.
    pub fn last_sequence(&self) -> u64 {
        self.sequence
    }

    /// End the active dispatch of `provider` now (abort): its probe keeps
    /// running physically but its answer is fenced off.
    fn abort_active(&mut self, provider: &str, reason: &str) {
        let Some(lane) = self.lanes.get_mut(provider) else { return };
        let Some(active) = lane.active.take() else { return };
        active.cancel.cancel(reason);
        self.executor_active = self.executor_active.saturating_sub(1);
        let probe_reason = active.intent.reason.clone();
        self.finish_intent(&active.intent, IntentResult::superseded(reason));
        let probes = self.active_probes();
        self.emit(RuntimeEvent::ProbeFinish { provider: provider.into(), reason: probe_reason, probes });
        self.enqueue_provider(provider);
    }

    fn cancel_lane(&mut self, provider: &str, reason: &str) {
        let Some(lane) = self.lanes.get_mut(provider) else { return };
        lane.epoch += 1;
        let pending = std::mem::take(&mut lane.pending);
        self.abort_active(provider, reason);
        for intent in pending {
            self.finish_intent(&intent, IntentResult::superseded(reason));
        }
    }

    fn clear_retry_timer(&mut self, provider: &str) {
        if let Some(lane) = self.lanes.get_mut(provider) {
            lane.retry_timer_at = None;
        }
    }

    fn reset_retry_policy(&mut self, provider: &str) {
        if let Some(lane) = self.lanes.get_mut(provider) {
            lane.retry_timer_at = None;
            lane.retry_attempt = 0;
            lane.retry_not_before = 0;
            lane.retry_scope = None;
        }
    }

    fn schedule_retry_timer(&mut self, provider: &str) {
        self.clear_retry_timer(provider);
        let ok = self.deps.auto_retry
            && !self.stopped
            && self.enabled
            && self.is_configured(provider)
            && self.running_or_unstarted();
        let now = self.now();
        let Some(lane) = self.lanes.get_mut(provider) else { return };
        if !ok || lane.retry_scope.is_none() {
            return;
        }
        lane.retry_timer_at = Some(lane.retry_not_before.max(now));
    }

    /// Before `start()` the runtime still dispatches what it is asked to
    /// (one-shot collectors); once started it pauses without demand.
    fn running_or_unstarted(&self) -> bool {
        !self.started || self.demanded
    }

    fn enqueue_provider(&mut self, provider: &str) {
        let Some(lane) = self.lanes.get(provider) else { return };
        if lane.active.is_some() || lane.pending.is_empty() || self.queued.contains(provider) {
            return;
        }
        self.queued.insert(provider.to_string());
        self.provider_queue.push_back(provider.to_string());
        self.pump_needed = true;
    }

    fn next_intent(&mut self, provider: &str) -> Option<Intent> {
        let lane = self.lanes.get_mut(provider)?;
        let index = lane.pending.iter().enumerate().min_by_key(|(_, i)| i.sequence).map(|(i, _)| i)?;
        Some(lane.pending.remove(index))
    }

    fn pump(&mut self) {
        if self.stopped {
            return;
        }
        while self.executor_active < self.deps.max_concurrency.max(1) {
            let Some(provider) = self.provider_queue.pop_front() else { break };
            self.queued.remove(&provider);
            let ready = self.lanes.get(&provider).is_some_and(|l| l.active.is_none() && !l.pending.is_empty())
                && self.is_configured(&provider);
            if !ready {
                continue;
            }
            let Some(intent) = self.next_intent(&provider) else { continue };
            self.executor_active += 1;
            self.dispatch_intent(&provider, intent);
        }
    }

    fn physical_bound(&self, provider: &str) -> u64 {
        match &self.deps.physical_bound_ms {
            Some(f) => f(provider),
            None => DEFAULT_PROVIDER_PHYSICAL_BOUND_MS,
        }
    }

    fn dispatch_intent(&mut self, provider: &str, intent: Intent) {
        self.dispatch_seq += 1;
        let id = self.dispatch_seq;
        let previous_limits = self.provider_rows(provider);
        let deadline_ms = self.physical_bound(provider) + self.deps.cleanup_grace_ms;
        let now = self.now();
        let runtime_epoch = self.runtime_epoch;
        let lane = self.lanes.get_mut(provider).expect("lane exists");
        let dispatch = Dispatch {
            id,
            runtime_epoch,
            provider_epoch: lane.epoch,
            account_scoped: intent.account_scoped,
            scope: intent.scope.clone(),
            identity_key: intent.identity_key.clone(),
            account_revision: lane.revision(&intent.identity_key),
            account_revisions: lane.account_revisions.clone(),
            expected_identity_keys: lane.identities.iter().map(|s| s.identity_key.clone()).collect(),
            failures: Vec::new(),
            http_statuses: Vec::new(),
            network_codes: Vec::new(),
        };
        let cancel = CancelToken::new();
        let options = ProbeOptions {
            settings: self.config.settings.clone(),
            previous_limits,
            refresh_scope: intent.account_scoped.then(|| intent.scope.clone()),
            device_id: self.config.device_id.clone(),
        };
        let request = DispatchRequest {
            id,
            provider: provider.to_string(),
            options,
            scope: intent.scope.clone(),
            reason: intent.reason.clone(),
            cancel: cancel.clone(),
            deadline_ms,
        };
        let reason = intent.reason.clone();
        lane.active = Some(Active { intent, cancel, dispatch, deadline_at: now + deadline_ms as i64, deadline_ms });
        let probes = self.active_probes();
        self.emit(RuntimeEvent::ProbeStart { provider: provider.into(), reason, probes });
        self.effects.push(Effect::Dispatch(Box::new(request)));
    }

    /// The driver measured a longer physical bound (account count) for a
    /// running dispatch: move its deadline.
    pub fn probe_started(&mut self, id: u64, deadline_ms: u64) {
        let now = self.now();
        for lane in self.lanes.values_mut() {
            if let Some(active) = lane.active.as_mut().filter(|a| a.dispatch.id == id) {
                active.deadline_ms = deadline_ms;
                active.deadline_at = now + deadline_ms as i64;
            }
        }
    }

    /// A dispatch finished (or failed). Late answers of superseded
    /// dispatches are ignored.
    pub fn complete(&mut self, id: u64, outcome: ProbeOutcome) {
        let Some(provider) = self
            .lanes
            .iter()
            .find(|(_, l)| l.active.as_ref().is_some_and(|a| a.dispatch.id == id))
            .map(|(p, _)| p.clone())
        else {
            return;
        };
        let active = self.lanes.get_mut(&provider).and_then(|l| l.active.take()).expect("active dispatch");
        let Active { intent, mut dispatch, .. } = active;
        for f in outcome.observations.failures {
            add_failure_detail(&mut dispatch.failures, f);
        }
        dispatch.http_statuses = outcome.observations.http_statuses;
        dispatch.network_codes = outcome.observations.network_codes;
        let retry_after = outcome.observations.retry_after_ms;
        let settled = match outcome.rows {
            Ok(rows) => {
                let committed = self.commit_rows(&provider, &mut dispatch, rows, None);
                if let Some(committed) = &committed {
                    let status =
                        committed.iter().map(|r| r.status.as_str()).find(|s| is_retryable_status(s)).unwrap_or("");
                    self.apply_retry_policy(&provider, &intent, status.to_string(), retry_after);
                }
                IntentResult { superseded: committed.is_none(), ..IntentResult::default() }
            }
            Err(error) => {
                let committed = self.commit_rows(&provider, &mut dispatch, Vec::new(), Some(&error)).is_some();
                if committed {
                    let status = error.attempt_status();
                    let status = if is_retryable_status(&status) { status } else { String::new() };
                    self.apply_retry_policy(&provider, &intent, status, retry_after.or(error.retry_after_ms));
                }
                IntentResult { superseded: !committed, reason: String::new(), error: Some(error.message.clone()) }
            }
        };
        self.finish_intent(&intent, settled);
        self.executor_active = self.executor_active.saturating_sub(1);
        let probes = self.active_probes();
        self.emit(RuntimeEvent::ProbeFinish { provider: provider.clone(), reason: intent.reason.clone(), probes });
        self.enqueue_provider(&provider);
        self.pump_needed = true;
        self.flush();
    }

    fn apply_retry_policy(&mut self, provider: &str, intent: &Intent, status: String, retry_after: Option<f64>) {
        if status.is_empty() {
            self.reset_retry_policy(provider);
            return;
        }
        let draw = (self.deps.random)();
        let now = self.now();
        let (base, max) = (self.deps.retry_base_ms, self.deps.retry_max_ms);
        let Some(lane) = self.lanes.get_mut(provider) else { return };
        lane.retry_attempt += 1;
        let attempt = lane.retry_attempt;
        let delay = compute_retry_delay_ms(attempt, base, max, draw, retry_after);
        lane.retry_not_before = now + delay as i64;
        lane.retry_scope = Some(intent.scope.clone());
        self.schedule_retry_timer(provider);
        self.emit(RuntimeEvent::RetryScheduled {
            provider: provider.into(),
            attempt,
            delay_ms: delay,
            reason: status,
            retry_after: retry_after.is_some_and(|v| v > 0.0),
        });
    }

    // ---------------------------------------------------------------------
    // Retention and commit
    // ---------------------------------------------------------------------

    fn account_revision_current(&self, provider: &str, identity_key: &str, dispatch: &Dispatch) -> bool {
        let lane = self.lanes.get(provider);
        let current = lane.map(|l| l.revision(identity_key)).unwrap_or(0);
        current == *dispatch.account_revisions.get(identity_key).unwrap_or(&0)
    }

    /// `applyAttempt`: record one identity's attempt; a healthy reading
    /// becomes `lastGood`, a terminal failure drops it, a transient failure
    /// keeps it.
    fn apply_attempt(
        &mut self,
        provider: &str,
        identity_key: &str,
        mut row: LimitProvider,
        status: &str,
        at: &str,
        invalidated: Option<&HashSet<String>>,
    ) -> LimitProvider {
        let preserve = self.registry.get(provider).is_some_and(|p| p.preserve_transient_metadata());
        let lane = self.lanes.entry(provider.to_string()).or_insert_with(Lane::new);
        let mut existing = lane.identity(identity_key).cloned().unwrap_or(IdentityState {
            identity_key: identity_key.to_string(),
            last_good: None,
            last_attempt: None,
        });
        let mut status = status.to_string();
        if status == "ok" {
            let retained: Vec<_> = match (&existing.last_good, invalidated) {
                (Some(good), Some(invalid)) => good
                    .windows
                    .iter()
                    .filter(|w| !invalid.contains(&w.label) && !row.windows.iter().any(|c| c.label == w.label))
                    .cloned()
                    .collect(),
                _ => Vec::new(),
            };
            if let (false, Some(good)) = (retained.is_empty(), &existing.last_good) {
                // Row-level freshness only: keep cached windows visibly stale.
                status = "unavailable".into();
                row.status = LimitStatus::Unavailable;
                row.updated_at = good.updated_at.clone();
                if row.balance.is_none() && retained.iter().any(|w| w.is_credits()) {
                    row.balance = good.balance.clone();
                }
                let mut windows = retained;
                windows.append(&mut row.windows);
                row.windows = windows;
            }
            existing.last_good = Some(row.clone());
        } else if !is_transient(&status) {
            existing.last_good = None;
        } else if let (Some(good), Some(invalid)) = (existing.last_good.as_mut(), invalidated) {
            good.windows.retain(|w| !invalid.contains(&w.label));
        }
        if preserve && is_transient(&status) && row.account_key.is_empty() {
            let previous = existing.last_attempt.as_ref().map(|a| a.row.clone()).or_else(|| existing.last_good.clone());
            if let Some(prev) = previous {
                for (dst, src) in [
                    (&mut row.account_key, &prev.account_key),
                    (&mut row.account_name, &prev.account_name),
                    (&mut row.account_email, &prev.account_email),
                    (&mut row.account_label, &prev.account_label),
                    (&mut row.region, &prev.region),
                    (&mut row.source, &prev.source),
                    (&mut row.source_detail, &prev.source_detail),
                ] {
                    if dst.is_empty() && !src.is_empty() {
                        *dst = src.clone();
                    }
                }
            }
        }
        existing.last_attempt = Some(Attempt { status, at: at.to_string(), row: row.clone() });
        lane.set_identity(existing);
        row
    }

    fn matching_identity_keys(&self, provider: &str, scope: &RefreshScope) -> Vec<String> {
        let mut keys = vec![scope_identity_key(scope)];
        if let Some(lane) = self.lanes.get(provider) {
            for state in &lane.identities {
                let hit = state.last_good.as_ref().is_some_and(|r| row_matches_scope(r, scope))
                    || state.last_attempt.as_ref().is_some_and(|a| row_matches_scope(&a.row, scope));
                if hit && !keys.contains(&state.identity_key) {
                    keys.push(state.identity_key.clone());
                }
            }
        }
        keys
    }

    fn record_failure_detail(&mut self, provider: &str, dispatch: &Dispatch, at: &str, failed: bool) {
        let Some(lane) = self.lanes.get_mut(provider) else { return };
        lane.failure_detail = (failed || !dispatch.failures.is_empty()).then(|| FailureRecord {
            at: at.to_string(),
            failures: dispatch.failures.iter().take(MAX_FAILURE_DETAIL_ENTRIES).cloned().collect(),
            http_statuses: dispatch.http_statuses.iter().take(MAX_FAILURE_DETAIL_ENTRIES).copied().collect(),
            network_codes: dispatch.network_codes.iter().take(MAX_FAILURE_DETAIL_ENTRIES).cloned().collect(),
        });
    }

    fn normalize_row(provider: &str, input: &Value) -> Option<LimitProvider> {
        let mut v = input.clone();
        if let Some(obj) = v.as_object_mut() {
            obj.insert("provider".into(), json!(provider));
        }
        normalize_limit_provider(&v)
    }

    fn base_row(provider: &str, source: &str) -> LimitProvider {
        Self::normalize_row(provider, &json!({ "source": source }))
            .unwrap_or_else(|| LimitProvider::status_row(provider, LimitStatus::Unavailable, None))
    }

    /// `commitRows`: `None` when a fence rejects the dispatch.
    fn commit_rows(
        &mut self,
        provider: &str,
        dispatch: &mut Dispatch,
        raw_rows: Vec<Value>,
        error: Option<&ProbeError>,
    ) -> Option<Vec<LimitProvider>> {
        if self.stopped
            || self.runtime_epoch != dispatch.runtime_epoch
            || !self.enabled
            || !self.is_configured(provider)
        {
            return None;
        }
        let lane = self.lanes.get(provider)?;
        if lane.epoch != dispatch.provider_epoch {
            return None;
        }
        if dispatch.account_scoped && lane.revision(&dispatch.identity_key) != dispatch.account_revision {
            return None;
        }
        let attempt_at = iso_from_ms(self.now());
        let anon = anonymous_key(provider);

        let expected: Vec<String> = dispatch
            .expected_identity_keys
            .iter()
            .filter(|key| {
                !dispatch.account_scoped
                    || lane.identity(key).is_some_and(|s| {
                        s.last_good
                            .as_ref()
                            .or(s.last_attempt.as_ref().map(|a| &a.row))
                            .is_some_and(|r| row_matches_scope(r, &dispatch.scope))
                    })
            })
            .cloned()
            .collect();

        if let Some(error) = error {
            let status = error.attempt_status();
            let targets: Vec<String> = if !expected.is_empty() {
                expected.clone()
            } else if dispatch.account_scoped {
                vec![dispatch.identity_key.clone()]
            } else {
                vec![anon.clone()]
            };
            for key in targets {
                if !self.account_revision_current(provider, &key, dispatch) {
                    continue;
                }
                let row = Self::base_row(provider, &dispatch.scope.source);
                self.apply_attempt(provider, &key, row, &status, &attempt_at, None);
            }
            add_failure_detail(&mut dispatch.failures, failure_detail(&error.facts(), "", ""));
            self.record_failure_detail(provider, dispatch, &attempt_at, true);
            self.rebuild_snapshot(true);
            return Some(Vec::new());
        }

        let removals: Vec<&Value> = raw_rows.iter().filter(|r| r.get("removed") == Some(&Value::Bool(true))).collect();
        let mut cache_invalidations: HashMap<String, HashSet<String>> = HashMap::new();
        let mut normalized: Vec<(LimitProvider, &Value)> = Vec::new();
        for input in raw_rows.iter().filter(|r| r.get("removed") != Some(&Value::Bool(true))) {
            let Some(row) = Self::normalize_row(provider, input) else { continue };
            if !row.account_key.is_empty()
                && let Some(Value::Array(labels)) = input.get("invalidateCachedWindowLabels")
            {
                cache_invalidations.insert(
                    row_identity_key(&row),
                    labels.iter().filter_map(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string).collect(),
                );
            }
            normalized.push((row, input));
        }

        let generic_terminal = normalized.len() == 1
            && row_identity_key(&normalized[0].0) == anon
            && !normalized[0].0.status.is_transient()
            && normalized[0].0.status != LimitStatus::Ok;
        let has_account_or_reading = |s: &IdentityState| {
            let row = s.last_good.as_ref().or(s.last_attempt.as_ref().map(|a| &a.row));
            row.is_some_and(|r| row_identity_descriptor(r).is_some() || !r.windows.is_empty() || r.balance.is_some())
        };
        let mut removed_identity = false;
        let mut represented: BTreeSet<String> = BTreeSet::new();
        let mut committed: Vec<LimitProvider> = Vec::new();
        if generic_terminal && !dispatch.account_scoped {
            // Recreating an empty provider status does not retire any quota.
            let lane = self.lanes.get_mut(provider)?;
            removed_identity = lane.identities.iter().any(has_account_or_reading);
            lane.identities.clear();
        }

        let mut remove_anonymous = false;
        let mut replacement_removals: Vec<&Value> = Vec::new();
        for removal in removals {
            let Some(removal_row) = Self::normalize_row(provider, removal) else { continue };
            let identity_key = row_identity_key(&removal_row);
            if removal.get("replacementAccount").is_some_and(|v| v.is_object()) {
                replacement_removals.push(removal);
                continue;
            }
            if identity_key == anon {
                if removal_row.source.is_empty() {
                    remove_anonymous = true;
                    continue;
                }
                let previous_source = self.lanes.get(provider).and_then(|l| l.identity(&identity_key)).and_then(|s| {
                    s.last_good.as_ref().or(s.last_attempt.as_ref().map(|a| &a.row)).map(|r| r.source.clone())
                });
                if dispatch.account_scoped || previous_source.as_deref() != Some(removal_row.source.as_str()) {
                    continue;
                }
            }
            if dispatch.account_scoped
                && identity_key != dispatch.identity_key
                && !row_matches_scope(&removal_row, &dispatch.scope)
            {
                continue;
            }
            if !self.account_revision_current(provider, &identity_key, dispatch) {
                continue;
            }
            represented.insert(identity_key.clone());
            removed_identity = self.lanes.get_mut(provider)?.delete_identity(&identity_key) || removed_identity;
        }

        let accept = self.registry.get(provider).cloned();
        for (row, raw) in normalized {
            let mut identity_key = row_identity_key(&row);
            if identity_key == anon && dispatch.account_scoped {
                identity_key = dispatch.identity_key.clone();
            }
            if !self.account_revision_current(provider, &identity_key, dispatch) {
                continue;
            }
            if dispatch.account_scoped && identity_key != dispatch.identity_key {
                identity_key = dispatch.identity_key.clone();
            }
            if identity_key == anon && row.status.is_transient() && !expected.is_empty() {
                for key in &expected {
                    if !self.account_revision_current(provider, key, dispatch) {
                        continue;
                    }
                    represented.insert(key.clone());
                    let status = row.status.as_str().to_string();
                    let committed_row = self.apply_attempt(provider, key, row.clone(), &status, &attempt_at, None);
                    committed.push(committed_row);
                }
                continue;
            }
            represented.insert(identity_key.clone());
            let invalid = cache_invalidations.get(&row_identity_key(&row)).cloned();
            let status = row.status.as_str().to_string();
            let committed_row =
                self.apply_attempt(provider, &identity_key, row.clone(), &status, &attempt_at, invalid.as_ref());
            // An answer that dropped windows still on screen is published as
            // stale `unavailable`.
            if row.status == LimitStatus::Ok && committed_row.status != LimitStatus::Ok {
                add_failure_detail(&mut dispatch.failures, FailureDetail::kind("stale-windows"));
            }
            if committed_row.status == LimitStatus::Ok {
                self.burn.mark_probe_success(&committed_row);
                if row_identity_key(&committed_row) == identity_key
                    && let Some(p) = &accept
                {
                    p.commit_accepted_reading(raw, &committed_row, &self.deps.runtime_state);
                }
            }
            committed.push(committed_row);
        }

        // Retire anonymous state only after its healthy replacement commits.
        if remove_anonymous
            && !dispatch.account_scoped
            && committed.iter().any(|r| r.status == LimitStatus::Ok)
            && self.account_revision_current(provider, &anon, dispatch)
        {
            represented.insert(anon.clone());
            removed_identity = self.lanes.get_mut(provider)?.delete_identity(&anon) || removed_identity;
        }

        for removal in replacement_removals {
            let Some(removal_row) = Self::normalize_row(provider, removal) else { continue };
            let identity_key = row_identity_key(&removal_row);
            let Some(replacement) = removal.get("replacementAccount").and_then(|r| Self::normalize_row(provider, r))
            else {
                continue;
            };
            let replacement_key = row_identity_key(&replacement);
            if dispatch.account_scoped || !self.account_revision_current(provider, &identity_key, dispatch) {
                continue;
            }
            if !committed.iter().any(|r| r.status == LimitStatus::Ok && row_identity_key(r) == replacement_key) {
                continue;
            }
            if committed.iter().any(|r| r.status == LimitStatus::Ok && row_identity_key(r) == identity_key) {
                continue;
            }
            represented.insert(identity_key.clone());
            removed_identity = self.lanes.get_mut(provider)?.delete_identity(&identity_key) || removed_identity;
        }

        if !dispatch.account_scoped && !generic_terminal {
            for key in &expected {
                if represented.contains(key) || !self.account_revision_current(provider, key, dispatch) {
                    continue;
                }
                let row = Self::base_row(provider, "");
                self.apply_attempt(provider, key, row, "unavailable", &attempt_at, None);
                add_failure_detail(&mut dispatch.failures, FailureDetail::kind("not-returned"));
            }
        }
        let failed = committed.iter().any(|r| !non_failure(r.status))
            || dispatch.failures.iter().any(|f| f.kind == "not-returned");
        self.record_failure_detail(provider, dispatch, &attempt_at, failed);
        self.rebuild_snapshot(!removed_identity);
        Some(committed)
    }

    // ---------------------------------------------------------------------
    // Snapshot
    // ---------------------------------------------------------------------

    /// `providerRows`: the published rows of one provider, account-slot
    /// ordered and labelled.
    fn provider_rows(&self, provider: &str) -> Vec<LimitProvider> {
        let Some(lane) = self.lanes.get(provider) else { return Vec::new() };
        let mut rows: Vec<LimitProvider> = Vec::new();
        for state in &lane.identities {
            let Some(attempt) = &state.last_attempt else { continue };
            let status = public_attempt_status(&attempt.status);
            let row = match &state.last_good {
                Some(good) => {
                    let mut r = good.clone();
                    r.status = status;
                    r.renormalized()
                }
                None => {
                    let mut r = attempt.row.clone();
                    r.provider = provider.to_string();
                    r.status = status;
                    r.updated_at = Some(attempt.at.clone());
                    r.windows.clear();
                    r.renormalized()
                }
            };
            rows.push(row);
        }
        let Some(entry) = self.registry.get(provider) else { return rows };
        let decl = entry.declaration();
        if !decl.account_slots {
            return rows;
        }
        let settings = &self.config.settings;
        let default_values = default_account_values(decl, settings, &self.deps.env);
        let current = self
            .deps
            .runtime_state
            .get(&format!("account-slot:{provider}:default:{}", account_values_fingerprint(&default_values)))
            .and_then(|v| v.get("accountKey").and_then(Value::as_str).map(str::to_string));

        struct OwnerSlot {
            account_key: String,
            aliases: Vec<String>,
            label: String,
            enabled: bool,
            environment: bool,
        }
        let saved: Vec<OwnerSlot> = saved_slots(decl, settings)
            .into_iter()
            .map(|s| OwnerSlot {
                account_key: if s.account_key.is_empty() {
                    hash_key(&[provider, "account-slot", &format!("slot:{}", s.id)])
                } else {
                    s.account_key
                },
                aliases: s.account_key_aliases,
                label: s.label,
                enabled: s.enabled,
                environment: false,
            })
            .collect();
        let ambient_meta: Vec<_> =
            normalize_ambient_accounts(decl, settings.get(&decl.ambient_accounts_key())).into_values().collect();
        let environment_order =
            settings.get(&decl.default_identity_key()).and_then(|v| v.get("order")).and_then(Value::as_f64);
        let environment = current.as_ref().map(|_| {
            environment_order
                .or_else(|| (!decl.discovered_accounts).then_some((saved.len() + ambient_meta.len()) as f64))
        });
        let order =
            order_account_rows(saved.len(), &ambient_meta.iter().map(|m| m.order).collect::<Vec<_>>(), environment);
        let slots: Vec<OwnerSlot> = order
            .into_iter()
            .map(|origin| match origin {
                RowOrigin::Saved(i) => OwnerSlot {
                    account_key: saved[i].account_key.clone(),
                    aliases: saved[i].aliases.clone(),
                    label: saved[i].label.clone(),
                    enabled: saved[i].enabled,
                    environment: false,
                },
                RowOrigin::Ambient(i) => OwnerSlot {
                    account_key: ambient_meta[i].account_key.clone(),
                    aliases: ambient_meta[i].account_key_aliases.clone(),
                    label: ambient_meta[i].label.clone(),
                    enabled: ambient_meta[i].enabled,
                    environment: false,
                },
                RowOrigin::Environment => OwnerSlot {
                    account_key: current.clone().unwrap_or_default(),
                    aliases: Vec::new(),
                    label: String::new(),
                    enabled: true,
                    environment: true,
                },
            })
            .filter(|s| s.enabled)
            .collect();
        let owner = |row: &LimitProvider| -> Option<usize> {
            slots.iter().position(|s| s.account_key == row.account_key).or_else(|| {
                if current.as_deref() == Some(row.account_key.as_str()) {
                    None
                } else {
                    slots.iter().position(|s| s.aliases.contains(&row.account_key))
                }
            })
        };
        for row in rows.iter_mut() {
            if let Some(i) = owner(row)
                && !slots[i].environment
            {
                // Labels are local metadata; a slot's local name is its
                // accountName, the provider's accountLabel is untouched.
                if !slots[i].label.is_empty() {
                    row.account_name = slots[i].label.clone();
                } else {
                    let native = self
                        .deps
                        .runtime_state
                        .get(&format!("account-name:{provider}:{}", row.account_key))
                        .and_then(|v| v.as_str().map(str::to_string))
                        .filter(|s| !s.is_empty());
                    row.account_name = native.unwrap_or_default();
                }
            }
        }
        rows.sort_by_key(|r| owner(r).unwrap_or(slots.len()));
        rows
    }

    fn multi_account_providers(&self) -> Vec<String> {
        provider_ids()
            .filter(|id| self.is_configured(id))
            .filter(|id| {
                self.registry.get(id).is_some_and(|p| {
                    let decl = p.declaration();
                    if !decl.account_slots {
                        return false;
                    }
                    let discovered = if decl.discovered_accounts {
                        let ctx = crate::provider::ProbeContext::offline(self.deps.env.clone());
                        p.discovered_accounts(&self.deps.env, &ctx).map_err(|_| ())
                    } else {
                        Ok(Vec::new())
                    };
                    has_multiple_accounts(decl, &self.config.settings, &self.deps.env, discovered)
                })
            })
            .map(str::to_string)
            .collect()
    }

    /// `rebuildSnapshot`.
    fn rebuild_snapshot(&mut self, defer_upload: bool) {
        let mut providers = Vec::new();
        let live = self.enabled && !self.stopped;
        if live {
            for p in self.configured.clone() {
                providers.extend(self.provider_rows(&p));
            }
        }
        let now = self.now();
        self.snapshot = LimitsSummary {
            multi_account_providers: if live { self.multi_account_providers() } else { Vec::new() },
            updated_at: Some(iso_from_ms(now)),
            refresh_ms: self.refresh_ms,
            providers,
        };
        prune_attempted_reset_boundaries(&self.snapshot, &mut self.attempted_reset_boundaries);
        // Only sample once actually polling: a seed can be arbitrarily old.
        if self.running() {
            self.burn.record_sample(&self.snapshot, now);
            self.burn.prune(&self.snapshot);
        }
        self.schedule_reset_timer();
        self.schedule_urgency_timer();
        self.effects.push(Effect::Update { snapshot: self.snapshot.clone(), defer_upload });
    }

    // ---------------------------------------------------------------------
    // Timers
    // ---------------------------------------------------------------------

    fn can_refresh_scheduled_scope(&self, scope: &RefreshScope) -> bool {
        if !self.is_configured(&scope.provider) {
            return false;
        }
        if [&scope.account_key, &scope.account_email, &scope.account_name].iter().any(|v| !v.trim().is_empty()) {
            return true;
        }
        self.snapshot.providers.iter().filter(|r| r.provider == scope.provider).count() <= 1
    }

    fn schedule_reset_timer(&mut self) {
        self.reset_timer = None;
        if !self.running() || !self.enabled {
            return;
        }
        let now = self.now();
        if let Some(next) = next_reset_boundary(&self.snapshot, now, &self.attempted_reset_boundaries) {
            self.reset_timer = Some((now + next.delay_ms, next));
        }
    }

    fn fire_reset_timer(&mut self, next: ResetBoundary) {
        self.attempted_reset_boundaries.extend(next.keys.iter().cloned());
        let mut seen = Vec::new();
        for scope in next.scopes.iter().map(normalized_scope) {
            if seen.contains(&scope) {
                continue;
            }
            seen.push(scope.clone());
            if self.can_refresh_scheduled_scope(&scope) {
                self.queue_scope(&scope, "reset-boundary", None);
            }
        }
        self.schedule_reset_timer();
    }

    /// `urgencyScopeCovered`.
    fn urgency_scope_covered(&self, scope: &RefreshScope) -> bool {
        let Some(lane) = self.lanes.get(&scope.provider) else { return false };
        let active = lane.active.as_ref().map(|a| &a.intent);
        if !is_account_scope(scope) {
            return active.is_some() || !lane.pending.is_empty();
        }
        if active.is_some_and(|a| !a.account_scoped) {
            return true;
        }
        if lane.pending_index(&anonymous_key(&scope.provider)).is_some() {
            return true;
        }
        let matches = |intent: &Intent| scope_matches_scope(scope, &intent.scope);
        if active.is_some_and(|a| a.account_scoped && matches(a)) {
            return true;
        }
        lane.pending.iter().any(matches)
    }

    fn schedule_urgency_timer(&mut self) {
        self.urgency_timer = None;
        if !self.running() || !self.enabled || self.refresh_mode != RefreshMode::Adaptive {
            return;
        }
        let now = self.now();
        if let Some(due) = next_urgency_refresh(
            &self.snapshot,
            &self.burn,
            now,
            self.refresh_ms as i64,
            URGENCY_FLOOR_MS,
            URGENCY_SAMPLES_AHEAD,
        ) {
            self.urgency_timer = Some((now + due.delay_ms, due));
        }
    }

    fn fire_urgency_timer(&mut self, due: UrgencyRefresh) {
        let now = self.now();
        self.burn.record_attempt(due.keys.iter(), now);
        for (index, input) in due.scopes.iter().enumerate() {
            let scope = normalized_scope(input);
            if !self.can_refresh_scheduled_scope(&scope) || self.urgency_scope_covered(&scope) {
                continue;
            }
            let key = due.keys[index].clone();
            self.burn.in_flight.insert(key.clone());
            let result = self.queue_scope(&scope, "burn-rate", Some(key.clone()));
            if result != QueueResult::Queued {
                self.burn.in_flight.remove(&key);
            }
        }
        self.schedule_urgency_timer();
    }

    fn schedule_interval(&mut self, delay_ms: u64) {
        self.interval_at = None;
        if !self.running() || !self.enabled {
            return;
        }
        self.interval_at = Some(self.now() + delay_ms as i64);
    }

    fn run_scheduled_full_refresh(&mut self) {
        if !self.running() || !self.enabled {
            return;
        }
        self.last_scheduled_full_at = self.now();
        self.refresh_all("interval");
        self.schedule_interval(self.refresh_ms);
    }

    /// The earliest timer, in epoch ms (the driver sleeps until then).
    pub fn next_deadline(&self) -> Option<i64> {
        let mut at: Vec<i64> = Vec::new();
        at.extend(self.interval_at);
        at.extend(self.reset_timer.as_ref().map(|t| t.0));
        at.extend(self.urgency_timer.as_ref().map(|t| t.0));
        for lane in self.lanes.values() {
            at.extend(lane.retry_timer_at);
            at.extend(lane.active.as_ref().map(|a| a.deadline_at));
        }
        at.into_iter().min()
    }

    /// Fire every timer due at the current clock.
    pub fn fire_due(&mut self) {
        loop {
            let now = self.now();
            let Some(at) = self.next_deadline() else { break };
            if at > now {
                break;
            }
            self.fire_one(now);
            self.flush();
        }
    }

    fn fire_one(&mut self, now: i64) {
        // Probe deadlines first: they free executor slots.
        let expired = self.lanes.values().find_map(|l| {
            l.active.as_ref().filter(|a| a.deadline_at <= now).map(|a| (a.dispatch.id, a.deadline_ms, a.cancel.clone()))
        });
        if let Some((id, deadline_ms, cancel)) = expired {
            cancel.cancel("deadline");
            self.complete(id, ProbeOutcome::error(ProbeError::probe_timeout(deadline_ms)));
            return;
        }
        let retry = self.lanes.iter().find(|(_, l)| l.retry_timer_at.is_some_and(|t| t <= now)).map(|(p, _)| p.clone());
        if let Some(provider) = retry {
            let ok = !self.stopped && self.enabled && self.is_configured(&provider);
            let lane = self.lanes.get_mut(&provider).expect("lane");
            lane.retry_timer_at = None;
            if !ok {
                return;
            }
            lane.retry_not_before = 0;
            if let Some(scope) = lane.retry_scope.clone() {
                self.queue_scope(&scope, "retry", None);
            }
            return;
        }
        if self.interval_at.is_some_and(|t| t <= now) {
            self.interval_at = None;
            self.run_scheduled_full_refresh();
            return;
        }
        if self.reset_timer.as_ref().is_some_and(|t| t.0 <= now) {
            let (_, next) = self.reset_timer.take().expect("reset timer");
            self.fire_reset_timer(next);
            return;
        }
        if self.urgency_timer.as_ref().is_some_and(|t| t.0 <= now) {
            let (_, due) = self.urgency_timer.take().expect("urgency timer");
            self.fire_urgency_timer(due);
        }
    }

    // ---------------------------------------------------------------------
    // Commands
    // ---------------------------------------------------------------------

    fn queue_scope(&mut self, scope: &RefreshScope, reason: &str, burn_key: Option<String>) -> QueueResult {
        let provider = scope.provider.trim().to_lowercase();
        if provider.is_empty() || self.stopped || !self.enabled || !self.is_configured(&provider) {
            return QueueResult::Disabled;
        }
        if !self.running_or_unstarted() {
            return QueueResult::Paused;
        }
        self.lanes.entry(provider.clone()).or_insert_with(Lane::new);
        let now = self.now();
        if bypasses_cooldown(reason) {
            self.reset_retry_policy(&provider);
        } else if self.lanes[&provider].retry_not_before > now {
            self.schedule_retry_timer(&provider);
            return QueueResult::Deferred {
                provider: provider.clone(),
                retry_at: iso_from_ms(self.lanes[&provider].retry_not_before),
            };
        }
        let account_scoped = is_account_scope(scope);
        let identity_key = scope_identity_key(scope);
        let key = if account_scoped { identity_key.clone() } else { anonymous_key(&provider) };
        if account_scoped {
            let lane = self.lanes.get_mut(&provider).expect("lane");
            lane.bump_revision(&identity_key);
            if lane.active.as_ref().is_some_and(|a| a.intent.key == key) {
                self.abort_active(&provider, "superseded");
            }
        } else {
            let lane = self.lanes.get_mut(&provider).expect("lane");
            lane.epoch += 1;
            let pending = std::mem::take(&mut lane.pending);
            self.abort_active(&provider, "superseded");
            for intent in pending {
                self.finish_intent(&intent, IntentResult::superseded("provider-wide"));
            }
        }
        let lane = self.lanes.get_mut(&provider).expect("lane");
        if let Some(index) = lane.pending_index(&key) {
            let previous = lane.pending.remove(index);
            self.finish_intent(&previous, IntentResult::superseded("superseded"));
        }
        self.sequence += 1;
        let mut scope = scope.clone();
        scope.provider = provider.clone();
        let intent = Intent {
            sequence: self.sequence,
            key,
            identity_key,
            account_scoped,
            scope,
            reason: reason.to_string(),
            burn_key,
        };
        self.lanes.get_mut(&provider).expect("lane").pending.push(intent);
        self.enqueue_provider(&provider);
        QueueResult::Queued
    }

    fn refresh_all(&mut self, reason: &str) -> Vec<QueueResult> {
        self.configured.clone().iter().map(|p| self.queue_scope(&RefreshScope::provider(p), reason, None)).collect()
    }

    /// `refresh(scope, reason)`: a provider (or account) scope, or every
    /// configured provider for an empty provider. A manual full refresh
    /// restarts the interval.
    pub fn refresh(&mut self, scope: &RefreshScope, reason: &str) -> Vec<QueueResult> {
        let normalized = normalized_scope(scope);
        let result = if !normalized.provider.is_empty() {
            vec![self.queue_scope(&normalized, reason, None)]
        } else {
            if reason == "manual" && self.running() && self.enabled {
                self.last_scheduled_full_at = self.now();
                self.schedule_interval(self.refresh_ms);
            }
            self.refresh_all(reason)
        };
        self.flush();
        result
    }

    /// `clear(scope, reason)`: forget a provider's (or one account's)
    /// identities and fence its in-flight work.
    pub fn clear(&mut self, scope: &RefreshScope, reason: &str) {
        let normalized = normalized_scope(scope);
        let providers: Vec<String> =
            if normalized.provider.is_empty() { self.configured.clone() } else { vec![normalized.provider.clone()] };
        for provider in providers {
            if !self.lanes.contains_key(&provider) {
                continue;
            }
            if !is_account_scope(&normalized) {
                self.cancel_lane(&provider, reason);
                self.reset_retry_policy(&provider);
                let lane = self.lanes.get_mut(&provider).expect("lane");
                lane.identities.clear();
                lane.account_revisions.clear();
                continue;
            }
            let keys = self.matching_identity_keys(&provider, &normalized);
            self.reset_retry_policy(&provider);
            let mut settled = Vec::new();
            let lane = self.lanes.get_mut(&provider).expect("lane");
            for key in &keys {
                lane.bump_revision(key);
                lane.delete_identity(key);
                if let Some(index) = lane.pending_index(key) {
                    settled.push(lane.pending.remove(index));
                }
            }
            let abort = lane.active.as_ref().is_some_and(|a| keys.contains(&a.intent.identity_key));
            for intent in settled {
                self.finish_intent(&intent, IntentResult::superseded(reason));
            }
            if abort {
                self.abort_active(&provider, reason);
            }
        }
        self.rebuild_snapshot(false);
        self.flush();
    }

    /// `reconfigure(next)`: apply new settings; added providers and a
    /// re-enable refresh at once, a changed interval reschedules.
    pub fn reconfigure(&mut self, next: LimitsConfig) {
        let previous_enabled = self.enabled;
        let previous_refresh_ms = self.refresh_ms;
        let previous_providers = self.configured.clone();
        let mut next = next;
        next.previous_limits = None;
        self.config = next;
        self.enabled = self.config.enabled;
        self.refresh_mode = self.config.refresh_mode;
        self.refresh_ms = self.refresh_mode.effective_refresh_ms(self.config.refresh_ms);
        self.configured = self.registry.parse_providers(self.config.providers.as_deref());

        for provider in &previous_providers {
            if self.is_configured(provider) {
                continue;
            }
            if self.lanes.contains_key(provider) {
                self.cancel_lane(provider, "provider removed");
                self.reset_retry_policy(provider);
            }
            self.lanes.remove(provider);
        }

        if !self.enabled {
            self.interval_at = None;
            self.urgency_timer = None;
            self.reset_timer = None;
            for provider in self.lanes.keys().cloned().collect::<Vec<_>>() {
                self.cancel_lane(&provider, "limits disabled");
                self.reset_retry_policy(&provider);
                if let Some(lane) = self.lanes.get_mut(&provider) {
                    lane.identities.clear();
                }
            }
            self.rebuild_snapshot(false);
            self.flush();
            return;
        }

        if !previous_enabled {
            for p in self.configured.clone() {
                self.queue_scope(&RefreshScope::provider(&p), "enabled", None);
            }
            self.last_scheduled_full_at = self.now();
        } else {
            for p in self.configured.clone() {
                if !previous_providers.contains(&p) {
                    self.queue_scope(&RefreshScope::provider(&p), "provider-added", None);
                }
            }
        }

        if self.running() {
            let now = self.now();
            let elapsed =
                if self.last_scheduled_full_at > 0 { (now - self.last_scheduled_full_at).max(0) as u64 } else { 0 };
            if self.refresh_ms != previous_refresh_ms && self.last_scheduled_full_at > 0 && elapsed >= self.refresh_ms {
                self.run_scheduled_full_refresh();
            } else {
                let delay = if self.last_scheduled_full_at > 0 {
                    self.refresh_ms.saturating_sub(elapsed)
                } else {
                    self.refresh_ms
                };
                self.schedule_interval(delay);
            }
        }
        self.rebuild_snapshot(false);
        self.flush();
    }

    /// `start()`: a startup refresh and the interval schedule.
    pub fn start(&mut self) {
        if self.started || self.stopped {
            return;
        }
        self.started = true;
        if !self.enabled || !self.demanded {
            return;
        }
        self.begin_polling("startup");
    }

    fn begin_polling(&mut self, reason: &str) {
        self.last_scheduled_full_at = self.now();
        self.refresh_all(reason);
        self.schedule_interval(self.refresh_ms);
        self.schedule_reset_timer();
        self.schedule_urgency_timer();
        self.flush();
    }

    /// Demand gate (upstream's `limitsDemand`): limits are polled only while
    /// a surface shows them. Without demand every timer stops and in-flight
    /// probes are fenced; retained readings stay. Regaining demand resumes:
    /// immediately when the last full refresh is older than the interval (or
    /// a configured provider has never answered), else when it falls due.
    pub fn set_demand(&mut self, demanded: bool) {
        if self.demanded == demanded {
            return;
        }
        self.demanded = demanded;
        if self.stopped || !self.started {
            return;
        }
        if !demanded {
            self.interval_at = None;
            self.reset_timer = None;
            self.urgency_timer = None;
            for provider in self.lanes.keys().cloned().collect::<Vec<_>>() {
                self.cancel_lane(&provider, "no demand");
                self.reset_retry_policy(&provider);
            }
            self.provider_queue.clear();
            self.queued.clear();
            return;
        }
        if !self.enabled {
            return;
        }
        let now = self.now();
        let elapsed = (now - self.last_scheduled_full_at).max(0) as u64;
        let unseen = self.configured.iter().any(|p| self.lanes.get(p).is_none_or(|l| l.identities.is_empty()));
        if self.last_scheduled_full_at == 0 || elapsed >= self.refresh_ms || unseen {
            self.begin_polling("startup");
        } else {
            self.schedule_interval(self.refresh_ms - elapsed);
            self.schedule_reset_timer();
            self.schedule_urgency_timer();
        }
    }

    /// `stop()`.
    pub fn stop(&mut self) {
        if self.stopped {
            return;
        }
        self.stopped = true;
        self.runtime_epoch += 1;
        self.interval_at = None;
        self.urgency_timer = None;
        self.reset_timer = None;
        for provider in self.lanes.keys().cloned().collect::<Vec<_>>() {
            self.cancel_lane(&provider, "runtime stopped");
            self.reset_retry_policy(&provider);
        }
        self.provider_queue.clear();
        self.queued.clear();
    }

    /// `getDiagnostics()`.
    pub fn diagnostics(&self) -> RuntimeDiagnostics {
        let providers = self
            .configured
            .iter()
            .map(|provider| {
                let lane = self.lanes.get(provider);
                let identities: &[IdentityState] = lane.map(|l| l.identities.as_slice()).unwrap_or(&[]);
                let attempts: Vec<&Attempt> = identities.iter().filter_map(|s| s.last_attempt.as_ref()).collect();
                let last_attempt_at = attempts.iter().map(|a| a.at.clone()).max();
                let last_success_at = identities
                    .iter()
                    .filter_map(|s| s.last_good.as_ref().and_then(|g| g.updated_at.clone()))
                    .max()
                    .or_else(|| {
                        attempts
                            .iter()
                            .filter(|a| public_attempt_status(&a.status) == LimitStatus::Ok)
                            .map(|a| a.at.clone())
                            .max()
                    });
                let last_failure = attempts
                    .iter()
                    .filter(|a| public_attempt_status(&a.status) != LimitStatus::Ok)
                    .max_by(|a, b| a.at.cmp(&b.at));
                ProviderDiagnostics {
                    provider: provider.clone(),
                    configured: true,
                    active: lane.is_some_and(|l| l.active.is_some()),
                    pending: lane.map(|l| l.pending.len()).unwrap_or(0),
                    account_count: identities.len(),
                    retry_attempt: lane.map(|l| l.retry_attempt).unwrap_or(0),
                    retry_at: lane.filter(|l| l.retry_not_before > 0).map(|l| iso_from_ms(l.retry_not_before)),
                    last_attempt_at,
                    last_success_at,
                    last_failure_code: last_failure.map(|a| public_attempt_status(&a.status).as_str().to_string()),
                    last_failure_detail: lane.and_then(|l| l.failure_detail.clone()),
                }
            })
            .collect();
        RuntimeDiagnostics {
            enabled: self.enabled,
            active: self.executor_active,
            max_concurrency: self.deps.max_concurrency,
            queued: self.provider_queue.len(),
            providers,
        }
    }
}

/// `rowMatchesScope(a, b)` with a scope standing in for the row: `b`'s
/// identity field read off `a` (a managed id never matches a row).
fn scope_matches_scope(a: &RefreshScope, b: &RefreshScope) -> bool {
    use tm_core::limits::scope::IdentityField;
    let Some(d) = identity_descriptor(b) else { return false };
    let value = match d.field {
        IdentityField::AccountKey => &a.account_key,
        IdentityField::Id => return false,
        IdentityField::Email => &a.account_email,
        IdentityField::Name => &a.account_name,
        IdentityField::Label => &a.account_label,
    };
    let region_ok =
        b.provider != "alibaba" || b.region.trim().is_empty() || a.region.trim().eq_ignore_ascii_case(b.region.trim());
    value.trim().to_lowercase() == d.value && region_ok
}

#[cfg(test)]
#[path = "runtime_tests.rs"]
mod tests;
