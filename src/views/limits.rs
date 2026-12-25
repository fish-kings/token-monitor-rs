//! Limits view (upstream `#limitsPanel`, `renderer/limits/windowsView.js`)
//! and the limits runtime wiring on `TokenMonitor`. Each provider draws its
//! own window layout (`limits/owners.rs`), as data (`limits/nodes.rs`) that
//! hidden items and pairing work on before it is painted
//! (`limits/render.rs`); rows, groups, refresh buttons and pending ghosts
//! are `limits/rows.rs`; meter motion `limits/motion.rs`; the Codex reset
//! forecast `limits/forecast.rs`; account order `limits/order.rs`; the
//! settings the view honours `limits/prefs.rs`.
//!
//! The plan cells carry the subscription hover card (M8c,
//! `subscriptions/limits_card.rs`). Left out: the
//! Codex account switch control (C2; the active-account ✓ belongs to the
//! Codex active-account work).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::util::{now_ms, parse_iso_ms};
use tm_core::limits::{LimitProvider, LimitStatus, LimitWindow, LimitsSummary, RefreshScope};
use tm_limits::service::{LimitsUpdate, SNAPSHOT_FILE};
use tm_limits::{LimitsService, Registry, ServiceOptions};

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme;
use crate::ui::{empty_message, vendor_fill};
use crate::views::View;

/// The quota history card (`src/views/limits_history.rs`).
#[path = "limits_history.rs"]
pub(crate) mod history;
use history::HistoryState;

pub(crate) mod credential_store;
pub(crate) mod forecast;
pub(crate) mod free_models;
pub(crate) mod motion;
pub(crate) mod nodes;
pub(crate) mod order;
pub(crate) mod owners;
pub(crate) mod prefs;
pub(crate) mod present;
pub(crate) mod render;
pub(crate) mod rows;

/// The demand owner for the desktop app. Upstream's core limits runtime
/// never pauses (its `limitsDemand` gates plugin limits only), so the app
/// demands limits for its whole life: tray, notch, edge dock and settings
/// all need fresh readings, and a credential change's refresh must run
/// while the settings panel is open.
const MAIN_DEMAND: &str = "main.limits";

/// Limits state on `TokenMonitor` (`self.limits`).
#[derive(Default)]
pub struct LimitsState {
    /// The latest published snapshot.
    pub summary: LimitsSummary,
    /// Local mode's `stats.limits`: the snapshot run through
    /// `aggregateLimits([localDevice])` (see [`local_display_limits`]).
    /// `None` until the runtime publishes (demo data shows `summary`).
    pub(crate) local_display: Option<LimitsSummary>,
    /// Whether the runtime has published at least once this session.
    pub received: bool,
    /// Probes in flight (from runtime events), for the refresh spinner.
    pub probing: usize,
    service: Option<LimitsService>,
    _task: Option<Task<()>>,
    /// The quota history card and store.
    pub(crate) history: HistoryState,
    /// Display settings the view honours (`prefs.rs`).
    pub(crate) prefs: prefs::LimitViewPrefs,
    /// Meter motion (`motion.rs`).
    pub(crate) motion: motion::LimitMotion,
    /// Per-row refresh buttons (`rows.rs`).
    pub(crate) refresh: rows::RefreshState,
    /// The Codex reset forecast (`forecast.rs`).
    pub(crate) forecast: forecast::ForecastState,
    /// `storedLimitRowShapes`: loaded on first use.
    shapes: Option<std::collections::HashMap<String, Vec<String>>>,
    frame_task: Option<Task<()>>,
    /// Home's limit meter motion (painted from `&self`).
    pub(crate) home_motion: std::cell::RefCell<motion::HomeMotion>,
    pub(crate) home_frame_task: std::cell::RefCell<Option<Task<()>>>,
    /// Home's rolling readings (`tokenNumberAnimation`).
    pub(crate) home_rolls: std::cell::RefCell<crate::notch::number_roll::Rolls>,
    on_home: bool,
    /// The Limits view is on screen (entry motion on the way in).
    on_view: bool,
    started: StartTime,
}

/// When the state was created (spinner phase).
pub(crate) struct StartTime(std::time::Instant);

impl Default for StartTime {
    fn default() -> Self {
        StartTime(std::time::Instant::now())
    }
}

impl StartTime {
    fn elapsed(&self) -> std::time::Duration {
        self.0.elapsed()
    }
}

/// `LIMIT_ROW_SHAPES_KEY`: upstream keeps this in `localStorage`; the
/// rewrite keeps its own file.
const ROW_SHAPES_FILE: &str = "rs-limit-row-shapes.json";

impl LimitsState {
    /// Forget the demo snapshot before the runtime starts; display settings
    /// and the stored row shapes stay.
    pub(crate) fn clear_demo(&mut self) {
        self.summary = LimitsSummary::default();
        self.local_display = None;
        self.received = false;
        self.probing = 0;
        self.refresh = Default::default();
    }

