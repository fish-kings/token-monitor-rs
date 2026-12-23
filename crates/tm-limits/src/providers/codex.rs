//! Codex limits (upstream `src/shared/providers/codex/{account,auth,limits}.js`).
//!
//! Ported: the ChatGPT OAuth lane — `$CODEX_HOME|~/.codex/auth.json` (read
//! only), `chatgpt_base_url` from `config.toml`, the usage endpoint and the
//! reset-credits endpoint, the JWT identity (`codexAuthIdentity`), the
//! rate-limit → window mapping (`mapCodexRateLimitsToProvider` and its
//! snapshot helpers), managed accounts (`codexManagedAccounts`) and the
//! scoped live/managed account union of `fetchCodexLimits`.
//!
//! The `codex app-server` JSON-RPC lane (opt-in via this app's own
//! `rsAllowCodexAppServerFallback`, default off) (`-s read-only -a never`,
//! `account/read` with `refreshToken: false`) is the fallback for a missing
//! or rejected OAuth read, with the one empty-quota retry. The login flow
//! (`runCodexLogin`, which writes Codex's own login) is deliberately not
//! ported: this app never logs another tool in or out.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tm_core::limits::scope::row_matches_scope;
use tm_core::limits::util::{hash_key, iso_from_ms, now_ms, parse_iso_ms};
use tm_core::limits::{LimitStatus, RefreshScope, normalize_limit_provider};

use super::group_d_util::{ChildLine, StdioChild};
use super::helpers::{self, clean_plan_text, display_plan_text};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::credentials::sources;
use crate::error::ProbeError;
use crate::http::{JsonOptions, Request, token_monitor_user_agent};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const CODEX_CHATGPT_BASE_URL: &str = "https://chatgpt.com/backend-api";
const CODEX_USAGE_TIMEOUT_MS: u64 = 30_000;
const CODEX_RESET_CREDITS_TIMEOUT_MS: u64 = 4_000;
/// `fetchCodexUsage`'s 401/403 code.
pub const CODEX_OAUTH_HTTP_UNAUTHORIZED: &str = "CODEX_OAUTH_HTTP_UNAUTHORIZED";

/// The Codex provider.
#[derive(Default)]
pub struct CodexLimits;

impl CodexLimits {
    pub fn new() -> Self {
        CodexLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "codex",
            vec![
                AccountSource {
                    id: "oauth",
                    kind: SourceKind::OAuth,
                    relation: SourceRelation::Alternative,
                    products: &["codex"],
                },
                AccountSource {
                    id: "app",
                    kind: SourceKind::Desktop,
                    relation: SourceRelation::Alternative,
                    products: &["codex"],
                },
                AccountSource {
                    id: "cli",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["codex"],
                },
            ],
        );
        decl.fields =
            vec![AccountField { kind: FieldKind::Managed, ..AccountField::credential("codexManagedAccounts") }];
        decl.account_refresh = true;
        decl
    })
}

impl LimitsProvider for CodexLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        fetch_codex_limits(options, ctx)
    }

    fn probe_jobs(&self, options: &ProbeOptions, _env: &Env) -> Option<usize> {
        let managed = normalize_codex_managed_accounts(options.settings.get("codexManagedAccounts"));
        Some(1 + managed.iter().filter(|a| a.enabled).count())
    }
}

// ---------------------------------------------------------------------------
// Small JSON helpers
// ---------------------------------------------------------------------------

/// `a ?? b ?? …`: the first key present and not null.
fn nullish<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    helpers::alias(object, keys)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

/// `a || b || …`: the first truthy key.
fn either<'a>(object: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|k| object.get(*k).filter(|v| truthy(v)))
}

