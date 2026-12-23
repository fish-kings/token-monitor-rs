//! Calendar dates (`subscriptionDisplay.js` § Calendar dates).

use chrono::{Datelike, NaiveDate};

/// A parsed `YYYY-MM-DD`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DateParts {
    pub year: i32,
    pub month: u32,
    pub day: u32,
}

/// `isDateString`
pub fn is_date_string(value: &str) -> bool {
    let t = value.trim();
    t.len() == 10 && t.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() })
}

/// `daysInMonth`
pub fn days_in_month(year: i32, month: u32) -> u32 {
    let (ny, nm) = if month >= 12 { (year + 1, 1) } else { (year, month + 1) };
    NaiveDate::from_ymd_opt(ny, nm, 1).and_then(|d| d.pred_opt()).map_or(31, |d| d.day())
}

/// `parseDate`
pub fn parse_date(value: &str) -> Option<DateParts> {
    if !is_date_string(value) {
        return None;
    }
    let t = value.trim();
    let (year, month, day) = (t[0..4].parse().ok()?, t[5..7].parse().ok()?, t[8..10].parse().ok()?);
    ((1..=12).contains(&month) && day >= 1 && day <= days_in_month(year, month)).then_some(DateParts {
        year,
        month,
        day,
    })
}

/// `formatDate`
pub fn format_date(parts: DateParts) -> String {
    format!("{:04}-{:02}-{:02}", parts.year, parts.month, parts.day)
}

/// `todayString`: the local wall calendar.
pub fn today_string() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

fn to_naive(p: DateParts) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(p.year, p.month, p.day)
}

/// `daysBetween`: whole days from one date to another.
pub fn days_between(from: &str, to: &str) -> Option<i64> {
    let from = to_naive(parse_date(from)?)?;
    let to = to_naive(parse_date(to)?)?;
    Some((to - from).num_days())
}

/// `addMonthsAnchored`: the anchor day clamps per month, never drifts.
pub fn add_months_anchored(anchor: DateParts, months: i64) -> DateParts {
    let total = i64::from(anchor.year) * 12 + i64::from(anchor.month) - 1 + months;
    let year = total.div_euclid(12) as i32;
    let month = (total.rem_euclid(12) + 1) as u32;
    DateParts { year, month, day: anchor.day.min(days_in_month(year, month)) }
}

/// `shiftDays`
pub fn shift_days(parts: DateParts, days: i64) -> DateParts {
    match to_naive(parts).and_then(|d| d.checked_add_signed(chrono::Duration::days(days))) {
        Some(d) => DateParts { year: d.year(), month: d.month(), day: d.day() },
        None => parts,
    }
}

/// `addMonthsAnchored` on a date string (`''` when unparseable).
pub fn add_months_str(date: &str, months: i64) -> String {
    parse_date(date).map_or(String::new(), |p| format_date(add_months_anchored(p, months)))
}

/// `shiftDays` on a date string (`''` when unparseable).
pub fn shift_days_str(date: &str, days: i64) -> String {
    parse_date(date).map_or(String::new(), |p| format_date(shift_days(p, days)))
}
