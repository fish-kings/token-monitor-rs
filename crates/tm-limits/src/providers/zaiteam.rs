//! GLM Team limits (upstream `src/shared/providers/zaiteam/{account,limits}.js`).
//!
//! A team API key plus the organization/project selectors read the BigModel
//! CN team quota. The quota body shares the personal Z.ai envelope, so the
//! needed half of `providers/zai/limits.js` (`parseZaiUsage`, `readZaiBody`)
//! is ported here.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, normalize_iso, number_or_null};

use super::group_a_util::{clean_secret, env_get, raw_setting, status_row};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const ZAI_TEAM_QUOTA_URL: &str = "https://open.bigmodel.cn/api/monitor/usage/quota/limit?type=2";
const ZAI_TEAM_KEY_NAMES: &[&str] = &["ZAI_TEAM_API_KEY", "BIGMODEL_TEAM_API_KEY"];
const ZAI_TEAM_REGION: &str = "bigmodel-cn";
const ZAI_TEAM_FETCH_TIMEOUT_MS: u64 = 12_000;

/// The GLM Team provider.
#[derive(Default)]
pub struct ZaiTeamLimits;

impl ZaiTeamLimits {
    pub fn new() -> Self {
        ZaiTeamLimits
    }
}

fn resolve_token(env: &Env) -> String {
    zai_team_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "zaiteam",
            vec![AccountSource {
                id: "api",
                kind: SourceKind::ApiKey,
                relation: SourceRelation::Single,
                products: &["zaiteam"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("zaiTeamApiKey").resolve(resolve_token),
            AccountField::credential("zaiTeamOrganizationId").env_fallback(&["ZAI_TEAM_ORGANIZATION_ID"]),
            AccountField::credential("zaiTeamProjectId").env_fallback(&["ZAI_TEAM_PROJECT_ID"]),
        ];
        decl.form_fields = vec![
            FormField { key: "zaiTeamApiKey", required: true, secret: true },
            FormField { key: "zaiTeamOrganizationId", required: true, secret: false },
            FormField { key: "zaiTeamProjectId", required: true, secret: false },
        ];
        decl.status_credential = Some("zaiTeamApiKey");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for ZaiTeamLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_zai_team_limits(options, ctx).map(|row| vec![row])
    }

    /// `isZaiTeamServerAccountKey`: the organization/project pair names the
    /// quota pool; rotating the key keeps the identity.
    fn proves_server_account(&self, key: &str, values: &Values, _aliases: &[String]) -> bool {
        let get = |k: &str| clean_secret(values.get(k).map(String::as_str).unwrap_or(""));
        let (organization, project) = (get("zaiTeamOrganizationId"), get("zaiTeamProjectId"));
        !organization.is_empty() && !project.is_empty() && key == hash_key(&["zaiteam", &organization, &project])
    }
}

/// `zaiTeamToken(env, explicitKey)`.
pub fn zai_team_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    ZAI_TEAM_KEY_NAMES.iter().map(|n| clean_secret(env_get(env, n))).find(|v| !v.is_empty()).unwrap_or_default()
}

fn selector(settings: &Map<String, Value>, key: &str, env: &Env, env_name: &str) -> String {
    let setting = raw_setting(settings, key);
    clean_secret(if setting.is_empty() { env_get(env, env_name) } else { &setting })
}

// ---------------------------------------------------------------------------
// `providers/zai/limits.js` (the parts the team quota shares)
// ---------------------------------------------------------------------------

fn zai_window_minutes(unit: Option<f64>, number: Option<f64>) -> Option<f64> {
    let (unit, number) = (unit?, number?);
    if number <= 0.0 {
        return None;
    }
    match unit as i64 {
        _ if unit.fract() != 0.0 => None,
        5 => Some(number),
        3 => Some(number * 60.0),
        1 => Some(number * 24.0 * 60.0),
        6 => Some(number * 7.0 * 24.0 * 60.0),
        _ => None,
    }
}

fn first_present<'a>(limit: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| limit.get(*k).filter(|v| !v.is_null()))
}

