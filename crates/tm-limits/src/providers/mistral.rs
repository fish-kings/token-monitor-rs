//! Mistral limits (upstream `src/shared/providers/mistral/{account,limits}.js`).
//!
//! A pasted admin.mistral.ai Cookie header (`mistralCookie`, or
//! `TOKEN_MONITOR_MISTRAL_COOKIE` / `MISTRAL_COOKIE`) reads the subscription
//! page's Next.js Flight budgets, the credit wallet, and (with a CSRF
//! cookie) the console's Vibe usage as a fallback.
//!
//! Requests go out with `redirect: 'manual'`, so a login redirect reads as
//! `unauthorized`.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{iso_from_ms, parse_iso_ms};

use super::group_a_util::{
    first_raw, has_control, http_error, is_cookie_pair, raw_setting, status_row, strip_cookie_prefix, truthy,
};
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const ADMIN: &str = "https://admin.mistral.ai";
pub const VIBE_URL: &str = "https://console.mistral.ai/api-ui/trpc/billing.vibeUsage?batch=1&input=%7B%220%22%3A%7B%22json%22%3Anull%2C%22meta%22%3A%7B%22values%22%3A%5B%22undefined%22%5D%2C%22v%22%3A1%7D%7D%7D";
const ENV_NAMES: &[&str] = &["TOKEN_MONITOR_MISTRAL_COOKIE", "MISTRAL_COOKIE"];
const REQUEST_TIMEOUT_MS: u64 = 4_000;

/// The Mistral provider.
#[derive(Default)]
pub struct MistralLimits;

impl MistralLimits {
    pub fn new() -> Self {
        MistralLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "mistral",
            vec![AccountSource {
                id: "web",
                kind: SourceKind::Web,
                relation: SourceRelation::Single,
                products: &["mistral"],
            }],
        );
        decl.fields = vec![AccountField::credential("mistralCookie").env_fallback(ENV_NAMES)];
        decl.form_fields = vec![FormField { key: "mistralCookie", required: true, secret: true }];
        decl.status_credential = Some("mistralCookie");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for MistralLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_mistral_limits(options, ctx).map(|row| vec![row])
    }
}

/// `mistralCookie(env, options)`: the normalized header, which must carry an
/// `ory_session_*` cookie.
pub fn mistral_cookie(env: &crate::Env, setting: &str) -> String {
    let value = first_raw(setting, env, ENV_NAMES);
    if has_control(&value) {
        return String::new();
    }
    let pairs: Vec<&str> = strip_cookie_prefix(value.trim()).split(';').map(str::trim).collect();
    let session = |p: &&str| {
        p.strip_prefix("ory_session_")
            .and_then(|rest| rest.split_once('='))
            .is_some_and(|(n, v)| !n.is_empty() && !v.is_empty())
    };
    if pairs.iter().any(|p| !is_cookie_pair(p)) || !pairs.iter().any(session) {
        return String::new();
    }
    pairs.join("; ")
}

fn reset_time(value: Option<&Value>) -> Value {
    value.and_then(Value::as_str).and_then(parse_iso_ms).map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
}

fn unavailable(message: &str) -> ProbeError {
    ProbeError::unavailable(message.to_string())
}

fn budget_window(raw: Option<&Value>, label: &str) -> Option<Value> {
    let raw = raw.filter(|r| r.is_object())?;
    let pct = raw.get("usage_percentage").filter(|v| v.is_number())?.as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
    let budget = raw.get("initial_budget").filter(|v| v.is_number())?.as_f64().filter(|v| v.is_finite() && *v > 0.0)?;
    let currency = raw.get("currency")?.as_str()?.trim().to_uppercase();
    if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let used = budget * pct / 100.0;
    if !used.is_finite() {
        return None;
    }
    Some(json!({
        "kind": "monthly", "label": label, "usedPercent": pct, "used": used, "limit": budget,
        "remaining": (budget - used).max(0.0), "currency": currency, "resetsAt": reset_time(raw.get("reset_at"))
    }))
}

