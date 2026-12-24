//! Daily history archive: keeps every day a `tokscale graph` ever reported,
//! so History survives source transcripts the scanner can no longer see.
//!
//! Port of upstream `src/shared/dailyHistoryArchive.js` (observations keyed
//! by client + model, per-calendar scopes, the live-day maximum captured from
//! Today's period, pricing-revision reconciliation, the Qoder migration
//! reconcile and the client-identity split guard of
//! `clientIdentitySplits.js`), plus the collector's `archivedHistory`.
//!
//! The document is kept in upstream's JSON shape (`version`, `days`,
//! `liveDays`, `calendars`, `selectedCalendars`, `activeCalendar`,
//! `pricingRevision`) and handled as JSON values so every rule maps 1:1 onto
//! the upstream function of the same name.
//!
//! Files: the rewrite writes only `rs-daily-history-calendars.json`. A first
//! capture seeds from the installed app's `daily-history-calendars.json` (or
//! legacy `daily-history-archive.json`), opened read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use tm_core::history::{self, History, normalize_model_for_client, normalize_tokscale_client_name};
use tm_core::usage::Period;

const ARCHIVE_VERSION: u64 = 1;
/// The rewrite's archive in the shared data directory.
pub const FILE_NAME: &str = "rs-daily-history-calendars.json";
/// The installed app's calendar-aware archive (read-only seed).
pub const UPSTREAM_FILE_NAME: &str = "daily-history-calendars.json";
/// The installed app's pre-calendar archive (read-only seed).
pub const UPSTREAM_LEGACY_FILE_NAME: &str = "daily-history-archive.json";

/// `CLIENT_IDENTITY_SPLITS` (`clientIdentitySplits.js`): `(merged, split)`.
pub const CLIENT_IDENTITY_SPLITS: &[(&str, &str)] = &[("pi", "omp")];
/// `CLIENT_IDENTITY_GENERATION`.
pub const CLIENT_IDENTITY_GENERATION: f64 = 2.0;

/// `isPreSplitEntry`: no (finite) generation marker, or an older one.
pub fn is_pre_split_entry(entry: &Value) -> bool {
    match entry.get("clientIdentityGeneration") {
        Some(v) => {
            let n = num(Some(v));
            v.is_null() || !(v.is_number() || v.is_string()) || n < CLIENT_IDENTITY_GENERATION
        }
        None => true,
    }
}

/// `mergedClientIdFor`.
pub fn merged_client_id_for(value: &str) -> Option<&'static str> {
    let raw = value.trim().to_lowercase();
    CLIENT_IDENTITY_SPLITS.iter().find(|(_, s)| *s == raw).map(|(m, _)| *m)
}

/// `splitClientIdFor`.
pub fn split_client_id_for(value: &str) -> Option<&'static str> {
    let raw = value.trim().to_lowercase();
    CLIENT_IDENTITY_SPLITS.iter().find(|(m, _)| *m == raw).map(|(_, s)| *s)
}

fn is_day_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10 && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
}

/// `num()`.
fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            s.replace(['$', ','], "").trim().parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0)
        }
        _ => 0.0,
    }
}

fn get<'a>(v: &'a Value, k: &str) -> Option<&'a Value> {
    v.get(k).filter(|x| !x.is_null())
}

fn n(v: &Value, k: &str) -> f64 {
    num(get(v, k))
}

/// `a ?? b` over two keys.
fn n2(v: &Value, a: &str, b: &str) -> f64 {
    num(get(v, a).or_else(|| get(v, b)))
}

fn round0(x: f64) -> f64 {
    x.max(0.0).round()
}

