//! MiniMax limits (upstream `src/shared/providers/minimax/{account,limits,
//! cliProcess}.js`).
//!
//! Two complementary lanes: Token Plan / pay-as-you-go API keys (named
//! profiles, owner slots, the legacy key or `MINIMAX_CODING_API_KEY`) with
//! Auto region recovery, and the local MiniMax Code login (official
//! `mcode` file store, read without renewal; an expired login is renewed
//! only by running the installed CLI, exactly as upstream does).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, number_or_null, sha256_hex, text};

use super::group_d_util::{
    base64url_encode, clean_secret, clean_value, env_get, hex_bytes, jnum, local_day_key, normalize_named_profile_name,
    setting_raw, start_of_local_month, start_of_local_week, status_error,
};
use super::helpers::{self, ProcessSpec, env_value, run_process, unique_strings};
use crate::Env;
use crate::account_slots::owner_slot_accounts;
use crate::accounts::{
    AccountDeclaration, AccountField, AccountSource, FieldKind, FormField, SourceKind, SourceRelation,
};
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::probe::CancelToken;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions, ProviderRuntimeState};

const MINIMAX_KEY_NAMES: &[&str] = &["MINIMAX_CODING_API_KEY"];
pub const MINIMAX_REMAINS_URL_CN: &str = "https://api.minimaxi.com/v1/api/openplatform/coding_plan/remains";
pub const MINIMAX_REMAINS_URL_EN: &str = "https://api.minimax.io/v1/api/openplatform/coding_plan/remains";
pub const MINIMAX_TOKEN_PLAN_REMAINS_URL_CN: &str = "https://api.minimaxi.com/v1/token_plan/remains";
pub const MINIMAX_TOKEN_PLAN_REMAINS_URL_EN: &str = "https://api.minimax.io/v1/token_plan/remains";
pub const MINIMAX_BALANCE_URL_CN: &str = "https://api.minimaxi.com/account/query_balance";
pub const MINIMAX_BALANCE_URL_EN: &str = "https://api.minimax.io/account/query_balance";
pub const MINIMAX_CODE_MEMBERSHIP_URL_CN: &str = "https://agent.minimax.cn/matrix/api/v1/commerce/get_membership_info";
pub const MINIMAX_CODE_MEMBERSHIP_URL_INTL: &str =
    "https://agent.minimax.io/matrix/api/v1/commerce/get_membership_info";
pub const MINIMAX_CODE_PLAN_REMAINS_URL_CN: &str =
    "https://www.minimaxi.com/backend/account/token_plan/remains_percent";
pub const MINIMAX_CODE_PLAN_REMAINS_URL_INTL: &str =
    "https://platform.minimax.io/backend/account/token_plan/remains_percent";
const CODE_GROUP_STATE_KEY: &str = "minimax.code.group";
const CODE_PLAN_NAME_STATE_KEY: &str = "minimax.code.plan-name";
const CODE_PLAN_NAME_TTL_MS: i64 = 60 * 60_000;
const SPEND_STATE_KEY: &str = "minimax.api-spend";
const AFFILIATION_FAILURE_STATE_KEY: &str = "minimax.code.affiliation-failure";
pub const REGION_MEMORY_STATE_KEY: &str = "minimax.last-good-region";
const OPTIONAL_TIMEOUT_MS: u64 = 4_000;
const OPTIONAL_CACHE_TTL_MS: i64 = 5 * 60_000;
const FETCH_TIMEOUT_MS: u64 = 12_000;
const REGIONS: [&str; 2] = ["en", "cn"];

/// The MiniMax provider.
#[derive(Default)]
pub struct MinimaxLimits;

impl MinimaxLimits {
    pub fn new() -> Self {
        MinimaxLimits
    }
}

fn resolve_token(env: &Env) -> String {
    minimax_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "minimax",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Complement,
                    products: &["api"],
                },
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Complement,
                    products: &["mcode"],
                },
            ],
        );
        let profiles = AccountField { kind: FieldKind::Profiles, ..AccountField::credential("minimaxApiProfiles") };
        let mut region = AccountField::setting("minimaxApiRegion").env_fallback(&[
            "TOKEN_MONITOR_MINIMAX_API_REGION",
            "MINIMAX_API_REGION",
            "MINIMAX_API_HOST",
        ]);
        region.config_default = "auto";
        let mut billing = AccountField::setting("minimaxBillingMode");
        billing.config_default = "token-plan";
        decl.fields = vec![profiles, AccountField::credential("minimaxApiKey").resolve(resolve_token), region, billing];
        decl.form_fields = vec![
            FormField { key: "minimaxApiKey", required: true, secret: true },
            FormField { key: "minimaxBillingMode", required: false, secret: false },
            FormField { key: "minimaxApiRegion", required: false, secret: false },
        ];
        decl.account_credential_keys = vec!["minimaxApiKey"];
        decl.status_credential = Some("minimaxApiKey");
        decl.account_slots = true;
        decl.account_slot_owner = true;
        decl.environment_when_saved = false;
        decl.account_refresh = true;
        decl
    })
}

impl LimitsProvider for MinimaxLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_minimax_limits(options, ctx, false)
    }

    fn probe_jobs(&self, options: &ProbeOptions, env: &Env) -> Option<usize> {
        Some(configured_minimax_accounts(&options.settings, env).len() + 1)
    }
}

// ---------------------------------------------------------------------------
// Accounts and settings
// ---------------------------------------------------------------------------

/// `minimaxToken(env, explicitKey)`.
pub fn minimax_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    MINIMAX_KEY_NAMES.iter().map(|n| clean_secret(env_get(env, n))).find(|v| !v.is_empty()).unwrap_or_default()
}

/// `minimaxRegion(options, env)`: `cn`, `intl` or `auto`.
pub fn minimax_region(region: &str, host: &str, env: &Env) -> &'static str {
    let raw = [
        region,
        host,
        env_get(env, "TOKEN_MONITOR_MINIMAX_API_REGION"),
        env_get(env, "MINIMAX_API_REGION"),
        env_get(env, "MINIMAX_API_HOST"),
    ]
    .into_iter()
    .find(|v| !v.is_empty())
    .unwrap_or("")
    .trim()
    .to_lowercase();
    match raw.as_str() {
        "cn" | "minimaxi.com" | "api.minimaxi.com" => "cn",
        "intl" | "en" | "global" | "international" | "minimax.io" | "api.minimax.io" => "intl",
        _ => "auto",
    }
}

/// `normalizeMinimaxRegionSetting`: empty stays empty (no user pin).
pub fn normalize_region_setting(value: &str) -> String {
    if value.trim().is_empty() { String::new() } else { minimax_region(value, "", &Env::new()).to_string() }
}

/// `normalizeMinimaxBillingMode`.
pub fn normalize_billing_mode(value: &str) -> &'static str {
    if value.trim().eq_ignore_ascii_case("api") { "api" } else { "token-plan" }
}

/// One configured API account (`configuredMinimaxAccounts` entry).
#[derive(Debug, Clone, PartialEq)]
pub struct MinimaxAccount {
    pub name: String,
    pub api_key: String,
    pub enabled: bool,
    pub billing_mode: &'static str,
    pub api_region: String,
}

fn str_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.clone(),
        _ => String::new(),
    }
}

/// `minimaxApiProfiles(options)`: named profiles, owner slots, then the
/// legacy key (never migrated).
pub fn minimax_api_profiles(settings: &Map<String, Value>) -> Vec<MinimaxAccount> {
    let mut out: Vec<MinimaxAccount> = Vec::new();
    let put = |out: &mut Vec<MinimaxAccount>, account: MinimaxAccount| match out
        .iter_mut()
        .find(|a| a.name == account.name)
    {
        Some(existing) => *existing = account,
        None => out.push(account),
    };
    if let Some(profiles) = settings.get("minimaxApiProfiles").and_then(Value::as_object) {
        for (raw_name, value) in profiles {
            let name = normalize_named_profile_name(raw_name, &["environment"]);
            let api_key = minimax_token(&Env::new(), &str_of(value.get("apiKey")));
            if name.is_empty() || api_key.is_empty() {
                continue;
            }
            put(
                &mut out,
                MinimaxAccount {
                    name,
                    api_key,
                    enabled: value.get("enabled") != Some(&Value::Bool(false)),
                    billing_mode: normalize_billing_mode(&str_of(value.get("billingMode"))),
                    api_region: normalize_region_setting(&str_of(value.get("apiRegion"))),
                },
            );
        }
    }
    for account in owner_slot_accounts(settings, "minimax") {
        put(
            &mut out,
            MinimaxAccount {
                name: text(account.get("id")),
                api_key: minimax_token(&Env::new(), &str_of(account.get("credentials"))),
                enabled: account.get("enabled") != Some(&Value::Bool(false)),
                billing_mode: normalize_billing_mode(&str_of(account.get("billingMode"))),
                api_region: normalize_region_setting(&str_of(account.get("apiRegion"))),
            },
        );
    }
    let legacy = minimax_token(&Env::new(), &setting_raw(settings, "minimaxApiKey"));
    if !legacy.is_empty() && !out.iter().any(|p| p.api_key == legacy) {
        let mut name = "default".to_string();
        let mut suffix = 2;
        while out.iter().any(|p| p.name == name) {
            name = format!("default-{suffix}");
            suffix += 1;
        }
        let region = {
            let r = setting_raw(settings, "minimaxApiRegion");
            if r.is_empty() { setting_raw(settings, "minimaxApiHost") } else { r }
        };
        out.push(MinimaxAccount {
            name,
            api_key: legacy,
            enabled: true,
            billing_mode: normalize_billing_mode(&setting_raw(settings, "minimaxBillingMode")),
            api_region: normalize_region_setting(&region),
        });
    }
    out
}

