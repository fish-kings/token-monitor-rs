//! Daily usage history (upstream `src/shared/history.js`) and the Trends
//! presentation rules built on it (`usageCharts.selectPreviewSeries`,
//! `patchTodayBar`, `homeOverview.activityStatsForPeriod`, the compact token
//! and active-duration formats).
//!
//! History comes from `tokscale graph`: one contribution per local calendar
//! day with per-client/model rows. Day keys are plain `YYYY-MM-DD` strings in
//! the scanner's bucket time zone; all calendar arithmetic here works on those
//! keys and never reads the wall clock, so callers pass `today_key`.
//!
//! A row's `tokenComponentSummary` (written by the daily history archive)
//! replaces the per-row cache/output split (`applyComponentSummary`), so
//! History-derived ranges keep an exact breakdown.
//!
//! Left out for now: the multi-device `mergeHistories` (Hub, M6).

use std::collections::{BTreeMap, BTreeSet};

/// A History breakdown (`perClient` / `perModel`) in insertion order, like
/// upstream's plain objects (the first contribution that names a client or
/// model places it).
pub type BucketMap = indexmap::IndexMap<String, Bucket>;

use serde_json::{Map, Value};

use crate::PeriodKind;

/// Upstream `DEFAULT_CAP_DAYS`: the rolling `daily` tier length.
pub const DEFAULT_CAP_DAYS: i64 = 370;
/// `historyPreview` defaults.
pub const PREVIEW_DAILY_DAYS: usize = 30;
pub const PREVIEW_MONTHLY_MONTHS: usize = 12;
/// `usageCharts.TREND_WINDOW_DAYS`
pub const TREND_WINDOW_DAYS: i64 = 7;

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
    ("model_placeholder_m535", "gemini-4-neon"),
    ("model_placeholder_m525", "gemini-4-hydrogen"),
    ("model_placeholder_m526", "gemini-4-hydrogen"),
    ("model_placeholder_m527", "gemini-4-hydrogen"),
    ("model_placeholder_m528", "gemini-4-hydrogen"),
    ("model_placeholder_m427", "gemini-4-carbon"),
    ("model_placeholder_m437", "gemini-4-carbon"),
    ("model_placeholder_m438", "gemini-4-carbon"),
    ("model_placeholder_m417", "gemini-4-argon"),
    ("model_placeholder_m418", "gemini-4-argon"),
    ("model_placeholder_m419", "gemini-4-argon"),
];

/// `TOKSCALE_DISJOINT_REASONING_CLIENTS`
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

const REASONIX_CLIENT: &str = "reasonix";

// ------------------------------------------------------------------ model

/// One client's or model's share of a day or month.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Bucket {
    pub tokens: u64,
    pub cost: f64,
    /// Messages (clients only; models leave it 0).
    pub messages: u64,
    pub unpriced: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// `unclassifiedTokens`: tokens whose input/output split is unknown.
    pub unclassified: u64,
}

impl Bucket {
    fn add(&mut self, other: &Bucket) {
        self.tokens += other.tokens;
        self.cost += other.cost;
        self.messages += other.messages;
        self.unpriced += other.unpriced;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.unclassified += other.unclassified;
    }
}

/// One local calendar day (a parsed `contributions[]` row).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Day {
    /// `YYYY-MM-DD`
    pub date: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub messages: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    /// `unclassifiedTokens`; `tokenComponentsAvailable` is `unclassified == 0`.
    pub unclassified: u64,
    pub active_time_ms: u64,
    pub per_client: BucketMap,
    pub per_model: BucketMap,
    /// 0–4 heatmap buckets against the window's max (`computeIntensities`).
    pub token_intensity: u8,
    pub cost_intensity: u8,
}

/// `timeMetrics` of a graph run.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TimeMetrics {
    pub total_active_time_ms: u64,
    pub longest_continuous_ms: u64,
    pub max_concurrent_sessions: u64,
    pub session_count: u64,
}

/// `parseGraphResult` output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Graph {
    pub contributions: Vec<Day>,
    pub time_metrics: Option<TimeMetrics>,
}

/// `compactDailyTotals` row: full-history day totals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DayTotal {
    pub date: String,
    pub tokens: u64,
    pub cost: f64,
    pub active_time_ms: u64,
}

/// `monthlyRollup` row.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Month {
    /// `YYYY-MM`
    pub month: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub active_time_ms: u64,
    pub per_client: BucketMap,
    pub per_model: BucketMap,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Summary {
    pub total_tokens: u64,
    pub total_cost: f64,
    pub unpriced: u64,
    pub active_days: u64,
    pub current_streak: u64,
    pub longest_streak: u64,
    pub peak_day_tokens: u64,
    pub favorite_model: String,
    pub messages: u64,
    pub active_time_ms: u64,
    pub time_metrics: Option<TimeMetrics>,
}

/// `normalizeHistory` output: the rolling daily tier, lifetime day totals,
/// months and the lifetime summary.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    pub daily: Vec<Day>,
    pub daily_totals: Vec<DayTotal>,
    pub monthly: Vec<Month>,
    pub summary: Summary,
}

// ------------------------------------------------------------------ parsing

/// `num()`: finite numbers, and numeric strings with `$`/`,` stripped.
fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            s.replace(['$', ','], "").trim().parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
        }
        _ => 0.0,
    }
}

