//! The limits wire model and its normalizers (`limits/core.js`).
//!
//! Everything a provider reports funnels through [`normalize_limit_provider`]
//! (from loosely-shaped JSON, accepting the same aliases upstream accepts)
//! into the typed [`LimitProvider`]. The typed structs serialize back to the
//! upstream camelCase JSON shape, so snapshots, the history store and (later)
//! Hub sync read and write exactly what the Electron app does.

use std::collections::BTreeMap;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use unicode_normalization::UnicodeNormalization;

use super::catalog;
use super::free_models::{FreeModel, normalize_free_models};
use super::policy;
use super::util::{as_number, clamp, normalize_iso, round_to, text, timestamp_ms};

/// `DEFAULT_LIMITS_REFRESH_MS`: five minutes.
pub const DEFAULT_LIMITS_REFRESH_MS: u64 = 5 * 60 * 1000;
const MAX_ACCOUNT_LABEL_INPUT_LENGTH: usize = 256;
const MAX_ACCOUNT_NAME_INPUT_LENGTH: usize = 512;
/// A provider can name one account by several keys (its stable key plus the
/// credential-derived keys it reported before).
pub const MAX_ACCOUNT_KEY_ALIASES: usize = 8;

// ---------------------------------------------------------------------------
// Enums
// ---------------------------------------------------------------------------

/// `VALID_STATUSES`. Unknown statuses normalize to `Error`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum LimitStatus {
    Ok,
    Disabled,
    NotConfigured,
    Unauthorized,
    RateLimited,
    SourceRateLimited,
    Unavailable,
    #[default]
    Error,
}

impl LimitStatus {
    pub const ALL: [LimitStatus; 8] = [
        LimitStatus::Ok,
        LimitStatus::Disabled,
        LimitStatus::NotConfigured,
        LimitStatus::Unauthorized,
        LimitStatus::RateLimited,
        LimitStatus::SourceRateLimited,
        LimitStatus::Unavailable,
        LimitStatus::Error,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            LimitStatus::Ok => "ok",
            LimitStatus::Disabled => "disabled",
            LimitStatus::NotConfigured => "notConfigured",
            LimitStatus::Unauthorized => "unauthorized",
            LimitStatus::RateLimited => "rateLimited",
            LimitStatus::SourceRateLimited => "sourceRateLimited",
            LimitStatus::Unavailable => "unavailable",
            LimitStatus::Error => "error",
        }
    }

    /// Exact match only (`VALID_STATUSES.has`).
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.as_str() == value.trim())
    }

    /// `normalizeStatus`: unknown → `error`.
    pub fn normalize(value: &str) -> Self {
        Self::parse(value).unwrap_or(LimitStatus::Error)
    }

    /// `TRANSIENT_STATUSES` (minus the runtime-only `timeout`): failures
    /// that retain the last good reading.
    pub fn is_transient(self) -> bool {
        matches!(
            self,
            LimitStatus::RateLimited | LimitStatus::SourceRateLimited | LimitStatus::Unavailable | LimitStatus::Error
        )
    }

    /// `statusRank`: which observation of one account wins.
    pub fn rank(self) -> u8 {
        match self {
            LimitStatus::Ok => 3,
            LimitStatus::RateLimited => 2,
            LimitStatus::SourceRateLimited
            | LimitStatus::Unauthorized
            | LimitStatus::Unavailable
            | LimitStatus::Error => 1,
            LimitStatus::Disabled | LimitStatus::NotConfigured => 0,
        }
    }
}

/// `normalizeWindowKind`; also the display order (`WINDOW_ORDER`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowKind {
    Session,
    Daily,
    Weekly,
    Billing,
}

impl WindowKind {
    pub const ORDER: [WindowKind; 4] =
        [WindowKind::Session, WindowKind::Daily, WindowKind::Weekly, WindowKind::Billing];

    pub fn as_str(self) -> &'static str {
        match self {
            WindowKind::Session => "session",
            WindowKind::Daily => "daily",
            WindowKind::Weekly => "weekly",
            WindowKind::Billing => "billing",
        }
    }

    /// `WINDOW_ORDER.indexOf(kind)`.
    pub fn order(self) -> usize {
        self as usize
    }

    /// `normalizeWindowKind`: case/separator-insensitive, `monthly` and
    /// `billing cycle` are billing.
    pub fn normalize(value: &str) -> Option<Self> {
        let raw: String =
            value.trim().to_lowercase().chars().filter(|c| !matches!(c, '_' | '-') && !c.is_whitespace()).collect();
        match raw.as_str() {
            "session" => Some(WindowKind::Session),
            "daily" => Some(WindowKind::Daily),
            "weekly" => Some(WindowKind::Weekly),
            "billing" | "billingcycle" | "monthly" => Some(WindowKind::Billing),
            _ => None,
        }
    }
}

/// `LIMIT_WINDOW_METRICS`: a window whose headline is money (`credits`,
/// a remaining balance) or money consumed (`spend`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum WindowMetric {
    Credits,
    Spend,
}

impl WindowMetric {
    pub fn as_str(self) -> &'static str {
        match self {
            WindowMetric::Credits => "credits",
            WindowMetric::Spend => "spend",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "credits" => Some(WindowMetric::Credits),
            "spend" => Some(WindowMetric::Spend),
            _ => None,
        }
    }
}

const VALID_SOURCES: [&str; 6] = ["oauth", "cli", "web", "rpc", "local", "api"];
const VALID_WINDOW_SOURCES: [&str; 2] = ["web", "local"];
const VALID_BOUNDARY_KINDS: [&str; 3] = ["reset", "expiry", "mixed"];
const VALID_SOURCE_DETAILS: [&str; 5] = ["app", "cli", "ide", "managed", "unknown"];
/// `keychainAccess` is this app's own: macOS has not let it read the Copilot
/// CLI's login (a deliberate difference, `providers/copilot/cli_login.rs`).
const VALID_ACTION_REQUIREMENTS: [&str; 3] = ["accountVerification", "appSessionEncrypted", "keychainAccess"];

fn is_false(v: &bool) -> bool {
    !*v
}
fn default_true() -> bool {
    true
}

// ---------------------------------------------------------------------------
// Typed model
// ---------------------------------------------------------------------------

/// One quota window (`normalizeLimitWindow`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitWindow {
    pub kind: WindowKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metric: Option<WindowMetric>,
    /// `web` or `local` (where a provider read this one window).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Stable backend id; survives display-name changes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub product_id: Option<String>,
    /// `reset`, `expiry` or `mixed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boundary_kind: Option<String>,
    /// An extra named pool beside the provider's canonical windows.
    #[serde(default, skip_serializing_if = "is_false")]
    pub additional: bool,
    /// Explicit label, or `""` (the display layer names it by kind).
    #[serde(default)]
    pub label: String,
    pub used: Option<f64>,
    pub limit: Option<f64>,
    pub remaining: Option<f64>,
    pub used_percent: Option<f64>,
    pub remaining_percent: Option<f64>,
    /// ISO timestamp.
    pub resets_at: Option<String>,
    pub window_minutes: Option<f64>,
    #[serde(default)]
    pub reset_description: String,
    #[serde(default)]
    pub detail: String,
    pub currency: Option<String>,
    #[serde(default = "default_true")]
    pub show_meter: bool,
}

