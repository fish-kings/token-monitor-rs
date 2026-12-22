//! WorkBuddy limits (upstream `src/shared/providers/workbuddy/limits.js`,
//! the desktop-session reader `src/electron/providers/workbuddy/localAuth.js`
//! and the WorkBuddy lanes of `src/electron/runtimeConfig.js`).
//!
//! Lanes: an explicit access token (settings or env, headless use), else the
//! WorkBuddy desktop app's own sign-in file (`workbuddy-desktop[-ai].info`,
//! macOS/Windows), read-only, re-read around every billing request. The
//! OAuth-managed accounts lane needs the login flow and its credential
//! resolver, which are out of scope here.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{Local, TimeZone};
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};

use super::group_c_util::{clean_secret, clean_secret_value, clean_text, home, num, pick_env};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::credentials::sources::read_json_credential_file;
use crate::error::ProbeError;
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const WORKBUDDY_DEFAULT_ENDPOINT: &str = "https://copilot.tencent.com";
pub const WORKBUDDY_AI_ENDPOINT: &str = "https://www.workbuddy.ai";
pub const WORKBUDDY_PERSONAL_PATH: &str = "/v2/billing/meter/get-user-resource";
pub const WORKBUDDY_ENTERPRISE_PATH: &str = "/v2/billing/meter/get-enterprise-user-usage";
const WORKBUDDY_PRODUCT_CODE: &str = "p_tcaca";
const WORKBUDDY_PERSONAL_RANGE_MS: i64 = 101 * 365 * 24 * 60 * 60 * 1000;
const SESSION_REASON_ENCRYPTED: &str = "encrypted";
pub const WORKBUDDY_SESSION_ENCRYPTED_ACTION: &str = "appSessionEncrypted";
const AUTH_FILE_NAME: &str = "workbuddy-desktop.info";
const AI_AUTH_FILE_NAME: &str = "workbuddy-desktop-ai.info";
const LOGOUT_MARKER_SUFFIX: &str = ".logged-out";
const AUTH_FILE_MAX_BYTES: u64 = 1024 * 1024;
const SESSION_EXPIRY_SKEW_MS: i64 = 30 * 1000;
const ENCRYPTED_FIELD_MARKER: &str = "$wbEncrypted";

/// The WorkBuddy provider.
pub struct WorkbuddyLimits {
    /// Overrides the desktop app's auth directory (tests).
    auth_directory: Option<PathBuf>,
}

impl Default for WorkbuddyLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl WorkbuddyLimits {
    pub fn new() -> Self {
        WorkbuddyLimits { auth_directory: None }
    }

    /// A provider reading the desktop session from `dir` (tests).
    pub fn with_auth_directory(dir: PathBuf) -> Self {
        WorkbuddyLimits { auth_directory: Some(dir) }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "workbuddy",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["workbuddy"],
                },
                AccountSource {
                    id: "local",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Complement,
                    products: &["workbuddy"],
                },
            ],
        );
        let hidden = |f: AccountField| AccountField { config: false, ..f };
        decl.fields = vec![
            AccountField { kind: FieldKind::Managed, ..AccountField::credential("workbuddyManagedAccounts") },
            hidden(AccountField::credential("workbuddyAccessToken")),
            hidden(AccountField::setting("workbuddyUserId")),
            hidden(AccountField::setting("workbuddyEnterpriseId")),
            hidden(AccountField::setting("workbuddyLocale")),
            hidden(AccountField::setting("workbuddyDomain")),
            hidden(AccountField::setting("workbuddyDepartmentInfo")),
        ];
        decl.account_slots = true;
        decl.account_slot_owner = true;
        decl
    })
}

impl LimitsProvider for WorkbuddyLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let local = LocalAuth::new(&ctx.env, self.auth_directory.clone());
        fetch_workbuddy_limits(options, ctx, &local, now_ms())
    }

    fn preserve_transient_metadata(&self) -> bool {
        true
    }
}

// ---------------------------------------------------------------------------
// Identity and parsing (shared limits.js)
// ---------------------------------------------------------------------------

/// `workbuddyAccountKey(token, userId, enterpriseId, identity, realm)`.
pub fn workbuddy_account_key(token: &str, user_id: &str, enterprise_id: &str, identity: &str, realm: &str) -> String {
    let prefix = if realm == "ai" { "ai:" } else { "" };
    if !enterprise_id.is_empty() && !user_id.is_empty() {
        return hash_key(&["workbuddy", &format!("{prefix}enterprise:{enterprise_id}:{user_id}")]);
    }
    if !user_id.is_empty() {
        return hash_key(&["workbuddy", &format!("{prefix}user:{user_id}")]);
    }
    if !identity.is_empty() {
        return hash_key(&["workbuddy", &format!("{prefix}account:{identity}")]);
    }
    let tail = if token.is_empty() { "local-app".to_string() } else { format!("token:{token}") };
    hash_key(&["workbuddy", &format!("{prefix}{tail}")])
}

/// The object form: `{ userId, enterpriseId, realm }`.
fn account_object_key(user_id: &str, enterprise_id: &str, realm: &str) -> String {
    workbuddy_account_key("", &clean_secret(user_id), &clean_secret(enterprise_id), "", realm)
}

/// `workbuddyBillingPaths`.
pub fn workbuddy_billing_paths(realm: &str, enterprise: bool) -> Vec<&'static str> {
    let path = if enterprise { WORKBUDDY_ENTERPRISE_PATH } else { WORKBUDDY_PERSONAL_PATH };
    if realm == "ai" { vec![&path[3..], path] } else { vec![path] }
}

/// `workbuddyDomainMatchesRealm`.
pub fn workbuddy_domain_matches_realm(domain: &str, realm: &str) -> bool {
    let value = clean_secret(domain).to_lowercase();
    if value.is_empty() {
        return true;
    }
    let ai = value == "www.workbuddy.ai" || value == "workbuddy.ai";
    let international =
        ai || value.ends_with(".workbuddy.ai") || value == "codebuddy.ai" || value.ends_with(".codebuddy.ai");
    if realm == "ai" { ai } else { realm == "cn" && !international }
}

