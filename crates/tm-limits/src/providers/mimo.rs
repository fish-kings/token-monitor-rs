//! Xiaomi MiMo limits (upstream `src/shared/providers/mimo/*`).
//!
//! Two lanes per Xiaomi account: the developer console (wallet, Token Plan,
//! spend) read with a pasted console Cookie (`mimoManagedAccounts`, whose
//! `cookieHeader` values the app's credential store resolves), or with a
//! console session minted from the signed-in MiMo Desktop's account cookie;
//! and the Desktop membership, only reachable through that Desktop cookie.
//! The Desktop's Chromium cookie store is read read-only; nothing is
//! written back. Cumulative-spend history goes to this app's own
//! `rs-mimo-spend.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use chrono::{Datelike, Local, TimeZone};
use serde_json::{Map, Value, json};
use tm_core::limits::display::{MIMO_CONSOLE_PRODUCT, MIMO_DESKTOP_MEMBERSHIP_PRODUCT};
use tm_core::limits::util::{as_number, hash_key, iso_from_ms, now_ms, parse_iso_ms};

use super::group_c_util::{Url, clean_text, home};
use super::helpers::plan_label_from_parts;
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const MIMO_CONSOLE_URL: &str = "https://mimo.mi.com/platform/console/balance";
const MIMO_CONSOLE_HOST: &str = "mimo.mi.com";
pub const MIMO_API_BASE_URL: &str = "https://mimo.mi.com/platform/api/v1";
const MIMO_CONSOLE_ENTRY: &str = "/balance";
const MIMO_ACCOUNT_METADATA_STATE_KEY: &str = "mimo.account-metadata";
const MIMO_SERVICE_COOKIE: &str = "mimo-mi-st_serviceToken";
const MIMO_COOKIE_NAMES: &[&str] = &[MIMO_SERVICE_COOKIE, "mimo-mi-st_ph", "mimo-mi-st_slh"];
const MIMO_LEGACY_SERVICE_COOKIE: &str = "api-platform_serviceToken";
const MIMO_LEGACY_COOKIE_NAMES: &[&str] = &[MIMO_LEGACY_SERVICE_COOKIE, "api-platform_ph", "api-platform_slh"];
const MIMO_NO_PLAN_CODES: &[&str] = &["default", "none", "no_plan", "not_subscribed", "unsubscribed"];
pub const MIMO_MEMBERSHIP_BASE_URL: &str = "https://mimo-server-cn.xiaomimimo.com/api";
const MIMO_MEMBERSHIP_ENTRY: &str = "/user/xiaomi/me";
const MIMO_SUBSCRIPTION_ENTRY: &str = "/user/xiaomi/subscription/self";
const MIMO_EXCHANGE_MAX_HOPS: usize = 8;
const MIMO_LOGIN_DOMAINS: &[&str] = &["xiaomi.com", "mi.com", "miui.com"];
const MIMO_COOKIE_DOMAINS: &[&str] = &["xiaomimimo.com", "xiaomi.com", "mi.com", "miui.com"];
const MIMO_ACCOUNT_COOKIE_HOST: &str = ".account.xiaomi.com";
const MIMO_ACCOUNT_COOKIE_NAMES: &[&str] = &["passToken", "userId"];
const MIMO_SPEND_RETENTION_MS: i64 = 40 * 24 * 60 * 60 * 1000;
const MIMO_SPEND_FILE: &str = "rs-mimo-spend.json";

/// The MiMo provider.
pub struct MimoLimits {
    /// Overrides the Desktop cookie store candidates (tests).
    desktop_candidates: Option<Vec<PathBuf>>,
    /// Overrides where spend history lives (tests).
    spend_store: Option<PathBuf>,
}

impl Default for MimoLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl MimoLimits {
    pub fn new() -> Self {
        MimoLimits { desktop_candidates: None, spend_store: None }
    }

    /// A provider reading Desktop cookies from `candidates` and keeping
    /// spend history at `spend_store` (tests).
    pub fn with_paths(candidates: Vec<PathBuf>, spend_store: Option<PathBuf>) -> Self {
        MimoLimits { desktop_candidates: Some(candidates), spend_store }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "mimo",
            vec![
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["console"],
                },
                AccountSource {
                    id: "local",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Complement,
                    products: &["console", "membership"],
                },
            ],
        );
        decl.fields =
            vec![AccountField { kind: FieldKind::Managed, ..AccountField::credential("mimoManagedAccounts") }];
        decl
    })
}

impl LimitsProvider for MimoLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let candidates = self.desktop_candidates.clone().unwrap_or_else(|| desktop_cookie_candidates(&ctx.env));
        let desktop = read_desktop_session(&candidates);
        let store = if ctx.reason == "probe" {
            None
        } else {
            self.spend_store.clone().or_else(|| shared_data_dir(&ctx.env).map(|d| d.join(MIMO_SPEND_FILE)))
        };
        fetch_mimo_limits(options, ctx, &desktop, store.as_deref(), now_ms())
    }
}

// ---------------------------------------------------------------------------
// Cookies and identity
// ---------------------------------------------------------------------------

fn cookie_pairs(value: &str) -> Vec<(String, String)> {
    let mut raw = value.trim();
    if raw.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("cookie")) && raw[6..].trim_start().starts_with(':') {
        raw = raw[6..].trim_start()[1..].trim_start();
    }
    raw.split(';')
        .filter_map(|part| {
            let sep = part.find('=').filter(|i| *i > 0)?;
            let name = part[..sep].trim();
            let value = part[sep + 1..].trim();
            let known =
                name == "userId" || MIMO_COOKIE_NAMES.contains(&name) || MIMO_LEGACY_COOKIE_NAMES.contains(&name);
            (!value.is_empty() && known).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

fn cookie_map(value: &str) -> BTreeMap<String, String> {
    cookie_pairs(value).into_iter().collect()
}

/// `normalizeMimoCookieHeader`: one service's names plus `userId`, sorted.
pub fn normalize_mimo_cookie_header(value: &str) -> String {
    let by_name = cookie_map(value);
    if !by_name.contains_key("userId") {
        return String::new();
    }
    let names = if by_name.contains_key(MIMO_SERVICE_COOKIE) {
        MIMO_COOKIE_NAMES
    } else if by_name.contains_key(MIMO_LEGACY_SERVICE_COOKIE) {
        MIMO_LEGACY_COOKIE_NAMES
    } else {
        return String::new();
    };
    by_name
        .iter()
        .filter(|(n, _)| n.as_str() == "userId" || names.contains(&n.as_str()))
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `createMimoManagedAccount`'s required names (`MIMO_REQUIRED_COOKIE_NAMES`,
/// `shared/providers/mimo/limits.js:38, 817–823`): the ones the pasted
/// Cookie lacks, in declaration order.
pub fn missing_required_cookies(value: &str) -> Vec<&'static str> {
    let present: Vec<String> = cookie_pairs(value).into_iter().map(|(name, _)| name).collect();
    [MIMO_SERVICE_COOKIE, "userId"].into_iter().filter(|name| !present.iter().any(|p| p == name)).collect()
}

/// `mimoAccountKey(cookieHeader, { userId })`.
pub fn mimo_account_key(cookie_header: &str, user_id: &str) -> String {
    let identity = if !user_id.trim().is_empty() {
        user_id.trim().to_string()
    } else {
        cookie_map(cookie_header).remove("userId").unwrap_or_else(|| cookie_header.to_string())
    };
    hash_key(&[&format!("mimo:{identity}")])
}

/// `mimoMembershipAccountKey`.
pub fn mimo_membership_account_key(user_id: &str) -> String {
    hash_key(&[&format!("mimo:membership:{}", user_id.trim())])
}

fn unattributed_desktop_key() -> String {
    hash_key(&["mimo:desktop-membership:unattributed"])
}

fn mimo_endpoint_time(value: &str) -> Option<i64> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    let normalized = raw.replacen(' ', "T", 1);
    let b = normalized.as_bytes();
    let n = b.len();
    let has_zone = normalized.ends_with('Z')
        || (n >= 6
            && matches!(b[n - 6], b'+' | b'-')
            && b[n - 3] == b':'
            && b[n - 5..n - 3].iter().chain(&b[n - 2..]).all(u8::is_ascii_digit))
        || (n >= 5 && matches!(b[n - 5], b'+' | b'-') && b[n - 4..].iter().all(u8::is_ascii_digit));
    parse_iso_ms(&if has_zone { normalized } else { format!("{normalized}Z") })
}

fn mimo_endpoint_iso(value: &str) -> Option<String> {
    mimo_endpoint_time(value).map(iso_from_ms)
}

// ---------------------------------------------------------------------------
// Console parsing
// ---------------------------------------------------------------------------

fn unwrap_api_body(value: &Value) -> Value {
    if !value.is_object() && !value.is_array() {
        return json!({});
    }
    match value.get("data") {
        Some(d) if d.is_object() || d.is_array() => d.clone(),
        _ => value.clone(),
    }
}

fn number_from(value: Option<&Value>) -> Option<f64> {
    as_number(value)
}

fn either<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| obj.get(*k)).find(|v| !v.is_null())
}

/// `parseMimoBalance`.
pub fn parse_mimo_balance(body: &Value) -> Value {
    let data = unwrap_api_body(body);
    json!({
        "amount": number_from(data.get("balance")),
        "currency": clean_text(data.get("currency")).to_uppercase(),
        "cashBalance": number_from(either(&data, &["cashBalance", "cash_balance"])),
        "giftBalance": number_from(either(&data, &["giftBalance", "gift_balance"]))
    })
}

