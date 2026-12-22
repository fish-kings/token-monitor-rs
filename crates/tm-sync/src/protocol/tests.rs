//! Ports `tests/shared/hubProtocol.test.js`.

use serde_json::{Value, json};

use super::*;

fn stats_with(overrides: Value) -> Value {
    let mut base = json!({
        "updatedAt": "2026-09-09T10:00:00.000Z",
        "staleAfterMs": 600000,
        "periods": { "today": { "totalTokens": 10, "sessions": { "a": { "totalTokens": 10 } } } },
        "limits": { "updatedAt": "2026-09-09T10:00:00.000Z",
            "providers": [{ "provider": "codex", "updatedAt": "2026-09-09T09:59:00.000Z", "stale": false }] },
        "devices": [{
            "deviceId": "dev-a", "updatedAt": "2026-09-09T10:00:00.000Z", "receivedAt": "2026-09-09T10:00:01.000Z",
            "ageMs": 1000, "stale": false, "periods": { "today": { "totalTokens": 10 } },
            "limits": { "updatedAt": "2026-09-09T09:59:00.000Z", "providers": [] }
        }]
    });
    for (k, v) in overrides.as_object().into_iter().flatten() {
        base[k] = v.clone();
    }
    base
}

fn stats() -> Value {
    stats_with(json!({}))
}

fn refreshed(current: &Value) -> Value {
    let mut limits = current["limits"].clone();
    limits["updatedAt"] = json!("2026-09-09T10:01:00.000Z");
    let mut device = current["devices"][0].clone();
    device["updatedAt"] = json!("2026-09-09T10:01:00.000Z");
    device["receivedAt"] = json!("2026-09-09T10:01:01.000Z");
    device["ageMs"] = json!(50);
    stats_with(json!({ "updatedAt": "2026-09-09T10:01:00.000Z", "limits": limits, "devices": [device] }))
}

fn health(observed_at: Option<&str>, overall: &str) -> Value {
    let mut h = json!({ "version": 1, "clients": { "codex": {
        "source": { "state": "detected", "detectedCount": 1, "checkedCount": 1 },
        "collection": { "state": "direct" }, "data": { "liveTokens": 1 }, "overall": overall } } });
    if let Some(at) = observed_at {
        h["observedAt"] = json!(at);
    }
    h
}

fn with_health(h: Value) -> Value {
    let mut device = stats()["devices"][0].clone();
    device["clientHealth"] = h;
    stats_with(json!({ "devices": [device] }))
}

fn fanout<'a>(stats: &'a Value, last: &'a str, fresh: bool, legacy: bool, allow: bool, reason: &'a str) -> SseFrames {
    prepare_sse_fanout(&FanoutInput {
        reason,
        stats,
        at: "2026-09-09T10:01:02.000Z",
        last_content_key: last,
        kinds: SseClientKinds { has_freshness_clients: fresh, has_legacy_clients: legacy, has_delta_clients: false },
        allow_freshness: allow,
        previous_stats: None,
        revision: 0,
    })
}

#[test]
fn content_keys_ignore_transport_timestamps() {
    let original = stats();
    assert_eq!(hub_stats_content_key(&original), hub_stats_content_key(&refreshed(&original)));
    let usage = stats_with(
        json!({ "periods": { "today": { "totalTokens": 11, "sessions": { "a": { "totalTokens": 11 } } } } }),
    );
    assert_ne!(hub_stats_content_key(&original), hub_stats_content_key(&usage));
    let mut limits = original["limits"].clone();
    limits["providers"][0]["updatedAt"] = json!("2026-09-09T10:01:00.000Z");
    let provider = stats_with(json!({ "limits": limits }));
    assert_ne!(hub_stats_content_key(&original), hub_stats_content_key(&provider));
}

#[test]
fn content_keys_ignore_health_stamp_but_keep_health_content() {
    let original = with_health(health(Some("2026-09-09T10:00:00.000Z"), "healthy"));
    let rescanned = with_health(health(Some("2026-09-09T10:01:00.000Z"), "healthy"));
    assert_eq!(hub_stats_content_key(&original), hub_stats_content_key(&rescanned));
    let degraded = with_health(health(Some("2026-09-09T10:01:00.000Z"), "warning"));
    assert_ne!(hub_stats_content_key(&original), hub_stats_content_key(&degraded));
    let unstamped = with_health(health(None, "healthy"));
    assert_ne!(hub_stats_content_key(&original), hub_stats_content_key(&unstamped));
}

