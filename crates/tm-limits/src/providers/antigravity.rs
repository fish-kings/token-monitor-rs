//! Antigravity limits (upstream `src/shared/providers/antigravity/{account,limits,cliQuota,quotaSource}.js`
//! and the quota-summary parser of `probe.js`).
//!
//! Ported: the default `cli` quota source — the native `agy` launcher's
//! `usage --json` report (or `-p /usage` before 1.5.22; refused before
//! 1.1.11), run with stdin closed, auto-update disabled and 3 s / 20 s
//! bounds — its mapping (device-scoped CLI identity), stale-CLI retention on
//! failure, and the retirement of previous CLI identities.
//!
//! The local language-server RPC probe (`probe.js`): process discovery
//! (`ps` / `Get-CimInstance`, desktop hub descriptors), port discovery
//! (`lsof` / `Get-NetTCPConnection`), the `GetUnleashData` preflight,
//! `RetrieveUserQuotaSummary` + `GetUserStatus` over loopback Connect-RPC,
//! per-process failure attribution and the RPC source bindings. It is the
//! `auto` source's fallback when the CLI has no reading.
//!
//! Not ported: the managed Google OAuth accounts (`oauth.js`: browser login,
//! remote quota) — logging in is an account-form flow (M11); with no managed
//! accounts the `oauth` source yields no rows. `onAntigravityLocalAccountObserved`
//! (records the RPC email into settings for that form) waits for it too.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use regex::Regex;
use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, parse_iso_ms};
use tm_core::limits::{LimitProvider, LimitStatus};

use super::group_a_util::status_row;
use super::helpers::{self, ProcessSpec, run_process};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountField, AccountSource, FieldKind, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

/// The Antigravity provider.
pub struct AntigravityLimits {
    /// Also look in the Homebrew bins (tests turn this off).
    system_dirs: bool,
}

impl Default for AntigravityLimits {
    fn default() -> Self {
        Self::new()
    }
}

impl AntigravityLimits {
    pub fn new() -> Self {
        AntigravityLimits { system_dirs: true }
    }

    /// Only `PATH` and `~/.local/bin` (tests).
    pub fn without_system_dirs() -> Self {
        AntigravityLimits { system_dirs: false }
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        let source = |id, kind, relation| AccountSource { id, kind, relation, products: &["antigravity"] };
        let mut decl = AccountDeclaration::new(
            "antigravity",
            vec![
                source("cli", SourceKind::Cli, SourceRelation::Alternative),
                source("rpc", SourceKind::Desktop, SourceRelation::Alternative),
                source("oauth", SourceKind::OAuth, SourceRelation::Complement),
            ],
        );
        decl.fields = vec![
            AccountField { kind: FieldKind::Managed, ..AccountField::credential("antigravityManagedAccounts") },
            AccountField::setting("antigravityQuotaSource"),
        ];
        decl.account_slots = true;
        decl.account_slot_owner = true;
        decl
    })
}

impl LimitsProvider for AntigravityLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let system_dirs = self.system_dirs;
        fetch_antigravity_limits(options, ctx, &|| read_antigravity_cli_quota(ctx, system_dirs), &|| system_probe(ctx))
    }

    fn commit_accepted_reading(&self, raw: &Value, row: &LimitProvider, state: &crate::provider::ProviderRuntimeState) {
        commit_rpc_binding(raw, row, state);
    }
}

/// `normalizeAntigravityQuotaSource`: `auto`, `oauth`, else `cli`.
pub fn normalize_quota_source(value: Option<&Value>) -> &'static str {
    match value.and_then(Value::as_str) {
        Some("auto") => "auto",
        Some("oauth") => "oauth",
        _ => "cli",
    }
}

// ---------------------------------------------------------------------------
// Quota summary (`probe.js`)
// ---------------------------------------------------------------------------

fn quota_group_rank(name: &str) -> usize {
    ["gemini", "gemini 4 argon", "claude/gpt"].iter().position(|g| *g == name.to_lowercase()).unwrap_or(3)
}

/// `quotaGroupName`.
pub fn quota_group_name(display: Option<&Value>) -> String {
    let name =
        display.and_then(Value::as_str).map(|s| s.split_whitespace().collect::<Vec<_>>().join(" ")).unwrap_or_default();
    let lower = name.to_lowercase();
    if lower == "gemini" || lower == "gemini models" {
        return "Gemini".into();
    }
    let claude_gpt = lower
        .strip_prefix("claude")
        .map(str::trim_start)
        .and_then(|r| ["and", "&", "/"].iter().find_map(|sep| r.strip_prefix(sep)).map(str::trim_start));
    if claude_gpt
        .and_then(|r| r.strip_prefix("gpt"))
        .is_some_and(|rest| rest.is_empty() || rest.trim_start() == "models" && rest.starts_with(char::is_whitespace))
    {
        return "Claude/GPT".into();
    }
    if lower == "gemini 4 argon" {
        return "Gemini 4 Argon".into();
    }
    if name.is_empty() {
        return "Quota".into();
    }
    let max = 32 - " 5-hour".len();
    let filtered: String = name.chars().filter(|c| c.is_ascii_alphanumeric() || " +._/-".contains(*c)).collect();
    let clean = filtered.split(' ').filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    if clean == name && clean.len() <= max {
        return clean;
    }
    let digest = hash_key(&["antigravity-quota-group", &lower]);
    let suffix = format!("-{}", &digest[digest.len() - 8..]);
    let base = if clean.is_empty() { "Quota".to_string() } else { clean };
    let head: String = base.chars().take(max - suffix.len()).collect();
    format!("{}{suffix}", head.trim_end())
}

fn quota_bucket_kind(bucket: &Value) -> Option<&'static str> {
    const ALIASES: [&str; 5] = ["session", "5h", "5-hour", "five hour", "five-hour"];
    let mut candidates = Vec::new();
    for key in ["window", "bucketId", "displayName"] {
        let normalized = tm_core::limits::util::text(bucket.get(key)).to_lowercase().replace('_', "-");
        if normalized.is_empty() {
            continue;
        }
        if let Some(stripped) = normalized.strip_suffix(" limit") {
            let stripped = stripped.to_string();
            candidates.push(normalized);
            candidates.push(stripped);
        } else {
            candidates.push(normalized);
        }
    }
    for c in &candidates {
        if c == "weekly" || c.ends_with("-weekly") {
            return Some("weekly");
        }
        if ALIASES.contains(&c.as_str()) || ALIASES.iter().any(|a| c.ends_with(&format!("-{a}"))) {
            return Some("session");
        }
    }
    None
}

fn remaining_fraction(bucket: &Value) -> Option<f64> {
    let num = |v: Option<&Value>| v.filter(|v| v.is_number()).and_then(Value::as_f64).filter(|f| f.is_finite());
    num(bucket.get("remainingFraction")).or_else(|| num(bucket.pointer("/remaining/remainingFraction"))).or_else(|| {
        (bucket.pointer("/remaining/case").and_then(Value::as_str) == Some("remainingFraction"))
            .then(|| num(bucket.pointer("/remaining/value")))
            .flatten()
    })
}

fn parse_reset_time(value: Option<&Value>) -> Value {
    match value {
        Some(Value::Number(n)) => n
            .as_f64()
            .map(|v| if v > 20_000_000_000.0 { v } else { v * 1000.0 })
            .filter(|ms| ms.abs() <= 8.64e15)
            .map(|ms| json!(iso_from_ms(ms as i64)))
            .unwrap_or(Value::Null),
        Some(Value::String(s)) if !s.is_empty() => {
            parse_iso_ms(s).map(|ms| json!(iso_from_ms(ms))).unwrap_or(Value::Null)
        }
        _ => Value::Null,
    }
}

/// `quotaSummaryWindows`: snapshot windows `{kind, name, remainingFraction,
/// resetTime, resetDescription, showMeter}`, grouped and ordered.
pub fn quota_summary_windows(payload: &Value) -> Vec<Value> {
    let summary = payload.get("response").or_else(|| payload.get("summary")).unwrap_or(payload);
    let groups = summary.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
    let mut named: Vec<(String, Value)> = groups
        .iter()
        .map(|g| (quota_group_name(g.get("displayName")), g.get("buckets").cloned().unwrap_or(Value::Null)))
        .collect();
    named.sort_by_key(|(name, _)| quota_group_rank(name));
    let mut windows = Vec::new();
    for (name, buckets) in named {
        let (mut session, mut weekly) = (Vec::new(), Vec::new());
        for bucket in buckets.as_array().into_iter().flatten() {
            let Some(kind) = quota_bucket_kind(bucket) else { continue };
            let fraction = remaining_fraction(bucket);
            let disabled = bucket.get("disabled") == Some(&Value::Bool(true));
            let window = json!({
                "kind": kind,
                "name": format!("{name} {}", if kind == "session" { "5-hour" } else { "weekly" }),
                "remainingFraction": if disabled { None } else { fraction },
                "resetTime": parse_reset_time(bucket.get("resetTime")),
                "resetDescription": bucket.get("description").and_then(Value::as_str).unwrap_or(""),
                "showMeter": !disabled && fraction.is_some()
            });
            if kind == "session" { session.push(window) } else { weekly.push(window) }
        }
        windows.extend(session);
        windows.extend(weekly);
    }
    windows
}

// ---------------------------------------------------------------------------
// CLI lane (`cliQuota.js`)
// ---------------------------------------------------------------------------

