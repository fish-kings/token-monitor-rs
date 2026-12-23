//! Alibaba Cloud Token Plan limits (upstream `src/shared/providers/alibaba/
//! {account,limits,cli,runtimeIdentity}.js`).
//!
//! Four console variants (mainland/international × Team/Personal). A
//! configured Bailian CLI (`bl`) is tried before a pasted console Cookie
//! header; the cookie lane resolves a `sec_token`, then reads the Team
//! subscription summary or the Personal rolling windows.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, js_number_text, now_ms, parse_iso_ms};

use super::group_d_util::{env_get, form_encode, setting_raw, status_error};
use super::helpers::{ProcessSpec, run_process};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const FETCH_TIMEOUT_MS: u64 = 20_000;
const SEC_TOKEN_TIMEOUT_MS: u64 = 10_000;
const SEAT_SUMMARY_TIMEOUT_MS: u64 = 5_000;
const PERSONAL_USAGE_MAX_ATTEMPTS: usize = 3;
const PERSONAL_USAGE_RETRY_MS: u64 = 400;
const BSS_SERVICE_CODE: &str = "BssOpenAPI-V3";
const SUBSCRIPTION_SUMMARY_ACTION: &str = "GetSubscriptionSummary";
const SEAT_SUMMARY_ACTION: &str = "GetSeatSubscriptionSummary";
const PERSONAL_CONSOLE_PRODUCT: &str = "sfm_bailian";
const PERSONAL_USAGE_API: &str = "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/usage";
const PERSONAL_SUBSCRIPTION_API: &str = "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/subscription";
const PERSONAL_QUOTA_CONFIG_API: &str = "zeldaHttp.apikeyMgr./tokenplan/personal/api/v2/quota-config";
const CLI_TIMEOUT_MS: u64 = 15_000;
const MAX_SEATS: i64 = 1000;
const PAGE_SIZE: i64 = 10;

/// One console variant (`ALIBABA_VARIANTS[id]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Variant {
    pub id: &'static str,
    pub personal: bool,
    pub gateway_origin: &'static str,
    pub quota_origin: &'static str,
    pub dashboard_url: &'static str,
    pub region_id: &'static str,
    pub product_code: &'static str,
    pub personal_api_action: &'static str,
    pub personal_console_site: &'static str,
}

pub const VARIANTS: [Variant; 4] = [
    Variant {
        id: "cn",
        personal: false,
        gateway_origin: "https://bailian.console.aliyun.com",
        quota_origin: "https://bailian.console.aliyun.com",
        dashboard_url: "https://bailian.console.aliyun.com/cn-beijing?tab=plan#/efm/subscription/token-plan",
        region_id: "cn-beijing",
        product_code: "sfm_tokenplanteams_dp_cn",
        personal_api_action: "BroadScopeAspnGateway",
        personal_console_site: "BAILIAN_ALIYUN",
    },
    Variant {
        id: "intl",
        personal: false,
        gateway_origin: "https://modelstudio.console.alibabacloud.com",
        quota_origin: "https://modelstudio.console.alibabacloud.com",
        dashboard_url: "https://modelstudio.console.alibabacloud.com/ap-southeast-1/?tab=plan#/efm/subscription/token-plan",
        region_id: "ap-southeast-1",
        product_code: "sfm_tokenplanteams_dp_intl",
        personal_api_action: "IntlBroadScopeAspnGateway",
        personal_console_site: "MODELSTUDIO_ALBABACLOUD",
    },
    Variant {
        id: "cn-personal",
        personal: true,
        gateway_origin: "https://bailian.console.aliyun.com",
        quota_origin: "https://bailian-cs.console.aliyun.com",
        dashboard_url: "https://bailian.console.aliyun.com/cn-beijing?tab=plan#/efm/subscription/token-plan/personal",
        region_id: "cn-beijing",
        product_code: "sfm_tokenplansolo_public_cn",
        personal_api_action: "BroadScopeAspnGateway",
        personal_console_site: "BAILIAN_ALIYUN",
    },
    Variant {
        id: "intl-personal",
        personal: true,
        gateway_origin: "https://modelstudio.console.alibabacloud.com",
        quota_origin: "https://bailian-singapore-cs.alibabacloud.com",
        dashboard_url: "https://modelstudio.console.alibabacloud.com/ap-southeast-1/?tab=plan#/efm/subscription/token-plan/personal",
        region_id: "ap-southeast-1",
        product_code: "sfm_tokenplansolo_public_intl",
        personal_api_action: "IntlBroadScopeAspnGateway",
        personal_console_site: "MODELSTUDIO_ALBABACLOUD",
    },
];

/// The Alibaba Cloud provider.
#[derive(Default)]
pub struct AlibabaLimits;

impl AlibabaLimits {
    pub fn new() -> Self {
        AlibabaLimits
    }
}

fn resolve_cookie(env: &Env) -> String {
    normalize_alibaba_cookie_header(env_get(env, "ALIBABA_TOKEN_PLAN_COOKIE"))
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        const PRODUCTS: &[&str] = &["token-plan-team", "token-plan-personal"];
        let mut decl = AccountDeclaration::new(
            "alibaba",
            vec![
                AccountSource {
                    id: "cli",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: PRODUCTS,
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: PRODUCTS,
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("alibabaCookie").resolve(resolve_cookie),
            AccountField::setting("alibabaVariant"),
        ];
        decl.form_fields = vec![
            FormField { key: "alibabaVariant", required: false, secret: false },
            FormField { key: "alibabaCookie", required: true, secret: true },
        ];
        decl.status_credential = Some("alibabaCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for AlibabaLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_alibaba_limits(options, ctx, ctx.credential_probe)
    }

    /// `fetchAccountSlotSnapshot`: the Bailian CLI login is read once for
    /// the device, never under a saved Cookie slot; the slots read the web
    /// lane.
    fn fetch_account_slot_snapshot(
        &self,
        options: &ProbeOptions,
        ctx: &ProbeContext,
        collect: &crate::provider::SlotCollect<'_>,
    ) -> Option<Result<Vec<Value>, ProbeError>> {
        Some(alibaba_account_slot_snapshot(options, ctx, collect))
    }

    fn preserve_transient_metadata(&self) -> bool {
        true
    }

    /// `accountSlotRowKey`: one account can hold several plan variants.
    fn account_slot_row_key(&self, row: &Value) -> Option<String> {
        let s = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        Some(format!("{}:{}", s("accountKey"), s("region")))
    }
}

fn alibaba_account_slot_snapshot(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    collect: &crate::provider::SlotCollect<'_>,
) -> Result<Vec<Value>, ProbeError> {
    if ctx.credential_probe {
        return collect(options, ctx);
    }
    let (cli_previous, other_previous): (Vec<tm_core::limits::LimitProvider>, Vec<tm_core::limits::LimitProvider>) =
        options.previous_limits.iter().cloned().partition(|r| r.source == "cli");
    let cli_previous: Vec<tm_core::limits::LimitProvider> =
        cli_previous.into_iter().filter(|r| r.provider == "alibaba").collect();
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "alibaba");
    let local_options = match scope.filter(|s| !s.region.is_empty()) {
        Some(s) => with_setting(options, "alibabaVariant", &s.region, None),
        None => options.clone(),
    };
    let unproven = scope.is_some_and(|s| {
        !s.account_key.is_empty() && !cli_previous.iter().any(|r| tm_core::limits::scope::row_matches_scope(r, s))
    });
    if unproven {
        return collect(&with_setting(options, "alibabaLane", "web", Some(other_previous)), ctx);
    }
    if !has_saved_slots(options, "alibabaAccountSlots") {
        return collect(&local_options, ctx);
    }
    let local =
        fetch_alibaba_limits(&with_setting(&local_options, "alibabaLane", "cli", Some(cli_previous)), ctx, false)?;
    let mut rows: Vec<Value> = local
        .into_iter()
        .filter(|r| r["removed"] == true || (r["source"] == "cli" && r["status"] != "notConfigured"))
        .collect();
    rows.extend(collect(&with_setting(options, "alibabaLane", "web", Some(other_previous)), ctx)?);
    Ok(rows)
}

/// `options.<id>AccountSlots?.length`.
fn has_saved_slots(options: &ProbeOptions, key: &str) -> bool {
    options.settings.get(key).and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// The options with `key` set and `previousLimits` replaced.
fn with_setting(
    options: &ProbeOptions,
    key: &str,
    value: &str,
    previous: Option<Vec<tm_core::limits::LimitProvider>>,
) -> ProbeOptions {
    let mut next = options.clone();
    next.settings.insert(key.into(), Value::String(value.into()));
    if let Some(previous) = previous {
        next.previous_limits = previous;
    }
    next
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

/// `alibabaVariant(options, env)`.
pub fn alibaba_variant(setting: &str, env: &Env) -> &'static str {
    let raw =
        if setting.is_empty() { env_get(env, "ALIBABA_TOKEN_PLAN_VARIANT") } else { setting }.trim().to_lowercase();
    VARIANTS.iter().find(|v| v.id == raw).map(|v| v.id).unwrap_or("cn")
}

pub fn variant_config(id: &str) -> &'static Variant {
    VARIANTS.iter().find(|v| v.id == id).unwrap_or(&VARIANTS[0])
}

/// `normalizeAlibabaCookieHeader(value)`.
pub fn normalize_alibaba_cookie_header(value: &str) -> String {
    static RES: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (prefix, pair) = RES.get_or_init(|| {
        (Regex::new(r"(?i)^cookie\s*:\s*").unwrap(), Regex::new(r"(?:^|;\s*)[A-Za-z0-9!#$%&'*+\-.^_`|~]+=").unwrap())
    });
    let mut raw = value.trim().to_string();
    if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw = raw[1..raw.len() - 1].trim().to_string();
    }
    let raw = prefix.replace(&raw, "").trim().to_string();
    if pair.is_match(&raw) { raw } else { String::new() }
}

