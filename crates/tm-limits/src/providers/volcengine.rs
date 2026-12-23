//! Volcengine limits (upstream `src/shared/providers/volcengine/{account,
//! limits,arkcli}.js`).
//!
//! Lanes, in upstream's order: a signed OpenAPI AK/SK reads the Coding Plan
//! (`GetCodingPlanUsage`) and, in parallel, the Agent Plan (`GetAFPUsage`,
//! optionally with its own key); an Ark API key probes the Coding chat
//! endpoint for its rate-limit headers; with no keys at all the logged-in
//! `arkcli` reports both personal plans with one read-only command.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{TimeZone, Utc};
use serde_json::{Map, Value, json};
use tm_core::limits::util::{hash_key, hex, iso_from_ms, now_ms, parse_iso_ms, text};

use super::group_c_util::{Url, clamp_percent, clean_secret, clean_secret_value, hmac_sha256, num, sha256};
use super::helpers::{ProcessSpec, env_value, run_process, unique_strings};
use crate::Env;
use crate::account_slots::Values;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FormField, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::http::{Request, Response};
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

pub const VOLCENGINE_CODING_PLAN_URL: &str =
    "https://open.volcengineapi.com/?Action=GetCodingPlanUsage&Version=2024-01-01";
pub const VOLCENGINE_AGENT_PLAN_URL: &str = "https://open.volcengineapi.com/?Action=GetAFPUsage&Version=2024-01-01";
pub const VOLCENGINE_ARK_CHAT_COMPLETIONS_URL: &str =
    "https://ark.cn-beijing.volces.com/api/coding/v3/chat/completions";
const VOLCENGINE_DEFAULT_REGION: &str = "cn-beijing";
const SESSION_MINUTES: f64 = 5.0 * 60.0;
const DAILY_MINUTES: f64 = 24.0 * 60.0;
const WEEKLY_MINUTES: f64 = 7.0 * 24.0 * 60.0;
const MONTHLY_MINUTES: f64 = 30.0 * 24.0 * 60.0;
const VOLCENGINE_SERVICE: &str = "ark";
const VOLCENGINE_SIGNED_HEADERS: &str = "content-type;host;x-content-sha256;x-date";
const VOLCENGINE_ARK_PROBE_MODELS: &[&str] = &["ark-code-latest", "doubao-seed-2.1-lite"];
const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded; charset=utf-8";

const SECRET_ENV: &[&str] = &[
    "VOLCENGINE_SECRET_ACCESS_KEY",
    "VOLCENGINE_SECRET_KEY",
    "VOLCENGINE_ACCESS_KEY_SECRET",
    "VOLC_SECRETKEY",
    "VOLC_SECRET_ACCESS_KEY",
    "DOUBAO_SECRET_ACCESS_KEY",
];
const REGION_ENV: &[&str] = &["VOLCENGINE_REGION", "VOLCENGINE_REGION_ID", "VOLC_REGION", "DOUBAO_REGION"];
const ACCESS_KEY_ENV: &[&str] = &[
    "VOLCENGINE_ACCESS_KEY_ID",
    "VOLCENGINE_ACCESS_KEY",
    "VOLC_ACCESSKEY",
    "VOLC_ACCESS_KEY_ID",
    "DOUBAO_ACCESS_KEY_ID",
];
const ARK_KEY_ENV: &[&str] = &["ARK_API_KEY", "VOLCENGINE_API_KEY", "DOUBAO_API_KEY"];
const AGENT_KEY_ENV: &[&str] = &["VOLCENGINE_AGENT_ACCESS_KEY_ID", "VOLC_AGENT_ACCESS_KEY_ID"];
const AGENT_SECRET_ENV: &[&str] = &["VOLCENGINE_AGENT_SECRET_ACCESS_KEY", "VOLC_AGENT_SECRET_ACCESS_KEY"];

/// The arkcli runner (`deps.runArkcli`): args → parsed JSON stdout.
pub type ArkcliRunner = dyn Fn(&[&str], &ProbeContext) -> Result<Value, ProbeError> + Send + Sync;

/// The Volcengine provider.
pub struct VolcengineLimits {
    runner: Option<Box<ArkcliRunner>>,
}

impl Default for VolcengineLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl VolcengineLimits {
    pub fn new() -> Self {
        VolcengineLimits { runner: None }
    }

    /// A provider whose arkcli lane runs `runner` instead of the CLI.
    pub fn with_arkcli(runner: Box<ArkcliRunner>) -> Self {
        VolcengineLimits { runner: Some(runner) }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let mut decl = AccountDeclaration::new(
            "volcengine",
            vec![
                AccountSource {
                    id: "api",
                    kind: SourceKind::ApiKey,
                    relation: SourceRelation::Alternative,
                    products: &["coding-plan", "ark", "agent-plan"],
                },
                AccountSource {
                    id: "cli",
                    kind: SourceKind::Cli,
                    relation: SourceRelation::Alternative,
                    products: &["coding-plan", "agent-plan"],
                },
            ],
        );
        decl.fields = vec![
            AccountField::credential("volcengineApiKey").resolve(|env| pick_first(env, ARK_KEY_ENV)),
            AccountField::credential("volcengineAccessKeyId").resolve(|env| {
                match volcengine_credentials(env, &CredInput::default()) {
                    Some(Creds::Signed { access_key_id, .. }) => access_key_id,
                    Some(Creds::Ark { api_key, .. }) => api_key,
                    None => String::new(),
                }
            }),
            AccountField::credential("volcengineSecretAccessKey").resolve(|env| {
                match volcengine_credentials(env, &CredInput::default()) {
                    Some(Creds::Signed { secret_access_key, .. }) => secret_access_key,
                    _ => String::new(),
                }
            }),
            AccountField::setting("volcengineRegion").env_fallback(REGION_ENV),
            AccountField::credential("volcengineAgentAccessKeyId").env_fallback(AGENT_KEY_ENV),
            AccountField::credential("volcengineAgentSecretAccessKey").env_fallback(AGENT_SECRET_ENV),
            AccountField::setting("volcengineAgentRegion").env_fallback(&["VOLCENGINE_AGENT_REGION"]),
        ];
        decl.form_fields = vec![
            FormField { key: "volcengineAccessKeyId", required: false, secret: true },
            FormField { key: "volcengineApiKey", required: false, secret: true },
            FormField { key: "volcengineSecretAccessKey", required: false, secret: true },
            FormField { key: "volcengineRegion", required: false, secret: false },
            FormField { key: "volcengineAgentAccessKeyId", required: false, secret: true },
            FormField { key: "volcengineAgentSecretAccessKey", required: false, secret: true },
            FormField { key: "volcengineAgentRegion", required: false, secret: false },
        ];
        decl.account_credential_keys = vec!["volcengineAccessKeyId", "volcengineApiKey"];
        decl.account_slots = true;
        decl
    })
}

impl LimitsProvider for VolcengineLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let default_runner = |args: &[&str], ctx: &ProbeContext| run_arkcli(args, ctx);
        let runner: &ArkcliRunner = match &self.runner {
            Some(r) => r.as_ref(),
            None => &default_runner,
        };
        fetch_volcengine_limits(options, ctx, now_ms(), runner)
    }

    /// `fetchAccountSlotSnapshot`: the arkcli login is read once for the
    /// device; saved slots read the API lanes.
    fn fetch_account_slot_snapshot(
        &self,
        options: &ProbeOptions,
        ctx: &ProbeContext,
        collect: &crate::provider::SlotCollect<'_>,
    ) -> Option<Result<Vec<Value>, ProbeError>> {
        if ctx.credential_probe || !has_saved_slots(options, "volcengineAccountSlots") {
            return Some(collect(options, ctx));
        }
        let run = || -> Result<Vec<Value>, ProbeError> {
            let local = self.fetch(&with_setting(options, "volcengineLane", "cli", None), ctx)?;
            let previous: Vec<tm_core::limits::LimitProvider> =
                options.previous_limits.iter().filter(|r| r.source != "cli").cloned().collect();
            let mut rows: Vec<Value> =
                local.into_iter().filter(|r| r["source"] == "cli" || r["removed"] == true).collect();
            rows.extend(collect(&with_setting(options, "volcengineLane", "api", Some(previous)), ctx)?);
            Ok(rows)
        };
        Some(run())
    }

    fn account_slot_keys(&self, values: &Values) -> Vec<String> {
        account_slot_keys(values, &Env::new())
    }

    fn account_slot_is_secondary(&self, row: &Value, values: &Values, env: &Env) -> bool {
        let input = CredInput::from_values(values);
        match volcengine_agent_credentials(env, &input) {
            Some(AgentCreds::Usable { creds, .. }) => {
                row.get("accountKey").and_then(Value::as_str) == Some(agent_account_key(&creds).as_str())
            }
            _ => false,
        }
    }
}

/// `options.<id>AccountSlots?.length`.
fn has_saved_slots(options: &ProbeOptions, key: &str) -> bool {
    options.settings.get(key).and_then(Value::as_array).is_some_and(|a| !a.is_empty())
}

/// The options with `key` set and `previousLimits` replaced.
fn with_setting(
    options: &ProbeOptions,
    key: &str,
    value: &str,
    previous: Option<Vec<tm_core::limits::LimitProvider>>,
) -> ProbeOptions {
    let mut next = options.clone();
    next.settings.insert(key.into(), Value::String(value.into()));
    if let Some(previous) = previous {
        next.previous_limits = previous;
    }
    next
}

// ---------------------------------------------------------------------------
// Credentials
// ---------------------------------------------------------------------------

fn pick_first(env: &Env, names: &[&str]) -> String {
    names.iter().filter_map(|n| env.get(*n)).map(|v| clean_secret(v)).find(|v| !v.is_empty()).unwrap_or_default()
}

fn is_access_key_id(value: &str) -> bool {
    value.trim().get(..4).is_some_and(|p| p.eq_ignore_ascii_case("AKLT"))
}

