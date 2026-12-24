//! Manual subscription records (M8c): the data, its storage and sync, and
//! the wording shared by every surface. Views live in
//! `views/subscriptions.rs` (Subscriptions view + Home module),
//! `subscriptions/editor.rs` (the add/edit sheet), `dashboard/subscriptions.rs`
//! (Dashboard tab + drawer) and `views/limits/subscription_card.rs` (the
//! plan-cell hover card).

pub mod demo;
pub mod editor;
pub mod limits_card;
pub mod settings_section;
pub mod store;
pub mod text;
pub mod ui;

use std::collections::BTreeMap;

use gpui_kit::*;
use serde_json::Value;
use tm_core::subscription::{self as model, Fx, Subscription};

use crate::app::TokenMonitor;
use crate::settings::sync::HubMode;
use store::{Source, Store, Target};

/// `state.subscriptions*` on the main window.
pub struct SubscriptionsState {
    pub store: Store,
    /// The parsed list the views read, rebuilt when the store changes.
    pub list: Vec<Subscription>,
    pub snapshot: store::Snapshot,
    seen_revision: u64,
    seen_target: String,
    /// The last write's error key (shown by the editor / orphan banner).
    pub error: Option<&'static str>,
    pub busy: bool,
    /// Effective USD → code rates (`currency.configureRates`).
    pub rates: BTreeMap<String, f64>,
    pub editor: Option<editor::EditorState>,
    /// The Subscriptions view's per-viewer state.
    pub view: crate::views::subscriptions::ViewState,
    /// `lastIcloudStatusState`
    last_icloud_state: String,
    /// The Dashboard tab's `viewState`.
    pub dash: crate::dashboard::subscriptions::DashState,
}

impl Default for SubscriptionsState {
    fn default() -> Self {
        let store = if crate::app::demo_mode_requested() {
            Store::memory(demo::records(&model::today_string()))
        } else {
            Store::load(crate::settings::shared_data_dir().as_deref())
        };
        SubscriptionsState {
            store,
            list: Vec::new(),
            snapshot: store::Snapshot::default(),
            seen_revision: u64::MAX,
            seen_target: String::from("\u{0}"),
            error: None,
            busy: false,
            rates: tm_core::currency::CURRENCIES.iter().map(|c| (c.code.to_string(), c.rate)).collect(),
            editor: None,
            view: Default::default(),
            last_icloud_state: String::new(),
            dash: Default::default(),
        }
    }
}

impl SubscriptionsState {
    pub fn fx(&self) -> Fx<'_> {
        Fx::Rates(&self.rates)
    }
}

/// `resolveEffectiveRates(rateCache.rates, settings.currencyRates)`.
pub fn effective_rates(settings: &crate::settings::Settings) -> BTreeMap<String, f64> {
    let live: BTreeMap<String, f64> = crate::settings::cached_exchange_rates()
        .map(|(rates, _)| rates.iter().filter_map(|(k, v)| v.as_f64().map(|r| (k.clone(), r))).collect())
        .unwrap_or_default();
    tm_core::currency::resolve_effective_rates(&live, &settings.currency_rates)
}

/// `currentHubIdentity()` for a mode.
pub fn hub_identity(sync: &crate::settings::sync::SyncSettings) -> String {
    match sync.hub_mode {
        HubMode::Icloud => "icloud".into(),
        HubMode::Host => format!("http://127.0.0.1:{}", sync.hub_host_port),
        HubMode::Client => sync.hub_url.trim().trim_end_matches('/').to_string(),
        HubMode::Local => String::new(),
    }
}

impl TokenMonitor {
    /// The hub and transport subscriptions use right now.
    pub(crate) fn subscription_target(&self) -> Target {
        let shared = self.settings.sync.hub_mode.is_shared();
        let source = if shared && !crate::app::demo_mode_requested() {
            self.subscription_source()
        } else if shared {
            Source::Unavailable
        } else {
            Source::Local
        };
        Target { hub: hub_identity(&self.settings.sync), shared, source }
    }

    /// Re-read the store into the parsed list when it changed.
    pub(crate) fn sync_subscription_list(&mut self) {
        let target = self.subscription_target();
        let revision = self.subscriptions.store.revision();
        let key = format!("{}|{}", target.hub, target.shared);
        let (code, rate) = tm_core::currency::active();
        if self.subscriptions.rates.get(code).copied() != Some(rate) {
            self.subscriptions.rates = effective_rates(&self.settings);
        }
        if revision == self.subscriptions.seen_revision && key == self.subscriptions.seen_target {
            return;
        }
        self.subscriptions.seen_revision = revision;
        self.subscriptions.seen_target = key;
        let snapshot = self.subscriptions.store.snapshot(&target);
        self.subscriptions.list =
            model::parse_subscriptions(Some(&Value::Array(snapshot.subscriptions.clone())), Fx::Codes);
        self.subscriptions.snapshot = snapshot;
    }

