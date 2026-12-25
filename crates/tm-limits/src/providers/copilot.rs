//! GitHub Copilot limits (upstream `src/shared/providers/copilot/{account,limits}.js`).
//!
//! Ported: the token lanes (settings `copilotApiToken`, saved account
//! slots, legacy `copilotProfiles`, then `COPILOT_API_TOKEN` /
//! `GITHUB_COPILOT_TOKEN`), GitHub Enterprise hosts, the
//! `copilot_internal/user` quota mapping (direct snapshots, dynamic keys,
//! monthly/limited counts, unlimited and placeholder rules), the GitHub
//! identity, the runtime-remembered legacy identity, account-scoped
//! refreshes, fallback-row retirement and `isCopilotServerAccountKey`.
//!
//! Deliberate difference (user decision, 2026-12-25): with no saved account,
//! legacy profile or environment token, the GitHub Copilot CLI's own login is
//! read ([`cli_login`], read-only) and shown as a `cli` row, so signing in
//! with `copilot login` is enough. Upstream ignores that login. It follows
//! the environment's rule (`environment_when_saved = false`): any saved
//! account, enabled or not, takes its place. Its token is sent only to the
//! host the CLI signed in to, and is never stored or logged.
//!
//! Not ported: the device-flow sign-in (`deviceFlow.js`, a login flow) and
//! the Electron account-service compatibility API; a token is added as a
//! saved slot instead.

mod cli_login;

use std::fmt;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, now_ms, parse_iso_ms};

use self::cli_login::{CliLogin, CliLoginReader};
use super::group_b_util::{clean_secret_str, iso_ms};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{
    AccountDeclaration, AccountField, AccountSource, FieldKind, FormField, SourceKind, SourceRelation,
};
use crate::error::ProbeError;
use crate::http::Request;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const COPILOT_DEFAULT_HOST: &str = "github.com";
const COPILOT_USER_AGENT: &str = "GitHubCopilotChat/0.26.7";
const COPILOT_TOKEN_NAMES: [&str; 2] = ["COPILOT_API_TOKEN", "GITHUB_COPILOT_TOKEN"];
const FETCH_TIMEOUT_MS: u64 = 12_000;

/// The row source of the Copilot CLI's login.
const CLI_SOURCE: &str = "cli";
/// `actionRequired` while macOS has not allowed that login to be read.
const KEYCHAIN_ACCESS: &str = "keychainAccess";

/// The GitHub Copilot provider.
pub struct CopilotLimits {
    cli: CliLoginReader,
}

impl CopilotLimits {
    pub fn new() -> Self {
        CopilotLimits { cli: CliLoginReader::system() }
    }
}

impl Default for CopilotLimits {
    fn default() -> Self {
        Self::new()
    }
}

fn resolve_env_token(env: &Env) -> String {
    copilot_token(env, "")
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "copilot",
            vec![
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::OAuth,
                    relation: SourceRelation::Alternative,
                    products: &["copilot"],
                },
                AccountSource {
                    id: CLI_SOURCE,
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["copilot"],
                },
            ],
        );
        decl.fields = vec![
            AccountField { kind: FieldKind::Setting, config: false, ..AccountField::setting("copilotProfiles") },
            AccountField::credential("copilotApiToken").resolve(resolve_env_token),
            AccountField::setting("copilotEnterpriseHost")
                .env_fallback(&["COPILOT_ENTERPRISE_HOST", "GITHUB_ENTERPRISE_HOST"]),
        ];
        decl.form_fields = vec![
            FormField { key: "copilotApiToken", required: true, secret: true },
            FormField { key: "copilotEnterpriseHost", required: false, secret: false },
        ];
        decl.status_credential = Some("copilotApiToken");
        decl.account_slots = true;
        decl.server_account_key = true;
        decl.account_refresh = true;
        decl.environment_when_saved = false;
        decl
    })
}

impl LimitsProvider for CopilotLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_copilot_limits(options, ctx, now_ms(), &self.cli)
    }

    /// `isCopilotServerAccountKey`.
    fn proves_server_account(&self, key: &str, values: &Values, _aliases: &[String]) -> bool {
        let token = copilot_token(&Env::new(), values.get("copilotApiToken").map(String::as_str).unwrap_or(""));
        let host = values.get("copilotEnterpriseHost").map(String::as_str).unwrap_or("");
        !key.is_empty() && key != copilot_account_key(&token, host)
    }
}

// ---------------------------------------------------------------------------
// Credentials and hosts
// ---------------------------------------------------------------------------

/// `copilotToken(env, options)`.
pub fn copilot_token(env: &Env, explicit: &str) -> String {
    let explicit = clean_secret_str(explicit);
    if !explicit.is_empty() {
        return explicit;
    }
    COPILOT_TOKEN_NAMES
        .iter()
        .map(|n| clean_secret_str(env.get(*n).map(String::as_str).unwrap_or("")))
        .find(|v| !v.is_empty())
        .unwrap_or_default()
}

