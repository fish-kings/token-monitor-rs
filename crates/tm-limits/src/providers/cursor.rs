//! Cursor limits (upstream `src/shared/providers/cursor/{account,limits,probe,auth,desktopState}.js`).
//!
//! Ported: the saved Cursor accounts tokscale keeps in
//! `~/.config/tokscale/cursor-credentials.json` (read-only, active account
//! first), the disabled-account filter, manual-ownership plus the Cursor
//! desktop sign-in check (`state.vscdb`, opened read-only) with retirement
//! of switched desktop accounts, the dashboard probe (`usage-summary`,
//! `auth/me` with its 1 h identity cache, legacy request usage, sand/Grok
//! Bot, plan info, prepaid billing and current-period usage for unified
//! plans) and the per-account window mapping.
//!
//! Not ported: adding/importing accounts (`runCursorLogin`,
//! `runCursorDesktopImport`, `tokscale cursor` subprocesses) — those are
//! login/sync flows and write tokscale's store; the Keychain consent record
//! (an upstream Token Monitor file), so an encrypted desktop token reads as
//! an unknown sign-in state (accounts stay listed). Requests go out with
//! `redirect: 'manual'`, so a redirect is a non-OK (`network`) answer.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms};

use super::codex::decode_jwt_payload;
use super::group_b_util::{date_value_iso, decode_uri_component, encode_uri_component, iso_ms, read_text_file};
use super::helpers::{clean_plan_text, display_plan_text, home_dir, platform};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const USAGE_SUMMARY_URL: &str = "https://cursor.com/api/usage-summary";
const AUTH_ME_URL: &str = "https://cursor.com/api/auth/me";
const REQUEST_USAGE_URL: &str = "https://cursor.com/api/usage";
const SAND_USAGE_URL: &str = "https://cursor.com/api/dashboard/get-sand-usage-status";
const PLAN_INFO_URL: &str = "https://cursor.com/api/dashboard/get-plan-info";
const PREPAID_BILLING_URL: &str = "https://cursor.com/api/dashboard/get-user-prepaid-billing";
const CURRENT_PERIOD_USAGE_URL: &str = "https://api2.cursor.sh/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
const REQUEST_TIMEOUT_MS: u64 = 15_000;
const SAND_TIMEOUT_MS: u64 = 5_000;
const USER_INFO_CACHE_KEY: &str = "cursor-user-info";
const USER_INFO_TTL_MS: i64 = 60 * 60_000;
const CURSOR_DESKTOP_TOKEN_KEY: &str = "cursorAuth/accessToken";
const CURSOR_SAFE_STORAGE_PREFIX: &str = "cursor-safe-storage:";
const CREDENTIALS_MAX_BYTES: u64 = 4 * 1024 * 1024;

/// The Cursor provider.
#[derive(Default)]
pub struct CursorLimits;

impl CursorLimits {
    pub fn new() -> Self {
        CursorLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "cursor",
            vec![
                AccountSource {
                    id: "desktop",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Complement,
                    products: &["cursor"],
                },
                AccountSource {
                    id: "manual",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["cursor"],
                },
            ],
        );
        decl.fields = vec![AccountField::setting("cursorDisabledAccountIds")];
        decl
    })
}

impl LimitsProvider for CursorLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let home = home_dir(&ctx.env).unwrap_or_default();
        let accounts = list_accounts(&home);
        let desktop_home = home.clone();
        let env = (*ctx.env).clone();
        let desktop = move || read_cursor_desktop_sign_in(&desktop_home, platform(), &env);
        fetch_cursor_limits(options, accounts, &desktop, &|account| probe(&account.session_token, ctx), now_ms())
    }
}

// ---------------------------------------------------------------------------
// Accounts (`auth.js`)
// ---------------------------------------------------------------------------

/// A saved Cursor account.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CursorAccount {
    pub id: String,
    pub session_token: String,
    pub user_id: Option<String>,
    pub label: Option<String>,
}

/// `canonicalCursorUserId`: the `user_…` id inside a value.
pub fn canonical_cursor_user_id(value: &str) -> String {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"user_[A-Za-z0-9_]+").expect("regex"))
        .find(value)
        .map(|m| m.as_str().to_string())
        .unwrap_or_default()
}

fn extract_user_id(token: &str) -> String {
    for sep in ["%3A%3A", "::"] {
        if token.contains(sep) {
            let head = token.split(sep).next().unwrap_or("").trim();
            let id = canonical_cursor_user_id(head);
            if !id.is_empty() {
                return id;
            }
        }
    }
    String::new()
}

fn user_id_from_access_token(token: &str) -> String {
    if token.split('.').count() != 3 {
        return String::new();
    }
    canonical_cursor_user_id(decode_jwt_payload(token).get("sub").and_then(Value::as_str).unwrap_or(""))
}

/// `normalizeCursorSessionToken(input)`.
pub fn normalize_cursor_session_token(input: &str) -> String {
    let mut token = input.trim().to_string();
    if token.is_empty() || token.len() > 16 * 1024 {
        return String::new();
    }
    if token.to_lowercase().starts_with("cookie:") {
        token = token[7..].trim().to_string();
    }
    static COOKIE: OnceLock<regex::Regex> = OnceLock::new();
    if let Some(c) = COOKIE
        .get_or_init(|| regex::Regex::new(r"(?i)WorkosCursorSessionToken=([^;\s]+)").expect("regex"))
        .captures(&token)
    {
        token = c[1].to_string();
    }
    if token.len() >= 2
        && ((token.starts_with('"') && token.ends_with('"')) || (token.starts_with('\'') && token.ends_with('\'')))
    {
        token = token[1..token.len() - 1].trim().to_string();
    }
    if token.is_empty() || token.chars().any(char::is_whitespace) {
        return String::new();
    }
    if let Some(sep) = token.find("::").filter(|i| *i > 0) {
        token = format!("{}%3A%3A{}", &token[..sep], &token[sep + 2..]);
    } else if !token.contains("%3A%3A") {
        let user = user_id_from_access_token(&token);
        if !user.is_empty() {
            token = format!("{user}%3A%3A{token}");
        }
    }
    token
}

/// `credentialsPath(home)`: tokscale's Cursor store.
pub fn credentials_path(home: &Path) -> PathBuf {
    home.join(".config").join("tokscale").join("cursor-credentials.json")
}

