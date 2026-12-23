//! Grok (xAI) SuperGrok usage (upstream `src/shared/providers/grok/
//! {account,limits}.js`).
//!
//! Primary lane: the Grok CLI's `grok agent stdio` JSON-RPC `x.ai/billing`
//! method, then `grok usage --json` on unified 2.x CLIs. Fallback: the
//! grok.com gRPC-web `GetGrokCreditsConfig` endpoint with the bearer token
//! from `~/.grok/auth.json` (or `GROK_BEARER_TOKEN`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};

use super::group_d_util::{
    ChildLine, StdioChild, base64url_decode, clean_secret, decode_uri_component, env_get, setting_raw,
};
use super::helpers::{self, ProcessSpec, env_value, run_process, unique_strings};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountSource, SourceKind, SourceRelation};
use crate::error::{ProbeError, REQUEST_TIMEOUT};
use crate::http::{Request, Response};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const GROK_WEB_BILLING_GRPC_URL: &str = "https://grok.com/grok_api_v2.GrokBuildBilling/GetGrokCreditsConfig";
const GROK_BILLING_TIMEOUT_MS: u64 = 12_000;
const GROK_RPC_TIMEOUT_MS: u64 = 5_000;
const GROK_KEY_NAMES: &[&str] = &["GROK_BEARER_TOKEN"];
const GROK_OIDC_PREFIX: &str = "https://auth.x.ai::";
const GROK_LEGACY_SCOPE: &str = "https://accounts.x.ai/sign-in";
const GROK_UNIFIED_SCOPE: &str = "cursor::session";
const GROK_UNIFIED_AUTH_OVERRIDES: &[&str] =
    &["GROK_AUTH_PATH", "CURSOR_API_KEY", "CURSOR_AUTH_TOKEN", "CURSOR_REFRESH_TOKEN", "CURSOR_TOKEN_COMMAND"];

/// The Grok provider.
#[derive(Default)]
pub struct GrokLimits;

impl GrokLimits {
    pub fn new() -> Self {
        GrokLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        AccountDeclaration::new(
            "grok",
            vec![
                AccountSource {
                    id: "rpc",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["grok"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["grok"],
                },
            ],
        )
    })
}

impl LimitsProvider for GrokLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_grok_limits(options, ctx).map(|row| vec![row])
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// A resolved bearer credential (`{ token, source, email, path }`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GrokCredential {
    pub token: String,
    pub source: String,
    pub email: String,
    pub path: Option<PathBuf>,
    /// Read from a WSL home (the local CLI cannot bill it).
    pub wsl: bool,
}

/// `resolveGrokHome(env)`.
pub fn resolve_grok_home(env: &Env) -> Option<PathBuf> {
    let explicit = env_get(env, "GROK_HOME").trim();
    if !explicit.is_empty() {
        let path = PathBuf::from(explicit);
        return Some(if path.is_absolute() { path } else { std::env::current_dir().ok()?.join(path) });
    }
    helpers::home_dir(env).map(|h| h.join(".grok"))
}

/// `readAuthJson`: OIDC scope first, then legacy `/sign-in`, then any keyed
/// entry; `required_scope` picks exactly that scope.
pub fn read_auth_json(home: &Path, required_scope: Option<&str>) -> Option<GrokCredential> {
    let path = home.join("auth.json");
    let raw = std::fs::read_to_string(&path).ok()?;
    let root: Value = serde_json::from_str(&raw).ok()?;
    let entries: Vec<(&String, &Value)> = root
        .as_object()?
        .iter()
        .filter(|(_, v)| v.get("key").and_then(Value::as_str).is_some_and(|k| !k.trim().is_empty()))
        .collect();
    let oidc = entries.iter().position(|(s, _)| s.starts_with(GROK_OIDC_PREFIX));
    let legacy = entries.iter().position(|(s, _)| *s == GROK_LEGACY_SCOPE || s.contains("/sign-in"));
    let picked = match required_scope {
        Some(scope) => entries.iter().position(|(s, _)| *s == scope),
        None => oidc.or(legacy).or((!entries.is_empty()).then_some(0)),
    }?;
    let (scope, entry) = entries[picked];
    let source = if Some(picked) == oidc {
        "auth.json-oidc".to_string()
    } else if Some(picked) == legacy {
        "auth.json-legacy".to_string()
    } else {
        format!("auth.json:{scope}")
    };
    Some(GrokCredential {
        token: entry["key"].as_str().unwrap_or("").trim().to_string(),
        source,
        email: entry.get("email").and_then(Value::as_str).map(str::trim).unwrap_or("").to_string(),
        path: Some(path),
        wsl: false,
    })
}

fn explicit_credential(env: &Env, options: &ProbeOptions) -> Option<GrokCredential> {
    let setting = clean_secret(&setting_raw(&options.settings, "grokBearerToken"));
    if !setting.is_empty() {
        return Some(GrokCredential { token: setting, source: "settings".into(), ..Default::default() });
    }
    GROK_KEY_NAMES.iter().map(|n| clean_secret(env_get(env, n))).find(|v| !v.is_empty()).map(|token| GrokCredential {
        token,
        source: "env".into(),
        ..Default::default()
    })
}

/// `wslGrokHomes`: `/home/<user>/.grok` and `/root/.grok` of each running
/// WSL distribution (Windows only).
fn wsl_grok_homes(cancel: &crate::probe::CancelToken) -> Vec<PathBuf> {
    let mut homes = Vec::new();
    for distro in crate::cli_env::list_running_wsl_distros(cancel) {
        let root = format!("\\\\wsl$\\{distro}\\home");
        if let Ok(users) = std::fs::read_dir(&root) {
            for user in users.flatten() {
                homes.push(PathBuf::from(format!("{root}\\{}\\.grok", user.file_name().to_string_lossy())));
            }
        }
        homes.push(PathBuf::from(format!("\\\\wsl$\\{distro}\\root\\.grok")));
    }
    homes
}