fn parse_profile(body: &Value) -> (String, String) {
    let data = unwrap_api_body(body);
    let email: String = clean_text(either(&data, &["email", "platformEmail"])).chars().take(254).collect();
    let name: String = clean_text(either(&data, &["nickName", "userName"])).chars().take(128).collect();
    (email, name)
}

fn normalize_plan_value(value: Option<&Value>) -> String {
    let raw = clean_text(value).to_lowercase();
    let mut out = String::new();
    let mut last_sep = false;
    for c in raw.chars() {
        if c.is_whitespace() || c == '-' {
            if !last_sep {
                out.push('_');
            }
            last_sep = true;
        } else {
            out.push(c);
            last_sep = false;
        }
    }
    out
}

/// `parseMimoPlanDetail`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanDetail {
    pub label: String,
    pub resets_at: Option<String>,
    pub active: bool,
    pub expired: bool,
}

pub fn parse_mimo_plan_detail(body: &Value, now: i64) -> PlanDetail {
    let data = unwrap_api_body(body);
    let label = clean_text(either(&data, &["planCode", "plan_code", "planName", "plan_name"]));
    let normalized = normalize_plan_value(Some(&json!(label)));
    let status = normalize_plan_value(either(
        &data,
        &["planStatus", "plan_status", "subscriptionStatus", "subscription_status", "status", "state"],
    ));
    let raw_end = either(&data, &["currentPeriodEnd", "current_period_end"]);
    let end = raw_end
        .filter(|v| tm_core::limits::model::truthy(v))
        .and_then(|v| mimo_endpoint_time(&tm_core::limits::util::text(Some(v))));
    let future = end.is_some_and(|e| e > now);
    let past = end.is_some_and(|e| e <= now);
    let no_plan = MIMO_NO_PLAN_CODES.contains(&normalized.as_str()) || MIMO_NO_PLAN_CODES.contains(&status.as_str());
    let real_plan = !normalized.is_empty() && !MIMO_NO_PLAN_CODES.contains(&normalized.as_str());
    let has_active_flag =
        data.get("active").is_some_and(Value::is_boolean) || data.get("isActive").is_some_and(Value::is_boolean);
    let explicit_active = ["active", "subscribed"].contains(&status.as_str())
        || data.get("active") == Some(&json!(true))
        || data.get("isActive") == Some(&json!(true));
    let expired_flag = match data.get("expired") {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.to_lowercase() == "true",
        _ => false,
    };
    let explicit_expired = ["expired", "ended"].contains(&status.as_str()) || expired_flag;
    let has_status = !status.is_empty() || has_active_flag;
    let expired = !no_plan && (explicit_expired || (real_plan && past));
    let active = !no_plan && !expired && (explicit_active || (!has_status && real_plan && future));
    PlanDetail { label, resets_at: end.map(iso_from_ms), active, expired }
}

/// `parseMimoPlanUsage`: `(used, limit, usedPercent)`.
pub fn parse_mimo_plan_usage(body: &Value) -> (Option<f64>, Option<f64>, Option<f64>) {
    let data = unwrap_api_body(body);
    let month = either(&data, &["monthUsage", "month_usage"]).cloned().unwrap_or(json!({}));
    let items = month.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
    let total = items.iter().find(|e| clean_text(e.get("name")).to_lowercase() == "month_total_token");
    if !items.is_empty() && total.is_none() {
        return (None, None, None);
    }
    let item = total.cloned().unwrap_or(month);
    let used = number_from(item.get("used"));
    let limit = number_from(item.get("limit"));
    let percent = match (used, limit) {
        (Some(u), Some(l)) if l > 0.0 => Some((u / l * 100.0).clamp(0.0, 100.0)),
        _ => number_from(item.get("percent")).map(|p| (p * 100.0).clamp(0.0, 100.0)),
    };
    (used, limit, percent)
}

