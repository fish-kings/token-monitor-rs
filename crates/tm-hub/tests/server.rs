//! Ports of upstream `tests/hub/server.test.js` against a loopback Hub.

mod common;

use std::sync::{Arc, Mutex};

use common::{Fixture, config, temp_dir, utc_today_at};
use serde_json::{Value, json};
use tm_hub::{Hub, HubConfig, HubError};

const ICON: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAEAAAABACAYAAACqaXHeAAAAJ0lEQVR4nO3BAQ0AAADCoPdPbQ43oAAAAAAAAAAAAAAAAAAAAIB3A0BAAAGP8slRAAAAAElFTkSuQmCC";

fn open(secret: &str) -> (Hub, std::path::PathBuf) {
    let dir = temp_dir();
    (Hub::open(config(&dir, secret, false)).unwrap(), dir)
}

#[test]
fn a_hub_without_a_secret_binds_to_localhost_only() {
    let dir = temp_dir();
    let handle = Hub::start(HubConfig { host: "0.0.0.0".into(), ..config(&dir, "", false) }).unwrap();
    assert_eq!(handle.local_addr().ip().to_string(), "127.0.0.1");
    handle.stop().unwrap();
}

#[test]
fn an_https_address_keeps_the_listener_on_loopback_and_is_advertised() {
    let dir = temp_dir();
    let handle = Hub::start(HubConfig {
        host: "0.0.0.0".into(),
        https_url: "https://hub.example.com/".into(),
        ..config(&dir, "s", false)
    })
    .unwrap();
    assert!(handle.local_addr().ip().is_loopback());
    assert_eq!(handle.advertised_url(), "https://hub.example.com:443");
    handle.stop().unwrap();
    assert!(Hub::start(HubConfig { https_url: "http://hub.example.com".into(), ..config(&dir, "s", false) }).is_err());
}

#[test]
fn a_configured_secret_is_accepted_from_headers_not_the_query_string() {
    let f = Fixture::new("shh", false);
    let base = f.url("/api/stats");
    let status = |url: &str, headers: &[(&str, &str)]| {
        let mut r = f.client.get(url);
        for (k, v) in headers {
            r = r.header(*k, *v);
        }
        r.send().unwrap().status().as_u16()
    };
    let query = format!("{base}?secret=shh");
    assert_eq!(status(&query, &[]), 401);
    assert_eq!(status(&base, &[]), 401);
    assert_eq!(status(&base, &[("authorization", "Bearer shh")]), 200);
    assert_eq!(status(&base, &[("authorization", "bearer shh")]), 200);
    assert_eq!(status(&base, &[("authorization", "Bearer  shh  ")]), 200);
    assert_eq!(status(&base, &[("x-token-monitor-secret", "shh")]), 200);
    assert_eq!(status(&base, &[("X-Token-Monitor-Secret", "  shh  ")]), 200);
    assert_eq!(status(&base, &[("authorization", "Bearer nope")]), 401);
    assert_eq!(status(&base, &[("authorization", "Bearer sh")]), 401);
    assert_eq!(status(&query, &[("authorization", "Bearer nope")]), 401);
}

#[test]
fn ingest_devices_and_history_share_the_same_header_gate() {
    let f = Fixture::new("shh", false);
    let body = json!({"deviceId": "dev-a", "today": {"totalTokens": 3}});
    let post = |url: String, header: Option<(&str, &str)>| {
        let mut r = f.client.post(url).json(&body);
        if let Some((k, v)) = header {
            r = r.header(k, v);
        }
        r.send().unwrap()
    };
    assert_eq!(f.client.get(f.url("/api/health")).send().unwrap().status(), 200);
    assert_eq!(post(f.url("/api/ingest"), None).status(), 401);
    assert_eq!(post(f.url("/api/ingest?secret=shh"), None).status(), 401);
    assert_eq!(post(f.url("/api/ingest"), Some(("authorization", "Bearer nope"))).status(), 401);
    let accepted = post(f.url("/api/ingest"), Some(("authorization", "Bearer shh")));
    assert_eq!(accepted.status(), 200);
    assert_eq!(accepted.json::<Value>().unwrap()["deviceId"], "dev-a");
    assert_eq!(post(f.url("/api/ingest"), Some(("x-token-monitor-secret", "shh"))).status(), 200);
    for path in ["/api/devices", "/api/history", "/api/subscriptions", "/api/stats", "/api/sync/content"] {
        assert_eq!(f.client.get(f.url(path)).send().unwrap().status(), 401, "{path}");
        assert_eq!(f.get(path).status(), 200, "{path}");
    }
    assert_eq!(f.json("/api/devices")["devices"][0]["deviceId"], "dev-a");
}

