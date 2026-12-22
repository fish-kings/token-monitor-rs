//! Antigravity limits (upstream `src/shared/providers/antigravity/{account,limits,cliQuota,quotaSource}.js`
//! and the quota-summary parser of `probe.js`).
//!
//! Ported: the default `cli` quota source — the native `agy` launcher's
//! `usage --json` report (or `-p /usage` before 1.5.22; refused before
//! 1.1.11), run with stdin closed, auto-update disabled and 3 s / 20 s
//! bounds — its mapping (device-scoped CLI identity), stale-CLI retention on
//! failure, and the retirement of previous CLI identities.
//!
//! Not ported: the local language-server RPC probe (`probe.js` process and
//! port discovery, CSRF calls) and the managed Google OAuth accounts
//! (`oauth.js`: browser login, token refresh of this app's own managed
//! credentials, remote quota). With no managed accounts the `oauth` source
//! yields no rows, and `auto` reads the CLI (whose RPC fallback reports the
//! CLI's status instead).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, iso_from_ms, parse_iso_ms};
use tm_core::limits::{LimitProvider, LimitStatus};

use super::group_a_util::status_row;
use super::helpers::{ProcessSpec, run_process};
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
        fetch_antigravity_limits(options, ctx, &|| read_antigravity_cli_quota(ctx, system_dirs))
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
    let mut env = (*ctx.env).clone();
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
        return Ok(vec![stale.unwrap_or_else(|| status_row("antigravity", cli_status, json!({ "source": "cli" })))]);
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
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Ok(Some(snapshot.clone()))).unwrap();
        let row = normalize_limit_provider(&rows[0]).unwrap();
        assert_eq!((row.status, row.source.as_str()), (LimitStatus::Ok, "cli"));
        assert_eq!(row.account_key, hash_key(&["antigravity", "agy-cli", "dev-1"]));
        assert_eq!(row.windows[0].used_percent, Some(25.0));
        assert_eq!(rows[1]["accountKey"], "old");
        // A failure keeps the previous CLI reading as unavailable.
        let rows = fetch_antigravity_limits(&o, &ctx, &|| Err(ProbeError::unavailable("timeout"))).unwrap();
        assert_eq!((rows[0]["status"].as_str(), rows[0]["accountKey"].as_str()), (Some("unavailable"), Some("old")));
        let rows = fetch_antigravity_limits(&ProbeOptions::default(), &ctx, &|| Ok(None)).unwrap();
        assert_eq!((rows[0]["source"].as_str(), rows[0]["status"].as_str()), (Some("cli"), Some("notConfigured")));
        let rows =
            fetch_antigravity_limits(&ProbeOptions::default(), &ctx, &|| Err(ProbeError::unavailable("x"))).unwrap();
        assert_eq!(rows[0]["status"], "unavailable");
        o.settings.insert("antigravityQuotaSource".into(), json!("oauth"));
        let rows = fetch_antigravity_limits(&o, &ctx, &|| panic!("oauth mode never runs the CLI")).unwrap();
        assert_eq!(rows, vec![json!({ "provider": "antigravity", "accountKey": "old", "removed": true })]);
        assert!(declaration().validate().is_ok());
        assert!(!default_device_id().is_empty());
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