/// `alibabaCookie(env, options)`.
pub fn alibaba_cookie(env: &Env, settings: &Map<String, Value>) -> String {
    let explicit = normalize_alibaba_cookie_header(&setting_raw(settings, "alibabaCookie"));
    if explicit.is_empty() { resolve_cookie(env) } else { explicit }
}

// ---------------------------------------------------------------------------
// OneConsole payload traversal
// ---------------------------------------------------------------------------

/// `expandEmbeddedJson(value)`.
pub fn expand_embedded_json(value: &Value) -> Value {
    match value {
        Value::String(s) => {
            let t = s.trim();
            if !t.starts_with('{') && !t.starts_with('[') {
                return value.clone();
            }
            serde_json::from_str::<Value>(t).map(|v| expand_embedded_json(&v)).unwrap_or_else(|_| value.clone())
        }
        Value::Array(a) => Value::Array(a.iter().map(expand_embedded_json).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, v)| (k.clone(), expand_embedded_json(v))).collect()),
        other => other.clone(),
    }
}

fn to_number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) => tm_core::limits::util::parse_js_number(s.trim()),
        _ => None,
    }
}

fn to_text(value: &Value) -> String {
    value.as_str().map(str::trim).unwrap_or("").to_string()
}

/// `toIsoDate`: epoch s/ms, or `yyyy-MM-dd HH:mm[:ss]` pinned to UTC+8.
fn to_iso_date(value: &Value) -> Option<String> {
    if let Some(n) = to_number(value).filter(|n| *n > 0.0) {
        let ms = if n >= 1_000_000_000_000.0 { n } else { n * 1000.0 };
        return Some(iso_from_ms(ms as i64));
    }
    let text = to_text(value);
    if text.is_empty() {
        return None;
    }
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}[ T]\d{2}:\d{2}(:\d{2})?$").unwrap());
    let candidate = if re.is_match(&text) { format!("{}+08:00", text.replacen(' ', "T", 1)) } else { text };
    let candidate = if candidate.len() == 22 && candidate.ends_with("+08:00") {
        // `yyyy-MM-ddTHH:mm+08:00` (no seconds).
        format!("{}:00+08:00", &candidate[..16])
    } else {
        candidate
    };
    parse_iso_ms(&candidate).map(iso_from_ms)
}

fn percentage_points(ratio: Option<f64>) -> Option<f64> {
    ratio.map(|v| v.clamp(0.0, 1.0) * 100.0)
}

fn pick_key<'a>(object: &'a Value, name: &str) -> Option<&'a Value> {
    let wanted = name.to_lowercase();
    object.as_object()?.iter().find(|(k, _)| k.to_lowercase() == wanted).map(|(_, v)| v)
}

fn find_object_with_any_key<'a>(value: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    match value {
        Value::Object(m) => {
            if m.keys().any(|k| keys.iter().any(|w| w.eq_ignore_ascii_case(k))) {
                return Some(value);
            }
            m.values().find_map(|v| find_object_with_any_key(v, keys))
        }
        Value::Array(a) => a.iter().find_map(|v| find_object_with_any_key(v, keys)),
        _ => None,
    }
}

fn find_by_key<T>(value: &Value, key: &str, coerce: &dyn Fn(&Value) -> Option<T>) -> Option<T> {
    match value {
        Value::Object(m) => {
            for (name, nested) in m {
                if name.eq_ignore_ascii_case(key)
                    && let Some(v) = coerce(nested)
                {
                    return Some(v);
                }
            }
            m.values().find_map(|v| find_by_key(v, key, coerce))
        }
        Value::Array(a) => a.iter().find_map(|v| find_by_key(v, key, coerce)),
        _ => None,
    }
}

fn first_number(value: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| find_by_key(value, k, &to_number))
}

fn first_string(value: &Value, keys: &[&str]) -> String {
    keys.iter().find_map(|k| find_by_key(value, k, &|v| Some(to_text(v)).filter(|s| !s.is_empty()))).unwrap_or_default()
}

fn first_date(value: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| find_by_key(value, k, &to_iso_date))
}

const PLAN_NAME_KEYS: &[&str] = &[
    "planName",
    "packageName",
    "commodityName",
    "specType",
    "instanceName",
    "displayName",
    "productName",
    "name",
    "title",
    "planType",
];
const USED_KEYS: &[&str] = &[
    "usedQuota",
    "usedCredits",
    "usedCredit",
    "consumedCredits",
    "usedAmount",
    "consumeAmount",
    "usedValue",
    "consumedValue",
    "usage",
    "used",
];
const TOTAL_KEYS: &[&str] = &[
    "totalQuota",
    "totalCredits",
    "totalCredit",
    "creditLimit",
    "creditsTotal",
    "monthlyTotalQuota",
    "totalValue",
    "cycleTotalValue",
    "quota",
    "amount",
];
const REMAINING_KEYS: &[&str] = &[
    "remainingQuota",
    "remainQuota",
    "remainingCredits",
    "remainingCredit",
    "availableCredits",
    "availableAmount",
    "remainAmount",
    "totalSurplusValue",
    "surplusValue",
    "cycleSurplusValue",
    "balance",
    "remaining",
];
const COUNT_KEYS: &[&str] = &["totalCount", "subscriptionTotalNumber"];
const SEC_TOKEN_KEYS: &[&str] = &["secToken", "sec_token"];
const UID_KEYS: &[&str] = &["uid", "userId", "aliyunId", "pk"];

// ---------------------------------------------------------------------------
// Error envelopes
// ---------------------------------------------------------------------------

fn to_boolean(value: Option<&Value>) -> Option<bool> {
    match value? {
        Value::Bool(b) => Some(*b),
        Value::String(s) => match s.trim().to_lowercase().as_str() {
            "true" => Some(true),
            "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn looks_like_login_failure(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)needlogin|notlogined|postonlyortokenerror|tokenerror|request has expired|refresh page|请求已经过期|\blogin\b").unwrap()
    })
    .is_match(text)
}

fn looks_like_permission_failure(text: &str) -> bool {
    static RES: OnceLock<(Regex, Regex)> = OnceLock::new();
    let (workspace, denied) = RES.get_or_init(|| {
        (
            Regex::new(r"(?i)workspace\.notauthoris?zed").unwrap(),
            Regex::new(r"(?i)notauthoris?zed|not authoris?zed|unauthoris?zed|access denied|forbidden").unwrap(),
        )
    });
    !workspace.is_match(text) && denied.is_match(text)
}

fn failing_frame(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(m) => {
            if to_boolean(m.get("success")) == Some(false) || to_boolean(m.get("Success")) == Some(false) {
                return Some(value);
            }
            m.values().find_map(failing_frame)
        }
        Value::Array(a) => a.iter().find_map(failing_frame),
        _ => None,
    }
}

