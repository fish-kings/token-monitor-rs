//! Gemini app limits (upstream `src/shared/providers/gemini/{account,limits}.js`).
//!
//! A pasted gemini.google.com Cookie header (`geminiCookie`, or
//! `TOKEN_MONITOR_GEMINI_COOKIE`) runs the persisted `UsagePageQuery` the
//! usage page sends, for a chosen `/u/N` account (`geminiAccountIndex`) or the
//! default account then `/u/1..3`.
//!
//! Requests go out with `redirect: 'manual'`: a sign-in redirect reads as
//! `unauthorized`, a `google.com/sorry` verification redirect as
//! `unavailable`.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, parse_iso_ms};

use super::group_a_util::{
    encode_uri_component, first_raw, has_control, is_cookie_pair, merge, raw_setting, status_row, strip_cookie_prefix,
};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const ORIGIN: &str = "https://gemini.google.com";
const QUERY_SIGNATURE: &str = "2/5lDNmBrHIZkSoin7wYb4bP/STTnKMgWgTsrorauoKeg=";
const QUERY_VARIABLES: &str = r#"{"g1Request":{"entrypoints":["GEMINI_USAGE_SETTINGS_UPGRADE_BANNER"]},"workspaceRequest":{"recommendationsForSurfaceRequests":[]},"includeUsageLimits":true}"#;
const AUTOMATIC_ACCOUNT_PREFIXES: [&str; 4] = ["", "/u/1", "/u/2", "/u/3"];
const REQUEST_TIMEOUT_MS: u64 = 8_000;

/// The Gemini provider.
#[derive(Default)]
pub struct GeminiLimits;

impl GeminiLimits {
    pub fn new() -> Self {
        GeminiLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "gemini",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["gemini"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("geminiCookie").env_fallback(&["TOKEN_MONITOR_GEMINI_COOKIE"]),
            AccountField::setting("geminiAccountIndex").env_fallback(&["TOKEN_MONITOR_GEMINI_ACCOUNT_INDEX"]),
        ];
        decl.form_fields = vec![
            FormField { key: "geminiCookie", required: true, secret: true },
            FormField { key: "geminiAccountIndex", required: false, secret: false },
        ];
        decl.status_credential = Some("geminiCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for GeminiLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_gemini_limits(options, ctx).map(|row| vec![row])
    }
}

fn query_path() -> String {
    format!(
        "/_/BardChatUi/graphql/schemas/GEMINI_WEB_GRAPHQL/executeQuery?query_signature={}&variables={}",
        encode_uri_component(QUERY_SIGNATURE),
        encode_uri_component(QUERY_VARIABLES)
    )
}

fn session_cookie(pair: &str) -> bool {
    ["SID=", "__Secure-1PSID=", "__Secure-3PSID="].iter().any(|p| pair.strip_prefix(p).is_some_and(|v| !v.is_empty()))
}

/// `normalizeGeminiCookieHeader`.
pub fn normalize_gemini_cookie_header(value: &str) -> String {
    if has_control(value) {
        return String::new();
    }
    let pairs: Vec<&str> =
        strip_cookie_prefix(value.trim()).split(';').map(str::trim).filter(|p| !p.is_empty()).collect();
    if pairs.is_empty() || pairs.iter().any(|p| !is_cookie_pair(p)) || !pairs.iter().any(|p| session_cookie(p)) {
        return String::new();
    }
    pairs.join("; ")
}

/// `accountIndex`: a single `/u/N` digit, else `""`.
pub fn account_index(value: &str) -> String {
    let raw = value.trim();
    let lower = raw.to_ascii_lowercase();
    let raw = if lower.starts_with("/u/") {
        &raw[3..]
    } else if lower.starts_with("u/") {
        &raw[2..]
    } else {
        raw
    };
    if raw.len() == 1 && raw.as_bytes()[0].is_ascii_digit() { raw.to_string() } else { String::new() }
}

/// `geminiCookie(env, options)`.
pub fn gemini_cookie(env: &Env, setting: &str) -> String {
    normalize_gemini_cookie_header(&first_raw(setting, env, &["TOKEN_MONITOR_GEMINI_COOKIE"]))
}

/// `geminiAccountIndex(env, options)`.
pub fn gemini_account_index(env: &Env, setting: &str) -> String {
    account_index(&first_raw(setting, env, &["TOKEN_MONITOR_GEMINI_ACCOUNT_INDEX"]))
}

fn response_changed() -> ProbeError {
    ProbeError::unavailable("Gemini app usage response changed")
}

fn obj(value: Option<&Value>) -> &Value {
    match value {
        Some(v @ Value::Object(_)) => v,
        _ => &Value::Null,
    }
}

fn denied_code(error: &Value) -> bool {
    matches!(obj(obj(error.get("extensions")).get("status")).get("code").and_then(Value::as_f64), Some(c) if c == 7.0 || c == 16.0)
}

fn errors(entry: &Value) -> Vec<&Value> {
    entry.get("errors").and_then(Value::as_array).map(|e| e.iter().map(|v| obj(Some(v))).collect()).unwrap_or_default()
}

fn path_is(error: &Value, path: &[&str]) -> bool {
    error
        .get("path")
        .and_then(Value::as_array)
        .is_some_and(|p| p.len() == path.len() && p.iter().zip(path).all(|(a, b)| a.as_str() == Some(b)))
}

fn denied_at(entry: &Value, path: &[&str]) -> bool {
    let matching: Vec<&Value> = errors(entry).into_iter().filter(|e| path_is(e, path)).collect();
    !matching.is_empty() && matching.iter().all(|e| denied_code(e))
}

const NESTED_PATH: [&str; 4] = ["viewer", "if_can_see_usage_limits", "rpcs", "getUsageInfo"];
const LEGACY_PATH: [&str; 3] = ["viewer", "rpcs", "getUsageInfo"];

/// `locateUsage`: `(path, value)` of `getUsageInfo` when present.
fn locate_usage(viewer: &Value) -> Option<(&'static [&'static str], &Value)> {
    let fields = obj(Some(viewer));
    if let Some(limits) = fields.get("if_can_see_usage_limits").filter(|v| v.is_object())
        && let Some(value) = obj(limits.get("rpcs")).get("getUsageInfo")
    {
        return Some((&NESTED_PATH, value));
    }
    obj(fields.get("rpcs")).get("getUsageInfo").map(|v| (&LEGACY_PATH[..], v))
}