/// `parseMimoSpend`.
pub fn parse_mimo_spend(body: &Value) -> Map<String, Value> {
    let data = unwrap_api_body(body);
    let cost = either(&data, &["costUsage", "cost_usage"]).cloned().unwrap_or(json!({}));
    let mut out = Map::new();
    if let Some(v) = number_from(either(&cost, &["totalCost", "total_cost"])) {
        out.insert("allTimeSpend".into(), json!(v));
    }
    if let Some(v) = number_from(either(&cost, &["currentMonthCost", "current_month_cost"])) {
        out.insert("monthSpend".into(), json!(v));
    }
    out
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn console_headers(request: Request, cookie_header: &str) -> Request {
    request
        .header("Accept", "application/json, text/plain, */*")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("Cookie", cookie_header)
        .header("Origin", format!("https://{MIMO_CONSOLE_HOST}"))
        .header("Referer", MIMO_CONSOLE_URL)
        .header("User-Agent", BROWSER_USER_AGENT)
}

#[derive(Debug, Clone, PartialEq)]
enum ConsoleError {
    Unauthorized,
    RateLimited,
    Other,
    Abort,
}

/// `requestMimo`.
fn request_mimo(ctx: &ProbeContext, path: &str, cookie_header: &str) -> Result<Value, ConsoleError> {
    let request = console_headers(Request::get(format!("{MIMO_API_BASE_URL}{path}")), cookie_header).manual_redirect();
    let response =
        ctx.http.send(request).map_err(|e| if e.is_abort() { ConsoleError::Abort } else { ConsoleError::Other })?;
    let status = response.status;
    if status == 401 || status == 403 || (300..400).contains(&status) {
        return Err(ConsoleError::Unauthorized);
    }
    if status == 429 {
        return Err(ConsoleError::RateLimited);
    }
    if !response.ok() {
        return Err(ConsoleError::Other);
    }
    let body: Value = serde_json::from_slice(&response.body).map_err(|_| ConsoleError::Other)?;
    let code = body.get("code").filter(|c| !c.is_null());
    let code_num = code.and_then(|c| as_number(Some(c)));
    if code_num == Some(401.0) || code_num == Some(403.0) {
        return Err(ConsoleError::Unauthorized);
    }
    if code.is_some() && code_num != Some(0.0) {
        return Err(ConsoleError::Other);
    }
    Ok(body)
}

/// `statusProvider`.
fn status_provider(status: &str, updated_at: &str, account: &Value) -> Value {
    let source = clean_text(account.get("source"));
    let detail = clean_text(account.get("sourceDetail"));
    let mut row = json!({
        "provider": "mimo",
        "source": if source.is_empty() { "web".to_string() } else { source },
        "sourceDetail": if detail.is_empty() { "managed".to_string() } else { detail },
        "status": status, "updatedAt": updated_at, "windows": []
    });
    for key in ["accountKey", "accountName", "accountEmail", "accountLabel", "planLabel"] {
        if let Some(v) = account.get(key).filter(|v| !v.is_null()) {
            row[key] = v.clone();
        }
    }
    row
}

/// `fetchMimoAccount`: one console credential's row.
fn fetch_mimo_account(
    account: &Value,
    ctx: &ProbeContext,
    store: Option<&Path>,
    now: i64,
) -> Result<Value, ProbeError> {
    let updated_at = iso_from_ms(now);
    let cookie_header = normalize_mimo_cookie_header(account.get("cookieHeader").and_then(Value::as_str).unwrap_or(""));
    if cookie_header.is_empty() {
        return Ok(status_provider("notConfigured", &updated_at, account));
    }
    if !cookie_map(&cookie_header).contains_key(MIMO_SERVICE_COOKIE) {
        return Ok(status_provider("unauthorized", &updated_at, account));
    }
    let paths = ["/balance", "/userProfile", "/tokenPlan/detail", "/tokenPlan/usage", "/usage"];
    let results: Vec<Result<Value, ConsoleError>> = std::thread::scope(|scope| {
        let jobs: Vec<_> = paths.iter().map(|p| scope.spawn(|| request_mimo(ctx, p, &cookie_header))).collect();
        jobs.into_iter().map(|j| j.join().unwrap_or(Err(ConsoleError::Other))).collect()
    });
    if results.iter().any(|r| r == &Err(ConsoleError::Abort)) || ctx.cancel.is_cancelled() {
        return Err(ProbeError::aborted("cancelled"));
    }
    let balance_body = match &results[0] {
        Ok(b) => b.clone(),
        Err(e) => {
            let status = match e {
                ConsoleError::Unauthorized => "unauthorized",
                ConsoleError::RateLimited => "sourceRateLimited",
                _ => "unavailable",
            };
            return Ok(status_provider(status, &updated_at, account));
        }
    };
    let optional = |i: usize| results[i].clone().unwrap_or(Value::Null);
    let mut balance = parse_mimo_balance(&balance_body);
    if balance["amount"].is_null() {
        return Ok(status_provider("unavailable", &updated_at, account));
    }
    let (email, name) = parse_profile(&optional(1));
    let account_email = if email.is_empty() { clean_text(account.get("accountEmail")) } else { email };
    let detail = parse_mimo_plan_detail(&optional(2), now);
    let (used, limit, used_percent) = parse_mimo_plan_usage(&optional(3));
    let spend = parse_mimo_spend(&optional(4));
    let account_key = {
        let k = clean_text(account.get("accountKey"));
        if k.is_empty() { mimo_account_key(&cookie_header, "") } else { k }
    };
    let currency = balance["currency"].as_str().unwrap_or("").to_string();
    let tracked = store.and_then(|path| {
        record_cumulative_spend(&account_key, &currency, spend.get("allTimeSpend").and_then(Value::as_f64), now, path)
    });
    let has_quota = detail.active && limit.is_some_and(|l| l > 0.0);
    let expired_plan = detail.expired && (!detail.label.is_empty() || limit.is_some_and(|l| l > 0.0));
    let mut windows = Vec::new();
    if has_quota {
        let l = limit.unwrap_or(0.0);
        windows.push(json!({
            "kind": "billing", "label": "Token Plan", "used": used, "limit": l,
            "remaining": used.map(|u| (l - u).max(0.0)), "usedPercent": used_percent, "resetsAt": detail.resets_at,
            "productId": "console"
        }));
    }
    windows.push(json!({ "kind": "billing", "metric": "credits", "label": "Balance", "remaining": balance["amount"],
        "currency": currency, "productId": "console" }));
    let plan_label = if detail.active || expired_plan {
        if detail.label.is_empty() { "Token Plan".to_string() } else { detail.label.clone() }
    } else {
        "Pay-as-you-go".to_string()
    };
    if let Some(b) = balance.as_object_mut() {
        b.extend(spend);
        if let Some(t) = tracked {
            b.extend(t);
        }
        b.insert("planStatus".into(), if expired_plan { json!("expired") } else { Value::Null });
        b.insert("planUsed".into(), if has_quota { json!(used) } else { Value::Null });
        b.insert("planLimit".into(), if has_quota { json!(limit) } else { Value::Null });
        b.insert("planPercent".into(), if has_quota { json!(used_percent) } else { Value::Null });
    }
    let source = clean_text(account.get("source"));
    let source_detail = clean_text(account.get("sourceDetail"));
    Ok(json!({
        "provider": "mimo",
        "source": if source.is_empty() { "web".to_string() } else { source },
        "sourceDetail": if source_detail.is_empty() { "managed".to_string() } else { source_detail },
        "status": "ok", "updatedAt": updated_at, "accountKey": account_key,
        "accountName": if name.is_empty() { clean_text(account.get("accountName")) } else { name },
        "accountEmail": account_email, "accountLabel": MIMO_CONSOLE_PRODUCT, "planLabel": plan_label,
        "windows": windows, "balance": balance
    }))
}

// ---------------------------------------------------------------------------
// Session exchange (`session.js`)
// ---------------------------------------------------------------------------

fn host_matches(host: &str, domain: &str) -> bool {
    host == domain || host.ends_with(&format!(".{domain}"))
}

fn allowed_login_url(value: &str, base: &Url) -> Option<Url> {
    let url = base.join(value)?;
    let ok = !url.has_userinfo
        && url.port.is_empty()
        && url.scheme == "https"
        && MIMO_LOGIN_DOMAINS.iter().any(|d| host_matches(&url.host, d));
    ok.then_some(url)
}

fn allowed_exchange_url(value: &str, base: &Url, service: &Url) -> Option<Url> {
    let mut url = base.join(value)?;
    if url.has_userinfo || !url.port.is_empty() {
        return None;
    }
    if url.host == service.host {
        if url.scheme == "http" {
            url.scheme = "https".into();
        }
        return (url.scheme == "https").then_some(url);
    }
    (url.scheme == "https" && MIMO_LOGIN_DOMAINS.iter().any(|d| host_matches(&url.host, d))).then_some(url)
}

#[derive(Debug, Clone)]
struct JarCookie {
    name: String,
    value: String,
    domain: String,
    path: String,
    host_only: bool,
    secure: bool,
    expires_at: f64,
}

/// One exchange's cookie jar, scoped to the Xiaomi cookie domains.
#[derive(Default)]
struct CookieJar {
    cookies: Vec<JarCookie>,
}

struct CookieEntry {
    name: String,
    value: String,
    domain: String,
    path: Option<String>,
    host_only: bool,
    secure: bool,
    max_age: Option<f64>,
    expires: Option<f64>,
}

impl CookieJar {
    fn store(&mut self, entry: CookieEntry, url: &Url, now: i64) {
        let domain = if entry.domain.is_empty() { url.host.clone() } else { entry.domain.clone() };
        if !host_matches(&url.host, &domain) || !MIMO_COOKIE_DOMAINS.iter().any(|r| host_matches(&domain, r)) {
            return;
        }
        let path = match entry.path.filter(|p| p.starts_with('/')) {
            Some(p) => p,
            None => {
                let dir = &url.path[..url.path.rfind('/').unwrap_or(0)];
                if dir.is_empty() { "/".to_string() } else { dir.to_string() }
            }
        };
        let expires_at = match entry.max_age {
            Some(m) if m <= 0.0 => 0.0,
            Some(m) => now as f64 + m * 1000.0,
            None => entry.expires.unwrap_or(f64::NAN),
        };
        let index = self.cookies.iter().position(|c| c.name == entry.name && c.domain == domain && c.path == path);
        // `expiresAt <= now()` is false for NaN (a session cookie).
        if expires_at <= now as f64 {
            if let Some(i) = index {
                self.cookies.remove(i);
            }
            return;
        }
        let cookie = JarCookie {
            name: entry.name,
            value: entry.value,
            domain,
            path,
            host_only: entry.host_only,
            secure: entry.secure,
            expires_at,
        };
        match index {
            Some(i) => self.cookies[i] = cookie,
            None => self.cookies.push(cookie),
        }
    }

    fn seed(&mut self, header: &str, url: &Url, now: i64) {
        for pair in header.split(';') {
            let Some(sep) = pair.find('=').filter(|i| *i > 0) else { continue };
            self.store(
                CookieEntry {
                    name: pair[..sep].trim().into(),
                    value: pair[sep + 1..].trim().into(),
                    domain: String::new(),
                    path: Some("/".into()),
                    host_only: true,
                    secure: true,
                    max_age: None,
                    expires: None,
                },
                url,
                now,
            );
        }
    }

    /// `absorb(Set-Cookie lines)` with undici's `parseCookie` rules.
    fn absorb(&mut self, lines: &[&str], url: &Url, now: i64) {
        for line in lines {
            let mut parts = line.split(';');
            let Some(first) = parts.next() else { continue };
            let Some(sep) = first.find('=') else { continue };
            let name = first[..sep].trim().to_string();
            if name.is_empty() {
                continue;
            }
            let mut entry = CookieEntry {
                name,
                value: first[sep + 1..].trim().to_string(),
                domain: String::new(),
                path: None,
                host_only: true,
                secure: false,
                max_age: None,
                expires: None,
            };
            for attribute in parts {
                let (key, value) =
                    attribute.split_once('=').map(|(k, v)| (k.trim(), v.trim())).unwrap_or((attribute.trim(), ""));
                match key.to_ascii_lowercase().as_str() {
                    "domain" if !value.is_empty() => entry.domain = value.trim_start_matches('.').to_ascii_lowercase(),
                    "path" => entry.path = Some(value.to_string()),
                    "max-age" => {
                        let digits = value.strip_prefix('-').unwrap_or(value);
                        if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                            entry.max_age = value.parse().ok();
                        }
                    }
                    "expires" => {
                        entry.expires = chrono::DateTime::parse_from_rfc2822(value)
                            .ok()
                            .map(|d| d.timestamp_millis() as f64)
                            .or_else(|| {
                                chrono::NaiveDateTime::parse_from_str(value, "%a, %d-%b-%Y %H:%M:%S GMT")
                                    .ok()
                                    .map(|d| d.and_utc().timestamp_millis() as f64)
                            })
                    }
                    "secure" => entry.secure = true,
                    _ => {}
                }
            }
            entry.host_only = entry.domain.is_empty();
            self.store(entry, url, now);
        }
    }

    fn header_for(&self, url: &Url, now: i64) -> String {
        let mut sorted: Vec<&JarCookie> = self.cookies.iter().collect();
        sorted.sort_by_key(|c| std::cmp::Reverse(c.path.len()));
        sorted
            .into_iter()
            .filter(|c| c.expires_at.is_nan() || c.expires_at > now as f64)
            .filter(|c| if c.host_only { c.domain == url.host } else { host_matches(&url.host, &c.domain) })
            .filter(|c| !c.secure || url.scheme == "https")
            .filter(|c| {
                url.path == c.path
                    || (url.path.starts_with(&c.path)
                        && (c.path.ends_with('/') || url.path.as_bytes().get(c.path.len()) == Some(&b'/')))
            })
            .map(|c| format!("{}={}", c.name, c.value))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

struct Walked {
    status: u16,
    text: String,
    url: Url,
}

struct Exchange<'a> {
    ctx: &'a ProbeContext,
    jar: CookieJar,
    service: Url,
    now: i64,
}

impl Exchange<'_> {
    fn request(&mut self, start: &Url) -> Result<Walked, ProbeError> {
        let mut current = start.clone();
        for _ in 0..MIMO_EXCHANGE_MAX_HOPS {
            let cookie = self.jar.header_for(&current, self.now);
            let mut request = Request::get(current.href())
                .header("Accept", "application/json, text/plain, */*")
                .header("Accept-Language", "en-US,en;q=0.9")
                .header("Cookie", cookie);
            if current.host == MIMO_CONSOLE_HOST {
                request = request
                    .header("Origin", format!("https://{MIMO_CONSOLE_HOST}"))
                    .header("Referer", MIMO_CONSOLE_URL);
            }
            // `redirect: 'manual'`: every hop's Set-Cookie feeds the jar.
            let response = self.ctx.http.send(request.header("User-Agent", BROWSER_USER_AGENT).manual_redirect())?;
            let lines = response.header_values("set-cookie");
            self.jar.absorb(&lines, &current, self.now);
            if (300..400).contains(&response.status) {
                let location = response
                    .header("location")
                    .filter(|l| !l.is_empty())
                    .ok_or_else(|| ProbeError::unavailable("MiMo exchange answered a redirect with no target"))?;
                current = allowed_exchange_url(location, &current, &self.service)
                    .ok_or_else(|| ProbeError::unavailable("MiMo exchange redirected outside its allowed hosts"))?;
                continue;
            }
            return Ok(Walked { status: response.status, text: response.text(), url: current });
        }
        Err(ProbeError::unavailable("MiMo exchange did not settle"))
    }
}

