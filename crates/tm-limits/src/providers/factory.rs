//! Factory Droid limits (upstream `src/shared/providers/factory/{account,limits}.js`).
//!
//! Ported: the API key lanes (settings `factoryApiKey`, `FACTORY_API_KEY`,
//! then Droid's `~/.factory/.env`, read-only and size-capped), the
//! `auth/me` identity, the token-rate `billing/limits` shape with the legacy
//! subscription-usage fallback, host fallback (`api.` then `app.`) with
//! classified-error precedence, and the discovered Droid account.
//!
//! A credential probe (`ctx.credential_probe`, upstream `deps.probe`) reads
//! only the drafted `factoryApiKey`.

use std::path::PathBuf;
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, now_ms};

use super::group_b_util::{clamp_percent, clean_secret_str, iso_ms, number_or_null, read_text_file, to_iso};
use super::helpers::{home_dir, plan_label_from_parts};
use crate::Env;
use crate::account_slots::DiscoveredAccount;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const FACTORY_API_BASE_URL: &str = "https://api.factory.ai";
pub const FACTORY_APP_BASE_URL: &str = "https://app.factory.ai";
const FACTORY_FETCH_TIMEOUT_MS: u64 = 12_000;
const FACTORY_ENV_FILE_MAX_BYTES: u64 = 256 * 1024;
const FACTORY_API_KEY_NAMES: &[&str] = &["FACTORY_API_KEY"];

/// The Factory Droid provider.
#[derive(Default)]
pub struct FactoryLimits;

impl FactoryLimits {
    pub fn new() -> Self {
        FactoryLimits
    }
}

/// `factoryAccountEnvKey(env)`.
fn factory_account_env_key(env: &Env) -> String {
    FACTORY_API_KEY_NAMES
        .iter()
        .map(|n| clean_secret_str(env.get(*n).map(String::as_str).unwrap_or("")))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "factory",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Complement,
                    products: &["factory"],
                },
                AccountSource {
                    id: "droid-env",
                    kind: SourceKind::File,
                    relation: SourceRelation::Complement,
                    products: &["factory"],
                },
            ],
        );
        decl.fields = vec![AccountField::credential("factoryApiKey").resolve(factory_account_env_key)];
        decl.form_fields = vec![FormField { key: "factoryApiKey", required: true, secret: true }];
        decl.status_credential = Some("factoryApiKey");
        decl.account_slots = true;
        decl.discovered_accounts = true;
        decl
    })
}

