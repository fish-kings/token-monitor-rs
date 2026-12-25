//! The main widget window (upstream `renderer/index.html` + `app.js`).
//!
//! Layout and measurements follow `renderer/styles.css`; the CSS selector a
//! block reproduces is named beside it so the two can be diffed.

use std::collections::BTreeMap;
use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::Tokscale;
use tm_collector::hooks::{ProjectRootHook, ScanPathsHook, SessionArchiveHook, WslHook};
use tm_collector::runtime::{CollectorEvent, CollectorHandle, CollectorHook, RuntimeConfig, TickKind};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary, demo, format, ranges};

use crate::assets::ui_icon;
use crate::i18n::t;
use crate::native::traffic_lights;
use crate::settings::Settings;
use crate::settings_panel::{FullScan, SettingsPanelState};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::View;
use crate::views::devices::DevicesState;
use crate::views::limits::LimitsState;
use crate::views::models::ModelsState;
use crate::views::projects::ProjectsState;
use crate::views::sessions::SessionsState;
use crate::views::tools::ToolsState;
use crate::views::trends::TrendsState;

/// `.titlebar { gap: 12px }`
const TITLE_GAP: f32 = 12.;
/// `VIEW_SWITCHER_LONG_PRESS_MS` / `VIEW_SWITCHER_HOVER_CLOSE_MS`.
const VIEW_SWITCHER_LONG_PRESS_MS: u64 = 420;
const VIEW_SWITCHER_HOVER_CLOSE_MS: u64 = 160;

/// `TOKEN_MONITOR_DEMO=1` skips scanner discovery and shows demo data.
pub(crate) fn demo_mode_requested() -> bool {
    std::env::var("TOKEN_MONITOR_DEMO").is_ok_and(|v| !v.is_empty() && v != "0")
}

pub(crate) enum DataState {
    Loading,
    Live,
    Demo,
}

impl DataState {
    /// Demo figures standing in until the scanner is downloaded, as opposed
    /// to the requested demo mode: they must never be published or saved.
    fn is_placeholder(&self, demo_requested: bool) -> bool {
        matches!(self, DataState::Demo) && !demo_requested
    }
}

pub struct TokenMonitor {
    pub(crate) settings: Settings,
    pub(crate) tokscale: Option<Arc<Tokscale>>,
    pub(crate) summary: UsageSummary,
    pub(crate) data: DataState,
    /// When the last collection succeeded (the local device's `updatedAt`).
    pub(crate) collected_at: Option<chrono::DateTime<chrono::Local>>,
    pub(crate) error: Option<SharedString>,
    pub(crate) period: PeriodKind,
    pub(crate) view: View,
    /// `state.homeReturnVisible`: the view was opened from a Home module.
    pub(crate) home_return_visible: bool,
    pub(crate) view_menu_open: bool,
    pub(crate) settings_open: bool,
    pub(crate) window_actions_visible: bool,
    /// The pointer left the window buttons: they go after a moment.
    window_actions_hide: Option<Task<()>>,
    title_controls_hovered: bool,
    // Per-view state, owned by the modules under `views/`.
    pub(crate) tools: ToolsState,
    pub(crate) models: ModelsState,
    pub(crate) sessions: SessionsState,
    pub(crate) projects: ProjectsState,
    pub(crate) devices: DevicesState,
    pub(crate) trends: TrendsState,
    /// The limits runtime and its latest snapshot (`views/limits.rs`).
    pub(crate) limits: LimitsState,
    pub(crate) settings_panel: SettingsPanelState,
    /// `state.periodMenuOpen`: the MONTH tab's range menu.
    pub(crate) period_menu_open: bool,
    /// The period tabs' focus, and the range menu items'.
    period_tab_focus: Vec<FocusHandle>,
    period_item_focus: Vec<FocusHandle>,
    /// First day of the week for This week (`collectorWeekStartsOn`).
    pub(crate) week_starts_on: u32,
    /// History-derived ranges for a selection the collector did not compose
    /// (`fixedPeriodSnapshot`), rebuilt when usage or History changes.
    pub(crate) range_fallback: BTreeMap<PeriodKind, Period>,
    /// Each range's today alone, for the Dashboard while History cannot
    /// cover the range (partial accounting).
    pub(crate) range_partial: BTreeMap<PeriodKind, Period>,
    _collector: Task<()>,
    /// The resident collector runtime (watching, delta ticks, anchor,
    /// History, self-sync).
    pub(crate) collector: Option<CollectorHandle>,
    /// The running collector's session archive (Settings → Clear retained data).
    pub(crate) archive_hook: Option<Arc<SessionArchiveHook>>,
    /// The clients the running collector tracks (`updateArchivedClientUsage`
    /// compares them with the next set).
    pub(crate) collector_clients: Vec<String>,
    /// The last tick's `clientStatus` / `clientHealth` (device record).
    pub(crate) client_status: BTreeMap<String, &'static str>,
    pub(crate) client_health: Option<serde_json::Value>,
    /// `rateRefreshTimer`: the six-hourly exchange-rate refresh.
    _exchange_rates: Task<()>,
    /// Multi-device sync (`src/sync/`).
    pub(crate) sync: crate::sync::SyncState,
    /// Tray, window behaviours, shortcut, login item (`src/native/`).
    pub(crate) native: crate::native::NativeState,
    /// `viewSwitcherLongPressTimer` / `viewSwitcherLongPressTriggered`.
    view_switcher_long_press: Option<Task<()>>,
    view_switcher_long_press_triggered: bool,
    /// `viewSwitcherHoverCloseTimer`
    view_switcher_hover_close: Option<Task<()>>,
    /// The `proxyUrl` / `noProxy` pair last applied to the HTTP clients.
    applied_proxy: Option<(String, String)>,
    /// The period tab indicator's slide (`.tab-indicator` transform
    /// transition): from index, when.
    tab_indicator_motion: Option<(f32, std::time::Instant)>,
    tab_indicator_index: usize,
    /// `screenUiSuspended`: the screen is locked (`powerMonitor` lock-screen).
    pub(crate) screen_ui_suspended: bool,
    /// Bumped whenever the usage data the desktop surfaces project changes
    /// (`summary`, the synced summary, the trends history): the edge dock
    /// and notch re-project on it instead of on every repaint.
    pub(crate) usage_revision: u64,
    /// The pinned scanner could not be downloaded (first launch without one).
    pub(crate) scanner_failed: bool,
    /// The footer update card (`src/updater/pill.rs`).
    pub(crate) update_card: crate::updater::pill::CardState,
    /// `window.innerWidth` of the last frame (popover sizing).
    pub(crate) viewport_width: f32,
    /// The in-window Dashboard (M8a, `src/dashboard/`).
    pub(crate) dashboard: crate::dashboard::DashboardState,
    /// M8c: manual subscription records (`src/subscriptions/`).
    pub(crate) subscriptions: crate::subscriptions::SubscriptionsState,
}

/// `normalizePeriodTabOrder`: unique known ids, at least three (else the
/// legacy three-tab layout), at most six.
pub(crate) fn normalize_period_tab_order(value: Option<&serde_json::Value>) -> Vec<String> {
    const OPTIONS: [&str; 7] = ["today", "yesterday", "week", "last7", "month", "last30", "allTime"];
    let Some(list) = value.and_then(serde_json::Value::as_array) else { return Vec::new() };
    let mut order: Vec<String> = Vec::new();
    for id in list.iter().filter_map(serde_json::Value::as_str) {
        if OPTIONS.contains(&id) && !order.iter().any(|o| o == id) {
            order.push(id.to_string());
        }
    }
    if order.len() < 3 { Vec::new() } else { order.into_iter().take(6).collect() }
}

/// Where the selected range's numbers come from (`fixedPeriodSnapshot`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RangeSource {
    /// An accounting period, or a range the collector scanned (with sessions).
    Native,
    /// Totals, tools and models derived from History (no sessions/projects).
    History,
    Loading,
    HistoryDisabled,
    Unavailable,
}