/// What a lane's success rule reads from the settled answer.
#[derive(Debug, Clone, Default)]
struct Answer {
    region: String,
}

fn read_account_status(status: u16, text: &str) -> Option<Answer> {
    if status != 200 {
        return None;
    }
    let envelope: Value = serde_json::from_str(text).ok()?;
    let user_id = envelope.pointer("/data/userId").filter(|v| !v.is_null())?;
    if envelope.get("code") != Some(&json!(0)) || tm_core::limits::util::text(Some(user_id)).is_empty() {
        return None;
    }
    Some(Answer { region: envelope.pointer("/data/region").and_then(Value::as_str).unwrap_or("").to_string() })
}

fn read_console_status(status: u16, text: &str) -> Option<Answer> {
    (status == 200 && serde_json::from_str::<Value>(text).ok()?.get("code") == Some(&json!(0))).then(Answer::default)
}

fn rejection_code(status: u16, text: &str) -> bool {
    let code = serde_json::from_str::<Value>(text).ok().and_then(|v| v.get("code").and_then(Value::as_f64));
    code.is_some_and(|c| c == 403.0 || c == 46109.0) || status == 403
}

/// The exchange's own outcome words, as limits statuses.
#[derive(Debug, Clone)]
enum Minted {
    Ok { answer: Answer, cookie_header: String },
    Failed(&'static str),
}

/// `mintMimoServiceSession`.
fn mint_service_session(
    ctx: &ProbeContext,
    base_url: &str,
    entry: &str,
    account_cookie: &str,
    read: fn(u16, &str) -> Option<Answer>,
    now: i64,
) -> Result<Minted, ProbeError> {
    let Some(entry_url) = Url::parse(&format!("{}{entry}", base_url.trim_end_matches('/'))) else {
        return Ok(Minted::Failed("unavailable"));
    };
    let mut exchange = Exchange { ctx, jar: CookieJar::default(), service: entry_url.clone(), now };
    if let Some(account) = Url::parse("https://account.xiaomi.com/") {
        exchange.jar.seed(account_cookie, &account, now);
    }
    let result = (|| -> Result<Minted, ProbeError> {
        let mut walked = exchange.request(&entry_url)?;
        ctx.cancel.check()?;
        if walked.status == 401 {
            let login = serde_json::from_str::<Value>(&walked.text)
                .ok()
                .and_then(|v| v.get("loginUrl").and_then(Value::as_str).map(str::to_string))
                .and_then(|l| allowed_login_url(&l, &entry_url));
            let Some(login) = login else { return Ok(Minted::Failed("unauthorized")) };
            walked = exchange.request(&login)?;
            ctx.cancel.check()?;
            if read(walked.status, &walked.text).is_none() {
                walked = exchange.request(&entry_url)?;
                ctx.cancel.check()?;
            }
        }
        if walked.status == 429 {
            return Ok(Minted::Failed("sourceRateLimited"));
        }
        if rejection_code(walked.status, &walked.text) || walked.status == 401 || walked.url.host != entry_url.host {
            return Ok(Minted::Failed("unauthorized"));
        }
        match read(walked.status, &walked.text) {
            None => Ok(Minted::Failed("unavailable")),
            Some(answer) => Ok(Minted::Ok { answer, cookie_header: exchange.jar.header_for(&entry_url, now) }),
        }
    })();
    match result {
        Ok(m) => Ok(m),
        Err(e) if e.is_abort() || ctx.cancel.is_cancelled() => Err(ProbeError::aborted("cancelled")),
        Err(_) => Ok(Minted::Failed("unavailable")),
    }
}

// ---------------------------------------------------------------------------
// Membership (`membership.js`)
// ---------------------------------------------------------------------------

/// An active Desktop membership.
#[derive(Debug, Clone, PartialEq)]
pub struct MembershipPlan {
    pub tier: i64,
    pub code: String,
    pub source: String,
    pub percent: f64,
    pub resets_at: String,
}

/// `readMimoMembershipPlan`: `Err` when unreadable, `Ok(None)` for no plan.
#[allow(clippy::result_unit_err)]
pub fn read_membership_plan(body: &Value) -> Result<Option<MembershipPlan>, ()> {
    let data = if body.get("data").is_some() || body.get("code").is_some() {
        body.get("data").cloned().unwrap_or(Value::Null)
    } else {
        body.clone()
    };
    if !data.is_object() {
        return Err(());
    }
    let current = match data.get("current") {
        None | Some(Value::Null) => return Ok(None),
        Some(c) if c.is_object() => c,
        Some(_) => return Err(()),
    };
    let s = |k: &str| current.get(k).and_then(Value::as_str).filter(|v| !v.is_empty());
    let tier = current.get("planTier").filter(|v| v.is_i64() || v.is_u64()).and_then(Value::as_i64);
    let (Some(code), Some(tier), Some(_), Some(reset)) = (s("planCode"), tier, s("endTime"), s("nextResetTime")) else {
        return Err(());
    };
    let percent = current.get("percent").and_then(Value::as_f64).filter(|p| p.is_finite() && *p >= 0.0).ok_or(())?;
    let resets_at = mimo_endpoint_iso(reset).ok_or(())?;
    Ok(Some(MembershipPlan {
        tier,
        code: code.to_string(),
        source: current.get("source").and_then(Value::as_str).unwrap_or("").to_string(),
        percent: percent.min(100.0),
        resets_at,
    }))
}

fn membership_plan_label(plan: &MembershipPlan) -> String {
    if plan.source == "INVITE" {
        return String::new();
    }
    let tier = match plan.tier {
        1 => "Starter",
        2 => "Plus",
        3 => "Pro",
        4 => "Ultra",
        _ => "",
    };
    plan_label_from_parts(&[tier, &plan.code])
}

#[derive(Debug, Clone)]
struct MembershipResult {
    ok: bool,
    status: String,
    plan: Option<MembershipPlan>,
}

impl MembershipResult {
    fn failed(status: &str) -> Self {
        MembershipResult { ok: false, status: status.into(), plan: None }
    }
}

fn read_membership_for(ctx: &ProbeContext, cookie_header: &str) -> Result<MembershipResult, ProbeError> {
    let request = Request::get(format!("{MIMO_MEMBERSHIP_BASE_URL}{MIMO_SUBSCRIPTION_ENTRY}"))
        .header("Cookie", cookie_header)
        .header("Accept", "application/json")
        .header("User-Agent", BROWSER_USER_AGENT)
        .manual_redirect();
    let response = match ctx.http.send(request) {
        Ok(r) => r,
        Err(e) if e.is_abort() => return Err(e),
        Err(_) => return Ok(MembershipResult::failed("unavailable")),
    };
    if response.status != 200 {
        return Ok(MembershipResult::failed(match response.status {
            401 => "unauthorized",
            429 => "sourceRateLimited",
            _ => "unavailable",
        }));
    }
    let body: Value = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    if body.get("code") != Some(&json!(0)) {
        return Ok(MembershipResult::failed("unavailable"));
    }
    Ok(match read_membership_plan(&body) {
        Ok(plan) => MembershipResult { ok: true, status: String::new(), plan },
        Err(()) => MembershipResult::failed("unavailable"),
    })
}

fn fetch_membership(ctx: &ProbeContext, desktop_cookie: &str, now: i64) -> Result<MembershipResult, ProbeError> {
    match mint_service_session(
        ctx,
        MIMO_MEMBERSHIP_BASE_URL,
        MIMO_MEMBERSHIP_ENTRY,
        desktop_cookie,
        read_account_status,
        now,
    )? {
        Minted::Failed(status) => Ok(MembershipResult::failed(status)),
        Minted::Ok { answer, cookie_header } => {
            let region = answer.region.trim().to_uppercase();
            if !region.is_empty() && region != "CN" {
                return Ok(MembershipResult::failed("notConfigured"));
            }
            read_membership_for(ctx, &cookie_header)
        }
    }
}

// ---------------------------------------------------------------------------
// Desktop cookie store (`desktop.js`)
// ---------------------------------------------------------------------------

/// The Desktop session read once per tick.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopRead {
    pub ok: bool,
    pub status: String,
    pub user_id: String,
    pub cookie_header: String,
}