/// `resolveGrokCredential`: explicit settings > env > a configured home's
/// auth.json > (Windows) the newest auth.json of the native and WSL homes.
pub fn resolve_grok_credential(env: &Env, options: &ProbeOptions) -> Option<GrokCredential> {
    if let Some(explicit) = explicit_credential(env, options) {
        return Some(explicit);
    }
    let configured = setting_raw(&options.settings, "grokHome");
    if !configured.trim().is_empty() || !env_get(env, "GROK_HOME").trim().is_empty() {
        let home =
            if configured.trim().is_empty() { resolve_grok_home(env)? } else { PathBuf::from(configured.trim()) };
        return read_auth_json(&home, None);
    }
    if helpers::platform() != "win32" {
        return read_auth_json(&resolve_grok_home(env)?, None);
    }
    let mut candidates: Vec<(PathBuf, bool)> = resolve_grok_home(env).into_iter().map(|h| (h, false)).collect();
    candidates.extend(wsl_grok_homes(&crate::probe::CancelToken::new()).into_iter().map(|h| (h, true)));
    let mut ranked: Vec<(std::time::SystemTime, PathBuf, bool)> = candidates
        .into_iter()
        .filter_map(|(home, wsl)| {
            let modified = std::fs::metadata(home.join("auth.json")).ok()?.modified().unwrap_or(std::time::UNIX_EPOCH);
            Some((modified, home, wsl))
        })
        .collect();
    ranked.sort_by_key(|r| std::cmp::Reverse(r.0));
    ranked.into_iter().find_map(|(_, home, wsl)| read_auth_json(&home, None).map(|c| GrokCredential { wsl, ..c }))
}

/// `grokAccountKey`: the OIDC issuer/subject pair when the token is a known
/// JWT, else a hash of the token.
pub fn grok_account_key(credential: &GrokCredential) -> String {
    let parts: Vec<&str> = credential.token.split('.').collect();
    let b64 = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if parts.len() == 3 && parts.iter().all(|p| b64(p)) {
        let decode = |p: &str| base64url_decode(p).and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        if let (Some(header), Some(claims)) = (decode(parts[0]), decode(parts[1])) {
            let iss = claims.get("iss").and_then(Value::as_str).unwrap_or("");
            let known = iss == "https://auth.x.ai"
                || (credential.source == format!("auth.json:{GROK_UNIFIED_SCOPE}")
                    && iss == "https://authentication.cursor.sh");
            let alg = header.get("alg").and_then(Value::as_str).unwrap_or("");
            let sub = claims.get("sub").and_then(Value::as_str).unwrap_or("");
            if header.is_object()
                && !alg.trim().is_empty()
                && alg == alg.trim()
                && alg != "none"
                && known
                && !sub.trim().is_empty()
                && sub == sub.trim()
            {
                return hash_key(&["grok", "oidc", iss, sub]);
            }
        }
    }
    hash_key(&["grok", &credential.token])
}

// ---------------------------------------------------------------------------
// Billing parsing
// ---------------------------------------------------------------------------

/// Grok's `numberOrNull` (unwraps `{ val }`).
fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Object(map) if map.contains_key("val") => number(map.get("val")),
        Value::Null => None,
        Value::String(s) if s.is_empty() => None,
        Value::String(s) => tm_core::limits::util::parse_js_number(s).or_else(|| (s.trim().is_empty()).then_some(0.0)),
        Value::Number(n) => n.as_f64(),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Array(_) => None,
        Value::Object(_) => None,
    }
}

fn normalize_iso_reset(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?.trim();
    parse_iso_ms(s).filter(|ms| *ms > 0).map(iso_from_ms)
}

fn minutes_between(start: Option<&Value>, end: Option<&Value>) -> Option<f64> {
    let s = normalize_iso_reset(start).and_then(|v| parse_iso_ms(&v))?;
    let e = normalize_iso_reset(end).and_then(|v| parse_iso_ms(&v))?;
    (e > s).then(|| ((e - s) as f64 / 60_000.0).round())
}

/// `billingWindowLabel(minutes)`.
pub fn billing_window_label(minutes: Option<f64>) -> &'static str {
    let Some(m) = minutes.filter(|m| *m > 0.0) else { return "Monthly" };
    let days = (m / 1440.0).round();
    if (4.0..=12.0).contains(&days) {
        "Weekly"
    } else if (20.0..=45.0).contains(&days) {
        "Monthly"
    } else {
        "Billing"
    }
}

fn build_window(
    label: &str,
    used: Option<f64>,
    limit: Option<f64>,
    resets_at: Option<String>,
    minutes: Option<f64>,
) -> Option<Value> {
    let (used, limit) = (used?, limit?);
    if limit <= 0.0 {
        return None;
    }
    Some(json!({
        "kind": "billing", "label": label, "usedPercent": (used / limit * 100.0).clamp(0.0, 100.0),
        "resetsAt": resets_at, "windowMinutes": minutes, "showMeter": true
    }))
}

fn obj(value: Option<&Value>) -> Option<&Value> {
    value.filter(|v| v.is_object())
}

fn first<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| value.get(*k).filter(|v| !v.is_null()))
}

