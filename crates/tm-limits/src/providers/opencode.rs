//! OpenCode limits (upstream `src/shared/providers/opencode/{account,limits,goApi,profiles,identity}.js`).
//!
//! Ported: the Go quota API (`/zen/go/v1/usage`) with every credential
//! source upstream reads, all read-only — `TOKEN_MONITOR_OPENCODE_API_KEY`,
//! `OPENCODE_AUTH_CONTENT`, OpenCode's `opencode.db` credential table
//! (`opencode-go` API key, else the `opencode` Console OAuth login with its
//! org header and member identity) and the legacy `auth.json`; the
//! `opencodeProfiles` accounts (stored API keys and pinned references to the
//! auto-detected key), the unclaimed auto-detected account, single- and
//! multi-account row shapes, scoped refreshes and the OAuth retirement pass.
//!
//! Web lanes (`web.js`, `console.js`): a pasted opencode.ai cookie
//! (`opencodeCookie`, profile cookies, `TOKEN_MONITOR_OPENCODE_COOKIE`)
//! reads the Go page / Zen balance — the Console API for a
//! `__Host-console_session` cookie, else the TanStack server functions —
//! with the workspace identity merge. The device-local Go spend estimate
//! (`goLimits.js`) reads OpenCode's message ledger read-only, opt-in via
//! `opencodeLocalLimitsEnabled`.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms, sha256_hex};

use super::group_b_util::{clean_secret, clean_secret_str, iso_ms, read_text_file, url_parts};
use super::helpers;
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const GO_AUTH_PROVIDER_ID: &str = "opencode-go";
const CONSOLE_AUTH_PROVIDER_ID: &str = "opencode";
const GO_CREDENTIAL_SQL: &str = "SELECT id, value FROM credential WHERE integration_id = ? AND (active = 1 OR active IS NULL) ORDER BY active DESC, time_created DESC, id DESC LIMIT 1";
/// `OPENCODE_AMBIENT_ACCOUNT_NAME`.
pub const AMBIENT_ACCOUNT_NAME: &str = "Auto-detected";
const COMPONENT_PROVENANCE_DETAIL: &str = "managed";
const REMOTE_FAIL_STATUSES: [&str; 3] = ["unauthorized", "sourceRateLimited", "unavailable"];
const AUTH_FILE_MAX_BYTES: u64 = 1024 * 1024;

/// The OpenCode provider.
#[derive(Default)]
pub struct OpencodeLimits;

impl OpencodeLimits {
    pub fn new() -> Self {
        OpencodeLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "opencode",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Alternative,
                    products: &["go"],
                },
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::OAuth,
                    relation: SourceRelation::Alternative,
                    products: &["go"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["go", "zen"],
                },
                AccountSource {
                    id: "local",
                    kind: SourceKind::File,
                    relation: SourceRelation::Alternative,
                    products: &["go"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("opencodeCookie").env_fallback(&["TOKEN_MONITOR_OPENCODE_COOKIE"]),
            AccountField { kind: FieldKind::Profiles, ..AccountField::credential("opencodeProfiles") },
        ];
        decl
    })
}

impl LimitsProvider for OpencodeLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let credentials = read_go_credentials(&ctx.env);
        fetch_opencode_limits(options, ctx, credentials, now_ms())
    }
}

// ---------------------------------------------------------------------------
// Credentials (`goApi.js`)
// ---------------------------------------------------------------------------

/// `resolveDataDir(env)`.
pub fn resolve_data_dir(env: &Env) -> PathBuf {
    if let Some(x) = env.get("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Path::new(x).join("opencode");
    }
    let home = env
        .get("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| env.get("USERPROFILE").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
        .or_else(crate::credentials::sources::home_dir)
        .unwrap_or_default();
    home.join(".local").join("share").join("opencode")
}

/// A Console OAuth login (`goOAuthCredential`).
#[derive(Debug, Clone, PartialEq)]
pub struct GoOAuth {
    pub access: String,
    pub expires: Option<f64>,
    pub org_id: String,
    pub identity: String,
}

/// `readGoCredentials` output.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoCredentials {
    pub api_key: String,
    pub oauth: Option<GoOAuth>,
}

/// `extractGoApiKey(source)`; `validated` for the file (schema-checked).
fn extract_go_api_key(document: &Value, validated: bool) -> String {
    let Some(entry) = document.get(GO_AUTH_PROVIDER_ID).filter(|e| e.is_object()) else { return String::new() };
    if validated {
        return if entry.get("type") == Some(&json!("api")) && entry.get("key").is_some_and(Value::is_string) {
            clean_secret(entry.get("key"))
        } else {
            String::new()
        };
    }
    let ty = entry.get("type").and_then(Value::as_str).unwrap_or("").to_lowercase();
    if !ty.is_empty() && ty != "api" {
        return String::new();
    }
    clean_secret(entry.get("key"))
}

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

fn go_oauth_credential(id: &Value, value: &Value) -> Option<GoOAuth> {
    if value.get("type") != Some(&json!("oauth")) {
        return None;
    }
    static ACCESS: OnceLock<Regex> = OnceLock::new();
    static ORG: OnceLock<Regex> = OnceLock::new();
    let access = value.get("access").and_then(Value::as_str)?;
    if !re(r"^[a-zA-Z0-9._~+/-]+=*$", &ACCESS).is_match(access) {
        return None;
    }
    let metadata = value.get("metadata").cloned().unwrap_or(json!({}));
    let org_id = metadata.get("orgID").and_then(Value::as_str)?;
    if !re(r"^[a-zA-Z0-9_-]+$", &ORG).is_match(org_id) {
        return None;
    }
    if let Some(server) = metadata.get("server") {
        let ok = server
            .as_str()
            .and_then(url_parts)
            .is_some_and(|(scheme, host, _)| scheme == "https" && host == "opencode.ai");
        if !ok {
            return None;
        }
    }
    let member = match metadata.get("accountID").and_then(Value::as_str).filter(|a| !a.is_empty()) {
        Some(a) => json!([org_id, "account", a]),
        None => json!([org_id, "credential", id]),
    };
    Some(GoOAuth {
        access: access.to_string(),
        expires: value.get("expires").and_then(Value::as_f64),
        org_id: org_id.to_string(),
        identity: format!("go-oauth:{member}"),
    })
}

/// `readGoCredentialsFromDb`: `None` permits the legacy file lookup.
fn read_go_credentials_from_db(env: &Env) -> Option<GoCredentials> {
    let override_db = env.get("OPENCODE_DB").map(|v| v.trim()).unwrap_or("");
    if override_db == ":memory:" {
        return Some(GoCredentials::default());
    }
    let data_dir = resolve_data_dir(env);
    let release = data_dir.join("opencode.db");
    let path = if !override_db.is_empty() {
        data_dir.join(override_db)
    } else if std::fs::symlink_metadata(&release).is_ok() {
        release
    } else {
        data_dir.join("opencode-local.db")
    };
    if !path.is_file() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        &path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let has_table = conn
        .query_row("SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'credential'", [], |_| Ok(()))
        .is_ok();
    if !has_table {
        return None;
    }
    let select = |integration: &str| -> Option<(Value, Value)> {
        let (id, value): (rusqlite::types::Value, Option<String>) =
            conn.query_row(GO_CREDENTIAL_SQL, [integration], |row| Ok((row.get(0)?, row.get(1)?))).ok()?;
        let id = match id {
            rusqlite::types::Value::Integer(i) => json!(i),
            rusqlite::types::Value::Text(t) => json!(t),
            rusqlite::types::Value::Real(f) => json!(f),
            _ => Value::Null,
        };
        Some((id, serde_json::from_str(&value?).ok()?))
    };
    if let Some((_, credential)) = select(GO_AUTH_PROVIDER_ID) {
        let ty = credential.get("type").and_then(Value::as_str).unwrap_or("");
        let key = if ty == "key" || ty == "api" { clean_secret(credential.get("key")) } else { String::new() };
        if !key.is_empty() {
            return Some(GoCredentials { api_key: key, oauth: None });
        }
    }
    let oauth = select(CONSOLE_AUTH_PROVIDER_ID).and_then(|(id, v)| go_oauth_credential(&id, &v));
    Some(GoCredentials { api_key: String::new(), oauth })
}

/// `readGoCredentials(env)`.
pub fn read_go_credentials(env: &Env) -> GoCredentials {
    let explicit = clean_secret_str(env.get("TOKEN_MONITOR_OPENCODE_API_KEY").map(String::as_str).unwrap_or(""));
    if !explicit.is_empty() {
        return GoCredentials { api_key: explicit, oauth: None };
    }
    let inline = env.get("OPENCODE_AUTH_CONTENT").map(|v| v.trim()).unwrap_or("");
    if !inline.is_empty()
        && let Ok(document) = serde_json::from_str::<Value>(inline)
    {
        return GoCredentials { api_key: extract_go_api_key(&document, false), oauth: None };
    }
    if let Some(db) = read_go_credentials_from_db(env) {
        return db;
    }
    let file = read_text_file(&resolve_data_dir(env).join("auth.json"), "OpenCode auth file", AUTH_FILE_MAX_BYTES)
        .ok()
        .flatten()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok());
    GoCredentials { api_key: file.map(|d| extract_go_api_key(&d, true)).unwrap_or_default(), oauth: None }
}

/// `goApiIdentity(apiKey)`.
pub fn go_api_identity(api_key: &str) -> String {
    format!("go-api:{}", sha256_hex(api_key))
}

/// `openCodeCookieAccountKey(cookie)` (`identity.js`).
pub fn cookie_account_key(cookie: &str) -> String {
    if cookie.is_empty() {
        return String::new();
    }
    hash_key(&["opencode", &format!("cookie:{}", &sha256_hex(cookie)[..12])])
}

// ---------------------------------------------------------------------------
// Usage
// ---------------------------------------------------------------------------

/// JS `Number(value)` for a JSON value.
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) if s.trim().is_empty() => 0.0,
        Some(Value::String(s)) => s.trim().parse::<f64>().unwrap_or(f64::NAN),
        Some(_) => f64::NAN,
    }
}

/// `parseGoUsage(payload)`: session and weekly are both required.
pub fn parse_go_usage(payload: &Value) -> Vec<Value> {
    let Some(usage) = payload.get("usage").filter(|u| u.is_object()) else { return Vec::new() };
    let mut windows = Vec::new();
    for (key, kind, minutes) in
        [("rolling", "session", 300), ("weekly", "weekly", 10080), ("monthly", "monthly", 43200)]
    {
        let Some(entry) = usage.get(key).filter(|e| e.is_object()) else { continue };
        let raw = js_number(entry.get("percent"));
        let used = if raw.is_finite() {
            raw.clamp(0.0, 100.0)
        } else if entry.get("status").and_then(Value::as_str) == Some("rate-limited") {
            100.0
        } else {
            continue;
        };
        let resets = entry
            .get("resetsAt")
            .and_then(|v| match v {
                Value::String(s) => parse_iso_ms(s),
                _ => None,
            })
            .and_then(|ms| iso_ms(ms as f64))
            .unwrap_or_default();
        windows.push(json!({ "kind": kind, "usedPercent": used, "used": null, "limit": null, "resetsAt": resets, "windowMinutes": minutes }));
    }
    let has = |k: &str| windows.iter().any(|w| w["kind"] == k);
    if !has("session") || !has("weekly") {
        return Vec::new();
    }
    windows
}

/// A Go probe result.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GoResult {
    pub status: String,
    pub windows: Vec<Value>,
    /// `Some(false)` for the server's EntitlementError.
    pub entitled: Option<bool>,
    pub identity: String,
}