/// The option fields `volcengineCredentials` reads.
#[derive(Debug, Clone, Default)]
pub struct CredInput {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub region: String,
    pub api_key: String,
    pub agent_access_key_id: String,
    pub agent_secret_access_key: String,
    pub agent_region: String,
}

impl CredInput {
    pub fn from_settings(settings: &Map<String, Value>) -> Self {
        let s = |k: &str| clean_secret_value(settings.get(k));
        CredInput {
            access_key_id: s("volcengineAccessKeyId"),
            secret_access_key: s("volcengineSecretAccessKey"),
            region: s("volcengineRegion"),
            api_key: s("volcengineApiKey"),
            agent_access_key_id: s("volcengineAgentAccessKeyId"),
            agent_secret_access_key: s("volcengineAgentSecretAccessKey"),
            agent_region: s("volcengineAgentRegion"),
        }
    }

    fn from_values(values: &Values) -> Self {
        let settings: Map<String, Value> = values.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
        Self::from_settings(&settings)
    }
}

/// `volcengineCredentials(env, options)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Creds {
    Ark { api_key: String, region: String },
    Signed { access_key_id: String, secret_access_key: String, api_key: String, region: String },
}

impl Creds {
    fn region(&self) -> &str {
        match self {
            Creds::Ark { region, .. } | Creds::Signed { region, .. } => region,
        }
    }

    fn api_key(&self) -> &str {
        match self {
            Creds::Ark { api_key, .. } | Creds::Signed { api_key, .. } => api_key,
        }
    }
}

pub fn volcengine_credentials(env: &Env, input: &CredInput) -> Option<Creds> {
    let input_key = clean_secret(&input.access_key_id);
    let secret = Some(clean_secret(&input.secret_access_key))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| pick_first(env, SECRET_ENV));
    let region = [clean_secret(&input.region), pick_first(env, REGION_ENV)]
        .into_iter()
        .find(|r| !r.is_empty())
        .unwrap_or_else(|| VOLCENGINE_DEFAULT_REGION.into());
    let env_access_key = pick_first(env, ACCESS_KEY_ENV);
    let api_key =
        Some(clean_secret(&input.api_key)).filter(|s| !s.is_empty()).unwrap_or_else(|| pick_first(env, ARK_KEY_ENV));
    let combined = if input_key.is_empty() { env_access_key } else { input_key };
    if !combined.is_empty() && !is_access_key_id(&combined) {
        return Some(Creds::Ark { api_key: combined, region });
    }
    if !combined.is_empty() && !secret.is_empty() {
        return Some(Creds::Signed { access_key_id: combined, secret_access_key: secret, api_key, region });
    }
    if !api_key.is_empty() {
        return Some(Creds::Ark { api_key, region });
    }
    None
}

#[derive(Debug, Clone)]
struct SignedCreds {
    access_key_id: String,
    secret_access_key: String,
    region: String,
}

enum AgentCreds {
    Usable { creds: SignedCreds, explicit: bool },
    Unusable { region: String },
}

fn signed(creds: &Creds) -> Option<SignedCreds> {
    match creds {
        Creds::Signed { access_key_id, secret_access_key, region, .. } => Some(SignedCreds {
            access_key_id: access_key_id.clone(),
            secret_access_key: secret_access_key.clone(),
            region: region.clone(),
        }),
        Creds::Ark { .. } => None,
    }
}

fn agent_override_filled(env: &Env, input: &CredInput) -> bool {
    !clean_secret(&input.agent_access_key_id).is_empty()
        || !clean_secret(&input.agent_secret_access_key).is_empty()
        || !pick_first(env, AGENT_KEY_ENV).is_empty()
        || !pick_first(env, AGENT_SECRET_ENV).is_empty()
}

/// `volcengineAgentCredentials`.
fn volcengine_agent_credentials(env: &Env, input: &CredInput) -> Option<AgentCreds> {
    let agent_env: Env = [
        ("VOLCENGINE_ACCESS_KEY_ID", pick_first(env, AGENT_KEY_ENV)),
        ("VOLCENGINE_SECRET_ACCESS_KEY", pick_first(env, AGENT_SECRET_ENV)),
        ("VOLCENGINE_REGION", pick_first(env, &["VOLCENGINE_AGENT_REGION"])),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    let own = volcengine_credentials(
        &agent_env,
        &CredInput {
            access_key_id: input.agent_access_key_id.clone(),
            secret_access_key: input.agent_secret_access_key.clone(),
            region: input.agent_region.clone(),
            ..Default::default()
        },
    );
    if let Some(creds) = own.as_ref().and_then(signed) {
        return Some(AgentCreds::Usable { creds, explicit: true });
    }
    if agent_override_filled(env, input) {
        let region = [clean_secret(&input.agent_region), pick_first(env, &["VOLCENGINE_AGENT_REGION"])]
            .into_iter()
            .find(|r| !r.is_empty())
            .unwrap_or_else(|| VOLCENGINE_DEFAULT_REGION.into());
        return Some(AgentCreds::Unusable { region });
    }
    volcengine_credentials(env, input)
        .as_ref()
        .and_then(signed)
        .map(|creds| AgentCreds::Usable { creds, explicit: false })
}

fn agent_account_key(creds: &SignedCreds) -> String {
    hash_key(&["volcengine", &creds.access_key_id, &creds.region, "agent-plan"])
}

/// `accountSlotKeys(values, env)`.
pub fn account_slot_keys(values: &Values, env: &Env) -> Vec<String> {
    let input = CredInput::from_values(values);
    let Some(creds) = volcengine_credentials(env, &input) else { return Vec::new() };
    let ark_key = if creds.api_key().is_empty() {
        String::new()
    } else {
        hash_key(&["volcengine", creds.api_key(), creds.region()])
    };
    match &creds {
        Creds::Ark { .. } => vec![ark_key],
        Creds::Signed { access_key_id, region, .. } => {
            let mut keys = vec![hash_key(&["volcengine", access_key_id, region])];
            if let Some(AgentCreds::Usable { creds, .. }) = volcengine_agent_credentials(env, &input) {
                keys.push(agent_account_key(&creds));
            }
            if !ark_key.is_empty() {
                keys.push(ark_key);
            }
            keys
        }
    }
}

// ---------------------------------------------------------------------------
// Parsing
// ---------------------------------------------------------------------------

fn epoch_to_iso(value: Option<&Value>) -> Option<String> {
    let parsed = num(value).filter(|v| *v > 0.0)?;
    let ms = if parsed < 20_000_000_000.0 { parsed * 1000.0 } else { parsed };
    Some(iso_from_ms(ms as i64))
}

/// `resetHeaderToIso`: epoch, date, `1h2m3s` durations or relative seconds.
fn reset_header_to_iso(value: &str, now: i64) -> Option<String> {
    let raw = value.trim();
    if raw.is_empty() {
        return None;
    }
    if let Some(iso) = epoch_to_iso(Some(&json!(raw))) {
        return Some(iso);
    }
    if let Some(ms) = parse_iso_ms(raw) {
        return Some(iso_from_ms(ms));
    }
    let lower = raw.to_lowercase();
    let bytes = lower.as_bytes();
    let mut seconds = 0.0;
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < bytes.len() && bytes[j].is_ascii_digit() {
            j += 1;
        }
        if j + 1 < bytes.len() && bytes[j] == b'.' && bytes[j + 1].is_ascii_digit() {
            j += 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
        }
        let amount: f64 = lower[i..j].parse().unwrap_or(f64::NAN);
        match bytes.get(j) {
            Some(b'd') if amount.is_finite() => seconds += amount * 86400.0,
            Some(b'h') if amount.is_finite() => seconds += amount * 3600.0,
            Some(b'm') if amount.is_finite() => seconds += amount * 60.0,
            Some(b's') if amount.is_finite() => seconds += amount,
            _ => {}
        }
        i = j.max(i + 1);
    }
    if seconds > 0.0 {
        return Some(iso_from_ms(now + (seconds * 1000.0) as i64));
    }
    raw.parse::<f64>().ok().filter(|s| s.is_finite() && *s > 0.0).map(|s| iso_from_ms(now + (s * 1000.0) as i64))
}

/// `a ?? b ?? c`.
fn either<'a>(obj: &'a Value, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().filter_map(|k| obj.get(*k)).find(|v| !v.is_null())
}

fn quota_window(quota: &Value) -> Option<Value> {
    let level = text(either(quota, &["Level", "level"])).to_lowercase();
    let used_percent = num(either(quota, &["Percent", "percent"])).map(clamp_percent)?;
    let resets_at = epoch_to_iso(either(quota, &["ResetTimestamp", "resetTimestamp", "reset_time"]));
    let (kind, label, minutes) = match level.as_str() {
        "session" | "5-hour" | "five_hour" | "5h" => ("session", "5-hour", SESSION_MINUTES),
        "weekly" | "week" => ("weekly", "Weekly", WEEKLY_MINUTES),
        "monthly" | "month" => ("billing", "Monthly", MONTHLY_MINUTES),
        _ => return None,
    };
    Some(json!({
        "kind": kind, "label": label, "usedPercent": used_percent,
        "remainingPercent": clamp_percent(100.0 - used_percent), "resetsAt": resets_at,
        "windowMinutes": minutes, "showMeter": true
    }))
}

