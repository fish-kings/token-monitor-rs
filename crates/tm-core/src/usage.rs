//! Tokscale report → usage period.
//!
//! Port of the row path in upstream `src/shared/usage.js`
//! (`collectUsageRows`, `addUsageRowToPeriod`, `normalizeClientName`, …) and
//! the client/model aliases from `src/shared/history.js`. Field lists and
//! precedence are kept in the same order as upstream so the same report yields
//! the same totals.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

const TOKEN_KEYS: &[&str] =
    &["totalTokens", "total_tokens", "totalTokenCount", "total_token_count", "tokens", "tokenCount", "token_count"];
const TOKEN_COMPONENT_KEYS: &[&str] = &[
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
const COST_KEYS: &[&str] = &["costUsd", "cost_usd", "costUSD", "cost", "totalCost", "total_cost"];
const MESSAGE_COUNT_KEYS: &[&str] = &["messageCount", "message_count", "messages", "totalMessages", "total_messages"];
const SESSION_ID_KEYS: &[&str] =
    &["sessionId", "session_id", "session", "conversationId", "conversation_id", "threadId", "thread_id"];
const OUTPUT_TOKEN_KEYS: &[&str] =
    &["output", "outputTokens", "output_tokens", "completionTokens", "completion_tokens", "totalOutput"];
const CACHE_READ_TOKEN_KEYS: &[&str] = &[
    "cacheRead",
    "cacheReadTokens",
    "cache_read_tokens",
    "cachedTokens",
    "cached_tokens",
    "cacheReadInputTokens",
    "totalCacheRead",
];
const CACHE_WRITE_TOKEN_KEYS: &[&str] =
    &["cacheWrite", "cacheWriteTokens", "cache_write_tokens", "cacheCreationInputTokens", "totalCacheWrite"];
const REASONING_TOKEN_KEYS: &[&str] = &["reasoning", "reasoningTokens", "reasoning_tokens"];
const TIMED_DURATION_KEYS: &[&str] = &["totalDurationMs", "total_duration_ms", "timedDurationMs", "timed_duration_ms"];

/// Clients whose Tokscale rows report reasoning separately from output
/// (`TOKSCALE_DISJOINT_REASONING_CLIENTS`).
const DISJOINT_REASONING_CLIENTS: &[&str] = &[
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
];

const TOKSCALE_CLIENT_ALIASES: &[(&str, &str)] = &[
    ("antigravity-cli", "antigravity"),
    ("antigravity-extension", "antigravity"),
    ("micode", "mimo"),
    ("micode-desktop", "mimo"),
    ("kilocode", "kilo"),
    ("devin-cli", "devin"),
    ("devin-desktop", "devin"),
    ("vibe", "mistral"),
];

const ANTIGRAVITY_MODEL_ALIASES: &[(&str, &str)] = &[
    ("gemini-flash-worker-agy", "gemini-4-hydrogen"),
    ("gemini-pro-orchestrator-neon", "gemini-4-neon"),
    ("gemini-pro-orchestrator-g1-pro", "gemini-4-argon"),
    ("gemini-pro-orchestrator-argon", "gemini-4-argon"),
    ("gemini-pro-orchestrator", "gemini-4-carbon"),
    ("model_placeholder_m669", "gemini-4-hydrogen"),
    ("model_placeholder_m537", "gemini-4-neon"),
    ("model_placeholder_m668", "gemini-4-argon"),
    ("model_placeholder_m681", "gemini-4-argon"),
    ("model_placeholder_m667", "gemini-4-carbon"),
    ("model_placeholder_m532", "gemini-4-neon"),
    ("model_placeholder_m533", "gemini-4-neon"),
    ("model_placeholder_m534", "gemini-4-neon"),
];

/// Token components for one client or model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Totals {
    pub tokens: u64,
    pub cost_usd: f64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub unpriced: u64,
}

impl Totals {
    fn add(&mut self, row: &RowValues) {
        self.tokens += row.tokens;
        self.cost_usd += row.cost;
        self.cache_read += row.cache_read;
        self.cache_write += row.cache_write;
        self.output += row.output;
        self.unpriced += row.unpriced;
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Session {
    pub client: String,
    pub session_id: String,
    pub title: String,
    /// Tokscale `workspaceKey` (empty when the scan did not resolve one).
    pub project_key: String,
    pub project_label: String,
    /// Absolute workspace path from the report's `workspaces` list.
    pub project_path: String,
    pub totals: Totals,
    pub message_count: u64,
    /// Per-model components; the model with the most tokens is the session's
    /// display model.
    pub models: BTreeMap<String, Totals>,
    /// Provider id → tokens (e.g. `anthropic`).
    pub providers: BTreeMap<String, u64>,
    pub first_active_ms: Option<i64>,
    pub last_active_ms: Option<i64>,
    /// Matched timed output for generation speed (`performance`).
    pub timed_output_tokens: u64,
    pub timed_duration_ms: u64,
    /// Replayed from the session archive: its source files are gone
    /// (`archived: true` upstream; presentation only, never persisted).
    pub archived: bool,
    /// Session metadata beyond accounting: latest model, reasoning effort,
    /// kind, native id, parent links, source device (`sessionMetadata.js`).
    pub meta: crate::sessions::SessionMeta,
}

impl Session {
    /// The model with the most tokens, ties broken by name.
    pub fn top_model(&self) -> Option<&str> {
        self.models.iter().max_by(|a, b| a.1.tokens.cmp(&b.1.tokens).then(b.0.cmp(a.0))).map(|(name, _)| name.as_str())
    }

    /// Output tokens per second over timed requests, when timing exists.
    pub fn output_rate(&self) -> Option<f64> {
        (self.timed_duration_ms > 0).then(|| self.timed_output_tokens as f64 * 1000.0 / self.timed_duration_ms as f64)
    }

    /// Cache-hit share of input, 0–100.
    pub fn cache_hit_percent(&self) -> Option<f64> {
        let b = TokenBreakdown::from_totals(&self.totals);
        let input = b.cache_read + b.cache_miss;
        (input > 0).then(|| b.cache_read as f64 / input as f64 * 100.0)
    }
}

/// One accounting period (Today, Month, All Time, …).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Period {
    pub totals: Totals,
    pub timed_output_tokens: u64,
    pub timed_duration_ms: u64,
    /// `timedTokens`: every token bucket of the messages that carried a
    /// duration (the TPM numerator).
    pub timed_tokens: u64,
    /// `modelThroughput`: the timing counters by model (live per-model rates).
    pub model_throughput: BTreeMap<String, Throughput>,
    /// `modelThroughput` absent: attribution unknown (stays unknown through
    /// merges, as upstream's `addPeriodInto`).
    pub model_throughput_unknown: bool,
    pub clients: BTreeMap<String, Totals>,
    pub models: BTreeMap<String, Totals>,
    pub client_models: BTreeMap<String, BTreeMap<String, Totals>>,
    pub sessions: BTreeMap<String, Session>,
}

/// `{ timedTokens, timedOutputTokens, timedDurationMs }` of one model.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Throughput {
    pub timed_tokens: u64,
    pub timed_output_tokens: u64,
    pub timed_duration_ms: u64,
}

