//! OpenRouter limits (upstream `src/shared/providers/openrouter/{account,limits}.js`).
//!
//! An API key (`openrouterApiKey`, or `TOKEN_MONITOR_OPENROUTER_API_KEY` /
//! `OPENROUTER_API_KEY`) reads `/api/v1/key` (key limit, spend) and
//! `/api/v1/credits` (balance). Saved accounts are account slots. The legacy
//! `openrouterProfiles` map is still collected when present, as upstream does
//! while its startup migration is unfinished (profile names skip Unicode NFC
//! normalization, which has no dependency here).

use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::hash_key;

use super::group_a_util::{clean_secret, env_get, js_number, merge, raw_setting, status_row};
use crate::Env;
use crate::accounts::{
    AccountDeclaration, AccountField, AccountSource, FieldKind, FormField, SourceKind, SourceRelation,
};
use crate::error::{ProbeError, status_for_http};
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const OPENROUTER_KEY_URL: &str = "https://openrouter.ai/api/v1/key";
pub const OPENROUTER_CREDITS_URL: &str = "https://openrouter.ai/api/v1/credits";
pub const OPENROUTER_ENV_ACCOUNT_NAME: &str = "environment";

/// The OpenRouter provider.
#[derive(Default)]
pub struct OpenRouterLimits;

impl OpenRouterLimits {
    pub fn new() -> Self {
        OpenRouterLimits
    }
}

fn resolve_token(env: &Env) -> String {
    openrouter_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "openrouter",
            vec![AccountSource {
                id: "api",
                kind: SourceKind::ApiKey,
                relation: SourceRelation::Single,
                products: &["openrouter"],
            }],
        );
        decl.fields = vec![
            AccountField::credential("openrouterApiKey").resolve(resolve_token),
            AccountField { kind: FieldKind::Setting, config: false, ..AccountField::credential("openrouterProfiles") },
        ];
        decl.form_fields = vec![FormField { key: "openrouterApiKey", required: true, secret: true }];
        decl.status_credential = Some("openrouterApiKey");
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for OpenRouterLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_openrouter_limits(options, ctx)
    }
}

/// `openrouterToken(env, explicitKey)`.
pub fn openrouter_token(env: &Env, explicit: &str) -> String {
    [
        clean_secret(explicit),
        clean_secret(env_get(env, "TOKEN_MONITOR_OPENROUTER_API_KEY")),
        clean_secret(env_get(env, "OPENROUTER_API_KEY")),
    ]
    .into_iter()
    .find(|v| !v.is_empty())
    .unwrap_or_default()
}

/// `finiteNumber`.
fn finite_number(value: Option<&Value>) -> Option<f64> {
    match value {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        v => Some(js_number(v)).filter(|n| n.is_finite()),
    }
}

/// `openrouterProfileName` (`normalizeNamedProfileName` with the
/// environment names reserved).
pub fn openrouter_profile_name(value: &str) -> String {
    let raw = value.trim();
    let lower = raw.to_lowercase();
    if raw.is_empty()
        || raw.chars().count() > 256
        || raw.contains('@')
        || lower.starts_with("http://")
        || lower.starts_with("https://")
    {
        return String::new();
    }
    let clean = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let reserved = ["__proto__", "prototype", "constructor", OPENROUTER_ENV_ACCOUNT_NAME, "default (env)"];
    let mark = |c: char| matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x20D0..=0x20FF | 0x3099..=0x309A);
    if clean.is_empty()
        || clean.chars().count() > 64
        || !clean.chars().all(|c| c.is_alphanumeric() || mark(c) || matches!(c, ' ' | '.' | '_' | '-'))
        || reserved.contains(&clean.to_lowercase().as_str())
    {
        return String::new();
    }
    clean
}

fn request_json(ctx: &ProbeContext, url: &str, api_key: &str) -> Result<Value, ProbeError> {
    let request = Request::get(url)
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Accept", "application/json")
        .header("HTTP-Referer", "https://github.com/Javis603/token-monitor")
        .header("X-OpenRouter-Title", "Token Monitor");
    let response = ctx.http.send(request)?;
    if !response.ok() {
        return Err(ProbeError::new(
            status_for_http(response.status),
            format!("OpenRouter request failed ({})", response.status),
        )
        .with_http_status(response.status));
    }
    response.json()
}