/// Volcengine's `displayPlanText`.
fn display_plan_text(value: Option<&Value>) -> String {
    let raw = text(value);
    if raw.is_empty() {
        return String::new();
    }
    let raw = if raw.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("PLAN_TIER_")) { &raw[10..] } else { &raw[..] };
    let spaced: String = raw.chars().map(|c| if c == '_' || c == '-' { ' ' } else { c }).collect();
    let collapsed = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    let collapsed = if spaced.starts_with(char::is_whitespace) { format!(" {collapsed}") } else { collapsed };
    let collapsed = if spaced.ends_with(char::is_whitespace) && !collapsed.trim().is_empty() {
        format!("{collapsed} ")
    } else {
        collapsed
    };
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let mut out = String::new();
    let mut prev_word = false;
    for c in collapsed.chars() {
        if is_word(c) && !prev_word {
            out.extend(c.to_uppercase());
        } else {
            out.push(c);
        }
        prev_word = is_word(c);
    }
    // \bAi\b → AI
    let chars: Vec<char> = out.chars().collect();
    let mut result = String::new();
    let mut i = 0;
    while i < chars.len() {
        let before = i == 0 || !is_word(chars[i - 1]);
        let after = chars.get(i + 2).is_none_or(|c| !is_word(*c));
        if before && chars[i] == 'A' && chars.get(i + 1) == Some(&'i') && after {
            result.push_str("AI");
            i += 2;
        } else {
            result.push(chars[i]);
            i += 1;
        }
    }
    result
}

fn plan_label(result: &Value, fields: &[&str]) -> String {
    fields.iter().map(|f| display_plan_text(result.get(*f))).find(|l| !l.is_empty()).unwrap_or_default()
}

fn result_of(body: &Value) -> Value {
    for key in ["Result", "result"] {
        if let Some(v) = body.get(key)
            && tm_core::limits::model::truthy(v)
        {
            return v.clone();
        }
    }
    json!({})
}

/// `parseVolcengineCodingPlanUsage`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodingUsage {
    pub status: String,
    pub plan: String,
    pub updated_at: Option<String>,
    pub windows: Vec<Value>,
}

pub fn parse_coding_plan_usage(body: &Value) -> CodingUsage {
    let result = result_of(body);
    let quotas = ["QuotaUsage", "quotaUsage"]
        .iter()
        .find_map(|k| result.get(*k).filter(|v| tm_core::limits::model::truthy(v)))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let status = ["Status", "status"]
        .iter()
        .find_map(|k| result.get(*k).filter(|v| tm_core::limits::model::truthy(v)))
        .map(|v| text(Some(v)))
        .unwrap_or_default();
    CodingUsage {
        status,
        plan: plan_label(
            &result,
            &[
                "PlanName",
                "planName",
                "PlanTier",
                "planTier",
                "ProductName",
                "productName",
                "PackageName",
                "packageName",
            ],
        ),
        updated_at: epoch_to_iso(either(&result, &["UpdateTimestamp", "updateTimestamp"])),
        windows: quotas.iter().filter_map(quota_window).collect(),
    }
}

/// `parseVolcengineAgentPlanUsage`: `(plan, windows)`.
pub fn parse_agent_plan_usage(body: &Value) -> (String, Vec<Value>) {
    let result = result_of(body);
    let mut windows = Vec::new();
    for (field, kind, label, minutes) in [
        ("AFPFiveHour", "session", "5-hour", SESSION_MINUTES),
        ("AFPDaily", "daily", "Daily", DAILY_MINUTES),
        ("AFPWeekly", "weekly", "Weekly", WEEKLY_MINUTES),
        ("AFPMonthly", "billing", "Monthly", MONTHLY_MINUTES),
    ] {
        let window = result
            .get(field)
            .filter(|v| tm_core::limits::model::truthy(v))
            .or_else(|| result.get(field.to_lowercase().as_str()))
            .cloned()
            .unwrap_or(Value::Null);
        let Some(quota) = num(either(&window, &["Quota", "quota"])).filter(|q| *q > 0.0) else { continue };
        let used = num(either(&window, &["Used", "used"]));
        let used_percent = used.map(|u| clamp_percent(u / quota * 100.0));
        windows.push(json!({
            "kind": kind, "label": label, "used": used, "limit": quota,
            "remaining": used.map(|u| (quota - u).max(0.0)), "usedPercent": used_percent,
            "resetsAt": epoch_to_iso(either(&window, &["ResetTime", "resetTime", "resetTimestamp"])),
            "windowMinutes": minutes, "showMeter": used_percent.is_some()
        }));
    }
    (plan_label(&result, &["PlanType", "planType", "PlanName", "planName", "ProductName", "productName"]), windows)
}

/// `parseVolcengineArkUsage`: the `x-ratelimit-*-requests` headers, else
/// the completion's token usage.
fn parse_ark_usage(response: &Response, body: &Value, now: i64) -> Vec<Value> {
    let header = |n: &str| response.header(n).unwrap_or("").trim().to_string();
    let remaining = num(Some(&json!(header("x-ratelimit-remaining-requests"))));
    let limit = num(Some(&json!(header("x-ratelimit-limit-requests"))));
    let reset = reset_header_to_iso(&header("x-ratelimit-reset-requests"), now);
    if let (Some(remaining), Some(limit)) = (remaining, limit)
        && limit > 0.0
    {
        return vec![json!({
            "kind": "session", "label": "Requests", "used": (limit - remaining.max(0.0)).max(0.0), "limit": limit,
            "remaining": remaining.max(0.0), "resetsAt": reset, "windowMinutes": null, "showMeter": true
        })];
    }
    let usage = body.get("usage").cloned().unwrap_or(Value::Null);
    if let Some(total) = num(either(&usage, &["total_tokens", "totalTokens"])) {
        return vec![json!({
            "kind": "session", "label": "Requests", "used": total, "limit": null, "remaining": null,
            "resetsAt": reset, "windowMinutes": null, "showMeter": false
        })];
    }
    Vec::new()
}

fn is_ambiguous_exhausted(status: u16, windows: &[Value]) -> bool {
    if status != 200 {
        return false;
    }
    let Some(w) = windows.first() else { return false };
    w["showMeter"] != json!(false)
        && w["limit"].as_f64().is_some_and(|l| l > 0.0)
        && w["remaining"].as_f64() == Some(0.0)
}

// ---------------------------------------------------------------------------
// Signing (Volcengine V4)
// ---------------------------------------------------------------------------

fn percent_encode(value: &str, encode_slash: bool) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) || (!encode_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn form_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => match u8::from_str_radix(&value[i + 1..i + 3], 16) {
                Ok(v) => {
                    out.push(v);
                    i += 2;
                }
                Err(_) => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn canonical_query(query: &str) -> String {
    let mut pairs: Vec<(String, String)> = query
        .trim_start_matches('?')
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (percent_encode(&form_decode(k), true), percent_encode(&form_decode(v), true))
        })
        .collect();
    pairs.sort();
    pairs.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&")
}

/// `signVolcengineRequest`: the headers to send (never `Host`).
pub fn sign_volcengine_request(
    url: &str,
    method: &str,
    body: &str,
    access_key_id: &str,
    secret_access_key: &str,
    region: &str,
    now: i64,
) -> Vec<(String, String)> {
    let parsed = Url::parse(url).unwrap_or(Url {
        scheme: "https".into(),
        host: String::new(),
        port: String::new(),
        has_userinfo: false,
        path: "/".into(),
        query: String::new(),
        hash: String::new(),
    });
    let payload_hash = hex(&sha256(body.as_bytes()));
    let date = Utc.timestamp_millis_opt(now).single().unwrap_or_default();
    let timestamp = date.format("%Y%m%dT%H%M%SZ").to_string();
    let date_stamp = date.format("%Y%m%d").to_string();
    let host = if parsed.port.is_empty() { parsed.host.clone() } else { format!("{}:{}", parsed.host, parsed.port) };
    let canonical = [
        method.to_string(),
        percent_encode(&parsed.path, false),
        canonical_query(&parsed.query),
        format!("content-type:{FORM_CONTENT_TYPE}"),
        format!("host:{host}"),
        format!("x-content-sha256:{payload_hash}"),
        format!("x-date:{timestamp}"),
        String::new(),
        VOLCENGINE_SIGNED_HEADERS.to_string(),
        payload_hash.clone(),
    ]
    .join("\n");
    let scope = format!("{date_stamp}/{region}/{VOLCENGINE_SERVICE}/request");
    let string_to_sign =
        ["HMAC-SHA256".to_string(), timestamp.clone(), scope.clone(), hex(&sha256(canonical.as_bytes()))].join("\n");
    let date_key = hmac_sha256(secret_access_key.as_bytes(), date_stamp.as_bytes());
    let region_key = hmac_sha256(&date_key, region.as_bytes());
    let service_key = hmac_sha256(&region_key, VOLCENGINE_SERVICE.as_bytes());
    let signing_key = hmac_sha256(&service_key, b"request");
    let signature = hex(&hmac_sha256(&signing_key, string_to_sign.as_bytes()));
    vec![
        ("Accept".into(), "application/json".into()),
        ("Content-Type".into(), FORM_CONTENT_TYPE.into()),
        ("X-Date".into(), timestamp),
        ("X-Content-Sha256".into(), payload_hash),
        (
            "Authorization".into(),
            format!(
                "HMAC-SHA256 Credential={access_key_id}/{scope}, SignedHeaders={VOLCENGINE_SIGNED_HEADERS}, Signature={signature}"
            ),
        ),
    ]
}

// ---------------------------------------------------------------------------
// API lanes
// ---------------------------------------------------------------------------

/// `fetchJsonWithDeadline`: the response and its JSON body (null when the
/// body is not JSON).
fn send_json(ctx: &ProbeContext, request: Request) -> Result<(Response, Value), ProbeError> {
    let response = ctx.http.send(request)?;
    let body = serde_json::from_slice(&response.body).unwrap_or(Value::Null);
    Ok((response, body))
}

fn http_failure(label: &str, status: u16) -> ProbeError {
    ProbeError::new(crate::error::status_for_http(status), format!("{label} returned {status}"))
        .with_http_status(status)
}

fn signed_request(url: &str, creds: &SignedCreds, now: i64) -> Request {
    let headers =
        sign_volcengine_request(url, "POST", "", &creds.access_key_id, &creds.secret_access_key, &creds.region, now);
    let mut request = Request::post(url).body(Vec::new());
    for (k, v) in headers {
        request = request.header(k, v);
    }
    request
}

