//! Pure scheduling rules the limits runtime applies to a snapshot:
//! reset-boundary refreshes (`limits/resetBoundary.js`), adaptive burn-rate
//! urgency (`limits/burnRate.js`) and retry backoff (`limits/retryPolicy.js`).
//! The runtime owns the timers; everything here is deterministic and takes
//! the clock (and randomness) as arguments.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::model::{LimitProvider, LimitStatus, LimitsSummary, WindowMetric};
use super::scope::{RefreshScope, scheduled_refresh_scope};
use super::util::{iso_from_ms, parse_iso_ms};

// ---------------------------------------------------------------------------
// resetBoundary.js
// ---------------------------------------------------------------------------

/// Refresh this long after a window's advertised reset.
pub const RESET_BOUNDARY_DELAY_MS: i64 = 30_000;
pub const RESET_BOUNDARY_MIN_TIMER_MS: i64 = 5_000;
pub const RESET_BOUNDARY_MAX_TIMER_MS: i64 = 2_147_483_647;

/// The provider/account part of reset and burn keys (deliberately the same
/// shape in both schedulers).
pub fn provider_identity_key(p: &LimitProvider) -> String {
    [&p.provider, &p.account_key, &p.account_email, &p.account_label].map(|s| s.trim()).join(":")
}

/// One window reset the snapshot advertises.
#[derive(Debug, Clone, PartialEq)]
pub struct ResetBoundaryEntry {
    pub reset_at: i64,
    pub key: String,
    pub scope: RefreshScope,
}

/// `limitResetBoundaryEntries`.
pub fn reset_boundary_entries(limits: &LimitsSummary) -> Vec<ResetBoundaryEntry> {
    let mut out = Vec::new();
    for p in &limits.providers {
        let provider_key = provider_identity_key(p);
        let scope = scheduled_refresh_scope(p);
        for w in &p.windows {
            let Some(reset_at) = w.resets_at_ms() else { continue };
            out.push(ResetBoundaryEntry {
                reset_at,
                key: format!("{provider_key}:{}:{}", w.kind.as_str(), iso_from_ms(reset_at)),
                scope: scope.clone(),
            });
        }
    }
    out
}

/// The next reset-boundary refresh (`nextLimitsResetBoundary`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResetBoundary {
    pub refresh_at: i64,
    pub delay_ms: i64,
    pub keys: Vec<String>,
    /// Unique scopes to refresh, in first-seen order.
    pub scopes: Vec<RefreshScope>,
}

pub fn next_reset_boundary(limits: &LimitsSummary, now_ms: i64, attempted: &HashSet<String>) -> Option<ResetBoundary> {
    let mut best: Option<ResetBoundary> = None;
    for entry in reset_boundary_entries(limits) {
        if attempted.contains(&entry.key) {
            continue;
        }
        let candidate = entry.reset_at + RESET_BOUNDARY_DELAY_MS;
        match &mut best {
            Some(b) if candidate > b.refresh_at => {}
            Some(b) if candidate == b.refresh_at => {
                b.keys.push(entry.key);
                if !b.scopes.contains(&entry.scope) {
                    b.scopes.push(entry.scope);
                }
            }
            _ => {
                best = Some(ResetBoundary {
                    refresh_at: candidate,
                    delay_ms: 0,
                    keys: vec![entry.key],
                    scopes: vec![entry.scope],
                })
            }
        }
    }
    best.map(|mut b| {
        b.delay_ms = (b.refresh_at - now_ms).clamp(RESET_BOUNDARY_MIN_TIMER_MS, RESET_BOUNDARY_MAX_TIMER_MS);
        b
    })
}

/// `pruneAttemptedResetBoundaries`: forget attempts for resets no longer
/// advertised.
pub fn prune_attempted_reset_boundaries(limits: &LimitsSummary, attempted: &mut HashSet<String>) {
    let current: HashSet<String> = reset_boundary_entries(limits).into_iter().map(|e| e.key).collect();
    attempted.retain(|k| current.contains(k));
}

// ---------------------------------------------------------------------------
// burnRate.js
// ---------------------------------------------------------------------------

