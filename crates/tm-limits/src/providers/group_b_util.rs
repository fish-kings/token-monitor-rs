//! Small helpers shared by the group-B providers (TypeSafe, Cursor, Factory,
//! Qoder, Hermes, Devin, Kiro, Copilot, OpenCode, Command Code, Cline): the
//! `providerHelpers.js` coercions the shared `helpers` module does not carry
//! (`cleanSecret`, `toIso`, `numberOrNull`), read-only file access with the
//! upstream "missing means absent" rule, and a few JS-compatible bits.

use std::path::Path;

use chrono::{Datelike, Local, TimeZone};
use serde_json::{Value, json};
use tm_core::limits::LimitProvider;
use tm_core::limits::util::{iso_from_ms, parse_iso_ms, parse_js_number};

use crate::credentials::{ReadOptions, read_regular_file_no_follow};
use crate::error::ProbeError;
use crate::provider::ProbeContext;

/// JS `Date`'s representable range (±8.64e15 ms).
const JS_DATE_MAX_MS: f64 = 8.64e15;

/// `cleanSecret(value)` for a string: trimmed, one layer of matching quotes
/// removed.
pub fn clean_secret_str(value: &str) -> String {
    let mut raw = value.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw = raw[1..raw.len() - 1].trim();
    }
    raw.to_string()
}

/// `cleanSecret(value)`: non-strings are empty.
pub fn clean_secret(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => clean_secret_str(s),
        _ => String::new(),
    }
}

/// A settings value as `cleanSecret` reads it.
pub fn setting_secret(settings: &serde_json::Map<String, Value>, key: &str) -> String {
    clean_secret(settings.get(key))
}

/// A trimmed env value (`''` when unset).
pub fn env_str(env: &crate::Env, name: &str) -> String {
    env.get(name).map(|v| v.trim().to_string()).unwrap_or_default()
}

/// `numberOrNull`: finite numbers and numeric strings.
pub fn number_or_null(value: Option<&Value>) -> Option<f64> {
    tm_core::limits::util::number_or_null(value)
}

/// A finite JSON number (`typeof v === 'number' && Number.isFinite(v)`).
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `Number.isSafeInteger(v) && v >= 0` for a JSON value.
pub fn safe_non_negative_integer(value: Option<&Value>) -> Option<f64> {
    let n = value?.as_f64()?;
    (n.is_finite() && n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0 && n >= 0.0).then_some(n)
}

/// `new Date(ms).toISOString()` with JS's range check (`None` for an
/// invalid date).
pub fn iso_ms(ms: f64) -> Option<String> {
    if !ms.is_finite() || ms.abs() > JS_DATE_MAX_MS {
        return None;
    }
    let text = iso_from_ms(ms.trunc() as i64);
    (!text.is_empty()).then_some(text)
}

/// `toIso(value)` (`providerHelpers.js`): numbers below 2e10 are seconds,
/// strings go through `new Date(String(value))`.
pub fn to_iso(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Null => None,
        Value::Number(n) => {
            let v = n.as_f64().filter(|v| v.is_finite())?;
            iso_ms(if v < 20_000_000_000.0 { v * 1000.0 } else { v })
        }
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => date_string_iso(s),
        _ => None,
    }
}

/// `new Date(text).toISOString()` for a date string (`None` when invalid).
pub fn date_string_iso(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if let Some(ms) = parse_iso_ms(trimmed) {
        return iso_ms(ms as f64);
    }
    // `new Date('1790467200000')` is invalid in V8, but a bare year-like
    // number string parses; providers never rely on that, so stay strict.
    None
}

/// `new Date(value)` where `value` may be a number (ms) or a string.
pub fn date_value_iso(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::Number(n) => iso_ms(n.as_f64()?),
        Value::String(s) if !s.is_empty() => date_string_iso(s),
        _ => None,
    }
}

/// `Number(text)` (finite only).
pub fn js_number(text: &str) -> Option<f64> {
    parse_js_number(text)
}

/// `Math.max(0, Math.min(100, v))`.
pub fn clamp_percent(v: f64) -> f64 {
    v.clamp(0.0, 100.0)
}

