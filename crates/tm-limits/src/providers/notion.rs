//! Notion AI limits (upstream `src/shared/providers/notion/{account,limits}.js`).
//!
//! A pasted `token_v2` session (`notionCookie`, or
//! `TOKEN_MONITOR_NOTION_COOKIE` / `NOTION_COOKIE`) plus the workspace UUID
//! (`notionWorkspaceId`) verifies the user and exact workspace with
//! `getSpaces`, then reads `getCreditRateLimitStatus` for that workspace.

use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms};

use super::group_a_util::{has_control, merge, status_row};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const NOTION_SPACES_URL: &str = "https://app.notion.com/api/v3/getSpaces";
pub const NOTION_ALLOWANCE_URL: &str = "https://app.notion.com/api/v3/getCreditRateLimitStatus";
const COOKIE_ENV: &[&str] = &["TOKEN_MONITOR_NOTION_COOKIE", "NOTION_COOKIE"];
const WORKSPACE_ENV: &[&str] = &["TOKEN_MONITOR_NOTION_WORKSPACE_ID", "NOTION_WORKSPACE_ID"];

/// The Notion provider.
#[derive(Default)]
pub struct NotionLimits;

impl NotionLimits {
    pub fn new() -> Self {
        NotionLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "notion",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["notion"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("notionCookie").env_fallback(COOKIE_ENV),
            AccountField::setting("notionWorkspaceId").env_fallback(WORKSPACE_ENV),
        ];
        decl.form_fields = vec![
            FormField { key: "notionCookie", required: true, secret: true },
            FormField { key: "notionWorkspaceId", required: true, secret: false },
        ];
        decl.status_credential = Some("notionCookie");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl
    })
}

impl LimitsProvider for NotionLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_notion_limits(options, ctx, now_ms()).map(|row| vec![row])
    }

    /// `isNotionServerAccountKey`: a key is only emitted after `getSpaces`
    /// verified both user and workspace.
    fn proves_server_account(&self, key: &str, _values: &Values, _aliases: &[String]) -> bool {
        !key.is_empty()
    }
}

fn is_hex(s: &str) -> bool {
    s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

/// `canonicalUuid`.
pub fn canonical_uuid(value: &str) -> String {
    if has_control(value) {
        return String::new();
    }
    let raw = value.trim().to_lowercase();
    let parts: Vec<&str> = raw.split('-').collect();
    if parts.len() == 5 && parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| is_hex(p)) {
        return raw;
    }
    if raw.len() != 32 || !is_hex(&raw) {
        return String::new();
    }
    format!("{}-{}-{}-{}-{}", &raw[..8], &raw[8..12], &raw[12..16], &raw[16..20], &raw[20..])
}

fn is_cookie_value(value: &str) -> bool {
    !value.is_empty()
        && value.chars().all(|c| matches!(c as u32, 0x21 | 0x23..=0x2b | 0x2d..=0x3a | 0x3c..=0x5b | 0x5d..=0x7e))
}

