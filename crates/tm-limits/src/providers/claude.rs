//! Claude limits (upstream `src/shared/providers/claude/{account,limits}.js`).
//!
//! Ported: the automatic OAuth lane — Claude Code's credentials
//! (`CLAUDE_CODE_OAUTH_TOKEN`, `$CLAUDE_CONFIG_DIR|~/.claude/.credentials.json`,
//! the macOS Keychain item `Claude Code-credentials`, all read-only), the
//! OAuth usage endpoint (with reset grants), the OAuth profile identity and
//! its cache, `mapClaudeUsageToProvider`, and the account-level wrapper
//! (`fetchClaudeAccountsLimits`: scope matching, retirements).
//!
//! Not ported yet: the Claude Web (cookie) lane and its prepaid balance, the
//! CLI/PTY `/usage` fallback, Windows Credential Manager / WSL discovery and
//! OAuth token refresh. Refresh is replaced by its read-only half: after a
//! 401 the credentials are re-read once in case Claude Code itself renewed
//! them; this app never writes Claude Code's credential store.

use std::path::PathBuf;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};
use tm_core::limits::LimitStatus;
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};

use super::helpers::{self, alias, clean_plan_text, env_text, plan_label_from_parts};
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::credentials::Secret;
use crate::credentials::sources;
use crate::error::ProbeError;
use crate::http::{JsonOptions, token_monitor_user_agent};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions, ProviderRuntimeState};

pub const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// Reset grants (`cedar_ember`) are only returned when asked for.
const CLAUDE_RESET_GRANTS_QUERY: &str = "cedar_ember=1";
/// The OAuth usage endpoint gates reset grants on the Claude Code surface.
const CLAUDE_CLI_USER_AGENT: &str = "claude-cli/2.1.280 (external, cli)";
const CLAUDE_KEYCHAIN_SERVICE: &str = "Claude Code-credentials";
const CLAUDE_IDENTITY_CACHE_TTL_MS: i64 = 60 * 60 * 1000;
const CLAUDE_IDENTITY_CACHE_MAX_ENTRIES: usize = 16;
const CLAUDE_IDENTITY_CACHE_STATE_KEY: &str = "claude.identity-cache";
const CLAUDE_SESSION_WINDOW_MINUTES: u64 = 5 * 60;
const CLAUDE_WEEKLY_WINDOW_MINUTES: u64 = 7 * 24 * 60;
/// `claudeIdentityUnavailable().code`.
pub const CLAUDE_IDENTITY_UNAVAILABLE: &str = "CLAUDE_IDENTITY_UNAVAILABLE";

/// The Claude provider.
pub struct ClaudeLimits {
    /// `deps.readMacKeychain !== false` (tests turn the Keychain off).
    read_keychain: bool,
}

impl Default for ClaudeLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeLimits {
    pub fn new() -> Self {
        ClaudeLimits { read_keychain: true }
    }

    /// A provider that never consults the macOS Keychain (unit tests).
    pub fn without_keychain() -> Self {
        ClaudeLimits { read_keychain: false }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "claude",
            vec![
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::OAuth,
                    relation: SourceRelation::Alternative,
                    products: &["claude"],
                },
                AccountSource {
                    id: "cli",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["claude"],
                },
                AccountSource {
                    id: "web",
                    kind: SourceKind::Web,
                    relation: SourceRelation::Complement,
                    products: &["claude"],
                },
            ],
        );
        decl.fields = vec![
            AccountField {
                kind: FieldKind::Managed,
                config: true,
                ..AccountField::credential("claudeManagedAccounts")
            },
            AccountField::credential("claudeWebCookie").env_fallback(&["CLAUDE_WEB_COOKIE"]),
            AccountField::setting("claudeWebOrganizationId"),
        ];
        decl.status_credential = Some("claudeWebCookie");
        decl.account_slots = true;
        decl.account_slot_owner = true;
        decl.account_refresh = true;
        decl
    })
}

impl LimitsProvider for ClaudeLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_claude_accounts_limits(options, ctx, self.read_keychain)
    }
}

// ---------------------------------------------------------------------------
// Plan labels
// ---------------------------------------------------------------------------

/// `claudeRateLimitTierLabel`.
fn claude_rate_limit_tier_label(rate_limit_tier: &str) -> String {
    let raw = clean_plan_text(rate_limit_tier, &[]);
    if raw.is_empty() {
        return String::new();
    }
    let words: Vec<&str> =
        raw.split_whitespace().filter(|w| !["default", "claude", "ai", "raven"].contains(w)).collect();
    if words.is_empty() {
        return String::new();
    }
    plan_label_from_parts(&[&words.join(" ")])
}

/// `claudePlanLabelFromParts`.
pub fn claude_plan_label_from_parts(subscription_type: &str, rate_limit_tier: &str) -> String {
    let subscription_label = plan_label_from_parts(&[subscription_type]);
    let tier_label = claude_rate_limit_tier_label(rate_limit_tier);
    let tier_lower = tier_label.to_lowercase();
    let label = if subscription_label == "Max" && (tier_lower == "max 5x" || tier_lower == "max 20x") {
        tier_label
    } else if !subscription_label.is_empty() {
        subscription_label
    } else {
        tier_label
    };
    match label.as_str() {
        "Max 5x" => "Max".into(),
        "Max 20x" => "Ultra".into(),
        _ => label,
    }
}

// ---------------------------------------------------------------------------
// Credentials (read-only)
// ---------------------------------------------------------------------------

/// Claude Code's OAuth credentials as one probe sees them.
#[derive(Debug, Clone)]
pub struct ClaudeCredentials {
    /// `env`, `file` or `keychain`.
    pub source: &'static str,
    pub access_token: Secret,
    pub refresh_token: Option<Secret>,
    pub account_label: String,
}