fn first_num(obj: &Map<String, Value>, keys: &[&str]) -> f64 {
    num(keys.iter().find_map(|k| obj.get(*k).filter(|v| !v.is_null())))
}

fn count(value: f64) -> u64 {
    value.max(0.0).round() as u64
}

/// `normalizeTokscaleClientName`
pub fn normalize_tokscale_client_name(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    if raw.is_empty() {
        return None;
    }
    let id = TOKSCALE_CLIENT_ALIASES.iter().find(|(from, _)| *from == raw).map(|(_, to)| to.to_string()).unwrap_or(raw);
    // Cursor merged into Grok (`catalog::MERGED_CLIENTS`).
    Some(crate::catalog::merged_client_id(&id).to_string())
}

/// `normalizeTokscaleModelNameForClient`
pub fn normalize_model_for_client(value: &str, client: &str) -> String {
    let model = value.trim();
    match normalize_tokscale_client_name(client).as_deref() {
        Some("antigravity") => ANTIGRAVITY_MODEL_ALIASES
            .iter()
            .find(|(from, _)| from.eq_ignore_ascii_case(model))
            .map(|(_, to)| to.to_string())
            .unwrap_or_else(|| model.to_string()),
        // Cursor rows arrive here already merged into Grok.
        Some("cursor" | "grok") if model.eq_ignore_ascii_case("auto") || model.eq_ignore_ascii_case("default") => {
            "cursor-auto".into()
        }
        _ => model.to_string(),
    }
}

fn has_disjoint_reasoning(client: &str) -> bool {
    normalize_tokscale_client_name(client).is_some_and(|c| DISJOINT_REASONING_CLIENTS.contains(&c.as_str()))
}

/// `sumTokens` (public for the daily history archive).
pub fn sum_tokens(breakdown: Option<&Map<String, Value>>, client: &str) -> f64 {
    let Some(b) = breakdown else { return 0.0 };
    let reasoning = if has_disjoint_reasoning(client) { num(b.get("reasoning")) } else { 0.0 };
    num(b.get("input")) + num(b.get("output")) + num(b.get("cacheRead")) + num(b.get("cacheWrite")) + reasoning
}

/// `sumOutputTokens`
pub fn sum_output(breakdown: Option<&Map<String, Value>>, client: &str) -> f64 {
    let Some(b) = breakdown else { return 0.0 };
    let reasoning = if has_disjoint_reasoning(client) { num(b.get("reasoning")) } else { 0.0 };
    num(b.get("output")) + reasoning
}

fn js_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn time_metrics(value: Option<&Value>) -> Option<TimeMetrics> {
    let obj = value?.as_object()?;
    Some(TimeMetrics {
        total_active_time_ms: count(first_num(obj, &["totalActiveTimeMs", "total_active_time_ms"])),
        longest_continuous_ms: count(first_num(obj, &["longestContinuousMs", "longest_continuous_ms"])),
        max_concurrent_sessions: count(first_num(obj, &["maxConcurrentSessions", "max_concurrent_sessions"])),
        session_count: count(first_num(obj, &["sessionCount", "session_count"])),
    })
}

/// `parseGraphResult`: fold `tokscale graph` JSON into days whose totals
/// always equal the sum of their per-client and per-model stacks.
pub fn parse_graph(raw: &Value) -> Graph {
    let mut contributions = Vec::new();
    let rows = raw.get("contributions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    for row in rows {
        let Some(row) = row.as_object() else { continue };
        let date: String = js_string(row.get("date")).chars().take(10).collect();
        if date.is_empty() {
            continue;
        }
        let mut day = Day { date, ..Default::default() };
        let clients = row.get("clients").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        for c in clients {
            let Some(c) = c.as_object() else { continue };
            let client =
                normalize_tokscale_client_name(&js_string(c.get("client"))).unwrap_or_else(|| "unknown".into());
            let raw_model = ["modelId", "model", "model_id"]
                .iter()
                .map(|k| js_string(c.get(*k)))
                .find(|s| !s.is_empty())
                .unwrap_or_else(|| "unknown".into());
            let model = normalize_model_for_client(&raw_model, &client);
            let tokens_obj = c.get("tokens").and_then(Value::as_object);
            let tokens = count(sum_tokens(tokens_obj, &client));
            let unpriced = tokens.min(count(num(c.get("unpricedTokens"))));
            let bucket = Bucket {
                tokens,
                cost: num(c.get("cost")),
                // Reasonix's `messages` are provider requests, not user turns.
                messages: if client == REASONIX_CLIENT { 0 } else { count(num(c.get("messages"))) },
                unpriced,
                cache_read: count(tokens_obj.map(|t| first_num(t, &["cacheRead", "cache_read"])).unwrap_or(0.0)),
                cache_write: count(tokens_obj.map(|t| first_num(t, &["cacheWrite", "cache_write"])).unwrap_or(0.0)),
                output: count(sum_output(tokens_obj, &client)),
                unclassified: tokens.min(count(
                    match ["unclassifiedTokens", "unclassified_tokens"].iter().find_map(|k| c.get(*k)) {
                        Some(explicit) => num(Some(explicit)),
                        None if tokens > 0 && c.get("tokenComponentsAvailable") == Some(&Value::Bool(false)) => {
                            tokens as f64
                        }
                        None => 0.0,
                    },
                )),
            };
            day.tokens += bucket.tokens;
            day.cost += bucket.cost;
            day.unpriced += bucket.unpriced;
            day.messages += bucket.messages;
            day.cache_read += bucket.cache_read;
            day.cache_write += bucket.cache_write;
            day.output += bucket.output;
            day.unclassified += bucket.unclassified;
            day.per_client.entry(client).or_default().add(&bucket);
            let model_bucket = Bucket { messages: 0, ..bucket };
            day.per_model.entry(model).or_default().add(&model_bucket);
        }
        let summary = normalize_model_component_summary(row.get("tokenComponentSummary"), clients);
        if let Some(applied) = apply_component_summary(summary.as_ref(), &day) {
            applied.apply(&mut day);
        }
        day.active_time_ms = count(first_num(row, &["activeTimeMs", "active_time_ms"]));
        contributions.push(day);
    }
    let metrics = time_metrics(raw.get("timeMetrics").or_else(|| raw.get("time_metrics")));
    Graph { contributions, time_metrics: metrics }
}

