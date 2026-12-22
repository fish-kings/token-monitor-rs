//! Z.ai / GLM limits (upstream `src/shared/providers/zai/{account,limits,
//! zcodeDiscovery}.js`).
//!
//! Two complementary lanes feed one row: the console API key (subscription
//! quota, cash balance with locally tracked spend) and a locally logged-in
//! ZCode desktop install (its Coding Plan mirror key and the Start/Weekend
//! billing buckets). ZCode's encrypted `credentials.json` is decrypted in
//! memory only, exactly like upstream; nothing of it is logged or stored.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, normalize_iso, now_ms, text};

use super::group_d_util::{
    aes256_gcm_decrypt, base64url_decode, clamp_percent, clean_secret, env_get, jnum, num, read_json_file, round2,
    setting_raw, sha256, shared_data_dir, start_of_local_month,
};
use super::helpers;
use crate::Env;
use crate::account_slots::{DiscoveredAccount, Values};
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const ZAI_FETCH_TIMEOUT_MS: u64 = 12_000;
const ZAI_QUOTA_PATH: &str = "/api/monitor/usage/quota/limit";
const ZAI_SUBSCRIPTION_PATH: &str = "/api/biz/subscription/list";
const ZAI_KEY_NAMES: &[&str] = &["ZAI_API_KEY", "Z_AI_API_KEY", "GLM_API_KEY", "ZHIPU_API_KEY"];
pub const ZCODE_BILLING_URL: &str = "https://zcode.z.ai/api/v1/zcode-plan/billing/balance";
/// This app's own spend store (upstream keeps `zai-balance.json`).
const SPEND_STORE_FILE: &str = "rs-zai-balance.json";
const SPEND_RETENTION_MS: i64 = 40 * 24 * 60 * 60 * 1000;

/// The Z.ai / GLM provider.
#[derive(Default)]
pub struct ZaiLimits;

impl ZaiLimits {
    pub fn new() -> Self {
        ZaiLimits
    }
}

fn resolve_token(env: &Env) -> String {
    zai_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "zai",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Complement,
                    products: &["zai"],
                },
                AccountSource {
                    id: "zcode",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Complement,
                    products: &["zai"],
                },
            ],
        );
        let mut region = AccountField::setting("zaiApiRegion");
        region.config_default = "global";
        decl.fields = vec![AccountField::credential("zaiApiKey").resolve(resolve_token), region];
        decl.form_fields = vec![
            FormField { key: "zaiApiRegion", required: false, secret: false },
            FormField { key: "zaiApiKey", required: true, secret: true },
        ];
        decl.status_credential = Some("zaiApiKey");
        decl.account_slots = true;
        decl.discovered_accounts = true;
        decl
    })
}

impl LimitsProvider for ZaiLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_zai_limits(options, ctx).map(|row| vec![row])
    }

    fn discovered_accounts(&self, env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        discover_account_slots(env)
    }
}

// ---------------------------------------------------------------------------
// Credentials and regions
// ---------------------------------------------------------------------------

/// `zaiToken(env, explicitKey)`.
pub fn zai_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    ZAI_KEY_NAMES.iter().map(|n| clean_secret(env_get(env, n))).find(|v| !v.is_empty()).unwrap_or_default()
}

/// `zaiRegion(options, env)`: `global` or `bigmodel-cn`.
pub fn zai_region(setting: &str, env: &Env) -> &'static str {
    let raw = [
        setting,
        env_get(env, "TOKEN_MONITOR_ZAI_API_REGION"),
        env_get(env, "ZAI_API_REGION"),
        env_get(env, "Z_AI_API_REGION"),
        env_get(env, "Z_AI_API_HOST"),
        env_get(env, "ZAI_API_HOST"),
    ]
    .into_iter()
    .find(|v| !v.is_empty())
    .unwrap_or("")
    .trim()
    .to_lowercase();
    if matches!(raw.as_str(), "bigmodel-cn" | "bigmodel" | "cn" | "china") || raw.contains("bigmodel.cn") {
        "bigmodel-cn"
    } else {
        "global"
    }
}

fn base_url(region: &str) -> &'static str {
    if zai_region(region, &Env::new()) == "bigmodel-cn" { "https://open.bigmodel.cn" } else { "https://api.z.ai" }
}

pub fn zai_quota_url(region: &str) -> String {
    format!("{}{ZAI_QUOTA_PATH}", base_url(region))
}

pub fn zai_subscription_url(region: &str) -> String {
    format!("{}{ZAI_SUBSCRIPTION_PATH}", base_url(region))
}

pub fn zai_balance_url(region: &str) -> String {
    format!("{}/api/biz/account/query-customer-account-report", base_url(region))
}

// ---------------------------------------------------------------------------
// Quota parsing (`parseZaiUsage`)
// ---------------------------------------------------------------------------

fn window_minutes(unit: Option<f64>, number: Option<f64>) -> Option<f64> {
    let (unit, number) = (unit?, number?);
    if number <= 0.0 {
        return None;
    }
    if unit == 5.0 {
        Some(number)
    } else if unit == 3.0 {
        Some(number * 60.0)
    } else if unit == 1.0 {
        Some(number * 24.0 * 60.0)
    } else if unit == 6.0 {
        Some(number * 7.0 * 24.0 * 60.0)
    } else {
        None
    }
}

fn limit_minutes(limit: &Value) -> Option<f64> {
    window_minutes(num(limit.get("unit")), num(limit.get("number")))
}

fn either<'a>(value: &'a Value, a: &str, b: &str) -> Option<&'a Value> {
    value.get(a).filter(|v| !v.is_null()).or_else(|| value.get(b))
}

fn used_percent(limit: &Value) -> Option<f64> {
    let total = num(limit.get("usage"));
    let remaining = num(limit.get("remaining"));
    let current = num(either(limit, "currentValue", "current_value"));
    if let Some(total) = total.filter(|t| *t > 0.0) {
        let used_raw = match (remaining, current) {
            (Some(r), None) => Some(total - r),
            (Some(r), Some(c)) => Some((total - r).max(c)),
            (None, c) => c,
        };
        if let Some(raw) = used_raw {
            return Some(clamp_percent(raw.clamp(0.0, total) / total * 100.0));
        }
    }
    let percent = limit
        .get("percentage")
        .filter(|v| !v.is_null())
        .or_else(|| limit.get("usedPercent").filter(|v| !v.is_null()))
        .or_else(|| limit.get("used_percent"));
    num(percent).map(clamp_percent)
}

/// `displayPlanText` (Z.ai variant).
pub fn display_plan_text(value: &str) -> String {
    static RES: OnceLock<[Regex; 6]> = OnceLock::new();
    let [sep, ws, glm, zai, word, zai_fix] = RES.get_or_init(|| {
        [
            Regex::new(r"[_-]+").unwrap(),
            Regex::new(r"\s+").unwrap(),
            Regex::new(r"(?i-u:\b)(?i)glm(?-u:\b)").unwrap(),
            Regex::new(r"(?-u:\b)(?i)z\.?ai(?-u:\b)").unwrap(),
            Regex::new(r"(?-u:\b)(?-u:\w)").unwrap(),
            Regex::new(r"(?-u:\b)Z\.Ai(?-u:\b)").unwrap(),
        ]
    });
    let raw = value.trim();
    if raw.is_empty() {
        return String::new();
    }
    let s = sep.replace_all(raw, " ");
    let s = ws.replace_all(&s, " ");
    let s = glm.replace_all(&s, "GLM");
    let s = zai.replace_all(&s, "Z.ai");
    let s = word.replace_all(&s, |c: &regex::Captures| c[0].to_uppercase());
    zai_fix.replace_all(&s, "Z.ai").into_owned()
}

