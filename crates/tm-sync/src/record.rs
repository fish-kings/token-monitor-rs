//! The local device record (`collector.js`'s `summary`) built from the
//! rewrite's typed snapshot: what [`crate::payload::serialize_sync_payload`]
//! sends to a Hub.
//!
//! Field names follow upstream's wire shape (`usage.js` `emptyPeriod` /
//! `emptySession`). Counters tm-core does not track (`unclassifiedTokens`,
//! `timedTokens`, `modelThroughput`, live activity, context windows) are left
//! off rather than sent as zeros, so a Hub's normalizer treats them as
//! unavailable.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use tm_core::UsageSummary;
use tm_core::device::LocalDevice;
use tm_core::limits::model::LimitsSummary;
use tm_core::usage::{Period, Session, Totals};

/// `agentRuntime` the desktop app reports (upstream's widget runtime, so
/// hubs and peers label it "Widget").
pub const DESKTOP_AGENT_RUNTIME: &str = "electron-widget";

/// A JSON number that prints like JavaScript (`5`, not `5.0`).
pub fn js_number(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        Value::from(value as i64)
    } else if value.is_finite() {
        json!(value)
    } else {
        Value::Null
    }
}

/// Rewrites integral floats as integers throughout `value`, so typed values
/// (tm-core's `f64` fields) serialize the way `JSON.stringify` writes them.
pub fn js_normalize_numbers(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            if let Some(f) = n.as_f64() {
                *value = js_number(f);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(js_normalize_numbers),
        Value::Object(map) => map.values_mut().for_each(js_normalize_numbers),
        _ => {}
    }
}

/// A limits summary as wire JSON (integral numbers without `.0`).
pub fn limits_json(summary: &tm_core::limits::model::LimitsSummary) -> Value {
    let mut value = summary.to_value();
    js_normalize_numbers(&mut value);
    value
}

/// `Number(cost.toFixed(6))`.
pub fn round6(value: f64) -> f64 {
    (value * 1e6).round() / 1e6
}

fn iso(ms: Option<i64>) -> String {
    ms.and_then(chrono::DateTime::from_timestamp_millis)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

fn token_map(map: &BTreeMap<String, Totals>, pick: impl Fn(&Totals) -> f64) -> Value {
    Value::Object(map.iter().map(|(k, t)| (k.clone(), js_number(pick(t)))).collect())
}

/// One session in upstream's `emptySession` shape.
pub fn session_json(session: &Session) -> Value {
    let t = &session.totals;
    let mut s = Map::new();
    s.insert("client".into(), json!(session.client));
    s.insert("sessionId".into(), json!(session.session_id));
    s.insert("totalTokens".into(), js_number(t.tokens as f64));
    s.insert("costUsd".into(), js_number(round6(t.cost_usd)));
    s.insert("messageCount".into(), js_number(session.message_count as f64));
    s.insert("outputTokens".into(), js_number(t.output as f64));
    s.insert("cacheReadTokens".into(), js_number(t.cache_read as f64));
    s.insert("cacheWriteTokens".into(), js_number(t.cache_write as f64));
    s.insert("timedOutputTokens".into(), js_number(session.timed_output_tokens as f64));
    s.insert("timedDurationMs".into(), js_number(session.timed_duration_ms as f64));
    s.insert("startedAt".into(), json!(iso(session.first_active_ms)));
    s.insert("lastUsedAt".into(), json!(iso(session.last_active_ms)));
    s.insert("projectId".into(), json!(session.project_key));
    s.insert("projectLabel".into(), json!(session.project_label));
    s.insert("title".into(), json!(session.title));
    s.insert("models".into(), token_map(&session.models, |m| m.tokens as f64));
    s.insert("modelCosts".into(), token_map(&session.models, |m| round6(m.cost_usd)));
    s.insert(
        "providers".into(),
        Value::Object(session.providers.iter().map(|(k, v)| (k.clone(), js_number(*v as f64))).collect()),
    );
    Value::Object(s)
}

/// One period in upstream's normalized shape.
pub fn period_json(period: &Period, include_sessions: bool) -> Value {
    let t = &period.totals;
    let mut p = Map::new();
    p.insert("totalTokens".into(), js_number(t.tokens as f64));
    p.insert("costUsd".into(), js_number(round6(t.cost_usd)));
    p.insert("cacheReadTokens".into(), js_number(t.cache_read as f64));
    p.insert("cacheWriteTokens".into(), js_number(t.cache_write as f64));
    p.insert("outputTokens".into(), js_number(t.output as f64));
    p.insert("timedOutputTokens".into(), js_number(period.timed_output_tokens as f64));
    p.insert("timedDurationMs".into(), js_number(period.timed_duration_ms as f64));
    p.insert("clients".into(), token_map(&period.clients, |c| c.tokens as f64));
    p.insert("clientCosts".into(), token_map(&period.clients, |c| round6(c.cost_usd)));
    p.insert("clientCacheReads".into(), token_map(&period.clients, |c| c.cache_read as f64));
    p.insert("clientCacheWrites".into(), token_map(&period.clients, |c| c.cache_write as f64));
    p.insert("clientOutputs".into(), token_map(&period.clients, |c| c.output as f64));
    p.insert("models".into(), token_map(&period.models, |m| m.tokens as f64));
    p.insert("modelCosts".into(), token_map(&period.models, |m| round6(m.cost_usd)));
    p.insert("modelCacheReads".into(), token_map(&period.models, |m| m.cache_read as f64));
    p.insert("modelCacheWrites".into(), token_map(&period.models, |m| m.cache_write as f64));
    p.insert("modelOutputs".into(), token_map(&period.models, |m| m.output as f64));
    p.insert(
        "clientModels".into(),
        Value::Object(
            period
                .client_models
                .iter()
                .map(|(c, models)| (c.clone(), token_map(models, |m| m.tokens as f64)))
                .collect(),
        ),
    );
    p.insert(
        "clientModelCosts".into(),
        Value::Object(
            period
                .client_models
                .iter()
                .map(|(c, models)| (c.clone(), token_map(models, |m| round6(m.cost_usd))))
                .collect(),
        ),
    );
    if include_sessions {
        p.insert(
            "sessions".into(),
            Value::Object(period.sessions.iter().map(|(k, s)| (k.clone(), session_json(s))).collect()),
        );
    }
    Value::Object(p)
}

/// Everything the device record needs besides the usage snapshot.
#[derive(Debug, Clone, Default)]
pub struct RecordContext<'a> {
    pub device_id: &'a str,
    pub local: Option<&'a LocalDevice>,
    pub agent_version: &'a str,
    pub agent_runtime: &'a str,
    /// ISO collection time.
    pub updated_at: &'a str,
    pub projects_enabled: bool,
    pub tracked_clients: &'a [String],
    pub limits: Option<&'a LimitsSummary>,
    /// Upstream-shaped History (`history.js` output), when available.
    pub history: Option<Value>,
    /// `periodWindows` (`{today: {key, startsAt, endsAt}, month: …}`).
    pub period_windows: Option<Value>,
    pub sync_upload_interval_ms: Option<u64>,
}

