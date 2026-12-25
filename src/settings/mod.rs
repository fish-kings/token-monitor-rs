//! Settings persistence.
//!
//! The installed upstream app owns `settings.json`; the rewrite must never
//! write it. On load the upstream file is the base and this app's own
//! `rs-settings.json` (same data directory, same key names and value formats)
//! is overlaid on it key by key. `save` writes every key this app manages
//! into `rs-settings.json`, keeping any other key already in that file, via a
//! temporary file and a rename so a crash never leaves a half-written file.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
pub mod appearance;
pub mod collection;
pub mod home;
pub mod limits;
pub mod sync;
pub mod view_state;
pub mod window;

use tm_collector::graph::normalize_history_interval_ms;
use tm_collector::{CollectOptions, DEFAULT_ALL_TIME_SINCE};

/// Upstream default `refreshMs`.
const DEFAULT_REFRESH_MS: u64 = 15_000;
/// `DEFAULT_HOME_MODULE_ORDER` (`homeModulePreferences.js`).
pub const DEFAULT_HOME_MODULE_ORDER: &str = "limits,tool,model,session,device,trends,subscriptions";
/// Default `hiddenHomeModules` (`homeModulePreferences.js` defaults).
pub const DEFAULT_HIDDEN_HOME_MODULES: &str = "tool,device";
/// `HOME_MODULE_COUNT_MAX`
const HOME_MODULE_COUNT_MAX: i64 = 50;
/// `HOME_MODULE_COUNT_DEFAULTS`
const HOME_MODULE_COUNT_DEFAULTS: [(&str, usize); 4] = [("tool", 5), ("model", 5), ("session", 5), ("device", 4)];
/// `defaultViewDisplayPreferences().hiddenViews`
pub const DEFAULT_HIDDEN_VIEWS: &str = "status";
/// `collection.mts` fixed intervals.
pub const COLLECTION_INTERVALS_MS: [u64; 3] = [300_000, 900_000, 1_800_000];
/// Upstream's file, read only.
pub const UPSTREAM_FILE: &str = "settings.json";
/// This app's overlay.
pub const RS_FILE: &str = "rs-settings.json";

/// Upstream `resettableSettingsDefaults` for the keys the panel can reset.
pub mod defaults {
    pub const LANGUAGE: &str = "auto";
    pub const CURRENCY: &str = "USD";
    pub const COLLECTION_MODE: &str = "live";
    pub const HISTORY_INTERVAL_MS: u64 = 900_000;
    pub const MODEL_RANKING_METRIC: &str = "tokens";
}

