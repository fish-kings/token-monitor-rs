//! SSE, upload-delta and lifecycle tests — ports of upstream
//! `server.test.js` (stream cases), `deltaStream.test.js`,
//! `uploadDelta.test.js`, `shutdown.test.js` and `persistence.test.js`.

mod common;

use common::{Fixture, config, iso_ago, temp_dir, utc_today_at};
use serde_json::{Value, json};
use tm_hub::wire::patch::apply_stats_patch;
use tm_hub::{Hub, HubConfig, HubError};

fn base_payload(activity_at: &str) -> Value {
    let at = utc_today_at("10:00:00.000");
    json!({
        "deviceId": "dev-a", "updatedAt": at,
        "today": {"totalTokens": 1, "sessions": {"a": {"client": "codex", "sessionId": "a", "totalTokens": 1, "lastUsedAt": at,
            "liveActivity": {"state": "waiting", "observedAt": activity_at}}}},
        "clientHealth": {"version": 1, "clients": {"codex": {"source": {"checkedCount": 1, "detectedCount": 1}, "collection": {"state": "direct"}, "data": {"liveTokens": 1}}}, "observedAt": at}
    })
}

#[test]
fn the_stats_stream_coalesces_bursts_and_negotiates_freshness_events() {
    let f = Fixture::with_config("shh", false, |c| c.broadcast_delay_ms = 200);
    let base = base_payload(&iso_ago(2000));
    f.hub().ingest(&base).unwrap();
    let modern = f.open_sse(Some("3"));
    let legacy = f.open_sse(Some("2"));
    assert_eq!(modern.take(1)[0].event, "snapshot");
    assert_eq!(legacy.take(1)[0].event, "snapshot");

    let refreshed = utc_today_at("10:01:00.000");
    let mut next = base.clone();
    next["updatedAt"] = json!(refreshed);
    next["clientHealth"]["observedAt"] = json!(refreshed);
    f.hub().ingest(&next).unwrap();
    let m = modern.take(1);
    let l = legacy.take(1);
    assert_eq!(m[0].event, "freshness");
    assert_eq!(m[0].data["stats"]["devices"][0]["updatedAt"], refreshed);
    assert_eq!(m[0].data["stats"]["devices"][0]["clientHealthObservedAt"], refreshed);
    assert_eq!(l[0].event, "stats");
    assert_eq!(l[0].data["stats"]["devices"][0]["updatedAt"], refreshed);

    // A session-only lease renewal must not resend accounting detail.
    let renewed = iso_ago(1000);
    let mut lease = base.clone();
    lease["today"]["sessions"]["a"]["liveActivity"]["observedAt"] = json!(renewed);
    f.hub().ingest(&lease).unwrap();
    let m = modern.take(1);
    let l = legacy.take(1);
    assert_eq!(m[0].event, "freshness");
    let clocks = &m[0].data["stats"]["sessionActivityObservedAt"]["today"];
    assert_eq!(clocks.as_object().unwrap().values().next().unwrap(), &json!(renewed));
    assert_eq!(l[0].event, "stats");

    let mut changed = base.clone();
    changed["updatedAt"] = json!(utc_today_at("10:02:00.000"));
    changed["today"]["totalTokens"] = json!(2);
    f.hub().ingest(&changed).unwrap();
    let m = modern.take(1);
    assert_eq!(m[0].event, "stats");
    assert_eq!(m[0].data["stats"]["periods"]["today"]["totalTokens"], 2);
    assert_eq!(legacy.take(1)[0].event, "stats");

    for total in 3..=12 {
        let mut burst = base.clone();
        burst["updatedAt"] = json!(utc_today_at(&format!("10:02:{total:02}.000")));
        burst["today"]["totalTokens"] = json!(total);
        f.hub().ingest(&burst).unwrap();
    }
    modern.wait(1);
    std::thread::sleep(std::time::Duration::from_millis(250));
    let events = modern.take(1);
    assert_eq!(events.len(), 1, "a burst is coalesced into one frame");
    assert_eq!(events[0].data["stats"]["periods"]["today"]["totalTokens"], 12);
    assert_eq!(legacy.take(1).len(), 1);
}

