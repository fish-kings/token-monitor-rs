//! Hub stream/response negotiation — the server half of upstream
//! `src/shared/hubProtocol.js`.

use serde_json::{Map, Value, json};

use super::patch::stats_patch;

pub const HUB_RESPONSE_HEADER: &str = "x-token-monitor-response";
pub const HUB_STREAM_HEADER: &str = "x-token-monitor-stream";
pub const UPLOAD_HEADER: &str = "x-token-monitor-upload";
pub const UPLOAD_VERSION: &str = "1";
pub const FIXED_RANGE_HEADER: &str = "x-token-monitor-fixed-ranges";
/// Unflushed SSE output a backpressured subscriber may hold behind the frame
/// that blocked it.
pub const SSE_BACKLOG_LIMIT_BYTES: usize = 1024 * 1024;
/// Same limit as `MAX_UPLOAD_BYTES` / `MAX_JSON_BODY_BYTES`.
pub const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024;
pub const JSON_COMPRESSION_MIN_BYTES: usize = 1024;

pub fn wants_minimal_response(value: &str) -> bool {
    value.trim().eq_ignore_ascii_case("minimal")
}

pub fn wants_freshness_events(stream: &str) -> bool {
    matches!(stream.trim(), "3" | "4")
}

pub fn wants_delta_events(stream: &str) -> bool {
    stream.trim() == "4"
}

