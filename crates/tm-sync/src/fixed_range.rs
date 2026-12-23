//! Fixed-range (Yesterday / Week / 7D / 30D and daily) session detail
//! publication: an exact-totals index plus bounded detail pages.
//!
//! Ports upstream `src/shared/fixedRangeSync.js`: `dailyRangeKeys`,
//! `encodeFixedRangeSnapshot`, `decodeFixedRangePeriod`,
//! `legacyFixedRangeView`, `validFixedRangeIndex`, `admitFixedRangeIndex`,
//! `admitFixedRangePage`, `rangesMatchDeviceDay`, `removedPagedClients`, row
//! keys/ordering. Period normalization uses [`crate::normalize`].
//! Pure: shared with the Hub server.

use serde_json::{Map, Value, json};

use crate::normalize::{NormalizeOptions, merge_periods, normalize_period, normalize_period_with};
use crate::payload::strip_session_text_from_device_record;

pub const FIXED_RANGE_NAMES: [&str; 4] = ["yesterday", "week", "last7", "last30"];
pub const DAILY_RANGE_DAYS: i64 = 31;
pub const FIXED_RANGE_HEADER: &str = "x-token-monitor-fixed-ranges";
pub const FIXED_RANGE_VERSION: &str = "1";
pub const SYNC_WEEK_STARTS_ON: i64 = 1;
pub const FIXED_RANGE_PAGE_BYTES: usize = 512 * 1024;
pub const MAX_FIXED_RANGE_PAGES: usize = 32;
pub const MAX_DAILY_RANGE_PAGES: usize = 64;

/// A detail row `[range, kind, key, row]`.
pub type DetailRow = (String, String, String, Value);

/// One encoded snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct FixedRangeSnapshot {
    pub ranges: Map<String, Value>,
    pub pages: Vec<Vec<DetailRow>>,
}

/// Why encoding failed (`RangeError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowTooLarge;

impl std::fmt::Display for RowTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("fixed range detail row exceeds page budget")
    }
}

impl std::error::Error for RowTooLarge {}

/// `dateKey`: a valid `YYYY-MM-DD`, else empty.
pub fn date_key(value: Option<&Value>) -> String {
    let Some(s) = value.and_then(Value::as_str) else { return String::new() };
    let shaped = s.len() == 10
        && s.bytes().enumerate().all(|(i, b)| if i == 4 || i == 7 { b == b'-' } else { b.is_ascii_digit() });
    if shaped && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok() { s.to_string() } else { String::new() }
}

fn parse_day(key: &str) -> Option<chrono::NaiveDate> {
    chrono::NaiveDate::parse_from_str(key, "%Y-%m-%d").ok()
}

