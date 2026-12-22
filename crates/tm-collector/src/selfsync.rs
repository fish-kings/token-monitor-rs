//! Self-synced clients: the shared throttle, the source-event catch-up queue,
//! and the Cursor / Amp sync runs.
//!
//! Ports upstream `src/shared/selfSyncThrottle.js`,
//! `providers/cursor/selfSync.js` + the sync half of `providers/cursor/auth.js`,
//! `providers/amp/selfSync.js`, and the Amp import bookkeeping in
//! `collector.js` (`startAmpImport`, `ampCacheMarker`, the loop's follow-up).
//!
//! Contract (architecture.md "Self-sync"): one process-wide throttle
//! ([`SelfSyncThrottle::global`]) survives collector rebuilds; the catch-up
//! queue is per collector. `force`, `source` and `todayOnly` are independent.
//! Cancellation during replacement rolls the attempt back and is not a
//! provider failure. Cursor and Amp imports run independently of local
//! collection; an Amp import that wrote threads requests a full usage and
//! History scan.
//!
//! The Antigravity sync run (`providers/antigravity/selfSync.js`) with its
//! owned-orphan lock cleanup and the user-confirmed lock repair.
//!
//! Not ported here: Cursor desktop account discovery/Keychain import (it runs
//! `tokscale cursor login`; accounts are a later milestone).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use serde_json::Value;

use crate::Tokscale;
use crate::subprocess::{CancelToken, RunError};

/// `SYNC_MIN_INTERVAL_MS`: the idle cadence and the failure backoff.
pub const SYNC_MIN_INTERVAL_MS: u64 = 5 * 60 * 1000;
/// `SYNC_SOURCE_EVENT_MIN_INTERVAL_MS`: floor after a source watch event.
pub const SYNC_SOURCE_EVENT_MIN_INTERVAL_MS: u64 = 10 * 1000;
/// `MAX_TIMER_DELAY_MS`.
pub const MAX_TIMER_DELAY_MS: u64 = (1 << 31) - 1;
/// Default `retryMs` for a catch-up that lands while a tick is in flight.
pub const CATCH_UP_BUSY_RETRY: Duration = Duration::from_millis(1500);

/// `CURSOR_BACKGROUND_SYNC_TIMEOUT_MS`.
pub const CURSOR_BACKGROUND_SYNC_TIMEOUT: Duration = Duration::from_millis(150_000);
/// `CURSOR_EXPLICIT_SYNC_TIMEOUT_MS` (upstream's dynamic budget caps at 1800 s).
pub const CURSOR_EXPLICIT_SYNC_TIMEOUT: Duration = Duration::from_millis(1_830_000);
/// `tokscale amp sync --timeout 60` plus spawn slack.
pub const AMP_SYNC_TIMEOUT: Duration = Duration::from_millis(70_000);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SelfSyncKind {
    Cursor,
    Antigravity,
    Amp,
}

impl SelfSyncKind {
    /// `SELF_SYNC_KINDS`.
    pub const ALL: [SelfSyncKind; 3] = [SelfSyncKind::Cursor, SelfSyncKind::Antigravity, SelfSyncKind::Amp];

    pub fn id(self) -> &'static str {
        match self {
            SelfSyncKind::Cursor => "cursor",
            SelfSyncKind::Antigravity => "antigravity",
            SelfSyncKind::Amp => "amp",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.id() == id)
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// A tick's sync selection: `true` (every self-synced client — the manual
/// refresh), a list, or nothing (`null`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SyncSelection {
    #[default]
    None,
    All,
    Kinds(Vec<SelfSyncKind>),
}

impl SyncSelection {
    /// `selfSyncSelected`.
    pub fn selects(&self, kind: SelfSyncKind) -> bool {
        match self {
            SyncSelection::None => false,
            SyncSelection::All => true,
            SyncSelection::Kinds(kinds) => kinds.contains(&kind),
        }
    }

    /// `mergeSelfSyncSelection`.
    pub fn merge(&self, other: &SyncSelection) -> SyncSelection {
        match (self, other) {
            (SyncSelection::All, _) | (_, SyncSelection::All) => SyncSelection::All,
            _ => {
                let mut merged: Vec<SelfSyncKind> = Vec::new();
                for list in [self, other] {
                    if let SyncSelection::Kinds(kinds) = list {
                        for k in kinds {
                            if !merged.contains(k) {
                                merged.push(*k);
                            }
                        }
                    }
                }
                if merged.is_empty() { SyncSelection::None } else { SyncSelection::Kinds(merged) }
            }
        }
    }
}

/// `clampTimerDelayMs`.
pub fn clamp_timer_delay_ms(value: f64, fallback_ms: u64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        return fallback_ms;
    }
    (value.max(1.0) as u64).min(MAX_TIMER_DELAY_MS)
}

/// Where a failed sync failed (`CLIENT_SYNC_FAILURE_STAGES`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureStage {
    Spawn,
    Timeout,
    ProcessExit,
    Unknown,
}

impl FailureStage {
    pub fn id(self) -> &'static str {
        match self {
            FailureStage::Spawn => "spawn",
            FailureStage::Timeout => "timeout",
            FailureStage::ProcessExit => "process-exit",
            FailureStage::Unknown => "unknown",
        }
    }

    /// `FAILURE_CODE_BY_STAGE`.
    pub fn failure_code(self) -> &'static str {
        match self {
            FailureStage::Spawn => "sync-spawn-failed",
            FailureStage::Timeout => "sync-timeout",
            FailureStage::ProcessExit => "sync-exit-error",
            FailureStage::Unknown => "sync-failed",
        }
    }

    fn from_code(code: &str) -> Option<Self> {
        Some(match code {
            "sync-failed" => FailureStage::Unknown,
            "sync-timeout" => FailureStage::Timeout,
            "sync-spawn-failed" => FailureStage::Spawn,
            "sync-exit-error" => FailureStage::ProcessExit,
            _ => return None,
        })
    }
}

/// What a failed attempt reports about itself (never raw stderr).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncFailure {
    /// One of `SELF_SYNC_FAILURE_CODES`; empty → derived from the stage.
    pub code: String,
    pub stage: Option<FailureStage>,
    /// A `CLIENT_SYNC_DETAIL_CODES` id.
    pub detail_code: Option<&'static str>,
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SyncState {
    #[default]
    Idle,
    Pending,
    Ok,
    Failed,
}

/// `syncStatus(kind)`: read-only diagnostics.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncStatus {
    pub state: SyncState,
    pub last_attempt_at: i64,
    pub last_success_at: i64,
    pub failure_code: String,
    pub failure_stage: String,
    pub detail_code: String,
    pub exit_code: Option<i64>,
}

#[derive(Debug, Clone, Default)]
struct KindState {
    last_sync_at: i64,
    last_sync_failed: bool,
    attempt_seq: u64,
    pending_attempt_seq: u64,
    pending_claim_previous_sync_at: Option<i64>,
    attempt_previous_sync_at: i64,
    attempt_previous_last_attempt_at: i64,
    has_completed_attempt: bool,
    last_attempt_at: i64,
    last_success_at: i64,
    last_failure_code: String,
    last_failure_stage: String,
    last_detail_code: String,
    last_exit_code: Option<i64>,
}

