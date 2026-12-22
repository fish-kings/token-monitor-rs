//! Ports `tests/shared/syncPayload.test.js` and `syncPayloadBudget.test.js`
//! (the pure serialization cases; the transport cases live with the uploader).

use serde_json::{Value, json};

use super::*;

fn opts() -> PayloadOptions {
    PayloadOptions::default()
}

fn with_max(max: usize) -> PayloadOptions {
    PayloadOptions { max_bytes: Some(max), ..Default::default() }
}

fn has(value: &Value, key: &str) -> bool {
    value.as_object().is_some_and(|m| m.contains_key(key))
}

fn day(offset: i64) -> String {
    day_key_add_days("2025-08-09", offset)
}

#[test]
fn preserves_project_model_attribution() {
    let summary = json!({ "deviceId": "project-models", "allTime": { "totalTokens": 100, "projects": { "app": {
        "label": "App", "tokens": 100, "clients": { "codex": 100 }, "models": { "gpt-5": 75 } } } } });
    let s = serialize_sync_payload(&summary, &opts());
    assert_eq!(s.payload["allTime"]["projects"]["app"]["tokens"], 100);
    assert_eq!(s.payload["allTime"]["projects"]["app"]["models"], json!({ "gpt-5": 75 }));
    assert_eq!(s.bytes, s.body.len());
}

#[test]
fn nullish_inputs_pass_through() {
    assert_eq!(sync_payload(&Value::Null, &opts()), Value::Null);
}

#[test]
fn today_timing_map_omitted_as_a_unit() {
    let throughput: serde_json::Map<String, Value> = (0..13000)
        .map(|i| {
            (
                format!("model-{i}-{}", "x".repeat(20)),
                json!({ "timedTokens": 1, "timedOutputTokens": 1, "timedDurationMs": 1 }),
            )
        })
        .collect();
    let today = json!({ "totalTokens": 13000, "outputTokens": 13000, "timedTokens": 13000, "timedOutputTokens": 13000,
        "timedDurationMs": 13000, "modelThroughput": throughput,
        "sessions": { "codex:s1": { "client": "codex", "sessionId": "s1", "totalTokens": 13000 } } });
    let projects = json!({ "keep": { "label": "Keep", "tokens": 13000 } });
    let mut all = today.clone();
    all["projects"] = projects.clone();
    let summary = json!({ "deviceId": "a", "today": today, "month": today, "allTime": all });
    let s = serialize_sync_payload(&summary, &with_max(1024));
    assert!(s.bytes <= 1024);
    for name in PERIODS {
        assert!(!has(&s.payload[name], "modelThroughput"));
        assert_eq!(s.payload[name]["totalTokens"], 13000);
    }
    assert_eq!(s.payload["today"]["sessions"], summary["today"]["sessions"]);
    assert_eq!(s.payload["allTime"]["projects"], projects);
    assert!(!has(&s.payload, "sessionDetailsOmitted"));
}

#[test]
fn preserves_interval_and_os_metadata() {
    let p = sync_payload(
        &json!({ "deviceId": "dev-a", "syncUploadIntervalMs": 1_200_000, "osName": "macOS", "osVersion": "26.0",
            "limits": { "providers": [] } }),
        &opts(),
    );
    assert_eq!(p["syncUploadIntervalMs"], 1_200_000);
    assert_eq!(p["osName"], "macOS");
    assert_eq!(p["osVersion"], "26.0");
    assert!(p["limits"]["providers"].is_array());
}