/// `normalizedEnterpriseHost(raw)`.
pub fn normalized_enterprise_host(raw: &str) -> String {
    let host = raw.trim();
    if host.is_empty() {
        return COPILOT_DEFAULT_HOST.into();
    }
    let with_scheme = if host.contains("://") { host.to_string() } else { format!("https://{host}") };
    if let Some((scheme, rest)) = with_scheme.split_once("://") {
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let authority = rest[..end].rsplit('@').next().unwrap_or("");
        let (hostname, port) = match authority.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) => (h, p),
            _ => (authority, ""),
        };
        let default_port = (scheme.eq_ignore_ascii_case("https") && port == "443")
            || (scheme.eq_ignore_ascii_case("http") && port == "80");
        if !hostname.is_empty() && !hostname.contains(char::is_whitespace) {
            let hostname = hostname.to_lowercase();
            return if port.is_empty() || default_port { hostname } else { format!("{hostname}:{port}") };
        }
    }
    let lower = host.to_lowercase();
    let stripped = if lower.starts_with("https://") {
        &host[8..]
    } else if lower.starts_with("http://") {
        &host[7..]
    } else {
        host
    };
    let first = stripped.split('/').next().filter(|s| !s.is_empty()).unwrap_or(host);
    let out = first.trim_matches('.').to_lowercase();
    if out.is_empty() { COPILOT_DEFAULT_HOST.into() } else { out }
}

/// `copilotAccountKey(seed, host)`: github.com keeps its historical key.
pub fn copilot_account_key(seed: &str, host: &str) -> String {
    let host = normalized_enterprise_host(host);
    if host == COPILOT_DEFAULT_HOST { hash_key(&["copilot", seed]) } else { hash_key(&["copilot", &host, seed]) }
}

pub fn copilot_api_host(enterprise_host: &str) -> String {
    let host = normalized_enterprise_host(enterprise_host);
    if host == COPILOT_DEFAULT_HOST {
        "api.github.com".into()
    } else if host.starts_with("api.") {
        host
    } else {
        format!("api.{host}")
    }
}

pub fn copilot_usage_url(enterprise_host: &str) -> String {
    format!("https://{}/copilot_internal/user", copilot_api_host(enterprise_host))
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn decode_number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|v| v.is_finite()),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()),
        _ => None,
    }
}

/// `parseQuotaSnapshot(raw)`.
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaSnapshot {
    pub entitlement: f64,
    pub remaining: f64,
    pub percent_remaining: f64,
    pub quota_id: String,
    pub has_percent_remaining: bool,
    pub unlimited: bool,
    pub entitlement_was_decoded: bool,
    pub remaining_was_decoded: bool,
}

pub fn parse_quota_snapshot(raw: Option<&Value>) -> Option<QuotaSnapshot> {
    let raw = raw.filter(|r| r.is_object())?;
    let decoded_entitlement = decode_number(raw.get("entitlement"));
    let decoded_remaining = decode_number(raw.get("remaining"));
    let entitlement = decoded_entitlement.unwrap_or(0.0);
    let remaining = decoded_remaining.unwrap_or(0.0);
    let unlimited = raw.get("unlimited") == Some(&Value::Bool(true));
    let percent_field = raw.get("percent_remaining").filter(|v| !v.is_null()).or_else(|| raw.get("percentRemaining"));
    let decoded_percent = decode_number(percent_field);
    let (percent_remaining, has) = if unlimited {
        (100.0, true)
    } else if let Some(p) = decoded_percent {
        (p, true)
    } else if decoded_entitlement.is_some_and(|e| e > 0.0) && decoded_remaining.is_some() {
        (remaining / entitlement * 100.0, true)
    } else {
        (0.0, false)
    };
    let quota_id = [raw.get("quota_id"), raw.get("quotaId")]
        .into_iter()
        .flatten()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .unwrap_or("")
        .trim()
        .to_string();
    Some(QuotaSnapshot {
        entitlement,
        remaining,
        percent_remaining,
        quota_id,
        has_percent_remaining: has,
        unlimited,
        entitlement_was_decoded: decoded_entitlement.is_some(),
        remaining_was_decoded: decoded_remaining.is_some(),
    })
}

/// `isPlaceholder(snapshot)`.
pub fn is_placeholder(snapshot: Option<&QuotaSnapshot>) -> bool {
    let Some(s) = snapshot else { return true };
    if s.unlimited {
        return false;
    }
    if s.entitlement == 0.0 && s.remaining == 0.0 && s.percent_remaining == 0.0 && !s.has_percent_remaining {
        return true;
    }
    s.entitlement_was_decoded && s.remaining_was_decoded && s.entitlement == 0.0 && s.remaining == 0.0
}

fn usable(snapshot: Option<QuotaSnapshot>) -> Option<QuotaSnapshot> {
    snapshot.filter(|s| !is_placeholder(Some(s)) && s.has_percent_remaining)
}

fn from_counts(monthly: Option<f64>, limited: Option<f64>, quota_id: &str) -> Option<QuotaSnapshot> {
    let entitlement = monthly?.max(0.0);
    let limited = limited?;
    if entitlement <= 0.0 {
        return None;
    }
    let remaining = limited.max(0.0);
    parse_quota_snapshot(Some(&json!({
        "entitlement": entitlement, "remaining": remaining,
        "percent_remaining": (remaining / entitlement * 100.0).clamp(0.0, 100.0), "quota_id": quota_id
    })))
}

