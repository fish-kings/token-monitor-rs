//! Qoder limits (upstream `src/shared/providers/qoder/{account,limits}.js`).
//!
//! Ported: the web-session lane (settings `qoderCookie`, then
//! `QODER_COOKIE` / `TOKEN_MONITOR_QODER_COOKIE`), the global/China site
//! switch, the personal credits read, the organization-shared member cap
//! (with upstream's 401/403/404 handling and runtime label invalidation),
//! the user-plan label and renewal date, the server-id account identity
//! (cookie hash kept as an alias) and `isQoderServerAccountKey`.
//!
//! Not here: `corePolicy.js` (Hub aggregation rules) belongs to the sync
//! milestone's aggregation code, not to the probe.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms};

use super::group_b_util::{abort_or, clamp_percent, clean_secret_str, iso_ms, number_or_null, status_row, to_iso};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request, Response};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const QODER_FETCH_TIMEOUT_MS: u64 = 12_000;

/// The Qoder provider.
#[derive(Default)]
pub struct QoderLimits;

impl QoderLimits {
    pub fn new() -> Self {
        QoderLimits
    }
}

fn resolve_env_cookie(env: &Env) -> String {
    qoder_cookie_from(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "qoder",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["qoder"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("qoderCookie").resolve(resolve_env_cookie),
            AccountField { config_default: "global", ..AccountField::setting("qoderSite") },
        ];
        decl.form_fields = vec![
            FormField { key: "qoderSite", required: false, secret: false },
            FormField { key: "qoderCookie", required: true, secret: true },
        ];
        decl.status_credential = Some("qoderCookie");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for QoderLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_qoder_limits(options, ctx, now_ms())?])
    }

    fn proves_server_account(&self, key: &str, values: &Values, aliases: &[String]) -> bool {
        let cookie = qoder_cookie_from(&Env::new(), values.get("qoderCookie").map(String::as_str).unwrap_or(""));
        let cookie_key = hash_key(&["qoder", &cookie]);
        !key.is_empty() && key != cookie_key && aliases.contains(&cookie_key)
    }
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn qoder_cookie_from(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret_str(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    for name in ["QODER_COOKIE", "TOKEN_MONITOR_QODER_COOKIE"] {
        let raw = clean_secret_str(env.get(name).map(String::as_str).unwrap_or(""));
        if !raw.is_empty() {
            return raw;
        }
    }
    String::new()
}

/// `qoderCookie(env, options)`.
pub fn qoder_cookie(env: &Env, options: &ProbeOptions) -> String {
    qoder_cookie_from(env, &options.text("qoderCookie"))
}

/// `qoderSite(options, env)`: `cn` or `global`.
pub fn qoder_site(options: &ProbeOptions, env: &Env) -> &'static str {
    let mut value = options.text("qoderSite");
    for name in ["QODER_SITE", "TOKEN_MONITOR_QODER_SITE"] {
        if value.is_empty() {
            value = env.get(name).cloned().unwrap_or_default();
        }
    }
    let value = value.trim().to_lowercase();
    if value == "cn" || value == "china" || value.contains("qoder.com.cn") { "cn" } else { "global" }
}

pub fn qoder_origin(site: &str) -> &'static str {
    if site == "cn" { "https://qoder.com.cn" } else { "https://qoder.com" }
}

pub fn qoder_usage_url(site: &str) -> String {
    format!("{}/api/v2/me/usages/big_model_credits", qoder_origin(site))
}

pub fn qoder_user_plan_url(site: &str) -> String {
    format!("{}/api/v1/me/userplan", qoder_origin(site))
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

/// `read(obj, camel, snake)`: `obj?.[camel] ?? obj?.[snake]`.
fn read<'a>(obj: &'a Value, camel: &str, snake: &str) -> Option<&'a Value> {
    obj.get(camel).filter(|v| !v.is_null()).or_else(|| obj.get(snake).filter(|v| !v.is_null()))
}

/// The `data` wrapper when it is an object, else the body.
fn payload(body: &Value) -> &Value {
    match body.get("data") {
        Some(d) if d.is_object() => d,
        _ => body,
    }
}