// ------------------------------------------------------------------ component summary

/// One resolved component split (`componentValues`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Components {
    cache_read: u64,
    cache_write: u64,
    output: u64,
    unclassified: u64,
}

fn component_values(value: Option<&Value>, total: u64, exact: bool) -> Option<Components> {
    let obj = value.and_then(Value::as_object);
    let get = |k: &str| obj.map(|o| num(o.get(k))).unwrap_or(0.0).max(0.0);
    let (cache_read, cache_write, output) = (get("cacheReadTokens"), get("cacheWriteTokens"), get("outputTokens"));
    let total = total as f64;
    if cache_read + cache_write + output > total {
        return None;
    }
    let remainder = total - cache_read - cache_write - output;
    let explicit = obj.and_then(|o| o.get("unclassifiedTokens")).filter(|v| !v.is_null());
    let unclassified = remainder.min(match explicit {
        Some(v) => num(Some(v)).max(0.0),
        None if exact => 0.0,
        None => remainder.max(0.0),
    });
    Some(Components {
        cache_read: count(cache_read),
        cache_write: count(cache_write),
        output: count(output),
        unclassified: count(unclassified),
    })
}

struct AppliedSummary {
    totals: Components,
    clients: BTreeMap<String, Components>,
    models: BTreeMap<String, Components>,
}

impl AppliedSummary {
    fn apply(self, day: &mut Day) {
        let set = |b: &mut Bucket, c: &Components| {
            b.cache_read = c.cache_read;
            b.cache_write = c.cache_write;
            b.output = c.output;
            b.unclassified = c.unclassified;
        };
        day.cache_read = self.totals.cache_read;
        day.cache_write = self.totals.cache_write;
        day.output = self.totals.output;
        day.unclassified = self.totals.unclassified;
        for (k, b) in day.per_client.iter_mut() {
            set(b, &self.clients[k]);
        }
        for (k, b) in day.per_model.iter_mut() {
            set(b, &self.models[k]);
        }
    }
}

/// `applyComponentSummary`: `None` when the summary does not fit the day.
fn apply_component_summary(summary: Option<&Value>, day: &Day) -> Option<AppliedSummary> {
    let summary = summary?.as_object()?;
    let exact = summary.get("tokenComponentsAvailable") == Some(&Value::Bool(true));
    let totals = component_values(Some(&Value::Object(summary.clone())), day.tokens, exact)?;
    let map = |key: &str, buckets: &BucketMap| -> Option<BTreeMap<String, Components>> {
        let source = summary.get(key).and_then(Value::as_object);
        buckets
            .iter()
            .map(|(k, b)| Some((k.clone(), component_values(source.and_then(|s| s.get(k)), b.tokens, exact)?)))
            .collect()
    };
    Some(AppliedSummary {
        totals,
        clients: map("perClient", &day.per_client)?,
        models: map("perModel", &day.per_model)?,
    })
}

/// `normalizeTokscaleModelComponentSummary`: rename `perModel` keys the
/// way rows' models are canonicalised; ambiguous renames drop the summary.
pub fn normalize_model_component_summary(summary: Option<&Value>, rows: &[Value]) -> Option<Value> {
    let summary = summary?;
    let Some(per_model) = summary.get("perModel").and_then(Value::as_object) else {
        return Some(summary.clone());
    };
    let mut renames: BTreeMap<String, String> = BTreeMap::new();
    for row in rows {
        let raw = ["modelId", "model", "model_id"]
            .iter()
            .map(|k| js_string(row.get(*k)))
            .find(|s| !s.is_empty())
            .unwrap_or_else(|| "unknown".into());
        let canonical = normalize_model_for_client(&raw, &js_string(row.get("client")));
        if renames.get(&raw).is_some_and(|c| *c != canonical) {
            return None;
        }
        renames.insert(raw, canonical);
    }
    if renames.iter().all(|(a, b)| a == b) {
        return Some(summary.clone());
    }
    let mut out: Map<String, Value> = Map::new();
    for (model, components) in per_model {
        let key = renames.get(model).cloned().unwrap_or_else(|| model.clone());
        let merged = match out.get(&key) {
            Some(prev) => {
                let f = |k: &str| num(prev.get(k)) + num(components.get(k));
                serde_json::json!({
                    "cacheReadTokens": f("cacheReadTokens"),
                    "cacheWriteTokens": f("cacheWriteTokens"),
                    "outputTokens": f("outputTokens"),
                    "unclassifiedTokens": f("unclassifiedTokens"),
                })
            }
            None => components.clone(),
        };
        out.insert(key, merged);
    }
    let mut next = summary.as_object().cloned().unwrap_or_default();
    next.insert("perModel".into(), Value::Object(out));
    Some(Value::Object(next))
}

