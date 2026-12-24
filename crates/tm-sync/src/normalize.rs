//! Period and session normalization on the wire shape.
//!
//! Ports upstream `src/shared/usage.js`: `emptyPeriod`, `emptySession`,
//! `normalizePeriod`, `normalizeSession`, `mergeSession`, `addSession`,
//! Tokscale row extraction (`collectUsageRows`, `sessionFromRow`,
//! `addUsageRowToPeriod`, `extractUsageFromTokscale`,
//! `extractUsageBundleFromTokscale`, `fallbackUsagePeriod`),
//! `normalizeModelThroughput`, `reconcileRenamedGlobalModels`, unpriced-token
//! maps, project rollups (`addProjectInto`, `projectRollupFromSessions`),
//! `addPeriodInto` / `mergePeriods`, and the live-activity rules of
//! `sessionLive.js` (`normalizeLiveActivity`, `canReplaceLiveActivity`,
//! `sessionWithActivity`, reasoning effort).
//!
//! Upstream tracks two per-object facts in `WeakSet`s (a session that saw a
//! live source; conflicting native/T3 identities). Here they live in a
//! [`PeriodState`] keyed by session key, scoped to the period being built.

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use crate::delta::{js_string, truthy};
use crate::payload::{is_reasonix_synthetic_session, normalize_session_title};
use crate::record::js_number;

const TOKEN_KEYS: [&str; 7] =
    ["totalTokens", "total_tokens", "totalTokenCount", "total_token_count", "tokens", "tokenCount", "token_count"];
const TOKEN_COMPONENT_KEYS: [&str; 26] = [
    "input",
    "inputTokens",
    "input_tokens",
    "promptTokens",
    "prompt_tokens",
    "output",
    "outputTokens",
    "output_tokens",
    "completionTokens",
    "completion_tokens",
    "cacheRead",
    "cacheReadTokens",
    "cache_read_tokens",
    "cacheWrite",
    "cacheWriteTokens",
    "cache_write_tokens",
    "cachedTokens",
    "cached_tokens",
    "cacheCreationInputTokens",
    "cache_creation_input_tokens",
    "cacheReadInputTokens",
    "cache_read_input_tokens",
    "totalInput",
    "totalOutput",
    "totalCacheRead",
    "totalCacheWrite",
];
const COST_KEYS: [&str; 6] = ["costUsd", "cost_usd", "costUSD", "cost", "totalCost", "total_cost"];
const MESSAGE_COUNT_KEYS: [&str; 5] = ["messageCount", "message_count", "messages", "totalMessages", "total_messages"];
const SESSION_ID_KEYS: [&str; 7] =
    ["sessionId", "session_id", "session", "conversationId", "conversation_id", "threadId", "thread_id"];
const INPUT_TOKEN_KEYS: [&str; 6] =
    ["input", "inputTokens", "input_tokens", "promptTokens", "prompt_tokens", "totalInput"];
const OUTPUT_TOKEN_KEYS: [&str; 6] =
    ["output", "outputTokens", "output_tokens", "completionTokens", "completion_tokens", "totalOutput"];
const CACHE_READ_TOKEN_KEYS: [&str; 7] = [
    "cacheRead",
    "cacheReadTokens",
    "cache_read_tokens",
    "cachedTokens",
    "cached_tokens",
    "cacheReadInputTokens",
    "totalCacheRead",
];
const CACHE_WRITE_TOKEN_KEYS: [&str; 5] =
    ["cacheWrite", "cacheWriteTokens", "cache_write_tokens", "cacheCreationInputTokens", "totalCacheWrite"];
const REASONING_TOKEN_KEYS: [&str; 3] = ["reasoning", "reasoningTokens", "reasoning_tokens"];
const TIMED_DURATION_KEYS: [&str; 4] = ["totalDurationMs", "total_duration_ms", "timedDurationMs", "timed_duration_ms"];
const TIMED_TOKEN_KEYS: [&str; 2] = ["timedTokens", "timed_tokens"];
const STARTED_AT_KEYS: [&str; 4] = ["startedAt", "started_at", "createdAt", "created_at"];
const LAST_USED_AT_KEYS: [&str; 7] =
    ["lastUsedAt", "last_used_at", "updatedAt", "updated_at", "lastActivityAt", "last_activity_at", "timestamp"];
const SESSION_TITLE_KEYS: [&str; 2] = ["sessionTitle", "session_title"];
const SESSION_MODEL_COMPONENT_FIELDS: [&str; 4] =
    ["inputTokens", "cacheReadTokens", "cacheWriteTokens", "outputTokens"];
const THROUGHPUT_FIELDS: [&str; 3] = ["timedTokens", "timedOutputTokens", "timedDurationMs"];
/// `TOKSCALE_DISJOINT_REASONING_CLIENTS` (`history.js`).
const DISJOINT_REASONING_CLIENTS: [&str; 20] = [
    "reasonix",
    "antigravity",
    "codex",
    "droid",
    "dsh",
    "grok",
    "gemini",
    "zcode",
    "opencode",
    "muse",
    "codebuddy",
    "workbuddy",
    "cherrystudio",
    "hermes",
    "jcode",
    "junie",
    "qoder",
    "qodercn",
    "mistral",
    "raven",
];
/// `SESSION_ACTIVITY_CLIENTS` (`sessionActivityProviders.js`).
const SESSION_ACTIVITY_CLIENTS: [&str; 3] = ["claude", "codex", "antigravity"];
const REASONIX_CLIENT: &str = "reasonix";
/// `UNATTRIBUTED_USAGE_CLIENT`.
pub const UNATTRIBUTED_USAGE_CLIENT: &str = "__unattributed";

// ---------------------------------------------------------------- numbers

/// `asNumber(value, fallback)`.
pub fn as_number_or(value: Option<&Value>, fallback: f64) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(fallback),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            s.replace(['$', ','], "").trim().parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(fallback)
        }
        _ => fallback,
    }
}

/// `asNumber(value)`.
pub fn as_number(value: Option<&Value>) -> f64 {
    as_number_or(value, 0.0)
}

/// `Math.max(0, Math.round(asNumber(value)))`.
fn count(value: Option<&Value>) -> f64 {
    js_round(as_number(value)).max(0.0)
}

/// `Math.round` (half up toward +∞).
pub fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

/// `a ?? b ?? c`: the first present, non-null value.
fn coalesce<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| obj.get(*k)).find(|v| !v.is_null())
}

fn first_number(obj: Option<&Value>, keys: &[&str]) -> f64 {
    let Some(o) = obj.and_then(Value::as_object) else { return 0.0 };
    keys.iter().filter_map(|k| o.get(*k)).map(|v| as_number(Some(v))).find(|v| *v != 0.0).unwrap_or(0.0)
}

fn first_present<'a>(obj: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let o = obj?.as_object()?;
    keys.iter().find_map(|k| o.get(*k))
}

fn first_string(obj: &Value, keys: &[&str]) -> String {
    let Some(o) = obj.as_object() else { return String::new() };
    keys.iter()
        .filter_map(|k| o.get(*k))
        .map(|v| js_string(v).trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn has_disjoint_reasoning(client: Option<&str>) -> bool {
    client
        .and_then(tm_core::history::normalize_tokscale_client_name)
        .is_some_and(|c| DISJOINT_REASONING_CLIENTS.contains(&c.as_str()))
}

fn token_value(obj: &Value) -> f64 {
    let direct = first_number(Some(obj), &TOKEN_KEYS);
    if direct != 0.0 {
        return direct;
    }
    let Some(o) = obj.as_object() else { return 0.0 };
    TOKEN_COMPONENT_KEYS.iter().filter_map(|k| o.get(*k)).map(|v| as_number(Some(v))).sum()
}

fn token_value_for_client(obj: &Value, client: Option<&str>) -> f64 {
    let base = token_value(obj);
    if !has_disjoint_reasoning(client) || first_number(Some(obj), &TOKEN_KEYS) != 0.0 {
        return base;
    }
    base + first_number(Some(obj), &REASONING_TOKEN_KEYS).max(0.0)
}

fn output_value_for_client(obj: &Value, client: Option<&str>) -> f64 {
    let output = first_number(Some(obj), &OUTPUT_TOKEN_KEYS).max(0.0);
    if has_disjoint_reasoning(client) {
        output + first_number(Some(obj), &REASONING_TOKEN_KEYS).max(0.0)
    } else {
        output
    }
}

fn cost_value(obj: &Value) -> f64 {
    first_number(Some(obj), &COST_KEYS)
}

/// `timestampMs`: `new Date(value)` for ISO strings, day keys and epoch ms.
pub fn timestamp_ms(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).map_or(0, |f| f as i64),
        Some(Value::String(s)) => parse_date(s).unwrap_or(0),
        _ => 0,
    }
}

fn parse_date(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(s) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc2822(s) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d") {
        return d.and_hms_opt(0, 0, 0).map(|t| t.and_utc().timestamp_millis());
    }
    for f in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S%.f"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(s, f) {
            return Some(d.and_utc().timestamp_millis());
        }
    }
    None
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// `normalizeIsoTimestamp`.
pub fn normalize_iso_timestamp(value: Option<&Value>) -> String {
    let ms = timestamp_ms(value);
    if ms > 0 { iso(ms) } else { String::new() }
}

