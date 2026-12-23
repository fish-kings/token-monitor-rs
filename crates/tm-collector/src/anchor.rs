//! The full-scan anchor and its restart file.
//!
//! Port of the anchor half of upstream `startCollector`
//! (`collectorAnchorTrust`, `restoreAnchor`, `queueAnchorWrite`,
//! `drainAnchorWrites`). The rewrite never touches upstream's
//! `collector-anchor.json`; it keeps its own `rs-collector-anchor.json` in the
//! same data directory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

use chrono::{DateTime, Local, Offset};
use serde_json::{Map, Value, json};
use tm_core::ranges::NativePastRanges;
use tm_core::usage::{Period, Session, Totals};
use tm_core::{PeriodKind, UsageSummary};

/// This app's restart file (upstream's is `collector-anchor.json`).
pub const ANCHOR_FILE: &str = "rs-collector-anchor.json";
const ANCHOR_SCHEMA_VERSION: u64 = 1;

/// The last full scan. Watch ticks scan only Today and derive Month and All
/// Time from it exactly (`applyPeriodDelta`).
#[derive(Debug, Clone)]
pub struct Anchor {
    /// Local day the scan ran on (`YYYY-MM-DD`).
    pub date_key: String,
    /// `collectionCalendarKey`: IANA zone and UTC offset.
    pub calendar_key: String,
    pub today: Period,
    pub month: Period,
    pub all_time: Period,
    pub config_fingerprint: String,
    /// When the full scan finished (ms since the epoch).
    pub full_scan_at_ms: i64,
    /// The past part of the native ranges for `date_key` (`nativePastRanges`),
    /// when the full scan reported day windows.
    pub native_past: Option<NativePastRanges>,
    /// `dailySessionPastDays`: each scanned past day's period (with its
    /// sessions), kept only while daily session sync is on.
    pub daily_past: Option<BTreeMap<String, Period>>,
}

impl Anchor {
    pub fn summary(&self) -> UsageSummary {
        UsageSummary {
            today: self.today.clone(),
            month: self.month.clone(),
            all_time: self.all_time.clone(),
            ..Default::default()
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "schemaVersion": ANCHOR_SCHEMA_VERSION,
            "dateKey": self.date_key,
            "calendarKey": self.calendar_key,
            "today": period_to_json(&self.today),
            "month": period_to_json(&self.month),
            "allTime": period_to_json(&self.all_time),
            "configFingerprint": self.config_fingerprint,
            "fullScanAt": DateTime::from_timestamp_millis(self.full_scan_at_ms)
                .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
                .unwrap_or_default(),
            "nativePastRanges": self.native_past.as_ref().map(past_to_json).unwrap_or(Value::Null),
            "dailySessionPastDays": self.daily_past.as_ref().map_or(Value::Null, |days| {
                Value::Object(days.iter().map(|(k, p)| (k.clone(), period_to_json(p))).collect())
            }),
        })
    }

    pub fn from_json(saved: &Value) -> Option<Self> {
        if saved.get("schemaVersion").and_then(Value::as_u64) != Some(ANCHOR_SCHEMA_VERSION) {
            return None;
        }
        let s = |k: &str| saved.get(k).and_then(Value::as_str).map(String::from);
        Some(Anchor {
            date_key: s("dateKey")?,
            calendar_key: s("calendarKey")?,
            today: period_from_json(saved.get("today")?)?,
            month: period_from_json(saved.get("month")?)?,
            all_time: period_from_json(saved.get("allTime")?)?,
            config_fingerprint: s("configFingerprint")?,
            full_scan_at_ms: s("fullScanAt")
                .and_then(|t| DateTime::parse_from_rfc3339(&t).ok())
                .map(|d| d.timestamp_millis())
                .unwrap_or(0),
            native_past: saved.get("nativePastRanges").and_then(past_from_json),
            daily_past: saved
                .get("dailySessionPastDays")
                .and_then(Value::as_object)
                .and_then(|days| days.iter().map(|(k, p)| Some((k.clone(), period_from_json(p)?))).collect()),
        })
    }
}

/// `nativePastRanges` in upstream's anchor shape: `todayKey`, `weekStartsOn`,
/// `starts` and `periods` keyed by range name.
fn past_to_json(past: &NativePastRanges) -> Value {
    json!({
        "todayKey": past.today_key,
        "weekStartsOn": past.week_starts_on,
        "starts": Value::Object(past.starts.iter().map(|(k, v)| (k.id().to_string(), json!(v))).collect()),
        "periods": Value::Object(past.periods.iter().map(|(k, p)| (k.id().to_string(), period_to_json(p))).collect()),
    })
}

