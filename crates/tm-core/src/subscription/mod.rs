//! Manual subscription metadata — port of upstream
//! `src/shared/subscriptionDisplay.js`: normalizing, matching and deriving
//! everything shown from a user-entered subscription. Home, the limits page,
//! the Subscriptions view, the Dashboard and both sync transports (Hub and
//! iCloud) read from here so the shapes cannot drift.
//!
//! Dates are plain `YYYY-MM-DD` strings throughout (a subscription date is a
//! square on a calendar, not an instant); the fixed-width format makes
//! lexicographic order chronological. Amounts are integer hundredths.

mod calendar;
mod money;
mod schedule;

use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value, json};

pub use calendar::*;
pub use money::*;
pub use schedule::*;

pub const INTERVALS: [&str; 2] = ["month", "year"];
pub const KINDS: [&str; 2] = ["subscription", "topup"];
pub const BINDING_MODES: [&str; 2] = ["none", "account"];
pub const CUSTOM_PROVIDER_ID: &str = "custom";
pub const CUSTOM_SERVICE_COLORS: [&str; 8] =
    ["#6366f1", "#10b981", "#f59e0b", "#f43f5e", "#8b5cf6", "#06b6d4", "#f97316", "#64748b"];
pub const CUSTOM_ICON_SIZE: u32 = 64;
pub const MAX_CUSTOM_ICON_LENGTH: usize = 24 * 1024;
pub const PNG_DATA_PREFIX: &str = "data:image/png;base64,";
/// PNG signature, IHDR length/type and the 64 × 64 dimensions, in base64.
pub const CUSTOM_ICON_PNG_HEADER: &str = "iVBORw0KGgoAAAANSUhEUgAAAEAAAABA";
/// The version 2 writer preserves plan history, custom service appearance,
/// explicit unbinding and credited top-ups.
pub const SUBSCRIPTION_DOCUMENT_VERSION: i64 = 2;

/// The currency API handed to the normalizer and the money helpers
/// (upstream passes `{ currencyApi }` or nothing).
#[derive(Clone, Copy, Debug)]
pub enum Fx<'a> {
    /// No currency API: codes are any three letters, nothing converts.
    Bare,
    /// `{ normalizeCurrency }` only (the Hub): codes must be display currencies.
    Codes,
    /// The full API with the effective USD → code rates.
    Rates(&'a BTreeMap<String, f64>),
}

impl Fx<'_> {
    /// `normalizeSubscriptionCurrency`
    pub fn normalize(&self, value: &str) -> String {
        match self {
            Fx::Bare => {
                let code = value.trim().to_uppercase();
                if code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase()) { code } else { "USD".into() }
            }
            _ => crate::currency::normalize(value).to_string(),
        }
    }

    /// `currencyApi.convertUsd(value, code)`; `None` without rates.
    pub fn convert_usd(&self, value: f64, code: &str) -> Option<f64> {
        let Fx::Rates(rates) = self else { return None };
        let code = crate::currency::normalize(code);
        let rate = rates
            .get(code)
            .copied()
            .filter(|r| crate::currency::is_valid_rate(*r))
            .unwrap_or(crate::currency::currency(code).rate);
        Some(crate::currency::convert_usd(value, rate))
    }

    /// `currencyApi.currencyFractionDigits`
    pub fn fraction_digits(&self, code: &str) -> Option<u8> {
        match self {
            Fx::Bare => None,
            _ => Some(crate::currency::currency(code).fraction_digits),
        }
    }
}

// ------------------------------------------------------------------ helpers

/// JS `Math.round`.
pub(crate) fn js_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `String(value ?? '').trim()` for JSON values.
pub(crate) fn clean(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => crate::subscription::number_text(n.as_f64().unwrap_or(0.0)),
        Some(Value::Array(a)) => a.iter().map(|v| clean(Some(v))).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS `String(number)` for the common cases.
pub(crate) fn number_text(n: f64) -> String {
    if n.fract() == 0.0 && n.abs() < 1e21 { format!("{}", n as i64) } else { format!("{n}") }
}

/// `finiteNumber`: `Number(value)` when finite, `null`/`undefined`/`''` → None.
pub(crate) fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Null => None,
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => {
            let t = s.trim();
            if t.is_empty() { Some(0.0) } else { t.parse::<f64>().ok().filter(|f| f.is_finite()) }
        }
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        Value::Array(a) if a.is_empty() => Some(0.0),
        Value::Array(a) if a.len() == 1 => finite_number(a.first()),
        _ => None,
    }
}