impl Throughput {
    pub fn add(&mut self, o: &Throughput) {
        self.timed_tokens += o.timed_tokens;
        self.timed_output_tokens += o.timed_output_tokens;
        self.timed_duration_ms += o.timed_duration_ms;
    }
}

const TIMED_TOKEN_KEYS: &[&str] = &["timedTokens", "timed_tokens"];

/// `modelThroughput` as JSON (`{ model: { timedTokens, … } }`).
pub fn throughput_map_to_json(map: &BTreeMap<String, Throughput>) -> Value {
    Value::Object(
        map.iter()
            .map(|(k, c)| {
                (
                    k.clone(),
                    serde_json::json!({
                        "timedTokens": c.timed_tokens,
                        "timedOutputTokens": c.timed_output_tokens,
                        "timedDurationMs": c.timed_duration_ms,
                    }),
                )
            })
            .collect(),
    )
}

/// `normalizeModelThroughput`'s per-entry read: entries missing a counter
/// are skipped.
pub fn throughput_map_from_json(value: Option<&Value>) -> BTreeMap<String, Throughput> {
    let Some(map) = value.and_then(Value::as_object) else { return BTreeMap::new() };
    map.iter()
        .filter_map(|(k, c)| {
            let n = |f: &str| c.get(f).map(as_number).map(round_nonneg);
            Some((
                k.clone(),
                Throughput {
                    timed_tokens: n("timedTokens")?,
                    timed_output_tokens: n("timedOutputTokens")?,
                    timed_duration_ms: n("timedDurationMs")?,
                },
            ))
        })
        .collect()
}

impl Period {
    pub fn total_tokens(&self) -> u64 {
        self.totals.tokens
    }
}

struct RowValues {
    tokens: u64,
    cost: f64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    unpriced: u64,
}

fn as_number(value: &Value) -> f64 {
    match value {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Value::String(s) if !s.trim().is_empty() => {
            s.replace(['$', ','], "").trim().parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
        }
        _ => 0.0,
    }
}

fn first_number(obj: &Map<String, Value>, keys: &[&str]) -> f64 {
    keys.iter().filter_map(|k| obj.get(*k)).map(as_number).find(|v| *v != 0.0).unwrap_or(0.0)
}

fn first_string(obj: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| obj.get(*k))
        .map(js_string)
        .map(|s| s.trim().to_string())
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

/// `String(value || '')` for the JSON values Tokscale emits.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Number(n) if n.as_f64() != Some(0.0) => n.to_string(),
        Value::Bool(true) => "true".into(),
        _ => String::new(),
    }
}

fn round_nonneg(value: f64) -> u64 {
    value.max(0.0).round() as u64
}

fn token_value(obj: &Map<String, Value>) -> f64 {
    let direct = first_number(obj, TOKEN_KEYS);
    if direct != 0.0 {
        return direct;
    }
    TOKEN_COMPONENT_KEYS.iter().filter_map(|k| obj.get(*k)).map(as_number).sum()
}

fn has_disjoint_reasoning(client: Option<&str>) -> bool {
    client.and_then(normalize_tokscale_client_name).is_some_and(|c| DISJOINT_REASONING_CLIENTS.contains(&c.as_str()))
}

fn token_value_for_client(obj: &Map<String, Value>, client: Option<&str>) -> f64 {
    let base = token_value(obj);
    if !has_disjoint_reasoning(client) || first_number(obj, TOKEN_KEYS) != 0.0 {
        return base;
    }
    base + first_number(obj, REASONING_TOKEN_KEYS).max(0.0)
}

fn output_value_for_client(obj: &Map<String, Value>, client: Option<&str>) -> f64 {
    let output = first_number(obj, OUTPUT_TOKEN_KEYS).max(0.0);
    if has_disjoint_reasoning(client) { output + first_number(obj, REASONING_TOKEN_KEYS).max(0.0) } else { output }
}

fn normalize_tokscale_client_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    if raw.is_empty() {
        return None;
    }
    Some(TOKSCALE_CLIENT_ALIASES.iter().find(|(from, _)| *from == raw).map(|(_, to)| to.to_string()).unwrap_or(raw))
}

