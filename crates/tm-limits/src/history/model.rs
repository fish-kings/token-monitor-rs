//! The history chart model (upstream `renderer/limits/historyModel.js`):
//! cycle comparison, readings, local-time buckets, trend bounds,
//! observation points and the daily/hourly distribution.
//!
//! All calendar math uses the desktop's local timezone, like the JS `Date`.

use chrono::{DateTime, Datelike, Duration, Local, NaiveDate, Offset, TimeZone, Timelike};
use serde::Serialize;
use tm_core::limits::display::FIVE_HOUR_WINDOW_PROVIDERS;
use tm_core::limits::util::js_number_text;
use tm_core::limits::{LimitWindow, WindowKind, WindowMetric};

fn is_false(v: &bool) -> bool {
    !*v
}

/// One reading of a quota at one time. Storage, replay and the chart all
/// use this shape; fields a stage does not use stay at their defaults.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Point {
    pub at: i64,
    pub value: f64,
    pub unit: String,
    pub balance: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub basis: Option<String>,
    pub reset: Option<i64>,
    pub interval: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uncertain_until: Option<i64>,
    #[serde(skip_serializing_if = "is_false")]
    pub uncertain_before: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub break_before: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub allowance_missing_before: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub covered_from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_gap: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observations: Option<i64>,
    /// Replay: the daily summary day the reading was collected on.
    #[serde(skip)]
    pub collected_day: Option<String>,
    /// Replay: compressed sample count.
    #[serde(skip)]
    pub samples: Option<i64>,
    /// Replay: saved break flags of the run's last observation.
    #[serde(skip)]
    pub break_after: i64,
    /// Record: a confirmed missing percentage reading.
    #[serde(skip)]
    pub missing: bool,
}

/// `sameCycle(a, b, resetToleranceMs)`.
pub fn same_cycle_with(a: &Point, b: &Point, reset_tolerance_ms: i64) -> bool {
    if a.unit != b.unit || a.balance != b.balance {
        return false;
    }
    if a.basis.as_deref().unwrap_or("") != b.basis.as_deref().unwrap_or("") {
        return false;
    }
    if a.reset != b.reset {
        let close = match (a.reset, b.reset) {
            (Some(x), Some(y)) => reset_tolerance_ms > 0 && (x - y).abs() <= reset_tolerance_ms,
            _ => false,
        };
        if !close {
            return false;
        }
    }
    if let Some(r) = a.reset
        && r > a.at
        && r <= b.at
    {
        return false;
    }
    if let Some(r) = b.reset
        && r > a.at
        && r <= b.at
    {
        return false;
    }
    if b.balance { b.value <= a.value } else { b.value >= a.value }
}

/// `sameCycle(a, b)` with the default one-second deadline tolerance.
pub fn same_cycle(a: &Point, b: &Point) -> bool {
    same_cycle_with(a, b, 1000)
}

/// A stored reading's unit and value.
#[derive(Debug, Clone, PartialEq)]
pub struct Reading {
    pub value: f64,
    /// `pp` (percentage points) or a currency/credits unit.
    pub unit: String,
    pub balance: bool,
    pub basis: Option<String>,
}

fn finite(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite())
}

/// `window.currency || 'credits'`.
pub fn window_currency(window: &LimitWindow) -> String {
    window.currency.as_deref().filter(|c| !c.is_empty()).unwrap_or("credits").to_string()
}

pub fn is_money_metric(window: &LimitWindow) -> bool {
    matches!(window.metric, Some(WindowMetric::Credits | WindowMetric::Spend))
}

/// `historyReadings(window)`: the primary series (a 0–100 used percentage
/// when one is known or derivable, else the raw amount) and, for credits/
/// spend windows with a percentage, the raw amount alongside it.
pub fn history_readings(window: &LimitWindow) -> (Option<Reading>, Option<Reading>) {
    let credits = window.metric == Some(WindowMetric::Credits);
    let spend = window.metric == Some(WindowMetric::Spend);
    let basis = finite(window.limit).filter(|l| *l > 0.0).map(js_number_text);
    let raw_value = if credits {
        finite(window.remaining)
    } else if spend {
        finite(window.used)
    } else {
        None
    };
    let raw =
        raw_value.map(|value| Reading { value, unit: window_currency(window), balance: credits, basis: basis.clone() });
    let mut used = finite(window.used_percent).or_else(|| finite(window.remaining_percent).map(|r| 100.0 - r));
    if used.is_none()
        && let (Some(r), Some(_), Some(limit)) = (raw.as_ref(), basis.as_ref(), window.limit)
    {
        used = Some(if credits { 1.0 - r.value / limit } else { r.value / limit } * 100.0);
    }
    if let Some(used) = used
        && (!(credits || spend) || window.show_meter)
    {
        let primary = Reading { value: used.clamp(0.0, 100.0), unit: "pp".into(), balance: false, basis };
        return (Some(primary), raw);
    }
    (raw, None)
}