#[test]
fn health_exposes_the_node_hub_build_identity_and_deployment_without_authentication() {
    let f = Fixture::new("shh", false);
    let health: Value = f.client.get(f.url("/api/health")).send().unwrap().json().unwrap();
    assert_eq!(health["ok"], true);
    assert_eq!(health["role"], "hub");
    assert_eq!(health["runtime"], "node-hub");
    assert_eq!(health["deployment"], "app");
    assert_eq!(health["version"], 1);
    assert_eq!(health["secretRequired"], true);
    assert_eq!(health["deviceCount"], 0);
    assert_eq!(health["hubBuild"]["runtime"], "node-hub");
    for key in ["coreBuildId", "runtimeBuildId"] {
        let id = health["hubBuild"][key].as_str().unwrap();
        assert!(id.starts_with("sha256:") && id.len() == 71, "{id}");
    }
}

#[test]
fn ingest_inserts_a_device_visible_in_stats_and_requires_a_device_id() {
    let (hub, _dir) = open("");
    let record = hub.ingest(&json!({"deviceId": "dev-a", "today": {"totalTokens": 5, "costUsd": 0.1}})).unwrap();
    assert_eq!(record["deviceId"], "dev-a");
    assert_eq!(hub.get_stats()["devices"].as_array().unwrap().len(), 1);
    assert!(matches!(hub.ingest(&json!({"today": {"totalTokens": 1}})), Err(HubError::DeviceIdRequired)));
}

#[test]
fn ingest_never_persists_conversation_text_from_an_untrusted_sender() {
    let f = Fixture::new("", false);
    f.hub()
        .ingest(&json!({"deviceId": "dev-private", "today": {"totalTokens": 5, "sessions": {"codex:review": {
            "client": "codex", "sessionId": "review", "totalTokens": 5,
            "title": "Private title", "preview": "Private preview", "first_user_message": "Private prompt",
            "sessionKind": "background-review"
        }}}}))
        .unwrap();
    let session = &f.hub().get_devices()["devices"][0]["periods"]["today"]["sessions"]["codex:review"];
    assert_eq!(session["sessionKind"], "background-review");
    assert_eq!(session["title"], "");
    let disk = f.disk_text();
    assert!(!disk.contains("Private title") && !disk.contains("Private preview") && !disk.contains("Private prompt"));
}

#[test]
fn stats_expose_the_effective_staleness_threshold() {
    let dir = temp_dir();
    let hub = Hub::open(HubConfig { stale_after_ms: 123_456, ..config(&dir, "", false) }).unwrap();
    assert_eq!(hub.get_stats()["staleAfterMs"], 123_456);
}