fn str_ts(s: &str) -> String {
    normalize_iso_timestamp(Some(&Value::String(s.to_string())))
}

// ---------------------------------------------------------------- names

/// `normalizeClientName`.
pub fn normalize_client_name(value: Option<&Value>) -> Option<String> {
    let raw = value.map(js_string).unwrap_or_default();
    tm_core::usage::normalize_client_name(&raw)
}

fn client_str(value: &str) -> Option<String> {
    tm_core::usage::normalize_client_name(value)
}

/// `normalizeModelName`.
pub fn normalize_model_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    (!raw.is_empty()).then_some(raw)
}

/// `normalizeModelNameForClient`.
pub fn normalize_model_name_for_client(value: &str, client: &str) -> Option<String> {
    let normalized = normalize_model_name(&tm_core::history::normalize_model_for_client(value, client))?;
    if client_str(client).as_deref() != Some(REASONIX_CLIENT) {
        return Some(normalized);
    }
    for prefix in ["deepseek/", "deepseek-flash/"] {
        if let Some(rest) = normalized.strip_prefix(prefix).filter(|r| !r.is_empty()) {
            return Some(rest.to_string());
        }
    }
    Some(normalized)
}

fn normalize_session_id(value: Option<&Value>) -> Option<String> {
    let raw = value.map(js_string).unwrap_or_default().trim().to_string();
    (!raw.is_empty()).then_some(raw)
}

fn normalize_provider_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    let mut out = String::new();
    let mut dash = false;
    for c in raw.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
            dash = false;
        } else if !dash {
            out.push('-');
            dash = true;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn detect_client(obj: &Value) -> Option<String> {
    let v = ["client", "clients", "source", "platform", "agent", "tool", "name"]
        .iter()
        .filter_map(|k| obj.get(*k))
        .find(|v| truthy(v))?;
    normalize_client_name(Some(v))
}

fn detect_model(obj: &Value, client: Option<&str>) -> Option<String> {
    let v = ["model", "modelName", "model_name", "deployment", "engine"]
        .iter()
        .filter_map(|k| obj.get(*k))
        .find(|v| truthy(v));
    let raw = v.map(js_string).unwrap_or_default();
    normalize_model_name_for_client(&raw, client.unwrap_or(""))
}

fn normalize_session_kind(value: Option<&Value>) -> &'static str {
    if value.map(js_string).unwrap_or_default().trim() == "background-review" { "background-review" } else { "" }
}

/// `canonicalProjectKey`.
pub fn canonical_project_key(value: &str) -> String {
    let label: String = value.trim().nfc().collect();
    if label.is_empty() { String::new() } else { label.to_lowercase().nfc().collect() }
}

/// `deterministicProjectLabel`.
pub fn deterministic_project_label(left: &str, right: &str) -> String {
    let a: String = left.trim().nfc().collect();
    let b: String = right.trim().nfc().collect();
    if a.is_empty() {
        return b;
    }
    if b.is_empty() {
        return a;
    }
    if a.encode_utf16().cmp(b.encode_utf16()) == std::cmp::Ordering::Less { a } else { b }
}

// ---------------------------------------------------------------- live activity

/// `isSessionActivityClient`.
pub fn is_session_activity_client(client: &str) -> bool {
    SESSION_ACTIVITY_CLIENTS.contains(&client)
}

/// `isSessionReasoningEffortClient`.
pub fn is_session_reasoning_effort_client(client: &str) -> bool {
    client == "codex" || client == "claude"
}

/// `normalizeReasoningEffort`.
pub fn normalize_reasoning_effort(value: Option<&Value>) -> Value {
    let Some(s) = value.and_then(Value::as_str) else { return Value::Null };
    let e = s.trim();
    let ok = !e.is_empty()
        && e.len() <= 32
        && e.starts_with(|c: char| c.is_ascii_alphabetic())
        && e.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !e.eq_ignore_ascii_case("unknown");
    if ok { Value::String(e.to_string()) } else { Value::Null }
}

/// `normalizeLiveActivity`.
pub fn normalize_live_activity(value: Option<&Value>) -> Option<Value> {
    let v = value?;
    let state =
        v.get("state").and_then(Value::as_str).filter(|s| ["running", "waiting", "idle", "unknown"].contains(s))?;
    let at = timestamp_ms(v.get("observedAt").map(|o| Value::String(js_string(o))).as_ref());
    (at != 0).then(|| json!({ "state": state, "observedAt": iso(at) }))
}

/// `canReplaceLiveActivity(previous, next, now)`.
pub fn can_replace_live_activity(previous: Option<&Value>, next: &Value, now_ms: i64) -> bool {
    let ts = |v: Option<&Value>| {
        v.and_then(|v| v.get("observedAt")).and_then(Value::as_str).and_then(parse_date).unwrap_or(0)
    };
    let incoming = ts(Some(next));
    let prior = ts(previous);
    incoming > 0 && incoming <= now_ms && (prior > now_ms || incoming >= prior)
}

fn is_archived(session: &Value) -> bool {
    ["archived", "deleted", "sourceDeleted"].iter().any(|k| session.get(*k) == Some(&Value::Bool(true)))
}

/// `sessionWithActivity(period, key, session, now)`.
pub fn session_with_activity(period: &Value, key: &str, session: &Value, now_ms: i64) -> Value {
    if !session.is_object() || is_archived(session) {
        return session.clone();
    }
    let Some(observation) = normalize_live_activity(period.get("sessionActivity").and_then(|a| a.get(key))) else {
        return session.clone();
    };
    let client = session.get("client").and_then(Value::as_str).unwrap_or("");
    if !is_session_activity_client(client)
        || !can_replace_live_activity(session.get("liveActivity"), &observation, now_ms)
    {
        return session.clone();
    }
    let mut s = session.clone();
    s["liveActivity"] = observation;
    s
}

// ---------------------------------------------------------------- shapes

fn obj() -> Value {
    Value::Object(Map::new())
}

/// `emptyPeriod()`.
pub fn empty_period() -> Value {
    json!({
        "capabilities": { "tokenComponents": true, "throughput": true },
        "totalTokens": 0, "costUsd": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0, "outputTokens": 0,
        "unclassifiedTokens": 0, "timedTokens": 0, "timedOutputTokens": 0, "timedDurationMs": 0,
        "modelThroughput": {}, "clients": {}, "clientCosts": {}, "clientCacheReads": {}, "clientCacheWrites": {},
        "clientOutputs": {}, "clientUnclassifiedTokens": {}, "models": {}, "modelCosts": {}, "modelCacheReads": {},
        "modelCacheWrites": {}, "modelOutputs": {}, "modelUnclassifiedTokens": {}, "clientModels": {},
        "clientModelCosts": {}, "projects": {}, "sessions": {}
    })
}

/// `emptySession(client, id)`.
pub fn empty_session(client: &str, id: &str) -> Value {
    json!({
        "client": client, "sessionId": id, "totalTokens": 0, "costUsd": 0, "messageCount": 0, "inputTokens": 0,
        "outputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0, "reasoningTokens": 0,
        "timedOutputTokens": 0, "timedDurationMs": 0, "startedAt": "", "lastUsedAt": "", "contextTokens": 0,
        "contextWindow": 0, "projectId": "", "projectLabel": "", "title": "", "sessionKind": "", "models": {},
        "modelCosts": {}, "providers": {}
    })
}

fn num(v: &Value, key: &str) -> f64 {
    as_number(v.get(key))
}

fn set(v: &mut Value, key: &str, n: f64) {
    v[key] = js_number(n);
}

fn add(v: &mut Value, key: &str, n: f64) {
    let cur = num(v, key);
    set(v, key, cur + n);
}

fn map_add(v: &mut Value, field: &str, key: &str, n: f64) {
    if !v.get(field).is_some_and(Value::is_object) {
        v[field] = obj();
    }
    add(&mut v[field], key, n);
}

fn nested_add(v: &mut Value, field: &str, outer: &str, key: &str, n: f64) {
    if !v.get(field).is_some_and(Value::is_object) {
        v[field] = obj();
    }
    if !v[field].get(outer).is_some_and(Value::is_object) {
        v[field][outer] = obj();
    }
    add(&mut v[field][outer], key, n);
}

fn has(v: &Value, key: &str) -> bool {
    v.as_object().is_some_and(|m| m.contains_key(key))
}

fn remove(v: &mut Value, key: &str) -> Option<Value> {
    v.as_object_mut().and_then(|m| m.shift_remove(key))
}

fn entries(v: Option<&Value>) -> Vec<(String, Value)> {
    v.and_then(Value::as_object).map(|m| m.iter().map(|(k, v)| (k.clone(), v.clone())).collect()).unwrap_or_default()
}

// ---------------------------------------------------------------- unpriced

/// `addUnpricedTokens(target, source, maximum)`.
pub(crate) fn add_unpriced_tokens(target: &mut Value, source: &Value, maximum: f64) {
    let c = count(source.get("unpricedTokens")).min(maximum);
    if c > 0.0 {
        add(target, "unpricedTokens", c);
    }
}

