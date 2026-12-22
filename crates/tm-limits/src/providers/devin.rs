//! Devin limits (upstream `src/shared/providers/devin/{account,limits}.js`).
//!
//! Ported: the bearer-token web lane (settings `devinBearerToken` /
//! `devinOrganization`, then the `TOKEN_MONITOR_DEVIN_*` / `DEVIN_*` env
//! lanes), organization normalization and the quota endpoint candidates,
//! `parseDevinUsage` (current and nested quota shapes, hidden quotas,
//! overage balance), the subscription plan lookup on one shared budget and
//! the membership email with its runtime-state cache.
//!
//! Not here: `paths.js` / `sessionMetadata.js` belong to the usage
//! collector, not to limits.

use std::sync::OnceLock;
use std::time::Instant;

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, now_ms};

use super::group_b_util::{abort_or, clamp_percent, clean_secret_str, iso_ms, status_row, to_iso};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::{BROWSER_USER_AGENT, Request, Response};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const DEVIN_ORIGIN: &str = "https://app.devin.ai";
pub const DEVIN_FETCH_TIMEOUT_MS: u64 = 15_000;
const DEVIN_MEMBERSHIP_TIMEOUT_MS: u64 = 3_000;
const DEVIN_EMAIL_TTL_MS: i64 = 60 * 60_000;
const DEVIN_EMAIL_RETRY_MS: i64 = 5 * 60_000;

/// The Devin provider.
#[derive(Default)]
pub struct DevinLimits;

impl DevinLimits {
    pub fn new() -> Self {
        DevinLimits
    }
}

fn resolve_token(env: &Env) -> String {
    devin_bearer_token(env, "")
}

fn resolve_organization(env: &Env) -> String {
    devin_organization(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "devin",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["devin"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("devinBearerToken").resolve(resolve_token),
            AccountField::setting("devinOrganization").resolve(resolve_organization),
        ];
        decl.form_fields = vec![
            FormField { key: "devinBearerToken", required: true, secret: true },
            FormField { key: "devinOrganization", required: true, secret: false },
        ];
        decl.status_credential = Some("devinBearerToken");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for DevinLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_devin_limits(options, ctx, now_ms)?])
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// `devinBearerToken(env, options)`.
pub fn devin_bearer_token(env: &Env, explicit: &str) -> String {
    static AUTH: OnceLock<Regex> = OnceLock::new();
    static BEARER: OnceLock<Regex> = OnceLock::new();
    let candidates = [
        explicit.to_string(),
        env.get("TOKEN_MONITOR_DEVIN_BEARER_TOKEN").cloned().unwrap_or_default(),
        env.get("DEVIN_BEARER_TOKEN").cloned().unwrap_or_default(),
        env.get("DEVIN_AUTHORIZATION").cloned().unwrap_or_default(),
    ];
    for candidate in candidates {
        let token = clean_secret_str(&candidate);
        if token.is_empty() {
            continue;
        }
        let token = re(r"(?i)^authorization\s*:\s*", &AUTH).replace(&token, "").into_owned();
        let token = re(r"(?i)^bearer\s+", &BEARER).replace(&token, "").trim().to_string();
        if !token.is_empty() {
            return token;
        }
    }
    String::new()
}

fn internal_organization_id(value: &str) -> String {
    static ORG: OnceLock<Regex> = OnceLock::new();
    let trimmed = value.trim();
    let raw = if trimmed.to_ascii_lowercase().starts_with("organizations/") { &trimmed[14..] } else { trimmed };
    if re(r"^org[-_][A-Za-z0-9]+$", &ORG).is_match(raw) { raw.to_string() } else { String::new() }
}

/// `(host, pathname)` of an absolute URL, as `new URL()` reads the common
/// shapes; `None` when the text is not an absolute URL.
fn url_host_path(text: &str) -> Option<(String, String)> {
    let (scheme, rest) = text.split_once("://")?;
    if scheme.is_empty() || !scheme.chars().all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let host = authority.rsplit('@').next().unwrap_or("").split(':').next().unwrap_or("").to_lowercase();
    if host.is_empty() {
        return None;
    }
    let after = &rest[end..];
    let path_end = after.find(['?', '#']).unwrap_or(after.len());
    let path = if after.starts_with('/') { after[..path_end].to_string() } else { "/".to_string() };
    Some((host, path))
}