/// `claudeCredentialPath`.
fn claude_credential_path(env: &crate::Env) -> Option<PathBuf> {
    helpers::config_dir(env, "CLAUDE_CONFIG_DIR", ".claude").map(|d| d.join(".credentials.json"))
}

fn str_field(object: &Value, key: &str) -> String {
    match object.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

/// `extractClaudeOauth` + `claudeCredentialsFromOauth`.
fn credentials_from_json(raw: &Value, source: &'static str) -> Option<ClaudeCredentials> {
    let oauth = [raw.get("claudeAiOauth"), raw.get("oauth")]
        .into_iter()
        .flatten()
        .find(|v| !v.is_null() && v.as_bool() != Some(false))
        .unwrap_or(raw);
    let access = str_field(oauth, "accessToken");
    if access.is_empty() {
        return None;
    }
    let refresh = str_field(oauth, "refreshToken");
    Some(ClaudeCredentials {
        source,
        access_token: Secret::new(access),
        refresh_token: (!refresh.is_empty()).then(|| Secret::new(refresh)),
        account_label: claude_plan_label_from_parts(
            &str_field(oauth, "subscriptionType"),
            &str_field(oauth, "rateLimitTier"),
        ),
    })
}

/// `readClaudeCredentials`: env token, the credential file, then (macOS)
/// Claude Code's Keychain item. Never writes any of them.
pub fn read_claude_credentials(env: &crate::Env, read_keychain: bool) -> Result<ClaudeCredentials, ProbeError> {
    if let Some(token) = env_text(env, "CLAUDE_CODE_OAUTH_TOKEN") {
        return Ok(ClaudeCredentials {
            source: "env",
            access_token: Secret::new(token),
            refresh_token: None,
            account_label: String::new(),
        });
    }
    if let Some(path) = claude_credential_path(env) {
        // Unreadable or malformed files are skipped like upstream.
        if let Ok(Some(json)) = sources::read_json_credential_file(&path, "Claude credentials", None)
            && let Some(credentials) = credentials_from_json(json.expose(), "file")
        {
            return Ok(credentials);
        }
    }
    if read_keychain && helpers::platform() == "darwin" {
        // Lookup failures read as "no item" (`.catch(() => '')`).
        if let Ok(Some(text)) = sources::mac_keychain_generic_password(CLAUDE_KEYCHAIN_SERVICE) {
            let json: Value = serde_json::from_str(text.expose())
                .map_err(|_| ProbeError::unavailable("Claude Keychain credentials are not valid JSON"))?;
            if let Some(credentials) = credentials_from_json(&json, "keychain") {
                return Ok(credentials);
            }
        }
    }
    Err(ProbeError::not_configured("Claude credentials not found"))
}

// ---------------------------------------------------------------------------
// Usage mapping (pure)
// ---------------------------------------------------------------------------

fn finite(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok().filter(|f| f.is_finite()),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Null => Some(0.0),
        _ => None,
    }
}

/// `claudeUsageWindowUsedPercent`.
fn used_percent(window: &Value) -> Value {
    alias(window, &["usedPercent", "used_percent"])
        .or_else(|| alias(window, &["utilization", "percent"]))
        .cloned()
        .unwrap_or(Value::Null)
}

fn resets_at(window: &Value) -> Value {
    alias(window, &["resets_at", "resetsAt"]).cloned().unwrap_or(Value::Null)
}

/// `claudeFableWeeklyWindow` (limited-time promo: the "Fable only" cap).
fn fable_weekly_window(usage: &Value) -> Option<Value> {
    let limits = usage.get("limits")?.as_array()?;
    limits.iter().find_map(|entry| {
        if entry.get("kind").and_then(Value::as_str) != Some("weekly_scoped") {
            return None;
        }
        let name = entry.pointer("/scope/model/display_name").and_then(Value::as_str).unwrap_or("").trim();
        if !name.eq_ignore_ascii_case("fable") {
            return None;
        }
        Some(json!({
            "kind": "weekly",
            "label": name,
            "usedPercent": used_percent(entry),
            "resetsAt": resets_at(entry),
            "windowMinutes": CLAUDE_WEEKLY_WINDOW_MINUTES,
        }))
    })
}

/// `claudeSpendMoney`: `{amount_minor, currency, exponent}`.
fn spend_money(value: Option<&Value>) -> Option<(f64, Option<String>)> {
    let value = value.filter(|v| v.is_object())?;
    let minor = finite(alias(value, &["amount_minor", "amountMinor"]))?;
    let scale = finite(alias(value, &["exponent"])).map(|e| 10f64.powf(e)).unwrap_or(100.0);
    let currency = alias(value, &["currency"]).and_then(Value::as_str).unwrap_or("").trim().to_uppercase();
    Some((minor / scale, (!currency.is_empty()).then_some(currency)))
}

/// `claudeExtraUsageMoney`.
fn extra_usage_money(extra: &Value, key: &str) -> Option<f64> {
    let raw = finite(alias(extra, &[key]))?;
    let places = finite(alias(extra, &["decimal_places", "decimalPlaces"])).filter(|p| *p >= 0.0).unwrap_or(2.0);
    Some(raw / 10f64.powf(places))
}

/// `claudeUsageCreditsEnabled`.
pub fn usage_credits_enabled(usage: &Value) -> bool {
    let spend = alias(usage, &["spend"]);
    let extra = alias(usage, &["extra_usage", "extraUsage"]);
    spend.and_then(|s| s.get("enabled")) == Some(&Value::Bool(true))
        || extra.and_then(|e| alias(e, &["is_enabled", "isEnabled"])) == Some(&Value::Bool(true))
}

