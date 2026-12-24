//! Third-party API balances (upstream `src/shared/providers/thirdparty/
//! {account,limits}.js`): New API account / token, Sub2API and custom
//! balance adapters, one row per enabled named profile (plus the
//! `TOKEN_MONITOR_NEWAPI_*` environment account).

use std::sync::OnceLock;

use regex::Regex;
use reqwest::Url;
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms};

use super::group_d_util::{
    encode_uri_component, env_get, normalize_named_profile_name, start_of_local_day, start_of_local_month,
    start_of_local_week,
};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::credentials::Secret;
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::provider::{CredentialRenewal, LimitsProvider, ProbeContext, ProbeOptions};

pub const DEFAULT_QUOTA_PER_UNIT: f64 = 500_000.0;
const PROVIDER: &str = "thirdparty";
const ENV_ACCOUNT_NAME: &str = "environment";
pub const NEWAPI_ACCOUNT_ADAPTER: &str = "newapi-account";
pub const NEWAPI_TOKEN_ADAPTER: &str = "newapi-token";
pub const SUB2API_ADAPTER: &str = "sub2api";
pub const CUSTOM_BALANCE_ADAPTER: &str = "custom";
const ADAPTERS: [&str; 4] = [NEWAPI_ACCOUNT_ADAPTER, NEWAPI_TOKEN_ADAPTER, SUB2API_ADAPTER, CUSTOM_BALANCE_ADAPTER];
const NEWAPI_STATUS_PATH: &str = "/api/status";
const NEWAPI_ACCOUNT_PATH: &str = "/api/user/self";
const NEWAPI_DATA_PATH: &str = "/api/data/self";
const NEWAPI_ENRICHMENT_DEADLINE_MS: u64 = 10_000;
const NEWAPI_TOKEN_USAGE_PATH: &str = "/api/usage/token/";
const SUB2API_ME_PATH: &str = "/api/v1/auth/me";
const SUB2API_REFRESH_PATH: &str = "/api/v1/auth/refresh";
const SUB2API_USAGE_STATS_PATH: &str = "/api/v1/usage/stats?period=month";
const SUB2API_DASHBOARD_STATS_PATH: &str = "/api/v1/usage/dashboard/stats";
const DEFAULT_CUSTOM_ENDPOINT_PATH: &str = "/user/balance";

/// The Third-party APIs provider.
#[derive(Default)]
pub struct ThirdPartyLimits;

impl ThirdPartyLimits {
    pub fn new() -> Self {
        ThirdPartyLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            PROVIDER,
            vec![AccountSource {
                id: "api",
                kind: SourceKind::ApiKey,
                relation: SourceRelation::Single,
                products: &["thirdparty"],
            }],
        );
        decl.fields =
            vec![AccountField { kind: FieldKind::Profiles, ..AccountField::credential("thirdPartyProfiles") }];
        decl.account_refresh = true;
        decl
    })
}

impl LimitsProvider for ThirdPartyLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_third_party_limits(options, ctx)
    }

    fn probe_jobs(&self, options: &ProbeOptions, env: &Env) -> Option<usize> {
        Some(configured_accounts(&options.settings, env).len().max(1))
    }
}

// ---------------------------------------------------------------------------
// Normalizers
// ---------------------------------------------------------------------------

fn clean_value(value: Option<&Value>) -> String {
    let raw = value.and_then(Value::as_str).map(str::trim).unwrap_or("");
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        return raw[1..raw.len() - 1].trim().to_string();
    }
    raw.to_string()
}

fn clean_str(value: &str) -> String {
    clean_value(Some(&json!(value)))
}

/// `normalizeThirdPartyBaseUrl(value, { stripTerminalV1 })`.
pub fn normalize_base_url(value: &str, strip_terminal_v1: bool) -> String {
    let raw = clean_str(value);
    if raw.is_empty() {
        return String::new();
    }
    let Ok(mut url) = Url::parse(&raw) else { return String::new() };
    if !["http", "https"].contains(&url.scheme())
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some_and(|q| !q.is_empty())
        || url.fragment().is_some_and(|f| !f.is_empty())
        || raw.contains('?')
        || raw.contains('#')
    {
        return String::new();
    }
    let mut path = url.path().trim_end_matches('/').to_string();
    if path.is_empty() {
        path = "/".into();
    }
    if strip_terminal_v1 && path.to_lowercase().ends_with("/v1") {
        path.truncate(path.len() - 3);
        if path.is_empty() {
            path = "/".into();
        }
    }
    url.set_path(&path);
    url.to_string().trim_end_matches('/').to_string()
}

/// `normalizeCustomEndpointPath(value)`.
pub fn normalize_custom_endpoint_path(value: &str) -> String {
    let raw = {
        let c = clean_str(value);
        if c.is_empty() { DEFAULT_CUSTOM_ENDPOINT_PATH.to_string() } else { c }
    };
    if raw.len() > 256 || !raw.starts_with('/') || raw.starts_with("//") || raw.contains('\\') {
        return String::new();
    }
    let Some(decoded) = super::group_d_util::decode_uri_component(&raw) else { return String::new() };
    if decoded.contains('\\') || decoded.split('/').any(|s| s == "." || s == "..") {
        return String::new();
    }
    let Ok(base) = Url::parse("https://token-monitor.invalid") else { return String::new() };
    match base.join(&raw) {
        Ok(u) if u.origin() == base.origin() && u.query().is_none() && u.fragment().is_none() => u.path().to_string(),
        _ => String::new(),
    }
}

/// `normalizeCustomJsonPath(value)`.
pub fn normalize_custom_json_path(value: &str) -> String {
    let raw = clean_str(value);
    if raw.is_empty() || raw.len() > 160 {
        return String::new();
    }
    let segments: Vec<&str> = raw.split('.').collect();
    let blocked = ["__proto__", "prototype", "constructor"];
    if segments.len() > 12
        || segments.iter().any(|s| {
            s.is_empty()
                || !s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                || blocked.contains(s)
        })
    {
        return String::new();
    }
    segments.join(".")
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => tm_core::limits::util::parse_js_number(s.trim()),
        _ => None,
    }
}

pub fn normalize_custom_divisor(value: Option<&Value>) -> Option<f64> {
    let v = match value {
        None | Some(Value::Null) => json!(1),
        Some(Value::String(s)) if s.trim().is_empty() => json!(1),
        Some(Value::String(s)) => json!(s.trim()),
        Some(other) => other.clone(),
    };
    finite_number(Some(&v)).filter(|d| *d > 0.0 && *d <= 1e15)
}

