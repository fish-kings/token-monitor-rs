//! StepFun limits (upstream `src/shared/providers/stepfun/{account,limits,refresh}.js`).
//!
//! A pasted Oasis session token (`stepfunToken`, or
//! `TOKEN_MONITOR_STEPFUN_TOKEN` / `STEPFUN_TOKEN`) reads the plan rate
//! limits and the plan name. When the access half is rejected the refresh
//! half is spent on a new access half through the passport endpoint and the
//! quota request is retried once, exactly as upstream does.
//!
//! A renewed token is persisted into this app's own credential store
//! (`ctx.on_credential_renewed`, upstream `onStepfunTokenRenewed` /
//! `renewAccountSlotCredential` for a saved slot) only while the store still
//! holds the token that was refreshed.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, number_or_null};

use super::group_a_util::{base64url_decode, first_raw, has_control, raw_setting, status_row};
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::credentials::Secret;
use crate::error::{ProbeError, status_for_http};
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{CredentialRenewal, LimitsProvider, ProbeContext, ProbeOptions};

pub const RATE_URL: &str = "https://platform.stepfun.com/api/step.openapi.devcenter.Dashboard/QueryStepPlanRateLimit";
pub const PLAN_URL: &str = "https://platform.stepfun.com/api/step.openapi.devcenter.Dashboard/GetStepPlanStatus";
pub const REFRESH_URL: &str =
    "https://platform.stepfun.com/passport/proto.api.passport.v1.PassportService/RefreshToken";
const DEFAULT_WEBID: &str = "c8a1002d2c457e758785a9979832217c7c0b884c";
const ENV_NAMES: &[&str] = &["TOKEN_MONITOR_STEPFUN_TOKEN", "STEPFUN_TOKEN"];
const PLAN_TIMEOUT_MS: u64 = 1_500;

/// The StepFun provider.
#[derive(Default)]
pub struct StepfunLimits;

impl StepfunLimits {
    pub fn new() -> Self {
        StepfunLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "stepfun",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["stepfun"],
            }],
        );
        decl.fields = vec![AccountField::credential("stepfunToken").env_fallback(ENV_NAMES)];
        decl.form_fields = vec![FormField { key: "stepfunToken", required: true, secret: true }];
        decl.status_credential = Some("stepfunToken");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for StepfunLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_stepfun_limits(options, ctx).map(|row| vec![row])
    }
}

/// `stepfunToken(env, options)`: the bare token from a token, an
/// `Oasis-Token:` header or a cookie string.
pub fn stepfun_token(env: &crate::Env, setting: &str) -> String {
    let input = first_raw(setting, env, ENV_NAMES).trim().to_string();
    // `(?:^|;)\s*Oasis-Token=([^;]+)`, case-insensitive.
    let cookie_value = input.split(';').enumerate().find_map(|(i, part)| {
        let part = if i == 0 { part } else { part.trim_start() };
        let head = part.get(..12)?;
        head.eq_ignore_ascii_case("oasis-token=").then(|| &part[12..]).filter(|v| !v.is_empty())
    });
    let mut raw = cookie_value.unwrap_or(&input).to_string();
    if raw.len() >= 11 && raw[..11].eq_ignore_ascii_case("oasis-token") {
        let rest = raw[11..].trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            raw = rest.to_string();
        }
    }
    let raw = raw.trim();
    if raw.is_empty() || has_control(raw) || raw.contains(';') { String::new() } else { raw.to_string() }
}

fn valid_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// `deviceId(token)`: the `device_id` claim of the last JWT half carrying
/// one, else the default web id.
pub fn device_id(token: &str) -> String {
    for jwt in token.split("...").collect::<Vec<_>>().into_iter().rev() {
        let Some(part) = jwt.split('.').nth(1) else { continue };
        if part.is_empty() || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-') {
            continue;
        }
        if let Ok(claims) = serde_json::from_slice::<Value>(&base64url_decode(part))
            && let Some(id) = claims.get("device_id").and_then(Value::as_str)
            && valid_id(id)
        {
            return id.to_string();
        }
    }
    DEFAULT_WEBID.to_string()
}

