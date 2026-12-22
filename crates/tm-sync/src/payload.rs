//! Hub upload payloads: what a device record looks like on the wire.
//!
//! Ports upstream `src/shared/syncPayload.js` (`buildSyncPayload`,
//! `serializeSyncPayload`, `historyKey`, the History component window and the
//! byte-budget reduction ladder) plus the helpers it pulls from
//! `usage.js` (`stripSessionTextFromDeviceRecord`), `limits/core.js`
//! (`syncLimits`) and `providers/reasonix/sessionGuard.js`.
//!
//! Records are JSON (`serde_json::Value`, insertion-ordered) so the exact
//! upstream field names and omission rules reach the Hub. Pure: no HTTP. The
//! sending half (`postSyncPayload`, `createSyncPayloadUploader`) is in
//! `client::uploader`.

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

use crate::delta::{MAX_JSON_BODY_BYTES, json_bytes, truthy};

/// `SYNC_PAYLOAD_MARGIN_BYTES`.
pub const SYNC_PAYLOAD_MARGIN_BYTES: usize = 16 * 1024;
/// `SYNC_PAYLOAD_BUDGET_BYTES`.
pub const SYNC_PAYLOAD_BUDGET_BYTES: usize = MAX_JSON_BODY_BYTES - SYNC_PAYLOAD_MARGIN_BYTES;
/// `LEGACY_SYNC_PAYLOAD_BUDGET_BYTES`: hubs deployed before the 2 MiB ceiling.
pub const LEGACY_SYNC_PAYLOAD_BUDGET_BYTES: usize = 1024 * 1024 - SYNC_PAYLOAD_MARGIN_BYTES;
/// `SYNC_HISTORY_COMPONENT_DAYS`.
pub const SYNC_HISTORY_COMPONENT_DAYS: i64 = 30;
/// `HISTORY_RECONCILE_MS`.
pub const HISTORY_RECONCILE_MS: i64 = 15 * 60 * 1000;
/// `PERIODS` (`usage.js`).
pub const PERIODS: [&str; 3] = ["today", "month", "allTime"];
/// `SESSION_TEXT_KEYS` (`usage.js`).
pub const SESSION_TEXT_KEYS: [&str; 11] = [
    "title",
    "sessionTitle",
    "session_title",
    "name",
    "preview",
    "firstUserMessage",
    "first_user_message",
    "customTitle",
    "custom_title",
    "aiTitle",
    "ai_title",
];
const SESSION_TITLE_MAX_LENGTH: usize = 160;

/// `buildSyncPayload` / `serializeSyncPayload` options.
#[derive(Debug, Clone, Default)]
pub struct PayloadOptions {
    pub paged_sessions: bool,
    /// `getAllTimeProjectsRevision()`'s result, when the caller has one.
    pub all_time_projects_revision: Option<String>,
    pub omit_history: bool,
    pub omit_daily_totals: bool,
    pub omit_all_time_projects: bool,
    pub omit_history_token_components: bool,
    pub omit_historical_model_throughput: bool,
    pub omit_model_throughput: bool,
    pub sync_session_titles: bool,
    pub session_title_sync_generation: Option<i64>,
    /// `maxBytes` (defaults to [`SYNC_PAYLOAD_BUDGET_BYTES`]).
    pub max_bytes: Option<usize>,
}

/// `serializeSyncPayload` result.
#[derive(Debug, Clone, PartialEq)]
pub struct SerializedPayload {
    pub payload: Value,
    pub body: String,
    pub bytes: usize,
}

fn obj_mut(value: &mut Value) -> Option<&mut Map<String, Value>> {
    value.as_object_mut()
}