fn describe_failure(frame: &Value, payload: &Value) -> (String, String) {
    let code = Some(first_string(frame, &["errorCode", "code"]))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| first_string(payload, &["errorCode", "code"]));
    let keys = ["errorMsg", "message", "msg", "statusMessage"];
    let mut message = first_string(frame, &keys);
    if message.is_empty() {
        message = first_string(payload, &keys);
    }
    if message.is_empty() {
        message = if code.is_empty() { "request was not successful".into() } else { code.clone() };
    }
    let combined = format!("{code} {message}");
    (message, combined)
}

fn classify_failure(frame: &Value, payload: &Value) -> ProbeError {
    let (message, combined) = describe_failure(frame, payload);
    if looks_like_login_failure(&combined) || looks_like_permission_failure(&combined) {
        return status_error("unauthorized", &message);
    }
    status_error("unavailable", &message)
}

fn throw_if_error_payload(payload: &Value) -> Result<(), ProbeError> {
    if !payload.is_object() {
        return Ok(());
    }
    if to_boolean(payload.get("successResponse")) == Some(false) {
        let httpish = first_number(payload, &["statusCode", "status_code", "code"]);
        if matches!(httpish, Some(v) if v == 401.0 || v == 403.0) {
            return Err(status_error("unauthorized", "Alibaba Token Plan credentials are invalid"));
        }
        return Err(classify_failure(payload, payload));
    }
    if let Some(frame) = failing_frame(payload) {
        return Err(classify_failure(frame, payload));
    }
    if let Some(code) =
        first_number(payload, &["statusCode", "status_code", "code"]).filter(|c| *c != 0.0 && *c != 200.0)
    {
        if code == 401.0 || code == 403.0 {
            return Err(status_error("unauthorized", "Alibaba Token Plan credentials are invalid"));
        }
        if code == 429.0 {
            return Err(status_error("sourceRateLimited", "Alibaba Token Plan rate limited the request"));
        }
        return Err(status_error("unavailable", &describe_failure(payload, payload).0));
    }
    let (message, combined) = describe_failure(payload, payload);
    if looks_like_login_failure(&combined) || looks_like_permission_failure(&combined) {
        return Err(status_error("unauthorized", &message));
    }
    Ok(())
}

/// `parseConsoleBody(text)`.
pub fn parse_console_body(text: &str) -> Result<Value, ProbeError> {
    if text.trim().is_empty() {
        return Err(status_error("unavailable", "Alibaba Token Plan returned an empty response"));
    }
    let parsed: Value = match serde_json::from_str(text) {
        Ok(v) => v,
        Err(_) => {
            let lower = text.to_lowercase();
            let login = lower.contains("<html")
                && (lower.contains("login") || lower.contains("sign in") || lower.contains("signin"));
            return Err(if login {
                status_error("unauthorized", "Alibaba Token Plan session is signed out")
            } else {
                status_error("unavailable", "Alibaba Token Plan returned a non-JSON response")
            });
        }
    };
    let expanded = expand_embedded_json(&parsed);
    if !expanded.is_object() {
        return Err(status_error("unavailable", "Alibaba Token Plan returned an unexpected payload"));
    }
    throw_if_error_payload(&expanded)?;
    Ok(expanded)
}

// ---------------------------------------------------------------------------
// Team summary and Personal windows
// ---------------------------------------------------------------------------

/// A parsed Team summary (`parseTeamSummary`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TeamSummary {
    pub uid: String,
    pub plan_name: String,
    pub used: Option<f64>,
    pub total: Option<f64>,
    pub remaining: Option<f64>,
    pub subscriptions: Option<f64>,
    pub resets_at: Option<String>,
}

fn subscription_summary_frame(payload: &Value) -> &Value {
    let quota_keys: Vec<&str> = USED_KEYS.iter().chain(TOTAL_KEYS).chain(REMAINING_KEYS).copied().collect();
    for key in ["data", "successResponse"] {
        let Some(frame) =
            find_object_with_any_key(payload, &[key]).and_then(|o| pick_key(o, key)).filter(|f| f.is_object())
        else {
            continue;
        };
        if frame.as_object().is_some_and(|m| m.keys().any(|k| quota_keys.iter().any(|q| q.eq_ignore_ascii_case(k)))) {
            return frame;
        }
        if let Some(nested) = find_object_with_any_key(frame, &quota_keys) {
            return nested;
        }
        if find_object_with_any_key(frame, COUNT_KEYS).is_some() {
            return frame;
        }
    }
    let all: Vec<&str> = quota_keys.iter().chain(COUNT_KEYS).copied().collect();
    find_object_with_any_key(payload, &all).unwrap_or(payload)
}

fn uid_of(payload: &Value) -> String {
    match first_number(payload, UID_KEYS) {
        Some(n) => js_number_text(n),
        None => first_string(payload, UID_KEYS),
    }
}

/// `parseTeamSummary(payload)`.
pub fn parse_team_summary(payload: &Value) -> Result<TeamSummary, ProbeError> {
    let frame = subscription_summary_frame(payload);
    let total = first_number(frame, TOTAL_KEYS);
    let remaining = first_number(frame, REMAINING_KEYS);
    let used = first_number(frame, USED_KEYS).or_else(|| match (total, remaining) {
        (Some(t), Some(r)) => Some((t - r).max(0.0)),
        _ => None,
    });
    let subscriptions = first_number(frame, COUNT_KEYS);
    let resets_at = pick_key(frame, "cycleEndTime")
        .and_then(to_iso_date)
        .or_else(|| pick_key(frame, "resetTime").and_then(to_iso_date));
    let mut plan = first_string(frame, PLAN_NAME_KEYS);
    if plan.is_empty() {
        plan = first_string(payload, PLAN_NAME_KEYS);
    }
    if total.is_none() && remaining.is_none() && used.is_none() && subscriptions.is_none() {
        return Err(status_error("unavailable", "Alibaba Token Plan returned no subscription summary"));
    }
    if plan.is_empty() && (subscriptions.unwrap_or(0.0) > 0.0 || total.is_some()) {
        plan = "Token Plan".into();
    }
    Ok(TeamSummary { uid: uid_of(payload), plan_name: plan, used, total, remaining, subscriptions, resets_at })
}

fn team_seat_reset_at(payload: &Value, product_code: &str, now: i64) -> Option<String> {
    let data = pick_key(payload, "data").unwrap_or(payload);
    let summary = pick_key(data, "data").unwrap_or(data);
    if let Some(reported) = pick_key(summary, "productCode").filter(|v| truthy(v))
        && reported.as_str() != Some(product_code)
    {
        return None;
    }
    let groups = pick_key(summary, "subscriptionGroupList")?.as_array().filter(|g| !g.is_empty())?;
    let resets: Vec<Option<String>> =
        groups.iter().map(|g| pick_key(g, "nextCycleFlushTime").and_then(to_iso_date)).collect();
    let first = resets[0].clone()?;
    (parse_iso_ms(&first).is_some_and(|ms| ms > now) && resets.iter().all(|r| r.as_deref() == Some(first.as_str())))
        .then_some(first)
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

fn opt(v: Option<f64>) -> Value {
    v.map(|n| json!(n)).unwrap_or(Value::Null)
}

fn team_windows(summary: &TeamSummary) -> Vec<Value> {
    if summary.total.is_none() && summary.remaining.is_none() && summary.used.is_none() {
        return Vec::new();
    }
    vec![json!({
        "productId": "token-plan-team", "kind": "billing", "used": opt(summary.used), "limit": opt(summary.total),
        "remaining": opt(summary.remaining), "resetsAt": summary.resets_at, "showMeter": summary.total.is_some_and(|t| t > 0.0)
    })]
}

/// A parsed Personal usage reading (`parsePersonalUsage`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PersonalUsage {
    pub uid: String,
    pub plan_name: String,
    pub five_hour: (Option<f64>, Option<f64>, Option<String>),
    pub weekly: (Option<f64>, Option<f64>, Option<String>),
    pub monthly: (Option<f64>, Option<f64>, Option<String>),
}

