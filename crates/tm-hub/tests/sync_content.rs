//! Ports of upstream `tests/hub/syncContent.test.js` (Node runtime).

mod common;

use common::Fixture;
use serde_json::{Value, json};

fn titled(generation: Option<Value>, title: &str) -> Value {
    let session = json!({"client": "codex", "sessionId": "a", "totalTokens": 4, "title": title,
        "preview": "secret preview", "firstUserMessage": "secret message", "sessionTitle": "secret legacy", "name": "secret name"});
    let mut payload = json!({"deviceId": "a", "today": {"totalTokens": 4, "sessions": {"codex:a": session}},
        "month": {"totalTokens": 4, "sessions": {"codex:a": session}}});
    if let Some(g) = generation {
        payload["sessionTitleSyncGeneration"] = g;
    }
    payload
}

fn payload(generation: i64) -> Value {
    titled(Some(json!(generation)), " private\n title ")
}

fn title(f: &Fixture) -> Value {
    f.device()["periods"]["today"]["sessions"]["codex:a"]["title"].clone()
}

const SECRETS: [&str; 5] = ["private title", "secret preview", "secret message", "secret legacy", "secret name"];

#[test]
fn capability_settings_and_policy_share_authentication_and_default_off() {
    let f = Fixture::new("secret", false);
    assert_eq!(
        f.json("/api/sync/content"),
        json!({"ok": true, "version": 1, "sessionTitles": {"enabled": false, "scopedCleanup": true}, "sharedSettings": true})
    );
    for (path, method, body) in [
        ("/api/sync/content", "GET", Value::Null),
        ("/api/sync/settings/modelAliases", "GET", Value::Null),
        ("/api/sync/settings/customPricing", "PUT", json!({"baseRevision": 0, "value": []})),
        ("/api/sync/titles/a", "PUT", json!({"enabled": false})),
    ] {
        let r = f.client.request(method.parse().unwrap(), f.url(path)).json(&body).send().unwrap();
        assert_eq!(r.status(), 401, "{path}");
    }
    let forbidden = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true}));
    assert_eq!(forbidden.status(), 403);
    assert_eq!(forbidden.json::<Value>().unwrap()["error"], "forbidden");
    f.send("POST", "/api/ingest", &titled(Some(json!(1)), " private\n title "));
    let device = f.device().to_string();
    assert!(SECRETS.iter().all(|s| !device.contains(s)));
    for kind in ["modelAliases", "customPricing"] {
        assert_eq!(
            f.json(&format!("/api/sync/settings/{kind}")),
            json!({"ok": true, "version": 1, "revision": 0, "updatedAt": "", "value": null})
        );
    }
    assert_eq!(
        f.json("/api/stats")["syncSettingsRevisions"],
        json!({"modelAliases": 0, "customPricing": 0, "limitAccountPresentation": 0})
    );
}

#[test]
fn server_device_and_exact_integer_generation_are_independent_requirements() {
    let f = Fixture::new("secret", true);
    f.send("POST", "/api/ingest", &payload(1));
    assert_eq!(title(&f), "");
    let enabled: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    assert_eq!(enabled, json!({"ok": true, "enabled": true, "generation": 1}));
    assert_eq!(f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json::<Value>().unwrap(), enabled);
    f.send("POST", "/api/ingest", &payload(1));
    let record = f.device();
    assert_eq!(record["periods"]["today"]["sessions"]["codex:a"]["title"], "private title");
    assert!(record.get("sessionTitleSyncGeneration").is_none());
    let text = record.to_string();
    assert!(SECRETS[1..].iter().all(|s| !text.contains(s)));
    for invalid in [None, Some(json!("1")), Some(json!(0.5)), Some(json!(2))] {
        f.send("POST", "/api/ingest", &titled(invalid.clone(), " private\n title "));
        assert_eq!(title(&f), "", "{invalid:?}");
    }
    f.send("POST", "/api/ingest", &payload(1));
    let mut missing = payload(1);
    missing["today"]["sessions"]["codex:a"].as_object_mut().unwrap().remove("title");
    missing["month"]["sessions"]["codex:a"].as_object_mut().unwrap().remove("title");
    f.send("POST", "/api/ingest", &missing);
    assert_eq!(title(&f), "");
    f.send("POST", "/api/ingest", &payload(1));
    f.send("POST", "/api/ingest", &json!({"deviceId": "a", "limitsOnly": true, "limits": {"providers": []}}));
    assert_eq!(title(&f), "", "limits-only uploads must also revoke old titles");
    f.send("POST", "/api/ingest", &payload(1));
    let mut limits_only = titled(Some(json!(1)), "current limits title");
    limits_only["limitsOnly"] = json!(true);
    f.send("POST", "/api/ingest", &limits_only);
    assert_eq!(title(&f), "current limits title");
    f.send("POST", "/api/ingest", &payload(1));
    f.send("POST", "/api/ingest", &json!({"deviceId": "a", "limitsOnly": true, "sessionTitleSyncGeneration": 1, "sessionDetailsOmitted": {"today": 1}}));
    let omitted = f.device();
    assert_eq!(omitted["periods"]["today"]["sessions"]["codex:a"]["totalTokens"], 4);
    assert_eq!(omitted["periods"]["today"]["sessions"]["codex:a"]["title"], "");
    f.send("POST", "/api/ingest", &payload(1));
    for malformed in [
        json!({}),
        json!({"enabled": "false"}),
        json!({"enabled": null}),
        json!({"enabled": false, "settings": {}}),
        Value::Null,
        json!([]),
    ] {
        assert_eq!(f.send("PUT", "/api/sync/titles/a", &malformed).status(), 400, "{malformed}");
    }
    assert_eq!(title(&f), "private title", "bad policy bodies must not clear");
}