/// `parseGrokBilling(body)`: one quota window from the RPC billing JSON.
pub fn parse_grok_billing(body: &Value) -> Result<Vec<Value>, ProbeError> {
    let Some(root) = obj(Some(body)) else {
        return Err(ProbeError::unavailable("Grok billing response missing config"));
    };
    let config = obj(root.get("config")).unwrap_or(root);
    if let Some(percent) = number(first(config, &["creditUsagePercent", "credit_usage_percent"])) {
        let period = obj(config.get("currentPeriod")).or_else(|| obj(config.get("current_period")));
        let start = period.and_then(|p| first(p, &["start", "billingPeriodStart"]));
        let end = period.and_then(|p| first(p, &["end", "billingPeriodEnd"]));
        let minutes = minutes_between(start, end);
        let ty = period
            .map(|p| {
                ["type", "period_type", "periodType"]
                    .iter()
                    .filter_map(|k| p.get(*k).and_then(Value::as_str))
                    .find(|s| !s.is_empty())
                    .unwrap_or("")
                    .to_uppercase()
            })
            .unwrap_or_default();
        let label = if ty.contains("WEEK") {
            "Weekly"
        } else if ty.contains("MONTH") {
            "Monthly"
        } else {
            billing_window_label(minutes)
        };
        if let Some(w) = build_window(label, Some(percent), Some(100.0), normalize_iso_reset(end), minutes) {
            return Ok(vec![w]);
        }
    }
    let usage = obj(config.get("usage"));
    let used = number(first(config, &["used", "totalUsed"]))
        .or_else(|| usage.and_then(|u| number(first(u, &["totalUsed"]))))
        .or_else(|| usage.and_then(|u| number(first(u, &["includedUsed"]))));
    let cycle = obj(config.get("billingCycle"));
    let start = config
        .get("billingPeriodStart")
        .filter(|v| !v.is_null())
        .or_else(|| cycle.and_then(|c| c.get("billingPeriodStart")));
    let end = config
        .get("billingPeriodEnd")
        .filter(|v| !v.is_null())
        .or_else(|| cycle.and_then(|c| c.get("billingPeriodEnd")));
    let minutes = minutes_between(start, end);
    build_window(
        billing_window_label(minutes),
        used,
        number(config.get("monthlyLimit")),
        normalize_iso_reset(end),
        minutes,
    )
    .map(|w| vec![w])
    .ok_or_else(|| ProbeError::unavailable("Grok billing response has no monthly quota"))
}

fn grpc_frames(bytes: &[u8]) -> (Vec<&[u8]>, Vec<&[u8]>, bool) {
    let (mut data, mut trailers) = (Vec::new(), Vec::new());
    let mut offset = 0;
    while offset < bytes.len() {
        if offset + 5 > bytes.len() {
            return (data, trailers, false);
        }
        let flags = bytes[offset];
        let len =
            u32::from_be_bytes([bytes[offset + 1], bytes[offset + 2], bytes[offset + 3], bytes[offset + 4]]) as usize;
        let start = offset + 5;
        let Some(end) = start.checked_add(len).filter(|e| *e <= bytes.len()) else { return (data, trailers, false) };
        if flags & 0x80 == 0 {
            data.push(&bytes[start..end]);
        } else {
            trailers.push(&bytes[start..end]);
        }
        offset = end;
    }
    (data, trailers, true)
}

/// `grpcWebTrailerFields(body)`.
pub fn grpc_trailer_fields(bytes: &[u8]) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for frame in grpc_frames(bytes).1 {
        for line in String::from_utf8_lossy(frame).split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            let Some(sep) = line.find(':').filter(|i| *i > 0) else { continue };
            let key = line[..sep].trim().to_lowercase();
            let value = line[sep + 1..].trim().to_string();
            out.retain(|(k, _)| *k != key);
            out.push((key, value));
        }
    }
    out
}

/// `validateGrokGrpcStatus(fields)`.
pub fn validate_grpc_status(field: &dyn Fn(&str) -> String) -> Result<(), ProbeError> {
    let raw = field("grpc-status");
    if raw.is_empty() || raw == "0" {
        return Ok(());
    }
    let status = tm_core::limits::util::parse_js_number(&raw);
    let message = field("grpc-message");
    let message = decode_uri_component(&message).unwrap_or(message);
    let lower = message.to_lowercase();
    let auth = status == Some(16.0)
        || (status == Some(7.0)
            && (lower.contains("bad-credentials")
                || lower.contains("unauthenticated")
                || (lower.contains("oauth2") && lower.contains("could not be validated"))
                || (lower.contains("access token")
                    && (lower.contains("invalid")
                        || lower.contains("expired")
                        || lower.contains("could not be validated")))));
    Err(if auth {
        ProbeError::unauthorized("Grok web billing rejected credentials")
    } else {
        ProbeError::unavailable(format!("Grok web billing RPC failed (status {raw})"))
    })
}

#[derive(Default)]
struct ProtoScan {
    fixed32: Vec<(Vec<u64>, f64, usize)>,
    varints: Vec<(Vec<u64>, f64, usize)>,
    order: usize,
}

fn read_varint(bytes: &[u8], start: usize) -> Option<(u64, usize)> {
    let (mut value, mut shift, mut offset) = (0u64, 0u32, start);
    while offset < bytes.len() && shift <= 63 {
        let byte = bytes[offset];
        value |= ((byte & 0x7f) as u64).checked_shl(shift).unwrap_or(0);
        offset += 1;
        if byte & 0x80 == 0 {
            return Some((value, offset));
        }
        shift += 7;
    }
    None
}

