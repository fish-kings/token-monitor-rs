//! TypeSafe limits (upstream `src/shared/providers/typesafe/{account,limits}.js`).
//!
//! Ported: the Console web-session lane — the pasted `Cookie` header
//! (settings `typesafeCookie`, then `TOKEN_MONITOR_TYPESAFE_COOKIE` /
//! `TYPESAFE_COOKIE`), billing-action discovery from the Console bundle
//! (with the per-cookie 12 h cache, the stale-action rediscovery and the
//! scraped token rates), the Next.js server-action billing read, the hourly
//! usage buckets and the balance/usage mapping.
//!
//! Requests go out with `redirect: 'manual'`: a redirect (to sign-in) reads
//! as an expired session.

use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};

use regex::Regex;
use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms};

use super::group_b_util::{abort_or, iso_ms, local_ymd, safe_non_negative_integer, status_row, ymd_key};
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{Request, Response};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const ORIGIN: &str = "https://console.typesafe.ai";
const BILLING_URL: &str = "https://console.typesafe.ai/settings/billing";
const USAGE_URL: &str = "https://console.typesafe.ai/api/usage?granularity=hour";
/// Fallbacks only: the live rates are scraped from the Console bundle.
const INPUT_USD_PER_TOKEN: f64 = 0.042 / 1_000_000.0;
const OUTPUT_USD_PER_TOKEN: f64 = 0.0;
const MAX_CHUNKS: usize = 60;
const ACTION_TTL_MS: i64 = 12 * 60 * 60 * 1000;
/// Bounded to the slot cap so several accounts never evict each other.
const MAX_CACHED_SESSIONS: usize = 21;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    pub input: f64,
    pub output: f64,
}

impl Default for Rates {
    fn default() -> Self {
        Rates { input: INPUT_USD_PER_TOKEN, output: OUTPUT_USD_PER_TOKEN }
    }
}

#[derive(Debug, Clone)]
struct BillingSession {
    action_id: String,
    rates: Rates,
    expires_at: i64,
}

/// The TypeSafe provider. The billing-discovery cache lives on the instance
/// (upstream: module scope).
#[derive(Default)]
pub struct TypesafeLimits {
    sessions: Mutex<VecDeque<(String, BillingSession)>>,
}

impl TypesafeLimits {
    pub fn new() -> Self {
        Self::default()
    }

    fn cached(&self, key: &str, now: i64) -> Option<BillingSession> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.iter().find(|(k, _)| k == key).map(|(_, s)| s.clone()).filter(|s| now < s.expires_at)
    }

    fn store(&self, key: &str, session: BillingSession) {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        sessions.retain(|(k, _)| k != key);
        sessions.push_back((key.to_string(), session));
        while sessions.len() > MAX_CACHED_SESSIONS {
            sessions.pop_front();
        }
    }

    fn forget(&self, key: &str) {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner()).retain(|(k, _)| k != key);
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "typesafe",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["typesafe"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("typesafeCookie")
                .env_fallback(&["TOKEN_MONITOR_TYPESAFE_COOKIE", "TYPESAFE_COOKIE"]),
        ];
        decl.form_fields = vec![FormField { key: "typesafeCookie", required: true, secret: true }];
        decl.status_credential = Some("typesafeCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for TypesafeLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![self.fetch_at(options, ctx, now_ms())?])
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn cookie_name_ok(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c))
}

fn strip_cookie_prefix(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("cookie") {
        let rest = value[6..].trim_start();
        if let Some(stripped) = rest.strip_prefix(':') {
            return stripped.trim().to_string();
        }
    }
    value.to_string()
}

/// `typesafeCookie(env, options)`: a validated `name=value; …` header.
pub fn typesafe_cookie(env: &crate::Env, settings: &serde_json::Map<String, Value>) -> String {
    let explicit = match settings.get("typesafeCookie") {
        Some(Value::String(s)) if !s.is_empty() => s.clone(),
        _ => String::new(),
    };
    let raw = if !explicit.is_empty() {
        explicit
    } else {
        ["TOKEN_MONITOR_TYPESAFE_COOKIE", "TYPESAFE_COOKIE"]
            .iter()
            .find_map(|k| env.get(*k).filter(|v| !v.is_empty()).cloned())
            .unwrap_or_default()
    };
    let value = strip_cookie_prefix(raw.trim());
    if value.is_empty() || value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return String::new();
    }
    let mut pairs = Vec::new();
    for part in value.split(';').filter(|p| !p.trim().is_empty()) {
        let Some(separator) = part.find('=').filter(|i| *i > 0) else { return String::new() };
        let name = part[..separator].trim();
        let cookie_value = part[separator + 1..].trim();
        if !cookie_name_ok(name) {
            return String::new();
        }
        pairs.push(format!("{name}={cookie_value}"));
    }
    pairs.join("; ")
}

