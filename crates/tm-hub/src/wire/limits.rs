//! Device limits on the Hub — upstream `src/shared/limits/core.js`
//! (`normalizeLimitsSummary`, `aggregateLimits`, `projectLimitPlanLabels`)
//! and `mergeDeviceLimits` from `usage.js`.
//!
//! Provider rows stay JSON: the Hub normalizes the identity/status/freshness
//! fields its aggregation reads and passes the reading itself through.
//! Provider-specific aggregation policies (OpenCode component merge, Qoder
//! portable aliases, MiniMax/Muse lanes, Codex transient windows) use the
//! catalog defaults here.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::json::{Obj, iso_from_ms, js_string, num, truthy};
use super::usage::stale_after_for_sync_upload;

const DEFAULT_LIMITS_REFRESH_MS: f64 = 300_000.0;
const VALID_STATUSES: [&str; 8] =
    ["ok", "disabled", "notConfigured", "unauthorized", "rateLimited", "sourceRateLimited", "unavailable", "error"];
const VALID_SOURCES: [&str; 6] = ["oauth", "cli", "web", "rpc", "local", "api"];
const VALID_SOURCE_DETAILS: [&str; 5] = ["app", "cli", "ide", "managed", "unknown"];
const WINDOW_ORDER: [&str; 4] = ["session", "daily", "weekly", "billing"];
const GUI_SECRET_PROVIDERS: [&str; 4] = ["copilot", "deepseek", "factory", "minimax"];

fn number_or_null(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(n)) if n.as_f64().is_some_and(f64::is_finite) => num(n.as_f64().unwrap_or(0.0)),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            s.replace(['%', ',', '$'], "").trim().parse::<f64>().ok().filter(|f| f.is_finite()).map_or(Value::Null, num)
        }
        _ => Value::Null,
    }
}

/// limits/core.js `normalizeIsoTimestamp`: `null` when missing/invalid;
/// numbers below 2e10 are seconds.
fn limits_iso(value: Option<&Value>) -> Value {
    let ms = match value {
        None | Some(Value::Null) => return Value::Null,
        Some(Value::String(s)) if s.is_empty() => return Value::Null,
        Some(Value::Number(n)) => match n.as_f64().filter(|f| f.is_finite()) {
            Some(f) if f < 20_000_000_000.0 => Some((f * 1000.0) as i64),
            Some(f) => Some(f as i64),
            None => None,
        },
        Some(other) => super::json::parse_ms(other),
    };
    ms.map_or(Value::Null, |ms| json!(iso_from_ms(ms)))
}

fn window_rank(provider: &str, window: &Value) -> usize {
    let kind = window.get("kind").and_then(Value::as_str).unwrap_or("");
    let order = WINDOW_ORDER.iter().position(|k| *k == kind).unwrap_or(usize::MAX / 2);
    if provider == "codex" && window.get("additional") == Some(&Value::Bool(true)) { order + 4 } else { order }
}