/// `listAccounts`: active account first, then by name.
pub fn list_accounts(home: &Path) -> Vec<CursorAccount> {
    let Ok(Some(text)) = read_text_file(&credentials_path(home), "Cursor credentials", CREDENTIALS_MAX_BYTES) else {
        return Vec::new();
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let Some(accounts) = parsed.get("accounts").and_then(Value::as_object) else { return Vec::new() };
    let active = parsed.get("activeAccountId").and_then(Value::as_str).unwrap_or("");
    let mut out: Vec<CursorAccount> = accounts
        .iter()
        .filter_map(|(id, acct)| {
            let token = acct.get("sessionToken").and_then(Value::as_str).filter(|t| !t.is_empty())?;
            (!id.is_empty()).then(|| CursorAccount {
                id: id.clone(),
                session_token: token.to_string(),
                user_id: acct.get("userId").and_then(Value::as_str).map(str::to_string),
                label: acct.get("label").and_then(Value::as_str).map(str::to_string),
            })
        })
        .collect();
    out.sort_by(|a, b| {
        let rank = |x: &CursorAccount| if x.id == active { 0 } else { 1 };
        let name = |x: &CursorAccount| x.label.clone().or(x.user_id.clone()).unwrap_or(x.id.clone()).to_lowercase();
        rank(a).cmp(&rank(b)).then_with(|| name(a).cmp(&name(b)))
    });
    out
}

/// `cursorDesktopStateCandidates`.
pub fn cursor_desktop_state_candidates(home: &Path, platform: &str, env: &Env) -> Vec<PathBuf> {
    let tail = |root: PathBuf| root.join("Cursor").join("User").join("globalStorage").join("state.vscdb");
    match platform {
        "darwin" => vec![tail(home.join("Library").join("Application Support"))],
        "win32" => {
            let mut out = Vec::new();
            if let Some(app) = env.get("APPDATA").map(|v| v.trim()).filter(|v| !v.is_empty()) {
                out.push(tail(PathBuf::from(app)));
            }
            let fallback = tail(home.join("AppData").join("Roaming"));
            if !out.contains(&fallback) {
                out.push(fallback);
            }
            out
        }
        _ => vec![tail(home.join(".config"))],
    }
}

/// The desktop sign-in state: `unknown`, `signed-out` or `signed-in` with a
/// user id.
#[derive(Debug, Clone, PartialEq)]
pub enum DesktopSignIn {
    Unknown,
    SignedOut,
    SignedIn(String),
}

fn read_desktop_access_token(db: &Path) -> Result<Option<String>, ()> {
    let conn = rusqlite::Connection::open_with_flags(
        db,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| ())?;
    let value: Option<String> = conn
        .query_row("SELECT value FROM ItemTable WHERE key = ?", [CURSOR_DESKTOP_TOKEN_KEY], |row| row.get(0))
        .map(Some)
        .or_else(|e| if matches!(e, rusqlite::Error::QueryReturnedNoRows) { Ok(None) } else { Err(()) })?;
    Ok(value.map(|v| v.trim().to_string()).filter(|v| !v.is_empty()))
}

/// `readCursorDesktopSignIn`.
pub fn read_cursor_desktop_sign_in(home: &Path, platform: &str, env: &Env) -> DesktopSignIn {
    let Some(db) = cursor_desktop_state_candidates(home, platform, env).into_iter().find(|p| p.is_file()) else {
        return DesktopSignIn::Unknown;
    };
    let token = match read_desktop_access_token(&db) {
        Ok(Some(t)) => t,
        Ok(None) => return DesktopSignIn::SignedOut,
        Err(()) => return DesktopSignIn::Unknown,
    };
    if token.to_lowercase().starts_with(CURSOR_SAFE_STORAGE_PREFIX) {
        return DesktopSignIn::Unknown;
    }
    let user = canonical_cursor_user_id(&extract_user_id(&normalize_cursor_session_token(&token)));
    if user.is_empty() { DesktopSignIn::Unknown } else { DesktopSignIn::SignedIn(user) }
}

/// `isCursorDetectedAccountCurrent`.
pub fn is_detected_account_current(desktop: &DesktopSignIn, user_id: &str, unauthorized: bool) -> bool {
    if unauthorized {
        return false;
    }
    match desktop {
        DesktopSignIn::SignedOut => false,
        DesktopSignIn::SignedIn(id) if !user_id.is_empty() && !id.is_empty() && id != user_id => false,
        _ => true,
    }
}

// ---------------------------------------------------------------------------
// Probe (`probe.js`)
// ---------------------------------------------------------------------------

fn num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

fn clamp_pct(n: Option<f64>) -> Option<f64> {
    n.map(|v| v.clamp(0.0, 100.0))
}

fn cents_to_usd(value: Option<f64>) -> f64 {
    value.map(|v| v.round() / 100.0).unwrap_or(0.0)
}

fn percent_from(used: Option<f64>, limit: Option<f64>) -> Option<f64> {
    let (u, l) = (used?, limit?);
    (l > 0.0).then(|| (u / l * 100.0).clamp(0.0, 100.0))
}

fn obj<'a>(v: &'a Value, key: &str) -> &'a Value {
    static EMPTY: OnceLock<Value> = OnceLock::new();
    match v.get(key) {
        Some(x) if x.is_object() => x,
        _ => EMPTY.get_or_init(|| json!({})),
    }
}

fn any_number(v: &Value, keys: &[&str]) -> bool {
    keys.iter().any(|k| num(v.get(*k)).is_some())
}

/// `parseGrokBotUsage`.
pub fn parse_grok_bot_usage(input: &Value) -> Value {
    let used = clamp_pct(num(input.get("usagePercent")));
    let start = date_value_iso(input.get("currentPeriodStart"));
    let resets = date_value_iso(input.get("nextResetTimestampUtc"));
    let (s, r) = (start.as_deref().and_then(parse_iso_ms), resets.as_deref().and_then(parse_iso_ms));
    let minutes = match (s, r) {
        (Some(s), Some(r)) if r > s => json!(((r - s) as f64 / 60_000.0).round()),
        _ => Value::Null,
    };
    json!({
        "usedPercent": used, "periodStart": start, "resetsAt": resets, "windowMinutes": minutes,
        "hasAvailableUsage": input.get("hasAvailableUsage").filter(|v| v.is_boolean()),
        "hasNonZeroIncludedLimit": input.get("hasNonZeroIncludedLimit") == Some(&Value::Bool(true)),
        "isUnified": input.get("isUnified") == Some(&Value::Bool(true)),
    })
}

fn int64(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => {
            let t = s.trim();
            let digits = t.strip_prefix('-').unwrap_or(t);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            t.parse::<f64>().ok().filter(|v| v.abs() <= 9_007_199_254_740_991.0)
        }
        _ => None,
    }
}

fn epoch_ms_iso(value: Option<&Value>) -> Option<String> {
    int64(value).filter(|ms| *ms > 0.0).and_then(iso_ms)
}

/// `parsePlanInfo`.
pub fn parse_plan_info(input: &Value) -> Value {
    let info = obj(input, "planInfo");
    let period = match info.get("includedUsagePeriod").and_then(Value::as_str) {
        Some("INCLUDED_USAGE_PERIOD_WEEKLY") => json!("weekly"),
        Some("INCLUDED_USAGE_PERIOD_MONTHLY") => json!("monthly"),
        _ => Value::Null,
    };
    json!({
        "isMerged": input.get("isMerged") == Some(&Value::Bool(true)),
        "planName": info.get("planName").filter(|v| v.is_string()),
        "includedUsagePeriod": period,
        "includedUsageResetsAt": epoch_ms_iso(info.get("includedUsageResetsAt")),
        "billingCycleEnd": epoch_ms_iso(info.get("billingCycleEnd")),
    })
}

/// `parsePrepaidBilling`.
pub fn parse_prepaid_billing(input: &Value) -> Value {
    let cents = match input.get("availableCents") {
        None => Some(0.0),
        v => int64(v),
    };
    json!({ "availableUsd": cents.map(|c| c.max(0.0) / 100.0) })
}

