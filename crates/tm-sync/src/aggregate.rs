//! Multi-device aggregation: the Hub's `/api/stats` shape.
//!
//! Ports upstream `usage.js` `normalizeDeviceRecord`, `isPeriodExpired`,
//! `normalizePeriodWindows` (IANA zones validated with `chrono-tz`, like
//! `Intl.DateTimeFormat`) and `aggregateDevices`, on top of
//! [`crate::normalize`] (`normalizePeriod`, `addPeriodInto`) and
//! [`crate::limits::aggregate_limits`]. Also `sessionDeviceSources.js`.
//!
//! `clientHealth` goes through [`crate::client_health`] (the full
//! `clientHealth.js` validator); `history` follows [`crate::history::coerce_history`]. Pure: no HTTP, shared with the
//! Hub server.

use serde_json::{Map, Value, json};
use tm_core::limits::model::{DeviceLimits, normalize_limits_summary};

use crate::delta::{js_string, truthy};
use crate::interval::{normalize_interval_value, stale_after_ms_for_sync_upload};
use crate::normalize::{
    NormalizeOptions, PeriodState, add_period_into, as_number, empty_period, iso, normalize_client_name,
    normalize_iso_timestamp, normalize_period_with, round_period_costs,
};
use crate::payload::PERIODS;

pub use crate::history::coerce_history;
pub use crate::normalize::{merge_periods, normalize_period};

fn timestamp_ms(value: Option<&Value>) -> Option<i64> {
    Some(crate::normalize::timestamp_ms(value)).filter(|ms| *ms != 0)
}