#[test]
fn v4_deltas_reconstruct_the_full_snapshot_and_mutations_send_full_stats() {
    let f = Fixture::new("shh", false);
    f.hub().ingest(&json!({"deviceId": "a", "today": {"totalTokens": 1, "clients": {"codex": 1}}})).unwrap();
    let stream = f.open_sse(Some("4"));
    let legacy = f.open_sse(None);
    let snapshot = stream.take(1).remove(0);
    legacy.take(1);
    assert_eq!(snapshot.event, "snapshot");
    let mut revision = snapshot.data["revision"].as_i64().expect("first subscriber gets a revisioned snapshot");
    let mut stats = snapshot.data["stats"].clone();

    f.hub().ingest(&json!({"deviceId": "a", "today": {"totalTokens": 5, "clients": {"codex": 5}}})).unwrap();
    let delta = stream.take(1).remove(0);
    assert_eq!(delta.event, "delta");
    assert_eq!(delta.data["baseRevision"], revision);
    assert_eq!(delta.data["revision"], revision + 1);
    stats = apply_stats_patch(&stats, &delta.data["patch"]).unwrap();
    revision += 1;
    let full = legacy.take(1).remove(0);
    assert_eq!(full.event, "stats");
    let strip = |mut v: Value| {
        v.as_object_mut().unwrap().remove("updatedAt");
        v["limits"].as_object_mut().unwrap().remove("updatedAt");
        for d in v["devices"].as_array_mut().unwrap() {
            d.as_object_mut().unwrap().remove("ageMs");
        }
        v
    };
    assert_eq!(strip(stats.clone()), strip(full.data["stats"].clone()));

    f.hub().set_subscriptions(Some(&json!([])), Some(&json!(""))).unwrap();
    let sub = stream.take(1).remove(0);
    assert_eq!(sub.event, "stats");
    assert_eq!(sub.data["reason"], "subscriptions");
    assert_eq!(sub.data["revision"], revision + 1);
    assert_ne!(sub.data["stats"]["subscriptionsUpdatedAt"], "");
    f.hub().delete_device("a").unwrap();
    let deleted = stream.take(1).remove(0);
    assert_eq!(deleted.event, "stats");
    assert_eq!(deleted.data["reason"], "delete");
    assert_eq!(deleted.data["stats"]["devices"], json!([]));
}

#[test]
fn every_subscriber_receives_identical_frames() {
    let f = Fixture::new("shh", false);
    let streams: Vec<_> = (0..3).map(|_| f.open_sse(None)).collect();
    for s in &streams {
        s.take(1);
    }
    f.hub().ingest(&json!({"deviceId": "a", "today": {"totalTokens": 3}})).unwrap();
    let frames: Vec<Value> = streams.iter().map(|s| s.take(1)[0].data.clone()).collect();
    assert!(frames.windows(2).all(|w| w[0] == w[1]));
}

#[test]
fn the_stream_requires_the_secret() {
    let f = Fixture::new("shh", false);
    assert_eq!(f.client.get(f.url("/api/stats/stream")).send().unwrap().status(), 401);
}

fn upload(f: &Fixture, path: &str, body: &Value, header: bool) -> reqwest::blocking::Response {
    let mut request = f.auth(f.client.post(f.url(path))).header("x-token-monitor-response", "minimal");
    if header {
        request = request.header("x-token-monitor-upload", "1");
    }
    request.json(body).send().unwrap()
}