fn zai_used_percent(limit: &Value) -> Option<f64> {
    let total = number_or_null(limit.get("usage"));
    let remaining = number_or_null(limit.get("remaining"));
    let current = number_or_null(first_present(limit, &["currentValue", "current_value"]));
    if let Some(total) = total.filter(|t| *t > 0.0) {
        let used_raw = match (remaining, current) {
            (Some(r), None) => Some(total - r),
            (Some(r), Some(c)) => Some((total - r).max(c)),
            (None, Some(c)) => Some(c),
            (None, None) => None,
        };
        if let Some(raw) = used_raw {
            let used = raw.clamp(0.0, total);
            return Some((used / total * 100.0).clamp(0.0, 100.0));
        }
    }
    number_or_null(first_present(limit, &["percentage", "usedPercent", "used_percent"])).map(|p| p.clamp(0.0, 100.0))
}

/// `displayPlanText` (Z.ai variant).
fn zai_display_plan_text(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() {
        return String::new();
    }
    let spaced: String = raw.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    let words: Vec<String> = spaced
        .split_whitespace()
        .map(|w| {
            let lower = w.to_lowercase();
            if lower == "glm" {
                return "GLM".to_string();
            }
            if lower == "zai" || lower == "z.ai" {
                return "Z.ai".to_string();
            }
            // `\b\w` uppercases the first char of every word-run.
            let mut out = String::new();
            let mut prev_word = false;
            for c in w.chars() {
                let is_word = c.is_ascii_alphanumeric() || c == '_';
                out.extend(if is_word && !prev_word { c.to_uppercase().collect::<Vec<_>>() } else { vec![c] });
                prev_word = is_word;
            }
            out
        })
        .collect();
    words.join(" ")
}

fn plan_from_quota(quota: &Value) -> String {
    let Some(data) = quota.get("data").filter(|d| d.is_object()) else { return String::new() };
    for field in ["planName", "plan_name", "packageName", "package_name", "plan", "plan_type", "planType", "level"] {
        let value = tm_core::limits::util::text(data.get(field));
        if !value.is_empty() {
            return zai_display_plan_text(&value);
        }
    }
    String::new()
}

fn zai_window(
    limit: &Value,
    kind: &str,
    label: &str,
    include_minutes: bool,
    reset_description: Option<&str>,
) -> Option<Value> {
    let used = zai_used_percent(limit)?;
    let minutes = zai_window_minutes(number_or_null(limit.get("unit")), number_or_null(limit.get("number")));
    let resets_at = normalize_iso(first_present(limit, &["nextResetTime", "next_reset_time"]));
    let mut window = json!({
        "kind": kind, "label": label, "usedPercent": used,
        "remainingPercent": (100.0 - used).clamp(0.0, 100.0), "showMeter": true
    });
    let map = window.as_object_mut()?;
    if include_minutes && let Some(m) = minutes {
        map.insert("windowMinutes".into(), json!(m));
    }
    if let Some(r) = resets_at {
        map.insert("resetsAt".into(), json!(r));
    }
    if let Some(d) = reset_description {
        map.insert("resetDescription".into(), json!(d));
    }
    Some(window)
}

/// `parseZaiUsage(quotaBody, null)`: `(plan, windows)`.
pub fn parse_zai_usage(quota: &Value) -> (String, Vec<Value>) {
    let plan = plan_from_quota(quota);
    let limits = quota.pointer("/data/limits").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut token_limits: Vec<Value> = Vec::new();
    let mut time_limit: Option<Value> = None;
    for limit in limits.into_iter().filter(Value::is_object) {
        let ty = tm_core::limits::util::text(first_present(&limit, &["type", "limit_type"])).to_uppercase();
        if zai_used_percent(&limit).is_none() {
            continue;
        }
        match ty.as_str() {
            "TOKENS_LIMIT" | "CREDIT_LIMIT" => token_limits.push(limit),
            "TIME_LIMIT" => time_limit = Some(limit),
            _ => {}
        }
    }
    let minutes_of = |l: &Value| {
        zai_window_minutes(number_or_null(l.get("unit")), number_or_null(l.get("number")))
            .unwrap_or(9_007_199_254_740_991.0)
    };
    token_limits.sort_by(|a, b| minutes_of(a).partial_cmp(&minutes_of(b)).unwrap_or(std::cmp::Ordering::Equal));
    let is_session = |l: &Value| {
        zai_window_minutes(number_or_null(l.get("unit")), number_or_null(l.get("number"))).is_some_and(|m| m <= 360.0)
    };
    let only = token_limits.first();
    let session = if token_limits.len() >= 2 { only } else { only.filter(|l| is_session(l)) };
    let token = if token_limits.len() >= 2 {
        token_limits.last()
    } else if session.is_some() {
        None
    } else {
        only
    };
    let mut windows = Vec::new();
    if let Some(w) = session.and_then(|l| zai_window(l, "session", "5-hour", true, None)) {
        windows.push(w);
    }
    if let Some(w) = token.and_then(|l| zai_window(l, "weekly", "Weekly", true, None)) {
        windows.push(w);
    }
    if let Some(limit) = &time_limit
        && let Some(mut w) = zai_window(limit, "billing", "MCP", false, Some("Monthly"))
    {
        if let Some(remaining) = number_or_null(limit.get("remaining")) {
            w["remaining"] = json!(remaining);
        }
        windows.push(w);
    }
    (plan, windows)
}

