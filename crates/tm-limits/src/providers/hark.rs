//! Hark limits (upstream `src/shared/providers/hark/{account,limits,desktop}.js`).
//!
//! Two alternative lanes reading `hark.com/api/billing/summary`:
//! - `web`: a pasted better-auth session token or its
//!   `__Secure-hark.session_token` cookie (`harkCookie`, or
//!   `TOKEN_MONITOR_HARK_COOKIE` / `HARK_COOKIE`);
//! - `local`: the signed-in macOS Hark app's session cookie, read read-only
//!   from its WebKit `binarycookies` store.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, normalize_iso, number_or_null};

use super::group_a_util::{
    clean_secret, decode_uri_component, has_control, merge, raw_setting, status_row, strip_cookie_prefix,
};
use super::helpers;
use crate::Env;
use crate::account_slots::DiscoveredAccount;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::{BROWSER_USER_AGENT, Request};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const HARK_SUMMARY_URL: &str = "https://hark.com/api/billing/summary";
pub const HARK_COOKIE_NAME: &str = "__Secure-hark.session_token";
const HARK_COOKIE_FILE: &str = "com.harklabs.hark.mac.binarycookies";

/// The Hark provider.
#[derive(Default)]
pub struct HarkLimits {
    /// Cookie store candidates in place of the platform's (tests).
    candidates: Option<Vec<PathBuf>>,
}

impl HarkLimits {
    pub fn new() -> Self {
        HarkLimits { candidates: None }
    }

    /// A provider reading the desktop session from `candidates` (tests).
    pub fn with_candidates(candidates: Vec<PathBuf>) -> Self {
        HarkLimits { candidates: Some(candidates) }
    }

    fn candidates(&self, env: &Env) -> Vec<PathBuf> {
        self.candidates.clone().unwrap_or_else(|| hark_desktop_cookie_candidates(env))
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "hark",
            vec![
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Alternative,
                    products: &["hark"],
                },
                AccountSource {
                    id: "local",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Alternative,
                    products: &["hark"],
                },
            ],
        );
        decl.fields =
            vec![AccountField::credential("harkCookie").env_fallback(&["TOKEN_MONITOR_HARK_COOKIE", "HARK_COOKIE"])];
        decl.form_fields = vec![FormField { key: "harkCookie", required: true, secret: true }];
        decl.status_credential = Some("harkCookie");
        decl.account_slots = true;
        decl.discovered_accounts = true;
        decl
    })
}

impl LimitsProvider for HarkLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let candidates = self.candidates(&ctx.env);
        fetch_hark_limits(options, ctx, &|| read_hark_desktop_session(&candidates))
    }

    /// `discoverAccountSlots`.
    fn discovered_accounts(&self, env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        let raw = match read_hark_desktop_session(&self.candidates(env)) {
            Ok(raw) => raw,
            Err(e) if e.provider_status() == LimitStatus::NotConfigured => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let token = normalize_hark_session_token(&raw);
        if token.is_empty() {
            return Ok(Vec::new());
        }
        let decoded = decode_uri_component(&token).unwrap_or_else(|| token.clone());
        let supplied = hark_cookie(env, "");
        let env_token = normalize_hark_session_token(&supplied);
        let mut aliases = vec![token.clone()];
        if !env_token.is_empty() && decode_uri_component(&env_token).as_deref() == Some(decoded.as_str()) {
            aliases.push(supplied);
        }
        let aliases =
            helpers::unique_strings(aliases.into_iter().filter(|v| *v != decoded).map(|v| hash_key(&["hark", &v])));
        Ok(vec![DiscoveredAccount {
            values: [("harkCookie".to_string(), token)].into(),
            source_name: "Hark".into(),
            account_key: hash_key(&["hark", &decoded]),
            account_key_aliases: aliases,
            fetch_deps: json!({ "accountSource": "local" }),
            ..Default::default()
        }])
    }
}

/// `harkDesktopCookieCandidates` (macOS only).
pub fn hark_desktop_cookie_candidates(env: &Env) -> Vec<PathBuf> {
    if helpers::platform() != "darwin" {
        return Vec::new();
    }
    helpers::home_dir(env)
        .map(|h| vec![h.join("Library").join("HTTPStorages").join(HARK_COOKIE_FILE)])
        .unwrap_or_default()
}

/// One WebKit cookie.
#[derive(Debug, Clone, PartialEq)]
pub struct BinaryCookie {
    pub domain: String,
    pub name: String,
    pub path: String,
    pub value: String,
}