type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// `createSelfSyncThrottle()`: last-sync stamps, failure backoff and the
/// attempt fence deciding which in-flight sync owns the outcome.
pub struct SelfSyncThrottle {
    states: Mutex<[KindState; 3]>,
    clock: Clock,
}

fn wall_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

impl Default for SelfSyncThrottle {
    fn default() -> Self {
        Self::new()
    }
}

impl SelfSyncThrottle {
    pub fn new() -> Self {
        Self::with_clock(Box::new(wall_ms))
    }

    /// Injectable wall clock (ms), read per call.
    pub fn with_clock(clock: Clock) -> Self {
        Self { states: Mutex::new(Default::default()), clock }
    }

    /// The process-wide instance: the cache it guards is one directory on
    /// disk, so a collector rebuilt by a settings change inherits it.
    pub fn global() -> &'static SelfSyncThrottle {
        static GLOBAL: OnceLock<SelfSyncThrottle> = OnceLock::new();
        GLOBAL.get_or_init(SelfSyncThrottle::new)
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    fn lock(&self) -> MutexGuard<'_, [KindState; 3]> {
        self.states.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Claims the right to sync `kind` now, stamping the clock when granted.
    /// A stamp in the future (clock stepped back) counts as due.
    pub fn claim(&self, kind: SelfSyncKind, min_interval_ms: u64) -> bool {
        let now = self.now();
        let mut states = self.lock();
        let state = &mut states[kind.index()];
        let elapsed = now - state.last_sync_at;
        if elapsed >= 0 && (elapsed as u64) < min_interval_ms {
            return false;
        }
        state.pending_claim_previous_sync_at = Some(state.last_sync_at);
        state.last_sync_at = now;
        true
    }

    /// 0 when `kind` may sync now, else the milliseconds left on its floor.
    pub fn ms_until_due(&self, kind: SelfSyncKind, min_interval_ms: u64) -> u64 {
        let elapsed = self.now() - self.lock()[kind.index()].last_sync_at;
        if elapsed < 0 {
            return 0;
        }
        min_interval_ms.saturating_sub(elapsed as u64)
    }

    pub fn begin_attempt(&self, kind: SelfSyncKind) -> u64 {
        let now = self.now();
        let mut states = self.lock();
        let state = &mut states[kind.index()];
        state.attempt_seq += 1;
        state.pending_attempt_seq = state.attempt_seq;
        state.attempt_previous_sync_at = state.pending_claim_previous_sync_at.take().unwrap_or(state.last_sync_at);
        state.attempt_previous_last_attempt_at = state.last_attempt_at;
        state.last_attempt_at = now;
        state.attempt_seq
    }

    /// Record the outcome of `attempt`; ignored when a newer attempt or a
    /// cancellation superseded it.
    pub fn complete_attempt(&self, kind: SelfSyncKind, attempt: u64, failure: Option<&SyncFailure>) {
        let now = self.now();
        let mut states = self.lock();
        let state = &mut states[kind.index()];
        if attempt != state.attempt_seq || state.pending_attempt_seq != attempt {
            return;
        }
        state.pending_attempt_seq = 0;
        state.has_completed_attempt = true;
        state.last_sync_failed = failure.is_some();
        let Some(failure) = failure else {
            state.last_success_at = now;
            state.last_failure_code.clear();
            state.last_failure_stage.clear();
            state.last_detail_code.clear();
            state.last_exit_code = None;
            return;
        };
        let stage = failure.stage.or_else(|| FailureStage::from_code(&failure.code)).unwrap_or(FailureStage::Unknown);
        state.last_failure_code = if FailureStage::from_code(&failure.code).is_some() {
            failure.code.clone()
        } else {
            stage.failure_code().into()
        };
        state.last_failure_stage = stage.id().into();
        state.last_detail_code = failure.detail_code.unwrap_or("unknown").into();
        state.last_exit_code = failure.exit_code.filter(|c| (0..=i64::from(i32::MAX)).contains(c));
    }

    /// Roll back a cancelled attempt (collector replacement is not a failure).
    pub fn cancel_attempt(&self, kind: SelfSyncKind, attempt: u64) -> bool {
        let mut states = self.lock();
        let state = &mut states[kind.index()];
        if attempt != state.attempt_seq || state.pending_attempt_seq != attempt {
            return false;
        }
        state.last_sync_at = state.attempt_previous_sync_at;
        state.last_attempt_at = state.attempt_previous_last_attempt_at;
        state.pending_attempt_seq = 0;
        // Fence a late completion without reusing the cancelled token.
        state.attempt_seq += 1;
        true
    }

    pub fn sync_status(&self, kind: SelfSyncKind) -> SyncStatus {
        let states = self.lock();
        let s = &states[kind.index()];
        let state = if s.pending_attempt_seq != 0 {
            SyncState::Pending
        } else if s.has_completed_attempt {
            if s.last_sync_failed { SyncState::Failed } else { SyncState::Ok }
        } else {
            SyncState::Idle
        };
        SyncStatus {
            state,
            last_attempt_at: s.last_attempt_at,
            last_success_at: s.last_success_at,
            failure_code: s.last_failure_code.clone(),
            failure_stage: s.last_failure_stage.clone(),
            detail_code: s.last_detail_code.clone(),
            exit_code: s.last_exit_code,
        }
    }

    /// A failure moves the source-event floor up to the idle cadence.
    pub fn source_floor_ms(&self, kind: SelfSyncKind) -> u64 {
        if self.lock()[kind.index()].last_sync_failed {
            SYNC_MIN_INTERVAL_MS
        } else {
            SYNC_SOURCE_EVENT_MIN_INTERVAL_MS
        }
    }

    /// How long `kind` must have been idle before this tick may sync it:
    /// forced → 0, source event → the source floor, otherwise idle cadence.
    pub fn min_interval_for_tick(&self, force: &SyncSelection, source: &SyncSelection, kind: SelfSyncKind) -> u64 {
        if force.selects(kind) {
            0
        } else if source.selects(kind) {
            self.source_floor_ms(kind)
        } else {
            SYNC_MIN_INTERVAL_MS
        }
    }
}

/// `createSourceSyncQueue()` without its own timer: clients that saw a source
/// event not yet paid for by a sync.
///
/// The engine owns the single catch-up timer. After every call that can change
/// the pending set (`schedule`, `take_due`, `acknowledge`, `restore`) it
/// re-reads [`SourceSyncQueue::catch_up_delay`] and re-arms. When the timer
/// fires: if a tick is in flight, wait [`CATCH_UP_BUSY_RETRY`] and re-read the
/// delay; otherwise `take_due(&[])` and, when it returns clients, run a
/// targeted catch-up tick with them as its `source` selection.
pub struct SourceSyncQueue<'a> {
    throttle: &'a SelfSyncThrottle,
    pending: Vec<SelfSyncKind>,
    stopped: bool,
}