/// True when `raw` is `prefix` followed by optional separators and `suffix`
/// (the `/^a[\s_-]*b$/` patterns upstream).
fn joined(raw: &str, prefix: &str, suffix: &str) -> bool {
    raw.strip_prefix(prefix)
        .map(|rest| rest.trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-'))
        .is_some_and(|rest| rest == suffix)
}

fn contains_joined(raw: &str, prefix: &str, suffix: &str) -> bool {
    raw.match_indices(prefix).any(|(i, _)| {
        let rest = raw[i + prefix.len()..].trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-');
        rest.starts_with(suffix)
    })
}

fn has_word(raw: &str, word: &str) -> bool {
    raw.match_indices(word).any(|(i, _)| {
        let before = raw[..i].chars().next_back();
        let after = raw[i + word.len()..].chars().next();
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        boundary(before) && boundary(after)
    })
}

/// Canonical Token Monitor client id (`normalizeClientName`).
pub fn normalize_client_name(value: &str) -> Option<String> {
    let raw = normalize_tokscale_client_name(value)?;
    let r = raw.as_str();
    let id = if r.contains("claude") {
        "claude"
    } else if r.contains("codex") {
        "codex"
    } else if r.contains("hermes") {
        "hermes"
    } else if r == "goose" {
        "goose"
    } else if r.contains("gemini") {
        "gemini"
    } else if r.contains("cursor") {
        // Cursor merged into Grok (`catalog::MERGED_CLIENTS`).
        crate::catalog::merged_client_id("cursor")
    } else if r.contains("antigravity") {
        "antigravity"
    } else if r == "amp" {
        "amp"
    } else if r.contains("kimi") {
        "kimi"
    } else if r.contains("qwen") {
        "qwen"
    } else if r.contains("grok") {
        "grok"
    } else if r == "droid" {
        "droid"
    } else if r.contains("copilot") {
        "copilot"
    } else if r == "senpi" || joined(r, "omo", "native") || is_senpi_label(r) {
        "senpi"
    } else if r == "omp" || is_oh_my_pi(r) {
        "omp"
    } else if has_word(r, "pi") {
        "pi"
    } else if r.contains("zed") {
        "zed"
    } else if joined(r, "kilo", "code") {
        "kilo"
    } else if contains_joined(r, "command", "code") {
        "commandcode"
    } else if r.contains("micode") || r.contains("mimo") {
        "mimo"
    } else if r == "muse" || joined(r, "muse", "code") {
        "muse"
    } else if r.contains("zcode") {
        "zcode"
    } else if r.contains("kiro") {
        "kiro"
    } else if r.contains("codebuddy") {
        "codebuddy"
    } else if r.contains("workbuddy") {
        "workbuddy"
    } else if r.contains("proma") {
        "proma"
    } else if r == "catpaw" {
        "catpaw"
    } else if r == "qoder" {
        "qoder"
    } else if r.contains("qodercn") || r == "qoder-cn" || r == "qoder cn" {
        "qodercn"
    } else if r.contains("reasonix") {
        "reasonix"
    } else if contains_joined(r, "cherry", "studio") {
        "cherrystudio"
    } else if contains_joined(r, "lm", "studio") {
        "lmstudio"
    } else if r == "unsloth" || joined(r, "unsloth", "studio") || joined(r, "unsloth", "api") {
        "unsloth"
    } else if r.contains("dsh") {
        "dsh"
    } else if r.contains("devin") {
        "devin"
    } else if joined(r, "prime", "agent") {
        "prime-agent"
    } else if joined(r, "j", "code") {
        "jcode"
    } else if r == "fx" {
        "fx"
    } else if r == "mistral" || joined(r, "mistral", "vibe") {
        "mistral"
    } else if r == "mcode" || joined(r, "minimax", "code") {
        "mcode"
    } else if is_open_code_review(r) {
        "opencodereview"
    } else if r.contains("opencode") {
        "opencode"
    } else if ["openclaw", "clawd", "moltbot", "moldbot"].iter().any(|n| r.contains(n)) {
        "openclaw"
    } else {
        return slug(r);
    };
    Some(id.to_string())
}

fn is_senpi_label(r: &str) -> bool {
    // /^senpi(?:[\s_-]*\([^)]*\))?$/
    let Some(rest) = r.strip_prefix("senpi") else {
        return false;
    };
    let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-');
    rest.is_empty() || (rest.starts_with('(') && rest.ends_with(')') && !rest[1..rest.len() - 1].contains(')'))
}

fn is_oh_my_pi(r: &str) -> bool {
    r.strip_prefix("oh")
        .map(|s| s.trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-'))
        .is_some_and(|s| joined(s, "my", "pi"))
}

fn is_open_code_review(r: &str) -> bool {
    r.strip_prefix("open")
        .map(|s| s.trim_start_matches(|c: char| c.is_whitespace() || c == '_' || c == '-'))
        .is_some_and(|s| joined(s, "code", "review"))
}

fn slug(raw: &str) -> Option<String> {
    let mut out = String::with_capacity(raw.len());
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
    let trimmed = out.trim_matches('-');
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

fn detect_client(obj: &Map<String, Value>) -> Option<String> {
    let value = ["client", "clients", "source", "platform", "agent", "tool", "name"]
        .iter()
        .filter_map(|k| obj.get(*k))
        .map(js_string)
        .find(|s| !s.is_empty())?;
    normalize_client_name(&value)
}

fn normalize_model_for_client(value: &str, client: Option<&str>) -> Option<String> {
    let model = value.trim();
    let client_id = client.and_then(normalize_tokscale_client_name);
    let mapped = match client_id.as_deref() {
        Some("antigravity") => ANTIGRAVITY_MODEL_ALIASES
            .iter()
            .find(|(from, _)| from.eq_ignore_ascii_case(model))
            .map(|(_, to)| to.to_string())
            .unwrap_or_else(|| model.to_string()),
        Some("cursor" | "grok") if model.eq_ignore_ascii_case("auto") || model.eq_ignore_ascii_case("default") => {
            "cursor-auto".to_string()
        }
        _ => model.to_string(),
    };
    let normalized = mapped.trim().to_lowercase();
    if normalized.is_empty() {
        return None;
    }
    if normalize_client_name(client.unwrap_or_default()).as_deref() == Some("reasonix") {
        for prefix in ["deepseek/", "deepseek-flash/"] {
            if let Some(rest) = normalized.strip_prefix(prefix).filter(|r| !r.is_empty()) {
                return Some(rest.to_string());
            }
        }
    }
    Some(normalized)
}

/// `normalizeLatestModel`: a session's latest model, spelled like its
/// per-model keys (at most 256 characters).
pub fn normalize_latest_model(value: &str, client: &str) -> Option<String> {
    if value.len() > 256 {
        return None;
    }
    normalize_model_for_client(value, Some(client))
}

fn detect_model(obj: &Map<String, Value>, client: Option<&str>) -> Option<String> {
    let value = ["model", "modelName", "model_name", "deployment", "engine"]
        .iter()
        .filter_map(|k| obj.get(*k))
        .map(js_string)
        .find(|s| !s.is_empty())?;
    normalize_model_for_client(&value, client)
}

fn detect_session_id(obj: &Map<String, Value>) -> Option<String> {
    let id = first_string(obj, SESSION_ID_KEYS);
    (!id.is_empty()).then_some(id)
}

fn looks_like_usage_row(obj: &Map<String, Value>) -> bool {
    let client = detect_client(obj);
    if token_value_for_client(obj, client.as_deref()) == 0.0 && first_number(obj, COST_KEYS) == 0.0 {
        return false;
    }
    let truthy = |k: &str| obj.get(k).is_some_and(|v| !js_string(v).is_empty() || v.is_object() || v.is_array());
    ["client", "clients", "source", "platform", "agent", "tool", "model", "provider", "date", "name"]
        .iter()
        .any(|k| truthy(k))
        || detect_session_id(obj).is_some()
}

fn collect_usage_rows<'a>(node: &'a Value, rows: &mut Vec<&'a Map<String, Value>>) {
    match node {
        Value::Array(items) => items.iter().for_each(|item| collect_usage_rows(item, rows)),
        Value::Object(obj) if looks_like_usage_row(obj) => rows.push(obj),
        Value::Object(obj) => {
            obj.values().filter(|v| v.is_array() || v.is_object()).for_each(|v| collect_usage_rows(v, rows))
        }
        _ => {}
    }
}

fn timed_duration(obj: &Map<String, Value>) -> u64 {
    obj.get("performance")
        .and_then(Value::as_object)
        .map(|p| round_nonneg(first_number(p, TIMED_DURATION_KEYS)))
        .unwrap_or(0)
}

fn timed_output(obj: &Map<String, Value>, output: u64, duration: u64, client: Option<&str>) -> u64 {
    let Some(perf) = obj.get("performance").and_then(Value::as_object) else {
        return 0;
    };
    let Some(timed) = perf.get("timedOutputTokens").or_else(|| perf.get("timed_output_tokens")) else {
        return if duration > 0 { output } else { 0 };
    };
    let reasoning = if has_disjoint_reasoning(client) {
        perf.get("timedReasoningTokens")
            .or_else(|| perf.get("timed_reasoning_tokens"))
            .map(|v| round_nonneg(as_number(v)))
            .unwrap_or(0)
    } else {
        0
    };
    if duration == 0 { 0 } else { (round_nonneg(as_number(timed)) + reasoning).min(output) }
}

fn add_row(
    period: &mut Period,
    row: &Map<String, Value>,
    sessions: &BTreeMap<String, SessionMeta>,
    workspaces: &BTreeMap<String, String>,
) {
    let client = detect_client(row);
    let c = client.as_deref();
    let tokens = round_nonneg(token_value_for_client(row, c));
    let values = RowValues {
        tokens,
        cost: first_number(row, COST_KEYS),
        cache_read: round_nonneg(first_number(row, CACHE_READ_TOKEN_KEYS)),
        cache_write: round_nonneg(first_number(row, CACHE_WRITE_TOKEN_KEYS)),
        output: round_nonneg(output_value_for_client(row, c)),
        unpriced: round_nonneg(row.get("unpricedTokens").map(as_number).unwrap_or(0.0)).min(tokens),
    };
    let model = detect_model(row, c);
    let duration = timed_duration(row);
    period.totals.add(&values);
    let timed_out = timed_output(row, values.output, duration, c);
    let timed_tokens = row
        .get("performance")
        .and_then(Value::as_object)
        .map(|p| round_nonneg(first_number(p, TIMED_TOKEN_KEYS)))
        .unwrap_or(0);
    period.timed_duration_ms += duration;
    period.timed_output_tokens += timed_out;
    period.timed_tokens += timed_tokens;
    if let Some(model) = &model
        && duration > 0
    {
        period.model_throughput.entry(model.clone()).or_default().add(&Throughput {
            timed_tokens,
            timed_output_tokens: timed_out,
            timed_duration_ms: duration,
        });
    }

    if let Some(client) = &client
        && (values.tokens > 0 || values.cost > 0.0)
    {
        period.clients.entry(client.clone()).or_default().add(&values);
        if let Some(model) = &model {
            period.client_models.entry(client.clone()).or_default().entry(model.clone()).or_default().add(&values);
        }
    }
    if let Some(model) = &model
        && (values.tokens > 0 || values.cost > 0.0)
    {
        period.models.entry(model.clone()).or_default().add(&values);
    }

    if let (Some(client), Some(id)) = (&client, detect_session_id(row)) {
        let key = format!("{client}:{id}");
        let meta = sessions.get(&key);
        let session = period.sessions.entry(key).or_insert_with(|| Session {
            client: client.clone(),
            session_id: id,
            ..Default::default()
        });
        session.totals.add(&values);
        session.message_count += round_nonneg(first_number(row, MESSAGE_COUNT_KEYS));
        session.timed_duration_ms += duration;
        session.timed_output_tokens += timed_output(row, values.output, duration, c);
        if let Some(model) = &model {
            session.models.entry(model.clone()).or_default().add(&values);
        }
        let provider = first_string(row, &["provider"]).to_lowercase();
        if !provider.is_empty() && values.tokens > 0 {
            *session.providers.entry(provider).or_default() += values.tokens;
        }
        if session.project_key.is_empty() {
            session.project_key = first_string(row, &["workspaceKey", "projectId", "project_id"]);
            if let Some(path) = workspaces.get(&session.project_key) {
                session.project_path = path.clone();
            }
        }
        if session.project_label.is_empty() {
            session.project_label = first_string(row, &["workspaceLabel", "projectLabel", "project_label"]);
        }
        if let Some(meta) = meta {
            if session.title.is_empty() {
                session.title = meta.title.clone();
            }
            session.first_active_ms = match (session.first_active_ms, meta.first_active_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            session.last_active_ms = session.last_active_ms.max(meta.last_active_ms);
            // `applyTokscaleSessionMetadata`: a subagent / review names the
            // session that started it, in the same client's id space.
            if session.meta.parent_session_id.is_empty()
                && !meta.parent_session_id.is_empty()
                && meta.parent_session_id != session.session_id
            {
                session.meta.parent_session_id = meta.parent_session_id.clone();
            }
        }
    }
}

struct SessionMeta {
    title: String,
    first_active_ms: Option<i64>,
    last_active_ms: Option<i64>,
    parent_session_id: String,
}

/// `workspaceKey` → absolute path from the report's `workspaces` list.
fn workspace_paths(report: &Value) -> BTreeMap<String, String> {
    let Some(list) = report.get("workspaces").and_then(Value::as_array) else {
        return BTreeMap::new();
    };
    list.iter()
        .filter_map(Value::as_object)
        .filter_map(|w| {
            let key = first_string(w, &["workspaceKey"]);
            let path = first_string(w, &["path"]);
            (!key.is_empty() && !path.is_empty()).then_some((key, path))
        })
        .collect()
}

fn session_metadata(report: &Value) -> BTreeMap<String, SessionMeta> {
    let Some(list) = report.get("sessions").and_then(Value::as_array) else {
        return BTreeMap::new();
    };
    list.iter()
        .filter_map(Value::as_object)
        .filter_map(|s| {
            let client = detect_client(s)?;
            let id = detect_session_id(s)?;
            let meta = SessionMeta {
                title: first_string(s, &["title", "sessionTitle", "session_title"]),
                first_active_ms: s.get("firstActiveMs").and_then(Value::as_i64),
                last_active_ms: s.get("lastActiveMs").and_then(Value::as_i64),
                parent_session_id: first_string(s, &["parentSessionId", "parent_session_id"]),
            };
            Some((format!("{client}:{id}"), meta))
        })
        .collect()
}

/// Build a period from one Tokscale report (`{ entries, sessions, … }`).
pub fn period_from_report(report: &Value) -> Period {
    let mut period = Period::default();
    let meta = session_metadata(report);
    let workspaces = workspace_paths(report);
    for row in report_rows(report) {
        add_row(&mut period, row, &meta, &workspaces);
    }
    period
}

fn report_rows(report: &Value) -> Vec<&Map<String, Value>> {
    let mut rows = Vec::new();
    match report.get("entries") {
        Some(entries) => collect_usage_rows(entries, &mut rows),
        None => collect_usage_rows(report, &mut rows),
    }
    rows
}

/// Partition key for rows no client could be detected for
/// (`UNATTRIBUTED_USAGE_CLIENT`).
pub const UNATTRIBUTED_USAGE_CLIENT: &str = "__unattributed";

/// One report split by canonical client id, the `byClient` half of
/// `extractUsageBundleFromTokscale`. Merging the partitions yields
/// [`period_from_report`]. A report without usage rows is one empty
/// unattributed partition, as upstream.
pub fn partitions_from_report(report: &Value) -> BTreeMap<String, Period> {
    let meta = session_metadata(report);
    let workspaces = workspace_paths(report);
    let rows = report_rows(report);
    let mut partitions: BTreeMap<String, Period> = BTreeMap::new();
    if rows.is_empty() {
        partitions.insert(UNATTRIBUTED_USAGE_CLIENT.into(), Period::default());
        return partitions;
    }
    for row in rows {
        let key = detect_client(row).unwrap_or_else(|| UNATTRIBUTED_USAGE_CLIENT.into());
        add_row(partitions.entry(key).or_default(), row, &meta, &workspaces);
    }
    partitions
}

/// `periodHasUsage`: tokens, cost or any session row.
pub fn period_has_usage(period: Option<&Period>) -> bool {
    period.is_some_and(|p| p.totals.tokens > 0 || p.totals.cost_usd > 0.0 || !p.sessions.is_empty())
}

/// `mergePeriods`: the sum of several periods.
pub fn merge_periods<'a>(periods: impl IntoIterator<Item = &'a Period>) -> Period {
    let mut target = Period::default();
    for period in periods {
        target.add_period(period);
    }
    target
}

impl Totals {
    /// Component-wise sum (`addPeriodInto`'s numeric fields).
    pub fn add_totals(&mut self, other: &Totals) {
        self.tokens += other.tokens;
        self.cost_usd += other.cost_usd;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.unpriced += other.unpriced;
    }

    fn is_zero(&self) -> bool {
        self.tokens == 0 && self.cost_usd == 0.0
    }

    /// `max(0, base + fresh − anchor)` per component.
    fn delta(base: Option<&Totals>, fresh: Option<&Totals>, anchor: Option<&Totals>) -> Totals {
        let d = Totals::default();
        let (b, f, a) = (base.unwrap_or(&d), fresh.unwrap_or(&d), anchor.unwrap_or(&d));
        let n = |b: u64, f: u64, a: u64| (b + f).saturating_sub(a);
        Totals {
            tokens: n(b.tokens, f.tokens, a.tokens),
            cost_usd: (b.cost_usd + f.cost_usd - a.cost_usd).max(0.0),
            cache_read: n(b.cache_read, f.cache_read, a.cache_read),
            cache_write: n(b.cache_write, f.cache_write, a.cache_write),
            output: n(b.output, f.output, a.output),
            unpriced: n(b.unpriced, f.unpriced, a.unpriced),
        }
    }
}

fn first_nonempty(a: &str, b: &str) -> String {
    if a.is_empty() { b.to_string() } else { a.to_string() }
}

fn min_ms(a: Option<i64>, b: Option<i64>) -> Option<i64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    }
}