    /// A closure answering `currentHubIdentity()` from a background thread.
    fn hub_probe(&self) -> impl Fn() -> String + Send + Sync + 'static {
        let hub = hub_identity(&self.settings.sync);
        move || hub.clone()
    }

    /// `subscriptionsRuntime.refresh({ seedFromLocal })`.
    pub(crate) fn refresh_subscriptions(&mut self, seed: bool, cx: &mut Context<Self>) {
        let target = self.subscription_target();
        if !target.shared || matches!(target.source, Source::Unavailable) {
            self.sync_subscription_list();
            return;
        }
        let store = self.subscriptions.store.clone();
        let probe = self.hub_probe();
        let task = cx.background_executor().spawn(async move { store.refresh(&target, &probe, seed) });
        cx.spawn(async move |this, cx| {
            let changed = task.await;
            if changed {
                let _ = this.update(cx, |this, cx| {
                    this.sync_subscription_list();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// A stats frame (`maybeAdoptSharedSubscriptionRevision`).
    pub(crate) fn subscriptions_on_stats(&mut self, stats: &Value, cx: &mut Context<Self>) {
        let target = self.subscription_target();
        if !target.shared || matches!(target.source, Source::Unavailable | Source::Icloud(_)) {
            return;
        }
        let store = self.subscriptions.store.clone();
        let probe = self.hub_probe();
        let stats = stats.clone();
        let task = cx.background_executor().spawn(async move { store.maybe_adopt_revision(&stats, &target, &probe) });
        cx.spawn(async move |this, cx| {
            if task.await {
                let _ = this.update(cx, |this, cx| {
                    this.sync_subscription_list();
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// An iCloud reconciliation may have discovered a newer list
    /// (`receiveCloud`).
    pub(crate) fn subscriptions_on_icloud(&mut self, cx: &mut Context<Self>) {
        let Source::Icloud(runtime) = self.subscription_source() else { return };
        if let Some(doc) = runtime.subscriptions()
            && self.subscriptions.store.receive_cloud(&doc)
        {
            self.sync_subscription_list();
            cx.notify();
        }
        // `onStatus`: once iCloud connects after a reconciliation that found
        // no document, reconcile the shared list (seeding it from local).
        let status = runtime.status();
        let changed = status.state != self.subscriptions.last_icloud_state;
        self.subscriptions.last_icloud_state = status.state.clone();
        if status.state == "available"
            && changed
            && !status.last_successful_reconciliation.is_empty()
            && !self.subscriptions.store.has_cloud_document()
        {
            self.refresh_subscriptions(true, cx);
        }
    }

    /// `subscriptions:save` — write the whole list on the version the form
    /// opened on. `done(Ok)` closes the editor; an error keeps it open.
    pub(crate) fn save_subscriptions(
        &mut self,
        list: Vec<Value>,
        base_hub: String,
        base_version: String,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut TokenMonitor, Result<(), String>, &mut Context<Self>) + 'static,
    ) {
        let target = self.subscription_target();
        let store = self.subscriptions.store.clone();
        let probe = self.hub_probe();
        self.subscriptions.busy = true;
        self.subscriptions.error = None;
        let task = cx
            .background_executor()
            .spawn(async move { store.save_list(&target, &probe, list, &base_hub, &base_version) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.subscriptions.busy = false;
                this.subscriptions.error = result.as_ref().err().map(|c| text::write_error_key(c));
                this.sync_subscription_list();
                done(this, result, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// `subscriptions:adoptOrphans` / `subscriptions:discardOrphans`.
    pub(crate) fn decide_orphaned_subscriptions(&mut self, adopt: bool, cx: &mut Context<Self>) {
        let target = self.subscription_target();
        let store = self.subscriptions.store.clone();
        let probe = self.hub_probe();
        self.subscriptions.busy = true;
        let task = cx.background_executor().spawn(async move { store.decide(&target, &probe, adopt) });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                this.subscriptions.busy = false;
                this.subscriptions.error = result.err().map(|c| text::write_error_key(&c));
                this.sync_subscription_list();
                cx.notify();
            });
        })
        .detach();
    }

    /// Every account the limits page renders, this device's first
    /// (`limitProvidersForSubscriptions` / `subscriptionDisplayAccounts`),
    /// as the JSON rows the binding ladder reads.
    pub(crate) fn subscription_accounts(&self) -> Vec<Value> {
        let mut out: Vec<Value> = Vec::new();
        // This device's raw rows, then `state.stats.limits.providers` (the
        // aggregate, in local mode too) — app.js:3819-3827.
        for p in self.limits.summary.providers.iter().chain(&self.displayed_limits().providers) {
            let Ok(v) = serde_json::to_value(p) else { continue };
            let same = |o: &Value| {
                o.get("provider") == v.get("provider")
                    && (o.get("accountKey").and_then(Value::as_str).is_some_and(|k| !k.is_empty())
                        && o.get("accountKey") == v.get("accountKey"))
            };
            if !out.iter().any(same) {
                out.push(v);
            }
        }
        out
    }

    /// `maskLimitAccountEmails`
    pub(crate) fn subscription_mask_emails(&self) -> bool {
        self.limits.prefs.mask_emails
    }

    /// `subscriptionRowAccountLabel`: the bound account's title, or the
    /// manual account name (`manualSubscriptionAccountLabel`).
    pub(crate) fn subscription_account_label(&self, s: &Subscription, account: Option<&Value>) -> String {
        let mask = self.subscription_mask_emails();
        let masked = |v: &str| crate::views::limits::present::mask_email_name(v, mask);
        if !s.is_bound() {
            return masked(s.custom_account_name.trim());
        }
        let field = |key: &str, fallback: &str| {
            account
                .and_then(|a| a.get(key))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|v| !v.is_empty())
                .map_or_else(|| fallback.to_string(), str::to_string)
        };
        let name = field("accountName", &s.binding.profile_name);
        let email = field("accountEmail", &s.binding.account_email);
        if !email.is_empty() {
            let visible = if mask { crate::views::limits::present::mask_email_address(&email) } else { email };
            return visible;
        }
        name
    }

    /// `subscriptionRecordTitle`
    pub(crate) fn subscription_record_title(&self, s: &Subscription, account: Option<&Value>, today: &str) -> String {
        let plan = model::current_period(s, today).map_or(s.plan_name.clone(), |p| p.plan_name.clone());
        text::record_row_title(s, &self.subscription_account_label(s, account), &plan)
    }
}
