//! Fixed-range (Yesterday / Week / 7D / 30D) and paged-session periods of a
//! synced Hub view.
//!
//! Ports upstream `src/electron/syncedFixedPeriod.js`
//! (`createFixedRangeReadCache`, `resolveSyncedFixedPeriod`,
//! `resolveSyncedSessionPeriod`) with the renderer helpers it needs
//! (`fixedPeriodRanges.deviceDayState`, `rangeForSelection`). Reads and the
//! History fallback are callbacks (the client wires them to
//! `client::fixed_ranges::fetch_fixed_range` and the History resolver), so
//! this module stays pure. Upstream runs up to 16 reads concurrently; here
//! they run in order and the cache keeps the 16 most recent results.

use std::collections::VecDeque;

use serde_json::{Map, Value, json};
use tm_core::PeriodKind;

use crate::aggregate::{is_period_expired, project_session_device_sessions};
use crate::normalize::{
    NormalizeOptions, PeriodState, add_period_into, empty_period, merge_periods, normalize_period_with,
};

/// `createFixedRangeReadCache(maxEntries)`: completed reads, LRU.
#[derive(Debug)]
pub struct FixedRangeReadCache {
    max: usize,
    completed: VecDeque<(String, Value)>,
}

impl Default for FixedRangeReadCache {
    fn default() -> Self {
        Self::new(16)
    }
}

impl FixedRangeReadCache {
    pub fn new(max: usize) -> Self {
        FixedRangeReadCache { max, completed: VecDeque::new() }
    }

    /// A cached result, else `load()` (a `None` result is not cached).
    pub fn read(&mut self, key: &str, load: impl FnOnce() -> Option<Value>) -> Option<Value> {
        if let Some(pos) = self.completed.iter().position(|(k, _)| k == key) {
            let entry = self.completed.remove(pos).expect("entry");
            let value = entry.1.clone();
            self.completed.push_back(entry);
            return Some(value);
        }
        let result = load()?;
        self.completed.push_back((key.to_string(), result.clone()));
        while self.completed.len() > self.max {
            self.completed.pop_front();
        }
        Some(result)
    }

    pub fn clear(&mut self) {
        self.completed.clear();
    }
}

/// `dayKeyInTimeZone(ms, zone)`.
fn day_key_in_time_zone(ms: i64, zone: Option<&str>) -> Option<String> {
    let utc = chrono::DateTime::from_timestamp_millis(ms)?;
    match zone.filter(|z| !z.is_empty()) {
        Some(z) => {
            let tz: chrono_tz::Tz = z.parse().ok()?;
            Some(utc.with_timezone(&tz).format("%Y-%m-%d").to_string())
        }
        None => Some(utc.with_timezone(&chrono::Local).format("%Y-%m-%d").to_string()),
    }
}

/// `deviceDayState(source, {now})`: `(currentKey, snapshotKey)`.
pub fn device_day_state(source: &Value, now_ms: i64) -> Option<(String, String)> {
    let window = source.get("periodWindows").and_then(|w| w.get("today"))?;
    let key = crate::fixed_range::date_key(window.get("key"));
    let ends = crate::normalize::timestamp_ms(window.get("endsAt"));
    if key.is_empty() || ends == 0 {
        return None;
    }
    if now_ms < ends {
        return Some((key.clone(), key));
    }
    let zone = source.get("periodWindows").and_then(|w| w.get("timeZone")).and_then(Value::as_str);
    day_key_in_time_zone(now_ms, zone).map(|current| (current, key))
}

/// `read(deviceId, selection, (start, end), revision)`: one device's range.
pub type RangeRead<'a> = dyn FnMut(&str, &str, (&str, &str), &str) -> Option<Value> + 'a;