/// WorkBuddy's `toIso`: numeric strings are milliseconds.
fn to_iso(value: Option<&Value>) -> Value {
    let ms = match value {
        None | Some(Value::Null) => return Value::Null,
        Some(Value::String(s)) if s.is_empty() => return Value::Null,
        Some(Value::Number(n)) => n.as_f64().map(|v| v as i64),
        Some(Value::String(s)) if !s.trim().is_empty() && s.trim().bytes().all(|b| b.is_ascii_digit()) => {
            s.trim().parse::<i64>().ok()
        }
        Some(Value::String(s)) => parse_iso_ms(s),
        _ => None,
    };
    ms.map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
}

fn pick_value<'a>(source: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    if !source.is_object() {
        return None;
    }
    keys.iter().filter_map(|k| source.get(*k)).find(|v| !v.is_null() && v.as_str() != Some(""))
}

fn account_identity(source: &Value) -> String {
    tm_core::limits::util::text(pick_value(
        source,
        &["AccountId", "accountId", "UserId", "userId", "Uid", "uid", "TenantId", "tenantId"],
    ))
}

/// A parsed usage reading.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkbuddyUsage {
    pub remaining: Option<f64>,
    pub account_id: String,
    pub window: Option<Value>,
}

/// `parsePersonalUsage`: the sum of the active resource packages.
pub fn parse_personal_usage(body: &Value) -> Result<WorkbuddyUsage, ProbeError> {
    const PATHS: &[&[&str]] = &[
        &["data", "Accounts"],
        &["data", "data", "Accounts"],
        &["Accounts"],
        &["data", "Response", "Data", "Accounts"],
        &["data", "data", "Response", "Data", "Accounts"],
        &["Response", "Data", "Accounts"],
        &["data", "response", "data", "accounts"],
        &["response", "data", "accounts"],
    ];
    let resources = PATHS
        .iter()
        .find_map(|path| path.iter().try_fold(body, |v, k| v.get(*k)).and_then(Value::as_array))
        .ok_or_else(|| ProbeError::parse("WorkBuddy personal billing response has no Accounts array"))?;
    let (mut used, mut limit, mut remaining) = (0.0, 0.0, 0.0);
    let (mut valid, mut candidates) = (0, 0);
    let account_id = resources.iter().map(account_identity).find(|s| !s.is_empty()).unwrap_or_default();
    for resource in resources {
        if !resource.is_object() {
            candidates += 1;
            continue;
        }
        let status = num(pick_value(resource, &["Status", "status"]));
        if status.is_some_and(|s| s != 0.0) {
            continue;
        }
        candidates += 1;
        let total = num(pick_value(resource, &["CycleCapacitySizePrecise", "cycleCapacitySizePrecise"]));
        let left = num(pick_value(resource, &["CycleCapacityRemainPrecise", "cycleCapacityRemainPrecise"]));
        let (Some(total), Some(left)) = (total, left) else { continue };
        if total < 0.0 || left < 0.0 {
            continue;
        }
        let safe_remaining = total.min(left);
        let reported = num(pick_value(resource, &["CycleCapacityUsedPrecise", "cycleCapacityUsedPrecise"]));
        let safe_used = match reported {
            None => (total - safe_remaining).max(0.0),
            Some(u) => total.min(u.max(0.0)),
        };
        limit += total;
        remaining += safe_remaining;
        used += safe_used;
        valid += 1;
    }
    if candidates > valid {
        return Err(ProbeError::parse(
            "WorkBuddy personal billing response contains unusable active resource packages",
        ));
    }
    if valid == 0 {
        return Ok(WorkbuddyUsage { remaining: Some(0.0), account_id, window: None });
    }
    let used_percent = (limit > 0.0).then(|| used / limit * 100.0);
    Ok(WorkbuddyUsage {
        remaining: Some(remaining),
        account_id,
        window: Some(json!({
            "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS",
            "used": used, "limit": limit, "remaining": remaining, "usedPercent": used_percent,
            "resetsAt": null, "showMeter": used_percent.is_some()
        })),
    })
}

/// `parseEnterpriseUsage`.
pub fn parse_enterprise_usage(body: &Value) -> Result<WorkbuddyUsage, ProbeError> {
    let usage = [body.pointer("/data/data"), body.get("data"), body.get("Data"), Some(body)]
        .into_iter()
        .flatten()
        .find(|v| v.is_object())
        .cloned()
        .unwrap_or(Value::Null);
    let limit = num(pick_value(&usage, &["limitNum", "limit_num"]))
        .ok_or_else(|| ProbeError::parse("WorkBuddy enterprise billing response has no limitNum"))?;
    if limit < 0.0 && limit != -1.0 {
        return Err(ProbeError::parse("WorkBuddy enterprise billing response has an invalid limitNum"));
    }
    let used = num(pick_value(&usage, &["credit", "used", "usedNum", "used_num"]))
        .ok_or_else(|| ProbeError::parse("WorkBuddy enterprise billing response has no usage value"))?;
    if used < 0.0 {
        return Err(ProbeError::parse("WorkBuddy enterprise billing response has an invalid usage value"));
    }
    let resets_at = to_iso(pick_value(&usage, &["cycleResetTime", "cycle_reset_time"]));
    let account_id = account_identity(&usage);
    if limit == -1.0 {
        return Ok(WorkbuddyUsage {
            remaining: None,
            account_id,
            window: Some(json!({
                "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS",
                "used": used, "detail": "unlimited", "resetsAt": resets_at, "showMeter": false
            })),
        });
    }
    let safe_limit = limit.max(0.0);
    let remaining = (safe_limit - used).max(0.0);
    Ok(WorkbuddyUsage {
        remaining: Some(remaining),
        account_id,
        window: Some(json!({
            "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS",
            "used": used, "limit": safe_limit, "remaining": remaining,
            "usedPercent": if safe_limit > 0.0 { json!(used / safe_limit * 100.0) } else { Value::Null },
            "resetsAt": resets_at, "showMeter": safe_limit > 0.0
        })),
    })
}