#[test]
fn disabling_restart_and_deletion_permanently_revoke_old_generations() {
    let mut f = Fixture::new("secret", true);
    let generation = |v: &Value| v["generation"].as_i64().unwrap();
    let first: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    f.send("POST", "/api/ingest", &payload(generation(&first)));
    let disabled: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": false})).json().unwrap();
    assert!(generation(&disabled) > generation(&first));
    assert!(!f.device().to_string().contains("private title"));
    let again: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": false})).json().unwrap();
    assert!(generation(&again) > generation(&disabled));
    let second: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    assert!(generation(&second) > generation(&again));
    f.send("POST", "/api/ingest", &payload(generation(&first)));
    assert_eq!(title(&f), "");
    f.send("POST", "/api/ingest", &payload(generation(&second)));
    assert_eq!(title(&f), "private title");
    f.restart(false);
    assert!(!f.device().to_string().contains("private title"));
    f.restart(true);
    f.send("POST", "/api/ingest", &payload(generation(&second)));
    assert_eq!(title(&f), "", "server-off restart revoked the enabled generation");
    let third: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    assert!(generation(&third) > generation(&second));
    f.send("POST", "/api/ingest", &payload(generation(&third)));
    f.auth(f.client.delete(f.url("/api/devices/a"))).send().unwrap();
    f.send("POST", "/api/ingest", &payload(generation(&third)));
    assert_eq!(title(&f), "");
    let fourth: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    assert!(generation(&fourth) > generation(&third));
    f.send("POST", "/api/ingest", &payload(generation(&fourth)));
    assert_eq!(title(&f), "private title");
}

#[test]
fn scoped_cleanup_cannot_purge_titles_from_a_newer_admission() {
    let f = Fixture::new("secret", true);
    let owner_a = "123e4567-e89b-42d3-a456-426614174000";
    let owner_b = "123e4567-e89b-42d3-a456-426614174001";
    let a: Value =
        f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true, "owner": owner_a, "claim": true})).json().unwrap();
    let b: Value =
        f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true, "owner": owner_b, "claim": true})).json().unwrap();
    assert!(b["generation"].as_i64() > a["generation"].as_i64());
    f.send("POST", "/api/ingest", &payload(b["generation"].as_i64().unwrap()));
    let stale: Value =
        f.send("PUT", "/api/sync/titles/a", &json!({"enabled": false, "owner": owner_a})).json().unwrap();
    assert_eq!(stale["enabled"], true);
    assert_eq!(stale["generation"], b["generation"]);
    assert_eq!(title(&f), "private title");
    let renew = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true, "owner": owner_a}));
    assert_eq!(renew.status(), 403);
    assert_eq!(renew.json::<Value>().unwrap()["error"], "title_owner_changed");
    f.send("PUT", "/api/sync/titles/a", &json!({"enabled": false, "owner": owner_b}));
    assert_eq!(title(&f), "");
}