fn unpriced_map_total(map: Option<&Value>) -> f64 {
    map.and_then(Value::as_object).map(|m| m.values().map(|v| count(Some(v))).sum()).unwrap_or(0.0)
}

/// `mergeUnpricedMaps(target, source)`.
pub(crate) fn merge_unpriced_maps(target: &mut Value, source: &Value) {
    for field in ["clientUnpricedTokens", "modelUnpricedTokens"] {
        let mut remaining = (num(target, "unpricedTokens") - unpriced_map_total(target.get(field))).max(0.0);
        for (raw, value) in entries(source.get(field)) {
            let key = if field == "clientUnpricedTokens" { client_str(&raw) } else { normalize_model_name(&raw) };
            let Some(key) = key else { continue };
            let c = remaining.min(count(Some(&value)));
            if c == 0.0 {
                continue;
            }
            map_add(target, field, &key, c);
            remaining -= c;
        }
    }
    let existing = target.get("clientModelUnpricedTokens").cloned().unwrap_or_else(obj);
    let used: f64 = existing.as_object().map(|m| m.values().map(|v| unpriced_map_total(Some(v))).sum()).unwrap_or(0.0);
    let mut remaining = (num(target, "unpricedTokens") - used).max(0.0);
    for (raw_client, models) in entries(source.get("clientModelUnpricedTokens")) {
        let Some(client) = client_str(&raw_client) else { continue };
        let existing_models = target.get("clientModelUnpricedTokens").and_then(|m| m.get(&client)).cloned();
        let mut client_remaining = match target.get("clientUnpricedTokens").and_then(|m| m.get(&client)) {
            Some(v) => (as_number(Some(v)) - unpriced_map_total(existing_models.as_ref())).max(0.0),
            None => remaining,
        };
        for (raw_model, value) in entries(Some(&models)) {
            let Some(model) = normalize_model_name_for_client(&raw_model, &client) else { continue };
            let c = remaining.min(client_remaining).min(count(Some(&value)));
            if c == 0.0 {
                continue;
            }
            nested_add(target, "clientModelUnpricedTokens", &client, &model, c);
            remaining -= c;
            client_remaining -= c;
        }
    }
}

// ---------------------------------------------------------------- projects

fn add_project_models(project: &mut Value, models: Option<&Value>, token_limit: f64) {
    let Some(m) = models.and_then(Value::as_object) else { return };
    let mut remaining = count(Some(&json!(token_limit)));
    let mut list: Vec<(&String, &Value)> = m.iter().collect();
    list.sort_by(|a, b| a.0.cmp(b.0));
    for (raw, value) in list {
        let Some(model) = normalize_model_name(raw) else { continue };
        if remaining <= 0.0 {
            continue;
        }
        let tokens = remaining.min(count(Some(value)));
        if tokens <= 0.0 {
            continue;
        }
        map_add(project, "models", &model, tokens);
        remaining -= tokens;
    }
}

fn empty_project(label: &str) -> Value {
    let label: String = label.trim().nfc().collect();
    json!({ "label": label, "tokens": 0, "costUsd": 0, "clients": {} })
}

/// `addProjectInto(projects, rawKey, source)`.
pub fn add_project_into(projects: &mut Value, raw_key: &str, source: &Value) {
    if !source.is_object() {
        return;
    }
    let label_src = source.get("label").filter(|v| truthy(v)).map(js_string).unwrap_or_else(|| raw_key.to_string());
    let label: String = label_src.trim().nfc().collect();
    let key = canonical_project_key(if label.is_empty() { raw_key } else { &label });
    if key.is_empty() {
        return;
    }
    let display = if label.is_empty() { raw_key.to_string() } else { label };
    if !has(projects, &key) {
        projects[&key] = empty_project(&display);
    }
    let target = &mut projects[&key];
    let current = target.get("label").map(js_string).unwrap_or_default();
    target["label"] = json!(deterministic_project_label(&current, &display));
    let tokens = count(coalesce(source, &["tokens", "totalTokens"]));
    add(target, "tokens", tokens);
    add(target, "costUsd", as_number(coalesce(source, &["costUsd", "cost"])));
    add_unpriced_tokens(target, source, tokens);
    add_project_models(target, source.get("models"), tokens);
    for (client, t) in entries(source.get("clients")) {
        let Some(key) = client_str(&client) else { continue };
        map_add(target, "clients", &key, count(Some(&t)));
    }
}

/// `normalizeProjects`.
pub fn normalize_projects(value: Option<&Value>) -> Value {
    let mut projects = obj();
    for (k, p) in entries(value) {
        add_project_into(&mut projects, &k, &p);
    }
    projects
}

/// `projectRollupFromSessions`.
pub fn project_rollup_from_sessions(sessions: Option<&Value>) -> Value {
    let mut projects = obj();
    for (_, session) in entries(sessions) {
        if is_reasonix_synthetic_session(&session, "") {
            continue;
        }
        let label: String = session.get("projectLabel").map(js_string).unwrap_or_default().trim().nfc().collect();
        let key = canonical_project_key(&label);
        if key.is_empty() {
            continue;
        }
        if !has(&projects, &key) {
            projects[&key] = empty_project(&label);
        }
        let p = &mut projects[&key];
        let current = p.get("label").map(js_string).unwrap_or_default();
        p["label"] = json!(deterministic_project_label(&current, &label));
        let tokens = count(session.get("totalTokens"));
        add(p, "tokens", tokens);
        add(p, "costUsd", num(&session, "costUsd"));
        add_unpriced_tokens(p, &session, tokens);
        add_project_models(p, session.get("models"), tokens);
        if let Some(client) = normalize_client_name(session.get("client"))
            && tokens > 0.0
        {
            map_add(p, "clients", &client, tokens);
        }
    }
    projects
}

// ---------------------------------------------------------------- sessions

/// Per-period facts upstream keeps in `WeakSet`s.
#[derive(Debug, Default, Clone)]
pub struct PeriodState {
    live_source: HashSet<String>,
    native_conflict: HashSet<String>,
    t3_conflict: HashSet<String>,
}

fn normalize_parent_session_id(value: Option<&Value>, session_id: &str, parent_client: &str, client: &str) -> String {
    match normalize_session_id(value) {
        Some(p) if p != session_id || (!parent_client.is_empty() && parent_client != client) => p,
        _ => String::new(),
    }
}

fn apply_parent_link(target: &mut Value, source: &Value) {
    let client = target.get("client").map(js_string).unwrap_or_default();
    let parent_client =
        normalize_client_name(coalesce(source, &["parentClient", "parent_client"])).unwrap_or(client.clone());
    let sid = target.get("sessionId").map(js_string).unwrap_or_default();
    let parent = normalize_parent_session_id(
        coalesce(source, &["parentSessionId", "parent_session_id"]),
        &sid,
        &parent_client,
        &client,
    );
    if parent.is_empty() {
        return;
    }
    target["parentSessionId"] = json!(parent);
    if source.get("t3ParentLink") == Some(&Value::Bool(true)) {
        target["t3ParentLink"] = json!(true);
    } else {
        remove(target, "t3ParentLink");
    }
    if parent_client != client {
        target["parentClient"] = json!(parent_client);
    } else {
        remove(target, "parentClient");
    }
}