    /// `storedLimitRowShapes`.
    fn shapes(&mut self) -> &std::collections::HashMap<String, Vec<String>> {
        self.shapes.get_or_insert_with(|| {
            crate::settings::shared_data_dir()
                .and_then(|d| std::fs::read(d.join(ROW_SHAPES_FILE)).ok())
                .and_then(|b| serde_json::from_slice(&b).ok())
                .unwrap_or_default()
        })
    }

    /// `rememberLimitRowShapes`: only rows that drew windows are kept.
    fn remember_shapes(&mut self, shapes: Vec<(String, Vec<String>)>) {
        let stored = self.shapes().clone();
        let mut next = stored.clone();
        for (id, shape) in shapes {
            next.insert(id, shape);
        }
        if next == stored {
            return;
        }
        if !crate::app::demo_mode_requested()
            && let Some(dir) = crate::settings::shared_data_dir()
            && let Ok(bytes) = serde_json::to_vec(&next)
        {
            let tmp = dir.join(format!("{ROW_SHAPES_FILE}.tmp"));
            if std::fs::write(&tmp, bytes).is_ok() {
                let _ = std::fs::rename(&tmp, dir.join(ROW_SHAPES_FILE));
            }
        }
        self.shapes = Some(next);
    }
}

/// Brand marks that exist under `assets/icons/brands`, by provider id.
pub(crate) fn provider_icon(id: &str) -> &'static str {
    match id {
        "hermes" => "hermes-agent",
        "factory" => "droid",
        "mimo" => "xiaomi",
        "zaiteam" => "zai",
        "opencodefree" => "opencode",
        "claude" | "codex" | "opencode" | "cursor" | "antigravity" | "cline" | "kimi" | "grok" | "copilot" | "zed"
        | "commandcode" | "zai" | "kiro" | "workbuddy" | "qoder" | "deepseek" | "devin" | "minimax" | "mistral"
        | "gemini" | "typesafe" | "openrouter" | "volcengine" | "ollama" | "trae" | "alibaba" | "stepfun"
        | "notion" | "manus" | "hark" | "opendesign" | "thirdparty" => {
            tm_core::limits::catalog::catalog_entry(id).map(|e| e.id).unwrap_or("token-monitor")
        }
        _ => "token-monitor",
    }
}

/// A provider's colour (the history card's accent).
pub(crate) fn provider_color(id: &str) -> Rgba {
    vendor_fill(provider_fill_id(id))
}

/// The client id whose bar colour a provider uses.
fn provider_fill_id(id: &str) -> &str {
    match id {
        "factory" => "droid",
        "zaiteam" => "zai",
        "opencodefree" => "opencode",
        other => other,
    }
}

/// `limitDurationText`: "4h 26m", coarse on purpose.
pub(crate) fn duration_text(ms: i64) -> String {
    let total = ((ms.max(0) as f64) / 60_000.0).round() as i64;
    let (days, hours, minutes) = (total / 1440, (total % 1440) / 60, total % 60);
    if days > 0 {
        format!("{days}d {hours}h")
    } else if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m")
    } else {
        "<1m".into()
    }
}

/// `limitResetRemainingMs`: a minute of grace reads as "now" (`Some(0)`).
pub(crate) fn reset_remaining_ms(window: &LimitWindow, now: i64) -> Option<i64> {
    let at = window.resets_at.as_deref().and_then(parse_iso_ms)?;
    let remaining = at - now;
    if remaining > 0 {
        Some(remaining)
    } else if remaining >= -60_000 {
        Some(0)
    } else {
        None
    }
}

/// `limitBoundaryText`: when the window turns over (or expires). Upstream
/// hardcodes English here; the rewrite uses its closest i18n keys
/// (`home.reset`, `settings.thirdparty.expires`) so other locales read.
pub(crate) fn boundary_text(window: &LimitWindow, now: i64) -> String {
    if window.resets_at.is_none() {
        return window.reset_description.clone();
    }
    let Some(diff) = reset_remaining_ms(window, now) else {
        return window.reset_description.clone();
    };
    let value = if diff == 0 { t("settings.age.justNow").to_string() } else { duration_text(diff) };
    match window.boundary_kind.as_deref() {
        Some("expiry") => format!("{} {value}", t("settings.thirdparty.expires")),
        Some("mixed") if diff == 0 => "Changes now".into(),
        Some("mixed") => format!("Changes in {value}"),
        _ if diff == 0 => t_with("home.reset", &[("value", "now")]).to_string(),
        _ => t_with("home.reset", &[("value", &value)]).to_string(),
    }
}

/// Home's `remainingPercent`: the share left, 0–100, for a metered window.
pub(crate) fn remaining_percent(window: &LimitWindow) -> Option<f64> {
    if !window.show_meter {
        return None;
    }
    window.remaining_percent.or_else(|| window.used_percent.map(|u| 100.0 - u)).map(|p| p.clamp(0.0, 100.0))
}