#[test]
fn keeps_local_titles_off_the_wire() {
    let session = json!({ "client": "codex", "sessionId": "thread-a", "title": "Private local title",
        "sessionKind": "background-review", "totalTokens": 10 });
    let summary = json!({ "deviceId": "dev-a", "today": { "totalTokens": 10, "sessions": { "codex:thread-a": session } },
        "month": { "totalTokens": 10, "sessions": { "codex:thread-a": session } }, "allTime": { "totalTokens": 10 } });
    let p = sync_payload(&summary, &opts());
    assert!(!has(&p["today"]["sessions"]["codex:thread-a"], "title"));
    assert!(!has(&p["month"]["sessions"]["codex:thread-a"], "title"));
    assert_eq!(p["today"]["sessions"]["codex:thread-a"]["sessionKind"], "background-review");
    let titled = sync_payload(
        &summary,
        &PayloadOptions { sync_session_titles: true, session_title_sync_generation: Some(3), ..opts() },
    );
    assert_eq!(titled["today"]["sessions"]["codex:thread-a"]["title"], "Private local title");
    assert_eq!(titled["sessionTitleSyncGeneration"], 3);
}

#[test]
fn omits_all_time_sessions() {
    let summary = json!({
        "deviceId": "dev-a",
        "today": { "totalTokens": 10, "sessions": { "today": { "totalTokens": 10 } } },
        "month": { "totalTokens": 20, "sessions": { "month": { "totalTokens": 20 } } },
        "allTime": { "totalTokens": 30, "clients": { "claude": 30 }, "models": { "opus": 30 },
            "sessions": { "old": { "totalTokens": 30 } } },
        "history": { "daily": [{ "date": "2026-07-11", "totalTokens": 10 }],
            "dailyTotals": [{ "date": "2025-01-01", "tokens": 10, "cost": 1, "activeTimeMs": 1000 }],
            "summary": { "activeDays": 1, "activeDaysComplete": true } },
        "limits": { "providers": [] }
    });
    let p = sync_payload(&summary, &opts());
    assert!(!has(&p["allTime"], "sessions"));
    assert_eq!(p["today"], summary["today"]);
    assert_eq!(p["month"], summary["month"]);
    assert_eq!(p["allTime"]["clients"], summary["allTime"]["clients"]);
    assert_eq!(p["history"], summary["history"]);
}

#[test]
fn history_components_only_for_the_last_30_days() {
    let component = json!({ "tokens": 123456, "cost": 1.234567, "cacheReadTokens": 100000, "cacheWriteTokens": 10000,
        "outputTokens": 3456, "unclassifiedTokens": 0 });
    let daily: Vec<Value> = (0..370)
        .map(|i| {
            let per: serde_json::Map<String, Value> =
                (0..10).map(|e| (format!("client-{e}"), component.clone())).collect();
            let models: serde_json::Map<String, Value> =
                (0..10).map(|e| (format!("model-{e}"), component.clone())).collect();
            json!({ "date": day(i), "tokens": 1234560, "cost": 12.34567, "messages": 120, "activeTimeMs": 12345,
                "cacheReadTokens": 1000000, "cacheWriteTokens": 100000, "outputTokens": 34560, "unclassifiedTokens": 0,
                "tokenComponentsAvailable": true, "perClient": per, "perModel": models })
        })
        .collect();
    let summary = json!({ "deviceId": "component-heavy",
        "periodWindows": { "today": { "key": "2026-08-13", "endsAt": "2026-08-14T00:00:00.000Z" } },
        "today": { "totalTokens": 1 }, "month": { "totalTokens": 1 }, "allTime": { "totalTokens": 1 },
        "history": { "daily": daily, "monthly": [], "summary": {} }, "limits": { "providers": [] } });
    let s = serialize_sync_payload(&summary, &opts());
    assert!(s.bytes <= SYNC_PAYLOAD_BUDGET_BYTES);
    let rows = s.payload["history"]["daily"].as_array().expect("daily");
    let at = |back: usize| &rows[rows.len() - back];
    assert_eq!(at(1)["tokenComponentsAvailable"], true);
    assert_eq!(at(30)["perClient"]["client-0"]["cacheReadTokens"], 100000);
    assert!(!has(at(31), "tokenComponentsAvailable"));
    assert!(!has(at(31), "unclassifiedTokens"));
    assert!(!has(&at(31)["perModel"]["model-0"], "outputTokens"));
}