#[test]
fn hub_keeps_same_email_codex_workspaces_distinct_across_devices() {
    let dir = temp_dir();
    let hub = Hub::open(HubConfig { stale_after_ms: 0, ..config(&dir, "", false) }).unwrap();
    let personal = format!("sha256:{}", "a".repeat(64));
    let team = format!("sha256:{}", "b".repeat(64));
    let provider = |key: &str, remaining: i64, at: &str| {
        json!({"provider": "codex", "accountKey": key, "accountEmail": "member@example.com", "status": "ok", "source": "rpc",
            "sourceDetail": "managed", "updatedAt": at, "windows": [{"kind": "weekly", "usedPercent": 100 - remaining, "remainingPercent": remaining}]})
    };
    hub.ingest(&json!({"deviceId": "macbook", "limits": {"updatedAt": "2026-07-24T10:01:00.000Z", "providers": [
        provider(&personal, 18, "2026-07-24T10:00:00.000Z"), provider(&team, 72, "2026-07-24T10:01:00.000Z")]}}))
        .unwrap();
    hub.ingest(&json!({"deviceId": "desktop", "limits": {"updatedAt": "2026-07-24T10:05:00.000Z", "providers": [
        provider(&personal, 48, "2026-07-24T10:04:00.000Z"), provider(&team, 82, "2026-07-24T10:05:00.000Z")]}}))
        .unwrap();
    let stats = hub.get_stats();
    let rows: Vec<&Value> =
        stats["limits"]["providers"].as_array().unwrap().iter().filter(|r| r["provider"] == "codex").collect();
    assert_eq!(rows.len(), 2);
    let find =
        |key: &str| rows.iter().find(|r| r["accountKey"] == key).unwrap()["windows"][0]["remainingPercent"].clone();
    assert_eq!(find(&personal), 48);
    assert_eq!(find(&team), 82);
    assert!(rows.iter().all(|r| r["sourceDeviceId"] == "desktop"));
}

#[test]
fn on_stats_fires_on_ingest_and_delete_and_unsubscribe_stops_it() {
    let (hub, _dir) = open("");
    let seen = Arc::new(Mutex::new(Vec::<(String, usize)>::new()));
    let s = seen.clone();
    let id = hub.on_stats(move |stats, reason, _| {
        s.lock().unwrap().push((reason.into(), stats["devices"].as_array().unwrap().len()))
    });
    hub.ingest(&json!({"deviceId": "dev-a", "today": {"totalTokens": 5}})).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![("ingest".to_string(), 1)]);
    hub.delete_device("dev-a").unwrap();
    assert_eq!(seen.lock().unwrap().last().unwrap(), &("delete".to_string(), 0));
    hub.off_stats(id);
    hub.ingest(&json!({"deviceId": "dev-b", "today": {"totalTokens": 1}})).unwrap();
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_subscription_write_is_announced_on_the_stats_stream_carrying_the_new_version() {
    let (hub, _dir) = open("");
    let record = json!({"id": "sub_1", "provider": "codex", "planName": "Plus", "amountMinor": 9000, "currency": "HKD", "startDate": "2026-05-31"});
    assert_eq!(hub.get_stats()["subscriptionsUpdatedAt"], "");
    let seen = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let s = seen.clone();
    hub.on_stats(move |stats, reason, _| {
        s.lock().unwrap().push((reason.into(), stats["subscriptionsUpdatedAt"].clone()))
    });
    let written = hub.set_subscriptions(Some(&json!([record])), Some(&json!(""))).unwrap();
    assert_eq!(*seen.lock().unwrap(), vec![("subscriptions".to_string(), written["updatedAt"].clone())]);
    assert_eq!(hub.get_stats()["subscriptionsUpdatedAt"], written["updatedAt"]);
    assert!(hub.get_stats().get("subscriptions").is_none());
    assert!(hub.set_subscriptions(Some(&json!([])), Some(&json!("not-the-version"))).is_err());
    assert_eq!(seen.lock().unwrap().len(), 1);
}

#[test]
fn oversized_ingest_returns_413_without_storing_the_device() {
    let f = Fixture::new("", false);
    let padding = "🚀".repeat((2 * 1024 * 1024 + 1) / 4 + 1);
    let response =
        f.client.post(f.url("/api/ingest")).json(&json!({"deviceId": "oversized", "padding": padding})).send().unwrap();
    assert_eq!(response.status(), 413);
    assert_eq!(response.headers()["connection"], "close");
    assert_eq!(
        response.json::<Value>().unwrap(),
        json!({"error": "payload_too_large", "message": "Request body too large"})
    );
    assert_eq!(f.hub().device_count(), 0);
}