/// `String(v || '').trim()` for the first truthy key.
fn text(object: &Value, keys: &[&str]) -> String {
    match either(object, keys) {
        Some(Value::String(s)) => s.trim().to_string(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn number(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) if !s.trim().is_empty() => s.trim().parse().ok(),
        Value::String(_) | Value::Null => Some(0.0),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Plan labels and windows
// ---------------------------------------------------------------------------

/// `codexPlanLabelFromParts`.
pub fn codex_plan_label_from_parts(parts: &[String]) -> String {
    let text = parts.iter().map(|p| p.trim()).find(|p| !p.is_empty()).unwrap_or("");
    if text.is_empty() || text.contains('@') {
        return String::new();
    }
    let exact = |raw: &str| -> Option<&'static str> {
        Some(match raw {
            "pro" => "Pro 200",
            "prolite" | "pro_lite" | "pro-lite" | "pro lite" => "Pro 100",
            "promax" | "pro_max" | "pro-max" | "pro max" => "Pro 500",
            _ => return None,
        })
    };
    if let Some(label) = exact(&text.to_lowercase()) {
        return label.into();
    }
    let cleaned = clean_plan_text(text, &["codex", "chatgpt", "openai"]);
    if cleaned.is_empty() {
        return String::new();
    }
    if let Some(label) = exact(&cleaned) {
        return label.into();
    }
    let alias = match cleaned.as_str() {
        "free" => "Free",
        "plus" => "Plus",
        "max" => "Max",
        "team" | "teams" => "Team",
        "enterprise" | "enterprise cbp usage based" => "Enterprise",
        "self serve business usage based" => "Business",
        _ => return display_plan_text(&cleaned, None),
    };
    alias.into()
}

/// `codexWindowKind`.
fn codex_window_kind(name: &str, window: &Value) -> &'static str {
    let mins = number(either(window, &["windowDurationMins", "window_duration_mins"])).unwrap_or(0.0);
    if mins == 30.0 * 24.0 * 60.0 {
        "billing"
    } else if mins >= 7.0 * 24.0 * 60.0 {
        "weekly"
    } else if mins >= 24.0 * 60.0 {
        "daily"
    } else if mins == 5.0 * 60.0 {
        "session"
    } else if name.eq_ignore_ascii_case("secondary") {
        "weekly"
    } else {
        "session"
    }
}

fn has_rate_limit_windows(snapshot: &Value) -> bool {
    snapshot.is_object() && (truthy_key(snapshot, "primary") || truthy_key(snapshot, "secondary"))
}

fn truthy_key(object: &Value, key: &str) -> bool {
    object.get(key).is_some_and(truthy)
}

/// `codexRateLimitsById`.
fn rate_limits_by_id(payload: &Value) -> Map<String, Value> {
    either(payload, &["rateLimitsByLimitId", "rate_limits_by_limit_id"])
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

/// `normalizeCodexUsageWindow`.
fn normalize_usage_window(window: Option<&Value>) -> Option<Value> {
    let window = window.filter(|w| w.is_object())?;
    let mut out = window.as_object().cloned().unwrap_or_default();
    out.insert("usedPercent".into(), nullish(window, &["usedPercent", "used_percent"]).cloned().unwrap_or(Value::Null));
    out.insert(
        "resetsAt".into(),
        nullish(window, &["resetsAt", "resetAt", "reset_at"]).cloned().unwrap_or(Value::Null),
    );
    let seconds = nullish(window, &["limitWindowSeconds", "limit_window_seconds"]).and_then(|v| number(Some(v)));
    match seconds {
        Some(s) => out.insert("windowDurationMins".into(), json!(s / 60.0)),
        None => out.remove("windowDurationMins"),
    };
    Some(Value::Object(out))
}

/// `normalizeCodexUsageRateLimit`.
fn normalize_usage_rate_limit(
    rate_limit: Option<&Value>,
    limit_id: &str,
    limit_name: &str,
    plan_type: Option<&Value>,
    credits: Option<&Value>,
) -> Value {
    let source = rate_limit.filter(|r| r.is_object()).cloned().unwrap_or(json!({}));
    let mut out = Map::new();
    if let Some(primary) = normalize_usage_window(either(&source, &["primaryWindow", "primary_window"])) {
        out.insert("primary".into(), primary);
    }
    if let Some(secondary) = normalize_usage_window(either(&source, &["secondaryWindow", "secondary_window"])) {
        out.insert("secondary".into(), secondary);
    }
    if let Some(c) = source.get("credits").or(credits) {
        out.insert("credits".into(), c.clone());
    }
    if !limit_id.is_empty() {
        out.insert("limitId".into(), json!(limit_id));
    }
    if !limit_name.is_empty() {
        out.insert("limitName".into(), json!(limit_name));
    }
    if let Some(plan) = plan_type {
        out.insert("planType".into(), plan.clone());
    }
    Value::Object(out)
}

/// `normalizeCodexUsagePayload`: the OAuth usage body in the RPC shape.
pub fn normalize_codex_usage_payload(payload: &Value) -> Value {
    let Some(map) = payload.as_object() else { return payload.clone() };
    let has_usage_shape = ["rateLimit", "rate_limit", "additionalRateLimits", "additional_rate_limits"]
        .iter()
        .any(|k| map.contains_key(*k));
    if !has_usage_shape {
        return payload.clone();
    }
    let plan_type = nullish(payload, &["planType", "plan_type"]);
    let rate_limit = nullish(payload, &["rateLimit", "rate_limit"]);
    let rate_limits = normalize_usage_rate_limit(rate_limit, "codex", "", plan_type, payload.get("credits"));
    let mut by_id = rate_limits_by_id(payload);
    by_id.insert("codex".into(), rate_limits.clone());
    if let Some(Value::Array(additional)) = nullish(payload, &["additionalRateLimits", "additional_rate_limits"]) {
        for entry in additional.iter().filter(|e| e.is_object()) {
            let limit_id = nullish(entry, &["meteredFeature", "metered_feature"]).map(value_text).unwrap_or_default();
            if limit_id.is_empty() || limit_id == "codex" {
                continue;
            }
            let limit_name = nullish(entry, &["limitName", "limit_name"]).map(value_text).unwrap_or_default();
            let normalized = normalize_usage_rate_limit(
                nullish(entry, &["rateLimit", "rate_limit"]),
                &limit_id,
                &limit_name,
                plan_type,
                None,
            );
            by_id.insert(limit_id, normalized);
        }
    }
    let mut out = map.clone();
    out.insert("rateLimits".into(), rate_limits);
    out.insert("rateLimitsByLimitId".into(), Value::Object(by_id));
    Value::Object(out)
}

fn value_text(value: &Value) -> String {
    match value {
        Value::String(s) => s.trim().to_string(),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// `codexDirectRateLimits`.
fn direct_rate_limits(payload: &Value) -> Value {
    if let Some(direct) = either(payload, &["rateLimits", "rate_limits"]).filter(|v| v.is_object()) {
        return direct.clone();
    }
    match either(payload, &["rateLimit", "rate_limit"]).filter(|v| v.is_object()) {
        Some(wham) => {
            normalize_usage_rate_limit(Some(wham), "", "", nullish(payload, &["planType", "plan_type"]), None)
        }
        None => json!({}),
    }
}

/// `codexRateLimitWindowSignature`.
fn window_signature(snapshot: &Value) -> String {
    let parts: Vec<Value> = ["primary", "secondary"]
        .iter()
        .map(|key| match snapshot.get(*key).filter(|w| truthy(w)) {
            None => Value::Null,
            Some(w) => json!([
                key,
                nullish(w, &["usedPercent", "used_percent"]),
                nullish(w, &["resetsAt", "resets_at"]),
                nullish(w, &["windowDurationMins", "window_duration_mins"]),
            ]),
        })
        .collect();
    Value::Array(parts).to_string()
}

fn alternate_plan_type(snapshot: &Value) -> Option<String> {
    let value = nullish(snapshot, &["planType", "plan_type"]).map(value_text).unwrap_or_default();
    (!value.is_empty()).then_some(value)
}

fn parse_credits_balance(value: Option<&Value>) -> Option<f64> {
    match value? {
        Value::Number(n) => n.as_f64().filter(|f| f.is_finite() && *f >= 0.0),
        Value::String(s) => {
            let t = s.trim();
            let valid = !t.is_empty()
                && t.chars().all(|c| c.is_ascii_digit() || c == '.')
                && t.matches('.').count() <= 1
                && !t.ends_with('.');
            if !valid {
                return None;
            }
            t.parse::<f64>().ok().filter(|f| f.is_finite() && *f >= 0.0)
        }
        _ => None,
    }
}

/// `normalizeCodexCreditsSnapshot` → `(hasCredits, unlimited, balance)`.
fn normalize_credits(credits: Option<&Value>) -> Option<Value> {
    let credits = credits.filter(|c| c.is_object())?;
    if credits.get("unlimited") == Some(&Value::Bool(true)) {
        return Some(json!({ "hasCredits": true, "unlimited": true, "balance": null }));
    }
    let has =
        credits.get("hasCredits") == Some(&Value::Bool(true)) || credits.get("has_credits") == Some(&Value::Bool(true));
    let balance = parse_credits_balance(credits.get("balance"))?;
    Some(json!({ "hasCredits": has || balance > 0.0, "unlimited": false, "balance": balance }))
}

fn alternate_reset_credits(snapshot: &Value) -> Value {
    let reset =
        nullish(snapshot, &["rateLimitResetCredits", "rate_limit_reset_credits"]).cloned().unwrap_or(Value::Null);
    normalize_limit_provider(&json!({ "provider": "codex", "resetCredits": reset }))
        .and_then(|p| p.reset_credits)
        .and_then(|r| serde_json::to_value(r).ok())
        .unwrap_or(Value::Null)
}

/// `unambiguousAlternateCodexRateLimits`.
fn unambiguous_alternate(by_id: &Map<String, Value>) -> Option<Value> {
    let mut candidates: Vec<(&String, &Value)> =
        by_id.iter().filter(|(id, s)| id.as_str() != "codex" && has_rate_limit_windows(s)).collect();
    if candidates.is_empty() {
        return None;
    }
    candidates.sort_by(|a, b| a.0.cmp(b.0));
    let first_sig = window_signature(candidates[0].1);
    if candidates.iter().any(|(_, s)| window_signature(s) != first_sig) {
        return None;
    }
    let first = candidates[0].1;
    let mut consensus = Map::new();
    for key in ["primary", "secondary"] {
        if let Some(w) = first.get(key).filter(|w| truthy(w)) {
            consensus.insert(key.into(), w.clone());
        }
    }
    let plans: Vec<Option<String>> = candidates.iter().map(|(_, s)| alternate_plan_type(s)).collect();
    let lowered: std::collections::HashSet<Option<String>> =
        plans.iter().map(|p| p.as_ref().map(|s| s.to_lowercase())).collect();
    if lowered.len() == 1
        && let Some(plan) = &plans[0]
    {
        consensus.insert("planType".into(), json!(plan));
    }
    let resets: Vec<Value> = candidates.iter().map(|(_, s)| alternate_reset_credits(s)).collect();
    if resets.iter().all(|r| *r == resets[0]) && !resets[0].is_null() {
        consensus.insert("rateLimitResetCredits".into(), resets[0].clone());
    }
    Some(Value::Object(consensus))
}

/// `codexRateLimitSnapshot`.
fn rate_limit_snapshot(payload: &Value) -> Value {
    let by_id = rate_limits_by_id(payload);
    if let Some(codex) = by_id.get("codex") {
        return if truthy(codex) { codex.clone() } else { json!({}) };
    }
    let direct = direct_rate_limits(payload);
    if has_rate_limit_windows(&direct) {
        return direct;
    }
    unambiguous_alternate(&by_id).unwrap_or(direct)
}

/// `codexCreditsSnapshot`.
fn credits_snapshot(payload: &Value) -> Option<Value> {
    if let Some(retry) = payload.get(RPC_RETRY_CREDITS) {
        return Some(retry.clone()).filter(|c| !c.is_null());
    }
    let by_id = rate_limits_by_id(payload);
    let direct = direct_rate_limits(payload);
    let has_named = by_id.contains_key("codex");
    let direct_has_quota = has_rate_limit_windows(&direct);
    let primary = if has_named {
        by_id.get("codex").cloned()
    } else if direct_has_quota {
        Some(direct.clone())
    } else {
        None
    };
    if let Some(c) = primary.as_ref().and_then(|p| p.get("credits")) {
        return normalize_credits(Some(c));
    }
    if let Some(c) = payload.get("credits") {
        return normalize_credits(Some(c));
    }
    if let Some(c) = direct.get("credits") {
        return normalize_credits(Some(c));
    }
    if has_named || direct_has_quota {
        return None;
    }
    let alternates: Vec<Option<Value>> = by_id.values().map(|s| normalize_credits(s.get("credits"))).collect();
    match alternates.first() {
        Some(first) if alternates.iter().all(|a| a == first) => first.clone(),
        _ => None,
    }
}

/// `codexCreditsWindow`.
fn credits_window(payload: &Value) -> Option<Value> {
    let credits = credits_snapshot(payload)?;
    if credits["hasCredits"] != Value::Bool(true) {
        return None;
    }
    let mut window = json!({ "kind": "billing", "metric": "credits", "label": "Credits", "currency": "CREDITS", "showMeter": false });
    if credits["unlimited"] == Value::Bool(true) {
        window["detail"] = json!("Unlimited");
    } else {
        window["remaining"] = credits["balance"].clone();
    }
    Some(window)
}

/// `codexAdditionalRateLimitWindows`.
fn additional_windows(payload: &Value) -> Vec<Value> {
    let by_id = rate_limits_by_id(payload);
    if !by_id.contains_key("codex") && !has_rate_limit_windows(&direct_rate_limits(payload)) {
        return Vec::new();
    }
    let mut windows = Vec::new();
    for (limit_id, snapshot) in &by_id {
        if limit_id == "codex" || !snapshot.is_object() {
            continue;
        }
        let mut name = nullish(snapshot, &["limitName", "limit_name"]).map(value_text).unwrap_or_default();
        if name.is_empty() {
            name = limit_id.trim().to_string();
        }
        if name.is_empty() {
            continue;
        }
        for key in ["primary", "secondary"] {
            let Some(window) = snapshot.get(key).filter(|w| truthy(w)) else { continue };
            windows.push(json!({
                "kind": codex_window_kind(key, window),
                "label": name,
                "limitId": limit_id,
                "additional": true,
                "usedPercent": nullish(window, &["usedPercent", "used_percent"]),
                "resetsAt": nullish(window, &["resetsAt", "resets_at"]),
                "windowMinutes": nullish(window, &["windowDurationMins", "window_duration_mins"]),
            }));
        }
    }
    windows
}

/// `codexResetCreditsSnapshot`.
fn reset_credits_snapshot(payload: &Value) -> Value {
    let snapshot = rate_limit_snapshot(payload);
    either(payload, &["rateLimitResetCredits", "rate_limit_reset_credits"])
        .or_else(|| either(&snapshot, &["rateLimitResetCredits", "rate_limit_reset_credits"]))
        .cloned()
        .unwrap_or(Value::Null)
}

fn plan_parts(payload: &Value) -> Vec<String> {
    let snapshot = rate_limit_snapshot(payload);
    let direct = direct_rate_limits(payload);
    let codex = rate_limits_by_id(payload).get("codex").cloned().unwrap_or(json!({}));
    let account = payload.get("account").cloned().unwrap_or(json!({}));
    let sub = account.get("subscription").cloned().unwrap_or(Value::Null);
    let pairs: [(&Value, &str); 14] = [
        (&snapshot, "planType"),
        (&snapshot, "plan_type"),
        (&direct, "planType"),
        (&direct, "plan_type"),
        (&codex, "planType"),
        (&codex, "plan_type"),
        (&account, "planType"),
        (&account, "plan_type"),
        (&account, "loginMethod"),
        (&account, "login_method"),
        (&account, "plan"),
        (&sub, "planType"),
        (&sub, "plan_type"),
        (&sub, "plan"),
    ];
    pairs.iter().map(|(o, k)| o.get(*k).map(value_text).unwrap_or_default()).collect()
}

/// `codexAccountLabel`.
pub fn codex_account_label(payload: &Value) -> String {
    codex_plan_label_from_parts(&plan_parts(payload))
}

/// Identity and metadata for [`map_codex_rate_limits_to_provider`].
#[derive(Debug, Clone, Default)]
pub struct CodexMeta {
    pub account_key: String,
    pub account_label: String,
    pub account_name: String,
    pub account_email: String,
    pub workspace_kind: String,
    pub source: String,
    pub source_detail: String,
    pub updated_at: Option<String>,
}

/// `mapCodexRateLimitsToProvider`.
pub fn map_codex_rate_limits_to_provider(payload: &Value, meta: &CodexMeta) -> Value {
    let rate_limits = rate_limit_snapshot(payload);
    let mut canonical = nullish(&rate_limits, &["limitId", "limit_id"]).map(value_text).unwrap_or_default();
    if canonical.is_empty() {
        canonical = "codex".into();
    }
    let mut windows = Vec::new();
    for key in ["primary", "secondary"] {
        let Some(window) = rate_limits.get(key).filter(|w| truthy(w)) else { continue };
        let kind = codex_window_kind(key, window);
        let mut w = json!({
            "kind": kind,
            "limitId": canonical,
            "usedPercent": nullish(window, &["usedPercent", "used_percent"]),
            "resetsAt": nullish(window, &["resetsAt", "resets_at"]),
            "windowMinutes": nullish(window, &["windowDurationMins", "window_duration_mins"]),
        });
        if kind == "billing" {
            w["label"] = json!("Monthly");
        }
        windows.push(w);
    }
    windows.extend(additional_windows(payload));
    windows.extend(credits_window(payload));
    let account_email = if meta.account_email.is_empty() {
        payload.pointer("/account/email").and_then(Value::as_str).unwrap_or("").to_string()
    } else {
        meta.account_email.clone()
    };
    let source_detail = if meta.source_detail.is_empty() {
        payload.get("sourceDetail").cloned().unwrap_or(Value::Null)
    } else {
        json!(meta.source_detail)
    };
    json!({
        "provider": "codex",
        "accountKey": meta.account_key,
        "accountLabel": if meta.account_label.is_empty() { codex_account_label(payload) } else { meta.account_label.clone() },
        "accountName": meta.account_name,
        "accountEmail": account_email,
        "workspaceKind": meta.workspace_kind,
        "source": if meta.source.is_empty() { "rpc" } else { meta.source.as_str() },
        "sourceDetail": source_detail,
        "status": "ok",
        "updatedAt": meta.updated_at,
        "windows": windows,
        "resetCredits": reset_credits_snapshot(payload),
    })
}

// ---------------------------------------------------------------------------
// auth.json identity (`auth.js`)
// ---------------------------------------------------------------------------

/// `hashAccountKey`.
pub fn hash_account_key(seed: &str) -> String {
    let raw = seed.trim();
    if raw.is_empty() {
        return String::new();
    }
    if raw.starts_with("sha256:") {
        return raw.to_string();
    }
    hash_key(&["codex", raw])
}

/// `codexAccountKey(email, providerAccountId)`.
pub fn codex_account_key(email: &str, provider_account_id: &str) -> String {
    let email = email.trim().to_lowercase();
    let id = provider_account_id.trim().to_lowercase();
    if !email.is_empty() && !id.is_empty() {
        return hash_account_key(&format!("{email}\0{id}"));
    }
    hash_account_key(if id.is_empty() { &email } else { &id })
}

fn base64url_decode(input: &str) -> Option<Vec<u8>> {
    super::helpers::base64_decode_lenient(input.split('=').next().unwrap_or_default())
}

/// `decodeJwtPayload`: the unverified claims of a JWT (never sent anywhere).
pub fn decode_jwt_payload(token: &str) -> Value {
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() < 2 || parts[1].is_empty() {
        return json!({});
    }
    base64url_decode(parts[1])
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .filter(Value::is_object)
        .unwrap_or(json!({}))
}

fn auth_tokens(auth: &Value) -> &Value {
    either(auth, &["tokens"]).unwrap_or(auth)
}

/// `codexStoredAccountId`.
pub fn codex_stored_account_id(auth: &Value) -> String {
    let tokens = auth_tokens(auth);
    let a = text(tokens, &["account_id", "accountId"]);
    if !a.is_empty() {
        return a.to_lowercase();
    }
    text(auth, &["account_id", "accountId"]).to_lowercase()
}

struct AuthClaims {
    payload: Value,
    nested: Value,
    claimed_account_id: String,
    claimed_fedramp: Option<bool>,
}

/// `codexAuthClaims`.
fn auth_claims(auth: &Value) -> AuthClaims {
    let tokens = auth_tokens(auth);
    let mut id_token = text(tokens, &["id_token", "idToken"]);
    if id_token.is_empty() {
        id_token = text(auth, &["id_token", "idToken"]);
    }
    let payload = decode_jwt_payload(&id_token);
    let nested = either(&payload, &["https://api.openai.com/auth", "https://api.openai.com/profile"])
        .cloned()
        .unwrap_or(json!({}));
    let mut claimed = text(&payload, &["chatgpt_account_id"]);
    if claimed.is_empty() {
        claimed = text(&nested, &["chatgpt_account_id"]);
    }
    let claimed_fedramp = nested
        .get("chatgpt_account_is_fedramp")
        .and_then(Value::as_bool)
        .or_else(|| payload.get("chatgpt_account_is_fedramp").and_then(Value::as_bool));
    AuthClaims { payload, nested, claimed_account_id: claimed.to_lowercase(), claimed_fedramp }
}

/// `codexAuthIdentity`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CodexAuthIdentity {
    pub email: String,
    pub account_label: String,
    pub provider_account_id: String,
    pub account_key: String,
}

pub fn codex_auth_identity(auth: &Value) -> CodexAuthIdentity {
    let claims = auth_claims(auth);
    let tokens = auth_tokens(auth);
    let account = auth.get("account").cloned().unwrap_or(Value::Null);
    let first = |pairs: &[(&Value, &str)]| {
        pairs.iter().map(|(o, k)| text(o, &[*k])).find(|s| !s.is_empty()).unwrap_or_default()
    };
    let email = first(&[(&claims.payload, "email"), (&claims.nested, "email"), (&account, "email"), (auth, "email")])
        .to_lowercase();
    let account_label = first(&[
        (&claims.payload, "chatgpt_plan_type"),
        (&claims.nested, "chatgpt_plan_type"),
        (&account, "planType"),
        (&account, "plan_type"),
    ]);
    let provider_account_id = first(&[
        (tokens, "account_id"),
        (tokens, "accountId"),
        (auth, "account_id"),
        (auth, "accountId"),
        (&claims.payload, "chatgpt_account_id"),
        (&claims.nested, "chatgpt_account_id"),
    ])
    .to_lowercase();
    let account_key = codex_account_key(&email, &provider_account_id);
    CodexAuthIdentity { email, account_label, provider_account_id, account_key }
}

/// `codexOAuthRequestHeaders` (via `codexOAuthRequestContext`).
fn oauth_request_headers(auth: &Value, requested_account_id: &str, extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let claims = auth_claims(auth);
    let tokens = auth_tokens(auth);
    let mut access = text(tokens, &["access_token", "accessToken"]);
    if access.is_empty() {
        access = text(auth, &["access_token", "accessToken"]);
    }
    let requested = requested_account_id.trim().to_lowercase();
    let stored = codex_stored_account_id(auth);
    let account_id =
        [requested, stored, claims.claimed_account_id.clone()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    let fedramp =
        !account_id.is_empty() && account_id == claims.claimed_account_id && claims.claimed_fedramp == Some(true);
    let mut headers = vec![
        ("authorization".to_string(), format!("Bearer {access}")),
        ("accept".into(), "application/json".into()),
        ("user-agent".into(), token_monitor_user_agent()),
    ];
    headers.extend(extra.iter().map(|(k, v)| (k.to_string(), v.to_string())));
    if !account_id.is_empty() {
        headers.push(("chatgpt-account-id".into(), account_id));
    }
    if fedramp {
        headers.push(("x-openai-fedramp".into(), "true".into()));
    }
    headers
}

// ---------------------------------------------------------------------------
// Files
// ---------------------------------------------------------------------------

fn codex_home(env: &Env) -> Option<PathBuf> {
    helpers::config_dir(env, "CODEX_HOME", ".codex")
}

/// `codexAuthPath`.
pub fn codex_auth_path(env: &Env) -> Option<PathBuf> {
    codex_home(env).map(|h| h.join("auth.json"))
}

fn read_auth_file(path: Option<&Path>) -> Option<Value> {
    let path = path?;
    sources::read_json_credential_file(path, "Codex auth.json", None).ok().flatten().map(|j| j.into_inner())
}

/// `readCodexOAuthAuth`: the auth file with a ChatGPT access token.
fn read_codex_oauth_auth(auth_path: Option<&Path>) -> Result<Value, ProbeError> {
    let auth = read_auth_file(auth_path).ok_or_else(|| ProbeError::not_configured("Codex auth.json not found"))?;
    let tokens = auth_tokens(&auth);
    let mut access = text(tokens, &["access_token"]);
    if access.is_empty() {
        access = text(&auth, &["access_token"]);
    }
    if access.is_empty() {
        return Err(ProbeError::unauthorized("Codex access token not found"));
    }
    Ok(auth)
}

/// `parseCodexChatGptBaseUrl`.
pub fn parse_chatgpt_base_url(config: &str) -> String {
    for raw in config.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some(rest) = line.strip_prefix("chatgpt_base_url") else { continue };
        let rest = rest.trim_start();
        let Some(value) = rest.strip_prefix('=') else { continue };
        let value = value.trim();
        if value.is_empty() {
            continue;
        }
        let value = value.strip_prefix(['"', '\'']).unwrap_or(value);
        let value = value.strip_suffix(['"', '\'']).unwrap_or(value);
        return value.trim().to_string();
    }
    String::new()
}

/// `normalizeCodexChatGptBaseUrl`.
pub fn normalize_chatgpt_base_url(value: &str) -> String {
    let trimmed = value.trim();
    let mut normalized =
        if trimmed.is_empty() { CODEX_CHATGPT_BASE_URL } else { trimmed }.trim_end_matches('/').to_string();
    let lower = normalized.to_lowercase();
    if ["https://chatgpt.openai.com", "https://chat.openai.com", "https://chatgpt.com"].contains(&lower.as_str()) {
        normalized.push_str("/backend-api");
    }
    normalized
}

/// `codexChatGptBaseUrl`.
fn chatgpt_base_url(env: &Env) -> String {
    let Some(path) = codex_home(env).map(|h| h.join("config.toml")) else { return CODEX_CHATGPT_BASE_URL.into() };
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let parsed = parse_chatgpt_base_url(&text);
            if parsed.is_empty() { CODEX_CHATGPT_BASE_URL.into() } else { normalize_chatgpt_base_url(&parsed) }
        }
        Err(_) => CODEX_CHATGPT_BASE_URL.into(),
    }
}

/// `codexBackendPaths` → (usage, resetCredits).
fn backend_paths(base_url: &str) -> (&'static str, &'static str) {
    if base_url.contains("/backend-api") {
        ("/wham/usage", "/wham/rate-limit-reset-credits")
    } else {
        ("/api/codex/usage", "/api/codex/rate-limit-reset-credits")
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// One account's request context (`deps` with env, auth path and the
/// selected workspace).
struct AccountDeps<'a> {
    ctx: &'a ProbeContext,
    env: &'a Env,
    auth_path: Option<PathBuf>,
    /// `codexAccountId`: the selected managed workspace.
    account_id: String,
    /// `codexRpcStoredAccountId`.
    rpc_stored_account_id: String,
    /// `rsAllowCodexAppServerFallback` (this app's own setting, default off):
    /// the app-server may renew Codex's own login while it runs.
    allow_rpc: bool,
}

/// `rsAllowCodexAppServerFallback`: the user opted into the app-server lane.
pub const ALLOW_APP_SERVER_SETTING: &str = "rsAllowCodexAppServerFallback";

fn app_server_allowed(options: &ProbeOptions) -> bool {
    options.settings.get(ALLOW_APP_SERVER_SETTING) == Some(&Value::Bool(true))
}

fn fetch_codex_usage(deps: &AccountDeps<'_>, auth: &Value) -> Result<Value, ProbeError> {
    let headers = oauth_request_headers(auth, &deps.account_id, &[]);
    let base = chatgpt_base_url(deps.env);
    let url = format!("{base}{}", backend_paths(&base).0);
    let request = Request::get(url)
        .headers(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .timeout_ms(CODEX_USAGE_TIMEOUT_MS);
    deps.ctx
        .http
        .json(request, &JsonOptions { forbidden_is_unauthorized: true, timeout_ms: Some(CODEX_USAGE_TIMEOUT_MS) })
        .map_err(|e| {
            if e.status == LimitStatus::Unauthorized.as_str() { e.with_code(CODEX_OAUTH_HTTP_UNAUTHORIZED) } else { e }
        })
}

/// `parseCodexResetCreditsPayload`.
pub fn parse_reset_credits_payload(payload: &Value, now: i64) -> Result<Value, ProbeError> {
    let count = nullish(payload, &["available_count", "availableCount"]).and_then(|v| number(Some(v)));
    let Some(count) = count.filter(|c| c.is_finite() && *c >= 0.0) else {
        return Err(ProbeError::unavailable("Invalid Codex reset credits response"));
    };
    let mut expirations: Vec<i64> = payload
        .get("credits")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|c| c.get("status").and_then(Value::as_str).unwrap_or("").eq_ignore_ascii_case("available"))
        .filter_map(|c| nullish(c, &["expires_at", "expiresAt"]).and_then(Value::as_str).and_then(parse_iso_ms))
        .filter(|ms| *ms > now)
        .collect();
    expirations.sort();
    let isos: Vec<String> = expirations.iter().map(|ms| iso_from_ms(*ms)).collect();
    let mut out = json!({ "availableCount": count.floor(), "nextExpiresAt": isos.first() });
    if !isos.is_empty() {
        out["expirations"] = json!(isos);
    }
    Ok(out)
}

fn fetch_codex_reset_credits(deps: &AccountDeps<'_>, auth: &Value) -> Result<Value, ProbeError> {
    let base = chatgpt_base_url(deps.env);
    let url = format!("{base}{}", backend_paths(&base).1);
    let headers =
        oauth_request_headers(auth, &deps.account_id, &[("openai-beta", "codex-1"), ("originator", "Codex Desktop")]);
    let request = Request::get(url)
        .headers(headers.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .timeout_ms(CODEX_RESET_CREDITS_TIMEOUT_MS);
    let response = deps.ctx.http.send(request)?;
    if !response.ok() {
        let status = match response.status {
            401 | 403 => LimitStatus::Unauthorized,
            429 => LimitStatus::SourceRateLimited,
            _ => LimitStatus::Unavailable,
        };
        return Err(ProbeError::new(status, format!("rate-limit-reset-credits returned {}", response.status)));
    }
    parse_reset_credits_payload(&response.json()?, now_ms())
}

/// `mergeCodexResetCredits`.
fn merge_reset_credits(primary: &Value, fallback: &Value) -> Value {
    let first = primary.is_object().then_some(primary);
    let second = fallback.is_object().then_some(fallback);
    match (first, second) {
        (None, s) => s.cloned().unwrap_or(Value::Null),
        (Some(f), None) => f.clone(),
        (Some(f), Some(s)) => {
            let pick = |keys: &[&str]| nullish(f, keys).or_else(|| nullish(s, keys)).cloned();
            let expirations = pick(&["expirations", "expirationTimes", "expiresAtList", "expires_at_list"]);
            let mut out = json!({
                "availableCount": pick(&["availableCount", "available_count"]),
                "nextExpiresAt": nullish(f, &["nextExpiresAt", "next_expires_at", "expiresAt", "expires_at"])
                    .or_else(|| nullish(s, &["nextExpiresAt", "next_expires_at", "expiresAt", "expires_at"])),
            });
            if let Some(e) = expirations {
                out["expirations"] = e;
            }
            out
        }
    }
}

/// `withCodexOAuthResetCredits`: best effort.
fn with_oauth_reset_credits(payload: Value, deps: &AccountDeps<'_>, auth: Option<&Value>) -> Value {
    let existing = reset_credits_snapshot(&payload);
    let auth = match auth {
        Some(a) => a.clone(),
        None => match read_codex_oauth_auth(deps.auth_path.as_deref()) {
            Ok(a) => a,
            Err(_) => return payload,
        },
    };
    match fetch_codex_reset_credits(deps, &auth) {
        Ok(oauth) => {
            let mut out = payload;
            if let Some(map) = out.as_object_mut() {
                map.insert("rateLimitResetCredits".into(), merge_reset_credits(&oauth, &existing));
            }
            out
        }
        Err(_) => payload,
    }
}

/// `codexManagedRpcMatchesSelectedWorkspace`.
fn managed_rpc_matches_selected_workspace(deps: &AccountDeps<'_>, auth: Option<&Value>) -> bool {
    let selected = deps.account_id.trim().to_lowercase();
    if selected.is_empty() {
        return true;
    }
    let mut stored = auth.map(codex_stored_account_id).unwrap_or_default();
    if stored.is_empty() {
        stored = deps.rpc_stored_account_id.trim().to_lowercase();
    }
    !stored.is_empty() && stored == selected
}

/// `codexOAuthCanFallbackToRpc`.
fn oauth_can_fallback_to_rpc(error: &ProbeError, deps: &AccountDeps<'_>, managed_rpc_is_scoped: bool) -> bool {
    if (!deps.account_id.is_empty() && !managed_rpc_is_scoped) || deps.ctx.cancel.is_cancelled() || error.is_abort() {
        return false;
    }
    if let Some(status) = error.http_status {
        return status == 408 || status >= 500;
    }
    !["notConfigured", "unauthorized", "sourceRateLimited"].contains(&error.status.as_str())
}

// ---------------------------------------------------------------------------
// `codex app-server` JSON-RPC lane
// ---------------------------------------------------------------------------

const CODEX_RPC_TIMEOUT_MS: u64 = 20_000;
const CODEX_EMPTY_QUOTA_RETRY_DELAY_MS: u64 = 300;
/// `RPC_RETRY_CREDITS`: the wallet a retry read, which replaces the first
/// reading's (an explicit `null` included).
const RPC_RETRY_CREDITS: &str = "__tokenMonitorRpcRetryCredits";
/// `codexTransportFailure`: the app-server pipe broke (try the next binary).
const CODEX_RPC_TRANSPORT: &str = "CODEX_RPC_TRANSPORT";

/// `hasCodexQuotaData`.
fn has_quota_data(payload: &Value) -> bool {
    has_rate_limit_windows(&rate_limit_snapshot(payload))
        || credits_snapshot(payload).is_some_and(|c| c.get("hasCredits").is_some_and(truthy))
}

/// `codexPlanCanHaveQuotaWindows`.
fn plan_can_have_quota_windows(payload: &Value) -> bool {
    let raw = plan_parts(payload).into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" ").to_lowercase();
    !(raw.contains("usage_based") || raw.contains("usage based") || raw.contains("cbp"))
}

/// `shouldRetryCodexEmptyQuotaPayload`: an identified account whose plan
/// has quota windows answered without any (the app-server's cold read).
fn should_retry_empty_quota(payload: &Value) -> bool {
    if has_rate_limit_windows(&rate_limit_snapshot(payload)) || !plan_can_have_quota_windows(payload) {
        return false;
    }
    let account = payload.get("account").cloned().unwrap_or(Value::Null);
    !codex_account_label(payload).is_empty()
        || ["email", "planType", "plan_type", "type"].iter().any(|k| account.get(*k).is_some_and(truthy))
}

/// `withCodexPathHints`.
fn with_codex_path_hints(env: &Env, platform: &str) -> Env {
    let mut hints: Vec<String> = Vec::new();
    if platform == "win32" {
        if let Some(app) = helpers::env_text(env, "APPDATA") {
            hints.push(format!("{app}\\npm"));
        }
        if let Some(local) = helpers::env_text(env, "LOCALAPPDATA") {
            hints.push(format!("{local}\\pnpm"));
            hints.push(format!("{local}\\Microsoft\\WindowsApps"));
        }
        if let Some(profile) = helpers::env_text(env, "USERPROFILE") {
            hints.push(format!("{profile}\\.bun\\bin"));
        }
    } else {
        hints.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(String::from));
        if let Some(home) = helpers::env_text(env, "HOME") {
            hints.push(format!("{home}/.npm-global/bin"));
            hints.push(format!("{home}/.bun/bin"));
            hints.push(format!("{home}/.local/bin"));
        }
    }
    helpers::with_path_hints(env, &hints)
}

fn win_join(base: &str, parts: &[&str]) -> String {
    let mut out = base.trim_end_matches(['\\', '/']).to_string();
    for part in parts {
        out.push('\\');
        out.push_str(part);
    }
    out
}

fn dir_names(dir: &str) -> Vec<String> {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// `windowsCodexBinCandidates`.
fn windows_bin_candidates(bin_dir: &str) -> Vec<String> {
    let mut out = vec![win_join(bin_dir, &["codex.exe"])];
    for name in dir_names(bin_dir) {
        if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c)) {
            out.push(win_join(bin_dir, &[&name, "codex.exe"]));
        }
    }
    out
}

