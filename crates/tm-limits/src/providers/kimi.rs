//! Kimi limits (upstream `src/shared/providers/kimi/{account,limits}.js`).
//!
//! Two credential lanes in one account: the Kimi Code console API key
//! (`GET api.kimi.com/coding/v1/usages`) is primary; the web access token
//! (`kimi-auth`) reads the web console's GetUsages plus the membership stats
//! and only fills windows the Code API did not report.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, js_number_text, now_ms, round_to};

use super::codex::decode_jwt_payload;
use super::group_c_util::{clamp_percent, clean_secret, local_time_zone, num, setting_secret, to_iso};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, REQUEST_TIMEOUT};
use crate::http::{BROWSER_USER_AGENT, JsonOptions, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const KIMI_CODE_USAGES_URL: &str = "https://api.kimi.com/coding/v1/usages";
pub const KIMI_WEB_USAGES_URL: &str = "https://www.kimi.com/apiv2/kimi.gateway.billing.v1.BillingService/GetUsages";
pub const KIMI_MEMBERSHIP_STATS_URL: &str =
    "https://www.kimi.com/apiv2/kimi.gateway.membership.v2.MembershipService/GetSubscriptionStats";
const KIMI_KEY_NAMES: &[&str] = &["KIMI_CODE_API_KEY"];
const KIMI_WEB_TOKEN_NAMES: &[&str] = &["KIMI_AUTH_TOKEN", "KIMI_MANUAL_COOKIE"];
const KIMI_MEMBERSHIP_GRACE_MS: u64 = 2000;
const KIMI_SESSION_MAX_MINUTES: f64 = 6.0 * 60.0;
const KIMI_SESSION_WINDOW_MINUTES: f64 = 5.0 * 60.0;
const KIMI_WEEKLY_WINDOW_MINUTES: f64 = 7.0 * 24.0 * 60.0;

/// The Kimi provider.
#[derive(Default)]
pub struct KimiLimits;

impl KimiLimits {
    pub fn new() -> Self {
        KimiLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "kimi",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Alternative,
                    products: &["kimi"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["kimi"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("kimiApiKey").resolve(|env| kimi_token(env, "")),
            AccountField::credential("kimiWebAccessToken").resolve(|env| kimi_web_token(env, "")),
        ];
        decl.form_fields = vec![
            FormField { key: "kimiApiKey", required: false, secret: true },
            FormField { key: "kimiWebAccessToken", required: false, secret: true },
        ];
        decl.account_credential_keys = vec!["kimiApiKey", "kimiWebAccessToken"];
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for KimiLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_kimi_limits(options, ctx, KIMI_MEMBERSHIP_GRACE_MS)?])
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// `kimiToken(env, explicitKey)`.
pub fn kimi_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    KIMI_KEY_NAMES
        .iter()
        .filter_map(|n| env.get(*n))
        .map(|v| clean_secret(v))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len()).filter(|h| h.eq_ignore_ascii_case(prefix)).map(|_| &text[prefix.len()..])
}

fn token_chars_end(text: &str) -> usize {
    text.find(|c: char| c == ';' || c.is_whitespace() || c == '\'' || c == '"').unwrap_or(text.len())
}

/// `normalizeKimiWebToken`: a bare token, `Bearer …`, `access_token=…` or a
/// Cookie header carrying `kimi-auth`.
pub fn normalize_kimi_web_token(value: &str) -> String {
    let mut raw = clean_secret(value);
    if raw.is_empty() {
        return String::new();
    }
    if let Some(rest) = strip_prefix_ci(&raw, "authorization") {
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            raw = rest.trim_start().to_string();
        }
    }
    if let Some(rest) = strip_prefix_ci(&raw, "bearer")
        && rest.starts_with(char::is_whitespace)
    {
        raw = rest.trim_start().to_string();
    }
    let raw = raw.trim().to_string();
    // ^access_token\s*=\s*([^;\s'"]+)$
    if let Some(rest) = strip_prefix_ci(&raw, "access_token") {
        let rest = rest.trim_start();
        if let Some(rest) = rest.strip_prefix('=') {
            let value = rest.trim_start();
            let end = token_chars_end(value);
            if end > 0 && end == value.len() {
                return value.trim().to_string();
            }
        }
    }
    // (?:^|[;\s])kimi-auth=([^;\s'"]+)
    let lower = raw.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find("kimi-auth=").map(|i| i + from) {
        let boundary = i == 0 || matches!(raw.as_bytes()[i - 1], b';' | b' ' | b'\t' | b'\n' | b'\r');
        if boundary {
            let value = &raw[i + "kimi-auth=".len()..];
            let end = token_chars_end(value);
            if end > 0 {
                return value[..end].trim().to_string();
            }
        }
        from = i + 1;
    }
    let cookie_prefix = strip_prefix_ci(&raw, "cookie").is_some_and(|r| r.trim_start().starts_with(':'));
    let curl = strip_prefix_ci(&raw, "curl").is_some_and(|r| r.starts_with(char::is_whitespace));
    if cookie_prefix || curl || raw.contains(';') {
        return String::new();
    }
    raw
}

