//! Device-record merges on ingest — upstream `usage.js`
//! (`mergeDeviceRecord`, `preserveUntrackedClientUsage`,
//! `mergeSyncDeviceRecord`, `restoreDeviceHistory`).
//!
//! The Hub server stores what these return. `existing` is always a record
//! [`normalize_device_record`] already produced (the Hub normalizes on load
//! and on every write), so it is not normalized a second time. Pure: no HTTP.

use serde_json::{Map, Value, json};

use crate::aggregate::normalize_device_record;
use crate::delta::{js_string, truthy};
use crate::history::{coerce_history, history_with_availability};
use crate::limits::merge_device_limits;
use crate::normalize::{
    PeriodState, add_project_into, add_session, add_unpriced_tokens, as_number, canonical_project_key, empty_period,
    iso, js_round, merge_unpriced_maps, normalize_session, project_rollup_from_sessions, timestamp_ms,
};
use crate::payload::{PERIODS, strip_session_text_from_device_record};
use crate::record::{js_number, limits_json};

fn has(value: &Value, key: &str) -> bool {
    value.as_object().is_some_and(|m| m.contains_key(key))
}

fn num(value: &Value, key: &str) -> f64 {
    as_number(value.get(key))
}

fn field(value: &Value, map: &str, key: &str) -> f64 {
    as_number(value.get(map).and_then(|m| m.get(key)))
}

fn add_to(target: &mut Value, key: &str, n: f64) {
    let next = num(target, key) + n;
    target[key] = js_number(next);
}

fn map_add(target: &mut Value, map: &str, key: &str, n: f64) {
    if !target.get(map).is_some_and(Value::is_object) {
        target[map] = json!({});
    }
    add_to(&mut target[map], key, n);
}

fn nested_add(target: &mut Value, map: &str, outer: &str, key: &str, n: f64) {
    if !target.get(map).is_some_and(Value::is_object) {
        target[map] = json!({});
    }
    if !target[map].get(outer).is_some_and(Value::is_object) {
        target[map][outer] = json!({});
    }
    add_to(&mut target[map][outer], key, n);
}

fn copy_if(target: &mut Value, source: &Value, key: &str) {
    if let Some(v) = source.get(key) {
        target[key] = v.clone();
    }
}

fn remove(target: &mut Value, key: &str) {
    if let Some(m) = target.as_object_mut() {
        m.shift_remove(key);
    }
}

/// `recordDate`: `updatedAt || receivedAt` when it parses.
fn record_date(record: &Value) -> Option<i64> {
    let at = record.get("updatedAt").filter(|v| truthy(v)).or_else(|| record.get("receivedAt"));
    at.filter(|v| truthy(v)).map(|v| timestamp_ms(Some(v))).filter(|ms| *ms != 0)
}

