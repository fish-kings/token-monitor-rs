//! The headless Agent (upstream `src/agent/agent.js` + `runtime.js`):
//! resolve the configuration, collect usage (tm-collector) and limits
//! (tm-limits), build this device's record, and upload it to the Hub
//! (tm-sync) — continuously (`run`), once (`once`) or as a JSON preview
//! (`preview`, nothing uploaded or persisted). A bare interactive launch
//! shows the dashboard; everything else prints plain logs.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tm_collector::runtime::{CollectorEvent, CollectorHandle, CollectorHook, RuntimeConfig, WatchStatus};
use tm_collector::{CollectOptions, Tokscale};
use tm_core::UsageSummary;
use tm_core::history::History;
use tm_core::limits::LimitsSummary;
use tm_limits::http::Transport;
use tm_sync::client::HubEndpoint;
use tm_sync::client::scheduler::SyncUploadScheduler;
use tm_sync::client::uploader::{SyncUploader, UploadOptions};

use crate::config::{Arg, Env, app_version, parse_args, parse_boolean, pid_file_path, shared_data_dir};
use crate::settings::{Resolved, resolve_settings};
use crate::title_sync::AgentTitleSync;
use crate::tui::Dashboard;

/// Runs `command` and kills it after `timeout`.
pub fn run_with_timeout(mut command: Command, timeout: Duration) -> anyhow::Result<Output> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = command.spawn()?;
    let start = std::time::Instant::now();
    loop {
        if child.try_wait()?.is_some() {
            return Ok(child.wait_with_output()?);
        }
        if start.elapsed() > timeout {
            let _ = child.kill();
            anyhow::bail!("timed out");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The embedded Hub of Agent + Hub (`getCombined()`).
pub struct Combined {
    pub hub: Arc<tm_hub::HubHandle>,
    pub device: String,
    pub local: Option<Map<String, Value>>,
    pub hub_url: String,
    pub secret: String,
    pub port: u16,
    pub authenticated: bool,
    pub bind_host: String,
}

/// How the CLI launched the Agent.
pub struct Launch {
    /// The arguments after `tm` (and after `agent`), command first.
    pub argv: Vec<String>,
    pub env: Env,
    pub combined: Option<Combined>,
    /// A bare interactive launch: take over the terminal.
    pub dashboard: bool,
    pub transport: Arc<dyn Transport>,
}

/// Where status goes: the dashboard, or plain logs.
#[derive(Clone)]
enum Out {
    Dashboard(Arc<Dashboard>),
    Plain { dry_run: bool },
}

impl Out {
    fn warn(&self, message: &str) {
        match self {
            Out::Dashboard(d) => d.warn(message),
            Out::Plain { .. } => eprintln!("{message}"),
        }
    }

    /// `reportError(error, reason, source)`.
    fn error(&self, message: &str, reason: &str, source: &str) {
        match self {
            Out::Dashboard(d) => d.error(message, source),
            Out::Plain { .. } => eprintln!("[{}] ({reason}) {message}", iso_now()),
        }
    }

    /// The collector's `logger`.
    fn log(&self, message: &str) {
        match self {
            Out::Dashboard(d) => {
                if !message.starts_with("Watching ") {
                    d.warn(message);
                }
            }
            Out::Plain { dry_run: true } => eprintln!("{message}"),
            Out::Plain { dry_run: false } => println!("{message}"),
        }
    }
}

pub fn iso_now() -> String {
    chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn iso(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}

/// `computePeriodWindows(now)`: Today and Month keys with their local ends.
pub fn compute_period_windows(now: chrono::DateTime<chrono::Local>) -> Value {
    use chrono::{Datelike, TimeZone};
    let date = now.date_naive();
    let next_day = date + chrono::Duration::days(1);
    let (y, m) = if date.month() == 12 { (date.year() + 1, 1) } else { (date.year(), date.month() + 1) };
    let next_month = chrono::NaiveDate::from_ymd_opt(y, m, 1).unwrap_or(next_day);
    let at = |d: chrono::NaiveDate| {
        chrono::Local
            .from_local_datetime(&d.and_hms_opt(0, 0, 0).unwrap_or_default())
            .earliest()
            .map(|t| iso(t.timestamp_millis()))
            .unwrap_or_default()
    };
    let mut windows = json!({
        "today": { "key": date.format("%Y-%m-%d").to_string(), "endsAt": at(next_day) },
        "month": { "key": date.format("%Y-%m").to_string(), "endsAt": at(next_month) },
    });
    if let Ok(zone) = iana_time_zone::get_timezone() {
        windows["timeZone"] = json!(zone);
    }
    windows
}

/// The resolved Agent options (agent.js top level).
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub settings: Resolved,
    pub once: bool,
    pub dry_run: bool,
    pub interval_ms: u64,
    pub watch: bool,
    pub watch_debounce_ms: u64,
    pub clients: Vec<String>,
    pub all_time_since: String,
    pub command_timeout_ms: u64,
    /// `allTimeTimeoutMs`; `None` = the collector's default.
    pub all_time_timeout_ms: Option<u64>,
    pub limits_enabled: bool,
    pub limit_providers: Vec<String>,
    pub limits_refresh_ms: u64,
    pub limits_refresh_mode: tm_core::limits::schedule::RefreshMode,
    pub history: bool,
    pub history_interval_ms: u64,
    pub sync_session_titles: bool,
    pub projects: bool,
    pub session_archive: bool,
    pub wsl_scan: bool,
    pub opencode_local_limits: bool,
    pub opencode_ambient: bool,
    pub opencode_cookie: String,
}

fn arg(args: &BTreeMap<String, Arg>, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|k| match args.get(*k) {
        Some(Arg::Value(v)) => Some(v.clone()),
        Some(Arg::Flag) => Some("true".into()),
        None => None,
    })
}

fn truthy_arg(args: &BTreeMap<String, Arg>, keys: &[&str]) -> Option<String> {
    arg(args, keys).filter(|v| !v.is_empty())
}

fn bool_pref(prefs: &Map<String, Value>, key: &str) -> Option<String> {
    prefs.get(key).and_then(Value::as_bool).map(|b| b.to_string())
}

/// Resolves the Agent's options from flags, environment, saved settings
/// and (Agent + Hub) the role's local preferences.
pub fn resolve_config(
    argv: &[String],
    env: &Env,
    saved: Option<&crate::settings::Saved>,
    combined: Option<&Combined>,
) -> AgentConfig {
    let args = parse_args(argv);
    let command = argv.first().map(String::as_str).unwrap_or("");
    let once = args.get("once").is_some_and(Arg::truthy) || ["once", "preview"].contains(&command);
    let dry_run = args.get("dry-run").or(args.get("dryRun")).is_some_and(Arg::truthy) || command == "preview";
    let mut settings = resolve_settings(&args, env, saved);
    if let Some(c) = combined {
        settings.device_id =
            env.get("TOKEN_MONITOR_DEVICE_ID").filter(|v| !v.is_empty()).cloned().unwrap_or_else(|| c.device.clone());
        settings.hub_url = c.hub_url.clone();
        settings.secret = c.secret.clone();
    }
    let preferences = match combined {
        Some(c) => c.local.clone().unwrap_or_default(),
        None => settings.preferences.clone(),
    };
    if let Some(c) = combined
        && c.local.is_some()
        && settings.clients.is_none()
    {
        settings.selected_clients = preferences
            .get("clients")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect());
    }
    let env_v = |k: &str| env.get(k).cloned();
    let env_t = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let number = |v: Option<String>, fallback: u64| {
        v.and_then(|s| s.trim().parse::<f64>().ok())
            .filter(|n| n.is_finite() && *n >= 0.0)
            .map(|n| n as u64)
            .unwrap_or(fallback)
    };
    let interval_ms = number(
        truthy_arg(&args, &["interval", "intervalMs"]).or_else(|| env_t("TOKEN_MONITOR_INTERVAL_MS")),
        5 * 60 * 1000,
    );
    let flag = |keys: &[&str], var: &str, pref: &str, fallback: bool| {
        let value = arg(&args, keys).or_else(|| env_v(var)).or_else(|| bool_pref(&preferences, pref));
        parse_boolean(value.as_deref(), fallback)
    };
    let watch = flag(&["watch"], "TOKEN_MONITOR_WATCH", "watch", true);
    let watch_debounce_ms =
        number(truthy_arg(&args, &["watchDebounceMs"]).or_else(|| env_t("TOKEN_MONITOR_WATCH_DEBOUNCE_MS")), 1500);
    // A wizard selection uses today's identities; legacy CSVs need the
    // one-time migration.
    let clients_csv = match &settings.selected_clients {
        Some(list) => list.join(","),
        None => crate::seed_clients::seed_agent_clients(
            &crate::seed_clients::clients_csv_for_setting(settings.clients.as_deref()),
            env,
            !dry_run,
        ),
    };
    let clients = clients_csv.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    let all_time_since = truthy_arg(&args, &["since", "allTimeSince"])
        .or_else(|| env_t("TOKEN_MONITOR_ALL_TIME_SINCE"))
        .unwrap_or_else(|| tm_collector::DEFAULT_ALL_TIME_SINCE.into());
    let explicit_timeout = truthy_arg(&args, &["timeoutMs"]).or_else(|| env_t("TOKEN_MONITOR_TOKSCALE_TIMEOUT_MS"));
    let command_timeout_ms = number(explicit_timeout.clone(), 120_000);
    // Preserve an explicit legacy timeout for every period unless the
    // operator supplies the full-history override (agent.js:121-123).
    let all_time_arg = match args.get("allTimeTimeoutMs") {
        Some(Arg::Value(v)) => v.trim().parse::<f64>().ok().filter(|n| n.is_finite() && *n > 0.0).map(|n| n as u64),
        _ => None,
    };
    let all_time_timeout_ms = all_time_arg
        .or_else(|| {
            env.get("TOKEN_MONITOR_ALL_TIME_TIMEOUT_MS")
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .and_then(|v| v.parse::<f64>().ok())
                .map(|n| n.max(0.0) as u64)
        })
        .or_else(|| explicit_timeout.is_some().then_some(command_timeout_ms));
    let limits_enabled = flag(&["limits", "limitsEnabled"], "TOKEN_MONITOR_LIMITS_ENABLED", "limits", true);
    let providers_raw = arg(&args, &["limitProviders"]).or_else(|| env_v("TOKEN_MONITOR_LIMIT_PROVIDERS"));
    let provider_list: Option<Vec<String>> =
        providers_raw.map(|s| s.split(',').map(|p| p.trim().to_lowercase()).filter(|p| !p.is_empty()).collect());
    let limit_providers = tm_core::limits::catalog::parse_limit_providers(provider_list.as_deref())
        .into_iter()
        // The agent only uploads, and model lists stay on their device.
        .filter(|id| !tm_core::limits::catalog::is_model_list(id))
        .map(String::from)
        .collect();
    let limits_refresh_ms = tm_core::limits::schedule::normalize_limits_refresh_ms(
        truthy_arg(&args, &["limitsRefreshMs"])
            .or_else(|| env_t("TOKEN_MONITOR_LIMITS_REFRESH_MS"))
            .and_then(|s| s.parse().ok()),
    );
    let limits_refresh_mode = tm_core::limits::schedule::RefreshMode::normalize(
        &truthy_arg(&args, &["limitsRefreshMode"])
            .or_else(|| env_t("TOKEN_MONITOR_LIMITS_REFRESH_MODE"))
            .unwrap_or_default(),
    );
    let history = flag(&["history", "historyEnabled"], "TOKEN_MONITOR_HISTORY_ENABLED", "history", true);
    let history_interval_ms = tm_collector::graph::normalize_history_interval_ms(
        env_t("TOKEN_MONITOR_HISTORY_INTERVAL_MS").and_then(|s| s.parse().ok()),
    );
    let saved_consent = (combined.is_none_or(|c| settings.device_id == c.device))
        && preferences.get("syncSessionTitles") == Some(&Value::Bool(true));
    let titles_value = arg(&args, &["syncSessionTitles", "sync-session-titles"])
        .or_else(|| env_v("TOKEN_MONITOR_SYNC_SESSION_TITLES"))
        .or_else(|| saved_consent.then(|| "true".to_string()));
    let sync_session_titles = parse_boolean(titles_value.as_deref(), false);
    let projects = flag(&["projects", "projectsEnabled"], "TOKEN_MONITOR_PROJECTS_ENABLED", "projects", true);
    let session_archive = flag(
        &["sessionArchive", "sessionUsageArchiveEnabled"],
        "TOKEN_MONITOR_SESSION_USAGE_ARCHIVE_ENABLED",
        "sessionArchive",
        true,
    );
    let wsl_scan = flag(&["wslScan", "wslScanEnabled"], "TOKEN_MONITOR_WSL_SCAN", "wslScan", false);
    let opencode_local_limits = parse_boolean(
        arg(&args, &["opencode-local-limits", "opencodeLocalLimits", "opencodeLocalLimitsEnabled"])
            .or_else(|| env_v("TOKEN_MONITOR_OPENCODE_LOCAL_LIMITS"))
            .as_deref(),
        false,
    );
    let opencode_ambient = parse_boolean(
        arg(&args, &["opencode-ambient", "opencodeAmbient", "opencodeAmbientEnabled"])
            .or_else(|| env_v("TOKEN_MONITOR_OPENCODE_AMBIENT"))
            .as_deref(),
        true,
    );
    AgentConfig {
        settings,
        once,
        dry_run,
        interval_ms,
        watch,
        watch_debounce_ms,
        clients,
        all_time_since,
        command_timeout_ms,
        all_time_timeout_ms,
        limits_enabled,
        limit_providers,
        limits_refresh_ms,
        limits_refresh_mode,
        history,
        history_interval_ms,
        sync_session_titles,
        projects,
        session_archive,
        wsl_scan,
        opencode_local_limits,
        opencode_ambient,
        opencode_cookie: env.get("TOKEN_MONITOR_OPENCODE_COOKIE").map(|s| s.trim().to_string()).unwrap_or_default(),
    }
}

