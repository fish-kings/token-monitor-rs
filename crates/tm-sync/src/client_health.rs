//! The receiving-side `clientHealth` validator (upstream
//! `src/shared/clientHealth.js` `normalizeClientHealth`, called from
//! `usage.js` `normalizeDeviceRecord`).
//!
//! The Hub is a trust boundary: every list is capped, every enum closed,
//! `source.state` and `overall` are recomputed from the counts rather than
//! copied, and detail that contradicts the rest of the entry is dropped.
//! The closed id lists mirror `tm_collector::client_health` (the producer).

use serde_json::{Map, Value, json};

use crate::delta::js_string;

pub const CLIENT_HEALTH_VERSION: u64 = 1;
pub const MAX_TRACKED_CLIENTS: usize = 64;
pub const MAX_CHECKS_PER_CLIENT: usize = 12;
pub const MAX_DIAGNOSTICS_PER_CLIENT: usize = 4;
const MAX_TIMESTAMP_LENGTH: usize = 32;
const MAX_CLIENT_ID_LENGTH: usize = 40;
const MAX_SYNC_EXIT_CODE: u64 = (1 << 31) - 1;

pub const CLIENT_HEALTH_OVERALL_STATES: [&str; 5] = ["healthy", "waiting", "attention", "unavailable", "unknown"];
pub const CLIENT_SOURCE_STATES: [&str; 3] = ["detected", "missing", "unknown"];
pub const CLIENT_COLLECTION_STATES: [&str; 6] = ["direct", "idle", "pending", "ok", "failed", "unknown"];
pub const CLIENT_SYNC_FAILURE_STAGES: [&str; 4] = ["spawn", "timeout", "process-exit", "unknown"];
pub const CLIENT_SYNC_DETAIL_CODES: [&str; 10] = [
    "language-server-not-found",
    "rpc-failed",
    "permission-denied",
    "cache-write-failed",
    "invalid-response",
    "network-timeout",
    "network-failed",
    "authentication-failed",
    "sync-lock-present",
    "unknown",
];
pub const CLIENT_HEALTH_DIAGNOSTIC_CODES: [&str; 8] = [
    "source-missing",
    "sync-failed",
    "sync-timeout",
    "sync-spawn-failed",
    "sync-exit-error",
    "sync-lock-present",
    "no-usage-observed",
    "wsl-detected-no-data",
];
/// `CLIENT_SOURCE_CHECK_IDS`.
pub const CLIENT_SOURCE_CHECK_IDS: &[&str] = &[
    "wsl-home",
    "amp-threads",
    "antigravity-cli-data",
    "antigravity-extension-data",
    "antigravity-ide-source",
    "augment-sessions",
    "catpaw-data",
    "catpaw-db",
    "cherrystudio-db",
    "cherrystudio-transcripts",
    "claude-desktop-cache",
    "claude-desktop-transcripts",
    "claude-projects",
    "claude-transcripts",
    "cline-cli-sessions",
    "cline-tasks",
    "codebuddy-extension-logs",
    "codebuddy-projects",
    "codex-sessions",
    "commandcode-projects",
    "custom-scan-path",
    "copilot-data",
    "copilot-otel",
    "copilot-otel-exporter",
    "copilot-session-store",
    "copilot-session-state",
    "devin-cli-db",
    "devin-cli-sessions",
    "devin-desktop-acp",
    "droid-sessions",
    "dsh-sessions",
    "fx-sessions",
    "gemini-sessions",
    "goose-db",
    "grok-sessions",
    "grok-unified-log",
    "hermes-home",
    "hermes-profile",
    "jcode-sessions",
    "junie-sessions",
    "kilo-db",
    "kilocode-tasks",
    "kimi-code-sessions",
    "kimi-sessions",
    "kiro-cli-data",
    "kiro-ide-globalstorage",
    "kiro-sessions",
    "lmstudio-server-logs",
    "mcode-sessions",
    "mimocode-data",
    "mimocode-orca-data",
    "mistral-sessions",
    "muse-sessions",
    "omp-sessions",
    "opencode-data",
    "opencodereview-sessions",
    "openclaw-agents",
    "pi-sessions",
    "prime-agent-artifacts",
    "prime-agent-sessions",
    "proma-sessions",
    "qoder-projects",
    "qodercn-db",
    "qodercn-projects",
    "reasonix-stats",
    "qwen-projects",
    "raven-telemetry",
    "senpi-omo-memory",
    "senpi-omo-sessions",
    "senpi-sessions",
    "senpi-task-children",
    "tokscale-antigravity-cache",
    "t3-antigravity-acp",
    "tokscale-cursor-cache",
    "unsloth-db",
    "vscode-empty-window-sessions",
    "vscode-workspace-storage",
    "workbuddy-projects",
    "zcode-cli-db",
    "zcode-projects",
    "zed-threads",
];