/// `normalizeLimitProvider` (identity, status and freshness fields).
fn normalize_limit_provider(input: &Value) -> Option<Value> {
    let o = input.as_object()?;
    if o.get("removed") == Some(&Value::Bool(true)) {
        return None;
    }
    let provider = tm_core::limits::model::normalize_provider_id(&js_string(o.get("provider")))?;
    let mut out = Map::new();
    out.insert("provider".into(), json!(provider));
    let skip = [
        "provider",
        "accountKey",
        "status",
        "source",
        "sourceDetail",
        "updatedAt",
        "checkedAt",
        "windows",
        "balanceUsd",
        "removed",
    ];
    out.insert("accountKey".into(), json!(js_string(o.get("accountKey"))));
    for (key, value) in o {
        if !skip.contains(&key.as_str()) {
            out.insert(key.clone(), value.clone());
        }
    }
    for key in ["accountLabel", "planLabel", "accountName", "accountEmail", "workspaceKind"] {
        let v = out.get(key).map(|v| js_string(Some(v)).trim().to_string()).unwrap_or_default();
        let v = if key == "accountEmail" { v.to_lowercase() } else { v };
        out.insert(key.into(), json!(v));
    }
    let status = js_string(o.get("status")).trim().to_string();
    out.insert("status".into(), json!(if VALID_STATUSES.contains(&status.as_str()) { status } else { "error".into() }));
    let source = js_string(o.get("source")).trim().to_lowercase();
    out.insert("source".into(), json!(if VALID_SOURCES.contains(&source.as_str()) { source } else { String::new() }));
    let detail = js_string(o.get("sourceDetail").or(o.get("source_detail"))).trim().to_lowercase();
    out.insert(
        "sourceDetail".into(),
        json!(if VALID_SOURCE_DETAILS.contains(&detail.as_str()) { detail } else { String::new() }),
    );
    let updated = limits_iso(o.get("updatedAt"));
    out.insert("updatedAt".into(), if updated.is_null() { limits_iso(o.get("checkedAt")) } else { updated });
    let mut windows: Vec<Value> =
        o.get("windows").and_then(Value::as_array).into_iter().flatten().filter(|w| w.is_object()).cloned().collect();
    windows.sort_by_key(|w| window_rank(&provider, w));
    let balance = o.get("balance").filter(|b| b.is_object()).cloned().unwrap_or(Value::Null);
    if let Some(amount) = balance.get("amount").filter(|a| a.as_f64().is_some())
        && !windows.iter().any(|w| w.get("metric").and_then(Value::as_str) == Some("credits"))
    {
        let mut w = json!({"kind": "billing", "metric": "credits", "label": "Balance", "remaining": amount});
        if let Some(currency) = balance.get("currency").and_then(Value::as_str) {
            w["currency"] = json!(currency);
        }
        windows.push(w);
    }
    out.insert("windows".into(), Value::Array(windows));
    out.insert("balanceUsd".into(), number_or_null(o.get("balanceUsd")));
    out.insert("balance".into(), balance);
    Some(Value::Object(out))
}

/// `normalizeLimitsSummary`
pub fn normalize_limits_summary(input: Option<&Value>) -> Value {
    let empty = Map::new();
    let source = input.and_then(Value::as_object).unwrap_or(&empty);
    let providers: Vec<Value> = source
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(normalize_limit_provider)
        .collect();
    let listed: Vec<String> = source
        .get("multiAccountProviders")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let multi: Vec<&str> =
        tm_core::limits::catalog::provider_ids().filter(|id| listed.iter().any(|l| l == id)).collect();
    let mut out = Map::new();
    if !multi.is_empty() {
        out.insert("multiAccountProviders".into(), json!(multi));
    }
    out.insert("updatedAt".into(), limits_iso(source.get("updatedAt")));
    let refresh = super::json::as_number_or(source.get("refreshMs"), 0.0);
    out.insert("refreshMs".into(), num(if refresh > 0.0 { refresh.round() } else { DEFAULT_LIMITS_REFRESH_MS }));
    out.insert("providers".into(), Value::Array(providers));
    Value::Object(out)
}

fn s<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

fn is_configured(row: &Value) -> bool {
    !s(row, "accountKey").is_empty() && !matches!(s(row, "status"), "notConfigured" | "disabled")
}

fn keep_existing_gui_secret(existing: &Value, incoming: &Value, existing_meta: &Obj, incoming_meta: &Obj) -> bool {
    if !GUI_SECRET_PROVIDERS.contains(&s(incoming, "provider"))
        || s(incoming, "status") != "notConfigured"
        || !is_configured(existing)
    {
        return false;
    }
    let existing_runtime = js_string(existing_meta.get("agentRuntime")).trim().to_string();
    let incoming_runtime = js_string(incoming_meta.get("agentRuntime")).trim().to_string();
    if s(incoming, "provider") == "copilot" && s(existing, "sourceDetail") == "managed" {
        return incoming_runtime == "headless-agent";
    }
    !existing_runtime.is_empty() && !incoming_runtime.is_empty() && existing_runtime != incoming_runtime
}

