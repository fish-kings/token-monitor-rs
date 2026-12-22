//! Upload scheduling: the interval gate and the quiet-period batching of
//! limits-only updates.
//!
//! Ports upstream `src/electron/syncUploadScheduler.js` and
//! `src/shared/usage/limitsUploadBatcher.js`. [`SchedulerState`] is the pure
//! policy (testable with an explicit clock); [`SyncUploadScheduler`] drives it
//! on a worker thread that performs the uploads one at a time.
//!
//! Rules:
//! - Records carry a revision; anything older than the newest seen is dropped.
//! - Interval 0 (live): upload immediately; a limits-only record may be
//!   deferred and is sent after 1 s of quiet or 3 s at most, unless a newer
//!   immediate record replaces it.
//! - Interval N: the first record uploads immediately, later ones wait until
//!   N ms after the previous upload; only the newest pending record is sent.
//! - Records arriving while an upload is in flight coalesce into one.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::interval::normalize_sync_upload_interval_ms;

/// `QUIET_MS`.
pub const LIMITS_QUIET_MS: i64 = 1000;
/// `MAX_WAIT_MS`.
pub const LIMITS_MAX_WAIT_MS: i64 = 3000;

/// A queued record.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub summary: Value,
    pub revision: f64,
}

/// The scheduler's pure policy.
#[derive(Debug, Clone)]
pub struct SchedulerState {
    interval_ms: i64,
    last_upload_at: Option<i64>,
    pending: Option<Entry>,
    due_at: Option<i64>,
    /// The limits batch (interval 0 only).
    batch: Option<Entry>,
    quiet_at: Option<i64>,
    deadline_at: Option<i64>,
    next_revision: f64,
    highest_revision: f64,
    stopped: bool,
}

impl SchedulerState {
    pub fn new(interval_ms: u64) -> Self {
        SchedulerState {
            interval_ms: normalize_sync_upload_interval_ms(interval_ms as f64, 0.0) as i64,
            last_upload_at: None,
            pending: None,
            due_at: None,
            batch: None,
            quiet_at: None,
            deadline_at: None,
            next_revision: 0.0,
            highest_revision: f64::NEG_INFINITY,
            stopped: false,
        }
    }

    pub fn interval_ms(&self) -> i64 {
        self.interval_ms
    }

    fn admit(&mut self, revision: Option<f64>) -> Option<f64> {
        let resolved = match revision.filter(|r| r.is_finite()) {
            Some(r) => r,
            None => {
                self.next_revision += 1.0;
                self.next_revision
            }
        };
        self.next_revision = self.next_revision.max(resolved);
        if resolved < self.highest_revision {
            return None;
        }
        self.highest_revision = resolved;
        Some(resolved)
    }

    fn schedule(&mut self, now: i64, entry: Entry) {
        let due = match self.last_upload_at {
            Some(last) if self.interval_ms > 0 && now - last < self.interval_ms => last + self.interval_ms,
            _ => now,
        };
        self.pending = Some(entry);
        self.due_at = Some(due);
    }

    /// `enqueue(summary, revision, deferUpload)`.
    pub fn enqueue(&mut self, now: i64, summary: Value, revision: Option<f64>, defer_limits: bool) {
        if self.stopped {
            return;
        }
        let Some(revision) = self.admit(revision) else { return };
        let entry = Entry { summary, revision };
        if self.interval_ms == 0 && defer_limits {
            self.batch = Some(entry);
            self.quiet_at = Some(now + LIMITS_QUIET_MS);
            self.deadline_at.get_or_insert(now + LIMITS_MAX_WAIT_MS);
            return;
        }
        // An immediate record already includes the latest limits.
        self.clear_batch();
        self.schedule(now, entry);
    }

    fn clear_batch(&mut self) {
        self.batch = None;
        self.quiet_at = None;
        self.deadline_at = None;
    }

    /// When the worker should next wake.
    pub fn next_wake(&self) -> Option<i64> {
        let batch = match (self.quiet_at, self.deadline_at) {
            (Some(q), Some(d)) => Some(q.min(d)),
            (q, d) => q.or(d),
        };
        [self.due_at, batch].into_iter().flatten().min()
    }

    /// The record to upload now, if any.
    pub fn take_due(&mut self, now: i64) -> Option<Entry> {
        if self.stopped {
            return None;
        }
        if self.next_wake().is_some_and(|w| w <= now) && self.batch.is_some() && self.next_batch_due(now) {
            let entry = self.batch.take();
            self.clear_batch();
            if let Some(e) = entry {
                // Hand the batched record to the interval gate like any record.
                self.schedule(now, e);
            }
        }
        if self.due_at.is_some_and(|d| d <= now) {
            self.due_at = None;
            return self.pending.take();
        }
        None
    }