impl AgentConfig {
    /// The startup line.
    pub fn startup_message(&self) -> String {
        let onoff = |b: bool| if b { "on" } else { "off" };
        let limits = if self.limits_enabled {
            let providers =
                if self.limit_providers.is_empty() { "none".to_string() } else { self.limit_providers.join(",") };
            let cadence = if self.limits_refresh_mode == tm_core::limits::schedule::RefreshMode::Adaptive {
                "adaptive".to_string()
            } else {
                format!("{}ms", self.limits_refresh_ms)
            };
            format!("{providers}:{cadence}")
        } else {
            "off".into()
        };
        format!(
            "Token Monitor agent device={} hub={} intervalMs={} watch={} projects={} history={} sessionArchive={} limits={limits}",
            self.settings.device_id,
            self.settings.hub_url,
            self.interval_ms,
            self.watch,
            onoff(self.projects),
            onoff(self.history),
            onoff(self.session_archive),
        )
    }

    fn limits_config(&self) -> tm_limits::runtime::LimitsConfig {
        let mut settings = Map::new();
        settings.insert("claudeWebCookie".into(), json!(""));
        settings.insert("opencodeLocalLimitsEnabled".into(), json!(self.opencode_local_limits));
        settings.insert("opencodeAmbientEnabled".into(), json!(self.opencode_ambient));
        settings.insert("opencodeCookie".into(), json!(self.opencode_cookie));
        tm_limits::runtime::LimitsConfig {
            enabled: self.limits_enabled,
            refresh_ms: Some(self.limits_refresh_ms),
            refresh_mode: self.limits_refresh_mode,
            providers: Some(self.limit_providers.clone()),
            settings,
            device_id: Some(self.settings.device_id.clone()),
            previous_limits: None,
        }
    }
}

