//! Kiro limits (upstream `src/shared/providers/kiro/{account,limits}.js`).
//!
//! Ported: `kiro-cli chat --no-interactive --agent-engine=v2 /usage` (no PTY,
//! stdin closed, `TERM=xterm-256color`, 20 s bound), the unpinned retry for
//! CLIs without `--agent-engine`, the v1 legacy-UI retry for the v2
//! plan-only summary, binary resolution (`TOKEN_MONITOR_KIRO_COMMAND`,
//! `PATH`, known install locations), and the report parser (plan name,
//! credits bar/ratio, reset date, bonus credits, overages, managed plans,
//! signed-out markers). The child runs under `resolveLimitsCliEnv`
//! ([`crate::cli_env`]: app / macOS system proxy).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use chrono::{Datelike, Local, NaiveDate, TimeZone};
use regex::Regex;
use serde_json::{Value, json};
use tm_core::limits::util::{hash_key, now_ms};

use super::group_b_util::{clamp_percent, iso_ms};
use super::helpers::{ProcessOutput, ProcessSpec, platform, run_process};
use crate::Env;
use crate::accounts::{AccountDeclaration, AccountSource, SourceKind, SourceRelation};
use crate::error::ProbeError;
use crate::provider::{LimitsProvider, ProbeContext, ProbeOptions};

const DAY_MS: f64 = 24.0 * 60.0 * 60.0 * 1000.0;
const KIRO_CLI_TIMEOUT: Duration = Duration::from_secs(20);
const LOGIN_MARKERS: [&str; 5] =
    ["not logged in", "login required", "failed to initialize auth portal", "kiro-cli login", "oauth error"];

/// The Kiro provider.
#[derive(Default)]
pub struct KiroLimits;

impl KiroLimits {
    pub fn new() -> Self {
        KiroLimits
    }
}

fn declaration() -> &'static AccountDeclaration {
    static DECL: OnceLock<AccountDeclaration> = OnceLock::new();
    DECL.get_or_init(|| {
        AccountDeclaration::new(
            "kiro",
            vec![AccountSource {
                id: "cli",
                kind: SourceKind::Cli,
                relation: SourceRelation::Single,
                products: &["kiro"],
            }],
        )
    })
}

impl LimitsProvider for KiroLimits {
    fn declaration(&self) -> &AccountDeclaration {
        declaration()
    }

    fn fetch(&self, _options: &ProbeOptions, ctx: &ProbeContext) -> Result<Vec<Value>, ProbeError> {
        let now = now_ms();
        let Some(binary) = existing_kiro_cli(&ctx.env, platform(), &|p: &Path| p.exists()) else {
            return Ok(vec![status_only("notConfigured", now)]);
        };
        let mut env = crate::cli_env::resolve_limits_cli_env(&ctx.env, &ctx.cancel)?;
        env.insert("TERM".into(), "xterm-256color".into());
        let mut spawn = |args: &[&str]| {
            run_process(
                &ProcessSpec {
                    command: &binary,
                    args: args.iter().map(|a| a.to_string()).collect(),
                    env: env.clone(),
                    cwd: None,
                    timeout: KIRO_CLI_TIMEOUT,
                    max_output: 1024 * 1024,
                },
                &ctx.cancel,
            )
        };
        let text = match run_kiro_usage_cli(&mut spawn) {
            Ok(t) => t,
            Err(e) if e.is_abort() => return Err(e),
            Err(e) if e.code == "ENOENT" => return Ok(vec![status_only("notConfigured", now)]),
            Err(_) => return Ok(vec![status_only("unavailable", now)]),
        };
        Ok(vec![map_kiro_output(&text, now)])
    }
}

fn re(pattern: &'static str, cell: &'static OnceLock<Regex>) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("valid regex"))
}

/// `stripAnsi` (CSI and OSC sequences).
pub fn strip_ansi(text: &str) -> String {
    static CSI: OnceLock<Regex> = OnceLock::new();
    static OSC: OnceLock<Regex> = OnceLock::new();
    let a = re(r"\x1b\[[0-9;?]*[ -/]*[@-~]", &CSI).replace_all(text, "");
    re(r"\x1b\].*?(?:\x07|\x1b\\)", &OSC).replace_all(&a, "").into_owned()
}