/// `mimoDesktopCookieCandidates`.
pub fn desktop_cookie_candidates(env: &Env) -> Vec<PathBuf> {
    let Some(home) = home(env) else { return Vec::new() };
    let partition = Path::new("Partitions").join("xiaomi-account");
    if cfg!(target_os = "macos") {
        return vec![
            home.join("Library").join("Application Support").join("Xiaomi MiMo").join(&partition).join("Cookies"),
        ];
    }
    if cfg!(windows) {
        let mut out = Vec::new();
        if let Some(app_data) = env.get("APPDATA").map(|v| v.trim()).filter(|v| !v.is_empty()) {
            out.push(Path::new(app_data).join("Xiaomi MiMo").join(&partition).join("Network").join("Cookies"));
        }
        out.push(
            home.join("AppData").join("Roaming").join("Xiaomi MiMo").join(&partition).join("Network").join("Cookies"),
        );
        return out;
    }
    Vec::new()
}

fn desktop_failure(status: &str, user_id: &str) -> DesktopRead {
    DesktopRead { ok: false, status: status.into(), user_id: user_id.into(), cookie_header: String::new() }
}

/// `(name, value, encrypted_value)` of one stored cookie.
type CookieRow = (String, Option<String>, Option<Vec<u8>>);

/// `readMimoDesktopSession` over `readMimoDesktopAccount`: only the two
/// allowlisted account cookies of `.account.xiaomi.com` leave the store.
pub fn read_desktop_session(candidates: &[PathBuf]) -> DesktopRead {
    if candidates.is_empty() {
        return desktop_failure("notConfigured", "");
    }
    let mut stat_failure = false;
    let db = candidates.iter().find(|c| match std::fs::metadata(c) {
        Ok(m) => m.is_file(),
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                stat_failure = true;
            }
            false
        }
    });
    let Some(db) = db else { return desktop_failure(if stat_failure { "unavailable" } else { "notConfigured" }, "") };
    let rows = (|| -> rusqlite::Result<Vec<CookieRow>> {
        let conn = rusqlite::Connection::open_with_flags(
            db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?;
        let mut stmt =
            conn.prepare("SELECT name, value, encrypted_value FROM cookies WHERE host_key = ?1 AND name IN (?2, ?3)")?;
        let rows = stmt.query_map(
            rusqlite::params![MIMO_ACCOUNT_COOKIE_HOST, MIMO_ACCOUNT_COOKIE_NAMES[0], MIMO_ACCOUNT_COOKIE_NAMES[1]],
            |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<Vec<u8>>>(2)?)),
        )?;
        rows.collect()
    })();
    let Ok(rows) = rows else { return desktop_failure("unavailable", "") };
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    let mut sealed: Vec<String> = Vec::new();
    for (name, value, encrypted) in rows {
        let value = value.unwrap_or_default().trim().to_string();
        if !value.is_empty() {
            values.insert(name, value);
        } else if encrypted.is_some_and(|e| !e.is_empty()) {
            sealed.push(name);
        }
    }
    let missing: Vec<&str> = MIMO_ACCOUNT_COOKIE_NAMES.iter().copied().filter(|n| !values.contains_key(*n)).collect();
    if missing.iter().any(|n| sealed.iter().any(|s| s == n)) {
        return desktop_failure("unavailable", "");
    }
    let user_id = values.get("userId").cloned().unwrap_or_default();
    if values.is_empty() {
        return desktop_failure("notConfigured", "");
    }
    if !missing.is_empty() {
        return desktop_failure("unauthorized", &user_id);
    }
    DesktopRead {
        ok: true,
        status: String::new(),
        cookie_header: MIMO_ACCOUNT_COOKIE_NAMES
            .iter()
            .map(|n| format!("{n}={}", values[*n]))
            .collect::<Vec<_>>()
            .join("; "),
        user_id: user_id.trim().to_string(),
    }
}

// ---------------------------------------------------------------------------
// Spend history (`spendHistory.js`)
// ---------------------------------------------------------------------------

fn shared_data_dir(env: &Env) -> Option<PathBuf> {
    if let Some(dir) = env.get("TOKEN_MONITOR_SHARED_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    let home = home(env)?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library").join("Application Support").join("Token Monitor")
    } else if cfg!(windows) {
        env.get("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.join("AppData").join("Roaming"))
            .join("Token Monitor")
    } else {
        env.get("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or(home.join(".config"))
            .join("Token Monitor")
    })
}

fn local_day_key(ms: i64) -> String {
    Local.timestamp_millis_opt(ms).single().map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default()
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// `recordMimoCumulativeSpend`: Today/Week from positive deltas of the
/// console's cumulative total.
fn record_cumulative_spend(
    account_key: &str,
    currency: &str,
    total: Option<f64>,
    now: i64,
    path: &Path,
) -> Option<Map<String, Value>> {
    let wanted = currency.trim();
    let total = total.filter(|t| t.is_finite())?;
    if account_key.is_empty() || wanted.is_empty() {
        return None;
    }
    let total = total.max(0.0);
    let mut store: Value =
        std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or(Value::Null);
    if !store.get("accounts").is_some_and(Value::is_object) {
        store = json!({ "version": 1, "accounts": {} });
    }
    let mut entry = store["accounts"].get(account_key).cloned().unwrap_or(Value::Null);
    let mut changed = false;
    if entry.is_object() && entry.get("currency").and_then(Value::as_str).unwrap_or("") != wanted {
        entry = Value::Null;
        changed = true;
    }
    if !entry.is_object() {
        entry = json!({ "lastTotal": null, "currency": wanted, "dailySpend": {}, "trackingSince": now });
        changed = true;
    }
    if !entry.get("dailySpend").is_some_and(Value::is_object) {
        entry["dailySpend"] = json!({});
        changed = true;
    }
    match as_number(entry.get("lastTotal")) {
        None => {
            entry["lastTotal"] = json!(total);
            changed = true;
        }
        Some(last) if last != total => {
            let consumed = (total - last).max(0.0);
            let day = local_day_key(now);
            let prior = entry["dailySpend"].get(&day).and_then(Value::as_f64).unwrap_or(0.0);
            entry["dailySpend"][&day] = json!(round2(prior + consumed));
            entry["lastTotal"] = json!(total);
            changed = true;
        }
        _ => {}
    }
    let cutoff = local_day_key(now - MIMO_SPEND_RETENTION_MS);
    let daily = entry["dailySpend"].as_object().cloned().unwrap_or_default();
    let pruned: Map<String, Value> =
        daily.iter().filter(|(k, _)| k.as_str() >= cutoff.as_str()).map(|(k, v)| (k.clone(), v.clone())).collect();
    if pruned.len() != daily.len() {
        entry["dailySpend"] = Value::Object(pruned.clone());
        changed = true;
    }
    store["accounts"][account_key] = entry.clone();
    if changed {
        // Best effort, atomically, into this app's own `rs-` file.
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
        if std::fs::write(&tmp, serde_json::to_vec_pretty(&store).unwrap_or_default()).is_ok() {
            let _ = std::fs::rename(&tmp, path);
        }
    }
    let today = local_day_key(now);
    let week_start = Local.timestamp_millis_opt(now).single().map(|d| {
        let midnight = Local.with_ymd_and_hms(d.year(), d.month(), d.day(), 0, 0, 0).earliest().unwrap_or(d);
        (midnight - chrono::Duration::days(6)).timestamp_millis()
    });
    let week_key = week_start.map(local_day_key).unwrap_or_default();
    let daily = entry["dailySpend"].as_object().cloned().unwrap_or_default();
    let week: f64 = daily.iter().filter(|(k, _)| k.as_str() >= week_key.as_str()).filter_map(|(_, v)| v.as_f64()).sum();
    let mut out = Map::new();
    out.insert("todaySpend".into(), json!(daily.get(&today).and_then(Value::as_f64).unwrap_or(0.0)));
    out.insert("weekSpend".into(), json!(round2(week)));
    out.insert("trackingSince".into(), entry["trackingSince"].clone());
    Some(out)
}

// ---------------------------------------------------------------------------
// Fetch (`fetchMimoLimits`)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum ConsoleLane {
    Account(Value),
    Discovered(DesktopRead),
}

#[derive(Debug, Clone)]
struct Entry {
    account_key: String,
    membership_key: String,
    user_id: String,
    console: Option<ConsoleLane>,
    membership: Option<DesktopRead>,
}

/// `normalizeMimoManagedAccounts`.
fn normalize_managed_accounts(value: Option<&Value>) -> Vec<Value> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for item in value.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if !item.is_object() || item.get("enabled") == Some(&json!(false)) {
            continue;
        }
        let cookie = normalize_mimo_cookie_header(item.get("cookieHeader").and_then(Value::as_str).unwrap_or(""));
        let key = {
            let k = clean_text(item.get("accountKey"));
            if !k.is_empty() {
                k
            } else if cookie.is_empty() {
                String::new()
            } else {
                mimo_account_key(&cookie, "")
            }
        };
        if key.is_empty() || seen.contains(&key) {
            continue;
        }
        seen.push(key.clone());
        let mut account = item.clone();
        account["accountKey"] = json!(key);
        account["cookieHeader"] = json!(cookie);
        out.push(account);
    }
    out
}