fn js_str(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

/// First truthy string of the keys (`a || b || c`).
fn first_str(v: &Value, keys: &[&str]) -> String {
    keys.iter().map(|k| js_str(v.get(*k))).find(|s| !s.is_empty()).unwrap_or_default()
}

fn obj(v: &Value) -> Map<String, Value> {
    v.as_object().cloned().unwrap_or_default()
}

fn f(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 { json!(x as i64) } else { json!(x) }
}

fn client_of(raw: &str) -> String {
    normalize_tokscale_client_name(raw).unwrap_or_else(|| "unknown".into())
}

/// `observationKey`.
pub fn observation_key(value: &Value) -> String {
    let client = client_of(&js_str(value.get("client")));
    let raw_model = first_str(value, &["modelId", "model", "model_id"]);
    let model = normalize_model_for_client(
        if raw_model.is_empty() { "unknown" } else { &raw_model },
        &js_str(value.get("client")),
    );
    serde_json::to_string(&json!([client, model])).unwrap_or_default()
}

/// `normalizeObservation`.
pub fn normalize_observation(value: &Value) -> Option<Value> {
    if !value.is_object() {
        return None;
    }
    let client = client_of(&js_str(value.get("client")));
    let raw_model = first_str(value, &["modelId", "model", "model_id"]);
    let model_id = normalize_model_for_client(if raw_model.is_empty() { "unknown" } else { &raw_model }, &client);
    let tokens = round0(n(value, "tokens"));
    let cost = n(value, "cost").max(0.0);
    let messages = round0(n(value, "messages"));
    let reasoning = round0(n2(value, "reasoningTokens", "reasoning_tokens"));
    let raw_cr = round0(n2(value, "cacheReadTokens", "cache_read_tokens"));
    let raw_cw = round0(n2(value, "cacheWriteTokens", "cache_write_tokens"));
    let raw_out = round0(n2(value, "outputTokens", "output_tokens"));
    let fits = raw_cr + raw_cw + raw_out <= tokens;
    let (cr, cw, out) = if fits { (raw_cr, raw_cw, raw_out) } else { (0.0, 0.0, 0.0) };
    let component_tokens = cr + cw + out;
    let explicit = value.get("unclassifiedTokens").is_some() || value.get("unclassified_tokens").is_some();
    let available_flag = value.get("tokenComponentsAvailable") == Some(&Value::Bool(true));
    let unclassified = (tokens - component_tokens).max(0.0).min(round0(if explicit {
        n2(value, "unclassifiedTokens", "unclassified_tokens")
    } else if available_flag && fits {
        0.0
    } else {
        tokens
    }));
    let available =
        fits && component_tokens + unclassified <= tokens && unclassified == 0.0 && (tokens == 0.0 || available_flag);
    if tokens == 0.0 && cost == 0.0 && messages == 0.0 {
        return None;
    }
    let mut o = Map::new();
    o.insert("client".into(), json!(client));
    o.insert("modelId".into(), json!(model_id));
    let provider = first_str(value, &["providerId", "provider_id"]);
    if !provider.trim().is_empty() {
        o.insert("providerId".into(), json!(provider.trim()));
    }
    o.insert("tokens".into(), f(tokens));
    o.insert("cost".into(), f(cost));
    o.insert("messages".into(), f(messages));
    if let Some(Value::String(rev)) = value.get("pricingRevision") {
        o.insert("pricingRevision".into(), json!(rev));
    }
    if unclassified > 0.0 {
        o.insert("unclassifiedTokens".into(), f(unclassified));
    }
    if available {
        o.insert("tokenComponentsAvailable".into(), json!(true));
        for (k, v) in [("cacheReadTokens", cr), ("cacheWriteTokens", cw), ("outputTokens", out)] {
            if v > 0.0 {
                o.insert(k.into(), f(v));
            }
        }
    }
    if reasoning > 0.0 {
        o.insert("reasoningTokens".into(), f(reasoning));
    }
    Some(Value::Object(o))
}

/// `addObservation`.
fn add_observation(previous: Option<&Value>, candidate: Value) -> Option<Value> {
    let Some(p) = previous else { return Some(candidate) };
    let mut merged = obj(&candidate);
    let provider = get(&candidate, "providerId").or_else(|| get(p, "providerId")).cloned();
    if let Some(provider) = provider {
        merged.insert("providerId".into(), provider);
    }
    let sum = |k: &str| f(n(p, k) + n(&candidate, k));
    for k in [
        "tokens",
        "cost",
        "messages",
        "reasoningTokens",
        "cacheReadTokens",
        "cacheWriteTokens",
        "outputTokens",
        "unclassifiedTokens",
    ] {
        merged.insert(k.into(), sum(k));
    }
    let both = p.get("tokenComponentsAvailable") == Some(&Value::Bool(true))
        && candidate.get("tokenComponentsAvailable") == Some(&Value::Bool(true));
    merged.insert("tokenComponentsAvailable".into(), json!(both));
    normalize_observation(&Value::Object(merged))
}

/// `normalizeComponentValues` (sparse output).
fn normalize_component_values(value: Option<&Value>, total: f64, exact: bool) -> Option<Map<String, Value>> {
    let v = value.cloned().unwrap_or(Value::Null);
    let cr = round0(n(&v, "cacheReadTokens"));
    let cw = round0(n(&v, "cacheWriteTokens"));
    let out = round0(n(&v, "outputTokens"));
    if cr + cw + out > total {
        return None;
    }
    let rest = total - cr - cw - out;
    let unclassified = rest.min(round0(match get(&v, "unclassifiedTokens") {
        Some(x) => num(Some(x)),
        None if exact => 0.0,
        None => rest,
    }));
    let mut m = Map::new();
    for (k, x) in
        [("cacheReadTokens", cr), ("cacheWriteTokens", cw), ("outputTokens", out), ("unclassifiedTokens", unclassified)]
    {
        if x > 0.0 {
            m.insert(k.into(), f(x));
        }
    }
    Some(m)
}

/// `normalizeComponentSummary`.
fn normalize_component_summary(value: Option<&Value>, observations: &Map<String, Value>) -> Option<Value> {
    let value = value.filter(|v| v.is_object())?;
    let exact = value.get("tokenComponentsAvailable") == Some(&Value::Bool(true));
    let mut total = 0.0;
    let mut per_client: BTreeMap<String, f64> = BTreeMap::new();
    let mut per_model: BTreeMap<String, f64> = BTreeMap::new();
    for o in observations.values() {
        let t = round0(n(o, "tokens"));
        total += t;
        *per_client.entry(js_str(o.get("client"))).or_default() += t;
        *per_model.entry(js_str(o.get("modelId"))).or_default() += t;
    }
    let totals = normalize_component_values(Some(value), total, exact)?;
    // `foldComponentMapByClient`.
    let folded_clients: Option<Map<String, Value>> = value.get("perClient").and_then(Value::as_object).map(|m| {
        let mut folded: Map<String, Value> = Map::new();
        for (raw, comp) in m {
            let client = normalize_tokscale_client_name(raw).unwrap_or_else(|| raw.clone());
            let next = match folded.get(&client) {
                None => comp.clone(),
                Some(prev) => json!({
                    "cacheReadTokens": f(n(prev, "cacheReadTokens") + n(comp, "cacheReadTokens")),
                    "cacheWriteTokens": f(n(prev, "cacheWriteTokens") + n(comp, "cacheWriteTokens")),
                    "outputTokens": f(n(prev, "outputTokens") + n(comp, "outputTokens")),
                    "unclassifiedTokens": f(n(prev, "unclassifiedTokens") + n(comp, "unclassifiedTokens")),
                }),
            };
            folded.insert(client, next);
        }
        folded
    });
    let normalize_map =
        |source: Option<&Map<String, Value>>, tokens: &BTreeMap<String, f64>| -> Option<Map<String, Value>> {
            let mut result = Map::new();
            for (k, t) in tokens {
                let normalized = normalize_component_values(source.and_then(|s| s.get(k)), *t, exact)?;
                if !normalized.is_empty() {
                    result.insert(k.clone(), Value::Object(normalized));
                }
            }
            Some(result)
        };
    let pc = normalize_map(folded_clients.as_ref(), &per_client)?;
    let pm = normalize_map(value.get("perModel").and_then(Value::as_object), &per_model)?;
    let unclassified_zero = |m: &Map<String, Value>| m.values().all(|e| n(e, "unclassifiedTokens") == 0.0);
    let mut out = Map::new();
    out.insert(
        "tokenComponentsAvailable".into(),
        json!(exact && totals.get("unclassifiedTokens").is_none() && unclassified_zero(&pc) && unclassified_zero(&pm)),
    );
    out.extend(totals);
    out.insert("perClient".into(), Value::Object(pc));
    out.insert("perModel".into(), Value::Object(pm));
    Some(Value::Object(out))
}

/// `normalizeDay`.
pub fn normalize_day(value: &Value, fallback_date: &str) -> Option<Value> {
    let raw_date = first_str(value, &["date"]);
    let date: String =
        (if raw_date.is_empty() { fallback_date.to_string() } else { raw_date }).chars().take(10).collect();
    if !is_day_key(&date) {
        return None;
    }
    let source: Vec<Value> = match value.get("observations") {
        Some(Value::Array(a)) => a.clone(),
        Some(Value::Object(m)) => m.values().cloned().collect(),
        _ => Vec::new(),
    };
    let mut observations = Map::new();
    for raw in &source {
        let Some(o) = normalize_observation(raw) else { continue };
        let key = observation_key(&o);
        if let Some(next) = add_observation(observations.get(&key), o) {
            observations.insert(key, next);
        } else {
            observations.remove(&key);
        }
    }
    if observations.is_empty() && n(value, "activeTimeMs") <= 0.0 {
        return None;
    }
    let summary = history::normalize_model_component_summary(get(value, "componentSummary"), &source);
    let summary = normalize_component_summary(summary.as_ref(), &observations);
    let mut day = Map::new();
    day.insert("date".into(), json!(date));
    day.insert("activeTimeMs".into(), f(round0(n(value, "activeTimeMs"))));
    if let Some(g) = value.get("clientIdentityGeneration") {
        day.insert("clientIdentityGeneration".into(), f(num(Some(g))));
    }
    day.insert("observations".into(), Value::Object(observations));
    if let Some(s) = summary {
        day.insert("componentSummary".into(), s);
    }
    Some(Value::Object(day))
}

fn normalize_days(source: Option<&Value>) -> Map<String, Value> {
    let mut out = Map::new();
    if let Some(m) = source.and_then(Value::as_object) {
        for (date, raw) in m {
            if let Some(day) = normalize_day(raw, date) {
                out.insert(js_str(day.get("date")), day);
            }
        }
    }
    out
}

/// `normalizeDailyHistoryArchive`.
pub fn normalize_archive(value: &Value) -> Value {
    normalize_archive_inner(value, true)
}

fn normalize_archive_inner(value: &Value, calendars: bool) -> Value {
    let mut a = Map::new();
    a.insert("version".into(), json!(ARCHIVE_VERSION));
    a.insert("days".into(), Value::Object(normalize_days(value.get("days"))));
    if let Some(Value::String(rev)) = value.get("pricingRevision") {
        a.insert("pricingRevision".into(), json!(rev));
    }
    if calendars && let Some(Value::String(cal)) = value.get("activeCalendar") {
        a.insert("activeCalendar".into(), json!(cal));
    }
    if calendars && let Some(sel) = value.get("selectedCalendars").filter(|v| v.is_object()) {
        a.insert("selectedCalendars".into(), sel.clone());
    }
    let live = normalize_days(value.get("liveDays"));
    if !live.is_empty() {
        a.insert("liveDays".into(), Value::Object(live));
    }
    if calendars && let Some(cals) = value.get("calendars").and_then(Value::as_object) {
        let mut out = Map::new();
        for (zone, scope) in cals {
            let mut s = obj(&normalize_archive_inner(scope, false));
            if let Some(since) = scope.get("since") {
                s.insert("since".into(), since.clone());
            }
            out.insert(zone.clone(), Value::Object(s));
        }
        a.insert("calendars".into(), Value::Object(out));
    }
    Value::Object(a)
}

fn days_of(v: &Value, key: &str) -> Map<String, Value> {
    v.get(key).and_then(Value::as_object).cloned().unwrap_or_default()
}

/// `captureCalendar`.
fn capture_calendar(
    existing: &Value,
    time_zone: &str,
    today_key: &str,
    live_days: Option<&Value>,
    capture: impl FnOnce(Value, &str, &Value) -> Value,
) -> Value {
    let archive_v = normalize_archive(existing);
    let mut archive = obj(&archive_v);
    let calendars = days_of(&archive_v, "calendars");
    let saved = calendars.get(time_zone).cloned();
    let first = calendars.is_empty();
    let date = today_key;
    let mut scope = Map::new();
    let mut d = Map::new();
    if first && let Some(day) = archive_v["days"].get(date) {
        d.insert(date.into(), day.clone());
    }
    scope.insert("days".into(), Value::Object(d));
    let mut l = Map::new();
    if first && let Some(day) = archive_v.get("liveDays").and_then(|x| x.get(date)) {
        l.insert(date.into(), day.clone());
    }
    scope.insert("liveDays".into(), Value::Object(l));
    if first && let Some(rev) = archive_v.get("pricingRevision") {
        scope.insert("pricingRevision".into(), rev.clone());
    }
    if let Some(saved) = saved.as_ref().and_then(Value::as_object) {
        for (k, v) in saved {
            scope.insert(k.clone(), v.clone());
        }
    }
    let active = archive_v.get("activeCalendar").and_then(Value::as_str) == Some(time_zone);
    let since =
        if active { saved.as_ref().map(|s| js_str(s.get("since"))).unwrap_or_default() } else { date.to_string() };
    scope.insert("since".into(), json!(since));
    archive.insert("activeCalendar".into(), json!(time_zone));
    let scope_v = Value::Object(scope);
    let merged = match live_days {
        Some(l) => merge_live_days_into_archive(&scope_v, l),
        None => normalize_archive(&scope_v),
    };
    let archive_snapshot = Value::Object(archive.clone());
    let next = capture(merged, &since, &archive_snapshot);
    let mut cals = calendars;
    let mut next_scope = obj(&next);
    next_scope.insert("since".into(), json!(since));
    cals.insert(time_zone.into(), Value::Object(next_scope));
    archive.insert("calendars".into(), Value::Object(cals));
    let mut selected = archive_v.get("selectedCalendars").and_then(Value::as_object).cloned().unwrap_or_default();
    let dates: BTreeSet<String> =
        days_of(&next, "days").keys().chain(days_of(&next, "liveDays").keys()).cloned().collect();
    for d in dates {
        if d.as_str() >= since.as_str() || !selected.contains_key(&d) {
            selected.insert(d, json!(time_zone));
        }
    }
    archive.insert("selectedCalendars".into(), Value::Object(selected));
    Value::Object(archive)
}

/// `graphsArray`.
fn graphs_array(graphs: &[Value]) -> Vec<&Value> {
    graphs.iter().filter(|g| g.is_object()).collect()
}

/// `foldClientForDate`.
fn fold_client_for_date(client: Option<String>, date: &str, archive: Option<&Value>) -> Option<String> {
    let client = client?;
    let Some(day) = archive.and_then(|a| a.get("days")).and_then(|d| d.get(date)) else { return Some(client) };
    if !is_pre_split_entry(day) {
        return Some(client);
    }
    Some(merged_client_id_for(&client).map(String::from).unwrap_or(client))
}

/// `observationsFromGraphs`: date → `{ date, activeTimeMs, observations }`.
fn observations_from_graphs(graphs: &[Value], archive: Option<&Value>) -> BTreeMap<String, Value> {
    let mut days: BTreeMap<String, Value> = BTreeMap::new();
    for graph in graphs_array(graphs) {
        for row in graph.get("contributions").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let date: String = js_str(row.get("date")).chars().take(10).collect();
            if !is_day_key(&date) {
                continue;
            }
            let day = days
                .entry(date.clone())
                .or_insert_with(|| json!({ "date": date, "activeTimeMs": 0, "observations": {} }));
            let active = n(day, "activeTimeMs") + round0(n2(row, "activeTimeMs", "active_time_ms"));
            day["activeTimeMs"] = f(active);
            for raw in row.get("clients").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
                let client =
                    fold_client_for_date(normalize_tokscale_client_name(&js_str(raw.get("client"))), &date, archive)
                        .unwrap_or_else(|| "unknown".into());
                let tokens = raw.get("tokens").and_then(Value::as_object);
                let mut cand = obj(raw);
                cand.insert("client".into(), json!(client));
                cand.insert("tokens".into(), f(history::sum_tokens(tokens, &client)));
                cand.insert(
                    "reasoningTokens".into(),
                    tokens.and_then(|t| t.get("reasoning")).cloned().unwrap_or(Value::Null),
                );
                cand.insert(
                    "tokenComponentsAvailable".into(),
                    json!(raw.get("tokenComponentsAvailable") != Some(&Value::Bool(false))),
                );
                let pick = |a: &str, b: &str| {
                    tokens.and_then(|t| t.get(a).filter(|v| !v.is_null()).or_else(|| t.get(b))).cloned()
                };
                cand.insert("cacheReadTokens".into(), pick("cacheRead", "cache_read").unwrap_or(Value::Null));
                cand.insert("cacheWriteTokens".into(), pick("cacheWrite", "cache_write").unwrap_or(Value::Null));
                cand.insert("outputTokens".into(), f(history::sum_output(tokens, &client)));
                let Some(candidate) = normalize_observation(&Value::Object(cand)) else { continue };
                let key = observation_key(&candidate);
                let observations = day["observations"].as_object_mut().expect("observations map");
                match add_observation(observations.get(&key), candidate) {
                    Some(v) => {
                        observations.insert(key, v);
                    }
                    None => {
                        observations.remove(&key);
                    }
                }
            }
        }
    }
    days
}

