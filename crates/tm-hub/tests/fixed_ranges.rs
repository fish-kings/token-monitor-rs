//! `/api/fixed-ranges` and `/api/ingest/compact` (ports the Node cases of
//! upstream `tests/hub/fixedRangeUploads.test.js`).

mod common;

use common::Fixture;
use serde_json::{Value, json};
use tm_sync::fixed_range::{decode_fixed_range_period, encode_fixed_range_snapshot, page_json, page_rows};

const OBSERVED_AT: &str = "2026-11-25T01:00:00.000Z";

fn record(device_id: &str, total: i64) -> Value {
    json!({ "deviceId": device_id, "updatedAt": OBSERVED_AT,
        "periodWindows": { "today": { "key": "2026-11-25", "endsAt": "2026-11-26T00:00:00.000Z" }, "timeZone": "UTC" },
        "today": { "totalTokens": total }, "month": { "totalTokens": total }, "allTime": { "totalTokens": total } })
}

fn range_record(device_id: &str, total: i64) -> Value {
    let sessions: serde_json::Map<String, Value> = (0..3)
        .map(|i| {
            (
                format!("claude:s{i}"),
                json!({ "client": "claude", "sessionId": format!("s{i}"),
                "totalTokens": total / 3, "title": "private title", "projectLabel": "Project" }),
            )
        })
        .collect();
    let mut r = record(device_id, total);
    r["nativeRanges"] = json!({ "last7": { "totalTokens": total, "clients": { "claude": total },
        "models": { "first": total - 1, "second": 1 }, "sessions": sessions } });
    r["nativeRangeWindows"] = json!({ "last7": { "start": "2026-11-19", "end": "2026-11-25" } });
    r
}

fn with_header(f: &Fixture, method: &str, path: &str, body: &Value) -> reqwest::blocking::Response {
    let method = reqwest::Method::from_bytes(method.as_bytes()).unwrap();
    f.auth(f.client.request(method, f.url(path))).header("x-token-monitor-fixed-ranges", "1").json(body).send().unwrap()
}

