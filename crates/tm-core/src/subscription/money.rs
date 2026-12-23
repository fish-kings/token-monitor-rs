//! Money, the top-up ledger, account binding and rollups
//! (`subscriptionDisplay.js` § Money … § Top-up projection).

use std::collections::BTreeMap;

use indexmap::IndexMap;

use super::*;

/// `amountUnits`
pub fn amount_units(amount_minor: i64) -> f64 {
    amount_minor.max(0) as f64 / 100.0
}

/// `amountUsd`: units divided by the code's active rate.
pub fn amount_usd(amount_minor: i64, currency: &str, fx: Fx) -> f64 {
    let units = amount_units(amount_minor);
    let code = fx.normalize(currency);
    if code == "USD" {
        return units;
    }
    match fx.convert_usd(1.0, &code) {
        Some(one) if one > 0.0 => units / one,
        _ => units,
    }
}

/// `convertMinor`: two hops through USD.
pub fn convert_minor(amount_minor: i64, from: &str, to: &str, fx: Fx) -> i64 {
    let usd = amount_usd(amount_minor, from, fx);
    let target = fx.normalize(to);
    if target == "USD" {
        return js_round(usd * 100.0) as i64;
    }
    match fx.convert_usd(usd, &target) {
        Some(v) => js_round(v * 100.0) as i64,
        None => js_round(usd * 100.0) as i64,
    }
}

// ------------------------------------------------------------- top-ups

/// `topUpEntries`: newest first.
pub fn top_up_entries(record: &Subscription) -> &[TopUp] {
    &record.top_ups
}

/// `lastTopUp`
pub fn last_top_up(record: &Subscription) -> Option<&TopUp> {
    record.top_ups.first()
}

/// `firstTopUpDate`
pub fn first_top_up_date(record: &Subscription) -> String {
    record.top_ups.last().map_or(String::new(), |e| e.date.clone())
}

/// `topUpTotalMinor`
pub fn top_up_total_minor(record: &Subscription) -> i64 {
    record.top_ups.iter().map(|e| e.amount_minor).sum()
}

/// `hasCreditConversion`
pub fn has_credit_conversion(record: &Subscription) -> bool {
    record.top_ups.iter().any(|e| e.credit_amount_minor.is_some())
}

/// `topUpCreditTotalInCurrency`: credited balance, in `target`.
pub fn top_up_credit_total_in_currency(record: &Subscription, target: &str, fx: Fx) -> f64 {
    let target = fx.normalize(if target.is_empty() { &record.currency } else { target });
    let mut total = 0;
    for entry in &record.top_ups {
        let credited = entry.credit_amount_minor.unwrap_or(entry.amount_minor);
        let currency = if entry.credit_amount_minor.is_some() && !entry.credit_currency.is_empty() {
            entry.credit_currency.as_str()
        } else {
            record.currency.as_str()
        };
        total += convert_minor(credited, currency, &target, fx);
    }
    total as f64 / 100.0
}

/// `topUpMonthMinor`: paid in `today`'s calendar month.
pub fn top_up_month_minor(record: &Subscription, today: &str) -> i64 {
    let month = today.trim().get(..7).unwrap_or("");
    record.top_ups.iter().filter(|e| e.date.get(..7) == Some(month)).map(|e| e.amount_minor).sum()
}

/// `paidToDateUsd`
pub fn paid_to_date_usd(subscription: &Subscription, fx: Fx, today: &str) -> f64 {
    if subscription.is_top_up() {
        return amount_usd(top_up_total_minor(subscription), &subscription.currency, fx);
    }
    subscription_periods(subscription)
        .iter()
        .map(|p| {
            let charges = period_elapsed_charges(p, today);
            if charges <= 0 { 0.0 } else { amount_usd(p.amount() * charges, &p.currency, fx) }
        })
        .sum()
}

/// `monthlyAmountUsd`: a common monthly figure.
pub fn monthly_amount_usd(subscription: &Subscription, fx: Fx, today: &str) -> f64 {
    if subscription.is_top_up() {
        return amount_usd(top_up_month_minor(subscription, today), &subscription.currency, fx);
    }
    let Some(target) = active_period(subscription, today).or_else(|| latest_period(subscription)) else {
        return 0.0;
    };
    let months = target.months();
    if months > 0 { amount_usd(target.amount(), &target.currency, fx) / months as f64 } else { 0.0 }
}