/// `windowsCodexPackageVersion` / `compareWindowsCodexPackages`: newest first.
fn sort_codex_packages(names: &mut [String]) {
    let version = |name: &str| -> Vec<u64> {
        let Some(rest) = name.strip_prefix("OpenAI.Codex_") else { return Vec::new() };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if !rest[digits.len()..].starts_with('_') || digits.is_empty() {
            return Vec::new();
        }
        digits.split('.').map(|p| p.parse().unwrap_or(0)).collect()
    };
    names.sort_by(|a, b| {
        let (va, vb) = (version(a), version(b));
        for i in 0..va.len().max(vb.len()) {
            let (x, y) = (va.get(i).copied().unwrap_or(0), vb.get(i).copied().unwrap_or(0));
            if x != y {
                return y.cmp(&x);
            }
        }
        a.cmp(b)
    });
}

fn codex_package_name(name: &str) -> bool {
    name.strip_prefix("OpenAI.Codex_")
        .is_some_and(|rest| !rest.is_empty() && !rest.chars().any(|c| "\\/:*?\"<>|".contains(c)))
}

/// `windowsCodexStoreCandidates`.
fn windows_store_candidates(env: &Env) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(local) = helpers::env_text(env, "LOCALAPPDATA") {
        out.extend(windows_bin_candidates(&win_join(&local, &["OpenAI", "Codex", "bin"])));
        let packages = win_join(&local, &["Packages"]);
        let mut names = dir_names(&packages);
        sort_codex_packages(&mut names);
        for name in names.iter().filter(|n| codex_package_name(n)) {
            out.extend(windows_bin_candidates(&win_join(
                &packages,
                &[name, "LocalCache", "Local", "OpenAI", "Codex", "bin"],
            )));
        }
        let alias = win_join(&local, &["Microsoft", "WindowsApps"]);
        out.push(win_join(&alias, &["codex.exe"]));
        out.push(win_join(&alias, &["Codex.exe"]));
    }
    let roots = helpers::unique_strings(
        ["PROGRAMFILES", "ProgramW6432"].iter().filter_map(|k| helpers::env_text(env, k)).collect::<Vec<_>>(),
    );
    for root in roots {
        let appx = win_join(&root, &["WindowsApps"]);
        let mut names = dir_names(&appx);
        sort_codex_packages(&mut names);
        for name in names.iter().filter(|n| codex_package_name(n)) {
            out.push(win_join(&appx, &[name, "app", "resources", "codex.exe"]));
            out.push(win_join(&appx, &[name, "app", "Codex.exe"]));
        }
    }
    out
}

