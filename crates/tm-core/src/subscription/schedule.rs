//! Multi-period schedule, lifecycle and plan-history drafts
//! (`subscriptionDisplay.js` § Multi-period schedule & lifecycle, § Plan
//! history editing).

use super::*;

/// `intervalMonths`
pub fn interval_months(interval: &str, count: i64) -> i64 {
    let count = count.clamp(1, 24);
    if interval == "year" { count * 12 } else { count }
}

impl Period {
    pub fn months(&self) -> i64 {
        interval_months(self.interval, self.interval_count)
    }
}

/// `subscriptionPeriods`: a normalized record's chronological plans.
pub fn subscription_periods(subscription: &Subscription) -> &[Period] {
    if subscription.is_top_up() { &[] } else { &subscription.periods }
}

/// `latestPeriod`
pub fn latest_period(subscription: &Subscription) -> Option<&Period> {
    subscription_periods(subscription).last()
}

/// `firstStartDate`
pub fn first_start_date(subscription: &Subscription) -> String {
    subscription_periods(subscription).first().map_or(String::new(), |p| p.start_date.clone())
}

/// `scheduledStartDate`: its first plan after today.
pub fn scheduled_start_date(subscription: &Subscription, today: &str) -> String {
    subscription_periods(subscription)
        .iter()
        .find(|p| p.start_date.as_str() > today)
        .map_or(String::new(), |p| p.start_date.clone())
}

/// `periodCoverageStopDate`: where a period's charges stop, or `''` while it
/// still renews. Coverage runs `[start, stop)`.
pub fn period_coverage_stop_date(period: &Period) -> String {
    if let Some(end) = period.end_date.as_deref().filter(|e| parse_date(e).is_some()) {
        return end.to_string();
    }
    if period.auto_renew {
        return String::new();
    }
    add_months_str(&period.start_date, period.months())
}

fn first_anchor_on_or_after(anchor: DateParts, step: i64, today_parts: DateParts, today: &str) -> String {
    let months_elapsed =
        i64::from(today_parts.year - anchor.year) * 12 + i64::from(today_parts.month) - i64::from(anchor.month);
    let mut periods = (months_elapsed.div_euclid(step)).max(0);
    let at = |n: i64| format_date(add_months_anchored(anchor, n * step));
    let mut candidate = at(periods);
    while candidate.as_str() < today {
        periods += 1;
        candidate = at(periods);
    }
    while periods > 0 {
        let previous = at(periods - 1);
        if previous.as_str() < today {
            break;
        }
        periods -= 1;
        candidate = previous;
    }
    candidate
}

/// `periodScheduledRenewalDate`
pub fn period_scheduled_renewal_date(period: &Period, today: &str) -> String {
    let (Some(today_parts), Some(schedule)) = (parse_date(today), period_schedule(period)) else {
        return String::new();
    };
    if let Some(override_anchor) = schedule.override_anchor {
        let over = period.next_renewal_override.as_deref().unwrap_or("");
        if !over.is_empty() && today <= over {
            for index in 0..schedule.replaced {
                let charge = schedule.charge_at(index);
                if charge.as_str() >= today {
                    return charge;
                }
            }
            return over.to_string();
        }
        return first_anchor_on_or_after(override_anchor, schedule.step, today_parts, today);
    }
    first_anchor_on_or_after(schedule.anchor, schedule.step, today_parts, today)
}

/// `activePeriodOf`: index of the running plan.
pub fn active_period_index(periods: &[Period], today: &str) -> Option<usize> {
    (0..periods.len()).rev().find(|&i| {
        let p = &periods[i];
        if p.start_date.as_str() > today {
            return false;
        }
        let stop = period_coverage_stop_date(p);
        stop.is_empty() || stop.as_str() > today
    })
}

/// `activePeriod`
pub fn active_period<'a>(subscription: &'a Subscription, today: &str) -> Option<&'a Period> {
    let periods = subscription_periods(subscription);
    active_period_index(periods, today).map(|i| &periods[i])
}