/// `shouldReplaceObservation`.
pub fn should_replace_observation(previous: Option<&Value>, incoming: &Value) -> bool {
    let Some(p) = previous else { return true };
    let (it, pt) = (n(incoming, "tokens"), n(p, "tokens"));
    if it != pt {
        return it > pt;
    }
    let (im, pm) = (n(incoming, "messages"), n(p, "messages"));
    if im != pm {
        return im > pm;
    }
    true
}

fn qoder_observations(observations: &Map<String, Value>) -> Vec<(String, Value)> {
    observations
        .iter()
        .filter(|(_, o)| js_str(o.get("client")) == "qoder")
        .map(|(k, o)| (k.clone(), o.clone()))
        .collect()
}

fn observation_totals(entries: &[(String, Value)]) -> Value {
    let (t, m) = entries.iter().fold((0.0, 0.0), |(t, m), (_, o)| (t + n(o, "tokens"), m + n(o, "messages")));
    json!({ "tokens": t, "messages": m })
}

/// `reconcileQoderObservations`.
fn reconcile_qoder_observations(observations: &mut Map<String, Value>, scanned: &Map<String, Value>) -> bool {
    let incoming = qoder_observations(scanned);
    if incoming.is_empty() {
        return false;
    }
    let previous = qoder_observations(observations);
    if !should_replace_observation(Some(&observation_totals(&previous)), &observation_totals(&incoming)) {
        return false;
    }
    for (k, _) in &previous {
        observations.remove(k);
    }
    for (k, o) in incoming {
        observations.insert(k, o);
    }
    true
}

const COMPONENT_FIELDS: [&str; 4] = ["cacheReadTokens", "cacheWriteTokens", "outputTokens", "unclassifiedTokens"];

fn adjust(saved: Option<&Value>, removed: Option<&Value>, added: Option<&Value>) -> Value {
    let g = |v: Option<&Value>, k: &str| v.map(|x| n(x, k)).unwrap_or(0.0);
    Value::Object(
        COMPONENT_FIELDS.iter().map(|k| (k.to_string(), f(g(saved, k) - g(removed, k) + g(added, k)))).collect(),
    )
}

