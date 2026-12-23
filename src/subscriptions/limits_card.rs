//! The Limits plan-cell subscription hover card — port of upstream
//! `renderer/limits/windowsView.js:1477–1904` (`subscriptionsForProvider`,
//! `subscriptionsForProviderGroup`, `subscriptionPlanTooltipRows`,
//! `topUpTooltipRows`, `topUpRollupRows`, `subscriptionGroupTooltipRows`,
//! `subscriptionCardForRow`). Rows land in the Limits detail tooltip as
//! label | value pairs, separators between blocks.

use std::collections::BTreeMap;

use serde_json::Value;
use tm_core::limits::model::LimitProvider;
use tm_core::subscription::{self as model, Fx, Subscription};

use crate::i18n::{t, t_with};
use crate::subscriptions::text as st;
use crate::views::limits::nodes::Entry;

/// Everything the card reads, gathered once per Limits render.
pub(crate) struct SubscriptionCards {
    pub list: Vec<Subscription>,
    pub accounts: Vec<Value>,
    pub rates: BTreeMap<String, f64>,
    /// `monthClientCosts`
    pub month_client_costs: BTreeMap<String, f64>,
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

/// `accountIdentity.sameAccount(account, provider)`.
fn same_account(account: &Value, p: &LimitProvider) -> bool {
    if s(account, "provider").to_lowercase() != p.provider.to_lowercase() {
        return false;
    }
    let mut keys: Vec<String> = vec![s(account, "accountKey"), s(account, "webAccountKey")];
    keys.extend(
        account
            .get("accountKeyAliases")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_string)),
    );
    keys.retain(|k| !k.is_empty());
    let own = p.account_key.trim();
    if !keys.is_empty() || !own.is_empty() {
        return !own.is_empty() && keys.iter().any(|k| k == own);
    }
    let email = if s(account, "accountEmail").is_empty() { s(account, "email") } else { s(account, "accountEmail") };
    email.eq_ignore_ascii_case(p.account_email.trim()) && s(account, "accountName") == p.account_name.trim()
}

