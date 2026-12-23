//! The shared subscription list over a remote Hub — port of upstream
//! `src/electron/subscriptions/hub.mts` (`createSubscriptionHub`,
//! `hubDocument`). Reads `GET /api/subscriptions`; writes only through
//! `PUT /api/v2/subscriptions` (never v1, which strips plan history).

use serde_json::{Value, json};
use tm_limits::http::{Request, Transport};

use super::{HubEndpoint, json_body, send};

/// `AbortSignal.timeout(15_000)`
pub const SUBSCRIPTION_REQUEST_TIMEOUT_MS: u64 = 15_000;

/// A Hub subscription document (`{ updatedAt, subscriptions }`).
#[derive(Debug, Clone, PartialEq)]
pub struct HubDocument {
    pub updated_at: String,
    pub subscriptions: Vec<Value>,
}

/// Why a Hub write failed (`error.code`).
#[derive(Debug, Clone, PartialEq)]
pub enum HubWriteError {
    /// 409: the stored list moved on; carries the Hub's current document.
    Stale(Option<Value>),
    /// 404: a Hub without the v2 endpoint.
    Outdated,
    /// Any other HTTP refusal.
    Rejected(u16),
    /// A success status without a valid document.
    WriteFailed,
    /// Network failure / not configured.
    Unreachable(String),
}

impl HubWriteError {
    pub fn code(&self) -> &'static str {
        match self {
            HubWriteError::Stale(_) => "stale_write",
            HubWriteError::Outdated => "hub_outdated",
            HubWriteError::Rejected(_) => "rejected",
            HubWriteError::WriteFailed => "write_failed",
            HubWriteError::Unreachable(_) => "unreachable",
        }
    }
}

/// `hubDocument(value, initial)`: only the initial GET may return an
/// unwritten document with no revision.
pub fn hub_document(value: &Value, initial: bool) -> Option<HubDocument> {
    let updated_at = value.get("updatedAt")?.as_str()?.to_string();
    let list = value.get("subscriptions")?.as_array()?;
    if !list.iter().all(|r| r.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty())) {
        return None;
    }
    if updated_at.is_empty() && !(initial && list.is_empty()) {
        return None;
    }
    Some(HubDocument { updated_at, subscriptions: list.clone() })
}

fn request(endpoint: &HubEndpoint, mut request: Request) -> Request {
    request.timeout_ms = SUBSCRIPTION_REQUEST_TIMEOUT_MS;
    for (name, value) in endpoint.auth_headers() {
        request = request.header(name, value);
    }
    request
}

/// `read()` against a remote Hub.
pub fn read_subscriptions(transport: &dyn Transport, endpoint: &HubEndpoint) -> Result<HubDocument, String> {
    if !endpoint.is_configured() {
        return Err("hub not configured".into());
    }
    let req = request(endpoint, Request::get(endpoint.endpoint("/api/subscriptions")));
    let response = send(transport, req, SUBSCRIPTION_REQUEST_TIMEOUT_MS).map_err(|e| e.to_string())?;
    if !response.ok() {
        return Err(format!("Hub {}", response.status));
    }
    json_body(&response).and_then(|v| hub_document(&v, true)).ok_or_else(|| "Invalid Hub subscription list".to_string())
}

/// `write(list, baseUpdatedAt)` against a remote Hub.
pub fn write_subscriptions(
    transport: &dyn Transport,
    endpoint: &HubEndpoint,
    list: &[Value],
    base_updated_at: &str,
) -> Result<HubDocument, HubWriteError> {
    if !endpoint.is_configured() {
        return Err(HubWriteError::Unreachable("hub not configured".into()));
    }
    let mut req = Request::post(endpoint.endpoint("/api/v2/subscriptions"))
        .json_body(&json!({ "subscriptions": list, "baseUpdatedAt": base_updated_at }));
    req.method = reqwest::Method::PUT;
    let req = request(endpoint, req);
    let response =
        send(transport, req, SUBSCRIPTION_REQUEST_TIMEOUT_MS).map_err(|e| HubWriteError::Unreachable(e.to_string()))?;
    match response.status {
        404 => Err(HubWriteError::Outdated),
        409 => Err(HubWriteError::Stale(json_body(&response))),
        _ if !response.ok() => Err(HubWriteError::Rejected(response.status)),
        _ => json_body(&response).and_then(|v| hub_document(&v, false)).ok_or(HubWriteError::WriteFailed),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hub_documents_need_a_revision_except_the_first_read() {
        assert!(hub_document(&json!({"updatedAt": "", "subscriptions": []}), true).is_some());
        assert!(hub_document(&json!({"updatedAt": "", "subscriptions": []}), false).is_none());
        assert!(hub_document(&json!({"updatedAt": "", "subscriptions": [{"id": "a"}]}), true).is_none());
        assert!(hub_document(&json!({"updatedAt": "t", "subscriptions": [{"id": ""}]}), false).is_none());
        assert_eq!(
            hub_document(&json!({"updatedAt": "t", "subscriptions": [{"id": "a"}]}), false).unwrap().updated_at,
            "t"
        );
    }
}
