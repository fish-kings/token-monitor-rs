//! Device-runtime glue: upstream `src/electron/deviceRuntimeCoordinator.js`
//! (limits invalidation plans and refresh outcomes) and
//! `historyFallbackForDevices` (`src/electron/syncedFixedPeriod.js`): a
//! synced range (Yesterday, This week, Last 7/30 days) derived from every
//! device's History when no device published the range itself.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use tm_core::PeriodKind;
use tm_core::history::{Bucket, Day, History};
use tm_core::ranges;
use tm_core::usage::Period;

// ------------------------------------------------------------ limits glue
//
// `settingsLimitInvalidationPlan` drives credential-change invalidation
// (`TokenMonitor::refresh_limit_provider`). `limitRefreshOutcome` maps a
// runtime answer; the rewrite's limits service refreshes fire-and-forget, so
// it has no caller yet (tests keep it in parity).

/// One limits invalidation (`settingsLimitInvalidationPlan` entries).
#[derive(Debug, Clone, PartialEq)]
pub struct LimitInvalidation {
    pub provider: String,
    /// `scope.source` override (`minimax` → `api`, `muse` → `web`).
    pub source: Option<&'static str>,
    pub reason: &'static str,
    /// `options.clear`: drop readings unless the change preserves them.
    pub clear: bool,
}

/// `settingsLimitInvalidationPlan(runtimeChange, ensureProvider)`:
/// `scopes` are `(provider, preserveReadings)`.
pub fn settings_limit_invalidation_plan(scopes: &[(String, bool)], ensure_provider: &str) -> Vec<LimitInvalidation> {
    let mut scopes = scopes.to_vec();
    if !ensure_provider.is_empty() && !scopes.iter().any(|(p, _)| p == ensure_provider) {
        scopes.push((ensure_provider.to_string(), false));
    }
    scopes
        .into_iter()
        .map(|(provider, preserve)| LimitInvalidation {
            source: match provider.as_str() {
                "minimax" => Some("api"),
                "muse" => Some("web"),
                _ => None,
            },
            provider,
            reason: "settings-change",
            clear: !preserve,
        })
        .collect()
}

#[allow(dead_code)]
/// `limitRefreshOutcome`: what a user-started limits refresh came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LimitRefreshOutcome {
    Ok,
    /// The provider asked to back off until `retry_at`.
    Cooldown {
        retry_at: String,
    },
    /// The runtime is stopped or the provider is off.
    Unavailable,
    Failed(String),
}

#[allow(dead_code)]
/// `limitRefreshOutcome(result)` over the runtime's JSON answer (`false`,
/// `{deferred, retryAt}`, `{superseded, reason}`, `{error}`).
pub fn limit_refresh_outcome(result: &Value) -> LimitRefreshOutcome {
    if result == &Value::Bool(false) {
        return LimitRefreshOutcome::Unavailable;
    }
    let truthy = |k: &str| result.get(k).is_some_and(|v| !matches!(v, Value::Null | Value::Bool(false)));
    if truthy("deferred") {
        let retry_at = result.get("retryAt").and_then(Value::as_str).unwrap_or("").to_string();
        return LimitRefreshOutcome::Cooldown { retry_at };
    }
    if truthy("superseded") {
        return if result.get("reason").and_then(Value::as_str) == Some("disabled") {
            LimitRefreshOutcome::Unavailable
        } else {
            LimitRefreshOutcome::Ok
        };
    }
    if let Some(error) = result.get("error").filter(|e| !e.is_null()) {
        let message = error.get("message").and_then(Value::as_str).map(String::from).unwrap_or_else(|| match error {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        });
        return LimitRefreshOutcome::Failed(message);
    }
    LimitRefreshOutcome::Ok
}

// --------------------------------------------------------- history fallback

fn num(value: Option<&Value>) -> f64 {
    value.and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(0.0)
}

fn count(value: Option<&Value>) -> u64 {
    num(value).max(0.0).round() as u64
}

fn bucket(value: &Value) -> Bucket {
    Bucket {
        tokens: count(value.get("tokens")),
        cost: num(value.get("cost")),
        messages: count(value.get("messages")),
        unpriced: count(value.get("unpricedTokens")),
        cache_read: count(value.get("cacheReadTokens")),
        cache_write: count(value.get("cacheWriteTokens")),
        output: count(value.get("outputTokens")),
        unclassified: count(value.get("unclassifiedTokens")),
    }
}

fn buckets(value: Option<&Value>) -> BTreeMap<String, Bucket> {
    value.and_then(Value::as_object).into_iter().flatten().map(|(k, v)| (k.clone(), bucket(v))).collect()
}