/// `activeSubscriptions`: still being paid for.
pub fn active_subscriptions<'a>(subscriptions: &'a [Subscription], today: &str) -> Vec<&'a Subscription> {
    subscriptions.iter().filter(|s| s.is_top_up() || active_period(s, today).is_some()).collect()
}

/// `monthlyTotalUsd`
pub fn monthly_total_usd(subscriptions: &[Subscription], fx: Fx, today: &str) -> f64 {
    active_subscriptions(subscriptions, today).iter().map(|s| monthly_amount_usd(s, fx, today)).sum()
}

/// One bucket of `monthlySpendHistory`.
#[derive(Debug, Clone, PartialEq)]
pub struct SpendMonth {
    pub month: String,
    pub recurring_usd: f64,
    pub top_up_usd: f64,
    pub total_usd: f64,
    pub cashflow_usd: f64,
    pub by_provider: IndexMap<String, f64>,
}

/// The provider key `monthlySpendHistory` groups by.
pub fn spend_provider_key(sub: &Subscription) -> String {
    if sub.is_custom() {
        let name = sub.custom_name.trim();
        format!(
            "custom:{}",
            if !name.is_empty() {
                name
            } else if !sub.id.is_empty() {
                &sub.id
            } else {
                "custom"
            }
        )
    } else {
        sub.provider.trim().to_lowercase()
    }
}

/// `monthlySpendHistory`: calendar-month spend, oldest → newest.
pub fn monthly_spend_history(subscriptions: &[Subscription], fx: Fx, months: i64, today: &str) -> Vec<SpendMonth> {
    let count = months.clamp(1, 120);
    let Some(today_parts) = parse_date(today) else { return Vec::new() };
    let mut buckets = Vec::new();
    for offset in (0..count).rev() {
        let anchor = add_months_anchored(DateParts { day: 1, ..today_parts }, -offset);
        let ym = format!("{:04}-{:02}", anchor.year, anchor.month);
        let month_start = format!("{ym}-01");
        let month_end = format!("{ym}-{:02}", days_in_month(anchor.year, anchor.month));
        let effective_end = if month_end.as_str() > today { today.to_string() } else { month_end };
        let (mut recurring, mut top_up, mut cashflow) = (0.0, 0.0, 0.0);
        let mut by_provider: IndexMap<String, f64> = IndexMap::new();
        let mut add = |key: &str, usd: f64| {
            if usd > 0.0 {
                *by_provider.entry(key.to_string()).or_insert(0.0) += usd;
            }
        };
        for sub in subscriptions {
            let key = spend_provider_key(sub);
            if sub.is_top_up() {
                for entry in &sub.top_ups {
                    if entry.date.get(..7) != Some(ym.as_str()) {
                        continue;
                    }
                    let usd = amount_usd(entry.amount_minor, &sub.currency, fx);
                    top_up += usd;
                    cashflow += usd;
                    add(&key, usd);
                }
                continue;
            }
            let mut active_in_month: Option<&Period> = None;
            for period in subscription_periods(sub) {
                if period.start_date > effective_end {
                    continue;
                }
                let stop = period_coverage_stop_date(period);
                if !stop.is_empty() && stop <= month_start {
                    continue;
                }
                active_in_month = Some(period);
                for charge in period_charge_dates(period, today) {
                    if charge.get(..7) == Some(ym.as_str()) {
                        cashflow += amount_usd(period.amount(), &period.currency, fx);
                    }
                }
            }
            if let Some(p) = active_in_month {
                let months = p.months();
                let usd = if months > 0 { amount_usd(p.amount(), &p.currency, fx) / months as f64 } else { 0.0 };
                recurring += usd;
                add(&key, usd);
            }
        }
        buckets.push(SpendMonth {
            month: ym,
            recurring_usd: recurring,
            top_up_usd: top_up,
            total_usd: recurring + top_up,
            cashflow_usd: cashflow,
            by_provider,
        });
    }
    buckets
}

