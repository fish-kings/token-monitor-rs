//! The Hub's shared subscription list — the document half of upstream
//! `src/shared/subscriptionDisplay.js` (`normalizeSubscription`,
//! `subscriptionDocument`, `isStaleSubscriptionWrite`,
//! `findUnsupportedCurrency`). Display derivations stay in the app.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::json::{iso_from_ms, js_string_nullish, now_iso, now_ms, parse_ms_text};
use tm_sync::normalize::js_round as round;

pub const SUBSCRIPTION_DOCUMENT_VERSION: i64 = 2;
const MAX_CUSTOM_ICON_LENGTH: usize = 24 * 1024;
const PNG_DATA_PREFIX: &str = "data:image/png;base64,";
const CUSTOM_ICON_PNG_HEADER: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABA";

fn clean(value: Option<&Value>) -> String {
    js_string_nullish(value).trim().to_string()
}

fn finite(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()).or(if s.trim().is_empty() {
            Some(0.0)
        } else {
            None
        }),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn random_suffix() -> String {
    uuid::Uuid::new_v4().simple().to_string()[..4].to_string()
}

fn generated_id(prefix: &str) -> String {
    format!("{prefix}_{}_{}", now_ms(), random_suffix())
}

fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month == 12 { (year + 1, 1) } else { (year, month + 1) };
    chrono::NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt()).map_or(31, |d| chrono::Datelike::day(&d))
}

fn parse_date(value: &str) -> Option<(i32, u32, u32)> {
    let t = value.trim();
    if t.len() != 10
        || !t.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
    {
        return None;
    }
    let (y, m, d) = (t[0..4].parse().ok()?, t[5..7].parse().ok()?, t[8..10].parse().ok()?);
    ((1..=12).contains(&m) && d >= 1 && d <= days_in_month(y, m)).then_some((y, m, d))
}

fn normalize_date(value: Option<&Value>) -> Option<String> {
    let t = clean(value);
    parse_date(&t).map(|_| t)
}

fn add_months(anchor: (i32, u32, u32), months: i64) -> String {
    let total = i64::from(anchor.0) * 12 + i64::from(anchor.1) - 1 + months;
    let year = total.div_euclid(12) as i32;
    let month = (total.rem_euclid(12) + 1) as u32;
    format!("{year:04}-{month:02}-{:02}", anchor.2.min(days_in_month(year, month)))
}

fn normalize_interval(value: Option<&Value>) -> &'static str {
    if clean(value).to_lowercase() == "year" { "year" } else { "month" }
}

fn normalize_interval_count(value: Option<&Value>) -> i64 {
    finite(value).map_or(1, |c| (round(c) as i64).clamp(1, 24))
}

fn normalize_amount_minor(value: Option<&Value>) -> i64 {
    finite(value).map_or(0, |a| (round(a) as i64).max(0))
}

fn normalize_currency(value: Option<&Value>) -> String {
    tm_core::currency::normalize(&clean(value)).to_string()
}

fn normalize_optional_currency(value: Option<&Value>) -> String {
    if clean(value).is_empty() { String::new() } else { normalize_currency(value) }
}

fn is_custom(provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case("custom")
}

fn normalize_custom_color(value: Option<&Value>) -> String {
    let color = clean(value).to_lowercase();
    let valid = color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit());
    if valid { color } else { String::new() }
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0;
    for b in text.bytes() {
        if b == b'=' {
            break;
        }
        let v = ALPHABET.iter().position(|a| *a == b)? as u32;
        buffer = (buffer << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// `normalizeCustomIcon`: a 64 × 64 PNG data URL with image data.
fn normalize_custom_icon(value: Option<&Value>) -> String {
    let Some(text) = value.and_then(Value::as_str) else { return String::new() };
    if text.encode_utf16().count() > MAX_CUSTOM_ICON_LENGTH
        || !text.starts_with(&format!("{PNG_DATA_PREFIX}{CUSTOM_ICON_PNG_HEADER}"))
    {
        return String::new();
    }
    let encoded = &text[PNG_DATA_PREFIX.len()..];
    let body = encoded.trim_end_matches('=');
    if encoded.len() % 4 != 0
        || encoded.len() - body.len() > 2
        || !body.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'+' || b == b'/')
    {
        return String::new();
    }
    let Some(bytes) = decode_base64(encoded) else { return String::new() };
    let read = |o: usize| u32::from_be_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
    let mut offset = 33usize;
    let mut has_image = false;
    while offset + 12 <= bytes.len() {
        let length = read(offset) as usize;
        let kind = read(offset + 4);
        offset += length + 12;
        if offset > bytes.len() {
            return String::new();
        }
        if kind == 0x4944_4154 && length > 0 {
            has_image = true;
        }
        if kind == 0x4945_4e44 {
            return if has_image && length == 0 && offset == bytes.len() { text.to_string() } else { String::new() };
        }
    }
    String::new()
}

fn normalize_binding_mode(value: Option<&Value>, provider: &str) -> &'static str {
    if is_custom(provider) {
        return "none";
    }
    if clean(value).to_lowercase() == "none" { "none" } else { "account" }
}

