//! What the desktop surfaces (edge dock, notch) project from the main
//! window's state, as a key that is cheap to compare on every
//! `TokenMonitor` notify.
//!
//! Upstream repaints these surfaces on stats pushes, settings changes and
//! their own clocks (`main.js` `repaintDockSurfaces` / `pushDockStats`,
//! `edgeDock/controller.js`), never on a renderer repaint. Here the
//! surfaces observe the monitor entity, which notifies on every main-window
//! frame (the Dashboard flow, scrolling, hovers), so each notify compares
//! this key and skips the projection when nothing it reads has moved. The
//! surfaces' one-second clocks still re-project unconditionally, so time
//! (running sessions, rate expiry) and anything outside the key follow.

use std::collections::BTreeMap;

use tm_core::limits::model::LimitsSummary;
use tm_core::subscription::Subscription;

use crate::app::{DataState, TokenMonitor};
use crate::settings::appearance::AppearanceSettings;

/// The scalar inputs (plus the small settings the surfaces read).
#[derive(Clone, PartialEq)]
pub struct Scalars {
    usage_revision: u64,
    data: u8,
    rate_tick: crate::live_rate::TickState,
    rate_burn: bool,
    probing: usize,
    suspended: bool,
    demo: bool,
    history_store: bool,
    sync_active: bool,
    hub_scope: String,
    /// Language and the active number / currency formats.
    formats: (&'static str, String, String),
    utc_offset_secs: i32,
    show_limit_used: bool,
    limits_enabled: bool,
    history_enabled: bool,
    limit_providers: Option<Vec<String>>,
    history_windows: Vec<(String, String)>,
    tray_content: String,
    tray_custom_layout: serde_json::Value,
    appearance: AppearanceSettings,
    session_titles_enabled: bool,
}

impl Scalars {
    fn read(m: &TokenMonitor) -> Self {
        let s = &m.settings;
        let mut history_windows: Vec<(String, String)> =
            s.view_state.limits_history_windows.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        history_windows.sort();
        let (units, locale) = tm_core::compact::active();
        Scalars {
            usage_revision: m.usage_revision,
            data: match m.data {
                DataState::Loading => 0,
                DataState::Live => 1,
                DataState::Demo => 2,
            },
            rate_tick: crate::live_rate::last_tick(),
            rate_burn: m.token_rate_burn(),
            probing: m.limits.probing,
            suspended: m.screen_ui_suspended,
            demo: crate::app::demo_mode_requested(),
            history_store: m.limit_history_store().is_some(),
            sync_active: m.sync.active(),
            hub_scope: crate::views::limits::history::hub_stats_identity(&s.sync),
            formats: (
                crate::i18n::current_language(),
                tm_core::compact::format_tokens(1_234_567.0, units, &locale),
                tm_core::currency::format_active(1_234.5),
            ),
            utc_offset_secs: chrono::Local::now().offset().local_minus_utc(),
            show_limit_used: s.show_limit_used,
            limits_enabled: s.limits_enabled,
            history_enabled: s.history_enabled,
            limit_providers: s.limit_providers.clone(),
            history_windows,
            tray_content: s.window.tray_content.clone(),
            tray_custom_layout: s.window.tray_custom_layout.clone(),
            appearance: s.appearance.clone(),
            session_titles_enabled: s.home.session_titles_enabled,
        }
    }
}

/// Where a surface reads its inputs (the monitor; a fake in tests).
pub trait SurfaceSource {
    fn scalars(&self) -> Scalars;
    fn local_limits(&self) -> &LimitsSummary;
    fn shown_limits(&self) -> &LimitsSummary;
    fn subscription_list(&self) -> &[Subscription];
    fn subscription_rates(&self) -> &BTreeMap<String, f64>;
}

impl SurfaceSource for TokenMonitor {
    fn scalars(&self) -> Scalars {
        Scalars::read(self)
    }
    fn local_limits(&self) -> &LimitsSummary {
        &self.limits.summary
    }
    fn shown_limits(&self) -> &LimitsSummary {
        self.displayed_limits()
    }
    fn subscription_list(&self) -> &[Subscription] {
        &self.subscriptions.list
    }
    fn subscription_rates(&self) -> &BTreeMap<String, f64> {
        &self.subscriptions.rates
    }
}

/// The surfaces' inputs as last projected.
#[derive(Clone)]
pub struct SurfaceKey {
    scalars: Scalars,
    local_limits: LimitsSummary,
    shown_limits: LimitsSummary,
    subscriptions: Vec<Subscription>,
    rates: BTreeMap<String, f64>,
}

impl SurfaceKey {
    /// The key for `m` now.
    pub fn read(m: &impl SurfaceSource) -> Self {
        SurfaceKey {
            scalars: m.scalars(),
            local_limits: m.local_limits().clone(),
            shown_limits: m.shown_limits().clone(),
            subscriptions: m.subscription_list().to_vec(),
            rates: m.subscription_rates().clone(),
        }
    }