/// `currentPeriod`: running, else next to start, else the last.
pub fn current_period<'a>(subscription: &'a Subscription, today: &str) -> Option<&'a Period> {
    let periods = subscription_periods(subscription);
    active_period(subscription, today)
        .or_else(|| periods.iter().find(|p| p.start_date.as_str() > today))
        .or_else(|| periods.last())
}

/// `successorOf`: the plan starting the day `period` stops.
pub fn successor_of<'a>(periods: &'a [Period], period: &Period) -> Option<&'a Period> {
    let stop = period_coverage_stop_date(period);
    if stop.is_empty() {
        return None;
    }
    periods.iter().find(|next| !std::ptr::eq(*next, period) && next.id != period.id && next.start_date == stop)
}

fn handover_renewal_date(period: &Period, successor: &Period, today: &str) -> String {
    let renewal = period_scheduled_renewal_date(period, today);
    if !renewal.is_empty() && renewal < successor.start_date { renewal } else { successor.start_date.clone() }
}

fn target_period<'a>(periods: &'a [Period], today: &str) -> Option<&'a Period> {
    active_period_index(periods, today).map(|i| &periods[i]).or_else(|| periods.last())
}

/// `nextChargeDate`: the next paid charge on the billed schedule, or `''`.
pub fn next_charge_date(subscription: &Subscription, today: &str) -> String {
    let periods = subscription_periods(subscription);
    let Some(today_parts) = parse_date(today) else { return String::new() };
    if periods.is_empty() {
        return String::new();
    }
    let longest = periods.iter().map(Period::months).max().unwrap_or(1);
    let mut until = format_date(add_months_anchored(today_parts, longest + 1));
    for period in periods {
        for date in [Some(&period.start_date), period.next_renewal_override.as_ref()].into_iter().flatten() {
            if *date > until {
                until = date.clone();
            }
        }
    }
    charges_between(std::slice::from_ref(subscription), today, &until, today)
        .into_iter()
        .find(|e| e.kind == ChargeKind::Charge && e.amount_minor > 0)
        .map_or(String::new(), |e| e.date)
}

/// `nextRenewalDate`: only while the active/latest period renews.
pub fn next_renewal_date(subscription: &Subscription, today: &str) -> String {
    if subscription.is_top_up() {
        return String::new();
    }
    let periods = subscription_periods(subscription);
    let Some(target) = target_period(periods, today) else { return String::new() };
    if let Some(successor) = successor_of(periods, target) {
        return handover_renewal_date(target, successor, today);
    }
    if !target.auto_renew {
        return String::new();
    }
    period_scheduled_renewal_date(target, today)
}

/// `coverageStopDate`
pub fn coverage_stop_date(subscription: &Subscription) -> String {
    if subscription.is_top_up() {
        return String::new();
    }
    latest_period(subscription).map_or(String::new(), period_coverage_stop_date)
}

/// `coverageEndDate`: the stop once there is one, the next renewal otherwise.
pub fn coverage_end_date(subscription: &Subscription, today: &str) -> String {
    if subscription.is_top_up() {
        return String::new();
    }
    let periods = subscription_periods(subscription);
    let Some(target) = target_period(periods, today) else { return String::new() };
    if let Some(successor) = successor_of(periods, target) {
        return handover_renewal_date(target, successor, today);
    }
    let stop = period_coverage_stop_date(target);
    if stop.is_empty() { period_scheduled_renewal_date(target, today) } else { stop }
}

/// `daysUntilRenewal`
pub fn days_until_renewal(subscription: &Subscription, today: &str) -> Option<i64> {
    let target = coverage_end_date(subscription, today);
    if target.is_empty() { None } else { days_between(today, &target) }
}

/// `paidOverride`: a moved renewal kept only when before the stop.
pub fn paid_override(period: &Period, stop: &str) -> Option<String> {
    let over = period.next_renewal_override.as_deref().filter(|o| parse_date(o).is_some())?;
    (!stop.is_empty() && over < stop).then(|| over.to_string())
}