/// `kimiWebToken(env, explicitToken)`.
pub fn kimi_web_token(env: &Env, explicit: &str) -> String {
    let explicit = normalize_kimi_web_token(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    KIMI_WEB_TOKEN_NAMES
        .iter()
        .filter_map(|n| env.get(*n))
        .map(|v| normalize_kimi_web_token(v))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

const DETAIL_USED_KEYS: &[&str] = &[
    "used",
    "usedValue",
    "used_value",
    "usedAmount",
    "used_amount",
    "currentValue",
    "current_value",
    "consumed",
    "consumedValue",
    "consumed_value",
];
const DETAIL_LIMIT_KEYS: &[&str] = &[
    "limit",
    "limitValue",
    "limit_value",
    "total",
    "totalValue",
    "total_value",
    "quota",
    "quotaValue",
    "quota_value",
    "max",
    "maxValue",
    "max_value",
];
const DETAIL_REMAINING_KEYS: &[&str] = &["remaining", "remainingValue", "remaining_value"];
const DETAIL_PERCENT_KEYS: &[&str] =
    &["percent", "percentage", "usedPercent", "used_percent", "usagePercentage", "usage_percentage"];
const DETAIL_RESET_KEYS: &[&str] = &["resetTime", "reset_time", "resetAt", "reset_at"];
const WINDOW_DURATION_KEYS: &[&str] = &["duration", "windowDuration", "window_duration", "size", "value", "length"];
const WINDOW_UNIT_KEYS: &[&str] = &["timeUnit", "time_unit", "unit", "windowUnit", "window_unit"];
const LIMITS_ARRAY_KEYS: &[&str] = &["limits", "limitInfos", "limit_infos", "rateLimits", "rate_limits", "windows"];
const ENTRY_DETAIL_KEYS: &[&str] = &["detail", "usage", "quota"];
const ENTRY_WINDOW_KEYS: &[&str] = &["window", "period", "rateLimit", "rate_limit", "timeWindow", "time_window"];

fn kimi_window_minutes(duration: Option<f64>, unit: &str) -> Option<f64> {
    let amount = duration.filter(|a| *a > 0.0)?;
    let unit = unit.trim().to_uppercase();
    if unit.contains("MIN") {
        Some(amount)
    } else if unit.contains("HOUR") {
        Some(amount * 60.0)
    } else if unit.contains("DAY") {
        Some(amount * 24.0 * 60.0)
    } else if unit.contains("WEEK") {
        Some(amount * 7.0 * 24.0 * 60.0)
    } else if unit.contains("MONTH") {
        Some(amount * 30.0 * 24.0 * 60.0)
    } else {
        None
    }
}

fn classify_window(minutes: Option<f64>) -> &'static str {
    if minutes.is_some_and(|m| m <= KIMI_SESSION_MAX_MINUTES) { "session" } else { "weekly" }
}

fn classify_usage_name(name: &str) -> &'static str {
    let raw = name.to_lowercase();
    if ["hour", "小时", "時間", "시간"].iter().any(|w| raw.contains(w)) { "session" } else { "weekly" }
}

fn pick_number(obj: &Value, keys: &[&str]) -> Option<f64> {
    if !obj.is_object() {
        return None;
    }
    keys.iter().find_map(|k| num(obj.get(*k)))
}

fn pick_string(obj: &Value, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| obj.get(*k).and_then(Value::as_str))
        .find(|s| !s.trim().is_empty())
        .unwrap_or("")
        .to_string()
}

fn pick_raw<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    if !obj.is_object() {
        return None;
    }
    keys.iter().filter_map(|k| obj.get(*k)).find(|v| !v.is_null() && v.as_str() != Some(""))
}

fn first_array<'a>(body: &'a Value, keys: &[&str]) -> &'a [Value] {
    keys.iter().find_map(|k| body.get(*k).and_then(Value::as_array)).map(Vec::as_slice).unwrap_or(&[])
}

/// `firstObject`: a truthy object/array field, else the entry itself.
fn first_object<'a>(entry: &'a Value, keys: &[&str]) -> &'a Value {
    keys.iter().find_map(|k| entry.get(*k).filter(|v| v.is_object() || v.is_array())).unwrap_or(entry)
}

fn object_at<'a>(body: Option<&'a Value>, keys: &[&str]) -> Option<&'a Value> {
    let body = body?;
    keys.iter().find_map(|k| body.get(*k).filter(|v| v.is_object()))
}

fn used_percent_from_detail(detail: &Value) -> Option<f64> {
    if !detail.is_object() {
        return None;
    }
    let used = pick_number(detail, DETAIL_USED_KEYS);
    let limit = pick_number(detail, DETAIL_LIMIT_KEYS);
    if let (Some(used), Some(limit)) = (used, limit)
        && limit > 0.0
    {
        return Some(clamp_percent(used / limit * 100.0));
    }
    let remaining = pick_number(detail, DETAIL_REMAINING_KEYS);
    if let (Some(limit), Some(remaining)) = (limit, remaining)
        && limit > 0.0
    {
        return Some(clamp_percent((limit - remaining) / limit * 100.0));
    }
    pick_number(detail, DETAIL_PERCENT_KEYS).map(clamp_percent)
}

fn kind_label(kind: &str) -> &'static str {
    if kind == "session" { "5-hour" } else { "Weekly" }
}

#[derive(Debug, Clone)]
struct Entry {
    used_percent: f64,
    window_minutes: Option<f64>,
    resets_at: Option<String>,
    kind: &'static str,
}

