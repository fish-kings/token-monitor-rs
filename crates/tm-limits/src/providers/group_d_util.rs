//! Private helpers shared by the Z.ai, Grok, MiniMax, Alibaba and
//! Third-party providers: `providerHelpers.js` coercions, local-calendar
//! dates, URL encoding, base64url, a small AES-256-GCM decryptor (ZCode's
//! credential envelope) and a line-oriented stdio child (Grok's JSON-RPC).

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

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
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0;
    for c in text.trim_end_matches('=').bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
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

/// Bytes of a lowercase hex string.
pub fn hex_bytes(hex: &str) -> Vec<u8> {
    (0..hex.len() / 2).filter_map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok()).collect()
}

/// SHA-256 digest bytes.
pub fn sha256(input: &str) -> Vec<u8> {
    hex_bytes(&tm_core::limits::util::sha256_hex(input))
}

// ---------------------------------------------------------------------------
// AES-256-GCM (decrypt only)
// ---------------------------------------------------------------------------

const SBOX: [u8; 256] = [
    0x63, 0x7c, 0x77, 0x7b, 0xf2, 0x6b, 0x6f, 0xc5, 0x30, 0x01, 0x67, 0x2b, 0xfe, 0xd7, 0xab, 0x76, 0xca, 0x82, 0xc9,
    0x7d, 0xfa, 0x59, 0x47, 0xf0, 0xad, 0xd4, 0xa2, 0xaf, 0x9c, 0xa4, 0x72, 0xc0, 0xb7, 0xfd, 0x93, 0x26, 0x36, 0x3f,
    0xf7, 0xcc, 0x34, 0xa5, 0xe5, 0xf1, 0x71, 0xd8, 0x31, 0x15, 0x04, 0xc7, 0x23, 0xc3, 0x18, 0x96, 0x05, 0x9a, 0x07,
    0x12, 0x80, 0xe2, 0xeb, 0x27, 0xb2, 0x75, 0x09, 0x83, 0x2c, 0x1a, 0x1b, 0x6e, 0x5a, 0xa0, 0x52, 0x3b, 0xd6, 0xb3,
    0x29, 0xe3, 0x2f, 0x84, 0x53, 0xd1, 0x00, 0xed, 0x20, 0xfc, 0xb1, 0x5b, 0x6a, 0xcb, 0xbe, 0x39, 0x4a, 0x4c, 0x58,
    0xcf, 0xd0, 0xef, 0xaa, 0xfb, 0x43, 0x4d, 0x33, 0x85, 0x45, 0xf9, 0x02, 0x7f, 0x50, 0x3c, 0x9f, 0xa8, 0x51, 0xa3,
    0x40, 0x8f, 0x92, 0x9d, 0x38, 0xf5, 0xbc, 0xb6, 0xda, 0x21, 0x10, 0xff, 0xf3, 0xd2, 0xcd, 0x0c, 0x13, 0xec, 0x5f,
    0x97, 0x44, 0x17, 0xc4, 0xa7, 0x7e, 0x3d, 0x64, 0x5d, 0x19, 0x73, 0x60, 0x81, 0x4f, 0xdc, 0x22, 0x2a, 0x90, 0x88,
    0x46, 0xee, 0xb8, 0x14, 0xde, 0x5e, 0x0b, 0xdb, 0xe0, 0x32, 0x3a, 0x0a, 0x49, 0x06, 0x24, 0x5c, 0xc2, 0xd3, 0xac,
    0x62, 0x91, 0x95, 0xe4, 0x79, 0xe7, 0xc8, 0x37, 0x6d, 0x8d, 0xd5, 0x4e, 0xa9, 0x6c, 0x56, 0xf4, 0xea, 0x65, 0x7a,
    0xae, 0x08, 0xba, 0x78, 0x25, 0x2e, 0x1c, 0xa6, 0xb4, 0xc6, 0xe8, 0xdd, 0x74, 0x1f, 0x4b, 0xbd, 0x8b, 0x8a, 0x70,
    0x3e, 0xb5, 0x66, 0x48, 0x03, 0xf6, 0x0e, 0x61, 0x35, 0x57, 0xb9, 0x86, 0xc1, 0x1d, 0x9e, 0xe1, 0xf8, 0x98, 0x11,
    0x69, 0xd9, 0x8e, 0x94, 0x9b, 0x1e, 0x87, 0xe9, 0xce, 0x55, 0x28, 0xdf, 0x8c, 0xa1, 0x89, 0x0d, 0xbf, 0xe6, 0x42,
    0x68, 0x41, 0x99, 0x2d, 0x0f, 0xb0, 0x54, 0xbb, 0x16,
];

struct Aes256 {
    round_keys: [[u8; 16]; 15],
}

impl Aes256 {
    fn new(key: &[u8; 32]) -> Self {
        let mut w = [[0u8; 4]; 60];
        for (i, word) in w.iter_mut().take(8).enumerate() {
            word.copy_from_slice(&key[i * 4..i * 4 + 4]);
        }
        let mut rcon = 1u8;
        for i in 8..60 {
            let mut t = w[i - 1];
            if i % 8 == 0 {
                t = [SBOX[t[1] as usize] ^ rcon, SBOX[t[2] as usize], SBOX[t[3] as usize], SBOX[t[0] as usize]];
                rcon = xtime(rcon);
            } else if i % 8 == 4 {
                t = t.map(|b| SBOX[b as usize]);
            }
            for j in 0..4 {
                w[i][j] = w[i - 8][j] ^ t[j];
            }
        }
        let mut round_keys = [[0u8; 16]; 15];
        for (r, rk) in round_keys.iter_mut().enumerate() {
            for c in 0..4 {
                rk[c * 4..c * 4 + 4].copy_from_slice(&w[r * 4 + c]);
            }
        }
        Aes256 { round_keys }
    }