#[test]
fn content_keys_ignore_live_activity_clocks() {
    let live = |at: &str| {
        stats_with(json!({ "periods": { "today": { "totalTokens": 10, "sessions": { "a": { "totalTokens": 10,
            "liveActivity": { "state": "running", "observedAt": at } } } } } }))
    };
    let a = live("2026-09-09T10:00:00.000Z");
    let b = live("2026-09-09T10:00:30.000Z");
    assert_eq!(hub_stats_content_key(&a), hub_stats_content_key(&b));
    let event = freshness_event(&b, "ingest", "2026-09-09T10:01:00.000Z");
    assert_eq!(event["stats"]["sessionActivityObservedAt"]["today"]["a"], "2026-09-09T10:00:30.000Z");
    let applied = apply_freshness_event(&a, &event);
    assert_eq!(applied["periods"]["today"]["sessions"]["a"]["liveActivity"]["observedAt"], "2026-09-09T10:00:30.000Z");
}

#[test]
fn freshness_carries_health_stamp_flat() {
    let original = with_health(health(Some("2026-09-09T10:00:00.000Z"), "healthy"));
    let current = with_health(health(Some("2026-09-09T10:01:00.000Z"), "healthy"));
    let event = freshness_event(&current, "ingest", "2026-09-09T10:01:02.000Z");
    assert_eq!(event["stats"]["devices"][0]["clientHealthObservedAt"], "2026-09-09T10:01:00.000Z");
    assert!(event["stats"]["devices"][0].get("clientHealth").is_none());
    let applied = apply_freshness_event(&original, &event);
    assert_eq!(applied["devices"][0]["clientHealth"]["observedAt"], "2026-09-09T10:01:00.000Z");
    assert_eq!(applied["devices"][0]["clientHealth"]["clients"], original["devices"][0]["clientHealth"]["clients"]);
    assert!(applied["devices"][0].get("clientHealthObservedAt").is_none());
}

#[test]
fn freshness_without_health_does_not_create_it() {
    let original = stats();
    let mut event = freshness_event(&refreshed(&original), "ingest", "2026-09-09T10:01:02.000Z");
    assert!(event["stats"]["devices"][0].get("clientHealthObservedAt").is_none());
    event["stats"]["devices"][0]["clientHealthObservedAt"] = json!("2026-09-09T10:01:00.000Z");
    let applied = apply_freshness_event(&original, &event);
    assert!(applied["devices"][0].get("clientHealth").is_none());
    assert!(applied["devices"][0].get("clientHealthObservedAt").is_none());
}

#[test]
fn freshness_updates_live_metadata_only() {
    let original = stats();
    let mut device = original["devices"][0].clone();
    device["updatedAt"] = json!("2026-09-09T10:02:00.000Z");
    device["receivedAt"] = json!("2026-09-09T10:02:01.000Z");
    device["ageMs"] = json!(5);
    let current = stats_with(json!({
        "updatedAt": "2026-09-09T10:02:00.000Z",
        "limits": { "updatedAt": "2026-09-09T10:02:00.000Z", "providers": [{ "provider": "should-not-be-sent" }] },
        "devices": [device]
    }));
    let event = freshness_event(&current, "ingest", "2026-09-09T10:02:02.000Z");
    let applied = apply_freshness_event(&original, &event);
    assert_eq!(applied["updatedAt"], current["updatedAt"]);
    assert_eq!(applied["devices"][0]["receivedAt"], current["devices"][0]["receivedAt"]);
    assert_eq!(applied["devices"][0]["ageMs"], 5);
    assert_eq!(applied["periods"], original["periods"]);
    assert_eq!(applied["devices"][0]["periods"], original["devices"][0]["periods"]);
    assert_eq!(event["stats"]["limits"], json!({ "updatedAt": current["limits"]["updatedAt"] }));
    let mut expected = original["limits"].clone();
    expected["updatedAt"] = current["limits"]["updatedAt"].clone();
    assert_eq!(applied["limits"], expected);
}

