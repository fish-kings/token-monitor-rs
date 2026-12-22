//! Ports the `normalizePeriod` / Tokscale extraction cases of
//! `tests/shared/usage.test.js`.

use serde_json::{Value, json};

use super::*;

fn total(map: &Value) -> f64 {
    map.as_object().map(|m| m.values().map(|v| as_number(Some(v))).sum()).unwrap_or(0.0)
}

fn opts(projects_enabled: bool) -> NormalizeOptions {
    NormalizeOptions { projects_enabled, ..Default::default() }
}

#[test]
fn session_titles_and_kinds() {
    let p = normalize_period(&json!({ "sessions": {
        "codex:review": { "client": "codex", "sessionId": "review", "totalTokens": 10,
            "title": "  Review   the change  ", "sessionKind": "background-review" },
        "codex:unknown": { "client": "codex", "sessionId": "unknown", "totalTokens": 5,
            "title": "x".repeat(200), "sessionKind": "untrusted-kind" } } }));
    assert_eq!(p["sessions"]["codex:review"]["title"], "Review the change");
    assert_eq!(p["sessions"]["codex:review"]["sessionKind"], "background-review");
    assert_eq!(p["sessions"]["codex:unknown"]["title"].as_str().map(|s| s.chars().count()), Some(160));
    assert_eq!(p["sessions"]["codex:unknown"]["sessionKind"], "");
}

#[test]
fn parent_links_merge_first_wins() {
    let p = normalize_period(&json!({ "sessions": {
        "codex:child": { "client": "codex", "sessionId": "child", "totalTokens": 10, "parentSessionId": " parent " },
        "codex:self": { "client": "codex", "sessionId": "self", "totalTokens": 5, "parentSessionId": "self" },
        "codex:top": { "client": "codex", "sessionId": "top", "totalTokens": 5 } } }));
    assert_eq!(p["sessions"]["codex:child"]["parentSessionId"], "parent");
    assert!(p["sessions"]["codex:self"].get("parentSessionId").is_none());
    assert!(p["sessions"]["codex:top"].get("parentSessionId").is_none());
    let merged = merge_periods([
        &json!({ "sessions": { "codex:child": { "client": "codex", "sessionId": "child", "totalTokens": 1 } } }),
        &p,
        &json!({ "sessions": { "codex:child": { "client": "codex", "sessionId": "child", "totalTokens": 2, "parentSessionId": "other" } } }),
    ]);
    assert_eq!(merged["sessions"]["codex:child"]["parentSessionId"], "parent");
    assert_eq!(merged["sessions"]["codex:child"]["totalTokens"], 13);
}

#[test]
fn unpriced_maps_stay_within_allowances() {
    let p = normalize_period(&json!({ "totalTokens": 50, "unpricedTokens": 50,
        "clientUnpricedTokens": { "codex": 20, "claude": 30 },
        "modelUnpricedTokens": { "model-a": 40, "model-b": 40 },
        "clientModelUnpricedTokens": { "codex": { "model-a": 15, "model-b": 15 }, "claude": { "model-c": 30 } } }));
    let unpriced = num(&p, "unpricedTokens");
    assert_eq!(total(&p["clientUnpricedTokens"]), unpriced);
    assert_eq!(total(&p["modelUnpricedTokens"]), unpriced);
    let cm: f64 = p["clientModelUnpricedTokens"].as_object().expect("map").values().map(total).sum();
    assert_eq!(cm, unpriced);
    for (client, models) in p["clientModelUnpricedTokens"].as_object().expect("map") {
        assert!(total(models) <= as_number(p["clientUnpricedTokens"].get(client)));
    }
    assert_eq!(normalize_period(&p), p);
    let merged = merge_periods([&p, &p]);
    assert_eq!(merged["unpricedTokens"], 100);
    assert_eq!(total(&merged["clientUnpricedTokens"]), 100.0);
    assert_eq!(total(&merged["modelUnpricedTokens"]), 100.0);
}

