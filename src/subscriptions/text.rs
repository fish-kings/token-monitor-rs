//! What a recorded subscription reads — port of upstream
//! `src/shared/subscriptionText.js` (price, cadence, dates, elapsed time),
//! shared by the Subscriptions view, Home, the Dashboard and the plan-cell
//! hover card so every surface words a record the same way.

use chrono::Datelike;
use tm_core::subscription::{self as model, Fx, Period, Subscription};

use crate::i18n::{t, t_with};

/// `providerLabel`: the configured-tool name, `Custom` for a custom service.
pub fn provider_label(provider: &str) -> String {
    if model::is_custom_provider(provider) {
        return t("settings.subscriptions.customService").to_string();
    }
    let label = tm_core::limits::catalog::provider_settings_label(provider);
    if label.is_empty() { provider.to_string() } else { label.to_string() }
}

/// `serviceLabel`
pub fn service_label(s: &Subscription) -> String {
    if s.is_custom() {
        let name = s.custom_name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
        return t("settings.subscriptions.customService").to_string();
    }
    provider_label(&s.provider)
}

/// `recordRowTitle`
pub fn record_row_title(s: &Subscription, account_label: &str, plan_name: &str) -> String {
    if !account_label.is_empty() {
        return account_label.to_string();
    }
    if !plan_name.is_empty() {
        return plan_name.to_string();
    }
    if s.is_bound() {
        return service_label(s);
    }
    t(if s.is_top_up() { "settings.subscriptions.kindTopUp" } else { "subscriptions.plans.untitled" }).to_string()
}

fn palette_pick(seed: &str) -> &'static str {
    let mut hash: u32 = 0;
    for unit in seed.encode_utf16() {
        hash = hash.wrapping_mul(31).wrapping_add(u32::from(unit));
    }
    model::CUSTOM_SERVICE_COLORS[(hash as usize) % model::CUSTOM_SERVICE_COLORS.len()]
}

/// `serviceColor`: a custom service's colour, else the brand colour.
pub fn service_color_hex(s: &Subscription) -> Option<String> {
    if s.is_custom() {
        if !s.custom_color.is_empty() {
            return Some(s.custom_color.clone());
        }
        let seed = if !s.custom_name.is_empty() {
            s.custom_name.clone()
        } else if !s.id.is_empty() {
            s.id.clone()
        } else {
            "custom".into()
        };
        return Some(palette_pick(&seed).to_string());
    }
    None
}

/// `serviceColor` as a paint colour.
pub fn service_color(s: &Subscription) -> gpui_kit::Rgba {
    if let Some(hex) = service_color_hex(s) {
        return hex_color(&hex);
    }
    let id = s.provider.trim().to_lowercase();
    if tm_core::catalog::vendor(&id).is_some() {
        return crate::ui::vendor_fill(&id);
    }
    hex_color(palette_pick(&id))
}

pub fn hex_color(hex: &str) -> gpui_kit::Rgba {
    let v = u32::from_str_radix(hex.trim_start_matches('#'), 16).unwrap_or(0x6366f1);
    gpui_kit::rgb(v)
}

fn symbol_for(currency: &str) -> String {
    tm_core::currency::currency(currency).symbol.to_string()
}

fn digits(currency: &str) -> usize {
    tm_core::currency::currency(currency).fraction_digits as usize
}

/// en-US grouping of an already-rounded decimal string.
pub fn group_thousands(text: &str) -> String {
    let (sign, rest) = text.strip_prefix('-').map_or(("", text), |r| ("-", r));
    let (int, frac) = rest.split_once('.').map_or((rest, None), |(i, f)| (i, Some(f)));
    let mut out = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    match frac {
        Some(f) => format!("{sign}{out}.{f}"),
        None => format!("{sign}{out}"),
    }
}

/// `unitsText`: `toFixed(fractionDigits)`, no grouping.
pub fn units_text(currency: &str, units: f64) -> String {
    format!("{}{units:.prec$}", symbol_for(currency), prec = digits(currency))
}