fn interval_months(interval: &str, count: i64) -> i64 {
    if interval == "year" { count * 12 } else { count }
}

#[derive(Clone)]
struct PeriodRow {
    id: String,
    plan_name: String,
    amount_minor: i64,
    currency: String,
    interval: &'static str,
    interval_count: i64,
    start_date: String,
    end_date: Option<String>,
    auto_renew: bool,
    next_renewal_override: Option<String>,
}

impl PeriodRow {
    fn coverage_stop(&self) -> String {
        if let Some(end) = &self.end_date {
            return end.clone();
        }
        if self.auto_renew {
            return String::new();
        }
        parse_date(&self.start_date)
            .map_or(String::new(), |a| add_months(a, interval_months(self.interval, self.interval_count)))
    }

    fn to_value(&self) -> Value {
        json!({
            "id": self.id, "planName": self.plan_name, "amountMinor": self.amount_minor, "currency": self.currency,
            "interval": self.interval, "intervalCount": self.interval_count, "startDate": self.start_date,
            "endDate": self.end_date, "autoRenew": self.auto_renew, "nextRenewalOverride": self.next_renewal_override
        })
    }
}

fn normalize_period(input: &Value) -> Option<PeriodRow> {
    let o = input.as_object()?;
    let start = normalize_date(o.get("startDate"))?;
    let auto_renew = o.get("autoRenew") != Some(&Value::Bool(false));
    let end = normalize_date(o.get("endDate")).filter(|e| *e > start);
    let override_date = normalize_date(o.get("nextRenewalOverride"))
        .filter(|r| *r > start && (auto_renew || end.as_ref().is_some_and(|e| r < e)));
    let id = clean(o.get("id"));
    Some(PeriodRow {
        id: if id.is_empty() { generated_id("per") } else { id },
        plan_name: clean(o.get("planName")),
        amount_minor: normalize_amount_minor(o.get("amountMinor")),
        currency: normalize_currency(o.get("currency")),
        interval: normalize_interval(o.get("interval")),
        interval_count: normalize_interval_count(o.get("intervalCount")),
        start_date: start,
        end_date: end,
        auto_renew,
        next_renewal_override: override_date,
    })
}

fn normalize_periods(input: Option<&Value>) -> Vec<PeriodRow> {
    let mut seen = HashSet::new();
    let mut out: Vec<PeriodRow> = input
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(normalize_period)
        .filter(|p| seen.insert(p.id.clone()))
        .collect();
    out.sort_by(|a, b| a.start_date.cmp(&b.start_date));
    let snapshot = out.clone();
    for (index, period) in out.iter_mut().enumerate() {
        let Some(next) = snapshot.get(index + 1) else { continue };
        let stop = period.coverage_stop();
        if !stop.is_empty() && stop <= next.start_date {
            continue;
        }
        let paid = period.next_renewal_override.clone().filter(|o| *o < next.start_date);
        period.end_date = Some(next.start_date.clone());
        period.auto_renew = false;
        period.next_renewal_override = paid;
    }
    out
}

fn normalize_top_ups(input: Option<&Value>) -> Vec<Value> {
    let mut out: Vec<(String, Value)> = Vec::new();
    for entry in input.and_then(Value::as_array).into_iter().flatten() {
        let Some(date) = normalize_date(entry.get("date")) else { continue };
        let credit = finite(entry.get("creditAmountMinor")).filter(|c| *c > 0.0).map(|c| round(c) as i64);
        let credit_currency =
            if credit.is_some() { normalize_optional_currency(entry.get("creditCurrency")) } else { String::new() };
        let id = clean(entry.get("id"));
        let row = json!({
            "id": if id.is_empty() { generated_id("top") } else { id }, "date": date,
            "amountMinor": normalize_amount_minor(entry.get("amountMinor")),
            "creditAmountMinor": credit, "creditCurrency": credit_currency
        });
        out.push((date, row));
    }
    out.sort_by(|a, b| b.0.cmp(&a.0));
    out.into_iter().map(|(_, v)| v).collect()
}