/// `claudeUsageCreditsWindow`: one `spend` billing window.
fn usage_credits_window(usage: &Value) -> Option<Value> {
    if !usage_credits_enabled(usage) {
        return None;
    }
    let spend = alias(usage, &["spend"]).cloned().unwrap_or(Value::Null);
    let extra = alias(usage, &["extra_usage", "extraUsage"]).cloned().unwrap_or(Value::Null);
    let spend_used = spend_money(spend.get("used"));
    let spend_limit = spend_money(spend.get("limit"));
    let used = match &spend_used {
        Some((amount, _)) => *amount,
        None => extra_usage_money(&extra, "used_credits")?,
    };
    let limit = match &spend_limit {
        Some((amount, _)) => Some(*amount),
        None => extra_usage_money(&extra, "monthly_limit"),
    };
    let currency = spend_used.and_then(|(_, c)| c).unwrap_or_else(|| {
        let c = alias(&extra, &["currency"]).and_then(Value::as_str).unwrap_or("").trim().to_uppercase();
        if c.is_empty() { "USD".into() } else { c }
    });
    Some(json!({
        "kind": "billing",
        "metric": "spend",
        "label": "Usage credits",
        "used": used,
        "limit": limit,
        "currency": currency,
        "showMeter": limit.is_some(),
    }))
}

/// `claudeResetCredits`: live `cedar_ember` reset grants.
fn reset_credits(usage: &Value, now: i64) -> Value {
    let Some(block) = usage.get("cedar_ember").filter(|b| b.is_object()) else { return Value::Null };
    let grants: Vec<&Value> = block
        .get("grants")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|g| g.is_object() && finite(g.get("resets_left")).is_some_and(|n| n > 0.0))
        .filter(|g| match g.get("ends_at").and_then(Value::as_str).and_then(parse_iso_ms) {
            Some(ends) => ends > now,
            None => true,
        })
        .collect();
    if grants.is_empty() {
        return Value::Null;
    }
    let mut expirations: Vec<(i64, Value)> = grants
        .iter()
        .filter_map(|g| {
            let v = g.get("ends_at")?;
            let ms = parse_iso_ms(v.as_str()?)?;
            Some((ms, v.clone()))
        })
        .collect();
    expirations.sort_by_key(|(ms, _)| *ms);
    let expirations: Vec<Value> = expirations.into_iter().map(|(_, v)| v).collect();
    let available: f64 = grants.iter().map(|g| finite(g.get("resets_left")).unwrap_or(0.0).floor()).sum();
    let field = |g: &Value, k: &str| g.get(k).cloned().unwrap_or(Value::Null);
    json!({
        "availableCount": available,
        "nextExpiresAt": expirations.first().cloned().unwrap_or(Value::Null),
        "expirations": expirations,
        "grants": grants.iter().map(|g| json!({
            "id": field(g, "id"),
            "label": field(g, "label"),
            "resetsLeft": field(g, "resets_left"),
            "resetsTotal": field(g, "resets_total"),
            "startsAt": field(g, "starts_at"),
            "endsAt": field(g, "ends_at"),
            "clears": field(g, "clears"),
            "usableNow": field(g, "usable_now"),
            "useRequiresLimit": field(g, "use_requires_limit"),
            "paused": field(g, "paused"),
        })).collect::<Vec<_>>(),
    })
}

/// Identity and metadata for [`map_claude_usage_to_provider`].
#[derive(Debug, Clone, Default)]
pub struct UsageMeta {
    pub account_key: String,
    pub account_label: String,
    pub account_name: String,
    pub account_email: String,
    pub source: String,
    pub updated_at: Option<String>,
    pub now_ms: i64,
}

/// `mapClaudeUsageToProvider`: the OAuth/Web usage body as a wire row.
pub fn map_claude_usage_to_provider(usage: &Value, meta: &UsageMeta) -> Value {
    let mut windows = Vec::new();
    if let Some(session) = alias(usage, &["five_hour", "fiveHour"]) {
        windows.push(json!({
            "kind": "session",
            "usedPercent": used_percent(session),
            "resetsAt": resets_at(session),
            "windowMinutes": CLAUDE_SESSION_WINDOW_MINUTES,
        }));
    }
    if let Some(weekly) = alias(usage, &["seven_day", "sevenDay"]) {
        windows.push(json!({
            "kind": "weekly",
            "usedPercent": used_percent(weekly),
            "resetsAt": resets_at(weekly),
            "windowMinutes": CLAUDE_WEEKLY_WINDOW_MINUTES,
        }));
    }
    windows.extend(fable_weekly_window(usage));
    windows.extend(usage_credits_window(usage));
    json!({
        "provider": "claude",
        "accountKey": meta.account_key,
        "accountLabel": meta.account_label,
        "accountName": meta.account_name,
        "accountEmail": meta.account_email,
        "source": if meta.source.is_empty() { "oauth" } else { meta.source.as_str() },
        "status": "ok",
        "updatedAt": meta.updated_at,
        "windows": windows,
        "resetCredits": reset_credits(usage, meta.now_ms),
    })
}

// ---------------------------------------------------------------------------
// OAuth identity
// ---------------------------------------------------------------------------

/// A resolved OAuth account identity.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeIdentity {
    pub account_key: String,
    pub account_email: String,
    pub account_name: String,
}

fn identity_unavailable(message: &str) -> ProbeError {
    ProbeError::unavailable(message).with_code(CLAUDE_IDENTITY_UNAVAILABLE)
}