#[test]
fn ingest_accepts_payloads_above_the_legacy_256_kib_limit() {
    let f = Fixture::new("", false);
    let response = f
        .client
        .post(f.url("/api/ingest"))
        .json(&json!({"deviceId": "larger", "padding": "x".repeat(300 * 1024)}))
        .send()
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(f.hub().device_count(), 1);
}

#[test]
fn the_hub_stores_one_shared_subscription_list() {
    let f = Fixture::new("shh", false);
    let put = |body: Value| f.send("PUT", "/api/v2/subscriptions", &body);
    let empty = f.json("/api/subscriptions");
    assert_eq!(empty["subscriptions"], json!([]));
    assert_eq!(empty["updatedAt"], "");
    assert_eq!(empty["version"], 2);
    let record = json!({"id": "sub_1", "provider": "codex", "planName": "Plus", "amountMinor": 9000, "currency": "HKD", "startDate": "2026-05-31"});
    let written: Value = put(json!({"subscriptions": [record], "baseUpdatedAt": ""})).json().unwrap();
    assert_eq!(written["ok"], true);
    assert_eq!(written["subscriptions"][0]["id"], "sub_1");
    assert_ne!(written["updatedAt"], "");
    assert_eq!(f.json("/api/subscriptions")["subscriptions"], written["subscriptions"]);
    let stale = put(json!({"subscriptions": [], "baseUpdatedAt": ""}));
    assert_eq!(stale.status(), 409);
    let conflict: Value = stale.json().unwrap();
    assert_eq!(conflict["error"], "stale_write");
    assert_eq!(conflict["subscriptions"].as_array().unwrap().len(), 1);
    let cleared: Value = put(json!({"subscriptions": [], "baseUpdatedAt": written["updatedAt"]})).json().unwrap();
    assert_eq!(cleared["subscriptions"], json!([]));
    let junk: Value =
        put(json!({"subscriptions": [{"provider": ""}, "nope", record], "baseUpdatedAt": cleared["updatedAt"]}))
            .json()
            .unwrap();
    assert_eq!(junk["subscriptions"].as_array().unwrap().len(), 1);
}

#[test]
fn the_shared_subscription_list_survives_a_restart_and_needs_the_secret() {
    let mut f = Fixture::new("shh", false);
    let record = json!({"id": "sub_1", "provider": "claude", "planName": "Pro", "amountMinor": 14600, "currency": "HKD", "startDate": "2026-07-19"});
    f.hub().set_subscriptions(Some(&json!([record])), Some(&json!(""))).unwrap();
    f.restart(false);
    assert_eq!(f.hub().get_subscriptions()["subscriptions"][0]["id"], "sub_1");
    assert_eq!(f.client.get(f.url("/api/subscriptions")).send().unwrap().status(), 401);
    let stats = f.json("/api/stats");
    assert_eq!(stats["subscriptionsUpdatedAt"], f.hub().get_subscriptions()["updatedAt"]);
    let text = stats.to_string();
    assert!(
        stats.get("subscriptions").is_none()
            && !text.contains("amountMinor")
            && !text.contains("planName")
            && !text.contains("sub_1")
    );
}