/// The active display currency and its rates.
pub fn display_currency() -> String {
    tm_core::currency::active().0.to_string()
}

/// `usdText`: a USD total in the display currency.
pub fn usd_text(fx: Fx, display: &str, usd: f64, whole: bool) -> String {
    let code = tm_core::currency::normalize(display);
    let units = fx.convert_usd(if usd.is_finite() { usd } else { 0.0 }, code).unwrap_or(usd);
    if !whole {
        return units_text(code, units);
    }
    format!("{}{}", symbol_for(code), group_thousands(&format!("{:.0}", model_round(units))))
}

fn model_round(x: f64) -> f64 {
    (x + 0.5).floor()
}

/// `minorText`
pub fn minor_text(currency: &str, amount_minor: i64) -> String {
    units_text(currency, amount_minor as f64 / 100.0)
}

/// `priceMinorText`: grouped, no `.00` on a whole amount.
pub fn price_minor_text(currency: &str, amount_minor: i64) -> String {
    let units = amount_minor as f64 / 100.0;
    let prec = if amount_minor % 100 == 0 { 0 } else { digits(currency) };
    format!("{}{}", symbol_for(currency), group_thousands(&format!("{units:.prec$}")))
}

/// `cadenceText`: `month`, `year`, `every 3 months`.
pub fn cadence_text(interval: &str, count: i64) -> String {
    let unit =
        t(if interval == "year" { "settings.subscriptions.unitYear" } else { "settings.subscriptions.unitMonth" });
    if count == 1 {
        unit.to_string()
    } else {
        t_with("settings.subscriptions.everyN", &[("count", &count.to_string()), ("unit", &unit)]).to_string()
    }
}

/// `daysText`: `Today` on the day itself, else `N days left`.
pub fn days_text(days: i64) -> String {
    if days == 0 {
        t("subscription.tooltip.today").to_string()
    } else {
        t_with("subscription.tooltip.daysLeft", &[("days", &days.to_string())]).to_string()
    }
}

fn lang() -> &'static str {
    crate::i18n::resolved_language()
}

fn month_short(month: u32) -> String {
    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    const ES: [&str; 12] = ["ene", "feb", "mar", "abr", "may", "jun", "jul", "ago", "sept", "oct", "nov", "dic"];
    const PT: [&str; 12] =
        ["jan.", "fev.", "mar.", "abr.", "mai.", "jun.", "jul.", "ago.", "set.", "out.", "nov.", "dez."];
    let i = (month.clamp(1, 12) - 1) as usize;
    match lang() {
        l if l.starts_with("es") => ES[i].into(),
        l if l.starts_with("pt") => PT[i].into(),
        _ => EN[i].into(),
    }
}

fn weekday_short(date: chrono::NaiveDate) -> String {
    let i = date.weekday().num_days_from_sunday() as usize;
    match lang() {
        l if l.starts_with("zh") => ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][i].into(),
        l if l.starts_with("ja") => ["日", "月", "火", "水", "木", "金", "土"][i].into(),
        l if l.starts_with("ko") => ["일", "월", "화", "수", "목", "금", "토"][i].into(),
        l if l.starts_with("es") => ["dom", "lun", "mar", "mié", "jue", "vie", "sáb"][i].into(),
        l if l.starts_with("pt") => ["dom.", "seg.", "ter.", "qua.", "qui.", "sex.", "sáb."][i].into(),
        _ => ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"][i].into(),
    }
}

fn naive(date: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(date.get(..10)?, "%Y-%m-%d").ok()
}