fn fetch_coding_plan(creds: &SignedCreds, ctx: &ProbeContext, now: i64, updated_at: &str) -> Result<Value, ProbeError> {
    let (response, body) = send_json(ctx, signed_request(VOLCENGINE_CODING_PLAN_URL, creds, now))?;
    if !response.ok() {
        let mut e = http_failure("Volcengine Coding Plan", response.status);
        e.http_status = None;
        return Err(e);
    }
    let usage = parse_coding_plan_usage(&body);
    let windows: Vec<Value> = usage.windows.into_iter().map(|w| with_product(w, "coding-plan")).collect();
    Ok(json!({
        "provider": "volcengine",
        "accountKey": hash_key(&["volcengine", &creds.access_key_id, &creds.region]),
        "accountLabel": if usage.plan.is_empty() { "Coding Plan".to_string() } else { usage.plan },
        "source": "api",
        "status": if windows.is_empty() { "unavailable" } else { "ok" },
        "updatedAt": usage.updated_at.unwrap_or_else(|| updated_at.to_string()),
        "windows": windows,
        "region": creds.region
    }))
}

fn with_product(mut window: Value, product: &str) -> Value {
    window["productId"] = json!(product);
    window
}

fn fetch_agent_plan(
    creds: &SignedCreds,
    ctx: &ProbeContext,
    now: i64,
    updated_at: &str,
) -> Result<Option<Value>, ProbeError> {
    let (response, body) = send_json(ctx, signed_request(VOLCENGINE_AGENT_PLAN_URL, creds, now))?;
    if !response.ok() {
        return Err(http_failure("Volcengine Agent Plan", response.status));
    }
    let (plan, windows) = parse_agent_plan_usage(&body);
    if windows.is_empty() {
        return Ok(None);
    }
    Ok(Some(json!({
        "provider": "volcengine",
        "accountKey": agent_account_key(creds),
        "accountLabel": if plan.is_empty() { "Agent Plan".to_string() } else { format!("Agent Plan {plan}") },
        "source": "api",
        "status": "ok",
        "updatedAt": updated_at,
        "windows": windows.into_iter().map(|w| with_product(w, "agent-plan")).collect::<Vec<_>>(),
        "region": creds.region
    })))
}

fn agent_failure_row(creds_key: &str, region: &str, status: &str, updated_at: &str) -> Value {
    json!({
        "provider": "volcengine", "accountKey": creds_key, "accountLabel": "Agent Plan", "source": "api",
        "status": if status == "timeout" || status.is_empty() { "unavailable" } else { status },
        "updatedAt": updated_at, "windows": [], "region": region
    })
}

fn probe_ark_model(api_key: &str, ctx: &ProbeContext, model: &str, now: i64) -> Result<(u16, Vec<Value>), ProbeError> {
    let body = json!({ "model": model, "max_tokens": 1, "messages": [{ "role": "user", "content": "hi" }] });
    let request = Request::post(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL)
        .header("Accept", "application/json")
        .header("Authorization", format!("Bearer {api_key}"))
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(&body).unwrap_or_default());
    let (response, body) = send_json(ctx, request)?;
    Ok((response.status, parse_ark_usage(&response, &body, now)))
}

fn confirm_exhausted(
    api_key: &str,
    ctx: &ProbeContext,
    model: &str,
    now: i64,
    initial: Vec<Value>,
) -> Result<Vec<Value>, ProbeError> {
    match probe_ark_model(api_key, ctx, model, now) {
        Err(e) if e.is_abort() => Err(e),
        Err(_) => Ok(initial),
        Ok((429, windows)) => Ok(if windows.is_empty() { initial } else { windows }),
        Ok((status, windows)) if is_ambiguous_exhausted(status, &windows) => Ok(Vec::new()),
        Ok((_, windows)) => Ok(windows),
    }
}

fn fetch_ark_limits(
    api_key: &str,
    region: &str,
    ctx: &ProbeContext,
    now: i64,
    updated_at: &str,
) -> Result<Value, ProbeError> {
    if api_key.is_empty() {
        return Err(ProbeError::unavailable("Volcengine Ark API key is not configured"));
    }
    let mut last_error = None;
    for model in VOLCENGINE_ARK_PROBE_MODELS {
        let (status, windows) = probe_ark_model(api_key, ctx, model, now)?;
        if status == 403 || status == 404 {
            last_error = Some(ProbeError::unavailable(format!("Volcengine Ark probe model returned {status}")));
            continue;
        }
        if status != 200 && status != 429 {
            let s = if status == 401 { "unauthorized" } else { "unavailable" };
            return Err(ProbeError {
                status: s.into(),
                message: format!("Volcengine Ark returned {status}"),
                ..Default::default()
            });
        }
        let windows = if is_ambiguous_exhausted(status, &windows) {
            confirm_exhausted(api_key, ctx, model, now, windows)?
        } else {
            windows
        };
        let windows: Vec<Value> = windows.into_iter().map(|w| with_product(w, "ark")).collect();
        return Ok(json!({
            "provider": "volcengine",
            "accountKey": hash_key(&["volcengine", api_key, region]),
            "accountLabel": "Ark API",
            "source": "api",
            "status": if windows.is_empty() { "unavailable" } else { "ok" },
            "updatedAt": updated_at,
            "windows": windows,
            "region": region
        }));
    }
    Err(last_error.unwrap_or_else(|| ProbeError::unavailable("Volcengine Ark probe models failed")))
}

fn error_status(e: &ProbeError) -> String {
    let s = e.attempt_status();
    if s == "timeout" { "unavailable".into() } else { s }
}

/// `fetchVolcengineLimits`.
pub fn fetch_volcengine_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    now: i64,
    arkcli: &ArkcliRunner,
) -> Result<Vec<Value>, ProbeError> {
    let updated_at = iso_from_ms(now);
    let saved = ctx.slot.as_ref().is_some_and(|s| s.values.is_some());
    let lane = options.text("volcengineLane");
    let source = if saved {
        "api".to_string()
    } else if lane.is_empty() {
        "auto".into()
    } else {
        lane
    };
    let input = CredInput::from_settings(&options.settings);
    let credentials = if source == "cli" { None } else { volcengine_credentials(&ctx.env, &input) };
    let status_row = |status: &str, region: Option<&str>| {
        let mut row = json!({ "provider": "volcengine", "source": "api", "status": status, "updatedAt": updated_at, "windows": [] });
        if let Some(r) = region {
            row["region"] = json!(r);
        }
        row
    };
    let Some(credentials) = credentials else {
        let explicit = options.settings.iter().any(|(k, v)| {
            let k = k.to_lowercase();
            k.find("volcengine").is_some_and(|i| k[i..].contains("key") || k[i..].contains("secret"))
                && !clean_secret_value(Some(v)).is_empty()
        }) || ctx.env.iter().any(|(k, v)| {
            ["VOLCENGINE_", "VOLC_", "DOUBAO_", "ARK_"]
                .iter()
                .any(|p| k.starts_with(p) && (k[p.len()..].contains("KEY") || k[p.len()..].contains("SECRET")))
                && !clean_secret(v).is_empty()
        });
        let probe = ctx.reason == "probe";
        if source == "api"
            || probe
            || (source != "cli" && explicit)
            || ctx.env.get("TOKEN_MONITOR_VOLCENGINE_ARKCLI").map(String::as_str) == Some("0")
        {
            return Ok(vec![status_row("notConfigured", None)]);
        }
        let rows = fetch_arkcli_limits(ctx, &updated_at, options, arkcli)?;
        let scope = options.refresh_scope.as_ref().filter(|s| s.provider == "volcengine");
        let identity = scope.and_then(|s| {
            [
                ("accountKey", &s.account_key),
                ("accountId", &s.account_id),
                ("accountEmail", &s.account_email),
                ("accountName", &s.account_name),
                ("accountLabel", &s.account_label),
            ]
            .into_iter()
            .find(|(_, v)| !v.trim().is_empty())
            .map(|(f, v)| (f, v.trim().to_lowercase()))
        });
        let Some((field, value)) = identity else { return Ok(rows) };
        let selected: Vec<Value> = rows.into_iter().filter(|r| text(r.get(field)).to_lowercase() == value).collect();
        if selected.is_empty() {
            return Ok(vec![
                json!({ "provider": "volcengine", "source": "cli", "status": "unavailable", "updatedAt": updated_at, "windows": [] }),
            ]);
        }
        return Ok(selected);
    };

    let region = credentials.region().to_string();
    let api_key = credentials.api_key().to_string();
    let ark_fallback = || fetch_ark_limits(&api_key, &region, ctx, now, &updated_at);
    let catch = |result: Result<Vec<Value>, ProbeError>| -> Result<Vec<Value>, ProbeError> {
        match result {
            Ok(rows) => Ok(rows),
            Err(e) if e.is_abort() => Err(e),
            Err(e) => Ok(vec![status_row(&error_status(&e), Some(&region))]),
        }
    };
    let Some(coding_creds) = signed(&credentials) else { return catch(ark_fallback().map(|r| vec![r])) };

    let agent = volcengine_agent_credentials(&ctx.env, &input);
    let (coding, agent_result) = std::thread::scope(|scope| {
        let agent_job = match &agent {
            Some(AgentCreds::Usable { creds, .. }) => {
                let creds = creds.clone();
                let updated_at = updated_at.clone();
                Some(scope.spawn(move || fetch_agent_plan(&creds, ctx, now, &updated_at)))
            }
            _ => None,
        };
        let coding = fetch_coding_plan(&coding_creds, ctx, now, &updated_at);
        let agent_result =
            agent_job.map(|j| j.join().unwrap_or_else(|_| Err(ProbeError::unavailable("agent worker panicked"))));
        (coding, agent_result)
    });
    if let Err(e) = &coding
        && e.is_abort()
    {
        return Err(e.clone());
    }
    if let Some(Err(e)) = &agent_result
        && e.is_abort()
    {
        return Err(e.clone());
    }
    let agent_row: Option<Value> = match (&agent, agent_result) {
        (Some(AgentCreds::Unusable { region }), _) => Some(agent_failure_row(
            &hash_key(&["volcengine", "", region, "agent-plan"]),
            region,
            "unauthorized",
            &updated_at,
        )),
        (Some(AgentCreds::Usable { .. }), Some(Ok(row))) => row,
        (Some(AgentCreds::Usable { creds, explicit }), Some(Err(e))) => {
            let unseen = matches!(e.http_status, Some(401) | Some(403) | Some(404));
            (*explicit || !unseen)
                .then(|| agent_failure_row(&agent_account_key(creds), &creds.region, &e.attempt_status(), &updated_at))
        }
        _ => None,
    };
    let coding_row = coding.as_ref().ok().filter(|r| r["windows"].as_array().is_some_and(|w| !w.is_empty())).cloned();
    if let Some(coding_row) = coding_row {
        let mut rows = vec![coding_row];
        rows.extend(agent_row);
        return Ok(rows);
    }
    if let Some(agent_row) = agent_row {
        if coding.is_err() && !api_key.is_empty() {
            match ark_fallback() {
                Ok(ark) => return Ok(vec![ark, agent_row]),
                Err(e) if e.is_abort() => return Err(e),
                Err(e) => ctx.note_failure(&e, "api", ""),
            }
        }
        let coding_key = hash_key(&["volcengine", &coding_creds.access_key_id, &coding_creds.region]);
        let previous =
            options.previous_limits.iter().any(|r| r.provider == "volcengine" && r.account_key == coding_key);
        if previous {
            let status = match &coding {
                Err(e) => {
                    ctx.note_failure(e, "api", "");
                    let s = e.attempt_status();
                    if s.is_empty() { "unavailable".to_string() } else { s }
                }
                Ok(_) => "unavailable".into(),
            };
            let mut failure = status_row(&status, Some(&region));
            failure["accountKey"] = json!(coding_key);
            failure["accountLabel"] = json!("Coding Plan");
            return Ok(vec![failure, agent_row]);
        }
        return Ok(vec![agent_row]);
    }
    match coding {
        Err(e) => {
            if api_key.is_empty() {
                return Ok(vec![status_row(&error_status(&e), Some(&region))]);
            }
            catch(ark_fallback().map(|r| vec![r]))
        }
        Ok(row) => Ok(vec![row]),
    }
}