/// `parseCliUsage`: a `{sourceDetail, windows}` snapshot, or `None`.
pub fn parse_cli_usage(stdout: &str) -> Result<Option<Value>, ProbeError> {
    let report: Value =
        serde_json::from_str(stdout).map_err(|_| ProbeError::parse("Antigravity CLI usage is not JSON"))?;
    let Some(groups) = report.pointer("/command/data/groups").and_then(Value::as_array) else { return Ok(None) };
    let conversation = report.get("conversation_id").is_some_and(super::group_a_util::truthy);
    if report.get("status").and_then(Value::as_str) != Some("SUCCESS")
        || report.get("num_turns").and_then(Value::as_f64) != Some(0.0)
        || conversation
    {
        return Ok(None);
    }
    let mapped: Vec<Value> = groups
        .iter()
        .map(|g| {
            let buckets: Vec<Value> = g
                .get("buckets")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|b| {
                    let reset = b.get("reset_time").and_then(Value::as_str).filter(|s| parse_iso_ms(s).is_some_and(|ms| ms > 0));
                    json!({ "bucketId": b.get("id"), "window": b.get("window"), "remainingFraction": b.get("remaining_fraction"),
                        "resetTime": reset, "description": b.get("description"), "disabled": b.get("disabled") })
                })
                .collect();
            json!({ "displayName": g.get("name"), "buckets": buckets })
        })
        .collect();
    let windows = quota_summary_windows(&json!({ "groups": mapped }));
    Ok(windows.iter().any(|w| w["showMeter"] == true).then(|| json!({ "sourceDetail": "cli", "windows": windows })))
}

/// `findAgy`.
pub fn find_agy(env: &Env, system_dirs: bool) -> Option<PathBuf> {
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    let path_var = env.get("PATH").or_else(|| env.get("Path")).cloned().unwrap_or_default();
    let mut dirs: Vec<PathBuf> = path_var.split(delimiter).map(PathBuf::from).collect();
    if let Some(home) = env.get("HOME").or_else(|| env.get("USERPROFILE")).filter(|h| !h.is_empty()) {
        dirs.push(Path::new(home).join(".local").join("bin"));
    }
    if system_dirs && cfg!(target_os = "macos") {
        dirs.extend(["/opt/homebrew/bin", "/usr/local/bin"].map(PathBuf::from));
    }
    let name = if cfg!(windows) { "agy.exe" } else { "agy" };
    dirs.into_iter().filter(|d| d.is_absolute()).map(|d| d.join(name)).find(|f| f.exists())
}

fn run_agy(ctx: &ProbeContext, command: &Path, args: &[&str], timeout_ms: u64) -> Result<String, ProbeError> {
    let mut env = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
    env.insert("AGY_CLI_DISABLE_AUTO_UPDATE".into(), "true".into());
    let command_text = command.to_string_lossy().into_owned();
    let tmp = std::env::temp_dir();
    let spec = ProcessSpec {
        command: &command_text,
        args: args.iter().map(|a| a.to_string()).collect(),
        env,
        cwd: Some(&tmp),
        timeout: Duration::from_millis(timeout_ms),
        max_output: 256 * 1024,
    };
    let output = run_process(&spec, &ctx.cancel)?;
    if !output.success() {
        return Err(ProbeError::unavailable("agy exited with an error"));
    }
    Ok(output.stdout)
}

/// `readAntigravityCliQuota`: `None` when no usable launcher exists.
pub fn read_antigravity_cli_quota(ctx: &ProbeContext, system_dirs: bool) -> Result<Option<Value>, ProbeError> {
    let Some(command) = find_agy(&ctx.env, system_dirs) else { return Ok(None) };
    let version = run_agy(ctx, &command, &["--version"], 3_000)?;
    let parts: Vec<u64> = version.trim().split('.').map(|p| p.parse::<u64>().unwrap_or(u64::MAX)).collect();
    if parts.len() != 3
        || parts.contains(&u64::MAX)
        || !version.trim().split('.').all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
    {
        return Ok(None);
    }
    let (major, minor, patch) = (parts[0], parts[1], parts[2]);
    // Older versions can interpret /usage as a model prompt.
    if major < 1 || (major == 1 && (minor < 1 || (minor == 1 && patch < 11))) {
        return Ok(None);
    }
    let dev_null = if cfg!(windows) { "\\\\.\\nul" } else { "/dev/null" };
    let args: Vec<&str> = if major > 1 || minor > 5 || (minor == 5 && patch >= 22) {
        vec!["usage", "--json"]
    } else {
        vec!["-p", "/usage", "--output-format", "json", "--log-file", dev_null]
    };
    let stdout = run_agy(ctx, &command, &args, 20_000)?;
    parse_cli_usage(&stdout)?
        .map(Some)
        .ok_or_else(|| ProbeError::unavailable("Antigravity CLI returned no usable quota"))
}

// ---------------------------------------------------------------------------
// Mapping and fetch (`limits.js`)
// ---------------------------------------------------------------------------

/// `defaultDeviceId`: the sanitized host name.
pub fn default_device_id() -> String {
    #[cfg(unix)]
    let host = {
        let mut buf = [0u8; 256];
        // SAFETY: gethostname writes at most `buf.len()` bytes into `buf`.
        let ok = unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0;
        if ok {
            let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
            String::from_utf8_lossy(&buf[..end]).to_lowercase()
        } else {
            String::new()
        }
    };
    #[cfg(not(unix))]
    let host = std::env::var("COMPUTERNAME").unwrap_or_default().to_lowercase();
    let mut out = String::new();
    for c in host.chars() {
        if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
            out.push(c);
        } else if !out.ends_with('-') || out.is_empty() {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() { "device".into() } else { trimmed }
}

/// `mapAntigravitySnapshot` for the CLI source.
pub fn map_cli_snapshot(snapshot: &Value, device_id: &str) -> Value {
    let account_key = hash_key(&["antigravity", "agy-cli", device_id]);
    let windows: Vec<Value> = snapshot
        .get("windows")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|w| {
            let kind = w.get("kind").and_then(Value::as_str).unwrap_or("");
            let used = w.get("remainingFraction").and_then(Value::as_f64).map(|f| ((1.0 - f) * 100.0).clamp(0.0, 100.0));
            json!({
                "kind": kind, "label": w.get("name"), "usedPercent": used, "resetsAt": w.get("resetTime").cloned().unwrap_or(Value::Null),
                "resetDescription": w.get("resetDescription").and_then(Value::as_str).unwrap_or(""),
                "windowMinutes": match kind { "session" => json!(300), "weekly" => json!(10_080), _ => Value::Null },
                "showMeter": w.get("showMeter") != Some(&Value::Bool(false))
            })
        })
        .collect();
    let status = if windows.is_empty() { LimitStatus::Unavailable } else { LimitStatus::Ok };
    status_row(
        "antigravity",
        status,
        json!({ "accountKey": account_key, "accountLabel": "", "accountEmail": "", "source": "cli",
            "sourceDetail": snapshot.get("sourceDetail").and_then(Value::as_str).unwrap_or(""), "windows": windows }),
    )
}

// ---------------------------------------------------------------------------
// Local language-server RPC probe (`probe.js`)
// ---------------------------------------------------------------------------

const DEFAULT_PROBE_TIMEOUT_MS: u64 = 8_000;
const DEFAULT_RPC_TIMEOUT_MS: u64 = 12_000;
const LS_SERVICE: &str = "exa.language_server_pb.LanguageServerService";
const PROCESS_KIND_ORDER: [&str; 3] = ["app", "cli", "ide"];
const RPC_SOURCE_BINDINGS_STATE_KEY: &str = "antigravity.rpc-source-bindings";
const RPC_SOURCE_BINDINGS_MAX_ENTRIES: usize = 16;

fn probe_timeout_error() -> ProbeError {
    ProbeError::unavailable("Antigravity probe timed out")
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("valid regex")
}

/// `isLanguageServerCommand`.
fn is_language_server_command(lower: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| re(r"(?:^|[\s/\\])language(?:_|-)server(?:[_-][a-z0-9]+)*(?:\.exe)?(\s|$)")).is_match(lower)
}

/// `isAntigravityCommand`.
fn is_antigravity_command(lower: &str) -> bool {
    (lower.contains("--app_data_dir") && lower.contains("antigravity"))
        || lower.contains("/antigravity/")
        || lower.contains("\\antigravity\\")
        || lower.contains("/antigravity.app/")
}

/// `isHubModeCommand`.
fn is_hub_mode_command(command: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| re(r"(?:^|\s)--hub(?:\s|=|$)")).is_match(command)
}

/// `isAntigravityCliCommand`.
fn is_antigravity_cli_command(lower: &str) -> bool {
    static CLI: OnceLock<Regex> = OnceLock::new();
    static AGY: OnceLock<Regex> = OnceLock::new();
    if CLI.get_or_init(|| re(r"(^|[/\\])(antigravity-cli|antigravity_cli)([\s/\\]|$)")).is_match(lower) {
        return true;
    }
    AGY.get_or_init(|| re(r"(^|[/\\])agy(\.exe)?(\s|$)")).is_match(lower)
        && (is_language_server_command(lower) || is_hub_mode_command(lower))
}

/// `isAntigravityIdeCommand`.
fn is_antigravity_ide_command(lower: &str) -> bool {
    [
        "antigravity ide.app/",
        "antigravity ide.app\\",
        "--app_data_dir antigravity-ide",
        "--app_data_dir=antigravity-ide",
        "/extensions/antigravity/bin/language_server",
        "\\extensions\\antigravity\\bin\\language_server",
    ]
    .iter()
    .any(|m| lower.contains(m))
}