/// `parsePersonalUsage(usage, subscription, quotaConfig)`.
pub fn parse_personal_usage(
    usage: &Value,
    subscription: Option<&Value>,
    quota_config: Option<&Value>,
) -> Result<PersonalUsage, ProbeError> {
    let five = percentage_points(first_number(usage, &["per5HourPercentage"]));
    let week = percentage_points(first_number(usage, &["per1WeekPercentage"]));
    let month = percentage_points(first_number(usage, &["per1MonthPercentage"]));
    if five.is_none() && week.is_none() && month.is_none() {
        return Err(status_error("windowsUnavailable", "Alibaba Token Plan returned no usage windows"));
    }
    let plan_code = subscription
        .map(|s| first_string(s, &["specCode", "spec_code", "planName", "plan_name"]).to_lowercase())
        .unwrap_or_default();
    let quota = (!plan_code.is_empty())
        .then(|| {
            quota_config
                .filter(|q| q.is_object())
                .and_then(|q| find_by_key(q, &plan_code, &|v| v.is_object().then(|| v.clone())))
        })
        .flatten();
    let total = |keys: &[&str]| quota.as_ref().and_then(|q| first_number(q, keys));
    let plan_name = match plan_code.as_str() {
        "" => "Personal".to_string(),
        "lite" => "Lite".into(),
        "standard" => "Standard".into(),
        "pro" => "Pro".into(),
        "max" => "Max".into(),
        other => other.to_string(),
    };
    Ok(PersonalUsage {
        uid: uid_of(usage),
        plan_name,
        five_hour: (five, total(&["five_hour", "fiveHour"]), first_date(usage, &["per5HourResetTime"])),
        weekly: (week, total(&["weekly"]), first_date(usage, &["per1WeekResetTime"])),
        monthly: (month, total(&["monthly"]), first_date(usage, &["per1MonthResetTime"])),
    })
}

fn personal_windows(usage: &PersonalUsage) -> Vec<Value> {
    let mut out = Vec::new();
    let mut push = |(p, limit, reset): &(Option<f64>, Option<f64>, Option<String>),
                    kind: &str,
                    label: Option<&str>,
                    minutes: i64| {
        if let Some(p) = p {
            let mut w = json!({ "productId": "token-plan-personal", "kind": kind, "usedPercent": p, "limit": opt(*limit),
                "windowMinutes": minutes, "resetsAt": reset });
            if let Some(l) = label {
                w["label"] = json!(l);
            }
            out.push(w);
        }
    };
    push(&usage.five_hour, "session", Some("5-hour"), 300);
    push(&usage.weekly, "weekly", Some("Weekly"), 10080);
    push(&usage.monthly, "billing", None, 43200);
    out
}

// ---------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------

fn cookie_value(cookie: &str, name: &str) -> String {
    cookie
        .split(';')
        .map(str::trim_start)
        .find_map(|part| part.strip_prefix(name).and_then(|rest| rest.strip_prefix('=')))
        .map(|v| v.trim().to_string())
        .unwrap_or_default()
}

fn console_request(url: &str, cookie: &str, variant: &Variant, accept: &str) -> Request {
    let mut r = Request::post(url)
        .header("Accept", accept)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .header("Cookie", cookie)
        .header("Origin", variant.gateway_origin)
        .header("Referer", format!("{}/", variant.gateway_origin))
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("X-Requested-With", "XMLHttpRequest");
    let csrf = Some(cookie_value(cookie, "login_aliyunid_csrf"))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| cookie_value(cookie, "csrf"));
    if !csrf.is_empty() {
        r = r.header("x-xsrf-token", csrf.clone()).header("x-csrf-token", csrf);
    }
    r
}

fn http_status_error(status: u16) -> ProbeError {
    let e = match status {
        401 | 403 => status_error("unauthorized", "Alibaba Token Plan session is not authorized"),
        429 => status_error("sourceRateLimited", "Alibaba Token Plan rate limited the request"),
        _ => status_error("unavailable", &format!("Alibaba Token Plan returned HTTP {status}")),
    };
    e.with_http_status(status)
}

fn send_text(ctx: &ProbeContext, request: Request) -> Result<(bool, u16, String), ProbeError> {
    let response = ctx.http.send(request)?;
    Ok((response.ok(), response.status, response.text()))
}