impl Session {
    /// Merge another observation of the same session (`addPeriodInto`).
    pub fn add_session(&mut self, other: &Session) {
        if self.client.is_empty() {
            self.client = other.client.clone();
        }
        if self.session_id.is_empty() {
            self.session_id = other.session_id.clone();
        }
        for (field, value) in [
            (&mut self.title, &other.title),
            (&mut self.project_key, &other.project_key),
            (&mut self.project_label, &other.project_label),
            (&mut self.project_path, &other.project_path),
        ] {
            if field.is_empty() {
                field.clone_from(value);
            }
        }
        self.totals.add_totals(&other.totals);
        self.message_count += other.message_count;
        for (model, totals) in &other.models {
            self.models.entry(model.clone()).or_default().add_totals(totals);
        }
        for (provider, tokens) in &other.providers {
            *self.providers.entry(provider.clone()).or_default() += tokens;
        }
        self.first_active_ms = min_ms(self.first_active_ms, other.first_active_ms);
        self.last_active_ms = self.last_active_ms.max(other.last_active_ms);
        self.timed_output_tokens += other.timed_output_tokens;
        self.timed_duration_ms += other.timed_duration_ms;
        self.meta.fill_from(&other.meta);
    }

    /// One session of [`apply_period_delta`]. Text fields keep the retained
    /// (base) value, start/last-active take the earliest/latest, numbers move
    /// by the Today delta; a model or provider withdrawn from Today with no
    /// earlier usage left is dropped (`removeWithdrawnSessionEntries`).
    fn delta(base: Option<&Session>, fresh: Option<&Session>, anchor: Option<&Session>) -> Session {
        if let (Some(base), None, None) = (base, fresh, anchor) {
            return base.clone();
        }
        let empty = Session::default();
        let (b, f, a) = (base.unwrap_or(&empty), fresh.unwrap_or(&empty), anchor.unwrap_or(&empty));
        let n = |b: u64, f: u64, a: u64| (b + f).saturating_sub(a);
        let text = |pick: fn(&Session) -> &String| {
            let value = first_nonempty(pick(b), pick(f));
            if value.is_empty() { pick(a).clone() } else { value }
        };
        let mut models = map_delta(&b.models, &f.models, &a.models, Totals::delta);
        let mut providers = map_delta(&b.providers, &f.providers, &a.providers, |b, f, a| {
            n(b.copied().unwrap_or(0), f.copied().unwrap_or(0), a.copied().unwrap_or(0))
        });
        if anchor.is_some() {
            models.retain(|id, t| {
                !(t.is_zero() && a.models.get(id).is_some_and(|x| x.tokens > 0) && !f.models.contains_key(id))
            });
            providers.retain(|id, t| {
                !(*t == 0 && a.providers.get(id).is_some_and(|x| *x > 0) && !f.providers.contains_key(id))
            });
        }
        Session {
            client: text(|s| &s.client),
            session_id: text(|s| &s.session_id),
            title: text(|s| &s.title),
            project_key: text(|s| &s.project_key),
            project_label: text(|s| &s.project_label),
            project_path: text(|s| &s.project_path),
            totals: Totals::delta(Some(&b.totals), Some(&f.totals), Some(&a.totals)),
            message_count: n(b.message_count, f.message_count, a.message_count),
            models,
            providers,
            first_active_ms: min_ms(b.first_active_ms, f.first_active_ms),
            last_active_ms: b.last_active_ms.max(f.last_active_ms),
            timed_output_tokens: n(b.timed_output_tokens, f.timed_output_tokens, a.timed_output_tokens),
            timed_duration_ms: n(b.timed_duration_ms, f.timed_duration_ms, a.timed_duration_ms),
            archived: false,
            meta: crate::sessions::SessionMeta::delta(&b.meta, &f.meta),
        }
    }
}