/// `historyWindow(window)`: the primary reading.
pub fn history_window(window: &LimitWindow) -> Option<Reading> {
    history_readings(window).0
}

// ---------------------------------------------------------------------------
// Local calendar helpers
// ---------------------------------------------------------------------------

pub(crate) fn local(at: i64) -> DateTime<Local> {
    Local.timestamp_millis_opt(at).single().unwrap_or_else(|| Local.timestamp_millis_opt(0).unwrap())
}

/// Local midnight of `date` (the first existing instant of that day).
pub(crate) fn local_midnight(date: NaiveDate) -> i64 {
    for minutes in (0..=180).step_by(15) {
        let naive = date.and_hms_opt(0, 0, 0).unwrap() + Duration::minutes(minutes);
        if let Some(d) = Local.from_local_datetime(&naive).earliest() {
            return d.timestamp_millis();
        }
    }
    date.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis()
}

/// A local wall time on `day` (`new Date('YYYY-MM-DDTHH:MM:SS.sss')`).
pub(crate) fn local_time(date: NaiveDate, h: u32, m: u32, s: u32, ms: u32) -> i64 {
    let naive = date.and_hms_milli_opt(h, m, s, ms).unwrap();
    match Local.from_local_datetime(&naive).earliest() {
        Some(d) => d.timestamp_millis(),
        None => local_midnight(date) + (((h * 60 + m) * 60 + s) * 1000 + ms) as i64,
    }
}

pub(crate) fn parse_day(day: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(day, "%Y-%m-%d").ok()
}

/// `dayKey(at)`: the local `YYYY-MM-DD`.
pub fn day_key(at: i64) -> String {
    local(at).format("%Y-%m-%d").to_string()
}

/// `bucketKey(at, grain)`: the day, or the day + hour + UTC offset (so the
/// repeated hour when daylight saving time ends stays separate).
pub fn bucket_key(at: i64, grain: Grain) -> String {
    match grain {
        Grain::Day => day_key(at),
        Grain::Hour => {
            let d = local(at);
            // `getTimezoneOffset()`: minutes UTC is ahead of local time.
            let offset = -d.offset().fix().local_minus_utc() / 60;
            format!("{}T{:02}:{}", day_key(at), d.hour(), offset)
        }
    }
}

/// `hourStart(at)`: the start of `at`'s local hour.
pub fn hour_start(at: i64) -> i64 {
    let d = local(at);
    at - ((d.minute() * 60 + d.second()) as i64 * 1000 + (d.timestamp_subsec_millis() as i64))
}

/// `retentionStart(now, days)`: local midnight `days - 1` days before today.
pub fn retention_start(now: i64, days: i64) -> i64 {
    let today = local(now).date_naive();
    local_midnight(today - Duration::days(days - 1))
}

/// Bucket size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Grain {
    #[default]
    Day,
    Hour,
}

/// `trendBounds(window, now, provider)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct TrendBounds {
    pub start: i64,
    pub end: i64,
    pub cycle: bool,
}

pub fn trend_bounds(window: &LimitWindow, now: i64, provider: &str) -> TrendBounds {
    let reset = window.resets_at_ms();
    let five_hour = provider == "claude" || FIVE_HOUR_WINDOW_PROVIDERS.contains(&provider);
    let known_minutes = match window.kind {
        WindowKind::Weekly => 10080.0,
        WindowKind::Daily => 1440.0,
        WindowKind::Session if five_hour => 300.0,
        _ => 0.0,
    };
    let minutes = window.window_minutes.filter(|m| *m > 0.0).unwrap_or(known_minutes);
    let duration = (minutes * 60_000.0) as i64;
    match reset {
        Some(reset) if duration > 0 => TrendBounds { start: reset - duration, end: reset, cycle: true },
        _ => TrendBounds { start: now - 14 * 86_400_000, end: now, cycle: false },
    }
}