// ---------------------------------------------------------------------------
// arkcli lane
// ---------------------------------------------------------------------------

fn probe_error(status: &str) -> ProbeError {
    ProbeError { status: status.into(), message: "arkcli quota probe failed".into(), ..Default::default() }
}

/// `arkcliExitError`: a login-required exit reads as not configured.
fn arkcli_exit_error(stderr: &str) -> ProbeError {
    let mut message = stderr.trim().to_string();
    if let Ok(parsed) = serde_json::from_str::<Value>(&message) {
        message = parsed.pointer("/error/message").and_then(Value::as_str).unwrap_or("").to_string();
    }
    let lower = message.to_lowercase();
    let mut rest = lower.as_str();
    if let Some(r) = rest.strip_prefix("error:") {
        rest = r.trim_start();
    }
    let squash = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
    let phrase_match = |phrase: &str| {
        // Phrases allow `\s*` after colons; compare on a whitespace-squashed copy.
        let candidate = squash(&rest.replace(": ", ":").replace(':', ": "));
        let phrase = squash(&phrase.replace(':', ": "));
        candidate.starts_with(&phrase)
            && candidate[phrase.len()..].chars().next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'))
    };
    let login = [
        "not configured",
        "not logged in",
        "not authenticated",
        "authentication required",
        "login required",
        "please log in",
        "please login",
        "usage plan:ark:api error:authfailure",
    ]
    .iter()
    .any(|p| phrase_match(p));
    probe_error(if login { "notConfigured" } else { "unavailable" })
}

/// `resolveArkcliCommand`: prefer the npm package's native binary.
pub fn resolve_arkcli_command(env: &Env) -> String {
    let command =
        env.get("TOKEN_MONITOR_ARKCLI_COMMAND").filter(|c| !c.is_empty()).cloned().unwrap_or_else(|| "arkcli".into());
    let windows = cfg!(windows);
    let suffixes: &[&str] = if windows { &["", ".exe", ".cmd"] } else { &[""] };
    let paths: Vec<PathBuf> = if command.contains('/') || command.contains('\\') {
        vec![PathBuf::from(&command)]
    } else {
        let delimiter = if windows { ';' } else { ':' };
        let mut dirs: Vec<String> = env_value(env, "PATH")
            .unwrap_or("")
            .split(delimiter)
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .collect();
        if windows {
            for (var, rel) in
                [("APPDATA", "npm"), ("LOCALAPPDATA", "npm"), ("LOCALAPPDATA", "pnpm"), ("USERPROFILE", ".npm-global")]
            {
                if let Some(base) = env_value(env, var).filter(|v| !v.is_empty()) {
                    dirs.push(Path::new(base).join(rel).display().to_string());
                }
            }
        } else {
            dirs.extend(["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/bin"].map(str::to_string));
            if let Some(home) = env.get("HOME").filter(|h| !h.is_empty()) {
                for rel in [".npm-global/bin", ".bun/bin", ".local/bin"] {
                    dirs.push(Path::new(home).join(rel).display().to_string());
                }
            }
        }
        unique_strings(dirs)
            .into_iter()
            .flat_map(|dir| suffixes.iter().map(|s| Path::new(&dir).join(format!("{command}{s}"))).collect::<Vec<_>>())
            .collect()
    };
    let target_platform = if cfg!(target_os = "macos") {
        "darwin"
    } else if windows {
        "windows"
    } else {
        "linux"
    };
    let target_arch = if cfg!(target_arch = "x86_64") {
        "amd64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "undefined"
    };
    for candidate in paths {
        let Ok(real) = std::fs::canonicalize(&candidate) else { continue };
        let mut roots: Vec<PathBuf> = Vec::new();
        if let Some(parent) = real.parent().and_then(Path::parent) {
            roots.push(parent.to_path_buf());
        }
        if let Some(dir) = candidate.parent() {
            roots.push(dir.join("node_modules").join("@volcengine").join("ark-cli"));
        }
        roots.dedup();
        for root in roots {
            if root.file_name().and_then(|n| n.to_str()) != Some("ark-cli") {
                continue;
            }
            let binary = root
                .join("bin")
                .join(format!("arkcli-{target_platform}-{target_arch}{}", if windows { ".exe" } else { "" }));
            if binary.exists() {
                return binary.display().to_string();
            }
        }
        let lower = real.to_string_lossy().to_lowercase();
        if !(lower.ends_with(".cmd") || lower.ends_with(".bat")) {
            return real.display().to_string();
        }
    }
    command
}

/// `runArkcli`: one shell-free, non-interactive CLI run; raw output never
/// reaches logs or errors.
pub fn run_arkcli(args: &[&str], ctx: &ProbeContext) -> Result<Value, ProbeError> {
    let mut env = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    env.insert("ARKCLI_NO_UPDATE_NOTIFIER".into(), "1".into());
    env.insert("ARKCLI_CALLER_TYPE".into(), "ai_agent".into());
    env.insert("ARKCLI_CALLER_NAME".into(), "token-monitor".into());
    env.insert("ARKCLI_SKILL_NAME".into(), "arkcli-usage".into());
    let command = resolve_arkcli_command(&ctx.env);
    let spec = ProcessSpec {
        command: &command,
        args: args.iter().map(|a| a.to_string()).collect(),
        env,
        cwd: None,
        timeout: Duration::from_millis(10_000),
        max_output: 1024 * 1024,
    };
    let output = match run_process(&spec, &ctx.cancel) {
        Ok(o) => o,
        Err(e) if e.is_abort() => return Err(e),
        Err(e) if e.code == "ENOENT" => return Err(probe_error("notConfigured")),
        Err(_) => return Err(probe_error("unavailable")),
    };
    if !output.success() {
        let stderr: String = output.stderr.chars().take(16 * 1024).collect();
        return Err(arkcli_exit_error(&stderr));
    }
    serde_json::from_str(&output.stdout).map_err(|_| probe_error("unavailable"))
}

const PERSONAL_PLANS: [(&str, &str); 2] = [("agent-plan", "Agent Plan"), ("coding-plan", "Coding Plan")];

fn arkcli_account_key(viewer: &Value, product: &str) -> String {
    let t = |k: &str| match viewer.get(k) {
        Some(v) if tm_core::limits::model::truthy(v) => text(Some(v)),
        _ => String::new(),
    };
    hash_key(&["volcengine", "arkcli", &t("account_id"), &t("user_id"), &t("region"), product])
}