fn read_custom_json_path<'a>(payload: &'a Value, path: &str) -> Option<&'a Value> {
    let normalized = normalize_custom_json_path(path);
    if normalized.is_empty() {
        return None;
    }
    normalized.split('.').try_fold(payload, |cur, seg| match cur {
        Value::Object(m) => m.get(seg),
        Value::Array(a) => seg.parse::<usize>().ok().and_then(|i| a.get(i)),
        _ => None,
    })
}

fn normalize_canonical_account_key(value: Option<&Value>) -> String {
    let key = clean_value(value);
    static RE: OnceLock<Regex> = OnceLock::new();
    if RE.get_or_init(|| Regex::new(r"^sha256:[a-f0-9]{64}$").unwrap()).is_match(&key) { key } else { String::new() }
}

fn normalize_sub2api_account_id(value: Option<&Value>) -> String {
    let raw = match value {
        Some(Value::Number(n)) => {
            n.as_u64().filter(|v| *v > 0 && *v <= 9_007_199_254_740_991).map(|v| v.to_string()).unwrap_or_default()
        }
        other => clean_value(other),
    };
    if raw.is_empty() || raw.len() > 20 || !raw.bytes().all(|b| b.is_ascii_digit()) || raw.bytes().all(|b| b == b'0') {
        return String::new();
    }
    raw.trim_start_matches('0').to_string()
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

/// One configured account (`{ name, adapter, baseUrl, ...credentials }`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ThirdPartyAccount {
    pub name: String,
    pub adapter: &'static str,
    pub base_url: String,
    pub enabled: bool,
    pub access_token: String,
    pub user_id: String,
    pub api_key: String,
    pub refresh_token: String,
    pub canonical_account_key: String,
    pub endpoint_path: String,
    pub auth_mode: String,
    pub remaining_path: String,
    pub used_path: String,
    pub total_path: String,
    pub currency: String,
    pub divisor: f64,
}

/// `normalizeThirdPartyProfile(profile)`.
pub fn normalize_profile(profile: &Value) -> Option<ThirdPartyAccount> {
    if !profile.is_object() {
        return None;
    }
    let field = |k: &str| clean_value(profile.get(k));
    let adapter = ADAPTERS.iter().find(|a| **a == field("adapter")).copied()?;
    let base_url = normalize_base_url(
        profile.get("baseUrl").and_then(Value::as_str).unwrap_or(""),
        adapter != CUSTOM_BALANCE_ADAPTER,
    );
    if base_url.is_empty() {
        return None;
    }
    let mut account = ThirdPartyAccount {
        adapter,
        base_url,
        enabled: profile.get("enabled") != Some(&Value::Bool(false)),
        divisor: 1.0,
        ..Default::default()
    };
    match adapter {
        NEWAPI_ACCOUNT_ADAPTER => {
            account.access_token = field("accessToken");
            account.user_id = field("userId");
            (!account.access_token.is_empty()).then_some(account)
        }
        NEWAPI_TOKEN_ADAPTER => {
            account.api_key = field("apiKey");
            (!account.api_key.is_empty()).then_some(account)
        }
        SUB2API_ADAPTER => {
            account.access_token = field("accessToken");
            account.refresh_token = field("refreshToken");
            account.canonical_account_key = normalize_canonical_account_key(profile.get("canonicalAccountKey"));
            (!account.access_token.is_empty()).then_some(account)
        }
        _ => {
            account.api_key = field("apiKey");
            account.endpoint_path = normalize_custom_endpoint_path(&field("endpointPath"));
            let mode = Some(field("authMode")).filter(|m| !m.is_empty()).unwrap_or_else(|| "bearer".into());
            account.auth_mode = if mode == "bearer" || mode == "x-api-key" { mode } else { String::new() };
            account.remaining_path = normalize_custom_json_path(&field("remainingPath"));
            let (used_raw, total_raw) = (field("usedPath"), field("totalPath"));
            account.used_path = if used_raw.is_empty() { String::new() } else { normalize_custom_json_path(&used_raw) };
            account.total_path =
                if total_raw.is_empty() { String::new() } else { normalize_custom_json_path(&total_raw) };
            let currency = {
                let c = profile.get("currency").and_then(Value::as_str).filter(|s| !s.is_empty()).unwrap_or("USD");
                clean_str(c).to_uppercase()
            };
            account.currency = if (3..=8).contains(&currency.len()) && currency.bytes().all(|b| b.is_ascii_uppercase())
            {
                currency
            } else {
                String::new()
            };
            let divisor = normalize_custom_divisor(profile.get("divisor"));
            let ok = !account.api_key.is_empty()
                && !account.endpoint_path.is_empty()
                && !account.auth_mode.is_empty()
                && !account.remaining_path.is_empty()
                && (used_raw.is_empty() || !account.used_path.is_empty())
                && (total_raw.is_empty() || !account.total_path.is_empty())
                && !account.currency.is_empty()
                && divisor.is_some();
            account.divisor = divisor.unwrap_or(1.0);
            ok.then_some(account)
        }
    }
}

fn identity_parts(account: &ThirdPartyAccount) -> Vec<String> {
    let a = account;
    match a.adapter {
        NEWAPI_ACCOUNT_ADAPTER => vec![a.base_url.clone(), a.user_id.clone(), a.access_token.clone()],
        NEWAPI_TOKEN_ADAPTER => vec![a.base_url.clone(), a.api_key.clone()],
        SUB2API_ADAPTER => {
            vec![
                a.base_url.clone(),
                if a.access_token.is_empty() { a.refresh_token.clone() } else { a.access_token.clone() },
            ]
        }
        _ => vec![a.base_url.clone(), a.endpoint_path.clone(), a.auth_mode.clone(), a.api_key.clone()],
    }
}

fn account_identity(account: &ThirdPartyAccount) -> String {
    std::iter::once(account.adapter.to_string()).chain(identity_parts(account)).collect::<Vec<_>>().join("\0")
}

