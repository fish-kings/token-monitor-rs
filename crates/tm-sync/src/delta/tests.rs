//! Ports `tests/shared/hubDelta.test.js` and `tests/shared/uploadDelta.test.js`.

use serde_json::{Value, json};

use super::*;
use crate::protocol::{
    FanoutInput, SseClient, encode_sse_event, prepare_sse_fanout, sse_client_kinds, sse_frame_for_client,
    wants_delta_events, wants_freshness_events,
};

fn stats(n: u64) -> Value {
    json!({
        "periods": { "today": { "totalTokens": n, "sessions": { "a/~:1": { "totalTokens": n,
            "liveActivity": { "state": "running", "observedAt": format!("2026-10-28T10:00:0{n}.000Z") } } } } },
        "devices": [{ "deviceId": "one", "note": "unchanged ".repeat(1000), "periods": { "today": { "totalTokens": n } } }],
        "historyRevision": "one"
    })
}

fn patch_value(before: &Value, after: &Value) -> Value {
    Value::Array(stats_patch(before, after))
}

#[test]
fn json_patch_round_trips_edge_cases() {
    let cases = [
        (json!({"a": 1, "b": null}), json!({"a": null, "c": 0})),
        (json!({"a": {"b": 1}, "stable": {}}), json!({"a": {}, "stable": {}})),
        (json!({"a": [{"b": 1}, 2]}), json!({"a": [{"b": 2}, null]})),
        (json!({"a": [1, 2]}), json!({"a": []})),
        (json!({"a": {}}), json!({"a": [1]})),
        (json!({"list": [null]}), json!({"list": [null], "b": {}})),
        (json!({"/~": 1}), json!({"/~": 0})),
        (
            json!({"__proto__": {"polluted": false}, "constructor": 0}),
            json!({"__proto__": {"polluted": true}, "constructor": 1}),
        ),
    ];
    for (before, after) in cases {
        let original = before.clone();
        let patch = patch_value(&before, &after);
        assert_eq!(apply_stats_patch(&before, &patch).expect("apply"), after);
        assert_eq!(before, original);
    }
}

#[test]
fn escaped_keys_use_json_pointer_escapes() {
    let patch = stats_patch(&json!({"/~": 1}), &json!({"/~": 0}));
    assert_eq!(patch, vec![json!({"op": "replace", "path": "/~1~0", "value": 0})]);
}

#[test]
fn session_rows_are_replaced_atomically() {
    let before = stats(1);
    let after = stats(2);
    let patch = stats_patch(&before, &after);
    assert!(patch.iter().any(|p| p["path"] == "/periods/today/sessions/a~1~0:1" && p["op"] == "replace"));
    let result = apply_stats_patch(&before, &Value::Array(patch)).expect("apply");
    assert_eq!(result, after);
    assert_eq!(result["periods"]["today"]["sessions"]["a/~:1"]["liveActivity"]["state"], "running");
    assert_eq!(before["periods"]["today"]["totalTokens"], 1);
}

#[test]
fn invalid_patches_fail_without_mutating_the_baseline() {
    let before = stats(1);
    let original = before.clone();
    for entry in [
        json!({"op": "move", "path": "/devices", "value": []}),
        json!({"op": "replace", "path": "/missing", "value": 1}),
        json!({"op": "add", "path": "/constructor/prototype/polluted", "value": true}),
        json!({"op": "remove", "path": "/periods/toString"}),
        json!({"op": "add", "path": "/devices/01", "value": {}}),
        json!({"op": "replace", "path": "/devices/-", "value": {}}),
        json!({"op": "add", "path": "/devices/100", "value": {}}),
        json!({"op": "replace", "path": "/periods/~2", "value": 1}),
        json!({"op": "replace", "path": "/devices"}),
        json!({"op": "remove", "path": ""}),
    ] {
        let patch = json!([{"op": "replace", "path": "/historyRevision", "value": "two"}, entry]);
        assert!(apply_stats_patch(&before, &patch).is_err(), "{entry}");
        assert_eq!(before, original);
    }
    assert!(apply_stats_patch(&before, &json!({})).is_err());
}

#[test]
fn receiver_rejects_missing_duplicate_and_reordered_deltas() {
    let mut r = StatsStreamReceiver::new();
    let delta = json!({"baseRevision": 1, "revision": 2, "patch": patch_value(&stats(1), &stats(2))});
    assert!(r.receive("delta", &delta).is_err());
    r.receive("snapshot", &json!({"stats": stats(1), "revision": 1})).expect("snapshot");
    let mut wrong = delta.clone();
    wrong["baseRevision"] = json!(0);
    assert!(r.receive("delta", &wrong).is_err());
    assert_eq!(r.receive("delta", &delta).expect("delta").cloned(), Some(stats(2)));
    assert!(r.receive("delta", &delta).is_err());
    r.receive("stats", &json!({"stats": stats(3), "revision": 7})).expect("stats");
    let next = r.receive("delta", &json!({"baseRevision": 7, "revision": 8, "patch": []})).expect("delta");
    assert_eq!(next.cloned(), Some(stats(3)));
    r.receive("snapshot", &json!({"stats": stats(1)})).expect("snapshot");
    assert!(r.receive("delta", &delta).is_err());
    assert_eq!(r.receive("ping", &json!({})).expect("ignored"), None);
}