/// `configuredMinimaxAccounts(options, deps)`: enabled stored accounts, or
/// the environment key when nothing is stored.
pub fn configured_minimax_accounts(settings: &Map<String, Value>, env: &Env) -> Vec<MinimaxAccount> {
    let mut seen: Vec<String> = Vec::new();
    let mut accounts = Vec::new();
    for profile in minimax_api_profiles(settings) {
        if profile.api_key.is_empty() || seen.contains(&profile.api_key) {
            continue;
        }
        seen.push(profile.api_key.clone());
        if profile.enabled {
            accounts.push(profile);
        }
    }
    let env_key = minimax_token(env, "");
    if seen.is_empty() && owner_slot_accounts(settings, "minimax").is_empty() && !env_key.is_empty() {
        let region = {
            let r = setting_raw(settings, "minimaxApiRegion");
            if r.is_empty() { setting_raw(settings, "minimaxApiHost") } else { r }
        };
        accounts.push(MinimaxAccount {
            name: "environment".into(),
            api_key: env_key,
            enabled: true,
            billing_mode: normalize_billing_mode(&setting_raw(settings, "minimaxBillingMode")),
            api_region: normalize_region_setting(&region),
        });
    }
    accounts
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn millis_to_iso(value: Option<&Value>) -> Option<String> {
    let ms = number_or_null(value)?;
    let ms = if ms < 1_000_000_000_000.0 { ms * 1000.0 } else { ms };
    Some(iso_from_ms(ms as i64)).filter(|s| !s.is_empty())
}

fn read_rows(body: &Value) -> Option<&Vec<Value>> {
    body.pointer("/data/model_remains")
        .and_then(Value::as_array)
        .or_else(|| body.get("model_remains").and_then(Value::as_array))
}

const TIERS: [(&str, &str, &str, &str, i64); 2] = [
    ("current_interval", "session", "5h", "end_time", 300),
    ("current_weekly", "weekly", "Weekly", "weekly_end_time", 10080),
];

/// `parseMinimaxTiers(body)`: the Token Plan general bucket.
pub fn parse_minimax_tiers(body: &Value) -> Vec<Value> {
    let Some(item) = read_rows(body)
        .and_then(|rows| rows.iter().find(|r| r.get("model_name").and_then(Value::as_str) == Some("general")))
    else {
        return Vec::new();
    };
    let mut windows = Vec::new();
    for (prefix, kind, label, reset, minutes) in TIERS {
        let Some(remaining) = number_or_null(item.get(format!("{prefix}_remaining_percent"))) else { continue };
        if number_or_null(item.get(format!("{prefix}_status"))) == Some(3.0) && remaining >= 100.0 {
            continue;
        }
        windows.push(json!({
            "kind": kind, "label": label, "usedPercent": (100.0 - remaining).clamp(0.0, 100.0),
            "remainingPercent": remaining.clamp(0.0, 100.0), "resetsAt": millis_to_iso(item.get(reset)),
            "windowMinutes": minutes, "showMeter": true
        }));
    }
    windows
}

fn code_credits(value: Option<&Value>) -> Option<f64> {
    let raw = match value? {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.replace(',', "").trim().to_string(),
        _ => return None,
    };
    let mut parts = raw.splitn(2, '.');
    let int_ok = parts.next().is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    let frac_ok = parts.next().is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    (int_ok && frac_ok).then(|| raw.parse().ok()).flatten()
}

/// `parseMinimaxCodePlan(body)`: used/total percentages, unlimited status
/// 3 and the video count bucket.
pub fn parse_minimax_code_plan(body: &Value) -> Vec<Value> {
    let Some(rows) = read_rows(body) else { return Vec::new() };
    let is_video =
        |r: &Value| r.get("model_name").and_then(Value::as_str).unwrap_or("").to_lowercase().contains("video");
    let general = rows
        .iter()
        .find(|r| r.get("model_name").and_then(Value::as_str) == Some("general"))
        .or_else(|| rows.iter().find(|r| r.is_object() && !is_video(r)))
        .or_else(|| rows.first());
    let percent = |v: Option<&Value>| match v {
        Some(Value::String(s)) => number_or_null(Some(&json!(s.trim().trim_end_matches('%')))),
        other => number_or_null(other),
    };
    let mut windows = Vec::new();
    if let Some(general) = general {
        for (prefix, kind, label, reset, minutes) in TIERS {
            let unlimited = number_or_null(general.get(format!("{prefix}_status"))) == Some(3.0);
            let used = percent(general.get(format!("{prefix}_used_percent")));
            let total = percent(general.get(format!("{prefix}_total_percent"))).filter(|t| *t > 0.0).unwrap_or(100.0);
            if !unlimited && used.is_none() {
                continue;
            }
            let mut w = json!({ "kind": kind, "label": label, "resetsAt": millis_to_iso(general.get(reset)), "windowMinutes": minutes });
            if unlimited {
                w["detail"] = json!("unlimited");
                w["showMeter"] = json!(false);
            } else {
                w["usedPercent"] = json!(used.unwrap_or(0.0) / total * 100.0);
                w["showMeter"] = json!(true);
            }
            windows.push(w);
        }
    }
    if let Some(video) = rows
        .iter()
        .find(|r| is_video(r) && number_or_null(r.get("current_interval_total_count")).is_some_and(|c| c > 0.0))
    {
        let unlimited = number_or_null(video.get("current_interval_status")) == Some(3.0);
        let used = number_or_null(video.get("current_interval_used_count"));
        let limit = number_or_null(video.get("current_interval_total_count")).unwrap_or(0.0);
        if unlimited || used.is_some() {
            let mut w = json!({ "kind": "weekly", "label": "Video", "resetsAt": millis_to_iso(video.get("end_time")) });
            if unlimited {
                w["detail"] = json!("unlimited");
                w["showMeter"] = json!(false);
            } else {
                let used = used.unwrap_or(0.0);
                w["used"] = jnum(used);
                w["limit"] = jnum(limit);
                w["remaining"] = jnum((limit - used).max(0.0));
                w["showMeter"] = json!(true);
            }
            windows.push(w);
        }
    }
    windows
}

/// `parseMinimaxBalance(body, region)`.
pub fn parse_minimax_balance(body: &Value, region: &str) -> Vec<Value> {
    number_or_null(body.get("available_amount"))
        .map(|amount| {
            vec![json!({ "kind": "billing", "metric": "credits", "label": "Balance", "remaining": jnum(amount),
                "currency": if region == "cn" { "CNY" } else { "USD" } })]
        })
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

const TRANSPORT: &str = "transport";

fn is_transport_error(e: &ProbeError) -> bool {
    e.stage == TRANSPORT
}

fn is_auth_error(e: &ProbeError) -> bool {
    matches!(e.http_status, Some(401 | 403)) || e.status == "unauthorized"
}

/// `minimaxJsonFetch`.
fn json_fetch(ctx: &ProbeContext, request: Request) -> Result<Value, ProbeError> {
    let response = match ctx.http.send(request) {
        Ok(r) => r,
        Err(mut e) => {
            if !e.is_abort() {
                e.stage = TRANSPORT.into();
            }
            return Err(e);
        }
    };
    if !response.ok() {
        let mut e = ProbeError::new(
            if response.status == 403 { status_for_http(401) } else { status_for_http(response.status) },
            format!("returned {}", response.status),
        )
        .with_http_status(response.status);
        if response.status == 400
            && response.json().ok().and_then(|b| number_or_null(b.pointer("/base_resp/status_code"))) == Some(1004.0)
        {
            e.status = "unauthorized".into();
        }
        return Err(e);
    }
    response.json()
}

fn get(url: &str, headers: &[(&str, String)], timeout_ms: u64) -> Request {
    let mut r = Request::get(url).timeout_ms(timeout_ms);
    for (k, v) in headers {
        r = r.header(*k, v.clone());
    }
    r
}

// ---------------------------------------------------------------------------
// API lane
// ---------------------------------------------------------------------------

struct Attempt {
    url: &'static str,
    region: &'static str,
    kind: &'static str,
}

fn urls_for_region(region: &'static str, billing_mode: &str) -> Vec<Attempt> {
    if billing_mode == "api" {
        return vec![Attempt {
            url: if region == "cn" { MINIMAX_BALANCE_URL_CN } else { MINIMAX_BALANCE_URL_EN },
            region,
            kind: "balance",
        }];
    }
    if region == "cn" {
        vec![
            Attempt { url: MINIMAX_TOKEN_PLAN_REMAINS_URL_CN, region: "cn", kind: "tokenPlan" },
            Attempt { url: MINIMAX_REMAINS_URL_CN, region: "cn", kind: "legacy" },
        ]
    } else {
        vec![
            Attempt { url: MINIMAX_TOKEN_PLAN_REMAINS_URL_EN, region: "en", kind: "tokenPlan" },
            Attempt { url: MINIMAX_REMAINS_URL_EN, region: "en", kind: "legacy" },
        ]
    }
}

fn should_try_legacy(e: &ProbeError) -> bool {
    if is_auth_error(e) || matches!(e.http_status, Some(404 | 405)) {
        return true;
    }
    if e.http_status.is_some() {
        return false;
    }
    // A JSON syntax error carries no status upstream.
    !e.parse_error && e.status == "unavailable"
}

/// `minimaxCashSpend`: server period totals; failed periods are omitted.
fn cash_spend(ctx: &ProbeContext, balance_url: &str, headers: &[(&str, String)], now: i64) -> Map<String, Value> {
    let origin = balance_url.split("/account/").next().unwrap_or(balance_url);
    let today = local_day_key(now);
    let periods = [
        ("todaySpend", Some(today.clone())),
        ("weekSpend", Some(local_day_key(start_of_local_week(now)))),
        ("monthSpend", Some(local_day_key(start_of_local_month(now)))),
        ("allTimeSpend", None),
    ];
    let mut cache: Vec<(String, Option<Value>)> = Vec::new();
    let mut out = Map::new();
    for (key, start) in periods {
        let mut params = vec![("page", "1".to_string()), ("limit", "10".into()), ("aggregate", "true".into())];
        if let Some(s) = start {
            params.push(("start_date", s));
            params.push(("end_date", today.clone()));
        }
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let url = format!("{origin}/account/amount?{}", super::group_d_util::form_encode(&pairs));
        let body = match cache.iter().find(|(u, _)| *u == url) {
            Some((_, b)) => b.clone(),
            None => {
                let b = json_fetch(ctx, get(&url, headers, OPTIONAL_TIMEOUT_MS)).ok();
                cache.push((url, b.clone()));
                b
            }
        };
        let Some(body) = body else { continue };
        if number_or_null(body.pointer("/base_resp/status_code")) != Some(0.0) {
            continue;
        }
        if let Some(amount) = number_or_null(body.get("consume_cash_sum")) {
            out.insert(key.into(), jnum(amount));
        }
    }
    out
}

/// `fetchMinimaxApiLimits` for one key.
fn fetch_api_limits(
    ctx: &ProbeContext,
    account: &MinimaxAccount,
    legacy_host: &str,
    region_state_key: &str,
    probe: bool,
    now: i64,
) -> Value {
    let updated_at = iso_from_ms(now);
    let key = &account.api_key;
    if key.is_empty() {
        return json!({ "provider": "minimax", "source": "api", "status": "notConfigured", "updatedAt": updated_at, "windows": [] });
    }
    let account_key = hash_key(&["minimax", key]);
    let api_billing = account.billing_mode == "api";
    let mut base = json!({ "provider": "minimax", "accountKey": account_key, "source": "api", "updatedAt": updated_at,
        "accountLabel": if api_billing { "Pay-as-you-go" } else { "Token Plan" }, "planLabel": "" });
    let headers = vec![
        ("Authorization", format!("Bearer {key}")),
        ("Accept", "application/json".into()),
        ("Content-Type", "application/json".into()),
    ];
    let state = &ctx.runtime_state;
    let remembered = state
        .get(region_state_key)
        .and_then(|v| v.as_str().map(str::to_string))
        .filter(|r| REGIONS.contains(&r.as_str()));
    let order: Vec<&'static str> = match minimax_region(&account.api_region, legacy_host, &ctx.env) {
        "cn" => vec!["cn"],
        "intl" => vec!["en"],
        _ => match remembered.as_deref() {
            Some("cn") => vec!["cn", "en"],
            _ => vec!["en", "cn"],
        },
    };
    let attempts: Vec<Attempt> = order.into_iter().flat_map(|r| urls_for_region(r, account.billing_mode)).collect();
    let mut last_error: Option<ProbeError> = None;
    let mut saw_transport = false;
    let mut index = 0;
    while index < attempts.len() {
        let attempt = &attempts[index];
        let next = attempts.get(index + 1);
        let result = json_fetch(ctx, get(attempt.url, &headers, FETCH_TIMEOUT_MS)).and_then(|data| {
            if !data.is_object() {
                return Err(status_error("unavailable", "unexpected remains response shape"));
            }
            if let Some(code) = number_or_null(data.pointer("/base_resp/status_code")).filter(|c| *c != 0.0) {
                let msg = data
                    .pointer("/base_resp/status_msg")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown error")
                    .to_lowercase();
                let auth_words = ["log in", "login", "cookie", "token", "auth", "key", "expired", "invalid"];
                let looks_auth = code == 1004.0
                    || auth_words.iter().any(|w| {
                        msg.match_indices(w).any(|(i, _)| {
                            let before = msg[..i].chars().last().is_none_or(|c| !c.is_alphanumeric() && c != '_');
                            let after =
                                msg[i + w.len()..].chars().next().is_none_or(|c| !c.is_alphanumeric() && c != '_');
                            before && after
                        })
                    });
                let mut e = status_error(if looks_auth { "unauthorized" } else { "unavailable" }, "MiniMax error");
                if looks_auth {
                    e.http_status = Some(401);
                }
                return Err(e);
            }
            let windows = if attempt.kind == "balance" {
                parse_minimax_balance(&data, attempt.region)
            } else {
                parse_minimax_tiers(&data)
            };
            if windows.is_empty() && attempt.kind == "tokenPlan" && next.is_some_and(|n| n.region == attempt.region) {
                return Err(status_error("unavailable", "MiniMax token-plan response has no quota windows"));
            }
            Ok(windows)
        });
        match result {
            Ok(windows) => {
                let mut spend = Map::new();
                if attempt.kind == "balance" && !windows.is_empty() && !probe {
                    let spend_key = format!("{SPEND_STATE_KEY}:{account_key}:{}", attempt.region);
                    let cached = state.get(&spend_key);
                    let fresh = cached
                        .as_ref()
                        .and_then(|c| c.get("at").and_then(Value::as_i64))
                        .is_some_and(|at| now - at < OPTIONAL_CACHE_TTL_MS && local_day_key(at) == local_day_key(now));
                    if fresh {
                        spend =
                            cached.and_then(|c| c.get("spend").and_then(Value::as_object).cloned()).unwrap_or_default();
                    } else {
                        spend = cash_spend(ctx, attempt.url, &headers, now);
                        if spend.len() == 4 {
                            state.set(spend_key, json!({ "at": now, "spend": spend }));
                        }
                    }
                }
                if !windows.is_empty() {
                    state.set(region_state_key, json!(attempt.region));
                }
                base["status"] = json!(if windows.is_empty() { "unavailable" } else { "ok" });
                if attempt.kind == "balance" && !windows.is_empty() {
                    let mut balance = Map::new();
                    balance.insert("amount".into(), windows[0]["remaining"].clone());
                    balance.insert("currency".into(), windows[0]["currency"].clone());
                    balance.extend(spend);
                    base["balance"] = Value::Object(balance);
                }
                base["windows"] = Value::Array(
                    windows
                        .into_iter()
                        .map(|mut w| {
                            w["productId"] = json!("api");
                            w
                        })
                        .collect(),
                );
                base["region"] = json!(attempt.region);
                return base;
            }
            Err(error) => {
                let transport = is_transport_error(&error);
                let abort = error.is_abort();
                last_error = Some(error.clone());
                if abort || ctx.cancel.is_cancelled() {
                    break;
                }
                if transport {
                    saw_transport = true;
                    match attempts.iter().enumerate().position(|(i, c)| i > index && c.region != attempt.region) {
                        Some(next_region) => {
                            index = next_region;
                            continue;
                        }
                        None => break,
                    }
                }
                if attempt.kind == "tokenPlan"
                    && next.is_some_and(|n| n.region == attempt.region)
                    && should_try_legacy(&error)
                {
                    index += 1;
                    continue;
                }
                if next.is_some_and(|n| n.region != attempt.region) && is_auth_error(&error) {
                    index += 1;
                    continue;
                }
                break;
            }
        }
    }
    let status = match &last_error {
        Some(e) if saw_transport && is_auth_error(e) => "unavailable",
        Some(e) => e.provider_status().as_str(),
        None => "unavailable",
    };
    base["status"] = json!(status);
    base["windows"] = json!([]);
    base
}

// ---------------------------------------------------------------------------
// MiniMax Code lane
// ---------------------------------------------------------------------------

/// `mcodeDataDirs({ env, homeDir })`.
pub fn mcode_data_dirs(env: &Env) -> Vec<PathBuf> {
    for name in ["MINIMAX_DATA_DIR", "MAVIS_DATA_DIR"] {
        let v = env_get(env, name).trim();
        if !v.is_empty() {
            return vec![PathBuf::from(v)];
        }
    }
    let Some(home) = helpers::home_dir(env) else { return Vec::new() };
    let mut profiles: Vec<String> = std::fs::read_dir(&home)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir() || t.is_symlink()))
                .filter_map(|e| e.file_name().into_string().ok())
                .filter(|n| {
                    [".minimax", ".mavis"].iter().any(|b| n.starts_with(&format!("{b}-")) && n.len() > b.len() + 1)
                })
                .collect()
        })
        .unwrap_or_default();
    profiles.sort();
    let mut seen = Vec::new();
    [".minimax".to_string(), ".mavis".to_string()]
        .into_iter()
        .chain(profiles)
        .map(|n| home.join(n))
        .filter(|dir| {
            let key = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.clone());
            if seen.contains(&key) {
                return false;
            }
            seen.push(key);
            true
        })
        .collect()
}

