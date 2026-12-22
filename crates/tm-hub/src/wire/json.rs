//! JavaScript value semantics the Hub port relies on: `Number()` coercion,
//! `Math.round`, `toFixed`, `Date` parsing/`toISOString()` and the
//! integer-preserving number encoding `JSON.stringify` produces.

use chrono::{DateTime, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde_json::{Map, Value};

pub type Obj = Map<String, Value>;

/// `JSON.stringify` writes `1`, never `1.0`. serde_json keeps the float/int
/// distinction, so every number the Hub emits goes through here.
pub fn num(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        if value == 0.0 {
            return Value::from(0);
        }
        Value::from(value as i64)
    } else if value.is_finite() {
        serde_json::Number::from_f64(value).map(Value::Number).unwrap_or(Value::Null)
    } else {
        Value::Null
    }
}

/// Rewrites integral floats as integers throughout a parsed body, so values
/// passed through untouched serialize the way the Node Hub would write them.
pub fn js_normalize(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => {
            if let Some(f) = n.as_f64() {
                *value = num(f);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(js_normalize),
        Value::Object(map) => map.values_mut().for_each(js_normalize),
        _ => {}
    }
}

fn parse_js_number_text(text: &str) -> f64 {
    let t = text.trim();
    if t.is_empty() {
        return 0.0;
    }
    match t {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    if t.chars().any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E') {
        return f64::NAN;
    }
    t.parse::<f64>().unwrap_or(f64::NAN)
}

/// usage.js `asNumber`: finite numbers, or numeric strings with `$`/`,`
/// removed; anything else is `fallback`.
pub fn as_number_or(value: Option<&Value>, fallback: f64) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite()).unwrap_or(fallback),
        Some(Value::String(s)) if !s.trim().is_empty() => {
            let parsed = parse_js_number_text(&s.replace(['$', ','], ""));
            if parsed.is_finite() { parsed } else { fallback }
        }
        _ => fallback,
    }
}

pub fn as_number(value: Option<&Value>) -> f64 {
    as_number_or(value, 0.0)
}

/// `Math.round`
pub fn round(value: f64) -> f64 {
    (value + 0.5).floor()
}

/// `Math.max(0, Math.round(asNumber(value)))`
pub fn count(value: Option<&Value>) -> f64 {
    round(as_number(value)).max(0.0)
}

/// `Number(value.toFixed(6))`
pub fn fixed6(value: f64) -> f64 {
    format!("{value:.6}").parse().unwrap_or(value)
}

/// JavaScript truthiness.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// `String(value || '')`
pub fn js_string(value: Option<&Value>) -> String {
    if !truthy(value) {
        return String::new();
    }
    match value {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Array(items)) => items.iter().map(|v| js_string(Some(v))).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
        _ => String::new(),
    }
}

/// `String(value ?? '')`: like [`js_string`] but keeps `0` and `false`.
pub fn js_string_nullish(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => number_text(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(b)) => b.to_string(),
        other => js_string(other),
    }
}

pub fn number_text(value: f64) -> String {
    match num(value) {
        Value::Number(n) => n.to_string(),
        _ => "NaN".into(),
    }
}

pub fn has_own(object: Option<&Value>, key: &str) -> bool {
    object.and_then(Value::as_object).is_some_and(|o| o.contains_key(key))
}

pub fn is_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_)))
}

/// `typeof value === 'object' && value !== null` (arrays included).
pub fn is_js_object(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Object(_) | Value::Array(_)))
}

pub fn obj(value: Option<&Value>) -> Option<&Obj> {
    value.and_then(Value::as_object)
}

pub fn str_of(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// `Number.isSafeInteger`
pub fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let n = value?.as_number()?;
    if let Some(i) = n.as_i64() {
        return (i.abs() <= 9_007_199_254_740_991).then_some(i);
    }
    let f = n.as_f64()?;
    (f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0).then_some(f as i64)
}

/// `new Date().toISOString()`
pub fn now_iso() -> String {
    iso_from_ms(now_ms())
}

pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

pub fn iso_from_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms)
        .single()
        .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// `Date.parse` for ISO-8601 timestamps, date-only keys (UTC) and epoch
/// milliseconds; `None` when invalid.
pub fn parse_ms(value: &Value) -> Option<i64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()).map(|f| f as i64),
        Value::String(s) => parse_ms_text(s),
        _ => None,
    }
}

pub fn parse_ms_text(text: &str) -> Option<i64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(t) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = NaiveDate::parse_from_str(t, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(t, format) {
            // ECMAScript reads a zone-less date-time as local time.
            return chrono::Local.from_local_datetime(&d).single().map(|d| d.timestamp_millis());
        }
    }
    DateTime::parse_from_rfc2822(t).ok().map(|d| d.timestamp_millis())
}

/// usage.js `timestampMs`: 0 when missing or invalid.
pub fn timestamp_ms(value: Option<&Value>) -> i64 {
    match value {
        Some(v) if truthy(Some(v)) => parse_ms(v).unwrap_or(0),
        _ => 0,
    }
}

/// usage.js `normalizeIsoTimestamp`
pub fn normalize_iso(value: Option<&Value>) -> String {
    let ms = timestamp_ms(value);
    if ms > 0 { iso_from_ms(ms) } else { String::new() }
}

pub fn utc_day_key(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

pub fn utc_month_key(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m").to_string()).unwrap_or_default()
}

/// `localDayKey()` on the Hub machine.
pub fn local_day_key() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

/// JS string comparison (`<`) is by UTF-16 code units.
pub fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// `JSON.stringify` byte length in UTF-8.
pub fn json_len(value: &Value) -> usize {
    serde_json::to_string(value).map(|s| s.len()).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_serialize_like_json_stringify() {
        assert_eq!(num(1.0).to_string(), "1");
        assert_eq!(num(0.1 + 0.2).to_string(), "0.30000000000000004");
        assert_eq!(num(-0.0).to_string(), "0");
        let mut value = json!({"a": [2.0, 2.5]});
        js_normalize(&mut value);
        assert_eq!(value.to_string(), r#"{"a":[2,2.5]}"#);
    }

    #[test]
    fn coercion_matches_as_number() {
        assert_eq!(as_number(Some(&json!("$1,234"))), 1234.0);
        assert_eq!(as_number_or(Some(&json!("x")), -1.0), -1.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(fixed6(0.123_456_789), 0.123_457);
    }

    #[test]
    fn timestamps_round_trip() {
        let ms = parse_ms_text("2026-05-18T00:00:00Z").unwrap();
        assert_eq!(iso_from_ms(ms), "2026-05-18T00:00:00.000Z");
        assert_eq!(normalize_iso(Some(&json!("nope"))), "");
    }
}
