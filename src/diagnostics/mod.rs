//! M8d diagnostics: `electron/diagnostics.js` (generator: resources sample,
//! archive stat, findings, size cap), `electron/diagnosticSnapshot.js`
//! (runtime topology, hub devices, usage/limits owners), the collector's
//! `getDiagnostics()` (derived here from the collector's events),
//! `runtimeConfig.diagnosticConfigurationFromSettings`, the journal
//! ([`journal`]), the report ([`report`]) and the panel ([`panel`]).
//!
//! The report is the redaction boundary: credentials, URLs, paths,
//! accounts, conversations and raw errors never reach it.

pub mod journal;
pub mod js;
pub mod panel;
pub mod report;
pub(crate) mod resources;

use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tm_collector::runtime::{CollectorEvent, TickKind, WatchStatus};

use crate::app::TokenMonitor;
use journal::Event;

/// `DEFAULT_CPU_SAMPLE_DURATION_MS`
pub const CPU_SAMPLE_MS: u64 = 500;

/// The collector's diagnostic state (`collector.js` `getDiagnostics()`),
/// kept from its events.
#[derive(Debug, Clone, Default)]
struct UsageDiag {
    running: bool,
    last_tick_attempt_at: Option<i64>,
    last_tick_success_at: Option<i64>,
    last_tick_failure_at: Option<i64>,
    last_tick_duration_ms: Option<u64>,
    last_tick_reason_code: Option<&'static str>,
    last_tick_scope: Option<&'static str>,
    last_tick_failure_code: Option<&'static str>,
    tick_had_failure: bool,
    last_full_scan_at: Option<i64>,
    last_history_attempt_at: Option<i64>,
    last_history_success_at: Option<i64>,
    last_history_failure_code: Option<&'static str>,
    watch: Option<WatchStatus>,
    watch_fallback_code: Option<String>,
}

#[derive(Default)]
struct State {
    usage: UsageDiag,
    hub_stats_at: Option<i64>,
    started_at: Option<i64>,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn with<R>(f: impl FnOnce(&mut State) -> R) -> R {
    let mut g = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(|| State { started_at: Some(now_ms()), ..Default::default() }))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `tickReasonCode(reason)`
fn tick_reason_code(reason: &str) -> &'static str {
    let v = reason.trim().to_lowercase();
    if v.starts_with("watch:") || v == "watch" {
        "watch-event"
    } else if v.starts_with("client:") {
        "targeted-client"
    } else {
        match v.as_str() {
            "source-sync" => "source-sync",
            "coalesced" => "coalesced",
            "interval" => "interval",
            "manual" | "full-scan" => "manual",
            _ => "other",
        }
    }
}

/// Hub/iCloud stats arrived (`latestHubStatsReceivedAt`).
pub fn note_hub_stats() {
    with(|s| s.hub_stats_at = Some(now_ms()));
}