/// Adaptive mode's baseline cadence.
pub const ADAPTIVE_BASE_MS: i64 = 5 * 60_000;
/// Never probe faster than this for urgency.
pub const URGENCY_FLOOR_MS: i64 = 60_000;
/// Aim to see roughly 1/N of what is left consumed between probes.
pub const URGENCY_SAMPLES_AHEAD: f64 = 4.0;
/// A slower burn only decays the estimate (a faster one is adopted at once).
pub const URGENCY_RELEASE_WEIGHT: f64 = 0.3;

fn burn_window_key(w: &super::model::LimitWindow) -> String {
    format!("{}:{}:{}", w.kind.as_str(), w.metric.map(WindowMetric::as_str).unwrap_or(""), w.label.trim())
}

fn measurable(w: &super::model::LimitWindow) -> Option<f64> {
    if w.metric == Some(WindowMetric::Credits) {
        return None;
    }
    w.used_percent.filter(|v| v.is_finite())
}

#[derive(Debug, Clone, PartialEq)]
struct BurnSample {
    used_percent: f64,
    at: i64,
    updated_at: String,
    resets_at: String,
    /// Percentage points per millisecond.
    rate: f64,
}

/// `createLimitsBurnState`: per-window burn estimates for adaptive polling.
#[derive(Debug, Default, Clone)]
pub struct BurnState {
    windows: HashMap<String, BurnSample>,
    attempts: HashMap<String, i64>,
    /// Identities whose urgency probe is dispatched and not yet settled.
    pub in_flight: HashSet<String>,
    /// Identities this runtime has probed successfully (only those measure).
    live: HashSet<String>,
}

impl BurnState {
    pub fn new() -> Self {
        Self::default()
    }

    /// `markLimitsProbeSuccess`: only the runtime's own successful probe
    /// makes an identity measurable.
    pub fn mark_probe_success(&mut self, row: &LimitProvider) {
        self.live.insert(provider_identity_key(row));
    }

    /// `recordLimitsUrgencyAttempt`.
    pub fn record_attempt<'a>(&mut self, keys: impl IntoIterator<Item = &'a String>, now_ms: i64) {
        for k in keys {
            self.attempts.insert(k.clone(), now_ms);
        }
    }

    /// `recordLimitsSample`.
    pub fn record_sample(&mut self, limits: &LimitsSummary, now_ms: i64) {
        for p in &limits.providers {
            if p.status != LimitStatus::Ok {
                continue;
            }
            let Some(updated_at) = p.updated_at.clone().filter(|s| !s.is_empty()) else { continue };
            let identity = provider_identity_key(p);
            if !self.live.contains(&identity) {
                continue;
            }
            for w in &p.windows {
                let Some(used) = measurable(w) else { continue };
                let key = format!("{identity}|{}", burn_window_key(w));
                let resets_at = w.resets_at.clone().unwrap_or_default();
                let Some(prev) = self.windows.get(&key) else {
                    self.windows.insert(
                        key,
                        BurnSample {
                            used_percent: used,
                            at: now_ms,
                            updated_at: updated_at.clone(),
                            resets_at,
                            rate: 0.0,
                        },
                    );
                    continue;
                };
                if prev.updated_at == updated_at {
                    continue;
                }
                let elapsed = now_ms - prev.at;
                let reset = resets_at != prev.resets_at || used < prev.used_percent;
                let mut rate = prev.rate;
                if !reset && elapsed > 0 {
                    let instant = (used - prev.used_percent) / elapsed as f64;
                    rate = if instant >= prev.rate {
                        instant
                    } else {
                        URGENCY_RELEASE_WEIGHT * instant + (1.0 - URGENCY_RELEASE_WEIGHT) * prev.rate
                    };
                }
                self.windows.insert(
                    key,
                    BurnSample { used_percent: used, at: now_ms, updated_at: updated_at.clone(), resets_at, rate },
                );
            }
        }
    }

    /// `pruneLimitsBurnState`.
    pub fn prune(&mut self, limits: &LimitsSummary) {
        let mut identities = HashSet::new();
        let mut windows = HashSet::new();
        for p in &limits.providers {
            let id = provider_identity_key(p);
            for w in &p.windows {
                windows.insert(format!("{id}|{}", burn_window_key(w)));
            }
            identities.insert(id);
        }
        self.windows.retain(|k, _| windows.contains(k));
        self.attempts.retain(|k, _| identities.contains(k));
        self.live.retain(|k| identities.contains(k));
    }

    /// The current burn rate of one window, percentage points per hour.
    pub fn rate_per_hour(&self, row: &LimitProvider, window: &super::model::LimitWindow) -> Option<f64> {
        let key = format!("{}|{}", provider_identity_key(row), burn_window_key(window));
        self.windows.get(&key).map(|s| s.rate * 3_600_000.0)
    }
}

