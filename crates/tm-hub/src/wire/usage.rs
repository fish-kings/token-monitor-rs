//! Device-record normalization, merge and aggregation — the server path of
//! upstream `src/shared/usage.js` (`normalizePeriod`, `normalizeSession`,
//! `mergeSession`, `normalizeDeviceRecord`, `mergeDeviceRecord`,
//! `mergeSyncDeviceRecord`, `addPeriodInto`, `aggregateDevices`,
//! `stripSessionTextFromDeviceRecord`, `restoreDeviceHistory`).
//!
//! Records are JSON on the wire; periods and sessions are typed here so the
//! arithmetic reads like upstream's. Everything else on a device record stays
//! JSON (`DeviceRecord::meta`) in upstream's key order.

use indexmap::IndexMap;
use serde_json::{Map, Value, json};

use super::history::{coerce_history, history_with_availability};
use super::json::{
    Obj, as_number, count, has_own, is_js_object, iso_from_ms, js_string, normalize_iso, now_iso, num, obj,
    parse_ms_text, round, timestamp_ms, truthy, utc_day_key, utc_month_key,
};
use super::limits::{aggregate_limits, merge_device_limits, normalize_limits_summary};

pub const PERIODS: [&str; 3] = ["today", "month", "allTime"];
pub const DEFAULT_STALE_AFTER_MS: i64 = 10 * 60 * 1000;
const SYNC_UPLOAD_INTERVAL_OPTIONS: [f64; 4] = [0.0, 600_000.0, 1_200_000.0, 1_800_000.0];
const SESSION_TITLE_MAX_LENGTH: usize = 160;
const SESSION_TEXT_KEYS: [&str; 11] = [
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
const MESSAGE_COUNT_KEYS: [&str; 5] = ["messageCount", "message_count", "messages", "totalMessages", "total_messages"];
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
const STARTED_AT_KEYS: [&str; 4] = ["startedAt", "started_at", "createdAt", "created_at"];
const LAST_USED_AT_KEYS: [&str; 7] =
    ["lastUsedAt", "last_used_at", "updatedAt", "updated_at", "lastActivityAt", "last_activity_at", "timestamp"];
const SESSION_ACTIVITY_CLIENTS: [&str; 3] = ["claude", "codex", "antigravity"];
const REASONIX_CLIENT: &str = "reasonix";
const DEVICE_KINDS: [&str; 8] = ["computer", "server", "cloud", "linux", "desktop", "laptop", "mini", "workstation"];

pub type NumMap = IndexMap<String, f64>;
pub type NestedMap = IndexMap<String, NumMap>;

// ---------------------------------------------------------------------------
// Small helpers
// ---------------------------------------------------------------------------

fn first_number(o: &Obj, keys: &[&str]) -> f64 {
    for key in keys {
        if let Some(v) = o.get(*key) {
            let n = as_number(Some(v));
            if n != 0.0 {
                return n;
            }
        }
    }
    0.0
}

fn first_string(o: &Obj, keys: &[&str]) -> String {
    for key in keys {
        if let Some(v) = o.get(*key) {
            let s = js_string(Some(v)).trim().to_string();
            if !s.is_empty() {
                return s;
            }
        }
    }
    String::new()
}

/// `a ?? b ?? c`
fn coalesce<'a>(o: &'a Obj, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k).filter(|v| !v.is_null()))
}

/// `a || b || c`
fn first_truthy<'a>(o: &'a Obj, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| o.get(*k).filter(|v| truthy(Some(v))))
}

pub fn normalize_client_name(value: &str) -> Option<String> {
    tm_core::usage::normalize_client_name(value)
}

fn client_of(value: Option<&Value>) -> Option<String> {
    normalize_client_name(&js_string(value))
}

pub fn normalize_model_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    (!raw.is_empty()).then_some(raw)
}

pub fn normalize_model_for_client(value: &str, client: &str) -> Option<String> {
    let normalized = normalize_model_name(&tm_core::history::normalize_model_for_client(value, client))?;
    if normalize_client_name(client).as_deref() != Some(REASONIX_CLIENT) {
        return Some(normalized);
    }
    for prefix in ["deepseek/", "deepseek-flash/"] {
        if let Some(rest) = normalized.strip_prefix(prefix).filter(|r| !r.is_empty()) {
            return Some(rest.to_string());
        }
    }
    Some(normalized)
}

fn normalize_provider_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    let mut out = String::new();
    let mut in_run = false;
    for c in raw.chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
            out.push(c);
            in_run = false;
        } else if !in_run {
            out.push('-');
            in_run = true;
        }
    }
    (!out.is_empty()).then_some(out)
}

fn normalize_session_id(value: &str) -> Option<String> {
    let raw = value.trim();
    (!raw.is_empty()).then(|| raw.to_string())
}

pub fn normalize_session_title(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed.chars().take(SESSION_TITLE_MAX_LENGTH).collect()
}

fn normalize_session_kind(value: &str) -> String {
    if value.trim() == "background-review" { "background-review".into() } else { String::new() }
}

fn normalize_reasoning_effort(value: Option<&Value>) -> Option<String> {
    let effort = value?.as_str()?.trim();
    let valid = !effort.is_empty()
        && effort.len() <= 32
        && effort.starts_with(|c: char| c.is_ascii_alphabetic())
        && effort.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        && !effort.eq_ignore_ascii_case("unknown");
    valid.then(|| effort.to_string())
}

fn is_reasoning_effort_client(client: &str) -> bool {
    client == "codex" || client == "claude"
}

fn is_activity_client(client: &str) -> bool {
    SESSION_ACTIVITY_CLIENTS.contains(&client)
}

#[derive(Clone, Debug, PartialEq)]
pub struct LiveActivity {
    pub state: String,
    pub observed_at: String,
}

fn normalize_live_activity(value: Option<&Value>) -> Option<LiveActivity> {
    let o = obj(value)?;
    let state = o.get("state")?.as_str()?;
    if !["running", "waiting", "idle", "unknown"].contains(&state) {
        return None;
    }
    let at = timestamp_ms(o.get("observedAt"));
    (at != 0).then(|| LiveActivity { state: state.into(), observed_at: iso_from_ms(at) })
}

fn can_replace_live_activity(previous: Option<&LiveActivity>, next: &LiveActivity, now: i64) -> bool {
    let incoming = parse_ms_text(&next.observed_at).unwrap_or(0);
    let prior = previous.and_then(|p| parse_ms_text(&p.observed_at)).unwrap_or(0);
    incoming > 0 && incoming <= now && (prior > now || incoming >= prior)
}

fn add_to(map: &mut NumMap, key: &str, value: f64) {
    *map.entry(key.to_string()).or_insert(0.0) += value;
}

fn get(map: &NumMap, key: &str) -> f64 {
    map.get(key).copied().unwrap_or(0.0)
}

fn num_map_value(map: &NumMap) -> Value {
    Value::Object(map.iter().map(|(k, v)| (k.clone(), num(*v))).collect())
}

fn nested_value(map: &NestedMap) -> Value {
    Value::Object(map.iter().map(|(k, v)| (k.clone(), num_map_value(v))).collect())
}

fn unpriced_count(source: Option<&Value>, maximum: f64) -> f64 {
    maximum.min(count(source))
}

fn map_total(map: Option<&NumMap>) -> f64 {
    map.map(|m| m.values().map(|v| round(*v).max(0.0)).sum()).unwrap_or(0.0)
}