#[derive(Debug, Clone)]
pub struct Settings {
    pub collect: CollectOptions,
    pub refresh_ms: u64,
    /// `deviceId`: this machine's id in synced device lists (empty → derived).
    pub device_id: Option<String>,
    /// `showToolIcons` (default on): brand / OS marks on rows, else dots.
    pub show_tool_icons: bool,
    /// `homeModuleOrder`, comma-separated module ids (normalized by Home).
    pub home_module_order: String,
    /// `hiddenHomeModules`, comma-separated module ids.
    pub hidden_home_modules: String,
    /// `homeModuleCounts`, already normalized (`normalizeHomeModuleCounts`).
    pub home_module_counts: [(&'static str, usize); 4],
    /// `heatmapMetric`: the Home activity heatmap colours by `cost` or `tokens`.
    pub heatmap_metric: String,
    /// `homeActiveDaysWindow`: `all` | `year`.
    pub home_active_days_window: String,
    /// `showExactHomeTrendTokens`: exact tokens in the Home trend tooltip.
    pub show_exact_home_trend_tokens: bool,
    /// `language`: `auto` or a locale code.
    pub language: String,
    /// `currency`: a `tm_core::currency` code.
    pub currency: String,
    /// `currencyRates`: manual USD rate overrides by currency code.
    pub currency_rates: Map<String, Value>,
    /// `collectionMode`: `live` | `smart` | `interval`.
    pub collection_mode: String,
    /// `collectionIntervalMs`: one of [`COLLECTION_INTERVALS_MS`].
    pub collection_interval_ms: u64,
    /// `historyEnabled`: collect trend history (the Trends view).
    pub history_enabled: bool,
    /// `historyIntervalMs` (5–60 minutes).
    pub history_interval_ms: u64,
    /// `viewDisplayOrder`: comma-separated view ids; empty = default order.
    /// M8d `serviceProviderDisplayOrder` / `hiddenServiceProviders`: the
    /// Status view's provider order and hidden set (comma lists).
    pub service_provider_display_order: String,
    pub hidden_service_providers: String,
    /// `serviceStatusRefreshMs` (0 = Manual).
    pub service_status_refresh_ms: u64,
    /// M8d `discordRpcEnabled` (Discord Rich Presence).
    pub discord_rpc_enabled: bool,
    /// M8d `exportAutoEnabled` / `exportDir` / `exportIntervalMs`.
    pub export_auto_enabled: bool,
    pub export_dir: String,
    pub export_interval_ms: u64,
    pub view_display_order: String,
    /// `hiddenViews`: comma-separated view ids kept out of the switcher.
    pub hidden_views: String,
    /// `projectBreakdownMode`: `tool` | `model`.
    pub project_breakdown_mode: String,
    /// `modelRankingMetric`: `tokens` | `cost`.
    pub model_ranking_metric: String,
    /// `hiddenClients` / `pinnedClients` / `clientDisplayOrder`: the Tools
    /// list's visibility, pins and order (`tm_core::client_prefs`).
    pub hidden_clients: String,
    pub pinned_clients: String,
    pub client_display_order: String,
    pub appearance: appearance::AppearanceSettings,
    /// `periodMonthMode`: the MONTH tab's range (`month`, `yesterday`,
    /// `week`, `last7`, `last30`).
    pub period_month_mode: String,
    /// `sessionUsageArchiveEnabled`: keep deleted sessions' usage.
    pub session_archive_enabled: bool,
    /// `wslScanEnabled` (Windows only).
    pub wsl_scan_enabled: bool,
    /// `customScanPaths`: `{ clientId: [dir, …] }` extra scanner roots.
    pub custom_scan_paths: Value,
    /// `limitsEnabled` (default on).
    pub limits_enabled: bool,
    /// `limitProviders`: enabled limits providers in order; `None` (never
    /// saved) means every provider.
    pub limit_providers: Option<Vec<String>>,
    /// `limitsRefreshMs`: one of `tm_core::limits::schedule::LIMIT_REFRESH_VALUES`.
    pub limits_refresh_ms: u64,
    /// `limitsRefreshMode`: `fixed` | `adaptive`.
    pub limits_refresh_mode: String,
    /// Provider-owned limits settings (non-secret keys the registered
    /// providers declare, by upstream name). Credentials never live here.
    pub limits_provider_settings: Map<String, Value>,
    /// `showLimitUsed`: limit readings and bars show the used share instead
    /// of the remaining one (default off).
    pub show_limit_used: bool,
    /// `homeLimitDisplayMode`: `default` (the recommended `rows`), `rows`,
    /// `text` or `bars` (see [`resolve_home_limit_display_mode`]).
    pub home_limit_display_mode: String,
    /// Multi-device sync (`hubMode`, `hubUrl`, …); read from
    /// `rs-settings.json` only (see [`sync`]).
    pub sync: sync::SyncSettings,
    /// Window, tray and startup preferences (M7a, see [`window`]).
    pub window: window::WindowSettings,
    /// Edge dock (`edgeDock*`, M7b, see [`crate::edge_dock::settings`]).
    pub edge_dock: crate::edge_dock::settings::EdgeDockSettings,
    /// Notch panel (`notch*`, M7c, see [`crate::notch::settings`]).
    pub notch: crate::notch::settings::NotchSettings,
    /// Floating bubble (`floatingBubble*`, M7d, see [`crate::floating_bubble::settings`]).
    pub floating_bubble: crate::floating_bubble::settings::FloatingBubbleSettings,
    /// App updates (`appUpdate`, `automaticAppUpdates`, `appUpdateRepo`; M7d,
    /// `rs-settings.json` only, see [`crate::updater::settings`]).
    pub app_update: crate::updater::settings::AppUpdateSettings,
    /// Dashboard (`dashboard*`, M8a, see [`crate::dashboard::settings`]).
    pub dashboard: crate::dashboard::settings::DashboardSettings,
    /// `modelAliases`: `{ alias: canonical }` (normalized on use).
    pub model_aliases: Value,
    /// `modelAliasGrouping`: `off` | `duplicates` | `prefix`.
    pub model_alias_grouping: String,
    /// `separateQoderClients`: Qoder and Qoder CN as two Tools rows.
    pub separate_qoder_clients: bool,
    /// `seededClientSplits`: split ids already evaluated (`seedSplitClients`).
    pub seeded_client_splits: String,
    /// `codexDotsEnabled`: run the Codex Dots live observer.
    pub codex_dots_enabled: bool,
    /// M11 WP-Main keys (see [`home`]).
    pub home: home::HomeSettings,
    /// M11 WP-Collection keys (see [`collection`]).
    pub collection: collection::CollectionSettings,
    /// M11 S1: `lastViewState`, `limitsHistoryWindows`, `windowMaximized`.
    pub view_state: view_state::ViewStateSettings,
    /// The upstream `settings.json`, when one was read.
    pub source: Option<PathBuf>,
    /// Where `save` writes (`<data dir>/rs-settings.json`).
    pub rs_path: Option<PathBuf>,
}

/// `HOME_LIMIT_DISPLAY_MODES` (`homeModulePreferences.js`).
const HOME_LIMIT_DISPLAY_MODES: [&str; 3] = ["rows", "text", "bars"];

/// `normalizeHomeLimitDisplayMode`: a known layout, else `default`.
pub fn normalize_home_limit_display_mode(value: &str) -> &'static str {
    HOME_LIMIT_DISPLAY_MODES.into_iter().find(|m| *m == value).unwrap_or("default")
}

/// `resolveHomeLimitDisplayMode`: `default` follows the recommended `rows`.
pub fn resolve_home_limit_display_mode(value: &str) -> &'static str {
    match normalize_home_limit_display_mode(value) {
        "default" => "rows",
        mode => mode,
    }
}

