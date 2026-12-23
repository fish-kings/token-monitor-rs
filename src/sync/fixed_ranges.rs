//! Fixed-range publication and reads in the app (upstream
//! `collector.js` `composeNativeRanges` → `nativeRanges` on the device
//! record, `embeddedHubWorker.js` `publishRanges`, and `main.js`
//! `resolveSyncedPeriodForStats` over `syncedFixedPeriod.js`).
//!
//! - The local record carries the collector's four ranges
//!   (`nativeRanges` + `nativeRangeWindows`). A client upload publishes them
//!   through the tm-sync uploader (`PUT /api/fixed-ranges`), iCloud through
//!   its store, and the hosted Hub in-process ([`HostRangePublisher`]).
//! - Reading: when the aggregate lists `fixedRangeRevisions`, a synced
//!   Yesterday / Week / 7D / 30D is each device's published range (the
//!   local device's own native range, History for devices without one), and
//!   a Today / Month whose session detail was omitted from uploads is paged
//!   back in ([`resolve`]). Reads go to the destination of the current mode
//!   ([`RangeReader`]) and run off the UI thread.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use serde_json::{Map, Value, json};
use tm_core::{PeriodKind, UsageSummary};
use tm_sync::client::{HubEndpoint, SharedTransport};
use tm_sync::synced_fixed_period::{
    FixedPeriodOptions, FixedRangeReadCache, resolve_synced_fixed_period, resolve_synced_session_period,
};

/// `composeNativeRanges`: the collector's four ranges with their windows, or
/// `None` unless every range was composed for this calendar.
pub fn native_ranges(summary: &UsageSummary) -> Option<(Value, Value)> {
    let mut ranges = Map::new();
    let mut windows = Map::new();
    for kind in PeriodKind::RANGES {
        let period = summary.ranges.get(&kind)?;
        let (start, end) = summary.range_windows.get(&kind)?;
        ranges.insert(kind.id().into(), tm_sync::record::period_json(period, true));
        windows.insert(kind.id().into(), json!({ "start": start, "end": end }));
    }
    Some((Value::Object(ranges), Value::Object(windows)))
}

/// Where a mode reads another device's published range.
#[derive(Clone)]
pub enum RangeReader {
    /// `fetchFixedRange` against the configured Hub.
    Client { transport: SharedTransport, endpoint: HubEndpoint },
    /// The hosted Hub, in-process (`embeddedHub.hub.readFixedRange`).
    Host(Arc<tm_hub::HubHandle>),
    /// The iCloud store (`icloudSync.readFixedRange`).
    Icloud(tm_sync::icloud::IcloudSyncRuntime),
}

impl RangeReader {
    fn read(&self, device_id: &str, name: &str, window: (&str, &str), revision: &str) -> Option<Value> {
        match self {
            RangeReader::Client { transport, endpoint } => tm_sync::client::fixed_ranges::fetch_fixed_range(
                transport.as_ref(),
                &endpoint.url,
                device_id,
                name,
                window,
                &endpoint.auth_headers(),
                Some(revision),
            ),
            RangeReader::Host(handle) => handle.read_fixed_range(device_id, name, window.0, window.1, revision),
            RangeReader::Icloud(runtime) => {
                runtime.read_fixed_range(device_id, name, &json!({ "start": window.0, "end": window.1 }), revision)
            }
        }
    }
}

/// What [`resolve`] produced for one stats snapshot.
#[derive(Debug, Clone, Default)]
pub struct Resolved {
    /// Range → `(merged period JSON, per-device rows)`.
    pub ranges: BTreeMap<PeriodKind, (Value, Vec<Value>)>,
    /// Today / Month → the period with paged session detail.
    pub sessions: BTreeMap<PeriodKind, Value>,
}

/// The inputs a resolution depends on: a new key means a new read.
pub fn resolution_key(stats: &Value, local: Option<&Value>, week_starts_on: u32, today: &str) -> Option<String> {
    let revisions = stats.get("fixedRangeRevisions").and_then(Value::as_object).filter(|r| !r.is_empty())?;
    let devices: Vec<Value> = stats["devices"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| json!([d["deviceId"], d["updatedAt"], d.pointer("/periodWindows/today/key")]))
        .collect();
    let local = local.map(|l| json!([l["deviceId"], l["updatedAt"], l["nativeRangeWindows"]]));
    Some(json!([revisions, devices, local, stats.get("sessionDetailsOmitted"), week_starts_on, today]).to_string())
}