/// `movedRenewalIndex`
fn moved_renewal_index(period: &Period) -> i64 {
    let Some(over) = period.next_renewal_override.as_deref().filter(|o| parse_date(o).is_some()) else { return 0 };
    let Some(anchor) = parse_date(&period.start_date) else { return 0 };
    if over <= period.start_date.as_str() {
        return 0;
    }
    let stop = period_coverage_stop_date(period);
    let explicit_end = period.end_date.as_deref().is_some_and(|e| parse_date(e).is_some());
    if !stop.is_empty() && (!explicit_end || paid_override(period, &stop).is_none()) {
        return 0;
    }
    let step = period.months();
    let at = |n: i64| format_date(add_months_anchored(anchor, n * step));
    let mut index = 1;
    while index < 1200 && at(index + 1).as_str() <= over {
        index += 1;
    }
    let before = at(index);
    if before.as_str() > over {
        return index;
    }
    let after = at(index + 1);
    if days_between(&before, over).unwrap_or(0) <= days_between(over, &after).unwrap_or(0) { index } else { index + 1 }
}

/// `periodSchedule`: one deterministic charge schedule, independent of today.
#[derive(Debug, Clone)]
pub struct PeriodSchedule {
    pub anchor: DateParts,
    pub step: i64,
    pub stop: String,
    pub replaced: i64,
    pub override_anchor: Option<DateParts>,
}

impl PeriodSchedule {
    pub fn charge_at(&self, index: i64) -> String {
        match self.override_anchor {
            Some(o) if index >= self.replaced => {
                format_date(add_months_anchored(o, (index - self.replaced) * self.step))
            }
            _ => format_date(add_months_anchored(self.anchor, index * self.step)),
        }
    }
}

/// `periodSchedule`
pub fn period_schedule(period: &Period) -> Option<PeriodSchedule> {
    let anchor = parse_date(&period.start_date)?;
    let replaced = moved_renewal_index(period);
    let override_anchor =
        if replaced > 0 { period.next_renewal_override.as_deref().and_then(parse_date) } else { None };
    Some(PeriodSchedule {
        anchor,
        step: period.months(),
        stop: period_coverage_stop_date(period),
        replaced,
        override_anchor,
    })
}

/// `periodChargeDates`: charges billed up through `as_of`.
pub fn period_charge_dates(period: &Period, as_of: &str) -> Vec<String> {
    let mut dates = Vec::new();
    if parse_date(as_of).is_none() || period.start_date.as_str() > as_of {
        return dates;
    }
    let Some(schedule) = period_schedule(period) else { return dates };
    for index in 0..1200 {
        let charge = schedule.charge_at(index);
        if charge.as_str() > as_of || (!schedule.stop.is_empty() && charge >= schedule.stop) {
            break;
        }
        dates.push(charge);
    }
    dates
}

/// `periodElapsedCharges`
pub fn period_elapsed_charges(period: &Period, today: &str) -> i64 {
    period_charge_dates(period, today).len() as i64
}

/// `elapsedPeriods`
pub fn elapsed_periods(subscription: &Subscription, today: &str) -> i64 {
    subscription_periods(subscription).iter().map(|p| period_elapsed_charges(p, today)).sum()
}

/// `paidToDateMinor`
pub fn paid_to_date_minor(subscription: &Subscription, today: &str) -> i64 {
    subscription_periods(subscription).iter().map(|p| p.amount() * period_elapsed_charges(p, today)).sum()
}

/// `hasMixedPeriodCurrencies`
pub fn has_mixed_period_currencies(subscription: &Subscription) -> bool {
    let periods = subscription_periods(subscription);
    periods.len() > 1 && periods.iter().any(|p| p.currency != periods[0].currency)
}

/// `subscribedDays`
pub fn subscribed_days(subscription: &Subscription, today: &str) -> i64 {
    let mut total = 0;
    for period in subscription_periods(subscription) {
        if period.start_date.as_str() > today {
            continue;
        }
        let stop = period_coverage_stop_date(period);
        let end = if !stop.is_empty() && stop.as_str() < today { stop.as_str() } else { today };
        if let Some(days) = days_between(&period.start_date, end).filter(|d| *d > 0) {
            total += days;
        }
    }
    total
}

fn period_whole_months(period: &Period, as_of: &str) -> i64 {
    let (Some(anchor), Some(end)) = (parse_date(&period.start_date), parse_date(as_of)) else { return 0 };
    let mut months = i64::from(end.year - anchor.year) * 12 + i64::from(end.month) - i64::from(anchor.month);
    if end.day < anchor.day {
        months -= 1;
    }
    months.max(0)
}

