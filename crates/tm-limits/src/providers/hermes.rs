//! Hermes Agent limits (upstream `src/shared/providers/hermes/{account,limits,profiles}.js`).
//!
//! Ported: the Nous Portal login Hermes stores in `<HERMES_HOME>/auth.json`
//! (profile homes, the native root, the pre-`providers` layout, the OAuth
//! credential pool, the shared `nous_auth.json` copy with Hermes's
//! same-account/later-issued adoption rule), all read-only. Only the access
//! token Hermes minted is sent, only to the production Portal; an expiring
//! token waits for Hermes (refresh tokens are single-use, never spent here).
//! The `/api/oauth/account` mapping (usage-window gauges, monthly credits,
//! top-up balance), the rotation-stable account key and the retirement of
//! previously read accounts.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms};

use super::codex::decode_jwt_payload;
use super::group_b_util::{abort_or, finite, iso_ms, read_text_file, retire_previous, status_row};
use super::helpers::{home_dir, plan_label_from_parts, platform};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountSource, SourceKind, SourceRelation};
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const HERMES_PORTAL_URL: &str = "https://portal.nousresearch.com";
const HERMES_FETCH_TIMEOUT_MS: u64 = 12_000;
const HERMES_AUTH_FILE_MAX_BYTES: u64 = 1024 * 1024;
const HERMES_TOKEN_EXPIRY_SKEW_MS: i64 = 60_000;
const BP_FULL: f64 = 10_000.0;
const RESET_MAX_AHEAD_MS: f64 = 366.0 * 86_400_000.0;

/// The Hermes provider.
#[derive(Default)]
pub struct HermesLimits;

impl HermesLimits {
    pub fn new() -> Self {
        HermesLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        AccountDeclaration::new(
            "hermes",
            vec![AccountSource {
                id: "oauth",
                kind: SourceKind::OAuth,
                relation: SourceRelation::Single,
                products: &["hermes"],
            }],
        )
    })
}

impl LimitsProvider for HermesLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_hermes_limits(options, ctx, now_ms(), platform())
    }
}

// ---------------------------------------------------------------------------
// Credential
// ---------------------------------------------------------------------------

fn nonblank(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(s)) => s.trim().to_string(),
        _ => String::new(),
    }
}

fn token_expiry_ms(state: &Value, token: &str) -> Option<f64> {
    if let Some(ms) = parse_iso_ms(&nonblank(state.get("expires_at"))) {
        return Some(ms as f64);
    }
    finite(decode_jwt_payload(token).get("exp")).map(|e| e * 1000.0)
}

/// `hermesPortalUrl`: only the production Portal origin.
pub fn hermes_portal_url(value: &str) -> &'static str {
    let _ = value;
    // Any parseable URL that is exactly the production origin resolves to it;
    // every other value falls back to it as well.
    HERMES_PORTAL_URL
}

fn select_pool_entry(entries: Option<&Value>) -> Option<Value> {
    let entries = entries?.as_array()?;
    let expiry = |v: Option<&Value>| parse_iso_ms(&nonblank(v)).map(|ms| ms as f64).unwrap_or(0.0);
    let mut best: Option<(&Value, [f64; 3])> = None;
    for entry in entries {
        if !entry.is_object() || nonblank(entry.get("access_token")).is_empty() {
            continue;
        }
        let auth_type = entry.get("auth_type").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
        if !auth_type.starts_with("oauth") && nonblank(entry.get("refresh_token")).is_empty() {
            continue;
        }
        let priority = entry.get("priority").and_then(Value::as_f64).filter(|v| v.is_finite()).unwrap_or(0.0);
        let key = [expiry(entry.get("agent_key_expires_at")), expiry(entry.get("expires_at")), -priority];
        let better = match &best {
            None => true,
            Some((_, b)) => key[0] > b[0] || (key[0] == b[0] && (key[1] > b[1] || (key[1] == b[1] && key[2] > b[2]))),
        };
        if better {
            best = Some((entry, key));
        }
    }
    best.map(|(e, _)| e.clone())
}

fn is_nous_login(state: Option<&Value>) -> bool {
    state.is_some_and(|s| {
        s.is_object()
            && (!nonblank(s.get("access_token")).is_empty() || s.get("auth_method") == Some(&json!("anonymous")))
    })
}

fn nous_state_from_store(store: Option<&Value>) -> Option<Value> {
    let store = store.filter(|s| s.is_object())?;
    let provider_state = store.get("providers").filter(|p| p.is_object()).and_then(|p| p.get("nous"));
    if is_nous_login(provider_state) {
        return provider_state.cloned();
    }
    let legacy = store.get("systems").filter(|p| p.is_object()).and_then(|p| p.get("nous_portal"));
    if is_nous_login(legacy) {
        return legacy.cloned();
    }
    select_pool_entry(store.get("credential_pool").filter(|p| p.is_object()).and_then(|p| p.get("nous")))
}

