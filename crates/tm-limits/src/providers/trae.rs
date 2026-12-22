//! Trae CN limits (upstream `src/shared/providers/trae/{account,limits}.js`).
//!
//! Two alternative credentials:
//! - `web`: a www.trae.cn Cookie (`traeCookie`, or `TOKEN_MONITOR_TRAE_COOKIE`
//!   / `TRAE_COOKIE`) is exchanged for a short-lived JWT on every refresh
//!   (never persisted), then reads the authoritative credit summary;
//! - `ide`: a copied `Cloud-IDE-Token` (`traeAccessToken`, plus optional
//!   `traeDeviceId`) reads the entitlement packs.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, number_or_null};

use super::group_a_util::{env_get, merge, status_row};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const TRAE_ENT_USAGE_URL: &str = "https://api.trae.cn/trae/api/v2/pay/ide_user_ent_usage";
pub const TRAE_TOKEN_URL: &str = "https://api.trae.cn/cloudide/api/v3/common/GetUserToken";
pub const TRAE_ENTITLEMENT_URL: &str = "https://api.trae.cn/trae/api/v2/pay/user_current_entitlement_list";

/// The Trae provider.
#[derive(Default)]
pub struct TraeLimits;

impl TraeLimits {
    pub fn new() -> Self {
        TraeLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "trae",
            vec![
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["trae"],
                },
                AccountSource {
                    id: "ide",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["trae"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("traeCookie").env_fallback(&["TOKEN_MONITOR_TRAE_COOKIE", "TRAE_COOKIE"]),
            AccountField::credential("traeAccessToken")
                .env_fallback(&["TOKEN_MONITOR_TRAE_ACCESS_TOKEN", "TRAE_ACCESS_TOKEN"]),
            AccountField::credential("traeDeviceId").env_fallback(&["TOKEN_MONITOR_TRAE_DEVICE_ID", "TRAE_DEVICE_ID"]),
        ];
        decl.form_fields = vec![
            FormField { key: "traeCookie", required: false, secret: true },
            FormField { key: "traeAccessToken", required: false, secret: true },
            FormField { key: "traeDeviceId", required: false, secret: false },
        ];
        decl.credential_choice = vec!["traeCookie", "traeAccessToken"];
        decl.status_credential = Some("traeCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for TraeLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_trae_limits(options, ctx).map(|row| vec![row])
    }
}

/// Trae's `cleanSecret`: also rejects CR/LF (header injection).
fn clean_secret(value: Option<&Value>) -> String {
    let Some(Value::String(s)) = value else { return String::new() };
    let cleaned = super::group_a_util::clean_secret(s);
    if cleaned.contains(['\r', '\n']) { String::new() } else { cleaned }
}

fn first_setting(settings: &Map<String, Value>, env: &Env, key: &str, env_names: &[&str]) -> String {
    let explicit = clean_secret(settings.get(key));
    if !explicit.is_empty() {
        return explicit;
    }
    env_names.iter().map(|n| clean_secret(Some(&json!(env_get(env, n))))).find(|v| !v.is_empty()).unwrap_or_default()
}

fn strip_prefix_ci<'a>(text: &'a str, prefix: &str, then: impl Fn(&'a str) -> Option<&'a str>) -> &'a str {
    if text.len() >= prefix.len() && text[..prefix.len()].eq_ignore_ascii_case(prefix) {
        then(&text[prefix.len()..]).unwrap_or(text)
    } else {
        text
    }
}

/// `traeAccessToken`.
pub fn trae_access_token(env: &Env, settings: &Map<String, Value>) -> String {
    let raw =
        first_setting(settings, env, "traeAccessToken", &["TOKEN_MONITOR_TRAE_ACCESS_TOKEN", "TRAE_ACCESS_TOKEN"]);
    let raw = strip_prefix_ci(&raw, "authorization", |r| r.trim_start().strip_prefix(':').map(str::trim_start));
    let raw = strip_prefix_ci(raw, "cloud-ide-jwt", |r| r.starts_with(char::is_whitespace).then(|| r.trim_start()));
    raw.trim().to_string()
}

/// `traeDeviceId`.
pub fn trae_device_id(env: &Env, settings: &Map<String, Value>) -> String {
    first_setting(settings, env, "traeDeviceId", &["TOKEN_MONITOR_TRAE_DEVICE_ID", "TRAE_DEVICE_ID"])
}

/// `traeCookie`.
pub fn trae_cookie(env: &Env, settings: &Map<String, Value>) -> String {
    let raw = first_setting(settings, env, "traeCookie", &["TOKEN_MONITOR_TRAE_COOKIE", "TRAE_COOKIE"]);
    super::group_a_util::strip_cookie_prefix(&raw).trim().to_string()
}

fn pick<'a>(value: &'a Value, paths: &[&str]) -> Option<&'a Value> {
    paths.iter().find_map(|p| value.pointer(p).filter(|v| !v.is_null()))
}