/// `mergeDeviceLimits`: credential-less runtimes keep GUI-managed accounts.
pub fn merge_device_limits(existing_meta: &Obj, incoming_meta: &Obj) -> Value {
    let existing = normalize_limits_summary(existing_meta.get("limits"));
    let incoming = normalize_limits_summary(incoming_meta.get("limits"));
    let incoming_rows = incoming["providers"].as_array().cloned().unwrap_or_default();
    if incoming_rows.is_empty() {
        return incoming;
    }
    let existing_rows = existing["providers"].as_array().cloned().unwrap_or_default();
    let accounts: Vec<String> = incoming_rows
        .iter()
        .filter(|p| !s(p, "accountKey").is_empty())
        .map(|p| format!("{}:{}", s(p, "provider"), s(p, "accountKey")))
        .collect();
    let mut retained_providers: Vec<String> = Vec::new();
    let mut providers = Vec::new();
    for provider in &incoming_rows {
        let id = s(provider, "provider");
        if GUI_SECRET_PROVIDERS.contains(&id) && s(provider, "status") == "notConfigured" {
            if retained_providers.iter().any(|p| p == id) {
                continue;
            }
            let retained: Vec<Value> = existing_rows
                .iter()
                .filter(|e| {
                    s(e, "provider") == id
                        && !accounts.contains(&format!("{}:{}", s(e, "provider"), s(e, "accountKey")))
                        && keep_existing_gui_secret(e, provider, existing_meta, incoming_meta)
                })
                .cloned()
                .collect();
            if retained.is_empty() {
                providers.push(provider.clone());
            } else {
                retained_providers.push(id.to_string());
                providers.extend(retained);
            }
            continue;
        }
        providers.push(provider.clone());
    }
    let mut multi: Vec<Value> =
        incoming.get("multiAccountProviders").and_then(Value::as_array).cloned().unwrap_or_default();
    for id in existing.get("multiAccountProviders").and_then(Value::as_array).into_iter().flatten() {
        if retained_providers.iter().any(|p| Some(p.as_str()) == id.as_str()) {
            multi.push(id.clone());
        }
    }
    let mut summary = incoming.as_object().cloned().unwrap_or_default();
    summary.insert("multiAccountProviders".into(), Value::Array(multi));
    summary.insert("providers".into(), Value::Array(providers));
    normalize_limits_summary(Some(&Value::Object(summary)))
}

fn status_rank(status: &str) -> i32 {
    match status {
        "ok" => 3,
        "rateLimited" => 2,
        "sourceRateLimited" | "unauthorized" | "unavailable" | "error" => 1,
        _ => 0,
    }
}

fn ts(value: Option<&Value>) -> i64 {
    value.and_then(Value::as_str).and_then(super::json::parse_ms_text).unwrap_or(0)
}

fn is_provider_stale(provider: &Value, summary: &Value, device: &Value, stale_after_ms: i64, now: i64) -> bool {
    if device.get("stale") == Some(&Value::Bool(true)) {
        return true;
    }
    let updated = {
        let p = ts(provider.get("updatedAt"));
        if p != 0 { p } else { ts(summary.get("updatedAt")) }
    };
    if updated == 0 {
        return false;
    }
    let refresh = summary.get("refreshMs").and_then(Value::as_f64).unwrap_or(DEFAULT_LIMITS_REFRESH_MS) as i64;
    let threshold = (refresh * 2).max(stale_after_for_sync_upload(device.get("syncUploadIntervalMs"), stale_after_ms));
    threshold > 0 && now - updated > threshold
}

fn aggregate_key(row: &Value) -> String {
    let key = s(row, "accountKey");
    format!("{}:{}", s(row, "provider"), if key.is_empty() { s(row, "status") } else { key })
}

fn portable(provider: &str) -> bool {
    tm_core::limits::catalog::catalog_entry(provider).is_some_and(|e| e.portable_account_key)
}

fn collapse_key(row: &Value, multi_account: bool) -> String {
    if multi_account && !s(row, "accountKey").is_empty() {
        return aggregate_key(row);
    }
    if portable(s(row, "provider")) && is_configured(row) {
        return aggregate_key(row);
    }
    s(row, "provider").to_string()
}

fn window_count_rank(row: &Value) -> i32 {
    let count = row.get("windows").and_then(Value::as_array).map_or(0, Vec::len);
    i32::from(s(row, "provider") == "codex" && count > 0)
}

fn better<'a>(current: &'a Value, candidate: &'a Value) -> bool {
    let cs = current.get("stale") == Some(&Value::Bool(true));
    let ns = candidate.get("stale") == Some(&Value::Bool(true));
    if cs != ns {
        return cs;
    }
    let diff = status_rank(s(candidate, "status")) - status_rank(s(current, "status"));
    if diff != 0 {
        return diff > 0;
    }
    let wdiff = window_count_rank(candidate) - window_count_rank(current);
    if wdiff != 0 {
        return wdiff > 0;
    }
    ts(candidate.get("updatedAt")) >= ts(current.get("updatedAt"))
}