impl LimitWindow {
    /// A bare window of `kind` (everything else absent).
    pub fn new(kind: WindowKind) -> Self {
        LimitWindow {
            kind,
            metric: None,
            source: None,
            limit_id: None,
            product_id: None,
            boundary_kind: None,
            additional: false,
            label: String::new(),
            used: None,
            limit: None,
            remaining: None,
            used_percent: None,
            remaining_percent: None,
            resets_at: None,
            window_minutes: None,
            reset_description: String::new(),
            detail: String::new(),
            currency: None,
            show_meter: true,
        }
    }

    /// `Date.parse(resetsAt)`.
    pub fn resets_at_ms(&self) -> Option<i64> {
        timestamp_ms(self.resets_at.as_deref())
    }

    pub fn is_credits(&self) -> bool {
        self.metric == Some(WindowMetric::Credits)
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }
}

/// One prepaid grant (`normalizeBalanceTranches`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BalanceTranche {
    pub amount: f64,
    pub currency: Option<String>,
    pub expires_at: Option<String>,
}

/// A provider-level balance (`normalizeProviderBalance`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBalance {
    pub amount: Option<f64>,
    pub currency: Option<String>,
    pub today_spend: Option<f64>,
    pub week_spend: Option<f64>,
    pub month_spend: Option<f64>,
    pub all_time_spend: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_spend: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetch_spend: Option<f64>,
    pub request_count: Option<f64>,
    #[serde(default)]
    pub quota_group: String,
    pub expires_at: Option<String>,
    pub tracking_since: Option<String>,
    #[serde(default)]
    pub month_since_tracking: bool,
    pub gift_balance: Option<f64>,
    pub cash_balance: Option<f64>,
    pub plan_used: Option<f64>,
    pub plan_limit: Option<f64>,
    pub plan_percent: Option<f64>,
    pub plan_status: Option<String>,
    pub today_token_total: Option<f64>,
    #[serde(default)]
    pub today_usage_date: String,
    #[serde(default)]
    pub latest_model_usage_date: String,
    #[serde(default)]
    pub today_usage_basis: String,
    #[serde(default)]
    pub snapshot_date: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tranches: Vec<BalanceTranche>,
}

/// A labelled reset grant (Claude's reset coupons).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetGrant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_left: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_total: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starts_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ends_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clears: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usable_now: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_requires_limit: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
}

/// Rate-limit reset credits (`normalizeProviderResetCredits`).
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetCredits {
    pub available_count: Option<u64>,
    pub next_expires_at: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expirations: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<ResetGrant>,
}

/// `normalizeProviderUsageSummary`.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderUsageSummary {
    #[serde(default)]
    pub period: String,
    pub requests: Option<u64>,
    pub today_tokens: Option<u64>,
    pub week_tokens: Option<u64>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub cache_read_tokens: Option<u64>,
    pub cache_creation_tokens: Option<u64>,
    pub total_tokens: Option<u64>,
    pub standard_cost: Option<f64>,
    pub actual_cost: Option<f64>,
    pub average_duration_ms: Option<f64>,
}

/// One provider account row (`normalizeLimitProvider`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitProvider {
    pub provider: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub adapter_id: String,
    #[serde(default)]
    pub account_key: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub account_key_portable: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub related_account_key: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub web_account_key: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub account_key_aliases: Vec<String>,
    #[serde(default)]
    pub account_label: String,
    #[serde(default)]
    pub plan_label: String,
    #[serde(default)]
    pub account_name: String,
    #[serde(default)]
    pub account_email: String,
    #[serde(default)]
    pub workspace_kind: String,
    pub status: LimitStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub action_required: String,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub source_detail: String,
    pub updated_at: Option<String>,
    #[serde(default)]
    pub windows: Vec<LimitWindow>,
    pub balance_usd: Option<f64>,
    pub balance: Option<ProviderBalance>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_summary: Option<ProviderUsageSummary>,
    pub reset_credits: Option<ResetCredits>,
    /// The free models of a model-list provider (this app's own field).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_models: Option<Vec<FreeModel>>,
    #[serde(default)]
    pub region: String,
    /// Aggregation-only: which device reported this row.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source_device_id: String,
    /// Aggregation-only: whether the reporting device is stale.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stale: bool,
}

impl LimitProvider {
    /// A status-only row (`statusProvider`).
    pub fn status_row(provider: &str, status: LimitStatus, updated_at: Option<String>) -> Self {
        normalize_limit_provider(&json!({ "provider": provider, "status": status.as_str(), "updatedAt": updated_at }))
            .unwrap_or_else(|| LimitProvider { provider: provider.to_string(), ..LimitProvider::empty() })
    }

    fn empty() -> Self {
        LimitProvider {
            provider: String::new(),
            adapter_id: String::new(),
            account_key: String::new(),
            account_key_portable: false,
            related_account_key: String::new(),
            web_account_key: String::new(),
            account_key_aliases: Vec::new(),
            account_label: String::new(),
            plan_label: String::new(),
            account_name: String::new(),
            account_email: String::new(),
            workspace_kind: String::new(),
            status: LimitStatus::Error,
            action_required: String::new(),
            source: String::new(),
            source_detail: String::new(),
            updated_at: None,
            windows: Vec::new(),
            balance_usd: None,
            balance: None,
            usage_summary: None,
            reset_credits: None,
            free_models: None,
            region: String::new(),
            source_device_id: String::new(),
            stale: false,
        }
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Re-normalize after a field edit (keeps invariants such as window order).
    pub fn renormalized(&self) -> Self {
        normalize_limit_provider(&self.to_value()).unwrap_or_else(|| self.clone())
    }

    pub fn updated_at_ms(&self) -> Option<i64> {
        timestamp_ms(self.updated_at.as_deref())
    }

    /// Windows of one kind, in wire order.
    pub fn windows_of(&self, kind: WindowKind) -> impl Iterator<Item = &LimitWindow> {
        self.windows.iter().filter(move |w| w.kind == kind)
    }

    /// `hasQuotaReading`.
    pub fn has_quota_reading(&self) -> bool {
        !self.windows.is_empty() || self.balance_usd.is_some()
    }

    /// `isConfiguredProvider`.
    pub fn is_configured(&self) -> bool {
        !self.account_key.is_empty()
            && !matches!(self.status, LimitStatus::NotConfigured | LimitStatus::Disabled)
            && !policy::is_placeholder(self)
    }
}

/// A limits snapshot (`normalizeLimitsSummary`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LimitsSummary {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub multi_account_providers: Vec<String>,
    pub updated_at: Option<String>,
    pub refresh_ms: u64,
    #[serde(default)]
    pub providers: Vec<LimitProvider>,
}