#[test]
fn history_components_drop_before_payload_detail() {
    let comp = json!({ "tokens": 100, "cost": 1, "cacheReadTokens": 60, "cacheWriteTokens": 10, "outputTokens": 20,
        "unclassifiedTokens": 0 });
    let row = json!({ "date": "2026-08-13", "tokens": 100, "cost": 1, "cacheReadTokens": 60, "cacheWriteTokens": 10,
        "outputTokens": 20, "unclassifiedTokens": 0, "tokenComponentsAvailable": true,
        "perClient": { "claude": comp }, "perModel": { "opus": comp } });
    let summary = json!({ "deviceId": "dev-a", "periodWindows": { "today": { "key": "2026-08-13" } },
        "today": { "totalTokens": 1, "sessions": { "keep": { "totalTokens": 1 } } },
        "month": { "totalTokens": 1, "sessions": { "keep": { "totalTokens": 1 } } },
        "allTime": { "totalTokens": 1, "projects": { "keep": { "label": "Keep", "tokens": 1 } } },
        "history": { "daily": [row], "monthly": [], "summary": {} } });
    let full = serialize_sync_payload(&summary, &with_max(usize::MAX));
    let compact = serialize_sync_payload(&summary, &with_max(full.bytes - 1));
    assert!(compact.bytes < full.bytes);
    assert!(!has(&compact.payload["history"]["daily"][0], "tokenComponentsAvailable"));
    assert!(compact.payload["today"]["sessions"].get("keep").is_some());
    assert!(compact.payload["month"]["sessions"].get("keep").is_some());
    assert!(compact.payload["allTime"]["projects"].get("keep").is_some());
}

#[test]
fn oversized_daily_totals_are_omitted() {
    let totals: Vec<Value> = (0..40)
        .map(|i| {
            json!({ "date": day_key_add_days("2026-01-01", i), "tokens": 1000 + i, "cost": i as f64 / 10.0,
                "activeTimeMs": i * 1000 })
        })
        .collect();
    let summary = json!({ "deviceId": "large-calendar", "today": { "totalTokens": 10 }, "month": { "totalTokens": 20 },
        "allTime": { "totalTokens": 30 },
        "history": { "daily": totals[38..].to_vec(), "dailyTotals": totals,
            "summary": { "activeDays": 40, "activeDaysComplete": true } } });
    let s = serialize_sync_payload(&summary, &with_max(500));
    assert!(s.bytes <= 500, "{}", s.bytes);
    assert!(!has(&s.payload["history"], "dailyTotals"));
    assert_eq!(s.payload["history"]["dailyTotalsOmitted"], 40);
    assert_eq!(s.payload["history"]["summary"]["activeDaysComplete"], false);
    assert_eq!(summary["history"]["summary"]["activeDaysComplete"], true);
}

#[test]
fn strips_recomputable_projects() {
    let summary = json!({
        "today": { "sessions": { "a": { "totalTokens": 1 } }, "projects": { "today": { "tokens": 1 } } },
        "month": { "sessions": { "a": { "totalTokens": 1 } }, "projects": { "month": { "tokens": 1 } } },
        "allTime": { "sessions": { "a": { "totalTokens": 1 } },
            "projects": { "total": { "label": "Total", "tokens": 1, "clients": {} } } }
    });
    let p = sync_payload(&summary, &opts());
    assert!(!has(&p["today"], "projects"));
    assert!(!has(&p["month"], "projects"));
    assert!(!has(&p["allTime"], "sessions"));
    assert_eq!(p["allTime"]["projects"]["total"]["tokens"], 1);
    assert!(!has(&p, "allTimeProjectsOmitted"));
}