/// `antigravityProcessKind`: `app`, `cli`, `ide` or none.
pub fn antigravity_process_kind(lower: &str) -> Option<&'static str> {
    if is_language_server_command(lower) && is_antigravity_command(lower) {
        return Some(if is_antigravity_ide_command(lower) { "ide" } else { "app" });
    }
    is_antigravity_cli_command(lower).then_some("cli")
}

/// `extractFlag`.
fn extract_flag(flag: &str, command: &str) -> Option<String> {
    Regex::new(&format!(r"(?i){}[=\s]+([^\s]+)", regex::escape(flag))).ok()?.captures(command).map(|c| c[1].to_string())
}

fn extract_port_flag(flag: &str, command: &str) -> Option<u16> {
    extract_flag(flag, command)?
        .parse::<f64>()
        .ok()
        .filter(|n| *n > 0.0 && *n < 65536.0 && n.fract() == 0.0)
        .map(|n| n as u16)
}

/// `commandForMatching`: unwrap one leading quoted executable, lowercase.
fn command_for_matching(command: &str) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| re(r#"^"([^"]+)"(\s|$)"#)).replace(command, "$1$2").to_lowercase()
}

/// `isDesktopHubCommand`.
fn is_desktop_hub_command(command: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| re(r"(?:^|\s)--read_host_bridge_token_from_stdin(?:\s|$)")).is_match(command)
        && extract_flag("--app_data_dir", command).as_deref() == Some("antigravity")
}

/// One desktop hub descriptor (`~/.gemini/antigravity/daemon/hub_<port>.json`).
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopHub {
    pub http_port: u16,
    pub csrf_token: String,
    modified: std::time::SystemTime,
}

/// `readDesktopHubs`: descriptors by pid (newest per pid), read-only.
pub fn read_desktop_hubs(home: &Path) -> std::collections::HashMap<u32, DesktopHub> {
    static NAME: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    let mut hubs = std::collections::HashMap::new();
    let Ok(entries) = std::fs::read_dir(home.join(".gemini").join("antigravity").join("daemon")) else { return hubs };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(port) = NAME
            .get_or_init(|| re(r"^hub_(\d+)\.json$"))
            .captures(&name)
            .and_then(|c| c[1].parse::<u32>().ok())
            .filter(|p| *p > 0 && *p < 65536)
        else {
            continue;
        };
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else { continue };
        if !meta.is_file() || meta.len() > 4096 {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else { continue };
        let pid = doc.get("pid").and_then(Value::as_u64).filter(|p| *p > 0 && *p <= u64::from(u32::MAX));
        let http = doc.get("httpPort").and_then(Value::as_u64);
        let token = doc.get("csrfToken").and_then(Value::as_str).unwrap_or("");
        let (Some(pid), Some(http)) = (pid, http) else { continue };
        if http != u64::from(port) || !TOKEN.get_or_init(|| re(r"(?i)^[a-f0-9-]{32,}$")).is_match(token) {
            continue;
        }
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let pid = pid as u32;
        if hubs.get(&pid).is_none_or(|h: &DesktopHub| modified > h.modified) {
            hubs.insert(pid, DesktopHub { http_port: port as u16, csrf_token: token.to_string(), modified });
        }
    }
    hubs
}

/// A detected language-server process (`processInfo`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProcessInfo {
    pub pid: u32,
    pub kind: &'static str,
    pub csrf_token: String,
    pub desktop_rpc_port: Option<u16>,
    pub extension_port: Option<u16>,
    pub extension_csrf_token: Option<String>,
    pub hub_port: Option<u16>,
}

/// `parseProcessLine`: `<pid> <command line>`.
pub fn parse_process_line(
    line: &str,
    hubs: Option<&std::collections::HashMap<u32, DesktopHub>>,
) -> Option<ProcessInfo> {
    let trimmed = line.trim();
    let split = trimmed.find(' ').filter(|i| *i > 0)?;
    let pid: u32 = trimmed[..split].parse().ok().filter(|p| *p > 0)?;
    let command = trimmed[split + 1..].trim();
    if command.is_empty() {
        return None;
    }
    let lower = command_for_matching(command);
    let kind = antigravity_process_kind(&lower)?;
    let csrf = extract_flag("--csrf_token", command);
    let hub = if csrf.is_none() && kind == "app" && is_desktop_hub_command(&lower) {
        hubs.and_then(|h| h.get(&pid))
    } else {
        None
    };
    let hub_mode = is_hub_mode_command(command);
    if (kind != "cli" || hub_mode) && csrf.is_none() && hub.is_none() {
        return None;
    }
    Some(ProcessInfo {
        pid,
        kind,
        csrf_token: csrf.or_else(|| hub.map(|h| h.csrf_token.clone())).unwrap_or_default(),
        desktop_rpc_port: hub.map(|h| h.http_port),
        extension_port: extract_port_flag("--extension_server_port", command),
        extension_csrf_token: extract_flag("--extension_server_csrf_token", command),
        hub_port: extract_port_flag("--hub-port", command),
    })
}

fn kind_rank(kind: &str) -> usize {
    PROCESS_KIND_ORDER.iter().position(|k| *k == kind).unwrap_or(PROCESS_KIND_ORDER.len())
}

/// `processInfosFromText` + `requireDetectedProcessInfos`.
pub fn process_infos_from_text(
    stdout: &str,
    hubs: Option<&std::collections::HashMap<u32, DesktopHub>>,
) -> Result<Vec<ProcessInfo>, ProbeError> {
    let mut infos = Vec::new();
    let mut tokenless = false;
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(info) = parse_process_line(trimmed, hubs) {
            infos.push(info);
            continue;
        }
        let lower = trimmed.find(' ').map(|i| command_for_matching(trimmed[i + 1..].trim())).unwrap_or_default();
        let Some(kind) = antigravity_process_kind(&lower) else { continue };
        if extract_flag("--csrf_token", trimmed).is_some() {
            continue;
        }
        if kind != "cli" || is_hub_mode_command(&lower) {
            tokenless = true;
        }
    }
    infos.sort_by(|a, b| kind_rank(a.kind).cmp(&kind_rank(b.kind)).then(a.pid.cmp(&b.pid)));
    if !infos.is_empty() {
        return Ok(infos);
    }
    if tokenless {
        return Err(ProbeError::unavailable("Antigravity LS missing --csrf_token"));
    }
    Err(ProbeError::not_configured("Antigravity language server not running"))
}

/// An RPC endpoint candidate.
#[derive(Debug, Clone, PartialEq)]
pub struct Endpoint {
    pub scheme: &'static str,
    pub port: u16,
    pub csrf_token: String,
    /// Set for a desktop hub: the socket must be owned by this pid.
    pub desktop_pid: Option<u32>,
}

/// `endpointCandidates`.
pub fn endpoint_candidates(info: &ProcessInfo, ports: &[u16]) -> Vec<Endpoint> {
    let ep = |scheme, port, token: &str| Endpoint { scheme, port, csrf_token: token.to_string(), desktop_pid: None };
    if let Some(port) = info.desktop_rpc_port {
        return if ports.contains(&port) {
            vec![Endpoint { scheme: "http", port, csrf_token: info.csrf_token.clone(), desktop_pid: Some(info.pid) }]
        } else {
            Vec::new()
        };
    }
    let mut out = Vec::new();
    if let Some(hub) = info.hub_port {
        out.push(ep("https", hub, &info.csrf_token));
        out.push(ep("http", hub, &info.csrf_token));
    }
    for port in ports {
        out.push(ep("https", *port, &info.csrf_token));
        out.push(ep("http", *port, &info.csrf_token));
    }
    if let Some(ext) = info.extension_port {
        out.push(ep("http", ext, info.extension_csrf_token.as_deref().unwrap_or(&info.csrf_token)));
    }
    out
}