/// What the record builder needs from the latest collection.
#[derive(Default)]
struct Latest {
    summary: Option<UsageSummary>,
    collected_at: Option<chrono::DateTime<chrono::Local>>,
    history: Option<History>,
    limits: Option<LimitsSummary>,
    client_status: BTreeMap<String, &'static str>,
    client_health: Option<Value>,
}

fn build_record(config: &AgentConfig, latest: &Latest, collector: Option<&CollectorHandle>) -> Option<Value> {
    let summary = latest.summary.as_ref()?;
    let local = local_device();
    let collected = latest.collected_at.unwrap_or_else(chrono::Local::now);
    let updated_at = iso(collected.timestamp_millis());
    let ctx = tm_sync::record::RecordContext {
        device_id: &config.settings.device_id,
        local: Some(local),
        agent_version: app_version(),
        agent_runtime: "headless-agent",
        updated_at: &updated_at,
        projects_enabled: config.projects,
        tracked_clients: &config.clients,
        limits: latest.limits.as_ref(),
        history: latest.history.as_ref().filter(|_| config.history).map(tm_sync::record::history_json),
        history_disabled: !config.history,
        period_windows: Some(compute_period_windows(collected)),
        sync_upload_interval_ms: None,
        client_status: (!latest.client_status.is_empty()).then(|| json!(latest.client_status)),
        client_health: latest.client_health.clone(),
    };
    let mut record = tm_sync::record::device_record(summary, &ctx);
    // `composeNativeRanges` and `dailySessionPeriods` (collector.js:1787–1808).
    let mut ranges = Map::new();
    let mut windows = Map::new();
    let complete = tm_core::PeriodKind::RANGES.iter().all(|kind| {
        match (summary.ranges.get(kind), summary.range_windows.get(kind)) {
            (Some(period), Some((start, end))) => {
                ranges.insert(kind.id().into(), tm_sync::record::period_json(period, true));
                windows.insert(kind.id().into(), json!({ "start": start, "end": end }));
                true
            }
            _ => false,
        }
    });
    if complete {
        record["nativeRanges"] = Value::Object(ranges);
        record["nativeRangeWindows"] = Value::Object(windows);
        let today = record.pointer("/periodWindows/today/key").and_then(Value::as_str).map(String::from);
        if !config.dry_run
            && let Some(daily) = collector.and_then(|c| c.daily_sessions())
            && today.as_deref() == Some(daily.today_key.as_str())
        {
            let mut days: Map<String, Value> =
                daily.days.iter().map(|(k, p)| (k.clone(), tm_sync::record::period_json(p, true))).collect();
            days.insert(daily.today_key.clone(), tm_sync::record::period_json(&summary.today, true));
            record["dailySessionPeriods"] = Value::Object(days);
        }
    }
    Some(record)
}