/// `resolvedAccountKey(account, adapter, quotaPayload)`: `(key, canonical)`.
fn resolved_account_key(account: &ThirdPartyAccount, quota: Option<&Value>) -> (String, bool) {
    if account.adapter == SUB2API_ADAPTER {
        let id = normalize_sub2api_account_id(quota.and_then(sub2api_data).and_then(|d| d.get("id")));
        if !id.is_empty() {
            return (hash_key(&[PROVIDER, &[account.adapter, &account.base_url, &id].join("\0")]), true);
        }
    }
    if !account.canonical_account_key.is_empty() {
        return (account.canonical_account_key.clone(), false);
    }
    let identity = if account.adapter == SUB2API_ADAPTER {
        [account.adapter, &account.base_url, &account.name].join("\0")
    } else {
        account_identity(account)
    };
    (hash_key(&[PROVIDER, &identity]), false)
}

/// `thirdPartyAccountKey(name, profile)`.
pub fn third_party_account_key(name: &str, profile: &Value) -> String {
    normalize_profile(profile)
        .map(|a| resolved_account_key(&ThirdPartyAccount { name: name.into(), ..a }, None).0)
        .unwrap_or_default()
}

/// `configuredAccounts(options, deps)`.
pub fn configured_accounts(settings: &Map<String, Value>, env: &Env) -> Vec<ThirdPartyAccount> {
    let mut accounts = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    if let Some(profiles) = settings.get("thirdPartyProfiles").and_then(Value::as_object) {
        for (name, profile) in profiles {
            let name = normalize_named_profile_name(name, &[ENV_ACCOUNT_NAME]);
            let Some(normalized) = normalize_profile(profile).filter(|p| p.enabled) else { continue };
            if name.is_empty() {
                continue;
            }
            let account = ThirdPartyAccount { name, ..normalized };
            let identity = account_identity(&account);
            if seen.contains(&identity) {
                continue;
            }
            seen.push(identity);
            accounts.push(account);
        }
    }
    let e = |k: &str| clean_str(env_get(env, k));
    let base = e("TOKEN_MONITOR_NEWAPI_BASE_URL");
    let access = e("TOKEN_MONITOR_NEWAPI_ACCESS_TOKEN");
    let profile = if !access.is_empty() {
        json!({ "adapter": NEWAPI_ACCOUNT_ADAPTER, "baseUrl": base, "accessToken": access, "userId": e("TOKEN_MONITOR_NEWAPI_USER_ID") })
    } else {
        json!({ "adapter": NEWAPI_TOKEN_ADAPTER, "baseUrl": base, "apiKey": e("TOKEN_MONITOR_NEWAPI_API_KEY") })
    };
    if let Some(env_profile) = normalize_profile(&profile)
        && !seen.contains(&account_identity(&env_profile))
    {
        accounts.push(ThirdPartyAccount { name: ENV_ACCOUNT_NAME.into(), ..env_profile });
    }
    accounts
}

// ---------------------------------------------------------------------------
// Quota mapping
// ---------------------------------------------------------------------------

fn response_data(payload: Option<&Value>) -> Option<&Value> {
    let p = payload?;
    if p.get("code") == Some(&Value::Bool(false)) || p.get("success") == Some(&Value::Bool(false)) {
        return None;
    }
    p.get("data").filter(|d| d.is_object() || d.is_array())
}

fn sub2api_data(payload: &Value) -> Option<&Value> {
    if finite_number(payload.get("code")) != Some(0.0) {
        return None;
    }
    response_data(Some(payload))
}

/// `quotaPerUnit(statusPayload)`.
pub fn quota_per_unit(status: Option<&Value>) -> f64 {
    finite_number(response_data(status).and_then(|d| d.get("quota_per_unit")))
        .filter(|v| *v > 0.0)
        .unwrap_or(DEFAULT_QUOTA_PER_UNIT)
}

fn quota_amount(value: Option<f64>, unit: f64) -> Option<f64> {
    value.map(|v| v.max(0.0) / unit)
}

fn amount_of(value: Option<&Value>, unit: f64) -> Option<f64> {
    quota_amount(finite_number(value), unit)
}

struct QuotaInput<'a> {
    label: &'a str,
    remaining: Option<f64>,
    used: Option<f64>,
    total: Option<f64>,
    unlimited: bool,
    request_count: Option<f64>,
    quota_group: String,
    expires_at: Option<f64>,
}

struct Quota {
    window: Value,
    balance: Map<String, Value>,
    usage_summary: Option<Value>,
}

fn num_or_null(v: Option<f64>) -> Value {
    v.map(|n| json!(n)).unwrap_or(Value::Null)
}

/// `quotaResult(...)`.
fn quota_result(input: QuotaInput<'_>) -> Option<Quota> {
    let remaining = quota_amount(input.remaining, 1.0);
    let used = quota_amount(input.used, 1.0);
    let explicit_total = quota_amount(input.total, 1.0);
    let mut balance = Map::new();
    balance.insert("amount".into(), if input.unlimited { Value::Null } else { num_or_null(remaining) });
    balance.insert("currency".into(), json!("USD"));
    balance.insert("allTimeSpend".into(), num_or_null(used));
    balance.insert(
        "requestCount".into(),
        input.request_count.map(|c| json!(c.trunc().max(0.0) as i64)).unwrap_or(Value::Null),
    );
    balance.insert("quotaGroup".into(), json!(input.quota_group.chars().take(64).collect::<String>()));
    balance.insert(
        "expiresAt".into(),
        input.expires_at.filter(|s| *s > 0.0).map(|s| json!(iso_from_ms((s * 1000.0) as i64))).unwrap_or(Value::Null),
    );
    if input.unlimited {
        return Some(Quota {
            window: json!({ "kind": "billing", "metric": "credits", "label": input.label, "detail": "Unlimited", "showMeter": false }),
            balance,
            usage_summary: None,
        });
    }
    let remaining = remaining?;
    if explicit_total.is_some_and(|t| t < remaining) {
        return None;
    }
    let total = explicit_total.or(used.map(|u| remaining + u));
    let meter_used = used.or(total.map(|t| (t - remaining).max(0.0)));
    let mut window = json!({ "kind": "billing", "metric": "credits", "label": input.label });
    if let Some(u) = meter_used {
        window["used"] = json!(u);
    }
    if let Some(t) = total {
        window["limit"] = json!(t);
    }
    window["remaining"] = json!(remaining);
    if let Some(t) = total {
        let p = if t > 0.0 { (meter_used.unwrap_or(0.0) / t * 100.0).clamp(0.0, 100.0) } else { 100.0 };
        window["usedPercent"] = json!(p);
    }
    window["showMeter"] = json!(total.is_some());
    Some(Quota { window, balance, usage_summary: None })
}