/// A discovered official login (`session`).
#[derive(Debug, Clone)]
pub struct CodeSession {
    data_dir: PathBuf,
    auth_path: PathBuf,
    state_path: PathBuf,
    region_dir: &'static str,
    record_key: String,
    record: Value,
}

/// `minimaxCodeRecordKey(dataDir, regionDir)`.
pub fn code_record_key(data_dir: &Path, region_dir: &str) -> String {
    let resolved = std::path::absolute(data_dir).unwrap_or_else(|_| data_dir.to_path_buf());
    let input = format!("{}\0mcode-public", resolved.join("auth").to_string_lossy());
    let account = base64url_encode(&hex_bytes(&sha256_hex(&input)));
    format!("com.minimax.mcode.oauth.prod.{region_dir}\0{account}")
}

fn is_code_record(r: &Value) -> bool {
    let s = |k: &str| r.get(k).and_then(Value::as_str);
    let safe_int = |v: Option<&Value>| {
        v.and_then(Value::as_f64).is_some_and(|n| n.fract() == 0.0 && n.abs() <= 9_007_199_254_740_991.0)
    };
    r.get("schemaVersion").and_then(Value::as_f64) == Some(1.0)
        && s("clientId") == Some("mcode-public")
        && s("audience") == Some("agent-backend")
        && s("tokenType") == Some("Bearer")
        && s("accessToken").is_some_and(|t| !t.is_empty())
        && s("refreshToken").is_some_and(|t| !t.is_empty())
        && r.get("scopes").and_then(Value::as_array).is_some_and(|a| a.iter().all(Value::is_string))
        && r.get("expiresAtMs").and_then(Value::as_f64).is_some_and(f64::is_finite)
        && safe_int(r.get("generation"))
        && r.get("generation").and_then(Value::as_f64).is_some_and(|g| g >= 0.0)
        && ["subject", "accountId", "loginEpoch"].iter().all(|k| r.get(*k).is_none_or(Value::is_string))
}