fn go_status(status: &str) -> GoResult {
    GoResult { status: status.into(), ..Default::default() }
}

fn fetch_go_usage(ctx: &ProbeContext, headers: &[(&str, &str)]) -> Result<GoResult, ProbeError> {
    let response = match ctx.http.send(Request::get(GO_USAGE_URL).headers(headers.iter().copied()).error_on_redirect())
    {
        Ok(r) => r,
        Err(e) if e.is_abort() || ctx.cancel.is_cancelled() => return Err(e),
        Err(_) => return Ok(go_status("unavailable")),
    };
    match response.status {
        403 => {
            let body = response.json().unwrap_or(Value::Null);
            if body["error"]["type"] == "EntitlementError" {
                return Ok(GoResult { status: "notConfigured".into(), entitled: Some(false), ..Default::default() });
            }
            Ok(go_status("unavailable"))
        }
        401 => Ok(go_status("unauthorized")),
        429 => Ok(go_status("sourceRateLimited")),
        200 => {
            let windows = response.json().map(|p| parse_go_usage(&p)).unwrap_or_default();
            if windows.is_empty() {
                return Ok(go_status("unavailable"));
            }
            Ok(GoResult { status: "ok".into(), windows, ..Default::default() })
        }
        _ => Ok(go_status("unavailable")),
    }
}

/// `collectGoApi({ apiKey })`: identity comes from the key.
pub fn collect_go_api(ctx: &ProbeContext, api_key: &str) -> Result<GoResult, ProbeError> {
    let key = clean_secret_str(api_key);
    if key.is_empty() {
        return Ok(go_status("notConfigured"));
    }
    let auth = format!("Bearer {key}");
    let mut result = fetch_go_usage(ctx, &[("Authorization", &auth), ("Accept", "application/json")])?;
    result.identity = go_api_identity(&key);
    Ok(result)
}

/// `fetchGoOAuth(oauth)`.
pub fn fetch_go_oauth(ctx: &ProbeContext, oauth: &GoOAuth, now: i64) -> Result<GoResult, ProbeError> {
    ctx.cancel.check()?;
    let expired = oauth.expires.is_some_and(|e| e.is_finite() && e != 0.0 && e <= now as f64);
    let mut result = if expired {
        go_status("unauthorized")
    } else {
        let auth = format!("Bearer {}", oauth.access);
        fetch_go_usage(
            ctx,
            &[("Authorization", &auth), ("Accept", "application/json"), ("x-opencode-org-id", &oauth.org_id)],
        )?
    };
    result.identity = oauth.identity.clone();
    Ok(result)
}

// ---------------------------------------------------------------------------
// opencode.ai web session (`web.js`, `console.js`)
// ---------------------------------------------------------------------------

pub const OPENCODE_BASE_URL: &str = "https://opencode.ai";
pub const OPENCODE_SERVER_URL: &str = "https://opencode.ai/_server";
/// TanStack server-function ids (build hashes; from codexbar 0.32.4).
pub const WORKSPACES_SERVER_ID: &str = "def39973159c7f0483d8793a822b8dbb10d067e12c65455fcb4608459ba0234f";
pub const SUBSCRIPTION_SERVER_ID: &str = "7abeebee372f304e050aaaf92be863f4a86490e382f8c79db68fd94040d691b4";
const PCT_KEYS: [&str; 10] = [
    "usagePercent",
    "usedPercent",
    "percentUsed",
    "percent",
    "usage_percent",
    "used_percent",
    "utilization",
    "utilizationPercent",
    "utilization_percent",
    "usage",
];
const RESET_SEC_KEYS: [&str; 9] = [
    "resetInSec",
    "resetInSeconds",
    "resetSeconds",
    "reset_sec",
    "reset_in_sec",
    "resetsInSec",
    "resetsInSeconds",
    "resetIn",
    "resetSec",
];
const RESET_AT_KEYS: [&str; 8] =
    ["resetAt", "resetsAt", "reset_at", "resets_at", "nextReset", "next_reset", "renewAt", "renew_at"];
const BALANCE_KEYS: [&str; 5] = ["balanceUSD", "balanceUsd", "currentBalance", "zenBalance", "currentBalanceUSD"];
const PROFILE_TIMEOUT_MS: u64 = 15_000;

/// `sanitizeCookieHeader(raw, 'auth')`: a bare value is the `auth` cookie.
pub fn sanitize_cookie_header(raw: &str) -> String {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    let text = raw.trim();
    if text.is_empty() {
        return String::new();
    }
    let text = re(r"(?i)^cookie\s*:\s*", &PREFIX).replace(text, "");
    let cleaned = text.split(';').map(str::trim).filter(|p| !p.is_empty()).collect::<Vec<_>>().join("; ");
    if !cleaned.is_empty() && !cleaned.contains('=') { format!("auth={cleaned}") } else { cleaned }
}

/// `serverRequestUrl`.
pub fn server_request_url(server_id: &str, args: Option<&Value>, method: &str) -> String {
    if !method.eq_ignore_ascii_case("GET") {
        return OPENCODE_SERVER_URL.into();
    }
    let mut url = reqwest::Url::parse(OPENCODE_SERVER_URL).expect("valid url");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("id", server_id);
        if let Some(args) = args.and_then(Value::as_array).filter(|a| !a.is_empty()) {
            query.append_pair("args", &Value::Array(args.clone()).to_string());
        }
    }
    url.to_string()
}

/// `crypto.randomUUID()` stand-in for the per-call server instance id.
fn random_uuid() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seed =
        format!("{:?}{}{}", std::time::SystemTime::now(), COUNTER.fetch_add(1, Ordering::Relaxed), std::process::id());
    let h = sha256_hex(&seed);
    format!("{}-{}-4{}-a{}-{}", &h[0..8], &h[8..12], &h[13..16], &h[17..20], &h[20..32])
}

/// `asNum`.
fn as_num(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite()),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        _ => None,
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

/// `toMs`.
fn to_ms(value: Option<&Value>) -> Option<f64> {
    if let Some(n) = as_num(value) {
        return if n > 1e12 {
            Some(n)
        } else if n > 1e9 {
            Some(n * 1000.0)
        } else {
            None
        };
    }
    match value? {
        Value::String(s) => parse_iso_ms(s).map(|ms| ms as f64),
        _ => None,
    }
}

fn pick<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| object.get(*k))
}

/// `parseWorkspaceIds`.
pub fn parse_workspace_ids(text: &str) -> Vec<String> {
    static ID: OnceLock<Regex> = OnceLock::new();
    let mut ids: Vec<String> = Vec::new();
    for c in re(r#"id\s*[:=]\s*"(wrk_[^"]+)""#, &ID).captures_iter(text) {
        if !ids.contains(&c[1].to_string()) {
            ids.push(c[1].to_string());
        }
    }
    if ids.is_empty()
        && let Ok(root) = serde_json::from_str::<Value>(text)
    {
        fn walk(v: &Value, ids: &mut Vec<String>) {
            match v {
                Value::String(s) if s.starts_with("wrk_") => {
                    if !ids.contains(s) {
                        ids.push(s.clone());
                    }
                }
                Value::Array(a) => a.iter().for_each(|x| walk(x, ids)),
                Value::Object(o) => o.values().for_each(|x| walk(x, ids)),
                _ => {}
            }
        }
        walk(&root, &mut ids);
    }
    ids
}

fn web_window(kind: &str, used_percent: f64, reset_sec: f64, minutes: u64, now: i64) -> Value {
    json!({
        "kind": kind, "usedPercent": used_percent, "used": null, "limit": null,
        "resetsAt": iso_ms(now as f64 + reset_sec * 1000.0), "windowMinutes": minutes
    })
}

/// `parseWindowObj`.
fn parse_window_obj(object: Option<&Value>, kind: &str, minutes: u64, now: i64) -> Option<Value> {
    let object = object.filter(|o| o.is_object())?;
    let mut pct = PCT_KEYS.iter().find_map(|k| as_num(object.get(*k)));
    if pct.is_none() {
        let used = as_num(pick(object, &["used", "consumed"]));
        let limit = as_num(pick(object, &["limit", "total", "quota", "max", "cap"]));
        if let (Some(u), Some(l)) = (used, limit)
            && l > 0.0
        {
            pct = Some(u / l * 100.0);
        }
    }
    let mut pct = pct?;
    if (0.0..=1.0).contains(&pct) {
        pct *= 100.0;
    }
    let pct = round1(pct.clamp(0.0, 100.0));
    let mut reset = RESET_SEC_KEYS.iter().find_map(|k| as_num(object.get(*k)));
    if reset.is_none()
        && let Some(ms) = to_ms(pick(object, &RESET_AT_KEYS))
    {
        reset = Some(((ms - now as f64) / 1000.0).round().max(0.0));
    }
    Some(web_window(kind, pct, reset.unwrap_or(0.0).max(0.0), minutes, now))
}

/// `findByKeyword`.
fn find_by_keyword<'a>(object: &'a Value, keyword: &str, depth: usize) -> Option<&'a Value> {
    let map = object.as_object().filter(|_| depth <= 4)?;
    for (k, v) in map {
        if k.to_lowercase().contains(keyword) && (v.is_object() || v.is_array()) {
            return Some(v);
        }
    }
    map.values().filter(|v| v.is_object() || v.is_array()).find_map(|v| find_by_keyword(v, keyword, depth + 1))
}

/// `findBalance`.
fn find_balance(object: &Value, depth: usize) -> Option<f64> {
    if depth > 4 || !(object.is_object() || object.is_array()) {
        return None;
    }
    if let Some(n) = BALANCE_KEYS.iter().find_map(|k| as_num(object.get(*k))) {
        return Some(n);
    }
    let children: Vec<&Value> = match object {
        Value::Object(m) => m.values().collect(),
        Value::Array(a) => a.iter().collect(),
        _ => Vec::new(),
    };
    children.into_iter().find_map(|v| find_balance(v, depth + 1))
}

/// `extractWindowByRegex` / `extractGoWindow` (`:` or `=` separators for Go).
fn extract_window(text: &str, key: &str, kind: &str, minutes: u64, now: i64, go: bool) -> Option<Value> {
    let sep = if go { "[:=]" } else { ":" };
    let pm = Regex::new(&format!(r"{key}[^}}]*?usagePercent\s*{sep}\s*([0-9]+(?:\.[0-9]+)?)")).ok()?.captures(text)?;
    let reset = Regex::new(&format!(r"{key}[^}}]*?resetInSec\s*{sep}\s*([0-9]+)"))
        .ok()?
        .captures(text)
        .and_then(|c| c[1].parse::<f64>().ok())
        .unwrap_or(0.0)
        .max(0.0);
    let pct: f64 = pm[1].parse().ok()?;
    Some(web_window(kind, round1(pct.clamp(0.0, 100.0)), reset, minutes, now))
}