static ID_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `${prefix}_${Date.now()}_${Math.random().toString(36).slice(2, 6)}`.
pub fn generated_id(prefix: &str) -> String {
    let now = chrono::Utc::now();
    let mut x = now.timestamp_nanos_opt().unwrap_or(0) as u64
        ^ ID_COUNTER.fetch_add(0x9e37_79b9_7f4a_7c15, Ordering::Relaxed)
        ^ (std::process::id() as u64) << 32;
    let mut suffix = String::new();
    for _ in 0..4 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        suffix.push(char::from_digit((x % 36) as u32, 36).unwrap_or('0'));
    }
    format!("{prefix}_{}_{suffix}", now.timestamp_millis())
}

/// `new Date().toISOString()`
pub fn now_iso() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

// --------------------------------------------------------------------- types

/// One plan in a record's history. `amount_minor` is `None` only on an
/// editor draft whose amount field is still blank.
#[derive(Debug, Clone, PartialEq)]
pub struct Period {
    pub id: String,
    pub plan_name: String,
    pub amount_minor: Option<i64>,
    pub currency: String,
    pub interval: &'static str,
    pub interval_count: i64,
    pub start_date: String,
    pub end_date: Option<String>,
    pub auto_renew: bool,
    pub next_renewal_override: Option<String>,
}