/// `shiftDay`.
pub fn shift_day(key: &str, days: i64) -> String {
    parse_day(key)
        .and_then(|d| d.checked_add_signed(chrono::Duration::days(days)))
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

fn detail_range_name(name: &str) -> bool {
    FIXED_RANGE_NAMES.contains(&name) || !date_key(Some(&json!(name))).is_empty()
}

/// `dailyRangeKeys({start, end})`: at most 31 days.
pub fn daily_range_keys(start: &str, end: &str) -> Vec<String> {
    let (Some(s), Some(e)) = (parse_day(&date_key(Some(&json!(start)))), parse_day(&date_key(Some(&json!(end)))))
    else {
        return Vec::new();
    };
    let length = (e - s).num_days() + 1;
    if !(1..=DAILY_RANGE_DAYS).contains(&length) {
        return Vec::new();
    }
    (0..length).map(|i| shift_day(start, i)).collect()
}

/// `fixedRangeRowKey`.
pub fn fixed_range_row_key(row: &DetailRow) -> String {
    serde_json::to_string(&json!([row.0, row.1, row.2])).unwrap_or_default()
}

/// `compareFixedRangeRows`: range asc, kind desc (sessions before projects), key asc.
pub fn compare_fixed_range_rows(left: &DetailRow, right: &DetailRow) -> std::cmp::Ordering {
    left.0.cmp(&right.0).then_with(|| right.1.cmp(&left.1)).then_with(|| left.2.cmp(&right.2))
}

/// `removedPagedClients`.
pub fn removed_paged_clients(existing: Option<&Value>, incoming: &Value) -> Vec<String> {
    let Some(existing) = existing else { return Vec::new() };
    let tracked = existing.get("trackedClients").and_then(Value::as_array);
    let active = incoming.get("trackedClients").and_then(Value::as_array);
    let (Some(tracked), Some(active), true) =
        (tracked, active, existing.get("sessionDetailsOmitted").is_some_and(crate::delta::truthy))
    else {
        return Vec::new();
    };
    tracked.iter().filter(|c| !active.contains(c)).filter_map(|c| c.as_str().map(String::from)).collect()
}

/// A stored page (`[[range, kind, key, row], …]`) back as rows.
pub fn page_rows(page: &Value) -> Option<Vec<DetailRow>> {
    page.as_array()?
        .iter()
        .map(|row| {
            let a = row.as_array().filter(|a| a.len() == 4)?;
            Some((a[0].as_str()?.into(), a[1].as_str()?.into(), a[2].as_str()?.into(), a[3].clone()))
        })
        .collect()
}

/// Every stored page of a snapshot as rows.
pub fn snapshot_pages(snapshot: &Value) -> Option<Vec<Vec<DetailRow>>> {
    snapshot.get("pages")?.as_array()?.iter().map(page_rows).collect()
}

/// `restorePagedClientSessions(existing, index, pages, removed)`: lift the
/// removed clients' paged Today/Month sessions back into the stored record
/// so the normal ingest keeps them as untracked usage.
pub fn restore_paged_client_sessions(
    existing: &Value,
    index: &Map<String, Value>,
    pages: &[Vec<DetailRow>],
    removed: &[String],
) -> Value {
    let today = existing.pointer("/periodWindows/today/key").and_then(Value::as_str).unwrap_or("");
    if today.is_empty() || !index.contains_key(today) {
        return existing.clone();
    }
    let mut out = existing.clone();
    for name in ["today", "month"] {
        if !existing.get("sessionDetailsOmitted").and_then(|o| o.get(name)).is_some_and(crate::delta::truthy) {
            continue;
        }
        let start = if name == "month" { format!("{}-01", today.get(..7).unwrap_or("")) } else { today.to_string() };
        let mut slices = Vec::new();
        for key in daily_range_keys(&start, today) {
            let Some(meta) = index.get(&key) else { continue };
            if let Some(period) = decode_fixed_range_period(index, range_pages(meta, pages), &key) {
                let sessions: Map<String, Value> = period["sessions"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(_, s)| {
                        s.get("client").and_then(Value::as_str).is_some_and(|c| removed.iter().any(|r| r == c))
                    })
                    .map(|(k, v)| (k.clone(), v.clone()))
                    .collect();
                slices.push(json!({ "sessions": sessions }));
            }
        }
        let retained = merge_periods(slices.iter())["sessions"].clone();
        if !out["periods"].is_object() {
            out["periods"] = json!({});
        }
        if !out["periods"][name].is_object() {
            out["periods"][name] = json!({});
        }
        let period = &mut out["periods"][name];
        if !period["sessions"].is_object() {
            period["sessions"] = json!({});
        }
        for (key, session) in retained.as_object().into_iter().flatten() {
            period["sessions"][key] = session.clone();
        }
    }
    out
}

/// `redactDailyRangeSnapshot(snapshot, day)`: keep the accounted rows while
/// dropping cached titles and retiring the old revision; `None` when the
/// snapshot is not a daily publication for `day`.
pub fn redact_daily_range_snapshot(snapshot: &Value, day: Option<&str>) -> Option<Value> {
    let day = day.filter(|d| !d.is_empty())?;
    if !snapshot.get("ranges").and_then(Value::as_object).is_some_and(|r| r.contains_key(day)) {
        return None;
    }
    let pages: Vec<Value> = snapshot
        .get("pages")?
        .as_array()?
        .iter()
        .map(|page| admit_fixed_range_page(page, false, true).map(|rows| page_json(&rows)))
        .collect::<Option<_>>()?;
    let mut out = snapshot.as_object()?.clone();
    out.shift_remove("titleGeneration");
    let mut retired = snapshot.get("retiredRevisions").and_then(Value::as_array).cloned().unwrap_or_default();
    retired.push(snapshot.get("revision").cloned().unwrap_or(Value::Null));
    out.insert("pages".into(), Value::Array(pages));
    out.insert("revision".into(), json!(uuid::Uuid::new_v4().to_string()));
    out.insert("retiredRevisions".into(), Value::Array(retired));
    Some(Value::Object(out))
}

fn row_json(row: &DetailRow) -> Value {
    json!([row.0, row.1, row.2, row.3])
}

fn safe_nonneg_int(value: Option<&Value>) -> bool {
    value.and_then(Value::as_u64).is_some_and(|n| n < (1u64 << 53))
}

fn strip_period(period: &Value, preserve_titles: bool) -> Value {
    strip_session_text_from_device_record(&json!({ "today": period }), preserve_titles)["today"].clone()
}

/// `encodeFixedRangeSnapshot(record, {maxPageBytes, preserveSessionTitles})`.
pub fn encode_fixed_range_snapshot(
    record: &Value,
    max_page_bytes: usize,
    preserve_titles: bool,
) -> Result<FixedRangeSnapshot, RowTooLarge> {
    let mut ranges = Map::new();
    let mut pages: Vec<Vec<DetailRow>> = Vec::new();
    let mut page: Vec<DetailRow> = Vec::new();
    let mut page_bytes = 2usize;
    let days = record.get("dailySessionPeriods").and_then(Value::as_object);
    let names: Vec<String> = match days {
        Some(d) => {
            let mut k: Vec<String> = d.keys().cloned().collect();
            k.sort();
            k
        }
        None => FIXED_RANGE_NAMES.iter().map(|s| s.to_string()).collect(),
    };
    let projects_enabled = record.get("projectsEnabled") != Some(&Value::Bool(false));
    for name in names {
        let (window, period) = match days {
            Some(d) => (json!({ "start": name, "end": name }), d.get(&name).cloned().unwrap_or(Value::Null)),
            None => (
                record.get("nativeRangeWindows").and_then(|w| w.get(&name)).cloned().unwrap_or(Value::Null),
                record.get("nativeRanges").and_then(|r| r.get(&name)).cloned().unwrap_or(Value::Null),
            ),
        };
        let start = date_key(window.get("start"));
        let end = date_key(window.get("end"));
        if start.is_empty() || end.is_empty() || end < start || !safe_nonneg_int(period.get("totalTokens")) {
            continue;
        }
        let options = NormalizeOptions { projects_enabled, ..Default::default() };
        let mut normalized = normalize_period_with(&strip_period(&period, preserve_titles), options);
        let obj = normalized.as_object_mut().expect("period object");
        let sessions = obj.shift_remove("sessions").and_then(|v| v.as_object().cloned()).unwrap_or_default();
        let projects = obj.shift_remove("projects").and_then(|v| v.as_object().cloned()).unwrap_or_default();
        let first_page = pages.len();
        let mut meta = json!({ "start": start, "end": end, "totals": Value::Object(obj.clone()),
            "sessions": sessions.len(), "projects": projects.len() });
        for (kind, rows) in [("sessions", &sessions), ("projects", &projects)] {
            let mut entries: Vec<(&String, &Value)> = rows.iter().collect();
            entries.sort_by(|a, b| a.0.cmp(b.0));
            for (key, value) in entries {
                let row: DetailRow = (name.clone(), kind.to_string(), key.clone(), value.clone());
                let bytes = crate::delta::json_bytes(&row_json(&row));
                if bytes + 2 > max_page_bytes {
                    return Err(RowTooLarge);
                }
                if page_bytes + bytes + usize::from(!page.is_empty()) > max_page_bytes {
                    pages.push(std::mem::take(&mut page));
                    page_bytes = 2;
                }
                page_bytes += bytes + usize::from(!page.is_empty());
                page.push(row);
            }
        }
        if !page.is_empty() {
            pages.push(std::mem::take(&mut page));
        }
        meta["firstPage"] = json!(first_page);
        meta["pageCount"] = json!(pages.len() - first_page);
        ranges.insert(name, meta);
        page_bytes = 2;
    }
    Ok(FixedRangeSnapshot { ranges, pages })
}

/// `decodeFixedRangePeriod(index, pages, name)`: `None` unless every row of
/// the range has arrived exactly once.
pub fn decode_fixed_range_period(index: &Map<String, Value>, pages: &[Vec<DetailRow>], name: &str) -> Option<Value> {
    if !detail_range_name(name) {
        return None;
    }
    let meta = index.get(name)?;
    if Some(pages.len() as u64) != meta.get("pageCount").and_then(Value::as_u64) {
        return None;
    }
    let mut sessions = Map::new();
    let mut projects = Map::new();
    for (range, kind, key, row) in pages.iter().flatten() {
        if range != name {
            return None;
        }
        let target = match kind.as_str() {
            "sessions" => &mut sessions,
            "projects" => &mut projects,
            _ => return None,
        };
        if target.contains_key(key) {
            return None;
        }
        target.insert(key.clone(), row.clone());
    }
    if Some(sessions.len() as u64) != meta.get("sessions").and_then(Value::as_u64)
        || Some(projects.len() as u64) != meta.get("projects").and_then(Value::as_u64)
    {
        return None;
    }
    let mut out = meta.get("totals").and_then(Value::as_object).cloned().unwrap_or_default();
    out.insert("sessions".into(), Value::Object(sessions));
    out.insert("projects".into(), Value::Object(projects));
    Some(Value::Object(out))
}

fn range_pages<'a>(meta: &Value, pages: &'a [Vec<DetailRow>]) -> &'a [Vec<DetailRow>] {
    let first = meta.get("firstPage").and_then(Value::as_u64).unwrap_or(0) as usize;
    let count = meta.get("pageCount").and_then(Value::as_u64).unwrap_or(0) as usize;
    let first = first.min(pages.len());
    &pages[first..(first + count).min(pages.len())]
}