// ------------------------------------------------------------ binding

fn provider_accounts<'a>(providers: &'a [Value], provider_id: &str) -> Vec<&'a Value> {
    let id = provider_id.trim().to_lowercase();
    providers.iter().filter(|p| clean(p.get("provider")).to_lowercase() == id).collect()
}

fn account_identity_keys(account: &Value) -> HashSet<String> {
    let mut keys = vec![clean(account.get("accountKey")), clean(account.get("webAccountKey"))];
    for alias in account.get("accountKeyAliases").and_then(Value::as_array).into_iter().flatten() {
        keys.push(clean(Some(alias)));
    }
    keys.into_iter().filter(|k| !k.is_empty()).collect()
}

/// `matchProviderAccount`: the binding ladder over the live limits
/// accounts (exact key, email, profile name, sole account).
pub fn match_provider_account<'a>(subscription: &Subscription, providers: &'a [Value]) -> Option<&'a Value> {
    if !subscription.is_bound() {
        return None;
    }
    let accounts = provider_accounts(providers, &subscription.provider);
    if accounts.is_empty() {
        return None;
    }
    let binding = &subscription.binding;
    let provider = subscription.provider.as_str();
    let is_devin = provider == "devin";
    let is_antigravity = provider == "antigravity";
    if !binding.account_key.is_empty() {
        if let Some(hit) = accounts.iter().find(|a| account_identity_keys(a).contains(&binding.account_key)) {
            return Some(hit);
        }
        if provider == "workbuddy" {
            return None;
        }
    }
    if !binding.account_email.is_empty() && !is_devin {
        let email_of = |a: &Value| {
            let e = clean(a.get("accountEmail"));
            if e.is_empty() { clean(a.get("email")) } else { e }.to_lowercase()
        };
        if let Some(hit) = accounts.iter().find(|a| email_of(a) == binding.account_email) {
            return Some(hit);
        }
    }
    if is_antigravity && (!binding.account_key.is_empty() || !binding.account_email.is_empty()) {
        return None;
    }
    if !binding.profile_name.is_empty() {
        let named: Vec<_> = accounts.iter().filter(|a| clean(a.get("accountName")) == binding.profile_name).collect();
        if named.len() == 1 {
            return Some(named[0]);
        }
        if is_devin || is_antigravity {
            return None;
        }
    }
    if accounts.len() == 1 { Some(accounts[0]) } else { None }
}

/// `bindingFromAccount`
pub fn binding_from_account(account: &Value) -> Binding {
    let email = clean(account.get("accountEmail"));
    Binding {
        profile_name: clean(account.get("accountName")),
        account_key: clean(account.get("accountKey")),
        account_email: if email.is_empty() { clean(account.get("email")) } else { email }.to_lowercase(),
    }
}

/// `needsRebinding`: several accounts and none match.
pub fn needs_rebinding(subscription: &Subscription, providers: &[Value]) -> bool {
    subscription.is_bound()
        && provider_accounts(providers, &subscription.provider).len() > 1
        && match_provider_account(subscription, providers).is_none()
}

/// `isBalanceOnlyAccount`: the account's entire quota is money.
pub fn is_balance_only_account(provider: &Value) -> bool {
    let windows = provider.get("windows").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let metric = |w: &Value| w.get("metric").and_then(Value::as_str).unwrap_or("").to_string();
    windows.iter().any(|w| metric(w) == "credits")
        && !windows.iter().any(|w| !matches!(metric(w).as_str(), "credits" | "spend"))
}

// ------------------------------------------------------------- rollups

/// `serviceGroupKey`: a custom service is its own group per name.
pub fn service_group_key(subscription: &Subscription) -> String {
    let provider = subscription.provider.trim().to_lowercase();
    if !is_custom_provider(&provider) {
        return provider;
    }
    format!("{CUSTOM_PROVIDER_ID}:{}", subscription.custom_name.trim().to_lowercase())
}

#[derive(Debug, Clone)]
pub struct GroupRecord<'a> {
    pub subscription: &'a Subscription,
    pub status: Status,
    pub monthly_usd: f64,
}

