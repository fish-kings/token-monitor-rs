//! Hub stats → the app's usage model: the inverse of `tm_sync::record`'s
//! `period_json`, so a synced aggregate (`stats.periods.*`) drives the same
//! views as a local collection.

use std::collections::BTreeMap;

use serde_json::Value;
use tm_core::UsageSummary;
use tm_core::usage::{Period, Session, Totals};

fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

fn count(value: Option<&Value>) -> u64 {
    num(value).max(0.0).round() as u64
}

fn entry<'a>(source: &'a Value, field: &str, key: &str) -> Option<&'a Value> {
    source.get(field).and_then(|m| m.get(key))
}

fn timestamp_ms(value: Option<&Value>) -> Option<i64> {
    let text = value?.as_str()?;
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|d| d.timestamp_millis())
}

/// The per-key component maps of one breakdown (`clients`/`models`).
fn breakdown(
    p: &Value,
    tokens: &str,
    costs: &str,
    reads: &str,
    writes: &str,
    outputs: &str,
    unpriced: &str,
) -> BTreeMap<String, Totals> {
    p.get(tokens)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, value)| {
            let totals = Totals {
                tokens: count(Some(value)),
                cost_usd: num(entry(p, costs, key)),
                cache_read: count(entry(p, reads, key)),
                cache_write: count(entry(p, writes, key)),
                output: count(entry(p, outputs, key)),
                unpriced: count(entry(p, unpriced, key)),
            };
            (key.clone(), totals)
        })
        .collect()
}

fn session_from_json(key: &str, s: &Value) -> Session {
    let text = |k: &str| s.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let models: BTreeMap<String, Totals> = s
        .get("models")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(model, tokens)| {
            let totals = Totals {
                tokens: count(Some(tokens)),
                cost_usd: num(entry(s, "modelCosts", model)),
                ..Totals::default()
            };
            (model.clone(), totals)
        })
        .collect();
    let client = Some(text("client"))
        .filter(|c| !c.is_empty())
        .unwrap_or_else(|| key.split_once(':').map(|(c, _)| c.to_string()).unwrap_or_default());
    Session {
        client,
        session_id: Some(text("sessionId"))
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| key.split_once(':').map(|(_, id)| id.to_string()).unwrap_or_default()),
        title: text("title"),
        project_key: text("projectId"),
        project_label: text("projectLabel"),
        project_path: String::new(),
        totals: Totals {
            tokens: count(s.get("totalTokens")),
            cost_usd: num(s.get("costUsd")),
            cache_read: count(s.get("cacheReadTokens")),
            cache_write: count(s.get("cacheWriteTokens")),
            output: count(s.get("outputTokens")),
            unpriced: count(s.get("unpricedTokens")),
        },
        message_count: count(s.get("messageCount")),
        models,
        providers: s
            .get("providers")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), count(Some(v))))
            .collect(),
        first_active_ms: timestamp_ms(s.get("startedAt")),
        last_active_ms: timestamp_ms(s.get("lastUsedAt")),
        timed_output_tokens: count(s.get("timedOutputTokens")),
        timed_duration_ms: count(s.get("timedDurationMs")),
        archived: s.get("archived") == Some(&Value::Bool(true)),
        // Synced session metadata (WP2: `latestModel`, effort, links).
        meta: tm_core::sessions::SessionMeta {
            latest_model: Some(text("latestModel")).filter(|m| !m.is_empty()),
            reasoning_effort: tm_core::session_live::normalize_reasoning_effort(
                s.get("reasoningEffort").and_then(Value::as_str),
            ),
            session_kind: text("sessionKind"),
            native_session_id: text("nativeSessionId"),
            parent_session_id: text("parentSessionId"),
            parent_client: text("parentClient"),
            t3_thread_id: text("t3ThreadId"),
            t3_parent_link: s.get("t3ParentLink") == Some(&Value::Bool(true)),
            source_device: s.get("sourceDevice").filter(|d| d.is_object()).map(|d| {
                let text = |k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                tm_core::sessions::SourceDevice {
                    device_id: text("deviceId"),
                    name: text("name"),
                    platform: text("platform"),
                    device_kind: text("deviceKind"),
                    ambiguous: d.get("ambiguous") == Some(&Value::Bool(true)),
                }
            }),
            turn_ended: s.get("turnEnded").and_then(Value::as_bool),
            context_tokens: count(s.get("contextTokens")),
            context_window: count(s.get("contextWindow")),
            token_data_unavailable: s.get("tokenDataUnavailable") == Some(&Value::Bool(true)),
            ..Default::default()
        },
    }
}

/// One normalized period (`normalizePeriod` output) as a [`Period`].
pub fn period_from_json(p: &Value) -> Period {
    let clients = breakdown(
        p,
        "clients",
        "clientCosts",
        "clientCacheReads",
        "clientCacheWrites",
        "clientOutputs",
        "clientUnpricedTokens",
    );
    let models = breakdown(
        p,
        "models",
        "modelCosts",
        "modelCacheReads",
        "modelCacheWrites",
        "modelOutputs",
        "modelUnpricedTokens",
    );
    let client_models = p
        .get("clientModels")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(client, models)| {
            let list = models
                .as_object()
                .into_iter()
                .flatten()
                .map(|(model, tokens)| {
                    let cost = p.get("clientModelCosts").and_then(|m| m.get(client)).and_then(|m| m.get(model));
                    let unpriced =
                        p.get("clientModelUnpricedTokens").and_then(|m| m.get(client)).and_then(|m| m.get(model));
                    let totals = Totals {
                        tokens: count(Some(tokens)),
                        cost_usd: num(cost),
                        unpriced: count(unpriced),
                        ..Totals::default()
                    };
                    (model.clone(), totals)
                })
                .collect();
            (client.clone(), list)
        })
        .collect();
    let sessions = p
        .get("sessions")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(key, s)| (key.clone(), session_from_json(key, s)))
        .collect();
    Period {
        totals: Totals {
            tokens: count(p.get("totalTokens")),
            cost_usd: num(p.get("costUsd")),
            cache_read: count(p.get("cacheReadTokens")),
            cache_write: count(p.get("cacheWriteTokens")),
            output: count(p.get("outputTokens")),
            unpriced: count(p.get("unpricedTokens")),
        },
        timed_output_tokens: count(p.get("timedOutputTokens")),
        timed_duration_ms: count(p.get("timedDurationMs")),
        timed_tokens: count(p.get("timedTokens")),
        model_throughput: tm_core::usage::throughput_map_from_json(p.get("modelThroughput")),
        model_throughput_unknown: p.get("modelThroughput").is_none_or(|v| !v.is_object()),
        clients,
        models,
        client_models,
        sessions,
    }
}

