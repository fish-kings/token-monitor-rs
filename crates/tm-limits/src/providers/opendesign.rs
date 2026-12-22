//! OpenDesign limits (upstream `src/shared/providers/opendesign/{account,limits}.js`).
//!
//! A pasted browser Cookie header (`opendesignCookie`, or
//! `TOKEN_MONITOR_OPENDESIGN_COOKIE` / `OPENDESIGN_COOKIE`) reads the current
//! workspace and its coding-plan usage windows. Saved accounts are account
//! slots dispatched by the generic slot fetcher.

use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::hash_key;

use super::group_a_util::{
    first_raw, has_control, is_cookie_pair, merge, raw_setting, status_row, strip_cookie_prefix,
};
use super::helpers::plan_label_from_parts;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const OPENDESIGN_API: &str = "https://amr-api.open-design.ai/api/v1/workspaces/";
const ENV_NAMES: &[&str] = &["TOKEN_MONITOR_OPENDESIGN_COOKIE", "OPENDESIGN_COOKIE"];
const FETCH_TIMEOUT_MS: u64 = 12_000;

/// The OpenDesign provider.
#[derive(Default)]
pub struct OpendesignLimits;

impl OpendesignLimits {
    pub fn new() -> Self {
        OpendesignLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "opendesign",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["opendesign"],
            }],
        );
        decl.fields = vec![AccountField::credential("opendesignCookie").env_fallback(ENV_NAMES)];
        decl.form_fields = vec![FormField { key: "opendesignCookie", required: true, secret: true }];
        decl.status_credential = Some("opendesignCookie");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for OpendesignLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_opendesign_limits(options, ctx).map(|row| vec![row])
    }

    /// `isOpendesignServerAccountKey`: a discovered workspace key is distinct
    /// from the credential fallback.
    fn proves_server_account(&self, key: &str, values: &Values, _aliases: &[String]) -> bool {
        let cookie = values.get("opendesignCookie").map(String::as_str).unwrap_or("");
        !key.is_empty() && key != hash_key(&["opendesign", &normalize_opendesign_cookie_header(cookie)])
    }
}

/// `normalizeOpendesignCookieHeader`: a complete Cookie header, or `""`.
pub fn normalize_opendesign_cookie_header(value: &str) -> String {
    if has_control(value) {
        return String::new();
    }
    let raw = strip_cookie_prefix(value.trim());
    if raw.is_empty() {
        return String::new();
    }
    if raw.split(';').all(|pair| is_cookie_pair(pair.trim())) { raw.to_string() } else { String::new() }
}

fn invalid_response() -> ProbeError {
    ProbeError::unavailable("OpenDesign subscription usage is unavailable")
}

/// `credits`: a non-negative safe number (or a decimal string).
fn credits(value: Option<&Value>) -> Result<f64, ProbeError> {
    let number = match value {
        Some(Value::String(s)) => {
            let digits = s.split_once('.').map_or(s.as_str(), |(a, _)| a);
            let frac_ok = s.split_once('.').is_none_or(|(_, b)| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()));
            if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) && frac_ok {
                s.parse::<f64>().ok()
            } else {
                None
            }
        }
        Some(Value::Number(n)) => n.as_f64(),
        _ => None,
    };
    match number {
        Some(v) if (0.0..=9_007_199_254_740_991.0).contains(&v) => Ok(v),
        _ => Err(invalid_response()),
    }
}