fn first_number(text: &str, pattern: &Regex) -> Option<f64> {
    pattern.captures(text).and_then(|c| c.get(1)).and_then(|m| m.as_str().parse::<f64>().ok())
}

/// `displayPlanName`: `KIRO FREE` → `Kiro Free`.
pub fn display_plan_name(plan: &str) -> String {
    let cleaned = plan.split_whitespace().collect::<Vec<_>>().join(" ");
    if !cleaned.to_lowercase().contains("kiro") {
        return cleaned;
    }
    cleaned
        .split(' ')
        .map(|w| {
            if w.to_uppercase() == "KIRO" {
                "Kiro".to_string()
            } else {
                let mut c = w.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c.as_str().to_lowercase().chars()).collect())
                    .unwrap_or_default()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn plan_tier_label(display: &str) -> String {
    static PREFIX: OnceLock<Regex> = OnceLock::new();
    let stripped = re(r"(?i)^Kiro\s+", &PREFIX).replace(display, "").trim().to_string();
    if stripped.is_empty() { display.to_string() } else { stripped }
}

fn local_midnight_iso(date: NaiveDate) -> Option<String> {
    let dt = Local.from_local_datetime(&date.and_hms_opt(0, 0, 0)?).earliest()?;
    iso_ms(dt.timestamp_millis() as f64)
}

/// `parseResetDate(raw, now)`: `YYYY-MM-DD` local midnight, or `MM/DD`
/// rolled to the next future occurrence.
pub fn parse_reset_date(raw: &str, now: i64) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() {
        return None;
    }
    if value.contains('-') {
        return local_midnight_iso(NaiveDate::parse_from_str(value, "%Y-%m-%d").ok()?);
    }
    let (m, d) = value.split_once('/')?;
    let (month, day): (u32, u32) = (m.parse().ok()?, d.parse().ok()?);
    let year = Local.timestamp_millis_opt(now).single()?.year();
    let at = |y: i32| -> Option<i64> {
        // JS `new Date(y, m-1, d)` rolls out-of-range days forward.
        let first = NaiveDate::from_ymd_opt(y, 1, 1)?;
        let base = first.checked_add_months(chrono::Months::new(month.checked_sub(1)?))?;
        let date = base.checked_add_days(chrono::Days::new(u64::from(day.checked_sub(1)?)))?;
        Local.from_local_datetime(&date.and_hms_opt(0, 0, 0)?).earliest().map(|d| d.timestamp_millis())
    };
    let mut candidate = at(year)?;
    if candidate <= now {
        candidate = at(year + 1)?;
    }
    iso_ms(candidate as f64)
}

/// The parsed report.
#[derive(Debug, Clone, PartialEq)]
pub struct KiroUsage {
    pub plan_name: String,
    pub display_plan_name: String,
    pub managed: bool,
    pub has_metrics: bool,
    pub credits_percent: f64,
    pub credits_used: f64,
    pub credits_total: f64,
    pub resets_at: Option<String>,
    /// `(used, total, expiryDays)`.
    pub bonus: Option<(f64, f64, Option<f64>)>,
    /// `(creditsUsed, estimatedCostUsd)`.
    pub overage: Option<(Option<f64>, Option<f64>)>,
}

fn parse_plan_name(text: &str) -> (String, bool) {
    static NEW: OnceLock<Regex> = OnceLock::new();
    static EST: OnceLock<Regex> = OnceLock::new();
    static LEGACY: OnceLock<Regex> = OnceLock::new();
    if let Some(c) = re(r"Plan:[ \t]*([^\n]+)", &NEW).captures(text) {
        return (c[1].trim().to_string(), true);
    }
    if let Some(c) = re(r"Estimated Usage[ \t]*\|[^\n|]*\|[ \t]*([A-Z][A-Z0-9 ]+)", &EST).captures(text) {
        return (c[1].trim().to_string(), false);
    }
    if let Some(c) = re(r"\|[ \t]*(KIRO[ \t]+\w+)", &LEGACY).captures(text) {
        return (c[1].trim().to_string(), false);
    }
    ("Kiro".into(), false)
}

fn parse_bonus(text: &str) -> Option<(f64, f64, Option<f64>)> {
    static LABEL: OnceLock<Regex> = OnceLock::new();
    static USED: OnceLock<Regex> = OnceLock::new();
    static SAME: OnceLock<Regex> = OnceLock::new();
    static EXPIRY: OnceLock<Regex> = OnceLock::new();
    if !re(r"(?i)bonus credits", &LABEL).is_match(text) {
        return None;
    }
    let caps = re(r"(?i)(\d+\.?\d*)\s*/\s*(\d+)\s+credits used", &USED)
        .captures(text)
        .or_else(|| re(r"(?i)Bonus credits:\s*(\d+\.?\d*)\s*/\s*(\d+)", &SAME).captures(text))?;
    let used: f64 = caps[1].parse().ok()?;
    let total: f64 = caps[2].parse().ok()?;
    if !used.is_finite() || !total.is_finite() || total <= 0.0 {
        return None;
    }
    Some((used, total, first_number(text, re(r"(?i)expires in (\d+) days?", &EXPIRY))))
}

fn parse_overages(text: &str) -> Option<(Option<f64>, Option<f64>)> {
    static STATUS: OnceLock<Regex> = OnceLock::new();
    static USED: OnceLock<Regex> = OnceLock::new();
    static COST: OnceLock<Regex> = OnceLock::new();
    let status = re(r"(?i)Overages:\s*([^\n]+)", &STATUS).captures(text).map(|c| c[1].to_string()).unwrap_or_default();
    if !status.trim().to_lowercase().starts_with("enabled") {
        return None;
    }
    Some((
        first_number(text, re(r"(?i)Credits used:\s*(\d+\.?\d*)", &USED)),
        first_number(text, re(r"(?i)Est\.?\s*cost:\s*\$?(\d+\.?\d*)\s*USD", &COST)),
    ))
}

/// `parseKiroUsage(rawOutput, now)`.
pub fn parse_kiro_usage(raw: &str, now: i64) -> Result<KiroUsage, ProbeError> {
    let stripped = strip_ansi(raw);
    let lowered = stripped.to_lowercase();
    if LOGIN_MARKERS.iter().any(|m| lowered.contains(m)) {
        return Err(ProbeError::not_configured("Kiro CLI is not logged in."));
    }
    if stripped.trim().is_empty() {
        return Err(ProbeError::unavailable("Kiro CLI returned no output."));
    }
    if lowered.contains("could not retrieve usage information") {
        return Err(ProbeError::unavailable("Kiro CLI could not retrieve usage information."));
    }
    let (plan_name, matched_new_format) = parse_plan_name(&stripped);
    let managed = lowered.contains("managed by admin") || lowered.contains("managed by organization");
    static BAR: OnceLock<Regex> = OnceLock::new();
    static COVERED: OnceLock<Regex> = OnceLock::new();
    static RESET: OnceLock<Regex> = OnceLock::new();
    let mut credits_percent = first_number(&stripped, re(r"█+\s*(\d+)%", &BAR));
    let matched_percent = credits_percent.is_some();
    let mut credits_used = 0.0;
    let mut credits_total = 50.0;
    let credits = re(r"\((\d+\.?\d*)\s+of\s+(\d+)\s+covered", &COVERED).captures(&stripped);
    let matched_credits = credits.is_some();
    if let Some(c) = &credits {
        credits_used = c[1].parse().unwrap_or(0.0);
        credits_total = c[2].parse().unwrap_or(0.0);
    }
    if !matched_percent && matched_credits && credits_total > 0.0 {
        credits_percent = Some(credits_used / credits_total * 100.0);
    }
    let display = display_plan_name(&plan_name);
    if matched_new_format && managed && !matched_percent && !matched_credits {
        return Ok(KiroUsage {
            plan_name,
            display_plan_name: display,
            managed: true,
            has_metrics: false,
            credits_percent: 0.0,
            credits_used: 0.0,
            credits_total: 0.0,
            resets_at: None,
            bonus: None,
            overage: None,
        });
    }
    if !matched_percent && !matched_credits {
        return Err(ProbeError::unavailable("Kiro CLI output format was not recognized."));
    }
    let reset_raw = re(r"resets on (\d{4}-\d{2}-\d{2}|\d{2}/\d{2})", &RESET)
        .captures(&stripped)
        .map(|c| c[1].to_string())
        .unwrap_or_default();
    Ok(KiroUsage {
        plan_name,
        display_plan_name: display,
        managed,
        has_metrics: true,
        credits_percent: credits_percent.filter(|p| p.is_finite()).map(clamp_percent).unwrap_or(0.0),
        credits_used,
        credits_total,
        resets_at: parse_reset_date(&reset_raw, now),
        bonus: parse_bonus(&stripped),
        overage: parse_overages(&stripped),
    })
}

/// `kiroCliCandidates(env, platform)`.
pub fn kiro_cli_candidates(env: &Env, platform: &str) -> Vec<String> {
    if let Some(cmd) = env.get("TOKEN_MONITOR_KIRO_COMMAND").filter(|v| !v.is_empty()) {
        return vec![cmd.clone()];
    }
    let mut out = Vec::new();
    if platform == "win32" {
        if let Some(local) = env.get("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            out.push(Path::new(local).join("Programs").join("Kiro").join("kiro-cli.exe").display().to_string());
        }
        out.push("C:\\Program Files\\Kiro\\kiro-cli.exe".to_string());
    } else {
        if let Some(home) = env.get("HOME").filter(|v| !v.is_empty()) {
            out.push(Path::new(home).join(".local").join("bin").join("kiro-cli").display().to_string());
        }
        for p in ["/opt/homebrew/bin/kiro-cli", "/usr/local/bin/kiro-cli", "/usr/bin/kiro-cli"] {
            out.push(p.to_string());
        }
    }
    super::helpers::unique_strings(out)
}

/// `existingKiroCli`: override, then `PATH`, then known locations.
pub fn existing_kiro_cli(env: &Env, platform: &str, exists: &dyn Fn(&Path) -> bool) -> Option<String> {
    if let Some(cmd) = env.get("TOKEN_MONITOR_KIRO_COMMAND").filter(|v| !v.is_empty()) {
        return Some(cmd.clone());
    }
    let names: &[&str] =
        if platform == "win32" { &["kiro-cli.exe", "kiro-cli.cmd", "kiro-cli"] } else { &["kiro-cli"] };
    let raw_path = env.get("PATH").or_else(|| env.get("Path")).cloned().unwrap_or_default();
    let sep = if platform == "win32" { ';' } else { ':' };
    for dir in raw_path.split(sep).filter(|d| !d.is_empty()) {
        for name in names {
            let full = PathBuf::from(dir).join(name);
            if exists(&full) {
                return Some(full.display().to_string());
            }
        }
    }
    kiro_cli_candidates(env, platform).into_iter().find(|c| exists(Path::new(c)))
}

fn is_v2_usage_summary(text: &str) -> bool {
    static SUMMARY: OnceLock<Regex> = OnceLock::new();
    static BAR: OnceLock<Regex> = OnceLock::new();
    static COVERED: OnceLock<Regex> = OnceLock::new();
    let s = strip_ansi(text);
    re(r"(?im)Plan:[^\n]*\|\s*\d+\s+usage breakdowns?\s*$", &SUMMARY).is_match(&s)
        && !re(r"█+\s*\d+%", &BAR).is_match(&s)
        && !re(r"(?i)\(\d+\.?\d*\s+of\s+\d+\s+covered", &COVERED).is_match(&s)
}

fn should_retry_without_engine(out: &ProcessOutput) -> bool {
    if out.code == Some(0) {
        return false;
    }
    static UNKNOWN: OnceLock<Regex> = OnceLock::new();
    static CONFLICT: OnceLock<Regex> = OnceLock::new();
    let text = strip_ansi(&format!("{}\n{}", out.stdout, out.stderr));
    re(
        r#"(?m)^error: (?:unexpected argument|unrecognized option|unknown option) ['"]?--agent-engine(?:=v2)?(?:['"\s]|$)"#,
        &UNKNOWN,
    )
    .is_match(&text)
        || re(r"(?m)^(?:error: )?(?:Conflicting options: )?--legacy-ui cannot be used with --agent-engine=v2(?:[.\s]|$)", &CONFLICT)
            .is_match(&text)
}

fn output_text(out: ProcessOutput) -> String {
    if out.stdout.trim().is_empty() { out.stderr } else { out.stdout }
}

/// `runKiroUsageCli`: pinned v2, unpinned retry, v1 legacy-UI retry.
pub fn run_kiro_usage_cli(
    spawn: &mut dyn FnMut(&[&str]) -> Result<ProcessOutput, ProbeError>,
) -> Result<String, ProbeError> {
    let pinned = spawn(&["chat", "--no-interactive", "--agent-engine=v2", "/usage"])?;
    let retry = should_retry_without_engine(&pinned);
    let mut output = output_text(pinned);
    if retry {
        output = output_text(spawn(&["chat", "--no-interactive", "/usage"])?);
    }
    if !is_v2_usage_summary(&output) {
        return Ok(output);
    }
    Ok(output_text(spawn(&["chat", "--no-interactive", "--agent-engine=v1", "--legacy-ui", "/usage"])?))
}

fn status_only(status: &str, now: i64) -> Value {
    json!({ "provider": "kiro", "accountKey": "", "accountLabel": "", "source": "cli", "status": status,
        "updatedAt": iso_ms(now as f64), "windows": [] })
}

/// The `fetchKiroLimits` mapping of one report.
pub fn map_kiro_output(text: &str, now: i64) -> Value {
    let parsed = match parse_kiro_usage(text, now) {
        Ok(p) => p,
        Err(e) => return status_only(e.provider_status().as_str(), now),
    };
    let mut windows = Vec::new();
    if parsed.has_metrics {
        let mut w = json!({ "kind": "billing", "label": "Credits", "usedPercent": parsed.credits_percent,
            "used": parsed.credits_used, "limit": parsed.credits_total, "resetsAt": parsed.resets_at });
        if parsed.resets_at.is_some() {
            w["boundaryKind"] = json!("reset");
        }
        windows.push(w);
    }
    if let Some((used, total, expiry_days)) = parsed.bonus {
        let expiry = expiry_days.and_then(|d| iso_ms(now as f64 + d * DAY_MS));
        let mut w = json!({ "kind": "billing", "label": "Bonus", "usedPercent": clamp_percent(used / total * 100.0),
            "used": used, "limit": total, "resetsAt": expiry });
        if expiry.is_some() {
            w["boundaryKind"] = json!("expiry");
        }
        windows.push(w);
    }
    if let Some((credits_used, cost)) = parsed.overage
        && (credits_used.is_some() || cost.is_some())
    {
        windows.push(json!({ "kind": "billing", "label": "Overage", "showMeter": false, "used": credits_used, "remaining": cost }));
    }
    json!({ "provider": "kiro", "accountKey": hash_key(&["kiro", "default"]),
        "accountLabel": plan_tier_label(&parsed.display_plan_name), "source": "cli", "status": "ok",
        "updatedAt": iso_ms(now as f64), "windows": windows })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::limits::normalize_limit_provider;
    use tm_core::limits::util::parse_iso_ms;

    const LEGACY_BASIC: &str = "| KIRO FREE                                          |\n████████████████████████████████████████████████████ 25%\n(12.50 of 50 covered in plan), resets on 01/15";
    const LEGACY_BONUS: &str = "| KIRO PRO                                           |\n████████████████████████████████████████████████████ 80%\n(40.00 of 50 covered in plan), resets on 02/01\nBonus credits: 5.00/10 credits used, expires in 7 days";
    const BOXED: &str = "┃                                                          | KIRO FREE      ┃\n┃ Monthly credits:                                                          ┃\n┃ ████████████████████████████████████████ 100% (resets on 01/01)          ┃\n┃                              (0.00 of 50 covered in plan)                 ┃\n┃ Bonus credits:                                                            ┃\n┃ 0.00/100 credits used, expires in 88 days                                 ┃";
    const ANSI: &str = "\x1b[32m| KIRO FREE                                          |\x1b[0m\n\x1b[38;5;11m████████████████████████████████████████████████████\x1b[0m 50%\n(25.00 of 50 covered in plan), resets on 03/15";
    const OVERAGE: &str = "| KIRO PRO                                           |\n████████████████████████████████████████████████████ 100%\n(50.00 of 50 covered in plan), resets on 02/01\nOverages: enabled\nCredits used: 12.50\nEst. cost: $3.20 USD";
    const MANAGED: &str =
        "Plan: Q Developer Pro\nYour plan is managed by admin\n\nTip: to see context window usage, run /context";
    const V2_SUMMARY: &str = "Plan: KIRO POWER | 1 usage breakdowns";
    const V2_ESTIMATED: &str = "Estimated Usage | resets on 2026-12-01 | KIRO STUDENT\nCredits (16.27 of 1000 covered in plan), 1.6%\nManage your plan at https://app.kiro.dev/account/usage";
    const UNKNOWN_FLAG: &str = "error: unexpected argument '--agent-engine' found\n\n  tip: to pass '--agent-engine' as a value, use '-- --agent-engine'\n\nUsage: kiro-cli chat [OPTIONS] [INPUT]";

    fn now() -> i64 {
        parse_iso_ms("2026-06-01T00:00:00Z").unwrap()
    }

    #[test]
    fn parses_reports() {
        let p = parse_kiro_usage(LEGACY_BASIC, now()).unwrap();
        assert_eq!((p.plan_name.as_str(), p.display_plan_name.as_str()), ("KIRO FREE", "Kiro Free"));
        assert_eq!((p.credits_percent, p.credits_used, p.credits_total, p.has_metrics), (25.0, 12.5, 50.0, true));
        assert_eq!(p.bonus, None);
        assert!(p.resets_at.is_some());
        let p = parse_kiro_usage(LEGACY_BONUS, now()).unwrap();
        assert_eq!(
            (p.plan_name.as_str(), p.credits_percent, p.bonus),
            ("KIRO PRO", 80.0, Some((5.0, 10.0, Some(7.0))))
        );
        let p = parse_kiro_usage(BOXED, now()).unwrap();
        assert_eq!(
            (p.plan_name.as_str(), p.credits_percent, p.bonus),
            ("KIRO FREE", 100.0, Some((0.0, 100.0, Some(88.0))))
        );
        assert_eq!(
            parse_kiro_usage("| KIRO FREE |\n(12.50 of 50 covered in plan), resets on 01/15", now())
                .unwrap()
                .credits_percent,
            25.0
        );
        let p = parse_kiro_usage(ANSI, now()).unwrap();
        assert_eq!((p.plan_name.as_str(), p.credits_percent, p.credits_used), ("KIRO FREE", 50.0, 25.0));
        assert_eq!(parse_kiro_usage(OVERAGE, now()).unwrap().overage, Some((Some(12.5), Some(3.2))));
        assert_eq!(parse_kiro_usage(LEGACY_BASIC, now()).unwrap().overage, None);
        assert_eq!(parse_kiro_usage(&format!("{LEGACY_BASIC}\nOverages: disabled"), now()).unwrap().overage, None);
        let p = parse_kiro_usage(MANAGED, now()).unwrap();
        assert_eq!(
            (p.plan_name.as_str(), p.managed, p.has_metrics, p.credits_percent),
            ("Q Developer Pro", true, false, 0.0)
        );
        assert_eq!(
            parse_kiro_usage("Not logged in\nRun kiro-cli login to continue", now()).unwrap_err().status,
            "notConfigured"
        );
        assert_eq!(parse_kiro_usage("| KIRO FREE |", now()).unwrap_err().status, "unavailable");
        let p = parse_kiro_usage(V2_ESTIMATED, now()).unwrap();
        assert_eq!(p.plan_name, "KIRO STUDENT");
        assert_eq!(display_plan_name("Q Developer Pro"), "Q Developer Pro");
        assert_eq!(display_plan_name("KIRO PRO"), "Kiro Pro");
    }

    #[test]
    fn reset_dates() {
        let n = parse_iso_ms("2026-06-15T12:00:00Z").unwrap();
        let expected = Local.with_ymd_and_hms(2026, 7, 1, 0, 0, 0).unwrap().timestamp_millis();
        assert_eq!(parse_reset_date("2026-07-01", n), iso_ms(expected as f64));
        let mmdd = parse_reset_date("01/15", n).unwrap();
        assert!(parse_iso_ms(&mmdd).unwrap() > n);
    }

    #[test]
    fn binary_resolution() {
        let none = |_: &Path| false;
        let env: Env = [("PATH".to_string(), "/nope".to_string())].into_iter().collect();
        assert_eq!(existing_kiro_cli(&env, "linux", &none), None);
        let env: Env =
            [("TOKEN_MONITOR_KIRO_COMMAND".to_string(), "/custom/kiro-cli".to_string())].into_iter().collect();
        assert_eq!(existing_kiro_cli(&env, "linux", &none).as_deref(), Some("/custom/kiro-cli"));
        let env: Env = [("PATH".to_string(), "/custom/bin".to_string())].into_iter().collect();
        let both = |p: &Path| p == Path::new("/custom/bin/kiro-cli") || p == Path::new("/usr/local/bin/kiro-cli");
        assert_eq!(existing_kiro_cli(&env, "linux", &both).as_deref(), Some("/custom/bin/kiro-cli"));
    }

    #[test]
    fn maps_scans_to_windows() {
        let p = normalize_limit_provider(&map_kiro_output(LEGACY_BASIC, now())).unwrap();
        assert_eq!((p.status.as_str(), p.source.as_str(), p.account_label.as_str()), ("ok", "cli", "Free"));
        assert!(!p.account_key.is_empty());
        assert_eq!(p.windows.len(), 1);
        assert_eq!((p.windows[0].label.as_str(), p.windows[0].used_percent), ("Credits", Some(25.0)));
        assert_eq!((p.windows[0].used, p.windows[0].limit), (Some(12.5), Some(50.0)));
        assert_eq!(p.windows[0].boundary_kind.as_deref(), Some("reset"));
        let p = normalize_limit_provider(&map_kiro_output(LEGACY_BONUS, now())).unwrap();
        let bonus = p.windows.iter().find(|w| w.label == "Bonus").unwrap();
        assert_eq!((bonus.used_percent, bonus.used, bonus.limit), (Some(50.0), Some(5.0), Some(10.0)));
        assert_eq!(bonus.resets_at.as_deref(), Some("2026-06-08T00:00:00.000Z"));
        assert_eq!(bonus.boundary_kind.as_deref(), Some("expiry"));
        let p = normalize_limit_provider(&map_kiro_output(OVERAGE, now())).unwrap();
        let overage = p.windows.iter().find(|w| w.label == "Overage").unwrap();
        assert_eq!((overage.show_meter, overage.used, overage.remaining), (false, Some(12.5), Some(3.2)));
        let p = normalize_limit_provider(&map_kiro_output(MANAGED, now())).unwrap();
        assert_eq!((p.status.as_str(), p.account_label.as_str(), p.windows.len()), ("ok", "Q Developer Pro", 0));
        let p = normalize_limit_provider(&map_kiro_output("Not logged in. Run kiro-cli login first.", now())).unwrap();
        assert_eq!(p.status.as_str(), "notConfigured");
    }

    fn done(stdout: &str, stderr: &str, code: i32) -> Result<ProcessOutput, ProbeError> {
        Ok(ProcessOutput { stdout: stdout.into(), stderr: stderr.into(), code: Some(code) })
    }

    #[test]
    fn cli_retries() {
        let mut calls: Vec<Vec<String>> = Vec::new();
        let mut spawn = |args: &[&str]| {
            calls.push(args.iter().map(|a| a.to_string()).collect());
            if calls.len() == 1 { done(V2_SUMMARY, "", 0) } else { done(LEGACY_BASIC, "", 0) }
        };
        assert_eq!(run_kiro_usage_cli(&mut spawn).unwrap(), LEGACY_BASIC);
        assert_eq!(calls[1], vec!["chat", "--no-interactive", "--agent-engine=v1", "--legacy-ui", "/usage"]);

        let mut calls = 0;
        let mut spawn = |args: &[&str]| {
            calls += 1;
            if args.iter().any(|a| a.starts_with("--agent-engine=")) {
                done(V2_ESTIMATED, "", 0)
            } else {
                done("model prose", "", 0)
            }
        };
        assert_eq!(run_kiro_usage_cli(&mut spawn).unwrap(), V2_ESTIMATED);
        assert_eq!(calls, 1);

        for (stdout, stderr) in [
            (UNKNOWN_FLAG, ""),
            ("kiro wrapper v1\n", UNKNOWN_FLAG),
            ("", "error: unrecognized option '--agent-engine'"),
        ] {
            let mut calls: Vec<Vec<String>> = Vec::new();
            let mut spawn = |args: &[&str]| {
                calls.push(args.iter().map(|a| a.to_string()).collect());
                if calls.len() == 1 { done(stdout, stderr, 2) } else { done(LEGACY_BASIC, "", 0) }
            };
            assert_eq!(run_kiro_usage_cli(&mut spawn).unwrap(), LEGACY_BASIC);
            assert_eq!(calls[1], vec!["chat", "--no-interactive", "/usage"]);
        }
        assert!(declaration().validate().is_ok());
    }
}
