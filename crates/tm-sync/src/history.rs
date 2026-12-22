//! Retained History across devices — upstream `src/shared/history.js`
//! (`coerceHistory`, `mergeHistories`, `historyPreview`, `historyRevision`,
//! `deviceHistoryRevision`) and `usage.js` (`historyWithAvailability`,
//! `normalizeRecordHistoryFields`, `aggregateHistory`).
//!
//! Shared by the Hub server (`GET /api/history`, the `/api/stats` History
//! fields) and the iCloud runtime. Pure: no HTTP. Records may be raw wire
//! payloads or normalized device records.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::aggregate::{is_period_expired, normalize_period_windows};
use crate::delta::{js_string, truthy};
use crate::normalize::{as_number, as_number_or, iso, js_round};
use crate::record::js_number as num;

const DEFAULT_CAP_DAYS: i64 = 370;

fn count(value: Option<&Value>) -> f64 {
    js_round(as_number(value)).max(0.0)
}

fn js_str(value: Option<&Value>) -> String {
    value.map(js_string).unwrap_or_default()
}

/// `String(value ?? '')`.
fn js_string_nullish(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(other) => js_string(other),
    }
}

/// JS string comparison (`<`) is by UTF-16 code units.
fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn utc_day_key(ms: i64) -> String {
    iso(ms).get(..10).unwrap_or_default().to_string()
}

/// `localDayKey()` on this machine.
fn local_day_key() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// `calendarDayKey`: a real calendar day or nothing.
fn calendar_day_key(value: &str) -> bool {
    value.len() == 10 && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

fn n(value: Option<&Value>) -> f64 {
    // history.js `num`: Number(value) when finite, else 0.
    match value {
        Some(Value::Number(x)) => x.as_f64().filter(|f| f.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(0.0),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    }
}

fn unpriced(value: &Value) -> f64 {
    count(value.get("unpricedTokens"))
}

fn add_unpriced(target: &mut Map<String, Value>, source: &Value) {
    let c = unpriced(source);
    if c > 0.0 {
        let next = n(target.get("unpricedTokens")) + c;
        target.insert("unpricedTokens".into(), num(next));
    }
}

fn add_field(target: &mut Map<String, Value>, key: &str, value: f64) {
    let next = n(target.get(key)) + value;
    target.insert(key.into(), num(next));
}

/// `coerceHistory`
pub fn coerce_history(raw: &Value) -> Value {
    let src = raw.as_object();
    let pick = |key: &str| src.and_then(|s| s.get(key));
    let mut h = Map::new();
    h.insert("daily".into(), pick("daily").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])));
    h.insert("monthly".into(), pick("monthly").filter(|v| v.is_array()).cloned().unwrap_or_else(|| json!([])));
    h.insert("summary".into(), pick("summary").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({})));
    if let Some(totals) = pick("dailyTotals").filter(|v| v.is_array()) {
        h.insert("dailyTotals".into(), totals.clone());
    }
    if let Some(omitted) = pick("dailyTotalsOmitted").filter(|v| v.as_f64().is_some_and(f64::is_finite)) {
        h.insert("dailyTotalsOmitted".into(), omitted.clone());
    }
    if let Some(rev) = pick("dailyTotalsRevision")
        .and_then(Value::as_str)
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()))
    {
        h.insert("dailyTotalsRevision".into(), json!(rev));
    }
    Value::Object(h)
}

/// `historyWithAvailability`
pub fn history_with_availability(history: Value, available: Option<bool>) -> Value {
    if history.is_null() || available != Some(false) {
        return history;
    }
    let mut h = history.as_object().cloned().unwrap_or_default();
    let mut summary = h.get("summary").and_then(Value::as_object).cloned().unwrap_or_default();
    summary.insert("activeDaysComplete".into(), json!(false));
    h.insert("summary".into(), Value::Object(summary));
    Value::Object(h)
}

fn day_key_add_days(key: &str, delta: i64) -> String {
    tm_core::history::day_key_add_days(key, delta)
}

