//! Multi-device aggregation: the Hub's `/api/stats` shape.
//!
//! Ports upstream `usage.js` `aggregateDevices` with its record/period
//! plumbing (`normalizeDeviceRecord` identity fields, `isPeriodExpired`,
//! `addPeriodInto`, `addProjectInto`, cost rounding) and uses
//! `tm_core::limits::model::aggregate_limits` for the limits rollup.
//!
//! Scope note: upstream's full `normalizePeriod` (Tokscale row extraction,
//! alias reconciliation, live-activity arbitration, prompt-cache and
//! unpriced-token maps, client-health validation) is not re-implemented here.
//! Incoming periods are coerced field-by-field to the canonical numeric/map
//! shape; unknown fields of a device record are not carried into the
//! aggregate. Pure: no HTTP, shared with the Hub server.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use tm_core::limits::model::{DeviceLimits, aggregate_limits, normalize_limits_summary};

use crate::delta::{js_string, truthy};
use crate::interval::{json_number, normalize_interval_value, stale_after_ms_for_sync_upload};
use crate::payload::PERIODS;
use crate::record::{js_number, round6};

const NUMBER_FIELDS: [&str; 8] = [
    "totalTokens",
    "costUsd",
    "cacheReadTokens",
    "cacheWriteTokens",
    "outputTokens",
    "unclassifiedTokens",
    "timedOutputTokens",
    "timedDurationMs",
];
const CLIENT_MAPS: [&str; 6] =
    ["clients", "clientCosts", "clientCacheReads", "clientCacheWrites", "clientOutputs", "clientUnclassifiedTokens"];
const MODEL_MAPS: [&str; 6] =
    ["models", "modelCosts", "modelCacheReads", "modelCacheWrites", "modelOutputs", "modelUnclassifiedTokens"];
const SESSION_COUNTERS: [&str; 10] = [
    "totalTokens",
    "costUsd",
    "messageCount",
    "inputTokens",
    "outputTokens",
    "cacheReadTokens",
    "cacheWriteTokens",
    "reasoningTokens",
    "timedOutputTokens",
    "timedDurationMs",
];

/// `asNumber(value, 0)`: finite numbers and numeric strings.
fn as_number(value: Option<&Value>) -> f64 {
    let n = json_number(value);
    if n.is_finite() { n } else { 0.0 }
}

fn timestamp_ms(value: Option<&Value>) -> Option<i64> {
    let s = value.and_then(Value::as_str).filter(|s| !s.is_empty())?;
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|d| d.timestamp_millis())
}

/// The accumulator for one period (`emptyPeriod` with f64 counters).
#[derive(Debug, Clone, Default)]
struct PeriodAcc {
    numbers: BTreeMap<&'static str, f64>,
    timed_tokens: f64,
    model_throughput: Option<Map<String, Value>>,
    maps: BTreeMap<&'static str, Map<String, Value>>,
    client_models: Map<String, Value>,
    client_model_costs: Map<String, Value>,
    projects: Map<String, Value>,
    sessions: Map<String, Value>,
    token_components: bool,
    throughput: bool,
}

fn add_to(map: &mut Map<String, Value>, key: &str, amount: f64) {
    let current = map.get(key).map(|v| as_number(Some(v))).unwrap_or(0.0);
    map.insert(key.to_string(), js_number(current + amount));
}

fn add_map(target: &mut Map<String, Value>, source: Option<&Value>) {
    for (k, v) in source.and_then(Value::as_object).into_iter().flatten() {
        add_to(target, k, as_number(Some(v)));
    }
}

