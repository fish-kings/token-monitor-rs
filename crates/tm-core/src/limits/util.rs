//! Small value helpers shared by the limits model: the JS coercions the
//! upstream normalizers rely on (`asNumber`, `normalizeIsoTimestamp`,
//! `String(value || '').trim()`), timestamps and `hashKey`.

use chrono::{DateTime, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// `String(value || '').trim()` for a JSON value: strings as-is, numbers and
/// booleans in their JS spelling, everything else empty.
pub fn text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => js_number_text(n.as_f64().unwrap_or(0.0)),
        Some(Value::Bool(true)) => "true".into(),
        _ => String::new(),
    }
}

/// JS `String(number)` for the common cases (integers without `.0`).
pub fn js_number_text(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e21 { format!("{}", n as i64) } else { format!("{n}") }
}

/// `asNumber`: finite numbers, and numeric strings with `%`, `,` and `$`
/// stripped. Anything else is absent (never zero).
pub fn as_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => {
            let cleaned: String = s.chars().filter(|c| !matches!(c, '%' | ',' | '$')).collect();
            parse_js_number(&cleaned)
        }
        _ => None,
    }
}

/// `numberOrNull` from providerHelpers: finite numbers and plain numeric
/// strings (no symbol stripping).
pub fn number_or_null(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => parse_js_number(s),
        _ => None,
    }
}

/// `Number(text)` restricted to finite decimal results. Rust also accepts
/// `inf`/`nan`, which JS reads as NaN, so those are rejected here.
pub fn parse_js_number(text: &str) -> Option<f64> {
    let t = text.trim();
    if t.is_empty() {
        return None;
    }
    let lower = t.to_ascii_lowercase();
    if lower.contains("inf") || lower.contains("nan") {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// `clamp(value, min, max)`.
pub fn clamp(value: f64, min: f64, max: f64) -> f64 {
    value.max(min).min(max)
}

/// `Number(x.toFixed(digits))`.
pub fn round_to(value: f64, digits: i32) -> f64 {
    let factor = 10f64.powi(digits);
    (value * factor).round() / factor
}

/// `new Date(ms).toISOString()`: `YYYY-MM-DDTHH:MM:SS.sssZ`.
pub fn iso_from_ms(ms: i64) -> String {
    Utc.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()).unwrap_or_default()
}

/// `Date.parse(text)` for the timestamp shapes providers send: RFC 3339
/// (with or without fraction/offset), a date-only day (UTC midnight, as JS
/// reads it) and a zone-less date-time (local time, as JS reads it).
pub fn parse_iso_ms(text: &str) -> Option<i64> {
    let raw = text.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(d) = DateTime::parse_from_rfc3339(raw) {
        return Some(d.timestamp_millis());
    }
    // RFC 3339 with a space separator or lowercase `t`/`z`.
    let normalized = raw.replacen(' ', "T", 1).replace('t', "T").replace('z', "Z");
    if let Ok(d) = DateTime::parse_from_rfc3339(&normalized) {
        return Some(d.timestamp_millis());
    }
    if let Ok(d) = DateTime::parse_from_rfc2822(raw) {
        return Some(d.timestamp_millis());
    }
    if let Ok(day) = NaiveDate::parse_from_str(raw, "%Y-%m-%d") {
        return Some(day.and_hms_opt(0, 0, 0)?.and_utc().timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(&normalized, format) {
            return chrono::Local.from_local_datetime(&naive).earliest().map(|d| d.timestamp_millis());
        }
    }
    None
}

/// `normalizeIsoTimestamp`: epoch seconds (below 2e10) or milliseconds, or a
/// parseable date string, as a canonical ISO string.
pub fn normalize_iso(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::Number(n) => {
            let v = n.as_f64().filter(|v| v.is_finite())?;
            let ms = if v < 20_000_000_000.0 { v * 1000.0 } else { v };
            Some(iso_from_ms(ms as i64))
        }
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => parse_iso_ms(s).map(iso_from_ms),
        Value::Bool(_) => None,
        _ => None,
    }
}

/// `Date.parse(value || '')` on an optional ISO string.
pub fn timestamp_ms(value: Option<&str>) -> Option<i64> {
    value.and_then(parse_iso_ms)
}

/// `hashKey(...parts)`: `sha256:` + hex of each part followed by NUL.
pub fn hash_key(parts: &[&str]) -> String {
    let mut hash = Sha256::new();
    for part in parts {
        hash.update(part.as_bytes());
        hash.update([0u8]);
    }
    format!("sha256:{}", hex(&hash.finalize()))
}

/// Lowercase hex of a digest.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Lowercase hex SHA-256 of a string (`createHash('sha256').update(s)`).
pub fn sha256_hex(input: &str) -> String {
    hex(&Sha256::digest(input.as_bytes()))
}

/// Milliseconds since the epoch, now.
pub fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numbers_follow_js_coercion() {
        assert_eq!(as_number(Some(&json!("42%"))), Some(42.0));
        assert_eq!(as_number(Some(&json!("$1,234.5"))), Some(1234.5));
        assert_eq!(as_number(Some(&json!(" "))), None);
        assert_eq!(as_number(Some(&json!("Infinity"))), None);
        assert_eq!(as_number(Some(&json!(null))), None);
        assert_eq!(number_or_null(Some(&json!("12"))), Some(12.0));
    }

    #[test]
    fn iso_handles_seconds_millis_and_strings() {
        assert_eq!(normalize_iso(Some(&json!(1_700_000_000))).unwrap(), "2023-11-14T22:13:20.000Z");
        assert_eq!(normalize_iso(Some(&json!(1_700_000_000_000i64))).unwrap(), "2023-11-14T22:13:20.000Z");
        assert_eq!(normalize_iso(Some(&json!("2026-01-02T03:04:05+00:00"))).unwrap(), "2026-01-02T03:04:05.000Z");
        assert_eq!(normalize_iso(Some(&json!("2026-01-02"))).unwrap(), "2026-01-02T00:00:00.000Z");
        assert_eq!(normalize_iso(Some(&json!("nope"))), None);
        assert_eq!(normalize_iso(Some(&json!(""))), None);
    }

    #[test]
    fn hash_key_matches_upstream() {
        // hashKey('claude-cli', 'claude-cli') — the CLI placeholder pinned
        // in upstream historyIdentity.js.
        assert_eq!(
            hash_key(&["claude-cli", "claude-cli"]),
            "sha256:09367c2f144ddb36c5b877f5fb5bb1267ce8676be252618cd642aa9dc8d1d78f"
        );
    }
}