/// The collector's events (`onDiagnosticEvent` + the state its
/// `getDiagnostics()` reads). `mode` is the hub mode for the journal.
pub fn observe_collector(event: &CollectorEvent, mode: &str) {
    let now = now_ms();
    let mut journal: Vec<Event<'static>> = Vec::new();
    let mut duration_for: Option<f64> = None;
    with(|s| {
        let u = &mut s.usage;
        u.running = true;
        match event {
            CollectorEvent::Tick(report) => {
                let duration = report.duration.as_millis() as u64;
                let started = now - duration as i64;
                u.last_tick_attempt_at = Some(started);
                u.last_tick_success_at = Some(now);
                u.last_tick_duration_ms = Some(duration);
                u.last_tick_reason_code = Some(tick_reason_code(&report.reason));
                u.last_tick_scope = Some(match report.kind {
                    TickKind::Full => "full",
                    TickKind::Delta if !report.scanned.is_empty() => "targeted",
                    TickKind::Delta => "today",
                });
                u.last_tick_failure_code = None;
                if report.kind == TickKind::Full {
                    u.last_full_scan_at = Some(now);
                }
                if std::mem::take(&mut u.tick_had_failure) {
                    duration_for = Some(duration as f64);
                    journal.push(Event { subsystem: "collector", code: "collector-recovered", ..Default::default() });
                }
            }
            CollectorEvent::History { .. } => {
                u.last_history_attempt_at = Some(now);
                u.last_history_success_at = Some(now);
                u.last_history_failure_code = None;
            }
            CollectorEvent::Error { reason, .. } if reason == "history" => {
                u.last_history_attempt_at = Some(now);
                u.last_history_failure_code = Some("history-graph-failed");
            }
            CollectorEvent::Error { reason, .. } if reason == "watch" => {}
            CollectorEvent::Error { reason, .. } => {
                u.last_tick_attempt_at = Some(now);
                u.last_tick_failure_at = Some(now);
                u.last_tick_reason_code = Some(tick_reason_code(reason));
                u.last_tick_failure_code = Some("tick-failed");
                u.tick_had_failure = true;
                journal.push(Event { subsystem: "collector", code: "collector-tick-failed", ..Default::default() });
            }
            CollectorEvent::Watch(status) => {
                let first = u.watch.as_ref() != Some(status);
                match status {
                    WatchStatus::Polling { .. } if first => {
                        // Descriptors exhausted: the code is not surfaced.
                        u.watch_fallback_code = Some("unknown".into());
                        journal.push(Event {
                            subsystem: "watcher",
                            code: "watcher-polling-fallback",
                            detail_code: Some("unknown"),
                            ..Default::default()
                        });
                    }
                    WatchStatus::IntervalFallback(_) if first => {
                        journal.push(Event {
                            subsystem: "watcher",
                            code: "watcher-interval-fallback",
                            ..Default::default()
                        });
                    }
                    _ => {}
                }
                u.watch = Some(status.clone());
            }
            CollectorEvent::Preview { .. } => {}
        }
    });
    for mut e in journal {
        if e.code == "collector-recovered" {
            e.duration_ms = duration_for;
        }
        if e.code == "collector-tick-failed" {
            let scope = with(|s| s.usage.last_tick_scope).unwrap_or("today");
            e.scope = Some(scope);
        }
        journal::record(e, mode);
    }
}

/// `diagnosticHubTarget(url)`
pub fn hub_target(url: &str) -> &'static str {
    let raw = url.trim();
    if raw.is_empty() {
        return "none";
    }
    let host = raw
        .split_once("://")
        .map(|(_, rest)| rest)
        .and_then(|rest| rest.split(['/', '?', '#']).next())
        .map(|auth| auth.rsplit_once('@').map_or(auth, |(_, h)| h))
        .map(|h| {
            if let Some(v6) = h.strip_prefix('[') {
                v6.split(']').next().unwrap_or("").to_string()
            } else {
                h.rsplit_once(':')
                    .filter(|(_, p)| p.chars().all(|c| c.is_ascii_digit()))
                    .map_or(h, |(h, _)| h)
                    .to_string()
            }
        })
        .map(|h| h.to_lowercase());
    let Some(host) = host.filter(|h| !h.is_empty()) else { return "remote" };
    if host == "localhost" || host == "::1" || host.starts_with("127.") {
        return "loopback";
    }
    if host.starts_with("10.") || host.starts_with("192.168.") || host.ends_with(".local") {
        return "lan";
    }
    if let Some(rest) = host.strip_prefix("172.")
        && let Some(n) = rest.split('.').next().and_then(|n| n.parse::<u32>().ok())
        && (16..=31).contains(&n)
    {
        return "lan";
    }
    if host.parse::<std::net::Ipv6Addr>().is_ok()
        && (host.starts_with("fc")
            || host.starts_with("fd")
            || ["fe8", "fe9", "fea", "feb"].iter().any(|p| host.starts_with(p)))
    {
        return "lan";
    }
    "remote"
}

/// `diagnosticHubTransport(url)`
pub fn hub_transport(url: &str) -> &'static str {
    match url.trim().split_once("://").map(|(s, _)| s.to_lowercase()) {
        Some(s) if s == "http" => "http",
        Some(s) if s == "https" => "https",
        _ => "none",
    }
}

/// `diagnosticStreamDetailCode(failure)`
pub fn stream_detail_code(reason: &str, detail: Option<&str>) -> &'static str {
    match reason.trim().to_lowercase().as_str() {
        "refused" => "connection-refused",
        "timeout" => "timeout",
        "dns" => "dns-failed",
        "unauthorized" => "unauthorized",
        "disconnected" => "eof",
        "unreachable" => "unreachable",
        "server_error" => "http-error",
        "network" => match detail.unwrap_or("").trim().to_uppercase().as_str() {
            "ECONNREFUSED" => "connection-refused",
            "ETIMEDOUT" => "timeout",
            "ENOTFOUND" | "EAI_AGAIN" => "dns-failed",
            "EHOSTUNREACH" | "ENETUNREACH" => "unreachable",
            "ECONNRESET" => "connection-reset",
            _ => "unknown",
        },
        _ => "unknown",
    }
}