fn expand_user_home(value: &str, user_home: &Path) -> String {
    if value == "~" {
        return user_home.display().to_string();
    }
    if let Some(rest) = value.strip_prefix("~/").or_else(|| value.strip_prefix("~\\")) {
        return user_home.join(rest).display().to_string();
    }
    value.to_string()
}

/// `resolveHermesHome` (`profiles.js`).
pub fn resolve_hermes_home(env: &Env, user_home: &Path, platform: &str) -> PathBuf {
    let from_env = env.get("HERMES_HOME").map(|v| v.trim()).unwrap_or("");
    if !from_env.is_empty() {
        return PathBuf::from(from_env);
    }
    let dot_hermes = user_home.join(".hermes");
    if dot_hermes.join("state.db").exists() {
        return dot_hermes;
    }
    if platform == "win32" {
        let local =
            env.get("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| user_home.join("AppData").join("Local"));
        let native = local.join("hermes");
        if native.join("state.db").exists() {
            return native;
        }
    }
    dot_hermes
}

fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn hermes_root_of(home: &Path, native_home: &Path) -> PathBuf {
    if resolved(home).starts_with(resolved(native_home)) {
        return native_home.to_path_buf();
    }
    let parent = home.parent();
    if parent.and_then(Path::file_name).is_some_and(|n| n == "profiles") {
        return parent.and_then(Path::parent).map(Path::to_path_buf).unwrap_or_else(|| home.to_path_buf());
    }
    home.to_path_buf()
}

struct AuthHomes {
    homes: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    user_home: PathBuf,
}

fn unique_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for p in paths {
        if !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn hermes_auth_homes(env: &Env, user_home: &Path, platform: &str) -> AuthHomes {
    let native_home = if platform == "win32" {
        env.get("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| user_home.join("AppData").join("Local"))
            .join("hermes")
    } else {
        user_home.join(".hermes")
    };
    let configured = expand_user_home(env.get("HERMES_HOME").map(|v| v.trim()).unwrap_or(""), user_home);
    let mut with_home = env.clone();
    with_home.insert("HERMES_HOME".into(), configured.clone());
    let home = resolve_hermes_home(&with_home, user_home, platform);
    if !configured.is_empty() {
        let root = hermes_root_of(&home, &native_home);
        return AuthHomes {
            homes: unique_paths(vec![home, root.clone()]),
            roots: vec![root],
            user_home: user_home.to_path_buf(),
        };
    }
    let homes = unique_paths(if platform == "win32" { vec![native_home, home] } else { vec![home] });
    AuthHomes { roots: homes.clone(), homes, user_home: user_home.to_path_buf() }
}

/// `readAuthJson`: `Ok(None)` when the file does not exist.
fn read_auth_json(file: &Path) -> Result<Option<Value>, ProbeError> {
    let Some(source) = read_text_file(file, "Hermes auth file", HERMES_AUTH_FILE_MAX_BYTES)? else { return Ok(None) };
    serde_json::from_str(&source).map(Some).map_err(|_| ProbeError::unavailable("Hermes auth file is not valid JSON"))
}

fn account_subject(state: &Value) -> String {
    if state.get("auth_method") == Some(&json!("anonymous")) {
        return String::new();
    }
    nonblank(decode_jwt_payload(&nonblank(state.get("access_token"))).get("sub"))
}

fn issue_order(a: &Value, b: &Value) -> Option<i32> {
    let iat = |s: &Value| finite(decode_jwt_payload(&nonblank(s.get("access_token"))).get("iat"));
    let obtained = |s: &Value| parse_iso_ms(&nonblank(s.get("obtained_at"))).map(|ms| ms as f64 / 1000.0);
    for stamp in [iat as fn(&Value) -> Option<f64>, obtained] {
        if let (Some(l), Some(r)) = (stamp(a), stamp(b))
            && l != r
        {
            return Some(if l > r { 1 } else { -1 });
        }
    }
    None
}

fn read_shared_nous_state(homes: &AuthHomes, env: &Env) -> Option<Value> {
    let override_dir = env.get("HERMES_SHARED_AUTH_DIR").map(|v| v.trim()).unwrap_or("");
    let dirs: Vec<PathBuf> = if override_dir.is_empty() {
        homes.roots.iter().map(|r| r.join("shared")).collect()
    } else {
        vec![PathBuf::from(expand_user_home(override_dir, &homes.user_home))]
    };
    for dir in dirs {
        if let Ok(Some(shared)) = read_auth_json(&dir.join("nous_auth.json"))
            && shared.is_object()
            && !nonblank(shared.get("access_token")).is_empty()
            && shared.get("auth_method") != Some(&json!("anonymous"))
        {
            return Some(shared);
        }
    }
    None
}

fn preferred_nous_state(own: Option<Value>, shared: Option<Value>) -> Option<Value> {
    let Some(shared) = shared else { return own };
    let Some(own) = own else { return Some(shared) };
    if own.get("auth_method") == Some(&json!("anonymous")) {
        return Some(own);
    }
    let subject = account_subject(&own);
    if subject.is_empty() {
        return Some(own);
    }
    let renewal = shared.get("renewal").filter(|r| r.is_object());
    let candidate = match renewal {
        Some(r) if account_subject(r) == subject => r.clone(),
        _ => shared,
    };
    if account_subject(&candidate) == subject && issue_order(&candidate, &own) == Some(1) {
        Some(candidate)
    } else {
        Some(own)
    }
}

/// The stored login: `Ok(token)` or the status there is to report.
pub enum HermesCredential {
    Token { token: String, portal_url: &'static str },
    Status(&'static str),
}

/// `readHermesCredential`.
pub fn read_hermes_credential(env: &Env, now: i64, platform: &str) -> Result<HermesCredential, ProbeError> {
    let user_home = home_dir(env).unwrap_or_default();
    let locations = hermes_auth_homes(env, &user_home, platform);
    let mut own = None;
    for home in &locations.homes {
        own = nous_state_from_store(read_auth_json(&home.join("auth.json"))?.as_ref());
        if own.is_some() {
            break;
        }
    }
    let state = preferred_nous_state(own, read_shared_nous_state(&locations, env));
    let Some(state) = state.filter(|s| s.get("auth_method") != Some(&json!("anonymous"))) else {
        return Ok(HermesCredential::Status("notConfigured"));
    };
    let token = nonblank(state.get("access_token"));
    if let Some(expires) = token_expiry_ms(&state, &token)
        && expires - HERMES_TOKEN_EXPIRY_SKEW_MS as f64 <= now as f64
    {
        return Ok(HermesCredential::Status("unauthorized"));
    }
    Ok(HermesCredential::Token { token, portal_url: hermes_portal_url(&nonblank(state.get("portal_base_url"))) })
}

// ---------------------------------------------------------------------------
// Mapping
// ---------------------------------------------------------------------------

fn gauge_window(id: &str) -> Option<(&'static str, &'static str, Option<u64>)> {
    Some(match id {
        "day" => ("daily", "Daily", Some(24 * 60)),
        "week" => ("weekly", "Weekly", Some(7 * 24 * 60)),
        "month" => ("billing", "Monthly", None),
        "top_tier" => ("billing", "Large models", None),
        _ => return None,
    })
}

fn integer(value: Option<&Value>) -> Option<f64> {
    finite(value).filter(|v| v.fract() == 0.0)
}

/// `parseHermesGauges(gauges, nowMs)`.
pub fn parse_hermes_gauges(gauges: Option<&Value>, now: i64) -> Vec<Value> {
    let Some(gauges) = gauges.and_then(Value::as_array) else { return Vec::new() };
    let mut seen: Vec<String> = Vec::new();
    let mut windows = Vec::new();
    let mut has_all_scope = false;
    for gauge in gauges.iter().filter(|g| g.is_object()) {
        let id = gauge.get("id").and_then(Value::as_str).unwrap_or("");
        let scope = gauge.get("scope").and_then(Value::as_str).unwrap_or("");
        if id.is_empty() || seen.iter().any(|s| s == id) || (scope != "all" && scope != "top_tier") {
            continue;
        }
        let Some(used_bp) = integer(gauge.get("used_bp")).filter(|v| (0.0..=BP_FULL).contains(v)) else { continue };
        seen.push(id.to_string());
        if scope == "all" {
            has_all_scope = true;
        }
        let known = gauge_window(id);
        let resets_at = integer(gauge.get("resets_at_ms"))
            .filter(|v| *v > 0.0 && *v <= now as f64 + RESET_MAX_AHEAD_MS)
            .and_then(iso_ms);
        let label = match known {
            Some((_, l, _)) => l.to_string(),
            None => {
                let l = nonblank(gauge.get("label"));
                if l.is_empty() { id.to_string() } else { l }
            }
        };
        let mut w = json!({
            "kind": known.map(|k| k.0).unwrap_or("billing"),
            "label": label,
            "limitId": format!("hermes-{id}"),
            "usedPercent": used_bp / BP_FULL * 100.0,
        });
        if let Some(m) = known.and_then(|k| k.2) {
            w["windowMinutes"] = json!(m);
        }
        if let Some(r) = resets_at {
            w["resetsAt"] = json!(r);
        }
        windows.push(w);
    }
    if has_all_scope { windows } else { Vec::new() }
}

fn credits_window(amount: f64, label: &str) -> Value {
    json!({ "kind": "billing", "metric": "credits", "label": label, "limitId": "hermes-credits",
        "remaining": amount, "currency": "USD", "showMeter": false })
}

/// `parseHermesAccount(body, nowMs)`: the row's account fields.
pub fn parse_hermes_account(body: &Value, now: i64) -> Result<Value, ProbeError> {
    if !body.is_object() || body.get("error").is_some_and(Value::is_string) {
        return Err(ProbeError::unavailable("Nous Portal reported an account error"));
    }
    let empty = json!({});
    let subscription = body.get("subscription").filter(|v| v.is_object()).unwrap_or(&empty);
    let access = body.get("paid_service_access").filter(|v| v.is_object()).unwrap_or(&empty);
    let renews_at = nonblank(subscription.get("current_period_end"));
    let gauges =
        parse_hermes_gauges(body.get("usage_window").filter(|v| v.is_object()).and_then(|u| u.get("gauges")), now);
    let purchased =
        finite(access.get("purchased_credits_remaining")).or_else(|| finite(body.get("purchased_credits_remaining")));
    let mut windows = Vec::new();
    if !gauges.is_empty() {
        windows.extend(gauges);
        if let Some(p) = purchased {
            windows.push(credits_window(p, "Top-up credits"));
        }
    } else {
        let grant = finite(subscription.get("monthly_credits"));
        let remaining = finite(subscription.get("credits_remaining"));
        if let (Some(g), Some(r)) = (grant, remaining)
            && g > 0.0
            && r <= g
        {
            let mut w = json!({ "kind": "billing", "label": "Monthly credits", "limitId": "hermes-monthly-credits",
                "used": g - r, "limit": g, "remaining": r, "currency": "USD" });
            if !renews_at.is_empty() {
                w["resetsAt"] = json!(renews_at);
            }
            windows.push(w);
        }
        if let Some(usable) = finite(access.get("total_usable_credits")).or(purchased) {
            windows.push(credits_window(usable, "Credits"));
        }
    }
    let plan = plan_label_from_parts(&[&nonblank(subscription.get("plan"))]);
    Ok(json!({
        "windows": windows,
        "planLabel": plan,
        "accountLabel": plan,
        "accountEmail": nonblank(body.get("user").filter(|v| v.is_object()).and_then(|u| u.get("email"))),
        "accountName": nonblank(body.get("organisation").filter(|v| v.is_object()).and_then(|o| o.get("name"))),
    }))
}

fn hermes_account_key(token: &str, body: &Value) -> String {
    let claims = decode_jwt_payload(token);
    let user = nonblank(claims.get("sub"));
    let mut org = nonblank(claims.get("org_id"));
    if org.is_empty() {
        org = nonblank(body.get("organisation").filter(|v| v.is_object()).and_then(|o| o.get("id")));
    }
    if !user.is_empty() {
        return hash_key(&["hermes", &user, &org]);
    }
    let email = nonblank(body.get("user").filter(|v| v.is_object()).and_then(|u| u.get("email"))).to_lowercase();
    if email.is_empty() { String::new() } else { hash_key(&["hermes", "email", &email, &org]) }
}

/// `fetchHermesLimits(options, deps)`.
pub fn fetch_hermes_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    platform: &str,
) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_ms(now as f64).unwrap_or_default();
    let read = || -> Result<Vec<Value>, ProbeError> {
        let (token, portal_url) = match read_hermes_credential(&ctx.env, now, platform)? {
            HermesCredential::Status(status) => return Ok(vec![status_row("hermes", "oauth", status, &updated_at)]),
            HermesCredential::Token { token, portal_url } => (token, portal_url),
        };
        let request = Request::get(format!("{portal_url}/api/oauth/account"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Accept", "application/json")
            .timeout_ms(HERMES_FETCH_TIMEOUT_MS)
            .manual_redirect();
        let response = ctx.http.send(request)?;
        if !response.ok() {
            return Err(ProbeError::new(
                status_for_http(response.status),
                format!("Nous Portal returned {}", response.status),
            )
            .with_http_status(response.status));
        }
        let body = response.json()?;
        let mut row = parse_hermes_account(&body, now)?;
        let healthy = row["windows"].as_array().is_some_and(|w| !w.is_empty());
        let account_key = hermes_account_key(&token, &body);
        row["provider"] = json!("hermes");
        row["source"] = json!("oauth");
        row["updatedAt"] = json!(updated_at);
        row["accountKey"] = json!(account_key);
        row["status"] = json!(if healthy { "ok" } else { "unavailable" });
        if !healthy {
            return Ok(vec![row]);
        }
        // One login at a time: a healthy reading retires the signed-out
        // placeholder and any account this device read before.
        let mut rows = vec![row, json!({ "provider": "hermes", "removed": true })];
        rows.extend(retire_previous("hermes", &options.previous_limits, &[&account_key]));
        Ok(rows)
    };
    match read() {
        Ok(rows) => Ok(rows),
        Err(error) => {
            let error = abort_or(error, ctx)?;
            Ok(vec![status_row("hermes", "oauth", error.provider_status().as_str(), &updated_at)])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    const HOUR: i64 = 3_600_000;

    fn now() -> i64 {
        parse_iso_ms("2026-12-17T08:00:00.000Z").unwrap()
    }

    fn b64url(bytes: &[u8]) -> String {
        const T: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in bytes.chunks(3) {
            let n = (u32::from(chunk[0]) << 16)
                | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
                | u32::from(*chunk.get(2).unwrap_or(&0));
            for i in 0..chunk.len() + 1 {
                out.push(T[((n >> (18 - 6 * i)) & 63) as usize] as char);
            }
        }
        out
    }

    fn jwt(claims: Value) -> String {
        format!("{}.{}.sig", b64url(br#"{"alg":"none"}"#), b64url(claims.to_string().as_bytes()))
    }

    fn token() -> String {
        jwt(json!({ "sub": "user-1", "org_id": "org-1", "exp": (now() + HOUR) / 1000 }))
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-hermes-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn nous_state(extra: Value) -> Value {
        let mut state = json!({
            "access_token": token(), "refresh_token": "refresh-must-stay-unused",
            "expires_at": iso_ms((now() + HOUR) as f64), "portal_base_url": HERMES_PORTAL_URL
        });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                state.as_object_mut().unwrap().remove(k);
            } else {
                state[k] = v.clone();
            }
        }
        state
    }

    fn store(extra: Value) -> Value {
        json!({ "version": 1, "providers": { "nous": nous_state(extra) } })
    }

    fn window_account() -> Value {
        let n = now();
        json!({
            "user": { "email": "Dev@Example.com" },
            "organisation": { "id": "org-1", "name": "Dev Org" },
            "subscription": { "plan": "Ultra", "monthly_credits": 0, "credits_remaining": 0, "current_period_end": "2027-01-01T00:00:00Z" },
            "paid_service_access": { "purchased_credits_remaining": 12.5, "total_usable_credits": 12.5 },
            "usage_window": { "gauges": [
                { "id": "day", "scope": "all", "label": "Today", "used_bp": 1250, "resets_at_ms": n + 4 * HOUR },
                { "id": "week", "scope": "all", "label": "This week", "used_bp": 4000, "resets_at_ms": n + 72 * HOUR },
                { "id": "month", "scope": "all", "label": "This month", "used_bp": 10000, "resets_at_ms": n + 300 * HOUR },
                { "id": "top_tier", "scope": "top_tier", "label": "Large models (monthly)", "used_bp": 9000, "resets_at_ms": n + 300 * HOUR }
            ] }
        })
    }

    fn portal(body: Value, status: u16) -> Arc<FixtureTransport> {
        let t = FixtureTransport::new();
        t.respond_json(&format!("{HERMES_PORTAL_URL}/api/oauth/account"), status, &body);
        t
    }

    fn run_in(env: Env, body: Value, status: u16, options: &ProbeOptions) -> (Vec<Value>, Arc<FixtureTransport>) {
        let t = portal(body, status);
        let ctx = ProbeContext::for_test(env, t.clone());
        (fetch_hermes_limits(options, &ctx, now(), "darwin").unwrap(), t)
    }

    fn run(name: &str, auth: Option<Value>, body: Value, status: u16) -> (LimitProvider, Arc<FixtureTransport>) {
        let dir = scratch(name);
        if let Some(a) = auth {
            std::fs::write(dir.join("auth.json"), a.to_string()).unwrap();
        }
        let env: Env = [("HERMES_HOME".to_string(), dir.display().to_string())].into_iter().collect();
        let (rows, t) = run_in(env, body, status, &ProbeOptions::default());
        (normalize_limit_provider(&rows[0]).unwrap(), t)
    }

    fn bearer(t: &FixtureTransport) -> Option<String> {
        t.requests.lock().unwrap().first().and_then(|r| {
            r.headers
                .iter()
                .find(|(k, _)| k == "Authorization")
                .map(|(_, v)| v.trim_start_matches("Bearer ").to_string())
        })
    }

    #[test]
    fn usage_window_plan_reports_allowances_and_top_up() {
        let (row, t) = run("window", Some(store(json!({}))), window_account(), 200);
        assert_eq!(t.requests.lock().unwrap().len(), 1);
        assert_eq!(t.requests.lock().unwrap()[0].url, format!("{HERMES_PORTAL_URL}/api/oauth/account"));
        assert_eq!(t.requests.lock().unwrap()[0].redirect, crate::http::Redirect::Manual);
        assert_eq!(bearer(&t), Some(token()));
        assert_eq!((row.status.as_str(), row.source.as_str(), row.plan_label.as_str()), ("ok", "oauth", "Ultra"));
        assert_eq!(row.account_email, "dev@example.com");
        assert_eq!(row.account_name, "Dev Org");
        assert_eq!(row.account_key, hash_key(&["hermes", "user-1", "org-1"]));
        let w: Vec<(&str, &str, Option<f64>)> =
            row.windows.iter().map(|w| (w.kind.as_str(), w.label.as_str(), w.used_percent)).collect();
        assert_eq!(
            w,
            vec![
                ("daily", "Daily", Some(12.5)),
                ("weekly", "Weekly", Some(40.0)),
                ("billing", "Monthly", Some(100.0)),
                ("billing", "Large models", Some(90.0)),
                ("billing", "Top-up credits", None)
            ]
        );
        assert_eq!(row.windows[0].resets_at, iso_ms((now() + 4 * HOUR) as f64));
        assert_eq!(row.windows[4].remaining, Some(12.5));
    }

    #[test]
    fn key_survives_token_rotation() {
        let rotated =
            jwt(json!({ "sub": "user-1", "org_id": "org-1", "exp": (now() + 2 * HOUR) / 1000, "jti": "next" }));
        let (a, _) = run("rot-a", Some(store(json!({}))), window_account(), 200);
        let (b, _) = run("rot-b", Some(store(json!({ "access_token": rotated }))), window_account(), 200);
        assert_eq!(a.account_key, b.account_key);
    }

    #[test]
    fn monthly_credit_plan() {
        let body = json!({
            "subscription": { "plan": "plus", "monthly_credits": 20, "credits_remaining": 5, "current_period_end": "2027-01-01T00:00:00Z" },
            "paid_service_access": { "purchased_credits_remaining": 3, "total_usable_credits": 8 }
        });
        let (row, _) = run("monthly", Some(store(json!({}))), body, 200);
        assert_eq!((row.status.as_str(), row.plan_label.as_str()), ("ok", "Plus"));
        assert_eq!(row.windows[0].label, "Monthly credits");
        assert_eq!(row.windows[0].used_percent, Some(75.0));
        assert_eq!(row.windows[0].resets_at.as_deref(), Some("2027-01-01T00:00:00.000Z"));
        assert_eq!((row.windows[1].label.as_str(), row.windows[1].remaining), ("Credits", Some(8.0)));
        let (over, _) = run(
            "over",
            Some(store(json!({}))),
            json!({ "subscription": { "monthly_credits": 20, "credits_remaining": 25 }, "paid_service_access": { "total_usable_credits": 25 } }),
            200,
        );
        assert_eq!(over.windows.iter().map(|w| w.label.as_str()).collect::<Vec<_>>(), vec!["Credits"]);
    }

    #[test]
    fn gauges_drop_bad_entries() {
        let n = now();
        let parsed = parse_hermes_gauges(
            Some(&json!([
                { "id": "day", "scope": "all", "used_bp": 500 },
                { "id": "day", "scope": "all", "used_bp": 900 },
                { "id": "week", "scope": "team", "used_bp": 100 },
                { "id": "month", "scope": "all", "used_bp": 10001 },
                { "id": "hour", "scope": "all", "used_bp": 1.5 },
                { "id": "sprint", "scope": "all", "label": "Sprint", "used_bp": 2500, "resets_at_ms": n + 400 * 86_400_000 }
            ])),
            n,
        );
        assert_eq!(
            parsed,
            vec![
                json!({ "kind": "daily", "label": "Daily", "limitId": "hermes-day", "usedPercent": 5.0, "windowMinutes": 1440 }),
                json!({ "kind": "billing", "label": "Sprint", "limitId": "hermes-sprint", "usedPercent": 25.0 })
            ]
        );
        assert!(
            parse_hermes_gauges(Some(&json!([{ "id": "top_tier", "scope": "top_tier", "used_bp": 100 }])), n)
                .is_empty()
        );
    }

    #[test]
    fn bearer_only_goes_to_production_portal() {
        let (row, t) =
            run("evil", Some(store(json!({ "portal_base_url": "https://evil.example.com" }))), window_account(), 200);
        assert_eq!(row.status.as_str(), "ok");
        assert_eq!(t.requests.lock().unwrap()[0].url, format!("{HERMES_PORTAL_URL}/api/oauth/account"));
    }

    #[test]
    fn expiring_tokens_wait_for_hermes() {
        let (row, t) = run(
            "expiring",
            Some(store(json!({ "expires_at": iso_ms((now() + 30_000) as f64) }))),
            window_account(),
            200,
        );
        assert_eq!(row.status.as_str(), "unauthorized");
        assert!(t.requests.lock().unwrap().is_empty());
        let expired = jwt(json!({ "sub": "user-1", "exp": (now() - HOUR) / 1000 }));
        let (row, t) =
            run("jwt-exp", Some(store(json!({ "access_token": expired, "expires_at": null }))), window_account(), 200);
        assert_eq!(row.status.as_str(), "unauthorized");
        assert!(t.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn status_mapping() {
        assert_eq!(
            run("401", Some(store(json!({}))), json!({ "error": "unauthorized" }), 401).0.status.as_str(),
            "unauthorized"
        );
        assert_eq!(run("429", Some(store(json!({}))), json!({}), 429).0.status.as_str(), "sourceRateLimited");
        assert_eq!(
            run("err", Some(store(json!({}))), json!({ "error": "account_lookup_failed" }), 200).0.status.as_str(),
            "unavailable"
        );
        assert_eq!(
            run("free", Some(store(json!({}))), json!({ "subscription": { "plan": "Free" } }), 200).0.status.as_str(),
            "unavailable"
        );
    }

    #[test]
    fn no_login_or_guest_is_not_configured() {
        for (i, auth) in
            [None, Some(json!({ "version": 1, "providers": {} })), Some(store(json!({ "auth_method": "anonymous" })))]
                .into_iter()
                .enumerate()
        {
            let (row, t) = run(&format!("none-{i}"), auth, window_account(), 200);
            assert_eq!(row.status.as_str(), "notConfigured");
            assert!(t.requests.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn credential_pool_entry_stands_in() {
        let pooled = jwt(json!({ "sub": "user-2", "org_id": "org-2", "exp": (now() + HOUR) / 1000 }));
        let older = jwt(json!({ "sub": "user-3", "exp": (now() + HOUR) / 1000 }));
        let auth = json!({ "version": 1, "providers": {}, "credential_pool": { "nous": [
            { "auth_type": "api_key", "access_token": "opaque-key", "agent_key_expires_at": "2027-06-01T00:00:00Z" },
            { "auth_type": "oauth", "access_token": older, "agent_key_expires_at": "2026-12-18T00:00:00Z" },
            { "auth_type": "oauth", "access_token": pooled, "agent_key_expires_at": "2026-12-20T00:00:00Z" }
        ] } });
        let (row, t) = run("pool", Some(auth), window_account(), 200);
        assert_eq!(bearer(&t), Some(pooled));
        assert_eq!(row.account_key, hash_key(&["hermes", "user-2", "org-2"]));
    }

    #[test]
    fn profile_reads_root_login_and_own_login_wins() {
        let root = scratch("profile-root");
        std::fs::write(root.join("auth.json"), store(json!({})).to_string()).unwrap();
        let profile = root.join("profiles").join("work");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("auth.json"), json!({ "version": 1, "providers": {} }).to_string()).unwrap();
        let env: Env = [("HERMES_HOME".to_string(), profile.display().to_string())].into_iter().collect();
        let (rows, t) = run_in(env.clone(), window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "ok");
        assert_eq!(bearer(&t), Some(token()));
        let own = jwt(json!({ "sub": "user-4", "org_id": "org-4", "exp": (now() + HOUR) / 1000 }));
        std::fs::write(profile.join("auth.json"), store(json!({ "access_token": own })).to_string()).unwrap();
        let (_, t) = run_in(env.clone(), window_account(), 200, &ProbeOptions::default());
        assert_eq!(bearer(&t), Some(own));
        std::fs::write(
            profile.join("auth.json"),
            json!({ "version": 1, "providers": { "nous": { "auth_method": "anonymous", "anon_token": "guest-token" } } }).to_string(),
        )
        .unwrap();
        let (rows, t) = run_in(env, window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "notConfigured");
        assert!(t.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn shared_copy_fills_in_and_renews_same_account_only() {
        let issued = |sub: &str, hours: i64| {
            jwt(
                json!({ "sub": sub, "org_id": "org-1", "iat": (now() + hours * HOUR) / 1000, "exp": (now() + (hours + 1) * HOUR) / 1000 }),
            )
        };
        let login = |t: &str, h: i64| json!({ "access_token": t, "refresh_token": "r", "expires_at": iso_ms((now() + h * HOUR) as f64) });
        let stale = issued("user-1", -2);
        let fresh = issued("user-1", 0);
        let other = issued("user-9", 0);
        let mut i = 0;
        let mut bearer_for = |own: Option<Value>, shared: Value| {
            i += 1;
            let root = scratch(&format!("shared-{i}"));
            if let Some(o) = own {
                std::fs::write(root.join("auth.json"), o.to_string()).unwrap();
            }
            std::fs::create_dir_all(root.join("shared")).unwrap();
            std::fs::write(root.join("shared").join("nous_auth.json"), shared.to_string()).unwrap();
            let env: Env = [("HERMES_HOME".to_string(), root.display().to_string())].into_iter().collect();
            let (rows, t) = run_in(env, window_account(), 200, &ProbeOptions::default());
            bearer(&t).unwrap_or_else(|| rows[0]["status"].as_str().unwrap().to_string())
        };
        assert_eq!(bearer_for(Some(json!({ "version": 1, "providers": {} })), login(&fresh, 1)), fresh);
        assert_eq!(bearer_for(Some(json!({ "providers": { "nous": login(&stale, -1) } })), login(&fresh, 1)), fresh);
        let mut with_renewal = login(&other, 1);
        with_renewal["renewal"] = login(&fresh, 1);
        assert_eq!(bearer_for(Some(json!({ "providers": { "nous": login(&stale, -1) } })), with_renewal), fresh);
        assert_eq!(
            bearer_for(Some(json!({ "providers": { "nous": login(&stale, -1) } })), login(&other, 1)),
            "unauthorized"
        );
        assert_eq!(bearer_for(None, json!({ "auth_method": "anonymous", "anon_token": "anon_1" })), "notConfigured");
    }

    #[test]
    fn home_inside_dot_hermes_reads_its_shared_login() {
        let user_home = scratch("nested");
        let work = user_home.join(".hermes").join("work");
        std::fs::create_dir_all(user_home.join(".hermes").join("shared")).unwrap();
        std::fs::create_dir_all(&work).unwrap();
        std::fs::write(
            user_home.join(".hermes").join("shared").join("nous_auth.json"),
            nous_state(json!({})).to_string(),
        )
        .unwrap();
        let env_for = |home: &str| -> Env {
            [("HERMES_HOME".to_string(), home.to_string()), ("HOME".to_string(), user_home.display().to_string())]
                .into_iter()
                .collect()
        };
        let (rows, t) = run_in(env_for(&work.display().to_string()), window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "ok");
        assert_eq!(bearer(&t), Some(token()));
        let dotdot = user_home.join(".hermes").join("..work");
        std::fs::create_dir_all(&dotdot).unwrap();
        let (rows, _) = run_in(env_for(&dotdot.display().to_string()), window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "ok");
        let (rows, _) = run_in(env_for("~/.hermes/work"), window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "ok");
    }

    #[test]
    fn healthy_reading_retires_previous_accounts() {
        let dir = scratch("retire");
        std::fs::write(dir.join("auth.json"), store(json!({})).to_string()).unwrap();
        let current = hash_key(&["hermes", "user-1", "org-1"]);
        let options = ProbeOptions {
            previous_limits: [
                json!({ "provider": "hermes", "status": "notConfigured" }),
                json!({ "provider": "hermes", "accountKey": current, "status": "ok" }),
                json!({ "provider": "hermes", "accountKey": "sha256:old-account", "status": "ok" }),
            ]
            .iter()
            .map(|v| normalize_limit_provider(v).unwrap())
            .collect(),
            ..Default::default()
        };
        let env: Env = [("HERMES_HOME".to_string(), dir.display().to_string())].into_iter().collect();
        let (rows, _) = run_in(env.clone(), window_account(), 200, &options);
        assert_eq!(rows[0]["accountKey"], current);
        assert_eq!(
            rows[1..].to_vec(),
            vec![
                json!({ "provider": "hermes", "removed": true }),
                json!({ "provider": "hermes", "accountKey": "sha256:old-account", "removed": true })
            ]
        );
        let (failed, _) = run_in(env, json!({}), 503, &options);
        assert_eq!(failed.len(), 1);
    }

    #[test]
    fn malformed_auth_file_is_unavailable() {
        let dir = scratch("malformed");
        std::fs::write(dir.join("auth.json"), "{not json").unwrap();
        let env: Env = [("HERMES_HOME".to_string(), dir.display().to_string())].into_iter().collect();
        let (rows, _) = run_in(env, window_account(), 200, &ProbeOptions::default());
        assert_eq!(rows[0]["status"], "unavailable");
        assert!(declaration().validate().is_ok());
    }
}