fn classify_dynamic_key(key: &str) -> &'static str {
    let name = key.to_lowercase();
    if name.contains("chat") {
        "chat"
    } else if name.contains("premium") || name.contains("completion") || name.contains("code") {
        "premium"
    } else {
        "other"
    }
}

fn parse_direct(raw: Option<&Value>) -> (Option<QuotaSnapshot>, Option<QuotaSnapshot>) {
    let Some(raw) = raw.filter(|r| r.is_object()) else { return (None, None) };
    let premium = usable(parse_quota_snapshot(raw.get("premium_interactions")));
    let chat = usable(parse_quota_snapshot(raw.get("chat")));
    if premium.is_some() || chat.is_some() {
        return (premium, chat);
    }
    let (mut fallback_premium, mut fallback_chat, mut first) = (None, None, None);
    for (key, value) in raw.as_object().into_iter().flatten() {
        let Some(snapshot) = usable(parse_quota_snapshot(Some(value))) else { continue };
        if first.is_none() {
            first = Some(snapshot.clone());
        }
        match classify_dynamic_key(key) {
            "chat" if fallback_chat.is_none() => fallback_chat = Some(snapshot),
            "premium" if fallback_premium.is_none() => fallback_premium = Some(snapshot),
            _ => {}
        }
    }
    let chat = if fallback_chat.is_some() {
        fallback_chat
    } else if fallback_premium.is_none() {
        first
    } else {
        None
    };
    (fallback_premium, chat)
}

/// `parseCopilotUsageResponse(data)`.
#[derive(Debug, Clone, PartialEq)]
pub struct CopilotUsage {
    pub premium: Option<QuotaSnapshot>,
    pub chat: Option<QuotaSnapshot>,
    pub copilot_plan: String,
    pub token_based_billing: bool,
    pub quota_reset_date: Option<String>,
}

fn either<'a>(source: &'a Value, a: &str, b: &str) -> Option<&'a Value> {
    source.get(a).filter(|v| tm_core::limits::model::truthy(v)).or_else(|| source.get(b))
}

pub fn parse_copilot_usage_response(data: &Value) -> CopilotUsage {
    let empty = json!({});
    let source = if data.is_object() { data } else { &empty };
    let (premium, chat) = parse_direct(either(source, "quota_snapshots", "quotaSnapshots"));
    let counts = |v: Option<&Value>| match v.filter(|v| v.is_object()) {
        Some(v) => (decode_number(v.get("chat")), decode_number(v.get("completions"))),
        None => (None, None),
    };
    let (monthly_chat, monthly_completions) = counts(either(source, "monthly_quotas", "monthlyQuotas"));
    let (limited_chat, limited_completions) = counts(either(source, "limited_user_quotas", "limitedUserQuotas"));
    let plan = match either(source, "copilot_plan", "copilotPlan") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.trim().to_string(),
        _ => "unknown".into(),
    };
    CopilotUsage {
        premium: premium.or_else(|| usable(from_counts(monthly_completions, limited_completions, "completions"))),
        chat: chat.or_else(|| usable(from_counts(monthly_chat, limited_chat, "chat"))),
        copilot_plan: plan,
        token_based_billing: source.get("token_based_billing") == Some(&Value::Bool(true))
            || source.get("tokenBasedBilling") == Some(&Value::Bool(true)),
        quota_reset_date: either(source, "quota_reset_date", "quotaResetDate")
            .and_then(|v| v.as_str())
            .map(str::to_string),
    }
}

/// `parseQuotaResetDate(value)`.
pub fn parse_quota_reset_date(value: Option<&str>) -> Option<String> {
    let raw = value?.trim();
    if raw.is_empty() {
        return None;
    }
    parse_iso_ms(raw).and_then(|ms| iso_ms(ms as f64))
}