/// `limitFillPercent`: the remaining share, or the used one with
/// `showLimitUsed`.
pub(crate) fn fill_percent(window: &LimitWindow, show_used: bool) -> f64 {
    if show_used {
        return window.remaining_percent.map(|r| 100.0 - r).or(window.used_percent).unwrap_or(0.0);
    }
    window.remaining_percent.or_else(|| window.used_percent.map(|u| 100.0 - u)).unwrap_or(0.0)
}

/// `limitModeSuffix`: "left" / "used" (upstream's `notch.*` words).
pub(crate) fn mode_suffix(show_used: bool) -> SharedString {
    t(if show_used { "notch.used" } else { "notch.left" })
}

/// `formatPercent`.
pub(crate) fn format_percent(value: f64) -> String {
    format!("{}%", value.round() as i64)
}

/// `limitStatusLabel`, through upstream's `settings.limits.status.*` keys.
pub(crate) fn status_label(status: LimitStatus) -> String {
    t(match status {
        LimitStatus::Ok => "settings.limits.status.live",
        LimitStatus::Disabled => "settings.limits.status.disabled",
        LimitStatus::Unauthorized => "settings.limits.status.signInAgain",
        LimitStatus::RateLimited => "settings.limits.status.limited",
        LimitStatus::SourceRateLimited => "settings.limits.status.usageApiLimited",
        LimitStatus::Unavailable => "settings.limits.status.unavailable",
        LimitStatus::NotConfigured => "settings.limits.status.signIn",
        LimitStatus::Error => "settings.limits.status.error",
    })
    .to_string()
}

/// `limitProviderFreshness(…).text`.
fn freshness_text(provider: &LimitProvider, now: i64) -> String {
    let stale = t("settings.limits.status.stale");
    let Some(at) = provider.updated_at_ms() else {
        return if provider.stale {
            stale.to_string()
        } else {
            t_with("settings.slots.deviceUpdated", &[("time", &t("serviceStatus.unknown"))]).to_string()
        };
    };
    let diff = (now - at).max(0);
    let age = if diff < 45_000 {
        t("settings.age.justNow")
    } else {
        let minutes = (diff as f64 / 60_000.0).round() as i64;
        if minutes < 60 {
            t_with("settings.age.minutesAgo", &[("minutes", &minutes.to_string())])
        } else {
            let hours = (minutes as f64 / 60.0).round() as i64;
            if hours < 24 {
                t_with("settings.age.hoursAgo", &[("hours", &hours.to_string())])
            } else {
                t_with("settings.age.daysAgo", &[("days", &((hours as f64 / 24.0).round() as i64).to_string())])
            }
        }
    };
    if provider.stale {
        format!("{stale} · {age}")
    } else {
        t_with("settings.slots.deviceUpdated", &[("time", &age)]).to_string()
    }
}

/// `limitProviderPlan`: the plan, or the failure in its place.
pub(crate) fn provider_plan(provider: &LimitProvider) -> String {
    present::provider_plan(provider)
}

/// `accountTitleLabel` (unmasked): email, then name, then label.
pub(crate) fn account_title(provider: &LimitProvider, index: usize) -> String {
    [&provider.account_email, &provider.account_name, &provider.account_label]
        .into_iter()
        .find(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| {
            t_with("settings.limits.accountFallback", &[("number", &(index + 1).to_string())]).to_string()
        })
}

/// Local mode's `stats.limits` (`main.js` `composeLocalOnlySummary` →
/// `aggregateDevices([localDevice], 0)` → `aggregateLimits`): this
/// machine's snapshot as its only device. Upstream never shows the raw
/// runtime snapshot; the aggregate drops a keyless non-ok row (e.g. a
/// retained anonymous `provider:*` identity the runtime keeps re-marking
/// `unavailable` as not-returned) once the provider has a configured
/// account, collapses device-local identities and stamps `stale`.
pub(crate) fn local_display_limits(summary: &LimitsSummary, device_id: String, now: i64) -> LimitsSummary {
    let device = tm_core::limits::model::DeviceLimits {
        device_id,
        limits: summary.clone(),
        stale: false,
        sync_upload_interval_ms: None,
    };
    tm_sync::limits::aggregate_limits(&[device], 0, now)
}

/// The providers the views list, in order (`orderedLimitProviders` over
/// the enabled set), each with its accounts. An explicitly enabled provider
/// with no reading yet gets a status row; the implicit "every provider"
/// default only lists providers that reported something.
pub(crate) fn ordered_limit_providers<'a>(
    summary: &'a LimitsSummary,
    selection: Option<&[String]>,
) -> Vec<(&'static str, Vec<std::borrow::Cow<'a, LimitProvider>>)> {
    use std::borrow::Cow;
    tm_core::limits::catalog::parse_limit_providers(selection)
        .into_iter()
        .filter_map(|id| {
            let entries: Vec<Cow<LimitProvider>> =
                summary.providers.iter().filter(|p| p.provider == id).map(Cow::Borrowed).collect();
            if !entries.is_empty() {
                Some((id, entries))
            } else if selection.is_some() {
                Some((id, vec![Cow::Owned(LimitProvider::status_row(id, LimitStatus::NotConfigured, None))]))
            } else {
                None
            }
        })
        .collect()
}
/// The rewrite's own credential store (keychain service `Token Monitor RS`,
/// else `rs-credentials.json`), opened once on first use. Opening may ask
/// the keychain, so call it from a background thread.
pub(crate) fn credential_store() -> Option<&'static tm_limits::credentials::CredentialStore> {
    static STORE: std::sync::OnceLock<Option<tm_limits::credentials::CredentialStore>> = std::sync::OnceLock::new();
    STORE
        .get_or_init(|| crate::settings::shared_data_dir().map(|d| tm_limits::credentials::CredentialStore::open(&d)))
        .as_ref()
}