/// `parseSubscription`: Zen windows and balance from the server function.
pub fn parse_subscription(text: &str, now: i64) -> (Vec<Value>, Option<f64>) {
    static BAL: OnceLock<Regex> = OnceLock::new();
    if text.trim().eq_ignore_ascii_case("null") {
        return (Vec::new(), None);
    }
    let mut windows = Vec::new();
    let mut balance = None;
    if let Ok(root) = serde_json::from_str::<Value>(text)
        && !root.is_null()
    {
        windows.extend(parse_window_obj(find_by_keyword(&root, "rolling", 0), "session", 300, now));
        let weekly = find_by_keyword(&root, "weekly", 0).or_else(|| find_by_keyword(&root, "week", 0));
        windows.extend(parse_window_obj(weekly, "weekly", 10080, now));
        balance = find_balance(&root, 0);
    }
    if windows.is_empty() {
        windows.extend(extract_window(text, "rollingUsage", "session", 300, now, false));
        windows.extend(extract_window(text, "weeklyUsage", "weekly", 10080, now, false));
    }
    if balance.is_none() {
        let bal =
            re(r"(?i)(?:balanceUSD|currentBalance|zenBalance|balanceUsd)[^0-9-]{0,20}([0-9]+(?:\.[0-9]+)?)", &BAL);
        balance = bal.captures(text).and_then(|c| c[1].parse().ok());
    }
    (windows, balance)
}

/// `parseGoUsage(text)` of the Go dashboard page: session and weekly
/// required, monthly optional.
pub fn parse_go_page_usage(text: &str, now: i64) -> Vec<Value> {
    if let Ok(root) = serde_json::from_str::<Value>(text)
        && root.is_object()
    {
        let rolling = parse_window_obj(find_by_keyword(&root, "rolling", 0), "session", 300, now);
        let weekly = parse_window_obj(
            find_by_keyword(&root, "weekly", 0).or_else(|| find_by_keyword(&root, "week", 0)),
            "weekly",
            10080,
            now,
        );
        let monthly = parse_window_obj(
            find_by_keyword(&root, "monthly", 0).or_else(|| find_by_keyword(&root, "month", 0)),
            "monthly",
            43200,
            now,
        );
        if let (Some(r), Some(w)) = (rolling, weekly) {
            return [Some(r), Some(w), monthly].into_iter().flatten().collect();
        }
    }
    let rolling = extract_window(text, "rollingUsage", "session", 300, now, true);
    let weekly = extract_window(text, "weeklyUsage", "weekly", 10080, now, true);
    let (Some(rolling), Some(weekly)) = (rolling, weekly) else { return Vec::new() };
    let monthly = extract_window(text, "monthlyUsage", "monthly", 43200, now, true);
    [Some(rolling), Some(weekly), monthly].into_iter().flatten().collect()
}

/// `looksSignedOut`.
fn looks_signed_out(text: &str) -> bool {
    let l = text.to_lowercase();
    ["login", "sign in", "auth/authorize", "not associated with an account", "actor of type \"public\""]
        .iter()
        .any(|p| l.contains(p))
}

/// `normalizeWorkspaceId` (console.js): `wrk_`/`org_` ids or same-origin
/// workspace / console URLs.
pub fn normalize_workspace_id(raw: &str) -> Option<String> {
    static ID: OnceLock<Regex> = OnceLock::new();
    static PATH: OnceLock<Regex> = OnceLock::new();
    let text = raw.trim();
    if re(r"^(?:wrk_|org_)[A-Za-z0-9_-]+$", &ID).is_match(text) {
        return Some(text.to_string());
    }
    let url = reqwest::Url::parse(text).ok()?;
    if url.origin().ascii_serialization() != OPENCODE_BASE_URL {
        return None;
    }
    re(r"^/(?:workspace|console)/((?:wrk_|org_)[A-Za-z0-9_-]+)(?:/|$)", &PATH)
        .captures(url.path())
        .map(|c| c[1].to_string())
}

/// `consoleApi.hasCookie`.
fn has_cookie(cookie: &str, names: &[&str]) -> bool {
    cookie.split(';').any(|pair| match pair.find('=') {
        Some(i) if i > 0 => names.contains(&pair[..i].trim()) && !pair[i + 1..].trim().is_empty(),
        _ => false,
    })
}

/// `throwIfTerminal`: cancellation and TLS failures end the probe instead of
/// falling back.
fn terminal(error: &ProbeError, ctx: &ProbeContext) -> bool {
    if ctx.cancel.is_cancelled() || error.is_abort() {
        return true;
    }
    let mut cause = Some(error);
    for _ in 0..5 {
        let Some(e) = cause else { break };
        if ["CERT", "TLS", "SSL", "SELF_SIGNED", "UNABLE_TO_VERIFY"].iter().any(|p| e.code.contains(p)) {
            return true;
        }
        cause = e.cause.as_deref();
    }
    false
}

/// One cookie's discovery state for one refresh (`opencodeWebContext`).
#[derive(Default)]
struct WebContext {
    workspace_id: RefCell<String>,
    legacy_workspace: RefCell<Option<Result<(String, String), ProbeError>>>,
    console_workspace: RefCell<Option<Result<String, ProbeError>>>,
}

/// A web probe result (`{ status, windows, workspaceId, balanceUsd,
/// entitled }`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WebResult {
    pub status: String,
    pub windows: Vec<Value>,
    pub workspace_id: String,
    pub balance_usd: Option<f64>,
    pub entitled: Option<bool>,
}

fn web_fail(status: &str, workspace_id: &str) -> WebResult {
    WebResult { status: status.into(), workspace_id: workspace_id.into(), ..Default::default() }
}

/// `fetchServerText`.
fn fetch_server_text(
    ctx: &ProbeContext,
    server_id: &str,
    args: Option<Value>,
    method: &str,
    referer: &str,
    cookie: &str,
) -> Result<(u16, String), ProbeError> {
    let url = server_request_url(server_id, args.as_ref(), method);
    let mut request = if method == "GET" { Request::get(url) } else { Request::post(url) };
    request = request
        .header("Cookie", cookie)
        .header("X-Server-Id", server_id)
        .header("X-Server-Instance", format!("server-fn:{}", random_uuid()))
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("Origin", OPENCODE_BASE_URL)
        .header("Referer", if referer.is_empty() { OPENCODE_BASE_URL } else { referer })
        .header("Accept", "text/javascript, application/json;q=0.9, */*;q=0.8");
    if method != "GET"
        && let Some(args) = args.filter(Value::is_array)
    {
        request = request.header("Content-Type", "application/json").body(args.to_string());
    }
    let response = ctx.http.send(request)?;
    Ok((response.status, response.text()))
}

/// `resolveWorkspaceId` (legacy server functions): `(status, workspaceId)`.
fn resolve_legacy_workspace(
    cookie: &str,
    ctx: &ProbeContext,
    web: &WebContext,
) -> Result<(String, String), ProbeError> {
    let env_override =
        normalize_workspace_id(helpers::env_value(&ctx.env, "TOKEN_MONITOR_OPENCODE_WORKSPACE_ID").unwrap_or(""));
    if let Some(id) = env_override.or_else(|| Some(web.workspace_id.borrow().clone()).filter(|w| !w.is_empty())) {
        return Ok(("ok".into(), id));
    }
    if let Some(cached) = web.legacy_workspace.borrow().clone() {
        return cached;
    }
    let result = (|| {
        let (status, text) = fetch_server_text(ctx, WORKSPACES_SERVER_ID, None, "GET", OPENCODE_BASE_URL, cookie)?;
        if status == 401 || status == 403 || looks_signed_out(&text) {
            return Ok(("unauthorized".to_string(), String::new()));
        }
        let mut ids = parse_workspace_ids(&text);
        if ids.is_empty() {
            let (_, text) =
                fetch_server_text(ctx, WORKSPACES_SERVER_ID, Some(json!([])), "POST", OPENCODE_BASE_URL, cookie)?;
            if looks_signed_out(&text) {
                return Ok(("unauthorized".to_string(), String::new()));
            }
            ids = parse_workspace_ids(&text);
        }
        Ok(match ids.into_iter().next() {
            Some(id) => ("ok".to_string(), id),
            None => ("unavailable".to_string(), String::new()),
        })
    })();
    if let Ok((status, id)) = &result
        && status == "ok"
    {
        *web.workspace_id.borrow_mut() = id.clone();
    }
    *web.legacy_workspace.borrow_mut() = Some(result.clone());
    result
}

/// `fetchLegacyZen`.
fn fetch_legacy_zen(cookie: &str, ctx: &ProbeContext, web: &WebContext, now: i64) -> Result<WebResult, ProbeError> {
    if cookie.is_empty() {
        return Ok(web_fail("notConfigured", ""));
    }
    let attempt = (|| -> Result<WebResult, ProbeError> {
        let (status, workspace) = resolve_legacy_workspace(cookie, ctx, web)?;
        if status != "ok" {
            return Ok(web_fail(&status, ""));
        }
        let referer = format!("{OPENCODE_BASE_URL}/workspace/{workspace}/billing");
        let bad = |status: u16, text: &str| -> Option<&'static str> {
            if status == 429 {
                Some("sourceRateLimited")
            } else if status == 401 || status == 403 || looks_signed_out(text) {
                Some("unauthorized")
            } else {
                None
            }
        };
        let args = json!([workspace]);
        let (status, mut text) =
            fetch_server_text(ctx, SUBSCRIPTION_SERVER_ID, Some(args.clone()), "GET", &referer, cookie)?;
        if let Some(b) = bad(status, &text) {
            return Ok(web_fail(b, ""));
        }
        let mut parsed = parse_subscription(&text, now);
        if parsed.0.is_empty() && parsed.1.is_none() && !text.trim().eq_ignore_ascii_case("null") {
            let (status, retry) = fetch_server_text(ctx, SUBSCRIPTION_SERVER_ID, Some(args), "POST", &referer, cookie)?;
            text = retry;
            if let Some(b) = bad(status, &text) {
                return Ok(web_fail(b, ""));
            }
            parsed = parse_subscription(&text, now);
        }
        Ok(WebResult {
            status: "ok".into(),
            windows: parsed.0,
            workspace_id: workspace,
            balance_usd: parsed.1,
            entitled: None,
        })
    })();
    match attempt {
        Ok(r) => Ok(r),
        Err(e) if terminal(&e, ctx) => Err(e),
        Err(_) => Ok(web_fail("unavailable", "")),
    }
}

/// `fetchLegacyGo`: the Go dashboard page.
fn fetch_legacy_go(cookie: &str, ctx: &ProbeContext, web: &WebContext, now: i64) -> Result<WebResult, ProbeError> {
    if cookie.is_empty() {
        return Ok(web_fail("notConfigured", ""));
    }
    let attempt = (|| -> Result<WebResult, ProbeError> {
        let (status, workspace) = resolve_legacy_workspace(cookie, ctx, web)?;
        if status != "ok" {
            return Ok(web_fail(&status, ""));
        }
        let request = Request::get(format!("{OPENCODE_BASE_URL}/workspace/{workspace}/go"))
            .header("Cookie", cookie)
            .header("User-Agent", BROWSER_USER_AGENT)
            .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8");
        let response = ctx.http.send(request)?;
        let text = response.text();
        if response.status == 429 {
            return Ok(web_fail("sourceRateLimited", &workspace));
        }
        if response.status == 401 || response.status == 403 || looks_signed_out(&text) {
            return Ok(web_fail("unauthorized", &workspace));
        }
        if response.status != 200 {
            return Ok(web_fail("unavailable", &workspace));
        }
        let windows = parse_go_page_usage(&text, now);
        if windows.is_empty() {
            return Ok(web_fail("unavailable", &workspace));
        }
        Ok(WebResult { status: "ok".into(), windows, workspace_id: workspace, ..Default::default() })
    })();
    match attempt {
        Ok(r) => Ok(r),
        Err(e) if terminal(&e, ctx) => Err(e),
        Err(_) => Ok(web_fail("unavailable", "")),
    }
}