/// `resolveSyncedPeriodForStats` for every range (and paged Today/Month
/// sessions). `fallback` holds the History rows of each range
/// (`historyFallbackForDevices`). Blocking: run off the UI thread.
pub fn resolve(
    stats: &Value,
    local: Option<&Value>,
    fallback: &BTreeMap<PeriodKind, Vec<Value>>,
    reader: &RangeReader,
    cache: &Mutex<FixedRangeReadCache>,
    now_ms: i64,
    week_starts_on: u32,
) -> Resolved {
    let mut out = Resolved::default();
    let Some(revisions) = stats.get("fixedRangeRevisions").and_then(Value::as_object).filter(|r| !r.is_empty()) else {
        return out;
    };
    let devices: Vec<Value> = stats["devices"].as_array().cloned().unwrap_or_default();
    let mut read = |id: &str, name: &str, window: (&str, &str), revision: &str| -> Option<Value> {
        let key = json!([id, name, window.0, window.1, revision]).to_string();
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.read(&key, || reader.read(id, name, window, revision))
    };
    for kind in PeriodKind::RANGES {
        let rows = fallback.get(&kind);
        let mut history = |missing: &[Value]| -> Option<Vec<Value>> {
            let rows = rows?;
            Some(rows.iter().filter(|r| missing.iter().any(|m| m["deviceId"] == r["deviceId"])).cloned().collect())
        };
        let mut options = FixedPeriodOptions {
            now_ms,
            week_starts_on,
            local_device: local,
            read: &mut read,
            history: &mut history,
            accounting_only: false,
            on_range_read_miss: None,
        };
        if let Some(result) = resolve_synced_fixed_period(kind.id(), &devices, revisions, &mut options) {
            let rows = result["devices"].as_array().cloned().unwrap_or_default();
            out.ranges.insert(kind, (result["period"].clone(), rows));
        }
    }
    for kind in [PeriodKind::Today, PeriodKind::Month] {
        let omitted = stats.pointer(&format!("/sessionDetailsOmitted/{}", kind.id())).and_then(Value::as_f64);
        if omitted.is_some_and(|n| n > 0.0) {
            let result = resolve_synced_session_period(kind.id(), &devices, revisions, now_ms, &mut read);
            out.sessions.insert(kind, result["period"].clone());
        }
    }
    out
}

/// A fresh publication id (`randomUUID()`-shaped hex: 32 digits).
fn new_revision() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(nanos);
    format!("{:016x}{:016x}", hasher.finish(), nanos as u64)
}

/// `publishRanges` for the hosted Hub: the local device's ranges go
/// straight into the in-process Hub once per observation.
#[derive(Default)]
pub struct HostRangePublisher {
    observed: Mutex<String>,
}

impl HostRangePublisher {
    /// `embeddedHubWorker.ingest`'s range step: publish `record`'s ranges
    /// (daily when it carries `dailySessionPeriods`, else the four names)
    /// once per observation. A daily publication that does not fit falls
    /// back to the four names without marking the observation. Returns
    /// whether this observation is published. Blocking.
    pub fn publish(&self, hub: &tm_hub::Hub, record: &Value, titles: bool, generation: Option<i64>) -> bool {
        if record.get("nativeRanges").is_none_or(Value::is_null) {
            return false;
        }
        let observation = json!([
            record["deviceId"],
            record["updatedAt"],
            generation,
            record.get("projectsEnabled") != Some(&Value::Bool(false)),
            record["nativeRangeWindows"],
            record.get("dailySessionPeriods").is_some()
        ])
        .to_string();
        let mut observed = self.observed.lock().unwrap_or_else(|e| e.into_inner());
        if *observed == observation {
            return true;
        }
        if publish_ranges(hub, record, titles, generation) {
            *observed = observation;
            return true;
        }
        if record.get("dailySessionPeriods").is_some() {
            let mut fixed = record.clone();
            if let Some(m) = fixed.as_object_mut() {
                m.shift_remove("dailySessionPeriods");
            }
            publish_ranges(hub, &fixed, titles, generation);
        }
        false
    }
}