fn display_plan_label(plan: &str) -> String {
    let raw = plan.trim().to_lowercase();
    if raw.is_empty() || raw == "unknown" {
        return String::new();
    }
    let mut c = raw.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

fn rate_window(label: &str, snapshot: Option<&QuotaSnapshot>, resets_at: &Option<String>) -> Option<Value> {
    let s = snapshot?;
    let used_percent = (100.0 - s.percent_remaining).max(0.0);
    Some(json!({
        "kind": "billing", "label": label, "usedPercent": used_percent,
        "remainingPercent": s.percent_remaining.clamp(0.0, 100.0),
        "resetsAt": if s.unlimited { None } else { resets_at.clone() },
        "resetDescription": if used_percent > 100.0 { format!("{}% used", used_percent.round()) } else { String::new() },
        "showMeter": true
    }))
}

/// Row metadata for [`map_copilot_usage_to_provider`].
#[derive(Debug, Clone, Default)]
pub struct Meta {
    pub account_key: String,
    pub account_label: String,
    pub account_name: String,
    pub updated_at: String,
    pub source_detail: String,
}

/// `mapCopilotUsageToProvider(usage, meta)`.
pub fn map_copilot_usage_to_provider(usage: &CopilotUsage, meta: &Meta) -> Value {
    let resets_at = parse_quota_reset_date(usage.quota_reset_date.as_deref());
    let windows: Vec<Value> = [
        rate_window("Premium", usage.premium.as_ref(), &resets_at),
        rate_window("Chat", usage.chat.as_ref(), &resets_at),
    ]
    .into_iter()
    .flatten()
    .collect();
    let label = if meta.account_label.is_empty() {
        display_plan_label(&usage.copilot_plan)
    } else {
        meta.account_label.clone()
    };
    json!({
        "provider": "copilot", "accountKey": meta.account_key, "accountLabel": label,
        "accountName": meta.account_name, "accountEmail": "", "source": "api", "sourceDetail": meta.source_detail,
        "status": if windows.is_empty() { "unavailable" } else { "ok" }, "updatedAt": meta.updated_at, "windows": windows
    })
}

// ---------------------------------------------------------------------------
// Fetch
// ---------------------------------------------------------------------------

fn fetch_json(ctx: &ProbeContext, url: &str, headers: &[(&str, &str)]) -> Result<Value, ProbeError> {
    let response = ctx.http.send(Request::get(url).headers(headers.iter().copied()).timeout_ms(FETCH_TIMEOUT_MS))?;
    if !response.ok() {
        let status = match response.status {
            401 | 403 => LimitStatus::Unauthorized,
            429 => LimitStatus::SourceRateLimited,
            _ => LimitStatus::Unavailable,
        };
        return Err(
            ProbeError::new(status, format!("Copilot returned {}", response.status)).with_http_status(response.status)
        );
    }
    response.json()
}

fn fetch_identity(ctx: &ProbeContext, token: &str, host: &str) -> Result<(String, Option<String>), ProbeError> {
    let url = if !host.is_empty() && normalized_enterprise_host(host) != COPILOT_DEFAULT_HOST {
        format!("https://{}/user", copilot_api_host(host))
    } else {
        "https://api.github.com/user".into()
    };
    let auth = format!("token {token}");
    let data = fetch_json(ctx, &url, &[("Accept", "application/json"), ("Authorization", &auth)])?;
    let login = data.get("login").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let id = match data.get("id") {
        None => None,
        Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(v) => Some(v.to_string()),
    };
    if login.is_empty() && data.get("id").is_none() {
        return Err(ProbeError::unavailable("GitHub identity missing login"));
    }
    Ok((login, id))
}

fn fetch_usage(ctx: &ProbeContext, token: &str, host: &str) -> Result<CopilotUsage, ProbeError> {
    let auth = format!("token {token}");
    let data = fetch_json(
        ctx,
        &copilot_usage_url(host),
        &[
            ("Accept", "application/json"),
            ("Authorization", &auth),
            ("Editor-Version", "vscode/1.96.2"),
            ("Editor-Plugin-Version", "copilot-chat/0.26.7"),
            ("User-Agent", COPILOT_USER_AGENT),
            ("X-Github-Api-Version", "2025-04-01"),
        ],
    )?;
    let usage = parse_copilot_usage_response(&data);
    if usage.premium.is_none() && usage.chat.is_none() && !usage.token_based_billing {
        return Err(ProbeError::unavailable("Copilot usage response missing usable quotas"));
    }
    Ok(usage)
}

/// One account to read.
#[derive(Clone, Default)]
struct Account {
    token: String,
    enterprise_host: String,
    account_key: String,
    account_name: String,
    source_detail: String,
}

impl fmt::Debug for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Account")
            .field("token", &"<redacted>")
            .field("enterprise_host", &self.enterprise_host)
            .field("account_key", &self.account_key)
            .field("account_name", &self.account_name)
            .field("source_detail", &self.source_detail)
            .finish()
    }
}