fn age_seconds(at: Option<i64>, now: i64) -> Value {
    at.map_or(Value::Null, |at| js::num(js::round((now - at) as f64 / 1000.0).max(0.0)))
}

fn iso_or_null(at: Option<i64>) -> Value {
    at.filter(|v| *v > 0).map_or(Value::Null, |v| json!(js::iso(v)))
}

/// `process.platform`
fn platform() -> &'static str {
    if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(windows) {
        "win32"
    } else {
        std::env::consts::OS
    }
}

/// `process.arch`
fn arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    }
}

/// `diagnosticTokscaleInfo()`: the scanner's source and version.
fn tokscale_info(m: &TokenMonitor) -> (String, String) {
    let Some(t) = m.tokscale.as_ref() else { return ("unknown".into(), "unknown".into()) };
    let path = t.path();
    let own = std::env::current_exe().ok().and_then(|exe| tm_collector::tokscale::bundled_beside(&exe));
    let bundled = own.as_deref() == Some(path) || path.to_string_lossy().contains("app.asar.unpacked");
    // `@tokscale/cli-<platform>/package.json` beside `bin/`.
    let version = path
        .parent()
        .and_then(|bin| bin.parent())
        .and_then(|pkg| std::fs::read(pkg.join("package.json")).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.get("version").and_then(Value::as_str).map(String::from));
    let source = if bundled {
        "bundled"
    } else if std::env::var_os("TOKSCALE_BIN").is_some() {
        "env"
    } else {
        "path"
    };
    (source.into(), version.unwrap_or_else(|| "unknown".into()))
}

impl TokenMonitor {
    /// `sendStatus` → `stream-reconnected` / `stream-disconnected`.
    pub(crate) fn note_stream_status(&self, was_connected: bool, connected: bool) {
        let mode = self.settings.sync.hub_mode.id();
        if !self.sync.active() || mode == "icloud" {
            return;
        }
        if connected && !was_connected {
            journal::record(Event { subsystem: "stream", code: "stream-reconnected", ..Default::default() }, mode);
        } else if !connected {
            let failure = self.sync.stream_failure.as_ref();
            let detail = failure.map_or("unknown", |f| stream_detail_code(f.reason, f.detail.as_deref()));
            journal::record(
                Event {
                    subsystem: "stream",
                    code: "stream-disconnected",
                    detail_code: Some(detail),
                    ..Default::default()
                },
                mode,
            );
        }
    }

    /// `diagnosticConfigurationFromSettings(settings, context)`
    fn diagnostic_configuration(&self) -> Value {
        let s = &self.settings;
        let env = tm_limits::process_env();
        let a = &s.appearance;
        let ps = &s.limits_provider_settings;
        // This app's Claude CLI fallback is opt-in on top of upstream's key.
        let claude_cli = ps.get("claudeCliFallbackEnabled") != Some(&json!(false))
            && ps.get(tm_limits::providers::claude::ALLOW_CLI_FALLBACK_SETTING) == Some(&json!(true));
        json!({
            "configurationSource": "effective-normalized",
            "allTimeSince": s.collect.all_time_since,
            "historyEnabled": s.history_enabled,
            "historyIntervalMs": tm_collector::graph::normalize_history_interval_ms(Some(s.history_interval_ms)),
            "projectsEnabled": s.collect.projects,
            "wslScanEnabled": s.wsl_scan_enabled,
            "syncUploadIntervalMs": s.sync.sync_upload_interval_ms,
            "limitsRefreshMode": match tm_core::limits::schedule::RefreshMode::normalize(&s.limits_refresh_mode) {
                tm_core::limits::schedule::RefreshMode::Adaptive => "adaptive",
                tm_core::limits::schedule::RefreshMode::Fixed => "fixed",
            },
            "limitsRefreshMs": tm_core::limits::schedule::normalize_limits_refresh_ms(Some(s.limits_refresh_ms)),
            "networkProxySource": tm_limits::http::network_proxy_source(&a.proxy_url, &a.no_proxy, &env),
            "claudeCliFallbackEnabled": claude_cli,
        })
    }

