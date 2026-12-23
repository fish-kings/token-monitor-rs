//! Claude limits (upstream `src/shared/providers/claude/{account,limits,probe,webAccounts}.js`).
//!
//! Lanes:
//! - OAuth (automatic): Claude Code's credentials (`CLAUDE_CODE_OAUTH_TOKEN`,
//!   `$CLAUDE_CONFIG_DIR|~/.claude/.credentials.json`, the macOS Keychain
//!   item `Claude Code-credentials`, all read-only), the OAuth usage endpoint
//!   (with reset grants), the OAuth profile identity and its cache.
//! - CLI fallback: `claude auth status --json`, then `claude -p /usage`
//!   (2.1.178+) or the Python PTY `/usage` probe in a private, pinned
//!   directory (`rs-claude-probe`), parsed by `parseClaudeCliUsageText`.
//! - Web (cookie): a pasted claude.ai `sessionKey` (legacy `claudeWebCookie`
//!   or saved accounts), organizations / usage / account / prepaid credits,
//!   session rotation persisted into this app's own store.
//!
//! Deliberately not ported (privacy rule: never refresh-and-rewrite another
//! tool's credentials): upstream's OAuth token refresh — on macOS the
//! delegated `claude /status` PTY run whose purpose is to make Claude Code
//! rewrite its Keychain item (`touchClaudeAuthPath`, limits.js:2305), and
//! elsewhere `refreshClaudeAccessToken` + `writeClaudeCredentials`
//! (limits.js:595–669), which rewrites `.credentials.json`. After a 401 the
//! credentials are only re-read once in case Claude Code renewed them.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Map, Value, json};
use tm_core::limits::model::{DeviceLimits, aggregate_limits};
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};
use tm_core::limits::{LimitStatus, LimitsSummary, WindowMetric};

use super::helpers::{self, alias, clean_plan_text, env_text, plan_label_from_parts};
use crate::account_slots::merged_owner_accounts;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::credentials::Secret;
use crate::credentials::sources;
use crate::error::ProbeError;
use crate::http::{
    BROWSER_USER_AGENT, DEFAULT_FETCH_TIMEOUT_MS, JsonOptions, Request, Response, check_response,
    token_monitor_user_agent,
};
use crate::provider::{CredentialRenewal, LimitsProvider, ProbeContext, ProbeOptions, ProviderRuntimeState};

pub const CLAUDE_USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
pub const CLAUDE_PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
pub const CLAUDE_WEB_BASE_URL: &str = "https://claude.ai";
const CLAUDE_PREPAID_CACHE_TTL_MS: i64 = 10 * 60 * 1000;
const CLAUDE_PREPAID_IDLE_TTL_FACTOR: i64 = 6;
const CLAUDE_PREPAID_CACHE_STATE_KEY: &str = "claude.prepaid-cache";
/// `claudeAccountTimeoutMs` / `claudeLocalAccountTimeoutMs`.
const CLAUDE_ACCOUNT_TIMEOUT_MS: u64 = 45_000;
const CLAUDE_LOCAL_ACCOUNT_TIMEOUT_MS: u64 = 120_000;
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
/// `rsAllowClaudeCliFallback`: the user opted into the CLI `/usage` lane.
pub const ALLOW_CLI_FALLBACK_SETTING: &str = "rsAllowClaudeCliFallback";
/// `claudeIdentityUnavailable().code`.
pub const CLAUDE_IDENTITY_UNAVAILABLE: &str = "CLAUDE_IDENTITY_UNAVAILABLE";

/// The Claude provider.
pub struct ClaudeLimits {
    /// `deps.readMacKeychain !== false` (tests turn the Keychain off).
    read_keychain: bool,
    /// The CLI `/usage` fallback (`None`: off, unit tests).
    cli: Option<Arc<dyn ClaudeCliRunner>>,
}

impl Default for ClaudeLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl ClaudeLimits {
    pub fn new() -> Self {
        ClaudeLimits { read_keychain: true, cli: Some(Arc::new(SystemClaudeCli)) }
    }

    /// A provider that never consults the macOS Keychain or spawns the CLI
    /// (unit tests).
    pub fn without_keychain() -> Self {
        ClaudeLimits { read_keychain: false, cli: None }
    }

    /// The same provider with a scripted CLI (unit tests).
    pub fn with_cli(mut self, cli: Arc<dyn ClaudeCliRunner>) -> Self {
        self.cli = Some(cli);
        self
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
        fetch_claude_accounts_limits(options, ctx, self)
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

/// `wslClaudeCredentialPaths`: each running distribution's
/// `/home/<user>/.claude/.credentials.json` (Windows only).
fn wsl_claude_credential_paths(cancel: &crate::probe::CancelToken) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    for distro in crate::cli_env::list_running_wsl_distros(cancel) {
        let home = format!("\\\\wsl$\\{distro}\\home");
        let Ok(users) = std::fs::read_dir(&home) else { continue };
        for user in users.flatten() {
            paths.push(PathBuf::from(format!(
                "{home}\\{}\\.claude\\.credentials.json",
                user.file_name().to_string_lossy()
            )));
        }
    }
    paths
}

/// `rankClaudeCredentialFiles`: the native file plus (Windows, no
/// `CLAUDE_CONFIG_DIR`) the WSL homes', newest first; missing ones dropped.
fn rank_claude_credential_files(env: &crate::Env, cancel: &crate::probe::CancelToken) -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = claude_credential_path(env).into_iter().collect();
    if helpers::platform() == "win32" && helpers::env_text(env, "CLAUDE_CONFIG_DIR").is_none() {
        candidates.extend(wsl_claude_credential_paths(cancel));
    }
    let mut stamped: Vec<(std::time::SystemTime, PathBuf)> = candidates
        .into_iter()
        .filter_map(|p| Some((std::fs::metadata(&p).ok()?.modified().unwrap_or(std::time::UNIX_EPOCH), p)))
        .collect();
    stamped.sort_by_key(|s| std::cmp::Reverse(s.0));
    stamped.into_iter().map(|(_, p)| p).collect()
}

/// `windowsCredentialTargetCandidates`.
fn windows_credential_targets(service: &str, env: &crate::Env) -> Vec<String> {
    let mut out = vec![service.to_string()];
    for key in ["USER", "USERNAME"] {
        if let Some(value) = helpers::env_text(env, key) {
            out.push(format!("{service}:{value}"));
            out.push(format!("{service}/{value}"));
        }
    }
    helpers::unique_strings(out)
}

/// `decodeWindowsCredentialBlob`: UTF-8 or UTF-16LE, whichever reads as
/// the JSON credential.
pub fn decode_windows_credential_blob(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return String::new();
    }
    let utf8 = String::from_utf8_lossy(bytes).trim_end_matches('\0').trim().to_string();
    let utf16 = if bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_string()
    } else {
        String::new()
    };
    let looks = |t: &str| t.trim_start().starts_with(['{', '[']) || t.contains("accessToken");
    if looks(&utf8) {
        utf8
    } else if looks(&utf16) {
        utf16
    } else if !utf8.is_empty() {
        utf8
    } else {
        utf16
    }
}

/// `readWindowsCredentialSecret`: Claude Code's generic credential in the
/// Windows Credential Manager (read-only; compile-checked, unverified on a
/// Windows machine).
#[cfg(windows)]
fn read_windows_credential(service: &str, env: &crate::Env) -> Option<String> {
    for target in windows_credential_targets(service, env) {
        let Ok(entry) = keyring::Entry::new_with_target(&target, service, service) else { continue };
        if let Ok(bytes) = entry.get_secret() {
            let text = decode_windows_credential_blob(&bytes);
            if !text.is_empty() {
                return Some(text);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn read_windows_credential(service: &str, env: &crate::Env) -> Option<String> {
    let _ = windows_credential_targets(service, env);
    None
}

/// `readClaudeCredentials`: env token, the credential files (native and
/// WSL, newest first), the Windows Credential Manager, then (macOS) Claude
/// Code's Keychain item. Never writes any of them.
pub fn read_claude_credentials(env: &crate::Env, read_keychain: bool) -> Result<ClaudeCredentials, ProbeError> {
    if let Some(token) = env_text(env, "CLAUDE_CODE_OAUTH_TOKEN") {
        return Ok(ClaudeCredentials {
            source: "env",
            access_token: Secret::new(token),
            refresh_token: None,
            account_label: String::new(),
        });
    }
    for path in rank_claude_credential_files(env, &crate::probe::CancelToken::new()) {
        // Unreadable or malformed files are skipped like upstream.
        if let Ok(Some(json)) = sources::read_json_credential_file(&path, "Claude credentials", None)
            && let Some(credentials) = credentials_from_json(json.expose(), "file")
        {
            return Ok(credentials);
        }
    }
    if read_keychain
        && helpers::platform() == "win32"
        && let Some(text) = read_windows_credential(CLAUDE_KEYCHAIN_SERVICE, env)
        && let Ok(json) = serde_json::from_str::<Value>(&text)
        && let Some(credentials) = credentials_from_json(&json, "wincred")
    {
        return Ok(credentials);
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
    /// The plan label (Web identities only; OAuth reads it off the
    /// credentials).
    pub account_label: String,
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
    Ok(ClaudeIdentity {
        account_key: hash_key(&["claude-account", &stable]),
        account_email: email,
        account_name: name,
        account_label: String::new(),
    })
}

/// `claudeOauthIdentityFingerprint`.
fn identity_fingerprint(credentials: &ClaudeCredentials) -> String {
    let secret = credentials.refresh_token.as_ref().unwrap_or(&credentials.access_token);
    hash_key(&["claude-oauth-identity-cache", credentials.source, secret.expose()])
}

/// One identity-cache entry (`{ identity, organizationId,
/// selectedOrganizationId, resolvedAt }`). OAuth entries carry no
/// organization.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CachedIdentity {
    pub identity: ClaudeIdentity,
    pub organization_id: String,
    pub selected_organization_id: String,
    pub resolved_at: i64,
}

impl CachedIdentity {
    fn to_json(&self, fingerprint: &str) -> Value {
        json!({
            "fingerprint": fingerprint,
            "identity": {
                "accountKey": self.identity.account_key,
                "accountEmail": self.identity.account_email,
                "accountName": self.identity.account_name,
                "accountLabel": self.identity.account_label,
            },
            "organizationId": self.organization_id,
            "selectedOrganizationId": self.selected_organization_id,
            "resolvedAt": self.resolved_at,
        })
    }

    fn from_json(entry: &Value) -> Self {
        let text = |v: &Value| v.as_str().unwrap_or("").to_string();
        CachedIdentity {
            identity: ClaudeIdentity {
                account_key: text(&entry["identity"]["accountKey"]),
                account_email: text(&entry["identity"]["accountEmail"]),
                account_name: text(&entry["identity"]["accountName"]),
                account_label: text(&entry["identity"]["accountLabel"]),
            },
            organization_id: text(&entry["organizationId"]),
            selected_organization_id: text(&entry["selectedOrganizationId"]),
            resolved_at: entry["resolvedAt"].as_i64().unwrap_or(0),
        }
    }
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
    fn get(&self, fingerprint: &str, now: i64, allow_stale: bool) -> Option<CachedIdentity> {
        if fingerprint.is_empty() {
            return None;
        }
        let mut entries = self.entries();
        let index = entries.iter().position(|e| e["fingerprint"] == fingerprint)?;
        let entry = entries.remove(index);
        entries.push(entry.clone());
        self.state.set(CLAUDE_IDENTITY_CACHE_STATE_KEY, Value::Array(entries));
        let cached = CachedIdentity::from_json(&entry);
        if !allow_stale && now - cached.resolved_at > CLAUDE_IDENTITY_CACHE_TTL_MS {
            return None;
        }
        Some(cached)
    }

    /// `cacheClaudeIdentity`: a re-resolution of the same organization keeps
    /// the account key it was first seen under.
    fn put(&self, fingerprint: &str, entry: CachedIdentity, now: i64) -> CachedIdentity {
        if fingerprint.is_empty() || entry.identity.account_key.is_empty() {
            return entry;
        }
        let mut entries = self.entries();
        let previous = entries.iter().find(|e| e["fingerprint"] == fingerprint).map(CachedIdentity::from_json);
        let mut resolved = CachedIdentity { resolved_at: now, ..entry };
        if let Some(previous) = previous
            && !previous.organization_id.is_empty()
            && previous.organization_id == resolved.organization_id
            && !previous.identity.account_key.is_empty()
        {
            resolved.identity.account_key = previous.identity.account_key;
        }
        entries.retain(|e| e["fingerprint"] != fingerprint);
        entries.push(resolved.to_json(fingerprint));
        while entries.len() > CLAUDE_IDENTITY_CACHE_MAX_ENTRIES {
            entries.remove(0);
        }
        self.state.set(CLAUDE_IDENTITY_CACHE_STATE_KEY, Value::Array(entries));
        resolved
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
        return Ok(fresh.identity);
    }
    let stale = cache.get(&fingerprint, now, true);
    let resolved = call_claude_profile(ctx, &credentials.access_token).and_then(|p| oauth_account_identity(&p));
    match resolved {
        Ok(identity) => Ok(cache.put(&fingerprint, CachedIdentity { identity, ..Default::default() }, now).identity),
        Err(error) => {
            if let Some(stale) = stale {
                return Ok(stale.identity);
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

/// The automatic lane (`fetchClaudeLimits` without a cookie): OAuth, then
/// the CLI `/usage` fallback for a missing, rate-limited or unavailable
/// OAuth read when Claude Code reports itself logged in.
fn fetch_claude_local_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    provider: &ClaudeLimits,
) -> Result<Value, ProbeError> {
    let now = now_ms();
    let mut identity: Option<ClaudeIdentity> = None;
    let error = match fetch_oauth_limits(ctx, provider.read_keychain, &mut identity) {
        Ok(row) => return Ok(row),
        Err(error) => error,
    };
    // Quota without a stable identity must not become a CLI-keyed row.
    if error.code == CLAUDE_IDENTITY_UNAVAILABLE || error.is_abort() {
        return Err(error);
    }
    // Opt-in (`rsAllowClaudeCliFallback`, this app's own setting, default
    // off): the PTY probe answers Claude's workspace-trust prompt (an entry in
    // `~/.claude.json`) and Claude Code may renew its own login while running.
    let enabled = options.settings.get("claudeCliFallbackEnabled") != Some(&Value::Bool(false))
        && options.settings.get(ALLOW_CLI_FALLBACK_SETTING) == Some(&Value::Bool(true));
    let Some(cli) = provider.cli.as_ref().filter(|_| enabled && should_try_cli_fallback(&error)) else {
        return Err(error);
    };
    if !cli.authenticated(ctx) {
        return Err(error);
    }
    match cli.usage(ctx).and_then(|text| map_claude_cli_usage_to_provider(&text, now)) {
        Ok(mut row) => {
            if let Some(identity) = identity {
                row["accountKey"] = json!(identity.account_key);
                row["accountEmail"] = json!(identity.account_email);
                row["accountName"] = json!(identity.account_name);
            }
            Ok(row)
        }
        Err(fallback) if fallback.is_abort() => Err(fallback),
        Err(fallback) => {
            // The OAuth error stays the published one; the CLI's own
            // failure is reported for the diagnostic.
            ctx.note_failure(&fallback, "cli", "cli-usage");
            Err(error)
        }
    }
}

/// `fetchClaudeLimits` (OAuth lane): one row for Claude Code's account.
pub fn fetch_claude_oauth_limits(ctx: &ProbeContext, read_keychain: bool) -> Result<Value, ProbeError> {
    fetch_oauth_limits(ctx, read_keychain, &mut None)
}

/// `carryClaudeCachedIdentity`: renewed credentials keep the identity the
/// previous ones resolved.
fn carry_cached_identity(previous: &ClaudeCredentials, next: &ClaudeCredentials, ctx: &ProbeContext, now: i64) {
    let (from, to) = (identity_fingerprint(previous), identity_fingerprint(next));
    if from == to {
        return;
    }
    let cache = IdentityCache { state: &ctx.runtime_state };
    if let Some(cached) = cache.get(&from, now, true) {
        cache.put(&to, cached, now);
    }
}

/// The OAuth lane; `identity` holds the best identity known so far (the
/// cached one after the credential read, the resolved one at the end) for
/// the CLI fallback.
fn fetch_oauth_limits(
    ctx: &ProbeContext,
    read_keychain: bool,
    identity_out: &mut Option<ClaudeIdentity>,
) -> Result<Value, ProbeError> {
    let now = now_ms();
    let mut credentials = read_claude_credentials(&ctx.env, read_keychain).map_err(|e| e.with_stage("credentials"))?;
    *identity_out = IdentityCache { state: &ctx.runtime_state }
        .get(&identity_fingerprint(&credentials), now, true)
        .map(|c| c.identity);
    ctx.cancel.check()?;
    let usage = match call_claude_usage(ctx, &credentials.access_token) {
        Ok(usage) => usage,
        Err(error) if error.status == LimitStatus::Unauthorized.as_str() => {
            let previous = credentials.clone();
            credentials = reread_renewed_credentials(&credentials, ctx, read_keychain)?;
            carry_cached_identity(&previous, &credentials, ctx, now);
            call_claude_usage(ctx, &credentials.access_token)?
        }
        Err(error) => return Err(error),
    };
    ctx.cancel.check()?;
    let identity = match resolve_oauth_identity(&credentials, ctx, now) {
        Ok(identity) => identity,
        Err(error) if error.cause.as_ref().is_some_and(|c| c.status == LimitStatus::Unauthorized.as_str()) => {
            let previous = credentials.clone();
            credentials = reread_renewed_credentials(&credentials, ctx, read_keychain)?;
            carry_cached_identity(&previous, &credentials, ctx, now);
            resolve_oauth_identity(&credentials, ctx, now)?
        }
        Err(error) => return Err(error),
    };
    *identity_out = Some(identity.clone());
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
// CLI `/usage` fallback
// ---------------------------------------------------------------------------

/// `shouldTryClaudeCliFallback`.
fn should_try_cli_fallback(error: &ProbeError) -> bool {
    ["notConfigured", "sourceRateLimited", "unavailable", "error"].contains(&error.status.as_str())
}

/// `normalizeForLabelSearch`.
fn label_search(text: &str) -> String {
    text.to_lowercase().chars().filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '%').collect()
}

/// `claudeQuotaSection`.
fn quota_section(line: &str) -> &'static str {
    let normalized = label_search(line);
    if normalized.starts_with("currentsession") {
        return "session";
    }
    let Some(suffix) = normalized.strip_prefix("currentweek") else { return "" };
    if suffix.is_empty() || suffix.starts_with("allmodels") || suffix.starts_with(|c: char| c.is_ascii_digit()) {
        "weekly"
    } else {
        "other-weekly"
    }
}

/// `linePercentLeft`.
fn line_percent_left(line: &str) -> Option<f64> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)([0-9]{1,3}(?:\.[0-9]+)?)\s*%").expect("regex"));
    let number: f64 = re.captures(line)?[1].parse().ok()?;
    let number = number.clamp(0.0, 100.0);
    let lower = line.to_lowercase();
    if ["used", "spent", "consumed"].iter().any(|w| lower.contains(w)) {
        return Some(100.0 - number);
    }
    if ["left", "remaining", "available"].iter().any(|w| lower.contains(w)) {
        return Some(number);
    }
    None
}

/// `extractClaudePercent`.
fn extract_percent(lines: &[String], section: &str) -> Option<f64> {
    for (i, line) in lines.iter().enumerate() {
        if quota_section(line) != section {
            continue;
        }
        for (offset, candidate) in lines[i..lines.len().min(i + 12)].iter().enumerate() {
            if offset > 0 && !quota_section(candidate).is_empty() {
                break;
            }
            if let Some(left) = line_percent_left(candidate).filter(|v| v.is_finite()) {
                return Some(left.round());
            }
        }
    }
    None
}

/// `cleanClaudeResetLine`.
fn clean_reset_line(line: &str) -> String {
    static RESETS: OnceLock<Regex> = OnceLock::new();
    static PARENS: OnceLock<Regex> = OnceLock::new();
    static MONTH_DAY: OnceLock<Regex> = OnceLock::new();
    static DAY_AT: OnceLock<Regex> = OnceLock::new();
    static CLOCK: OnceLock<Regex> = OnceLock::new();
    let resets = RESETS.get_or_init(|| Regex::new(r"(?i)resets[^\r\n]*").expect("regex"));
    let Some(m) = resets.find(line) else { return String::new() };
    let mut text =
        PARENS.get_or_init(|| Regex::new(r"\([^)]*\)?").expect("regex")).replace_all(m.as_str(), "").into_owned();
    // `^reset(?:s(?=[^\s:])|(?!s)(?=[^\s:]))` → insert a space after
    // `resets`/`reset` when glued to the next word.
    let lower = text.to_lowercase();
    if lower.starts_with("resets") {
        if text[6..].starts_with(|c: char| !c.is_whitespace() && c != ':') {
            text.insert(6, ' ');
        }
    } else if lower.starts_with("reset")
        && text[5..].starts_with(|c: char| !c.is_whitespace() && c != ':' && c != 's' && c != 'S')
    {
        text.insert(5, ' ');
    }
    let month_day = MONTH_DAY.get_or_init(|| {
        Regex::new(r"(?i)\b(jan|feb|mar|apr|may|jun|jul|aug|sept?|oct|nov|dec)(\d{1,2})").expect("regex")
    });
    text = month_day.replace_all(&text, "$1 $2").into_owned();
    let day_at = DAY_AT.get_or_init(|| Regex::new(r"(?i)(\d{1,2})(at)(\d{1,2})").expect("regex"));
    text = day_at.replace_all(&text, "$1 $2 $3").into_owned();
    let clock = CLOCK.get_or_init(|| Regex::new(r"(?i)([a-z])(\d{1,2})(?::(\d{2}))?\s*(am|pm)\b").expect("regex"));
    text = clock
        .replace_all(&text, |c: &regex::Captures| {
            format!("{} {}{}{}", &c[1], &c[2], c.get(3).map(|m| m.as_str()).unwrap_or(""), &c[4])
        })
        .into_owned();
    let text = text.trim_end_matches(|c: char| c == ')' || c.is_whitespace());
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `extractClaudeReset`.
fn extract_reset(lines: &[String], section: &str) -> String {
    for (i, line) in lines.iter().enumerate() {
        if quota_section(line) != section {
            continue;
        }
        for (offset, candidate) in lines[i..lines.len().min(i + 14)].iter().enumerate() {
            if offset > 0 && !quota_section(candidate).is_empty() {
                break;
            }
            let reset = clean_reset_line(candidate);
            if !reset.is_empty() {
                return reset;
            }
        }
    }
    String::new()
}

/// `allClaudeResetLines`.
fn all_reset_lines(lines: &[String]) -> Vec<String> {
    let mut section = "";
    let mut resets = Vec::new();
    for line in lines {
        let next = quota_section(line);
        if !next.is_empty() {
            section = next;
        }
        if section != "session" && section != "weekly" {
            continue;
        }
        let reset = clean_reset_line(line);
        if !reset.is_empty() {
            resets.push(reset);
        }
    }
    helpers::unique_strings(resets)
}

/// The reset text with `resets`, parentheses and `at` removed.
fn reset_body(text: &str) -> String {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    static PARENS: OnceLock<Regex> = OnceLock::new();
    static AT: OnceLock<Regex> = OnceLock::new();
    let raw = PREFIX.get_or_init(|| Regex::new(r"(?i)^resets?:?\s*").expect("regex")).replace(text.trim(), "");
    let raw = PARENS.get_or_init(|| Regex::new(r"\([^)]*\)").expect("regex")).replace_all(&raw, "");
    let raw = AT.get_or_init(|| Regex::new(r"(?i)\bat\b").expect("regex")).replace_all(&raw, " ");
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn time_only_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)^(\d{1,2})(?::(\d{2}))?\s*(am|pm)$").expect("regex"))
}

fn month_date_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?i)^([a-z]{3,4})\s+(\d{1,2})(?:,?\s+(\d{1,2})(?::(\d{2}))?\s*(am|pm)?)?$").expect("regex")
    })
}