impl TokenMonitor {
    pub fn new(settings: Settings, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // An installed scanner, else the verified pinned build (M9 follow-up).
        let tokscale = if demo_mode_requested() { None } else { crate::native::scanner::locate().map(Arc::new) };
        let (summary, data) = match tokscale {
            Some(_) => (UsageSummary::default(), DataState::Loading),
            None => (demo::summary(), DataState::Demo),
        };
        let week_starts_on = ranges::week_starts_on(&crate::i18n::calendar_locale());
        let (collector_task, collector, archive_hook) = match tokscale.clone() {
            Some(tokscale) => {
                let (task, handle, archive) =
                    Self::spawn_collector(tokscale, &settings, week_starts_on, None, false, cx);
                (task, Some(handle), archive)
            }
            None => (Task::ready(()), None, None),
        };
        crate::i18n::set_language(&settings.language);
        crate::i18n::install_core_translator();
        let projects = ProjectsState {
            share_by: if settings.project_breakdown_mode == "model" {
                tm_core::projects::ShareBy::Model
            } else {
                tm_core::projects::ShareBy::Tool
            },
            ..ProjectsState::default()
        };
        // `state.period` / `state.breakdown` from `lastViewState` (A:363).
        let (initial_period, initial_view) = settings.view_state.initial();
        let mut this = Self {
            settings,
            tokscale,
            summary,
            data,
            collected_at: None,
            error: None,
            period: initial_period,
            period_menu_open: false,
            // `normalize_period_tab_order` allows six tabs.
            period_tab_focus: (0..6).map(|_| cx.focus_handle().tab_stop(true).tab_index(0)).collect(),
            period_item_focus: PeriodKind::MONTH_MODES.iter().map(|_| cx.focus_handle()).collect(),
            week_starts_on,
            range_fallback: BTreeMap::new(),
            range_partial: BTreeMap::new(),
            view: initial_view,
            home_return_visible: false,
            view_menu_open: false,
            settings_open: false,
            window_actions_visible: false,
            window_actions_hide: None,
            title_controls_hovered: false,
            tools: ToolsState::default(),
            models: ModelsState::default(),
            sessions: SessionsState::default(),
            projects,
            devices: DevicesState::default(),
            trends: TrendsState::default(),
            limits: LimitsState::default(),
            settings_panel: SettingsPanelState {
                exchange_rates: crate::settings::cached_exchange_rates(),
                ..SettingsPanelState::default()
            },
            _collector: collector_task,
            collector,
            archive_hook,
            collector_clients: Vec::new(),
            client_status: BTreeMap::new(),
            client_health: None,
            _exchange_rates: Task::ready(()),
            sync: crate::sync::SyncState::default(),
            native: crate::native::NativeState::default(),
            view_switcher_long_press: None,
            view_switcher_long_press_triggered: false,
            view_switcher_hover_close: None,
            applied_proxy: None,
            tab_indicator_motion: None,
            tab_indicator_index: 0,
            screen_ui_suspended: false,
            usage_revision: 0,
            scanner_failed: false,
            update_card: Default::default(),
            viewport_width: 340.,
            dashboard: crate::dashboard::DashboardState::default(),
            subscriptions: Default::default(),
        };
        this.sync_shell_settings();
        this.ensure_visible_period();
        this.collector_clients = this.settings.collect.clients.clone();
        this._exchange_rates = Self::start_exchange_rate_refresh(cx);
        this.trends.pending = this.tokscale.is_some() && this.settings.history_enabled;
        this.ensure_demo_history();
        this.refresh_range_fallback();
        this.apply_currency();
        this.apply_compact_units();
        this.ensure_view_visible();
        this.start_limits(cx);
        this.start_sync(cx);
        this.start_native(window, cx);
        this.fetch_scanner_if_missing(cx);
        this
    }