/// `acceptsEncoding`
pub fn accepts_encoding(accept_encoding: &str, requested: &str) -> bool {
    let requested = requested.trim().to_lowercase();
    if requested.is_empty() {
        return false;
    }
    let mut wildcard = None;
    for part in accept_encoding.split(',') {
        let mut segments = part.split(';').map(|s| s.trim().to_lowercase());
        let encoding = segments.next().unwrap_or_default();
        let quality = segments
            .find_map(|p| p.strip_prefix("q=").map(|q| q.parse::<f64>().unwrap_or(f64::NAN)))
            .unwrap_or(1.0);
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

fn periods_without_activity_clocks(periods: &Value) -> Value {
    let Some(map) = periods.as_object() else { return periods.clone() };
    let mut out = Map::new();
    for (name, period) in map {
        let mut period = period.clone();
        if let Some(sessions) = period.get_mut("sessions").and_then(Value::as_object_mut) {
            for session in sessions.values_mut() {
                if let Some(activity) = session.get_mut("liveActivity").and_then(Value::as_object_mut) {
                    let observed = activity.get("observedAt").is_some_and(|v| super::json::truthy(Some(v)));
                    activity.insert("observedAt".into(), Value::Bool(observed));
                }
            }
        }
        out.insert(name.clone(), period);
    }
    Value::Object(out)
}

fn activity_clocks(periods: Option<&Value>) -> Option<Value> {
    let mut out = Map::new();
    for (name, period) in periods.and_then(Value::as_object).into_iter().flatten() {
        let mut clocks = Map::new();
        for (key, session) in period.get("sessions").and_then(Value::as_object).into_iter().flatten() {
            if let Some(at) = session.pointer("/liveActivity/observedAt").filter(|v| super::json::truthy(Some(v))) {
                clocks.insert(key.clone(), at.clone());
            }
        }
        if !clocks.is_empty() {
            out.insert(name.clone(), Value::Object(clocks));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// `hubStatsContentKey`: the stats minus transport timestamps and live
/// observation clocks.
pub fn hub_stats_content_key(stats: &Value) -> String {
    let empty = Map::new();
    let map = stats.as_object().unwrap_or(&empty);
    let mut out = Map::new();
    for (key, value) in map {
        if matches!(key.as_str(), "updatedAt" | "limits" | "devices") {
            continue;
        }
        if key == "periods" {
            out.insert(key.clone(), periods_without_activity_clocks(value));
        } else {
            out.insert(key.clone(), value.clone());
        }
    }
    let mut limits = map.get("limits").and_then(Value::as_object).cloned().unwrap_or_default();
    limits.shift_remove("updatedAt");
    out.insert("limits".into(), Value::Object(limits));
    let devices: Vec<Value> = map
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|device| {
            let mut device = device.as_object().cloned().unwrap_or_default();
            for key in ["updatedAt", "receivedAt", "ageMs"] {
                device.shift_remove(key);
            }
            if let Some(health) = device.get_mut("clientHealth").and_then(Value::as_object_mut) {
                let observed = health.shift_remove("observedAt").is_some_and(|v| super::json::truthy(Some(&v)));
                health.insert("observedAt".into(), Value::Bool(observed));
            }
            if let Some(periods) = device.get("periods").cloned() {
                device.insert("periods".into(), periods_without_activity_clocks(&periods));
            }
            Value::Object(device)
        })
        .collect();
    out.insert("devices".into(), Value::Array(devices));
    Value::Object(out).to_string()
}

/// `freshnessEvent`
pub fn freshness_event(stats: &Value, reason: &str, at: &str) -> Value {
    let mut inner = Map::new();
    inner.insert(
        "updatedAt".into(),
        stats.get("updatedAt").filter(|v| super::json::truthy(Some(v))).cloned().unwrap_or_else(|| json!(at)),
    );
    if let Some(stale) = stats.get("staleAfterMs") {
        inner.insert("staleAfterMs".into(), stale.clone());
    }
    if let Some(clocks) = activity_clocks(stats.get("periods")) {
        inner.insert("sessionActivityObservedAt".into(), clocks);
    }
    if let Some(at) = stats.pointer("/limits/updatedAt").filter(|v| super::json::truthy(Some(v))) {
        inner.insert("limits".into(), json!({"updatedAt": at}));
    }
    let devices: Vec<Value> = stats
        .get("devices")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|device| {
            let mut entry = Map::new();
            for key in ["deviceId", "updatedAt", "receivedAt", "ageMs", "stale"] {
                if let Some(value) = device.get(key) {
                    entry.insert(key.into(), value.clone());
                }
            }
            if let Some(clocks) = activity_clocks(device.get("periods")) {
                entry.insert("sessionActivityObservedAt".into(), clocks);
            }
            if let Some(at) = device.pointer("/clientHealth/observedAt").filter(|v| super::json::truthy(Some(v))) {
                entry.insert("clientHealthObservedAt".into(), at.clone());
            }
            Value::Object(entry)
        })
        .collect();
    inner.insert("devices".into(), Value::Array(devices));
    json!({"type": "freshness", "reason": reason, "stats": inner, "at": at})
}

/// `encodeSseEvent`
pub fn encode_sse_event(event: &str, data: &Value) -> String {
    format!("event: {event}\ndata: {data}\n\n")
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ClientKinds {
    pub has_freshness_clients: bool,
    pub has_legacy_clients: bool,
    pub has_delta_clients: bool,
}

/// The frames one fan-out shares among its subscribers.
#[derive(Debug, Default, Clone)]
pub struct Frames {
    pub content_key: String,
    pub unchanged: bool,
    pub stats: String,
    pub freshness: String,
    pub delta: String,
    pub base_revision: i64,
    pub revision: i64,
}

pub struct FanoutInput<'a> {
    pub reason: &'a str,
    pub stats: &'a Value,
    pub at: &'a str,
    pub last_content_key: &'a str,
    pub kinds: ClientKinds,
    pub allow_freshness: bool,
    pub previous_stats: Option<&'a Value>,
    pub revision: i64,
}

/// `prepareSseFanout`: one encode per distinct frame.
pub fn prepare_sse_fanout(input: FanoutInput<'_>) -> Frames {
    let next_key = hub_stats_content_key(input.stats);
    let unchanged = !input.last_content_key.is_empty() && next_key == input.last_content_key;
    let use_freshness = input.allow_freshness && unchanged;
    let kinds = input.kinds;
    let mut frames = Frames { content_key: next_key, unchanged: use_freshness, ..Default::default() };
    if !use_freshness || kinds.has_legacy_clients || kinds.has_delta_clients {
        let mut data = json!({"type": "stats", "reason": input.reason, "stats": input.stats, "at": input.at});
        if kinds.has_delta_clients {
            data["revision"] = json!(input.revision);
        }
        frames.stats = encode_sse_event("stats", &data);
    }
    if use_freshness && kinds.has_freshness_clients {
        frames.freshness = encode_sse_event("freshness", &freshness_event(input.stats, input.reason, input.at));
    }
    if kinds.has_delta_clients {
        frames.base_revision = input.revision - 1;
        frames.revision = input.revision;
        if let Some(previous) = input.previous_stats {
            if use_freshness {
                let mut event = freshness_event(input.stats, input.reason, input.at);
                event["baseRevision"] = json!(input.revision - 1);
                event["revision"] = json!(input.revision);
                frames.delta = encode_sse_event("freshness", &event);
            } else if input.allow_freshness {
                let delta = encode_sse_event(
                    "delta",
                    &json!({
                        "type": "delta", "reason": input.reason, "baseRevision": input.revision - 1,
                        "revision": input.revision, "patch": stats_patch(previous, input.stats), "at": input.at
                    }),
                );
                if delta.len() < frames.stats.len() {
                    frames.delta = delta;
                }
            }
        }
    }
    frames
}

/// `sseFrameForClient`
pub fn sse_frame_for_client<'a>(frames: &'a Frames, delta_events: bool, freshness_events: bool, stream_revision: Option<i64>) -> &'a str {
    if delta_events {
        return if !frames.delta.is_empty() && stream_revision == Some(frames.base_revision) {
            &frames.delta
        } else {
            &frames.stats
        };
    }
    if frames.unchanged && freshness_events {
        return &frames.freshness;
    }
    &frames.stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_key_ignores_transport_clocks() {
        let a = json!({"updatedAt": "1", "periods": {}, "limits": {"updatedAt": "x", "providers": []},
            "devices": [{"deviceId": "d", "updatedAt": "1", "receivedAt": "1", "ageMs": 3, "clientHealth": {"observedAt": "1"}}]});
        let mut b = a.clone();
        b["updatedAt"] = json!("2");
        b["devices"][0]["ageMs"] = json!(9);
        b["devices"][0]["clientHealth"]["observedAt"] = json!("2");
        assert_eq!(hub_stats_content_key(&a), hub_stats_content_key(&b));
        b["devices"][0]["clientHealth"] = json!({});
        assert_ne!(hub_stats_content_key(&a), hub_stats_content_key(&b));
    }

    #[test]
    fn encoding_negotiation() {
        assert!(accepts_encoding("gzip, deflate", "gzip"));
        assert!(!accepts_encoding("gzip;q=0", "gzip"));
        assert!(accepts_encoding("*", "gzip"));
        assert!(!accepts_encoding("", "gzip"));
    }
}