impl Default for LimitsSummary {
    fn default() -> Self {
        LimitsSummary {
            multi_account_providers: Vec::new(),
            updated_at: None,
            refresh_ms: DEFAULT_LIMITS_REFRESH_MS,
            providers: Vec::new(),
        }
    }
}

impl LimitsSummary {
    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    /// Parse and normalize a stored/received snapshot.
    pub fn from_value(value: &Value) -> Self {
        normalize_limits_summary(value)
    }
}

// ---------------------------------------------------------------------------
// Field normalizers
// ---------------------------------------------------------------------------

fn get<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    // `a ?? b ?? c`: the first key present and not null.
    keys.iter().filter_map(|k| input.get(*k)).find(|v| !v.is_null())
}

fn get_truthy<'a>(input: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    // `a || b || c`: the first truthy value.
    keys.iter().filter_map(|k| input.get(*k)).find(|v| truthy(v))
}

/// JS truthiness of a JSON value.
pub fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

fn in_set(value: &str, set: &[&str]) -> bool {
    set.contains(&value)
}

/// `normalizeProviderId`: a known catalog id, lowercase.
pub fn normalize_provider_id(value: &str) -> Option<String> {
    let raw = value.trim().to_lowercase();
    catalog::is_provider_id(&raw).then_some(raw)
}

fn normalize_source(value: &str) -> String {
    let raw = value.trim().to_lowercase();
    if in_set(&raw, &VALID_SOURCES) { raw } else { String::new() }
}

fn normalize_source_detail(value: &str) -> String {
    let raw = value.trim().to_lowercase();
    if in_set(&raw, &VALID_SOURCE_DETAILS) { raw } else { String::new() }
}

fn contains_sensitive_account_text(value: &str) -> bool {
    let normalized: String = value.nfkc().collect();
    normalized.contains('@')
        || normalized.to_lowercase().contains("http://")
        || normalized.to_lowercase().contains("https://")
}

fn label_regex(allow_plus: bool) -> &'static Regex {
    use std::sync::LazyLock;
    static WITH_PLUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{M}\p{N} +._-]").unwrap());
    static NO_PLUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{M}\p{N} ._-]").unwrap());
    if allow_plus { &WITH_PLUS } else { &NO_PLUS }
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `normalizeAccountLabel`: a short plan-like label; anything that looks
/// like an email or URL is dropped (never displayed as a label).
pub fn normalize_account_label(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty()
        || raw.encode_utf16().count() > MAX_ACCOUNT_LABEL_INPUT_LENGTH
        || contains_sensitive_account_text(raw)
    {
        return String::new();
    }
    let nfc: String = raw.nfc().collect();
    let clean = collapse_whitespace(&label_regex(true).replace_all(&nfc, ""));
    if !clean.is_empty() && clean.chars().count() <= 32 { clean } else { String::new() }
}

/// `normalizeAccountName`.
pub fn normalize_account_name(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty()
        || raw.encode_utf16().count() > MAX_ACCOUNT_NAME_INPUT_LENGTH
        || contains_sensitive_account_text(raw)
    {
        return String::new();
    }
    let nfc: String = raw.nfc().collect();
    let clean = collapse_whitespace(&label_regex(false).replace_all(&nfc, ""));
    if !clean.is_empty() && clean.chars().count() <= 64 { clean } else { String::new() }
}

/// `normalizeAccountEmail`.
pub fn normalize_account_email(value: &str) -> String {
    let raw = value.trim().to_lowercase();
    if raw.is_empty() || raw.len() > 254 || !raw.contains('@') {
        return String::new();
    }
    let ok = {
        let mut parts = raw.splitn(2, '@');
        let local = parts.next().unwrap_or("");
        let domain = parts.next().unwrap_or("");
        let no_ws = |s: &str| !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c == '@');
        // /^[^\s@]+@[^\s@]+\.[^\s@]+$/: some dot with text on both sides.
        no_ws(local) && no_ws(domain) && domain.char_indices().any(|(i, c)| c == '.' && i > 0 && i + 1 < domain.len())
    };
    if ok { raw } else { String::new() }
}

/// `normalizeWindowLabel`: up to 32 ASCII-ish characters.
fn normalize_window_label(value: &str) -> String {
    let raw = value.trim();
    if raw.is_empty() || raw.encode_utf16().count() > 32 {
        return String::new();
    }
    let kept: String =
        raw.chars().filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '+' | '.' | '_' | '/' | '-')).collect();
    let clean = collapse_whitespace(&kept);
    if clean.len() <= 32 { clean } else { String::new() }
}

fn strip_controls(value: &str, replacement: Option<char>) -> String {
    value.chars().filter_map(|c| if (c as u32) < 0x20 || c as u32 == 0x7f { replacement } else { Some(c) }).collect()
}

fn normalize_window_limit_id(value: &str) -> String {
    let raw = strip_controls(value, None).trim().to_string();
    if !raw.is_empty() && raw.encode_utf16().count() <= 128 { raw } else { String::new() }
}

fn normalize_window_detail(value: &str) -> String {
    let raw = collapse_whitespace(&strip_controls(value, Some(' ')));
    raw.chars().take(96).collect()
}

fn normalize_currency(value: Option<&Value>) -> Option<String> {
    let raw = text(value).to_uppercase();
    let cut: String = raw.chars().take(8).collect();
    (!cut.is_empty()).then_some(cut)
}

fn normalize_date_text(value: Option<&Value>) -> String {
    let raw = text(value);
    if raw.is_empty() {
        return String::new();
    }
    let bytes = raw.as_bytes();
    if raw.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && raw.chars().filter(|c| c.is_ascii_digit()).count() == 8
    {
        return raw;
    }
    if let Some(iso) = normalize_iso(Some(&Value::String(raw.clone()))) {
        return iso[..10].to_string();
    }
    if raw.encode_utf16().count() <= 32 { raw } else { String::new() }
}

fn percent_from_window(input: &Value, used: Option<f64>, limit: Option<f64>) -> Option<f64> {
    let explicit = as_number(get(input, &["usedPercent", "used_percent", "utilization", "percent"]));
    if let Some(e) = explicit {
        return Some(clamp(e, 0.0, 100.0));
    }
    match (used, limit) {
        (Some(u), Some(l)) if l > 0.0 => Some(clamp(u / l * 100.0, 0.0, 100.0)),
        _ => None,
    }
}