fn unclassified_for(value: &Value) -> f64 {
    if value.get("unclassifiedTokens").is_some() {
        return n(value.get("tokens")).max(0.0).min(n(value.get("unclassifiedTokens")).max(0.0));
    }
    if value.get("tokenComponentsAvailable") == Some(&Value::Bool(true)) {
        0.0
    } else {
        n(value.get("tokens")).max(0.0)
    }
}

fn add_breakdown(target: &mut Map<String, Value>, source: Option<&Value>, client: bool, components: bool) {
    for (raw, v) in source.and_then(Value::as_object).into_iter().flatten() {
        let key = if client {
            tm_core::history::normalize_tokscale_client_name(raw).unwrap_or_else(|| raw.clone())
        } else {
            raw.clone()
        };
        let entry = target.entry(key).or_insert_with(|| {
            if client { json!({"tokens": 0, "cost": 0, "messages": 0}) } else { json!({"tokens": 0, "cost": 0}) }
        });
        let t = entry.as_object_mut().expect("breakdown entry");
        add_field(t, "tokens", n(v.get("tokens")));
        add_field(t, "cost", n(v.get("cost")));
        if client {
            add_field(t, "messages", n(v.get("messages")));
        }
        add_unpriced(t, v);
        if components {
            for key in ["cacheReadTokens", "cacheWriteTokens", "outputTokens"] {
                if n(v.get(key)) > 0.0 {
                    add_field(t, key, n(v.get(key)));
                }
            }
            add_field(t, "unclassifiedTokens", unclassified_for(v));
        }
    }
}

fn compact_daily_totals(days: impl IntoIterator<Item = Value>) -> Vec<Value> {
    let mut by_date: BTreeMap<String, (f64, f64, f64)> = BTreeMap::new();
    for day in days {
        let date: String = js_str(day.get("date")).chars().take(10).collect();
        if date.is_empty() {
            continue;
        }
        let e = by_date.entry(date).or_default();
        e.0 += n(day.get("tokens"));
        e.1 += n(day.get("cost"));
        e.2 += n(day.get("activeTimeMs"));
    }
    by_date
        .into_iter()
        .map(|(date, (t, c, a))| json!({"date": date, "tokens": num(t), "cost": num(c), "activeTimeMs": num(a)}))
        .collect()
}