#[derive(Debug, Clone)]
pub struct ServiceGroup<'a> {
    pub key: String,
    pub provider: String,
    pub records: Vec<GroupRecord<'a>>,
    pub monthly_usd: f64,
    pub active_count: usize,
    pub top_up_count: usize,
    pub ended_count: usize,
    pub ended: bool,
}

/// `groupSubscriptionsByService`: groups ordered by monthly cost.
pub fn group_subscriptions_by_service<'a>(
    subscriptions: &'a [Subscription],
    fx: Fx,
    today: &str,
) -> Vec<ServiceGroup<'a>> {
    let mut groups: IndexMap<String, ServiceGroup<'a>> = IndexMap::new();
    for subscription in subscriptions {
        let key = service_group_key(subscription);
        if key.is_empty() {
            continue;
        }
        let group = groups.entry(key.clone()).or_insert_with(|| ServiceGroup {
            key,
            provider: subscription.provider.trim().to_lowercase(),
            records: Vec::new(),
            monthly_usd: 0.0,
            active_count: 0,
            top_up_count: 0,
            ended_count: 0,
            ended: false,
        });
        let status = subscription_status(subscription, today);
        let monthly = if matches!(status, Status::Ended | Status::Scheduled) {
            0.0
        } else {
            monthly_amount_usd(subscription, fx, today)
        };
        group.records.push(GroupRecord { subscription, status, monthly_usd: monthly });
        group.monthly_usd += monthly;
        match status {
            Status::TopUp => group.top_up_count += 1,
            Status::Ended => group.ended_count += 1,
            _ => group.active_count += 1,
        }
    }
    let mut list: Vec<ServiceGroup> = groups.into_values().collect();
    for group in &mut list {
        group
            .records
            .sort_by(|a, b| a.status.rank().cmp(&b.status.rank()).then(b.monthly_usd.total_cmp(&a.monthly_usd)));
        group.ended = group.active_count == 0 && group.top_up_count == 0;
    }
    list.sort_by(|a, b| {
        a.ended
            .cmp(&b.ended)
            .then(b.monthly_usd.total_cmp(&a.monthly_usd))
            .then((b.active_count + b.top_up_count).cmp(&(a.active_count + a.top_up_count)))
            .then(a.key.cmp(&b.key))
    });
    list
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeKind {
    Charge,
    Ends,
    TopUp,
}

/// One dated money event (`chargesBetween`).
#[derive(Debug, Clone)]
pub struct ChargeEvent<'a> {
    pub subscription: &'a Subscription,
    pub date: String,
    pub kind: ChargeKind,
    pub amount_minor: i64,
    pub currency: String,
    pub plan_name: String,
    pub projected: bool,
}

/// `chargesBetween`: every dated money event in `[from, to]`.
pub fn charges_between<'a>(
    subscriptions: &'a [Subscription],
    from: &str,
    to: &str,
    today: &str,
) -> Vec<ChargeEvent<'a>> {
    let mut events = Vec::new();
    if parse_date(from).is_none() || parse_date(to).is_none() || from > to {
        return events;
    }
    for subscription in subscriptions {
        if subscription.is_top_up() {
            for entry in &subscription.top_ups {
                if entry.date.as_str() < from || entry.date.as_str() > to {
                    continue;
                }
                events.push(ChargeEvent {
                    subscription,
                    date: entry.date.clone(),
                    kind: ChargeKind::TopUp,
                    amount_minor: entry.amount_minor,
                    currency: subscription.currency.clone(),
                    plan_name: String::new(),
                    projected: false,
                });
            }
            continue;
        }
        let periods = subscription_periods(subscription);
        let active = active_period_index(periods, today);
        for (index, period) in periods.iter().enumerate() {
            let Some(schedule) = period_schedule(period) else { continue };
            let project = Some(index) == active || period.start_date.as_str() > today;
            let limit = if project || to < today { to } else { today };
            for i in 0..1200 {
                let charge = schedule.charge_at(i);
                if charge.as_str() > limit || (!schedule.stop.is_empty() && charge >= schedule.stop) {
                    break;
                }
                if charge.as_str() >= from {
                    let projected = charge.as_str() > today;
                    events.push(ChargeEvent {
                        subscription,
                        date: charge,
                        kind: ChargeKind::Charge,
                        amount_minor: period.amount(),
                        currency: period.currency.clone(),
                        plan_name: period.plan_name.clone(),
                        projected,
                    });
                }
            }
            let stop = &schedule.stop;
            if project
                && !stop.is_empty()
                && stop.as_str() > today
                && stop.as_str() >= from
                && stop.as_str() <= to
                && successor_of(periods, period).is_none()
            {
                events.push(ChargeEvent {
                    subscription,
                    date: stop.clone(),
                    kind: ChargeKind::Ends,
                    amount_minor: 0,
                    currency: period.currency.clone(),
                    plan_name: period.plan_name.clone(),
                    projected: true,
                });
            }
        }
    }
    events.sort_by(|a, b| {
        a.date.cmp(&b.date).then_with(|| service_group_key(a.subscription).cmp(&service_group_key(b.subscription)))
    });
    events
}