fn past_from_json(v: &Value) -> Option<NativePastRanges> {
    let obj = v.as_object()?;
    let mut past = NativePastRanges {
        today_key: obj.get("todayKey")?.as_str()?.to_string(),
        week_starts_on: obj.get("weekStartsOn")?.as_u64()? as u32,
        ..Default::default()
    };
    for kind in PeriodKind::RANGES {
        past.starts.insert(kind, obj.get("starts")?.get(kind.id())?.as_str()?.to_string());
        past.periods.insert(kind, period_from_json(obj.get("periods")?.get(kind.id())?)?);
    }
    Some(past)
}

/// `collectionCalendarKey`: `<IANA zone>|<getTimezoneOffset()>` (minutes,
/// positive west of UTC, as JavaScript reports it).
pub fn calendar_key(time_zone: &str, now: DateTime<Local>) -> String {
    let offset_west_minutes = -now.offset().fix().local_minus_utc() / 60;
    format!("{time_zone}|{offset_west_minutes}")
}

pub fn local_day_key(now: DateTime<Local>) -> String {
    now.date_naive().format("%Y-%m-%d").to_string()
}

/// What `collectorAnchorTrust` decides about a saved anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
    /// Unusable: another day, calendar or configuration.
    Rejected,
    /// Usable; the full scan is still fresh when `captured_at_ms` is set,
    /// otherwise the collector reuses the periods but forces a full scan.
    Trusted { captured_at_ms: Option<i64> },
}

/// `collectorAnchorTrust` for the collector itself (no earlier-day or
/// repricing allowances; those belong to a cold-start seed).
pub fn anchor_trust(saved: &Anchor, day_key: &str, calendar: &str, fingerprint: &str, now_ms: i64) -> Trust {
    if saved.date_key != day_key || saved.calendar_key != calendar || saved.config_fingerprint != fingerprint {
        return Trust::Rejected;
    }
    let at = saved.full_scan_at_ms;
    Trust::Trusted { captured_at_ms: (at > 0 && at <= now_ms).then_some(at) }
}

pub fn read_anchor(path: &Path) -> Option<Anchor> {
    let bytes = std::fs::read(path).ok()?;
    Anchor::from_json(&serde_json::from_slice(&bytes).ok()?)
}

/// Background writer for the restart file: only the newest pending snapshot
/// waits behind an active write, and a same-directory rename replaces the
/// file only after the temporary file is flushed, so a failed write leaves
/// the previous file usable (`drainAnchorWrites`).
#[derive(Clone)]
pub struct AnchorWriter {
    inner: Arc<WriterInner>,
}

struct WriterInner {
    path: PathBuf,
    state: Mutex<WriterState>,
    changed: Condvar,
}

#[derive(Default)]
struct WriterState {
    pending: Option<Vec<u8>>,
    writing: bool,
    closed: bool,
}

impl AnchorWriter {
    pub fn new(path: PathBuf) -> Self {
        let inner = Arc::new(WriterInner { path, state: Mutex::default(), changed: Condvar::new() });
        let worker = inner.clone();
        std::thread::Builder::new()
            .name("tm-anchor-writer".into())
            .spawn(move || worker.run())
            .expect("spawn anchor writer");
        Self { inner }
    }

    pub fn path(&self) -> &Path {
        &self.inner.path
    }

    /// Serialize now (a snapshot of this tick) and write in the background.
    pub fn queue(&self, anchor: &Anchor) {
        let Ok(bytes) = serde_json::to_vec(&anchor.to_json()) else { return };
        let mut state = self.inner.state.lock().unwrap();
        state.pending = Some(bytes);
        self.inner.changed.notify_all();
    }

    /// Block until nothing is pending or being written.
    pub fn flush(&self) {
        let mut state = self.inner.state.lock().unwrap();
        while state.pending.is_some() || state.writing {
            state = self.inner.changed.wait(state).unwrap();
        }
    }

    /// Finish pending writes, then stop the thread.
    pub fn close(&self) {
        self.flush();
        self.inner.state.lock().unwrap().closed = true;
        self.inner.changed.notify_all();
    }
}