/// Where a provider's credential field lives in the store (upstream
/// `field.storePath`, e.g. `deepseekApiKey` → `providers.deepseek.apiKey`).
/// tm-limits does not declare store paths yet, so the leaf is the settings
/// key without its provider prefix, which is upstream's naming for every
/// provider.
pub(crate) fn credential_path(provider: &str, key: &str) -> Option<tm_limits::credentials::CredentialPath> {
    let segment = if provider == "zaiteam" { "zaiTeam" } else { provider };
    let rest = if key.len() > segment.len() && key[..segment.len()].eq_ignore_ascii_case(segment) {
        &key[segment.len()..]
    } else {
        key
    };
    let mut chars = rest.chars();
    let leaf: String = chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default();
    tm_limits::credentials::CredentialPath::provider_field(segment, &leaf)
}

/// The string credential fields a provider declares (secrets the user can
/// paste; profile lists and managed accounts are not single fields).
pub(crate) fn credential_fields(provider: &std::sync::Arc<dyn tm_limits::LimitsProvider>) -> Vec<&'static str> {
    provider
        .declaration()
        .fields
        .iter()
        .filter(|f| f.kind == tm_limits::accounts::FieldKind::Credential && f.config)
        .map(|f| f.key)
        .collect()
}

/// `resolveConfigSnapshot`'s credential merge: each dispatch reads the
/// provider's stored credentials (never kept in settings).
#[allow(clippy::result_large_err)] // `ConfigResolver`'s error type is tm-limits' `ProbeError`.
fn credential_resolver(registry: std::sync::Arc<Registry>) -> tm_limits::service::ConfigResolver {
    std::sync::Arc::new(move |scope, mut settings| {
        credential_store::resolve_stored(&registry, &scope.provider, &mut settings);
        Ok(settings)
    })
}

/// `persistClaudeWebCookieRenewal` / `persistStepfunTokenRenewal` /
/// `accountSlotService.renew`: a credential a probe renewed is stored only
/// while the store still holds the value that was renewed (a fresh paste
/// landing mid-flight wins). Writes go to this app's own store only.
fn credential_renewer() -> tm_limits::provider::CredentialRenewedHook {
    std::sync::Arc::new(|renewal| {
        let Some(store) = credential_store() else { return false };
        let path = match &renewal.account_id {
            Some(id) => {
                let field = credential_path(&renewal.provider, &renewal.field)
                    .and_then(|p| p.segments().last().cloned())
                    .unwrap_or_default();
                tm_limits::credentials::CredentialPath::account_field(&renewal.provider, id, &field)
            }
            None => credential_path(&renewal.provider, &renewal.field),
        };
        let Some(path) = path else { return false };
        // A Sub2API pair lives inside the stored profile map.
        if renewal.field == "thirdPartyProfiles" {
            let Ok(Some(profiles)) = store.read_json(&path) else { return false };
            let Some(updated) = tm_limits::providers::thirdparty::apply_third_party_renewal(profiles.expose(), renewal)
            else {
                return false;
            };
            return store.write_json(&path, &tm_limits::credentials::SecretJson::new(updated)).is_ok();
        }
        match store.read(&path) {
            Ok(Some(current)) if current.expose() == renewal.value.expose() => true,
            Ok(Some(current)) if current.expose() == renewal.previous.expose() => {
                store.write(&path, &renewal.value).is_ok()
            }
            _ => false,
        }
    })
}

impl TokenMonitor {
    /// What the Limits surfaces show (`state.stats.limits`): the multi-device
    /// aggregate (`aggregateLimits`) in a shared sync mode, else this
    /// machine's snapshot. Account settings keep reading the local one.
    pub(crate) fn displayed_limits(&self) -> &tm_core::limits::model::LimitsSummary {
        // A layout fixture (demo only) wins over the demo aggregate.
        let fixture = std::env::var_os("TOKEN_MONITOR_LIMITS_FIXTURE").is_some() && crate::app::demo_mode_requested();
        self.sync
            .limits
            .as_ref()
            .filter(|_| self.sync.active() && !fixture)
            .or(self.limits.local_display.as_ref())
            .unwrap_or(&self.limits.summary)
    }

