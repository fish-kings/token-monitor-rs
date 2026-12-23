//! Cline limits (upstream `src/shared/providers/cline/{account,limits}.js`).
//!
//! Ported: the API key lane (settings `clineApiKey`, then `CLINE_API_KEY` /
//! `CLINEPASS_API_KEY`) and the stored Cline sign-in
//! (`settings/providers.json` under `CLINE_SESSION_DATA_DIR` /
//! `CLINE_DATA_DIR` / `CLINE_DIR` / `~/.cline/data`, `cline` before
//! `cline-pass`, read-only: an expired token is reported `unauthorized`,
//! never refreshed), the ClinePass usage-limits windows with upstream's
//! contract guards, the profile read for a credential without an account
//! id, the best-effort credit balance and month-to-date spend lanes, and
//! the discovered Cline sign-in account.
//! A credential probe (`ctx.credential_probe`, upstream `deps.probe`) never
//! falls back to the stored sign-in.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms};

use super::group_b_util::{
    clamp_percent, clean_secret, clean_secret_str, encode_uri_component, iso_ms, local_ymd, number_or_null,
    read_text_file, to_iso,
};
use super::helpers::{env_value, home_dir};
use crate::Env;
use crate::account_slots::DiscoveredAccount;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::JsonOptions;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const CLINE_API_BASE: &str = "https://api.cline.bot";
pub const USAGE_LIMITS_PATH: &str = "/api/v1/users/me/plan/usage-limits";
pub const USERS_ME_PATH: &str = "/api/v1/users/me";
const WORKOS_TOKEN_PREFIX: &str = "workos:";
const CREDIT_SCALE: f64 = 1_000_000.0;
const SPEND_SCALE: f64 = 100_000_000.0;
const FREE_MODEL_PREFIX: &str = "cline-free/";
const FREE_MODEL_TYPE: &str = "cline-free";
const SESSION_PROVIDER_IDS: [&str; 2] = ["cline", "cline-pass"];
const PROVIDERS_FILE_MAX_BYTES: u64 = 4 * 1024 * 1024;

pub fn balance_path(id: &str) -> String {
    format!("/api/v1/users/{}/balance", encode_uri_component(id))
}

pub fn usages_daily_path(id: &str) -> String {
    format!("/api/v1/users/{}/usages/daily", encode_uri_component(id))
}

/// The Cline provider.
#[derive(Default)]
pub struct ClineLimits;

impl ClineLimits {
    pub fn new() -> Self {
        ClineLimits
    }
}

fn resolve_env_key(env: &Env) -> String {
    cline_api_key(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "cline",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Alternative,
                    products: &["cline"],
                },
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::File,
                    relation: SourceRelation::Alternative,
                    products: &["cline"],
                },
            ],
        );
        decl.fields = vec![AccountField::credential("clineApiKey").resolve(resolve_env_key)];
        decl.form_fields = vec![FormField { key: "clineApiKey", required: true, secret: true }];
        decl.status_credential = Some("clineApiKey");
        decl.account_slots = true;
        decl.discovered_accounts = true;
        decl
    })
}

impl LimitsProvider for ClineLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        Ok(vec![fetch_cline_limits(options, ctx, now_ms())?])
    }

    fn discovered_accounts(&self, env: &Env, _ctx: &ProbeContext) -> Result<Vec<DiscoveredAccount>, ProbeError> {
        discover_account_slots(env)
    }
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

/// `clineProvidersPath(env)`: the first set variable wins, no fallback past it.
pub fn cline_providers_path(env: &Env) -> Option<PathBuf> {
    let explicit = |name: &str| clean_secret_str(env_value(env, name).unwrap_or(""));
    let session_dir = explicit("CLINE_SESSION_DATA_DIR");
    if !session_dir.is_empty() {
        let parent = PathBuf::from(&session_dir).parent().map(PathBuf::from).unwrap_or_default();
        return Some(parent.join("settings").join("providers.json"));
    }
    let data_dir = explicit("CLINE_DATA_DIR");
    if !data_dir.is_empty() {
        return Some(PathBuf::from(data_dir).join("settings").join("providers.json"));
    }
    let cline_dir = explicit("CLINE_DIR");
    if !cline_dir.is_empty() {
        return Some(PathBuf::from(cline_dir).join("data").join("settings").join("providers.json"));
    }
    home_dir(env).map(|h| h.join(".cline").join("data").join("settings").join("providers.json"))
}