// ------------------------------------------------------------------ calendar keys

/// Days since 1970-01-01 for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

fn parse_day_key(key: &str) -> Option<(i64, i64, i64)> {
    let b = key.as_bytes();
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    Some((key[0..4].parse().ok()?, key[5..7].parse().ok()?, key[8..10].parse().ok()?))
}

/// `dayKeyAddDays`
pub fn day_key_add_days(key: &str, delta: i64) -> String {
    let Some((y, m, d)) = parse_day_key(key) else {
        return key.to_string();
    };
    let (y, m, d) = civil_from_days(days_from_civil(y, m, d) + delta);
    format!("{y:04}-{m:02}-{d:02}")
}

fn is_day_key(key: &str) -> bool {
    key.len() == 10 && parse_day_key(key).is_some()
}

// ------------------------------------------------------------------ history

fn intensity_bucket(value: f64, max: f64) -> u8 {
    if max <= 0.0 {
        return 0;
    }
    let ratio = value / max;
    if ratio >= 0.75 {
        4
    } else if ratio >= 0.5 {
        3
    } else if ratio >= 0.25 {
        2
    } else if ratio > 0.0 {
        1
    } else {
        0
    }
}

/// `computeIntensities`
pub fn compute_intensities(days: &mut [Day]) {
    let max_tokens = days.iter().map(|d| d.tokens).max().unwrap_or(0) as f64;
    let max_cost = days.iter().map(|d| d.cost).fold(0.0, f64::max);
    for d in days {
        d.token_intensity = intensity_bucket(d.tokens as f64, max_tokens);
        d.cost_intensity = intensity_bucket(d.cost, max_cost);
    }
}

/// `computeStreaks`: (current streak ending at `today_key`, longest run).
pub fn compute_streaks<'a>(active_dates: impl IntoIterator<Item = (&'a str, u64)>, today_key: &str) -> (u64, u64) {
    let active: BTreeSet<String> =
        active_dates.into_iter().filter(|(_, tokens)| *tokens > 0).map(|(d, _)| d.chars().take(10).collect()).collect();
    let mut current = 0;
    let mut cursor = today_key.chars().take(10).collect::<String>();
    while active.contains(&cursor) {
        current += 1;
        cursor = day_key_add_days(&cursor, -1);
    }
    let (mut longest, mut run) = (0, 0);
    let mut prev: Option<&String> = None;
    for key in &active {
        run = if prev.is_some_and(|p| *key == day_key_add_days(p, 1)) { run + 1 } else { 1 };
        longest = longest.max(run);
        prev = Some(key);
    }
    (current, longest)
}

/// `compactDailyTotals`
fn compact_daily_totals(days: &[Day]) -> Vec<DayTotal> {
    let mut by_date: BTreeMap<String, DayTotal> = BTreeMap::new();
    for day in days {
        let t = by_date
            .entry(day.date.clone())
            .or_insert_with(|| DayTotal { date: day.date.clone(), ..Default::default() });
        t.tokens += day.tokens;
        t.cost += day.cost;
        t.active_time_ms += day.active_time_ms;
    }
    by_date.into_values().collect()
}

/// `monthlyRollup`
pub fn monthly_rollup(days: &[Day]) -> Vec<Month> {
    let mut by_month: BTreeMap<String, Month> = BTreeMap::new();
    for d in days {
        let month: String = d.date.chars().take(7).collect();
        if month.len() != 7 {
            continue;
        }
        let m = by_month.entry(month.clone()).or_insert_with(|| Month { month, ..Default::default() });
        m.tokens += d.tokens;
        m.cost += d.cost;
        m.unpriced += d.unpriced;
        m.active_time_ms += d.active_time_ms;
        for (k, v) in &d.per_client {
            m.per_client.entry(k.clone()).or_default().add(v);
        }
        for (k, v) in &d.per_model {
            m.per_model.entry(k.clone()).or_default().add(v);
        }
    }
    by_month.into_values().collect()
}

fn favorite_model(days: &[Day]) -> String {
    let mut totals: BTreeMap<&str, u64> = BTreeMap::new();
    for d in days {
        for (model, v) in &d.per_model {
            *totals.entry(model).or_default() += v.tokens;
        }
    }
    // First strictly-largest in key order (JS object insertion order is close
    // enough: ties are vanishingly rare on real data).
    let mut best = ("", 0u64);
    let mut found = false;
    for (model, tokens) in totals {
        if !found || tokens > best.1 {
            best = (model, tokens);
            found = true;
        }
    }
    best.0.to_string()
}

