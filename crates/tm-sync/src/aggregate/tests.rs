//! Ports the `aggregateDevices` cases of `tests/shared/usage.test.js`.

use serde_json::{Value, json};

use super::*;

fn ms(iso: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(iso).expect("iso").timestamp_millis()
}

fn record_with_limits(extra: Value) -> Value {
    let mut r = json!({
        "deviceId": "macbook", "hostname": "macbook.local", "platform": "darwin",
        "updatedAt": "2026-05-27T00:00:00.000Z", "receivedAt": "2026-05-27T00:00:00.000Z",
        "today": { "totalTokens": 1, "costUsd": 0, "clients": { "cursor": 1 }, "clientCosts": {} },
        "month": { "totalTokens": 1, "costUsd": 0, "clients": {}, "clientCosts": {} },
        "allTime": { "totalTokens": 1, "costUsd": 0, "clients": {}, "clientCosts": {} },
        "limits": { "updatedAt": "2026-05-27T00:00:00.000Z", "refreshMs": 300000, "providers": [{
            "provider": "grok", "accountKey": "sha256:grok", "accountLabel": "Free", "status": "ok", "source": "web",
            "updatedAt": "2026-05-27T00:00:00.000Z", "windows": [{ "kind": "billing", "label": "Total", "usedPercent": 12 }] }] }
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        r[k] = v.clone();
    }
    r
}

fn stale_snapshot_device(extra: Value) -> Value {
    let mut r = json!({
        "deviceId": "mac-mini-office", "updatedAt": "2026-06-21T05:00:00.000Z", "receivedAt": "2026-06-21T05:00:00.000Z",
        "periodWindows": { "timeZone": "Asia/Hong_Kong",
            "today": { "key": "2026-06-21", "endsAt": "2026-06-22T00:00:00.000Z" },
            "month": { "key": "2026-06", "endsAt": "2026-07-01T00:00:00.000Z" } },
        "today": { "totalTokens": 4029210, "clients": { "codex": 4029210 } },
        "month": { "totalTokens": 4029210, "clients": { "codex": 4029210 } },
        "allTime": { "totalTokens": 4029210, "clients": { "codex": 4029210 } }
    });
    for (k, v) in extra.as_object().into_iter().flatten() {
        r[k] = v.clone();
    }
    r
}

#[test]
fn carries_os_metadata_and_identity() {
    let a = aggregate_devices(
        &[record_with_limits(json!({ "osName": "macOS", "osVersion": "26.0" }))],
        0,
        ms("2026-05-27T00:00:00.000Z"),
    );
    assert_eq!(a["devices"][0]["osName"], "macOS");
    assert_eq!(a["devices"][0]["osVersion"], "26.0");
    assert_eq!(a["devices"][0]["hostname"], "macbook.local");
    // Cursor merged into Grok (`tm_core::catalog::MERGED_CLIENTS`).
    assert_eq!(a["periods"]["today"]["clients"]["grok"], 1);
    assert_eq!(a["periods"]["today"]["clients"].get("cursor"), None);
}

#[test]
fn interval_synced_devices_stay_fresh_through_their_window() {
    let device = record_with_limits(json!({ "syncUploadIntervalMs": 1_200_000 }));
    let active = aggregate_devices(std::slice::from_ref(&device), 600_000, ms("2026-05-27T00:30:00.000Z"));
    assert_eq!(active["devices"][0]["syncUploadIntervalMs"], 1_200_000);
    assert_eq!(active["devices"][0]["stale"], false);
    assert_eq!(active["limits"]["providers"][0]["stale"], false);
    let stale = aggregate_devices(std::slice::from_ref(&device), 600_000, ms("2026-05-27T00:41:00.000Z"));
    assert_eq!(stale["devices"][0]["stale"], true);
    assert_eq!(stale["limits"]["providers"][0]["stale"], true);
    let disabled = aggregate_devices(&[device], 0, ms("2026-05-27T02:00:00.000Z"));
    assert_eq!(disabled["devices"][0]["stale"], false);
}

#[test]
fn merges_project_rollups_and_flags_incomplete_devices() {
    let a = aggregate_devices(
        &[
            json!({ "deviceId": "a", "allTimeProjectsOmitted": true, "allTime": { "totalTokens": 100,
                "projects": { "app": { "label": "App", "tokens": 60, "costUsd": 0.3333333, "clients": { "codex": 60 } } } } }),
            json!({ "deviceId": "b", "allTime": { "totalTokens": 200,
                "projects": { "APP": { "label": "APP", "tokens": 140, "costUsd": 0.6666666, "clients": { "claude": 140 } } } } }),
        ],
        60000,
        ms("2026-05-27T00:00:00.000Z"),
    );
    assert_eq!(a["projectsIncomplete"], true);
    assert_eq!(a["devices"][0]["allTimeProjectsOmitted"], true);
    assert_eq!(
        a["periods"]["allTime"]["projects"]["app"],
        json!({ "label": "APP", "tokens": 200, "costUsd": 1, "clients": { "codex": 60, "claude": 140 } })
    );
}

#[test]
fn bounded_session_detail_diagnostics_sum_per_period() {
    let now = ms("2026-05-27T00:00:00.000Z");
    let a = aggregate_devices(
        &[
            json!({ "deviceId": "a", "updatedAt": "2026-05-27T00:00:00.000Z",
                "month": { "totalTokens": 100,
                    "sessions": { "codex:recent": { "client": "codex", "sessionId": "recent", "totalTokens": 40 } },
                    "projects": { "app": { "label": "App", "tokens": 100, "costUsd": 0.5, "clients": { "codex": 100 } } } },
                "sessionDetailsOmitted": { "month": 7 }, "periodProjectsOmitted": { "month": 2 } }),
            json!({ "deviceId": "b", "updatedAt": "2026-05-27T00:00:00.000Z", "month": { "totalTokens": 200 },
                "sessionDetailsOmitted": { "month": 3, "today": 1 }, "periodProjectsOmitted": { "month": 5, "today": 1 } }),
        ],
        60000,
        now,
    );
    assert_eq!(a["periods"]["month"]["totalTokens"], 300);
    assert_eq!(a["periods"]["month"]["sessions"]["codex:recent"]["totalTokens"], 40);
    assert_eq!(a["periods"]["month"]["projects"]["app"]["tokens"], 100);
    assert_eq!(a["sessionDetailsOmitted"], json!({ "month": 10, "today": 1 }));
    assert_eq!(a["periodProjectsOmitted"], json!({ "month": 7, "today": 1 }));
    assert_eq!(a["devices"][0]["sessionDetailsOmitted"], json!({ "month": 7 }));
}

#[test]
fn stale_project_omission_keeps_all_time_usage() {
    let a = aggregate_devices(
        &[json!({ "deviceId": "stale", "receivedAt": "2026-07-13T00:00:00.000Z", "allTimeProjectsOmitted": true,
            "allTime": { "totalTokens": 100 } })],
        600_000,
        ms("2026-07-13T01:00:00.000Z"),
    );
    assert_eq!(a["devices"][0]["stale"], true);
    assert_eq!(a["periods"]["allTime"]["totalTokens"], 100);
    assert_eq!(a["projectsIncomplete"], true);
}

#[test]
fn combines_session_usage_across_devices() {
    let device = |id: &str, tokens: u64, cost: f64, messages: u64, input: u64, output: u64| {
        json!({ "deviceId": id, "updatedAt": "2026-05-30T00:00:00.000Z", "receivedAt": "2026-05-30T00:00:00.000Z",
            "today": { "totalTokens": tokens, "costUsd": cost, "clients": { "codex": tokens }, "clientCosts": { "codex": cost },
                "sessions": { "codex:s1": { "client": "codex", "sessionId": "s1", "totalTokens": tokens, "costUsd": cost,
                    "messageCount": messages, "inputTokens": input, "outputTokens": output,
                    "models": { "gpt-5": tokens }, "modelCosts": { "gpt-5": cost } } } } })
    };
    let a = aggregate_devices(
        &[device("one", 10, 0.1, 1, 4, 6), device("two", 5, 0.2, 2, 2, 3)],
        0,
        ms("2026-05-30T00:01:00.000Z"),
    );
    let s = &a["periods"]["today"]["sessions"]["codex:s1"];
    assert_eq!(s["totalTokens"], 15);
    assert_eq!(s["costUsd"], 0.3);
    assert_eq!(s["messageCount"], 3);
    assert_eq!(s["inputTokens"], 6);
    assert_eq!(s["outputTokens"], 9);
    assert_eq!(s["models"]["gpt-5"], 15);
    assert_eq!(s["modelCosts"]["gpt-5"], 0.3);
    assert_eq!(a["periods"]["today"]["costUsd"], 0.3);
    assert_eq!(a["periods"]["today"]["clientCosts"]["codex"], 0.3);
}

#[test]
fn period_windows_expire_today_and_month_but_never_all_time() {
    let now = ms("2026-06-26T05:00:00.000Z");
    let a = aggregate_devices(&[stale_snapshot_device(json!({}))], 600_000, now);
    assert_eq!(a["periods"]["today"]["totalTokens"], 0);
    assert!(a["periods"]["today"]["clients"].get("codex").is_none());
    assert_eq!(a["periods"]["month"]["totalTokens"], 4029210);
    assert_eq!(a["periods"]["allTime"]["totalTokens"], 4029210);
    assert_eq!(a["devices"][0]["periodWindows"]["today"]["endsAt"], "2026-06-22T00:00:00.000Z");
    assert_eq!(a["devices"][0]["periodWindows"]["timeZone"], "Asia/Hong_Kong");
    let old = stale_snapshot_device(json!({
        "updatedAt": "2026-05-30T05:00:00.000Z", "receivedAt": "2026-05-30T05:00:00.000Z",
        "periodWindows": { "today": { "key": "2026-05-30", "endsAt": "2026-05-31T00:00:00.000Z" },
            "month": { "key": "2026-05", "endsAt": "2026-06-01T00:00:00.000Z" } } }));
    let b = aggregate_devices(&[old], 600_000, ms("2026-06-15T05:00:00.000Z"));
    assert_eq!(b["periods"]["month"]["totalTokens"], 0);
    assert_eq!(b["periods"]["allTime"]["totalTokens"], 4029210);
}

#[test]
fn same_local_day_keeps_today() {
    let napping = json!({ "deviceId": "napping-mac", "updatedAt": "2026-06-26T04:40:00.000Z",
        "receivedAt": "2026-06-26T04:40:00.000Z",
        "periodWindows": { "today": { "key": "2026-06-26", "endsAt": "2026-06-27T00:00:00.000Z" } },
        "today": { "totalTokens": 500 } });
    let a = aggregate_devices(&[napping], 600_000, ms("2026-06-26T05:00:00.000Z"));
    assert_eq!(a["periods"]["today"]["totalTokens"], 500);
    let tw = json!({ "deviceId": "tw-mac", "updatedAt": "2026-06-26T18:00:00.000Z", "receivedAt": "2026-06-26T18:00:00.000Z",
        "periodWindows": { "today": { "key": "2026-06-27", "endsAt": "2026-06-27T16:00:00.000Z" } },
        "today": { "totalTokens": 123 } });
    let b = aggregate_devices(&[tw], 600_000, ms("2026-06-27T02:00:00.000Z"));
    assert_eq!(b["periods"]["today"]["totalTokens"], 123);
}

#[test]
fn records_without_windows_fall_back_to_utc_day() {
    let r = json!({ "deviceId": "legacy", "updatedAt": "2026-06-25T23:00:00.000Z", "today": { "totalTokens": 9 },
        "month": { "totalTokens": 9 } });
    let a = aggregate_devices(&[r], 0, ms("2026-06-26T01:00:00.000Z"));
    assert_eq!(a["periods"]["today"]["totalTokens"], 0);
    assert_eq!(a["periods"]["month"]["totalTokens"], 9);
}

#[test]
fn devices_sort_by_id_and_convert_for_the_view() {
    let now = ms("2026-05-27T00:00:00.000Z");
    let a = aggregate_devices(
        &[
            record_with_limits(json!({ "deviceId": "zeta", "deviceKind": "laptop" })),
            record_with_limits(json!({ "deviceId": "alpha" })),
        ],
        0,
        now,
    );
    let ids: Vec<&Value> = a["devices"].as_array().expect("devices").iter().map(|d| &d["deviceId"]).collect();
    assert_eq!(ids, [&json!("alpha"), &json!("zeta")]);
    let view = device_view_record(&a["devices"][1], "today");
    assert_eq!(view.device_id, "zeta");
    assert_eq!(view.kind, tm_core::device::DeviceKind::Laptop);
    assert_eq!(view.period.total_tokens, 1);
    assert_eq!(view.period.clients, vec![("grok".to_string(), 1)]);
    assert_eq!(a["devices"][0].get("clientStatus"), None);
}

#[test]
fn device_view_record_keeps_display_name_and_unpriced_tokens() {
    let row = json!({ "deviceId": "d1", "displayName": "Studio", "hostname": "h",
        "periods": { "today": { "totalTokens": 10, "costUsd": 0.5, "unpricedTokens": 4 } } });
    let view = device_view_record(&row, "today");
    assert_eq!(view.label(), "Studio");
    assert_eq!(view.period.unpriced_tokens, 4);
}

#[test]
fn sessions_are_labeled_with_their_single_source_device() {
    let now = ms("2026-05-30T00:01:00.000Z");
    let device = |id: &str, keys: &[&str]| {
        let sessions: serde_json::Map<String, Value> = keys
            .iter()
            .map(|k| (format!("codex:{k}"), json!({ "client": "codex", "sessionId": k, "totalTokens": 1 })))
            .collect();
        json!({ "deviceId": id, "platform": "darwin-arm64", "updatedAt": "2026-05-30T00:00:00.000Z",
            "today": { "totalTokens": keys.len(), "sessions": sessions } })
    };
    let stats = aggregate_devices(&[device("mac", &["a", "shared"]), device("pc", &["b", "shared"])], 0, now);
    let labeled = project_session_device_stats(&stats);
    let sessions = &labeled["periods"]["today"]["sessions"];
    assert_eq!(
        sessions["codex:a"]["sourceDevice"],
        json!({ "deviceId": "mac", "name": "mac", "platform": "darwin-arm64", "deviceKind": "computer" })
    );
    assert_eq!(sessions["codex:b"]["sourceDevice"]["deviceId"], "pc");
    assert!(sessions["codex:shared"].get("sourceDevice").is_none());
}

#[test]
fn invalid_producer_time_zone_is_omitted() {
    let mut device = stale_snapshot_device(json!({}));
    device["periodWindows"]["timeZone"] = json!("Not/A_TimeZone");
    let a = aggregate_devices(&[device], 600_000, ms("2026-06-21T12:00:00.000Z"));
    assert!(a["devices"][0]["periodWindows"].get("timeZone").is_none());
    assert!(valid_time_zone("America/New_York"));
    assert!(valid_time_zone("UTC"));
}

#[test]
fn zero_usage_live_session_stays_unarchived_in_either_order() {
    let archived = json!({ "deviceId": "archived", "allTime": { "sessions": { "codex:s1": {
        "client": "codex", "sessionId": "s1", "totalTokens": 10, "archived": true } } } });
    let live = json!({ "deviceId": "live", "allTime": { "sessions": { "codex:s1": {
        "client": "codex", "sessionId": "s1", "totalTokens": 0 } } } });
    let now = ms("2026-06-21T12:00:00.000Z");
    for order in [[&live, &archived], [&archived, &live]] {
        let devices: Vec<Value> = order.iter().map(|d| (*d).clone()).collect();
        let a = aggregate_devices(&devices, 0, now);
        assert!(a["periods"]["allTime"]["sessions"]["codex:s1"].get("archived").is_none());
    }
}

#[test]
fn device_record_normalization_fields() {
    let n = normalize_device_record(
        &json!({ "id": "x", "trackedClients": "Claude Code, codex,claude", "clientStatus": { "Codex": "active", "zed": "bogus" },
            "wslStatus": { "state": "active", "detected": ["Codex"], "withData": [] }, "osName": " macOS ",
            "history": { "daily": [1], "dailyTotalsRevision": "nope" }, "historyAvailable": false,
            "sessionDetailsOmitted": { "today": 2, "allTime": 9 }, "deviceKind": "toaster" }),
        ms("2026-06-21T12:00:00.000Z"),
    );
    assert_eq!(n["deviceId"], "x");
    assert_eq!(n["trackedClients"], json!(["claude", "codex"]));
    assert_eq!(n["clientStatus"], json!({ "codex": "active" }));
    assert_eq!(n["wslStatus"]["detected"], json!(["codex"]));
    assert_eq!(n["osName"], "macOS");
    assert_eq!(n["deviceKind"], "computer");
    assert_eq!(n["history"], json!({ "daily": [1], "monthly": [], "summary": { "activeDaysComplete": false } }));
    assert_eq!(n["sessionDetailsOmitted"], json!({ "today": 2 }));
    assert_eq!(n["allTimeTokensUnavailable"], true);
    assert_eq!(n["receivedAt"], "2026-06-21T12:00:00.000Z");
}

#[test]
fn all_time_sessions_merge_month_then_local() {
    let periods = json!({
        "month": { "sessions": {
            "codex:a": { "client": "codex", "sessionId": "a", "totalTokens": 5 },
            "reasonix:x": { "client": "reasonix", "sessionId": "x", "totalTokens": 1 } } },
        "allTime": { "sessions": { "codex:b": { "client": "codex", "sessionId": "b", "totalTokens": 7 } } }
    });
    let local = json!({ "codex:a": { "client": "codex", "sessionId": "a", "totalTokens": 50 } });
    let merged = merged_local_all_time_sessions(&periods, Some(&local));
    let keys: Vec<&String> = merged.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["codex:a", "codex:b"]);
    assert_eq!(merged["codex:a"]["totalTokens"], 50);
    assert_eq!(merged_local_all_time_sessions(&periods, None)["codex:a"]["totalTokens"], 5);
}

#[test]
fn device_view_record_keeps_token_components() {
    let row = json!({ "deviceId": "mac", "periods": { "today": {
        "totalTokens": 100, "costUsd": 1.5, "inputTokens": 70, "cacheReadTokens": 40, "cacheWriteTokens": 5,
        "outputTokens": 30, "capabilities": { "tokenComponents": true }
    }, "month": { "totalTokens": 9 } } });
    let today = device_view_record(&row, "today").period;
    assert_eq!(today.input_tokens, Some(70));
    assert_eq!((today.cache_read_tokens, today.cache_write_tokens, today.output_tokens), (40, 5, 30));
    assert!(today.token_components && today.has_token_components());
    let month = device_view_record(&row, "month").period;
    assert_eq!(month.input_tokens, None);
    assert!(!month.has_token_components());
}