impl LimitsProvider for FactoryLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_factory_limits(options, ctx, now_ms())?])
    }

    fn discovered_accounts(&self, env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        discover_account_slots(env)
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn factory_env_file(env: &Env) -> Option<PathBuf> {
    home_dir(env).map(|h| h.join(".factory").join(".env"))
}

/// `parseFactoryApiKey(source)`.
pub fn parse_factory_api_key(source: &str) -> String {
    static LINE: OnceLock<Regex> = OnceLock::new();
    static COMMENT: OnceLock<Regex> = OnceLock::new();
    let line_re = LINE.get_or_init(|| Regex::new(r"^\s*(?:export\s+)?FACTORY_API_KEY\s*=\s*(.*?)\s*$").expect("regex"));
    let comment_re = COMMENT.get_or_init(|| Regex::new(r"\s+#.*$").expect("regex"));
    for line in source.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        let Some(caps) = line_re.captures(line) else { continue };
        let value = clean_secret_str(&comment_re.replace(&caps[1], ""));
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

/// `resolveFactoryAutomaticApiKey`: `(apiKey, source)`.
pub fn resolve_factory_automatic_api_key(env: &Env) -> (String, &'static str) {
    let key = factory_account_env_key(env);
    if !key.is_empty() {
        return (key, "env");
    }
    if let Some(path) = factory_env_file(env)
        && let Ok(Some(source)) = read_text_file(&path, "Factory environment file", FACTORY_ENV_FILE_MAX_BYTES)
    {
        let key = parse_factory_api_key(&source);
        if !key.is_empty() {
            return (key, "droid-env");
        }
    }
    (String::new(), "")
}

/// `factoryEnvApiKey(options, deps)`.
pub fn factory_env_api_key(options: &ProbeOptions, env: &Env) -> String {
    let explicit = clean_secret_str(&options.text("factoryApiKey"));
    if !explicit.is_empty() {
        return explicit;
    }
    resolve_factory_automatic_api_key(env).0
}

/// `discoverAccountSlots`: a missing file is no sign-in; an unreadable one
/// is an error (not a sign-out).
pub fn discover_account_slots(env: &Env) -> Result<Vec<DiscoveredAccount>, ProbeError> {
    let Some(path) = factory_env_file(env) else { return Ok(Vec::new()) };
    let Some(source) = read_text_file(&path, "Factory environment file", FACTORY_ENV_FILE_MAX_BYTES)? else {
        return Ok(Vec::new());
    };
    let api_key = parse_factory_api_key(&source);
    if api_key.is_empty() {
        return Ok(Vec::new());
    }
    Ok(vec![DiscoveredAccount {
        account_key: hash_key(&["factory", &api_key]),
        values: [("factoryApiKey".to_string(), api_key)].into_iter().collect(),
        source_name: "Droid".into(),
        ..Default::default()
    }])
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

struct WindowSpec<'a> {
    kind: &'a str,
    label: String,
    window_minutes: Option<u64>,
    now: i64,
    additional: bool,
    limit_id: String,
}

fn factory_window(window: Option<&Value>, spec: WindowSpec<'_>) -> Option<Value> {
    let window = window.unwrap_or(&Value::Null);
    let used_percent = number_or_null(window.get("usedPercent"))?;
    let seconds_remaining = number_or_null(window.get("secondsRemaining"));
    let window_end_raw = window.get("windowEnd");
    let window_end = match window_end_raw {
        Some(Value::String(s)) if is_decimal(s.trim()) => to_iso(Some(&json!(s.trim().parse::<f64>().ok()?))),
        other => to_iso(other),
    };
    let reset_from_remaining = match seconds_remaining {
        Some(s) if s > 0.0 => iso_ms(spec.now as f64 + s * 1000.0),
        _ => None,
    };
    let end_ms = window_end.as_deref().and_then(tm_core::limits::util::parse_iso_ms);
    let resets_at =
        reset_from_remaining.clone().or_else(|| window_end.clone().filter(|_| end_ms.is_some_and(|ms| ms > spec.now)));
    let stale_expired = window_end.is_some()
        && reset_from_remaining.is_none()
        && seconds_remaining.is_none()
        && end_ms.is_some_and(|ms| ms <= spec.now);
    let mut out = json!({
        "kind": spec.kind,
        "label": spec.label,
        "usedPercent": if stale_expired { 0.0 } else { clamp_percent(used_percent) },
    });
    if let Some(m) = spec.window_minutes {
        out["windowMinutes"] = json!(m);
    }
    if let Some(r) = resets_at {
        out["resetsAt"] = json!(r);
    }
    if spec.additional {
        out["additional"] = json!(true);
    }
    if !spec.limit_id.is_empty() {
        out["limitId"] = json!(spec.limit_id);
    }
    Some(out)
}

fn is_decimal(text: &str) -> bool {
    let mut parts = text.splitn(2, '.');
    let int = parts.next().unwrap_or("");
    let frac = parts.next();
    !int.is_empty()
        && int.bytes().all(|b| b.is_ascii_digit())
        && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
}

/// Parsed usage: windows plus an optional balance.
#[derive(Debug, Clone, PartialEq)]
pub struct FactoryUsage {
    pub windows: Vec<Value>,
    pub balance: Option<Value>,
}

/// `parseFactoryTokenRateLimits(body, now)`.
pub fn parse_factory_token_rate_limits(body: &Value, now: i64) -> Option<FactoryUsage> {
    if body.get("usesTokenRateLimitsBilling") != Some(&Value::Bool(true)) {
        return None;
    }
    let standard = body.get("limits").and_then(|l| l.get("standard")).filter(|v| tm_core::limits::model::truthy(v))?;
    let mut windows = Vec::new();
    let mut append_pool = |pool: Option<&Value>, prefix: &str, additional: bool| {
        let Some(pool) = pool.filter(|p| p.is_object()) else { return };
        if additional
            && !["fiveHour", "weekly", "monthly"].iter().any(|f| {
                let entry = pool.get(*f).unwrap_or(&Value::Null);
                number_or_null(entry.get("usedPercent")).is_some_and(|v| v > 0.0)
                    || entry.get("windowEnd").is_some_and(|v| !v.is_null())
                    || entry.get("secondsRemaining").is_some_and(|v| !v.is_null())
            })
        {
            return;
        }
        let label = |base: &str| if prefix.is_empty() { base.to_string() } else { format!("{prefix} {base}") };
        let definitions: [(&str, &str, String, Option<u64>, &str); 3] = [
            ("fiveHour", "session", label("5-hour"), Some(300), "5h"),
            ("weekly", "weekly", label("Weekly"), Some(10_080), "weekly"),
            ("monthly", "billing", label("Monthly"), None, "monthly"),
        ];
        for (field, kind, label, window_minutes, suffix) in definitions {
            let limit_id = format!(
                "factory-{}{suffix}",
                if prefix.is_empty() { String::new() } else { format!("{}-", prefix.to_lowercase()) }
            );
            if let Some(w) =
                factory_window(pool.get(field), WindowSpec { kind, label, window_minutes, now, additional, limit_id })
            {
                windows.push(w);
            }
        }
    };
    append_pool(Some(standard), "", false);
    append_pool(body["limits"].get("core"), "Core", true);
    let balance = number_or_null(body.get("extraUsageBalanceCents"))
        .map(|cents| json!({ "amount": (cents / 100.0).max(0.0), "currency": "USD" }));
    Some(FactoryUsage { windows, balance })
}

/// `factoryLegacyPercent(bucket)`.
pub fn factory_legacy_percent(bucket: &Value) -> Option<f64> {
    let used = number_or_null(bucket.get("userTokens"));
    let allowance = number_or_null(bucket.get("totalAllowance"));
    let ratio = number_or_null(bucket.get("usedRatio"));
    let allowance_reliable = allowance.is_some_and(|a| a > 0.0 && a <= 1_000_000_000_000.0);
    if let Some(r) = ratio
        && (-0.001..=1.001).contains(&r)
        && !(r == 0.0 && used.is_some_and(|u| u > 0.0) && allowance_reliable)
    {
        return Some(clamp_percent(r * 100.0));
    }
    if allowance_reliable && let (Some(u), Some(a)) = (used, allowance) {
        return Some(clamp_percent(u / a * 100.0));
    }
    if !allowance_reliable && let Some(r) = ratio.filter(|r| (-0.1..=100.1).contains(r)) {
        return Some(clamp_percent(r));
    }
    None
}

/// `parseFactoryLegacyUsage(body)`.
pub fn parse_factory_legacy_usage(body: &Value) -> FactoryUsage {
    let Some(usage) = body.get("usage").filter(|u| u.is_object()) else {
        return FactoryUsage { windows: Vec::new(), balance: None };
    };
    let resets_at = to_iso(usage.get("endDate"));
    let mut windows = Vec::new();
    for (field, label, limit_id) in
        [("standard", "Standard", "factory-standard"), ("premium", "Premium", "factory-premium")]
    {
        let bucket = usage.get(field).unwrap_or(&Value::Null);
        let Some(used_percent) = factory_legacy_percent(bucket) else { continue };
        let mut w = json!({ "kind": "billing", "label": label, "limitId": limit_id, "usedPercent": used_percent });
        if let Some(used) = number_or_null(bucket.get("userTokens")) {
            w["used"] = json!(used.max(0.0));
        }
        if let Some(limit) = number_or_null(bucket.get("totalAllowance")).filter(|l| *l > 0.0 && *l <= 1e12) {
            w["limit"] = json!(limit);
        }
        if let Some(r) = &resets_at {
            w["resetsAt"] = json!(r);
        }
        windows.push(w);
    }
    FactoryUsage { windows, balance: None }
}

fn str_at<'a>(value: &'a Value, path: &[&str]) -> &'a str {
    let mut v = value;
    for p in path {
        v = v.get(*p).unwrap_or(&Value::Null);
    }
    v.as_str().unwrap_or("")
}