impl<'a> SourceSyncQueue<'a> {
    pub fn new(throttle: &'a SelfSyncThrottle) -> Self {
        Self { throttle, pending: Vec::new(), stopped: false }
    }

    /// Note an event without re-arming (the watcher's tick drains soon).
    pub fn record(&mut self, kind: SelfSyncKind) {
        if !self.pending.contains(&kind) {
            self.pending.push(kind);
        }
    }

    /// Note an event that must be retried by the catch-up timer.
    pub fn schedule(&mut self, kind: SelfSyncKind) {
        if !self.stopped {
            self.record(kind);
        }
    }

    /// Drain the clients whose floor has elapsed (limited to `targets` when
    /// non-empty); the rest stay pending for the catch-up.
    pub fn take_due(&mut self, targets: &[SelfSyncKind]) -> Option<Vec<SelfSyncKind>> {
        let throttle = self.throttle;
        let due: Vec<SelfSyncKind> = self
            .pending
            .iter()
            .copied()
            .filter(|k| targets.is_empty() || targets.contains(k))
            .filter(|k| throttle.ms_until_due(*k, throttle.source_floor_ms(*k)) == 0)
            .collect();
        self.pending.retain(|k| !due.contains(k));
        (!due.is_empty()).then_some(due)
    }

    /// When the catch-up timer should fire: the earliest deadline across
    /// everything pending. `None` when nothing is pending or stopped.
    pub fn catch_up_delay(&self) -> Option<Duration> {
        if self.stopped || self.pending.is_empty() {
            return None;
        }
        let soonest = self
            .pending
            .iter()
            .map(|k| self.throttle.ms_until_due(*k, self.throttle.source_floor_ms(*k)))
            .min()
            .unwrap_or(0);
        Some(Duration::from_millis(clamp_timer_delay_ms(soonest.max(1) as f64, CATCH_UP_BUSY_RETRY.as_millis() as u64)))
    }

    /// A forced sync satisfies source events already waiting on its clients.
    /// Call where the forced tick actually starts.
    pub fn acknowledge(&mut self, selection: &SyncSelection) -> Vec<SelfSyncKind> {
        let acknowledged: Vec<SelfSyncKind> = self.pending.iter().copied().filter(|k| selection.selects(*k)).collect();
        self.pending.retain(|k| !acknowledged.contains(k));
        acknowledged
    }

    /// A failed sync did not refresh the cache: put back the event the tick
    /// consumed for it (only one it actually consumed).
    pub fn restore(&mut self, consumed: &SyncSelection, kind: SelfSyncKind) {
        if self.stopped || !consumed.selects(kind) {
            return;
        }
        self.record(kind);
    }

    pub fn stop(&mut self) {
        self.stopped = true;
    }

    pub fn len(&self) -> usize {
        self.pending.len()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

// ---------------------------------------------------------------------------
// Failure classification (clientHealth.js `classifyClientSyncDetailCode`)

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("static regex")
}

/// `classifyClientSyncDetailCode`: a stable code from local error text.
pub fn classify_sync_detail_code(client: &str, text: &str) -> Option<&'static str> {
    static RULES: OnceLock<Vec<(Option<&'static str>, Regex, &'static str)>> = OnceLock::new();
    static NET_TERM: OnceLock<(Regex, Regex)> = OnceLock::new();
    let message: String = text.chars().take(8 * 1024).collect::<String>().trim().to_lowercase();
    if message.is_empty() {
        return None;
    }
    let rules = RULES.get_or_init(|| {
        vec![
            (None, re(r"permission denied|access is denied|operation not permitted|\beacces\b|\beperm\b"), "permission-denied"),
            (
                None,
                re(r"no space left on device|read-only file system|failed to (?:create|persist|write|save).*(?:cache|artifact|manifest)|(?:cache|artifact|manifest).*(?:write|persist|save).*(?:failed|error)"),
                "cache-write-failed",
            ),
            (
                None,
                re(r"session (?:token )?(?:expired|invalid)|invalid (?:api )?token|not authenticated|re-authenticate|unauthorized|forbidden|status\s+(?:401|403)\b"),
                "authentication-failed",
            ),
        ]
    });
    for (_, rule, code) in rules.iter() {
        if rule.is_match(&message) {
            return Some(code);
        }
    }
    let (net, timeout) = NET_TERM.get_or_init(|| {
        (
            re(r"\b(?:etimedout|network|https?|request|connect(?:ion)?|socket|tcp|tls|dns)\b"),
            re(r"\b(?:etimedout|timed out|timeout|deadline exceeded|deadline has elapsed)\b"),
        )
    });
    if net.is_match(&message) && timeout.is_match(&message) {
        return Some("network-timeout");
    }
    static LATER: OnceLock<Vec<(Option<&'static str>, Regex, &'static str)>> = OnceLock::new();
    let later = LATER.get_or_init(|| {
        vec![
            (None, re(r"malformed.*response|invalid response|expected csv format|failed to parse response|invalid json"), "invalid-response"),
            (
                Some("antigravity"),
                re(r"cannot discover .*language servers?|language server.*(?:not found|unavailable)|no .*language servers?"),
                "language-server-not-found",
            ),
            (
                Some("antigravity"),
                re(r"\brpc\b.*(?:fail|error)|(?:fail|error).*\brpc\b|failed to connect to antigravity rpc"),
                "rpc-failed",
            ),
            (Some("antigravity"), re(r"antigravity sync lock at .* already exists"), "sync-lock-present"),
            (None, re(r"failed to connect|connection refused|connection reset|could not resolve|\bdns\b|\bnetwork\b"), "network-failed"),
        ]
    });
    for (only, rule, code) in later.iter() {
        if only.is_none_or(|c| c == client) && rule.is_match(&message) {
            return Some(code);
        }
    }
    Some("unknown")
}

/// A sync run ended by cancellation; the attempt was rolled back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("self-sync cancelled")
    }
}

impl std::error::Error for Cancelled {}

/// What one sync call did.
#[derive(Debug, Clone, PartialEq)]
pub enum SelfSyncOutcome<T> {
    /// The throttle refused (or an attempt was already pending): no subprocess.
    Skipped,
    Synced(T),
    /// Recorded against the throttle; the engine restores the source event it
    /// consumed (`SourceSyncQueue::restore`).
    Failed(SyncFailure, String),
}

// ---------------------------------------------------------------------------
// Cursor

/// Every Cursor subprocess started by this process shares one FIFO lane
/// (`withCursorLifecycle`); the engine's offline Cursor cache reads should take
/// it too.
static CURSOR_LANE: Mutex<()> = Mutex::new(());

pub fn cursor_lifecycle_lane() -> MutexGuard<'static, ()> {
    CURSOR_LANE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `cursorLifecycleBusy`: a sync/logout may be rewriting the cache.