fn finite_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `parseArkcliPlan`: `Ok(None)` for an unsubscribed product.
pub fn parse_arkcli_plan(viewer: &Value, item: &Value, updated_at: &str) -> Result<Option<Value>, ProbeError> {
    let product = item.get("product").and_then(Value::as_str).unwrap_or("");
    let error = item.get("error").is_some_and(tm_core::limits::model::truthy);
    let Some(subscribed) = item.get("subscribed").and_then(Value::as_bool).filter(|_| !error) else {
        return Err(probe_error("unavailable"));
    };
    if !subscribed {
        return Ok(None);
    }
    let Some(periods) = item.get("periods").and_then(Value::as_array) else { return Err(probe_error("unavailable")) };
    let mut windows = Vec::new();
    for (label, kind, title, minutes) in [
        ("5h", "session", "5-hour", 300.0),
        ("daily", "daily", "Daily", 1440.0),
        ("weekly", "weekly", "Weekly", 10080.0),
        ("monthly", "billing", "Monthly", 43200.0),
    ] {
        let Some(period) = periods.iter().find(|p| {
            let l = p.get("label").and_then(Value::as_str);
            l == Some(label) || (label == "5h" && l == Some("session"))
        }) else {
            continue;
        };
        let reset = period.get("reset_at").and_then(Value::as_str).and_then(parse_iso_ms).map(iso_from_ms);
        let mut window =
            json!({ "kind": kind, "label": title, "windowMinutes": minutes, "resetsAt": reset, "showMeter": true });
        let total = period.get("total");
        let used_raw = period.get("used");
        let percent = period.get("percent");
        if total.is_none() && used_raw.is_none() {
            let Some(p) = finite_number(percent).filter(|p| *p >= 0.0) else { return Err(probe_error("unavailable")) };
            let used_percent = p.min(100.0);
            window["usedPercent"] = json!(used_percent);
            window["remainingPercent"] = json!(100.0 - used_percent);
            windows.push(window);
            continue;
        }
        let used = if used_raw.is_none()
            && percent.and_then(Value::as_f64) == Some(0.0)
            && percent.is_some_and(Value::is_number)
        {
            Some(0.0)
        } else {
            finite_number(used_raw)
        };
        let Some(total) = finite_number(total).filter(|t| *t >= 0.0) else { return Err(probe_error("unavailable")) };
        if total == 0.0 {
            continue;
        }
        let Some(used) = used.filter(|u| *u >= 0.0) else { return Err(probe_error("unavailable")) };
        window["used"] = json!(used);
        window["limit"] = json!(total);
        window["remaining"] = json!((total - used).max(0.0));
        window["usedPercent"] = json!((used / total * 100.0).min(100.0));
        windows.push(window);
    }
    if windows.is_empty() {
        return Err(probe_error("unavailable"));
    }
    let label = PERSONAL_PLANS.iter().find(|(p, _)| *p == product).map(|(_, l)| *l);
    let mut row = json!({
        "provider": "volcengine", "source": "cli", "status": "ok", "updatedAt": updated_at,
        "accountKey": arkcli_account_key(viewer, product),
        "planLabel": item.get("tier").and_then(Value::as_str).unwrap_or(""),
        "region": viewer.get("region").cloned().unwrap_or(Value::Null),
        "windows": windows.into_iter().map(|w| with_product(w, product)).collect::<Vec<_>>()
    });
    if let Some(label) = label {
        row["accountLabel"] = json!(label);
    }
    Ok(Some(row))
}

