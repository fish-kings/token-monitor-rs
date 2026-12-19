//! Private helpers shared by the WorkBuddy, Kimi, Ollama, Volcengine and
//! MiMo providers: upstream `providerHelpers.js` coercions that the shared
//! helpers module does not carry yet, a small SHA-256/HMAC (Volcengine's
//! request signing), the local IANA zone name and case-insensitive text
//! scanning for the HTML readers (the crate has no regex dependency).

use std::path::PathBuf;

use serde_json::Value;
use tm_core::limits::util::{normalize_iso, number_or_null};

use crate::Env;

// ---------------------------------------------------------------------------
// providerHelpers.js
// ---------------------------------------------------------------------------

/// `cleanSecret(value)`: strings only, trimmed, one layer of quotes removed.
pub fn clean_secret_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => clean_secret(s),
        _ => String::new(),
    }
}

/// `cleanSecret` on text.
pub fn clean_secret(value: &str) -> String {
    let raw = value.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        return raw[1..raw.len() - 1].trim().to_string();
    }
    raw.to_string()
}

/// `cleanSecret(options[key])` for a settings map.
pub fn setting_secret(settings: &serde_json::Map<String, Value>, key: &str) -> String {
    clean_secret_value(settings.get(key))
}

/// `cleanSecret(env[name])`.
pub fn env_secret(env: &Env, name: &str) -> String {
    env.get(name).map(|v| clean_secret(v)).unwrap_or_default()
}

/// The first non-empty `cleanSecret(env[name])`.
pub fn pick_env(env: &Env, names: &[&str]) -> String {
    names.iter().map(|n| env_secret(env, n)).find(|v| !v.is_empty()).unwrap_or_default()
}

/// `toIso(value)`: epoch seconds/ms numbers or date strings.
pub fn to_iso(value: Option<&Value>) -> Option<String> {
    normalize_iso(value)
}

/// `numberOrNull`.
pub fn num(value: Option<&Value>) -> Option<f64> {
    number_or_null(value)
}

/// `Math.max(0, Math.min(100, v))`.
pub fn clamp_percent(v: f64) -> f64 {
    v.clamp(0.0, 100.0)
}

/// A string field (non-strings read as empty), untrimmed.
pub fn str_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `typeof value === 'string' ? value.trim() : ''`.
pub fn clean_text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).map(str::trim).unwrap_or("").to_string()
}

/// `value && typeof value === 'object' && !Array.isArray(value)`.
pub fn is_object(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_object)
}

