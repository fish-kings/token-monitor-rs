//! Private helpers shared by the Z.ai, Grok, MiniMax, Alibaba and
//! Third-party providers: `providerHelpers.js` coercions, local-calendar
//! dates, URL encoding, base64url, an AES-256-GCM decryptor over the
//! RustCrypto `aes-gcm` crate (ZCode's credential envelope) and a line-oriented stdio child (Grok's JSON-RPC).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit};
use chrono::{Datelike, Local, TimeZone};
use serde_json::{Map, Value, json};

use crate::Env;
use crate::error::ProbeError;
use crate::probe::CancelToken;

// ---------------------------------------------------------------------------
// providerHelpers.js
// ---------------------------------------------------------------------------

/// `cleanSecret(value)` on text: trimmed, one layer of quotes removed.
pub fn clean_secret(value: &str) -> String {
    let raw = value.trim();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        return raw[1..raw.len() - 1].trim().to_string();
    }
    raw.to_string()
}

/// `cleanSecret(value)` on a JSON value (strings only).
pub fn clean_value(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => clean_secret(s),
        _ => String::new(),
    }
}

/// `env[name]` (exact key) or `''`.
pub fn env_get<'a>(env: &'a Env, name: &str) -> &'a str {
    env.get(name).map(String::as_str).unwrap_or("")
}

/// `String(options[key] || '')` for a string setting (untrimmed).
pub fn setting_raw(settings: &Map<String, Value>, key: &str) -> String {
    match settings.get(key) {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// `errorWithStatus(status, message)`.
pub fn status_error(status: &str, message: &str) -> ProbeError {
    let mut error = ProbeError::unavailable(message);
    error.status = status.to_string();
    error
}

/// `numberOrNull` (`Number(value)` for numbers and numeric strings).
pub fn num(value: Option<&Value>) -> Option<f64> {
    tm_core::limits::util::number_or_null(value)
}

/// `Math.max(0, Math.min(100, v))`.
pub fn clamp_percent(v: f64) -> f64 {
    v.clamp(0.0, 100.0)
}

/// `Math.round(v * 100) / 100`.
pub fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// A JSON number (integral values without a fraction).
pub fn jnum(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 9e15 { json!(v as i64) } else { json!(v) }
}

/// `sharedDataDir({ env })`: the data directory where this app keeps its
/// own `rs-` files.
pub fn shared_data_dir(env: &Env) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    if let Some(dir) = super::helpers::env_text(env, "TOKEN_MONITOR_SHARED_DIR") {
        return Some(PathBuf::from(dir));
    }
    let home = super::helpers::home_dir(env)?;
    Some(match super::helpers::platform() {
        "darwin" => home.join("Library").join("Application Support").join("Token Monitor"),
        "win32" => super::helpers::env_text(env, "APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Roaming"))
            .join("Token Monitor"),
        _ => super::helpers::env_text(env, "XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".config"))
            .join("Token Monitor"),
    })
}

/// `JSON.parse(readFileSync(path))`, `None` on any failure.
pub fn read_json_file(path: &std::path::Path) -> Option<Value> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// `normalizeNamedProfileName(value, { reservedNames })`.
pub fn normalize_named_profile_name(value: &str, reserved: &[&str]) -> String {
    let raw = value.trim();
    if raw.is_empty() || raw.len() > 256 || raw.contains('@') || {
        let lower = raw.to_ascii_lowercase();
        lower.starts_with("http://") || lower.starts_with("https://")
    } {
        return String::new();
    }
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = clean.to_lowercase();
    let reserved_hit =
        ["__proto__", "prototype", "constructor"].iter().chain(reserved).any(|r| r.trim().to_lowercase() == lower);
    if clean.is_empty()
        || clean.chars().count() > 64
        || !clean.chars().all(|c| c.is_alphanumeric() || c == ' ' || c == '.' || c == '_' || c == '-')
        || reserved_hit
    {
        return String::new();
    }
    clean
}

// ---------------------------------------------------------------------------
// Local calendar
// ---------------------------------------------------------------------------

fn local(ms: i64) -> chrono::DateTime<Local> {
    Local.timestamp_millis_opt(ms).single().unwrap_or_else(Local::now)
}

fn local_midnight(date: chrono::NaiveDate) -> i64 {
    date.and_hms_opt(0, 0, 0)
        .and_then(|d| Local.from_local_datetime(&d).earliest())
        .map(|d| d.timestamp_millis())
        .unwrap_or(0)
}

/// `yyyy-MM-dd` of the local date (`toLocaleDateString('en-CA')`).
pub fn local_day_key(ms: i64) -> String {
    local(ms).format("%Y-%m-%d").to_string()
}

pub fn start_of_local_day(ms: i64) -> i64 {
    local_midnight(local(ms).date_naive())
}

/// Today plus the six days before it.
pub fn start_of_local_week(ms: i64) -> i64 {
    local_midnight(local(ms).date_naive() - chrono::Days::new(6))
}

pub fn start_of_local_month(ms: i64) -> i64 {
    local_midnight(local(ms).date_naive().with_day(1).unwrap_or_else(|| local(ms).date_naive()))
}

// ---------------------------------------------------------------------------
// Encoding
// ---------------------------------------------------------------------------

/// `encodeURIComponent`.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `URLSearchParams` serialization (`application/x-www-form-urlencoded`).
pub fn form_encode(pairs: &[(&str, &str)]) -> String {
    let enc = |text: &str| {
        let mut out = String::new();
        for b in text.bytes() {
            if b.is_ascii_alphanumeric() || b"*-._".contains(&b) {
                out.push(b as char);
            } else if b == b' ' {
                out.push('+');
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    };
    pairs.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&")
}

/// `decodeURIComponent` (`None` on malformed escapes or invalid UTF-8).
pub fn decode_uri_component(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Base64url (or standard base64) decoding, padding optional.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    super::helpers::base64_decode_lenient(text)
}

pub use super::helpers::base64url_encode;

/// Bytes of a lowercase hex string.
pub fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()).collect()
}

/// SHA-256 digest bytes.
pub fn sha256(input: &str) -> Vec<u8> {
    use sha2::Digest as _;
    sha2::Sha256::digest(input.as_bytes()).to_vec()
}

// ---------------------------------------------------------------------------
// AES-256-GCM (RustCrypto `aes-gcm`)
// ---------------------------------------------------------------------------

/// AES-256-GCM seal with a 12-byte IV and no AAD, returning
/// `(ciphertext, tag)` (tests build ZCode envelopes with it).
#[cfg(test)]
pub fn aes256_gcm_encrypt(key: &[u8; 32], iv: &[u8; 12], plain: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let cipher = Aes256Gcm::new(&(*key).into());
    let mut sealed = cipher.encrypt(&(*iv).into(), plain).expect("AES-GCM seal");
    let tag = sealed.split_off(sealed.len() - 16);
    (sealed, tag)
}

/// AES-256-GCM open with a 12-byte IV and no AAD; `None` when the tag
/// does not verify.
pub fn aes256_gcm_decrypt(key: &[u8; 32], iv: &[u8], ciphertext: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    if tag.len() != 16 {
        return None;
    }
    let iv: [u8; 12] = iv.try_into().ok()?;
    let mut sealed = Vec::with_capacity(ciphertext.len() + tag.len());
    sealed.extend_from_slice(ciphertext);
    sealed.extend_from_slice(tag);
    Aes256Gcm::new(&(*key).into()).decrypt(&iv.into(), sealed.as_slice()).ok()
}

// ---------------------------------------------------------------------------
// Line-oriented stdio child
// ---------------------------------------------------------------------------

/// What the stdio child produced next.
pub enum ChildLine {
    Line(String),
    /// stdout closed (the child exited); the exit code when known.
    Exited(Option<i32>),
}

/// A child with piped stdin/stdout, killed (with its process group on
/// Unix) when dropped.
pub struct StdioChild {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
}

impl StdioChild {
    pub fn spawn(command: &str, args: &[String], env: &Env) -> Result<Self, ProbeError> {
        let mut cmd = Command::new(command);
        cmd.args(args).env_clear().envs(env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let mut child = cmd.spawn().map_err(|e| {
            let code = if e.kind() == std::io::ErrorKind::NotFound { "ENOENT" } else { "ESPAWN" };
            ProbeError::unavailable(format!("{command} could not start")).with_code(code)
        })?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let Some(stdout) = stdout else { return };
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(StdioChild { child, stdin, lines: rx })
    }

    pub fn write_line(&mut self, line: &str) -> Result<(), ProbeError> {
        let stdin = self.stdin.as_mut().ok_or_else(|| ProbeError::unavailable("stdin closed"))?;
        stdin
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|_| stdin.flush())
            .map_err(|_| ProbeError::unavailable("could not write to the CLI").with_code("EPIPE"))
    }

    /// The next stdout line before `deadline`; `Ok(None)` on timeout.
    pub fn next_line(&mut self, deadline: Instant, cancel: &CancelToken) -> Result<Option<ChildLine>, ProbeError> {
        loop {
            cancel.check()?;
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(None);
            }
            match self.lines.recv_timeout(left.min(Duration::from_millis(100))) {
                Ok(line) => return Ok(Some(ChildLine::Line(line))),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    let code = self.child.wait().ok().and_then(|s| s.code());
                    return Ok(Some(ChildLine::Exited(code)));
                }
            }
        }
    }
}