fn read_code_auth(auth_path: &Path, record_key: &str) -> Result<Value, ProbeError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::metadata(auth_path) {
            Ok(meta) => {
                let dir = std::fs::metadata(auth_path.parent().unwrap_or(Path::new("/")))
                    .map_err(|_| status_error("unavailable", "MiniMax Code credential store unreadable"))?;
                if [meta, dir].iter().any(|m| m.permissions().mode() & 0o077 != 0) {
                    return Err(status_error("unavailable", "MiniMax Code credential store is not private"));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(status_error("unavailable", "MiniMax Code credential store unreadable")),
        }
    }
    let raw = std::fs::read_to_string(auth_path).map_err(|e| {
        let err = status_error("unavailable", "MiniMax Code credential store unreadable");
        if e.kind() == std::io::ErrorKind::NotFound { err.with_code("ENOENT") } else { err }
    })?;
    let auth: Value = serde_json::from_str(&raw)
        .map_err(|_| status_error("unavailable", "MiniMax Code credential contract changed"))?;
    let records = auth.get("records").and_then(Value::as_object);
    if auth.get("schemaVersion").and_then(Value::as_f64) != Some(1.0)
        || records.is_none()
        || records.and_then(|r| r.get(record_key)).is_some_and(|r| !is_code_record(r))
    {
        return Err(status_error("unavailable", "MiniMax Code credential contract changed"));
    }
    Ok(auth)
}

fn code_auth_state(session: &CodeSession) -> Result<Value, ProbeError> {
    let state: Value = std::fs::read_to_string(&session.state_path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| status_error("unavailable", "MiniMax Code auth state unavailable"))?;
    let s = |k: &str| state.get(k).and_then(Value::as_str);
    let schema = state.get("schemaVersion").and_then(Value::as_f64);
    let generation = state.get("generation").and_then(Value::as_f64);
    let env_ok = (state.get("buildEnv").is_none() && state.get("region").is_none())
        || (s("buildEnv") == Some("prod") && s("region") == Some(session.region_dir));
    if !matches!(schema, Some(v) if v == 1.0 || v == 2.0)
        || s("storeKind") != Some("file")
        || s("clientId") != Some("mcode-public")
        || s("audience") != Some("agent-backend")
        || !state.get("scopes").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v == "agent.default"))
        || !env_ok
        || !generation.is_some_and(|g| g >= 0.0 && g.fract() == 0.0)
    {
        return Err(status_error("unavailable", "MiniMax Code auth contract changed"));
    }
    let status = s("status").unwrap_or("");
    if ["anonymous", "logging_out", "logout_pending", "scope_upgrade_required"].contains(&status) {
        return Err(status_error("unauthorized", "MiniMax Code sign-in required"));
    }
    let record_scopes_ok =
        session.record.get("scopes").and_then(Value::as_array).is_some_and(|a| a.iter().any(|v| v == "agent.default"));
    if !record_scopes_ok
        || !["authenticated", "expired"].contains(&status)
        || generation != session.record.get("generation").and_then(Value::as_f64)
    {
        return Err(status_error("unavailable", "MiniMax Code auth transition pending"));
    }
    Ok(state)
}

fn expires_at(session: &CodeSession) -> f64 {
    session.record.get("expiresAtMs").and_then(Value::as_f64).unwrap_or(0.0)
}

fn access_token(session: &CodeSession) -> String {
    session.record.get("accessToken").and_then(Value::as_str).unwrap_or("").to_string()
}

/// `minimaxCodeAuthFiles`: usable regional logins, else the first one.
pub fn code_auth_files(env: &Env, now: i64) -> Result<Vec<CodeSession>, ProbeError> {
    let mut unreadable = false;
    let mut sessions = Vec::new();
    for base in mcode_data_dirs(env) {
        match std::fs::metadata(base.join("auth")) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => {
                unreadable = true;
                continue;
            }
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    unreadable = true;
                }
                continue;
            }
        }
        for region_dir in ["cn", "en"] {
            let dir = base.join("auth").join("prod").join(region_dir).join("mcode-public");
            let auth_path = dir.join("auth.json");
            let record_key = code_record_key(&base, region_dir);
            let auth = match read_code_auth(&auth_path, &record_key) {
                Ok(a) => a,
                Err(e) => {
                    if e.code != "ENOENT" {
                        unreadable = true;
                    }
                    continue;
                }
            };
            let Some(record) = auth["records"].get(&record_key).cloned() else { continue };
            sessions.push(CodeSession {
                data_dir: std::path::absolute(&base).unwrap_or(base.clone()),
                auth_path,
                state_path: dir.join("auth-state.json"),
                region_dir,
                record_key,
                record,
            });
        }
    }
    let usable: Vec<CodeSession> = sessions
        .iter()
        .filter(|s| {
            expires_at(s) > now as f64
                && code_auth_state(s).is_ok_and(|st| st.get("status").and_then(Value::as_str) == Some("authenticated"))
        })
        .cloned()
        .collect();
    if !usable.is_empty() {
        return Ok(usable);
    }
    if !sessions.is_empty() {
        return Ok(sessions.into_iter().take(1).collect());
    }
    if unreadable {
        return Err(status_error("unavailable", "MiniMax Code credential store unreadable"));
    }
    Ok(Vec::new())
}

fn read_code_session(session: &CodeSession) -> Result<(CodeSession, Value), ProbeError> {
    let auth = read_code_auth(&session.auth_path, &session.record_key)?;
    let record = auth["records"]
        .get(&session.record_key)
        .cloned()
        .ok_or_else(|| status_error("notConfigured", "MiniMax Code login missing"))?;
    let current = CodeSession { record, ..session.clone() };
    let state = code_auth_state(&current)?;
    if current.record.get("loginEpoch") != session.record.get("loginEpoch") {
        return Err(status_error("unavailable", "MiniMax Code login changed"));
    }
    Ok((current, state))
}