/// `legacyFixedRangeView`: a daily publication projected into the four
/// names older readers understand (Monday week start).
pub fn legacy_fixed_range_view(
    index: &Map<String, Value>,
    pages: &[Vec<DetailRow>],
    today: &str,
) -> Result<FixedRangeSnapshot, RowTooLarge> {
    let yesterday = shift_day(today, -1);
    let weekday = parse_day(today).map(|d| chrono::Datelike::weekday(&d).num_days_from_sunday() as i64).unwrap_or(0);
    let windows = json!({
        "yesterday": { "start": yesterday, "end": yesterday },
        "week": { "start": shift_day(today, -((weekday - SYNC_WEEK_STARTS_ON + 7) % 7)), "end": today },
        "last7": { "start": shift_day(today, -6), "end": today },
        "last30": { "start": shift_day(today, -29), "end": today },
    });
    let decoded: Map<String, Value> = index
        .iter()
        .filter_map(|(k, meta)| decode_fixed_range_period(index, range_pages(meta, pages), k).map(|p| (k.clone(), p)))
        .collect();
    let mut native = Map::new();
    for name in FIXED_RANGE_NAMES {
        let w = &windows[name];
        let days = daily_range_keys(w["start"].as_str().unwrap_or(""), w["end"].as_str().unwrap_or(""));
        if !days.is_empty() && days.iter().all(|d| decoded.contains_key(d)) {
            native.insert(name.into(), merge_periods(days.iter().filter_map(|d| decoded.get(d))));
        }
    }
    encode_fixed_range_snapshot(
        &json!({ "nativeRanges": native, "nativeRangeWindows": windows }),
        FIXED_RANGE_PAGE_BYTES,
        true,
    )
}