fn scan_proto(bytes: &[u8], depth: usize, path: &[u64], out: &mut ProtoScan) {
    if bytes.is_empty() || depth > 8 {
        return;
    }
    let mut offset = 0;
    while offset < bytes.len() {
        let Some((key, next)) = read_varint(bytes, offset) else { return };
        offset = next;
        let field = key / 8;
        if field == 0 {
            return;
        }
        let mut next_path = path.to_vec();
        next_path.push(field);
        match key % 8 {
            0 => {
                let Some((v, n)) = read_varint(bytes, offset) else { return };
                out.varints.push((next_path, v as f64, out.order));
                out.order += 1;
                offset = n;
            }
            1 => {
                if offset + 8 > bytes.len() {
                    return;
                }
                offset += 8;
            }
            2 => {
                let Some((len, n)) = read_varint(bytes, offset) else { return };
                offset = n;
                let Some(end) = offset.checked_add(len as usize).filter(|e| *e <= bytes.len()) else { return };
                if len > 0 {
                    scan_proto(&bytes[offset..end], depth + 1, &next_path, out);
                }
                offset = end;
            }
            5 => {
                if offset + 4 > bytes.len() {
                    return;
                }
                let v =
                    f32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]]) as f64;
                out.fixed32.push((next_path, v, out.order));
                out.order += 1;
                offset += 4;
            }
            _ => return,
        }
    }
}

fn path_key(path: &[u64]) -> String {
    path.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
}

/// `parseGrokGrpcWebBilling(data, nowMs)`.
pub fn parse_grok_grpc_web_billing(bytes: &[u8], now: i64) -> Result<Vec<Value>, ProbeError> {
    let (frames, _, complete) = grpc_frames(bytes);
    let mut payloads: Vec<&[u8]> = if complete { frames } else { Vec::new() };
    let looks_like_proto = bytes.first().is_some_and(|b| (b >> 3) > 0 && matches!(b & 7, 0 | 1 | 2 | 5));
    if payloads.is_empty() && looks_like_proto {
        payloads = vec![bytes];
    }
    if payloads.is_empty() {
        return Err(ProbeError::unavailable("Grok web billing returned no protobuf payload"));
    }
    let mut scan = ProtoScan::default();
    for p in payloads {
        scan_proto(p, 0, &[], &mut scan);
    }
    let mut percents: Vec<&(Vec<u64>, f64, usize)> = scan
        .fixed32
        .iter()
        .filter(|f| f.0.last() == Some(&1) && f.1.is_finite() && (0.0..=100.0).contains(&f.1))
        .collect();
    percents.sort_by(|a, b| a.0.len().cmp(&b.0.len()).then(a.2.cmp(&b.2)));
    let stamps: Vec<(String, i64)> = scan
        .varints
        .iter()
        .filter(|f| (1_700_000_000.0..=2_100_000_000.0).contains(&f.1))
        .map(|f| (path_key(&f.0), f.1 as i64 * 1000))
        .collect();
    let mut future: Vec<&(String, i64)> = stamps.iter().filter(|s| s.1 > now).collect();
    let preferred_start = stamps.iter().filter(|s| s.0 == "1.4.1").map(|s| s.1).max();
    future.sort_by_key(|s| s.1);
    let preferred_reset =
        future.iter().filter(|s| s.0 == "1.5.1").map(|s| s.1).min().or_else(|| future.first().map(|s| s.1));
    let has_period = scan.varints.iter().any(|f| {
        let key = path_key(&f.0);
        key.starts_with("1.6") || (key == "1.8.1" && (f.1 == 1.0 || f.1 == 2.0))
    });
    let no_usage_yet = percents.is_empty() && scan.fixed32.is_empty() && preferred_reset.is_some() && has_period;
    let percent = match percents.first() {
        Some(f) => f.1,
        None if no_usage_yet => 0.0,
        None => return Err(ProbeError::unavailable("Could not parse Grok web billing usage")),
    };
    let resets_at = preferred_reset.map(iso_from_ms);
    let until = preferred_reset.map(|r| ((r - now) as f64 / 60_000.0).round());
    let minutes = match (preferred_start, preferred_reset) {
        (Some(s), Some(r)) if r > s => Some(((r - s) as f64 / 60_000.0).round()),
        _ => None,
    };
    let label = billing_window_label(minutes.or(until));
    Ok(build_window(label, Some(percent), Some(100.0), resets_at, minutes).into_iter().collect())
}

// ---------------------------------------------------------------------------
// CLI lanes
// ---------------------------------------------------------------------------

fn grok_command_setting(env: &Env, options: &ProbeOptions) -> String {
    let setting = setting_raw(&options.settings, "grokCommand");
    clean_secret(if setting.is_empty() { env_value(env, "GROK_CLI_PATH").unwrap_or("") } else { &setting })
}

/// `grokRpcCommand`.
pub fn grok_rpc_command(env: &Env, options: &ProbeOptions) -> String {
    let explicit = grok_command_setting(env, options);
    if explicit.is_empty() { "grok".into() } else { explicit }
}