/// `minimaxCodeCommand`: the installed `mcode` CLI.
fn code_command(env: &Env) -> Option<String> {
    let win = cfg!(windows);
    let home = helpers::home_dir(env)?;
    let install = env_value(env, "MCODE_INSTALL_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".minimax-code"));
    let mut dirs: Vec<String> = env_value(env, "PATH")
        .unwrap_or("")
        .split(if win { ';' } else { ':' })
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    dirs.push(if win { install.clone() } else { install.join("bin") }.to_string_lossy().into_owned());
    if win {
        if let Some(appdata) = env_value(env, "APPDATA").filter(|v| !v.is_empty()) {
            dirs.push(PathBuf::from(appdata).join("npm").to_string_lossy().into_owned());
        }
        dirs.push(home.join(".npm-global").to_string_lossy().into_owned());
    } else {
        dirs.extend(["/opt/homebrew/bin".into(), "/usr/local/bin".into(), "/usr/bin".into()]);
        dirs.push(home.join(".npm-global").join("bin").to_string_lossy().into_owned());
        dirs.push(home.join(".local").join("bin").to_string_lossy().into_owned());
    }
    let names: &[&str] = if win { &["mcode.exe", "mcode.cmd"] } else { &["mcode"] };
    unique_strings(dirs)
        .into_iter()
        .filter(|d| Path::new(d).is_absolute())
        .flat_map(|d| names.iter().map(move |n| Path::new(&d).join(n)))
        .find(|p| p.exists())
        .map(|p| p.to_string_lossy().into_owned())
}

/// `refreshMinimaxCodeSession`: let the official CLI rotate its own login
/// (`mcode provider list --json`), then reread it.
fn refresh_code_session(ctx: &ProbeContext, session: &CodeSession, now: i64) -> Result<CodeSession, ProbeError> {
    ctx.cancel.check().map_err(|_| status_error("unavailable", "Refresh skipped"))?;
    if text(session.record.get("loginEpoch")).is_empty() {
        return Err(status_error("unavailable", "MiniMax Code login epoch unavailable"));
    }
    let (current, state) = read_code_session(session)?;
    if access_token(&current) != access_token(session)
        && state.get("status").and_then(Value::as_str) == Some("authenticated")
        && expires_at(&current) > now as f64
    {
        return Ok(current);
    }
    let command = code_command(&ctx.env).ok_or_else(|| status_error("unavailable", "MiniMax Code CLI unavailable"))?;
    let mut env = (*ctx.env).clone();
    let data_dir = session.data_dir.to_string_lossy().into_owned();
    env.insert("MINIMAX_DATA_DIR".into(), data_dir.clone());
    env.insert("MAVIS_DATA_DIR".into(), data_dir);
    env.insert("MAVIS_REGION".into(), session.region_dir.into());
    env.insert("MAVIS_BUILD_ENV".into(), "prod".into());
    let cwd = std::env::temp_dir().join(format!("token-monitor-mcode-{}-{}", std::process::id(), now_ms()));
    std::fs::create_dir_all(&cwd).map_err(|_| status_error("unavailable", "MiniMax Code refresh could not start"))?;
    // Official rotation must finish even when the collection is superseded.
    let result = run_process(
        &ProcessSpec {
            command: &command,
            args: vec!["provider".into(), "list".into(), "--json".into()],
            env,
            cwd: Some(&cwd),
            timeout: Duration::from_millis(12_000),
            max_output: 256 * 1024,
        },
        &CancelToken::new(),
    );
    let _ = std::fs::remove_dir_all(&cwd);
    let _ = result;
    let (reread, state) = read_code_session(session)?;
    let unchanged = access_token(&reread) == access_token(session);
    let expired = expires_at(&reread) <= now_ms() as f64;
    if state.get("status").and_then(Value::as_str) != Some("authenticated") || unchanged || expired {
        return Err(status_error(
            if unchanged && expired { "unauthorized" } else { "unavailable" },
            "MiniMax Code CLI did not renew the login",
        ));
    }
    Ok(reread)
}

/// `minimaxCodeRequest`.
fn code_request(
    ctx: &ProbeContext,
    url: &str,
    headers: &[(&str, String)],
    body: Option<&str>,
    timeout_ms: u64,
) -> Result<Value, ProbeError> {
    let mut request = if body.is_some() { Request::post(url) } else { Request::get(url) }
        .timeout_ms(timeout_ms)
        .header("accept", "application/json");
    for (k, v) in headers {
        request = request.header(*k, v.clone());
    }
    if let Some(b) = body {
        request = request.body(b.as_bytes().to_vec());
    }
    let body = json_fetch(ctx, request)?;
    match number_or_null(body.pointer("/base_resp/status_code")) {
        Some(1004.0) => Err(status_error("unauthorized", "MiniMax Code token rejected")),
        Some(c) if c != 0.0 && c != 2062.0 => Err(status_error("unavailable", "MiniMax Code response failed")),
        _ => Ok(body),
    }
}

fn origin_of(url: &str) -> &str {
    let after = url.find("://").map(|i| i + 3).unwrap_or(0);
    url[after..].find('/').map(|i| &url[..after + i]).unwrap_or(url)
}

struct CodeContext {
    now: i64,
    updated_at: String,
    /// Region → group identity confirmed in this collection.
    identities: Map<String, Value>,
}

fn code_row(
    account_key: &str,
    plan_label: &str,
    status: &str,
    windows: Vec<Value>,
    region: &str,
    updated_at: &str,
) -> Value {
    json!({
        "provider": "minimax", "accountKey": account_key, "accountLabel": "MiniMax Code", "source": "oauth",
        "status": status, "updatedAt": updated_at,
        "windows": windows.into_iter().map(|mut w| { w["productId"] = json!("mcode"); w }).collect::<Vec<_>>(),
        "planLabel": plan_label, "region": region
    })
}

/// `fetchMinimaxCodeLimits` for one discovered login.
fn fetch_code_limits(
    ctx: &ProbeContext,
    cx: &mut CodeContext,
    discovered: Result<Option<CodeSession>, ProbeError>,
) -> Value {
    let updated_at = cx.updated_at.clone();
    let now = cx.now;
    let state = &ctx.runtime_state;
    if ["MCODE_OAUTH_DEVICE_AUTHORIZATION_ENDPOINT", "MCODE_OAUTH_TOKEN_ENDPOINT", "MCODE_OAUTH_REVOCATION_ENDPOINT"]
        .iter()
        .any(|k| !clean_secret(env_get(&ctx.env, k)).is_empty())
    {
        return code_row("", "", "unavailable", vec![], "", &updated_at);
    }
    let mut session = match discovered {
        Err(e) => return code_row("", "", e.provider_status().as_str(), vec![], "", &updated_at),
        Ok(None) => return code_row("", "", "notConfigured", vec![], "", &updated_at),
        Ok(Some(s)) => s,
    };
    let region = session.region_dir;
    let mut account_key = String::new();
    let mut plan_label = String::new();
    let mut refreshed = false;
    let auth_state = match code_auth_state(&session) {
        Ok(s) => s,
        Err(e) => return code_row("", "", e.provider_status().as_str(), vec![], region, &updated_at),
    };
    if auth_state.get("status").and_then(Value::as_str) == Some("expired") || expires_at(&session) <= now as f64 {
        refreshed = true;
        match refresh_code_session(ctx, &session, now) {
            Ok(s) => session = s,
            Err(e) => return code_row("", "", e.provider_status().as_str(), vec![], region, &updated_at),
        }
    }
    let membership_url = if region == "cn" { MINIMAX_CODE_MEMBERSHIP_URL_CN } else { MINIMAX_CODE_MEMBERSHIP_URL_INTL };
    let platform_url =
        if region == "cn" { MINIMAX_CODE_PLAN_REMAINS_URL_CN } else { MINIMAX_CODE_PLAN_REMAINS_URL_INTL };
    for _attempt in 0..2 {
        let headers = vec![
            ("authorization", format!("Bearer {}", access_token(&session))),
            ("content-type", "application/json".to_string()),
        ];
        let result: Result<Value, ProbeError> = (|| {
            let extra = code_request(
                ctx,
                &format!("{}/matrix/api/v1/user/get_user_extra_info", origin_of(membership_url)),
                &headers,
                Some("{}"),
                FETCH_TIMEOUT_MS,
            )?;
            let personal: Vec<&Value> = extra
                .get("workspaces")
                .and_then(Value::as_array)
                .map(|a| a.iter().filter(|w| w.get("workspace_type").and_then(Value::as_f64) == Some(0.0)).collect())
                .unwrap_or_default();
            let workspace = if personal.len() == 1 { personal[0] } else { &Value::Null };
            let workspace_id = workspace.get("workspace_id");
            let id_ok = match workspace_id {
                Some(Value::String(s)) => !s.trim().is_empty(),
                Some(Value::Number(n)) => {
                    n.as_f64().is_some_and(|v| v >= 0.0 && v.fract() == 0.0 && v <= 9_007_199_254_740_991.0)
                }
                _ => false,
            };
            if !id_ok {
                return Ok(code_row(&account_key, &plan_label, "unavailable", vec![], region, &updated_at));
            }
            let body = json!({ "workspace_id": workspace_id }).to_string();
            let membership = code_request(ctx, membership_url, &headers, Some(&body), FETCH_TIMEOUT_MS)?;
            let tier = workspace
                .get("token_plan_tier")
                .filter(|v| truthy(v))
                .or_else(|| membership.get("token_plan_tier").filter(|v| truthy(v)));
            let has_plan = workspace.get("has_token_plan").is_some_and(truthy)
                || membership.get("has_token_plan").is_some_and(truthy)
                || tier.is_some();
            let tier_name = tier.map(|t| clean_value(Some(t))).unwrap_or_default();
            let numeric_tier = !tier_name.is_empty() && tier_name.bytes().all(|b| b.is_ascii_digit());
            plan_label = if has_plan {
                if !tier_name.is_empty() && !numeric_tier { tier_name.clone() } else { String::new() }
            } else {
                Some(clean_value(membership.get("plan_name")))
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "Free".into())
            };
            let group_id = Some(clean_value(workspace.get("op_group_id")))
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| clean_value(membership.get("op_group_id")));
            account_key = if group_id.is_empty() {
                String::new()
            } else {
                hash_key(&["minimax", &format!("code:{region}:{group_id}")])
            };
            let credits = code_credits(membership.pointer("/op_credit_summary/total_remaining_amount")).or_else(|| {
                code_credits(
                    workspace
                        .get("opcredit_balance")
                        .filter(|v| !v.is_null())
                        .or_else(|| membership.get("opcredit_balance")),
                )
            });
            let Some(credits) = credits else {
                return Ok(code_row(&account_key, &plan_label, "unavailable", vec![], region, &updated_at));
            };
            if !group_id.is_empty() {
                let state_key = format!("{CODE_GROUP_STATE_KEY}:{region}");
                let mut identity = state.get(&state_key).unwrap_or(Value::Null);
                if identity.get("accountKey").and_then(Value::as_str) != Some(account_key.as_str()) {
                    identity = json!({ "accountKey": account_key, "groupId": group_id, "confirmedApiKeys": [] });
                }
                cx.identities.insert(region.into(), identity.clone());
                state.set(state_key, identity);
            }
            let mut windows = vec![
                json!({ "kind": "billing", "metric": "credits", "label": "Credits", "remaining": jnum(credits), "currency": "CREDITS" }),
            ];
            let mut platform_headers = headers.clone();
            platform_headers.push(("X-Group-Id", group_id.clone()));
            if !group_id.is_empty() && has_plan {
                let mut plan_name = String::new();
                if numeric_tier {
                    let epoch = text(session.record.get("loginEpoch"));
                    let name_key = if epoch.is_empty() {
                        String::new()
                    } else {
                        hash_key(&[&session.auth_path.to_string_lossy(), &epoch, &account_key, &tier_name])
                    };
                    let cached = state.get(CODE_PLAN_NAME_STATE_KEY);
                    let cached_name = cached.as_ref().map(|c| text(c.get("name"))).unwrap_or_default();
                    let ttl = if cached_name.is_empty() { OPTIONAL_CACHE_TTL_MS } else { CODE_PLAN_NAME_TTL_MS };
                    let hit = !name_key.is_empty()
                        && cached.as_ref().is_some_and(|c| {
                            text(c.get("key")) == name_key
                                && now - c.get("at").and_then(Value::as_i64).unwrap_or(0) < ttl
                        });
                    if hit {
                        plan_label = cached_name.clone();
                        plan_name = cached_name;
                    } else {
                        let params = super::group_d_util::form_encode(&[
                            ("biz_line", "2"),
                            ("cycle_type", "3"),
                            ("resource_package_type", "7"),
                            ("business", "Agent"),
                            ("device_platform", "desktop"),
                        ]);
                        let url = format!(
                            "{}/v1/api/openplatform/charge/combo/cycle_audio_resource_package?{params}",
                            origin_of(platform_url)
                        );
                        if let Ok(metadata) = code_request(ctx, &url, &platform_headers, None, OPTIONAL_TIMEOUT_MS) {
                            let current = metadata.get("current_subscribe");
                            if current.map(|c| text(c.get("curr_subscribe_combo_id"))).as_deref()
                                == Some(tier_name.as_str())
                            {
                                let card = metadata.get("current_combo_card");
                                let card_title =
                                    if card.map(|c| text(c.get("combo_id"))).as_deref() == Some(tier_name.as_str()) {
                                        clean_value(card.and_then(|c| c.get("title")))
                                    } else {
                                        String::new()
                                    };
                                let sub_title = clean_value(current.and_then(|c| c.get("current_subscribe_title")));
                                if let Some(name) = [card_title, sub_title]
                                    .into_iter()
                                    .find(|n| !n.is_empty() && !n.bytes().all(|b| b.is_ascii_digit()))
                                {
                                    plan_name = name;
                                }
                            }
                        }
                        if ctx.cancel.is_cancelled() {
                            plan_name.clear();
                        }
                        if !name_key.is_empty()
                            && (!plan_name.is_empty() || state.get(CODE_PLAN_NAME_STATE_KEY) == cached)
                        {
                            state.set(
                                CODE_PLAN_NAME_STATE_KEY,
                                json!({ "key": name_key, "name": plan_name, "at": now }),
                            );
                        }
                    }
                }
                match code_request(ctx, platform_url, &platform_headers, None, FETCH_TIMEOUT_MS) {
                    Ok(plan) => {
                        if !plan_name.is_empty() {
                            plan_label = plan_name;
                        }
                        if number_or_null(plan.pointer("/base_resp/status_code")) != Some(2062.0) {
                            let plan_windows = parse_minimax_code_plan(&plan);
                            if plan_windows.is_empty() {
                                let labels: Vec<Value> = windows.iter().map(|w| w["label"].clone()).collect();
                                let mut row = code_row(&account_key, &plan_label, "ok", windows, region, &updated_at);
                                row["invalidateCachedWindowLabels"] = Value::Array(labels);
                                return Ok(row);
                            }
                            windows.extend(plan_windows);
                        }
                    }
                    Err(error) => {
                        if error.is_abort() || ctx.cancel.is_cancelled() || is_auth_error(&error) {
                            return Err(error);
                        }
                        let labels: Vec<Value> = windows.iter().map(|w| w["label"].clone()).collect();
                        let mut row = code_row(&account_key, &plan_label, "ok", windows, region, &updated_at);
                        row["invalidateCachedWindowLabels"] = Value::Array(labels);
                        return Ok(row);
                    }
                }
            }
            Ok(code_row(&account_key, &plan_label, "ok", windows, region, &updated_at))
        })();
        match result {
            Ok(row) => return row,
            Err(error) => {
                if !is_auth_error(&error) {
                    return code_row(
                        &account_key,
                        &plan_label,
                        error.provider_status().as_str(),
                        vec![],
                        region,
                        &updated_at,
                    );
                }
                if refreshed {
                    return code_row(&account_key, &plan_label, "unauthorized", vec![], region, &updated_at);
                }
                refreshed = true;
                match refresh_code_session(ctx, &session, now) {
                    Ok(s) => session = s,
                    Err(e) => {
                        return code_row(
                            &account_key,
                            &plan_label,
                            e.provider_status().as_str(),
                            vec![],
                            region,
                            &updated_at,
                        );
                    }
                }
            }
        }
    }
    code_row(&account_key, &plan_label, "unauthorized", vec![], region, &updated_at)
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn s<'a>(row: &'a Value, key: &str) -> &'a str {
    row.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `fetchMinimaxCodeRows`: one row per discovered login, retiring or