/// `keyLimitWindow`.
pub fn key_limit_window(data: &Value) -> Option<Value> {
    let limit = finite_number(data.get("limit")).filter(|l| *l > 0.0)?;
    let reset = tm_core::limits::util::text(data.get("limit_reset")).to_lowercase();
    let usage_field = match reset.as_str() {
        "daily" => "usage_daily",
        "weekly" => "usage_weekly",
        "monthly" => "usage_monthly",
        _ => "usage",
    };
    let provided_used = finite_number(data.get(usage_field));
    let provided_byok = if data.get("include_byok_in_limit") == Some(&Value::Bool(true)) {
        finite_number(data.get(format!("byok_{usage_field}").as_str()))
    } else {
        Some(0.0)
    };
    let provided_remaining = finite_number(data.get("limit_remaining"));
    let (used, remaining) = match provided_remaining {
        Some(r) => ((limit - r).max(0.0), r.max(0.0)),
        None => {
            let used = provided_used?.max(0.0) + provided_byok?.max(0.0);
            (used, (limit - used).max(0.0))
        }
    };
    let (kind, label) = match reset.as_str() {
        "daily" => ("session", "Daily limit"),
        "weekly" => ("weekly", "Weekly limit"),
        "monthly" => ("billing", "Monthly limit"),
        _ => ("billing", "API key limit"),
    };
    Some(
        json!({ "kind": kind, "label": label, "used": used, "limit": limit, "remaining": remaining, "showMeter": true }),
    )
}

/// `creditsWindow`.
pub fn credits_window(data: &Value) -> Option<Value> {
    let total = finite_number(data.get("total_credits")).filter(|v| *v >= 0.0)?;
    let usage = finite_number(data.get("total_usage")).filter(|v| *v >= 0.0)?;
    let pct = if total > 0.0 { (usage / total * 100.0).clamp(0.0, 100.0) } else { 100.0 };
    Some(json!({
        "kind": "billing", "metric": "credits", "label": "Credits", "used": usage.max(0.0), "limit": total,
        "remaining": (total - usage).max(0.0), "usedPercent": pct, "showMeter": true
    }))
}

fn spend_amounts(data: &Value) -> Map<String, Value> {
    let amount = |k: &str| finite_number(data.get(k)).map(|n| json!(n.max(0.0))).unwrap_or(Value::Null);
    let mut m = Map::new();
    m.insert("todaySpend".into(), amount("usage_daily"));
    m.insert("weekSpend".into(), amount("usage_weekly"));
    m.insert("monthSpend".into(), amount("usage_monthly"));
    m.insert("allTimeSpend".into(), amount("usage"));
    m
}

/// `fetchOpenRouterAccount`.
pub fn fetch_openrouter_account(ctx: &ProbeContext, name: &str, api_key: &str) -> Result<Value, ProbeError> {
    let key = request_json(ctx, OPENROUTER_KEY_URL, api_key);
    let credits = request_json(ctx, OPENROUTER_CREDITS_URL, api_key);
    for r in [&key, &credits] {
        if let Err(e) = r
            && e.is_abort()
        {
            return Err(e.clone());
        }
    }
    let base = json!({ "accountKey": hash_key(&["openrouter", api_key]), "accountName": name, "accountLabel": name, "source": "api" });
    if let (Err(k), Err(c)) = (&key, &credits) {
        let (ks, cs) = (k.provider_status(), c.provider_status());
        let status = if ks == LimitStatus::Unauthorized && cs == LimitStatus::Unauthorized {
            LimitStatus::Unauthorized
        } else if ks == LimitStatus::SourceRateLimited || cs == LimitStatus::SourceRateLimited {
            LimitStatus::SourceRateLimited
        } else {
            LimitStatus::Unavailable
        };
        return Ok(status_row("openrouter", status, base));
    }
    let key_data = key.ok().and_then(|v| v.get("data").cloned()).unwrap_or(Value::Null);
    let credits_data = credits.ok().and_then(|v| v.get("data").cloned()).unwrap_or(Value::Null);
    let windows: Vec<Value> =
        [key_limit_window(&key_data), credits_window(&credits_data)].into_iter().flatten().collect();
    let amount =
        match (finite_number(credits_data.get("total_credits")), finite_number(credits_data.get("total_usage"))) {
            (Some(t), Some(u)) => json!((t - u).max(0.0)),
            _ => Value::Null,
        };
    let plan = if key_data.get("is_management_key") == Some(&Value::Bool(true)) {
        "Management"
    } else {
        match key_data.get("is_free_tier") {
            Some(Value::Bool(true)) => "Free",
            Some(Value::Bool(false)) => "Pay-as-you-go",
            _ => "",
        }
    };
    let mut balance = json!({ "amount": amount, "currency": "USD" });
    merge(&mut balance, Value::Object(spend_amounts(&key_data)));
    let mut row = base;
    merge(&mut row, json!({ "planLabel": plan, "windows": windows, "balance": balance }));
    Ok(status_row("openrouter", LimitStatus::Ok, row))
}