/// `parseTraeEntUsage`: `(packCount, window)`.
pub fn parse_trae_ent_usage(body: &Value) -> Result<(usize, Value), ProbeError> {
    let packs = pick(body, &["/user_entitlement_pack_list", "/userEntitlementPackList"])
        .and_then(Value::as_array)
        .ok_or_else(|| ProbeError::parse("Trae credits response has no entitlement pack list"))?;
    let unusable = || ProbeError::parse("Trae credits response contains an unusable active entitlement pack");
    let (mut limit, mut used, mut active) = (0.0, 0.0, 0usize);
    for pack in packs {
        let quota = pick(pack, &["/entitlement_base_info/quota", "/entitlementBaseInfo/quota"]);
        let pack_limit = number_or_null(pick(
            pack,
            &["/entitlement_base_info/quota/credits_limit", "/entitlementBaseInfo/quota/creditsLimit"],
        ));
        let pack_used = number_or_null(pick(pack, &["/usage/credits_amount", "/usage/creditsAmount"]));
        let Some(pack_limit) = pack_limit else {
            // A feature entitlement (quota without credits) contributes nothing.
            if quota.is_some() && pack_used.is_none() {
                continue;
            }
            return Err(unusable());
        };
        let consumed = pack_used.unwrap_or(0.0);
        if pack_limit == 0.0 && consumed == 0.0 {
            continue;
        }
        active += 1;
        if pack_limit <= 0.0 || consumed < 0.0 {
            return Err(unusable());
        }
        limit += pack_limit;
        used += consumed;
    }
    if active == 0 {
        return Err(ProbeError::parse("Trae credits response has no usable entitlement packs"));
    }
    let used_percent = (used / limit * 100.0).min(100.0);
    Ok((
        active,
        json!({
            "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS", "used": used, "limit": limit,
            "remaining": (limit - used).max(0.0), "usedPercent": used_percent, "remainingPercent": 100.0 - used_percent,
            "resetsAt": null, "showMeter": true
        }),
    ))
}

fn status_of(http: u16, code_1001: bool) -> LimitStatus {
    if code_1001 || http == 401 || http == 403 {
        LimitStatus::Unauthorized
    } else if http == 429 {
        LimitStatus::SourceRateLimited
    } else {
        LimitStatus::Unavailable
    }
}