// ---------------------------------------------------------------------------
// Sessions
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct ModelComponents {
    pub total_tokens: f64,
    pub input_tokens: f64,
    pub cache_read_tokens: f64,
    pub cache_write_tokens: f64,
    pub output_tokens: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Session {
    pub client: String,
    pub session_id: String,
    pub total_tokens: f64,
    pub cost_usd: f64,
    pub unpriced_tokens: Option<f64>,
    pub message_count: f64,
    pub input_tokens: f64,
    pub output_tokens: f64,
    pub cache_read_tokens: f64,
    pub cache_write_tokens: f64,
    pub reasoning_tokens: f64,
    pub timed_output_tokens: f64,
    pub timed_duration_ms: f64,
    pub started_at: String,
    pub last_used_at: String,
    pub context_tokens: f64,
    pub context_window: f64,
    pub turn_ended: Option<bool>,
    pub project_id: String,
    pub project_label: String,
    pub title: String,
    pub session_kind: String,
    pub models: NumMap,
    pub model_costs: NumMap,
    pub providers: NumMap,
    pub model_token_components: Option<IndexMap<String, ModelComponents>>,
    /// `Some(None)` is an explicit `null`.
    pub latest_model: Option<Option<String>>,
    pub prompt_cache: Option<Option<(String, i64)>>,
    pub reasoning_effort: Option<Option<String>>,
    pub waiting_for_input: Option<bool>,
    pub live_activity: Option<LiveActivity>,
    pub native_session_id: Option<String>,
    pub t3_thread_id: Option<String>,
    pub parent_session_id: Option<String>,
    pub parent_client: Option<String>,
    pub t3_parent_link: bool,
    pub dots_local: bool,
    pub archived: bool,
    // Upstream keeps these in WeakSets beside the record.
    conflicting_native: bool,
    conflicting_t3: bool,
    live_source: bool,
}

fn empty_session(client: &str, id: &str) -> Session {
    Session { client: client.into(), session_id: id.into(), ..Default::default() }
}

fn normalize_prompt_cache(value: Option<&Value>) -> Option<(String, i64)> {
    let o = obj(value)?;
    let observed = normalize_iso(o.get("observedAt"));
    let ttl = o.get("ttlSeconds").and_then(Value::as_i64)?;
    (!observed.is_empty() && [300, 1800, 3600].contains(&ttl)).then_some((observed, ttl))
}

fn normalize_timed_output(value: Option<&Value>, output: f64, duration: f64) -> f64 {
    if duration > 0.0 { output.min(count(value)) } else { 0.0 }
}

fn valid_native_id(source: &Obj, client: &str) -> Option<String> {
    if client != "codex" {
        return None;
    }
    let id = source.get("nativeSessionId")?.as_str()?;
    let parts: Vec<&str> = id.split('-').collect();
    let lens = [8, 4, 4, 4, 12];
    let ok = parts.len() == 5
        && parts.iter().zip(lens).all(|(p, l)| p.len() == l && p.chars().all(|c| c.is_ascii_hexdigit()));
    ok.then(|| id.to_lowercase())
}

fn valid_t3_id(source: &Obj) -> Option<String> {
    let id = source.get("t3ThreadId")?.as_str()?;
    let ok = !id.is_empty()
        && id.len() <= 1024
        && id.starts_with(|c: char| c.is_ascii_alphanumeric())
        && id.chars().all(|c| c.is_ascii_alphanumeric() || ":%_.-".contains(c));
    ok.then(|| id.to_string())
}

impl Session {
    fn apply_native_id(&mut self, source: &Obj, client: &str) {
        let Some(id) = valid_native_id(source, client) else { return };
        if self.conflicting_native {
            return;
        }
        match &self.native_session_id {
            Some(existing) if *existing != id => {
                self.native_session_id = None;
                self.conflicting_native = true;
            }
            _ => self.native_session_id = Some(id),
        }
    }

    fn apply_t3_id(&mut self, source: &Obj) {
        let Some(id) = valid_t3_id(source) else { return };
        if self.conflicting_t3 {
            return;
        }
        match &self.t3_thread_id {
            Some(existing) if *existing != id => {
                self.t3_thread_id = None;
                self.conflicting_t3 = true;
            }
            _ => self.t3_thread_id = Some(id),
        }
    }

    fn apply_parent_link(&mut self, source: &Obj) {
        let parent_client =
            client_of(coalesce(source, &["parentClient", "parent_client"])).unwrap_or_else(|| self.client.clone());
        let raw = js_string(coalesce(source, &["parentSessionId", "parent_session_id"]));
        let Some(parent) = normalize_session_id(&raw) else { return };
        if parent == self.session_id && parent_client == self.client {
            return;
        }
        self.parent_session_id = Some(parent);
        self.t3_parent_link = source.get("t3ParentLink") == Some(&Value::Bool(true));
        self.parent_client = (parent_client != self.client).then_some(parent_client);
    }

    /// `mergeSession`
    fn merge(&mut self, source: &Session, now: i64) {
        if let Some(components) = &source.model_token_components {
            let target = self.model_token_components.get_or_insert_with(IndexMap::new);
            for (model, row) in components {
                let next = target.entry(model.clone()).or_default();
                next.total_tokens += row.total_tokens;
                next.input_tokens += row.input_tokens;
                next.cache_read_tokens += row.cache_read_tokens;
                next.cache_write_tokens += row.cache_write_tokens;
                next.output_tokens += row.output_tokens;
            }
        }
        let source_tokens = round(source.total_tokens).max(0.0);
        self.total_tokens += source_tokens;
        self.cost_usd += source.cost_usd;
        let unpriced = source_tokens.min(round(source.unpriced_tokens.unwrap_or(0.0)).max(0.0));
        if unpriced > 0.0 {
            *self.unpriced_tokens.get_or_insert(0.0) += unpriced;
        }
        self.message_count += source.message_count.max(0.0);
        self.input_tokens += source.input_tokens.max(0.0);
        self.output_tokens += source.output_tokens.max(0.0);
        self.cache_read_tokens += source.cache_read_tokens.max(0.0);
        self.cache_write_tokens += source.cache_write_tokens.max(0.0);
        self.reasoning_tokens += source.reasoning_tokens.max(0.0);
        self.timed_output_tokens += source.timed_output_tokens.max(0.0);
        self.timed_duration_ms += source.timed_duration_ms.max(0.0);
        let source_started = parse_ms_text(&source.started_at).unwrap_or(0);
        let target_started = parse_ms_text(&self.started_at).unwrap_or(0);
        if source_started != 0 && (target_started == 0 || source_started < target_started) {
            self.started_at = iso_from_ms(source_started);
        }
        let source_last = parse_ms_text(&source.last_used_at).unwrap_or(0);
        let target_last = parse_ms_text(&self.last_used_at).unwrap_or(0);
        if source_last != 0 && source_last > target_last {
            self.last_used_at = iso_from_ms(source_last);
        }
        if source.prompt_cache.is_some() && source_last >= target_last {
            self.prompt_cache = source.prompt_cache.clone();
        }
        if is_reasoning_effort_client(&source.client) && source_last >= target_last {
            if source_last > target_last || self.reasoning_effort.is_none() {
                if source.reasoning_effort.is_some() || self.reasoning_effort.is_some() {
                    self.reasoning_effort = Some(source.reasoning_effort.clone().flatten());
                }
            } else if let Some(effort) = &source.reasoning_effort
                && self.reasoning_effort.as_ref() != Some(effort)
            {
                self.reasoning_effort = Some(None);
            }
        }
        if source_last >= target_last {
            if source_last > target_last || self.latest_model.is_none() {
                if source.latest_model.is_some() || self.latest_model.is_some() {
                    self.latest_model = Some(source.latest_model.clone().flatten());
                }
            } else if let Some(model) = &source.latest_model
                && self.latest_model.as_ref() != Some(model)
            {
                self.latest_model = Some(None);
            }
        }
        if self.project_id.is_empty() && !source.project_id.is_empty() {
            self.project_id = source.project_id.clone();
            self.project_label = source.project_label.clone();
        } else if self.project_id == source.project_id
            && self.project_label.is_empty()
            && !source.project_label.is_empty()
        {
            self.project_label = source.project_label.clone();
        }
        let source_window = round(source.context_window).max(0.0);
        if source_window > 0.0 && (round(self.context_window).max(0.0) <= 0.0 || source_last >= target_last) {
            self.context_window = source_window;
            self.context_tokens = round(source.context_tokens).max(0.0);
        }
        if let Some(ended) = source.turn_ended {
            if source_last > target_last {
                self.turn_ended = Some(ended);
            } else if ended && source_last == target_last {
                self.turn_ended = Some(true);
            }
        }
        if source.client == "codex"
            && let Some(waiting) = source.waiting_for_input
            && (source_last > target_last
                || (source_last == target_last && (self.waiting_for_input != Some(false) || !waiting)))
        {
            self.waiting_for_input = Some(waiting);
        }
        if is_activity_client(&source.client)
            && let Some(reading) = &source.live_activity
            && can_replace_live_activity(self.live_activity.as_ref(), reading, now)
        {
            self.live_activity = Some(reading.clone());
        }
        if self.title.is_empty() && !source.title.is_empty() {
            self.title = normalize_session_title(&source.title);
        }
        if self.session_kind.is_empty() && !source.session_kind.is_empty() {
            self.session_kind = normalize_session_kind(&source.session_kind);
        }
        if let Some(id) = &source.native_session_id {
            let mut o = Map::new();
            o.insert("nativeSessionId".into(), json!(id));
            self.apply_native_id(&o, &source.client);
        }
        if let Some(id) = &source.t3_thread_id {
            let mut o = Map::new();
            o.insert("t3ThreadId".into(), json!(id));
            self.apply_t3_id(&o);
        }
        if self.parent_session_id.is_none() && source.parent_session_id.is_some() {
            let mut o = Map::new();
            o.insert("parentSessionId".into(), json!(source.parent_session_id));
            if let Some(pc) = &source.parent_client {
                o.insert("parentClient".into(), json!(pc));
            }
            if source.t3_parent_link {
                o.insert("t3ParentLink".into(), json!(true));
            }
            self.apply_parent_link(&o);
        }
        if source.dots_local {
            self.dots_local = true;
        }
        for (model, tokens) in &source.models {
            if let Some(key) = normalize_model_for_client(model, &self.client) {
                add_to(&mut self.models, &key, tokens.max(0.0));
            }
        }
        for (model, cost) in &source.model_costs {
            if let Some(key) = normalize_model_for_client(model, &self.client) {
                add_to(&mut self.model_costs, &key, *cost);
            }
        }
        for (provider, tokens) in &source.providers {
            if let Some(key) = normalize_provider_name(provider) {
                add_to(&mut self.providers, &key, tokens.max(0.0));
            }
        }
        if !source.archived {
            self.live_source = true;
            self.archived = false;
        } else if !self.live_source {
            self.archived = true;
        }
    }

    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("client".into(), json!(self.client));
        o.insert("sessionId".into(), json!(self.session_id));
        o.insert("totalTokens".into(), num(self.total_tokens));
        o.insert("costUsd".into(), num(self.cost_usd));
        if let Some(u) = self.unpriced_tokens {
            o.insert("unpricedTokens".into(), num(u));
        }
        for (key, value) in [
            ("messageCount", self.message_count),
            ("inputTokens", self.input_tokens),
            ("outputTokens", self.output_tokens),
            ("cacheReadTokens", self.cache_read_tokens),
            ("cacheWriteTokens", self.cache_write_tokens),
            ("reasoningTokens", self.reasoning_tokens),
            ("timedOutputTokens", self.timed_output_tokens),
            ("timedDurationMs", self.timed_duration_ms),
        ] {
            o.insert(key.into(), num(value));
        }
        o.insert("startedAt".into(), json!(self.started_at));
        o.insert("lastUsedAt".into(), json!(self.last_used_at));
        if let Some(model) = &self.latest_model {
            o.insert("latestModel".into(), json!(model));
        }
        if let Some(cache) = &self.prompt_cache {
            o.insert(
                "promptCache".into(),
                cache.as_ref().map_or(Value::Null, |(at, ttl)| json!({"observedAt": at, "ttlSeconds": ttl})),
            );
        }
        if let Some(effort) = &self.reasoning_effort {
            o.insert("reasoningEffort".into(), json!(effort));
        }
        o.insert("contextTokens".into(), num(self.context_tokens));
        o.insert("contextWindow".into(), num(self.context_window));
        if let Some(ended) = self.turn_ended {
            o.insert("turnEnded".into(), json!(ended));
        }
        if let Some(waiting) = self.waiting_for_input {
            o.insert("waitingForInput".into(), json!(waiting));
        }
        if let Some(activity) = &self.live_activity {
            o.insert("liveActivity".into(), json!({"state": activity.state, "observedAt": activity.observed_at}));
        }
        o.insert("projectId".into(), json!(self.project_id));
        o.insert("projectLabel".into(), json!(self.project_label));
        o.insert("title".into(), json!(self.title));
        o.insert("sessionKind".into(), json!(self.session_kind));
        if let Some(id) = &self.native_session_id {
            o.insert("nativeSessionId".into(), json!(id));
        }
        if let Some(id) = &self.t3_thread_id {
            o.insert("t3ThreadId".into(), json!(id));
        }
        if let Some(parent) = &self.parent_session_id {
            o.insert("parentSessionId".into(), json!(parent));
            if self.t3_parent_link {
                o.insert("t3ParentLink".into(), json!(true));
            }
            if let Some(pc) = &self.parent_client {
                o.insert("parentClient".into(), json!(pc));
            }
        }
        if self.dots_local {
            o.insert("usageSource".into(), json!("codex-dots-local"));
            o.insert("usageCoverage".into(), json!("observed-only"));
        }
        o.insert("models".into(), num_map_value(&self.models));
        o.insert("modelCosts".into(), num_map_value(&self.model_costs));
        o.insert("providers".into(), num_map_value(&self.providers));
        if let Some(components) = &self.model_token_components {
            let map: Map<String, Value> = components
                .iter()
                .map(|(model, row)| {
                    (
                        model.clone(),
                        json!({
                            "totalTokens": num(row.total_tokens), "inputTokens": num(row.input_tokens),
                            "cacheReadTokens": num(row.cache_read_tokens), "cacheWriteTokens": num(row.cache_write_tokens),
                            "outputTokens": num(row.output_tokens)
                        }),
                    )
                })
                .collect();
            o.insert("modelTokenComponents".into(), Value::Object(map));
        }
        if self.archived {
            o.insert("archived".into(), json!(true));
        }
        Value::Object(o)
    }
}

fn normalize_model_components(
    input: Option<&Value>,
    session: &Session,
    client: &str,
) -> Option<IndexMap<String, ModelComponents>> {
    let input = obj(input)?;
    let mut result: IndexMap<String, ModelComponents> = IndexMap::new();
    for (raw_model, row) in input {
        let model = normalize_model_for_client(raw_model, client)?;
        let row = row.as_object()?;
        let mut values = [0i64; 5];
        for (i, key) in
            ["totalTokens", "inputTokens", "cacheReadTokens", "cacheWriteTokens", "outputTokens"].iter().enumerate()
        {
            let v = super::json::safe_integer(row.get(*key)).filter(|v| *v >= 0)?;
            values[i] = v;
        }
        if values[1] + values[2] + values[3] + values[4] > values[0] {
            return None;
        }
        let target = result.entry(model).or_default();
        target.total_tokens += values[0] as f64;
        target.input_tokens += values[1] as f64;
        target.cache_read_tokens += values[2] as f64;
        target.cache_write_tokens += values[3] as f64;
        target.output_tokens += values[4] as f64;
    }
    for (model, row) in &result {
        if row.total_tokens > get(&session.models, model) {
            return None;
        }
    }
    let sum = |f: fn(&ModelComponents) -> f64| result.values().map(f).sum::<f64>();
    if sum(|r| r.total_tokens) > session.total_tokens
        || sum(|r| r.input_tokens) > session.input_tokens
        || sum(|r| r.cache_read_tokens) > session.cache_read_tokens
        || sum(|r| r.cache_write_tokens) > session.cache_write_tokens
        || sum(|r| r.output_tokens) > session.output_tokens
    {
        return None;
    }
    (!result.is_empty()).then_some(result)
}