// ---------------------------------------------------------------------------
// Responses
// ---------------------------------------------------------------------------

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

fn is_cloudflare_response(response: &Response, body: &str) -> bool {
    if response.status != 403 {
        return false;
    }
    if response.header("cf-mitigated").is_some_and(|v| v.eq_ignore_ascii_case("challenge")) {
        return true;
    }
    let server = response.header("server").unwrap_or("").to_lowercase();
    static CF: OnceLock<Regex> = OnceLock::new();
    let sample: String = body.chars().take(8000).collect();
    server.contains("cloudflare")
        && re(r"(?i)Just a moment|Attention Required|challenge-platform|cf-chl", &CF).is_match(&sample)
}

fn response_error(response: &Response, body: &str) -> ProbeError {
    if is_cloudflare_response(response, body) {
        return ProbeError::unavailable("TypeSafe blocked by Cloudflare").with_http_status(response.status);
    }
    let status = response.status;
    if status == 401 || status == 403 || (300..400).contains(&status) {
        return ProbeError::unauthorized("TypeSafe session expired").with_http_status(status);
    }
    if status == 429 {
        return ProbeError::new(tm_core::limits::LimitStatus::SourceRateLimited, "TypeSafe rate limited")
            .with_http_status(status);
    }
    ProbeError::unavailable(format!("TypeSafe returned {status}")).with_http_status(status)
}