/// `claudeResetShape`.
fn reset_shape(text: &str) -> &'static str {
    let raw = reset_body(text);
    if time_only_re().is_match(&raw) {
        "time"
    } else if month_date_re().is_match(&raw) {
        "date"
    } else {
        ""
    }
}

/// `parseClock`.
fn parse_clock(hour: &str, minute: Option<&str>, meridiem: Option<&str>) -> (u32, u32) {
    let mut hour: u32 = hour.parse().unwrap_or(0);
    let minute: u32 = minute.filter(|m| !m.is_empty()).and_then(|m| m.parse().ok()).unwrap_or(0);
    match meridiem.map(str::to_lowercase).as_deref() {
        Some("pm") if hour < 12 => hour += 12,
        Some("am") if hour == 12 => hour = 0,
        _ => {}
    }
    (hour, minute)
}

/// `new Date(y, m, d, h, min)` in local time with JS overflow semantics.
fn local_ms(year: i32, month0: u32, day: u32, hour: u32, minute: u32) -> Option<i64> {
    use chrono::{Local, NaiveDate, TimeZone};
    let first = NaiveDate::from_ymd_opt(year, month0 + 1, 1)?;
    let date = first.checked_add_signed(chrono::Duration::days(i64::from(day) - 1))?;
    let naive = date.and_hms_opt(0, 0, 0)?
        + chrono::Duration::hours(i64::from(hour))
        + chrono::Duration::minutes(i64::from(minute));
    Local.from_local_datetime(&naive).earliest().map(|d| d.timestamp_millis())
}

/// `parseClaudeResetDate`: a CLI reset phrase as an ISO instant (local
/// time, rolled forward past `now`).
pub fn parse_claude_reset_date(text: &str, now_ms: i64) -> Option<String> {
    use chrono::{Datelike, Local, TimeZone, Timelike};
    if text.trim().is_empty() {
        return None;
    }
    let raw = reset_body(text);
    if raw.is_empty() {
        return None;
    }
    let now = Local.timestamp_millis_opt(now_ms).single()?;
    if let Some(c) = time_only_re().captures(&raw) {
        let (hour, minute) = parse_clock(&c[1], c.get(2).map(|m| m.as_str()), c.get(3).map(|m| m.as_str()));
        let mut at = local_ms(now.year(), now.month0(), now.day(), hour, minute)?;
        if at <= now_ms {
            at = local_ms(now.year(), now.month0(), now.day() + 1, hour, minute)?;
        }
        return Some(iso_from_ms(at));
    }
    let c = month_date_re().captures(&raw)?;
    let month = match c[1].to_lowercase().as_str() {
        "jan" => 0,
        "feb" => 1,
        "mar" => 2,
        "apr" => 3,
        "may" => 4,
        "jun" => 5,
        "jul" => 6,
        "aug" => 7,
        "sep" | "sept" => 8,
        "oct" => 9,
        "nov" => 10,
        "dec" => 11,
        _ => return None,
    };
    let day: u32 = c[2].parse().ok()?;
    let (hour, minute) = match c.get(3) {
        Some(h) => parse_clock(h.as_str(), c.get(4).map(|m| m.as_str()), c.get(5).map(|m| m.as_str())),
        None => (0, 0),
    };
    let _ = now.hour();
    let mut at = local_ms(now.year(), month, day, hour, minute)?;
    if at <= now_ms {
        at = local_ms(now.year() + 1, month, day, hour, minute)?;
    }
    Some(iso_from_ms(at))
}

/// What `/usage` printed (`parseClaudeCliUsageText`).
#[derive(Debug, Clone, PartialEq)]
pub struct ClaudeCliUsage {
    pub session_percent_left: Option<f64>,
    pub weekly_percent_left: Option<f64>,
    pub primary_reset_description: String,
    pub secondary_reset_description: String,
    pub primary_resets_at: Option<String>,
    pub secondary_resets_at: Option<String>,
    pub account_email: String,
    pub account_name: String,
    pub account_label: String,
    pub account_key: String,
}

/// `parseClaudeCliUsageText`.
pub fn parse_claude_cli_usage_text(text: &str, now_ms: i64) -> Result<ClaudeCliUsage, ProbeError> {
    static EMAIL: OnceLock<Regex> = OnceLock::new();
    static ORG: OnceLock<Regex> = OnceLock::new();
    static PLAN: OnceLock<Regex> = OnceLock::new();
    let clean = helpers::strip_ansi(text);
    let lines: Vec<String> =
        clean.split('\n').map(|l| l.trim_end_matches('\r').trim().to_string()).filter(|l| !l.is_empty()).collect();
    let session = extract_percent(&lines, "session");
    let weekly = extract_percent(&lines, "weekly");
    let mut primary = extract_reset(&lines, "session");
    let mut secondary = extract_reset(&lines, "weekly");
    // PTY redraws can put both resets under the weekly heading: recover
    // only when a distinct date-shaped reset proves the reordering.
    if primary.is_empty() && reset_shape(&secondary) == "time" {
        let weekly_date = all_reset_lines(&lines).into_iter().find(|l| reset_shape(l) == "date").unwrap_or_default();
        if !weekly_date.is_empty() {
            primary = std::mem::replace(&mut secondary, weekly_date);
        }
    }
    let email = EMAIL
        .get_or_init(|| Regex::new(r"(?i)(?:Account|Email):\s*([^\s@]+@[^\s@]+)").expect("regex"))
        .captures(&clean)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    let organization = ORG
        .get_or_init(|| Regex::new(r"(?i)(?:Org|Organization):\s*(.+)").expect("regex"))
        .captures(&clean)
        .map(|c| c[1].trim().to_string())
        .unwrap_or_default();
    let plan = PLAN
        .get_or_init(|| Regex::new(r"(?i)(?:Plan|Subscription):\s*([A-Za-z][A-Za-z0-9 _-]{0,30})").expect("regex"))
        .captures(&clean)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    if session.is_none() && weekly.is_none() {
        return Err(ProbeError::unavailable("Claude CLI usage missing quota"));
    }
    let key =
        [email.as_str(), organization.as_str()].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("|");
    Ok(ClaudeCliUsage {
        session_percent_left: session,
        weekly_percent_left: weekly,
        primary_resets_at: parse_claude_reset_date(&primary, now_ms),
        secondary_resets_at: parse_claude_reset_date(&secondary, now_ms),
        primary_reset_description: primary,
        secondary_reset_description: secondary,
        account_email: email,
        account_name: organization,
        account_label: claude_plan_label_from_parts(&plan, ""),
        account_key: if key.is_empty() { "claude-cli".into() } else { key },
    })
}