/// `console.js request`: `/console/api/<path>` (manual redirects, 200 only).
fn console_request(ctx: &ProbeContext, path: &str, cookie: &str, workspace: &str) -> Result<Value, ProbeError> {
    let mut request = Request::get(format!("{OPENCODE_BASE_URL}/console/api/{path}"))
        .header("Cookie", cookie)
        .header("Accept", "application/json")
        .header("User-Agent", BROWSER_USER_AGENT)
        .manual_redirect();
    if !workspace.is_empty() {
        request = request.header("x-org-id", workspace);
    }
    let response = ctx.http.send(request)?;
    if response.status != 200 {
        let status = match response.status {
            401 => LimitStatus::Unauthorized,
            429 => LimitStatus::SourceRateLimited,
            _ => LimitStatus::Unavailable,
        };
        return Err(ProbeError::new(status, "OpenCode Console request failed"));
    }
    serde_json::from_str(&response.text()).map_err(|_| ProbeError::parse("OpenCode Console response is not JSON"))
}

/// `console.js resolveWorkspaceId`: the first organization.
fn resolve_console_workspace(cookie: &str, ctx: &ProbeContext, web: &WebContext) -> Result<String, ProbeError> {
    let env_override =
        normalize_workspace_id(helpers::env_value(&ctx.env, "TOKEN_MONITOR_OPENCODE_WORKSPACE_ID").unwrap_or(""));
    if let Some(id) = env_override.or_else(|| Some(web.workspace_id.borrow().clone()).filter(|w| !w.is_empty())) {
        return Ok(id);
    }
    if let Some(cached) = web.console_workspace.borrow().clone() {
        return cached;
    }
    let result = console_request(ctx, "orgs", cookie, "").and_then(|rows| {
        rows.as_array()
            .and_then(|rows| {
                rows.iter().find_map(|r| normalize_workspace_id(r.get("id").and_then(Value::as_str).unwrap_or("")))
            })
            .ok_or_else(|| ProbeError::unavailable("OpenCode Console workspace missing"))
    });
    if let Ok(id) = &result {
        *web.workspace_id.borrow_mut() = id.clone();
    }
    *web.console_workspace.borrow_mut() = Some(result.clone());
    result
}

/// `integer(value, signed)`.
fn console_integer(value: Option<&Value>, signed: bool) -> Option<f64> {
    match value? {
        Value::Number(n) => {
            let f = n.as_f64()?;
            (f.fract() == 0.0 && f.abs() <= 9_007_199_254_740_991.0 && (signed || f >= 0.0)).then_some(f)
        }
        Value::String(s) => {
            let ok = if signed {
                s.strip_prefix('-').unwrap_or(s).chars().all(|c| c.is_ascii_digit())
            } else {
                s.chars().all(|c| c.is_ascii_digit())
            };
            if !ok || s.is_empty() || s == "-" {
                return None;
            }
            s.parse::<f64>().ok().filter(|f| f.is_finite())
        }
        _ => None,
    }
}

fn console_timestamp(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) if !s.trim().is_empty() => parse_iso_ms(s).map(iso_from_ms).unwrap_or_default(),
        _ => String::new(),
    }
}

/// `parseGoStatus`.
fn parse_console_go_status(body: &Value) -> Result<WebResult, ProbeError> {
    if body.is_null() || body.get("access").is_some_and(Value::is_null) {
        return Ok(WebResult { status: "notConfigured".into(), entitled: Some(false), ..Default::default() });
    }
    let access = &body["access"];
    let meters = &access["meters"];
    if meters.get("fiveHour").is_none_or(Value::is_null) {
        return Err(ProbeError::unavailable("OpenCode Console meters missing"));
    }
    let mut windows = Vec::new();
    for (key, kind, minutes) in [("fiveHour", "session", 300), ("week", "weekly", 10080), ("month", "monthly", 43200)] {
        let meter = meters.get(key).filter(|m| !m.is_null());
        if meter.is_none() && key != "fiveHour" {
            continue;
        }
        let meter = meter.cloned().unwrap_or(Value::Null);
        let used = console_integer(meter.get("usedMicroCents"), false);
        let limit = console_integer(meter.get("limitMicroCents"), false);
        let (Some(used), Some(limit)) = (used, limit) else {
            return Err(ProbeError::unavailable("OpenCode Console meter invalid"));
        };
        if limit <= 0.0 {
            return Err(ProbeError::unavailable("OpenCode Console meter invalid"));
        }
        let mut resets = console_timestamp(meter.get("resetsAt"));
        if resets.is_empty() && key == "month" {
            resets = console_timestamp(access.get("endsAt"));
        }
        windows.push(json!({
            "kind": kind, "windowMinutes": minutes, "used": null, "limit": null,
            "usedPercent": round1((used / limit * 100.0).clamp(0.0, 100.0)), "resetsAt": resets
        }));
    }
    Ok(WebResult { status: "ok".into(), windows, ..Default::default() })
}

/// `parseBillingStatus`: the prepaid pay-as-you-go balance.
fn parse_console_billing_status(body: &Value) -> Result<WebResult, ProbeError> {
    let billing = body.get("billingMode").and_then(Value::as_str).unwrap_or("");
    let mode = body.get("mode").and_then(Value::as_str).unwrap_or("");
    if !["prepaid", "legacy", "seat", "credit"].contains(&billing) || !["pay-as-you-go", "invoiceable"].contains(&mode)
    {
        return Err(ProbeError::unavailable("OpenCode Console billing invalid"));
    }
    if billing != "prepaid" || mode != "pay-as-you-go" {
        return Ok(WebResult { status: "notConfigured".into(), ..Default::default() });
    }
    let balance = match body.get("balanceMicroCents") {
        Some(v @ Value::String(_)) => console_integer(Some(v), true),
        _ => None,
    }
    .ok_or_else(|| ProbeError::unavailable("OpenCode Console balance missing"))?;
    Ok(WebResult { status: "ok".into(), balance_usd: Some(balance / 100_000_000.0), ..Default::default() })
}

/// `fetchConsole(kind)`.
fn fetch_console(kind: &str, cookie: &str, ctx: &ProbeContext, web: &WebContext) -> Result<WebResult, ProbeError> {
    let workspace = resolve_console_workspace(cookie, ctx, web)?;
    let path = if kind == "go" { "go/status" } else { "billing/status" };
    let body = console_request(ctx, path, cookie, &workspace)?;
    let mut result = if kind == "go" { parse_console_go_status(&body)? } else { parse_console_billing_status(&body)? };
    result.workspace_id = workspace;
    Ok(result)
}

/// `fetchWithConsole(kind)`: the Console API for a `__Host-console_session`
/// cookie (legacy server functions as the fallback for an `auth` cookie),
/// else the legacy lane.
fn fetch_web(
    kind: &str,
    raw_cookie: &str,
    ctx: &ProbeContext,
    web: &WebContext,
    now: i64,
) -> Result<WebResult, ProbeError> {
    let cookie = sanitize_cookie_header(raw_cookie);
    let legacy = |ctx: &ProbeContext| {
        if kind == "go" { fetch_legacy_go(&cookie, ctx, web, now) } else { fetch_legacy_zen(&cookie, ctx, web, now) }
    };
    if !has_cookie(&cookie, &["__Host-console_session"]) {
        return legacy(ctx);
    }
    match fetch_console(kind, &cookie, ctx, web) {
        Ok(result) => Ok(result),
        Err(error) if terminal(&error, ctx) => Err(error),
        Err(error) => {
            let failure = WebResult {
                status: error.provider_status().as_str().into(),
                workspace_id: web.workspace_id.borrow().clone(),
                ..Default::default()
            };
            if !has_cookie(&cookie, &["auth", "__Host-auth"]) {
                return Ok(failure);
            }
            let fallback = legacy(ctx)?;
            let usable = fallback.status == "ok" && (!fallback.windows.is_empty() || fallback.balance_usd.is_some());
            if usable {
                return Ok(fallback);
            }
            Ok(if failure.status == "unauthorized" && fallback.status != "ok" { fallback } else { failure })
        }
    }
}

/// `probeWebSource`: a terminal transport failure is `unavailable` for this
/// source only; cancellation still ends the probe.
fn probe_web_source(
    kind: &str,
    cookie: &str,
    ctx: &ProbeContext,
    web: &WebContext,
    now: i64,
) -> Result<WebResult, ProbeError> {
    ctx.cancel.check()?;
    match fetch_web(kind, cookie, ctx, web, now) {
        Ok(result) => {
            ctx.cancel.check()?;
            Ok(result)
        }
        Err(error) => {
            ctx.cancel.check()?;
            if error.is_abort() {
                return Err(error);
            }
            Ok(web_fail("unavailable", &web.workspace_id.borrow()))
        }
    }
}

/// `openCodeWebIdentity(goWeb, zen, cookie)`.
fn web_identity(go: Option<&WebResult>, zen: Option<&WebResult>, cookie: &str) -> (String, Vec<String>, bool) {
    let go_ws = go.filter(|g| g.status == "ok").map(|g| g.workspace_id.clone()).unwrap_or_default();
    let zen_ws = zen.filter(|z| z.status == "ok").map(|z| z.workspace_id.clone()).unwrap_or_default();
    let conflict = !go_ws.is_empty() && !zen_ws.is_empty() && go_ws != zen_ws;
    let include_zen = zen.is_some_and(|z| z.status == "ok") && !conflict;
    let success = go.is_some_and(|g| g.status == "ok") || include_zen;
    let workspace = if !go_ws.is_empty() {
        go_ws
    } else if include_zen {
        zen_ws
    } else {
        String::new()
    };
    if success && !workspace.is_empty() {
        let aliases = vec![
            hash_key(&["opencode", &format!("go:{workspace}")]),
            hash_key(&["opencode", &format!("zen:{workspace}")]),
            cookie_account_key(cookie),
        ];
        return (hash_key(&["opencode", &format!("workspace:{workspace}")]), aliases, include_zen);
    }
    if !cookie.is_empty() && success {
        return (cookie_account_key(cookie), Vec::new(), include_zen);
    }
    (String::new(), Vec::new(), include_zen)
}

/// `openCodeWindowKey`: kind, metric and label of the normalized window.
fn opencode_window_key(window: &Value) -> String {
    match tm_core::limits::model::normalize_limit_window(window) {
        Some(w) => format!(
            "{}:{}:{}",
            w.kind.as_str(),
            w.metric
                .map(|m| serde_json::to_value(m).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default())
                .unwrap_or_default(),
            w.label
        ),
        None => String::new(),
    }
}

/// `openCodeSupplementalZenWindows`.
fn supplemental_zen_windows(taken: &[Value], zen: &WebResult) -> Vec<Value> {
    let keys: Vec<String> = taken.iter().map(opencode_window_key).filter(|k| !k.is_empty()).collect();
    zen.windows
        .iter()
        .filter(|w| {
            let key = opencode_window_key(w);
            key.is_empty() || !keys.contains(&key)
        })
        .map(|w| {
            let mut w = w.clone();
            w["source"] = json!("web");
            w["productId"] = json!("zen");
            w
        })
        .collect()
}

/// `openCodeZenBalanceWindow`.
fn zen_balance_window(balance: Option<f64>) -> Option<Value> {
    let balance = balance.filter(|b| b.is_finite())?;
    Some(json!({
        "kind": "billing", "metric": "credits", "productId": "zen", "label": "Balance",
        "remaining": balance, "currency": "USD", "showMeter": false, "source": "web"
    }))
}

// ---------------------------------------------------------------------------
// Local Go spend estimate (`goLimits.js`, opt-in)
// ---------------------------------------------------------------------------