fn int_field(meta: &Value, key: &str) -> Option<i64> {
    meta.get(key).and_then(Value::as_i64)
}

/// `validFixedRangeIndex`: the index covers every page exactly once.
pub fn valid_fixed_range_index(ranges: &Value, total_pages: i64) -> bool {
    let Some(map) = ranges.as_object() else { return false };
    let daily = map.keys().all(|n| !date_key(Some(&json!(n))).is_empty());
    let max_names = if daily { DAILY_RANGE_DAYS as usize } else { FIXED_RANGE_NAMES.len() };
    let max_pages = if daily { MAX_DAILY_RANGE_PAGES } else { MAX_FIXED_RANGE_PAGES } as i64;
    if map.is_empty()
        || map.len() > max_names
        || !(0..=max_pages).contains(&total_pages)
        || (!daily && map.keys().any(|n| !FIXED_RANGE_NAMES.contains(&n.as_str())))
    {
        return false;
    }
    let order: Vec<String> = if daily {
        let mut k: Vec<String> = map.keys().cloned().collect();
        k.sort();
        k
    } else {
        FIXED_RANGE_NAMES.iter().map(|s| s.to_string()).collect()
    };
    let mut next = 0i64;
    for name in order {
        let Some(meta) = map.get(&name) else { continue };
        let start = date_key(meta.get("start"));
        let end = date_key(meta.get("end"));
        let sessions = int_field(meta, "sessions");
        let projects = int_field(meta, "projects");
        let count = int_field(meta, "pageCount");
        let ok = meta.is_object()
            && !start.is_empty()
            && !end.is_empty()
            && start <= end
            && meta.get("totals").is_some_and(Value::is_object)
            && safe_nonneg_int(meta["totals"].get("totalTokens"))
            && sessions.is_some_and(|s| s >= 0)
            && projects.is_some_and(|p| p >= 0)
            && int_field(meta, "firstPage") == Some(next)
            && count.is_some_and(|c| c >= 0)
            && ((count == Some(0)) == (sessions.unwrap_or(0) + projects.unwrap_or(0) == 0));
        if !ok {
            return false;
        }
        next += count.unwrap_or(0);
    }
    next == total_pages
}