fn rows_of(body: Option<&Value>) -> Vec<&Value> {
    body.and_then(|b| b.get("data"))
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|r| r.is_object()).collect())
        .unwrap_or_default()
}

/// `firstSubscription`: ZCode's current-subscription order.
fn first_subscription(subscriptions: Option<&Value>) -> Option<&Value> {
    let rows = rows_of(subscriptions);
    let current = |r: &&Value| r.get("inCurrentPeriod") == Some(&Value::Bool(true));
    let valid = |r: &&Value| r.get("status").and_then(Value::as_str) == Some("VALID");
    rows.iter()
        .find(|r| current(r) && valid(r))
        .or_else(|| rows.iter().find(|r| current(r)))
        .or_else(|| rows.iter().find(|r| valid(r)))
        .or_else(|| rows.first())
        .copied()
}

fn first_text_field(source: Option<&Value>, fields: &[&str]) -> String {
    let Some(source) = source.filter(|s| s.is_object()) else { return String::new() };
    fields
        .iter()
        .map(|f| text(source.get(*f)))
        .find(|v| !v.is_empty())
        .map(|v| display_plan_text(&v))
        .unwrap_or_default()
}

fn plan_from_responses(quota: &Value, subscription: Option<&Value>) -> String {
    let sub = first_text_field(
        first_subscription(subscription),
        &[
            "product_name",
            "productName",
            "plan_name",
            "planName",
            "package_name",
            "packageName",
            "plan",
            "plan_type",
            "planType",
            "level",
        ],
    );
    if !sub.is_empty() {
        return sub;
    }
    first_text_field(
        quota.get("data"),
        &["planName", "plan_name", "packageName", "package_name", "plan", "plan_type", "planType", "level"],
    )
}

fn zai_window(
    limit: &Value,
    kind: &str,
    label: &str,
    fallback_reset: Option<&str>,
    include_minutes: bool,
    reset_description: Option<&str>,
) -> Option<Value> {
    let used = used_percent(limit)?;
    let mut window = json!({
        "kind": kind, "label": label, "usedPercent": used,
        "remainingPercent": clamp_percent(100.0 - used), "showMeter": true
    });
    if include_minutes && let Some(m) = limit_minutes(limit) {
        window["windowMinutes"] = jnum(m);
    }
    let resets =
        normalize_iso(either(limit, "nextResetTime", "next_reset_time")).or(fallback_reset.map(str::to_string));
    if let Some(r) = resets {
        window["resetsAt"] = json!(r);
    }
    if let Some(d) = reset_description {
        window["resetDescription"] = json!(d);
    }
    Some(window)
}

/// `parseZaiUsage(quotaBody, subscriptionBody)`: `(plan, windows)`.
pub fn parse_zai_usage(quota: &Value, subscription: Option<&Value>) -> (String, Vec<Value>) {
    let plan = plan_from_responses(quota, subscription);
    let reset_at =
        first_subscription(subscription).and_then(|s| normalize_iso(either(s, "next_renew_time", "nextRenewTime")));
    let limits: Vec<&Value> = quota
        .pointer("/data/limits")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|l| l.is_object()).collect())
        .unwrap_or_default();
    let mut tokens: Vec<&Value> = Vec::new();
    let mut time_limit: Option<&Value> = None;
    for limit in limits {
        let ty = {
            let t = text(limit.get("type"));
            if t.is_empty() { text(limit.get("limit_type")) } else { t }
        }
        .to_uppercase();
        if used_percent(limit).is_none() {
            continue;
        }
        match ty.as_str() {
            "TOKENS_LIMIT" | "CREDIT_LIMIT" => tokens.push(limit),
            "TIME_LIMIT" => time_limit = Some(limit),
            _ => {}
        }
    }
    let minutes = |l: &Value| limit_minutes(l).unwrap_or(9_007_199_254_740_991.0);
    tokens.sort_by(|a, b| minutes(a).total_cmp(&minutes(b)));
    let only = tokens.first().copied();
    let is_session = |l: &Value| limit_minutes(l).is_some_and(|m| m <= 360.0);
    let session = if tokens.len() >= 2 { only } else { only.filter(|l| is_session(l)) };
    let token = if tokens.len() >= 2 {
        tokens.last().copied()
    } else if session.is_some() {
        None
    } else {
        only
    };
    let mut windows = Vec::new();
    windows.extend(session.and_then(|l| zai_window(l, "session", "5-hour", None, true, None)));
    windows.extend(token.and_then(|l| zai_window(l, "weekly", "Weekly", None, true, None)));
    if let Some(limit) = time_limit
        && let Some(mut mcp) = zai_window(limit, "billing", "MCP", reset_at.as_deref(), false, Some("Monthly"))
    {
        if let Some(r) = num(limit.get("remaining")) {
            mcp["remaining"] = jnum(r);
        }
        windows.push(mcp);
    }
    (plan, windows)
}

// ---------------------------------------------------------------------------
// Cash balance and spend
// ---------------------------------------------------------------------------

fn balance_window(payload: &Value, region: &str) -> Option<Value> {
    let remaining = num(payload.pointer("/data/availableBalance"))?;
    Some(json!({
        "kind": "billing", "metric": "credits", "label": "Balance", "remaining": jnum(remaining.max(0.0)),
        "currency": if zai_region(region, &Env::new()) == "bigmodel-cn" { "CNY" } else { "USD" }
    }))
}