/// `normalizeSession`
pub fn normalize_session(input: &Value, fallback_key: &str) -> Option<Session> {
    let input = input.as_object()?;
    let client = client_of(first_truthy(input, &["client", "source", "platform", "agent", "tool"]))?;
    let id_value = first_truthy(
        input,
        &["sessionId", "session_id", "session", "conversationId", "conversation_id", "threadId", "thread_id"],
    );
    let id = normalize_session_id(&id_value.map(|v| js_string(Some(v))).unwrap_or_else(|| fallback_key.to_string()))?;
    if client == REASONIX_CLIENT {
        return None;
    }
    let mut s = empty_session(&client, &id);
    s.input_tokens = round(first_number(input, &INPUT_TOKEN_KEYS)).max(0.0);
    s.output_tokens = round(first_number(input, &OUTPUT_TOKEN_KEYS)).max(0.0);
    s.cache_read_tokens = round(first_number(input, &CACHE_READ_TOKEN_KEYS)).max(0.0);
    s.cache_write_tokens = round(first_number(input, &CACHE_WRITE_TOKEN_KEYS)).max(0.0);
    s.reasoning_tokens = round(first_number(input, &REASONING_TOKEN_KEYS)).max(0.0);
    let component_total = s.input_tokens + s.output_tokens + s.cache_read_tokens + s.cache_write_tokens;
    s.total_tokens = match coalesce(input, &["totalTokens", "total_tokens", "tokens"]) {
        Some(v) => count(Some(v)),
        None => round(component_total).max(0.0),
    };
    s.cost_usd = as_number(coalesce(input, &["costUsd", "cost_usd", "cost"]));
    let unpriced = unpriced_count(input.get("unpricedTokens"), s.total_tokens);
    if unpriced > 0.0 {
        s.unpriced_tokens = Some(unpriced);
    }
    s.message_count = round(first_number(input, &MESSAGE_COUNT_KEYS)).max(0.0);
    s.timed_duration_ms = count(coalesce(input, &["timedDurationMs", "timed_duration_ms"]));
    s.timed_output_tokens = normalize_timed_output(
        coalesce(input, &["timedOutputTokens", "timed_output_tokens"]),
        s.output_tokens,
        s.timed_duration_ms,
    );
    s.started_at = normalize_iso(Some(&json!(first_string(input, &STARTED_AT_KEYS))));
    s.last_used_at = normalize_iso(Some(&json!(first_string(input, &LAST_USED_AT_KEYS))));
    if let Some(model) = input.get("latestModel") {
        s.latest_model =
            Some(model.as_str().filter(|m| m.len() <= 256).and_then(|m| normalize_model_for_client(m, &client)));
    }
    if input.contains_key("promptCache") {
        s.prompt_cache = Some(normalize_prompt_cache(input.get("promptCache")));
    }
    if is_reasoning_effort_client(&client) && input.contains_key("reasoningEffort") {
        s.reasoning_effort = Some(normalize_reasoning_effort(input.get("reasoningEffort")));
    }
    s.context_tokens = count(coalesce(input, &["contextTokens", "context_tokens"]));
    s.context_window = count(coalesce(input, &["contextWindow", "context_window"]));
    s.turn_ended = input.get("turnEnded").and_then(Value::as_bool);
    if client == "codex" {
        s.waiting_for_input = input.get("waitingForInput").and_then(Value::as_bool);
    }
    if is_activity_client(&client) {
        s.live_activity = normalize_live_activity(input.get("liveActivity"));
    }
    s.project_id = js_string(first_truthy(input, &["projectId", "project_id"])).trim().to_string();
    s.project_label = js_string(first_truthy(input, &["projectLabel", "project_label"])).trim().to_string();
    s.title = normalize_session_title(&js_string(first_truthy(input, &["title", "sessionTitle", "session_title"])));
    s.session_kind = normalize_session_kind(&js_string(first_truthy(input, &["sessionKind", "session_kind"])));
    s.apply_native_id(input, &client);
    s.apply_t3_id(input);
    s.apply_parent_link(input);
    s.dots_local = client == "codex" && input.get("usageSource").and_then(Value::as_str) == Some("codex-dots-local");
    for (model, value) in obj(input.get("models")).into_iter().flatten() {
        if let Some(key) = normalize_model_for_client(model, &client) {
            add_to(&mut s.models, &key, count(Some(value)));
        }
    }
    for (model, value) in obj(input.get("modelCosts")).into_iter().flatten() {
        if let Some(key) = normalize_model_for_client(model, &client) {
            add_to(&mut s.model_costs, &key, as_number(Some(value)));
        }
    }
    s.model_token_components = normalize_model_components(input.get("modelTokenComponents"), &s, &client);
    for (provider, value) in obj(input.get("providers")).into_iter().flatten() {
        if let Some(key) = normalize_provider_name(provider) {
            add_to(&mut s.providers, &key, count(Some(value)));
        }
    }
    s.archived = ["archived", "deleted", "sourceDeleted"].iter().any(|k| input.get(*k) == Some(&Value::Bool(true)));
    Some(s)
}

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Project {
    pub label: String,
    pub tokens: f64,
    pub cost_usd: f64,
    pub unpriced_tokens: Option<f64>,
    pub clients: NumMap,
    pub models: Option<NumMap>,
}

impl Project {
    fn new(label: &str) -> Self {
        Self { label: nfc(label.trim()), ..Default::default() }
    }

    fn add_models(&mut self, models: Option<&NumMap>, limit: f64) {
        let Some(models) = models else { return };
        let mut remaining = round(limit).max(0.0);
        let mut entries: Vec<(&String, &f64)> = models.iter().collect();
        entries.sort_by(|a, b| tm_core::projects::locale_cmp(a.0, b.0));
        for (raw, value) in entries {
            let Some(model) = normalize_model_name(raw) else { continue };
            if remaining <= 0.0 {
                continue;
            }
            let tokens = remaining.min(round(*value).max(0.0));
            if tokens <= 0.0 {
                continue;
            }
            add_to(self.models.get_or_insert_with(IndexMap::new), &model, tokens);
            remaining -= tokens;
        }
    }

    fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert("label".into(), json!(self.label));
        o.insert("tokens".into(), num(self.tokens));
        o.insert("costUsd".into(), num(self.cost_usd));
        o.insert("clients".into(), num_map_value(&self.clients));
        if let Some(u) = self.unpriced_tokens {
            o.insert("unpricedTokens".into(), num(u));
        }
        if let Some(models) = &self.models {
            o.insert("models".into(), num_map_value(models));
        }
        Value::Object(o)
    }
}

fn nfc(value: &str) -> String {
    use unicode_normalization::UnicodeNormalization;
    value.nfc().collect()
}

fn value_num_map(value: Option<&Value>) -> Option<NumMap> {
    let o = value?.as_object()?;
    Some(o.iter().map(|(k, v)| (k.clone(), as_number(Some(v)))).collect())
}

fn add_project_into(projects: &mut IndexMap<String, Project>, raw_key: &str, source: &Project) {
    let label = nfc(if source.label.trim().is_empty() { raw_key.trim() } else { source.label.trim() });
    let key = tm_core::projects::canonical_project_key(if label.is_empty() { raw_key } else { &label });
    if key.is_empty() {
        return;
    }
    let shown = if label.is_empty() { raw_key } else { &label };
    let target = projects.entry(key).or_insert_with(|| Project::new(shown));
    target.label = tm_core::projects::deterministic_project_label(&target.label, shown);
    let tokens = round(source.tokens).max(0.0);
    target.tokens += tokens;
    target.cost_usd += source.cost_usd;
    let unpriced = tokens.min(round(source.unpriced_tokens.unwrap_or(0.0)).max(0.0));
    if unpriced > 0.0 {
        *target.unpriced_tokens.get_or_insert(0.0) += unpriced;
    }
    target.add_models(source.models.as_ref(), tokens);
    for (client, tokens) in &source.clients {
        if let Some(c) = normalize_client_name(client) {
            add_to(&mut target.clients, &c, round(*tokens).max(0.0));
        }
    }
}

fn project_from_value(key: &str, value: &Value) -> Option<Project> {
    let o = value.as_object()?;
    Some(Project {
        label: js_string(o.get("label")).or_empty(key),
        tokens: as_number(coalesce(o, &["tokens", "totalTokens"])),
        cost_usd: as_number(coalesce(o, &["costUsd", "cost"])),
        unpriced_tokens: o.get("unpricedTokens").map(|v| as_number(Some(v))),
        clients: value_num_map(o.get("clients")).unwrap_or_default(),
        models: value_num_map(o.get("models").filter(|v| v.is_object())),
    })
}

trait OrEmpty {
    fn or_empty(self, fallback: &str) -> String;
}

impl OrEmpty for String {
    fn or_empty(self, fallback: &str) -> String {
        if self.trim().is_empty() { fallback.to_string() } else { self }
    }
}

fn normalize_projects(value: &Value) -> IndexMap<String, Project> {
    let mut projects = IndexMap::new();
    for (key, project) in value.as_object().into_iter().flatten() {
        if let Some(p) = project_from_value(key, project) {
            add_project_into(&mut projects, key, &p);
        }
    }
    projects
}

fn project_rollup_from_sessions<'a>(sessions: impl IntoIterator<Item = &'a Session>) -> IndexMap<String, Project> {
    let mut projects: IndexMap<String, Project> = IndexMap::new();
    for session in sessions {
        let label = nfc(session.project_label.trim());
        let key = tm_core::projects::canonical_project_key(&label);
        if key.is_empty() {
            continue;
        }
        let project = projects.entry(key).or_insert_with(|| Project::new(&label));
        project.label = tm_core::projects::deterministic_project_label(&project.label, &label);
        let tokens = round(session.total_tokens).max(0.0);
        project.tokens += tokens;
        project.cost_usd += session.cost_usd;
        let unpriced = tokens.min(round(session.unpriced_tokens.unwrap_or(0.0)).max(0.0));
        if unpriced > 0.0 {
            *project.unpriced_tokens.get_or_insert(0.0) += unpriced;
        }
        project.add_models(Some(&session.models), tokens);
        if let Some(client) = normalize_client_name(&session.client)
            && tokens > 0.0
        {
            add_to(&mut project.clients, &client, tokens);
        }
    }
    projects
}

// ---------------------------------------------------------------------------
// Periods
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default)]
pub struct Throughput {
    pub timed_tokens: f64,
    pub timed_output_tokens: f64,
    pub timed_duration_ms: f64,
}