fn carry_balance(winner: Value, loser: &Value) -> Value {
    let has = |v: &Value| v.get("balance").is_some_and(|b| truthy(Some(b)));
    if has(&winner) || !has(loser) || loser.get("stale") == Some(&Value::Bool(true)) {
        return winner;
    }
    let mut out = winner;
    let credits = loser
        .get("windows")
        .and_then(Value::as_array)
        .and_then(|w| w.iter().find(|w| s(w, "metric") == "credits"))
        .cloned();
    let winner_has_credits =
        out.get("windows").and_then(Value::as_array).is_some_and(|w| w.iter().any(|w| s(w, "metric") == "credits"));
    if let Some(credits) = credits
        && !winner_has_credits
        && let Some(windows) = out.get_mut("windows").and_then(Value::as_array_mut)
    {
        windows.push(credits);
    }
    out["balance"] = loser["balance"].clone();
    out
}

fn pick_better(current: Option<Value>, candidate: Value, multi_account: bool) -> Value {
    let Some(current) = current else { return candidate };
    let (winner, loser) = if better(&current, &candidate) { (candidate, current) } else { (current, candidate) };
    if multi_account && s(&winner, "accountKey") != s(&loser, "accountKey") {
        return winner;
    }
    carry_balance(winner, &loser)
}

fn has_quota_reading(row: &Value) -> bool {
    row.get("windows").and_then(Value::as_array).is_some_and(|w| !w.is_empty())
        || !row.get("balanceUsd").is_none_or(Value::is_null)
}

/// `aggregateLimits` over the aggregate's device rows.
pub fn aggregate_limits(devices: &[Value], stale_after_ms: i64, now: i64) -> Value {
    let summaries: Vec<Value> = devices.iter().map(|d| normalize_limits_summary(d.get("limits"))).collect();
    let multi: Vec<String> = summaries
        .iter()
        .flat_map(|s| s.get("multiAccountProviders").and_then(Value::as_array).cloned().unwrap_or_default())
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let is_multi = |p: &str| multi.iter().any(|m| m == p);
    let mut observations: Vec<Value> = Vec::new();
    let mut stale_quota_by_lane: IndexMap<String, Vec<Value>> = IndexMap::new();
    for (device, summary) in devices.iter().zip(&summaries) {
        for provider in summary["providers"].as_array().into_iter().flatten() {
            let mut candidate = provider.clone();
            candidate["sourceDeviceId"] = json!(js_string(device.get("deviceId")));
            candidate["stale"] = json!(is_provider_stale(provider, summary, device, stale_after_ms, now));
            if candidate["stale"] == true
                && !s(&candidate, "sourceDeviceId").is_empty()
                && has_quota_reading(&candidate)
                && matches!(s(&candidate, "status"), "ok" | "rateLimited")
            {
                stale_quota_by_lane.entry(s(&candidate, "provider").to_string()).or_default().push(candidate.clone());
            }
            observations.push(candidate);
        }
    }
    let mut configured_providers: Vec<String> = Vec::new();
    let mut fresh_configured: Vec<String> = Vec::new();
    let mut fresh_observed: Vec<String> = Vec::new();
    let mut candidates_by_key: IndexMap<String, Vec<Value>> = IndexMap::new();
    for candidate in observations {
        let lane = s(&candidate, "provider").to_string();
        let setup_only =
            matches!(s(&candidate, "status"), "notConfigured" | "disabled") && !has_quota_reading(&candidate);
        let other_quota: Vec<&Value> = if setup_only && !s(&candidate, "sourceDeviceId").is_empty() {
            stale_quota_by_lane
                .get(&lane)
                .into_iter()
                .flatten()
                .filter(|r| s(r, "sourceDeviceId") != s(&candidate, "sourceDeviceId"))
                .collect()
        } else {
            Vec::new()
        };
        let key = aggregate_key(&candidate);
        if !other_quota.is_empty() {
            let multi_account = is_multi(&lane);
            let ck = collapse_key(&candidate, multi_account);
            if s(&candidate, "accountKey").is_empty()
                || other_quota.iter().any(|r| aggregate_key(r) == key || collapse_key(r, multi_account) == ck)
            {
                continue;
            }
        }
        let configured = is_configured(&candidate);
        if configured {
            configured_providers.push(lane.clone());
        }
        if candidate["stale"] != true && other_quota.is_empty() {
            fresh_observed.push(lane.clone());
            if configured {
                fresh_configured.push(lane.clone());
            }
        }
        candidates_by_key.entry(key).or_default().push(candidate);
    }
    let mut by_key: Vec<Value> = Vec::new();
    for (_, candidates) in candidates_by_key {
        let mut best: Option<Value> = None;
        for candidate in candidates {
            let multi_account = is_multi(s(&candidate, "provider"));
            best = Some(pick_better(best, candidate, multi_account));
        }
        by_key.extend(best);
    }
    let mut by_provider: IndexMap<String, Value> = IndexMap::new();
    for candidate in by_key {
        let provider = s(&candidate, "provider").to_string();
        let multi_account = is_multi(&provider);
        let known_account = !s(&candidate, "accountKey").is_empty() && multi_account;
        if multi_account && s(&candidate, "accountKey").is_empty() && configured_providers.contains(&provider) {
            continue;
        }
        let has_fresh = fresh_observed.contains(&provider);
        if !known_account && candidate["stale"] == true && has_fresh {
            continue;
        }
        let configured_set = if has_fresh { &fresh_configured } else { &configured_providers };
        if !known_account && !is_configured(&candidate) && configured_set.contains(&provider) {
            continue;
        }
        let ck = collapse_key(&candidate, multi_account);
        let current = by_provider.shift_remove(&ck);
        by_provider.insert(ck, pick_better(current, candidate, multi_account));
    }
    let label = |r: &Value| -> String {
        for key in ["accountEmail", "accountName", "accountLabel", "accountKey"] {
            let v = s(r, key);
            if !v.is_empty() {
                return v.to_string();
            }
        }
        String::new()
    };
    let mut providers: Vec<Value> = by_provider.into_values().collect();
    providers.sort_by(|a, b| {
        tm_core::projects::locale_cmp(s(a, "provider"), s(b, "provider"))
            .then_with(|| tm_core::projects::locale_cmp(&label(a), &label(b)))
    });
    json!({"updatedAt": iso_from_ms(now), "providers": providers})
}