fn utc_day(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

/// `isPeriodExpired`: a frozen Today/Month from a window that has ended.
pub fn is_period_expired(record: &Value, period: &str, now_ms: i64) -> bool {
    if period == "allTime" {
        return false;
    }
    let ends = record.get("periodWindows").and_then(|w| w.get(period)).and_then(|w| w.get("endsAt"));
    if let Some(end) = timestamp_ms(ends).filter(|e| *e > 0) {
        return now_ms >= end;
    }
    let recorded = record.get("updatedAt").filter(|v| truthy(v)).or_else(|| record.get("receivedAt"));
    let Some(at) = timestamp_ms(recorded) else { return false };
    match period {
        "today" => utc_day(at) != utc_day(now_ms),
        "month" => utc_day(at).get(..7) != utc_day(now_ms).get(..7),
        _ => false,
    }
}

/// `normalizePeriodOmissionCounts` (Today and Month only).
fn omission_counts(value: Option<&Value>) -> Option<Value> {
    let v = value.filter(|v| v.is_object())?;
    let mut out = Map::new();
    for name in ["today", "month"] {
        let n = crate::normalize::js_round(as_number(v.get(name))).max(0.0);
        if n > 0.0 {
            out.insert(name.into(), json!(n as i64));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Whether `Intl.DateTimeFormat` would accept `zone`.
pub fn valid_time_zone(zone: &str) -> bool {
    zone.parse::<chrono_tz::Tz>().is_ok() || zone.eq_ignore_ascii_case("utc")
}

/// `normalizePeriodWindows`: Today/Month `{endsAt, key}` plus a valid IANA
/// `timeZone`.
pub fn normalize_period_windows(value: &Value) -> Option<Value> {
    if !value.is_object() {
        return None;
    }
    let mut out = Map::new();
    for name in ["today", "month"] {
        let Some(window) = value.get(name).filter(|w| w.is_object()) else { continue };
        let ends = normalize_iso_timestamp(window.get("endsAt"));
        if ends.is_empty() {
            continue;
        }
        let mut w = Map::new();
        w.insert("endsAt".into(), json!(ends));
        if let Some(key) = window.get("key").filter(|k| truthy(k)) {
            w.insert("key".into(), json!(js_string(key)));
        }
        out.insert(name.into(), Value::Object(w));
    }
    if out.is_empty() {
        return None;
    }
    let zone: String = value.get("timeZone").map(js_string).unwrap_or_default().trim().chars().take(128).collect();
    if !zone.is_empty() && valid_time_zone(&zone) {
        out.insert("timeZone".into(), json!(zone));
    }
    Some(Value::Object(out))
}

fn client_list(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(|c| normalize_client_name(Some(c))).map(Value::String).collect())
        .unwrap_or_default()
}

/// `normalizeTrackedClients`.
pub fn normalize_tracked_clients(value: Option<&Value>) -> Value {
    let items: Vec<Value> = match value {
        Some(Value::Array(a)) => a.clone(),
        Some(v) => js_string(v).split(',').map(|s| json!(s)).collect(),
        None => Vec::new(),
    };
    let mut out: Vec<Value> = Vec::new();
    for name in items.iter().filter_map(|c| normalize_client_name(Some(c))) {
        if !out.iter().any(|o| o == &json!(name)) {
            out.push(json!(name));
        }
    }
    Value::Array(out)
}

/// `normalizeDeviceRecord(record)`.
pub fn normalize_device_record(record: &Value, now_ms: i64) -> Value {
    let get = |k: &str| record.get(k);
    let now_iso = iso(now_ms);
    let id = get("deviceId").filter(|v| truthy(v)).or_else(|| get("id")).map(js_string).filter(|s| !s.is_empty());
    let string = |k: &str| get(k).filter(|v| truthy(v)).map(js_string).unwrap_or_default();
    let mut n = Map::new();
    n.insert("deviceId".into(), json!(id.unwrap_or_else(|| "unknown".into())));
    n.insert("hostname".into(), json!(string("hostname")));
    n.insert("platform".into(), json!(string("platform")));
    n.insert("updatedAt".into(), get("updatedAt").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(now_iso)));
    n.insert("receivedAt".into(), get("receivedAt").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(now_iso)));
    n.insert("agentVersion".into(), get("agentVersion").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!("")));
    n.insert("agentRuntime".into(), json!(string("agentRuntime")));
    n.insert("periods".into(), json!({}));
    n.insert(
        "limits".into(),
        crate::record::limits_json(&normalize_limits_summary(get("limits").unwrap_or(&Value::Null))),
    );
    if get("osName").is_some() {
        n.insert("osName".into(), json!(string("osName").trim().chars().take(64).collect::<String>()));
    }
    if let Some(kind) = get("deviceKind") {
        // `normalizeDeviceKind`: an exact known id, else "computer".
        let known = kind.as_str().filter(|id| tm_core::device::DeviceKind::ALL.iter().any(|k| k.id() == *id));
        n.insert("deviceKind".into(), json!(known.unwrap_or("computer")));
    }
    if get("osVersion").is_some() {
        n.insert("osVersion".into(), json!(string("osVersion").trim().chars().take(128).collect::<String>()));
    }
    if get("trackedClients").is_some() {
        n.insert("trackedClients".into(), normalize_tracked_clients(get("trackedClients")));
    }
    if let Some(v) = get("clientStatus") {
        let status: Map<String, Value> = v
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(c, s)| {
                let name = normalize_client_name(Some(&json!(c)))?;
                s.as_str().filter(|s| ["active", "waiting", "missing"].contains(s)).map(|s| (name, json!(s)))
            })
            .collect();
        n.insert("clientStatus".into(), Value::Object(status));
    }
    if let Some(h) = get("clientHealth").and_then(crate::client_health::normalize_client_health) {
        n.insert("clientHealth".into(), h);
    }
    if let Some(v) = get("wslStatus") {
        let state = v
            .get("state")
            .and_then(Value::as_str)
            .filter(|s| ["active", "no-data", "not-running", "not-installed", "disabled"].contains(s));
        let wsl = match state {
            Some(state) => {
                json!({ "state": state, "detected": client_list(v.get("detected")), "withData": client_list(v.get("withData")) })
            }
            None => Value::Null,
        };
        n.insert("wslStatus".into(), wsl);
    }
    if let Some(v) = get("projectsEnabled") {
        n.insert("projectsEnabled".into(), json!(v != &Value::Bool(false)));
    }
    if let Some(v) = get("allTimeProjectsOmitted") {
        n.insert("allTimeProjectsOmitted".into(), json!(v == &Value::Bool(true)));
    }
    let projects_enabled = n.get("projectsEnabled") != Some(&Value::Bool(false));
    if n.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
        && projects_enabled
        && let Some(r) = get("allTimeProjectsRevision").and_then(Value::as_str)
        && r.len() == 64
        && r.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        n.insert("allTimeProjectsRevision".into(), json!(r));
    }
    if let Some(v) = get("allTimeProjectsIncomplete") {
        n.insert("allTimeProjectsIncomplete".into(), json!(v == &Value::Bool(true)));
    }
    for k in ["sessionDetailsOmitted", "periodProjectsOmitted"] {
        if let Some(o) = get(k).and_then(|v| omission_counts(Some(v))) {
            n.insert(k.into(), o);
        }
    }
    if get("syncUploadIntervalMs").is_some() {
        n.insert("syncUploadIntervalMs".into(), json!(normalize_interval_value(get("syncUploadIntervalMs"))));
    }
    if let Some(v) = get("historyAvailable") {
        n.insert("historyAvailable".into(), json!(v == &Value::Bool(true)));
    }
    if let Some(h) = get("history") {
        let mut history = if h.is_null() { Value::Null } else { coerce_history(h) };
        if !history.is_null() && get("historyAvailable") == Some(&Value::Bool(false)) {
            history["summary"]["activeDaysComplete"] = json!(false);
        }
        n.insert("history".into(), history);
    }
    if let Some(w) = get("periodWindows").and_then(normalize_period_windows) {
        n.insert("periodWindows".into(), w);
    }
    let all_time = get("allTime").filter(|p| truthy(p)).or_else(|| get("periods").and_then(|p| p.get("allTime")));
    let all_total =
        all_time.and_then(|a| a.get("totalTokens").filter(|v| !v.is_null()).or_else(|| a.get("total_tokens")));
    if get("allTimeTokensUnavailable") == Some(&Value::Bool(true))
        || !crate::normalize::as_number_or(all_total, f64::NAN).is_finite()
    {
        n.insert("allTimeTokensUnavailable".into(), json!(true));
    }
    let options = NormalizeOptions { projects_enabled, now_ms };
    for name in PERIODS {
        let src = get(name).filter(|p| truthy(p)).or_else(|| record.get("periods").and_then(|p| p.get(name)));
        n["periods"][name] = normalize_period_with(src.unwrap_or(&Value::Null), options);
    }
    Value::Object(n)
}