fn fetch_trae_web_credits(ctx: &ProbeContext, cookie: &str) -> Result<Value, ProbeError> {
    let post = |url: &str, body: &str, auth: Option<&str>| -> Result<Value, ProbeError> {
        let mut request = Request::post(url)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Cookie", cookie)
            .header("Origin", "https://www.trae.cn")
            .header("Referer", "https://www.trae.cn/")
            .header("User-Agent", BROWSER_USER_AGENT)
            .body(body.as_bytes().to_vec())
            .error_on_redirect();
        if let Some(a) = auth {
            request = request.header("Authorization", a);
        }
        let response = ctx.http.send(request)?;
        let payload = if response.ok() { response.json()? } else { Value::Null };
        let code_1001 = payload.get("code").and_then(Value::as_f64) == Some(1001.0);
        if !response.ok() || code_1001 {
            return Err(ProbeError::new(status_of(response.status, code_1001), "Trae web credits request failed"));
        }
        Ok(payload)
    };
    // Exchange on every refresh; never persist or share JWTs between accounts.
    let token_payload = post(TRAE_TOKEN_URL, "{}", None)?;
    let token = clean_secret(token_payload.pointer("/Result/Token"));
    if token.is_empty() {
        return Err(ProbeError::parse("Trae token exchange returned no usable token"));
    }
    let payload = post(
        TRAE_ENTITLEMENT_URL,
        r#"{"require_usage":true,"full_data":true}"#,
        Some(&format!("Cloud-IDE-JWT {token}")),
    )?;
    let num = |p: &str| {
        payload.pointer(p).filter(|v| v.is_number()).and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0)
    };
    let (Some(limit), Some(used)) = (num("/usage_summary/total_amount"), num("/usage_summary/consumed_amount")) else {
        return Err(ProbeError::parse("Trae credits response has no usable usage summary"));
    };
    if payload.get("is_credits_billing") != Some(&Value::Bool(true)) {
        return Err(ProbeError::parse("Trae credits response has no usable usage summary"));
    }
    let pct = (limit > 0.0).then(|| (used / limit * 100.0).min(100.0));
    Ok(json!({
        "kind": "billing", "label": "Credits", "metric": "credits", "currency": "CREDITS", "used": used, "limit": limit,
        "remaining": (limit - used).max(0.0), "usedPercent": pct, "remainingPercent": pct.map(|p| 100.0 - p),
        "resetsAt": null, "showMeter": limit > 0.0
    }))
}