/// `mapClaudeCliUsageToProvider`.
pub fn map_claude_cli_usage_to_provider(text: &str, now_ms: i64) -> Result<Value, ProbeError> {
    let parsed = parse_claude_cli_usage_text(text, now_ms)?;
    let window = |kind: &str, left: Option<f64>, description: &str, resets_at: &Option<String>, minutes: u64| {
        left.map(|left| {
            json!({
                "kind": kind,
                "usedPercent": (100.0 - left).clamp(0.0, 100.0),
                "resetsAt": resets_at,
                "resetDescription": description,
                "windowMinutes": minutes,
            })
        })
    };
    let windows: Vec<Value> = [
        window(
            "session",
            parsed.session_percent_left,
            &parsed.primary_reset_description,
            &parsed.primary_resets_at,
            CLAUDE_SESSION_WINDOW_MINUTES,
        ),
        window(
            "weekly",
            parsed.weekly_percent_left,
            &parsed.secondary_reset_description,
            &parsed.secondary_resets_at,
            CLAUDE_WEEKLY_WINDOW_MINUTES,
        ),
    ]
    .into_iter()
    .flatten()
    .collect();
    Ok(json!({
        "provider": "claude",
        "accountKey": hash_key(&["claude-cli", &parsed.account_key]),
        "accountLabel": parsed.account_label,
        "accountName": parsed.account_name,
        "accountEmail": parsed.account_email,
        "source": "cli",
        "status": "ok",
        "updatedAt": iso_from_ms(now_ms),
        "windows": windows,
    }))
}

/// `claudeCommandCandidates`.
pub fn claude_command_candidates(env: &crate::Env, platform: &str) -> Vec<String> {
    if let Some(command) = helpers::env_value(env, "TOKEN_MONITOR_CLAUDE_COMMAND").filter(|c| !c.is_empty()) {
        return vec![command.to_string()];
    }
    let mut candidates: Vec<String> = Vec::new();
    if platform == "win32" {
        let join = |base: &str, parts: &[&str]| {
            let mut out = base.trim_end_matches(['\\', '/']).to_string();
            for p in parts {
                out.push('\\');
                out.push_str(p);
            }
            out
        };
        if let Some(local) = helpers::env_value(env, "LOCALAPPDATA").filter(|v| !v.is_empty()) {
            candidates.push(join(local, &["Programs", "claude", "claude.exe"]));
            candidates.push(join(local, &["npm", "claude.cmd"]));
            candidates.push(join(
                local,
                &["Volta", "tools", "image", "packages", "@anthropic-ai", "claude-code", "bin", "claude.cmd"],
            ));
            candidates.push(join(local, &["fnm_multishells", "claude.cmd"]));
        }
        if let Some(app) = helpers::env_value(env, "APPDATA").filter(|v| !v.is_empty()) {
            candidates.push(join(app, &["npm", "claude.cmd"]));
        }
        if let Some(profile) = helpers::env_value(env, "USERPROFILE").filter(|v| !v.is_empty()) {
            candidates.push(join(profile, &[".npm-global", "claude.cmd"]));
        }
        candidates.push("claude.cmd".into());
        candidates.push("claude.exe".into());
    } else {
        if let Some(home) = helpers::env_value(env, "HOME").filter(|v| !v.is_empty()) {
            candidates.push(format!("{home}/.npm-global/bin/claude"));
            candidates.push(format!("{home}/.local/bin/claude"));
        }
        candidates.extend(["/opt/homebrew/bin/claude", "/usr/local/bin/claude", "/usr/bin/claude"].map(String::from));
    }
    candidates.push("claude".into());
    helpers::unique_strings(candidates)
}

/// `withClaudePathHints`.
fn with_claude_path_hints(env: &crate::Env, platform: &str) -> crate::Env {
    let mut hints: Vec<String> = Vec::new();
    if platform == "win32" {
        if let Some(local) = helpers::env_value(env, "LOCALAPPDATA").filter(|v| !v.is_empty()) {
            hints.push(format!("{local}\\Programs\\claude"));
            hints.push(format!("{local}\\npm"));
            hints.push(format!("{local}\\Volta\\tools\\image\\packages\\@anthropic-ai\\claude-code\\bin"));
            hints.push(format!("{local}\\fnm_multishells"));
        }
        if let Some(app) = helpers::env_value(env, "APPDATA").filter(|v| !v.is_empty()) {
            hints.push(format!("{app}\\npm"));
        }
        if let Some(profile) = helpers::env_value(env, "USERPROFILE").filter(|v| !v.is_empty()) {
            hints.push(format!("{profile}\\.npm-global"));
        }
    } else {
        hints.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(String::from));
        if let Some(home) = helpers::env_value(env, "HOME").filter(|v| !v.is_empty()) {
            hints.push(format!("{home}/.npm-global/bin"));
            hints.push(format!("{home}/.local/bin"));
        }
    }
    let mut out = helpers::with_path_hints(env, &hints);
    out.insert("DISABLE_AUTOUPDATER".into(), "1".into());
    out.insert("CLAUDE_CODE_SKIP_PROMPT_HISTORY".into(), "1".into());
    out
}

/// `CLAUDE_PROBE_ARGS`: trusted user settings only, hooks off, no MCP.
const CLAUDE_PROBE_ARGS: [&str; 7] = [
    "--allowed-tools",
    "",
    "--setting-sources",
    "user",
    "--settings",
    r#"{"disableAllHooks":true,"disableDeepLinkRegistration":"disable"}"#,
    "--strict-mcp-config",
];

/// The private directory the CLI probe runs in. Upstream uses
/// `<shared data dir>/claude-probe`; this app keeps its own `rs-` copy so it
/// never writes inside upstream's data. (Windows: the OS profile's
/// `AppData\Local\Token Monitor\rs-claude-probe`.)
pub fn claude_probe_dir(env: &crate::Env) -> Option<PathBuf> {
    if helpers::platform() == "win32" {
        let home = helpers::home_dir(env)?;
        return Some(home.join("AppData").join("Local").join("Token Monitor").join("rs-claude-probe"));
    }
    super::group_a_util::shared_data_dir(env).map(|d| d.join("rs-claude-probe"))
}

fn unsafe_probe_dir() -> ProbeError {
    ProbeError::unavailable("Claude probe directory is unavailable or unsafe").with_code("CLAUDE_UNSAFE_PROBE_DIR")
}

/// `prepareClaudeProbeDir`: create (0700) and verify the probe directory:
/// a real directory (no link), owned by us, no group/other bits, no ACL
/// grant on macOS. Returns it with its `(dev, ino)` identity, which the
/// PTY runner re-checks before answering any workspace-trust prompt.
fn prepare_claude_probe_dir(
    env: &crate::Env,
    cancel: &crate::probe::CancelToken,
) -> Result<(PathBuf, String, String), ProbeError> {
    let requested = claude_probe_dir(env).ok_or_else(unsafe_probe_dir)?;
    let parent = requested.parent().ok_or_else(unsafe_probe_dir)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(parent).map_err(|_| unsafe_probe_dir())?;
    let dir = std::fs::canonicalize(parent)
        .map_err(|_| unsafe_probe_dir())?
        .join(requested.file_name().ok_or_else(unsafe_probe_dir)?);
    let meta = match std::fs::symlink_metadata(&dir) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::create_dir(&dir) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(unsafe_probe_dir()),
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
                    .map_err(|_| unsafe_probe_dir())?;
            }
            std::fs::symlink_metadata(&dir).map_err(|_| unsafe_probe_dir())?
        }
        Err(_) => return Err(unsafe_probe_dir()),
    };
    if !meta.is_dir() || meta.file_type().is_symlink() {
        return Err(unsafe_probe_dir());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: getuid has no preconditions.
        let uid = unsafe { libc::getuid() };
        if meta.uid() != uid || meta.mode() & 0o777 != 0o700 {
            return Err(unsafe_probe_dir());
        }
        if helpers::platform() == "darwin" {
            // A leaf ACL can grant access despite 0700.
            let spec = helpers::ProcessSpec {
                command: "/bin/ls",
                args: vec!["-lde".into(), dir.to_string_lossy().into_owned()],
                env: env.clone(),
                cwd: None,
                timeout: Duration::from_millis(3000),
                max_output: 64 * 1024,
            };
            let out = helpers::run_process(&spec, cancel).map_err(|_| unsafe_probe_dir())?;
            static ACL: OnceLock<Regex> = OnceLock::new();
            let acl = ACL.get_or_init(|| Regex::new(r"^\s*\d+: .* allow ").expect("regex"));
            if out.stdout.lines().any(|l| acl.is_match(l)) {
                return Err(unsafe_probe_dir());
            }
        }
        Ok((dir, meta.dev().to_string(), meta.ino().to_string()))
    }
    #[cfg(not(unix))]
    {
        let _ = cancel;
        Ok((dir, String::new(), String::new()))
    }
}

/// The PTY runner (`claudePtyPythonScript`), verbatim from upstream.
const CLAUDE_PTY_PYTHON: &str = r#"
import errno, fcntl, json, os, pty, re, select, signal, stat, struct, subprocess, sys, termios, time
cmd = os.environ.get("TOKEN_MONITOR_CLAUDE_COMMAND_PATH", "claude")
cwd = os.environ.get("TOKEN_MONITOR_CLAUDE_PROBE_DIR") or os.getcwd()
timeout = float(os.environ.get("TOKEN_MONITOR_CLAUDE_CLI_TIMEOUT", "35"))
command_delay = float(os.environ.get("TOKEN_MONITOR_CLAUDE_COMMAND_DELAY_SECONDS", "5"))
settle_delay = float(os.environ.get("TOKEN_MONITOR_CLAUDE_SETTLE_SECONDS", "2"))
slash_command = os.environ.get("TOKEN_MONITOR_CLAUDE_SLASH_COMMAND", "/usage")
exit_marker = os.environ.get("TOKEN_MONITOR_CLAUDE_EXIT_MARKER_REGEX", "currentsession.*?[0-9]{1,3}(?:\\.[0-9]+)?%")
exit_pattern = re.compile(exit_marker) if exit_marker else None
# Check and pin the prepared cwd before allowing any workspace trust response.
try:
    directory = os.open(cwd, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    info = os.fstat(directory)
    if (info.st_uid != os.getuid() or (stat.S_IMODE(info.st_mode) & 0o777) != 0o700
            or str(info.st_dev) != os.environ["TOKEN_MONITOR_CLAUDE_PROBE_DEV"]
            or str(info.st_ino) != os.environ["TOKEN_MONITOR_CLAUDE_PROBE_INO"]):
        raise RuntimeError("Claude probe directory changed before launch")
    os.fchdir(directory)
    os.close(directory)
except (OSError, RuntimeError):
    sys.stderr.write("TOKEN_MONITOR_UNSAFE_PROBE: Claude probe directory changed before launch")
    sys.exit(78)
# Version and printed usage share the same isolated interpreter and cwd pin.
# exec preserves the CLI exit status and pipes, without opening a terminal.
if os.environ.get("TOKEN_MONITOR_CLAUDE_NONINTERACTIVE") == "1":
    # execFile has no detached option: isolate ordinary wrapper descendants here.
    os.setsid()
    os.execvp(cmd, [cmd] + json.loads(os.environ["TOKEN_MONITOR_CLAUDE_PROBE_ARGS"]))
master, slave = pty.openpty()
fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 50, 160, 0, 0))
proc = subprocess.Popen([cmd] + json.loads(os.environ["TOKEN_MONITOR_CLAUDE_PROBE_ARGS"]), stdin=slave, stdout=slave, stderr=slave, cwd=".", close_fds=True, start_new_session=True)
os.close(slave)
fcntl.fcntl(master, fcntl.F_SETFL, os.O_NONBLOCK)
ansi = re.compile(rb"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b[()][A-Za-z0-9]|\x1b[78=>][^\x1b]*")
def compact(data):
    text = ansi.sub(b"", data).decode("utf-8", "ignore").lower()
    return re.sub(r"[^a-z0-9%]+", "", text)
def menu_text(data):
    # Ink can position words by column rather than outputting literal spaces.
    return ansi.sub(b"", re.sub(rb"\x1b\[[0-9]+[GC]", b" ", data)).decode("utf-8", "ignore")
def input_prompt(data):
    text = menu_text(data)
    return (re.search(r"Claude\s+Code\s+v[0-9]", text)
            and re.search(r"(?:^|[\r\n])\s*[❯›>][ \t\u00a0]*(?:[\r\n]|$)", text))
def write_master(data):
    try:
        os.write(master, data)
        return True
    except OSError:
        return False
buf = b""
start = time.time()
last_enter = 0
sent_cmd = False
matched_at = None
handled_prompts = set()
prompt_tokens = [
    "pressentertocontinue", "showplanusage", "showplan"
]
# Trust is a menu, not a press-Enter prompt. Wait for its complete rendering,
# observe the affirmative selection, then wait for the normal input prompt.
trust_state = "unseen"
trust_ready_at = None
trust_selection_end = 0
trust_confirm_end = 0
slash_bytes = (slash_command + "\r").encode("utf-8")
pty_closed = False
try:
    while time.time() - start < timeout:
        io_closed = False
        readable, _, _ = select.select([master], [], [], 0.08)
        if readable:
            try:
                chunk = os.read(master, 8192)
                if not chunk:
                    pty_closed = True
                    break
                buf += chunk
                if b"\x1b[6n" in buf[-32:] and not write_master(b"\x1b[1;1R"):
                    io_closed = True
            except BlockingIOError:
                pass
            except OSError as error:
                pty_closed = error.errno == errno.EIO
                break
        if io_closed:
            break
        scan = compact(buf[-20000:])
        now = time.time()
        if trust_state == "unseen" and any(token in scan for token in ("quicksafetycheck", "readytocodehere", "yesitrustthisfolder")):
            trust_state = "menu"
        if trust_state in ("menu", "selection", "confirmed"):
            text = menu_text(buf)
            if trust_state == "confirmed":
                if input_prompt(buf[trust_confirm_end:]):
                    trust_state = "done"
            elif ("yesitrustthisfolder" in scan and ("noexit" in scan or "nocontinuewithoutthesepermissions" in scan)
                    and ("entertoconfirm" in scan or "entertoselect" in scan)):
                # Claude 2.1.309 refuses confirmation for 150 ms after mount.
                # Allow the complete menu to settle without blocking PTY reads.
                if trust_ready_at is None:
                    trust_ready_at = now
                if now - trust_ready_at < 0.25:
                    continue
                choices = list(re.finditer(r"[❯›>] *(?:[0-9]+\. *)?(Yes, I trust this folder|No, exit|No, continue without these permissions)", text))
                if choices:
                    choice = choices[-1]
                    if choice.group(1) == "Yes, I trust this folder" and (trust_state == "menu" or choice.end() > trust_selection_end):
                        if not write_master(b"\r"):
                            break
                        trust_state = "confirmed"
                        trust_confirm_end = len(buf)
                    elif trust_state == "menu":
                        # Use the displayed order, never assume Yes is the default.
                        direction = b"\x1b[B" if text.rfind("Yes, I trust this folder") > choice.start() else b"\x1b[A"
                        if not write_master(direction):
                            break
                        trust_state = "selection"
                        trust_selection_end = choice.end()
            if trust_state != "done":
                continue
        prompt_token = next(
            (
                token for token in sorted(prompt_tokens, key=len, reverse=True)
                if token in scan and token not in handled_prompts
            ),
            None
        )
        if prompt_token is not None:
            if not write_master(b"\r"):
                io_closed = True
            else:
                handled_prompts.update(
                    token for token in prompt_tokens
                    if prompt_token.startswith(token)
                )
                last_enter = now
        if io_closed:
            break
        if not sent_cmd and now - start > command_delay and input_prompt(buf):
            if not write_master(slash_bytes):
                break
            sent_cmd = True
            last_enter = now
        if sent_cmd and now - last_enter > 0.8:
            if not write_master(b"\r"):
                break
            last_enter = now
        if sent_cmd and exit_pattern is not None and exit_pattern.search(scan) and matched_at is None:
            matched_at = now
        if matched_at is not None and now - matched_at >= settle_delay:
            break
    sys.stdout.buffer.write(buf)