fn merge_session(target: &mut Value, source: &Value) {
    for field in SESSION_COUNTERS {
        let sum = as_number(target.get(field)) + as_number(source.get(field));
        target[field] = js_number(sum);
    }
    for map in ["models", "modelCosts", "providers"] {
        let mut m = target.get(map).and_then(Value::as_object).cloned().unwrap_or_default();
        add_map(&mut m, source.get(map));
        target[map] = Value::Object(m);
    }
    let started = |v: &Value| timestamp_ms(v.get("startedAt"));
    if let Some(s) = started(source)
        && started(target).is_none_or(|t| s < t)
    {
        target["startedAt"] = source["startedAt"].clone();
    }
    let last = |v: &Value| timestamp_ms(v.get("lastUsedAt"));
    if let Some(s) = last(source)
        && last(target).is_none_or(|t| s > t)
    {
        target["lastUsedAt"] = source["lastUsedAt"].clone();
        if let Some(live) = source.get("liveActivity") {
            target["liveActivity"] = live.clone();
        }
    }
}

/// `addProjectInto` (keys canonicalized by trimmed label).
fn add_project_into(projects: &mut Map<String, Value>, raw_key: &str, source: &Value) {
    if !source.is_object() {
        return;
    }
    let label = source.get("label").map(js_string).unwrap_or_default().trim().to_string();
    let label = if label.is_empty() { raw_key.trim().to_string() } else { label };
    let key = label.to_lowercase();
    if key.is_empty() {
        return;
    }
    let target =
        projects.entry(key).or_insert_with(|| json!({ "label": label, "tokens": 0, "costUsd": 0.0, "clients": {} }));
    // `deterministicProjectLabel`: the code-unit-smaller label wins.
    let current = target.get("label").map(js_string).unwrap_or_default();
    if current.is_empty() || label < current {
        target["label"] = json!(label);
    }
    let tokens = as_number(source.get("tokens").or_else(|| source.get("totalTokens"))).round().max(0.0);
    target["tokens"] = js_number(as_number(target.get("tokens")) + tokens);
    let cost = as_number(source.get("costUsd").or_else(|| source.get("cost")));
    target["costUsd"] = json!(as_number(target.get("costUsd")) + cost);
    if let Some(models) = source.get("models").filter(|m| m.is_object()) {
        let mut m = target.get("models").and_then(Value::as_object).cloned().unwrap_or_default();
        add_map(&mut m, Some(models));
        target["models"] = Value::Object(m);
    }
    let mut clients = target.get("clients").and_then(Value::as_object).cloned().unwrap_or_default();
    for (client, t) in source.get("clients").and_then(Value::as_object).into_iter().flatten() {
        let Some(name) = tm_core::usage::normalize_client_name(client) else { continue };
        add_to(&mut clients, &name, as_number(Some(t)).round().max(0.0));
    }
    target["clients"] = Value::Object(clients);
}

impl PeriodAcc {
    fn new() -> Self {
        PeriodAcc { model_throughput: Some(Map::new()), token_components: true, throughput: true, ..Default::default() }
    }

    fn add(&mut self, source: &Value) {
        let caps = source.get("capabilities");
        let cap = |name: &str| caps.and_then(|c| c.get(name)).is_none_or(|v| v == &Value::Bool(true));
        self.token_components &= cap("tokenComponents");
        self.throughput &= cap("throughput");
        for f in NUMBER_FIELDS {
            *self.numbers.entry(f).or_default() += as_number(source.get(f));
        }
        self.timed_tokens += as_number(source.get("timedTokens"));
        match source.get("modelThroughput").and_then(Value::as_object) {
            None => self.model_throughput = None,
            Some(src) => {
                if let Some(target) = &mut self.model_throughput {
                    for (model, counters) in src {
                        let entry = target.entry(model.clone()).or_insert_with(
                            || json!({ "timedTokens": 0, "timedOutputTokens": 0, "timedDurationMs": 0 }),
                        );
                        for f in ["timedTokens", "timedOutputTokens", "timedDurationMs"] {
                            entry[f] = js_number(as_number(entry.get(f)) + as_number(counters.get(f)));
                        }
                    }
                }
            }
        }
        for name in CLIENT_MAPS.into_iter().chain(MODEL_MAPS) {
            add_map(self.maps.entry(name).or_default(), source.get(name));
        }
        for (target, field) in
            [(&mut self.client_models, "clientModels"), (&mut self.client_model_costs, "clientModelCosts")]
        {
            for (client, models) in source.get(field).and_then(Value::as_object).into_iter().flatten() {
                let entry = target.entry(client.clone()).or_insert_with(|| json!({}));
                if let Some(m) = entry.as_object_mut() {
                    add_map(m, Some(models));
                }
            }
        }
        for (key, project) in source.get("projects").and_then(Value::as_object).into_iter().flatten() {
            add_project_into(&mut self.projects, key, project);
        }
        for (key, session) in source.get("sessions").and_then(Value::as_object).into_iter().flatten() {
            if !session.is_object() {
                continue;
            }
            match self.sessions.get_mut(key) {
                Some(existing) => merge_session(existing, session),
                None => {
                    self.sessions.insert(key.clone(), session.clone());
                }
            }
        }
    }