impl WriterInner {
    fn run(&self) {
        loop {
            let bytes = {
                let mut state = self.state.lock().unwrap();
                loop {
                    if let Some(bytes) = state.pending.take() {
                        state.writing = true;
                        break bytes;
                    }
                    if state.closed {
                        return;
                    }
                    state = self.changed.wait(state).unwrap();
                }
            };
            let _ = write_atomic(&self.path, &bytes);
            self.state.lock().unwrap().writing = false;
            self.changed.notify_all();
        }
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let dir = path.parent().ok_or_else(|| std::io::Error::other("anchor path has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or(ANCHOR_FILE);
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let tmp = dir.join(format!("{name}.{}.{nonce}.tmp", std::process::id()));
    let result = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

// ---- Period <-> JSON (the restart file's period shape) ----

fn totals_to_json(t: &Totals) -> Value {
    json!({
        "totalTokens": t.tokens, "costUsd": t.cost_usd, "cacheReadTokens": t.cache_read,
        "cacheWriteTokens": t.cache_write, "outputTokens": t.output, "unpricedTokens": t.unpriced,
    })
}

fn totals_from_json(v: &Value) -> Totals {
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Totals {
        tokens: n("totalTokens"),
        cost_usd: v.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0),
        cache_read: n("cacheReadTokens"),
        cache_write: n("cacheWriteTokens"),
        output: n("outputTokens"),
        unpriced: n("unpricedTokens"),
    }
}

fn totals_map_to_json(map: &BTreeMap<String, Totals>) -> Value {
    Value::Object(map.iter().map(|(k, t)| (k.clone(), totals_to_json(t))).collect())
}

fn totals_map_from_json(v: Option<&Value>) -> BTreeMap<String, Totals> {
    v.and_then(Value::as_object)
        .map(|m| m.iter().map(|(k, t)| (k.clone(), totals_from_json(t))).collect())
        .unwrap_or_default()
}

fn session_to_json(s: &Session) -> Value {
    let mut out = Map::new();
    out.insert("client".into(), json!(s.client));
    out.insert("sessionId".into(), json!(s.session_id));
    for (key, value) in [
        ("title", &s.title),
        ("projectKey", &s.project_key),
        ("projectLabel", &s.project_label),
        ("projectPath", &s.project_path),
    ] {
        if !value.is_empty() {
            out.insert(key.into(), json!(value));
        }
    }
    out.insert("totals".into(), totals_to_json(&s.totals));
    out.insert("messageCount".into(), json!(s.message_count));
    out.insert("models".into(), totals_map_to_json(&s.models));
    out.insert("providers".into(), json!(s.providers));
    if let Some(ms) = s.first_active_ms {
        out.insert("firstActiveMs".into(), json!(ms));
    }
    if let Some(ms) = s.last_active_ms {
        out.insert("lastActiveMs".into(), json!(ms));
    }
    out.insert("timedOutputTokens".into(), json!(s.timed_output_tokens));
    out.insert("timedDurationMs".into(), json!(s.timed_duration_ms));
    // The scan's own parent link (`applyTokscaleSessionMetadata`).
    if !s.meta.parent_session_id.is_empty() {
        out.insert("parentSessionId".into(), json!(s.meta.parent_session_id));
    }
    Value::Object(out)
}

fn session_from_json(v: &Value) -> Session {
    let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    let n = |k: &str| v.get(k).and_then(Value::as_u64).unwrap_or(0);
    Session {
        client: s("client"),
        session_id: s("sessionId"),
        title: s("title"),
        project_key: s("projectKey"),
        project_label: s("projectLabel"),
        project_path: s("projectPath"),
        totals: v.get("totals").map(totals_from_json).unwrap_or_default(),
        message_count: n("messageCount"),
        models: totals_map_from_json(v.get("models")),
        providers: v
            .get("providers")
            .and_then(Value::as_object)
            .map(|m| m.iter().filter_map(|(k, t)| Some((k.clone(), t.as_u64()?))).collect())
            .unwrap_or_default(),
        first_active_ms: v.get("firstActiveMs").and_then(Value::as_i64),
        last_active_ms: v.get("lastActiveMs").and_then(Value::as_i64),
        timed_output_tokens: n("timedOutputTokens"),
        timed_duration_ms: n("timedDurationMs"),
        archived: false,
        meta: tm_core::sessions::SessionMeta { parent_session_id: s("parentSessionId"), ..Default::default() },
    }
}

pub fn period_to_json(p: &Period) -> Value {
    json!({
        "totals": totals_to_json(&p.totals),
        "timedOutputTokens": p.timed_output_tokens,
        "timedDurationMs": p.timed_duration_ms,
        "timedTokens": p.timed_tokens,
        "modelThroughput": (!p.model_throughput_unknown).then(|| tm_core::usage::throughput_map_to_json(&p.model_throughput)),
        "clients": totals_map_to_json(&p.clients),
        "models": totals_map_to_json(&p.models),
        "clientModels": Value::Object(p.client_models.iter().map(|(k, m)| (k.clone(), totals_map_to_json(m))).collect()),
        "sessions": Value::Object(p.sessions.iter().map(|(k, s)| (k.clone(), session_to_json(s))).collect()),
    })
}

pub fn period_from_json(v: &Value) -> Option<Period> {
    let obj = v.as_object()?;
    Some(Period {
        totals: obj.get("totals").map(totals_from_json).unwrap_or_default(),
        timed_output_tokens: obj.get("timedOutputTokens").and_then(Value::as_u64).unwrap_or(0),
        timed_duration_ms: obj.get("timedDurationMs").and_then(Value::as_u64).unwrap_or(0),
        timed_tokens: obj.get("timedTokens").and_then(Value::as_u64).unwrap_or(0),
        model_throughput: tm_core::usage::throughput_map_from_json(obj.get("modelThroughput")),
        // Anchors written before throughput attribution lack the map.
        model_throughput_unknown: !obj.contains_key("modelThroughput"),
        clients: totals_map_from_json(obj.get("clients")),
        models: totals_map_from_json(obj.get("models")),
        client_models: obj
            .get("clientModels")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), totals_map_from_json(Some(v)))).collect())
            .unwrap_or_default(),
        sessions: obj
            .get("sessions")
            .and_then(Value::as_object)
            .map(|m| m.iter().map(|(k, v)| (k.clone(), session_from_json(v))).collect())
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::period_from_report;

    fn sample() -> Anchor {
        let report = json!({ "entries": [
            { "client": "claude", "sessionId": "s1", "model": "opus", "provider": "anthropic", "input": 10,
              "output": 5, "cacheRead": 100, "cost": 0.5, "workspaceKey": "w", "workspaceLabel": "proj" },
        ], "sessions": [{ "client": "claude", "sessionId": "s1", "title": "Hi", "firstActiveMs": 3, "lastActiveMs": 5 }] });
        let p = period_from_report(&report);
        Anchor {
            date_key: "2026-12-18".into(),
            calendar_key: "Asia/Shanghai|-480".into(),
            today: p.clone(),
            month: p.clone(),
            all_time: p,
            config_fingerprint: "claude|2024-01-01|projects:on".into(),
            full_scan_at_ms: 1_700_000_000_123,
            native_past: None,
            daily_past: None,
        }
    }

    #[test]
    fn daily_session_past_days_round_trip_with_sessions() {
        let mut a = sample();
        assert!(Anchor::from_json(&a.to_json()).unwrap().daily_past.is_none());
        let day = a.today.clone();
        a.daily_past = Some([("2026-12-17".to_string(), day)].into_iter().collect());
        let b = Anchor::from_json(&a.to_json()).unwrap();
        let days = b.daily_past.expect("days");
        assert_eq!(days["2026-12-17"].sessions.len(), 1);
        assert_eq!(days["2026-12-17"].totals.tokens, a.today.totals.tokens);
    }

    #[test]
    fn anchor_round_trips() {
        let a = sample();
        let b = Anchor::from_json(&a.to_json()).unwrap();
        assert_eq!(a.today, b.today);
        assert_eq!(a.all_time, b.all_time);
        assert_eq!(b.full_scan_at_ms, a.full_scan_at_ms);
        assert_eq!(b.calendar_key, a.calendar_key);
    }

    #[test]
    fn native_past_ranges_round_trip() {
        let mut a = sample();
        let mut days = BTreeMap::new();
        days.insert("2026-12-17".to_string(), a.today.clone());
        a.native_past = Some(NativePastRanges::from_days(&days, "2026-12-18", 1));
        let b = Anchor::from_json(&a.to_json()).unwrap();
        assert_eq!(b.native_past, a.native_past);
        assert!(b.native_past.unwrap().matches("2026-12-18", 1));
    }

    #[test]
    fn trust_requires_day_calendar_and_config() {
        let a = sample();
        let fp = a.config_fingerprint.clone();
        let now = a.full_scan_at_ms + 1000;
        assert_eq!(
            anchor_trust(&a, "2026-12-18", "Asia/Shanghai|-480", &fp, now),
            Trust::Trusted { captured_at_ms: Some(a.full_scan_at_ms) }
        );
        assert_eq!(anchor_trust(&a, "2026-12-19", "Asia/Shanghai|-480", &fp, now), Trust::Rejected);
        assert_eq!(anchor_trust(&a, "2026-12-18", "UTC|0", &fp, now), Trust::Rejected);
        assert_eq!(anchor_trust(&a, "2026-12-18", "Asia/Shanghai|-480", "other", now), Trust::Rejected);
        // A future capture time cannot be trusted: reuse, but rescan.
        assert_eq!(
            anchor_trust(&a, "2026-12-18", "Asia/Shanghai|-480", &fp, 0),
            Trust::Trusted { captured_at_ms: None }
        );
    }

    #[test]
    fn writer_replaces_the_file_atomically() {
        let dir = std::env::temp_dir().join(format!("tm-anchor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let writer = AnchorWriter::new(dir.join(ANCHOR_FILE));
        let mut a = sample();
        writer.queue(&a);
        a.date_key = "2026-12-19".into();
        writer.queue(&a);
        writer.close();
        assert_eq!(read_anchor(&dir.join(ANCHOR_FILE)).unwrap().date_key, "2026-12-19");
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names.len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