fn dedupe(candidates: Vec<Endpoint>) -> Vec<Endpoint> {
    let mut out: Vec<Endpoint> = Vec::new();
    for c in candidates {
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

fn prioritize(resolved: &Endpoint, candidates: &[Endpoint]) -> Vec<Endpoint> {
    std::iter::once(resolved.clone()).chain(candidates.iter().filter(|c| *c != resolved).cloned()).collect()
}

/// `statusFromHttpCode`.
fn status_from_http(code: u16) -> LimitStatus {
    match code {
        401 | 403 => LimitStatus::Unauthorized,
        429 => LimitStatus::SourceRateLimited,
        _ => LimitStatus::Unavailable,
    }
}

/// `detectProcessInfos(timeoutMs)`.
pub type DetectFn<'a> = Box<dyn Fn(u64) -> Result<Vec<ProcessInfo>, ProbeError> + 'a>;
/// `listeningPorts(pid, ipv4LoopbackOnly, timeoutMs)`.
pub type PortsFn<'a> = Box<dyn Fn(u32, bool, u64) -> Result<Vec<u16>, ProbeError> + 'a>;
/// `callLs(endpoint, method, body, timeoutMs)`.
pub type CallFn<'a> = Box<dyn Fn(&Endpoint, &str, &Value, u64) -> Result<Value, ProbeError> + 'a>;

/// What the probe needs from the machine (seams for tests).
pub struct ProbeDeps<'a> {
    pub detect: DetectFn<'a>,
    pub ports: PortsFn<'a>,
    pub call: CallFn<'a>,
    pub cancel: &'a crate::probe::CancelToken,
    pub timeout_ms: u64,
}

fn run_text(
    ctx: &ProbeContext,
    command: &str,
    args: &[&str],
    timeout_ms: u64,
    empty_on_exit_one: bool,
) -> Result<String, ProbeError> {
    let spec = ProcessSpec {
        command,
        args: args.iter().map(|a| a.to_string()).collect(),
        env: (*ctx.env).clone(),
        cwd: None,
        timeout: Duration::from_millis(timeout_ms.max(1)),
        max_output: 4 * 1024 * 1024,
    };
    let out = run_process(&spec, &ctx.cancel)?;
    if empty_on_exit_one && out.code == Some(1) && out.stderr.trim().is_empty() {
        return Ok(String::new());
    }
    if !out.success() {
        let text = out.stderr.trim();
        return Err(ProbeError::unavailable(if text.is_empty() {
            format!("{command} exited")
        } else {
            text.to_string()
        }));
    }
    Ok(out.stdout)
}

/// `detectProcessInfos`: `ps` (POSIX) or `Get-CimInstance` (Windows).
fn detect_process_infos(ctx: &ProbeContext, timeout_ms: u64) -> Result<Vec<ProcessInfo>, ProbeError> {
    let stdout = if helpers::platform() == "win32" {
        let script = "Get-CimInstance Win32_Process | Where-Object { $_.Name -like 'language_server*' -or $_.Name -like 'language-server*' -or $_.Name -like 'agy*' -or $_.Name -like 'antigravity*' } | ForEach-Object { \"$($_.ProcessId) $($_.CommandLine)\" }";
        run_text(
            ctx,
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", script],
            timeout_ms.min(10_000),
            false,
        )?
    } else {
        run_text(ctx, "ps", &["-ax", "-o", "pid=,command="], timeout_ms.min(8_000), false)?
    };
    let hubs = stdout
        .contains("--read_host_bridge_token_from_stdin")
        .then(|| helpers::home_dir(&ctx.env).map(|h| read_desktop_hubs(&h)).unwrap_or_default());
    process_infos_from_text(&stdout, hubs.as_ref())
}

/// `listeningPorts`: `lsof` (POSIX) or `Get-NetTCPConnection` (Windows).
fn listening_ports(ctx: &ProbeContext, pid: u32, ipv4_loopback: bool, timeout_ms: u64) -> Result<Vec<u16>, ProbeError> {
    let mut ports: Vec<u16> = Vec::new();
    if helpers::platform() == "win32" {
        let filter = if ipv4_loopback { " | Where-Object LocalAddress -eq '127.0.0.1'" } else { "" };
        let script = format!(
            "Get-NetTCPConnection -OwningProcess {pid} -State Listen -ErrorAction SilentlyContinue{filter} | Select-Object -ExpandProperty LocalPort"
        );
        let out = run_text(
            ctx,
            "powershell",
            &["-NoProfile", "-NonInteractive", "-Command", &script],
            timeout_ms.min(6_000),
            false,
        )?;
        ports.extend(out.lines().filter_map(|l| l.trim().parse::<u16>().ok()).filter(|p| *p > 0));
    } else {
        let sockets = if ipv4_loopback { "-i4TCP" } else { "-iTCP" };
        let out = run_text(
            ctx,
            "lsof",
            &["-nP", sockets, "-sTCP:LISTEN", "-a", "-p", &pid.to_string()],
            timeout_ms.min(6_000),
            false,
        )
        .map_err(|e| ProbeError::unavailable(format!("lsof failed: {}", e.message)))?;
        let pattern = if ipv4_loopback { re(r"\s127\.0\.0\.1:(\d+)\s+\(LISTEN\)") } else { re(r":(\d+)\s+\(LISTEN\)") };
        ports.extend(pattern.captures_iter(&out).filter_map(|c| c[1].parse::<u16>().ok()));
    }
    ports.sort_unstable();
    ports.dedup();
    if ports.is_empty() {
        return Err(ProbeError::unavailable("no listening ports for antigravity LS"));
    }
    Ok(ports)
}

/// `desktopSocketOwned`: the established loopback connection belongs to
/// `pid`.
fn desktop_socket_owned(
    ctx: &ProbeContext,
    port: u16,
    pid: u32,
    local_port: u16,
    timeout_ms: u64,
) -> Result<bool, ProbeError> {
    if helpers::platform() == "win32" {
        let script = format!(
            "Get-NetTCPConnection -OwningProcess {pid} -State Established -LocalAddress 127.0.0.1 -LocalPort {port} -RemoteAddress 127.0.0.1 -RemotePort {local_port} -ErrorAction SilentlyContinue | Select-Object -ExpandProperty OwningProcess"
        );
        let out =
            run_text(ctx, "powershell", &["-NoProfile", "-NonInteractive", "-Command", &script], timeout_ms, false)?;
        return Ok(out.lines().any(|l| l.trim() == pid.to_string()));
    }
    let out = run_text(
        ctx,
        "lsof",
        &["-nP", "-a", "-p", &pid.to_string(), "-i4TCP", "-sTCP:ESTABLISHED", "-Fn"],
        timeout_ms,
        true,
    )?;
    let expected = format!("n127.0.0.1:{port}->127.0.0.1:{local_port}");
    Ok(out.lines().any(|l| l == expected))
}

/// A minimal HTTP/1.1 exchange over an already-connected stream.
fn http_over<S: std::io::Read + std::io::Write>(
    stream: &mut S,
    port: u16,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Result<(u16, Vec<u8>), ProbeError> {
    let mut request = format!("POST {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        request.push_str(&format!("{k}: {v}\r\n"));
    }
    request.push_str(&format!("content-length: {}\r\n\r\n", body.len()));
    let io = |_| ProbeError::unavailable("Antigravity RPC transport failed");
    stream.write_all(request.as_bytes()).map_err(io)?;
    stream.write_all(body).map_err(io)?;
    stream.flush().map_err(io)?;
    let mut raw = Vec::new();
    // A server that closes right after answering may reset the connection;
    // whatever arrived before that is the answer.
    if let Err(error) = stream.read_to_end(&mut raw)
        && raw.is_empty()
    {
        return Err(io(error));
    }
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| ProbeError::unavailable("malformed RPC response"))?;
    let head = String::from_utf8_lossy(&raw[..split]).to_string();
    let mut body = raw[split + 4..].to_vec();
    let status: u16 = head
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| ProbeError::unavailable("malformed RPC response"))?;
    if head.lines().any(|l| l.to_lowercase().starts_with("transfer-encoding:") && l.to_lowercase().contains("chunked"))
    {
        let mut decoded = Vec::new();
        let mut rest = &body[..];
        while let Some(line_end) = rest.windows(2).position(|w| w == b"\r\n") {
            let size = usize::from_str_radix(
                String::from_utf8_lossy(&rest[..line_end]).split(';').next().unwrap_or("").trim(),
                16,
            )
            .unwrap_or(0);
            rest = &rest[line_end + 2..];
            if size == 0 || rest.len() < size {
                break;
            }
            decoded.extend_from_slice(&rest[..size]);
            rest = rest.get(size + 2..).unwrap_or(&[]);
        }
        body = decoded;
    }
    Ok((status, body))
}

/// `callLs`: one Connect-RPC POST to the local language server. HTTPS uses
/// the server's self-signed certificate (loopback only); a desktop hub's
/// socket is verified to belong to its process before the token is sent.
fn call_ls(
    ctx: &ProbeContext,
    endpoint: &Endpoint,
    method: &str,
    body: &Value,
    timeout_ms: u64,
) -> Result<Value, ProbeError> {
    let payload = body.to_string().into_bytes();
    let path = format!("/{LS_SERVICE}/{method}");
    let agent = crate::http::token_monitor_user_agent();
    let headers = [
        ("content-type", "application/json".to_string()),
        ("connect-protocol-version", "1".to_string()),
        ("x-codeium-csrf-token", endpoint.csrf_token.clone()),
        ("user-agent", agent),
    ];
    let timeout = Duration::from_millis(timeout_ms.max(1));
    let (status, text) = if endpoint.scheme == "https" {
        let client = reqwest::blocking::Client::builder()
            .danger_accept_invalid_certs(true)
            .no_proxy()
            .timeout(timeout)
            .build()
            .map_err(|_| ProbeError::unavailable("RPC client unavailable"))?;
        let mut request = client.post(format!("https://127.0.0.1:{}{path}", endpoint.port)).body(payload);
        for (k, v) in &headers {
            request = request.header(*k, v.as_str());
        }
        let response = request.send().map_err(|e| {
            ProbeError::unavailable(if e.is_timeout() {
                format!("{method} timed out")
            } else {
                "RPC request failed".into()
            })
        })?;
        let status = response.status().as_u16();
        (status, response.text().unwrap_or_default())
    } else {
        use std::net::{SocketAddr, TcpStream};
        let addr: SocketAddr = ([127, 0, 0, 1], endpoint.port).into();
        let mut stream =
            TcpStream::connect_timeout(&addr, timeout).map_err(|_| ProbeError::unavailable("RPC connection failed"))?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));
        if let Some(pid) = endpoint.desktop_pid {
            let local = stream.local_addr().map(|a| a.port()).unwrap_or(0);
            let mut owned = desktop_socket_owned(ctx, endpoint.port, pid, local, timeout_ms)?;
            if !owned {
                std::thread::sleep(Duration::from_millis(20));
                owned = desktop_socket_owned(ctx, endpoint.port, pid, local, timeout_ms)?;
            }
            if !owned {
                return Err(ProbeError::unavailable("Antigravity no longer owns the connected RPC socket"));
            }
        }
        let (status, bytes) = http_over(&mut stream, endpoint.port, &path, &headers, &payload)?;
        (status, String::from_utf8_lossy(&bytes).into_owned())
    };
    ctx.cancel.check()?;
    if status == 200 {
        return serde_json::from_str(&text).map_err(|_| ProbeError::unavailable("parse error"));
    }
    let mut s = status_from_http(status);
    if let Ok(parsed) = serde_json::from_str::<Value>(&text) {
        let message = parsed
            .get("message")
            .or_else(|| parsed.get("error"))
            .map(|v| tm_core::limits::util::text(Some(v)))
            .unwrap_or_default();
        if message.to_lowercase().contains("csrf") {
            s = LimitStatus::Unauthorized;
        }
    }
    Err(ProbeError::new(s, format!("{method} returned {status}")).with_http_status(status))
}