const PROTOTYPE_KEYS: [&str; 3] = ["__proto__", "constructor", "prototype"];

/// `String(value ?? '')` for an optional field.
fn text(value: Option<&Value>) -> String {
    value.filter(|v| !v.is_null()).map(js_string).unwrap_or_default()
}

/// `String(value || '')`: falsy values read as empty.
fn text_or_empty(value: Option<&Value>) -> String {
    value.filter(|v| crate::delta::truthy(v)).map(js_string).unwrap_or_default()
}

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

fn number(value: Option<&Value>) -> f64 {
    crate::normalize::as_number_or(value, f64::NAN)
}

/// `boundedCount`.
fn bounded_count(value: Option<&Value>) -> u64 {
    let n = number(value);
    if !n.is_finite() || n <= 0.0 { 0 } else { (n.floor() as u64).min(MAX_CHECKS_PER_CLIENT as u64) }
}

/// `boundedTokens`.
fn bounded_tokens(value: Option<&Value>) -> f64 {
    let n = number(value);
    if n.is_finite() && n > 0.0 { n } else { 0.0 }
}

/// `normalizeTimestamp`.
fn normalize_timestamp(value: Option<&Value>) -> String {
    let raw: String = text_or_empty(value).trim().chars().take(MAX_TIMESTAMP_LENGTH).collect();
    if raw.is_empty() {
        return String::new();
    }
    crate::normalize::normalize_iso_timestamp(Some(&json!(raw)))
}

/// `normalizeDay`: a real calendar day.
fn normalize_day(value: Option<&Value>) -> String {
    let raw: String = text_or_empty(value).trim().chars().take(10).collect();
    let shaped = raw.len() == 10
        && raw.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if shaped && chrono::NaiveDate::parse_from_str(&raw, "%Y-%m-%d").is_ok() { raw } else { String::new() }
}

/// `normalizeClientSyncFailureStage`.
pub fn normalize_sync_failure_stage(value: Option<&Value>) -> Option<String> {
    let stage = text(value).trim().to_lowercase();
    if stage.is_empty() {
        return None;
    }
    Some(if CLIENT_SYNC_FAILURE_STAGES.contains(&stage.as_str()) { stage } else { "unknown".into() })
}

/// `normalizeClientSyncExitCode`: a non-negative 32-bit exit code.
pub fn normalize_sync_exit_code(value: Option<&Value>) -> Option<u64> {
    let raw = match value? {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let raw = raw.trim();
    if raw.is_empty() || !raw.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    raw.parse::<u64>().ok().filter(|code| *code <= MAX_SYNC_EXIT_CODE)
}

/// `normalizeClientSyncDetailCode`.
pub fn normalize_sync_detail_code(value: Option<&Value>) -> Option<String> {
    let code = text(value).trim().to_lowercase();
    if code.is_empty() {
        return None;
    }
    Some(if CLIENT_SYNC_DETAIL_CODES.contains(&code.as_str()) { code } else { "unknown".into() })
}

/// `deriveClientOverall`: the headline state, recomputed from the core.
pub fn derive_client_overall(health: &Value) -> &'static str {
    let source = health.pointer("/source/state").and_then(Value::as_str).unwrap_or("");
    let collection = health.pointer("/collection/state").and_then(Value::as_str).unwrap_or("");
    if !CLIENT_SOURCE_STATES.contains(&source) || source == "unknown" {
        return "unknown";
    }
    if !CLIENT_COLLECTION_STATES.contains(&collection) || collection == "unknown" {
        return "unknown";
    }
    if collection == "failed" {
        return "attention";
    }
    if source == "missing" {
        return "unavailable";
    }
    if bounded_tokens(health.pointer("/data/liveTokens")) > 0.0 { "healthy" } else { "waiting" }
}

/// `normalizeChecks`.
fn normalize_checks(value: Option<&Value>) -> Vec<Value> {
    let mut checks = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for entry in value.and_then(Value::as_array).into_iter().flatten() {
        if checks.len() >= MAX_CHECKS_PER_CLIENT {
            break;
        }
        let id = text_or_empty(entry.get("id")).trim().to_string();
        if !CLIENT_SOURCE_CHECK_IDS.contains(&id.as_str()) || seen.contains(&id) {
            continue;
        }
        checks.push(json!({ "id": id, "exists": entry.get("exists") == Some(&Value::Bool(true)) }));
        seen.push(id);
    }
    checks
}

