//! Session-title negotiation for headless senders.
//!
//! Ports upstream `syncContent.js` `createSessionTitleSyncNegotiator`: one
//! negotiator per agent, keyed by destination, credentials, device and local
//! consent. Text is never sent to a legacy or failed capability probe; local
//! ON re-probes every `refresh_ms`, an acknowledged local OFF is cached.

use std::collections::HashMap;

use serde_json::{Value, json};
use tm_limits::http::Transport;

use super::fixed_ranges::request;
use super::{json_body, send};
use crate::fixed_range_pages::encode_query;

/// `negotiate()` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TitleSync {
    pub sync_session_titles: bool,
    pub session_title_sync_generation: Option<i64>,
}

struct Cached {
    enabled: bool,
    result: TitleSync,
    expires_at: i64,
}

/// `createSessionTitleSyncNegotiator({fetchFn, now, refreshMs, timeoutMs})`.
pub struct SessionTitleSyncNegotiator {
    refresh_ms: i64,
    timeout_ms: u64,
    cache: HashMap<String, Cached>,
    destination_key: Option<String>,
    consent: Option<bool>,
}

impl Default for SessionTitleSyncNegotiator {
    fn default() -> Self {
        Self::new(60_000, 5_000)
    }
}

impl SessionTitleSyncNegotiator {
    pub fn new(refresh_ms: i64, timeout_ms: u64) -> Self {
        SessionTitleSyncNegotiator {
            refresh_ms,
            timeout_ms,
            cache: HashMap::new(),
            destination_key: None,
            consent: None,
        }
    }

    /// `invalidate()`.
    pub fn invalidate(&mut self) {
        self.cache.clear();
        self.destination_key = None;
    }

    /// `negotiate({hubUrl, headers, deviceId, enabled})`.
    pub fn negotiate(
        &mut self,
        transport: &dyn Transport,
        hub_url: &str,
        headers: &[(String, String)],
        device_id: &str,
        enabled: bool,
        now_ms: i64,
    ) -> TitleSync {
        let key = serde_json::to_string(&json!([hub_url, headers, device_id])).unwrap_or_default();
        if self.destination_key.as_deref() != Some(key.as_str()) || self.consent != Some(enabled) {
            self.cache.clear();
            self.destination_key = Some(key.clone());
            self.consent = Some(enabled);
        }
        if let Some(c) = self.cache.get(&key).filter(|c| c.enabled == enabled && now_ms < c.expires_at) {
            return c.result;
        }
        self.cache.remove(&key);
        let mut result = TitleSync::default();
        let mut acknowledged = false;
        let base = hub_url.trim_end_matches('/');
        let capability = send(
            transport,
            request(reqwest::Method::GET, &format!("{base}/api/sync/content"), headers, None),
            self.timeout_ms,
        )
        .ok()
        .filter(|r| r.ok())
        .and_then(|r| json_body(&r));
        if let Some(cap) = capability.filter(|c| {
            c.get("ok") == Some(&Value::Bool(true))
                && c.get("version") == Some(&json!(1))
                && c.get("sharedSettings") == Some(&Value::Bool(true))
                && c.get("sessionTitles").and_then(|t| t.get("enabled")).is_some_and(Value::is_boolean)
        }) {
            let desired = enabled && cap["sessionTitles"]["enabled"] == json!(true);
            let mut h = headers.to_vec();
            h.push(("content-type".into(), "application/json".into()));
            let url = format!("{base}/api/sync/titles/{}", encode_query(device_id));
            let body = serde_json::to_string(&json!({ "enabled": desired })).unwrap_or_default();
            let policy = send(transport, request(reqwest::Method::PUT, &url, &h, Some(body)), self.timeout_ms)
                .ok()
                .filter(|r| r.ok())
                .and_then(|r| json_body(&r));
            if let Some(p) = policy {
                let generation = p.get("generation").and_then(Value::as_i64).filter(|g| *g > 0);
                acknowledged = p.get("ok") == Some(&Value::Bool(true))
                    && p.get("enabled") == Some(&json!(desired))
                    && generation.is_some();
                if desired && acknowledged {
                    result = TitleSync { sync_session_titles: true, session_title_sync_generation: generation };
                }
            }
        }
        if acknowledged {
            let expires_at = if enabled { now_ms + self.refresh_ms } else { i64::MAX };
            self.cache.insert(key, Cached { enabled, result, expires_at });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use tm_limits::http::FixtureTransport;

    use super::*;

    #[test]
    fn negotiates_titles_and_caches_acknowledged_answers() {
        let t = FixtureTransport::new();
        t.respond_json(
            "http://hub/api/sync/content",
            200,
            &json!({ "ok": true, "version": 1, "sharedSettings": true, "sessionTitles": { "enabled": true } }),
        );
        t.respond_json(
            "http://hub/api/sync/titles/dev%201",
            200,
            &json!({ "ok": true, "enabled": true, "generation": 4 }),
        );
        let mut n = SessionTitleSyncNegotiator::default();
        let on = n.negotiate(t.as_ref(), "http://hub", &[], "dev 1", true, 0);
        assert_eq!(on, TitleSync { sync_session_titles: true, session_title_sync_generation: Some(4) });
        let before = t.requests.lock().expect("lock").len();
        n.negotiate(t.as_ref(), "http://hub", &[], "dev 1", true, 1_000);
        assert_eq!(t.requests.lock().expect("lock").len(), before, "cached within refresh");
        n.negotiate(t.as_ref(), "http://hub", &[], "dev 1", true, 61_000);
        assert!(t.requests.lock().expect("lock").len() > before, "re-probes after refresh");

        let legacy = FixtureTransport::new();
        legacy.respond_json("http://old/api/sync/content", 404, &json!({}));
        assert_eq!(n.negotiate(legacy.as_ref(), "http://old", &[], "d", true, 0), TitleSync::default());
        assert_eq!(legacy.requests.lock().expect("lock").len(), 1, "no title PUT to a legacy hub");
    }
}