pub fn cursor_lifecycle_busy() -> bool {
    matches!(CURSOR_LANE.try_lock(), Err(std::sync::TryLockError::WouldBlock))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CursorSyncOptions {
    /// From [`SelfSyncThrottle::min_interval_for_tick`].
    pub min_interval_ms: u64,
    /// The user asked for this sync (longer timeout).
    pub explicit: bool,
    /// Request Billing V2 history from January 2022 (Full scan).
    pub backfill: bool,
    pub timeout: Option<Duration>,
}

/// `parseCursorSyncResult`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CursorSyncResult {
    pub synced: bool,
    pub rows: u64,
    pub error: Option<String>,
    /// No saved account (a valid, non-failing shape).
    pub not_authenticated: bool,
    /// A backfill that ended with non-legacy warnings must be retried on the
    /// next eligible sync (`onBackfillPending`).
    pub backfill_pending: bool,
}

/// Parse `tokscale cursor sync --json` stdout. `Err` carries the message of an
/// invalid or failed result (stage `unknown`).
pub fn parse_cursor_sync_result(stdout: &[u8]) -> Result<CursorSyncResult, String> {
    let value: Value =
        serde_json::from_slice(stdout).map_err(|e| format!("tokscale cursor sync returned invalid JSON: {e}"))?;
    let synced = value
        .get("synced")
        .and_then(Value::as_bool)
        .ok_or_else(|| "tokscale cursor sync returned an invalid result".to_string())?;
    let error = value.get("error").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string();
    let not_authenticated = !synced && error.to_lowercase().contains("not authenticated");
    if !synced && !not_authenticated {
        return Err(if error.is_empty() { "Cursor sync failed".into() } else { error });
    }
    let rows = value
        .get("rows")
        .and_then(|v| v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())))
        .filter(|n| n.is_finite())
        .map(|n| n.max(0.0) as u64)
        .unwrap_or(0);
    Ok(CursorSyncResult {
        synced,
        rows,
        error: (!error.is_empty()).then_some(error),
        not_authenticated,
        backfill_pending: false,
    })
}

/// `legacyWarningsOnly`: warnings that explicitly kept Billing V2 usage.
pub fn cursor_legacy_warnings_only(error: &str) -> bool {
    static MSG: OnceLock<Regex> = OnceLock::new();
    let msg = MSG.get_or_init(|| re(r"^(?:[^;]+: )?Cursor legacy usage [^;]+; kept Billing V2 usage$"));
    // Split on "; " not followed by "kept Billing V2 usage".
    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0;
    let bytes = error.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b';' && bytes[i + 1] == b' ' && !error[i + 2..].starts_with("kept Billing V2 usage") {
            parts.push(&error[start..i]);
            start = i + 2;
            i += 2;
            continue;
        }
        i += 1;
    }
    parts.push(&error[start..]);
    parts.iter().all(|p| msg.is_match(p))
}

/// Binaries (by path) that rejected `--stored-only` (tokscale < 4.26).
fn cursor_legacy_args() -> MutexGuard<'static, Vec<PathBuf>> {
    static LEGACY: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    LEGACY.lock().unwrap_or_else(|e| e.into_inner())
}

fn is_unknown_argument(stderr: &str, flag: &str) -> bool {
    stderr.contains(&format!("unexpected argument '{flag}'"))
}

fn run_failure(error: RunError, client: &str, operation: &str) -> (SyncFailure, String) {
    let (stage, message) = match &error {
        RunError::Spawn(e) => (FailureStage::Spawn, format!("{operation}: {e}")),
        RunError::Timeout(_) => (FailureStage::Timeout, error.to_string()),
        RunError::Cancelled => (FailureStage::Unknown, error.to_string()),
    };
    (
        SyncFailure {
            code: String::new(),
            stage: Some(stage),
            detail_code: classify_sync_detail_code(client, &message),
            exit_code: None,
        },
        message,
    )
}

/// `maybeSyncCursor`: claim the throttle, run `tokscale cursor sync`, record
/// the outcome. Blocking — call from a background thread. The caller checks
/// that Cursor is tracked.
pub fn sync_cursor(
    tokscale: &Tokscale,
    throttle: &SelfSyncThrottle,
    options: CursorSyncOptions,
    cancel: &CancelToken,
) -> Result<SelfSyncOutcome<CursorSyncResult>, Cancelled> {
    let kind = SelfSyncKind::Cursor;
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    if !throttle.claim(kind, options.min_interval_ms) {
        return Ok(SelfSyncOutcome::Skipped);
    }
    let attempt = throttle.begin_attempt(kind);
    let timeout = options.timeout.unwrap_or(if options.explicit {
        CURSOR_EXPLICIT_SYNC_TIMEOUT
    } else {
        CURSOR_BACKGROUND_SYNC_TIMEOUT
    });
    // Billing V2 coverage: the unified-subscription lead-in, or full history.
    let since = if options.backfill { "2022-01-01" } else { "2026-10-01" };
    let started = std::time::Instant::now();
    let result = {
        let _lane = cursor_lifecycle_lane();
        let legacy = cursor_legacy_args().contains(&tokscale.path().to_path_buf());
        let modern = ["cursor", "sync", "--json", "--stored-only", "--billing-since", since];
        let first = if legacy { &["cursor", "sync", "--json"][..] } else { &modern[..] };
        let mut out = tokscale.run_subcommand(first, timeout, cancel, false);
        if !legacy
            && let Ok(o) = &out
            && o.code == Some(2)
            && is_unknown_argument(&o.stderr, "--stored-only")
        {
            cursor_legacy_args().push(tokscale.path().to_path_buf());
            let remaining = timeout.saturating_sub(started.elapsed());
            out = tokscale.run_subcommand(
                &["cursor", "sync", "--json"],
                remaining.max(Duration::from_millis(1)),
                cancel,
                false,
            );
        }
        out
    };
    let outcome = match result {
        Err(RunError::Cancelled) => {
            throttle.cancel_attempt(kind, attempt);
            return Err(Cancelled);
        }
        Err(error) => Err(run_failure(error, "cursor", "tokscale cursor sync")),
        Ok(out) if !out.success() => {
            let text = if out.stderr.trim().is_empty() {
                String::from_utf8_lossy(&out.stdout).into_owned()
            } else {
                out.stderr.clone()
            };
            let message = format!(
                "tokscale cursor sync exited {}: {}",
                out.code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()),
                text.trim()
            );
            Err((
                SyncFailure {
                    code: String::new(),
                    stage: Some(FailureStage::ProcessExit),
                    detail_code: classify_sync_detail_code("cursor", &message),
                    exit_code: out.code.map(i64::from),
                },
                message,
            ))
        }
        Ok(out) => parse_cursor_sync_result(&out.stdout).map_err(|message| {
            (
                SyncFailure {
                    code: String::new(),
                    stage: Some(FailureStage::Unknown),
                    detail_code: classify_sync_detail_code("cursor", &message),
                    exit_code: None,
                },
                message,
            )
        }),
    };
    if cancel.is_cancelled() {
        throttle.cancel_attempt(kind, attempt);
        return Err(Cancelled);
    }
    Ok(match outcome {
        Ok(mut result) => {
            result.backfill_pending = options.backfill
                && result.synced
                && result.error.as_deref().is_some_and(|e| !cursor_legacy_warnings_only(e));
            throttle.complete_attempt(kind, attempt, None);
            SelfSyncOutcome::Synced(result)
        }
        Err((failure, message)) => {
            throttle.complete_attempt(kind, attempt, Some(&failure));
            SelfSyncOutcome::Failed(failure, message)
        }
    })
}