/// `admitFixedRangeIndex`.
pub fn admit_fixed_range_index(ranges: &Value, total_pages: i64) -> Option<Map<String, Value>> {
    if !valid_fixed_range_index(ranges, total_pages) {
        return None;
    }
    Some(
        ranges
            .as_object()?
            .iter()
            .map(|(name, e)| {
                let mut totals = normalize_period(&e["totals"]);
                if let Some(t) = totals.as_object_mut() {
                    t.shift_remove("sessions");
                    t.shift_remove("projects");
                }
                let entry = json!({ "start": e["start"], "end": e["end"], "firstPage": e["firstPage"],
                    "pageCount": e["pageCount"], "sessions": e["sessions"], "projects": e["projects"], "totals": totals });
                (name.clone(), entry)
            })
            .collect(),
    )
}

/// `admitFixedRangePage`: validate and strip one page at the receiving boundary.
pub fn admit_fixed_range_page(value: &Value, preserve_titles: bool, projects_enabled: bool) -> Option<Vec<DetailRow>> {
    let list = value.as_array().filter(|l| !l.is_empty())?;
    if crate::delta::json_bytes(value) > FIXED_RANGE_PAGE_BYTES {
        return None;
    }
    let mut out = Vec::new();
    for input in list {
        let row = input.as_array().filter(|r| r.len() == 4)?;
        let name = row[0].as_str().filter(|n| detail_range_name(n))?;
        let kind = row[1].as_str().filter(|k| *k == "sessions" || *k == "projects")?;
        let key = row[2].as_str().filter(|k| !k.is_empty())?;
        if !row[3].is_object() || (kind == "projects" && !projects_enabled) {
            return None;
        }
        let period = strip_period(&json!({ kind: { key: row[3] } }), preserve_titles);
        let normalized = normalize_period_with(&period, NormalizeOptions { projects_enabled, ..Default::default() });
        let rows = normalized.get(kind).and_then(Value::as_object)?;
        if rows.len() != 1 || !rows.contains_key(key) {
            return None;
        }
        out.push((name.to_string(), kind.to_string(), key.to_string(), rows[key].clone()));
    }
    Some(out)
}

