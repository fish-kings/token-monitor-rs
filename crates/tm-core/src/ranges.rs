//! Native usage ranges: Yesterday, This week, Last 7 days and Last 30 days.
//!
//! Ports upstream `src/shared/usage/scanWindows.js` (`nativeRangeStart`,
//! `nativeRangePastDays`, `planScanWindows`), `composeNativeRanges` /
//! the past-range half of `collectUsageOnce` in `collector.js`, and the
//! History-derived fallback of `renderer/fixedPeriodRanges.js`
//! (`rangeForSelection`, `weekStartsOn`, `dailyWithLiveToday`,
//! `derivePeriod`, `summaryForDaily`).
//!
//! A full scan reports each of the 29 past local days as its own window
//! (`d<YYYY-MM-DD>`); the ranges are the past days merged per range plus the
//! live Today period. Delta ticks reuse the anchor's past ranges (the past is
//! closed) with the new Today. Without day windows (an old scanner, a range
//! the anchor did not compose for) the UI derives the totals from History
//! instead, without sessions or projects.

use std::collections::BTreeMap;

use crate::PeriodKind;
use crate::history::{Day, History, day_key_add_days};
use crate::usage::{Period, Totals, merge_periods};

/// `NATIVE_RANGE_PAST_DAYS`: the past days a full scan reports.
pub const NATIVE_RANGE_PAST_DAYS: i64 = 29;

/// Day of the week (0 = Sunday) of a `YYYY-MM-DD` key, by UTC arithmetic.
fn weekday(key: &str) -> Option<i64> {
    let b = key.as_bytes();
    if b.len() != 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, m, d): (i64, i64, i64) = (key[0..4].parse().ok()?, key[5..7].parse().ok()?, key[8..10].parse().ok()?);
    // Days since 1970-01-01 (a Thursday), Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days + 4).rem_euclid(7))
}

/// `nativeRangeStart`: the first day of `kind` for `today`.
pub fn native_range_start(kind: PeriodKind, today: &str, week_starts_on: u32) -> String {
    match kind {
        PeriodKind::Yesterday => day_key_add_days(today, -1),
        PeriodKind::Last7 => day_key_add_days(today, -6),
        PeriodKind::Last30 => day_key_add_days(today, -NATIVE_RANGE_PAST_DAYS),
        PeriodKind::Week => {
            let wd = weekday(today).unwrap_or(1);
            day_key_add_days(today, -((wd - week_starts_on as i64 + 7) % 7))
        }
        PeriodKind::Today => today.to_string(),
        PeriodKind::Month => format!("{}-01", today.get(..7).unwrap_or(today)),
        PeriodKind::AllTime => String::new(),
    }
}

/// `rangeForSelection`: the inclusive `(start, end)` a range covers.
pub fn range_for(kind: PeriodKind, today: &str, week_starts_on: u32) -> Option<(String, String)> {
    if !kind.is_range() {
        return None;
    }
    let start = native_range_start(kind, today, week_starts_on);
    let end = if kind == PeriodKind::Yesterday { start.clone() } else { today.to_string() };
    Some((start, end))
}

/// `nativeRangePastDays`: the past days a full scan reports, newest first.
pub fn native_range_past_days(today: &str) -> Vec<String> {
    (1..=NATIVE_RANGE_PAST_DAYS).map(|i| day_key_add_days(today, -i)).collect()
}