fn fraction(value: Option<&Value>) -> Option<f64> {
    number_or_null(value).filter(|n| (0.0..=1.0).contains(n))
}

fn used_percent(left: f64) -> f64 {
    ((1.0 - left) * 100_000.0).round() / 1000.0
}

fn reset_at(value: Option<&Value>) -> Option<String> {
    let seconds = number_or_null(value)?;
    (seconds.fract() == 0.0 && seconds > 0.0 && seconds <= 9_007_199_254_740_991.0 && seconds * 1000.0 <= 8.64e15)
        .then(|| iso_from_ms((seconds * 1000.0) as i64))
}

/// `parseStepfunUsage`.
pub fn parse_stepfun_usage(body: &Value) -> Result<Vec<Value>, ProbeError> {
    if body.get("status").and_then(Value::as_f64) != Some(1.0) {
        let text = format!(
            "{} {}",
            tm_core::limits::util::text(body.get("message")),
            tm_core::limits::util::text(body.get("desc"))
        )
        .to_lowercase();
        let auth = body.get("status").and_then(Value::as_f64) == Some(0.0)
            && ["auth", "token", "login", "登录"].iter().any(|w| text.contains(w));
        let status = if auth { LimitStatus::Unauthorized } else { LimitStatus::Unavailable };
        return Err(ProbeError::new(status, "StepFun rate limit request failed"));
    }
    let credit = body.get("plan_credit_rate_limit").unwrap_or(&Value::Null);
    let session_reset = reset_at(body.get("five_hour_usage_reset_time"));
    let weekly_reset = reset_at(body.get("weekly_usage_reset_time"));
    let present = |k: &str| credit.get(k).is_some_and(|v| !v.is_null());
    let buckets = credit.get("credit_buckets").and_then(Value::as_array);
    let is_credit = session_reset.is_none()
        && weekly_reset.is_none()
        && (present("subscription_credit_left_rate")
            || present("topup_credit_left_rate")
            || buckets.is_some_and(|b| !b.is_empty())
            || number_or_null(body.get("plan_family")) == Some(2.0));
    if is_credit {
        let mut left = None;
        if let Some(buckets) = buckets.filter(|b| !b.is_empty()) {
            let (mut total, mut remaining) = (0.0, 0.0);
            for bucket in buckets {
                let limit = number_or_null(bucket.get("credit_total"));
                let residual = number_or_null(bucket.get("credit_residual"));
                match (limit, residual) {
                    (Some(l), Some(r)) if l > 0.0 && r >= 0.0 && r <= l => {
                        total += l;
                        remaining += r;
                    }
                    _ => return Err(ProbeError::unavailable("StepFun credit buckets incomplete")),
                }
            }
            if !total.is_finite() || !remaining.is_finite() {
                return Err(ProbeError::unavailable("StepFun credit buckets incomplete"));
            }
            left = Some(remaining / total);
        }
        let left = left
            .or_else(|| fraction(credit.get("subscription_credit_left_rate")))
            .or_else(|| fraction(credit.get("topup_credit_left_rate")))
            .ok_or_else(|| ProbeError::unavailable("StepFun credit balance missing"))?;
        let mut window = json!({ "kind": "billing", "label": "Credit", "usedPercent": used_percent(left) });
        if let Some(reset) = reset_at(credit.get("subscription_credit_reset_time")) {
            window["resetsAt"] = json!(reset);
            window["windowMinutes"] = json!(30 * 24 * 60);
        }
        return Ok(vec![window]);
    }
    let session_left = fraction(body.get("five_hour_usage_left_rate"));
    let weekly_left = fraction(body.get("weekly_usage_left_rate"));
    let (Some(sl), Some(wl), Some(sr), Some(wr)) = (session_left, weekly_left, session_reset, weekly_reset) else {
        return Err(ProbeError::unavailable("StepFun rate windows missing"));
    };
    Ok(vec![
        json!({ "kind": "session", "label": "5-hour", "usedPercent": used_percent(sl), "resetsAt": sr, "windowMinutes": 300 }),
        json!({ "kind": "weekly", "label": "Weekly", "usedPercent": used_percent(wl), "resetsAt": wr, "windowMinutes": 10080 }),
    ])
}