/// `withGrokPathHints`: append Grok's install directories to `PATH`.
pub fn with_grok_path_hints(env: &Env, options: &ProbeOptions) -> Env {
    if !grok_command_setting(env, options).is_empty() {
        return env.clone();
    }
    let win = cfg!(windows);
    let delimiter = if win { ";" } else { ":" };
    let mut keys: Vec<String> = env
        .keys()
        .filter(|k| if win { k.eq_ignore_ascii_case("path") } else { k.as_str() == "PATH" })
        .cloned()
        .collect();
    keys.sort();
    let path_key = keys.first().cloned().unwrap_or_else(|| "PATH".into());
    let current = env
        .get(&path_key)
        .cloned()
        .or_else(|| if win { std::env::var("PATH").ok() } else { Some("/usr/bin:/bin".into()) });
    let home = env_value(env, if win { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
        .or_else(crate::credentials::sources::home_dir);
    let mut hints = Vec::new();
    if let Some(h) = home {
        hints.push(h.join(".grok").join("bin").to_string_lossy().into_owned());
        hints.push(h.join(".local").join("bin").to_string_lossy().into_owned());
    }
    if !win {
        hints.extend(["/opt/homebrew/bin".to_string(), "/usr/local/bin".to_string()]);
    }
    let mut out = env.clone();
    for k in &keys {
        out.remove(k);
    }
    let parts: Vec<String> = current.into_iter().chain(unique_strings(hints)).collect();
    out.insert(path_key, parts.join(delimiter));
    out
}

/// `classifyGrokRpcError`.
fn classify_rpc_error(error: &ProbeError) -> String {
    if error.code == "ENOENT" {
        return "notConfigured".into();
    }
    if !error.status.is_empty() && error.status != "unavailable" {
        return error.status.clone();
    }
    let m = error.message.to_lowercase();
    if m.contains("authentication required") || m.contains("grok login") || m.contains("not authenticated") {
        return "unauthorized".into();
    }
    "unavailable".into()
}

fn rpc_error(message: &str) -> ProbeError {
    let mut e = ProbeError::unavailable(message);
    e.status = classify_rpc_error(&e);
    e
}

/// `fetchGrokRpcBilling`: initialize, then `x.ai/billing`, over the CLI's
/// stdio JSON-RPC.
pub fn fetch_grok_rpc_billing(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    timeout_ms: u64,
) -> Result<Value, ProbeError> {
    ctx.cancel.check()?;
    let command = grok_rpc_command(&ctx.env, options);
    let routed = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    let child_env = with_grok_path_hints(&routed, options);
    let args: Vec<String> = match options.settings.get("grokRpcArgs").and_then(Value::as_array) {
        Some(a) if !a.is_empty() => {
            a.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string())).collect()
        }
        _ => vec!["agent".into(), "stdio".into()],
    };
    let mut child = StdioChild::spawn(&command, &args, &child_env)?;
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    let init = json!({ "jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
        "protocolVersion": "1",
        "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false } } });
    child.write_line(&init.to_string())?;
    let mut initialized = false;
    loop {
        let line = match child.next_line(deadline, &ctx.cancel)? {
            None => return Err(ProbeError::unavailable("Grok RPC timed out")),
            Some(ChildLine::Exited(code)) => {
                let code = code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into());
                return Err(ProbeError::unavailable(format!("Grok RPC exited before billing response ({code})")));
            }
            Some(ChildLine::Line(line)) => line,
        };
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(line) else { continue };
        let id = message.get("id").and_then(Value::as_f64);
        if id != Some(1.0) && id != Some(2.0) {
            continue;
        }
        if let Some(error) = message.get("error").filter(|e| e.is_object()) {
            let text = error.get("message").and_then(Value::as_str).unwrap_or("Grok RPC request failed");
            return Err(rpc_error(text));
        }
        if id == Some(1.0) && !initialized {
            initialized = true;
            child.write_line(
                &json!({ "jsonrpc": "2.0", "id": 2, "method": "x.ai/billing", "params": {} }).to_string(),
            )?;
            continue;
        }
        if id == Some(2.0) {
            return match message.get("result").filter(|r| r.is_object()) {
                Some(result) => Ok(result.clone()),
                None => Err(ProbeError::unavailable("Grok RPC billing response missing result")),
            };
        }
    }
}

fn run_quota_command(
    command: &str,
    args: &[&str],
    env: &Env,
    timeout_ms: u64,
    ctx: &ProbeContext,
) -> Result<String, ProbeError> {
    let out = run_process(
        &ProcessSpec {
            command,
            args: args.iter().map(|s| s.to_string()).collect(),
            env: env.clone(),
            cwd: None,
            timeout: Duration::from_millis(timeout_ms),
            max_output: 64 * 1024,
        },
        &ctx.cancel,
    )?;
    if !out.success() {
        return Err(ProbeError::unavailable("Grok CLI exited unsuccessfully"));
    }
    Ok(out.stdout)
}

struct CliReading {
    windows: Vec<Value>,
    plan_label: String,
    credential: GrokCredential,
}

/// `readGrokCliQuota`: `grok usage --json` on a unified 2.x CLI, bound to
/// the `cursor::session` login around the command.
fn read_grok_cli_quota(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    credential: &GrokCredential,
) -> Result<Option<CliReading>, ProbeError> {
    if GROK_UNIFIED_AUTH_OVERRIDES.iter().any(|n| !clean_secret(env_value(&ctx.env, n).unwrap_or("")).is_empty()) {
        return Ok(None);
    }
    let Some(home) = credential.path.as_ref().and_then(|p| p.parent()).map(Path::to_path_buf) else { return Ok(None) };
    let unified = || read_auth_json(&home, Some(GROK_UNIFIED_SCOPE));
    if unified().is_none() {
        return Ok(None);
    }
    let mut env = (*ctx.env).clone();
    env.insert("GROK_HOME".into(), home.to_string_lossy().into_owned());
    let command = grok_rpc_command(&env, options);
    let routed = crate::cli_env::resolve_limits_cli_env(&env, &ctx.cancel)?;
    let child_env = with_grok_path_hints(&routed, options);
    let version = run_quota_command(&command, &["--version"], &child_env, 2000, ctx)?;
    let version = version.trim();
    let major = version.strip_prefix("grok ").and_then(|rest| {
        let token = rest.split(char::is_whitespace).next()?;
        let parts: Vec<&str> = token.split('.').collect();
        (parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())))
            .then(|| parts[0].parse::<u64>().ok())
            .flatten()
    });
    if major.is_none_or(|m| m < 2) {
        return Ok(None);
    }
    let Some(before) = unified() else { return Ok(None) };
    let stdout = run_quota_command(&command, &["usage", "--json"], &child_env, GROK_BILLING_TIMEOUT_MS, ctx)?;
    let Some(after) = unified() else { return Ok(None) };
    if grok_account_key(&after) != grok_account_key(&before) {
        return Ok(None);
    }
    let data: Value = serde_json::from_str(&stdout).map_err(|_| ProbeError::parse("Grok usage output is not JSON"))?;
    let period = data.get("period").and_then(Value::as_str);
    let label = match period {
        Some("weekly") => "Weekly",
        Some("monthly") => "Monthly",
        _ => return Ok(None),
    };
    let used = data.get("usedPercent").and_then(Value::as_f64).filter(|p| (0.0..=100.0).contains(p));
    if data.get("status").and_then(Value::as_str) != Some("ok") || used.is_none() {
        return Ok(None);
    }
    let raw_reset = data.get("resetsAt").filter(|v| !v.is_null());
    let reset = normalize_iso_reset(raw_reset);
    if raw_reset.is_some() && reset.is_none() {
        return Ok(None);
    }
    let minutes = (period == Some("weekly")).then_some(10080.0);
    Ok(Some(CliReading {
        windows: build_window(label, used, Some(100.0), reset, minutes).into_iter().collect(),
        plan_label: data.get("plan").and_then(Value::as_str).unwrap_or("").to_string(),
        credential: after,
    }))
}