/// `zcodeRecordCumulativeSpend`: spend deltas of the report's cumulative
/// total, kept in this app's own store. Best effort.
pub fn record_cumulative_spend(
    account_key: &str,
    total_spent: Option<f64>,
    now: i64,
    store_path: &Path,
) -> Option<Map<String, Value>> {
    let total = total_spent?.max(0.0);
    if account_key.is_empty() {
        return None;
    }
    let mut store = read_json_file(store_path)
        .filter(|s| s.get("accounts").is_some_and(Value::is_object))
        .unwrap_or_else(|| json!({ "version": 1, "accounts": {} }));
    let mut entry = store["accounts"].get(account_key).filter(|e| e.is_object()).cloned();
    let mut changed = false;
    let mut e = entry.take().unwrap_or_else(|| {
        changed = true;
        json!({ "lastTotal": null, "allTimeSpend": 0, "dailySpend": {}, "trackingSince": now })
    });
    if !e.get("dailySpend").is_some_and(Value::is_object) {
        e["dailySpend"] = json!({});
        changed = true;
    }
    let day_key = super::group_d_util::local_day_key(now);
    match num(e.get("lastTotal")) {
        None => {
            e["lastTotal"] = jnum(total);
            changed = true;
        }
        Some(last) if last != total => {
            let consumed = (total - last).max(0.0);
            let today = num(e["dailySpend"].get(&day_key)).unwrap_or(0.0);
            e["dailySpend"][&day_key] = jnum(round2(today + consumed));
            e["allTimeSpend"] = jnum(round2(num(e.get("allTimeSpend")).unwrap_or(0.0) + consumed));
            e["lastTotal"] = jnum(total);
            changed = true;
        }
        _ => {}
    }
    let cutoff = super::group_d_util::local_day_key(now - SPEND_RETENTION_MS);
    let daily = e["dailySpend"].as_object().cloned().unwrap_or_default();
    let pruned: Map<String, Value> =
        daily.iter().filter(|(k, _)| k.as_str() >= cutoff.as_str()).map(|(k, v)| (k.clone(), v.clone())).collect();
    if pruned.len() != daily.len() {
        e["dailySpend"] = Value::Object(pruned.clone());
        changed = true;
    }
    store["accounts"][account_key] = e.clone();
    if changed {
        let _ = crate::credentials::write_private_json_atomic(store_path, &store);
    }
    let month_key = &day_key[..7.min(day_key.len())];
    let week_key = super::group_d_util::local_day_key(super::group_d_util::start_of_local_week(now));
    let sum = |pred: &dyn Fn(&str) -> bool| {
        pruned.iter().filter(|(k, _)| pred(k)).filter_map(|(_, v)| v.as_f64()).sum::<f64>()
    };
    let tracking_since = num(e.get("trackingSince")).unwrap_or(now as f64);
    let mut out = Map::new();
    out.insert("todaySpend".into(), pruned.get(&day_key).cloned().unwrap_or(json!(0)));
    out.insert("weekSpend".into(), jnum(round2(sum(&|k| k >= week_key.as_str()))));
    out.insert("monthSpend".into(), jnum(round2(sum(&|k| k.starts_with(month_key)))));
    out.insert("allTimeSpend".into(), e.get("allTimeSpend").cloned().unwrap_or(json!(0)));
    out.insert("trackingSince".into(), jnum(tracking_since));
    out.insert("monthSinceTracking".into(), json!(tracking_since > start_of_local_month(now) as f64));
    Some(out)
}

// ---------------------------------------------------------------------------
// ZCode Start/Weekend billing buckets
// ---------------------------------------------------------------------------

/// `zaiBillingTimestamp`: all-digit strings read as Unix seconds, a
/// non-positive number is absent.
fn billing_timestamp(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::String(s) if !s.trim().is_empty() && s.trim().bytes().all(|b| b.is_ascii_digit()) => {
            let n: f64 = s.trim().parse().ok()?;
            (n > 0.0).then(|| jnum(n))
        }
        Value::Number(n) => n.as_f64().filter(|v| *v > 0.0).map(jnum),
        Value::Null => None,
        other => Some(other.clone()),
    }
}

fn s_of(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => text(Some(&Value::Number(n.clone()))),
        _ => String::new(),
    }
}

type PeriodMap = BTreeMap<(String, String), String>;

fn period_by_entitlement(payload: &Value) -> PeriodMap {
    let mut map = PeriodMap::new();
    for plan in payload.pointer("/data/plans").and_then(Value::as_array).into_iter().flatten() {
        let keys: Vec<String> =
            [plan.get("user_plan_id"), plan.get("plan_id")].into_iter().map(s_of).filter(|k| !k.is_empty()).collect();
        for entitlement in plan.get("entitlements").and_then(Value::as_array).into_iter().flatten() {
            let id = s_of(entitlement.get("entitlement_id"));
            let period = s_of(entitlement.get("period"));
            if id.is_empty() || period.is_empty() {
                continue;
            }
            for key in &keys {
                map.insert((key.clone(), id.clone()), period.clone());
            }
        }
    }
    map
}

fn period_for(map: &PeriodMap, balance: &Value) -> String {
    let id = s_of(balance.get("entitlement_id"));
    if id.is_empty() {
        return String::new();
    }
    for key in [balance.get("user_plan_id"), balance.get("plan_id")].into_iter().map(s_of) {
        if key.is_empty() {
            continue;
        }
        if let Some(p) = map.get(&(key, id.clone())).filter(|p| !p.is_empty()) {
            return p.clone();
        }
    }
    String::new()
}

fn bucket_window(balance: &Value, map: &PeriodMap) -> Option<Value> {
    let total = num(balance.get("total_units"));
    let mut used = num(balance.get("used_units"));
    let mut remaining = num(balance.get("remaining_units"));
    if used.is_none()
        && let (Some(t), Some(r)) = (total, remaining)
    {
        used = Some((t - r).max(0.0));
    }
    if remaining.is_none()
        && let (Some(t), Some(u)) = (total, used)
    {
        remaining = Some((t - u).max(0.0));
    }
    if total.is_none() && used.is_none() && remaining.is_none() {
        return None;
    }
    let mut percent = None;
    if let Some(t) = total.filter(|t| *t > 0.0) {
        percent = match (remaining, used) {
            (Some(r), _) => Some(clamp_percent(100.0 - r / t * 100.0)),
            (None, Some(u)) => Some(clamp_percent(u / t * 100.0)),
            _ => None,
        };
    }
    if percent.is_none() {
        percent = num(balance.get("percentage")).map(clamp_percent);
    }
    let period = {
        let p = period_for(map, balance);
        if p.is_empty() { text(balance.get("period")) } else { p }
    };
    let label = {
        let l = text(balance.get("show_name"));
        if l.is_empty() { "Start Plan".to_string() } else { l }
    };
    let resets = normalize_iso(
        billing_timestamp(balance.get("expires_at")).or_else(|| billing_timestamp(balance.get("period_end"))).as_ref(),
    );
    let daily = period == "daily";
    let mut w = json!({
        "kind": if daily { "daily" } else { "billing" }, "label": label,
        "limitId": s_of(balance.get("plan_id")), "showMeter": percent.is_some()
    });
    if let Some(p) = percent {
        w["usedPercent"] = json!(p);
        w["remainingPercent"] = json!(clamp_percent(100.0 - p));
    }
    if daily {
        w["windowMinutes"] = json!(1440);
    }
    if let Some(u) = used {
        w["used"] = jnum(u);
    }
    if let Some(r) = remaining {
        w["remaining"] = jnum(r);
    }
    if let Some(t) = total {
        w["limit"] = jnum(t);
    }
    if let Some(r) = resets {
        w["resetsAt"] = json!(r);
        if daily {
            w["boundaryKind"] = json!("reset");
        } else if period == "one_time" {
            w["boundaryKind"] = json!("expiry");
        }
    }
    Some(w)
}

fn str_field<'a>(w: &'a Value, key: &str) -> &'a str {
    w.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `parseZcodeStartPlanBalances(payload)`: `(plan, windows)`.