fn first_text(values: &[&str]) -> String {
    values.iter().find(|v| !v.is_empty()).map(|v| v.trim().to_string()).unwrap_or_default()
}

/// `factoryUserId(authBody)`.
pub fn factory_user_id(auth: &Value) -> String {
    first_text(&[str_at(auth, &["userProfile", "id"]), str_at(auth, &["userProfile", "workosUser", "id"])])
}

/// `factoryIdentity(authBody, apiKey, fallbackUserId)`: identity fields.
pub fn factory_identity(auth: &Value, api_key: &str, fallback_user_id: &str) -> Value {
    let user_id = first_text(&[
        str_at(auth, &["userProfile", "id"]),
        str_at(auth, &["userProfile", "workosUser", "id"]),
        fallback_user_id,
    ]);
    let plan = str_at(auth, &["organization", "subscription", "orbSubscription", "plan", "name"]);
    let tier = str_at(auth, &["organization", "subscription", "factoryTier"]);
    let label = plan_label_from_parts(&[plan, tier]);
    json!({
        "accountKey": hash_key(&["factory", if user_id.is_empty() { api_key } else { &user_id }]),
        "accountEmail": first_text(&[str_at(auth, &["userProfile", "email"]), str_at(auth, &["userProfile", "workosUser", "email"])]),
        "accountName": first_text(&[str_at(auth, &["organization", "name"]), str_at(auth, &["organization", "fullName"])]),
        "planLabel": label,
        "accountLabel": label,
    })
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn factory_fetch_json(ctx: &ProbeContext, base_url: &str, route: &str, token: &str) -> Result<Value, ProbeError> {
    let request = Request::get(format!("{base_url}{route}"))
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Origin", FACTORY_APP_BASE_URL)
        .header("Referer", format!("{FACTORY_APP_BASE_URL}/"))
        .header("x-factory-client", "web-app")
        .timeout_ms(FACTORY_FETCH_TIMEOUT_MS);
    let response = ctx.http.send(request)?;
    if !response.ok() {
        let status = match response.status {
            401 | 403 => LimitStatus::Unauthorized,
            429 => LimitStatus::SourceRateLimited,
            _ => LimitStatus::Unavailable,
        };
        return Err(
            ProbeError::new(status, format!("Factory returned {}", response.status)).with_http_status(response.status)
        );
    }
    response.json()
}

/// `fetchFactoryWithToken(token, source)`.
pub fn fetch_factory_with_token(ctx: &ProbeContext, token: &str, source: &str, now: i64) -> Result<Value, ProbeError> {
    let mut last_error: Option<ProbeError> = None;
    let mut auth_error: Option<ProbeError> = None;
    let mut rate_limit_error: Option<ProbeError> = None;
    let remember = |e: &ProbeError, auth: &mut Option<ProbeError>, rate: &mut Option<ProbeError>| {
        if rate.is_none() && e.status == "sourceRateLimited" {
            *rate = Some(e.clone());
        }
        if auth.is_none() && e.status == "unauthorized" {
            *auth = Some(e.clone());
        }
    };
    for base_url in [FACTORY_API_BASE_URL, FACTORY_APP_BASE_URL] {
        let attempt = (|| -> Result<Value, ProbeError> {
            let auth = factory_fetch_json(ctx, base_url, "/api/app/auth/me", token)?;
            let limits = match factory_fetch_json(ctx, FACTORY_API_BASE_URL, "/api/billing/limits", token) {
                Ok(body) => body,
                Err(e) => {
                    if e.is_abort() {
                        return Err(e);
                    }
                    remember(&e, &mut auth_error, &mut rate_limit_error);
                    Value::Null
                }
            };
            let mut usage_user_id = String::new();
            let usage = match parse_factory_token_rate_limits(&limits, now) {
                Some(u) => u,
                None => {
                    let user_id = factory_user_id(&auth);
                    let query = if user_id.is_empty() {
                        String::new()
                    } else {
                        format!("&userId={}", super::group_b_util::encode_uri_component(&user_id))
                    };
                    let legacy = factory_fetch_json(
                        ctx,
                        base_url,
                        &format!("/api/organization/subscription/usage?useCache=true{query}"),
                        token,
                    )?;
                    usage_user_id = legacy.get("userId").and_then(Value::as_str).unwrap_or("").trim().to_string();
                    parse_factory_legacy_usage(&legacy)
                }
            };
            if usage.windows.is_empty()
                && usage.balance.is_none()
                && let Some(e) = &rate_limit_error
            {
                return Err(e.clone());
            }
            let mut row = factory_identity(&auth, token, &usage_user_id);
            let healthy = !usage.windows.is_empty() || usage.balance.is_some();
            row["provider"] = json!("factory");
            row["source"] = json!(source);
            row["status"] = json!(if healthy { "ok" } else { "unavailable" });
            row["updatedAt"] = json!(iso_ms(now as f64));
            row["windows"] = Value::Array(usage.windows);
            row["balance"] = usage.balance.unwrap_or(Value::Null);
            Ok(row)
        })();
        match attempt {
            Ok(row) => return Ok(row),
            Err(e) => {
                if e.is_abort() {
                    return Err(e);
                }
                remember(&e, &mut auth_error, &mut rate_limit_error);
                last_error = Some(e);
            }
        }
    }
    Err(rate_limit_error
        .or(auth_error)
        .or(last_error)
        .unwrap_or_else(|| ProbeError::unavailable("Factory limits unavailable")))
}

/// `fetchFactoryLimits(options, deps)`.
pub fn fetch_factory_limits(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
    // A draft probe cannot be authenticated by the environment or Droid file.
    let key = if ctx.credential_probe {
        clean_secret_str(&options.text("factoryApiKey"))
    } else {
        factory_env_api_key(options, &ctx.env)
    };
    if !key.is_empty() {
        return fetch_factory_with_token(ctx, &key, "api", now);
    }
    Ok(
        json!({ "provider": "factory", "source": "", "status": "notConfigured", "updatedAt": iso_ms(now as f64), "windows": [] }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;
    use tm_core::limits::util::parse_iso_ms;

    fn home(name: &str, env_file: Option<&[u8]>) -> (PathBuf, Env) {
        let dir = std::env::temp_dir().join(format!("tm-factory-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".factory")).unwrap();
        if let Some(body) = env_file {
            std::fs::write(dir.join(".factory").join(".env"), body).unwrap();
        }
        let env: Env = [("HOME".to_string(), dir.display().to_string())].into_iter().collect();
        (dir, env)
    }

    fn options(key: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        if !key.is_empty() {
            o.settings.insert("factoryApiKey".into(), json!(key));
        }
        o
    }

    fn auth_body() -> Value {
        json!({ "organization": { "name": "Factory Team", "subscription": { "factoryTier": "team" } },
            "userProfile": { "id": "user-1", "email": "dev@example.com" } })
    }

    #[test]
    fn token_rate_api_maps_identity_quotas_and_balance() {
        let (_dir, mut env) = home("tokenrate", Some(b"FACTORY_API_KEY=file-key\n"));
        env.insert("FACTORY_API_KEY".into(), "env-key".into());
        assert_eq!(resolve_factory_automatic_api_key(&env), ("env-key".to_string(), "env"));
        assert_eq!(factory_env_api_key(&options(""), &env), "env-key");
        let t = FixtureTransport::new();
        t.respond_json(&format!("{FACTORY_API_BASE_URL}/api/app/auth/me"), 200, &auth_body());
        t.respond_json(
            &format!("{FACTORY_API_BASE_URL}/api/billing/limits"),
            200,
            &json!({
                "usesTokenRateLimitsBilling": true,
                "limits": {
                    "standard": {
                        "fiveHour": { "usedPercent": 12.5, "secondsRemaining": 1800 },
                        "weekly": { "usedPercent": 25, "windowEnd": "2026-09-14T12:00:00Z" },
                        "monthly": { "usedPercent": 40, "windowEnd": 1788192000000u64 }
                    },
                    "core": {
                        "fiveHour": { "usedPercent": 5, "secondsRemaining": 900 },
                        "weekly": { "usedPercent": 10 },
                        "monthly": { "usedPercent": 0, "secondsRemaining": 1e300 }
                    }
                },
                "extraUsageBalanceCents": 1234
            }),
        );
        let ctx = ProbeContext::for_test(env, t.clone());
        let now = parse_iso_ms("2026-09-12T12:00:00Z").unwrap();
        let row = fetch_factory_limits(&options(" 'settings-key' "), &ctx, now).unwrap();
        let p = normalize_limit_provider(&row).unwrap();
        assert_eq!(p.status.as_str(), "ok");
        assert_eq!(p.account_key, hash_key(&["factory", "user-1"]));
        assert_eq!(p.account_email, "dev@example.com");
        assert_eq!(p.account_name, "Factory Team");
        assert_eq!(p.plan_label, "Team");
        let labels: Vec<(&str, bool)> = p.windows.iter().map(|w| (w.label.as_str(), w.additional)).collect();
        assert_eq!(
            labels,
            vec![
                ("5-hour", false),
                ("Core 5-hour", true),
                ("Weekly", false),
                ("Core Weekly", true),
                ("Monthly", false),
                ("Core Monthly", true),
                ("Balance", false)
            ]
        );
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-09-12T12:30:00.000Z"));
        assert_eq!(p.windows[5].resets_at, None);
        let balance = p.balance.unwrap();
        assert_eq!((balance.amount, balance.currency.as_deref()), (Some(12.34), Some("USD")));
        let requests = t.requests.lock().unwrap();
        assert!(!requests.iter().any(|r| r.url.contains("/api/organization/subscription/usage")));
        assert!(
            requests.iter().all(|r| r.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer settings-key"))
        );
        assert!(
            requests.iter().all(|r| r.headers.iter().any(|(k, v)| k == "Referer" && v == "https://app.factory.ai/"))
        );
        assert!(!row.to_string().contains("settings-key"));
    }

    #[test]
    fn legacy_usage_when_billing_flag_is_false() {
        let (_dir, env) = home("legacy", Some(b"  export FACTORY_API_KEY='factory-api-key' # Droid key\n"));
        assert_eq!(resolve_factory_automatic_api_key(&env), ("factory-api-key".to_string(), "droid-env"));
        assert_eq!(
            factory_legacy_percent(&json!({ "userTokens": 250, "totalAllowance": 1000, "usedRatio": 0 })),
            Some(25.0)
        );
        assert_eq!(factory_legacy_percent(&json!({ "totalAllowance": 1e20, "usedRatio": 25 })), Some(25.0));
        let t = FixtureTransport::new();
        t.respond_json(&format!("{FACTORY_API_BASE_URL}/api/app/auth/me"), 200, &auth_body());
        t.respond_json(
            &format!("{FACTORY_API_BASE_URL}/api/billing/limits"),
            200,
            &json!({ "usesTokenRateLimitsBilling": false, "limits": { "standard": { "fiveHour": { "usedPercent": 99, "secondsRemaining": 60 } } } }),
        );
        t.respond_json(
            &format!("{FACTORY_API_BASE_URL}/api/organization/subscription/usage?useCache=true&userId=user-1"),
            200,
            &json!({ "usage": { "endDate": 1789344000000u64,
                "standard": { "userTokens": 250, "totalAllowance": 1000, "usedRatio": 0.25 },
                "premium": { "userTokens": 50, "totalAllowance": 100, "usedRatio": 0.5 } } }),
        );
        let ctx = ProbeContext::for_test(env, t);
        let row = fetch_factory_limits(&options(""), &ctx, parse_iso_ms("2026-09-12T12:00:00Z").unwrap()).unwrap();
        let p = normalize_limit_provider(&row).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.plan_label.as_str()), ("ok", "api", "Team"));
        let windows: Vec<(&str, Option<f64>)> = p.windows.iter().map(|w| (w.label.as_str(), w.used_percent)).collect();
        assert_eq!(windows, vec![("Standard", Some(25.0)), ("Premium", Some(50.0))]);
    }

    #[test]
    fn credential_probe_reads_only_the_draft_key() {
        let (_dir, mut env) = home("probe", Some(b"FACTORY_API_KEY=file-key\n"));
        env.insert("FACTORY_API_KEY".into(), "env-key".into());
        let t = FixtureTransport::new();
        let mut ctx = ProbeContext::for_test(env, t.clone());
        ctx.credential_probe = true;
        let row = fetch_factory_limits(&options(""), &ctx, 0).unwrap();
        assert_eq!(row["status"], "notConfigured");
        assert!(t.requests.lock().unwrap().is_empty());
        let _ = fetch_factory_limits(&options(" 'draft-key' "), &ctx, 0);
        let requests = t.requests.lock().unwrap();
        assert!(requests[0].headers.iter().any(|(_, v)| v.contains("draft-key")));
    }

    #[test]
    fn oversized_env_file_is_refused() {
        let (dir, env) = home("oversized", Some(&vec![65u8; 256 * 1024 + 1]));
        std::fs::write(dir.join(".factory").join("auth.v2.loginkeychain"), r#"{"accessToken":"oauth-token"}"#).unwrap();
        assert_eq!(resolve_factory_automatic_api_key(&env), (String::new(), ""));
        let t = FixtureTransport::new();
        let ctx = ProbeContext::for_test(env, t.clone());
        let row = fetch_factory_limits(&options(""), &ctx, 0).unwrap();
        assert_eq!(row["status"], "notConfigured");
        assert!(t.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn classified_failures_survive_host_fallbacks() {
        for (status, expected) in [(401u16, "unauthorized"), (429, "sourceRateLimited")] {
            let t = FixtureTransport::new();
            t.respond(
                &format!("{FACTORY_API_BASE_URL}/api/app/auth/me"),
                Ok(Response::new(status, vec![], b"{}".to_vec())),
            );
            t.respond(
                &format!("{FACTORY_APP_BASE_URL}/api/app/auth/me"),
                Ok(Response::new(404, vec![], b"{}".to_vec())),
            );
            let ctx = ProbeContext::for_test(Env::new(), t);
            let err = fetch_factory_limits(&options("factory-api-key"), &ctx, 0).unwrap_err();
            assert_eq!(err.status, expected);
        }
        let t: Arc<FixtureTransport> = FixtureTransport::new();
        for base in [FACTORY_API_BASE_URL, FACTORY_APP_BASE_URL] {
            t.respond_json(&format!("{base}/api/app/auth/me"), 200, &json!({}));
            t.respond_json(&format!("{base}/api/organization/subscription/usage?useCache=true"), 200, &json!({}));
        }
        t.respond(
            &format!("{FACTORY_API_BASE_URL}/api/billing/limits"),
            Ok(Response::new(429, vec![], b"{}".to_vec())),
        );
        let ctx = ProbeContext::for_test(Env::new(), t);
        assert_eq!(fetch_factory_limits(&options("factory-api-key"), &ctx, 0).unwrap_err().status, "sourceRateLimited");
    }

    #[test]
    fn discovery_reads_the_droid_env_file() {
        let (_dir, env) = home("discovery", Some(b"export FACTORY_API_KEY=\"snapshot-key\" # comment\n"));
        let rows = discover_account_slots(&env).unwrap();
        assert_eq!(rows[0].values.get("factoryApiKey").map(String::as_str), Some("snapshot-key"));
        assert_eq!(rows[0].source_name, "Droid");
        let (_dir2, empty) = home("discovery-missing", None);
        assert!(discover_account_slots(&empty).unwrap().is_empty());
        assert!(declaration().validate().is_ok());
    }
}