impl SubscriptionCards {
    fn fx(&self) -> Fx<'_> {
        Fx::Rates(&self.rates)
    }

    fn cost(usd: f64) -> String {
        tm_core::currency::format_active(usd)
    }

    /// `subscriptionUsageCostUsd`
    fn usage_cost_usd(&self, provider: &str) -> Option<f64> {
        crate::views::subscriptions::month_usage(provider, &self.month_client_costs)
    }

    /// `subscriptionsForProvider`: bound records on this account, plan first.
    fn for_provider(&self, p: &LimitProvider) -> Vec<&Subscription> {
        let id = p.provider.to_lowercase();
        let mut out: Vec<&Subscription> = self
            .list
            .iter()
            .filter(|sub| sub.provider == id && sub.is_bound())
            .filter(|sub| model::match_provider_account(sub, &self.accounts).is_some_and(|a| same_account(a, p)))
            .collect();
        out.sort_by_key(|sub| sub.is_top_up());
        out
    }

    /// `subscriptionsForProviderGroup`: records narrowed to the drawn accounts.
    fn for_group(&self, provider: &str, drawn: &[&LimitProvider]) -> Vec<(&Subscription, Option<Value>)> {
        let id = provider.to_lowercase();
        self.list
            .iter()
            .filter(|sub| sub.provider == id)
            .map(|sub| (sub, model::match_provider_account(sub, &self.accounts).cloned()))
            .filter(|(_, account)| account.as_ref().is_none_or(|a| drawn.iter().any(|p| same_account(a, p))))
            .collect()
    }

    fn rows(&self, sub: &Subscription, provider: Option<&LimitProvider>, include_rollup: bool) -> Vec<Entry> {
        let today = model::today_string();
        if sub.is_top_up() {
            self.top_up_rows(sub, provider, &today, include_rollup)
        } else {
            self.plan_rows(sub, &today, include_rollup)
        }
    }

    /// `subscriptionPlanTooltipRows`
    fn plan_rows(&self, sub: &Subscription, today: &str, include_rollup: bool) -> Vec<Entry> {
        let mut rows = Vec::new();
        let (cur, amount, interval, count) = model::current_period(sub, today)
            .map_or((sub.currency.clone(), sub.amount_minor, sub.interval, sub.interval_count), |p| {
                (p.currency.clone(), p.amount(), p.interval, p.interval_count)
            });
        let price =
            format!("{} / {}", st::units_text(&cur, model::amount_units(amount)), st::cadence_text(interval, count));
        rows.push(Entry::row(&[&t("subscription.tooltip.price"), &price]));
        let end = model::coverage_end_date(sub, today);
        let days = model::days_until_renewal(sub, today);
        let when =
            t(if sub.auto_renew { "subscription.tooltip.nextCharge" } else { "subscription.tooltip.validUntil" });
        let suffix = days.map_or(String::new(), |d| {
            format!(" · {}", if d < 0 { t("subscription.tooltip.expired").to_string() } else { st::days_text(d) })
        });
        rows.push(Entry::row(&[&when, &format!("{}{suffix}", st::date_text(&end))]));
        if !sub.auto_renew {
            rows.push(Entry::row(&[&t("subscription.tooltip.autoRenew"), &t("subscription.tooltip.autoRenewOff")]));
        }
        rows.push(Entry::row(&[&t("subscription.tooltip.subscribed"), &st::elapsed_text(self.fx(), sub, today, "")]));
        if !sub.note.is_empty() {
            rows.push(Entry::row(&[&t("settings.subscriptions.noteField"), &sub.note]));
        }
        if !include_rollup {
            return rows;
        }
        let Some(usage) = self.usage_cost_usd(&sub.provider) else { return rows };
        let refs: Vec<&Subscription> = self.list.iter().collect();
        let (n, monthly) = model::provider_rollup(&refs, &sub.provider, self.fx(), today);
        let Some(multiple) = model::value_multiple(monthly, usage) else { return rows };
        rows.push(separator());
        if n > 1 {
            rows.push(Entry::row(&[
                &t_with("subscription.tooltip.providerTotal", &[("provider", &st::provider_label(&sub.provider))]),
                &t_with(
                    "subscription.tooltip.providerTotalValue",
                    &[("count", &n.to_string()), ("total", &Self::cost(monthly))],
                ),
            ]));
        }
        let all = if n > 1 { format!(" · {}", t("subscription.tooltip.allAccounts")) } else { String::new() };
        rows.push(Entry::row(&[&t("subscription.tooltip.monthUsage"), &format!("≈ {}{all}", Self::cost(usage))]));
        rows.push(Entry::row(&[&t("subscription.tooltip.valueMultiple"), &format!("{multiple:.1}×")]));
        rows
    }

    /// `topUpTooltipRows`
    fn top_up_rows(
        &self,
        sub: &Subscription,
        provider: Option<&LimitProvider>,
        today: &str,
        include_rollup: bool,
    ) -> Vec<Entry> {
        let mut rows = Vec::new();
        if let Some(last) = model::last_top_up(sub) {
            rows.push(Entry::row(&[
                &t("subscription.tooltip.lastTopUp"),
                &format!("{} · {}", st::date_text(&last.date), st::top_up_entry_detail_text(sub, last)),
            ]));
        }
        let month = model::top_up_month_minor(sub, today);
        if month > 0 {
            rows.push(Entry::row(&[&t("subscription.tooltip.topUpMonth"), &st::minor_text(&sub.currency, month)]));
        }
        if sub.top_ups.len() > 1 {
            rows.push(Entry::row(&[
                &t("subscription.tooltip.topUpTotal"),
                &format!(
                    "{} · {}",
                    st::minor_text(&sub.currency, model::top_up_total_minor(sub)),
                    t_with("subscription.tooltip.topUpCount", &[("count", &sub.top_ups.len().to_string())])
                ),
            ]));
        }
        if !sub.note.is_empty() {
            rows.push(Entry::row(&[&t("settings.subscriptions.noteField"), &sub.note]));
        }
        // The live balance (a credits window) and its projection.
        let credits = provider.and_then(|p| {
            let value = serde_json::to_value(p).ok()?;
            let win = value
                .get("windows")?
                .as_array()?
                .iter()
                .find(|w| w.get("metric").and_then(Value::as_str) == Some("credits"))?
                .clone();
            let amount = win.get("remaining").or_else(|| win.get("amount")).and_then(Value::as_f64)?;
            let currency = win
                .get("currency")
                .and_then(Value::as_str)
                .or_else(|| value.get("balance").and_then(|b| b.get("currency")).and_then(Value::as_str))
                .unwrap_or(&sub.currency)
                .to_string();
            Some((amount, currency))
        });
        if let Some((balance, currency)) = credits {
            let money = |v: f64| {
                if model::is_money_currency(&currency, self.fx()) {
                    st::units_text(&currency, v)
                } else {
                    format!("{v:.2} {currency}")
                }
            };
            rows.push(Entry::row(&[&t("subscription.tooltip.balance"), &money(balance)]));
            if let Some(p) =
                model::top_up_projection(sub, Some(balance), today, &currency, self.fx()).filter(|p| p.daily_burn > 0.)
            {
                rows.push(Entry::row(&[
                    &t("subscription.tooltip.burnRate"),
                    &t_with("subscription.tooltip.perDay", &[("amount", &money(p.daily_burn))]),
                ]));
                if !p.exhaust_date.is_empty() {
                    rows.push(Entry::row(&[
                        &t("subscription.tooltip.exhausts"),
                        &format!(
                            "{} · {}",
                            st::date_text(&p.exhaust_date),
                            st::days_text(p.days_remaining.unwrap_or(0))
                        ),
                    ]));
                }
            }
        }
        // `topUpRollupRows`
        if include_rollup && let Some(usage) = self.usage_cost_usd(&sub.provider) {
            let refs: Vec<&Subscription> = self.list.iter().collect();
            let (_, monthly) = model::provider_rollup(&refs, &sub.provider, self.fx(), today);
            if let Some(multiple) = model::value_multiple(monthly, usage) {
                rows.push(separator());
                rows.push(Entry::row(&[&t("subscription.tooltip.monthUsage"), &format!("≈ {}", Self::cost(usage))]));
                rows.push(Entry::row(&[&t("subscription.tooltip.valueMultiple"), &format!("{multiple:.1}×")]));
            }
        }
        rows
    }

    /// `subscriptionGroupTooltipRows`
    fn group_rows(&self, provider: &str) -> Vec<Entry> {
        let today = model::today_string();
        let refs: Vec<&Subscription> = self.list.iter().collect();
        let (n, monthly) = model::provider_rollup(&refs, provider, self.fx(), &today);
        let mut rows = vec![Entry::row(&[
            &t_with("subscription.tooltip.providerTotal", &[("provider", &st::provider_label(provider))]),
            &t_with(
                "subscription.tooltip.providerTotalValue",
                &[("count", &n.to_string()), ("total", &Self::cost(monthly))],
            ),
        ])];
        let Some(usage) = self.usage_cost_usd(provider) else { return rows };
        rows.push(separator());
        rows.push(Entry::row(&[
            &t("subscription.tooltip.monthUsage"),
            &format!("≈ {} · {}", Self::cost(usage), t("subscription.tooltip.allAccounts")),
        ]));
        if let Some(multiple) = model::value_multiple(monthly, usage) {
            rows.push(Entry::row(&[&t("subscription.tooltip.valueMultiple"), &format!("{multiple:.1}×")]));
        }
        rows
    }

    /// `subscriptionCardForRow` for an account row (`include_rollup` on a
    /// solo row, off for a group member).
    pub(crate) fn for_row(&self, p: &LimitProvider, include_rollup: bool) -> Vec<Entry> {
        let matched = self.for_provider(p);
        match matched.as_slice() {
            [] => Vec::new(),
            [one] => self.rows(one, Some(p), include_rollup),
            _ => {
                let today = model::today_string();
                let mut rows = Vec::new();
                for (i, sub) in matched.iter().enumerate() {
                    if i > 0 {
                        rows.push(separator());
                    }
                    let label = if sub.is_top_up() {
                        t("settings.subscriptions.kindTopUp").to_string()
                    } else {
                        model::current_period(sub, &today)
                            .map(|p| p.plan_name.clone())
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| t("settings.subscriptions.kindSubscription").to_string())
                    };
                    rows.push(Entry::Full { text: label, caption: false, heading: true, separated: false });
                    rows.extend(self.rows(sub, Some(p), include_rollup && i + 1 == matched.len()));
                }
                rows
            }
        }
    }

    /// `subscriptionCardForRow` for a group header.
    pub(crate) fn for_group_header(&self, provider: &str, drawn: &[&LimitProvider]) -> Vec<Entry> {
        let entries = self.for_group(provider, drawn);
        match entries.as_slice() {
            [] => Vec::new(),
            [(sub, account)] => {
                let p = account.as_ref().and_then(|a| serde_json::from_value::<LimitProvider>(a.clone()).ok());
                self.rows(sub, p.as_ref().or(drawn.first().copied()), true)
            }
            _ => self.group_rows(provider),
        }
    }
}