/// `normalizeDevinOrganization(value)`.
pub fn normalize_devin_organization(value: &str) -> String {
    let mut raw = value.trim().to_string();
    if raw.is_empty() {
        return String::new();
    }
    if let Some((host, pathname)) = url_host_path(&raw)
        && (host == "devin.ai" || host.ends_with(".devin.ai"))
    {
        let parts: Vec<&str> = pathname.split('/').filter(|p| !p.is_empty()).collect();
        raw = if parts.len() >= 2 && (parts[0] == "org" || parts[0] == "organizations") {
            format!("{}/{}", parts[0], parts[1])
        } else {
            pathname
        };
    }
    let raw = raw.trim_matches('/').to_string();
    if raw.starts_with("org/") || raw.starts_with("organizations/") {
        return raw;
    }
    if internal_organization_id(&raw).is_empty() { format!("org/{raw}") } else { format!("organizations/{raw}") }
}

/// `devinOrganization(env, options)`.
pub fn devin_organization(env: &Env, explicit: &str) -> String {
    let mut value = explicit.to_string();
    for name in ["TOKEN_MONITOR_DEVIN_ORGANIZATION", "DEVIN_ORGANIZATION", "DEVIN_ORG"] {
        if value.is_empty() {
            value = env.get(name).cloned().unwrap_or_default();
        }
    }
    normalize_devin_organization(&value)
}