fn unreadable() -> ProbeError {
    ProbeError::unavailable("Hark cookie store could not be read")
}

fn u32_be(b: &[u8], at: usize) -> Result<usize, ProbeError> {
    b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]) as usize).ok_or_else(unreadable)
}

fn u32_le(b: &[u8], at: usize) -> Result<usize, ProbeError> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize).ok_or_else(unreadable)
}

fn c_string(record: &[u8], offset: usize) -> Result<String, ProbeError> {
    if offset < 32 || offset >= record.len() {
        return Err(unreadable());
    }
    let end = record[offset..].iter().position(|&b| b == 0).ok_or_else(unreadable)?;
    Ok(String::from_utf8_lossy(&record[offset..offset + end]).into_owned())
}

/// `readBinaryCookies`.
pub fn read_binary_cookies(buffer: &[u8]) -> Result<Vec<BinaryCookie>, ProbeError> {
    if buffer.len() < 8 || &buffer[..4] != b"cook" {
        return Err(unreadable());
    }
    let pages = u32_be(buffer, 4)?;
    let header = 8 + pages * 4;
    if pages == 0 || header > buffer.len() {
        return Err(unreadable());
    }
    let mut cookies = Vec::new();
    let mut page_offset = header;
    for index in 0..pages {
        let size = u32_be(buffer, 8 + index * 4)?;
        if size < 8 || page_offset + size > buffer.len() {
            return Err(unreadable());
        }
        let page = &buffer[page_offset..page_offset + size];
        page_offset += size;
        let count = u32_le(page, 4)?;
        if 8 + count * 4 > page.len() {
            return Err(unreadable());
        }
        for i in 0..count {
            let at = u32_le(page, 8 + i * 4)?;
            if at < 8 + count * 4 || at + 32 > page.len() {
                return Err(unreadable());
            }
            let record_size = u32_le(page, at)?;
            if record_size < 32 || at + record_size > page.len() {
                return Err(unreadable());
            }
            let record = &page[at..at + record_size];
            cookies.push(BinaryCookie {
                domain: c_string(record, u32_le(record, 16)?)?,
                name: c_string(record, u32_le(record, 20)?)?,
                path: c_string(record, u32_le(record, 24)?)?,
                value: c_string(record, u32_le(record, 28)?)?,
            });
        }
    }
    Ok(cookies)
}

/// `readHarkDesktopSession`: the session cookie value (or `""`).
pub fn read_hark_desktop_session(candidates: &[PathBuf]) -> Result<String, ProbeError> {
    if candidates.is_empty() {
        return Err(ProbeError::not_configured("Hark desktop session is not supported on this platform"));
    }
    let mut stat_failure = false;
    let file = candidates.iter().find(|c| match std::fs::metadata(c) {
        Ok(m) => m.is_file(),
        Err(e) => {
            stat_failure |= e.kind() != std::io::ErrorKind::NotFound;
            false
        }
    });
    let Some(file) = file else {
        if stat_failure {
            return Err(unreadable());
        }
        return Err(ProbeError::not_configured("Hark desktop app is not signed in"));
    };
    let bytes = std::fs::read(file).map_err(|_| unreadable())?;
    let cookies = read_binary_cookies(&bytes)?;
    Ok(cookies
        .into_iter()
        .find(|c| c.name == HARK_COOKIE_NAME && (c.domain == "hark.com" || c.domain == ".hark.com"))
        .map(|c| c.value)
        .unwrap_or_default())
}

/// `HARK_BARE_SESSION`: `^[A-Za-z0-9]{16,128}\.[A-Za-z0-9+/_-]{16,256}={0,2}$`.
fn bare_session(value: &str) -> bool {
    let Some((id, sig)) = value.split_once('.') else { return false };
    let body = sig.trim_end_matches('=');
    let pad = sig.len() - body.len();
    (16..=128).contains(&id.len())
        && id.bytes().all(|c| c.is_ascii_alphanumeric())
        && (16..=256).contains(&body.len())
        && body.bytes().all(|c| c.is_ascii_alphanumeric() || b"+/_-".contains(&c))
        && pad <= 2
}

fn accept_hark_session_token(token: &str) -> String {
    let value = token.trim();
    if value.is_empty() || has_control(value) || value.contains(';') {
        return String::new();
    }
    let Some(decoded) = decode_uri_component(value) else { return String::new() };
    if has_control(&decoded) || decoded.contains(';') || !bare_session(&decoded) {
        return String::new();
    }
    value.to_string()
}

