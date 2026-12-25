//! Manual subscription records (M8c): the data, its storage and sync, and
//! the wording shared by every surface. Views live in
//! `views/subscriptions.rs` (Subscriptions view + Home module),
//! `subscriptions/editor.rs` (the add/edit sheet), `dashboard/subscriptions.rs`
//! (Dashboard tab + drawer) and `views/limits/subscription_card.rs` (the
//! plan-cell hover card).

pub mod accounts;
pub mod demo;
pub mod editor;
pub mod limits_card;
pub mod settings_section;
pub(crate) mod sheet;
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
    /// The sheet around it, and the controls that open it.
    pub(crate) frame: sheet::SheetFrame,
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
            frame: Default::default(),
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
        // This device's raw rows, then `state.stats.limits.providers` (the
        // aggregate, in local mode too) — app.js:3819-3827.
        let rows = self.limits.summary.providers.iter().chain(&self.displayed_limits().providers);
        let rows = rows.filter(|p| !tm_core::limits::catalog::is_model_list(&p.provider));
        accounts::dedupe_accounts(rows.filter_map(|p| serde_json::to_value(p).ok()).collect())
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
        use crate::views::limits::{order, present};
        let slots = order::slot_lists(&self.limits.prefs);
        let Some(identity) = subscription_identity(&self.limits.prefs, s, account, &slots) else {
            return String::new();
        };
        // `groupSubscriptionAccountPeers`: the service's other bound accounts,
        // told apart when two would read the same.
        let others = |r: &&Subscription| r.id != s.id && r.provider == s.provider && r.is_bound();
        let mut peers: Vec<present::Account> = Vec::new();
        let mut index = 0;
        if self.subscriptions.list.iter().any(|r| others(&r)) {
            let accounts = self.subscription_accounts();
            let mut found: Vec<(Option<&Value>, String)> = Vec::new();
            for r in self.subscriptions.list.iter().filter(|r| r.id == s.id || others(r)) {
                let matched = model::match_provider_account(r, &accounts);
                let b = &r.binding;
                let key = if b.account_key.is_empty() {
                    format!("\0{}\0{}", b.account_email, b.profile_name)
                } else {
                    b.account_key.clone()
                };
                let at = found.iter().position(|(seen, seen_key)| match (seen, matched) {
                    (Some(a), Some(b)) => accounts::same_account(a, b),
                    _ => *seen_key == key,
                });
                if r.id == s.id {
                    index = at.unwrap_or(found.len());
                }
                if at.is_none()
                    && let Some(identity) = subscription_identity(&self.limits.prefs, r, matched, &slots)
                {
                    found.push((matched, key));
                    peers.push(identity);
                }
            }
        }
        let peers: Vec<&present::Account> =
            peers.iter().enumerate().map(|(i, peer)| if i == index { &identity } else { peer }).collect();
        present::account_title_label(&identity, &peers, mask, index)
    }

    /// `subscriptionRecordTitle`
    pub(crate) fn subscription_record_title(&self, s: &Subscription, account: Option<&Value>, today: &str) -> String {
        let plan = model::current_period(s, today).map_or(s.plan_name.clone(), |p| p.plan_name.clone());
        text::record_row_title(s, &self.subscription_account_label(s, account), &plan)
    }
}

/// `subscriptionAccountIdentity`: the account a record is paid from, by
/// the name the user gave it in Limits; a name cleared there does not
/// come back from the binding.
fn subscription_identity(
    prefs: &crate::views::limits::prefs::LimitViewPrefs,
    s: &Subscription,
    account: Option<&Value>,
    slots: &BTreeMap<String, Vec<crate::views::limits::order::SlotRef>>,
) -> Option<crate::views::limits::present::Account> {
    use crate::views::limits::order::apply_account_order;
    let named = |row: &Value| {
        let row = tm_core::limits::model::normalize_limit_provider(row)?;
        apply_account_order(vec![row], slots, "", &prefs.account_presentation, prefs.mask_emails).into_iter().next()
    };
    let b = &s.binding;
    let saved = serde_json::json!({"provider": s.provider, "status": "notConfigured", "windows": [],
        "accountKey": b.account_key, "accountEmail": b.account_email, "accountName": b.profile_name});
    let Some(account) = account else {
        let mut identity = named(&saved)?;
        if identity.name_cleared {
            identity.row.account_name.clear();
        }
        return Some(identity);
    };
    let mut identity = named(account)?;
    let rotated = identity.display_name.is_empty()
        && !b.account_key.is_empty()
        && b.account_key != identity.account_key
        && named(&saved).is_some_and(|old| old.name_cleared);
    if identity.account_name.is_empty() && !identity.name_cleared && !rotated {
        identity.row.account_name = b.profile_name.clone();
    }
    if identity.account_email.is_empty() {
        identity.row.account_email = b.account_email.clone();
    }
    Some(identity)
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI's glob exports its own `test` attribute.
    use super::{BTreeMap, model, subscription_identity};
    use crate::views::limits::prefs::LimitViewPrefs;
    use serde_json::{Value, json};

    /// The name shown for a record saved as "Old name" on key `old`, whose
    /// account now goes by `live` (or is gone), with these names in Limits.
    fn name(labels: Value, live: Option<Value>) -> (String, String) {
        let settings = json!({"limitAccountPresentation": {"codex": {"labels": labels}}});
        let prefs = LimitViewPrefs::from_json(settings.as_object().unwrap());
        let records = json!([{"id": "a", "provider": "codex", "planName": "Pro", "amountMinor": 100, "currency": "USD",
            "startDate": "2026-01-01", "autoRenew": true,
            "binding": {"accountKey": "old", "accountEmail": "me@example.com", "profileName": "Old name"}}]);
        let list = model::parse_subscriptions(Some(&records), model::Fx::Codes);
        let identity = subscription_identity(&prefs, &list[0], live.as_ref(), &BTreeMap::default()).unwrap();
        assert_eq!(identity.account_email, "me@example.com");
        (identity.display_name.clone(), identity.account_name.clone())
    }

    #[test]
    fn a_name_cleared_in_limits_does_not_come_back_from_the_binding() {
        let row = |key: &str| Some(json!({"provider": "codex", "accountKey": key, "status": "ok"}));
        let kept = (String::new(), "Old name".to_string());
        let gone = (String::new(), String::new());
        assert_eq!(name(json!({}), row("old")), kept);
        assert_eq!(name(json!({}), None), kept);
        assert_eq!(name(json!({"old": ""}), row("old")), gone);
        assert_eq!(name(json!({"old": ""}), None), gone);
        // The key rotated: cleared under the one it had.
        assert_eq!(name(json!({"old": ""}), row("new")), gone);
        assert_eq!(name(json!({"old": "", "new": "Work"}), row("new")).0, "Work");
    }
}