impl Period {
    /// `normalizeAmountMinor(period.amountMinor)`
    pub fn amount(&self) -> i64 {
        self.amount_minor.unwrap_or(0).max(0)
    }

    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id, "planName": self.plan_name, "amountMinor": self.amount_minor, "currency": self.currency,
            "interval": self.interval, "intervalCount": self.interval_count, "startDate": self.start_date,
            "endDate": self.end_date, "autoRenew": self.auto_renew, "nextRenewalOverride": self.next_renewal_override
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TopUp {
    pub id: String,
    pub date: String,
    pub amount_minor: i64,
    pub credit_amount_minor: Option<i64>,
    pub credit_currency: String,
}

impl TopUp {
    pub fn to_value(&self) -> Value {
        json!({
            "id": self.id, "date": self.date, "amountMinor": self.amount_minor,
            "creditAmountMinor": self.credit_amount_minor, "creditCurrency": self.credit_currency
        })
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Binding {
    pub profile_name: String,
    pub account_key: String,
    pub account_email: String,
}

impl Binding {
    /// `normalizeBinding`
    pub fn from_value(input: Option<&Value>) -> Self {
        Binding {
            profile_name: clean(input.and_then(|b| b.get("profileName"))),
            account_key: clean(input.and_then(|b| b.get("accountKey"))),
            account_email: clean(input.and_then(|b| b.get("accountEmail"))).to_lowercase(),
        }
    }

    pub fn to_value(&self) -> Value {
        json!({"profileName": self.profile_name, "accountKey": self.account_key, "accountEmail": self.account_email})
    }

    pub fn is_empty(&self) -> bool {
        self.profile_name.is_empty() && self.account_key.is_empty() && self.account_email.is_empty()
    }
}

/// A normalized record (`normalizeSubscription`'s output).
#[derive(Debug, Clone, PartialEq)]
pub struct Subscription {
    pub id: String,
    pub provider: String,
    pub custom_name: String,
    pub custom_color: String,
    pub custom_account_name: String,
    pub custom_icon: String,
    pub custom_icon_monochrome: bool,
    pub kind: &'static str,
    pub binding_mode: &'static str,
    pub binding: Binding,
    pub periods: Vec<Period>,
    pub plan_name: String,
    pub amount_minor: i64,
    pub currency: String,
    pub interval: &'static str,
    pub interval_count: i64,
    pub start_date: Option<String>,
    pub top_ups: Vec<TopUp>,
    pub auto_renew: bool,
    pub next_renewal_override: Option<String>,
    pub end_date: Option<String>,
    pub note: String,
    pub updated_at: String,
}

impl Subscription {
    pub fn is_top_up(&self) -> bool {
        self.kind == "topup"
    }

    pub fn is_custom(&self) -> bool {
        is_custom_provider(&self.provider)
    }

    /// `isBoundSubscription`
    pub fn is_bound(&self) -> bool {
        !self.is_custom() && self.binding_mode == "account"
    }

    /// The JSON shape every transport stores (key order as upstream).
    pub fn to_value(&self) -> Value {
        let mut out = Map::new();
        out.insert("id".into(), json!(self.id));
        out.insert("provider".into(), json!(self.provider));
        out.insert("customName".into(), json!(self.custom_name));
        out.insert("customColor".into(), json!(self.custom_color));
        if !self.custom_account_name.is_empty() {
            out.insert("customAccountName".into(), json!(self.custom_account_name));
        }
        if !self.custom_icon.is_empty() {
            out.insert("customIcon".into(), json!(self.custom_icon));
            if self.custom_icon_monochrome {
                out.insert("customIconMonochrome".into(), json!(true));
            }
        }
        out.insert("kind".into(), json!(self.kind));
        out.insert("bindingMode".into(), json!(self.binding_mode));
        out.insert("binding".into(), self.binding.to_value());
        out.insert("periods".into(), Value::Array(self.periods.iter().map(Period::to_value).collect()));
        out.insert("planName".into(), json!(self.plan_name));
        out.insert("amountMinor".into(), json!(self.amount_minor));
        out.insert("currency".into(), json!(self.currency));
        out.insert("interval".into(), json!(self.interval));
        out.insert("intervalCount".into(), json!(self.interval_count));
        out.insert("startDate".into(), json!(self.start_date));
        out.insert("topUps".into(), Value::Array(self.top_ups.iter().map(TopUp::to_value).collect()));
        out.insert("autoRenew".into(), json!(self.auto_renew));
        out.insert("nextRenewalOverride".into(), json!(self.next_renewal_override));
        out.insert("endDate".into(), json!(self.end_date));
        out.insert("note".into(), json!(self.note));
        out.insert("updatedAt".into(), json!(self.updated_at));
        Value::Object(out)
    }
}

// -------------------------------------------------------------- normalizing

/// `normalizeInterval`
pub fn normalize_interval(value: Option<&Value>) -> &'static str {
    if clean(value).to_lowercase() == "year" { "year" } else { "month" }
}

/// `normalizeIntervalCount`
pub fn normalize_interval_count(value: Option<&Value>) -> i64 {
    finite_number(value).map_or(1, |c| (js_round(c) as i64).clamp(1, 24))
}

/// `amountMinorFromField`: blank is no answer, not zero.
pub fn amount_minor_from_field(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<f64>().ok().filter(|a| a.is_finite() && *a >= 0.0).map(|a| js_round(a * 100.0) as i64)
}

/// `normalizeAmountMinor`
pub fn normalize_amount_minor(value: Option<&Value>) -> i64 {
    finite_number(value).map_or(0, |a| (js_round(a) as i64).max(0))
}

pub fn is_custom_provider(provider: &str) -> bool {
    provider.trim().eq_ignore_ascii_case(CUSTOM_PROVIDER_ID)
}

/// `normalizeCustomColor`
pub fn normalize_custom_color(value: &str) -> String {
    let color = value.trim().to_lowercase();
    let valid = color.len() == 7 && color.starts_with('#') && color[1..].chars().all(|c| c.is_ascii_hexdigit());
    if valid { color } else { String::new() }
}

pub fn decode_base64(text: &str) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = Vec::with_capacity(text.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0);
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
pub fn normalize_custom_icon(value: Option<&Value>) -> String {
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
        offset = offset.saturating_add(length).saturating_add(12);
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

/// `normalizeBindingMode`: legacy records default to `account`; custom
/// services are never bound.
pub fn normalize_binding_mode(value: Option<&Value>, provider: &str) -> &'static str {
    if is_custom_provider(provider) {
        return "none";
    }
    if clean(value).to_lowercase() == "none" { "none" } else { "account" }
}

/// `normalizeDateField`
pub fn normalize_date_field(value: Option<&Value>) -> Option<String> {
    let t = clean(value);
    parse_date(&t).map(|_| t)
}

fn normalize_optional_currency(value: Option<&Value>, fx: Fx) -> String {
    let raw = clean(value).to_uppercase();
    if raw.is_empty() { String::new() } else { fx.normalize(&raw) }
}

/// `normalizeKind`
pub fn normalize_kind(value: Option<&Value>) -> &'static str {
    if clean(value).to_lowercase() == "topup" { "topup" } else { "subscription" }
}

/// `normalizePeriod`
pub fn normalize_period(input: &Value, fx: Fx) -> Option<Period> {
    let o = input.as_object()?;
    let start = normalize_date_field(o.get("startDate"))?;
    let auto_renew = o.get("autoRenew") != Some(&Value::Bool(false));
    let end = normalize_date_field(o.get("endDate")).filter(|e| *e > start);
    let override_date = normalize_date_field(o.get("nextRenewalOverride"))
        .filter(|r| *r > start && (auto_renew || end.as_ref().is_some_and(|e| r < e)));
    let id = clean(o.get("id"));
    Some(Period {
        id: if id.is_empty() { generated_id("per") } else { id },
        plan_name: clean(o.get("planName")),
        amount_minor: Some(normalize_amount_minor(o.get("amountMinor"))),
        currency: fx.normalize(&clean(o.get("currency"))),
        interval: normalize_interval(o.get("interval")),
        interval_count: normalize_interval_count(o.get("intervalCount")),
        start_date: start,
        end_date: end,
        auto_renew,
        next_renewal_override: override_date,
    })
}

/// `normalizePeriods` over already-typed periods: chronological, and a plan
/// still open (or running past the next start) ends where the next begins.
pub fn settle_periods(mut out: Vec<Period>) -> Vec<Period> {
    out.sort_by(|a, b| a.start_date.cmp(&b.start_date));
    let snapshot = out.clone();
    for (index, period) in out.iter_mut().enumerate() {
        let Some(next) = snapshot.get(index + 1) else { continue };
        let stop = period_coverage_stop_date(period);
        if !stop.is_empty() && stop <= next.start_date {
            continue;
        }
        period.next_renewal_override = paid_override(period, &next.start_date);
        period.end_date = Some(next.start_date.clone());
        period.auto_renew = false;
    }
    out
}

/// `normalizePeriods`
pub fn normalize_periods(input: Option<&Value>, fx: Fx) -> Vec<Period> {
    let mut seen = HashSet::new();
    let list = input
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| normalize_period(v, fx))
        .filter(|p| seen.insert(p.id.clone()))
        .collect();
    settle_periods(list)
}