fn calendar_day_key(value: &str) -> bool {
    value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

/// `shouldPreservePeriod`: whether the two observations describe the same
/// Today/Month window (All Time always carries over).
fn should_preserve_period(name: &str, existing: &Value, incoming: &Value) -> bool {
    if name == "allTime" {
        return true;
    }
    let (Some(existing_date), Some(incoming_date)) = (record_date(existing), record_date(incoming)) else {
        return false;
    };
    let previous = existing.get("periodWindows").and_then(|w| w.get(name));
    let next = incoming.get("periodWindows").and_then(|w| w.get(name));
    if let (Some(p), Some(n)) = (previous, next)
        && p.get("endsAt") != n.get("endsAt")
    {
        return false;
    }
    let end = previous.or(next).and_then(|w| w.get("endsAt")).filter(|e| truthy(e));
    if end.is_some() && existing_date.max(incoming_date) >= timestamp_ms(end) {
        return false;
    }
    if let (Some(p), Some(n)) = (previous, next) {
        let pk = p.get("key").map(js_string).unwrap_or_default();
        let nk = n.get("key").map(js_string).unwrap_or_default();
        if pk == nk {
            return true;
        }
        // Only two valid, conflicting calendar labels can veto a matching end.
        let valid = |k: &str| calendar_day_key(&if name == "month" { format!("{k}-01") } else { k.to_string() });
        return !valid(&pk) || !valid(&nk);
    }
    let day = |ms: i64| iso(ms).get(..10).unwrap_or_default().to_string();
    match name {
        "today" => day(existing_date) == day(incoming_date),
        "month" => day(existing_date).get(..7) == day(incoming_date).get(..7),
        _ => false,
    }
}

/// `addClientModelUsage`.
fn add_client_model_usage(target: &mut Value, source: &Value, client: &str) {
    let models: Vec<(String, f64)> = source
        .get("clientModels")
        .and_then(|m| m.get(client))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), as_number(Some(v))))
        .collect();
    for (model, tokens) in models {
        map_add(target, "models", &model, tokens);
        nested_add(target, "clientModels", client, &model, tokens);
        // Model component maps are not client x model maps: carry them only
        // when this client owns the whole source model bucket.
        if field(source, "models", &model) == tokens {
            let cache_read = tokens.min(field(source, "modelCacheReads", &model));
            let cache_write = (tokens - cache_read).min(field(source, "modelCacheWrites", &model));
            let output = (tokens - cache_read - cache_write).min(field(source, "modelOutputs", &model));
            let unclassified =
                (tokens - cache_read - cache_write - output).min(field(source, "modelUnclassifiedTokens", &model));
            for (map, n) in [
                ("modelCacheReads", cache_read),
                ("modelCacheWrites", cache_write),
                ("modelOutputs", output),
                ("modelUnclassifiedTokens", unclassified),
            ] {
                if n > 0.0 {
                    map_add(target, map, &model, n);
                }
            }
            if unclassified > 0.0 {
                target["capabilities"]["tokenComponents"] = json!(false);
            }
        } else if tokens > 0.0 {
            map_add(target, "modelUnclassifiedTokens", &model, tokens);
            target["capabilities"]["tokenComponents"] = json!(false);
        }
    }
    let costs: Vec<(String, f64)> = source
        .get("clientModelCosts")
        .and_then(|m| m.get(client))
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(k, v)| (k.clone(), as_number(Some(v))))
        .collect();
    for (model, cost) in costs {
        map_add(target, "modelCosts", &model, cost);
        nested_add(target, "clientModelCosts", client, &model, cost);
    }
}

/// `missingProjectAttribution`.
fn missing_project_attribution(source: Option<&Value>, restored: &Value, clients: &[String]) -> bool {
    for (raw_key, project) in source.and_then(Value::as_object).into_iter().flatten() {
        let label = project.get("label").filter(|v| truthy(v)).map(js_string).unwrap_or_else(|| raw_key.clone());
        let restored = restored.get(canonical_project_key(&label));
        for client in clients {
            let expected = js_round(field(project, "clients", client)).max(0.0);
            let got = restored.map_or(0.0, |p| js_round(field(p, "clients", client)).max(0.0));
            if got < expected {
                return true;
            }
        }
    }
    false
}