const GO_SESSION_MS: i64 = 5 * 60 * 60 * 1000;
const GO_WEEK_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const GO_ROWS_SQL: &str = "SELECT CAST(COALESCE(json_extract(data,'$.time.created'), time_created) AS INTEGER) AS createdMs, \
     CAST(json_extract(data,'$.cost') AS REAL) AS cost FROM message WHERE json_valid(data) \
     AND json_extract(data,'$.providerID') = 'opencode-go' AND json_extract(data,'$.role') = 'assistant' \
     AND json_type(data,'$.cost') IN ('integer','real')";

/// `goLimits(env)`: `$12 / 5 h`, `$30 / week`, `$60 / month` unless
/// `TOKEN_MONITOR_OPENCODE_GO_LIMITS` overrides all three.
fn go_limits(env: &Env) -> (f64, f64, f64) {
    let raw = helpers::env_value(env, "TOKEN_MONITOR_OPENCODE_GO_LIMITS").unwrap_or("").trim().to_string();
    let parts: Vec<f64> = raw.split(',').map(|s| s.trim().parse::<f64>().unwrap_or(f64::NAN)).collect();
    if !raw.is_empty() && parts.len() == 3 && parts.iter().all(|n| n.is_finite() && *n > 0.0) {
        return (parts[0], parts[1], parts[2]);
    }
    (12.0, 30.0, 60.0)
}

/// `weekStartMs`: Monday 00:00 UTC.
fn week_start_ms(now: i64) -> i64 {
    use chrono::{Datelike, TimeZone, Utc};
    let d = Utc.timestamp_millis_opt(now).single().unwrap_or_default();
    let since_monday = i64::from(d.weekday().num_days_from_monday());
    let day = Utc.with_ymd_and_hms(d.year(), d.month(), d.day(), 0, 0, 0).single().unwrap_or_default();
    day.timestamp_millis() - since_monday * 24 * 60 * 60 * 1000
}

/// `monthBoundsMs`: the billing month anchored on the first usage's day and
/// time (calendar month without an anchor), UTC.
fn month_bounds_ms(now: i64, anchor: Option<i64>) -> (i64, i64) {
    use chrono::{Datelike, TimeZone, Timelike, Utc};
    let n = Utc.timestamp_millis_opt(now).single().unwrap_or_default();
    let utc = |y: i32, m0: i32, d: u32, h: u32, mi: u32, s: u32, ms: u32| -> i64 {
        let (y, m0) = (y + m0.div_euclid(12), m0.rem_euclid(12));
        let last = (28..=31)
            .rev()
            .find(|d| Utc.with_ymd_and_hms(y, (m0 + 1) as u32, *d, 0, 0, 0).single().is_some())
            .unwrap_or(28);
        Utc.with_ymd_and_hms(y, (m0 + 1) as u32, d.min(last), h, mi, s)
            .single()
            .map(|t| t.timestamp_millis() + i64::from(ms))
            .unwrap_or(0)
    };
    let Some(anchor) = anchor else {
        return (utc(n.year(), n.month0() as i32, 1, 0, 0, 0, 0), utc(n.year(), n.month0() as i32 + 1, 1, 0, 0, 0, 0));
    };
    let a = Utc.timestamp_millis_opt(anchor).single().unwrap_or_default();
    let anchored = |y: i32, m0: i32| utc(y, m0, a.day(), a.hour(), a.minute(), a.second(), a.timestamp_subsec_millis());
    let (mut y, mut m) = (n.year(), n.month0() as i32);
    let mut start = anchored(y, m);
    if start > now {
        m -= 1;
        if m < 0 {
            m = 11;
            y -= 1;
        }
        start = anchored(y, m);
    }
    (start, anchored(y, m + 1))
}

/// `isOpenCodeDbFilename`.
fn is_opencode_db_filename(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".db") else { return false };
    if stem == "opencode" {
        return true;
    }
    stem.strip_prefix("opencode-")
        .is_some_and(|c| !c.is_empty() && c.chars().all(|ch| ch.is_ascii_alphanumeric() || "._-".contains(ch)))
}

/// `discoverDbPaths`.
fn discover_db_paths(env: &Env) -> Vec<PathBuf> {
    let over = helpers::env_value(env, "OPENCODE_DB").unwrap_or("").trim();
    if !over.is_empty() && Path::new(over).is_file() {
        return vec![PathBuf::from(over)];
    }
    let dir = resolve_data_dir(env);
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| is_opencode_db_filename(n))
        .collect();
    names.sort();
    names.into_iter().map(|n| dir.join(n)).collect()
}

fn read_go_rows(path: &Path) -> Result<Vec<(i64, f64)>, rusqlite::Error> {
    let conn = rusqlite::Connection::open_with_flags(
        path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::from_millis(250))?;
    let mut stmt = conn.prepare(GO_ROWS_SQL)?;
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, Option<i64>>(0)?, r.get::<_, Option<f64>>(1)?)))?
        .filter_map(Result::ok)
        .filter_map(|(t, c)| Some((t?, c?)))
        .filter(|(t, c)| *t > 0 && c.is_finite() && *c >= 0.0)
        .collect();
    Ok(rows)
}

/// `buildWindows`: spend against the Go limits in the 5 h, ISO week and
/// anchored billing month.
fn build_go_windows(rows: &[(i64, f64)], now: i64, limits: (f64, f64, f64)) -> Vec<Value> {
    let earliest = rows.iter().map(|r| r.0).min();
    let session_start = now - GO_SESSION_MS;
    let week_start = week_start_ms(now);
    let (month_start, month_end) = month_bounds_ms(now, earliest);
    let sum = |a: i64, b: i64| rows.iter().filter(|r| r.0 >= a && r.0 < b).map(|r| r.1).sum::<f64>();
    let session_oldest = rows.iter().filter(|r| r.0 >= session_start && r.0 < now).map(|r| r.0).min().unwrap_or(now);
    let mk = |kind: &str, used: f64, limit: f64, reset: i64, minutes: i64| {
        json!({
            "kind": kind, "used": round1(used), "limit": limit,
            "usedPercent": if limit > 0.0 { json!(round1((used / limit * 100.0).clamp(0.0, 100.0))) } else { Value::Null },
            "resetsAt": iso_ms(reset as f64), "windowMinutes": minutes
        })
    };
    vec![
        mk("session", sum(session_start, now), limits.0, session_oldest + GO_SESSION_MS, 300),
        mk("weekly", sum(week_start, week_start + GO_WEEK_MS), limits.1, week_start + GO_WEEK_MS, 10080),
        mk(
            "monthly",
            sum(month_start, month_end),
            limits.2,
            month_end,
            ((month_end - month_start) as f64 / 60000.0).round() as i64,
        ),
    ]
}

/// `collectGo`: the device-local estimate from OpenCode's own message
/// ledger (read-only).
pub fn collect_go_local(env: &Env, now: i64) -> GoResult {
    let paths = discover_db_paths(env);
    if paths.is_empty() {
        return go_status("notConfigured");
    }
    let mut rows = Vec::new();
    let mut read = false;
    for path in &paths {
        if let Ok(mut r) = read_go_rows(path) {
            rows.append(&mut r);
            read = true;
        }
    }
    if !read {
        return go_status("unavailable");
    }
    if rows.is_empty() {
        return go_status("notConfigured");
    }
    GoResult {
        status: "ok".into(),
        windows: build_go_windows(&rows, now, go_limits(env)),
        entitled: None,
        identity: format!("opencode-go:{}", paths[0].display()),
    }
}

/// The same dispatch with a tighter deadline (`Promise.race` with a timer).
fn with_deadline<T>(
    ctx: &ProbeContext,
    ms: u64,
    run: impl FnOnce(&ProbeContext) -> Result<T, ProbeError>,
) -> Result<T, ProbeError> {
    let bound = Instant::now() + Duration::from_millis(ms);
    let deadline = Some(ctx.deadline.map_or(bound, |d| d.min(bound)));
    let mut scoped =
        ProbeContext::new(ctx.env.clone(), ctx.transport(), ctx.cancel.clone(), deadline, ctx.observer().clone());
    scoped.reason = ctx.reason.clone();
    scoped.scope = ctx.scope.clone();
    scoped.runtime_state = ctx.runtime_state.clone();
    run(&scoped)
}

// ---------------------------------------------------------------------------
// Accounts (`limits.js`, `profiles.js`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Entry {
    name: String,
    api_key: String,
    cookie: String,
    oauth: Option<GoOAuth>,
    ambient: bool,
}

pub fn ambient_key_for(profile: &Value, ambient_key: &str, ambient_identity: &str) -> String {
    if profile.get("useAmbientKey") != Some(&Value::Bool(true)) || ambient_key.is_empty() {
        return String::new();
    }
    match profile.get("ambientKeyIdentity").and_then(Value::as_str) {
        Some(pin) if !pin.is_empty() && pin == ambient_identity => ambient_key.to_string(),
        _ => String::new(),
    }
}

pub fn ambient_key_claimed(profiles: Option<&Map<String, Value>>, ambient_key: &str, ambient_identity: &str) -> bool {
    !ambient_key.is_empty()
        && profiles.into_iter().flatten().any(|(_, p)| {
            !ambient_key_for(p, ambient_key, ambient_identity).is_empty()
                || p.get("apiKey").and_then(Value::as_str) == Some(ambient_key)
        })
}

fn go_windows(result: &GoResult) -> Vec<Value> {
    result
        .windows
        .iter()
        .map(|w| {
            let mut w = w.clone();
            w["source"] = json!("web");
            w["productId"] = json!("go");
            w
        })
        .collect()
}

fn remote_fail(status: &str) -> bool {
    REMOTE_FAIL_STATUSES.contains(&status)
}