/// `toLocaleDateString(locale, { [year], month: 'short', day })`.
fn locale_date(date: chrono::NaiveDate, year: bool) -> String {
    let (y, m, d) = (date.year(), date.month(), date.day());
    match lang() {
        l if l.starts_with("zh") || l.starts_with("ja") => {
            if year {
                format!("{y}年{m}月{d}日")
            } else {
                format!("{m}月{d}日")
            }
        }
        l if l.starts_with("ko") => {
            if year {
                format!("{y}년 {m}월 {d}일")
            } else {
                format!("{m}월 {d}일")
            }
        }
        l if l.starts_with("es") || l.starts_with("pt") => {
            let sep = if l.starts_with("pt") { " de " } else { " " };
            if year { format!("{d}{sep}{}{sep}{y}", month_short(m)) } else { format!("{d}{sep}{}", month_short(m)) }
        }
        _ => {
            if year {
                format!("{} {d}, {y}", month_short(m))
            } else {
                format!("{} {d}", month_short(m))
            }
        }
    }
}

/// `dateText`: the full date.
pub fn date_text(date: &str) -> String {
    naive(date).map_or(String::new(), |d| locale_date(d, true))
}

/// `shortDateText`: the year only when it is not this one.
pub fn short_date_text(date: &str, today: &str) -> String {
    let same_year = date.get(..4) == today.get(..4);
    naive(date).map_or(String::new(), |d| locale_date(d, !same_year))
}

/// `dayText`: with the weekday (`Mon, Dec 14`).
pub fn day_text(date: &str) -> String {
    let Some(d) = naive(date) else { return String::new() };
    let wd = weekday_short(d);
    let md = locale_date(d, false);
    match lang() {
        l if l.starts_with("zh") || l.starts_with("ja") || l.starts_with("ko") => format!("{md} {wd}"),
        l if l.starts_with("es") || l.starts_with("pt") => format!("{wd}, {md}"),
        _ => format!("{wd}, {md}"),
    }
}

/// `elapsedText`: how long the user has been paying, plus what it adds up to.
pub fn elapsed_text(fx: Fx, s: &Subscription, today: &str, display: &str) -> String {
    let periods = model::subscription_periods(s);
    let first = model::first_start_date(s);
    let first = if first.is_empty() { s.start_date.clone().unwrap_or_default() } else { first };
    let stop = model::coverage_stop_date(s);
    let as_of = if !stop.is_empty() && stop.as_str() < today { stop.as_str() } else { today };
    let since = model::days_between(&first, as_of);
    if since.is_some_and(|d| d < 0) {
        return t("subscription.tooltip.notStarted").to_string();
    }
    let months = model::subscribed_months(s, as_of);
    let days = if periods.len() > 1 { model::subscribed_days(s, today) } else { since.unwrap_or(0).max(0) };
    let elapsed = if months >= 1 {
        t_with("subscription.tooltip.months", &[("months", &months.to_string())])
    } else {
        t_with("subscription.tooltip.daysCount", &[("days", &days.to_string())])
    };
    let total = paid_to_date_text(fx, s, today, display, false);
    format!("{elapsed} · {}", t_with("subscription.tooltip.paidTotal", &[("total", &total)]))
}

/// `paidToDateText`
pub fn paid_to_date_text(fx: Fx, s: &Subscription, today: &str, display: &str, reading: bool) -> String {
    let format = |cur: &str, minor: i64| if reading { price_minor_text(cur, minor) } else { minor_text(cur, minor) };
    if model::has_mixed_period_currencies(s) {
        let target = if !display.is_empty() {
            display.to_string()
        } else if !s.currency.is_empty() {
            s.currency.clone()
        } else {
            "USD".into()
        };
        let usd = model::paid_to_date_usd(s, fx, today);
        let converted = if target == "USD" { usd } else { fx.convert_usd(usd, &target).unwrap_or(usd) };
        return format(&target, model_round(converted * 100.0) as i64);
    }
    format(&s.currency, model::paid_to_date_minor(s, today))
}