/// `publishRanges(record, options)`: page by page until the Hub reports the
/// publication complete.
fn publish_ranges(hub: &tm_hub::Hub, record: &Value, titles: bool, generation: Option<i64>) -> bool {
    let device_id = record["deviceId"].as_str().unwrap_or_default();
    let Ok(pages) = tm_sync::fixed_range_pages::fixed_range_upload_pages(record, titles, generation, &new_revision())
    else {
        return false;
    };
    for page in pages {
        match hub.accept_fixed_range(device_id, &page) {
            Ok((200, Some(true))) => return true,
            Ok((200, _)) => continue,
            _ => return false,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::Period;

    fn summary_with_ranges() -> UsageSummary {
        let mut s = UsageSummary::default();
        for (i, kind) in PeriodKind::RANGES.into_iter().enumerate() {
            let mut p = Period::default();
            p.totals.tokens = 10 * (i as u64 + 1);
            s.ranges.insert(kind, p);
            s.range_windows.insert(kind, ("2026-08-07".into(), "2026-08-13".into()));
        }
        s
    }

    #[::core::prelude::v1::test]
    fn native_ranges_need_every_range() {
        let mut s = summary_with_ranges();
        let (ranges, windows) = native_ranges(&s).expect("ranges");
        assert_eq!(ranges["last7"]["totalTokens"], 30);
        assert_eq!(windows["week"]["end"], "2026-08-13");
        s.range_windows.remove(&PeriodKind::Yesterday);
        assert!(native_ranges(&s).is_none());
    }

    #[::core::prelude::v1::test]
    fn host_publication_is_readable_and_resolves_for_remote_views() {
        let dir = std::env::temp_dir().join(format!("tm-rs-fixed-ranges-{}", new_revision()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = tm_hub::HubConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_path: dir.join("rs-hub.sqlite"),
            ..tm_hub::HubConfig::default()
        };
        let handle = Arc::new(tm_hub::Hub::start(config).unwrap());
        let now = chrono::Utc::now();
        let day = now.format("%Y-%m-%d").to_string();
        let at = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let end = (now + chrono::Duration::days(1)).format("%Y-%m-%dT00:00:00.000Z").to_string();
        let sessions = json!({ "codex:s1": { "client": "codex", "sessionId": "s1", "totalTokens": 7 } });
        let record = json!({ "deviceId": "mac", "updatedAt": at,
            "periodWindows": { "today": { "key": day, "endsAt": end } },
            "today": { "totalTokens": 7 }, "month": { "totalTokens": 7 }, "allTime": { "totalTokens": 7 },
            "nativeRanges": { "last7": { "totalTokens": 7, "sessions": sessions } },
            "nativeRangeWindows": { "last7": { "start": tm_sync::fixed_range::shift_day(&day, -6), "end": day } } });
        handle.ingest(&record).unwrap();
        let publisher = HostRangePublisher::default();
        publisher.publish(&handle, &record, false, None);
        let stats = handle.get_stats();
        let revision = stats["fixedRangeRevisions"]["mac"].as_str().expect("published").to_string();
        // Publishing the same observation again keeps the revision.
        publisher.publish(&handle, &record, false, None);
        assert_eq!(handle.get_stats()["fixedRangeRevisions"]["mac"], revision.as_str());
        let reader = RangeReader::Host(handle.clone());
        let cache = Mutex::new(FixedRangeReadCache::default());
        let resolved = resolve(&stats, None, &BTreeMap::new(), &reader, &cache, now.timestamp_millis(), 1);
        let (period, rows) = &resolved.ranges[&PeriodKind::Last7];
        assert_eq!(period["totalTokens"], 7);
        assert_eq!(period["sessions"]["codex:s1"]["sourceDevice"]["deviceId"], "mac");
        assert_eq!(rows.len(), 1);
        assert!(resolution_key(&stats, None, 1, &day).is_some());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[::core::prelude::v1::test]
    fn host_publishes_daily_session_ranges() {
        let dir = std::env::temp_dir().join(format!("tm-rs-daily-ranges-{}", new_revision()));
        std::fs::create_dir_all(&dir).unwrap();
        let config = tm_hub::HubConfig {
            host: "127.0.0.1".into(),
            port: 0,
            data_path: dir.join("rs-hub.sqlite"),
            ..tm_hub::HubConfig::default()
        };
        let handle = Arc::new(tm_hub::Hub::start(config).unwrap());
        let now = chrono::Utc::now();
        let day = now.format("%Y-%m-%d").to_string();
        let at = now.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
        let end = (now + chrono::Duration::days(1)).format("%Y-%m-%dT00:00:00.000Z").to_string();
        let mut days = Map::new();
        for i in 0..31 {
            let key = tm_sync::fixed_range::shift_day(&day, -i);
            days.insert(
                key.clone(),
                json!({ "totalTokens": 2, "sessions": { format!("codex:{key}"): {
                "client": "codex", "sessionId": key, "totalTokens": 2 } } }),
            );
        }
        let record = json!({ "deviceId": "mac", "updatedAt": at,
            "periodWindows": { "today": { "key": day, "endsAt": end } },
            "today": { "totalTokens": 2 }, "month": { "totalTokens": 2 }, "allTime": { "totalTokens": 62 },
            "nativeRanges": { "last7": { "totalTokens": 14 } },
            "nativeRangeWindows": { "last7": { "start": tm_sync::fixed_range::shift_day(&day, -6), "end": day } },
            "dailySessionPeriods": days });
        handle.ingest(&record).unwrap();
        assert!(HostRangePublisher::default().publish(&handle, &record, false, None));
        let revision = handle.get_stats()["fixedRangeRevisions"]["mac"].as_str().unwrap().to_string();
        let start = tm_sync::fixed_range::shift_day(&day, -6);
        let week = handle.read_fixed_range("mac", "last7", &start, &day, &revision).expect("seven days");
        assert_eq!(week["totalTokens"], 14);
        assert_eq!(week["sessions"].as_object().unwrap().len(), 7);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
