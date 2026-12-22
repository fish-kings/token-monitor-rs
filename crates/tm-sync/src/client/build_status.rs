//! Hub build probe and stream-failure classification.
//!
//! Ports upstream `src/electron/hubBuildStatus.js` (`probeHubBuild`,
//! `healthRuntime`) and `src/electron/syncConnection.js`
//! (`classifyStreamFailure`).

use serde_json::Value;
use tm_limits::http::{Request, Transport};

use super::{HubEndpoint, json_body, send};
use crate::build_info::{BuildStatus, compare_hub_build, normalize_runtime};

/// `probeHubBuild` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubBuildProbe {
    /// `notConfigured`, `unavailable`, or a [`BuildStatus`] string.
    pub status: String,
    pub runtime: String,
    /// `app` / `standalone` for a Node hub that reports it.
    pub deployment: Option<String>,
    pub hub_url: String,
}

/// `healthRuntime`.
pub fn health_runtime(payload: &Value) -> &'static str {
    let runtime = payload
        .get("hubBuild")
        .and_then(|b| b.get("runtime"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| payload.get("runtime").and_then(Value::as_str))
        .unwrap_or("");
    normalize_runtime(runtime)
}

/// `probeHubBuild(hubUrl, {timeoutMs})`: `GET /api/health` (unauthenticated).
pub fn probe_hub_build(transport: &dyn Transport, hub_url: &str, timeout_ms: u64) -> HubBuildProbe {
    let base = HubEndpoint::new(hub_url, None).url;
    let probe = |status: &str, runtime: &str, deployment: Option<String>| HubBuildProbe {
        status: status.into(),
        runtime: runtime.into(),
        deployment,
        hub_url: base.clone(),
    };
    if base.is_empty() {
        return probe("notConfigured", "", None);
    }
    let Ok(response) = send(transport, Request::get(format!("{base}/api/health")), timeout_ms.max(250)) else {
        return probe("unavailable", "", None);
    };
    let Some(payload) = response.ok().then(|| json_body(&response)).flatten() else {
        return probe("unavailable", "", None);
    };
    if payload.get("role").and_then(Value::as_str) != Some("hub") {
        return probe("unavailable", "", None);
    }
    let (status, compared_runtime) = compare_hub_build(payload.get("hubBuild"), None);
    let runtime = if status == BuildStatus::Legacy { health_runtime(&payload) } else { compared_runtime };
    let deployment = payload
        .get("deployment")
        .and_then(Value::as_str)
        .filter(|d| runtime == "node-hub" && (*d == "app" || *d == "standalone"))
        .map(String::from);
    probe(status.as_str(), runtime, deployment)
}

/// `classifyStreamFailure` result: a stable reason code and optional detail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamFailure {
    pub reason: &'static str,
    pub detail: Option<String>,
}

/// What went wrong with the stream (`{status, errorCode, message, eof}`).
#[derive(Debug, Clone, Default)]
pub struct FailureInput<'a> {
    pub status: Option<u16>,
    pub error_code: Option<&'a str>,
    pub message: Option<&'a str>,
    pub eof: bool,
}

/// `classifyStreamFailure`.
pub fn classify_stream_failure(input: &FailureInput<'_>) -> StreamFailure {
    if input.eof {
        return StreamFailure { reason: "disconnected", detail: None };
    }
    if let Some(code) = input.error_code.filter(|c| !c.is_empty()) {
        let reason = match code {
            "ECONNREFUSED" => Some("refused"),
            "ETIMEDOUT" => Some("timeout"),
            "ENOTFOUND" | "EAI_AGAIN" => Some("dns"),
            "EHOSTUNREACH" | "ENETUNREACH" => Some("unreachable"),
            _ => None,
        };
        return match reason {
            Some(reason) => StreamFailure { reason, detail: None },
            None => StreamFailure { reason: "network", detail: Some(code.to_string()) },
        };
    }
    if let Some(status) = input.status {
        if status == 401 || status == 403 {
            return StreamFailure { reason: "unauthorized", detail: None };
        }
        return StreamFailure { reason: "server_error", detail: Some(status.to_string()) };
    }
    StreamFailure { reason: "network", detail: input.message.map(String::from) }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tm_limits::http::FixtureTransport;

    use super::*;
    use crate::build_info::current_hub_build;

    #[test]
    fn classifies_failures() {
        let c = |i: FailureInput<'_>| classify_stream_failure(&i);
        assert_eq!(c(FailureInput { eof: true, ..Default::default() }).reason, "disconnected");
        assert_eq!(c(FailureInput { error_code: Some("ECONNREFUSED"), ..Default::default() }).reason, "refused");
        assert_eq!(c(FailureInput { error_code: Some("EAI_AGAIN"), ..Default::default() }).reason, "dns");
        let other = c(FailureInput { error_code: Some("EPIPE"), ..Default::default() });
        assert_eq!((other.reason, other.detail.as_deref()), ("network", Some("EPIPE")));
        assert_eq!(c(FailureInput { status: Some(403), ..Default::default() }).reason, "unauthorized");
        let server = c(FailureInput { status: Some(502), ..Default::default() });
        assert_eq!((server.reason, server.detail.as_deref()), ("server_error", Some("502")));
        assert_eq!(c(FailureInput { message: Some("boom"), ..Default::default() }).detail.as_deref(), Some("boom"));
    }

    #[test]
    fn probes_health() {
        let t = FixtureTransport::new();
        let build = current_hub_build("node-hub").expect("build");
        t.respond_json(
            "http://hub.test/api/health",
            200,
            &json!({ "role": "hub", "hubBuild": build, "deployment": "app" }),
        );
        let p = probe_hub_build(t.as_ref(), "http://hub.test/", 5000);
        assert_eq!(
            (p.status.as_str(), p.runtime.as_str(), p.deployment.as_deref()),
            ("current", "node-hub", Some("app"))
        );
        assert_eq!(p.hub_url, "http://hub.test");
        t.respond_json("http://legacy.test/api/health", 200, &json!({ "role": "hub", "runtime": "worker" }));
        let legacy = probe_hub_build(t.as_ref(), "http://legacy.test", 5000);
        assert_eq!((legacy.status.as_str(), legacy.runtime.as_str()), ("legacy", "cloudflare-worker"));
        t.respond_json("http://other.test/api/health", 200, &json!({ "role": "agent" }));
        assert_eq!(probe_hub_build(t.as_ref(), "http://other.test", 5000).status, "unavailable");
        assert_eq!(probe_hub_build(t.as_ref(), "http://down.test", 5000).status, "unavailable");
        assert_eq!(probe_hub_build(t.as_ref(), " ", 5000).status, "notConfigured");
    }
}