fn separator() -> Entry {
    Entry::Full { text: String::new(), caption: false, heading: false, separated: true }
}

impl crate::app::TokenMonitor {
    /// The cards' inputs from the list as last synced (for windows that
    /// only read the main window, like the edge dock).
    pub(crate) fn subscription_cards_snapshot(&self) -> Option<SubscriptionCards> {
        if self.subscriptions.list.is_empty() {
            return None;
        }
        Some(SubscriptionCards {
            list: self.subscriptions.list.clone(),
            accounts: self.subscription_accounts(),
            rates: self.subscriptions.rates.clone(),
            month_client_costs: self.subscription_usage().month_client_costs,
        })
    }

    /// The cards' inputs for this render.
    pub(crate) fn subscription_cards(&mut self) -> Option<SubscriptionCards> {
        self.sync_subscription_list();
        if self.subscriptions.list.is_empty() {
            return None;
        }
        Some(SubscriptionCards {
            list: self.subscriptions.list.clone(),
            accounts: self.subscription_accounts(),
            rates: self.subscriptions.rates.clone(),
            month_client_costs: self.subscription_usage().month_client_costs,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn a_bound_record_decorates_its_account_and_the_group_summarises() {
        let sub = |id: &str, email: &str| {
            model::parse_subscription(
                &json!({"id": id, "provider": "codex", "amountMinor": 2000, "currency": "USD",
                    "startDate": "2026-01-01", "binding": {"accountEmail": email}}),
                Fx::Codes,
            )
            .unwrap()
        };
        let a: LimitProvider = serde_json::from_value(
            json!({"provider": "codex", "accountKey": "a", "accountEmail": "a@x.co", "status": "ok"}),
        )
        .unwrap();
        let b: LimitProvider = serde_json::from_value(
            json!({"provider": "codex", "accountKey": "b", "accountEmail": "b@x.co", "status": "ok"}),
        )
        .unwrap();
        let cards = SubscriptionCards {
            list: vec![sub("s1", "a@x.co"), sub("s2", "b@x.co")],
            accounts: vec![serde_json::to_value(&a).unwrap(), serde_json::to_value(&b).unwrap()],
            rates: tm_core::currency::CURRENCIES.iter().map(|c| (c.code.to_string(), c.rate)).collect(),
            month_client_costs: [("codex".to_string(), 100.0)].into(),
        };
        let row = cards.for_row(&a, false);
        assert!(matches!(&row[0], Entry::Row(cells) if cells[1].starts_with("$20.00")));
        // Two records on the drawn accounts: the provider summary with its value.
        let group = cards.for_group_header("codex", &[&a, &b]);
        assert!(matches!(group.last(), Some(Entry::Row(cells)) if cells[1] == "2.5×"));
        let other: LimitProvider = serde_json::from_value(json!({"provider": "claude", "status": "ok"})).unwrap();
        assert!(cards.for_row(&other, true).is_empty());
    }
}