#[derive(Clone, Debug)]
pub struct Period {
    pub token_components: bool,
    pub throughput: bool,
    pub total_tokens: f64,
    pub cost_usd: f64,
    pub unpriced_tokens: Option<f64>,
    pub cache_read_tokens: f64,
    pub cache_write_tokens: f64,
    pub output_tokens: f64,
    pub unclassified_tokens: f64,
    pub timed_tokens: f64,
    pub timed_output_tokens: f64,
    pub timed_duration_ms: f64,
    pub model_throughput: Option<IndexMap<String, Throughput>>,
    pub clients: NumMap,
    pub client_costs: NumMap,
    pub client_cache_reads: NumMap,
    pub client_cache_writes: NumMap,
    pub client_outputs: NumMap,
    pub client_unclassified: NumMap,
    pub models: NumMap,
    pub model_costs: NumMap,
    pub model_cache_reads: NumMap,
    pub model_cache_writes: NumMap,
    pub model_outputs: NumMap,
    pub model_unclassified: NumMap,
    pub client_models: NestedMap,
    pub client_model_costs: NestedMap,
    pub client_unpriced: Option<NumMap>,
    pub model_unpriced: Option<NumMap>,
    pub client_model_unpriced: Option<NestedMap>,
    pub projects: IndexMap<String, Project>,
    pub sessions: IndexMap<String, Session>,
}

impl Default for Period {
    /// `emptyPeriod()`
    fn default() -> Self {
        Self {
            token_components: true,
            throughput: true,
            total_tokens: 0.0,
            cost_usd: 0.0,
            unpriced_tokens: None,
            cache_read_tokens: 0.0,
            cache_write_tokens: 0.0,
            output_tokens: 0.0,
            unclassified_tokens: 0.0,
            timed_tokens: 0.0,
            timed_output_tokens: 0.0,
            timed_duration_ms: 0.0,
            model_throughput: Some(IndexMap::new()),
            clients: NumMap::new(),
            client_costs: NumMap::new(),
            client_cache_reads: NumMap::new(),
            client_cache_writes: NumMap::new(),
            client_outputs: NumMap::new(),
            client_unclassified: NumMap::new(),
            models: NumMap::new(),
            model_costs: NumMap::new(),
            model_cache_reads: NumMap::new(),
            model_cache_writes: NumMap::new(),
            model_outputs: NumMap::new(),
            model_unclassified: NumMap::new(),
            client_models: NestedMap::new(),
            client_model_costs: NestedMap::new(),
            client_unpriced: None,
            model_unpriced: None,
            client_model_unpriced: None,
            projects: IndexMap::new(),
            sessions: IndexMap::new(),
        }
    }
}

fn session_key(client: &str, id: &str) -> String {
    format!("{client}:{id}")
}

impl Period {
    fn add_session(&mut self, session: &Session, now: i64) {
        if session.client.is_empty() || session.session_id.is_empty() {
            return;
        }
        let key = session_key(&session.client, &session.session_id);
        self.sessions
            .entry(key)
            .or_insert_with(|| empty_session(&session.client, &session.session_id))
            .merge(session, now);
    }

    fn add_unpriced(&mut self, value: f64, maximum: f64) {
        let count = maximum.min(round(value).max(0.0));
        if count > 0.0 {
            *self.unpriced_tokens.get_or_insert(0.0) += count;
        }
    }

    /// `mergeUnpricedMaps`
    fn merge_unpriced_maps(&mut self, client_src: &NumMap, model_src: &NumMap, client_model_src: &NestedMap) {
        for (is_client, source) in [(true, client_src), (false, model_src)] {
            let existing = if is_client { &self.client_unpriced } else { &self.model_unpriced };
            let mut remaining = (self.unpriced_tokens.unwrap_or(0.0) - map_total(existing.as_ref())).max(0.0);
            for (raw, value) in source {
                let key = if is_client { normalize_client_name(raw) } else { normalize_model_name(raw) };
                let Some(key) = key else { continue };
                let c = remaining.min(round(*value).max(0.0));
                if c == 0.0 {
                    continue;
                }
                let map = if is_client { &mut self.client_unpriced } else { &mut self.model_unpriced };
                add_to(map.get_or_insert_with(IndexMap::new), &key, c);
                remaining -= c;
            }
        }
        let existing_total: f64 =
            self.client_model_unpriced.as_ref().map(|m| m.values().map(|v| map_total(Some(v))).sum()).unwrap_or(0.0);
        let mut remaining = (self.unpriced_tokens.unwrap_or(0.0) - existing_total).max(0.0);
        for (raw_client, models) in client_model_src {
            let Some(client) = normalize_client_name(raw_client) else { continue };
            let existing_models = self.client_model_unpriced.as_ref().and_then(|m| m.get(&client)).cloned();
            let mut client_remaining = match self.client_unpriced.as_ref().and_then(|m| m.get(&client)) {
                Some(v) => (v - map_total(existing_models.as_ref())).max(0.0),
                None => remaining,
            };
            for (raw_model, value) in models {
                let Some(model) = normalize_model_for_client(raw_model, &client) else { continue };
                let c = remaining.min(client_remaining).min(round(*value).max(0.0));
                if c == 0.0 {
                    continue;
                }
                let map =
                    self.client_model_unpriced.get_or_insert_with(IndexMap::new).entry(client.clone()).or_default();
                add_to(map, &model, c);
                remaining -= c;
                client_remaining -= c;
            }
        }
    }

    /// `addPeriodInto` with canonical (already normalized) sessions.
    pub fn add_period(&mut self, source: &Period, now: i64) {
        self.token_components = self.token_components && source.token_components;
        self.throughput = self.throughput && source.throughput;
        self.total_tokens += source.total_tokens;
        self.cost_usd += source.cost_usd;
        self.add_unpriced(source.unpriced_tokens.unwrap_or(0.0), source.total_tokens);
        self.merge_unpriced_maps(
            &source.client_unpriced.clone().unwrap_or_default(),
            &source.model_unpriced.clone().unwrap_or_default(),
            &source.client_model_unpriced.clone().unwrap_or_default(),
        );
        self.cache_read_tokens += source.cache_read_tokens;
        self.cache_write_tokens += source.cache_write_tokens;
        self.output_tokens += source.output_tokens;
        self.unclassified_tokens += source.unclassified_tokens;
        self.timed_tokens += source.timed_tokens;
        self.timed_output_tokens += source.timed_output_tokens;
        self.timed_duration_ms += source.timed_duration_ms;
        match (&mut self.model_throughput, &source.model_throughput) {
            (_, None) => self.model_throughput = None,
            (Some(target), Some(src)) => {
                for (model, c) in src {
                    let t = target.entry(model.clone()).or_default();
                    t.timed_tokens += c.timed_tokens;
                    t.timed_output_tokens += c.timed_output_tokens;
                    t.timed_duration_ms += c.timed_duration_ms;
                }
            }
            (None, Some(_)) => {}
        }
        for (client, tokens) in &source.clients {
            add_to(&mut self.clients, client, *tokens);
            for (src, dst) in [
                (&source.client_cache_reads, &mut self.client_cache_reads),
                (&source.client_cache_writes, &mut self.client_cache_writes),
                (&source.client_outputs, &mut self.client_outputs),
                (&source.client_unclassified, &mut self.client_unclassified),
            ] {
                let v = get(src, client);
                if v != 0.0 {
                    add_to(dst, client, v);
                }
            }
        }
        for (client, cost) in &source.client_costs {
            add_to(&mut self.client_costs, client, *cost);
        }
        for (model, tokens) in &source.models {
            add_to(&mut self.models, model, *tokens);
            for (src, dst) in [
                (&source.model_cache_reads, &mut self.model_cache_reads),
                (&source.model_cache_writes, &mut self.model_cache_writes),
                (&source.model_outputs, &mut self.model_outputs),
                (&source.model_unclassified, &mut self.model_unclassified),
            ] {
                let v = get(src, model);
                if v != 0.0 {
                    add_to(dst, model, v);
                }
            }
        }
        for (model, cost) in &source.model_costs {
            add_to(&mut self.model_costs, model, *cost);
        }
        for (src, dst) in [
            (&source.client_models, &mut self.client_models),
            (&source.client_model_costs, &mut self.client_model_costs),
        ] {
            for (client, models) in src {
                let target = dst.entry(client.clone()).or_default();
                for (model, v) in models {
                    add_to(target, model, *v);
                }
            }
        }
        for (key, project) in &source.projects {
            add_project_into(&mut self.projects, key, project);
        }
        for (key, session) in &source.sessions {
            match self.sessions.get_mut(key) {
                Some(existing) => existing.merge(session, now),
                None if session.live_activity.is_some() => self.add_session(session, now),
                None => {
                    self.sessions.insert(key.clone(), session.clone());
                }
            }
        }
    }

    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        o.insert(
            "capabilities".into(),
            json!({"tokenComponents": self.token_components, "throughput": self.throughput}),
        );
        o.insert("totalTokens".into(), num(self.total_tokens));
        o.insert("costUsd".into(), num(self.cost_usd));
        if let Some(u) = self.unpriced_tokens {
            o.insert("unpricedTokens".into(), num(u));
        }
        for (key, value) in [
            ("cacheReadTokens", self.cache_read_tokens),
            ("cacheWriteTokens", self.cache_write_tokens),
            ("outputTokens", self.output_tokens),
            ("unclassifiedTokens", self.unclassified_tokens),
            ("timedTokens", self.timed_tokens),
            ("timedOutputTokens", self.timed_output_tokens),
            ("timedDurationMs", self.timed_duration_ms),
        ] {
            o.insert(key.into(), num(value));
        }
        if let Some(mt) = &self.model_throughput {
            let map: Map<String, Value> = mt
                .iter()
                .map(|(k, c)| {
                    (k.clone(), json!({"timedTokens": num(c.timed_tokens), "timedOutputTokens": num(c.timed_output_tokens), "timedDurationMs": num(c.timed_duration_ms)}))
                })
                .collect();
            o.insert("modelThroughput".into(), Value::Object(map));
        }
        for (key, map) in [
            ("clients", &self.clients),
            ("clientCosts", &self.client_costs),
            ("clientCacheReads", &self.client_cache_reads),
            ("clientCacheWrites", &self.client_cache_writes),
            ("clientOutputs", &self.client_outputs),
            ("clientUnclassifiedTokens", &self.client_unclassified),
            ("models", &self.models),
            ("modelCosts", &self.model_costs),
            ("modelCacheReads", &self.model_cache_reads),
            ("modelCacheWrites", &self.model_cache_writes),
            ("modelOutputs", &self.model_outputs),
            ("modelUnclassifiedTokens", &self.model_unclassified),
        ] {
            o.insert(key.into(), num_map_value(map));
        }
        o.insert("clientModels".into(), nested_value(&self.client_models));
        o.insert("clientModelCosts".into(), nested_value(&self.client_model_costs));
        if let Some(m) = &self.client_unpriced {
            o.insert("clientUnpricedTokens".into(), num_map_value(m));
        }
        if let Some(m) = &self.model_unpriced {
            o.insert("modelUnpricedTokens".into(), num_map_value(m));
        }
        if let Some(m) = &self.client_model_unpriced {
            o.insert("clientModelUnpricedTokens".into(), nested_value(m));
        }
        o.insert(
            "projects".into(),
            Value::Object(self.projects.iter().map(|(k, p)| (k.clone(), p.to_value())).collect()),
        );
        o.insert(
            "sessions".into(),
            Value::Object(self.sessions.iter().map(|(k, s)| (k.clone(), s.to_value())).collect()),
        );
        Value::Object(o)
    }
}

fn nested_from(value: Option<&Value>, normalize_client: bool) -> NestedMap {
    let mut out = NestedMap::new();
    for (raw_client, models) in obj(value).into_iter().flatten() {
        let client = if normalize_client { normalize_client_name(raw_client) } else { Some(raw_client.clone()) };
        let (Some(client), Some(models)) = (client, models.as_object()) else { continue };
        let target = out.entry(client).or_default();
        for (model, v) in models {
            add_to(target, model, as_number(Some(v)));
        }
    }
    out
}