#[test]
fn custom_icons_store_and_reset_through_the_version_2_endpoint() {
    let f = Fixture::new("shh", false);
    let record = json!({"id": "sub_1", "provider": "custom", "customName": "Mosaic", "customAccountName": "Personal",
        "customColor": "#36c7ab", "customIcon": ICON, "customIconMonochrome": true, "amountMinor": 9000, "currency": "HKD", "startDate": "2026-05-31"});
    let unbound = json!({"id": "sub_2", "provider": "codex", "bindingMode": "none", "customAccountName": "Work",
        "amountMinor": 2000, "currency": "USD", "startDate": "2026-05-31"});
    let response =
        f.send("PUT", "/api/v2/subscriptions", &json!({"subscriptions": [record, unbound], "baseUpdatedAt": ""}));
    assert_eq!(response.status(), 200);
    let written: Value = response.json().unwrap();
    assert_eq!(written["version"], 2);
    let read = f.json("/api/subscriptions");
    assert_eq!(read["subscriptions"][0]["customIcon"], ICON);
    assert_eq!(read["subscriptions"][0]["customColor"], "#36c7ab");
    assert_eq!(read["subscriptions"][0]["customAccountName"], "Personal");
    assert_eq!(read["subscriptions"][1]["customAccountName"], "Work");
    assert_eq!(read["subscriptions"][1]["bindingMode"], "none");
    assert_eq!(read["subscriptions"][0]["customIconMonochrome"], true);
    let mut reset_record = record.clone();
    reset_record["customIcon"] = json!("");
    let reset_body = json!({"subscriptions": [reset_record], "baseUpdatedAt": written["updatedAt"]});
    let outdated = f.send("PUT", "/api/subscriptions", &reset_body);
    assert_eq!(outdated.status(), 426);
    assert_eq!(outdated.json::<Value>().unwrap()["error"], "client_outdated");
    assert_eq!(f.json("/api/subscriptions")["subscriptions"][0]["customIcon"], ICON);
    let reset: Value = f.send("PUT", "/api/v2/subscriptions", &reset_body).json().unwrap();
    assert!(reset["subscriptions"][0].get("customIcon").is_none());
    assert!(reset["subscriptions"][0].get("customIconMonochrome").is_none());
}

#[test]
fn a_malformed_subscription_write_is_refused_instead_of_emptying_the_ledger() {
    let f = Fixture::new("shh", false);
    let record = json!({"id": "sub_1", "provider": "codex", "planName": "Plus", "amountMinor": 9000, "currency": "HKD", "startDate": "2026-05-31"});
    let written: Value = f
        .send("PUT", "/api/v2/subscriptions", &json!({"subscriptions": [record], "baseUpdatedAt": ""}))
        .json()
        .unwrap();
    for bad in [Value::Null, json!("oops"), json!(42), json!({"0": record})] {
        let response = f.send(
            "PUT",
            "/api/v2/subscriptions",
            &json!({"subscriptions": bad, "baseUpdatedAt": written["updatedAt"]}),
        );
        assert_eq!(response.status(), 400, "{bad}");
    }
    let missing = f.send("PUT", "/api/v2/subscriptions", &json!({"baseUpdatedAt": written["updatedAt"]}));
    assert_eq!(missing.status(), 400);
    assert_eq!(f.hub().get_subscriptions()["subscriptions"].as_array().unwrap().len(), 1);
    let cleared: Value = f
        .send("PUT", "/api/v2/subscriptions", &json!({"subscriptions": [], "baseUpdatedAt": written["updatedAt"]}))
        .json()
        .unwrap();
    assert_eq!(cleared["subscriptions"], json!([]));
}

#[test]
fn the_hub_advertises_put_for_browser_preflight() {
    let f = Fixture::new("shh", false);
    let preflight = f.client.request(reqwest::Method::OPTIONS, f.url("/api/subscriptions")).send().unwrap();
    assert_eq!(preflight.status(), 204);
    assert!(preflight.headers()["access-control-allow-methods"].to_str().unwrap().split(',').any(|m| m == "PUT"));
}

#[test]
fn back_to_back_writes_each_get_their_own_concurrency_token() {
    let (hub, _dir) = open("shh");
    let record = |id: &str| json!({"id": id, "provider": "codex", "startDate": "2026-05-31"});
    let first = hub.set_subscriptions(Some(&json!([record("a")])), Some(&json!(""))).unwrap();
    let second = hub.set_subscriptions(Some(&json!([record("a"), record("b")])), Some(&first["updatedAt"])).unwrap();
    assert!(second["updatedAt"].as_str().unwrap() > first["updatedAt"].as_str().unwrap());
    assert!(matches!(hub.set_subscriptions(Some(&json!([])), Some(&first["updatedAt"])), Err(HubError::Stale(_))));
}