#[test]
fn publishes_complete_range_pages_for_two_devices() {
    let f = Fixture::new("fixture", false);
    let mut totals = 0;
    for (device_id, multiplier) in [("mac", 1), ("pc", 2)] {
        let total = 30 * multiplier;
        let ingest = with_header(&f, "POST", "/api/ingest", &record(device_id, total));
        assert_eq!(ingest.status(), 200);
        let ack: Value = ingest.json().unwrap();
        assert_eq!(ack["fixedRanges"], 1);
        assert_eq!(ack["fixedRangeRevision"], Value::Null);

        let snap = encode_fixed_range_snapshot(&range_record(device_id, total), 1000, true).unwrap();
        assert!(snap.pages.len() >= 2);
        let endpoint = format!("/api/fixed-ranges?deviceId={device_id}");
        let revision = format!("00000000-0000-0000-0000-00000000000{multiplier}");
        let payload = |page: usize| {
            let mut p = json!({ "revision": revision, "observedAt": OBSERVED_AT, "page": page,
                "rows": page_json(&snap.pages[page]) });
            if page == 0 {
                p["ranges"] = Value::Object(snap.ranges.clone());
                p["totalPages"] = json!(snap.pages.len());
            }
            p
        };
        for page in 0..snap.pages.len() {
            let response = f.send("PUT", &endpoint, &payload(page));
            assert_eq!(response.status(), 200);
            let complete = response.json::<Value>().unwrap()["complete"] == true;
            assert_eq!(complete, page == snap.pages.len() - 1);
            if !complete {
                assert_eq!(f.get(&endpoint).status(), 404);
            }
            if page == 0 && !complete {
                assert_eq!(f.send("PUT", &endpoint, &payload(0)).json::<Value>().unwrap(), json!({"complete": false}));
                let mut conflicting = payload(0);
                let n = conflicting["rows"][0][3]["totalTokens"].as_i64().unwrap();
                conflicting["rows"][0][3]["totalTokens"] = json!(n + 1);
                assert_eq!(f.send("PUT", &endpoint, &conflicting).status(), 409);
            }
        }
        assert_eq!(f.client.get(f.url(&endpoint)).send().unwrap().status(), 401);
        assert_eq!(f.get(&format!("{endpoint}&page=0&revision=wrong")).status(), 409);
        let index = f.json(&endpoint);
        assert_eq!(index["revision"], revision.as_str());
        assert!(index.get("pages").is_none() && index.get("retiredRevisions").is_none());
        // A same-revision replay is idempotent; a changed one conflicts.
        assert_eq!(f.send("PUT", &endpoint, &payload(0)).json::<Value>().unwrap(), json!({"complete": true}));
        let mut conflicting = payload(0);
        let n = conflicting["ranges"]["last7"]["totals"]["totalTokens"].as_i64().unwrap();
        conflicting["ranges"]["last7"]["totals"]["totalTokens"] = json!(n + 1);
        assert_eq!(f.send("PUT", &endpoint, &conflicting).status(), 409);

        let received: Vec<_> = (0..snap.pages.len())
            .map(|page| {
                let rows = f.json(&format!("{endpoint}&page={page}&revision={revision}"))["rows"].clone();
                page_rows(&rows).unwrap()
            })
            .collect();
        let ranges = index["ranges"].as_object().unwrap();
        let period = decode_fixed_range_period(ranges, &received, "last7").unwrap();
        assert_eq!(period["totalTokens"], total);
        assert_eq!(period["sessions"].as_object().unwrap().len(), 3);
        assert_eq!(period["sessions"]["claude:s0"]["title"], "");
        totals += period["totalTokens"].as_i64().unwrap();

        let stats = f.json("/api/stats");
        assert_eq!(stats["fixedRangeRevisions"][device_id], revision.as_str());
        let limited = with_header(
            &f,
            "POST",
            "/api/ingest",
            &json!({ "deviceId": device_id, "limitsOnly": true, "updatedAt": "2026-11-25T01:15:00.000Z" }),
        );
        assert_eq!(limited.json::<Value>().unwrap()["fixedRangeRevision"], revision.as_str());

        // Zero-page publication.
        let empty = encode_fixed_range_snapshot(
            &json!({ "nativeRanges": { "last7": { "totalTokens": total } },
                "nativeRangeWindows": { "last7": { "start": "2026-11-19", "end": "2026-11-25" } } }),
            1000,
            false,
        )
        .unwrap();
        let zero = json!({ "revision": "00000000-0000-0000-0000-000000000003", "observedAt": OBSERVED_AT,
            "page": 0, "ranges": empty.ranges, "totalPages": 0, "rows": [] });
        let mut bad = zero.clone();
        bad["rows"] = page_json(&snap.pages[0]);
        assert_eq!(f.send("PUT", &endpoint, &bad).status(), 400);
        assert_eq!(f.send("PUT", &endpoint, &zero).json::<Value>().unwrap(), json!({"complete": true}));
        assert_eq!(f.send("PUT", &endpoint, &zero).json::<Value>().unwrap(), json!({"complete": true}));

        // A newer usage observation hides the publication, and an older
        // one cannot bring it back.
        let mut newer = record(device_id, total);
        newer["updatedAt"] = json!("2026-11-25T02:00:00.000Z");
        assert_eq!(f.send("POST", "/api/ingest", &newer).status(), 200);
        assert_eq!(f.send("POST", "/api/ingest", &record(device_id, total)).status(), 200);
        assert_eq!(f.get(&endpoint).status(), 404);
        assert!(f.json("/api/stats")["fixedRangeRevisions"].get(device_id).is_none());
        let devices = f.json("/api/devices");
        let row = devices["devices"].as_array().unwrap().iter().find(|d| d["deviceId"] == device_id).unwrap();
        assert!(row.get("fixedRangeObservedAt").is_none());
        assert_eq!(f.send("PUT", &endpoint, &zero).status(), 409);
    }
    assert_eq!(totals, 90);
}