fn normalize_model_throughput(value: Option<&Value>, period: &Period) -> Option<IndexMap<String, Throughput>> {
    let input = obj(value)?;
    let mut result: IndexMap<String, Throughput> = IndexMap::new();
    for (model, counters) in input {
        let Some(key) = normalize_model_name(model) else { continue };
        let Some(c) = counters.as_object() else { continue };
        if !["timedTokens", "timedOutputTokens", "timedDurationMs"].iter().all(|f| c.contains_key(*f)) {
            continue;
        }
        let duration = count(c.get("timedDurationMs"));
        let target = result.entry(key).or_default();
        target.timed_tokens += count(c.get("timedTokens"));
        target.timed_duration_ms += duration;
        target.timed_output_tokens +=
            normalize_timed_output(c.get("timedOutputTokens"), period.timed_output_tokens, duration);
    }
    for (model, c) in result.iter_mut() {
        c.timed_tokens = c.timed_tokens.min(period.timed_tokens);
        c.timed_duration_ms = c.timed_duration_ms.min(period.timed_duration_ms);
        let bound =
            period.timed_output_tokens.min(period.model_outputs.get(model).copied().unwrap_or(period.output_tokens));
        c.timed_output_tokens =
            if c.timed_duration_ms > 0.0 { bound.min(round(c.timed_output_tokens).max(0.0)) } else { 0.0 };
    }
    if !input.is_empty() && result.is_empty() {
        return None;
    }
    Some(result)
}

/// `sessionWithActivity`: a period-level `sessionActivity` observation.
fn session_with_activity(period: &Obj, key: &str, session: &Value, now: i64) -> Value {
    let Some(s) = session.as_object() else { return session.clone() };
    if ["archived", "deleted", "sourceDeleted"].iter().any(|k| s.get(*k) == Some(&Value::Bool(true))) {
        return session.clone();
    }
    let Some(observation) = normalize_live_activity(period.get("sessionActivity").and_then(|a| a.get(key))) else {
        return session.clone();
    };
    let client = s.get("client").and_then(Value::as_str).unwrap_or("");
    let previous = normalize_live_activity(s.get("liveActivity"));
    if !is_activity_client(client) || !can_replace_live_activity(previous.as_ref(), &observation, now) {
        return session.clone();
    }
    let mut out = s.clone();
    out.insert("liveActivity".into(), json!({"state": observation.state, "observedAt": observation.observed_at}));
    Value::Object(out)
}

/// `normalizePeriod`
pub fn normalize_period(input: Option<&Value>, projects_enabled: bool, now: i64) -> Period {
    let mut period = Period::default();
    let Some(input) = input.filter(|v| is_js_object(Some(v))).and_then(Value::as_object) else {
        period.throughput = false;
        period.model_throughput = None;
        return period;
    };
    period.total_tokens = count(coalesce(input, &["totalTokens", "total_tokens"]));
    let component_capability = input.get("capabilities").and_then(|c| c.get("tokenComponents"));
    let legacy_shape = [
        "cacheReadTokens",
        "cache_read_tokens",
        "cacheWriteTokens",
        "cache_write_tokens",
        "outputTokens",
        "output_tokens",
    ]
    .iter()
    .any(|k| input.contains_key(*k));
    period.token_components = component_capability == Some(&Value::Bool(true))
        || (component_capability != Some(&Value::Bool(false)) && (period.total_tokens == 0.0 || legacy_shape));
    period.cost_usd = as_number(coalesce(input, &["costUsd", "cost_usd", "cost"]));
    period.add_unpriced(as_number(input.get("unpricedTokens")), period.total_tokens);
    let raw_client_unpriced =
        value_num_map(input.get("clientUnpricedTokens").filter(|v| v.is_object())).unwrap_or_default();
    let raw_model_unpriced =
        value_num_map(input.get("modelUnpricedTokens").filter(|v| v.is_object())).unwrap_or_default();
    let raw_cm_unpriced = nested_from(input.get("clientModelUnpricedTokens"), false);
    period.merge_unpriced_maps(&raw_client_unpriced, &raw_model_unpriced, &raw_cm_unpriced);
    period.cache_read_tokens = count(coalesce(input, &["cacheReadTokens", "cache_read_tokens"]));
    period.cache_write_tokens = count(coalesce(input, &["cacheWriteTokens", "cache_write_tokens"]));
    period.output_tokens = count(coalesce(input, &["outputTokens", "output_tokens"]));
    let known = period.total_tokens.min(period.cache_read_tokens + period.cache_write_tokens + period.output_tokens);
    let unclassified_default = if period.token_components { 0.0 } else { period.total_tokens - known };
    period.unclassified_tokens = (period.total_tokens - known).min(
        round(
            coalesce(input, &["unclassifiedTokens", "unclassified_tokens"])
                .map_or(unclassified_default, |v| as_number(Some(v))),
        )
        .max(0.0),
    );
    let throughput_capability = input.get("capabilities").and_then(|c| c.get("throughput"));
    let throughput_shape = [
        ["timedTokens", "timed_tokens"],
        ["timedOutputTokens", "timed_output_tokens"],
        ["timedDurationMs", "timed_duration_ms"],
    ]
    .iter()
    .all(|keys| keys.iter().any(|k| input.contains_key(*k)));
    period.throughput = throughput_capability == Some(&Value::Bool(true))
        || (throughput_capability != Some(&Value::Bool(false)) && throughput_shape);
    period.timed_tokens = count(coalesce(input, &["timedTokens", "timed_tokens"]));
    period.timed_output_tokens =
        period.output_tokens.min(count(coalesce(input, &["timedOutputTokens", "timed_output_tokens"])));
    period.timed_duration_ms = count(coalesce(input, &["timedDurationMs", "timed_duration_ms"]));

    let explicit_client_unclassified = input.contains_key("clientUnclassifiedTokens");
    for (raw, value) in obj(input.get("clients")).into_iter().flatten() {
        let Some(key) = normalize_client_name(raw) else { continue };
        add_to(&mut period.clients, &key, count(Some(value)));
        for (field, map) in [
            ("clientCacheReads", &mut period.client_cache_reads),
            ("clientCacheWrites", &mut period.client_cache_writes),
            ("clientOutputs", &mut period.client_outputs),
        ] {
            let v = input.get(field).and_then(|m| m.get(raw));
            if truthy(v) {
                add_to(map, &key, count(v));
            }
        }
        let tokens = get(&period.clients, &key);
        let known = tokens.min(
            get(&period.client_cache_reads, &key)
                + get(&period.client_cache_writes, &key)
                + get(&period.client_outputs, &key),
        );
        let raw_unclassified = if explicit_client_unclassified {
            as_number(input.get("clientUnclassifiedTokens").and_then(|m| m.get(raw)))
        } else if period.token_components {
            0.0
        } else {
            tokens - known
        };
        let unclassified = (tokens - known).min(round(raw_unclassified).max(0.0));
        if unclassified > 0.0 {
            period.client_unclassified.insert(key, unclassified);
        }
    }
    for (raw, value) in obj(input.get("clientCosts")).into_iter().flatten() {
        if let Some(key) = normalize_client_name(raw) {
            add_to(&mut period.client_costs, &key, as_number(Some(value)));
        }
    }
    let explicit_model_unclassified = input.contains_key("modelUnclassifiedTokens");
    for (raw, value) in obj(input.get("models")).into_iter().flatten() {
        let Some(key) = normalize_model_name(raw) else { continue };
        add_to(&mut period.models, &key, count(Some(value)));
        for (field, map) in [
            ("modelCacheReads", &mut period.model_cache_reads),
            ("modelCacheWrites", &mut period.model_cache_writes),
            ("modelOutputs", &mut period.model_outputs),
        ] {
            let v = input.get(field).and_then(|m| m.get(raw));
            if truthy(v) {
                add_to(map, &key, count(v));
            }
        }
        let tokens = get(&period.models, &key);
        let known = tokens.min(
            get(&period.model_cache_reads, &key)
                + get(&period.model_cache_writes, &key)
                + get(&period.model_outputs, &key),
        );
        let raw_unclassified = if explicit_model_unclassified {
            as_number(input.get("modelUnclassifiedTokens").and_then(|m| m.get(raw)))
        } else if period.token_components {
            0.0
        } else {
            tokens - known
        };
        let unclassified = (tokens - known).min(round(raw_unclassified).max(0.0));
        if unclassified > 0.0 {
            period.model_unclassified.insert(key, unclassified);
        }
    }
    period.model_throughput = normalize_model_throughput(input.get("modelThroughput"), &period);
    for (raw, value) in obj(input.get("modelCosts")).into_iter().flatten() {
        if let Some(key) = normalize_model_name(raw) {
            add_to(&mut period.model_costs, &key, as_number(Some(value)));
        }
    }
    for (field, is_cost) in [("clientModels", false), ("clientModelCosts", true)] {
        for (raw_client, models) in obj(input.get(field)).into_iter().flatten() {
            let (Some(client), Some(models)) = (normalize_client_name(raw_client), models.as_object()) else {
                continue;
            };
            for (raw_model, value) in models {
                let Some(model) = normalize_model_for_client(raw_model, &client) else { continue };
                let target = if is_cost { &mut period.client_model_costs } else { &mut period.client_models };
                let amount = if is_cost { as_number(Some(value)) } else { count(Some(value)) };
                add_to(target.entry(client.clone()).or_default(), &model, amount);
            }
        }
    }
    for (key, value) in obj(input.get("sessions")).into_iter().flatten() {
        let value = session_with_activity(input, key, value, now);
        let Some(mut session) = normalize_session(&value, key) else { continue };
        if !projects_enabled {
            session.project_id.clear();
            session.project_label.clear();
        }
        period.add_session(&session, now);
    }
    period.projects = if !projects_enabled {
        IndexMap::new()
    } else if input.contains_key("projects") {
        normalize_projects(&input["projects"])
    } else {
        project_rollup_from_sessions(period.sessions.values())
    };
    if period.unclassified_tokens > 0.0
        || !period.client_unclassified.is_empty()
        || !period.model_unclassified.is_empty()
    {
        period.token_components = false;
    }
    period
}

// ---------------------------------------------------------------------------
// Device records
// ---------------------------------------------------------------------------

/// A normalized device record. `meta` holds every field except `periods`,
/// in upstream's key order.
#[derive(Clone, Debug)]
pub struct DeviceRecord {
    pub meta: Obj,
    pub periods: [Period; 3],
}

impl DeviceRecord {
    pub fn device_id(&self) -> &str {
        self.meta.get("deviceId").and_then(Value::as_str).unwrap_or("unknown")
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.meta.get(key)
    }

    pub fn has(&self, key: &str) -> bool {
        self.meta.contains_key(key)
    }

    pub fn str(&self, key: &str) -> &str {
        self.meta.get(key).and_then(Value::as_str).unwrap_or("")
    }

    pub fn period(&self, name: &str) -> &Period {
        &self.periods[PERIODS.iter().position(|p| *p == name).unwrap_or(0)]
    }

    pub fn to_value(&self) -> Value {
        let mut o = Map::new();
        for (key, value) in &self.meta {
            if key == "limits" {
                o.insert("periods".into(), self.periods_value());
            }
            o.insert(key.clone(), value.clone());
        }
        if !o.contains_key("periods") {
            o.insert("periods".into(), self.periods_value());
        }
        Value::Object(o)
    }