#[test]
fn strips_project_metadata_when_tracking_disabled() {
    let summary = json!({
        "projectsEnabled": false,
        "today": { "sessions": { "a": { "client": "codex", "projectId": "sha256:private", "projectLabel": "Private App",
            "project_id": "legacy-id", "project_label": "Legacy App", "totalTokens": 1 } },
            "projects": { "private": { "label": "Private App", "tokens": 1 } } },
        "month": { "sessions": { "a": { "client": "codex", "projectId": "sha256:private", "projectLabel": "Private App",
            "totalTokens": 1 } } },
        "allTime": { "projects": { "private": { "label": "Private App", "tokens": 1 } } },
        "allTimeProjectsIncomplete": true
    });
    let p = sync_payload(&summary, &opts());
    assert_eq!(p["projectsEnabled"], false);
    for key in ["projectId", "projectLabel", "project_id", "project_label"] {
        assert!(!has(&p["today"]["sessions"]["a"], key));
        assert!(!has(&p["month"]["sessions"]["a"], key));
    }
    assert!(!has(&p["allTime"], "projects"));
    assert!(!has(&p, "allTimeProjectsIncomplete"));
}

#[test]
fn reasonix_sessions_never_upload() {
    let summary = json!({ "today": { "sessions": {
        "reasonix:abc": { "client": "reasonix", "totalTokens": 1 },
        "codex:x": { "client": "codex", "sessionId": "reasonix-stats:/Users/me", "totalTokens": 1 },
        "codex:keep": { "client": "codex", "sessionId": "keep", "totalTokens": 1 } } } });
    let p = sync_payload(&summary, &opts());
    let keys: Vec<&String> = p["today"]["sessions"].as_object().expect("sessions").keys().collect();
    assert_eq!(keys, ["codex:keep"]);
}

#[test]
fn drops_only_all_time_projects_when_over_budget() {
    let summary = json!({ "deviceId": "dev",
        "today": { "totalTokens": 10, "sessions": { "current": { "totalTokens": 10 } } },
        "month": { "totalTokens": 20, "sessions": { "current": { "totalTokens": 20 } } },
        "allTime": { "totalTokens": 30, "sessions": { "old": { "totalTokens": 30 } },
            "projects": { "huge": { "label": "x".repeat(400), "tokens": 30, "costUsd": 1, "clients": { "codex": 30 } } } } });
    let s = serialize_sync_payload(
        &summary,
        &PayloadOptions { max_bytes: Some(400), all_time_projects_revision: Some("rev".into()), ..opts() },
    );
    assert_eq!(s.payload["allTimeProjectsOmitted"], true);
    assert_eq!(s.payload["allTimeProjectsRevision"], "rev");
    assert!(!has(&s.payload["allTime"], "projects"));
    assert_eq!(s.payload["today"]["sessions"], summary["today"]["sessions"]);
    assert_eq!(s.payload["month"]["sessions"], summary["month"]["sessions"]);
    assert!(s.bytes < 400);
}

#[test]
fn bounds_month_detail_keeping_newest_sessions_and_projects() {
    let mut sessions = serde_json::Map::new();
    for i in 0..24 {
        let id = format!("session-{i:02}");
        sessions.insert(
            format!("codex:{id}"),
            json!({ "client": "codex", "sessionId": id, "totalTokens": 1000 + i, "costUsd": i as f64 / 100.0,
                "messageCount": 10, "startedAt": format!("2026-07-{:02}T08:00:00.000Z", i + 1),
                "lastUsedAt": format!("2026-07-{:02}T09:00:00.000Z", i + 1), "projectId": "sha256:project",
                "projectLabel": "Token Monitor", "models": { "gpt-5": 1000 + i },
                "modelCosts": { "gpt-5": i as f64 / 100.0 }, "providers": { "openai": 1000 + i } }),
        );
    }
    let today_sessions = json!({ "codex:today": { "client": "codex", "sessionId": "today", "totalTokens": 50 } });
    let month_projects = json!({ "token monitor": { "label": "Token Monitor", "tokens": 25000, "costUsd": 2.76, "clients": { "codex": 25000 } } });
    let summary = json!({ "deviceId": "large-month", "projectsEnabled": true,
        "today": { "totalTokens": 50, "sessions": today_sessions,
            "projects": { "today": { "label": "Today", "tokens": 50, "costUsd": 0, "clients": { "codex": 50 } } } },
        "month": { "totalTokens": 25000, "costUsd": 2.76, "clients": { "codex": 25000 }, "models": { "gpt-5": 25000 },
            "sessions": sessions, "projects": month_projects },
        "allTime": { "totalTokens": 50000 } });
    let s = serialize_sync_payload(&summary, &with_max(3500));
    let kept: Vec<String> = s.payload["month"]["sessions"].as_object().expect("sessions").keys().cloned().collect();
    let mut expected: Vec<String> = sessions.keys().cloned().collect();
    expected.reverse();
    assert!(s.bytes <= 3500, "{}", s.bytes);
    assert!(!kept.is_empty() && kept.len() < 24);
    assert_eq!(kept, expected[..kept.len()]);
    assert_eq!(s.payload["sessionDetailsOmitted"]["month"], 24 - kept.len());
    assert_eq!(s.payload["month"]["projects"], month_projects);
    assert_eq!(s.payload["today"]["sessions"], today_sessions);
    assert_eq!(s.payload["month"]["costUsd"], 2.76);
}