/// `fetchCopilotAccountLimits(options, deps)`.
fn fetch_account(ctx: &ProbeContext, account: &Account, now: i64, slot_saved: bool) -> Result<Value, ProbeError> {
    let updated_at = iso_ms(now as f64).unwrap_or_default();
    let token = copilot_token(&ctx.env, &account.token);
    let host = if account.enterprise_host.is_empty() {
        ["COPILOT_ENTERPRISE_HOST", "GITHUB_ENTERPRISE_HOST"]
            .iter()
            .find_map(|k| ctx.env.get(*k).filter(|v| !v.is_empty()).cloned())
            .unwrap_or_default()
    } else {
        account.enterprise_host.clone()
    };
    let fingerprint = hash_key(&["copilot-credential", &normalized_enterprise_host(&host), &token]);
    let state_key = format!("copilot:legacy-identity:{fingerprint}");
    let remembered =
        ctx.runtime_state.get(&state_key).filter(|v| v["fingerprint"].as_str() == Some(fingerprint.as_str()));
    let remembered_text = |k: &str| remembered.as_ref().and_then(|r| r[k].as_str()).unwrap_or("").to_string();
    if token.is_empty() {
        return Ok(
            json!({ "provider": "copilot", "source": "api", "status": "notConfigured", "updatedAt": updated_at, "windows": [] }),
        );
    }
    let source_detail = if slot_saved { "managed".to_string() } else { account.source_detail.clone() };
    let first_nonempty = |vals: &[String]| vals.iter().find(|v| !v.is_empty()).cloned().unwrap_or_default();
    let result = fetch_usage(ctx, &token, &host).and_then(|usage| {
        let identity = match fetch_identity(ctx, &token, &host) {
            Ok(i) => i,
            Err(e) if e.is_abort() => return Err(e),
            Err(_) => (String::new(), None),
        };
        Ok((usage, identity))
    });
    match result {
        Ok((usage, (login, id))) => {
            let seed = if login.is_empty() { id.unwrap_or_default() } else { login.clone() };
            if account.account_key.is_empty() && !seed.is_empty() {
                ctx.runtime_state.set(
                    state_key,
                    json!({ "fingerprint": fingerprint, "accountKey": copilot_account_key(&seed, &host), "accountName": login }),
                );
            }
            let key = first_nonempty(&[
                account.account_key.clone(),
                if seed.is_empty() { String::new() } else { copilot_account_key(&seed, &host) },
                remembered_text("accountKey"),
                copilot_account_key(&token, &host),
            ]);
            Ok(map_copilot_usage_to_provider(
                &usage,
                &Meta {
                    account_key: key,
                    account_label: display_plan_label(&usage.copilot_plan),
                    account_name: first_nonempty(&[
                        login,
                        account.account_name.clone(),
                        remembered_text("accountName"),
                    ]),
                    updated_at,
                    source_detail,
                },
            ))
        }
        Err(error) => {
            if error.is_abort() || ctx.cancel.is_cancelled() {
                return Err(error);
            }
            let fallback = if slot_saved { String::new() } else { copilot_account_key(&token, &host) };
            Ok(json!({
                "provider": "copilot",
                "accountKey": first_nonempty(&[account.account_key.clone(), remembered_text("accountKey"), fallback]),
                "accountName": first_nonempty(&[account.account_name.clone(), remembered_text("accountName")]),
                "source": "api", "sourceDetail": source_detail,
                "status": error.provider_status().as_str(), "updatedAt": updated_at, "windows": []
            }))
        }
    }
}

#[derive(Debug, Clone)]
struct Profile {
    id: String,
    account: Account,
    enabled: bool,
}

fn env_host(env: &Env) -> String {
    ["COPILOT_ENTERPRISE_HOST", "GITHUB_ENTERPRISE_HOST"]
        .iter()
        .find_map(|k| env.get(*k).filter(|v| !v.is_empty()).cloned())
        .unwrap_or_default()
}

/// `copilotProfiles(options, env)`.
fn copilot_profiles(settings: &Map<String, Value>, env: &Env) -> Vec<Profile> {
    let setting_host = settings.get("copilotEnterpriseHost").and_then(Value::as_str).unwrap_or("").to_string();
    let env_default = env_host(env);
    let host_or = |h: &str| {
        normalized_enterprise_host(if !h.is_empty() {
            h
        } else if !setting_host.is_empty() {
            &setting_host
        } else {
            &env_default
        })
    };
    let mut profiles: Vec<Profile> = Vec::new();
    for (id, value) in settings.get("copilotProfiles").and_then(Value::as_object).into_iter().flatten() {
        let token = copilot_token(&Env::new(), value.get("token").and_then(Value::as_str).unwrap_or(""));
        if token.is_empty() || id == "environment" {
            continue;
        }
        let text = |k: &str| value.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        profiles.push(Profile {
            id: id.clone(),
            enabled: value.get("enabled") != Some(&Value::Bool(false)),
            account: Account {
                enterprise_host: host_or(&text("enterpriseHost")),
                token,
                account_key: text("accountKey"),
                account_name: text("accountName"),
                source_detail: String::new(),
            },
        });
    }
    let explicit = [settings.get("copilotApiToken"), settings.get("copilotToken")]
        .into_iter()
        .flatten()
        .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
        .unwrap_or("");
    let token = copilot_token(&Env::new(), explicit);
    if !token.is_empty() && !profiles.iter().any(|p| p.account.token == token) {
        let mut id = "legacy".to_string();
        while profiles.iter().any(|p| p.id == id) {
            id.push_str("-legacy");
        }
        profiles.push(Profile {
            id,
            enabled: true,
            account: Account { token, enterprise_host: host_or(""), ..Default::default() },
        });
    }
    profiles
}

fn configured_accounts(settings: &Map<String, Value>, env: &Env) -> Vec<Profile> {
    let mut accounts = copilot_profiles(settings, env);
    if accounts.is_empty() {
        let token = copilot_token(env, "");
        if !token.is_empty() {
            let setting_host = settings.get("copilotEnterpriseHost").and_then(Value::as_str).unwrap_or("");
            let env_default = env_host(env);
            let host = normalized_enterprise_host(if setting_host.is_empty() { &env_default } else { setting_host });
            accounts.push(Profile {
                id: "environment".into(),
                enabled: true,
                account: Account { token, enterprise_host: host, ..Default::default() },
            });
        }
    }
    accounts
}