/// `UNLEASH_BODY`.
fn unleash_body() -> Value {
    let os = match helpers::platform() {
        "darwin" => "darwin",
        "win32" => "win32",
        _ => "linux",
    };
    json!({ "context": { "properties": {
        "devMode": "false", "extensionVersion": "unknown", "hasAnthropicModelAccess": "true", "ide": "antigravity",
        "ideVersion": "unknown", "installationId": "token-monitor", "language": "UNSPECIFIED", "os": os,
        "requestedModelId": "MODEL_UNSPECIFIED"
    } } })
}

fn remaining(deadline: Instant) -> u64 {
    deadline.saturating_duration_since(Instant::now()).as_millis() as u64
}

/// `resolveWorkingEndpoint`: preflight each candidate with `GetUnleashData`
/// (any HTTP answer proves routing); the full list stays as a fallback.
fn resolve_working_endpoint(
    candidates: &[Endpoint],
    deps: &ProbeDeps<'_>,
    deadline: Instant,
) -> Result<(Vec<Endpoint>, Option<ProbeError>), ProbeError> {
    let mut last = ProbeError::unavailable("no endpoint candidates");
    for (i, candidate) in candidates.iter().enumerate() {
        let left = remaining(deadline);
        if left == 0 {
            return Err(probe_timeout_error());
        }
        let attempt = (left / (candidates.len() - i) as u64).max(1);
        match (deps.call)(candidate, "GetUnleashData", &unleash_body(), attempt.min(DEFAULT_RPC_TIMEOUT_MS)) {
            Ok(_) => return Ok((prioritize(candidate, candidates), None)),
            Err(error) => {
                deps.cancel.check()?;
                if error.http_status.is_some() {
                    return Ok((prioritize(candidate, candidates), None));
                }
                last = error;
                if remaining(deadline) == 0 {
                    return Err(probe_timeout_error());
                }
            }
        }
    }
    Ok((candidates.to_vec(), Some(last)))
}

/// `preferQuotaFailure`: an unauthorized failure is kept.
fn prefer_failure(previous: Option<ProbeError>, next: ProbeError) -> ProbeError {
    match previous {
        Some(p) if p.status == "unauthorized" => p,
        _ => next,
    }
}

fn first_trimmed(values: &[Option<&Value>]) -> Option<String> {
    values.iter().flatten().filter_map(|v| v.as_str()).map(str::trim).find(|s| !s.is_empty()).map(str::to_string)
}