fn status_for_code(code: f64) -> &'static str {
    if code == 401.0 || code == 403.0 {
        "unauthorized"
    } else if code == 429.0 {
        "sourceRateLimited"
    } else if code >= 500.0 || code == 408.0 {
        "unavailable"
    } else {
        "error"
    }
}

/// A billing failure: `httpError`/`applicationError`/auth errors.
#[derive(Debug, Clone)]
struct Failure {
    status: String,
    http_status: Option<u16>,
    abort: bool,
}

impl Failure {
    fn status(status: &str) -> Self {
        Failure { status: status.into(), http_status: None, abort: false }
    }
}

impl From<ProbeError> for Failure {
    fn from(e: ProbeError) -> Self {
        Failure { abort: e.is_abort(), ..Failure::status(&e.attempt_status()) }
    }
}

fn workbuddy_status(f: &Failure) -> &str {
    match f.status.as_str() {
        s @ ("notConfigured" | "unauthorized" | "sourceRateLimited" | "unavailable" | "error") => s,
        _ => "unavailable",
    }
}

// ---------------------------------------------------------------------------
// Desktop session (electron localAuth.js)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
struct Session {
    access_token: String,
    realm: String,
    account_key: String,
    account_name: String,
    user_id: String,
    enterprise_id: String,
    department_info: String,
    domain: String,
    account_type: String,
    expired: bool,
}

#[derive(Debug, Clone, Default)]
struct SessionRead {
    session: Option<Session>,
    reason: String,
    metadata: Map<String, Value>,
    canonical: bool,
}

fn safe_account_name(account: &Value) -> String {
    let name = ["name", "nickname", "displayName"]
        .iter()
        .map(|k| clean_text(account.get(*k)))
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    name.chars().filter(|c| !((*c as u32) < 0x20 || *c as u32 == 0x7f)).take(160).collect()
}

fn account_type_of(account: &Value) -> String {
    let t = [clean_text(account.get("accountType")), clean_text(account.get("type"))]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or_default();
    if t.is_empty() { "personal".into() } else { t }
}

/// `inspectStoredSession`.
fn inspect_stored_session(value: &Value, now: i64, realm: &str) -> (Option<Session>, &'static str) {
    if !value.is_object() {
        return (None, "malformed");
    }
    let auth = value.get("auth").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    let account = value.get("account").filter(|v| v.is_object()).cloned().unwrap_or(json!({}));
    if auth.get("accessToken").and_then(Value::as_object).is_some_and(|o| o.contains_key(ENCRYPTED_FIELD_MARKER)) {
        return (None, "encrypted");
    }
    let access_token = clean_text(auth.get("accessToken"));
    let user_id = clean_text(account.get("uid"));
    let domain = clean_text(auth.get("domain"));
    if access_token.is_empty() || user_id.is_empty() || !workbuddy_domain_matches_realm(&domain, realm) {
        return (None, "incomplete");
    }
    let expires_at = num(auth.get("expiresAt"));
    let enterprise_id = clean_text(account.get("enterpriseId"));
    let session = Session {
        access_token,
        realm: realm.into(),
        account_key: account_object_key(&user_id, &enterprise_id, realm),
        account_name: safe_account_name(&account),
        department_info: clean_text(account.get("departmentFullName")),
        domain,
        account_type: account_type_of(&account),
        expired: expires_at.is_some_and(|e| e <= (now + SESSION_EXPIRY_SKEW_MS) as f64),
        user_id,
        enterprise_id,
    };
    (Some(session), "")
}

fn stored_session_metadata(document: &Value, realm: &str) -> Map<String, Value> {
    let account = document.get("account").cloned().unwrap_or(Value::Null);
    let domain = clean_text(document.pointer("/auth/domain"));
    if !workbuddy_domain_matches_realm(&domain, realm) {
        return Map::new();
    }
    let user_id = clean_text(account.get("uid"));
    let enterprise_id = clean_text(account.get("enterpriseId"));
    let key = if user_id.is_empty() { String::new() } else { account_object_key(&user_id, &enterprise_id, realm) };
    json!({
        "realm": realm, "userId": user_id, "enterpriseId": enterprise_id, "domain": domain,
        "departmentInfo": clean_text(account.get("departmentFullName")),
        "accountType": account_type_of(&account), "accountName": safe_account_name(&account), "accountKey": key
    })
    .as_object()
    .cloned()
    .unwrap_or_default()
}

fn session_info(session: Option<&Session>, reason: &str, realm: &str) -> Map<String, Value> {
    let value = match session {
        None => {
            let mut v = json!({
                "authenticated": false, "realm": realm, "accountKey": "", "accountName": "", "userId": "",
                "enterpriseId": "", "departmentInfo": "", "domain": "", "accountType": ""
            });
            if !reason.is_empty() {
                v["reason"] = json!(reason);
            }
            v
        }
        Some(s) => json!({
            "authenticated": true, "realm": s.realm, "accountKey": s.account_key, "accountName": s.account_name,
            "userId": s.user_id, "enterpriseId": s.enterprise_id, "departmentInfo": s.department_info,
            "domain": s.domain, "accountType": s.account_type
        }),
    };
    value.as_object().cloned().unwrap_or_default()
}

/// The desktop app's local sign-in state (`createWorkbuddyLocalAuth`).
struct LocalAuth {
    supported: bool,
    directories: Vec<PathBuf>,
}

impl LocalAuth {
    fn new(env: &Env, override_dir: Option<PathBuf>) -> Self {
        let supported = cfg!(target_os = "macos") || cfg!(windows);
        let directories = if let Some(dir) = override_dir {
            vec![dir]
        } else if !supported {
            Vec::new()
        } else {
            auth_directories(env)
        };
        LocalAuth { supported: supported || !directories.is_empty(), directories }
    }

