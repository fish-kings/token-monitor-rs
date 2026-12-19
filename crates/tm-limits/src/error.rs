//! Probe errors: the Rust side of the JS errors providers throw
//! (`errorWithStatus`, `requestTimeoutError`, `ProbeTimeoutError`, transport
//! errors) and `providerStatusFromError` (`limits/providerHelpers.js`).
//!
//! An error carries a provider status, an optional machine code, HTTP status
//! and step (`limitStage`), plus a free-text message. Only the enum-like
//! fields ever reach the diagnostic report (via
//! [`tm_core::limits::failure::failure_detail`]); the message is for logs and
//! must never contain a credential.

use std::fmt;

use tm_core::limits::LimitStatus;
use tm_core::limits::failure::FailureFacts;

/// `ProbeTimeoutError.code`.
pub const PROBE_TIMEOUT: &str = "PROBE_TIMEOUT";
/// `requestTimeoutError().code`.
pub const REQUEST_TIMEOUT: &str = "REQUEST_TIMEOUT";
/// `abortError().code`.
pub const ABORT_ERR: &str = "ABORT_ERR";
/// A Cloudflare managed challenge on a web-session provider.
pub const SOURCE_CHALLENGE: &str = "CLAUDE_WEB_SOURCE_CHALLENGE";

/// A failed probe step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProbeError {
    /// Provider status (`ok` is never used), or the runtime-only `timeout`.
    /// Empty means "unspecified" (read as `unavailable`).
    pub status: String,
    /// Machine code (`ENOENT`, `ECONNRESET`, `REQUEST_TIMEOUT`, …).
    pub code: String,
    pub http_status: Option<u16>,
    /// `limitStage`: the step the error belongs to (`oauth-usage`, …).
    pub stage: String,
    /// The read lane (`oauth`, `cli`, `web`, …) when the provider knows it.
    pub source: String,
    /// Free text for logs. Never a secret.
    pub message: String,
    /// The response body could not be parsed.
    pub parse_error: bool,
    /// A server-supplied Retry-After the provider surfaced on the error.
    pub retry_after_ms: Option<f64>,
    pub cause: Option<Box<ProbeError>>,
}

impl ProbeError {
    /// `errorWithStatus(status, message)`.
    pub fn new(status: LimitStatus, message: impl Into<String>) -> Self {
        ProbeError { status: status.as_str().into(), message: message.into(), ..Default::default() }
    }

    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::new(LimitStatus::Unavailable, message)
    }

    pub fn unauthorized(message: impl Into<String>) -> Self {
        Self::new(LimitStatus::Unauthorized, message)
    }

    pub fn not_configured(message: impl Into<String>) -> Self {
        Self::new(LimitStatus::NotConfigured, message)
    }

    /// `requestTimeoutError`: still `unavailable` to the runtime; the code
    /// only lets the report tell a timeout from an outage.
    pub fn request_timeout(message: impl Into<String>) -> Self {
        ProbeError { code: REQUEST_TIMEOUT.into(), ..Self::unavailable(message) }
    }

    /// `ProbeTimeoutError`: the runtime's own deadline.
    pub fn probe_timeout(deadline_ms: u64) -> Self {
        ProbeError {
            status: "timeout".into(),
            code: PROBE_TIMEOUT.into(),
            message: format!("Provider probe exceeded its {deadline_ms}ms deadline"),
            ..Default::default()
        }
    }

    /// `abortError`: the dispatch was superseded or the runtime stopped.
    pub fn aborted(reason: impl Into<String>) -> Self {
        ProbeError { code: ABORT_ERR.into(), message: reason.into(), ..Default::default() }
    }

    /// A malformed/unexpected response body.
    pub fn parse(message: impl Into<String>) -> Self {
        ProbeError { parse_error: true, ..Self::unavailable(message) }
    }

    pub fn with_code(mut self, code: impl Into<String>) -> Self {
        self.code = code.into();
        self
    }

    pub fn with_http_status(mut self, status: u16) -> Self {
        self.http_status = Some(status);
        self
    }

    pub fn with_stage(mut self, stage: impl Into<String>) -> Self {
        self.stage = stage.into();
        self
    }

    pub fn with_source(mut self, source: impl Into<String>) -> Self {
        self.source = source.into();
        self
    }

    pub fn with_cause(mut self, cause: ProbeError) -> Self {
        self.cause = Some(Box::new(cause));
        self
    }

    pub fn is_abort(&self) -> bool {
        self.code == ABORT_ERR
    }

    /// `providerStatusFromError`: the status a failed fetch publishes.
    pub fn provider_status(&self) -> LimitStatus {
        match LimitStatus::parse(&self.status) {
            Some(LimitStatus::Ok) | None => {
                if self.code == "ENOENT" {
                    LimitStatus::NotConfigured
                } else {
                    LimitStatus::Unavailable
                }
            }
            Some(status) => status,
        }
    }

    /// The runtime's attempt status for a thrown error: the error's own
    /// status, `timeout` for the probe deadline, else `unavailable`.
    pub fn attempt_status(&self) -> String {
        if !self.status.is_empty() {
            self.status.clone()
        } else if self.code == PROBE_TIMEOUT {
            "timeout".into()
        } else {
            "unavailable".into()
        }
    }

    /// The facts the redacted failure classifier reads.
    pub fn facts(&self) -> FailureFacts {
        FailureFacts {
            code: self.code.clone(),
            http_status: self.http_status,
            stage: self.stage.clone(),
            status: self.status.clone(),
            parse_error: self.parse_error,
            message: self.message.clone(),
            cause: self.cause.as_ref().map(|c| Box::new(c.facts())),
        }
    }
}

impl fmt::Display for ProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let status = if self.status.is_empty() { "unavailable" } else { &self.status };
        write!(f, "{status}")?;
        if !self.code.is_empty() {
            write!(f, " [{}]", self.code)?;
        }
        if let Some(http) = self.http_status {
            write!(f, " (HTTP {http})")?;
        }
        if !self.message.is_empty() {
            write!(f, ": {}", self.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for ProbeError {}

/// `statusForHttp`: an HTTP status in the provider status vocabulary.
pub fn status_for_http(code: u16) -> LimitStatus {
    match code {
        401 | 403 => LimitStatus::Unauthorized,
        429 => LimitStatus::SourceRateLimited,
        _ => LimitStatus::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_status_follows_upstream() {
        assert_eq!(ProbeError::unauthorized("x").provider_status(), LimitStatus::Unauthorized);
        assert_eq!(ProbeError::default().with_code("ENOENT").provider_status(), LimitStatus::NotConfigured);
        assert_eq!(ProbeError::probe_timeout(5).provider_status(), LimitStatus::Unavailable);
        assert_eq!(ProbeError::probe_timeout(5).attempt_status(), "timeout");
        assert_eq!(ProbeError::default().attempt_status(), "unavailable");
        assert_eq!(status_for_http(403), LimitStatus::Unauthorized);
        assert_eq!(status_for_http(429), LimitStatus::SourceRateLimited);
        assert_eq!(status_for_http(500), LimitStatus::Unavailable);
    }

    #[test]
    fn facts_never_need_the_message() {
        let e = ProbeError::unavailable("https://example.test returned 503").with_http_status(503).with_stage("usage");
        let d = tm_core::limits::failure::failure_detail(&e.facts(), "oauth", "");
        assert_eq!((d.kind.as_str(), d.http_status, d.stage.as_str()), ("http", Some(503), "usage"));
    }
}