/// `normalizeSubscription`
pub fn normalize_subscription(input: &Value) -> Option<Value> {
    let o = input.as_object()?;
    let provider = clean(o.get("provider")).to_lowercase();
    let kind = if clean(o.get("kind")).to_lowercase() == "topup" { "topup" } else { "subscription" };
    let top_ups = normalize_top_ups(o.get("topUps"));
    if provider.is_empty() {
        return None;
    }
    let mut periods = Vec::new();
    if kind == "subscription" {
        periods = normalize_periods(o.get("periods"));
        if periods.is_empty() {
            let mut legacy = Map::new();
            legacy.insert("id".into(), json!("per_1"));
            for key in [
                "planName",
                "amountMinor",
                "currency",
                "interval",
                "intervalCount",
                "startDate",
                "endDate",
                "autoRenew",
                "nextRenewalOverride",
            ] {
                if let Some(v) = o.get(key) {
                    legacy.insert(key.into(), v.clone());
                }
            }
            periods.extend(normalize_period(&Value::Object(legacy)));
        }
    }
    if if kind == "topup" { top_ups.is_empty() } else { periods.is_empty() } {
        return None;
    }
    let latest = periods.last();
    let binding_mode = normalize_binding_mode(o.get("bindingMode"), &provider);
    let binding = if binding_mode == "none" {
        json!({"profileName": "", "accountKey": "", "accountEmail": ""})
    } else {
        let b = o.get("binding");
        json!({
            "profileName": clean(b.and_then(|b| b.get("profileName"))),
            "accountKey": clean(b.and_then(|b| b.get("accountKey"))),
            "accountEmail": clean(b.and_then(|b| b.get("accountEmail"))).to_lowercase()
        })
    };
    let custom = is_custom(&provider);
    let icon = if custom { normalize_custom_icon(o.get("customIcon")) } else { String::new() };
    let account_name = if binding_mode == "none" {
        o.get("customAccountName").and_then(Value::as_str).map_or(String::new(), |s| s.trim().to_string())
    } else {
        String::new()
    };
    let id = clean(o.get("id"));
    let mut out = Map::new();
    out.insert("id".into(), json!(if id.is_empty() { generated_id("sub") } else { id }));
    out.insert("provider".into(), json!(provider));
    out.insert("customName".into(), json!(if custom { clean(o.get("customName")) } else { String::new() }));
    out.insert(
        "customColor".into(),
        json!(if custom { normalize_custom_color(o.get("customColor")) } else { String::new() }),
    );
    if !account_name.is_empty() {
        out.insert("customAccountName".into(), json!(account_name));
    }
    if !icon.is_empty() {
        out.insert("customIcon".into(), json!(icon));
        if o.get("customIconMonochrome") == Some(&Value::Bool(true)) {
            out.insert("customIconMonochrome".into(), json!(true));
        }
    }
    out.insert("kind".into(), json!(kind));
    out.insert("bindingMode".into(), json!(binding_mode));
    out.insert("binding".into(), binding);
    out.insert("periods".into(), Value::Array(periods.iter().map(PeriodRow::to_value).collect()));
    match latest {
        Some(p) => {
            out.insert("planName".into(), json!(p.plan_name));
            out.insert("amountMinor".into(), json!(p.amount_minor));
            out.insert("currency".into(), json!(p.currency));
            out.insert("interval".into(), json!(p.interval));
            out.insert("intervalCount".into(), json!(p.interval_count));
            out.insert("startDate".into(), json!(p.start_date));
        }
        None => {
            out.insert("planName".into(), json!(clean(o.get("planName"))));
            out.insert("amountMinor".into(), json!(normalize_amount_minor(o.get("amountMinor"))));
            out.insert("currency".into(), json!(normalize_currency(o.get("currency"))));
            out.insert("interval".into(), json!(normalize_interval(o.get("interval"))));
            out.insert("intervalCount".into(), json!(normalize_interval_count(o.get("intervalCount"))));
            out.insert("startDate".into(), Value::Null);
        }
    }
    out.insert("topUps".into(), Value::Array(if kind == "topup" { top_ups } else { Vec::new() }));
    out.insert(
        "autoRenew".into(),
        json!(latest.map_or(o.get("autoRenew") != Some(&Value::Bool(false)), |p| p.auto_renew)),
    );
    out.insert("nextRenewalOverride".into(), json!(latest.and_then(|p| p.next_renewal_override.clone())));
    out.insert("endDate".into(), json!(latest.and_then(|p| p.end_date.clone())));
    out.insert("note".into(), json!(clean(o.get("note"))));
    let updated = clean(o.get("updatedAt"));
    out.insert("updatedAt".into(), json!(if updated.is_empty() { now_iso() } else { updated }));
    Some(Value::Object(out))
}