fn fetch_grok_cli_billing(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    credential: &GrokCredential,
) -> Result<CliReading, ProbeError> {
    let result = fetch_grok_rpc_billing(options, ctx, GROK_RPC_TIMEOUT_MS).and_then(|body| parse_grok_billing(&body));
    match result {
        Ok(windows) => Ok(CliReading { windows, plan_label: String::new(), credential: credential.clone() }),
        Err(error) => {
            if error.is_abort() || credential.path.is_none() || error.code == "ENOENT" {
                return Err(error);
            }
            let reading = read_grok_cli_quota(options, ctx, credential).ok().flatten();
            ctx.cancel.check()?;
            reading.ok_or(error)
        }
    }
}

// ---------------------------------------------------------------------------
// Web lane
// ---------------------------------------------------------------------------

/// `isRetryableNetworkError`: a transport failure other than a refused
/// connection (Node reports every transport failure as `fetch failed`).
fn is_retryable(error: &ProbeError) -> bool {
    error.status != "unauthorized"
        && error.http_status.is_none()
        && error.code != "ECONNREFUSED"
        && error.code != REQUEST_TIMEOUT
        && !error.is_abort()
        && error.message == "request failed"
}

fn fetch_web_once(ctx: &ProbeContext, credential: &GrokCredential) -> Result<Vec<Value>, ProbeError> {
    let request = Request::post(GROK_WEB_BILLING_GRPC_URL)
        .header("Authorization", format!("Bearer {}", credential.token))
        .header("X-XAI-Token-Auth", "xai-grok-cli")
        .header("Accept", "*/*")
        .header("Content-Type", "application/grpc-web+proto")
        .header("User-Agent", "Grok Build")
        .header("Origin", "https://grok.com")
        .header("Referer", "https://grok.com/?_s=usage")
        .header("x-grpc-web", "1")
        .header("x-user-agent", "connect-es/2.1.1")
        .body(vec![0u8; 5])
        .timeout_ms(GROK_BILLING_TIMEOUT_MS);
    let response: Response = ctx.http.send(request)?;
    if response.status == 401 || response.status == 403 {
        return Err(ProbeError::unauthorized("Grok web billing rejected credentials").with_http_status(response.status));
    }
    if !response.ok() {
        return Err(ProbeError::unavailable(format!("Grok web billing request failed (HTTP {})", response.status))
            .with_http_status(response.status));
    }
    validate_grpc_status(&|name| response.header(name).unwrap_or("").to_string())?;
    let trailers = grpc_trailer_fields(&response.body);
    validate_grpc_status(&|name| trailers.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone()).unwrap_or_default())?;
    parse_grok_grpc_web_billing(&response.body, now_ms())
}