/// An urgency refresh: `keys[i]` is the identity of `scopes[i]`.
#[derive(Debug, Clone, PartialEq)]
pub struct UrgencyRefresh {
    pub refresh_at: i64,
    pub delay_ms: i64,
    pub keys: Vec<String>,
    pub scopes: Vec<RefreshScope>,
}

/// `nextLimitsUrgencyRefresh`: an earlier, account-scoped probe for a quota
/// whose burn rate says it is close to running out. Only ever shortens
/// `base_refresh_ms`, never below `floor_ms`.
pub fn next_urgency_refresh(
    limits: &LimitsSummary,
    state: &BurnState,
    now_ms: i64,
    base_refresh_ms: i64,
    floor_ms: i64,
    samples_ahead: f64,
) -> Option<UrgencyRefresh> {
    if base_refresh_ms <= 0 || base_refresh_ms <= floor_ms {
        return None;
    }
    let samples_ahead = if samples_ahead > 0.0 { samples_ahead } else { URGENCY_SAMPLES_AHEAD };
    let floor = floor_ms.max(0) as f64;
    let mut refresh_at = f64::INFINITY;
    let mut keys: Vec<String> = Vec::new();
    let mut scopes: Vec<RefreshScope> = Vec::new();
    for p in &limits.providers {
        let identity = provider_identity_key(p);
        if state.in_flight.contains(&identity) {
            continue;
        }
        let attempted = *state.attempts.get(&identity).unwrap_or(&0) as f64;
        for w in &p.windows {
            let Some(used) = measurable(w) else { continue };
            let remaining = 100.0 - used;
            if remaining <= 0.0 {
                continue;
            }
            let Some(sample) = state.windows.get(&format!("{identity}|{}", burn_window_key(w))) else { continue };
            if sample.rate <= 0.0 {
                continue;
            }
            let delay = remaining / sample.rate / samples_ahead;
            if delay >= base_refresh_ms as f64 {
                continue;
            }
            let candidate = (sample.at as f64 + delay.max(floor)).max(attempted + floor);
            if candidate > refresh_at {
                continue;
            }
            if candidate < refresh_at {
                refresh_at = candidate;
                keys.clear();
                scopes.clear();
            }
            if !keys.contains(&identity) {
                keys.push(identity.clone());
                scopes.push(scheduled_refresh_scope(p));
            }
        }
    }
    refresh_at.is_finite().then(|| {
        let at = refresh_at.ceil() as i64;
        UrgencyRefresh { refresh_at: at, delay_ms: (at - now_ms).max(0), keys, scopes }
    })
}

// ---------------------------------------------------------------------------
// retryPolicy.js
// ---------------------------------------------------------------------------

pub const DEFAULT_RETRY_BASE_MS: f64 = 5_000.0;
pub const DEFAULT_RETRY_MAX_MS: f64 = 5.0 * 60_000.0;
pub const MAX_RETRY_AFTER_MS: f64 = 60.0 * 60_000.0;
const RETRY_AFTER_JITTER_MAX_MS: f64 = 5_000.0;

/// `RETRYABLE_LIMIT_STATUSES` (the runtime's `timeout` included).
pub fn is_retryable_status(status: &str) -> bool {
    matches!(status, "timeout" | "rateLimited" | "sourceRateLimited" | "unavailable" | "error")
}

fn unit_random(r: f64) -> f64 {
    if r.is_finite() { r.clamp(0.0, 0.999_999_999) } else { 0.5 }
}

/// `parseRetryAfterHeader`: seconds or an HTTP date, capped at an hour.
pub fn parse_retry_after(value: &str, now_ms: i64) -> Option<f64> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.chars().all(|c| c.is_ascii_digit() || c == '.') && raw.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        let secs: f64 = raw.parse().ok()?;
        return Some((secs * 1000.0).clamp(0.0, MAX_RETRY_AFTER_MS));
    }
    let at = parse_iso_ms(raw)?;
    Some(((at - now_ms) as f64).clamp(0.0, MAX_RETRY_AFTER_MS))
}