/// `weekStartsOn(locale)`: CLDR's first day of the week for the locale's
/// region (0 = Sunday, 1 = Monday, 6 = Saturday); ISO Monday otherwise.
/// A tag without a region takes its language's likely region, as
/// `Intl.Locale.getWeekInfo()` does.
pub fn week_starts_on(locale: &str) -> u32 {
    const SUNDAY: &[&str] = &[
        "AG", "AS", "BD", "BR", "BS", "BT", "BW", "BZ", "CA", "CO", "DM", "DO", "ET", "GT", "GU", "HK", "HN", "ID",
        "IL", "IN", "JM", "JP", "KE", "KH", "KR", "LA", "MH", "MM", "MO", "MT", "MX", "MZ", "NI", "NP", "PA", "PE",
        "PH", "PK", "PR", "PT", "PY", "SA", "SG", "SV", "TH", "TT", "TW", "UM", "US", "VE", "VI", "WS", "YE", "ZA",
        "ZW",
    ];
    const SATURDAY: &[&str] =
        &["AE", "AF", "BH", "DJ", "DZ", "EG", "IQ", "IR", "JO", "KW", "LY", "OM", "QA", "SD", "SY"];
    const LIKELY: &[(&str, &str)] = &[
        ("en", "US"),
        ("zh", "CN"),
        ("ja", "JP"),
        ("ko", "KR"),
        ("pt", "BR"),
        ("es", "ES"),
        ("he", "IL"),
        ("hi", "IN"),
        ("th", "TH"),
        ("id", "ID"),
        ("ar", "EG"),
        ("fa", "IR"),
    ];
    let tag = locale.replace('_', "-");
    let mut parts = tag.split('-');
    let language = parts.next().unwrap_or("").to_ascii_lowercase();
    let region = parts
        .filter(|p| p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()))
        .map(|p| p.to_ascii_uppercase())
        .next()
        .or_else(|| {
            // zh-Hant → TW
            (language == "zh" && tag.to_ascii_lowercase().contains("hant")).then(|| "TW".to_string())
        })
        .or_else(|| LIKELY.iter().find(|(l, _)| *l == language).map(|(_, r)| r.to_string()));
    match region.as_deref() {
        Some(r) if SUNDAY.contains(&r) => 0,
        Some(r) if SATURDAY.contains(&r) => 6,
        _ => 1,
    }
}

/// The past part of every native range for one calendar day
/// (`nativePastRanges` in the anchor): past days merged per range.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NativePastRanges {
    pub today_key: String,
    pub week_starts_on: u32,
    pub starts: BTreeMap<PeriodKind, String>,
    pub periods: BTreeMap<PeriodKind, Period>,
}

impl NativePastRanges {
    /// From a full scan's past days (`d<key>` windows), keyed by day.
    pub fn from_days(days: &BTreeMap<String, Period>, today: &str, week_starts_on: u32) -> Self {
        let mut starts = BTreeMap::new();
        let mut periods = BTreeMap::new();
        for kind in PeriodKind::RANGES {
            let start = native_range_start(kind, today, week_starts_on);
            let selected = days.iter().filter(|(k, _)| k.as_str() >= start.as_str()).map(|(_, p)| p);
            periods.insert(kind, merge_periods(selected));
            starts.insert(kind, start);
        }
        Self { today_key: today.to_string(), week_starts_on, starts, periods }
    }

    /// `matchingNativePastRanges`: usable for this day and week start.
    pub fn matches(&self, today: &str, week_starts_on: u32) -> bool {
        self.today_key == today
            && self.week_starts_on == week_starts_on
            && PeriodKind::RANGES.iter().all(|k| {
                self.periods.contains_key(k)
                    && self.starts.get(k).map(String::as_str)
                        == Some(native_range_start(*k, today, week_starts_on).as_str())
            })
    }
}

/// Composed ranges and their windows.
pub type ComposedRanges = (BTreeMap<PeriodKind, Period>, BTreeMap<PeriodKind, (String, String)>);