/// `jsonEnd`: the end of the JSON container starting at `start`, or `None`.
fn json_end(text: &[u8], start: usize) -> Option<usize> {
    let mut stack: Vec<u8> = Vec::new();
    let (mut quoted, mut escaped) = (false, false);
    for (i, &c) in text.iter().enumerate().skip(start) {
        if quoted {
            if escaped {
                escaped = false;
            } else if c == b'\\' {
                escaped = true;
            } else if c == b'"' {
                quoted = false;
            }
        } else if c == b'"' {
            quoted = true;
        } else if c == b'[' || c == b'{' {
            stack.push(if c == b'[' { b']' } else { b'}' });
        } else if c == b']' || c == b'}' {
            if stack.pop() != Some(c) {
                return None;
            }
            if stack.is_empty() {
                return Some(i + 1);
            }
        }
    }
    None
}

fn flight_chunks(html: &str) -> Result<Vec<String>, ProbeError> {
    const MARKER: &str = "self.__next_f.push(";
    let bytes = html.as_bytes();
    let mut chunks = Vec::new();
    let mut from = 0;
    while let Some(found) = html[from..].find(MARKER) {
        let mut start = from + found + MARKER.len();
        while start < bytes.len() && (bytes[start] as char).is_whitespace() {
            start += 1;
        }
        if bytes.get(start) != Some(&b'[') {
            from = from + found + MARKER.len();
            continue;
        }
        let Some(end) = json_end(bytes, start) else {
            from = start;
            continue;
        };
        let chunk: Value =
            serde_json::from_str(&html[start..end]).map_err(|_| unavailable("Invalid Mistral Flight chunk"))?;
        if chunk.get(0).and_then(Value::as_f64) == Some(1.0)
            && let Some(text) = chunk.get(1).and_then(Value::as_str)
        {
            chunks.push(text.to_string());
        }
        from = end;
    }
    Ok(chunks)
}

const BINARY_TAGS: &str = "TAOoUSsLlGgMmV";

/// `^[\da-f]+:` — the length of the hex id prefix including the colon.
fn row_prefix(line: &str) -> Option<usize> {
    let hex = line.bytes().take_while(u8::is_ascii_hexdigit).count();
    (hex > 0 && line.as_bytes().get(hex) == Some(&b':')).then_some(hex + 1)
}

/// `parseMistralSubscription`: the one distinct pair of budget windows in
/// the page's Flight stream.
pub fn parse_mistral_subscription(html: &str) -> Result<Vec<Value>, ProbeError> {
    let stream = flight_chunks(html)?.concat().into_bytes();
    let mut matches: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    let mut visit = |root: Value| {
        let mut pending = vec![root];
        while let Some(value) = pending.pop() {
            match value {
                Value::Object(map) => {
                    if let Some(budget) = map.get("budget").filter(|b| truthy(b)) {
                        let windows: Vec<Value> = [
                            budget_window(budget.get("api_budget"), "Included API"),
                            budget_window(budget.get("vibe_budget"), "Included Vibe Code"),
                        ]
                        .into_iter()
                        .flatten()
                        .collect();
                        if !windows.is_empty() {
                            matches.insert(serde_json::to_string(&windows).unwrap_or_default(), windows);
                        }
                    }
                    pending.extend(map.into_iter().map(|(_, v)| v));
                }
                Value::Array(items) => pending.extend(items),
                _ => {}
            }
        }
    };
    let mut cursor = 0;
    while cursor < stream.len() {
        let end = stream[cursor..].iter().position(|&b| b == b'\n').map_or(stream.len(), |p| cursor + p);
        let line = String::from_utf8_lossy(&stream[cursor..end]).into_owned();
        if let Some(prefix) = row_prefix(&line) {
            let body = &line[prefix..];
            if body.chars().next().is_some_and(|c| BINARY_TAGS.contains(c)) {
                // Flight text/binary payload lengths are UTF-8 bytes and may
                // contain apparent JSON records: skip the whole payload.
                let digits = body[1..].bytes().take_while(u8::is_ascii_hexdigit).count();
                if digits == 0 || body.as_bytes().get(1 + digits) != Some(&b',') {
                    return Err(unavailable("Invalid Mistral Flight record"));
                }
                let size = usize::from_str_radix(&body[1..1 + digits], 16)
                    .map_err(|_| unavailable("Truncated Mistral Flight record"))?;
                let next = cursor + prefix + 1 + digits + 1 + size;
                if next > stream.len() {
                    return Err(unavailable("Truncated Mistral Flight record"));
                }
                cursor = next;
                continue;
            }
            if body.starts_with('[') || body.starts_with('{') {
                let value: Value =
                    serde_json::from_str(body).map_err(|_| unavailable("Invalid Mistral Flight record"))?;
                visit(value);
            }
        }
        cursor = end + 1;
    }
    if matches.len() != 1 {
        return Err(unavailable("Missing or ambiguous Mistral budgets"));
    }
    Ok(matches.into_values().next().unwrap_or_default())
}