/// `computeRetryDelayMs`: a server Retry-After (plus ≤10 %/5 s jitter) wins;
/// otherwise equal-jitter exponential backoff from `base_ms` capped at
/// `max_ms`. `random` is a draw in `[0, 1)`.
pub fn compute_retry_delay_ms(
    attempt: u32,
    base_ms: f64,
    max_ms: f64,
    random: f64,
    retry_after_ms: Option<f64>,
) -> f64 {
    if let Some(after) = retry_after_ms.filter(|v| v.is_finite() && *v > 0.0) {
        let bounded = after.min(MAX_RETRY_AFTER_MS);
        let jitter_cap = RETRY_AFTER_JITTER_MAX_MS.min(bounded * 0.1);
        return (bounded + unit_random(random) * jitter_cap).ceil();
    }
    let base = if base_ms.is_finite() && base_ms > 0.0 { base_ms } else { DEFAULT_RETRY_BASE_MS };
    let max = if max_ms.is_finite() && max_ms > 0.0 { max_ms } else { DEFAULT_RETRY_MAX_MS };
    let exponent = attempt.max(1).saturating_sub(1).min(30) as i32;
    let cap = max.min(base * 2f64.powi(exponent));
    (cap / 2.0 + unit_random(random) * (cap / 2.0)).ceil()
}

// ---------------------------------------------------------------------------
// Refresh settings (`collector.js`)
// ---------------------------------------------------------------------------

/// `LIMIT_REFRESH_VALUES`: the fixed intervals settings offer.
pub const LIMIT_REFRESH_VALUES: [u64; 5] = [60_000, 120_000, 300_000, 900_000, 1_800_000];

/// `normalizeLimitsRefreshMs`: one of the offered intervals, else 5 min.
pub fn normalize_limits_refresh_ms(value: Option<u64>) -> u64 {
    value.filter(|v| LIMIT_REFRESH_VALUES.contains(v)).unwrap_or(super::model::DEFAULT_LIMITS_REFRESH_MS)
}

/// `normalizeLimitsRefreshMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RefreshMode {
    #[default]
    Fixed,
    Adaptive,
}

impl RefreshMode {
    pub fn normalize(value: &str) -> Self {
        if value.trim().eq_ignore_ascii_case("adaptive") { RefreshMode::Adaptive } else { RefreshMode::Fixed }
    }

    /// The cadence in effect: adaptive replaces the chosen interval with its
    /// own baseline (the stored interval survives a round trip).
    pub fn effective_refresh_ms(self, stored: Option<u64>) -> u64 {
        match self {
            RefreshMode::Adaptive => ADAPTIVE_BASE_MS as u64,
            RefreshMode::Fixed => normalize_limits_refresh_ms(stored),
        }
    }
}