/// `reconcileQoderLiveDay`.
fn reconcile_qoder_live_day(live: &Value, scanned: &Map<String, Value>) -> Value {
    let live_obs = days_of(live, "observations");
    let previous = qoder_observations(&live_obs);
    let incoming = qoder_observations(scanned);
    let tokens = n(&observation_totals(&previous), "tokens");
    if tokens == 0.0
        || tokens != n(&observation_totals(&incoming), "tokens")
        || (previous.len() == incoming.len()
            && incoming.iter().all(|(k, r)| live_obs.get(k).map(|o| n(o, "tokens")) == Some(n(r, "tokens"))))
    {
        return live.clone();
    }
    let mut observations = live_obs.clone();
    for (k, _) in &previous {
        observations.remove(k);
    }
    for (k, r) in &incoming {
        observations.insert(k.clone(), r.clone());
    }
    let Some(summary) = get(live, "componentSummary") else {
        let mut out = obj(live);
        out.insert("observations".into(), Value::Object(observations));
        return Value::Object(out);
    };
    let saved_qoder = summary.get("perClient").and_then(|p| p.get("qoder")).cloned();
    let other_models: BTreeSet<String> = live_obs
        .values()
        .filter(|r| js_str(r.get("client")) != "qoder" && n(r, "tokens") > 0.0)
        .map(|r| js_str(r.get("modelId")))
        .collect();
    let mut per_model = days_of(summary, "perModel");
    let mut remainder = saved_qoder.clone().unwrap_or_else(|| json!({}));
    let mut shared_model: Option<Value> = None;
    for (_, row) in &previous {
        if n(row, "tokens") == 0.0 {
            continue;
        }
        let model = js_str(row.get("modelId"));
        let shared = other_models.contains(&model);
        if shared && row.get("tokenComponentsAvailable") != Some(&Value::Bool(true)) {
            if shared_model.is_some() {
                return live.clone();
            }
            shared_model = Some(row.clone());
            continue;
        }
        let removed = if shared { Some(row.clone()) } else { per_model.get(&model).cloned() };
        remainder = adjust(Some(&remainder), removed.as_ref(), None);
        if shared {
            let next = adjust(per_model.get(&model), removed.as_ref(), None);
            per_model.insert(model, next);
        } else {
            per_model.remove(&model);
        }
    }
    if let Some(sm) = &shared_model {
        let values: Vec<f64> = obj(&remainder).values().map(|v| num(Some(v))).collect();
        if values.iter().any(|v| *v < 0.0) || values.iter().sum::<f64>() > n(sm, "tokens") {
            return live.clone();
        }
        let model = js_str(sm.get("modelId"));
        let next = adjust(per_model.get(&model), None, Some(&remainder));
        per_model.insert(model, next);
    }
    if per_model.values().any(|m| obj(m).values().any(|v| num(Some(v)) < 0.0)) {
        return live.clone();
    }
    let mut qoder = json!({});
    for (_, row) in &incoming {
        let model = js_str(row.get("modelId"));
        let next = adjust(per_model.get(&model), None, Some(row));
        per_model.insert(model, next);
        qoder = adjust(Some(&qoder), None, Some(row));
    }
    let totals = adjust(Some(summary), saved_qoder.as_ref(), Some(&qoder));
    let mut s = obj(summary);
    s.extend(obj(&totals));
    let mut pc = days_of(summary, "perClient");
    pc.insert("qoder".into(), qoder);
    s.insert("perClient".into(), Value::Object(pc));
    s.insert("perModel".into(), Value::Object(per_model));
    let mut out = obj(live);
    out.insert("observations".into(), Value::Object(observations));
    out.insert("componentSummary".into(), Value::Object(s));
    Value::Object(out)
}

/// Options of the capture / retain functions.
#[derive(Debug, Clone, Default)]
pub struct ArchiveOptions {
    pub time_zone: Option<String>,
    pub today_key: String,
    pub pricing_revision: Option<String>,
    pub reprice: bool,
    pub reconcile_qoder_history: bool,
}

/// `captureDailyHistoryArchive`.
pub fn capture_daily_history_archive(existing: &Value, graphs: &[Value], options: &ArchiveOptions) -> Value {
    if let Some(zone) = &options.time_zone {
        let plain = ArchiveOptions { time_zone: None, ..options.clone() };
        return capture_calendar(existing, zone, &options.today_key, None, |scope, since, archive| {
            let mut retained: BTreeSet<String> = BTreeSet::new();
            let mut scopes = vec![archive.clone()];
            scopes.extend(days_of(archive, "calendars").values().cloned());
            for s in &scopes {
                retained.extend(days_of(s, "days").keys().cloned());
                retained.extend(days_of(s, "liveDays").keys().cloned());
            }
            let scope_days = days_of(&scope, "days");
            let scope_live = days_of(&scope, "liveDays");
            let incoming: Vec<Value> = graphs_array(graphs)
                .into_iter()
                .map(|g| {
                    let mut g2 = obj(g);
                    let rows: Vec<Value> = g
                        .get("contributions")
                        .and_then(Value::as_array)
                        .map(|rows| {
                            rows.iter()
                                .filter(|r| {
                                    let d = js_str(r.get("date"));
                                    d.as_str() >= since
                                        || scope_days.contains_key(&d)
                                        || scope_live.contains_key(&d)
                                        || !retained.contains(&d)
                                })
                                .cloned()
                                .collect()
                        })
                        .unwrap_or_default();
                    g2.insert("contributions".into(), Value::Array(rows));
                    Value::Object(g2)
                })
                .collect();
            capture_daily_history_archive(&scope, &incoming, &plain)
        });
    }
    let mut archive = obj(&normalize_archive(existing));
    let reprice = options.reprice;
    if options.pricing_revision.is_some() {
        let prev_rev = archive.get("pricingRevision").and_then(Value::as_str).unwrap_or("legacy").to_string();
        if let Some(Value::Object(live)) = archive.get_mut("liveDays") {
            for day in live.values_mut() {
                if let Some(Value::Object(obs)) = day.get_mut("observations") {
                    for o in obs.values_mut() {
                        if get(o, "pricingRevision").is_none() {
                            o["pricingRevision"] = json!(prev_rev);
                        }
                    }
                }
            }
        }
    }
    let today: String = options.today_key.chars().take(10).collect();
    let has_today = is_day_key(&today);
    let archive_v = Value::Object(archive.clone());
    let incoming_days = observations_from_graphs(graphs, Some(&archive_v));
    if !incoming_days.is_empty()
        && let Some(rev) = &options.pricing_revision
    {
        archive.insert("pricingRevision".into(), json!(rev));
    }
    for (date, incoming) in &incoming_days {
        if has_today && date.as_str() > today.as_str() {
            continue;
        }
        let existing_day = archive.get("days").and_then(|d| d.get(date)).cloned();
        let previous =
            existing_day.clone().unwrap_or_else(|| json!({ "date": date, "activeTimeMs": 0, "observations": {} }));
        let legacy = existing_day.as_ref().is_some_and(is_pre_split_entry);
        let mut next_obs = days_of(&previous, "observations");
        let incoming_obs = days_of(incoming, "observations");
        for (k, o) in &incoming_obs {
            let qoder_held = options.reconcile_qoder_history && js_str(o.get("client")) == "qoder";
            if !qoder_held && should_replace_observation(previous["observations"].get(k), o) {
                next_obs.insert(k.clone(), o.clone());
            }
        }
        let reconciled = options.reconcile_qoder_history && reconcile_qoder_observations(&mut next_obs, &incoming_obs);
        let mut next = Map::new();
        next.insert("date".into(), json!(date));
        next.insert("activeTimeMs".into(), f(n(&previous, "activeTimeMs").max(n(incoming, "activeTimeMs"))));
        if !legacy {
            next.insert("clientIdentityGeneration".into(), f(CLIENT_IDENTITY_GENERATION));
        }
        next.insert("observations".into(), Value::Object(next_obs));
        if let Some(day) = normalize_day(&Value::Object(next), date)
            && let Some(Value::Object(days)) = archive.get_mut("days")
        {
            days.insert(date.clone(), day);
        }
        let live = archive.get("liveDays").and_then(|l| l.get(date)).cloned();
        if let Some(mut live) = live {
            if reconciled {
                live = reconcile_qoder_live_day(&live, &incoming_obs);
            }
            if reprice || options.pricing_revision.is_some() {
                live = with_reconciled_graph_costs(
                    &live,
                    incoming,
                    &live.clone(),
                    reprice,
                    options.pricing_revision.as_deref(),
                );
            }
            if let Some(Value::Object(l)) = archive.get_mut("liveDays") {
                l.insert(date.clone(), live);
            }
        }
    }
    if has_today && let Some(Value::Object(days)) = archive.get_mut("days") {
        days.retain(|d, _| d.as_str() <= today.as_str());
    }
    Value::Object(archive)
}