    pub fn periods_value(&self) -> Value {
        let mut o = Map::new();
        for (name, period) in PERIODS.iter().zip(&self.periods) {
            o.insert((*name).into(), period.to_value());
        }
        Value::Object(o)
    }

    /// `stripSessionTextFromDeviceRecord` on a stored record.
    pub fn strip_titles(&mut self) {
        for period in &mut self.periods {
            for session in period.sessions.values_mut() {
                session.title.clear();
            }
        }
    }

    pub fn has_session_titles(&self) -> bool {
        self.periods.iter().any(|p| p.sessions.values().any(|s| !s.title.is_empty()))
    }
}

/// `normalizeSyncUploadIntervalMs`
fn normalize_sync_upload_interval(value: Option<&Value>) -> f64 {
    let n = value.map_or(f64::NAN, |v| match v {
        Value::Number(n) => n.as_f64().unwrap_or(f64::NAN),
        Value::String(s) => s.trim().parse().unwrap_or(if s.trim().is_empty() { 0.0 } else { f64::NAN }),
        Value::Null => 0.0,
        Value::Bool(b) => f64::from(u8::from(*b)),
        _ => f64::NAN,
    });
    if SYNC_UPLOAD_INTERVAL_OPTIONS.contains(&n) { n } else { 0.0 }
}

/// `staleAfterMsForSyncUpload`
pub fn stale_after_for_sync_upload(interval: Option<&Value>, stale_after_ms: i64) -> i64 {
    if stale_after_ms <= 0 {
        return 0;
    }
    let interval = normalize_sync_upload_interval(interval) as i64;
    if interval > 0 { stale_after_ms.max(interval * 2) } else { stale_after_ms }
}

fn normalize_period_windows(value: Option<&Value>) -> Option<Value> {
    let input = obj(value)?;
    let mut result = Map::new();
    for name in ["today", "month"] {
        let Some(window) = input.get(name).and_then(Value::as_object) else { continue };
        let ends_at = normalize_iso(window.get("endsAt"));
        if ends_at.is_empty() {
            continue;
        }
        let mut w = Map::new();
        w.insert("endsAt".into(), json!(ends_at));
        if truthy(window.get("key")) {
            w.insert("key".into(), json!(js_string(window.get("key"))));
        }
        result.insert(name.into(), Value::Object(w));
    }
    if result.is_empty() {
        return None;
    }
    let zone: String = js_string(input.get("timeZone")).trim().chars().take(128).collect();
    if !zone.is_empty() && valid_time_zone(&zone) {
        result.insert("timeZone".into(), json!(zone));
    }
    Some(Value::Object(result))
}

/// IANA zone names (or `UTC`) — the shape `Intl.DateTimeFormat` accepts.
fn valid_time_zone(zone: &str) -> bool {
    zone.eq_ignore_ascii_case("utc")
        || zone.eq_ignore_ascii_case("gmt")
        || (zone.contains('/') && zone.chars().all(|c| c.is_ascii_alphanumeric() || "/_+-".contains(c)))
}

fn normalize_tracked_clients(value: &Value) -> Vec<String> {
    let items: Vec<String> = match value {
        Value::Array(items) => items.iter().map(|v| super::json::js_string_nullish(Some(v))).collect(),
        other => super::json::js_string_nullish(Some(other)).split(',').map(str::to_string).collect(),
    };
    let mut out: Vec<String> = Vec::new();
    for item in items {
        if let Some(c) = normalize_client_name(&item)
            && !out.contains(&c)
        {
            out.push(c);
        }
    }
    out
}

fn normalize_client_status(value: Option<&Value>) -> Value {
    let mut out = Map::new();
    for (client, state) in obj(value).into_iter().flatten() {
        if let (Some(name), Some(state)) = (normalize_client_name(client), state.as_str())
            && ["active", "waiting", "missing"].contains(&state)
        {
            out.insert(name, json!(state));
        }
    }
    Value::Object(out)
}

fn normalize_wsl_status(value: Option<&Value>) -> Value {
    let Some(o) = obj(value) else { return Value::Null };
    let Some(state) = o.get("state").and_then(Value::as_str) else { return Value::Null };
    if !["active", "no-data", "not-running", "not-installed", "disabled"].contains(&state) {
        return Value::Null;
    }
    let ids = |key: &str| -> Vec<String> {
        o.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|v| client_of(Some(v))).collect()
    };
    json!({"state": state, "detected": ids("detected"), "withData": ids("withData")})
}

/// clientHealth: kept when it is a plain object whose `clients` is a plain
/// object. Upstream's full closed-enum validation (`clientHealth.js`) is not
/// ported; this keeps the record shape and drops unusable values.
fn normalize_client_health(value: Option<&Value>) -> Option<Value> {
    let o = obj(value)?;
    let clients = o.get("clients")?.as_object()?;
    let mut out = o.clone();
    let filtered: Map<String, Value> = clients
        .iter()
        .filter(|(k, v)| v.is_object() && *k != "__proto__" && k.len() <= 64)
        .filter_map(|(k, v)| normalize_client_name(k).map(|c| (c, v.clone())))
        .collect();
    out.insert("clients".into(), Value::Object(filtered));
    Some(Value::Object(out))
}