/// `projectLimitPlanLabels`: the shared Antigravity plan labels on read.
pub fn project_limit_plan_labels(snapshot: &mut Value, presentation: Option<&Value>) {
    let Some(labels) = presentation.and_then(|p| p.pointer("/antigravity/planLabels")).and_then(Value::as_object)
    else {
        return;
    };
    let apply = |record: &mut Value| {
        for row in record.pointer_mut("/limits/providers").and_then(Value::as_array_mut).into_iter().flatten() {
            if s(row, "provider") != "antigravity" || s(row, "source") != "cli" {
                continue;
            }
            if let Some(label) = labels.get(s(row, "accountKey")) {
                row["planLabel"] = label.clone();
            }
        }
    };
    apply(snapshot);
    for device in snapshot.get_mut("devices").and_then(Value::as_array_mut).into_iter().flatten() {
        apply(device);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, providers: Value) -> Value {
        json!({"deviceId": id, "stale": false, "limits": normalize_limits_summary(Some(&json!({"providers": providers})))})
    }

    #[test]
    fn freshest_reading_per_account_wins_and_keys_stay_apart() {
        let row = |key: &str, pct: i64, at: &str| json!({"provider": "codex", "accountKey": key, "status": "ok", "updatedAt": at, "windows": [{"kind": "weekly", "remainingPercent": pct}]});
        let a =
            device("mac", json!([row("p", 18, "2026-07-24T10:00:00.000Z"), row("t", 72, "2026-07-24T10:01:00.000Z")]));
        let b =
            device("desk", json!([row("p", 48, "2026-07-24T10:04:00.000Z"), row("t", 82, "2026-07-24T10:05:00.000Z")]));
        let agg = aggregate_limits(&[a, b], 0, super::super::json::parse_ms_text("2026-07-24T10:06:00Z").unwrap());
        let rows = agg["providers"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r["sourceDeviceId"] == "desk"));
    }

    #[test]
    fn removed_control_rows_and_unknown_providers_are_dropped() {
        let summary = normalize_limits_summary(Some(
            &json!({"providers": [{"provider": "nope"}, {"provider": "claude", "accountKey": "k", "removed": true}, {"provider": "Claude", "status": "weird"}]}),
        ));
        let rows = summary["providers"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["status"], "error");
        assert_eq!(summary["refreshMs"], 300000);
    }
}