/// `accountTokenIdentity`: the refresh half (stable across access renewals).
fn account_token_identity(token: &str) -> String {
    let parts: Vec<&str> = token.split("...").collect();
    if parts.len() > 1 { parts[1..].join("...") } else { token.to_string() }
}

fn stepfun_request(url: &str, token: &str) -> Request {
    let webid = device_id(token);
    Request::post(url)
        .header("Content-Type", "application/json")
        .header("Accept", "application/json")
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("oasis-appid", "10300")
        .header("oasis-platform", "web")
        .header("oasis-webid", webid.as_str())
        .header("Cookie", format!("Oasis-Token={token}; Oasis-Webid={webid}"))
        .body(b"{}".to_vec())
        .error_on_redirect()
}

/// `combineStepfunToken`.
pub fn combine_stepfun_token(access: &str, refresh: &str, previous: &str) -> String {
    let access = access.trim();
    if access.is_empty() || access.contains(';') {
        return String::new();
    }
    let refresh = refresh.trim();
    let refresh = if refresh.is_empty() {
        previous.split("...").skip(1).collect::<Vec<_>>().join("...")
    } else {
        refresh.to_string()
    };
    if refresh.is_empty() { access.to_string() } else { format!("{access}...{refresh}") }
}

/// `refreshStepfunToken`: the renewed pair, `None` on an authentication
/// rejection; transient failures keep their retryable status.
pub fn refresh_stepfun_token(token: &str, ctx: &ProbeContext) -> Result<Option<String>, ProbeError> {
    let response = match ctx.http.send(stepfun_request(REFRESH_URL, token)) {
        Ok(r) => r,
        Err(e) if e.is_abort() => return Err(e),
        Err(_) => return Err(ProbeError::unavailable("StepFun refresh request failed")),
    };
    if !response.ok() {
        let status = status_for_http(response.status);
        if status == LimitStatus::Unauthorized {
            return Ok(None);
        }
        return Err(ProbeError::new(status, format!("StepFun refresh returned {}", response.status)));
    }
    let body = response.json().map_err(|_| ProbeError::unavailable("Invalid StepFun refresh response"))?;
    let text = |p: &str| body.pointer(p).map(|v| tm_core::limits::util::text(Some(v))).unwrap_or_default();
    let renewed = combine_stepfun_token(&text("/accessToken/raw"), &text("/refreshToken/raw"), token);
    if renewed.is_empty() {
        return Err(ProbeError::unavailable("StepFun refresh token missing"));
    }
    Ok(Some(renewed))
}

fn request_json(ctx: &ProbeContext, url: &str, token: &str, timeout_ms: Option<u64>) -> Result<Value, ProbeError> {
    let mut request = stepfun_request(url, token);
    if let Some(ms) = timeout_ms {
        request = request.timeout_ms(ms);
    }
    let response = ctx.http.send(request)?;
    if !response.ok() {
        let status = match response.status {
            401 | 403 => LimitStatus::Unauthorized,
            429 => LimitStatus::SourceRateLimited,
            _ => LimitStatus::Unavailable,
        };
        return Err(
            ProbeError::new(status, format!("StepFun returned {}", response.status)).with_http_status(response.status)
        );
    }
    response.json().map_err(|_| ProbeError::unavailable("Invalid StepFun response"))
}