fn collect_credentials(
    options: &ProbeOptions,
    scope: Option<&tm_core::limits::RefreshScope>,
    desktop: &DesktopRead,
) -> Result<Vec<Entry>, ProbeError> {
    let mut entries: Vec<Entry> = Vec::new();
    let entry_for = |entries: &mut Vec<Entry>, user_id: &str, preferred: &str| -> Option<usize> {
        let identity = user_id.trim().to_string();
        if !identity.is_empty()
            && let Some(i) = entries.iter().position(|e| e.user_id == identity)
        {
            return Some(i);
        }
        let key = if !preferred.is_empty() {
            preferred.to_string()
        } else if !identity.is_empty() {
            mimo_account_key("", &identity)
        } else {
            return None;
        };
        let index = match entries.iter().position(|e| e.account_key == key) {
            Some(i) => i,
            None => {
                entries.push(Entry {
                    account_key: key,
                    membership_key: if identity.is_empty() {
                        String::new()
                    } else {
                        mimo_membership_account_key(&identity)
                    },
                    user_id: identity.clone(),
                    console: None,
                    membership: None,
                });
                entries.len() - 1
            }
        };
        if !identity.is_empty() && entries[index].user_id.is_empty() {
            entries[index].user_id = identity.clone();
            entries[index].membership_key = mimo_membership_account_key(&identity);
        }
        Some(index)
    };
    let stored = options.settings.get("mimoManagedAccounts");
    let mut disabled_keys = Vec::new();
    let mut disabled_users = Vec::new();
    for account in stored.and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]) {
        if !account.is_object() || account.get("enabled") != Some(&json!(false)) {
            continue;
        }
        let key = clean_text(account.get("accountKey"));
        let user = cookie_map(account.get("cookieHeader").and_then(Value::as_str).unwrap_or(""))
            .remove("userId")
            .unwrap_or_default();
        if !key.is_empty() {
            disabled_keys.push(key);
        }
        if !user.trim().is_empty() {
            disabled_users.push(user.trim().to_string());
        }
    }
    let mut accounts = normalize_managed_accounts(stored);
    if let Some(scope) = scope {
        let has_identifier =
            !scope.account_key.is_empty() || !scope.account_email.is_empty() || !scope.account_label.is_empty();
        if !has_identifier && accounts.len() > 1 {
            return Err(ProbeError::unavailable("MiMo limit refresh scope requires an account identifier"));
        }
        accounts.retain(|a| {
            if !scope.account_key.is_empty() {
                clean_text(a.get("accountKey")) == scope.account_key
            } else if !scope.account_email.is_empty() {
                a.get("accountEmail").and_then(Value::as_str) == Some(scope.account_email.as_str())
            } else if !scope.account_label.is_empty() {
                a.get("accountLabel").and_then(Value::as_str) == Some(scope.account_label.as_str())
            } else {
                true
            }
        });
    }
    for account in accounts {
        let user = cookie_map(account.get("cookieHeader").and_then(Value::as_str).unwrap_or(""))
            .remove("userId")
            .unwrap_or_default();
        if let Some(i) = entry_for(&mut entries, &user, &clean_text(account.get("accountKey"))) {
            entries[i].console = Some(ConsoleLane::Account(account));
        }
    }
    if !desktop.user_id.is_empty()
        && let Some(i) = entry_for(&mut entries, &desktop.user_id, "")
    {
        let disabled = disabled_keys.contains(&entries[i].account_key) || disabled_users.contains(&desktop.user_id);
        if entries[i].console.is_none() && !disabled {
            entries[i].console = Some(ConsoleLane::Discovered(desktop.clone()));
        }
        entries[i].membership = Some(desktop.clone());
    }
    entries.retain(|e| match scope {
        None => true,
        Some(s) if !s.account_key.is_empty() => s.account_key == e.account_key || s.account_key == e.membership_key,
        Some(s) => {
            let account = match &e.console {
                Some(ConsoleLane::Account(a)) => Some(a),
                _ => None,
            };
            if !s.account_email.is_empty() {
                account.is_some_and(|a| a.get("accountEmail").and_then(Value::as_str) == Some(s.account_email.as_str()))
            } else if !s.account_label.is_empty() {
                account.is_some_and(|a| a.get("accountLabel").and_then(Value::as_str) == Some(s.account_label.as_str()))
            } else {
                true
            }
        }
    });
    Ok(entries)
}

fn account_suffix(account_key: &str) -> String {
    let raw = account_key.trim();
    let raw = if raw.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("sha256:")) { &raw[7..] } else { raw };
    let fingerprint: String = raw.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if fingerprint.is_empty() { String::new() } else { format!("MiMo {}", &fingerprint[..fingerprint.len().min(7)]) }
}

/// `mimoEntryIdentity`: display identity, remembered across scoped
/// refreshes in the provider runtime state.
fn entry_identity(entry: &Entry, console_row: Option<&Value>, ctx: &ProbeContext) -> (String, String) {
    let account = match &entry.console {
        Some(ConsoleLane::Account(a)) => a.clone(),
        _ => Value::Null,
    };
    let pick = |key: &str| {
        let v = console_row.map(|r| clean_text(r.get(key))).unwrap_or_default();
        if v.is_empty() { clean_text(account.get(key)) } else { v }
    };
    let email = pick("accountEmail");
    let raw_name = pick("accountName");
    let suffix = account_suffix(&entry.account_key);
    let reserve = 64usize.saturating_sub(suffix.chars().count() + if suffix.is_empty() { 0 } else { 3 });
    let profile: String = raw_name.chars().take(reserve).collect();
    let name = if profile.is_empty() {
        suffix.clone()
    } else if suffix.is_empty() {
        profile
    } else {
        format!("{profile} · {suffix}")
    };
    let mut cache =
        ctx.runtime_state.get(MIMO_ACCOUNT_METADATA_STATE_KEY).filter(Value::is_object).unwrap_or(json!({}));
    let remembered = cache.get(&entry.account_key).cloned().unwrap_or(Value::Null);
    let email = if email.is_empty() { clean_text(remembered.get("email")) } else { email };
    let name = if !raw_name.is_empty() {
        name
    } else {
        let r = clean_text(remembered.get("name"));
        if r.is_empty() { suffix } else { r }
    };
    if !email.is_empty() || !name.is_empty() {
        cache[&entry.account_key] = json!({ "email": email, "name": name });
        ctx.runtime_state.set(MIMO_ACCOUNT_METADATA_STATE_KEY, cache);
    }
    (email, name)
}

struct EntryResult {
    console_row: Option<Value>,
    console_failure: Option<String>,
    membership: Option<MembershipResult>,
}

fn console_side(
    entry: &Entry,
    ctx: &ProbeContext,
    store: Option<&Path>,
    now: i64,
) -> Result<(Option<Value>, Option<String>), ProbeError> {
    match &entry.console {
        None => Ok((None, None)),
        Some(ConsoleLane::Account(account)) => Ok((Some(fetch_mimo_account(account, ctx, store, now)?), None)),
        Some(ConsoleLane::Discovered(desktop)) => {
            if !desktop.ok {
                return Ok((None, Some(desktop.status.clone())));
            }
            match mint_service_session(
                ctx,
                MIMO_API_BASE_URL,
                MIMO_CONSOLE_ENTRY,
                &desktop.cookie_header,
                read_console_status,
                now,
            )? {
                Minted::Failed(status) => Ok((None, Some(status.to_string()))),
                Minted::Ok { cookie_header, .. } => {
                    let account = json!({ "userId": desktop.user_id, "accountKey": entry.account_key, "source": "local",
                        "sourceDetail": "app", "cookieHeader": cookie_header });
                    Ok((Some(fetch_mimo_account(&account, ctx, store, now)?), None))
                }
            }
        }
    }
}

fn membership_side(entry: &Entry, ctx: &ProbeContext, now: i64) -> Result<Option<MembershipResult>, ProbeError> {
    let Some(membership) = &entry.membership else { return Ok(None) };
    if !membership.ok {
        let status = if membership.status.is_empty() { "unavailable" } else { membership.status.as_str() };
        return Ok(Some(MembershipResult::failed(status)));
    }
    fetch_membership(ctx, &membership.cookie_header, now).map(Some)
}

fn rows_for_entry(entry: &Entry, result: EntryResult, updated_at: &str, ctx: &ProbeContext) -> Vec<Value> {
    let mut rows = Vec::new();
    let (email, name) = entry_identity(entry, result.console_row.as_ref(), ctx);
    if let Some(mut row) = result.console_row {
        row["accountKey"] = json!(entry.account_key);
        row["accountName"] = json!(name);
        row["accountEmail"] = json!(email);
        row["accountLabel"] = json!(MIMO_CONSOLE_PRODUCT);
        if clean_text(row.get("updatedAt")).is_empty() {
            row["updatedAt"] = json!(updated_at);
        }
        rows.push(row);
    } else if let Some(status) = result.console_failure {
        rows.push(status_provider(
            &status,
            updated_at,
            &json!({
                "accountKey": entry.account_key, "accountName": name, "accountEmail": email,
                "accountLabel": MIMO_CONSOLE_PRODUCT, "source": "local", "sourceDetail": "app"
            }),
        ));
    }
    let Some(membership) = result.membership else { return rows };
    if membership.status == "notConfigured" {
        return rows;
    }
    if !membership.ok {
        rows.push(status_provider(
            &membership.status,
            updated_at,
            &json!({
                "accountKey": entry.membership_key, "accountName": name, "accountEmail": email,
                "accountLabel": MIMO_DESKTOP_MEMBERSHIP_PRODUCT, "source": "local", "sourceDetail": "app"
            }),
        ));
        return rows;
    }
    let Some(plan) = membership.plan else { return rows };
    let label = membership_plan_label(&plan);
    rows.push(json!({
        "provider": "mimo", "source": "local", "sourceDetail": "app", "status": "ok", "updatedAt": updated_at,
        "accountKey": entry.membership_key, "accountName": name, "accountEmail": email,
        "accountLabel": MIMO_DESKTOP_MEMBERSHIP_PRODUCT, "planLabel": label,
        "windows": [{ "kind": "weekly", "usedPercent": (100.0 - plan.percent).max(0.0), "resetsAt": plan.resets_at, "productId": "membership" }]
    }));
    rows
}