#[test]
fn daily_publication_serves_a_legacy_view_and_a_compact_restore() {
    let f = Fixture::new("fixture", false);
    let day_sessions = |day: &str| {
        json!({ "totalTokens": 10, "sessions": { format!("codex:{day}"): {
            "client": "codex", "sessionId": day, "totalTokens": 10, "lastUsedAt": format!("{day}T09:00:00.000Z") } } })
    };
    let mut daily = serde_json::Map::new();
    for i in 0..31 {
        let day = tm_sync::fixed_range::shift_day("2026-11-25", -i);
        daily.insert(day.clone(), day_sessions(&day));
    }
    let base = record("mac", 10);
    let first = f
        .auth(f.client.post(f.url("/api/ingest")))
        .header("x-token-monitor-upload", "1")
        .json(&base)
        .send()
        .unwrap()
        .json::<Value>()
        .unwrap();
    let baseline = first["upload"]["revision"].as_str().expect("upload baseline").to_string();
    let mut source = base.clone();
    source["dailySessionPeriods"] = Value::Object(daily);
    let snap = encode_fixed_range_snapshot(&source, 64 * 1024, false).unwrap();
    assert!(snap.ranges.contains_key("2026-11-25"));
    let endpoint = "/api/fixed-ranges?deviceId=mac";
    let revision = "00000000-0000-0000-0000-0000000000d1";
    for page in 0..snap.pages.len() {
        let mut p = json!({ "revision": revision, "observedAt": OBSERVED_AT, "page": page,
            "rows": page_json(&snap.pages[page]) });
        if page == 0 {
            p["ranges"] = Value::Object(snap.ranges.clone());
            p["totalPages"] = json!(snap.pages.len());
        }
        assert_eq!(f.send("PUT", endpoint, &p).status(), 200);
    }
    let legacy = f.json(endpoint);
    let names: Vec<&String> = legacy["ranges"].as_object().unwrap().keys().collect();
    assert!(names.iter().all(|n| ["yesterday", "week", "last7", "last30"].contains(&n.as_str())), "{names:?}");
    let raw = f.json(&format!("{endpoint}&daily=1"));
    assert!(raw["ranges"].as_object().unwrap().contains_key("2026-11-25"));

    let day = f.hub().read_fixed_range("mac", "last7", "2026-11-19", "2026-11-25", revision).expect("seven days");
    assert_eq!(day["totalTokens"], 70);

    // A History-only restore (a delta against the last full upload) needs
    // the matching daily publication.
    let history = json!({ "op": "add", "path": "/history", "value": { "daily": [] } });
    let compact = json!({ "deviceId": "mac", "baseRevision": baseline, "patch": [history] });
    let restored = f.send("POST", "/api/ingest/compact", &compact);
    assert_eq!(restored.status(), 200, "{:?}", restored.text());
    let moved = json!({ "op": "replace", "path": "/updatedAt", "value": "2026-11-25T03:00:00.000Z" });
    let compact = json!({ "deviceId": "mac", "baseRevision": baseline, "patch": [history, moved] });
    let refused = f.send("POST", "/api/ingest/compact", &compact);
    assert_eq!(refused.status(), 409);
    assert_eq!(refused.json::<Value>().unwrap()["error"], "fixed_range_revision_mismatch");
}

#[test]
fn deleting_a_device_drops_its_publication() {
    let f = Fixture::new("fixture", false);
    assert_eq!(f.send("POST", "/api/ingest", &record("mac", 30)).status(), 200);
    let snap = encode_fixed_range_snapshot(&range_record("mac", 30), 64 * 1024, false).unwrap();
    let put = json!({ "revision": "00000000-0000-0000-0000-000000000001", "observedAt": OBSERVED_AT, "page": 0,
        "rows": page_json(&snap.pages[0]), "ranges": snap.ranges, "totalPages": snap.pages.len() });
    assert_eq!(f.send("PUT", "/api/fixed-ranges?deviceId=mac", &put).json::<Value>().unwrap()["complete"], true);
    assert_eq!(f.get("/api/fixed-ranges?deviceId=mac").status(), 200);
    assert_eq!(f.auth(f.client.delete(f.url("/api/devices/mac"))).send().unwrap().status(), 200);
    assert_eq!(f.get("/api/fixed-ranges?deviceId=mac").status(), 404);
    assert_eq!(f.get("/api/fixed-ranges").status(), 400);
}