    /// Rebuild local mode's `stats.limits` from the latest snapshot. Upstream
    /// recomposes it on every local publication (`main.js` `onRecord` →
    /// `composeLocalOnlySummary`, and `coldLocalStats` for previews), i.e. on
    /// collector records as well as limits updates, so `stale` follows the
    /// clock. Demo data (no runtime) keeps showing `summary` as is.
    pub(crate) fn refresh_local_display_limits(&mut self) {
        if !self.limits.received || self.limits.service.is_none() {
            return;
        }
        let device_id = self.local_device_id().unwrap_or_default();
        self.limits.local_display = Some(local_display_limits(&self.limits.summary, device_id, now_ms()));
    }

    /// Push changed limits settings (providers, refresh) to the runtime.
    pub(crate) fn reconfigure_limits(&mut self) {
        if let Some(service) = &self.limits.service {
            service.reconfigure(self.settings.limits_config());
        }
    }

    /// A credential change (`settingsLimitInvalidationPlan` with
    /// `ensureLimitProvider`, then `runLimitInvalidation`): drop the
    /// provider's readings unless preserved, then refresh it.
    pub(crate) fn refresh_limit_provider(&mut self, provider: &str, reason: &str) {
        let Some(service) = &self.limits.service else { return };
        for step in crate::sync::coordinator::settings_limit_invalidation_plan(&[], provider) {
            let mut scope = RefreshScope::provider(&step.provider);
            if let Some(source) = step.source {
                scope.source = source.to_string();
            }
            if step.clear {
                service.clear(scope.clone(), reason);
            }
            service.refresh(scope, reason);
        }
    }

    /// `persistAntigravityLocalAccount`: the address of the last accepted
    /// local sign-in, so the subscription editor can bind to it later.
    fn remember_antigravity_account(&mut self) {
        use crate::settings::limits::ANTIGRAVITY_LOCAL_ACCOUNT;
        let Some(email) = accepted_antigravity_email(&self.limits.summary) else { return };
        let value = serde_json::json!({ "accountEmail": email });
        let map = &mut self.settings.limits_provider_settings;
        if map.get(ANTIGRAVITY_LOCAL_ACCOUNT) == Some(&value) {
            return;
        }
        map.insert(ANTIGRAVITY_LOCAL_ACCOUNT.into(), value.clone());
        self.limits.prefs = self.limits.prefs.with(ANTIGRAVITY_LOCAL_ACCOUNT, Some(value));
        self.save_settings();
    }

