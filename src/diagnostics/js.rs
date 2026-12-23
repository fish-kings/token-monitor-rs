//! The JavaScript value coercions the diagnostic report relies on
//! (`String(v)`, `Number(v)`, `Math.round`, `Date.parse` /
//! `toISOString`), over `serde_json` values. `None` stands for `undefined`.

use serde_json::{Value, json};

/// JS `String(number)`.
pub fn number_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity".into() } else { "-Infinity".into() };
    }
    if n == n.trunc() && n.abs() < 1e21 {
        return format!("{}", n as i64);
    }
    // Shortest round-trip, as V8 prints it.
    let s = format!("{n}");
    if s.contains('e') { serde_json::Number::from_f64(n).map_or(s, |v| v.to_string()) } else { s }
}

/// JS `String(value)` (`undefined` → `"undefined"`, as JS does).
pub fn string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".into(),
        Some(Value::Null) => "null".into(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(Value::Number(n)) => number_string(n.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Array(list)) => {
            list.iter().map(|v| if v.is_null() { String::new() } else { string(Some(v)) }).collect::<Vec<_>>().join(",")
        }
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// JS `String(value ?? '')`.
pub fn string_or_empty(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        v => string(v),
    }
}

/// JS truthiness.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// JS `Number(value)`.
pub fn number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() {
                0.0
            } else if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
                i64::from_str_radix(hex, 16).map_or(f64::NAN, |v| v as f64)
            } else if t == "Infinity" || t == "+Infinity" {
                f64::INFINITY
            } else if t == "-Infinity" {
                f64::NEG_INFINITY
            } else if t.chars().all(|c| c.is_ascii_digit() || "+-.eE".contains(c)) {
                t.parse::<f64>().unwrap_or(f64::NAN)
            } else {
                f64::NAN
            }
        }
        Some(Value::Array(list)) => match list.len() {
            0 => 0.0,
            1 => number(Some(&Value::String(string(Some(&list[0]))))),
            _ => f64::NAN,
        },
        Some(Value::Object(_)) => f64::NAN,
    }
}

/// JS `Math.round`.
pub fn round(n: f64) -> f64 {
    (n + 0.5).floor()
}

/// A number as a JSON value, integral numbers without a fraction.
pub fn num(n: f64) -> Value {
    if n == n.trunc() && n.abs() < 9.0e15 { json!(n as i64) } else { json!(n) }
}

/// `Number(x.toFixed(digits))`
pub fn to_fixed(n: f64, digits: i32) -> f64 {
    let p = 10f64.powi(digits);
    let s = format!("{:.*}", digits as usize, n);
    s.parse::<f64>().unwrap_or((n * p).round() / p)
}

/// `Date.parse(String(value))` for the timestamp shapes the app produces
/// (ISO 8601 / RFC 3339, with or without a zone, and date-only keys).
pub fn parse_date(raw: &str) -> Option<i64> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(d) = chrono::DateTime::parse_from_rfc3339(raw) {
        return Some(d.timestamp_millis());
    }
    // ISO without a zone is local time; a date-only key is UTC midnight.
    if let Ok(d) = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some(d.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M:%S", "%Y-%m-%dT%H:%M"] {
        if let Ok(d) = chrono::NaiveDateTime::parse_from_str(raw, fmt) {
            use chrono::TimeZone;
            return chrono::Local.from_local_datetime(&d).single().map(|d| d.timestamp_millis());
        }
    }
    None
}

/// `new Date(ms).toISOString()`
pub fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn coercions_follow_javascript() {
        assert_eq!(number_string(2.0), "2");
        assert_eq!(number_string(12.5), "12.5");
        assert_eq!(string(Some(&json!(["a", "b"]))), "a,b");
        assert_eq!(number(Some(&Value::Null)), 0.0);
        assert!(number(None).is_nan());
        assert_eq!(number(Some(&json!(" 42 "))), 42.0);
        assert!(number(Some(&json!("4x"))).is_nan());
        assert_eq!(round(2.5), 3.0);
        assert_eq!(round(-2.5), -2.0);
        assert_eq!(to_fixed(12.345, 1), 12.3);
        assert_eq!(parse_date("2026-12-23T00:00:00.000Z"), Some(1_797_984_000_000));
        assert_eq!(iso(0), "1970-01-01T00:00:00.000Z");
    }
}