/// `secTokenFromHtml(html)`.
pub fn sec_token_from_html(html: &str) -> String {
    static RES: OnceLock<[Regex; 4]> = OnceLock::new();
    let res = RES.get_or_init(|| {
        [
            Regex::new(r#""secToken"\s*:\s*"([^"]+)""#).unwrap(),
            Regex::new(r#""sec_token"\s*:\s*"([^"]+)""#).unwrap(),
            Regex::new(r#"SEC_TOKEN['"]?\s*[:=]\s*['"]([^'"]+)['"]"#).unwrap(),
            Regex::new(r#"sec(?:_t|T)oken['"]?\s*[:=]\s*['"]([^'"]+)['"]"#).unwrap(),
        ]
    });
    res.iter()
        .find_map(|re| re.captures(html).map(|c| c[1].trim().to_string()).filter(|s| !s.is_empty()))
        .unwrap_or_default()
}

fn resolve_sec_token(ctx: &ProbeContext, cookie: &str, variant: &Variant) -> Result<String, ProbeError> {
    ctx.cancel.check()?;
    let html = Request::get(variant.dashboard_url)
        .header("Accept", "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8")
        .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .header("Cookie", cookie)
        .header("Referer", format!("{}/", variant.gateway_origin))
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("Sec-Fetch-Site", "same-origin")
        .header("Sec-Fetch-Mode", "navigate")
        .header("Sec-Fetch-Dest", "document")
        .timeout_ms(SEC_TOKEN_TIMEOUT_MS);
    match send_text(ctx, html) {
        Ok((true, _, text)) => {
            let token = sec_token_from_html(&text);
            if !token.is_empty() {
                return Ok(token);
            }
        }
        Err(e) if e.is_abort() => return Err(e),
        _ => {}
    }
    ctx.cancel.check()?;
    let info = Request::get(format!("{}/tool/user/info.json", variant.gateway_origin))
        .header("Accept", "application/json, text/plain, */*")
        .header("Cookie", cookie)
        .header("Referer", format!("{}/", variant.gateway_origin))
        .header("User-Agent", BROWSER_USER_AGENT)
        .timeout_ms(SEC_TOKEN_TIMEOUT_MS);
    match send_text(ctx, info) {
        Ok((true, _, text)) => {
            if let Ok(v) = serde_json::from_str::<Value>(&text) {
                let token = first_string(&expand_embedded_json(&v), SEC_TOKEN_KEYS);
                if !token.is_empty() {
                    return Ok(token);
                }
            }
        }
        Err(e) if e.is_abort() => return Err(e),
        _ => {}
    }
    Ok(cookie_value(cookie, "sec_token"))
}

fn fetch_team_summary(
    ctx: &ProbeContext,
    action: &str,
    cookie: &str,
    variant: &Variant,
    sec: &str,
    timeout: u64,
) -> Result<Value, ProbeError> {
    let url = format!("{}/data/api.json?action={action}&product={BSS_SERVICE_CODE}&_tag=", variant.quota_origin);
    let params = json!({ "ProductCode": variant.product_code }).to_string();
    let mut pairs = vec![
        ("product", BSS_SERVICE_CODE),
        ("action", action),
        ("params", params.as_str()),
        ("region", variant.region_id),
    ];
    if !sec.is_empty() {
        pairs.push(("sec_token", sec));
    }
    let request =
        console_request(&url, cookie, variant, "*/*").body(form_encode(&pairs).into_bytes()).timeout_ms(timeout);
    let (ok, status, text) = send_text(ctx, request)?;
    if !ok {
        return Err(http_status_error(status));
    }
    parse_console_body(&text)
}

fn uuid_v4() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seed = format!(
        "{}:{}:{}",
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0),
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let h = tm_core::limits::util::sha256_hex(&seed);
    let variant = ((u8::from_str_radix(&h[16..18], 16).unwrap_or(0) & 0x3f) | 0x80) as u32;
    format!("{}-{}-4{}-{:02x}{}-{}", &h[0..8], &h[8..12], &h[13..16], variant, &h[18..20], &h[20..32])
}

fn personal_api_url(variant: &Variant, api: &str) -> String {
    format!(
        "{}/data/api.json?{}",
        variant.quota_origin,
        form_encode(&[
            ("action", variant.personal_api_action),
            ("product", PERSONAL_CONSOLE_PRODUCT),
            ("api", api),
            ("_v", "undefined")
        ])
    )
}

fn fetch_personal_api(
    ctx: &ProbeContext,
    cookie: &str,
    variant: &Variant,
    api: &str,
    sec: &str,
    data: Map<String, Value>,
) -> Result<Value, ProbeError> {
    let host = variant.gateway_origin.trim_start_matches("https://");
    let mut cornerstone = json!({
        "feTraceId": uuid_v4(), "feURL": variant.dashboard_url, "protocol": "V2", "console": "ONE_CONSOLE",
        "productCode": "p_efm", "switchUserType": 3, "domain": host, "consoleSite": variant.personal_console_site,
        "userNickName": "", "userPrincipalName": "", "xsp_lang": "en-US"
    });
    let anonymous = cookie_value(cookie, "cna");
    if !anonymous.is_empty() {
        cornerstone["X-Anonymous-Id"] = json!(anonymous);
    }
    let mut data = data;
    data.insert("cornerstoneParam".into(), cornerstone);
    let params = json!({ "Api": api, "V": "1.0", "Data": data }).to_string();
    let mut pairs = vec![
        ("product", PERSONAL_CONSOLE_PRODUCT),
        ("action", variant.personal_api_action),
        ("region", variant.region_id),
        ("language", "en-US"),
        ("params", params.as_str()),
    ];
    if !sec.is_empty() {
        pairs.push(("sec_token", sec));
    }
    let request =
        console_request(&personal_api_url(variant, api), cookie, variant, "application/json, text/plain, */*")
            .body(form_encode(&pairs).into_bytes())
            .timeout_ms(FETCH_TIMEOUT_MS);
    let (ok, status, text) = send_text(ctx, request)?;
    if !ok {
        return Err(http_status_error(status));
    }
    parse_console_body(&text)
}

fn fetch_personal_usage(
    ctx: &ProbeContext,
    cookie: &str,
    variant: &Variant,
    sec: &str,
) -> Result<PersonalUsage, ProbeError> {
    let optional = |api: &str, data: Map<String, Value>| match fetch_personal_api(ctx, cookie, variant, api, sec, data)
    {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.is_abort() => Err(e),
        Err(_) => Ok(None),
    };
    let mut commodity = Map::new();
    commodity.insert("commodityCode".into(), json!(variant.product_code));
    let subscription = optional(PERSONAL_SUBSCRIPTION_API, commodity)?;
    let quota = optional(PERSONAL_QUOTA_CONFIG_API, Map::new())?;
    let mut last: Option<ProbeError> = None;
    for attempt in 0..PERSONAL_USAGE_MAX_ATTEMPTS {
        ctx.cancel.check()?;
        if attempt > 0 {
            let until = Instant::now() + Duration::from_millis(PERSONAL_USAGE_RETRY_MS);
            while Instant::now() < until {
                ctx.cancel.check()?;
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let usage = fetch_personal_api(ctx, cookie, variant, PERSONAL_USAGE_API, sec, Map::new())?;
        match parse_personal_usage(&usage, subscription.as_ref(), quota.as_ref()) {
            Ok(u) => return Ok(u),
            Err(e) if e.status == "windowsUnavailable" => last = Some(e),
            Err(e) => return Err(e),
        }
    }
    Err(status_error(
        "unavailable",
        &last.map(|e| e.message).unwrap_or_else(|| "Alibaba Token Plan usage is unavailable".into()),
    ))
}

// ---------------------------------------------------------------------------
// Bailian CLI (`cli.js`)
// ---------------------------------------------------------------------------

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// `existingBailianCli(env)` (POSIX layout; npm's Windows shim entry is not
/// ported).
pub fn existing_bailian_cli(env: &Env) -> Option<PathBuf> {
    let win = cfg!(windows);
    let path = if env_get(env, "PATH").is_empty() { env_get(env, "Path") } else { env_get(env, "PATH") };
    let mut dirs: Vec<PathBuf> =
        path.split(if win { ';' } else { ':' }).filter(|s| !s.is_empty()).map(PathBuf::from).collect();
    let home = if env_get(env, "HOME").is_empty() { env_get(env, "USERPROFILE") } else { env_get(env, "HOME") };
    if !home.is_empty() {
        dirs.push(Path::new(home).join(".local").join("bin"));
    }
    if !win {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin"].map(PathBuf::from));
    }
    let name = if win { "bl.exe" } else { "bl" };
    dirs.into_iter().filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|b| is_executable(b))
}

/// `cliEnvironment(env, variant)`: the CLI's own login, nothing else.
pub fn cli_environment(env: &Env, variant: &Variant) -> Env {
    const ALLOWED: &[&str] = &[
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SystemRoot",
        "XDG_CONFIG_HOME",
        "BAILIAN_CONFIG_DIR",
        "DO_NOT_TRACK",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "TZ",
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "NO_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
        "no_proxy",
    ];
    let mut out: Env =
        env.iter().filter(|(k, _)| ALLOWED.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    if cfg!(windows)
        && !out.contains_key("DO_NOT_TRACK")
        && let Some((_, v)) = env.iter().find(|(k, _)| k.eq_ignore_ascii_case("DO_NOT_TRACK"))
    {
        out.insert("DO_NOT_TRACK".into(), v.clone());
    }
    out.insert("NO_UPDATE_NOTIFIER".into(), "1".into());
    if let Some(p) = env.get("Path")
        && !out.contains_key("PATH")
    {
        out.insert("PATH".into(), p.clone());
    }
    if !variant.personal {
        let base =
            if variant.id == "intl" { "https://dashscope-intl.aliyuncs.com" } else { "https://dashscope.aliyuncs.com" };
        out.insert("BAILIAN_BASE_URL".into(), base.into());
        out.insert("DASHSCOPE_BASE_URL".into(), base.into());
    }
    out
}

fn invalid_output() -> ProbeError {
    ProbeError::unavailable("Bailian CLI returned unsupported quota data")
}

/// `validatePersonalCLIUsage(value)`: native ratios in [0, 1] only.
pub fn validate_personal_cli_usage(value: &Value) -> Result<(), ProbeError> {
    let Some(map) = value.as_object() else {
        if let Some(a) = value.as_array() {
            for item in a {
                validate_personal_cli_usage(item)?;
            }
        }
        return Ok(());
    };
    for (key, item) in map {
        let lower = key.to_lowercase();
        let windowed = ["per5hour", "per1week", "per1month"].iter().any(|p| lower.starts_with(p));
        if windowed && !item.is_null() {
            if lower.ends_with("percentage")
                && ["per5hourpercentage", "per1weekpercentage", "per1monthpercentage"].contains(&lower.as_str())
            {
                let ok = item.as_f64().is_some_and(|n| n.is_finite() && (0.0..=1.0).contains(&n)) && item.is_number();
                if !ok {
                    return Err(invalid_output());
                }
            }
            if ["per5hourresettime", "per1weekresettime", "per1monthresettime"].contains(&lower.as_str()) {
                let ok =
                    item.as_f64().is_some_and(|n| n.is_finite() && (0.0..=8.64e15).contains(&n)) && item.is_number();
                if !ok {
                    return Err(invalid_output());
                }
            }
        }
        validate_personal_cli_usage(item)?;
    }
    Ok(())
}

enum CliResult {
    Usage(String),
    Summary(TeamSummary),
}

fn fetch_bailian_cli(ctx: &ProbeContext, variant: &Variant) -> Result<Option<CliResult>, ProbeError> {
    let Some(command) = existing_bailian_cli(&ctx.env) else { return Ok(None) };
    let routed = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    let mut env = cli_environment(&routed, variant);
    let command_dir = command.parent().map(Path::to_path_buf).unwrap_or_default();
    let delimiter = if cfg!(windows) { ";" } else { ":" };
    let absolute: Vec<&str> = env
        .get("PATH")
        .map(String::as_str)
        .unwrap_or("")
        .split(delimiter)
        .filter(|p| Path::new(p).is_absolute())
        .collect();
    let path = if absolute.is_empty() { command_dir.to_string_lossy().into_owned() } else { absolute.join(delimiter) };
    env.insert("PATH".into(), path);
    if let Some(dir) = env.get("BAILIAN_CONFIG_DIR").cloned()
        && !Path::new(&dir).is_absolute()
    {
        let resolved = std::path::absolute(&dir).unwrap_or_else(|_| PathBuf::from(&dir));
        env.insert("BAILIAN_CONFIG_DIR".into(), resolved.to_string_lossy().into_owned());
    }
    let dir_text = command_dir.to_string_lossy().into_owned();
    if !cfg!(windows) && !env["PATH"].split(':').any(|p| p == dir_text) && is_executable(&command_dir.join("node")) {
        let joined = if env["PATH"].is_empty() { dir_text.clone() } else { format!("{}:{dir_text}", env["PATH"]) };
        env.insert("PATH".into(), joined);
    }
    let deadline = Instant::now() + Duration::from_millis(CLI_TIMEOUT_MS);
    let tmp = std::env::temp_dir();
    let command_text = command.to_string_lossy().into_owned();
    let run = |args: &[&str]| -> Result<String, ProbeError> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ProbeError::unavailable("Bailian CLI quota deadline exceeded"));
        }
        let out = run_process(
            &ProcessSpec {
                command: &command_text,
                args: args.iter().map(|s| s.to_string()).collect(),
                env: env.clone(),
                cwd: Some(&tmp),
                timeout: left,
                max_output: 64 * 1024,
            },
            &ctx.cancel,
        )?;
        match out.code {
            Some(0) => Ok(out.stdout),
            Some(3) => Err(status_error("notConfigured", "Bailian CLI is not logged in")),
            _ => Err(ProbeError::unavailable("Bailian CLI exited unsuccessfully")),
        }
    };
    if variant.personal {
        let site = if variant.id == "cn-personal" { "domestic" } else { "international" };
        return run(&[
            "console",
            "call",
            "--api",
            PERSONAL_USAGE_API,
            "--data",
            "{}",
            "--console-region",
            variant.region_id,
            "--console-site",
            site,
            "--output",
            "json",
        ])
        .map(|t| Some(CliResult::Usage(t)));
    }
    let now = now_ms() as f64;
    let mut seats: Vec<String> = Vec::new();
    let mut ends: Vec<f64> = Vec::new();
    let mut expected: Option<i64> = None;
    let (mut active, mut total, mut remaining) = (0, 0.0, 0.0);
    for page_no in 1..=(MAX_SEATS / PAGE_SIZE) {
        let page: Value = serde_json::from_str(&run(&[
            "token-plan",
            "list-seats",
            "--page-no",
            &page_no.to_string(),
            "--page-size",
            &PAGE_SIZE.to_string(),
            "--output",
            "json",
        ])?)
        .map_err(|_| invalid_output())?;
        let data = page.get("Data").filter(|d| d.is_object()).ok_or_else(invalid_output)?;
        let items = data.get("Items").and_then(Value::as_array).ok_or_else(invalid_output)?;
        let int = |k: &str| data.get(k).and_then(Value::as_i64).filter(|_| data[k].is_i64() || data[k].is_u64());
        let page_total = int("Total").filter(|t| (0..=MAX_SEATS).contains(t)).ok_or_else(invalid_output)?;
        if page.get("Success") != Some(&Value::Bool(true))
            || int("PageNo") != Some(page_no)
            || int("PageSize") != Some(PAGE_SIZE)
            || items.len() as i64 > PAGE_SIZE
            || expected.is_some_and(|e| e != page_total)
        {
            return Err(invalid_output());
        }
        expected = Some(page_total);
        for seat in items {
            let id = seat.get("SeatId").and_then(Value::as_str).filter(|s| !s.is_empty()).ok_or_else(invalid_output)?;
            let status = seat.get("Status").and_then(Value::as_str).ok_or_else(invalid_output)?;
            if seats.iter().any(|s| s == id) {
                return Err(invalid_output());
            }
            seats.push(id.to_string());
            if status != "NORMAL" {
                continue;
            }
            let (start, end) =
                (seat.get("StartTime").and_then(Value::as_f64), seat.get("EndTime").and_then(Value::as_f64));
            let (Some(start), Some(end)) = (start, end) else { return Err(invalid_output()) };
            if start <= 0.0 || end <= start {
                return Err(invalid_output());
            }
            if now < start || now >= end {
                continue;
            }
            active += 1;
            let equities = seat.get("EquityList").and_then(Value::as_array).ok_or_else(invalid_output)?;
            let credits: Vec<&Value> =
                equities.iter().filter(|e| e.get("EquityType").and_then(Value::as_str) == Some("CREDITS")).collect();
            if credits.len() != 1 {
                return Err(invalid_output());
            }
            let f = |k: &str| credits[0].get(k).and_then(Value::as_f64);
            let (Some(cs), Some(ce), Some(limit), Some(left)) =
                (f("CycleStartTime"), f("CycleEndTime"), f("CycleTotalValue"), f("CycleSurplusValue"))
            else {
                return Err(invalid_output());
            };
            if cs <= 0.0 || cs > now || ce <= now || ce > 8.64e15 || limit < 0.0 || left < 0.0 || left > limit {
                return Err(invalid_output());
            }
            total += limit;
            remaining += left;
            if !ends.contains(&ce) {
                ends.push(ce);
            }
        }
        if seats.len() as i64 > page_total {
            return Err(invalid_output());
        }
        if seats.len() as i64 == page_total {
            if active == 0 {
                return Ok(Some(CliResult::Summary(TeamSummary {
                    plan_name: "Token Plan".into(),
                    ..Default::default()
                })));
            }
            if total <= 0.0 {
                return Err(invalid_output());
            }
            return Ok(Some(CliResult::Summary(TeamSummary {
                uid: String::new(),
                plan_name: "Token Plan".into(),
                used: Some(total - remaining),
                total: Some(total),
                remaining: Some(remaining),
                subscriptions: None,
                resets_at: (ends.len() == 1).then(|| iso_from_ms(ends[0] as i64)),
            })));
        }
        if items.len() as i64 != PAGE_SIZE {
            return Err(invalid_output());
        }
    }
    Err(invalid_output())
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn identity_part(key: &str, email: &str, name: &str, label: &str) -> String {
    [("accountKey", key), ("email", email), ("name", name), ("label", label)]
        .iter()
        .find_map(|(n, v)| {
            let v = v.trim().to_lowercase();
            (!v.is_empty()).then(|| format!("{n}:{v}"))
        })
        .unwrap_or_default()
}

/// `selectedAlibabaResult`: one selected login retires the previous rows of
/// the same variant.
fn selected_result(row: Value, options: &ProbeOptions, probe: bool) -> Vec<Value> {
    if probe {
        return vec![row];
    }
    let s = |k: &str| row.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let identity = identity_part(&s("accountKey"), "", "", &s("accountLabel"));
    let region = s("region");
    let mut out = vec![row.clone()];
    for prev in options
        .previous_limits
        .iter()
        .filter(|r| r.provider == "alibaba" && (r.region.is_empty() || r.region == region))
    {
        if identity_part(&prev.account_key, &prev.account_email, &prev.account_name, &prev.account_label) == identity {
            continue;
        }
        out.push(json!({
            "provider": "alibaba", "accountKey": prev.account_key, "accountName": prev.account_name,
            "accountEmail": prev.account_email, "accountLabel": prev.account_label, "region": prev.region, "removed": true,
            "replacementAccount": { "accountKey": s("accountKey"), "accountLabel": s("accountLabel"), "region": region }
        }));
    }
    out
}

fn status_row(status: &str, updated_at: &str, variant: &Variant, source: &str) -> Value {
    let mut r = json!({ "provider": "alibaba", "source": source, "status": status, "updatedAt": updated_at, "windows": [], "region": variant.id });
    if variant.personal {
        r["workspaceKind"] = json!("personal");
    }
    r
}

fn reading_row(source: &str, updated_at: &str, variant: &Variant, uid: &str, plan: &str, windows: Vec<Value>) -> Value {
    let mut r = json!({
        "provider": "alibaba", "source": source, "status": "ok", "updatedAt": updated_at,
        "accountKey": if uid.is_empty() { String::new() } else { hash_key(&["alibaba", uid]) },
        "accountLabel": plan, "planLabel": plan, "windows": windows, "region": variant.id
    });
    if variant.personal {
        r["workspaceKind"] = json!("personal");
    }
    r
}

/// `fetchAlibabaLimits(options, deps)`; `probe` is a credential-save check.
pub fn fetch_alibaba_limits(options: &ProbeOptions, ctx: &ProbeContext, probe: bool) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_from_ms(now_ms());
    let variant = variant_config(alibaba_variant(&setting_raw(&options.settings, "alibabaVariant"), &ctx.env));
    let saved = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    let lane = setting_raw(&options.settings, "alibabaLane");
    let source = if saved {
        "web".to_string()
    } else if lane.is_empty() {
        "auto".into()
    } else {
        lane
    };
    let cookie = if source == "cli" { String::new() } else { alibaba_cookie(&ctx.env, &options.settings) };

    if !probe && source != "web" && !saved {
        ctx.cancel.check()?;
        let attempt = fetch_bailian_cli(ctx, variant).and_then(|result| {
            Ok(match result {
                None => None,
                Some(CliResult::Usage(text)) => {
                    let payload = parse_console_body(&text)?;
                    validate_personal_cli_usage(&payload)?;
                    let usage = parse_personal_usage(&payload, None, None)?;
                    Some(reading_row(
                        "cli",
                        &updated_at,
                        variant,
                        &usage.uid,
                        &usage.plan_name,
                        personal_windows(&usage),
                    ))
                }
                Some(CliResult::Summary(summary)) => Some(reading_row(
                    "cli",
                    &updated_at,
                    variant,
                    &summary.uid,
                    &summary.plan_name,
                    team_windows(&summary),
                )),
            })
        });
        match attempt {
            Ok(Some(row)) => return Ok(selected_result(row, options, probe)),
            Ok(None) => {}
            Err(error) => {
                if error.is_abort() || ctx.cancel.is_cancelled() {
                    return Err(error);
                }
                ctx.note_failure(&error, "cli", "");
                if cookie.is_empty() {
                    let status = if error.status == "windowsUnavailable" {
                        "unavailable"
                    } else {
                        error.provider_status().as_str()
                    };
                    return Ok(vec![status_row(status, &updated_at, variant, "cli")]);
                }
            }
        }
    }
    if cookie.is_empty() {
        return Ok(vec![status_row(
            "notConfigured",
            &updated_at,
            variant,
            if source == "cli" { "cli" } else { "web" },
        )]);
    }
    let result = (|| -> Result<Vec<Value>, ProbeError> {
        ctx.cancel.check()?;
        let sec = resolve_sec_token(ctx, &cookie, variant)?;
        if variant.personal {
            let usage = fetch_personal_usage(ctx, &cookie, variant, &sec)?;
            let row = reading_row("web", &updated_at, variant, &usage.uid, &usage.plan_name, personal_windows(&usage));
            return Ok(selected_result(row, options, probe));
        }
        let payload = fetch_team_summary(ctx, SUBSCRIPTION_SUMMARY_ACTION, &cookie, variant, &sec, FETCH_TIMEOUT_MS)?;
        let summary = parse_team_summary(&payload)?;
        let mut windows = team_windows(&summary);
        if !windows.is_empty() && summary.resets_at.is_none() && !probe {
            let reset =
                match fetch_team_summary(ctx, SEAT_SUMMARY_ACTION, &cookie, variant, &sec, SEAT_SUMMARY_TIMEOUT_MS) {
                    Ok(p) => team_seat_reset_at(&p, variant.product_code, now_ms()),
                    Err(e) if e.is_abort() || ctx.cancel.is_cancelled() => return Err(e),
                    Err(_) => None,
                };
            windows[0]["resetsAt"] = json!(reset);
        }
        Ok(selected_result(
            reading_row("web", &updated_at, variant, &summary.uid, &summary.plan_name, windows),
            options,
            probe,
        ))
    })();
    match result {
        Ok(rows) => Ok(rows),
        Err(error) if error.is_abort() || ctx.cancel.is_cancelled() => Err(error),
        Err(error) => {
            let status =
                if error.status == "windowsUnavailable" { "unavailable" } else { error.provider_status().as_str() };
            Ok(vec![status_row(status, &updated_at, variant, "web")])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};

    const REAL_MAINLAND_TEAM_BODY: &str = r#"{"code":"200","data":{"Data":{"Uid":123456,"TotalSurplusValue":"239673.78313","TotalCount":1,"TotalValue":"250000","ProductCode":"sfm_tokenplanteams_dp_cn","NearestExpireDate":1790582400000},"Success":true}}"#;

    fn web_opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("alibabaLane".into(), json!("web"));
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    #[test]
    fn cookie_and_variant_normalization() {
        assert_eq!(normalize_alibaba_cookie_header(" 'Cookie: a=1; b=2' "), "a=1; b=2");
        assert_eq!(normalize_alibaba_cookie_header("https://x.test/?spm=abc"), "");
        assert_eq!(normalize_alibaba_cookie_header("nothing"), "");
        assert_eq!(alibaba_variant("INTL-personal", &Env::new()), "intl-personal");
        assert_eq!(
            alibaba_variant("", &[("ALIBABA_TOKEN_PLAN_VARIANT".to_string(), "intl".to_string())].into()),
            "intl"
        );
        assert_eq!(alibaba_variant("mars", &Env::new()), "cn");
        let env: Env = [("ALIBABA_TOKEN_PLAN_COOKIE".to_string(), "e=1".to_string())].into();
        assert_eq!(alibaba_cookie(&env, &web_opts(&[("alibabaCookie", "o=2")]).settings), "o=2");
        assert_eq!(alibaba_cookie(&env, &Map::new()), "e=1");
    }

    #[test]
    fn parses_the_captured_team_payload() {
        let summary = parse_team_summary(&parse_console_body(REAL_MAINLAND_TEAM_BODY).unwrap()).unwrap();
        assert_eq!(summary.uid, "123456");
        assert_eq!(
            (summary.total, summary.remaining, summary.subscriptions),
            (Some(250000.0), Some(239673.78313), Some(1.0))
        );
        assert!((summary.used.unwrap() - 10326.21687).abs() < 1e-6);
        assert_eq!((summary.plan_name.as_str(), summary.resets_at.as_deref()), ("Token Plan", None));
        let nested = parse_console_body(&json!({ "data": "{\"Data\":{\"TotalValue\":5}}" }).to_string()).unwrap();
        assert_eq!(parse_team_summary(&nested).unwrap().total, Some(5.0));
        let reset =
            parse_team_summary(&json!({ "data": { "TotalValue": 1, "CycleEndTime": "2026-08-01 00:00:00" } })).unwrap();
        assert_eq!(reset.resets_at.as_deref(), Some("2026-07-31T16:00:00.000Z"));
    }

    #[test]
    fn error_envelopes_map_to_statuses() {
        assert_eq!(parse_console_body("<html><body>Please login</body></html>").unwrap_err().status, "unauthorized");
        let stale =
            json!({ "code": "PostonlyOrTokenError", "message": "request has expired", "successResponse": false })
                .to_string();
        assert_eq!(parse_console_body(&stale).unwrap_err().status, "unauthorized");
        let workspace =
            json!({ "data": { "success": false, "errorCode": "Workspace.NotAuthorised", "errorMsg": "no" } })
                .to_string();
        assert_eq!(parse_console_body(&workspace).unwrap_err().status, "unavailable");
        assert_eq!(parse_console_body(&json!({ "code": 429 }).to_string()).unwrap_err().status, "sourceRateLimited");
        assert!(parse_console_body(&json!({ "code": "200", "data": {} }).to_string()).is_ok());
        assert_eq!(sec_token_from_html("window.ALIYUN_CONSOLE_CONFIG = { SEC_TOKEN: 'tok-1' }"), "tok-1");
    }

    #[test]
    fn parses_personal_usage() {
        let usage = parse_personal_usage(
            &json!({ "data": { "DataV2": { "data": { "success": true, "data": {
                "per5HourPercentage": 0.25, "per5HourResetTime": 1784813220000u64,
                "per1WeekPercentage": 0.10007527475, "per1WeekResetTime": 1785234900000u64 } } } }, "successResponse": true }),
            Some(&json!({ "data": { "specCode": "pro" } })),
            Some(&json!({ "data": { "pro": { "five_hour": 1000, "weekly": 20000 } } })),
        )
        .unwrap();
        assert_eq!(usage.plan_name, "Pro");
        assert_eq!(usage.five_hour, (Some(25.0), Some(1000.0), Some(iso_from_ms(1784813220000))));
        assert!((usage.weekly.0.unwrap() - 10.007527475).abs() < 1e-9);
        assert_eq!(usage.weekly.1, Some(20000.0));
        let monthly = parse_personal_usage(&json!({ "per1MonthPercentage": 0.5 }), None, None).unwrap();
        let w = personal_windows(&monthly);
        assert_eq!((w.len(), w[0]["kind"].as_str(), w[0]["windowMinutes"].as_i64()), (1, Some("billing"), Some(43200)));
        assert_eq!(parse_personal_usage(&json!({}), None, None).unwrap_err().status, "windowsUnavailable");
        assert!(validate_personal_cli_usage(&json!({ "data": { "per5HourPercentage": 1.5 } })).is_err());
        assert!(validate_personal_cli_usage(&json!({ "data": { "per5HourPercentage": 0.5 } })).is_ok());
    }

    #[test]
    fn team_fetch_posts_the_summary_with_a_bare_origin_referer() {
        let fx = FixtureTransport::new();
        let v = &VARIANTS[0];
        fx.respond(v.dashboard_url, Ok(Response::new(200, vec![], b"<html>\"secToken\":\"tok\"</html>".to_vec())));
        let summary_url =
            format!("{}/data/api.json?action=GetSubscriptionSummary&product=BssOpenAPI-V3&_tag=", v.quota_origin);
        fx.respond(&summary_url, Ok(Response::new(200, vec![], REAL_MAINLAND_TEAM_BODY.as_bytes().to_vec())));
        let seat_url =
            format!("{}/data/api.json?action=GetSeatSubscriptionSummary&product=BssOpenAPI-V3&_tag=", v.quota_origin);
        let future = iso_from_ms(now_ms() + 86_400_000);
        fx.respond_json(
            &seat_url,
            200,
            &json!({ "data": { "Data": { "ProductCode": v.product_code,
            "SubscriptionGroupList": [{ "NextCycleFlushTime": future }, { "NextCycleFlushTime": future }] } } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        let rows =
            fetch_alibaba_limits(&web_opts(&[("alibabaCookie", "login_aliyunid_csrf=c1; a=b")]), &ctx, false).unwrap();
        let row = &rows[0];
        assert_eq!(
            (row["status"].as_str(), row["source"].as_str(), row["region"].as_str()),
            (Some("ok"), Some("web"), Some("cn"))
        );
        assert_eq!(row["accountKey"], hash_key(&["alibaba", "123456"]));
        assert_eq!(
            (row["windows"][0]["limit"].as_f64(), row["windows"][0]["productId"].as_str()),
            (Some(250000.0), Some("token-plan-team"))
        );
        assert_eq!(row["windows"][0]["resetsAt"], json!(future));
        let reqs = fx.requests.lock().unwrap();
        let post = reqs.iter().find(|r| r.url == summary_url).unwrap();
        assert!(post.headers.iter().any(|(k, v)| k == "Referer" && v == "https://bailian.console.aliyun.com/"));
        assert!(post.headers.iter().any(|(k, v)| k == "x-csrf-token" && v == "c1"));
        let body = String::from_utf8(post.body.clone().unwrap()).unwrap();
        assert!(body.contains("sec_token=tok") && body.contains("region=cn-beijing"));
        assert!(body.contains("params=%7B%22ProductCode%22%3A%22sfm_tokenplanteams_dp_cn%22%7D"));
        assert!(normalized_ok(row));
    }

    fn normalized_ok(row: &Value) -> bool {
        tm_core::limits::normalize_limit_provider(row).is_some()
    }

    #[test]
    fn personal_fetch_reads_rolling_windows_and_maps_failures() {
        let fx = FixtureTransport::new();
        let v = variant_config("intl-personal");
        let usage_url = personal_api_url(v, PERSONAL_USAGE_API);
        fx.respond_json(
            &usage_url,
            200,
            &json!({ "data": { "per1MonthPercentage": 0.4, "per1MonthResetTime": 1790000000000u64, "uid": "u9" } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), fx.clone());
        let rows = fetch_alibaba_limits(
            &web_opts(&[("alibabaCookie", "a=b"), ("alibabaVariant", "intl-personal")]),
            &ctx,
            false,
        )
        .unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["workspaceKind"].as_str()), (Some("ok"), Some("personal")));
        assert_eq!(rows[0]["accountKey"], hash_key(&["alibaba", "u9"]));
        assert!(fx.requests.lock().unwrap().iter().any(|r| r.url.starts_with(
            "https://bailian-singapore-cs.alibabacloud.com/data/api.json?action=IntlBroadScopeAspnGateway"
        )));
        let fx = FixtureTransport::new();
        let summary_url = format!(
            "{}/data/api.json?action=GetSubscriptionSummary&product=BssOpenAPI-V3&_tag=",
            VARIANTS[0].quota_origin
        );
        fx.respond(&summary_url, Ok(Response::new(401, vec![], Vec::new())));
        let ctx = ProbeContext::for_test(Env::new(), fx);
        let rows = fetch_alibaba_limits(&web_opts(&[("alibabaCookie", "a=b")]), &ctx, false).unwrap();
        assert_eq!(rows[0]["status"], "unauthorized");
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(fetch_alibaba_limits(&web_opts(&[]), &ctx, false).unwrap()[0]["status"], "notConfigured");
    }

    #[cfg(unix)]
    #[test]
    fn slot_snapshot_routes_lanes() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let seen = std::sync::Mutex::new(Vec::new());
        let collect = |o: &ProbeOptions, _: &ProbeContext| {
            seen.lock()
                .unwrap()
                .push((setting_raw(&o.settings, "alibabaLane"), setting_raw(&o.settings, "alibabaVariant")));
            Ok(vec![
                json!({ "provider": "alibaba", "source": "web", "accountKey": "w", "status": "ok", "windows": [] }),
            ])
        };
        let provider = AlibabaLimits;
        // A scope naming an account the CLI never proved reads only the web lane.
        let o = ProbeOptions {
            refresh_scope: Some(tm_core::limits::RefreshScope {
                account_key: "w".into(),
                region: "intl".into(),
                ..tm_core::limits::RefreshScope::provider("alibaba")
            }),
            ..Default::default()
        };
        provider.fetch_account_slot_snapshot(&o, &ctx, &collect).unwrap().unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap().0, "web");
        // No saved slots: the local options (scope region as the variant).
        let o = ProbeOptions {
            refresh_scope: Some(tm_core::limits::RefreshScope {
                region: "intl".into(),
                ..tm_core::limits::RefreshScope::provider("alibaba")
            }),
            ..Default::default()
        };
        provider.fetch_account_slot_snapshot(&o, &ctx, &collect).unwrap().unwrap();
        assert_eq!(seen.lock().unwrap().last().unwrap(), &(String::new(), "intl".to_string()));
        // A credential probe goes straight to the generic fetcher.
        let mut probe_ctx = ctx.clone();
        probe_ctx.credential_probe = true;
        provider.fetch_account_slot_snapshot(&ProbeOptions::default(), &probe_ctx, &collect).unwrap().unwrap();
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[test]
    fn cli_lane_sums_active_seats() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tm-alibaba-cli-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        let now = now_ms();
        let page = json!({ "Success": true, "Data": { "Total": 1, "PageNo": 1, "PageSize": 10, "Items": [{
            "SeatId": "s1", "Status": "NORMAL", "StartTime": now - 1000, "EndTime": now + 86_400_000,
            "EquityList": [{ "EquityType": "CREDITS", "CycleStartTime": now - 1000, "CycleEndTime": now + 3_600_000,
                "CycleTotalValue": 100, "CycleSurplusValue": 40 }] }] } });
        let script = dir.join("bl");
        std::fs::write(&script, format!("#!/bin/sh\ncat <<'EOF'\n{page}\nEOF\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let env: Env = [("PATH".to_string(), format!("{}:/usr/bin:/bin", dir.to_string_lossy()))].into();
        let ctx = ProbeContext::for_test(env, FixtureTransport::new());
        let rows = fetch_alibaba_limits(&ProbeOptions::default(), &ctx, false).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["source"].as_str()), (Some("ok"), Some("cli")));
        assert_eq!(
            (rows[0]["windows"][0]["used"].as_f64(), rows[0]["windows"][0]["remaining"].as_f64()),
            (Some(60.0), Some(40.0))
        );
        assert_eq!(rows[0]["windows"][0]["resetsAt"], iso_from_ms(now + 3_600_000));
    }
}