/// retaining previous identities.
fn fetch_code_rows(options: &ProbeOptions, ctx: &ProbeContext, cx: &mut CodeContext) -> Vec<Value> {
    let discovered = code_auth_files(&ctx.env, cx.now);
    let currents: Vec<Value> = match discovered {
        Err(e) => vec![fetch_code_limits(ctx, cx, Err(e))],
        Ok(list) if list.is_empty() => vec![fetch_code_limits(ctx, cx, Ok(None))],
        Ok(list) => list.into_iter().map(|session| fetch_code_limits(ctx, cx, Ok(Some(session)))).collect(),
    };
    let previous: Vec<&tm_core::limits::LimitProvider> =
        options.previous_limits.iter().filter(|r| r.provider == "minimax" && r.source == "oauth").collect();
    if let Some(scope) = options.refresh_scope.as_ref().filter(|s| s.provider == "minimax" && !s.account_key.is_empty())
    {
        let key = scope.account_key.as_str();
        if let Some(target) = currents.iter().find(|r| s(r, "status") == "ok" && s(r, "accountKey") == key) {
            return vec![target.clone()];
        }
        let prev = previous.iter().find(|r| r.account_key == key);
        let current = currents
            .iter()
            .find(|r| s(r, "accountKey") == key)
            .or_else(|| {
                prev.filter(|p| !p.region.is_empty()).and_then(|p| currents.iter().find(|r| s(r, "region") == p.region))
            })
            .or_else(|| currents.iter().find(|r| s(r, "region").is_empty() && s(r, "status") != "ok"));
        let Some(current) = current else {
            return vec![json!({ "provider": "minimax", "source": "oauth", "accountKey": key, "status": "unavailable",
                "updatedAt": cx.updated_at, "region": prev.map(|p| p.region.clone()).unwrap_or_default(), "windows": [] })];
        };
        if s(current, "status") != "ok" || s(current, "accountKey").is_empty() {
            let mut row = current.clone();
            row["accountKey"] = json!(key);
            if s(current, "status") == "ok" {
                row["status"] = json!("unavailable");
            }
            row["windows"] = json!([]);
            return vec![row];
        }
        return vec![json!({ "provider": "minimax", "accountKey": key, "removed": true })];
    }
    let identified: Vec<&&tm_core::limits::LimitProvider> =
        previous.iter().filter(|r| !r.account_key.is_empty()).collect();
    let mut rows: Vec<Value> = Vec::new();
    for current in &currents {
        let region = s(current, "region");
        let mine: Vec<&&&tm_core::limits::LimitProvider> =
            identified.iter().filter(|r| region.is_empty() || r.region == region).collect();
        if (s(current, "status") != "ok" || s(current, "accountKey").is_empty()) && !mine.is_empty() {
            for r in mine {
                let mut row = current.clone();
                row["accountKey"] = json!(r.account_key);
                if s(current, "status") == "ok" {
                    row["status"] = json!("unavailable");
                }
                row["windows"] = json!([]);
                rows.push(row);
            }
        } else {
            rows.push(current.clone());
        }
    }
    if rows.len() == 1 && (s(&rows[0], "status") != "ok" || s(&rows[0], "accountKey").is_empty()) {
        return rows;
    }
    let kept: Vec<String> = rows.iter().map(|r| s(r, "accountKey").to_string()).collect();
    for r in &previous {
        if !kept.contains(&r.account_key) && (!r.account_key.is_empty() || !r.account_label.is_empty()) {
            rows.push(json!({ "provider": "minimax", "accountKey": r.account_key, "accountLabel": r.account_label, "removed": true }));
        }
    }
    rows
}

// ---------------------------------------------------------------------------
// Linking and the provider fetch
// ---------------------------------------------------------------------------

fn confirmed_keys(identity: &Value) -> Vec<String> {
    identity
        .get("confirmedApiKeys")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
        .unwrap_or_default()
}