/// `normalizeHistory`: the rolling `daily` tier is capped to `cap_days`
/// ending at `today_key`; months and the summary use the full set.
pub fn normalize_history(graph: &Graph, today_key: &str, cap_days: i64) -> History {
    let mut full = graph.contributions.clone();
    full.sort_by(|a, b| a.date.cmp(&b.date));
    let daily_totals = compact_daily_totals(&full);

    let mut daily: Vec<Day> = if cap_days <= 0 {
        Vec::new()
    } else {
        let start = day_key_add_days(today_key, -(cap_days - 1));
        full.iter().filter(|d| d.date.as_str() >= start.as_str() && d.date.as_str() <= today_key).cloned().collect()
    };
    compute_intensities(&mut daily);

    let monthly = monthly_rollup(&full);
    let (current_streak, longest_streak) =
        compute_streaks(daily_totals.iter().map(|d| (d.date.as_str(), d.tokens)), today_key);
    let active_time_ms = match graph.time_metrics {
        Some(m) => m.total_active_time_ms,
        None => daily_totals.iter().map(|d| d.active_time_ms).sum(),
    };
    let summary = Summary {
        total_tokens: full.iter().map(|d| d.tokens).sum(),
        total_cost: full.iter().map(|d| d.cost).sum(),
        unpriced: full.iter().map(|d| d.unpriced.min(d.tokens)).sum(),
        active_days: daily_totals.iter().filter(|d| d.tokens > 0).count() as u64,
        current_streak,
        longest_streak,
        peak_day_tokens: daily_totals.iter().map(|d| d.tokens).max().unwrap_or(0),
        favorite_model: favorite_model(&full),
        messages: full.iter().map(|d| d.messages).sum(),
        active_time_ms,
        time_metrics: graph.time_metrics,
    };
    History { daily, daily_totals, monthly, summary }
}

// ------------------------------------------------------------------ Trends

/// One bar of the Trends sparkline.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendPoint {
    /// `YYYY-MM-DD`, or `YYYY-MM` for monthly bars.
    pub key: String,
    pub tokens: u64,
}

/// What the Trends chart shows for a period tab.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendSeries {
    pub points: Vec<TrendPoint>,
    /// Bars are months (`labelKey === 'month'`).
    pub monthly: bool,
}

impl TrendSeries {
    /// `trends.range.*`
    pub fn range_label(period: PeriodKind) -> String {
        let (key, english) = match period {
            PeriodKind::Today => ("trends.range.week", "Last 7 days"),
            PeriodKind::Month => ("trends.range.month", "This month"),
            // A fixed range keeps the long-range monthly context (`renderTrends`).
            _ => ("trends.range.year", "By month"),
        };
        crate::l10n::tr(key, english, &[])
    }
}

/// `historyPreview(...).daily`: the last 30 rows of the daily tier.
fn preview_daily(history: &History) -> &[Day] {
    let n = history.daily.len();
    &history.daily[n.saturating_sub(PREVIEW_DAILY_DAYS)..]
}

/// `selectPreviewSeries` + `patchTodayBar` (DAY tab): Today shows the seven
/// local calendar days ending `today_key` with today's bar taken from the live
/// period total; Month the days of the latest month in the preview; All Time
/// the last twelve months.
pub fn trend_series(history: &History, period: PeriodKind, today_key: &str, today_total: u64) -> TrendSeries {
    let daily = preview_daily(history);
    match period {
        // Fixed ranges keep the established monthly view (`renderTrends`).
        PeriodKind::AllTime | PeriodKind::Yesterday | PeriodKind::Week | PeriodKind::Last7 | PeriodKind::Last30 => {
            let n = history.monthly.len();
            let points = history.monthly[n.saturating_sub(PREVIEW_MONTHLY_MONTHS)..]
                .iter()
                .map(|m| TrendPoint { key: m.month.clone(), tokens: m.tokens })
                .collect();
            TrendSeries { points, monthly: true }
        }
        PeriodKind::Month => {
            let latest: String = daily.last().map(|d| d.date.chars().take(7).collect()).unwrap_or_default();
            let points = daily
                .iter()
                .filter(|d| d.date.get(0..7) == Some(latest.as_str()))
                .map(|d| TrendPoint { key: d.date.clone(), tokens: d.tokens })
                .collect();
            TrendSeries { points, monthly: false }
        }
        PeriodKind::Today => {
            let last7 = &daily[daily.len().saturating_sub(7)..];
            TrendSeries { points: patch_today_bar(last7, today_total, today_key), monthly: false }
        }
    }
}

/// `patchTodayBar`: history omits zero-usage days, so the rolling window is
/// rebuilt from calendar dates with today's live total patched in.
pub fn patch_today_bar(days: &[Day], today_total: u64, today_key: &str) -> Vec<TrendPoint> {
    if days.is_empty() && today_total == 0 {
        return Vec::new();
    }
    let by_date: BTreeMap<&str, u64> =
        days.iter().filter(|d| is_day_key(&d.date)).map(|d| (d.date.as_str(), d.tokens)).collect();
    (-(TREND_WINDOW_DAYS - 1)..=0)
        .map(|offset| {
            let key = day_key_add_days(today_key, offset);
            let tokens = if key == today_key { today_total } else { by_date.get(key.as_str()).copied().unwrap_or(0) };
            TrendPoint { key, tokens }
        })
        .collect()
}

/// The four Trends stat cards.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ActivityStats {
    pub active_days: u64,
    pub current_streak: u64,
    pub active_time_ms: u64,
    pub peak_day_tokens: u64,
}