/// `normalizeLimitWindow`.
pub fn normalize_limit_window(input: &Value) -> Option<LimitWindow> {
    if !input.is_object() {
        return None;
    }
    let kind_text = text(get_truthy(input, &["kind", "type", "name", "window", "windowKind"]));
    let kind = WindowKind::normalize(&kind_text)?;
    let metric = WindowMetric::parse(&text(input.get("metric")));
    let source = {
        let s = text(input.get("source")).to_lowercase();
        in_set(&s, &VALID_WINDOW_SOURCES).then_some(s)
    };
    let used = as_number(input.get("used"));
    let limit = as_number(input.get("limit"));
    let remaining = as_number(input.get("remaining"));
    let used_percent = percent_from_window(input, used, limit);
    let limit_id = normalize_window_limit_id(&text(get(input, &["limitId", "limit_id"])));
    let boundary = text(get(input, &["boundaryKind", "boundary_kind"])).to_lowercase();
    let product_id = match input.get("productId") {
        Some(Value::String(s)) => catalog::normalize_product_id(s),
        _ => String::new(),
    };
    Some(LimitWindow {
        kind,
        metric,
        source,
        limit_id: (!limit_id.is_empty()).then_some(limit_id),
        product_id: (!product_id.is_empty()).then_some(product_id),
        boundary_kind: in_set(&boundary, &VALID_BOUNDARY_KINDS).then_some(boundary),
        additional: input.get("additional") == Some(&Value::Bool(true)),
        label: normalize_window_label(&text(get_truthy(input, &["label", "displayLabel", "title"]))),
        used,
        limit,
        remaining,
        used_percent,
        remaining_percent: used_percent.map(|p| round_to(100.0 - p, 3)),
        resets_at: normalize_iso(get(input, &["resetsAt", "resets_at", "resetAt", "reset_at"])),
        window_minutes: as_number(get(input, &["windowMinutes", "window_minutes", "windowDurationMins"])),
        reset_description: match input.get("resetDescription") {
            Some(v) if truthy(v) => match v {
                Value::String(s) => s.clone(),
                other => text(Some(other)),
            },
            _ => String::new(),
        },
        detail: normalize_window_detail(&text(get(input, &["detail", "detailText", "detail_text"]))),
        currency: normalize_currency(input.get("currency")),
        show_meter: input.get("showMeter") != Some(&Value::Bool(false))
            && input.get("meter") != Some(&Value::Bool(false)),
    })
}

fn normalize_balance_tranches(input: &Value) -> Vec<BalanceTranche> {
    let Some(Value::Array(raw)) = input.get("tranches") else { return Vec::new() };
    let mut tranches: Vec<BalanceTranche> = raw
        .iter()
        .filter(|e| e.is_object())
        .filter_map(|e| {
            Some(BalanceTranche {
                amount: as_number(e.get("amount"))?,
                currency: normalize_currency(e.get("currency")),
                expires_at: normalize_iso(get(e, &["expiresAt", "expires_at"])),
            })
        })
        .collect();
    tranches.sort_by(|a, b| match (&a.expires_at, &b.expires_at) {
        (None, None) => std::cmp::Ordering::Equal,
        (None, _) => std::cmp::Ordering::Greater,
        (_, None) => std::cmp::Ordering::Less,
        (Some(x), Some(y)) => timestamp_ms(Some(x)).cmp(&timestamp_ms(Some(y))),
    });
    tranches
}

/// `normalizeProviderBalance`.
pub fn normalize_provider_balance(input: &Value) -> Option<ProviderBalance> {
    if !input.is_object() {
        return None;
    }
    let n = |keys: &[&str]| as_number(get(input, keys));
    let currency = normalize_currency(get_truthy(
        input,
        &["currency", "balanceCurrency", "balance_currency", "accountCurrency", "account_currency"],
    ));
    let plan_status_raw = text(get(input, &["planStatus", "plan_status"])).to_lowercase();
    let month_since_tracking = get(input, &["monthSinceTracking", "month_since_tracking"]);
    let balance = ProviderBalance {
        amount: n(&["amount", "balance", "accountBalance", "account_balance"]),
        currency,
        today_spend: n(&["todaySpend", "today_spend"]),
        week_spend: n(&["weekSpend", "week_spend"]),
        month_spend: n(&["monthSpend", "month_spend"]),
        all_time_spend: n(&["allTimeSpend", "all_time_spend"]),
        search_spend: n(&["searchSpend", "search_spend"]),
        fetch_spend: n(&["fetchSpend", "fetch_spend"]),
        request_count: n(&["requestCount", "request_count"]).map(|v| v.trunc().max(0.0)),
        quota_group: text(get(input, &["quotaGroup", "quota_group"])).chars().take(64).collect(),
        expires_at: normalize_iso(get(input, &["expiresAt", "expires_at"])),
        tracking_since: normalize_iso(get(input, &["trackingSince", "tracking_since"])),
        month_since_tracking: month_since_tracking.is_some_and(truthy),
        gift_balance: n(&["giftBalance", "gift_balance"]),
        cash_balance: n(&["cashBalance", "cash_balance"]),
        plan_used: n(&["planUsed", "plan_used"]),
        plan_limit: n(&["planLimit", "plan_limit"]),
        plan_percent: n(&["planPercent", "plan_percent"]),
        plan_status: matches!(plan_status_raw.as_str(), "active" | "expired").then_some(plan_status_raw),
        today_token_total: n(&["todayTokenTotal", "today_token_total"]),
        today_usage_date: normalize_date_text(get(input, &["todayUsageDate", "today_usage_date"])),
        latest_model_usage_date: normalize_date_text(get(input, &["latestModelUsageDate", "latest_model_usage_date"])),
        today_usage_basis: text(get(input, &["todayUsageBasis", "today_usage_basis"])).chars().take(64).collect(),
        snapshot_date: normalize_date_text(get(input, &["snapshotDate", "snapshot_date", "date"])),
        tranches: normalize_balance_tranches(input),
    };
    let b = &balance;
    let empty = b.amount.is_none()
        && b.currency.is_none()
        && b.today_spend.is_none()
        && b.week_spend.is_none()
        && b.month_spend.is_none()
        && b.all_time_spend.is_none()
        && b.search_spend.is_none()
        && b.fetch_spend.is_none()
        && b.request_count.is_none()
        && b.quota_group.is_empty()
        && b.expires_at.is_none()
        && b.tracking_since.is_none()
        && month_since_tracking.is_none()
        && b.gift_balance.is_none()
        && b.cash_balance.is_none()
        && b.plan_used.is_none()
        && b.plan_limit.is_none()
        && b.plan_percent.is_none()
        && b.plan_status.is_none()
        && b.today_token_total.is_none()
        && b.today_usage_date.is_empty()
        && b.latest_model_usage_date.is_empty()
        && b.today_usage_basis.is_empty()
        && b.snapshot_date.is_empty()
        && b.tranches.is_empty();
    (!empty).then_some(balance)
}