/// Options for [`resolve_synced_fixed_period`].
pub struct FixedPeriodOptions<'a> {
    pub now_ms: i64,
    pub week_starts_on: u32,
    /// The captured local record (its native ranges contribute directly).
    pub local_device: Option<&'a Value>,
    /// `read(deviceId, selection, (start, end), revision)`.
    pub read: &'a mut RangeRead<'a>,
    /// History fallback for devices without a published range:
    /// `[{deviceId, period, range: {start, end}}]`, `None` when unavailable.
    pub history: &'a mut dyn FnMut(&[Value]) -> Option<Vec<Value>>,
    pub accounting_only: bool,
    pub on_range_read_miss: Option<&'a mut dyn FnMut()>,
}

fn without(value: &Value, keys: &[&str]) -> Value {
    let mut v = value.clone();
    if let Some(m) = v.as_object_mut() {
        for k in keys {
            m.shift_remove(*k);
        }
    }
    v
}

fn ambiguous_sources(sessions: Value) -> Value {
    let Value::Object(map) = sessions else { return sessions };
    Value::Object(
        map.into_iter()
            .map(|(k, mut s)| {
                if s.get("sourceDevice").is_none() {
                    s["sourceDevice"] = json!({ "ambiguous": true });
                }
                (k, s)
            })
            .collect(),
    )
}

/// `resolveSyncedFixedPeriod(selection, devices, revisions, options)`.
pub fn resolve_synced_fixed_period(
    selection: &str,
    devices: &[Value],
    revisions: &Map<String, Value>,
    options: &mut FixedPeriodOptions<'_>,
) -> Option<Value> {
    let kind = PeriodKind::from_id(selection)?;
    struct Entry {
        device: Value,
        range: Option<(String, String)>,
        period: Option<Value>,
    }
    let mut entries = Vec::new();
    for device in devices {
        let id = device.get("deviceId").and_then(Value::as_str).unwrap_or_default();
        let revision = revisions.get(id).and_then(Value::as_str).filter(|r| !r.is_empty());
        let range = device_day_state(device, options.now_ms)
            .and_then(|(current, _)| tm_core::ranges::range_for(kind, &current, options.week_starts_on));
        let Some(range) = range else {
            entries.push(Entry { device: device.clone(), range: None, period: None });
            continue;
        };
        if let Some(local) = options.local_device {
            let window = local.get("nativeRangeWindows").and_then(|w| w.get(selection));
            let period = local.get("nativeRanges").and_then(|r| r.get(selection));
            if let (Some(period), Some(window)) = (period, window)
                && local.get("deviceId") == device.get("deviceId")
                && local.get("updatedAt") == device.get("updatedAt")
                && window.get("start").and_then(Value::as_str) == Some(range.0.as_str())
                && window.get("end").and_then(Value::as_str) == Some(range.1.as_str())
            {
                let projects_enabled = local.get("projectsEnabled") != Some(&Value::Bool(false));
                let normalized =
                    normalize_period_with(period, NormalizeOptions { projects_enabled, now_ms: options.now_ms });
                entries.push(Entry { device: device.clone(), range: Some(range), period: Some(normalized) });
                continue;
            }
        }
        let Some(revision) = revision else {
            entries.push(Entry { device: device.clone(), range: None, period: None });
            continue;
        };
        let period = (options.read)(id, selection, (&range.0, &range.1), revision);
        if period.is_none()
            && let Some(miss) = options.on_range_read_miss.as_mut()
        {
            miss();
        }
        entries.push(Entry { device: device.clone(), range: Some(range), period });
    }
    if !entries.iter().any(|e| e.period.is_some()) {
        return None;
    }
    let missing: Vec<Value> = entries.iter().filter(|e| e.period.is_none()).map(|e| e.device.clone()).collect();
    let mut state = PeriodState::default();
    if options.accounting_only {
        if !missing.is_empty() {
            return None;
        }
        let mut period = empty_period();
        for e in &entries {
            let mut p = e.period.clone().unwrap_or(Value::Null);
            p["sessions"] = json!({});
            p["projects"] = json!({});
            add_period_into(&mut period, &p, options.now_ms, &mut state);
        }
        return Some(json!({ "period": period }));
    }
    let fallback = if missing.is_empty() { Vec::new() } else { (options.history)(&missing)? };
    let mut period = empty_period();
    let mut rows = Vec::new();
    let mut session_sources = Vec::new();
    for e in &entries {
        let id = e.device.get("deviceId");
        let (normalized, range) = match &e.period {
            Some(p) => (p.clone(), e.range.clone()),
            None => {
                let Some(source) = fallback.iter().find(|f| f.get("deviceId") == id) else { continue };
                let n = normalize_period_with(
                    source.get("period").unwrap_or(&Value::Null),
                    NormalizeOptions { projects_enabled: false, now_ms: options.now_ms },
                );
                let r = source.get("range").map(|r| {
                    (r["start"].as_str().unwrap_or("").to_string(), r["end"].as_str().unwrap_or("").to_string())
                });
                (n, r)
            }
        };
        let totals = without(&normalized, &["sessions", "projects"]);
        add_period_into(&mut period, &normalized, options.now_ms, &mut state);
        let metadata = without(&e.device, &["periods"]);
        let mut row_period = totals.clone();
        row_period["projects"] = normalized.get("projects").cloned().unwrap_or(json!({}));
        let mut row = metadata.clone();
        row["period"] = row_period;
        row["range"] = range.as_ref().map_or(Value::Null, |(s, e)| json!({ "start": s, "end": e }));
        rows.push(row);
        if e.period.is_some() {
            let mut src = metadata;
            src[selection] = json!({ "sessions": normalized.get("sessions").cloned().unwrap_or(json!({})) });
            session_sources.push(src);
        }
    }
    let sessions =
        ambiguous_sources(project_session_device_sessions(&period["sessions"], &session_sources, &[selection], false));
    let mut bounds: Option<(String, String)> = None;
    for row in &rows {
        let (Some(s), Some(e)) = (row["range"]["start"].as_str(), row["range"]["end"].as_str()) else { continue };
        bounds = Some(match bounds {
            None => (s.to_string(), e.to_string()),
            Some((bs, be)) => {
                (if s < bs.as_str() { s.to_string() } else { bs }, if e > be.as_str() { e.to_string() } else { be })
            }
        });
    }
    let details = fallback.iter().all(|f| {
        crate::normalize::as_number(f["period"].get("totalTokens")) == 0.0
            && crate::normalize::as_number(f["period"].get("costUsd")) == 0.0
    });
    period["sessions"] = sessions;
    Some(json!({
        "status": "ready", "selection": selection,
        "range": bounds.map_or(Value::Null, |(s, e)| json!({ "start": s, "end": e })),
        "devices": rows, "detailsAvailable": details, "period": period
    }))
}