/// `periodLiveDay`: Today's period as a live archive day.
pub fn period_live_day(period: &Period, date: &str) -> Option<Value> {
    if !is_day_key(date) {
        return None;
    }
    let mut observations: Vec<(String, String, f64, f64)> = Vec::new();
    fn add(observations: &mut Vec<(String, String, f64, f64)>, client: &str, model: &str, tokens: f64, cost: f64) {
        let tokens = round0(tokens);
        let cost = cost.max(0.0);
        match observations.iter_mut().find(|o| o.0 == client && o.1 == model) {
            Some(o) => {
                o.2 += tokens;
                o.3 += cost;
            }
            None => observations.push((client.into(), model.into(), tokens, cost)),
        }
    }
    let client_ids: BTreeSet<&String> = period.client_models.keys().chain(period.clients.keys()).collect();
    for client in &client_ids {
        let models = period.client_models.get(*client);
        let (mut mt, mut mc) = (0.0, 0.0);
        for (model, t) in models.into_iter().flatten() {
            add(&mut observations, client, model, t.tokens as f64, t.cost_usd);
            mt += t.tokens as f64;
            mc += t.cost_usd.max(0.0);
        }
        let c = period.clients.get(*client);
        let rt = (c.map(|t| t.tokens as f64).unwrap_or(0.0) - mt).max(0.0);
        let rc = (c.map(|t| t.cost_usd).unwrap_or(0.0) - mc).max(0.0);
        if models.is_none_or(|m| m.is_empty()) || rt > 0.0 || rc > 0.0 {
            add(&mut observations, client, "unknown", rt, rc);
        }
    }
    let total_t = period.totals.tokens as f64;
    let total_c = period.totals.cost_usd.max(0.0);
    let ot: f64 = observations.iter().map(|o| o.2).sum();
    let oc: f64 = observations.iter().map(|o| o.3).sum();
    if total_t > ot || total_c > oc {
        add(&mut observations, "unknown", "unknown", (total_t - ot).max(0.0), (total_c - oc).max(0.0));
    }
    // The rewrite's periods always carry tokscale's component split
    // (`capabilities.tokenComponents` true unless the components overflow).
    let t = &period.totals;
    let known = t.cache_read + t.cache_write + t.output;
    let exact = known <= t.tokens;
    let summary = (t.tokens > 0).then(|| {
        let comp = |x: &tm_core::usage::Totals| {
            json!({ "cacheReadTokens": x.cache_read, "cacheWriteTokens": x.cache_write, "outputTokens": x.output, "unclassifiedTokens": 0 })
        };
        let per_client: Map<String, Value> =
            client_ids.iter().map(|c| ((*c).clone(), period.clients.get(*c).map(comp).unwrap_or_else(|| json!({})))).collect();
        let per_model: Map<String, Value> = period.models.iter().map(|(m, x)| (m.clone(), comp(x))).collect();
        json!({
            "tokenComponentsAvailable": exact,
            "cacheReadTokens": t.cache_read, "cacheWriteTokens": t.cache_write, "outputTokens": t.output,
            "unclassifiedTokens": 0, "perClient": per_client, "perModel": per_model,
        })
    });
    let obs: Vec<Value> = observations
        .into_iter()
        .map(|(c, m, t, cost)| json!({ "client": c, "modelId": m, "tokens": f(t), "cost": f(cost), "messages": 0 }))
        .collect();
    let mut raw = json!({ "date": date, "activeTimeMs": 0, "observations": obs });
    if let Some(s) = summary {
        raw["componentSummary"] = s;
    }
    let day = normalize_day(&raw, date)?;
    (!days_of(&day, "observations").is_empty()).then_some(day)
}

fn day_tokens(day: &Value) -> f64 {
    days_of(day, "observations").values().map(|o| n(o, "tokens")).sum()
}

fn day_cost(day: &Value) -> f64 {
    days_of(day, "observations").values().map(|o| n(o, "cost")).sum()
}

/// `dayComponentQuality`.
fn day_component_quality(day: &Value) -> i32 {
    if let Some(s) = get(day, "componentSummary") {
        return if s.get("tokenComponentsAvailable") == Some(&Value::Bool(true)) { 2 } else { 1 };
    }
    let usage: Vec<Value> = days_of(day, "observations").values().filter(|o| n(o, "tokens") > 0.0).cloned().collect();
    if usage.is_empty() || usage.iter().all(|o| o.get("tokenComponentsAvailable") == Some(&Value::Bool(true))) {
        return 2;
    }
    if usage
        .iter()
        .any(|o| n(o, "cacheReadTokens") > 0.0 || n(o, "cacheWriteTokens") > 0.0 || n(o, "outputTokens") > 0.0)
    {
        1
    } else {
        0
    }
}

/// `liveDayIsGreater`.
fn live_day_is_greater(incoming: &Value, previous: &Value) -> bool {
    let (it, pt) = (day_tokens(incoming), day_tokens(previous));
    if it != pt {
        return it > pt;
    }
    let q = day_component_quality(incoming) - day_component_quality(previous);
    if q != 0 {
        return q > 0;
    }
    day_cost(incoming) != day_cost(previous)
}

/// `withReconciledGraphCosts`.
fn with_reconciled_graph_costs(
    day: &Value,
    graph_day: &Value,
    live_day: &Value,
    reprice: bool,
    revision: Option<&str>,
) -> Value {
    let mut changed = false;
    let graph_obs = days_of(graph_day, "observations");
    let live_obs = days_of(live_day, "observations");
    let mut out_obs = Map::new();
    for (key, o) in days_of(day, "observations") {
        let g = graph_obs.get(&key);
        let l = live_obs.get(&key);
        let revision_changed =
            revision.is_some() && l.and_then(|l| l.get("pricingRevision")).and_then(Value::as_str) != revision;
        let use_graph = reprice || revision_changed;
        let is_cursor = normalize_tokscale_client_name(&js_str(o.get("client"))).as_deref() == Some("grok"); // Cursor merged into Grok
        let (Some(g), Some(l)) = (g, l) else {
            out_obs.insert(key, o);
            continue;
        };
        if (!use_graph && revision.is_none() && !is_cursor) || n(g, "tokens") != n(l, "tokens") {
            out_obs.insert(key, o);
            continue;
        }
        let cost = if use_graph || (is_cursor && n(g, "cost") > 0.0) { g.get("cost") } else { l.get("cost") }
            .cloned()
            .unwrap_or(json!(0));
        if num(Some(&cost)) == n(&o, "cost")
            && (revision.is_none() || o.get("pricingRevision").and_then(Value::as_str) == revision)
        {
            out_obs.insert(key, o);
            continue;
        }
        changed = true;
        let mut next = obj(&o);
        next.insert("cost".into(), cost);
        if let Some(rev) = revision {
            next.insert("pricingRevision".into(), json!(rev));
        }
        out_obs.insert(key, Value::Object(next));
    }
    if !changed {
        return day.clone();
    }
    let mut out = obj(day);
    out.insert("observations".into(), Value::Object(out_obs));
    Value::Object(out)
}