/// Read a text file another tool owns: no symlink at the final component,
/// size-capped, never modified. `Ok(None)` when it does not exist; any other
/// failure is an `unavailable` error (code `EACCES`/`EFBIG`-like via message).
pub fn read_text_file(path: &Path, description: &str, max_bytes: u64) -> Result<Option<String>, ProbeError> {
    let options = ReadOptions { description, max_bytes: Some(max_bytes), mode: None };
    read_regular_file_no_follow(path, &options)
        .map_err(|_| ProbeError::unavailable(format!("{description} could not be read")).with_code("EREAD"))
}

/// The local calendar day of `ms` (`getFullYear`, `getMonth() + 1`,
/// `getDate()`).
pub fn local_ymd(ms: i64) -> (i32, u32, u32) {
    match Local.timestamp_millis_opt(ms).single() {
        Some(d) => (d.year(), d.month(), d.day()),
        None => (1970, 1, 1),
    }
}

/// `YYYY-MM-DD` of a local day.
pub fn ymd_key((y, m, d): (i32, u32, u32)) -> String {
    format!("{y:04}-{m:02}-{d:02}")
}

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let c = byte as char;
        if c.is_ascii_alphanumeric() || "-_.!~*'()".contains(c) {
            out.push(c);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `decodeURIComponent` (`None` on a malformed escape or invalid UTF-8).
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = text.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `{ provider, accountKey, removed: true }` for every previous row of
/// `provider` whose key is not `keep` (and not empty).
pub fn retire_previous(provider: &str, previous: &[LimitProvider], keep: &[&str]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();
    for row in previous {
        let key = row.account_key.as_str();
        if row.provider != provider || key.is_empty() || keep.contains(&key) || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        out.push(json!({ "provider": provider, "accountKey": key, "removed": true }));
    }
    out
}

/// Propagate a cancellation; every other error becomes the row status.
pub fn abort_or(error: ProbeError, ctx: &ProbeContext) -> Result<ProbeError, ProbeError> {
    if error.is_abort() || ctx.cancel.is_cancelled() {
        return Err(if error.is_abort() { error } else { ProbeError::aborted("cancelled") });
    }
    Ok(error)
}

/// A status-only row (`{provider, source, status, updatedAt, windows: []}`).
pub fn status_row(provider: &str, source: &str, status: &str, updated_at: &str) -> Value {
    let mut row = json!({ "provider": provider, "status": status, "updatedAt": updated_at, "windows": [] });
    if !source.is_empty() {
        row["source"] = json!(source);
    }
    row
}

/// Remove keys whose value is JSON `null` (JS spreads of `undefined`).
pub fn strip_nulls(mut value: Value) -> Value {
    if let Some(map) = value.as_object_mut() {
        map.retain(|_, v| !v.is_null());
    }
    value
}

/// `new URL(text)`'s `(protocol without ':', hostname, pathname)` for an
/// absolute URL; `None` when the text is not one.
pub fn url_parts(text: &str) -> Option<(String, String, String)> {
    let (scheme, rest) = text.split_once("://")?;
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if host_port.starts_with('[') {
        host_port.split(']').next().map(|h| format!("{h}]")).unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or("").to_string()
    };
    if host.is_empty() {
        return None;
    }
    let after = &rest[end..];
    let path_end = after.find(['?', '#']).unwrap_or(after.len());
    let path = if after.starts_with('/') { after[..path_end].to_string() } else { "/".to_string() };
    Some((scheme.to_lowercase(), host.to_lowercase(), path))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coercions_follow_provider_helpers() {
        assert_eq!(clean_secret_str(" 'abc' "), "abc");
        assert_eq!(clean_secret_str("\"a"), "\"a");
        assert_eq!(to_iso(Some(&json!(1780272000))).as_deref(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!(to_iso(Some(&json!(1e300))), None);
        assert_eq!(to_iso(Some(&json!("2026-08-01T00:00:00Z"))).as_deref(), Some("2026-08-01T00:00:00.000Z"));
        assert_eq!(to_iso(Some(&json!(""))), None);
        assert_eq!(encode_uri_component("a b/é"), "a%20b%2F%C3%A9");
        assert_eq!(decode_uri_component("a%3A%3Ab").as_deref(), Some("a::b"));
        assert_eq!(decode_uri_component("%E0%A4%A"), None);
    }
}