fn normalize_reset_credit_expirations(input: &Value) -> Vec<String> {
    let raw = get(input, &["expirations", "expirationTimes", "expiresAtList", "expires_at_list", "credits"]);
    let Some(Value::Array(raw)) = raw else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for value in raw {
        if value.is_object() {
            let status = text(value.get("status")).to_lowercase();
            if !status.is_empty() && status != "available" {
                continue;
            }
        }
        let source = if value.is_object() {
            get(value, &["expiresAt", "expires_at", "nextExpiresAt", "next_expires_at"])
        } else {
            Some(value)
        };
        if let Some(iso) = normalize_iso(source)
            && !out.contains(&iso)
        {
            out.push(iso);
        }
    }
    out.sort_by_key(|v| timestamp_ms(Some(v)));
    out
}

fn normalize_reset_credit_grants(input: Option<&Value>) -> Vec<ResetGrant> {
    let Some(Value::Array(raw)) = input else { return Vec::new() };
    raw.iter()
        .filter(|e| e.is_object())
        .map(|entry| {
            let count = |keys: &[&str]| as_number(get(entry, keys)).map(|v| v.floor().max(0.0) as u64);
            let clears = match entry.get("clears") {
                Some(Value::Array(list)) => {
                    let mut seen: Vec<String> = Vec::new();
                    for item in list {
                        let t = text(Some(item));
                        if !t.is_empty() && !seen.contains(&t) {
                            seen.push(t);
                        }
                    }
                    seen
                }
                _ => Vec::new(),
            };
            let flag = |keys: &[&str]| keys.iter().find_map(|k| entry.get(*k)).filter(|v| !v.is_null()).map(truthy);
            ResetGrant {
                id: entry.get("id").filter(|v| truthy(v)).map(|v| text(Some(v))),
                label: entry.get("label").filter(|v| truthy(v)).map(|v| text(Some(v))),
                resets_left: count(&["resetsLeft", "resets_left"]),
                resets_total: count(&["resetsTotal", "resets_total"]),
                starts_at: normalize_iso(get(entry, &["startsAt", "starts_at"])),
                ends_at: normalize_iso(get(entry, &["endsAt", "ends_at"])),
                clears,
                usable_now: flag(&["usableNow", "usable_now"]),
                use_requires_limit: flag(&["useRequiresLimit", "use_requires_limit"]),
                paused: entry.get("paused").map(truthy),
            }
        })
        .collect()
}

/// `normalizeProviderResetCredits`.
pub fn normalize_reset_credits(input: &Value) -> Option<ResetCredits> {
    if !input.is_object() {
        return None;
    }
    let available =
        as_number(get(input, &["availableCount", "available_count", "available", "remainingCount", "remaining_count"]));
    let next = normalize_iso(get(
        input,
        &["nextExpiresAt", "next_expires_at", "nextExpirationAt", "next_expiration_at", "expiresAt", "expires_at"],
    ));
    let expirations = normalize_reset_credit_expirations(input);
    let mut candidates: Vec<String> = next.into_iter().chain(expirations.first().cloned()).collect();
    candidates.sort_by_key(|v| timestamp_ms(Some(v)));
    let effective_next = candidates.into_iter().next();
    let grants = normalize_reset_credit_grants(input.get("grants"));
    if available.is_none() && effective_next.is_none() && expirations.is_empty() && grants.is_empty() {
        return None;
    }
    Some(ResetCredits {
        available_count: available.map(|v| v.floor().max(0.0) as u64),
        next_expires_at: effective_next,
        expirations,
        grants,
    })
}

fn normalize_region(value: &str) -> String {
    let raw = value.trim().to_lowercase();
    if raw.chars().count() <= 16 { raw } else { String::new() }
}

/// `normalizeProviderUsageSummary`.
pub fn normalize_usage_summary(input: &Value) -> Option<ProviderUsageSummary> {
    if !input.is_object() {
        return None;
    }
    let period = text(input.get("period"));
    let count = |keys: &[&str]| as_number(get(input, keys)).map(|v| v.trunc().max(0.0) as u64);
    let non_negative = |keys: &[&str]| as_number(get(input, keys)).map(|v| v.max(0.0));
    let summary = ProviderUsageSummary {
        period: if ["today", "week", "month", "allTime"].contains(&period.as_str()) { period } else { String::new() },
        requests: count(&["requests"]),
        today_tokens: count(&["todayTokens", "today_tokens"]),
        week_tokens: count(&["weekTokens", "week_tokens"]),
        input_tokens: count(&["inputTokens", "input_tokens"]),
        output_tokens: count(&["outputTokens", "output_tokens"]),
        cache_read_tokens: count(&["cacheReadTokens", "cache_read_tokens"]),
        cache_creation_tokens: count(&["cacheCreationTokens", "cache_creation_tokens"]),
        total_tokens: count(&["totalTokens", "total_tokens"]),
        standard_cost: non_negative(&["standardCost", "standard_cost"]),
        actual_cost: non_negative(&["actualCost", "actual_cost"]),
        average_duration_ms: non_negative(&["averageDurationMs", "average_duration_ms"]),
    };
    (summary != ProviderUsageSummary::default()).then_some(summary)
}

/// `normalizeAccountKeyAliases`: unique, sorted, without the canonical key,
/// at most [`MAX_ACCOUNT_KEY_ALIASES`].
pub fn normalize_account_key_aliases(values: Option<&Value>, account_key: &str) -> Vec<String> {
    let Some(Value::Array(list)) = values else { return Vec::new() };
    let canonical = account_key.trim();
    let mut out: Vec<String> = list
        .iter()
        .map(|v| text(Some(v)))
        .filter(|v| !v.is_empty() && v != canonical && v.encode_utf16().count() <= 128)
        .collect();
    out.sort();
    out.dedup();
    out.truncate(MAX_ACCOUNT_KEY_ALIASES);
    out
}

fn is_sha256_key(value: &str) -> bool {
    value.len() == 71
        && value.starts_with("sha256:")
        && value[7..].chars().all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c))
}

