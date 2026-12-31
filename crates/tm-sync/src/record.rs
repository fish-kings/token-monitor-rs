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
use tm_core::history::{Bucket, History};
use tm_core::limits::model::{LimitsSummary, shared_limits};
use tm_core::session_live::normalize_reasoning_effort;
use tm_core::sessions::is_reasoning_effort_client;
use tm_core::usage::{Period, Session, Totals, normalize_latest_model};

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
    // Identity links (`PAST_DAY_IDENTITY_FIELDS`, collector.js:793): the
    // reader keeps subagent groups and native ids only when these travel.
    let m = &session.meta;
    for (key, value) in [
        ("sessionKind", &m.session_kind),
        ("nativeSessionId", &m.native_session_id),
        ("t3ThreadId", &m.t3_thread_id),
        ("parentSessionId", &m.parent_session_id),
        ("parentClient", &m.parent_client),
    ] {
        if !value.is_empty() {
            s.insert(key.into(), json!(value));
        }
    }
    if m.t3_parent_link {
        s.insert("t3ParentLink".into(), json!(true));
    }
    // Only what `normalizeSession` admits, and nothing when unknown.
    if let Some(model) = m.latest_model.as_deref().and_then(|v| normalize_latest_model(v, &session.client)) {
        s.insert("latestModel".into(), json!(model));
    }
    if is_reasoning_effort_client(&session.client)
        && let Some(effort) = normalize_reasoning_effort(m.reasoning_effort.as_deref())
    {
        s.insert("reasoningEffort".into(), json!(effort));
    }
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
    p.insert("timedTokens".into(), js_number(period.timed_tokens as f64));
    if !period.model_throughput_unknown {
        p.insert("modelThroughput".into(), tm_core::usage::throughput_map_to_json(&period.model_throughput));
    }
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

fn history_bucket(bucket: &Bucket, client: bool, components: bool) -> Value {
    let mut b = Map::new();
    b.insert("tokens".into(), js_number(bucket.tokens as f64));
    b.insert("cost".into(), js_number(bucket.cost));
    if client {
        b.insert("messages".into(), js_number(bucket.messages as f64));
    }
    if components {
        b.insert("unclassifiedTokens".into(), js_number(bucket.unclassified as f64));
    }
    let unpriced = bucket.unpriced.min(bucket.tokens);
    if unpriced > 0 {
        b.insert("unpricedTokens".into(), js_number(unpriced as f64));
    }
    if components {
        for (key, value) in [
            ("cacheReadTokens", bucket.cache_read),
            ("cacheWriteTokens", bucket.cache_write),
            ("outputTokens", bucket.output),
        ] {
            if value > 0 {
                b.insert(key.into(), js_number(value as f64));
            }
        }
    }
    Value::Object(b)
}

fn history_buckets(map: &tm_core::history::BucketMap, client: bool, components: bool) -> Value {
    Value::Object(map.iter().map(|(k, v)| (k.clone(), history_bucket(v, client, components))).collect())
}