pub fn parse_zcode_start_plan_balances(payload: &Value) -> (String, Vec<Value>) {
    let map = period_by_entitlement(payload);
    let mut groups: Vec<(String, Vec<(Value, String)>)> = Vec::new();
    for (index, balance) in
        payload.pointer("/data/balances").and_then(Value::as_array).into_iter().flatten().enumerate()
    {
        let Some(window) = bucket_window(balance, &map) else { continue };
        let identity = text(balance.get("show_name")).to_lowercase();
        let period = {
            let p = period_for(&map, balance);
            if p.is_empty() { text(balance.get("period")) } else { p }
        };
        let complete = num(window.get("limit")).is_some_and(|l| l > 0.0) && num(window.get("remaining")).is_some();
        let grain = if !identity.is_empty() && complete { json!("") } else { json!(index) };
        let key = serde_json::to_string(&json!([identity, grain])).unwrap_or_default();
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, entries)) => entries.push((window, period)),
            None => groups.push((key, vec![(window, period)])),
        }
    }
    let mut windows: Vec<Value> = groups
        .into_iter()
        .map(|(key, mut entries)| {
            entries.sort_by(|a, b| {
                str_field(&a.0, "label")
                    .cmp(str_field(&b.0, "label"))
                    .then(str_field(&a.0, "limitId").cmp(str_field(&b.0, "limitId")))
            });
            let mut window = entries[0].0.clone();
            if entries.len() > 1 {
                let sum = |k: &str| entries.iter().map(|e| num(e.0.get(k)).unwrap_or(f64::NAN)).sum::<f64>();
                let (limit, remaining, used) = (sum("limit"), sum("remaining"), sum("used"));
                window["limit"] = jnum(limit);
                window["remaining"] = jnum(remaining);
                window["used"] = jnum(used);
                let p = clamp_percent(used / limit * 100.0);
                window["usedPercent"] = json!(p);
                window["remainingPercent"] = json!(100.0 - p);
                window["limitId"] = json!(format!("zcode-model:{}", hash_key(&[&key])));
            } else if str_field(&window, "limitId").is_empty() {
                window["limitId"] = json!(format!("zcode-bucket:{}", hash_key(&[&key])));
            }
            let periods: BTreeSet<&str> = entries.iter().map(|e| e.1.as_str()).collect();
            let mut boundaries: Vec<(String, String)> = Vec::new();
            for e in &entries {
                let at = str_field(&e.0, "resetsAt");
                if at.is_empty() {
                    continue;
                }
                let b = (at.to_string(), str_field(&e.0, "boundaryKind").to_string());
                if !boundaries.contains(&b) {
                    boundaries.push(b);
                }
            }
            boundaries.sort();
            if let Some(next_at) = boundaries.first().map(|b| b.0.clone()) {
                let next: Vec<&(String, String)> = boundaries.iter().filter(|b| b.0 == next_at).collect();
                window["resetsAt"] = json!(next_at);
                if next.iter().all(|b| !b.1.is_empty()) {
                    let kinds: BTreeSet<&str> = next.iter().map(|b| b.1.as_str()).collect();
                    window["boundaryKind"] =
                        json!(if kinds.len() > 1 { "mixed" } else { kinds.into_iter().next().unwrap_or("") });
                } else if let Some(m) = window.as_object_mut() {
                    m.remove("boundaryKind");
                }
            }
            let ats: BTreeSet<&str> = boundaries.iter().map(|b| b.0.as_str()).collect();
            let uniform_daily = periods.len() == 1 && periods.contains("daily") && ats.len() == 1;
            if !uniform_daily {
                window["kind"] = json!("billing");
                if let Some(m) = window.as_object_mut() {
                    m.remove("windowMinutes");
                }
            }
            window
        })
        .collect();
    windows.sort_by(|a, b| {
        str_field(a, "label").cmp(str_field(b, "label")).then(str_field(a, "limitId").cmp(str_field(b, "limitId")))
    });
    let has_daily = |p: &Value| {
        p.get("entitlements")
            .and_then(Value::as_array)
            .is_some_and(|e| e.iter().any(|x| x.get("period").and_then(Value::as_str) == Some("daily")))
    };
    let name_of = |p: &Value| {
        let id = text(p.get("plan_id"));
        if id.is_empty() { text(p.get("name")) } else { id }
    };
    let mut plans: Vec<&Value> = payload
        .pointer("/data/plans")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter(|p| p.get("status").and_then(Value::as_str) == Some("active")).collect())
        .unwrap_or_default();
    plans.sort_by(|a, b| has_daily(b).cmp(&has_daily(a)).then(name_of(a).cmp(&name_of(b))));
    (plans.first().map(|p| text(p.get("name"))).unwrap_or_default(), windows)
}

// ---------------------------------------------------------------------------
// ZCode discovery (`zcodeDiscovery.js`)
// ---------------------------------------------------------------------------

/// `zcodeDataBaseDir(env, homeDir)`.
pub fn zcode_data_base_dir(env: &Env) -> Option<PathBuf> {
    let from_env = env_get(env, "ZCODE_DATA_BASE_DIR").trim();
    if !from_env.is_empty() {
        return Some(PathBuf::from(from_env));
    }
    let home = env_get(env, "HOME").trim();
    if !home.is_empty() {
        return Some(PathBuf::from(home));
    }
    helpers::home_dir(env)
}

fn zcode_dir(env: &Env) -> Option<PathBuf> {
    zcode_data_base_dir(env).map(|b| b.join(".zcode").join("v2"))
}

fn os_username() -> String {
    #[cfg(unix)]
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if !pw.is_null() && !(*pw).pw_name.is_null() {
            return std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned();
        }
    }
    std::env::var("USERNAME").or_else(|_| std::env::var("USER")).unwrap_or_else(|_| "unknown".into())
}

/// ZCode's `defaultCredentialSecret`.
fn credential_secret(env: &Env) -> String {
    let explicit = env_get(env, "ZCODE_CREDENTIAL_SECRET").trim();
    if !explicit.is_empty() {
        return explicit.to_string();
    }
    let home = helpers::home_dir(env).map(|h| h.to_string_lossy().into_owned()).unwrap_or_default();
    format!("zcode-credential-fallback:{}:{home}:{}", helpers::platform(), os_username())
}

/// `decryptZcodeCredential`: `enc:v1:<iv>.<tag>.<cipher>` (base64url).
pub fn decrypt_zcode_credential(value: Option<&Value>, env: &Env) -> Option<String> {
    let rest = value?.as_str()?.strip_prefix("enc:v1:")?;
    let mut parts = rest.split('.');
    let (iv, tag, cipher) = (parts.next()?, parts.next()?, parts.next()?);
    if iv.is_empty() || tag.is_empty() || cipher.is_empty() {
        return None;
    }
    let key: [u8; 32] = sha256(&credential_secret(env)).try_into().ok()?;
    let plain = aes256_gcm_decrypt(&key, &base64url_decode(iv)?, &base64url_decode(cipher)?, &base64url_decode(tag)?)?;
    String::from_utf8(plain).ok().filter(|s| !s.is_empty())
}

fn cred(token: String) -> Value {
    json!({ "token": token, "source": "zcode-auto" })
}