    /// `applySettingsTranslations`: everything rendered from translated
    /// text re-renders on the next frame; text fields keep their placeholder
    /// until told, and compact units depend on the locale.
    pub(crate) fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_compact_units();
        if let Some(input) = self.settings_panel.tool_search.clone() {
            input.update(cx, |state, cx| state.set_placeholder(t("settings.tools.search"), window, cx));
        }
        self.relocalize_session_search(window, cx);
        crate::settings_panel::appearance::relocalize_inputs(window, cx);
        cx.notify();
    }

    /// `effectiveCompactTokenUnits` + `currentLocale()` for every compact
    /// count (`tm_core::compact`); re-applied when the language or the
    /// units setting changes.
    pub(crate) fn apply_compact_units(&self) {
        tm_core::compact::set_active(
            tm_core::compact::Units::from_setting(&self.settings.appearance.compact_token_units),
            crate::i18n::resolved_language(),
        );
    }

    /// Whether [`DataState::is_placeholder`] holds right now.
    pub(crate) fn placeholder_data(&self) -> bool {
        self.data.is_placeholder(demo_mode_requested())
    }

    /// The scanner arrived after a start without one: drop every placeholder
    /// figure, then start what [`Self::new`] skipped (collector, limits).
    pub(crate) fn go_live(&mut self, scanner: Tokscale, cx: &mut Context<Self>) {
        if self.tokscale.is_some() {
            return;
        }
        self.tokscale = Some(Arc::new(scanner));
        self.summary = UsageSummary::default();
        self.data = DataState::Loading;
        self.collected_at = None;
        self.trends = TrendsState::default();
        self.sessions.clear_demo();
        self.refresh_range_fallback();
        self.usage_revision += 1;
        // The live rate must not measure from the demo counters.
        self.tick_live_rates(cx);
        self.restart_collector(cx);
        self.hide_limit_history(cx);
        self.limits.clear_demo();
        self.start_limits(cx);
        cx.notify();
    }

    /// Restart the collector with the current settings. The predecessor is
    /// stopped and finishes its anchor write before the new one restores it;
    /// a running Settings → Full scan forces the first tick to be full.
    pub(crate) fn restart_collector(&mut self, cx: &mut Context<Self>) {
        self.update_archived_clients();
        if let Some(tokscale) = self.tokscale.clone() {
            let force_full = self.settings_panel.full_scan == FullScan::Running;
            let (task, handle, archive) = Self::spawn_collector(
                tokscale,
                &self.settings,
                self.week_starts_on,
                self.collector.take(),
                force_full,
                cx,
            );
            self._collector = task;
            self.collector = Some(handle);
            self.archive_hook = archive;
            if self.settings.history_enabled && self.trends.history.is_none() {
                self.trends.pending = true;
            }
        }
    }

    /// `updateArchivedClientUsage`: when the tracked clients changed, prune
    /// what is tracked again and snapshot the removed clients from the last
    /// collected record (only a real collection, never the demo or a
    /// preview-only state).
    ///
    /// No `tracking-scan-pending` guard (`assertClientArchiveCaptureReady`,
    /// main.js:2105–2114): upstream refuses an untrack in sync mode because
    /// `localDeviceRecord()` can be a Hub aggregate before the first local
    /// collection. Here the source is only ever the local collector's
    /// `summary` (the restored anchor `Preview` = upstream's
    /// `anchorSeedDevice`, or a `Tick`); the Hub aggregate lives apart in
    /// `sync.summary` and is never captured, so that state cannot occur.
    fn update_archived_clients(&mut self) {
        let next = self.settings.collect.clients.clone();
        let previous = std::mem::replace(&mut self.collector_clients, next.clone());
        if previous == next {
            return;
        }
        let Some(dir) = crate::settings::shared_data_dir() else { return };
        let last = match (&self.data, self.collected_at) {
            (DataState::Live, Some(at)) => Some((&self.summary, at)),
            _ => None,
        };
        let store = tm_collector::client_archive::ClientArchiveStore::in_data_dir(&dir);
        if let Err(error) = store.update_tracked(&previous, &next, last) {
            eprintln!("[token-monitor] archived client usage update failed: {error}");
        }
    }

    /// `refreshExchangeRates` now (fetches only when the cache is stale) and
    /// every six hours; the result feeds the effective currency rate.
    fn start_exchange_rate_refresh(cx: &mut Context<Self>) -> Task<()> {
        if demo_mode_requested() {
            return Task::ready(());
        }
        cx.spawn(async move |this, cx| {
            loop {
                let refreshed = cx
                    .background_executor()
                    .spawn(async move {
                        let dir = crate::settings::shared_data_dir()?;
                        let client = tm_limits::http::HttpClient::for_env(&tm_limits::process_env());
                        let get = |url: &str| -> Result<serde_json::Value, String> {
                            use tm_limits::http::Transport;
                            let timeout = std::time::Duration::from_millis(tm_core::currency::RATE_FETCH_TIMEOUT_MS);
                            let response = client
                                .execute(&tm_limits::http::Request::get(url), timeout)
                                .map_err(|e| format!("{e:?}"))?;
                            if !response.ok() {
                                return Err(format!("HTTP {}", response.status));
                            }
                            response.json().map_err(|e| format!("{e:?}"))
                        };
                        let now = chrono::Utc::now().timestamp_millis();
                        Some(tm_core::currency::refresh_exchange_rates(&dir, false, now, &get))
                    })
                    .await;
                let alive = this
                    .update(cx, |this, cx| {
                        if refreshed.is_some() {
                            this.settings_panel.exchange_rates = crate::settings::cached_exchange_rates();
                            this.apply_currency();
                            cx.notify();
                        }
                    })
                    .is_ok();
                if !alive {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(tm_core::currency::RATE_REFRESH_INTERVAL_MS))
                    .await;
            }
        })
    }

    /// Start the collector runtime (`tm_collector::runtime`) on the
    /// `collectionMode` schedule and publish its results: a cold-start
    /// preview from the saved anchor, then full and delta ticks.
    fn spawn_collector(
        tokscale: Arc<Tokscale>,
        settings: &Settings,
        week_starts_on: u32,
        predecessor: Option<CollectorHandle>,
        force_full_scan: bool,
        cx: &mut Context<Self>,
    ) -> (Task<()>, CollectorHandle, Option<Arc<SessionArchiveHook>>) {
        let options = tm_collector::CollectOptions {
            native_ranges: true,
            week_starts_on,
            daily_session_sync: crate::sync::daily_session_sync(&settings.sync),
            ..settings.collect.clone()
        };
        let data_dir = crate::settings::shared_data_dir();
        let mut config =
            RuntimeConfig::new(options.clone(), &settings.collection_mode, settings.collection_interval_ms)
                .with_anchor_dir(data_dir.clone());
        config.force_full_scan = force_full_scan;
        config.history_enabled = settings.history_enabled;
        config.history_interval = std::time::Duration::from_millis(tm_collector::graph::normalize_history_interval_ms(
            Some(settings.history_interval_ms),
        ));
        config.self_sync = true;
        config.pricing_refresh = true;
        // Custom scan paths: the scanner's TOKSCALE_EXTRA_DIRS, the anchor
        // fingerprint and extra watch roots (`customScanPaths`).
        let scan_ctx = tm_collector::scan_paths::ScanPathContext::from_env();
        tokscale.set_extra_env(
            tm_collector::scan_paths::extra_dirs_env_for(&settings.custom_scan_paths, &scan_ctx)
                .map(|(k, v)| vec![(k.to_string(), v)])
                .unwrap_or_default()
                .into_iter()
                .chain(crate::settings::collection::custom_pricing_env(settings))
                .collect(),
        );
        config.extra_fingerprint = tm_collector::scan_paths::custom_scan_paths_fingerprint(&settings.custom_scan_paths);
        let mut hooks: Vec<Arc<dyn CollectorHook>> = Vec::new();
        if cfg!(windows) && settings.wsl_scan_enabled {
            let wsl = Arc::new(WslHook::new(tokscale.clone(), options.clone()));
            hooks.push(crate::settings_panel::register_wsl_hook(wsl));
        }
        // Session metadata (WP2) before the archive captures latestModel / effort.
        hooks.push(Arc::new(tm_collector::session_metadata::SessionMetadataHook::default()));
        let mut archive = None;
        let mut dots_hook = None;
        // `dailyHistoryArchiveEnabled: sessionUsageArchiveEnabled !== false`.
        if !settings.session_archive_enabled {
            config.daily_archive = None;
        }
        if let Some(dir) = &data_dir {
            hooks.push(Arc::new(ProjectRootHook::in_data_dir(dir)));
            // `projectSummary`: archived (untracked) clients first, then the
            // Codex Dots ledger, then the session archive.
            hooks.push(Arc::new(tm_collector::client_archive::ClientArchiveHook::in_data_dir(dir, &options.clients)));
            let dots = Arc::new(
                tm_collector::codex_dots::CodexDotsHook::in_data_dir(
                    dir,
                    tokscale.clone(),
                    options.clone(),
                    settings.codex_dots_enabled,
                )
                .with_visible(settings.collection.codex_dots_visible),
            );
            hooks.push(dots.clone());
            dots_hook = Some(dots.clone());
            if settings.session_archive_enabled {
                let hook = Arc::new(SessionArchiveHook::in_data_dir(dir, &options.clients));
                let keys = dots.clone();
                hook.set_source_keys(Arc::new(move || keys.session_keys()));
                archive = Some(hook.clone());
                hooks.push(hook);
            }
        }
        let scan_paths = ScanPathsHook::new(&settings.custom_scan_paths);
        if !scan_paths.is_empty() {
            hooks.push(Arc::new(scan_paths));
        }
        let handle = CollectorHandle::start(tokscale, config, hooks, predecessor);
        if let Some(dots) = &dots_hook {
            dots.set_wake(handle.client_waker("codex"));
        }
        let events = handle.events();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        // M8d: the collector's diagnostic state + journal.
                        crate::diagnostics::observe_collector(&event, this.settings.sync.hub_mode.id());
                        match event {
                            CollectorEvent::Preview { summary, full_scan_at } => {
                                if !matches!(this.data, DataState::Loading) {
                                    return;
                                }
                                this.summary = summary;
                                this.usage_revision += 1;
                                this.data = DataState::Live;
                                this.collected_at = full_scan_at;
                                this.refresh_local_display_limits();
                                this.refresh_range_fallback();
                                this.record_limit_history(cx);
                            }
                            CollectorEvent::Tick(report) => {
                                this.client_status = report.client_status;
                                if report.client_health.is_some() {
                                    this.client_health = report.client_health;
                                }
                                this.summary = report.summary;
                                this.usage_revision += 1;
                                this.data = DataState::Live;
                                this.refresh_local_display_limits();
                                this.collected_at = Some(report.collected_at);
                                this.error = None;
                                if report.kind == TickKind::Full && this.settings_panel.full_scan == FullScan::Running {
                                    this.settings_panel.full_scan = FullScan::Idle;
                                }
                                this.refresh_range_fallback();
                                this.publish_local_device(false);
                                this.record_limit_history(cx);
                            }
                            CollectorEvent::History { history, .. } => {
                                if !this.settings.history_enabled {
                                    return;
                                }
                                this.trends.history = Some(history);
                                this.usage_revision += 1;
                                this.trends.pending = false;
                                this.refresh_local_display_limits();
                                this.trends.error = None;
                                this.refresh_range_fallback();
                                this.publish_local_device(false);
                                this.record_limit_history(cx);
                            }
                            CollectorEvent::Error { reason, message } => {
                                if reason == "watch" {
                                    return;
                                }
                                if reason == "history" {
                                    this.trends.pending = false;
                                    this.trends.error = Some(message.into());
                                    cx.notify();
                                    return;
                                }
                                this.error = Some(message.into());
                                if this.settings_panel.full_scan == FullScan::Running {
                                    this.settings_panel.full_scan = FullScan::Failed;
                                }
                            }
                            CollectorEvent::Watch(_) => return,
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        (task, handle, archive)
    }

    /// The selected period: an accounting period, a native range the
    /// collector composed for today's calendar (`nativeRangeSnapshot`), or
    /// the History-derived range.
    pub(crate) fn current_period(&self) -> &Period {
        static EMPTY: std::sync::LazyLock<Period> = std::sync::LazyLock::new(Period::default);
        // A shared sync mode presents the multi-device aggregate.
        if self.sync.active()
            && let Some(period) = self.synced_period(self.period)
        {
            return period;
        }
        if !self.period.is_range() {
            return self.summary.period(self.period);
        }
        self.native_range(self.period).or_else(|| self.range_fallback.get(&self.period)).unwrap_or(&EMPTY)
    }

    /// A collector range is used only for the window this calendar would draw.
    fn native_range(&self, kind: PeriodKind) -> Option<&Period> {
        let today = tm_collector::graph::local_today_key();
        let expected = ranges::range_for(kind, &today, self.week_starts_on)?;
        (self.summary.range_windows.get(&kind) == Some(&expected)).then(|| self.summary.range(kind)).flatten()
    }

    pub(crate) fn range_source(&self) -> RangeSource {
        if !self.period.is_range() || self.native_range(self.period).is_some() {
            RangeSource::Native
        } else if self.range_fallback.contains_key(&self.period) {
            RangeSource::History
        } else if !self.settings.history_enabled {
            RangeSource::HistoryDisabled
        } else if self.trends.pending || matches!(self.data, DataState::Loading) {
            RangeSource::Loading
        } else {
            RangeSource::Unavailable
        }
    }

    /// Rebuild the History-derived ranges (`fixedPeriodSnapshot`) from the
    /// latest History with the live Today period.
    pub(crate) fn refresh_range_fallback(&mut self) {
        self.range_fallback.clear();
        let today = tm_collector::graph::local_today_key();
        self.range_partial = PeriodKind::RANGES
            .into_iter()
            .filter_map(|kind| {
                let period = ranges::confirmed_today(kind, &today, self.week_starts_on, &self.summary.today)?;
                Some((kind, period))
            })
            .collect();
        let Some(history) = self.trends.history.as_ref().filter(|_| self.settings.history_enabled) else { return };
        for kind in PeriodKind::RANGES {
            if let Some(range) =
                ranges::history_range(history, kind, &today, self.week_starts_on, Some(&self.summary.today))
            {
                self.range_fallback.insert(kind, range.period);
            }
        }
    }

    /// `setBreakdown`: the Back to Home row shows only when a Home module
    /// opened the view.
    pub(crate) fn set_view(&mut self, view: View, from_home: bool, cx: &mut Context<Self>) {
        // M8a: picking a view leaves the Dashboard view.
        self.close_dashboard();
        if view != self.view {
            // `animateChartsOnRender`: the next Trends render grows from zero.
            self.trends.drawn = None;
            self.home_return_visible = from_home && self.view == View::Home && view != View::Home;
            self.view = view;
        }
        self.view_menu_open = false;
        self.settings_open = false;
        cx.notify();
    }

    /// `#viewBackRow` / `.view-back-row` with `.back-home-button`.
    fn render_back_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().min_h(px(26.)).items_center().mt(px(-6.)).mb(px(-2.)).child(
            div()
                .id("back-home-button")
                .test_support()
                .group("back-home")
                .flex()
                .h(px(26.))
                .items_center()
                .gap(px(6.))
                .pr(px(6.))
                .rounded(px(6.))
                .text_size(ts(11.))
                .text_color(theme::muted())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_view(View::Home, false, cx)))
                .child(
                    // `.back-home-icon`
                    svg()
                        .path(ui_icon("actions", "arrow-left"))
                        .size(px(12.))
                        .flex_none()
                        .ml(px(-2.))
                        .text_color(theme::muted())
                        .group_hover("back-home", |s| s.text_color(theme::text())),
                )
                .child(t("views.backHome")),
        )
    }

    /// Settings the shell applies outside the settings panel, re-read every
    /// frame so any writer (Settings, onboarding) takes effect:
    /// `reduceMotion`, `tokenNumberAnimation`, `detailTokensUseCompactUnits`
    /// and the app proxy (`sessionProxy.apply()`; a changed route re-polls
    /// limits, `queueLimitInvalidation({ all: true })`).
    pub(crate) fn sync_shell_settings(&mut self) {
        let appearance = &self.settings.appearance;
        theme::set_reduce_motion_preference(&appearance.reduce_motion);
        crate::shell::set_number_mode(&appearance.token_number_animation);
        crate::shell::set_detail_compact_enabled(appearance.detail_tokens_use_compact_units);
        let proxy = (appearance.proxy_url.clone(), appearance.no_proxy.clone());
        if self.applied_proxy.as_ref() != Some(&proxy) {
            let first = self.applied_proxy.is_none();
            let changed = tm_limits::http::set_app_proxy(&proxy.0, &proxy.1);
            // CLI-based limit probes get the same proxy (`resolveLimitsCliEnv`).
            tm_limits::cli_env::set_app_proxy_settings(&proxy.0, &proxy.1);
            self.applied_proxy = Some(proxy);
            if !first {
                self.restart_stats_stream();
            }
            if changed && !first {
                self.refresh_limits();
            }
        }
    }

    /// `periodTabOrder` as period kinds (empty = the legacy three tabs).
    pub(crate) fn custom_period_tabs(&self) -> Vec<PeriodKind> {
        self.settings.appearance.period_tab_order.iter().filter_map(|id| PeriodKind::from_id(id)).collect()
    }

    /// `ensureVisiblePeriod(order)`: a custom order without the selection
    /// selects its first tab.
    pub(crate) fn ensure_visible_period(&mut self) {
        let order = self.custom_period_tabs();
        if let Some(first) = order.first()
            && !order.contains(&self.period)
        {
            self.period = *first;
            self.period_menu_open = false;
        }
    }

    fn set_period(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        if period != self.period {
            self.trends.drawn = None;
        }
        self.period = period;
        self.period_menu_open = false;
        cx.notify();
    }

    /// `legacyMiddlePeriod`: what the MONTH slot shows and selects.
    fn middle_period(&self) -> PeriodKind {
        if self.period.slot() == PeriodKind::Month { self.period } else { self.settings.month_mode() }
    }

    /// `setPeriodMenuOpen(true, { focus })`: the range menu with the focus on
    /// one of its items.
    fn open_period_menu(&mut self, focus: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.period_menu_open = true;
        window.focus(&self.period_item_focus[focus], cx);
        cx.notify();
    }

    /// `setPeriodMenuOpen(false, { restoreFocus: true })`: back to the MONTH tab.
    fn close_period_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.period_menu_open = false;
        window.focus(&self.period_tab_focus[1], cx);
        cx.notify();
    }

    /// The Dashboard's Trends and Subscriptions tabs have a range or scope of
    /// their own, so the period tabs go while they show. Upstream switches its
    /// `#periodSelect` off (`is-off`, `inert`) on Subscriptions only
    /// (dashboard.js:4719); Trends too is a user decision.
    fn dashboard_hides_periods(&self) -> bool {
        self.dashboard.open && self.dashboard.tab != crate::dashboard::Tab::Activity
    }

    /// Hidden period tabs hold neither an open menu nor the focus.
    fn release_hidden_periods(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open || !self.dashboard_hides_periods() {
            return;
        }
        self.period_menu_open = false;
        if self.period_tab_focus.iter().chain(&self.period_item_focus).any(|f| f.is_focused(window)) {
            window.blur(cx);
        }
    }

    /// Tab in the range menu closes it and goes on from the MONTH tab.
    pub(crate) fn period_menu_tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.period_menu_open {
            self.close_period_menu(window, cx);
            if back { window.focus_prev(cx) } else { window.focus_next(cx) }
        }
    }

    /// Escape in the main window: the colour picker keeps it to itself
    /// (`appearanceColorPicker.js`), then the range menu, then the Dashboard.
    pub(crate) fn window_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.appearance_escape_picker(window, cx) {
            return;
        }
        self.close_help(cx);
        if self.period_menu_open {
            self.close_period_menu(window, cx);
        } else if self.subscriptions.editor.is_some() && !self.dashboard.open {
            // An open list in the sheet goes first, then the sheet.
            if self.settings_panel.open_select.take().is_none() {
                self.close_subscription_sheet(cx);
            }
            cx.notify();
        } else {
            self.dashboard_escape(window, cx);
        }
    }

    /// A `#monthPeriodMenu` item: select it and remember it as the default.
    fn choose_month_mode(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        self.settings.period_month_mode = period.id().to_string();
        self.save_settings();
        self.set_period(period, cx);
    }

    /// `saveDefaultUsageRange`: Settings' Default usage range; applied at
    /// once when the MONTH slot is showing.
    pub(crate) fn set_default_usage_range(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        self.settings.period_month_mode = period.id().to_string();
        if self.period.slot() == PeriodKind::Month {
            self.period = period;
        }
        self.save_settings();
        cx.notify();
    }

    // ---------------------------------------------------------------- title

    /// `.app-title` font size: `clamp(13px, 4.5vw, 16px)` (not text-scaled).
    fn title_font_size(window: &Window) -> Pixels {
        (window.viewport_size().width * 0.045).clamp(px(13.), px(16.))
    }

    /// `updateTitleFit`: whether "Token Monitor" would truncate beside the
    /// period tabs, so the title collapses to Σ (`title-collapsed`).
    /// `inset` is the room the macOS window buttons take on its left.
    fn title_collapsed(window: &Window, controls_width: f32, inset: f32) -> bool {
        const TITLE: &str = "Token Monitor";
        let text = text_width(window, TITLE, font(theme::ui_font()).bold(), Self::title_font_size(window));
        // The title's share of `.titlebar`: the shell's 14px padding on each
        // side, the 12px gap and the 148px `.title-controls`.
        let container = window.viewport_size().width - px(14. * 2. + inset + TITLE_GAP + controls_width);
        // `dotSpace` (live dot + margin) and the 4px buffer before clipping.
        let dot_space = px(4. + 5.);
        text + px(4.) > container - dot_space
    }

    /// `.titlebar`
    fn render_titlebar(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = matches!(self.data, DataState::Live) && self.error.is_none();
        let appearance = &self.settings.appearance;
        // `title-icon-only` (the setting) or `title-collapsed` (no room).
        let inset = traffic_lights::title_inset(window);
        let controls_width = self.title_controls_width(window, inset);
        let icon_only = appearance.title_icon_only || Self::title_collapsed(window, controls_width, inset);
        let size = Self::title_font_size(window);
        // What the rate reveal can use beside `Σ ●` and its 6px margin.
        let mark = f32::from(text_width(window, "Σ", font(theme::ui_font()).bold(), size));
        let dot = if appearance.show_live_dot { 9. } else { 0. };
        let reveal_room =
            f32::from(window.viewport_size().width) - 28. - inset - TITLE_GAP - controls_width - mark - dot - 6.;
        // The pin button gets its own room: the period tabs move left into
        // what the title leaves free and narrow by the rest.
        let pin_room =
            if cfg!(target_os = "macos") && self.window_actions_visible && !self.settings_open { 34. + 6. } else { 0. };
        let spare = if icon_only {
            reveal_room + 6.
        } else {
            let text = f32::from(text_width(window, "Token Monitor", font(theme::ui_font()).bold(), size));
            reveal_room + 6. + mark - text - 4.
        };
        let controls_width = controls_width + spare.clamp(0., pin_room);
        let title = div()
            .flex()
            .flex_col()
            .child(
                // `.app-title`: "Token Monitor" (or Σ) plus the live dot.
                div()
                    .flex()
                    .items_end()
                    .min_w_0()
                    .text_size(size)
                    .font_weight(FontWeight::BOLD)
                    .line_height(size)
                    .text_color(theme::text())
                    .child(
                        // M8d: the Σ mark + live dot reveal the rate (`.app-title-mark`).
                        self.title_mark_input(
                            div()
                                .flex()
                                .items_end()
                                .min_w_0()
                                .child(if icon_only {
                                    div().flex_none().child("Σ")
                                } else {
                                    // `.app-title-text`
                                    div().min_w_0().truncate().child("Token Monitor")
                                })
                                .when(appearance.show_live_dot, |el| {
                                    el.child(
                                        // `.live-dot`
                                        div()
                                            .flex_none()
                                            .ml(px(5.))
                                            .mb(px(2.))
                                            .size(px(4.))
                                            .rounded_full()
                                            .bg(if live { theme::accent() } else { rgb(0x5b6471) }),
                                    )
                                }),
                            icon_only,
                            cx,
                        ),
                    )
                    // `#tokenRateReveal`
                    .children(self.render_token_rate_reveal(icon_only, reveal_room.max(0.), window)),
            )
            .when_some(self.error.clone(), |el, error| {
                // `.status.error`
                el.child(div().mt(px(4.)).text_size(ts(11.)).text_color(theme::red()).truncate().child(error))
            });

        // Desktop-pinned windows do not move (`WINDOW_BEHAVIOR_PROFILES`).
        let draggable = crate::native::window_behavior::profile(&self.settings.window.window_behavior).draggable;
        let enabled = traffic_lights::Enabled::for_settings(&self.settings.window);
        traffic_lights::sync(
            window,
            gpui_kit::component::Theme::global(cx).mode == gpui_kit::component::ThemeMode::Dark,
            enabled,
        );
        div()
            .id("titlebar")
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(TITLE_GAP))
            .min_h(px(30.))
            .pl(px(inset))
            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                if event.click_count == 2 {
                    traffic_lights::titlebar_double_click(window, enabled);
                } else if draggable {
                    window.start_window_move();
                }
            })
            .child(title.min_w_0().flex_1())
            .child(self.render_title_controls(controls_width, pin_room, window, cx))
    }

    /// `--period-width`: `max(148px, count * 44px)` for a custom order,
    /// capped at `calc(100% - 44px)` of the row beside the window buttons.
    /// The legacy tabs shrink from 148px like their `flex: 0 1 148px;
    /// min-width: 100px`, leaving room for `Σ ●`.
    fn title_controls_width(&self, window: &Window, inset: f32) -> f32 {
        let count = self.custom_period_tabs().len();
        let row = f32::from(window.viewport_size().width) - 28. - inset;
        let width = if count == 0 {
            148_f32.min(row - TITLE_GAP - 20.)
        } else {
            // Beside the window buttons only `Σ ●` and the gap are reserved.
            let reserved = if inset > 0. { TITLE_GAP + 20. } else { 44. };
            (count as f32 * 44.).max(148.).min(row - reserved)
        };
        width.max(100.)
    }

    /// `.title-controls`: the period tabs (the legacy DAY / MONTH / TOTAL
    /// with the range menu, or the `periodTabOrder` tabs), with the window
    /// buttons revealed from the corner hotspot: over the tabs, or in the
    /// last `pin_room` pixels when the tabs make way (macOS).
    fn render_title_controls(
        &mut self,
        full: f32,
        pin_room: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let custom = self.custom_period_tabs();
        let middle = self.middle_period();
        // (selection, label) per tab, and the lit index (`syncPeriodTabs`).
        let tabs: Vec<PeriodKind> = if custom.is_empty() {
            PeriodKind::ALL.iter().map(|p| if *p == PeriodKind::Month { middle } else { *p }).collect()
        } else {
            custom.clone()
        };
        let index = if custom.is_empty() {
            PeriodKind::ALL.iter().position(|p| *p == self.period.slot()).unwrap_or(0)
        } else {
            custom.iter().position(|p| *p == self.period).unwrap_or(0)
        };
        let count = tabs.len().max(1);
        let width = full - pin_room;
        // `.tab-indicator`: slides between tabs (220ms
        // `cubic-bezier(0.32, 1.18, 0.48, 1)`), still under Reduce Motion.
        if index != self.tab_indicator_index {
            let from = self.indicator_position();
            self.tab_indicator_motion = (!theme::reduce_motion()).then(|| (from, std::time::Instant::now()));
            self.tab_indicator_index = index;
        }
        let position = self.indicator_position();
        let cell = (width - 6. - (count as f32 - 1.) * 2.) / count as f32;
        let custom_mode = !custom.is_empty();
        // Many tabs in a very narrow window have no room to give: they go
        // while the pin button shows, as upstream's do at any width.
        let squeezed_out = pin_room > 0. && cell < 20.;
        // `.custom-period-tabs > .tab` font: fits five monospace characters
        // (the legacy tabs too, once they are narrower than upstream's).
        let tab_font = if custom_mode || width < 148. { ts(9.).min(px(cell / 3.1)) } else { ts(9.) };
        let tabs_el = div()
            .id("period-tabs")
            .relative()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .w_full()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.09))
            .rounded(px(10.))
            .bg(alpha(theme::overlay_rgb(), 0.026))
            .map(|el| crate::native::glass_chrome::capsule(el, false))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child({
                // `.tab-indicator`
                let el = div()
                    .absolute()
                    .top(px(3.))
                    .bottom(px(3.))
                    .left(px(3. + position * (cell + 2.)))
                    .w(px(cell))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.13))
                    .bg(crate::native::glass_chrome::tab_indicator_bg().unwrap_or(alpha(theme::overlay_rgb(), 0.06)));
                crate::native::glass_chrome::capsule(el, false)
            })
            .children(tabs.into_iter().enumerate().map(|(i, period)| {
                let active = i == index;
                div()
                    .id(("period-tab", i))
                    .test_support()
                    .when(i == 1, |el| crate::ui::popover_trigger(el, "period-menu"))
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .whitespace_nowrap()
                    .text_size(tab_font)
                    .text_color(if active { theme::accent() } else { theme::muted() })
                    .when(!active, |el| el.hover(|s| s.text_color(theme::text())))
                    .map(|el| {
                        crate::native::glass_chrome::capsule(el.border_1().border_color(transparent_black()), true)
                    })
                    .cursor_pointer()
                    .role(Role::Button)
                    .aria_label(period.tab_label())
                    .track_focus(&self.period_tab_focus[i])
                    .on_mouse_down_out({
                        // A press anywhere else takes the focus away.
                        let focus = self.period_tab_focus[i].clone();
                        move |_, window, cx| {
                            if focus.is_focused(window) {
                                window.blur(cx);
                            }
                        }
                    })
                    .when(!custom_mode && i == 1, |el| {
                        el.on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                            let item = match event.keystroke.key.as_str() {
                                "down" => 0,
                                "up" => PeriodKind::MONTH_MODES.len() - 1,
                                _ => return,
                            };
                            this.open_period_menu(item, window, cx);
                            cx.stop_propagation();
                        }))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if !custom_mode && i == 1 && this.period.slot() == PeriodKind::Month {
                            // The selected MONTH tab opens its range menu.
                            if this.period_menu_open {
                                this.period_menu_open = false;
                                cx.notify();
                            } else {
                                let current = PeriodKind::MONTH_MODES.iter().position(|k| *k == middle).unwrap_or(0);
                                this.open_period_menu(current, window, cx);
                            }
                        } else {
                            this.set_period(period, cx);
                        }
                    }))
                    .child(period.tab_label())
            }));

        // The Dashboard covers the view under it, scope tabs included.
        let scope_tabs = self.view == View::Subscriptions && !self.dashboard.open;
        div()
            .id("title-controls")
            .relative()
            .flex_shrink(1.)
            .min_w(px(100.))
            .w(px(full))
            .pr(px(pin_room))
            // Once revealed, the buttons stay until the pointer leaves the
            // whole group, so the tabs do not move under it.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.title_controls_hovered = *hovered;
                this.window_actions_hovered(*hovered, cx);
            }))
            .h(px(30.))
            .flex()
            .items_center()
            // M8c: the Subscriptions view's MONTH / YEAR / TOTAL scope tabs.
            .when(!self.settings_open && scope_tabs, |el| el.child(self.render_subscription_scope_tabs(width, cx)))
            .when(!self.settings_open && !scope_tabs && !squeezed_out && !self.dashboard_hides_periods(), |el| {
                el.child(tabs_el)
            })
            .when(self.period_menu_open && !self.settings_open && !custom_mode, |el| {
                el.child(self.render_period_menu(width, pin_room, window, cx))
            })
            .when(self.window_actions_visible || self.settings_open, |el| el.child(self.render_window_actions(cx)))
    }

    /// The indicator's current position in tab units (animating or settled).
    fn indicator_position(&mut self) -> f32 {
        let target = self.tab_indicator_index as f32;
        let Some((from, at)) = self.tab_indicator_motion else { return target };
        let t = (at.elapsed().as_secs_f32() * 1000. / 220.).clamp(0., 1.);
        if t >= 1. {
            self.tab_indicator_motion = None;
            return target;
        }
        crate::shell::request_frame();
        from + (target - from) * crate::shell::cubic_bezier(0.32, 1.18, 0.48, 1., t)
    }

    /// `#monthPeriodMenu.period-menu`: 132px wide, 6px under the MONTH tab,
    /// right-aligned with it.
    fn render_period_menu(
        &self,
        width: f32,
        pin_room: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let current = self.middle_period();
        let focused = self.period_item_focus.iter().position(|f| f.is_focused(window));
        let ring = window.last_input_was_keyboard();
        // The MONTH tab's right edge: one tab (of three in the row, 148px at most,
        // 3px padding, 2px gaps) plus the gap and padding to its right.
        let tab_width = (width - 2. - 3. * 2. - 2. * 2.) / 3.;
        deferred(
            div().absolute().top(px(36.)).right(px(pin_room + 3. + tab_width + 2. + 1.)).child(
                div()
                    .id("period-menu")
                    .occlude()
                    .w(px(132.))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .rounded(px(11.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.18))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            "period-menu",
                            cx.listener(move |this, _, window, cx| {
                                this.period_menu_open = false;
                                // The focus goes with its item.
                                if focused.is_some() {
                                    window.blur(cx);
                                }
                                cx.notify();
                            }),
                        )
                    })
                    .role(Role::Menu)
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                        let count = PeriodKind::MONTH_MODES.len();
                        if let Some(to) = crate::ui::menu_target_index(&event.keystroke.key, focused, count) {
                            this.open_period_menu(to, window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .children(PeriodKind::MONTH_MODES.iter().enumerate().map(|(i, kind)| {
                        let kind = *kind;
                        let ringed = ring && focused == Some(i);
                        let label = t(&format!("periodRange.{}", kind.id()));
                        let is_current = kind == current;
                        // `.view-switcher-menu-item` / `.is-current`
                        div()
                            .id(SharedString::from(format!("period-menu-{}", kind.id())))
                            .test_support()
                            .role(Role::MenuItemRadio)
                            .aria_label(label.clone())
                            .aria_toggled(is_current.into())
                            .track_focus(&self.period_item_focus[i])
                            .relative()
                            .h(px(28.))
                            .px(px(7.))
                            .flex()
                            .items_center()
                            .rounded(px(5.))
                            .map(crate::native::glass_chrome::menu_item)
                            .text_size(ts(11.))
                            .line_height(px(14.))
                            .text_color(if is_current { theme::accent() } else { theme::muted() })
                            .when(is_current, |el| el.bg(alpha(theme::accent_rgb(), 0.12)))
                            .when(!is_current, |el| {
                                el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)).text_color(theme::text()))
                            })
                            .cursor_pointer()
                            // `.view-switcher-menu-item:focus-visible`
                            .when(ringed && !is_current, |el| {
                                el.bg(alpha(theme::overlay_rgb(), 0.07)).text_color(theme::text())
                            })
                            .when(ringed, |el| {
                                el.child(
                                    div()
                                        .absolute()
                                        .inset(px(-3.))
                                        .rounded(px(8.))
                                        .border_2()
                                        .border_color(alpha(theme::accent_rgb(), 0.32)),
                                )
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.choose_month_mode(kind, cx);
                                this.close_period_menu(window, cx);
                            }))
                            .child(div().min_w_0().truncate().child(label))
                    })),
            ),
        )
    }

    /// `.window-actions` goes a moment after the pointer left it and the
    /// hotspot (upstream's 140ms transition delay), long enough to cross the
    /// padding between the two.
    fn window_actions_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.window_actions_hide = (!hovered && self.window_actions_visible).then(|| {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(300)).await;
                let _ = this.update(cx, |this, cx| {
                    if !this.title_controls_hovered {
                        this.window_actions_visible = false;
                        cx.notify();
                    }
                });
            })
        });
    }

    /// `.window-actions`: the pin button, then minimize and close. macOS has
    /// the native buttons at the left instead of the last two (user decision,
    /// `native::traffic_lights`).
    fn render_window_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(not(target_os = "macos"))]
        let button = |id: &'static str, glyph: &'static str| {
            div()
                .id(id)
                .w(px(34.))
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(theme::line())
                .rounded(px(7.))
                .bg(theme::glass())
                .text_size(px(14.))
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
                .child(glyph)
        };
        let actions = div()
            .id("window-actions")
            .absolute()
            .top_0()
            .right_0()
            .h(px(30.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .child(self.render_pin_button(cx));
        #[cfg(not(target_os = "macos"))]
        let actions = actions.child(button("min-button", "−").on_click(|_, window, _| window.minimize_window())).child(
            button("close-button", "×")
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_main_window(window, cx))),
        );
        actions
    }

    // ---------------------------------------------------------------- total

    /// `fitTotalNumber`: the total's font size (46px, shrunk to as little as
    /// half so the digits and the compact chip fit the row without an
    /// ellipsis).
    fn total_font_size(window: &Window, number: &str, compact: Option<&str>) -> f32 {
        const BASE: f32 = 46.;
        let mut display = font(theme::display_font());
        display.weight = FontWeight::MEDIUM;
        display.features = tabular_nums();
        let natural = text_width(window, number, display, px(BASE));
        // `.shell` padding (14px each side) and `.total-panel` padding (2px).
        let mut available = window.viewport_size().width - px(14. * 2. + 2. * 2.);
        if let Some(chip) = compact {
            let mut chip_font = font(theme::ui_font());
            chip_font.weight = FontWeight::MEDIUM;
            available -= text_width(window, chip, chip_font, ts(13.)) + px(8.);
        }
        let scale = if natural > px(0.) && available > px(0.) { (available / natural).clamp(0.5, 1.) } else { 1. };
        if scale < 1. { (BASE * scale).floor() } else { BASE }
    }

    /// `.total-panel`
    fn render_total(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = self.render_total_actions(cx);
        let period = self.current_period();
        let loading = matches!(self.data, DataState::Loading);
        // A range with neither a scan nor History is not known to be zero.
        let unknown = matches!(
            self.range_source(),
            RangeSource::Loading | RangeSource::HistoryDisabled | RangeSource::Unavailable
        );
        let total = if loading || unknown { 0 } else { period.totals.tokens };
        // `updateTotalCompact`: `≈ 1.2M` beside the total once it has a unit.
        let compact = {
            let (units, locale) = tm_core::compact::active();
            (self.settings.appearance.show_compact_total_tokens && total >= tm_core::compact::threshold(units, &locale))
                .then(|| format!("≈ {}", tm_core::compact::format_tokens(total as f64, units, &locale)))
        };
        let number = if unknown { "—".to_string() } else { format::number(total) };
        let size = Self::total_font_size(window, &number, compact.as_deref());
        // `animateTotalNumber`: the total rolls (or counts over 1000ms) to a
        // new value; a period switch replaces the reading the same way.
        let total_reading =
            crate::shell::rolled_number("total", &number, (!unknown).then_some(total as f64), 1000., px(size), &|v| {
                format::number(v.max(0.).round() as u64)
            });
        div()
            .flex()
            .flex_col()
            .px(px(2.))
            .pt(px(2.))
            .pb(px(12.))
            .child(
                // `.label-row` (upstream leaves this label untranslated).
                div().text_size(ts(11.)).text_color(theme::muted()).child("TOTAL TOKENS"),
            )
            .child(
                // `.total-number-row`
                div()
                    .mt(px(8.))
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        // `.total-number`
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(size))
                            .line_height(px(size * 1.05))
                            .text_color(theme::number())
                            .font_features(tabular_nums())
                            .overflow_hidden()
                            .child(total_reading),
                    )
                    .children(compact.map(|text| {
                        // `.total-compact`
                        div()
                            .flex_none()
                            .text_size(ts(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::muted())
                            .whitespace_nowrap()
                            .child(text)
                    })),
            )
            .child(
                // `.total-cost-row`
                div()
                    .mt(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        // `.cost`
                        div()
                            .text_size(ts(12.))
                            .text_color(theme::readable_muted())
                            .child(format::cost_label(period.totals.cost_usd, period.totals.unpriced)),
                    )
                    .children(actions),
            )
    }

    // ---------------------------------------------------------------- footer

    /// `.footer`
    fn render_footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let view_footer = if self.settings_open { None } else { self.render_view_footer(cx) };
        let update_pill = self.render_update_pill(cx);
        // M8d `syncLiveTokenRateFooterState`: tool detail / project breakdown
        // footers, the update pill, a hovered utility row or a refresh in
        // flight hide the centred reading.
        let obscured = (view_footer.is_some()
            && matches!(self.view, crate::views::View::Tools | crate::views::View::Projects))
            || update_pill.is_some()
            || self.native_utility_hovered()
            || self.limits.probing > 0;
        let live_rate = self.render_live_token_rate(obscured, cx);
        let beside = view_footer.is_some() || update_pill.is_some();
        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(ts(11.))
            .text_color(theme::muted())
            .child(self.render_view_switcher(cx))
            .children(view_footer)
            .child(
                // `.footer-update-actions`: once disclosed, the secondary
                // action stays until the pointer leaves the whole group.
                div()
                    .id("footer-update-actions")
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered && this.native_utility_hovered() {
                            this.set_native_utility_hovered(false);
                            cx.notify();
                        }
                    }))
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .children(update_pill)
                    .child(self.render_utility_actions(beside, cx)),
            )
            .children(live_rate)
    }

    /// `.view-switcher`: current view plus a disclosure that opens the menu.
    fn render_view_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.view_menu_open;
        let segment = |id: &'static str| {
            div()
                .id(id)
                .h(px(30.))
                .flex()
                .items_center()
                .border_1()
                .cursor_pointer()
                .map(|el| {
                    if open {
                        el.border_color(alpha(theme::accent_rgb(), 0.24))
                            .bg(alpha(theme::accent_rgb(), 0.08))
                            .text_color(theme::text())
                    } else {
                        el.border_color(alpha(theme::line_rgb(), 0.18))
                            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                            .text_color(theme::muted())
                    }
                })
                .hover(|s| {
                    s.border_color(alpha(theme::accent_rgb(), 0.24))
                        .bg(alpha(theme::accent_rgb(), 0.08))
                        .text_color(theme::text())
                })
        };
        let current = segment("view-switcher-current")
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .px(px(8.))
            .rounded_l(px(7.))
            .map(|el| crate::native::glass_chrome::switcher_half(el, true))
            .border_r_0()
            // `current.click`: advance to the next view, unless a long
            // press already opened the menu.
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.view_switcher_long_press = None;
                if std::mem::take(&mut this.view_switcher_long_press_triggered) {
                    return;
                }
                let views = this.switcher_views();
                let next = views
                    .iter()
                    .position(|v| *v == this.view && !this.dashboard.open)
                    .map(|i| views[(i + 1) % views.len()])
                    .or_else(|| views.first().copied());
                this.view_menu_open = false;
                if let Some(next) = next {
                    this.set_view(next, false, cx);
                }
                cx.notify();
            }))
            // `pointerdown`: a 420ms press opens the menu.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.view_switcher_long_press_triggered = false;
                    this.view_switcher_long_press = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(VIEW_SWITCHER_LONG_PRESS_MS))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            this.view_switcher_long_press = None;
                            this.view_switcher_long_press_triggered = true;
                            this.set_view_switcher_open(true, cx);
                        });
                    }));
                }),
            )
            // `contextmenu`: right click opens the menu.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, _, _, cx| {
                    this.view_switcher_long_press = None;
                    this.set_view_switcher_open(true, cx);
                }),
            )
            // `pointerleave` cancels a pending long press.
            .on_hover(cx.listener(|this, hovered: &bool, _, _| {
                if !*hovered {
                    this.view_switcher_long_press = None;
                }
            }))
            .child(
                svg()
                    .path(if self.dashboard.open { ui_icon("views", "trends") } else { self.view.icon() })
                    .size(px(15.))
                    .flex_none()
                    .text_color(if open { theme::text() } else { theme::muted() }),
            )
            .child(div().min_w_0().truncate().text_size(ts(11.)).line_height(ts(14.)).child(if self.dashboard.open {
                t("dashboard.menuLabel")
            } else {
                crate::settings_panel::main_screen::view_label(self.view)
            }));
        let disclosure = segment("view-switcher-disclosure")
            .test_support()
            .w(px(24.))
            .flex_none()
            .justify_center()
            .rounded_r(px(7.))
            .map(|el| crate::native::glass_chrome::switcher_half(el, false))
            // `pointerenter` (mouse): open on hover.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered {
                    this.view_switcher_hover_close = None;
                    if !this.view_menu_open {
                        this.set_view_switcher_open(true, cx);
                    }
                }
            }))
            // A pointer click on a menu the hover already opened keeps it.
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if event.click_count() > 0 && this.view_menu_open && !event.is_keyboard() {
                    return;
                }
                let open = !this.view_menu_open;
                this.set_view_switcher_open(open, cx);
            }))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .text_color(if open { theme::text() } else { theme::muted() })
                    .when(open, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
            );

        div()
            .id("view-switcher")
            .map(|el| crate::ui::popover_trigger(el, "view-menu"))
            .relative()
            .flex()
            .items_center()
            // The first to give way in the footer, but never past its icon;
            // beside the update button it shares the squeeze with the switch.
            .min_w(px(crate::native::view_switcher_min()))
            .flex_shrink(if self.update_notice().is_some() { 1. } else { 1000. })
            // `--view-switcher-max-width`; `.live-token-rate-enabled` leaves
            // the centre to the live-rate reading.
            .max_w(px(if self.settings.appearance.show_live_token_rate {
                ((self.viewport_width - 28.) / 2. - 66.).clamp(0., 112.)
            } else {
                150.
            }))
            .mr_auto()
            // `pointerenter` / `pointerleave` on the switcher (and its menu).
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.view_switcher_hovered(*hovered, cx)))
            .child(current)
            .child(disclosure)
            .when(open, |el| el.child(self.render_view_menu(cx)))
    }

    /// `setViewSwitcherOpen(open)`
    fn set_view_switcher_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.view_menu_open != open {
            self.view_menu_open = open;
            cx.notify();
        }
    }

    /// `clearViewSwitcherHoverClose` on enter, `scheduleViewSwitcherHoverClose`
    /// (160ms) on leave.
    fn view_switcher_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        if hovered {
            self.view_switcher_hover_close = None;
            return;
        }
        self.view_switcher_hover_close = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(VIEW_SWITCHER_HOVER_CLOSE_MS)).await;
            let _ = this.update(cx, |this, cx| {
                this.view_switcher_hover_close = None;
                this.set_view_switcher_open(false, cx);
            });
        }));
    }

    /// `.view-switcher-menu`
    fn render_view_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        deferred(
            div().absolute().left_0().bottom(px(36.)).child(
                div()
                    .id("view-menu")
                    // Clicks on the menu must not reach the view underneath.
                    .occlude()
                    .w(px(170.))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .rounded(px(11.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.18))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .map(crate::native::glass_chrome::popup)
                    .map(crate::native::glass_chrome::menu_padding)
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            "view-menu",
                            cx.listener(|this, _, _, cx| {
                                this.view_menu_open = false;
                                cx.notify();
                            }),
                        )
                    })
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.view_switcher_hovered(*hovered, cx)))
                    .children(self.switcher_views().into_iter().map(|view| {
                        let current = view == self.view && !self.dashboard.open;
                        let ported = view.milestone().is_none();
                        div()
                            .id(SharedString::from(format!("view-{}", view.label())))
                            .test_support()
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(7.))
                            .map(crate::native::glass_chrome::menu_item)
                            .text_size(ts(11.))
                            .text_color(if current {
                                theme::accent()
                            } else if ported {
                                theme::text()
                            } else {
                                theme::muted()
                            })
                            .when(current, |el| el.bg(alpha(theme::accent_rgb(), 0.08)))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.set_view(view, false, cx);
                            }))
                            .child(svg().path(view.icon()).size(px(14.)).flex_none().text_color(if current {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(div().flex_1().child(crate::settings_panel::main_screen::view_label(view)))
                            .when_some(view.milestone(), |el, m| {
                                el.child(div().text_size(ts(9.)).opacity(0.6).child(m))
                            })
                    }))
                    // `.view-switcher-menu-separator` + the Dashboard launcher.
                    .child(div().h(px(1.)).mx(px(6.)).my(px(4.)).bg(alpha(theme::line_rgb(), 0.12)))
                    .child(
                        div()
                            .id("view-dashboard")
                            .test_support()
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(7.))
                            .map(crate::native::glass_chrome::menu_item)
                            .text_size(ts(11.))
                            .text_color(if self.dashboard.open { theme::text() } else { theme::muted() })
                            .when(self.dashboard.open, |el| el.bg(alpha(theme::accent_rgb(), 0.12)))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.view_menu_open = false;
                                this.open_dashboard(window, cx);
                            }))
                            .child(
                                svg()
                                    .path(ui_icon("views", "trends"))
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(if self.dashboard.open { theme::accent() } else { theme::muted() }),
                            )
                            .child(div().flex_1().child(t("dashboard.menuLabel"))),
                    ),
            ),
        )
    }
}