#[test]
fn oversized_period_project_rollup_is_the_final_fallback() {
    let sessions: serde_json::Map<String, Value> = (0..20)
        .map(|i| {
            (
                format!("codex:s{i}"),
                json!({ "client": "codex", "sessionId": format!("s{i}"), "totalTokens": 100,
                "lastUsedAt": format!("2026-07-{:02}T00:00:00.000Z", i + 1), "projectId": format!("sha256:p{i}"),
                "projectLabel": format!("Project {i}") }),
            )
        })
        .collect();
    let projects: serde_json::Map<String, Value> = (0..30)
        .map(|i| {
            (
                format!("project-{i}"),
                json!({ "label": format!("Project {i} {}", "x".repeat(256)), "tokens": 100,
                "costUsd": 0.1, "clients": { "codex": 100 } }),
            )
        })
        .collect();
    let summary = json!({ "deviceId": "many-projects",
        "month": { "totalTokens": 2000, "costUsd": 2, "clients": { "codex": 2000 }, "sessions": sessions, "projects": projects },
        "allTime": { "totalTokens": 2000 } });
    let s = serialize_sync_payload(&summary, &with_max(2200));
    assert!(s.bytes <= 2200, "{}", s.bytes);
    assert_eq!(s.payload["month"]["totalTokens"], 2000);
    assert!(!has(&s.payload["month"], "projects"));
    assert_eq!(s.payload["periodProjectsOmitted"]["month"], 30);
    assert!(s.payload["sessionDetailsOmitted"]["month"].as_u64().unwrap_or(0) > 0);
}

#[test]
fn month_fitting_keeps_the_longest_exact_utf8_prefix() {
    let sessions: serde_json::Map<String, Value> = (0..112)
        .map(|i| {
            (format!("鍵\"\\\n{i}"), json!({ "totalTokens": 112 - i, "title": "會話 🚀", "extra": "x".repeat(80) }))
        })
        .collect();
    let summary = json!({ "deviceId": "test", "month": { "sessions": sessions } });
    let options = PayloadOptions { sync_session_titles: true, ..opts() };
    let base = serialize_sync_payload(&summary, &options).payload;
    let rows: Vec<(String, Value)> =
        base["month"]["sessions"].as_object().expect("rows").iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let body = |count: usize| {
        let mut p = base.clone();
        p["month"] = json!({ "sessions": rows[..count].iter().cloned().collect::<serde_json::Map<_, _>>() });
        if count < rows.len() {
            p["sessionDetailsOmitted"] = json!({ "month": rows.len() - count });
        }
        serde_json::to_string(&p).expect("json")
    };
    for count in [1usize, 12, 13, 102, 103, 111, 112] {
        let max = body(count).len();
        let fit = PayloadOptions { max_bytes: Some(max), ..options.clone() };
        assert_eq!(serialize_sync_payload(&summary, &fit).body, body(count), "count {count}");
        let tight = PayloadOptions { max_bytes: Some(max - 1), ..options.clone() };
        assert_eq!(serialize_sync_payload(&summary, &tight).body, body(count - 1), "count {count} - 1");
    }
}