/// `linkMinimaxAccounts`: attach a confirmed Code group to an API row.
fn link_accounts(
    rows: &mut [Value],
    options: &ProbeOptions,
    ctx: &ProbeContext,
    cx: &CodeContext,
    account: &MinimaxAccount,
    api_key_hash: &str,
) {
    let previous: Vec<&tm_core::limits::LimitProvider> =
        options.previous_limits.iter().filter(|r| r.provider == "minimax").collect();
    let api_row = rows
        .iter()
        .find(|r| r.get("removed").is_none() && s(r, "source") == "api" && s(r, "accountKey") == api_key_hash)
        .cloned();
    let prev_api = previous.iter().find(|r| r.source == "api" && r.account_key == api_key_hash);
    let (api_status, api_region) = match (&api_row, prev_api) {
        (Some(r), _) => (s(r, "status").to_string(), s(r, "region").to_string()),
        (None, Some(p)) => (p.status.as_str().to_string(), p.region.clone()),
        (None, None) => return,
    };
    let matched_region = if api_region.is_empty() {
        previous.iter().find(|r| r.account_key == api_key_hash).map(|r| r.region.clone()).unwrap_or_default()
    } else {
        api_region
    };
    if account.api_key.is_empty() || !REGIONS.contains(&matched_region.as_str()) || ctx.cancel.is_cancelled() {
        return;
    }
    let code = rows
        .iter()
        .find(|r| r.get("removed").is_none() && s(r, "source") == "oauth" && s(r, "region") == matched_region)
        .map(|r| (s(r, "accountKey").to_string(), s(r, "status").to_string()))
        .or_else(|| {
            previous
                .iter()
                .find(|r| r.source == "oauth" && r.region == matched_region)
                .map(|r| (r.account_key.clone(), r.status.as_str().to_string()))
        });
    let Some((code_key, code_status)) = code.filter(|c| !c.0.is_empty()) else { return };
    let state = &ctx.runtime_state;
    let state_key = format!("{CODE_GROUP_STATE_KEY}:{matched_region}");
    let identity = cx.identities.get(&matched_region).cloned().or_else(|| state.get(&state_key)).unwrap_or(Value::Null);
    let identity_matches = s(&identity, "accountKey") == code_key;
    let mut linked = (identity_matches && confirmed_keys(&identity).iter().any(|k| k == api_key_hash))
        || previous
            .iter()
            .any(|r| r.region == matched_region && r.account_key == api_key_hash && r.related_account_key == code_key);
    let now = cx.now;
    let affiliation_key = format!(
        "{AFFILIATION_FAILURE_STATE_KEY}:{api_key_hash}:{code_key}:{}:{}",
        s(&identity, "groupId"),
        account.billing_mode
    );
    let failed_recently = state
        .get(&affiliation_key)
        .and_then(|f| f.get("at").and_then(Value::as_i64))
        .is_some_and(|at| now - at < OPTIONAL_CACHE_TTL_MS);
    let mut attempted = false;
    if !linked
        && identity_matches
        && account.billing_mode == "api"
        && api_status == "ok"
        && code_status == "ok"
        && !failed_recently
    {
        attempted = true;
        let base =
            if matched_region == "cn" { MINIMAX_TOKEN_PLAN_REMAINS_URL_CN } else { MINIMAX_TOKEN_PLAN_REMAINS_URL_EN };
        let url = format!("{base}?{}", super::group_d_util::form_encode(&[("GroupId", s(&identity, "groupId"))]));
        let headers =
            vec![("Authorization", format!("Bearer {}", account.api_key)), ("Accept", "application/json".into())];
        if let Ok(body) = json_fetch(ctx, get(&url, &headers, OPTIONAL_TIMEOUT_MS).error_on_redirect()) {
            let status = number_or_null(body.pointer("/base_resp/status_code"));
            linked = status == Some(2062.0) || (status == Some(0.0) && read_rows(&body).is_some());
        }
    }
    if !linked || ctx.cancel.is_cancelled() {
        if attempted && !ctx.cancel.is_cancelled() {
            state.set(affiliation_key, json!({ "at": now }));
        }
        return;
    }
    state.remove(&affiliation_key);
    if identity_matches {
        let mut updated = identity.clone();
        let mut keys = confirmed_keys(&identity);
        if !keys.iter().any(|k| k == api_key_hash) {
            keys.push(api_key_hash.to_string());
        }
        updated["confirmedApiKeys"] = json!(keys);
        state.set(state_key, updated);
    }
    if let Some(row) = rows.iter_mut().find(|r| r.get("removed").is_none() && s(r, "accountKey") == api_key_hash) {
        row["relatedAccountKey"] = json!(code_key);
        if s(row, "region").is_empty() {
            row["region"] = json!(matched_region);
        }
    }
}

fn prune_confirmed(state: &ProviderRuntimeState, api_keys: &[String]) {
    for region in REGIONS {
        let key = format!("{CODE_GROUP_STATE_KEY}:{region}");
        if let Some(mut identity) = state.get(&key)
            && identity.get("confirmedApiKeys").is_some()
        {
            let keys: Vec<String> = confirmed_keys(&identity).into_iter().filter(|k| api_keys.contains(k)).collect();
            identity["confirmedApiKeys"] = json!(keys);
            state.set(key, identity);
        }
    }
}