    fn encrypt(&self, block: &[u8; 16]) -> [u8; 16] {
        let mut s = *block;
        xor_into(&mut s, &self.round_keys[0]);
        for (round, round_key) in self.round_keys.iter().enumerate().skip(1) {
            s = s.map(|b| SBOX[b as usize]);
            // ShiftRows (column-major state).
            let t = s;
            for c in 0..4 {
                for r in 0..4 {
                    s[c * 4 + r] = t[((c + r) % 4) * 4 + r];
                }
            }
            if round != 14 {
                for c in 0..4 {
                    let a = [s[c * 4], s[c * 4 + 1], s[c * 4 + 2], s[c * 4 + 3]];
                    let all = a[0] ^ a[1] ^ a[2] ^ a[3];
                    for r in 0..4 {
                        s[c * 4 + r] = a[r] ^ all ^ xtime(a[r] ^ a[(r + 1) % 4]);
                    }
                }
            }
            xor_into(&mut s, round_key);
        }
        s
    }
}

fn xtime(b: u8) -> u8 {
    (b << 1) ^ if b & 0x80 != 0 { 0x1b } else { 0 }
}

fn xor_into(a: &mut [u8; 16], b: &[u8; 16]) {
    for i in 0..16 {
        a[i] ^= b[i];
    }
}

fn gf_mul(x: u128, y: u128) -> u128 {
    let mut z = 0u128;
    let mut v = y;
    for i in 0..128 {
        if (x >> (127 - i)) & 1 == 1 {
            z ^= v;
        }
        v = if v & 1 == 1 { (v >> 1) ^ (0xe1u128 << 120) } else { v >> 1 };
    }
    z
}

/// AES-256-GCM seal (tests build ZCode envelopes with it).
#[cfg(test)]
pub fn aes256_gcm_encrypt(key: &[u8; 32], iv: &[u8; 12], plain: &[u8]) -> (Vec<u8>, Vec<u8>) {
    let aes = Aes256::new(key);
    let h = u128::from_be_bytes(aes.encrypt(&[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;
    let mut out = Vec::new();
    let mut counter = 1u32;
    for chunk in plain.chunks(16) {
        counter += 1;
        let mut block = j0;
        block[12..].copy_from_slice(&counter.to_be_bytes());
        let stream = aes.encrypt(&block);
        out.extend(chunk.iter().zip(stream.iter()).map(|(c, k)| c ^ k));
    }
    let mut y = 0u128;
    for chunk in out.chunks(16) {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        y = gf_mul(y ^ u128::from_be_bytes(block), h);
    }
    y = gf_mul(y ^ (out.len() as u128 * 8), h);
    let tag = (y ^ u128::from_be_bytes(aes.encrypt(&j0))).to_be_bytes().to_vec();
    (out, tag)
}

/// Base64url without padding (`digest('base64url')`).
pub fn base64url_encode(bytes: &[u8]) -> String {
    const A: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |acc, (i, b)| acc | (*b as u32) << (16 - 8 * i));
        for i in 0..=chunk.len() {
            out.push(A[((n >> (18 - 6 * i)) & 63) as usize] as char);
        }
    }
    out
}

/// AES-256-GCM open with a 12-byte IV and no AAD; `None` when the tag
/// does not verify.
pub fn aes256_gcm_decrypt(key: &[u8; 32], iv: &[u8], ciphertext: &[u8], tag: &[u8]) -> Option<Vec<u8>> {
    if iv.len() != 12 || tag.len() != 16 {
        return None;
    }
    let aes = Aes256::new(key);
    let h = u128::from_be_bytes(aes.encrypt(&[0u8; 16]));
    let mut j0 = [0u8; 16];
    j0[..12].copy_from_slice(iv);
    j0[15] = 1;
    // GHASH over the ciphertext and the length block.
    let mut y = 0u128;
    for chunk in ciphertext.chunks(16) {
        let mut block = [0u8; 16];
        block[..chunk.len()].copy_from_slice(chunk);
        y = gf_mul(y ^ u128::from_be_bytes(block), h);
    }
    y = gf_mul(y ^ (ciphertext.len() as u128 * 8), h);
    let expected = (y ^ u128::from_be_bytes(aes.encrypt(&j0))).to_be_bytes();
    if expected.iter().zip(tag).fold(0u8, |acc, (a, b)| acc | (a ^ b)) != 0 {
        return None;
    }
    let mut counter = u32::from_be_bytes([j0[12], j0[13], j0[14], j0[15]]);
    let mut out = Vec::with_capacity(ciphertext.len());
    for chunk in ciphertext.chunks(16) {
        counter = counter.wrapping_add(1);
        let mut block = j0;
        block[12..].copy_from_slice(&counter.to_be_bytes());
        let stream = aes.encrypt(&block);
        out.extend(chunk.iter().zip(stream.iter()).map(|(c, k)| c ^ k));
    }
    Some(out)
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