/// `normalizeLimitProvider`.
pub fn normalize_limit_provider(input: &Value) -> Option<LimitProvider> {
    if !input.is_object() {
        return None;
    }
    let provider = normalize_provider_id(&text(input.get("provider")))?;
    let account_key = input.get("accountKey").filter(|v| truthy(v)).map(|v| text(Some(v))).unwrap_or_default();
    let source = normalize_source(&text(input.get("source")));
    let related = match input.get("relatedAccountKey") {
        Some(Value::String(s)) if provider == "minimax" && source == "api" && is_sha256_key(s) && *s != account_key => {
            s.clone()
        }
        _ => String::new(),
    };
    let aliases = normalize_account_key_aliases(input.get("accountKeyAliases"), &account_key);
    let mut windows: Vec<LimitWindow> = match input.get("windows") {
        Some(Value::Array(list)) => list.iter().filter_map(normalize_limit_window).collect(),
        _ => Vec::new(),
    };
    // Stable sort by the provider's window rank (`providerPolicies`).
    windows.sort_by_key(|w| policy::window_rank(&provider, w));
    let balance = input.get("balance").and_then(normalize_provider_balance);
    let adapter_id = if provider == "thirdparty" {
        let raw = text(get(input, &["adapterId", "adapter_id"])).to_lowercase();
        if !raw.is_empty()
            && raw.len() <= 32
            && raw.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        {
            raw
        } else {
            String::new()
        }
    } else {
        String::new()
    };
    let usage_summary = get(input, &["usageSummary", "usage_summary"]).and_then(normalize_usage_summary);
    // Compatibility shim: a balance with no credits window still gets one.
    if let Some(b) = &balance
        && let Some(amount) = b.amount
        && !windows.iter().any(|w| w.is_credits())
        && let Some(window) = normalize_limit_window(&json!({
            "kind": "billing", "metric": "credits", "label": "Balance",
            "remaining": amount, "currency": b.currency,
        }))
    {
        windows.push(window);
    }
    let action = text(input.get("actionRequired"));
    let updated_at = normalize_iso(input.get("updatedAt")).or_else(|| normalize_iso(input.get("checkedAt")));
    Some(LimitProvider {
        adapter_id,
        account_key_portable: provider == "qoder"
            && !account_key.is_empty()
            && input.get("accountKeyPortable") == Some(&Value::Bool(true)),
        related_account_key: related,
        web_account_key: if provider == "opencode" && input.get("webAccountKey").is_some_and(truthy) {
            text(input.get("webAccountKey"))
        } else {
            String::new()
        },
        account_key_aliases: aliases,
        account_label: normalize_account_label(&text(input.get("accountLabel"))),
        plan_label: normalize_account_label(&text(input.get("planLabel"))),
        account_name: normalize_account_name(&text(get(input, &["accountName", "accountLogin", "login"]))),
        account_email: normalize_account_email(&text(get(input, &["accountEmail", "email"]))),
        workspace_kind: if text(input.get("workspaceKind")).to_lowercase() == "personal" {
            "personal".into()
        } else {
            String::new()
        },
        status: LimitStatus::normalize(&text(input.get("status"))),
        action_required: if in_set(&action, &VALID_ACTION_REQUIREMENTS) { action } else { String::new() },
        source,
        source_detail: normalize_source_detail(&text(get(input, &["sourceDetail", "source_detail"]))),
        updated_at,
        windows,
        balance_usd: as_number(input.get("balanceUsd")),
        balance,
        usage_summary,
        reset_credits: get(input, &["resetCredits", "rateLimitResetCredits", "rate_limit_reset_credits"])
            .and_then(normalize_reset_credits),
        free_models: catalog::is_model_list(&provider)
            .then(|| normalize_free_models(input.get("freeModels")))
            .flatten(),
        region: normalize_region(&text(input.get("region"))),
        source_device_id: text(input.get("sourceDeviceId")),
        stale: input.get("stale") == Some(&Value::Bool(true)),
        account_key,
        provider,
    })
}

/// `normalizeRefreshMs`.
pub fn normalize_refresh_ms(value: Option<&Value>) -> u64 {
    match as_number(value) {
        Some(v) if v > 0.0 => v.round() as u64,
        _ => DEFAULT_LIMITS_REFRESH_MS,
    }
}

/// `normalizeLimitsSummary`.
pub fn normalize_limits_summary(input: &Value) -> LimitsSummary {
    let empty = Value::Object(Map::new());
    let source = if input.is_object() { input } else { &empty };
    let providers = match source.get("providers") {
        Some(Value::Array(list)) => list.iter().filter_map(normalize_limit_provider).collect(),
        _ => Vec::new(),
    };
    let multi: Vec<String> = match source.get("multiAccountProviders") {
        Some(Value::Array(list)) => {
            let named: Vec<String> = list.iter().map(|v| text(Some(v))).collect();
            catalog::provider_ids().filter(|id| named.iter().any(|n| n == id)).map(str::to_string).collect()
        }
        _ => Vec::new(),
    };
    LimitsSummary {
        multi_account_providers: multi,
        updated_at: normalize_iso(source.get("updatedAt")),
        refresh_ms: normalize_refresh_ms(source.get("refreshMs")),
        providers,
    }
}

/// A snapshot without the providers that stay on this device: model lists are
/// public data, and upstream's Hubs and apps do not know their ids.
pub fn shared_limits(limits: &LimitsSummary) -> LimitsSummary {
    let mut shared = limits.clone();
    shared.providers.retain(|p| !catalog::is_model_list(&p.provider));
    shared
}

/// `publicLimits`: the PUBLIC surface drops every account identifier and
/// label, the usage summary, and billing detail from balances.
pub fn public_limits(limits: &LimitsSummary) -> Value {
    let providers: Vec<Value> = limits
        .providers
        .iter()
        .map(|p| {
            let mut v = p.to_value();
            if let Value::Object(map) = &mut v {
                for key in [
                    "accountKey",
                    "accountKeyPortable",
                    "relatedAccountKey",
                    "webAccountKey",
                    "accountKeyAliases",
                    "accountEmail",
                    "accountName",
                    "accountLabel",
                    "planLabel",
                    "workspaceKind",
                    "usageSummary",
                    "sourceDeviceId",
                    "stale",
                ] {
                    map.remove(key);
                }
                if let Some(Value::Object(balance)) = map.get_mut("balance") {
                    for key in ["quotaGroup", "tranches", "searchSpend", "fetchSpend"] {
                        balance.remove(key);
                    }
                }
            }
            v
        })
        .collect();
    json!({ "updatedAt": limits.updated_at, "refreshMs": limits.refresh_ms, "providers": providers })
}

// ---------------------------------------------------------------------------
// Multi-device aggregation (`aggregateLimits`)
// ---------------------------------------------------------------------------

/// One device's limits for [`aggregate_limits`].
#[derive(Debug, Clone, Default)]
pub struct DeviceLimits {
    pub device_id: String,
    pub limits: LimitsSummary,
    /// The Hub already marked the whole device stale.
    pub stale: bool,
    pub sync_upload_interval_ms: Option<u64>,
}

/// `staleAfterMsForSyncUpload`.
pub fn stale_after_ms_for_sync_upload(interval_ms: Option<u64>, stale_after_ms: u64) -> u64 {
    if stale_after_ms == 0 {
        return 0;
    }
    let interval = interval_ms.filter(|v| [10 * 60_000, 20 * 60_000, 30 * 60_000].contains(v)).unwrap_or(0);
    if interval > 0 { stale_after_ms.max(interval * 2) } else { stale_after_ms }
}