fn append_desktop_removals(
    mut rows: Vec<Value>,
    desktop: &DesktopRead,
    options: &ProbeOptions,
    scoped: bool,
) -> Vec<Value> {
    if scoped || !(desktop.ok || desktop.status == "notConfigured" || desktop.status == "unauthorized") {
        return rows;
    }
    let represented: Vec<String> =
        rows.iter().map(|r| clean_text(r.get("accountKey"))).filter(|k| !k.is_empty()).collect();
    let mut previous: Vec<String> = Vec::new();
    for row in &options.previous_limits {
        let key = row.account_key.trim().to_string();
        if row.provider == "mimo" && row.source_detail == "app" && !key.is_empty() && !previous.contains(&key) {
            previous.push(key);
        }
    }
    for key in previous {
        if !represented.contains(&key) {
            rows.push(json!({ "provider": "mimo", "accountKey": key, "removed": true }));
        }
    }
    rows
}

/// `fetchMimoLimits`.
pub fn fetch_mimo_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    desktop: &DesktopRead,
    store: Option<&Path>,
    now: i64,
) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_from_ms(now);
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "mimo");
    let entries = collect_credentials(options, scope, desktop)?;
    let empty = |rows: Vec<Value>| append_desktop_removals(rows, desktop, options, scope.is_some());
    if entries.is_empty() {
        if desktop.status == "unavailable" || desktop.status == "unauthorized" {
            let unauthorized = desktop.status == "unauthorized";
            let row = status_provider(
                &desktop.status,
                &updated_at,
                &json!({
                    "accountKey": if unauthorized { unattributed_desktop_key() } else { String::new() },
                    "accountLabel": if unauthorized { MIMO_DESKTOP_MEMBERSHIP_PRODUCT } else { "" },
                    "source": "local", "sourceDetail": "app"
                }),
            );
            return Ok(empty(vec![row]));
        }
        return Ok(empty(if scope.is_some() {
            Vec::new()
        } else {
            vec![status_provider("notConfigured", &updated_at, &json!({}))]
        }));
    }
    let mut rows = Vec::new();
    for entry in &entries {
        let (console_lane, membership_lane) = match scope {
            None => (true, true),
            Some(s) if !s.account_key.trim().is_empty() => {
                let key = s.account_key.trim();
                (key == entry.account_key, key == entry.membership_key)
            }
            Some(s) if !s.account_email.is_empty() || !s.account_label.is_empty() => (true, false),
            Some(_) => (true, true),
        };
        let (console, membership) = std::thread::scope(|sc| {
            let membership = membership_lane.then(|| sc.spawn(|| membership_side(entry, ctx, now)));
            let console = if console_lane { console_side(entry, ctx, store, now) } else { Ok((None, None)) };
            let membership =
                membership.map(|j| j.join().unwrap_or_else(|_| Err(ProbeError::unavailable("worker panicked"))));
            (console, membership)
        });
        let (console_row, console_failure) = console?;
        let membership = match membership {
            None => None,
            Some(r) => r?,
        };
        let entry_rows =
            rows_for_entry(entry, EntryResult { console_row, console_failure, membership }, &updated_at, ctx);
        rows.extend(match scope {
            None => entry_rows,
            Some(s) if !s.account_key.trim().is_empty() => {
                entry_rows.into_iter().filter(|r| clean_text(r.get("accountKey")) == s.account_key.trim()).collect()
            }
            Some(_) => {
                let console = entry_rows.iter().find(|r| clean_text(r.get("accountKey")) == entry.account_key).cloned();
                console.map(|c| vec![c]).unwrap_or_else(|| entry_rows.into_iter().take(1).collect())
            }
        });
    }
    if rows.is_empty() && scope.is_none() {
        rows.push(status_provider("notConfigured", &updated_at, &json!({})));
    }
    Ok(empty(rows))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    const NOW: i64 = 1_789_000_000_000;

    fn api(path: &str) -> String {
        format!("{MIMO_API_BASE_URL}{path}")
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-mimo-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn console_fixtures(fixtures: &FixtureTransport) {
        fixtures.respond_json(
            &api("/balance"),
            200,
            &json!({ "code": 0, "data": { "balance": "12.5", "currency": "cny" } }),
        );
        fixtures.respond_json(
            &api("/userProfile"),
            200,
            &json!({ "code": 0, "data": { "email": "a@b.c", "nickName": "Ada" } }),
        );
        fixtures.respond_json(
            &api("/tokenPlan/detail"),
            200,
            &json!({ "code": 0, "data": { "planCode": "pro", "planStatus": "active",
            "currentPeriodEnd": "2026-10-01 00:00:00" } }),
        );
        fixtures.respond_json(
            &api("/tokenPlan/usage"),
            200,
            &json!({ "code": 0, "data": { "monthUsage": { "items": [
            { "name": "month_total_token", "used": 25, "limit": 100, "percent": 0.25 } ] } } }),
        );
        fixtures.respond_json(
            &api("/usage"),
            200,
            &json!({ "code": 0, "data": { "costUsage": { "totalCost": 3.5, "currentMonthCost": 1.25 } } }),
        );
    }

    fn managed(cookie: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings
            .insert("mimoManagedAccounts".into(), json!([{ "id": "m1", "cookieHeader": cookie, "enabled": true }]));
        o
    }

    fn no_desktop() -> DesktopRead {
        desktop_failure("notConfigured", "")
    }

    #[test]
    fn cookies_and_keys() {
        assert_eq!(
            normalize_mimo_cookie_header("Cookie: userId=42; other=x; mimo-mi-st_serviceToken=t; api-platform_ph=old"),
            "mimo-mi-st_serviceToken=t; userId=42"
        );
        assert_eq!(
            normalize_mimo_cookie_header("userId=42; api-platform_serviceToken=old"),
            "api-platform_serviceToken=old; userId=42"
        );
        assert_eq!(normalize_mimo_cookie_header("mimo-mi-st_serviceToken=t"), "");
        assert_eq!(mimo_account_key("userId=42", ""), hash_key(&["mimo:42"]));
        assert_eq!(mimo_account_key("", "42"), mimo_account_key("userId=42; x=1", ""));
        assert_ne!(mimo_membership_account_key("42"), mimo_account_key("", "42"));
        assert_eq!(mimo_endpoint_iso("2026-10-01 00:00:00").as_deref(), Some("2026-10-01T00:00:00.000Z"));
        assert_eq!(mimo_endpoint_iso("2026-10-01T08:00:00+08:00").as_deref(), Some("2026-10-01T00:00:00.000Z"));
    }

    #[test]
    fn parses_console_payloads() {
        let d = parse_mimo_plan_detail(
            &json!({ "data": { "planCode": "pro", "currentPeriodEnd": "2026-10-01 00:00:00" } }),
            NOW,
        );
        assert!(d.active && !d.expired);
        let d = parse_mimo_plan_detail(&json!({ "planCode": "pro", "currentPeriodEnd": "2026-01-01 00:00:00" }), NOW);
        assert!(!d.active && d.expired);
        let d = parse_mimo_plan_detail(&json!({ "planCode": "no plan", "status": "active" }), NOW);
        assert!(!d.active && !d.expired);
        assert_eq!(
            parse_mimo_plan_usage(&json!({ "monthUsage": { "items": [{ "name": "other" }] } })),
            (None, None, None)
        );
        // An over-consumed ratio saturates instead of reading as a percentage.
        assert_eq!(parse_mimo_plan_usage(&json!({ "monthUsage": { "percent": 1.005 } })).2, Some(100.0));
        assert_eq!(
            parse_mimo_spend(&json!({ "data": { "costUsage": { "total_cost": "1,234.5" } } }))["allTimeSpend"],
            1234.5
        );
        assert_eq!(parse_mimo_balance(&json!({ "data": { "balance": "$9" } }))["amount"], 9.0);
    }

    #[test]
    fn managed_console_account_row() {
        let fixtures = FixtureTransport::new();
        console_fixtures(&fixtures);
        let store = scratch("spend").join(MIMO_SPEND_FILE);
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let cookie = "userId=42; mimo-mi-st_serviceToken=tok";
        let rows = fetch_mimo_limits(&managed(cookie), &ctx, &no_desktop(), Some(&store), NOW).unwrap();
        assert_eq!(rows.len(), 1);
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.source_detail.as_str()), ("ok", "web", "managed"));
        assert_eq!(
            (p.account_label.as_str(), p.plan_label.as_str(), p.account_email.as_str()),
            ("Console", "pro", "a@b.c")
        );
        assert_eq!(p.account_key, mimo_account_key("", "42"));
        assert!(rows[0]["accountName"].as_str().unwrap().starts_with("Ada · MiMo "));
        assert_eq!(p.windows.len(), 2);
        assert_eq!((p.windows[0].label.as_str(), p.windows[0].used_percent), ("Token Plan", Some(25.0)));
        assert_eq!(rows[0]["balance"]["monthSpend"], 1.25);
        assert_eq!(rows[0]["balance"]["todaySpend"], 0.0);
        let headers = &fixtures.requests.lock().unwrap()[0].headers;
        assert!(headers.contains(&("Cookie".into(), "mimo-mi-st_serviceToken=tok; userId=42".into())));
        assert!(headers.contains(&("Origin".into(), "https://mimo.mi.com".into())));
        assert!(store.exists());

        // Statuses.
        for (resp, status) in [
            (Response::new(401, vec![], Vec::new()), "unauthorized"),
            (Response::new(302, vec![], Vec::new()), "unauthorized"),
            (Response::new(429, vec![], Vec::new()), "sourceRateLimited"),
            (Response::new(500, vec![], Vec::new()), "unavailable"),
        ] {
            let fixtures = FixtureTransport::new();
            fixtures.respond(&api("/balance"), Ok(resp));
            let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
            assert_eq!(
                fetch_mimo_limits(&managed(cookie), &ctx, &no_desktop(), None, NOW).unwrap()[0]["status"],
                status
            );
        }
        // A legacy cookie keeps its account and reports an expired session without a request.
        let fixtures = FixtureTransport::new();
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let rows =
            fetch_mimo_limits(&managed("userId=42; api-platform_serviceToken=old"), &ctx, &no_desktop(), None, NOW)
                .unwrap();
        assert_eq!(rows[0]["status"], "unauthorized");
        assert!(fixtures.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn spend_history_tracks_positive_deltas() {
        let store = scratch("history").join(MIMO_SPEND_FILE);
        let first = record_cumulative_spend("k", "CNY", Some(10.0), NOW, &store).unwrap();
        assert_eq!((first["todaySpend"].as_f64(), first["trackingSince"].as_i64()), (Some(0.0), Some(NOW)));
        let second = record_cumulative_spend("k", "CNY", Some(12.345), NOW + 1000, &store).unwrap();
        assert_eq!((second["todaySpend"].as_f64(), second["weekSpend"].as_f64()), (Some(2.35), Some(2.35)));
        let refund = record_cumulative_spend("k", "CNY", Some(5.0), NOW + 2000, &store).unwrap();
        assert_eq!(refund["todaySpend"].as_f64(), Some(2.35));
        let rebased = record_cumulative_spend("k", "USD", Some(1.0), NOW + 3000, &store).unwrap();
        assert_eq!(rebased["todaySpend"].as_f64(), Some(0.0));
        assert!(record_cumulative_spend("k", "", Some(1.0), NOW, &store).is_none());
    }

    #[test]
    fn desktop_store_and_membership_exchange() {
        let dir = scratch("desktop");
        let db = dir.join("Cookies");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch("CREATE TABLE cookies (host_key TEXT, name TEXT, value TEXT, encrypted_value BLOB);")
            .unwrap();
        conn.execute("INSERT INTO cookies VALUES ('.account.xiaomi.com', 'userId', '42', x'')", []).unwrap();
        conn.execute("INSERT INTO cookies VALUES ('.xiaomi.com', 'passToken', 'wrong-host', x'')", []).unwrap();
        assert_eq!(read_desktop_session(std::slice::from_ref(&db)), desktop_failure("unauthorized", "42"));
        conn.execute("INSERT INTO cookies VALUES ('.account.xiaomi.com', 'passToken', 'pt', x'')", []).unwrap();
        drop(conn);
        let desktop = read_desktop_session(std::slice::from_ref(&db));
        assert_eq!(
            (desktop.ok, desktop.cookie_header.as_str(), desktop.user_id.as_str()),
            (true, "passToken=pt; userId=42", "42")
        );
        assert_eq!(read_desktop_session(&[dir.join("missing")]).status, "notConfigured");

        // Membership: 401 names the login URL, the login hop redirects back
        // with the service cookie, and the answer arrives on the service host.
        let fixtures = FixtureTransport::new();
        let me = format!("{MIMO_MEMBERSHIP_BASE_URL}{MIMO_MEMBERSHIP_ENTRY}");
        fixtures.respond(
            &me,
            Ok(Response::new(
                401,
                vec![],
                br#"{"loginUrl":"https://account.xiaomi.com/pass/serviceLogin?sid=mimo"}"#.to_vec(),
            )),
        );
        fixtures
            .respond(&me, Ok(Response::new(200, vec![], br#"{"code":0,"data":{"userId":42,"region":"CN"}}"#.to_vec())));
        fixtures.respond(
            "https://account.xiaomi.com/pass/serviceLogin?sid=mimo",
            Ok(Response::new(
                302,
                vec![("Location".into(), "https://mimo-server-cn.xiaomimimo.com/api/sts?ticket=1".into())],
                Vec::new(),
            )),
        );
        fixtures.respond(
            "https://mimo-server-cn.xiaomimimo.com/api/sts?ticket=1",
            Ok(Response::new(
                302,
                vec![
                    ("Set-Cookie".into(), "serviceToken=svc; Path=/; Secure".into()),
                    ("Set-Cookie".into(), "mimo_ph=ph; Path=/api; Secure".into()),
                    ("Location".into(), me.clone()),
                ],
                Vec::new(),
            )),
        );
        fixtures.respond_json(&format!("{MIMO_MEMBERSHIP_BASE_URL}{MIMO_SUBSCRIPTION_ENTRY}"), 200, &json!({ "code": 0, "data": { "current": {
            "planCode": "mimo_pro", "planTier": 3, "endTime": "2026-12-01 00:00:00", "nextResetTime": "2026-09-08 00:00:00", "percent": 70 } } }));
        // The console exchange is refused, so only the membership row is ok.
        fixtures.respond(&api("/balance"), Ok(Response::new(403, vec![], Vec::new())));
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let rows = fetch_mimo_limits(&ProbeOptions::default(), &ctx, &desktop, None, NOW).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!((rows[0]["status"].as_str(), rows[0]["sourceDetail"].as_str()), (Some("unauthorized"), Some("app")));
        let m = normalize_limit_provider(&rows[1]).unwrap();
        assert_eq!(
            (m.status.as_str(), m.account_label.as_str(), m.plan_label.as_str()),
            ("ok", "Desktop Membership", "Pro")
        );
        assert_eq!(m.account_key, mimo_membership_account_key("42"));
        assert_eq!(
            (m.windows[0].used_percent, m.windows[0].resets_at.as_deref()),
            (Some(30.0), Some("2026-09-08T00:00:00.000Z"))
        );
        let reqs = fixtures.requests.lock().unwrap();
        let sub = reqs.iter().find(|r| r.url.ends_with(MIMO_SUBSCRIPTION_ENTRY)).unwrap();
        let sub_cookie = sub.headers.iter().find(|(k, _)| k == "Cookie").map(|(_, v)| v.as_str()).unwrap_or("");
        assert!(sub_cookie.contains("serviceToken=svc") && sub_cookie.contains("mimo_ph=ph"), "{sub_cookie}");
        assert!(reqs.iter().all(|r| r.redirect == crate::http::Redirect::Manual));
        let login = reqs.iter().find(|r| r.url.contains("serviceLogin")).unwrap();
        assert!(login.headers.contains(&("Cookie".into(), "passToken=pt; userId=42".into())));
        assert!(!login.headers.iter().any(|(k, _)| k == "Origin"));
    }

    #[test]
    fn empty_and_removals() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let o = ProbeOptions {
            previous_limits: vec![
                normalize_limit_provider(&json!({ "provider": "mimo", "accountKey": "sha256:app",
            "sourceDetail": "app", "status": "ok" }))
                .unwrap(),
            ],
            ..Default::default()
        };
        let rows = fetch_mimo_limits(&o, &ctx, &no_desktop(), None, NOW).unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
        assert_eq!(rows[1], json!({ "provider": "mimo", "accountKey": "sha256:app", "removed": true }));
        let rows = fetch_mimo_limits(&o, &ctx, &desktop_failure("unavailable", ""), None, NOW).unwrap();
        assert_eq!(rows.len(), 1);
        let rows =
            fetch_mimo_limits(&ProbeOptions::default(), &ctx, &desktop_failure("unauthorized", ""), None, NOW).unwrap();
        assert_eq!(rows[0]["accountKey"], json!(unattributed_desktop_key()));
        let _ = Arc::new(());
        assert!(declaration().validate().is_ok());
    }

    #[test]
    fn membership_plan_reader() {
        assert_eq!(read_membership_plan(&json!({ "code": 0, "data": { "current": null } })), Ok(None));
        assert!(read_membership_plan(&json!({ "code": 0, "data": { "current": { "planCode": "x" } } })).is_err());
        let plan = read_membership_plan(
            &json!({ "data": { "current": { "planCode": "vendor_x", "planTier": 9, "endTime": "e",
            "nextResetTime": "2026-09-08T00:00:00Z", "percent": 120, "source": "INVITE" } } }),
        )
        .unwrap()
        .unwrap();
        assert_eq!((plan.percent, membership_plan_label(&plan)), (100.0, String::new()));
    }
}