// ---------------------------------------------------------------------------
// Antigravity (`providers/antigravity/selfSync.js`)

/// `options.timeoutMs ?? 30000`.
pub const ANTIGRAVITY_SYNC_TIMEOUT: Duration = Duration::from_millis(30_000);
/// `ANTIGRAVITY_SYNC_LOCK_MAX_BYTES`.
const ANTIGRAVITY_SYNC_LOCK_MAX_BYTES: u64 = 128;

/// `antigravityDataPresent`: one of the IDE data roots exists.
pub fn antigravity_data_present(home: &Path) -> bool {
    ["antigravity", "antigravity-ide", "antigravity-backup"].iter().any(|n| home.join(".gemini").join(n).is_dir())
}

/// `antigravitySyncLockPath`: `<tokscale config>/antigravity-cache/sync.lock`.
pub fn antigravity_sync_lock_path() -> PathBuf {
    crate::tokscale_config::tokscale_config_dir().join("antigravity-cache").join("sync.lock")
}

/// The exact legacy record `<pid> <unix seconds>`.
fn parse_lock_record(record: &str) -> Option<(i64, i64)> {
    let mut parts = record.split_whitespace();
    let pid = parts.next()?;
    let at = parts.next()?;
    if parts.next().is_some() || !record.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    if !pid.bytes().all(|b| b.is_ascii_digit()) || !at.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((pid.parse().ok()?, at.parse().ok()?))
}

#[cfg(unix)]
fn file_identity(meta: &std::fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (meta.dev(), meta.ino())
}

#[cfg(not(unix))]
fn file_identity(meta: &std::fs::Metadata) -> (u64, u64) {
    (
        meta.len(),
        meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos() as u64).unwrap_or(0),
    )
}

/// Read the lock when it is a small regular file (never a symlink).
fn read_lock(path: &Path) -> std::io::Result<Option<(std::fs::Metadata, String)>> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.file_type().is_symlink() || meta.len() > ANTIGRAVITY_SYNC_LOCK_MAX_BYTES {
        return Ok(None);
    }
    Ok(Some((meta, std::fs::read_to_string(path)?)))
}

/// Re-check inode and contents right before unlinking.
fn unlink_if_unchanged(path: &Path, first: &std::fs::Metadata, record: &str) -> std::io::Result<bool> {
    let last = std::fs::symlink_metadata(path)?;
    if file_identity(first) != file_identity(&last) || std::fs::read_to_string(path)? != record {
        return Ok(false);
    }
    std::fs::remove_file(path)?;
    Ok(true)
}

/// `removeOwnedAntigravitySyncLock`: after a child we terminated closed, a
/// lock naming exactly that child and written during this spawn is our
/// orphan.
pub fn remove_owned_antigravity_sync_lock(path: &Path, child_pid: u32, child_started_ms: i64, now_ms: i64) -> bool {
    let Ok(Some((meta, record))) = read_lock(path) else { return false };
    let Some((pid, recorded)) = parse_lock_record(&record) else { return false };
    if pid != i64::from(child_pid) {
        return false;
    }
    let earliest = child_started_ms.div_euclid(1000) - 1;
    let latest = now_ms.div_euclid(1000) + 1;
    if recorded < earliest || recorded > latest {
        return false;
    }
    unlink_if_unchanged(path, &meta, &record).unwrap_or(false)
}

/// `processIdIsAlive`.
pub fn process_id_is_alive(pid: i64) -> bool {
    #[cfg(unix)]
    {
        let Ok(pid) = i32::try_from(pid) else { return false };
        // SAFETY: signal 0 only checks existence/permission.
        if unsafe { libc::kill(pid, 0) } == 0 {
            return true;
        }
        let err = std::io::Error::last_os_error().raw_os_error();
        err == Some(libc::EPERM) || err == Some(libc::EACCES)
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        true
    }
}

/// `repairAntigravitySyncLock` result codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockRepair {
    Repaired,
    NotFound,
    UnsafeLock,
    OwnerActive,
    RepairFailed,
}

impl LockRepair {
    pub fn id(self) -> &'static str {
        match self {
            LockRepair::Repaired => "repaired",
            LockRepair::NotFound => "not-found",
            LockRepair::UnsafeLock => "unsafe-lock",
            LockRepair::OwnerActive => "owner-active",
            LockRepair::RepairFailed => "repair-failed",
        }
    }

    pub fn ok(self) -> bool {
        matches!(self, LockRepair::Repaired | LockRepair::NotFound)
    }
}

/// `repairAntigravitySyncLock`: user-confirmed removal of a stale legacy
/// lock whose owner is gone.
pub fn repair_antigravity_sync_lock(path: &Path) -> LockRepair {
    let read = match read_lock(path) {
        Ok(Some(r)) => r,
        Ok(None) => return LockRepair::UnsafeLock,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return LockRepair::NotFound,
        Err(_) => return LockRepair::RepairFailed,
    };
    let (meta, record) = read;
    let Some((pid, at)) = parse_lock_record(&record).filter(|(p, a)| *p > 0 && *a > 0) else {
        return LockRepair::UnsafeLock;
    };
    let _ = at;
    if process_id_is_alive(pid) {
        return LockRepair::OwnerActive;
    }
    match unlink_if_unchanged(path, &meta, &record) {
        Ok(true) => LockRepair::Repaired,
        Ok(false) => LockRepair::UnsafeLock,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => LockRepair::NotFound,
        Err(_) => LockRepair::RepairFailed,
    }
}