/// `parseMistralVibe`.
pub fn parse_mistral_vibe(data: &Value) -> Result<Value, ProbeError> {
    let usage = data.pointer("/0/result/data/json").unwrap_or(&Value::Null);
    let pct = usage
        .get("usage_percentage")
        .filter(|v| v.is_number())
        .and_then(Value::as_f64)
        .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        .ok_or_else(|| unavailable("Invalid Mistral Vibe usage"))?;
    Ok(
        json!({ "kind": "monthly", "label": "Included Vibe Code", "usedPercent": pct, "resetsAt": reset_time(usage.get("reset_at")) }),
    )
}

/// `parseMistralCredits`.
pub fn parse_mistral_credits(data: &Value) -> Result<Value, ProbeError> {
    let amount = |key: &str| data.get(key).filter(|v| v.is_number()).and_then(Value::as_f64).filter(|v| v.is_finite());
    let optional = |key: &str| match data.get(key) {
        None | Some(Value::Null) => Some(0.0),
        Some(_) => amount(key),
    };
    let currency = data.get("currency").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let (Some(wallet), Some(notes), Some(ongoing)) =
        (amount("wallet_amount"), optional("credit_notes_amount"), optional("ongoing_usage_balance"))
    else {
        return Err(unavailable("Invalid Mistral credits"));
    };
    if currency.len() != 3 || !currency.bytes().all(|c| c.is_ascii_alphabetic()) {
        return Err(unavailable("Invalid Mistral credits"));
    }
    let remaining = wallet + notes - ongoing;
    if !remaining.is_finite() {
        return Err(unavailable("Invalid Mistral credit total"));
    }
    Ok(json!({
        "kind": "billing", "metric": "credits", "label": "Balance", "remaining": remaining,
        "currency": currency.to_uppercase(), "showMeter": false
    }))
}