#[test]
fn tokscale_rows_group_by_client_and_partition_exactly() {
    let p = extract_usage_from_tokscale(&json!([
        { "client": "Hermes", "model": "claude-3-5-sonnet", "totalTokens": 100, "costUsd": 1.25 },
        { "client": "Codex", "model": "gpt-5", "totalTokens": 50, "costUsd": 0.25 }
    ]));
    assert_eq!(p["models"]["claude-3-5-sonnet"], 100);
    assert_eq!(p["clientModels"]["hermes"]["claude-3-5-sonnet"], 100);
    assert_eq!(p["clientModelCosts"]["hermes"]["claude-3-5-sonnet"], 1.25);
    assert_eq!(p["clientModels"]["codex"]["gpt-5"], 50);

    let json = json!({ "entries": [
        { "client": "Claude", "sessionId": "c1", "model": "shared", "totalTokens": 10, "cacheRead": 4, "cacheWrite": 2, "output": 3, "costUsd": 0.1 },
        { "client": "Codex", "sessionId": "x1", "model": "shared", "totalTokens": 20, "cacheRead": 8, "cacheWrite": 1, "output": 5, "costUsd": 0.2 }
    ] });
    let (period, by) = extract_usage_bundle_from_tokscale(&json);
    assert_eq!(by["claude"]["totalTokens"], 10);
    assert_eq!(by["claude"]["modelCacheReads"]["shared"], 4);
    assert_eq!(by["codex"]["modelCacheWrites"]["shared"], 1);
    let merged = merge_periods([&by["claude"], &by["codex"]]);
    assert_eq!(merged["totalTokens"], period["totalTokens"]);
    assert_eq!(merged["sessions"], period["sessions"]);
    assert_eq!(merged["clientModels"], period["clientModels"]);
    assert!((num(&merged, "costUsd") - num(&period, "costUsd")).abs() < 1e-12);

    let (period, by) = extract_usage_bundle_from_tokscale(
        &json!({ "entries": [{ "model": "unknown", "totalTokens": 7, "costUsd": 0.07 }] }),
    );
    assert_eq!(by[UNATTRIBUTED_USAGE_CLIENT]["totalTokens"], 7);
    assert_eq!(period["totalTokens"], 7);
    let fallback = extract_usage_from_tokscale(&json!({ "totalTokens": 9 }));
    assert_eq!(fallback["unclassifiedTokens"], 9);
    assert_eq!(fallback["capabilities"]["tokenComponents"], false);
}

#[test]
fn cursor_default_maps_to_cursor_auto_only_for_cursor() {
    let p = extract_usage_from_tokscale(&json!({ "groupBy": "client,session,model", "entries": [
        { "client": "Cursor", "sessionId": "c-default", "model": "default", "provider": "cursor", "input": 1, "output": 2, "cost": 0.01 },
        { "client": "Cursor", "sessionId": "c-auto", "model": "auto", "provider": "cursor", "input": 3, "output": 4, "cost": 0.02 },
        { "client": "claude", "sessionId": "x-default", "model": "default", "provider": "anthropic", "input": 5, "output": 6, "cost": 0.03 }
    ] }));
    assert_eq!(p["sessions"]["cursor:c-default"]["models"]["cursor-auto"], 3);
    assert!(p["sessions"]["cursor:c-default"]["models"].get("default").is_none());
    assert_eq!(p["sessions"]["cursor:c-auto"]["models"]["cursor-auto"], 7);
    assert_eq!(p["sessions"]["claude:x-default"]["models"]["default"], 11);
    assert_eq!(p["models"]["cursor-auto"], 10);
    assert_eq!(p["models"]["default"], 11);
}