/// `maybeSyncAntigravity`: with Antigravity data present, claim the
/// throttle and run `tokscale antigravity sync` (30 s). A child we had to
/// terminate leaves its own lock behind; that exact record is removed.
/// `Ok(None)` when skipped, `Ok(Some(true))` on success. The caller checks
/// that Antigravity is tracked.
pub fn sync_antigravity(
    tokscale: &Tokscale,
    throttle: &SelfSyncThrottle,
    min_interval_ms: u64,
    home: &Path,
    cancel: &CancelToken,
) -> Result<Option<bool>, Cancelled> {
    let kind = SelfSyncKind::Antigravity;
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    if !antigravity_data_present(home) || !throttle.claim(kind, min_interval_ms) {
        return Ok(None);
    }
    let attempt = throttle.begin_attempt(kind);
    let lock = antigravity_sync_lock_path();
    let started_ms = now_ms();
    let mut pid = 0u32;
    let mut cmd = tokscale.command();
    cmd.args(["antigravity", "sync"]);
    let run = crate::subprocess::run_observed(cmd, ANTIGRAVITY_SYNC_TIMEOUT, cancel, false, &mut |p| pid = p);
    let terminated = matches!(run, Err(RunError::Timeout(_) | RunError::Cancelled));
    if terminated && pid != 0 {
        remove_owned_antigravity_sync_lock(&lock, pid, started_ms, now_ms());
    }
    let failure = match run {
        Err(RunError::Cancelled) => {
            throttle.cancel_attempt(kind, attempt);
            return Err(Cancelled);
        }
        Err(RunError::Timeout(_)) => Some(SyncFailure {
            code: "sync-timeout".into(),
            stage: Some(FailureStage::Timeout),
            detail_code: None,
            exit_code: None,
        }),
        Err(RunError::Spawn(e)) => Some(SyncFailure {
            code: "sync-spawn-failed".into(),
            stage: Some(FailureStage::Spawn),
            detail_code: classify_sync_detail_code("antigravity", &e.to_string()),
            exit_code: None,
        }),
        Ok(out) if !out.success() => {
            if std::env::var_os("TOKEN_MONITOR_COLLECTOR_LOG").is_some() {
                let head: String = out.stderr.trim().chars().take(200).collect();
                eprintln!("[collector] antigravity sync exited {:?}: {head}", out.code);
            }
            Some(SyncFailure {
                code: "sync-exit-error".into(),
                stage: Some(FailureStage::ProcessExit),
                detail_code: classify_sync_detail_code("antigravity", &out.stderr),
                exit_code: out.code.map(i64::from),
            })
        }
        Ok(_) => None,
    };
    throttle.complete_attempt(kind, attempt, failure.as_ref());
    Ok(Some(failure.is_none()))
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Amp

/// `ampCliAvailable`: the native Amp CLI on PATH or in its install dirs.
/// Without it the sync is skipped quietly (local threads still count).
pub fn amp_cli_available() -> bool {
    let home = crate::tokscale_config::tokscale_home_dir();
    let names: &[&str] = if cfg!(windows) { &["amp.exe", "amp.cmd"] } else { &["amp"] };
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).filter(|d| !d.as_os_str().is_empty()).collect())
        .unwrap_or_default();
    dirs.push(home.join(".amp").join("bin"));
    dirs.push(home.join(".local").join("share").join("amp").join("bin"));
    dirs.iter().any(|dir| {
        let raw = dir.to_string_lossy();
        let dir =
            raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')).map(PathBuf::from).unwrap_or_else(|| dir.clone());
        names.iter().any(|n| dir.join(n).is_file())
    })
}

/// `tokscale amp sync --json` output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AmpSyncReport {
    pub synced: bool,
    pub complete: bool,
    /// `None` when missing or not a non-negative integer.
    pub exported: Option<u64>,
    pub remaining: u64,
    pub error: Option<String>,
}

pub fn parse_amp_sync_report(stdout: &[u8]) -> Option<AmpSyncReport> {
    let value: Value = serde_json::from_slice(stdout).ok()?;
    let obj = value.as_object()?;
    let int = |key: &str| obj.get(key).and_then(Value::as_f64).filter(|n| n.fract() == 0.0 && *n >= 0.0 && *n < 9.0e15);
    Some(AmpSyncReport {
        synced: obj.get("synced").and_then(Value::as_bool).unwrap_or(false),
        complete: obj.get("complete").and_then(Value::as_bool).unwrap_or(false),
        exported: int("exported").map(|n| n as u64),
        remaining: obj.get("remaining").and_then(Value::as_f64).filter(|n| *n > 0.0).map(|n| n as u64).unwrap_or(0),
        error: obj.get("error").and_then(Value::as_str).map(str::to_string).filter(|s| !s.trim().is_empty()),
    })
}

/// One finished Amp sync attempt.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AmpSyncResult {
    /// The import wrote at least one thread (even a partial/failed import).
    pub changed: bool,
    pub report: Option<AmpSyncReport>,
    /// Set when the attempt was recorded as failed (stable failure + local
    /// message for the log). `changed` still counts: a partial import can
    /// write threads.
    pub failure: Option<(SyncFailure, String)>,
}

/// `syncAmp`: `Ok(None)` when the throttle refused; otherwise claim the throttle, run `tokscale amp sync --json --timeout 60`
/// (process tree killed on timeout/cancel), record the outcome. Upstream skips
/// the run when the Amp CLI is missing — check [`amp_cli_available`] first.
pub fn sync_amp(
    tokscale: &Tokscale,
    throttle: &SelfSyncThrottle,
    min_interval_ms: u64,
    cancel: &CancelToken,
) -> Result<Option<AmpSyncResult>, Cancelled> {
    let kind = SelfSyncKind::Amp;
    if cancel.is_cancelled() {
        return Err(Cancelled);
    }
    if throttle.sync_status(kind).state == SyncState::Pending || !throttle.claim(kind, min_interval_ms) {
        return Ok(None);
    }
    let attempt = throttle.begin_attempt(kind);
    let run = tokscale.run_subcommand(&["amp", "sync", "--json", "--timeout", "60"], AMP_SYNC_TIMEOUT, cancel, true);
    if matches!(run, Err(RunError::Cancelled)) || cancel.is_cancelled() {
        throttle.cancel_attempt(kind, attempt);
        return Err(Cancelled);
    }
    let (report, exit_code, run_error) = match run {
        Ok(out) => (
            parse_amp_sync_report(&out.stdout),
            (!out.success()).then_some(out.code).flatten(),
            (!out.success()).then(|| {
                let text = if out.stderr.trim().is_empty() {
                    String::from_utf8_lossy(&out.stdout).into_owned()
                } else {
                    out.stderr
                };
                format!(
                    "tokscale exited {}: {}",
                    out.code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()),
                    text.trim()
                )
            }),
        ),
        Err(error) => (None, None, Some(error.to_string())),
    };
    let spawn_failed = run_error.as_deref().is_some_and(|m| m.starts_with("failed to start"));
    let valid = run_error.is_none() && report.as_ref().is_some_and(|r| r.complete && r.exported.is_some());
    let changed = report.as_ref().and_then(|r| r.exported).is_some_and(|n| n > 0);
    if valid {
        throttle.complete_attempt(kind, attempt, None);
        return Ok(Some(AmpSyncResult { changed, report, failure: None }));
    }
    let error_message = run_error.clone().unwrap_or_else(|| "invalid response from Amp sync".into());
    let message = report.as_ref().and_then(|r| r.error.clone()).unwrap_or_else(|| error_message.clone());
    static AUTH: OnceLock<Regex> = OnceLock::new();
    let auth = AUTH.get_or_init(|| re(r"(?i)run `?amp login|not logged in|please log in"));
    let detail_code =
        if auth.is_match(&message) { Some("authentication-failed") } else { classify_sync_detail_code("", &message) };
    let stage = if error_message.starts_with("tokscale timed out") || report.as_ref().is_some_and(|r| r.remaining > 0) {
        FailureStage::Timeout
    } else if exit_code.is_some()
        || (run_error.is_some()
            && !spawn_failed
            && run_error.as_deref().is_some_and(|m| m.starts_with("tokscale exited")))
    {
        FailureStage::ProcessExit
    } else if spawn_failed {
        FailureStage::Spawn
    } else {
        FailureStage::Unknown
    };
    let failure =
        SyncFailure { code: String::new(), stage: Some(stage), detail_code, exit_code: exit_code.map(i64::from) };
    throttle.complete_attempt(kind, attempt, Some(&failure));
    // A partially successful sync can still import historical usage.
    Ok(Some(AmpSyncResult { changed, report, failure: Some((failure, message)) }))
}