/// `queryRateLimit`: windows plus the token that worked. Only a successful
/// retry reports the rotation (`onStepfunTokenRenewed` /
/// `renewAccountSlotCredential`); a rotation that cannot be stored costs one
/// extra refresh on the next poll.
fn query_rate_limit(ctx: &ProbeContext, token: &str, raw: &str) -> Result<(Vec<Value>, String), ProbeError> {
    let attempt = |t: &str| request_json(ctx, RATE_URL, t, None).and_then(|body| parse_stepfun_usage(&body));
    match attempt(token) {
        Ok(windows) => Ok((windows, token.to_string())),
        Err(error) if error.status == LimitStatus::Unauthorized.as_str() => {
            let Some(renewed) = refresh_stepfun_token(token, ctx)? else { return Err(error) };
            let windows = attempt(&renewed)?;
            // Stored values may be the pasted cookie header; the store
            // compares against what it holds.
            let previous = if !raw.is_empty() && stepfun_token(&crate::Env::new(), raw) == token { raw } else { token };
            ctx.renew_credential(&CredentialRenewal {
                provider: "stepfun".into(),
                field: "stepfunToken".into(),
                account_id: ctx.saved_slot_id().map(str::to_string),
                previous: Secret::new(previous),
                value: Secret::new(renewed.clone()),
                context: Value::Null,
            });
            Ok((windows, renewed))
        }
        Err(error) => Err(error),
    }
}