/// `composeNativeRanges`: Yesterday is the past day alone; the others add the
/// live Today. `None` when All Time starts after Last 30 days does (the scan
/// cannot establish the range).
pub fn compose_native_ranges(past: &NativePastRanges, today: &Period, all_time_since: &str) -> Option<ComposedRanges> {
    let last30 = past.starts.get(&PeriodKind::Last30)?;
    if all_time_since > last30.as_str() {
        return None;
    }
    let mut ranges = BTreeMap::new();
    let mut windows = BTreeMap::new();
    for kind in PeriodKind::RANGES {
        let start = past.starts.get(&kind)?.clone();
        let period = past.periods.get(&kind)?;
        let end = if kind == PeriodKind::Yesterday { start.clone() } else { past.today_key.clone() };
        let composed = if kind == PeriodKind::Yesterday { period.clone() } else { merge_periods([period, today]) };
        ranges.insert(kind, composed);
        windows.insert(kind, (start, end));
    }
    Some((ranges, windows))
}

// ---------------------------------------------------------------- History

/// `dailyForRange` with `dailyWithLiveToday`: one row per calendar day of
/// the range; Today's row is the live period when it reads at least as high.
pub fn daily_for_range(
    history: &History,
    start: &str,
    end: &str,
    today: &str,
    live_today: Option<&Period>,
) -> Vec<Day> {
    let mut by_date: BTreeMap<String, Day> = history
        .daily
        .iter()
        .filter(|d| d.date.as_str() >= start && d.date.as_str() <= end)
        .map(|d| (d.date.clone(), d.clone()))
        .collect();
    if let Some(period) = live_today
        && today >= start
        && today <= end
    {
        let live = day_from_period(period, today, by_date.get(today));
        if by_date.get(today).is_none_or(|prev| live.tokens >= prev.tokens) {
            by_date.insert(today.to_string(), live);
        }
    }
    let mut rows = Vec::new();
    let mut date = start.to_string();
    while date.as_str() <= end {
        rows.push(by_date.remove(&date).unwrap_or_else(|| Day { date: date.clone(), ..Day::default() }));
        let next = day_key_add_days(&date, 1);
        if next == date {
            break;
        }
        date = next;
    }
    rows
}

/// `rowFromLivePeriod`: a History row from the live Today period (messages
/// and active time come from the History row it replaces).
fn day_from_period(period: &Period, date: &str, previous: Option<&Day>) -> Day {
    let bucket = |t: &Totals, messages: u64| crate::history::Bucket {
        tokens: t.tokens,
        cost: t.cost_usd,
        messages,
        unpriced: t.unpriced,
        cache_read: t.cache_read,
        cache_write: t.cache_write,
        output: t.output,
        unclassified: 0,
    };
    let t = &period.totals;
    Day {
        date: date.to_string(),
        tokens: t.tokens,
        cost: t.cost_usd,
        unpriced: t.unpriced,
        messages: previous.map_or(0, |p| p.messages),
        cache_read: t.cache_read,
        cache_write: t.cache_write,
        output: t.output,
        unclassified: 0,
        active_time_ms: previous.map_or(0, |p| p.active_time_ms),
        per_client: period
            .clients
            .iter()
            .map(|(k, v)| {
                let messages = previous.and_then(|p| p.per_client.get(k)).map_or(0, |b| b.messages);
                (k.clone(), bucket(v, messages))
            })
            .collect(),
        per_model: period.models.iter().map(|(k, v)| (k.clone(), bucket(v, 0))).collect(),
        token_intensity: 0,
        cost_intensity: 0,
    }
}

/// `derivePeriod`: totals, tools and models of a range from History rows
/// (no sessions or projects; `antigravity-cli` folds into `antigravity`).
pub fn derive_period(rows: &[Day]) -> Period {
    let mut period = Period::default();
    let add = |target: &mut Totals, b: &crate::history::Bucket| {
        target.tokens += b.tokens;
        target.cost_usd += b.cost;
        target.unpriced += b.unpriced.min(b.tokens);
        target.cache_read += b.cache_read;
        target.cache_write += b.cache_write;
        target.output += b.output;
    };
    for row in rows {
        let t = &mut period.totals;
        t.tokens += row.tokens;
        t.cost_usd += row.cost;
        t.unpriced += row.unpriced.min(row.tokens);
        t.cache_read += row.cache_read;
        t.cache_write += row.cache_write;
        t.output += row.output;
        for (client, b) in &row.per_client {
            let client = if client == "antigravity-cli" { "antigravity" } else { client.as_str() };
            add(period.clients.entry(client.to_string()).or_default(), b);
        }
        for (model, b) in &row.per_model {
            add(period.models.entry(model.clone()).or_default(), b);
        }
    }
    period
}