/// `fetchMinimaxLimits(options, deps)`; `probe` is a credential-save check
/// (API lane only).
pub fn fetch_minimax_limits(options: &ProbeOptions, ctx: &ProbeContext, probe: bool) -> Result<Vec<Value>, ProbeError> {
    let now = now_ms();
    let mut cx = CodeContext { now, updated_at: iso_from_ms(now), identities: Map::new() };
    let settings = &options.settings;
    let legacy_host = setting_raw(settings, "minimaxApiHost");
    if probe {
        let account = MinimaxAccount {
            name: String::new(),
            api_key: minimax_token(&ctx.env, &setting_raw(settings, "minimaxApiKey")),
            enabled: true,
            billing_mode: normalize_billing_mode(&setting_raw(settings, "minimaxBillingMode")),
            api_region: setting_raw(settings, "minimaxApiRegion"),
        };
        return Ok(vec![fetch_api_limits(ctx, &account, &legacy_host, REGION_MEMORY_STATE_KEY, true, now)]);
    }
    let accounts = configured_minimax_accounts(settings, &ctx.env);
    let api_keys: Vec<String> = accounts.iter().map(|a| hash_key(&["minimax", &a.api_key])).collect();
    prune_confirmed(&ctx.runtime_state, &api_keys);
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "minimax");
    let scoped = scope.is_some_and(|s| !s.account_key.is_empty() || !s.account_label.is_empty());
    let api_scope = scope.is_some_and(|s| {
        s.source == "api"
            || (!s.account_key.is_empty()
                && (api_keys.contains(&s.account_key)
                    || options
                        .previous_limits
                        .iter()
                        .any(|r| r.provider == "minimax" && r.source == "api" && r.account_key == s.account_key)))
    });
    let selected: Vec<&MinimaxAccount> = accounts
        .iter()
        .filter(|a| {
            !api_scope
                || scope.is_none_or(|s| s.account_key.is_empty() || hash_key(&["minimax", &a.api_key]) == s.account_key)
        })
        .collect();
    if api_scope && scoped && selected.is_empty() {
        let key = scope.map(|s| s.account_key.clone()).unwrap_or_default();
        return Ok(options
            .previous_limits
            .iter()
            .filter(|r| r.provider == "minimax" && r.source == "api" && (key.is_empty() || r.account_key == key))
            .map(|r| json!({ "provider": "minimax", "accountKey": r.account_key, "removed": true }))
            .collect());
    }
    let per_profile_memory =
        settings.get("minimaxApiProfiles").and_then(Value::as_object).is_some_and(|m| !m.is_empty())
            || settings.get("minimaxAccountSlots").and_then(Value::as_array).is_some_and(|a| !a.is_empty());
    let mut api: Vec<Value> = Vec::new();
    if !scoped || api_scope {
        for account in &selected {
            ctx.cancel.check()?;
            let memory = if per_profile_memory {
                format!("{REGION_MEMORY_STATE_KEY}:{}", hash_key(&["minimax", &account.api_key]))
            } else {
                REGION_MEMORY_STATE_KEY.to_string()
            };
            api.push(fetch_api_limits(ctx, account, &legacy_host, &memory, false, now));
        }
    }
    let code = if !api_scope { fetch_code_rows(options, ctx, &mut cx) } else { Vec::new() };
    ctx.cancel.check()?;
    let api_empty = api.is_empty();
    let mut rows: Vec<Value> = api.into_iter().chain(code).collect();
    if api_empty && !scoped {
        rows.insert(0, json!({ "provider": "minimax", "source": "api", "status": "notConfigured", "updatedAt": cx.updated_at, "windows": [] }));
    }
    for account in &selected {
        let hash = hash_key(&["minimax", &account.api_key]);
        link_accounts(&mut rows, options, ctx, &cx, account, &hash);
    }
    if !scoped {
        for r in options.previous_limits.iter().filter(|r| {
            r.provider == "minimax"
                && r.source == "api"
                && !r.account_key.is_empty()
                && !api_keys.contains(&r.account_key)
        }) {
            rows.push(json!({ "provider": "minimax", "accountKey": r.account_key, "removed": true }));
        }
    }
    let present: Vec<Value> =
        rows.iter().filter(|r| s(r, "status") != "notConfigured" || !s(r, "accountKey").is_empty()).cloned().collect();
    Ok(if present.is_empty() { rows.into_iter().take(1).collect() } else { present })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-minimax-{name}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn opts(pairs: &[(&str, Value)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), v.clone());
        }
        o
    }

    fn empty_home() -> Env {
        [("HOME".to_string(), scratch("home").to_string_lossy().into_owned())].into()
    }

    fn windows_body() -> Value {
        json!({ "base_resp": { "status_code": 0 }, "data": { "model_remains": [{ "model_name": "general",
            "current_interval_remaining_percent": "96", "end_time": 1_780_297_200_000u64,
            "current_weekly_remaining_percent": "99", "weekly_end_time": 1_780_848_000_000u64 }] } })
    }

    #[test]
    fn regions_tokens_and_profiles() {
        assert_eq!(
            minimax_region("", "", &[("MINIMAX_API_HOST".to_string(), "api.minimaxi.com".to_string())].into()),
            "cn"
        );
        assert_eq!(minimax_region("global", "cn", &Env::new()), "intl");
        assert_eq!(minimax_region("minimaxi.com.evil", "", &Env::new()), "auto");
        let env: Env = [("MINIMAX_CODING_API_KEY".to_string(), "env-key".to_string())].into();
        let settings = opts(&[
            (
                "minimaxApiProfiles",
                json!({ "work": { "apiKey": "k1", "billingMode": "api", "apiRegion": "cn" },
            "off": { "apiKey": "k2", "enabled": false }, "environment": { "apiKey": "k3" } }),
            ),
            ("minimaxApiKey", json!("k1")),
        ])
        .settings;
        let accounts = configured_minimax_accounts(&settings, &env);
        assert_eq!(accounts.len(), 1);
        assert_eq!(
            (accounts[0].name.as_str(), accounts[0].billing_mode, accounts[0].api_region.as_str()),
            ("work", "api", "cn")
        );
        let accounts = configured_minimax_accounts(&Map::new(), &env);
        assert_eq!((accounts[0].name.as_str(), accounts[0].api_key.as_str()), ("environment", "env-key"));
    }

    #[test]
    fn parses_tiers_and_code_plan() {
        let w = parse_minimax_tiers(&windows_body());
        assert_eq!(w.len(), 2);
        assert_eq!(
            (w[0]["kind"].as_str(), w[0]["usedPercent"].as_f64(), w[0]["windowMinutes"].as_i64()),
            (Some("session"), Some(4.0), Some(300))
        );
        assert_eq!(w[1]["remainingPercent"], 99.0);
        let placeholder = json!({ "model_remains": [{ "model_name": "general", "current_interval_status": 3, "current_interval_remaining_percent": 100, "current_weekly_remaining_percent": 50 }] });
        assert_eq!(parse_minimax_tiers(&placeholder).len(), 1);
        let plan = json!({ "base_resp": { "status_code": 0 }, "model_remains": [
            { "model_name": "general", "current_interval_status": 3, "current_weekly_total_percent": "50%", "current_weekly_used_percent": "15% ", "weekly_end_time": 1790003600000u64 },
            { "model_name": "video", "current_interval_total_count": "20", "current_interval_used_count": "3", "end_time": 1790007200000u64 } ] });
        let w = parse_minimax_code_plan(&plan);
        assert_eq!((w[0]["detail"].as_str(), w[0]["showMeter"].as_bool()), (Some("unlimited"), Some(false)));
        assert_eq!(w[1]["usedPercent"], 30.0);
        assert_eq!(
            (w[2]["used"].as_i64(), w[2]["limit"].as_i64(), w[2]["remaining"].as_i64()),
            (Some(3), Some(20), Some(17))
        );
        assert_eq!(code_credits(Some(&json!("4,624"))), Some(4624.0));
        assert_eq!(code_credits(Some(&json!("-1"))), None);
    }

    #[test]
    fn api_billing_reads_balance_and_spend() {
        let fx = FixtureTransport::new();
        fx.respond_json(
            MINIMAX_BALANCE_URL_CN,
            200,
            &json!({ "available_amount": "98.25", "base_resp": { "status_code": 0 } }),
        );
        let ctx = ProbeContext::for_test(empty_home(), fx.clone());
        let rows = fetch_minimax_limits(
            &opts(&[
                ("minimaxApiKey", json!("sk-api-test")),
                ("minimaxBillingMode", json!("api")),
                ("minimaxApiRegion", json!("cn")),
            ]),
            &ctx,
            false,
        )
        .unwrap();
        let api = rows.iter().find(|r| r["source"] == "api").unwrap();
        assert_eq!(
            (api["status"].as_str(), api["accountLabel"].as_str(), api["region"].as_str()),
            (Some("ok"), Some("Pay-as-you-go"), Some("cn"))
        );
        assert_eq!(
            (api["windows"][0]["remaining"].as_f64(), api["windows"][0]["currency"].as_str()),
            (Some(98.25), Some("CNY"))
        );
        assert!(!serde_json::to_string(&rows).unwrap().contains("sk-api-test"));
        let reqs = fx.requests.lock().unwrap();
        assert!(
            reqs.iter()
                .any(|r| r.url.starts_with("https://api.minimaxi.com/account/amount?page=1&limit=10&aggregate=true"))
        );
    }

    #[test]
    fn auto_region_retries_cn_after_global_auth_rejection_and_remembers() {
        let fx = FixtureTransport::new();
        fx.respond_json(MINIMAX_TOKEN_PLAN_REMAINS_URL_EN, 401, &json!({}));
        fx.respond_json(
            MINIMAX_REMAINS_URL_EN,
            200,
            &json!({ "base_resp": { "status_code": 1004, "status_msg": "cookie is missing, log in again" } }),
        );
        fx.respond_json(MINIMAX_TOKEN_PLAN_REMAINS_URL_CN, 200, &windows_body());
        let ctx = ProbeContext::for_test(empty_home(), fx.clone());
        let rows = fetch_minimax_limits(&opts(&[("minimaxApiKey", json!("k"))]), &ctx, false).unwrap();
        let api = rows.iter().find(|r| r["source"] == "api").unwrap();
        assert_eq!((api["status"].as_str(), api["region"].as_str()), (Some("ok"), Some("cn")));
        let urls: Vec<String> = fx.requests.lock().unwrap().iter().map(|r| r.url.clone()).collect();
        assert_eq!(
            urls,
            vec![MINIMAX_TOKEN_PLAN_REMAINS_URL_EN, MINIMAX_REMAINS_URL_EN, MINIMAX_TOKEN_PLAN_REMAINS_URL_CN]
        );
        assert_eq!(ctx.runtime_state.get(REGION_MEMORY_STATE_KEY), Some(json!("cn")));
        // The other lane reports no Code login without becoming a second card.
        assert_eq!(rows.len(), 1);
    }

    #[test]
    fn server_errors_do_not_cross_regions() {
        let fx = FixtureTransport::new();
        fx.respond_json(MINIMAX_TOKEN_PLAN_REMAINS_URL_EN, 503, &json!({}));
        let ctx = ProbeContext::for_test(empty_home(), fx.clone());
        let rows = fetch_minimax_limits(&opts(&[("minimaxApiKey", json!("k"))]), &ctx, false).unwrap();
        assert_eq!(rows[0]["status"], "unavailable");
        assert_eq!(fx.requests.lock().unwrap().len(), 1);
        let fx = FixtureTransport::new();
        fx.respond(MINIMAX_TOKEN_PLAN_REMAINS_URL_EN, Ok(crate::http::Response::new(200, vec![], b"{oops".to_vec())));
        let ctx = ProbeContext::for_test(empty_home(), fx.clone());
        let rows = fetch_minimax_limits(&opts(&[("minimaxApiKey", json!("k"))]), &ctx, false).unwrap();
        assert_eq!(rows[0]["status"], "unavailable");
        assert_eq!(fx.requests.lock().unwrap().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn code_login_reads_credits_and_plan() {
        use std::os::unix::fs::PermissionsExt;
        let base = scratch("code");
        let region = "cn";
        let key = code_record_key(&base, region);
        let dir = base.join("auth").join("prod").join(region).join("mcode-public");
        std::fs::create_dir_all(&dir).unwrap();
        for d in [base.join("auth"), base.join("auth/prod"), base.join("auth/prod/cn"), dir.clone()] {
            std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let record = json!({ "schemaVersion": 1, "accessToken": "acc", "refreshToken": "ref", "tokenType": "Bearer",
            "clientId": "mcode-public", "scopes": ["agent.default"], "audience": "agent-backend",
            "expiresAtMs": now_ms() + 3_300_000, "generation": 7, "loginEpoch": "epoch-1" });
        let auth = dir.join("auth.json");
        std::fs::write(&auth, json!({ "schemaVersion": 1, "records": { key.clone(): record } }).to_string()).unwrap();
        std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::fs::write(
            dir.join("auth-state.json"),
            json!({ "schemaVersion": 2, "status": "authenticated", "storeKind": "file",
            "clientId": "mcode-public", "scopes": ["agent.default"], "audience": "agent-backend", "buildEnv": "prod",
            "region": "cn", "generation": 7 })
            .to_string(),
        )
        .unwrap();
        let fx = FixtureTransport::new();
        fx.respond_json(
            "https://agent.minimax.cn/matrix/api/v1/user/get_user_extra_info",
            200,
            &json!({ "workspaces": [{ "workspace_type": 0, "workspace_id": "personal-test" }] }),
        );
        fx.respond_json(MINIMAX_CODE_MEMBERSHIP_URL_CN, 200, &json!({ "op_credit_summary": { "total_remaining_amount": "4624" }, "op_group_id": "grp-123", "has_token_plan": true }));
        fx.respond_json(MINIMAX_CODE_PLAN_REMAINS_URL_CN, 200, &json!({ "base_resp": { "status_code": 0 }, "model_remains": [{ "model_name": "general",
            "current_interval_total_percent": "100", "current_interval_used_percent": "30", "current_interval_status": 1,
            "current_weekly_total_percent": "100", "current_weekly_used_percent": "10", "current_weekly_status": 1 }] }));
        let env: Env = [
            ("MINIMAX_DATA_DIR".to_string(), base.to_string_lossy().into_owned()),
            ("HOME".to_string(), base.to_string_lossy().into_owned()),
        ]
        .into();
        let ctx = ProbeContext::for_test(env, fx.clone());
        let rows = fetch_minimax_limits(&ProbeOptions::default(), &ctx, false).unwrap();
        assert_eq!(rows.len(), 1, "the unconfigured API card is hidden beside a live lane");
        let code = &rows[0];
        assert_eq!(
            (code["status"].as_str(), code["source"].as_str(), code["region"].as_str()),
            (Some("ok"), Some("oauth"), Some("cn"))
        );
        assert_eq!(code["accountKey"], hash_key(&["minimax", "code:cn:grp-123"]));
        let w = code["windows"].as_array().unwrap();
        assert_eq!((w[0]["remaining"].as_f64(), w[0]["productId"].as_str()), (Some(4624.0), Some("mcode")));
        assert_eq!(w[1]["usedPercent"], 30.0);
        let reqs = fx.requests.lock().unwrap();
        let membership = reqs.iter().find(|r| r.url == MINIMAX_CODE_MEMBERSHIP_URL_CN).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(membership.body.as_ref().unwrap()).unwrap(),
            json!({ "workspace_id": "personal-test" })
        );
        assert!(reqs.iter().any(|r| r.url == MINIMAX_CODE_PLAN_REMAINS_URL_CN
            && r.headers.iter().any(|(k, v)| k == "X-Group-Id" && v == "grp-123")));
        drop(reqs);
        // A world-readable store is refused.
        std::fs::set_permissions(&auth, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(code_auth_files(&ctx.env, now_ms()).unwrap_err().status, "unavailable");
    }
}