/// The Copilot CLI's login as one row, or `None` without one.
fn fetch_cli_row(cli: &CliLoginReader, ctx: &ProbeContext, now: i64) -> Result<Option<Value>, ProbeError> {
    let (user, token) = match cli.read(ctx)? {
        CliLogin::None => return Ok(None),
        CliLogin::Found(user, token) => (user, Some(token)),
        CliLogin::NeedsAccess(user) => (user, None),
    };
    // The key GitHub's own answer gives, so a saved account of this user is
    // the same account.
    let account_key = copilot_account_key(&user.login, &user.host);
    let Some(token) = token else {
        return Ok(Some(json!({
            "provider": "copilot", "accountKey": account_key, "accountName": user.login, "source": CLI_SOURCE,
            "status": LimitStatus::Unauthorized.as_str(), "actionRequired": KEYCHAIN_ACCESS,
            "updatedAt": iso_ms(now as f64).unwrap_or_default(), "windows": []
        })));
    };
    let account = Account {
        token: token.expose().to_string(),
        enterprise_host: user.host,
        account_key,
        account_name: user.login,
        source_detail: String::new(),
    };
    let mut row = fetch_account(ctx, &account, now, false)?;
    row["source"] = json!(CLI_SOURCE);
    Ok(Some(row))
}

/// Retire the row of a CLI login that is no longer the one read (another
/// user, signed out, or a token that takes its place).
fn retire_cli_rows(mut rows: Vec<Value>, options: &ProbeOptions) -> Vec<Value> {
    if options.refresh_scope.as_ref().is_some_and(|s| s.provider == "copilot" && !s.account_key.is_empty()) {
        return rows;
    }
    for previous in &options.previous_limits {
        let key = previous.account_key.as_str();
        if previous.provider == "copilot"
            && previous.source == CLI_SOURCE
            && !key.is_empty()
            && !rows.iter().any(|r| r["accountKey"].as_str() == Some(key))
        {
            rows.push(json!({ "provider": "copilot", "accountKey": key, "removed": true }));
        }
    }
    rows
}

fn retire_fallbacks(mut rows: Vec<Value>, accounts: &[Profile], options: &ProbeOptions) -> Vec<Value> {
    if options.refresh_scope.as_ref().is_some_and(|s| s.provider == "copilot" && !s.account_key.is_empty()) {
        return rows;
    }
    let current: Vec<String> = rows.iter().filter_map(|r| r["accountKey"].as_str().map(str::to_string)).collect();
    let mut retired: Vec<String> = Vec::new();
    for a in accounts {
        let key = copilot_account_key(&a.account.token, &a.account.enterprise_host);
        if options.previous_limits.iter().any(|r| r.account_key == key)
            && !current.contains(&key)
            && !retired.contains(&key)
        {
            retired.push(key);
        }
    }
    rows.extend(retired.into_iter().map(|k| json!({ "provider": "copilot", "accountKey": k, "removed": true })));
    rows
}