fn normalize_top_up(input: &Value, fx: Fx) -> Option<TopUp> {
    let date = normalize_date_field(input.get("date"))?;
    let credit = finite_number(input.get("creditAmountMinor")).filter(|c| *c > 0.0).map(|c| js_round(c) as i64);
    let credit_currency =
        if credit.is_some() { normalize_optional_currency(input.get("creditCurrency"), fx) } else { String::new() };
    let id = clean(input.get("id"));
    Some(TopUp {
        id: if id.is_empty() { generated_id("top") } else { id },
        date,
        amount_minor: normalize_amount_minor(input.get("amountMinor")),
        credit_amount_minor: credit,
        credit_currency,
    })
}

/// `normalizeTopUps`: newest first.
pub fn normalize_top_ups(input: Option<&Value>, fx: Fx) -> Vec<TopUp> {
    let mut out: Vec<TopUp> =
        input.and_then(Value::as_array).into_iter().flatten().filter_map(|v| normalize_top_up(v, fx)).collect();
    out.sort_by(|a, b| b.date.cmp(&a.date));
    out
}

/// `normalizeSubscription` into the typed record.
pub fn parse_subscription(input: &Value, fx: Fx) -> Option<Subscription> {
    let o = input.as_object()?;
    let provider = clean(o.get("provider")).to_lowercase();
    let kind = normalize_kind(o.get("kind"));
    let top_ups = normalize_top_ups(o.get("topUps"), fx);
    if provider.is_empty() {
        return None;
    }
    let mut periods = Vec::new();
    if kind == "subscription" {
        periods = normalize_periods(o.get("periods"), fx);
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
            periods.extend(normalize_period(&Value::Object(legacy), fx));
        }
    }
    if if kind == "topup" { top_ups.is_empty() } else { periods.is_empty() } {
        return None;
    }
    let binding_mode = normalize_binding_mode(o.get("bindingMode"), &provider);
    let binding = if binding_mode == "none" { Binding::default() } else { Binding::from_value(o.get("binding")) };
    let custom = is_custom_provider(&provider);
    let custom_icon = if custom { normalize_custom_icon(o.get("customIcon")) } else { String::new() };
    let custom_account_name = if binding_mode == "none" {
        o.get("customAccountName").and_then(Value::as_str).map_or(String::new(), |s| s.trim().to_string())
    } else {
        String::new()
    };
    let latest = periods.last().cloned();
    let id = clean(o.get("id"));
    let updated = clean(o.get("updatedAt"));
    Some(Subscription {
        id: if id.is_empty() { generated_id("sub") } else { id },
        custom_name: if custom { clean(o.get("customName")) } else { String::new() },
        custom_color: if custom { normalize_custom_color(&clean(o.get("customColor"))) } else { String::new() },
        custom_account_name,
        custom_icon_monochrome: !custom_icon.is_empty() && o.get("customIconMonochrome") == Some(&Value::Bool(true)),
        custom_icon,
        provider,
        kind,
        binding_mode,
        binding,
        plan_name: latest.as_ref().map_or_else(|| clean(o.get("planName")), |p| p.plan_name.clone()),
        amount_minor: latest.as_ref().map_or_else(|| normalize_amount_minor(o.get("amountMinor")), Period::amount),
        currency: latest.as_ref().map_or_else(|| fx.normalize(&clean(o.get("currency"))), |p| p.currency.clone()),
        interval: latest.as_ref().map_or_else(|| normalize_interval(o.get("interval")), |p| p.interval),
        interval_count: latest
            .as_ref()
            .map_or_else(|| normalize_interval_count(o.get("intervalCount")), |p| p.interval_count),
        start_date: latest.as_ref().map(|p| p.start_date.clone()),
        top_ups: if kind == "topup" { top_ups } else { Vec::new() },
        auto_renew: latest.as_ref().map_or(o.get("autoRenew") != Some(&Value::Bool(false)), |p| p.auto_renew),
        next_renewal_override: latest.as_ref().and_then(|p| p.next_renewal_override.clone()),
        end_date: latest.as_ref().and_then(|p| p.end_date.clone()),
        periods,
        note: clean(o.get("note")),
        updated_at: if updated.is_empty() { now_iso() } else { updated },
    })
}