/// This machine's identity (detected once).
pub fn local_device() -> &'static tm_core::device::LocalDevice {
    static DEVICE: std::sync::OnceLock<tm_core::device::LocalDevice> = std::sync::OnceLock::new();
    DEVICE.get_or_init(tm_core::device::LocalDevice::detect)
}

/// The PID file older desktop releases look for, removed on exit when it
/// is still ours.
struct PidFile {
    path: PathBuf,
    marker: String,
}

impl PidFile {
    fn register(env: &Env) -> Option<PidFile> {
        let path = pid_file_path(env);
        let _ = std::fs::create_dir_all(path.parent()?);
        let marker = format!("{} sqlite", std::process::id());
        std::fs::write(&path, &marker).ok()?;
        Some(PidFile { path, marker })
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        if std::fs::read_to_string(&self.path).is_ok_and(|s| s == self.marker) {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// SIGINT / SIGTERM / SIGHUP request a graceful stop.
pub static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    STOP.store(true, Ordering::SeqCst);
}

pub fn install_signal_handlers() {
    #[cfg(unix)]
    for sig in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
        // SAFETY: the handler only stores to an atomic.
        unsafe {
            libc::signal(sig, on_signal as *const () as libc::sighandler_t);
        }
    }
}

/// The uploader side (`postUsage` + `deliver`).
struct Delivery {
    uploader: SyncUploader,
    titles: AgentTitleSync,
    endpoint: HubEndpoint,
    transport: Arc<dyn Transport>,
    device_id: String,
    sync_session_titles: bool,
    out: Out,
}

impl Delivery {
    fn post(&mut self, summary: &Value) -> anyhow::Result<()> {
        let now = chrono::Utc::now().timestamp_millis();
        let device = summary.get("deviceId").and_then(Value::as_str).unwrap_or(&self.device_id).to_string();
        let titles = self.titles.negotiate(
            &self.endpoint.url,
            self.endpoint.secret.as_deref().unwrap_or(""),
            &device,
            self.sync_session_titles,
            now,
        );
        let options = UploadOptions {
            sync_session_titles: titles.sync_session_titles,
            session_title_sync_generation: titles.session_title_sync_generation,
            ..UploadOptions::default()
        };
        let out = self.out.clone();
        let logger = move |message: &str| out.warn(&format!("[sync] {message}"));
        let outcome =
            self.uploader.upload(self.transport.as_ref(), &self.endpoint, summary, &options, &logger, now).map_err(
                |e| anyhow::anyhow!("{}", if e.message.is_empty() { e.code.clone() } else { e.message.clone() }),
            )?;
        if !outcome.response.ok() {
            self.titles.invalidate();
            let text: String = outcome.response.text().chars().take(300).collect();
            anyhow::bail!("Hub responded {}: {text}", outcome.response.status);
        }
        Ok(())
    }
}

/// `deliver(summary)` after a successful post.
fn delivered(out: &Out, summary: &Value) {
    match out {
        Out::Dashboard(d) => d.synced(),
        Out::Plain { .. } => {
            let tokens = |k: &str| summary.pointer(&format!("/{k}/totalTokens")).cloned().unwrap_or(json!(0));
            println!(
                "[{}] posted {}: today={} month={} allTime={}",
                iso_now(),
                summary.get("deviceId").and_then(Value::as_str).unwrap_or(""),
                tokens("today"),
                tokens("month"),
                tokens("allTime"),
            );
        }
    }
}

/// Events the Agent's loop reacts to.
enum Signal {
    Collector(Box<CollectorEvent>),
    Limits(Box<LimitsSummary>),
    LimitsSettled,
    Quit,
}

/// The data directory used for the Agent's own files (anchor, archives).
fn data_dir(env: &Env) -> PathBuf {
    shared_data_dir(env)
}

/// Runs the Agent until it is stopped (or once). Returns the exit code.
pub fn run(launch: Launch) -> anyhow::Result<i32> {
    let Launch { argv, env, combined, dashboard, transport } = launch;
    let saved = crate::settings::read_settings_or_seed(&env)?;
    let config = resolve_config(&argv, &env, saved.as_ref(), combined.as_ref());
    // Only collection needs the scanner; preview stdout stays JSON.
    let tokscale = crate::scanner::ensure_scanner(&env, dashboard)?;
    let (quit_tx, quit_rx) = std::sync::mpsc::channel::<Signal>();
    let out = if dashboard {
        let tx = Mutex::new(quit_tx.clone());
        let quit: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(Signal::Quit);
        });
        let hub_info = combined.as_ref().map(|c| crate::tui::HubInfo {
            hub: c.hub.clone(),
            port: c.port,
            authenticated: c.authenticated,
            device: Some(c.device.clone()),
            bind_host: c.bind_host.clone(),
        });
        let view = Dashboard::start(
            &config.settings.device_id,
            &config.settings.hub_url,
            !config.settings.secret.is_empty(),
            hub_info,
            quit,
        );
        let notify = view.clone();
        crate::update::watch_updates(Arc::new(move |latest| notify.update_available(latest)), &env, transport.clone());
        Out::Dashboard(view)
    } else {
        Out::Plain { dry_run: config.dry_run }
    };
    let result = run_inner(&config, &env, &out, tokscale, quit_tx, quit_rx, transport);
    if let Out::Dashboard(view) = &out {
        view.close();
    }
    if let Some(c) = &combined
        && let Err(error) = c.hub.stop()
    {
        eprintln!("{error}");
        return Ok(1);
    }
    result
}