/// `claudeStableIdentity`.
fn stable_identity(account_id: &str, organization_id: &str, email: &str) -> String {
    match (account_id.is_empty(), organization_id.is_empty()) {
        (false, false) => format!("account:{account_id}:organization:{organization_id}"),
        (false, true) => format!("account:{account_id}"),
        (true, false) => format!("organization:{organization_id}"),
        (true, true) => email.to_string(),
    }
}

/// `claudeOauthAccountIdentity`: the profile's stable identity.
pub fn oauth_account_identity(profile: &Value) -> Result<ClaudeIdentity, ProbeError> {
    let account = helpers::object_or_null(profile, "account");
    let organization = helpers::object_or_null(profile, "organization");
    let first = |pairs: &[(&Value, &str)]| {
        pairs.iter().map(|(o, k)| helpers::text_of(o, &[*k])).find(|s| !s.is_empty()).unwrap_or_default()
    };
    let account_id = first(&[(account, "uuid"), (account, "id"), (profile, "account_uuid")]);
    let organization_id = first(&[(organization, "uuid"), (organization, "id"), (profile, "organization_uuid")]);
    let email =
        first(&[(account, "email"), (account, "email_address"), (profile, "email"), (profile, "email_address")])
            .to_lowercase();
    let name = first(&[
        (account, "display_name"),
        (account, "full_name"),
        (account, "name"),
        (organization, "display_name"),
        (organization, "name"),
    ]);
    let stable = stable_identity(&account_id, &organization_id, &email);
    if stable.is_empty() {
        return Err(identity_unavailable("Claude profile did not include a stable account identity"));
    }
    Ok(ClaudeIdentity { account_key: hash_key(&["claude-account", &stable]), account_email: email, account_name: name })
}

/// `claudeOauthIdentityFingerprint`.
fn identity_fingerprint(credentials: &ClaudeCredentials) -> String {
    let secret = credentials.refresh_token.as_ref().unwrap_or(&credentials.access_token);
    hash_key(&["claude-oauth-identity-cache", credentials.source, secret.expose()])
}

/// The identity cache in `providerRuntimeState` (an LRU of at most 16
/// fingerprints, oldest first).
struct IdentityCache<'a> {
    state: &'a ProviderRuntimeState,
}

impl IdentityCache<'_> {
    fn entries(&self) -> Vec<Value> {
        match self.state.get(CLAUDE_IDENTITY_CACHE_STATE_KEY) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        }
    }

    /// `claudeCachedIdentity` (touches the entry like a Map re-insert).
    fn get(&self, fingerprint: &str, now: i64, allow_stale: bool) -> Option<ClaudeIdentity> {
        let mut entries = self.entries();
        let index = entries.iter().position(|e| e["fingerprint"] == fingerprint)?;
        let entry = entries.remove(index);
        entries.push(entry.clone());
        self.state.set(CLAUDE_IDENTITY_CACHE_STATE_KEY, Value::Array(entries));
        let resolved = entry["resolvedAt"].as_i64().unwrap_or(0);
        if !allow_stale && now - resolved > CLAUDE_IDENTITY_CACHE_TTL_MS {
            return None;
        }
        let text = |k: &str| entry["identity"][k].as_str().unwrap_or("").to_string();
        Some(ClaudeIdentity {
            account_key: text("accountKey"),
            account_email: text("accountEmail"),
            account_name: text("accountName"),
        })
    }

    /// `cacheClaudeIdentity` (OAuth entries carry no organization, so no
    /// account key is carried over).
    fn put(&self, fingerprint: &str, identity: &ClaudeIdentity, now: i64) {
        if identity.account_key.is_empty() {
            return;
        }
        let mut entries: Vec<Value> = self.entries().into_iter().filter(|e| e["fingerprint"] != fingerprint).collect();
        entries.push(json!({
            "fingerprint": fingerprint,
            "identity": {
                "accountKey": identity.account_key,
                "accountEmail": identity.account_email,
                "accountName": identity.account_name,
            },
            "resolvedAt": now,
        }));
        while entries.len() > CLAUDE_IDENTITY_CACHE_MAX_ENTRIES {
            entries.remove(0);
        }
        self.state.set(CLAUDE_IDENTITY_CACHE_STATE_KEY, Value::Array(entries));
    }
}

fn call_claude_usage(ctx: &ProbeContext, token: &Secret) -> Result<Value, ProbeError> {
    let auth = format!("Bearer {}", token.expose());
    ctx.http
        .get_json(
            &format!("{CLAUDE_USAGE_URL}?{CLAUDE_RESET_GRANTS_QUERY}"),
            &[
                ("accept", "application/json"),
                ("authorization", &auth),
                ("anthropic-beta", "oauth-2025-04-20"),
                ("user-agent", CLAUDE_CLI_USER_AGENT),
            ],
            &JsonOptions::default(),
        )
        .map_err(|e| e.with_stage("oauth-usage"))
}

fn call_claude_profile(ctx: &ProbeContext, token: &Secret) -> Result<Value, ProbeError> {
    let auth = format!("Bearer {}", token.expose());
    let agent = token_monitor_user_agent();
    ctx.http
        .get_json(
            CLAUDE_PROFILE_URL,
            &[("accept", "application/json"), ("authorization", &auth), ("user-agent", &agent)],
            &JsonOptions::default(),
        )
        .map_err(|e| e.with_stage("oauth-profile"))
}

