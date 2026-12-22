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
//! Not ported yet: the opencode.ai web-session lanes (`web.js`,
//! `console.js`: Go page / Zen balance via cookies and TanStack server
//! functions) — a cookie credential is ignored, so a cookie-only account
//! reads `notConfigured`; the device-local Go spend estimate from the usage
//! ledger (`goLimits.js`, opt-in `opencodeLocalLimitsEnabled`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms, sha256_hex};

use super::group_b_util::{clean_secret, clean_secret_str, iso_ms, read_text_file, url_parts};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::Request;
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
// Accounts (`limits.js`, `profiles.js`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Entry {
    name: String,
    api_key: String,
    oauth: Option<GoOAuth>,
    ambient: bool,
}

fn ambient_key_for(profile: &Value, ambient_key: &str, ambient_identity: &str) -> String {
    if profile.get("useAmbientKey") != Some(&Value::Bool(true)) || ambient_key.is_empty() {
        return String::new();
    }
    match profile.get("ambientKeyIdentity").and_then(Value::as_str) {
        Some(pin) if !pin.is_empty() && pin == ambient_identity => ambient_key.to_string(),
        _ => String::new(),
    }
}

fn ambient_key_claimed(profiles: Option<&Map<String, Value>>, ambient_key: &str, ambient_identity: &str) -> bool {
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
            if !api_key.is_empty() {
                entries.push(Entry { name: name.clone(), api_key, ..Default::default() });
            }
        }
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
        let go_source = if primary.oauth.is_some() { "oauth" } else { "api" };
        let go = match &primary.oauth {
            Some(oauth) => fetch_go_oauth(ctx, oauth, now)?,
            None => collect_go_api(ctx, &primary.api_key)?,
        };
        let mut windows = Vec::new();
        let mut status = "notConfigured".to_string();
        let mut source = if primary.oauth.is_some() { "oauth" } else { "local" }.to_string();
        let mut account_label = String::new();
        let mut account_key = String::new();
        if go.status == "ok" && !go.windows.is_empty() {
            windows = go_windows(&go);
            status = "ok".into();
            source = go_source.into();
            account_label = "Go".into();
            account_key = hash_key(&["opencode", if go.identity.is_empty() { "go-api" } else { &go.identity }]);
        } else if remote_fail(&go.status) {
            status = go.status.clone();
            source = go_source.into();
        }
        if account_key.is_empty() && !go.identity.is_empty() {
            account_key = hash_key(&["opencode", &go.identity]);
        }
        let api_alias = if go.identity.is_empty() { Vec::new() } else { vec![hash_key(&["opencode", &go.identity])] };
        vec![json!({
            "provider": "opencode", "accountName": primary.name, "accountKey": account_key, "webAccountKey": "",
            "accountKeyAliases": api_alias, "accountLabel": account_label, "source": source,
            "sourceDetail": COMPONENT_PROVENANCE_DETAIL, "status": status, "updatedAt": updated_at,
            "windows": windows, "balanceUsd": null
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

/// `fetchOpenCodeProfile` for an account with a Go credential.
fn fetch_profile(ctx: &ProbeContext, entry: &Entry, now: i64) -> Result<Value, ProbeError> {
    let go_source = if entry.oauth.is_some() { "oauth" } else { "api" };
    let identity = match &entry.oauth {
        Some(o) => o.identity.clone(),
        None if !entry.api_key.is_empty() => go_api_identity(&entry.api_key),
        None => String::new(),
    };
    let key_identity = if identity.is_empty() { String::new() } else { hash_key(&["opencode", &identity]) };
    let go = match &entry.oauth {
        Some(o) => Some(fetch_go_oauth(ctx, o, now)?),
        None if !entry.api_key.is_empty() => Some(collect_go_api(ctx, &entry.api_key)?),
        None => None,
    };
    let (mut windows, mut status, mut plan, mut source) = (Vec::new(), "notConfigured".to_string(), "", "web");
    if let Some(g) = go.as_ref().filter(|g| g.status == "ok" && !g.windows.is_empty()) {
        windows = go_windows(g);
        status = "ok".into();
        plan = "Go";
        source = go_source;
    }
    if status != "ok" {
        match &go {
            Some(g) => {
                status = g.status.clone();
                source = go_source;
            }
            None => {
                status = "unauthorized".into();
                source = if !key_identity.is_empty() { go_source } else { "web" };
            }
        }
    }
    Ok(json!({
        "provider": "opencode", "accountKey": key_identity, "webAccountKey": "", "accountKeyAliases": [],
        "accountName": entry.name, "accountLabel": entry.name, "planLabel": plan, "source": source,
        "sourceDetail": COMPONENT_PROVENANCE_DETAIL, "status": status, "updatedAt": iso_ms(now as f64),
        "windows": windows, "balanceUsd": null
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