fn denied_container(entry: &Value) -> bool {
    let viewer = obj(obj(entry.get("data")).get("viewer"));
    if viewer.get("if_can_see_usage_limits") != Some(&Value::Null) {
        return false;
    }
    let errs: Vec<&Value> = errors(entry)
        .into_iter()
        .filter(|e| {
            e.get("path").and_then(Value::as_array).is_some_and(|p| {
                p.first().and_then(Value::as_str) == Some("viewer")
                    && p.get(1).and_then(Value::as_str) == Some("if_can_see_usage_limits")
            })
        })
        .collect();
    let usage_path = |e: &Value| {
        let p = e.get("path").and_then(Value::as_array).cloned().unwrap_or_default();
        p.len() == 2 || (p.len() == 4 && p[2].as_str() == Some("rpcs") && p[3].as_str() == Some("getUsageInfo"))
    };
    !errs.is_empty() && errs.iter().all(|e| usage_path(e) && denied_code(e))
}

fn reset_time(value: Option<&Value>) -> Value {
    let Some(s) = value.and_then(Value::as_str) else { return Value::Null };
    let b = s.as_bytes();
    let shape = b.len() >= 11
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T';
    if !shape {
        return Value::Null;
    }
    parse_iso_ms(s).map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
}

/// One `UsagePageQuery` reply.
#[derive(Debug, Clone, PartialEq)]
pub enum GeminiUsage {
    SignedOut,
    Denied,
    Ok { windows: Vec<Value>, plan_label: String },
}