/// `codexCommandCandidates`.
pub fn codex_command_candidates(env: &Env, platform: &str) -> Vec<String> {
    if let Some(command) = helpers::env_text(env, "TOKEN_MONITOR_CODEX_COMMAND") {
        return vec![command];
    }
    let mut out: Vec<String> = Vec::new();
    if platform == "darwin" {
        out.extend(
            [
                "/Applications/Codex.app/Contents/Resources/codex",
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
                "/Applications/ChatGPT.app/Contents/Resources/codex",
            ]
            .map(String::from),
        );
    } else if platform == "win32" {
        let local = helpers::env_text(env, "LOCALAPPDATA");
        if let Some(local) = &local {
            out.push(win_join(local, &["Programs", "Codex", "resources", "codex.exe"]));
        }
        for key in ["PROGRAMFILES", "PROGRAMFILES(X86)"] {
            if let Some(root) = helpers::env_text(env, key) {
                out.push(win_join(&root, &["Codex", "resources", "codex.exe"]));
            }
        }
        out.extend(windows_store_candidates(env));
        out.push("codex.exe".into());
        if let Some(app) = helpers::env_text(env, "APPDATA") {
            out.push(win_join(&app, &["npm", "codex.cmd"]));
        }
        out.push("codex.cmd".into());
        if let Some(local) = &local {
            out.push(win_join(local, &["Programs", "Codex", "Codex.exe"]));
        }
    }
    out.push("codex".into());
    helpers::unique_strings(out)
}