/// A History (`history.js` `normalizeHistory` output) in upstream's wire
/// shape: what `summary.history` carries to a Hub or iCloud.
pub fn history_json(history: &History) -> Value {
    let daily: Vec<Value> = history
        .daily
        .iter()
        .map(|d| {
            let mut row = Map::new();
            row.insert("date".into(), json!(d.date));
            row.insert("tokens".into(), js_number(d.tokens as f64));
            row.insert("cost".into(), js_number(d.cost));
            if d.unpriced > 0 {
                row.insert("unpricedTokens".into(), js_number(d.unpriced as f64));
            }
            row.insert("messages".into(), js_number(d.messages as f64));
            row.insert("cacheReadTokens".into(), js_number(d.cache_read as f64));
            row.insert("cacheWriteTokens".into(), js_number(d.cache_write as f64));
            row.insert("outputTokens".into(), js_number(d.output as f64));
            row.insert("unclassifiedTokens".into(), js_number(d.unclassified as f64));
            row.insert("tokenComponentsAvailable".into(), json!(d.unclassified == 0));
            row.insert("activeTimeMs".into(), js_number(d.active_time_ms as f64));
            row.insert("perClient".into(), history_buckets(&d.per_client, true, true));
            row.insert("perModel".into(), history_buckets(&d.per_model, false, true));
            row.insert("tokenIntensity".into(), json!(d.token_intensity));
            row.insert("costIntensity".into(), json!(d.cost_intensity));
            row.insert("intensity".into(), json!(d.cost_intensity));
            Value::Object(row)
        })
        .collect();
    let daily_totals: Vec<Value> = history
        .daily_totals
        .iter()
        .map(|d| {
            json!({
                "date": d.date,
                "tokens": js_number(d.tokens as f64),
                "cost": js_number(d.cost),
                "activeTimeMs": js_number(d.active_time_ms as f64),
            })
        })
        .collect();
    let monthly: Vec<Value> = history
        .monthly
        .iter()
        .map(|m| {
            let mut row = Map::new();
            row.insert("month".into(), json!(m.month));
            row.insert("tokens".into(), js_number(m.tokens as f64));
            row.insert("cost".into(), js_number(m.cost));
            row.insert("activeTimeMs".into(), js_number(m.active_time_ms as f64));
            row.insert("perClient".into(), history_buckets(&m.per_client, true, false));
            row.insert("perModel".into(), history_buckets(&m.per_model, false, false));
            if m.unpriced > 0 {
                row.insert("unpricedTokens".into(), js_number(m.unpriced as f64));
            }
            Value::Object(row)
        })
        .collect();
    let s = &history.summary;
    let mut summary = Map::new();
    summary.insert("totalTokens".into(), js_number(s.total_tokens as f64));
    summary.insert("totalCost".into(), js_number(s.total_cost));
    summary.insert("activeDays".into(), js_number(s.active_days as f64));
    summary.insert("activeDaysComplete".into(), json!(true));
    summary.insert("currentStreak".into(), js_number(s.current_streak as f64));
    summary.insert("longestStreak".into(), js_number(s.longest_streak as f64));
    if s.unpriced > 0 {
        summary.insert("unpricedTokens".into(), js_number(s.unpriced as f64));
    }
    summary.insert("peakDayTokens".into(), js_number(s.peak_day_tokens as f64));
    summary.insert("favoriteModel".into(), json!(s.favorite_model));
    summary.insert("messages".into(), js_number(s.messages as f64));
    summary.insert("activeTimeMs".into(), js_number(s.active_time_ms as f64));
    if let Some(m) = &s.time_metrics {
        summary.insert(
            "timeMetrics".into(),
            json!({
                "totalActiveTimeMs": m.total_active_time_ms,
                "longestContinuousMs": m.longest_continuous_ms,
                "maxConcurrentSessions": m.max_concurrent_sessions,
                "sessionCount": m.session_count,
            }),
        );
    }
    json!({ "daily": daily, "dailyTotals": daily_totals, "monthly": monthly, "summary": summary })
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
    /// Upstream-shaped History (`history.js` output), when collected
    /// ([`history_json`]).
    pub history: Option<Value>,
    /// `historyEnabled === false`: `historyAvailable: false`, `history: null`.
    pub history_disabled: bool,
    /// `periodWindows` (`{today: {key, startsAt, endsAt}, month: …}`).
    pub period_windows: Option<Value>,
    pub sync_upload_interval_ms: Option<u64>,
    /// `clientStatus`: `active` / `waiting` / `missing` per tracked client.
    pub client_status: Option<Value>,
    /// `clientHealth` (`deriveClientHealth`), attached after `history`.
    pub client_health: Option<Value>,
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
    if let Some(status) = &ctx.client_status {
        r.insert("clientStatus".into(), status.clone());
    }
    if let Some(interval) = ctx.sync_upload_interval_ms {
        r.insert("syncUploadIntervalMs".into(), json!(interval));
    }
    if let Some(windows) = &ctx.period_windows {
        r.insert("periodWindows".into(), windows.clone());
    }
    r.insert("historyAvailable".into(), json!(!ctx.history_disabled));
    if ctx.history_disabled {
        r.insert("history".into(), Value::Null);
    } else if let Some(history) = &ctx.history {
        r.insert("history".into(), history.clone());
    }
    if let Some(health) = &ctx.client_health {
        r.insert("clientHealth".into(), health.clone());
    }
    r.insert("today".into(), period_json(&summary.today, true));
    r.insert("month".into(), period_json(&summary.month, true));
    r.insert("allTime".into(), period_json(&summary.all_time, false));
    r.insert(
        "limits".into(),
        ctx.limits.map(|l| shared_limits(l).to_value()).unwrap_or_else(|| json!({ "providers": [] })),
    );
    Value::Object(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::{PayloadOptions, serialize_sync_payload};

    #[test]
    fn session_json_keeps_identity_links() {
        let mut session = Session { client: "claude".into(), session_id: "kid".into(), ..Default::default() };
        session.meta.parent_session_id = "root".into();
        session.meta.native_session_id = "n-1".into();
        let v = session_json(&session);
        assert_eq!(v["parentSessionId"], "root");
        assert_eq!(v["nativeSessionId"], "n-1");
        assert!(v.get("parentClient").is_none() && v.get("t3ParentLink").is_none());
    }

    fn with_model(client: &str, model: Option<&str>, effort: Option<&str>) -> Session {
        let mut session = Session { client: client.into(), session_id: "s1".into(), ..Default::default() };
        session.meta.latest_model = model.map(Into::into);
        session.meta.reasoning_effort = effort.map(Into::into);
        session
    }

    #[test]
    fn session_json_names_the_latest_model_and_effort() {
        let of = |client: &str, model: Option<&str>, effort: Option<&str>| {
            let sent = session_json(&with_model(client, model, effort));
            // The reader takes over exactly what was sent.
            let read = crate::normalize::normalize_session(&sent, "").unwrap();
            for field in ["latestModel", "reasoningEffort"] {
                assert_eq!(read.get(field), sent.get(field), "{client} {field}");
            }
            let text = |field: &str| sent.get(field).map(|v| v.as_str().unwrap().to_string());
            (text("latestModel"), text("reasoningEffort"))
        };
        let pair = |model: Option<&str>, effort: Option<&str>| (model.map(String::from), effort.map(String::from));
        assert_eq!(of("claude", Some("claude-fable-5-2"), Some("high")), pair(Some("claude-fable-5-2"), Some("high")));
        assert_eq!(of("codex", Some(" GPT-5.5 "), Some(" xhigh ")), pair(Some("gpt-5.5"), Some("xhigh")));
        // Spelled like the session's `models` keys.
        assert_eq!(of("antigravity", Some("model_placeholder_m669"), None), pair(Some("gemini-4-hydrogen"), None));
        // Unknown: left off, not sent as null.
        assert_eq!(of("claude", None, None), pair(None, None));
        assert_eq!(of("claude", Some("  "), Some("unknown")), pair(None, None));
        // Only Claude and Codex state an effort.
        assert_eq!(of("opencode", Some("kimi-k3"), Some("high")), pair(Some("kimi-k3"), None));
        // Over the reader's limits.
        let (longest, too_long) = ("m".repeat(256), "m".repeat(257));
        assert_eq!(of("claude", Some(&longest), Some(&"e".repeat(32))).0, Some(longest.clone()));
        assert_eq!(of("claude", Some(&too_long), Some(&"e".repeat(33))), pair(None, None));
    }

    /// The upload budget counts the two fields, and a change of either is a
    /// change of the record.
    #[test]
    fn model_and_effort_count_in_size_and_change_detection() {
        let record = |model: &str, effort: &str| {
            let mut summary = UsageSummary::default();
            for i in 0..200 {
                let mut session = with_model("claude", Some(model), Some(effort));
                session.session_id = format!("s{i:03}");
                session.project_path = "/Users/demo/Projects/app".into();
                session.totals.tokens = 1;
                session.last_active_ms = Some(1_767_225_600_000 + i);
                summary.month.sessions.insert(format!("claude:s{i:03}"), session);
            }
            device_record(&summary, &RecordContext { device_id: "a", ..Default::default() })
        };
        let long = "m".repeat(256);
        let full = serialize_sync_payload(&record(&long, "high"), &PayloadOptions::default());
        assert!(!full.body.contains("/Users/demo") && !full.body.contains("projectPath"));
        let max = full.bytes / 2;
        let fit = serialize_sync_payload(
            &record(&long, "high"),
            &PayloadOptions { max_bytes: Some(max), ..Default::default() },
        );
        let kept = fit.payload["month"]["sessions"].as_object().unwrap();
        assert!(fit.bytes <= max && fit.bytes == fit.body.len());
        assert_eq!(fit.payload["sessionDetailsOmitted"]["month"], 200 - kept.len());
        assert!(!kept.is_empty() && kept.values().all(|s| s["latestModel"] == long.as_str()));

        let wire = |model: &str, effort: &str| {
            crate::icloud::to_wire_record(&record(model, effort), 1_767_225_600_000).unwrap()
        };
        let print = |v: &Value| crate::icloud::semantic_device_fingerprint(v);
        let base = wire("model-a", "high");
        let session = &base["month"]["sessions"]["claude:s000"];
        assert_eq!((&session["latestModel"], &session["reasoningEffort"]), (&json!("model-a"), &json!("high")));
        assert_eq!(print(&base), print(&wire("model-a", "high")));
        assert_ne!(print(&base), print(&wire("model-b", "high")));
        assert_ne!(print(&base), print(&wire("model-a", "low")));
        let patch = crate::delta::stats_patch(&base, &wire("model-b", "high"));
        assert_eq!(patch.len(), 200, "one replaced row per session");
        assert_eq!(crate::delta::apply_stats_patch(&base, &json!(patch)).unwrap(), wire("model-b", "high"));
    }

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
        assert!(record.get("clientHealth").is_none());
        let health = json!({ "version": 1, "clients": {} });
        let with = RecordContext {
            client_status: Some(json!({ "codex": "active" })),
            client_health: Some(health.clone()),
            ..ctx.clone()
        };
        let full = device_record(&sample(), &with);
        assert_eq!((full["clientStatus"]["codex"].clone(), full["clientHealth"].clone()), (json!("active"), health));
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

    /// OpenCode Free is this app's own provider: it never leaves the device.
    #[test]
    fn model_lists_are_not_uploaded() {
        let limits = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let ids = |v: &Value| -> Vec<String> {
            let rows = v["providers"].as_array().into_iter().flatten();
            rows.map(|p| p["provider"].as_str().unwrap_or_default().to_string()).collect()
        };
        let mut expected = ids(&limits.to_value());
        assert!(expected.iter().any(|id| id == "opencodefree"));
        expected.retain(|id| id != "opencodefree");
        let ctx = RecordContext { device_id: "a", limits: Some(&limits), ..Default::default() };
        let record = device_record(&UsageSummary::default(), &ctx);
        assert_eq!(ids(&record["limits"]), expected);
        let wire = serialize_sync_payload(&record, &PayloadOptions::default()).payload.to_string();
        assert!(!wire.contains("opencodefree") && !wire.contains("freeModels"));
    }

    /// `history_json(normalize_history(parse_graph(graph)))` equals
    /// upstream's `normalizeHistory(parseGraphResult(graph))` (generated with
    /// node from upstream `history.js`).
    #[test]
    fn history_json_matches_upstream_wire_shape() {
        let fixture: Value = serde_json::from_str(include_str!("test_data/upstream_history.json")).unwrap();
        let graph = tm_core::history::parse_graph(&fixture["graph"]);
        let history = tm_core::history::normalize_history(&graph, "2026-12-03", tm_core::history::DEFAULT_CAP_DAYS);
        let ours = history_json(&history);
        // Same fields and values; per-client/model maps are key-ordered here.
        assert_eq!(ours, fixture["history"]);
    }

    #[test]
    fn disabled_history_is_null_and_unavailable() {
        let ctx = RecordContext { device_id: "a", history_disabled: true, ..Default::default() };
        let record = device_record(&UsageSummary::default(), &ctx);
        assert_eq!(record["historyAvailable"], false);
        assert_eq!(record["history"], Value::Null);
        let ctx = RecordContext { device_id: "a", history: Some(json!({ "daily": [] })), ..Default::default() };
        assert_eq!(device_record(&UsageSummary::default(), &ctx)["historyAvailable"], true);
    }
}
