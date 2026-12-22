//! Hub wire protocol: headers, content keys, freshness events and SSE fan-out.
//!
//! Ports upstream `src/shared/hubProtocol.js`. Stats travel as JSON
//! (`serde_json::Value`, insertion-ordered) so field names and omission rules
//! stay byte-compatible with the Node and Worker hubs.

use serde_json::{Map, Value, json};

use crate::delta::{StatsStreamReceiver, stats_patch};

pub const HUB_RESPONSE_HEADER: &str = "x-token-monitor-response";
pub const HUB_RESPONSE_MINIMAL: &str = "minimal";
pub const HUB_STREAM_HEADER: &str = "x-token-monitor-stream";
pub const HUB_STREAM_VERSION: &str = "4";
/// Shared-secret request header.
pub const HUB_SECRET_HEADER: &str = "x-token-monitor-secret";
/// `SSE_BACKLOG_LIMIT_BYTES`.
pub const SSE_BACKLOG_LIMIT_BYTES: usize = 1024 * 1024;

/// `headerValue`: case-insensitive lookup, trimmed.
pub fn header_value<'a>(headers: impl IntoIterator<Item = (&'a str, &'a str)>, name: &str) -> String {
    headers
        .into_iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim().to_string())
        .unwrap_or_default()
}

pub fn wants_minimal_response(response_header: &str) -> bool {
    response_header.trim().eq_ignore_ascii_case(HUB_RESPONSE_MINIMAL)
}

/// `wantsFreshnessEvents` from the `x-token-monitor-stream` value.
pub fn wants_freshness_events(stream_header: &str) -> bool {
    matches!(stream_header.trim(), "3" | "4")
}

/// `wantsDeltaEvents` from the `x-token-monitor-stream` value.
pub fn wants_delta_events(stream_header: &str) -> bool {
    stream_header.trim() == "4"
}

/// `createStatsStreamReceiver` with the protocol's freshness merge.
pub fn create_stats_stream_receiver() -> StatsStreamReceiver {
    StatsStreamReceiver::new()
}

/// `acceptsEncoding` from an `accept-encoding` header value.
pub fn accepts_encoding(accept_encoding: &str, requested: &str) -> bool {
    let requested = requested.trim().to_lowercase();
    if requested.is_empty() {
        return false;
    }
    let mut wildcard = None;
    for part in accept_encoding.split(',') {
        let lower = part.to_lowercase();
        let mut segments = lower.split(';').map(str::trim);
        let encoding = segments.next().unwrap_or("");
        let quality = segments.find_map(|p| p.strip_prefix("q=")).map(js_number).unwrap_or(1.0);
        let accepted = quality.is_finite() && quality > 0.0 && quality <= 1.0;
        if encoding == requested {
            return accepted;
        }
        if encoding == "*" {
            wildcard = Some(accepted);
        }
    }
    wildcard == Some(true)
}

