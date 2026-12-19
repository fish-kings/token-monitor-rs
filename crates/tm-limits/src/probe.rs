//! Per-dispatch plumbing shared by the runtime, the HTTP wrapper and
//! providers: cancellation (the JS `AbortSignal`) and the diagnostic
//! observer (`onRetryAfter`, `onFailure`, `onHttpStatus`,
//! `onTransportError` in `runtime.js` `dispatchIntent`).

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use tm_core::limits::LimitStatus;
use tm_core::limits::failure::{FailureDetail, failure_detail};

use crate::error::ProbeError;

/// A cooperative cancellation flag (`AbortSignal`). Cloning shares it.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Debug, Default)]
struct CancelInner {
    cancelled: AtomicBool,
    reason: Mutex<String>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// `controller.abort(new Error(reason))`; the first reason sticks.
    pub fn cancel(&self, reason: &str) {
        if !self.inner.cancelled.swap(true, Ordering::SeqCst)
            && let Ok(mut r) = self.inner.reason.lock()
        {
            *r = reason.to_string();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    pub fn reason(&self) -> String {
        self.inner.reason.lock().map(|r| r.clone()).unwrap_or_default()
    }

    /// `Err(abortError)` once cancelled: call between steps of a probe.
    pub fn check(&self) -> Result<(), ProbeError> {
        if self.is_cancelled() { Err(ProbeError::aborted(self.reason())) } else { Ok(()) }
    }
}

/// What one dispatch observed, for retry policy and the diagnostic report.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Observations {
    /// The largest server Retry-After seen (`reportedRetryAfterMs`).
    pub retry_after_ms: Option<f64>,
    /// Failures a provider caught and turned into rows (`noteLimitFailure`).
    pub failures: Vec<FailureDetail>,
    /// HTTP error statuses (400–599), in first-seen order.
    pub http_statuses: Vec<u16>,
    /// Transport error codes classified as `network`.
    pub network_codes: Vec<String>,
}

/// Thread-safe collector for [`Observations`].
#[derive(Debug, Default)]
pub struct ProbeObserver {
    inner: Mutex<Observations>,
    seen_http: Mutex<BTreeSet<u16>>,
}

impl ProbeObserver {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// `onRetryAfter`: keep the largest positive value.
    pub fn retry_after(&self, ms: f64) {
        if !ms.is_finite() || ms <= 0.0 {
            return;
        }
        if let Ok(mut o) = self.inner.lock() {
            o.retry_after_ms = Some(o.retry_after_ms.map_or(ms, |prev| prev.max(ms)));
        }
    }

    /// `onHttpStatus`.
    pub fn http_status(&self, status: u16) {
        if !(400..=599).contains(&status) {
            return;
        }
        let fresh = self.seen_http.lock().map(|mut s| s.insert(status)).unwrap_or(false);
        if fresh && let Ok(mut o) = self.inner.lock() {
            o.http_statuses.push(status);
        }
    }

    /// `onTransportError`: only `network` codes are kept.
    pub fn transport_error(&self, error: &ProbeError) {
        let detail = failure_detail(&error.facts(), "", "");
        if detail.kind == "network"
            && let Ok(mut o) = self.inner.lock()
            && !o.network_codes.contains(&detail.code)
        {
            o.network_codes.push(detail.code);
        }
    }

    /// `onFailure` → `noteFailure`: statuses that are not failures
    /// (`ok`, `notConfigured`, `disabled`) are ignored.
    pub fn failure(&self, error: &ProbeError, source: &str, stage: &str) {
        let status =
            if error.status.is_empty() { error.provider_status().as_str().to_string() } else { error.status.clone() };
        if matches!(
            LimitStatus::parse(&status),
            Some(LimitStatus::Ok | LimitStatus::NotConfigured | LimitStatus::Disabled)
        ) {
            return;
        }
        let source = if source.is_empty() { error.source.as_str() } else { source };
        let detail = failure_detail(&error.facts(), source, stage);
        if let Ok(mut o) = self.inner.lock() {
            add_failure_detail(&mut o.failures, detail);
        }
    }

    pub fn snapshot(&self) -> Observations {
        self.inner.lock().map(|o| o.clone()).unwrap_or_default()
    }
}

/// `addFailureDetail`: one entry per cause; the entry naming its source wins.
pub fn add_failure_detail(failures: &mut Vec<FailureDetail>, detail: FailureDetail) {
    let same_cause = |e: &FailureDetail| {
        e.stage == detail.stage && e.kind == detail.kind && e.http_status == detail.http_status && e.code == detail.code
    };
    let mergeable = |e: &FailureDetail| {
        same_cause(e) && (e.source.is_empty() || detail.source.is_empty() || e.source == detail.source)
    };
    if let Some(index) = failures.iter().position(mergeable) {
        if failures[index].source.is_empty() && !detail.source.is_empty() {
            failures[index] = detail;
        }
        return;
    }
    failures.push(detail);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancel_token_is_shared() {
        let a = CancelToken::new();
        let b = a.clone();
        a.cancel("superseded");
        a.cancel("other");
        assert!(b.is_cancelled());
        assert_eq!(b.reason(), "superseded");
        assert!(b.check().unwrap_err().is_abort());
    }

    #[test]
    fn observer_merges_causes() {
        let o = ProbeObserver::new();
        o.retry_after(1000.0);
        o.retry_after(500.0);
        o.http_status(429);
        o.http_status(429);
        o.http_status(200);
        let e = ProbeError::unavailable("x").with_http_status(503);
        o.failure(&e, "", "");
        o.failure(&e, "oauth", "");
        o.failure(&ProbeError::not_configured("no key"), "", "");
        o.transport_error(&ProbeError::unavailable("x").with_code("ECONNRESET"));
        let s = o.snapshot();
        assert_eq!(s.retry_after_ms, Some(1000.0));
        assert_eq!(s.http_statuses, vec![429]);
        assert_eq!(s.failures.len(), 1);
        assert_eq!(s.failures[0].source, "oauth");
        assert_eq!(s.network_codes, vec!["ECONNRESET".to_string()]);
    }
}