/// `preserveUntrackedClientUsage`: usage of clients the producer no longer
/// tracks stays on the Hub for the windows it still describes.
fn preserve_untracked_client_usage(existing: &Value, incoming: &mut Value, tracked: &[String], now_ms: i64) {
    let projects_enabled = incoming.get("projectsEnabled") != Some(&Value::Bool(false));
    for name in PERIODS {
        if !should_preserve_period(name, existing, incoming) {
            continue;
        }
        let source = existing.get("periods").and_then(|p| p.get(name)).cloned().unwrap_or_else(empty_period);
        if !incoming["periods"].get(name).is_some_and(Value::is_object) {
            incoming["periods"][name] = empty_period();
        }
        let target = &mut incoming["periods"][name];
        let mut state = PeriodState::default();
        let mut restored_sessions = Map::new();
        let mut preserved: Vec<String> = Vec::new();
        let clients: Vec<(String, f64)> = source
            .get("clients")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(k, v)| (k.clone(), as_number(Some(v))))
            .collect();
        for (client, tokens) in clients {
            if tracked.contains(&client) || target.get("clients").is_some_and(|c| has(c, &client)) {
                continue;
            }
            let cost = field(&source, "clientCosts", &client);
            add_to(target, "totalTokens", tokens);
            add_to(target, "costUsd", cost);
            target["clients"][&client] = js_number(tokens);
            preserved.push(client.clone());
            if cost > 0.0 {
                target["clientCosts"][&client] = js_number(cost);
            }
            // Restore only this client's explicit missing-price attribution.
            let unpriced = tokens.min(field(&source, "clientUnpricedTokens", &client));
            add_unpriced_tokens(target, &json!({ "unpricedTokens": unpriced }), tokens);
            let mut model_unpriced = Map::new();
            let mut remaining = unpriced;
            for (model, c) in source
                .get("clientModelUnpricedTokens")
                .and_then(|m| m.get(&client))
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
            {
                let owned =
                    as_number(source.get("clientModels").and_then(|m| m.get(&client)).and_then(|m| m.get(model)));
                let retained = remaining.min(owned).min(as_number(Some(c)));
                if retained <= 0.0 {
                    continue;
                }
                model_unpriced.insert(model.clone(), js_number(retained));
                remaining -= retained;
            }
            merge_unpriced_maps(
                target,
                &json!({
                    "clientUnpricedTokens": { client.as_str(): unpriced },
                    "modelUnpricedTokens": model_unpriced.clone(),
                    "clientModelUnpricedTokens": { client.as_str(): model_unpriced },
                }),
            );
            let cache_read = tokens.min(field(&source, "clientCacheReads", &client));
            let cache_write = (tokens - cache_read).min(field(&source, "clientCacheWrites", &client));
            let output = (tokens - cache_read - cache_write).min(field(&source, "clientOutputs", &client));
            let unclassified =
                (tokens - cache_read - cache_write - output).min(field(&source, "clientUnclassifiedTokens", &client));
            add_to(target, "cacheReadTokens", cache_read);
            add_to(target, "cacheWriteTokens", cache_write);
            add_to(target, "outputTokens", output);
            add_to(target, "unclassifiedTokens", unclassified);
            for (map, n) in [
                ("clientCacheReads", cache_read),
                ("clientCacheWrites", cache_write),
                ("clientOutputs", output),
                ("clientUnclassifiedTokens", unclassified),
            ] {
                if n > 0.0 {
                    target[map][&client] = js_number(n);
                }
            }
            if unclassified > 0.0 {
                target["capabilities"]["tokenComponents"] = json!(false);
            }
            add_client_model_usage(target, &source, &client);
            // `addClientSessionUsage`.
            for (key, session) in source.get("sessions").and_then(Value::as_object).into_iter().flatten() {
                if session.get("client").and_then(Value::as_str) != Some(client.as_str()) {
                    continue;
                }
                let mut restored = session.clone();
                if !projects_enabled {
                    restored["projectId"] = json!("");
                    restored["projectLabel"] = json!("");
                }
                add_session(target, &restored, now_ms, &mut state);
                if projects_enabled {
                    restored_sessions.insert(key.clone(), restored);
                }
            }
        }
        if !projects_enabled {
            continue;
        }
        let restored_projects = project_rollup_from_sessions(Some(&Value::Object(restored_sessions)));
        for (key, project) in restored_projects.as_object().into_iter().flatten() {
            add_project_into(&mut target["projects"], key, project);
        }
        let flag = |k: &str| existing.get(k) == Some(&Value::Bool(true));
        if name == "allTime"
            && !preserved.is_empty()
            && (flag("allTimeProjectsIncomplete")
                || flag("allTimeProjectsOmitted")
                || existing.get("projectsEnabled") == Some(&Value::Bool(false))
                || missing_project_attribution(source.get("projects"), &restored_projects, &preserved))
        {
            incoming["allTimeProjectsIncomplete"] = json!(true);
        }
    }
}