fn run_inner(
    config: &AgentConfig,
    env: &Env,
    out: &Out,
    tokscale: Arc<Tokscale>,
    signal_tx: std::sync::mpsc::Sender<Signal>,
    signals: std::sync::mpsc::Receiver<Signal>,
    transport: Arc<dyn Transport>,
) -> anyhow::Result<i32> {
    let startup = config.startup_message();
    if config.dry_run {
        eprintln!("{startup}");
    } else if matches!(out, Out::Plain { .. }) {
        println!("{startup}");
    }
    if !config.dry_run && matches!(out, Out::Plain { .. }) && config.settings.secret.is_empty() {
        eprintln!("Warning: TOKEN_MONITOR_SECRET is not set. Posting without authorization header.");
    }
    install_signal_handlers();
    // Keep advertising the PID (`registerPidFile`).
    let _pid = (!config.dry_run).then(|| PidFile::register(env)).flatten();
    let dir = data_dir(env);
    let warn_out = out.clone();
    let warn: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |m: &str| warn_out.warn(m));
    let mut titles = AgentTitleSync::new(&dir, transport.clone(), warn);
    let endpoint = HubEndpoint::new(&config.settings.hub_url, Some(&config.settings.secret));
    // Reconcile old destinations even if the first scan later fails. Dry
    // runs never touch the private cleanup state or the network.
    if !config.dry_run {
        titles.negotiate(
            &endpoint.url,
            &config.settings.secret,
            &config.settings.device_id,
            config.sync_session_titles,
            chrono::Utc::now().timestamp_millis(),
        );
    }
    if STOP.load(Ordering::SeqCst) {
        return Ok(0);
    }
    // The sink: ordered, latest wins, limits-only records batched
    // (`createOrderedSink` + `createLimitsUploadBatcher`).
    let delivery = Arc::new(Mutex::new(Delivery {
        uploader: SyncUploader::new(),
        titles,
        endpoint,
        transport,
        device_id: config.settings.device_id.clone(),
        sync_session_titles: config.sync_session_titles,
        out: out.clone(),
    }));
    let sink_out = out.clone();
    let sink_delivery = delivery.clone();
    let failed = Arc::new(AtomicBool::new(false));
    let sink_failed = failed.clone();
    let error_out = out.clone();
    let mut scheduler = (!config.dry_run).then(|| {
        SyncUploadScheduler::new(
            0,
            Box::new(move |summary: &Value| {
                if let Out::Dashboard(d) = &sink_out {
                    d.uploading();
                }
                let result = sink_delivery.lock().unwrap_or_else(|e| e.into_inner()).post(summary);
                match &result {
                    Ok(()) => delivered(&sink_out, summary),
                    Err(_) => sink_failed.store(true, Ordering::SeqCst),
                }
                result
            }),
            Some(Box::new(move |error: &anyhow::Error| error_out.error(&error.to_string(), "sink", "sink"))),
        )
    });
    // Limits.
    let limits_service = config.limits_enabled.then(|| {
        let registry = Arc::new(tm_limits::registry::Registry::builtin());
        tm_limits::service::LimitsService::start(tm_limits::service::ServiceOptions {
            registry,
            config: config.limits_config(),
            env: tm_limits::process_env(),
            resolver: None,
            on_slot_resolved: None,
            on_credential_renewed: None,
            snapshot_path: (!config.dry_run).then(|| dir.join("rs-agent-limits-snapshot.json")),
            initial_demand: vec!["agent".into()],
        })
    });
    if let Some(service) = &limits_service {
        let updates = service.updates();
        let tx = signal_tx.clone();
        std::thread::spawn(move || {
            while let Ok(update) = updates.recv_blocking() {
                if let tm_limits::service::LimitsUpdate::Snapshot(summary) = update
                    && tx.send(Signal::Limits(Box::new(summary))).is_err()
                {
                    break;
                }
            }
        });
        if config.once {
            let reply = service.refresh(tm_core::limits::RefreshScope::default(), "startup-once");
            let tx = signal_tx.clone();
            std::thread::spawn(move || {
                let _ = reply.recv_blocking();
                let _ = tx.send(Signal::LimitsSettled);
            });
        }
    }
    // Usage.
    let options = CollectOptions {
        clients: config.clients.clone(),
        all_time_since: config.all_time_since.clone(),
        projects: config.projects,
        native_ranges: true,
        week_starts_on: tm_sync::fixed_range::SYNC_WEEK_STARTS_ON as u32,
        daily_session_sync: !config.dry_run,
        command_timeout_ms: Some(config.command_timeout_ms),
        all_time_timeout_ms: config.all_time_timeout_ms,
    };
    let anchor = (!config.once && !config.dry_run).then(|| dir.clone());
    let mut runtime =
        RuntimeConfig::new(options.clone(), if config.watch { "live" } else { "interval" }, config.interval_ms)
            .with_anchor_dir(anchor);
    runtime.watch_debounce = Duration::from_millis(config.watch_debounce_ms);
    runtime.history_enabled = config.history;
    runtime.history_interval = Duration::from_millis(config.history_interval_ms);
    runtime.self_sync = true;
    runtime.pricing_refresh = !config.once;
    if config.session_archive && !config.dry_run {
        runtime.daily_archive = Some(tm_collector::daily_archive::DailyHistoryArchive::in_data_dir(&dir));
    } else {
        runtime.daily_archive = None;
    }
    let mut hooks: Vec<Arc<dyn CollectorHook>> = Vec::new();
    if cfg!(windows) && config.wsl_scan {
        hooks.push(Arc::new(tm_collector::hooks::WslHook::new(tokscale.clone(), options.clone())));
    }
    hooks.push(Arc::new(tm_collector::session_metadata::SessionMetadataHook::default()));
    let mut dots = None;
    if config.dry_run && config.session_archive {
        // Dry runs replay the archive from a private in-memory copy.
        hooks.push(Arc::new(tm_collector::hooks::SessionArchiveHook::read_only_in_data_dir(&dir, &options.clients)));
    }
    if !config.dry_run {
        hooks.push(Arc::new(tm_collector::hooks::ProjectRootHook::in_data_dir(&dir)));
        hooks.push(Arc::new(tm_collector::client_archive::ClientArchiveHook::in_data_dir(&dir, &options.clients)));
        let codex = Arc::new(tm_collector::codex_dots::CodexDotsHook::in_data_dir(
            &dir,
            tokscale.clone(),
            options.clone(),
            true,
        ));
        hooks.push(codex.clone());
        dots = Some(codex.clone());
        if config.session_archive {
            let hook = Arc::new(tm_collector::hooks::SessionArchiveHook::in_data_dir(&dir, &options.clients));
            let keys = codex.clone();
            hook.set_source_keys(Arc::new(move || keys.session_keys()));
            hooks.push(hook);
        }
    }
    let collector = CollectorHandle::start(tokscale, runtime, hooks, None);
    if let Some(d) = &dots {
        d.set_wake(collector.client_waker("codex"));
    }
    {
        let events = collector.events();
        let tx = signal_tx.clone();
        std::thread::spawn(move || {
            while let Ok(event) = events.recv_blocking() {
                if tx.send(Signal::Collector(Box::new(event))).is_err() {
                    break;
                }
            }
        });
    }
    // The loop (`createDeviceRuntime`'s onRecord + the once barrier).
    let mut latest = Latest::default();
    let mut usage_settled = false;
    let mut limits_settled = !config.once || limits_service.is_none();
    // The Rust collector reports History after the tick it belongs to;
    // a one-shot record waits for it (upstream builds both in one scan).
    let mut history_settled = !config.once || !config.history;
    let mut exit = 0;
    let mut last_record: Option<Value> = None;
    loop {
        if STOP.load(Ordering::SeqCst) {
            break;
        }
        let signal = match signals.recv_timeout(Duration::from_millis(200)) {
            Ok(s) => s,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        let mut usage_record = false;
        // A History refresh rides the next record; alone it waits for the
        // quiet period like a limits update, so a tick and its History
        // coalesce into one upload.
        let mut deferred = false;
        match signal {
            Signal::Quit => break,
            Signal::LimitsSettled => limits_settled = true,
            Signal::Limits(summary) => {
                latest.limits = Some(*summary);
                if latest.summary.is_some()
                    && let Some(record) = build_record(config, &latest, Some(&collector))
                {
                    if let Out::Dashboard(d) = out {
                        d.record(&record, latest.summary.as_ref(), latest.limits.as_ref(), false);
                    }
                    if let Some(s) = &scheduler {
                        s.enqueue(record.clone(), None, true);
                    }
                    last_record = Some(record);
                }
            }
            Signal::Collector(event) => match *event {
                CollectorEvent::Tick(report) => {
                    latest.summary = Some(report.summary);
                    latest.collected_at = Some(report.collected_at);
                    latest.client_status = report.client_status;
                    if report.client_health.is_some() {
                        latest.client_health = report.client_health;
                    }
                    usage_record = true;
                }
                CollectorEvent::History { history, .. } => {
                    history_settled = true;
                    if config.history {
                        latest.history = Some(history);
                        usage_record = latest.summary.is_some();
                        deferred = true;
                    }
                }
                CollectorEvent::Error { reason, message } => {
                    if reason == "watch" {
                        out.log(&message);
                        continue;
                    }
                    if reason == "history" {
                        history_settled = true;
                    }
                    out.error(&message, &reason, if reason == "history" { "runtime" } else { "usage" });
                    if config.once && !usage_settled && reason != "history" {
                        exit = 1;
                        break;
                    }
                }
                CollectorEvent::Watch(status) => {
                    let message = match status {
                        WatchStatus::Native { dirs } => format!("Watching {dirs} source directories for changes"),
                        WatchStatus::Polling { dirs } => format!("Watching {dirs} source directories (polling)"),
                        WatchStatus::NoSources => "No source directories to watch; collecting on the interval.".into(),
                        WatchStatus::IntervalFallback(reason) => {
                            format!("File watching unavailable ({reason}); collecting on the interval.")
                        }
                        WatchStatus::Disabled => continue,
                    };
                    if !config.once {
                        out.log(&message);
                    }
                }
                CollectorEvent::Preview { .. } => {}
            },
        }
        if usage_record && let Some(record) = build_record(config, &latest, Some(&collector)) {
            if let Out::Dashboard(d) = out {
                d.record(&record, latest.summary.as_ref(), latest.limits.as_ref(), true);
            }
            if let Some(s) = &scheduler {
                s.enqueue(record.clone(), None, deferred);
            }
            last_record = Some(record);
            usage_settled = true;
        }
        if config.once && usage_settled && limits_settled && history_settled {
            break;
        }
    }
    if config.once && exit == 0 {
        if config.dry_run {
            if let Some(record) = &last_record {
                println!("{}", serde_json::to_string_pretty(record)?);
            }
        } else if let Some(s) = &scheduler {
            s.flush();
            if failed.load(Ordering::SeqCst) {
                exit = 1;
            }
        }
    }
    if let Some(s) = scheduler.as_mut() {
        s.stop();
    }
    if let Some(service) = &limits_service {
        service.stop();
    }
    collector.stop_and_join();
    Ok(exit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_flags_env_and_saved_preferences() {
        let env: Env = [
            (
                "TOKEN_MONITOR_SHARED_DIR".to_string(),
                std::env::temp_dir().join("tm-cli-agent-cfg").display().to_string(),
            ),
            ("TOKEN_MONITOR_WATCH".to_string(), "false".to_string()),
        ]
        .into();
        let saved: crate::settings::Saved = serde_json::from_value(json!({
            "version": 1, "hubUrl": "http://hub", "secret": "s", "deviceId": "mac", "history": false, "clients": ["claude"]
        }))
        .unwrap();
        let argv: Vec<String> =
            ["preview", "--interval", "1000", "--sync-session-titles", "true"].iter().map(|s| s.to_string()).collect();
        let c = resolve_config(&argv, &env, Some(&saved), None);
        assert!(c.once && c.dry_run);
        assert_eq!(c.interval_ms, 1000);
        assert!(!c.watch && !c.history && c.projects && c.sync_session_titles);
        assert_eq!(c.clients, vec!["claude".to_string()]);
        assert!(
            c.startup_message()
                .starts_with("Token Monitor agent device=mac hub=http://hub intervalMs=1000 watch=false")
        );
    }

    #[test]
    fn period_windows_have_keys() {
        let w = compute_period_windows(chrono::Local::now());
        assert_eq!(w["today"]["key"].as_str().unwrap().len(), 10);
        assert_eq!(w["month"]["key"].as_str().unwrap().len(), 7);
    }
}