finally:
    # Only propagate a failure that happened before our intentional shutdown.
    # Claude handles SIGTERM by exiting 143 even after a successful /usage.
    early_exit_code = proc.poll()
    # PTY EOF or EIO may precede a waitable child exit. Collect
    # that exit before sending SIGTERM; marker/timeout shutdown keeps using poll.
    if pty_closed and early_exit_code is None:
        try:
            early_exit_code = proc.wait(timeout=1)
        except subprocess.TimeoutExpired:
            pass
    write_master(b"/exit\r")
    try:
        os.killpg(proc.pid, signal.SIGTERM)
    except Exception:
        pass
    try:
        proc.wait(timeout=1)
    except subprocess.TimeoutExpired:
        os.killpg(proc.pid, signal.SIGKILL)
        proc.wait()
# A signal observed before our cleanup is a failure, not an intentional stop.
if early_exit_code is not None and early_exit_code < 0:
    early_exit_code = 128 - early_exit_code
if trust_state in ("menu", "selection", "confirmed") and not early_exit_code:
    raise RuntimeError("Claude workspace trust did not complete")
if not sent_cmd and early_exit_code is None:
    raise RuntimeError("Claude input prompt did not become ready")
sys.exit(early_exit_code if early_exit_code is not None else 0)"#;

/// `claudeProbeMustStop`: failures no retry may paper over.
fn probe_must_stop(error: &ProbeError, ctx: &ProbeContext) -> bool {
    static FLAGS: OnceLock<Regex> = OnceLock::new();
    let flags = FLAGS.get_or_init(|| {
        Regex::new(r"(?i)TOKEN_MONITOR_UNSAFE_PROBE|(?:unknown option|unrecognized arguments?|unsupported|invalid option)[^\n]*(?:--allowed-tools|--allowedTools|--setting-sources|--settings|--strict-mcp-config|--tools|--no-session-persistence)").expect("regex")
    });
    ctx.cancel.is_cancelled()
        || error.is_abort()
        || ["CLAUDE_UNSAFE_PROBE_DIR", "CLAUDE_PROBE_CLEANUP_FAILED", "ERR_CHILD_PROCESS_STDIO_MAXBUFFER"]
            .contains(&error.code.as_str())
        || flags.is_match(&error.message)
}

/// The first existing Claude command.
fn claude_command(env: &crate::Env, platform: &str) -> Result<String, ProbeError> {
    helpers::existing_command_candidates(&claude_command_candidates(env, platform))
        .into_iter()
        .next()
        .ok_or_else(|| ProbeError::not_configured("Claude CLI not found"))
}

/// `runClaudePosixProbe`: the Python PTY runner, interactive (`/usage`,
/// `/status`) or, with `direct_args`, a non-interactive captured run under
/// the same pinned cwd.
fn run_claude_posix_probe(
    ctx: &ProbeContext,
    slash_command: &str,
    exit_marker: &str,
    direct_args: Option<&[String]>,
    timeout_ms: u64,
) -> Result<String, ProbeError> {
    let platform = helpers::platform();
    if platform == "win32" {
        return Err(ProbeError::unavailable("Claude CLI PTY probe is not available on Windows yet"));
    }
    let env = &*ctx.env;
    let command = claude_command(env, platform)?;
    let (probe_dir, dev, ino) = prepare_claude_probe_dir(env, &ctx.cancel)?;
    let mut run_env = crate::cli_env::resolve_limits_cli_env(env, &ctx.cancel)?;
    let args: Vec<String> = match direct_args {
        Some(args) => args.to_vec(),
        None => CLAUDE_PROBE_ARGS.iter().map(|a| a.to_string()).collect(),
    };
    let term = helpers::env_value(env, "TERM").filter(|t| !t.is_empty() && *t != "dumb").unwrap_or("xterm-256color");
    let colorterm = helpers::env_value(env, "COLORTERM").filter(|t| !t.is_empty()).unwrap_or("truecolor");
    let pairs: Vec<(&str, String)> = vec![
        ("DISABLE_AUTOUPDATER", "1".into()),
        ("CLAUDE_CODE_SKIP_PROMPT_HISTORY", "1".into()),
        ("TERM", term.into()),
        ("COLORTERM", colorterm.into()),
        ("TOKEN_MONITOR_CLAUDE_COMMAND_PATH", command.clone()),
        ("TOKEN_MONITOR_CLAUDE_PROBE_DIR", probe_dir.to_string_lossy().into_owned()),
        ("TOKEN_MONITOR_CLAUDE_PROBE_DEV", dev),
        ("TOKEN_MONITOR_CLAUDE_PROBE_INO", ino),
        ("TOKEN_MONITOR_CLAUDE_PROBE_ARGS", serde_json::to_string(&args).unwrap_or_default()),
        ("TOKEN_MONITOR_CLAUDE_NONINTERACTIVE", if direct_args.is_some() { "1" } else { "0" }.into()),
        ("TOKEN_MONITOR_CLAUDE_CLI_TIMEOUT", "35".into()),
        ("TOKEN_MONITOR_CLAUDE_COMMAND_DELAY_SECONDS", "5".into()),
        ("TOKEN_MONITOR_CLAUDE_SETTLE_SECONDS", "2".into()),
        ("TOKEN_MONITOR_CLAUDE_SLASH_COMMAND", slash_command.into()),
        ("TOKEN_MONITOR_CLAUDE_EXIT_MARKER_REGEX", exit_marker.into()),
    ];
    for (key, value) in pairs {
        run_env.insert(key.into(), value);
    }
    if direct_args.is_none() {
        // Styled output also redraws the label the trust handshake needs.
        run_env.insert("FORCE_COLOR".into(), "1".into());
        run_env.remove("NO_COLOR");
    }
    let mut last = None;
    for python in ["python3", "python"] {
        let spec = helpers::ProcessSpec {
            command: python,
            // Imports must not read cwd/PYTHONPATH before the identity check.
            args: vec!["-I".into(), "-c".into(), CLAUDE_PTY_PYTHON.trim().to_string()],
            env: run_env.clone(),
            cwd: Some(&probe_dir),
            timeout: Duration::from_millis(timeout_ms),
            max_output: if direct_args.is_some() { 256 * 1024 } else { 4 * 1024 * 1024 },
        };
        match helpers::run_process(&spec, &ctx.cancel) {
            Ok(out) => {
                if out.success() && !out.stdout.trim().is_empty() {
                    return Ok(out.stdout);
                }
                let text = if direct_args.is_some() {
                    [out.stderr.as_str(), out.stdout.as_str()]
                        .iter()
                        .filter(|s| !s.is_empty())
                        .copied()
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    out.stderr.trim().to_string()
                };
                let message = if text.is_empty() {
                    format!("{python} exited {}", out.code.map(|c| c.to_string()).unwrap_or_else(|| "null".into()))
                } else {
                    text
                };
                return Err(ProbeError::unavailable(message));
            }
            Err(error) if error.code == "ENOENT" => last = Some(error),
            Err(error) => return Err(error),
        }
    }
    Err(last.unwrap_or_else(|| ProbeError::unavailable("Python PTY runner unavailable")))
}

/// `claudeDirectInvocation`: `.cmd` shims go through `cmd.exe /d /s /c`.
fn direct_invocation(command: &str, args: &[String], platform: &str, env: &crate::Env) -> (String, Vec<String>) {
    if platform != "win32" || command.to_lowercase().ends_with(".exe") {
        return (command.to_string(), args.to_vec());
    }
    let shell = helpers::env_value(env, "ComSpec").filter(|s| !s.is_empty()).unwrap_or("cmd.exe").to_string();
    let quoted_command = format!("\"{}\"", command.replace('"', "\"\""));
    static BACKSLASH_QUOTE: OnceLock<Regex> = OnceLock::new();
    static TRAILING: OnceLock<Regex> = OnceLock::new();
    let bq = BACKSLASH_QUOTE.get_or_init(|| Regex::new(r#"(\\*)""#).expect("regex"));
    let trailing = TRAILING.get_or_init(|| Regex::new(r"(\\+)$").expect("regex"));
    let quoted: Vec<String> = args
        .iter()
        .map(|arg| {
            if !arg.is_empty() && !arg.chars().any(|c| c.is_whitespace() || c == '"') {
                arg.clone()
            } else {
                let escaped = bq.replace_all(arg, "$1$1\\\"");
                format!("\"{}\"", trailing.replace(&escaped, "$1$1"))
            }
        })
        .collect();
    let line = format!("\"{}\"", std::iter::once(quoted_command).chain(quoted).collect::<Vec<_>>().join(" "));
    (shell, vec!["/d".into(), "/s".into(), "/c".into(), line])
}

/// `runClaudeDirectCommand`.
fn run_claude_direct_command(
    ctx: &ProbeContext,
    args: &[String],
    timeout_ms: u64,
    cwd: Option<&std::path::Path>,
) -> Result<String, ProbeError> {
    let platform = helpers::platform();
    let command = claude_command(&ctx.env, platform)?;
    let (program, argv) = direct_invocation(&command, args, platform, &ctx.env);
    let routed = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    let spec = helpers::ProcessSpec {
        command: &program,
        args: argv,
        env: with_claude_path_hints(&routed, platform),
        cwd,
        timeout: Duration::from_millis(timeout_ms),
        max_output: 256 * 1024,
    };
    let out = helpers::run_process(&spec, &ctx.cancel)?;
    if out.success() && !out.stdout.trim().is_empty() {
        return Ok(out.stdout);
    }
    let text = out.stderr.trim();
    Err(ProbeError::unavailable(if text.is_empty() { format!("{program} exited") } else { text.to_string() }))
}

/// `supportsClaudePrintedUsage`: `claude -p /usage` from 2.1.178.
pub fn supports_claude_printed_usage(text: &str) -> bool {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(\d+)\.(\d+)\.(\d+)(?: \(Claude Code\))?$").expect("regex"));
    let Some(c) = re.captures(text.trim()) else { return false };
    let (major, minor, patch): (u64, u64, u64) =
        (c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0), c[3].parse().unwrap_or(0));
    major > 2 || (major == 2 && (minor > 1 || (minor == 1 && patch >= 178)))
}

/// `isClaudeCliAuthenticated`: `claude auth status --json` says
/// `loggedIn: true`.
pub fn claude_auth_status_logged_in(output: &str) -> bool {
    let clean = helpers::strip_ansi(output);
    let clean = clean.trim();
    let (Some(start), Some(end)) = (clean.find('{'), clean.rfind('}')) else { return false };
    if end < start {
        return false;
    }
    serde_json::from_str::<Value>(&clean[start..=end]).is_ok_and(|v| v.get("loggedIn") == Some(&Value::Bool(true)))
}

/// How the CLI fallback reaches Claude Code (a seam for tests).
pub trait ClaudeCliRunner: Send + Sync {
    /// `isClaudeCliAuthenticated`.
    fn authenticated(&self, ctx: &ProbeContext) -> bool;
    /// `runClaudeUsageCli`: the `/usage` text.
    fn usage(&self, ctx: &ProbeContext) -> Result<String, ProbeError>;
}

/// The real Claude Code CLI: `auth status`, then printed `-p /usage` on new
/// builds or the PTY `/usage` probe (Windows: direct `/usage`). Never logs
/// in or out and never refreshes tokens itself.
pub struct SystemClaudeCli;

impl SystemClaudeCli {
    fn noninteractive(&self, ctx: &ProbeContext, args: &[&str], timeout_ms: u64) -> Result<String, ProbeError> {
        let restricted: Vec<String> = CLAUDE_PROBE_ARGS.iter().chain(args.iter()).map(|a| a.to_string()).collect();
        if helpers::platform() != "win32" {
            return run_claude_posix_probe(ctx, "", "", Some(&restricted), timeout_ms);
        }
        let (dir, _, _) = prepare_claude_probe_dir(&ctx.env, &ctx.cancel)?;
        run_claude_direct_command(ctx, &restricted, timeout_ms, Some(&dir))
    }
}

impl ClaudeCliRunner for SystemClaudeCli {
    fn authenticated(&self, ctx: &ProbeContext) -> bool {
        let args: Vec<String> = ["auth", "status", "--json"].map(String::from).to_vec();
        run_claude_direct_command(ctx, &args, 8_000, None).is_ok_and(|out| claude_auth_status_logged_in(&out))
    }

    fn usage(&self, ctx: &ProbeContext) -> Result<String, ProbeError> {
        let printed = (|| {
            let version = self.noninteractive(ctx, &["--version"], 5_000)?;
            if !supports_claude_printed_usage(&version) {
                return Ok(None);
            }
            let text =
                self.noninteractive(ctx, &["--tools", "", "--no-session-persistence", "-p", "--", "/usage"], 30_000)?;
            // Cost notices and exit zero alone are not quota.
            parse_claude_cli_usage_text(&text, now_ms())?;
            Ok(Some(text))
        })();
        match printed {
            Ok(Some(text)) => return Ok(text),
            Ok(None) => {}
            Err(error) if probe_must_stop(&error, ctx) => return Err(error),
            Err(_) => {}
        }
        if helpers::platform() == "win32" {
            let (dir, _, _) = prepare_claude_probe_dir(&ctx.env, &ctx.cancel)?;
            let args: Vec<String> =
                CLAUDE_PROBE_ARGS.iter().copied().chain(["--", "/usage"]).map(String::from).collect();
            return run_claude_direct_command(ctx, &args, 12_000, Some(&dir));
        }
        run_claude_posix_probe(
            ctx,
            "/usage",
            r"(?:currentsession.*?|currentweek(?:allmodels)?)[0-9]{1,3}(?:\.[0-9]+)?%",
            None,
            45_000,
        )
    }
}

// ---------------------------------------------------------------------------
// Claude Web (cookie) lane
// ---------------------------------------------------------------------------

/// `normalizeClaudeWebCookie`: a bare `sk-ant-` session key or
/// `sessionKey=sk-ant-…`, as `sessionKey=…` (`''` for anything else).
pub fn normalize_claude_web_cookie(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c == ';') {
        return String::new();
    }
    let key = raw.strip_prefix("sessionKey=").unwrap_or(raw);
    if key.starts_with("sk-ant-") && key.len() > "sk-ant-".len() { format!("sessionKey={key}") } else { String::new() }
}

/// `normalizeClaudeWebCookieInput`: a non-empty value that is not a session
/// key is an input error.
pub fn normalize_claude_web_cookie_input(value: &str) -> Result<String, ProbeError> {
    let normalized = normalize_claude_web_cookie(value);
    if !value.trim().is_empty() && normalized.is_empty() {
        return Err(ProbeError::unavailable("Claude Web sessionKey must be an sk-ant- value")
            .with_code("INVALID_CLAUDE_WEB_SESSION_KEY"));
    }
    Ok(normalized)
}

/// `normalizeClaudeWebOrganizationId`.
pub fn normalize_claude_web_organization_id(value: &str) -> Result<String, ProbeError> {
    let id = value.trim();
    if !id.is_empty() && (id.len() > 128 || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')) {
        return Err(ProbeError::unavailable("Invalid Claude Web organization ID")
            .with_code("INVALID_CLAUDE_WEB_ORGANIZATION_ID"));
    }
    Ok(id.to_string())
}

/// `claudePrepaidBalanceEnabled`: the option wins, then
/// `TOKEN_MONITOR_CLAUDE_PREPAID_BALANCE`; default on.
fn prepaid_balance_enabled(env: &crate::Env, options: &ProbeOptions) -> bool {
    if let Some(value) = options.settings.get("claudePrepaidBalanceEnabled") {
        return value != &Value::Bool(false);
    }
    match helpers::env_value(env, "TOKEN_MONITOR_CLAUDE_PREPAID_BALANCE") {
        None | Some("") => true,
        Some(text) => helpers::parse_boolean(Some(&Value::String(text.to_string())), true),
    }
}