// ---------------------------------------------------------------------------
// Distribution
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Bucket {
    pub key: String,
    pub at: i64,
    pub end: i64,
    /// Observed net change; `None` when nothing was measured.
    pub value: Option<f64>,
    pub observations: i64,
    pub uncertain: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Distribution {
    pub buckets: Vec<Bucket>,
    pub unallocated: f64,
    pub resets: i64,
}

/// `coveredInterval(a, b)`.
fn covered_interval(a: &Point, b: &Point) -> bool {
    b.covered_from == Some(a.at)
        && b.max_gap.unwrap_or(0) > 0
        && b.max_gap.unwrap_or(0) as f64 <= a.interval.max(b.interval) as f64 * 2.5
}

/// `distribution(points, { grain, day, now, days })`.
pub fn distribution(points: &[Point], grain: Grain, day: Option<&str>, now: i64, days: i64) -> Distribution {
    let today = local(now).date_naive();
    let start_date = match (grain, day.and_then(parse_day)) {
        (Grain::Hour, Some(date)) => date,
        _ => today - Duration::days(days - 1),
    };
    let start = local_midnight(start_date);
    let end = local_midnight(start_date + Duration::days(if grain == Grain::Hour { 1 } else { days }));
    let mut buckets = Vec::new();
    let mut cursor = start;
    let mut cursor_date = start_date;
    while cursor < end && cursor <= now {
        let next = match grain {
            Grain::Hour => cursor + 3_600_000,
            Grain::Day => {
                cursor_date = cursor_date.succ_opt().unwrap_or(cursor_date);
                local_midnight(cursor_date)
            }
        };
        buckets.push(Bucket {
            key: bucket_key(cursor, grain),
            at: cursor,
            end: next.min(now),
            value: None,
            observations: 0,
            uncertain: false,
        });
        cursor = next;
    }
    let mut unallocated = 0.0;
    let mut resets = 0;
    let find = |buckets: &[Bucket], key: &str| buckets.iter().position(|b| b.key == key);
    for i in 0..points.len() {
        let p = &points[i];
        if p.at > now {
            continue;
        }
        let p_key = bucket_key(p.at, grain);
        let bucket = find(&buckets, &p_key);
        if let Some(conflict) = p.conflict_at {
            for b in buckets.iter_mut().filter(|b| b.at <= conflict && (b.end > p.at || b.key == p_key)) {
                b.uncertain = true;
            }
        }
        if let Some(until) = p.uncertain_until {
            for b in buckets.iter_mut().filter(|b| b.at <= until && b.end >= p.at) {
                b.uncertain = true;
            }
        }
        if let Some(index) = bucket {
            let add = match p.covered_from {
                Some(from) if bucket_key(from, grain) != p_key => 1,
                _ => p.observations.filter(|o| *o != 0).unwrap_or(1),
            };
            buckets[index].observations += add;
        }
        if i == 0 {
            continue;
        }
        let previous = &points[i - 1];
        let affected: Vec<usize> =
            (0..buckets.len()).filter(|&j| buckets[j].at <= p.at && buckets[j].end >= previous.at).collect();
        if affected.is_empty() {
            continue;
        }
        let mark = |buckets: &mut Vec<Bucket>| {
            for &j in &affected {
                buckets[j].uncertain = true;
            }
        };
        let cycle = same_cycle(previous, p);
        let allowance_recovered = p.allowance_missing_before && cycle;
        let comparable = cycle && (previous.uncertain_until.is_none() || allowance_recovered);
        if allowance_recovered {
            mark(&mut buckets);
        }
        if p.uncertain_before && !comparable {
            mark(&mut buckets);
            if cycle {
                unallocated += (if p.balance { previous.value - p.value } else { p.value - previous.value }).max(0.0);
            }
            continue;
        }
        if previous.basis.as_deref().unwrap_or("") != p.basis.as_deref().unwrap_or("") {
            mark(&mut buckets);
            continue;
        }
        if !cycle {
            resets += 1;
            mark(&mut buckets);
            continue;
        }
        let delta = (if p.balance { previous.value - p.value } else { p.value - previous.value }).max(0.0);
        let gap = p.break_before
            || (!covered_interval(previous, p)
                && (p.at - previous.at) as f64 > previous.interval.max(p.interval) as f64 * 2.5);
        if gap {
            mark(&mut buckets);
        }
        if (gap && !comparable) || bucket_key(previous.at, grain) != p_key {
            unallocated += delta;
            if gap || delta > 0.0 {
                mark(&mut buckets);
            }
        } else if let Some(index) = bucket {
            buckets[index].value = Some(buckets[index].value.unwrap_or(0.0) + delta);
        }
    }
    Distribution { buckets, unallocated, resets }
}

/// `segments(points)`: the chart's drawable runs.
pub fn segments(points: &[Point]) -> Vec<Vec<Point>> {
    let mut result: Vec<Vec<Point>> = Vec::new();
    for point in points {
        let previous = result.last().and_then(|s| s.last());
        let confirmed_break = point.break_before
            && previous.is_some_and(|p| p.uncertain_until.is_some())
            && !point.allowance_missing_before;
        match previous {
            Some(prev) if same_cycle_with(prev, point, 1000) && !confirmed_break => {
                result.last_mut().unwrap().push(point.clone())
            }
            _ => result.push(vec![point.clone()]),
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Observation points
// ---------------------------------------------------------------------------

/// One hour's coverage summary of a run.
#[derive(Debug, Clone, PartialEq)]
pub struct Coverage {
    pub at: i64,
    pub until: i64,
    pub hour: i64,
    pub samples: i64,
    pub max_gap: i64,
}

/// A stored interval with its covered hours, as the query reads it.
#[derive(Debug, Clone, PartialEq)]
pub struct RunCoverage {
    /// The run's last observation (`runs.until`).
    pub at: i64,
    pub value: f64,
    pub unit: String,
    pub balance: bool,
    pub basis: Option<String>,
    pub reset: Option<i64>,
    pub interval: i64,
    pub break_after: bool,
    pub allowance_missing_after: bool,
    pub uncertain_before: bool,
    pub uncertain_until: Option<i64>,
    pub coverage: Vec<Coverage>,
}

/// `observationPoints(runs)`.
pub fn observation_points(runs: &[RunCoverage]) -> Vec<Point> {
    let mut points: Vec<Point> = Vec::new();
    let mut interrupted = false;
    let mut allowance_missing = false;
    for run in runs {
        let mut first = true;
        for part in &run.coverage {
            let mut point = Point {
                at: part.at,
                value: run.value,
                reset: run.reset,
                interval: run.interval,
                basis: run.basis.clone(),
                unit: run.unit.clone(),
                balance: run.balance,
                uncertain_before: first && run.uncertain_before,
                break_before: interrupted,
                allowance_missing_before: allowance_missing,
                ..Default::default()
            };
            if first
                && let Some(until) = run.uncertain_until
                && until >= part.at
                && until < run.at
            {
                point.conflict_at = Some(until);
            }
            points.push(point.clone());
            if part.until > part.at {
                points.push(Point {
                    at: part.until,
                    break_before: false,
                    uncertain_before: false,
                    allowance_missing_before: false,
                    covered_from: Some(part.at),
                    max_gap: Some(part.max_gap),
                    observations: Some(part.samples - 1),
                    conflict_at: None,
                    ..point
                });
            }
            interrupted = false;
            allowance_missing = false;
            first = false;
        }
        if let Some(until) = run.uncertain_until
            && until >= run.at
            && let Some(last) = points.last_mut()
            && last.at == run.at
        {
            last.uncertain_until = Some(until);
        }
        interrupted = run.break_after;
        allowance_missing = run.allowance_missing_after;
    }
    points
}

/// Days of a local date, for tests and the daily summaries.
pub(crate) fn date_of(at: i64) -> NaiveDate {
    local(at).date_naive()
}

/// `YYYY-MM-DD` of a date.
pub(crate) fn day_string(date: NaiveDate) -> String {
    format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pp(at: i64, value: f64, reset: Option<i64>) -> Point {
        Point { at, value, unit: "pp".into(), reset, interval: 300_000, ..Default::default() }
    }

    #[test]
    fn same_cycle_rules() {
        let a = pp(0, 10.0, Some(1_000_000));
        assert!(same_cycle(&a, &pp(60_000, 12.0, Some(1_000_500))), "within 1s drift");
        assert!(!same_cycle(&a, &pp(60_000, 9.0, Some(1_000_000))), "used dropped");
        assert!(!same_cycle(&a, &pp(1_000_000, 12.0, Some(1_000_000))), "crossed the deadline");
        assert!(!same_cycle(&a, &pp(60_000, 12.0, Some(1_002_000))), "deadline moved");
        let mut b = pp(60_000, 12.0, Some(1_000_000));
        b.basis = Some("100".into());
        assert!(!same_cycle(&a, &b), "allowance differs");
        let credit = |at, value| Point { at, value, unit: "USD".into(), balance: true, ..Default::default() };
        assert!(same_cycle(&credit(0, 10.0), &credit(1, 8.0)));
        assert!(!same_cycle(&credit(0, 10.0), &credit(1, 11.0)));
    }

    #[test]
    fn readings_follow_upstream() {
        let mut w = LimitWindow::new(WindowKind::Weekly);
        w.used_percent = Some(140.0);
        let (primary, raw) = history_readings(&w);
        assert_eq!(primary.unwrap().value, 100.0);
        assert!(raw.is_none());

        let mut credits = LimitWindow::new(WindowKind::Billing);
        credits.metric = Some(WindowMetric::Credits);
        credits.remaining = Some(25.0);
        credits.limit = Some(100.0);
        credits.currency = Some("USD".into());
        let (primary, raw) = history_readings(&credits);
        let primary = primary.unwrap();
        assert_eq!((primary.unit.as_str(), primary.value, primary.basis.as_deref()), ("pp", 75.0, Some("100")));
        let raw = raw.unwrap();
        assert_eq!((raw.unit.as_str(), raw.balance), ("USD", true));

        credits.show_meter = false;
        let (primary, raw) = history_readings(&credits);
        assert_eq!(primary.unwrap().unit, "USD");
        assert!(raw.is_none());

        let empty = LimitWindow::new(WindowKind::Daily);
        assert!(history_window(&empty).is_none());
    }

    #[test]
    fn trend_bounds_use_known_durations() {
        let mut w = LimitWindow::new(WindowKind::Weekly);
        w.resets_at = Some("2026-01-08T00:00:00.000Z".into());
        let b = trend_bounds(&w, 0, "codex");
        assert!(b.cycle);
        assert_eq!(b.end - b.start, 10080 * 60_000);
        let mut s = LimitWindow::new(WindowKind::Session);
        s.resets_at = w.resets_at.clone();
        assert!(trend_bounds(&s, 0, "claude").cycle);
        let fallback = trend_bounds(&s, 1_000_000_000_000, "codex");
        assert!(!fallback.cycle);
        assert_eq!(fallback.end, 1_000_000_000_000);
    }

    #[test]
    fn retention_and_hours_are_local() {
        let now = local_time(NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(), 13, 45, 10, 5);
        assert_eq!(day_key(retention_start(now, 1)), "2026-06-15");
        assert_eq!(day_key(retention_start(now, 180)), day_string(NaiveDate::from_ymd_opt(2025, 12, 18).unwrap()));
        assert_eq!(hour_start(now), local_time(NaiveDate::from_ymd_opt(2026, 6, 15).unwrap(), 13, 0, 0, 0));
    }

    #[test]
    fn distribution_counts_same_day_change() {
        let date = NaiveDate::from_ymd_opt(2026, 6, 15).unwrap();
        let t = |h| local_time(date, h, 0, 0, 0);
        let now = t(20);
        let points = vec![pp(t(9), 10.0, None), pp(t(9) + 300_000, 14.0, None), pp(t(10), 20.0, None)];
        let d = distribution(&points, Grain::Day, None, now, 14);
        assert_eq!(d.buckets.len(), 14);
        let today = d.buckets.last().unwrap();
        assert_eq!(today.key, "2026-06-15");
        // 9:00→9:05 is +4; 9:05→10:00 is a gap but comparable within one day: +6.
        assert_eq!(today.value, Some(10.0));
        assert!(today.uncertain);
        assert_eq!(today.observations, 3);
        let hours = distribution(&points, Grain::Hour, Some("2026-06-15"), now, 14);
        assert_eq!(hours.buckets.len(), 21);
        assert_eq!(hours.unallocated, 6.0);
        assert_eq!(hours.buckets[9].value, Some(4.0));
    }

    #[test]
    fn observation_points_expand_coverage() {
        let run = RunCoverage {
            at: 2_000,
            value: 5.0,
            unit: "pp".into(),
            balance: false,
            basis: None,
            reset: None,
            interval: 300_000,
            break_after: true,
            allowance_missing_after: false,
            uncertain_before: true,
            uncertain_until: None,
            coverage: vec![Coverage { at: 1_000, until: 2_000, hour: 0, samples: 3, max_gap: 500 }],
        };
        let next = RunCoverage {
            at: 3_000,
            coverage: vec![Coverage { at: 3_000, until: 3_000, hour: 0, samples: 1, max_gap: 0 }],
            uncertain_before: false,
            break_after: false,
            ..run.clone()
        };
        let points = observation_points(&[run, next]);
        assert_eq!(points.len(), 3);
        assert!(points[0].uncertain_before);
        assert_eq!(points[1].covered_from, Some(1_000));
        assert_eq!(points[1].observations, Some(2));
        assert!(!points[1].uncertain_before);
        assert!(points[2].break_before);
        assert_eq!(segments(&points).len(), 1);
    }
}