#[test]
fn acknowledged_history_omission_drops_history() {
    let summary = json!({ "deviceId": "acknowledged-calendar", "history": {
        "daily": [{ "date": "2026-11-05", "tokens": 10 }],
        "dailyTotals": [{ "date": "2024-01-01", "tokens": 10, "cost": 0, "activeTimeMs": 0 }],
        "summary": { "activeDays": 1, "activeDaysComplete": true } } });
    let p = serialize_sync_payload(&summary, &PayloadOptions { omit_history: true, ..opts() }).payload;
    assert!(!has(&p, "history"));
}

#[test]
fn daily_totals_never_evict_legacy_detail() {
    let mut summary = json!({ "deviceId": "calendar-priority",
        "today": { "totalTokens": 10, "sessions": { "keep": { "client": "claude", "sessionId": "keep", "totalTokens": 10 } },
            "modelThroughput": { "model": { "timedTokens": 10, "timedOutputTokens": 5, "timedDurationMs": 1000 } } },
        "month": { "totalTokens": 20, "sessions": { "keep": { "client": "claude", "sessionId": "month", "totalTokens": 20 } } },
        "allTime": { "totalTokens": 30, "projects": { "keep": { "label": "x".repeat(12000), "tokens": 30, "clients": { "claude": 30 } } } },
        "history": { "daily": [{ "date": "2026-11-09", "tokens": 10, "outputTokens": 5, "tokenComponentsAvailable": true }],
            "monthly": [], "summary": { "activeDaysComplete": true } } });
    let legacy = serialize_sync_payload(&summary, &opts());
    let max = legacy.bytes + 128;
    summary["history"]["dailyTotals"] = Value::Array(
        (0..40)
            .map(|i| json!({ "date": day_key_add_days("2026-01-01", i), "tokens": 10, "cost": 0.01, "activeTimeMs": 1000 }))
            .collect(),
    );
    let result = serialize_sync_payload(&summary, &with_max(max));
    assert!(result.bytes <= max);
    for name in PERIODS {
        assert_eq!(result.payload[name], legacy.payload[name]);
    }
    assert_eq!(result.payload["history"]["daily"], legacy.payload["history"]["daily"]);
    assert_eq!(result.payload["history"]["dailyTotalsOmitted"], 40);
    let reduced = serialize_sync_payload(&summary, &with_max(500));
    assert!(reduced.bytes <= 500, "{}", reduced.bytes);
    assert!(!has(&reduced.payload["history"], "dailyTotals"));
    assert_eq!(reduced.payload["allTimeProjectsOmitted"], true);
}

#[test]
fn legacy_retry_drops_model_detail_components_and_projects() {
    let summary = json!({ "deviceId": "a", "periodWindows": { "today": { "key": "2026-08-13" } },
        "today": { "totalTokens": 10, "modelThroughput": { "alpha": { "timedTokens": 10, "timedOutputTokens": 2, "timedDurationMs": 1000 } } },
        "history": { "daily": [{ "date": "2026-08-13", "tokens": 5, "cacheReadTokens": 5, "tokenComponentsAvailable": true,
            "perClient": {}, "perModel": {} }] },
        "allTime": { "totalTokens": 5, "projects": { "app": { "label": "App", "tokens": 5, "clients": {} } } } });
    let first = serialize_sync_payload(&summary, &opts());
    let retry = serialize_sync_payload(&summary, &legacy_retry_options(&opts()));
    assert_ne!(first.body, retry.body);
    assert!(has(&first.payload["today"], "modelThroughput"));
    assert!(!has(&retry.payload["today"], "modelThroughput"));
    assert!(!has(&retry.payload["allTime"], "projects"));
    assert_eq!(retry.payload["allTimeProjectsOmitted"], true);
    assert!(!has(&retry.payload["history"]["daily"][0], "tokenComponentsAvailable"));
}

#[test]
fn history_key_is_sha256_of_json() {
    assert_eq!(history_key(&json!({})), "44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a");
}