#[test]
fn renamed_global_models_reconcile() {
    let old = json!({ "totalTokens": 10, "clients": { "cursor": 7, "claude": 3 }, "models": { "default": 10 },
        "modelCosts": { "default": 1 }, "modelCacheReads": { "default": 4 }, "modelOutputs": { "default": 6 },
        "clientModels": { "cursor": { "default": 7 }, "claude": { "default": 3 } },
        "clientModelCosts": { "cursor": { "default": 0.7 }, "claude": { "default": 0.3 } } });
    let mixed = normalize_period(&old);
    assert_eq!(mixed["models"], json!({ "default": 3, "cursor-auto": 7 }));
    assert_eq!(mixed["modelCosts"]["cursor-auto"], 0.7);
    assert!((num(&mixed["modelCosts"], "default") - 0.3).abs() < 1e-9);
    assert_eq!(mixed["modelUnclassifiedTokens"]["default"], 3);
    assert_eq!(mixed["modelUnclassifiedTokens"]["cursor-auto"], 7);
    assert_eq!(mixed["capabilities"]["tokenComponents"], false);
    assert_eq!(normalize_period(&mixed), mixed);

    let mut cursor_only = old.clone();
    for (k, v) in json!({ "totalTokens": 7, "unpricedTokens": 4, "clients": { "cursor": 7 }, "models": { "default": 7 },
        "modelCosts": { "default": 0.7 }, "clientUnpricedTokens": { "cursor": 4 }, "modelUnpricedTokens": { "default": 4 },
        "clientModelUnpricedTokens": { "cursor": { "default": 4 } }, "clientModels": { "cursor": { "default": 7 } },
        "clientModelCosts": { "cursor": { "default": 0.7 } } }).as_object().expect("obj") {
        cursor_only[k] = v.clone();
    }
    let c = normalize_period(&cursor_only);
    assert!(c["models"].get("default").is_none());
    assert_eq!(c["modelCacheReads"]["cursor-auto"], 4);
    assert_eq!(c["modelOutputs"]["cursor-auto"], 6);
    assert_eq!(c["modelUnpricedTokens"]["cursor-auto"], 4);
    assert_eq!(c["clientModelUnpricedTokens"]["cursor"]["cursor-auto"], 4);
    assert_eq!(normalize_period(&c), c);

    let raw = "gemini-pro-orchestrator-neon";
    let model = "gemini-4-neon";
    let p = normalize_period(
        &json!({ "timedTokens": 140, "timedOutputTokens": 25, "timedDurationMs": 1000, "outputTokens": 25,
        "modelThroughput": { raw: { "timedTokens": 100, "timedOutputTokens": 20, "timedDurationMs": 600 },
            model: { "timedTokens": 40, "timedOutputTokens": 5, "timedDurationMs": 400 } },
        "totalTokens": 140, "models": { raw: 100, model: 40 }, "modelCosts": { raw: 1, model: 0.4 },
        "modelOutputs": { raw: 20, model: 5 }, "clientModels": { "antigravity-cli": { raw: 100, model: 40 } },
        "clientModelCosts": { "antigravity-cli": { raw: 1, model: 0.4 } },
        "sessions": { "antigravity:s": { "client": "antigravity", "sessionId": "s", "totalTokens": 140, "models": { raw: 100, model: 40 } } } }),
    );
    assert_eq!(p["models"], json!({ model: 140 }));
    assert_eq!(p["modelOutputs"][model], 25);
    assert_eq!(p["modelCosts"][model], 1.4);
    assert_eq!(p["clientModels"]["antigravity"][model], 140);
    assert_eq!(p["sessions"]["antigravity:s"]["models"][model], 140);
    assert_eq!(
        p["modelThroughput"],
        json!({ model: { "timedTokens": 140, "timedOutputTokens": 25, "timedDurationMs": 1000 } })
    );

    let timing = json!({ "timedTokens": 100, "timedOutputTokens": 10, "timedDurationMs": 600 });
    let shared = normalize_period(&json!({ "timedTokens": 100, "timedOutputTokens": 10, "timedDurationMs": 600,
        "totalTokens": 100, "outputTokens": 10, "models": { raw: 100 }, "modelThroughput": { raw: timing },
        "clientModels": { "antigravity": { raw: 60 }, "codex": { raw: 40 } } }));
    assert!(shared.get("modelThroughput").is_none());
    assert_eq!(shared["timedDurationMs"], 600);
}

#[test]
fn shared_route_unpriced_tokens_move_to_canonical() {
    let raw = "gemini-pro-orchestrator-neon";
    let canonical = "gemini-4-neon";
    for (old, anti) in [(100, 60), (45, 15), (30, 0)] {
        let mut anti_map = serde_json::Map::new();
        if anti > 0 {
            anti_map.insert(raw.into(), json!(anti));
        }
        anti_map.insert(canonical.into(), json!(5));
        let p = normalize_period(&json!({ "totalTokens": 110, "models": { raw: 100, canonical: 10 },
            "clientModels": { "antigravity": { raw: 60, canonical: 10 }, "codex": { raw: 40 } },
            "unpricedTokens": old + 5, "modelUnpricedTokens": { raw: old, canonical: 5 },
            "clientModelUnpricedTokens": { "antigravity": anti_map, "codex": { raw: old - anti } } }));
        assert_eq!(p["modelUnpricedTokens"][raw], old - anti);
        assert_eq!(p["modelUnpricedTokens"][canonical], anti + 5);
        assert_eq!(normalize_period(&p)["modelUnpricedTokens"], p["modelUnpricedTokens"]);
    }
    for (unpriced, expected_raw) in [(30, 30), (75, 40)] {
        let p = normalize_period(&json!({ "totalTokens": 100, "models": { raw: 100 },
            "clientModels": { "antigravity": { raw: 60 }, "codex": { raw: 40 } },
            "unpricedTokens": unpriced, "modelUnpricedTokens": { raw: unpriced } }));
        assert_eq!(p["modelUnpricedTokens"][raw], expected_raw);
        assert_eq!(as_number(p["modelUnpricedTokens"].get(canonical)), (unpriced - expected_raw) as f64);
    }
}