/// `claudeWebCookie(env, options)`.
fn claude_web_cookie(env: &crate::Env, options: &ProbeOptions) -> String {
    match options.settings.get("claudeWebCookie") {
        Some(value) => normalize_claude_web_cookie(value.as_str().unwrap_or("")),
        None => normalize_claude_web_cookie(helpers::env_value(env, "CLAUDE_WEB_COOKIE").unwrap_or("")),
    }
}

fn claude_web_organizations(body: &Value) -> Vec<Value> {
    [Some(body), body.get("organizations"), body.get("data")]
        .into_iter()
        .flatten()
        .find_map(|v| v.as_array().cloned())
        .unwrap_or_default()
}

fn claude_web_organization_id(organization: &Value) -> String {
    helpers::text_of(organization, &["uuid", "id", "organization_uuid"]).trim().to_string()
}

fn organization_capabilities(organization: &Value) -> Vec<String> {
    let mut out: Vec<String> = organization
        .get("capabilities")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .map(|c| match c {
            Value::String(s) => s.trim().to_lowercase(),
            Value::Null => String::new(),
            other => other.to_string().trim().to_lowercase(),
        })
        .filter(|c| !c.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `claudeCapabilityPlan`: the plan alias key a capability list names.
fn capability_plan(capabilities: &[String], organization: &Value) -> &'static str {
    let has = |c: &str| capabilities.iter().any(|x| x == c);
    if has("claude_max") {
        return "max";
    }
    if has("claude_pro") {
        return "pro";
    }
    if !has("raven") {
        return "";
    }
    let raven = helpers::text_of(organization, &["raven_type"]).trim().to_lowercase();
    match raven.as_str() {
        "" => "",
        "enterprise" => "enterprise",
        _ => "team",
    }
}

/// `claudeSeatTier`: only a recognised plan in front of the seat level.
fn seat_tier(membership: &Value) -> String {
    let cleaned = clean_plan_text(&helpers::text_of(membership, &["seat_tier"]), &[]);
    let plan = cleaned.split(' ').next().unwrap_or("").to_string();
    if helpers::plan_label_alias(&plan).is_some() { plan } else { String::new() }
}

/// `claudeWebEligibleOrganizations`.
fn eligible_organizations(organizations: &[Value]) -> Vec<Value> {
    let candidates: Vec<Value> =
        organizations.iter().filter(|o| !claude_web_organization_id(o).is_empty()).cloned().collect();
    let chat: Vec<Value> =
        candidates.iter().filter(|o| organization_capabilities(o).iter().any(|c| c == "chat")).cloned().collect();
    if !chat.is_empty() {
        return chat;
    }
    let non_api: Vec<Value> = candidates
        .iter()
        .filter(|o| {
            let caps = organization_capabilities(o);
            caps.len() != 1 || caps[0] != "api"
        })
        .cloned()
        .collect();
    if non_api.is_empty() { candidates } else { non_api }
}

/// One organization the settings form offers (`claudeWebOrganizationChoices`).
#[derive(Debug, Clone, PartialEq)]
pub struct OrganizationChoice {
    pub id: String,
    pub name: String,
    pub plan: String,
}

/// `claudeWebOrganizationChoices`.
pub fn claude_web_organization_choices(organizations: &[Value]) -> Vec<OrganizationChoice> {
    eligible_organizations(organizations)
        .iter()
        .map(|o| OrganizationChoice {
            id: claude_web_organization_id(o),
            name: helpers::text_of(o, &["name", "display_name"]).trim().to_string(),
            plan: capability_plan(&organization_capabilities(o), o).to_string(),
        })
        .collect()
}

/// `selectClaudeWebOrganization`.
fn select_organization(organizations: &[Value], selected_id: &str) -> Result<Option<Value>, ProbeError> {
    let eligible = eligible_organizations(organizations);
    if !selected_id.is_empty() {
        return eligible.into_iter().find(|o| claude_web_organization_id(o) == selected_id).map(Some).ok_or_else(
            || {
                ProbeError::unavailable("Selected Claude Web organization is no longer available")
                    .with_code("CLAUDE_WEB_ORGANIZATION_NOT_FOUND")
            },
        );
    }
    if eligible.len() <= 1 {
        return Ok(eligible.into_iter().next());
    }
    Err(ProbeError::unavailable("Choose a Claude Web organization")
        .with_code("CLAUDE_WEB_ORGANIZATION_SELECTION_REQUIRED"))
}

fn account_object(body: &Value) -> &Value {
    match body.get("account") {
        Some(a) if a.is_object() => a,
        _ => body,
    }
}

/// `claudeWebMembership`: exact organization matches only.
fn web_membership<'a>(body: &'a Value, organization_id: &str) -> Option<&'a Value> {
    if organization_id.is_empty() {
        return None;
    }
    let account = account_object(body);
    let memberships = account
        .get("memberships")
        .and_then(Value::as_array)
        .or_else(|| body.get("memberships").and_then(Value::as_array))?;
    memberships.iter().find(|m| {
        let org = match m.get("organization") {
            Some(o) if !o.is_null() => o,
            _ => m,
        };
        claude_web_organization_id(org) == organization_id
    })
}

/// `claudeWebAccountIdentity`.
pub fn claude_web_account_identity(body: &Value, organization: &Value) -> Result<ClaudeIdentity, ProbeError> {
    let organization_id = claude_web_organization_id(organization);
    let membership = web_membership(body, &organization_id);
    let account = account_object(body);
    let null = Value::Null;
    let member_org = membership.and_then(|m| m.get("organization")).filter(|o| o.is_object()).unwrap_or(&null);
    let account_id = helpers::text_of(account, &["uuid", "id", "account_uuid"]).trim().to_string();
    let email =
        [helpers::text_of(account, &["email_address", "email"]), helpers::text_of(body, &["email_address", "email"])]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default()
            .trim()
            .to_lowercase();
    let name = [
        helpers::text_of(member_org, &["name", "display_name"]),
        helpers::text_of(organization, &["name", "display_name"]),
        helpers::text_of(account, &["name", "display_name"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default()
    .trim()
    .to_string();
    let stable = stable_identity(&account_id, &organization_id, &email);
    if stable.is_empty() {
        return Err(identity_unavailable("Claude Web account did not include a stable account identity"));
    }
    let plan_org = if organization.is_object() { organization } else { member_org };
    let membership = membership.unwrap_or(&null);
    let plan = [
        capability_plan(&organization_capabilities(plan_org), plan_org).to_string(),
        seat_tier(membership),
        helpers::text_of(account, &["subscription_type"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    let tier = [
        helpers::text_of(membership, &["rate_limit_tier"]),
        helpers::text_of(plan_org, &["rate_limit_tier"]),
        helpers::text_of(account, &["rate_limit_tier"]),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or_default();
    Ok(ClaudeIdentity {
        account_key: hash_key(&["claude-account", &stable]),
        account_email: email,
        account_name: name,
        account_label: claude_plan_label_from_parts(&plan, &tier),
    })
}

/// `claudeWebIdentityFingerprint`.
fn web_identity_fingerprint(cookie: &str) -> String {
    if cookie.is_empty() { String::new() } else { hash_key(&["claude-web-identity-cache", cookie]) }
}

/// `claudeWebRenewedSessionKey`: the last `sessionKey=sk-ant-…` a healthy
/// response set.
fn renewed_session_key(response: &Response) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"(?i)(?:^|[,\r\n])\s*sessionKey=([^;,\r\n]+)").expect("regex"));
    if !response.ok() {
        return String::new();
    }
    let mut latest = String::new();
    for header in response.header_values("set-cookie") {
        for capture in re.captures_iter(header) {
            let value = capture[1].trim();
            if value.starts_with("sk-ant-") {
                latest = value.to_string();
            }
        }
    }
    latest
}

/// Persist a rotated session (`onClaudeWebCookieRenewed`); `true` once
/// stored. Arguments: the previous and the renewed cookie.
pub type CookieRenewed<'a> = dyn Fn(&str, &str) -> bool + 'a;

/// `createClaudeWebSession`: the session key, rotated by `Set-Cookie`.
struct WebSession<'a> {
    initial: String,
    key: String,
    reported: String,
    on_renewed: &'a CookieRenewed<'a>,
}

impl<'a> WebSession<'a> {
    fn new(cookie: &str, on_renewed: &'a CookieRenewed<'a>) -> Result<Self, ProbeError> {
        let initial = normalize_claude_web_cookie_input(cookie)?;
        let key = initial.strip_prefix("sessionKey=").unwrap_or(&initial).to_string();
        Ok(WebSession { reported: initial.clone(), initial, key, on_renewed })
    }

    fn cookie(&self) -> String {
        format!("sessionKey={}", self.key)
    }

    /// `observeResponse`: adopt a renewed key and report it once.
    fn observe(&mut self, response: &Response) {
        let renewed = renewed_session_key(response);
        if !renewed.is_empty() {
            self.key = renewed;
        }
        let cookie = self.cookie();
        if cookie != self.reported && (self.on_renewed)(&self.reported, &cookie) {
            self.reported = cookie;
        }
    }

    /// `fetchClaudeWebJson` (+ `limitStage`): the browser agent claude.ai's
    /// Cloudflare accepts, 403 read as `unauthorized` unless a challenge.
    fn fetch_json(&mut self, ctx: &ProbeContext, url: &str, stage: &str) -> Result<Value, ProbeError> {
        let cookie = self.cookie();
        let request = Request::get(url)
            .header("accept", "application/json")
            .header("cookie", cookie)
            .header("user-agent", BROWSER_USER_AGENT)
            .timeout_ms(DEFAULT_FETCH_TIMEOUT_MS);
        let response = ctx.http.send(request).map_err(|e| e.with_stage(stage))?;
        self.observe(&response);
        let options = JsonOptions { forbidden_is_unauthorized: true, ..JsonOptions::default() };
        check_response(&response, &options).map_err(|e| e.with_stage(stage))?;
        response.json().map_err(|e| e.with_stage(stage))
    }
}

/// `listClaudeWebOrganizations`: the choices the settings form offers.
pub fn list_claude_web_organizations(
    ctx: &ProbeContext,
    cookie: &str,
    on_renewed: &CookieRenewed<'_>,
) -> Result<Vec<OrganizationChoice>, ProbeError> {
    let mut session = WebSession::new(cookie, on_renewed)?;
    let body = session.fetch_json(ctx, &format!("{CLAUDE_WEB_BASE_URL}/api/organizations"), "web-organizations")?;
    Ok(claude_web_organization_choices(&claude_web_organizations(&body)))
}

/// `claudeTrancheAmount`.
fn tranche_amount(entry: &Value) -> Option<f64> {
    let raw = alias(entry, &["remaining_amount_minor_units", "remainingAmountMinorUnits", "amount_minor"])?;
    finite(Some(raw)).filter(|_| !raw.is_null()).map(|minor| minor / 100.0)
}

/// `claudePrepaidBalance`: the prepaid pool in major units.
pub fn claude_prepaid_balance(payload: &Value) -> Option<Value> {
    if !payload.is_object() {
        return None;
    }
    let minor = payload.get("amount").filter(|v| !v.is_null()).and_then(|v| finite(Some(v)))?;
    if minor < 0.0 {
        return None;
    }
    let currency = match payload.get("currency").and_then(Value::as_str).map(str::trim) {
        Some(c) if !c.is_empty() => c.to_uppercase(),
        _ => "USD".into(),
    };
    let mut tranches = Vec::new();
    for key in ["tranches", "promo_tranches"] {
        for entry in payload.get(key).and_then(Value::as_array).map(|a| a.as_slice()).unwrap_or_default() {
            let Some(amount) = tranche_amount(entry) else { continue };
            let entry_currency = match entry.get("currency").and_then(Value::as_str).map(str::trim) {
                Some(c) if !c.is_empty() => c.to_uppercase(),
                _ => currency.clone(),
            };
            tranches.push(json!({
                "amount": amount,
                "currency": entry_currency,
                "expiresAt": alias(entry, &["expires_at", "expiresAt"]).cloned().unwrap_or(Value::Null),
            }));
        }
    }
    Some(json!({
        "amount": minor / 100.0,
        "currency": currency,
        "expiresAt": alias(payload, &["next_expires_at", "nextExpiresAt"]).cloned().unwrap_or(Value::Null),
        "tranches": tranches,
    }))
}

/// `claudePrepaidFunded`.
fn prepaid_funded(balance: Option<&Value>) -> bool {
    let Some(balance) = balance else { return false };
    balance["amount"].as_f64().is_some_and(|a| a > 0.0) || balance["tranches"].as_array().is_some_and(|t| !t.is_empty())
}

/// The prepaid cache in `providerRuntimeState`, keyed on account and
/// organization (`claudePrepaidKey`), never on the rotating cookie.
struct PrepaidCache<'a> {
    state: &'a ProviderRuntimeState,
    /// `claudePrepaidBaseTtlMs`: twice the limits refresh interval.
    base_ttl_ms: i64,
}

#[derive(Debug, Clone)]
struct PrepaidEntry {
    balance: Option<Value>,
    funded: bool,
    resolved_at: i64,
}

impl PrepaidCache<'_> {
    fn new<'a>(state: &'a ProviderRuntimeState, options: &ProbeOptions) -> PrepaidCache<'a> {
        let refresh = ["limitsRefreshMs", "refreshMs"]
            .iter()
            .find_map(|k| options.settings.get(*k).and_then(|v| finite(Some(v))))
            .filter(|ms| *ms > 0.0);
        PrepaidCache { state, base_ttl_ms: refresh.map(|ms| (ms * 2.0) as i64).unwrap_or(CLAUDE_PREPAID_CACHE_TTL_MS) }
    }

    fn entries(&self) -> Vec<Value> {
        match self.state.get(CLAUDE_PREPAID_CACHE_STATE_KEY) {
            Some(Value::Array(a)) => a,
            _ => Vec::new(),
        }
    }

    fn entry(&self, key: &str) -> Option<PrepaidEntry> {
        if key.is_empty() {
            return None;
        }
        let entry = self.entries().into_iter().find(|e| e["key"] == key)?;
        Some(PrepaidEntry {
            balance: Some(entry["balance"].clone()).filter(|b| !b.is_null()),
            funded: entry["funded"].as_bool().unwrap_or(false),
            resolved_at: entry["resolvedAt"].as_i64().unwrap_or(0),
        })
    }

    /// `claudeCachedPrepaid`: a fresh entry (a cached `null` counts). An
    /// unfunded pool on a credits-off account backs off six times longer.
    fn fresh(&self, key: &str, now: i64, credits_enabled: bool) -> Option<PrepaidEntry> {
        let entry = self.entry(key)?;
        let idle = !credits_enabled && !entry.funded;
        let ttl = if idle { self.base_ttl_ms * CLAUDE_PREPAID_IDLE_TTL_FACTOR } else { self.base_ttl_ms };
        (now - entry.resolved_at <= ttl).then_some(entry)
    }

    /// `staleClaudePrepaid`.
    fn stale(&self, key: &str) -> Option<Value> {
        self.entry(key)?.balance
    }

    /// `cacheClaudePrepaid`.
    fn put(&self, key: &str, balance: Option<Value>, now: i64) -> Option<Value> {
        if key.is_empty() {
            return balance;
        }
        let mut entries: Vec<Value> = self.entries().into_iter().filter(|e| e["key"] != key).collect();
        entries.push(json!({
            "key": key,
            "balance": balance.clone().unwrap_or(Value::Null),
            "funded": prepaid_funded(balance.as_ref()),
            "resolvedAt": now,
        }));
        while entries.len() > CLAUDE_IDENTITY_CACHE_MAX_ENTRIES {
            entries.remove(0);
        }
        self.state.set(CLAUDE_PREPAID_CACHE_STATE_KEY, Value::Array(entries));
        balance
    }
}