/// One row of `upcomingCharges`.
#[derive(Debug, Clone)]
pub struct UpcomingCharge<'a> {
    pub subscription: &'a Subscription,
    pub date: String,
    pub days: i64,
    pub ends: bool,
    pub amount_minor: i64,
    pub currency: String,
    pub plan_name: String,
}

fn subscriptions_only(subscriptions: &[Subscription]) -> Vec<Subscription> {
    subscriptions.iter().filter(|s| !s.is_top_up()).cloned().collect()
}

/// `upcomingCharges`: each record's next payment (or last day) within the
/// horizon, soonest first.
pub fn upcoming_charges<'a>(
    subscriptions: &'a [Subscription],
    today: &str,
    horizon_days: i64,
) -> Vec<UpcomingCharge<'a>> {
    let Some(today_parts) = parse_date(today) else { return Vec::new() };
    let until = format_date(shift_days(today_parts, horizon_days));
    let mut next: IndexMap<String, ChargeEvent<'a>> = IndexMap::new();
    let recurring: Vec<&Subscription> = subscriptions.iter().filter(|s| !s.is_top_up()).collect();
    for sub in recurring {
        for event in charges_between(std::slice::from_ref(sub), today, &until, today) {
            if !matches!(event.kind, ChargeKind::Charge | ChargeKind::Ends) {
                continue;
            }
            if event.kind == ChargeKind::Charge && event.amount_minor <= 0 {
                continue;
            }
            if let Some(held) = next.get(&sub.id)
                && (held.kind == ChargeKind::Charge || event.kind == ChargeKind::Ends)
            {
                continue;
            }
            next.insert(sub.id.clone(), event);
        }
    }
    let mut rows: Vec<UpcomingCharge<'a>> = next
        .into_values()
        .map(|e| UpcomingCharge {
            subscription: e.subscription,
            days: days_between(today, &e.date).unwrap_or(0),
            ends: e.kind == ChargeKind::Ends,
            amount_minor: if e.kind == ChargeKind::Ends { 0 } else { e.amount_minor },
            currency: e.currency,
            plan_name: e.plan_name,
            date: e.date,
        })
        .collect();
    rows.sort_by(|a, b| {
        a.days.cmp(&b.days).then_with(|| service_group_key(a.subscription).cmp(&service_group_key(b.subscription)))
    });
    rows
}

/// `upcomingChargesUsd`: every charge due in the horizon, in USD.
pub fn upcoming_charges_usd(subscriptions: &[Subscription], fx: Fx, today: &str, horizon_days: i64) -> f64 {
    let Some(today_parts) = parse_date(today) else { return 0.0 };
    let until = format_date(shift_days(today_parts, horizon_days));
    let list = subscriptions_only(subscriptions);
    charges_between(&list, today, &until, today)
        .iter()
        .filter(|e| e.kind == ChargeKind::Charge)
        .map(|e| amount_usd(e.amount_minor, &e.currency, fx))
        .sum()
}