    /// Start the limits runtime on its background thread (not in demo
    /// mode). Snapshots arrive on `self.limits.summary`; probing only runs
    /// while a limits surface is visible (see [`Self::sync_limits_demand`]).
    pub(crate) fn start_limits(&mut self, cx: &mut Context<Self>) {
        // Demo data (no usage source, or `TOKEN_MONITOR_DEMO=1`) gets demo
        // limits too, and never probes real accounts.
        self.limits.prefs = prefs::LimitViewPrefs::load();
        self.limits.motion.reduced = self.limits.prefs.reduce_motion;
        self.limits.home_motion.borrow_mut().reduced = self.limits.prefs.reduce_motion;
        if crate::app::demo_mode_requested() || matches!(self.data, crate::app::DataState::Demo) {
            // `TOKEN_MONITOR_LIMITS_FIXTURE`: a limits snapshot (JSON) to show
            // instead of the built-in demo (layout checks).
            self.limits.summary = std::env::var_os("TOKEN_MONITOR_LIMITS_FIXTURE")
                .and_then(|p| std::fs::read(p).ok())
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                .map(|v| tm_core::limits::normalize_limits_summary(&v))
                .unwrap_or_else(|| tm_core::limits::demo::demo_limits_summary(now_ms()));
            self.limits.received = true;
            return;
        }
        self.load_limit_account_records(cx);
        let registry = std::sync::Arc::new(Registry::builtin());
        let service = LimitsService::start(ServiceOptions {
            registry: registry.clone(),
            config: self.settings.limits_config(),
            env: tm_limits::process_env(),
            resolver: Some(credential_resolver(registry.clone())),
            on_slot_resolved: Some(credential_store::slot_resolved_hook(registry.clone())),
            on_credential_renewed: Some(credential_renewer()),
            snapshot_path: crate::settings::shared_data_dir().map(|d| d.join(SNAPSHOT_FILE)),
            initial_demand: vec![MAIN_DEMAND.into()],
        });
        let updates = service.updates();
        self.limits.service = Some(service);
        self.limits._task = Some(cx.spawn(async move |this, cx| {
            while let Ok(update) = updates.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        match update {
                            LimitsUpdate::Snapshot(summary) => {
                                this.limits.summary = summary;
                                this.remember_antigravity_account();
                                this.limits.received = true;
                                this.refresh_local_display_limits();
                                this.publish_local_device(true);
                                this.record_limit_history(cx);
                            }
                            LimitsUpdate::Event(event) => {
                                use tm_limits::runtime::RuntimeEvent;
                                match event {
                                    RuntimeEvent::ProbeStart { probes, .. }
                                    | RuntimeEvent::ProbeFinish { probes, .. } => {
                                        this.limits.probing = probes.len();
                                        this.limits.refresh.probes = probes;
                                    }
                                    // M8d: `limits-retry-scheduled` in the diagnostic journal.
                                    RuntimeEvent::RetryScheduled { provider, .. } => {
                                        crate::diagnostics::journal::record(
                                            crate::diagnostics::journal::Event {
                                                subsystem: "limits",
                                                code: "limits-retry-scheduled",
                                                provider: Some(&provider),
                                                ..Default::default()
                                            },
                                            this.settings.sync.hub_mode.id(),
                                        );
                                        return;
                                    }
                                }
                            }
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        }));
    }

    /// The entry / settle motion of the Limits view and Home's limits
    /// module as they come on and off screen.
    pub(crate) fn sync_limits_demand(&mut self) {
        // `renderBreakdownChange`: bars grow from zero on the way in.
        let on_view = self.view == View::Limits && !self.settings_open;
        if on_view && !self.limits.on_view {
            self.limits.motion.start_entry();
        } else if !on_view && self.limits.on_view {
            self.limits.motion.settle();
        }
        self.limits.on_view = on_view;
        let on_home = self.view == View::Home && !self.settings_open;
        if on_home && !self.limits.on_home {
            self.limits.home_motion.borrow_mut().start_entry();
        }
        self.limits.on_home = on_home;
    }

    /// Manual refresh of every provider (the refresh button).
    pub(crate) fn refresh_limits(&mut self) {
        if let Some(service) = &self.limits.service {
            service.refresh(RefreshScope::default(), "manual");
        }
    }

    /// `#limitsPanel` (`renderLimits`): one row per provider in order; a
    /// provider with several accounts is a group of account rows; a provider
    /// still waiting for its first reading keeps its last row shape.
    /// M8d: the runtime's `getDiagnostics()` (`None` without a runtime).
    pub(crate) fn limits_diagnostics(&self) -> Option<async_channel::Receiver<tm_limits::runtime::RuntimeDiagnostics>> {
        self.limits.service.as_ref().map(LimitsService::diagnostics)
    }

    pub(crate) fn render_limits(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if !self.settings.limits_enabled || self.settings.limit_providers.as_ref().is_some_and(|list| list.is_empty()) {
            return empty_message(t("settings.views.limitsUnavailable"));
        }
        let now = now_ms();
        self.maybe_fetch_codex_forecast(cx);
        let prefs = self.limits.prefs.clone();
        let local_device = self.settings.device_id.clone().unwrap_or_default();
        let ordered = ordered_limit_providers(self.displayed_limits(), self.settings.limit_providers.as_deref());
        // `desktopLimitRecords` → `applyAccountOrder`.
        let rows: Vec<LimitProvider> =
            ordered.iter().flat_map(|(_, entries)| entries.iter().map(|e| e.as_ref().clone())).collect();
        let accounts = order::apply_account_order(
            rows,
            &order::slot_lists(&prefs),
            &local_device,
            &prefs.account_presentation,
            prefs.mask_emails,
        );
        let mut ids: Vec<&'static str> = ordered.iter().map(|(id, _)| *id).collect();
        // Before the first snapshot every listed provider is pending.
        if !self.limits.received {
            if self.settings.limit_providers.is_none() {
                ids = tm_core::limits::catalog::parse_limit_providers(None)
                    .into_iter()
                    .filter(|id| self.limits.shapes().contains_key(*id))
                    .collect();
            } else {
                ids = tm_core::limits::catalog::parse_limit_providers(self.settings.limit_providers.as_deref());
            }
        }
        if ids.is_empty() {
            return empty_message(t(if self.limits.received { "home.noLimits" } else { "home.limitsInitializing" }));
        }
        // M8c: the plan-cell subscription hover card's inputs.
        let subscription_cards = self.subscription_cards();
        let build = rows::Build {
            cx: nodes::Ctx {
                prefs: &prefs,
                used: self.settings.show_limit_used,
                now,
                show_codex_forecast: prefs.codex_reset_forecast,
            },
            local_device: (!local_device.is_empty()).then(|| local_device.clone()),
            sync_active: self.sync.active(),
            // A layout fixture shows the control too (its clicks settle as
            // deferred: no runtime answers them).
            active_codex: crate::native::tray_layout::active_codex_key(
                &self.limits.summary.providers,
                &self.displayed_limits().providers,
            ),
            can_refresh: self.limits.service.is_some() || std::env::var_os("TOKEN_MONITOR_LIMITS_FIXTURE").is_some(),
            subscriptions: subscription_cards.as_ref(),
        };
        let shapes = self.limits.shapes().clone();
        let models: Vec<(String, rows::RowModel)> = ids
            .iter()
            .filter_map(|id| {
                let entries: Vec<&present::Account> = accounts.iter().filter(|a| a.provider == *id).collect();
                let waiting = entries.iter().any(|e| free_models::is_waiting(e));
                let model = if entries.is_empty() || waiting || !self.limits.received {
                    Some(build.pending(id, shapes.get(*id)))
                } else if entries.len() > 1 {
                    build.group(id, &entries)
                } else {
                    build.solo(id, entries[0])
                };
                model.map(|m| (id.to_string(), m))
            })
            .collect();
        if !self.placeholder_data() {
            self.limits.remember_shapes(rows::shapes_of(&models));
        }
        let hooks = self.limit_history_hooks(cx);
        let forecast = self.forecast_view();
        let mut motion = std::mem::take(&mut self.limits.motion);
        let mut refresh = std::mem::take(&mut self.limits.refresh);
        refresh.next_sync = None;
        let spin_angle = (self.limits.started.elapsed().as_secs_f32() * std::f32::consts::TAU) % std::f32::consts::TAU;
        motion.begin();
        let mut paint = rows::PaintRows {
            icons: self.settings.show_tool_icons,
            hooks: &hooks,
            motion: &mut motion,
            refresh: &mut refresh,
            forecast: &forecast,
            owner: cx.entity().downgrade(),
            spin_angle,
            history_active: self.limits.history.active_key(),
        };
        let nodes: Vec<AnyElement> =
            models.iter().map(|(id, model)| rows::paint_row(model, &format!("limit-row-{id}"), &mut paint)).collect();
        motion.end();
        let animating = motion.animating() || refresh.spinning();
        let next_sync = refresh.next_sync;
        self.limits.motion = motion;
        self.limits.refresh = refresh;
        self.schedule_limit_frames(animating, next_sync, cx);
        div()
            .id("limits-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .pr(px(2.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| this.limit_history_mouse_down(event.position, cx)),
            )
            .children(nodes)
            .into_any_element()
    }

    /// Keep painting while meters move or spinners turn (16 ms), else wake
    /// up when a refresh button changes on its own (`scheduleButtonSync`).
    fn schedule_limit_frames(&mut self, animating: bool, next: Option<std::time::Instant>, cx: &mut Context<Self>) {
        let delay = if animating {
            std::time::Duration::from_millis(16)
        } else if let Some(at) = next {
            at.saturating_duration_since(std::time::Instant::now()) + std::time::Duration::from_millis(5)
        } else {
            self.limits.frame_task = None;
            return;
        };
        self.limits.frame_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |this, cx| {
                this.limits.frame_task = None;
                if this.view == View::Limits {
                    cx.notify();
                }
            });
        }));
    }

    /// A row's refresh button (`accountRefresh.refresh` →
    /// `limits:refresh` with the account scope).
    pub(crate) fn refresh_limit_row(&mut self, row: &present::Account, cx: &mut Context<Self>) {
        let Some(key) = self.limits.refresh.begin(row) else { return };
        match &self.limits.service {
            Some(service) => {
                // The row repaints from the snapshot the probe publishes; the
                // reply says whether one is coming (`limitRefreshOutcome`).
                let reply = service.refresh(rows::refresh_scope(row), "account-panel");
                cx.spawn(async move |this, cx| {
                    let outcome = reply.recv().await.ok();
                    let _ = this.update(cx, |this, cx| {
                        this.limits.refresh.settle(&key, outcome.as_ref());
                        cx.notify();
                    });
                })
                .detach();
            }
            // `limits runtime is not ready`.
            None => self.limits.refresh.settle(&key, Some(&tm_limits::service::RefreshOutcome::Unavailable)),
        }
        cx.notify();
    }
}