/// The rendered width of one line of `text`.
pub(crate) fn text_width(window: &Window, text: &str, font: Font, size: Pixels) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font,
        color: theme::text().into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None).width
}

impl Render for TokenMonitor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_limits_demand();
        self.sync_shell_settings();
        self.ensure_visible_period();
        self.publish_view_state();
        self.viewport_width = f32::from(window.viewport_size().width);
        crate::shell::begin_rows_frame();
        // M7d: while collapsed, the main window is the floating bubble.
        if let Some(pill) = crate::floating_bubble::collapsed_root(cx) {
            return pill;
        }
        // M8a: the Dashboard is a view of the main window (user rule).
        let dashboard = self.dashboard.open && !self.settings_open;
        let body: AnyElement = if self.settings_open {
            self.render_settings_panel(cx)
        } else if dashboard {
            self.render_dashboard(window, cx)
        } else {
            self.render_view_body(cx)
        };
        let total = (!self.settings_open && !dashboard && self.view_shows_total()).then(|| {
            // M8c: the Subscriptions hero takes the TOTAL TOKENS panel's place.
            if self.view == View::Subscriptions {
                self.render_subscriptions_total(cx)
            } else {
                self.render_total(window, cx).into_any_element()
            }
        });
        let subscription_sheet = self.render_subscription_sheet(window, cx);
        let back_row = (!self.settings_open && !dashboard && self.view != View::Home && self.home_return_visible)
            .then(|| self.render_back_row(cx).into_any_element());
        self.release_hidden_periods(window, cx);
        let titlebar = self.render_titlebar(window, cx).into_any_element();
        let footer = self.render_footer(cx).into_any_element();
        crate::shell::end_rows_frame(window);
        // `.shell.has-custom-background::before`
        let background = crate::shell::background_layer(
            self.settings.appearance.background_image_opacity,
            theme::glass_rgb(),
            px(14.),
        );

        // `.shell`
        div()
            .id("shell")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(12.))
            .px(px(14.))
            .pb(px(14.))
            .overflow_hidden()
            .rounded(px(14.))
            .bg(crate::settings::appearance::shell_background(theme::glass()))
            .font_family(theme::ui_font())
            .text_size(ts(11.))
            .line_height(relative(1.2))
            .text_color(theme::text())
            .children(background)
            .child(titlebar)
            .children(total)
            .children(back_row)
            .child(body)
            .child(footer)
            .children(subscription_sheet)
            .child(
                // `.actions-hotspot`: the top-right corner reveals the window buttons.
                div().id("actions-hotspot").absolute().top_0().right_0().w(px(14.)).h(px(12.)).on_hover(cx.listener(
                    |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.window_actions_visible = true;
                            cx.notify();
                        }
                        this.window_actions_hovered(*hovered, cx);
                    },
                )),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::DataState;

    #[::core::prelude::v1::test]
    fn only_unrequested_demo_data_is_a_placeholder() {
        assert!(DataState::Demo.is_placeholder(false));
        // `TOKEN_MONITOR_DEMO=1` keeps its demo fleet.
        assert!(!DataState::Demo.is_placeholder(true));
        assert!(!DataState::Loading.is_placeholder(false));
        assert!(!DataState::Live.is_placeholder(false));
    }
}