    fn read_file(path: &Path, now: i64, realm: &str) -> SessionRead {
        let absent = SessionRead { reason: "absent".into(), ..Default::default() };
        if marker(path).exists() {
            return absent;
        }
        let parsed = read_json_credential_file(path, "WorkBuddy app authentication file", Some(AUTH_FILE_MAX_BYTES))
            .ok()
            .flatten()
            .map(|doc| doc.into_inner());
        match parsed {
            Some(document) => {
                let (session, reason) = inspect_stored_session(&document, now, realm);
                SessionRead {
                    session,
                    reason: reason.into(),
                    metadata: stored_session_metadata(&document, realm),
                    canonical: false,
                }
            }
            None if path.exists() => SessionRead { reason: "malformed".into(), ..Default::default() },
            None => absent,
        }
    }

    /// `locateSession(realm)`.
    fn locate(&self, realm: &str, now: i64) -> SessionRead {
        if !self.supported {
            return SessionRead { reason: "unsupported".into(), ..Default::default() };
        }
        for dir in &self.directories {
            let file = dir.join(if realm == "ai" { AI_AUTH_FILE_NAME } else { AUTH_FILE_NAME });
            if !(file.exists() || marker(&file).exists()) {
                continue;
            }
            return SessionRead { canonical: true, ..Self::read_file(&file, now, realm) };
        }
        SessionRead { reason: "absent".into(), ..Default::default() }
    }

    fn info_for(read: &SessionRead, realm: &str, include_metadata: bool) -> Map<String, Value> {
        if let Some(s) = read.session.as_ref().filter(|s| !s.expired) {
            return session_info(Some(s), "", realm);
        }
        let reason = if read.session.as_ref().is_some_and(|s| s.expired) { "expired" } else { read.reason.as_str() };
        let mut info = session_info(None, reason, realm);
        if include_metadata {
            info.extend(read.metadata.clone());
        }
        info
    }

    /// `getSessionInfo`.
    fn session_info(&self, now: i64) -> Map<String, Value> {
        let cn = self.locate("cn", now);
        if cn.session.as_ref().is_some_and(|s| !s.expired) {
            return Self::info_for(&cn, "cn", false);
        }
        let ai = self.locate("ai", now);
        if ai.canonical { Self::info_for(&ai, "ai", false) } else { Self::info_for(&cn, "cn", false) }
    }

    /// `getSessionInfos`.
    fn session_infos(&self, now: i64) -> Vec<Map<String, Value>> {
        let results: Vec<(&str, SessionRead)> = ["cn", "ai"].into_iter().map(|r| (r, self.locate(r, now))).collect();
        let present: Vec<&(&str, SessionRead)> = results.iter().filter(|(_, r)| r.canonical).collect();
        let chosen: Vec<&(&str, SessionRead)> =
            if present.is_empty() { results.iter().take(1).collect() } else { present };
        chosen.into_iter().map(|(realm, read)| Self::info_for(read, realm, true)).collect()
    }
}

fn marker(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}{LOGOUT_MARKER_SUFFIX}", path.display()))
}

/// `authDirectoriesForPlatform`.
fn auth_directories(env: &Env) -> Vec<PathBuf> {
    let Some(home) = home(env) else { return Vec::new() };
    let tail = Path::new("CodeBuddyExtension").join("Data").join("Public").join("auth");
    if cfg!(target_os = "macos") {
        return vec![home.join("Library").join("Application Support").join(tail)];
    }
    if cfg!(windows) {
        let local = env
            .get("LOCALAPPDATA")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.join("AppData").join("Local"));
        let roaming = env
            .get("APPDATA")
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.join("AppData").join("Roaming"));
        let mut roots = vec![local];
        if !roots.contains(&roaming) {
            roots.push(roaming);
        }
        return roots.into_iter().map(|r| r.join(&tail)).collect();
    }
    Vec::new()
}

fn ascii_printable(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| (0x20..=0x7e).contains(&b))
}

fn info_text(info: &Map<String, Value>, key: &str) -> String {
    clean_text(info.get(key))
}

/// `matchesExpectedSession`.
fn matches_expected(expected: &Map<String, Value>, session: &Session) -> bool {
    let actual = session_info(Some(session), "", &session.realm);
    if expected.get("authenticated") != Some(&json!(true)) {
        return false;
    }
    let realm = info_text(expected, "realm");
    if (if realm.is_empty() { "cn".to_string() } else { realm }) != session.realm {
        return false;
    }
    let key = info_text(expected, "accountKey");
    if !key.is_empty() && key != session.account_key {
        return false;
    }
    ["userId", "enterpriseId", "departmentInfo", "domain", "accountType"]
        .iter()
        .all(|f| info_text(expected, f) == info_text(&actual, f))
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

/// The resolved config (`limitsConfigFromSettings`' WorkBuddy lanes).
struct Config {
    token: String,
    user_id: String,
    enterprise_id: String,
    domain: String,
    department_info: String,
    locale: String,
    realm: String,
    account_type: String,
    session_reason: String,
    desktop_supported: bool,
    desktop_enabled: bool,
    local_sessions: Vec<Map<String, Value>>,
}

fn first_setting(settings: &Map<String, Value>, env: &Env, key: &str, names: &[&str]) -> String {
    let explicit = clean_secret_value(settings.get(key));
    if explicit.is_empty() { pick_env(env, names) } else { explicit }
}

/// `workbuddyAccessToken`.
pub fn workbuddy_access_token(env: &Env, settings: &Map<String, Value>) -> String {
    let raw = first_setting(
        settings,
        env,
        "workbuddyAccessToken",
        &["TOKEN_MONITOR_WORKBUDDY_ACCESS_TOKEN", "WORKBUDDY_ACCESS_TOKEN"],
    );
    let mut t = raw.as_str();
    if t.get(..13).is_some_and(|p| p.eq_ignore_ascii_case("authorization")) && t[13..].trim_start().starts_with(':') {
        t = t[13..].trim_start()[1..].trim_start();
    }
    if t.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("bearer")) && t[6..].starts_with(char::is_whitespace) {
        t = t[6..].trim_start();
    }
    t.trim().to_string()
}