/// `isProviderStale`.
pub fn is_provider_stale(
    provider: &LimitProvider,
    summary: &LimitsSummary,
    device: &DeviceLimits,
    stale_after_ms: u64,
    now_ms: i64,
) -> bool {
    if device.stale {
        return true;
    }
    let updated = provider.updated_at_ms().or_else(|| timestamp_ms(summary.updated_at.as_deref()));
    let Some(updated) = updated.filter(|v| *v != 0) else { return false };
    let threshold = (summary.refresh_ms * 2)
        .max(stale_after_ms_for_sync_upload(device.sync_upload_interval_ms, stale_after_ms))
        + policy::reading_kept_ms(provider);
    threshold > 0 && now_ms - updated > threshold as i64
}

fn aggregate_key(p: &LimitProvider) -> String {
    let id = if p.account_key.is_empty() { p.status.as_str() } else { p.account_key.as_str() };
    format!("{}:{}", p.provider, id)
}

fn collapse_key(p: &LimitProvider, multi_account: bool) -> String {
    if multi_account && !p.account_key.is_empty() {
        return aggregate_key(p);
    }
    if policy::preserve_account(&p.provider) && !p.account_key.is_empty() {
        return aggregate_key(p);
    }
    let portable = catalog::catalog_entry(&p.provider).is_some_and(|e| e.portable_account_key);
    if portable && p.is_configured() {
        return aggregate_key(p);
    }
    p.provider.clone()
}

fn snapshot_rank(p: &LimitProvider) -> u8 {
    policy::snapshot_rank(&p.provider, p.windows.len())
}

fn better_provider<'a>(current: &'a LimitProvider, candidate: &'a LimitProvider) -> bool {
    // true when `candidate` wins.
    if current.stale != candidate.stale {
        return current.stale;
    }
    let rank = candidate.status.rank() as i32 - current.status.rank() as i32;
    if rank != 0 {
        return rank > 0;
    }
    let window_rank = snapshot_rank(candidate) as i32 - snapshot_rank(current) as i32;
    if window_rank != 0 {
        return window_rank > 0;
    }
    candidate.updated_at_ms().unwrap_or(0) >= current.updated_at_ms().unwrap_or(0)
}

/// `carryProviderBalance`: a balance only one device can observe is carried
/// onto the winning observation of the same account.
fn carry_balance(mut winner: LimitProvider, loser: &LimitProvider) -> LimitProvider {
    if winner.balance.is_some() || loser.balance.is_none() || loser.stale {
        return winner;
    }
    winner.balance = loser.balance.clone();
    if let Some(credits) = loser.windows.iter().find(|w| w.is_credits())
        && !winner.windows.iter().any(|w| w.is_credits())
    {
        winner.windows.push(credits.clone());
    }
    winner
}

/// `pickBetterProvider`.
pub fn pick_better_provider(
    current: Option<LimitProvider>,
    candidate: LimitProvider,
    multi_account: bool,
) -> LimitProvider {
    let Some(current) = current else { return candidate };
    let (winner, loser) =
        if better_provider(&current, &candidate) { (candidate, current) } else { (current, candidate) };
    if multi_account && winner.account_key != loser.account_key {
        return winner;
    }
    carry_balance(winner, &loser)
}