/// `mergeDeviceRecord(existing, incoming)`: the stored record after one
/// upload. `existing` is a normalized record (or `None` for a new device).
pub fn merge_device_record(existing: Option<&Value>, incoming: &Value, now_ms: i64) -> Value {
    let has_limits = has(incoming, "limits");
    let has_history = has(incoming, "history");
    let has_tracked = has(incoming, "trackedClients");
    let mut next = normalize_device_record(incoming, now_ms);
    let Some(old) = existing.filter(|e| e.is_object()) else { return next };
    if !has(&next, "deviceKind") {
        copy_if(&mut next, old, "deviceKind");
    }
    if incoming.get("limitsOnly") == Some(&Value::Bool(true)) {
        next["periods"] = old.get("periods").cloned().unwrap_or_else(|| json!({}));
        next["updatedAt"] = old.get("updatedAt").cloned().unwrap_or(Value::Null);
        // Never stamp old counters with the refresh's calendar.
        remove(&mut next, "periodWindows");
        copy_if(&mut next, old, "periodWindows");
        if !has_tracked {
            copy_if(&mut next, old, "trackedClients");
        }
        remove(&mut next, "allTimeTokensUnavailable");
        if old.get("allTimeTokensUnavailable") == Some(&Value::Bool(true)) {
            next["allTimeTokensUnavailable"] = json!(true);
        }
        for key in ["clientStatus", "clientHealth", "wslStatus"] {
            if !has(&next, key) {
                copy_if(&mut next, old, key);
            }
        }
        for key in ["projectsEnabled", "allTimeProjectsOmitted"] {
            copy_if(&mut next, old, key);
        }
        remove(&mut next, "allTimeProjectsRevision");
        if old.get("allTimeProjectsRevision").is_some_and(truthy) {
            copy_if(&mut next, old, "allTimeProjectsRevision");
        }
        for key in ["allTimeProjectsIncomplete", "sessionDetailsOmitted", "periodProjectsOmitted"] {
            copy_if(&mut next, old, key);
        }
        for key in ["historyAvailable", "syncUploadIntervalMs", "osVersion", "osName"] {
            if !has(&next, key) {
                copy_if(&mut next, old, key);
            }
        }
    }
    next["limits"] = if has_limits {
        limits_json(&merge_device_limits(old, &next))
    } else {
        old.get("limits").cloned().unwrap_or_else(|| limits_json(&Default::default()))
    };
    if !has_history {
        copy_if(&mut next, old, "history");
    }
    let available = next.get("historyAvailable").and_then(Value::as_bool);
    if let (Some(incoming_history), Some(previous)) = (next.get("history").cloned(), old.get("history"))
        && available != Some(false)
        && as_number(incoming_history.get("dailyTotalsOmitted")) > 0.0
        && !incoming_history.get("dailyTotals").is_some_and(Value::is_array)
        && incoming_history.get("dailyTotalsRevision").is_some_and(truthy)
        && incoming_history.get("dailyTotalsRevision") == previous.get("dailyTotalsRevision")
        && previous.pointer("/summary/activeDaysComplete") == Some(&Value::Bool(true))
        && previous.get("dailyTotals").and_then(Value::as_array).map(|a| a.len() as f64)
            == Some(as_number(incoming_history.get("dailyTotalsOmitted")))
    {
        let mut history = incoming_history;
        remove(&mut history, "dailyTotalsOmitted");
        history["dailyTotals"] = previous["dailyTotals"].clone();
        if !history.get("summary").is_some_and(Value::is_object) {
            history["summary"] = json!({});
        }
        history["summary"]["activeDaysComplete"] = json!(true);
        next["history"] = history;
    }
    if let Some(history) = next.get("history").cloned() {
        next["history"] = history_with_availability(history, available);
    }
    if has_tracked {
        let tracked: Vec<String> = next
            .get("trackedClients")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        preserve_untracked_client_usage(old, &mut next, &tracked, now_ms);
        // The restored Hub archive can overlap the producer's paged rollup.
        if next.get("allTimeProjectsRevision").is_some_and(truthy)
            && next.pointer("/periods/allTime/projects").and_then(Value::as_object).is_some_and(|p| !p.is_empty())
        {
            next["allTimeProjectsIncomplete"] = json!(true);
        }
    }
    next
}

/// Clears every session title of a normalized record in place
/// (`stripSessionTextFromDeviceRecord` on a stored record, whose sessions
/// carry no other text).
pub fn strip_record_titles(record: &mut Value) {
    for name in PERIODS {
        let sessions = record.pointer_mut(&format!("/periods/{name}/sessions")).and_then(Value::as_object_mut);
        for session in sessions.into_iter().flat_map(|s| s.values_mut()) {
            if session.get("title").is_some_and(truthy) {
                session["title"] = json!("");
            }
        }
    }
}

/// Whether any session of a normalized record still carries a title.
pub fn has_session_titles(record: &Value) -> bool {
    PERIODS.iter().any(|name| {
        record
            .pointer(&format!("/periods/{name}/sessions"))
            .and_then(Value::as_object)
            .is_some_and(|s| s.values().any(|session| session.get("title").is_some_and(truthy)))
    })
}

/// `mergeSyncDeviceRecord`: sync ingress revokes saved text before
/// preserving usage; a limits-only update restores just its admitted titles.
pub fn merge_sync_device_record(
    existing: Option<&Value>,
    incoming: &Value,
    preserve_titles: bool,
    now_ms: i64,
) -> Value {
    let safe = strip_session_text_from_device_record(incoming, preserve_titles);
    let stripped = existing.map(|e| {
        let mut e = e.clone();
        strip_record_titles(&mut e);
        e
    });
    let mut record = merge_device_record(stripped.as_ref(), &safe, now_ms);
    if preserve_titles && safe.get("limitsOnly") == Some(&Value::Bool(true)) {
        for name in PERIODS {
            let period = safe.get(name).filter(|v| truthy(v)).or_else(|| safe.get("periods").and_then(|p| p.get(name)));
            for (key, value) in period.and_then(|p| p.get("sessions")).and_then(Value::as_object).into_iter().flatten()
            {
                if !value.get("title").is_some_and(truthy) {
                    continue;
                }
                let Some(session) = normalize_session(value, key) else { continue };
                let id = format!(
                    "{}:{}",
                    session.get("client").map(js_string).unwrap_or_default(),
                    session.get("sessionId").map(js_string).unwrap_or_default()
                );
                if let Some(retained) =
                    record.pointer_mut(&format!("/periods/{name}/sessions")).and_then(|s| s.get_mut(&id))
                {
                    retained["title"] = session.get("title").cloned().unwrap_or_else(|| json!(""));
                }
            }
        }
    }
    record
}