    /// The finished period with upstream's rounding.
    fn finish(self) -> Value {
        let mut p = Map::new();
        p.insert(
            "capabilities".into(),
            json!({ "tokenComponents": self.token_components, "throughput": self.throughput }),
        );
        for f in NUMBER_FIELDS {
            let v = self.numbers.get(f).copied().unwrap_or(0.0);
            let v = match f {
                "totalTokens" => v.round(),
                "costUsd" => round6(v),
                _ => v,
            };
            p.insert(f.into(), js_number(v));
        }
        p.insert("timedTokens".into(), js_number(self.timed_tokens));
        if let Some(mt) = self.model_throughput {
            let fixed = mt
                .into_iter()
                .map(|(k, v)| {
                    let c: Map<String, Value> = v
                        .as_object()
                        .into_iter()
                        .flatten()
                        .map(|(f, n)| (f.clone(), js_number(as_number(Some(n)))))
                        .collect();
                    (k, Value::Object(c))
                })
                .collect();
            p.insert("modelThroughput".into(), Value::Object(fixed));
        }
        let mut maps = self.maps;
        for name in CLIENT_MAPS.into_iter().chain(MODEL_MAPS) {
            let cost = name.ends_with("Costs");
            let map = maps.remove(name).unwrap_or_default();
            let fixed = map
                .into_iter()
                .map(|(k, v)| {
                    let n = as_number(Some(&v));
                    (k, js_number(if cost { round6(n) } else { n }))
                })
                .collect();
            p.insert(name.into(), Value::Object(fixed));
        }
        let nested = |m: Map<String, Value>, cost: bool| -> Value {
            Value::Object(
                m.into_iter()
                    .map(|(c, models)| {
                        let fixed: Map<String, Value> = models
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(k, v)| {
                                let n = as_number(Some(v));
                                (k.clone(), js_number(if cost { round6(n) } else { n }))
                            })
                            .collect();
                        (c, Value::Object(fixed))
                    })
                    .collect(),
            )
        };
        p.insert("clientModels".into(), nested(self.client_models, false));
        p.insert("clientModelCosts".into(), nested(self.client_model_costs, true));
        let projects = self
            .projects
            .into_iter()
            .map(|(k, mut v)| {
                v["costUsd"] = js_number(round6(as_number(v.get("costUsd"))));
                v["tokens"] = js_number(as_number(v.get("tokens")));
                (k, v)
            })
            .collect();
        p.insert("projects".into(), Value::Object(projects));
        let sessions = self
            .sessions
            .into_iter()
            .map(|(k, mut s)| {
                s["costUsd"] = js_number(round6(as_number(s.get("costUsd"))));
                if let Some(costs) = s.get("modelCosts").and_then(Value::as_object).cloned() {
                    s["modelCosts"] = Value::Object(
                        costs.into_iter().map(|(m, c)| (m, js_number(round6(as_number(Some(&c)))))).collect(),
                    );
                }
                (k, s)
            })
            .collect();
        p.insert("sessions".into(), Value::Object(sessions));
        Value::Object(p)
    }
}

/// `normalizePeriod` (canonical numeric/map shape; see the module note).
pub fn normalize_period(period: &Value) -> Value {
    let mut acc = PeriodAcc::new();
    if period.is_object() {
        acc.add(period);
    }
    acc.finish()
}