/// `aggregateLimits` for the providers ported so far: per-account best
/// observation, then per-provider collapse of device-local identities.
/// Provider-specific merge policies (OpenCode components, Codex transient
/// windows, …) belong to [`policy`] and are added with their providers.
pub fn aggregate_limits(devices: &[DeviceLimits], stale_after_ms: u64, now_ms: i64) -> LimitsSummary {
    let multi: Vec<String> = devices.iter().flat_map(|d| d.limits.multi_account_providers.clone()).collect();
    let is_multi = |id: &str| multi.iter().any(|m| m == id);
    let mut observations: Vec<LimitProvider> = Vec::new();
    for device in devices {
        for provider in &device.limits.providers {
            let mut candidate = provider.clone();
            candidate.source_device_id = device.device_id.clone();
            candidate.stale = is_provider_stale(provider, &device.limits, device, stale_after_ms, now_ms);
            observations.push(candidate);
        }
    }
    let mut configured_providers: Vec<String> = Vec::new();
    let mut fresh_configured: Vec<String> = Vec::new();
    let mut fresh_observed: Vec<String> = Vec::new();
    let mut by_key: BTreeMap<String, LimitProvider> = BTreeMap::new();
    let mut key_order: Vec<String> = Vec::new();
    for candidate in observations {
        let freshness = policy::freshness_key(&candidate);
        let configured = candidate.is_configured();
        if configured {
            configured_providers.push(freshness.clone());
        }
        if !candidate.stale {
            fresh_observed.push(freshness.clone());
            if configured {
                fresh_configured.push(freshness);
            }
        }
        let key = aggregate_key(&candidate);
        let multi_account = is_multi(&candidate.provider);
        let current = by_key.remove(&key);
        if current.is_none() {
            key_order.push(key.clone());
        }
        by_key.insert(key, pick_better_provider(current, candidate, multi_account));
    }
    let mut by_provider: BTreeMap<String, LimitProvider> = BTreeMap::new();
    for key in key_order {
        let Some(candidate) = by_key.remove(&key) else { continue };
        let multi_account = is_multi(&candidate.provider);
        let known_account = !candidate.account_key.is_empty() && multi_account;
        let freshness = policy::freshness_key(&candidate);
        let has_fresh = fresh_observed.contains(&freshness);
        if !known_account && candidate.stale && has_fresh {
            continue;
        }
        let configured_set = if has_fresh { &fresh_configured } else { &configured_providers };
        if !known_account && !candidate.is_configured() && configured_set.contains(&freshness) {
            continue;
        }
        let collapse = collapse_key(&candidate, multi_account);
        let current = by_provider.remove(&collapse);
        by_provider.insert(collapse, pick_better_provider(current, candidate, multi_account));
    }
    let mut providers: Vec<LimitProvider> = by_provider.into_values().collect();
    providers.sort_by(|a, b| {
        let label = |p: &LimitProvider| {
            [&p.account_email, &p.account_name, &p.account_label, &p.account_key]
                .into_iter()
                .find(|s| !s.is_empty())
                .cloned()
                .unwrap_or_default()
        };
        a.provider.cmp(&b.provider).then_with(|| label(a).cmp(&label(b)))
    });
    LimitsSummary {
        multi_account_providers: Vec::new(),
        updated_at: Some(super::util::iso_from_ms(now_ms)),
        refresh_ms: DEFAULT_LIMITS_REFRESH_MS,
        providers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_normalization_accepts_aliases() {
        let w = normalize_limit_window(&json!({
            "type": "five_hour", "used_percent": "42.5%", "resets_at": 1_700_000_000
        }));
        assert!(w.is_none(), "five_hour is not a known kind");
        let w = normalize_limit_window(&json!({
            "kind": "Billing-Cycle", "used": 30, "limit": 120, "resets_at": 1_700_000_000, "label": "Fable ✨ only!",
            "currency": "usd", "meter": false, "limit_id": "codex\u{0007}"
        }))
        .unwrap();
        assert_eq!(w.kind, WindowKind::Billing);
        assert_eq!(w.used_percent, Some(25.0));
        assert_eq!(w.remaining_percent, Some(75.0));
        assert_eq!(w.label, "Fable only");
        assert_eq!(w.currency.as_deref(), Some("USD"));
        assert!(!w.show_meter);
        assert_eq!(w.limit_id.as_deref(), Some("codex"));
        assert_eq!(w.resets_at.as_deref(), Some("2023-11-14T22:13:20.000Z"));
        let clamped = normalize_limit_window(&json!({ "kind": "weekly", "utilization": 130 })).unwrap();
        assert_eq!(clamped.used_percent, Some(100.0));
        assert_eq!(clamped.remaining_percent, Some(0.0));
    }

    #[test]
    fn provider_normalization_masks_and_sorts() {
        let p = normalize_limit_provider(&json!({
            "provider": "Claude",
            "status": "weird",
            "accountKey": "k",
            "accountKeyAliases": ["b", "k", "a", "a", ""],
            "accountLabel": "user@example.com",
            "planLabel": "Max",
            "accountEmail": "USER@Example.com",
            "accountName": "  Acme   Corp  ",
            "source": "OAuth",
            "windows": [
                { "kind": "weekly", "usedPercent": 10 },
                { "kind": "session", "usedPercent": 20 },
                { "kind": "nope" }
            ],
        }))
        .unwrap();
        assert_eq!(p.provider, "claude");
        assert_eq!(p.status, LimitStatus::Error);
        assert_eq!(p.account_key_aliases, ["a", "b"]);
        assert_eq!(p.account_label, "", "emails never become labels");
        assert_eq!(p.plan_label, "Max");
        assert_eq!(p.account_email, "user@example.com");
        assert_eq!(p.account_name, "Acme Corp");
        assert_eq!(p.source, "oauth");
        assert_eq!(p.windows.iter().map(|w| w.kind).collect::<Vec<_>>(), [WindowKind::Session, WindowKind::Weekly]);
        assert!(normalize_limit_provider(&json!({ "provider": "unknown" })).is_none());
    }

    #[test]
    fn balance_synthesizes_credits_window_and_sorts_tranches() {
        let p = normalize_limit_provider(&json!({
            "provider": "openrouter", "status": "ok",
            "balance": { "amount": "12.5", "currency": "usd", "tranches": [
                { "amount": 1, "expiresAt": null },
                { "amount": 2, "expiresAt": "2026-03-01T00:00:00Z" },
                { "amount": 3, "expires_at": "2026-02-01T00:00:00Z" }
            ]}
        }))
        .unwrap();
        let b = p.balance.as_ref().unwrap();
        assert_eq!(b.amount, Some(12.5));
        assert_eq!(b.tranches.iter().map(|t| t.amount).collect::<Vec<_>>(), [3.0, 2.0, 1.0]);
        let credits = p.windows.iter().find(|w| w.is_credits()).unwrap();
        assert_eq!(credits.label, "Balance");
        assert_eq!(credits.remaining, Some(12.5));
        assert_eq!(credits.currency.as_deref(), Some("USD"));
        assert!(normalize_provider_balance(&json!({})).is_none());
    }

    #[test]
    fn reset_credits_pick_soonest_available_expiry() {
        let r = normalize_reset_credits(&json!({
            "available_count": 2.7,
            "next_expires_at": "2026-05-01T00:00:00Z",
            "credits": [
                { "status": "available", "expires_at": "2026-04-01T00:00:00Z" },
                { "status": "used", "expires_at": "2026-01-01T00:00:00Z" },
                { "expires_at": "2026-04-01T00:00:00Z" }
            ],
            "grants": [{ "id": "g", "resets_left": 1, "clears": ["five_hour", "five_hour", ""], "usable_now": false }]
        }))
        .unwrap();
        assert_eq!(r.available_count, Some(2));
        assert_eq!(r.expirations, ["2026-04-01T00:00:00.000Z"]);
        assert_eq!(r.next_expires_at.as_deref(), Some("2026-04-01T00:00:00.000Z"));
        assert_eq!(r.grants[0].clears, ["five_hour"]);
        assert_eq!(r.grants[0].usable_now, Some(false));
        assert!(normalize_reset_credits(&json!({})).is_none());
    }

    #[test]
    fn summary_roundtrips_through_json() {
        let summary = normalize_limits_summary(&json!({
            "updatedAt": "2026-01-01T00:00:00Z",
            "refreshMs": "0",
            "multiAccountProviders": ["codex", "nope", "claude"],
            "providers": [{ "provider": "codex", "status": "ok", "windows": [{ "kind": "session", "usedPercent": 5 }] }]
        }));
        assert_eq!(summary.refresh_ms, DEFAULT_LIMITS_REFRESH_MS);
        assert_eq!(summary.multi_account_providers, ["claude", "codex"]);
        let again = LimitsSummary::from_value(&summary.to_value());
        assert_eq!(again, summary);
        let public = public_limits(&summary);
        assert!(public["providers"][0].get("accountKey").is_none());
    }

    #[test]
    fn aggregation_prefers_fresh_ok_and_carries_balance() {
        let row = |device: &str, status: &str, updated: &str, balance: Option<f64>| DeviceLimits {
            device_id: device.into(),
            limits: normalize_limits_summary(&json!({
                "refreshMs": 300000,
                "providers": [{ "provider": "claude", "accountKey": "acct", "status": status, "updatedAt": updated,
                    "windows": [{ "kind": "session", "usedPercent": 1 }],
                    "balance": balance.map(|b| json!({ "amount": b, "currency": "USD" })) }]
            })),
            ..Default::default()
        };
        let now = super::super::util::parse_iso_ms("2026-01-01T00:10:00Z").unwrap();
        let devices =
            [row("a", "ok", "2026-01-01T00:09:00Z", None), row("b", "unavailable", "2026-01-01T00:09:30Z", Some(5.0))];
        let out = aggregate_limits(&devices, 0, now);
        assert_eq!(out.providers.len(), 1);
        let p = &out.providers[0];
        assert_eq!(p.status, LimitStatus::Ok);
        assert_eq!(p.source_device_id, "a");
        assert_eq!(p.balance.as_ref().and_then(|b| b.amount), Some(5.0));
    }
}
