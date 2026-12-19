//! Small helpers shared by the group-A providers (opendesign, zaiteam,
//! mistral, deepseek, stepfun, muse, gemini, manus, hark, openrouter, trae,
//! zed, notion, antigravity): upstream `providerHelpers.js` bits that are not
//! in [`super::helpers`] yet, kept private to these providers.

use std::path::PathBuf;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{iso_from_ms, now_ms};

use super::helpers;
use crate::Env;
use crate::error::{ProbeError, status_for_http};

/// `cleanSecret`: trimmed, with one pair of surrounding quotes removed.
pub fn clean_secret(value: &str) -> String {
    let raw = value.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        return raw[1..raw.len() - 1].trim().to_string();
    }
    raw.to_string()
}

/// `env.NAME` (exact name, as upstream's object lookup).
pub fn env_get<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map(String::as_str).unwrap_or("")
}

/// `options.x || env.A || env.B || ''` (untrimmed, like upstream).
pub fn first_raw(setting: &str, env: &Env, names: &[&str]) -> String {
    if !setting.is_empty() {
        return setting.to_string();
    }
    names.iter().map(|n| env_get(env, n)).find(|v| !v.is_empty()).unwrap_or("").to_string()
}

/// A raw (untrimmed) string setting.
pub fn raw_setting(settings: &serde_json::Map<String, Value>, key: &str) -> String {
    match settings.get(key) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// `new Date(now).toISOString()`.
pub fn now_iso() -> String {
    iso_from_ms(now_ms())
}

/// A status-only row (`{ provider, status, windows: [], updatedAt }`) plus
/// extra fields.
pub fn status_row(provider: &str, status: LimitStatus, extra: Value) -> Value {
    let mut row = json!({ "provider": provider, "status": status.as_str(), "windows": [], "updatedAt": now_iso() });
    merge(&mut row, extra);
    row
}

/// Shallow `Object.assign(target, extra)` for JSON objects.
pub fn merge(target: &mut Value, extra: Value) {
    if let (Some(t), Value::Object(e)) = (target.as_object_mut(), extra) {
        t.extend(e);
    }
}

/// Whether a string has a C0 control character or DEL.
pub fn has_control(value: &str) -> bool {
    value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f)
}

/// The RFC 6265 token characters of a cookie name.
fn cookie_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c)
}

/// The cookie-octet characters of a cookie value.
fn cookie_value_char(c: char) -> bool {
    matches!(c as u32, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e)
}

/// One `name=value` cookie pair (value may be empty).
pub fn is_cookie_pair(pair: &str) -> bool {
    let Some((name, value)) = pair.split_once('=') else { return false };
    !name.is_empty() && name.chars().all(cookie_name_char) && value.chars().all(cookie_value_char)
}

/// Strip a leading `Cookie:` header name (case-insensitive).
pub fn strip_cookie_prefix(raw: &str) -> &str {
    let lower = raw.to_ascii_lowercase();
    if lower.starts_with("cookie") {
        let rest = raw[6..].trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            return rest.trim_start();
        }
    }
    raw
}

/// The status a non-OK HTTP response maps to with `statusForHttp`.
pub fn http_error(status: u16, message: &str) -> ProbeError {
    ProbeError::new(status_for_http(status), message.to_string()).with_http_status(status)
}

/// `sharedDataDir({ env })`: upstream's data directory, where this app keeps
/// its own `rs-` files.
pub fn shared_data_dir(env: &Env) -> Option<PathBuf> {
    if let Some(dir) = helpers::env_text(env, "TOKEN_MONITOR_SHARED_DIR") {
        return Some(PathBuf::from(dir));
    }
    let home = helpers::home_dir(env)?;
    Some(match helpers::platform() {
        "darwin" => home.join("Library").join("Application Support").join("Token Monitor"),
        "win32" => helpers::env_text(env, "APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Token Monitor"),
        _ => helpers::env_text(env, "XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Token Monitor"),
    })
}

/// A finite JSON number (`typeof v === 'number' && Number.isFinite(v)`).
pub fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `Number(value)` for JSON (strings parsed, null → 0, bool → 0/1).
pub fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                0.0
            } else {
                tm_core::limits::util::parse_js_number(s).unwrap_or(f64::NAN)
            }
        }
        _ => f64::NAN,
    }
}

/// Clamp to `0..=100`.
pub fn clamp_percent(value: f64) -> f64 {
    value.clamp(0.0, 100.0)
}

/// JS truthiness of a JSON value.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|v| v != 0.0 && !v.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// A JSON string field, or `""`.
pub fn str_field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `Buffer.from(text, 'base64url')` (also accepts standard base64 and
/// padding); invalid characters end the decode like Node does.
pub fn base64url_decode(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => break,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_and_cookies() {
        assert_eq!(clean_secret("  \"k\"  "), "k");
        assert_eq!(clean_secret("'a'"), "a");
        assert_eq!(clean_secret("\""), "\"");
        assert!(is_cookie_pair("a=b=="));
        assert!(is_cookie_pair("a="));
        assert!(!is_cookie_pair("bare"));
        assert!(!is_cookie_pair("a=x y"));
        assert_eq!(strip_cookie_prefix("Cookie: a=1"), "a=1");
        assert_eq!(strip_cookie_prefix("cookies=1"), "cookies=1");
        assert_eq!(base64url_decode("eyJhIjoxfQ"), b"{\"a\":1}");
    }
}