#[test]
fn a_currency_without_a_rate_is_refused_not_rewritten() {
    let f = Fixture::new("shh", false);
    let refused = f.send(
        "PUT",
        "/api/v2/subscriptions",
        &json!({"subscriptions": [{"id": "a", "provider": "codex", "startDate": "2026-05-31", "amountMinor": 10000, "currency": "ZAR"}], "baseUpdatedAt": ""}),
    );
    assert_eq!(refused.status(), 400);
    assert!(refused.json::<Value>().unwrap()["message"].as_str().unwrap().contains("ZAR"));
    assert_eq!(f.hub().get_subscriptions()["subscriptions"], json!([]));
    for code in
        ["USD", "AUD", "BRL", "CAD", "CHF", "CNY", "EUR", "GBP", "HKD", "INR", "JPY", "KRW", "SGD", "TRY", "TWD"]
    {
        let base = f.hub().get_subscriptions()["updatedAt"].clone();
        let ok = f.send(
            "PUT",
            "/api/v2/subscriptions",
            &json!({"subscriptions": [{"id": "a", "provider": "codex", "startDate": "2026-05-31", "currency": code, "amountMinor": 49999}], "baseUpdatedAt": base}),
        );
        assert_eq!(ok.status(), 200, "{code}");
        let stored: Value = ok.json().unwrap();
        assert_eq!(stored["subscriptions"][0]["currency"], code);
        assert_eq!(stored["subscriptions"][0]["amountMinor"], 49999);
    }
}

#[test]
fn official_senders_can_request_a_minimal_ack_while_legacy_responses_stay_intact() {
    let f = Fixture::new("shh", false);
    let at = utc_today_at("10:00:00.000");
    let sessions: serde_json::Map<String, Value> = (0..80)
        .map(|i| {
            (
                format!("session-{i}"),
                json!({"totalTokens": i + 1, "costUsd": 0.01, "model": "gpt-test", "lastUsedAt": at}),
            )
        })
        .collect();
    let payload = json!({"deviceId": "dev-a", "updatedAt": at, "today": {"totalTokens": 3240, "sessions": sessions}});
    let minimal = f
        .auth(f.client.post(f.url("/api/ingest")))
        .header("x-token-monitor-response", "minimal")
        .json(&payload)
        .send()
        .unwrap();
    assert_eq!(minimal.json::<Value>().unwrap(), json!({"ok": true, "deviceId": "dev-a"}));
    let raw = reqwest::blocking::Client::builder().no_proxy().no_gzip().build().unwrap();
    let legacy =
        f.auth(raw.post(f.url("/api/ingest"))).header("accept-encoding", "gzip").json(&payload).send().unwrap();
    assert_eq!(legacy.headers()["content-encoding"], "gzip");
    let legacy = f.auth(f.client.post(f.url("/api/ingest"))).json(&payload).send().unwrap();
    let body: Value = legacy.json().unwrap();
    assert_eq!(body["ok"], true);
    assert_eq!(body["stats"]["devices"][0]["deviceId"], "dev-a");
}

#[test]
fn unknown_routes_are_404_after_authentication() {
    let f = Fixture::new("shh", false);
    assert_eq!(f.client.get(f.url("/api/public/stats")).send().unwrap().status(), 401);
    assert_eq!(f.get("/api/public/stats").status(), 404);
    assert_eq!(f.get("/api/fixed-ranges?deviceId=a").status(), 404);
    assert_eq!(f.send("PUT", "/api/sync/settings/credentials", &json!({"baseRevision": 0, "value": {}})).status(), 404);
}

#[test]
fn device_deletion_removes_the_record_and_answers_with_its_id() {
    let f = Fixture::new("shh", false);
    f.send("POST", "/api/ingest", &json!({"deviceId": "a b", "today": {"totalTokens": 1}}));
    let deleted: Value = f.auth(f.client.delete(f.url("/api/devices/a%20b"))).send().unwrap().json().unwrap();
    assert_eq!(deleted, json!({"ok": true, "deviceId": "a b"}));
    assert_eq!(f.json("/api/devices")["devices"], json!([]));
}