/// `formatAccessToken`: the stored `workos:<jwt>` form.
pub fn format_access_token(value: &str) -> String {
    let raw = clean_secret_str(value);
    if raw.is_empty() {
        return String::new();
    }
    if raw.to_lowercase().starts_with(WORKOS_TOKEN_PREFIX) { raw } else { format!("{WORKOS_TOKEN_PREFIX}{raw}") }
}

/// A resolved credential (`{accessToken, accountSeed, accountId, email, source}`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClineCredential {
    pub access_token: String,
    pub account_seed: String,
    pub account_id: String,
    pub email: String,
    pub source: String,
}

impl ClineCredential {
    fn to_value(&self) -> Value {
        json!({ "accessToken": self.access_token, "accountSeed": self.account_seed, "accountId": self.account_id,
            "email": self.email, "source": self.source })
    }

    fn from_value(v: &Value) -> Option<Self> {
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let access_token = s("accessToken");
        (!access_token.is_empty()).then(|| ClineCredential {
            access_token,
            account_seed: s("accountSeed"),
            account_id: s("accountId"),
            email: s("email"),
            source: s("source"),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ClineSession {
    pub access_token: String,
    pub account_id: String,
    pub email: String,
}

/// `parseClineSession(document)`.
pub fn parse_cline_session(document: &Value) -> Result<ClineSession, ProbeError> {
    if !document.is_object() {
        return Err(ProbeError::unauthorized("Cline access token not found"));
    }
    for id in SESSION_PROVIDER_IDS {
        let auth = &document["providers"][id]["settings"]["auth"];
        let access_token = clean_secret(auth.get("accessToken"));
        if access_token.is_empty() {
            continue;
        }
        let user_info = &auth["metadata"]["userInfo"];
        let mut account_id = clean_secret(auth.get("accountId"));
        if account_id.is_empty() {
            account_id = clean_secret(user_info.get("clineUserId"));
        }
        return Ok(ClineSession { access_token, account_id, email: clean_secret(user_info.get("email")) });
    }
    Err(ProbeError::unauthorized("Cline access token not found"))
}

/// `readClineSession(env)`: an unreadable store is `notConfigured`.
pub fn read_cline_session(env: &Env) -> Result<ClineSession, ProbeError> {
    let not_found = || ProbeError::not_configured("Cline providers.json not found");
    let path = cline_providers_path(env).ok_or_else(not_found)?;
    let text =
        read_text_file(&path, "Cline providers.json", PROVIDERS_FILE_MAX_BYTES).ok().flatten().ok_or_else(not_found)?;
    let document: Value = serde_json::from_str(&text).map_err(|_| not_found())?;
    parse_cline_session(&document)
}

/// `clineApiKey(env, options)`.
pub fn cline_api_key(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret_str(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    for name in ["CLINE_API_KEY", "CLINEPASS_API_KEY"] {
        let value = clean_secret_str(env_value(env, name).unwrap_or(""));
        if !value.is_empty() {
            return value;
        }
    }
    String::new()
}

fn session_credential(session: ClineSession) -> ClineCredential {
    ClineCredential {
        access_token: format_access_token(&session.access_token),
        account_seed: session.account_id.clone(),
        account_id: session.account_id,
        email: session.email,
        source: "oauth".into(),
    }
}

/// `resolveClineCredential(options, env)`.
pub fn resolve_cline_credential(explicit: &str, env: &Env) -> Result<ClineCredential, ProbeError> {
    let api_key = cline_api_key(env, explicit);
    if !api_key.is_empty() {
        return Ok(ClineCredential {
            access_token: api_key.clone(),
            account_seed: api_key,
            source: "api".into(),
            ..Default::default()
        });
    }
    Ok(session_credential(read_cline_session(env)?))
}

/// `discoverAccountSlots`: only a missing store means no sign-in.
pub fn discover_account_slots(env: &Env) -> Result<Vec<DiscoveredAccount>, ProbeError> {
    let Some(path) = cline_providers_path(env) else { return Ok(Vec::new()) };
    let text = match read_text_file(&path, "Cline providers.json", PROVIDERS_FILE_MAX_BYTES)? {
        Some(t) => t,
        None => return Ok(Vec::new()),
    };
    let document: Value =
        serde_json::from_str(&text).map_err(|_| ProbeError::unavailable("Cline providers.json could not be read"))?;
    let session = match parse_cline_session(&document) {
        Ok(s) => s,
        Err(e) if e.status == "unauthorized" => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let credential = session_credential(session);
    Ok(vec![DiscoveredAccount {
        values: [("clineApiKey".to_string(), credential.access_token.clone())].into_iter().collect(),
        account_key: if credential.account_seed.is_empty() {
            String::new()
        } else {
            hash_key(&["cline", &credential.account_seed])
        },
        account_email: credential.email.clone(),
        source_name: "Cline".into(),
        fetch_deps: json!({ "clineCredential": credential.to_value() }),
        ..Default::default()
    }])
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn window_kind(t: &str) -> Option<&'static str> {
    Some(match t {
        "five_hour" => "session",
        "weekly" => "weekly",
        "monthly" => "billing",
        _ => return None,
    })
}

fn absent(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(s)) => s.trim().is_empty(),
        _ => false,
    }
}

/// `parseClineLimits(payload)`: `None` when the contract is broken.
pub fn parse_cline_limits(payload: &Value) -> Option<Vec<Value>> {
    if payload.get("success") != Some(&Value::Bool(true)) {
        return None;
    }
    let limits = payload.get("data")?.get("limits")?.as_array()?;
    let mut by_type: Vec<(String, f64, Option<String>)> = Vec::new();
    for raw in limits {
        if !raw.is_object() {
            return None;
        }
        let ty = match raw.get("type") {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(s)) => s.trim().to_lowercase(),
            Some(_) => return None,
        };
        if window_kind(&ty).is_none() {
            continue;
        }
        let raw_percent = raw.get("percentUsed").filter(|v| !v.is_null()).or_else(|| raw.get("percent_used"));
        let Some(used_percent) = number_or_null(raw_percent) else {
            if !absent(raw_percent) {
                return None;
            }
            continue;
        };
        let raw_reset = raw.get("resetsAt").filter(|v| !v.is_null()).or_else(|| raw.get("resets_at"));
        let resets_at = to_iso(raw_reset);
        if resets_at.is_none() && !absent(raw_reset) {
            return None;
        }
        by_type.retain(|(t, _, _)| *t != ty);
        by_type.push((ty, clamp_percent(used_percent), resets_at));
    }
    Some(
        ["five_hour", "weekly", "monthly"]
            .iter()
            .filter_map(|t| by_type.iter().find(|(ty, _, _)| ty == t))
            .map(|(ty, used, reset)| {
                let kind = window_kind(ty).unwrap_or("billing");
                let mut w = json!({ "kind": kind, "usedPercent": used, "resetsAt": reset,
                    "windowMinutes": match kind { "session" => json!(300), "weekly" => json!(10_080), _ => Value::Null } });
                if kind == "billing" {
                    w["label"] = json!("Monthly");
                }
                w
            })
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn get(ctx: &ProbeContext, path: &str, credential: &ClineCredential) -> Result<Value, ProbeError> {
    let auth = format!("Bearer {}", credential.access_token);
    ctx.http.get_json(
        &format!("{CLINE_API_BASE}{path}"),
        &[("Authorization", auth.as_str()), ("Accept", "application/json")],
        &JsonOptions::default(),
    )
}

fn read_credits(ctx: &ProbeContext, id: &str, credential: &ClineCredential) -> Option<Value> {
    let payload = get(ctx, &balance_path(id), credential).ok()?;
    let amount = number_or_null(payload["data"].get("balance"))?;
    if payload["success"] != Value::Bool(true) || amount < 0.0 {
        return None;
    }
    Some(json!({ "kind": "billing", "metric": "credits", "label": "Credits", "currency": "CREDITS",
        "remaining": amount / CREDIT_SCALE, "showMeter": false }))
}

fn is_free_tier_row(item: &Value) -> bool {
    ["aiModelName", "aiModelTypeName"].iter().any(|k| {
        let field = match item.get(*k) {
            Some(Value::String(s)) => s.trim().to_lowercase(),
            _ => String::new(),
        };
        field == FREE_MODEL_TYPE || field.starts_with(FREE_MODEL_PREFIX)
    })
}

/// The month-to-date query (`startDate`/`endDate`, local calendar).
pub fn spend_query(now: i64) -> String {
    let (y, m, d) = local_ymd(now);
    format!("?startDate={y:04}-{m:02}-01&endDate={y:04}-{m:02}-{d:02}")
}

fn read_spend(ctx: &ProbeContext, id: &str, credential: &ClineCredential, now: i64) -> Option<Value> {
    let payload = get(ctx, &format!("{}{}", usages_daily_path(id), spend_query(now)), credential).ok()?;
    let items = payload["data"].get("items")?.as_array()?;
    if payload["success"] != Value::Bool(true) {
        return None;
    }
    let mut used = 0.0;
    for item in items {
        if is_free_tier_row(item) {
            continue;
        }
        if let Some(cost) = number_or_null(item.get("costUsd")).filter(|c| *c > 0.0) {
            used += cost;
        }
    }
    if used > 0.0 {
        used /= SPEND_SCALE;
    }
    (used > 0.0).then(|| {
        json!({ "kind": "billing", "metric": "spend", "label": "Usage credits", "used": used, "limit": null,
            "currency": "USD", "showMeter": false })
    })
}

fn failing(status: &str, now: i64, source: &str) -> Value {
    let mut row = json!({ "provider": "cline", "status": status, "updatedAt": iso_ms(now as f64), "windows": [] });
    if !source.is_empty() {
        row["source"] = json!(source);
    }
    row
}

/// `fetchClineLimits(options, deps)`.
pub fn fetch_cline_limits(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Value, ProbeError> {
    ctx.cancel.check()?;
    let explicit = options.text("clineApiKey");
    // A draft check never borrows the discovered sign-in.
    let discovered = if ctx.credential_probe {
        None
    } else {
        ctx.fetch_deps.get("clineCredential").and_then(ClineCredential::from_value)
    };
    let saved_slot = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    let credential = match discovered {
        Some(c) => c,
        None => {
            let api_lane = !cline_api_key(&ctx.env, &explicit).is_empty();
            if (ctx.credential_probe || saved_slot) && !api_lane {
                return Ok(failing("notConfigured", now, "oauth"));
            }
            match resolve_cline_credential(&explicit, &ctx.env) {
                Ok(c) => c,
                Err(e) => return Ok(failing(e.provider_status().as_str(), now, "oauth")),
            }
        }
    };

    let mut plan_windows = Vec::new();
    let plan_status: String = match get(ctx, USAGE_LIMITS_PATH, &credential) {
        Ok(payload) => match parse_cline_limits(&payload) {
            Some(w) => {
                plan_windows = w;
                String::new()
            }
            None => "unavailable".into(),
        },
        Err(error) => {
            if error.is_abort() {
                return Err(error);
            }
            ctx.cancel.check()?;
            let status = error.provider_status().as_str().to_string();
            if status == "unauthorized" {
                return Ok(failing(&status, now, &credential.source));
            }
            if error.http_status == Some(404) { String::new() } else { status }
        }
    };
    ctx.cancel.check()?;
    let mut account_id = credential.account_id.clone();
    let mut email = credential.email.clone();
    if account_id.is_empty() {
        match get(ctx, USERS_ME_PATH, &credential) {
            Ok(profile) => {
                account_id = clean_secret(profile["data"].get("id"));
                if email.is_empty() {
                    email = clean_secret(profile["data"].get("email"));
                }
            }
            Err(e) if e.is_abort() => return Err(e),
            Err(_) => account_id.clear(),
        }
    }
    ctx.cancel.check()?;
    let credits = if account_id.is_empty() { None } else { read_credits(ctx, &account_id, &credential) };
    ctx.cancel.check()?;
    let spend = if account_id.is_empty() { None } else { read_spend(ctx, &account_id, &credential, now) };
    ctx.cancel.check()?;
    let account_seed =
        if credential.account_seed.is_empty() { account_id.clone() } else { credential.account_seed.clone() };
    let mut readings = plan_windows;
    readings.extend(credits);
    readings.extend(spend);
    let status = if !plan_status.is_empty() {
        plan_status.clone()
    } else if readings.is_empty() {
        "unavailable".into()
    } else {
        "ok".into()
    };
    if readings.is_empty() && plan_status.is_empty() {
        return Ok(failing(&status, now, &credential.source));
    }
    let aliases = if !account_id.is_empty() && account_seed != account_id {
        vec![hash_key(&["cline", &account_id])]
    } else {
        Vec::new()
    };
    let source = if credential.source.is_empty() { "api" } else { credential.source.as_str() };
    Ok(json!({
        "provider": "cline",
        "accountKey": if account_seed.is_empty() { String::new() } else { hash_key(&["cline", &account_seed]) },
        "accountKeyAliases": aliases,
        "accountLabel": "",
        "accountEmail": email.trim().to_lowercase(),
        "source": source,
        "updatedAt": iso_ms(now as f64),
        "status": status,
        "windows": readings
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::util::parse_iso_ms;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    fn now() -> i64 {
        parse_iso_ms("2026-09-21T12:00:00Z").unwrap()
    }

    fn data_dir(name: &str, providers: Option<Value>) -> (PathBuf, Env) {
        let dir = std::env::temp_dir().join(format!("tm-cline-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("settings")).unwrap();
        if let Some(p) = providers {
            std::fs::write(
                dir.join("settings").join("providers.json"),
                json!({ "version": 1, "providers": p }).to_string(),
            )
            .unwrap();
        }
        let env: Env = [("CLINE_DATA_DIR".to_string(), dir.display().to_string())].into_iter().collect();
        (dir, env)
    }

    fn cline_auth(extra: Value) -> Value {
        let mut auth = json!({ "accessToken": "workos:token-1", "accountId": "usr-1",
            "metadata": { "userInfo": { "email": "User@Example.com" } } });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                auth.as_object_mut().unwrap().remove(k);
            } else {
                auth[k] = v.clone();
            }
        }
        json!({ "settings": { "auth": auth } })
    }

    fn ok_body(limits: Value) -> Value {
        json!({ "success": true, "data": { "limits": limits } })
    }

    fn run(
        env: Env,
        options: &ProbeOptions,
        setup: impl Fn(&FixtureTransport),
    ) -> (LimitProvider, Arc<FixtureTransport>) {
        let t = FixtureTransport::new();
        setup(&t);
        let ctx = ProbeContext::for_test(env, t.clone());
        (normalize_limit_provider(&fetch_cline_limits(options, &ctx, now()).unwrap()).unwrap(), t)
    }

    fn url(path: &str) -> String {
        format!("{CLINE_API_BASE}{path}")
    }

    #[test]
    fn providers_path_precedence() {
        let e = |k: &str, v: &str| -> Env { [(k.to_string(), v.to_string())].into_iter().collect() };
        assert_eq!(
            cline_providers_path(&e("CLINE_SESSION_DATA_DIR", "/root/data/sessions")).unwrap(),
            PathBuf::from("/root/data/settings/providers.json")
        );
        assert_eq!(
            cline_providers_path(&e("CLINE_DATA_DIR", "/data")).unwrap(),
            PathBuf::from("/data/settings/providers.json")
        );
        assert_eq!(
            cline_providers_path(&e("CLINE_DIR", "/dir")).unwrap(),
            PathBuf::from("/dir/data/settings/providers.json")
        );
        assert_eq!(
            cline_providers_path(&e("HOME", "/home/u")).unwrap(),
            PathBuf::from("/home/u/.cline/data/settings/providers.json")
        );
    }

    #[test]
    fn session_reading() {
        let (_d, env) = data_dir(
            "sections",
            Some(json!({ "cline": cline_auth(json!({ "accessToken": "workos:current" })),
            "cline-pass": cline_auth(json!({ "accessToken": "workos:legacy" })) })),
        );
        assert_eq!(read_cline_session(&env).unwrap().access_token, "workos:current");
        let (_d, env) =
            data_dir("legacy", Some(json!({ "cline-pass": cline_auth(json!({ "accessToken": "workos:legacy" })) })));
        let s = read_cline_session(&env).unwrap();
        assert_eq!((s.access_token.as_str(), s.email.as_str()), ("workos:legacy", "User@Example.com"));
        let (dir, env) = data_dir("missing", None);
        assert_eq!(read_cline_session(&env).unwrap_err().status, "notConfigured");
        std::fs::write(dir.join("settings").join("providers.json"), "{not json").unwrap();
        assert_eq!(read_cline_session(&env).unwrap_err().status, "notConfigured");
        std::fs::write(dir.join("settings").join("providers.json"), r#"{"providers":{}}"#).unwrap();
        assert_eq!(read_cline_session(&env).unwrap_err().status, "unauthorized");
        let env2: Env = [
            ("CLINE_API_KEY".to_string(), "from-cline".to_string()),
            ("CLINEPASS_API_KEY".to_string(), "p".to_string()),
        ]
        .into_iter()
        .collect();
        assert_eq!(cline_api_key(&env2, ""), "from-cline");
        let env3: Env = [("CLINEPASS_API_KEY".to_string(), "  \"from-pass\"  ".to_string())].into_iter().collect();
        assert_eq!(cline_api_key(&env3, ""), "from-pass");
        assert_eq!(cline_api_key(&Env::new(), "explicit"), "explicit");
        let c = resolve_cline_credential("cline-key", &env).unwrap();
        assert_eq!(
            (c.access_token.as_str(), c.source.as_str(), c.account_seed.as_str()),
            ("cline-key", "api", "cline-key")
        );
        assert_eq!(format_access_token("jwt-bare"), "workos:jwt-bare");
        assert_eq!(format_access_token("WorkOS:jwt-mixed"), "WorkOS:jwt-mixed");
    }

    #[test]
    fn maps_three_windows_and_reads_credit_and_spend() {
        let (_d, env) = data_dir("windows", Some(json!({ "cline-pass": cline_auth(json!({})) })));
        let (p, t) = run(env, &ProbeOptions::default(), |t| {
            t.respond_json(
                &url(USAGE_LIMITS_PATH),
                200,
                &ok_body(json!([
                    { "type": "five_hour", "percentUsed": 12.5, "resetsAt": "2026-09-21T15:00:00Z" },
                    { "type": "weekly", "percentUsed": 101, "resetsAt": 1790000000000u64 },
                    { "type": "monthly", "percentUsed": 0 }
                ])),
            );
            t.respond_json(
                &url(&balance_path("usr-1")),
                200,
                &json!({ "success": true, "data": { "balance": 500000 } }),
            );
            t.respond_json(
                &url(&format!("{}{}", usages_daily_path("usr-1"), spend_query(now()))),
                200,
                &json!({ "success": true, "data": { "items": [
                    { "aiModelName": "anthropic/x", "costUsd": 2364975 },
                    { "aiModelName": "cline-free/kimi-k3", "costUsd": 2179200 }
                ] } }),
            );
        });
        assert_eq!((p.status.as_str(), p.source.as_str()), ("ok", "oauth"));
        let kinds: Vec<&str> = p.windows.iter().map(|w| w.kind.as_str()).collect();
        assert_eq!(kinds, vec!["session", "weekly", "billing", "billing", "billing"]);
        assert_eq!(p.windows[0].window_minutes, Some(300.0));
        assert_eq!(p.windows[2].label, "Monthly");
        assert_eq!(p.windows[1].used_percent, Some(100.0));
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-09-21T15:00:00.000Z"));
        assert_eq!((p.windows[3].label.as_str(), p.windows[3].remaining), ("Credits", Some(0.5)));
        assert_eq!(p.windows[4].label, "Usage credits");
        assert!((p.windows[4].used.unwrap() - 0.02364975).abs() < 1e-12);
        assert_eq!(p.account_email, "user@example.com");
        assert_eq!(p.account_key, hash_key(&["cline", "usr-1"]));
        let requests = t.requests.lock().unwrap();
        assert_eq!(requests.len(), 3);
        assert!(requests[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer workos:token-1"));
    }

    #[test]
    fn contract_guards() {
        let one = |w: Value| parse_cline_limits(&ok_body(json!([w])));
        assert_eq!(one(json!({ "type": "weekly", "percentUsed": 1, "resetsAt": "soon" })), None);
        assert_eq!(one(json!({ "type": "weekly", "percentUsed": 1, "resets_at": "soon" })), None);
        assert_eq!(one(json!({ "type": "weekly", "percentUsed": "lots" })), None);
        assert_eq!(one(json!({ "type": {}, "percentUsed": 1 })), None);
        assert_eq!(one(json!({ "type": "daily", "percentUsed": 1 })), Some(vec![]));
        assert_eq!(
            one(json!({ "type": "weekly", "percentUsed": 1, "resetsAt": "" })).unwrap()[0]["resetsAt"],
            Value::Null
        );
        assert_eq!(parse_cline_limits(&json!({ "success": false, "data": { "limits": [] } })), None);
        assert_eq!(parse_cline_limits(&json!({ "data": {} })), None);
        let partial =
            parse_cline_limits(&ok_body(json!([{ "type": "five_hour", "percentUsed": 12 }, { "type": "weekly" }])))
                .unwrap();
        assert_eq!(partial.len(), 1);
        let repeated = parse_cline_limits(&ok_body(json!([
            { "type": "monthly", "percentUsed": 9 }, { "type": "weekly", "percentUsed": 1 },
            { "type": "five_hour", "percentUsed": 3 }, { "type": "weekly", "percentUsed": 2 }
        ])))
        .unwrap();
        let used: Vec<f64> = repeated.iter().map(|w| w["usedPercent"].as_f64().unwrap()).collect();
        assert_eq!(used, vec![3.0, 2.0, 9.0]);
    }

    #[test]
    fn failures_and_credential_lanes() {
        let (_d, env) = data_dir("none", None);
        let (p, _) = run(env, &ProbeOptions::default(), |_| {});
        assert_eq!((p.status.as_str(), p.source.as_str()), ("notConfigured", "oauth"));
        let (_d, env) = data_dir("signed-out", Some(json!({})));
        let (p, _) = run(env, &ProbeOptions::default(), |_| {});
        assert_eq!((p.status.as_str(), p.source.as_str()), ("unauthorized", "oauth"));
        // Expired sign-in: one request, no refresh.
        let (_d, env) = data_dir("expired", Some(json!({ "cline": cline_auth(json!({})) })));
        let (p, t) = run(env, &ProbeOptions::default(), |t| {
            t.respond(&url(USAGE_LIMITS_PATH), Ok(Response::new(401, vec![], b"{}".to_vec())));
        });
        assert_eq!((p.status.as_str(), p.source.as_str(), p.account_key.as_str()), ("unauthorized", "oauth", ""));
        assert_eq!(t.requests.lock().unwrap().len(), 1);
        // Planless 404 reads the credit; an empty plan with nothing else is unavailable.
        let (_d, env) = data_dir("planless", Some(json!({ "cline": cline_auth(json!({})) })));
        let (p, _) = run(env.clone(), &ProbeOptions::default(), |t| {
            t.respond(&url(USAGE_LIMITS_PATH), Ok(Response::new(404, vec![], b"{}".to_vec())));
        });
        assert_eq!(p.status.as_str(), "unavailable");
        let (p, _) =
            run(env, &ProbeOptions::default(), |t| t.respond_json(&url(USAGE_LIMITS_PATH), 200, &ok_body(json!([]))));
        assert_eq!(p.status.as_str(), "unavailable");
        assert!(p.windows.is_empty());
        // API key lane: profile read supplies the id; key stays the identity.
        let mut o = ProbeOptions::default();
        o.settings.insert("clineApiKey".into(), json!("cline-key"));
        let (p, t) = run(Env::new(), &o, |t| {
            t.respond_json(&url(USAGE_LIMITS_PATH), 200, &ok_body(json!([{ "type": "five_hour", "percentUsed": 1 }])));
            t.respond_json(
                &url(USERS_ME_PATH),
                200,
                &json!({ "data": { "id": "usr-9", "email": "From@Profile.example" } }),
            );
        });
        assert!(
            t.requests.lock().unwrap()[0].headers.iter().any(|(k, v)| k == "Authorization" && v == "Bearer cline-key")
        );
        assert_eq!((p.source.as_str(), p.status.as_str()), ("api", "ok"));
        assert_eq!(p.account_key, hash_key(&["cline", "cline-key"]));
        assert_eq!(p.account_key_aliases, vec![hash_key(&["cline", "usr-9"])]);
        assert_eq!(p.account_email, "from@profile.example");
        let (p, _) = run(Env::new(), &o, |t| {
            t.respond(&url(USAGE_LIMITS_PATH), Ok(Response::new(429, vec![], b"{}".to_vec())));
        });
        assert_eq!(p.status.as_str(), "sourceRateLimited");
    }

    #[test]
    fn credential_probe_never_uses_the_stored_sign_in() {
        let (_d, env) = data_dir("probe", Some(json!({ "cline": cline_auth(json!({ "accessToken": "jwt" })) })));
        let t = FixtureTransport::new();
        let mut ctx = ProbeContext::for_test(env, t.clone());
        ctx.credential_probe = true;
        ctx.fetch_deps = json!({ "clineCredential": { "source": "oauth", "accessToken": "discovered" } });
        let row = fetch_cline_limits(&ProbeOptions::default(), &ctx, 0).unwrap();
        assert_eq!((row["status"].as_str(), row["source"].as_str()), (Some("notConfigured"), Some("oauth")));
        assert!(t.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn discovery() {
        let (_d, env) = data_dir("discover", Some(json!({ "cline": cline_auth(json!({ "accessToken": "jwt" })) })));
        let rows = discover_account_slots(&env).unwrap();
        assert_eq!(rows[0].values.get("clineApiKey").map(String::as_str), Some("workos:jwt"));
        assert_eq!(rows[0].account_key, hash_key(&["cline", "usr-1"]));
        assert_eq!(rows[0].fetch_deps["clineCredential"]["source"], "oauth");
        let (_d, env) = data_dir("discover-none", None);
        assert!(discover_account_slots(&env).unwrap().is_empty());
        let (_d, env) = data_dir("discover-out", Some(json!({})));
        assert!(discover_account_slots(&env).unwrap().is_empty());
        assert!(declaration().validate().is_ok());
    }
}