/// `JSON.parse` of a response body, `None` when malformed.
pub fn parse_json(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

/// The previous rows' account keys for `provider` with `source` (any when
/// empty).
pub fn row_removed(provider: &str, account_key: &str) -> Value {
    serde_json::json!({ "provider": provider, "accountKey": account_key, "removed": true })
}

/// `os.homedir()` for the probe's environment.
pub fn home(env: &Env) -> Option<PathBuf> {
    super::helpers::home_dir(env)
}

// ---------------------------------------------------------------------------
// Time zone
// ---------------------------------------------------------------------------

/// `Intl.DateTimeFormat().resolvedOptions().timeZone`: `TZ` when it names a
/// zone, else the `/etc/localtime` link target.
pub fn local_time_zone(env: &Env) -> String {
    if let Some(tz) = env.get("TZ").map(|v| v.trim_start_matches(':').trim().to_string())
        && tz.contains('/')
    {
        return tz;
    }
    #[cfg(unix)]
    if let Ok(target) = std::fs::read_link("/etc/localtime") {
        let text = target.to_string_lossy().into_owned();
        if let Some(index) = text.find("zoneinfo/") {
            return text[index + "zoneinfo/".len()..].to_string();
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// SHA-256 / HMAC-SHA256
// ---------------------------------------------------------------------------

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

/// SHA-256 of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] =
        [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in message.chunks(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(v);
        }
    }
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// HMAC-SHA256(key, message).
pub fn hmac_sha256(key: &[u8], message: &[u8]) -> [u8; 32] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner: Vec<u8> = block.iter().map(|b| b ^ 0x36).collect();
    inner.extend_from_slice(message);
    let inner_hash = sha256(&inner);
    let mut outer: Vec<u8> = block.iter().map(|b| b ^ 0x5c).collect();
    outer.extend_from_slice(&inner_hash);
    sha256(&outer)
}

// ---------------------------------------------------------------------------
// Case-insensitive text scanning (HTML readers)
// ---------------------------------------------------------------------------

/// ASCII-lowercased copy with identical byte offsets.
pub fn lower(text: &str) -> String {
    text.to_ascii_lowercase()
}

/// Byte index of `needle` in `hay` at or after `from` (ASCII
/// case-insensitive; `hay_lower` is `lower(hay)`).
pub fn find_ci(hay_lower: &str, needle: &str, from: usize) -> Option<usize> {
    if from > hay_lower.len() {
        return None;
    }
    hay_lower[from..].find(&needle.to_ascii_lowercase()).map(|i| i + from)
}

/// Skip ASCII whitespace from `i`.
pub fn skip_ws(text: &str, mut i: usize) -> usize {
    let bytes = text.as_bytes();
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Whether `text[i..]` starts with `prefix` (ASCII case-insensitive).
pub fn starts_ci(text: &str, i: usize, prefix: &str) -> bool {
    text.as_bytes()
        .get(i..i + prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}

/// Parse a decimal number (`[0-9]+(\.[0-9]+)?`) at `i`; returns the text
/// and the end index.
pub fn decimal_at(text: &str, i: usize) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    if j + 1 < bytes.len() && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
        j += 1;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
    }
    Some((&text[i..j], j))
}

/// Skip one HTML tag `<name …>` at `i` (after optional whitespace) whose
/// name is `name`; returns the index after `>`.
pub fn skip_tag(text: &str, i: usize, name: &str) -> Option<usize> {
    let i = skip_ws(text, i);
    if !starts_ci(text, i, &format!("<{name}")) {
        return None;
    }
    let after = i + 1 + name.len();
    let next = text.as_bytes().get(after).copied();
    if !matches!(next, Some(b'>') | Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r') | Some(b'/')) {
        return None;
    }
    text[after..].find('>').map(|j| after + j + 1)
}

/// Skip a closing tag `</name\s*>` at `i` (after optional whitespace).
pub fn skip_close_tag(text: &str, i: usize, name: &str) -> Option<usize> {
    let i = skip_ws(text, i);
    if !starts_ci(text, i, &format!("</{name}")) {
        return None;
    }
    let j = skip_ws(text, i + 2 + name.len());
    (text.as_bytes().get(j) == Some(&b'>')).then_some(j + 1)
}

/// Skip `<name[^>]*>` at `i` (after optional whitespace) without a word
/// boundary after the name, exactly like the upstream patterns.
pub fn skip_tag_loose(text: &str, i: usize, name: &str) -> Option<usize> {
    let i = skip_ws(text, i);
    if !starts_ci(text, i, &format!("<{name}")) {
        return None;
    }
    let after = i + 1 + name.len();
    text[after..].find('>').map(|j| after + j + 1)
}

// ---------------------------------------------------------------------------
// URLs (redirect targets)
// ---------------------------------------------------------------------------

/// The parts of an absolute URL the redirect checks read (`new URL`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Url {
    /// Lowercase, without `:` (`https`).
    pub scheme: String,
    /// Lowercase host name.
    pub host: String,
    pub port: String,
    pub has_userinfo: bool,
    /// Starts with `/`.
    pub path: String,
    /// `?…` or empty.
    pub query: String,
    /// `#…` or empty.
    pub hash: String,
}

impl Url {
    /// `new URL(text)` for absolute URLs.
    pub fn parse(text: &str) -> Option<Url> {
        let text = text.trim();
        let (scheme, rest) = text.split_once("://")?;
        if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
            return None;
        }
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (authority, tail) = rest.split_at(end);
        let (has_userinfo, hostport) = match authority.rfind('@') {
            Some(i) => (true, &authority[i + 1..]),
            None => (false, authority),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
            _ => (hostport, ""),
        };
        if host.is_empty() {
            return None;
        }
        let (before_hash, hash) = match tail.find('#') {
            Some(i) => (&tail[..i], &tail[i..]),
            None => (tail, ""),
        };
        let (path, query) = match before_hash.find('?') {
            Some(i) => (&before_hash[..i], &before_hash[i..]),
            None => (before_hash, ""),
        };
        let scheme = scheme.to_ascii_lowercase();
        // Default ports are dropped, like WHATWG URL.
        let port = if (scheme == "https" && port == "443") || (scheme == "http" && port == "80") { "" } else { port };
        Some(Url {
            scheme,
            host: host.to_ascii_lowercase(),
            port: port.to_string(),
            has_userinfo,
            path: if path.is_empty() { "/".into() } else { path.to_string() },
            query: if query == "?" { String::new() } else { query.to_string() },
            hash: if hash == "#" { String::new() } else { hash.to_string() },
        })
    }

    /// `new URL(location, base)`.
    pub fn join(&self, location: &str) -> Option<Url> {
        let location = location.trim();
        if location.contains("://") && Url::parse(location).is_some() {
            return Url::parse(location);
        }
        if let Some(rest) = location.strip_prefix("//") {
            return Url::parse(&format!("{}://{rest}", self.scheme));
        }
        let origin = self.origin();
        if location.starts_with('/') {
            return Url::parse(&format!("{origin}{location}"));
        }
        if location.starts_with('?') {
            return Url::parse(&format!("{origin}{}{location}", self.path));
        }
        if location.starts_with('#') {
            return Url::parse(&format!("{origin}{}{}{location}", self.path, self.query));
        }
        let dir = &self.path[..self.path.rfind('/').map(|i| i + 1).unwrap_or(0)];
        Url::parse(&format!("{origin}{dir}{location}"))
    }

    pub fn origin(&self) -> String {
        if self.port.is_empty() {
            format!("{}://{}", self.scheme, self.host)
        } else {
            format!("{}://{}:{}", self.scheme, self.host, self.port)
        }
    }

    /// `url.href` (without user info).
    pub fn href(&self) -> String {
        format!("{}{}{}{}", self.origin(), self.path, self.query, self.hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::limits::util::{hex, sha256_hex};

    #[test]
    fn sha256_and_hmac_match_known_vectors() {
        assert_eq!(hex(&sha256(b"")), sha256_hex(""));
        assert_eq!(hex(&sha256(&[b'a'; 200])), sha256_hex(&"a".repeat(200)));
        // RFC 4231 test case 2.
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn secrets_and_scanning() {
        assert_eq!(clean_secret("  \"abc\" "), "abc");
        assert_eq!(clean_secret("'x'"), "x");
        let html = "<SPAN class=a> 12.5 </span >";
        let after = skip_tag(html, 0, "span").unwrap();
        let start = skip_ws(html, after);
        let (n, end) = decimal_at(html, start).unwrap();
        assert_eq!(n, "12.5");
        assert!(skip_close_tag(html, end, "span").is_some());
        assert_eq!(find_ci(&lower(html), "CLASS", 0), Some(6));
    }
}