/// `homeOverview.activityStatsForPeriod`: active days and the streak are
/// lifetime; active time and the peak day follow the period tab.
pub fn activity_stats(history: &History, period: PeriodKind, today_key: &str) -> ActivityStats {
    let s = &history.summary;
    let (active_time_ms, peak_day_tokens) = match period {
        PeriodKind::AllTime => (s.active_time_ms, s.peak_day_tokens),
        _ => {
            let month = today_key.get(0..7).unwrap_or("");
            let selected = preview_daily(history).iter().filter(|d| match period {
                PeriodKind::Today => d.date == today_key,
                _ => d.date.get(0..7) == Some(month),
            });
            selected.fold((0, 0), |(time, peak), d| (time + d.active_time_ms, peak.max(d.tokens)))
        }
    };
    ActivityStats { active_days: s.active_days, current_streak: s.current_streak, active_time_ms, peak_day_tokens }
}

// ------------------------------------------------------------------ formats

/// Upstream `formatCompact` (active units and locale).
pub fn format_compact(value: f64) -> String {
    crate::compact::format(value)
}

/// `formatActiveDuration`
pub fn format_active_duration(ms: u64) -> String {
    let total_minutes = (ms as f64 / 60_000.0).round() as u64;
    let (hours, minutes) = (total_minutes / 60, total_minutes % 60);
    if hours > 0 { format!("{hours}h {minutes}m") } else { format!("{minutes}m") }
}

/// `trendShortLabel`: `M/D` for days, `YYYY-MM` for months.
pub fn trend_short_label(key: &str, monthly: bool) -> String {
    if monthly {
        return key.chars().take(7).collect();
    }
    match parse_day_key(key) {
        Some((_, m, d)) => format!("{m}/{d}"),
        None => key.to_string(),
    }
}

// ------------------------------------------------------------------ demo