/// `newapiUsageSpend(payload, unit)`: a valid row list sums to a spend.
fn newapi_usage_spend(payload: Option<&Value>, unit: f64) -> Option<f64> {
    let rows = response_data(payload)?.as_array()?;
    let mut quota = 0.0;
    for row in rows {
        let v = finite_number(row.get("quota")).filter(|v| *v >= 0.0)?;
        quota += v;
        if !quota.is_finite() {
            return None;
        }
    }
    Some(quota / unit).filter(|s| s.is_finite())
}

fn newapi_account_quota(data: &Value, unit: f64, usage: Option<&Map<String, Value>>) -> Option<Quota> {
    let raw = finite_number(data.get("quota"));
    let unlimited = data.get("unlimited_quota") == Some(&Value::Bool(true)) || raw == Some(-1.0);
    let mut quota = quota_result(QuotaInput {
        label: "Balance",
        remaining: if unlimited { None } else { quota_amount(raw, unit) },
        used: amount_of(data.get("used_quota"), unit),
        total: None,
        unlimited,
        request_count: finite_number(data.get("request_count")),
        quota_group: clean_value(data.get("group")),
        expires_at: None,
    })?;
    for (key, field) in [("today", "todaySpend"), ("week", "weekSpend"), ("month", "monthSpend")] {
        if let Some(spend) = newapi_usage_spend(usage.and_then(|u| u.get(key)), unit) {
            quota.balance.insert(field.into(), json!(spend));
        }
    }
    Some(quota)
}

fn newapi_token_quota(data: &Value, unit: f64) -> Option<Quota> {
    quota_result(QuotaInput {
        label: "Token quota",
        remaining: amount_of(data.get("total_available"), unit),
        used: amount_of(data.get("total_used"), unit),
        total: None,
        unlimited: data.get("unlimited_quota") == Some(&Value::Bool(true)),
        request_count: None,
        quota_group: String::new(),
        expires_at: finite_number(data.get("expires_at")),
    })
}

fn sub2api_quota(payload: &Value, enrichment: &Map<String, Value>) -> Option<Quota> {
    let data = sub2api_data(payload)?;
    if normalize_sub2api_account_id(data.get("id")).is_empty() {
        return None;
    }
    let balance = finite_number(data.get("balance"))?;
    let mut quota = quota_result(QuotaInput {
        label: "Balance",
        remaining: Some(balance),
        used: None,
        total: None,
        unlimited: false,
        request_count: None,
        quota_group: String::new(),
        expires_at: None,
    })?;
    let month = enrichment.get("month").and_then(sub2api_data);
    let all_time = enrichment.get("allTime").and_then(sub2api_data);
    if let Some(v) = finite_number(month.and_then(|m| m.get("total_actual_cost"))) {
        quota.balance.insert("monthSpend".into(), json!(v));
    }
    if let Some(v) = finite_number(all_time.and_then(|m| m.get("total_actual_cost"))) {
        quota.balance.insert("allTimeSpend".into(), json!(v));
    }
    quota.usage_summary = month.filter(|m| m.is_object()).map(|stats| {
        let g = |k: &str| stats.get(k).cloned().unwrap_or(Value::Null);
        json!({
            "period": "month", "requests": g("total_requests"), "inputTokens": g("total_input_tokens"),
            "outputTokens": g("total_output_tokens"), "cacheReadTokens": g("total_cache_read_tokens"),
            "cacheCreationTokens": g("total_cache_creation_tokens"), "totalTokens": g("total_tokens"),
            "standardCost": g("total_cost"), "actualCost": g("total_actual_cost"), "averageDurationMs": g("average_duration_ms")
        })
    });
    Some(quota)
}