/// `fetchOpenCodeLimits(options, deps)` with the resolved local credentials.
pub fn fetch_opencode_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    credentials: GoCredentials,
    now: i64,
) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_ms(now as f64);
    let ambient_key = credentials.api_key.clone();
    let ambient_identity = if ambient_key.is_empty() { String::new() } else { go_api_identity(&ambient_key) };
    let profiles = options.settings.get("opencodeProfiles").and_then(Value::as_object).filter(|m| !m.is_empty());
    let env_cookie = helpers::env_value(&ctx.env, "TOKEN_MONITOR_OPENCODE_COOKIE").unwrap_or("").to_string();
    let mut entries: Vec<Entry> = Vec::new();
    if let Some(profiles) = profiles {
        for (name, p) in profiles {
            if p.get("enabled") != Some(&Value::Bool(true)) {
                continue;
            }
            let mut api_key = p.get("apiKey").and_then(Value::as_str).unwrap_or("").to_string();
            if api_key.is_empty() {
                api_key = ambient_key_for(p, &ambient_key, &ambient_identity);
            }
            let cookie = p.get("cookie").and_then(Value::as_str).unwrap_or("").to_string();
            if !api_key.is_empty() || !cookie.is_empty() {
                entries.push(Entry { name: name.clone(), api_key, cookie, ..Default::default() });
            }
        }
    } else {
        let legacy = options.text("opencodeCookie");
        if !legacy.is_empty() {
            entries.push(Entry { name: "default".into(), cookie: legacy, ..Default::default() });
        }
    }
    if !env_cookie.is_empty() && !entries.iter().any(|e| e.cookie == env_cookie) {
        entries.push(Entry { name: "default (env)".into(), cookie: env_cookie, ..Default::default() });
    }
    let ambient_enabled = options.settings.get("opencodeAmbientEnabled") != Some(&Value::Bool(false));
    if (!ambient_key.is_empty() || credentials.oauth.is_some())
        && !ambient_key_claimed(profiles, &ambient_key, &ambient_identity)
        && ambient_enabled
    {
        entries.push(Entry {
            name: AMBIENT_ACCOUNT_NAME.into(),
            api_key: ambient_key.clone(),
            oauth: credentials.oauth.clone(),
            ambient: true,
            ..Default::default()
        });
    }
    let multi = entries.len() > 1;
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "opencode");
    if let (Some(scope), true) = (scope, multi) {
        let name = if scope.account_name.is_empty() { &scope.account_label } else { &scope.account_name };
        entries.retain(|e| !name.is_empty() && !e.ambient && &e.name == name);
    }

    let rows = if !multi {
        let primary = entries.into_iter().next().unwrap_or_default();
        if let (Some(scope), Some(oauth)) = (scope, &primary.oauth)
            && scope.account_key != hash_key(&["opencode", &oauth.identity])
        {
            return Ok(Vec::new());
        }
        // The ledger is device-wide with no account identity: opt-in only,
        // and never for a member's OAuth reading.
        let local_enabled = options.settings.get("opencodeLocalLimitsEnabled") == Some(&Value::Bool(true));
        let go_local = if local_enabled && primary.oauth.is_none() {
            collect_go_local(&ctx.env, now)
        } else {
            go_status("notConfigured")
        };
        let go_source = if primary.oauth.is_some() { "oauth" } else { "api" };
        let go = match &primary.oauth {
            Some(oauth) => fetch_go_oauth(ctx, oauth, now)?,
            None => collect_go_api(ctx, &primary.api_key)?,
        };
        let cookie = primary.cookie.clone();
        let web = WebContext::default();
        let (go_web, zen) = if cookie.is_empty() {
            (None, None)
        } else {
            (
                Some(probe_web_source("go", &cookie, ctx, &web, now)?),
                Some(probe_web_source("zen", &cookie, ctx, &web, now)?),
            )
        };
        let (web_key, web_aliases, include_zen) = web_identity(go_web.as_ref(), zen.as_ref(), &cookie);
        let mut windows = Vec::new();
        let mut status = "notConfigured".to_string();
        let mut source = if primary.oauth.is_some() { "oauth" } else { "local" }.to_string();
        let mut account_label = String::new();
        let mut account_key = String::new();
        let mut balance: Option<f64> = None;
        let entitled = go.entitled != Some(false) && go_web.as_ref().is_none_or(|g| g.entitled != Some(false));
        if go.status == "ok" && !go.windows.is_empty() {
            windows = go_windows(&go);
            status = "ok".into();
            source = go_source.into();
            account_label = "Go".into();
            account_key = hash_key(&["opencode", if go.identity.is_empty() { "go-api" } else { &go.identity }]);
        } else if let Some(g) = go_web.as_ref().filter(|g| g.status == "ok" && !g.windows.is_empty()) {
            windows = tag_windows(&g.windows, "web", "go");
            status = "ok".into();
            source = "web".into();
            account_label = "Go".into();
            account_key = hash_key(&["opencode", &format!("go:{}", g.workspace_id)]);
        } else if go_local.status == "ok" && entitled {
            windows = tag_windows(&go_local.windows, "local", "go");
            status = "ok".into();
            source = "local".into();
            account_label = "Go".into();
            account_key = hash_key(&["opencode", if go_local.identity.is_empty() { "go" } else { &go_local.identity }]);
        } else if go_local.status == "unavailable" && entitled {
            status = "unavailable".into();
        }
        if let Some(z) = zen.as_ref().filter(|_| include_zen) {
            windows.extend(supplemental_zen_windows(&windows, z));
            status = "ok".into();
            if source != "api" && !windows.iter().any(|w| w["source"] == "local") {
                source = "web".into();
            }
            balance = z.balance_usd.filter(|b| b.is_finite());
            windows.extend(zen_balance_window(balance));
            if account_label.is_empty() {
                account_label = "Zen".into();
            }
            if account_key.is_empty() {
                account_key = hash_key(&["opencode", &format!("zen:{}", z.workspace_id)]);
            }
        } else if status != "ok" {
            let surfaced = if remote_fail(&go.status) {
                Some((go.status.clone(), go_source.to_string()))
            } else if let Some(g) = go_web.as_ref().filter(|g| remote_fail(&g.status)) {
                Some((g.status.clone(), "web".into()))
            } else {
                zen.as_ref().filter(|z| remote_fail(&z.status)).map(|z| (z.status.clone(), "web".into()))
            };
            if let Some((s, src)) = surfaced {
                status = s;
                source = src;
            }
        }
        if account_key.is_empty() && !go.identity.is_empty() {
            account_key = hash_key(&["opencode", &go.identity]);
        }
        if !web_key.is_empty() {
            account_key = web_key.clone();
        }
        let mut aliases = web_aliases;
        if !go.identity.is_empty() {
            aliases.push(hash_key(&["opencode", &go.identity]));
        }
        aliases.retain(|a| !a.is_empty());
        vec![json!({
            "provider": "opencode", "accountName": primary.name, "accountKey": account_key, "webAccountKey": web_key,
            "accountKeyAliases": aliases, "accountLabel": account_label, "source": source,
            "sourceDetail": COMPONENT_PROVENANCE_DETAIL, "status": status, "updatedAt": updated_at,
            "windows": windows, "balanceUsd": balance
        })]
    } else {
        let mut rows = Vec::new();
        for entry in &entries {
            rows.push(fetch_profile(ctx, entry, now)?);
        }
        if rows.is_empty() {
            rows.push(json!({ "provider": "opencode", "accountKey": "", "accountLabel": "", "source": "local",
                "status": "notConfigured", "updatedAt": updated_at, "windows": [] }));
        }
        rows
    };
    Ok(finish(rows, options, scope.is_some()))
}

fn tag_windows(windows: &[Value], source: &str, product: &str) -> Vec<Value> {
    windows
        .iter()
        .map(|w| {
            let mut w = w.clone();
            w["source"] = json!(source);
            w["productId"] = json!(product);
            w
        })
        .collect()
}

/// `fetchOpenCodeProfile`: one named account, whichever credentials it holds
/// (cookie, stored key, pinned ambient key, OAuth), within 15 s.
fn fetch_profile(ctx: &ProbeContext, entry: &Entry, now: i64) -> Result<Value, ProbeError> {
    let go_source = if entry.oauth.is_some() { "oauth" } else { "api" };
    let identity = match &entry.oauth {
        Some(o) => o.identity.clone(),
        None if !entry.api_key.is_empty() => go_api_identity(&entry.api_key),
        None => String::new(),
    };
    let key_identity = if identity.is_empty() { String::new() } else { hash_key(&["opencode", &identity]) };
    let cookie = entry.cookie.as_str();
    let started = Instant::now();
    let probed = with_deadline(ctx, PROFILE_TIMEOUT_MS, |ctx| {
        let web = WebContext::default();
        let go_web = if cookie.is_empty() { None } else { Some(probe_web_source("go", cookie, ctx, &web, now)?) };
        let zen = if cookie.is_empty() { None } else { Some(probe_web_source("zen", cookie, ctx, &web, now)?) };
        let go = match &entry.oauth {
            Some(o) => Some(fetch_go_oauth(ctx, o, now)?),
            None if !entry.api_key.is_empty() => Some(collect_go_api(ctx, &entry.api_key)?),
            None => None,
        };
        Ok((go_web, zen, go))
    });
    let timed_out = started.elapsed() >= Duration::from_millis(PROFILE_TIMEOUT_MS);
    let (go_web, zen, go) = match probed {
        Ok(result) if !timed_out => result,
        Err(error) if error.is_abort() || ctx.cancel.is_cancelled() => return Err(error),
        _ => {
            let account_key = if key_identity.is_empty() { cookie_account_key(cookie) } else { key_identity.clone() };
            let source = if !key_identity.is_empty() && cookie.is_empty() { go_source } else { "web" };
            return Ok(json!({
                "provider": "opencode", "accountKey": account_key, "accountName": entry.name,
                "accountLabel": entry.name, "planLabel": "", "source": source,
                "sourceDetail": COMPONENT_PROVENANCE_DETAIL, "status": "unavailable",
                "updatedAt": iso_ms(now as f64), "windows": [], "balanceUsd": null
            }));
        }
    };
    let (mut windows, mut status, mut plan, mut source) = (Vec::new(), "notConfigured".to_string(), "", "web");
    let mut balance: Option<f64> = None;
    if let Some(g) = go.as_ref().filter(|g| g.status == "ok" && !g.windows.is_empty()) {
        windows = go_windows(g);
        status = "ok".into();
        plan = "Go";
        source = go_source;
    } else if let Some(g) = go_web.as_ref().filter(|g| g.status == "ok" && !g.windows.is_empty()) {
        windows = tag_windows(&g.windows, "web", "go");
        status = "ok".into();
        plan = "Go";
    }
    let (web_key, web_aliases, include_zen) = web_identity(go_web.as_ref(), zen.as_ref(), cookie);
    if let Some(z) = zen.as_ref().filter(|_| include_zen) {
        windows.extend(supplemental_zen_windows(&windows, z));
        status = "ok".into();
        if plan.is_empty() {
            plan = "Zen";
        }
        balance = z.balance_usd.filter(|b| b.is_finite());
        windows.extend(zen_balance_window(balance));
    }
    if status != "ok" {
        let pick = if let Some(g) = go.as_ref().filter(|g| remote_fail(&g.status)) {
            (g.status.clone(), go_source)
        } else if let Some(g) = go_web.as_ref().filter(|g| remote_fail(&g.status)) {
            (g.status.clone(), "web")
        } else if let Some(z) = zen.as_ref().filter(|z| remote_fail(&z.status)) {
            (z.status.clone(), "web")
        } else if let Some(g) = &go_web {
            (g.status.clone(), "web")
        } else if let Some(z) = &zen {
            (z.status.clone(), "web")
        } else if let Some(g) = &go {
            (g.status.clone(), go_source)
        } else {
            ("unauthorized".to_string(), if !key_identity.is_empty() && cookie.is_empty() { go_source } else { "web" })
        };
        status = pick.0;
        source = pick.1;
    }
    let mut account_key = if web_key.is_empty() { key_identity.clone() } else { web_key.clone() };
    if account_key.is_empty() && !cookie.is_empty() {
        account_key = cookie_account_key(cookie);
    }
    let bound_alias = if account_key == key_identity { String::new() } else { key_identity.clone() };
    let mut aliases = web_aliases;
    aliases.push(bound_alias);
    aliases.retain(|a| !a.is_empty());
    Ok(json!({
        "provider": "opencode", "accountKey": account_key, "webAccountKey": web_key, "accountKeyAliases": aliases,
        "accountName": entry.name, "accountLabel": entry.name, "planLabel": plan, "source": source,
        "sourceDetail": COMPONENT_PROVENANCE_DETAIL, "status": status, "updatedAt": iso_ms(now as f64),
        "windows": windows, "balanceUsd": balance
    }))
}