/// `existingCodexCommandCandidates`: absolute candidates must exist; a bare
/// `codex.cmd` on Windows must be on the hinted `PATH`.
fn existing_codex_candidates(candidates: Vec<String>, env: &Env, platform: &str) -> Vec<String> {
    candidates
        .into_iter()
        .filter(|candidate| {
            let absolute = Path::new(candidate).is_absolute()
                || (platform == "win32" && (candidate.starts_with("\\\\") || candidate.chars().nth(1) == Some(':')));
            if absolute {
                return Path::new(candidate).exists();
            }
            if platform == "win32"
                && candidate == "codex.cmd"
                && helpers::env_text(env, "TOKEN_MONITOR_CODEX_COMMAND").is_none()
            {
                let hinted = with_codex_path_hints(env, platform);
                let search = hinted
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("path"))
                    .map(|(_, v)| v.clone())
                    .unwrap_or_default();
                return Path::new(candidate).exists()
                    || search
                        .split(';')
                        .filter(|d| !d.is_empty())
                        .any(|d| Path::new(d.trim_matches('"')).join(candidate).exists());
            }
            true
        })
        .collect()
}

/// `quoteWindowsCmdArg`.
fn quote_windows_cmd_arg(value: &str) -> String {
    if !value.is_empty() && value.chars().all(|c| c.is_ascii_alphanumeric() || "_./:=\\-".contains(c)) {
        return value.to_string();
    }
    static QUOTE: OnceLock<regex::Regex> = OnceLock::new();
    static TRAIL: OnceLock<regex::Regex> = OnceLock::new();
    let escaped = QUOTE.get_or_init(|| regex::Regex::new(r#"(\\*)""#).expect("regex")).replace_all(value, "$1$1\\\"");
    let escaped = TRAIL.get_or_init(|| regex::Regex::new(r"(\\+)$").expect("regex")).replace(&escaped, "$1$1");
    format!("\"{escaped}\"")
}

/// `codexSpawnSpec`: a read-only, never-approving app-server.
fn codex_spawn_spec(command: &str, platform: &str) -> (String, Vec<String>) {
    let args: Vec<String> = ["-s", "read-only", "-a", "never", "app-server"].map(String::from).to_vec();
    let lower = command.to_lowercase();
    if platform != "win32" || !(lower.ends_with(".cmd") || lower.ends_with(".bat")) {
        return (command.to_string(), args);
    }
    let line = std::iter::once(command.to_string())
        .chain(args)
        .map(|a| quote_windows_cmd_arg(&a))
        .collect::<Vec<_>>()
        .join(" ");
    ("cmd.exe".into(), vec!["/d".into(), "/s".into(), "/c".into(), line])
}

/// `codexCommandSourceDetail`: `app`, `cli` or `unknown`.
pub fn codex_command_source_detail(command: &str, platform: &str) -> &'static str {
    let raw = command.trim();
    if raw.is_empty() {
        return "unknown";
    }
    let n = raw.replace('\\', "/").to_lowercase();
    if n.contains("/codex.app/") || n.contains("/chatgpt.app/") {
        return "app";
    }
    if platform == "win32" {
        if [
            "/programs/codex/",
            "/program files/codex/",
            "/program files (x86)/codex/",
            "/openai/codex/bin/",
            "/packages/openai.codex_",
            "/windowsapps/openai.codex_",
            "/microsoft/windowsapps/",
        ]
        .iter()
        .any(|p| n.contains(p))
        {
            return "app";
        }
        if ["codex", "codex.cmd", "codex.exe"].contains(&n.as_str())
            || ["/npm/codex.cmd", "/node_modules/@openai/codex/", "/.bun/bin/codex.exe"].iter().any(|p| n.contains(p))
        {
            return "cli";
        }
    }
    static TAIL: OnceLock<regex::Regex> = OnceLock::new();
    if TAIL.get_or_init(|| regex::Regex::new(r"(^|/)codex(\.cmd|\.exe)?$").expect("regex")).is_match(&n) {
        return "cli";
    }
    "unknown"
}

/// `createJsonRpcClient` over a line-oriented stdio child.
struct JsonRpc<'a> {
    child: StdioChild,
    next_id: u64,
    timeout: Duration,
    cancel: &'a crate::probe::CancelToken,
    closed: Option<ProbeError>,
}

fn transport_failure(message: impl Into<String>) -> ProbeError {
    ProbeError::unavailable(message).with_code(CODEX_RPC_TRANSPORT)
}

impl JsonRpc<'_> {
    fn write(&mut self, message: &Value) -> Result<(), ProbeError> {
        if let Some(error) = &self.closed {
            return Err(error.clone());
        }
        self.child.write_line(&message.to_string()).map_err(|e| {
            let failure = transport_failure(e.message);
            self.closed = Some(failure.clone());
            failure
        })
    }

    fn send(&mut self, method: &str, params: Option<Value>) -> Result<Value, ProbeError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut message = json!({ "method": method, "id": id });
        if let Some(params) = params {
            message["params"] = params;
        }
        self.write(&message)?;
        let deadline = Instant::now() + self.timeout;
        loop {
            match self.child.next_line(deadline, self.cancel)? {
                None => return Err(ProbeError::unavailable(format!("{method} timed out"))),
                Some(ChildLine::Exited(code)) => {
                    let code = code.map(|c| c.to_string()).unwrap_or_else(|| "null".into());
                    let failure = transport_failure(format!("codex app-server exited {code}"));
                    self.closed = Some(failure.clone());
                    return Err(failure);
                }
                Some(ChildLine::Line(line)) => {
                    let Ok(reply) = serde_json::from_str::<Value>(line.trim()) else { continue };
                    if reply.get("id").and_then(Value::as_u64) != Some(id) {
                        continue;
                    }
                    if let Some(error) = reply.get("error").filter(|e| !e.is_null()) {
                        let text = error
                            .get("message")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                            .unwrap_or_else(|| error.to_string());
                        return Err(ProbeError::unavailable(text));
                    }
                    return Ok(reply.get("result").cloned().unwrap_or(Value::Null));
                }
            }
        }
    }

    fn notify(&mut self, method: &str, params: Value) -> Result<(), ProbeError> {
        self.write(&json!({ "method": method, "params": params }))
    }
}

/// `shouldTryNextCodexCommand`.
fn should_try_next_command(error: &ProbeError) -> bool {
    if error.code == CODEX_RPC_TRANSPORT || error.code == "ENOENT" {
        return true;
    }
    let m = error.message.to_lowercase();
    ["app-server exited", "initialize timed out", "enoent", "not recognized", "not found"].iter().any(|p| m.contains(p))
}

/// `codexRpcPayload`.
fn codex_rpc_payload(result: &Value, account: &Value, command: &str) -> Value {
    let by_id = nullish(result, &["rateLimitsByLimitId", "rate_limits_by_limit_id"])
        .filter(|v| truthy(v))
        .cloned()
        .unwrap_or(json!({}));
    let rate_limits = nullish(result, &["rateLimits", "rate_limits"])
        .filter(|v| truthy(v))
        .cloned()
        .or_else(|| by_id.get("codex").filter(|v| truthy(v)).cloned())
        .unwrap_or(json!({}));
    let mut payload = json!({
        "account": account,
        "rateLimits": rate_limits,
        "rateLimitsByLimitId": by_id,
        "rateLimitResetCredits": nullish(result, &["rateLimitResetCredits", "rate_limit_reset_credits"]).filter(|v| truthy(v)).cloned().unwrap_or(Value::Null),
        "sourceDetail": codex_command_source_detail(command, helpers::platform()),
    });
    if let Some(credits) = result.get("credits") {
        payload["credits"] = credits.clone();
    }
    payload
}

/// `readCodexRpcWithCommand`: initialize, `account/rateLimits/read`,
/// `account/read` (`refreshToken: false`: the app-server is never asked to
/// renew the login), one empty-quota retry.
fn read_codex_rpc_with_command(command: &str, deps: &AccountDeps<'_>) -> Result<Value, ProbeError> {
    let ctx = deps.ctx;
    let platform = helpers::platform();
    let routed = crate::cli_env::resolve_limits_cli_env(deps.env, &ctx.cancel)?;
    ctx.cancel.check()?;
    let (program, args) = codex_spawn_spec(command, platform);
    let child = StdioChild::spawn(&program, &args, &with_codex_path_hints(&routed, platform))?;
    let mut rpc = JsonRpc {
        child,
        next_id: 1,
        timeout: Duration::from_millis(CODEX_RPC_TIMEOUT_MS),
        cancel: &ctx.cancel,
        closed: None,
    };
    rpc.send(
        "initialize",
        Some(json!({ "clientInfo": { "name": "token-monitor", "title": "Token Monitor", "version": env!("CARGO_PKG_VERSION") } })),
    )?;
    rpc.notify("initialized", json!({}))?;
    let mut rate_limits = rpc.send("account/rateLimits/read", None)?;
    let (account, account_error) = match rpc.send("account/read", Some(json!({ "refreshToken": false }))) {
        Ok(result) => (result.get("account").filter(|a| !a.is_null()).cloned().unwrap_or(Value::Null), None),
        Err(error) if error.is_abort() => return Err(error),
        Err(error) => (Value::Null, Some(error)),
    };
    let account_transport = account_error.as_ref().is_some_and(|e| e.code == CODEX_RPC_TRANSPORT);
    let mut payload = codex_rpc_payload(&rate_limits, &account, command);
    if account_transport && !has_quota_data(&payload) {
        return Err(account_error.expect("transport error"));
    }
    if !account_transport && should_retry_empty_quota(&payload) {
        let wake = Instant::now() + Duration::from_millis(CODEX_EMPTY_QUOTA_RETRY_DELAY_MS);
        while Instant::now() < wake {
            ctx.cancel.check()?;
            std::thread::sleep(Duration::from_millis(25).min(wake.saturating_duration_since(Instant::now())));
        }
        match rpc.send("account/rateLimits/read", None) {
            Ok(result) => {
                rate_limits = result;
                let retry = codex_rpc_payload(&rate_limits, &account, command);
                let retry_credits = credits_snapshot(&retry);
                let retry_has_quota = has_rate_limit_windows(&rate_limit_snapshot(&retry));
                if retry_has_quota || retry_credits.is_some() {
                    let credits = retry_credits.or_else(|| credits_snapshot(&payload));
                    let reset = if truthy(&retry["rateLimitResetCredits"]) {
                        retry["rateLimitResetCredits"].clone()
                    } else {
                        payload["rateLimitResetCredits"].clone()
                    };
                    let mut next = if retry_has_quota { retry } else { payload.clone() };
                    next[RPC_RETRY_CREDITS] = credits.unwrap_or(Value::Null);
                    next["rateLimitResetCredits"] = reset;
                    payload = next;
                }
            }
            Err(error) if error.is_abort() => return Err(error),
            Err(error) => {
                if error.code == CODEX_RPC_TRANSPORT && !has_quota_data(&payload) {
                    return Err(error);
                }
            }
        }
    }
    if account.is_null() && !has_quota_data(&payload) {
        return Err(ProbeError::not_configured("Codex account not configured"));
    }
    ctx.cancel.check()?;
    Ok(payload)
}

/// `readCodexRpc`: each installed Codex binary in turn while the failure
/// is about the binary itself.
fn read_codex_rpc(deps: &AccountDeps<'_>) -> Result<Value, ProbeError> {
    if !deps.allow_rpc {
        return Err(ProbeError::not_configured("Codex app-server fallback is off").with_code("CODEX_RPC_DISABLED"));
    }
    let platform = helpers::platform();
    let commands = existing_codex_candidates(codex_command_candidates(deps.env, platform), deps.env, platform);
    if commands.is_empty() {
        return Err(ProbeError::not_configured("Codex CLI not found"));
    }
    let mut last = None;
    for command in &commands {
        match read_codex_rpc_with_command(command, deps) {
            Ok(payload) => return Ok(payload),
            Err(error) => {
                if error.is_abort() || !should_try_next_command(&error) {
                    return Err(error);
                }
                last = Some(error);
            }
        }
    }
    Err(last.unwrap_or_else(|| ProbeError::not_configured("Codex CLI not found")))
}