fn normalize_omission_counts(value: Option<&Value>) -> Option<Value> {
    let o = obj(value)?;
    let mut out = Map::new();
    for name in ["today", "month"] {
        let c = count(o.get(name));
        if c > 0.0 {
            out.insert(name.into(), num(c));
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// `normalizeDeviceRecord` for wire payloads and stored records alike.
pub fn normalize_device_record(record: &Value, now: i64) -> DeviceRecord {
    let empty = Map::new();
    let r = record.as_object().unwrap_or(&empty);
    let now_iso = iso_from_ms(now);
    let mut m = Map::new();
    let id = js_string(first_truthy(r, &["deviceId", "id"]));
    m.insert("deviceId".into(), json!(if id.is_empty() { "unknown".to_string() } else { id }));
    m.insert("hostname".into(), json!(js_string(r.get("hostname"))));
    m.insert("platform".into(), json!(js_string(r.get("platform"))));
    m.insert("updatedAt".into(), first_truthy(r, &["updatedAt"]).cloned().unwrap_or_else(|| json!(now_iso)));
    m.insert("receivedAt".into(), first_truthy(r, &["receivedAt"]).cloned().unwrap_or_else(|| json!(now_iso)));
    m.insert("agentVersion".into(), first_truthy(r, &["agentVersion"]).cloned().unwrap_or_else(|| json!("")));
    m.insert("agentRuntime".into(), json!(js_string(r.get("agentRuntime"))));
    m.insert("limits".into(), normalize_limits_summary(r.get("limits")));
    if r.contains_key("osName") {
        m.insert("osName".into(), json!(js_string(r.get("osName")).trim().chars().take(64).collect::<String>()));
    }
    if let Some(kind) = r.get("deviceKind") {
        let k = kind.as_str().filter(|k| DEVICE_KINDS.contains(k)).unwrap_or("computer");
        m.insert("deviceKind".into(), json!(k));
    }
    if r.contains_key("osVersion") {
        m.insert("osVersion".into(), json!(js_string(r.get("osVersion")).trim().chars().take(128).collect::<String>()));
    }
    if let Some(tracked) = r.get("trackedClients") {
        m.insert("trackedClients".into(), json!(normalize_tracked_clients(tracked)));
    }
    if r.contains_key("clientStatus") {
        m.insert("clientStatus".into(), normalize_client_status(r.get("clientStatus")));
    }
    if r.contains_key("clientHealth")
        && let Some(health) = normalize_client_health(r.get("clientHealth"))
    {
        m.insert("clientHealth".into(), health);
    }
    if r.contains_key("wslStatus") {
        m.insert("wslStatus".into(), normalize_wsl_status(r.get("wslStatus")));
    }
    if r.contains_key("projectsEnabled") {
        m.insert("projectsEnabled".into(), json!(r.get("projectsEnabled") != Some(&Value::Bool(false))));
    }
    if r.contains_key("allTimeProjectsOmitted") {
        m.insert("allTimeProjectsOmitted".into(), json!(r.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))));
    }
    let projects_enabled = m.get("projectsEnabled") != Some(&Value::Bool(false));
    if m.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
        && projects_enabled
        && let Some(rev) = r.get("allTimeProjectsRevision").and_then(Value::as_str).filter(|s| is_sha_hex(s))
    {
        m.insert("allTimeProjectsRevision".into(), json!(rev));
    }
    if r.contains_key("allTimeProjectsIncomplete") {
        m.insert(
            "allTimeProjectsIncomplete".into(),
            json!(r.get("allTimeProjectsIncomplete") == Some(&Value::Bool(true))),
        );
    }
    for key in ["sessionDetailsOmitted", "periodProjectsOmitted"] {
        if let Some(v) = normalize_omission_counts(r.get(key)) {
            m.insert(key.into(), v);
        }
    }
    if r.contains_key("syncUploadIntervalMs") {
        m.insert("syncUploadIntervalMs".into(), num(normalize_sync_upload_interval(r.get("syncUploadIntervalMs"))));
    }
    let history_available = r.get("historyAvailable").map(|v| *v == Value::Bool(true));
    if let Some(available) = history_available {
        m.insert("historyAvailable".into(), json!(available));
    }
    if let Some(history) = r.get("history") {
        let h = if history.is_null() { Value::Null } else { coerce_history(history) };
        m.insert("history".into(), history_with_availability(h, history_available));
    }
    if r.contains_key("periodWindows")
        && let Some(windows) = normalize_period_windows(r.get("periodWindows"))
    {
        m.insert("periodWindows".into(), windows);
    }
    let all_time = first_truthy(r, &["allTime"]).or_else(|| r.get("periods").and_then(|p| p.get("allTime")));
    let tokens = all_time.and_then(Value::as_object).and_then(|a| coalesce(a, &["totalTokens", "total_tokens"]));
    if r.get("allTimeTokensUnavailable") == Some(&Value::Bool(true)) || !as_number_or_nan(tokens).is_finite() {
        m.insert("allTimeTokensUnavailable".into(), json!(true));
    }
    let periods = PERIODS.map(|name| {
        let input =
            first_truthy(r, &[name]).or_else(|| r.get("periods").and_then(|p| p.get(name)).filter(|v| truthy(Some(v))));
        normalize_period(input, projects_enabled, now)
    });
    DeviceRecord { meta: m, periods }
}

fn as_number_or_nan(value: Option<&Value>) -> f64 {
    super::json::as_number_or(value, f64::NAN)
}

fn is_sha_hex(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn record_date(meta: &Obj) -> Option<i64> {
    first_truthy(meta, &["updatedAt", "receivedAt"]).and_then(super::json::parse_ms)
}

fn calendar_day_key(value: &str) -> bool {
    value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

fn should_preserve_period(name: &str, existing: &Obj, incoming: &Obj) -> bool {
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
    let end = previous.or(next).and_then(|w| w.get("endsAt"));
    if end.is_some_and(|e| truthy(Some(e))) && existing_date.max(incoming_date) >= timestamp_ms(end) {
        return false;
    }
    if let (Some(p), Some(n)) = (previous, next) {
        let pk = js_string(p.get("key"));
        let nk = js_string(n.get("key"));
        if pk == nk {
            return true;
        }
        let valid = |k: &str| calendar_day_key(&if name == "month" { format!("{k}-01") } else { k.to_string() });
        return !valid(&pk) || !valid(&nk);
    }
    match name {
        "today" => utc_day_key(existing_date) == utc_day_key(incoming_date),
        "month" => utc_month_key(existing_date) == utc_month_key(incoming_date),
        _ => false,
    }
}

fn add_client_model_usage(target: &mut Period, source: &Period, client: &str) {
    for (model, tokens) in source.client_models.get(client).into_iter().flatten() {
        let tokens = *tokens;
        add_to(&mut target.models, model, tokens);
        add_to(target.client_models.entry(client.into()).or_default(), model, tokens);
        if get(&source.models, model) == tokens {
            let cache_read = tokens.min(get(&source.model_cache_reads, model));
            let cache_write = (tokens - cache_read).min(get(&source.model_cache_writes, model));
            let output = (tokens - cache_read - cache_write).min(get(&source.model_outputs, model));
            let unclassified = (tokens - cache_read - cache_write - output).min(get(&source.model_unclassified, model));
            if cache_read > 0.0 {
                add_to(&mut target.model_cache_reads, model, cache_read);
            }
            if cache_write > 0.0 {
                add_to(&mut target.model_cache_writes, model, cache_write);
            }
            if output > 0.0 {
                add_to(&mut target.model_outputs, model, output);
            }
            if unclassified > 0.0 {
                add_to(&mut target.model_unclassified, model, unclassified);
                target.token_components = false;
            }
        } else if tokens > 0.0 {
            add_to(&mut target.model_unclassified, model, tokens);
            target.token_components = false;
        }
    }
    for (model, cost) in source.client_model_costs.get(client).into_iter().flatten() {
        add_to(&mut target.model_costs, model, *cost);
        add_to(target.client_model_costs.entry(client.into()).or_default(), model, *cost);
    }
}

fn missing_project_attribution(
    source: &IndexMap<String, Project>,
    restored: &IndexMap<String, Project>,
    clients: &[String],
) -> bool {
    for (raw_key, project) in source {
        let key =
            tm_core::projects::canonical_project_key(if project.label.is_empty() { raw_key } else { &project.label });
        let restored = restored.get(&key);
        for client in clients {
            let expected = round(get(&project.clients, client)).max(0.0);
            let got = restored.map_or(0.0, |p| round(get(&p.clients, client)).max(0.0));
            if got < expected {
                return true;
            }
        }
    }
    false
}

fn preserve_untracked_client_usage(existing: &DeviceRecord, incoming: &mut DeviceRecord, tracked: &[String], now: i64) {
    let projects_enabled = incoming.meta.get("projectsEnabled") != Some(&Value::Bool(false));
    for (index, name) in PERIODS.iter().enumerate() {
        if !should_preserve_period(name, &existing.meta, &incoming.meta) {
            continue;
        }
        let source = &existing.periods[index];
        let mut restored_sessions: Vec<Session> = Vec::new();
        let mut preserved: Vec<String> = Vec::new();
        let target = &mut incoming.periods[index];
        for (client, tokens) in &source.clients {
            if tracked.contains(client) || target.clients.contains_key(client) {
                continue;
            }
            let tokens = *tokens;
            let cost = get(&source.client_costs, client);
            target.total_tokens += tokens;
            target.cost_usd += cost;
            target.clients.insert(client.clone(), tokens);
            preserved.push(client.clone());
            if cost > 0.0 {
                target.client_costs.insert(client.clone(), cost);
            }
            let unpriced = tokens.min(source.client_unpriced.as_ref().map_or(0.0, |m| get(m, client)));
            target.add_unpriced(unpriced, tokens);
            let mut model_unpriced = NumMap::new();
            let mut remaining = unpriced;
            for (model, c) in source.client_model_unpriced.as_ref().and_then(|m| m.get(client)).into_iter().flatten() {
                let owned = source.client_models.get(client).map_or(0.0, |m| get(m, model));
                let retained = remaining.min(owned).min(*c);
                if retained <= 0.0 {
                    continue;
                }
                model_unpriced.insert(model.clone(), retained);
                remaining -= retained;
            }
            let mut cm = NestedMap::new();
            cm.insert(client.clone(), model_unpriced.clone());
            let mut cu = NumMap::new();
            cu.insert(client.clone(), unpriced);
            target.merge_unpriced_maps(&cu, &model_unpriced, &cm);
            let cache_read = tokens.min(get(&source.client_cache_reads, client));
            let cache_write = (tokens - cache_read).min(get(&source.client_cache_writes, client));
            let output = (tokens - cache_read - cache_write).min(get(&source.client_outputs, client));
            let unclassified =
                (tokens - cache_read - cache_write - output).min(get(&source.client_unclassified, client));
            target.cache_read_tokens += cache_read;
            target.cache_write_tokens += cache_write;
            target.output_tokens += output;
            target.unclassified_tokens += unclassified;
            if cache_read > 0.0 {
                target.client_cache_reads.insert(client.clone(), cache_read);
            }
            if cache_write > 0.0 {
                target.client_cache_writes.insert(client.clone(), cache_write);
            }
            if output > 0.0 {
                target.client_outputs.insert(client.clone(), output);
            }
            if unclassified > 0.0 {
                target.client_unclassified.insert(client.clone(), unclassified);
                target.token_components = false;
            }
            add_client_model_usage(target, source, client);
            for session in source.sessions.values() {
                if session.client != *client {
                    continue;
                }
                let mut restored = session.clone();
                if !projects_enabled {
                    restored.project_id.clear();
                    restored.project_label.clear();
                }
                target.add_session(&restored, now);
                if projects_enabled {
                    restored_sessions.push(restored);
                }
            }
        }
        if !projects_enabled {
            continue;
        }
        let restored_projects = project_rollup_from_sessions(restored_sessions.iter());
        for (key, project) in &restored_projects {
            add_project_into(&mut target.projects, key, project);
        }
        if *name == "allTime"
            && !preserved.is_empty()
            && (existing.meta.get("allTimeProjectsIncomplete") == Some(&Value::Bool(true))
                || existing.meta.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
                || existing.meta.get("projectsEnabled") == Some(&Value::Bool(false))
                || missing_project_attribution(&source.projects, &restored_projects, &preserved))
        {
            incoming.meta.insert("allTimeProjectsIncomplete".into(), json!(true));
        }
    }
}

fn copy_if(target: &mut Obj, source: &Obj, key: &str) {
    if let Some(v) = source.get(key) {
        target.insert(key.into(), v.clone());
    }
}

/// `mergeDeviceRecord`
pub fn merge_device_record(existing: Option<&DeviceRecord>, incoming: &Value, now: i64) -> DeviceRecord {
    let has_limits = has_own(Some(incoming), "limits");
    let has_history = has_own(Some(incoming), "history");
    let has_tracked = has_own(Some(incoming), "trackedClients");
    let mut next = normalize_device_record(incoming, now);
    let Some(existing) = existing else { return next };
    let old = &existing.meta;
    if !next.has("deviceKind") {
        copy_if(&mut next.meta, old, "deviceKind");
    }
    if incoming.get("limitsOnly") == Some(&Value::Bool(true)) {
        next.periods = existing.periods.clone();
        next.meta.insert("updatedAt".into(), old.get("updatedAt").cloned().unwrap_or(Value::Null));
        next.meta.shift_remove("periodWindows");
        copy_if(&mut next.meta, old, "periodWindows");
        if !has_tracked {
            copy_if(&mut next.meta, old, "trackedClients");
        }
        next.meta.shift_remove("allTimeTokensUnavailable");
        if old.get("allTimeTokensUnavailable") == Some(&Value::Bool(true)) {
            next.meta.insert("allTimeTokensUnavailable".into(), json!(true));
        }
        for key in ["clientStatus", "clientHealth", "wslStatus"] {
            if !next.has(key) {
                copy_if(&mut next.meta, old, key);
            }
        }
        for key in ["projectsEnabled", "allTimeProjectsOmitted"] {
            copy_if(&mut next.meta, old, key);
        }
        next.meta.shift_remove("allTimeProjectsRevision");
        if old.get("allTimeProjectsRevision").is_some_and(|v| truthy(Some(v))) {
            copy_if(&mut next.meta, old, "allTimeProjectsRevision");
        }
        for key in ["allTimeProjectsIncomplete", "sessionDetailsOmitted", "periodProjectsOmitted"] {
            copy_if(&mut next.meta, old, key);
        }
        for key in ["historyAvailable", "syncUploadIntervalMs", "osVersion", "osName"] {
            if !next.has(key) {
                copy_if(&mut next.meta, old, key);
            }
        }
    }
    let limits = if has_limits {
        merge_device_limits(old, &next.meta)
    } else {
        old.get("limits").cloned().unwrap_or_else(|| normalize_limits_summary(None))
    };
    next.meta.insert("limits".into(), limits);
    if !has_history {
        copy_if(&mut next.meta, old, "history");
    }
    let available = next.meta.get("historyAvailable").and_then(Value::as_bool);
    if let (Some(incoming_history), Some(previous)) = (next.meta.get("history").cloned(), old.get("history"))
        && available != Some(false)
        && as_number(incoming_history.get("dailyTotalsOmitted")) > 0.0
        && !incoming_history.get("dailyTotals").is_some_and(Value::is_array)
        && truthy(incoming_history.get("dailyTotalsRevision"))
        && incoming_history.get("dailyTotalsRevision") == previous.get("dailyTotalsRevision")
        && previous.pointer("/summary/activeDaysComplete") == Some(&Value::Bool(true))
        && previous.get("dailyTotals").and_then(Value::as_array).map(|a| a.len() as f64)
            == Some(as_number(incoming_history.get("dailyTotalsOmitted")))
    {
        let mut history = incoming_history.as_object().cloned().unwrap_or_default();
        history.shift_remove("dailyTotalsOmitted");
        history.insert("dailyTotals".into(), previous["dailyTotals"].clone());
        let mut summary = history.get("summary").and_then(Value::as_object).cloned().unwrap_or_default();
        summary.insert("activeDaysComplete".into(), json!(true));
        history.insert("summary".into(), Value::Object(summary));
        next.meta.insert("history".into(), Value::Object(history));
    }
    if let Some(history) = next.meta.get("history").cloned() {
        next.meta.insert("history".into(), history_with_availability(history, available));
    }
    if has_tracked {
        let tracked: Vec<String> = next
            .meta
            .get("trackedClients")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect())
            .unwrap_or_default();
        preserve_untracked_client_usage(existing, &mut next, &tracked, now);
        if next.meta.get("allTimeProjectsRevision").is_some_and(|v| truthy(Some(v)))
            && !next.periods[2].projects.is_empty()
        {
            next.meta.insert("allTimeProjectsIncomplete".into(), json!(true));
        }
    }
    next
}

fn strip_period_text(period: &Value, preserve_titles: bool) -> Value {
    let Some(sessions) = period.get("sessions").and_then(Value::as_object) else { return period.clone() };
    let mut out = Map::new();
    for (key, value) in sessions {
        let Some(s) = value.as_object() else {
            out.insert(key.clone(), value.clone());
            continue;
        };
        let mut session = s.clone();
        for field in SESSION_TEXT_KEYS {
            session.shift_remove(field);
        }
        if preserve_titles && let Some(title) = s.get("title").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            session.insert("title".into(), json!(normalize_session_title(title)));
        }
        out.insert(key.clone(), Value::Object(session));
    }
    let mut period = period.as_object().cloned().unwrap_or_default();
    period.insert("sessions".into(), Value::Object(out));
    Value::Object(period)
}

/// `stripSessionTextFromDeviceRecord` on a wire payload.
pub fn strip_session_text(record: &Value, preserve_titles: bool) -> Value {
    let Some(r) = record.as_object() else { return record.clone() };
    let mut out = r.clone();
    for name in PERIODS {
        if let Some(period) = r.get(name) {
            out.insert(name.into(), strip_period_text(period, preserve_titles));
        }
    }
    if let Some(periods) = r.get("periods").and_then(Value::as_object) {
        let mut p = periods.clone();
        for name in PERIODS {
            if let Some(period) = periods.get(name) {
                p.insert(name.into(), strip_period_text(period, preserve_titles));
            }
        }
        out.insert("periods".into(), Value::Object(p));
    }
    Value::Object(out)
}

/// `mergeSyncDeviceRecord`: revoke saved text before preserving usage.
pub fn merge_sync_device_record(
    existing: Option<&DeviceRecord>,
    incoming: &Value,
    preserve_titles: bool,
    now: i64,
) -> DeviceRecord {
    let safe = strip_session_text(incoming, preserve_titles);
    let stripped = existing.map(|e| {
        let mut e = e.clone();
        e.strip_titles();
        e
    });
    let mut record = merge_device_record(stripped.as_ref(), &safe, now);
    if preserve_titles && safe.get("limitsOnly") == Some(&Value::Bool(true)) {
        for (index, name) in PERIODS.iter().enumerate() {
            let period =
                safe.get(*name).filter(|v| truthy(Some(v))).or_else(|| safe.get("periods").and_then(|p| p.get(*name)));
            for (key, value) in period.and_then(|p| p.get("sessions")).and_then(Value::as_object).into_iter().flatten()
            {
                if !truthy(value.get("title")) {
                    continue;
                }
                let Some(session) = normalize_session(value, key) else { continue };
                if let Some(retained) =
                    record.periods[index].sessions.get_mut(&session_key(&session.client, &session.session_id))
                {
                    retained.title = session.title;
                }
            }
        }
    }
    record
}

/// `restoreDeviceHistory`: History recovery after an accepted publication.
pub fn restore_device_history(record: Option<&DeviceRecord>, incoming: &Value) -> Option<DeviceRecord> {
    let record = record?;
    if !has_own(Some(incoming), "history") || record.meta.get("historyAvailable") == Some(&Value::Bool(false)) {
        return Some(record.clone());
    }
    let raw = &incoming["history"];
    let history = if raw.is_null() { Value::Null } else { coerce_history(raw) };
    if history.pointer("/summary/activeDaysComplete").is_none_or(|v| !truthy(Some(v)))
        || !history.get("dailyTotals").is_some_and(Value::is_array)
    {
        return Some(record.clone());
    }
    let mut out = record.clone();
    out.meta.insert("history".into(), history);
    Some(out)
}

/// `isPeriodExpired`
pub fn is_period_expired(meta: &Obj, name: &str, now: i64) -> bool {
    if name == "allTime" {
        return false;
    }
    if let Some(end) =
        meta.get("periodWindows").and_then(|w| w.get(name)).and_then(|w| w.get("endsAt")).filter(|v| truthy(Some(v)))
    {
        let end_ms = timestamp_ms(Some(end));
        if end_ms > 0 {
            return now >= end_ms;
        }
    }
    let Some(recorded) = record_date(meta) else { return false };
    match name {
        "today" => utc_day_key(recorded) != utc_day_key(now),
        "month" => utc_month_key(recorded) != utc_month_key(now),
        _ => false,
    }
}

/// `aggregateDevices`
pub fn aggregate_devices(devices: &[&DeviceRecord], stale_after_ms: i64, now: i64) -> Value {
    let mut periods: [Period; 3] = Default::default();
    let mut device_rows: Vec<Value> = Vec::new();
    let mut projects_incomplete = false;
    let mut session_omitted = Map::new();
    let mut project_omitted = Map::new();
    for record in devices {
        let m = &record.meta;
        let received = first_truthy(m, &["receivedAt", "updatedAt"]).and_then(super::json::parse_ms);
        let age = received.map(|r| now - r);
        let device_stale_after = stale_after_for_sync_upload(m.get("syncUploadIntervalMs"), stale_after_ms);
        let stale = matches!(age, Some(a) if device_stale_after > 0 && a > device_stale_after);
        let mut row = Map::new();
        copy_if(&mut row, m, "deviceId");
        copy_if(&mut row, m, "hostname");
        copy_if(&mut row, m, "deviceKind");
        copy_if(&mut row, m, "platform");
        copy_if(&mut row, m, "osName");
        copy_if(&mut row, m, "osVersion");
        copy_if(&mut row, m, "agentVersion");
        copy_if(&mut row, m, "agentRuntime");
        copy_if(&mut row, m, "updatedAt");
        copy_if(&mut row, m, "receivedAt");
        row.insert("ageMs".into(), age.map_or(Value::Null, |a| json!(a)));
        row.insert("stale".into(), json!(stale));
        for key in [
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
            copy_if(&mut row, m, key);
        }
        row.insert("periods".into(), record.periods_value());
        copy_if(&mut row, m, "limits");
        device_rows.push(Value::Object(row));
        if m.get("allTimeProjectsOmitted") == Some(&Value::Bool(true))
            || m.get("allTimeProjectsIncomplete") == Some(&Value::Bool(true))
            || (m.get("projectsEnabled") == Some(&Value::Bool(false)) && record.periods[2].total_tokens > 0.0)
        {
            projects_incomplete = true;
        }
        for (field, target) in
            [("sessionDetailsOmitted", &mut session_omitted), ("periodProjectsOmitted", &mut project_omitted)]
        {
            for (name, c) in m.get(field).and_then(Value::as_object).into_iter().flatten() {
                if is_period_expired(m, name, now) {
                    continue;
                }
                let total = as_number(target.get(name)) + as_number(Some(c));
                target.insert(name.clone(), num(total));
            }
        }
        for (index, name) in PERIODS.iter().enumerate() {
            if is_period_expired(m, name, now) {
                continue;
            }
            periods[index].add_period(&record.periods[index], now);
        }
    }
    let limits = aggregate_limits(&device_rows, stale_after_ms, now);
    device_rows.sort_by(|a, b| {
        tm_core::projects::locale_cmp(a["deviceId"].as_str().unwrap_or(""), b["deviceId"].as_str().unwrap_or(""))
    });
    for period in &mut periods {
        period.total_tokens = round(period.total_tokens);
        period.cost_usd = super::json::fixed6(period.cost_usd);
        for v in period.client_costs.values_mut().chain(period.model_costs.values_mut()) {
            *v = super::json::fixed6(*v);
        }
        for models in period.client_model_costs.values_mut() {
            for v in models.values_mut() {
                *v = super::json::fixed6(*v);
            }
        }
        for project in period.projects.values_mut() {
            project.cost_usd = super::json::fixed6(project.cost_usd);
        }
        for session in period.sessions.values_mut() {
            session.cost_usd = super::json::fixed6(session.cost_usd);
            for v in session.model_costs.values_mut() {
                *v = super::json::fixed6(*v);
            }
        }
    }
    let mut out = Map::new();
    out.insert("updatedAt".into(), json!(now_iso()));
    let mut p = Map::new();
    for (name, period) in PERIODS.iter().zip(&periods) {
        p.insert((*name).into(), period.to_value());
    }
    out.insert("periods".into(), Value::Object(p));
    out.insert("devices".into(), Value::Array(device_rows));
    out.insert("projectsIncomplete".into(), json!(projects_incomplete));
    out.insert("limits".into(), limits);
    if !session_omitted.is_empty() {
        out.insert("sessionDetailsOmitted".into(), Value::Object(session_omitted));
    }
    if !project_omitted.is_empty() {
        out.insert("periodProjectsOmitted".into(), Value::Object(project_omitted));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(value: Value) -> DeviceRecord {
        normalize_device_record(&value, super::super::json::now_ms())
    }

    #[test]
    fn normalization_is_idempotent() {
        let r = record(
            json!({"deviceId": "a", "today": {"totalTokens": 5, "costUsd": 0.1, "clients": {"Claude Code": 5},
            "sessions": {"x": {"client": "codex", "sessionId": "x", "totalTokens": 5, "projectLabel": "Repo", "models": {"GPT-5": 5}}}}}),
        );
        let again = record(r.to_value());
        assert_eq!(r.to_value(), again.to_value());
        assert_eq!(r.periods[0].clients.get("claude"), Some(&5.0));
        assert!(r.periods[0].projects.contains_key("repo"));
        assert_eq!(r.periods[0].sessions["codex:x"].models.get("gpt-5"), Some(&5.0));
    }

    #[test]
    fn titles_are_stripped_unless_admitted() {
        let payload = json!({"deviceId": "a", "today": {"totalTokens": 1, "sessions": {"codex:r": {"client": "codex", "sessionId": "r", "totalTokens": 1, "title": "  Secret   title ", "preview": "p"}}}});
        let stripped = merge_sync_device_record(None, &payload, false, 0);
        assert_eq!(stripped.periods[0].sessions["codex:r"].title, "");
        let kept = merge_sync_device_record(None, &payload, true, 0);
        assert_eq!(kept.periods[0].sessions["codex:r"].title, "Secret title");
    }

    #[test]
    fn limits_only_keeps_usage_and_timestamp() {
        let now = super::super::json::now_ms();
        let first = merge_device_record(
            None,
            &json!({"deviceId": "a", "updatedAt": "2026-05-18T00:00:00.000Z", "today": {"totalTokens": 9}}),
            now,
        );
        let next = merge_device_record(
            Some(&first),
            &json!({"deviceId": "a", "limitsOnly": true, "updatedAt": "2026-05-18T01:00:00.000Z", "limits": {"providers": []}}),
            now,
        );
        assert_eq!(next.periods[0].total_tokens, 9.0);
        assert_eq!(next.str("updatedAt"), "2026-05-18T00:00:00.000Z");
    }

    #[test]
    fn untracked_clients_are_preserved_for_the_same_day() {
        let now = super::super::json::now_ms();
        let at = iso_from_ms(now);
        let first = merge_device_record(
            None,
            &json!({"deviceId": "a", "updatedAt": at, "trackedClients": ["codex", "claude"], "allTime": {"totalTokens": 10, "clients": {"codex": 4, "claude": 6}}}),
            now,
        );
        let next = merge_device_record(
            Some(&first),
            &json!({"deviceId": "a", "updatedAt": at, "trackedClients": ["codex"], "allTime": {"totalTokens": 5, "clients": {"codex": 5}}}),
            now,
        );
        assert_eq!(next.periods[2].total_tokens, 11.0);
        assert_eq!(next.periods[2].clients.get("claude"), Some(&6.0));
    }

    #[test]
    fn aggregate_marks_stale_and_expires_periods() {
        let now = super::super::json::now_ms();
        let old = merge_device_record(
            None,
            &json!({"deviceId": "old", "updatedAt": "2020-01-01T00:00:00.000Z", "receivedAt": "2020-01-01T00:00:00.000Z", "today": {"totalTokens": 3}, "allTime": {"totalTokens": 3}}),
            now,
        );
        let fresh = merge_device_record(
            None,
            &json!({"deviceId": "fresh", "today": {"totalTokens": 2}, "allTime": {"totalTokens": 2}}),
            now,
        );
        let stats = aggregate_devices(&[&old, &fresh], DEFAULT_STALE_AFTER_MS, now);
        assert_eq!(stats["periods"]["today"]["totalTokens"], 2);
        assert_eq!(stats["periods"]["allTime"]["totalTokens"], 5);
        assert_eq!(stats["devices"][1]["deviceId"], "old");
        assert_eq!(stats["devices"][1]["stale"], true);
        assert_eq!(stats["devices"][0]["stale"], false);
    }
}