#[test]
fn fanout_frames_per_subscriber_kind() {
    let current = stats();
    let frames = prepare_sse_fanout(&FanoutInput {
        reason: "ingest",
        stats: &current,
        at: "2026-09-09T10:00:00.000Z",
        last_content_key: "",
        kinds: SseClientKinds { has_freshness_clients: true, has_legacy_clients: true, has_delta_clients: false },
        allow_freshness: true,
        previous_stats: None,
        revision: 0,
    });
    assert_eq!(frames.freshness, "");
    assert!(!frames.unchanged);
    assert_eq!(
        frames.stats,
        encode_sse_event(
            "stats",
            &json!({ "type": "stats", "reason": "ingest", "stats": current, "at": "2026-09-09T10:00:00.000Z" })
        )
    );
    let fresh_client = SseClient { freshness_events: true, ..Default::default() };
    assert_eq!(sse_frame_for_client(&frames, &fresh_client), frames.stats);
    assert_eq!(sse_frame_for_client(&frames, &SseClient::default()), frames.stats);

    let next = refreshed(&current);
    let unchanged = fanout(&next, &frames.content_key, true, true, true, "ingest");
    assert!(unchanged.unchanged);
    assert!(!unchanged.stats.is_empty() && !unchanged.freshness.is_empty());
    assert_eq!(sse_frame_for_client(&unchanged, &fresh_client), unchanged.freshness);
    assert_eq!(sse_frame_for_client(&unchanged, &SseClient::default()), unchanged.stats);

    let key = hub_stats_content_key(&current);
    let only_fresh = fanout(&next, &key, true, false, true, "ingest");
    assert_eq!(only_fresh.stats, "");
    assert!(only_fresh.freshness.starts_with("event: freshness\n"));
    let only_legacy = fanout(&next, &key, false, true, true, "ingest");
    assert!(only_legacy.stats.starts_with("event: stats\n"));
    assert_eq!(only_legacy.freshness, "");
    let nobody = fanout(&next, &key, false, false, true, "ingest");
    assert_eq!((nobody.stats.as_str(), nobody.freshness.as_str()), ("", ""));

    for reason in ["subscriptions", "delete"] {
        let forced = fanout(&next, &key, true, true, false, reason);
        assert!(!forced.unchanged);
        assert_eq!(forced.freshness, "");
        assert!(forced.stats.contains(&format!("\"reason\":\"{reason}\"")));
        assert_eq!(sse_frame_for_client(&forced, &fresh_client), forced.stats);
    }
}

#[test]
fn client_kinds_classification() {
    let f = SseClient { freshness_events: true, ..Default::default() };
    let l = SseClient::default();
    assert_eq!(sse_client_kinds(&[]), SseClientKinds::default());
    assert_eq!(sse_client_kinds(&[f]), SseClientKinds { has_freshness_clients: true, ..Default::default() });
    assert_eq!(sse_client_kinds(&[l]), SseClientKinds { has_legacy_clients: true, ..Default::default() });
    assert_eq!(
        sse_client_kinds(&[f, l, f]),
        SseClientKinds { has_freshness_clients: true, has_legacy_clients: true, has_delta_clients: false }
    );
    let empty = SseFrames { unchanged: true, ..Default::default() };
    assert_eq!(sse_frame_for_client(&empty, &f), "");
}

#[test]
fn protocol_features_need_explicit_headers() {
    assert!(wants_minimal_response(&header_value([("X-Token-Monitor-Response", "minimal")], HUB_RESPONSE_HEADER)));
    assert!(!wants_minimal_response(&header_value([], HUB_RESPONSE_HEADER)));
    assert!(wants_freshness_events("3"));
    assert!(!wants_freshness_events(""));
    assert!(accepts_encoding("br, gzip", "gzip"));
    assert!(accepts_encoding("br, gzip ; q=0.5", "gzip"));
    assert!(!accepts_encoding("gzip;q=0, br", "gzip"));
    assert!(accepts_encoding("*;q=0.5", "gzip"));
    assert!(!accepts_encoding("gzip;q=0, *;q=1", "gzip"));
}