#[test]
fn upload_deltas_follow_the_acknowledged_wire_payload() {
    let f = Fixture::new("fixture", false);
    let full = json!({"deviceId": "d", "today": {"totalTokens": 10, "clients": {"codex": 10}}, "allTime": {"totalTokens": 10}});
    let ack: Value = upload(&f, "/api/ingest", &full, true).json().unwrap();
    assert_eq!(ack["upload"]["version"], 1);
    let revision = ack["upload"]["revision"].as_str().unwrap().to_string();
    // Legacy hubs ignore the header; here a header-less full ingest omits `upload`.
    let delta = json!({"deviceId": "d", "baseRevision": revision, "patch": [
        {"op": "replace", "path": "/today/totalTokens", "value": 0}, {"op": "remove", "path": "/today/clients"}]});
    let applied = upload(&f, "/api/ingest/delta", &delta, false);
    assert_eq!(applied.status(), 200);
    let next: Value = applied.json().unwrap();
    assert_ne!(next["upload"]["revision"], json!(revision));
    let device = f.device();
    assert_eq!(device["periods"]["today"]["totalTokens"], 0);
    assert_eq!(device["periods"]["today"]["clients"], json!({}));
    // A replay against the superseded token is a mismatch.
    let replay = upload(&f, "/api/ingest/delta", &delta, false);
    assert_eq!(replay.status(), 409);
    assert_eq!(replay.json::<Value>().unwrap(), json!({"error": "upload_baseline_mismatch"}));
    // Malformed patches leave the committed revision usable.
    let current = next["upload"]["revision"].as_str().unwrap().to_string();
    for patch in [
        json!([{"op": "move", "path": "/today"}]),
        json!([{"op": "replace", "path": "/deviceId", "value": "other"}]),
        json!("x"),
    ] {
        let bad =
            upload(&f, "/api/ingest/delta", &json!({"deviceId": "d", "baseRevision": current, "patch": patch}), false);
        assert_eq!(bad.status(), 400, "{patch}");
    }
    let ok = upload(
        &f,
        "/api/ingest/delta",
        &json!({"deviceId": "d", "baseRevision": current, "patch": [{"op": "replace", "path": "/today/totalTokens", "value": 4}]}),
        false,
    );
    assert_eq!(ok.status(), 200);
    let latest = ok.json::<Value>().unwrap()["upload"]["revision"].as_str().unwrap().to_string();
    // A legacy full write invalidates the baseline; so does deletion.
    upload(&f, "/api/ingest", &full, false);
    let stale = json!({"deviceId": "d", "baseRevision": latest, "patch": []});
    assert_eq!(upload(&f, "/api/ingest/delta", &stale, false).status(), 409);
    let fresh: Value = upload(&f, "/api/ingest", &full, true).json().unwrap();
    f.auth(f.client.delete(f.url("/api/devices/d"))).send().unwrap();
    let after_delete = json!({"deviceId": "d", "baseRevision": fresh["upload"]["revision"], "patch": []});
    assert_eq!(upload(&f, "/api/ingest/delta", &after_delete, false).status(), 409);
}

#[test]
fn stop_closes_admission_ends_streams_and_saves_batched_uploads() {
    let dir = temp_dir();
    let cfg = HubConfig { persist_interval_ms: 60_000, ..config(&dir, "shh", false) };
    let handle = Hub::start(cfg.clone()).unwrap();
    let client = reqwest::blocking::Client::builder().no_proxy().build().unwrap();
    let stream = common::Sse::open(
        client
            .get(format!("http://{}/api/stats/stream", handle.local_addr()))
            .header("authorization", "Bearer shh")
            .send()
            .unwrap(),
    );
    stream.wait(1);
    handle.ingest(&json!({"deviceId": "batched", "today": {"totalTokens": 7}})).unwrap();
    let hub = handle.hub().clone();
    handle.stop().unwrap();
    stream.wait_ended();
    assert!(matches!(hub.ingest(&json!({"deviceId": "late"})), Err(HubError::Stopping)));
    drop(hub);
    let reopened = Hub::open(cfg).unwrap();
    let devices = reopened.get_devices();
    assert_eq!(devices["devices"].as_array().unwrap().len(), 1);
    assert_eq!(devices["devices"][0]["periods"]["today"]["totalTokens"], 7);
}

#[test]
fn batching_keeps_live_reads_and_immediate_writes_flush_the_batch() {
    let dir = temp_dir();
    let cfg = HubConfig { persist_interval_ms: 60_000, ..config(&dir, "", false) };
    let hub = Hub::open(cfg.clone()).unwrap();
    hub.ingest(&json!({"deviceId": "a", "today": {"totalTokens": 1}})).unwrap();
    assert_eq!(hub.device_count(), 1, "uploads stay live before the save deadline");
    // Subscription edits persist immediately, taking pending uploads along.
    hub.set_subscriptions(Some(&json!([])), Some(&json!(""))).unwrap();
    drop(hub);
    let reopened = Hub::open(cfg).unwrap();
    assert_eq!(reopened.device_count(), 1);
    assert_ne!(reopened.get_subscriptions()["updatedAt"], "");
}

#[test]
fn a_second_hub_on_the_same_file_cannot_overwrite_newer_revisions() {
    let dir = temp_dir();
    let first = Hub::open(config(&dir, "", false)).unwrap();
    let second = Hub::open(config(&dir, "", false)).unwrap();
    first.ingest(&json!({"deviceId": "a", "today": {"totalTokens": 1}})).unwrap();
    assert!(matches!(second.ingest(&json!({"deviceId": "b"})), Err(HubError::Storage(_))));
    assert_eq!(second.device_count(), 0, "a failed commit rolls the live state back");
}