impl Period {
    /// Add every total, breakdown and session of `other` (`addPeriodInto`).
    pub fn add_period(&mut self, other: &Period) {
        self.totals.add_totals(&other.totals);
        self.timed_output_tokens += other.timed_output_tokens;
        self.timed_duration_ms += other.timed_duration_ms;
        self.timed_tokens += other.timed_tokens;
        if other.model_throughput_unknown {
            self.model_throughput_unknown = true;
            self.model_throughput.clear();
        }
        if !self.model_throughput_unknown {
            for (model, counters) in &other.model_throughput {
                self.model_throughput.entry(model.clone()).or_default().add(counters);
            }
        }
        for (client, totals) in &other.clients {
            self.clients.entry(client.clone()).or_default().add_totals(totals);
        }
        for (model, totals) in &other.models {
            self.models.entry(model.clone()).or_default().add_totals(totals);
        }
        for (client, models) in &other.client_models {
            let target = self.client_models.entry(client.clone()).or_default();
            for (model, totals) in models {
                target.entry(model.clone()).or_default().add_totals(totals);
            }
        }
        for (key, session) in &other.sessions {
            match self.sessions.get_mut(key) {
                Some(existing) => existing.add_session(session),
                None => {
                    self.sessions.insert(key.clone(), session.clone());
                }
            }
        }
    }
}

