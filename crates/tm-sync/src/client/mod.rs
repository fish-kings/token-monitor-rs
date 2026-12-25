//! The desktop Hub client: uploads, the stats stream and scheduling.
//!
//! HTTP goes through `tm_limits::http` (blocking reqwest, rustls): direct to a
//! Hub on the user's own network, else by upstream's proxy policy ([`route`]).
//! The SSE stream uses the async client on a private current-thread runtime so
//! the 90 s activity timeout can bound every read.

// `tm_limits::ProbeError` is the shared transport error (same allowance as tm-limits).
#![allow(clippy::result_large_err)]

pub mod build_status;
pub mod content_credentials;
pub mod content_runtime;
pub mod fixed_ranges;
pub mod project_pages;
pub mod route;
pub mod scheduler;
pub mod stream;
pub mod subscriptions;
pub mod title_negotiator;
pub mod uploader;

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tm_limits::error::ProbeError;
use tm_limits::http::{Request, Response, Transport};

/// Where to sync: the Hub base URL and its shared secret.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct HubEndpoint {
    /// Base URL without a trailing slash (`https://hub.example:8787`).
    pub url: String,
    /// The shared secret (sent as `Authorization: Bearer …`).
    pub secret: Option<String>,
}

impl std::fmt::Debug for HubEndpoint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the secret.
        f.debug_struct("HubEndpoint")
            .field("url", &self.url)
            .field("secret", &self.secret.as_ref().map(|_| "***"))
            .finish()
    }
}

impl HubEndpoint {
    pub fn new(url: &str, secret: Option<&str>) -> Self {
        HubEndpoint {
            url: url.trim().trim_end_matches('/').to_string(),
            secret: secret.map(str::trim).filter(|s| !s.is_empty()).map(String::from),
        }
    }

    pub fn is_configured(&self) -> bool {
        !self.url.is_empty()
    }

    /// `${hubUrl}${path}`.
    pub fn endpoint(&self, path: &str) -> String {
        format!("{}{}", self.url, path)
    }

    /// `authorization: Bearer <secret>` when a secret is set.
    pub fn auth_headers(&self) -> Vec<(String, String)> {
        self.secret.iter().map(|s| ("authorization".to_string(), format!("Bearer {s}"))).collect()
    }
}

/// A shared HTTP transport (the real client or a test fixture).
pub type SharedTransport = Arc<dyn Transport>;

/// The default transport: local Hubs direct, others by the process env's proxy.
pub fn default_transport() -> SharedTransport {
    let env: tm_limits::Env = std::env::vars().collect();
    Arc::new(route::HubTransport::for_env(&env))
}

/// One request through `transport` with `timeout_ms`.
pub fn send(transport: &dyn Transport, request: Request, timeout_ms: u64) -> Result<Response, ProbeError> {
    transport.execute(&request, Duration::from_millis(timeout_ms))
}

/// `hubBase`: a Hub URL as origin + path without a trailing slash, the same
/// for every spelling of one address.
pub fn hub_base(value: &str) -> String {
    let text = value.trim();
    match reqwest::Url::parse(text) {
        Ok(url) => {
            let path = url.path();
            format!("{}{}", url.origin().ascii_serialization(), path.strip_suffix('/').unwrap_or(path))
        }
        Err(_) => text.strip_suffix('/').unwrap_or(text).to_string(),
    }
}

/// `encodeURIComponent`.
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Request timeout for a device removal.
pub const DELETE_DEVICE_TIMEOUT_MS: u64 = 10_000;

/// `deleteDeviceFromHub(deviceId)`: `DELETE /api/devices/:id` with the shared
/// secret. A 404 (already gone) counts as success.
pub fn delete_device(transport: &dyn Transport, endpoint: &HubEndpoint, device_id: &str) -> anyhow::Result<()> {
    if !endpoint.is_configured() {
        return Ok(());
    }
    let mut request = Request::get(endpoint.endpoint(&format!("/api/devices/{}", encode_uri_component(device_id))));
    request.method = reqwest::Method::DELETE;
    request.timeout_ms = DELETE_DEVICE_TIMEOUT_MS;
    for (name, value) in endpoint.auth_headers() {
        request = request.header(name, value);
    }
    let response = send(transport, request, DELETE_DEVICE_TIMEOUT_MS).map_err(|e| anyhow::anyhow!("{e}"))?;
    if !response.ok() && response.status != 404 {
        anyhow::bail!("DELETE {}", response.status);
    }
    Ok(())
}

/// Request timeout for a full stats read.
pub const FETCH_STATS_TIMEOUT_MS: u64 = 15_000;

/// `fetchStats()` in client mode: a full `GET /api/stats`.
pub fn fetch_stats(transport: &dyn Transport, endpoint: &HubEndpoint) -> anyhow::Result<Value> {
    let mut request = Request::get(endpoint.endpoint("/api/stats"));
    for (name, value) in endpoint.auth_headers() {
        request = request.header(name, value);
    }
    let response = send(transport, request, FETCH_STATS_TIMEOUT_MS).map_err(|e| anyhow::anyhow!("{e}"))?;
    if !response.ok() {
        anyhow::bail!("Hub {}", response.status);
    }
    json_body(&response).ok_or_else(|| anyhow::anyhow!("Hub answered without JSON"))
}

/// `response.json()` or `None`.
pub fn json_body(response: &Response) -> Option<Value> {
    serde_json::from_slice(&response.body).ok()
}
