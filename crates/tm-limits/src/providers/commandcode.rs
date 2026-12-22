//! Command Code limits (upstream `src/shared/providers/commandcode/{account,limits}.js`).
//!
//! Ported: the web-session lane (settings `commandcodeCookie`, then
//! `COMMANDCODE_COOKIE` / `TOKEN_MONITOR_COMMANDCODE_COOKIE`) with the exact
//! session-cookie allowlist and DevTools "Copy as cURL" pastes (origin
//! checked), the credits read (rolling 5-hour/weekly limits at the root or
//! nested), the optional subscription read (plan catalogue, trusted
//! allowance check against the published caps, billing-period boundaries),
//! the account-id identity ladder and `isCommandcodeServerAccountKey`.
//!
//! Difference: upstream runs the subscription read beside the credits read;
//! here it runs after a successful credits read (on its own 6 s budget), so
//! a failed credits read still reports immediately.

use std::collections::HashSet;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms};

use super::group_b_util::{abort_or, clamp_percent, clean_secret_str, iso_ms, status_row, url_parts};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const COMMANDCODE_FETCH_TIMEOUT_MS: u64 = 12_000;
const COMMANDCODE_SUBSCRIPTION_TIMEOUT_MS: u64 = 6_000;
pub const COMMANDCODE_CREDITS_URL: &str = "https://api.commandcode.ai/internal/billing/credits";
pub const COMMANDCODE_SUBSCRIPTIONS_URL: &str = "https://api.commandcode.ai/internal/billing/subscriptions";
const COMMANDCODE_WEB_ORIGIN: &str = "https://commandcode.ai";

const SESSION_COOKIE_NAMES: [&str; 3] = [
    "__secure-commandcode_prod_.session_token",
    "__host-commandcode_prod_.session_token",
    "commandcode_prod_.session_token",
];
const SESSION_DATA_NAMES: [&str; 3] = [
    "__secure-commandcode_prod_.session_data",
    "__host-commandcode_prod_.session_data",
    "commandcode_prod_.session_data",
];
const COOKIE_HOSTS: [&str; 3] = ["commandcode.ai", "www.commandcode.ai", "api.commandcode.ai"];

/// One `COMMANDCODE_PLANS` entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plan {
    pub label: &'static str,
    pub monthly_credits_usd: f64,
    pub five_hour_cap_usd: f64,
    pub weekly_cap_usd: f64,
}

/// `COMMANDCODE_PLANS` (published pricing, checked 2026-08-15 upstream).
pub const COMMANDCODE_PLANS: [(&str, Plan); 5] = [
    ("individual-go", Plan { label: "Go", monthly_credits_usd: 10.0, five_hour_cap_usd: 3.0, weekly_cap_usd: 6.0 }),
    (
        "individual-goat",
        Plan { label: "GOAT", monthly_credits_usd: 70.0, five_hour_cap_usd: 14.0, weekly_cap_usd: 35.0 },
    ),
    ("individual-pro", Plan { label: "Pro", monthly_credits_usd: 80.0, five_hour_cap_usd: 16.0, weekly_cap_usd: 40.0 }),
    (
        "individual-max",
        Plan { label: "Max 10x", monthly_credits_usd: 150.0, five_hour_cap_usd: 45.0, weekly_cap_usd: 90.0 },
    ),
    (
        "individual-ultra",
        Plan { label: "Max 20x", monthly_credits_usd: 300.0, five_hour_cap_usd: 90.0, weekly_cap_usd: 180.0 },
    ),
];

/// The Command Code provider.
#[derive(Default)]
pub struct CommandcodeLimits;

impl CommandcodeLimits {
    pub fn new() -> Self {
        CommandcodeLimits
    }
}

fn resolve_env_cookie(env: &Env) -> String {
    commandcode_cookie(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "commandcode",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["commandcode"],
            }],
        );
        decl.fields = vec![AccountField::credential("commandcodeCookie").resolve(resolve_env_cookie)];
        decl.form_fields = vec![FormField { key: "commandcodeCookie", required: true, secret: true }];
        decl.status_credential = Some("commandcodeCookie");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for CommandcodeLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_commandcode_limits(options, ctx, now_ms())?])
    }

    /// `isCommandcodeServerAccountKey`.
    fn proves_server_account(&self, key: &str, values: &Values, _aliases: &[String]) -> bool {
        let cookie = commandcode_cookie(&Env::new(), values.get("commandcodeCookie").map(String::as_str).unwrap_or(""));
        !key.is_empty() && key != hash_key(&["commandcode", &account_seed(&cookie)])
    }
}