/// `claudePrepaidKey`.
fn prepaid_key(account_key: &str, organization_id: &str) -> String {
    if account_key.is_empty() { String::new() } else { format!("{account_key}|{organization_id}") }
}

/// `claudePrepaidRefused`: a 403/404 this account will get again (a
/// Cloudflare challenge is an interstitial, not a refusal).
fn prepaid_refused(error: &ProbeError) -> bool {
    error.code != crate::error::SOURCE_CHALLENGE && matches!(error.http_status, Some(403 | 404))
}

/// `fetchClaudeWebLimits`: one row for a claude.ai session.
pub fn fetch_claude_web_limits(
    cookie: &str,
    options: &ProbeOptions,
    ctx: &ProbeContext,
    on_renewed: &CookieRenewed<'_>,
) -> Result<Value, ProbeError> {
    let now = now_ms();
    let mut session = WebSession::new(cookie, on_renewed)?;
    let cache = IdentityCache { state: &ctx.runtime_state };
    let fingerprint = web_identity_fingerprint(cookie);
    let selected_id = normalize_claude_web_organization_id(&options.text("claudeWebOrganizationId"))?;
    let mut context = cache.get(&fingerprint, now, false).filter(|c| c.selected_organization_id == selected_id);
    let usage_url = |org: &str| {
        format!(
            "{CLAUDE_WEB_BASE_URL}/api/organizations/{}/usage?{CLAUDE_RESET_GRANTS_QUERY}",
            encode_uri_component(org)
        )
    };
    let usage = match &context {
        Some(cached) => session.fetch_json(ctx, &usage_url(&cached.organization_id), "web-usage")?,
        None => {
            let stale = cache.get(&fingerprint, now, true);
            let body =
                session.fetch_json(ctx, &format!("{CLAUDE_WEB_BASE_URL}/api/organizations"), "web-organizations")?;
            let organizations = claude_web_organizations(&body);
            let organization = select_organization(&organizations, &selected_id)?.unwrap_or(Value::Null);
            let organization_id = claude_web_organization_id(&organization);
            if organization_id.is_empty() {
                return Err(ProbeError::unavailable("Claude Web organization not found"));
            }
            ctx.cancel.check()?;
            let usage = session.fetch_json(ctx, &usage_url(&organization_id), "web-usage")?;
            ctx.cancel.check()?;
            let account = session
                .fetch_json(ctx, &format!("{CLAUDE_WEB_BASE_URL}/api/account"), "web-account")
                .and_then(|body| claude_web_account_identity(&body, &organization));
            context = Some(match account {
                Ok(identity) => cache.put(
                    &fingerprint,
                    CachedIdentity {
                        identity,
                        organization_id: organization_id.clone(),
                        selected_organization_id: selected_id.clone(),
                        resolved_at: now,
                    },
                    now,
                ),
                Err(error) => match stale.filter(|s| s.organization_id == organization_id) {
                    Some(stale) => CachedIdentity { selected_organization_id: selected_id.clone(), ..stale },
                    None => {
                        if error.is_abort() {
                            return Err(error);
                        }
                        return Err(identity_unavailable(
                            "Claude Web usage is available, but stable account identity could not be resolved",
                        )
                        .with_cause(error));
                    }
                },
            });
            usage
        }
    };
    let context = context.expect("identity context resolved above");
    let renewed = session.cookie();
    if renewed != session.initial {
        let renewed_fingerprint = web_identity_fingerprint(&renewed);
        if renewed_fingerprint != fingerprint {
            cache.put(&renewed_fingerprint, context.clone(), now);
        }
    }
    let wants_prepaid = prepaid_balance_enabled(&ctx.env, options);
    let credits_enabled = usage_credits_enabled(&usage);
    let key = prepaid_key(&context.identity.account_key, &context.organization_id);
    let prepaid = PrepaidCache::new(&ctx.runtime_state, options);
    let cached = if wants_prepaid { prepaid.fresh(&key, now, credits_enabled) } else { None };
    let mut balance = cached.as_ref().and_then(|c| c.balance.clone());
    if wants_prepaid && cached.is_none() {
        ctx.cancel.check()?;
        let url = format!(
            "{CLAUDE_WEB_BASE_URL}/api/organizations/{}/prepaid/credits",
            encode_uri_component(&context.organization_id)
        );
        match session.fetch_json(ctx, &url, "web-prepaid") {
            Ok(payload) => balance = prepaid.put(&key, claude_prepaid_balance(&payload), now),
            Err(error) if error.is_abort() => return Err(error),
            Err(error) => {
                if prepaid_refused(&error) {
                    prepaid.put(&key, None, now);
                } else {
                    balance = prepaid.stale(&key);
                }
            }
        }
    }
    if balance.is_some() && !credits_enabled && !prepaid_funded(balance.as_ref()) {
        balance = None;
    }
    let mut row = map_claude_usage_to_provider(
        &usage,
        &UsageMeta {
            account_key: context.identity.account_key.clone(),
            account_email: context.identity.account_email.clone(),
            account_name: context.identity.account_name.clone(),
            account_label: context.identity.account_label.clone(),
            source: "web".into(),
            updated_at: Some(iso_from_ms(now)),
            now_ms: now_ms(),
        },
    );
    if let Some(balance) = balance {
        let amount = balance["amount"].clone();
        let currency = balance["currency"].clone();
        row["balance"] = balance;
        if let Some(windows) = row["windows"].as_array_mut() {
            windows.push(json!({
                "kind": "billing",
                "metric": "credits",
                "label": "Balance",
                "remaining": amount,
                "currency": currency,
                "showMeter": false,
            }));
        }
    }
    Ok(row)
}

/// `encodeURIComponent` for an organization id.
fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Account-level wrapper
// ---------------------------------------------------------------------------

fn row_text(row: &Value, key: &str) -> String {
    row.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

/// `claudeWebAccountMetadata` + `normalizeClaudeManagedAccounts`: one saved
/// Web account (`enabled` defaults on, ids unique).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ClaudeWebAccount {
    pub id: String,
    pub organization_id: String,
    pub account_key: String,
    pub account_email: String,
    pub account_name: String,
    pub account_label: String,
    pub enabled: bool,
    /// The owner slot's credential record (`credentials`), if any.
    credential: Option<Value>,
}

/// `normalizeClaudeManagedAccounts`.
pub fn normalize_claude_managed_accounts(value: Option<&Value>) -> Vec<ClaudeWebAccount> {
    let Some(Value::Array(list)) = value else { return Vec::new() };
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for account in list {
        let text = |k: &str| helpers::text_of(account, &[k]).trim().to_string();
        let id = text("id");
        if id.is_empty() || seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        out.push(ClaudeWebAccount {
            id,
            organization_id: text("organizationId"),
            account_key: text("accountKey"),
            account_email: text("accountEmail"),
            account_name: text("accountName"),
            account_label: text("accountLabel"),
            enabled: account.get("enabled") != Some(&Value::Bool(false)),
            credential: account.get("credentials").filter(|c| !c.is_null()).cloned(),
        });
    }
    out
}

/// A saved account's session cookie: the owner slot's credential (a string
/// or a `{ cookie }` record), else the slot list's owner credential
/// (`options.claudeAccountSlots[...].owner.credential`).
fn web_account_credential(account: &ClaudeWebAccount, options: &ProbeOptions) -> String {
    let from = |v: &Value| -> String {
        match v {
            Value::String(s) => s.clone(),
            Value::Object(_) => helpers::text_of(v, &["cookie", "claudeWebCookie", "sessionKey"]),
            _ => String::new(),
        }
    };
    if let Some(credential) = &account.credential {
        let cookie = from(credential);
        if !cookie.is_empty() {
            return cookie;
        }
    }
    options
        .settings
        .get("claudeAccountSlots")
        .and_then(Value::as_array)
        .and_then(|slots| slots.iter().find(|s| helpers::text_of(s, &["id"]) == account.id))
        .and_then(|slot| slot.pointer("/owner/credential"))
        .map(from)
        .unwrap_or_default()
}

/// The local (OAuth/CLI) lane: the options with the Web cookie blanked.
fn local_options(options: &ProbeOptions) -> ProbeOptions {
    let mut local = options.clone();
    local.settings.insert("claudeWebCookie".into(), json!(""));
    local
}

/// `fetchClaudeLimits`: the Web lane when a cookie is set, else the OAuth
/// lane with its CLI fallback.
fn fetch_claude_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    provider: &ClaudeLimits,
    on_renewed: &CookieRenewed<'_>,
) -> Result<Value, ProbeError> {
    let cookie = claude_web_cookie(&ctx.env, options);
    if !cookie.is_empty() {
        return fetch_claude_web_limits(&cookie, options, ctx, on_renewed);
    }
    fetch_claude_local_limits(options, ctx, provider)
}

/// Persist a legacy (provider-level) cookie rotation: compare against the
/// raw stored value when the session started from it.
fn legacy_cookie_renewal(
    ctx: &ProbeContext,
    raw: &str,
    account_id: Option<&str>,
    previous: &str,
    cookie: &str,
) -> bool {
    let previous = if normalize_claude_web_cookie(raw) == previous { raw } else { previous };
    ctx.renew_credential(&CredentialRenewal {
        provider: "claude".into(),
        field: "claudeWebCookie".into(),
        account_id: account_id.map(str::to_string),
        previous: Secret::new(previous),
        value: Secret::new(cookie),
        context: Value::Null,
    })
}