/// `mergeLiveDayMetadata`.
fn merge_live_day_metadata(live: &Value, previous_day: Option<&Value>) -> Value {
    let Some(prev_day) = previous_day else { return live.clone() };
    let prev_obs = days_of(prev_day, "observations");
    let has_summary = get(live, "componentSummary").is_some();
    let mut out_obs = Map::new();
    for (key, o) in days_of(live, "observations") {
        let Some(p) = prev_obs.get(&key) else {
            out_obs.insert(key, o);
            continue;
        };
        let mut next = obj(&o);
        next.insert("messages".into(), f(n(&o, "messages").max(n(p, "messages"))));
        let reasoning = n(&o, "reasoningTokens").max(n(p, "reasoningTokens"));
        if reasoning > 0.0 {
            next.insert("reasoningTokens".into(), f(reasoning));
        }
        if !has_summary {
            let (it, pt) = (n(&o, "tokens"), n(p, "tokens"));
            let retain = it >= pt;
            let prev_unc = pt.min(n(p, "unclassifiedTokens"));
            let unc = if retain { prev_unc + (it - pt) } else { it };
            if retain && pt - prev_unc > 0.0 {
                for k in ["cacheReadTokens", "cacheWriteTokens", "outputTokens"] {
                    next.insert(k.into(), f(n(p, k)));
                }
            }
            next.insert("unclassifiedTokens".into(), f(unc));
            next.insert("tokenComponentsAvailable".into(), json!(unc == 0.0));
        }
        out_obs.insert(key, Value::Object(next));
    }
    let mut out = obj(live);
    out.insert("activeTimeMs".into(), f(n(live, "activeTimeMs").max(n(prev_day, "activeTimeMs"))));
    out.insert("observations".into(), Value::Object(out_obs));
    Value::Object(out)
}

/// `captureLiveDay`.
fn capture_live_day(previous: Option<&Value>, period: &Period, options: &ArchiveOptions) -> Option<Value> {
    let date: String = options.today_key.chars().take(10).collect();
    let Some(mut incoming) = period_live_day(period, &date) else { return previous.cloned() };
    if let Some(rev) = &options.pricing_revision
        && let Some(Value::Object(obs)) = incoming.get_mut("observations")
    {
        for o in obs.values_mut() {
            o["pricingRevision"] = json!(rev);
        }
    }
    let Some(previous) = previous else { return Some(incoming) };
    let equal = day_tokens(&incoming) == day_tokens(previous);
    let prev_obs = days_of(previous, "observations");
    let inc_obs = days_of(&incoming, "observations");
    let revision_changed = equal
        && options.pricing_revision.as_deref().is_some_and(|rev| {
            prev_obs.values().any(|o| o.get("pricingRevision").and_then(Value::as_str) != Some(rev))
        });
    let attribution_changed = equal
        && (inc_obs.len() != prev_obs.len()
            || inc_obs.iter().any(|(k, o)| prev_obs.get(k).map(|p| n(p, "tokens")) != Some(n(o, "tokens"))));
    if !live_day_is_greater(&incoming, previous) && !revision_changed && !attribution_changed {
        return Some(previous.clone());
    }
    let mut selected = incoming.clone();
    if equal && day_component_quality(&incoming) < day_component_quality(previous) {
        selected = merge_live_day_metadata(&incoming, Some(previous));
        if !attribution_changed && let Some(s) = get(previous, "componentSummary") {
            selected["componentSummary"] = s.clone();
        }
    }
    Some(selected)
}

/// `captureLiveDays`: the in-memory live maximum (watch ticks).
pub fn capture_live_days(
    live_days: &Map<String, Value>,
    period: &Period,
    options: &ArchiveOptions,
) -> Map<String, Value> {
    let date: String = options.today_key.chars().take(10).collect();
    let mut next = live_days.clone();
    if is_day_key(&date) {
        next.retain(|d, _| d.as_str() <= date.as_str());
    }
    if let Some(selected) = capture_live_day(next.get(&date), period, options) {
        next.insert(date, selected);
    }
    next
}

/// `captureLiveDailyHistory`.
pub fn capture_live_daily_history(existing: &Value, period: &Period, options: &ArchiveOptions) -> Value {
    if let Some(zone) = &options.time_zone {
        let plain = ArchiveOptions { time_zone: None, ..options.clone() };
        return capture_calendar(existing, zone, &options.today_key, None, |scope, _, _| {
            capture_live_daily_history(&scope, period, &plain)
        });
    }
    let mut archive = obj(&normalize_archive(existing));
    let date: String = options.today_key.chars().take(10).collect();
    if is_day_key(&date)
        && let Some(Value::Object(live)) = archive.get_mut("liveDays")
    {
        live.retain(|d, _| d.as_str() <= date.as_str());
    }
    let previous = archive.get("liveDays").and_then(|l| l.get(&date)).cloned();
    let selected = capture_live_day(previous.as_ref(), period, options);
    if let Some(selected) = selected
        && Some(&selected) != previous.as_ref()
    {
        let mut live = archive.get("liveDays").and_then(Value::as_object).cloned().unwrap_or_default();
        live.insert(date, selected);
        archive.insert("liveDays".into(), Value::Object(live));
    }
    Value::Object(archive)
}

/// `graphTimeMetrics`.
fn graph_time_metrics(graphs: &[Value], active: f64) -> Option<Value> {
    let source = graphs_array(graphs)
        .into_iter()
        .find_map(|g| get(g, "timeMetrics").or_else(|| get(g, "time_metrics")).filter(|v| v.is_object()))?;
    let mut out = obj(source);
    out.insert("totalActiveTimeMs".into(), f(n2(source, "totalActiveTimeMs", "total_active_time_ms").max(active)));
    Some(Value::Object(out))
}

fn contributions_of(graph: &Value) -> Vec<Value> {
    graph.get("contributions").and_then(Value::as_array).cloned().unwrap_or_default()
}

/// `graphFromDailyHistoryArchive`: the graph History is built from — the
/// scan's days with every archived and live day overlaid.
pub fn graph_from_archive(graphs: &[Value], archive: &Value, options: &ArchiveOptions) -> Value {
    if let Some(zone) = &options.time_zone {
        let normalized = normalize_archive(archive);
        let scope = normalized.get("calendars").and_then(|c| c.get(zone)).cloned();
        let since = scope
            .as_ref()
            .map(|s| js_str(s.get("since")))
            .filter(|s| !s.is_empty())
            .unwrap_or(options.today_key.clone());
        let plain = ArchiveOptions { time_zone: None, ..options.clone() };
        let visible = graph_from_archive(graphs, scope.as_ref().unwrap_or(&Value::Null), &plain);
        let mut days: BTreeMap<String, Value> =
            contributions_of(&visible).into_iter().map(|r| (js_str(r.get("date")), r)).collect();
        for row in contributions_of(&graph_from_archive(&[], &normalized, &plain)) {
            let d = js_str(row.get("date"));
            if d < since {
                days.insert(d, row);
            }
        }
        let selected = normalized.get("selectedCalendars").cloned().unwrap_or(Value::Null);
        for (z, retained) in days_of(&normalized, "calendars") {
            for row in contributions_of(&graph_from_archive(&[], &retained, &plain)) {
                let d = js_str(row.get("date"));
                if d < since && selected.get(&d).and_then(Value::as_str) == Some(z.as_str()) {
                    days.insert(d, row);
                }
            }
        }
        let contributions: Vec<Value> = days.into_values().collect();
        let active: f64 = contributions.iter().map(|d| n(d, "activeTimeMs")).sum();
        let mut out = obj(&visible);
        out.insert("contributions".into(), Value::Array(contributions));
        if let Some(tm) = graph_time_metrics(graphs, active) {
            out.insert("timeMetrics".into(), tm);
        }
        return Value::Object(out);
    }
    let normalized = normalize_archive(archive);
    let mut current = observations_from_graphs(graphs, Some(&normalized));
    let today: String = options.today_key.chars().take(10).collect();
    let has_today = is_day_key(&today);
    for (date, day) in days_of(&normalized, "days") {
        if has_today && date.as_str() > today.as_str() {
            continue;
        }
        current.insert(date, day);
    }
    for (date, live) in days_of(&normalized, "liveDays") {
        if has_today && date.as_str() > today.as_str() {
            continue;
        }
        let next = match current.get(&date) {
            None => live,
            Some(prev) => {
                let selected = if live_day_is_greater(&live, prev) {
                    merge_live_day_metadata(&live, Some(prev))
                } else {
                    prev.clone()
                };
                with_reconciled_graph_costs(&selected, prev, &live, options.reprice, None)
            }
        };
        current.insert(date, next);
    }
    let contributions: Vec<Value> = current
        .into_values()
        .map(|day| {
            let mut obs: Vec<Value> = days_of(&day, "observations").into_values().collect();
            obs.sort_by_key(observation_key);
            let clients: Vec<Value> = obs
                .iter()
                .map(|o| {
                    let (cr, cw, out) = (n(o, "cacheReadTokens"), n(o, "cacheWriteTokens"), n(o, "outputTokens"));
                    let mut c = Map::new();
                    c.insert("client".into(), o["client"].clone());
                    c.insert("modelId".into(), o["modelId"].clone());
                    if let Some(p) = get(o, "providerId") {
                        c.insert("providerId".into(), p.clone());
                    }
                    c.insert(
                        "tokens".into(),
                        json!({ "input": f((n(o, "tokens") - out - cr - cw).max(0.0)), "output": f(out), "cacheRead": f(cr), "cacheWrite": f(cw), "reasoning": 0 }),
                    );
                    c.insert("tokenComponentsAvailable".into(), json!(o.get("tokenComponentsAvailable") == Some(&Value::Bool(true))));
                    if n(o, "unclassifiedTokens") > 0.0 {
                        c.insert("unclassifiedTokens".into(), f(n(o, "unclassifiedTokens")));
                    }
                    c.insert("cost".into(), o.get("cost").cloned().unwrap_or(json!(0)));
                    c.insert("messages".into(), o.get("messages").cloned().unwrap_or(json!(0)));
                    Value::Object(c)
                })
                .collect();
            let mut row = Map::new();
            row.insert("date".into(), day["date"].clone());
            row.insert("activeTimeMs".into(), day.get("activeTimeMs").cloned().unwrap_or(json!(0)));
            if let Some(s) = get(&day, "componentSummary") {
                row.insert("tokenComponentSummary".into(), s.clone());
            }
            row.insert("clients".into(), Value::Array(clients));
            Value::Object(row)
        })
        .collect();
    let active: f64 = contributions.iter().map(|d| n(d, "activeTimeMs")).sum();
    let mut out = Map::new();
    out.insert("contributions".into(), Value::Array(contributions));
    if let Some(tm) = graph_time_metrics(graphs, active) {
        out.insert("timeMetrics".into(), tm);
    }
    Value::Object(out)
}