/// `readResponse(response, 'text')`.
fn read_text(response: &Response) -> Result<String, ProbeError> {
    let body = response.text();
    if !response.ok() {
        return Err(response_error(response, &body));
    }
    static SIGN_IN: OnceLock<Regex> = OnceLock::new();
    static HTML: OnceLock<Regex> = OnceLock::new();
    static LOGIN_TREE: OnceLock<Regex> = OnceLock::new();
    let head5000: String = body.chars().take(5000).collect();
    let head500: String = body.chars().take(500).collect();
    if (re(r"(?i)\b(?:sign in|log in)\b", &SIGN_IN).is_match(&head5000) && re(r"(?i)<html", &HTML).is_match(&head500))
        || re(r#"\\?"\(auth\)\\?",\{\\?"children\\?":\[\\?"login\\?""#, &LOGIN_TREE).is_match(&body)
    {
        return Err(ProbeError::unauthorized("TypeSafe session expired"));
    }
    Ok(body)
}

fn read_json(response: &Response) -> Result<Value, ProbeError> {
    let body = read_text(response)?;
    serde_json::from_str(&body).map_err(|_| ProbeError::parse("Invalid TypeSafe usage response"))
}

fn request(url: &str, cookie: &str) -> Result<Request, ProbeError> {
    if !url.starts_with(&format!("{ORIGIN}/")) {
        return Err(ProbeError::unavailable("Unexpected TypeSafe origin"));
    }
    // The Console's Cloudflare challenge also checks the client hints.
    Ok(Request::get(url).header("Cookie", cookie).browser().manual_redirect())
}

// ---------------------------------------------------------------------------
// Bundle scraping
// ---------------------------------------------------------------------------

fn plausible_token_rate(rate: f64) -> bool {
    rate.is_finite() && (0.0..1e-3).contains(&rate)
}

fn js_number_literal(raw: &str) -> Option<f64> {
    raw.trim().parse::<f64>().ok().filter(|v| v.is_finite())
}

/// `extractRate(chunk, name)`.
pub fn extract_rate(chunk: &str, name: &str) -> Option<f64> {
    let entry = Regex::new(&format!(r#""{}"\s*,\s*[\w$.eE+-]+\s*,\s*([\w$.eE+-]+)"#, regex::escape(name))).ok()?;
    let caps = entry.captures(chunk)?;
    let raw = caps.get(1)?.as_str();
    let entry_index = caps.get(0)?.start();
    static LITERAL: OnceLock<Regex> = OnceLock::new();
    if re(r"^(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?$", &LITERAL).is_match(raw) {
        let value = js_number_literal(raw)?;
        return plausible_token_rate(value).then_some(value);
    }
    static IDENT: OnceLock<Regex> = OnceLock::new();
    if !re(r"^[\w$]+$", &IDENT).is_match(raw) {
        return None;
    }
    let assignments =
        Regex::new(&format!(r"(?:^|[^\w$]){}\s*=\s*([\d.eE+-]+(?:\s*/\s*[\d.eE+-]+)?)", regex::escape(raw))).ok()?;
    let latest = assignments.captures_iter(&chunk[..entry_index]).filter_map(|c| c.get(1)).last()?.as_str();
    let mut parts = latest.split('/').map(|p| p.trim().parse::<f64>().unwrap_or(f64::NAN));
    let numerator = parts.next().unwrap_or(f64::NAN);
    let value = match parts.next() {
        Some(denominator) => {
            if !denominator.is_finite() || denominator == 0.0 {
                return None;
            }
            numerator / denominator
        }
        None => numerator,
    };
    plausible_token_rate(value).then_some(value)
}

/// `new URL(src, ORIGIN).href` for the shapes script tags use.
fn resolve_script_url(src: &str) -> String {
    let lower = src.to_ascii_lowercase();
    if lower.starts_with("https://") || lower.starts_with("http://") {
        src.to_string()
    } else if let Some(rest) = src.strip_prefix("//") {
        format!("https://{rest}")
    } else if src.starts_with('/') {
        format!("{ORIGIN}{src}")
    } else {
        format!("{ORIGIN}/{src}")
    }
}

/// The billing action id from one bundle chunk.
fn action_id(chunk: &str) -> Option<String> {
    static ACTION: OnceLock<Regex> = OnceLock::new();
    re(r#"(?i)"([0-9a-f]{40,})"[^)]{0,150}"getBillingOverviewResult""#, &ACTION)
        .captures(chunk)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

fn script_urls(html: &str) -> Vec<String> {
    static SCRIPT: OnceLock<Regex> = OnceLock::new();
    static JS: OnceLock<Regex> = OnceLock::new();
    let mut urls: Vec<String> = Vec::new();
    for caps in re(r#"(?i)<script\b[^>]*\bsrc=["']([^"']+)["'][^>]*>"#, &SCRIPT).captures_iter(html) {
        let url = resolve_script_url(&caps[1]);
        if url.starts_with(&format!("{ORIGIN}/")) && re(r"(?i)\.js(?:$|\?)", &JS).is_match(&url) && !urls.contains(&url)
        {
            urls.push(url);
        }
    }
    urls
}

impl TypesafeLimits {
    fn discover_billing(&self, ctx: &ProbeContext, cookie: &str, now: i64) -> Result<BillingSession, ProbeError> {
        let html = read_text(&ctx.http.send(request(BILLING_URL, cookie)?.header("Accept", "text/html"))?)?;
        let mut action = String::new();
        let mut input_rate: Option<f64> = None;
        let mut output_rate: Option<f64> = None;
        for url in script_urls(&html).into_iter().take(MAX_CHUNKS) {
            ctx.cancel.check()?;
            let response = ctx.http.send(request(&url, cookie)?)?;
            if !response.ok() {
                continue;
            }
            let chunk = response.text();
            if action.is_empty() {
                action = action_id(&chunk).unwrap_or_default();
            }
            if input_rate.is_none() {
                input_rate = extract_rate(&chunk, "INPUT_TOKEN_COST_USD");
            }
            if output_rate.is_none() {
                output_rate = extract_rate(&chunk, "OUTPUT_TOKEN_COST_USD");
            }
            if !action.is_empty() && input_rate.is_some() && output_rate.is_some() {
                break;
            }
        }
        if action.is_empty() {
            return Err(ProbeError::unavailable("TypeSafe billing action unavailable"));
        }
        let session = BillingSession {
            action_id: action,
            rates: Rates {
                input: input_rate.unwrap_or(INPUT_USD_PER_TOKEN),
                output: output_rate.unwrap_or(OUTPUT_USD_PER_TOKEN),
            },
            expires_at: now + ACTION_TTL_MS,
        };
        self.store(&hash_key(&["typesafe", cookie]), session.clone());
        Ok(session)
    }

    fn billing_action(&self, ctx: &ProbeContext, cookie: &str, now: i64) -> Result<(Value, Rates), ProbeError> {
        let key = hash_key(&["typesafe", cookie]);
        let mut session = match self.cached(&key, now) {
            Some(s) => s,
            None => self.discover_billing(ctx, cookie, now)?,
        };
        let post = |id: &str| -> Result<Response, ProbeError> {
            let mut req = request(BILLING_URL, cookie)?
                .header("Origin", ORIGIN)
                .header("Next-Action", id)
                .header("Accept", "text/x-component")
                .header("Content-Type", "application/json")
                .body(b"[]".to_vec());
            req.method = reqwest::Method::POST;
            ctx.http.send(req)
        };
        let mut response = post(&session.action_id)?;
        if response.status == 404 && response.header("x-nextjs-action-not-found") == Some("1") {
            self.forget(&key);
            session = self.discover_billing(ctx, cookie, now)?;
            response = post(&session.action_id)?;
        }
        let body = read_text(&response)?;
        let billing = parse_billing_body(&body)?;
        Ok((billing, session.rates))
    }
}

/// The server action's RSC lines: the first `n:{…"ok":…}` result.
fn parse_billing_body(body: &str) -> Result<Value, ProbeError> {
    for line in body.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        let Some(separator) = line.find(':').filter(|i| *i >= 1) else { continue };
        let Ok(result) = serde_json::from_str::<Value>(&line[separator + 1..]) else { continue };
        let Some(map) = result.as_object() else { continue };
        if !map.contains_key("ok") {
            continue;
        }
        if result["ok"] != Value::Bool(true) {
            return Err(ProbeError::unavailable("TypeSafe billing request failed"));
        }
        let billing = &result["data"]["billing"];
        if !billing.is_object() || billing.get("balance").and_then(Value::as_f64).filter(|v| v.is_finite()).is_none() {
            return Err(ProbeError::unavailable("TypeSafe billing balance missing"));
        }
        return Ok(billing.clone());
    }
    Err(ProbeError::unavailable("TypeSafe billing response changed"))
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

/// `planLabel`: `free_plan` → `Free`.
pub fn plan_label(plan: &str) -> String {
    let trimmed = plan.trim();
    let base = if trimmed.to_ascii_lowercase().ends_with("_plan") { &trimmed[..trimmed.len() - 5] } else { trimmed };
    let cleaned = base.replace('_', " ");
    let cleaned = cleaned.trim();
    let mut out = String::with_capacity(cleaned.len());
    let mut prev_word = false;
    for c in cleaned.chars() {
        let word = c.is_ascii_alphanumeric() || c == '_';
        out.extend(if word && !prev_word { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
        prev_word = word;
    }
    out
}

fn active_credit_grants(credits: Option<&Value>, now: i64) -> Vec<Value> {
    let Some(list) = credits.and_then(Value::as_array) else { return Vec::new() };
    let mut grants: Vec<(f64, i64)> = list
        .iter()
        .filter(|c| c.is_object())
        .filter_map(|c| {
            let amount = c.get("remaining").and_then(Value::as_f64).filter(|a| a.is_finite() && *a > 0.0)?;
            let expires = parse_iso_ms(c.get("expiresAt")?.as_str()?)?;
            (expires > now).then_some((amount, expires))
        })
        .collect();
    grants.sort_by_key(|g| g.1);
    grants
        .into_iter()
        .take(24)
        .map(|(amount, expires)| json!({ "amount": amount, "currency": "USD", "expiresAt": iso_ms(expires as f64) }))
        .collect()
}

/// `parseUsage`'s totals.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageTotals {
    pub today: f64,
    pub week: f64,
    pub month: f64,
    pub month_input: f64,
    pub month_output: f64,
    pub month_requests: f64,
    pub month_cost: f64,
}

/// `parseUsage(body, now, rates)`: local-day buckets.
pub fn parse_usage(body: &Value, now: i64, rates: Rates) -> Result<UsageTotals, ProbeError> {
    let Some(buckets) = body.get("buckets").and_then(Value::as_array) else {
        return Err(ProbeError::unavailable("TypeSafe usage response changed"));
    };
    let input_rate = if rates.input.is_finite() { rates.input } else { INPUT_USD_PER_TOKEN };
    let output_rate = if rates.output.is_finite() { rates.output } else { OUTPUT_USD_PER_TOKEN };
    let today_ymd = local_ymd(now);
    let today = ymd_key(today_ymd);
    let today_date =
        chrono::NaiveDate::from_ymd_opt(today_ymd.0, today_ymd.1, today_ymd.2).unwrap_or(chrono::NaiveDate::MIN);
    let week_date = today_date - chrono::Duration::days(6);
    let week_start = format!("{}", week_date.format("%Y-%m-%d"));
    let month_start = ymd_key((today_ymd.0, today_ymd.1, 1));
    static DAY: OnceLock<Regex> = OnceLock::new();
    let mut totals = UsageTotals::default();
    for bucket in buckets {
        let timestamp = bucket.get("day").and_then(Value::as_str).unwrap_or("");
        let day = if re(r"^\d{4}-\d{2}-\d{2}T", &DAY).is_match(timestamp) {
            parse_iso_ms(timestamp).map(|ms| ymd_key(local_ymd(ms))).unwrap_or_default()
        } else {
            String::new()
        };
        let input = safe_non_negative_integer(bucket.get("inputTokens"));
        let output = safe_non_negative_integer(bucket.get("outputTokens"));
        let requests = safe_non_negative_integer(bucket.get("requests"));
        let (Some(input), Some(output), Some(requests)) = (input, output, requests) else {
            return Err(ProbeError::unavailable("Invalid TypeSafe usage bucket"));
        };
        if day.is_empty() {
            return Err(ProbeError::unavailable("Invalid TypeSafe usage bucket"));
        }
        let spend = input * input_rate + output * output_rate;
        if day == today {
            totals.today += input + output;
        }
        if day >= week_start && day <= today {
            totals.week += input + output;
        }
        if day >= month_start && day <= today {
            totals.month += input + output;
            totals.month_input += input;
            totals.month_output += output;
            totals.month_requests += requests;
            totals.month_cost += spend;
        }
    }
    Ok(totals)
}

impl TypesafeLimits {
    fn fetch_at(&self, options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
        let updated_at = iso_ms(now as f64).unwrap_or_default();
        let cookie = typesafe_cookie(&ctx.env, &options.settings);
        if cookie.is_empty() {
            return Ok(status_row("typesafe", "web", "notConfigured", &updated_at));
        }
        let read = || -> Result<Value, ProbeError> {
            let (billing, rates) = self.billing_action(ctx, &cookie, now)?;
            let usage_body =
                read_json(&ctx.http.send(request(USAGE_URL, &cookie)?.header("Accept", "application/json"))?)?;
            let usage = parse_usage(&usage_body, now, rates)?;
            let tranches = active_credit_grants(billing.get("credits"), now);
            let balance = billing["balance"].as_f64().unwrap_or(0.0);
            let mut window = json!({
                "kind": "billing", "metric": "credits", "label": "Balance",
                "remaining": balance, "currency": "USD"
            });
            if let Some(first) = tranches.first() {
                window["resetsAt"] = first["expiresAt"].clone();
                window["boundaryKind"] = json!("expiry");
            }
            Ok(json!({
                "provider": "typesafe", "source": "web", "updatedAt": updated_at, "status": "ok",
                "accountKey": hash_key(&["typesafe", &cookie]),
                "accountLabel": plan_label(billing.get("plan").and_then(Value::as_str).unwrap_or("")),
                "windows": [window],
                "balance": { "amount": balance, "currency": "USD", "monthSpend": usage.month_cost, "tranches": tranches },
                "usageSummary": {
                    "period": "month", "todayTokens": usage.today, "weekTokens": usage.week,
                    "inputTokens": usage.month_input, "outputTokens": usage.month_output,
                    "totalTokens": usage.month, "requests": usage.month_requests, "standardCost": usage.month_cost
                }
            }))
        };
        match read() {
            Ok(row) => Ok(row),
            Err(error) => {
                let error = abort_or(error, ctx)?;
                Ok(status_row("typesafe", "web", error.provider_status().as_str(), &updated_at))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::FixtureTransport;
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    const ACTION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    fn now() -> i64 {
        parse_iso_ms("2026-09-23T12:00:00Z").unwrap()
    }

    fn settings(cookie: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("typesafeCookie".into(), json!(cookie));
        o
    }

    /// The fixture transport keys by URL only, so the GET page and the POST
    /// action share `BILLING_URL`: queue page, then action answers.
    fn run(
        billing: Value,
        chunk: &str,
        usage: Value,
        usage_status: u16,
        stale_once: bool,
    ) -> (Value, Arc<FixtureTransport>) {
        let t = FixtureTransport::new();
        let page = Response::new(200, vec![], b"<html><script src=\"/_next/chunk.js\"></script></html>".to_vec());
        let action = Response::new(
            200,
            vec![],
            format!("0:{}\n", json!({ "ok": true, "data": { "billing": billing } })).into_bytes(),
        );
        t.respond(BILLING_URL, Ok(page.clone()));
        if stale_once {
            t.respond(
                BILLING_URL,
                Ok(Response::new(404, vec![("x-nextjs-action-not-found".into(), "1".into())], Vec::new())),
            );
            t.respond(BILLING_URL, Ok(page));
        }
        t.respond(BILLING_URL, Ok(action));
        t.respond(&format!("{ORIGIN}/_next/chunk.js"), Ok(Response::new(200, vec![], chunk.as_bytes().to_vec())));
        t.respond_json(USAGE_URL, usage_status, &usage);
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let row = TypesafeLimits::new().fetch_at(&settings("session=secret"), &ctx, now()).unwrap();
        (row, t)
    }

    fn default_chunk() -> String {
        format!("\"{ACTION}\",\"getBillingOverviewResult\"")
    }

    fn one_bucket() -> Value {
        json!({ "buckets": [{ "day": "2026-09-21T05:00:00+00:00", "inputTokens": 1888, "outputTokens": 249, "requests": 6 }] })
    }

    fn norm(row: &Value) -> LimitProvider {
        normalize_limit_provider(row).unwrap()
    }

    #[test]
    fn cookie_accepts_a_full_header_and_rejects_malformed_values() {
        let s = |v: &str| {
            let mut m = serde_json::Map::new();
            m.insert("typesafeCookie".into(), json!(v));
            typesafe_cookie(&Env::new(), &m)
        };
        assert_eq!(s("Cookie: session=secret; second=ok"), "session=secret; second=ok");
        assert_eq!(s("session=secret; preference="), "session=secret; preference=");
        assert_eq!(s("session=secret; "), "session=secret");
        assert_eq!(s("session=secret; invalid"), "");
        assert_eq!(s("session=secret\nHost: evil"), "");
        assert_eq!(s("Bearer secret"), "");
    }

    #[test]
    fn balance_and_usage_stay_distinct() {
        let usage = json!({ "buckets": [
            { "day": "2026-09-21T05:00:00+00:00", "inputTokens": 1888, "outputTokens": 249, "requests": 6 },
            { "day": "2026-09-05T05:00:00+00:00", "inputTokens": 1000, "outputTokens": 10, "requests": 2 },
            { "day": "2026-08-30T05:00:00+00:00", "inputTokens": 5000, "outputTokens": 50, "requests": 9 }
        ] });
        let billing = json!({ "balance": 5, "spent": 0, "plan": "free_plan", "resetsInDays": 7 });
        let (row, t) = run(billing, &default_chunk(), usage, 200, false);
        let p = norm(&row);
        assert_eq!(p.status.as_str(), "ok");
        assert_eq!(p.account_label, "Free");
        assert!(p.windows[0].is_credits());
        assert_eq!(p.windows[0].remaining, Some(5.0));
        assert!(p.windows[0].show_meter);
        assert_eq!(p.windows[0].resets_at, None);
        let summary = p.usage_summary.unwrap();
        assert_eq!(summary.period, "month");
        assert_eq!(summary.week_tokens, Some(2137));
        assert_eq!(summary.total_tokens, Some(3147));
        assert_eq!(summary.input_tokens, Some(2888));
        assert_eq!(summary.output_tokens, Some(259));
        assert_eq!(summary.requests, Some(8));
        let expected = (1888.0 + 1000.0) * 0.042 / 1_000_000.0;
        assert!((summary.standard_cost.unwrap() - expected).abs() < 1e-15);
        let balance = p.balance.unwrap();
        assert!((balance.month_spend.unwrap() - expected).abs() < 1e-15);
        assert_eq!(balance.week_spend, None);
        let requests = t.requests.lock().unwrap();
        assert!(requests.iter().any(|r| r.method == reqwest::Method::POST && r.body.as_deref() == Some(&b"[]"[..])));
        for r in requests.iter() {
            assert!(r.headers.iter().any(|(k, v)| k == "Cookie" && v == "session=secret"));
            assert!(r.headers.iter().any(|(k, _)| k == "sec-ch-ua"));
            assert!(r.headers.iter().any(|(k, v)| k == "sec-ch-ua-mobile" && v == "?0"));
        }
        assert!(!row.to_string().contains("session=secret"));
    }

    #[test]
    fn usage_failure_does_not_invent_a_zero() {
        let (row, _) = run(json!({ "balance": 5, "plan": "free_plan" }), &default_chunk(), json!({}), 401, false);
        let p = norm(&row);
        assert_eq!(p.status.as_str(), "unauthorized");
        assert!(p.windows.is_empty());
        assert_eq!(p.balance, None);
    }

    #[test]
    fn rejects_malformed_buckets() {
        let body = json!({ "buckets": [{ "day": "2026-09-21T05:00:00+00:00", "inputTokens": "1888", "outputTokens": 249, "requests": 6 }] });
        assert!(parse_usage(&body, now(), Rates::default()).is_err());
    }

    #[test]
    fn keeps_only_active_credit_grants() {
        let billing = json!({ "balance": 7, "plan": "free_plan", "credits": [
            { "amount": 5, "remaining": 2, "expiresAt": "2026-10-21T00:00:00Z" },
            { "amount": 5, "remaining": 0, "expiresAt": "2026-10-01T00:00:00Z" },
            { "amount": 3, "remaining": 1, "expiresAt": "2026-10-01T00:00:00Z" },
            { "amount": 5, "remaining": 3, "expiresAt": "2026-09-22T00:00:00Z" },
            { "amount": 1, "remaining": 1, "expiresAt": "invalid" }
        ] });
        let (row, _) = run(billing, &default_chunk(), one_bucket(), 200, false);
        let p = norm(&row);
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-10-01T00:00:00.000Z"));
        assert_eq!(p.windows[0].boundary_kind.as_deref(), Some("expiry"));
        let tranches = p.balance.unwrap().tranches;
        assert_eq!(tranches.len(), 2);
        assert_eq!((tranches[0].amount, tranches[0].expires_at.as_deref()), (1.0, Some("2026-10-01T00:00:00.000Z")));
        assert_eq!((tranches[1].amount, tranches[1].expires_at.as_deref()), (2.0, Some("2026-10-21T00:00:00.000Z")));
    }

    #[test]
    fn rediscovers_a_stale_action_once() {
        let (row, t) = run(json!({ "balance": 5, "plan": "free_plan" }), &default_chunk(), one_bucket(), 200, true);
        assert_eq!(row["status"], "ok");
        let posts = t.requests.lock().unwrap().iter().filter(|r| r.method == reqwest::Method::POST).count();
        assert_eq!(posts, 2);
    }

    #[test]
    fn bundle_rates_resolve_and_fall_back() {
        let cost = |chunk: String| {
            let (row, _) = run(json!({ "balance": 5 }), &chunk, one_bucket(), 200, false);
            norm(&row).usage_summary.unwrap().standard_cost.unwrap()
        };
        let a = |prefix: &str| format!("{prefix}\"{ACTION}\",\"getBillingOverviewResult\"");
        let close = |a: f64, b: f64| (a - b).abs() < 1e-15;
        assert!(close(
            cost(a("let gt=.05/1e6;t.s([\"INPUT_TOKEN_COST_USD\",0,gt,\"OUTPUT_TOKEN_COST_USD\",0,0]);")),
            1888.0 * 0.05 / 1e6
        ));
        assert!(close(cost(a("t.s([\"INPUT_TOKEN_COST_USD\",0,0.000000042]);")), 1888.0 * 0.000000042));
        assert!(close(cost(a("t.s([\"INPUT_TOKEN_COST_USD\",0,4.2e-8]);")), 1888.0 * 4.2e-8));
        assert!(close(cost(a("gt=1;gt=.042/1e6;t.s([\"INPUT_TOKEN_COST_USD\",0,gt]);gt=2;")), 1888.0 * 0.042 / 1e6));
        assert!(close(cost(a("gt=.05/1e6;gt=1/0;t.s([\"INPUT_TOKEN_COST_USD\",0,gt]);")), 1888.0 * 0.042 / 1e6));
        assert!(close(
            cost(a("let gt=.05/1e6;(()=>{let gt=1})();t.s([\"INPUT_TOKEN_COST_USD\",0,gt]);")),
            1888.0 * 0.042 / 1e6
        ));
        assert!(close(cost(a("gt=-1/1e6;t.s([\"INPUT_TOKEN_COST_USD\",0,gt]);")), 1888.0 * 0.042 / 1e6));
        assert!(close(cost(a("t.s([\"INPUT_TOKEN_COST_USD\",0,1]);")), 1888.0 * 0.042 / 1e6));
        assert!(close(cost(default_chunk()), 1888.0 * 0.042 / 1e6));
    }

    #[test]
    fn prettifies_plan_label() {
        let (row, _) =
            run(json!({ "balance": 25, "spent": 3, "plan": "pro_plan" }), &default_chunk(), one_bucket(), 200, false);
        assert_eq!(norm(&row).account_label, "Pro");
        assert_eq!(plan_label("team_max_plan"), "Team Max");
    }

    #[test]
    fn cloudflare_challenge_is_unavailable_not_expired() {
        let status_for = |response: Response| {
            let t = FixtureTransport::new();
            t.respond(BILLING_URL, Ok(response));
            let ctx = ProbeContext::for_test(Env::new(), t);
            TypesafeLimits::new().fetch_at(&settings("session=secret"), &ctx, now()).unwrap()["status"].clone()
        };
        let body = b"<html><title>Just a moment...</title>challenge-platform</html>".to_vec();
        assert_eq!(
            status_for(Response::new(403, vec![("server".into(), "cloudflare".into())], body.clone())),
            "unavailable"
        );
        assert_eq!(
            status_for(Response::new(403, vec![("cf-mitigated".into(), "challenge".into())], body)),
            "unavailable"
        );
        assert_eq!(status_for(Response::new(403, vec![], b"Forbidden".to_vec())), "unauthorized");
    }

    #[test]
    fn sign_in_redirect_is_expired() {
        let t = FixtureTransport::new();
        let login = vec![("Location".to_string(), format!("{ORIGIN}/login"))];
        t.respond(BILLING_URL, Ok(Response::new(307, login, Vec::new())));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let row = TypesafeLimits::new().fetch_at(&settings("session=secret"), &ctx, now()).unwrap();
        assert_eq!(row["status"], "unauthorized");
        assert!(t.requests.lock().unwrap().iter().all(|r| r.redirect == crate::http::Redirect::Manual));
    }

    #[test]
    fn discovery_is_cached_per_cookie() {
        let provider = TypesafeLimits::new();
        let t = FixtureTransport::new();
        let page = Response::new(200, vec![], b"<script src=\"/chunk.js\"></script>".to_vec());
        let action = Response::new(
            200,
            vec![],
            format!("0:{}", json!({ "ok": true, "data": { "billing": { "balance": 5 } } })).into_bytes(),
        );
        // page then action; repeated action answers afterwards.
        t.respond(BILLING_URL, Ok(page));
        t.respond(BILLING_URL, Ok(action));
        t.respond(&format!("{ORIGIN}/chunk.js"), Ok(Response::new(200, vec![], default_chunk().into_bytes())));
        t.respond_json(USAGE_URL, 200, &one_bucket());
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        for _ in 0..3 {
            assert_eq!(provider.fetch_at(&settings("Cookie: session=a; "), &ctx, now()).unwrap()["status"], "ok");
        }
        let chunk_reads = t.requests.lock().unwrap().iter().filter(|r| r.url.ends_with("/chunk.js")).count();
        assert_eq!(chunk_reads, 1);
    }

    #[test]
    fn not_configured_without_cookie() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let row = TypesafeLimits::new().fetch_at(&ProbeOptions::default(), &ctx, now()).unwrap();
        assert_eq!(row["status"], "notConfigured");
        assert!(declaration().validate().is_ok());
    }
}