/// `parseGeminiUsageResponse`.
pub fn parse_gemini_usage_response(text: &str) -> Result<GeminiUsage, ProbeError> {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix(")]}'").map(str::trim_start).unwrap_or(trimmed);
    let entries: Value = serde_json::from_str(body).map_err(|_| response_changed())?;
    let entries = entries.as_array().ok_or_else(response_changed)?;
    let viewer_entries: Vec<&Value> = entries
        .iter()
        .map(|e| obj(Some(e)))
        .filter(|e| obj(e.get("data")).as_object().is_some_and(|d| d.contains_key("viewer")))
        .collect();
    if viewer_entries.is_empty() {
        return Err(response_changed());
    }
    let viewer_of = |e: &Value| e.get("data").and_then(|d| d.get("viewer")).cloned().unwrap_or(Value::Null);
    let entry = viewer_entries
        .iter()
        .find(|e| locate_usage(&viewer_of(e)).is_some())
        .or_else(|| viewer_entries.iter().find(|e| denied_container(e)))
        .unwrap_or(&viewer_entries[0]);
    let viewer = viewer_of(entry);
    if viewer.is_null() {
        return Ok(GeminiUsage::SignedOut);
    }
    let Some((path, value)) = locate_usage(&viewer) else {
        if denied_container(entry) {
            return Ok(GeminiUsage::Denied);
        }
        return Err(response_changed());
    };
    if value.is_null() {
        if denied_at(entry, path) {
            return Ok(GeminiUsage::Denied);
        }
        return Err(response_changed());
    }
    let usage = obj(Some(value));
    let pools = usage.get("pools").and_then(Value::as_array).ok_or_else(response_changed)?;
    let window = |ty: &str, kind: &str, label: &str, minutes: u32| -> Option<Value> {
        let pool = obj(pools.iter().find(|p| p.get("poolType").and_then(Value::as_str) == Some(ty)));
        let fraction =
            pool.get("percentageUsed").filter(|v| v.is_number())?.as_f64().filter(|f| f.is_finite() && *f >= 0.0)?;
        // percentageUsed is a fraction of the window, not a percentage.
        Some(json!({
            "kind": kind, "label": label, "windowMinutes": minutes, "usedPercent": (fraction * 100.0).min(100.0),
            "resetsAt": reset_time(obj(pool.get("gxu")).get("windowRefreshesAt"))
        }))
    };
    let windows: Vec<Value> =
        [window("GXU_FIVE_HOURLY", "session", "5-hour", 300), window("GXU_WEEKLY", "weekly", "Weekly", 10080)]
            .into_iter()
            .flatten()
            .collect();
    if windows.is_empty() {
        return Err(ProbeError::unavailable("Gemini app reported no usage windows"));
    }
    let plan_label = if usage.get("subscriptionTier").and_then(Value::as_str) == Some("TIER1") { "Pro" } else { "" };
    Ok(GeminiUsage::Ok { windows, plan_label: plan_label.to_string() })
}