/// `mergeLiveDaysIntoArchive`.
pub fn merge_live_days_into_archive(existing: &Value, live_days: &Value) -> Value {
    let mut archive = obj(&normalize_archive(existing));
    let incoming = days_of(&normalize_archive(&json!({ "liveDays": live_days })), "liveDays");
    for (date, live) in incoming {
        let prev = archive.get("liveDays").and_then(|l| l.get(&date)).cloned();
        if prev.as_ref().is_none_or(|p| live_day_is_greater(&live, p)) {
            let mut l = archive.get("liveDays").and_then(Value::as_object).cloned().unwrap_or_default();
            l.insert(date, live);
            archive.insert("liveDays".into(), Value::Object(l));
        }
    }
    Value::Object(archive)
}

/// `validateDailyHistoryArchiveDocument`.
fn validate_document(value: &Value, file: &Path) -> Result<()> {
    let fail = |why: &str| -> Result<()> { bail!("Could not parse JSON in {}: {why}", file.display()) };
    let Some(o) = value.as_object() else { return fail("archive root must be an object") };
    for key in ["days", "liveDays", "calendars", "selectedCalendars"] {
        if let Some(v) = o.get(key)
            && !v.is_object()
        {
            return fail(&format!("{key} must be an object"));
        }
    }
    let calendars = o.get("calendars").and_then(Value::as_object);
    if let Some(active) = o.get("activeCalendar") {
        match active.as_str() {
            Some(a) if calendars.is_some_and(|c| c.contains_key(a)) => {}
            _ => return fail("active calendar is missing"),
        }
    }
    if let Some(sel) = o.get("selectedCalendars").and_then(Value::as_object) {
        for (date, zone) in sel {
            if !is_day_key(date) || !zone.as_str().is_some_and(|z| calendars.is_some_and(|c| c.contains_key(z))) {
                return fail(&format!("invalid calendar selection {date}"));
            }
        }
    }
    for (zone, scope) in calendars.into_iter().flatten() {
        if !scope.get("since").and_then(Value::as_str).is_some_and(is_day_key) || scope.get("calendars").is_some() {
            return fail(&format!("invalid calendar scope {zone}"));
        }
        validate_document(scope, file)?;
        if zone.parse::<chrono_tz_check::Zone>().is_err() {
            return fail(&format!("invalid calendar timezone {zone}"));
        }
    }
    Ok(())
}

/// Minimal IANA zone check (`Intl.DateTimeFormat` would throw on garbage).
mod chrono_tz_check {
    pub struct Zone;
    impl std::str::FromStr for Zone {
        type Err = ();
        fn from_str(s: &str) -> Result<Self, ()> {
            let ok = s == "UTC"
                || (!s.is_empty()
                    && s.len() <= 64
                    && s.split('/')
                        .all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || "_-+".contains(c))));
            if ok { Ok(Zone) } else { Err(()) }
        }
    }
}