/// `readZaiBody`: a body-level 401/403 under HTTP 200 is a refused credential.
pub fn read_zai_body(body: Value) -> Result<Value, ProbeError> {
    match body.get("code").and_then(Value::as_f64) {
        Some(code) if code == 401.0 || code == 403.0 => Err(ProbeError::unauthorized(format!("answered code {code}"))),
        _ => Ok(body),
    }
}

/// `fetchZaiTeamLimits`.
pub fn fetch_zai_team_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let env = &ctx.env;
    let key = zai_team_token(env, &raw_setting(&options.settings, "zaiTeamApiKey"));
    let organization = selector(&options.settings, "zaiTeamOrganizationId", env, "ZAI_TEAM_ORGANIZATION_ID");
    let project = selector(&options.settings, "zaiTeamProjectId", env, "ZAI_TEAM_PROJECT_ID");
    let base = json!({ "source": "api", "region": ZAI_TEAM_REGION });
    if key.is_empty() || organization.is_empty() || project.is_empty() {
        return Ok(status_row("zaiteam", LimitStatus::NotConfigured, base));
    }
    let result = (|| -> Result<Value, ProbeError> {
        let request = Request::get(ZAI_TEAM_QUOTA_URL)
            .header("Authorization", format!("Bearer {key}"))
            .header("bigmodel-organization", organization.as_str())
            .header("bigmodel-project", project.as_str())
            .header("Accept", "application/json")
            .timeout_ms(ZAI_TEAM_FETCH_TIMEOUT_MS);
        let response = ctx.http.send(request)?;
        if !response.ok() {
            let status = match response.status {
                401 | 403 => LimitStatus::Unauthorized,
                429 => LimitStatus::SourceRateLimited,
                _ => LimitStatus::Unavailable,
            };
            return Err(
                ProbeError::new(status, format!("returned {}", response.status)).with_http_status(response.status)
            );
        }
        read_zai_body(response.json()?)
    })();
    match result {
        Ok(quota) => {
            let (plan, windows) = parse_zai_usage(&quota);
            let status = if windows.is_empty() { LimitStatus::Unavailable } else { LimitStatus::Ok };
            let mut row = base;
            super::group_a_util::merge(
                &mut row,
                json!({
                    "accountKey": hash_key(&["zaiteam", &organization, &project]),
                    "accountLabel": if plan.is_empty() { "Team".to_string() } else { plan },
                    "windows": windows
                }),
            );
            Ok(status_row("zaiteam", status, row))
        }
        Err(error) if error.is_abort() => Err(error),
        Err(error) => Ok(status_row("zaiteam", error.provider_status(), base)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn options(key: &str, org: &str, project: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in [("zaiTeamApiKey", key), ("zaiTeamOrganizationId", org), ("zaiTeamProjectId", project)] {
            if !v.is_empty() {
                o.settings.insert(k.into(), json!(v));
            }
        }
        o
    }

    fn run(options: &ProbeOptions, env: Env, body: Option<(u16, Value)>) -> (LimitProvider, Vec<Request>) {
        let f = FixtureTransport::new();
        if let Some((status, body)) = body {
            f.respond_json(ZAI_TEAM_QUOTA_URL, status, &body);
        }
        let ctx = ProbeContext::for_test(env, f.clone());
        let row = normalize_limit_provider(&fetch_zai_team_limits(options, &ctx).unwrap()).unwrap();
        let reqs = f.requests.lock().unwrap().clone();
        (row, reqs)
    }

    #[test]
    fn token_env_names() {
        let env = |k: &str, v: &str| -> Env { [(k.to_string(), v.to_string())].into() };
        assert_eq!(zai_team_token(&env("ZAI_TEAM_API_KEY", "  \"team-key\"  "), ""), "team-key");
        assert_eq!(zai_team_token(&env("BIGMODEL_TEAM_API_KEY", "bm-team-key"), ""), "bm-team-key");
        assert_eq!(zai_team_token(&Env::new(), "settings-key"), "settings-key");
        assert_eq!(zai_team_token(&env("ZAI_API_KEY", "personal-key"), ""), "");
    }

    #[test]
    fn not_configured_without_any_credential() {
        for o in [options("", "org-1", "proj-1"), options("team-key", "", "proj-1"), options("team-key", "org-1", "")] {
            let (row, reqs) = run(&o, Env::new(), None);
            assert_eq!(row.status, LimitStatus::NotConfigured);
            assert_eq!(row.region, "bigmodel-cn");
            assert!(reqs.is_empty());
        }
    }

    #[test]
    fn sends_team_headers_and_maps_windows() {
        let body = json!({ "code": 200, "success": true, "data": { "level": "max", "limits": [
            { "type": "TIME_LIMIT", "unit": 5, "number": 1, "usage": 4000, "currentValue": 2, "remaining": 3998, "percentage": 1 },
            { "type": "TOKENS_LIMIT", "unit": 3, "number": 5, "percentage": 26 },
            { "type": "TOKENS_LIMIT", "unit": 6, "number": 1, "percentage": 5 }
        ] } });
        let (row, reqs) = run(&options("team-key", "org-xxx", "proj_xxx"), Env::new(), Some((200, body)));
        assert_eq!(row.status, LimitStatus::Ok);
        assert_eq!(row.region, "bigmodel-cn");
        assert_eq!(row.account_label, "Max");
        assert_eq!(row.account_key, hash_key(&["zaiteam", "org-xxx", "proj_xxx"]));
        let headers: Vec<(String, String)> = reqs[0].headers.clone();
        let expect = [
            ("Authorization", "Bearer team-key"),
            ("bigmodel-organization", "org-xxx"),
            ("bigmodel-project", "proj_xxx"),
            ("Accept", "application/json"),
        ];
        assert_eq!(headers, expect.map(|(k, v)| (k.to_string(), v.to_string())));
        assert_eq!(row.windows.len(), 3);
        assert_eq!((row.windows[0].label.as_str(), row.windows[0].used_percent), ("5-hour", Some(26.0)));
        assert_eq!((row.windows[1].label.as_str(), row.windows[1].used_percent), ("Weekly", Some(5.0)));
        assert_eq!(row.windows[2].label, "MCP");
    }

    #[test]
    fn auth_failures_and_no_plan() {
        let o = options("bad-key", "org-1", "proj-1");
        let (row, _) = run(&o, Env::new(), Some((401, json!({}))));
        assert_eq!(row.status, LimitStatus::Unauthorized);
        for code in [401, 403] {
            let (row, _) =
                run(&o, Env::new(), Some((200, json!({ "code": code, "msg": "token expired or incorrect" }))));
            assert_eq!(row.status, LimitStatus::Unauthorized);
            assert!(row.windows.is_empty());
        }
        let (row, _) = run(&o, Env::new(), Some((200, json!({ "code": 500, "msg": "当前用户不存在coding plan" }))));
        assert_eq!(row.status, LimitStatus::Unavailable);
        let f = FixtureTransport::new();
        f.respond(ZAI_TEAM_QUOTA_URL, Ok(Response::new(200, Vec::new(), b"<html>".to_vec())));
        let ctx = ProbeContext::for_test(Env::new(), f);
        assert_eq!(fetch_zai_team_limits(&o, &ctx).unwrap()["status"], "unavailable");
    }

    #[test]
    fn env_fallback_and_server_key() {
        let env: Env = [
            ("ZAI_TEAM_API_KEY", "env-team-key"),
            ("ZAI_TEAM_ORGANIZATION_ID", "org-env"),
            ("ZAI_TEAM_PROJECT_ID", "proj-env"),
        ]
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .into();
        let body =
            json!({ "data": { "limits": [{ "type": "TOKENS_LIMIT", "unit": 6, "number": 1, "percentage": 7 }] } });
        let (row, _) = run(&ProbeOptions::default(), env, Some((200, body)));
        assert_eq!(row.status, LimitStatus::Ok);
        assert_eq!(row.account_key, hash_key(&["zaiteam", "org-env", "proj-env"]));
        assert_eq!(row.account_label, "Team");
        let values: Values = [("zaiTeamOrganizationId", "o"), ("zaiTeamProjectId", "p")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        assert!(ZaiTeamLimits::new().proves_server_account(&hash_key(&["zaiteam", "o", "p"]), &values, &[]));
        assert!(declaration().validate().is_ok());
    }
}