/// `diagnosticAgreesWithEntry`.
fn diagnostic_agrees(code: &str, entry: &Value) -> bool {
    let source = entry.pointer("/source/state").and_then(Value::as_str);
    if code.starts_with("sync-") {
        return entry.pointer("/collection/state").and_then(Value::as_str) == Some("failed");
    }
    match code {
        "source-missing" => source == Some("missing"),
        "no-usage-observed" => {
            source == Some("detected") && entry.pointer("/data/liveTokens").and_then(Value::as_f64) == Some(0.0)
        }
        _ => true,
    }
}

/// `normalizeDiagnostics`.
fn normalize_diagnostics(value: Option<&Value>, entry: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for item in value.and_then(Value::as_array).into_iter().flatten() {
        if out.len() >= MAX_DIAGNOSTICS_PER_CLIENT {
            break;
        }
        let code = text_or_empty(item.get("code")).trim().to_string();
        if !CLIENT_HEALTH_DIAGNOSTIC_CODES.contains(&code.as_str()) || seen.contains(&code) {
            continue;
        }
        if !diagnostic_agrees(&code, entry) {
            continue;
        }
        out.push(json!({ "code": code }));
        seen.push(code);
    }
    out
}

/// `normalizeClientHealthEntry`: one client's canonical record.
pub fn normalize_client_health_entry(value: &Value) -> Value {
    let collection_state = text_or_empty(value.pointer("/collection/state")).trim().to_string();
    let checked = bounded_count(value.pointer("/source/checkedCount"));
    let detected = bounded_count(value.pointer("/source/detectedCount")).min(checked);
    let state = if checked == 0 {
        "unknown"
    } else if detected > 0 {
        "detected"
    } else {
        "missing"
    };
    let collection =
        if CLIENT_COLLECTION_STATES.contains(&collection_state.as_str()) { collection_state } else { "unknown".into() };
    let mut entry = json!({
        "source": { "state": state, "detectedCount": detected, "checkedCount": checked },
        "collection": { "state": collection },
        "data": { "liveTokens": crate::record::js_number(bounded_tokens(value.pointer("/data/liveTokens"))) },
    });
    let checks = normalize_checks(value.pointer("/source/checks"));
    let exists = checks.iter().filter(|c| c["exists"] == true).count() as u64;
    if !checks.is_empty() && checks.len() as u64 == checked && exists == detected {
        entry["source"]["checks"] = Value::Array(checks);
    }
    let attempt = normalize_timestamp(value.pointer("/collection/lastAttemptAt"));
    if !attempt.is_empty() {
        entry["collection"]["lastAttemptAt"] = json!(attempt);
    }
    let success = normalize_timestamp(value.pointer("/collection/lastSuccessAt"));
    if !success.is_empty() {
        entry["collection"]["lastSuccessAt"] = json!(success);
    }
    if entry["collection"]["state"] == "failed" {
        if let Some(stage) = normalize_sync_failure_stage(value.pointer("/collection/syncFailureStage")) {
            entry["collection"]["syncFailureStage"] = json!(stage);
        }
        if let Some(code) = normalize_sync_exit_code(value.pointer("/collection/syncExitCode")) {
            entry["collection"]["syncExitCode"] = json!(code);
        }
        if let Some(code) = normalize_sync_detail_code(value.pointer("/collection/syncDetailCode")) {
            entry["collection"]["syncDetailCode"] = json!(code);
        }
    }
    let day = normalize_day(value.pointer("/data/lastActivityDay"));
    if !day.is_empty() {
        entry["data"]["lastActivityDay"] = json!(day);
    }
    let diagnostics = normalize_diagnostics(value.get("diagnostics"), &entry);
    if !diagnostics.is_empty() {
        entry["diagnostics"] = Value::Array(diagnostics);
    }
    entry["overall"] = json!(derive_client_overall(&entry));
    entry
}