#[test]
fn group_cas_conflicts_malformed_bodies_and_restart_persistence() {
    let mut f = Fixture::new("secret", false);
    let aliases = "/api/sync/settings/modelAliases";
    let prices = "/api/sync/settings/customPricing";
    let first = f.send(
        "PUT",
        aliases,
        &json!({"baseRevision": 0, "value": {"modelAliases": {"a": "bee"}, "modelAliasGrouping": "prefix"}}),
    );
    assert_eq!(first.status(), 200);
    let conflict =
        f.send("PUT", aliases, &json!({"baseRevision": 0, "value": {"modelAliases": {}, "modelAliasGrouping": "off"}}));
    assert_eq!(conflict.status(), 409);
    let current = f.json(aliases);
    assert_eq!(current["revision"], 1);
    assert_eq!(
        conflict.json::<Value>().unwrap(),
        json!({"error": "stale_write", "version": 1, "revision": 1, "updatedAt": current["updatedAt"], "value": current["value"]})
    );
    let rows = json!([{"modelId": "gpt", "inputPerM": 0, "outputPerM": "", "cacheReadPerM": 2, "cacheWritePerM": 3, "cacheWrite1hPerM": 4}]);
    let written: Value = f.send("PUT", prices, &json!({"baseRevision": 0, "value": rows})).json().unwrap();
    assert_eq!(
        written["value"],
        json!([{"modelId": "gpt", "inputPerM": 0, "cacheReadPerM": 2, "cacheWritePerM": 3, "cacheWrite1hPerM": 4}])
    );
    for bad in [
        Value::Null,
        json!([]),
        json!({}),
        json!({"baseRevision": "1", "value": []}),
        json!({"baseRevision": 1}),
        json!({"baseRevision": 1, "value": null}),
        json!({"baseRevision": 1, "value": [{"modelId": "gpt", "inputPerM": -1}]}),
        json!({"baseRevision": 1, "value": [], "credentials": "secret"}),
    ] {
        assert_eq!(f.send("PUT", prices, &bad).status(), 400, "{bad}");
    }
    let raw = f
        .auth(f.client.put(f.url(prices)))
        .header("content-type", "application/json")
        .body(r#"{"baseRevision":1,"value":["#)
        .send()
        .unwrap();
    assert_eq!(raw.status(), 400);
    assert_eq!(f.json(prices), written);
    let empty: Value = f.send("PUT", prices, &json!({"baseRevision": 1, "value": []})).json().unwrap();
    assert_eq!(empty["revision"], 2);
    assert_eq!(empty["value"], json!([]));
    assert_eq!(f.send("PUT", prices, &json!({"baseRevision": 1, "value": rows})).status(), 409);
    f.restart(false);
    assert_eq!(f.json(prices), empty);
    assert_eq!(
        f.json("/api/stats")["syncSettingsRevisions"],
        json!({"modelAliases": 1, "customPricing": 2, "limitAccountPresentation": 0})
    );
}

#[test]
fn shared_account_presentation_fills_plan_labels_without_another_ingest() {
    let f = Fixture::new("secret", false);
    let key = format!("sha256:{}", "c".repeat(64));
    f.send("POST", "/api/ingest", &json!({"deviceId": "a", "limits": {"providers": [
        {"provider": "antigravity", "accountKey": key, "status": "ok", "source": "cli", "planLabel": "Pro", "windows": []}]}}));
    let value = json!({"antigravity": {"labels": {}, "order": [key], "planLabels": {key.clone(): "Ultra"}}});
    let written =
        f.send("PUT", "/api/sync/settings/limitAccountPresentation", &json!({"baseRevision": 0, "value": value}));
    assert_eq!(written.status(), 200);
    let stats = f.json("/api/stats");
    assert_eq!(stats["limits"]["providers"][0]["planLabel"], "Ultra");
    assert_eq!(stats["devices"][0]["limits"]["providers"][0]["planLabel"], "Ultra");
    assert_eq!(f.device()["limits"]["providers"][0]["planLabel"], "Ultra");
    let unknown = f.send(
        "PUT",
        "/api/sync/settings/limitAccountPresentation",
        &json!({"baseRevision": 1, "value": {"nope": {"labels": {}, "order": []}}}),
    );
    assert_eq!(unknown.status(), 400);
}

#[test]
fn settings_and_title_disable_immediately_broadcast_private_stats() {
    let f = Fixture::new("secret", true);
    let policy: Value = f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true})).json().unwrap();
    f.send("POST", "/api/ingest", &payload(policy["generation"].as_i64().unwrap()));
    let stream = f.open_sse(None);
    let snapshot = stream.take(1).remove(0);
    assert_eq!(snapshot.data["stats"]["periods"]["today"]["sessions"]["codex:a"]["title"], "private title");
    f.send("PUT", "/api/sync/titles/a", &json!({"enabled": true}));
    f.send("PUT", "/api/sync/settings/customPricing", &json!({"baseRevision": 0, "value": []}));
    let settings = stream.take(1).remove(0);
    assert_eq!(settings.data["reason"], "sync-settings", "revalidating an enabled policy sends nothing");
    assert_eq!(settings.data["stats"]["syncSettingsRevisions"]["customPricing"], 1);
    f.send("PUT", "/api/sync/titles/a", &json!({"enabled": false}));
    let purged = stream.take(1).remove(0);
    assert_eq!(purged.data["reason"], "sync-titles");
    assert!(!purged.data.to_string().contains("private title"));
    f.send("POST", "/api/ingest", &payload(policy["generation"].as_i64().unwrap()));
    assert_eq!(title(&f), "");
}