/// `rangesMatchDeviceDay`: the ranges describe the device's current day.
pub fn ranges_match_device_day(ranges: &Map<String, Value>, today: &str) -> bool {
    let key = date_key(Some(&json!(today)));
    let Some(today_day) = parse_day(&key) else { return false };
    if ranges.keys().any(|n| !date_key(Some(&json!(n))).is_empty()) {
        let days = daily_range_keys(&shift_day(&key, 1 - DAILY_RANGE_DAYS), &key);
        return ranges.len() == days.len()
            && days.iter().all(|d| {
                ranges.get(d).is_some_and(|r| r.get("start") == Some(&json!(d)) && r.get("end") == Some(&json!(d)))
            });
    }
    ranges.iter().all(|(name, range)| {
        let (Some(start), Some(end)) = (
            parse_day(range.get("start").and_then(Value::as_str).unwrap_or("")),
            parse_day(range.get("end").and_then(Value::as_str).unwrap_or("")),
        ) else {
            return false;
        };
        let days = (end - start).num_days() + 1;
        if name == "yesterday" {
            return days == 1 && (today_day - end).num_days() == 1;
        }
        if end != today_day {
            return false;
        }
        if name == "week" { (1..=7).contains(&days) } else { days == if name == "last7" { 7 } else { 30 } }
    })
}