struct UsageRead {
    payload: Value,
    source: &'static str,
    source_detail: String,
    auth: Option<Value>,
}

/// `readCodexUsageOrRpc`.
fn read_usage_or_rpc(deps: &AccountDeps<'_>) -> Result<UsageRead, ProbeError> {
    let mut latest_auth: Option<Value> = None;
    let read_oauth = |latest: &mut Option<Value>| -> Result<UsageRead, ProbeError> {
        let auth = read_codex_oauth_auth(deps.auth_path.as_deref())?;
        *latest = Some(auth.clone());
        let payload = normalize_codex_usage_payload(&fetch_codex_usage(deps, &auth)?);
        Ok(UsageRead { payload, source: "oauth", source_detail: String::new(), auth: Some(auth) })
    };
    let oauth_error = match read_oauth(&mut latest_auth) {
        Ok(read) => return Ok(read),
        Err(error) => error,
    };
    let transient = oauth_can_fallback_to_rpc(
        &oauth_error,
        deps,
        managed_rpc_matches_selected_workspace(deps, latest_auth.as_ref()),
    );
    if !["notConfigured", "unauthorized"].contains(&oauth_error.status.as_str()) && !transient {
        return Err(oauth_error.with_source("oauth"));
    }
    let rpc_payload = match read_codex_rpc(deps) {
        Ok(p) => p,
        Err(error) => {
            if transient {
                return Err(oauth_error.with_source("oauth"));
            }
            return Err(error.with_source("rpc"));
        }
    };
    let scoped = managed_rpc_matches_selected_workspace(deps, latest_auth.as_ref());
    if !deps.account_id.is_empty() || oauth_error.code == CODEX_OAUTH_HTTP_UNAUTHORIZED {
        match read_oauth(&mut latest_auth) {
            Ok(read) => return Ok(read),
            Err(retry) => {
                if !deps.account_id.is_empty() && !scoped {
                    return Err(retry.with_source("oauth"));
                }
            }
        }
    }
    let detail = rpc_payload.get("sourceDetail").map(value_text).unwrap_or_default();
    Ok(UsageRead { payload: rpc_payload, source: "rpc", source_detail: detail, auth: None })
}

// ---------------------------------------------------------------------------
// Accounts
// ---------------------------------------------------------------------------

/// `normalizeCodexManagedAccounts`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ManagedAccount {
    pub id: String,
    pub home_path: String,
    pub auth_path: String,
    pub email: String,
    pub account_key: String,
    pub account_label: String,
    pub workspace_account_id: String,
    pub workspace_label: String,
    pub workspace_kind: String,
    pub enabled: bool,
}

pub fn normalize_codex_managed_accounts(value: Option<&Value>) -> Vec<ManagedAccount> {
    let Some(Value::Array(list)) = value else { return Vec::new() };
    list.iter()
        .filter(|a| a.is_object())
        .filter_map(|a| {
            let id = text(a, &["id"]);
            let home_path = text(a, &["homePath", "codexHome"]);
            if id.is_empty() || home_path.is_empty() {
                return None;
            }
            Some(ManagedAccount {
                id,
                home_path,
                auth_path: text(a, &["authPath"]),
                email: text(a, &["email"]).to_lowercase(),
                account_key: text(a, &["accountKey"]),
                account_label: text(a, &["accountLabel", "plan"]),
                workspace_account_id: text(a, &["workspaceAccountId", "providerAccountId"]).to_lowercase(),
                workspace_label: text(a, &["workspaceLabel"]),
                workspace_kind: if a.get("workspaceKind").and_then(Value::as_str) == Some("personal") {
                    "personal".into()
                } else {
                    String::new()
                },
                enabled: a.get("enabled") != Some(&Value::Bool(false)),
            })
        })
        .collect()
}

/// `codexAccountKeyFromSeed`.
fn account_key_from_seed(seed: &str) -> String {
    let raw = seed.trim();
    if raw.starts_with("sha256:") {
        raw.to_string()
    } else {
        hash_key(&["codex", if raw.is_empty() { "account" } else { raw }])
    }
}

/// `resolvedCodexAccountKey`.
fn resolved_account_key(email: &str, workspace_account_id: &str, fallback_seed: &str) -> String {
    let email = email.trim().to_lowercase();
    let workspace = workspace_account_id.trim().to_lowercase();
    if !email.is_empty() && !workspace.is_empty() {
        return codex_account_key(&email, &workspace);
    }
    let seed = [fallback_seed, email.as_str(), workspace.as_str()].into_iter().find(|s| !s.is_empty()).unwrap_or("");
    account_key_from_seed(seed)
}