/// `summaryForDaily`: the range's Trends stat cards.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RangeSummary {
    pub active_days: u64,
    pub current_streak: u64,
    pub active_time_ms: u64,
    pub peak_day_tokens: u64,
}

pub fn summary_for_daily(rows: &[Day]) -> RangeSummary {
    let current_streak = rows.iter().rev().take_while(|r| r.tokens > 0).count() as u64;
    RangeSummary {
        active_days: rows.iter().filter(|r| r.tokens > 0).count() as u64,
        current_streak,
        active_time_ms: rows.iter().map(|r| r.active_time_ms).sum(),
        peak_day_tokens: rows.iter().map(|r| r.tokens).max().unwrap_or(0),
    }
}

/// `fixedPeriodSnapshot`'s ready state: the range, its rows and the derived
/// period.
#[derive(Debug, Clone, PartialEq)]
pub struct HistoryRange {
    pub start: String,
    pub end: String,
    pub rows: Vec<Day>,
    pub period: Period,
    pub summary: RangeSummary,
}

pub fn history_range(
    history: &History,
    kind: PeriodKind,
    today: &str,
    week_starts_on: u32,
    live_today: Option<&Period>,
) -> Option<HistoryRange> {
    let (start, end) = range_for(kind, today, week_starts_on)?;
    let rows = daily_for_range(history, &start, &end, today, live_today);
    Some(HistoryRange { period: derive_period(&rows), summary: summary_for_daily(&rows), start, end, rows })
}