/// Union of keys; an entry only the base holds is reused as is.
fn map_delta<V: Clone>(
    base: &BTreeMap<String, V>,
    fresh: &BTreeMap<String, V>,
    anchor: &BTreeMap<String, V>,
    delta: impl Fn(Option<&V>, Option<&V>, Option<&V>) -> V,
) -> BTreeMap<String, V> {
    let mut out = base.clone();
    for key in fresh.keys().chain(anchor.keys()) {
        if out.contains_key(key) && !fresh.contains_key(key) && !anchor.contains_key(key) {
            continue;
        }
        let value = delta(base.get(key), fresh.get(key), anchor.get(key));
        out.insert(key.clone(), value);
    }
    out
}

/// `applyPeriodDelta`: the exact broader-period update from a fresh Today
/// scan. Usage written since the anchor's full scan belongs to Today and every
/// broader window at once, and session logs are append-only, so
/// `base + (freshToday − anchorToday)` is an identity, not an estimate. Only
/// valid on the anchor's own local day; callers run a full scan after that.
pub fn apply_period_delta(base: &Period, fresh_today: &Period, anchor_today: &Period) -> Period {
    let n = |b: u64, f: u64, a: u64| (b + f).saturating_sub(a);
    Period {
        totals: Totals::delta(Some(&base.totals), Some(&fresh_today.totals), Some(&anchor_today.totals)),
        timed_output_tokens: n(
            base.timed_output_tokens,
            fresh_today.timed_output_tokens,
            anchor_today.timed_output_tokens,
        ),
        timed_duration_ms: n(base.timed_duration_ms, fresh_today.timed_duration_ms, anchor_today.timed_duration_ms),
        timed_tokens: n(base.timed_tokens, fresh_today.timed_tokens, anchor_today.timed_tokens),
        model_throughput: map_delta(
            &base.model_throughput,
            &fresh_today.model_throughput,
            &anchor_today.model_throughput,
            |b, f, a| {
                let d = Throughput::default();
                let (b, f, a) = (b.unwrap_or(&d), f.unwrap_or(&d), a.unwrap_or(&d));
                Throughput {
                    timed_tokens: n(b.timed_tokens, f.timed_tokens, a.timed_tokens),
                    timed_output_tokens: n(b.timed_output_tokens, f.timed_output_tokens, a.timed_output_tokens),
                    timed_duration_ms: n(b.timed_duration_ms, f.timed_duration_ms, a.timed_duration_ms),
                }
            },
        ),
        model_throughput_unknown: base.model_throughput_unknown
            || fresh_today.model_throughput_unknown
            || anchor_today.model_throughput_unknown,
        clients: map_delta(&base.clients, &fresh_today.clients, &anchor_today.clients, Totals::delta),
        models: map_delta(&base.models, &fresh_today.models, &anchor_today.models, Totals::delta),
        client_models: map_delta(
            &base.client_models,
            &fresh_today.client_models,
            &anchor_today.client_models,
            |b, f, a| {
                let e = BTreeMap::new();
                map_delta(b.unwrap_or(&e), f.unwrap_or(&e), a.unwrap_or(&e), Totals::delta)
            },
        ),
        sessions: map_delta(&base.sessions, &fresh_today.sessions, &anchor_today.sessions, Session::delta),
    }
}