/// `configuredAccounts`: `(name, apiKey)` from legacy profiles, the fixed
/// key and the environment, deduplicated by key.
pub fn configured_accounts(options: &ProbeOptions, env: &Env) -> Vec<(String, String)> {
    let mut accounts: Vec<(String, String)> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    if let Some(Value::Object(profiles)) = options.settings.get("openrouterProfiles") {
        for (name, profile) in profiles {
            let profile_name = openrouter_profile_name(name);
            let api_key = clean_secret(profile.get("apiKey").and_then(Value::as_str).unwrap_or(""));
            let hash = hash_key(&["openrouter", &api_key]);
            if profile.get("enabled") != Some(&Value::Bool(false))
                && !profile_name.is_empty()
                && !api_key.is_empty()
                && !seen.contains(&hash)
            {
                accounts.push((profile_name, api_key));
                seen.push(hash);
            }
        }
    }
    let fixed = openrouter_token(&Env::new(), &raw_setting(&options.settings, "openrouterApiKey"));
    if !fixed.is_empty() && !seen.contains(&hash_key(&["openrouter", &fixed])) {
        seen.push(hash_key(&["openrouter", &fixed]));
        accounts.push((String::new(), fixed));
    }
    let env_key = openrouter_token(env, "");
    if !env_key.is_empty() && !seen.contains(&hash_key(&["openrouter", &env_key])) {
        accounts.push((OPENROUTER_ENV_ACCOUNT_NAME.into(), env_key));
    }
    accounts
}

fn fetch_openrouter_profiles(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
    let mut accounts = configured_accounts(options, &ctx.env);
    if let Some(scope) = options.refresh_scope.as_ref().filter(|s| s.provider == "openrouter") {
        let name =
            if scope.account_name.trim().is_empty() { scope.account_label.trim() } else { scope.account_name.trim() };
        if scope.account_key.is_empty() {
            accounts.retain(|(n, _)| !name.is_empty() && n == name);
        } else {
            accounts.retain(|(_, k)| hash_key(&["openrouter", k]) == scope.account_key);
        }
    }
    if accounts.is_empty() {
        return Ok(vec![status_row("openrouter", LimitStatus::NotConfigured, json!({ "source": "api" }))]);
    }
    accounts.iter().map(|(name, key)| fetch_openrouter_account(ctx, name, key)).collect()
}