/// `normalizeClientHealth(value, normalizeClientName)`: `None` for anything
/// that is not a usable document.
pub fn normalize_client_health(value: &Value) -> Option<Value> {
    let source = value.as_object()?.get("clients")?.as_object()?;
    let mut clients = Map::new();
    for (raw, entry) in source {
        if clients.len() >= MAX_TRACKED_CLIENTS {
            break;
        }
        if js_len(raw) > MAX_CLIENT_ID_LENGTH || PROTOTYPE_KEYS.contains(&raw.as_str()) {
            continue;
        }
        let Some(id) = crate::normalize::normalize_client_name(Some(&json!(raw))) else { continue };
        if id.is_empty() || js_len(&id) > MAX_CLIENT_ID_LENGTH || PROTOTYPE_KEYS.contains(&id.as_str()) {
            continue;
        }
        if clients.contains_key(&id) || !entry.is_object() {
            continue;
        }
        clients.insert(id, normalize_client_health_entry(entry));
    }
    if clients.is_empty() {
        return None;
    }
    let mut health = Map::new();
    health.insert("version".into(), json!(CLIENT_HEALTH_VERSION));
    health.insert("clients".into(), Value::Object(clients));
    let observed = normalize_timestamp(value.get("observedAt"));
    if !observed.is_empty() {
        health.insert("observedAt".into(), json!(observed));
    }
    Some(Value::Object(health))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recomputes_states_and_drops_contradictions() {
        let raw = json!({ "observedAt": "2026-06-01T10:00:00Z", "version": 9, "extra": true, "clients": {
            "Codex": { "overall": "healthy", "source": { "state": "missing", "checkedCount": 3, "detectedCount": 9,
                "checks": [{ "id": "codex-sessions", "exists": true }] },
                "collection": { "state": "direct", "lastAttemptAt": "nope" },
                "data": { "liveTokens": 0, "lastActivityDay": "2026-02-30" },
                "diagnostics": [{ "code": "source-missing" }, { "code": "no-usage-observed" }, { "code": "made-up" }] },
            "cursor": { "source": { "checkedCount": 1, "detectedCount": 1, "checks": [{ "id": "tokscale-cursor-cache", "exists": true }] },
                "collection": { "state": "failed", "syncFailureStage": "Timeout", "syncExitCode": "137",
                    "syncDetailCode": "weird" },
                "data": { "liveTokens": 5, "lastActivityDay": "2026-05-31" },
                "diagnostics": [{ "code": "sync-timeout" }] },
            "__proto__": { "source": {} },
            "constructor": { "source": {} },
            "not-an-entry": [1]
        }});
        let health = normalize_client_health(&raw).expect("health");
        assert_eq!(health["version"], 1);
        assert_eq!(health["observedAt"], "2026-06-01T10:00:00.000Z");
        assert!(health.get("extra").is_none());
        let codex = &health["clients"]["codex"];
        assert_eq!(codex["source"], json!({ "state": "detected", "detectedCount": 3, "checkedCount": 3 }));
        assert_eq!(codex["collection"], json!({ "state": "direct" }));
        assert_eq!(codex["data"], json!({ "liveTokens": 0 }));
        assert_eq!(codex["diagnostics"], json!([{ "code": "no-usage-observed" }]));
        assert_eq!(codex["overall"], "waiting");
        // Cursor merged into Grok (`tm_core::catalog::MERGED_CLIENTS`).
        let cursor = &health["clients"]["grok"];
        assert_eq!(cursor["source"]["checks"], json!([{ "id": "tokscale-cursor-cache", "exists": true }]));
        assert_eq!(cursor["collection"]["syncFailureStage"], "timeout");
        assert_eq!(cursor["collection"]["syncExitCode"], 137);
        assert_eq!(cursor["collection"]["syncDetailCode"], "unknown");
        assert_eq!(cursor["data"]["lastActivityDay"], "2026-05-31");
        assert_eq!(cursor["overall"], "attention");
        assert_eq!(health["clients"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn unusable_documents_are_dropped() {
        assert!(normalize_client_health(&json!(null)).is_none());
        assert!(normalize_client_health(&json!({ "clients": [{ "source": {} }] })).is_none());
        assert!(normalize_client_health(&json!({ "clients": { "x".repeat(41): {} } })).is_none());
        let unknown = normalize_client_health(&json!({ "clients": { "codex": {} } })).unwrap();
        assert_eq!(unknown["clients"]["codex"]["overall"], "unknown");
        assert_eq!(unknown["clients"]["codex"]["source"]["state"], "unknown");
    }

    #[test]
    fn caps_clients_checks_and_exit_codes() {
        let clients: Map<String, Value> = (0..70).map(|i| (format!("tool{i}"), json!({}))).collect();
        let health = normalize_client_health(&json!({ "clients": clients }));
        let n = health.map_or(0, |h| h["clients"].as_object().unwrap().len());
        assert!(n <= MAX_TRACKED_CLIENTS);
        assert_eq!(normalize_sync_exit_code(Some(&json!(2_147_483_648u64))), None);
        assert_eq!(normalize_sync_exit_code(Some(&json!("-1"))), None);
        assert_eq!(normalize_sync_exit_code(Some(&json!(0))), Some(0));
    }
}