const ROW_FIELDS: [&str; 11] = [
    "trackedClients",
    "clientStatus",
    "clientHealth",
    "wslStatus",
    "projectsEnabled",
    "allTimeProjectsOmitted",
    "allTimeProjectsIncomplete",
    "sessionDetailsOmitted",
    "periodProjectsOmitted",
    "syncUploadIntervalMs",
    "periodWindows",
];

/// `aggregateDevices(devices, staleAfterMs, nowMs)`.
pub fn aggregate_devices(devices: &[Value], stale_after_ms: u64, now_ms: i64) -> Value {
    aggregate_device_records(devices, stale_after_ms, now_ms)
}

/// [`aggregate_devices`] over any sequence of records (the Hub keeps its
/// records in a map).
pub fn aggregate_device_records<'a>(
    devices: impl IntoIterator<Item = &'a Value>,
    stale_after_ms: u64,
    now_ms: i64,
) -> Value {
    let mut periods: Vec<(Value, PeriodState)> =
        PERIODS.iter().map(|_| (empty_period(), PeriodState::default())).collect();
    let mut rows: Vec<Value> = Vec::new();
    let mut projects_incomplete = false;
    let mut session_omitted = Map::new();
    let mut project_omitted = Map::new();
    let mut limit_rows = Vec::new();
    for record in devices {
        let n = normalize_device_record(record, now_ms);
        let at = n.get("receivedAt").filter(|v| truthy(v)).or_else(|| n.get("updatedAt"));
        let age = timestamp_ms(at).map(|t| now_ms - t);
        let interval = n.get("syncUploadIntervalMs").and_then(Value::as_u64);
        let device_stale_after =
            stale_after_ms_for_sync_upload(interval.map_or(f64::NAN, |v| v as f64), stale_after_ms as f64);
        let stale = matches!(age, Some(a) if device_stale_after > 0 && a > device_stale_after as i64);
        let mut row = Map::new();
        let copy = |row: &mut Map<String, Value>, k: &str| {
            if let Some(v) = n.get(k) {
                row.insert(k.into(), v.clone());
            }
        };
        for k in
            ["deviceId", "hostname", "deviceKind", "platform", "osName", "osVersion", "agentVersion", "agentRuntime"]
        {
            copy(&mut row, k);
        }
        copy(&mut row, "updatedAt");
        copy(&mut row, "receivedAt");
        row.insert("ageMs".into(), age.map_or(Value::Null, Value::from));
        row.insert("stale".into(), json!(stale));
        for k in ROW_FIELDS {
            copy(&mut row, k);
        }
        row.insert("periods".into(), n["periods"].clone());
        row.insert("limits".into(), n["limits"].clone());
        if n.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
            || n.get("allTimeProjectsIncomplete") == Some(&Value::Bool(true))
            || (n.get("projectsEnabled") == Some(&Value::Bool(false))
                && as_number(n["periods"]["allTime"].get("totalTokens")) > 0.0)
        {
            projects_incomplete = true;
        }
        for (field, target) in
            [("sessionDetailsOmitted", &mut session_omitted), ("periodProjectsOmitted", &mut project_omitted)]
        {
            for (period, count) in n.get(field).and_then(Value::as_object).into_iter().flatten() {
                if is_period_expired(&n, period, now_ms) {
                    continue;
                }
                let cur = target.get(period).map(|v| as_number(Some(v))).unwrap_or(0.0);
                target.insert(period.clone(), crate::record::js_number(cur + as_number(Some(count))));
            }
        }
        for (i, name) in PERIODS.iter().enumerate() {
            if !is_period_expired(&n, name, now_ms) {
                let (target, state) = &mut periods[i];
                add_period_into(target, &n["periods"][*name], now_ms, state);
            }
        }
        limit_rows.push(DeviceLimits {
            device_id: js_string(&n["deviceId"]),
            limits: normalize_limits_summary(&n["limits"]),
            stale,
            sync_upload_interval_ms: interval,
        });
        rows.push(Value::Object(row));
    }
    rows.sort_by(|a, b| tm_core::projects::locale_cmp(&js_string(&a["deviceId"]), &js_string(&b["deviceId"])));
    let mut out = Map::new();
    out.insert("updatedAt".into(), json!(iso(now_ms)));
    let mut period_map = Map::new();
    for (name, (mut period, _)) in PERIODS.iter().zip(periods) {
        round_period_costs(&mut period);
        period_map.insert((*name).into(), period);
    }
    out.insert("periods".into(), Value::Object(period_map));
    out.insert("devices".into(), Value::Array(rows));
    out.insert("projectsIncomplete".into(), json!(projects_incomplete));
    out.insert("limits".into(), crate::limits::aggregate_limits_value(&limit_rows, stale_after_ms, now_ms));
    if !session_omitted.is_empty() {
        out.insert("sessionDetailsOmitted".into(), Value::Object(session_omitted));
    }
    if !project_omitted.is_empty() {
        out.insert("periodProjectsOmitted".into(), Value::Object(project_omitted));
    }
    Value::Object(out)
}