/// `dayKeyAddDays`.
fn day_key_add_days(key: &str, delta: i64) -> String {
    let day = key.get(..10).unwrap_or(key);
    chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.checked_add_signed(chrono::Duration::days(delta)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn day_of(row: &Value) -> String {
    let s = row.get("date").map(crate::delta::js_string).unwrap_or_default();
    s.chars().take(10).collect()
}

const TOKEN_COMPONENT_KEYS: [&str; 5] =
    ["cacheReadTokens", "cacheWriteTokens", "outputTokens", "unclassifiedTokens", "tokenComponentsAvailable"];

fn strip_token_components(value: &Value) -> Value {
    let Some(map) = value.as_object() else { return value.clone() };
    let mut rest = map.clone();
    for k in TOKEN_COMPONENT_KEYS {
        rest.shift_remove(k);
    }
    Value::Object(rest)
}

fn strip_row(row: &Value) -> Value {
    let mut stripped = strip_token_components(row);
    if let Some(map) = stripped.as_object_mut() {
        for key in ["perClient", "perModel"] {
            let inner: Map<String, Value> = row
                .get(key)
                .and_then(Value::as_object)
                .into_iter()
                .flatten()
                .map(|(k, v)| (k.clone(), strip_token_components(v)))
                .collect();
            map.insert(key.into(), Value::Object(inner));
        }
    }
    stripped
}

/// `historyForSync`: token components only for the last 30 days.
pub fn history_for_sync(history: &Value, period_windows: Option<&Value>) -> Value {
    let Some(daily) = history.get("daily").and_then(Value::as_array) else { return history.clone() };
    let latest = daily.iter().map(day_of).max().unwrap_or_default();
    let today = period_windows
        .and_then(|w| w.get("today"))
        .and_then(|t| t.get("key"))
        .filter(|k| truthy(k))
        .map(crate::delta::js_string)
        .unwrap_or(latest);
    let today: String = today.chars().take(10).collect();
    let start = day_key_add_days(&today, -(SYNC_HISTORY_COMPONENT_DAYS - 1));
    if start.is_empty() {
        return history.clone();
    }
    let rows = daily
        .iter()
        .map(|row| {
            let date = day_of(row);
            if date >= start && date <= today { row.clone() } else { strip_row(row) }
        })
        .collect();
    let mut out = history.clone();
    out["daily"] = Value::Array(rows);
    out
}

/// `historyWithoutTokenComponents`.
pub fn history_without_token_components(history: &Value) -> Value {
    let Some(daily) = history.get("daily").and_then(Value::as_array) else { return history.clone() };
    let mut out = history.clone();
    out["daily"] = Value::Array(daily.iter().map(strip_row).collect());
    out
}

/// `historyKey`: SHA-256 of the History JSON.
pub fn history_key(history: &Value) -> String {
    let body = serde_json::to_string(history).unwrap_or_default();
    Sha256::digest(body.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
}

/// `historyForUpload`.
pub fn history_for_upload(summary: &Value) -> Value {
    let history = history_for_sync(summary.get("history").unwrap_or(&Value::Null), summary.get("periodWindows"));
    if !history.get("dailyTotals").is_some_and(Value::is_array) {
        return history;
    }
    let mut complete = history.as_object().cloned().unwrap_or_default();
    complete.shift_remove("dailyTotalsOmitted");
    let active_complete = complete.get("summary").and_then(|s| s.get("activeDaysComplete")) == Some(&Value::Bool(true));
    if summary.get("dailySessionPeriods").is_some_and(truthy) && active_complete {
        let key = history_key(&complete["dailyTotals"]);
        complete.insert("dailyTotalsRevision".into(), Value::String(key));
    }
    Value::Object(complete)
}

fn project_entries(period: Option<&Value>) -> usize {
    period.and_then(|p| p.get("projects")).and_then(Value::as_object).map_or(0, Map::len)
}

fn timestamp_ms(value: Option<&Value>) -> i64 {
    let Some(s) = value.and_then(Value::as_str).filter(|s| !s.is_empty()) else { return 0 };
    chrono::DateTime::parse_from_rfc3339(s).map(|d| d.timestamp_millis()).unwrap_or(0)
}

fn session_timestamp(session: &Value) -> i64 {
    let last = session.get("lastUsedAt").filter(|v| truthy(v));
    timestamp_ms(last.or_else(|| session.get("startedAt")))
}

/// `Number(value || 0)`.
fn number(value: Option<&Value>) -> f64 {
    if value.is_some_and(truthy) { crate::interval::json_number(value) } else { 0.0 }
}

/// `recentSessionEntries`: newest first, then most tokens, then key.
fn recent_session_entries(sessions: Option<&Value>) -> Vec<(String, Value)> {
    let mut entries: Vec<(String, Value)> = sessions
        .and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    entries.sort_by(|(ak, a), (bk, b)| {
        session_timestamp(b)
            .cmp(&session_timestamp(a))
            .then_with(|| {
                let diff = number(b.get("totalTokens")) - number(a.get("totalTokens"));
                diff.partial_cmp(&0.0).unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| ak.cmp(bk))
    });
    entries
}

fn set_omission(payload: &mut Value, field: &str, period: &str, omitted: usize) {
    let Some(map) = obj_mut(payload) else { return };
    let mut next = map.get(field).and_then(Value::as_object).cloned().unwrap_or_default();
    if omitted > 0 {
        next.insert(period.into(), Value::from(omitted));
    } else {
        next.shift_remove(period);
    }
    if next.is_empty() {
        map.shift_remove(field);
    } else {
        map.insert(field.into(), Value::Object(next));
    }
}

fn set_session_omission(payload: &mut Value, period: &str, omitted: usize) {
    set_omission(payload, "sessionDetailsOmitted", period, omitted);
}

fn set_period_project_omission(payload: &mut Value, period: &str, omitted: usize) {
    set_omission(payload, "periodProjectsOmitted", period, omitted);
}

fn fit_recent_session_entries(payload: &mut Value, period: &str, entries: &[(String, Value)], max_bytes: usize) {
    payload[period]["sessions"] = Value::Object(Map::new());
    set_session_omission(payload, period, 1);
    let envelope = json_bytes(payload) - 1;
    let mut bytes = 0usize;
    let mut count = 0usize;
    for (key, value) in entries {
        let mut single = Map::new();
        single.insert(key.clone(), value.clone());
        let entry = json_bytes(&Value::Object(single)) - 2;
        if entry > 0 {
            bytes += entry + usize::from(bytes > 0);
        }
        let omitted = entries.len() - count - 1;
        if omitted == 0 {
            set_session_omission(payload, period, 0);
        }
        let overhead = if omitted > 0 { envelope + omitted.to_string().len() } else { json_bytes(payload) };
        if bytes + overhead > max_bytes {
            break;
        }
        count += 1;
    }
    payload[period]["sessions"] = Value::Object(entries[..count].iter().cloned().collect());
    set_session_omission(payload, period, entries.len() - count);
}

fn fit_period_sessions(payload: &mut Value, summary: &Value, period: &str, max_bytes: usize) {
    if !payload.get(period).is_some_and(truthy) {
        return;
    }
    let entries = recent_session_entries(payload[period].get("sessions"));
    if entries.is_empty() {
        return;
    }
    if summary.get("projectsEnabled") != Some(&Value::Bool(false))
        && let Some(projects) =
            summary.get(period).and_then(|p| p.get("projects")).filter(|p| p.is_object() || p.is_array())
    {
        payload[period]["projects"] = projects.clone();
    }
    fit_recent_session_entries(payload, period, &entries, max_bytes);
    if json_bytes(payload) > max_bytes && project_entries(payload.get(period)) > 0 {
        let omitted = project_entries(payload.get(period));
        if let Some(p) = payload[period].as_object_mut() {
            p.shift_remove("projects");
        }
        set_period_project_omission(payload, period, omitted);
        fit_recent_session_entries(payload, period, &entries, max_bytes);
    }
}

/// `normalizeSessionTitle`: whitespace collapsed, at most 160 code points.
pub fn normalize_session_title(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(SESSION_TITLE_MAX_LENGTH).collect()
}

fn strip_session_text_from_period(period: &Value, preserve_titles: bool) -> Value {
    let Some(sessions) = period.get("sessions").filter(|s| s.is_object()).and_then(Value::as_object) else {
        return period.clone();
    };
    let out: Map<String, Value> = sessions
        .iter()
        .map(|(key, value)| {
            let Some(session) = value.as_object() else { return (key.clone(), value.clone()) };
            let mut s = session.clone();
            for field in SESSION_TEXT_KEYS {
                s.shift_remove(field);
            }
            if preserve_titles
                && let Some(title) = session.get("title").and_then(Value::as_str).filter(|t| !t.is_empty())
            {
                s.insert("title".into(), Value::String(normalize_session_title(title)));
            }
            (key.clone(), Value::Object(s))
        })
        .collect();
    let mut p = period.clone();
    p["sessions"] = Value::Object(out);
    p
}

/// `stripSessionTextFromDeviceRecord`: only explicitly permitted canonical
/// titles survive.
pub fn strip_session_text_from_device_record(record: &Value, preserve_titles: bool) -> Value {
    let Some(map) = record.as_object() else { return record.clone() };
    let mut out = map.clone();
    for name in PERIODS {
        if let Some(p) = map.get(name) {
            out.insert(name.into(), strip_session_text_from_period(p, preserve_titles));
        }
    }
    if let Some(periods) = map.get("periods").and_then(Value::as_object) {
        let mut next = periods.clone();
        for name in PERIODS {
            if let Some(p) = periods.get(name) {
                next.insert(name.into(), strip_session_text_from_period(p, preserve_titles));
            }
        }
        out.insert("periods".into(), Value::Object(next));
    }
    Value::Object(out)
}

/// `syncLimits`: the full (secret-gated) limits identity for the Hub.
pub fn sync_limits(limits: Option<&Value>) -> Value {
    let normalized = tm_core::limits::model::normalize_limits_summary(limits.unwrap_or(&Value::Null));
    let full = normalized.to_value();
    let mut out = Map::new();
    if !normalized.multi_account_providers.is_empty() {
        out.insert("multiAccountProviders".into(), full["multiAccountProviders"].clone());
    }
    out.insert("updatedAt".into(), full.get("updatedAt").cloned().unwrap_or(Value::Null));
    out.insert("refreshMs".into(), full.get("refreshMs").cloned().unwrap_or(Value::Null));
    out.insert("providers".into(), full.get("providers").cloned().unwrap_or(Value::Array(Vec::new())));
    Value::Object(out)
}

/// `isReasonixSyntheticSession`.
pub fn is_reasonix_synthetic_session(session: &Value, key: &str) -> bool {
    let norm = |v: Option<&Value>| v.map(crate::delta::js_string).unwrap_or_default().trim().to_lowercase();
    let client = norm(session.get("client"));
    let id = session.get("sessionId").filter(|v| truthy(v)).or_else(|| session.get("session_id"));
    let session_id = norm(id);
    let key = key.trim().to_lowercase();
    client == "reasonix"
        || client == "reasonix-stats"
        || session_id.starts_with("reasonix-stats:")
        || session_id.starts_with("reasonix:")
        || key.starts_with("reasonix:")
        || key.contains("reasonix-stats:")
}

fn sessions_without_reasonix(sessions: &Value) -> Value {
    let Some(map) = sessions.as_object() else { return sessions.clone() };
    Value::Object(
        map.iter().filter(|(k, s)| !is_reasonix_synthetic_session(s, k)).map(|(k, v)| (k.clone(), v.clone())).collect(),
    )
}

fn sessions_without_project_metadata(sessions: &Value) -> Value {
    let Some(map) = sessions.as_object() else { return sessions.clone() };
    Value::Object(
        map.iter()
            .map(|(k, s)| {
                let Some(session) = s.as_object() else { return (k.clone(), s.clone()) };
                let mut s = session.clone();
                for f in ["projectId", "project_id", "projectLabel", "project_label"] {
                    s.shift_remove(f);
                }
                (k.clone(), Value::Object(s))
            })
            .collect(),
    )
}

fn without_sessions(period: &Value) -> Value {
    let Some(map) = period.as_object() else { return period.clone() };
    Value::Object(map.iter().filter(|(k, _)| k.as_str() != "sessions").map(|(k, v)| (k.clone(), v.clone())).collect())
}

fn remove(value: &mut Value, key: &str) {
    if let Some(m) = value.as_object_mut() {
        m.shift_remove(key);
    }
}

fn omit_project_rollup(payload: &mut Value, revision: Option<&str>) {
    let has = payload.get("allTime").and_then(Value::as_object).is_some_and(|a| a.contains_key("projects"));
    if !has {
        return;
    }
    remove(&mut payload["allTime"], "projects");
    payload["allTimeProjectsOmitted"] = Value::Bool(true);
    if let Some(rev) = revision.filter(|r| !r.is_empty()) {
        payload["allTimeProjectsRevision"] = Value::String(rev.to_string());
    }
}

fn omit_history_daily_totals(payload: &mut Value) -> bool {
    let Some(omitted) =
        payload.get("history").and_then(|h| h.get("dailyTotals")).and_then(Value::as_array).map(Vec::len)
    else {
        return false;
    };
    let history = &mut payload["history"];
    let mut summary = history.get("summary").and_then(Value::as_object).cloned().unwrap_or_default();
    summary.insert("activeDaysComplete".into(), Value::Bool(false));
    history["summary"] = Value::Object(summary);
    history["dailyTotalsOmitted"] = Value::from(omitted);
    remove(history, "dailyTotals");
    true
}

/// `buildSyncPayload`.
pub fn build_sync_payload(summary: &Value, options: &PayloadOptions) -> Value {
    let Some(src) = summary.as_object() else { return summary.clone() };
    let mut source = src.clone();
    source.insert("limits".into(), sync_limits(src.get("limits")));
    if options.omit_history {
        source.shift_remove("history");
    }
    if let Some(all) = src.get("allTime") {
        source.insert("allTime".into(), without_sessions(all));
    }
    if let Some(periods) = src.get("periods").filter(|p| p.is_object())
        && periods.get("allTime").is_some()
    {
        let mut p = periods.clone();
        p["allTime"] = without_sessions(&periods["allTime"]);
        source.insert("periods".into(), p);
    }
    let mut payload = strip_session_text_from_device_record(&Value::Object(source), options.sync_session_titles);
    remove(&mut payload, "sessionTitleSyncGeneration");
    if options.sync_session_titles
        && let Some(generation) = options.session_title_sync_generation.filter(|g| *g > 0)
    {
        payload["sessionTitleSyncGeneration"] = Value::from(generation);
    }
    if !options.omit_history && src.get("history").is_some_and(Value::is_object) {
        let mut history = history_for_upload(summary);
        if options.omit_history_token_components {
            history = history_without_token_components(&history);
        }
        payload["history"] = history;
    }
    for key in [
        "nativeSessions",
        "nativeProjects",
        "nativeRanges",
        "nativeRangeWindows",
        "nativeRangeDays",
        "dailySessionPeriods",
        "allTimeProjectsOmitted",
        "allTimeProjectsRevision",
        "allTimeProjectsIncomplete",
        "sessionDetailsOmitted",
        "periodProjectsOmitted",
        "codexLocalSessionKeys",
    ] {
        remove(&mut payload, key);
    }
    let projects_enabled = src.get("projectsEnabled") != Some(&Value::Bool(false));
    for name in ["today", "month"] {
        if !payload.get(name).is_some_and(Value::is_object) {
            continue;
        }
        remove(&mut payload[name], "projects");
        if let Some(sessions) = payload[name].get("sessions").cloned() {
            let mut s = sessions_without_reasonix(&sessions);
            if !projects_enabled {
                s = sessions_without_project_metadata(&s);
            }
            payload[name]["sessions"] = s;
        }
    }
    if payload.get("allTime").is_some_and(Value::is_object) {
        if !projects_enabled {
            remove(&mut payload["allTime"], "projects");
        }
        if options.omit_all_time_projects {
            omit_project_rollup(&mut payload, options.all_time_projects_revision.as_deref());
        }
    }
    if options.omit_historical_model_throughput || options.omit_model_throughput {
        for name in ["month", "allTime"] {
            if payload.get(name).is_some_and(truthy) {
                remove(&mut payload[name], "modelThroughput");
            }
        }
    }
    if options.omit_model_throughput && payload.get("today").is_some_and(truthy) {
        remove(&mut payload["today"], "modelThroughput");
    }
    if options.paged_sessions {
        for name in ["today", "month"] {
            let count =
                payload.get(name).and_then(|p| p.get("sessions")).and_then(Value::as_object).map_or(0, Map::len);
            if count == 0 {
                continue;
            }
            remove(&mut payload[name], "sessions");
            set_session_omission(&mut payload, name, count);
        }
    }
    if options.omit_daily_totals {
        omit_history_daily_totals(&mut payload);
    }
    payload
}

fn body_of(payload: &Value) -> String {
    serde_json::to_string(payload).unwrap_or_default()
}

fn has_model_throughput(payload: &Value, name: &str) -> bool {
    payload.get(name).and_then(|p| p.get("modelThroughput")).is_some_and(truthy)
}

/// `serializeSyncPayload`: build, then reduce in priority order until the
/// body fits the budget.
pub fn serialize_sync_payload(summary: &Value, options: &PayloadOptions) -> SerializedPayload {
    let max = options.max_bytes.unwrap_or(SYNC_PAYLOAD_BUDGET_BYTES);
    let mut payload = build_sync_payload(summary, options);
    if !payload.is_object() {
        let body = body_of(&payload);
        let bytes = body.len();
        return SerializedPayload { payload, body, bytes };
    }
    let mut body = body_of(&payload);
    if body.len() > max && omit_history_daily_totals(&mut payload) {
        body = body_of(&payload);
    }
    if body.len() > max && (has_model_throughput(&payload, "month") || has_model_throughput(&payload, "allTime")) {
        for name in ["month", "allTime"] {
            if payload.get(name).is_some_and(truthy) {
                remove(&mut payload[name], "modelThroughput");
            }
        }
        body = body_of(&payload);
    }
    if !options.omit_history_token_components
        && body.len() > max
        && payload.get("history").and_then(|h| h.get("daily")).is_some_and(Value::is_array)
    {
        payload["history"] = history_without_token_components(&payload["history"]);
        body = body_of(&payload);
    }
    if body.len() > max && project_entries(payload.get("allTime")) > 0 {
        let omissions = payload.as_object_mut().and_then(|m| m.shift_remove("sessionDetailsOmitted"));
        omit_project_rollup(&mut payload, options.all_time_projects_revision.as_deref());
        if let Some(o) = omissions {
            payload["sessionDetailsOmitted"] = o;
        }
        body = body_of(&payload);
    }
    if body.len() > max {
        for name in ["month", "today"] {
            fit_period_sessions(&mut payload, summary, name, max);
            body = body_of(&payload);
            if body.len() <= max {
                break;
            }
        }
    }
    let bytes = body.len();
    if bytes > max && has_model_throughput(&payload, "today") {
        return serialize_sync_payload(summary, &PayloadOptions { omit_model_throughput: true, ..options.clone() });
    }
    SerializedPayload { payload, body, bytes }
}

/// `syncPayload`.
pub fn sync_payload(summary: &Value, options: &PayloadOptions) -> Value {
    serialize_sync_payload(summary, options).payload
}

/// The reduced retry `postSyncPayload` sends after a 413 (`LEGACY` budget,
/// no model timing, no additive History components, no all-time projects).
pub fn legacy_retry_options(options: &PayloadOptions) -> PayloadOptions {
    PayloadOptions {
        paged_sessions: false,
        max_bytes: Some(LEGACY_SYNC_PAYLOAD_BUDGET_BYTES),
        omit_history_token_components: true,
        omit_all_time_projects: true,
        omit_model_throughput: true,
        ..options.clone()
    }
}

#[cfg(test)]
mod tests;