/// `normalizeHarkSessionToken`.
pub fn normalize_hark_session_token(value: &str) -> String {
    let cleaned = clean_secret(value);
    let raw = strip_cookie_prefix(&cleaned);
    if raw.is_empty() || has_control(raw) {
        return String::new();
    }
    // `(?:^|;)\s*__Secure-hark\.session_token\s*=\s*([^;]+)`, case-insensitive.
    let lower_name = HARK_COOKIE_NAME.to_ascii_lowercase();
    for (i, part) in raw.split(';').enumerate() {
        let part = if i == 0 { part } else { part.trim_start() };
        if part.len() >= lower_name.len()
            && part[..lower_name.len()].eq_ignore_ascii_case(&lower_name)
            && let Some(rest) = part[lower_name.len()..].trim_start().strip_prefix('=')
        {
            let rest = rest.trim_start();
            if !rest.is_empty() {
                return accept_hark_session_token(rest);
            }
        }
    }
    if raw.contains(';') {
        return String::new();
    }
    accept_hark_session_token(raw)
}

/// `harkCookie(env, options)`.
pub fn hark_cookie(env: &Env, setting: &str) -> String {
    if !setting.is_empty() {
        return setting.to_string();
    }
    ["TOKEN_MONITOR_HARK_COOKIE", "HARK_COOKIE"]
        .iter()
        .filter_map(|n| helpers::env_value(env, n))
        .find(|v| !v.is_empty())
        .unwrap_or("")
        .to_string()
}

fn changed() -> ProbeError {
    ProbeError::unavailable("Hark billing summary changed")
}

fn token_window(
    kind: &str,
    label: &str,
    used: Option<&Value>,
    limit: Option<&Value>,
    resets: Option<&Value>,
) -> Result<Option<Value>, ProbeError> {
    let Some(ceiling) = number_or_null(limit).filter(|c| *c > 0.0) else { return Ok(None) };
    let spent = number_or_null(used).filter(|s| *s >= 0.0).ok_or_else(changed)?;
    Ok(Some(json!({
        "kind": kind, "label": label, "used": spent, "limit": ceiling,
        "remaining": (ceiling - spent).max(0.0), "resetsAt": normalize_iso(resets)
    })))
}

fn feature_label(feature: Option<&Value>, period: &str, suffix: &str) -> String {
    let feature = tm_core::limits::util::text(feature);
    let name = if feature == "message" { "Messages".to_string() } else { feature };
    let when = if period == "day" { "Daily" } else { "Monthly" };
    [when, name.as_str(), suffix].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ")
}

/// `windowsFromSummary`: `(planLabel, windows)`.
pub fn windows_from_summary(body: &Value) -> Result<(String, Vec<Value>), ProbeError> {
    let (Some(plan), Some(meters)) =
        (body.get("plan").filter(|p| p.is_object()), body.get("meters").filter(|m| m.is_object()))
    else {
        return Err(changed());
    };
    let unlimited = plan.get("unlimited") == Some(&Value::Bool(true));
    let mut windows = Vec::new();
    if !unlimited {
        let tokens = meters.get("harkTokens").filter(|t| t.is_object()).ok_or_else(changed)?;
        if number_or_null(tokens.get("dailyLimit")).is_none() || number_or_null(tokens.get("poolLimit")).is_none() {
            return Err(changed());
        }
        windows.extend(token_window(
            "daily",
            "Daily",
            tokens.get("dailyUsed"),
            tokens.get("dailyLimit"),
            tokens.get("dailyResetsAt"),
        )?);
        windows.extend(token_window(
            "billing",
            "Monthly",
            tokens.get("poolUsed"),
            tokens.get("poolLimit"),
            tokens.get("poolResetsAt"),
        )?);
        for row in meters.get("perFeature").and_then(Value::as_array).into_iter().flatten() {
            // Instance meters are never allowances.
            if !row.is_object() || row.get("meter").and_then(Value::as_str) == Some("instances") {
                continue;
            }
            let period = row.get("period").and_then(Value::as_str).unwrap_or("");
            if period != "day" && period != "month" {
                continue;
            }
            let kind = if period == "day" { "daily" } else { "billing" };
            let resets = row.get("resetsAt");
            windows.extend(token_window(
                kind,
                &feature_label(row.get("feature"), period, ""),
                row.get("countUsed"),
                row.get("countLimit"),
                resets,
            )?);
            windows.extend(token_window(
                kind,
                &feature_label(row.get("feature"), period, "tokens"),
                row.get("harkUsed"),
                row.get("harkLimit"),
                resets,
            )?);
        }
    }
    let topup = body.get("autoTopup").unwrap_or(&Value::Null);
    if topup.get("enabled") == Some(&Value::Bool(true))
        && let Some(spent) = number_or_null(topup.get("spentThisPeriodMinor")).filter(|s| *s > 0.0)
    {
        windows.push(json!({ "kind": "billing", "metric": "spend", "label": "Top-up", "used": spent / 100.0, "currency": "USD", "showMeter": false }));
    }
    let named = plan.get("name").and_then(Value::as_str).map(str::trim).unwrap_or("");
    let label = match plan.get("id").and_then(Value::as_str) {
        Some("free") => "Hark Pro",
        Some("pro") => "Hark Pro 2",
        Some("scale") => "Hark Pro 3",
        Some("pro4") => "Hark Pro 4",
        _ => named,
    };
    Ok((label.to_string(), windows))
}