    /// The local device record the report reads (`localDeviceRecord()`).
    fn diagnostic_local_record(&self) -> Value {
        if let Some(record) = self.sync.local_record.clone().filter(Value::is_object) {
            return record;
        }
        let p = |period: &tm_core::usage::Period| json!({ "clients": tm_sync::record::period_json(period, false)["clients"] });
        json!({
            "trackedClients": self.settings.collect.clients,
            "clientHealth": self.client_health,
            "periods": { "today": p(&self.summary.today), "month": p(&self.summary.month), "allTime": p(&self.summary.all_time) },
        })
    }

    /// `createDiagnosticSnapshotBuilder().build()` without the parts the
    /// generator adds (resources, archive stat) and with `limits` passed in.
    fn diagnostic_snapshot(&self, limits: Option<Value>, now: i64) -> Value {
        let s = &self.settings;
        let mode = s.sync.hub_mode.id();
        let usage_diag = with(|st| st.usage.clone());
        let hub_stats_at = with(|st| st.hub_stats_at);
        let icloud_status = self.sync.icloud.as_ref().filter(|_| mode == "icloud");
        let runtime_present = self.collector.is_some();
        let icloud_producer = mode == "icloud" && runtime_present && icloud_status.is_some();
        let usage_available = icloud_producer || runtime_present;
        let usage_owner = if usage_available { "electron-widget" } else { "none" };
        let limits_owner = if limits.is_some() { "electron-widget" } else { "none" };
        let usage_completeness = if usage_available { "full" } else { "partial-no-runtime" };
        let limits_completeness = if limits.is_some() { "full" } else { "partial-no-runtime" };
        let (hub_kind, hub_version, hub_version_source) = match mode {
            "host" => ("embedded-node", env!("CARGO_PKG_VERSION"), "embedded-app-version"),
            "client" => ("remote-unknown", "unknown", "unavailable"),
            "icloud" => ("icloud-drive", "not-applicable", "not-applicable"),
            _ => ("none", "not-applicable", "not-applicable"),
        };
        let embedded = mode == "host" && self.sync.active();
        let stream_state = match mode {
            "local" | "icloud" => "not-applicable",
            "host" if embedded => "connected",
            "host" => "disconnected",
            _ if self.sync.stream_connected => "connected",
            _ => "disconnected",
        };
        let last_stream_failure = if stream_state == "disconnected" {
            self.sync.stream_failure.as_ref().map_or("unknown", |f| stream_detail_code(f.reason, f.detail.as_deref()))
        } else {
            "none"
        };
        // The cached stats belong to the running mode only.
        let cache_matches = self.sync.running.id() == mode;
        let cache_age =
            if mode == "local" || !cache_matches { json!("not-applicable") } else { age_seconds(hub_stats_at, now) };
        let hub_url = if mode == "host" {
            Some(self.sync.host.https_url.clone())
                .filter(|u| !u.is_empty())
                .unwrap_or_else(|| "http://127.0.0.1".into())
        } else {
            s.sync.hub_url.clone()
        };
        let hub_target = match mode {
            "local" => "none",
            "icloud" => "icloud-drive",
            _ => hub_target(&hub_url),
        };
        let hub_transport = match mode {
            "local" => "none",
            "icloud" => "filesystem",
            _ => hub_transport(&hub_url),
        };
        let hub_runtime = json!({
            "hubKind": hub_kind,
            "hubSoftwareVersion": hub_version,
            "hubSoftwareVersionSource": hub_version_source,
            "hubTarget": hub_target,
            "hubTransport": hub_transport,
            "streamState": stream_state,
            "hubStatsCacheAgeSeconds": cache_age,
        });
        let local = self.diagnostic_local_record();
        let platform = platform();
        let (os_name, os_version) = resources::os_info(&local, platform);
        let clients = report::project_client_health(local.get("clientHealth").filter(|v| !v.is_null()), &local);
        let observation =
            usage_diag.last_tick_success_at.map(js::iso).map(Value::String).unwrap_or(clients["observedAt"].clone());
        let sync_interval = js::number(local.get("syncUploadIntervalMs"));
        let stale_after =
            (10.0 * 60.0 * 1000.0f64).max(if sync_interval.is_finite() { sync_interval * 2.0 } else { 0.0 });
        let record_at = local.get("receivedAt").filter(|v| js::truthy(Some(v))).or_else(|| local.get("updatedAt"));
        let record_age = record_at
            .and_then(|v| js::parse_date(&js::string(Some(v))))
            .map(|at| js::num(js::round((now - at) as f64 / 1000.0).max(0.0)));
        let (hub_stats, source) = match mode {
            "host" => (self.sync.hub_stats.as_ref().filter(|_| cache_matches), "same-process-hub-cache"),
            "client" => (self.sync.hub_stats.as_ref().filter(|_| cache_matches), "cached-hub-stats"),
            "icloud" => (self.sync.hub_stats.as_ref().filter(|_| cache_matches), "icloud-sync-cache"),
            _ => (None, "not-applicable"),
        };
        let device_id = self.local_device_id().unwrap_or_default();
        let hub_devices = report::project_hub_devices(
            hub_stats,
            hub_stats.is_some_and(|h| h.get("devices").is_some_and(Value::is_array)),
            source,
            &device_id,
            now,
        );
        let (tokscale_source, tokscale_version) = tokscale_info(self);
        let report_completeness =
            if usage_completeness == "full" && limits_completeness == "full" { "full" } else { "partial-no-runtime" };
        let journal = journal::with(|j| j.snapshot());
        let preferred = crate::i18n::system_languages();
        let language = if s.language.is_empty() { "auto".to_string() } else { s.language.clone() };
        let uptime =
            resources::uptime_seconds().or_else(|| with(|st| st.started_at).map(|at| ((now - at) / 1000) as u64));
        let collector = if usage_available {
            let u = &usage_diag;
            let watch_mode = match &u.watch {
                Some(WatchStatus::Disabled) => "disabled",
                Some(WatchStatus::IntervalFallback(_)) => "interval",
                Some(WatchStatus::Polling { .. }) => "polling",
                _ if s.collection_mode == "interval" => "disabled",
                _ => "native",
            };
            let state = if !u.running {
                "stopped"
            } else if u.last_tick_failure_code.is_some() {
                "failed"
            } else {
                "idle"
            };
            json!({
                "state": state,
                "collectionMode": match s.collection_mode.as_str() { "smart" => "smart", "interval" => "interval", _ => "live" },
                // `collectionSchedule(settings).intervalMs`
                "intervalMs": if s.collection_mode == "smart" {
                    tm_collector::runtime::SMART_INTERVAL.as_millis() as u64
                } else {
                    s.collection_interval_ms.max(1000)
                },
                "watchDebounceMs": tm_collector::watch::WATCH_DEBOUNCE.as_millis() as u64,
                "watchEnabled": watch_mode != "disabled",
                "watchMode": watch_mode,
                "watchFallbackCode": u.watch_fallback_code,
                "lastWatchFailureCode": null,
                "tickInFlight": false,
                "tickPending": false,
                "lastTickReasonCode": u.last_tick_reason_code,
                "lastTickScope": u.last_tick_scope.unwrap_or("full"),
                "lastTickAttemptAt": iso_or_null(u.last_tick_attempt_at),
                "lastTickSuccessAt": iso_or_null(u.last_tick_success_at),
                "lastTickFailureAt": iso_or_null(u.last_tick_failure_at),
                "lastTickDurationMs": u.last_tick_duration_ms,
                "lastFullScanAt": iso_or_null(u.last_full_scan_at),
                "lastHistoryAttemptAt": iso_or_null(u.last_history_attempt_at),
                "lastHistorySuccessAt": iso_or_null(u.last_history_success_at),
                "lastHistoryFailureCode": u.last_history_failure_code,
                "lastHistoryScanDurationMs": null,
                "lastFailureCode": u.last_tick_failure_code,
                "wslStatus": self.client_health.as_ref().and_then(|h| h.get("wslStatus")).cloned(),
                "detailsAvailable": true,
            })
        } else {
            json!({ "state": "unavailable", "detailsAvailable": false })
        };
        let archive_enabled = s.session_archive_enabled;
        let (loaded, session_count, update) =
            self.archive_hook.as_ref().map_or((false, None, Default::default()), |h| h.archive_state());
        let count_source = if loaded {
            "loaded-memory"
        } else if archive_enabled {
            "not-loaded"
        } else {
            "not-enabled"
        };
        let icloud = icloud_status.map_or_else(
            || {
                json!({
                    "state": if platform == "darwin" { "waiting" } else { "unsupported" },
                    "availability": "unavailable",
                    "supported": platform == "darwin",
                    "root": "[redacted]/Token Monitor/sync-v1",
                    "deviceCount": 0,
                    "watcher": "inactive",
                    "reconciliation": "idle",
                })
            },
            |st| {
                json!({
                    "state": st.state, "availability": st.availability, "supported": st.supported, "reason": st.reason,
                    "root": st.root, "deviceCount": st.device_count,
                    "lastSuccessfulReconciliation": st.last_successful_reconciliation, "lastWriteAt": st.last_write_at,
                    "lastErrorCategory": st.last_error_category, "lastReconcileErrorCategory": st.last_reconcile_error_category,
                    "lastSubscriptionReconcileErrorCategory": st.last_subscription_reconcile_error_category,
                    "watcher": st.watcher, "reconciliation": st.reconciliation, "subscriptionRevision": st.subscription_revision,
                })
            },
        );
        json!({
            "report": {
                "generatedAt": js::iso(now),
                "timezone": iana_time_zone::get_timezone().unwrap_or_else(|_| "unknown".into()),
                "reportCompleteness": report_completeness,
                "usageCompleteness": usage_completeness,
                "limitsCompleteness": limits_completeness,
                "journalScope": "electron-widget",
                "journalStartedAt": journal["startedAt"],
                "journalOmittedCount": 0,
            },
            "environment": {
                "appVersion": env!("CARGO_PKG_VERSION"),
                "tokscaleVersion": tokscale_version,
                "tokscaleSource": tokscale_source,
                "tokscaleBundledBuild": null,
                "packaged": resources::packaged(),
                "platform": platform,
                "osName": os_name,
                "osVersion": os_version,
                "architecture": arch(),
                "languageSetting": language,
                "resolvedLocale": crate::i18n::resolve_locale(&language, preferred),
                "appUptimeSeconds": uptime,
            },
            "configuration": self.diagnostic_configuration(),
            "topology": {
                "hubMode": mode,
                "hubTarget": hub_target,
                "hubTransport": hub_transport,
                "icloudWidgetProducerActive": icloud_producer,
                "usageOwner": usage_owner,
                "limitsOwner": limits_owner,
                "streamState": stream_state,
                "lastStreamFailureCode": last_stream_failure,
                "embeddedHubRunning": embedded,
                "hubStatsCacheAgeSeconds": hub_runtime["hubStatsCacheAgeSeconds"],
            },
            "hub": { "runtime": hub_runtime, "devices": hub_devices },
            "icloud": icloud,
            "usage": {
                "usageOwner": usage_owner,
                "localUsageRuntimePresent": runtime_present,
                "usageRefreshAllowed": usage_owner == "electron-widget",
                "usageCompleteness": usage_completeness,
                "usageJournalAvailable": usage_owner == "electron-widget" && runtime_present,
                "localRecordAgeSeconds": record_age,
                "usageObservationAgeSeconds": js::parse_date(&js::string_or_empty(Some(&observation))).map(|at| js::num(js::round((now - at) as f64 / 1000.0).max(0.0))),
                "usageStaleAfterSeconds": js::round(stale_after / 1000.0) as i64,
                "limitsOwner": limits_owner,
                "limitsCompleteness": limits_completeness,
            },
            "collector": collector,
            "clients": clients,
            "limits": limits.unwrap_or_else(|| json!({ "enabled": false, "active": 0, "maxConcurrency": null, "queued": 0, "providers": [] })),
            "journal": journal,
            "workload": {
                "sessionArchiveEnabled": archive_enabled,
                "sessionArchivePresent": loaded,
                "sessionArchiveSessionCount": session_count,
                "sessionArchiveCountSource": count_source,
                "lastSessionArchiveUpdateDurationMs": update.duration_ms,
                "lastSessionArchiveUpdateAt": iso_or_null(update.at),
                "lastSessionArchiveFailureCode": update.failure_code,
                "lastCollectorTickDurationMs": usage_diag.last_tick_duration_ms,
                "lastCollectorTickScope": usage_diag.last_tick_scope,
                "lastHistoryScanDurationMs": null,
            },
            "storage": { "settingsReadable": true, "settingsWritable": null, "archiveReadable": null, "archiveWritable": null },
        })
    }