fn limit_entries(body: &Value) -> Vec<Entry> {
    first_array(body, LIMITS_ARRAY_KEYS)
        .iter()
        .filter_map(|entry| {
            let detail = first_object(entry, ENTRY_DETAIL_KEYS);
            let used_percent = used_percent_from_detail(detail)?;
            let window = first_object(entry, ENTRY_WINDOW_KEYS);
            let duration = pick_number(window, WINDOW_DURATION_KEYS);
            let unit = pick_string(window, WINDOW_UNIT_KEYS);
            let reset = pick_raw(detail, DETAIL_RESET_KEYS).or_else(|| pick_raw(window, DETAIL_RESET_KEYS));
            Some(Entry {
                used_percent,
                window_minutes: kimi_window_minutes(duration, &unit),
                resets_at: to_iso(reset),
                kind: "",
            })
        })
        .collect()
}

fn classify_pair(a: &Entry, b: &Entry) -> [Entry; 2] {
    if let (Some(am), Some(bm)) = (a.window_minutes, b.window_minutes)
        && classify_window(Some(am)) != classify_window(Some(bm))
    {
        return [
            Entry { kind: classify_window(Some(am)), ..a.clone() },
            Entry { kind: classify_window(Some(bm)), ..b.clone() },
        ];
    }
    let (session, weekly) = if a.window_minutes.is_some() || b.window_minutes.is_some() {
        let a_first = match (a.window_minutes, b.window_minutes) {
            (_, None) => true,
            (Some(am), Some(bm)) => am <= bm,
            (None, Some(_)) => false,
        };
        if a_first { (a, b) } else { (b, a) }
    } else {
        (a, b)
    };
    [Entry { kind: "session", ..session.clone() }, Entry { kind: "weekly", ..weekly.clone() }]
}

fn raw_ratio_percent(value: Option<&Value>) -> Option<f64> {
    num(value).filter(|r| *r >= 0.0).map(|r| r * 100.0)
}

fn ratio_percent(value: Option<&Value>) -> Option<f64> {
    raw_ratio_percent(value).map(clamp_percent)
}

fn ratio_label(value: f64) -> String {
    js_number_text(round_to(value, 2))
}

/// `a ?? b`.
fn either<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| obj.get(*k)).find(|v| !v.is_null())
}

fn monthly_detail(raw_used: f64, raw_code: Option<f64>) -> String {
    match raw_code.map(|c| c.min(raw_used)) {
        None => String::new(),
        Some(code) => format!("Kimi {}% · Code {}%", ratio_label((raw_used - code).max(0.0)), ratio_label(code)),
    }
}

fn unwrap_data(raw: &Value) -> &Value {
    match raw.get("data") {
        Some(d) if d.is_object() || d.is_array() => d,
        _ => raw,
    }
}

/// `parseKimiUsage`: `{ windows }` from the Code API (or a GetUsages entry).
pub fn parse_kimi_usage(raw: &Value) -> Vec<Value> {
    let body = unwrap_data(raw);
    let mut windows: Vec<Value> = Vec::new();
    let mut seen: Vec<&str> = Vec::new();

    if let Some(usage) = body.get("usage").filter(|u| u.is_object() || u.is_array())
        && let Some(used_percent) = used_percent_from_detail(usage)
    {
        let name = pick_string(usage, &["name", "label", "title"]);
        let kind = classify_usage_name(&name);
        let reset = pick_raw(usage, &["reset_at", "resetAt", "resetTime", "reset_time"]);
        let label = if name.trim().is_empty() { kind_label(kind).to_string() } else { name.trim().to_string() };
        let mut window = json!({
            "kind": kind,
            "label": label,
            "usedPercent": used_percent,
            "remainingPercent": clamp_percent(100.0 - used_percent),
            "resetsAt": to_iso(reset),
            "showMeter": true
        });
        if kind == "weekly" {
            window["windowMinutes"] = json!(KIMI_WEEKLY_WINDOW_MINUTES);
        }
        windows.push(window);
        seen.push(kind);
    }

    let entries = limit_entries(body);
    let classified: Vec<Entry> = if entries.len() == 2 {
        classify_pair(&entries[0], &entries[1]).to_vec()
    } else {
        entries.into_iter().map(|e| Entry { kind: classify_window(e.window_minutes), ..e }).collect()
    };
    for entry in classified {
        if seen.contains(&entry.kind) {
            continue;
        }
        seen.push(entry.kind);
        let mut window = json!({
            "kind": entry.kind,
            "label": kind_label(entry.kind),
            "usedPercent": entry.used_percent,
            "remainingPercent": clamp_percent(100.0 - entry.used_percent),
            "showMeter": true
        });
        if let Some(m) = entry.window_minutes.filter(|m| *m != 0.0) {
            window["windowMinutes"] = json!(m);
        }
        if let Some(r) = entry.resets_at {
            window["resetsAt"] = json!(r);
        }
        windows.push(window);
    }

    let pools = object_at(Some(body), &["usages"]);
    if !seen.contains(&"session")
        && let Some(source) = object_at(pools, &["limit_5h"])
        && let Some(used_percent) = ratio_percent(either(source, &["used_ratio", "usedRatio"]))
    {
        seen.push("session");
        let mut window = json!({
            "kind": "session",
            "label": "5-hour",
            "usedPercent": used_percent,
            "remainingPercent": clamp_percent(100.0 - used_percent),
            "windowMinutes": KIMI_SESSION_WINDOW_MINUTES,
            "showMeter": true
        });
        if let Some(r) = to_iso(either(source, &["reset_time", "resetTime"])) {
            window["resetsAt"] = json!(r);
        }
        windows.push(window);
    }

    if !seen.contains(&"billing")
        && let Some(total) = object_at(pools, &["limit_month_total"])
        && let Some(raw_used) = raw_ratio_percent(either(total, &["used_ratio", "usedRatio"]))
    {
        let raw_code = object_at(pools, &["limit_month_code"])
            .and_then(|code| raw_ratio_percent(either(code, &["used_ratio", "usedRatio"])));
        let mut window = json!({
            "kind": "billing",
            "label": "Monthly",
            "usedPercent": clamp_percent(raw_used),
            "remainingPercent": clamp_percent(100.0 - raw_used),
            "detail": monthly_detail(raw_used, raw_code),
            "showMeter": true
        });
        if let Some(r) = to_iso(either(total, &["reset_time", "resetTime"])) {
            window["resetsAt"] = json!(r);
        }
        windows.push(window);
    }
    windows
}