/// The aggregate's accounting periods (`stats.periods.{today,month,allTime}`).
pub fn summary_from_stats(stats: &Value) -> UsageSummary {
    let periods = &stats["periods"];
    UsageSummary {
        today: period_from_json(&periods["today"]),
        month: period_from_json(&periods["month"]),
        all_time: period_from_json(&periods["allTime"]),
        ..UsageSummary::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn round_trips_record_period_json() {
        let report = serde_json::json!({ "entries": [
            { "client": "codex", "model": "gpt-5", "sessionId": "s1", "input": 100, "output": 20, "cost": 0.5 },
            { "client": "claude", "model": "claude-sonnet-5", "sessionId": "s2", "input": 50, "cost": 0.25 },
        ]});
        let period = tm_core::usage::period_from_report(&report);
        let back = period_from_json(&tm_sync::record::period_json(&period, true));
        assert_eq!(back.totals.tokens, period.totals.tokens);
        assert!((back.totals.cost_usd - period.totals.cost_usd).abs() < 1e-9);
        assert_eq!(back.clients.keys().collect::<Vec<_>>(), period.clients.keys().collect::<Vec<_>>());
        assert_eq!(back.client_models["codex"]["gpt-5"].tokens, period.client_models["codex"]["gpt-5"].tokens);
        assert_eq!(back.sessions.len(), period.sessions.len());
        for (key, session) in &period.sessions {
            assert_eq!(back.sessions[key].totals.tokens, session.totals.tokens);
            assert_eq!(back.sessions[key].client, session.client);
        }
    }

    /// This device's sessions as another one shows them: record, upload,
    /// Hub ingress, aggregate, usage model.
    #[::core::prelude::v1::test]
    fn a_synced_session_keeps_its_latest_model_and_effort() {
        use tm_sync::payload::{PayloadOptions, serialize_sync_payload};
        use tm_sync::record::{RecordContext, device_record};

        let now = 1_767_225_600_000;
        let session = |client: &str, id: &str, at: i64, model: Option<&str>, effort: Option<&str>| {
            let mut s = Session {
                client: client.into(),
                session_id: id.into(),
                project_path: "/Users/demo/Projects/app".into(),
                last_active_ms: Some(at),
                totals: Totals { tokens: 10, ..Default::default() },
                ..Default::default()
            };
            s.models.insert("model-a".into(), Totals { tokens: 9, ..Default::default() });
            s.models.insert("model-b".into(), Totals { tokens: 1, ..Default::default() });
            s.meta.latest_model = model.map(Into::into);
            s.meta.reasoning_effort = effort.map(Into::into);
            (format!("{client}:{id}"), s)
        };
        let upload = |device: &str, sessions: Vec<(String, Session)>| {
            let month = Period { sessions: sessions.into_iter().collect(), ..Default::default() };
            let updated_at = "2026-01-01T00:00:00.000Z";
            let ctx = RecordContext { device_id: device, updated_at, ..Default::default() };
            let record = device_record(&UsageSummary { month, ..Default::default() }, &ctx);
            let body = serialize_sync_payload(&record, &PayloadOptions::default()).body;
            assert!(!body.contains("/Users/demo"));
            tm_sync::merge::merge_sync_device_record(None, &serde_json::from_str(&body).unwrap(), false, now)
        };
        let sender = upload(
            "sender",
            vec![
                session("claude", "both", now, Some("model-b"), Some("high")),
                session("opencode", "model", now, Some("model-b"), Some("high")),
                session("codex", "none", now, None, None),
                session("codex", "shared", now, Some("model-b"), Some("low")),
            ],
        );
        // An older version sends neither field; its older reading of the
        // same session does not clear them.
        let older = upload("older", vec![session("codex", "shared", now - 1000, None, None)]);
        for devices in [[sender.clone(), older.clone()], [older, sender]] {
            let stats = tm_sync::aggregate::aggregate_devices(&devices, 0, now);
            let sessions = summary_from_stats(&stats).month.sessions;
            let read = |key: &str| {
                let meta = &sessions[key].meta;
                (meta.latest_model.as_deref(), meta.reasoning_effort.as_deref())
            };
            assert_eq!(read("claude:both"), (Some("model-b"), Some("high")));
            assert_eq!(read("opencode:model"), (Some("model-b"), None));
            assert_eq!(read("codex:none"), (None, None));
            assert_eq!(read("codex:shared"), (Some("model-b"), Some("low")));
            assert_eq!(tm_core::sessions::model_label(&sessions["claude:both"]), "model-b +1");
            assert!(sessions.values().all(|s| s.project_path.is_empty()));
        }
    }
}