#[test]
fn normalization_is_idempotent() {
    let legacy = json!({
        "total_tokens": 1000.6, "cost_usd": 1.25, "cache_read_tokens": 400, "cache_write_tokens": 100,
        "output_tokens": 300, "unclassified_tokens": 101, "timed_tokens": 200, "timed_output_tokens": 900,
        "timed_duration_ms": 4000, "clients": { "Claude Code": 600, "codex": 400.4, "": 5 },
        "clientCacheReads": { "Claude Code": 300 }, "clientOutputs": { "codex": 150 },
        "clientCosts": { "Claude Code": 1, "codex": 0.25 }, "models": { "GPT-5": 400, "claude-sonnet-4": 600 },
        "modelCacheReads": { "claude-sonnet-4": 300 }, "modelCosts": { "GPT-5": 0.25 },
        "clientModels": { "codex": { "GPT-5": 400 } }, "clientModelCosts": { "codex": { "GPT-5": 0.25 } },
        "projects": { "/work/app": { "label": " app ", "tokens": 700, "costUsd": 1, "clients": { "codex": 400 } } },
        "sessions": {
            "codex:live": { "client": "codex", "session_id": "live", "total_tokens": 400, "input_tokens": 100,
                "output_tokens": 150, "cache_read_tokens": 150, "cost_usd": 0.25, "startedAt": "2026-05-30T00:00:00Z",
                "lastUsedAt": "2026-05-30T01:00:00Z", "contextTokens": 50000, "contextWindow": 200000, "turnEnded": true,
                "projectLabel": "app", "title": "  Fix   the build  ", "models": { "GPT-5": 400 }, "providers": { "OpenAI": 400 } },
            "claude:gone": { "client": "Claude Code", "sessionId": "gone", "totalTokens": 600, "archived": true,
                "turnEnded": false, "projectLabel": "app" },
            "claude:gone-again": { "client": "claude", "sessionId": "gone", "totalTokens": 1, "deleted": true }
        }
    });
    let aggregate_only = json!({ "totalTokens": 50, "costUsd": 0.1, "unclassifiedTokens": 50,
        "capabilities": { "tokenComponents": false, "throughput": false } });
    for input in [&legacy, &aggregate_only, &Value::Null] {
        for o in [NormalizeOptions::default(), opts(true), opts(false)] {
            let once = normalize_period_with(input, o);
            assert_eq!(normalize_period_with(&once, o), once);
            assert_eq!(normalize_period(&once), once);
        }
    }
    let once = normalize_period(&legacy);
    assert_eq!(once["capabilities"]["tokenComponents"], false);
    assert_eq!(once["capabilities"]["throughput"], true);
    assert_eq!(once["timedOutputTokens"], 300);
    assert!(once["models"].get("gpt-5").is_some());
    assert_eq!(once["sessions"]["codex:live"]["title"], "Fix the build");
    assert_eq!(once["sessions"]["codex:live"]["providers"]["openai"], 400);
    assert_eq!(once["sessions"]["claude:gone"]["archived"], true);
    assert!(!once["projects"].as_object().expect("projects").is_empty());
    assert!(normalize_period_with(&legacy, opts(false))["projects"].as_object().expect("p").is_empty());
}

#[test]
fn live_activity_rules() {
    let now = 1_800_000_000_000;
    let at = |ms: i64| iso(ms);
    let prev = json!({ "state": "running", "observedAt": at(now - 10_000) });
    assert!(can_replace_live_activity(Some(&prev), &json!({ "observedAt": at(now - 5_000) }), now));
    assert!(!can_replace_live_activity(Some(&prev), &json!({ "observedAt": at(now - 20_000) }), now));
    assert!(
        !can_replace_live_activity(None, &json!({ "observedAt": at(now + 1) }), now),
        "future readings are refused"
    );
    assert_eq!(normalize_live_activity(Some(&json!({ "state": "bogus", "observedAt": at(now) }))), None);
    let period = json!({ "sessionActivity": { "codex:s": { "state": "waiting", "observedAt": at(now - 1000) } } });
    let s = session_with_activity(&period, "codex:s", &json!({ "client": "codex", "sessionId": "s" }), now);
    assert_eq!(s["liveActivity"]["state"], "waiting");
    let other = session_with_activity(&period, "codex:s", &json!({ "client": "cursor", "sessionId": "s" }), now);
    assert!(other.get("liveActivity").is_none());
    assert_eq!(normalize_reasoning_effort(Some(&json!(" high "))), json!("high"));
    assert_eq!(normalize_reasoning_effort(Some(&json!("unknown"))), Value::Null);
}