    fn next_batch_due(&self, now: i64) -> bool {
        self.quiet_at.is_some_and(|q| q <= now) || self.deadline_at.is_some_and(|d| d <= now)
    }

    /// Record a finished upload (success or failure: upstream stamps only
    /// successes, so a failure leaves the gate open).
    pub fn on_uploaded(&mut self, now: i64, ok: bool) {
        if ok {
            self.last_upload_at = Some(now);
        }
        if let (Some(_), Some(last)) = (&self.pending, self.last_upload_at) {
            let due = if self.interval_ms <= 0 { now } else { last + self.interval_ms };
            self.due_at = Some(due);
        }
    }

    /// `flush()`: send what is pending now, including a limits batch.
    pub fn flush(&mut self, now: i64) {
        if let Some(e) = self.batch.take() {
            self.clear_batch();
            self.pending = Some(e);
        }
        if self.pending.is_some() {
            self.due_at = Some(now);
        }
    }

    pub fn stop(&mut self) {
        self.stopped = true;
        self.pending = None;
        self.due_at = None;
        self.clear_batch();
    }

    /// Nothing is due at or before `now` (only future work remains).
    pub fn due_at_or_after(&self, now: i64) -> bool {
        self.due_at.is_none_or(|d| d > now)
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some() || self.batch.is_some()
    }
}

enum Message {
    Enqueue { summary: Value, revision: Option<f64>, defer_limits: bool },
    Flush(Sender<()>),
    Stop,
}

/// The upload callback: `Ok` stamps the interval gate.
pub type UploadFn = Box<dyn FnMut(&Value) -> anyhow::Result<()> + Send>;
/// Error reporting (`onError`).
pub type ErrorFn = Box<dyn FnMut(&anyhow::Error) + Send>;

/// A worker thread running [`SchedulerState`] (`createSyncUploadScheduler`).
pub struct SyncUploadScheduler {
    tx: Sender<Message>,
    worker: Option<JoinHandle<()>>,
}

impl SyncUploadScheduler {
    pub fn new(interval_ms: u64, upload: UploadFn, on_error: Option<ErrorFn>) -> Self {
        let (tx, rx) = channel();
        let worker = std::thread::Builder::new()
            .name("tm-sync-upload".into())
            .spawn(move || run(rx, SchedulerState::new(interval_ms), upload, on_error))
            .ok();
        SyncUploadScheduler { tx, worker }
    }

    /// Queue a complete device record. `defer_limits` marks a limits-only
    /// update that may wait for the quiet period (live interval only).
    pub fn enqueue(&self, summary: Value, revision: Option<f64>, defer_limits: bool) {
        let _ = self.tx.send(Message::Enqueue { summary, revision, defer_limits });
    }

    /// Send anything pending and wait for it.
    pub fn flush(&self) {
        let (done_tx, done_rx) = channel();
        if self.tx.send(Message::Flush(done_tx)).is_ok() {
            let _ = done_rx.recv();
        }
    }