/// `finish(readings)`: retire the former detected account when OAuth goes
/// away, changes workspace or takes over.
fn finish(rows: Vec<Value>, options: &ProbeOptions, scoped: bool) -> Vec<Value> {
    if scoped {
        return rows;
    }
    let oauth_takes_over = rows.iter().any(|r| r["source"] == "oauth");
    let profiles = options.settings.get("opencodeProfiles").and_then(Value::as_object);
    let replaced_by_oauth = |old: &tm_core::limits::LimitProvider| {
        if !oauth_takes_over || !old.web_account_key.is_empty() {
            return false;
        }
        if old.source == "local" && old.account_name.is_empty() && old.account_key_aliases.is_empty() {
            return true;
        }
        if old.account_name != AMBIENT_ACCOUNT_NAME {
            return false;
        }
        let keys: Vec<String> = match old.source.as_str() {
            "api" => vec![old.account_key.clone()],
            "local" => old.account_key_aliases.clone(),
            _ => Vec::new(),
        };
        if keys.is_empty() {
            return false;
        }
        !profiles.into_iter().flatten().any(|(_, p)| {
            let saved = p.get("apiKey").and_then(Value::as_str).filter(|k| !k.is_empty()).map(go_api_identity);
            let pinned = (p.get("useAmbientKey") == Some(&Value::Bool(true)))
                .then(|| p.get("ambientKeyIdentity").and_then(Value::as_str).map(str::to_string))
                .flatten();
            [saved, pinned].into_iter().flatten().any(|id| keys.contains(&hash_key(&["opencode", &id])))
        })
    };
    let current: Vec<&str> = rows.iter().filter_map(|r| r["accountKey"].as_str()).collect();
    let retired: Vec<Value> = options
        .previous_limits
        .iter()
        .filter(|old| {
            old.provider == "opencode"
                && !old.account_key.is_empty()
                && !current.contains(&old.account_key.as_str())
                && (old.source == "oauth" || replaced_by_oauth(old))
        })
        .map(|old| json!({ "provider": "opencode", "accountKey": old.account_key, "removed": true }))
        .collect();
    let mut rows = rows;
    rows.extend(retired);
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use tm_core::limits::normalize_limit_provider;

    fn data_dir(name: &str, auth: Option<&str>) -> (PathBuf, Env) {
        let dir = std::env::temp_dir().join(format!("tm-opencode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("opencode")).unwrap();
        if let Some(a) = auth {
            std::fs::write(dir.join("opencode").join("auth.json"), a).unwrap();
        }
        let env: Env = [("XDG_DATA_HOME".to_string(), dir.display().to_string())].into_iter().collect();
        (dir, env)
    }

    fn key(name: &str, auth: Option<&str>, extra: &[(&str, &str)]) -> String {
        let (_d, mut env) = data_dir(name, auth);
        for (k, v) in extra {
            env.insert(k.to_string(), v.to_string());
        }
        read_go_credentials(&env).api_key
    }

    #[test]
    fn credential_sources() {
        assert_eq!(key("file", Some(r#"{"opencode-go":{"type":"api","key":"go-key-123"}}"#), &[]), "go-key-123");
        assert_eq!(key("zen", Some(r#"{"opencode":{"type":"api","key":"zen-key"}}"#), &[]), "");
        for (i, bad) in [
            "{not json",
            "null",
            r#"{"opencode-go":{"type":"oauth"}}"#,
            r#"{"opencode-go":{"key":"no-type"}}"#,
            r#"{"opencode-go":{"type":"API","key":"x"}}"#,
            r#"{"opencode-go":{"type":"api","key":12345}}"#,
        ]
        .iter()
        .enumerate()
        {
            assert_eq!(key(&format!("bad{i}"), Some(bad), &[]), "", "{bad}");
        }
        assert_eq!(key("none", None, &[]), "");
        let file = Some(r#"{"opencode-go":{"type":"api","key":"from-file"}}"#);
        assert_eq!(
            key("inline-untyped", None, &[("OPENCODE_AUTH_CONTENT", r#"{"opencode-go":{"key":"no-type-inline"}}"#)]),
            "no-type-inline"
        );
        assert_eq!(
            key("inline-oauth", None, &[("OPENCODE_AUTH_CONTENT", r#"{"opencode-go":{"type":"oauth","key":"x"}}"#)]),
            ""
        );
        assert_eq!(
            key(
                "inline-wins",
                file,
                &[("OPENCODE_AUTH_CONTENT", r#"{"opencode-go":{"type":"api","key":"from-inline"}}"#)]
            ),
            "from-inline"
        );
        assert_eq!(
            key("inline-restricted", file, &[("OPENCODE_AUTH_CONTENT", r#"{"opencode":{"type":"api","key":"zen"}}"#)]),
            ""
        );
        for (i, broken) in ["{not json", "   "].iter().enumerate() {
            assert_eq!(key(&format!("broken{i}"), file, &[("OPENCODE_AUTH_CONTENT", broken)]), "from-file");
        }
        assert_eq!(key("inline-null", file, &[("OPENCODE_AUTH_CONTENT", "null")]), "");
        assert_eq!(
            key(
                "override",
                file,
                &[
                    ("OPENCODE_AUTH_CONTENT", r#"{"opencode-go":{"type":"api","key":"i"}}"#),
                    ("TOKEN_MONITOR_OPENCODE_API_KEY", "from-setting")
                ]
            ),
            "from-setting"
        );
        assert_eq!(key("memory", file, &[("OPENCODE_DB", ":memory:")]), "");
    }

    #[test]
    fn credential_table() {
        let (dir, env) = data_dir("db", Some(r#"{"opencode-go":{"type":"api","key":"from-file"}}"#));
        let db = dir.join("opencode").join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE credential (id TEXT, integration_id TEXT, active INTEGER, time_created INTEGER, value TEXT);",
        )
        .unwrap();
        drop(conn);
        // An identified table without a Go credential is authoritative.
        assert_eq!(read_go_credentials(&env), GoCredentials::default());
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO credential VALUES ('c1', 'opencode', 1, 1, ?)",
            [r#"{"type":"oauth","access":"tok.abc","expires":0,"metadata":{"orgID":"org_1","accountID":"acc_1","server":"https://opencode.ai"}}"#],
        )
        .unwrap();
        drop(conn);
        let creds = read_go_credentials(&env);
        let oauth = creds.oauth.unwrap();
        assert_eq!(
            (oauth.org_id.as_str(), oauth.identity.as_str()),
            ("org_1", r#"go-oauth:["org_1","account","acc_1"]"#)
        );
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute(
            "INSERT INTO credential VALUES ('c2', 'opencode-go', 1, 2, ?)",
            [r#"{"type":"api","key":"db-key"}"#],
        )
        .unwrap();
        drop(conn);
        assert_eq!(read_go_credentials(&env).api_key, "db-key");
    }

    #[test]
    fn go_usage_parsing() {
        let live = json!({ "usage": {
            "rolling": { "status": "ok", "percent": 0, "resetsAt": "2026-08-13T15:11:49.412Z" },
            "weekly": { "status": "ok", "percent": 57, "resetsAt": "2026-08-17T00:00:00.412Z" },
            "monthly": { "status": "ok", "percent": 30, "resetsAt": "2026-09-01T00:00:00.000Z" } } });
        let w = parse_go_usage(&live);
        assert_eq!(
            w.iter().map(|w| w["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            vec!["session", "weekly", "monthly"]
        );
        assert_eq!(w[1]["resetsAt"], "2026-08-17T00:00:00.412Z");
        assert_eq!((w[1]["used"].clone(), w[1]["windowMinutes"].clone()), (Value::Null, json!(10080)));
        let limited = parse_go_usage(
            &json!({ "usage": { "rolling": { "status": "rate-limited" }, "weekly": { "status": "ok", "percent": 4 } } }),
        );
        assert_eq!(limited[0]["usedPercent"], 100.0);
        assert!(parse_go_usage(&json!({})).is_empty());
        assert!(parse_go_usage(&json!({ "usage": { "monthly": { "percent": 3 } } })).is_empty());
        assert_eq!(go_api_identity("a"), go_api_identity("a"));
        assert_ne!(go_api_identity("a"), go_api_identity("b"));
    }

    fn live_body() -> Value {
        json!({ "usage": { "rolling": { "percent": 10 }, "weekly": { "percent": 20 } } })
    }

    #[test]
    fn go_api_statuses() {
        for (status, body, expected, entitled) in [
            (401u16, json!({}), "unauthorized", None),
            (429, json!({}), "sourceRateLimited", None),
            (500, json!({}), "unavailable", None),
            (403, json!({ "error": { "type": "EntitlementError" } }), "notConfigured", Some(false)),
            (403, json!({ "error": { "type": "Forbidden" } }), "unavailable", None),
            (200, json!({ "nope": 1 }), "unavailable", None),
        ] {
            let t = FixtureTransport::new();
            t.respond_json(GO_USAGE_URL, status, &body);
            let ctx = ProbeContext::for_test(Env::new(), t.clone());
            let r = collect_go_api(&ctx, "go-key").unwrap();
            assert_eq!((r.status.as_str(), r.entitled), (expected, entitled));
            assert_eq!(r.identity, go_api_identity("go-key"));
            assert!(
                t.requests.lock().unwrap()[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer go-key")
            );
        }
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(collect_go_api(&ctx, "").unwrap().status, "notConfigured");
        assert_eq!(collect_go_api(&ctx, "k").unwrap().status, "unavailable");
    }

    #[test]
    fn single_and_multi_account_rows() {
        let t = FixtureTransport::new();
        t.respond_json(GO_USAGE_URL, 200, &live_body());
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let creds = GoCredentials { api_key: "ambient-key".into(), oauth: None };
        let rows = fetch_opencode_limits(&ProbeOptions::default(), &ctx, creds.clone(), 0).unwrap();
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.account_label.as_str()), ("ok", "api", "Go"));
        assert_eq!(p.account_name, AMBIENT_ACCOUNT_NAME);
        assert_eq!(p.account_key, hash_key(&["opencode", &go_api_identity("ambient-key")]));
        assert_eq!(p.windows[0].source.as_deref(), Some("web"));
        assert_eq!(p.windows[0].product_id.as_deref(), Some("go"));

        // A pinned profile claims the ambient key; a second profile makes it multi-account.
        let mut o = ProbeOptions::default();
        o.settings.insert("opencodeProfiles".into(), json!({
            "Work": { "enabled": true, "useAmbientKey": true, "ambientKeyIdentity": go_api_identity("ambient-key") },
            "Home": { "enabled": true, "apiKey": "home-key" },
            "Off": { "enabled": false, "apiKey": "off-key" }
        }));
        let rows = fetch_opencode_limits(&o, &ctx, creds.clone(), 0).unwrap();
        assert_eq!(rows.len(), 2);
        let names: Vec<&str> = rows.iter().map(|r| r["accountName"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["Work", "Home"]);
        assert_eq!(rows[0]["accountKey"], hash_key(&["opencode", &go_api_identity("ambient-key")]));
        assert_eq!(rows[0]["planLabel"], "Go");

        // Nothing configured.
        let rows = fetch_opencode_limits(&ProbeOptions::default(), &ctx, GoCredentials::default(), 0).unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
        // A stale key still names its account.
        let t = FixtureTransport::new();
        t.respond(GO_USAGE_URL, Ok(Response::new(401, vec![], b"{}".to_vec())));
        let ctx = ProbeContext::for_test(Env::new(), t);
        let rows = fetch_opencode_limits(&ProbeOptions::default(), &ctx, creds, 0).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["source"].as_str()), (Some("unauthorized"), Some("api")));
        assert_eq!(rows[0]["accountKey"], hash_key(&["opencode", &go_api_identity("ambient-key")]));
        assert!(declaration().validate().is_ok());
    }

    #[test]
    fn web_parsers() {
        assert_eq!(sanitize_cookie_header("Cookie: a=1;  b=2 ;"), "a=1; b=2");
        assert_eq!(sanitize_cookie_header("bare-token"), "auth=bare-token");
        assert_eq!(
            server_request_url(SUBSCRIPTION_SERVER_ID, Some(&json!(["wrk_1"])), "GET"),
            format!("{OPENCODE_SERVER_URL}?id={SUBSCRIPTION_SERVER_ID}&args=%5B%22wrk_1%22%5D")
        );
        assert_eq!(server_request_url(WORKSPACES_SERVER_ID, None, "POST"), OPENCODE_SERVER_URL);
        assert_eq!(parse_workspace_ids(r#"[{id:"wrk_A"},{id:"wrk_B"},{id:"wrk_A"}]"#), ["wrk_A", "wrk_B"]);
        assert_eq!(parse_workspace_ids(r#"{"list":[{"x":"wrk_J"}]}"#), ["wrk_J"]);
        let now = 1_000_000_000_000;
        let (w, bal) = parse_subscription(
            r#"{"rollingUsage":{"usagePercent":0.25,"resetInSec":60},"weeklyUsage":{"used":3,"limit":12},"balanceUSD":"4.5"}"#,
            now,
        );
        assert_eq!((w.len(), bal), (2, Some(4.5)));
        assert_eq!(w[0]["usedPercent"], 25.0);
        assert_eq!(w[1]["usedPercent"], 25.0);
        // text/javascript with unquoted keys falls back to regex.
        let (w, bal) = parse_subscription(
            "$R={rollingUsage:{usagePercent:12.34,resetInSec:30},weeklyUsage:{usagePercent:5,resetInSec:9},balanceUSD:7}",
            now,
        );
        assert_eq!((w.len(), bal), (2, Some(7.0)));
        assert_eq!(w[0]["usedPercent"], 12.3);
        assert_eq!(parse_subscription("null", now), (Vec::new(), None));
        let page = parse_go_page_usage(
            "x={rollingUsage:{usagePercent=40,resetInSec=100},weeklyUsage:{usagePercent:10,resetInSec:5},monthlyUsage:{usagePercent:2}}",
            now,
        );
        assert_eq!(
            page.iter().map(|w| w["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            ["session", "weekly", "monthly"]
        );
        assert!(parse_go_page_usage("{rollingUsage:{usagePercent:1}}", now).is_empty());
        assert_eq!(normalize_workspace_id("https://opencode.ai/workspace/wrk_X/billing").as_deref(), Some("wrk_X"));
        assert_eq!(normalize_workspace_id("https://evil.example/workspace/wrk_X"), None);
        let go = parse_console_go_status(&json!({ "access": { "endsAt": "2030-01-01T00:00:00Z", "meters": {
            "fiveHour": { "usedMicroCents": "250", "limitMicroCents": "1000", "resetsAt": "2030-01-01T05:00:00Z" },
            "month": { "usedMicroCents": 1, "limitMicroCents": 4 } } } }))
        .unwrap();
        assert_eq!(go.windows.len(), 2);
        assert_eq!(go.windows[1]["resetsAt"], "2030-01-01T00:00:00.000Z");
        assert_eq!(parse_console_go_status(&json!({ "access": null })).unwrap().entitled, Some(false));
        let bill = parse_console_billing_status(
            &json!({ "billingMode": "prepaid", "mode": "pay-as-you-go", "balanceMicroCents": "-150000000" }),
        )
        .unwrap();
        assert_eq!(bill.balance_usd, Some(-1.5));
        assert_eq!(
            parse_console_billing_status(&json!({ "billingMode": "seat", "mode": "invoiceable" })).unwrap().status,
            "notConfigured"
        );
    }

    #[test]
    fn legacy_cookie_reads_go_page_and_zen_balance() {
        let t = FixtureTransport::new();
        let ws_url = server_request_url(WORKSPACES_SERVER_ID, None, "GET");
        t.respond(&ws_url, Ok(Response::new(200, vec![], br#"[{id:"wrk_42"}]"#.to_vec())));
        t.respond(
            &format!("{OPENCODE_BASE_URL}/workspace/wrk_42/go"),
            Ok(Response::new(
                200,
                vec![],
                b"{rollingUsage:{usagePercent:40,resetInSec:100},weeklyUsage:{usagePercent:10,resetInSec:5}}".to_vec(),
            )),
        );
        let sub_url = server_request_url(SUBSCRIPTION_SERVER_ID, Some(&json!(["wrk_42"])), "GET");
        t.respond(&sub_url, Ok(Response::new(200, vec![], br#"{"balanceUSD":12.5}"#.to_vec())));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let mut o = ProbeOptions::default();
        o.settings.insert("opencodeCookie".into(), json!("auth=secret"));
        let rows = fetch_opencode_limits(&o, &ctx, GoCredentials::default(), 1_000_000_000_000).unwrap();
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.account_label.as_str()), ("ok", "web", "Go"));
        assert_eq!(p.account_key, hash_key(&["opencode", "workspace:wrk_42"]));
        assert_eq!(p.web_account_key, p.account_key);
        assert!(p.account_key_aliases.contains(&cookie_account_key("auth=secret")));
        assert_eq!(p.balance_usd, Some(12.5));
        let balance = p.windows.iter().find(|w| w.label == "Balance").unwrap();
        assert_eq!((balance.remaining, balance.product_id.as_deref()), (Some(12.5), Some("zen")));
        // The workspace list is resolved once per cookie and refresh.
        assert_eq!(t.requests.lock().unwrap().iter().filter(|r| r.url == ws_url).count(), 1);
        let req = t.requests.lock().unwrap()[0].clone();
        assert!(req.headers.iter().any(|(k, v)| k == "Cookie" && v == "auth=secret"));
        assert!(req.headers.iter().any(|(k, v)| k == "X-Server-Id" && v == WORKSPACES_SERVER_ID));
    }

    #[test]
    fn console_cookie_uses_the_console_api() {
        let t = FixtureTransport::new();
        t.respond_json(&format!("{OPENCODE_BASE_URL}/console/api/orgs"), 200, &json!([{ "id": "org_7" }]));
        t.respond_json(&format!("{OPENCODE_BASE_URL}/console/api/go/status"), 200, &json!({ "access": { "meters": {
            "fiveHour": { "usedMicroCents": 1, "limitMicroCents": 10 }, "week": { "usedMicroCents": 2, "limitMicroCents": 10 } } } }));
        t.respond_json(
            &format!("{OPENCODE_BASE_URL}/console/api/billing/status"),
            200,
            &json!({ "billingMode": "prepaid", "mode": "pay-as-you-go", "balanceMicroCents": "300000000" }),
        );
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let mut o = ProbeOptions::default();
        o.settings.insert("opencodeCookie".into(), json!("__Host-console_session=s"));
        let rows = fetch_opencode_limits(&o, &ctx, GoCredentials::default(), 0).unwrap();
        assert_eq!(rows[0]["accountKey"], hash_key(&["opencode", "workspace:org_7"]));
        assert_eq!(rows[0]["balanceUsd"], 3.0);
        let reqs = t.requests.lock().unwrap();
        assert_eq!(reqs.iter().filter(|r| r.url.ends_with("/orgs")).count(), 1);
        assert!(
            reqs.iter().any(
                |r| r.url.ends_with("/go/status") && r.headers.iter().any(|(k, v)| k == "x-org-id" && v == "org_7")
            )
        );
    }

    #[test]
    fn local_go_estimate_is_opt_in() {
        let (dir, env) = data_dir("ledger", None);
        let db = dir.join("opencode").join("opencode.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE message (id TEXT, time_created INTEGER, data TEXT);").unwrap();
        let now = parse_iso_ms("2026-07-15T12:00:00Z").unwrap();
        for (ago_ms, cost) in [(60_000_i64, 1.5), (2 * 3_600_000, 0.5), (3 * 86_400_000, 4.0)] {
            let data = json!({ "providerID": "opencode-go", "role": "assistant", "cost": cost, "time": { "created": now - ago_ms } });
            conn.execute("INSERT INTO message VALUES ('m', 0, ?1)", [data.to_string()]).unwrap();
        }
        conn.execute(
            "INSERT INTO message VALUES ('x', 0, ?1)",
            [json!({ "providerID": "other", "role": "assistant", "cost": 9 }).to_string()],
        )
        .unwrap();
        drop(conn);
        let local = collect_go_local(&env, now);
        assert_eq!(local.status, "ok");
        assert_eq!(local.windows[0]["used"], 2.0);
        assert_eq!(local.windows[0]["limit"], 12.0);
        assert_eq!(local.windows[2]["used"], 6.0);
        let ctx = ProbeContext::for_test(env, FixtureTransport::new());
        let off = fetch_opencode_limits(&ProbeOptions::default(), &ctx, GoCredentials::default(), now).unwrap();
        assert_eq!(off[0]["status"], "notConfigured");
        let mut o = ProbeOptions::default();
        o.settings.insert("opencodeLocalLimitsEnabled".into(), json!(true));
        let on = fetch_opencode_limits(&o, &ctx, GoCredentials::default(), now).unwrap();
        assert_eq!((on[0]["status"].as_str(), on[0]["source"].as_str()), (Some("ok"), Some("local")));
        assert_eq!(on[0]["windows"][0]["source"], "local");
        assert_eq!(
            month_bounds_ms(
                parse_iso_ms("2026-03-10T00:00:00Z").unwrap(),
                Some(parse_iso_ms("2026-01-31T08:00:00Z").unwrap())
            ),
            (parse_iso_ms("2026-02-28T08:00:00Z").unwrap(), parse_iso_ms("2026-03-31T08:00:00Z").unwrap())
        );
        assert_eq!(
            week_start_ms(parse_iso_ms("2026-07-15T12:00:00Z").unwrap()),
            parse_iso_ms("2026-07-13T00:00:00Z").unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn oauth_lane_and_retirement() {
        let t = FixtureTransport::new();
        t.respond_json(GO_USAGE_URL, 200, &live_body());
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let oauth = GoOAuth {
            access: "tok".into(),
            expires: None,
            org_id: "org_1".into(),
            identity: "go-oauth:[\"org_1\",\"account\",\"a\"]".into(),
        };
        let o = ProbeOptions { previous_limits: vec![
            normalize_limit_provider(&json!({ "provider": "opencode", "accountKey": "old-oauth", "source": "oauth", "status": "ok" })).unwrap(),
            normalize_limit_provider(&json!({ "provider": "opencode", "accountKey": "old-local", "source": "local", "status": "ok" })).unwrap(),
            normalize_limit_provider(&json!({ "provider": "opencode", "accountKey": "saved", "source": "api", "accountName": "Mine", "status": "ok" })).unwrap(),
        ], ..Default::default() };
        let rows =
            fetch_opencode_limits(&o, &ctx, GoCredentials { api_key: String::new(), oauth: Some(oauth.clone()) }, 0)
                .unwrap();
        assert_eq!((rows[0]["source"].as_str(), rows[0]["status"].as_str()), (Some("oauth"), Some("ok")));
        assert!(t.requests.lock().unwrap()[0].headers.iter().any(|(k, v)| k == "x-opencode-org-id" && v == "org_1"));
        let retired: Vec<&str> = rows[1..].iter().map(|r| r["accountKey"].as_str().unwrap()).collect();
        assert_eq!(retired, vec!["old-oauth", "old-local"]);
        // An expired login is unauthorized without a request.
        let t = FixtureTransport::new();
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let expired = GoOAuth { expires: Some(1.0), ..oauth };
        assert_eq!(fetch_go_oauth(&ctx, &expired, 10).unwrap().status, "unauthorized");
        assert!(t.requests.lock().unwrap().is_empty());
        assert_eq!(cookie_account_key(""), "");
    }
}