/// `fetchGrokWebGrpcBilling`: one silent retry after a transient reset.
pub fn fetch_grok_web_billing(ctx: &ProbeContext, credential: &GrokCredential) -> Result<Vec<Value>, ProbeError> {
    match fetch_web_once(ctx, credential) {
        Err(error) if is_retryable(&error) => fetch_web_once(ctx, credential),
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn row(source: &str, detail: &str, status: &str, updated_at: &str) -> Value {
    let mut r =
        json!({ "provider": "grok", "source": source, "status": status, "updatedAt": updated_at, "windows": [] });
    if !detail.is_empty() {
        r["sourceDetail"] = json!(detail);
    }
    r
}

/// `fetchGrokLimits(options, deps)`.
pub fn fetch_grok_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let updated_at = iso_from_ms(now_ms());
    let credential = resolve_grok_credential(&ctx.env, options);
    let try_rpc = clean_secret(env_value(&ctx.env, "GROK_AUTH").unwrap_or("")).is_empty()
        && credential.as_ref().is_some_and(|c| !c.wsl && c.source.starts_with("auth.json"));
    if try_rpc && let Some(cred) = &credential {
        match fetch_grok_cli_billing(options, ctx, cred) {
            Ok(reading) => {
                ctx.cancel.check()?;
                return Ok(json!({
                    "provider": "grok", "accountKey": grok_account_key(&reading.credential), "accountLabel": "SuperGrok",
                    "accountEmail": reading.credential.email, "source": "rpc", "sourceDetail": "cli", "status": "ok",
                    "updatedAt": updated_at, "windows": reading.windows, "planLabel": reading.plan_label
                }));
            }
            Err(error) => {
                if error.is_abort() {
                    return Err(error);
                }
                ctx.cancel.check()?;
                if classify_rpc_error(&error) == "unauthorized" {
                    return Ok(row("rpc", "cli", "unauthorized", &updated_at));
                }
                ctx.note_failure(&error, "rpc", "cli");
            }
        }
    }
    let Some(credential) = credential else { return Ok(row("web", "", "notConfigured", &updated_at)) };
    ctx.cancel.check()?;
    match fetch_grok_web_billing(ctx, &credential) {
        Ok(windows) => {
            ctx.cancel.check()?;
            Ok(json!({
                "provider": "grok", "accountKey": grok_account_key(&credential), "accountLabel": "SuperGrok",
                "accountEmail": credential.email, "source": "web", "sourceDetail": "credits-config", "status": "ok",
                "updatedAt": updated_at, "windows": windows
            }))
        }
        Err(error) => {
            if error.is_abort() {
                return Err(error);
            }
            ctx.cancel.check()?;
            Ok(row("web", "credits-config", error.provider_status().as_str(), &updated_at))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-grok-{name}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn varint(mut v: u64) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let b = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(b);
                return out;
            }
            out.push(b | 0x80);
        }
    }

    fn field_bytes(field: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = varint(field << 3 | 2);
        out.extend(varint(payload.len() as u64));
        out.extend(payload);
        out
    }

    fn fixed32(field: u64, v: f32) -> Vec<u8> {
        let mut out = varint(field << 3 | 5);
        out.extend(v.to_le_bytes());
        out
    }

    fn frame(flags: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![flags];
        out.extend((payload.len() as u32).to_be_bytes());
        out.extend(payload);
        out
    }

    #[test]
    fn parses_rpc_billing_shapes() {
        let w = parse_grok_billing(&json!({ "config": { "monthlyLimit": 100, "used": 67,
            "billingPeriodEnd": "2026-07-01T00:00:00Z", "billingPeriodStart": "2026-06-01T00:00:00Z" } }))
        .unwrap();
        assert_eq!((w[0]["label"].as_str(), w[0]["usedPercent"].as_f64()), (Some("Monthly"), Some(67.0)));
        assert_eq!(w[0]["resetsAt"], "2026-07-01T00:00:00.000Z");
        let w = parse_grok_billing(&json!({ "billingCycle": { "billingPeriodStart": "2026-06-01T00:00:00Z", "billingPeriodEnd": "2026-07-01T00:00:00Z" },
            "monthlyLimit": { "val": 10000 }, "usage": { "includedUsed": { "val": 6400 }, "totalUsed": { "val": 6700 } } }))
        .unwrap();
        assert_eq!((w[0]["usedPercent"].as_f64(), w[0]["windowMinutes"].as_f64()), (Some(67.0), Some(43200.0)));
        let w =
            parse_grok_billing(&json!({ "creditUsagePercent": 12, "currentPeriod": { "type": "PERIOD_TYPE_WEEKLY" } }))
                .unwrap();
        assert_eq!(w[0]["label"], "Weekly");
        assert!(parse_grok_billing(&json!({ "config": { "used": 1 } })).is_err());
    }

    #[test]
    fn parses_grpc_web_frames() {
        let mut payload = fixed32(1, 42.5);
        payload.extend(varint(2 << 3));
        payload.extend(varint(1_800_000_000));
        let w = parse_grok_grpc_web_billing(&frame(0, &payload), 1_799_000_000_000).unwrap();
        assert_eq!(
            (w[0]["usedPercent"].as_f64(), w[0]["resetsAt"].as_str()),
            (Some(42.5), Some("2027-01-15T08:00:00.000Z"))
        );
        let start = parse_iso_ms("2026-06-01T00:00:00Z").unwrap() as u64 / 1000;
        let end = parse_iso_ms("2026-07-01T00:00:00Z").unwrap() as u64 / 1000;
        let ts = |s: u64| {
            let mut v = varint(1 << 3);
            v.extend(varint(s));
            v
        };
        let mut billing = fixed32(1, 15.0);
        billing.extend(field_bytes(4, &ts(start)));
        billing.extend(field_bytes(5, &ts(end)));
        let body = frame(0, &field_bytes(1, &billing));
        let w = parse_grok_grpc_web_billing(&body, parse_iso_ms("2026-06-28T00:00:00Z").unwrap()).unwrap();
        assert_eq!((w[0]["label"].as_str(), w[0]["windowMinutes"].as_f64()), (Some("Monthly"), Some(43200.0)));
        let trailers = frame(0x80, b"grpc-status: 16\r\ngrpc-message: bad\r\n");
        let fields = grpc_trailer_fields(&trailers);
        let err =
            validate_grpc_status(&|n| fields.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default())
                .unwrap_err();
        assert_eq!(err.status, "unauthorized");
        let fields = grpc_trailer_fields(&frame(0x80, b"grpc-status: 13\r\ngrpc-message: boom%20x"));
        let err =
            validate_grpc_status(&|n| fields.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap_or_default())
                .unwrap_err();
        assert_eq!(err.status, "unavailable");
    }

    #[test]
    fn auth_json_scope_preference_and_account_key() {
        let home = scratch("auth");
        std::fs::write(
            home.join("auth.json"),
            json!({
            "other": { "key": "o" }, "https://accounts.x.ai/sign-in": { "key": "legacy" },
            "https://auth.x.ai::abc": { "key": " oidc ", "email": "a@b.c" } })
            .to_string(),
        )
        .unwrap();
        let c = read_auth_json(&home, None).unwrap();
        assert_eq!((c.token.as_str(), c.source.as_str(), c.email.as_str()), ("oidc", "auth.json-oidc", "a@b.c"));
        assert!(read_auth_json(&home, Some(GROK_UNIFIED_SCOPE)).is_none());
        let enc = |v: Value| super::super::group_d_util::base64url_encode(v.to_string().as_bytes());
        let jwt = format!(
            "{}.{}.sig",
            enc(json!({ "alg": "RS256" })),
            enc(json!({ "iss": "https://auth.x.ai", "sub": "u1" }))
        );
        let key =
            grok_account_key(&GrokCredential { token: jwt, source: "auth.json-oidc".into(), ..Default::default() });
        assert_eq!(key, hash_key(&["grok", "oidc", "https://auth.x.ai", "u1"]));
        assert_eq!(
            grok_account_key(&GrokCredential { token: "t".into(), ..Default::default() }),
            hash_key(&["grok", "t"])
        );
        let env: Env = [("GROK_BEARER_TOKEN".to_string(), "\"env-token\"".to_string())].into();
        assert_eq!(resolve_grok_credential(&env, &ProbeOptions::default()).unwrap().source, "env");
    }

    #[test]
    fn configured_grok_home_wins_over_the_default() {
        let dir = scratch("home-option");
        std::fs::write(dir.join("auth.json"), json!({ "https://auth.x.ai::x": { "key": "from-option" } }).to_string())
            .unwrap();
        let mut options = ProbeOptions::default();
        options.settings.insert("grokHome".into(), json!(dir.to_string_lossy()));
        let credential = resolve_grok_credential(&Env::new(), &options).unwrap();
        assert_eq!((credential.token.as_str(), credential.wsl), ("from-option", false));
    }

    #[test]
    fn path_hints_append_install_dirs() {
        let env: Env = [("PATH".to_string(), "/bin".to_string()), ("HOME".to_string(), "/h".to_string())].into();
        let out = with_grok_path_hints(&env, &ProbeOptions::default());
        assert_eq!(out["PATH"], "/bin:/h/.grok/bin:/h/.local/bin:/opt/homebrew/bin:/usr/local/bin");
    }

    #[test]
    fn web_fallback_and_status_rows() {
        let fx = FixtureTransport::new();
        let mut payload = fixed32(1, 42.5);
        payload.extend(varint(2 << 3));
        payload.extend(varint(2_000_000_000));
        fx.respond(GROK_WEB_BILLING_GRPC_URL, Ok(Response::new(200, vec![], frame(0, &payload))));
        let env: Env = [("GROK_BEARER_TOKEN".to_string(), "tok".to_string())].into();
        let ctx = ProbeContext::for_test(env, fx.clone());
        let row = fetch_grok_limits(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("ok"), Some("web")));
        assert_eq!(row["accountLabel"], "SuperGrok");
        let req = fx.requests.lock().unwrap()[0].clone();
        assert_eq!(req.body.as_deref(), Some(&[0u8; 5][..]));
        assert!(req.headers.iter().any(|(k, v)| k == "X-XAI-Token-Auth" && v == "xai-grok-cli"));
        let fx = FixtureTransport::new();
        fx.respond(GROK_WEB_BILLING_GRPC_URL, Ok(Response::new(403, vec![], Vec::new())));
        let ctx = ProbeContext::for_test([("GROK_BEARER_TOKEN".to_string(), "tok".to_string())].into(), fx);
        assert_eq!(fetch_grok_limits(&ProbeOptions::default(), &ctx).unwrap()["status"], "unauthorized");
        let home = scratch("none");
        let ctx = ProbeContext::for_test(
            [("HOME".to_string(), home.to_string_lossy().into_owned())].into(),
            FixtureTransport::new(),
        );
        assert_eq!(fetch_grok_limits(&ProbeOptions::default(), &ctx).unwrap()["status"], "notConfigured");
    }

    #[cfg(unix)]
    #[test]
    fn rpc_lane_speaks_json_rpc_over_stdio() {
        let dir = scratch("rpc");
        let script = dir.join("grok");
        std::fs::write(&script, "#!/bin/sh\nread a\necho 'noise'\necho '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}'\nread b\necho '{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"creditUsagePercent\":33,\"currentPeriod\":{\"type\":\"MONTHLY\"}}}'\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::write(dir.join("auth.json"), json!({ "https://auth.x.ai::x": { "key": "k" } }).to_string()).unwrap();
        let env: Env = [
            ("GROK_HOME".to_string(), dir.to_string_lossy().into_owned()),
            ("GROK_CLI_PATH".to_string(), script.to_string_lossy().into_owned()),
            ("PATH".to_string(), "/usr/bin:/bin".to_string()),
        ]
        .into();
        let ctx = ProbeContext::for_test(env, FixtureTransport::new());
        let row = fetch_grok_limits(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(
            (row["status"].as_str(), row["source"].as_str(), row["sourceDetail"].as_str()),
            (Some("ok"), Some("rpc"), Some("cli"))
        );
        assert_eq!(row["windows"][0]["usedPercent"], 33.0);
    }
}