fn stored_profile_identity(store: Option<&Value>, env: &Env, family: &str) -> Option<String> {
    let profile: Value =
        serde_json::from_str(&decrypt_zcode_credential(store?.get(format!("oauth:{family}:user_info")), env)?).ok()?;
    let normalized = ["id", "username", "displayName"].iter().all(|k| profile.get(*k).is_some_and(Value::is_string));
    let field = if normalized {
        profile.get("id")
    } else if family == "zai" {
        profile.get("user_id")
    } else {
        None
    };
    field.and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn mirror_credential(provider: Option<&Value>) -> Option<Value> {
    let key = text(provider?.pointer("/options/apiKey"));
    (!key.is_empty()).then(|| cred(key))
}

/// `discoverZcodeConnection()`: the selected ZCode lane, as a JSON record
/// (credentials in memory only).
pub fn discover_zcode_connection(env: &Env) -> Value {
    let none = json!({ "kind": "none" });
    let Some(base) = zcode_dir(env) else { return none };
    let (Some(settings), Some(registry)) =
        (read_json_file(&base.join("setting.json")), read_json_file(&base.join("config.json")))
    else {
        return none;
    };
    let domain = text(settings.get("providerFamilyDomain"));
    let family = match domain.as_str() {
        "zai" | "bigmodel" => domain.clone(),
        _ => return none,
    };
    let selection_kind = text(settings.pointer(&format!("/providerFamilyConnectionSelections/{family}/kind")));
    let slot_id = |slot: &str| format!("builtin:{family}{slot}");
    let provider_id = if !selection_kind.is_empty() {
        match selection_kind.as_str() {
            "start-plan" => slot_id("-start-plan"),
            "individual-coding-plan" | "team-coding-plan" => slot_id("-coding-plan"),
            _ => String::new(),
        }
    } else {
        let selected = text(settings.pointer(&format!("/modelProviderFamilySelectedKeys/{family}")));
        selected
            .strip_prefix("coding-plan:")
            .or_else(|| selected.strip_prefix("preset:"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default()
    };
    if provider_id.is_empty() {
        return none;
    }
    let Some(provider) = registry.get("provider").and_then(|p| p.get(&provider_id)).filter(|p| !p.is_null()) else {
        return none;
    };
    if provider.get("enabled") == Some(&Value::Bool(false)) {
        let reason = text(provider.get("systemDisabledReason"));
        if reason.is_empty() || reason == "oauth_provider_inactive" {
            return none;
        }
    }
    let start_id = slot_id("-start-plan");
    let is_start = provider_id == "builtin:zai-start-plan" || provider_id == "builtin:bigmodel-start-plan";
    let is_coding = provider_id == "builtin:zai-coding-plan" || provider_id == "builtin:bigmodel-coding-plan";
    if is_start || is_coding {
        let kind = if is_start { "start-billing" } else { "coding-quota" };
        let store_cell: OnceLock<Option<Value>> = OnceLock::new();
        let store = || store_cell.get_or_init(|| read_json_file(&base.join("credentials.json"))).as_ref();
        let live_billing = || decrypt_zcode_credential(store().and_then(|s| s.get("zcodejwttoken")), env).map(cred);
        let coding_billing_leg = || {
            if let Some(live) = live_billing() {
                return Some(json!({ "credential": live }));
            }
            let mirror = mirror_credential(registry.get("provider").and_then(|p| p.get(&start_id)))?;
            if stored_profile_identity(store(), env, &family).is_some() {
                return None;
            }
            Some(json!({ "credential": mirror }))
        };
        let credential = if kind == "start-billing" {
            let live = live_billing();
            if live.is_none() && stored_profile_identity(store(), env, &family).is_some() {
                return json!({ "kind": kind, "family": family, "providerId": provider_id, "entitled": false,
                    "reason": "billing_jwt_unavailable" });
            }
            live.or_else(|| mirror_credential(Some(provider)))
        } else {
            let mut account_key: Option<Value> = None;
            if !selection_kind.is_empty()
                && let Some(identity) = stored_profile_identity(store(), env, &family)
            {
                let name = format!(
                    "account-provider:coding-plan:account:{family}-{selection_kind}:account:{}:api-key",
                    super::group_d_util::encode_uri_component(&identity)
                );
                match store().and_then(|s| s.get(&name)) {
                    None => {
                        let mut out = json!({ "kind": kind, "family": family, "providerId": provider_id,
                            "entitled": false, "reason": "coding_plan_key_missing" });
                        if let Some(b) = coding_billing_leg() {
                            out["billing"] = b;
                        }
                        return out;
                    }
                    Some(v) => account_key = decrypt_zcode_credential(Some(v), env).map(cred),
                }
            }
            account_key.or_else(|| mirror_credential(Some(provider)))
        };
        let Some(credential) = credential else {
            return json!({ "kind": kind, "family": family, "providerId": provider_id, "entitled": false,
                "reason": "coding_plan_not_authenticated" });
        };
        let mut out = json!({ "kind": kind, "family": family, "providerId": provider_id, "entitled": true,
            "credential": credential });
        if kind == "coding-quota"
            && let Some(b) = coding_billing_leg()
        {
            out["billing"] = b;
        }
        return out;
    }
    let base_url = text(provider.pointer("/options/baseURL"));
    let family = if base_url.is_empty() {
        family
    } else if Regex::new(r"(?i)api\.z\.ai|api\.chatglm\.site").is_ok_and(|r| r.is_match(&base_url)) {
        "zai".into()
    } else {
        "bigmodel".into()
    };
    json!({ "kind": "api-unsupported", "family": family, "providerId": provider_id, "entitled": false,
        "reason": "api_balance_not_supported" })
}

fn token_of(credential: Option<&Value>) -> String {
    credential.and_then(|c| c.get("token")).and_then(Value::as_str).unwrap_or("").to_string()
}

/// `discoverAccountSlots`.
pub fn discover_account_slots(env: &Env) -> Result<Vec<DiscoveredAccount>, ProbeError> {
    let discovery = discover_zcode_connection(env);
    let credential = token_of(discovery.get("credential"));
    let billing = token_of(discovery.pointer("/billing/credential"));
    if credential.is_empty() && discovery.get("billing").is_none() {
        let reason = text(discovery.get("reason"));
        if reason == "billing_jwt_unavailable" || reason == "coding_plan_key_missing" {
            return Err(ProbeError::unavailable("ZCode credential unavailable"));
        }
        return Ok(Vec::new());
    }
    let token = if credential.is_empty() { billing } else { credential };
    let region = if text(discovery.get("family")) == "bigmodel" { "bigmodel-cn" } else { "global" };
    let values: Values =
        [("zaiApiKey".to_string(), token.clone()), ("zaiApiRegion".to_string(), region.to_string())].into();
    Ok(vec![DiscoveredAccount {
        values,
        source_name: "ZCode".into(),
        account_key: hash_key(&["zai", &token]),
        combine_matching_credential: text(discovery.get("kind")) == "coding-quota",
        combined_fetch_deps: json!({ "accountSlotDiscovery": discovery, "accountSlotDiscovered": false, "accountSlotSaved": false }),
        fetch_deps: json!({ "accountSlotDiscovery": discovery, "accountSlotDiscovered": true, "accountSlotSaved": false }),
        ..Default::default()
    }])
}

fn zcode_device_mid(env: &Env) -> Option<String> {
    let state = read_json_file(&zcode_dir(env)?.join("telemetry-state.json"))?;
    Some(text(state.get("deviceMid"))).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

/// `fetchJson` + `readZaiBody`.
fn fetch_json(ctx: &ProbeContext, url: &str, token: &str, extra: &[(&str, String)]) -> Result<Value, ProbeError> {
    let mut request = Request::get(url)
        .header("Authorization", format!("Bearer {token}"))
        .header("Accept", "application/json")
        .timeout_ms(ZAI_FETCH_TIMEOUT_MS);
    for (k, v) in extra {
        request = request.header(*k, v.clone());
    }
    let response = ctx.http.send(request)?;
    if !response.ok() {
        let status = if response.status == 403 { status_for_http(401) } else { status_for_http(response.status) };
        return Err(ProbeError::new(status, format!("returned {}", response.status)).with_http_status(response.status));
    }
    let body = response.json()?;
    if matches!(body.get("code").and_then(Value::as_f64), Some(c) if c == 401.0 || c == 403.0) {
        return Err(ProbeError::unauthorized("answered an auth code"));
    }
    Ok(body)
}

#[derive(Default)]
struct Lane {
    windows: Vec<Value>,
    plan: String,
    account_key: String,
    balance: Option<Value>,
    error: Option<ProbeError>,
    has_anything: bool,
    attempted: bool,
}

fn empty_lane(attempted: bool) -> Lane {
    Lane { attempted, ..Default::default() }
}

fn quota_with_subscription(ctx: &ProbeContext, quota: &Value, region: &str, key: &str) -> (String, Vec<Value>) {
    let usage = parse_zai_usage(quota, None);
    if usage.1.is_empty() {
        return usage;
    }
    match fetch_json(ctx, &zai_subscription_url(region), key, &[]) {
        Ok(sub) => parse_zai_usage(quota, Some(&sub)),
        Err(_) => usage,
    }
}

fn key_lane(ctx: &ProbeContext, key: &str, region: &str, now: i64) -> Lane {
    let quota = fetch_json(ctx, &zai_quota_url(region), key, &[]);
    let balance = fetch_json(ctx, &zai_balance_url(region), key, &[]);
    let usage = match &quota {
        Ok(q) => quota_with_subscription(ctx, q, region, key),
        Err(_) => (String::new(), Vec::new()),
    };
    let balance_window = balance.as_ref().ok().and_then(|b| balance_window(b, region));
    let account_key = hash_key(&["zai", key]);
    let mut balance_row = None;
    if let Some(w) = &balance_window {
        let mut b = Map::new();
        b.insert("amount".into(), w["remaining"].clone());
        b.insert("currency".into(), w["currency"].clone());
        let total = balance.as_ref().ok().and_then(|v| num(v.pointer("/data/totalSpendAmount")));
        if let Some(path) = shared_data_dir(&ctx.env).map(|d| d.join(SPEND_STORE_FILE))
            && let Some(spend) = record_cumulative_spend(&account_key, total, now, &path)
        {
            b.extend(spend);
        }
        balance_row = Some(Value::Object(b));
    }
    let has_anything = !usage.1.is_empty() || balance_window.is_some();
    let mut windows = usage.1;
    windows.extend(balance_window);
    Lane {
        windows,
        plan: usage.0,
        account_key,
        balance: balance_row,
        error: quota.err(),
        has_anything,
        attempted: false,
    }
}

fn fetch_zcode_billing(ctx: &ProbeContext, token: &str) -> Result<Lane, ProbeError> {
    let extra: Vec<(&str, String)> = zcode_device_mid(&ctx.env).map(|m| vec![("X-Device-Mid", m)]).unwrap_or_default();
    let payload = fetch_json(ctx, ZCODE_BILLING_URL, token, &extra)?;
    let (plan, windows) = parse_zcode_start_plan_balances(&payload);
    Ok(Lane {
        has_anything: !windows.is_empty(),
        windows,
        plan,
        account_key: hash_key(&["zai", token]),
        attempted: true,
        ..Default::default()
    })
}

fn plan_lane(ctx: &ProbeContext, discovery: &Value, key: &str, region: &str) -> Result<Lane, ProbeError> {
    let kind = text(discovery.get("kind"));
    let reason = text(discovery.get("reason"));
    let billing_token = token_of(discovery.pointer("/billing/credential"));
    if kind == "coding-quota" && discovery.get("entitled") == Some(&Value::Bool(true)) {
        let mirror = token_of(discovery.get("credential"));
        if mirror.is_empty() {
            return Ok(empty_lane(true));
        }
        let mirror_region = if text(discovery.get("family")) == "bigmodel" { "bigmodel-cn" } else { "global" };
        let same = mirror == key && mirror_region == region;
        let quota =
            if same { Ok(None) } else { fetch_json(ctx, &zai_quota_url(mirror_region), &mirror, &[]).map(Some) };
        let billing =
            if discovery.get("billing").is_some() { fetch_zcode_billing(ctx, &billing_token).ok() } else { None };
        let usage = match &quota {
            Ok(Some(q)) => quota_with_subscription(ctx, q, mirror_region, &mirror),
            _ => (String::new(), Vec::new()),
        };
        let has_anything = !usage.1.is_empty() || billing.as_ref().is_some_and(|b| b.has_anything);
        let plan =
            if usage.0.is_empty() { billing.as_ref().map(|b| b.plan.clone()).unwrap_or_default() } else { usage.0 };
        let mut windows = usage.1;
        if let Some(b) = billing {
            windows.extend(b.windows);
        }
        return Ok(Lane {
            windows,
            plan,
            account_key: if same { String::new() } else { hash_key(&["zai", &mirror]) },
            has_anything,
            attempted: true,
            error: quota.err(),
            balance: None,
        });
    }
    if kind == "coding-quota" && reason == "coding_plan_key_missing" {
        return if discovery.get("billing").is_some() {
            fetch_zcode_billing(ctx, &billing_token)
        } else {
            Ok(empty_lane(true))
        };
    }
    if kind == "start-billing" && reason == "billing_jwt_unavailable" {
        return Ok(empty_lane(true));
    }
    let credential = token_of(discovery.get("credential"));
    if kind != "start-billing" || credential.is_empty() {
        return Ok(empty_lane(false));
    }
    fetch_zcode_billing(ctx, &credential)
}

/// `fetchZaiLimits(options, deps)`.
pub fn fetch_zai_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let env = &ctx.env;
    let now = now_ms();
    let deps = &ctx.fetch_deps;
    let flag = |k: &str| deps.get(k).and_then(Value::as_bool);
    let discovered = flag("accountSlotDiscovered").unwrap_or(false);
    let saved = flag("accountSlotSaved").unwrap_or_else(|| ctx.slot.as_ref().is_some_and(|s| s.values.is_some()));
    let key = if discovered { String::new() } else { zai_token(env, &setting_raw(&options.settings, "zaiApiKey")) };
    let region = zai_region(&setting_raw(&options.settings, "zaiApiRegion"), env);

    let key_result = if key.is_empty() { empty_lane(false) } else { key_lane(ctx, &key, region, now) };
    ctx.cancel.check()?;
    let plan_result = if saved {
        Ok(empty_lane(false))
    } else {
        let discovery = deps
            .get("accountSlotDiscovery")
            .filter(|d| d.is_object())
            .cloned()
            .unwrap_or_else(|| discover_zcode_connection(env));
        plan_lane(ctx, &discovery, &key, region)
    };
    ctx.cancel.check()?;

    let lanes: Vec<&Lane> = std::iter::once(&key_result).chain(plan_result.as_ref().ok()).collect();
    let windows: Vec<Value> = lanes.iter().flat_map(|l| l.windows.iter().cloned()).collect();
    let account_key = lanes.iter().map(|l| l.account_key.as_str()).find(|k| !k.is_empty()).unwrap_or("");
    let account_label = lanes.iter().map(|l| l.plan.as_str()).find(|k| !k.is_empty()).unwrap_or("");
    let key_error = key_result.error.as_ref();
    let has_anything = lanes.iter().any(|l| l.has_anything);
    let balance = lanes.iter().find_map(|l| l.balance.clone());
    let plan_error = match &plan_result {
        Err(e) => Some(e.clone()),
        Ok(l) => l.error.clone(),
    };
    let plan_attempted = key.is_empty() && plan_result.as_ref().is_ok_and(|l| l.attempted);
    let source = if !key.is_empty() {
        "api"
    } else if has_anything || plan_error.is_some() || plan_attempted {
        "oauth"
    } else {
        ""
    };
    let status = if let Some(e) = key_error {
        e.provider_status().as_str()
    } else if let Some(e) = &plan_error {
        if e.status == "sourceRateLimited" { "sourceRateLimited" } else { "unavailable" }
    } else if has_anything {
        "ok"
    } else if !key.is_empty() || plan_attempted {
        "unavailable"
    } else {
        "notConfigured"
    };
    let mut row = json!({
        "provider": "zai", "source": source, "status": status, "updatedAt": iso_from_ms(now),
        "windows": windows, "region": region
    });
    if !account_key.is_empty() {
        row["accountKey"] = json!(account_key);
    }
    if !account_label.is_empty() {
        row["accountLabel"] = json!(account_label);
    }
    if let Some(b) = balance {
        row["balance"] = b;
    }
    Ok(row)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-zai-{name}-{}-{}", std::process::id(), now_ms()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_with(home: &Path) -> Env {
        [
            ("HOME".to_string(), home.to_string_lossy().into_owned()),
            ("TOKEN_MONITOR_SHARED_DIR".into(), home.to_string_lossy().into_owned()),
        ]
        .into()
    }

    fn opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    #[test]
    fn token_and_region() {
        let env: Env = [("GLM_API_KEY".to_string(), " 'g' ".to_string())].into();
        assert_eq!(zai_token(&env, ""), "g");
        assert_eq!(zai_token(&env, "x"), "x");
        assert_eq!(
            zai_region("", &[("Z_AI_API_HOST".to_string(), "https://open.bigmodel.cn".to_string())].into()),
            "bigmodel-cn"
        );
        assert_eq!(zai_region("china", &Env::new()), "bigmodel-cn");
        assert_eq!(zai_region("", &Env::new()), "global");
    }

    #[test]
    fn parse_usage_maps_windows() {
        let quota = json!({ "data": { "level": "pro", "limits": [
            { "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "usage": 1000, "currentValue": 120, "remaining": 850, "percentage": 12.5 },
            { "type": "TOKENS_LIMIT", "unit": 6, "number": 1, "usage": 2000, "currentValue": 250, "remaining": 1500, "percentage": 25 },
            { "type": "TIME_LIMIT", "remaining": 9, "percentage": 40 }
        ] } });
        let sub = json!({ "data": [{ "product_name": "GLM Coding Pro", "next_renew_time": "2026-07-13T00:00:00Z" }] });
        let (plan, w) = parse_zai_usage(&quota, Some(&sub));
        assert_eq!(plan, "GLM Coding Pro");
        assert_eq!(w.len(), 3);
        assert_eq!(
            (w[0]["kind"].as_str(), w[0]["label"].as_str(), w[0]["usedPercent"].as_f64()),
            (Some("session"), Some("5-hour"), Some(15.0))
        );
        assert_eq!(w[0]["windowMinutes"], 300);
        assert_eq!(
            (w[1]["kind"].as_str(), w[1]["usedPercent"].as_f64(), w[1]["windowMinutes"].as_i64()),
            (Some("weekly"), Some(25.0), Some(10080))
        );
        assert_eq!((w[2]["label"].as_str(), w[2]["remaining"].as_i64()), (Some("MCP"), Some(9)));
        assert_eq!(w[2]["resetsAt"], "2026-07-13T00:00:00.000Z");
        assert!(w[2].get("windowMinutes").is_none());
        // A single 5-hour limit is the session; CREDIT_LIMIT counts as tokens.
        let (_, w) = parse_zai_usage(
            &json!({ "data": { "limits": [{ "type": "CREDIT_LIMIT", "unit": 3, "number": 5, "percentage": 40 }] } }),
            None,
        );
        assert_eq!((w.len(), w[0]["kind"].as_str()), (1, Some("session")));
        assert_eq!(display_plan_text("glm_coding-pro"), "GLM Coding Pro");
        assert_eq!(display_plan_text("zai lite"), "Z.ai Lite");
    }

    #[test]
    fn start_plan_buckets() {
        let payload = json!({ "code": 0, "data": {
            "plans": [{ "plan_id": "zcode-v3-start-plan-wk-0904", "name": "ZCode Weekend Build", "status": "active", "entitlements": [{ "entitlement_id": "e1", "period": "one_time" }] }],
            "balances": [{ "entitlement_id": "e1", "plan_id": "zcode-v3-start-plan-wk-0904", "show_name": "GLM-5.3-Flash", "total_units": 305000000, "used_units": 109149447, "remaining_units": 195850553, "expires_at": "1790000000" }]
        } });
        let (plan, w) = parse_zcode_start_plan_balances(&payload);
        assert_eq!(plan, "ZCode Weekend Build");
        assert_eq!(w.len(), 1);
        assert_eq!((w[0]["limit"].as_i64(), w[0]["kind"].as_str()), (Some(305000000), Some("billing")));
        assert_eq!(w[0]["boundaryKind"], "expiry");
        assert_eq!(w[0]["limitId"], "zcode-v3-start-plan-wk-0904");
        assert_eq!(w[0]["resetsAt"], iso_from_ms(1_790_000_000_000));
    }

    #[test]
    fn not_configured_without_key_or_zcode() {
        let home = scratch("none");
        let ctx = ProbeContext::for_test(env_with(&home), FixtureTransport::new());
        let row = fetch_zai_limits(&opts(&[]), &ctx).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("notConfigured"), Some("")));
    }

    #[test]
    fn key_lane_queries_quota_balance_then_subscription() {
        let home = scratch("key");
        let fx = FixtureTransport::new();
        fx.respond_json(
            &zai_quota_url("global"),
            200,
            &json!({ "data": { "limits": [{ "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 10 }] } }),
        );
        fx.respond_json(
            &zai_balance_url("global"),
            200,
            &json!({ "data": { "availableBalance": "0E-9", "totalSpendAmount": 3 } }),
        );
        fx.respond_json(&zai_subscription_url("global"), 200, &json!({ "data": [{ "product_name": "GLM Coding" }] }));
        let ctx = ProbeContext::for_test(env_with(&home), fx.clone());
        let row = fetch_zai_limits(&opts(&[("zaiApiKey", "zai-token")]), &ctx).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("ok"), Some("api")));
        assert_eq!(row["accountLabel"], "GLM Coding");
        assert_eq!(row["accountKey"], hash_key(&["zai", "zai-token"]));
        let balance = row["windows"].as_array().unwrap().iter().find(|w| w["metric"] == "credits").unwrap().clone();
        assert_eq!((balance["remaining"].as_f64(), balance["currency"].as_str()), (Some(0.0), Some("USD")));
        assert_eq!(row["balance"]["allTimeSpend"], 0);
        let reqs = fx.requests.lock().unwrap();
        let urls: Vec<&str> = reqs.iter().map(|r| r.url.as_str()).collect();
        assert_eq!(urls, vec![zai_quota_url("global"), zai_balance_url("global"), zai_subscription_url("global")]);
        assert!(reqs.iter().all(|r| r.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer zai-token")));
        assert!(home.join(SPEND_STORE_FILE).exists());
        let normalized = tm_core::limits::normalize_limit_provider(&row).unwrap();
        assert_eq!(normalized.provider, "zai");
    }

    #[test]
    fn revoked_key_body_code_is_unauthorized_and_bigmodel_region() {
        let home = scratch("revoked");
        let fx = FixtureTransport::new();
        fx.respond_json(&zai_quota_url("bigmodel-cn"), 200, &json!({ "code": 401, "msg": "token expired" }));
        fx.respond_json(&zai_balance_url("bigmodel-cn"), 200, &json!({ "code": 500 }));
        let ctx = ProbeContext::for_test(env_with(&home), fx.clone());
        let row = fetch_zai_limits(&opts(&[("zaiApiKey", "k"), ("zaiApiRegion", "bigmodel-cn")]), &ctx).unwrap();
        assert_eq!((row["status"].as_str(), row["region"].as_str()), (Some("unauthorized"), Some("bigmodel-cn")));
    }

    fn write_zcode(home: &Path, files: &[(&str, Value)]) {
        let dir = home.join(".zcode").join("v2");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, value) in files {
            std::fs::write(dir.join(name), value.to_string()).unwrap();
        }
    }

    #[test]
    fn zcode_mirror_quota_and_weekend_buckets() {
        let home = scratch("zcode");
        write_zcode(
            &home,
            &[
                (
                    "setting.json",
                    json!({ "providerFamilyDomain": "zai", "modelProviderFamilySelectedKeys": { "zai": "coding-plan:builtin:zai-coding-plan" } }),
                ),
                (
                    "config.json",
                    json!({ "provider": {
                "builtin:zai-coding-plan": { "enabled": true, "options": { "apiKey": "coding-mirror" } },
                "builtin:zai-start-plan": { "enabled": false, "options": { "apiKey": "start-jwt" } } } }),
                ),
                ("telemetry-state.json", json!({ "deviceMid": "dm" })),
            ],
        );
        let fx = FixtureTransport::new();
        fx.respond_json(&zai_quota_url("global"), 200, &json!({ "data": { "limits": [{ "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 40 }], "planName": "GLM Coding Pro" } }));
        fx.respond_json(
            &zai_subscription_url("global"),
            200,
            &json!({ "data": [{ "product_name": "GLM Coding Pro" }] }),
        );
        fx.respond_json(ZCODE_BILLING_URL, 200, &json!({ "code": 0, "data": {
            "plans": [{ "plan_id": "p", "name": "ZCode Weekend Build", "status": "active", "entitlements": [{ "entitlement_id": "e1", "period": "one_time" }] }],
            "balances": [{ "entitlement_id": "e1", "plan_id": "p", "show_name": "GLM-5.3-Flash", "total_units": 305000000, "used_units": 1, "remaining_units": 304999999 }] } }));
        let ctx = ProbeContext::for_test(env_with(&home), fx.clone());
        let row = fetch_zai_limits(&opts(&[]), &ctx).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("ok"), Some("oauth")));
        assert_eq!(row["accountLabel"], "GLM Coding Pro");
        assert_eq!(row["accountKey"], hash_key(&["zai", "coding-mirror"]));
        let windows = row["windows"].as_array().unwrap();
        assert!(windows.iter().any(|w| w["kind"] == "session"));
        assert_eq!(windows.iter().find(|w| w.get("limitId").is_some()).unwrap()["limit"], 305000000);
        let reqs = fx.requests.lock().unwrap();
        let billing = reqs.iter().find(|r| r.url == ZCODE_BILLING_URL).unwrap();
        assert!(billing.headers.iter().any(|(k, v)| k == "X-Device-Mid" && v == "dm"));
        assert!(billing.headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer start-jwt"));
        drop(reqs);
        // The same console key queries quota once (mirror dedupe).
        let fx2 = FixtureTransport::new();
        for r in [
            zai_quota_url("global"),
            zai_subscription_url("global"),
            zai_balance_url("global"),
            ZCODE_BILLING_URL.to_string(),
        ] {
            fx2.respond_json(&r, 200, &json!({ "data": { "limits": [{ "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 40 }] } }));
        }
        let ctx = ProbeContext::for_test(env_with(&home), fx2.clone());
        fetch_zai_limits(&opts(&[("zaiApiKey", "coding-mirror")]), &ctx).unwrap();
        assert_eq!(fx2.requests.lock().unwrap().iter().filter(|r| r.url == zai_quota_url("global")).count(), 1);
        let found = discover_account_slots(&env_with(&home)).unwrap();
        assert_eq!(found[0].values["zaiApiKey"], "coding-mirror");
        assert!(found[0].combine_matching_credential);
    }

    #[test]
    fn encrypted_store_identity_without_key_refuses_mirror() {
        let home = scratch("enc");
        let env: Env = {
            let mut e = env_with(&home);
            e.insert("ZCODE_CREDENTIAL_SECRET".into(), "s3cret".into());
            e
        };
        let seal = |plain: &str| {
            let key: [u8; 32] = sha256("s3cret").try_into().unwrap();
            let iv = [7u8; 12];
            let (c, t) = super::super::group_d_util::aes256_gcm_encrypt(&key, &iv, plain.as_bytes());
            let enc = super::super::group_d_util::base64url_encode;
            format!("enc:v1:{}.{}.{}", enc(&iv), enc(&t), enc(&c))
        };
        assert_eq!(decrypt_zcode_credential(Some(&json!(seal("jwt"))), &env).as_deref(), Some("jwt"));
        write_zcode(
            &home,
            &[
                (
                    "setting.json",
                    json!({ "providerFamilyDomain": "zai", "providerFamilyConnectionSelections": { "zai": { "kind": "individual-coding-plan" } } }),
                ),
                (
                    "config.json",
                    json!({ "provider": { "builtin:zai-coding-plan": { "enabled": true, "options": { "apiKey": "mirror" } } } }),
                ),
                (
                    "credentials.json",
                    json!({ "zcodejwttoken": seal("live-jwt"), "oauth:zai:user_info": seal(r#"{"user_id":"u 1"}"#) }),
                ),
            ],
        );
        let discovery = discover_zcode_connection(&env);
        assert_eq!(discovery["reason"], "coding_plan_key_missing");
        assert_eq!(discovery["billing"]["credential"]["token"], "live-jwt");
        // With the account's own key entry, it wins over the mirror.
        write_zcode(
            &home,
            &[(
                "credentials.json",
                json!({
            "oauth:zai:user_info": seal(r#"{"user_id":"u 1"}"#),
            "account-provider:coding-plan:account:zai-individual-coding-plan:account:u%201:api-key": seal("own-key") }),
            )],
        );
        let discovery = discover_zcode_connection(&env);
        assert_eq!(
            (discovery["entitled"].as_bool(), discovery["credential"]["token"].as_str()),
            (Some(true), Some("own-key"))
        );
        assert!(discovery.get("billing").is_none());
    }

    #[test]
    fn spend_tracking_records_positive_deltas() {
        let dir = scratch("spend");
        let path = dir.join(SPEND_STORE_FILE);
        let now = now_ms();
        let first = record_cumulative_spend("k", Some(10.0), now, &path).unwrap();
        assert_eq!(first["allTimeSpend"], 0);
        let second = record_cumulative_spend("k", Some(12.5), now + 1000, &path).unwrap();
        assert_eq!((second["allTimeSpend"].as_f64(), second["todaySpend"].as_f64()), (Some(2.5), Some(2.5)));
        assert!(record_cumulative_spend("k", None, now, &path).is_none());
    }
}