#[test]
fn stale_devices_stay_in_stats_and_expired_days_drop_out() {
    let (hub, _dir) = open("");
    hub.ingest(&json!({"deviceId": "old", "updatedAt": "2020-01-01T00:00:00.000Z", "today": {"totalTokens": 3}, "allTime": {"totalTokens": 3}})).unwrap();
    let stats = hub.get_stats();
    // receivedAt is stamped on arrival, so the device is fresh but its day expired.
    assert_eq!(stats["devices"][0]["stale"], false);
    assert_eq!(stats["periods"]["today"]["totalTokens"], 0);
    assert_eq!(stats["periods"]["allTime"]["totalTokens"], 3);
    let tight = Hub::open(HubConfig { stale_after_ms: 1, ..config(&temp_dir(), "", false) }).unwrap();
    tight.ingest(&json!({"deviceId": "x", "today": {"totalTokens": 1}})).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(tight.get_stats()["devices"][0]["stale"], true);
}

#[test]
fn limits_only_updates_keep_usage_and_history_omission_preserves_history() {
    let (hub, _dir) = open("");
    let history = json!({"daily": [{"date": "2026-05-01", "tokens": 9}], "monthly": [{"month": "2026-05", "tokens": 9}], "summary": {"activeDays": 1}});
    hub.ingest(&json!({"deviceId": "a", "updatedAt": "2026-05-18T00:00:00.000Z", "today": {"totalTokens": 9}, "history": history})).unwrap();
    hub.ingest(&json!({"deviceId": "a", "limitsOnly": true, "updatedAt": "2026-05-18T01:00:00.000Z", "limits": {"providers": []}})).unwrap();
    let device = hub.get_devices()["devices"][0].clone();
    assert_eq!(device["updatedAt"], "2026-05-18T00:00:00.000Z");
    assert_eq!(device["periods"]["today"]["totalTokens"], 9);
    assert_eq!(device["history"]["daily"][0]["tokens"], 9);
    assert_eq!(hub.get_history()["monthly"][0]["tokens"], 9);
    hub.ingest(&json!({"deviceId": "a", "today": {"totalTokens": 1}, "history": null})).unwrap();
    assert_eq!(hub.get_devices()["devices"][0]["history"], Value::Null);
}

#[test]
fn all_time_project_pages_publish_and_read_back() {
    let f = Fixture::new("shh", false);
    let rows = json!([["alpha", {"label": "Alpha", "tokens": 3}], ["beta", {"label": "Beta", "tokens": 4}]]);
    let revision = {
        use std::fmt::Write as _;
        let digest = <sha2::Sha256 as sha2::Digest>::digest(rows.to_string().as_bytes());
        digest.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
    };
    let ack: Value = f
        .send("POST", "/api/ingest", &json!({"deviceId": "d", "allTimeProjectsOmitted": true, "allTimeProjectsRevision": revision, "allTime": {"totalTokens": 7}}))
        .json()
        .unwrap();
    assert_eq!(ack["allTimeProjectPages"], 1);
    assert_eq!(ack["allTimeProjectsRevision"], Value::Null);
    assert_eq!(f.get("/api/all-time-projects?deviceId=d").status(), 404);
    let bad = f.send(
        "PUT",
        "/api/all-time-projects?deviceId=d",
        &json!({"revision": "0".repeat(64), "page": 0, "pageCount": 1, "rows": rows}),
    );
    assert_eq!(bad.status(), 409);
    let put = f.send(
        "PUT",
        "/api/all-time-projects?deviceId=d",
        &json!({"revision": revision, "page": 0, "pageCount": 1, "rows": rows}),
    );
    assert_eq!(put.status(), 200);
    assert_eq!(put.json::<Value>().unwrap(), json!({"complete": true}));
    assert_eq!(f.json("/api/all-time-projects?deviceId=d"), json!({"revision": revision, "pageCount": 1}));
    assert_eq!(f.json(&format!("/api/all-time-projects?deviceId=d&revision={revision}&page=0"))["rows"], rows);
    assert_eq!(f.get("/api/all-time-projects?deviceId=d&revision=x&page=0").status(), 409);
    assert_eq!(f.json("/api/stats")["allTimeProjectRevisions"]["d"], revision);
    assert_eq!(f.get("/api/all-time-projects").status(), 400);
}