/// A synced History's `daily` rows (`history.js` contributions) as [`Day`]s.
pub fn history_from_json(history: &Value) -> Option<History> {
    let daily = history.get("daily")?.as_array()?;
    let daily = daily
        .iter()
        .filter_map(|row| {
            let date = row.get("date")?.as_str()?.to_string();
            Some(Day {
                date,
                tokens: count(row.get("tokens")),
                cost: num(row.get("cost")),
                unpriced: count(row.get("unpricedTokens")),
                messages: count(row.get("messages")),
                cache_read: count(row.get("cacheReadTokens")),
                cache_write: count(row.get("cacheWriteTokens")),
                output: count(row.get("outputTokens")),
                unclassified: count(row.get("unclassifiedTokens")),
                active_time_ms: count(row.get("activeTimeMs")),
                per_client: buckets(row.get("perClient")),
                per_model: buckets(row.get("perModel")),
                token_intensity: 0,
                cost_intensity: 0,
            })
        })
        .collect();
    Some(History { daily, ..History::default() })
}

/// One device's input to [`history_fallback_for_devices`].
pub struct HistorySource {
    pub device_id: String,
    /// `None` when the device did not publish a usable History.
    pub history: Option<History>,
    /// The device's own Today (`currentKey`) and its live Today period.
    pub today_key: String,
    pub live_today: Option<Period>,
    /// Whether the device has any usage at all (`sourceParticipatesInUsage`).
    pub participates: bool,
}

/// `historyFallbackForDevices(selection, devices, histories)`: the range for
/// every participating device (`[{deviceId, period, range}]`), or `None`
/// when any device's History is missing (never silent zeroes).
pub fn history_fallback_for_devices(
    kind: PeriodKind,
    sources: &[HistorySource],
    week_starts_on: u32,
) -> Option<Vec<Value>> {
    if !kind.is_range() || sources.iter().any(|s| s.history.is_none()) {
        return None;
    }
    let mut out = Vec::new();
    for source in sources.iter().filter(|s| s.participates) {
        let history = source.history.as_ref()?;
        let range =
            ranges::history_range(history, kind, &source.today_key, week_starts_on, source.live_today.as_ref())?;
        out.push(json!({
            "deviceId": source.device_id,
            "period": tm_sync::record::period_json(&range.period, false),
            "range": { "start": range.start, "end": range.end },
        }));
    }
    Some(out)
}

/// The merged range of [`history_fallback_for_devices`]'s rows.
pub fn merged_fallback_period(rows: &[Value]) -> Period {
    let periods: Vec<Period> = rows.iter().map(|r| crate::sync::period::period_from_json(&r["period"])).collect();
    tm_core::usage::merge_periods(periods.iter())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn invalidation_plan_and_outcomes() {
        let plan = settings_limit_invalidation_plan(&[("codex".into(), true)], "minimax");
        assert_eq!(plan.len(), 2);
        assert!(!plan[0].clear);
        assert_eq!((plan[1].source, plan[1].clear), (Some("api"), true));
        assert_eq!(limit_refresh_outcome(&json!(false)), LimitRefreshOutcome::Unavailable);
        assert_eq!(
            limit_refresh_outcome(&json!({"deferred": true, "retryAt": "x"})),
            LimitRefreshOutcome::Cooldown { retry_at: "x".into() }
        );
        assert_eq!(
            limit_refresh_outcome(&json!({"superseded": true, "error": {"message": "a"}})),
            LimitRefreshOutcome::Ok
        );
        assert_eq!(
            limit_refresh_outcome(&json!({"error": {"message": "boom"}})),
            LimitRefreshOutcome::Failed("boom".into())
        );
        assert_eq!(limit_refresh_outcome(&json!({})), LimitRefreshOutcome::Ok);
    }

    #[::core::prelude::v1::test]
    fn history_fallback_needs_every_history() {
        let history = history_from_json(&json!({ "daily": [
            { "date": "2026-12-20", "tokens": 100, "cost": 1.0, "perClient": { "codex": { "tokens": 100, "cost": 1.0 } } },
            { "date": "2026-12-21", "tokens": 50, "cost": 0.5, "perClient": { "claude": { "tokens": 50, "cost": 0.5 } } },
        ]}))
        .unwrap();
        let source = |id: &str, history: Option<History>| HistorySource {
            device_id: id.into(),
            history,
            today_key: "2026-12-22".into(),
            live_today: None,
            participates: true,
        };
        let rows =
            history_fallback_for_devices(PeriodKind::Yesterday, &[source("a", Some(history.clone()))], 1).unwrap();
        assert_eq!(rows[0]["range"]["start"], "2026-12-21");
        let merged = merged_fallback_period(&rows);
        assert_eq!(merged.totals.tokens, 50);
        assert!(merged.clients.contains_key("claude"));
        assert!(
            history_fallback_for_devices(PeriodKind::Yesterday, &[source("a", Some(history)), source("b", None)], 1)
                .is_none()
        );
        assert!(history_fallback_for_devices(PeriodKind::Today, &[], 1).is_none());
    }
}