/// `paidBetween`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Paid {
    pub total_usd: f64,
    pub count: usize,
    pub by_group: IndexMap<String, f64>,
}

/// `paidBetween`: billed charges and top-ups in `[from, to]`, in USD.
pub fn paid_between(subscriptions: &[Subscription], fx: Fx, from: &str, to: &str, today: &str) -> Paid {
    let mut out = Paid::default();
    for event in charges_between(subscriptions, from, to, today) {
        if event.projected || event.kind == ChargeKind::Ends {
            continue;
        }
        let usd = amount_usd(event.amount_minor, &event.currency, fx);
        if usd <= 0.0 {
            continue;
        }
        *out.by_group.entry(service_group_key(event.subscription)).or_insert(0.0) += usd;
        out.total_usd += usd;
        out.count += 1;
    }
    out
}

/// `firstPaidDate`: the day the first money went out.
pub fn first_paid_date(subscriptions: &[&Subscription], today: &str) -> String {
    let mut first = String::new();
    for subscription in subscriptions {
        let dates: Vec<String> = if subscription.is_top_up() {
            subscription
                .top_ups
                .iter()
                .filter(|e| e.amount_minor > 0 && (today.is_empty() || e.date.as_str() <= today))
                .map(|e| e.date.clone())
                .collect()
        } else {
            subscription_periods(subscription)
                .iter()
                .filter(|p| {
                    if p.amount() <= 0 || (!today.is_empty() && p.start_date.as_str() > today) {
                        return false;
                    }
                    let stop = period_coverage_stop_date(p);
                    stop.is_empty() || stop > p.start_date
                })
                .map(|p| p.start_date.clone())
                .collect()
        };
        for date in dates {
            if !date.is_empty() && (first.is_empty() || date < first) {
                first = date;
            }
        }
    }
    first
}

/// `providerRollup`
pub fn provider_rollup(subscriptions: &[&Subscription], provider_id: &str, fx: Fx, today: &str) -> (usize, f64) {
    let id = provider_id.trim().to_lowercase();
    let matching: Vec<&&Subscription> = subscriptions
        .iter()
        .filter(|s| s.is_top_up() || active_period(s, today).is_some())
        .filter(|s| s.provider.trim().to_lowercase() == id)
        .collect();
    (matching.len(), matching.iter().map(|s| monthly_amount_usd(s, fx, today)).sum())
}

/// `valueMultiple`
pub fn value_multiple(monthly_usd: f64, usage_cost_usd: f64) -> Option<f64> {
    (monthly_usd.is_finite() && usage_cost_usd.is_finite() && monthly_usd > 0.0 && usage_cost_usd > 0.0)
        .then(|| usage_cost_usd / monthly_usd)
}

/// Per-client cost rows `providerUsageUsd` reads.
pub struct UsageHistory<'a> {
    /// `monthClientCosts`: the running month per client.
    pub month_client_costs: &'a BTreeMap<String, f64>,
    /// `monthly`: `(YYYY-MM, client → cost)`.
    pub monthly: &'a [(String, BTreeMap<String, f64>)],
    /// `daily`: `(YYYY-MM-DD, client → cost)`.
    pub daily: &'a [(String, BTreeMap<String, f64>)],
}

/// `providerUsageUsd`: a provider's tracked usage at API prices since `from`.
pub fn provider_usage_usd(
    provider_id: &str,
    from: &str,
    today: &str,
    history: &UsageHistory,
    provider_of: &dyn Fn(&str) -> String,
) -> Option<f64> {
    let id = provider_id.trim().to_lowercase();
    if id.is_empty() || is_custom_provider(&id) {
        return None;
    }
    let current = today.get(..7).unwrap_or(today);
    let day = if from.is_empty() { today } else { from };
    let start = day.get(..7).unwrap_or(day);
    let clients = |per: &BTreeMap<String, f64>| -> f64 {
        per.iter().filter(|(c, _)| provider_of(c) == id).map(|(_, v)| if v.is_finite() { *v } else { 0.0 }).sum()
    };
    let mut total = clients(history.month_client_costs);
    for (month, per) in history.monthly {
        if month.as_str() < start || month.as_str() >= current {
            continue;
        }
        total += clients(per);
    }
    for (date, per) in history.daily {
        if date.get(..7) == Some(start) && date.as_str() < day {
            total -= clients(per);
        }
    }
    (total > 1e-9).then_some(total)
}