/// `sharedDataDir()` in upstream `src/shared/config.js`.
pub fn shared_data_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Token Monitor")
    } else if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home.join("AppData/Roaming")).join("Token Monitor")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home.join(".config")).join("Token Monitor")
    })
}

fn read_object(path: &Path) -> Option<Map<String, Value>> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice::<Value>(&bytes).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            collect: CollectOptions::default(),
            refresh_ms: DEFAULT_REFRESH_MS,
            device_id: None,
            show_tool_icons: true,
            home_module_order: DEFAULT_HOME_MODULE_ORDER.into(),
            hidden_home_modules: DEFAULT_HIDDEN_HOME_MODULES.into(),
            home_module_counts: HOME_MODULE_COUNT_DEFAULTS,
            heatmap_metric: "cost".into(),
            home_active_days_window: "all".into(),
            show_exact_home_trend_tokens: false,
            language: defaults::LANGUAGE.into(),
            currency: defaults::CURRENCY.into(),
            currency_rates: Map::new(),
            collection_mode: defaults::COLLECTION_MODE.into(),
            collection_interval_ms: COLLECTION_INTERVALS_MS[0],
            history_enabled: true,
            history_interval_ms: defaults::HISTORY_INTERVAL_MS,
            service_provider_display_order: String::new(),
            hidden_service_providers: String::new(),
            service_status_refresh_ms: 60_000,
            discord_rpc_enabled: false,
            export_auto_enabled: false,
            export_dir: String::new(),
            export_interval_ms: crate::export::DEFAULT_INTERVAL_MS,
            view_display_order: String::new(),
            hidden_views: DEFAULT_HIDDEN_VIEWS.into(),
            project_breakdown_mode: "tool".into(),
            model_ranking_metric: defaults::MODEL_RANKING_METRIC.into(),
            hidden_clients: String::new(),
            pinned_clients: String::new(),
            client_display_order: String::new(),
            appearance: appearance::AppearanceSettings::default(),
            period_month_mode: "month".into(),
            session_archive_enabled: true,
            wsl_scan_enabled: false,
            custom_scan_paths: Value::Object(Map::new()),
            limits_enabled: true,
            limit_providers: None,
            limits_refresh_ms: tm_core::limits::model::DEFAULT_LIMITS_REFRESH_MS,
            limits_refresh_mode: "fixed".into(),
            limits_provider_settings: Map::new(),
            show_limit_used: false,
            home_limit_display_mode: "default".into(),
            sync: sync::SyncSettings::default(),
            window: window::WindowSettings::default(),
            edge_dock: crate::edge_dock::settings::EdgeDockSettings::default(),
            notch: crate::notch::settings::NotchSettings::default(),
            floating_bubble: crate::floating_bubble::settings::FloatingBubbleSettings::default(),
            app_update: crate::updater::settings::AppUpdateSettings::default(),
            dashboard: crate::dashboard::settings::DashboardSettings::default(),
            model_aliases: Value::Object(Map::new()),
            model_alias_grouping: "off".into(),
            separate_qoder_clients: false,
            seeded_client_splits: String::new(),
            // `codexDotsEnabled: env.TOKEN_MONITOR_CODEX_LOCAL_USAGE === '1'`.
            codex_dots_enabled: std::env::var("TOKEN_MONITOR_CODEX_LOCAL_USAGE").is_ok_and(|v| v == "1"),
            home: home::HomeSettings::default(),
            collection: collection::CollectionSettings::default(),
            view_state: view_state::ViewStateSettings::default(),
            source: None,
            rs_path: None,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        match shared_data_dir() {
            Some(dir) => Self::load_from(&dir),
            None => Self::default(),
        }
    }

    /// Upstream `settings.json` overlaid with `rs-settings.json` from `dir`.
    pub fn load_from(dir: &Path) -> Self {
        let upstream_path = dir.join(UPSTREAM_FILE);
        let upstream = read_object(&upstream_path);
        let overlay = read_object(&dir.join(RS_FILE)).unwrap_or_default();
        let mut merged = upstream.clone().unwrap_or_default();
        let sync = sync::SyncSettings::from_json(&overlay);
        let window_bounds = window::bounds_from(&overlay);
        let window_maximized = view_state::ViewStateSettings::maximized_from_overlay(&overlay);
        let dashboard_bounds = crate::dashboard::settings::DashboardSettings::from_json(&overlay).window_bounds;
        let bubble_bounds = crate::floating_bubble::settings::bounds_from(&overlay);
        let app_update = crate::updater::settings::AppUpdateSettings::from_overlay(&overlay);
        let antigravity = overlay.get(limits::ANTIGRAVITY_LOCAL_ACCOUNT).filter(|v| v.is_object()).cloned();
        for (key, value) in overlay {
            merged.insert(key, value);
        }
        let mut settings = Self::from_json(&Value::Object(merged));
        settings.sync = sync;
        settings.window.window_bounds = window_bounds;
        settings.view_state.window_maximized = window_maximized;
        settings.dashboard.window_bounds = dashboard_bounds;
        settings.floating_bubble.bounds = bubble_bounds;
        settings.app_update = app_update;
        // What this app saw signed in itself, not what upstream's did.
        if let Some(account) = antigravity {
            settings.limits_provider_settings.insert(limits::ANTIGRAVITY_LOCAL_ACCOUNT.into(), account);
        }
        settings.source = upstream.map(|_| upstream_path);
        settings.rs_path = Some(dir.join(RS_FILE));
        // `seedSplitClients`: every launch is evaluated; the marker records
        // the decision so a later deliberate untrack is respected.
        let seed = tm_core::client_prefs::seed_split_clients(&settings.collect.clients, &settings.seeded_client_splits);
        if !seed.evaluated.is_empty() {
            settings.collect.clients = seed.clients;
            let mut applied: Vec<String> = settings
                .seeded_client_splits
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .collect();
            for id in seed.evaluated {
                if !applied.contains(&id) {
                    applied.push(id);
                }
            }
            settings.seeded_client_splits = applied.join(",");
            let _ = settings.save();
        }
        settings
    }

    /// Read every managed key from a saved settings object.
    pub fn from_json(saved: &Value) -> Self {
        let mut settings = Settings::default();
        let str_of = |key: &str| saved.get(key).and_then(Value::as_str);
        let bool_of = |key: &str| saved.get(key).and_then(Value::as_bool);
        if let Some(clients) = str_of("clients") {
            let list: Vec<String> =
                clients.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
            if !list.is_empty() {
                settings.collect.clients = list;
            }
        }
        settings.collect.all_time_since =
            str_of("allTimeSince").filter(|s| is_day_key(s)).unwrap_or(DEFAULT_ALL_TIME_SINCE).to_string();
        if let Some(ms) = saved.get("refreshMs").and_then(Value::as_u64).filter(|ms| *ms >= 1_000) {
            settings.refresh_ms = ms;
        }
        if let Some(projects) = bool_of("projectsEnabled") {
            settings.collect.projects = projects;
        }
        settings.device_id = str_of("deviceId").map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        if let Some(aliases) = saved.get("modelAliases").filter(|v| v.is_object()) {
            settings.model_aliases = aliases.clone();
        }
        settings.model_alias_grouping =
            tm_core::model_alias::normalize_grouping(str_of("modelAliasGrouping").unwrap_or("")).to_string();
        settings.separate_qoder_clients = bool_of("separateQoderClients") == Some(true);
        settings.seeded_client_splits = str_of("seededClientSplits").unwrap_or("").to_string();
        // `parseBoolean(merged.codexDotsEnabled, false)`; absent keeps the
        // environment default.
        match saved.get("codexDotsEnabled") {
            Some(Value::Bool(b)) => settings.codex_dots_enabled = *b,
            None | Some(Value::Null) => {}
            Some(Value::String(s)) if s.is_empty() => {}
            Some(other) => {
                let text = other.as_str().map(String::from).unwrap_or_else(|| other.to_string());
                settings.codex_dots_enabled = ["1", "true", "yes", "on"].contains(&text.trim().to_lowercase().as_str());
            }
        }
        // `toolIconsEnabled`: on unless explicitly turned off.
        settings.show_tool_icons = bool_of("showToolIcons") != Some(false);
        if let Some(order) = saved.get("homeModuleOrder").and_then(id_list) {
            settings.home_module_order = order;
        }
        if let Some(hidden) = saved.get("hiddenHomeModules").and_then(id_list) {
            settings.hidden_home_modules = hidden;
        }
        settings.home_module_counts = normalize_home_module_counts(saved.get("homeModuleCounts"));
        // `normalizeHeatmapMetric` / `activeDaysWindow` / `parseBoolean`.
        if let Some(metric) = saved.get("heatmapMetric").and_then(Value::as_str).map(str::trim)
            && (metric == "cost" || metric == "tokens")
        {
            settings.heatmap_metric = metric.into();
        }
        if let Some(window) = saved.get("homeActiveDaysWindow").and_then(Value::as_str).map(str::trim)
            && (window == "all" || window == "year")
        {
            settings.home_active_days_window = window.into();
        }
        settings.show_exact_home_trend_tokens = bool_of("showExactHomeTrendTokens") == Some(true);
        settings.language = crate::i18n::normalize_language(str_of("language").unwrap_or("auto")).to_string();
        settings.currency = tm_core::currency::normalize(str_of("currency").unwrap_or("USD")).to_string();
        settings.currency_rates = saved
            .get("currencyRates")
            .and_then(Value::as_object)
            .map(|rates| {
                rates
                    .iter()
                    .filter(|(_, v)| v.as_f64().is_some_and(tm_core::currency::is_valid_rate))
                    .map(|(k, v)| (tm_core::currency::normalize(k).to_string(), v.clone()))
                    .collect()
            })
            .unwrap_or_default();
        // `normalizeCollectionPreferences`
        if let Some(mode) =
            str_of("collectionMode").map(str::trim).filter(|m| ["live", "smart", "interval"].contains(m))
        {
            settings.collection_mode = mode.into();
        }
        if let Some(ms) =
            saved.get("collectionIntervalMs").and_then(Value::as_u64).filter(|ms| COLLECTION_INTERVALS_MS.contains(ms))
        {
            settings.collection_interval_ms = ms;
        }
        settings.history_enabled = bool_of("historyEnabled") != Some(false);
        settings.history_interval_ms =
            normalize_history_interval_ms(saved.get("historyIntervalMs").and_then(Value::as_u64));
        if let Some(v) = saved.get("serviceProviderDisplayOrder") {
            settings.service_provider_display_order = v.as_str().unwrap_or("").into();
        }
        if let Some(v) = saved.get("hiddenServiceProviders") {
            settings.hidden_service_providers = v.as_str().unwrap_or("").into();
        }
        // `normalizeServiceStatusRefreshMs`
        settings.service_status_refresh_ms = saved
            .get("serviceStatusRefreshMs")
            .and_then(Value::as_f64)
            .map(|v| v as u64)
            .filter(|v| crate::service_status::REFRESH_VALUES.contains(v))
            .unwrap_or(60_000);
        settings.discord_rpc_enabled = bool_of("discordRpcEnabled") == Some(true);
        settings.export_auto_enabled = bool_of("exportAutoEnabled") == Some(true);
        settings.export_dir = str_of("exportDir").unwrap_or("").into();
        if let Some(ms) = saved.get("exportIntervalMs").and_then(Value::as_f64).filter(|v| v.is_finite() && *v >= 0.0) {
            settings.export_interval_ms = ms as u64;
        }
        if let Some(order) = saved.get("viewDisplayOrder").and_then(id_list) {
            settings.view_display_order = order;
        }
        if let Some(hidden) = saved.get("hiddenViews").and_then(id_list) {
            settings.hidden_views = hidden;
        }
        settings.project_breakdown_mode =
            if str_of("projectBreakdownMode") == Some("model") { "model" } else { "tool" }.into();
        settings.model_ranking_metric =
            if str_of("modelRankingMetric") == Some("cost") { "cost" } else { "tokens" }.into();
        settings.hidden_clients = saved.get("hiddenClients").and_then(id_list).unwrap_or_default();
        settings.pinned_clients = saved.get("pinnedClients").and_then(id_list).unwrap_or_default();
        settings.client_display_order = saved.get("clientDisplayOrder").and_then(id_list).unwrap_or_default();
        settings.appearance = appearance::AppearanceSettings::from_json(saved);
        settings.window = window::WindowSettings::from_json(saved);
        settings.home = home::HomeSettings::from_json(saved);
        settings.collection = collection::CollectionSettings::from_json(saved);
        settings.view_state = view_state::ViewStateSettings::from_json(saved);
        if let Some(map) = saved.as_object() {
            settings.edge_dock = crate::edge_dock::settings::EdgeDockSettings::from_json(map);
            settings.notch = crate::notch::settings::NotchSettings::from_json(map);
            settings.floating_bubble = crate::floating_bubble::settings::FloatingBubbleSettings::from_json(saved);
            settings.dashboard = crate::dashboard::settings::DashboardSettings::from_json(map);
        }
        settings.period_month_mode =
            tm_core::PeriodKind::month_mode(str_of("periodMonthMode").unwrap_or("month")).id().to_string();
        settings.session_archive_enabled = bool_of("sessionUsageArchiveEnabled") != Some(false);
        settings.wsl_scan_enabled = bool_of("wslScanEnabled") == Some(true);
        settings.custom_scan_paths =
            tm_collector::scan_paths::normalized_value(saved.get("customScanPaths").unwrap_or(&Value::Null));
        // `parseBoolean(limitsEnabled, true)`
        settings.limits_enabled = match saved.get("limitsEnabled") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => !["0", "false", "no", "off"].contains(&s.trim().to_lowercase().as_str()),
            _ => true,
        };
        settings.limit_providers = match saved.get("limitProviders") {
            Some(Value::String(s)) => {
                Some(s.split(',').map(|p| p.trim().to_string()).filter(|p| !p.is_empty()).collect())
            }
            Some(Value::Array(list)) => Some(list.iter().filter_map(Value::as_str).map(str::to_string).collect()),
            _ => None,
        };
        settings.limits_refresh_ms = tm_core::limits::schedule::normalize_limits_refresh_ms(
            saved.get("limitsRefreshMs").and_then(Value::as_u64),
        );
        settings.limits_refresh_mode =
            if str_of("limitsRefreshMode").is_some_and(|m| m.trim().eq_ignore_ascii_case("adaptive")) {
                "adaptive"
            } else {
                "fixed"
            }
            .into();
        settings.show_limit_used = match saved.get("showLimitUsed") {
            Some(Value::Bool(b)) => *b,
            Some(Value::String(s)) => ["1", "true", "yes", "on"].contains(&s.trim().to_lowercase().as_str()),
            _ => false,
        };
        // `migrateHomeLimitDisplayMode`: a mode saved before the default
        // flag existed goes back to `default`.
        settings.home_limit_display_mode = if bool_of("homeLimitDisplayModeDefaulted") == Some(true) {
            normalize_home_limit_display_mode(str_of("homeLimitDisplayMode").unwrap_or("")).into()
        } else {
            "default".into()
        };
        let registry = tm_limits::Registry::builtin();
        for provider in registry.iter() {
            let decl = provider.declaration();
            let secret: Vec<&str> = decl
                .fields
                .iter()
                .filter(|f| f.kind == tm_limits::accounts::FieldKind::Credential)
                .map(|f| f.key)
                .collect();
            let mut keys = decl.watched_setting_keys();
            keys.push(decl.ambient_accounts_key());
            keys.push(decl.default_identity_key());
            for key in keys {
                if secret.contains(&key.as_str()) {
                    continue;
                }
                if let Some(value) = saved.get(&key) {
                    settings.limits_provider_settings.insert(key, value.clone());
                }
            }
        }
        // This app's own opt-ins for lanes that run another tool's CLI.
        for key in RS_LIMIT_OPT_INS {
            let on = saved.get(key).and_then(Value::as_bool).unwrap_or(false);
            settings.limits_provider_settings.insert(key.into(), json!(on));
        }
        limits::load_into(&mut settings, saved);
        settings
    }

    /// The limits runtime configuration these settings describe.
    pub fn limits_config(&self) -> tm_limits::LimitsConfig {
        tm_limits::LimitsConfig {
            enabled: self.limits_enabled,
            refresh_ms: Some(self.limits_refresh_ms),
            refresh_mode: tm_core::limits::schedule::RefreshMode::normalize(&self.limits_refresh_mode),
            providers: self.limit_providers.clone(),
            settings: self.limits_provider_settings.clone(),
            device_id: self.device_id.clone(),
            previous_limits: None,
        }
    }

    /// The MONTH tab's selection (`normalizeMonthMode(periodMonthMode)`).
    pub fn month_mode(&self) -> tm_core::PeriodKind {
        tm_core::PeriodKind::month_mode(&self.period_month_mode)
    }

    /// Every managed key, in upstream names and formats.
    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("clients".into(), json!(self.collect.clients.join(",")));
        out.insert("allTimeSince".into(), json!(self.collect.all_time_since));
        out.insert("refreshMs".into(), json!(self.refresh_ms));
        out.insert("projectsEnabled".into(), json!(self.collect.projects));
        if let Some(id) = &self.device_id {
            out.insert("deviceId".into(), json!(id));
        } else if out.contains_key("deviceId") {
            // Back to the automatic ID: a saved one must not return on the
            // next launch as a rename.
            out.insert("deviceId".into(), json!(""));
        }
        out.insert("showToolIcons".into(), json!(self.show_tool_icons));
        out.insert("homeModuleOrder".into(), json!(self.home_module_order));
        out.insert("hiddenHomeModules".into(), json!(self.hidden_home_modules));
        out.insert("heatmapMetric".into(), json!(self.heatmap_metric));
        out.insert("homeActiveDaysWindow".into(), json!(self.home_active_days_window));
        out.insert("showExactHomeTrendTokens".into(), json!(self.show_exact_home_trend_tokens));
        let counts: Map<String, Value> =
            self.home_module_counts.iter().map(|(id, n)| (id.to_string(), json!(n))).collect();
        out.insert("homeModuleCounts".into(), Value::Object(counts));
        out.insert("language".into(), json!(self.language));
        out.insert("currency".into(), json!(self.currency));
        out.insert("currencyRates".into(), Value::Object(self.currency_rates.clone()));
        out.insert("collectionMode".into(), json!(self.collection_mode));
        out.insert("collectionIntervalMs".into(), json!(self.collection_interval_ms));
        out.insert("historyEnabled".into(), json!(self.history_enabled));
        out.insert("historyIntervalMs".into(), json!(self.history_interval_ms));
        out.insert("serviceProviderDisplayOrder".into(), json!(self.service_provider_display_order));
        out.insert("hiddenServiceProviders".into(), json!(self.hidden_service_providers));
        out.insert("serviceStatusRefreshMs".into(), json!(self.service_status_refresh_ms));
        out.insert("discordRpcEnabled".into(), json!(self.discord_rpc_enabled));
        out.insert("exportAutoEnabled".into(), json!(self.export_auto_enabled));
        out.insert("exportDir".into(), json!(self.export_dir));
        out.insert("exportIntervalMs".into(), json!(self.export_interval_ms));
        out.insert("viewDisplayOrder".into(), json!(self.view_display_order));
        out.insert("hiddenViews".into(), json!(self.hidden_views));
        out.insert("projectBreakdownMode".into(), json!(self.project_breakdown_mode));
        out.insert("modelRankingMetric".into(), json!(self.model_ranking_metric));
        out.insert("hiddenClients".into(), json!(self.hidden_clients));
        out.insert("pinnedClients".into(), json!(self.pinned_clients));
        out.insert("clientDisplayOrder".into(), json!(self.client_display_order));
        out.insert("modelAliases".into(), self.model_aliases.clone());
        out.insert("modelAliasGrouping".into(), json!(self.model_alias_grouping));
        out.insert("separateQoderClients".into(), json!(self.separate_qoder_clients));
        out.insert("seededClientSplits".into(), json!(self.seeded_client_splits));
        out.insert("codexDotsEnabled".into(), json!(self.codex_dots_enabled));
        self.appearance.write_json(out);
        out.insert("periodMonthMode".into(), json!(self.period_month_mode));
        out.insert("sessionUsageArchiveEnabled".into(), json!(self.session_archive_enabled));
        out.insert("wslScanEnabled".into(), json!(self.wsl_scan_enabled));
        out.insert("customScanPaths".into(), self.custom_scan_paths.clone());
        out.insert("limitsEnabled".into(), json!(self.limits_enabled));
        if let Some(providers) = &self.limit_providers {
            out.insert("limitProviders".into(), json!(providers.join(",")));
        }
        out.insert("limitsRefreshMs".into(), json!(self.limits_refresh_ms));
        out.insert("limitsRefreshMode".into(), json!(self.limits_refresh_mode));
        out.insert("showLimitUsed".into(), json!(self.show_limit_used));
        out.insert("homeLimitDisplayMode".into(), json!(self.home_limit_display_mode));
        out.insert("homeLimitDisplayModeDefaulted".into(), json!(true));
        for key in RS_LIMIT_OPT_INS {
            let on = self.limits_provider_settings.get(key).and_then(Value::as_bool).unwrap_or(false);
            out.insert(key.into(), json!(on));
        }
        self.sync.write_json(out);
        self.window.write_json(out);
        self.edge_dock.write_json(out);
        self.notch.write_json(out);
        self.floating_bubble.write_json(out);
        self.app_update.write_json(out);
        self.dashboard.write_json(out);
        self.home.write_json(out);
        self.collection.write_json(out);
        self.view_state.write_json(out);
        limits::write_json(self, out);
    }

    /// Write `rs-settings.json` (never the upstream `settings.json`).
    /// Driver (`GPUI_KIT_DRIVER`) and demo (`TOKEN_MONITOR_DEMO`) sessions
    /// keep changes in memory only: scripted clicks must never persist into
    /// the user's real `rs-settings.json`.
    pub fn save(&self) -> std::io::Result<()> {
        if crate::native::driver_session() || crate::app::demo_mode_requested() {
            return Ok(());
        }
        let Some(path) = self.rs_path.clone().or_else(|| shared_data_dir().map(|d| d.join(RS_FILE))) else {
            return Err(std::io::Error::other("no settings directory"));
        };
        let mut out = read_object(&path).unwrap_or_default();
        self.write_json(&mut out);
        write_atomic(&path, &serde_json::to_vec_pretty(&Value::Object(out)).map_err(std::io::Error::other)?)
    }

    /// `homeModuleCount(settings, id)`; unknown ids get 5.
    pub fn home_module_count(&self, id: &str) -> usize {
        self.home_module_counts.iter().find(|(k, _)| *k == id).map(|(_, n)| *n).unwrap_or(5)
    }

    /// The manual rate override for `code`, if one is saved.
    pub fn currency_override(&self, code: &str) -> Option<f64> {
        self.currency_rates.get(code).and_then(Value::as_f64).filter(|r| tm_core::currency::is_valid_rate(*r))
    }
}