/// `resolveSyncedSessionPeriod(selection, devices, revisions, options)`:
/// Today/Month sessions with paged detail filled in from fixed-range pages.
pub fn resolve_synced_session_period(
    selection: &str,
    devices: &[Value],
    revisions: &Map<String, Value>,
    now_ms: i64,
    read: &mut RangeRead<'_>,
) -> Value {
    let mut incomplete = false;
    let mut rows = Vec::new();
    for device in devices.iter().filter(|d| !is_period_expired(d, selection, now_ms)) {
        let inline = device.get("periods").and_then(|p| p.get(selection)).cloned().unwrap_or(Value::Null);
        let omitted =
            device.get("sessionDetailsOmitted").and_then(|o| o.get(selection)).and_then(Value::as_f64).unwrap_or(0.0)
                > 0.0;
        let mut row = device.clone();
        if !omitted {
            row[selection] = inline;
            rows.push(row);
            continue;
        }
        let day =
            device.get("periodWindows").and_then(|w| w.get("today")).and_then(|t| t.get("key")).and_then(Value::as_str);
        let id = device.get("deviceId").and_then(Value::as_str).unwrap_or_default();
        let revision = revisions.get(id).and_then(Value::as_str).filter(|r| !r.is_empty());
        let paged = match (day, revision) {
            (Some(day), Some(revision)) => {
                let start =
                    if selection == "month" { format!("{}-01", &day[..day.len().min(7)]) } else { day.to_string() };
                read(id, selection, (&start, day), revision)
            }
            _ => None,
        };
        match paged {
            Some(p) => {
                let mut merged = inline.clone();
                if !merged.is_object() {
                    merged = json!({});
                }
                let mut sessions = p.get("sessions").and_then(Value::as_object).cloned().unwrap_or_default();
                for (k, v) in inline.get("sessions").and_then(Value::as_object).into_iter().flatten() {
                    sessions.insert(k.clone(), v.clone());
                }
                merged["sessions"] = Value::Object(sessions);
                row[selection] = merged;
            }
            None => {
                incomplete = true;
                row[selection] = inline;
            }
        }
        rows.push(row);
    }
    let mut period = merge_periods(rows.iter().map(|r| &r[selection]));
    period["sessions"] =
        ambiguous_sources(project_session_device_sessions(&period["sessions"], &rows, &[selection], false));
    json!({ "period": period, "detailsAvailable": !incomplete, "devices": [] })
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_786_615_200_000; // 2026-08-13T10:40:00Z

    fn device(id: &str) -> Value {
        json!({ "deviceId": id, "updatedAt": "2026-08-13T10:00:00.000Z",
            "periodWindows": { "today": { "key": "2026-08-13", "endsAt": "2026-08-14T00:00:00.000Z" } } })
    }

    fn range_period(id: &str, tokens: u64) -> Value {
        json!({ "totalTokens": tokens, "clients": { "codex": tokens },
            "sessions": { format!("codex:{id}"): { "client": "codex", "sessionId": id, "totalTokens": tokens } } })
    }

    #[test]
    fn day_state_and_cache() {
        assert_eq!(device_day_state(&device("a"), NOW), Some(("2026-08-13".into(), "2026-08-13".into())));
        let mut late = device("a");
        late["periodWindows"]["timeZone"] = json!("Asia/Tokyo");
        assert_eq!(device_day_state(&late, NOW + 86_400_000).map(|d| d.0), Some("2026-08-14".into()));
        let mut cache = FixedRangeReadCache::new(2);
        let mut loads = 0;
        for key in ["a", "a", "b", "c", "a"] {
            cache.read(key, || {
                loads += 1;
                Some(json!(key))
            });
        }
        assert_eq!(loads, 4, "a is evicted after b and c");
        assert_eq!(cache.read("z", || None), None);
    }

    #[test]
    fn exact_ranges_and_history_fallback() {
        let devices = [device("a"), device("b"), device("legacy")];
        let revisions: Map<String, Value> =
            [("a".to_string(), json!("ra")), ("b".to_string(), json!("rb"))].into_iter().collect();
        let reads = std::cell::RefCell::new(Vec::new());
        let mut read = |id: &str, sel: &str, range: (&str, &str), rev: &str| {
            reads.borrow_mut().push((
                id.to_string(),
                sel.to_string(),
                range.0.to_string(),
                range.1.to_string(),
                rev.to_string(),
            ));
            Some(normalize_period_with(&range_period(id, if id == "a" { 10 } else { 20 }), NormalizeOptions::default()))
        };
        let mut history = |missing: &[Value]| {
            Some(
                missing
                    .iter()
                    .map(|d| {
                        json!({ "deviceId": d["deviceId"], "period": { "totalTokens": 5 },
                "range": { "start": "2026-08-07", "end": "2026-08-13" } })
                    })
                    .collect(),
            )
        };
        let mut opts = FixedPeriodOptions {
            now_ms: NOW,
            week_starts_on: 1,
            local_device: None,
            read: &mut read,
            history: &mut history,
            accounting_only: false,
            on_range_read_miss: None,
        };
        let out = resolve_synced_fixed_period("last7", &devices, &revisions, &mut opts).expect("ready");
        assert_eq!(out["period"]["totalTokens"], 35);
        assert_eq!(out["devices"].as_array().map(Vec::len), Some(3));
        assert_eq!(out["detailsAvailable"], false, "History usage hides detail");
        assert_eq!(out["range"], json!({ "start": "2026-08-07", "end": "2026-08-13" }));
        assert_eq!(out["period"]["sessions"]["codex:a"]["sourceDevice"]["deviceId"], "a");
        assert_eq!(
            reads.borrow()[0],
            ("a".into(), "last7".into(), "2026-08-07".into(), "2026-08-13".into(), "ra".into())
        );
        let mut opts = FixedPeriodOptions {
            now_ms: NOW,
            week_starts_on: 1,
            local_device: None,
            read: &mut read,
            history: &mut history,
            accounting_only: true,
            on_range_read_miss: None,
        };
        assert!(
            resolve_synced_fixed_period("last7", &devices, &revisions, &mut opts).is_none(),
            "accounting needs full coverage"
        );
        let mut opts = FixedPeriodOptions {
            now_ms: NOW,
            week_starts_on: 1,
            local_device: None,
            read: &mut read,
            history: &mut history,
            accounting_only: true,
            on_range_read_miss: None,
        };
        let acct = resolve_synced_fixed_period("last7", &devices[..2], &revisions, &mut opts).expect("acct");
        assert_eq!(acct["period"]["totalTokens"], 30);
        assert_eq!(acct["period"]["sessions"], json!({}));
    }

    #[test]
    fn local_scan_contributes_without_a_read() {
        let mut local = device("a");
        local["nativeRangeWindows"] = json!({ "week": { "start": "2026-08-10", "end": "2026-08-13" } });
        local["nativeRanges"] = json!({ "week": range_period("a", 7) });
        let mut read = |_: &str, _: &str, _: (&str, &str), _: &str| -> Option<Value> { panic!("no read expected") };
        let mut history = |_: &[Value]| Some(Vec::new());
        let mut opts = FixedPeriodOptions {
            now_ms: NOW,
            week_starts_on: 1,
            local_device: Some(&local),
            read: &mut read,
            history: &mut history,
            accounting_only: false,
            on_range_read_miss: None,
        };
        let out = resolve_synced_fixed_period("week", &[device("a")], &Map::new(), &mut opts).expect("ready");
        assert_eq!(out["period"]["totalTokens"], 7);
        assert_eq!(out["detailsAvailable"], true);
    }

    #[test]
    fn paged_month_sessions_merge_with_inline_rows() {
        let mut d = device("a");
        d["periods"] = json!({ "month": { "totalTokens": 30, "sessions": { "codex:inline": { "client": "codex", "sessionId": "inline", "totalTokens": 10 } } } });
        d["sessionDetailsOmitted"] = json!({ "month": 1 });
        let revisions: Map<String, Value> = [("a".to_string(), json!("r"))].into_iter().collect();
        let mut seen = None;
        let mut read = |_: &str, _: &str, range: (&str, &str), _: &str| {
            seen = Some((range.0.to_string(), range.1.to_string()));
            Some(
                json!({ "sessions": { "codex:paged": { "client": "codex", "sessionId": "paged", "totalTokens": 20 } } }),
            )
        };
        let out = resolve_synced_session_period("month", &[d.clone()], &revisions, NOW, &mut read);
        assert_eq!(seen, Some(("2026-08-01".into(), "2026-08-13".into())));
        assert_eq!(out["detailsAvailable"], true);
        assert!(out["period"]["sessions"].get("codex:paged").is_some());
        assert!(out["period"]["sessions"].get("codex:inline").is_some());
        let mut none = |_: &str, _: &str, _: (&str, &str), _: &str| None;
        let out = resolve_synced_session_period("month", &[d], &revisions, NOW, &mut none);
        assert_eq!(out["detailsAvailable"], false);
    }
}