/// `findUnsupportedCurrency`: the first code the app carries no rate for.
pub fn find_unsupported_currency(subscriptions: &[Value]) -> Option<String> {
    let allowed = |code: &str| tm_core::currency::CURRENCIES.iter().any(|c| c.code == code);
    let check = |value: Option<&Value>| {
        let code = clean(value).to_uppercase();
        (!code.is_empty() && !allowed(&code)).then_some(code)
    };
    for entry in subscriptions.iter().filter(|e| e.is_object()) {
        if let Some(bad) = check(entry.get("currency")) {
            return Some(bad);
        }
        for period in entry.get("periods").and_then(Value::as_array).into_iter().flatten() {
            if let Some(bad) = check(period.get("currency")) {
                return Some(bad);
            }
        }
        for top_up in entry.get("topUps").and_then(Value::as_array).into_iter().flatten() {
            if let Some(bad) = check(top_up.get("creditCurrency")) {
                return Some(bad);
            }
        }
    }
    None
}

/// `emptySubscriptionDocument`
pub fn empty_subscription_document() -> Value {
    json!({"version": SUBSCRIPTION_DOCUMENT_VERSION, "updatedAt": "", "subscriptions": []})
}

/// `subscriptionDocument`: `updatedAt` strictly increases on every write.
pub fn subscription_document(subscriptions: &[Value], previous_updated_at: &str) -> Value {
    let mut updated = now_iso();
    let previous = previous_updated_at.trim();
    if !previous.is_empty()
        && updated.as_str() <= previous
        && let Some(ms) = parse_ms_text(previous)
    {
        updated = iso_from_ms(ms + 1);
    }
    let mut seen = HashSet::new();
    let list: Vec<Value> = subscriptions
        .iter()
        .filter_map(normalize_subscription)
        .filter(|s| seen.insert(s["id"].as_str().unwrap_or("").to_string()))
        .collect();
    json!({"version": SUBSCRIPTION_DOCUMENT_VERSION, "updatedAt": updated, "subscriptions": list})
}

/// `isStaleSubscriptionWrite`
pub fn is_stale_subscription_write(stored: &Value, base_updated_at: Option<&Value>) -> bool {
    let stored_at = clean(stored.get("updatedAt"));
    !stored_at.is_empty() && clean(base_updated_at) != stored_at
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_record_becomes_one_period() {
        let s = normalize_subscription(&json!({"id": "sub_1", "provider": "Codex", "planName": "Plus", "amountMinor": 9000, "currency": "hkd", "startDate": "2026-05-31"})).unwrap();
        assert_eq!(s["provider"], "codex");
        assert_eq!(s["currency"], "HKD");
        assert_eq!(s["periods"][0]["id"], "per_1");
        assert_eq!(s["bindingMode"], "account");
        assert!(normalize_subscription(&json!({"provider": ""})).is_none());
        assert!(normalize_subscription(&json!({"provider": "codex"})).is_none());
    }

    #[test]
    fn overlapping_periods_hand_over() {
        let s = normalize_subscription(&json!({"provider": "claude", "periods": [
            {"id": "b", "startDate": "2026-03-01"}, {"id": "a", "startDate": "2026-01-15"}
        ]}))
        .unwrap();
        assert_eq!(s["periods"][0]["id"], "a");
        assert_eq!(s["periods"][0]["endDate"], "2026-03-01");
        assert_eq!(s["periods"][0]["autoRenew"], false);
    }

    #[test]
    fn document_tokens_increase_and_staleness() {
        let first = subscription_document(&[], "");
        let second = subscription_document(&[], first["updatedAt"].as_str().unwrap());
        assert!(second["updatedAt"].as_str().unwrap() > first["updatedAt"].as_str().unwrap());
        assert!(!is_stale_subscription_write(&empty_subscription_document(), Some(&json!(""))));
        assert!(is_stale_subscription_write(&first, Some(&json!(""))));
        assert_eq!(find_unsupported_currency(&[json!({"currency": "ZAR"})]), Some("ZAR".into()));
        assert_eq!(find_unsupported_currency(&[json!({"currency": "twd"})]), None);
    }
}