#[test]
fn versioned_freshness_keeps_its_revision_chain() {
    let mut current = StatsStreamReceiver::new();
    current.receive("snapshot", &json!({"stats": stats(1), "revision": 1})).expect("snapshot");
    for revision in [Value::Null, json!("2"), json!(1.5)] {
        assert!(current.receive("freshness", &json!({"stats": {}, "revision": revision})).is_err());
    }
    assert!(current.receive("freshness", &json!({"stats": {}})).is_err());
    let next = current.receive("delta", &json!({"baseRevision": 1, "revision": 2, "patch": []})).expect("delta");
    assert_eq!(next.cloned(), Some(stats(1)));
    let mut legacy = StatsStreamReceiver::new();
    legacy.receive("snapshot", &json!({"stats": stats(1)})).expect("snapshot");
    assert_eq!(legacy.receive("freshness", &json!({"stats": {}})).expect("fresh").cloned(), Some(stats(1)));
}

#[test]
fn mixed_fanout_uses_one_revision_chain() {
    let before = stats(1);
    let after = stats(2);
    let client = SseClient { delta_events: true, freshness_events: true, stream_revision: Some(1) };
    let clients = [client, SseClient { freshness_events: true, ..Default::default() }, SseClient::default()];
    let input = FanoutInput {
        reason: "ingest",
        stats: &after,
        at: "2026-10-28T10:00:00.000Z",
        last_content_key: "",
        kinds: sse_client_kinds(&clients),
        allow_freshness: true,
        previous_stats: Some(&before),
        revision: 2,
    };
    let frames = prepare_sse_fanout(&input);
    assert!(sse_frame_for_client(&frames, &client).starts_with("event: delta"));
    assert!(sse_frame_for_client(&frames, &SseClient { stream_revision: None, ..client }).starts_with("event: stats"));
    assert!(sse_frame_for_client(&frames, &clients[1]).starts_with("event: stats"));
    let mut r = StatsStreamReceiver::new();
    r.receive("snapshot", &json!({"stats": before, "revision": 1})).expect("snapshot");
    let delta = frames.delta.as_deref().expect("delta");
    let data: Value = serde_json::from_str(delta.split("data: ").nth(1).expect("data").trim()).expect("json");
    assert_eq!(r.receive("delta", &data).expect("delta").cloned(), Some(after.clone()));

    let forced = prepare_sse_fanout(&FanoutInput { allow_freshness: false, ..input.clone() });
    assert_eq!(forced.delta, None);
    assert!(sse_frame_for_client(&forced, &client).starts_with("event: stats"));
    assert!(wants_delta_events("4"));
    assert!(!wants_delta_events("3"));
    assert!(wants_freshness_events("3"));
}

#[test]
fn large_delta_falls_back_to_full_frame() {
    let (s, p) = (json!({"n": 2}), json!({"n": 1}));
    let kinds = crate::protocol::SseClientKinds { has_delta_clients: true, ..Default::default() };
    let input = FanoutInput {
        reason: "ingest",
        stats: &s,
        at: "t",
        last_content_key: "",
        kinds,
        allow_freshness: true,
        previous_stats: Some(&p),
        revision: 2,
    };
    let frames = prepare_sse_fanout(&input);
    assert_eq!(frames.delta, None);
    let client = SseClient { delta_events: true, stream_revision: Some(1), ..Default::default() };
    assert!(sse_frame_for_client(&frames, &client).starts_with("event: stats"));
}

#[test]
fn fanout_selects_exact_utf8_smaller_frame() {
    let kinds = crate::protocol::SseClientKinds { has_delta_clients: true, ..Default::default() };
    let check = |previous: Value, next: Value| -> i64 {
        let delta = encode_sse_event(
            "delta",
            &json!({"type": "delta", "reason": "ingest", "baseRevision": 1, "revision": 2,
                "patch": stats_patch(&previous, &next), "at": "2026-10-28T10:00:00.000Z"}),
        );
        let frames = prepare_sse_fanout(&FanoutInput {
            reason: "ingest",
            stats: &next,
            at: "2026-10-28T10:00:00.000Z",
            last_content_key: "",
            kinds,
            allow_freshness: true,
            previous_stats: Some(&previous),
            revision: 2,
        });
        let expected = (delta.len() < frames.stats.len()).then(|| delta.clone());
        assert_eq!(frames.delta, expected);
        delta.len() as i64 - frames.stats.len() as i64
    };
    for text in ["x", "中", "😀", "a中😀"] {
        for stable_len in [0, 16, 64, 128, 512] {
            for changed in [1, 16, 128] {
                let stable = text.repeat(stable_len);
                check(json!({"stable": stable, "value": ""}), json!({"stable": stable, "value": text.repeat(changed)}));
            }
        }
    }
    let padding = check(json!({"stable": "", "n": 1}), json!({"stable": "", "n": 2}));
    assert!(padding > 0);
    for offset in [-1i64, 0, 1] {
        let stable = "x".repeat((padding + offset) as usize);
        let diff = check(json!({"stable": stable, "n": 1}), json!({"stable": stable, "n": 2}));
        assert_eq!(diff, if offset == 0 { 0 } else { -offset });
    }
}