/// `fetchArkcliLimits`.
fn fetch_arkcli_limits(
    ctx: &ProbeContext,
    updated_at: &str,
    options: &ProbeOptions,
    run: &ArkcliRunner,
) -> Result<Vec<Value>, ProbeError> {
    let status = |value: &str, identity: Option<(&str, &str, &Value)>| {
        let mut row = json!({ "provider": "volcengine", "source": "cli", "status": value, "updatedAt": updated_at, "windows": [] });
        if let Some((key, label, region)) = identity {
            row["accountKey"] = json!(key);
            row["accountLabel"] = json!(label);
            row["region"] = region.clone();
        }
        row
    };
    let body = match run(&["usage", "plan", "--format", "json"], ctx) {
        Ok(b) => b,
        Err(e) if e.is_abort() || ctx.cancel.is_cancelled() => return Err(ProbeError::aborted("cancelled")),
        Err(e) => {
            return Ok(vec![status(if e.status == "notConfigured" { "notConfigured" } else { "unavailable" }, None)]);
        }
    };
    ctx.cancel.check()?;
    let viewer = body.get("viewer").cloned().unwrap_or(Value::Null);
    if viewer.get("auth_method").and_then(Value::as_str) == Some("none") {
        return Ok(vec![status("notConfigured", None)]);
    }
    let items = body.get("items").and_then(Value::as_array);
    let has_account = viewer.get("account_id").is_some_and(tm_core::limits::model::truthy);
    let Some(items) = items.filter(|items| {
        has_account && items.iter().all(|i| i.get("product").and_then(Value::as_str).is_some_and(|p| !p.is_empty()))
    }) else {
        return Ok(vec![status("unavailable", None)]);
    };
    let previous: Vec<_> = options.previous_limits.iter().filter(|r| r.provider == "volcengine").collect();
    let previous_cli: Vec<&str> = previous
        .iter()
        .filter(|r| r.source == "cli" && !r.account_key.is_empty())
        .map(|r| r.account_key.as_str())
        .collect();
    let region = viewer.get("region").cloned().unwrap_or(Value::Null);
    let (mut rows, mut failures, mut removals) = (Vec::new(), Vec::new(), Vec::new());
    for (product, label) in PERSONAL_PLANS {
        let key = arkcli_account_key(&viewer, product);
        let item = items.iter().find(|i| i.get("product").and_then(Value::as_str) == Some(product));
        let parsed = match item {
            Some(item) => parse_arkcli_plan(&viewer, item, updated_at),
            None => Ok(None),
        };
        match parsed {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => {
                if previous_cli.contains(&key.as_str()) {
                    removals.push(json!({ "provider": "volcengine", "accountKey": key, "removed": true }));
                }
            }
            Err(_) => failures.push(status("unavailable", Some((&key, label, &region)))),
        }
    }
    if !rows.is_empty() || !failures.is_empty() || !removals.is_empty() {
        rows.extend(failures);
        rows.extend(removals);
        return Ok(rows);
    }
    let any_previous = previous.iter().any(|r| !r.account_key.is_empty());
    Ok(vec![status(if any_previous { "unavailable" } else { "notConfigured" }, None)])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::FixtureTransport;
    use std::sync::Arc;
    use tm_core::limits::{LimitProvider, normalize_limit_provider};

    const NOW: i64 = 1_783_296_000_000; // 2026-07-06T00:00:00Z

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    fn opts(pairs: &[(&str, &str)]) -> ProbeOptions {
        let mut o = ProbeOptions::default();
        for (k, v) in pairs {
            o.settings.insert(k.to_string(), json!(v));
        }
        o
    }

    fn no_cli(_: &[&str], _: &ProbeContext) -> Result<Value, ProbeError> {
        panic!("must not invoke arkcli")
    }

    fn run(o: &ProbeOptions, e: Env, fixtures: &Arc<FixtureTransport>) -> Vec<LimitProvider> {
        let ctx = ProbeContext::for_test(e, fixtures.clone());
        fetch_volcengine_limits(o, &ctx, NOW, &no_cli)
            .unwrap()
            .iter()
            .map(|r| normalize_limit_provider(r).unwrap())
            .collect()
    }

    fn run_cli(o: &ProbeOptions, body: Result<Value, ProbeError>) -> Vec<Value> {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let runner = move |args: &[&str], _: &ProbeContext| {
            assert_eq!(args, ["usage", "plan", "--format", "json"]);
            body.clone()
        };
        fetch_volcengine_limits(o, &ctx, NOW, &runner).unwrap()
    }

    fn coding_body(extra: Value) -> Value {
        let mut result = json!({ "Status": "Active", "UpdateTimestamp": 1_783_296_000,
            "QuotaUsage": [{ "Level": "session", "Percent": 10, "ResetTimestamp": 1_783_314_000 }] });
        if let (Some(r), Some(e)) = (result.as_object_mut(), extra.as_object()) {
            r.extend(e.clone());
        }
        json!({ "Result": result })
    }

    fn status_resp(code: u16) -> Result<Response, ProbeError> {
        Ok(Response::new(code, vec![], b"{}".to_vec()))
    }

    fn ark_resp(
        code: u16,
        remaining: &str,
        limit: &str,
        reset: Option<&str>,
        body: &str,
    ) -> Result<Response, ProbeError> {
        let mut headers = vec![
            ("x-ratelimit-remaining-requests".to_string(), remaining.to_string()),
            ("x-ratelimit-limit-requests".to_string(), limit.to_string()),
        ];
        if let Some(r) = reset {
            headers.push(("x-ratelimit-reset-requests".into(), r.into()));
        }
        Ok(Response::new(code, headers, body.as_bytes().to_vec()))
    }

    #[test]
    fn credentials_resolution() {
        let signed = |a: &str, s: &str, r: &str| Creds::Signed {
            access_key_id: a.into(),
            secret_access_key: s.into(),
            api_key: String::new(),
            region: r.into(),
        };
        assert_eq!(
            volcengine_credentials(
                &env(&[
                    ("VOLCENGINE_ACCESS_KEY_ID", "  \"AKLT-env\"  "),
                    ("VOLCENGINE_SECRET_ACCESS_KEY", "sk"),
                    ("VOLCENGINE_REGION", "cn-shanghai")
                ]),
                &CredInput::default()
            ),
            Some(signed("AKLT-env", "sk", "cn-shanghai"))
        );
        let input = CredInput {
            access_key_id: "AKLT-settings".into(),
            secret_access_key: "settings-sk".into(),
            ..Default::default()
        };
        assert_eq!(
            volcengine_credentials(&Env::new(), &input),
            Some(signed("AKLT-settings", "settings-sk", "cn-beijing"))
        );
        let ark = |k: &str| Some(Creds::Ark { api_key: k.into(), region: "cn-beijing".into() });
        assert_eq!(volcengine_credentials(&env(&[("ARK_API_KEY", "ark-env")]), &CredInput::default()), ark("ark-env"));
        assert_eq!(
            volcengine_credentials(&env(&[("VOLCENGINE_ACCESS_KEY_ID", "ark-env")]), &CredInput::default()),
            ark("ark-env")
        );
        let input = CredInput { access_key_id: "ark-settings".into(), ..Default::default() };
        assert_eq!(
            volcengine_credentials(&env(&[("VOLCENGINE_SECRET_ACCESS_KEY", "env-sk")]), &input),
            ark("ark-settings")
        );
        assert_eq!(
            volcengine_credentials(&env(&[("VOLCENGINE_ACCESS_KEY_ID", "AKLT-env")]), &CredInput::default()),
            None
        );
    }

    #[test]
    fn parses_coding_and_agent_plans() {
        let usage = parse_coding_plan_usage(
            &json!({ "Result": { "Status": "Active", "UpdateTimestamp": 1_783_296_000, "QuotaUsage": [
            { "Level": "session", "Percent": 17, "ResetTimestamp": 1_783_314_000 },
            { "Level": "weekly", "Percent": 22, "ResetTimestamp": 1_783_900_800 },
            { "Level": "monthly", "Percent": 31, "ResetTimestamp": 1_785_542_400 } ] } }),
        );
        assert_eq!((usage.status.as_str(), usage.plan.as_str()), ("Active", ""));
        assert_eq!(usage.updated_at.as_deref(), Some("2026-07-06T00:00:00.000Z"));
        let k: Vec<(&str, &str, f64)> = usage
            .windows
            .iter()
            .map(|w| (w["kind"].as_str().unwrap(), w["label"].as_str().unwrap(), w["usedPercent"].as_f64().unwrap()))
            .collect();
        assert_eq!(k, [("session", "5-hour", 17.0), ("weekly", "Weekly", 22.0), ("billing", "Monthly", 31.0)]);

        let (plan, w) = parse_agent_plan_usage(&json!({ "Result": { "PlanType": "medium",
            "AFPFiveHour": { "Quota": 10000, "Used": 0, "ResetTime": -1 },
            "AFPWeekly": { "Quota": 35000, "Used": 11239.7161, "ResetTime": 1788105600000_i64 },
            "AFPMonthly": { "Quota": 100000, "Used": 11239.7161, "ResetTime": 1790438399000_i64 },
            "AFPDaily": { "Quota": 50000, "Used": 0, "ResetTime": 1787932800000_i64 } } }));
        assert_eq!(plan, "Medium");
        assert_eq!(
            w.iter().map(|w| w["kind"].as_str().unwrap()).collect::<Vec<_>>(),
            ["session", "daily", "weekly", "billing"]
        );
        assert_eq!(w[0]["resetsAt"], Value::Null);
        assert_eq!(w[1]["resetsAt"], "2026-08-28T16:00:00.000Z");
        assert!((w[2]["usedPercent"].as_f64().unwrap() - 32.11347457142857).abs() < 1e-12);
        assert_eq!(w[3]["resetsAt"], "2026-09-26T15:59:59.000Z");
        let (_, w) = parse_agent_plan_usage(&json!({ "Result": { "PlanType": "Lite",
            "AFPFiveHour": { "Quota": 100, "Used": 10 }, "AFPDaily": { "Quota": 0 }, "AFPWeekly": { "Quota": -1 } } }));
        assert_eq!(w.len(), 1);
        assert_eq!(display_plan_text(Some(&json!("PLAN_TIER_ai_pro-max"))), "AI Pro Max");
    }

    #[test]
    fn signature_is_pinned() {
        let headers = sign_volcengine_request(VOLCENGINE_CODING_PLAN_URL, "POST", "", "ak", "sk", "cn-beijing", NOW);
        let get = |n: &str| headers.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone()).unwrap();
        assert_eq!(get("X-Date"), "20260706T000000Z");
        assert_eq!(get("X-Content-Sha256"), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert!(!headers.iter().any(|(k, _)| k.eq_ignore_ascii_case("host")));
        assert_eq!(
            get("Authorization"),
            "HMAC-SHA256 Credential=ak/20260706/cn-beijing/ark/request, SignedHeaders=content-type;host;x-content-sha256;x-date, Signature=68ffeb3bf30b0dc6b2bf535890a9dea4390245346b12a8035b940b83043cf7c0"
        );
    }

    #[test]
    fn signed_coding_and_agent_rows() {
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(VOLCENGINE_CODING_PLAN_URL, 200, &coding_body(json!({ "PlanName": "ark pro" })));
        fixtures.respond(VOLCENGINE_AGENT_PLAN_URL, status_resp(404));
        let rows = run(
            &opts(&[("volcengineAccessKeyId", "AKLT-test"), ("volcengineSecretAccessKey", "sk")]),
            Env::new(),
            &fixtures,
        );
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].status.as_str(), rows[0].account_label.as_str()), ("ok", "Ark Pro"));
        let reqs = fixtures.requests.lock().unwrap();
        let coding = reqs.iter().find(|r| r.url == VOLCENGINE_CODING_PLAN_URL).unwrap();
        assert_eq!(coding.method, reqwest::Method::POST);
        assert!(
            coding
                .headers
                .iter()
                .any(|(k, v)| k == "Authorization" && v.starts_with("HMAC-SHA256 Credential=AKLT-test/"))
        );
        drop(reqs);

        let fixtures = FixtureTransport::new();
        fixtures.respond_json(VOLCENGINE_CODING_PLAN_URL, 200, &coding_body(json!({})));
        fixtures.respond_json(
            VOLCENGINE_AGENT_PLAN_URL,
            200,
            &json!({ "Result": { "PlanType": "Medium", "AFPFiveHour": { "Quota": 200, "Used": 50 } } }),
        );
        let rows = run(
            &opts(&[("volcengineAccessKeyId", "AKLT-test"), ("volcengineSecretAccessKey", "sk")]),
            Env::new(),
            &fixtures,
        );
        assert_eq!(
            rows.iter().map(|r| r.account_label.as_str()).collect::<Vec<_>>(),
            ["Coding Plan", "Agent Plan Medium"]
        );
        assert_ne!(rows[0].account_key, rows[1].account_key);

        // Explicit agent credentials surface their failure; inherited 401 stays silent; 429 keeps a row.
        let both = opts(&[
            ("volcengineAccessKeyId", "AKLT-coding"),
            ("volcengineSecretAccessKey", "sk"),
            ("volcengineAgentAccessKeyId", "AKLT-agent"),
            ("volcengineAgentSecretAccessKey", "agent-sk"),
        ]);
        let inherited = opts(&[("volcengineAccessKeyId", "AKLT-test"), ("volcengineSecretAccessKey", "sk")]);
        for (o, code, expect) in [
            (&both, 401, Some("unauthorized")),
            (&inherited, 401, None),
            (&inherited, 429, Some("sourceRateLimited")),
            (&inherited, 404, None),
        ] {
            let fixtures = FixtureTransport::new();
            fixtures.respond_json(VOLCENGINE_CODING_PLAN_URL, 200, &coding_body(json!({})));
            fixtures.respond(VOLCENGINE_AGENT_PLAN_URL, status_resp(code));
            let rows = run(o, Env::new(), &fixtures);
            assert_eq!(rows.get(1).map(|r| r.status.as_str()), expect, "{code}");
        }

        // An override that cannot sign is refused without a request.
        let fixtures = FixtureTransport::new();
        fixtures.respond_json(VOLCENGINE_CODING_PLAN_URL, 200, &coding_body(json!({})));
        let rows = run(
            &opts(&[
                ("volcengineAccessKeyId", "AKLT-coding"),
                ("volcengineSecretAccessKey", "sk"),
                ("volcengineAgentAccessKeyId", "ark-not-an-access-key"),
                ("volcengineAgentSecretAccessKey", "agent-sk"),
            ]),
            Env::new(),
            &fixtures,
        );
        assert_eq!((rows[1].account_label.as_str(), rows[1].status.as_str()), ("Agent Plan", "unauthorized"));
        assert!(!fixtures.requests.lock().unwrap().iter().any(|r| r.url == VOLCENGINE_AGENT_PLAN_URL));
    }

    #[test]
    fn slot_snapshot_reads_arkcli_once_and_slots_via_api() {
        let provider = VolcengineLimits::with_arkcli(Box::new(|_, _| {
            Err(ProbeError::not_configured("no arkcli").with_code("ENOENT"))
        }));
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let seen = std::sync::Mutex::new(Vec::new());
        let collect = |o: &ProbeOptions, _: &ProbeContext| {
            seen.lock().unwrap().push(o.text("volcengineLane"));
            Ok(vec![
                json!({ "provider": "volcengine", "source": "api", "accountKey": "slot", "status": "ok", "windows": [] }),
            ])
        };
        // No saved slots: the generic fetcher answers alone.
        let rows = provider.fetch_account_slot_snapshot(&ProbeOptions::default(), &ctx, &collect).unwrap().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(seen.lock().unwrap().as_slice(), [""]);
        let mut o = ProbeOptions::default();
        o.settings.insert("volcengineAccountSlots".into(), json!([{ "id": "s1" }]));
        let rows = provider.fetch_account_slot_snapshot(&o, &ctx, &collect).unwrap().unwrap();
        assert_eq!(seen.lock().unwrap().last().map(String::as_str), Some("api"));
        assert!(rows.iter().all(|r| r["source"] == "cli" || r["source"] == "api"));
        assert_eq!(rows.last().unwrap()["accountKey"], "slot");
    }

    #[test]
    fn ark_probe_lane() {
        let fixtures = FixtureTransport::new();
        fixtures.respond(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL, status_resp(404));
        fixtures.respond(
            VOLCENGINE_ARK_CHAT_COMPLETIONS_URL,
            ark_resp(200, "7", "10", Some("2h"), "{\"usage\":{\"total_tokens\":1}}"),
        );
        let rows = run(&opts(&[("volcengineApiKey", "ark-test")]), Env::new(), &fixtures);
        let w = &rows[0].windows[0];
        assert_eq!(
            (rows[0].status.as_str(), rows[0].account_label.as_str(), w.label.as_str()),
            ("ok", "Ark API", "Requests")
        );
        assert_eq!((w.used, w.limit, w.remaining, w.used_percent), (Some(3.0), Some(10.0), Some(7.0), Some(30.0)));
        assert_eq!(w.resets_at.as_deref(), Some("2026-07-06T02:00:00.000Z"));
        let models: Vec<String> = fixtures
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| {
                serde_json::from_slice::<Value>(r.body.as_ref().unwrap()).unwrap()["model"]
                    .as_str()
                    .unwrap()
                    .to_string()
            })
            .collect();
        assert_eq!(models, ["ark-code-latest", "doubao-seed-2.1-lite"]);

        let fixtures = FixtureTransport::new();
        fixtures.respond(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL, ark_resp(200, "0", "1000", Some("2h"), "{}"));
        let rows = run(&opts(&[("volcengineAccessKeyId", "ark-test")]), Env::new(), &fixtures);
        assert_eq!((rows[0].status.as_str(), rows[0].windows.len()), ("unavailable", 0));
        assert_eq!(fixtures.requests.lock().unwrap().len(), 2);

        let fixtures = FixtureTransport::new();
        fixtures.respond(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL, ark_resp(200, "0", "1000", Some("2h"), "{}"));
        fixtures.respond(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL, ark_resp(429, "0", "1000", Some("2h"), "{}"));
        let rows = run(&opts(&[("volcengineAccessKeyId", "ark-test")]), Env::new(), &fixtures);
        assert_eq!((rows[0].status.as_str(), rows[0].windows[0].used_percent), ("ok", Some(100.0)));

        // Signed Coding Plan failure falls back to the Ark key after both OpenAPI actions.
        let fixtures = FixtureTransport::new();
        fixtures.respond(VOLCENGINE_CODING_PLAN_URL, status_resp(500));
        fixtures.respond(VOLCENGINE_AGENT_PLAN_URL, status_resp(500));
        fixtures.respond(VOLCENGINE_ARK_CHAT_COMPLETIONS_URL, ark_resp(200, "8", "10", None, "{}"));
        let rows = run(
            &opts(&[("volcengineAccessKeyId", "AKLT-test"), ("volcengineSecretAccessKey", "sk")]),
            env(&[("ARK_API_KEY", "ark-env")]),
            &fixtures,
        );
        assert_eq!((rows[0].status.as_str(), rows[0].account_label.as_str()), ("ok", "Ark API"));
        let reqs = fixtures.requests.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert_eq!(reqs.last().unwrap().url, VOLCENGINE_ARK_CHAT_COMPLETIONS_URL);
    }

    fn usage_response(items: Vec<Value>) -> Value {
        json!({ "viewer": { "auth_method": "sso", "account_id": "account", "user_id": "user", "region": "cn-beijing" }, "items": items })
    }

    fn agent_plan() -> Value {
        json!({ "product": "agent-plan", "subscribed": true, "tier": "medium", "periods": [
            { "label": "5h", "used": 25, "total": 100, "reset_at": "2026-09-10T16:00:00+08:00" },
            { "label": "weekly", "used": 0, "total": 500 },
            { "label": "monthly", "used": 600, "total": 500 } ] })
    }

    fn coding_plan() -> Value {
        json!({ "product": "coding-plan", "edition": "personal", "subscribed": true, "periods": [
            { "label": "session", "percent": 0, "reset_at": "2026-09-10T16:00:00+08:00" },
            { "label": "weekly", "percent": 12.5 },
            { "label": "monthly", "percent": 24.6787843, "reset_at": "2026-10-09T23:59:59+08:00" } ] })
    }

    #[test]
    fn arkcli_lane() {
        let rows = run_cli(&ProbeOptions::default(), Ok(usage_response(vec![agent_plan()])));
        let p = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((p.source.as_str(), p.status.as_str(), p.account_label.as_str()), ("cli", "ok", "Agent Plan"));
        assert_eq!(p.windows[0].remaining, Some(75.0));
        assert_eq!(p.windows[0].resets_at.as_deref(), Some("2026-09-10T08:00:00.000Z"));
        assert_eq!(p.windows[2].remaining, Some(0.0));
        assert!(!serde_json::to_string(&rows).unwrap().contains("account_id"));

        let mut body = usage_response(vec![agent_plan()]);
        body["viewer"]["auth_method"] = json!("none");
        assert_eq!(run_cli(&ProbeOptions::default(), Ok(body))[0]["status"], "notConfigured");
        assert_eq!(run_cli(&ProbeOptions::default(), Err(probe_error("notConfigured")))[0]["status"], "notConfigured");

        // Incomplete explicit account and opt-out never run the CLI.
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let rows =
            fetch_volcengine_limits(&opts(&[("volcengineAccessKeyId", "AKLT-test")]), &ctx, NOW, &no_cli).unwrap();
        assert_eq!(rows[0]["status"], "notConfigured");
        let ctx = ProbeContext::for_test(env(&[("TOKEN_MONITOR_VOLCENGINE_ARKCLI", "0")]), FixtureTransport::new());
        let rows = fetch_volcengine_limits(&ProbeOptions::default(), &ctx, NOW, &no_cli).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["source"].as_str()), (Some("notConfigured"), Some("api")));

        for variant in ["none", "error", "null-used", "bad-total", "empty", "unknown", "zero"] {
            let mut body = usage_response(vec![agent_plan()]);
            let item = &mut body["items"][0];
            match variant {
                "none" => item["subscribed"] = json!(false),
                "error" => item["error"] = json!("sensitive upstream response"),
                "null-used" => item["periods"][0]["used"] = Value::Null,
                "bad-total" => item["periods"][0]["total"] = json!("100"),
                "empty" => item["periods"] = json!([]),
                "unknown" => item["periods"] = json!([{ "label": "unsupported", "used": 1, "total": 10 }]),
                _ => item["periods"] = json!([{ "label": "5h", "used": 0, "total": 0 }]),
            }
            let rows = run_cli(&ProbeOptions::default(), Ok(body));
            assert_eq!(rows[0]["status"], if variant == "none" { "notConfigured" } else { "unavailable" }, "{variant}");
            assert!(!serde_json::to_string(&rows).unwrap().contains("sensitive"));
        }

        let rows = run_cli(&ProbeOptions::default(), Ok(usage_response(vec![agent_plan(), coding_plan()])));
        assert_eq!(
            rows.iter().map(|r| r["accountLabel"].as_str().unwrap()).collect::<Vec<_>>(),
            ["Agent Plan", "Coding Plan"]
        );
        let coding = normalize_limit_provider(&rows[1]).unwrap();
        assert_eq!(coding.windows.iter().map(|w| w.used_percent.unwrap()).collect::<Vec<_>>(), [0.0, 12.5, 24.6787843]);
        assert!(coding.windows.iter().all(|w| w.used.is_none() && w.limit.is_none()));

        for failure in [
            json!(null),
            json!({}),
            json!({ "items": null }),
            json!({ "items": [] }),
            usage_response(vec![json!(null)]),
            usage_response(vec![json!({})]),
        ] {
            assert_eq!(run_cli(&ProbeOptions::default(), Ok(failure))[0]["status"], "unavailable");
        }
        let team = {
            let mut p = agent_plan();
            p["product"] = json!("agent-plan-team");
            p
        };
        assert_eq!(run_cli(&ProbeOptions::default(), Ok(usage_response(vec![team])))[0]["status"], "notConfigured");
    }

    #[test]
    fn arkcli_plan_validation() {
        let viewer = usage_response(vec![])["viewer"].clone();
        for label in ["5h", "daily", "weekly", "monthly"] {
            let item = json!({ "product": "agent-plan", "subscribed": true, "periods": [{ "label": label, "total": 100, "percent": 0 }] });
            let row = parse_arkcli_plan(&viewer, &item, "x").unwrap().unwrap();
            assert_eq!(
                (row["windows"][0]["used"].as_f64(), row["windows"][0]["remaining"].as_f64()),
                (Some(0.0), Some(100.0))
            );
        }
        let invalid = [
            json!({ "total": 100 }),
            json!({ "total": 100, "percent": null }),
            json!({ "total": 100, "percent": "0" }),
            json!({ "total": 100, "percent": 1 }),
            json!({ "total": 100, "percent": 0, "used": null }),
            json!({ "total": 100, "percent": 0, "used": "0" }),
            json!({ "total": 100, "percent": 0, "used": -1 }),
            json!({ "total": null, "percent": 0 }),
            json!({ "total": "100", "percent": 0 }),
            json!({ "total": -1, "percent": 0 }),
        ];
        for mut period in invalid {
            period["label"] = json!("5h");
            let item = json!({ "product": "agent-plan", "subscribed": true, "periods": [period] });
            assert!(parse_arkcli_plan(&viewer, &item, "x").is_err(), "{item}");
        }
        let mut plan = coding_plan();
        plan["periods"][0]["percent"] = json!(110);
        assert_eq!(parse_arkcli_plan(&viewer, &plan, "x").unwrap().unwrap()["windows"][0]["usedPercent"], 100.0);
        let a = parse_arkcli_plan(&viewer, &agent_plan(), "x").unwrap().unwrap();
        let mut other = viewer.clone();
        other["user_id"] = json!("different");
        assert_ne!(parse_arkcli_plan(&other, &agent_plan(), "x").unwrap().unwrap()["accountKey"], a["accountKey"]);
        assert_eq!(arkcli_exit_error("Error: not logged in").status, "notConfigured");
        assert_eq!(
            arkcli_exit_error("{\"error\":{\"message\":\"usage plan: ark: API error: AuthFailure\"}}").status,
            "notConfigured"
        );
        assert_eq!(arkcli_exit_error("boom").status, "unavailable");
    }

    #[test]
    fn slot_keys_and_declaration() {
        let values: Values = [
            ("volcengineAccessKeyId".to_string(), "AKLT-a".to_string()),
            ("volcengineSecretAccessKey".to_string(), "sk".to_string()),
        ]
        .into();
        let keys = account_slot_keys(&values, &Env::new());
        assert_eq!(keys.len(), 2);
        assert_eq!(keys[0], hash_key(&["volcengine", "AKLT-a", "cn-beijing"]));
        let p = VolcengineLimits::new();
        assert!(p.account_slot_is_secondary(&json!({ "accountKey": keys[1] }), &values, &Env::new()));
        assert!(declaration().validate().is_ok());
    }
}
