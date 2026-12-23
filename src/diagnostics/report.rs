//! `shared/diagnosticReport.js`: the redaction boundary. Every field is
//! re-validated into enums, identifiers, bounded numbers and ISO times;
//! no free text, paths, accounts or secrets survive. The text report is
//! trimmed (clients → providers → device groups → oldest events) to 32 KiB.

use serde_json::{Map, Value, json};

use super::js::{self, num, round};

pub const DIAGNOSTIC_SCHEMA_VERSION: i64 = 1;
pub const DIAGNOSTIC_REDACTION_VERSION: i64 = 1;
pub const MAX_REPORT_BYTES: usize = 32 * 1024;
const MAX_CLIENTS_IN_REPORT: usize = 64;
const MAX_LIMIT_PROVIDERS_IN_REPORT: usize = 32;
const MAX_REMOTE_GROUPS_IN_REPORT: usize = 16;
const MAX_JOURNAL_EVENTS_IN_REPORT: usize = 20;
const MAX_SOURCE_CHECKS_IN_REPORT: usize = 8;
const MAX_TEXT_LENGTH: usize = 256;
const MAX_LIMIT_FAILURE_ENTRIES: usize = 4;
const LIMIT_FAILURE_KINDS: [&str; 8] =
    ["http", "challenge", "timeout", "network", "response", "error", "not-returned", "stale-windows"];
const NETWORK_PROXY_SOURCES: [&str; 4] = ["setting", "environment", "system", "invalid"];
const CLIENT_STATES: [&str; 5] = ["healthy", "waiting", "attention", "unavailable", "unknown"];
const COLLECTION_STATES: [&str; 6] = ["direct", "idle", "pending", "ok", "failed", "unknown"];
const SOURCE_STATES: [&str; 3] = ["detected", "missing", "unknown"];
const FINDING_CODES: [&str; 9] = [
    "collector-failed",
    "collector-stale",
    "client-sync-failed",
    "limits-provider-failed",
    "storage-archive-write-failed",
    "stream-disconnected",
    "watcher-interval-fallback",
    "watcher-polling-fallback",
    "watcher-rebuild-failed",
];
/// `SELF_SYNC_FAILURE_CODES` (`selfSyncThrottle.js`).
const SELF_SYNC_FAILURE_CODES: [&str; 4] = ["sync-failed", "sync-timeout", "sync-spawn-failed", "sync-exit-error"];

fn get<'a>(v: Option<&'a Value>, key: &str) -> Option<&'a Value> {
    v.and_then(|v| v.get(key))
}

fn obj(v: Option<&Value>) -> Option<&Map<String, Value>> {
    v.and_then(Value::as_object)
}

fn arr(v: Option<&Value>) -> Option<&Vec<Value>> {
    v.and_then(Value::as_array)
}

/// `text(value, fallback, maxLength)`
pub fn text(value: Option<&Value>, fallback: &str, max: usize) -> String {
    let raw: String = js::string_or_empty(value)
        .chars()
        .map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { ' ' } else { c })
        .collect();
    let raw = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if raw.is_empty() { fallback.to_string() } else { raw.chars().take(max).collect() }
}

fn text_d(value: Option<&Value>) -> String {
    text(value, "unknown", MAX_TEXT_LENGTH)
}

/// `identifier(value, fallback)`: `^[a-z0-9][a-z0-9_-]{0,63}$`.
pub fn identifier(value: Option<&Value>, fallback: &str) -> String {
    let s = if js::truthy(value) { js::string(value) } else { String::new() };
    let n = s.trim().to_lowercase();
    let ok = !n.is_empty()
        && n.len() <= 64
        && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if ok { n } else { fallback.to_string() }
}

/// `finiteNumber(value, fallback)`
fn finite(value: Option<&Value>) -> Option<f64> {
    let n = js::number(value);
    n.is_finite().then_some(n)
}

/// `integer(value, fallback)`
fn integer(value: Option<&Value>, fallback: Option<f64>) -> Option<f64> {
    finite(value).or(fallback).map(round)
}

fn int_v(value: Option<&Value>, fallback: Option<f64>) -> Value {
    integer(value, fallback).map_or(Value::Null, num)
}

/// `booleanOrUnknown(value)`
fn bool_or_unknown(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Bool(b)) => json!(b),
        _ => json!("unknown"),
    }
}

/// `dateKey(value)`
fn date_key(value: Option<&Value>) -> String {
    let raw = js::string_or_empty(value).trim().to_string();
    let shaped = raw.len() == 10
        && raw.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if shaped && chrono::NaiveDate::parse_from_str(&raw, "%Y-%m-%d").is_ok() { raw } else { "unknown".into() }
}

/// `isoTimestamp(value)` → ISO string or null.
pub fn iso_timestamp(value: Option<&Value>) -> Value {
    if !js::truthy(value) {
        return Value::Null;
    }
    js::parse_date(&js::string(value)).map_or(Value::Null, |ms| json!(js::iso(ms)))
}

/// `ageSecondsFromValue(value, nowMs)`
fn age_seconds(value: Option<&Value>, now: i64) -> Option<f64> {
    let ms = js::truthy(value).then(|| js::parse_date(&js::string(value))).flatten()?;
    Some(round((now - ms) as f64 / 1000.0).max(0.0))
}

fn choice(value: Option<&Value>, choices: &[&str], fallback: &str) -> String {
    let s = if js::truthy(value) { js::string(value) } else { String::new() };
    let c = s.trim().to_lowercase();
    if choices.contains(&c.as_str()) { c } else { fallback.to_string() }
}

fn state_in(value: Option<&Value>, states: &[&str]) -> String {
    let s = if js::truthy(value) { js::string(value) } else { String::new() };
    let s = s.trim();
    if states.contains(&s) { s.to_string() } else { "unknown".into() }
}

/// `boundedCount(value, fallback)`
fn bounded_count(value: Option<&Value>, fallback: Option<f64>) -> Value {
    integer(value, fallback).map_or(Value::Null, |c| num(c.clamp(0.0, 1_000_000.0)))
}

fn bounded_count0(value: Option<&Value>) -> Value {
    bounded_count(value, Some(0.0))
}

/// `boundedLargeInteger(value, fallback)`
fn bounded_large(value: Option<&Value>) -> Value {
    integer(value, None).map_or(Value::Null, |c| num(c.clamp(0.0, 9_007_199_254_740_991.0)))
}

/// `boundedNumber(value, fallback)`
fn bounded_number(value: Option<&Value>) -> Value {
    finite(value).map_or(Value::Null, |n| num(n.clamp(0.0, 1_000_000_000.0)))
}

fn sync_failure_fields(
    collection_state: &str,
    stage: Option<&Value>,
    detail: Option<&Value>,
    exit: Option<&Value>,
) -> [Value; 3] {
    if collection_state != "failed" {
        return [Value::Null, Value::Null, Value::Null];
    }
    [
        tm_sync::client_health::normalize_sync_failure_stage(stage).map_or(Value::Null, Value::String),
        json!(tm_sync::client_health::normalize_sync_detail_code(detail).unwrap_or_else(|| "unknown".into())),
        tm_sync::client_health::normalize_sync_exit_code(exit).map_or(Value::Null, |c| json!(c)),
    ]
}

fn client_tokens(device: &Value, client: &str, period: &str) -> f64 {
    let p = device.pointer(&format!("/periods/{period}")).or_else(|| device.get(period));
    let v = finite(p.and_then(|p| p.get("clients")).and_then(|c| c.get(client))).unwrap_or(0.0);
    round(v).max(0.0)
}