/// The collector `summary` for this device.
pub fn device_record(summary: &UsageSummary, ctx: &RecordContext<'_>) -> Value {
    let mut r = Map::new();
    r.insert("deviceId".into(), json!(ctx.device_id));
    if let Some(local) = ctx.local {
        r.insert("hostname".into(), json!(local.hostname));
        r.insert("platform".into(), json!(local.platform));
        r.insert("deviceKind".into(), json!(local.kind.id()));
        if !local.os_name.is_empty() {
            r.insert("osName".into(), json!(local.os_name));
        }
        if !local.os_version.is_empty() {
            r.insert("osVersion".into(), json!(local.os_version));
        }
    }
    r.insert("updatedAt".into(), json!(ctx.updated_at));
    r.insert("agentVersion".into(), json!(ctx.agent_version));
    if !ctx.agent_runtime.is_empty() {
        r.insert("agentRuntime".into(), json!(ctx.agent_runtime));
    }
    r.insert("projectsEnabled".into(), json!(ctx.projects_enabled));
    r.insert("trackedClients".into(), json!(ctx.tracked_clients));
    if let Some(interval) = ctx.sync_upload_interval_ms {
        r.insert("syncUploadIntervalMs".into(), json!(interval));
    }
    if let Some(windows) = &ctx.period_windows {
        r.insert("periodWindows".into(), windows.clone());
    }
    r.insert("historyAvailable".into(), json!(ctx.history.is_some()));
    if let Some(history) = &ctx.history {
        r.insert("history".into(), history.clone());
    }
    r.insert("today".into(), period_json(&summary.today, true));
    r.insert("month".into(), period_json(&summary.month, true));
    r.insert("allTime".into(), period_json(&summary.all_time, false));
    r.insert("limits".into(), ctx.limits.map(LimitsSummary::to_value).unwrap_or_else(|| json!({ "providers": [] })));
    Value::Object(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::{PayloadOptions, serialize_sync_payload};

    fn sample() -> UsageSummary {
        let mut s = UsageSummary::default();
        let totals = Totals { tokens: 120, cost_usd: 0.5, cache_read: 80, cache_write: 5, output: 10, unpriced: 0 };
        s.today.totals = totals.clone();
        s.today.clients.insert("codex".into(), totals.clone());
        s.today.models.insert("gpt-5".into(), totals.clone());
        s.today.client_models.entry("codex".into()).or_default().insert("gpt-5".into(), totals.clone());
        s.today.sessions.insert(
            "codex:s1".into(),
            Session {
                client: "codex".into(),
                session_id: "s1".into(),
                title: "Private".into(),
                totals: totals.clone(),
                last_active_ms: Some(1_767_225_600_000),
                ..Default::default()
            },
        );
        s.month = s.today.clone();
        s.all_time = s.today.clone();
        s
    }

    #[test]
    fn record_has_upstream_shape_and_payload_strips_private_text() {
        let local = LocalDevice { hostname: "mbp".into(), platform: "darwin-arm64".into(), ..Default::default() };
        let ctx = RecordContext {
            device_id: "mbp",
            local: Some(&local),
            agent_version: "0.1.0",
            agent_runtime: DESKTOP_AGENT_RUNTIME,
            updated_at: "2026-01-01T00:00:00.000Z",
            projects_enabled: true,
            ..Default::default()
        };
        let record = device_record(&sample(), &ctx);
        assert_eq!(record["today"]["totalTokens"], 120);
        assert_eq!(record["today"]["costUsd"], 0.5);
        assert_eq!(record["today"]["clients"]["codex"], 120);
        assert_eq!(record["today"]["clientModels"]["codex"]["gpt-5"], 120);
        assert_eq!(record["today"]["sessions"]["codex:s1"]["lastUsedAt"], "2026-01-01T00:00:00.000Z");
        assert!(record["allTime"].get("sessions").is_none());
        assert_eq!(record["deviceKind"], "computer");
        let wire = serialize_sync_payload(&record, &PayloadOptions::default()).payload;
        assert!(wire["today"]["sessions"]["codex:s1"].get("title").is_none());
        assert_eq!(wire["limits"]["providers"], json!([]));
        assert_eq!(js_number(5.0), json!(5));
    }
}