    pub fn stop(&mut self) {
        let _ = self.tx.send(Message::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for SyncUploadScheduler {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(rx: Receiver<Message>, mut state: SchedulerState, mut upload: UploadFn, mut on_error: Option<ErrorFn>) {
    let start = Instant::now();
    let now = || start.elapsed().as_millis() as i64;
    let mut flush_waiters: Vec<Sender<()>> = Vec::new();
    loop {
        // Drain everything queued so concurrent records coalesce.
        let mut message = match state.next_wake() {
            Some(wake) => {
                let wait = (wake - now()).max(0) as u64;
                match rx.recv_timeout(Duration::from_millis(wait)) {
                    Ok(m) => Some(m),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => return,
            },
        };
        while let Some(m) = message.take() {
            match m {
                Message::Enqueue { summary, revision, defer_limits } => {
                    state.enqueue(now(), summary, revision, defer_limits)
                }
                Message::Flush(done) => {
                    state.flush(now());
                    flush_waiters.push(done);
                }
                Message::Stop => {
                    state.stop();
                    for w in flush_waiters.drain(..) {
                        let _ = w.send(());
                    }
                    return;
                }
            }
            message = rx.try_recv().ok();
        }
        while let Some(entry) = state.take_due(now()) {
            let result = upload(&entry.summary);
            if let (Err(error), Some(report)) = (&result, on_error.as_mut()) {
                report(error);
            }
            state.on_uploaded(now(), result.is_ok());
            // Newer records that arrived during the upload coalesce first.
            while let Ok(m) = rx.try_recv() {
                match m {
                    Message::Enqueue { summary, revision, defer_limits } => {
                        state.enqueue(now(), summary, revision, defer_limits)
                    }
                    Message::Flush(done) => {
                        state.flush(now());
                        flush_waiters.push(done);
                    }
                    Message::Stop => {
                        state.stop();
                        for w in flush_waiters.drain(..) {
                            let _ = w.send(());
                        }
                        return;
                    }
                }
            }
        }
        // A flush waits only until what was pending has been sent.
        if state.due_at_or_after(now()) {
            for w in flush_waiters.drain(..) {
                let _ = w.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use serde_json::json;

    use super::*;

    fn rev(e: Option<Entry>) -> Option<f64> {
        e.map(|e| e.revision)
    }

    #[test]
    fn live_interval_uploads_immediately_and_drops_old_revisions() {
        let mut s = SchedulerState::new(0);
        s.enqueue(0, json!(1), Some(5.0), false);
        assert_eq!(rev(s.take_due(0)), Some(5.0));
        s.on_uploaded(10, true);
        s.enqueue(20, json!(2), Some(4.0), false);
        assert_eq!(s.take_due(20), None, "older revision dropped");
        s.enqueue(20, json!(3), None, false);
        assert_eq!(rev(s.take_due(20)), Some(6.0), "auto revisions continue after explicit ones");
    }

    #[test]
    fn interval_gate_waits_and_keeps_only_newest() {
        let mut s = SchedulerState::new(600_000);
        s.enqueue(0, json!("a"), None, false);
        assert!(s.take_due(0).is_some());
        s.on_uploaded(0, true);
        s.enqueue(1_000, json!("b"), None, false);
        s.enqueue(2_000, json!("c"), None, false);
        assert_eq!(s.next_wake(), Some(600_000));
        assert_eq!(s.take_due(599_999), None);
        let e = s.take_due(600_000).expect("due");
        assert_eq!(e.summary, json!("c"));
        s.on_uploaded(600_010, true);
        s.enqueue(1_300_000, json!("d"), None, false);
        assert!(s.take_due(1_300_000).is_some(), "elapsed ≥ interval uploads at once");
        // Unknown intervals normalize to live.
        assert_eq!(SchedulerState::new(123).interval_ms(), 0);
    }

    #[test]
    fn limits_batch_waits_for_quiet_or_deadline() {
        let mut s = SchedulerState::new(0);
        s.enqueue(0, json!("l1"), None, true);
        assert_eq!(s.take_due(500), None);
        s.enqueue(800, json!("l2"), None, true);
        assert_eq!(s.next_wake(), Some(1_800));
        s.enqueue(1_600, json!("l3"), None, true);
        s.enqueue(2_500, json!("l4"), None, true);
        // The 3 s deadline from the first deferred record fires.
        assert_eq!(s.take_due(2_999), None);
        assert_eq!(s.take_due(3_000).map(|e| e.summary), Some(json!("l4")));
        // An immediate record replaces a waiting batch.
        s.enqueue(4_000, json!("l5"), None, true);
        s.enqueue(4_100, json!("full"), None, false);
        assert_eq!(s.take_due(4_100).map(|e| e.summary), Some(json!("full")));
        assert_eq!(s.take_due(10_000), None);
        // flush sends a batch at once; stop discards.
        s.enqueue(11_000, json!("l6"), None, true);
        s.flush(11_001);
        assert_eq!(s.take_due(11_001).map(|e| e.summary), Some(json!("l6")));
        s.enqueue(12_000, json!("x"), None, false);
        s.stop();
        assert_eq!(s.take_due(12_000), None);
    }

    #[test]
    fn worker_uploads_and_flushes() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let mut scheduler = SyncUploadScheduler::new(
            0,
            Box::new(move |v| {
                sink.lock().expect("lock").push(v.clone());
                Ok(())
            }),
            None,
        );
        scheduler.enqueue(json!(1), None, false);
        scheduler.enqueue(json!(2), None, true);
        scheduler.flush();
        scheduler.stop();
        let seen = seen.lock().expect("lock").clone();
        assert_eq!(seen.last(), Some(&json!(2)));
        assert!(seen.contains(&json!(1)) || seen.len() == 1);
    }
}
