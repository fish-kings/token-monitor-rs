//! Zed limits (upstream `src/shared/providers/zed/{account,limits}.js`).
//!
//! A pasted dashboard.zed.dev Cookie header (`zedCookie`, or
//! `TOKEN_MONITOR_ZED_COOKIE` / `ZED_COOKIE`) reads cloud.zed.dev's billing
//! usage and (optionally) the current subscription. Only the `zed.session`
//! and Cloudflare helper cookies are ever forwarded.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, parse_iso_ms, parse_js_number};

use super::group_a_util::{clean_secret, env_get, has_control, merge, raw_setting, status_row};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const ZED_BILLING_USAGE_URL: &str = "https://cloud.zed.dev/frontend/billing/usage";
pub const ZED_BILLING_SUBSCRIPTION_URL: &str = "https://cloud.zed.dev/frontend/billing/subscriptions/current";
const ZED_SUBSCRIPTION_TIMEOUT_MS: u64 = 6_000;
const ZED_SESSION_COOKIE: &str = "zed.session";
const FORWARDED: [&str; 4] = [ZED_SESSION_COOKIE, "c15t", "__cf_bm", "cf_clearance"];

/// The Zed provider.
#[derive(Default)]
pub struct ZedLimits;

impl ZedLimits {
    pub fn new() -> Self {
        ZedLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "zed",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["zed"],
            }],
        );
        decl.fields =
            vec![AccountField::credential("zedCookie").env_fallback(&["TOKEN_MONITOR_ZED_COOKIE", "ZED_COOKIE"])];
        decl.form_fields = vec![FormField { key: "zedCookie", required: true, secret: true }];
        decl.status_credential = Some("zedCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for ZedLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_zed_limits(options, ctx).map(|row| vec![row])
    }
}

fn cookie_pairs(value: &str) -> Vec<(String, String)> {
    let mut header = clean_secret(value);
    if header.len() >= 6 && header[..6].eq_ignore_ascii_case("cookie") && header[6..].trim_start().starts_with(':') {
        header = header[6..].trim_start()[1..].trim().to_string();
    }
    if header.is_empty() || has_control(&header) {
        return Vec::new();
    }
    header
        .split(';')
        .filter_map(|part| {
            let sep = part.find('=').filter(|i| *i > 0)?;
            let name = part[..sep].trim();
            let value = part[sep + 1..].trim();
            let valid =
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c));
            (valid && !value.is_empty()).then(|| (name.to_string(), value.to_string()))
        })
        .collect()
}

/// `normalizeZedCookieHeader`.
pub fn normalize_zed_cookie_header(value: &str) -> String {
    let pairs = cookie_pairs(value);
    if !pairs.iter().any(|(n, _)| n.to_lowercase() == ZED_SESSION_COOKIE) {
        return String::new();
    }
    pairs
        .iter()
        .filter(|(n, _)| FORWARDED.contains(&n.to_lowercase().as_str()))
        .map(|(n, v)| format!("{n}={v}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `zedCookie(env, options)`.
pub fn zed_cookie(env: &Env, setting: &str) -> String {
    std::iter::once(setting)
        .chain(["TOKEN_MONITOR_ZED_COOKIE", "ZED_COOKIE"].iter().map(|n| env_get(env, n)))
        .map(normalize_zed_cookie_header)
        .find(|c| !c.is_empty())
        .unwrap_or_default()
}

/// Zed's non-negative `numberOrNull`.
fn number_or_null(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite() && *v >= 0.0),
        Value::String(s) if !s.trim().is_empty() => parse_js_number(s).filter(|v| *v >= 0.0),
        _ => None,
    }
}

fn to_iso(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) if !s.is_empty() => {
            parse_iso_ms(s).map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
        }
        Some(Value::Number(n)) => n.as_f64().map(|ms| json!(iso_from_ms(ms as i64))).unwrap_or(Value::Null),
        _ => Value::Null,
    }
}