fn config(options: &ProbeOptions, env: &Env, local: &LocalAuth, now: i64) -> Config {
    let s = &options.settings;
    let desktop_supported = local.supported;
    let desktop_enabled = desktop_supported;
    let single = if desktop_enabled { local.session_info(now) } else { Map::new() };
    let lane = |key: &str, names: &[&str], local_key: &str| {
        let v = first_setting(s, env, key, names);
        if v.is_empty() && desktop_enabled { info_text(&single, local_key) } else { v }
    };
    let locale = first_setting(s, env, "workbuddyLocale", &["TOKEN_MONITOR_WORKBUDDY_LOCALE", "WORKBUDDY_LOCALE"])
        .to_lowercase();
    let realm = info_text(&single, "realm");
    Config {
        token: workbuddy_access_token(env, s),
        user_id: lane("workbuddyUserId", &["TOKEN_MONITOR_WORKBUDDY_USER_ID", "WORKBUDDY_USER_ID"], "userId"),
        enterprise_id: lane(
            "workbuddyEnterpriseId",
            &["TOKEN_MONITOR_WORKBUDDY_ENTERPRISE_ID", "WORKBUDDY_ENTERPRISE_ID"],
            "enterpriseId",
        ),
        domain: lane("workbuddyDomain", &["TOKEN_MONITOR_WORKBUDDY_DOMAIN", "WORKBUDDY_DOMAIN"], "domain"),
        department_info: lane(
            "workbuddyDepartmentInfo",
            &["TOKEN_MONITOR_WORKBUDDY_DEPARTMENT_INFO", "WORKBUDDY_DEPARTMENT_INFO"],
            "departmentInfo",
        ),
        locale: if locale.starts_with("en") {
            "en".into()
        } else if locale.starts_with("zh") {
            "zh".into()
        } else {
            String::new()
        },
        realm: if realm.is_empty() { "cn".into() } else { realm },
        account_type: info_text(&single, "accountType"),
        session_reason: info_text(&single, "reason"),
        desktop_supported,
        desktop_enabled,
        local_sessions: if desktop_enabled { local.session_infos(now) } else { Vec::new() },
    }
}

fn format_local(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default()
}

fn base_headers() -> Vec<(String, String)> {
    vec![("Accept".into(), "application/json".into()), ("Content-Type".into(), "application/json".into())]
}

/// `requestHeaders(token, userId, enterpriseId, locale, domain, departmentInfo)`.
fn request_headers(
    token: &str,
    user_id: &str,
    enterprise_id: &str,
    locale: &str,
    domain: &str,
    department: &str,
) -> Vec<(String, String)> {
    let mut h = base_headers();
    let mut push = |k: &str, v: &str| h.push((k.to_string(), v.to_string()));
    if !token.is_empty() {
        push("Authorization", &format!("Bearer {token}"));
    }
    if !user_id.is_empty() {
        push("X-User-Id", user_id);
    }
    if !enterprise_id.is_empty() {
        push("X-Enterprise-Id", enterprise_id);
        push("X-Tenant-Id", enterprise_id);
    }
    if !domain.is_empty() {
        push("X-Domain", domain);
    }
    if ascii_printable(department) {
        push("X-Department-Info", department);
    }
    if !locale.is_empty() {
        push("Accept-Language", locale);
    }
    h
}

/// `fetchJson`: HTTP and application-code failures keep their codes.
/// Sent with `redirect: 'error'`: credentials never reach a redirect target.
fn billing_json(ctx: &ProbeContext, request: Request) -> Result<Value, Failure> {
    let response = ctx.http.send(request.error_on_redirect())?;
    let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if response.status >= 400 {
        return Err(Failure {
            http_status: Some(response.status),
            ..Failure::status(status_for_code(f64::from(response.status)))
        });
    }
    if let Some(code) = body.as_object().and_then(|o| o.get("code")) {
        let code = num(Some(code));
        if code != Some(0.0) && code != Some(200.0) {
            return Err(Failure::status(code.map(status_for_code).unwrap_or("error")));
        }
    }
    Ok(body)
}

/// `localAuth.request`: the allowlisted billing URL with the app's own
/// credential, re-checking the session after the answer.
fn local_request(
    local: &LocalAuth,
    ctx: &ProbeContext,
    url: &str,
    body: &str,
    expected: &Map<String, Value>,
    now: i64,
) -> Result<Value, Failure> {
    let realm = info_text(expected, "realm");
    let realm = if realm.is_empty() { "cn".to_string() } else { realm };
    let host = if realm == "ai" { "https://www.workbuddy.ai" } else { "https://copilot.tencent.com" };
    let allowed = ["cn", "ai"].contains(&realm.as_str())
        && url.strip_prefix(host).is_some_and(|path| {
            workbuddy_billing_paths(&realm, false).contains(&path)
                || workbuddy_billing_paths(&realm, true).contains(&path)
        });
    if !allowed {
        return Err(Failure::status("unavailable"));
    }
    let read = local.locate(&realm, now);
    let Some(session) = read.session else { return Err(Failure::status("notConfigured")) };
    if session.expired || !matches_expected(expected, &session) {
        return Err(Failure::status("unauthorized"));
    }
    let mut request = Request::post(url).body(body.as_bytes().to_vec());
    for (k, v) in base_headers() {
        request = request.header(k, v);
    }
    request = request
        .header("Authorization", format!("Bearer {}", session.access_token))
        .header("X-User-Id", session.user_id.clone());
    if !session.enterprise_id.is_empty() {
        request = request
            .header("X-Enterprise-Id", session.enterprise_id.clone())
            .header("X-Tenant-Id", session.enterprise_id.clone());
    }
    if !session.domain.is_empty() {
        request = request.header("X-Domain", session.domain.clone());
    }
    if ascii_printable(&session.department_info) {
        request = request.header("X-Department-Info", session.department_info.clone());
    }
    let result = billing_json(ctx, request);
    let latest = local.locate(&realm, now_ms().max(now)).session;
    if !latest.is_some_and(|l| !l.expired && matches_expected(expected, &l)) {
        return Err(Failure::status("unauthorized"));
    }
    result
}