/// What the collector loop should do after an independent Amp import
/// (`loop()`'s `.then` on the import job).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmpFollowUp {
    /// The import wrote threads or another process republished the cache:
    /// full usage + History scan (`runTick('source-sync')`).
    FullScan,
    /// Nothing new: a Today-only tick targeted at Amp publishes sync health.
    TargetedToday,
    Nothing,
}

/// A snapshot of the Amp cache identity taken at a tick's start.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AmpCacheState {
    pub revision: u64,
    pub marker: Option<String>,
}

#[derive(Default)]
struct AmpImporterState {
    in_flight: bool,
    revision: u64,
    published: AmpCacheState,
}

/// Per-collector Amp import bookkeeping: one import at a time, the cache
/// revision bumped when an import writes threads, and the cache marker
/// (`ino:mtime_ns` of `amp-cache/threads`) published by the last full scan.
pub struct AmpImporter {
    cache_dir: PathBuf,
    state: Mutex<AmpImporterState>,
}

/// `ampCacheMarker()` for a directory.
pub fn amp_cache_marker(dir: &Path) -> Option<String> {
    let meta = std::fs::metadata(dir).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let ns = meta.mtime() as i128 * 1_000_000_000 + meta.mtime_nsec() as i128;
        Some(format!("{}:{}", meta.ino(), ns))
    }
    #[cfg(not(unix))]
    {
        let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos();
        Some(format!("0:{mtime}"))
    }
}

impl AmpImporter {
    /// For the default tokscale config dir.
    pub fn new() -> Self {
        Self::with_cache_dir(crate::tokscale_config::amp_cache_threads_dir())
    }

    pub fn with_cache_dir(cache_dir: PathBuf) -> Self {
        Self { cache_dir, state: Mutex::new(AmpImporterState::default()) }
    }

    fn lock(&self) -> MutexGuard<'_, AmpImporterState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn cache_marker(&self) -> Option<String> {
        amp_cache_marker(&self.cache_dir)
    }

    /// An import is running (ticks skip publishing Amp history meanwhile).
    pub fn in_flight(&self) -> bool {
        self.lock().in_flight
    }

    /// `startAmpImport`: run one import unless one is already in flight
    /// (`None` then — join or skip). `Ok(None)` inside when the Amp CLI is
    /// not installed or the throttle refused (no sync, no failure).
    pub fn run(
        &self,
        tokscale: &Tokscale,
        throttle: &SelfSyncThrottle,
        force: &SyncSelection,
        source: &SyncSelection,
        cancel: &CancelToken,
    ) -> Option<Result<Option<AmpSyncResult>, Cancelled>> {
        {
            let mut state = self.lock();
            if state.in_flight {
                return None;
            }
            state.in_flight = true;
        }
        let result = if amp_cli_available() {
            let min = throttle.min_interval_for_tick(force, source, SelfSyncKind::Amp);
            sync_amp(tokscale, throttle, min, cancel)
        } else {
            Ok(None)
        };
        let mut state = self.lock();
        state.in_flight = false;
        if let Ok(Some(r)) = &result
            && r.changed
        {
            state.revision += 1;
        }
        Some(result)
    }

    /// Record a thread-writing import produced outside [`AmpImporter::run`].
    pub fn note_changed(&self) {
        self.lock().revision += 1;
    }

    /// The loop's follow-up for an import this collector started itself.
    pub fn follow_up(&self, outcome: Option<&AmpSyncResult>) -> AmpFollowUp {
        let changed = outcome.is_some_and(|r| r.changed);
        if changed || self.cache_marker() != self.lock().published.marker {
            AmpFollowUp::FullScan
        } else if outcome.is_some() {
            AmpFollowUp::TargetedToday
        } else {
            AmpFollowUp::Nothing
        }
    }

    /// Capture at a tick's start (`tickAmpCacheMarker` + revision).
    pub fn snapshot(&self) -> AmpCacheState {
        let marker = self.cache_marker();
        AmpCacheState { revision: self.lock().revision, marker }
    }

    /// Amp history differs from the last published full scan
    /// (`ampHistoryChanged`; false while an import is in flight).
    pub fn history_changed(&self) -> bool {
        let marker = self.cache_marker();
        let state = self.lock();
        !state.in_flight && (state.revision != state.published.revision || marker != state.published.marker)
    }

    /// After a successful full scan that started from `snapshot` with no
    /// import in flight.
    pub fn mark_published(&self, snapshot: AmpCacheState) {
        self.lock().published = snapshot;
    }
}

impl Default for AmpImporter {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    fn clocked() -> (SelfSyncThrottle, Arc<AtomicI64>) {
        let now = Arc::new(AtomicI64::new(1_000_000));
        let n = now.clone();
        (SelfSyncThrottle::with_clock(Box::new(move || n.load(Ordering::SeqCst))), now)
    }

    use SelfSyncKind::*;

    #[test]
    fn claim_respects_floor_and_backwards_clock() {
        let (t, now) = clocked();
        assert!(t.claim(Cursor, SYNC_MIN_INTERVAL_MS));
        assert!(!t.claim(Cursor, SYNC_MIN_INTERVAL_MS));
        assert!(t.claim(Cursor, 0));
        now.fetch_add(10_000, Ordering::SeqCst);
        assert!(t.claim(Amp, SYNC_MIN_INTERVAL_MS), "kinds are independent");
        assert_eq!(t.ms_until_due(Cursor, SYNC_MIN_INTERVAL_MS), SYNC_MIN_INTERVAL_MS - 10_000);
        now.store(0, Ordering::SeqCst); // clock stepped back
        assert_eq!(t.ms_until_due(Cursor, SYNC_MIN_INTERVAL_MS), 0);
        assert!(t.claim(Cursor, SYNC_MIN_INTERVAL_MS));
    }