/// `groupedQuotaFromCandidates`: `RetrieveUserQuotaSummary`, then the
/// account (`GetUserStatus`) for the first candidate with a usable summary.
fn grouped_quota(
    candidates: &[Endpoint],
    deps: &ProbeDeps<'_>,
    previous: Option<ProbeError>,
    csrf: &str,
    source_key: &str,
    summary_deadline: Instant,
    probe_deadline: Instant,
) -> Result<(Option<Value>, Option<ProbeError>), ProbeError> {
    let mut last = Some(previous.unwrap_or_else(|| ProbeError::unavailable("no endpoint candidates")));
    for candidate in candidates {
        let left = remaining(summary_deadline);
        let result = if left == 0 {
            Err(probe_timeout_error())
        } else {
            (deps.call)(
                candidate,
                "RetrieveUserQuotaSummary",
                &json!({ "forceRefresh": true }),
                left.min(DEFAULT_RPC_TIMEOUT_MS),
            )
            .map_err(|e| e.with_stage("grouped-quota"))
        };
        match result {
            Ok(summary) => {
                let windows = quota_summary_windows(&summary);
                if windows.iter().any(|w| !w["remainingFraction"].is_null()) {
                    let left = remaining(probe_deadline).min(1000);
                    let identity = if left == 0 {
                        None
                    } else {
                        (deps.call)(candidate, "GetUserStatus", &json!({ "metadata": {
                            "ideName": "antigravity", "extensionName": "antigravity", "ideVersion": "unknown", "locale": "en" } }), left)
                        .ok()
                    };
                    let status = identity.as_ref().map(|i| &i["userStatus"]);
                    let plan = status.and_then(|s| {
                        first_trimmed(&[s.pointer("/userTier/name")]).or_else(|| {
                            let info = s.pointer("/planStatus/planInfo");
                            first_trimmed(
                                &["planDisplayName", "displayName", "productName", "planName", "planShortName"]
                                    .map(|k| info.and_then(|i| i.get(k))),
                            )
                        })
                    });
                    let email = status
                        .and_then(|s| s.get("email"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|e| !e.is_empty());
                    return Ok((
                        Some(json!({
                            "accountPlan": plan, "accountEmail": email, "windows": windows,
                            "sourceKey": if candidate.csrf_token == csrf { json!(source_key) } else { Value::Null }
                        })),
                        last,
                    ));
                }
                last = Some(prefer_failure(last, ProbeError::unavailable("empty quota summary")));
            }
            Err(error) => {
                if error.is_abort() {
                    return Err(error);
                }
                let failure = if error.status == "unauthorized" && candidate.csrf_token != csrf {
                    ProbeError::unavailable("alternate RPC credential rejected").with_cause(error)
                } else {
                    error
                };
                last = Some(prefer_failure(last, failure));
            }
        }
        if deps.cancel.is_cancelled() || remaining(summary_deadline) == 0 {
            break;
        }
    }
    Ok((None, last))
}

/// A failed probe: the error plus each process's own failure by source key
/// (`error.sourceFailures`).
#[derive(Debug, Clone)]
pub struct ProbeFailure {
    pub error: ProbeError,
    pub source_failures: Vec<(String, &'static str, ProbeError)>,
}

/// `probe(deps)`: the first source kind (app, cli, ide) whose language server
/// answers with a grouped quota snapshot, within 8 s.
pub fn probe_language_server(deps: &ProbeDeps<'_>) -> Result<Value, ProbeFailure> {
    let fail = |error: ProbeError| ProbeFailure { error, source_failures: Vec::new() };
    let deadline = Instant::now() + Duration::from_millis(deps.timeout_ms.max(1));
    deps.cancel.check().map_err(fail)?;
    let infos = (deps.detect)(remaining(deadline).min(DEFAULT_RPC_TIMEOUT_MS)).map_err(fail)?;
    let mut last = ProbeError::not_configured("Antigravity language server not running");
    let mut failures: Vec<(String, &'static str, ProbeError)> = Vec::new();
    let half = || Instant::now() + Duration::from_millis((remaining(deadline) / 2).max(1));
    for kind in PROCESS_KIND_ORDER {
        for info in infos.iter().filter(|i| i.kind == kind) {
            let source_key = hash_key(&["antigravity-rpc", kind, &info.pid.to_string(), &info.csrf_token]);
            let outcome = (|| -> Result<(Option<Value>, Option<ProbeError>), ProbeError> {
                let discover = |failed_hub: Vec<Endpoint>,
                                budget: Instant|
                 -> Result<(Vec<Endpoint>, Option<ProbeError>), ProbeError> {
                    let left = remaining(budget);
                    let ports = if left == 0 {
                        Err(probe_timeout_error())
                    } else {
                        (deps.ports)(info.pid, info.desktop_rpc_port.is_some(), left.min(DEFAULT_RPC_TIMEOUT_MS))
                    };
                    let (ports, discovery_error) = match ports {
                        Ok(p) => (p, None),
                        Err(e) if e.is_abort() => return Err(e),
                        Err(e) => (Vec::new(), Some(e)),
                    };
                    if let Some(e) = &discovery_error
                        && failed_hub.is_empty()
                        && info.hub_port.is_none()
                    {
                        return Err(e.clone());
                    }
                    let discovered: Vec<Endpoint> = endpoint_candidates(info, &ports)
                        .into_iter()
                        .filter(|c| Some(c.port) != info.hub_port)
                        .collect();
                    let (candidates, error) = match resolve_working_endpoint(&discovered, deps, deadline) {
                        Ok(r) => r,
                        Err(e) if e.is_abort() => return Err(e),
                        Err(e) => (discovered.clone(), Some(e)),
                    };
                    Ok((dedupe(candidates.into_iter().chain(failed_hub).collect()), error.or(discovery_error)))
                };
                let explicit = if info.hub_port.is_some() { endpoint_candidates(info, &[]) } else { Vec::new() };
                let (candidates, error, fallback) = if !explicit.is_empty() {
                    let (hub, hub_error) = match resolve_working_endpoint(&explicit, deps, half()) {
                        Ok(r) => r,
                        Err(e) if e.is_abort() => return Err(e),
                        Err(e) => (explicit.clone(), Some(e)),
                    };
                    if hub_error.is_none() {
                        (hub, None, true)
                    } else {
                        let (c, e) = discover(explicit.clone(), deadline)?;
                        (c, e, false)
                    }
                } else {
                    let (c, e) = discover(Vec::new(), deadline)?;
                    (c, e, false)
                };
                if candidates.is_empty() {
                    return Ok((None, error));
                }
                let (snapshot, grouped_error) =
                    grouped_quota(&candidates, deps, error, &info.csrf_token, &source_key, half(), deadline)?;
                if snapshot.is_some() || deps.cancel.is_cancelled() || !fallback {
                    return Ok((snapshot, grouped_error));
                }
                let (more, more_error) = discover(Vec::new(), half()).unwrap_or_else(|e| (Vec::new(), Some(e)));
                let previous = match (grouped_error, more_error) {
                    (g, Some(m)) => Some(prefer_failure(g, m)),
                    (g, None) => g,
                };
                if more.is_empty() || deps.cancel.is_cancelled() {
                    return Ok((None, previous));
                }
                grouped_quota(&more, deps, previous, &info.csrf_token, &source_key, half(), deadline)
            })();
            match outcome {
                Ok((Some(mut snapshot), _)) => {
                    snapshot["sourceDetail"] = json!(kind);
                    return Ok(snapshot);
                }
                Ok((None, Some(error))) | Err(error) => {
                    if error.is_abort() {
                        return Err(fail(error));
                    }
                    last = error.clone();
                    failures.push((source_key, kind, error));
                }
                Ok((None, None)) => {}
            }
            if deps.cancel.is_cancelled() {
                return Err(fail(ProbeError::aborted("cancelled")));
            }
        }
        if remaining(deadline) == 0 {
            break;
        }
    }
    Err(ProbeFailure { error: last, source_failures: failures })
}

/// The real machine: `ps`/`lsof` (or PowerShell) and loopback RPC.
pub fn system_probe(ctx: &ProbeContext) -> Result<Value, ProbeFailure> {
    let deps = ProbeDeps {
        detect: Box::new(|t| detect_process_infos(ctx, t)),
        ports: Box::new(|pid, v4, t| listening_ports(ctx, pid, v4, t)),
        call: Box::new(|ep, method, body, t| call_ls(ctx, ep, method, body, t)),
        cancel: &ctx.cancel,
        timeout_ms: DEFAULT_PROBE_TIMEOUT_MS,
    };
    probe_language_server(&deps)
}

/// `antigravityPlanLabelFromParts`.
fn antigravity_plan_label(plan: &str) -> String {
    let raw = super::helpers::clean_plan_text(plan.trim(), &["google", "ai", "antigravity"]);
    if raw.is_empty() { String::new() } else { super::helpers::plan_label_from_parts(&[&raw]) }
}

/// `mapAntigravitySnapshot` for the `rpc` source (keeps `rpcSourceKey`).
pub fn map_rpc_snapshot(snapshot: &Value, now: i64) -> Value {
    let email = snapshot.get("accountEmail").and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
    let plan = snapshot.get("accountPlan").and_then(Value::as_str).unwrap_or("");
    let label = if plan.is_empty() { String::new() } else { antigravity_plan_label(plan) };
    let account_key = if !email.is_empty() {
        hash_key(&["antigravity", &email])
    } else {
        hash_key(&["antigravity", if plan.is_empty() { "default" } else { plan }])
    };
    let mut row = map_cli_snapshot(snapshot, "");
    row["accountKey"] = json!(account_key);
    row["accountLabel"] = json!(label);
    row["accountEmail"] = json!(email);
    row["source"] = json!("rpc");
    row["updatedAt"] = json!(iso_from_ms(now));
    row["rpcSourceKey"] = snapshot.get("sourceKey").cloned().unwrap_or(Value::Null);
    row
}

/// `rpcSourceKeyForAccount`.
fn rpc_source_key_for(state: &crate::provider::ProviderRuntimeState, detail: &str, account_key: &str) -> String {
    state
        .get(RPC_SOURCE_BINDINGS_STATE_KEY)
        .and_then(|b| b.as_array().cloned())
        .and_then(|b| {
            b.iter()
                .find(|e| e["key"] == format!("{detail}:{account_key}"))
                .map(|e| e["source"].as_str().unwrap_or("").to_string())
        })
        .unwrap_or_default()
}

/// `commitAcceptedReading`: bind an accepted RPC identity to the process
/// credential it came from (LRU of 16).
fn commit_rpc_binding(raw: &Value, row: &LimitProvider, state: &crate::provider::ProviderRuntimeState) {
    if row.source != "rpc"
        || row.account_key.is_empty()
        || raw.get("rpcSourceKey").is_none()
        || row.source_detail.is_empty()
    {
        return;
    }
    let source = raw["rpcSourceKey"].as_str().unwrap_or("").to_string();
    let mut bindings: Vec<Value> = match state.get(RPC_SOURCE_BINDINGS_STATE_KEY) {
        Some(Value::Array(a)) => a,
        _ if source.is_empty() => return,
        _ => Vec::new(),
    };
    let key = format!("{}:{}", row.source_detail, row.account_key);
    bindings.retain(|e| e["key"] != key);
    if source.is_empty() {
        if bindings.is_empty() {
            state.remove(RPC_SOURCE_BINDINGS_STATE_KEY);
        } else {
            state.set(RPC_SOURCE_BINDINGS_STATE_KEY, Value::Array(bindings));
        }
        return;
    }
    bindings.retain(|e| e["source"] != source);
    bindings.push(json!({ "key": key, "source": source }));
    while bindings.len() > RPC_SOURCE_BINDINGS_MAX_ENTRIES {
        bindings.remove(0);
    }
    state.set(RPC_SOURCE_BINDINGS_STATE_KEY, Value::Array(bindings));
}

/// `anonymousRpcRemoval`: an identified reading from the same process
/// credential replaces the anonymous row it used to report.
fn anonymous_rpc_removal(
    reading: &Value,
    options: &ProbeOptions,
    state: &crate::provider::ProviderRuntimeState,
) -> Option<Value> {
    let source_key = reading.get("rpcSourceKey").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    if reading["accountEmail"].as_str().unwrap_or("").is_empty() || reading["status"] != "ok" {
        return None;
    }
    let detail = reading["sourceDetail"].as_str().unwrap_or("");
    let previous = options.previous_limits.iter().find(|row| {
        row.provider == "antigravity"
            && row.source == "rpc"
            && row.account_email.is_empty()
            && row.source_detail == detail
            && !row.account_key.is_empty()
            && rpc_source_key_for(state, &row.source_detail, &row.account_key) == source_key
    })?;
    Some(json!({ "provider": "antigravity", "accountKey": previous.account_key, "removed": true,
        "replacementAccount": { "accountKey": reading["accountKey"] } }))
}

fn retire_local_source(row: &Value, source: &str, previous: &[LimitProvider]) -> Vec<Value> {
    if row["status"] != "ok" {
        return Vec::new();
    }
    let key = row["accountKey"].as_str().unwrap_or("");
    previous
        .iter()
        .filter(|old| old.provider == "antigravity" && old.source == source && !old.account_key.is_empty() && old.account_key != key)
        .map(|old| json!({ "provider": "antigravity", "accountKey": old.account_key, "removed": true, "replacementAccount": { "accountKey": key } }))
        .collect()
}

/// `fetchAntigravityLimits`, with the CLI reader injected.
pub fn fetch_antigravity_limits(
    options: &ProbeOptions,
    ctx: &ProbeContext,
    read_cli: &dyn Fn() -> Result<Option<Value>, ProbeError>,
    probe: &dyn Fn() -> Result<Value, ProbeFailure>,
) -> Result<Vec<Value>, ProbeError> {
    let quota_source = normalize_quota_source(options.settings.get("antigravityQuotaSource"));
    let scoped = options.refresh_scope.as_ref().is_some_and(|s| s.provider == "antigravity");
    let previous = &options.previous_limits;
    // Managed OAuth accounts come only from the (unported) login flow.
    let has_accounts = false;
    if quota_source == "cli" && scoped {
        return Ok(Vec::new());
    }
    if quota_source == "cli" || (quota_source == "auto" && !has_accounts && !scoped) {
        let mut cli_status = LimitStatus::NotConfigured;
        match read_cli() {
            Ok(Some(snapshot)) => {
                let device = options.device_id.clone().filter(|d| !d.is_empty()).unwrap_or_else(default_device_id);
                let reading = map_cli_snapshot(&snapshot, &device);
                let mut rows = vec![reading.clone()];
                rows.extend(retire_local_source(&reading, "cli", previous));
                return Ok(rows);
            }
            Ok(None) => {}
            Err(e) if e.is_abort() => return Err(e),
            Err(e) => {
                ctx.note_failure(&e, "cli", "cli-quota");
                cli_status = e.provider_status();
            }
        }
        let stale = previous
            .iter()
            .find(|r| r.provider == "antigravity" && r.source == "cli" && !r.windows.is_empty())
            .and_then(|r| {
                let mut v = serde_json::to_value(r).ok()?;
                v["status"] = json!("unavailable");
                Some(v)
            });
        if quota_source == "cli" {
            return Ok(vec![
                stale.unwrap_or_else(|| status_row("antigravity", cli_status, json!({ "source": "cli" }))),
            ]);
        }
        // `auto` without accounts: the running language server's RPC.
        let now = tm_core::limits::util::now_ms();
        return match probe() {
            Ok(snapshot) => {
                let reading = map_rpc_snapshot(&snapshot, now);
                if let Some(stale) = stale.filter(|_| reading["status"] != "ok") {
                    return Ok(vec![stale]);
                }
                let removal = anonymous_rpc_removal(&reading, options, &ctx.runtime_state);
                let mut rows = vec![reading.clone()];
                rows.extend(retire_local_source(&reading, "cli", previous));
                rows.extend(removal);
                Ok(rows)
            }
            Err(failure) => {
                if failure.error.is_abort() || ctx.cancel.is_cancelled() {
                    return Err(failure.error);
                }
                let base = |status: LimitStatus, extra: Value| status_row("antigravity", status, extra);
                let mut status = failure.error.provider_status();
                if failure.source_failures.is_empty() {
                    ctx.note_failure(&failure.error, "rpc", &failure.error.stage);
                } else {
                    for (_, source, cause) in &failure.source_failures {
                        ctx.note_failure(cause, source, &cause.stage);
                    }
                    let mine: Vec<&LimitProvider> = previous.iter().filter(|r| r.provider == "antigravity").collect();
                    let rows: Vec<Value> = mine
                        .iter()
                        .filter(|r| r.source == "rpc" && !r.account_key.is_empty())
                        .map(|r| {
                            let key = rpc_source_key_for(&ctx.runtime_state, &r.source_detail, &r.account_key);
                            let cause = failure.source_failures.iter().find(|(k, _, _)| !key.is_empty() && *k == key);
                            let status = cause.map(|(_, _, e)| e.provider_status()).unwrap_or(LimitStatus::Unavailable);
                            base(status, json!({ "source": "rpc", "accountKey": r.account_key, "accountLabel": r.account_label,
                                "accountEmail": r.account_email, "sourceDetail": r.source_detail, "updatedAt": iso_from_ms(now) }))
                        })
                        .collect();
                    if !rows.is_empty() {
                        return Ok(stale.into_iter().chain(rows).collect());
                    }
                    if mine.iter().any(|r| !r.windows.is_empty()) {
                        status = LimitStatus::Unavailable;
                    }
                }
                Ok(vec![
                    stale.unwrap_or_else(|| base(status, json!({ "source": "rpc", "updatedAt": iso_from_ms(now) }))),
                ])
            }
        };
    }
    // OAuth (or auto with accounts): no managed accounts are available.
    let mut providers: Vec<Value> = Vec::new();
    if !scoped {
        if previous.iter().any(|r| r.provider == "antigravity" && r.source == "cli" && r.account_key.is_empty()) {
            providers.push(json!({ "provider": "antigravity", "source": "cli", "removed": true }));
        }
        providers.extend(
            previous
                .iter()
                .filter(|r| r.provider == "antigravity" && r.source == "cli" && !r.account_key.is_empty())
                .map(|r| json!({ "provider": "antigravity", "accountKey": r.account_key, "removed": true })),
        );
    }
    Ok(providers)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_probe() -> Result<Value, ProbeFailure> {
        panic!("the cli source never probes the language server")
    }
    use crate::http::FixtureTransport;
    use tm_core::limits::normalize_limit_provider;

    #[test]
    fn quota_summary() {
        let windows = quota_summary_windows(&json!({ "response": { "groups": [
            { "displayName": "Claude and GPT models", "buckets": [
                { "bucketId": "3p-weekly", "displayName": "Weekly Limit", "remaining": { "remainingFraction": 0.64 }, "resetTime": "2026-06-20T00:39:54Z" },
                { "bucketId": "3p-5h", "displayName": "Five Hour Limit", "remaining": { "remainingFraction": 0.73 }, "resetTime": "2026-06-15T12:52:10Z" }] },
            { "displayName": "Gemini Models", "buckets": [
                { "bucketId": "gemini-weekly", "displayName": "Weekly Limit", "remaining": { "case": "remainingFraction", "value": 0.82 } },
                { "bucketId": "gemini-5h", "displayName": "Five Hour Limit", "remainingFraction": 0.91, "description": "Refreshes in four hours." }] }
        ] } }));
        let summary: Vec<(String, String, Option<f64>)> = windows
            .iter()
            .map(|w| {
                (
                    w["name"].as_str().unwrap().into(),
                    w["kind"].as_str().unwrap().into(),
                    w["remainingFraction"].as_f64(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                ("Gemini 5-hour".into(), "session".into(), Some(0.91)),
                ("Gemini weekly".into(), "weekly".into(), Some(0.82)),
                ("Claude/GPT 5-hour".into(), "session".into(), Some(0.73)),
                ("Claude/GPT weekly".into(), "weekly".into(), Some(0.64)),
            ]
        );
        assert_eq!(windows[0]["resetDescription"], "Refreshes in four hours.");
        assert_eq!(windows[2]["resetTime"], "2026-06-15T12:52:10.000Z");
        let windows = quota_summary_windows(&json!({ "groups": [{ "displayName": "Gemini Models", "buckets": [
            { "window": "5h", "displayName": "Five Hour Limit Remaining", "remaining": { "remainingFraction": 0.75 } },
            { "window": "weekly", "displayName": "Weekly Limit Remaining", "remainingFraction": 0.5, "disabled": true },
            { "bucketId": "gemini-session-history", "displayName": "Session History", "remainingFraction": 0.25 }] }] }));
        assert_eq!(
            windows.iter().map(|w| w["name"].as_str().unwrap()).collect::<Vec<_>>(),
            ["Gemini 5-hour", "Gemini weekly"]
        );
        assert_eq!((windows[1]["remainingFraction"].is_null(), windows[1]["showMeter"].as_bool()), (true, Some(false)));
        assert_eq!(quota_group_name(Some(&json!("Claude & GPT"))), "Claude/GPT");
        assert_eq!(quota_group_name(Some(&json!("Gemini 4 Argon"))), "Gemini 4 Argon");
        assert_eq!(quota_group_name(None), "Quota");
        let long = quota_group_name(Some(&json!("An extremely long model group name here")));
        assert!(long.len() <= 25 && long.contains('-'), "{long}");
    }

    fn cli_report() -> String {
        json!({ "status": "SUCCESS", "num_turns": 0, "command": { "data": { "groups": [{ "name": "Gemini Models", "buckets": [{ "window": "weekly", "remaining_fraction": 0.75 }] }] } } }).to_string()
    }

    #[test]
    fn cli_parse_and_fetch() {
        let snapshot = parse_cli_usage(&cli_report()).unwrap().unwrap();
        assert_eq!(snapshot["windows"][0]["name"], "Gemini weekly");
        assert!(
            parse_cli_usage(
                &json!({ "status": "SUCCESS", "num_turns": 1, "command": { "data": { "groups": [] } } }).to_string()
            )
            .unwrap()
            .is_none()
        );
        assert!(parse_cli_usage("nope").is_err());
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let previous = json!({ "provider": "antigravity", "source": "cli", "accountKey": "old", "status": "ok",
            "windows": [{ "kind": "weekly", "label": "Gemini weekly", "usedPercent": 10 }] });
        let mut o = ProbeOptions {
            device_id: Some("dev-1".into()),
            previous_limits: vec![normalize_limit_provider(&previous).unwrap()],
            ..Default::default()
        };
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Ok(Some(snapshot.clone())), &no_probe).unwrap();
        let row = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((row.status, row.source.as_str()), (LimitStatus::Ok, "cli"));
        assert_eq!(row.account_key, hash_key(&["antigravity", "agy-cli", "dev-1"]));
        assert_eq!(row.windows[0].used_percent, Some(25.0));
        assert_eq!(rows[1]["accountKey"], "old");
        // A failure keeps the previous CLI reading as unavailable.
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Err(ProbeError::unavailable("timeout")), &no_probe).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["accountKey"].as_str()), (Some("unavailable"), Some("old")));
        let rows = fetch_antigravity_limits(&ProbeOptions::default(), &ctx, &|| Ok(None), &no_probe).unwrap();
        assert_eq!((rows[0]["source"].as_str(), rows[0]["status"].as_str()), (Some("cli"), Some("notConfigured")));
        let rows =
            fetch_antigravity_limits(&ProbeOptions::default(), &ctx, &|| Err(ProbeError::unavailable("x")), &no_probe)
                .unwrap();
        assert_eq!(rows[0]["status"], "unavailable");
        o.settings.insert("antigravityQuotaSource".into(), json!("oauth"));
        let rows = fetch_antigravity_limits(&o, &ctx, &|| panic!("oauth mode never runs the CLI"), &no_probe).unwrap();
        assert_eq!(rows, vec![json!({ "provider": "antigravity", "accountKey": "old", "removed": true })]);
        assert!(declaration().validate().is_ok());
        assert!(!default_device_id().is_empty());
    }

    #[test]
    fn process_lines_and_kinds() {
        let ide = "4242 /Applications/Antigravity IDE.app/Contents/Resources/app/extensions/antigravity/bin/language_server_macos_arm --csrf_token abc --extension_server_port 5000 --extension_server_csrf_token ext";
        let info = parse_process_line(ide, None).unwrap();
        assert_eq!((info.pid, info.kind, info.csrf_token.as_str()), (4242, "ide", "abc"));
        assert_eq!((info.extension_port, info.extension_csrf_token.as_deref()), (Some(5000), Some("ext")));
        let app = "7 /Applications/Antigravity.app/Contents/Resources/bin/language_server_macos --app_data_dir antigravity --csrf_token t";
        assert_eq!(parse_process_line(app, None).unwrap().kind, "app");
        // A plain CLI language server needs no token; hub mode does.
        assert_eq!(parse_process_line("9 /usr/local/bin/agy language_server", None).unwrap().kind, "cli");
        assert!(parse_process_line("9 /usr/local/bin/agy --hub --hub-port 7000", None).is_none());
        let hub = parse_process_line("9 /usr/local/bin/agy --hub --hub-port 7000 --csrf_token h", None).unwrap();
        assert_eq!(hub.hub_port, Some(7000));
        assert!(antigravity_process_kind("/opt/imagytool/language_server").is_none());
        assert_eq!(
            command_for_matching("\"C:\\Program Files\\Antigravity\\language_server.exe\" --x"),
            "c:\\program files\\antigravity\\language_server.exe --x"
        );
        // Desktop hub descriptors supply the token for a hub-bridged app.
        let dir = std::env::temp_dir().join(format!("tm-ag-hub-{}", std::process::id()));
        let daemon = dir.join(".gemini").join("antigravity").join("daemon");
        std::fs::create_dir_all(&daemon).unwrap();
        std::fs::write(
            daemon.join("hub_6100.json"),
            json!({ "pid": 77, "httpPort": 6100, "csrfToken": "0123456789abcdef0123456789abcdef" }).to_string(),
        )
        .unwrap();
        std::fs::write(
            daemon.join("hub_6200.json"),
            json!({ "pid": 78, "httpPort": 9999, "csrfToken": "0123456789abcdef0123456789abcdef" }).to_string(),
        )
        .unwrap();
        let hubs = read_desktop_hubs(&dir);
        assert_eq!(hubs.len(), 1);
        let line = "77 /Applications/Antigravity.app/Contents/Resources/bin/language_server --app_data_dir antigravity --read_host_bridge_token_from_stdin";
        let info = parse_process_line(line, Some(&hubs)).unwrap();
        assert_eq!((info.desktop_rpc_port, info.csrf_token.len()), (Some(6100), 32));
        assert_eq!(
            endpoint_candidates(&info, &[6100, 6101]),
            vec![Endpoint { scheme: "http", port: 6100, csrf_token: info.csrf_token.clone(), desktop_pid: Some(77) }]
        );
        assert!(endpoint_candidates(&info, &[6101]).is_empty());
        let text = format!("{app}\n{ide}\n1 /bin/zsh\n");
        let infos = process_infos_from_text(&text, None).unwrap();
        assert_eq!(infos.iter().map(|i| i.kind).collect::<Vec<_>>(), ["app", "ide"]);
        assert_eq!(
            process_infos_from_text(
                "5 /Applications/Antigravity.app/x/language_server --app_data_dir antigravity",
                None
            )
            .unwrap_err()
            .status,
            "unavailable"
        );
        assert_eq!(process_infos_from_text("1 /bin/zsh", None).unwrap_err().status, "notConfigured");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn summary_body() -> Value {
        json!({ "response": { "groups": [{ "displayName": "Gemini Models", "buckets": [
            { "bucketId": "gemini-5h", "remainingFraction": 0.6 }, { "bucketId": "gemini-weekly", "remainingFraction": 0.9 }] }] } })
    }

    #[test]
    fn probe_prefers_kind_order_and_reads_identity() {
        let infos = vec![
            ProcessInfo { pid: 2, kind: "ide", csrf_token: "ide".into(), ..Default::default() },
            ProcessInfo { pid: 3, kind: "app", csrf_token: "app".into(), ..Default::default() },
        ];
        let calls = std::cell::RefCell::new(Vec::new());
        let cancel = crate::probe::CancelToken::new();
        let deps = ProbeDeps {
            detect: Box::new(|_| Ok(infos.clone())),
            ports: Box::new(|pid, _, _| Ok(vec![if pid == 3 { 4300 } else { 4200 }])),
            call: Box::new(|ep, method, _, _| {
                calls.borrow_mut().push((ep.scheme, ep.port, method.to_string()));
                match (ep.scheme, method) {
                    ("https", _) => Err(ProbeError::unavailable("tls")),
                    (_, "GetUnleashData") => {
                        Err(ProbeError::new(LimitStatus::Unavailable, "404").with_http_status(404))
                    }
                    (_, "RetrieveUserQuotaSummary") => Ok(summary_body()),
                    (_, "GetUserStatus") => Ok(
                        json!({ "userStatus": { "email": " Me@Example.com ", "userTier": { "name": "Google AI Pro" } } }),
                    ),
                    _ => unreachable!(),
                }
            }),
            cancel: &cancel,
            timeout_ms: 5_000,
        };
        let snapshot = probe_language_server(&deps).unwrap();
        assert_eq!(snapshot["sourceDetail"], "app");
        assert_eq!(snapshot["accountEmail"], "Me@Example.com");
        assert_eq!(snapshot["sourceKey"], hash_key(&["antigravity-rpc", "app", "3", "app"]));
        assert!(calls.borrow().iter().all(|(_, port, _)| *port == 4300), "the app source answered first");
        let row = map_rpc_snapshot(&snapshot, 0);
        let p = normalize_limit_provider(&row).unwrap();
        assert_eq!(
            (p.source.as_str(), p.source_detail.as_str(), p.account_email.as_str()),
            ("rpc", "app", "me@example.com")
        );
        assert_eq!(p.account_key, hash_key(&["antigravity", "me@example.com"]));
        assert_eq!(p.account_label, "Pro");
        assert_eq!(p.windows.len(), 2);
    }

    #[test]
    fn auto_source_falls_back_to_rpc_and_attributes_failures() {
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let mut o = ProbeOptions::default();
        o.settings.insert("antigravityQuotaSource".into(), json!("auto"));
        let snapshot = json!({ "accountEmail": "a@b.co", "accountPlan": null, "sourceDetail": "cli", "sourceKey": "k1",
            "windows": quota_summary_windows(&summary_body()) });
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Ok(None), &|| Ok(snapshot.clone())).unwrap();
        assert_eq!((rows[0]["source"].as_str(), rows[0]["status"].as_str()), (Some("rpc"), Some("ok")));
        let p = normalize_limit_provider(&rows[0]).unwrap();
        AntigravityLimits::new().commit_accepted_reading(&rows[0], &p, &ctx.runtime_state);
        assert_eq!(rpc_source_key_for(&ctx.runtime_state, "cli", &p.account_key), "k1");
        // A per-process failure keeps the bound identity with its own status.
        o.previous_limits = vec![p.clone()];
        let failure = ProbeFailure {
            error: ProbeError::unauthorized("csrf"),
            source_failures: vec![("k1".into(), "cli", ProbeError::unauthorized("csrf"))],
        };
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Ok(None), &|| Err(failure.clone())).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0]["accountKey"].as_str(), rows[0]["status"].as_str()),
            (Some(p.account_key.as_str()), Some("unauthorized"))
        );
        // Nothing running and nothing remembered.
        let rows = fetch_antigravity_limits(
            &ProbeOptions { settings: o.settings.clone(), ..Default::default() },
            &ctx,
            &|| Ok(None),
            &|| Err(ProbeFailure { error: ProbeError::not_configured("not running"), source_failures: Vec::new() }),
        )
        .unwrap();
        assert_eq!((rows[0]["source"].as_str(), rows[0]["status"].as_str()), (Some("rpc"), Some("notConfigured")));
    }

    #[test]
    fn plain_http_exchange_over_a_socket() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap();
            let req = String::from_utf8_lossy(&buf[..n]).to_string();
            s.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"ok\":1\r\n1\r\n}\r\n0\r\n\r\n")
                .unwrap();
            req
        });
        let ctx = ProbeContext::for_test(Env::new(), FixtureTransport::new());
        let ep = Endpoint { scheme: "http", port, csrf_token: "tok".into(), desktop_pid: None };
        let reply = call_ls(&ctx, &ep, "GetUnleashData", &json!({}), 2_000).unwrap();
        assert_eq!(reply, json!({ "ok": 1 }));
        let req = server.join().unwrap();
        assert!(req.starts_with("POST /exa.language_server_pb.LanguageServerService/GetUnleashData HTTP/1.1"));
        assert!(req.contains("x-codeium-csrf-token: tok"));
    }

    #[cfg(unix)]
    #[test]
    fn cli_launcher_versions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("tm-agy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let env: Env =
            [("PATH".to_string(), dir.display().to_string()), ("HOME".to_string(), dir.display().to_string())].into();
        let ctx = ProbeContext::for_test(env, FixtureTransport::new());
        assert!(read_antigravity_cli_quota(&ctx, false).unwrap().is_none());
        let script = dir.join("agy");
        for (version, expected_args) in
            [("1.5.22", "usage --json"), ("1.5.21", "-p /usage --output-format json --log-file /dev/null")]
        {
            let body = format!(
                "#!/bin/sh\n[ \"$1\" = --version ] && {{ echo {version}; exit 0; }}\n[ \"$*\" = \"{expected_args}\" ] && [ \"$AGY_CLI_DISABLE_AUTO_UPDATE\" = true ] || exit 4\necho '{}'\n",
                cli_report()
            );
            std::fs::write(&script, body).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
            let snapshot = read_antigravity_cli_quota(&ctx, false).unwrap().unwrap();
            assert_eq!(snapshot["sourceDetail"], "cli", "{version}");
        }
        std::fs::write(&script, "#!/bin/sh\necho 1.1.10\n").unwrap();
        assert!(read_antigravity_cli_quota(&ctx, false).unwrap().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