/// `Number(text)` for header parameters.
fn js_number(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

fn periods_without_activity_clocks(periods: &Value) -> Value {
    let Some(map) = periods.as_object() else { return periods.clone() };
    let out = map
        .iter()
        .map(|(name, period)| {
            let mut period = period.clone();
            if let Some(sessions) = period.get_mut("sessions").and_then(Value::as_object_mut) {
                for session in sessions.values_mut() {
                    if let Some(live) = session.get_mut("liveActivity").filter(|l| crate::delta::truthy(l))
                        && let Some(live) = live.as_object_mut()
                    {
                        let observed = live.get("observedAt").is_some_and(crate::delta::truthy);
                        live.insert("observedAt".into(), Value::Bool(observed));
                    }
                }
            }
            (name.clone(), period)
        })
        .collect();
    Value::Object(out)
}

/// `activityClocks`: `{sessionActivityObservedAt: {period: {key: iso}}}`.
fn activity_clocks(periods: Option<&Value>) -> Option<Value> {
    let entries: Map<String, Value> = periods?
        .as_object()?
        .iter()
        .filter_map(|(name, period)| {
            let clocks: Map<String, Value> = period
                .get("sessions")
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .filter_map(|(key, s)| {
                    let at = s.get("liveActivity")?.get("observedAt").filter(|v| crate::delta::truthy(v))?;
                    Some((key.clone(), at.clone()))
                })
                .collect();
            (!clocks.is_empty()).then(|| (name.clone(), Value::Object(clocks)))
        })
        .collect();
    (!entries.is_empty()).then(|| Value::Object(entries))
}

fn valid_iso(value: &str) -> bool {
    chrono::DateTime::parse_from_rfc3339(value).is_ok()
        || chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f").is_ok()
}

fn apply_activity_clocks(periods: &Value, clocks: Option<&Value>) -> Value {
    let mut result = periods.clone();
    let (Some(map), Some(clocks)) = (result.as_object_mut(), clocks) else { return result };
    for (name, period) in map.iter_mut() {
        let Some(period_clocks) = clocks.get(name) else { continue };
        let Some(sessions) = period.get_mut("sessions").and_then(Value::as_object_mut) else { continue };
        for (key, session) in sessions.iter_mut() {
            let Some(observed) = period_clocks.get(key).and_then(Value::as_str) else { continue };
            let Some(live) = session.get_mut("liveActivity").and_then(Value::as_object_mut) else { continue };
            if !valid_iso(observed) || live.get("observedAt").and_then(Value::as_str) == Some(observed) {
                continue;
            }
            live.insert("observedAt".into(), Value::String(observed.to_string()));
        }
    }
    result
}

/// `hubStatsContentKey`: the JSON of everything except transport and
/// aggregation timestamps.
pub fn hub_stats_content_key(stats: &Value) -> String {
    let empty = Map::new();
    let obj = stats.as_object().unwrap_or(&empty);
    let mut out = Map::new();
    for (key, value) in obj {
        if matches!(key.as_str(), "updatedAt" | "limits" | "devices") {
            continue;
        }
        out.insert(key.clone(), value.clone());
    }
    if let Some(periods) = obj.get("periods").filter(|p| crate::delta::truthy(p)) {
        out.insert("periods".into(), periods_without_activity_clocks(periods));
    }
    let mut limits = obj.get("limits").and_then(Value::as_object).cloned().unwrap_or_default();
    limits.shift_remove("updatedAt");
    out.insert("limits".into(), Value::Object(limits));
    let devices: Vec<Value> = obj
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|device| {
            let mut d = device.as_object().cloned().unwrap_or_default();
            for k in ["updatedAt", "receivedAt", "ageMs"] {
                d.shift_remove(k);
            }
            if let Some(health) = d.get("clientHealth").filter(|h| crate::delta::truthy(h)).cloned() {
                let mut h = health.as_object().cloned().unwrap_or_default();
                let observed = h.shift_remove("observedAt").is_some_and(|v| crate::delta::truthy(&v));
                h.insert("observedAt".into(), Value::Bool(observed));
                d.insert("clientHealth".into(), Value::Object(h));
            }
            if let Some(periods) = d.get("periods").filter(|p| crate::delta::truthy(p)).cloned() {
                d.insert("periods".into(), periods_without_activity_clocks(&periods));
            }
            Value::Object(d)
        })
        .collect();
    out.insert("devices".into(), Value::Array(devices));
    serde_json::to_string(&Value::Object(out)).unwrap_or_default()
}