/// `subscribedMonths`: whole months of coverage across periods.
pub fn subscribed_months(subscription: &Subscription, today: &str) -> i64 {
    let periods = subscription_periods(subscription);
    match periods {
        [] => 0,
        [only] => {
            let stop = period_coverage_stop_date(only);
            period_whole_months(only, if !stop.is_empty() && stop.as_str() < today { &stop } else { today })
        }
        _ => {
            let (mut whole, mut leftover) = (0, 0);
            for period in periods {
                if period.start_date.as_str() > today {
                    continue;
                }
                let stop = period_coverage_stop_date(period);
                let end = if !stop.is_empty() && stop.as_str() < today { stop.as_str() } else { today };
                if end <= period.start_date.as_str() {
                    continue;
                }
                let months = period_whole_months(period, end);
                whole += months;
                let after = add_months_str(&period.start_date, months);
                if let Some(rem) = days_between(&after, end).filter(|r| *r > 0) {
                    leftover += rem;
                }
            }
            whole + leftover.div_euclid(30)
        }
    }
}

/// `subscriptionStatus`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Status {
    Active,
    TopUp,
    Cancelling,
    Scheduled,
    Ended,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Active => "active",
            Status::TopUp => "topup",
            Status::Cancelling => "cancelling",
            Status::Scheduled => "scheduled",
            Status::Ended => "ended",
        }
    }

    /// `RECORD_STATUS_RANK`
    pub fn rank(self) -> u8 {
        match self {
            Status::Active => 0,
            Status::TopUp => 1,
            Status::Cancelling => 2,
            Status::Scheduled => 3,
            Status::Ended => 4,
        }
    }
}

/// `subscriptionStatus`
pub fn subscription_status(subscription: &Subscription, today: &str) -> Status {
    if subscription.is_top_up() {
        return Status::TopUp;
    }
    let periods = subscription_periods(subscription);
    let Some(latest) = periods.last() else { return Status::Ended };
    if let Some(i) = active_period_index(periods, today) {
        let active = &periods[i];
        if successor_of(periods, active).is_some() {
            return Status::Active;
        }
        let stop = period_coverage_stop_date(active);
        return if !stop.is_empty() || !active.auto_renew { Status::Cancelling } else { Status::Active };
    }
    if latest.start_date.as_str() > today { Status::Scheduled } else { Status::Ended }
}

/// `currentCycleProgress`
#[derive(Debug, Clone, PartialEq)]
pub struct CycleProgress {
    pub cycle_start: String,
    pub cycle_end: String,
    pub elapsed_days: i64,
    pub total_days: i64,
    pub percent: i64,
}

/// `currentCycleProgress`
pub fn current_cycle_progress(subscription: &Subscription, today: &str) -> Option<CycleProgress> {
    let active = active_period(subscription, today)?;
    parse_date(&active.start_date)?;
    let stop = period_coverage_stop_date(active);
    let next_boundary = period_scheduled_renewal_date(active, today);
    let mut cycle_end = if !stop.is_empty() && (next_boundary.is_empty() || stop <= next_boundary) {
        stop.clone()
    } else {
        next_boundary
    };
    if cycle_end.is_empty() {
        return None;
    }
    let today_parts = parse_date(today)?;
    let charges = period_charge_dates(active, today);
    let cycle_start = charges.last()?.clone();
    if cycle_end == today {
        cycle_end = period_scheduled_renewal_date(active, &format_date(shift_days(today_parts, 1)));
        if !stop.is_empty() && stop < cycle_end {
            cycle_end = stop;
        }
    }
    let total = days_between(&cycle_start, &cycle_end)?;
    let elapsed = days_between(&cycle_start, today)?;
    if total <= 0 {
        return None;
    }
    let clamped = elapsed.clamp(0, total);
    Some(CycleProgress {
        cycle_start,
        cycle_end,
        elapsed_days: clamped,
        total_days: total,
        percent: js_round(clamped as f64 / total as f64 * 100.0) as i64,
    })
}