/// The range's one day that Today's live usage confirms when History cannot
/// cover it (`resolvePeriodData`'s partial accounting); `None` for a range
/// without today.
pub fn confirmed_today(kind: PeriodKind, today: &str, week_starts_on: u32, live_today: &Period) -> Option<Period> {
    let (start, end) = range_for(kind, today, week_starts_on)?;
    if today < start.as_str() || today > end.as_str() {
        return None;
    }
    history_range(&History::default(), kind, today, week_starts_on, Some(live_today)).map(|r| r.period)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usage::period_from_report;
    use serde_json::json;

    fn period(client: &str, session: &str, tokens: u64) -> Period {
        period_from_report(&json!({ "entries": [{ "client": client, "sessionId": session, "input": tokens }] }))
    }

    #[test]
    fn range_starts_follow_upstream() {
        // 2026-12-18 is a Friday.
        assert_eq!(weekday("2026-12-18"), Some(5));
        assert_eq!(native_range_start(PeriodKind::Yesterday, "2026-12-18", 1), "2026-12-17");
        assert_eq!(native_range_start(PeriodKind::Last7, "2026-12-18", 1), "2026-12-12");
        assert_eq!(native_range_start(PeriodKind::Last30, "2026-12-18", 1), "2026-11-19");
        assert_eq!(native_range_start(PeriodKind::Week, "2026-12-18", 1), "2026-12-14");
        assert_eq!(native_range_start(PeriodKind::Week, "2026-12-18", 0), "2026-12-13");
        assert_eq!(native_range_start(PeriodKind::Week, "2026-12-14", 1), "2026-12-14");
        assert_eq!(native_range_start(PeriodKind::Week, "2026-12-19", 6), "2026-12-19");
        assert_eq!(range_for(PeriodKind::Yesterday, "2026-12-18", 1), Some(("2026-12-17".into(), "2026-12-17".into())));
        assert_eq!(range_for(PeriodKind::Month, "2026-12-18", 1), None);
        let days = native_range_past_days("2026-12-18");
        assert_eq!(days.len(), 29);
        assert_eq!(days[0], "2026-12-17");
        assert_eq!(days[28], "2026-11-19");
    }

    #[test]
    fn today_confirms_ranges_without_history() {
        let live = period("codex", "s", 7);
        for kind in PeriodKind::RANGES {
            let tokens = confirmed_today(kind, "2026-12-18", 1, &live).map(|p| p.totals.tokens);
            assert_eq!(tokens, (kind != PeriodKind::Yesterday).then_some(7), "{kind:?}");
        }
        assert!(confirmed_today(PeriodKind::Month, "2026-12-18", 1, &live).is_none());
    }

    #[test]
    fn week_start_by_locale() {
        assert_eq!(week_starts_on("en"), 0);
        assert_eq!(week_starts_on("en-GB"), 1);
        assert_eq!(week_starts_on("zh-CN"), 1);
        assert_eq!(week_starts_on("zh-TW"), 0);
        assert_eq!(week_starts_on("ja"), 0);
        assert_eq!(week_starts_on("de_DE"), 1);
        assert_eq!(week_starts_on("es"), 1);
        assert_eq!(week_starts_on("ar-EG"), 6);
        assert_eq!(week_starts_on("fr"), 1);
    }

    #[test]
    fn compose_merges_past_days_with_today() {
        let mut days = BTreeMap::new();
        days.insert("2026-12-17".to_string(), period("claude", "a", 10));
        days.insert("2026-12-10".to_string(), period("codex", "b", 20));
        days.insert("2026-11-20".to_string(), period("claude", "c", 40));
        let past = NativePastRanges::from_days(&days, "2026-12-18", 1);
        assert!(past.matches("2026-12-18", 1));
        assert!(!past.matches("2026-12-18", 0));
        assert!(!past.matches("2026-12-19", 1));
        let today = period("claude", "a", 5);
        let (ranges, windows) = compose_native_ranges(&past, &today, "2024-01-01").unwrap();
        assert_eq!(ranges[&PeriodKind::Yesterday].totals.tokens, 10);
        assert_eq!(ranges[&PeriodKind::Week].totals.tokens, 15);
        assert_eq!(ranges[&PeriodKind::Last7].totals.tokens, 15);
        assert_eq!(ranges[&PeriodKind::Last30].totals.tokens, 75);
        assert_eq!(ranges[&PeriodKind::Last30].sessions.len(), 3);
        assert_eq!(windows[&PeriodKind::Week], ("2026-12-14".to_string(), "2026-12-18".to_string()));
        // All Time starting inside the range cannot establish it.
        assert!(compose_native_ranges(&past, &today, "2026-12-01").is_none());
    }

    #[test]
    fn history_fallback_uses_live_today() {
        let day = |date: &str, tokens: u64| Day { date: date.into(), tokens, active_time_ms: 60_000, ..Day::default() };
        let history = History {
            daily: vec![day("2026-12-12", 5), day("2026-12-17", 7), day("2026-12-18", 1)],
            ..History::default()
        };
        let today = period("claude", "a", 9);
        let r = history_range(&history, PeriodKind::Last7, "2026-12-18", 1, Some(&today)).unwrap();
        assert_eq!(r.rows.len(), 7);
        assert_eq!(r.period.totals.tokens, 5 + 7 + 9);
        assert_eq!(r.period.clients["claude"].tokens, 9);
        assert_eq!(
            r.summary,
            RangeSummary { active_days: 3, current_streak: 2, active_time_ms: 180_000, peak_day_tokens: 9 }
        );
        let y = history_range(&history, PeriodKind::Yesterday, "2026-12-18", 1, Some(&today)).unwrap();
        assert_eq!(y.period.totals.tokens, 7);
    }
}
