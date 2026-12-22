//! The few JavaScript value semantics the Hub's HTTP and document layers
//! need beyond `tm_sync`: integer-preserving number encoding, `Date`
//! parsing/`toISOString()`, truthiness on optional fields and UTF-16 string
//! order. Record, History and limits logic lives in `tm_sync`.

use chrono::{DateTime, NaiveDate, SecondsFormat, TimeZone, Utc};
use serde_json::Value;

pub use tm_sync::record::js_normalize_numbers as js_normalize;

/// JavaScript truthiness of an optional field.
pub fn truthy(value: Option<&Value>) -> bool {
    value.is_some_and(tm_sync::delta::truthy)
}

/// `String(value ?? '')`: keeps `0` and `false`.
pub fn js_string_nullish(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(other) => tm_sync::delta::js_string(other),
    }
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
    Utc.timestamp_millis_opt(ms).single().map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true)).unwrap_or_default()
}

/// `Date.parse` for ISO-8601 timestamps and date-only keys (UTC); `None`
/// when invalid. A zone-less date-time is local time, as in ECMAScript.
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
            return chrono::Local.from_local_datetime(&d).single().map(|d| d.timestamp_millis());
        }
    }
    DateTime::parse_from_rfc2822(t).ok().map(|d| d.timestamp_millis())
}

/// JS string comparison (`<`) is by UTF-16 code units.
pub fn js_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn numbers_serialize_like_json_stringify() {
        let mut value = json!({"a": [2.0, 2.5, -0.0]});
        js_normalize(&mut value);
        assert_eq!(value.to_string(), r#"{"a":[2,2.5,0]}"#);
    }

    #[test]
    fn timestamps_round_trip() {
        let ms = parse_ms_text("2026-05-18T00:00:00Z").unwrap();
        assert_eq!(iso_from_ms(ms), "2026-05-18T00:00:00.000Z");
        assert_eq!(parse_ms_text("nope"), None);
        assert_eq!(js_string_nullish(Some(&json!(0))), "0");
    }
}