/// `freshnessEvent`.
pub fn freshness_event(stats: &Value, reason: &str, at: &str) -> Value {
    let mut s = Map::new();
    let updated = stats.get("updatedAt").filter(|v| crate::delta::truthy(v)).cloned().unwrap_or_else(|| json!(at));
    s.insert("updatedAt".into(), updated);
    if let Some(stale) = stats.get("staleAfterMs") {
        s.insert("staleAfterMs".into(), stale.clone());
    }
    if let Some(clocks) = activity_clocks(stats.get("periods")) {
        s.insert("sessionActivityObservedAt".into(), clocks);
    }
    if let Some(at) = stats.get("limits").and_then(|l| l.get("updatedAt")).filter(|v| crate::delta::truthy(v)) {
        s.insert("limits".into(), json!({ "updatedAt": at }));
    }
    let devices: Vec<Value> = stats
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|device| {
            let mut d = Map::new();
            for k in ["deviceId", "updatedAt", "receivedAt", "ageMs", "stale"] {
                if let Some(v) = device.get(k) {
                    d.insert(k.into(), v.clone());
                }
            }
            if let Some(clocks) = activity_clocks(device.get("periods")) {
                d.insert("sessionActivityObservedAt".into(), clocks);
            }
            if let Some(at) =
                device.get("clientHealth").and_then(|h| h.get("observedAt")).filter(|v| crate::delta::truthy(v))
            {
                d.insert("clientHealthObservedAt".into(), at.clone());
            }
            Value::Object(d)
        })
        .collect();
    s.insert("devices".into(), Value::Array(devices));
    json!({ "type": "freshness", "reason": reason, "stats": Value::Object(s), "at": at })
}

/// `applyFreshnessEvent`.
pub fn apply_freshness_event(stats: &Value, event: &Value) -> Value {
    let (Some(obj), Some(fresh)) = (stats.as_object(), event.get("stats").filter(|s| crate::delta::truthy(s))) else {
        return stats.clone();
    };
    let mut out = obj.clone();
    if let Some(periods) = obj.get("periods").filter(|p| crate::delta::truthy(p)) {
        out.insert("periods".into(), apply_activity_clocks(periods, fresh.get("sessionActivityObservedAt")));
    }
    if let Some(at) = fresh.get("updatedAt").filter(|v| crate::delta::truthy(v)) {
        out.insert("updatedAt".into(), at.clone());
    }
    if let Some(stale) = fresh.get("staleAfterMs").filter(|v| v.as_f64().is_some_and(f64::is_finite)) {
        out.insert("staleAfterMs".into(), stale.clone());
    }
    if let Some(limits) = fresh.get("limits").filter(|v| crate::delta::truthy(v)) {
        let mut merged = obj.get("limits").and_then(Value::as_object).cloned().unwrap_or_default();
        for (k, v) in limits.as_object().into_iter().flatten() {
            merged.insert(k.clone(), v.clone());
        }
        out.insert("limits".into(), Value::Object(merged));
    }
    let by_id: Vec<&Value> =
        fresh.get("devices").and_then(Value::as_array).map(|v| v.iter().collect()).unwrap_or_default();
    let devices: Vec<Value> = obj
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|device| {
            let id = device.get("deviceId");
            let Some(freshness) = by_id.iter().rev().find(|f| f.get("deviceId") == id) else { return device.clone() };
            let mut d = device.as_object().cloned().unwrap_or_default();
            let mut clocks = None;
            let mut health_at = None;
            for (k, v) in freshness.as_object().into_iter().flatten() {
                match k.as_str() {
                    "clientHealthObservedAt" => health_at = Some(v.clone()),
                    "sessionActivityObservedAt" => clocks = Some(v.clone()),
                    _ => {
                        d.insert(k.clone(), v.clone());
                    }
                }
            }
            if let Some(periods) = device.get("periods").filter(|p| crate::delta::truthy(p)) {
                d.insert("periods".into(), apply_activity_clocks(periods, clocks.as_ref()));
            }
            if let (Some(at), Some(health)) =
                (health_at.filter(crate::delta::truthy), device.get("clientHealth").filter(|h| crate::delta::truthy(h)))
            {
                let mut h = health.as_object().cloned().unwrap_or_default();
                h.insert("observedAt".into(), at);
                d.insert("clientHealth".into(), Value::Object(h));
            }
            Value::Object(d)
        })
        .collect();
    out.insert("devices".into(), Value::Array(devices));
    Value::Object(out)
}