/// `restoreDeviceHistory(record, incoming)`: History recovery after an
/// accepted publication; never reprocesses the record's usage or titles.
pub fn restore_device_history(record: Option<&Value>, incoming: &Value) -> Option<Value> {
    let record = record?;
    if !has(incoming, "history") || record.get("historyAvailable") == Some(&Value::Bool(false)) {
        return Some(record.clone());
    }
    let raw = &incoming["history"];
    let history = if raw.is_null() { Value::Null } else { coerce_history(raw) };
    if !history.pointer("/summary/activeDaysComplete").is_some_and(truthy)
        || !history.get("dailyTotals").is_some_and(Value::is_array)
    {
        return Some(record.clone());
    }
    let mut out = record.clone();
    out["history"] = history;
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    #[test]
    fn titles_are_stripped_unless_admitted() {
        let payload = json!({"deviceId": "a", "today": {"totalTokens": 1, "sessions": {"codex:r": {"client": "codex", "sessionId": "r", "totalTokens": 1, "title": "  Secret   title ", "preview": "p"}}}});
        let stripped = merge_sync_device_record(None, &payload, false, 0);
        assert_eq!(stripped["periods"]["today"]["sessions"]["codex:r"]["title"], "");
        let kept = merge_sync_device_record(None, &payload, true, 0);
        assert_eq!(kept["periods"]["today"]["sessions"]["codex:r"]["title"], "Secret title");
        assert!(has_session_titles(&kept));
        let mut cleared = kept;
        strip_record_titles(&mut cleared);
        assert!(!has_session_titles(&cleared));
    }

    #[test]
    fn limits_only_keeps_usage_and_timestamp() {
        let first = merge_device_record(
            None,
            &json!({"deviceId": "a", "updatedAt": "2026-05-18T00:00:00.000Z", "today": {"totalTokens": 9}}),
            now(),
        );
        let next = merge_device_record(
            Some(&first),
            &json!({"deviceId": "a", "limitsOnly": true, "updatedAt": "2026-05-18T01:00:00.000Z", "limits": {"providers": []}}),
            now(),
        );
        assert_eq!(next["periods"]["today"]["totalTokens"], 9);
        assert_eq!(next["updatedAt"], "2026-05-18T00:00:00.000Z");
    }

    #[test]
    fn untracked_clients_are_preserved_for_the_same_day() {
        let at = iso(now());
        let first = merge_device_record(
            None,
            &json!({"deviceId": "a", "updatedAt": at, "trackedClients": ["codex", "claude"], "allTime": {"totalTokens": 10, "clients": {"codex": 4, "claude": 6}}}),
            now(),
        );
        let next = merge_device_record(
            Some(&first),
            &json!({"deviceId": "a", "updatedAt": at, "trackedClients": ["codex"], "allTime": {"totalTokens": 5, "clients": {"codex": 5}}}),
            now(),
        );
        assert_eq!(next["periods"]["allTime"]["totalTokens"], 11);
        assert_eq!(next["periods"]["allTime"]["clients"]["claude"], 6);
    }

    #[test]
    fn history_restore_needs_complete_daily_totals() {
        let record = json!({"deviceId": "a", "history": {"daily": [], "monthly": [], "summary": {}}});
        let partial = json!({"history": {"daily": [], "summary": {"activeDaysComplete": true}}});
        assert_eq!(restore_device_history(Some(&record), &partial).unwrap(), record);
        let complete = json!({"history": {"dailyTotals": [], "summary": {"activeDaysComplete": true}}});
        let restored = restore_device_history(Some(&record), &complete).unwrap();
        assert_eq!(restored["history"]["summary"]["activeDaysComplete"], true);
        assert!(restore_device_history(None, &complete).is_none());
    }
}