fn valid_reset(value: Option<&Value>) -> Option<String> {
    let s = value?.as_str()?;
    let b = s.as_bytes();
    let shape = b.len() >= 11
        && b[..4].iter().all(u8::is_ascii_digit)
        && b[4] == b'-'
        && b[5..7].iter().all(u8::is_ascii_digit)
        && b[7] == b'-'
        && b[8..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'T';
    // Upstream keeps the original string; normalization canonicalizes it.
    (shape && tm_core::limits::util::parse_iso_ms(s).is_some()).then(|| s.to_string())
}

/// `parseOpendesignUsage`.
pub fn parse_opendesign_usage(usage: &Value, workspace_id: &str) -> Result<Vec<Value>, ProbeError> {
    let windows_raw = match usage.get("windows") {
        Some(Value::Array(w)) => w,
        _ => return Err(invalid_response()),
    };
    if usage.get("workspaceId").and_then(Value::as_str) != Some(workspace_id)
        || usage.get("eligible") != Some(&Value::Bool(true))
    {
        return Err(invalid_response());
    }
    let mut windows = Vec::new();
    for (seconds, kind, label) in [(18_000.0, "session", "Session"), (604_800.0, "weekly", "Weekly")] {
        let matches: Vec<&Value> =
            windows_raw.iter().filter(|w| w.get("durationSeconds").and_then(Value::as_f64) == Some(seconds)).collect();
        if matches.is_empty() {
            continue;
        }
        if matches.len() != 1 {
            return Err(invalid_response());
        }
        let raw = matches[0];
        let used = credits(raw.get("usedCredits"))?;
        let limit = credits(raw.get("limitCredits"))?;
        let used_percent = used / limit * 100.0;
        if limit <= 0.0 || !used_percent.is_finite() {
            return Err(invalid_response());
        }
        windows.push(json!({
            "kind": kind, "label": label, "used": used, "limit": limit,
            "remaining": (limit - used).max(0.0), "usedPercent": used_percent,
            "windowMinutes": seconds / 60.0, "resetsAt": valid_reset(raw.get("resetsAt")), "showMeter": true
        }));
    }
    if windows.is_empty() {
        return Err(invalid_response());
    }
    Ok(windows)
}

fn valid_workspace_id(id: &str) -> bool {
    (1..=128).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
}

/// `fetchOpendesignLimits`.
pub fn fetch_opendesign_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web" });
    let raw = first_raw(&raw_setting(&options.settings, "opendesignCookie"), &ctx.env, ENV_NAMES);
    if raw.is_empty() {
        return Ok(status_row("opendesign", LimitStatus::NotConfigured, base));
    }
    let cookie = normalize_opendesign_cookie_header(&raw);
    if cookie.is_empty() {
        return Ok(status_row("opendesign", LimitStatus::Unavailable, base));
    }
    let mut identity = json!({});
    let get = |path: &str, workspace: Option<&str>| -> Result<Value, ProbeError> {
        let mut request = Request::get(format!("{OPENDESIGN_API}{path}"))
            .header("Accept", "application/json")
            .header("Cookie", cookie.as_str())
            .timeout_ms(FETCH_TIMEOUT_MS)
            .error_on_redirect();
        if let Some(id) = workspace {
            request = request.header("X-Vela-Workspace-Id", id);
        }
        let response = ctx.http.send(request)?;
        if response.status != 200 {
            // A denied billing permission does not prove that a session expired.
            let status = match response.status {
                401 => LimitStatus::Unauthorized,
                429 => LimitStatus::SourceRateLimited,
                _ => LimitStatus::Unavailable,
            };
            return Err(ProbeError::new(status, "OpenDesign request failed").with_http_status(response.status));
        }
        response.json()
    };
    let result = (|| -> Result<Vec<Value>, ProbeError> {
        let workspace = get("current", None)?;
        let id = workspace.get("workspaceId").and_then(Value::as_str).unwrap_or("").to_string();
        if !workspace.get("workspaceId").is_some_and(Value::is_string) || !valid_workspace_id(&id) {
            return Err(invalid_response());
        }
        identity =
            json!({ "accountKey": hash_key(&["opendesign", &id]), "accountName": workspace.get("workspaceName") });
        let usage = get(&format!("{id}/billing/coding-plan-usage"), Some(&id))?;
        let parsed = parse_opendesign_usage(&usage, &id)?;
        let tier = usage.get("tier").and_then(Value::as_str).unwrap_or("");
        let personal = workspace.get("personalMembershipTier").and_then(Value::as_str).unwrap_or("");
        merge(&mut identity, json!({ "planLabel": plan_label_from_parts(&[tier, personal]) }));
        Ok(parsed)
    })();
    let mut row = base;
    merge(&mut row, identity);
    match result {
        Ok(windows) => {
            merge(&mut row, json!({ "windows": windows }));
            Ok(status_row("opendesign", LimitStatus::Ok, row))
        }
        Err(error) if error.is_abort() => Err(error),
        Err(error) => {
            let status = match error.provider_status() {
                s @ (LimitStatus::Unauthorized | LimitStatus::SourceRateLimited) => s,
                _ => LimitStatus::Unavailable,
            };
            Ok(status_row("opendesign", status, row))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    const COOKIE: &str = "session=test-session";

    fn current_url() -> String {
        format!("{OPENDESIGN_API}current")
    }
    fn usage_url(id: &str) -> String {
        format!("{OPENDESIGN_API}{id}/billing/coding-plan-usage")
    }
    fn workspace() -> Value {
        json!({ "workspaceId": "workspace-a", "workspaceName": "Design Studio", "personalMembershipTier": "pro" })
    }
    fn usage() -> Value {
        json!({ "workspaceId": "workspace-a", "eligible": true, "tier": "pro", "windows": [
            { "durationSeconds": 604800, "usedCredits": "25", "limitCredits": "100", "resetsAt": "2026-11-09T00:00:00Z" },
            { "durationSeconds": 18000, "usedCredits": 0, "limitCredits": 20 }
        ] })
    }
    fn options(cookie: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("opendesignCookie".into(), json!(cookie));
        o
    }
    fn run(options: &ProbeOptions, env: Env, fixtures: &Arc<FixtureTransport>) -> LimitProvider {
        let ctx = ProbeContext::for_test(env, fixtures.clone());
        normalize_limit_provider(&fetch_opendesign_limits(options, &ctx).unwrap()).unwrap()
    }
    fn fixtures(body: Value) -> Arc<FixtureTransport> {
        let f = FixtureTransport::new();
        f.respond_json(&current_url(), 200, &workspace());
        f.respond_json(&usage_url("workspace-a"), 200, &body);
        f
    }

    #[test]
    fn discovers_workspace_and_windows() {
        let f = fixtures(usage());
        let row = run(&options(COOKIE), Env::new(), &f);
        assert_eq!(row.status, LimitStatus::Ok);
        assert_eq!(row.account_key, hash_key(&["opendesign", "workspace-a"]));
        assert_eq!(row.account_name, "Design Studio");
        assert_eq!(row.plan_label, "Pro");
        let w: Vec<_> = row.windows.iter().map(|w| (w.used, w.limit, w.used_percent)).collect();
        assert_eq!(w, vec![(Some(0.0), Some(20.0), Some(0.0)), (Some(25.0), Some(100.0), Some(25.0))]);
        assert_eq!(row.windows[0].resets_at, None);
        assert_eq!(row.windows[1].resets_at.as_deref(), Some("2026-11-09T00:00:00.000Z"));
        assert!(row.windows.iter().all(|w| w.metric.is_none()));
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[1].url, usage_url("workspace-a"));
        assert!(reqs[1].headers.iter().any(|(k, v)| k == "X-Vela-Workspace-Id" && v == "workspace-a"));
        assert!(reqs.iter().all(|r| r.headers.iter().any(|(k, v)| k == "Cookie" && v == COOKIE)));
    }

    #[test]
    fn cookie_boundary() {
        assert_eq!(normalize_opendesign_cookie_header("Cookie: a=one; b=two=="), "a=one; b=two==");
        for value in ["bare-token", "a=x\r\nb=y", "curl https://example.com", "a=x; invalid"] {
            assert_eq!(normalize_opendesign_cookie_header(value), "");
            let f = fixtures(usage());
            assert_eq!(run(&options(value), Env::new(), &f).status, LimitStatus::Unavailable);
            assert!(f.requests.lock().unwrap().is_empty());
        }
        let f = fixtures(usage());
        assert_eq!(run(&ProbeOptions::default(), Env::new(), &f).status, LimitStatus::NotConfigured);
        let env: Env = [("OPENDESIGN_COOKIE".to_string(), COOKIE.to_string())].into();
        assert_eq!(run(&ProbeOptions::default(), env, &f).status, LimitStatus::Ok);
        let repeated = "session=workspace-path; session=parent-path; other=value";
        assert_eq!(normalize_opendesign_cookie_header(repeated), repeated);
    }

    #[test]
    fn rejects_malformed_quota() {
        let mut cases = vec![json!(null), json!([]), json!({})];
        for patch in [
            json!({ "eligible": false }),
            json!({ "eligible": "true" }),
            json!({ "workspaceId": "workspace-b" }),
            json!({ "windows": [] }),
            json!({ "windows": [{ "durationSeconds": 42, "usedCredits": 0, "limitCredits": 100 }] }),
        ] {
            let mut body = usage();
            merge(&mut body, patch);
            cases.push(body);
        }
        for field in ["usedCredits", "limitCredits"] {
            for value in [json!(null), json!(true), json!([]), json!({}), json!(""), json!("NaN"), json!(-1)] {
                let mut body = usage();
                body["windows"][0][field] = value;
                cases.push(body);
            }
        }
        let mut dup = usage();
        let first = dup["windows"][0].clone();
        dup["windows"].as_array_mut().unwrap().push(first);
        cases.push(dup);
        let mut zero = usage();
        zero["windows"][0]["limitCredits"] = json!(0);
        cases.push(zero);
        for body in cases {
            let row = run(&options(COOKIE), Env::new(), &fixtures(body.clone()));
            assert_eq!(row.status, LimitStatus::Unavailable, "{body}");
            assert!(row.windows.is_empty());
        }
    }

    #[test]
    fn invalid_workspace_ids_stop_before_quota() {
        for id in [json!(null), json!(""), json!("../outside"), json!("x?query"), json!(42)] {
            let f = FixtureTransport::new();
            f.respond_json(&current_url(), 200, &json!({ "workspaceId": id }));
            assert_eq!(run(&options(COOKIE), Env::new(), &f).status, LimitStatus::Unavailable);
            assert_eq!(f.requests.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn classifies_http_failures() {
        for at in [1usize, 2] {
            for (code, status) in [
                (401, LimitStatus::Unauthorized),
                (403, LimitStatus::Unavailable),
                (429, LimitStatus::SourceRateLimited),
                (500, LimitStatus::Unavailable),
                (302, LimitStatus::Unavailable),
            ] {
                let f = FixtureTransport::new();
                let fail = Ok(Response::new(code, Vec::new(), Vec::new()));
                if at == 1 {
                    f.respond(&current_url(), fail);
                } else {
                    f.respond_json(&current_url(), 200, &workspace());
                    f.respond(&usage_url("workspace-a"), fail);
                }
                let ctx = ProbeContext::for_test(Env::new(), f.clone());
                let raw = fetch_opendesign_limits(&options(COOKIE), &ctx).unwrap();
                assert!(!raw.to_string().contains(COOKIE));
                assert_eq!(normalize_limit_provider(&raw).unwrap().status, status);
                assert_eq!(f.requests.lock().unwrap().len(), at);
            }
        }
        let f = FixtureTransport::new();
        f.respond(&current_url(), Ok(Response::new(200, Vec::new(), b"{trunc".to_vec())));
        assert_eq!(run(&options(COOKIE), Env::new(), &f).status, LimitStatus::Unavailable);
    }

    #[test]
    fn server_account_key_and_declaration() {
        let values: Values = [("opendesignCookie".to_string(), COOKIE.to_string())].into();
        let p = OpendesignLimits::new();
        assert!(p.proves_server_account(&hash_key(&["opendesign", "workspace-a"]), &values, &[]));
        assert!(!p.proves_server_account(&hash_key(&["opendesign", COOKIE]), &values, &[]));
        assert!(declaration().validate().is_ok());
    }
}