fn membership_rate_window(body: &Value, keys: &[&str], kind: &str, label: &str, minutes: f64) -> Option<Value> {
    let source = object_at(Some(body), keys)?;
    if source.get("enabled") == Some(&Value::Bool(false)) {
        return None;
    }
    let used_percent = ratio_percent(either(source, &["ratio", "usedRatio", "used_ratio"]))?;
    let mut window = json!({
        "kind": kind,
        "label": label,
        "usedPercent": used_percent,
        "remainingPercent": (100.0 - used_percent).max(0.0),
        "windowMinutes": minutes,
        "showMeter": true
    });
    if let Some(r) = to_iso(either(source, &["resetTime", "reset_time", "resetAt", "reset_at"])) {
        window["resetsAt"] = json!(r);
    }
    Some(window)
}

/// `parseKimiMembershipStats`.
pub fn parse_kimi_membership_stats(raw: &Value) -> Vec<Value> {
    let body = unwrap_data(raw);
    let mut windows = Vec::new();
    windows.extend(membership_rate_window(
        body,
        &["ratelimitCode5h", "ratelimit_code_5h", "ratelimit5h", "ratelimit_5h"],
        "session",
        "5-hour",
        KIMI_SESSION_WINDOW_MINUTES,
    ));
    windows.extend(membership_rate_window(
        body,
        &["ratelimitCode7d", "ratelimit_code_7d", "ratelimit7d", "ratelimit_7d"],
        "weekly",
        "Weekly",
        KIMI_WEEKLY_WINDOW_MINUTES,
    ));
    if let Some(balance) = object_at(Some(body), &["subscriptionBalance", "subscription_balance"]) {
        let feature = super::group_c_util::clean_text(balance.get("feature"));
        let kind = super::group_c_util::clean_text(balance.get("type"));
        let compatible =
            (feature.is_empty() || feature == "FEATURE_OMNI") && (kind.is_empty() || kind == "SUBSCRIPTION");
        if compatible
            && let Some(raw_used) = raw_ratio_percent(either(balance, &["amountUsedRatio", "amount_used_ratio"]))
        {
            let used_percent = clamp_percent(raw_used);
            let raw_code = raw_ratio_percent(either(balance, &["kimiCodeUsedRatio", "kimi_code_used_ratio"]));
            let mut window = json!({
                "kind": "billing",
                "label": "Monthly",
                "usedPercent": used_percent,
                "remainingPercent": (100.0 - used_percent).max(0.0),
                "detail": monthly_detail(raw_used, raw_code),
                "showMeter": true
            });
            if let Some(r) = to_iso(either(balance, &["expireTime", "expire_time"])) {
                window["resetsAt"] = json!(r);
            }
            windows.push(window);
        }
    }
    windows
}

/// `parseKimiWebUsage`: the `FEATURE_CODING` entry of GetUsages.
pub fn parse_kimi_web_usage(raw: &Value) -> Vec<Value> {
    let body = unwrap_data(raw);
    let usages = body.get("usages").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let Some(coding) = usages.iter().find(|e| e.get("scope").and_then(Value::as_str) == Some("FEATURE_CODING")) else {
        return Vec::new();
    };
    let mut synthetic = serde_json::Map::new();
    if let Some(detail) = coding.get("detail") {
        synthetic.insert("usage".into(), detail.clone());
    }
    if let Some(limits) = coding.get("limits") {
        synthetic.insert("limits".into(), limits.clone());
    }
    parse_kimi_usage(&Value::Object(synthetic))
}