    /// Whether `m` still projects to what this key captured (compares the
    /// large parts in place, without cloning them).
    pub fn matches(&self, m: &impl SurfaceSource) -> bool {
        self.scalars == m.scalars()
            && self.local_limits == *m.local_limits()
            && self.shown_limits == *m.shown_limits()
            && self.subscriptions == m.subscription_list()
            && self.rates == *m.subscription_rates()
    }
}

/// Re-projection gate: `force` (clock, first sync, own state changed) always
/// passes; a notify passes only when the inputs moved. `S` is the surface's
/// own settings.
pub struct SyncGate<S> {
    last: Option<(SurfaceKey, S)>,
}

impl<S> Default for SyncGate<S> {
    fn default() -> Self {
        SyncGate { last: None }
    }
}

impl<S: PartialEq + Clone> SyncGate<S> {
    pub fn should_sync(&mut self, m: &impl SurfaceSource, own: &S, force: bool) -> bool {
        let unchanged = self.last.as_ref().is_some_and(|(k, s)| s == own && k.matches(m));
        if !unchanged {
            self.last = Some((SurfaceKey::read(m), own.clone()));
        }
        force || !unchanged
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fake {
        titles: bool,
        usage_revision: u64,
        rate_tick: crate::live_rate::TickState,
        limits: LimitsSummary,
        subscriptions: Vec<Subscription>,
        rates: BTreeMap<String, f64>,
    }

    impl SurfaceSource for Fake {
        fn scalars(&self) -> Scalars {
            Scalars {
                usage_revision: self.usage_revision,
                data: 1,
                rate_tick: self.rate_tick,
                rate_burn: false,
                probing: 0,
                suspended: false,
                demo: false,
                history_store: false,
                sync_active: false,
                hub_scope: String::new(),
                formats: ("en", "1.2M".into(), "$1,234.50".into()),
                utc_offset_secs: 0,
                show_limit_used: false,
                limits_enabled: true,
                history_enabled: true,
                limit_providers: None,
                history_windows: Vec::new(),
                tray_content: String::new(),
                tray_custom_layout: serde_json::Value::Null,
                appearance: AppearanceSettings::default(),
                session_titles_enabled: self.titles,
            }
        }
        fn local_limits(&self) -> &LimitsSummary {
            &self.limits
        }
        fn shown_limits(&self) -> &LimitsSummary {
            &self.limits
        }
        fn subscription_list(&self) -> &[Subscription] {
            &self.subscriptions
        }
        fn subscription_rates(&self) -> &BTreeMap<String, f64> {
            &self.rates
        }
    }

    fn fake() -> Fake {
        Fake {
            titles: true,
            usage_revision: 1,
            rate_tick: None,
            limits: LimitsSummary::default(),
            subscriptions: Vec::new(),
            rates: BTreeMap::new(),
        }
    }

    #[::core::prelude::v1::test]
    fn an_unrelated_notify_skips_and_a_stats_change_syncs() {
        let mut gate = SyncGate::<u8>::default();
        let mut m = fake();
        assert!(gate.should_sync(&m, &0, false), "the first look projects");
        // A repaint (Dashboard frame, scroll, hover) moves nothing it reads.
        assert!(!gate.should_sync(&m, &0, false));
        assert!(!gate.should_sync(&m, &0, false));
        // A stats push bumps the usage revision.
        m.usage_revision += 1;
        assert!(gate.should_sync(&m, &0, false));
        assert!(!gate.should_sync(&m, &0, false));
        // A limits refresh, a live-rate tick, a settings change.
        m.limits.updated_at = Some("2026-12-25T00:00:00Z".into());
        assert!(gate.should_sync(&m, &0, false));
        m.rate_tick = Some(((Some((7, false)), Some(1)), (None, None), 0));
        assert!(gate.should_sync(&m, &0, false));
        assert!(gate.should_sync(&m, &1, false));
        m.rates.insert("EUR".into(), 0.9);
        assert!(gate.should_sync(&m, &1, false));
        // Hiding the session titles does not wait for the next collection.
        m.titles = false;
        assert!(gate.should_sync(&m, &1, false));
        assert!(!gate.should_sync(&m, &1, false));
        // The clock always re-projects.
        assert!(gate.should_sync(&m, &1, true));
    }
}