fn intensity(value: f64, max: f64) -> i64 {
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

fn streaks(days: &[Value], today: &str) -> (i64, i64) {
    let active: BTreeSet<String> = days
        .iter()
        .filter(|d| n(d.get("tokens")) > 0.0)
        .map(|d| js_str(d.get("date")).chars().take(10).collect())
        .collect();
    let mut current = 0;
    let mut cursor: String = today.chars().take(10).collect();
    while active.contains(&cursor) {
        current += 1;
        cursor = day_key_add_days(&cursor, -1);
    }
    let (mut longest, mut run) = (0, 0);
    let mut prev: Option<String> = None;
    for key in &active {
        run = if prev.as_ref().is_some_and(|p| *key == day_key_add_days(p, 1)) { run + 1 } else { 1 };
        longest = longest.max(run);
        prev = Some(key.clone());
    }
    (current, longest)
}

/// `mergeHistories`
pub fn merge_histories(list: &[Value], today: &str) -> Value {
    // Daily union by date.
    let mut by_date: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for h in list {
        for d in h.get("daily").and_then(Value::as_array).into_iter().flatten() {
            let date = js_string_nullish(d.get("date"));
            let cur = by_date.entry(date.clone()).or_insert_with(|| {
                json!({"date": d.get("date").cloned().unwrap_or(Value::Null), "tokens": 0, "cost": 0, "messages": 0, "activeTimeMs": 0,
                    "cacheReadTokens": 0, "cacheWriteTokens": 0, "outputTokens": 0, "unclassifiedTokens": 0,
                    "tokenComponentsAvailable": true, "perClient": {}, "perModel": {}})
                .as_object()
                .cloned()
                .unwrap_or_default()
            });
            for key in
                ["tokens", "cost", "messages", "activeTimeMs", "cacheReadTokens", "cacheWriteTokens", "outputTokens"]
            {
                add_field(cur, key, n(d.get(key)));
            }
            add_unpriced(cur, d);
            add_field(cur, "unclassifiedTokens", unclassified_for(d));
            let available = cur.get("tokenComponentsAvailable") == Some(&Value::Bool(true))
                && d.get("tokenComponentsAvailable") == Some(&Value::Bool(true));
            cur.insert("tokenComponentsAvailable".into(), json!(available));
            let mut per_client = cur.get("perClient").and_then(Value::as_object).cloned().unwrap_or_default();
            add_breakdown(&mut per_client, d.get("perClient"), true, true);
            cur.insert("perClient".into(), Value::Object(per_client));
            let mut per_model = cur.get("perModel").and_then(Value::as_object).cloned().unwrap_or_default();
            add_breakdown(&mut per_model, d.get("perModel"), false, true);
            cur.insert("perModel".into(), Value::Object(per_model));
        }
    }
    let start = day_key_add_days(today, -(DEFAULT_CAP_DAYS - 1));
    let mut daily: Vec<Value> = by_date
        .into_iter()
        .filter(|(date, _)| {
            let key: String = date.chars().take(10).collect();
            key >= start && key.as_str() <= today
        })
        .map(|(_, v)| Value::Object(v))
        .collect();
    daily.sort_by(|a, b| js_cmp(&js_str(a.get("date")), &js_str(b.get("date"))));
    let max_tokens = daily.iter().map(|d| n(d.get("tokens"))).fold(0.0, f64::max);
    let max_cost = daily.iter().map(|d| n(d.get("cost"))).fold(0.0, f64::max);
    for d in &mut daily {
        let ti = intensity(n(d.get("tokens")), max_tokens);
        let ci = intensity(n(d.get("cost")), max_cost);
        d["tokenIntensity"] = json!(ti);
        d["costIntensity"] = json!(ci);
        d["intensity"] = json!(ci);
    }

    let mut by_month: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    for h in list {
        for m in h.get("monthly").and_then(Value::as_array).into_iter().flatten() {
            let month = js_string_nullish(m.get("month"));
            let cur = by_month.entry(month).or_insert_with(|| {
                json!({"month": m.get("month").cloned().unwrap_or(Value::Null), "tokens": 0, "cost": 0, "activeTimeMs": 0, "perClient": {}, "perModel": {}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            });
            for key in ["tokens", "cost", "activeTimeMs"] {
                add_field(cur, key, n(m.get(key)));
            }
            add_unpriced(cur, m);
            let mut per_client = cur.get("perClient").and_then(Value::as_object).cloned().unwrap_or_default();
            add_breakdown(&mut per_client, m.get("perClient"), true, false);
            cur.insert("perClient".into(), Value::Object(per_client));
            let mut per_model = cur.get("perModel").and_then(Value::as_object).cloned().unwrap_or_default();
            add_breakdown(&mut per_model, m.get("perModel"), false, false);
            cur.insert("perModel".into(), Value::Object(per_model));
        }
    }
    let monthly: Vec<Value> = by_month.into_values().map(Value::Object).collect();
    let complete = !list.is_empty()
        && list.iter().all(|h| {
            h.get("dailyTotals").is_some_and(Value::is_array)
                && h.pointer("/summary/activeDaysComplete") == Some(&Value::Bool(true))
        });
    let daily_totals = complete.then(|| {
        compact_daily_totals(list.iter().flat_map(|h| h["dailyTotals"].as_array().cloned().unwrap_or_default()))
    });
    let derived: &[Value] = daily_totals.as_deref().unwrap_or(&daily);
    let total_tokens: f64 = monthly.iter().map(|m| n(m.get("tokens"))).sum();
    let total_cost: f64 = monthly.iter().map(|m| n(m.get("cost"))).sum();
    let unpriced_total: f64 = monthly.iter().map(unpriced).sum();
    let messages: f64 = monthly
        .iter()
        .flat_map(|m| {
            m.get("perClient").and_then(Value::as_object).into_iter().flatten().map(|(_, v)| n(v.get("messages")))
        })
        .sum();
    let active_days = derived.iter().filter(|d| n(d.get("tokens")) > 0.0).count();
    let peak = derived.iter().map(|d| n(d.get("tokens"))).fold(0.0, f64::max);
    let (current, longest) = streaks(derived, today);
    let mut model_totals: Vec<(String, f64)> = Vec::new();
    for d in &daily {
        for (model, v) in d.get("perModel").and_then(Value::as_object).into_iter().flatten() {
            match model_totals.iter_mut().find(|(m, _)| m == model) {
                Some(e) => e.1 += n(v.get("tokens")),
                None => model_totals.push((model.clone(), n(v.get("tokens")))),
            }
        }
    }
    let mut favorite = Value::Null;
    let mut best = 0.0;
    for (model, tokens) in &model_totals {
        if *tokens > best {
            best = *tokens;
            favorite = json!(model);
        }
    }
    let source = if monthly.is_empty() { &daily } else { &monthly };
    let active_time: f64 = source.iter().map(|d| n(d.get("activeTimeMs"))).sum();
    let mut summary = Map::new();
    summary.insert("totalTokens".into(), num(total_tokens));
    summary.insert("totalCost".into(), num(total_cost));
    summary.insert("activeDays".into(), json!(active_days));
    summary.insert("activeDaysComplete".into(), json!(complete));
    summary.insert("currentStreak".into(), json!(current));
    summary.insert("longestStreak".into(), json!(longest));
    if unpriced_total > 0.0 {
        summary.insert("unpricedTokens".into(), num(unpriced_total));
    }
    summary.insert("peakDayTokens".into(), num(peak));
    summary.insert("favoriteModel".into(), favorite);
    summary.insert("messages".into(), num(messages));
    summary.insert("activeTimeMs".into(), num(active_time));
    let mut out = Map::new();
    out.insert("daily".into(), Value::Array(daily));
    if let Some(totals) = daily_totals {
        out.insert("dailyTotals".into(), Value::Array(totals));
    }
    out.insert("monthly".into(), Value::Array(monthly));
    out.insert("summary".into(), Value::Object(summary));
    Value::Object(out)
}

fn plausible_producer_day(key: &str, now: i64) -> bool {
    key >= utc_day_key(now - 12 * 3_600_000).as_str() && key <= utc_day_key(now + 14 * 3_600_000).as_str()
}

/// `period?.totalTokens ?? period?.total_tokens`.
fn period_tokens(period: Option<&Value>) -> Option<&Value> {
    period.and_then(|a| a.get("totalTokens").filter(|v| !v.is_null()).or_else(|| a.get("total_tokens")))
}

/// `normalizeRecordHistoryFields`: the fields History aggregation reads from
/// a device record, normalized exactly as `normalizeDeviceRecord` does.
pub fn normalize_record_history_fields(record: &Value, now_ms: i64) -> Value {
    let now_iso = iso(now_ms);
    let pick = |k: &str| record.get(k).filter(|v| truthy(v)).cloned().unwrap_or_else(|| json!(now_iso));
    let mut fields = Map::new();
    fields.insert("updatedAt".into(), pick("updatedAt"));
    fields.insert("receivedAt".into(), pick("receivedAt"));
    let available = record.get("historyAvailable");
    if let Some(v) = available {
        fields.insert("historyAvailable".into(), json!(v == &Value::Bool(true)));
    }
    if let Some(h) = record.get("history") {
        let history = if h.is_null() { Value::Null } else { coerce_history(h) };
        // Only an explicit `false` marks the History incomplete.
        let flag = available.map(|v| v != &Value::Bool(false));
        fields.insert("history".into(), history_with_availability(history, flag));
    }
    if let Some(w) = record.get("periodWindows").and_then(normalize_period_windows) {
        fields.insert("periodWindows".into(), w);
    }
    Value::Object(fields)
}

/// `aggregateHistory(devices, {todayKey})`: the merged History of every
/// stored device (offline devices included; deletion is the boundary).
pub fn aggregate_history<'a>(
    devices: impl IntoIterator<Item = &'a Value>,
    today_key: Option<&str>,
    now_ms: i64,
) -> Value {
    let explicit = today_key.filter(|k| calendar_day_key(k));
    let mut histories: Vec<Value> = Vec::new();
    let mut reported_today = String::new();
    for record in devices {
        let normalized = normalize_record_history_fields(record, now_ms);
        let period = |name: &str| {
            record.get(name).filter(|p| truthy(p)).or_else(|| record.get("periods").and_then(|p| p.get(name)))
        };
        let mut total = if record.get("allTimeTokensUnavailable") == Some(&Value::Bool(true)) {
            f64::NAN
        } else {
            as_number_or(period_tokens(period("allTime")), f64::NAN)
        };
        // Older stored records may have defaulted a missing lifetime counter to zero.
        if total == 0.0 && ["today", "month"].iter().any(|name| as_number(period_tokens(period(name))) > 0.0) {
            total = f64::NAN;
        }
        let history = match normalized.get("history") {
            None | Some(Value::Null) => {
                if !total.is_finite() || js_round(total) > 0.0 {
                    histories.push(json!({"daily": [], "monthly": [], "summary": {"activeDaysComplete": false}}));
                }
                continue;
            }
            Some(h) => h,
        };
        let empty = |key: &str| history.get(key).and_then(Value::as_array).is_none_or(Vec::is_empty);
        if history.pointer("/summary/activeDaysComplete") != Some(&Value::Bool(true))
            && total == 0.0
            && empty("daily")
            && empty("monthly")
            && empty("dailyTotals")
            && !history.get("dailyTotalsOmitted").is_some_and(truthy)
            && as_number(history.pointer("/summary/activeDays")) == 0.0
            && as_number(history.pointer("/summary/totalTokens")) == 0.0
        {
            continue;
        }
        histories.push(history.clone());
        if empty("daily") {
            continue;
        }
        let reported = js_str(normalized.pointer("/periodWindows/today/key"));
        if !calendar_day_key(&reported) {
            continue;
        }
        let floor =
            if is_period_expired(&normalized, "today", now_ms) { day_key_add_days(&reported, 1) } else { reported };
        if floor > reported_today && plausible_producer_day(&floor, now_ms) {
            reported_today = floor;
        }
    }
    let today = match explicit {
        Some(k) => k.to_string(),
        None if !reported_today.is_empty() => reported_today,
        None => local_day_key(),
    };
    merge_histories(&histories, &today)
}

/// `historyPreview`
pub fn history_preview(history: &Value) -> Value {
    let h = coerce_history(history);
    let missing = |row: &Value, out: &mut Map<String, Value>| {
        let u = unpriced(row);
        if u > 0.0 {
            out.insert("unpricedTokens".into(), num(u));
        }
    };
    let tail = |key: &str, count: usize| -> Vec<Value> {
        let rows = h[key].as_array().cloned().unwrap_or_default();
        let skip = rows.len().saturating_sub(count);
        rows.into_iter().skip(skip).collect()
    };
    let daily: Vec<Value> = tail("daily", 30)
        .iter()
        .map(|d| {
            let mut o = Map::new();
            o.insert("date".into(), d.get("date").cloned().unwrap_or(Value::Null));
            o.insert("tokens".into(), num(n(d.get("tokens"))));
            o.insert("cost".into(), num(n(d.get("cost"))));
            o.insert("activeTimeMs".into(), num(n(d.get("activeTimeMs"))));
            missing(d, &mut o);
            Value::Object(o)
        })
        .collect();
    let monthly: Vec<Value> = tail("monthly", 12)
        .iter()
        .map(|m| {
            let mut o = Map::new();
            o.insert("month".into(), m.get("month").cloned().unwrap_or(Value::Null));
            o.insert("tokens".into(), num(n(m.get("tokens"))));
            o.insert("cost".into(), num(n(m.get("cost"))));
            o.insert("activeTimeMs".into(), num(n(m.get("activeTimeMs"))));
            missing(m, &mut o);
            Value::Object(o)
        })
        .collect();
    json!({"daily": daily, "monthly": monthly, "summary": h["summary"]})
}

fn stable_json(value: &Value, out: &mut String) {
    match value {
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                stable_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_by(|a, b| js_cmp(a, b));
            out.push('{');
            for (i, key) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*key).clone()).to_string());
                out.push(':');
                stable_json(&map[*key], out);
            }
            out.push('}');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// `stableRevision`: two FNV-style 32-bit hashes over UTF-16 code units.