/// `fetchTraeLimits`.
pub fn fetch_trae_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let access_token = trae_access_token(&ctx.env, &options.settings);
    let cookie = trae_cookie(&ctx.env, &options.settings);
    if access_token.is_empty() && cookie.is_empty() {
        return Ok(status_row("trae", LimitStatus::NotConfigured, json!({ "source": "api", "region": "cn" })));
    }
    let web = !cookie.is_empty();
    let device = trae_device_id(&ctx.env, &options.settings);
    let result = if web {
        fetch_trae_web_credits(ctx, &cookie)
    } else {
        let mut request = Request::post(TRAE_ENT_USAGE_URL)
            .header("Accept", "application/json")
            .header("Content-Type", "application/json")
            .header("Authorization", format!("Cloud-IDE-JWT {access_token}"))
            .header("X-User-Region", "CN")
            .header("User-Agent", BROWSER_USER_AGENT)
            .body(b"{}".to_vec())
            .error_on_redirect();
        if !device.is_empty() {
            request = request.header("X-Device-Id", device.as_str());
        }
        ctx.http.send(request).and_then(|response| {
            if !response.ok() {
                return Err(ProbeError::new(
                    status_of(response.status, false),
                    format!("Trae credits request returned {}", response.status),
                ));
            }
            parse_trae_ent_usage(&response.json()?).map(|(_, w)| w)
        })
    };
    let mut base = json!({ "source": if web { "web" } else { "api" }, "sourceDetail": if web { "managed" } else { "ide" }, "region": "cn" });
    match result {
        Ok(window) => {
            let remaining = window["remaining"].clone();
            merge(
                &mut base,
                json!({
                    "accountKey": hash_key(&["trae", if web { &cookie } else { &access_token }]),
                    "windows": [window], "balance": { "amount": remaining, "currency": "CREDITS" }
                }),
            );
            Ok(status_row("trae", LimitStatus::Ok, base))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("trae", e.provider_status(), base)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    fn pack(limit: Value, used: Value) -> Value {
        json!({ "entitlement_base_info": { "quota": { "credits_limit": limit } }, "usage": { "credits_amount": used } })
    }
    fn settings(pairs: &[(&str, &str)]) -> Map<String, Value> {
        pairs.iter().map(|(k, v)| (k.to_string(), json!(v))).collect()
    }

    #[test]
    fn credentials() {
        let env: Env = [("TRAE_ACCESS_TOKEN".to_string(), "env-token".to_string())].into();
        assert_eq!(
            trae_access_token(
                &env,
                &settings(&[("traeAccessToken", " \"Authorization: Cloud-IDE-JWT settings-token\" ")])
            ),
            "settings-token"
        );
        let env2: Env = [("TRAE_ACCESS_TOKEN".to_string(), "Cloud-IDE-JWT env-token".to_string())].into();
        assert_eq!(trae_access_token(&env2, &Map::new()), "env-token");
        assert_eq!(trae_access_token(&Env::new(), &settings(&[("traeAccessToken", "token\r\ninjected")])), "");
        assert_eq!(trae_device_id(&env, &settings(&[("traeDeviceId", "device-1")])), "device-1");
        assert_eq!(trae_device_id(&Env::new(), &settings(&[("traeDeviceId", "device\ninjected")])), "");
        let env: Env = [("TRAE_COOKIE".to_string(), "sessionid=env".to_string())].into();
        assert_eq!(trae_cookie(&env, &settings(&[("traeCookie", "Cookie: sessionid=saved")])), "sessionid=saved");
        assert_eq!(trae_cookie(&Env::new(), &settings(&[("traeCookie", "sessionid=x\r\nHost: other.example")])), "");
    }

    #[test]
    fn ent_usage_packs() {
        let (count, w) = parse_trae_ent_usage(&json!({ "user_entitlement_pack_list": [pack(json!(1000), json!(250)), pack(json!("500"), json!("100")), pack(json!(0), json!(0))] })).unwrap();
        assert_eq!(
            (count, w["used"].as_f64(), w["limit"].as_f64(), w["remaining"].as_f64()),
            (2, Some(350.0), Some(1500.0), Some(1150.0))
        );
        for body in [
            json!({ "user_entitlement_pack_list": [pack(json!(100), json!(10)), {}] }),
            json!({ "user_entitlement_pack_list": [pack(json!(100), json!(-1))] }),
            json!({ "user_entitlement_pack_list": [pack(json!(0), json!(10))] }),
            json!({ "user_entitlement_pack_list": [] }),
            json!({}),
            json!({ "user_entitlement_pack_list": [{ "entitlement_base_info": { "quota": {} }, "usage": { "credits_amount": 3 } }] }),
        ] {
            assert!(parse_trae_ent_usage(&body).is_err(), "{body}");
        }
        let (_, w) = parse_trae_ent_usage(
            &json!({ "user_entitlement_pack_list": [pack(json!(100), json!(120)), pack(json!(100), json!(20))] }),
        )
        .unwrap();
        assert_eq!((w["used"].as_f64(), w["remaining"].as_f64()), (Some(140.0), Some(60.0)));
        let (count, _) = parse_trae_ent_usage(&json!({ "user_entitlement_pack_list": [{ "entitlement_base_info": { "quota": { "enable_solo": true } }, "usage": {} }, { "entitlement_base_info": { "quota": { "credits_limit": 10 } }, "usage": {} }] })).unwrap();
        assert_eq!(count, 1);
    }

    fn run(pairs: &[(&str, &str)], f: &Arc<FixtureTransport>) -> Value {
        let o = ProbeOptions { settings: settings(pairs), ..Default::default() };
        fetch_trae_limits(&o, &ProbeContext::for_test(Env::new(), f.clone())).unwrap()
    }
    fn ok(body: Value) -> Result<Response, ProbeError> {
        Ok(Response::new(200, Vec::new(), serde_json::to_vec(&body).unwrap()))
    }
    fn fail(status: u16) -> Result<Response, ProbeError> {
        Ok(Response::new(status, Vec::new(), b"null".to_vec()))
    }

    #[test]
    fn ide_lane() {
        let f = FixtureTransport::new();
        assert_eq!(run(&[], &f)["status"], "notConfigured");
        f.respond_json(
            TRAE_ENT_USAGE_URL,
            200,
            &json!({ "user_entitlement_pack_list": [pack(json!(1000), json!(250))] }),
        );
        let raw = run(&[("traeAccessToken", "tok"), ("traeDeviceId", "dev")], &f);
        let row = normalize_limit_provider(&raw).unwrap();
        assert_eq!((row.status, row.source.as_str(), row.source_detail.as_str()), (LimitStatus::Ok, "api", "ide"));
        assert_eq!(raw["balance"]["amount"], 750.0);
        let req = &f.requests.lock().unwrap()[0];
        assert!(req.headers.contains(&("Authorization".into(), "Cloud-IDE-JWT tok".into())));
        assert!(req.headers.contains(&("X-Device-Id".into(), "dev".into())));
        for (status, expected) in
            [(401, "unauthorized"), (403, "unauthorized"), (429, "sourceRateLimited"), (500, "unavailable")]
        {
            let f = FixtureTransport::new();
            f.respond(TRAE_ENT_USAGE_URL, fail(status));
            assert_eq!(run(&[("traeAccessToken", "tok")], &f)["status"], expected);
        }
    }

    #[test]
    fn web_lane() {
        let f = FixtureTransport::new();
        f.respond(TRAE_TOKEN_URL, ok(json!({ "Result": { "Token": "web-jwt" } })));
        f.respond(TRAE_ENTITLEMENT_URL, ok(json!({ "is_credits_billing": true, "usage_summary": { "total_amount": 15800, "consumed_amount": 2455.51 },
            "user_entitlement_pack_list": [pack(json!(99999), json!(0))] })));
        let raw = run(
            &[("traeCookie", "sessionid=web-account"), ("traeAccessToken", "legacy"), ("traeDeviceId", "telemetry")],
            &f,
        );
        assert_eq!(raw["status"], "ok");
        assert_eq!(raw["windows"][0]["limit"], 15800.0);
        assert!((raw["balance"]["amount"].as_f64().unwrap() - 13344.49).abs() < 1e-9);
        assert!(!raw.to_string().contains("web-account") && !raw.to_string().contains("web-jwt"));
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert!(!reqs[0].headers.iter().any(|(k, _)| k == "Authorization"));
        assert!(reqs[1].headers.contains(&("Authorization".into(), "Cloud-IDE-JWT web-jwt".into())));
        assert!(reqs.iter().all(|r| !r.headers.iter().any(|(k, _)| k == "X-Device-Id")));
        drop(reqs);
        for (token, usage, expected) in [
            (fail(401), None, "unauthorized"),
            (ok(json!({ "code": 1001 })), None, "unauthorized"),
            (fail(429), None, "sourceRateLimited"),
            (ok(json!({ "Result": {} })), None, "unavailable"),
            (ok(json!({ "Result": { "Token": "bad\r\ntoken" } })), None, "unavailable"),
            (ok(json!({ "Result": { "Token": "jwt" } })), Some(ok(json!({ "code": 1001 }))), "unauthorized"),
            (ok(json!({ "Result": { "Token": "jwt" } })), Some(fail(403)), "unauthorized"),
            (
                ok(json!({ "Result": { "Token": "jwt" } })),
                Some(ok(
                    json!({ "is_credits_billing": true, "usage_summary": { "total_amount": 100, "consumed_amount": "20" } }),
                )),
                "unavailable",
            ),
        ] {
            let f = FixtureTransport::new();
            f.respond(TRAE_TOKEN_URL, token);
            if let Some(u) = usage {
                f.respond(TRAE_ENTITLEMENT_URL, u);
            }
            let raw = run(&[("traeCookie", "sessionid=x"), ("traeAccessToken", "legacy")], &f);
            assert_eq!(raw["status"], expected);
            assert!(f.requests.lock().unwrap().iter().all(|r| r.url != TRAE_ENT_USAGE_URL));
        }
        for (total, used) in [(0.0, 0.0), (0.0, 5.0), (100.0, 125.0)] {
            let f = FixtureTransport::new();
            f.respond(TRAE_TOKEN_URL, ok(json!({ "Result": { "Token": "jwt" } })));
            f.respond(TRAE_ENTITLEMENT_URL, ok(json!({ "is_credits_billing": true, "usage_summary": { "total_amount": total, "consumed_amount": used } })));
            let raw = run(&[("traeCookie", "sessionid=x")], &f);
            assert_eq!(
                (raw["balance"]["amount"].as_f64(), raw["windows"][0]["showMeter"].as_bool()),
                (Some(0.0), Some(total > 0.0))
            );
        }
        assert!(declaration().validate().is_ok());
    }
}