/// `mergeKimiWindows`: first window of each kind wins.
fn merge_windows(groups: &[&[Value]]) -> Vec<Value> {
    ["session", "weekly", "billing"]
        .iter()
        .filter_map(|kind| {
            groups.iter().flat_map(|g| g.iter()).find(|w| w.get("kind").and_then(Value::as_str) == Some(kind)).cloned()
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

fn kimi_json(ctx: &ProbeContext, request: Request) -> Result<Value, ProbeError> {
    ctx.http.json(request, &JsonOptions { forbidden_is_unauthorized: true, ..Default::default() })
}

fn jwt_session_headers(token: &str) -> Vec<(String, String)> {
    if token.split('.').count() != 3 {
        return Vec::new();
    }
    let payload = decode_jwt_payload(token);
    let text = |key: &str| match payload.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) if n.as_f64() != Some(0.0) => Some(n.to_string()),
        Some(Value::Bool(true)) => Some("true".into()),
        _ => None,
    };
    let mut out = Vec::new();
    for (claim, header) in [("device_id", "x-msh-device-id"), ("ssid", "x-msh-session-id"), ("sub", "x-traffic-id")] {
        if let Some(v) = text(claim) {
            out.push((header.to_string(), v));
        }
    }
    out
}

fn kimi_web_request(url: &str, token: &str, body: &str, env: &Env) -> Request {
    let mut request = Request::post(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Cookie", format!("kimi-auth={token}"))
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("Origin", "https://www.kimi.com")
        .header("Referer", "https://www.kimi.com/code/console")
        .header("connect-protocol-version", "1")
        .header("x-language", "en-US")
        .header("x-msh-platform", "web")
        .header("User-Agent", BROWSER_USER_AGENT)
        .body(body.as_bytes().to_vec());
    let tz = local_time_zone(env);
    if !tz.is_empty() {
        request = request.header("r-timezone", tz);
    }
    for (k, v) in jwt_session_headers(token) {
        request = request.header(k, v);
    }
    request
}

/// `fetchKimiWebWindows`: GetUsages (authoritative) with the membership
/// stats bounded by a grace period from launch.
fn fetch_web_windows(token: &str, ctx: &ProbeContext, grace_ms: u64) -> (Vec<Value>, Vec<ProbeError>) {
    let membership_request =
        kimi_web_request(KIMI_MEMBERSHIP_STATS_URL, token, "{}", &ctx.env).timeout_ms(grace_ms.max(1));
    let usage_request = kimi_web_request(KIMI_WEB_USAGES_URL, token, "{\"scope\":[\"FEATURE_CODING\"]}", &ctx.env);
    let (membership, usage) = std::thread::scope(|scope| {
        let membership = scope.spawn(|| kimi_json(ctx, membership_request));
        let usage = kimi_json(ctx, usage_request);
        (membership.join().unwrap_or_else(|_| Err(ProbeError::unavailable("membership worker panicked"))), usage)
    });
    let mut errors = Vec::new();
    let membership_windows = match membership {
        Ok(v) => parse_kimi_membership_stats(&v),
        // A grace timeout is not an error (`settledWithin` resolves empty).
        Err(e) if e.code == REQUEST_TIMEOUT => Vec::new(),
        Err(e) => {
            errors.push(e);
            Vec::new()
        }
    };
    let usage_windows = match usage {
        Ok(v) => parse_kimi_web_usage(&v),
        Err(e) => {
            errors.push(e);
            Vec::new()
        }
    };
    (merge_windows(&[&usage_windows, &membership_windows]), errors)
}

fn failure_status(errors: &[ProbeError]) -> &'static str {
    let statuses: Vec<&str> = errors.iter().map(|e| e.status.as_str()).collect();
    if statuses.contains(&"unauthorized") {
        "unauthorized"
    } else if statuses.contains(&"sourceRateLimited") {
        "sourceRateLimited"
    } else {
        "unavailable"
    }
}

/// `fetchKimiLimits`.
pub fn fetch_kimi_limits(options: &ProbeOptions, ctx: &ProbeContext, grace_ms: u64) -> Result<Value, ProbeError> {
    let updated_at = iso_from_ms(now_ms());
    let key = kimi_token(&ctx.env, &setting_secret(&options.settings, "kimiApiKey"));
    let web_token =
        kimi_web_token(&ctx.env, options.settings.get("kimiWebAccessToken").and_then(Value::as_str).unwrap_or(""));
    if web_token.is_empty() && key.is_empty() {
        return Ok(json!({
            "provider": "kimi", "source": "api", "status": "notConfigured", "updatedAt": updated_at, "windows": []
        }));
    }
    let mut errors: Vec<ProbeError> = Vec::new();
    let mut code_windows: Vec<Value> = Vec::new();
    let mut web_windows: Vec<Value> = Vec::new();
    if !key.is_empty() {
        let request = Request::get(KIMI_CODE_USAGES_URL)
            .header("Authorization", format!("Bearer {key}"))
            .header("Accept", "application/json");
        match kimi_json(ctx, request) {
            Ok(body) => code_windows = parse_kimi_usage(&body),
            Err(e) if e.is_abort() => return Err(e),
            Err(e) => errors.push(e),
        }
    }
    let code_kinds: Vec<&str> = code_windows.iter().filter_map(|w| w.get("kind").and_then(Value::as_str)).collect();
    let missing = ["session", "weekly", "billing"].iter().any(|k| !code_kinds.contains(k));
    if !web_token.is_empty() && (key.is_empty() || missing) {
        ctx.cancel.check()?;
        let (windows, web_errors) = fetch_web_windows(&web_token, ctx, grace_ms);
        if web_errors.iter().any(ProbeError::is_abort) {
            return Err(ProbeError::aborted("cancelled"));
        }
        web_windows = windows;
        errors.extend(web_errors);
    }
    let windows = merge_windows(&[&code_windows, &web_windows]);
    let source = if code_windows.is_empty() { "web" } else { "api" };
    let secret = if key.is_empty() { &web_token } else { &key };
    let status = if windows.is_empty() { failure_status(&errors) } else { "ok" };
    Ok(json!({
        "provider": "kimi",
        "accountKey": hash_key(&["kimi", secret]),
        "source": source,
        "status": status,
        "updatedAt": updated_at,
        "windows": windows
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    fn fetch(o: &ProbeOptions, fixtures: &Arc<FixtureTransport>) -> LimitProvider {
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        normalize_limit_provider(&fetch_kimi_limits(o, &ctx, 2000).unwrap()).unwrap()
    }

    fn kinds(p: &LimitProvider) -> Vec<&str> {
        p.windows.iter().map(|w| w.kind.as_str()).collect()
    }

    fn pct(windows: &[Value], kind: &str) -> f64 {
        windows.iter().find(|w| w["kind"] == kind).unwrap()["usedPercent"].as_f64().unwrap()
    }

    #[test]
    fn tokens_follow_upstream_precedence() {
        assert_eq!(kimi_token(&env(&[("KIMI_CODE_API_KEY", "env-key")]), "  \"explicit-key\"  "), "explicit-key");
        assert_eq!(kimi_token(&env(&[("KIMI_CODE_API_KEY", "codexbar-key")]), ""), "codexbar-key");
        assert_eq!(kimi_token(&Env::new(), ""), "");
        assert_eq!(kimi_web_token(&Env::new(), "Bearer web-token"), "web-token");
        assert_eq!(kimi_web_token(&Env::new(), "access_token=jwt.token.value"), "jwt.token.value");
        assert_eq!(
            kimi_web_token(&Env::new(), "Cookie: other=x; kimi-auth=jwt.token.value; theme=dark"),
            "jwt.token.value"
        );
        assert_eq!(kimi_web_token(&env(&[("KIMI_AUTH_TOKEN", "env-token")]), ""), "env-token");
        assert_eq!(kimi_web_token(&Env::new(), "Cookie: other=x"), "");
    }

    #[test]
    fn membership_stats_windows_and_over_consumption() {
        let w = parse_kimi_membership_stats(&json!({
            "ratelimitCode5h": { "ratio": 0.25, "enabled": true, "resetTime": "2026-07-19T05:00:00Z" },
            "ratelimitCode7d": { "ratio": 0.4, "enabled": true, "resetTime": "2026-07-24T00:00:00Z" },
            "subscriptionBalance": {
                "feature": "FEATURE_OMNI", "type": "SUBSCRIPTION", "amountUsedRatio": 0.1612,
                "kimiCodeUsedRatio": 0.05, "expireTime": "2026-08-01T00:00:00Z"
            }
        }));
        let k: Vec<&str> = w.iter().map(|w| w["kind"].as_str().unwrap()).collect();
        assert_eq!(k, ["session", "weekly", "billing"]);
        assert_eq!(w[0]["usedPercent"], 25.0);
        assert_eq!(w[1]["usedPercent"], 40.0);
        assert!((w[2]["usedPercent"].as_f64().unwrap() - 16.12).abs() < 1e-9);
        assert_eq!(w[2]["detail"], "Kimi 11.12% · Code 5%");

        let w = parse_kimi_membership_stats(&json!({
            "ratelimitCode5h": { "ratio": 1.02, "enabled": true },
            "subscriptionBalance": { "feature": "FEATURE_OMNI", "type": "SUBSCRIPTION",
                "amountUsedRatio": 1.5, "kimiCodeUsedRatio": 1.2 }
        }));
        assert_eq!(w.iter().map(|w| w["usedPercent"].as_f64().unwrap()).collect::<Vec<_>>(), [100.0, 100.0]);
        assert_eq!(w.iter().map(|w| w["remainingPercent"].as_f64().unwrap()).collect::<Vec<_>>(), [0.0, 0.0]);
        assert_eq!(w[1]["detail"], "Kimi 30% · Code 120%");
    }

    #[test]
    fn usage_aliases_and_classification() {
        let w = parse_kimi_usage(&json!({ "limits": [
            { "detail": { "used_value": 30, "limit_value": 100 }, "window": { "window_duration": 300, "time_unit": "TIME_UNIT_MINUTE" } },
            { "detail": { "usedAmount": 40, "totalValue": 200 }, "window": { "duration": 7, "unit": "TIME_UNIT_DAY" } }
        ] }));
        assert_eq!(w.len(), 2);
        assert_eq!(pct(&w, "session"), 30.0);
        assert_eq!(w.iter().find(|w| w["kind"] == "session").unwrap()["windowMinutes"], 300.0);
        assert_eq!(pct(&w, "weekly"), 20.0);

        let w = parse_kimi_usage(&json!({ "data": { "rate_limits": [
            { "detail": { "limit": 100, "remaining": 70 }, "window": { "duration": 5, "timeUnit": "HOUR" } },
            { "detail": { "limit": 200, "remaining": 160 }, "window": { "duration": 7, "timeUnit": "DAY" } }
        ] } }));
        assert_eq!((pct(&w, "session"), pct(&w, "weekly")), (30.0, 20.0));

        // Unparseable units keep both, in order.
        let w = parse_kimi_usage(&json!({ "limits": [
            { "detail": { "used": 10, "limit": 100 }, "window": { "duration": 5, "timeUnit": "UNKNOWN_UNIT" } },
            { "detail": { "used": 40, "limit": 200 }, "window": { "duration": 7, "timeUnit": "UNKNOWN_UNIT" } }
        ] }));
        assert_eq!((w[0]["kind"].as_str(), w[0]["usedPercent"].as_f64()), (Some("session"), Some(10.0)));
        assert_eq!((w[1]["kind"].as_str(), w[1]["usedPercent"].as_f64()), (Some("weekly"), Some(20.0)));

        // Colliding pair orders by window size.
        let w = parse_kimi_usage(&json!({ "limits": [
            { "detail": { "used": 40, "limit": 200 }, "window": { "duration": 4, "timeUnit": "HOUR" } },
            { "detail": { "used": 10, "limit": 100 }, "window": { "duration": 2, "timeUnit": "HOUR" } }
        ] }));
        assert_eq!((w[0]["kind"].as_str(), w[0]["usedPercent"].as_f64()), (Some("session"), Some(10.0)));
        assert_eq!((w[1]["kind"].as_str(), w[1]["usedPercent"].as_f64()), (Some("weekly"), Some(20.0)));
    }

    #[test]
    fn canonical_weekly_usage_and_named_pools() {
        let w = parse_kimi_usage(&json!({
            "usage": { "limit": "2048", "used": "214", "remaining": "1834", "resetTime": "2026-07-14T00:00:00Z" },
            "limits": [{ "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" },
                "detail": { "limit": "200", "used": "139", "remaining": "61", "resetTime": "2026-07-08T05:00:00Z" } }]
        }));
        assert_eq!(pct(&w, "session"), 69.5);
        let weekly = w.iter().find(|w| w["kind"] == "weekly").unwrap();
        assert_eq!(weekly["usedPercent"].as_f64().unwrap(), 214.0 / 2048.0 * 100.0);
        assert_eq!(weekly["resetsAt"], "2026-07-14T00:00:00.000Z");
        assert_eq!(weekly["windowMinutes"], KIMI_WEEKLY_WINDOW_MINUTES);

        let w = parse_kimi_usage(
            &json!({ "usage": { "used": 50, "limit": 100, "name": "Weekly quota", "reset_at": "2026-08-01T00:00:00Z" } }),
        );
        assert_eq!((w.len(), w[0]["label"].as_str()), (1, Some("Weekly quota")));

        let w = parse_kimi_usage(&json!({ "usages": {
            "limit_month_total": { "used_ratio": 0.1612, "reset_time": "2026-10-15T07:49:10Z" },
            "limit_month_code": { "used_ratio": 0.05 }
        } }));
        assert_eq!(w[0]["detail"], "Kimi 11.12% · Code 5%");

        let w = parse_kimi_usage(&json!({ "usages": {
            "limit_5h": { "used_ratio": 0.25, "reset_time": "2026-09-15T12:49:10Z" },
            "limit_month_total": { "used_ratio": 1.2 }
        } }));
        assert_eq!(
            w.iter().map(|w| (w["kind"].as_str().unwrap(), w["usedPercent"].as_f64().unwrap())).collect::<Vec<_>>(),
            [("session", 25.0), ("billing", 100.0)]
        );
        for ratio in [json!(null), json!(""), json!("invalid"), json!(-0.1)] {
            assert!(
                parse_kimi_usage(&json!({ "usages": { "limit_month_total": { "used_ratio": ratio } } })).is_empty()
            );
        }
        assert!(parse_kimi_usage(&json!({ "usages": [{ "used_ratio": 0.5 }] })).is_empty());
        assert!(parse_kimi_usage(&json!({ "usages": { "limit_month_code": { "used_ratio": 0.5 } } })).is_empty());
    }

    #[test]
    fn not_configured_and_code_api_fetch() {
        let fixtures = FixtureTransport::new();
        let p = fetch(&ProbeOptions::default(), &fixtures);
        assert_eq!((p.source.as_str(), p.status.as_str()), ("api", "notConfigured"));

        fixtures.respond_json(
            KIMI_CODE_USAGES_URL,
            200,
            &json!({ "limits": [
            { "detail": { "used": 10, "limit": 100, "remaining": 90 }, "window": { "duration": 5, "timeUnit": "HOUR" } }
        ] }),
        );
        let p = fetch(&opts(&[("kimiApiKey", "kimi-key")]), &fixtures);
        let requests = fixtures.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        assert!(requests[0].headers.contains(&("Authorization".into(), "Bearer kimi-key".into())));
        drop(requests);
        assert_eq!((p.status.as_str(), p.source.as_str()), ("ok", "api"));
        assert!(p.account_key.starts_with("sha256:"));
        assert_eq!(kinds(&p), ["session"]);
    }

    #[test]
    fn web_skipped_when_code_complete_and_fills_missing_windows() {
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(
            KIMI_CODE_USAGES_URL,
            200,
            &json!({
                "usage": { "used": 90, "limit": 100 },
                "usages": { "limit_5h": { "used_ratio": 0.1 }, "limit_month_total": { "used_ratio": 0.3 },
                    "limit_month_code": { "used_ratio": 0.12 } }
            }),
        );
        let p = fetch(&opts(&[("kimiWebAccessToken", "web-token"), ("kimiApiKey", "code-key")]), &fixtures);
        assert_eq!(fixtures.requests.lock().unwrap().len(), 1);
        assert_eq!(kinds(&p), ["session", "weekly", "billing"]);
        assert_eq!(p.windows[2].detail, "Kimi 18% · Code 12%");
        assert_eq!(p.account_key, hash_key(&["kimi", "code-key"]));

        let fixtures = FixtureTransport::new();
        fixtures.respond_json(
            KIMI_CODE_USAGES_URL,
            200,
            &json!({ "usages": {
            "limit_5h": { "used_ratio": 0.1 }, "limit_month_total": { "used_ratio": 0.4 } } }),
        );
        fixtures.respond(KIMI_MEMBERSHIP_STATS_URL, Ok(Response::new(503, vec![], Vec::new())));
        fixtures.respond_json(KIMI_WEB_USAGES_URL, 200, &json!({ "usages": [{
            "scope": "FEATURE_CODING", "detail": { "used": 20, "limit": 100 },
            "limits": [{ "detail": { "used": 40, "limit": 50 }, "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" } }]
        }] }));
        let p = fetch(&opts(&[("kimiWebAccessToken", "web-token"), ("kimiApiKey", "code-key")]), &fixtures);
        for r in fixtures.requests.lock().unwrap().iter().filter(|r| r.url != KIMI_CODE_USAGES_URL) {
            assert!(r.headers.contains(&("Cookie".into(), "kimi-auth=web-token".into())));
            assert!(r.headers.contains(&("User-Agent".into(), BROWSER_USER_AGENT.into())));
        }
        assert_eq!(p.source, "api");
        assert_eq!(kinds(&p), ["session", "weekly", "billing"]);
        assert_eq!(p.windows.iter().map(|w| w.used_percent.unwrap()).collect::<Vec<_>>(), [10.0, 20.0, 40.0]);
    }

    #[test]
    fn web_usage_beats_membership_weekly_and_falls_back() {
        let usage = |detail: Value| {
            json!({ "usages": [{ "scope": "FEATURE_CODING", "detail": detail,
            "limits": [{ "detail": { "used": 20, "limit": 60 }, "window": { "duration": 300, "timeUnit": "TIME_UNIT_MINUTE" } }] }] })
        };
        let membership = json!({
            "subscriptionBalance": { "feature": "FEATURE_OMNI", "type": "SUBSCRIPTION", "amountUsedRatio": 0.25 },
            "ratelimitCode7d": { "ratio": 0.48, "enabled": true }
        });
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(KIMI_MEMBERSHIP_STATS_URL, 200, &membership);
        fixtures.respond_json(KIMI_WEB_USAGES_URL, 200, &usage(json!({ "used": 214, "limit": 2048 })));
        let p = fetch(&opts(&[("kimiWebAccessToken", "web-token")]), &fixtures);
        assert_eq!((p.status.as_str(), p.source.as_str()), ("ok", "web"));
        assert_eq!(kinds(&p), ["session", "weekly", "billing"]);
        assert_eq!(p.windows[1].used_percent, Some(214.0 / 2048.0 * 100.0));
        assert_eq!(p.windows[2].used_percent, Some(25.0));

        let fixtures = FixtureTransport::new();
        fixtures.respond_json(KIMI_MEMBERSHIP_STATS_URL, 200, &membership);
        fixtures.respond_json(KIMI_WEB_USAGES_URL, 200, &usage(json!({ "limit": 2048 })));
        let p = fetch(&opts(&[("kimiWebAccessToken", "web-token")]), &fixtures);
        assert_eq!(p.windows[1].used_percent, Some(48.0));
    }

    #[test]
    fn identity_follows_primary_credential_and_status_mapping() {
        let fixtures = FixtureTransport::new();
        fixtures.respond(KIMI_CODE_USAGES_URL, Ok(Response::new(503, vec![], Vec::new())));
        fixtures.respond(KIMI_MEMBERSHIP_STATS_URL, Ok(Response::new(503, vec![], Vec::new())));
        fixtures.respond_json(
            KIMI_WEB_USAGES_URL,
            200,
            &json!({ "usages": [{ "scope": "FEATURE_CODING",
            "detail": { "used": 20, "limit": 100 } }] }),
        );
        let p = fetch(&opts(&[("kimiWebAccessToken", "web-token"), ("kimiApiKey", "bad-code-key")]), &fixtures);
        assert_eq!((p.status.as_str(), p.source.as_str()), ("ok", "web"));
        assert_eq!(p.account_key, hash_key(&["kimi", "bad-code-key"]));

        for (code, status) in
            [(401, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let fixtures = FixtureTransport::new();
            fixtures.respond(KIMI_CODE_USAGES_URL, Ok(Response::new(code, vec![], Vec::new())));
            assert_eq!(fetch(&opts(&[("kimiApiKey", "k")]), &fixtures).status.as_str(), status);
        }
    }

    #[test]
    fn declaration_is_valid() {
        assert!(declaration().validate().is_ok());
    }
}