    /// `diagnostics:generate`: snapshot now, then (off the UI thread) the
    /// CPU sample, archive stat, findings and the 32 KiB report.
    pub(crate) fn generate_diagnostic_report(
        &self,
        cx: &mut gpui_kit::Context<Self>,
    ) -> gpui_kit::Task<report::Report> {
        let limits_rx = self.limits_diagnostics();
        let archive_enabled = self.settings.session_archive_enabled;
        let archive_path = crate::settings::shared_data_dir().map(|d| tm_collector::archive::archive_path(&d));
        cx.spawn(async move |this, cx| {
            // `getDiagnostics().limits`, answered by the limits thread.
            let limits = match limits_rx {
                Some(rx) => {
                    let timeout = cx.background_executor().timer(Duration::from_secs(5));
                    futures_select(rx.recv(), timeout).await.and_then(|r| serde_json::to_value(r).ok())
                }
                None => None,
            };
            let now = now_ms();
            let snapshot = this.update(cx, |this, _| this.diagnostic_snapshot(limits, now)).unwrap_or(Value::Null);
            cx.background_executor()
                .spawn(async move {
                    let resources = resources::sample(Duration::from_millis(CPU_SAMPLE_MS));
                    // `getArchiveFileStat()` → `statArchiveFile()`.
                    let archive = if !archive_enabled {
                        json!({ "sessionArchivePresent": "not-applicable", "sessionArchiveFileSizeBytes": "not-applicable", "archiveStatFailureCode": "none" })
                    } else {
                        match archive_path.as_deref().map(std::fs::metadata) {
                            Some(Ok(meta)) => json!({ "sessionArchivePresent": true, "sessionArchiveFileSizeBytes": meta.len(), "archiveStatFailureCode": "none" }),
                            Some(Err(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                                json!({ "sessionArchivePresent": false, "sessionArchiveFileSizeBytes": 0, "archiveStatFailureCode": "none" })
                            }
                            _ => json!({ "sessionArchivePresent": "unknown", "sessionArchiveFileSizeBytes": null, "archiveStatFailureCode": "archive-stat-failed" }),
                        }
                    };
                    let mut merged = snapshot;
                    merged["resources"] = resources;
                    for key in ["sessionArchivePresent", "sessionArchiveFileSizeBytes", "archiveStatFailureCode"] {
                        if key == "archiveStatFailureCode" {
                            merged["storage"][key] = archive[key].clone();
                        } else {
                            merged["workload"][key] = archive[key].clone();
                        }
                    }
                    merged["workload"]["archiveStatFailureCode"] = archive["archiveStatFailureCode"].clone();
                    let findings = report::derive_findings(&merged, now);
                    merged["findings"] = Value::Array(findings);
                    report::format_report(&merged)
                })
                .await
        })
    }
}

/// The first of a value and a timer (a timeout without a futures crate).
async fn futures_select<T>(
    value: impl std::future::Future<Output = Result<T, async_channel::RecvError>>,
    timeout: impl std::future::Future<Output = ()>,
) -> Option<T> {
    use std::pin::pin;
    use std::task::Poll;
    let mut value = pin!(value);
    let mut timeout = pin!(timeout);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(v) = value.as_mut().poll(cx) {
            return Poll::Ready(v.ok());
        }
        if timeout.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn hub_target_and_stream_codes() {
        assert_eq!(hub_target(""), "none");
        assert_eq!(hub_target("http://127.0.0.1:17321"), "loopback");
        assert_eq!(hub_target("https://user:pw@192.168.1.5:443/x"), "lan");
        assert_eq!(hub_target("http://172.20.0.1"), "lan");
        assert_eq!(hub_target("http://172.40.0.1"), "remote");
        assert_eq!(hub_target("http://[fd00::1]:80"), "lan");
        assert_eq!(hub_target("https://hub.example.com"), "remote");
        assert_eq!(hub_transport("https://x"), "https");
        assert_eq!(hub_transport("ftp://x"), "none");
        assert_eq!(stream_detail_code("network", Some("ECONNRESET")), "connection-reset");
        assert_eq!(stream_detail_code("disconnected", None), "eof");
        assert_eq!(tick_reason_code("watch:codex"), "watch-event");
        assert_eq!(tick_reason_code("client:claude"), "targeted-client");
    }
}