/// `resolveClaudeOauthIdentity`.
fn resolve_oauth_identity(
    credentials: &ClaudeCredentials,
    ctx: &ProbeContext,
    now: i64,
) -> Result<ClaudeIdentity, ProbeError> {
    let cache = IdentityCache { state: &ctx.runtime_state };
    let fingerprint = identity_fingerprint(credentials);
    if let Some(fresh) = cache.get(&fingerprint, now, false) {
        return Ok(fresh);
    }
    let stale = cache.get(&fingerprint, now, true);
    let resolved = call_claude_profile(ctx, &credentials.access_token).and_then(|p| oauth_account_identity(&p));
    match resolved {
        Ok(identity) => {
            cache.put(&fingerprint, &identity, now);
            Ok(identity)
        }
        Err(error) => {
            if let Some(stale) = stale {
                return Ok(stale);
            }
            if error.code == CLAUDE_IDENTITY_UNAVAILABLE {
                return Err(error);
            }
            Err(identity_unavailable("Claude profile lookup failed").with_cause(error))
        }
    }
}

/// The read-only half of upstream's delegated refresh: re-read Claude
/// Code's credentials and accept them only if Claude Code has renewed the
/// token since. Nothing is spawned or written.
fn reread_renewed_credentials(
    current: &ClaudeCredentials,
    ctx: &ProbeContext,
    read_keychain: bool,
) -> Result<ClaudeCredentials, ProbeError> {
    let fresh = read_claude_credentials(&ctx.env, read_keychain).map_err(|e| e.with_stage("oauth-refresh"))?;
    if fresh.access_token == current.access_token {
        return Err(ProbeError::unauthorized("Claude Code did not refresh the OAuth token").with_stage("oauth-refresh"));
    }
    Ok(fresh)
}

/// `fetchClaudeLimits` (OAuth lane): one row for Claude Code's account.
pub fn fetch_claude_oauth_limits(ctx: &ProbeContext, read_keychain: bool) -> Result<Value, ProbeError> {
    let now = now_ms();
    let mut credentials = read_claude_credentials(&ctx.env, read_keychain).map_err(|e| e.with_stage("credentials"))?;
    ctx.cancel.check()?;
    let usage = match call_claude_usage(ctx, &credentials.access_token) {
        Ok(usage) => usage,
        Err(error) if error.status == LimitStatus::Unauthorized.as_str() => {
            credentials = reread_renewed_credentials(&credentials, ctx, read_keychain)?;
            call_claude_usage(ctx, &credentials.access_token)?
        }
        Err(error) => return Err(error),
    };
    ctx.cancel.check()?;
    let identity = match resolve_oauth_identity(&credentials, ctx, now) {
        Ok(identity) => identity,
        Err(error) if error.cause.as_ref().is_some_and(|c| c.status == LimitStatus::Unauthorized.as_str()) => {
            credentials = reread_renewed_credentials(&credentials, ctx, read_keychain)?;
            resolve_oauth_identity(&credentials, ctx, now)?
        }
        Err(error) => return Err(error),
    };
    Ok(map_claude_usage_to_provider(
        &usage,
        &UsageMeta {
            account_key: identity.account_key,
            account_email: identity.account_email,
            account_name: identity.account_name,
            account_label: credentials.account_label.clone(),
            source: "oauth".into(),
            updated_at: Some(iso_from_ms(now)),
            now_ms: now,
        },
    ))
}

// ---------------------------------------------------------------------------
// Account-level wrapper
// ---------------------------------------------------------------------------