/// Plausible demo history (no scanner available): about 14 months of
/// weekday-heavy usage ending `today_key`, with the current month scaled to
/// `month_total` and today set to `today_total` so the chart agrees with the
/// demo total panel.
pub fn demo_graph(today_key: &str, month_total: u64, today_total: u64) -> Graph {
    const CLIENTS: &[(&str, &str, f64)] = &[
        ("claude", "claude-fable-5-2", 0.30),
        ("codex", "gpt-6.2-astra", 0.21),
        ("antigravity", "gemini-4-neon", 0.14),
        ("cursor", "cursor-auto", 0.07),
        ("opencode", "deepseek-v4.1-flash", 0.03),
    ];
    let Some((y, m, d)) = parse_day_key(today_key) else {
        return Graph::default();
    };
    let today = days_from_civil(y, m, d);
    let month_start = days_from_civil(y, m, 1);
    let mut seed: u64 = 0x2545_f491_4f6c_dd1d;
    let mut rand = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as f64 / (1u64 << 53) as f64
    };
    let mut raw: Vec<(i64, f64)> = Vec::new();
    for day in (today - 430)..=today {
        let weekday = (day + 3).rem_euclid(7); // 0 = Monday
        let active = rand() < if weekday >= 5 { 0.55 } else { 0.93 };
        // Usage ramps up over the period, with noisy days.
        let ramp = 0.25 + 0.75 * ((day - (today - 430)) as f64 / 430.0);
        let weight = if active { ramp * (0.35 + rand() * 1.3) } else { 0.0 };
        raw.push((day, weight));
    }
    let month_days = (today - month_start).max(0) as f64;
    let month_weight: f64 = raw.iter().filter(|(d, _)| *d >= month_start && *d < today).map(|(_, w)| w).sum();
    let unit = if month_weight > 0.0 {
        month_total.saturating_sub(today_total) as f64 / month_weight
    } else {
        month_total as f64 / month_days.max(1.0)
    };
    let mut contributions = Vec::new();
    for (day, weight) in raw {
        let tokens = if day == today { today_total as f64 } else { weight * unit };
        if tokens < 1.0 {
            continue;
        }
        let (yy, mm, dd) = civil_from_days(day);
        let mut entry = Day {
            date: format!("{yy:04}-{mm:02}-{dd:02}"),
            active_time_ms: (tokens / 8_000.0) as u64,
            ..Default::default()
        };
        let share_total: f64 = CLIENTS.iter().map(|c| c.2).sum();
        for (client, model, share) in CLIENTS {
            let t = (tokens * share / share_total).round() as u64;
            let bucket = Bucket {
                tokens: t,
                cost: t as f64 * 1.2e-6,
                messages: t / 120_000,
                cache_read: t * 88 / 100,
                output: t * 5 / 100,
                ..Default::default()
            };
            entry.tokens += bucket.tokens;
            entry.cost += bucket.cost;
            entry.messages += bucket.messages;
            entry.cache_read += bucket.cache_read;
            entry.output += bucket.output;
            entry.per_model.insert(model.to_string(), Bucket { messages: 0, ..bucket.clone() });
            entry.per_client.insert(client.to_string(), bucket);
        }
        contributions.push(entry);
    }
    let total_active = contributions.iter().map(|d| d.active_time_ms).sum();
    Graph {
        contributions,
        time_metrics: Some(TimeMetrics { total_active_time_ms: total_active, ..Default::default() }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn graph_fixture() -> Value {
        json!({
            "contributions": [
                {
                    "date": "2026-12-10",
                    "clients": [
                        { "client": "claude", "modelId": "claude-opus-5-5",
                          "tokens": { "input": 468, "output": 236476, "cacheRead": 51309274, "cacheWrite": 1213352, "reasoning": 0 },
                          "cost": 24.26, "messages": 214 },
                        { "client": "codex", "modelId": "gpt-6.3-astra",
                          "tokens": { "input": 100, "output": 20, "cacheRead": 0, "cacheWrite": 0, "reasoning": 5 },
                          "cost": "$0.50", "messages": 2 }
                    ],
                    "activeTimeMs": 3227817
                },
                {
                    "date": "2026-12-12T00:00:00",
                    "clients": [
                        { "client": "antigravity-cli", "modelId": "gemini-pro-orchestrator-neon",
                          "tokens": { "input": 10, "output": 10 }, "cost": 0.1, "messages": 1, "unpricedTokens": 500 },
                        { "client": "cursor", "modelId": "auto", "tokens": { "input": 5 }, "cost": 0, "messages": 1 },
                        { "client": "reasonix", "modelId": "x", "tokens": { "input": 5 }, "messages": 9 }
                    ],
                    "activeTimeMs": 1000
                },
                { "date": "", "clients": [] },
                "junk"
            ],
            "timeMetrics": { "totalActiveTimeMs": 6135355, "sessionCount": 26 }
        })
    }

    #[test]
    fn breakdowns_keep_contribution_order() {
        let g = parse_graph(&json!({ "contributions": [{ "date": "2026-12-10", "clients": [
            { "client": "zed", "modelId": "z-model", "tokens": { "input": 1 } },
            { "client": "amp", "modelId": "a-model", "tokens": { "input": 1 } },
            { "client": "zed", "modelId": "m-model", "tokens": { "input": 1 } }
        ] }] }));
        let d = &g.contributions[0];
        assert_eq!(d.per_client.keys().collect::<Vec<_>>(), ["zed", "amp"]);
        assert_eq!(d.per_model.keys().collect::<Vec<_>>(), ["z-model", "a-model", "m-model"]);
    }

    #[test]
    fn parses_graph_rows() {
        let g = parse_graph(&graph_fixture());
        assert_eq!(g.contributions.len(), 2);
        let d = &g.contributions[0];
        assert_eq!(d.date, "2026-12-10");
        // codex reasoning is disjoint, so it counts.
        assert_eq!(d.per_client["codex"].tokens, 125);
        assert_eq!(d.per_client["codex"].output, 25);
        assert_eq!(d.tokens, 468 + 236476 + 51309274 + 1213352 + 125);
        assert!((d.cost - 24.76).abs() < 1e-9);
        assert_eq!(d.messages, 216);
        assert_eq!(d.cache_read, 51309274);
        assert_eq!(d.active_time_ms, 3227817);
        let d = &g.contributions[1];
        assert_eq!(d.date, "2026-12-12");
        assert!(d.per_client.contains_key("antigravity"));
        assert!(d.per_model.contains_key("gemini-4-neon"));
        assert!(d.per_model.contains_key("cursor-auto"));
        // Unpriced never exceeds the row's tokens; Reasonix messages are dropped.
        assert_eq!(d.unpriced, 20);
        assert_eq!(d.messages, 2);
        assert_eq!(g.time_metrics.unwrap().total_active_time_ms, 6135355);
        assert_eq!(g.time_metrics.unwrap().session_count, 26);
    }

    #[test]
    fn component_summary_replaces_row_split() {
        let raw = serde_json::json!({ "contributions": [{
            "date": "2026-12-01",
            "clients": [{ "client": "claude", "modelId": "m", "tokens": { "input": 100 }, "tokenComponentsAvailable": false }],
            "tokenComponentSummary": {
                "tokenComponentsAvailable": true, "cacheReadTokens": 60, "outputTokens": 10,
                "perClient": { "claude": { "cacheReadTokens": 60, "outputTokens": 10 } },
                "perModel": { "m": { "cacheReadTokens": 60, "outputTokens": 10 } }
            }
        }]});
        let day = &parse_graph(&raw).contributions[0];
        assert_eq!((day.cache_read, day.output, day.unclassified), (60, 10, 0));
        assert_eq!(day.per_model["m"].cache_read, 60);
        assert_eq!(day.per_client["claude"].unclassified, 0);
        // A summary that does not fit the day is ignored.
        let mut bad = raw.clone();
        bad["contributions"][0]["tokenComponentSummary"]["cacheReadTokens"] = serde_json::json!(500);
        assert_eq!(parse_graph(&bad).contributions[0].unclassified, 100);
    }

    #[test]
    fn day_key_arithmetic() {
        assert_eq!(day_key_add_days("2026-12-01", -1), "2026-11-30");
        assert_eq!(day_key_add_days("2024-02-28", 1), "2024-02-29");
        assert_eq!(day_key_add_days("2026-12-31", 1), "2027-01-01");
        assert_eq!(day_key_add_days("2026-03-01", -369), "2025-02-25");
    }

    #[test]
    fn streaks() {
        let days = [
            ("2026-12-15", 1),
            ("2026-12-16", 5),
            ("2026-12-17", 0),
            ("2026-12-18", 3),
            ("2026-12-10", 1),
            ("2026-12-11", 1),
            ("2026-12-12", 1),
        ];
        assert_eq!(compute_streaks(days.iter().map(|(d, t)| (*d, *t as u64)), "2026-12-18"), (1, 3));
        assert_eq!(compute_streaks(days.iter().map(|(d, t)| (*d, *t as u64)), "2026-12-17"), (0, 3));
    }

    fn day(date: &str, tokens: u64, active: u64) -> Day {
        let mut per_model = BucketMap::new();
        per_model.insert("m".to_string(), Bucket { tokens, ..Default::default() });
        Day {
            date: date.into(),
            tokens,
            cost: tokens as f64 / 100.0,
            active_time_ms: active,
            per_model,
            ..Default::default()
        }
    }

    #[test]
    fn normalizes_history() {
        let graph = Graph {
            contributions: vec![
                day("2026-12-18", 40, 10),
                day("2025-01-05", 100, 5),
                day("2026-12-17", 30, 7),
                day("2026-11-02", 7, 1),
            ],
            time_metrics: None,
        };
        let h = normalize_history(&graph, "2026-12-18", DEFAULT_CAP_DAYS);
        assert_eq!(
            h.daily.iter().map(|d| d.date.as_str()).collect::<Vec<_>>(),
            ["2026-11-02", "2026-12-17", "2026-12-18"]
        );
        assert_eq!(h.daily[2].token_intensity, 4);
        assert_eq!(h.daily[0].token_intensity, 1);
        assert_eq!(
            h.monthly.iter().map(|m| (m.month.as_str(), m.tokens)).collect::<Vec<_>>(),
            [("2025-01", 100), ("2026-11", 7), ("2026-12", 70)]
        );
        assert_eq!(h.summary.total_tokens, 177);
        assert_eq!(h.summary.active_days, 4);
        assert_eq!(h.summary.current_streak, 2);
        assert_eq!(h.summary.peak_day_tokens, 100);
        assert_eq!(h.summary.active_time_ms, 23);
        assert_eq!(h.summary.favorite_model, "m");
    }

    #[test]
    fn trend_series_per_period() {
        let graph = Graph {
            contributions: vec![
                day("2026-11-30", 9, 1),
                day("2026-12-01", 5, 2),
                day("2026-12-03", 6, 3),
                day("2026-12-18", 1, 4),
            ],
            time_metrics: Some(TimeMetrics { total_active_time_ms: 99, ..Default::default() }),
        };
        let h = normalize_history(&graph, "2026-12-18", DEFAULT_CAP_DAYS);
        let today = trend_series(&h, PeriodKind::Today, "2026-12-18", 50);
        assert_eq!(today.points.len(), 7);
        assert_eq!(today.points[0].key, "2026-12-12");
        assert_eq!(today.points[6], TrendPoint { key: "2026-12-18".into(), tokens: 50 });
        assert!(today.points[..6].iter().all(|p| p.tokens == 0));
        let month = trend_series(&h, PeriodKind::Month, "2026-12-18", 50);
        assert_eq!(month.points.iter().map(|p| p.tokens).collect::<Vec<_>>(), [5, 6, 1]);
        let all = trend_series(&h, PeriodKind::AllTime, "2026-12-18", 50);
        assert!(all.monthly);
        assert_eq!(
            all.points.iter().map(|p| (p.key.as_str(), p.tokens)).collect::<Vec<_>>(),
            [("2026-11", 9), ("2026-12", 12)]
        );
        assert!(patch_today_bar(&[], 0, "2026-12-18").is_empty());

        let s = activity_stats(&h, PeriodKind::Month, "2026-12-18");
        assert_eq!((s.active_days, s.current_streak, s.active_time_ms, s.peak_day_tokens), (4, 1, 9, 6));
        let s = activity_stats(&h, PeriodKind::Today, "2026-12-18");
        assert_eq!((s.active_time_ms, s.peak_day_tokens), (4, 1));
        let s = activity_stats(&h, PeriodKind::AllTime, "2026-12-18");
        assert_eq!((s.active_time_ms, s.peak_day_tokens), (99, 9));
    }

    #[test]
    fn formats() {
        assert_eq!(format_compact(4_213_000_000.0), "4.2B");
        assert_eq!(format_compact(999_960.0), "1M");
        assert_eq!(format_compact(1_000.0), "1K");
        assert_eq!(format_compact(12_345.0), "12.3K");
        assert_eq!(format_compact(512.0), "512");
        assert_eq!(format_compact(0.0), "0");
        assert_eq!(format_active_duration(1_136_160_000), "315h 36m");
        assert_eq!(format_active_duration(90_000), "2m");
        assert_eq!(format_active_duration(0), "0m");
        assert_eq!(trend_short_label("2026-12-01", false), "12/1");
        assert_eq!(trend_short_label("2026-12", true), "2026-12");
    }

    #[test]
    fn demo_matches_totals() {
        let g = demo_graph("2026-12-18", 1_000_000_000, 40_000_000);
        let h = normalize_history(&g, "2026-12-18", DEFAULT_CAP_DAYS);
        let month: u64 = h.daily.iter().filter(|d| d.date.starts_with("2026-12")).map(|d| d.tokens).sum();
        assert!((month as f64 - 1e9).abs() < 1e9 * 0.001, "{month}");
        assert_eq!(h.daily.last().unwrap().date, "2026-12-18");
        assert!(h.monthly.len() >= 14);
        assert!(h.summary.active_days > 300);
    }
}