fn unique(paths: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in paths {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

/// `devinQuotaUrls(organization)`.
pub fn devin_quota_urls(organization: &str) -> Vec<String> {
    let normalized = normalize_devin_organization(organization);
    if normalized.is_empty() {
        return Vec::new();
    }
    let internal = internal_organization_id(&normalized);
    let mut paths = Vec::new();
    if !internal.is_empty() {
        paths.push(internal.clone());
    }
    paths.push(normalized.clone());
    if let Some(rest) = normalized.strip_prefix("org/") {
        paths.push(rest.to_string());
    }
    if !normalized.starts_with("org/") && !normalized.starts_with("organizations/") {
        paths.push(format!("org/{normalized}"));
    }
    if !internal.is_empty() {
        paths.push(format!("organizations/{internal}"));
    }
    unique(paths).into_iter().map(|p| format!("{DEVIN_ORIGIN}/api/{p}/billing/quota/usage")).collect()
}

/// `devinSubscriptionUrls(organization)`.
pub fn devin_subscription_urls(organization: &str) -> Vec<String> {
    let normalized = normalize_devin_organization(organization);
    if normalized.is_empty() {
        return Vec::new();
    }
    let internal = internal_organization_id(&normalized);
    let mut paths = Vec::new();
    if !internal.is_empty() {
        paths.push("billing/subscription".to_string());
    }
    paths.push(format!("{normalized}/billing/subscription"));
    if !internal.is_empty() {
        paths.push(format!("{internal}/billing/subscription"));
        paths.push(format!("organizations/{internal}/billing/subscription"));
    }
    if let Some(rest) = normalized.strip_prefix("org/") {
        paths.push(format!("{rest}/billing/subscription"));
    }
    unique(paths).into_iter().map(|p| format!("{DEVIN_ORIGIN}/api/{p}")).collect()
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn title_words(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_word = false;
    for c in text.chars() {
        let word = c.is_ascii_alphanumeric() || c == '_';
        if word && !prev_word {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        prev_word = word;
    }
    out
}

fn clean_plan_name(value: Option<&Value>) -> String {
    static SEP: OnceLock<Regex> = OnceLock::new();
    let Some(Value::String(s)) = value else { return String::new() };
    let raw = s.trim();
    if raw.is_empty() {
        return String::new();
    }
    let spaced = re(r"[_-]+", &SEP).replace_all(raw, " ");
    title_words(&spaced.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn plan_slug(slug: &str) -> Option<&'static str> {
    Some(match slug {
        "free" => "Free",
        "trial" => "Trial",
        "core" => "Core",
        "pro" => "Pro",
        "pro-trial" => "Pro Trial",
        "team" => "Team",
        "teams-v2" => "Teams",
        "enterprise" => "Enterprise",
        _ => return None,
    })
}

/// `parseDevinSubscriptionPlan(body)`.
pub fn parse_devin_subscription_plan(body: &Value) -> String {
    if !body.is_object() {
        return String::new();
    }
    let candidates = [
        body.get("plan_name"),
        body.get("planName"),
        body.get("slug"),
        body.get("plan_slug"),
        body.get("plan").and_then(|p| p.get("slug")),
        body.get("plan").and_then(|p| p.get("name")),
        body.get("subscription").and_then(|p| p.get("slug")),
        body.get("subscription").and_then(|p| p.get("name")),
        body.get("name"),
    ];
    for candidate in candidates {
        let raw = candidate.and_then(Value::as_str).unwrap_or("").trim();
        if raw.is_empty() {
            continue;
        }
        if let Some(known) = plan_slug(&raw.to_lowercase()) {
            return known.to_string();
        }
        let cleaned = clean_plan_name(candidate);
        if !cleaned.is_empty() {
            return cleaned;
        }
    }
    String::new()
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => super::group_b_util::js_number(s.trim()),
        _ => None,
    }
}

fn percent(value: Option<&Value>) -> Option<f64> {
    finite_number(value).map(|p| clamp_percent(if p <= 1.0 { p * 100.0 } else { p }))
}

fn current_percent(value: Option<&Value>) -> Option<f64> {
    finite_number(value).map(|p| clamp_percent(if p < 1.0 { p * 100.0 } else { p }))
}

fn nullish<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| value.get(*k).filter(|v| !v.is_null()))
}

fn quota_percent(value: &Value) -> Option<f64> {
    if let Some(direct) = percent(Some(value)) {
        return Some(direct);
    }
    if !value.is_object() {
        return None;
    }
    for key in
        ["used_percent", "usedPercent", "usage_percent", "usagePercent", "percent_used", "percentUsed", "percent"]
    {
        if let Some(r) = percent(value.get(key)) {
            return Some(r);
        }
    }
    for key in ["remaining_percent", "remainingPercent", "percent_remaining", "percentRemaining"] {
        if let Some(r) = percent(value.get(key)) {
            return Some((100.0 - r).max(0.0));
        }
    }
    let used = finite_number(nullish(value, &["used", "usage", "used_count", "usedCount", "consumed"]));
    let limit = finite_number(nullish(value, &["limit", "quota", "total", "max", "available"]));
    if let (Some(u), Some(l)) = (used, limit)
        && l > 0.0
    {
        return Some(clamp_percent(u / l * 100.0));
    }
    let remaining = finite_number(nullish(value, &["remaining", "left", "available"]));
    if let (Some(r), Some(l)) = (remaining, limit)
        && l > 0.0
    {
        return Some(clamp_percent((l - r) / l * 100.0));
    }
    None
}

fn reset_at(value: &Value) -> Option<String> {
    value.as_object()?.iter().filter(|(k, _)| k.to_lowercase().contains("reset")).find_map(|(_, v)| to_iso(Some(v)))
}

/// One parsed quota window.
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaWindow {
    pub used_percent: f64,
    pub resets_at: Option<String>,
}

fn find_quota_window(value: &Value, key_matches: &dyn Fn(&str, &Value) -> bool) -> Option<QuotaWindow> {
    match value {
        Value::Array(items) => items.iter().find_map(|i| find_quota_window(i, key_matches)),
        Value::Object(map) => {
            for (key, candidate) in map {
                if !key_matches(key, candidate) {
                    continue;
                }
                if let Some(used_percent) = quota_percent(candidate) {
                    return Some(QuotaWindow { used_percent, resets_at: reset_at(candidate) });
                }
            }
            map.values().find_map(|c| find_quota_window(c, key_matches))
        }
        _ => None,
    }
}

fn find_plan_name(value: &Value) -> String {
    match value {
        Value::Array(items) => items.iter().map(find_plan_name).find(|s| !s.is_empty()).unwrap_or_default(),
        Value::Object(map) => {
            for key in ["plan_name", "planName", "plan", "tier", "subscription_tier", "subscriptionTier"] {
                let result = clean_plan_name(map.get(key));
                if !result.is_empty() {
                    return result;
                }
            }
            map.values().map(find_plan_name).find(|s| !s.is_empty()).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// `parseDevinUsage(body, organization)`.
#[derive(Debug, Clone, PartialEq)]
pub struct DevinUsage {
    pub daily: Option<QuotaWindow>,
    pub weekly: Option<QuotaWindow>,
    pub plan_name: String,
    pub organization: String,
    pub overage_balance: Option<f64>,
}

pub fn parse_devin_usage(body: &Value, organization: &str) -> Result<DevinUsage, ProbeError> {
    let Some(map) = body.as_object() else { return Err(ProbeError::parse("unexpected Devin usage response")) };
    let balance_value = finite_number(map.get("overage_balance"));
    let balance_cents = finite_number(map.get("overage_balance_cents"));
    let overage_balance = match (balance_value, balance_cents) {
        (Some(v), _) if v >= 0.0 => Some(v),
        (_, Some(c)) if c >= 0.0 => Some(c / 100.0),
        _ => None,
    };
    let current = |kind: &str| {
        current_percent(map.get(&format!("{kind}_percentage")))
            .map(|used_percent| QuotaWindow { used_percent, resets_at: to_iso(map.get(&format!("{kind}_reset_at"))) })
    };
    let has_quota = map.get("has_quota_allocation") != Some(&Value::Bool(false));
    static EXCLUDE: OnceLock<Regex> = OnceLock::new();
    static CAPACITY: OnceLock<Regex> = OnceLock::new();
    static USAGE: OnceLock<Regex> = OnceLock::new();
    static DAILY: OnceLock<Regex> = OnceLock::new();
    static WEEKLY: OnceLock<Regex> = OnceLock::new();
    let quota_key = |kind: &'static Regex| {
        move |key: &str, candidate: &Value| {
            if re(r"(?i)(?:hide|reset|time|date)", &EXCLUDE).is_match(key) || !kind.is_match(key) {
                return false;
            }
            candidate.is_object()
                || candidate.is_array()
                || !re(r"(?i)(?:limit|total|max|capacity|allocation)", &CAPACITY).is_match(key)
                || re(r"(?i)(?:used|usage|consumed|remaining|percent)", &USAGE).is_match(key)
        }
    };
    let daily_re = re(r"(?i)daily|day", &DAILY);
    let weekly_re = re(r"(?i)weekly|week", &WEEKLY);
    let daily = if !has_quota || map.get("hide_daily_quota") == Some(&Value::Bool(true)) {
        None
    } else {
        current("daily").or_else(|| find_quota_window(body, &quota_key(daily_re)))
    };
    let weekly = if !has_quota || map.get("hide_weekly_quota") == Some(&Value::Bool(true)) {
        None
    } else {
        current("weekly").or_else(|| find_quota_window(body, &quota_key(weekly_re)))
    };
    if daily.is_none() && weekly.is_none() && has_quota && overage_balance.is_none() {
        return Err(ProbeError::parse("missing Devin quota windows"));
    }
    let display_org = {
        let n = normalize_devin_organization(organization);
        let n = n.strip_prefix("organizations/").map(str::to_string).unwrap_or(n);
        n.strip_prefix("org/").map(str::to_string).unwrap_or(n)
    };
    Ok(DevinUsage { daily, weekly, plan_name: find_plan_name(body), organization: display_org, overage_balance })
}

fn quota_window(kind: &str, label: &str, value: &Option<QuotaWindow>, window_minutes: u64) -> Option<Value> {
    let v = value.as_ref()?;
    Some(json!({ "kind": kind, "label": label, "usedPercent": v.used_percent, "resetsAt": v.resets_at,
        "windowMinutes": window_minutes, "showMeter": true }))
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn fetch_json(
    ctx: &ProbeContext,
    url: &str,
    headers: &[(String, String)],
    timeout_ms: u64,
) -> Result<(Response, Value), ProbeError> {
    let mut request = Request::get(url).timeout_ms(timeout_ms.max(1));
    request.headers = headers.to_vec();
    let response = ctx.http.send(request)?;
    let body = response.json().unwrap_or(Value::Null);
    Ok((response, body))
}

fn fetch_devin_plan_name(ctx: &ProbeContext, headers: &[(String, String)], organization: &str) -> String {
    let started = Instant::now();
    for url in devin_subscription_urls(organization) {
        let remaining = DEVIN_FETCH_TIMEOUT_MS.saturating_sub(started.elapsed().as_millis() as u64);
        if remaining == 0 {
            break;
        }
        if let Ok((response, body)) = fetch_json(ctx, &url, headers, remaining)
            && response.ok()
        {
            let plan = parse_devin_subscription_plan(&body);
            if !plan.is_empty() {
                return plan;
            }
        }
    }
    String::new()
}

fn fetch_devin_account_email(
    ctx: &ProbeContext,
    headers: &[(String, String)],
    internal_id: &str,
    account_key: &str,
    now: &dyn Fn() -> i64,
) -> String {
    if internal_id.is_empty() {
        return String::new();
    }
    let cache_key = format!("devin-email:{account_key}");
    if let Some(cached) = ctx.runtime_state.get(&cache_key)
        && cached["expiresAt"].as_i64().is_some_and(|e| e > now())
    {
        return cached["email"].as_str().unwrap_or("").to_string();
    }
    let mut email = String::new();
    if let Ok((response, body)) =
        fetch_json(ctx, &format!("{DEVIN_ORIGIN}/api/users/current-membership"), headers, DEVIN_MEMBERSHIP_TIMEOUT_MS)
        && response.ok()
        && body["org"]["org_id"].as_str() == Some(internal_id)
        && let Some(e) = body["user"]["email"].as_str()
    {
        email = e.trim().to_string();
    }
    if !ctx.cancel.is_cancelled() {
        let ttl = if email.is_empty() { DEVIN_EMAIL_RETRY_MS } else { DEVIN_EMAIL_TTL_MS };
        ctx.runtime_state.set(cache_key, json!({ "email": email, "expiresAt": now() + ttl }));
    }
    email
}

/// `fetchDevinLimits(options, deps)`; `now` is read again for the email
/// cache (upstream `deps.now`).
pub fn fetch_devin_limits(options: &ProbeOptions, ctx: &ProbeContext, now: fn() -> i64) -> Result<Value, ProbeError> {
    fetch_devin_limits_with(options, ctx, &now)
}

fn fetch_devin_limits_with(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: &dyn Fn() -> i64,
) -> Result<Value, ProbeError> {
    let updated_at = iso_ms(now() as f64).unwrap_or_default();
    let token = devin_bearer_token(&ctx.env, &options.text("devinBearerToken"));
    let organization = devin_organization(&ctx.env, &options.text("devinOrganization"));
    if token.is_empty() || organization.is_empty() {
        return Ok(status_row("devin", "web", "notConfigured", &updated_at));
    }
    let internal_id = internal_organization_id(&organization);
    let account_key = hash_key(&["devin", &token, &organization]);
    let mut headers: Vec<(String, String)> = vec![
        ("Accept".into(), "application/json".into()),
        ("Accept-Language".into(), "en-US,en;q=0.9".into()),
        ("Authorization".into(), format!("Bearer {token}")),
        ("User-Agent".into(), BROWSER_USER_AGENT.into()),
    ];
    if !internal_id.is_empty() {
        headers.push(("x-cog-org-id".into(), internal_id.clone()));
    }
    let read = || -> Result<Value, ProbeError> {
        let mut last_error: Option<ProbeError> = None;
        for url in devin_quota_urls(&organization) {
            let (response, body) = fetch_json(ctx, &url, &headers, DEVIN_FETCH_TIMEOUT_MS)?;
            if response.ok() {
                let usage = parse_devin_usage(&body, &organization)?;
                let plan_name = if usage.plan_name.is_empty() {
                    fetch_devin_plan_name(ctx, &headers, &organization)
                } else {
                    usage.plan_name.clone()
                };
                ctx.cancel.check()?;
                let account_email = fetch_devin_account_email(ctx, &headers, &internal_id, &account_key, now);
                ctx.cancel.check()?;
                let mut windows: Vec<Value> = [
                    quota_window("daily", "Daily", &usage.daily, 24 * 60),
                    quota_window("weekly", "Weekly", &usage.weekly, 7 * 24 * 60),
                ]
                .into_iter()
                .flatten()
                .collect();
                let mut row = Map::new();
                if let Some(balance) = usage.overage_balance {
                    windows.push(json!({ "kind": "billing", "metric": "credits", "label": "Extra usage balance",
                        "remaining": balance, "currency": "USD", "showMeter": false }));
                    row.insert("balance".into(), json!({ "amount": balance, "currency": "USD" }));
                }
                for (k, v) in [
                    ("provider", json!("devin")),
                    ("accountKey", json!(account_key)),
                    ("accountLabel", json!(plan_name)),
                    ("planLabel", json!(plan_name)),
                    ("accountName", json!(usage.organization)),
                    ("accountEmail", json!(account_email)),
                    ("source", json!("web")),
                    ("status", json!("ok")),
                    ("updatedAt", json!(updated_at)),
                    ("windows", Value::Array(windows)),
                ] {
                    row.insert(k.into(), v);
                }
                return Ok(Value::Object(row));
            }
            if response.status == 401 || response.status == 403 {
                let missing_org = body["detail"].as_str() == Some("No organizations found for auth1 user");
                let error = if missing_org {
                    ProbeError::not_configured("Devin returned no organization")
                } else {
                    ProbeError::unauthorized("Devin rejected the token")
                };
                return Err(error.with_http_status(response.status));
            }
            last_error = Some(
                ProbeError::new(status_for_http(response.status), format!("Devin returned {}", response.status))
                    .with_http_status(response.status),
            );
        }
        Err(last_error.unwrap_or_else(|| ProbeError::unavailable("no Devin quota endpoint succeeded")))
    };
    match read() {
        Ok(row) => Ok(row),
        Err(error) => {
            let error = abort_or(error, ctx)?;
            Ok(status_row("devin", "web", error.provider_status().as_str(), &updated_at))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use std::cell::Cell;
    use tm_core::limits::normalize_limit_provider;

    #[test]
    fn normalizes_tokens_and_organizations() {
        assert_eq!(devin_bearer_token(&Env::new(), "Authorization: Bearer secret-token"), "secret-token");
        let env: Env = [("DEVIN_BEARER_TOKEN".to_string(), " Bearer env-token ".to_string())].into_iter().collect();
        assert_eq!(devin_bearer_token(&env, ""), "env-token");
        assert_eq!(normalize_devin_organization("example-org"), "org/example-org");
        assert_eq!(normalize_devin_organization("org/example-org"), "org/example-org");
        assert_eq!(normalize_devin_organization("org_GQ6LhcfkW1TSinM6"), "organizations/org_GQ6LhcfkW1TSinM6");
        assert_eq!(
            normalize_devin_organization("https://app.devin.ai/org/example-org/settings/usage"),
            "org/example-org"
        );
        let env: Env = [("DEVIN_ORG".to_string(), "example-org".to_string())].into_iter().collect();
        assert_eq!(devin_organization(&env, ""), "org/example-org");
        assert_eq!(
            devin_quota_urls("org_GQ6LhcfkW1TSinM6")[..2],
            [
                "https://app.devin.ai/api/org_GQ6LhcfkW1TSinM6/billing/quota/usage".to_string(),
                "https://app.devin.ai/api/organizations/org_GQ6LhcfkW1TSinM6/billing/quota/usage".to_string()
            ]
        );
        assert_eq!(devin_subscription_urls("org_x1")[0], "https://app.devin.ai/api/billing/subscription");
    }

    #[test]
    fn parses_usage_shapes() {
        let usage = parse_devin_usage(
            &json!({ "plan_name": "pro", "daily_percentage": 0.12, "weekly_percentage": 42,
                "daily_reset_at": "2026-09-24T08:00:00+08:00", "weekly_reset_at": 1790467200, "overage_balance": 10 }),
            "organizations/org_GQ6LhcfkW1TSinM6",
        )
        .unwrap();
        assert_eq!(usage.daily.as_ref().unwrap().used_percent, 12.0);
        assert_eq!(usage.weekly.as_ref().unwrap().used_percent, 42.0);
        assert_eq!(usage.daily.unwrap().resets_at.as_deref(), Some("2026-09-24T00:00:00.000Z"));
        assert_eq!(usage.weekly.unwrap().resets_at.as_deref(), Some("2026-09-27T00:00:00.000Z"));
        assert_eq!((usage.plan_name.as_str(), usage.organization.as_str()), ("Pro", "org_GQ6LhcfkW1TSinM6"));
        assert_eq!(usage.overage_balance, Some(10.0));

        let hidden = parse_devin_usage(
            &json!({ "hide_daily_quota": true, "quota_usage": {
                "daily_quota": { "used": 3, "limit": 10 },
                "weekly_quota": { "remaining_percent": 0.25, "next_reset_at": 1790467200000u64 } },
                "overage_balance_cents": 7087 }),
            "",
        )
        .unwrap();
        assert_eq!(hidden.daily, None);
        assert_eq!(hidden.weekly.as_ref().unwrap().used_percent, 75.0);
        assert_eq!(hidden.weekly.unwrap().resets_at.as_deref(), Some("2026-09-27T00:00:00.000Z"));
        assert_eq!(hidden.overage_balance, Some(70.87));

        let current = parse_devin_usage(&json!({ "daily_percentage": 1, "weekly_percentage": 0.5 }), "").unwrap();
        assert_eq!((current.daily.unwrap().used_percent, current.weekly.unwrap().used_percent), (1.0, 50.0));
        assert_eq!(
            parse_devin_usage(&json!({ "daily_percentage": 0.99 }), "").unwrap().daily.unwrap().used_percent,
            99.0
        );
        assert_eq!(
            parse_devin_usage(&json!({ "daily_percentage": 1.5 }), "").unwrap().daily.unwrap().used_percent,
            1.5
        );
        let fallback = parse_devin_usage(
            &json!({ "quota_usage": { "daily_quota": { "used_percent": 1 }, "weekly_quota": { "remaining_percent": 1 } } }),
            "",
        )
        .unwrap();
        assert_eq!((fallback.daily.unwrap().used_percent, fallback.weekly.unwrap().used_percent), (100.0, 0.0));

        let unallocated = parse_devin_usage(
            &json!({ "has_quota_allocation": false, "daily_percentage": 0, "weekly_percentage": 0,
                "quota_usage": { "daily_quota": { "used_percent": 25 } }, "overage_balance": 0 }),
            "",
        )
        .unwrap();
        assert_eq!((unallocated.daily, unallocated.weekly, unallocated.overage_balance), (None, None, Some(0.0)));
        let hidden_weekly = parse_devin_usage(
            &json!({ "daily_percentage": 3, "weekly_percentage": 7, "hide_weekly_quota": true, "overage_balance": 10 }),
            "",
        )
        .unwrap();
        assert_eq!((hidden_weekly.daily.unwrap().used_percent, hidden_weekly.weekly), (3.0, None));
        let balance_only = parse_devin_usage(&json!({ "overage_balance": 10 }), "").unwrap();
        assert_eq!((balance_only.daily, balance_only.weekly, balance_only.overage_balance), (None, None, Some(10.0)));

        let reset_meta = parse_devin_usage(
            &json!({ "daily_reset_at": 1790467200, "weekly_reset_at": 1790467200,
                "quota_usage": { "daily_quota": { "used_percent": 25 }, "weekly_quota": { "used_percent": 40 } } }),
            "",
        )
        .unwrap();
        assert_eq!((reset_meta.daily.unwrap().used_percent, reset_meta.weekly.unwrap().used_percent), (25.0, 40.0));
        assert!(parse_devin_usage(&json!({ "daily_reset_at": 1790467200 }), "").is_err());
        assert!(parse_devin_usage(&json!({ "daily_limit": 100, "weekly_total": 200 }), "").is_err());
        let with_usage = parse_devin_usage(
            &json!({ "daily_limit": 100, "weekly_max": 200,
                "quota_usage": { "daily_quota": { "used_percent": 25 }, "weekly_quota": { "used_percent": 40 } } }),
            "",
        )
        .unwrap();
        assert_eq!((with_usage.daily.unwrap().used_percent, with_usage.weekly.unwrap().used_percent), (25.0, 40.0));
        assert_eq!(
            parse_devin_usage(&json!({ "daily_limit": { "used": 25, "limit": 100 } }), "")
                .unwrap()
                .daily
                .unwrap()
                .used_percent,
            25.0
        );
        assert!(parse_devin_usage(&json!({}), "").is_err());
    }

    #[test]
    fn subscription_plan_slugs() {
        assert_eq!(parse_devin_subscription_plan(&json!({ "slug": "teams-v2", "status": "active" })), "Teams");
        assert_eq!(parse_devin_subscription_plan(&json!({ "slug": "pro" })), "Pro");
        assert_eq!(parse_devin_subscription_plan(&json!({ "plan_name": "enterprise" })), "Enterprise");
        assert_eq!(parse_devin_subscription_plan(&json!({ "plan": { "slug": "custom_plan" } })), "Custom Plan");
        assert_eq!(parse_devin_subscription_plan(&json!({ "status": "active" })), "");
    }

    fn opts(token: &str, org: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("devinBearerToken".into(), json!(token));
        o.settings.insert("devinOrganization".into(), json!(org));
        o
    }

    #[test]
    fn fetch_sends_scoped_auth_and_maps_surfaces() {
        let t = FixtureTransport::new();
        t.respond_json(
            "https://app.devin.ai/api/org_GQ6LhcfkW1TSinM6/billing/quota/usage",
            200,
            &json!({ "plan_name": "pro", "daily_percentage": 0, "weekly_percentage": 25,
                "daily_reset_at": "2026-09-24T00:00:00Z", "weekly_reset_at": "2026-09-27T00:00:00Z", "overage_balance": 10 }),
        );
        t.respond_json(
            "https://app.devin.ai/api/users/current-membership",
            200,
            &json!({ "org": { "org_id": "org_GQ6LhcfkW1TSinM6" }, "user": { "email": "member@example.com" } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let row = fetch_devin_limits_with(&opts("Bearer secret-token", "org_GQ6LhcfkW1TSinM6"), &ctx, &|| 0).unwrap();
        let requests = t.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].url, "https://app.devin.ai/api/org_GQ6LhcfkW1TSinM6/billing/quota/usage");
        assert!(requests[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer secret-token"));
        assert!(requests[0].headers.iter().any(|(k, v)| k == "x-cog-org-id" && v == "org_GQ6LhcfkW1TSinM6"));
        assert_eq!(requests[1].url, "https://app.devin.ai/api/users/current-membership");
        assert_eq!(requests[1].headers, requests[0].headers);
        let p = normalize_limit_provider(&row).unwrap();
        assert_eq!((p.status.as_str(), p.account_label.as_str()), ("ok", "Pro"));
        assert_eq!((p.account_email.as_str(), p.account_name.as_str()), ("member@example.com", "org_GQ6LhcfkW1TSinM6"));
        assert_eq!((p.windows[0].kind.as_str(), p.windows[1].kind.as_str()), ("daily", "weekly"));
        assert!(p.windows[2].is_credits());
        assert_eq!(p.windows[2].remaining, Some(10.0));
        assert_eq!(p.balance.unwrap().amount, Some(10.0));
    }

    #[test]
    fn membership_cache_by_token_and_organization() {
        let clock = Cell::new(0i64);
        let t = FixtureTransport::new();
        t.respond_json(
            "https://app.devin.ai/api/org_example/billing/quota/usage",
            200,
            &json!({ "plan_name": "pro", "weekly_percentage": 25 }),
        );
        t.respond_json(
            "https://app.devin.ai/api/org_other/billing/quota/usage",
            200,
            &json!({ "plan_name": "pro", "weekly_percentage": 25 }),
        );
        let member = |org: &str| json!({ "org": { "org_id": org }, "user": { "email": "member@example.com" } });
        let url = "https://app.devin.ai/api/users/current-membership";
        // Answers in request order: ok, ok(second token), ok(other org)...
        t.respond_json(url, 200, &member("org_example"));
        t.respond_json(url, 200, &member("org_example"));
        t.respond_json(url, 200, &member("org_other"));
        t.respond(url, Ok(Response::new(503, vec![], Vec::new())));
        t.respond_json(url, 200, &member("org_example"));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let now = || clock.get();
        let refresh = |token: &str, org: &str| fetch_devin_limits_with(&opts(token, org), &ctx, &now).unwrap();
        let members = || t.requests.lock().unwrap().iter().filter(|r| r.url == url).count();
        assert_eq!(refresh("first-token", "org_example")["accountEmail"], "member@example.com");
        clock.set(59 * 60_000);
        assert_eq!(refresh("first-token", "org_example")["accountEmail"], "member@example.com");
        assert_eq!(members(), 1);
        refresh("second-token", "org_example");
        refresh("first-token", "org_other");
        assert_eq!(members(), 3);
        clock.set(60 * 60_000);
        assert_eq!(refresh("first-token", "org_example")["accountEmail"], "");
        assert_eq!(refresh("first-token", "org_example")["accountName"], "org_example");
        assert_eq!(members(), 4);
        clock.set(65 * 60_000);
        assert_eq!(refresh("first-token", "org_example")["accountEmail"], "member@example.com");
        assert_eq!(members(), 5);
    }

    #[test]
    fn status_mapping_and_not_configured() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(fetch_devin_limits_with(&opts("t", ""), &ctx, &|| 0).unwrap()["status"], "notConfigured");
        let t = FixtureTransport::new();
        t.respond_json(
            "https://app.devin.ai/api/org/acme/billing/quota/usage",
            401,
            &json!({ "detail": "No organizations found for auth1 user" }),
        );
        let ctx = ProbeContext::for_test(Env::new(), t);
        assert_eq!(fetch_devin_limits_with(&opts("t", "acme"), &ctx, &|| 0).unwrap()["status"], "notConfigured");
        let t = FixtureTransport::new();
        t.respond_json("https://app.devin.ai/api/org/acme/billing/quota/usage", 403, &json!({}));
        let ctx = ProbeContext::for_test(Env::new(), t);
        assert_eq!(fetch_devin_limits_with(&opts("t", "acme"), &ctx, &|| 0).unwrap()["status"], "unauthorized");
        assert!(declaration().validate().is_ok());
    }
}