/// Unique scopes in order (for callers merging boundary/urgency scopes).
pub fn dedupe_scopes(scopes: impl IntoIterator<Item = RefreshScope>) -> Vec<RefreshScope> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for s in scopes {
        let key = serde_json::to_string(&s).unwrap_or_default();
        if seen.insert(key) {
            out.push(s);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::model::normalize_limits_summary;
    use super::*;
    use serde_json::json;

    fn snapshot(used: f64, updated: &str, reset: &str) -> LimitsSummary {
        normalize_limits_summary(&json!({ "providers": [{
            "provider": "claude", "accountKey": "k", "status": "ok", "updatedAt": updated,
            "windows": [
                { "kind": "session", "usedPercent": used, "resetsAt": reset },
                { "kind": "weekly", "usedPercent": 10, "resetsAt": "2026-01-08T00:00:00Z" },
                { "kind": "billing", "metric": "credits", "remaining": 5 }
            ]
        }]}))
    }

    #[test]
    fn reset_boundary_picks_soonest_and_skips_attempted() {
        let s = snapshot(10.0, "2026-01-01T00:00:00Z", "2026-01-01T05:00:00Z");
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        let mut attempted = HashSet::new();
        let next = next_reset_boundary(&s, now, &attempted).unwrap();
        assert_eq!(next.refresh_at, parse_iso_ms("2026-01-01T05:00:30Z").unwrap());
        assert_eq!(next.delay_ms, 5 * 3_600_000 + 30_000);
        assert_eq!(next.scopes[0].account_key, "k");
        attempted.insert(next.keys[0].clone());
        let later = next_reset_boundary(&s, now, &attempted).unwrap();
        assert_eq!(later.refresh_at, parse_iso_ms("2026-01-08T00:00:30Z").unwrap());
        // A past boundary still fires, after the minimum timer.
        let past = next_reset_boundary(&s, parse_iso_ms("2026-02-01T00:00:00Z").unwrap(), &HashSet::new()).unwrap();
        assert_eq!(past.delay_ms, RESET_BOUNDARY_MIN_TIMER_MS);
        attempted.insert("stale".into());
        prune_attempted_reset_boundaries(&s, &mut attempted);
        assert_eq!(attempted.len(), 1);
    }

    #[test]
    fn burn_rate_requires_live_identity_and_shortens_interval() {
        let reset = "2026-01-01T05:00:00Z";
        let t0 = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        let mut state = BurnState::new();
        let first = snapshot(80.0, "2026-01-01T00:00:00Z", reset);
        state.record_sample(&first, t0);
        assert!(state.windows.is_empty(), "not probed by this runtime yet");
        state.mark_probe_success(&first.providers[0]);
        state.record_sample(&first, t0);
        // +8 pp in 2 minutes: 20 pp left at 4 pp/min → ttl 5 min, /4 = 75 s.
        let t1 = t0 + 120_000;
        let second = snapshot(88.0, "2026-01-01T00:02:00Z", reset);
        state.record_sample(&second, t1);
        let due = next_urgency_refresh(&second, &state, t1, 300_000, URGENCY_FLOOR_MS, URGENCY_SAMPLES_AHEAD).unwrap();
        assert_eq!(due.refresh_at, t1 + URGENCY_FLOOR_MS);
        assert_eq!(due.keys, ["claude:k::"]);
        // Base already at the floor: nothing to add.
        assert!(next_urgency_refresh(&second, &state, t1, 60_000, 60_000, 4.0).is_none());
        // A slower interval only decays the estimate.
        let third = snapshot(89.0, "2026-01-01T00:04:00Z", reset);
        state.record_sample(&third, t1 + 120_000);
        let rate = state.rate_per_hour(&third.providers[0], &third.providers[0].windows[0]).unwrap();
        assert!((rate - (0.3 * 30.0 + 0.7 * 240.0)).abs() < 1e-6, "{rate}");
        state.in_flight.insert("claude:k::".into());
        assert!(next_urgency_refresh(&third, &state, t1, 300_000, 60_000, 4.0).is_none());
    }

    #[test]
    fn retry_delays() {
        assert_eq!(compute_retry_delay_ms(1, 5_000.0, 300_000.0, 0.0, None), 2_500.0);
        assert_eq!(compute_retry_delay_ms(3, 5_000.0, 300_000.0, 0.999_999_999_9, None), 20_000.0);
        assert_eq!(compute_retry_delay_ms(20, 5_000.0, 300_000.0, 0.0, None), 150_000.0);
        assert_eq!(compute_retry_delay_ms(1, 5_000.0, 300_000.0, 0.5, Some(10_000.0)), 10_500.0);
        assert_eq!(parse_retry_after("30", 0), Some(30_000.0));
        assert_eq!(parse_retry_after("999999", 0), Some(MAX_RETRY_AFTER_MS));
        let now = parse_iso_ms("2026-01-01T00:00:00Z").unwrap();
        assert_eq!(parse_retry_after("Thu, 01 Jan 2026 00:01:00 GMT", now), Some(60_000.0));
        assert!(is_retryable_status("timeout") && !is_retryable_status("unauthorized"));
        assert_eq!(normalize_limits_refresh_ms(Some(42)), 300_000);
        assert_eq!(RefreshMode::normalize("Adaptive").effective_refresh_ms(Some(60_000)), 300_000);
        assert_eq!(RefreshMode::Fixed.effective_refresh_ms(Some(60_000)), 60_000);
    }
}