/// `formatPlanLabel`.
pub fn format_plan_label(value: &str) -> String {
    let raw = value.trim();
    let raw = if raw.len() >= 12 && raw[..12].eq_ignore_ascii_case("token_based_") { &raw[12..] } else { raw };
    let spaced: String = raw.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    let cleaned = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    let mut prev_word = false;
    for c in cleaned.chars() {
        let word = c.is_alphanumeric() || c == '_';
        if c.is_alphabetic() && !prev_word {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        prev_word = word;
    }
    out.chars().take(32).collect()
}

/// `parseEditPredictionsWindow`.
pub fn parse_edit_predictions_window(current: &Value) -> Option<Value> {
    let input = current.get("edit_predictions").filter(|v| v.is_object())?;
    match input.get("limit")? {
        Value::Null => Some(json!({
            "kind": "billing", "limitId": "zed.edit-predictions", "label": "Edit Predictions",
            "resetDescription": "", "detail": "Unlimited", "showMeter": false
        })),
        limit => {
            let used = number_or_null(input.get("used"))?;
            let limit = number_or_null(Some(limit)).filter(|l| *l > 0.0)?;
            let remaining = number_or_null(input.get("remaining")).unwrap_or((limit - used).max(0.0));
            let pct = (used / limit * 100.0).min(100.0);
            Some(json!({
                "kind": "billing", "limitId": "zed.edit-predictions", "label": "Edit Predictions", "used": used, "limit": limit,
                "remaining": remaining, "usedPercent": pct, "remainingPercent": 100.0 - pct, "resetDescription": "", "showMeter": true
            }))
        }
    }
}

/// `parseZedBillingUsage`: `(planLabel, windows)`.
pub fn parse_zed_billing_usage(body: &Value, subscription: Option<&Value>) -> Result<(String, Vec<Value>), ProbeError> {
    let current = body
        .get("current_usage")
        .filter(|v| v.is_object())
        .ok_or_else(|| ProbeError::parse("unexpected Zed billing response shape"))?;
    let sub = subscription.and_then(|s| s.get("subscription")).filter(|s| s.is_object());
    let sub_plan = sub.map(|s| format_plan_label(&tm_core::limits::util::text(s.get("name")))).unwrap_or_default();
    let resets = sub.map(|s| to_iso(s.pointer("/period/end_at"))).unwrap_or(Value::Null);
    let plan =
        if sub_plan.is_empty() { format_plan_label(&tm_core::limits::util::text(body.get("plan"))) } else { sub_plan };
    let mut windows = Vec::new();
    if let Some(spend) = current.get("token_spend").filter(|v| v.is_object()) {
        let spend_cents =
            number_or_null(current.get("token_spend_in_cents")).or_else(|| number_or_null(spend.get("spend_in_cents")));
        let limit_cents = number_or_null(spend.get("limit_in_cents"));
        if let (Some(s), Some(l)) = (spend_cents, limit_cents.filter(|l| *l > 0.0)) {
            let (used, limit) = (s / 100.0, l / 100.0);
            let pct = (s / l * 100.0).min(100.0);
            windows.push(json!({
                "kind": "billing", "limitId": "zed.token-spend", "label": "Token Spend", "used": used, "limit": limit,
                "remaining": (limit - used).max(0.0), "usedPercent": pct, "remainingPercent": 100.0 - pct,
                "resetsAt": resets, "currency": "USD", "showMeter": true
            }));
        }
    }
    windows.extend(parse_edit_predictions_window(current));
    if windows.is_empty() {
        return Err(ProbeError::parse("Zed billing response is missing usage"));
    }
    Ok((plan, windows))
}

fn fetch_json(ctx: &ProbeContext, url: &str, cookie: &str, timeout: Option<u64>) -> Result<Value, ProbeError> {
    let mut request = Request::get(url)
        .header("Cookie", cookie)
        .header("Accept", "application/json, text/plain, */*")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("User-Agent", BROWSER_USER_AGENT)
        .error_on_redirect();
    if let Some(ms) = timeout {
        request = request.timeout_ms(ms);
    }
    let response = ctx.http.send(request)?;
    let status = match response.status {
        401 | 403 => Some(LimitStatus::Unauthorized),
        429 => Some(LimitStatus::SourceRateLimited),
        _ if !response.ok() => Some(LimitStatus::Unavailable),
        _ => None,
    };
    if let Some(s) = status {
        return Err(ProbeError::new(s, format!("Zed billing request returned {}", response.status))
            .with_http_status(response.status));
    }
    response.json()
}

/// `fetchZedLimits`.
pub fn fetch_zed_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let cookie = zed_cookie(&ctx.env, &raw_setting(&options.settings, "zedCookie"));
    if cookie.is_empty() {
        return Ok(status_row("zed", LimitStatus::NotConfigured, json!({ "source": "web" })));
    }
    let usage = fetch_json(ctx, ZED_BILLING_USAGE_URL, &cookie, None);
    let subscription = match fetch_json(ctx, ZED_BILLING_SUBSCRIPTION_URL, &cookie, Some(ZED_SUBSCRIPTION_TIMEOUT_MS)) {
        Ok(v) => Some(v),
        Err(e) if e.is_abort() => return Err(e),
        // Subscription enrichment is optional.
        Err(_) => None,
    };
    match usage.and_then(|body| parse_zed_billing_usage(&body, subscription.as_ref())) {
        Ok((plan, windows)) => {
            let pairs = cookie_pairs(&cookie);
            let seed = pairs
                .iter()
                .find(|(n, _)| n.to_lowercase() == ZED_SESSION_COOKIE)
                .map_or(cookie.as_str(), |(_, v)| v.as_str());
            let mut row = json!({ "source": "web" });
            merge(&mut row, json!({ "accountKey": hash_key(&["zed", seed]), "planLabel": plan, "windows": windows }));
            Ok(status_row("zed", LimitStatus::Ok, row))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("zed", e.provider_status(), json!({ "source": "web" }))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;

    fn usage() -> Value {
        json!({ "plan": "token_based_zed_student", "current_usage": { "token_spend_in_cents": 250,
            "token_spend": { "spend_in_cents": 250, "limit_in_cents": 1000, "updated_at": "2026-09-02T01:02:03.000Z" },
            "edit_predictions": { "used": 0, "limit": null, "remaining": null } } })
    }
    fn subscription() -> Value {
        json!({ "subscription": { "id": 1, "name": "Zed Student", "status": "active", "period": { "start_at": "2026-09-01T00:00:00.000Z", "end_at": "2026-10-01T00:00:00.000Z" } } })
    }

    #[test]
    fn cookies_and_plans() {
        assert_eq!(
            normalize_zed_cookie_header("Cookie: analytics=drop; zed.session=abc=def; c15t=xyz; __cf_bm=cf; other=no"),
            "zed.session=abc=def; c15t=xyz; __cf_bm=cf"
        );
        assert_eq!(normalize_zed_cookie_header("c15t=xyz; other=no"), "");
        assert_eq!(normalize_zed_cookie_header("zed.session=abc\nInjected: yes"), "");
        let env: Env = [("TOKEN_MONITOR_ZED_COOKIE".to_string(), "zed.session=env".to_string())].into();
        assert_eq!(zed_cookie(&env, "zed.session=setting"), "zed.session=setting");
        assert_eq!(zed_cookie(&env, ""), "zed.session=env");
        assert_eq!(format_plan_label("token_based_zed_student"), "Zed Student");
        assert_eq!(format_plan_label("zed-pro"), "Zed Pro");
    }

    #[test]
    fn parses_usage() {
        let (plan, w) = parse_zed_billing_usage(&usage(), Some(&subscription())).unwrap();
        assert_eq!(plan, "Zed Student");
        assert_eq!(
            w[0],
            json!({ "kind": "billing", "limitId": "zed.token-spend", "label": "Token Spend", "used": 2.5, "limit": 10.0, "remaining": 7.5,
                "usedPercent": 25.0, "remainingPercent": 75.0, "resetsAt": "2026-10-01T00:00:00.000Z", "currency": "USD", "showMeter": true })
        );
        assert_eq!(w[1]["detail"], "Unlimited");
        let ep = parse_edit_predictions_window(
            &json!({ "edit_predictions": { "used": 500, "limit": 2000, "remaining": 1500 } }),
        )
        .unwrap();
        assert_eq!((ep["usedPercent"].as_f64(), ep["remaining"].as_f64()), (Some(25.0), Some(1500.0)));
        assert!(parse_edit_predictions_window(&json!({ "edit_predictions": { "used": 1 } })).is_none());
        let (_, w) = parse_zed_billing_usage(&usage(), None).unwrap();
        assert!(w[0]["resetsAt"].is_null());
        for body in
            [json!({}), json!({ "current_usage": { "token_spend": { "spend_in_cents": 0, "limit_in_cents": 0 } } })]
        {
            assert!(parse_zed_billing_usage(&body, None).is_err());
        }
    }

    fn run(cookie: &str, f: &Arc<FixtureTransport>) -> Value {
        let mut o = ProbeOptions::default();
        o.settings.insert("zedCookie".into(), json!(cookie));
        fetch_zed_limits(&o, &ProbeContext::for_test(Env::new(), f.clone())).unwrap()
    }

    #[test]
    fn fetch_and_statuses() {
        let f = FixtureTransport::new();
        f.respond_json(ZED_BILLING_USAGE_URL, 200, &usage());
        f.respond_json(ZED_BILLING_SUBSCRIPTION_URL, 200, &subscription());
        let raw = run("zed.session=secret-session; other=x", &f);
        assert_eq!((raw["status"].as_str(), raw["planLabel"].as_str()), (Some("ok"), Some("Zed Student")));
        assert_eq!(raw["accountKey"], hash_key(&["zed", "secret-session"]));
        assert!(!raw.to_string().contains("secret-session"));
        assert!(
            f.requests
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.headers.contains(&("Cookie".into(), "zed.session=secret-session".into())))
        );
        let f = FixtureTransport::new();
        f.respond_json(ZED_BILLING_USAGE_URL, 200, &usage());
        f.respond(ZED_BILLING_SUBSCRIPTION_URL, Ok(Response::new(500, Vec::new(), Vec::new())));
        let raw = run("zed.session=s", &f);
        assert_eq!((raw["status"].as_str(), raw["windows"][0]["resetsAt"].is_null()), (Some("ok"), true));
        assert_eq!(run("", &FixtureTransport::new())["status"], "notConfigured");
        for (status, expected) in
            [(401, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let f = FixtureTransport::new();
            f.respond(ZED_BILLING_USAGE_URL, Ok(Response::new(status, Vec::new(), Vec::new())));
            assert_eq!(run("zed.session=s", &f)["status"], expected);
        }
        assert!(declaration().validate().is_ok());
    }
}