/// `normalizeSubscription`: the JSON record, or `None` when it derives nothing.
pub fn normalize_subscription(input: &Value, fx: Fx) -> Option<Value> {
    parse_subscription(input, fx).map(|s| s.to_value())
}

/// `normalizeSubscriptions` (typed): invalid and duplicate ids dropped.
pub fn parse_subscriptions(input: Option<&Value>, fx: Fx) -> Vec<Subscription> {
    let mut seen = HashSet::new();
    input
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|v| parse_subscription(v, fx))
        .filter(|s| seen.insert(s.id.clone()))
        .collect()
}

/// `normalizeSubscriptions`
pub fn normalize_subscriptions(input: Option<&Value>, fx: Fx) -> Vec<Value> {
    parse_subscriptions(input, fx).iter().map(Subscription::to_value).collect()
}

/// `findUnsupportedCurrency`: the first code with no display rate.
pub fn find_unsupported_currency(subscriptions: &[Value]) -> Option<String> {
    let allowed = |code: &str| crate::currency::CURRENCIES.iter().any(|c| c.code == code);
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

// ---------------------------------------------------------- shared document

/// `emptySubscriptionDocument`
pub fn empty_subscription_document() -> Value {
    json!({"version": SUBSCRIPTION_DOCUMENT_VERSION, "updatedAt": "", "subscriptions": []})
}

/// `Date.parse` for the timestamps a stored document can carry.
fn parse_iso_ms(text: &str) -> Option<i64> {
    use chrono::TimeZone;
    let t = text.trim();
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(t) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(t, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(t, format) {
            return chrono::Local.from_local_datetime(&d).single().map(|d| d.timestamp_millis());
        }
    }
    chrono::DateTime::parse_from_rfc2822(t).ok().map(|d| d.timestamp_millis())
}

/// `subscriptionDocument`: `updatedAt` strictly increases on every write.
pub fn subscription_document(subscriptions: &[Value], previous_updated_at: &str, fx: Fx) -> Value {
    let mut updated = now_iso();
    let previous = previous_updated_at.trim();
    if !previous.is_empty()
        && updated.as_str() <= previous
        && let Some(ms) = parse_iso_ms(previous)
        && let Some(bumped) = chrono::DateTime::from_timestamp_millis(ms + 1)
    {
        updated = bumped.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    }
    let list = normalize_subscriptions(Some(&Value::Array(subscriptions.to_vec())), fx);
    json!({"version": SUBSCRIPTION_DOCUMENT_VERSION, "updatedAt": updated, "subscriptions": list})
}

/// `isStaleSubscriptionWrite`
pub fn is_stale_subscription_write(stored: &Value, base_updated_at: Option<&Value>) -> bool {
    let stored_at = clean(stored.get("updatedAt"));
    !stored_at.is_empty() && clean(base_updated_at) != stored_at
}

#[cfg(test)]
mod tests;