/// `fetchMistralLimits`.
pub fn fetch_mistral_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let base = json!({ "source": "web" });
    let cookie = mistral_cookie(&ctx.env, &raw_setting(&options.settings, "mistralCookie"));
    if cookie.is_empty() {
        return Ok(status_row("mistral", LimitStatus::NotConfigured, base));
    }
    let pairs: Vec<&str> = cookie.split("; ").collect();
    let csrf = pairs.iter().find_map(|p| p.strip_prefix("csrftoken="));
    let console_cookie = pairs
        .iter()
        .filter(|p| p.starts_with("csrftoken=") || p.strip_prefix("ory_session_").is_some_and(|r| r.contains('=')))
        .copied()
        .collect::<Vec<_>>()
        .join("; ");
    let request = |url: &str, console: bool| -> Result<Value, ProbeError> {
        let html = url.ends_with("/subscription");
        let mut req = Request::get(url)
            .header("Accept", if html { "text/html" } else { "application/json" })
            .header("Accept-Language", "en-US,en;q=0.9")
            .header("User-Agent", BROWSER_USER_AGENT)
            .header("Cookie", if console { console_cookie.as_str() } else { cookie.as_str() })
            .timeout_ms(REQUEST_TIMEOUT_MS)
            .manual_redirect();
        if let Some(token) = csrf {
            req = req.header("X-CSRFTOKEN", token);
        }
        let response = ctx.http.send(req)?;
        if !response.ok() {
            let challenge = response.header("cf-mitigated") == Some("challenge");
            let redirect = (300..400).contains(&response.status);
            return Err(if challenge {
                ProbeError::unavailable("Mistral request rejected").with_http_status(response.status)
            } else if redirect {
                ProbeError::unauthorized("Mistral request rejected").with_http_status(response.status)
            } else {
                http_error(response.status, "Mistral request rejected")
            });
        }
        if html { Ok(Value::String(response.text())) } else { response.json() }
    };
    let mut failures: Vec<ProbeError> = Vec::new();
    let mut windows: Vec<Value> = Vec::new();
    let subscription = request(&format!("{ADMIN}/subscription"), false)
        .and_then(|v| parse_mistral_subscription(v.as_str().unwrap_or("")));
    let credits = request(&format!("{ADMIN}/api/billing/credits"), false).and_then(|v| parse_mistral_credits(&v));
    for result in [subscription, credits.map(|w| vec![w])] {
        match result {
            Ok(w) => windows.extend(w),
            Err(e) if e.is_abort() => return Err(e),
            Err(e) => failures.push(e),
        }
    }
    if csrf.is_some() && !windows.iter().any(|w| w["label"] == "Included Vibe Code") {
        match request(VIBE_URL, true).and_then(|v| parse_mistral_vibe(&v)) {
            Ok(w) => windows.push(w),
            Err(e) if e.is_abort() => return Err(e),
            Err(e) => failures.push(e),
        }
    }
    ctx.cancel.check()?;
    if windows.is_empty() {
        let pick = |s: LimitStatus| failures.iter().position(|e| e.provider_status() == s);
        let status = pick(LimitStatus::Unauthorized)
            .or_else(|| pick(LimitStatus::SourceRateLimited))
            .or(if failures.is_empty() { None } else { Some(0) })
            .map_or(LimitStatus::Unavailable, |i| failures[i].provider_status());
        return Ok(status_row("mistral", status, base));
    }
    // No verified cross-device account id: a rotating session cookie must not
    // become a stable account identity.
    let mut row = base;
    super::group_a_util::merge(&mut row, json!({ "windows": windows }));
    Ok(status_row("mistral", LimitStatus::Ok, row))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn budget(pct: f64, amount: f64) -> Value {
        json!({ "usage_percentage": pct, "initial_budget": amount, "currency": "eur", "reset_at": "2026-12-01T00:00:00Z" })
    }
    fn row(value: &Value) -> String {
        format!("a:{value}\n")
    }
    fn flight(chunks: &[&str]) -> String {
        chunks.iter().map(|c| format!("<script>self.__next_f.push({})</script>", json!([1, c]))).collect()
    }
    fn page(api: Value, vibe: Value) -> String {
        flight(&[&row(&json!(["$", "component", null, { "budget": { "api_budget": api, "vibe_budget": vibe } }]))])
    }
    fn credits() -> Value {
        json!({ "wallet_amount": 12, "credit_notes_amount": 3, "ongoing_usage_balance": 2, "currency": "EUR" })
    }
    const OPTIONS: &str = "ory_session_test=session; csrftoken=csrf; admin_only=private";
    fn sub_url() -> String {
        format!("{ADMIN}/subscription")
    }
    fn credits_url() -> String {
        format!("{ADMIN}/api/billing/credits")
    }
    fn html(body: &str) -> Result<Response, ProbeError> {
        Ok(Response::new(200, Vec::new(), body.as_bytes().to_vec()))
    }
    fn options(cookie: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("mistralCookie".into(), json!(cookie));
        o
    }
    fn run(cookie: &str, f: &Arc<FixtureTransport>) -> LimitProvider {
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        let raw = fetch_mistral_limits(&options(cookie), &ctx).unwrap();
        assert!(!raw.to_string().contains("private"));
        normalize_limit_provider(&raw).unwrap()
    }

    #[test]
    fn cookie_normalization() {
        let env = Env::new();
        assert_eq!(mistral_cookie(&env, "Cookie: ory_session_x=a=b; csrftoken=c"), "ory_session_x=a=b; csrftoken=c");
        let e: Env = [("TOKEN_MONITOR_MISTRAL_COOKIE".to_string(), "ory_session_x=env".to_string())].into();
        assert_eq!(mistral_cookie(&e, ""), "ory_session_x=env");
        let e: Env = [("MISTRAL_COOKIE".to_string(), "ory_session_x=alias".to_string())].into();
        assert_eq!(mistral_cookie(&e, ""), "ory_session_x=alias");
        for v in
            ["key", "csrftoken=c", "ory_session_x=", "ory_session_x=a\r\nInjected: yes", "ory_session_x=a; malformed"]
        {
            assert_eq!(mistral_cookie(&env, v), "", "{v}");
        }
    }

    #[test]
    fn subscription_split_chunks() {
        let stream = row(&json!({ "budget": { "api_budget": budget(25.0, 20.0), "vibe_budget": budget(75.0, 40.0) } }));
        let windows = parse_mistral_subscription(&flight(&[&stream[..55], &stream[55..]])).unwrap();
        assert_eq!(windows.len(), 2);
        assert_eq!((windows[0]["label"].as_str(), windows[0]["used"].as_f64()), (Some("Included API"), Some(5.0)));
        assert_eq!(windows[0]["remaining"], 15.0);
        assert_eq!(windows[0]["currency"], "EUR");
        assert_eq!(windows[0]["resetsAt"], "2026-12-01T00:00:00.000Z");
        assert_eq!((windows[1]["used"].as_f64(), windows[1]["remaining"].as_f64()), (Some(30.0), Some(10.0)));
    }

    #[test]
    fn subscription_invalid_and_ambiguous() {
        let windows = parse_mistral_subscription(&page(budget(10.0, 0.0), budget(125.0, 20.0))).unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!((windows[0]["usedPercent"].as_f64(), windows[0]["remaining"].as_f64()), (Some(125.0), Some(0.0)));
        let mut bad_type = budget(25.0, 20.0);
        bad_type["usage_percentage"] = json!("10");
        for invalid in [json!(null), budget(-1.0, 20.0), budget(10.0, -1.0), bad_type] {
            assert!(parse_mistral_subscription(&page(invalid, json!(null))).is_err());
        }
        assert!(parse_mistral_subscription("<html>Sign in</html>").is_err());
        let first = row(&json!({ "budget": { "api_budget": budget(25.0, 20.0) } }));
        assert_eq!(parse_mistral_subscription(&flight(&[&format!("{first}{first}")])).unwrap().len(), 1);
        let other = row(&json!({ "budget": { "api_budget": budget(40.0, 20.0) } }));
        assert!(parse_mistral_subscription(&flight(&[&format!("{first}{other}")])).is_err());
    }

    #[test]
    fn flight_byte_payloads_are_skipped() {
        for sep in ["", "\u{2028}", "\u{2029}", "\r"] {
            let fake = format!("中文{sep}\n{}", row(&json!({ "budget": { "api_budget": budget(99.0, 20.0) } })));
            let stream = format!(
                "1:T{:x},{fake}{}",
                fake.len(),
                row(&json!({ "budget": { "api_budget": budget(12.0, 20.0) } }))
            );
            assert_eq!(parse_mistral_subscription(&flight(&[&stream])).unwrap()[0]["usedPercent"], 12.0);
        }
        assert!(parse_mistral_subscription(&flight(&["1:Tffff,short"])).is_err());
        assert!(parse_mistral_subscription(&flight(&["a:{broken}\n"])).is_err());
    }

    #[test]
    fn credits_and_vibe() {
        assert_eq!(parse_mistral_credits(&credits()).unwrap()["remaining"], 13.0);
        assert_eq!(parse_mistral_credits(&json!({ "wallet_amount": 0, "currency": "USD" })).unwrap()["remaining"], 0.0);
        let mut over = credits();
        over["ongoing_usage_balance"] = json!(30);
        assert_eq!(parse_mistral_credits(&over).unwrap()["remaining"], -15.0);
        for patch in [json!({ "wallet_amount": null }), json!({ "wallet_amount": "12" }), json!({ "currency": "" })] {
            let mut data = credits();
            super::super::group_a_util::merge(&mut data, patch);
            assert!(parse_mistral_credits(&data).is_err());
        }
        assert!(parse_mistral_credits(&json!({})).is_err());
        let mut usage = json!([{ "result": { "data": { "json": { "usage_percentage": 42, "reset_at": "2026-12-01T00:00:00Z" } } } }]);
        assert_eq!(parse_mistral_vibe(&usage).unwrap()["resetsAt"], "2026-12-01T00:00:00.000Z");
        usage[0]["result"]["data"]["json"]["reset_at"] = json!("invalid");
        assert_eq!(parse_mistral_vibe(&usage).unwrap()["resetsAt"], Value::Null);
        usage[0]["result"]["data"]["json"]["usage_percentage"] = json!(null);
        assert!(parse_mistral_vibe(&usage).is_err());
    }

    #[test]
    fn collection_and_failures() {
        let f = FixtureTransport::new();
        f.respond(&sub_url(), html(&page(budget(25.0, 20.0), budget(50.0, 10.0))));
        f.respond_json(&credits_url(), 200, &credits());
        let result = run(OPTIONS, &f);
        assert_eq!(result.status, LimitStatus::Ok);
        assert_eq!(result.windows.len(), 3);
        assert_eq!(result.account_key, "");
        let reqs = f.requests.lock().unwrap();
        assert_eq!(reqs.len(), 2, "no fallback when subscription has Vibe");
        assert!(reqs[0].headers.iter().any(|(k, v)| k == "X-CSRFTOKEN" && v == "csrf"));
        drop(reqs);

        for failed in ["subscription", "credits"] {
            let f = FixtureTransport::new();
            let fail = || Ok(Response::new(503, Vec::new(), b"{}".to_vec()));
            if failed == "subscription" {
                f.respond(&sub_url(), fail());
                f.respond_json(&credits_url(), 200, &credits());
            } else {
                f.respond(&sub_url(), html(&page(budget(25.0, 20.0), budget(50.0, 10.0))));
                f.respond(&credits_url(), fail());
            }
            let r = run("ory_session_x=a", &f);
            assert_eq!(r.status, LimitStatus::Ok);
            assert_eq!(r.windows.len(), if failed == "subscription" { 1 } else { 2 });
        }
    }

    #[test]
    fn vibe_fallback_forwards_only_session_cookies() {
        let f = FixtureTransport::new();
        f.respond(&sub_url(), html(&page(budget(25.0, 20.0), json!(null))));
        f.respond(&credits_url(), Ok(Response::new(503, Vec::new(), Vec::new())));
        f.respond_json(VIBE_URL, 200, &json!([{ "result": { "data": { "json": { "usage_percentage": 80 } } } }]));
        let r = run(OPTIONS, &f);
        assert_eq!(r.status, LimitStatus::Ok);
        assert_eq!(r.windows.iter().map(|w| w.used_percent).collect::<Vec<_>>(), vec![Some(25.0), Some(80.0)]);
        let reqs = f.requests.lock().unwrap();
        let console = reqs.iter().find(|r| r.url == VIBE_URL).unwrap();
        assert!(console.headers.iter().any(|(k, v)| k == "Cookie" && v == "ory_session_test=session; csrftoken=csrf"));
    }

    #[test]
    fn statuses() {
        let f = FixtureTransport::new();
        f.respond(&sub_url(), html("<html></html>"));
        f.respond_json(&credits_url(), 200, &json!({}));
        let r = run("ory_session_x=a", &f);
        assert_eq!(r.status, LimitStatus::Unavailable);
        assert!(f.requests.lock().unwrap().iter().all(|r| !r.url.contains("console.mistral.ai")));
        for (code, headers, expected) in [
            (401, vec![], LimitStatus::Unauthorized),
            (403, vec![], LimitStatus::Unauthorized),
            (302, vec![("location", "/login")], LimitStatus::Unauthorized),
            (429, vec![], LimitStatus::SourceRateLimited),
            (403, vec![("cf-mitigated", "challenge")], LimitStatus::Unavailable),
        ] {
            let f = FixtureTransport::new();
            let h: Vec<(String, String)> = headers.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
            f.respond(&sub_url(), Ok(Response::new(code, h.clone(), b"{}".to_vec())));
            f.respond(&credits_url(), Ok(Response::new(code, h, b"{}".to_vec())));
            assert_eq!(run("ory_session_x=a", &f).status, expected, "{code}");
            assert!(f.requests.lock().unwrap().iter().all(|r| r.redirect == crate::http::Redirect::Manual));
        }
        let f = FixtureTransport::new();
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        assert_eq!(fetch_mistral_limits(&ProbeOptions::default(), &ctx).unwrap()["status"], "notConfigured");
        assert!(f.requests.lock().unwrap().is_empty());
        assert!(declaration().validate().is_ok());
    }
}