/// `managedCodexAccountKey`.
fn managed_account_key(account: &ManagedAccount, identity: &CodexAuthIdentity, resolved_email: &str) -> String {
    let email = [resolved_email, identity.email.as_str(), account.email.as_str()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .trim()
        .to_lowercase();
    let workspace = [account.workspace_account_id.as_str(), identity.provider_account_id.as_str()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let seed = [
        account.account_key.as_str(),
        identity.account_key.as_str(),
        email.as_str(),
        account.id.as_str(),
        account.home_path.as_str(),
    ]
    .into_iter()
    .find(|s| !s.is_empty())
    .unwrap_or("");
    resolved_account_key(&email, workspace, seed)
}

/// `fetchManagedCodexAccountLimits`: never fails; errors become status rows.
fn fetch_managed_account(account: &ManagedAccount, ctx: &ProbeContext, allow_rpc: bool) -> Value {
    let now = now_ms();
    let mut env = (*ctx.env).clone();
    env.insert("CODEX_HOME".into(), account.home_path.clone());
    let auth_path = if account.auth_path.is_empty() {
        Path::new(&account.home_path).join("auth.json")
    } else {
        PathBuf::from(&account.auth_path)
    };
    let initial_auth = read_auth_file(Some(&auth_path));
    let initial_identity = initial_auth.as_ref().map(codex_auth_identity).unwrap_or_default();
    let deps = AccountDeps {
        ctx,
        env: &env,
        auth_path: Some(auth_path),
        account_id: account.workspace_account_id.clone(),
        rpc_stored_account_id: initial_auth.as_ref().map(codex_stored_account_id).unwrap_or_default(),
        allow_rpc,
    };
    match read_usage_or_rpc(&deps) {
        Ok(read) => {
            let payload = with_oauth_reset_credits(read.payload, &deps, read.auth.as_ref());
            let identity = read.auth.as_ref().map(codex_auth_identity).unwrap_or(initial_identity);
            let email = [
                account.email.clone(),
                identity.email.clone(),
                payload.pointer("/account/email").map(value_text).unwrap_or_default(),
            ]
            .into_iter()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
            let label = codex_account_label(&payload);
            map_codex_rate_limits_to_provider(
                &payload,
                &CodexMeta {
                    account_key: managed_account_key(account, &identity, &email),
                    account_email: email,
                    account_label: if label.is_empty() { account.account_label.clone() } else { label },
                    account_name: account.workspace_label.clone(),
                    workspace_kind: account.workspace_kind.clone(),
                    updated_at: Some(iso_from_ms(now)),
                    source: read.source.into(),
                    source_detail: "managed".into(),
                },
            )
        }
        Err(error) => {
            if !error.is_abort() {
                ctx.note_failure(&error, if error.source.is_empty() { "oauth" } else { &error.source }, &error.stage);
            }
            let email = if account.email.is_empty() { initial_identity.email.clone() } else { account.email.clone() };
            json!({
                "provider": "codex",
                "accountKey": managed_account_key(account, &initial_identity, &email),
                "accountEmail": email,
                "accountLabel": account.account_label,
                "accountName": account.workspace_label,
                "workspaceKind": account.workspace_kind,
                "source": if error.source.is_empty() { "oauth" } else { error.source.as_str() },
                "sourceDetail": "managed",
                "status": error.provider_status().as_str(),
                "updatedAt": iso_from_ms(now),
                "windows": [],
            })
        }
    }
}

/// `readLiveCodexIdentity`.
fn live_identity(env: &Env) -> CodexAuthIdentity {
    read_auth_file(codex_auth_path(env).as_deref()).as_ref().map(codex_auth_identity).unwrap_or_default()
}

/// `fetchLiveCodexAccount`.
fn fetch_live_account(ctx: &ProbeContext, managed: &[ManagedAccount], allow_rpc: bool) -> Result<Value, ProbeError> {
    let now = now_ms();
    let auth_path = codex_auth_path(&ctx.env);
    let deps = AccountDeps {
        ctx,
        env: &ctx.env,
        auth_path: auth_path.clone(),
        account_id: String::new(),
        rpc_stored_account_id: String::new(),
        allow_rpc,
    };
    let read = read_usage_or_rpc(&deps)?;
    let payload = with_oauth_reset_credits(read.payload, &deps, read.auth.as_ref());
    let identity = match &read.auth {
        Some(auth) => codex_auth_identity(auth),
        None => live_identity(&ctx.env),
    };
    let payload_email = payload.pointer("/account/email").map(value_text).unwrap_or_default();
    let email = if identity.email.is_empty() { payload_email.clone() } else { identity.email.clone() };
    let fallback_seed = if payload_email.is_empty() {
        format!(
            "{}:{}:{}",
            payload
                .pointer("/account/type")
                .map(value_text)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "account".into()),
            payload.pointer("/account/planType").map(value_text).unwrap_or_default(),
            auth_path.map(|p| p.display().to_string()).unwrap_or_default(),
        )
    } else {
        payload_email
    };
    let seed = if identity.account_key.is_empty() { fallback_seed } else { identity.account_key.clone() };
    let account_key = resolved_account_key(&email, &identity.provider_account_id, &seed);
    let matching =
        managed.iter().find(|a| managed_account_key(a, &CodexAuthIdentity::default(), &a.email) == account_key);
    Ok(map_codex_rate_limits_to_provider(
        &payload,
        &CodexMeta {
            account_key,
            account_email: email,
            account_label: codex_account_label(&payload),
            account_name: matching.map(|a| a.workspace_label.clone()).unwrap_or_default(),
            workspace_kind: matching.map(|a| a.workspace_kind.clone()).unwrap_or_default(),
            updated_at: Some(iso_from_ms(now)),
            source: read.source.into(),
            source_detail: read.source_detail,
        },
    ))
}

/// `fetchCodexLimits`.
fn fetch_codex_limits(options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
    let scope: Option<&RefreshScope> = options.refresh_scope.as_ref().filter(|s| s.provider == "codex");
    let managed: Vec<ManagedAccount> = normalize_codex_managed_accounts(options.settings.get("codexManagedAccounts"))
        .into_iter()
        .filter(|a| a.enabled)
        .filter(|a| match scope {
            None => true,
            Some(s) => {
                if !s.source_detail.is_empty() && s.source_detail != "managed" {
                    return false;
                }
                let key = managed_account_key(a, &CodexAuthIdentity::default(), &a.email);
                if !s.account_key.is_empty() {
                    key == s.account_key
                } else if !s.account_email.is_empty() {
                    a.email == s.account_email
                } else if !s.account_label.is_empty() {
                    a.account_label == s.account_label
                } else {
                    false
                }
            }
        })
        .collect();
    let mut include_live = options.settings.get("includeLiveCodexAccount") != Some(&Value::Bool(false));
    if let Some(s) = scope {
        if !s.source_detail.is_empty() {
            include_live = include_live && s.source_detail != "managed";
        } else if !s.account_key.is_empty() {
            include_live = include_live && live_identity(&ctx.env).account_key == s.account_key;
        }
    }
    let live_in_scope = |live: &Value| match scope {
        None => true,
        Some(s) => normalize_limit_provider(live).is_some_and(|row| row_matches_scope(&row, s)),
    };
    if managed.is_empty() {
        if !include_live {
            return Ok(Vec::new());
        }
        let live = fetch_live_account(ctx, &[], app_server_allowed(options))?;
        return Ok(if live_in_scope(&live) { vec![live] } else { Vec::new() });
    }
    let identity_keys = |row: &Value| -> Vec<String> {
        let key = row.get("accountKey").map(value_text).unwrap_or_default();
        if !key.is_empty() {
            return vec![format!("key:{key}")];
        }
        let email = row.get("accountEmail").map(value_text).unwrap_or_default();
        if email.is_empty() { Vec::new() } else { vec![format!("email:{email}")] }
    };
    let mut seen: Vec<String> = Vec::new();
    let mut providers = Vec::new();
    if include_live {
        match fetch_live_account(ctx, &managed, app_server_allowed(options)) {
            Ok(live) if live_in_scope(&live) => {
                seen.extend(identity_keys(&live));
                providers.push(live);
            }
            Ok(_) => {}
            Err(error) if error.is_abort() => return Err(error),
            Err(_) => {}
        }
    }
    for account in &managed {
        ctx.cancel.check()?;
        let provider = fetch_managed_account(account, ctx, app_server_allowed(options));
        let keys = identity_keys(&provider);
        if keys.iter().any(|k| seen.contains(k)) {
            continue;
        }
        seen.extend(keys);
        providers.push(provider);
    }
    Ok(providers)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use tm_core::limits::LimitProvider;

    const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";
    const RESET_URL: &str = "https://chatgpt.com/backend-api/wham/rate-limit-reset-credits";

    fn normalized(row: &Value) -> LimitProvider {
        normalize_limit_provider(row).expect("row normalizes")
    }

    fn kinds(p: &LimitProvider) -> Vec<String> {
        p.windows.iter().map(|w| format!("{:?}", w.kind).to_lowercase()).collect()
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-codex-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn env_for(dir: &Path) -> Env {
        let mut env = Env::new();
        env.insert("HOME".into(), dir.display().to_string());
        env.insert("CODEX_HOME".into(), dir.display().to_string());
        // Never reach a Codex installed on the test machine.
        env.insert("TOKEN_MONITOR_CODEX_COMMAND".into(), dir.join("missing-codex").display().to_string());
        env
    }

    /// A scripted `codex app-server`: answers JSON-RPC lines from a shell
    /// script (no network, no real Codex).
    #[cfg(unix)]
    fn fake_app_server(dir: &Path, rate_limits: &[Value], account: &Value) -> Env {
        use std::os::unix::fs::PermissionsExt;
        let mut script = String::from("#!/bin/sh\nn=0\nwhile IFS= read -r line; do\n");
        script.push_str("  id=$(printf '%s' \"$line\" | sed -n 's/.*\"id\":\\([0-9]*\\).*/\\1/p')\n");
        script.push_str("  [ -z \"$id\" ] && continue\n  case \"$line\" in\n");
        script.push_str("    *initialize*) echo \"{\\\"id\\\":$id,\\\"result\\\":{}}\" ;;\n");
        let account = account.to_string().replace('"', "\\\"");
        script.push_str(&format!(
            "    *account/read*) echo \"{{\\\"id\\\":$id,\\\"result\\\":{{\\\"account\\\":{account}}}}}\" ;;\n"
        ));
        script.push_str("    *rateLimits/read*) n=$((n+1))\n      case $n in\n");
        for (i, body) in rate_limits.iter().enumerate() {
            let body = body.to_string().replace('"', "\\\"");
            script.push_str(&format!("        {}) echo \"{{\\\"id\\\":$id,\\\"result\\\":{body}}}\" ;;\n", i + 1));
        }
        script.push_str("      esac ;;\n  esac\ndone\n");
        let path = dir.join("codex");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut env = env_for(dir);
        env.insert("TOKEN_MONITOR_CODEX_COMMAND".into(), path.display().to_string());
        env.insert("PATH".into(), "/usr/bin:/bin".into());
        env
    }

    #[cfg(unix)]
    #[test]
    fn app_server_fallback_reads_quota_and_retries_an_empty_reading() {
        let dir = scratch("rpc");
        let empty = json!({ "rateLimits": { "primary": null, "secondary": null } });
        let full = json!({ "rateLimits": {
            "primary": { "usedPercent": 25, "windowDurationMins": 300, "resetsAt": 1893456000 },
            "secondary": { "usedPercent": 40, "windowDurationMins": 10080, "resetsAt": 1893800000 }
        }, "credits": { "hasCredits": true, "unlimited": false, "balance": "12.5" } });
        let account = json!({ "type": "chatgpt", "email": "rpc@example.com", "planType": "plus" });
        let env = fake_app_server(&dir, &[empty, full], &account);
        let ctx = ProbeContext::for_test(env, FixtureTransport::new());
        // Off by default: the app-server is never started.
        let err = CodexLimits::new().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!((err.status.as_str(), err.code.as_str()), ("notConfigured", "CODEX_RPC_DISABLED"));
        let mut options = ProbeOptions::default();
        options.settings.insert(ALLOW_APP_SERVER_SETTING.into(), json!(true));
        let rows = CodexLimits::new().fetch(&options, &ctx).unwrap();
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.status, p.source.as_str(), p.source_detail.as_str()), (LimitStatus::Ok, "rpc", "cli"));
        assert_eq!(p.account_email, "rpc@example.com");
        let used: Vec<Option<f64>> = p.windows.iter().map(|w| w.used_percent).collect();
        assert_eq!(&used[..2], &[Some(25.0), Some(40.0)]);
        assert!(p.windows.iter().any(|w| w.remaining == Some(12.5)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rpc_helpers() {
        assert_eq!(codex_command_source_detail("/Applications/ChatGPT.app/Contents/Resources/codex", "darwin"), "app");
        assert_eq!(codex_command_source_detail("/opt/homebrew/bin/codex", "darwin"), "cli");
        assert_eq!(codex_command_source_detail("C:\\Users\\a\\AppData\\Roaming\\npm\\codex.cmd", "win32"), "cli");
        assert_eq!(codex_command_source_detail("weird", "darwin"), "unknown");
        let (program, args) = codex_spawn_spec("C:\\npm dir\\codex.cmd", "win32");
        assert_eq!(program, "cmd.exe");
        assert_eq!(args[3], "\"C:\\npm dir\\codex.cmd\" -s read-only -a never app-server");
        let mut names = vec!["OpenAI.Codex_1.2.0_x".to_string(), "OpenAI.Codex_1.10.0_x".into(), "Other".into()];
        sort_codex_packages(&mut names);
        assert_eq!(names[0], "OpenAI.Codex_1.10.0_x");
        assert!(should_retry_empty_quota(&json!({ "account": { "email": "a@b.c" }, "rateLimits": {} })));
        assert!(!should_retry_empty_quota(&json!({ "account": { "planType": "usage_based" }, "rateLimits": {} })));
        assert!(!should_retry_empty_quota(&json!({ "rateLimits": {} })));
    }

    fn b64url(bytes: &[u8]) -> String {
        crate::providers::helpers::base64url_encode(bytes)
    }

    fn id_token(payload: &Value) -> String {
        format!("{}.{}.", b64url(br#"{"alg":"none"}"#), b64url(payload.to_string().as_bytes()))
    }

    fn wham_usage() -> Value {
        json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": { "used_percent": 12, "reset_at": 1_770_000_000, "limit_window_seconds": 18_000 },
                "secondary_window": { "used_percent": 34, "reset_at": 1_770_500_000, "limit_window_seconds": 604_800 }
            }
        })
    }

    #[test]
    fn plan_labels() {
        let l = |s: &str| codex_plan_label_from_parts(&[String::new(), s.to_string()]);
        assert_eq!(l("pro"), "Pro 200");
        assert_eq!(l("prolite"), "Pro 100");
        assert_eq!(l("ChatGPT_Pro_Max"), "Pro 500");
        assert_eq!(l("plus"), "Plus");
        assert_eq!(l("self_serve_business_usage_based"), "Business");
        assert_eq!(l("edu k12 tier four"), "Edu K12 Tier Four");
        assert_eq!(l("a@b.c"), "");
    }

    #[test]
    fn alternate_rate_limit_ids() {
        let p = normalized(&map_codex_rate_limits_to_provider(
            &json!({
                "account": { "email": "user@example.com", "planType": "plus" },
                "rateLimits": { "planType": "plus" },
                "rateLimitsByLimitId": { "gpt-5.4": {
                    "primary": { "usedPercent": 10, "resetsAt": "2026-06-01T05:00:00Z", "windowDurationMins": 300 },
                    "secondary": { "usedPercent": 25, "resetsAt": "2026-06-07T00:00:00Z", "windowDurationMins": 10080 }
                } }
            }),
            &CodexMeta { source: "rpc".into(), source_detail: "app".into(), ..Default::default() },
        ));
        assert_eq!(kinds(&p), ["session", "weekly"]);
        assert_eq!(p.windows[0].remaining_percent, Some(90.0));
        assert_eq!(p.windows[1].remaining_percent, Some(75.0));
        assert_eq!(p.account_label, "Plus");
        assert_eq!(p.account_email, "user@example.com");

        // Conflicting alternates are not guessed between.
        let conflict = normalized(&map_codex_rate_limits_to_provider(
            &json!({ "rateLimitsByLimitId": {
                "a": { "primary": { "usedPercent": 10, "windowDurationMins": 300 } },
                "b": { "primary": { "usedPercent": 20, "windowDurationMins": 300 } }
            } }),
            &CodexMeta::default(),
        ));
        assert!(conflict.windows.is_empty());
    }

    #[test]
    fn additional_windows_by_duration_and_monthly_billing() {
        let p = normalized(&map_codex_rate_limits_to_provider(
            &json!({
                "rateLimits": { "primary": { "usedPercent": 10, "windowDurationMins": 300 } },
                "rateLimitsByLimitId": { "some-quota": {
                    "limitName": "Some quota",
                    "primary": { "usedPercent": 20, "windowDurationMins": 60 },
                    "secondary": { "usedPercent": 30, "windowDurationMins": 1440 }
                } }
            }),
            &CodexMeta::default(),
        ));
        type Shape<'a> = (String, &'a str, Option<&'a str>, bool, Option<f64>);
        let shape: Vec<Shape> = p
            .windows
            .iter()
            .map(|w| {
                (
                    format!("{:?}", w.kind).to_lowercase(),
                    w.label.as_str(),
                    w.limit_id.as_deref(),
                    w.additional,
                    w.window_minutes,
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                ("session".to_string(), "", Some("codex"), false, Some(300.0)),
                ("session".to_string(), "Some quota", Some("some-quota"), true, Some(60.0)),
                ("daily".to_string(), "Some quota", Some("some-quota"), true, Some(1440.0)),
            ]
        );
        let monthly = normalized(&map_codex_rate_limits_to_provider(
            &json!({ "rateLimits": { "planType": "free", "primary": { "usedPercent": 0, "resetsAt": "2026-07-01T00:00:00Z", "windowDurationMins": 43200 } } }),
            &CodexMeta::default(),
        ));
        assert_eq!(monthly.account_label, "Free");
        assert_eq!(kinds(&monthly), ["billing"]);
        assert_eq!(monthly.windows[0].label, "Monthly");
        let long = normalized(&map_codex_rate_limits_to_provider(
            &json!({ "rateLimits": { "primary": { "usedPercent": 25, "windowDurationMins": 20160 } } }),
            &CodexMeta::default(),
        ));
        assert_eq!(kinds(&long), ["weekly"]);
    }

    #[test]
    fn oauth_usage_payload_normalization() {
        let payload = normalize_codex_usage_payload(&json!({
            "plan_type": "plus",
            "rate_limit": {
                "primary_window": { "used_percent": 12, "reset_at": 1_770_000_000, "limit_window_seconds": 18_000 },
                "secondary_window": { "used_percent": 34, "reset_at": 1_770_500_000, "limit_window_seconds": 604_800 }
            },
            "additional_rate_limits": [
                { "limit_name": "gpt-reserve", "metered_feature": "base_model_inference",
                  "rate_limit": { "primary_window": { "used_percent": 70, "reset_at": 1_770_500_000, "limit_window_seconds": 604_800 } } },
                { "limit_name": "", "metered_feature": "codex_other",
                  "rate_limit": { "primary_window": { "used_percent": 5, "limit_window_seconds": 604_800 } } }
            ],
            "credits": { "has_credits": true, "unlimited": false, "balance": "12.5" }
        }));
        let p = normalized(&map_codex_rate_limits_to_provider(
            &payload,
            &CodexMeta { source: "oauth".into(), ..Default::default() },
        ));
        assert_eq!(p.account_label, "Plus");
        // The raw row keeps upstream's order; normalization sorts by kind.
        let raw = map_codex_rate_limits_to_provider(&payload, &CodexMeta::default());
        let raw_labels: Vec<&str> =
            raw["windows"].as_array().unwrap().iter().map(|w| w["label"].as_str().unwrap_or("")).collect();
        assert_eq!(raw_labels, ["", "", "gpt-reserve", "codex_other", "Credits"]);
        assert_eq!(kinds(&p), ["session", "weekly", "billing", "weekly", "weekly"]);
        let labels: Vec<&str> = p.windows.iter().map(|w| w.label.as_str()).collect();
        assert_eq!(labels, ["", "", "Credits", "gpt-reserve", "codex_other"]);
        let used: Vec<Option<f64>> = [0, 1, 3, 4].iter().map(|i| p.windows[*i].used_percent).collect();
        assert_eq!(used, [Some(12.0), Some(34.0), Some(70.0), Some(5.0)]);
        assert_eq!(p.windows[2].remaining, Some(12.5));
        assert_eq!(p.windows[0].window_minutes, Some(300.0));
        assert!(p.windows[0].resets_at.is_some());

        // A named bucket only, with a null main rate limit: never promoted.
        let only_named = normalize_codex_usage_payload(&json!({
            "plan_type": "pro", "rate_limit": null,
            "additional_rate_limits": [{ "limit_name": "Codex Other", "metered_feature": "codex_other",
                "rate_limit": { "primary_window": { "used_percent": 70, "limit_window_seconds": 604_800 } } }]
        }));
        let p = normalized(&map_codex_rate_limits_to_provider(&only_named, &CodexMeta::default()));
        assert_eq!(p.account_label, "Pro 200");
        assert_eq!(p.windows.len(), 1);
        assert_eq!(p.windows[0].label, "Codex Other");
        assert!(p.windows[0].additional);
    }

    #[test]
    fn reset_credits_payload() {
        let now = parse_iso_ms("2026-06-01T00:00:00Z").unwrap();
        let parsed = parse_reset_credits_payload(
            &json!({ "available_count": 2, "credits": [
                { "status": "available", "expires_at": "2026-07-01T00:00:00Z" },
                { "status": "AVAILABLE", "expires_at": "2026-06-15T00:00:00Z" },
                { "status": "used", "expires_at": "2026-06-10T00:00:00Z" },
                { "status": "available", "expires_at": "2026-05-01T00:00:00Z" }
            ] }),
            now,
        )
        .unwrap();
        assert_eq!(parsed["availableCount"], 2.0);
        assert_eq!(parsed["nextExpiresAt"], "2026-06-15T00:00:00.000Z");
        assert_eq!(parsed["expirations"].as_array().unwrap().len(), 2);
        assert!(parse_reset_credits_payload(&json!({}), now).is_err());
    }

    #[test]
    fn jwt_identity_and_keys() {
        let auth = json!({ "tokens": {
            "access_token": "access-token",
            "account_id": "Workspace-A",
            "id_token": id_token(&json!({ "email": "Owner@Example.com",
                "https://api.openai.com/auth": { "chatgpt_plan_type": "plus", "chatgpt_account_id": "workspace-a" } }))
        } });
        let id = codex_auth_identity(&auth);
        assert_eq!(
            (id.email.as_str(), id.account_label.as_str(), id.provider_account_id.as_str()),
            ("owner@example.com", "plus", "workspace-a")
        );
        assert_eq!(id.account_key, codex_account_key("owner@example.com", "workspace-a"));
        assert_eq!(codex_account_key("a@b.c", "w"), hash_key(&["codex", "a@b.c\0w"]));
        assert_eq!(hash_account_key("sha256:x"), "sha256:x");
    }

    #[test]
    fn parses_chatgpt_base_url() {
        assert_eq!(
            parse_chatgpt_base_url("# c\nmodel = 'x'\nchatgpt_base_url = \"https://chatgpt.com/\" # note\n"),
            "https://chatgpt.com/"
        );
        assert_eq!(normalize_chatgpt_base_url("https://chatgpt.com/"), "https://chatgpt.com/backend-api");
        assert_eq!(normalize_chatgpt_base_url("https://proxy.example/api"), "https://proxy.example/api");
        assert_eq!(backend_paths("https://proxy.example/api").0, "/api/codex/usage");
    }

    #[test]
    fn fetch_live_oauth_account_with_fedramp_routing() {
        let dir = scratch("live");
        std::fs::write(
            dir.join("auth.json"),
            json!({ "tokens": {
                "access_token": "access-token",
                "id_token": id_token(&json!({ "email": "me@example.com", "https://api.openai.com/auth": {
                    "chatgpt_account_id": "workspace-gov", "chatgpt_account_is_fedramp": true } }))
            } })
            .to_string(),
        )
        .unwrap();
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(USAGE_URL, 200, &wham_usage());
        fixtures.respond_json(RESET_URL, 200, &json!({ "available_count": 1, "credits": [] }));
        let ctx = ProbeContext::for_test(env_for(&dir), fixtures.clone());
        let rows = CodexLimits::new().fetch(&ProbeOptions::default(), &ctx).unwrap();
        assert_eq!(rows.len(), 1);
        let p = normalized(&rows[0]);
        assert_eq!(p.source, "oauth");
        assert_eq!(p.account_email, "me@example.com");
        assert_eq!(p.account_key, codex_account_key("me@example.com", "workspace-gov"));
        assert_eq!(kinds(&p), ["session", "weekly"]);
        let remaining: Vec<Option<f64>> = p.windows.iter().map(|w| w.remaining_percent).collect();
        assert_eq!(remaining, [Some(88.0), Some(66.0)]);
        assert_eq!(p.reset_credits.and_then(|r| r.available_count), Some(1));
        let requests = fixtures.requests.lock().unwrap();
        let header = |n: &str| requests[0].headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        assert_eq!(header("authorization").as_deref(), Some("Bearer access-token"));
        assert_eq!(header("chatgpt-account-id").as_deref(), Some("workspace-gov"));
        assert_eq!(header("x-openai-fedramp").as_deref(), Some("true"));
        drop(requests);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn managed_account_uses_workspace_header_and_composite_key() {
        let dir = scratch("managed");
        let home = dir.join("team");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(
            home.join("auth.json"),
            json!({ "tokens": { "access_token": "access-token", "account_id": "workspace-personal",
                "id_token": id_token(&json!({ "https://api.openai.com/auth": {
                    "chatgpt_account_id": "workspace-personal", "chatgpt_account_is_fedramp": true } })) } })
            .to_string(),
        )
        .unwrap();
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(USAGE_URL, 200, &wham_usage());
        let ctx = ProbeContext::for_test(env_for(&dir), fixtures.clone());
        let mut settings = Map::new();
        settings.insert("includeLiveCodexAccount".into(), json!(false));
        settings.insert(
            "codexManagedAccounts".into(),
            json!([{ "id": "team", "email": "member@example.com", "workspaceAccountId": "workspace-team", "homePath": home.display().to_string() }]),
        );
        let rows = CodexLimits::new().fetch(&ProbeOptions { settings, ..Default::default() }, &ctx).unwrap();
        let p = normalized(&rows[0]);
        assert_eq!((p.source.as_str(), p.source_detail.as_str()), ("oauth", "managed"));
        assert_eq!(p.account_key, codex_account_key("member@example.com", "workspace-team"));
        let requests = fixtures.requests.lock().unwrap();
        let usage = requests.iter().find(|r| r.url == USAGE_URL).unwrap();
        let header = |n: &str| usage.headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone());
        assert_eq!(header("chatgpt-account-id").as_deref(), Some("workspace-team"));
        assert_eq!(header("x-openai-fedramp"), None);
        drop(requests);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn api_key_only_auth_is_not_configured() {
        let dir = scratch("apikey");
        std::fs::write(dir.join("auth.json"), r#"{"OPENAI_API_KEY":"sk-test-not-real","tokens":null}"#).unwrap();
        let fixtures = FixtureTransport::new();
        let ctx = ProbeContext::for_test(env_for(&dir), fixtures.clone());
        let err = CodexLimits::new().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!(err.provider_status(), LimitStatus::NotConfigured);
        assert_eq!(err.source, "rpc");
        assert!(fixtures.requests.lock().unwrap().is_empty(), "an API key is never sent anywhere");
        // No auth.json at all.
        let empty = scratch("none");
        let ctx = ProbeContext::for_test(env_for(&empty), FixtureTransport::new());
        assert_eq!(
            CodexLimits::new().fetch(&ProbeOptions::default(), &ctx).unwrap_err().provider_status(),
            LimitStatus::NotConfigured
        );
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&empty);
    }

    #[test]
    fn oauth_rate_limited_does_not_fall_back() {
        let dir = scratch("429");
        std::fs::write(dir.join("auth.json"), r#"{"tokens":{"access_token":"t"}}"#).unwrap();
        let fixtures = FixtureTransport::new();
        fixtures.respond(USAGE_URL, Ok(crate::http::Response::new(429, Vec::new(), Vec::new())));
        let ctx = ProbeContext::for_test(env_for(&dir), fixtures);
        let err = CodexLimits::new().fetch(&ProbeOptions::default(), &ctx).unwrap_err();
        assert_eq!((err.status.as_str(), err.source.as_str()), ("sourceRateLimited", "oauth"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn declaration_is_valid() {
        assert!(declaration().validate().is_ok());
    }
}