// ---------------------------------------------------------------------------
// Cookies
// ---------------------------------------------------------------------------

fn is_session_cookie(name: &str) -> bool {
    SESSION_COOKIE_NAMES.contains(&name.to_lowercase().as_str())
}

fn is_auth_cookie(name: &str) -> bool {
    let lower = name.to_lowercase();
    SESSION_COOKIE_NAMES.contains(&lower.as_str()) || SESSION_DATA_NAMES.contains(&lower.as_str())
}

fn cookie_pairs(value: &str) -> Vec<(String, String)> {
    let mut header = clean_secret_str(value);
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    let prefix = PREFIX.get_or_init(|| Regex::new(r"(?i)^cookie\s*:").expect("regex"));
    if prefix.is_match(&header) {
        header = prefix.replace(&header, "").trim().to_string();
    }
    if header.is_empty() {
        return Vec::new();
    }
    header
        .split(';')
        .filter_map(|part| {
            let separator = part.find('=').filter(|i| *i > 0)?;
            let name = part[..separator].trim();
            let value = part[separator + 1..].trim();
            let valid_name =
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c));
            let valid_value = !value.is_empty() && !value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f);
            (valid_name && valid_value).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

fn curl_request_host(raw: &str) -> Option<String> {
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    let token = TOKEN.get_or_init(|| Regex::new(r#"'([^']*)'|"((?:[^"\\]|\\.)*)"|(\S+)"#).expect("regex"));
    for caps in token.captures_iter(raw) {
        let value = caps.get(1).or(caps.get(2)).or(caps.get(3)).map(|m| m.as_str()).unwrap_or("");
        let lower = value.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://")) {
            continue;
        }
        return url_parts(value).map(|(_, host, _)| host);
    }
    None
}

fn cookie_header_from_curl(raw: &str) -> String {
    let Some(host) = curl_request_host(raw) else { return String::new() };
    if !COOKIE_HOSTS.contains(&host.as_str()) {
        return String::new();
    }
    static ARG: OnceLock<Regex> = OnceLock::new();
    static UNESCAPE: OnceLock<Regex> = OnceLock::new();
    let arg = ARG.get_or_init(|| {
        Regex::new(r#"(?:^|\s)(-H|--header|-b|--cookie)(?:\s+|=)\$?(?:'([^']*)'|"((?:[^"\\]|\\.)*)"|(\S+))"#)
            .expect("regex")
    });
    let unescape = UNESCAPE.get_or_init(|| Regex::new(r"\\(.)").expect("regex"));
    for caps in arg.captures_iter(raw) {
        let flag = &caps[1];
        let value = if let Some(single) = caps.get(2) {
            single.as_str().to_string()
        } else if let Some(double) = caps.get(3) {
            unescape.replace_all(double.as_str(), "$1").into_owned()
        } else {
            caps.get(4).map(|m| m.as_str().to_string()).unwrap_or_default()
        };
        if value.is_empty() {
            continue;
        }
        if flag == "-b" || flag == "--cookie" {
            return value.trim().to_string();
        }
        let Some(separator) = value.find(':').filter(|i| *i > 0) else { continue };
        if value[..separator].trim().to_lowercase() != "cookie" {
            continue;
        }
        let header = value[separator + 1..].trim();
        if !header.is_empty() {
            return header.to_string();
        }
    }
    String::new()
}

/// `normalizeCommandcodeCookieHeader(rawCookie)`.
pub fn normalize_commandcode_cookie_header(raw_cookie: &str) -> String {
    let raw = clean_secret_str(raw_cookie);
    static CURL: OnceLock<Regex> = OnceLock::new();
    let is_curl = CURL.get_or_init(|| Regex::new(r"(?i)^curl(\.exe)?\s").expect("regex")).is_match(raw.trim_start());
    let pairs = cookie_pairs(&if is_curl { cookie_header_from_curl(&raw) } else { raw });
    if !pairs.iter().any(|(n, _)| is_session_cookie(n)) {
        return String::new();
    }
    pairs.iter().filter(|(n, _)| is_auth_cookie(n)).map(|(n, v)| format!("{n}={v}")).collect::<Vec<_>>().join("; ")
}

fn account_seed(cookie_header: &str) -> String {
    cookie_pairs(cookie_header)
        .into_iter()
        .find(|(n, _)| is_session_cookie(n))
        .map(|(_, v)| v)
        .unwrap_or_else(|| cookie_header.to_string())
}

/// `commandcodeCookie(env, options)`.
pub fn commandcode_cookie(env: &Env, explicit: &str) -> String {
    let header = normalize_commandcode_cookie_header(explicit);
    if !header.is_empty() {
        return header;
    }
    for name in ["COMMANDCODE_COOKIE", "TOKEN_MONITOR_COMMANDCODE_COOKIE"] {
        let header = normalize_commandcode_cookie_header(env.get(name).map(String::as_str).unwrap_or(""));
        if !header.is_empty() {
            return header;
        }
    }
    String::new()
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn number_or_null(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

/// This provider's own `toIso`: numeric strings too, seconds or ms by size,
/// `<= 0` absent.
fn to_iso(value: Option<&Value>) -> Option<String> {
    if let Some(n) = number_or_null(value) {
        if n <= 0.0 {
            return None;
        }
        return iso_ms(if n > 20_000_000_000.0 { n } else { n * 1000.0 });
    }
    match value? {
        Value::String(s) if !s.trim().is_empty() => parse_iso_ms(s.trim()).and_then(|ms| iso_ms(ms as f64)),
        _ => None,
    }
}

fn nullish<'a>(value: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let v = value?;
    keys.iter().find_map(|k| v.get(*k).filter(|x| !x.is_null()))
}

fn rolling_window(kind: &str, raw: Option<&Value>, window_minutes: u64) -> Option<Value> {
    let raw = raw.filter(|r| r.is_object())?;
    let limit = number_or_null(nullish(Some(raw), &["cap", "limit"])).filter(|l| *l > 0.0)?;
    let used = number_or_null(raw.get("used")).unwrap_or(0.0).max(0.0);
    Some(json!({
        "kind": kind, "used": used, "limit": limit, "remaining": (limit - used).max(0.0),
        "usedPercent": clamp_percent(used / limit * 100.0),
        "resetsAt": to_iso(nullish(Some(raw), &["resetAt", "reset_at"])),
        "windowMinutes": window_minutes, "showMeter": true
    }))
}

/// `parseCommandcodeCredits(body)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Credits {
    pub monthly_remaining: f64,
    pub purchased_credits: f64,
    pub five_hour: Option<Value>,
    pub weekly: Option<Value>,
}

pub fn parse_commandcode_credits(body: &Value) -> Result<Credits, ProbeError> {
    let credits =
        body.get("credits").filter(|c| c.is_object()).ok_or_else(|| ProbeError::parse("missing credits object"))?;
    let monthly_remaining = number_or_null(nullish(Some(credits), &["monthlyCredits", "monthly_credits"]))
        .ok_or_else(|| ProbeError::parse("missing monthlyCredits"))?;
    fn truthy(v: Option<&Value>) -> Option<&Value> {
        v.filter(|v| tm_core::limits::model::truthy(v))
    }
    let window_limits = truthy(nullish(Some(credits), &["windowLimits", "window_limits"]))
        .or_else(|| truthy(nullish(Some(body), &["windowLimits", "window_limits"])));
    Ok(Credits {
        monthly_remaining,
        purchased_credits: number_or_null(nullish(Some(credits), &["purchasedCredits", "purchased_credits"]))
            .unwrap_or(0.0)
            .max(0.0),
        five_hour: rolling_window("session", nullish(window_limits, &["fiveHour", "five_hour"]), 5 * 60),
        weekly: rolling_window("weekly", window_limits.and_then(|w| w.get("weekly")), 7 * 24 * 60),
    })
}

/// `parseCommandcodeSubscription(body)`.
#[derive(Debug, Clone, PartialEq)]
pub struct Subscription {
    pub plan_id: String,
    pub account_id: String,
    pub status: String,
    pub current_period_start: Option<String>,
    pub current_period_end: Option<String>,
}

fn id_text(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

pub fn parse_commandcode_subscription(body: &Value) -> Result<Option<Subscription>, ProbeError> {
    let Some(map) = body.as_object() else { return Err(ProbeError::parse("invalid subscriptions response")) };
    if map.get("success") != Some(&Value::Bool(true)) {
        return Err(ProbeError::parse("unsuccessful subscriptions response"));
    }
    let Some(data) = map.get("data") else { return Err(ProbeError::parse("missing subscriptions data")) };
    if data.is_null() {
        return Ok(None);
    }
    if !data.is_object() {
        return Err(ProbeError::parse("invalid subscriptions data"));
    }
    let plan_id = id_text(nullish(Some(data), &["planId", "plan_id"]));
    if plan_id.is_empty() {
        return Err(ProbeError::parse("missing planId"));
    }
    let account = nullish(Some(data), &["userId", "user_id"])
        .or_else(|| data.get("metadata").and_then(|m| m.get("commandCodeUserId")).filter(|v| !v.is_null()))
        .or_else(|| data.get("id").filter(|v| !v.is_null()));
    Ok(Some(Subscription {
        plan_id,
        account_id: id_text(account),
        status: data.get("status").and_then(Value::as_str).unwrap_or("").trim().to_lowercase(),
        current_period_start: to_iso(nullish(Some(data), &["currentPeriodStart", "current_period_start"])),
        current_period_end: to_iso(nullish(Some(data), &["currentPeriodEnd", "current_period_end"])),
    }))
}

fn plan_for(plan_id: &str) -> Option<Plan> {
    let id = plan_id.trim().to_lowercase();
    COMMANDCODE_PLANS.iter().find(|(k, _)| *k == id).map(|(_, p)| *p)
}

fn trusted_monthly_allowance(plan: Option<Plan>, credits: &Credits) -> Option<f64> {
    let plan = plan?;
    let allowance = plan.monthly_credits_usd;
    let cap = |w: &Option<Value>| w.as_ref().and_then(|w| w["limit"].as_f64());
    if allowance <= 0.0 || credits.monthly_remaining > allowance {
        return None;
    }
    let (Some(five), Some(weekly)) = (cap(&credits.five_hour), cap(&credits.weekly)) else { return None };
    (five == plan.five_hour_cap_usd && weekly == plan.weekly_cap_usd).then_some(allowance)
}

fn billing_windows(credits: &Credits, limit: Option<f64>, subscription: Option<&Subscription>) -> Vec<Value> {
    let start = subscription.and_then(|s| s.current_period_start.as_deref()).and_then(parse_iso_ms);
    let end_iso = subscription.and_then(|s| s.current_period_end.clone());
    let end = end_iso.as_deref().and_then(parse_iso_ms);
    let mut monthly = json!({
        "kind": "billing", "metric": "credits", "label": "Monthly", "remaining": credits.monthly_remaining,
        "currency": "USD", "resetsAt": end_iso, "showMeter": limit.is_some()
    });
    if let Some(l) = limit {
        monthly["limit"] = json!(l);
        monthly["used"] = json!((l - credits.monthly_remaining).clamp(0.0, l));
    }
    if let (Some(s), Some(e)) = (start, end)
        && e > s
    {
        monthly["windowMinutes"] = json!((e - s) as f64 / 60_000.0);
    }
    let mut windows = vec![monthly];
    if credits.purchased_credits > 0.0 {
        windows.push(json!({ "kind": "billing", "metric": "credits", "label": "Top-up",
            "remaining": credits.purchased_credits, "currency": "USD", "showMeter": false }));
    }
    windows
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn fetch_json(ctx: &ProbeContext, url: &str, cookie: &str, timeout_ms: u64) -> Result<Value, ProbeError> {
    let request = Request::get(url)
        .header("Cookie", cookie)
        .header("Accept", "application/json, text/plain, */*")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("Origin", COMMANDCODE_WEB_ORIGIN)
        .header("Referer", format!("{COMMANDCODE_WEB_ORIGIN}/"))
        .timeout_ms(timeout_ms);
    let response = ctx.http.send(request)?;
    let status = response.status;
    if status == 401 || status == 403 {
        return Err(ProbeError::unauthorized(format!("Command Code returned {status}")).with_http_status(status));
    }
    if status == 429 {
        return Err(ProbeError::new(LimitStatus::SourceRateLimited, "Command Code returned 429").with_http_status(429));
    }
    if !response.ok() {
        return Err(ProbeError::unavailable(format!("Command Code returned {status}")).with_http_status(status));
    }
    response.json()
}

/// `fetchCommandcodeLimits(options, deps)`.
pub fn fetch_commandcode_limits(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
    let updated_at = iso_ms(now as f64).unwrap_or_default();
    let cookie = commandcode_cookie(&ctx.env, &options.text("commandcodeCookie"));
    if cookie.is_empty() {
        return Ok(status_row("commandcode", "web", "notConfigured", &updated_at));
    }
    let credits = fetch_json(ctx, COMMANDCODE_CREDITS_URL, &cookie, COMMANDCODE_FETCH_TIMEOUT_MS)
        .and_then(|body| parse_commandcode_credits(&body));
    let credits = match credits {
        Ok(c) => c,
        Err(error) => {
            let error = abort_or(error, ctx)?;
            let status = if error.status == "timeout" { "unavailable" } else { error.provider_status().as_str() };
            return Ok(status_row("commandcode", "web", status, &updated_at));
        }
    };
    // Optional enrichment: any failure reads as "no plan".
    let subscription =
        match fetch_json(ctx, COMMANDCODE_SUBSCRIPTIONS_URL, &cookie, COMMANDCODE_SUBSCRIPTION_TIMEOUT_MS)
            .and_then(|body| parse_commandcode_subscription(&body))
        {
            Ok(s) => s,
            Err(error) => {
                abort_or(error, ctx)?;
                None
            }
        };
    let plan = subscription.as_ref().and_then(|s| plan_for(&s.plan_id));
    let limit = trusted_monthly_allowance(plan, &credits);
    let mut windows: Vec<Value> = [credits.five_hour.clone(), credits.weekly.clone()].into_iter().flatten().collect();
    windows.extend(billing_windows(&credits, limit, subscription.as_ref()));
    let seed = subscription
        .as_ref()
        .map(|s| s.account_id.clone())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| account_seed(&cookie));
    Ok(json!({
        "provider": "commandcode", "accountKey": hash_key(&["commandcode", &seed]),
        "accountLabel": plan.map(|p| p.label).unwrap_or(""), "source": "web", "status": "ok",
        "updatedAt": updated_at, "windows": windows
    }))
}

/// Every published plan spends less in a window than it grants.
fn _plans_are_consistent() -> bool {
    let mut seen = HashSet::new();
    COMMANDCODE_PLANS.iter().all(|(id, p)| {
        seen.insert(*id)
            && p.five_hour_cap_usd > 0.0
            && p.five_hour_cap_usd < p.monthly_credits_usd
            && p.weekly_cap_usd > p.five_hour_cap_usd
            && p.weekly_cap_usd < p.monthly_credits_usd
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    const SESSION: &str = "__Secure-commandcode_prod_.session_token=tok";
    const DATA: &str = "__Secure-commandcode_prod_.session_data=data";

    fn credits_body() -> Value {
        json!({
            "credits": { "belowThreshold": false, "monthlyCredits": 8.7784, "purchasedCredits": 0,
                "premiumMonthlyCredits": 0, "opensourceMonthlyCredits": 8.7784 },
            "windowLimits": { "limited": true,
                "fiveHour": { "used": 1.2216, "cap": 3, "exceeded": false, "resetAt": 1786700000000u64 },
                "weekly": { "used": 1.2216, "cap": 6, "exceeded": false, "resetAt": 1787000000000u64 } }
        })
    }

    fn subscription_body() -> Value {
        json!({ "success": true, "data": {
            "id": "sub_1", "status": "active", "userId": "015d654d-redacted",
            "metadata": { "commandCode": "true", "commandCodeUserId": "015d654d-redacted" },
            "currentPeriodStart": "2026-05-06T07:28:50.000Z", "currentPeriodEnd": "2026-06-06T07:28:50.000Z",
            "planId": "individual-go" } })
    }

    fn run_with(
        cookie: &str,
        credits: Result<Value, u16>,
        subscription: Result<Value, u16>,
    ) -> (LimitProvider, std::sync::Arc<FixtureTransport>) {
        let t = FixtureTransport::new();
        for (url, answer) in [(COMMANDCODE_CREDITS_URL, credits), (COMMANDCODE_SUBSCRIPTIONS_URL, subscription)] {
            match answer {
                Ok(body) => t.respond_json(url, 200, &body),
                Err(status) => t.respond(url, Ok(Response::new(status, vec![], b"{}".to_vec()))),
            }
        }
        let mut o = ProbeOptions::default();
        o.settings.insert("commandcodeCookie".into(), json!(cookie));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let row = fetch_commandcode_limits(&o, &ctx, parse_iso_ms("2026-05-20T00:00:00.000Z").unwrap()).unwrap();
        (normalize_limit_provider(&row).unwrap(), t)
    }

    fn run(credits: Value, subscription: Value) -> LimitProvider {
        run_with(SESSION, Ok(credits), Ok(subscription)).0
    }

    fn billing(p: &LimitProvider) -> Vec<&tm_core::limits::LimitWindow> {
        p.windows.iter().filter(|w| w.kind.as_str() == "billing").collect()
    }

    #[test]
    fn cookie_resolution_and_allowlist() {
        let env: Env = [("COMMANDCODE_COOKIE".to_string(), format!("{SESSION}-env"))].into_iter().collect();
        assert_eq!(commandcode_cookie(&env, &format!("  \"{SESSION}\"  ")), SESSION);
        let env: Env = [("COMMANDCODE_COOKIE".to_string(), format!("Cookie: {SESSION}"))].into_iter().collect();
        assert_eq!(commandcode_cookie(&env, ""), SESSION);
        let env: Env = [("TOKEN_MONITOR_COMMANDCODE_COOKIE".to_string(), SESSION.to_string())].into_iter().collect();
        assert_eq!(commandcode_cookie(&env, ""), SESSION);
        let env: Env =
            [("COMMANDCODE_COOKIE".to_string(), "sidebar=open; stripe_mid=mid".to_string())].into_iter().collect();
        assert_eq!(commandcode_cookie(&env, ""), "");
        let n = normalize_commandcode_cookie_header;
        assert_eq!(
            n(&format!("{SESSION}; {DATA}; __stripe_mid=m; _ga=GA1.1.x; cookie-perms=2")),
            format!("{SESSION}; {DATA}")
        );
        assert_eq!(n("commandcode_prod_.session_token=tok"), "commandcode_prod_.session_token=tok");
        assert_eq!(n("__Host-commandcode_prod_.session_token=tok"), "__Host-commandcode_prod_.session_token=tok");
        assert_eq!(n(&format!("{SESSION}; __Secure-commandcode_prod_.dont_remember=1")), SESSION);
        for foreign in ["better-auth.session_token=X; theme=dark", "__Secure-better-auth.session_token=X", "tok", ""] {
            assert_eq!(n(foreign), "", "{foreign}");
        }
    }

    #[test]
    fn curl_pastes() {
        let n = normalize_commandcode_cookie_header;
        let curl = format!(
            "curl 'https://api.commandcode.ai/internal/billing/credits' -H 'accept: application/json' -H 'cookie: {SESSION}; {DATA}; _ga=GA1.1.x'"
        );
        assert_eq!(n(&curl), format!("{SESSION}; {DATA}"));
        assert_eq!(n(&format!("curl 'https://commandcode.ai/settings/usage' -H $'cookie: {SESSION}'")), SESSION);
        assert_eq!(n(&format!("curl.exe 'https://www.commandcode.ai/' -b '{SESSION}'")), SESSION);
        assert_eq!(n("curl 'https://api.commandcode.ai/x' -H 'user-agent: Mozilla'"), "");
        for origin in ["https://evil.example", "https://commandcode.ai.evil.example", "http://localhost:3000"] {
            assert_eq!(n(&format!("curl '{origin}/api/me' -H 'cookie: {SESSION}'")), "", "{origin}");
        }
        assert_eq!(
            n(&format!(
                "curl 'https://commandcode.ai/settings/usage' -H 'referer: https://evil.example' -H 'cookie: {SESSION}'"
            )),
            SESSION
        );
        assert_eq!(
            n(&format!("curl 'https://evil.example/x' -H 'referer: https://commandcode.ai/' -H 'cookie: {SESSION}'")),
            ""
        );
        assert_eq!(n(&format!("curl -H 'cookie: {SESSION}'")), "");
    }

    #[test]
    fn credits_and_subscription_parsing() {
        let root = parse_commandcode_credits(&json!({ "credits": { "monthlyCredits": 8.5, "purchasedCredits": 0 },
            "windowLimits": { "fiveHour": { "cap": 3, "used": 0.75, "resetAt": 1_780_000_000_000u64 }, "weekly": { "cap": 15, "used": 1.5 } } }))
        .unwrap();
        assert_eq!(root.monthly_remaining, 8.5);
        assert_eq!(root.five_hour.as_ref().unwrap()["usedPercent"], 25.0);
        assert_eq!(root.five_hour.as_ref().unwrap()["resetsAt"], json!(iso_ms(1_780_000_000_000.0)));
        assert_eq!(root.weekly.as_ref().unwrap()["usedPercent"], 10.0);
        let nested = parse_commandcode_credits(&json!({ "credits": { "monthlyCredits": 7.25, "purchasedCredits": 2,
            "windowLimits": { "fiveHour": { "cap": "4", "used": "1", "resetAt": "1780200000" }, "weekly": { "cap": 20, "used": 4 } } } }))
        .unwrap();
        assert_eq!(nested.purchased_credits, 2.0);
        assert_eq!(nested.five_hour.as_ref().unwrap()["resetsAt"], json!(iso_ms(1_780_200_000_000.0)));
        assert_eq!(nested.weekly.unwrap()["usedPercent"], 20.0);
        let snake = parse_commandcode_credits(&json!({ "credits": { "monthly_credits": 4, "purchased_credits": 1,
            "window_limits": { "five_hour": { "cap": 10, "used": 2 } } } }))
        .unwrap();
        assert_eq!((snake.monthly_remaining, snake.purchased_credits), (4.0, 1.0));
        assert_eq!(snake.five_hour.unwrap()["usedPercent"], 20.0);
        assert_eq!(snake.weekly, None);
        assert!(parse_commandcode_credits(&json!({})).is_err());
        assert!(parse_commandcode_credits(&json!({ "credits": {} })).is_err());
        let s = parse_commandcode_subscription(&subscription_body()).unwrap().unwrap();
        assert_eq!((s.plan_id.as_str(), s.status.as_str()), ("individual-go", "active"));
        assert_eq!(s.current_period_end.as_deref(), Some("2026-06-06T07:28:50.000Z"));
        assert_eq!(parse_commandcode_subscription(&json!({ "success": true, "data": null })).unwrap(), None);
        assert!(parse_commandcode_subscription(&json!({ "success": true })).is_err());
        assert!(parse_commandcode_subscription(&json!({ "success": false })).is_err());
        assert!(_plans_are_consistent());
    }

    #[test]
    fn maps_plan_allowance_onto_monthly_window() {
        let (p, t) = run_with(SESSION, Ok(credits_body()), Ok(subscription_body()));
        assert_eq!((p.status.as_str(), p.account_label.as_str()), ("ok", "Go"));
        assert_eq!(p.updated_at.as_deref(), Some("2026-05-20T00:00:00.000Z"));
        let b = billing(&p);
        assert_eq!(b.len(), 1);
        assert!(b[0].is_credits());
        assert_eq!((b[0].limit, b[0].remaining), (Some(10.0), Some(8.7784)));
        assert_eq!((b[0].used.unwrap() * 1e4).round() / 1e4, 1.2216);
        assert_eq!(b[0].resets_at.as_deref(), Some("2026-06-06T07:28:50.000Z"));
        assert_eq!(b[0].window_minutes, Some(31.0 * 1440.0));
        assert!(b[0].show_meter);
        assert!(
            t.requests.lock().unwrap().iter().all(|r| r.headers.iter().any(|(k, v)| k == "Cookie" && v == SESSION))
        );
    }

    #[test]
    fn rolling_limits_and_top_up() {
        let p = run(
            json!({ "credits": { "monthlyCredits": 35, "purchasedCredits": 12.5,
                "windowLimits": { "fiveHour": { "cap": 14, "used": 7 }, "weekly": { "cap": 35, "used": 14 } } } }),
            json!({ "success": true, "data": { "planId": "individual-goat", "status": "active", "currentPeriodEnd": "2026-06-06T07:28:50.000Z" } }),
        );
        assert_eq!(p.account_label, "GOAT");
        assert_eq!(p.windows[0].used_percent, Some(50.0));
        assert_eq!(p.windows[1].used_percent, Some(40.0));
        let b = billing(&p);
        assert_eq!(b.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(), vec!["Monthly", "Top-up"]);
        assert_eq!(b[0].used_percent, Some(50.0));
        assert_eq!((b[1].remaining, b[1].limit, b[1].show_meter), (Some(12.5), None, false));
    }

    #[test]
    fn untrusted_allowance_keeps_money_without_meter() {
        let unknown = run(credits_body(), json!({ "success": true, "data": { "planId": "individual-brand-new" } }));
        assert_eq!(unknown.account_label, "");
        let b = billing(&unknown);
        assert_eq!((b[0].remaining, b[0].limit, b[0].used_percent, b[0].show_meter), (Some(8.7784), None, None, false));
        for credits in [
            json!({ "monthlyCredits": 10, "windowLimits": { "fiveHour": { "cap": 3, "used": 0 }, "weekly": { "cap": 25, "used": 1 } } }),
            json!({ "monthlyCredits": 42, "windowLimits": { "fiveHour": { "cap": 3, "used": 0 }, "weekly": { "cap": 6, "used": 0 } } }),
            json!({ "monthlyCredits": 4, "windowLimits": { "fiveHour": { "cap": 9, "used": 0 }, "weekly": { "cap": 18, "used": 0 } } }),
            json!({ "monthlyCredits": 8.7784, "purchasedCredits": 0 }),
        ] {
            let p = run(json!({ "credits": credits }), subscription_body());
            assert_eq!(p.account_label, "Go");
            let b = billing(&p);
            assert_eq!((b[0].limit, b[0].show_meter), (None, false));
        }
    }

    #[test]
    fn account_key_follows_the_account() {
        let key = |data: Value, cookie: &str| {
            let mut sub = subscription_body();
            for (k, v) in data.as_object().unwrap() {
                if v.is_null() {
                    sub["data"].as_object_mut().unwrap().remove(k);
                } else {
                    sub["data"][k] = v.clone();
                }
            }
            run_with(cookie, Ok(credits_body()), Ok(sub)).0.account_key
        };
        let both = format!("{SESSION}; {DATA}");
        let base = key(json!({ "userId": "user-abc" }), &both);
        assert_eq!(key(json!({ "userId": "user-abc" }), "__Secure-commandcode_prod_.session_token=different"), base);
        assert_eq!(key(json!({ "userId": "user-abc", "id": "sub_NEW" }), &both), base);
        assert_ne!(key(json!({ "userId": "someone-else" }), &both), base);
        assert_eq!(key(json!({ "userId": null, "metadata": { "commandCodeUserId": "user-abc" } }), &both), base);
        assert_eq!(key(json!({ "userId": null, "user_id": "user-abc", "metadata": null }), &both), base);
        let no_plan = |cookie: &str| {
            run_with(cookie, Ok(credits_body()), Ok(json!({ "success": true, "data": null }))).0.account_key
        };
        assert_eq!(no_plan(&both), no_plan(&format!("{SESSION}; __Secure-commandcode_prod_.session_data=rotated")));
        let values: Values = [("commandcodeCookie".to_string(), both.clone())].into_iter().collect();
        let provider = CommandcodeLimits::new();
        assert!(provider.proves_server_account(&base, &values, &[]));
        assert!(!provider.proves_server_account(&no_plan(&both), &values, &[]));
    }

    #[test]
    fn live_go_account_and_failures() {
        let p = run(
            json!({ "credits": { "monthlyCredits": 10, "purchasedCredits": 0 },
                "windowLimits": { "fiveHour": { "used": 0, "cap": 3, "resetAt": 0 }, "weekly": { "used": 0, "cap": 6, "resetAt": 0 } } }),
            json!({ "success": true, "data": { "userId": "u", "planId": "individual-go",
                "currentPeriodStart": "2026-08-15T04:42:16.000Z", "currentPeriodEnd": "2026-09-15T04:42:16.000Z" } }),
        );
        assert_eq!(
            (p.windows[0].used, p.windows[0].limit, p.windows[0].resets_at.clone()),
            (Some(0.0), Some(3.0), None)
        );
        let b = billing(&p);
        assert_eq!(
            (b[0].remaining, b[0].limit, b[0].used, b[0].used_percent),
            (Some(10.0), Some(10.0), Some(0.0), Some(0.0))
        );
        let (p, _) = run_with(SESSION, Ok(credits_body()), Err(503));
        assert_eq!((p.status.as_str(), p.account_label.as_str()), ("ok", ""));
        for (status, expected) in
            [(401u16, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let (p, _) = run_with(SESSION, Err(status), Ok(subscription_body()));
            assert_eq!(p.status.as_str(), expected);
            assert!(p.windows.is_empty());
        }
        let (p, _) = run_with(SESSION, Ok(json!({ "unexpected": true })), Ok(subscription_body()));
        assert_eq!(p.status.as_str(), "unavailable");
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(fetch_commandcode_limits(&ProbeOptions::default(), &ctx, 0).unwrap()["status"], "notConfigured");
        assert!(declaration().validate().is_ok());
    }

    #[test]
    fn monthly_duration_uses_billing_boundaries() {
        for (start, end, days) in [
            (Some("2026-02-01T08:00:00Z"), "2026-03-01T08:00:00Z", Some(28.0)),
            (Some("2028-02-01T08:00:00Z"), "2028-03-01T08:00:00Z", Some(29.0)),
            (Some("2026-10-19T08:00:00Z"), "2026-11-19T08:00:00Z", Some(31.0)),
            (None, "2026-11-19T08:00:00Z", None),
            (Some("invalid"), "2026-11-19T08:00:00Z", None),
            (Some("2026-12-19T08:00:00Z"), "2026-11-19T08:00:00Z", None),
        ] {
            let mut sub = subscription_body();
            sub["data"]["currentPeriodStart"] = json!(start);
            sub["data"]["currentPeriodEnd"] = json!(end);
            let p = run(credits_body(), sub);
            let monthly = p.windows.iter().find(|w| w.label == "Monthly").unwrap();
            assert_eq!(monthly.window_minutes, days.map(|d: f64| d * 1440.0));
        }
    }
}