/// Rewrite-only limits opt-ins (default off; `rs` prefix never collides
/// with upstream keys): the Claude CLI `/usage` PTY fallback and the Codex
/// app-server fallback, which touch those tools' own state.
pub const RS_LIMIT_OPT_INS: [&str; 2] =
    [tm_limits::providers::claude::ALLOW_CLI_FALLBACK_SETTING, tm_limits::providers::codex::ALLOW_APP_SERVER_SETTING];

/// The cached live exchange rates: `rs-exchange-rates.json` (refreshed by
/// the app), else the installed app's `exchange-rates.json` (read only).
/// `(rates by code, date)`.
pub fn cached_exchange_rates() -> Option<(Map<String, Value>, String)> {
    let cache = tm_core::currency::read_rate_cache(&shared_data_dir()?);
    if cache.rates.is_empty() {
        return None;
    }
    let rates = cache.rates.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    Some((rates, cache.date))
}

/// Write via a sibling temporary file and a rename.
fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("settings path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(RS_FILE);
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(bytes)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A module id list saved as a comma-separated string or an array.
fn id_list(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => Some(items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")),
        _ => None,
    }
}

/// `normalizeHomeModuleCounts`: numbers (or numeric strings) truncated and
/// clamped to 1–50, anything else falls back to the default.
fn normalize_home_module_counts(value: Option<&Value>) -> [(&'static str, usize); 4] {
    HOME_MODULE_COUNT_DEFAULTS.map(|(id, fallback)| {
        let count = value.filter(|v| v.is_object()).and_then(|v| v.get(id)).and_then(|raw| match raw {
            Value::Number(n) => n.as_f64(),
            Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
            _ => None,
        });
        let count =
            count.filter(|n| n.is_finite()).map(|n| (n.trunc() as i64).clamp(1, HOME_MODULE_COUNT_MAX) as usize);
        (id, count.unwrap_or(fallback))
    })
}

fn is_day_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn home_module_counts_normalize() {
        let saved = serde_json::json!({ "tool": 0, "model": "12.9", "session": 99, "device": "x" });
        assert_eq!(
            normalize_home_module_counts(Some(&saved)),
            [("tool", 1), ("model", 12), ("session", 50), ("device", 4)]
        );
        assert_eq!(normalize_home_module_counts(None), HOME_MODULE_COUNT_DEFAULTS);
    }

    /// `lastPostedDeviceId` gets deleted from a Hub: upstream's own value,
    /// which this app did not post, must never be taken over.
    #[::core::prelude::v1::test]
    fn the_last_posted_device_is_only_ever_our_own() {
        let dir = std::env::temp_dir().join(format!("tm-settings-posted-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let upstream =
            r#"{"hubMode":"client","hubUrl":"http://hub:1","deviceId":"u","lastPostedDeviceId":"upstreams"}"#;
        std::fs::write(dir.join(UPSTREAM_FILE), upstream).unwrap();
        let settings = Settings::load_from(&dir);
        assert_eq!(settings.sync.last_posted_device_id, "");
        assert_eq!(settings.device_id.as_deref(), Some("u"));
        std::fs::write(dir.join(RS_FILE), r#"{"lastPostedDeviceId":"ours","deviceId":"d"}"#).unwrap();
        let mut settings = Settings::load_from(&dir);
        assert_eq!(settings.sync.last_posted_device_id, "ours");
        // An ID set back to automatic stays so after a restart.
        settings.device_id = None;
        let mut out = read_object(&dir.join(RS_FILE)).unwrap();
        settings.write_json(&mut out);
        std::fs::write(dir.join(RS_FILE), Value::Object(out).to_string()).unwrap();
        let reloaded = Settings::load_from(&dir);
        assert_eq!((reloaded.device_id, reloaded.sync.last_posted_device_id.as_str()), (None, "ours"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn overlay_round_trip_keeps_upstream_untouched() {
        let dir = std::env::temp_dir().join(format!("tm-settings-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let upstream = r#"{"language":"ja","currency":"EUR","modelRankingMetric":"cost","secret":"x"}"#;
        std::fs::write(dir.join(UPSTREAM_FILE), upstream).unwrap();
        std::fs::write(dir.join(RS_FILE), r#"{"currency":"TWD","futureKey":[1,2]}"#).unwrap();

        let mut settings = Settings::load_from(&dir);
        assert_eq!(settings.language, "ja");
        assert_eq!(settings.currency, "TWD");
        assert_eq!(settings.model_ranking_metric, "cost");
        settings.hidden_views = "status,device".into();
        settings.save().unwrap();

        assert_eq!(std::fs::read_to_string(dir.join(UPSTREAM_FILE)).unwrap(), upstream);
        let written: Value = serde_json::from_slice(&std::fs::read(dir.join(RS_FILE)).unwrap()).unwrap();
        assert_eq!(written["futureKey"], json!([1, 2]));
        assert_eq!(written["hiddenViews"], "status,device");
        assert!(written.get("secret").is_none());
        let reloaded = Settings::load_from(&dir);
        assert_eq!(reloaded.hidden_views, "status,device");
        assert_eq!(reloaded.currency, "TWD");
        let leftovers = std::fs::read_dir(&dir)
            .unwrap()
            .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".tmp"));
        assert_eq!(leftovers.count(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