/// `fetchOpenRouterLimits`: the raw single-account adapter.
pub fn fetch_openrouter_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
    let saved_slot = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    let has_profiles = matches!(options.settings.get("openrouterProfiles"), Some(Value::Object(p)) if !p.is_empty());
    if !saved_slot && has_profiles {
        return fetch_openrouter_profiles(options, ctx);
    }
    let api_key = openrouter_token(&ctx.env, &raw_setting(&options.settings, "openrouterApiKey"));
    if api_key.is_empty() {
        return Ok(vec![status_row("openrouter", LimitStatus::NotConfigured, json!({ "source": "api" }))]);
    }
    let mut row = fetch_openrouter_account(ctx, "", &api_key)?;
    if let Some(m) = row.as_object_mut() {
        m.remove("accountName");
        m.remove("accountLabel");
    }
    Ok(vec![row])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::{RefreshScope, normalize_limit_provider};

    #[test]
    fn token_and_profile_names() {
        let env: Env = [("TOKEN_MONITOR_OPENROUTER_API_KEY", "tm"), ("OPENROUTER_API_KEY", "std")]
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .into();
        assert_eq!(openrouter_token(&env, "\"explicit\""), "explicit");
        assert_eq!(openrouter_token(&env, ""), "tm");
        let env: Env = [("OPENROUTER_API_KEY".to_string(), "'std'".to_string())].into();
        assert_eq!(openrouter_token(&env, ""), "std");
        for (input, expected) in [
            ("work 2", "work 2"),
            ("工作", "工作"),
            ("업무", "업무"),
            ("a  b", "a b"),
            ("default (env)", ""),
            ("Environment", ""),
            ("name@example.com", ""),
            ("a/b", ""),
            ("__proto__", ""),
            ("constructor", ""),
        ] {
            assert_eq!(openrouter_profile_name(input), expected, "{input}");
        }
        assert_eq!(openrouter_profile_name(&"x".repeat(65)), "");
    }

    #[test]
    fn key_limit_windows() {
        let expected = json!({ "kind": "billing", "label": "API key limit", "used": 12.0, "limit": 30.0, "remaining": 18.0, "showMeter": true });
        assert_eq!(key_limit_window(&json!({ "limit": 30, "limit_remaining": 18 })).unwrap(), expected);
        assert_eq!(key_limit_window(&json!({ "limit": 30, "usage": 5, "limit_remaining": 18 })).unwrap(), expected);
        let key = json!({ "usage": 150, "usage_daily": 1, "usage_weekly": 20, "usage_monthly": 60, "limit": 5, "limit_remaining": 4, "limit_reset": "daily" });
        let w = key_limit_window(&key).unwrap();
        assert_eq!(
            (w["kind"].as_str(), w["used"].as_f64(), w["remaining"].as_f64()),
            (Some("session"), Some(1.0), Some(4.0))
        );
        let mut no_rem = key.clone();
        no_rem.as_object_mut().unwrap().remove("limit_remaining");
        let pick = |patch: Value| {
            let mut v = no_rem.clone();
            merge(&mut v, patch);
            let w = key_limit_window(&v).unwrap();
            (w["label"].as_str().unwrap().to_string(), w["used"].as_f64().unwrap(), w["remaining"].as_f64().unwrap())
        };
        assert_eq!(pick(json!({})), ("Daily limit".into(), 1.0, 4.0));
        assert_eq!(pick(json!({ "limit": 50, "limit_reset": "weekly" })), ("Weekly limit".into(), 20.0, 30.0));
        assert_eq!(pick(json!({ "limit": 100, "limit_reset": "monthly" })), ("Monthly limit".into(), 60.0, 40.0));
        assert_eq!(pick(json!({ "limit": 200, "limit_reset": null })), ("API key limit".into(), 150.0, 50.0));
        let byok = json!({ "limit": 100, "include_byok_in_limit": true, "usage": 80, "usage_monthly": 20, "byok_usage": 70, "byok_usage_monthly": 30, "limit_reset": "monthly" });
        assert_eq!(key_limit_window(&byok).unwrap()["used"], 50.0);
        let mut excluded = byok.clone();
        excluded["include_byok_in_limit"] = json!(false);
        assert_eq!(key_limit_window(&excluded).unwrap()["used"], 20.0);
        let mut missing = byok.clone();
        missing["byok_usage_monthly"] = Value::Null;
        assert!(key_limit_window(&missing).is_none());
        missing["limit_remaining"] = json!(40);
        assert_eq!(key_limit_window(&missing).unwrap()["used"], 60.0);
        assert_eq!(credits_window(&json!({ "total_credits": 0, "total_usage": 0 })).unwrap()["usedPercent"], 100.0);
        assert!(credits_window(&json!({ "total_credits": "", "total_usage": 0 })).is_none());
    }

    fn fixtures(key: Result<Response, ProbeError>, credits: Result<Response, ProbeError>) -> Arc<FixtureTransport> {
        let f = FixtureTransport::new();
        f.respond(OPENROUTER_KEY_URL, key);
        f.respond(OPENROUTER_CREDITS_URL, credits);
        f
    }
    fn ok(body: Value) -> Result<Response, ProbeError> {
        Ok(Response::new(200, Vec::new(), serde_json::to_vec(&json!({ "data": body })).unwrap()))
    }
    fn status(code: u16) -> Result<Response, ProbeError> {
        Ok(Response::new(code, Vec::new(), b"{}".to_vec()))
    }

    #[test]
    fn fetch_profiles_and_single_key() {
        let f = fixtures(
            ok(
                json!({ "usage": 12, "usage_daily": 1.25, "usage_weekly": 4.5, "usage_monthly": 9.75, "limit": 30, "limit_remaining": 20.25,
                "limit_reset": "monthly", "is_management_key": true, "is_free_tier": false }),
            ),
            ok(json!({ "total_credits": 100, "total_usage": 40 })),
        );
        let mut o = ProbeOptions::default();
        o.settings.insert(
            "openrouterProfiles".into(),
            json!({ "personal": { "apiKey": "sk-or-personal", "enabled": true } }),
        );
        let ctx = ProbeContext::for_test(Env::new(), f.clone());
        let rows = fetch_openrouter_limits(&o, &ctx).unwrap();
        assert!(!rows[0].to_string().contains("sk-or-personal"));
        let row = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((row.account_name.as_str(), row.plan_label.as_str()), ("personal", "Management"));
        let w: Vec<_> = row.windows.iter().map(|w| (w.label.clone(), w.used, w.limit, w.remaining)).collect();
        assert_eq!(
            w,
            vec![
                ("Monthly limit".into(), Some(9.75), Some(30.0), Some(20.25)),
                ("Credits".into(), Some(40.0), Some(100.0), Some(60.0))
            ]
        );
        assert_eq!(rows[0]["balance"]["amount"], 60.0);
        assert_eq!(rows[0]["balance"]["allTimeSpend"], 12.0);
        let req = &f.requests.lock().unwrap()[0];
        assert!(req.headers.contains(&("X-OpenRouter-Title".into(), "Token Monitor".into())));

        let f = fixtures(ok(json!({ "usage": 3, "usage_daily": 0.5, "is_free_tier": false })), status(403));
        let mut o = ProbeOptions::default();
        o.settings.insert("openrouterApiKey".into(), json!("sk-standard"));
        let rows = fetch_openrouter_limits(&o, &ProbeContext::for_test(Env::new(), f)).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["planLabel"].as_str()), (Some("ok"), Some("Pay-as-you-go")));
        assert!(rows[0]["balance"]["amount"].is_null());
        assert!(rows[0].get("accountName").is_none());
        assert_eq!(rows[0]["accountKey"], hash_key(&["openrouter", "sk-standard"]));

        for (k, c, expected) in [(401, 401, "unauthorized"), (401, 429, "sourceRateLimited"), (401, 500, "unavailable")]
        {
            let rows = fetch_openrouter_limits(&o, &ProbeContext::for_test(Env::new(), fixtures(status(k), status(c))))
                .unwrap();
            assert_eq!(rows[0]["status"], expected);
        }
        let rows = fetch_openrouter_limits(
            &ProbeOptions::default(),
            &ProbeContext::for_test(Env::new(), FixtureTransport::new()),
        )
        .unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
    }

    #[test]
    fn profiles_dedupe_and_scope() {
        let env: Env = [("OPENROUTER_API_KEY".to_string(), "sk-env".to_string())].into();
        let mut o = ProbeOptions::default();
        o.settings.insert("openrouterProfiles".into(), json!({ "work": { "apiKey": "sk-work" }, "home": { "apiKey": "sk-home" }, "dup": { "apiKey": "sk-env", "enabled": false } }));
        let accounts = configured_accounts(&o, &env);
        assert_eq!(accounts.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["work", "home", "environment"]);
        o.refresh_scope = Some(RefreshScope {
            account_key: hash_key(&["openrouter", "sk-work"]),
            ..RefreshScope::provider("openrouter")
        });
        let f = fixtures(ok(json!({ "usage": 1 })), ok(json!({ "total_credits": 1, "total_usage": 0 })));
        let rows = fetch_openrouter_limits(&o, &ProbeContext::for_test(env, f.clone())).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0]["accountName"], "work");
        assert!(declaration().validate().is_ok());
    }
}