/// One account's row (`fetchWorkbuddyAccount`, non-managed lanes).
fn fetch_account(
    cfg: &Config,
    account: Option<&Map<String, Value>>,
    ctx: &ProbeContext,
    local: &LocalAuth,
    now: i64,
) -> Result<Value, ProbeError> {
    let field = |key: &str, fallback: &str| match account {
        Some(a) => clean_secret_value(a.get(key)),
        None => fallback.to_string(),
    };
    let token = cfg.token.clone();
    let user_id = field("userId", &cfg.user_id);
    let enterprise_id = field("enterpriseId", &cfg.enterprise_id);
    let domain = field("domain", &cfg.domain);
    let department = field("departmentInfo", &cfg.department_info);
    let pick = |key: &str, fallback: &str| {
        let v = account.map(|a| clean_text(a.get(key))).unwrap_or_default();
        if v.is_empty() { clean_secret(fallback) } else { v }
    };
    let account_type = pick("accountType", &cfg.account_type);
    let realm = {
        let r = account.map(|a| clean_text(a.get("realm"))).unwrap_or_default();
        if r.is_empty() { cfg.realm.clone() } else { r }
    };
    let session_reason = pick("reason", &cfg.session_reason);
    let unsupported = token.is_empty() && !cfg.desktop_supported;
    let use_local = !unsupported && token.is_empty() && cfg.desktop_enabled;
    let account_key = workbuddy_account_key(&token, &user_id, &enterprise_id, "", &realm);
    let local_lane = use_local || unsupported;
    let base = json!({
        "provider": "workbuddy", "region": realm,
        "source": if local_lane { "local" } else { "api" },
        "sourceDetail": if local_lane { "app" } else { "unknown" },
        "accountKey": account_key,
        "accountName": account.map(|a| clean_text(a.get("accountName"))).unwrap_or_default(),
        "accountEmail": "",
        "accountLabel": if enterprise_id.is_empty() { "Personal" } else { "Enterprise" },
        "updatedAt": iso_from_ms(now),
        "windows": []
    });
    let row = |status: &str, extra: Value| {
        let mut r = base.clone();
        r["status"] = json!(status);
        if let (Some(r), Some(e)) = (r.as_object_mut(), extra.as_object()) {
            r.extend(e.clone());
        }
        r
    };
    ctx.cancel.check()?;
    if unsupported {
        return Ok(row("unavailable", json!({})));
    }
    if token.is_empty() && cfg.desktop_enabled && session_reason == SESSION_REASON_ENCRYPTED {
        return Ok(row("notConfigured", json!({ "actionRequired": WORKBUDDY_SESSION_ENCRYPTED_ACTION })));
    }
    if token.is_empty() && !use_local {
        return Ok(row("notConfigured", json!({})));
    }
    let mut expected = Map::new();
    if use_local {
        expected = json!({
            "authenticated": true, "userId": user_id, "enterpriseId": enterprise_id, "departmentInfo": department,
            "domain": domain, "accountType": account_type, "realm": realm
        })
        .as_object()
        .cloned()
        .unwrap_or_default();
        if let Some(key) = account.map(|a| clean_text(a.get("accountKey"))).filter(|k| !k.is_empty()) {
            expected.insert("accountKey".into(), json!(key));
        }
    }
    let result: Result<Value, Failure> = (|| {
        if !["cn", "ai"].contains(&realm.as_str()) || !workbuddy_domain_matches_realm(&domain, &realm) {
            return Err(Failure::status("unavailable"));
        }
        let body = if enterprise_id.is_empty() {
            format!(
                "{{\"PageNumber\":1,\"PageSize\":100,\"ProductCode\":\"{WORKBUDDY_PRODUCT_CODE}\",\"Status\":[0,3],\"PackageEndTimeRangeBegin\":\"{}\",\"PackageEndTimeRangeEnd\":\"{}\"}}",
                format_local(now),
                format_local(now + WORKBUDDY_PERSONAL_RANGE_MS)
            )
        } else {
            "{}".to_string()
        };
        let endpoint = if realm == "ai" { WORKBUDDY_AI_ENDPOINT } else { WORKBUDDY_DEFAULT_ENDPOINT };
        let paths = workbuddy_billing_paths(&realm, !enterprise_id.is_empty());
        let mut last = Failure::status("unavailable");
        for (index, path) in paths.iter().enumerate() {
            let url = format!("{endpoint}{path}");
            let answer = if use_local {
                local_request(local, ctx, &url, &body, &expected, now)
            } else {
                let mut request = Request::post(&url).body(body.as_bytes().to_vec());
                for (k, v) in request_headers(&token, &user_id, &enterprise_id, &cfg.locale, &domain, &department) {
                    request = request.header(k, v);
                }
                billing_json(ctx, request)
            };
            match answer {
                Ok(v) => return Ok(v),
                Err(f) if f.http_status == Some(404) && index + 1 < paths.len() => last = f,
                Err(f) => return Err(f),
            }
        }
        Err(last)
    })();
    let body = match result {
        Ok(b) => b,
        Err(f) if f.abort => return Err(ProbeError::aborted("cancelled")),
        Err(f) => return Ok(row(workbuddy_status(&f), json!({}))),
    };
    let usage = if enterprise_id.is_empty() { parse_personal_usage(&body) } else { parse_enterprise_usage(&body) };
    let usage = match usage {
        Ok(u) => u,
        Err(_) => return Ok(row("unavailable", json!({}))),
    };
    let key = if user_id.is_empty() {
        workbuddy_account_key(&token, &user_id, &enterprise_id, &usage.account_id, &realm)
    } else {
        account_key
    };
    let mut extra = json!({ "accountKey": key, "windows": usage.window.iter().cloned().collect::<Vec<_>>() });
    if usage.window.is_some() {
        extra["balance"] = json!({ "amount": usage.remaining, "currency": "CREDITS" });
    }
    Ok(row("ok", extra))
}