/// `fetchStepfunLimits`.
pub fn fetch_stepfun_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web" });
    let raw = raw_setting(&options.settings, "stepfunToken");
    let token = stepfun_token(&ctx.env, &raw);
    if token.is_empty() {
        return Ok(status_row("stepfun", LimitStatus::NotConfigured, base));
    }
    match query_rate_limit(ctx, &token, raw.trim()) {
        Ok((windows, effective)) => {
            let mut label = String::new();
            match request_json(ctx, PLAN_URL, &effective, Some(PLAN_TIMEOUT_MS)) {
                Ok(plan) => {
                    let status_ok = matches!(plan.get("status"), None | Some(Value::Null))
                        || plan.get("status").and_then(Value::as_f64) == Some(1.0);
                    if status_ok && let Some(name) = plan.pointer("/subscription/name").and_then(Value::as_str) {
                        label = name.to_string();
                    }
                }
                Err(e) if e.is_abort() => return Err(e),
                // Plan name is optional; quota remains authoritative.
                Err(_) => {}
            }
            let mut row = base;
            super::group_a_util::merge(
                &mut row,
                json!({
                    "accountKey": hash_key(&["stepfun", &account_token_identity(&effective)]),
                    "accountLabel": label, "windows": windows
                }),
            );
            Ok(status_row("stepfun", LimitStatus::Ok, row))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("stepfun", e.provider_status(), base)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn jwt(device: &str) -> String {
        let claims = json!({ "device_id": device }).to_string();
        let out = crate::providers::helpers::base64url_encode(claims.as_bytes());
        format!("header.{out}.signature")
    }
    fn quota() -> Value {
        json!({ "status": 1, "five_hour_usage_left_rate": 0.8, "weekly_usage_left_rate": 0.6,
            "five_hour_usage_reset_time": "1780000000", "weekly_usage_reset_time": "1780500000" })
    }
    fn options(token: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("stepfunToken".into(), json!(token));
        o
    }
    fn run(token: &str, f: &Arc<FixtureTransport>) -> LimitProvider {
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        normalize_limit_provider(&fetch_stepfun_limits(&options(token), &ctx).unwrap()).unwrap()
    }
    fn header<'a>(r: &'a Request, name: &str) -> &'a str {
        r.headers.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str()).unwrap_or("")
    }
    fn fail(status: u16) -> Result<Response, ProbeError> {
        Ok(Response::new(status, Vec::new(), Vec::new()))
    }

    #[test]
    fn token_pair_uses_refresh_device_id() {
        let token = format!("{}...{}", jwt("access-id"), jwt("refresh-id"));
        assert_eq!(device_id(&token), "refresh-id");
        assert_eq!(device_id("token"), DEFAULT_WEBID);
        let f = FixtureTransport::new();
        f.respond_json(RATE_URL, 200, &quota());
        f.respond_json(PLAN_URL, 200, &json!({ "status": 1, "subscription": { "name": "Coding Plan" } }));
        let row = run(&token, &f);
        assert_eq!(row.status, LimitStatus::Ok);
        assert_eq!(row.account_label, "Coding Plan");
        assert_eq!(row.windows.iter().map(|w| w.used_percent).collect::<Vec<_>>(), vec![Some(20.0), Some(40.0)]);
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        for r in reqs.iter() {
            assert_eq!(header(r, "oasis-webid"), "refresh-id");
            assert_eq!(header(r, "Cookie"), format!("Oasis-Token={token}; Oasis-Webid=refresh-id"));
        }
    }

    #[test]
    fn credit_plans_and_invalid_windows() {
        let windows = parse_stepfun_usage(&json!({ "status": 1, "plan_family": 2,
            "five_hour_usage_left_rate": 0, "weekly_usage_left_rate": 0,
            "five_hour_usage_reset_time": "0", "weekly_usage_reset_time": "0",
            "plan_credit_rate_limit": { "subscription_credit_left_rate": 0.9, "topup_credit_left_rate": 0.1,
                "subscription_credit_reset_time": "1786288293", "credit_buckets": [
                    { "credit_total": "400", "credit_residual": "300" }, { "credit_total": "100", "credit_residual": "100" }] } }))
        .unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!((windows[0]["kind"].as_str(), windows[0]["usedPercent"].as_f64()), (Some("billing"), Some(20.0)));
        assert_eq!(windows[0]["windowMinutes"], 43200);
        let e = parse_stepfun_usage(&json!({ "status": 1, "plan_family": 2 })).unwrap_err();
        assert!(e.message.contains("credit balance missing"));
        let e = parse_stepfun_usage(&json!({ "status": 1, "plan_family": 2, "plan_credit_rate_limit": {
            "subscription_credit_left_rate": 0.8, "credit_buckets": [{ "credit_total": 100, "credit_residual": 80 }, { "credit_total": 100 }] } }))
        .unwrap_err();
        assert!(e.message.contains("credit buckets incomplete"));
        let w = parse_stepfun_usage(&json!({ "status": 1, "plan_family": 2, "plan_credit_rate_limit": {
            "subscription_credit_left_rate": 0.8, "credit_buckets": [] } }))
        .unwrap();
        assert_eq!(w[0]["usedPercent"], 20.0);
        let e = parse_stepfun_usage(&json!({ "status": 1, "five_hour_usage_left_rate": 0, "weekly_usage_left_rate": 0,
            "five_hour_usage_reset_time": "0", "weekly_usage_reset_time": "0" }))
        .unwrap_err();
        assert!(e.message.contains("rate windows missing"));
    }

    #[test]
    fn failed_plan_lookup_keeps_quota_and_statuses() {
        let f = FixtureTransport::new();
        f.respond_json(RATE_URL, 200, &quota());
        f.respond(PLAN_URL, Err(ProbeError::request_timeout("timed out")));
        let row = run("token", &f);
        assert_eq!((row.status, row.account_label.as_str()), (LimitStatus::Ok, ""));
        assert_eq!(stepfun_token(&Env::new(), "Oasis-Token=abc...def; Oasis-Webid=device"), "abc...def");
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(fetch_stepfun_limits(&ProbeOptions::default(), &ctx).unwrap()["status"], "notConfigured");
        let f = FixtureTransport::new();
        f.respond(RATE_URL, fail(401));
        f.respond(REFRESH_URL, fail(401));
        assert_eq!(run("a...b", &f).status, LimitStatus::Unauthorized);
    }

    #[test]
    fn rotates_an_expired_token() {
        let stale = format!("{}...{}", jwt("access-old"), jwt("device-id"));
        let fresh_access = jwt("access-new");
        let fresh = format!("{fresh_access}...{}", jwt("device-id"));
        let f = FixtureTransport::new();
        f.respond(RATE_URL, fail(401));
        f.respond_json(RATE_URL, 200, &quota());
        f.respond_json(
            REFRESH_URL,
            200,
            &json!({ "accessToken": { "raw": fresh_access }, "refreshToken": { "raw": jwt("device-id") } }),
        );
        f.respond_json(PLAN_URL, 200, &json!({ "status": 1, "subscription": { "name": "Coding Plan" } }));
        let row = run(&stale, &f);
        assert_eq!((row.status, row.account_label.as_str()), (LimitStatus::Ok, "Coding Plan"));
        let reqs = f.requests.lock().unwrap();
        let names: Vec<&str> = reqs.iter().map(|r| r.url.rsplit('/').next().unwrap()).collect();
        assert_eq!(names, ["QueryStepPlanRateLimit", "RefreshToken", "QueryStepPlanRateLimit", "GetStepPlanStatus"]);
        assert!(header(&reqs[1], "Cookie").contains("Oasis-Webid=device-id"));
        assert!(header(&reqs[2], "Cookie").contains(&fresh));
        assert!(header(&reqs[3], "Cookie").contains(&fresh));
        // The identity follows the refresh half.
        assert_eq!(row.account_key, hash_key(&["stepfun", &jwt("device-id")]));
        drop(reqs);

        // The rotation is persisted (into this app's store) with the stored
        // raw value as the compare-and-swap expectation.
        let f = FixtureTransport::new();
        f.respond(RATE_URL, fail(401));
        f.respond_json(RATE_URL, 200, &quota());
        f.respond_json(
            REFRESH_URL,
            200,
            &json!({ "accessToken": { "raw": fresh_access }, "refreshToken": { "raw": jwt("device-id") } }),
        );
        let renewals: Arc<std::sync::Mutex<Vec<CredentialRenewal>>> = Arc::default();
        let sink = renewals.clone();
        let mut ctx = ProbeContext::for_test(Env::new(), f);
        ctx.on_credential_renewed = Some(Arc::new(move |r: &CredentialRenewal| {
            sink.lock().unwrap().push(r.clone());
            true
        }));
        let raw = format!("Oasis-Token={stale}; Oasis-Webid=device");
        fetch_stepfun_limits(&options(&raw), &ctx).unwrap();
        let renewals = renewals.lock().unwrap();
        assert_eq!(renewals.len(), 1);
        assert_eq!((renewals[0].field.as_str(), renewals[0].account_id.as_deref()), ("stepfunToken", None));
        assert_eq!((renewals[0].previous.expose(), renewals[0].value.expose()), (raw.as_str(), fresh.as_str()));
    }

    #[test]
    fn refresh_failures_keep_their_status() {
        for (refresh, expected) in [
            (Err(ProbeError::unavailable("offline").with_code("ECONNREFUSED")), LimitStatus::Unavailable),
            (fail(503), LimitStatus::Unavailable),
            (fail(429), LimitStatus::SourceRateLimited),
        ] {
            let f = FixtureTransport::new();
            f.respond(RATE_URL, fail(401));
            f.respond(REFRESH_URL, refresh);
            assert_eq!(run("expired-access...valid-refresh", &f).status, expected);
        }
        for (retry, expected) in [
            (fail(401), LimitStatus::Unauthorized),
            (fail(503), LimitStatus::Unavailable),
            (Ok(Response::new(200, Vec::new(), b"{\"status\":1}".to_vec())), LimitStatus::Unavailable),
        ] {
            let f = FixtureTransport::new();
            f.respond(RATE_URL, fail(401));
            f.respond(RATE_URL, retry);
            f.respond_json(
                REFRESH_URL,
                200,
                &json!({ "accessToken": { "raw": "new" }, "refreshToken": { "raw": "refresh" } }),
            );
            assert_eq!(run("old...refresh", &f).status, expected);
            assert_eq!(f.requests.lock().unwrap().len(), 3);
        }
        assert_eq!(combine_stepfun_token("access", "", "old-access...old-refresh"), "access...old-refresh");
        assert_eq!(combine_stepfun_token("access", "", ""), "access");
        assert_eq!(combine_stepfun_token("access;evil", "refresh", "old"), "");
        assert!(declaration().validate().is_ok());
    }
}