/// `normalizeNotionCookieHeader`: `token_v2=<value>` or `""`.
pub fn normalize_notion_cookie_header(value: &str) -> String {
    if has_control(value) {
        return String::new();
    }
    let mut raw = value.trim().to_string();
    let lower = raw.to_ascii_lowercase();
    if raw.is_empty() || lower == "curl" || lower.starts_with("curl ") || lower.starts_with("curl\t") {
        return String::new();
    }
    let prefixed = lower.starts_with("cookie") && raw[6..].trim_start().starts_with(':');
    if prefixed {
        raw = raw[6..].trim_start()[1..].trim().to_string();
    }
    // `/=.*[^=]/`: an `=` followed later by a non-`=` character.
    let has_pair = raw.find('=').is_some_and(|i| raw[i + 1..].chars().any(|c| c != '='));
    if !prefixed && !raw.contains(';') && !raw.starts_with("token_v2=") && !has_pair {
        return if is_cookie_value(&raw) { format!("token_v2={raw}") } else { String::new() };
    }
    let mut token = String::new();
    for part in raw.split(';') {
        let pair = part.trim();
        let Some(sep) = pair.find('=').filter(|i| *i > 0) else { return String::new() };
        let (name, cookie) = (&pair[..sep], &pair[sep + 1..]);
        if !name.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+.^_`|~-".contains(c)) || !is_cookie_value(cookie)
        {
            return String::new();
        }
        if name == "token_v2" {
            if !token.is_empty() {
                return String::new();
            }
            token = cookie.to_string();
        }
    }
    if token.is_empty() { String::new() } else { format!("token_v2={token}") }
}

fn configured_value(env: &Env, settings: &Map<String, Value>, key: &str, names: &[&str]) -> String {
    match settings.get(key) {
        Some(Value::String(s)) if !s.is_empty() => return s.clone(),
        Some(Value::Null) | None => {}
        Some(Value::String(_)) => {}
        // A non-string explicit value is never replaced by the environment.
        Some(_) => return String::new(),
    }
    names.iter().filter_map(|n| env.get(*n)).find(|v| !v.is_empty()).cloned().unwrap_or_default()
}

fn invalid() -> ProbeError {
    ProbeError::unavailable("Notion allowance response is unavailable")
}

fn record_value(record: &Value) -> Option<&Value> {
    let mut value = record;
    for _ in 0..2 {
        match value.as_object().and_then(|o| o.get("value")) {
            Some(inner) => value = inner,
            None => break,
        }
    }
    value.is_object().then_some(value)
}

/// `parseNotionSpaces`: `(accountKey, planLabel)`.
pub fn parse_notion_spaces(body: &Value, workspace_id: &str) -> Result<(String, String), ProbeError> {
    let workspace_id = canonical_uuid(workspace_id);
    let body = body.as_object().filter(|_| !workspace_id.is_empty()).ok_or_else(invalid)?;
    if body.len() != 1 {
        return Err(invalid());
    }
    let (user_key, container) = body.iter().next().ok_or_else(invalid)?;
    let user_id = canonical_uuid(user_key);
    let users = container.get("notion_user").and_then(Value::as_object);
    let spaces = container.get("space").and_then(Value::as_object);
    let (Some(users), Some(spaces)) = (users, spaces) else { return Err(invalid()) };
    if user_id.is_empty() {
        return Err(invalid());
    }
    let matching: Vec<&Value> = users.iter().filter(|(k, _)| canonical_uuid(k) == user_id).map(|(_, v)| v).collect();
    let id_of = |v: &Value| {
        record_value(v).and_then(|r| r.get("id")).and_then(Value::as_str).map(canonical_uuid).unwrap_or_default()
    };
    if matching.len() != 1 || id_of(matching[0]) != user_id {
        return Err(invalid());
    }
    let selected: Vec<&Value> =
        spaces.iter().filter(|(k, _)| canonical_uuid(k) == workspace_id).map(|(_, v)| v).collect();
    if selected.len() != 1 || id_of(selected[0]) != workspace_id {
        return Err(invalid());
    }
    let tier = record_value(selected[0])
        .and_then(|w| w.get("subscription_tier"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let plan = match tier.as_str() {
        "business" => "Business",
        "enterprise" => "Enterprise",
        _ => "",
    };
    Ok((hash_key(&["notion", &format!("{user_id}{workspace_id}")]), plan.to_string()))
}

fn quota_amounts(raw: Option<&Value>) -> Option<Map<String, Value>> {
    let raw = raw.filter(|r| r.is_object())?;
    let used = raw.get("used").filter(|v| v.is_number())?.as_f64().filter(|u| u.is_finite() && *u >= 0.0)?;
    let limit = raw.get("limit").filter(|v| v.is_number())?.as_f64().filter(|l| l.is_finite() && *l > 0.0)?;
    let pct = used / limit * 100.0;
    if !pct.is_finite() {
        return None;
    }
    json!({ "used": used, "limit": limit, "usedPercent": pct, "remaining": (limit - used).max(0.0) })
        .as_object()
        .cloned()
}

fn reset_iso(ms: f64) -> Result<String, ProbeError> {
    if !ms.is_finite() || ms.abs() > 8.64e15 {
        return Err(invalid());
    }
    Ok(iso_from_ms(ms as i64))
}

fn optional_reset(value: Option<&Value>, minimum_exclusive_zero: bool) -> Result<Option<f64>, ProbeError> {
    let Some(v) = value else { return Ok(None) };
    let n = v.as_f64().filter(|n| v.is_number() && n.is_finite()).ok_or_else(invalid)?;
    if (minimum_exclusive_zero && n <= 0.0) || n < 0.0 {
        return Err(invalid());
    }
    Ok(Some(n))
}

fn allowance_window(
    raw: Option<&Value>,
    rolling: bool,
    resets: Option<f64>,
    now: i64,
) -> Result<Option<Value>, ProbeError> {
    let Some(raw) = raw else { return Ok(None) };
    let amounts = quota_amounts(Some(raw)).ok_or_else(invalid)?;
    let s = |k: &str| raw.get(k).and_then(Value::as_str);
    if s("creditType") != Some("basic_ai_credits")
        || s("scope") != Some("per_user")
        || (rolling && s("window") != Some("6h"))
        || (!rolling && s("cadence") != Some("billing_period"))
    {
        return Err(invalid());
    }
    let end = optional_reset(raw.get("periodEndMs"), true)?;
    let mut window = json!({ "kind": if rolling { "session" } else { "billing" }, "label": if rolling { "Rolling" } else { "Monthly" } });
    merge(&mut window, Value::Object(amounts));
    window["showMeter"] = json!(true);
    if rolling {
        if raw.get("cadence").is_some() || end.is_some() {
            return Err(invalid());
        }
        window["windowMinutes"] = json!(360);
        if let Some(r) = resets {
            window["resetsAt"] = json!(reset_iso(now as f64 + r * 1000.0)?);
        }
    } else {
        if raw.get("window").is_some() {
            return Err(invalid());
        }
        window["resetDescription"] = json!("Monthly");
        if let Some(e) = end {
            window["resetsAt"] = json!(reset_iso(e)?);
        }
    }
    Ok(Some(window))
}

fn personal_allowance(allowances: &[Value], bucket: &str, label: &str) -> Option<Value> {
    let matches: Vec<&Value> = allowances
        .iter()
        .filter(|e| {
            e.get("bucketId").and_then(Value::as_str) == Some(bucket)
                && e.get("cadence").and_then(Value::as_str) == Some("billing_period")
        })
        .collect();
    if matches.len() != 1 || matches[0].get("state").and_then(Value::as_str) != Some("resolved") {
        return None;
    }
    let entry = matches[0];
    let amounts = quota_amounts(entry.get("credits"))?;
    let mut window = json!({ "kind": "billing", "label": label });
    merge(&mut window, Value::Object(amounts));
    merge(&mut window, json!({ "resetDescription": "Monthly", "showMeter": true }));
    if let Some(end) = entry.get("periodEndMs") {
        let end = end.as_f64().filter(|e| e.is_finite() && *e > 0.0 && *e <= 8.64e15)?;
        window["resetsAt"] = json!(iso_from_ms(end as i64));
    }
    Some(window)
}

/// `parseNotionAllowance`.
pub fn parse_notion_allowance(body: &Value, now: i64) -> Result<Vec<Value>, ProbeError> {
    let status = body.get("status").and_then(Value::as_str).unwrap_or("");
    if !body.is_object()
        || !["within_limit", "not_applicable"].contains(&status)
        || body.get("enforcement").is_some_and(|e| !e.is_string())
    {
        return Err(invalid());
    }
    if let Some(allowances) = body.get("allowances").and_then(Value::as_array) {
        let windows: Vec<Value> =
            [personal_allowance(allowances, "auto", "Standard"), personal_allowance(allowances, "flex", "Select")]
                .into_iter()
                .flatten()
                .collect();
        if !windows.is_empty() {
            return Ok(windows);
        }
    }
    if status == "not_applicable" {
        return Err(invalid().with_code("NOTION_ALLOWANCE_NOT_APPLICABLE"));
    }
    let resets = optional_reset(body.get("resetsInSeconds"), false)?;
    if let Some(r) = resets {
        reset_iso(now as f64 + r * 1000.0)?;
    }
    let windows: Vec<Value> = [
        allowance_window(body.get("window"), true, resets, now)?,
        allowance_window(body.get("billingPeriodWindow"), false, None, now)?,
    ]
    .into_iter()
    .flatten()
    .collect();
    if windows.is_empty() {
        return Err(invalid());
    }
    Ok(windows)
}

/// `fetchNotionLimits` at `now`.
pub fn fetch_notion_limits(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web" });
    let raw_cookie = configured_value(&ctx.env, &options.settings, "notionCookie", COOKIE_ENV);
    let cookie = normalize_notion_cookie_header(&raw_cookie);
    let workspace = canonical_uuid(&configured_value(&ctx.env, &options.settings, "notionWorkspaceId", WORKSPACE_ENV));
    if raw_cookie.is_empty() {
        return Ok(status_row("notion", LimitStatus::NotConfigured, base));
    }
    if cookie.is_empty() || workspace.is_empty() {
        return Ok(status_row("notion", LimitStatus::Unavailable, base));
    }
    let post = |url: &str, body: Value| -> Result<Value, ProbeError> {
        let request =
            Request::post(url).header("Cookie", cookie.as_str()).header("Accept", "application/json").json_body(&body);
        let request = request.error_on_redirect();
        let response = ctx.http.send(request)?;
        if response.status != 200 {
            let challenge = response.status == 403
                && response.header("cf-mitigated").is_some_and(|v| v.eq_ignore_ascii_case("challenge"));
            let status = if challenge { LimitStatus::Unavailable } else { status_for_http(response.status) };
            return Err(ProbeError::new(status, "Notion request failed").with_http_status(response.status));
        }
        response.json()
    };
    let mut identity = json!({});
    let result = (|| -> Result<Vec<Value>, ProbeError> {
        let spaces = post(NOTION_SPACES_URL, json!({}))?;
        let (account_key, plan) = parse_notion_spaces(&spaces, &workspace)?;
        identity = json!({ "accountKey": account_key, "planLabel": plan });
        let usage = post(NOTION_ALLOWANCE_URL, json!({ "spaceId": workspace }))?;
        parse_notion_allowance(&usage, now)
    })();
    let mut row = base;
    merge(&mut row, identity);
    match result {
        Ok(windows) => {
            merge(&mut row, json!({ "windows": windows }));
            Ok(status_row("notion", LimitStatus::Ok, row))
        }
        Err(e) if e.is_abort() => Err(e),
        Err(e) => {
            let status = match e.provider_status() {
                s @ (LimitStatus::Unauthorized | LimitStatus::SourceRateLimited) => s,
                _ => LimitStatus::Unavailable,
            };
            Ok(status_row("notion", status, row))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;

    const USER: &str = "8f24ac06-1807-4d51-9317-87d2f1a5f394";
    const SPACE: &str = "f190126b-0445-43ec-94dd-f069ad1aa064";
    const SPACE_B: &str = "06f78985-cf72-419c-ae99-c380405a093a";
    const UNKNOWN: &str = "97db9e20-9b7b-4712-9474-a476fc965c82";
    const COOKIE: &str = "token_v2=fixture-secret-notion-session";
    const NOW: i64 = 1_791_950_400_000; // 2026-10-14T04:00:00Z

    fn spaces() -> Value {
        json!({ USER: {
            "notion_user": { USER: { "value": { "value": { "id": USER, "email": "do-not-publish@example.invalid" } } } },
            "space": {
                "02a340f6-7dda-40a7-8b37-9c8417f8ed03": { "value": { "id": "02a340f6-7dda-40a7-8b37-9c8417f8ed03", "subscription_tier": "free" } },
                SPACE: { "value": { "value": { "id": SPACE, "subscription_tier": "business" } } },
                SPACE_B: { "value": { "id": SPACE_B, "subscription_tier": "enterprise" } }
            }
        } })
    }
    fn allowance() -> Value {
        json!({ "status": "within_limit",
            "window": { "creditType": "basic_ai_credits", "scope": "per_user", "window": "6h", "used": 12.5, "limit": 50 },
            "resetsInSeconds": 900,
            "billingPeriodWindow": { "creditType": "basic_ai_credits", "scope": "per_user", "cadence": "billing_period", "used": 90, "limit": 200, "periodEndMs": 1793491200000_i64 },
            "enforcement": "preview" })
    }
    fn personal() -> Value {
        json!({ "status": "not_applicable", "allowances": [
            { "bucketId": "standard", "cadence": "billing_period", "state": "not_exposed" },
            { "bucketId": "auto", "cadence": "billing_period", "state": "resolved", "periodEndMs": 1795874400000_i64, "credits": { "used": 134.66869, "limit": 1500 } },
            { "bucketId": "flex", "cadence": "billing_period", "state": "resolved", "periodEndMs": 1795874400000_i64, "credits": { "used": 0, "limit": 500 } }
        ] })
    }

    #[test]
    fn cookie_and_uuid() {
        for input in [
            "fixture-secret-notion-session",
            COOKIE,
            &format!("Cookie: other=private; {COOKIE}; locale=en-US"),
            &format!("  cookie: {COOKIE}  "),
            &format!("other=private; {COOKIE}"),
        ] {
            assert_eq!(normalize_notion_cookie_header(input), COOKIE, "{input}");
        }
        assert_eq!(normalize_notion_cookie_header("opaque-token=="), "token_v2=opaque-token==");
        for input in [
            "",
            "curl https://app.notion.com",
            "Cookie: other=missing-token",
            "other=missing-token",
            "token_v2=",
            &format!("{COOKIE}; token_v2=second"),
            &format!("{COOKIE}; malformed"),
            &format!("{COOKIE}; other=\"quoted\""),
            &format!("{COOKIE}\r\nHost: attacker.invalid"),
            "token_v2=bad value",
            "token_v2=bad,value",
            &format!("Cookie: {COOKIE};"),
            "token_v2=non-ascii-\u{2603}",
        ] {
            assert_eq!(normalize_notion_cookie_header(input), "", "{input}");
        }
        assert_eq!(canonical_uuid(&format!(" {} ", SPACE.replace('-', "").to_uppercase())), SPACE);
        assert_eq!(canonical_uuid(&SPACE.to_uppercase()), SPACE);
        assert_eq!(canonical_uuid("nope"), "");
    }

    #[test]
    fn spaces_and_allowances() {
        let (key, plan) = parse_notion_spaces(&spaces(), SPACE).unwrap();
        assert_eq!((key, plan.as_str()), (hash_key(&["notion", &format!("{USER}{SPACE}")]), "Business"));
        assert_eq!(parse_notion_spaces(&spaces(), SPACE_B).unwrap().1, "Enterprise");
        assert!(parse_notion_spaces(&spaces(), UNKNOWN).is_err());
        let mut two = spaces();
        two.as_object_mut().unwrap().insert("ad5e1e56-1a69-42a5-aede-c8fde578f1a5".into(), json!({}));
        assert!(parse_notion_spaces(&two, SPACE).is_err());
        let w = parse_notion_allowance(&allowance(), NOW).unwrap();
        assert_eq!(
            (w[0]["label"].as_str(), w[0]["usedPercent"].as_f64(), w[0]["windowMinutes"].as_i64()),
            (Some("Rolling"), Some(25.0), Some(360))
        );
        assert_eq!(w[0]["resetsAt"], iso_from_ms(NOW + 900_000));
        assert_eq!(
            (w[1]["label"].as_str(), w[1]["resetsAt"].as_str()),
            (Some("Monthly"), Some(iso_from_ms(1793491200000).as_str()))
        );
        let w = parse_notion_allowance(&personal(), NOW).unwrap();
        assert_eq!(w.iter().map(|w| w["label"].as_str().unwrap()).collect::<Vec<_>>(), ["Standard", "Select"]);
        assert_eq!(w[0]["limit"], 1500.0);
        let mut na = personal();
        na["allowances"] = json!([]);
        assert_eq!(parse_notion_allowance(&na, NOW).unwrap_err().code, "NOTION_ALLOWANCE_NOT_APPLICABLE");
        for patch in [
            json!({ "status": "exceeded" }),
            json!({ "window": { "creditType": "x", "scope": "per_user", "window": "6h", "used": 1, "limit": 2 } }),
            json!({ "billingPeriodWindow": { "creditType": "basic_ai_credits", "scope": "per_workspace", "cadence": "billing_period", "used": 1, "limit": 2 } }),
            json!({ "enforcement": 3 }),
            json!({ "resetsInSeconds": -1 }),
        ] {
            let mut body = allowance();
            merge(&mut body, patch.clone());
            assert!(parse_notion_allowance(&body, NOW).is_err(), "{patch}");
        }
    }

    fn run(f: &Arc<FixtureTransport>, cookie: &str, workspace: &str) -> Value {
        let mut o = ProbeOptions::default();
        o.settings.insert("notionCookie".into(), json!(cookie));
        o.settings.insert("notionWorkspaceId".into(), json!(workspace));
        fetch_notion_limits(&o, &ProbeContext::for_test(Env::new(), f.clone()), NOW).unwrap()
    }

    #[test]
    fn fetch_and_statuses() {
        let f = FixtureTransport::new();
        f.respond_json(NOTION_SPACES_URL, 200, &spaces());
        f.respond_json(NOTION_ALLOWANCE_URL, 200, &allowance());
        let raw = run(&f, COOKIE, SPACE);
        assert_eq!((raw["status"].as_str(), raw["planLabel"].as_str()), (Some("ok"), Some("Business")));
        let text = raw.to_string();
        assert!(!text.contains("fixture-secret") && !text.contains("do-not-publish") && !text.contains(SPACE));
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs[1].body.as_deref(), Some(format!("{{\"spaceId\":\"{SPACE}\"}}").as_bytes()));
        drop(reqs);
        assert_eq!(run(&FixtureTransport::new(), "", SPACE)["status"], "notConfigured");
        assert_eq!(run(&FixtureTransport::new(), COOKIE, "")["status"], "unavailable");
        for (status, headers, expected) in [
            (401, vec![], "unauthorized"),
            (403, vec![], "unauthorized"),
            (429, vec![], "sourceRateLimited"),
            (403, vec![("cf-mitigated".to_string(), "challenge".to_string())], "unavailable"),
            (500, vec![], "unavailable"),
        ] {
            let f = FixtureTransport::new();
            f.respond_json(NOTION_SPACES_URL, 200, &spaces());
            f.respond(NOTION_ALLOWANCE_URL, Ok(Response::new(status, headers, Vec::new())));
            let raw = run(&f, COOKIE, SPACE);
            assert_eq!(raw["status"], expected);
            assert!(raw["accountKey"].is_string(), "identity kept after discovery");
        }
        assert!(NotionLimits::new().proves_server_account("k", &Values::new(), &[]));
        assert!(declaration().validate().is_ok());
    }
}