/// `projectClientHealth(health, device)`
pub fn project_client_health(health: Option<&Value>, device: &Value) -> Value {
    let tracked: Vec<String> = arr(device.get("trackedClients"))
        .map(|list| list.iter().map(|c| identifier(Some(c), "")).filter(|c| !c.is_empty()).collect())
        .unwrap_or_default();
    let empty = Map::new();
    let entries = obj(get(health, "clients")).unwrap_or(&empty);
    let mut ids: Vec<String> = Vec::new();
    for id in
        tracked.iter().cloned().chain(entries.keys().map(|k| identifier(Some(&json!(k)), "")).filter(|c| !c.is_empty()))
    {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    let mut clients: Vec<Value> = ids
        .iter()
        .map(|client| {
            let entry = entries.get(client);
            let source = get(entry, "source");
            let collection = get(entry, "collection");
            let data = get(entry, "data");
            let checks: Vec<Value> = arr(get(source, "checks"))
                .map(|list| {
                    list.iter()
                        .take(MAX_SOURCE_CHECKS_IN_REPORT)
                        .map(|c| {
                            json!({
                                "id": identifier(c.get("id"), "unknown"),
                                "state": if c.get("exists") == Some(&json!(true)) { "found" } else { "missing" },
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let codes: Vec<String> = arr(get(entry, "diagnostics"))
                .map(|list| {
                    list.iter().map(|i| identifier(i.get("code"), "")).filter(|c| !c.is_empty()).take(4).collect()
                })
                .unwrap_or_default();
            let cs = state_in(get(collection, "state"), &COLLECTION_STATES);
            let [stage, detail, exit] = sync_failure_fields(
                &cs,
                get(collection, "syncFailureStage"),
                get(collection, "syncDetailCode"),
                get(collection, "syncExitCode"),
            );
            json!({
                "client": client,
                "healthEntryAvailable": entry.is_some(),
                "overall": state_in(get(entry, "overall"), &CLIENT_STATES),
                "sourceState": state_in(get(source, "state"), &SOURCE_STATES),
                "detectedCount": int_v(get(source, "detectedCount"), Some(0.0)),
                "checkedCount": int_v(get(source, "checkedCount"), Some(0.0)),
                "sourceChecks": checks,
                "collectionState": cs,
                "syncFailureStage": stage,
                "syncDetailCode": detail,
                "syncExitCode": exit,
                "lastAttemptAt": iso_timestamp(get(collection, "lastAttemptAt")),
                "lastSuccessAt": iso_timestamp(get(collection, "lastSuccessAt")),
                "lastActivityDay": text(get(data, "lastActivityDay"), "unknown", 16),
                "observedAt": iso_timestamp(get(health, "observedAt")),
                "tokens": {
                    "today": num(client_tokens(device, client, "today")),
                    "month": num(client_tokens(device, client, "month")),
                    "allTime": num(client_tokens(device, client, "allTime")),
                },
                "diagnosticCodes": codes,
            })
        })
        .collect();
    let order = |s: &str| match s {
        "attention" => 0,
        "unknown" => 1,
        "waiting" => 2,
        "unavailable" => 3,
        _ => 4,
    };
    clients.sort_by(|a, b| {
        let (oa, ob) = (a["overall"].as_str().unwrap_or(""), b["overall"].as_str().unwrap_or(""));
        order(oa).cmp(&order(ob)).then_with(|| a["client"].as_str().cmp(&b["client"].as_str()))
    });
    let mut counts = json!({ "healthy": 0, "waiting": 0, "attention": 0, "unavailable": 0, "unknown": 0 });
    for c in &clients {
        let k = c["overall"].as_str().unwrap_or("unknown").to_string();
        counts[&k] = json!(counts[&k].as_i64().unwrap_or(0) + 1);
    }
    let omitted = clients.len().saturating_sub(MAX_CLIENTS_IN_REPORT);
    clients.truncate(MAX_CLIENTS_IN_REPORT);
    json!({
        "available": health.is_some_and(|h| !h.is_null()),
        "observedAt": iso_timestamp(get(health, "observedAt")),
        "trackedClientCount": tracked.len(),
        "healthEntryCount": entries.len(),
        "missingHealthEntryCount": tracked.iter().filter(|c| !entries.contains_key(*c)).count(),
        "counts": counts,
        "omittedClientCount": omitted,
        "clients": clients,
    })
}

fn device_age_seconds(device: &Value, now: i64) -> Option<f64> {
    if let Some(age) = finite(device.get("ageMs")).filter(|a| *a >= 0.0) {
        return Some(round(age / 1000.0));
    }
    let at = device.get("receivedAt").filter(|v| js::truthy(Some(v))).or_else(|| device.get("updatedAt"));
    age_seconds(at, now)
}

fn device_freshness(device: &Value, stats: &Value, now: i64) -> &'static str {
    match device.get("stale") {
        Some(Value::Bool(true)) => return "stale",
        Some(Value::Bool(false)) => return "fresh",
        _ => {}
    }
    let Some(age) = device_age_seconds(device, now) else { return "unknown" };
    let threshold = tm_sync::interval::stale_after_ms_for_sync_upload(
        js::number(device.get("syncUploadIntervalMs")),
        js::number(stats.get("staleAfterMs")),
    );
    if threshold > 0 && age * 1000.0 > threshold as f64 { "stale" } else { "fresh" }
}

/// `projectDeviceCompatibility(device, stats, nowMs)`
pub fn project_device_compatibility(device: &Value, stats: &Value, now: i64) -> Value {
    json!({
        "softwareVersion": text_d(device.get("agentVersion")),
        "runtime": identifier(device.get("agentRuntime"), "unknown"),
        "platform": text_d(device.get("platform")),
        "osName": text_d(device.get("osName")),
        "osVersion": text_d(device.get("osVersion")),
        "recordAgeSeconds": device_age_seconds(device, now).map_or(Value::Null, num),
        "freshness": device_freshness(device, stats, now),
    })
}

/// `projectHubDevices(stats, { summaryAvailable, summarySource, localDeviceId, nowMs })`
pub fn project_hub_devices(stats: Option<&Value>, available: bool, source: &str, local_id: &str, now: i64) -> Value {
    let Some((stats, devices)) =
        stats.and_then(|s| s.get("devices").and_then(Value::as_array).map(|d| (s, d))).filter(|_| available)
    else {
        return json!({
            "summarySource": source,
            "summaryAvailable": false,
            "notApplicable": source == "not-applicable",
            "deviceCount": 0,
            "remoteDeviceCount": 0,
            "includedRemoteGroupCount": 0,
            "omittedRemoteGroupCount": 0,
            "localDevice": null,
            "remoteGroups": [],
        });
    };
    let local_id = local_id.trim();
    let local = (!local_id.is_empty())
        .then(|| devices.iter().position(|d| js::string_or_empty(d.get("deviceId")) == local_id))
        .flatten();
    let remote: Vec<&Value> = devices.iter().enumerate().filter(|(i, _)| Some(*i) != local).map(|(_, d)| d).collect();
    // (group projection, count, ages)
    let mut groups: Vec<(Value, String, usize, Vec<f64>)> = Vec::new();
    for device in &remote {
        let p = project_device_compatibility(device, stats, now);
        let key = ["softwareVersion", "runtime", "platform", "osName", "osVersion", "freshness"]
            .iter()
            .map(|k| js::string(p.get(*k)))
            .collect::<Vec<_>>()
            .join("\u{0}");
        let age = p["recordAgeSeconds"].as_f64();
        let mut proj = p.clone();
        if let Some(m) = proj.as_object_mut() {
            m.shift_remove("recordAgeSeconds");
        }
        match groups.iter_mut().find(|g| g.1 == key) {
            Some(g) => {
                g.2 += 1;
                g.3.extend(age);
            }
            None => groups.push((proj, key, 1, age.into_iter().collect())),
        }
    }
    let local_version = local.map_or("unknown".to_string(), |i| text_d(devices[i].get("agentVersion")));
    let mut remote_groups: Vec<Value> = groups
        .into_iter()
        .map(|(mut proj, _, count, ages)| {
            let m = proj.as_object_mut().expect("object");
            m.insert("count".into(), json!(count));
            let min = ages.iter().copied().fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.min(b))));
            let max = ages.iter().copied().fold(None, |a: Option<f64>, b| Some(a.map_or(b, |a| a.max(b))));
            m.insert("newestRecordAgeSeconds".into(), min.map_or(Value::Null, num));
            m.insert("oldestRecordAgeSeconds".into(), max.map_or(Value::Null, num));
            proj
        })
        .collect();
    let priority = |g: &Value| {
        let version = g["softwareVersion"].as_str().unwrap_or("");
        if g["freshness"] == "stale" {
            0
        } else if version != local_version {
            1
        } else if version == "unknown" || g["runtime"] == "unknown" {
            2
        } else {
            3
        }
    };
    let s = |g: &Value, k: &str| js::string_or_empty(g.get(k));
    let age_cmp = |a: &Value, b: &Value| match (a.as_f64(), b.as_f64()) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, _) => std::cmp::Ordering::Greater,
        (_, None) => std::cmp::Ordering::Less,
        (Some(a), Some(b)) => a.total_cmp(&b),
    };
    remote_groups.sort_by(|a, b| {
        priority(a)
            .cmp(&priority(b))
            .then_with(|| b["count"].as_u64().cmp(&a["count"].as_u64()))
            .then_with(|| s(a, "softwareVersion").cmp(&s(b, "softwareVersion")))
            .then_with(|| s(a, "runtime").cmp(&s(b, "runtime")))
            .then_with(|| s(a, "platform").cmp(&s(b, "platform")))
            .then_with(|| s(a, "osName").cmp(&s(b, "osName")))
            .then_with(|| s(a, "osVersion").cmp(&s(b, "osVersion")))
            .then_with(|| s(a, "freshness").cmp(&s(b, "freshness")))
            .then_with(|| age_cmp(&a["newestRecordAgeSeconds"], &b["newestRecordAgeSeconds"]))
            .then_with(|| age_cmp(&a["oldestRecordAgeSeconds"], &b["oldestRecordAgeSeconds"]))
    });
    let total = remote_groups.len();
    remote_groups.truncate(MAX_REMOTE_GROUPS_IN_REPORT);
    json!({
        "summarySource": if source.is_empty() { "cached-hub-stats" } else { source },
        "summaryAvailable": true,
        "notApplicable": false,
        "deviceCount": devices.len(),
        "remoteDeviceCount": remote.len(),
        "includedRemoteGroupCount": remote_groups.len(),
        "omittedRemoteGroupCount": total - remote_groups.len(),
        "localDevice": local.map_or(Value::Null, |i| project_device_compatibility(&devices[i], stats, now)),
        "remoteGroups": remote_groups,
    })
}

fn is_not_configured(value: Option<&Value>) -> bool {
    let n = js::string_or_empty(value).trim().to_lowercase();
    n == "notconfigured" || n == "not-configured"
}

fn is_no_failure(value: Option<&Value>) -> bool {
    let n = if js::truthy(value) { js::string(value) } else { String::new() };
    let n = n.trim().to_lowercase();
    n.is_empty() || n == "none"
}

fn http_error_status(value: Option<&Value>) -> Option<i64> {
    value.and_then(Value::as_f64).filter(|v| v.fract() == 0.0 && (100.0..=599.0).contains(v)).map(|v| v as i64)
}

fn platform_error_code(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let ok = (2..=48).contains(&s.len())
        && s.chars().next().is_some_and(|c| c.is_ascii_uppercase())
        && s.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    ok.then(|| s.to_string())
}

/// `sanitizeLimitFailureDetail(detail)`
fn sanitize_limit_failure_detail(detail: Option<&Value>) -> Value {
    let Some(detail) = detail.filter(|d| d.is_object()) else { return Value::Null };
    let failures: Vec<Value> = arr(detail.get("failures"))
        .into_iter()
        .flatten()
        .take(MAX_LIMIT_FAILURE_ENTRIES)
        .filter_map(|e| {
            let kind = e.get("kind").and_then(Value::as_str).filter(|k| LIMIT_FAILURE_KINDS.contains(k))?;
            let mut m = Map::new();
            if js::truthy(e.get("source")) {
                m.insert("source".into(), json!(identifier(e.get("source"), "unknown")));
            }
            if js::truthy(e.get("stage")) {
                m.insert("stage".into(), json!(identifier(e.get("stage"), "unknown")));
            }
            m.insert("kind".into(), json!(kind));
            if let Some(s) = http_error_status(e.get("httpStatus")) {
                m.insert("httpStatus".into(), json!(s));
            }
            if let Some(c) = platform_error_code(e.get("code")) {
                m.insert("code".into(), json!(c));
            }
            Some(Value::Object(m))
        })
        .collect();
    let statuses: Vec<i64> = arr(detail.get("httpStatuses"))
        .into_iter()
        .flatten()
        .take(MAX_LIMIT_FAILURE_ENTRIES)
        .filter_map(|v| http_error_status(Some(v)))
        .collect();
    let codes: Vec<String> = arr(detail.get("networkCodes"))
        .into_iter()
        .flatten()
        .take(MAX_LIMIT_FAILURE_ENTRIES)
        .filter_map(|v| platform_error_code(Some(v)))
        .collect();
    json!({ "at": iso_timestamp(detail.get("at")), "failures": failures, "httpStatuses": statuses, "networkCodes": codes })
}

/// `projectLimitsDiagnostics(diagnostics)`
pub fn project_limits_diagnostics(d: &Value) -> Value {
    let providers = arr(d.get("providers")).cloned().unwrap_or_default();
    let projected: Vec<Value> = providers
        .iter()
        .take(MAX_LIMIT_PROVIDERS_IN_REPORT)
        .map(|p| {
            let raw = p.get("lastFailureCode").filter(|v| !v.is_null()).or_else(|| p.get("failureCode"));
            let not_configured = is_not_configured(raw);
            let failure = (!not_configured && !is_no_failure(raw) && js::truthy(raw)).then(|| identifier(raw, "unknown"));
            let last_success = iso_timestamp(p.get("lastSuccessAt"));
            let pending = js::number(p.get("pending"));
            let state = if js::truthy(p.get("active")) {
                "active"
            } else if pending > 0.0 {
                "pending"
            } else if failure.is_some() {
                "failed"
            } else if !last_success.is_null() {
                "ok"
            } else if not_configured {
                "not-configured"
            } else {
                "unknown"
            };
            let mut m = json!({
                "provider": identifier(p.get("provider"), "unknown"),
                "configured": p.get("configured") != Some(&json!(false)) && (!not_configured || !last_success.is_null()),
                "state": state,
                "accountCount": int_v(p.get("accountCount"), Some(0.0)),
                "pendingCount": int_v(p.get("pending"), Some(0.0)),
                "retryAttempt": int_v(p.get("retryAttempt"), Some(0.0)),
                "retryAt": match iso_timestamp(p.get("retryAt")) { Value::Null => json!("none"), v => v },
                "lastAttemptAt": iso_timestamp(p.get("lastAttemptAt")),
                "lastSuccessAt": last_success,
                "failureCode": failure.clone().unwrap_or_else(|| "none".into()),
            });
            if failure.is_some() {
                m["failureDetail"] = sanitize_limit_failure_detail(p.get("lastFailureDetail"));
            }
            m
        })
        .collect();
    json!({
        "enabled": d.get("enabled") != Some(&json!(false)),
        "active": int_v(d.get("active"), Some(0.0)),
        "maxConcurrency": int_v(d.get("maxConcurrency"), None),
        "queued": int_v(d.get("queued"), Some(0.0)),
        "omittedProviderCount": providers.len().saturating_sub(MAX_LIMIT_PROVIDERS_IN_REPORT),
        "providers": projected,
    })
}

/// `sanitizeFinding(finding)`
fn sanitize_finding(f: &Value) -> Value {
    let code = text(f.get("code"), "unknown", 64);
    let mut m = Map::new();
    m.insert("code".into(), json!(if FINDING_CODES.contains(&code.as_str()) { code } else { "unknown".into() }));
    for key in ["client", "provider", "detailCode"] {
        if js::truthy(f.get(key)) {
            m.insert(key.into(), json!(identifier(f.get(key), "unknown")));
        }
    }
    Value::Object(m)
}

fn sanitize_wsl(status: Option<&Value>, platform: &str) -> Value {
    if !platform.is_empty() && platform != "win32" {
        return json!("not-applicable");
    }
    let Some(s) = status.filter(|s| s.is_object()) else { return json!("unknown") };
    let list = |k: &str| -> Vec<String> {
        arr(s.get(k))
            .map(|l| {
                l.iter()
                    .map(|c| identifier(Some(c), ""))
                    .filter(|c| !c.is_empty())
                    .take(MAX_CLIENTS_IN_REPORT)
                    .collect()
            })
            .unwrap_or_default()
    };
    let (detected, with_data) = (list("detected"), list("withData"));
    json!({
        "state": choice(s.get("state"), &["disabled", "unavailable", "active", "no-data", "ok", "not-applicable"], "unknown"),
        "detectedClientCount": detected.len(),
        "withDataClientCount": with_data.len(),
        "detectedClients": detected,
        "withDataClients": with_data,
        "observedAt": iso_timestamp(s.get("observedAt")),
    })
}

fn code_or(value: Option<&Value>, fallback: Value) -> Value {
    if js::truthy(value) { json!(identifier(value, "unknown")) } else { fallback }
}

fn sanitize_collector(c: &Value, platform: &str) -> Value {
    let c = Some(c);
    json!({
        "detailsAvailable": get(c, "detailsAvailable") != Some(&json!(false)),
        "state": choice(get(c, "state"), &["stopped", "running", "idle", "failed", "stale", "unavailable"], "unknown"),
        "collectionMode": choice(get(c, "collectionMode"), &["live", "smart", "interval"], "unknown"),
        "intervalMs": bounded_number(get(c, "intervalMs")),
        "watchDebounceMs": bounded_number(get(c, "watchDebounceMs")),
        "watchEnabled": get(c, "watchEnabled") == Some(&json!(true)),
        "watchMode": choice(get(c, "watchMode"), &["native", "polling", "interval", "disabled"], "unknown"),
        "watchFallbackCode": code_or(get(c, "watchFallbackCode"), json!("none")),
        "lastWatchFailureCode": code_or(get(c, "lastWatchFailureCode"), json!("none")),
        "tickInFlight": get(c, "tickInFlight") == Some(&json!(true)),
        "tickPending": get(c, "tickPending") == Some(&json!(true)),
        "lastTickReasonCode": code_or(get(c, "lastTickReasonCode"), Value::Null),
        "lastTickScope": code_or(get(c, "lastTickScope"), Value::Null),
        "lastTickAttemptAt": iso_timestamp(get(c, "lastTickAttemptAt")),
        "lastTickSuccessAt": iso_timestamp(get(c, "lastTickSuccessAt")),
        "lastTickFailureAt": match iso_timestamp(get(c, "lastTickFailureAt")) { Value::Null => json!("none"), v => v },
        "lastTickDurationMs": bounded_number(get(c, "lastTickDurationMs")),
        "lastFullScanAt": iso_timestamp(get(c, "lastFullScanAt")),
        "lastHistoryAttemptAt": iso_timestamp(get(c, "lastHistoryAttemptAt")),
        "lastHistorySuccessAt": iso_timestamp(get(c, "lastHistorySuccessAt")),
        "lastHistoryFailureCode": code_or(get(c, "lastHistoryFailureCode"), json!("none")),
        "lastHistoryScanDurationMs": bounded_number(get(c, "lastHistoryScanDurationMs")),
        "lastFailureCode": code_or(get(c, "lastFailureCode"), json!("none")),
        "wslStatus": sanitize_wsl(get(c, "wslStatus"), platform),
    })
}

fn sanitize_client(c: &Value) -> Value {
    let c = Some(c);
    let checks: Vec<Value> = arr(get(c, "sourceChecks"))
        .map(|l| {
            l.iter()
                .take(MAX_SOURCE_CHECKS_IN_REPORT)
                .map(|ch| {
                    json!({
                        "id": identifier(ch.get("id"), "unknown"),
                        "state": choice(ch.get("state"), &["found", "missing", "unknown"], "unknown"),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let codes: Vec<String> = arr(get(c, "diagnosticCodes"))
        .map(|l| l.iter().map(|v| identifier(Some(v), "")).filter(|v| !v.is_empty()).take(4).collect())
        .unwrap_or_default();
    let cs = state_in(get(c, "collectionState"), &COLLECTION_STATES);
    let [stage, detail, exit] =
        sync_failure_fields(&cs, get(c, "syncFailureStage"), get(c, "syncDetailCode"), get(c, "syncExitCode"));
    let tokens = get(c, "tokens");
    json!({
        "client": identifier(get(c, "client"), "unknown"),
        "healthEntryAvailable": get(c, "healthEntryAvailable") == Some(&json!(true)),
        "overall": state_in(get(c, "overall"), &CLIENT_STATES),
        "sourceState": state_in(get(c, "sourceState"), &SOURCE_STATES),
        "detectedCount": bounded_count0(get(c, "detectedCount")),
        "checkedCount": bounded_count0(get(c, "checkedCount")),
        "sourceChecks": checks,
        "collectionState": cs,
        "syncFailureStage": stage,
        "syncDetailCode": detail,
        "syncExitCode": exit,
        "lastAttemptAt": iso_timestamp(get(c, "lastAttemptAt")),
        "lastSuccessAt": iso_timestamp(get(c, "lastSuccessAt")),
        "lastActivityDay": text(get(c, "lastActivityDay"), "unknown", 16),
        "observedAt": iso_timestamp(get(c, "observedAt")),
        "tokens": {
            "today": bounded_large(get(tokens, "today")),
            "month": bounded_large(get(tokens, "month")),
            "allTime": bounded_large(get(tokens, "allTime")),
        },
        "diagnosticCodes": codes,
    })
}

fn safe_compat(d: Option<&Value>) -> Value {
    let Some(d) = d.filter(|d| d.is_object()) else { return Value::Null };
    json!({
        "softwareVersion": text_d(d.get("softwareVersion")),
        "runtime": identifier(d.get("runtime"), "unknown"),
        "platform": text_d(d.get("platform")),
        "osName": text_d(d.get("osName")),
        "osVersion": text_d(d.get("osVersion")),
        "recordAgeSeconds": bounded_count(d.get("recordAgeSeconds"), None),
        "freshness": choice(d.get("freshness"), &["fresh", "stale", "unknown"], "unknown"),
    })
}

fn sanitize_hub_devices(d: &Value) -> Value {
    let raw_groups = arr(d.get("remoteGroups")).cloned().unwrap_or_default();
    let groups: Vec<Value> = raw_groups
        .iter()
        .take(MAX_REMOTE_GROUPS_IN_REPORT)
        .map(|g| {
            let mut c = match safe_compat(Some(g)) {
                Value::Object(m) => m,
                _ => Map::new(),
            };
            c.shift_remove("recordAgeSeconds");
            c.insert("count".into(), bounded_count0(g.get("count")));
            c.insert("newestRecordAgeSeconds".into(), bounded_count(g.get("newestRecordAgeSeconds"), None));
            c.insert("oldestRecordAgeSeconds".into(), bounded_count(g.get("oldestRecordAgeSeconds"), None));
            Value::Object(c)
        })
        .collect();
    let omitted = bounded_count0(d.get("omittedRemoteGroupCount")).as_f64().unwrap_or(0.0)
        + raw_groups.len().saturating_sub(MAX_REMOTE_GROUPS_IN_REPORT) as f64;
    json!({
        "summarySource": choice(d.get("summarySource"), &["cached-hub-stats", "same-process-hub-cache", "same-process-hub", "icloud-sync-cache", "not-applicable"], "unknown"),
        "summaryAvailable": d.get("summaryAvailable") == Some(&json!(true)),
        "notApplicable": d.get("notApplicable") == Some(&json!(true)) || d.get("summarySource") == Some(&json!("not-applicable")),
        "deviceCount": bounded_count0(d.get("deviceCount")),
        "remoteDeviceCount": bounded_count0(d.get("remoteDeviceCount")),
        "includedRemoteGroupCount": bounded_count(d.get("includedRemoteGroupCount"), Some(groups.len() as f64)),
        "omittedRemoteGroupCount": num(omitted),
        "localDevice": safe_compat(d.get("localDevice")),
        "remoteGroups": groups,
    })
}

fn sanitize_journal(j: &Value) -> Value {
    let raw = arr(j.get("events")).cloned().unwrap_or_default();
    let events: Vec<Value> = raw[raw.len().saturating_sub(MAX_JOURNAL_EVENTS_IN_REPORT)..]
        .iter()
        .map(|e| {
            let mut m = Map::new();
            m.insert("at".into(), iso_timestamp(e.get("at")));
            m.insert("subsystem".into(), json!(identifier(e.get("subsystem"), "unknown")));
            m.insert("code".into(), json!(identifier(e.get("code"), "unknown")));
            for key in ["detailCode", "scope", "client", "provider"] {
                if js::truthy(e.get(key)) {
                    m.insert(key.into(), json!(identifier(e.get(key), "unknown")));
                }
            }
            if js::truthy(e.get("modeAtEvent")) {
                m.insert(
                    "modeAtEvent".into(),
                    json!(choice(e.get("modeAtEvent"), &["local", "client", "host", "icloud"], "unknown")),
                );
            }
            if e.get("durationMs").is_some() {
                m.insert("durationMs".into(), bounded_number(e.get("durationMs")));
            }
            Value::Object(m)
        })
        .collect();
    let omitted = bounded_count0(j.get("omittedCount")).as_f64().unwrap_or(0.0)
        + raw.len().saturating_sub(MAX_JOURNAL_EVENTS_IN_REPORT) as f64;
    json!({
        "capacity": bounded_count(j.get("capacity"), Some(20.0)),
        "startedAt": iso_timestamp(j.get("startedAt")),
        "omittedCount": num(omitted),
        "events": events,
    })
}

fn sanitize_process_group(g: Option<&Value>, private: bool) -> Value {
    let mut m = json!({
        "count": bounded_count0(get(g, "count")),
        "workingSetMb": bounded_number(get(g, "workingSetMb")),
        "peakWorkingSetMaxMb": bounded_number(get(g, "peakWorkingSetMaxMb")),
        "cpuPercent": bounded_number(get(g, "cpuPercent")),
    });
    if private {
        m["privateMemoryMb"] = bounded_number(get(g, "privateMemoryMb"));
    }
    m
}

fn sanitize_resources(r: &Value) -> Value {
    let private = r.get("privateMemorySupported") == Some(&json!(true));
    let g = r.get("processGroups");
    json!({
        "capturedAt": iso_timestamp(r.get("capturedAt")),
        "resourceSnapshotScope": choice(r.get("resourceSnapshotScope"), &["electron-widget"], "unknown"),
        "resourceSampleKind": choice(r.get("resourceSampleKind"), &["interval"], "unknown"),
        "cpuSampleDurationMs": bounded_number(r.get("cpuSampleDurationMs")),
        "systemTotalMemoryMb": bounded_number(r.get("systemTotalMemoryMb")),
        "systemFreeMemoryMb": bounded_number(r.get("systemFreeMemoryMb")),
        "processCount": bounded_count0(r.get("processCount")),
        "aggregateWorkingSetMb": bounded_number(r.get("aggregateWorkingSetMb")),
        "aggregateCpuPercent": bounded_number(r.get("aggregateCpuPercent")),
        "processGroups": {
            "browser": sanitize_process_group(get(g, "browser"), private),
            "tab": sanitize_process_group(get(g, "tab"), private),
            "gpu": sanitize_process_group(get(g, "gpu"), private),
            "utility": sanitize_process_group(get(g, "utility"), private),
            "other": sanitize_process_group(get(g, "other"), private),
        },
    })
}

fn archive_presence(v: Option<&Value>) -> Value {
    if let Some(Value::Bool(b)) = v {
        return json!(b);
    }
    json!(choice(v, &["unknown", "not-applicable"], "unknown"))
}

fn sanitize_workload(w: &Value) -> Value {
    json!({
        "sessionArchiveEnabled": w.get("sessionArchiveEnabled") != Some(&json!(false)),
        "sessionArchivePresent": archive_presence(w.get("sessionArchivePresent")),
        "sessionArchiveFileSizeBytes": if w.get("sessionArchiveFileSizeBytes") == Some(&json!("not-applicable")) {
            json!("not-applicable")
        } else {
            bounded_large(w.get("sessionArchiveFileSizeBytes"))
        },
        "sessionArchiveSessionCount": bounded_large(w.get("sessionArchiveSessionCount")),
        "sessionArchiveCountSource": choice(w.get("sessionArchiveCountSource"), &["loaded-memory", "not-loaded", "not-enabled", "unavailable"], "unknown"),
        "lastSessionArchiveUpdateDurationMs": bounded_number(w.get("lastSessionArchiveUpdateDurationMs")),
        "lastSessionArchiveUpdateAt": iso_timestamp(w.get("lastSessionArchiveUpdateAt")),
        "lastSessionArchiveFailureCode": code_or(w.get("lastSessionArchiveFailureCode"), Value::Null),
        "lastCollectorTickDurationMs": bounded_number(w.get("lastCollectorTickDurationMs")),
        "lastCollectorTickScope": code_or(w.get("lastCollectorTickScope"), Value::Null),
        "lastHistoryScanDurationMs": bounded_number(w.get("lastHistoryScanDurationMs")),
    })
}

fn tri(v: Option<&Value>) -> Value {
    match v {
        None | Some(Value::Null) => Value::Null,
        Some(v) => json!(v == &json!(true)),
    }
}

fn sanitize_storage(s: &Value) -> Value {
    json!({
        "settingsReadable": s.get("settingsReadable") != Some(&json!(false)),
        "settingsWritable": tri(s.get("settingsWritable")),
        "archiveReadable": tri(s.get("archiveReadable")),
        "archiveWritable": tri(s.get("archiveWritable")),
        "archiveStatFailureCode": code_or(s.get("archiveStatFailureCode"), Value::Null),
    })
}

/// `safeIcloudRoot(value)`: only `~/…/Token Monitor/sync-v1` survives.
fn safe_icloud_root(v: Option<&Value>) -> String {
    let raw = if js::truthy(v) { js::string(v) } else { String::new() };
    let raw = raw.trim();
    let ok = raw.strip_prefix("~/").and_then(|r| r.strip_suffix("Token Monitor/sync-v1")).is_some_and(|mid| {
        mid.is_empty()
            || (mid.ends_with('/')
                && mid[..mid.len() - 1]
                    .split('/')
                    .all(|seg| !seg.is_empty() && !seg.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)))
    });
    if ok { raw.to_string() } else { "[redacted]/Token Monitor/sync-v1".into() }
}

fn safe_icloud_revision(v: Option<&Value>) -> Value {
    let raw = if js::truthy(v) { js::string(v) } else { String::new() };
    let raw = raw.trim();
    let digits: String = raw.chars().take_while(char::is_ascii_digit).collect();
    if !digits.is_empty() && raw[digits.len()..].starts_with(':') {
        json!(format!("{digits}:[redacted]"))
    } else {
        Value::Null
    }
}

fn sanitize_icloud(v: &Value) -> Value {
    json!({
        "state": choice(v.get("state"), &["available", "unavailable", "initializing", "waiting", "error", "stopped", "unsupported", "starting"], "unknown"),
        "availability": choice(v.get("availability"), &["available", "unavailable", "unknown"], "unknown"),
        "supported": v.get("supported") == Some(&json!(true)),
        "reason": code_or(v.get("reason"), Value::Null),
        "root": safe_icloud_root(v.get("root")),
        "deviceCount": bounded_count0(v.get("deviceCount")),
        "lastSuccessfulReconciliation": iso_timestamp(v.get("lastSuccessfulReconciliation")),
        "lastWriteAt": iso_timestamp(v.get("lastWriteAt")),
        "lastErrorCategory": code_or(v.get("lastErrorCategory"), Value::Null),
        "lastReconcileErrorCategory": code_or(v.get("lastReconcileErrorCategory"), Value::Null),
        "lastSubscriptionReconcileErrorCategory": code_or(v.get("lastSubscriptionReconcileErrorCategory"), Value::Null),
        "watcher": choice(v.get("watcher"), &["active", "starting", "unavailable", "inactive"], "unknown"),
        "reconciliation": choice(v.get("reconciliation"), &["idle", "running"], "unknown"),
        "subscriptionRevision": safe_icloud_revision(v.get("subscriptionRevision")),
    })
}

fn limit_failure_kind(detail: Option<&Value>) -> Option<String> {
    arr(get(detail, "failures"))?
        .iter()
        .filter_map(|e| e.get("kind").and_then(Value::as_str))
        .find(|k| LIMIT_FAILURE_KINDS.contains(k))
        .map(String::from)
}

/// `deriveDiagnosticFindings(snapshot, nowMs)`
pub fn derive_findings(snapshot: &Value, now: i64) -> Vec<Value> {
    let mut findings = Vec::new();
    let mut add = |f: Value| findings.push(sanitize_finding(&f));
    let collector = &snapshot["collector"];
    if collector.get("detailsAvailable") != Some(&json!(false)) {
        let no_failure = is_no_failure(collector.get("lastFailureCode"));
        if !no_failure {
            add(json!({ "code": "collector-failed" }));
        }
        let age = age_seconds(collector.get("lastTickSuccessAt"), now);
        let interval = finite(collector.get("intervalMs")).unwrap_or(0.0);
        let never = !js::truthy(collector.get("lastTickSuccessAt"));
        if (never || age.is_some_and(|a| interval > 0.0 && a * 1000.0 > (interval * 2.0).max(60_000.0))) && no_failure {
            add(json!({ "code": "collector-stale" }));
        }
        let fallback = collector.get("watchFallbackCode");
        if collector.get("watchMode") == Some(&json!("polling")) && js::truthy(fallback) && !is_no_failure(fallback) {
            add(json!({ "code": "watcher-polling-fallback", "detailCode": fallback }));
        }
        if collector.get("watchMode") == Some(&json!("interval")) {
            let mut f = json!({ "code": "watcher-interval-fallback" });
            if !is_no_failure(fallback) {
                f["detailCode"] = fallback.cloned().unwrap_or(Value::Null);
            }
            add(f);
        }
        let watch = collector.get("lastWatchFailureCode");
        if js::truthy(watch) && !is_no_failure(watch) {
            add(json!({ "code": "watcher-rebuild-failed" }));
        }
    }
    let topology = &snapshot["topology"];
    if topology.get("streamState") == Some(&json!("disconnected")) {
        add(json!({ "code": "stream-disconnected", "detailCode": topology.get("lastStreamFailureCode") }));
    }
    for client in arr(snapshot.pointer("/clients/clients")).into_iter().flatten() {
        if client.get("collectionState") != Some(&json!("failed")) {
            continue;
        }
        let detail = arr(client.get("diagnosticCodes"))
            .into_iter()
            .flatten()
            .map(|c| js::string_or_empty(Some(c)).trim().to_lowercase())
            .find(|c| SELF_SYNC_FAILURE_CODES.contains(&c.as_str()));
        if let Some(detail) = detail {
            add(json!({ "code": "client-sync-failed", "client": client.get("client"), "detailCode": detail }));
        }
    }
    for p in arr(snapshot.pointer("/limits/providers")).into_iter().flatten() {
        let failure = p.get("failureCode").filter(|v| js::truthy(Some(v))).or_else(|| p.get("lastFailureCode"));
        if !is_no_failure(failure) && !is_not_configured(failure) {
            let detail = limit_failure_kind(
                p.get("lastFailureDetail").filter(|v| js::truthy(Some(v))).or_else(|| p.get("failureDetail")),
            );
            let mut f = json!({ "code": "limits-provider-failed", "provider": p.get("provider") });
            if let Some(d) = detail {
                f["detailCode"] = json!(d);
            }
            add(f);
        }
    }
    let workload = &snapshot["workload"];
    if workload.get("sessionArchiveEnabled") != Some(&json!(false))
        && snapshot.pointer("/usage/usageOwner") == Some(&json!("electron-widget"))
        && !is_no_failure(workload.get("lastSessionArchiveFailureCode"))
    {
        add(
            json!({ "code": "storage-archive-write-failed", "detailCode": workload.get("lastSessionArchiveFailureCode") }),
        );
    }
    findings
}

/// `sanitizeDiagnosticSnapshot(input)`
pub fn sanitize_snapshot(input: &Value) -> Value {
    let empty = json!({});
    let part = |k: &str| input.get(k).filter(|v| v.is_object()).unwrap_or(&empty);
    let report = part("report");
    let env = part("environment");
    let config = part("configuration");
    let topology = part("topology");
    let usage = part("usage");
    let clients = part("clients");
    let platform = text_d(env.get("platform"));
    let hub_runtime = input.pointer("/hub/runtime").unwrap_or(&empty);
    let cache_age =
        |v: Option<&Value>| if v == Some(&json!("not-applicable")) { json!("not-applicable") } else { int_v(v, None) };
    let raw_clients = arr(clients.get("clients")).cloned().unwrap_or_default();
    json!({
        "report": {
            "schemaVersion": DIAGNOSTIC_SCHEMA_VERSION,
            "redactionVersion": DIAGNOSTIC_REDACTION_VERSION,
            "generatedAt": match iso_timestamp(report.get("generatedAt")) {
                Value::Null => json!(js::iso(chrono::Utc::now().timestamp_millis())),
                v => v,
            },
            "timezone": text_d(report.get("timezone")),
            "reportCompleteness": text_d(report.get("reportCompleteness")),
            "usageCompleteness": text_d(report.get("usageCompleteness")),
            "limitsCompleteness": text_d(report.get("limitsCompleteness")),
            "journalScope": text_d(report.get("journalScope")),
            "journalStartedAt": iso_timestamp(report.get("journalStartedAt")),
            "journalOmittedCount": int_v(report.get("journalOmittedCount"), Some(0.0)),
        },
        "environment": {
            "appVersion": text_d(env.get("appVersion")),
            "electronVersion": text_d(env.get("electronVersion")),
            "nodeVersion": text_d(env.get("nodeVersion")),
            "chromiumVersion": text_d(env.get("chromiumVersion")),
            "tokscaleVersion": text_d(env.get("tokscaleVersion")),
            "tokscaleSource": text_d(env.get("tokscaleSource")),
            "tokscaleBundledBuild": text(env.get("tokscaleBundledBuild"), "none", MAX_TEXT_LENGTH),
            "packaged": env.get("packaged") == Some(&json!(true)),
            "platform": platform,
            "osName": text_d(env.get("osName")),
            "osVersion": text_d(env.get("osVersion")),
            "architecture": text_d(env.get("architecture")),
            "languageSetting": text(env.get("languageSetting").filter(|v| !v.is_null()).or_else(|| env.get("locale")), "auto", MAX_TEXT_LENGTH),
            "resolvedLocale": text_d(env.get("resolvedLocale")),
            "appUptimeSeconds": int_v(env.get("appUptimeSeconds"), None),
        },
        "configuration": {
            "configurationSource": text(config.get("configurationSource"), "unknown", 64),
            "allTimeSince": date_key(config.get("allTimeSince")),
            "historyEnabled": bool_or_unknown(config.get("historyEnabled")),
            "historyIntervalMs": int_v(config.get("historyIntervalMs"), None),
            "projectsEnabled": bool_or_unknown(config.get("projectsEnabled")),
            "wslScanEnabled": bool_or_unknown(config.get("wslScanEnabled")),
            "syncUploadIntervalMs": int_v(config.get("syncUploadIntervalMs"), None),
            "limitsRefreshMode": text(config.get("limitsRefreshMode"), "unknown", 16),
            "limitsRefreshMs": int_v(config.get("limitsRefreshMs"), None),
            // Where provider traffic is routed from, never the proxy URL.
            "networkProxySource": config.get("networkProxySource").and_then(Value::as_str)
                .filter(|s| NETWORK_PROXY_SOURCES.contains(s)).unwrap_or("unknown"),
            "claudeCliFallbackEnabled": bool_or_unknown(config.get("claudeCliFallbackEnabled")),
        },
        "topology": {
            "hubMode": text_d(topology.get("hubMode")),
            "hubTarget": text_d(topology.get("hubTarget")),
            "hubTransport": text_d(topology.get("hubTransport")),
            "icloudWidgetProducerActive": topology.get("icloudWidgetProducerActive") == Some(&json!(true)),
            "usageOwner": text_d(topology.get("usageOwner")),
            "limitsOwner": text_d(topology.get("limitsOwner")),
            "streamState": text_d(topology.get("streamState")),
            "lastStreamFailureCode": text(topology.get("lastStreamFailureCode"), "none", 64),
            "embeddedHubRunning": topology.get("embeddedHubRunning") == Some(&json!(true)),
            "hubStatsCacheAgeSeconds": cache_age(topology.get("hubStatsCacheAgeSeconds")),
        },
        "hub": {
            "runtime": {
                "hubKind": text_d(hub_runtime.get("hubKind")),
                "hubSoftwareVersion": text_d(hub_runtime.get("hubSoftwareVersion")),
                "hubSoftwareVersionSource": text_d(hub_runtime.get("hubSoftwareVersionSource")),
                "hubTarget": text_d(hub_runtime.get("hubTarget")),
                "hubTransport": text_d(hub_runtime.get("hubTransport")),
                "streamState": text_d(hub_runtime.get("streamState")),
                "hubStatsCacheAgeSeconds": cache_age(hub_runtime.get("hubStatsCacheAgeSeconds")),
            },
            "devices": sanitize_hub_devices(input.pointer("/hub/devices").unwrap_or(&empty)),
        },
        "icloud": sanitize_icloud(part("icloud")),
        "usage": {
            "usageOwner": text_d(usage.get("usageOwner")),
            "localUsageRuntimePresent": usage.get("localUsageRuntimePresent") == Some(&json!(true)),
            "usageRefreshAllowed": usage.get("usageRefreshAllowed") == Some(&json!(true)),
            "usageCompleteness": text_d(usage.get("usageCompleteness")),
            "usageJournalAvailable": usage.get("usageJournalAvailable") == Some(&json!(true)),
            "localRecordAgeSeconds": int_v(usage.get("localRecordAgeSeconds"), None),
            "usageObservationAgeSeconds": int_v(usage.get("usageObservationAgeSeconds"), None),
            "usageStaleAfterSeconds": int_v(usage.get("usageStaleAfterSeconds"), None),
            "limitsOwner": text_d(usage.get("limitsOwner")),
            "limitsCompleteness": text_d(usage.get("limitsCompleteness")),
        },
        "collector": sanitize_collector(part("collector"), &platform),
        "clients": {
            "available": clients.get("available") == Some(&json!(true)),
            "observedAt": iso_timestamp(clients.get("observedAt")),
            "trackedClientCount": int_v(clients.get("trackedClientCount"), Some(0.0)),
            "healthEntryCount": int_v(clients.get("healthEntryCount"), Some(0.0)),
            "missingHealthEntryCount": int_v(clients.get("missingHealthEntryCount"), Some(0.0)),
            "omittedClientCount": num(integer(clients.get("omittedClientCount"), Some(0.0)).unwrap_or(0.0).max(0.0)
                + raw_clients.len().saturating_sub(MAX_CLIENTS_IN_REPORT) as f64),
            "counts": {
                "healthy": bounded_count0(clients.pointer("/counts/healthy")),
                "waiting": bounded_count0(clients.pointer("/counts/waiting")),
                "attention": bounded_count0(clients.pointer("/counts/attention")),
                "unavailable": bounded_count0(clients.pointer("/counts/unavailable")),
                "unknown": bounded_count0(clients.pointer("/counts/unknown")),
            },
            "clients": raw_clients.iter().take(MAX_CLIENTS_IN_REPORT).map(sanitize_client).collect::<Vec<_>>(),
        },
        "limits": project_limits_diagnostics(part("limits")),
        "findings": arr(input.get("findings")).map(|l| l.iter().map(sanitize_finding).collect::<Vec<_>>()).unwrap_or_default(),
        "journal": sanitize_journal(part("journal")),
        "resources": sanitize_resources(part("resources")),
        "workload": sanitize_workload(part("workload")),
        "storage": sanitize_storage(part("storage")),
    })
}

// ---- text rendering --------------------------------------------------------

/// `lineValue(value)`
fn line_value(v: &Value) -> String {
    match v {
        Value::Null => "unknown".into(),
        Value::String(s) if s.is_empty() => "unknown".into(),
        Value::Bool(b) => b.to_string(),
        v => text(Some(v), "unknown", MAX_TEXT_LENGTH),
    }
}

fn line(key: &str, v: &Value, indent: &str) -> String {
    format!("{indent}{key}: {}", line_value(v))
}

fn section(title: &str, lines: Vec<String>) -> String {
    let mut out = vec![format!("[{title}]")];
    out.extend(lines);
    out.push(String::new());
    out.join("\n")
}

fn entries(v: &Value) -> Vec<String> {
    v.as_object().map(|m| m.iter().map(|(k, v)| line(k, v, "")).collect()).unwrap_or_default()
}

fn format_client(c: &Value) -> String {
    let i = "    ";
    let failed = c["collectionState"] == "failed";
    let mut lines = vec![
        format!("  - {}", line("client", &c["client"], "")),
        line("overall", &c["overall"], i),
        line("healthEntryAvailable", &c["healthEntryAvailable"], i),
        line("sourceState", &c["sourceState"], i),
        line("detectedCount", &c["detectedCount"], i),
        line("checkedCount", &c["checkedCount"], i),
        line("collectionState", &c["collectionState"], i),
    ];
    if failed && js::truthy(c.get("syncFailureStage")) {
        lines.push(line("syncFailureStage", &c["syncFailureStage"], i));
    }
    if failed && js::truthy(c.get("syncDetailCode")) {
        lines.push(line("syncDetailCode", &c["syncDetailCode"], i));
    }
    if failed && !c["syncExitCode"].is_null() {
        lines.push(line("syncExitCode", &c["syncExitCode"], i));
    }
    let codes: Vec<String> =
        c["diagnosticCodes"].as_array().into_iter().flatten().map(|v| js::string(Some(v))).collect();
    lines.extend([
        line("lastAttemptAt", &c["lastAttemptAt"], i),
        line("lastSuccessAt", &c["lastSuccessAt"], i),
        line("lastActivityDay", &c["lastActivityDay"], i),
        line("todayTokens", &c["tokens"]["today"], i),
        line("monthTokens", &c["tokens"]["month"], i),
        line("allTimeTokens", &c["tokens"]["allTime"], i),
        line("diagnosticCodes", &json!(if codes.is_empty() { "none".into() } else { codes.join(", ") }), i),
    ]);
    if let Some(checks) = c["sourceChecks"].as_array().filter(|l| !l.is_empty()) {
        lines.push("    sourceChecks:".into());
        for ch in checks {
            lines.push(format!("      {}: {}", text_d(ch.get("id")), text_d(ch.get("state"))));
        }
    }
    lines.join("\n")
}

fn format_failure_detail(d: &Value) -> Vec<String> {
    if d.is_null() {
        return Vec::new();
    }
    let i = "    ";
    let mut lines = vec![line("failureDetailAt", &d["at"], i)];
    if let Some(failures) = d["failures"].as_array().filter(|l| !l.is_empty()) {
        lines.push("    failures:".into());
        for e in failures {
            let parts: Vec<String> = ["source", "stage", "kind", "httpStatus", "code"]
                .iter()
                .filter_map(|k| e.get(*k).map(|v| format!("{k}={}", js::string(Some(v)))))
                .collect();
            lines.push(format!("      - {}", parts.join(" ")));
        }
    }
    let join = |k: &str| {
        d[k].as_array()
            .filter(|l| !l.is_empty())
            .map(|l| l.iter().map(|v| js::string(Some(v))).collect::<Vec<_>>().join(", "))
    };
    if let Some(s) = join("httpStatuses") {
        lines.push(line("observedHttpErrors", &json!(s), i));
    }
    if let Some(s) = join("networkCodes") {
        lines.push(line("observedNetworkErrors", &json!(s), i));
    }
    lines
}

fn format_provider(p: &Value) -> String {
    let i = "    ";
    let mut lines = vec![format!("  - {}", line("provider", &p["provider"], ""))];
    for k in [
        "state",
        "configured",
        "accountCount",
        "pendingCount",
        "retryAttempt",
        "retryAt",
        "lastAttemptAt",
        "lastSuccessAt",
        "failureCode",
    ] {
        lines.push(line(k, &p[k], i));
    }
    lines.extend(format_failure_detail(p.get("failureDetail").unwrap_or(&Value::Null)));
    lines.join("\n")
}

fn format_remote_group(g: &Value) -> String {
    let i = "    ";
    let mut lines = vec![format!("  - {}", line("count", &g["count"], ""))];
    for k in [
        "softwareVersion",
        "runtime",
        "platform",
        "osName",
        "osVersion",
        "freshness",
        "newestRecordAgeSeconds",
        "oldestRecordAgeSeconds",
    ] {
        lines.push(line(k, &g[k], i));
    }
    lines.join("\n")
}

fn format_process_group(name: &str, g: &Value) -> String {
    let i = "  ";
    let mut lines = vec![format!("{name}:")];
    for k in ["count", "workingSetMb", "peakWorkingSetMaxMb", "cpuPercent"] {
        lines.push(line(k, &g[k], i));
    }
    if let Some(v) = g.get("privateMemoryMb") {
        lines.push(line("privateMemoryMb", v, i));
    }
    lines.join("\n")
}

struct Selected {
    clients: Vec<Value>,
    providers: Vec<Value>,
    groups: Vec<Value>,
    events: Vec<Value>,
}

fn count(v: &Value) -> i64 {
    v.as_f64().unwrap_or(0.0) as i64
}

fn render_report(s: &Value, sel: &Selected) -> String {
    let list_len = |p: &str| s.pointer(p).and_then(Value::as_array).map_or(0, Vec::len) as i64;
    let omitted_clients =
        count(&s["clients"]["omittedClientCount"]) + list_len("/clients/clients") - sel.clients.len() as i64;
    let omitted_providers =
        count(&s["limits"]["omittedProviderCount"]) + list_len("/limits/providers") - sel.providers.len() as i64;
    let omitted_groups = count(&s["hub"]["devices"]["omittedRemoteGroupCount"]) + list_len("/hub/devices/remoteGroups")
        - sel.groups.len() as i64;
    let omitted_events = list_len("/journal/events") - sel.events.len() as i64;
    let truncated = omitted_clients + omitted_providers + omitted_groups + omitted_events > 0;
    let journal_omitted =
        count(&s["report"]["journalOmittedCount"]) + count(&s["journal"]["omittedCount"]) + omitted_events;
    let r = &s["report"];
    let mut lines: Vec<String> = vec!["Token Monitor Diagnostic Report".into()];
    for k in [
        "schemaVersion",
        "redactionVersion",
        "generatedAt",
        "timezone",
        "reportCompleteness",
        "usageCompleteness",
        "limitsCompleteness",
        "journalScope",
        "journalStartedAt",
    ] {
        lines.push(line(k, &r[k], ""));
    }
    lines.extend([
        line("journalOmittedCount", &json!(journal_omitted), ""),
        line("findingCount", &json!(s["findings"].as_array().map_or(0, Vec::len)), ""),
        line("includedClientCount", &json!(sel.clients.len()), ""),
        line("omittedClientCount", &json!(omitted_clients), ""),
        line("includedLimitProviderCount", &json!(sel.providers.len()), ""),
        line("omittedLimitProviderCount", &json!(omitted_providers), ""),
        line("includedRemoteGroupCount", &json!(sel.groups.len()), ""),
        line("omittedRemoteGroupCount", &json!(omitted_groups), ""),
        line("includedJournalEventCount", &json!(sel.events.len()), ""),
        line("truncated", &json!(truncated), ""),
        String::new(),
    ]);
    lines.push(section("Environment", entries(&s["environment"])));
    lines.push(section("Configuration", entries(&s["configuration"])));
    lines.push(section("iCloud Sync", entries(&s["icloud"])));
    lines.push(section("Hub Runtime", entries(&s["hub"]["runtime"])));
    let hd = &s["hub"]["devices"];
    let mut hub_lines = if hd["notApplicable"] == true {
        vec![line("notApplicable", &json!(true), "")]
    } else {
        vec![
            line("summarySource", &hd["summarySource"], ""),
            line("summaryAvailable", &hd["summaryAvailable"], ""),
            line("deviceCount", &hd["deviceCount"], ""),
            line("remoteDeviceCount", &hd["remoteDeviceCount"], ""),
            line("includedRemoteGroupCount", &json!(sel.groups.len()), ""),
            line("omittedRemoteGroupCount", &json!(omitted_groups), ""),
        ]
    };
    if hd["notApplicable"] != true {
        match hd["localDevice"].as_object() {
            Some(local) => {
                hub_lines.push("localDevice:".into());
                hub_lines.extend(local.iter().map(|(k, v)| line(k, v, "  ")));
            }
            None => hub_lines.push(line("localDevice", &json!("unavailable"), "")),
        }
        hub_lines.push("remoteGroups:".into());
        hub_lines.extend(sel.groups.iter().map(format_remote_group));
    }
    lines.push(section("Hub Devices", hub_lines));
    let mut usage_lines = vec![line("icloudWidgetProducerActive", &s["topology"]["icloudWidgetProducerActive"], "")];
    usage_lines.extend(entries(&s["usage"]));
    lines.push(section("Usage and Limits Topology", usage_lines));
    let collector = &s["collector"];
    let mut collector_lines: Vec<String> = collector
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| *k != "wslStatus")
        .map(|(k, v)| line(k, v, ""))
        .collect();
    match collector["wslStatus"].as_object() {
        Some(wsl) => {
            collector_lines.push("wslStatus:".into());
            collector_lines.extend(wsl.iter().map(|(k, v)| line(k, v, "  ")));
        }
        None => collector_lines.push(line("wslStatus", &collector["wslStatus"], "")),
    }
    lines.push(section("Collector", collector_lines));
    let c = &s["clients"];
    let counts = c["counts"]
        .as_object()
        .map(|m| m.iter().map(|(k, v)| format!("{k}={}", js::string(Some(v)))).collect::<Vec<_>>().join(", "));
    let mut client_lines = vec![
        line("available", &c["available"], ""),
        line("observedAt", &c["observedAt"], ""),
        line("trackedClientCount", &c["trackedClientCount"], ""),
        line("healthEntryCount", &c["healthEntryCount"], ""),
        line("missingHealthEntryCount", &c["missingHealthEntryCount"], ""),
        line("counts", &json!(counts.filter(|c| !c.is_empty()).unwrap_or_else(|| "none".into())), ""),
    ];
    client_lines.extend(sel.clients.iter().map(format_client));
    lines.push(section("Clients", client_lines));
    let l = &s["limits"];
    let mut limit_lines: Vec<String> =
        ["enabled", "active", "maxConcurrency", "queued"].iter().map(|k| line(k, &l[*k], "")).collect();
    limit_lines.extend(sel.providers.iter().map(format_provider));
    lines.push(section("Limits", limit_lines));
    let opt = |f: &Value, k: &str, label: &str| {
        f.get(k).filter(|v| js::truthy(Some(v))).map_or(String::new(), |v| format!(" {label}={}", js::string(Some(v))))
    };
    let findings: Vec<String> = s["findings"]
        .as_array()
        .filter(|l| !l.is_empty())
        .map(|l| {
            l.iter()
                .map(|f| {
                    format!(
                        "- {}{}{}{}",
                        js::string(f.get("code")),
                        opt(f, "client", "client"),
                        opt(f, "provider", "provider"),
                        opt(f, "detailCode", "detail")
                    )
                })
                .collect()
        })
        .unwrap_or_else(|| vec!["- none".into()]);
    lines.push(section("Findings", findings));
    let events: Vec<String> = if sel.events.is_empty() {
        vec!["- none".into()]
    } else {
        sel.events
            .iter()
            .map(|e| {
                format!(
                    "- {} {}/{}{}{}{}{}",
                    js::string(e.get("at")),
                    js::string(e.get("subsystem")),
                    js::string(e.get("code")),
                    opt(e, "modeAtEvent", "mode"),
                    opt(e, "detailCode", "detail"),
                    opt(e, "client", "client"),
                    opt(e, "provider", "provider"),
                )
            })
            .collect()
    };
    lines.push(section("Recent State Transitions", events));
    let res = &s["resources"];
    let mut res_lines: Vec<String> = res
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(k, _)| *k != "processGroups")
        .map(|(k, v)| line(k, v, ""))
        .collect();
    for (name, g) in res["processGroups"].as_object().into_iter().flatten() {
        res_lines.push(format_process_group(name, g));
    }
    lines.push(section("Resources", res_lines));
    lines.push(section("Workload", entries(&s["workload"])));
    lines.push(section("Storage", entries(&s["storage"])));
    lines.join("\n")
}

/// `formatDiagnosticReport(input)`'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct Report {
    pub generated_at: String,
    pub completeness: String,
    pub text: String,
    pub bytes: usize,
    pub truncated: bool,
    pub included_client_count: usize,
    pub omitted_client_count: i64,
    pub included_limit_provider_count: usize,
    pub omitted_limit_provider_count: i64,
    pub included_remote_group_count: usize,
    pub omitted_remote_group_count: i64,
    pub included_journal_event_count: usize,
    pub journal_omitted_count: i64,
}

/// `formatDiagnosticReport(input)`
pub fn format_report(input: &Value) -> Report {
    let s = sanitize_snapshot(input);
    let list = |p: &str| s.pointer(p).and_then(Value::as_array).cloned().unwrap_or_default();
    let original = Selected {
        clients: list("/clients/clients"),
        providers: list("/limits/providers"),
        groups: list("/hub/devices/remoteGroups"),
        events: list("/journal/events"),
    };
    let mut sel = Selected {
        clients: original.clients.clone(),
        providers: original.providers.clone(),
        groups: original.groups.clone(),
        events: original.events.clone(),
    };
    let base = |key: &str| count(s.pointer(key).unwrap_or(&Value::Null));
    let generated_at = js::string(s.pointer("/report/generatedAt"));
    let completeness = js::string(s.pointer("/report/reportCompleteness"));
    let journal_base = base("/report/journalOmittedCount") + base("/journal/omittedCount");
    loop {
        let text = render_report(&s, &sel);
        if text.len() <= MAX_REPORT_BYTES {
            let omitted = |b: i64, o: usize, n: usize| b + o as i64 - n as i64;
            return Report {
                generated_at,
                completeness,
                bytes: text.len(),
                truncated: base("/clients/omittedClientCount") > 0
                    || base("/limits/omittedProviderCount") > 0
                    || base("/hub/devices/omittedRemoteGroupCount") > 0
                    || base("/journal/omittedCount") > 0
                    || original.clients.len() != sel.clients.len()
                    || original.providers.len() != sel.providers.len()
                    || original.groups.len() != sel.groups.len()
                    || original.events.len() != sel.events.len(),
                text,
                included_client_count: sel.clients.len(),
                omitted_client_count: omitted(
                    base("/clients/omittedClientCount"),
                    original.clients.len(),
                    sel.clients.len(),
                ),
                included_limit_provider_count: sel.providers.len(),
                omitted_limit_provider_count: omitted(
                    base("/limits/omittedProviderCount"),
                    original.providers.len(),
                    sel.providers.len(),
                ),
                included_remote_group_count: sel.groups.len(),
                omitted_remote_group_count: omitted(
                    base("/hub/devices/omittedRemoteGroupCount"),
                    original.groups.len(),
                    sel.groups.len(),
                ),
                included_journal_event_count: sel.events.len(),
                journal_omitted_count: journal_base + original.events.len() as i64 - sel.events.len() as i64,
            };
        }
        if !sel.clients.is_empty() {
            sel.clients.pop();
        } else if !sel.providers.is_empty() {
            sel.providers.pop();
        } else if !sel.groups.is_empty() {
            sel.groups.pop();
        } else if !sel.events.is_empty() {
            sel.events.remove(0);
        } else {
            // Only protects the fixed fields against a future oversized value.
            let minimal = format!("{}\n\n[Findings]\n- report-too-large\n", text.split("\n\n").next().unwrap_or(""));
            return Report {
                generated_at,
                completeness,
                bytes: minimal.len(),
                text: minimal,
                truncated: true,
                included_client_count: 0,
                omitted_client_count: base("/clients/omittedClientCount") + original.clients.len() as i64,
                included_limit_provider_count: 0,
                omitted_limit_provider_count: base("/limits/omittedProviderCount") + original.providers.len() as i64,
                included_remote_group_count: 0,
                omitted_remote_group_count: base("/hub/devices/omittedRemoteGroupCount") + original.groups.len() as i64,
                included_journal_event_count: 0,
                journal_omitted_count: journal_base + original.events.len() as i64,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn redaction_drops_free_text_and_paths() {
        assert_eq!(identifier(Some(&json!("Claude")), "x"), "claude");
        assert_eq!(identifier(Some(&json!("sk-ant-api03/xyz")), "unknown"), "unknown");
        assert_eq!(
            safe_icloud_root(Some(&json!("/Users/alice/Library/Mobile Documents/Token Monitor/sync-v1"))),
            "[redacted]/Token Monitor/sync-v1"
        );
        assert_eq!(
            safe_icloud_root(Some(&json!("~/Library/Mobile Documents/Token Monitor/sync-v1"))),
            "~/Library/Mobile Documents/Token Monitor/sync-v1"
        );
        assert_eq!(safe_icloud_revision(Some(&json!("12:abcdef"))), json!("12:[redacted]"));
        let detail = sanitize_limit_failure_detail(Some(&json!({
            "at": "2026-12-23T00:00:00Z",
            "failures": [{ "kind": "http", "httpStatus": 401, "code": "Bearer abc", "source": "OAuth" }, { "kind": "bogus" }],
            "httpStatuses": [401, 9999], "networkCodes": ["ECONNRESET", "secret text"],
        })));
        assert_eq!(detail["failures"], json!([{ "source": "oauth", "kind": "http", "httpStatus": 401 }]));
        assert_eq!(detail["httpStatuses"], json!([401]));
        assert_eq!(detail["networkCodes"], json!(["ECONNRESET"]));
    }

    #[::core::prelude::v1::test]
    fn findings_and_limits_projection() {
        let limits = project_limits_diagnostics(&json!({
            "enabled": true, "active": 0, "maxConcurrency": 4, "queued": 0,
            "providers": [
                { "provider": "claude", "configured": true, "lastFailureCode": "unauthorized",
                  "lastFailureDetail": { "failures": [{ "kind": "http", "httpStatus": 401 }] } },
                { "provider": "kimi", "configured": true, "lastFailureCode": "notConfigured" },
                { "provider": "codex", "lastSuccessAt": "2026-12-23T00:00:00Z" },
            ],
        }));
        let states: Vec<&str> =
            limits["providers"].as_array().unwrap().iter().map(|p| p["state"].as_str().unwrap()).collect();
        assert_eq!(states, ["failed", "not-configured", "ok"]);
        let snapshot = json!({
            "collector": { "detailsAvailable": true, "lastFailureCode": "none", "watchMode": "interval", "watchFallbackCode": "none" },
            "topology": { "streamState": "disconnected", "lastStreamFailureCode": "timeout" },
            "limits": limits,
        });
        let codes: Vec<String> = derive_findings(&snapshot, 0).iter().map(|f| js::string(f.get("code"))).collect();
        assert_eq!(
            codes,
            ["collector-stale", "watcher-interval-fallback", "stream-disconnected", "limits-provider-failed"]
        );
    }

    #[::core::prelude::v1::test]
    fn report_renders_sections_and_trims_to_the_budget() {
        let clients: Vec<Value> = (0..64)
            .map(|i| json!({ "client": format!("client{i}"), "overall": "healthy", "sourceChecks": (0..8).map(|j| json!({ "id": format!("c{j}"), "state": "found" })).collect::<Vec<_>>() }))
            .collect();
        let input = json!({
            "report": { "generatedAt": "2026-12-23T00:00:00.000Z", "reportCompleteness": "full" },
            "environment": { "platform": "darwin" },
            "clients": { "available": true, "clients": clients },
        });
        let r = format_report(&input);
        assert!(r.bytes <= MAX_REPORT_BYTES);
        assert!(r.text.starts_with("Token Monitor Diagnostic Report\nschemaVersion: 1\n"));
        for title in [
            "[Environment]",
            "[Configuration]",
            "[iCloud Sync]",
            "[Hub Devices]",
            "[Collector]",
            "[Clients]",
            "[Limits]",
            "[Findings]",
            "[Recent State Transitions]",
            "[Resources]",
            "[Workload]",
            "[Storage]",
        ] {
            assert!(r.text.contains(title), "{title}");
        }
        assert!(r.text.contains("wslStatus: not-applicable"));
        assert!(r.included_client_count < 64 && r.truncated);
        assert_eq!(r.omitted_client_count, 64 - r.included_client_count as i64);
    }

    #[::core::prelude::v1::test]
    fn hub_devices_group_remote_records() {
        let stats = json!({ "devices": [
            { "deviceId": "me", "agentVersion": "1.0", "stale": false },
            { "deviceId": "a", "agentVersion": "0.9", "agentRuntime": "electron-widget", "stale": false, "hostname": "secret-host" },
            { "deviceId": "b", "agentVersion": "0.9", "agentRuntime": "electron-widget", "stale": false },
            { "deviceId": "c", "agentVersion": "1.0", "stale": true },
        ] });
        let d = project_hub_devices(Some(&stats), true, "cached-hub-stats", "me", 0);
        assert_eq!(d["remoteDeviceCount"], 3);
        let groups = d["remoteGroups"].as_array().unwrap();
        assert_eq!(groups[0]["freshness"], "stale", "stale groups lead");
        assert_eq!(groups[1]["count"], 2);
        assert!(!d.to_string().contains("secret-host"));
    }
}