/// `fetchClaudeAccountsLimits`: the saved Web sessions, then the automatic
/// OAuth/CLI lane, scope filtering, retirements and the per-account merge.
fn fetch_claude_accounts_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    provider: &ClaudeLimits,
) -> Result<Vec<Value>, ProbeError> {
    let legacy: Vec<Value> = match options.settings.get("claudeManagedAccounts") {
        Some(Value::Array(a)) => a.clone(),
        _ => Vec::new(),
    };
    let merged = Value::Array(merged_owner_accounts(&options.settings, "claude", &legacy));
    let mut web: Vec<ClaudeWebAccount> =
        normalize_claude_managed_accounts(Some(&merged)).into_iter().filter(|a| a.enabled).collect();
    let legacy_raw = options.text("claudeWebCookie");
    let legacy_cookie = claude_web_cookie(&ctx.env, options);
    if !legacy_cookie.is_empty() {
        web.push(ClaudeWebAccount {
            id: "legacy".into(),
            organization_id: options.text("claudeWebOrganizationId"),
            enabled: true,
            credential: Some(json!(legacy_cookie)),
            ..ClaudeWebAccount::default()
        });
    }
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
    let local_options = local_options(options);
    let no_renewal = |_: &str, _: &str| false;
    if scope_field.is_none() && scope_id.is_empty() && web.is_empty() && !has_previous {
        return fetch_claude_limits(&local_options, ctx, provider, &no_renewal).map(|row| vec![row]).inspect_err(
            |error| {
                ctx.note_failure(error, "oauth", &error.stage);
            },
        );
    }

    let mut rows: Vec<Value> = Vec::new();
    let mut retained_credit_keys: Vec<String> = Vec::new();
    let mut unidentified_web_failure = false;
    // previous cookie -> renewed cookie, across accounts sharing a session.
    let renewed_cookies: RefCell<Vec<(String, String)>> = RefCell::new(Vec::new());
    let renewed_for =
        |cookie: &str| renewed_cookies.borrow().iter().find(|(old, _)| old == cookie).map(|(_, new)| new.clone());
    let now = now_ms();
    for account in &web {
        if !scope_id.is_empty() && account.id != scope_id {
            continue;
        }
        if let Some((field, value)) = &scope_field {
            let own = match *field {
                "accountKey" => &account.account_key,
                "accountEmail" => &account.account_email,
                _ => &account.account_name,
            };
            if !own.is_empty() && own.to_lowercase() != value.to_lowercase() {
                continue;
            }
        }
        ctx.cancel.check()?;
        let credential = web_account_credential(account, options);
        let cookie = renewed_for(&credential).unwrap_or_else(|| credential.clone());
        let attempt = if credential.is_empty() {
            Err(ProbeError::not_configured("Claude Web login is not configured"))
        } else {
            let mut account_options = options.clone();
            account_options.settings.insert("claudeWebCookie".into(), json!(cookie));
            account_options.settings.insert("claudeWebOrganizationId".into(), json!(account.organization_id));
            let on_renewed = |previous: &str, renewed: &str| {
                {
                    let mut map = renewed_cookies.borrow_mut();
                    for (_, current) in map.iter_mut() {
                        if current == previous {
                            *current = renewed.to_string();
                        }
                    }
                    map.retain(|(old, _)| old != previous);
                    map.push((previous.to_string(), renewed.to_string()));
                }
                if ctx.cancel.is_cancelled() {
                    return false;
                }
                let account_id = (account.id != "legacy").then_some(account.id.as_str());
                let raw = if account.id == "legacy" { legacy_raw.as_str() } else { credential.as_str() };
                legacy_cookie_renewal(ctx, raw, account_id, previous, renewed)
            };
            with_deadline(ctx, CLAUDE_ACCOUNT_TIMEOUT_MS, |ctx| {
                fetch_claude_limits(&account_options, ctx, provider, &on_renewed)
            })
        };
        let row = match attempt {
            Ok(row) => row,
            Err(error) => {
                if ctx.cancel.is_cancelled() || error.is_abort() {
                    return Err(ProbeError::aborted("cancelled"));
                }
                ctx.note_failure(&error, "web", &error.stage);
                let current = renewed_for(&cookie).unwrap_or_else(|| cookie.clone());
                let cache = IdentityCache { state: &ctx.runtime_state };
                let cached = cache.get(&web_identity_fingerprint(&normalize_claude_web_cookie(&current)), now, true);
                let identity = cached
                    .as_ref()
                    .filter(|c| c.selected_organization_id == account.organization_id)
                    .map(|c| c.identity.clone());
                let mut row = json!({
                    "provider": "claude",
                    "id": account.id,
                    "organizationId": account.organization_id,
                    "accountKey": account.account_key,
                    "accountEmail": account.account_email,
                    "accountName": account.account_name,
                    "accountLabel": account.account_label,
                    "source": "web",
                    "status": error.provider_status().as_str(),
                    "updatedAt": iso_from_ms(now_ms()),
                    "windows": [],
                });
                if let Some(identity) = identity {
                    row["accountKey"] = json!(identity.account_key);
                    row["accountEmail"] = json!(identity.account_email);
                    row["accountName"] = json!(identity.account_name);
                    row["accountLabel"] = json!(identity.account_label);
                }
                let key = row_text(&row, "accountKey");
                if key.is_empty() {
                    unidentified_web_failure = true;
                }
                let status = row_text(&row, "status");
                if ["timeout", "unavailable", "rateLimited", "sourceRateLimited", "error"].contains(&status.as_str())
                    && prepaid_balance_enabled(&ctx.env, options)
                {
                    let organization = cached
                        .as_ref()
                        .map(|c| c.organization_id.clone())
                        .filter(|o| !o.is_empty())
                        .unwrap_or_else(|| account.organization_id.clone());
                    let prepaid = PrepaidCache::new(&ctx.runtime_state, options);
                    if prepaid
                        .fresh(&prepaid_key(&key, &organization), now_ms(), true)
                        .and_then(|e| e.balance)
                        .is_some()
                    {
                        retained_credit_keys.push(key);
                    }
                }
                row
            }
        };
        rows.push(row);
    }

    let mut local: Option<Value> = None;
    // `scope.reconcileSources` is set by the managed-account service on an
    // identity switch or removal; that service (and the field on
    // `RefreshScope`) arrives with the account forms (M11).
    let reconcile_sources = false;
    let local_wanted = scope_id.is_empty()
        && (reconcile_sources
            || scope_field.is_none()
            || !rows.iter().any(|r| row_text(r, "status") == "ok" && matches_scope(r)));
    if local_wanted {
        match with_deadline(ctx, CLAUDE_LOCAL_ACCOUNT_TIMEOUT_MS, |ctx| {
            fetch_claude_limits(&local_options, ctx, provider, &no_renewal)
        }) {
            Ok(row) => local = Some(row),
            Err(error) => {
                if ctx.cancel.is_cancelled() || error.is_abort() {
                    return Err(ProbeError::aborted("cancelled"));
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
            let retired = if previous.source == "web" {
                !unidentified_web_failure
            } else {
                local_status == "ok" || local_identity_missing
            };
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
            if !unidentified_web_failure && (local_status == "ok" || local_identity_missing) {
                row.insert("removed".into(), json!(true));
            } else {
                row.insert("status".into(), json!("unavailable"));
                row.insert("windows".into(), json!([]));
            }
            result.push(Value::Object(row));
        }
    }
    // The account aggregator before the runtime's one-row-per-key commit:
    // Web-only credits survive an OAuth reading of the same subscription,
    // and a failed credential cannot replace a healthy observation.
    let (removals, live): (Vec<Value>, Vec<Value>) = result.into_iter().partition(removed);
    let summary = LimitsSummary {
        providers: live.iter().filter_map(tm_core::limits::normalize_limit_provider).collect(),
        ..LimitsSummary::default()
    };
    let device =
        DeviceLimits { device_id: String::new(), limits: summary, stale: false, sync_upload_interval_ms: None };
    let aggregated = aggregate_limits(&[device], 0, now_ms());
    let mut out: Vec<Value> = aggregated
        .providers
        .iter()
        .map(|row| {
            let mut value = serde_json::to_value(row).unwrap_or(Value::Null);
            let previous =
                options.previous_limits.iter().find(|p| p.provider == "claude" && p.account_key == row.account_key);
            let has_balance = row.balance.is_some();
            if row.status == LimitStatus::Ok
                && !has_balance
                && retained_credit_keys.contains(&row.account_key)
                && let Some(previous) = previous
                && previous.balance.is_some()
                && previous.windows.iter().any(|w| w.metric == Some(WindowMetric::Credits))
            {
                let labels: Vec<String> = previous
                    .windows
                    .iter()
                    .filter(|w| w.metric != Some(WindowMetric::Credits))
                    .map(|w| w.label.clone())
                    .collect();
                value["invalidateCachedWindowLabels"] = json!(labels);
            }
            value
        })
        .collect();
    out.extend(removals);
    Ok(out)
}

/// `runWithProbeDeadline({ deadlineMs })` for one account of several: the
/// same dispatch with a tighter deadline.
fn with_deadline<T>(
    ctx: &ProbeContext,
    deadline_ms: u64,
    run: impl FnOnce(&ProbeContext) -> Result<T, ProbeError>,
) -> Result<T, ProbeError> {
    let bound = Instant::now() + Duration::from_millis(deadline_ms);
    let deadline = Some(ctx.deadline.map_or(bound, |d| d.min(bound)));
    let mut scoped =
        ProbeContext::new(ctx.env.clone(), ctx.transport(), ctx.cancel.clone(), deadline, ctx.observer().clone());
    scoped.reason = ctx.reason.clone();
    scoped.scope = ctx.scope.clone();
    scoped.runtime_state = ctx.runtime_state.clone();
    scoped.slot = ctx.slot.clone();
    scoped.fetch_deps = ctx.fetch_deps.clone();
    scoped.on_slot_resolved = ctx.on_slot_resolved.clone();
    scoped.on_credential_renewed = ctx.on_credential_renewed.clone();
    run(&scoped).map_err(|error| {
        if error.code == crate::error::REQUEST_TIMEOUT && Instant::now() >= bound {
            ProbeError::probe_timeout(deadline_ms)
        } else {
            error
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Env;
    use crate::http::{FixtureTransport, Response};
    use std::sync::{Arc, Mutex};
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

    // -- Claude Web ---------------------------------------------------------

    const ORGS_URL: &str = "https://claude.ai/api/organizations";
    const ACCOUNT_URL: &str = "https://claude.ai/api/account";

    fn web_usage_url(org: &str) -> String {
        format!("https://claude.ai/api/organizations/{org}/usage?cedar_ember=1")
    }

    fn prepaid_url(org: &str) -> String {
        format!("https://claude.ai/api/organizations/{org}/prepaid/credits")
    }

    fn web_options(cookie: &str) -> ProbeOptions {
        let mut options = ProbeOptions::default();
        options.settings.insert("claudeWebCookie".into(), json!(cookie));
        options
    }

    fn web_fixture(usage: Value, prepaid: Value) -> Arc<FixtureTransport> {
        let orgs = json!([{ "uuid": "org-1", "name": "Example Workspace" }]);
        let prepaid = Response::new(200, Vec::new(), serde_json::to_vec(&prepaid).unwrap());
        web_fixture_with(Response::new(200, Vec::new(), serde_json::to_vec(&orgs).unwrap()), usage, prepaid)
    }

    fn renewing_orgs(cookie: &str) -> Response {
        Response::new(
            200,
            vec![("set-cookie".into(), format!("sessionKey={cookie}; Path=/; Secure; HttpOnly"))],
            serde_json::to_vec(&json!([{ "uuid": "org-1", "name": "W" }])).unwrap(),
        )
    }

    fn web_fixture_with(orgs: Response, usage: Value, prepaid: Response) -> Arc<FixtureTransport> {
        let fixtures = FixtureTransport::new();
        fixtures.respond(ORGS_URL, Ok(orgs));
        fixtures.respond_json(&web_usage_url("org-1"), 200, &usage);
        fixtures.respond(&prepaid_url("org-1"), Ok(prepaid));
        fixtures.respond_json(
            ACCOUNT_URL,
            200,
            &json!({ "uuid": "account-web", "email_address": "Owner@Example.com",
                "memberships": [{ "organization": { "uuid": "org-1", "name": "Example Workspace" },
                    "seat_tier": "max", "rate_limit_tier": "default_claude_max_20x" }] }),
        );
        fixtures
    }

    fn no_renew() -> impl Fn(&str, &str) -> bool {
        |_: &str, _: &str| false
    }

    fn enabled_unlimited() -> Value {
        usage_payload(json!({
            "extra_usage": { "is_enabled": true, "monthly_limit": null, "used_credits": 235, "currency": "USD", "decimal_places": 2 },
            "spend": { "enabled": true, "used": { "amount_minor": 235, "currency": "USD", "exponent": 2 }, "limit": null, "percent": 0 }
        }))
    }

    fn credits_off() -> Value {
        usage_payload(json!({
            "extra_usage": { "is_enabled": false, "monthly_limit": null, "used_credits": null },
            "spend": { "enabled": false, "used": { "amount_minor": 0, "currency": "USD", "exponent": 2 }, "limit": null, "percent": 0 }
        }))
    }

    fn prepaid_credits() -> Value {
        json!({ "amount": 11344, "currency": "USD", "tranches": [], "promo_tranches": [
            { "remaining_amount_minor_units": 1343, "currency": "USD", "expires_at": "2026-08-09T00:00:00Z" },
            { "remaining_amount_minor_units": 10000, "currency": "USD", "expires_at": "2026-09-19T00:00:00Z" }
        ], "next_expires_at": "2026-08-09T00:00:00Z" })
    }

    #[test]
    fn web_cookie_accepts_only_session_keys() {
        assert_eq!(normalize_claude_web_cookie("sessionKey=sk-ant-sid01-example"), "sessionKey=sk-ant-sid01-example");
        assert_eq!(normalize_claude_web_cookie("sk-ant-sid01-example"), "sessionKey=sk-ant-sid01-example");
        let mut env = Env::new();
        env.insert("CLAUDE_WEB_COOKIE".into(), "sessionKey=sk-ant-from-env".into());
        assert_eq!(claude_web_cookie(&env, &ProbeOptions::default()), "sessionKey=sk-ant-from-env");
        assert_eq!(claude_web_cookie(&env, &web_options("")), "");
        for bad in [
            "Cookie: sessionKey=sk-ant-secret; other=value",
            "anthropic-device-id=device; other=value",
            "not-a-session-key",
        ] {
            assert_eq!(normalize_claude_web_cookie_input(bad).unwrap_err().code, "INVALID_CLAUDE_WEB_SESSION_KEY");
        }
        assert_eq!(normalize_claude_web_cookie_input("").unwrap(), "");
    }

    #[test]
    fn web_lane_takes_precedence_with_stable_identity_and_browser_agent() {
        let dir = scratch("web");
        let env = env_with_config(&dir);
        let fixtures = web_fixture(usage_payload(json!({})), json!({ "amount": 0, "currency": "USD" }));
        let ctx = ProbeContext::for_test(env.clone(), fixtures.clone());
        let first = fetch_claude_web_limits("sessionKey=sk-ant-first", &web_options(""), &ctx, &no_renew()).unwrap();
        let ctx2 = ProbeContext::for_test(env, fixtures.clone());
        let second =
            fetch_claude_web_limits("sessionKey=sk-ant-rotated", &web_options(""), &ctx2, &no_renew()).unwrap();
        let p = normalized(&first);
        assert_eq!(p.source, "web");
        assert_eq!(p.account_key, normalized(&second).account_key);
        assert_eq!(
            (p.account_email.as_str(), p.account_name.as_str(), p.account_label.as_str()),
            ("owner@example.com", "Example Workspace", "Ultra")
        );
        assert!(p.balance.is_none(), "an unfunded pool contributes no balance");
        let requests = fixtures.requests.lock().unwrap();
        let urls: Vec<&str> = requests.iter().take(4).map(|r| r.url.as_str()).collect();
        assert_eq!(urls, [ORGS_URL, web_usage_url("org-1").as_str(), ACCOUNT_URL, prepaid_url("org-1").as_str()]);
        let headers: Vec<(String, String)> = requests[0].headers.clone();
        assert_eq!(
            headers,
            vec![
                ("accept".to_string(), "application/json".to_string()),
                ("cookie".to_string(), "sessionKey=sk-ant-first".to_string()),
                ("user-agent".to_string(), BROWSER_USER_AGENT.to_string()),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_session_follows_and_reports_a_renewed_key() {
        let unfunded = Response::new(200, Vec::new(), serde_json::to_vec(&json!({ "amount": 0 })).unwrap());
        let fixtures = web_fixture_with(renewing_orgs("sk-ant-renewed"), usage_payload(json!({})), unfunded);
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let renewals = RefCell::new(Vec::new());
        let on_renewed = |prev: &str, next: &str| {
            renewals.borrow_mut().push((prev.to_string(), next.to_string()));
            true
        };
        fetch_claude_web_limits("sessionKey=sk-ant-old", &web_options(""), &ctx, &on_renewed).unwrap();
        let cookies: Vec<String> = fixtures
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.headers.iter().find(|(k, _)| k == "cookie").unwrap().1.clone())
            .collect();
        assert_eq!(
            cookies,
            [
                "sessionKey=sk-ant-old",
                "sessionKey=sk-ant-renewed",
                "sessionKey=sk-ant-renewed",
                "sessionKey=sk-ant-renewed"
            ]
        );
        assert_eq!(
            renewals.into_inner(),
            [("sessionKey=sk-ant-old".to_string(), "sessionKey=sk-ant-renewed".to_string())]
        );
    }

    #[test]
    fn prepaid_balance_tranches_window_and_cache() {
        let fixtures = web_fixture(enabled_unlimited(), prepaid_credits());
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let row = fetch_claude_web_limits("sessionKey=sk-ant-sid01", &web_options(""), &ctx, &no_renew()).unwrap();
        let p = normalized(&row);
        let balance = p.balance.clone().unwrap();
        assert_eq!((balance.amount, balance.currency.as_deref()), (Some(113.44), Some("USD")));
        assert_eq!(balance.tranches.len(), 2);
        let credits: Vec<_> = p.windows.iter().filter(|w| w.metric == Some(WindowMetric::Credits)).collect();
        assert_eq!(credits.len(), 1);
        assert_eq!((credits[0].show_meter, credits[0].remaining), (false, Some(113.44)));
        // Cached: the next refresh does not re-read the pool.
        fixtures.requests.lock().unwrap().clear();
        fetch_claude_web_limits("sessionKey=sk-ant-sid01", &web_options(""), &ctx, &no_renew()).unwrap();
        assert!(fixtures.requests.lock().unwrap().iter().all(|r| !r.url.ends_with("/prepaid/credits")));
    }

    #[test]
    fn prepaid_refusal_and_credits_off_pools() {
        // A refused pool leaves the usage row and is not re-asked.
        let orgs = Response::new(200, Vec::new(), serde_json::to_vec(&json!([{ "uuid": "org-1" }])).unwrap());
        let fixtures = web_fixture_with(orgs, enabled_unlimited(), Response::new(403, Vec::new(), Vec::new()));
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let p =
            normalized(&fetch_claude_web_limits("sessionKey=sk-ant-r", &web_options(""), &ctx, &no_renew()).unwrap());
        assert_eq!(p.status, LimitStatus::Ok);
        assert!(p.balance.is_none());
        fixtures.requests.lock().unwrap().clear();
        fetch_claude_web_limits("sessionKey=sk-ant-r", &web_options(""), &ctx, &no_renew()).unwrap();
        assert!(fixtures.requests.lock().unwrap().iter().all(|r| !r.url.ends_with("/prepaid/credits")));

        // A funded pool shows while usage credits are off; an unfunded one does not.
        let funded = web_fixture(credits_off(), prepaid_credits());
        let ctx = ProbeContext::for_test(Env::new(), funded);
        let p =
            normalized(&fetch_claude_web_limits("sessionKey=sk-ant-f", &web_options(""), &ctx, &no_renew()).unwrap());
        assert_eq!(p.balance.unwrap().amount, Some(113.44));
        let unfunded = web_fixture(credits_off(), json!({ "amount": 0, "currency": "USD", "tranches": [] }));
        let ctx = ProbeContext::for_test(Env::new(), unfunded);
        let p =
            normalized(&fetch_claude_web_limits("sessionKey=sk-ant-u", &web_options(""), &ctx, &no_renew()).unwrap());
        assert!(p.balance.is_none());

        // Switching the balance off skips the request.
        let fixtures = web_fixture(enabled_unlimited(), prepaid_credits());
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let mut options = web_options("");
        options.settings.insert("claudePrepaidBalanceEnabled".into(), json!(false));
        fetch_claude_web_limits("sessionKey=sk-ant-o", &options, &ctx, &no_renew()).unwrap();
        assert!(fixtures.requests.lock().unwrap().iter().all(|r| !r.url.ends_with("/prepaid/credits")));
    }

    #[test]
    fn web_organization_selection_and_errors() {
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(
            ORGS_URL,
            200,
            &json!([{ "uuid": "org-a", "name": "A", "capabilities": ["chat"] },
                    { "uuid": "org-b", "name": "B", "capabilities": ["chat", "claude_max"] },
                    { "uuid": "org-api", "name": "API", "capabilities": ["api"] }]),
        );
        let ctx = ProbeContext::for_test(Env::new(), fixtures.clone());
        let err = fetch_claude_web_limits("sessionKey=sk-ant-m", &web_options(""), &ctx, &no_renew()).unwrap_err();
        assert_eq!(err.code, "CLAUDE_WEB_ORGANIZATION_SELECTION_REQUIRED");
        let choices = list_claude_web_organizations(&ctx, "sk-ant-m", &no_renew()).unwrap();
        assert_eq!(
            choices.iter().map(|c| (c.id.as_str(), c.plan.as_str())).collect::<Vec<_>>(),
            [("org-a", ""), ("org-b", "max")]
        );
        let mut options = web_options("");
        options.settings.insert("claudeWebOrganizationId".into(), json!("org-gone"));
        let err = fetch_claude_web_limits("sessionKey=sk-ant-m", &options, &ctx, &no_renew()).unwrap_err();
        assert_eq!(err.code, "CLAUDE_WEB_ORGANIZATION_NOT_FOUND");
        // 403 reads as unauthorized; a Cloudflare challenge does not.
        let denied = FixtureTransport::new();
        denied.respond(ORGS_URL, Ok(Response::new(403, Vec::new(), Vec::new())));
        let ctx = ProbeContext::for_test(Env::new(), denied.clone());
        let err = fetch_claude_web_limits("sessionKey=sk-ant-d", &web_options(""), &ctx, &no_renew()).unwrap_err();
        assert_eq!((err.status.as_str(), err.stage.as_str()), ("unauthorized", "web-organizations"));
        let challenged = FixtureTransport::new();
        challenged
            .respond(ORGS_URL, Ok(Response::new(403, vec![("cf-mitigated".into(), "challenge".into())], Vec::new())));
        let ctx = ProbeContext::for_test(Env::new(), challenged);
        let err = fetch_claude_web_limits("sessionKey=sk-ant-d", &web_options(""), &ctx, &no_renew()).unwrap_err();
        assert_eq!(err.status, "unavailable");
    }

    #[test]
    fn web_identity_plans() {
        let personal = |org: Value| {
            claude_web_account_identity(
                &json!({ "uuid": "account-personal", "email_address": "owner@example.com",
                    "memberships": [{ "role": "admin", "seat_tier": null, "organization": { "uuid": "org-personal", "name": "Personal" } }] }),
                &org,
            )
            .unwrap()
            .account_label
        };
        assert_eq!(
            personal(
                json!({ "uuid": "org-personal", "capabilities": ["chat", "claude_pro"], "rate_limit_tier": "default_claude_ai" })
            ),
            "Pro"
        );
        assert_eq!(
            personal(
                json!({ "uuid": "org-personal", "capabilities": ["chat", "claude_max"], "rate_limit_tier": "default_claude_max_20x" })
            ),
            "Ultra"
        );
        assert_eq!(
            personal(json!({ "uuid": "org-personal", "capabilities": ["chat", "raven"], "raven_type": "team" })),
            "Team"
        );
        assert_eq!(personal(json!({ "uuid": "org-personal", "capabilities": ["chat"] })), "");
        let err = claude_web_account_identity(&json!({}), &json!({})).unwrap_err();
        assert_eq!(err.code, CLAUDE_IDENTITY_UNAVAILABLE);
    }

    #[test]
    fn saved_web_accounts_fan_out_and_persist_renewals() {
        let dir = scratch("accounts");
        let unfunded = Response::new(200, Vec::new(), serde_json::to_vec(&json!({ "amount": 0 })).unwrap());
        let fixtures = web_fixture_with(renewing_orgs("sk-ant-next"), usage_payload(json!({})), unfunded);
        let mut ctx = ProbeContext::for_test(env_with_config(&dir), fixtures.clone());
        let renewals: Arc<Mutex<Vec<CredentialRenewal>>> = Arc::default();
        let sink = renewals.clone();
        ctx.on_credential_renewed = Some(Arc::new(move |r: &CredentialRenewal| {
            sink.lock().unwrap().push(r.clone());
            true
        }));
        let mut options = web_options("sk-ant-legacy");
        options.settings.insert("claudeManagedAccounts".into(), json!([{ "id": "off", "enabled": false }]));
        let rows = ClaudeLimits::without_keychain().fetch(&options, &ctx).unwrap();
        // The legacy Web row (keyed) wins; the local lane's anonymous
        // notConfigured row is dropped.
        assert_eq!(rows.len(), 1);
        assert_eq!(normalized(&rows[0]).source, "web");
        let renewals = renewals.lock().unwrap();
        assert_eq!(renewals.len(), 1);
        assert_eq!(
            (
                renewals[0].field.as_str(),
                renewals[0].previous.expose(),
                renewals[0].value.expose(),
                renewals[0].account_id.clone()
            ),
            ("claudeWebCookie", "sk-ant-legacy", "sessionKey=sk-ant-next", None)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    // -- CLI fallback -------------------------------------------------------

    fn cli_row(lines: &[&str], now: &str) -> LimitProvider {
        normalized(&map_claude_cli_usage_to_provider(&lines.join("\n"), parse_iso_ms(now).unwrap()).unwrap())
    }

    fn window(p: &LimitProvider, kind: &str) -> Option<tm_core::limits::LimitWindow> {
        p.windows.iter().find(|w| format!("{:?}", w.kind).to_lowercase() == kind).cloned()
    }

    #[test]
    fn cli_usage_parses_compact_and_colon_resets() {
        let p = cli_row(
            &[
                "Current session",
                "1% used",
                "Resets4pm(Asia/Hong_Kong)",
                "Current week (all models)",
                "0% used",
                "ResetsJun19at6pm(Asia/Hong_Kong)",
            ],
            "2026-06-13T07:00:00Z",
        );
        let (session, weekly) = (window(&p, "session").unwrap(), window(&p, "weekly").unwrap());
        assert_eq!(session.reset_description, "Resets 4pm");
        assert_eq!(weekly.reset_description, "Resets Jun 19 at 6pm");
        assert!(session.resets_at.is_some() && weekly.resets_at.is_some());
        assert_eq!(p.source, "cli");
        let p = cli_row(
            &["Current session", "95% left", "Resets:4pm", "Current week (all models)", "80% left", "Resets:Jun 19"],
            "2026-06-13T07:00:00Z",
        );
        assert_eq!(window(&p, "session").unwrap().reset_description, "Resets:4pm");
        assert_eq!(window(&p, "weekly").unwrap().reset_description, "Resets:Jun 19");
        assert_eq!(window(&p, "session").unwrap().used_percent, Some(5.0));
        // Out-of-order PTY redraws are recovered by shape.
        let p = cli_row(
            &[
                "Current session",
                "1% used",
                "Current week (all models)",
                "0% used",
                "Resets4pm(Asia/Hong_Kong)",
                "ResetsJun19at6pm(Asia/Hong_Kong)",
            ],
            "2026-06-13T07:00:00Z",
        );
        assert_eq!(window(&p, "session").unwrap().reset_description, "Resets 4pm");
        assert_eq!(window(&p, "weekly").unwrap().reset_description, "Resets Jun 19 at 6pm");
        // Time-only resets keep their own sections.
        let p = cli_row(
            &[
                "Current session",
                "69% used",
                "Resets 5am (Europe/Saratov)",
                "Current week (all models)",
                "87% used",
                "Resets 6pm (Europe/Saratov)",
            ],
            "2026-07-15T00:00:00Z",
        );
        assert_eq!(window(&p, "weekly").unwrap().reset_description, "Resets 6pm");
    }

    #[test]
    fn cli_usage_never_borrows_other_sections() {
        let p = cli_row(&["Current session", "Current week", "80% left", "Resets Jul 22"], "2026-07-15T00:00:00Z");
        assert_eq!(p.windows.len(), 1);
        assert_eq!(p.windows[0].remaining_percent, Some(80.0));
        for text in ["Plan: Ultra", "65% left", "Current week (Sonnet only)\n65% left"] {
            let err = map_claude_cli_usage_to_provider(text, 0).unwrap_err();
            assert_eq!((err.status.as_str(), err.message.as_str()), ("unavailable", "Claude CLI usage missing quota"));
        }
        let p = cli_row(
            &[
                "Current session",
                "95% left",
                "Resets 6pm",
                "Current week (all models)",
                "Current week (Sonnet only)",
                "80% left",
                "Resets Jun 19",
            ],
            "2026-06-13T07:00:00Z",
        );
        assert!(window(&p, "weekly").is_none());
        let p = cli_row(
            &[
                "Current session",
                "95% left",
                "Resets 6pm",
                "Current week (all models)",
                "40% left",
                "Current week (Sonnet only)",
                "80% left",
                "Resets Jun 19",
            ],
            "2026-06-13T07:00:00Z",
        );
        let weekly = window(&p, "weekly").unwrap();
        assert_eq!(
            (weekly.remaining_percent, weekly.reset_description.as_str(), weekly.resets_at),
            (Some(40.0), "", None)
        );
    }

    #[test]
    fn cli_usage_identity_and_plans() {
        let p = cli_row(
            &[
                "Current session",
                "95% left",
                "Resets 6pm",
                "Current week",
                "80% left",
                "Resets Jul 30",
                "Account: owner@example.com",
                "Organization: Example Team",
                "Plan: Max",
            ],
            "2026-07-25T00:00:00Z",
        );
        assert_eq!(
            (p.account_email.as_str(), p.account_name.as_str(), p.account_label.as_str()),
            ("owner@example.com", "Example Team", "Max")
        );
        assert_eq!(p.account_key, hash_key(&["claude-cli", "owner@example.com|Example Team"]));
        for (plan, label) in [("Max 5x", "Max"), ("Max 20x", "Ultra"), ("Max", "Max"), ("Ultra", "Ultra")] {
            let row = map_claude_cli_usage_to_provider(&format!("Current session\n95% left\nPlan: {plan}"), 0).unwrap();
            assert_eq!(row["accountLabel"], label);
        }
    }

    #[test]
    fn cli_helpers() {
        let candidates = claude_command_candidates(
            &[
                ("LOCALAPPDATA", "C:\\Users\\J\\AppData\\Local"),
                ("APPDATA", "C:\\Users\\J\\AppData\\Roaming"),
                ("USERPROFILE", "C:\\Users\\J"),
            ]
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
            "win32",
        );
        let roaming = "C:\\Users\\J\\AppData\\Roaming\\npm\\claude.cmd";
        let pos = |c: &str| candidates.iter().position(|x| x == c).unwrap();
        assert!(pos(roaming) < pos("claude.cmd") && pos("claude.cmd") < pos("claude"));
        assert!(candidates.contains(&"C:\\Users\\J\\AppData\\Local\\fnm_multishells\\claude.cmd".to_string()));
        assert!(supports_claude_printed_usage("2.1.178 (Claude Code)"));
        assert!(supports_claude_printed_usage("3.0.0"));
        assert!(!supports_claude_printed_usage("2.1.177"));
        assert!(!supports_claude_printed_usage("2.2.0-beta"));
        assert!(claude_auth_status_logged_in("Claude Code 2.1.0\n{\"loggedIn\":true,\"authMethod\":\"oauth\"}"));
        assert!(!claude_auth_status_logged_in("{\"loggedIn\":false}"));
        assert!(!claude_auth_status_logged_in("not-json"));
        let (program, args) =
            direct_invocation("C:\\npm\\claude.cmd", &["auth".into(), "".into()], "win32", &Env::new());
        assert_eq!(program, "cmd.exe");
        assert_eq!(args[3], "\"\"C:\\npm\\claude.cmd\" auth \"\"\"");
    }

    struct FakeCli {
        authenticated: bool,
        text: &'static str,
        calls: Mutex<usize>,
    }

    impl ClaudeCliRunner for FakeCli {
        fn authenticated(&self, _: &ProbeContext) -> bool {
            self.authenticated
        }
        fn usage(&self, _: &ProbeContext) -> Result<String, ProbeError> {
            *self.calls.lock().unwrap() += 1;
            Ok(self.text.to_string())
        }
    }

    #[test]
    fn cli_fallback_needs_a_confirmed_login_and_keeps_oauth_errors() {
        let dir = scratch("cli");
        let ctx = ProbeContext::for_test(env_with_config(&dir), FixtureTransport::new());
        let text = "Current session\n95% left\nResets 6pm\nCurrent week\n80% left\nResets Jul 22";
        let cli = Arc::new(FakeCli { authenticated: true, text, calls: Mutex::new(0) });
        // Off by default: the CLI is never run.
        assert!(ClaudeLimits::without_keychain().with_cli(cli.clone()).fetch(&ProbeOptions::default(), &ctx).is_err());
        assert_eq!(*cli.calls.lock().unwrap(), 0);
        let mut allowed = ProbeOptions::default();
        allowed.settings.insert(ALLOW_CLI_FALLBACK_SETTING.into(), json!(true));
        let rows = ClaudeLimits::without_keychain().with_cli(cli.clone()).fetch(&allowed, &ctx).unwrap();
        let p = normalized(&rows[0]);
        assert_eq!(
            (p.source.as_str(), p.windows[0].used_percent, p.windows[1].used_percent),
            ("cli", Some(5.0), Some(20.0))
        );
        assert_eq!(*cli.calls.lock().unwrap(), 1);
        // Not positively logged in: the OAuth error stands, no /usage run.
        let cli = Arc::new(FakeCli { authenticated: false, text, calls: Mutex::new(0) });
        let err = ClaudeLimits::without_keychain().with_cli(cli.clone()).fetch(&allowed, &ctx).unwrap_err();
        assert_eq!(err.status, "notConfigured");
        assert_eq!(*cli.calls.lock().unwrap(), 0);
        // The fallback can be switched off.
        let cli = Arc::new(FakeCli { authenticated: true, text, calls: Mutex::new(0) });
        let mut options = allowed.clone();
        options.settings.insert("claudeCliFallbackEnabled".into(), json!(false));
        assert!(ClaudeLimits::without_keychain().with_cli(cli.clone()).fetch(&options, &ctx).is_err());
        assert_eq!(*cli.calls.lock().unwrap(), 0);
        // An unauthorized OAuth read is not a fallback case.
        write_credentials(&dir, &json!({ "claudeAiOauth": { "accessToken": "a" } }));
        let fixtures = FixtureTransport::new();
        fixtures.respond(USAGE_URL, Ok(Response::new(401, Vec::new(), Vec::new())));
        let ctx = ProbeContext::for_test(env_with_config(&dir), fixtures);
        let cli = Arc::new(FakeCli { authenticated: true, text, calls: Mutex::new(0) });
        assert_eq!(
            ClaudeLimits::without_keychain().with_cli(cli.clone()).fetch(&allowed, &ctx).unwrap_err().status,
            "unauthorized"
        );
        assert_eq!(*cli.calls.lock().unwrap(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_credential_helpers() {
        let json = r#"{"claudeAiOauth":{"accessToken":"a"}}"#;
        // A UTF-16 blob whose UTF-8 reading does not look like JSON.
        let utf16: Vec<u8> = "secret".encode_utf16().flat_map(|u| u.to_le_bytes()).collect();
        assert_eq!(decode_windows_credential_blob(&utf16), "s\0e\0c\0r\0e\0t");
        assert_eq!(decode_windows_credential_blob(format!("{json}\0").as_bytes()), json);
        let mut env = Env::new();
        env.insert("USERNAME".into(), "javis".into());
        assert_eq!(
            windows_credential_targets("Claude Code-credentials", &env),
            ["Claude Code-credentials", "Claude Code-credentials:javis", "Claude Code-credentials/javis"]
        );
    }

    #[test]
    fn declaration_is_valid() {
        assert!(declaration().validate().is_ok());
        assert_eq!(declaration().products(), ["claude"]);
    }
}