/// `mergePeriods(...periods)`: the sum of the given periods.
pub fn merge_periods<'a>(periods: impl IntoIterator<Item = &'a Value>) -> Value {
    let mut acc = PeriodAcc::new();
    for p in periods.into_iter().filter(|p| p.is_object()) {
        acc.add(p);
    }
    acc.finish()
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

fn omission_counts(value: Option<&Value>) -> Option<Map<String, Value>> {
    let out: Map<String, Value> = value?
        .as_object()?
        .iter()
        .filter(|(k, _)| PERIODS.contains(&k.as_str()))
        .filter_map(|(k, v)| {
            let n = as_number(Some(v));
            (n > 0.0 && n.fract() == 0.0).then(|| (k.clone(), js_number(n)))
        })
        .collect();
    (!out.is_empty()).then_some(out)
}

/// `normalizePeriodWindows`: Today/Month `{endsAt, key}` plus `timeZone`.
/// (Upstream also drops a zone `Intl` rejects; without an IANA database the
/// zone is kept when it is a plausible name.)
pub fn normalize_period_windows(value: &Value) -> Option<Value> {
    let mut out = Map::new();
    for name in ["today", "month"] {
        let Some(window) = value.get(name).filter(|w| w.is_object()) else { continue };
        let Some(ends) = timestamp_ms(window.get("endsAt")).filter(|ms| *ms > 0) else { continue };
        let iso = chrono::DateTime::from_timestamp_millis(ends)
            .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
            .unwrap_or_default();
        let mut w = Map::new();
        w.insert("endsAt".into(), json!(iso));
        if let Some(key) = window.get("key").filter(|k| truthy(k)) {
            w.insert("key".into(), json!(js_string(key)));
        }
        out.insert(name.into(), Value::Object(w));
    }
    if out.is_empty() {
        return None;
    }
    let zone: String = value.get("timeZone").map(js_string).unwrap_or_default().trim().chars().take(128).collect();
    if !zone.is_empty() && zone.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)) {
        out.insert("timeZone".into(), json!(zone));
    }
    Some(Value::Object(out))
}

/// `normalizeDeviceRecord`'s identity half plus each period's source value.
fn normalize_record(record: &Value, now_iso: &str) -> Value {
    let get = |k: &str| record.get(k);
    let id = get("deviceId").filter(|v| truthy(v)).or_else(|| get("id")).map(js_string).filter(|s| !s.is_empty());
    let string = |k: &str| get(k).map(js_string).unwrap_or_default();
    let mut n = Map::new();
    n.insert("deviceId".into(), json!(id.unwrap_or_else(|| "unknown".into())));
    n.insert("hostname".into(), json!(string("hostname")));
    n.insert("platform".into(), json!(string("platform")));
    let updated = get("updatedAt").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(now_iso));
    let received = get("receivedAt").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(now_iso));
    n.insert("updatedAt".into(), updated);
    n.insert("receivedAt".into(), received);
    n.insert("agentVersion".into(), get("agentVersion").filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!("")));
    n.insert("agentRuntime".into(), json!(string("agentRuntime")));
    n.insert("limits".into(), normalize_limits_summary(get("limits").unwrap_or(&Value::Null)).to_value());
    for k in ["osName", "osVersion"] {
        if let Some(v) = get(k) {
            n.insert(k.into(), json!(js_string(v).trim()));
        }
    }
    if let Some(kind) = get("deviceKind") {
        let id = js_string(kind).trim().to_lowercase();
        let known = tm_core::device::DeviceKind::ALL.iter().any(|k| k.id() == id);
        n.insert("deviceKind".into(), json!(if known { id } else { "computer".into() }));
    }
    for k in ["trackedClients", "clientStatus", "clientHealth", "wslStatus"] {
        if let Some(v) = get(k) {
            n.insert(k.into(), v.clone());
        }
    }
    if let Some(v) = get("projectsEnabled") {
        n.insert("projectsEnabled".into(), json!(v != &Value::Bool(false)));
    }
    if let Some(v) = get("allTimeProjectsOmitted") {
        n.insert("allTimeProjectsOmitted".into(), json!(v == &Value::Bool(true)));
    }
    if let Some(v) = get("allTimeProjectsIncomplete") {
        n.insert("allTimeProjectsIncomplete".into(), json!(v == &Value::Bool(true)));
    }
    for k in ["sessionDetailsOmitted", "periodProjectsOmitted"] {
        if let Some(o) = omission_counts(get(k)) {
            n.insert(k.into(), Value::Object(o));
        }
    }
    if get("syncUploadIntervalMs").is_some() {
        n.insert("syncUploadIntervalMs".into(), json!(normalize_interval_value(get("syncUploadIntervalMs"))));
    }
    if let Some(w) = get("periodWindows").and_then(normalize_period_windows) {
        n.insert("periodWindows".into(), w);
    }
    let mut periods = Map::new();
    for name in PERIODS {
        let src = get(name).filter(|p| truthy(p)).or_else(|| record.get("periods").and_then(|p| p.get(name)));
        let mut acc = PeriodAcc::new();
        if let Some(src) = src {
            acc.add(src);
        }
        periods.insert(name.into(), acc.finish());
    }
    n.insert("periods".into(), Value::Object(periods));
    Value::Object(n)
}