/// `appendWorkbuddyRemovals` (no managed accounts: their snapshot is
/// complete and empty).
fn append_removals(mut rows: Vec<Value>, options: &ProbeOptions, cfg: &Config, scoped: bool) -> Vec<Value> {
    if scoped {
        return rows;
    }
    let represented: Vec<String> = rows.iter().map(|r| clean_text(r.get("accountKey"))).collect();
    let local_complete = |realm: &str| {
        cfg.desktop_enabled
            && cfg
                .local_sessions
                .iter()
                .filter(|s| {
                    let r = info_text(s, "realm");
                    (if r.is_empty() { "cn".to_string() } else { r }) == realm
                })
                .all(|s| {
                    let reason = info_text(s, "reason");
                    s.get("discoveryComplete") != Some(&json!(false))
                        && (s.get("authenticated") == Some(&json!(true))
                            || reason == "absent"
                            || (!info_text(s, "userId").is_empty() && (reason == "expired" || reason == "encrypted")))
                })
    };
    for previous in &options.previous_limits {
        if previous.provider != "workbuddy"
            || previous.account_key.is_empty()
            || represented.contains(&previous.account_key)
        {
            continue;
        }
        let remove = match previous.source_detail.as_str() {
            "managed" => true,
            "app" => local_complete(if previous.region.is_empty() { "cn" } else { &previous.region }),
            "unknown" => !cfg.desktop_enabled,
            _ => false,
        };
        if remove {
            rows.push(json!({ "provider": "workbuddy", "accountKey": previous.account_key, "removed": true }));
        }
    }
    rows
}