/// `encodeSseEvent`.
pub fn encode_sse_event(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {}\n\n", serde_json::to_string(data).unwrap_or_default())
}

/// One SSE subscriber as the fan-out sees it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SseClient {
    pub freshness_events: bool,
    pub delta_events: bool,
    pub stream_revision: Option<i64>,
}

/// `sseClientKinds`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SseClientKinds {
    pub has_freshness_clients: bool,
    pub has_legacy_clients: bool,
    pub has_delta_clients: bool,
}

pub fn sse_client_kinds<'a>(clients: impl IntoIterator<Item = &'a SseClient>) -> SseClientKinds {
    let mut kinds = SseClientKinds::default();
    for c in clients {
        if c.delta_events {
            kinds.has_delta_clients = true;
        } else if c.freshness_events {
            kinds.has_freshness_clients = true;
        } else {
            kinds.has_legacy_clients = true;
        }
    }
    kinds
}

/// `prepareSseFanout` input.
#[derive(Debug, Clone)]
pub struct FanoutInput<'a> {
    pub reason: &'a str,
    pub stats: &'a Value,
    pub at: &'a str,
    pub last_content_key: &'a str,
    pub kinds: SseClientKinds,
    pub allow_freshness: bool,
    pub previous_stats: Option<&'a Value>,
    pub revision: i64,
}

/// `prepareSseFanout` result: one encoding per distinct frame.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SseFrames {
    pub content_key: String,
    pub unchanged: bool,
    pub stats: String,
    pub freshness: String,
    pub delta: Option<String>,
    pub base_revision: Option<i64>,
    pub revision: Option<i64>,
}

pub fn prepare_sse_fanout(input: &FanoutInput<'_>) -> SseFrames {
    let content_key = hub_stats_content_key(input.stats);
    let unchanged = !input.last_content_key.is_empty() && content_key == input.last_content_key;
    let use_freshness = input.allow_freshness && unchanged;
    let kinds = input.kinds;
    let mut frames = SseFrames { content_key, unchanged: use_freshness, ..Default::default() };
    if !use_freshness || kinds.has_legacy_clients || kinds.has_delta_clients {
        let mut data = json!({ "type": "stats", "reason": input.reason, "stats": input.stats, "at": input.at });
        if kinds.has_delta_clients {
            data["revision"] = json!(input.revision);
        }
        frames.stats = encode_sse_event("stats", &data);
    }
    if use_freshness && kinds.has_freshness_clients {
        frames.freshness = encode_sse_event("freshness", &freshness_event(input.stats, input.reason, input.at));
    }
    if kinds.has_delta_clients {
        frames.base_revision = Some(input.revision - 1);
        frames.revision = Some(input.revision);
        if let Some(previous) = input.previous_stats {
            if use_freshness {
                let mut event = freshness_event(input.stats, input.reason, input.at);
                event["baseRevision"] = json!(input.revision - 1);
                event["revision"] = json!(input.revision);
                frames.delta = Some(encode_sse_event("freshness", &event));
            } else if input.allow_freshness {
                let delta = encode_sse_event(
                    "delta",
                    &json!({
                        "type": "delta", "reason": input.reason, "baseRevision": input.revision - 1,
                        "revision": input.revision, "patch": stats_patch(previous, input.stats), "at": input.at
                    }),
                );
                if delta.len() < frames.stats.len() {
                    frames.delta = Some(delta);
                }
            }
        }
    }
    frames
}

/// `sseFrameForClient`.
pub fn sse_frame_for_client<'a>(frames: &'a SseFrames, client: &SseClient) -> &'a str {
    if client.delta_events {
        return match &frames.delta {
            Some(delta) if client.stream_revision.is_some() && client.stream_revision == frames.base_revision => delta,
            _ => &frames.stats,
        };
    }
    if frames.unchanged && client.freshness_events {
        return &frames.freshness;
    }
    &frames.stats
}

#[cfg(test)]
mod tests;