/// `aggregateDevices(devices, staleAfterMs, nowMs)`.
pub fn aggregate_devices(devices: &[Value], stale_after_ms: u64, now_ms: i64) -> Value {
    let now_iso = chrono::DateTime::from_timestamp_millis(now_ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default();
    let mut accs: Vec<PeriodAcc> = PERIODS.iter().map(|_| PeriodAcc::new()).collect();
    let mut rows: Vec<Value> = Vec::new();
    let mut projects_incomplete = false;
    let mut session_omitted = Map::new();
    let mut project_omitted = Map::new();
    let mut limit_rows = Vec::new();
    for record in devices {
        let n = normalize_record(record, &now_iso);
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
        for k in [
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
        ] {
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
                add_to(target, period, as_number(Some(count)));
            }
        }
        for (i, name) in PERIODS.iter().enumerate() {
            if !is_period_expired(&n, name, now_ms) {
                accs[i].add(&n["periods"][*name]);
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
    rows.sort_by(|a, b| js_string(&a["deviceId"]).cmp(&js_string(&b["deviceId"])));
    let mut periods = Map::new();
    for (name, acc) in PERIODS.iter().zip(accs) {
        periods.insert((*name).into(), acc.finish());
    }
    let mut out = Map::new();
    out.insert("updatedAt".into(), json!(now_iso));
    out.insert("periods".into(), Value::Object(periods));
    out.insert("devices".into(), Value::Array(rows));
    out.insert("projectsIncomplete".into(), json!(projects_incomplete));
    // Aggregated rows always carry `stale` (tm-core omits `false`).
    let mut limits = aggregate_limits(&limit_rows, stale_after_ms, now_ms).to_value();
    for row in limits.get_mut("providers").and_then(Value::as_array_mut).into_iter().flatten() {
        if row.get("stale").is_none() {
            row["stale"] = json!(false);
        }
    }
    out.insert("limits".into(), limits);
    let fix = |m: Map<String, Value>| -> Value {
        Value::Object(m.into_iter().map(|(k, v)| (k, js_number(as_number(Some(&v))))).collect())
    };
    if !session_omitted.is_empty() {
        out.insert("sessionDetailsOmitted".into(), fix(session_omitted));
    }
    if !project_omitted.is_empty() {
        out.insert("periodProjectsOmitted".into(), fix(project_omitted));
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
        display_name: String::new(),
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
            unpriced_tokens: 0,
            clients: num_map(&p["clients"]),
            client_models: p["clientModels"]
                .as_object()
                .into_iter()
                .flatten()
                .map(|(c, m)| (c.clone(), num_map(m)))
                .collect(),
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