/// Pages as JSON (`[[range, kind, key, row], …]`).
pub fn page_json(page: &[DetailRow]) -> Value {
    Value::Array(page.iter().map(row_json).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> Value {
        let session = |tokens: u64| {
            json!({ "client": "codex", "sessionId": format!("s{tokens}"), "totalTokens": tokens,
            "title": "secret", "lastUsedAt": "2026-08-12T10:00:00.000Z" })
        };
        json!({
            "nativeRangeWindows": {
                "yesterday": { "start": "2026-08-12", "end": "2026-08-12" },
                "week": { "start": "2026-08-10", "end": "2026-08-13" },
                "last7": { "start": "2026-08-07", "end": "2026-08-13" },
                "last30": { "start": "2026-07-15", "end": "2026-08-13" }
            },
            "nativeRanges": {
                "yesterday": { "totalTokens": 10, "clients": { "codex": 10 }, "sessions": { "codex:s10": session(10) } },
                "week": { "totalTokens": 30, "sessions": { "codex:s10": session(10), "codex:s20": session(20) },
                    "projects": { "app": { "label": "App", "tokens": 30, "clients": { "codex": 30 } } } },
                "last7": { "totalTokens": 30 },
                "last30": { "totalTokens": 0 }
            }
        })
    }

    #[test]
    fn encode_decode_round_trip_strips_titles() {
        let snap = encode_fixed_range_snapshot(&record(), FIXED_RANGE_PAGE_BYTES, false).expect("encode");
        assert_eq!(snap.ranges.len(), 4);
        assert_eq!(snap.ranges["week"]["sessions"], 2);
        assert_eq!(snap.ranges["last7"]["pageCount"], 0);
        assert!(valid_fixed_range_index(&Value::Object(snap.ranges.clone()), snap.pages.len() as i64));
        let week = decode_fixed_range_period(&snap.ranges, range_pages(&snap.ranges["week"], &snap.pages), "week")
            .expect("week");
        assert_eq!(week["totalTokens"], 30);
        assert_eq!(week["sessions"]["codex:s20"]["totalTokens"], 20);
        assert_eq!(week["sessions"]["codex:s20"]["title"], "", "titles are stripped");
        assert_eq!(week["projects"]["app"]["tokens"], 30);
        assert!(decode_fixed_range_period(&snap.ranges, &[], "week").is_none());
        assert!(decode_fixed_range_period(&snap.ranges, &snap.pages, "nope").is_none());
        assert!(ranges_match_device_day(&snap.ranges, "2026-08-13"));
        assert!(!ranges_match_device_day(&snap.ranges, "2026-08-14"));
    }

    #[test]
    fn small_pages_split_and_oversized_rows_fail() {
        let snap = encode_fixed_range_snapshot(&record(), 900, false).expect("encode");
        assert!(snap.pages.len() > 2);
        for page in &snap.pages {
            assert!(crate::delta::json_bytes(&page_json(page)) <= 900);
        }
        assert!(valid_fixed_range_index(&Value::Object(snap.ranges.clone()), snap.pages.len() as i64));
        assert!(!valid_fixed_range_index(&Value::Object(snap.ranges.clone()), snap.pages.len() as i64 + 1));
        assert_eq!(encode_fixed_range_snapshot(&record(), 40, false), Err(RowTooLarge));
    }

    #[test]
    fn daily_keys_and_legacy_view() {
        assert_eq!(daily_range_keys("2026-08-01", "2026-08-03"), ["2026-08-01", "2026-08-02", "2026-08-03"]);
        assert!(daily_range_keys("2026-08-01", "2026-09-30").is_empty());
        assert!(daily_range_keys("2026-08-03", "2026-08-01").is_empty());
        assert_eq!(date_key(Some(&json!("2026-02-30"))), "");
        let today = "2026-08-13";
        let mut days = Map::new();
        for d in daily_range_keys(&shift_day(today, -30), today) {
            days.insert(
                d.clone(),
                json!({ "totalTokens": 1, "sessions": { format!("codex:{d}"): { "client": "codex",
                "sessionId": d, "totalTokens": 1 } } }),
            );
        }
        let snap = encode_fixed_range_snapshot(&json!({ "dailySessionPeriods": days }), FIXED_RANGE_PAGE_BYTES, false)
            .expect("daily");
        assert_eq!(snap.ranges.len(), 31);
        assert!(valid_fixed_range_index(&Value::Object(snap.ranges.clone()), snap.pages.len() as i64));
        assert!(ranges_match_device_day(&snap.ranges, today));
        let legacy = legacy_fixed_range_view(&snap.ranges, &snap.pages, today).expect("legacy");
        assert_eq!(legacy.ranges["last30"]["totals"]["totalTokens"], 30);
        assert_eq!(legacy.ranges["last7"]["totals"]["totalTokens"], 7);
        // 2026-08-13 is a Thursday: Monday start → 4 days.
        assert_eq!(legacy.ranges["week"]["start"], "2026-08-10");
        assert_eq!(legacy.ranges["yesterday"]["sessions"], 1);
    }

    #[test]
    fn page_admission() {
        let page = json!([["week", "sessions", "codex:s1", { "client": "codex", "sessionId": "s1", "totalTokens": 5, "title": "x" }]]);
        let admitted = admit_fixed_range_page(&page, false, true).expect("admit");
        assert_eq!(admitted[0].3["title"], "");
        assert!(admit_fixed_range_page(&json!([]), false, true).is_none());
        assert!(admit_fixed_range_page(&json!([["bogus", "sessions", "k", {}]]), false, true).is_none());
        assert!(
            admit_fixed_range_page(
                &json!([["week", "projects", "app", { "label": "App", "tokens": 1 }]]),
                false,
                false
            )
            .is_none()
        );
        let rows = [
            ("a".to_string(), "projects".to_string(), "k".to_string(), Value::Null),
            ("a".to_string(), "sessions".to_string(), "k".to_string(), Value::Null),
        ];
        assert_eq!(compare_fixed_range_rows(&rows[1], &rows[0]), std::cmp::Ordering::Less);
        assert_eq!(fixed_range_row_key(&rows[0]), "[\"a\",\"projects\",\"k\"]");
        let removed = removed_paged_clients(
            Some(&json!({ "sessionDetailsOmitted": { "month": 1 }, "trackedClients": ["codex", "claude"] })),
            &json!({ "trackedClients": ["codex"] }),
        );
        assert_eq!(removed, ["claude"]);
    }
}