fn request_slot(ctx: &ProbeContext, prefix: &str, cookie: &str) -> Result<String, ProbeError> {
    let request = Request::get(format!("{ORIGIN}{prefix}{}", query_path()))
        .header("Accept", "*/*")
        .header("Accept-Language", "en-US,en;q=0.9")
        .header("User-Agent", BROWSER_USER_AGENT)
        .header("Cookie", cookie)
        .header("Referer", format!("{ORIGIN}/usage"))
        .timeout_ms(REQUEST_TIMEOUT_MS)
        .manual_redirect();
    let response = ctx.http.send(request)?;
    let location = response.header("location").unwrap_or("").to_ascii_lowercase();
    let sorry = ["https://google.com/sorry", "https://www.google.com/sorry"]
        .iter()
        .any(|p| location.strip_prefix(p).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#'])));
    if sorry {
        // Google wants browser verification; the cookie is not proven bad.
        return Err(ProbeError::unavailable("Google requires browser verification"));
    }
    if (300..400).contains(&response.status) {
        return Err(ProbeError::unauthorized("Gemini session redirected to sign-in").with_http_status(response.status));
    }
    if response.status != 200 {
        return Err(ProbeError::new(
            status_for_http(response.status),
            format!("Gemini app returned HTTP {}", response.status),
        )
        .with_http_status(response.status));
    }
    let body = response.text();
    // A signed-out session is served the HTML sign-in shell.
    if body.trim_start().starts_with('<') {
        return Err(ProbeError::unauthorized("Gemini session signed out"));
    }
    Ok(body)
}

/// `fetchGeminiLimits`.
pub fn fetch_gemini_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web" });
    let cookie = gemini_cookie(&ctx.env, &raw_setting(&options.settings, "geminiCookie"));
    if cookie.is_empty() {
        return Ok(status_row("gemini", LimitStatus::NotConfigured, base));
    }
    let index = gemini_account_index(&ctx.env, &raw_setting(&options.settings, "geminiAccountIndex"));
    // The reply carries no account id: key the row by the stored credential
    // (plus the chosen /u/N). The key is device-local.
    let account_key =
        if index.is_empty() { hash_key(&["gemini", &cookie]) } else { hash_key(&["gemini", &cookie, &index]) };
    let mut keyed = base;
    merge(&mut keyed, json!({ "accountKey": account_key }));
    let prefixes: Vec<String> = if index.is_empty() {
        AUTOMATIC_ACCOUNT_PREFIXES.iter().map(|p| p.to_string()).collect()
    } else {
        vec![format!("/u/{index}")]
    };
    let result = (|| -> Result<(Vec<Value>, String), ProbeError> {
        for prefix in &prefixes {
            let text = request_slot(ctx, prefix, &cookie)?;
            match parse_gemini_usage_response(&text)? {
                GeminiUsage::SignedOut => break,
                GeminiUsage::Ok { windows, plan_label } => return Ok((windows, plan_label)),
                GeminiUsage::Denied => {}
            }
        }
        Err(ProbeError::unauthorized("No Gemini account in this session reported usage"))
    })();
    match result {
        Ok((windows, plan)) => {
            merge(&mut keyed, json!({ "windows": windows, "planLabel": plan }));
            Ok(status_row("gemini", LimitStatus::Ok, keyed))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => Ok(status_row("gemini", e.provider_status(), keyed)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    fn pools(five: f64, weekly: f64) -> Value {
        json!([
            { "poolType": "GXU_FIVE_HOURLY", "percentageUsed": five, "gxu": { "windowRefreshesAt": "2026-10-15T05:43:53.558200Z" } },
            { "poolType": "GXU_WEEKLY", "percentageUsed": weekly, "gxu": { "windowRefreshesAt": "2026-10-21T04:43:53.558273Z" } }
        ])
    }
    fn legacy() -> String {
        format!(
            ")]}}'\n{}",
            json!([{ "data": { "viewer": { "rpcs": { "getUsageInfo": { "subscriptionTier": "TIER1", "pools": pools(0.24, 0.01786011) } } } }, "errors": [{ "message": "Unrelated upsell unavailable" }] }])
        )
    }
    fn nested() -> String {
        json!([{ "data": { "viewer": {
            "status": { "featureGates": { "canSeeUsageLimits": true } },
            "if_can_see_usage_limits": { "rpcs": { "getUsageInfo": { "subscriptionTier": "TIER1", "pools": [
                { "poolType": "GXU_WEEKLY", "percentageUsed": 0.0342, "gxu": { "windowRefreshesAt": "2026-12-12T10:00:00.000000Z" } },
                { "poolType": "GXU_FIVE_HOURLY", "percentageUsed": 0.12, "gxu": { "windowRefreshesAt": "2026-12-09T10:00:00.000000Z" } }
            ] } } },
            "if_extra_usage_enabled": { "rpcs": { "getUsageInfo": { "pools": [{ "poolType": "GXU_WEEKLY", "remainingCredits": "9001" }] } } }
        } }, "path": [] }])
        .to_string()
    }
    fn denied(path: &[&str], code: i64) -> Value {
        json!({ "path": path, "extensions": { "status": { "code": code } } })
    }
    fn permission() -> String {
        json!([{ "data": { "viewer": { "rpcs": { "getUsageInfo": null } } }, "errors": [denied(&LEGACY_PATH, 7), denied(&["viewer", "if_workspace_upsell_enabled", "rpcs", "fetchRecommendations"], 16)] }]).to_string()
    }
    fn nested_permission() -> String {
        json!([{ "data": { "viewer": { "if_can_see_usage_limits": { "rpcs": { "getUsageInfo": null } } } }, "errors": [denied(&NESTED_PATH, 7)] }]).to_string()
    }
    fn denied_container_body(code: i64) -> String {
        json!([{ "data": { "viewer": { "status": {} } }, "path": [] }, { "data": { "viewer": { "if_can_see_usage_limits": null } }, "errors": [denied(&NESTED_PATH, code)] }]).to_string()
    }
    const OPTIONS: &str = "SID=sid; __Secure-1PSID=psid; NID=other";
    fn url(prefix: &str) -> String {
        format!("{ORIGIN}{prefix}{}", query_path())
    }
    fn text(body: &str) -> Result<Response, ProbeError> {
        Ok(Response::new(200, Vec::new(), body.as_bytes().to_vec()))
    }
    fn options(cookie: &str, index: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("geminiCookie".into(), json!(cookie));
        o.settings.insert("geminiAccountIndex".into(), json!(index));
        o
    }
    fn run(o: &ProbeOptions, f: &Arc<FixtureTransport>) -> Value {
        fetch_gemini_limits(o, &ProbeContext::for_test(Env::new(), f.clone())).unwrap()
    }

    #[test]
    fn cookie_and_index() {
        let env = Env::new();
        assert_eq!(gemini_cookie(&env, "Cookie: SID=a=b; NID=c"), "SID=a=b; NID=c");
        assert_eq!(gemini_cookie(&env, "__Secure-1PSID=x; "), "__Secure-1PSID=x");
        let e: Env = [("TOKEN_MONITOR_GEMINI_COOKIE".to_string(), "__Secure-3PSID=env".to_string())].into();
        assert_eq!(gemini_cookie(&e, ""), "__Secure-3PSID=env");
        for v in ["key", "NID=c", "SID=", "SID=a\r\nInjected: yes", "SID=a; malformed", "SSID=a"] {
            assert_eq!(gemini_cookie(&env, v), "", "{v}");
        }
        assert_eq!(gemini_account_index(&env, " 6 "), "6");
        assert_eq!(gemini_account_index(&env, "/u/2"), "2");
        for v in ["", "10", "-1", "a", "1.5"] {
            assert_eq!(gemini_account_index(&env, v), "");
        }
    }

    #[test]
    fn parses_usage_shapes() {
        let GeminiUsage::Ok { windows, plan_label } = parse_gemini_usage_response(&legacy()).unwrap() else { panic!() };
        assert_eq!(plan_label, "Pro");
        assert_eq!(windows[0]["resetsAt"], "2026-10-15T05:43:53.558Z");
        assert_eq!(windows[0]["usedPercent"], 24.0);
        assert!((windows[1]["usedPercent"].as_f64().unwrap() - 1.786011).abs() < 1e-6);
        let GeminiUsage::Ok { windows, .. } = parse_gemini_usage_response(&nested()).unwrap() else { panic!() };
        assert_eq!(windows.iter().map(|w| w["usedPercent"].as_f64().unwrap()).collect::<Vec<_>>(), vec![12.0, 3.42]);
        let body = |list: Value| {
            json!([{ "data": { "viewer": { "rpcs": { "getUsageInfo": { "pools": list } } } } }]).to_string()
        };
        let GeminiUsage::Ok { windows, .. } = parse_gemini_usage_response(&body(json!([
            { "poolType": "GXU_FIVE_HOURLY", "percentageUsed": 0 },
            { "poolType": "GXU_WEEKLY", "percentageUsed": 1.4, "gxu": { "windowRefreshesAt": "soon" } }
        ])))
        .unwrap() else {
            panic!()
        };
        assert_eq!((windows[0]["usedPercent"].as_f64(), windows[1]["usedPercent"].as_f64()), (Some(0.0), Some(100.0)));
        assert!(windows[1]["resetsAt"].is_null());
        for list in [
            json!([]),
            json!([{ "poolType": "GXU_WEEKLY", "percentageUsed": -1 }]),
            json!([{ "poolType": "GXU_WEEKLY", "percentageUsed": "0.1" }]),
        ] {
            assert!(parse_gemini_usage_response(&body(list)).is_err());
        }
    }

    #[test]
    fn permission_answers() {
        assert_eq!(parse_gemini_usage_response(&permission()).unwrap(), GeminiUsage::Denied);
        assert_eq!(parse_gemini_usage_response(&nested_permission()).unwrap(), GeminiUsage::Denied);
        assert_eq!(parse_gemini_usage_response(&denied_container_body(7)).unwrap(), GeminiUsage::Denied);
        assert_eq!(
            parse_gemini_usage_response(&json!([{ "data": { "viewer": null } }]).to_string()).unwrap(),
            GeminiUsage::SignedOut
        );
        let drift = [
            denied_container_body(13),
            json!([{ "data": { "viewer": { "if_can_see_usage_limits": null } }, "errors": [denied(&["viewer", "if_can_see_usage_limits", "rpcs", "otherRpc"], 7)] }]).to_string(),
            json!([{ "data": { "viewer": { "if_can_see_usage_limits": { "rpcs": { "getUsageInfo": null } } } }, "errors": [denied(&LEGACY_PATH, 7)] }]).to_string(),
            json!([{ "data": { "viewer": { "rpcs": { "getUsageInfo": null } } } }]).to_string(),
            json!([{ "data": { "viewer": { "if_can_see_usage_limits": {} } } }]).to_string(),
            json!([{ "data": null }]).to_string(),
            "not json".to_string(),
            "{}".to_string(),
        ];
        for body in drift {
            assert_eq!(parse_gemini_usage_response(&body).unwrap_err().status, "unavailable", "{body}");
        }
    }

    #[test]
    fn collection_and_slots() {
        let f = FixtureTransport::new();
        f.respond(&url(""), text(&legacy()));
        let raw = run(&options(OPTIONS, ""), &f);
        assert!(!raw.to_string().contains("psid"));
        let row = normalize_limit_provider(&raw).unwrap();
        assert_eq!((row.status, row.plan_label.as_str()), (LimitStatus::Ok, "Pro"));
        assert_eq!(row.account_key, hash_key(&["gemini", OPTIONS]));
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.len(), 1);
        assert!(reqs[0].url.contains("query_signature=2%2F5lDNmBrHIZkSoin7wYb4bP%2FSTTnKMgWgTsrorauoKeg%3D"));
        assert!(reqs[0].headers.contains(&("Referer".into(), "https://gemini.google.com/usage".into())));
        drop(reqs);

        let f = FixtureTransport::new();
        f.respond(&url(""), text(&permission()));
        f.respond(&url("/u/1"), text(&nested_permission()));
        f.respond(&url("/u/2"), text(&nested()));
        assert_eq!(run(&options(OPTIONS, ""), &f)["status"], "ok");
        assert_eq!(f.requests.lock().unwrap().len(), 3);

        let f = FixtureTransport::new();
        f.respond(&url("/u/6"), text(&permission()));
        let raw = run(&options(OPTIONS, "6"), &f);
        assert_eq!(raw["status"], "unauthorized");
        assert_eq!(raw["accountKey"], hash_key(&["gemini", OPTIONS, "6"]));
        assert_eq!(f.requests.lock().unwrap().len(), 1);
    }

    #[test]
    fn failure_classification() {
        let fail = |s: u16, h: Vec<(String, String)>| Ok(Response::new(s, h, Vec::new()));
        for (reply, expected) in [
            (text(&json!([{ "data": { "viewer": null } }]).to_string()), "unauthorized"),
            (fail(302, vec![("location".into(), "https://accounts.google.com/ServiceLogin".into())]), "unauthorized"),
            (text("<!doctype html><title>Sign in</title>"), "unauthorized"),
            (fail(401, vec![]), "unauthorized"),
            (fail(403, vec![]), "unauthorized"),
            (
                fail(302, vec![("location".into(), "https://www.google.com/sorry/index?continue=x".into())]),
                "unavailable",
            ),
            (fail(429, vec![]), "sourceRateLimited"),
            (fail(503, vec![]), "unavailable"),
            (text("[{\"data\":null}]"), "unavailable"),
        ] {
            let f = FixtureTransport::new();
            f.respond(&url(""), reply);
            assert_eq!(run(&options(OPTIONS, ""), &f)["status"], expected);
            assert_eq!(f.requests.lock().unwrap().len(), 1);
            assert_eq!(f.requests.lock().unwrap()[0].redirect, crate::http::Redirect::Manual);
        }
        let f = FixtureTransport::new();
        for p in AUTOMATIC_ACCOUNT_PREFIXES {
            f.respond(&url(p), text(&permission()));
        }
        assert_eq!(run(&options(OPTIONS, ""), &f)["status"], "unauthorized");
        assert_eq!(f.requests.lock().unwrap().len(), 4);
        let f = FixtureTransport::new();
        assert_eq!(run(&ProbeOptions::default(), &f)["status"], "notConfigured");
        assert!(f.requests.lock().unwrap().is_empty());
        assert!(declaration().validate().is_ok());
    }
}