pub fn stable_revision(value: &Value) -> String {
    let mut source = String::new();
    stable_json(value, &mut source);
    let (mut first, mut second) = (0x811c_9dc5_u32, 0x9e37_79b9_u32);
    for code in source.encode_utf16() {
        first = (first ^ u32::from(code)).wrapping_mul(0x0100_0193);
        second = (second ^ u32::from(code)).wrapping_mul(0x85eb_ca6b);
    }
    format!("{first:08x}{second:08x}")
}

pub fn history_revision(history: &Value) -> String {
    stable_revision(&coerce_history(history))
}

/// `deviceHistoryRevision`: changes when any device's History presence,
/// availability or content changes.
pub fn device_history_revision<'a>(devices: impl IntoIterator<Item = &'a Value>) -> String {
    let mut entries: Vec<(String, Value)> = devices
        .into_iter()
        .filter_map(|record| {
            let raw = record.get("deviceId").filter(|v| truthy(v)).or_else(|| record.get("id"));
            let id = js_str(raw).trim().to_string();
            if id.is_empty() {
                return None;
            }
            let available = record.get("historyAvailable").map_or(json!("missing"), |v| json!(*v == Value::Bool(true)));
            let history = match record.get("history") {
                None => json!("missing"),
                Some(Value::Null) => json!("unavailable"),
                Some(h) => json!(history_revision(h)),
            };
            Some((id.clone(), json!({"deviceId": id, "historyAvailable": available, "history": history})))
        })
        .collect();
    entries.sort_by(|a, b| tm_core::projects::locale_cmp(&a.0, &b.0));
    stable_revision(&Value::Array(entries.into_iter().map(|(_, v)| v).collect()))
}