    #[test]
    fn failure_raises_source_floor_and_status() {
        let (t, _) = clocked();
        assert!(t.claim(Cursor, 0));
        let a = t.begin_attempt(Cursor);
        assert_eq!(t.sync_status(Cursor).state, SyncState::Pending);
        t.complete_attempt(
            Cursor,
            a,
            Some(&SyncFailure {
                stage: Some(FailureStage::Timeout),
                detail_code: Some("network-timeout"),
                exit_code: Some(-1),
                ..Default::default()
            }),
        );
        let s = t.sync_status(Cursor);
        assert_eq!(s.state, SyncState::Failed);
        assert_eq!(s.failure_code, "sync-timeout");
        assert_eq!(s.failure_stage, "timeout");
        assert_eq!(s.exit_code, None);
        assert_eq!(t.source_floor_ms(Cursor), SYNC_MIN_INTERVAL_MS);
        let source = SyncSelection::Kinds(vec![Cursor]);
        assert_eq!(t.min_interval_for_tick(&SyncSelection::None, &source, Cursor), SYNC_MIN_INTERVAL_MS);
        assert_eq!(t.min_interval_for_tick(&SyncSelection::All, &source, Cursor), 0);
        assert!(t.claim(Cursor, 0));
        let b = t.begin_attempt(Cursor);
        t.complete_attempt(Cursor, b, None);
        assert_eq!(t.sync_status(Cursor).state, SyncState::Ok);
        assert_eq!(t.source_floor_ms(Cursor), SYNC_SOURCE_EVENT_MIN_INTERVAL_MS);
    }

    #[test]
    fn cancel_rolls_back_and_fences() {
        let (t, now) = clocked();
        assert!(t.claim(Amp, 0));
        let a = t.begin_attempt(Amp);
        t.complete_attempt(Amp, a, None);
        now.fetch_add(SYNC_MIN_INTERVAL_MS as i64, Ordering::SeqCst);
        assert!(t.claim(Amp, SYNC_MIN_INTERVAL_MS));
        let b = t.begin_attempt(Amp);
        assert!(t.cancel_attempt(Amp, b));
        // The allowance is returned and the late completion is ignored.
        assert_eq!(t.ms_until_due(Amp, SYNC_MIN_INTERVAL_MS), 0);
        t.complete_attempt(Amp, b, Some(&SyncFailure::default()));
        assert_eq!(t.sync_status(Amp).state, SyncState::Ok);
    }

    #[test]
    fn queue_defers_until_floor_and_acknowledges() {
        let (t, now) = clocked();
        let mut q = SourceSyncQueue::new(&t);
        assert!(t.claim(Cursor, 0));
        q.schedule(Cursor);
        q.schedule(Amp);
        // Amp never synced: due now. Cursor just synced: 10 s floor.
        assert_eq!(q.take_due(&[]), Some(vec![Amp]));
        assert_eq!(q.catch_up_delay(), Some(Duration::from_millis(SYNC_SOURCE_EVENT_MIN_INTERVAL_MS)));
        now.fetch_add(4_000, Ordering::SeqCst);
        assert_eq!(q.catch_up_delay(), Some(Duration::from_millis(6_000)));
        assert_eq!(q.take_due(&[]), None);
        now.fetch_add(6_000, Ordering::SeqCst);
        assert_eq!(q.take_due(&[Amp]), None, "targets limit the drain");
        assert_eq!(q.take_due(&[Cursor]), Some(vec![Cursor]));
        assert_eq!(q.catch_up_delay(), None);
        q.schedule(Cursor);
        assert_eq!(q.acknowledge(&SyncSelection::All), vec![Cursor]);
        assert!(q.is_empty());
        q.restore(&SyncSelection::Kinds(vec![Amp]), Cursor);
        assert!(q.is_empty(), "restore only what was consumed");
        q.restore(&SyncSelection::Kinds(vec![Cursor]), Cursor);
        assert_eq!(q.len(), 1);
        q.stop();
        assert_eq!(q.catch_up_delay(), None);
    }

    #[test]
    fn selection_merge() {
        let a = SyncSelection::Kinds(vec![Cursor]);
        let b = SyncSelection::Kinds(vec![Amp, Cursor]);
        assert_eq!(a.merge(&b), SyncSelection::Kinds(vec![Cursor, Amp]));
        assert_eq!(a.merge(&SyncSelection::All), SyncSelection::All);
        assert_eq!(SyncSelection::None.merge(&SyncSelection::None), SyncSelection::None);
    }

    #[test]
    fn cursor_results() {
        // Installed tokscale 4.25 without a saved account.
        let r = parse_cursor_sync_result(br#"{"synced": false, "rows": 0, "error": "Not authenticated"}"#).unwrap();
        assert!(r.not_authenticated && !r.synced);
        let r = parse_cursor_sync_result(br#"{"synced": true, "rows": 12}"#).unwrap();
        assert_eq!((r.synced, r.rows, r.error), (true, 12, None));
        assert_eq!(parse_cursor_sync_result(br#"{"synced": false, "error": "boom"}"#).unwrap_err(), "boom");
        assert!(parse_cursor_sync_result(b"nope").unwrap_err().contains("invalid JSON"));
        assert!(parse_cursor_sync_result(br#"{"rows": 1}"#).is_err());
    }

    #[test]
    fn legacy_warnings() {
        let one = "acct: Cursor legacy usage unavailable (HTTP 404); kept Billing V2 usage";
        assert!(cursor_legacy_warnings_only(one));
        assert!(cursor_legacy_warnings_only(&format!("{one}; {one}")));
        assert!(!cursor_legacy_warnings_only(&format!("{one}; other failure")));
    }

    #[test]
    fn amp_reports() {
        // Installed tokscale 4.25 with no Amp CLI (exit 1).
        let r = parse_amp_sync_report(
            br#"{"synced": false, "listed": 0, "exported": 0, "unchanged": 0, "failed": 0, "remaining": 0, "complete": false,
                "error": "Amp CLI not found. Install it from https://ampcode.com and run `amp login`."}"#,
        )
        .unwrap();
        assert_eq!(r.exported, Some(0));
        assert!(!r.complete);
        assert!(r.error.unwrap().contains("amp login"));
        let r = parse_amp_sync_report(br#"{"complete": true, "exported": 3, "remaining": 0}"#).unwrap();
        assert_eq!((r.complete, r.exported), (true, Some(3)));
        assert_eq!(parse_amp_sync_report(br#"{"complete": true, "exported": -1}"#).unwrap().exported, None);
    }

    #[test]
    fn classifies_details() {
        assert_eq!(classify_sync_detail_code("cursor", "Not authenticated"), Some("authentication-failed"));
        assert_eq!(classify_sync_detail_code("", "network request timed out"), Some("network-timeout"));
        assert_eq!(classify_sync_detail_code("", "rpc failed"), Some("unknown"));
        assert_eq!(classify_sync_detail_code("antigravity", "rpc failed"), Some("rpc-failed"));
        assert_eq!(classify_sync_detail_code("", "  "), None);
    }

    #[test]
    fn amp_importer_follow_up() {
        let dir = std::env::temp_dir().join(format!("tm-amp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let imp = AmpImporter::with_cache_dir(dir.clone());
        assert!(!imp.history_changed());
        assert_eq!(imp.follow_up(None), AmpFollowUp::Nothing);
        let synced = AmpSyncResult::default();
        assert_eq!(imp.follow_up(Some(&synced)), AmpFollowUp::TargetedToday);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(imp.history_changed(), "another process published the cache");
        assert_eq!(imp.follow_up(Some(&synced)), AmpFollowUp::FullScan);
        imp.mark_published(imp.snapshot());
        assert!(!imp.history_changed());
        imp.note_changed();
        assert!(imp.history_changed());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