fn decimal(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

/// `parseCurrentPeriodUsage(...).totalPercentUsed`.
pub fn parse_current_period_percent(input: &Value) -> Option<f64> {
    clamp_pct(decimal(obj(input, "planUsage").get("totalPercentUsed")))
}

/// `parseUsageSummary(input, { requestUsage, unifiedPlan })`.
pub fn parse_usage_summary(summary: &Value, request_usage: &Value, unified_plan: bool) -> Value {
    let individual = obj(summary, "individualUsage");
    let plan = obj(individual, "plan");
    let on_demand = obj(individual, "onDemand");
    let overall = obj(individual, "overall");
    let team = obj(summary, "teamUsage");
    let team_on_demand = obj(team, "onDemand");
    let team_pooled = obj(team, "pooled");
    let plan_used = num(plan.get("used")).unwrap_or(0.0);
    let plan_limit = num(plan.get("limit")).unwrap_or(0.0);
    let (overall_used, overall_limit, overall_remaining) =
        (num(overall.get("used")), num(overall.get("limit")), num(overall.get("remaining")));
    let on_demand_used = num(on_demand.get("used")).unwrap_or(0.0);
    let on_demand_limit = num(on_demand.get("limit"));
    let on_demand_remaining = num(on_demand.get("remaining"));
    let (tod_used, tod_limit, tod_remaining) =
        (num(team_on_demand.get("used")), num(team_on_demand.get("limit")), num(team_on_demand.get("remaining")));
    let (pool_used, pool_limit, pool_remaining) =
        (num(team_pooled.get("used")), num(team_pooled.get("limit")), num(team_pooled.get("remaining")));
    let mut plan_percent = clamp_pct(num(plan.get("totalPercentUsed")));
    if plan_percent.is_none() {
        if plan_limit > 0.0 {
            plan_percent = percent_from(num(plan.get("used")), Some(plan_limit));
        } else if !unified_plan && overall_limit.is_some_and(|l| l > 0.0) {
            plan_percent = percent_from(overall_used, overall_limit);
        } else if !unified_plan && pool_limit.is_some_and(|l| l > 0.0) {
            plan_percent = percent_from(pool_used, pool_limit);
        }
    }
    let (mut r_used, mut r_limit) = (plan_used, plan_limit);
    let mut r_remaining = if plan.get("remaining").is_none() { None } else { num(plan.get("remaining")) };
    if r_limit <= 0.0 && r_used <= 0.0 {
        if let (Some(u), Some(l)) = (overall_used, overall_limit) {
            (r_used, r_limit, r_remaining) = (u, l, overall_remaining);
        } else if let (Some(u), Some(l)) = (pool_used, pool_limit) {
            (r_used, r_limit, r_remaining) = (u, l, pool_remaining);
        }
    }
    let usd = |v: Option<f64>| v.map(|x| cents_to_usd(Some(x)));
    let gpt4 =
        request_usage.get("gpt-4").filter(|v| tm_core::limits::model::truthy(v)).or_else(|| request_usage.get("gpt4"));
    let gpt4 = gpt4.cloned().unwrap_or(json!({}));
    let requests_used = num(gpt4.get("numRequestsTotal")).or_else(|| num(gpt4.get("numRequests")));
    let text_or_null = |k: &str| summary.get(k).filter(|v| v.is_string()).cloned().unwrap_or(Value::Null);
    json!({
        "planPercent": plan_percent,
        "autoPercent": clamp_pct(num(plan.get("autoPercentUsed"))),
        "apiPercent": clamp_pct(num(plan.get("apiPercentUsed"))),
        "planUsedUsd": cents_to_usd(Some(r_used)),
        "planLimitUsd": cents_to_usd(Some(r_limit)),
        "planRemainingUsd": usd(r_remaining),
        "onDemandPercent": percent_from(Some(on_demand_used), on_demand_limit),
        "onDemandUsedUsd": cents_to_usd(Some(on_demand_used)),
        "onDemandLimitUsd": usd(on_demand_limit),
        "onDemandRemainingUsd": usd(on_demand_remaining),
        "teamOnDemandPercent": percent_from(tod_used, tod_limit),
        "teamOnDemandUsedUsd": usd(tod_used),
        "teamOnDemandLimitUsd": usd(tod_limit),
        "teamOnDemandRemainingUsd": usd(tod_remaining),
        "teamPooledPercent": percent_from(pool_used, pool_limit),
        "teamPooledUsedUsd": usd(pool_used),
        "teamPooledLimitUsd": usd(pool_limit),
        "teamPooledRemainingUsd": usd(pool_remaining),
        "billingCycleEnd": text_or_null("billingCycleEnd"),
        "membershipType": text_or_null("membershipType"),
        "limitType": text_or_null("limitType"),
        "isUnlimited": summary.get("isUnlimited") == Some(&Value::Bool(true)),
        "hasPlanUsage": any_number(plan, &["used", "limit", "remaining", "totalPercentUsed", "autoPercentUsed", "apiPercentUsed"]),
        "hasOverallUsage": any_number(overall, &["used", "limit", "remaining"]),
        "hasOnDemandUsage": any_number(on_demand, &["used", "limit", "remaining"]),
        "hasTeamOnDemandUsage": any_number(team_on_demand, &["used", "limit", "remaining"]),
        "hasTeamPooledUsage": any_number(team_pooled, &["used", "limit", "remaining"]),
        "requestsUsed": requests_used,
        "requestsLimit": num(gpt4.get("maxRequestUsage")),
    })
}

/// A probe answer: `Ok((usage, user))` or the error kind
/// (`unauthorized`, `network`, `parse`).
pub type ProbeResult = Result<(Value, Value), String>;

fn session_access_token(session_token: &str) -> String {
    let Some(token) = decode_uri_component(session_token) else { return String::new() };
    let Some(sep) = token.find("::") else { return String::new() };
    let access = token[sep + 2..].trim();
    if access.split('.').count() == 3 { access.to_string() } else { String::new() }
}

enum Auth<'a> {
    Cookie(&'a str),
    Bearer(&'a str),
}

fn request_json(
    ctx: &ProbeContext,
    url: &str,
    auth: Auth<'_>,
    post: bool,
    extra: &[(&str, &str)],
    timeout_ms: u64,
) -> Result<Result<Value, String>, ProbeError> {
    let mut request = Request::get(url).timeout_ms(timeout_ms).manual_redirect();
    if post {
        request.method = reqwest::Method::POST;
        request.body = Some(b"{}".to_vec());
    }
    // `DEFAULT_HEADERS`, the call's own headers, then the credential; the
    // Referer is reduced to its origin for a cross-origin request.
    let referer =
        if url.starts_with("https://cursor.com/") { "https://cursor.com/dashboard" } else { "https://cursor.com/" };
    let mut headers: Vec<(String, String)> = vec![
        ("Accept".into(), "*/*".into()),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        ("Referer".into(), referer.into()),
        ("User-Agent".into(), BROWSER_USER_AGENT.into()),
    ];
    for (k, v) in extra {
        headers.retain(|(hk, _)| !hk.eq_ignore_ascii_case(k));
        headers.push((k.to_string(), v.to_string()));
    }
    match auth {
        Auth::Bearer(t) => headers.push(("Authorization".into(), format!("Bearer {t}"))),
        Auth::Cookie(t) => headers.push(("Cookie".into(), format!("WorkosCursorSessionToken={t}"))),
    }
    request.headers = headers;
    let response = match ctx.http.send(request) {
        Ok(r) => r,
        Err(e) if e.is_abort() => return Err(e),
        Err(_) => return Ok(Err("network".into())),
    };
    if !response.ok() {
        return Ok(Err(
            if response.status == 401 || response.status == 403 { "unauthorized" } else { "network" }.into()
        ));
    }
    Ok(serde_json::from_slice::<Value>(&response.body).map_err(|_| "parse".to_string()))
}

fn dashboard_rpc(ctx: &ProbeContext, url: &str, token: &str) -> Result<Result<Value, String>, ProbeError> {
    request_json(
        ctx,
        url,
        Auth::Cookie(token),
        true,
        &[("Accept", "application/json"), ("Content-Type", "application/json"), ("Origin", "https://cursor.com")],
        SAND_TIMEOUT_MS,
    )
}

fn user_cache_get(ctx: &ProbeContext, key: &str, now: i64) -> Option<Value> {
    let mut cache = ctx.runtime_state.get(USER_INFO_CACHE_KEY).unwrap_or(json!({}));
    if let Some(map) = cache.as_object_mut() {
        map.retain(|_, e| e["expiresAt"].as_i64().is_some_and(|x| x > now));
    }
    let hit = cache.get(key).map(|e| e["user"].clone());
    ctx.runtime_state.set(USER_INFO_CACHE_KEY, cache);
    hit
}

fn user_cache_update(ctx: &ProbeContext, key: &str, entry: Option<Value>) {
    let mut cache = ctx.runtime_state.get(USER_INFO_CACHE_KEY).unwrap_or(json!({}));
    if let Some(map) = cache.as_object_mut() {
        match entry {
            Some(e) => {
                map.insert(key.to_string(), e);
            }
            None => {
                map.remove(key);
            }
        }
    }
    ctx.runtime_state.set(USER_INFO_CACHE_KEY, cache);
}

fn parse_user_info(input: Option<&Value>) -> Value {
    let input = input.cloned().unwrap_or(json!({}));
    let s = |k: &str| input.get(k).filter(|v| v.is_string()).cloned().unwrap_or(Value::Null);
    json!({ "email": s("email"), "name": s("name"), "sub": s("sub") })
}

/// `probe(sessionToken, opts)`.
pub fn probe(session_token: &str, ctx: &ProbeContext) -> Result<ProbeResult, ProbeError> {
    if session_token.is_empty() {
        return Ok(Err("unauthorized".into()));
    }
    let now = now_ms();
    let cache_key = hash_key(&[session_token]);
    let cached_user = user_cache_get(ctx, &cache_key, now);
    let usage_result =
        request_json(ctx, USAGE_SUMMARY_URL, Auth::Cookie(session_token), false, &[], REQUEST_TIMEOUT_MS)?;
    let user_result = if cached_user.is_some() {
        None
    } else {
        Some(request_json(ctx, AUTH_ME_URL, Auth::Cookie(session_token), false, &[], REQUEST_TIMEOUT_MS)?)
    };
    let summary = match usage_result {
        Ok(v) => v,
        Err(kind) => {
            if kind == "unauthorized" {
                user_cache_update(ctx, &cache_key, None);
            }
            return Ok(Err(kind));
        }
    };
    let user =
        cached_user.clone().unwrap_or_else(|| parse_user_info(user_result.as_ref().and_then(|r| r.as_ref().ok())));
    let sub = user["sub"].as_str().unwrap_or("").to_string();
    if cached_user.is_none() && !sub.is_empty() && !ctx.cancel.is_cancelled() {
        user_cache_update(ctx, &cache_key, Some(json!({ "user": user, "expiresAt": now + USER_INFO_TTL_MS })));
    }
    let mut request_usage = Value::Null;
    if !sub.is_empty() {
        let url = format!("{REQUEST_USAGE_URL}?user={}", encode_uri_component(&sub));
        if let Ok(v) = request_json(ctx, &url, Auth::Cookie(session_token), false, &[], REQUEST_TIMEOUT_MS)? {
            request_usage = v;
        }
    }
    let grok_bot = dashboard_rpc(ctx, SAND_USAGE_URL, session_token)?.ok().map(|v| parse_grok_bot_usage(&v));
    let plan_info = dashboard_rpc(ctx, PLAN_INFO_URL, session_token)?.ok().map(|v| parse_plan_info(&v));
    let unified = match &plan_info {
        Some(p) => p["isMerged"] == Value::Bool(true),
        None => grok_bot.as_ref().is_some_and(|g| g["isUnified"] == Value::Bool(true)),
    };
    let mut prepaid = Value::Null;
    let mut period_percent = None;
    if unified {
        if let Ok(v) = dashboard_rpc(ctx, PREPAID_BILLING_URL, session_token)? {
            prepaid = parse_prepaid_billing(&v);
        }
        let access = session_access_token(session_token);
        if !access.is_empty()
            && let Ok(v) = request_json(
                ctx,
                CURRENT_PERIOD_USAGE_URL,
                Auth::Bearer(&access),
                true,
                &[
                    ("Accept", "application/json"),
                    ("Content-Type", "application/json"),
                    ("Connect-Protocol-Version", "1"),
                ],
                SAND_TIMEOUT_MS,
            )?
        {
            period_percent = parse_current_period_percent(&v);
        }
    }
    let mut usage = parse_usage_summary(&summary, &request_usage, unified);
    usage["grokBot"] = grok_bot.clone().unwrap_or(Value::Null);
    usage["planInfo"] = plan_info.clone().unwrap_or(Value::Null);
    usage["prepaid"] = prepaid;
    if unified {
        let sand =
            grok_bot.as_ref().filter(|g| g["isUnified"] == Value::Bool(true)).and_then(|g| num(g.get("usedPercent")));
        let summary_fallback = if plan_info.as_ref().is_some_and(|p| p["includedUsagePeriod"] == json!("monthly")) {
            num(usage.get("planPercent"))
        } else {
            None
        };
        usage["planPercent"] = json!(period_percent.or(sand).or(summary_fallback));
    }
    Ok(Ok((usage, user)))
}

// ---------------------------------------------------------------------------
// Mapping (`limits.js`)
// ---------------------------------------------------------------------------

fn hash_cursor_account_key(account: &CursorAccount, resolved_user_id: &str) -> String {
    let canonical = [resolved_user_id, account.user_id.as_deref().unwrap_or(""), &account.id]
        .iter()
        .map(|v| canonical_cursor_user_id(v))
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    if !canonical.is_empty() {
        return hash_key(&["cursor", &canonical]);
    }
    hash_key(&["cursor-local", if account.id.is_empty() { "unknown" } else { &account.id }])
}

/// `formatCursorMembership(type)`.
pub fn format_cursor_membership(value: Option<&str>) -> String {
    let raw = value.unwrap_or("").trim().to_lowercase();
    match raw.as_str() {
        "" => String::new(),
        "pro+" | "pro_plus" => "Pro+".into(),
        "unified_ultra" => "Ultra".into(),
        _ => display_plan_text(&clean_plan_text(&raw, &[]), None),
    }
}

fn plan_type(usage: &Value) -> &'static str {
    if let Some(info) = usage.get("planInfo").filter(|v| v.is_object()) {
        return if info["isMerged"] == Value::Bool(true) { "unified" } else { "legacy" };
    }
    if let Some(g) = usage.get("grokBot").filter(|v| v.is_object()) {
        return if g["isUnified"] == Value::Bool(true) { "unified" } else { "legacy" };
    }
    "unknown"
}

fn billing(label: &str, fields: Value) -> Value {
    let mut w = json!({ "kind": "billing", "label": label });
    if let (Some(t), Some(f)) = (w.as_object_mut(), fields.as_object()) {
        t.extend(f.clone());
    }
    w
}

fn on_demand_window(usage: &Value, resets_at: &Value) -> Option<Value> {
    let personal_used = num(usage.get("onDemandUsedUsd")).unwrap_or(0.0);
    let personal_limit = num(usage.get("onDemandLimitUsd"));
    let team_used = num(usage.get("teamOnDemandUsedUsd")).unwrap_or(0.0);
    let team_limit = num(usage.get("teamOnDemandLimitUsd"));
    let (used, limit, mut remaining) = if personal_limit.is_some_and(|l| l > 0.0) {
        (personal_used, personal_limit, num(usage.get("onDemandRemainingUsd")))
    } else if team_limit.is_some_and(|l| l > 0.0) {
        (team_used, team_limit, num(usage.get("teamOnDemandRemainingUsd")))
    } else if personal_used > 0.0 {
        (personal_used, None, None)
    } else if team_used > 0.0 {
        (team_used, None, None)
    } else {
        return None;
    };
    if let (Some(l), None) = (limit, remaining) {
        remaining = Some((l - used).max(0.0));
    }
    Some(billing(
        "On-demand spend",
        json!({ "metric": "spend", "currency": "USD", "usedPercent": percent_from(Some(used), limit), "used": used,
            "limit": limit, "remaining": remaining, "resetsAt": resets_at, "windowMinutes": null,
            "resetDescription": "", "showMeter": false }),
    ))
}

/// `fetchCursorAccountLimits` for a settled probe.
pub fn map_cursor_account(account: &CursorAccount, result: &ProbeResult, now: i64) -> Value {
    let updated_at = iso_ms(now as f64);
    let (usage, user) = match result {
        Err(kind) => {
            return json!({ "provider": "cursor", "accountKey": hash_cursor_account_key(account, ""),
                "accountLabel": account.label.clone().unwrap_or_default(),
                "status": if kind == "unauthorized" { "unauthorized" } else { "unavailable" },
                "source": "web", "updatedAt": updated_at, "windows": [] });
        }
        Ok(ok) => ok,
    };
    let billing_end = date_value_iso(usage.get("billingCycleEnd").filter(|v| tm_core::limits::model::truthy(v)));
    let plan_info = usage.get("planInfo").filter(|v| v.is_object());
    let resets_at = billing_end
        .map(Value::from)
        .or_else(|| {
            plan_info.and_then(|p| p.get("billingCycleEnd")).filter(|v| tm_core::limits::model::truthy(v)).cloned()
        })
        .unwrap_or(Value::Null);
    let ty = plan_type(usage);
    let (unified, legacy) = (ty == "unified", ty == "legacy");
    let requests_used = num(usage.get("requestsUsed"));
    let requests_limit = num(usage.get("requestsLimit"));
    let has_requests = requests_used.is_some() && requests_limit.is_some_and(|l| l > 0.0);
    let membership = usage.get("membershipType").and_then(Value::as_str);
    let mut windows = Vec::new();
    if unified {
        if let Some(pct) = num(usage.get("planPercent")) {
            let weekly = plan_info.and_then(|p| p.get("includedUsagePeriod")) != Some(&json!("monthly"));
            let weekly_reset = plan_info
                .and_then(|p| p.get("includedUsageResetsAt"))
                .filter(|v| tm_core::limits::model::truthy(v))
                .cloned();
            windows.push(json!({
                "kind": if weekly { "weekly" } else { "billing" }, "label": "Included usage", "usedPercent": pct,
                "resetsAt": if weekly { weekly_reset.unwrap_or(Value::Null) } else { resets_at.clone() },
                "windowMinutes": if weekly { json!(7 * 24 * 60) } else { Value::Null },
                "resetDescription": "", "showMeter": true
            }));
        }
    } else if legacy && has_requests {
        let (u, l) = (requests_used.unwrap_or(0.0), requests_limit.unwrap_or(0.0));
        windows.push(billing(
            "Requests",
            json!({ "usedPercent": percent_from(Some(u), Some(l)), "used": u, "limit": l, "remaining": (l - u).max(0.0),
                "resetsAt": resets_at, "windowMinutes": null,
                "resetDescription": membership.filter(|m| !m.is_empty()).map(|m| format!("Cursor {m}")).unwrap_or_default() }),
        ));
    } else if legacy && (num(usage.get("autoPercent")).is_some() || num(usage.get("apiPercent")).is_some()) {
        if let Some(p) = num(usage.get("autoPercent")) {
            windows.push(billing(
                "Cursor Models",
                json!({ "usedPercent": p, "resetsAt": resets_at, "windowMinutes": null }),
            ));
        }
        if let Some(p) = num(usage.get("apiPercent")) {
            windows.push(billing(
                "Other Models",
                json!({ "usedPercent": p, "resetsAt": resets_at, "windowMinutes": null }),
            ));
        }
    } else if legacy && usage["hasOverallUsage"] == Value::Bool(true) && num(usage.get("planPercent")).is_some() {
        windows.push(billing(
            "Overall",
            json!({ "usedPercent": usage["planPercent"], "used": usage.get("planUsedUsd"), "limit": usage.get("planLimitUsd"),
                "remaining": usage.get("planRemainingUsd"), "resetsAt": resets_at, "windowMinutes": null }),
        ));
    }
    let grok = usage.get("grokBot").filter(|v| v.is_object());
    if !unified
        && let Some(g) = grok
        && g["hasNonZeroIncludedLimit"] == Value::Bool(true)
        && let Some(p) = num(g.get("usedPercent"))
    {
        windows.push(json!({ "kind": "weekly", "label": "Grok Bot", "usedPercent": p,
            "resetsAt": g.get("resetsAt").filter(|v| tm_core::limits::model::truthy(v)), "windowMinutes": num(g.get("windowMinutes")),
            "resetDescription": "", "showMeter": true }));
    }
    let pool_used = num(usage.get("teamPooledUsedUsd"));
    let pool_limit = num(usage.get("teamPooledLimitUsd"));
    if usage["hasTeamPooledUsage"] == Value::Bool(true) || pool_limit.is_some() || pool_used.is_some_and(|u| u > 0.0) {
        let remaining = num(usage.get("teamPooledRemainingUsd"))
            .or_else(|| pool_limit.map(|l| (l - pool_used.unwrap_or(0.0)).max(0.0)));
        windows.push(billing(
            "Team pool",
            json!({ "usedPercent": num(usage.get("teamPooledPercent")).or_else(|| percent_from(pool_used, pool_limit)),
                "used": pool_used, "limit": pool_limit, "remaining": remaining, "resetsAt": resets_at,
                "windowMinutes": null, "resetDescription": "Shared team usage pool." }),
        ));
    }
    if unified && let Some(avail) = usage.get("prepaid").and_then(|p| num(p.get("availableUsd"))).filter(|a| *a > 0.0) {
        windows.push(billing(
            "Prepaid balance",
            json!({ "metric": "credits", "currency": "USD", "remaining": avail, "resetsAt": null, "windowMinutes": null,
                "resetDescription": "", "showMeter": false }),
        ));
    }
    if !unified && let Some(w) = on_demand_window(usage, &resets_at) {
        windows.push(w);
    }
    let email = user.get("email").and_then(Value::as_str).filter(|e| !e.is_empty()).unwrap_or("").to_string();
    let membership_label = format_cursor_membership(membership);
    let account_label = [email.clone(), account.label.clone().unwrap_or_default(), membership_label.clone()]
        .into_iter()
        .find(|v| !v.is_empty())
        .unwrap_or_default();
    let plan_label = if !membership_label.is_empty() {
        membership_label
    } else if unified {
        plan_info.and_then(|p| p.get("planName")).and_then(Value::as_str).unwrap_or("").to_string()
    } else {
        String::new()
    };
    let mut row = json!({
        "provider": "cursor",
        "accountKey": hash_cursor_account_key(account, user.get("sub").and_then(Value::as_str).unwrap_or("")),
        "accountLabel": account_label, "accountEmail": email, "planLabel": plan_label,
        "status": if ty == "unknown" && windows.is_empty() { "unavailable" } else { "ok" },
        "source": "web", "updatedAt": updated_at, "windows": windows
    });
    if ty == "unknown" {
        row["invalidateCachedWindowLabels"] = json!(["Requests", "Cursor Models", "Other Models", "Overall"]);
    }
    row
}

/// `fetchCursorLimits(options, deps)`.
pub fn fetch_cursor_limits(
    options: &ProbeOptions,
    accounts: Vec<CursorAccount>,
    desktop: &dyn Fn() -> DesktopSignIn,
    probe: &dyn Fn(&CursorAccount) -> Result<ProbeResult, ProbeError>,
    now: i64,
) -> Result<Vec<Value>, ProbeError> {
    let not_configured = || {
        vec![json!({ "provider": "cursor", "accountKey": "", "accountLabel": "", "status": "notConfigured",
            "source": "web", "updatedAt": iso_ms(now as f64), "windows": [] })]
    };
    let ids = |key: &str| -> Option<Vec<String>> {
        options.settings.get(key).and_then(Value::as_array).map(|a| {
            a.iter().filter_map(Value::as_str).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect()
        })
    };
    let disabled = ids("cursorDisabledAccountIds").unwrap_or_default();
    let enabled: Vec<CursorAccount> = accounts.into_iter().filter(|a| !disabled.contains(&a.id)).collect();
    if enabled.is_empty() {
        return Ok(not_configured());
    }
    let manual = ids("cursorManualAccountIds");
    let current = |account: &CursorAccount, unauthorized: bool| {
        manual.as_ref().is_none_or(|m| m.contains(&account.id))
            || is_detected_account_current(
                &desktop(),
                &canonical_cursor_user_id(account.user_id.as_deref().unwrap_or(&account.id)),
                unauthorized,
            )
    };
    let removed = |a: &CursorAccount| json!({ "provider": "cursor", "accountKey": hash_cursor_account_key(a, ""), "removed": true });
    let mut rows = Vec::new();
    for account in &enabled {
        if !current(account, false) {
            rows.push(removed(account));
            continue;
        }
        let row = map_cursor_account(account, &probe(account)?, now);
        rows.push(if current(account, row["status"] == "unauthorized") { row } else { removed(account) });
    }
    let collected: Vec<String> = rows
        .iter()
        .filter(|r| r["removed"] != Value::Bool(true))
        .filter_map(|r| r["accountKey"].as_str().map(str::to_string))
        .collect();
    Ok(rows
        .into_iter()
        .filter(|r| {
            r["removed"] != Value::Bool(true) || !collected.iter().any(|k| Some(k.as_str()) == r["accountKey"].as_str())
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn acct(id: &str, token: &str, user: Option<&str>) -> CursorAccount {
        CursorAccount { id: id.into(), session_token: token.into(), user_id: user.map(str::to_string), label: None }
    }

    fn raw_one(usage: Value, user: Value) -> Value {
        fetch_cursor_limits(
            &ProbeOptions::default(),
            vec![acct("acct-1", "t", Some("u1"))],
            &|| DesktopSignIn::Unknown,
            &|_| Ok(Ok((usage.clone(), user.clone()))),
            0,
        )
        .unwrap()
        .remove(0)
    }

    /// Upstream returns raw rows (window order and labels as built).
    fn raw_labels(row: &Value) -> Vec<String> {
        row["windows"].as_array().unwrap().iter().map(|w| w["label"].as_str().unwrap_or("").to_string()).collect()
    }

    fn run_one(usage: Value, user: Value) -> LimitProvider {
        let rows = fetch_cursor_limits(
            &ProbeOptions::default(),
            vec![acct("acct-1", "t", Some("u1"))],
            &|| DesktopSignIn::Unknown,
            &|_| Ok(Ok((usage.clone(), user.clone()))),
            0,
        )
        .unwrap();
        normalize_limit_provider(&rows[0]).unwrap()
    }

    fn labels(p: &LimitProvider) -> Vec<&str> {
        p.windows.iter().map(|w| w.label.as_str()).collect()
    }

    #[test]
    fn not_configured_and_unauthorized() {
        let rows =
            fetch_cursor_limits(&ProbeOptions::default(), vec![], &|| DesktopSignIn::Unknown, &|_| unreachable!(), 0)
                .unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
        let rows = fetch_cursor_limits(
            &ProbeOptions::default(),
            vec![acct("a1", "t", Some("u1"))],
            &|| DesktopSignIn::Unknown,
            &|_| Ok(Err("unauthorized".into())),
            0,
        )
        .unwrap();
        assert_eq!(rows[0]["status"], "unauthorized");
    }

    #[test]
    #[ignore = "Cursor merged into Grok: no catalog entry to normalize against"]
    fn model_pools_grok_and_on_demand() {
        let p = run_one(
            json!({ "planPercent": 42, "autoPercent": 20, "apiPercent": 64, "planUsedUsd": 8.4, "planLimitUsd": 20,
                "onDemandUsedUsd": 0, "onDemandLimitUsd": 50,
                "grokBot": { "usedPercent": 100, "resetsAt": "2026-05-28T00:00:00Z", "windowMinutes": 10080, "hasAvailableUsage": false, "hasNonZeroIncludedLimit": true },
                "billingCycleEnd": "2026-06-01T00:00:00Z", "membershipType": "pro" }),
            json!({ "email": "a@b.com", "name": "Alice", "sub": "u1" }),
        );
        assert_eq!((p.status.as_str(), p.source.as_str()), ("ok", "web"));
        let raw = raw_one(
            json!({ "autoPercent": 20, "apiPercent": 64, "onDemandUsedUsd": 0, "onDemandLimitUsd": 50,
                "grokBot": { "usedPercent": 100, "hasNonZeroIncludedLimit": true }, "billingCycleEnd": "2026-06-01T00:00:00Z" }),
            json!({ "sub": "u1" }),
        );
        assert_eq!(raw_labels(&raw), vec!["Cursor Models", "Other Models", "Grok Bot", "On-demand spend"]);
        let w = |l: &str| p.windows.iter().find(|w| w.label == l).unwrap();
        assert_eq!(w("Cursor Models").used_percent, Some(20.0));
        assert_eq!(w("Cursor Models").resets_at.as_deref(), Some("2026-06-01T00:00:00.000Z"));
        assert_eq!((w("Grok Bot").kind.as_str(), w("Grok Bot").window_minutes), ("weekly", Some(10080.0)));
        let od = w("On-demand spend");
        assert_eq!((od.used, od.limit, od.remaining, od.show_meter), (Some(0.0), Some(50.0), Some(50.0), false));
    }

    #[test]
    #[ignore = "Cursor merged into Grok: no catalog entry to normalize against"]
    fn legacy_requests_and_labels() {
        let p = run_one(
            json!({ "planInfo": { "isMerged": false }, "planPercent": 42, "autoPercent": 20, "apiPercent": 64,
                "requestsUsed": 7, "requestsLimit": 10, "billingCycleEnd": "2026-06-01T00:00:00Z", "membershipType": "pro" }),
            json!({ "email": "a@b.com", "sub": "u1" }),
        );
        assert_eq!(labels(&p), vec!["Requests"]);
        assert_eq!((p.windows[0].used_percent, p.windows[0].remaining), (Some(70.0), Some(3.0)));
        let p = run_one(
            json!({ "autoPercent": 0, "apiPercent": 0,
            "grokBot": { "usedPercent": 100, "hasNonZeroIncludedLimit": false }, "onDemandUsedUsd": 0, "onDemandLimitUsd": 0, "membershipType": "free" }),
            json!({ "sub": "u1" }),
        );
        assert_eq!(labels(&p), vec!["Cursor Models", "Other Models"]);
        let raw = raw_one(
            json!({ "planPercent": 10, "membershipType": "pro_student", "planInfo": { "isMerged": false } }),
            json!({ "email": "a@b.com", "sub": "u1" }),
        );
        assert_eq!(raw["accountLabel"], "a@b.com");
        assert_eq!(format_cursor_membership(Some("pro_student")), "Pro Student");
    }

    #[test]
    fn identity_and_enabled_accounts() {
        let rows = fetch_cursor_limits(
            &ProbeOptions::default(),
            vec![acct("anon-local-a", "token-a", None), acct("anon-local-b", "token-b", None)],
            &|| DesktopSignIn::Unknown,
            &|_| {
                Ok(Ok((
                    json!({ "planPercent": 10, "membershipType": "free" }),
                    json!({ "email": "same@example.com", "sub": "user_canonical" }),
                )))
            },
            0,
        )
        .unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["accountKey"], rows[1]["accountKey"]);
        let a = acct("user_canonical", "token", Some("user_canonical"));
        let ok = map_cursor_account(
            &a,
            &Ok((json!({ "membershipType": "free" }), json!({ "sub": "auth0|user_canonical" }))),
            0,
        );
        let bad = map_cursor_account(&a, &Err("unauthorized".into()), 0);
        assert_eq!(ok["accountKey"], bad["accountKey"]);
        let o1 = map_cursor_account(&acct("anon-local-a", "a", None), &Err("unauthorized".into()), 0);
        let o2 = map_cursor_account(&acct("anon-local-b", "b", None), &Err("unauthorized".into()), 0);
        assert_ne!(o1["accountKey"], o2["accountKey"]);
        let mut o = ProbeOptions::default();
        o.settings.insert("cursorDisabledAccountIds".into(), json!(["work"]));
        let calls = std::cell::RefCell::new(Vec::new());
        let probe = |a: &CursorAccount| {
            calls.borrow_mut().push(a.session_token.clone());
            Ok(Ok((
                json!({ "planPercent": 10, "membershipType": "pro" }),
                json!({ "email": format!("{}@example.com", a.session_token), "sub": a.session_token }),
            )))
        };
        let accounts =
            vec![acct("work", "tok-work", Some("user-work")), acct("personal", "tok-personal", Some("user-personal"))];
        let rows = fetch_cursor_limits(&o, accounts.clone(), &|| DesktopSignIn::Unknown, &probe, 0).unwrap();
        assert_eq!(*calls.borrow(), vec!["tok-personal".to_string()]);
        assert_eq!(rows[0]["accountLabel"], "tok-personal@example.com");
        o.settings.insert("cursorDisabledAccountIds".into(), json!(["work", "personal"]));
        assert_eq!(
            fetch_cursor_limits(&o, accounts, &|| DesktopSignIn::Unknown, &probe, 0).unwrap()[0]["status"],
            "notConfigured"
        );
    }

    #[test]
    #[ignore = "Cursor merged into Grok: no catalog entry to normalize against"]
    fn team_pool() {
        let p = run_one(
            json!({ "planPercent": 73.84, "planUsedUsd": 73.84, "planLimitUsd": 100, "planRemainingUsd": 26.16,
                "teamPooledPercent": 45.25, "teamPooledUsedUsd": 127251.35, "teamPooledLimitUsd": 281220,
                "teamPooledRemainingUsd": 153968.65, "billingCycleEnd": "2026-06-01T00:00:00Z", "membershipType": "enterprise", "hasTeamPooledUsage": true }),
            json!({ "sub": "u1" }),
        );
        let pool = p.windows.iter().find(|w| w.label == "Team pool").unwrap();
        assert_eq!(
            (pool.used_percent, pool.used, pool.limit, pool.remaining),
            (Some(45.25), Some(127251.35), Some(281220.0), Some(153968.65))
        );
    }

    fn unified(extra: Value) -> Value {
        let mut usage = json!({ "planPercent": 37, "autoPercent": 12, "apiPercent": 50, "onDemandUsedUsd": 0,
            "billingCycleEnd": "2026-11-01T00:00:00Z", "membershipType": "premium",
            "grokBot": { "usedPercent": 37, "resetsAt": "2026-10-20T00:00:00Z", "windowMinutes": 10080, "hasNonZeroIncludedLimit": true, "isUnified": true },
            "planInfo": { "isMerged": true, "planName": "Premium", "includedUsagePeriod": "weekly",
                "includedUsageResetsAt": "2026-10-19T00:00:00.000Z", "billingCycleEnd": "2026-11-01T00:00:00.000Z" },
            "prepaid": { "availableUsd": 14.46 } });
        for (k, v) in extra.as_object().unwrap() {
            usage[k] = v.clone();
        }
        usage
    }

    #[test]
    #[ignore = "Cursor merged into Grok: no catalog entry to normalize against"]
    fn unified_plans() {
        let user = json!({ "email": "a@b.com", "sub": "u1" });
        let p = run_one(unified(json!({})), user.clone());
        assert_eq!(labels(&p), vec!["Included usage", "Prepaid balance"]);
        assert_eq!(p.plan_label, "Premium");
        assert_eq!((p.windows[0].kind.as_str(), p.windows[0].used_percent), ("weekly", Some(37.0)));
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-10-19T00:00:00.000Z"));
        assert_eq!((p.windows[1].remaining, p.windows[1].show_meter), (Some(14.46), false));
        for prepaid in [json!({ "availableUsd": 0 }), Value::Null] {
            assert_eq!(labels(&run_one(unified(json!({ "prepaid": prepaid })), user.clone())), vec!["Included usage"]);
        }
        let p = run_one(
            unified(
                json!({ "planInfo": { "isMerged": true, "includedUsagePeriod": "monthly" }, "membershipType": "unified_ultra" }),
            ),
            user.clone(),
        );
        assert_eq!(p.plan_label, "Ultra");
        assert_eq!(
            (p.windows[0].kind.as_str(), p.windows[0].resets_at.as_deref(), p.windows[0].window_minutes),
            ("billing", Some("2026-11-01T00:00:00.000Z"), None)
        );
        let p = run_one(
            unified(
                json!({ "planInfo": { "isMerged": true, "billingCycleEnd": "2026-11-01T00:00:00.000Z", "includedUsagePeriod": "unknown" } }),
            ),
            user.clone(),
        );
        assert_eq!((p.windows[0].kind.as_str(), p.windows[0].resets_at.clone()), ("weekly", None));
        let legacy = run_one(
            unified(json!({ "planInfo": { "isMerged": false }, "onDemandUsedUsd": 2, "onDemandLimitUsd": 50 })),
            user.clone(),
        );
        assert_eq!(legacy.windows.last().unwrap().label, "On-demand spend");
        let p = run_one(unified(json!({ "planInfo": null, "prepaid": null })), user.clone());
        assert_eq!(labels(&p), vec!["Included usage"]);
        assert_eq!(p.windows[0].resets_at, None);
        let raw = raw_one(
            unified(
                json!({ "membershipType": "pro", "planInfo": { "isMerged": false, "planName": "Pro", "includedUsagePeriod": null }, "prepaid": null }),
            ),
            user,
        );
        assert_eq!(raw_labels(&raw), vec!["Cursor Models", "Other Models", "Grok Bot"]);
    }

    #[test]
    fn desktop_ownership_retires_switched_accounts() {
        let mut o = ProbeOptions::default();
        o.settings.insert("cursorManualAccountIds".into(), json!(["manual"]));
        let accounts =
            vec![acct("user_desktop", "t1", Some("user_desktop")), acct("manual", "t2", Some("user_manual"))];
        let probe = |a: &CursorAccount| {
            Ok(Ok((json!({ "planInfo": { "isMerged": false }, "autoPercent": 1 }), json!({ "sub": a.user_id }))))
        };
        let rows =
            fetch_cursor_limits(&o, accounts.clone(), &|| DesktopSignIn::SignedIn("user_other".into()), &probe, 0)
                .unwrap();
        assert_eq!(
            rows[0],
            json!({ "provider": "cursor", "accountKey": hash_key(&["cursor", "user_desktop"]), "removed": true })
        );
        assert_eq!(rows[1]["status"], "ok");
        let rows =
            fetch_cursor_limits(&o, accounts, &|| DesktopSignIn::SignedIn("user_desktop".into()), &probe, 0).unwrap();
        assert_eq!(rows.iter().filter(|r| r["status"] == "ok").count(), 2);
    }

    #[test]
    fn parsers_and_tokens() {
        let s = parse_usage_summary(
            &json!({ "billingCycleEnd": "2026-06-01T00:00:00Z", "membershipType": "pro",
                "individualUsage": { "plan": { "used": 840, "limit": 2000, "remaining": 1160, "autoPercentUsed": 20, "apiPercentUsed": 64 },
                    "onDemand": { "used": 0, "limit": 5000 } } }),
            &json!({ "gpt-4": { "numRequestsTotal": 7, "maxRequestUsage": 10 } }),
            false,
        );
        assert_eq!(
            (s["planUsedUsd"].as_f64(), s["planLimitUsd"].as_f64(), s["planPercent"].as_f64()),
            (Some(8.4), Some(20.0), Some(42.0))
        );
        assert_eq!(
            (s["onDemandLimitUsd"].as_f64(), s["requestsUsed"].as_f64(), s["requestsLimit"].as_f64()),
            (Some(50.0), Some(7.0), Some(10.0))
        );
        let p = parse_plan_info(
            &json!({ "isMerged": true, "planInfo": { "planName": "Premium", "includedUsagePeriod": "INCLUDED_USAGE_PERIOD_WEEKLY",
            "includedUsageResetsAt": "1792368000000", "billingCycleEnd": "99999999999999999999" } }),
        );
        assert_eq!((p["includedUsagePeriod"].as_str(), p["billingCycleEnd"].clone()), (Some("weekly"), Value::Null));
        assert_eq!(p["includedUsageResetsAt"], json!(iso_ms(1792368000000.0)));
        assert_eq!(parse_prepaid_billing(&json!({}))["availableUsd"], 0.0);
        assert_eq!(parse_prepaid_billing(&json!({ "availableCents": "1446" }))["availableUsd"], 14.46);
        assert_eq!(parse_current_period_percent(&json!({ "planUsage": { "totalPercentUsed": "12.5" } })), Some(12.5));
        assert_eq!(parse_current_period_percent(&json!({})), None);
        assert_eq!(
            normalize_cursor_session_token("Cookie: WorkosCursorSessionToken=user_abc%3A%3Ajwt; other=1"),
            "user_abc%3A%3Ajwt"
        );
        assert_eq!(normalize_cursor_session_token("user_abc::jwt"), "user_abc%3A%3Ajwt");
        assert_eq!(session_access_token("user_abc%3A%3Aa.b.c"), "a.b.c");
        assert!(declaration().validate().is_ok());
    }

    #[test]
    fn probe_against_fixtures() {
        let t = FixtureTransport::new();
        t.respond_json(USAGE_SUMMARY_URL, 200, &json!({ "membershipType": "pro", "individualUsage": { "plan": { "autoPercentUsed": 5, "apiPercentUsed": 6 } } }));
        t.respond_json(AUTH_ME_URL, 200, &json!({ "email": "a@b.com", "sub": "user_1" }));
        t.respond_json(&format!("{REQUEST_USAGE_URL}?user=user_1"), 200, &json!({}));
        t.respond_json(PLAN_INFO_URL, 200, &json!({}));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let (usage, user) = probe("user_1%3A%3Atok", &ctx).unwrap().unwrap();
        assert_eq!(user["email"], "a@b.com");
        assert_eq!(usage["planInfo"]["isMerged"], false);
        assert!(
            t.requests.lock().unwrap().iter().any(|r| r
                .headers
                .iter()
                .any(|(k, v)| k == "Cookie" && v == "WorkosCursorSessionToken=user_1%3A%3Atok"))
        );
        // The identity is cached: a second probe skips auth/me.
        probe("user_1%3A%3Atok", &ctx).unwrap().unwrap();
        assert_eq!(t.requests.lock().unwrap().iter().filter(|r| r.url == AUTH_ME_URL).count(), 1);
        assert!(t.requests.lock().unwrap().iter().all(|r| r.redirect == crate::http::Redirect::Manual));
        let row = map_cursor_account(&acct("x", "user_1%3A%3Atok", None), &Ok((usage, user)), 0);
        assert_eq!(row["status"], "ok");
    }
}