/// `fetchHarkLimits`, with the desktop reader injected. Returns the row plus
/// retirements of previous identities after a healthy read.
pub fn fetch_hark_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    read_desktop: &dyn Fn() -> Result<String, ProbeError>,
) -> Result<Vec<Value>, ProbeError> {
    let supplied = hark_cookie(&ctx.env, &raw_setting(&options.settings, "harkCookie"));
    let lane = ctx
        .fetch_deps
        .get("accountSource")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| if supplied.is_empty() { "local".into() } else { "web".into() });
    if ctx.slot.as_ref().is_some_and(|s| s.values.is_some()) && supplied.is_empty() {
        return Ok(vec![status_row("hark", LimitStatus::NotConfigured, json!({ "source": lane }))]);
    }
    let mut base = json!({ "source": lane, "sourceDetail": if lane == "web" { "managed" } else { "app" } });
    let token = if !supplied.is_empty() {
        let token = normalize_hark_session_token(&supplied);
        if token.is_empty() {
            return Ok(vec![status_row("hark", LimitStatus::Unauthorized, base)]);
        }
        token
    } else {
        let raw = match read_desktop() {
            Ok(raw) => raw,
            Err(e) => return Ok(vec![status_row("hark", e.provider_status(), base)]),
        };
        let token = normalize_hark_session_token(&raw);
        if token.is_empty() {
            return Ok(vec![status_row("hark", LimitStatus::NotConfigured, base)]);
        }
        token
    };
    let account_key = hash_key(&["hark", &decode_uri_component(&token).unwrap_or_else(|| token.clone())]);
    merge(&mut base, json!({ "accountKey": account_key }));
    let request = Request::get(HARK_SUMMARY_URL)
        .header("Accept", "application/json")
        .header("Cookie", format!("{HARK_COOKIE_NAME}={token}"))
        .header("User-Agent", BROWSER_USER_AGENT)
        .error_on_redirect();
    let result = ctx.http.send(request).and_then(|response| {
        if !response.ok() {
            return Err(ProbeError::new(
                status_for_http(response.status),
                format!("Hark billing summary returned {}", response.status),
            )
            .with_http_status(response.status));
        }
        windows_from_summary(&response.json()?)
    });
    let row = match result {
        Ok((plan, windows)) => {
            merge(&mut base, json!({ "planLabel": plan, "windows": windows }));
            status_row("hark", LimitStatus::Ok, base)
        }
        Err(e) if e.is_abort() => return Err(e),
        Err(e) => status_row("hark", e.provider_status(), base),
    };
    let mut rows = vec![row];
    // Hark exposes one selected session; retire the previous identities.
    if rows[0]["status"] == "ok" {
        for prev in options
            .previous_limits
            .iter()
            .filter(|r| r.provider == "hark" && !r.account_key.is_empty() && r.account_key != account_key)
        {
            rows.push(json!({ "provider": "hark", "accountKey": prev.account_key, "removed": true }));
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;

    const SESSION: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bbbbbbbbbbbbbbbbbbbbbb+/=";
    const ENCODED: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.bbbbbbbbbbbbbbbbbbbbbb%2B%2F%3D";

    fn free() -> Value {
        json!({
            "plan": { "id": "free", "name": "Hark Pro", "source": "default", "unlimited": false },
            "meters": { "harkTokens": { "dailyUsed": 136379, "dailyLimit": 8000000, "dailyResetsAt": "2026-11-10T09:31:57Z",
                "poolUsed": 136379, "poolLimit": 40000000, "poolResetsAt": "2026-12-09T09:28:49Z" }, "perFeature": [] },
            "autoTopup": { "enabled": false, "spentThisPeriodMinor": 0 }
        })
    }
    fn record(name: &str, value: &str, domain: &str) -> Vec<u8> {
        let path = "/";
        let url_off = 48;
        let name_off = url_off + domain.len() + 1;
        let path_off = name_off + name.len() + 1;
        let value_off = path_off + path.len() + 1;
        let end = value_off + value.len() + 1;
        let mut r = vec![0u8; end];
        for (at, v) in [(0, end), (16, url_off), (20, name_off), (24, path_off), (28, value_off)] {
            r[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes());
        }
        for (at, s) in [(url_off, domain), (name_off, name), (path_off, path), (value_off, value)] {
            r[at..at + s.len()].copy_from_slice(s.as_bytes());
        }
        r
    }
    fn cookie_file(records: &[(&str, &str, &str)]) -> Vec<u8> {
        let encoded: Vec<Vec<u8>> = records.iter().map(|(n, v, d)| record(n, v, d)).collect();
        let table = 8 + encoded.len() * 4;
        let mut page = vec![0u8; table];
        page[0..4].copy_from_slice(&0x100u32.to_be_bytes());
        page[4..8].copy_from_slice(&(encoded.len() as u32).to_le_bytes());
        let mut cursor = table;
        for (i, r) in encoded.iter().enumerate() {
            page[8 + i * 4..12 + i * 4].copy_from_slice(&(cursor as u32).to_le_bytes());
            cursor += r.len();
        }
        for r in &encoded {
            page.extend_from_slice(r);
        }
        let mut file = b"cook".to_vec();
        file.extend_from_slice(&1u32.to_be_bytes());
        file.extend_from_slice(&(page.len() as u32).to_be_bytes());
        file.extend(page);
        file
    }

    #[test]
    fn summaries() {
        let (plan, w) = windows_from_summary(&free()).unwrap();
        assert_eq!(plan, "Hark Pro");
        assert_eq!(
            w.iter().map(|w| (w["kind"].as_str().unwrap(), w["used"].as_f64().unwrap())).collect::<Vec<_>>(),
            vec![("daily", 136379.0), ("billing", 136379.0)]
        );
        let mut uncapped = free();
        uncapped["meters"]["harkTokens"]["dailyLimit"] = json!(0);
        uncapped["meters"]["harkTokens"]["poolLimit"] = json!(0);
        assert!(windows_from_summary(&uncapped).unwrap().1.is_empty());
        let unlimited =
            json!({ "plan": { "id": "pro", "name": "hark pro²", "unlimited": true }, "meters": { "harkTokens": {} } });
        assert_eq!(windows_from_summary(&unlimited).unwrap(), ("Hark Pro 2".to_string(), vec![]));
        let paid = json!({ "plan": { "id": "scale", "unlimited": false }, "meters": {
            "harkTokens": { "dailyUsed": 1, "dailyLimit": 16, "poolUsed": 2, "poolLimit": 80 },
            "perFeature": [{ "feature": "message", "period": "month", "countUsed": 3, "countLimit": 10, "harkUsed": 4, "harkLimit": 20 },
                { "feature": "browser_session", "meter": "instances", "period": "day", "countUsed": 1, "countLimit": 2 },
                { "feature": "message", "period": "week", "countUsed": 1, "countLimit": 2 }] },
            "autoTopup": { "enabled": true, "spentThisPeriodMinor": 250 } });
        let labels: Vec<String> =
            windows_from_summary(&paid).unwrap().1.iter().map(|w| w["label"].as_str().unwrap().to_string()).collect();
        assert_eq!(labels, ["Daily", "Monthly", "Monthly Messages", "Monthly Messages tokens", "Top-up"]);
        for tokens in
            [Value::Null, json!({}), json!({ "dailyUsed": "oops", "dailyLimit": 8, "poolLimit": 8, "poolUsed": 1 })]
        {
            let mut body = free();
            body["meters"] = json!({ "harkTokens": tokens });
            assert!(windows_from_summary(&body).is_err());
        }
    }

    #[test]
    fn tokens_and_binary_cookies() {
        assert_eq!(normalize_hark_session_token(&format!("__Secure-hark.session_token={ENCODED}")), ENCODED);
        assert_eq!(normalize_hark_session_token(SESSION), SESSION);
        assert_eq!(normalize_hark_session_token(&format!("other={SESSION}")), "");
        let file = cookie_file(&[("_ga", "ignored", ".hark.com"), (HARK_COOKIE_NAME, ENCODED, ".hark.com")]);
        let cookies = read_binary_cookies(&file).unwrap();
        assert_eq!(cookies[1].value, ENCODED);
        assert!(read_binary_cookies(b"nope").is_err());
        let dir = std::env::temp_dir().join(format!("tm-hark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cookies.binarycookies");
        std::fs::write(&path, &file).unwrap();
        assert_eq!(read_hark_desktop_session(std::slice::from_ref(&path)).unwrap(), ENCODED);
        let p = HarkLimits::with_candidates(vec![path.clone()]);
        let found = p.discovered_accounts(&Env::new(), &ProbeContext::offline(Arc::new(Env::new()))).unwrap();
        assert_eq!(found[0].account_key, hash_key(&["hark", SESSION]));
        assert_eq!(found[0].account_key_aliases, vec![hash_key(&["hark", ENCODED])]);
        std::fs::write(&path, cookie_file(&[("other", SESSION, ".hark.com")])).unwrap();
        assert_eq!(read_hark_desktop_session(std::slice::from_ref(&path)).unwrap(), "");
        assert_eq!(read_hark_desktop_session(&[]).unwrap_err().provider_status(), LimitStatus::NotConfigured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn run(
        o: &ProbeOptions,
        f: &Arc<FixtureTransport>,
        desktop: &dyn Fn() -> Result<String, ProbeError>,
    ) -> Vec<Value> {
        fetch_hark_limits(o, &ProbeContext::for_test(Env::new(), f.clone()), desktop).unwrap()
    }
    fn options(cookie: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        o.settings.insert("harkCookie".into(), json!(cookie));
        o
    }

    #[test]
    fn fetch_lanes() {
        let never = || -> Result<String, ProbeError> { panic!("must not read desktop") };
        assert_eq!(run(&options("not a session"), &FixtureTransport::new(), &never)[0]["status"], "unauthorized");
        let mut keys = Vec::new();
        for token in [ENCODED, SESSION] {
            let f = FixtureTransport::new();
            f.respond_json(HARK_SUMMARY_URL, 200, &free());
            let row = normalize_limit_provider(&run(&options(token), &f, &never)[0]).unwrap();
            assert_eq!((row.status, row.source.as_str()), (LimitStatus::Ok, "web"));
            assert!(
                f.requests.lock().unwrap()[0]
                    .headers
                    .contains(&("Cookie".into(), format!("{HARK_COOKIE_NAME}={token}")))
            );
            keys.push(row.account_key);
        }
        assert_eq!(keys[0], keys[1]);
        let f = FixtureTransport::new();
        f.respond_json(HARK_SUMMARY_URL, 200, &free());
        let desktop = || Ok(ENCODED.to_string());
        let o = ProbeOptions {
            previous_limits: vec![
                normalize_limit_provider(&json!({ "provider": "hark", "accountKey": "old", "status": "ok" })).unwrap(),
            ],
            ..Default::default()
        };
        let rows = run(&o, &f, &desktop);
        assert_eq!(rows[0]["source"], "local");
        assert_eq!(rows[1], json!({ "provider": "hark", "accountKey": "old", "removed": true }));
        for (fail, expected) in [
            (Err(ProbeError::not_configured("x")), "notConfigured"),
            (Err(ProbeError::unavailable("x")), "unavailable"),
            (Ok(String::new()), "notConfigured"),
        ] {
            let f = FixtureTransport::new();
            let r = fail.clone();
            assert_eq!(run(&ProbeOptions::default(), &f, &move || r.clone())[0]["status"], expected);
            assert!(f.requests.lock().unwrap().is_empty());
        }
        for (status, expected) in [(401, "unauthorized"), (403, "unauthorized"), (500, "unavailable")] {
            let f = FixtureTransport::new();
            f.respond(HARK_SUMMARY_URL, Ok(Response::new(status, Vec::new(), Vec::new())));
            let rows = run(&options(SESSION), &f, &never);
            assert_eq!((rows[0]["status"].as_str(), rows.len()), (Some(expected), 1));
        }
        assert!(declaration().validate().is_ok());
    }
}