/// `readSharedField`: an explicit null is meaningful; conflicting aliases
/// fail the reading. `Ok(None)` = absent (`undefined`).
fn read_shared_field<'a>(payload: &'a Value, camel: &str, snake: &str) -> Result<Option<&'a Value>, ProbeError> {
    let value = payload.get(camel);
    let alias = payload.get(snake);
    match (value, alias) {
        (None, alias) => Ok(alias),
        (Some(v), Some(a)) if v != a => Err(ProbeError::parse(format!("conflicting {camel} and {snake}"))),
        (Some(v), _) => Ok(Some(v)),
    }
}

fn user_id_of(body: &Value) -> String {
    match read(payload(body), "userId", "user_id") {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn cookie_user_id(cookie: &str) -> String {
    for part in cookie.split(';') {
        let Some(index) = part.find('=') else { continue };
        if part[..index].trim() != "qoderuid" {
            continue;
        }
        let raw = part[index + 1..].trim();
        return super::group_b_util::decode_uri_component(raw).unwrap_or_else(|| raw.to_string());
    }
    String::new()
}

/// `qoderAccountIdentity`: `(accountKey, portable, aliases)`.
fn account_identity(body: &Value, shared: Option<&Value>, cookie: &str, site: &str) -> (String, bool, Vec<String>) {
    let cookie_key = hash_key(&["qoder", cookie]);
    let mut user_id = user_id_of(body);
    if user_id.is_empty() {
        user_id = shared.map(user_id_of).unwrap_or_default();
    }
    if user_id.is_empty() {
        user_id = cookie_user_id(cookie);
    }
    if user_id.is_empty() {
        return (cookie_key, false, Vec::new());
    }
    let key = hash_key(&["qoder", site, &format!("user:{user_id}")]);
    let aliases = if key == cookie_key { Vec::new() } else { vec![cookie_key] };
    (key, true, aliases)
}

fn plan_text(value: Option<&Value>) -> String {
    let raw = match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    };
    if raw.is_empty() {
        return String::new();
    }
    let mut normalized = raw.clone();
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("organization_plan_tier_") {
        normalized = format!("PLAN_TIER_{}", &normalized["ORGANIZATION_PLAN_TIER_".len()..]);
    }
    if normalized.to_ascii_lowercase().starts_with("plan_tier_") {
        normalized = normalized["PLAN_TIER_".len()..].to_string();
    }
    let collapse = |s: &str| {
        let spaced: String = s.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
        spaced.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let normalized = collapse(&normalized).to_lowercase();
    let known = match normalized.as_str() {
        "free" | "community" | "communityedition" | "community edition" => Some("Community Edition"),
        "protrial" | "pro trial" => Some("Pro Trial"),
        "pro" => Some("Pro"),
        "proplus" | "pro plus" | "pro+" => Some("Pro+"),
        "ultra" => Some("Ultra"),
        "team" | "teams" => Some("Teams"),
        "enterprise" => Some("Enterprise"),
        _ => None,
    };
    if let Some(k) = known {
        return k.to_string();
    }
    let spaced = collapse(&raw);
    let re = regex::Regex::new(r"(?i)\bpro\s+plus\b").expect("regex");
    let replaced = re.replacen(&spaced, 1, "Pro+").into_owned();
    let mut out = String::new();
    let mut prev_word = false;
    for c in replaced.chars() {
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

fn first_plan_label(source: Option<&Value>) -> String {
    let Some(source) = source.filter(|s| s.is_object()) else { return String::new() };
    for field in [
        "plan_tier",
        "planTier",
        "plan",
        "tier",
        "name",
        "product_name",
        "productName",
        "subscription_type",
        "subscriptionType",
    ] {
        let label = plan_text(source.get(field));
        if !label.is_empty() {
            return label;
        }
    }
    String::new()
}

/// `parseQoderPlanLabel(body)`.
pub fn parse_qoder_plan_label(body: &Value) -> String {
    let direct = first_plan_label(Some(body));
    if !direct.is_empty() {
        return direct;
    }
    let data = body.get("data");
    let label = first_plan_label(data);
    if !label.is_empty() {
        return label;
    }
    fn truthy(v: Option<&Value>) -> Option<&Value> {
        v.filter(|v| tm_core::limits::model::truthy(v))
    }
    let data = data.unwrap_or(&Value::Null);
    let subscription = truthy(data.get("subscription")).or_else(|| truthy(body.get("subscription")));
    let label = first_plan_label(subscription);
    if !label.is_empty() {
        return label;
    }
    let current = ["current", "currentPlan", "current_plan"]
        .iter()
        .find_map(|k| truthy(data.get(*k)))
        .or_else(|| ["current", "currentPlan", "current_plan"].iter().find_map(|k| truthy(body.get(*k))));
    first_plan_label(current)
}

fn parse_plan_reset_at(body: &Value) -> Option<String> {
    to_iso(read(payload(body), "nextRefreshDate", "next_refresh_date"))
}

#[derive(Debug, Clone)]
struct Summary {
    used: f64,
    total: f64,
    remaining: f64,
    usage_percentage: f64,
}

fn quota_summary(container: Option<&Value>) -> Option<&Value> {
    let c = container?;
    read(c, "quotaSummary", "quota_summary").filter(|v| tm_core::limits::model::truthy(v))
}

fn parse_summary(summary: Option<&Value>) -> Option<Summary> {
    let summary = summary.filter(|s| s.is_object())?;
    let used = number_or_null(read(summary, "usedValue", "used_value"))?;
    let total = number_or_null(read(summary, "limitValue", "limit_value"))?;
    if used < 0.0 || total < 0.0 {
        return None;
    }
    let explicit_remaining = number_or_null(read(summary, "remainingValue", "remaining_value"));
    let remaining = explicit_remaining.map(|r| r.max(0.0)).unwrap_or((total - used).max(0.0));
    let explicit_percentage = number_or_null(read(summary, "usagePercentage", "usage_percentage"));
    let usage_percentage = match explicit_percentage {
        None if total > 0.0 => Some(used / total * 100.0),
        other => other,
    };
    Some(Summary {
        used,
        total,
        remaining,
        usage_percentage: clamp_percent(usage_percentage.unwrap_or(if total == 0.0 { 100.0 } else { 0.0 })),
    })
}

fn reset_at_of(payload: Option<&Value>) -> Option<String> {
    let raw = read(payload?, "nextResetAt", "next_reset_at");
    if raw.and_then(Value::as_f64).is_some_and(|n| n <= 0.0) {
        return None;
    }
    to_iso(raw)
}

fn credit_window(label: &str, summary: &Summary, resets_at: Option<String>) -> Value {
    let usage = if summary.total > 0.0 { summary.used / summary.total * 100.0 } else { summary.usage_percentage };
    json!({
        "kind": "billing", "label": label, "used": summary.used, "limit": summary.total,
        "remaining": summary.remaining, "usedPercent": usage,
        "remainingPercent": clamp_percent(100.0 - usage), "resetsAt": resets_at, "showMeter": true
    })
}

/// `parseQoderUsage(body, sharedBody, options)`; `shared` is `None` for
/// `undefined`.
pub fn parse_qoder_usage(
    body: &Value,
    shared: Option<&Value>,
    plan_resets_at: Option<String>,
    allow_inline_shared: bool,
) -> Result<Vec<Value>, ProbeError> {
    let payload_v = payload(body);
    let shared_payload = shared.map(payload);
    let personal = parse_summary(quota_summary(read(payload_v, "totalQuota", "total_quota")))
        .ok_or_else(|| ProbeError::parse("missing totalQuota.quotaSummary"))?;
    let organization_id = match shared_payload {
        Some(p) => read_shared_field(p, "organizationId", "organization_id")?,
        None => None,
    };
    let shared_quota: Option<&Value> = if shared.is_none() && allow_inline_shared {
        read(payload_v, "sharedQuota", "shared_quota")
    } else {
        match shared_payload {
            Some(p) => read_shared_field(p, "sharedQuota", "shared_quota")?,
            None => None,
        }
    };
    let shared_summary = parse_summary(quota_summary(shared_quota));
    let no_organization = organization_id == Some(&json!("")) && shared_quota == Some(&Value::Null);
    if shared.is_some() && shared_summary.is_none() && !no_organization {
        return Err(ProbeError::parse("missing sharedQuota.quotaSummary"));
    }
    let mut windows = Vec::new();
    if personal.total > 0.0 {
        windows.push(credit_window("Credits", &personal, reset_at_of(Some(payload_v))));
    }
    if let Some(s) = shared_summary.filter(|s| s.total > 0.0) {
        windows.push(credit_window("Team credits", &s, reset_at_of(shared_payload).or(plan_resets_at)));
    }
    Ok(windows)
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn get(ctx: &ProbeContext, url: &str, headers: &[(String, String)]) -> Result<(Response, Value), ProbeError> {
    let mut request = Request::get(url).timeout_ms(QODER_FETCH_TIMEOUT_MS);
    request.headers = headers.to_vec();
    let response = ctx.http.send(request)?;
    let body = if response.ok() { response.json()? } else { Value::Null };
    Ok((response, body))
}

/// `fetchQoderLimits(options, deps)`.
pub fn fetch_qoder_limits(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
    let updated_at = iso_ms(now as f64).unwrap_or_default();
    let cookie = qoder_cookie(&ctx.env, options);
    let site = qoder_site(options, &ctx.env);
    let region = if site == "cn" { "cn" } else { "global" };
    let failed = |status: &str| {
        let mut row = status_row("qoder", "web", status, &updated_at);
        row["region"] = json!(region);
        row
    };
    if cookie.is_empty() {
        return Ok(failed("notConfigured"));
    }
    let origin = qoder_origin(site);
    let headers: Vec<(String, String)> = [
        ("Cookie", cookie.as_str()),
        ("Accept", "application/json, text/plain, */*"),
        ("Accept-Language", "en-US,en;q=0.9"),
        ("User-Agent", BROWSER_USER_AGENT),
        ("Origin", origin),
        ("Referer", &format!("{origin}/account/usage")),
        ("X-Requested-With", "XMLHttpRequest"),
        ("Bx-V", "2.5.35"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    let read_all = || -> Result<Value, ProbeError> {
        let (response, body) = get(ctx, &qoder_usage_url(site), &headers)?;
        if !response.ok() {
            let status = match response.status {
                401 | 403 => tm_core::limits::LimitStatus::Unauthorized,
                429 => tm_core::limits::LimitStatus::SourceRateLimited,
                _ => tm_core::limits::LimitStatus::Unavailable,
            };
            return Err(ProbeError::new(status, format!("Qoder usage returned {}", response.status)));
        }
        let (shared_response, shared_body) =
            get(ctx, &format!("{origin}/api/v1/me/organization-shared-usages/big_model_credits"), &headers)?;
        let shared_status = shared_response.status;
        if !shared_response.ok() && shared_status != 403 && shared_status != 404 {
            let has_personal = parse_summary(quota_summary(read(payload(&body), "totalQuota", "total_quota")))
                .is_some_and(|s| s.total > 0.0);
            if !(shared_status == 401 && has_personal) {
                let status = if shared_status == 429 {
                    tm_core::limits::LimitStatus::SourceRateLimited
                } else {
                    tm_core::limits::LimitStatus::Unavailable
                };
                return Err(ProbeError::new(status, format!("Qoder shared usage returned {shared_status}")));
            }
        }
        let mut account_label = String::new();
        let mut plan_resets_at = None;
        if let Ok((plan_response, plan_body)) = get(ctx, &qoder_user_plan_url(site), &headers) {
            if plan_response.ok() {
                account_label = parse_qoder_plan_label(&plan_body);
                plan_resets_at = parse_plan_reset_at(&plan_body);
            }
        } else {
            ctx.cancel.check()?;
        }
        let shared = shared_response.ok().then_some(&shared_body);
        let windows = parse_qoder_usage(&body, shared, plan_resets_at, shared_response.ok())?;
        let (account_key, portable, aliases) = account_identity(&body, shared, &cookie, site);
        let mut row = json!({
            "provider": "qoder", "accountKey": account_key, "accountKeyAliases": aliases,
            "accountLabel": account_label, "source": "web", "status": "ok", "updatedAt": updated_at,
            "windows": windows, "region": region
        });
        if portable {
            row["accountKeyPortable"] = json!(true);
        }
        // Runtime metadata: retained team windows keep their old timestamp.
        if shared_status == 401 {
            row["invalidateCachedWindowLabels"] = json!([]);
        }
        Ok(row)
    };
    match read_all() {
        Ok(row) => Ok(row),
        Err(error) => {
            let error = abort_or(error, ctx)?;
            let status = if error.status == "timeout" {
                "unavailable".into()
            } else {
                error.provider_status().as_str().to_string()
            };
            Ok(failed(&status))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use tm_core::limits::normalize_limit_provider;

    fn opts(cookie: &str, site: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        if !cookie.is_empty() {
            o.settings.insert("qoderCookie".into(), json!(cookie));
        }
        if !site.is_empty() {
            o.settings.insert("qoderSite".into(), json!(site));
        }
        o
    }

    fn quota(used: f64, limit: f64, remaining: f64) -> Value {
        json!({ "quota_summary": { "used_value": used, "limit_value": limit, "remaining_value": remaining, "unit": "credits" } })
    }

    #[test]
    fn cookie_and_site_resolution() {
        let env: Env = [("QODER_COOKIE".to_string(), "env-cookie".to_string())].into_iter().collect();
        assert_eq!(qoder_cookie(&env, &opts("  \"settings-cookie\"  ", "")), "settings-cookie");
        let env2: Env = [("QODER_COOKIE".to_string(), "  \"env-cookie\"  ".to_string())].into_iter().collect();
        assert_eq!(qoder_cookie(&env2, &opts("", "")), "env-cookie");
        let env3: Env = [("TOKEN_MONITOR_QODER_COOKIE".to_string(), "tm-cookie".to_string())].into_iter().collect();
        assert_eq!(qoder_cookie(&env3, &opts("", "")), "tm-cookie");
        assert_eq!(qoder_cookie(&Env::new(), &opts("", "")), "");
        for (site, expected) in
            [("cn", "cn"), ("china", "cn"), ("https://qoder.com.cn/account/usage", "cn"), ("global", "global")]
        {
            assert_eq!(qoder_site(&opts("", site), &Env::new()), expected);
        }
        assert_eq!(qoder_usage_url("cn"), "https://qoder.com.cn/api/v2/me/usages/big_model_credits");
        assert_eq!(qoder_user_plan_url("cn"), "https://qoder.com.cn/api/v1/me/userplan");
    }

    #[test]
    fn plan_labels() {
        assert_eq!(parse_qoder_plan_label(&json!({ "data": { "plan_tier": "PLAN_TIER_PRO_PLUS" } })), "Pro+");
        assert_eq!(
            parse_qoder_plan_label(&json!({ "data": { "subscription": { "planTier": "PLAN_TIER_ULTRA" } } })),
            "Ultra"
        );
        assert_eq!(parse_qoder_plan_label(&json!({ "plan_tier": "PLAN_TIER_FREE" })), "Community Edition");
        assert_eq!(
            parse_qoder_plan_label(
                &json!({ "data": { "current_plan": { "plan_tier": "ORGANIZATION_PLAN_TIER_ENTERPRISE" } } })
            ),
            "Enterprise"
        );
    }

    #[test]
    fn usage_windows() {
        let windows = parse_qoder_usage(
            &json!({
                "totalQuota": { "quotaSummary": { "usedValue": 25, "limitValue": 100, "remainingValue": 75, "unit": "credits" } },
                "sharedQuota": { "quotaSummary": { "usedValue": 10, "limitValue": 50, "remainingValue": 40, "unit": "credits" } },
                "nextResetAt": "2026-08-01T00:00:00Z"
            }),
            None,
            Some("2026-09-01T00:00:00.000Z".into()),
            true,
        )
        .unwrap();
        assert_eq!(windows[0]["resetsAt"], "2026-08-01T00:00:00.000Z");
        assert_eq!(windows[0]["remainingPercent"], 75.0);
        assert_eq!(windows[1]["label"], "Team credits");
        assert_eq!(windows[1]["resetsAt"], "2026-09-01T00:00:00.000Z");
        assert_eq!(windows[1]["remainingPercent"], 80.0);
        let wrapped = parse_qoder_usage(
            &json!({ "data": { "total_quota": quota(42.0, 100.0, 58.0), "next_reset_at": 1780272000 } }),
            None,
            None,
            true,
        )
        .unwrap();
        assert_eq!(wrapped.len(), 1);
        assert_eq!(wrapped[0]["resetsAt"], "2026-06-01T00:00:00.000Z");
        let zero = parse_qoder_usage(
            &json!({ "totalQuota": { "quotaSummary": { "usedValue": 0, "limitValue": 0 } }, "sharedQuota": { "quotaSummary": { "usedValue": 0, "limitValue": 0 } } }),
            None,
            None,
            true,
        )
        .unwrap();
        assert!(zero.is_empty());
    }

    fn run(personal: Value, shared: Option<Value>, shared_status: u16, plan_reset: Option<u64>) -> Value {
        let t = FixtureTransport::new();
        t.respond_json("https://qoder.com.cn/api/v2/me/usages/big_model_credits", 200, &personal);
        t.respond_json(
            "https://qoder.com.cn/api/v1/me/organization-shared-usages/big_model_credits",
            shared_status,
            &shared.unwrap_or(json!({})),
        );
        let mut plan = json!({ "plan_tier": "PLAN_TIER_TEAM" });
        if let Some(r) = plan_reset {
            plan["next_refresh_date"] = json!(r);
        }
        t.respond_json("https://qoder.com.cn/api/v1/me/userplan", 200, &plan);
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let row = fetch_qoder_limits(&opts("session=test-cookie", "cn"), &ctx, 0).unwrap();
        for r in t.requests.lock().unwrap().iter() {
            assert!(r.headers.iter().any(|(k, v)| k == "Cookie" && v == "session=test-cookie"));
            assert!(r.headers.iter().any(|(k, v)| k == "Origin" && v == "https://qoder.com.cn"));
        }
        row
    }

    fn summary(row: &Value) -> Vec<(String, f64, f64, f64, Option<String>)> {
        let p = normalize_limit_provider(row).unwrap();
        for w in &p.windows {
            let expected = ((100.0 - w.used.unwrap() / w.limit.unwrap() * 100.0) * 1000.0).round() / 1000.0;
            assert_eq!(w.remaining_percent, Some(expected));
        }
        p.windows
            .iter()
            .map(|w| (w.label.clone(), w.used.unwrap(), w.limit.unwrap(), w.remaining.unwrap(), w.resets_at.clone()))
            .collect()
    }

    #[test]
    fn fetch_scenarios() {
        let s = |l: &str, u: f64, li: f64, r: f64, reset: Option<&str>| {
            (l.to_string(), u, li, r, reset.map(str::to_string))
        };
        let row = run(
            json!({ "data": { "total_quota": quota(25.0, 100.0, 75.0), "shared_quota": quota(9.0, 50.0, 41.0), "next_reset_at": "2026-11-22T16:00:00Z" } }),
            Some(
                json!({ "data": { "shared_quota": quota(10.0, 50.0, 40.0), "next_reset_at": "2026-12-01T00:00:00Z" } }),
            ),
            200,
            None,
        );
        assert_eq!(
            summary(&row),
            vec![
                s("Credits", 25.0, 100.0, 75.0, Some("2026-11-22T16:00:00.000Z")),
                s("Team credits", 10.0, 50.0, 40.0, Some("2026-12-01T00:00:00.000Z"))
            ]
        );
        let row = run(
            json!({ "total_quota": quota(0.0, 0.0, 0.0), "nextResetAt": "2026-09-22T16:00:00Z" }),
            Some(
                json!({ "shared_quota": quota(4478.0, 20000.0, 15522.0), "organization_pool": { "used_value": 7252788, "limit_value": 300000000 } }),
            ),
            200,
            None,
        );
        assert_eq!(summary(&row), vec![s("Team credits", 4478.0, 20000.0, 15522.0, None)]);
        let row = run(
            json!({ "total_quota": quota(0.0, 0.0, 0.0) }),
            Some(
                json!({ "organizationId": "org-1", "organization_id": "org-1", "sharedQuota": quota(10.0, 50.0, 40.0), "shared_quota": quota(10.0, 50.0, 40.0) }),
            ),
            200,
            None,
        );
        assert_eq!(summary(&row), vec![s("Team credits", 10.0, 50.0, 40.0, None)]);
        for status in [404u16, 403] {
            let row = run(
                json!({ "total_quota": quota(20.0, 100.0, 80.0), "nextResetAt": "2026-11-01T00:00:00Z" }),
                None,
                status,
                None,
            );
            assert_eq!(summary(&row), vec![s("Credits", 20.0, 100.0, 80.0, Some("2026-11-01T00:00:00.000Z"))]);
        }
        let row = run(
            json!({ "total_quota": quota(20.0, 100.0, 80.0) }),
            Some(json!({ "organization_id": "", "shared_quota": null })),
            200,
            None,
        );
        assert_eq!(summary(&row), vec![s("Credits", 20.0, 100.0, 80.0, None)]);
        let row = run(
            json!({ "total_quota": quota(0.0, 0.0, 0.0), "nextResetAt": "2026-09-22T16:00:00Z" }),
            Some(json!({ "shared_quota": quota(4478.0, 20000.0, 15522.0) })),
            200,
            Some(1795363200000),
        );
        assert_eq!(summary(&row), vec![s("Team credits", 4478.0, 20000.0, 15522.0, Some("2026-11-22T16:00:00.000Z"))]);
        for status in [503u16, 401] {
            let row = run(json!({ "total_quota": quota(0.0, 0.0, 0.0) }), None, status, None);
            assert_eq!((row["status"].as_str(), row["windows"].as_array().unwrap().len()), (Some("unavailable"), 0));
        }
        let row = run(
            json!({ "total_quota": quota(20.0, 100.0, 80.0), "nextResetAt": "2026-11-01T00:00:00Z" }),
            None,
            401,
            None,
        );
        assert_eq!(summary(&row), vec![s("Credits", 20.0, 100.0, 80.0, Some("2026-11-01T00:00:00.000Z"))]);
        assert_eq!(row["invalidateCachedWindowLabels"], json!([]));
        let row = run(
            json!({ "total_quota": quota(0.0, 0.0, 0.0) }),
            Some(json!({ "shared_quota": quota(0.0, 0.0, 0.0) })),
            200,
            None,
        );
        assert!(summary(&row).is_empty());
        // Conflicting aliases fail the reading.
        let row = run(
            json!({ "total_quota": quota(30.0, 100.0, 70.0) }),
            Some(json!({ "sharedQuota": quota(5.0, 50.0, 45.0), "shared_quota": quota(10.0, 50.0, 40.0) })),
            200,
            None,
        );
        assert_eq!(row["status"], "unavailable");
    }

    #[test]
    fn not_configured_without_cookie() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let row = fetch_qoder_limits(&ProbeOptions::default(), &ctx, 0).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("notConfigured"), Some("web")));
    }

    fn identity_run(cookie: &str, site: &str, body: Value, shared: Option<Value>) -> Value {
        let t = FixtureTransport::new();
        let origin = qoder_origin(site);
        let mut body = body;
        body["total_quota"] = quota(25.0, 100.0, 75.0);
        t.respond_json(&qoder_usage_url(site), 200, &body);
        match shared {
            Some(s) => {
                t.respond_json(&format!("{origin}/api/v1/me/organization-shared-usages/big_model_credits"), 200, &s)
            }
            None => t.respond_json(
                &format!("{origin}/api/v1/me/organization-shared-usages/big_model_credits"),
                404,
                &json!(null),
            ),
        }
        t.respond_json(&qoder_user_plan_url(site), 200, &json!({}));
        let ctx = ProbeContext::for_test(Env::new(), t);
        fetch_qoder_limits(&opts(cookie, site), &ctx, 0).unwrap()
    }

    #[test]
    fn identity_follows_server_id() {
        let first = identity_run(
            "qoderuid=user-1; qoder_session_cookie=first-session",
            "global",
            json!({ "user_id": "user-1" }),
            Some(json!({ "user_id": "user-1", "shared_quota": quota(10.0, 50.0, 40.0) })),
        );
        assert_eq!(first["accountKey"], hash_key(&["qoder", "global", "user:user-1"]));
        assert_eq!(
            first["accountKeyAliases"],
            json!([hash_key(&["qoder", "qoderuid=user-1; qoder_session_cookie=first-session"])])
        );
        let china = identity_run("qoderuid=user-1", "cn", json!({ "user_id": "user-1" }), None);
        assert_eq!(china["accountKey"], hash_key(&["qoder", "cn", "user:user-1"]));
        let cookie_only = identity_run("qoderuid=user-2; qoder_visitor_id=visitor", "global", json!({}), None);
        assert_eq!(cookie_only["accountKey"], hash_key(&["qoder", "global", "user:user-2"]));
        let bare = identity_run("qoder_session_cookie=only-session", "global", json!({}), None);
        assert_eq!(bare["accountKey"], hash_key(&["qoder", "qoder_session_cookie=only-session"]));
        assert!(normalize_limit_provider(&bare).unwrap().account_key_aliases.is_empty());
        // `isQoderServerAccountKey`.
        let values: Values = [("qoderCookie".to_string(), "qoderuid=user-2; qoder_visitor_id=visitor".to_string())]
            .into_iter()
            .collect();
        let cookie_key = hash_key(&["qoder", "qoderuid=user-2; qoder_visitor_id=visitor"]);
        let provider = QoderLimits::new();
        assert!(provider.proves_server_account("k", &values, std::slice::from_ref(&cookie_key)));
        assert!(!provider.proves_server_account(&cookie_key, &values, std::slice::from_ref(&cookie_key)));
        assert!(declaration().validate().is_ok());
    }
}