fn fetch_workbuddy_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    local: &LocalAuth,
    now: i64,
) -> Result<Vec<Value>, ProbeError> {
    let cfg = config(options, &ctx.env, local, now);
    let locals: Vec<&Map<String, Value>> =
        if cfg.token.is_empty() && cfg.desktop_enabled { cfg.local_sessions.iter().collect() } else { Vec::new() };
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "workbuddy");
    let targeted = scope.is_some_and(|s| !s.account_id.is_empty() || !s.account_key.is_empty());
    let names_only =
        scope.is_some_and(|s| !s.account_name.is_empty() || !s.account_email.is_empty() || !s.account_label.is_empty());
    let matches = |key: &str| match scope {
        None => true,
        Some(_) if !targeted && !names_only => true,
        // Local sessions have no account id, so an id scope never matches them.
        Some(s) => s.account_id.is_empty() && !s.account_key.trim().is_empty() && s.account_key.trim() == key,
    };
    let mut rows = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for account in &locals {
        let realm = info_text(account, "realm");
        let key = account_object_key(
            &info_text(account, "userId"),
            &info_text(account, "enterpriseId"),
            if realm.is_empty() { "cn" } else { &realm },
        );
        if seen.contains(&key) {
            continue;
        }
        seen.push(key.clone());
        if matches(&key) {
            rows.push(fetch_account(&cfg, Some(account), ctx, local, now)?);
        }
    }
    if locals.is_empty() {
        let key = workbuddy_account_key(&cfg.token, &cfg.user_id, &cfg.enterprise_id, "", &cfg.realm);
        if matches(&key) {
            rows.push(fetch_account(&cfg, None, ctx, local, now)?);
        }
    }
    Ok(append_removals(rows, options, &cfg, targeted || names_only))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    const PERSONAL_URL: &str = "https://copilot.tencent.com/v2/billing/meter/get-user-resource";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-workbuddy-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn personal_body() -> Value {
        json!({ "code": 0, "data": { "Accounts": [
            { "Status": 0, "CycleCapacitySizePrecise": "100", "CycleCapacityRemainPrecise": "60", "AccountId": "acct-1" },
            { "Status": 0, "CycleCapacitySizePrecise": 50, "CycleCapacityRemainPrecise": 50, "CycleCapacityUsedPrecise": 0 },
            { "Status": 3, "CycleCapacitySizePrecise": 999, "CycleCapacityRemainPrecise": 0 }
        ] } })
    }

    fn opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    fn run(o: &ProbeOptions, dir: &Path, fixtures: &Arc<FixtureTransport>) -> Vec<Value> {
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let local = LocalAuth::new(&Env::new(), Some(dir.to_path_buf()));
        fetch_workbuddy_limits(o, &ctx, &local, now_ms()).unwrap()
    }

    #[test]
    fn parses_personal_and_enterprise_usage() {
        let u = parse_personal_usage(&personal_body()).unwrap();
        assert_eq!(u.account_id, "acct-1");
        let w = u.window.unwrap();
        assert_eq!(
            (w["used"].as_f64(), w["limit"].as_f64(), w["remaining"].as_f64()),
            (Some(40.0), Some(150.0), Some(110.0))
        );
        assert!(parse_personal_usage(&json!({ "data": { "Accounts": [{ "Status": 0 }] } })).is_err());
        assert!(parse_personal_usage(&json!({})).is_err());
        assert!(parse_personal_usage(&json!({ "Accounts": [] })).unwrap().window.is_none());

        let u = parse_enterprise_usage(
            &json!({ "data": { "limitNum": 200, "credit": 50, "cycleResetTime": "1790438399000" } }),
        )
        .unwrap();
        let w = u.window.unwrap();
        assert_eq!((w["usedPercent"].as_f64(), w["resetsAt"].as_str()), (Some(25.0), Some("2026-09-26T15:59:59.000Z")));
        let u = parse_enterprise_usage(&json!({ "limitNum": -1, "used": 7 })).unwrap();
        assert_eq!(u.window.unwrap()["detail"], "unlimited");
        assert!(parse_enterprise_usage(&json!({ "limitNum": -2, "used": 1 })).is_err());
        assert!(parse_enterprise_usage(&json!({ "limitNum": 10 })).is_err());
    }

    #[test]
    fn keys_paths_and_realms() {
        assert_eq!(workbuddy_account_key("", "u1", "e1", "", "cn"), hash_key(&["workbuddy", "enterprise:e1:u1"]));
        assert_eq!(workbuddy_account_key("", "u1", "", "", "ai"), hash_key(&["workbuddy", "ai:user:u1"]));
        assert_eq!(workbuddy_account_key("tok", "", "", "", "cn"), hash_key(&["workbuddy", "token:tok"]));
        // The legacy local-app placeholder keys stay wire-compatible.
        assert_eq!(
            workbuddy_account_key("", "", "", "", "cn"),
            "sha256:6ff2121c4f5c0196427ef836a66871994d1208557ff71d282c5ada1964378185"
        );
        assert_eq!(workbuddy_billing_paths("ai", false), ["/billing/meter/get-user-resource", WORKBUDDY_PERSONAL_PATH]);
        assert!(workbuddy_domain_matches_realm("www.workbuddy.ai", "ai"));
        assert!(!workbuddy_domain_matches_realm("x.codebuddy.ai", "cn"));
        assert!(workbuddy_domain_matches_realm("", "cn"));
        let env: Env = [("WORKBUDDY_ACCESS_TOKEN".to_string(), "Authorization: Bearer abc".to_string())].into();
        assert_eq!(workbuddy_access_token(&env, &Map::new()), "abc");
    }

    #[test]
    fn explicit_token_lane() {
        let dir = scratch("token");
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(PERSONAL_URL, 200, &personal_body());
        let rows = run(&opts(&[("workbuddyAccessToken", "tok"), ("workbuddyUserId", "u1")]), &dir, &fixtures);
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.source_detail.as_str()), ("ok", "api", "unknown"));
        assert_eq!(p.account_key, hash_key(&["workbuddy", "user:u1"]));
        let req = &fixtures.requests.lock().unwrap()[0];
        assert!(req.headers.contains(&("Authorization".into(), "Bearer tok".into())));
        assert!(req.headers.contains(&("X-User-Id".into(), "u1".into())));
        assert!(
            String::from_utf8_lossy(req.body.as_ref().unwrap())
                .starts_with("{\"PageNumber\":1,\"PageSize\":100,\"ProductCode\":\"p_tcaca\"")
        );

        for (code, status) in [(401, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable"), (400, "error")]
        {
            let fixtures = FixtureTransport::new();
            fixtures.respond(PERSONAL_URL, Ok(Response::new(code, vec![], Vec::new())));
            assert_eq!(run(&opts(&[("workbuddyAccessToken", "tok")]), &dir, &fixtures)[0]["status"], status);
        }
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(PERSONAL_URL, 200, &json!({ "code": 401 }));
        assert_eq!(run(&opts(&[("workbuddyAccessToken", "tok")]), &dir, &fixtures)[0]["status"], "unauthorized");
    }

    #[test]
    fn desktop_session_lane() {
        let dir = scratch("local");
        let fixtures = FixtureTransport::new();
        // No session file: one not-configured local row, no request.
        let rows = run(&ProbeOptions::default(), &dir, &fixtures);
        assert_eq!((rows[0]["status"].as_str(), rows[0]["source"].as_str()), (Some("notConfigured"), Some("local")));
        assert!(fixtures.requests.lock().unwrap().is_empty());

        let session = json!({
            "auth": { "accessToken": "app-token", "domain": "", "expiresAt": now_ms() + 3_600_000 },
            "account": { "uid": "u9", "name": "Ada", "enterpriseId": "" }
        });
        std::fs::write(dir.join(AUTH_FILE_NAME), serde_json::to_vec(&session).unwrap()).unwrap();
        fixtures.respond_json(PERSONAL_URL, 200, &personal_body());
        let rows = run(&ProbeOptions::default(), &dir, &fixtures);
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.source_detail.as_str(), p.account_name.as_str()), ("ok", "app", "Ada"));
        assert_eq!(p.account_key, hash_key(&["workbuddy", "user:u9"]));
        assert!(
            fixtures.requests.lock().unwrap()[0].headers.contains(&("Authorization".into(), "Bearer app-token".into()))
        );

        // A sealed credential asks for no sign-in; a logout marker reads as absent.
        let sealed = json!({ "auth": { "accessToken": { "$wbEncrypted": 1 } }, "account": { "uid": "u9" } });
        std::fs::write(dir.join(AUTH_FILE_NAME), serde_json::to_vec(&sealed).unwrap()).unwrap();
        let rows = run(&ProbeOptions::default(), &dir, &FixtureTransport::new());
        assert_eq!(
            (rows[0]["status"].as_str(), rows[0]["actionRequired"].as_str()),
            (Some("notConfigured"), Some(WORKBUDDY_SESSION_ENCRYPTED_ACTION))
        );
        assert_eq!(rows[0]["accountKey"], json!(hash_key(&["workbuddy", "user:u9"])));

        std::fs::write(dir.join(format!("{AUTH_FILE_NAME}{LOGOUT_MARKER_SUFFIX}")), b"").unwrap();
        let o = ProbeOptions {
            previous_limits: vec![
                normalize_limit_provider(&json!({ "provider": "workbuddy", "accountKey": "sha256:gone",
            "sourceDetail": "app", "status": "ok" }))
                .unwrap(),
            ],
            ..Default::default()
        };
        let rows = run(&o, &dir, &FixtureTransport::new());
        assert_eq!(
            rows.last().unwrap(),
            &json!({ "provider": "workbuddy", "accountKey": "sha256:gone", "removed": true })
        );
    }

    #[test]
    fn declaration_is_valid() {
        assert!(declaration().validate().is_ok());
    }
}