/// Cache hit / miss / output split for a detail row
/// (`fixedPeriodRanges.tokenComponentBreakdown`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenBreakdown {
    pub cache_read: u64,
    pub cache_miss: u64,
    pub output: u64,
    pub unclassified: u64,
}

impl TokenBreakdown {
    pub fn from_totals(t: &Totals) -> Self {
        let total = t.tokens;
        let unclassified = 0;
        let classified = total - unclassified;
        let cache_read = t.cache_read.min(classified);
        let output = t.output.min(classified - cache_read);
        let cache_miss = classified - cache_read - output;
        Self { cache_read, cache_miss, output, unclassified }
    }

    /// Percent shares of input (`toolDetails.tokenInputPercentages`).
    pub fn input_percentages(&self) -> (f64, f64) {
        let input = (self.cache_read + self.cache_miss) as f64;
        if input > 0.0 {
            (self.cache_read as f64 / input * 100.0, self.cache_miss as f64 / input * 100.0)
        } else {
            (0.0, 0.0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn aggregates_entries_by_client_and_model() {
        let report = json!({ "entries": [
            { "client": "claude", "sessionId": "s1", "model": "Claude-Opus", "input": 10, "output": 5,
              "cacheRead": 100, "cacheWrite": 1, "cost": 0.5 },
            { "client": "codex", "sessionId": "s2", "model": "gpt-5", "input": 4, "output": 2,
              "reasoning": 3, "cost": 0.25 },
        ], "sessions": [{ "client": "claude", "sessionId": "s1", "title": "Hi", "lastActiveMs": 5 }] });
        let p = period_from_report(&report);
        assert_eq!(p.clients["claude"].tokens, 116);
        // Codex reasoning is disjoint, so it joins both the total and output.
        assert_eq!(p.clients["codex"].tokens, 9);
        assert_eq!(p.clients["codex"].output, 5);
        assert_eq!(p.totals.tokens, 125);
        assert!(p.models.contains_key("claude-opus"));
        assert_eq!(p.sessions["claude:s1"].title, "Hi");
    }

    #[test]
    fn client_names_follow_upstream_rules() {
        let n = |s: &str| normalize_client_name(s).unwrap();
        assert_eq!(n("Claude Code"), "claude");
        assert_eq!(n("antigravity-cli"), "antigravity");
        assert_eq!(n("Oh My Pi"), "omp");
        assert_eq!(n("Senpi (OmO Native)"), "senpi");
        assert_eq!(n("pi"), "pi");
        assert_eq!(n("Kilo Code"), "kilo");
        assert_eq!(n("micode"), "mimo");
        assert_eq!(n("OpenCode Review"), "opencodereview");
        assert_eq!(n("Some New Tool!"), "some-new-tool");
    }

    fn row(client: &str, session: &str, model: &str, input: u64, output: u64, cost: f64, ts: i64) -> Value {
        json!({ "client": client, "sessionId": session, "model": model, "provider": "p",
                "input": input, "output": output, "cacheRead": input * 2, "cost": cost,
                "messageCount": 1, "lastActiveMs": ts })
    }

    fn report(rows: &[Value]) -> Value {
        json!({ "entries": rows })
    }

    #[test]
    fn partitions_merge_back_to_the_report_period() {
        let r = report(&[
            row("claude", "a", "opus", 10, 2, 0.5, 1),
            row("codex", "b", "gpt-5", 4, 1, 0.25, 2),
            row("claude", "a", "sonnet", 3, 1, 0.1, 3),
            json!({ "model": "x", "input": 7 }),
        ]);
        let parts = partitions_from_report(&r);
        assert_eq!(parts.keys().collect::<Vec<_>>(), ["__unattributed", "claude", "codex"]);
        assert_eq!(merge_periods(parts.values()), period_from_report(&r));
        let empty = partitions_from_report(&json!({ "entries": [] }));
        assert!(!period_has_usage(empty.get(UNATTRIBUTED_USAGE_CLIENT)));
    }

    /// Appending to a session log: base + (fresh − anchor) equals a fresh
    /// scan of the broader window.
    #[test]
    fn delta_equals_a_fresh_broader_scan() {
        let old = [row("claude", "old", "opus", 100, 10, 1.0, 1), row("codex", "c", "gpt-5", 50, 5, 0.5, 1)];
        let today_v1 = [row("claude", "t", "opus", 10, 1, 0.1, 5)];
        let today_v2 = [
            row("claude", "t", "opus", 10, 1, 0.1, 5),
            row("claude", "t", "sonnet", 6, 2, 0.2, 6),
            row("gemini", "g", "gemini-3", 9, 3, 0.3, 7),
        ];
        let anchor_today = period_from_report(&report(&today_v1));
        let anchor_month = period_from_report(&report(&[&old[..], &today_v1[..]].concat()));
        let fresh_today = merge_periods(partitions_from_report(&report(&today_v2)).values());
        let delta = apply_period_delta(&anchor_month, &fresh_today, &anchor_today);
        let expected = period_from_report(&report(&[&old[..], &today_v2[..]].concat()));
        assert_eq!(delta.totals.tokens, expected.totals.tokens);
        assert!((delta.totals.cost_usd - expected.totals.cost_usd).abs() < 1e-9);
        assert_eq!(delta.clients.keys().collect::<Vec<_>>(), expected.clients.keys().collect::<Vec<_>>());
        for (k, v) in &expected.clients {
            assert_eq!(delta.clients[k].tokens, v.tokens, "{k}");
        }
        assert_eq!(delta.sessions["claude:t"].models.len(), 2);
        assert_eq!(delta.sessions["claude:t"].totals.tokens, expected.sessions["claude:t"].totals.tokens);
        assert_eq!(delta.sessions["claude:t"].last_active_ms, expected.sessions["claude:t"].last_active_ms);
        assert_eq!(delta.sessions["claude:old"], anchor_month.sessions["claude:old"]);
        assert_eq!(delta.client_models["claude"]["sonnet"].tokens, expected.client_models["claude"]["sonnet"].tokens);
    }

    #[test]
    fn delta_drops_withdrawn_session_models_and_clamps_at_zero() {
        let anchor_today = period_from_report(&report(&[row("claude", "t", "opus", 10, 1, 0.1, 5)]));
        let fresh = period_from_report(&report(&[row("claude", "t", "sonnet", 4, 1, 0.1, 6)]));
        let d = apply_period_delta(&anchor_today, &fresh, &anchor_today);
        let s = &d.sessions["claude:t"];
        assert!(!s.models.contains_key("opus"));
        assert!(s.models.contains_key("sonnet"));
        assert_eq!(d.totals.tokens, fresh.totals.tokens);
        let shrunk = apply_period_delta(&Period::default(), &Period::default(), &anchor_today);
        assert_eq!(shrunk.totals.tokens, 0);
    }

    #[test]
    fn breakdown_closes_over_total() {
        let t = Totals { tokens: 100, cache_read: 70, output: 10, ..Default::default() };
        let b = TokenBreakdown::from_totals(&t);
        assert_eq!((b.cache_read, b.cache_miss, b.output), (70, 20, 10));
    }
}