/// One device row as the Devices view consumes it (`tm_core::device::DeviceRecord`).
pub fn device_view_record(row: &Value, period: &str) -> tm_core::device::DeviceRecord {
    use tm_core::device::{DeviceKind, DevicePeriod, DeviceRecord};
    let s = |k: &str| row.get(k).map(js_string).unwrap_or_default();
    let p = &row["periods"][period];
    let num_map = |v: &Value| -> Vec<(String, u64)> {
        v.as_object()
            .into_iter()
            .flatten()
            .map(|(k, n)| (k.clone(), as_number(Some(n)).max(0.0).round() as u64))
            .collect()
    };
    let kind_id = s("deviceKind");
    DeviceRecord {
        device_id: s("deviceId"),
        display_name: s("displayName"),
        hostname: s("hostname"),
        platform: s("platform"),
        os_name: s("osName"),
        os_version: s("osVersion"),
        kind: DeviceKind::ALL.into_iter().find(|k| k.id() == kind_id).unwrap_or_default(),
        agent_version: s("agentVersion"),
        agent_runtime: s("agentRuntime"),
        updated_at_ms: timestamp_ms(row.get("updatedAt")),
        stale: row.get("stale") == Some(&Value::Bool(true)),
        period: DevicePeriod {
            total_tokens: as_number(p.get("totalTokens")).max(0.0).round() as u64,
            cost_usd: as_number(p.get("costUsd")),
            unpriced_tokens: as_number(p.get("unpricedTokens")).max(0.0).round() as u64,
            clients: num_map(&p["clients"]),
            client_models: p["clientModels"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(c, m)| (c.clone(), num_map(m)))
                .collect(),
            input_tokens: p
                .get("inputTokens")
                .filter(|v| v.is_number())
                .map(|v| as_number(Some(v)).max(0.0).round() as u64),
            cache_read_tokens: as_number(p.get("cacheReadTokens")).max(0.0).round() as u64,
            cache_write_tokens: as_number(p.get("cacheWriteTokens")).max(0.0).round() as u64,
            output_tokens: as_number(p.get("outputTokens")).max(0.0).round() as u64,
            unclassified_tokens: as_number(p.get("unclassifiedTokens")).max(0.0).round() as u64,
            token_components: p["capabilities"]["tokenComponents"] == Value::Bool(true),
        },
    }
}