fn custom_quota(payload: &Value, account: &ThirdPartyAccount) -> Option<Quota> {
    if payload.get("success") == Some(&Value::Bool(false)) || payload.get("code") == Some(&Value::Bool(false)) {
        return None;
    }
    let mapped = |path: &str| {
        if path.is_empty() {
            return None;
        }
        finite_number(read_custom_json_path(payload, path)).map(|v| v / account.divisor)
    };
    let remaining = mapped(&account.remaining_path)?;
    let mut quota = quota_result(QuotaInput {
        label: "Balance",
        remaining: Some(remaining),
        used: mapped(&account.used_path),
        total: mapped(&account.total_path),
        unlimited: false,
        request_count: None,
        quota_group: String::new(),
        expires_at: None,
    })?;
    quota.balance.insert("currency".into(), json!(account.currency));
    Some(quota)
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn auth_headers(account: &ThirdPartyAccount) -> Vec<(&'static str, String)> {
    match account.adapter {
        NEWAPI_ACCOUNT_ADAPTER => {
            let mut h = vec![("Authorization", format!("Bearer {}", account.access_token))];
            if !account.user_id.is_empty() {
                h.push(("New-Api-User", account.user_id.clone()));
            }
            h
        }
        NEWAPI_TOKEN_ADAPTER => vec![("Authorization", format!("Bearer {}", account.api_key))],
        SUB2API_ADAPTER => vec![("Authorization", format!("Bearer {}", account.access_token))],
        _ if account.auth_mode == "x-api-key" => vec![("x-api-key", account.api_key.clone())],
        _ => vec![("Authorization", format!("Bearer {}", account.api_key))],
    }
}

fn quota_path(account: &ThirdPartyAccount) -> &str {
    match account.adapter {
        NEWAPI_ACCOUNT_ADAPTER => NEWAPI_ACCOUNT_PATH,
        NEWAPI_TOKEN_ADAPTER => NEWAPI_TOKEN_USAGE_PATH,
        SUB2API_ADAPTER => SUB2API_ME_PATH,
        _ => &account.endpoint_path,
    }
}

/// `upstreamErrorCode`: a stable New API error code from a bounded body.
fn upstream_error_code(response: &crate::http::Response) -> String {
    if response.header("content-length").and_then(|v| v.trim().parse::<u64>().ok()).is_some_and(|n| n > 4096) {
        return String::new();
    }
    let body = &response.body[..response.body.len().min(4096)];
    let Ok(value) = serde_json::from_slice::<Value>(body) else { return String::new() };
    let code = value.get("code").and_then(Value::as_str).unwrap_or("");
    static RE: OnceLock<Regex> = OnceLock::new();
    if RE.get_or_init(|| Regex::new(r"^[A-Z][A-Z0-9_]{0,63}$").unwrap()).is_match(code) {
        code.to_string()
    } else {
        String::new()
    }
}

/// `requestJson(url, options, deps)` (`redirect: 'error'`).
fn request_json(
    ctx: &ProbeContext,
    url: &str,
    headers: &[(&'static str, String)],
    timeout_ms: Option<u64>,
) -> Result<Value, ProbeError> {
    let mut request = Request::get(url).header("Accept", "application/json").error_on_redirect();
    for (k, v) in headers {
        request = request.header(*k, v.clone());
    }
    if let Some(ms) = timeout_ms {
        request = request.timeout_ms(ms);
    }
    let response = ctx.http.send(request)?;
    if !response.ok() {
        let mut error = ProbeError::new(
            status_for_http(response.status),
            format!("Third-party API request failed ({})", response.status),
        )
        .with_http_status(response.status);
        let code = upstream_error_code(&response);
        if !code.is_empty() {
            error.code = code;
        }
        return Err(error);
    }
    response.json()
}

fn usage_path(start_ms: i64, end_ms: i64) -> String {
    let start = start_ms.div_euclid(1000);
    let end = start.max(end_ms.div_euclid(1000));
    format!("{NEWAPI_DATA_PATH}?start_timestamp={start}&end_timestamp={end}&default_time=day")
}

/// The device's IANA zone (`Intl.DateTimeFormat().resolvedOptions()`).
fn resolved_time_zone(env: &Env) -> String {
    let tz = env_get(env, "TZ").trim().trim_start_matches(':').to_string();
    let zone = if !tz.is_empty() && tz.contains('/') {
        tz
    } else {
        std::fs::read_link("/etc/localtime")
            .ok()
            .and_then(|p| p.to_string_lossy().split("zoneinfo/").nth(1).map(str::to_string))
            .unwrap_or_default()
    };
    if zone.len() > 128 || !zone.bytes().all(|b| b.is_ascii_alphanumeric() || b"/_+-".contains(&b)) {
        String::new()
    } else {
        zone
    }
}

fn enrichment_requests(
    account: &ThirdPartyAccount,
    ctx: &ProbeContext,
    now: i64,
) -> Vec<(&'static str, String, Option<u64>)> {
    match account.adapter {
        NEWAPI_ACCOUNT_ADAPTER => [
            ("today", start_of_local_day(now)),
            ("week", start_of_local_week(now)),
            ("month", start_of_local_month(now)),
        ]
        .into_iter()
        .filter(|(_, start)| start % 3_600_000 == 0)
        .map(|(key, start)| (key, usage_path(start, now), Some(NEWAPI_ENRICHMENT_DEADLINE_MS)))
        .collect(),
        SUB2API_ADAPTER => {
            let zone = resolved_time_zone(&ctx.env);
            let tz = if zone.is_empty() { String::new() } else { format!("&timezone={}", encode_uri_component(&zone)) };
            vec![
                ("month", format!("{SUB2API_USAGE_STATS_PATH}{tz}"), None),
                ("allTime", SUB2API_DASHBOARD_STATS_PATH.to_string(), None),
            ]
        }
        _ => Vec::new(),
    }
}

/// Sub2API `renewCredentials`: one refresh-token exchange (single-use).
fn renew_sub2api(account: &ThirdPartyAccount, ctx: &ProbeContext) -> Result<(String, String), ProbeError> {
    let request = Request::post(format!("{}{SUB2API_REFRESH_PATH}", account.base_url))
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .json_body(&json!({ "refresh_token": account.refresh_token }))
        .error_on_redirect();
    let response = ctx.http.send(request)?;
    if !response.ok() {
        return Err(ProbeError::new(
            status_for_http(response.status),
            format!("Third-party API request failed ({})", response.status),
        )
        .with_http_status(response.status));
    }
    let payload = response.json()?;
    let data = sub2api_data(&payload);
    let access = clean_value(data.and_then(|d| d.get("access_token")));
    let refresh = clean_value(data.and_then(|d| d.get("refresh_token")));
    if access.is_empty() || refresh.is_empty() {
        return Err(ProbeError::unauthorized("Sub2API token refresh returned no usable credentials"));
    }
    Ok((access, refresh))
}

/// `fetchQuotaWithRenewal`: a Sub2API 401 spends the single-use refresh
/// token only when the renewal can be persisted, and the new pair must be
/// stored before the quota is retried with it.
fn fetch_quota_with_renewal(
    account: &ThirdPartyAccount,
    ctx: &ProbeContext,
) -> Result<(Value, Option<ThirdPartyAccount>), ProbeError> {
    let attempt =
        |a: &ThirdPartyAccount| request_json(ctx, &format!("{}{}", a.base_url, quota_path(a)), &auth_headers(a), None);
    let error = match attempt(account) {
        Ok(payload) => return Ok((payload, None)),
        Err(error) => error,
    };
    let renewable = account.adapter == SUB2API_ADAPTER
        && error.http_status == Some(401)
        && !account.refresh_token.is_empty()
        && ctx.can_persist_renewals();
    if !renewable {
        return Err(error);
    }
    let (access, refresh) = renew_sub2api(account, ctx)?;
    let renewal = CredentialRenewal {
        provider: PROVIDER.into(),
        field: "thirdPartyProfiles".into(),
        account_id: None,
        previous: Secret::new(
            json!({ "accessToken": account.access_token, "refreshToken": account.refresh_token }).to_string(),
        ),
        value: Secret::new(json!({ "accessToken": access, "refreshToken": refresh }).to_string()),
        context: json!({ "adapter": account.adapter, "accountName": account.name, "baseUrl": account.base_url }),
    };
    if !ctx.renew_credential(&renewal) {
        return Err(ProbeError::unavailable("Sub2API renewed credentials could not be persisted")
            .with_code("credentialPersistenceFailed"));
    }
    let renewed = ThirdPartyAccount { access_token: access, refresh_token: refresh, ..account.clone() };
    Ok((attempt(&renewed)?, Some(renewed)))
}

/// `persistThirdPartyCredentialsRenewal` against a stored profile map:
/// the named profile of the same adapter still holding the renewed pair
/// takes the new pair; `None` when anything changed meanwhile.
pub fn apply_third_party_renewal(profiles: &Value, renewal: &CredentialRenewal) -> Option<Value> {
    let name = renewal.context.get("accountName").and_then(Value::as_str).unwrap_or("").trim();
    let adapter = renewal.context.get("adapter").and_then(Value::as_str).unwrap_or("");
    let profile = profiles.get(name).filter(|_| !name.is_empty())?;
    if profile.get("adapter").and_then(Value::as_str) != Some(adapter) {
        return None;
    }
    let previous: Value = serde_json::from_str(renewal.previous.expose()).ok()?;
    let next: Value = serde_json::from_str(renewal.value.expose()).ok()?;
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    if text(profile, "accessToken") != text(&previous, "accessToken")
        || text(profile, "refreshToken") != text(&previous, "refreshToken")
    {
        return None;
    }
    let mut updated = profile.clone();
    updated["accessToken"] = next["accessToken"].clone();
    updated["refreshToken"] = next["refreshToken"].clone();
    normalize_profile(&updated)?;
    let mut out = profiles.clone();
    out[name] = updated;
    Some(out)
}

/// `fetchThirdPartyAccount(account, deps)`.
pub fn fetch_third_party_account(account: &ThirdPartyAccount, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    fetch_account(account, ctx, false, &mut None)
}

/// The save-time check `accountService.saveProfile` runs
/// (`surfaceAccessTokenErrors: true`, `onEnrichmentAccessTokenError`): a
/// recognised token refusal of the quota request is returned as the error
/// (`ACCESS_TOKEN_*` code), and the first access-token refusal of an
/// optional enrichment request is reported beside the row.
pub fn probe_third_party_account(
    account: &ThirdPartyAccount,
    ctx: &ProbeContext,
) -> (Result<Value, ProbeError>, Option<String>) {
    let mut enrichment_error = None;
    let result = fetch_account(account, ctx, true, &mut enrichment_error);
    (result, enrichment_error)
}

/// `isAccessTokenError`.
fn is_access_token_error(error: &ProbeError) -> bool {
    error.code.starts_with("ACCESS_TOKEN_")
}

fn fetch_account(
    account: &ThirdPartyAccount,
    ctx: &ProbeContext,
    surface_access_token_errors: bool,
    enrichment_access_token_error: &mut Option<String>,
) -> Result<Value, ProbeError> {
    ctx.cancel.check()?;
    let now = now_ms();
    let updated_at = iso_from_ms(now);
    let quota_payload = fetch_quota_with_renewal(account, ctx);
    let (fallback_key, _) = resolved_account_key(account, None);
    let common = |status: &str| {
        json!({
            "provider": PROVIDER, "adapterId": account.adapter, "accountKey": fallback_key, "accountName": account.name,
            "accountLabel": account.name, "source": "api", "updatedAt": updated_at, "status": status, "windows": []
        })
    };
    let (payload, renewed) = match quota_payload {
        Ok(p) => p,
        Err(e) if e.is_abort() => return Err(e),
        Err(e) if surface_access_token_errors && is_access_token_error(&e) => return Err(e),
        Err(e) => return Ok(common(e.provider_status().as_str())),
    };
    // Enrichment and identity use the pair that answered.
    let account = renewed.as_ref().unwrap_or(account);
    let headers = auth_headers(account);
    let is_newapi = account.adapter == NEWAPI_ACCOUNT_ADAPTER || account.adapter == NEWAPI_TOKEN_ADAPTER;
    let status_payload = if is_newapi {
        match request_json(ctx, &format!("{}{NEWAPI_STATUS_PATH}", account.base_url), &[], None) {
            Ok(v) => Some(v),
            Err(e) if e.is_abort() => return Err(e),
            Err(_) => return Ok(common("unavailable")),
        }
    } else {
        None
    };
    let mut enrichment = Map::new();
    for (key, path, timeout) in enrichment_requests(account, ctx, now) {
        match request_json(ctx, &format!("{}{path}", account.base_url), &headers, timeout) {
            Ok(v) => {
                enrichment.insert(key.into(), v);
            }
            Err(e) if e.is_abort() => return Err(e),
            Err(e) => {
                if is_access_token_error(&e) && enrichment_access_token_error.is_none() {
                    *enrichment_access_token_error = Some(e.code.clone());
                }
            }
        }
    }
    ctx.cancel.check()?;
    let unit = if is_newapi { quota_per_unit(status_payload.as_ref()) } else { 1.0 };
    let quota = match account.adapter {
        NEWAPI_ACCOUNT_ADAPTER => {
            let export_disabled = response_data(status_payload.as_ref()).and_then(|d| d.get("enable_data_export"))
                == Some(&Value::Bool(false));
            response_data(Some(&payload))
                .and_then(|d| newapi_account_quota(d, unit, (!export_disabled).then_some(&enrichment)))
        }
        NEWAPI_TOKEN_ADAPTER => response_data(Some(&payload)).and_then(|d| newapi_token_quota(d, unit)),
        SUB2API_ADAPTER => sub2api_quota(&payload, &enrichment),
        _ => custom_quota(&payload, account),
    };
    let Some(quota) = quota else { return Ok(common("unavailable")) };
    let (account_key, _) = resolved_account_key(account, Some(&payload));
    let mut row = common("ok");
    row["accountKey"] = json!(account_key);
    row["planLabel"] = json!(match account.adapter {
        NEWAPI_TOKEN_ADAPTER => "API key",
        CUSTOM_BALANCE_ADAPTER => "Custom",
        _ => "Account",
    });
    row["windows"] = json!([quota.window]);
    row["balance"] = Value::Object(quota.balance);
    if let Some(summary) = quota.usage_summary {
        row["usageSummary"] = summary;
    }
    Ok(row)
}

/// `fetchThirdPartyLimits(options, deps)`.
pub fn fetch_third_party_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
    let mut accounts = configured_accounts(&options.settings, &ctx.env);
    if let Some(scope) = options.refresh_scope.as_ref().filter(|s| s.provider == PROVIDER) {
        let name =
            if scope.account_name.trim().is_empty() { scope.account_label.trim() } else { scope.account_name.trim() };
        accounts.retain(|a| !name.is_empty() && a.name == name);
    }
    if accounts.is_empty() {
        return Ok(vec![
            json!({ "provider": PROVIDER, "source": "api", "status": "notConfigured", "updatedAt": iso_from_ms(now_ms()), "windows": [] }),
        ]);
    }
    accounts.iter().map(|a| fetch_third_party_account(a, ctx)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;

    fn opts(profiles: Value) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("thirdPartyProfiles".into(), profiles);
        o
    }

    #[test]
    fn normalizers() {
        assert_eq!(normalize_base_url("https://api.example.com/v1/", true), "https://api.example.com");
        assert_eq!(normalize_base_url("https://api.example.com/relay/v1", true), "https://api.example.com/relay");
        assert_eq!(normalize_base_url("https://relay.example/v1", false), "https://relay.example/v1");
        assert_eq!(normalize_base_url("https://u:p@x.test", true), "");
        assert_eq!(normalize_base_url("ftp://x.test", true), "");
        assert_eq!(normalize_base_url("https://x.test/?a=1", true), "");
        assert_eq!(normalize_custom_endpoint_path(""), "/user/balance");
        assert_eq!(normalize_custom_endpoint_path("/a/../b"), "");
        assert_eq!(normalize_custom_endpoint_path("//evil"), "");
        assert_eq!(normalize_custom_json_path("data.__proto__"), "");
        assert_eq!(normalize_custom_json_path("data.remaining_cents"), "data.remaining_cents");
        assert_eq!(quota_per_unit(Some(&json!({ "data": { "quota_per_unit": 0 } }))), DEFAULT_QUOTA_PER_UNIT);
        assert_eq!(normalize_named_profile_name("environment", &[ENV_ACCOUNT_NAME]), "");
        assert_eq!(normalize_named_profile_name("工作 账户", &[ENV_ACCOUNT_NAME]), "工作 账户");
        let env: Env = [
            ("TOKEN_MONITOR_NEWAPI_BASE_URL".to_string(), "https://n.test".to_string()),
            ("TOKEN_MONITOR_NEWAPI_API_KEY".to_string(), "k".to_string()),
        ]
        .into();
        let accounts = configured_accounts(&Map::new(), &env);
        assert_eq!((accounts[0].name.as_str(), accounts[0].adapter), ("environment", NEWAPI_TOKEN_ADAPTER));
    }

    #[test]
    fn newapi_account_balance_and_spend() {
        let fx = FixtureTransport::new();
        fx.respond_json(
            "https://api.example.com/api/user/self",
            200,
            &json!({ "success": true, "data": {
            "group": "default", "quota": 25_000_000, "used_quota": 5_000_000, "request_count": 12_345 } }),
        );
        fx.respond_json(
            "https://api.example.com/api/status",
            200,
            &json!({ "success": true, "data": { "quota_per_unit": 500000 } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        let profiles = json!({ "production": { "adapter": NEWAPI_ACCOUNT_ADAPTER,
            "baseUrl": "https://api.example.com/v1", "accessToken": "system-access", "userId": "42" } });
        // Every dashboard request answers an empty (real zero) range.
        let accounts = configured_accounts(&opts(profiles.clone()).settings, &Env::new());
        for (_, path, _) in enrichment_requests(&accounts[0], &ctx, now_ms()) {
            fx.respond_json(&format!("https://api.example.com{path}"), 200, &json!({ "success": true, "data": [] }));
        }
        let rows = fetch_third_party_limits(&opts(profiles), &ctx).unwrap();
        let row = &rows[0];
        assert_eq!(
            (row["status"].as_str(), row["planLabel"].as_str(), row["accountName"].as_str()),
            (Some("ok"), Some("Account"), Some("production"))
        );
        assert_eq!(
            (row["balance"]["amount"].as_f64(), row["balance"]["allTimeSpend"].as_f64()),
            (Some(50.0), Some(10.0))
        );
        assert_eq!(
            (row["balance"]["requestCount"].as_i64(), row["balance"]["quotaGroup"].as_str()),
            (Some(12345), Some("default"))
        );
        let w = &row["windows"][0];
        assert_eq!(
            (w["used"].as_f64(), w["limit"].as_f64(), w["remaining"].as_f64()),
            (Some(10.0), Some(60.0), Some(50.0))
        );
        assert!((w["usedPercent"].as_f64().unwrap() - 16.666666666666664).abs() < 1e-9);
        let public = row.to_string();
        assert!(!public.contains("system-access") && !public.contains("api.example.com") && !public.contains("\"42\""));
        let reqs = fx.requests.lock().unwrap();
        let me = reqs.iter().find(|r| r.url == "https://api.example.com/api/user/self").unwrap();
        assert!(me.headers.iter().any(|(k, v)| k == "New-Api-User" && v == "42"));
        if !reqs.iter().any(|r| r.url.contains("/api/data/self")) {
            // Local midnight not aligned with a UTC hour: periods stay unknown.
            assert!(row["balance"].get("todaySpend").is_none());
        } else {
            assert_eq!(row["balance"]["todaySpend"], 0.0);
        }
        let normalized = tm_core::limits::normalize_limit_provider(row).unwrap();
        assert_eq!(normalized.provider, "thirdparty");
    }

    #[test]
    fn custom_adapter_and_status_failures() {
        let fx = FixtureTransport::new();
        fx.respond_json(
            "https://relay.example/v1/billing/balance",
            200,
            &json!({ "data": { "remaining_cents": 1250, "used_cents": 750, "total_cents": 2000 } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        let rows = fetch_third_party_limits(&opts(json!({ "relay": { "adapter": "custom", "baseUrl": "https://relay.example/v1",
            "apiKey": "relay-key", "endpointPath": "/billing/balance", "authMode": "x-api-key", "remainingPath": "data.remaining_cents",
            "usedPath": "data.used_cents", "totalPath": "data.total_cents", "currency": "HKD", "divisor": 100 } })), &ctx).unwrap();
        let row = &rows[0];
        assert_eq!(
            (row["planLabel"].as_str(), row["balance"]["amount"].as_f64(), row["balance"]["currency"].as_str()),
            (Some("Custom"), Some(12.5), Some("HKD"))
        );
        assert_eq!((row["windows"][0]["limit"].as_f64(), row["windows"][0]["used"].as_f64()), (Some(20.0), Some(7.5)));
        let reqs = fx.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].headers.iter().any(|(k, v)| k == "x-api-key" && v == "relay-key"));
        assert!(!reqs[0].headers.iter().any(|(k, _)| k == "Authorization"));
        assert!(!row.to_string().contains("relay-key") && !row.to_string().contains("relay.example"));
        drop(reqs);
        // A failed status request fails closed; a 401 body code is kept.
        let fx = FixtureTransport::new();
        fx.respond_json(
            "https://n.test/api/usage/token/",
            200,
            &json!({ "data": { "total_available": 1000000, "total_used": 0 } }),
        );
        fx.respond_json("https://n.test/api/status", 500, &json!({}));
        let ctx = ProbeContext::for_test(Env::new(), fx);
        let profile = json!({ "t": { "adapter": NEWAPI_TOKEN_ADAPTER, "baseUrl": "https://n.test", "apiKey": "k" } });
        assert_eq!(fetch_third_party_limits(&opts(profile.clone()), &ctx).unwrap()[0]["status"], "unavailable");
        let fx = FixtureTransport::new();
        fx.respond(
            "https://n.test/api/usage/token/",
            Ok(Response::new(401, vec![], br#"{"code":"ACCESS_TOKEN_LEGACY_RETIRED"}"#.to_vec())),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx);
        assert_eq!(fetch_third_party_limits(&opts(profile), &ctx).unwrap()[0]["status"], "unauthorized");
    }

    #[test]
    fn sub2api_canonical_identity_and_enrichment() {
        let fx = FixtureTransport::new();
        fx.respond_json(
            "https://s.test/api/v1/auth/me",
            200,
            &json!({ "code": 0, "data": { "id": 7, "balance": "12.5" } }),
        );
        fx.respond_json(
            "https://s.test/api/v1/usage/dashboard/stats",
            200,
            &json!({ "code": 0, "data": { "total_actual_cost": 40 } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        let rows = fetch_third_party_limits(
            &opts(json!({ "s": { "adapter": "sub2api", "baseUrl": "https://s.test", "accessToken": "a" } })),
            &ctx,
        )
        .unwrap();
        let row = &rows[0];
        assert_eq!(row["status"], "ok");
        assert_eq!(row["accountKey"], hash_key(&[PROVIDER, &["sub2api", "https://s.test", "7"].join("\0")]));
        assert_eq!(
            (row["balance"]["amount"].as_f64(), row["balance"]["allTimeSpend"].as_f64()),
            (Some(12.5), Some(40.0))
        );
        assert!(
            fx.requests
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.url.starts_with("https://s.test/api/v1/usage/stats?period=month"))
        );
        assert_eq!(fetch_third_party_limits(&ProbeOptions::default(), &ctx).unwrap()[0]["status"], "notConfigured");
    }

    #[test]
    fn sub2api_renewal_requires_durable_persistence() {
        let profiles = json!({ "s": { "adapter": "sub2api", "baseUrl": "https://s.test", "accessToken": "old-a", "refreshToken": "old-r" } });
        let me = "https://s.test/api/v1/auth/me";
        let refresh = "https://s.test/api/v1/auth/refresh";
        let fixture = || {
            let fx = FixtureTransport::new();
            fx.respond(me, Ok(Response::new(401, vec![], b"{}".to_vec())));
            fx.respond_json(me, 200, &json!({ "code": 0, "data": { "id": 7, "balance": "1" } }));
            fx.respond_json(
                refresh,
                200,
                &json!({ "code": 0, "data": { "access_token": "new-a", "refresh_token": "new-r" } }),
            );
            fx
        };
        // Without a persistence hook a 401 stays terminal and nothing is spent.
        let fx = fixture();
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        assert_eq!(fetch_third_party_limits(&opts(profiles.clone()), &ctx).unwrap()[0]["status"], "unauthorized");
        assert!(fx.requests.lock().unwrap().iter().all(|r| r.url != refresh));
        // A refused persistence fails the account instead of using the pair.
        let mut ctx = ProbeContext::for_test(Env::new(), fixture());
        ctx.on_credential_renewed = Some(Arc::new(|_: &CredentialRenewal| false));
        assert_eq!(fetch_third_party_limits(&opts(profiles.clone()), &ctx).unwrap()[0]["status"], "unavailable");
        // A stored pair is swapped and the quota retried with it.
        let fx = fixture();
        let stored = Arc::new(std::sync::Mutex::new(profiles.clone()));
        let sink = stored.clone();
        let mut ctx = ProbeContext::for_test(Env::new(), fx.clone());
        ctx.on_credential_renewed = Some(Arc::new(move |r: &CredentialRenewal| {
            let mut guard = sink.lock().unwrap();
            match apply_third_party_renewal(&guard, r) {
                Some(next) => {
                    *guard = next;
                    true
                }
                None => false,
            }
        }));
        let rows = fetch_third_party_limits(&opts(profiles), &ctx).unwrap();
        assert_eq!(rows[0]["status"], "ok");
        assert_eq!(stored.lock().unwrap()["s"]["accessToken"], "new-a");
        let reqs = fx.requests.lock().unwrap();
        let refresh_req = reqs.iter().find(|r| r.url == refresh).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(refresh_req.body.as_ref().unwrap()).unwrap(),
            json!({ "refresh_token": "old-r" })
        );
        assert!(reqs.iter().rfind(|r| r.url == me).unwrap().headers.iter().any(|(_, v)| v == "Bearer new-a"));
        // A pair changed meanwhile is not overwritten.
        let changed = json!({ "s": { "adapter": "sub2api", "baseUrl": "https://s.test", "accessToken": "pasted", "refreshToken": "x" } });
        let renewal = CredentialRenewal {
            provider: PROVIDER.into(),
            field: "thirdPartyProfiles".into(),
            account_id: None,
            previous: Secret::new(json!({ "accessToken": "old-a", "refreshToken": "old-r" }).to_string()),
            value: Secret::new(json!({ "accessToken": "n", "refreshToken": "n" }).to_string()),
            context: json!({ "adapter": "sub2api", "accountName": "s" }),
        };
        assert!(apply_third_party_renewal(&changed, &renewal).is_none());
    }

    #[test]
    fn unlimited_quota_never_invents_a_balance() {
        let q = newapi_account_quota(&json!({ "quota": -1, "used_quota": 100 }), 1.0, None).unwrap();
        assert_eq!((q.window["detail"].as_str(), q.balance["amount"].is_null()), (Some("Unlimited"), true));
    }
}