fn valid_native_id(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    parts.len() == 5 && parts.iter().zip(lens).all(|(p, n)| p.len() == n && p.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn apply_identity(target: &mut Value, field: &str, id: String, conflicts: &mut HashSet<String>, key: &str) {
    if id.is_empty() || conflicts.contains(key) {
        return;
    }
    match target.get(field).and_then(Value::as_str) {
        Some(existing) if !existing.is_empty() && existing != id => {
            remove(target, field);
            conflicts.insert(key.to_string());
        }
        _ => target[field] = json!(id),
    }
}

fn native_id(source: &Value) -> String {
    match (source.get("client").and_then(Value::as_str), source.get("nativeSessionId").and_then(Value::as_str)) {
        (Some("codex"), Some(id)) if valid_native_id(id) => id.to_lowercase(),
        _ => String::new(),
    }
}

fn t3_id(source: &Value) -> String {
    match source.get("t3ThreadId").and_then(Value::as_str) {
        Some(id)
            if id.len() <= 1024
                && id.starts_with(|c: char| c.is_ascii_alphanumeric())
                && id.chars().all(|c| c.is_ascii_alphanumeric() || ":%_.-".contains(c)) =>
        {
            id.to_string()
        }
        _ => String::new(),
    }
}

fn normalize_prompt_cache(input: Option<&Value>) -> Value {
    let observed = normalize_iso_timestamp(input.and_then(|i| i.get("observedAt")));
    let ttl = input.and_then(|i| i.get("ttlSeconds")).and_then(Value::as_i64);
    match ttl {
        Some(t) if !observed.is_empty() && [300, 1800, 3600].contains(&t) => {
            json!({ "observedAt": observed, "ttlSeconds": t })
        }
        _ => Value::Null,
    }
}

fn session_token_components(input: &Value) -> [(&'static str, f64); 5] {
    let c = |keys: &[&str]| js_round(first_number(Some(input), keys)).max(0.0);
    [
        ("inputTokens", c(&INPUT_TOKEN_KEYS)),
        ("outputTokens", c(&OUTPUT_TOKEN_KEYS)),
        ("cacheReadTokens", c(&CACHE_READ_TOKEN_KEYS)),
        ("cacheWriteTokens", c(&CACHE_WRITE_TOKEN_KEYS)),
        ("reasoningTokens", c(&REASONING_TOKEN_KEYS)),
    ]
}

fn safe_nonneg_int(v: Option<&Value>) -> Option<i64> {
    v.and_then(Value::as_i64).filter(|n| *n >= 0 && *n <= 9_007_199_254_740_991)
}

/// `normalizeSessionModelComponents`.
fn normalize_session_model_components(
    input: Option<&Value>,
    session: &Value,
    normalize: impl Fn(&str) -> Option<String>,
) -> Option<Value> {
    let m = input?.as_object()?;
    let keys = ["totalTokens", "inputTokens", "cacheReadTokens", "cacheWriteTokens", "outputTokens"];
    let mut result = Map::new();
    for (raw, row) in m {
        let model = normalize(raw)?;
        if !row.is_object() {
            return None;
        }
        let vals: Vec<i64> = keys.iter().map(|k| safe_nonneg_int(row.get(*k))).collect::<Option<_>>()?;
        if vals[1..].iter().sum::<i64>() > vals[0] {
            return None;
        }
        let target = result.entry(model).or_insert_with(|| json!({ "totalTokens": 0, "inputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0, "outputTokens": 0 }));
        for (k, v) in keys.iter().zip(vals) {
            add(target, k, v as f64);
        }
    }
    for (model, row) in &result {
        if num(row, "totalTokens") > as_number(session.get("models").and_then(|m| m.get(model))) {
            return None;
        }
    }
    if result.values().map(|r| num(r, "totalTokens")).sum::<f64>() > num(session, "totalTokens") {
        return None;
    }
    for f in SESSION_MODEL_COMPONENT_FIELDS {
        if result.values().map(|r| num(r, f)).sum::<f64>() > num(session, f) {
            return None;
        }
    }
    (!result.is_empty()).then_some(Value::Object(result))
}

fn merge_session_model_components(target: &mut Value, source: &Value) {
    let Some(src) = source.get("modelTokenComponents").and_then(Value::as_object) else { return };
    if !target.get("modelTokenComponents").is_some_and(Value::is_object) {
        target["modelTokenComponents"] = obj();
    }
    for (model, row) in src {
        for k in ["totalTokens", "inputTokens", "cacheReadTokens", "cacheWriteTokens", "outputTokens"] {
            nested_add(target, "modelTokenComponents", model, k, num(row, k));
        }
    }
}

fn normalize_timed_output_tokens(value: Option<&Value>, output: f64, duration: f64) -> f64 {
    if duration > 0.0 { output.min(count(value)) } else { 0.0 }
}

/// `normalizeSession(input, fallbackKey)`.
pub fn normalize_session(input: &Value, fallback_key: &str) -> Option<Value> {
    if !input.is_object() || is_reasonix_synthetic_session(input, fallback_key) {
        return None;
    }
    let client_src =
        ["client", "source", "platform", "agent", "tool"].iter().filter_map(|k| input.get(*k)).find(|v| truthy(v));
    let client = normalize_client_name(client_src)?;
    let id_src = ["sessionId", "session_id", "session", "conversationId", "conversation_id", "threadId", "thread_id"]
        .iter()
        .filter_map(|k| input.get(*k))
        .find(|v| truthy(v))
        .cloned()
        .unwrap_or_else(|| json!(fallback_key));
    let id = normalize_session_id(Some(&id_src))?;
    if client == REASONIX_CLIENT {
        return None;
    }
    let mut s = empty_session(&client, &id);
    let comps = session_token_components(input);
    for (k, v) in comps {
        set(&mut s, k, v);
    }
    let component_total = comps[0].1 + comps[1].1 + comps[2].1 + comps[3].1;
    let total = coalesce(input, &["totalTokens", "total_tokens", "tokens"]).cloned().unwrap_or(json!(component_total));
    set(&mut s, "totalTokens", count(Some(&total)));
    set(&mut s, "costUsd", as_number(coalesce(input, &["costUsd", "cost_usd", "cost"])));
    let total_tokens = num(&s, "totalTokens");
    add_unpriced_tokens(&mut s, input, total_tokens);
    set(&mut s, "messageCount", js_round(first_number(Some(input), &MESSAGE_COUNT_KEYS)).max(0.0));
    let duration = count(coalesce(input, &["timedDurationMs", "timed_duration_ms"]));
    set(&mut s, "timedDurationMs", duration);
    let output = num(&s, "outputTokens");
    set(
        &mut s,
        "timedOutputTokens",
        normalize_timed_output_tokens(coalesce(input, &["timedOutputTokens", "timed_output_tokens"]), output, duration),
    );
    s["startedAt"] = json!(str_ts(&first_string(input, &STARTED_AT_KEYS)));
    s["lastUsedAt"] = json!(str_ts(&first_string(input, &LAST_USED_AT_KEYS)));
    if has(input, "latestModel") {
        s["latestModel"] = match input.get("latestModel").and_then(Value::as_str).filter(|v| v.len() <= 256) {
            Some(m) => normalize_model_name_for_client(m, &client).map_or(Value::Null, Value::String),
            None => Value::Null,
        };
    }
    if has(input, "promptCache") {
        s["promptCache"] = normalize_prompt_cache(input.get("promptCache"));
    }
    if is_session_reasoning_effort_client(&client) && has(input, "reasoningEffort") {
        s["reasoningEffort"] = normalize_reasoning_effort(input.get("reasoningEffort"));
    }
    set(&mut s, "contextTokens", count(coalesce(input, &["contextTokens", "context_tokens"])));
    set(&mut s, "contextWindow", count(coalesce(input, &["contextWindow", "context_window"])));
    if let Some(Value::Bool(b)) = input.get("turnEnded") {
        s["turnEnded"] = json!(b)
    }
    if client == "codex"
        && let Some(Value::Bool(b)) = input.get("waitingForInput")
    {
        s["waitingForInput"] = json!(b);
    }
    if is_session_activity_client(&client)
        && let Some(a) = normalize_live_activity(input.get("liveActivity"))
    {
        s["liveActivity"] = a;
    }
    let text = |keys: &[&str]| {
        keys.iter().filter_map(|k| input.get(*k)).find(|v| truthy(v)).map(js_string).unwrap_or_default()
    };
    s["projectId"] = json!(text(&["projectId", "project_id"]).trim());
    s["projectLabel"] = json!(text(&["projectLabel", "project_label"]).trim());
    s["title"] = json!(normalize_session_title(&text(&["title", "sessionTitle", "session_title"])));
    s["sessionKind"] = json!(normalize_session_kind(
        ["sessionKind", "session_kind"].iter().filter_map(|k| input.get(*k)).find(|v| truthy(v))
    ));
    let mut scratch = HashSet::new();
    apply_identity(&mut s, "nativeSessionId", native_id(input), &mut scratch, "");
    let mut scratch = HashSet::new();
    apply_identity(&mut s, "t3ThreadId", t3_id(input), &mut scratch, "");
    apply_parent_link(&mut s, input);
    if client == "codex" && input.get("usageSource").and_then(Value::as_str) == Some("codex-dots-local") {
        s["usageSource"] = json!("codex-dots-local");
        s["usageCoverage"] = json!("observed-only");
    }
    for (m, v) in entries(input.get("models")) {
        if let Some(k) = normalize_model_name_for_client(&m, &client) {
            map_add(&mut s, "models", &k, count(Some(&v)));
        }
    }
    for (m, v) in entries(input.get("modelCosts")) {
        if let Some(k) = normalize_model_name_for_client(&m, &client) {
            map_add(&mut s, "modelCosts", &k, as_number(Some(&v)));
        }
    }
    let c = client.clone();
    if let Some(comps) = normalize_session_model_components(input.get("modelTokenComponents"), &s, |m| {
        normalize_model_name_for_client(m, &c)
    }) {
        s["modelTokenComponents"] = comps;
    }
    for (p, v) in entries(input.get("providers")) {
        if let Some(k) = normalize_provider_name(&p) {
            map_add(&mut s, "providers", &k, count(Some(&v)));
        }
    }
    if is_archived(input) {
        s["archived"] = json!(true);
    }
    Some(s)
}

/// `mergeSession(target, source, now)`; `key` scopes the per-period flags.
pub fn merge_session(target: &mut Value, source: &Value, now_ms: i64, key: &str, state: &mut PeriodState) {
    merge_session_model_components(target, source);
    let source_tokens = count(source.get("totalTokens"));
    add(target, "totalTokens", source_tokens);
    add(target, "costUsd", num(source, "costUsd"));
    add_unpriced_tokens(target, source, source_tokens);
    for f in [
        "messageCount",
        "inputTokens",
        "outputTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "reasoningTokens",
        "timedOutputTokens",
        "timedDurationMs",
    ] {
        add(target, f, count(source.get(f)));
    }
    let source_started = timestamp_ms(source.get("startedAt"));
    let target_started = timestamp_ms(target.get("startedAt"));
    if source_started != 0 && (target_started == 0 || source_started < target_started) {
        target["startedAt"] = json!(iso(source_started));
    }
    let source_last = timestamp_ms(source.get("lastUsedAt"));
    let target_last = timestamp_ms(target.get("lastUsedAt"));
    if source_last != 0 && source_last > target_last {
        target["lastUsedAt"] = json!(iso(source_last));
    }
    if has(source, "promptCache") && source_last >= target_last {
        target["promptCache"] = normalize_prompt_cache(source.get("promptCache"));
    }
    let source_client = source.get("client").map(js_string).unwrap_or_default();
    if is_session_reasoning_effort_client(&source_client) && source_last >= target_last {
        if source_last > target_last || !has(target, "reasoningEffort") {
            if has(source, "reasoningEffort") || has(target, "reasoningEffort") {
                target["reasoningEffort"] = normalize_reasoning_effort(source.get("reasoningEffort"));
            }
        } else if has(source, "reasoningEffort") && target.get("reasoningEffort") != source.get("reasoningEffort") {
            target["reasoningEffort"] = Value::Null;
        }
    }
    if source_last >= target_last {
        if source_last > target_last || !has(target, "latestModel") {
            if has(source, "latestModel") || has(target, "latestModel") {
                target["latestModel"] = source.get("latestModel").cloned().unwrap_or(Value::Null);
            }
        } else if has(source, "latestModel") && target.get("latestModel") != source.get("latestModel") {
            target["latestModel"] = Value::Null;
        }
    }
    let source_project = source.get("projectId").map(js_string).unwrap_or_default();
    let target_project = target.get("projectId").map(js_string).unwrap_or_default();
    if target_project.is_empty() && !source_project.is_empty() {
        target["projectId"] = json!(source_project);
        target["projectLabel"] = json!(source.get("projectLabel").map(js_string).unwrap_or_default());
    } else if target_project == source_project
        && target.get("projectLabel").map(js_string).unwrap_or_default().is_empty()
        && source.get("projectLabel").is_some_and(truthy)
    {
        target["projectLabel"] = json!(js_string(&source["projectLabel"]));
    }
    let source_window = count(source.get("contextWindow"));
    if source_window > 0.0 && (count(target.get("contextWindow")) <= 0.0 || source_last >= target_last) {
        set(target, "contextWindow", source_window);
        set(target, "contextTokens", count(source.get("contextTokens")));
    }
    if has(source, "turnEnded") {
        let ended = source.get("turnEnded") == Some(&Value::Bool(true));
        if source_last > target_last {
            target["turnEnded"] = json!(ended);
        } else if ended && source_last == target_last {
            target["turnEnded"] = json!(true);
        }
    }
    if source_client == "codex"
        && let Some(Value::Bool(waiting)) = source.get("waitingForInput")
    {
        let tw = target.get("waitingForInput");
        if source_last > target_last || (source_last == target_last && (tw != Some(&Value::Bool(false)) || !*waiting)) {
            target["waitingForInput"] = json!(waiting);
        }
    }
    if is_session_activity_client(&source_client)
        && let Some(reading) = normalize_live_activity(source.get("liveActivity"))
        && can_replace_live_activity(target.get("liveActivity"), &reading, now_ms)
    {
        target["liveActivity"] = reading;
    }
    if !target.get("title").is_some_and(truthy) && source.get("title").is_some_and(truthy) {
        target["title"] = json!(normalize_session_title(&js_string(&source["title"])));
    }
    if !target.get("sessionKind").is_some_and(truthy) && source.get("sessionKind").is_some_and(truthy) {
        target["sessionKind"] = json!(normalize_session_kind(source.get("sessionKind")));
    }
    apply_identity(target, "nativeSessionId", native_id(source), &mut state.native_conflict, key);
    apply_identity(target, "t3ThreadId", t3_id(source), &mut state.t3_conflict, key);
    if !target.get("parentSessionId").is_some_and(truthy) && source.get("parentSessionId").is_some_and(truthy) {
        apply_parent_link(target, source);
    }
    if source.get("usageSource").and_then(Value::as_str) == Some("codex-dots-local") {
        target["usageSource"] = json!("codex-dots-local");
        target["usageCoverage"] = json!("observed-only");
    }
    let tc = target.get("client").map(js_string).unwrap_or_default();
    for (m, v) in entries(source.get("models")) {
        if let Some(k) = normalize_model_name_for_client(&m, &tc) {
            map_add(target, "models", &k, count(Some(&v)));
        }
    }
    for (m, v) in entries(source.get("modelCosts")) {
        if let Some(k) = normalize_model_name_for_client(&m, &tc) {
            map_add(target, "modelCosts", &k, as_number(Some(&v)));
        }
    }
    for (p, v) in entries(source.get("providers")) {
        if let Some(k) = normalize_provider_name(&p) {
            map_add(target, "providers", &k, count(Some(&v)));
        }
    }
    if !is_archived(source) {
        state.live_source.insert(key.to_string());
        remove(target, "archived");
    } else if !state.live_source.contains(key) {
        target["archived"] = json!(true);
    }
}

/// `addSession(period, session, now)`.
pub fn add_session(period: &mut Value, session: &Value, now_ms: i64, state: &mut PeriodState) {
    let client = session.get("client").map(js_string).unwrap_or_default();
    let id = session.get("sessionId").map(js_string).unwrap_or_default();
    if client.is_empty() || id.is_empty() || is_reasonix_synthetic_session(session, "") {
        return;
    }
    let key = format!("{client}:{id}");
    if is_reasonix_synthetic_session(session, &key) {
        return;
    }
    if !period.get("sessions").is_some_and(Value::is_object) {
        period["sessions"] = obj();
    }
    if !has(&period["sessions"], &key) {
        period["sessions"][&key] = empty_session(&client, &id);
    }
    merge_session(&mut period["sessions"][&key], session, now_ms, &key, state);
}

// ---------------------------------------------------------------- Tokscale rows

fn entry_throughput(row: &Value, output: f64, client: Option<&str>) -> (f64, f64) {
    let perf = row.get("performance").filter(|p| p.is_object());
    let duration = js_round(first_number(perf, &TIMED_DURATION_KEYS)).max(0.0);
    let Some(timed) = first_present(perf, &["timedOutputTokens", "timed_output_tokens"]) else {
        return (if duration > 0.0 { output } else { 0.0 }, duration);
    };
    let reasoning = if has_disjoint_reasoning(client) {
        count(first_present(perf, &["timedReasoningTokens", "timed_reasoning_tokens"]))
    } else {
        0.0
    };
    (normalize_timed_output_tokens(Some(&json!(count(Some(timed)) + reasoning)), output, duration), duration)
}

fn detect_session_id(obj: &Value) -> Option<String> {
    let s = first_string(obj, &SESSION_ID_KEYS);
    (!s.is_empty()).then_some(s)
}

fn looks_like_usage_row(obj: &Value) -> bool {
    if !obj.is_object() {
        return false;
    }
    let client = detect_client(obj);
    if token_value_for_client(obj, client.as_deref()) == 0.0 && cost_value(obj) == 0.0 {
        return false;
    }
    ["client", "clients", "source", "platform", "agent", "tool", "model", "provider", "date", "name"]
        .iter()
        .any(|k| obj.get(*k).is_some_and(truthy))
        || detect_session_id(obj).is_some()
}

fn collect_usage_rows<'a>(node: &'a Value, rows: &mut Vec<&'a Value>) {
    match node {
        Value::Array(list) => list.iter().for_each(|i| collect_usage_rows(i, rows)),
        Value::Object(map) => {
            if looks_like_usage_row(node) {
                rows.push(node);
                return;
            }
            for v in map.values() {
                if v.is_object() || v.is_array() {
                    collect_usage_rows(v, rows);
                }
            }
        }
        _ => {}
    }
}

/// `sessionFromRow`.
fn session_from_row(row: &Value) -> Option<Value> {
    let client = detect_client(row)?;
    if client == REASONIX_CLIENT || is_reasonix_synthetic_session(row, "") {
        return None;
    }
    let id = detect_session_id(row)?;
    let mut s = empty_session(&client, &id);
    let total = js_round(token_value_for_client(row, Some(&client))).max(0.0);
    set(&mut s, "totalTokens", total);
    set(&mut s, "costUsd", cost_value(row));
    add_unpriced_tokens(&mut s, row, total);
    set(&mut s, "messageCount", js_round(first_number(Some(row), &MESSAGE_COUNT_KEYS)).max(0.0));
    for (k, v) in session_token_components(row) {
        set(&mut s, k, v);
    }
    let output = js_round(output_value_for_client(row, Some(&client))).max(0.0);
    set(&mut s, "outputTokens", output);
    let (timed, duration) = entry_throughput(row, output, Some(&client));
    set(&mut s, "timedOutputTokens", timed);
    set(&mut s, "timedDurationMs", duration);
    s["startedAt"] = json!(str_ts(&first_string(row, &STARTED_AT_KEYS)));
    s["lastUsedAt"] = json!(str_ts(&first_string(row, &LAST_USED_AT_KEYS)));
    let text =
        |keys: &[&str]| keys.iter().filter_map(|k| row.get(*k)).find(|v| truthy(v)).map(js_string).unwrap_or_default();
    s["projectId"] = json!(text(&["projectId", "project_id"]).trim());
    s["projectLabel"] = json!(text(&["projectLabel", "project_label"]).trim());
    s["title"] = json!(normalize_session_title(&first_string(row, &SESSION_TITLE_KEYS)));
    s["sessionKind"] = json!(normalize_session_kind(
        ["sessionKind", "session_kind"].iter().filter_map(|k| row.get(*k)).find(|v| truthy(v))
    ));
    apply_parent_link(&mut s, row);
    let model = detect_model(row, Some(&client));
    if let Some(m) = model.as_deref().filter(|_| total > 0.0) {
        map_add(&mut s, "models", m, total);
        let comps: Map<String, Value> =
            ["totalTokens", "inputTokens", "cacheReadTokens", "cacheWriteTokens", "outputTokens"]
                .iter()
                .map(|k| (k.to_string(), s[*k].clone()))
                .collect();
        let input = json!({ m: Value::Object(comps) });
        if let Some(c) = normalize_session_model_components(Some(&input), &s, |n| Some(n.to_string())) {
            s["modelTokenComponents"] = c;
        }
    }
    let cost = num(&s, "costUsd");
    if let Some(m) = model.as_deref().filter(|_| cost > 0.0) {
        map_add(&mut s, "modelCosts", m, cost);
    }
    if let Some(p) = row.get("provider").map(js_string).as_deref().and_then(normalize_provider_name)
        && total > 0.0
    {
        map_add(&mut s, "providers", &p, total);
    }
    Some(s)
}

/// `addUsageRowToPeriod`.
fn add_usage_row_to_period(period: &mut Value, row: &Value, client: Option<&str>, state: &mut PeriodState) {
    let tokens = token_value_for_client(row, client);
    let cost = cost_value(row);
    let cache_read = js_round(first_number(Some(row), &CACHE_READ_TOKEN_KEYS)).max(0.0);
    let cache_write = js_round(first_number(Some(row), &CACHE_WRITE_TOKEN_KEYS)).max(0.0);
    let output = js_round(output_value_for_client(row, client)).max(0.0);
    let perf = row.get("performance").filter(|p| p.is_object());
    let timed_tokens = js_round(first_number(perf, &TIMED_TOKEN_KEYS)).max(0.0);
    let (timed_output, duration) = entry_throughput(row, output, client);
    let model = detect_model(row, client);
    let rounded = js_round(tokens).max(0.0);
    add(period, "totalTokens", rounded);
    add(period, "costUsd", cost);
    let unpriced = rounded.min(count(row.get("unpricedTokens")));
    add_unpriced_tokens(period, &json!({ "unpricedTokens": unpriced }), f64::INFINITY);
    if unpriced > 0.0 {
        let mut src = json!({ "clientUnpricedTokens": {}, "modelUnpricedTokens": {}, "clientModelUnpricedTokens": {} });
        if let Some(c) = client {
            src["clientUnpricedTokens"][c] = json!(unpriced);
        }
        if let Some(m) = &model {
            src["modelUnpricedTokens"][m] = json!(unpriced);
        }
        if let (Some(c), Some(m)) = (client, &model) {
            src["clientModelUnpricedTokens"][c] = json!({ m: unpriced });
        }
        merge_unpriced_maps(period, &src);
    }
    add(period, "cacheReadTokens", cache_read);
    add(period, "cacheWriteTokens", cache_write);
    add(period, "outputTokens", output);
    add(period, "timedTokens", timed_tokens);
    add(period, "timedOutputTokens", timed_output);
    add(period, "timedDurationMs", duration);
    if let Some(m) = model.as_deref().filter(|_| duration > 0.0)
        && period.get("modelThroughput").is_some_and(Value::is_object)
    {
        for (f, v) in
            [("timedTokens", timed_tokens), ("timedOutputTokens", timed_output), ("timedDurationMs", duration)]
        {
            nested_add(period, "modelThroughput", m, f, v);
        }
    }
    let rt = js_round(tokens);
    if let Some(c) = client.filter(|_| tokens > 0.0) {
        map_add(period, "clients", c, rt);
        for (f, v) in [("clientCacheReads", cache_read), ("clientCacheWrites", cache_write), ("clientOutputs", output)]
        {
            if v > 0.0 {
                map_add(period, f, c, v);
            }
        }
    }
    if let Some(c) = client.filter(|_| cost > 0.0) {
        map_add(period, "clientCosts", c, cost);
    }
    if let Some(m) = model.as_deref().filter(|_| tokens > 0.0) {
        map_add(period, "models", m, rt);
        for (f, v) in [("modelCacheReads", cache_read), ("modelCacheWrites", cache_write), ("modelOutputs", output)] {
            if v > 0.0 {
                map_add(period, f, m, v);
            }
        }
    }
    if let Some(m) = model.as_deref().filter(|_| cost > 0.0) {
        map_add(period, "modelCosts", m, cost);
    }
    if let (Some(c), Some(m)) = (client, model.as_deref()) {
        if tokens > 0.0 {
            nested_add(period, "clientModels", c, m, rt);
        }
        if cost > 0.0 {
            nested_add(period, "clientModelCosts", c, m, cost);
        }
    }
    if let Some(session) = session_from_row(row) {
        let now = chrono::Utc::now().timestamp_millis();
        add_session(period, &session, now, state);
    }
}

fn fallback_usage_period(json: &Value) -> Value {
    let mut p = empty_period();
    let total = js_round(token_value(json)).max(0.0);
    set(&mut p, "totalTokens", total);
    set(&mut p, "costUsd", cost_value(json));
    p["capabilities"] = json!({ "tokenComponents": total == 0.0, "throughput": total == 0.0 });
    set(&mut p, "unclassifiedTokens", total);
    p
}

/// `extractUsageFromTokscale(json)`.
pub fn extract_usage_from_tokscale(json: &Value) -> Value {
    let mut rows = Vec::new();
    collect_usage_rows(json, &mut rows);
    if rows.is_empty() && (json.is_object() || json.is_array()) {
        return fallback_usage_period(json);
    }
    let mut period = empty_period();
    let mut state = PeriodState::default();
    for row in rows {
        let client = detect_client(row);
        add_usage_row_to_period(&mut period, row, client.as_deref(), &mut state);
    }
    period
}

/// `extractUsageBundleFromTokscale(json)`: the public period plus exact
/// per-client partitions.
pub fn extract_usage_bundle_from_tokscale(json: &Value) -> (Value, Map<String, Value>) {
    let mut rows = Vec::new();
    collect_usage_rows(json, &mut rows);
    if rows.is_empty() && (json.is_object() || json.is_array()) {
        let p = fallback_usage_period(json);
        let mut by = Map::new();
        by.insert(UNATTRIBUTED_USAGE_CLIENT.into(), p.clone());
        return (p, by);
    }
    let mut period = empty_period();
    let mut by = Map::new();
    let mut state = PeriodState::default();
    let mut states: std::collections::HashMap<String, PeriodState> = Default::default();
    for row in rows {
        let client = detect_client(row);
        let key = client.clone().unwrap_or_else(|| UNATTRIBUTED_USAGE_CLIENT.into());
        let part = by.entry(key.clone()).or_insert_with(empty_period);
        add_usage_row_to_period(part, row, client.as_deref(), states.entry(key).or_default());
        add_usage_row_to_period(&mut period, row, client.as_deref(), &mut state);
    }
    (period, by)
}

// ---------------------------------------------------------------- periods

fn normalize_model_throughput(value: Option<&Value>, period: &Value) -> Option<Value> {
    let input = value?.as_object()?;
    let mut result = Map::new();
    for (model, counters) in input {
        let Some(key) = normalize_model_name(model) else { continue };
        if !counters.is_object() || !THROUGHPUT_FIELDS.iter().all(|f| has(counters, f)) {
            continue;
        }
        let duration = count(counters.get("timedDurationMs"));
        let pto = num(period, "timedOutputTokens");
        let target = result
            .entry(key)
            .or_insert_with(|| json!({ "timedTokens": 0, "timedOutputTokens": 0, "timedDurationMs": 0 }));
        add(target, "timedTokens", count(counters.get("timedTokens")));
        add(target, "timedDurationMs", duration);
        add(
            target,
            "timedOutputTokens",
            normalize_timed_output_tokens(counters.get("timedOutputTokens"), pto, duration),
        );
    }
    for (model, c) in result.iter_mut() {
        set(c, "timedTokens", num(c, "timedTokens").min(num(period, "timedTokens")));
        set(c, "timedDurationMs", num(c, "timedDurationMs").min(num(period, "timedDurationMs")));
        let model_out = period.get("modelOutputs").and_then(|m| m.get(model)).map(|v| as_number(Some(v)));
        let bound = num(period, "timedOutputTokens").min(model_out.unwrap_or_else(|| num(period, "outputTokens")));
        let v = normalize_timed_output_tokens(
            c.get("timedOutputTokens").cloned().as_ref(),
            bound,
            num(c, "timedDurationMs"),
        );
        set(c, "timedOutputTokens", v);
    }
    if !input.is_empty() && result.is_empty() {
        return None;
    }
    Some(Value::Object(result))
}

fn renamed_client_model_totals(source: Option<&Value>, round: bool) -> Vec<(String, String, f64)> {
    let mut totals: Vec<(String, String, f64)> = Vec::new();
    for (client, models) in entries(source) {
        let id = client_str(&client);
        // Cursor arrives merged into Grok (`tm_core::catalog::MERGED_CLIENTS`).
        if !matches!(id.as_deref(), Some("grok" | "antigravity")) || !models.is_object() {
            continue;
        }
        let id = id.unwrap_or_default();
        for (model, value) in entries(Some(&models)) {
            let Some(raw) = normalize_model_name(&model) else { continue };
            let canonical = tm_core::history::normalize_model_for_client(&raw, &id);
            if canonical == raw {
                continue;
            }
            let n = if round { count(Some(&value)) } else { as_number(Some(&value)).max(0.0) };
            match totals.iter_mut().find(|t| t.0 == raw) {
                Some(t) => {
                    t.1 = canonical;
                    t.2 += n;
                }
                None => totals.push((raw, canonical, n)),
            }
        }
    }
    totals
}

fn reconcile_renamed_global_models(period: &mut Value, input: &Value) {
    let renamed_unpriced = renamed_client_model_totals(input.get("clientModelUnpricedTokens"), true);
    for (raw, canonical, moved) in renamed_client_model_totals(input.get("clientModels"), true) {
        let available = count(period["models"].get(&raw));
        if moved <= 0.0 || moved > available {
            continue;
        }
        let exclusive = moved == available;
        set(&mut period["models"], &raw, available - moved);
        if num(&period["models"], &raw) == 0.0 {
            remove(&mut period["models"], &raw);
        }
        map_add(period, "models", &canonical, moved);
        if period.get("modelThroughput").and_then(|t| t.get(&raw)).is_some_and(truthy) {
            if exclusive {
                let from = remove(&mut period["modelThroughput"], &raw).unwrap_or_else(obj);
                for f in THROUGHPUT_FIELDS {
                    nested_add(period, "modelThroughput", &canonical, f, num(&from, f));
                }
            } else {
                remove(period, "modelThroughput");
            }
        }
        if exclusive {
            for key in [
                "modelCacheReads",
                "modelCacheWrites",
                "modelOutputs",
                "modelUnclassifiedTokens",
                "modelUnpricedTokens",
            ] {
                let v = period.get(key).and_then(|m| m.get(&raw)).map(|v| as_number(Some(v))).unwrap_or(0.0);
                if v == 0.0 {
                    continue;
                }
                map_add(period, key, &canonical, v);
                remove(&mut period[key], &raw);
            }
        } else {
            let unpriced = period
                .get("modelUnpricedTokens")
                .and_then(|m| m.get(&raw))
                .map(|v| as_number(Some(v)))
                .unwrap_or(0.0)
                .min(available);
            if unpriced > 0.0 {
                let mut raw_capacity = available - moved;
                for (client, prices) in entries(period.get("clientModelUnpricedTokens")) {
                    let owned = period
                        .get("clientModels")
                        .and_then(|m| m.get(&client))
                        .and_then(|m| m.get(&raw))
                        .map(|v| as_number(Some(v)))
                        .unwrap_or(0.0);
                    let client_total =
                        period.get("clientUnpricedTokens").and_then(|m| m.get(&client)).map(|v| as_number(Some(v)));
                    if owned != 0.0 && Some(unpriced_map_total(Some(&prices))) == client_total {
                        raw_capacity -= (owned - as_number(prices.get(&raw))).max(0.0);
                    }
                }
                let attributed = renamed_unpriced.iter().find(|t| t.0 == raw).map_or(0.0, |t| t.2);
                let to_canonical = unpriced.min(moved).min(attributed.max(unpriced - raw_capacity));
                let to_raw = unpriced - to_canonical;
                if to_raw != 0.0 {
                    set(&mut period["modelUnpricedTokens"], &raw, to_raw);
                } else {
                    remove(&mut period["modelUnpricedTokens"], &raw);
                }
                if to_canonical != 0.0 {
                    map_add(period, "modelUnpricedTokens", &canonical, to_canonical);
                }
            }
            for key in ["modelCacheReads", "modelCacheWrites", "modelOutputs"] {
                remove(&mut period[key], &raw);
            }
            // `modelUnclassifiedTokens[raw] = models[raw]` (undefined drops the key).
            if has(&period["models"], &raw) {
                let raw_left = num(&period["models"], &raw);
                set(&mut period["modelUnclassifiedTokens"], &raw, raw_left);
            } else {
                remove(&mut period["modelUnclassifiedTokens"], &raw);
            }
            let prev = num(&period["modelUnclassifiedTokens"], &canonical);
            let cap = num(&period["models"], &canonical);
            set(&mut period["modelUnclassifiedTokens"], &canonical, cap.min(prev + moved));
            period["capabilities"]["tokenComponents"] = json!(false);
        }
    }
    for (raw, canonical, requested) in renamed_client_model_totals(input.get("clientModelCosts"), false) {
        let available = as_number(period["modelCosts"].get(&raw)).max(0.0);
        if requested <= 0.0 || requested > available + 1e-9 {
            continue;
        }
        let moved = requested.min(available);
        set(&mut period["modelCosts"], &raw, available - moved);
        if num(&period["modelCosts"], &raw) == 0.0 {
            remove(&mut period["modelCosts"], &raw);
        }
        map_add(period, "modelCosts", &canonical, moved);
    }
}

/// `normalizePeriod` options.
#[derive(Debug, Clone, Copy)]
pub struct NormalizeOptions {
    pub projects_enabled: bool,
    /// The clock live activity is judged against.
    pub now_ms: i64,
}

impl Default for NormalizeOptions {
    fn default() -> Self {
        NormalizeOptions { projects_enabled: true, now_ms: chrono::Utc::now().timestamp_millis() }
    }
}

fn component_map(period: &mut Value, input: &Value, from: &str, to: &str, raw: &str, key: &str) {
    if let Some(v) = input.get(from).and_then(|m| m.get(raw)).filter(|v| truthy(v)) {
        map_add(period, to, key, count(Some(v)));
    }
}

/// `normalizePeriod(input, options)`.
pub fn normalize_period_with(input: &Value, options: NormalizeOptions) -> Value {
    let mut p = empty_period();
    if !input.is_object() {
        p["capabilities"]["throughput"] = json!(false);
        remove(&mut p, "modelThroughput");
        return p;
    }
    let total = count(Some(coalesce(input, &["totalTokens", "total_tokens"]).unwrap_or(&json!(0))));
    set(&mut p, "totalTokens", total);
    let cap = input.get("capabilities").and_then(|c| c.get("tokenComponents"));
    let legacy_shape = [
        "cacheReadTokens",
        "cache_read_tokens",
        "cacheWriteTokens",
        "cache_write_tokens",
        "outputTokens",
        "output_tokens",
    ]
    .iter()
    .any(|k| has(input, k));
    let token_components =
        cap == Some(&Value::Bool(true)) || (cap != Some(&Value::Bool(false)) && (total == 0.0 || legacy_shape));
    p["capabilities"]["tokenComponents"] = json!(token_components);
    set(&mut p, "costUsd", as_number(coalesce(input, &["costUsd", "cost_usd", "cost"])));
    add_unpriced_tokens(&mut p, input, total);
    merge_unpriced_maps(&mut p, input);
    let cr = count(coalesce(input, &["cacheReadTokens", "cache_read_tokens"]));
    let cw = count(coalesce(input, &["cacheWriteTokens", "cache_write_tokens"]));
    let out = count(coalesce(input, &["outputTokens", "output_tokens"]));
    set(&mut p, "cacheReadTokens", cr);
    set(&mut p, "cacheWriteTokens", cw);
    set(&mut p, "outputTokens", out);
    let known = total.min(cr + cw + out);
    let unclassified_src = coalesce(input, &["unclassifiedTokens", "unclassified_tokens"])
        .cloned()
        .unwrap_or_else(|| json!(if token_components { 0.0 } else { total - known }));
    set(&mut p, "unclassifiedTokens", (total - known).min(count(Some(&unclassified_src))));
    let tcap = input.get("capabilities").and_then(|c| c.get("throughput"));
    let shape = [
        ["timedTokens", "timed_tokens"],
        ["timedOutputTokens", "timed_output_tokens"],
        ["timedDurationMs", "timed_duration_ms"],
    ]
    .iter()
    .all(|keys| keys.iter().any(|k| has(input, k)));
    p["capabilities"]["throughput"] =
        json!(tcap == Some(&Value::Bool(true)) || (tcap != Some(&Value::Bool(false)) && shape));
    set(&mut p, "timedTokens", count(coalesce(input, &["timedTokens", "timed_tokens"])));
    set(&mut p, "timedOutputTokens", out.min(count(coalesce(input, &["timedOutputTokens", "timed_output_tokens"]))));
    set(&mut p, "timedDurationMs", count(coalesce(input, &["timedDurationMs", "timed_duration_ms"])));
    let explicit_client_unclassified = has(input, "clientUnclassifiedTokens");
    for (client, value) in entries(input.get("clients")) {
        let Some(key) = client_str(&client) else { continue };
        map_add(&mut p, "clients", &key, count(Some(&value)));
        component_map(&mut p, input, "clientCacheReads", "clientCacheReads", &client, &key);
        component_map(&mut p, input, "clientCacheWrites", "clientCacheWrites", &client, &key);
        component_map(&mut p, input, "clientOutputs", "clientOutputs", &client, &key);
        let tokens = num(&p["clients"], &key);
        let known = tokens.min(
            num(&p["clientCacheReads"], &key) + num(&p["clientCacheWrites"], &key) + num(&p["clientOutputs"], &key),
        );
        let src = if explicit_client_unclassified {
            input.get("clientUnclassifiedTokens").and_then(|m| m.get(&client)).cloned()
        } else {
            Some(json!(if token_components { 0.0 } else { tokens - known }))
        };
        let u = (tokens - known).min(count(src.as_ref()));
        if u > 0.0 {
            set(&mut p["clientUnclassifiedTokens"], &key, u);
        }
    }
    for (client, value) in entries(input.get("clientCosts")) {
        if let Some(key) = client_str(&client) {
            map_add(&mut p, "clientCosts", &key, as_number(Some(&value)));
        }
    }
    let explicit_model_unclassified = has(input, "modelUnclassifiedTokens");
    for (model, value) in entries(input.get("models")) {
        let Some(key) = normalize_model_name(&model) else { continue };
        map_add(&mut p, "models", &key, count(Some(&value)));
        component_map(&mut p, input, "modelCacheReads", "modelCacheReads", &model, &key);
        component_map(&mut p, input, "modelCacheWrites", "modelCacheWrites", &model, &key);
        component_map(&mut p, input, "modelOutputs", "modelOutputs", &model, &key);
        let tokens = num(&p["models"], &key);
        let known = tokens
            .min(num(&p["modelCacheReads"], &key) + num(&p["modelCacheWrites"], &key) + num(&p["modelOutputs"], &key));
        let src = if explicit_model_unclassified {
            input.get("modelUnclassifiedTokens").and_then(|m| m.get(&model)).cloned()
        } else {
            Some(json!(if token_components { 0.0 } else { tokens - known }))
        };
        let u = (tokens - known).min(count(src.as_ref()));
        if u > 0.0 {
            set(&mut p["modelUnclassifiedTokens"], &key, u);
        }
    }
    match normalize_model_throughput(input.get("modelThroughput"), &p) {
        Some(t) => p["modelThroughput"] = t,
        None => {
            remove(&mut p, "modelThroughput");
        }
    }
    for (model, value) in entries(input.get("modelCosts")) {
        if let Some(key) = normalize_model_name(&model) {
            map_add(&mut p, "modelCosts", &key, as_number(Some(&value)));
        }
    }
    for (field, cost) in [("clientModels", false), ("clientModelCosts", true)] {
        for (client, models) in entries(input.get(field)) {
            let Some(ck) = client_str(&client) else { continue };
            if !models.is_object() {
                continue;
            }
            for (model, value) in entries(Some(&models)) {
                let Some(mk) = normalize_model_name_for_client(&model, &ck) else { continue };
                let v = if cost { as_number(Some(&value)) } else { count(Some(&value)) };
                nested_add(&mut p, field, &ck, &mk, v);
            }
        }
    }
    reconcile_renamed_global_models(&mut p, input);
    let mut state = PeriodState::default();
    for (key, value) in entries(input.get("sessions")) {
        let with = session_with_activity(input, &key, &value, options.now_ms);
        let Some(mut session) = normalize_session(&with, &key) else { continue };
        if !options.projects_enabled {
            session["projectId"] = json!("");
            session["projectLabel"] = json!("");
        }
        add_session(&mut p, &session, options.now_ms, &mut state);
    }
    p["projects"] = if !options.projects_enabled {
        obj()
    } else if has(input, "projects") {
        normalize_projects(input.get("projects"))
    } else {
        project_rollup_from_sessions(p.get("sessions"))
    };
    let any = |f: &str| p.get(f).and_then(Value::as_object).is_some_and(|m| !m.is_empty());
    if num(&p, "unclassifiedTokens") > 0.0 || any("clientUnclassifiedTokens") || any("modelUnclassifiedTokens") {
        p["capabilities"]["tokenComponents"] = json!(false);
    }
    p
}

/// `normalizePeriod(input)` with projects enabled and the wall clock.
pub fn normalize_period(input: &Value) -> Value {
    normalize_period_with(input, NormalizeOptions::default())
}

fn sum_map(target: &mut Value, field: &str, source: &Value) {
    for (k, v) in entries(source.get(field)) {
        map_add(target, field, &k, as_number(Some(&v)));
    }
}

/// `addPeriodInto(target, source)`: both normalized.
pub fn add_period_into(target: &mut Value, source: &Value, now_ms: i64, state: &mut PeriodState) {
    let src_caps = source.get("capabilities");
    for cap in ["tokenComponents", "throughput"] {
        let both =
            target["capabilities"][cap] == json!(true) && src_caps.and_then(|c| c.get(cap)) == Some(&Value::Bool(true));
        target["capabilities"][cap] = json!(both);
    }
    let total = num(source, "totalTokens");
    add(target, "totalTokens", total);
    add(target, "costUsd", num(source, "costUsd"));
    add_unpriced_tokens(target, source, total);
    merge_unpriced_maps(target, source);
    for f in [
        "cacheReadTokens",
        "cacheWriteTokens",
        "outputTokens",
        "unclassifiedTokens",
        "timedTokens",
        "timedOutputTokens",
        "timedDurationMs",
    ] {
        add(target, f, num(source, f));
    }
    if !source.get("modelThroughput").is_some_and(truthy) {
        remove(target, "modelThroughput");
    }
    if target.get("modelThroughput").is_some_and(Value::is_object) {
        for (model, counters) in entries(source.get("modelThroughput")) {
            for f in THROUGHPUT_FIELDS {
                nested_add(target, "modelThroughput", &model, f, num(&counters, f));
            }
        }
    }
    for (client, tokens) in entries(source.get("clients")) {
        map_add(target, "clients", &client, as_number(Some(&tokens)));
        for f in ["clientCacheReads", "clientCacheWrites", "clientOutputs", "clientUnclassifiedTokens"] {
            let v = source.get(f).and_then(|m| m.get(&client)).map(|v| as_number(Some(v))).unwrap_or(0.0);
            if v != 0.0 {
                map_add(target, f, &client, v);
            }
        }
    }
    sum_map(target, "clientCosts", source);
    for (model, tokens) in entries(source.get("models")) {
        map_add(target, "models", &model, as_number(Some(&tokens)));
        for f in ["modelCacheReads", "modelCacheWrites", "modelOutputs", "modelUnclassifiedTokens"] {
            let v = source.get(f).and_then(|m| m.get(&model)).map(|v| as_number(Some(v))).unwrap_or(0.0);
            if v != 0.0 {
                map_add(target, f, &model, v);
            }
        }
    }
    sum_map(target, "modelCosts", source);
    for field in ["clientModels", "clientModelCosts"] {
        for (client, models) in entries(source.get(field)) {
            if !has(&target[field], &client) {
                target[field][&client] = obj();
            }
            for (model, v) in entries(Some(&models)) {
                nested_add(target, field, &client, &model, as_number(Some(&v)));
            }
        }
    }
    for (key, project) in entries(source.get("projects")) {
        add_project_into(&mut target["projects"], &key, &project);
    }
    for (_, session) in entries(source.get("sessions")) {
        add_session(target, &session, now_ms, state);
    }
}

/// `mergePeriods(...periods)`: a fresh sum of the normalized inputs.
pub fn merge_periods<'a>(periods: impl IntoIterator<Item = &'a Value>) -> Value {
    let now = chrono::Utc::now().timestamp_millis();
    let mut target = empty_period();
    let mut state = PeriodState::default();
    for p in periods.into_iter().filter(|p| p.is_object()) {
        add_period_into(&mut target, &normalize_period(p), now, &mut state);
    }
    target
}

/// The fixed-point form `aggregateDevices` publishes (rounded totals, six
/// decimal costs).
pub fn round_period_costs(period: &mut Value) {
    let r6 = |v: f64| crate::record::round6(v);
    let total = js_round(num(period, "totalTokens"));
    set(period, "totalTokens", total);
    let cost = r6(num(period, "costUsd"));
    set(period, "costUsd", cost);
    for field in ["clientCosts", "modelCosts"] {
        if let Some(m) = period.get_mut(field).and_then(Value::as_object_mut) {
            for v in m.values_mut() {
                *v = js_number(r6(as_number(Some(v))));
            }
        }
    }
    if let Some(m) = period.get_mut("clientModelCosts").and_then(Value::as_object_mut) {
        for models in m.values_mut().filter_map(Value::as_object_mut) {
            for v in models.values_mut() {
                *v = js_number(r6(as_number(Some(v))));
            }
        }
    }
    for field in ["projects", "sessions"] {
        if let Some(m) = period.get_mut(field).and_then(Value::as_object_mut) {
            for row in m.values_mut() {
                let c = r6(num(row, "costUsd"));
                set(row, "costUsd", c);
                if field == "sessions"
                    && let Some(mc) = row.get_mut("modelCosts").and_then(Value::as_object_mut)
                {
                    for v in mc.values_mut() {
                        *v = js_number(r6(as_number(Some(v))));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