/// The History fields of a stats snapshot (`historyPreview`,
/// `historyRevision`, `deviceHistoryRevision`), as the iCloud runtime's
/// `buildStats` adds them. With History disabled the merge runs over no
/// devices; the device revision always covers every record.
pub fn history_stats(records: &[Value], history_enabled: bool, now_ms: i64) -> Map<String, Value> {
    let history = aggregate_history(if history_enabled { records } else { &[] }, None, now_ms);
    let mut out = Map::new();
    out.insert("historyPreview".into(), history_preview(&history));
    out.insert("historyRevision".into(), json!(history_revision(&history)));
    out.insert("deviceHistoryRevision".into(), json!(device_history_revision(records)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_revision_matches_upstream_shape() {
        // stableJson sorts keys, so insertion order never changes the token.
        assert_eq!(
            stable_revision(&json!({"b": 1, "a": [true, null]})),
            stable_revision(&json!({"a": [true, null], "b": 1}))
        );
        assert_eq!(stable_revision(&json!({})).len(), 16);
    }

    #[test]
    fn merge_unions_days_and_requires_complete_totals() {
        let a = json!({"daily": [{"date": "2026-05-01", "tokens": 2, "cost": 1}], "monthly": [{"month": "2026-05", "tokens": 2, "cost": 1}],
            "dailyTotals": [{"date": "2026-05-01", "tokens": 2, "cost": 1}], "summary": {"activeDaysComplete": true}});
        let b = json!({"daily": [{"date": "2026-05-01", "tokens": 3, "cost": 1}], "monthly": [{"month": "2026-05", "tokens": 3, "cost": 1}], "summary": {}});
        let merged = merge_histories(&[a.clone(), b], "2026-05-02");
        assert_eq!(merged["daily"][0]["tokens"], 5);
        assert_eq!(merged["summary"]["activeDaysComplete"], false);
        assert!(merged.get("dailyTotals").is_none());
        let complete = merge_histories(&[a.clone(), a], "2026-05-01");
        assert_eq!(complete["summary"]["activeDays"], 1);
        assert_eq!(complete["summary"]["currentStreak"], 1);
        assert_eq!(complete["dailyTotals"][0]["tokens"], 4);
    }
}