impl Drop for StdioChild {
    fn drop(&mut self) {
        self.stdin.take();
        #[cfg(unix)]
        unsafe {
            libc::kill(-(self.child.id() as i32), libc::SIGKILL);
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_gcm_matches_the_nist_vectors() {
        // GCM spec test cases 13 and 14 (AES-256, zero key and IV).
        let key = [0u8; 32];
        let iv = [0u8; 12];
        assert_eq!(aes256_gcm_decrypt(&key, &iv, &[], &hex_bytes("530f8afbc74536b9a963b4f1c4cb738b")), Some(vec![]));
        let plain = aes256_gcm_decrypt(
            &key,
            &iv,
            &hex_bytes("cea7403d4d606b6e074ec5d3baf39d18"),
            &hex_bytes("d0d1c8a799996bf0265b98b5d48ab919"),
        );
        assert_eq!(plain, Some(vec![0u8; 16]));
        assert_eq!(
            aes256_gcm_decrypt(
                &key,
                &iv,
                &hex_bytes("cea7403d4d606b6e074ec5d3baf39d18"),
                &hex_bytes("d0d1c8a799996bf0265b98b5d48ab918")
            ),
            None
        );
    }

    #[test]
    fn encodings() {
        assert_eq!(form_encode(&[("a b", "x/y*")]), "a+b=x%2Fy*");
        assert_eq!(encode_uri_component("a b/é"), "a%20b%2F%C3%A9");
        assert_eq!(decode_uri_component("a%20b"), Some("a b".into()));
        assert_eq!(base64url_decode("aGk_").unwrap(), vec![0x68, 0x69, 0x3f]);
        assert_eq!(clean_secret(" 'k' "), "k");
    }
}