fn row_text(row: &Value, key: &str) -> String {
    row.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// `fetchClaudeAccountsLimits` without the Web accounts: the automatic
/// OAuth lane, scope filtering and retirement of vanished identities.
fn fetch_claude_accounts_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    read_keychain: bool,
) -> Result<Vec<Value>, ProbeError> {
    let scope = options.refresh_scope.as_ref().filter(|s| s.provider.is_empty() || s.provider == "claude");
    let scope_id = scope.map(|s| s.account_id.clone()).unwrap_or_default();
    let scope_field: Option<(&str, String)> = scope.and_then(|s| {
        [("accountKey", &s.account_key), ("accountEmail", &s.account_email), ("accountName", &s.account_name)]
            .into_iter()
            .find(|(_, v)| !v.is_empty())
            .map(|(k, v)| (k, v.clone()))
    });
    let matches_scope = |row: &Value| match &scope_field {
        None => true,
        Some((field, value)) => row_text(row, field).to_lowercase() == value.to_lowercase(),
    };
    let has_previous = options.previous_limits.iter().any(|p| p.provider == "claude");
    if scope_field.is_none() && scope_id.is_empty() && !has_previous {
        return fetch_claude_oauth_limits(ctx, read_keychain).map(|row| vec![row]).inspect_err(|error| {
            ctx.note_failure(error, "oauth", &error.stage);
        });
    }

    // Saved Web accounts would be dispatched here (not ported yet), so an
    // account-id scope (which names a Web account) reads nothing locally.
    let mut rows: Vec<Value> = Vec::new();
    let mut local: Option<Value> = None;
    if scope_id.is_empty() {
        match fetch_claude_oauth_limits(ctx, read_keychain) {
            Ok(row) => local = Some(row),
            Err(error) => {
                if error.is_abort() {
                    return Err(error);
                }
                ctx.note_failure(&error, "oauth", &error.stage);
                local =
                    Some(json!({ "provider": "claude", "status": error.provider_status().as_str(), "windows": [] }));
            }
        }
        rows.extend(local.clone());
    }
    let local_status = local.as_ref().map(|r| row_text(r, "status")).unwrap_or_default();
    let local_identity_missing = local_status == "notConfigured";
    let represented: Vec<String> = rows.iter().map(|r| row_text(r, "accountKey")).filter(|k| !k.is_empty()).collect();
    if scope_field.is_none() && scope_id.is_empty() {
        for previous in &options.previous_limits {
            if previous.provider != "claude"
                || previous.account_key.is_empty()
                || represented.contains(&previous.account_key)
            {
                continue;
            }
            // No Web account failed unidentified (none were read), so a
            // vanished Web identity retires like upstream's empty Web list.
            let retired = previous.source == "web" || local_status == "ok" || local_identity_missing;
            if retired {
                rows.push(json!({ "provider": "claude", "accountKey": previous.account_key, "removed": true }));
            }
        }
    }
    let removed = |r: &Value| r.get("removed") == Some(&Value::Bool(true));
    let keyed = |r: &Value| !row_text(r, "accountKey").is_empty();
    let mut result: Vec<Value> = if rows.iter().any(|r| keyed(r) && !removed(r)) {
        rows.iter().filter(|r| keyed(r)).cloned().collect()
    } else {
        let mut out: Vec<Value> = rows.iter().filter(|r| removed(r)).cloned().collect();
        out.extend(rows.iter().find(|r| !removed(r)).cloned());
        out
    };
    if let Some((field, value)) = &scope_field {
        result.retain(|r| matches_scope(r));
        if result.is_empty() {
            let mut row = Map::new();
            row.insert("provider".into(), json!("claude"));
            row.insert((*field).into(), json!(value));
            if local_status == "ok" || local_identity_missing {
                row.insert("removed".into(), json!(true));
            } else {
                row.insert("status".into(), json!("unavailable"));
                row.insert("windows".into(), json!([]));
            }
            result.push(Value::Object(row));
        }
    }
    // Removals go last, like upstream's `[...providers, ...removals]`.
    let (removals, mut providers): (Vec<Value>, Vec<Value>) = result.into_iter().partition(removed);
    providers.extend(removals);
    Ok(providers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};
    use std::sync::Arc;
    use tm_core::limits::normalize_limit_provider;
    use tm_core::limits::{LimitProvider, RefreshScope};

    const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage?cedar_ember=1";

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-claude-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_with_config(dir: &std::path::Path) -> Env {
        let mut env = Env::new();
        env.insert("HOME".into(), dir.display().to_string());
        env.insert("CLAUDE_CONFIG_DIR".into(), dir.display().to_string());
        env
    }

    fn write_credentials(dir: &std::path::Path, body: &Value) {
        std::fs::write(dir.join(".credentials.json"), serde_json::to_vec(body).unwrap()).unwrap();
    }

    fn profile() -> Value {
        json!({
            "account": { "uuid": "account-default", "email": "Owner@Example.com" },
            "organization": { "uuid": "organization-default", "name": "Example Workspace" }
        })
    }

    fn normalized(row: &Value) -> LimitProvider {
        normalize_limit_provider(row).expect("row normalizes")
    }

    fn usage_payload(extra: Value) -> Value {
        let mut base = json!({
            "five_hour": { "utilization": 30, "resets_at": "2026-07-27T10:50:00.800650+00:00" },
            "seven_day": { "utilization": 42, "resets_at": "2026-07-31T10:00:00.800673+00:00" }
        });
        if let (Some(b), Some(e)) = (base.as_object_mut(), extra.as_object()) {
            b.extend(e.clone());
        }
        base
    }

    #[test]
    fn plan_labels_follow_upstream() {
        assert_eq!(claude_plan_label_from_parts("max", "default_claude_max_5x"), "Max");
        assert_eq!(claude_plan_label_from_parts("max", "default_claude_max_20x"), "Ultra");
        assert_eq!(claude_plan_label_from_parts("pro", ""), "Pro");
        assert_eq!(claude_plan_label_from_parts("", "default_raven"), "");
        assert_eq!(claude_plan_label_from_parts("", ""), "");
    }

    #[test]
    fn maps_camel_case_and_fractional_windows() {
        let row = map_claude_usage_to_provider(
            &json!({
                "fiveHour": { "utilization": 0.99, "resetsAt": "2026-06-11T05:00:00Z" },
                "sevenDay": { "utilization": 0, "resetsAt": "2026-06-18T00:00:00Z" }
            }),
            &UsageMeta::default(),
        );
        let p = normalized(&row);
        assert_eq!(p.source, "oauth");
        assert_eq!(p.windows.len(), 2);
        assert_eq!(p.windows[0].used_percent, Some(0.99));
        assert_eq!(p.windows[0].remaining_percent, Some(99.01));
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-06-11T05:00:00.000Z"));
        assert_eq!(p.windows[0].window_minutes, Some(300.0));
        assert_eq!(p.windows[1].remaining_percent, Some(100.0));
        assert_eq!(p.windows[1].window_minutes, Some(10080.0));
    }

    #[test]
    fn idle_session_without_reset_is_kept_and_null_session_is_omitted() {
        let p = normalized(&map_claude_usage_to_provider(
            &json!({ "five_hour": { "utilization": 0, "resets_at": null }, "seven_day": { "utilization": 12, "resets_at": "2026-06-18T10:00:00Z" } }),
            &UsageMeta::default(),
        ));
        assert_eq!(p.windows[0].remaining_percent, Some(100.0));
        assert_eq!(p.windows[0].resets_at, None);
        let p = normalized(&map_claude_usage_to_provider(
            &json!({ "five_hour": null, "seven_day": { "utilization": 12, "resets_at": "2026-06-18T10:00:00Z" } }),
            &UsageMeta::default(),
        ));
        assert_eq!(p.windows.len(), 1);
        assert_eq!(p.windows[0].window_minutes, Some(10080.0));
    }

    #[test]
    fn fable_scoped_weekly_window() {
        let usage = json!({
            "five_hour": { "utilization": 96, "resets_at": "2026-07-02T14:00:00Z" },
            "seven_day": { "utilization": 22, "resets_at": "2026-07-03T10:00:00Z" },
            "limits": [
                { "kind": "weekly_all", "group": "weekly", "percent": 22, "resets_at": "2026-07-03T10:00:00Z", "scope": null },
                { "kind": "weekly_scoped", "group": "weekly", "percent": 3, "resets_at": "2026-07-03T10:00:00Z",
                  "scope": { "model": { "id": null, "display_name": "Opus" }, "surface": null } },
                { "kind": "weekly_scoped", "group": "weekly", "percent": 1, "resets_at": "2026-07-03T09:59:59Z",
                  "scope": { "model": { "id": null, "display_name": "Fable" }, "surface": null } }
            ]
        });
        let p = normalized(&map_claude_usage_to_provider(&usage, &UsageMeta::default()));
        let labels: Vec<(&str, Option<f64>)> = p.windows.iter().map(|w| (w.label.as_str(), w.window_minutes)).collect();
        assert_eq!(labels, [("", Some(300.0)), ("", Some(10080.0)), ("Fable", Some(10080.0))]);
        assert_eq!(p.windows[2].used_percent, Some(1.0));
        assert_eq!(p.windows[2].resets_at.as_deref(), Some("2026-07-03T09:59:59.000Z"));
    }

    #[test]
    fn usage_credits_windows() {
        let spend = |p: &LimitProvider| {
            p.windows
                .iter()
                .find(|w| w.metric.map(|m| format!("{m:?}").to_lowercase()) == Some("spend".into()))
                .cloned()
        };
        let off = normalized(&map_claude_usage_to_provider(
            &usage_payload(json!({
                "extra_usage": { "is_enabled": false, "monthly_limit": null, "used_credits": null },
                "spend": { "enabled": false, "used": { "amount_minor": 0, "currency": "USD", "exponent": 2 }, "limit": null, "percent": 0 }
            })),
            &UsageMeta::default(),
        ));
        assert!(spend(&off).is_none());
        assert_eq!(off.windows.len(), 2);

        let metered = normalized(&map_claude_usage_to_provider(
            &usage_payload(json!({
                "extra_usage": { "is_enabled": true, "monthly_limit": 2000, "used_credits": 235, "currency": "USD", "decimal_places": 2 },
                "spend": { "enabled": true, "used": { "amount_minor": 235, "currency": "USD", "exponent": 2 },
                           "limit": { "amount_minor": 2000, "currency": "USD", "exponent": 2 }, "percent": 12 }
            })),
            &UsageMeta::default(),
        ));
        let w = spend(&metered).unwrap();
        assert_eq!((w.used, w.limit, w.used_percent), (Some(2.35), Some(20.0), Some(11.75)));

        let unlimited = normalized(&map_claude_usage_to_provider(
            &usage_payload(json!({
                "spend": { "enabled": true, "used": { "amount_minor": 235, "currency": "USD", "exponent": 2 }, "limit": null, "percent": 0 }
            })),
            &UsageMeta::default(),
        ));
        let w = spend(&unlimited).unwrap();
        assert_eq!((w.used, w.limit, w.used_percent), (Some(2.35), None, None));

        let yen = map_claude_usage_to_provider(
            &usage_payload(json!({
                "extra_usage": { "is_enabled": true, "monthly_limit": 2000, "used_credits": 235, "currency": "JPY", "decimal_places": 0 }
            })),
            &UsageMeta::default(),
        );
        let raw = yen["windows"].as_array().unwrap().last().unwrap().clone();
        assert_eq!(
            (raw["used"].as_f64(), raw["limit"].as_f64(), raw["currency"].as_str()),
            (Some(235.0), Some(2000.0), Some("JPY"))
        );
    }

    #[test]
    fn reset_grants() {
        let now = parse_iso_ms("2030-01-02T00:00:00Z").unwrap();
        let usage = usage_payload(json!({ "cedar_ember": { "grants": [
            { "id": "later-promo", "label": "Later promo reset", "resets_left": 2, "resets_total": 2,
              "starts_at": "2030-01-01T00:00:00Z", "ends_at": "2030-02-01T00:00:00Z", "clears": ["seven_day"],
              "usable_now": true, "use_requires_limit": false, "paused": false },
            { "id": "launch-promo", "label": "Launch promo reset", "resets_left": 1, "resets_total": 1,
              "starts_at": "2030-01-01T00:00:00Z", "ends_at": "2030-01-15T00:00:00Z",
              "clears": ["five_hour", "seven_day", "seven_day_overage_included"],
              "usable_now": true, "use_requires_limit": false, "paused": false },
            { "id": "spent", "resets_left": 0, "ends_at": "2030-01-15T00:00:00Z" },
            { "id": "lapsed", "resets_left": 1, "ends_at": "2020-01-15T00:00:00Z" }
        ] } }));
        let p = normalized(&map_claude_usage_to_provider(&usage, &UsageMeta { now_ms: now, ..Default::default() }));
        let rc = p.reset_credits.unwrap();
        assert_eq!(rc.available_count, Some(3));
        assert_eq!(rc.next_expires_at.as_deref(), Some("2030-01-15T00:00:00.000Z"));
        assert_eq!(rc.expirations, ["2030-01-15T00:00:00.000Z", "2030-02-01T00:00:00.000Z"]);
        assert_eq!(rc.grants.len(), 2);
        assert_eq!(rc.grants[1].id.as_deref(), Some("launch-promo"));
        assert_eq!(rc.grants[1].clears.len(), 3);
        assert_eq!(rc.grants[1].usable_now, Some(true));
        for cedar in [Value::Null, json!({}), json!({ "grants": [] })] {
            let p = normalized(&map_claude_usage_to_provider(
                &usage_payload(json!({ "cedar_ember": cedar })),
                &UsageMeta::default(),
            ));
            assert!(p.reset_credits.is_none());
        }
    }

    #[test]
    fn credentials_from_file_env_and_missing() {
        let dir = scratch("creds");
        let env = env_with_config(&dir);
        let err = read_claude_credentials(&env, false).unwrap_err();
        assert_eq!(err.status, "notConfigured");
        write_credentials(
            &dir,
            &json!({ "claudeAiOauth": {
            "accessToken": "file-access", "refreshToken": "file-refresh",
            "subscriptionType": "max", "rateLimitTier": "default_claude_max_5x" } }),
        );
        let c = read_claude_credentials(&env, false).unwrap();
        assert_eq!((c.source, c.access_token.expose(), c.account_label.as_str()), ("file", "file-access", "Max"));
        let mut with_token = env.clone();
        with_token.insert("CLAUDE_CODE_OAUTH_TOKEN".into(), " env-token ".into());
        let c = read_claude_credentials(&with_token, false).unwrap();
        assert_eq!((c.source, c.access_token.expose()), ("env", "env-token"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn oauth_fixture(
        dir: &std::path::Path,
        usage: Value,
        profile_status: u16,
    ) -> (Arc<FixtureTransport>, ProbeContext) {
        write_credentials(
            dir,
            &json!({ "claudeAiOauth": {
            "accessToken": "stable-access", "refreshToken": "stable-refresh", "subscriptionType": "pro" } }),
        );
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(USAGE_URL, 200, &usage);
        fixtures.respond_json(CLAUDE_PROFILE_URL, profile_status, &profile());
        let ctx = ProbeContext::for_test(env_with_config(dir), fixtures.clone());
        (fixtures, ctx)
    }

    #[test]
    fn oauth_fetch_sends_cli_agent_and_caches_identity() {
        let dir = scratch("oauth");
        let (fixtures, ctx) = oauth_fixture(
            &dir,
            json!({ "five_hour": { "utilization": 12, "resets_at": "2026-07-25T05:00:00Z" } }),
            200,
        );
        let provider = ClaudeLimits::without_keychain();
        let rows = provider.fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(rows.len(), 1);
        let p = normalized(&rows[0]);
        assert_eq!(
            p.account_key,
            hash_key(&["claude-account", "account:account-default:organization:organization-default"])
        );
        assert_eq!(
            (p.account_email.as_str(), p.account_name.as_str(), p.account_label.as_str()),
            ("owner@example.com", "Example Workspace", "Pro")
        );
        {
            let requests = fixtures.requests.lock().unwrap();
            let usage = requests.iter().find(|r| r.url == USAGE_URL).unwrap();
            let header = |n: &str| usage.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap();
            assert_eq!(header("user-agent"), CLAUDE_CLI_USER_AGENT);
            assert_eq!(header("authorization"), "Bearer stable-access");
            assert_eq!(header("anthropic-beta"), "oauth-2025-04-20");
        }
        // A profile outage keeps the cached identity.
        fixtures.respond(CLAUDE_PROFILE_URL, Ok(Response::new(503, Vec::new(), Vec::new())));
        let again = provider.fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(normalized(&again[0]).account_key, p.account_key);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn profile_failure_without_cache_is_identity_unavailable() {
        let dir = scratch("noid");
        let (_fixtures, ctx) = oauth_fixture(&dir, json!({ "five_hour": { "utilization": 12 } }), 503);
        let err = ClaudeLimits::without_keychain().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!((err.status.as_str(), err.code.as_str()), ("unavailable", CLAUDE_IDENTITY_UNAVAILABLE));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unauthorized_without_renewed_credentials_never_refreshes() {
        let dir = scratch("unauth");
        write_credentials(&dir, &json!({ "claudeAiOauth": { "accessToken": "stable-access" } }));
        let fixtures = FixtureTransport::new();
        fixtures.respond(USAGE_URL, Ok(Response::new(401, Vec::new(), Vec::new())));
        let ctx = ProbeContext::for_test(env_with_config(&dir), fixtures.clone());
        let before = std::fs::read(dir.join(".credentials.json")).unwrap();
        let err = ClaudeLimits::without_keychain().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!(err.status, "unauthorized");
        assert_eq!(std::fs::read(dir.join(".credentials.json")).unwrap(), before);
        assert!(fixtures.requests.lock().unwrap().iter().all(|r| r.url.starts_with("https://api.anthropic.com/")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn signed_out_retires_previous_rows_and_scopes_filter() {
        let dir = scratch("retire");
        let ctx = ProbeContext::for_test(env_with_config(&dir), FixtureTransport::new());
        let previous = normalized(
            &json!({ "provider": "claude", "accountKey": "old-key", "status": "ok", "source": "oauth", "windows": [] }),
        );
        let options = ProbeOptions { previous_limits: vec![previous], ..Default::default() };
        let rows = ClaudeLimits::without_keychain().fetch(&options, &ctx).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["status"], "notConfigured");
        assert_eq!(rows[1], json!({ "provider": "claude", "accountKey": "old-key", "removed": true }));

        let scoped = ProbeOptions {
            refresh_scope: Some(RefreshScope { account_key: "old-key".into(), ..RefreshScope::provider("claude") }),
            ..options
        };
        let rows = ClaudeLimits::without_keychain().fetch(&scoped, &ctx).unwrap();
        assert_eq!(rows, vec![json!({ "provider": "claude", "accountKey": "old-key", "removed": true })]);

        // Cold start with nothing configured surfaces the error.
        let err = ClaudeLimits::without_keychain().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!(err.provider_status(), LimitStatus::NotConfigured);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declaration_is_valid() {
        assert!(declaration().validate().is_ok());
        assert_eq!(declaration().products(), ["claude"]);
    }
}