/// `fetchCopilotLimits(options, deps)`, then the Copilot CLI's login when
/// nothing else is configured.
fn fetch_copilot_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    cli: &CliLoginReader,
) -> Result<Vec<Value>, ProbeError> {
    let slot_saved = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    if slot_saved {
        // A saved slot is judged on its own values.
        let account = Account {
            token: options.text("copilotApiToken"),
            enterprise_host: options.text("copilotEnterpriseHost"),
            ..Default::default()
        };
        return Ok(vec![fetch_account(ctx, &account, now, true)?]);
    }
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "copilot");
    let scope_key = scope.map(|s| s.account_key.clone()).unwrap_or_default();
    let configured = configured_accounts(&options.settings, &ctx.env);
    if configured.is_empty()
        && !ctx.credential_probe
        && let Some(row) = fetch_cli_row(cli, ctx, now)?
    {
        if !scope_key.is_empty() && row["accountKey"].as_str() != Some(scope_key.as_str()) {
            return Ok(Vec::new());
        }
        return Ok(retire_cli_rows(vec![row], options));
    }
    let scoped_key = |a: &Account| {
        if !scope_key.is_empty() && scope_key == copilot_account_key(&a.token, &a.enterprise_host) {
            scope_key.clone()
        } else {
            String::new()
        }
    };
    let has_profiles =
        options.settings.get("copilotProfiles").and_then(Value::as_object).is_some_and(|m| !m.is_empty());
    if !has_profiles {
        let mut account = configured.first().map(|p| p.account.clone()).unwrap_or_default();
        account.account_key = scoped_key(&account);
        if account.enterprise_host.is_empty() {
            account.enterprise_host = options.text("copilotEnterpriseHost");
        }
        let row = fetch_account(ctx, &account, now, false)?;
        if !scope_key.is_empty() && row["accountKey"].as_str() != Some(scope_key.as_str()) {
            return Ok(Vec::new());
        }
        return Ok(retire_cli_rows(retire_fallbacks(vec![row], &configured, options), options));
    }
    let mut prioritized = configured.clone();
    if !scope_key.is_empty() {
        prioritized.sort_by_key(|p| p.account.account_key != scope_key);
    }
    let mut seen_credentials: Vec<String> = Vec::new();
    let accounts: Vec<Profile> = prioritized
        .into_iter()
        .filter(|p| {
            if !p.enabled
                || (!scope_key.is_empty() && !p.account.account_key.is_empty() && p.account.account_key != scope_key)
            {
                return false;
            }
            let fp = copilot_account_key(&p.account.token, &p.account.enterprise_host);
            if seen_credentials.contains(&fp) {
                return false;
            }
            seen_credentials.push(fp);
            true
        })
        .collect();
    let mut seen: Vec<String> = Vec::new();
    let mut selected = Vec::new();
    for p in &accounts {
        let mut account = p.account.clone();
        if account.account_key.is_empty() {
            account.account_key = scoped_key(&account);
        }
        account.source_detail = "managed".into();
        let row = fetch_account(ctx, &account, now, false)?;
        let key = row["accountKey"].as_str().unwrap_or("").to_string();
        if (!scope_key.is_empty() && key != scope_key) || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        selected.push(row);
    }
    Ok(retire_cli_rows(retire_fallbacks(selected, &accounts, options), options))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{FixtureTransport, Response};
    use tm_core::limits::normalize_limit_provider;

    /// These environments have no home, so no CLI login is looked for.
    fn fetch(options: &ProbeOptions, ctx: &ProbeContext, now: i64) -> Result<Vec<Value>, ProbeError> {
        fetch_copilot_limits(options, ctx, now, &CliLoginReader::system())
    }

    #[test]
    fn tokens_and_hosts() {
        let env: Env = [("COPILOT_API_TOKEN".to_string(), "env-token".to_string())].into_iter().collect();
        assert_eq!(copilot_token(&env, "settings-token"), "settings-token");
        assert_eq!(copilot_token(&env, ""), "env-token");
        let env: Env = [("GITHUB_COPILOT_TOKEN".to_string(), "  \"gho-copilot\"  ".to_string())].into_iter().collect();
        assert_eq!(copilot_token(&env, ""), "gho-copilot");
        let env: Env = [("GITHUB_TOKEN".to_string(), "gho-generic".to_string())].into_iter().collect();
        assert_eq!(copilot_token(&env, ""), "");
        assert_eq!(normalized_enterprise_host(""), "github.com");
        assert_eq!(normalized_enterprise_host("https://octocorp.ghe.com/login"), "octocorp.ghe.com");
        assert_eq!(normalized_enterprise_host("GHE.example:8443"), "ghe.example:8443");
        assert_eq!(copilot_api_host("octocorp.ghe.com"), "api.octocorp.ghe.com");
        assert_eq!(copilot_usage_url("octocorp.ghe.com"), "https://api.octocorp.ghe.com/copilot_internal/user");
        assert_eq!(copilot_account_key("octocat", ""), hash_key(&["copilot", "octocat"]));
        assert_eq!(copilot_account_key("octocat", "x.ghe.com"), hash_key(&["copilot", "x.ghe.com", "octocat"]));
    }

    #[test]
    fn snapshots_and_usage() {
        let s = parse_quota_snapshot(Some(
            &json!({ "entitlement": 500, "remaining": 450, "quota_id": "premium_interactions" }),
        ))
        .unwrap();
        assert_eq!((s.percent_remaining, s.has_percent_remaining), (90.0, true));
        let p = parse_quota_snapshot(Some(&json!({ "entitlement": 0, "remaining": 0, "percent_remaining": 100 })));
        assert!(is_placeholder(p.as_ref()));
        let usage = parse_copilot_usage_response(&json!({ "copilot_plan": "pro", "quota_reset_date": "2026-07-01",
            "quota_snapshots": { "premium_interactions": { "entitlement": 500, "remaining": 400, "percent_remaining": 80 },
                "chat": { "entitlement": 300, "remaining": 150, "percent_remaining": 50 } } }));
        assert_eq!(
            (
                usage.copilot_plan.as_str(),
                usage.premium.as_ref().unwrap().remaining,
                usage.chat.as_ref().unwrap().remaining
            ),
            ("pro", 400.0, 150.0)
        );
        let counts = parse_copilot_usage_response(&json!({ "copilot_plan": "free",
            "monthly_quotas": { "chat": 500, "completions": 300 }, "limited_user_quotas": { "chat": 125, "completions": 60 } }));
        assert_eq!((counts.chat.unwrap().percent_remaining, counts.premium.unwrap().percent_remaining), (25.0, 20.0));
        let unlimited = parse_copilot_usage_response(&json!({ "copilot_plan": "individual",
            "quota_snapshots": { "chat_messages": { "entitlement": 0, "remaining": 0, "unlimited": true } } }));
        assert_eq!(unlimited.premium, None);
        assert!(unlimited.chat.as_ref().unwrap().unlimited);
        assert_eq!(unlimited.chat.unwrap().percent_remaining, 100.0);
    }

    #[test]
    fn maps_windows() {
        let usage = CopilotUsage {
            premium: parse_quota_snapshot(Some(
                &json!({ "entitlement": 500, "remaining": 400, "percent_remaining": 80 }),
            )),
            chat: parse_quota_snapshot(Some(&json!({ "entitlement": 300, "remaining": 150, "percent_remaining": 50 }))),
            copilot_plan: "pro".into(),
            token_based_billing: false,
            quota_reset_date: Some("2026-07-01".into()),
        };
        let meta = Meta {
            account_key: "sha256:test".into(),
            updated_at: "2026-06-25T00:00:00.000Z".into(),
            ..Default::default()
        };
        let p = normalize_limit_provider(&map_copilot_usage_to_provider(&usage, &meta)).unwrap();
        assert_eq!((p.status.as_str(), p.account_label.as_str(), p.windows.len()), ("ok", "Pro", 2));
        assert_eq!((p.windows[0].label.as_str(), p.windows[0].used_percent), ("Premium", Some(20.0)));
        assert_eq!((p.windows[1].label.as_str(), p.windows[1].used_percent), ("Chat", Some(50.0)));
        assert_eq!(p.windows[0].resets_at, parse_quota_reset_date(Some("2026-07-01")));
        let empty = CopilotUsage {
            premium: None,
            chat: None,
            copilot_plan: "business".into(),
            token_based_billing: true,
            quota_reset_date: None,
        };
        let p = normalize_limit_provider(&map_copilot_usage_to_provider(&empty, &meta)).unwrap();
        assert_eq!((p.status.as_str(), p.account_label.as_str()), ("unavailable", "Business"));
    }

    fn opts(token: &str) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        if !token.is_empty() {
            o.settings.insert("copilotApiToken".into(), json!(token));
        }
        o
    }

    fn usage_body() -> Value {
        json!({ "copilot_plan": "free", "quota_reset_date": "2026-07-01", "quota_snapshots": {
            "premium_interactions": { "entitlement": 500, "remaining": 450, "percent_remaining": 90 },
            "chat": { "entitlement": 300, "remaining": 150, "percent_remaining": 50 } } })
    }

    #[test]
    fn fetch_paths() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        assert_eq!(fetch(&opts(""), &ctx, 0).unwrap()[0]["status"], "notConfigured");
        let t = FixtureTransport::new();
        t.respond_json("https://api.github.com/copilot_internal/user", 200, &usage_body());
        t.respond_json("https://api.github.com/user", 200, &json!({ "login": "octocat", "id": 42 }));
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let rows = fetch(&opts("gho-token"), &ctx, 0).unwrap();
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status.as_str(), p.account_name.as_str(), p.account_label.as_str()), ("ok", "octocat", "Free"));
        assert_eq!(p.account_key, copilot_account_key("octocat", ""));
        assert_eq!((p.windows[0].used_percent, p.windows[1].used_percent), (Some(10.0), Some(50.0)));
        assert!(
            t.requests
                .lock()
                .unwrap()
                .iter()
                .all(|r| r.headers.iter().any(|(k, v)| k == "Authorization" && v == "token gho-token"))
        );
        // The identity is remembered for a later failure of the same credential.
        let t2 = FixtureTransport::new();
        t2.respond("https://api.github.com/copilot_internal/user", Ok(Response::new(401, vec![], b"{}".to_vec())));
        let mut ctx2 = ProbeContext::for_test(Env::new(), t2);
        ctx2.runtime_state = ctx.runtime_state.clone();
        let rows = fetch(&opts("gho-token"), &ctx2, 0).unwrap();
        assert_eq!(rows[0]["status"], "unauthorized");
        assert_eq!(rows[0]["accountKey"], copilot_account_key("octocat", ""));
        assert_eq!(rows[0]["accountName"], "octocat");
        assert!(declaration().validate().is_ok());
    }

    #[test]
    fn profiles_and_retirement() {
        let t = FixtureTransport::new();
        t.respond_json("https://api.github.com/copilot_internal/user", 200, &usage_body());
        t.respond_json("https://api.github.com/user", 200, &json!({ "login": "octocat", "id": 42 }));
        let mut o = ProbeOptions::default();
        o.settings.insert(
            "copilotProfiles".into(),
            json!({
                "a": { "token": "tok-a", "accountKey": "sha256:saved-a", "accountName": "Work" },
                "b": { "token": "tok-a" },
                "c": { "token": "tok-c", "enabled": false }
            }),
        );
        o.previous_limits = vec![
            normalize_limit_provider(
                &json!({ "provider": "copilot", "accountKey": copilot_account_key("tok-a", ""), "status": "ok" }),
            )
            .unwrap(),
        ];
        let ctx = ProbeContext::for_test(Env::new(), t.clone());
        let rows = fetch(&o, &ctx, 0).unwrap();
        assert_eq!(rows[0]["accountKey"], "sha256:saved-a");
        assert_eq!(rows[0]["sourceDetail"], "managed");
        assert_eq!(rows.len(), 2);
        assert_eq!(
            rows[1],
            json!({ "provider": "copilot", "accountKey": copilot_account_key("tok-a", ""), "removed": true })
        );
        let values: Values = [("copilotApiToken".to_string(), "tok-a".to_string())].into_iter().collect();
        assert!(CopilotLimits::new().proves_server_account("sha256:saved-a", &values, &[]));
        assert!(!CopilotLimits::new().proves_server_account(&copilot_account_key("tok-a", ""), &values, &[]));
    }
}