#[test]
fn seeded_stream_replay_preserves_snapshot_equivalence() {
    let mut seed: u64 = 123;
    let mut rand = || {
        seed = (seed * 16807) % 2147483647;
        seed
    };
    let mut receiver = StatsStreamReceiver::new();
    let mut before = stats(1);
    receiver.receive("snapshot", &json!({"stats": before, "revision": 0})).expect("snapshot");
    for i in 1..=200i64 {
        let mut after = before.clone();
        let key = format!("s{}", rand() % 12);
        let remove = rand() % 3 == 0;
        {
            let sessions = after["periods"]["today"]["sessions"].as_object_mut().expect("sessions");
            if remove {
                sessions.shift_remove(&key);
            } else {
                let tokens = rand() % 100;
                let extra = if rand() % 2 == 1 { Value::Null } else { json!({"state": "waiting"}) };
                sessions.insert(key, json!({"totalTokens": tokens, "extra": extra}));
            }
        }
        let devices = after["devices"].as_array_mut().expect("devices");
        if i % 9 == 0 {
            devices.reverse();
        }
        if i % 13 == 0 {
            devices.push(json!({"deviceId": format!("d{i}"), "periods": {}}));
        }
        if i % 17 == 0 && !devices.is_empty() {
            devices.remove(0);
        }
        let delta = json!({"baseRevision": i - 1, "revision": i, "patch": patch_value(&before, &after)});
        assert_eq!(receiver.receive("delta", &delta).expect("delta").cloned(), Some(after.clone()));
        before = after;
    }
}

#[test]
fn upload_body_ceiling() {
    assert_eq!(MAX_UPLOAD_BYTES, 2 * 1024 * 1024);
    assert_eq!(MAX_JSON_BODY_BYTES, MAX_UPLOAD_BYTES);
}

#[test]
fn upload_baselines_require_exact_revision_and_bind_identity() {
    let mut cache = UploadBaselines::default();
    let initial = json!({"deviceId": "a", "value": 10, "nullable": 1, "nested": {"__proto__": null}});
    let ack = cache.commit("a", &initial).expect("ack");
    let revision = ack["revision"].as_str().expect("revision").to_string();
    assert_eq!(ack["version"], 1);
    let delta = json!({"deviceId": "a", "baseRevision": revision, "patch": [
        {"op": "replace", "path": "/value", "value": 0}, {"op": "replace", "path": "/nullable", "value": null}]});
    let mut expected = initial.clone();
    expected["value"] = json!(0);
    expected["nullable"] = Value::Null;
    assert_eq!(cache.prepare(&delta).expect("prepare"), expected);
    let with = |patch: Value| {
        let mut d = delta.clone();
        d["patch"] = patch;
        d
    };
    let mut wrong = delta.clone();
    wrong["baseRevision"] = json!("wrong");
    assert_eq!(cache.prepare(&wrong).unwrap_err().status, 409);
    let mut bad = delta["patch"].as_array().expect("patch").clone();
    bad.push(json!({"op": "replace", "path": "/missing/x", "value": 1}));
    assert_eq!(cache.prepare(&with(Value::Array(bad))).unwrap_err().status, 400);
    assert_eq!(cache.prepare(&with(json!([]))).expect("empty")["value"], 10);
    assert_eq!(
        cache.prepare(&with(json!([{"op": "replace", "path": "/deviceId", "value": "b"}]))).unwrap_err().status,
        400
    );
    assert_eq!(cache.prepare(&with(json!([{"op": "replace", "path": "", "value": []}]))).unwrap_err().status, 400);
    let next = cache.commit("a", &cache.prepare(&delta).expect("prepare")).expect("ack");
    assert_ne!(next["revision"], ack["revision"]);
    assert_eq!(cache.prepare(&delta).unwrap_err().status, 409);
}

#[test]
fn upload_baselines_are_bounded() {
    let mut cache = UploadBaselines::new(1, 16 * MAX_UPLOAD_BYTES);
    let ack = cache.commit("a", &json!({"deviceId": "a"})).expect("ack");
    let revision = ack["revision"].clone();
    let huge = json!({"deviceId": "a", "baseRevision": revision,
        "patch": [{"op": "add", "path": "/huge", "value": "x".repeat(MAX_UPLOAD_BYTES)}]});
    assert_eq!(cache.prepare(&huge).unwrap_err().status, 413);
    cache.commit("b", &json!({"deviceId": "b"}));
    let empty = json!({"deviceId": "a", "baseRevision": revision, "patch": []});
    assert_eq!(cache.prepare(&empty).unwrap_err().status, 409);
    let mut bounded = UploadBaselines::new(32, 100);
    assert_eq!(bounded.commit("a", &json!({"deviceId": "a", "huge": "x".repeat(101)})), None);
    assert_eq!(UploadBaselines::default().prepare(&empty).unwrap_err().status, 409);
}