/// The feathered account divider (fades out at both ends).
fn feathered_rule() -> AnyElement {
    let line = theme::row_divider();
    let clear = Rgba { a: 0., ..line };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(1.))
        .flex()
        .child(div().h_full().w(relative(0.22)).flex_none().bg(linear_gradient(
            90.,
            linear_color_stop(clear, 0.),
            linear_color_stop(line, 1.),
        )))
        .child(div().h_full().flex_1().bg(line))
        .child(div().h_full().w(relative(0.22)).flex_none().bg(linear_gradient(
            90.,
            linear_color_stop(line, 0.),
            linear_color_stop(clear, 1.),
        )))
        .into_any_element()
}

/// The address of an Antigravity reading taken from the local app.
fn accepted_antigravity_email(summary: &LimitsSummary) -> Option<String> {
    let accepted = |row: &&LimitProvider| {
        row.provider == "antigravity"
            && row.source == "rpc"
            && !row.account_key.is_empty()
            && row.status == LimitStatus::Ok
            && row.account_email.contains('@')
    };
    summary.providers.iter().find(accepted).map(|row| row.account_email.clone())
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob exports its own `test` attribute.
    use super::nodes::window_value;
    use super::{
        LimitStatus, LimitWindow, boundary_text, duration_text, ordered_limit_providers, parse_iso_ms,
        remaining_percent,
    };

    #[test]
    fn the_demo_snapshot_is_dropped_before_the_runtime_starts() {
        let mut state = super::LimitsState::default();
        state.summary = tm_core::limits::demo::demo_limits_summary(1_765_000_000_000);
        state.local_display = Some(state.summary.clone());
        state.received = true;
        state.shapes = Some([("codex".to_string(), vec!["weekly".to_string()])].into());
        state.clear_demo();
        assert!(state.summary.providers.is_empty() && state.local_display.is_none());
        assert!(!state.received, "the view must show the accounts as pending");
        assert!(state.service.is_none());
        assert!(state.shapes().contains_key("codex"), "stored row shapes stay");
    }

    #[test]
    fn only_a_reading_of_the_local_app_names_the_antigravity_account() {
        let email = |source: &str, status: &str, email: &str| {
            super::accepted_antigravity_email(&tm_core::limits::normalize_limits_summary(&serde_json::json!({
                "providers": [{ "provider": "antigravity", "status": status, "source": source,
                    "accountKey": "k", "accountEmail": email }]
            })))
        };
        assert_eq!(email("rpc", "ok", "me@example.com").as_deref(), Some("me@example.com"));
        assert_eq!(email("oauth", "ok", "me@example.com"), None);
        assert_eq!(email("rpc", "ok", "someone"), None);
    }

    #[test]
    fn durations_and_boundaries_follow_upstream() {
        assert_eq!(duration_text(4 * 3_600_000 + 26 * 60_000), "4h 26m");
        assert_eq!(duration_text(3 * 86_400_000 + 5 * 3_600_000), "3d 5h");
        assert_eq!(duration_text(20_000), "<1m");
        let mut w = LimitWindow::new(tm_core::limits::WindowKind::Session);
        w.resets_at = Some("2026-01-01T05:00:00.000Z".into());
        let now = parse_iso_ms("2026-01-01T00:30:00.000Z").unwrap();
        // Words are translated (and the i18n tests switch locale in parallel),
        // so only the locale-independent parts are pinned.
        assert!(boundary_text(&w, now).ends_with(" 4h 30m"));
        w.boundary_kind = Some("expiry".into());
        assert!(boundary_text(&w, now).ends_with(" 4h 30m"));
        let late = parse_iso_ms("2026-01-01T05:00:30.000Z").unwrap();
        w.boundary_kind = Some("mixed".into());
        assert_eq!(boundary_text(&w, late), "Changes now");
        w.used_percent = Some(75.0);
        assert_eq!(remaining_percent(&w), Some(25.0));
        assert!(window_value(&w, 25.0, true, false).starts_with("25% "));
        assert!(window_value(&w, 75.0, true, true).starts_with("75% "));
    }

    /// A retained anonymous `grok:*` identity (re-marked `unavailable` as
    /// not-returned on every refresh) beside the keyed CLI reading: local
    /// mode shows only the account, as upstream's `aggregateLimits` does.
    #[test]
    fn local_display_drops_a_keyless_row_beside_a_configured_account() {
        let snapshot = tm_core::limits::normalize_limits_summary(&serde_json::json!({
            "updatedAt": "2026-12-24T11:44:08.086Z",
            "refreshMs": 300_000,
            "providers": [
                { "provider": "grok", "status": "unavailable", "updatedAt": "2026-12-24T11:44:08.086Z", "windows": [] },
                { "provider": "grok", "accountKey": format!("sha256:{}", "a".repeat(64)), "accountLabel": "SuperGrok",
                  "planLabel": "Free", "status": "ok", "source": "rpc", "sourceDetail": "cli",
                  "updatedAt": "2026-12-24T11:44:01.805Z",
                  "windows": [{ "kind": "weekly", "label": "Weekly", "usedPercent": 5 }] }
            ]
        }));
        assert_eq!(snapshot.providers.len(), 2);
        let now = parse_iso_ms("2026-12-24T11:45:00.000Z").unwrap();
        let shown = super::local_display_limits(&snapshot, "mac".into(), now);
        assert_eq!(shown.providers.len(), 1);
        let row = &shown.providers[0];
        assert_eq!((row.status, row.source.as_str()), (LimitStatus::Ok, "rpc"));
        assert!(row.account_key.starts_with("sha256:"));
        assert_eq!(row.source_device_id, "mac");
        assert!(!row.stale);
        // Recomposed later (a collector tick) with no new snapshot: past two
        // refresh intervals the same reading reads stale (`isProviderStale`).
        let later = parse_iso_ms("2026-12-24T11:54:02.000Z").unwrap();
        let mut keyed = snapshot.clone();
        keyed.providers.retain(|p| !p.account_key.is_empty());
        assert!(super::local_display_limits(&keyed, "mac".into(), later).providers[0].stale);
    }

    #[test]
    fn providers_follow_catalog_order_and_selection() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_765_000_000_000);
        let ordered = ordered_limit_providers(&summary, None);
        let ids: Vec<&str> = ordered.iter().map(|(id, _)| *id).collect();
        assert_eq!(ids, ["claude", "codex", "opencode", "antigravity", "copilot", "gemini"]);
        assert_eq!(ordered[1].1.len(), 2);
        let selection = vec!["kimi".to_string(), "claude".into()];
        let picked = ordered_limit_providers(&summary, Some(&selection));
        assert_eq!(picked[0].0, "kimi");
        assert_eq!(picked[0].1[0].status, LimitStatus::NotConfigured);
    }
}