/// `writeErrorKey`: the message for a refused write.
pub fn write_error_key(code: &str) -> &'static str {
    if code.contains("stale_write") {
        "settings.subscriptions.errorStaleWrite"
    } else if code.contains("icloud_adoption_unconfirmed") {
        "settings.subscriptions.errorIcloudAdoptionUnconfirmed"
    } else if code.contains("hub_rejected") {
        "settings.subscriptions.errorHubRejected"
    } else if code.contains("hub_outdated") {
        "settings.subscriptions.errorHubOutdated"
    } else if [
        "icloud_unavailable",
        "icloud_stopped",
        "icloud_write_failed",
        "root-create-failed",
        "subscription-write-failed",
    ]
    .iter()
    .any(|c| code.contains(c))
    {
        "settings.subscriptions.errorIcloudWrite"
    } else if code.contains("write_failed") {
        "settings.subscriptions.errorWriteFailed"
    } else if code.contains("hub_changed") {
        "settings.subscriptions.errorHubChanged"
    } else {
        "settings.subscriptions.errorHubWrite"
    }
}

/// `PERIOD_ERROR_KEYS` / `periodErrorText`
pub fn period_error_text(code: &str, currency: &str) -> String {
    let key = match code {
        "amount" => "errorAmount",
        "wholeAmount" => "errorWholeAmount",
        "futureDate" => "errorFutureDate",
        "sameStart" => "errorSameStart",
        "endDate" => "errorEndDate",
        "overlap" => "errorOverlap",
        "renewalDate" => "errorRenewalDate",
        _ => "errorStartDate",
    };
    t_with(&format!("settings.subscriptions.{key}"), &[("currency", currency)]).to_string()
}

/// `topUpEntryDetailText`: `paid → credited`.
pub fn top_up_entry_detail_text(s: &Subscription, entry: &model::TopUp) -> String {
    let paid = minor_text(&s.currency, entry.amount_minor);
    match entry.credit_amount_minor {
        Some(credit) => {
            let cur = if entry.credit_currency.is_empty() { &s.currency } else { &entry.credit_currency };
            format!("{paid} → {}", minor_text(cur, credit))
        }
        None => paid,
    }
}

/// One `periodSummaries` row.
#[derive(Debug, Clone)]
pub struct PlanSummary {
    pub id: String,
    pub title: String,
    pub price: String,
    pub dates: String,
    pub live: bool,
    pub ended: bool,
}

/// `periodSummaries`: newest first.
pub fn period_summaries(drafts: &[Period], today: &str) -> Vec<PlanSummary> {
    let settled = model::settle_period_drafts(drafts);
    let n = settled.len();
    let mut out: Vec<PlanSummary> = settled
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let stop = model::period_coverage_stop_date(p);
            let live = i + 1 == n && stop.is_empty();
            let start = short_date_text(&p.start_date, today);
            PlanSummary {
                id: p.id.clone(),
                title: if p.plan_name.is_empty() {
                    t("subscriptions.plans.untitled").to_string()
                } else {
                    p.plan_name.clone()
                },
                price: p.amount_minor.filter(|a| *a >= 0).map_or(String::new(), |a| {
                    format!("{} / {}", price_minor_text(&p.currency, a), cadence_text(p.interval, p.interval_count))
                }),
                dates: if live {
                    t_with("subscriptions.plans.since", &[("date", &start)]).to_string()
                } else {
                    format!("{start} → {}", short_date_text(&stop, today))
                },
                live,
                ended: !stop.is_empty() && stop.as_str() <= today,
            }
        })
        .collect();
    out.reverse();
    out
}

/// One `recordSummary` row.
#[derive(Debug, Clone)]
pub struct SummaryRow {
    pub key: &'static str,
    pub label: String,
    pub value: String,
    pub muted: bool,
    pub urgent: bool,
    pub state: &'static str,
}

fn row(key: &'static str, label: String, value: String) -> SummaryRow {
    SummaryRow { key, label, value, muted: false, urgent: false, state: "" }
}

