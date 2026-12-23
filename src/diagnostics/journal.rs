//! `shared/diagnosticJournal.js`: a bounded ring of state transitions
//! (enum codes only) for the report's "Recent State Transitions".

use std::sync::Mutex;

use serde_json::{Map, Value, json};

use super::js;

pub const DEFAULT_CAPACITY: usize = 20;
const MAX_EVENT_SCOPE_LENGTH: usize = 64;
const VALID_SUBSYSTEMS: [&str; 7] = ["agent", "client", "collector", "limits", "storage", "stream", "watcher"];
const VALID_CODES: [&str; 9] = [
    "collector-recovered",
    "collector-tick-failed",
    "limits-retry-scheduled",
    "storage-archive-update-failed",
    "stream-disconnected",
    "stream-reconnected",
    "watcher-interval-fallback",
    "watcher-polling-fallback",
    "watcher-rebuild-failed",
];
const VALID_DETAIL_CODES: [&str; 12] = [
    "EMFILE",
    "ENFILE",
    "ENOSPC",
    "connection-refused",
    "connection-reset",
    "dns-failed",
    "eof",
    "http-error",
    "timeout",
    "unreachable",
    "unauthorized",
    "unknown",
];
const VALID_SCOPES: [&str; 5] = ["full", "history", "targeted", "today", "unknown"];
const VALID_MODES: [&str; 4] = ["local", "client", "host", "unknown"];

/// An event as recorded (`{ subsystem, code, detailCode?, scope?, client?,
/// provider?, modeAtEvent?, durationMs? }`).
#[derive(Debug, Clone, Default)]
pub struct Event<'a> {
    pub subsystem: &'a str,
    pub code: &'a str,
    pub detail_code: Option<&'a str>,
    pub scope: Option<&'a str>,
    pub client: Option<&'a str>,
    pub provider: Option<&'a str>,
    pub mode_at_event: Option<&'a str>,
    pub duration_ms: Option<f64>,
}

fn safe_identifier(value: &str) -> Option<String> {
    let n = value.trim().to_lowercase();
    let ok = !n.is_empty()
        && n.len() <= MAX_EVENT_SCOPE_LENGTH
        && n.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && n.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    ok.then_some(n)
}

/// `normalizeDiagnosticEvent(event)`
pub fn normalize(event: &Event, now_ms: i64) -> Option<Value> {
    let subsystem = event.subsystem.trim().to_lowercase();
    let code = event.code.trim().to_lowercase();
    if !VALID_SUBSYSTEMS.contains(&subsystem.as_str()) || !VALID_CODES.contains(&code.as_str()) {
        return None;
    }
    if !code.starts_with(&format!("{subsystem}-")) {
        return None;
    }
    let mut m = Map::new();
    m.insert("at".into(), json!(js::iso(now_ms)));
    m.insert("subsystem".into(), json!(subsystem));
    m.insert("code".into(), json!(code));
    if let Some(d) = event.detail_code.map(str::trim).filter(|d| VALID_DETAIL_CODES.contains(d)) {
        m.insert("detailCode".into(), json!(d));
    }
    let scope = event.scope.map(|s| s.trim().to_lowercase()).filter(|s| VALID_SCOPES.contains(&s.as_str()));
    if let Some(s) = scope.filter(|s| s != "unknown") {
        m.insert("scope".into(), json!(s));
    }
    if let Some(c) = event.client.and_then(safe_identifier) {
        m.insert("client".into(), json!(c));
    }
    if let Some(p) = event.provider.and_then(safe_identifier) {
        m.insert("provider".into(), json!(p));
    }
    let mode = event.mode_at_event.map(|s| s.trim().to_lowercase()).filter(|s| VALID_MODES.contains(&s.as_str()));
    if let Some(mode) = mode.filter(|m| m != "unknown") {
        m.insert("modeAtEvent".into(), json!(mode));
    }
    if let Some(d) = event.duration_ms {
        let d = if d.is_finite() { js::round(d).clamp(0.0, 86_400_000.0) } else { 0.0 };
        m.insert("durationMs".into(), js::num(d));
    }
    Some(Value::Object(m))
}

/// `createDiagnosticJournal({ capacity })`
pub struct Journal {
    capacity: usize,
    started_at: String,
    events: Vec<Value>,
    omitted: usize,
}

impl Journal {
    pub fn new(capacity: usize, now_ms: i64) -> Self {
        Self { capacity: capacity.clamp(1, 64), started_at: js::iso(now_ms), events: Vec::new(), omitted: 0 }
    }

    /// `record(event)`: false when the event is not a known transition.
    pub fn record(&mut self, event: &Event, now_ms: i64) -> bool {
        let Some(normalized) = normalize(event, now_ms) else { return false };
        self.events.push(normalized);
        if self.events.len() > self.capacity {
            self.events.remove(0);
            self.omitted += 1;
        }
        true
    }

    /// `getSnapshot()`
    pub fn snapshot(&self) -> Value {
        json!({ "capacity": self.capacity, "startedAt": self.started_at, "omittedCount": self.omitted, "events": self.events })
    }
}

static JOURNAL: Mutex<Option<Journal>> = Mutex::new(None);

/// The process journal (`diagnosticJournal` in `main.js`), started lazily.
pub fn with<R>(f: impl FnOnce(&mut Journal) -> R) -> R {
    let mut guard = JOURNAL.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(|| {
        // `createDiagnosticJournal()` runs as the main process loads.
        let now = chrono::Utc::now().timestamp_millis();
        let started = super::resources::uptime_seconds().map_or(now, |up| now - up as i64 * 1000);
        Journal::new(DEFAULT_CAPACITY, started)
    }))
}

/// `recordDiagnosticEvent(event)`: stamped with the current hub mode.
pub fn record(event: Event, mode: &str) {
    let now = chrono::Utc::now().timestamp_millis();
    with(|j| j.record(&Event { mode_at_event: Some(mode), ..event }, now));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn journal_keeps_known_transitions_in_a_ring() {
        let mut j = Journal::new(2, 0);
        assert!(!j.record(&Event { subsystem: "stream", code: "collector-recovered", ..Default::default() }, 1));
        assert!(!j.record(&Event { subsystem: "x", code: "y", ..Default::default() }, 1));
        let e = Event {
            subsystem: "limits",
            code: "limits-retry-scheduled",
            provider: Some("Claude"),
            detail_code: Some("free text"),
            mode_at_event: Some("icloud"),
            ..Default::default()
        };
        for _ in 0..3 {
            assert!(j.record(&e, 1000));
        }
        let s = j.snapshot();
        assert_eq!(s["omittedCount"], 1);
        assert_eq!(
            s["events"][0],
            json!({ "at": "1970-01-01T00:00:01.000Z", "subsystem": "limits", "code": "limits-retry-scheduled", "provider": "claude" })
        );
    }
}