/// `subscriptionValue`'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct SubscriptionValue {
    pub multiple: f64,
    pub usage_usd: f64,
    pub paid_usd: f64,
}

/// `subscriptionValue`: paid vs. usage over the same window (`month`,
/// `year` or `all`).
pub fn subscription_value(
    subscriptions: &[Subscription],
    scope: &str,
    today: &str,
    fx: Fx,
    usage_usd: &dyn Fn(&str, &str) -> Option<f64>,
) -> Option<SubscriptionValue> {
    let mut providers: Vec<String> = Vec::new();
    for s in subscriptions {
        let id = s.provider.trim().to_lowercase();
        if !id.is_empty() && !is_custom_provider(&id) && !providers.contains(&id) {
            providers.push(id);
        }
    }
    let (mut paid_usd, mut usage_total) = (0.0, 0.0);
    for provider_id in providers {
        let records: Vec<&Subscription> =
            subscriptions.iter().filter(|s| s.provider.trim().to_lowercase() == provider_id).collect();
        let first = first_paid_date(&records, today);
        let year_start = format!("{}-01-01", today.get(..4).unwrap_or(""));
        let from = match scope {
            "month" => format!("{}-01", today.get(..7).unwrap_or("")),
            "year" => {
                if first > year_start {
                    first.clone()
                } else {
                    year_start
                }
            }
            _ => first.clone(),
        };
        let paid = if scope == "month" {
            provider_rollup(&records, &provider_id, fx, today).1
        } else if !from.is_empty() {
            let owned: Vec<Subscription> = records.iter().map(|s| (*s).clone()).collect();
            paid_between(&owned, fx, &from, today, today).total_usd
        } else {
            0.0
        };
        if paid <= 0.0 {
            continue;
        }
        let Some(usage) = usage_usd(&provider_id, &from).filter(|u| *u > 0.0) else { continue };
        paid_usd += paid;
        usage_total += usage;
    }
    value_multiple(paid_usd, usage_total).map(|multiple| SubscriptionValue {
        multiple,
        usage_usd: usage_total,
        paid_usd,
    })
}

/// `isMoneyCurrency`: a display currency, not points/credits.
pub fn is_money_currency(value: &str, fx: Fx) -> bool {
    let code = value.trim().to_uppercase();
    !code.is_empty() && fx.normalize(&code) == code
}

/// `topUpProjection`'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct TopUpProjection {
    pub daily_burn: f64,
    pub exhaust_date: String,
    pub days_remaining: Option<i64>,
}

/// `topUpProjection`: burn rate and exhaustion date from the whole ledger
/// against the live balance.
pub fn top_up_projection(
    record: &Subscription,
    balance: Option<f64>,
    today: &str,
    balance_currency: &str,
    fx: Fx,
) -> Option<TopUpProjection> {
    let from = first_top_up_date(record);
    let remaining = balance.filter(|b| b.is_finite())?;
    if from.is_empty() {
        return None;
    }
    let currency = if balance_currency.is_empty() { record.currency.as_str() } else { balance_currency };
    if !is_money_currency(currency, fx) {
        return None;
    }
    let poured = top_up_credit_total_in_currency(record, currency, fx);
    if poured <= 0.0 {
        return None;
    }
    let elapsed = days_between(&from, today).filter(|d| *d > 0)?;
    let spent = poured - remaining;
    if spent <= 0.0 {
        return Some(TopUpProjection { daily_burn: 0.0, exhaust_date: String::new(), days_remaining: None });
    }
    let daily_burn = spent / elapsed as f64;
    let days_remaining = (remaining / daily_burn).floor() as i64;
    let exhaust_date = parse_date(today).map_or(String::new(), |p| format_date(shift_days(p, days_remaining)));
    Some(TopUpProjection { daily_burn, exhaust_date, days_remaining: Some(days_remaining) })
}