// ---------------------------------------------------------------- drafts

fn sort_period_drafts(drafts: &[Period]) -> Vec<Period> {
    let mut sorted = drafts.to_vec();
    sorted.sort_by(|a, b| a.start_date.cmp(&b.start_date));
    sorted
}

/// `periodDrafts`: an earlier plan that ran into the next keeps no end.
pub fn period_drafts(subscription: &Subscription) -> Vec<Period> {
    let periods = subscription_periods(subscription);
    periods
        .iter()
        .enumerate()
        .map(|(index, period)| {
            let Some(next) = periods.get(index + 1) else { return period.clone() };
            let stop = period_coverage_stop_date(period);
            let paid = paid_override(period, if stop.is_empty() { &next.start_date } else { &stop });
            Period {
                auto_renew: false,
                next_renewal_override: paid,
                end_date: (!stop.is_empty() && stop != next.start_date).then_some(stop),
                ..period.clone()
            }
        })
        .collect()
}

/// `settlePeriodDrafts`: an open earlier plan stops where the next starts.
pub fn settle_period_drafts(drafts: &[Period]) -> Vec<Period> {
    let sorted = sort_period_drafts(drafts);
    sorted
        .iter()
        .enumerate()
        .map(|(index, period)| {
            let Some(next) = sorted.get(index + 1) else { return period.clone() };
            let end =
                period.end_date.clone().filter(|e| parse_date(e).is_some()).unwrap_or_else(|| next.start_date.clone());
            Period {
                auto_renew: false,
                next_renewal_override: paid_override(period, &end),
                end_date: Some(end),
                ..period.clone()
            }
        })
        .collect()
}

/// `periodDraftError`: the first draft that cannot be saved.
pub fn period_draft_error(drafts: &[Period], today: &str, fx: Fx) -> Option<(String, &'static str)> {
    let sorted = sort_period_drafts(drafts);
    for (index, period) in sorted.iter().enumerate() {
        let next = sorted.get(index + 1);
        let fail = |code: &'static str| Some((period.id.clone(), code));
        let Some(amount) = period.amount_minor.filter(|a| *a >= 0) else { return fail("amount") };
        if fx.fraction_digits(&period.currency) == Some(0) && amount % 100 != 0 {
            return fail("wholeAmount");
        }
        if !is_date_string(&period.start_date) {
            return fail("startDate");
        }
        if period.start_date.as_str() > today {
            return fail("futureDate");
        }
        if next.is_some_and(|n| n.start_date == period.start_date) {
            return fail("sameStart");
        }
        let end = period.end_date.as_deref().filter(|e| parse_date(e).is_some());
        if end.is_some_and(|e| e <= period.start_date.as_str()) {
            return fail("endDate");
        }
        if let (Some(e), Some(n)) = (end, next)
            && e > n.start_date.as_str()
        {
            return fail("overlap");
        }
        let over = if next.is_some() {
            None
        } else {
            period.next_renewal_override.as_deref().filter(|o| parse_date(o).is_some())
        };
        if over.is_some_and(|o| o <= period.start_date.as_str()) {
            return fail("renewalDate");
        }
    }
    None
}

/// `newPeriodDraft`: a later plan starts today; an earlier one starts a
/// cycle before its neighbour.
pub fn new_period_draft(neighbour: Option<&Period>, earlier: bool, today: &str) -> Period {
    let interval = neighbour.map_or("month", |n| n.interval);
    let interval_count = neighbour.map_or(1, |n| n.interval_count.clamp(1, 24));
    let mut base = Period {
        id: generated_id("per"),
        plan_name: String::new(),
        amount_minor: None,
        currency: neighbour.map_or_else(|| "USD".to_string(), |n| n.currency.clone()),
        interval,
        interval_count,
        start_date: today.to_string(),
        end_date: None,
        auto_renew: !earlier,
        next_renewal_override: None,
    };
    if earlier && let Some(n) = neighbour {
        let start = add_months_str(&n.start_date, -interval_months(interval, interval_count));
        let start = if start.is_empty() { today.to_string() } else { start };
        base.start_date = if start.as_str() < today { start } else { today.to_string() };
    }
    base
}