/// `recordSummary`: what a saved record is, at a glance.
pub fn record_summary(record: &Subscription, today: &str, account_label: &str) -> (Vec<SummaryRow>, Vec<PlanSummary>) {
    let mut rows = Vec::new();
    let custom = record.is_custom();
    let uses_account_name = custom || (!account_label.is_empty() && !record.is_bound());
    let account = SummaryRow {
        muted: account_label.is_empty(),
        ..row(
            "account",
            t(if uses_account_name {
                "settings.subscriptions.customAccountName"
            } else {
                "settings.subscriptions.account"
            })
            .to_string(),
            if account_label.is_empty() {
                t("subscriptions.summary.unbound").to_string()
            } else {
                account_label.to_string()
            },
        )
    };
    let note = |rows: &mut Vec<SummaryRow>| {
        if !record.note.is_empty() {
            rows.push(row("note", t("settings.subscriptions.noteField").to_string(), record.note.clone()));
        }
    };
    if record.is_top_up() {
        if let Some(last) = model::last_top_up(record) {
            rows.push(row(
                "lastTopUp",
                t("subscriptions.summary.lastTopUp").to_string(),
                format!(
                    "{} · {}",
                    short_date_text(&last.date, today),
                    price_minor_text(&record.currency, last.amount_minor)
                ),
            ));
        }
        rows.push(row(
            "entries",
            t("subscriptions.summary.entries").to_string(),
            t_with("subscriptions.summary.entryCount", &[("count", &record.top_ups.len().to_string())]).to_string(),
        ));
        if !custom || !account_label.is_empty() {
            rows.push(account);
        }
        note(&mut rows);
        return (rows, Vec::new());
    }
    let plan = model::current_period(record, today);
    let (name, currency, amount, interval, count) = plan.map_or(
        (
            record.plan_name.as_str(),
            record.currency.as_str(),
            record.amount_minor,
            record.interval,
            record.interval_count,
        ),
        |p| (p.plan_name.as_str(), p.currency.as_str(), p.amount(), p.interval, p.interval_count),
    );
    let price = format!("{} / {}", price_minor_text(currency, amount), cadence_text(interval, count));
    rows.push(row(
        "plan",
        t("subscriptions.summary.plan").to_string(),
        if name.is_empty() { price } else { format!("{name} · {price}") },
    ));
    let next = model::next_renewal_date(record, today);
    let stop = model::coverage_stop_date(record);
    if !next.is_empty() {
        let days = model::days_between(today, &next).unwrap_or(0);
        rows.push(SummaryRow {
            urgent: days <= 3,
            state: "renewing",
            ..row(
                "next",
                t("subscriptions.summary.next").to_string(),
                format!("{} · {}", short_date_text(&next, today), days_text(days)),
            )
        });
    } else if !stop.is_empty() && stop.as_str() > today {
        let days = model::days_between(today, &stop).unwrap_or(0);
        rows.push(SummaryRow {
            state: "ending",
            ..row(
                "next",
                t("settings.subscriptions.coverageEnd").to_string(),
                format!("{} · {}", short_date_text(&stop, today), days_text(days)),
            )
        });
    } else if !stop.is_empty() {
        rows.push(SummaryRow {
            muted: true,
            state: "ended",
            ..row("next", t("subscriptions.summary.ended").to_string(), short_date_text(&stop, today))
        });
    }
    if !custom || !account_label.is_empty() {
        rows.push(account);
    }
    note(&mut rows);
    let plans = if model::subscription_periods(record).len() > 1 {
        period_summaries(&model::period_drafts(record), today)
    } else {
        Vec::new()
    };
    (rows, plans)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn prices_read_like_upstream() {
        assert_eq!(price_minor_text("HKD", 138_900), "HK$1,389");
        assert_eq!(price_minor_text("USD", 1240), "$12.40");
        assert_eq!(price_minor_text("USD", 2000), "$20");
        assert_eq!(minor_text("JPY", 150_000), "JP¥1500");
        assert_eq!(group_thousands("1234567.5"), "1,234,567.5");
        let r: std::collections::BTreeMap<String, f64> = [("USD".to_string(), 1.0)].into();
        assert_eq!(usd_text(Fx::Rates(&r), "USD", 5500.2, true), "$5,500");
    }
}