/// `sourceLabel` (`sessionDeviceSources.js`): the device a session came from.
fn source_label(device: &Value) -> Value {
    let name = ["displayName", "deviceId", "hostname"]
        .iter()
        .map(|f| device.get(*f).map(js_string).unwrap_or_default().trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "device".into());
    let kind = device.get("deviceKind").filter(|v| truthy(v)).map(js_string).unwrap_or_else(|| "computer".into());
    json!({ "deviceId": device.get("deviceId").cloned().unwrap_or(Value::Null), "name": name,
        "platform": device.get("platform").map(js_string).unwrap_or_default(), "deviceKind": kind })
}

/// `projectSessionDeviceSessions`: label each session with the single
/// device that reported it (presentation only; ambiguous keys stay unlabeled).
pub fn project_session_device_sessions(
    sessions: &Value,
    devices: &[Value],
    periods: &[&str],
    reset_source: bool,
) -> Value {
    let Some(map) = sessions.as_object() else { return sessions.clone() };
    let mut owners: std::collections::HashMap<String, Option<Value>> = std::collections::HashMap::new();
    for device in devices {
        let source = source_label(device);
        for name in periods {
            let period =
                device.get(*name).filter(|p| truthy(p)).or_else(|| device.get("periods").and_then(|p| p.get(*name)));
            for key in
                period.and_then(|p| p.get("sessions")).and_then(Value::as_object).into_iter().flatten().map(|(k, _)| k)
            {
                if !map.contains_key(key) {
                    continue;
                }
                match owners.get(key) {
                    Some(None) => {}
                    Some(Some(prev)) if prev.get("deviceId") != source.get("deviceId") => {
                        owners.insert(key.clone(), None);
                    }
                    _ => {
                        owners.insert(key.clone(), Some(source.clone()));
                    }
                }
            }
        }
    }
    let out = map
        .iter()
        .map(|(key, session)| {
            let mut s = session.clone();
            match owners.get(key) {
                Some(Some(source)) => s["sourceDevice"] = source.clone(),
                _ if reset_source => {
                    if let Some(m) = s.as_object_mut() {
                        m.shift_remove("sourceDevice");
                    }
                }
                _ => {}
            }
            (key.clone(), s)
        })
        .collect();
    Value::Object(out)
}

/// `mergedLocalAllTimeSessions(periods, localDevice)` (`localSessions.js`):
/// uploads drop `allTime.sessions`, so the synced all-time list is the
/// aggregate's month sessions, then its all-time sessions, then this
/// device's own full all-time list (later sources win per key).
pub fn merged_local_all_time_sessions(periods: &Value, local_all_time_sessions: Option<&Value>) -> Value {
    let mut out = Map::new();
    let sources = [
        periods.get("month").and_then(|p| p.get("sessions")),
        periods.get("allTime").and_then(|p| p.get("sessions")),
        local_all_time_sessions,
    ];
    for map in sources.into_iter().flatten().filter_map(Value::as_object) {
        for (key, session) in map {
            if !crate::payload::is_reasonix_synthetic_session(session, key) {
                out.insert(key.clone(), session.clone());
            }
        }
    }
    Value::Object(out)
}

/// `projectSessionDeviceStats`: [`project_session_device_sessions`] over
/// every aggregated period.
pub fn project_session_device_stats(stats: &Value) -> Value {
    let devices: Vec<Value> = stats.get("devices").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut out = stats.clone();
    if let Some(periods) = out.get_mut("periods").and_then(Value::as_object_mut) {
        for (name, period) in periods.iter_mut() {
            if let Some(sessions) = period.get("sessions").cloned() {
                period["sessions"] = project_session_device_sessions(&sessions, &devices, &[name.as_str()], false);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests;