fn read_file(path: &Path) -> Result<Option<Value>> {
    let content = match std::fs::read_to_string(path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if content.trim().is_empty() {
        bail!("Could not parse JSON in {}: archive is empty", path.display());
    }
    let parsed: Value = serde_json::from_str(&content)
        .map_err(|e| anyhow::anyhow!("Could not parse JSON in {}: {e}", path.display()))?;
    validate_document(&parsed, path)?;
    Ok(Some(normalize_archive(&parsed)))
}

fn write_atomic(path: &Path, value: &Value) -> Result<()> {
    use std::io::Write;
    let dir = path.parent().context("archive path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("archive"),
        std::process::id()
    ));
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(serde_json::to_string_pretty(value)?.as_bytes())?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// The archive store: `rs-daily-history-calendars.json`, seeded read-only
/// from the installed app's archive.
#[derive(Debug, Clone)]
pub struct DailyHistoryArchive {
    path: PathBuf,
    upstream_dir: Option<PathBuf>,
}

impl DailyHistoryArchive {
    pub fn in_data_dir(dir: &Path) -> Self {
        Self { path: dir.join(FILE_NAME), upstream_dir: Some(dir.to_path_buf()) }
    }

    pub fn with_paths(path: PathBuf, upstream_dir: Option<PathBuf>) -> Self {
        Self { path, upstream_dir }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `readDailyHistoryArchive`: ours, else the installed app's calendar
    /// archive, else its legacy archive (both read-only), else empty.
    pub fn read(&self) -> Result<Value> {
        if let Some(v) = read_file(&self.path)? {
            return Ok(v);
        }
        if let Some(dir) = &self.upstream_dir {
            for name in [UPSTREAM_FILE_NAME, UPSTREAM_LEGACY_FILE_NAME] {
                let upstream = dir.join(name);
                if upstream == self.path {
                    continue;
                }
                if let Ok(Some(v)) = read_file(&upstream) {
                    return Ok(v);
                }
            }
        }
        Ok(normalize_archive(&json!({})))
    }

    fn write(&self, archive: &Value) -> Result<()> {
        write_atomic(&self.path, &normalize_archive(archive))
    }

    /// `clearDailyHistoryArchive` (ours only).
    pub fn clear(&self) -> Result<bool> {
        match std::fs::remove_file(&self.path) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    /// `retainDailyHistory`: capture a fresh graph, write when it changed
    /// (rebased on the latest file), and return the graph History is built
    /// from plus the scope's live days (`onQoderLiveDays`).
    pub fn retain(
        &self,
        graphs: &[Value],
        live_days: &Map<String, Value>,
        options: &ArchiveOptions,
        write_enabled: bool,
    ) -> Result<(Value, Map<String, Value>)> {
        let live = Value::Object(live_days.clone());
        let capture = |archive: &Value| {
            let base = if options.time_zone.is_some() {
                archive.clone()
            } else {
                merge_live_days_into_archive(archive, &live)
            };
            capture_daily_history_archive(&base, graphs, options)
        };
        let previous = self.read()?;
        let mut next = capture(&previous);
        if write_enabled && previous != next {
            let latest = self.read()?;
            next = capture(&latest);
            if latest != next {
                self.write(&next)?;
            }
        }
        let graph = graph_from_archive(graphs, &next, options);
        let scope = match &options.time_zone {
            Some(z) => next.get("calendars").and_then(|c| c.get(z)).cloned().unwrap_or(Value::Null),
            None => next,
        };
        Ok((graph, days_of(&scope, "liveDays")))
    }

    /// `retainLiveDailyHistory`: capture Today's period as the live day.
    /// Write-disabled ticks with a known live map only update it in memory.
    /// Returns the scope's live days.
    pub fn retain_live(
        &self,
        period: &Period,
        live_days: &Map<String, Value>,
        options: &ArchiveOptions,
        write_enabled: bool,
    ) -> Result<Map<String, Value>> {
        if !write_enabled && !live_days.is_empty() {
            return Ok(capture_live_days(live_days, period, options));
        }
        let live = Value::Object(live_days.clone());
        let capture = |archive: &Value| {
            let base = if options.time_zone.is_some() {
                archive.clone()
            } else {
                merge_live_days_into_archive(archive, &live)
            };
            capture_live_daily_history(&base, period, options)
        };
        let previous = self.read()?;
        let mut next = capture(&previous);
        if write_enabled && previous != next {
            let latest = self.read()?;
            next = capture(&latest);
            if latest != next {
                self.write(&next)?;
            }
        }
        let scope = match &options.time_zone {
            Some(z) => next.get("calendars").and_then(|c| c.get(z)).cloned().unwrap_or(Value::Null),
            None => next,
        };
        Ok(days_of(&scope, "liveDays"))
    }

    /// `archivedHistory`: the archive alone, read-only, for a cold start
    /// (`activeDaysComplete: false`). `None` when it holds no days.
    pub fn archived_history(&self, time_zone: &str, today_key: &str) -> Option<History> {
        let archive = self.read().ok()?;
        let options =
            ArchiveOptions { time_zone: Some(time_zone.into()), today_key: today_key.into(), ..Default::default() };
        let graph = graph_from_archive(&[], &archive, &options);
        let history = history::normalize_history(&history::parse_graph(&graph), today_key, history::DEFAULT_CAP_DAYS);
        (!history.daily.is_empty() || !history.monthly.is_empty()).then_some(history)
    }
}

/// `qoderMigrationWatchSources(...).some(exists)`: a Qoder session
/// migration ledger exists, so History must reconcile Qoder's day snapshot.
pub fn qoder_migration_ledger_present(home: &Path) -> bool {
    let mut roots = vec![home.join("Library/Application Support"), home.join("AppData/Roaming"), home.join(".config")];
    if cfg!(windows)
        && let Ok(app) = std::env::var("APPDATA")
    {
        roots.push(PathBuf::from(app));
    }
    if cfg!(target_os = "linux")
        && let Ok(x) = std::env::var("XDG_CONFIG_HOME")
        && Path::new(&x).is_absolute()
    {
        roots.push(PathBuf::from(x));
    }
    roots.iter().any(|root| {
        std::fs::read_dir(root).is_ok_and(|it| {
            it.flatten().any(|e| {
                e.file_name().to_str().is_some_and(|n| n.to_ascii_lowercase().starts_with("com.qoder."))
                    && e.path().join("sessionMigration.sqlite").is_file()
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::period_from_report;

    fn graph(date: &str, client: &str, model: &str, input: u64) -> Value {
        json!({ "contributions": [{ "date": date, "activeTimeMs": 5, "clients": [
            { "client": client, "modelId": model, "tokens": { "input": input, "output": 10, "cacheRead": 0, "cacheWrite": 0 }, "cost": 1.5, "messages": 2 }
        ]}]})
    }

    fn opts(today: &str) -> ArchiveOptions {
        ArchiveOptions { time_zone: Some("Asia/Shanghai".into()), today_key: today.into(), ..Default::default() }
    }

    #[test]
    fn archive_keeps_days_the_scan_no_longer_sees() {
        let a =
            capture_daily_history_archive(&json!({}), &[graph("2026-12-01", "claude", "m", 90)], &opts("2026-12-02"));
        let scope = &a["calendars"]["Asia/Shanghai"];
        assert_eq!(scope["since"], "2026-12-02");
        assert_eq!(scope["days"]["2026-12-01"]["clientIdentityGeneration"], 2);
        assert_eq!(a["selectedCalendars"]["2026-12-01"], "Asia/Shanghai");
        // Next scan no longer reports 12-01: the graph still has it.
        let g = graph_from_archive(&[json!({ "contributions": [] })], &a, &opts("2026-12-03"));
        let rows = g["contributions"].as_array().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["clients"][0]["tokens"]["input"], 90);
        let parsed = history::parse_graph(&g);
        assert_eq!(parsed.contributions[0].tokens, 100);
        // A smaller later observation of the same day does not shrink it.
        let b = capture_daily_history_archive(&a, &[graph("2026-12-01", "claude", "m", 10)], &opts("2026-12-03"));
        assert_eq!(
            b["calendars"]["Asia/Shanghai"]["days"]["2026-12-01"]["observations"]["[\"claude\",\"m\"]"]["tokens"],
            100
        );
    }

    #[test]
    fn pre_split_days_fold_omp_into_pi() {
        let legacy = json!({ "days": { "2026-11-01": { "date": "2026-11-01", "observations": [{ "client": "pi", "modelId": "m", "tokens": 50 }] } } });
        let a = capture_daily_history_archive(
            &legacy,
            &[graph("2026-11-01", "omp", "m", 90)],
            &ArchiveOptions { today_key: "2026-12-01".into(), ..Default::default() },
        );
        let day = &a["days"]["2026-11-01"];
        assert!(day.get("clientIdentityGeneration").is_none());
        assert_eq!(day["observations"]["[\"pi\",\"m\"]"]["tokens"], 100);
        assert!(day["observations"].get("[\"omp\",\"m\"]").is_none());
    }

    #[test]
    fn live_day_keeps_the_largest_today() {
        let p = |input: u64| {
            period_from_report(
                &json!({ "entries": [{ "client": "codex", "model": "gpt", "input": input, "output": 1, "cost": 0.5 }] }),
            )
        };
        let o = ArchiveOptions { today_key: "2026-12-05".into(), ..Default::default() };
        let a = capture_live_daily_history(&json!({}), &p(100), &o);
        let b = capture_live_daily_history(&a, &p(40), &o);
        assert_eq!(b["liveDays"]["2026-12-05"]["observations"]["[\"codex\",\"gpt\"]"]["tokens"], 101);
        let g = graph_from_archive(&[], &b, &o);
        assert_eq!(history::parse_graph(&g).contributions[0].tokens, 101);
    }

    #[test]
    fn store_never_writes_the_upstream_file() {
        let dir = std::env::temp_dir().join(format!("tm-daily-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let upstream = dir.join(UPSTREAM_LEGACY_FILE_NAME);
        std::fs::write(&upstream, r#"{"version":1,"days":{"2026-01-01":{"date":"2026-01-01","observations":[{"client":"claude","modelId":"m","tokens":7}]}}}"#).unwrap();
        let before = std::fs::read(&upstream).unwrap();
        let store = DailyHistoryArchive::in_data_dir(&dir);
        let (g, _) =
            store.retain(&[graph("2026-12-01", "claude", "m", 1)], &Map::new(), &opts("2026-12-02"), true).unwrap();
        assert_eq!(std::fs::read(&upstream).unwrap(), before);
        assert!(store.path().exists());
        let dates: Vec<String> = contributions_of(&g).iter().map(|r| js_str(r.get("date"))).collect();
        assert_eq!(dates, vec!["2026-01-01", "2026-12-01"]);
        assert!(store.archived_history("Asia/Shanghai", "2026-12-02").is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
