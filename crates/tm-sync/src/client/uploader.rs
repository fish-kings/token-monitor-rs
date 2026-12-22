//! Device record uploads to `POST /api/ingest` (and `/api/ingest/delta`).
//!
//! Ports upstream `syncPayload.js` `postSyncPayload` and
//! `createSyncPayloadUploader`: one acknowledged wire baseline per
//! destination, JSON-Patch deltas when the Hub negotiated them
//! (`ack.upload = {version: 1, revision}`), one full snapshot to recover from
//! 400/404/405/409/413, the legacy 1 MiB retry after a 413, and History
//! omission while an acknowledged History is younger than 15 minutes.
//!
//! Not ported here (later work, needs the fixed-range/project-page clients):
//! fixed-range side uploads (`ack.fixedRanges`), all-time project pages
//! (`ack.allTimeProjectPages`) and the compact-calendar ingest. This client
//! therefore never sends `x-token-monitor-fixed-ranges`, so hubs do not ask
//! for them.

use serde_json::{Value, json};
use tm_limits::error::ProbeError;
use tm_limits::http::{Redirect, Request, Response, Transport};

use super::{HubEndpoint, json_body, send};
use crate::delta::{UPLOAD_HEADER, UPLOAD_VERSION, js_string, stats_patch, truthy};
use crate::payload::{
    HISTORY_RECONCILE_MS, PayloadOptions, SerializedPayload, history_for_upload, history_key, legacy_retry_options,
    serialize_sync_payload,
};
use crate::protocol::{HUB_RESPONSE_HEADER, HUB_RESPONSE_MINIMAL};

/// Per-request upload timeout (`AbortSignal.timeout(15_000)`).
pub const UPLOAD_TIMEOUT_MS: u64 = 15_000;
/// Delta answers that need exactly one current full snapshot.
const DELTA_RECOVERY_STATUSES: [u16; 5] = [400, 404, 405, 409, 413];

/// What one upload did.
#[derive(Debug, Clone)]
pub struct UploadOutcome {
    pub response: Response,
    /// The payload that was sent (after any 413 retry).
    pub payload: Value,
    pub retried: bool,
    /// The request went to `/api/ingest/delta`.
    pub delta: bool,
}

/// Upload options (`postSyncPayload` options).
#[derive(Debug, Clone, Default)]
pub struct UploadOptions {
    pub sync_session_titles: bool,
    pub session_title_sync_generation: Option<i64>,
    pub paged_sessions: bool,
}

fn device_id(summary: &Value) -> String {
    summary.get("deviceId").filter(|v| truthy(v)).or_else(|| summary.get("id")).map(js_string).unwrap_or_default()
}

/// `createSyncPayloadUploader`: keeps the acknowledged baseline between
/// uploads. Callers serialize uploads (the scheduler does).
#[derive(Debug, Default)]
pub struct SyncUploader {
    identity: Option<(String, String, Option<String>)>,
    acknowledged: Option<(String, i64)>,
    delta_baseline: Option<(String, Value)>,
    generation: u64,
}

impl SyncUploader {
    pub fn new() -> Self {
        Self::default()
    }

    /// `upload.resetHistory({preserveDelta})`.
    pub fn reset_history(&mut self, preserve_delta: bool) {
        self.acknowledged = None;
        if !preserve_delta {
            self.delta_baseline = None;
        }
        self.generation += 1;
    }

    /// Whether the next upload can be a delta.
    pub fn has_delta_baseline(&self) -> bool {
        self.delta_baseline.is_some()
    }

    fn headers(endpoint: &HubEndpoint) -> Vec<(String, String)> {
        let mut h = vec![
            ("content-type".to_string(), "application/json".to_string()),
            (HUB_RESPONSE_HEADER.to_string(), HUB_RESPONSE_MINIMAL.to_string()),
            (UPLOAD_HEADER.to_string(), UPLOAD_VERSION.to_string()),
        ];
        h.extend(endpoint.auth_headers());
        h
    }

    fn post(
        transport: &dyn Transport,
        url: &str,
        headers: &[(String, String)],
        body: &str,
    ) -> Result<Response, ProbeError> {
        let mut request = Request::post(url).redirect(Redirect::Error).body(body.as_bytes().to_vec());
        for (k, v) in headers {
            request = request.header(k.clone(), v.clone());
        }
        send(transport, request, UPLOAD_TIMEOUT_MS)
    }

    /// `send` inside the uploader: a delta when it is smaller, else the full body.
    fn send_body(
        &mut self,
        transport: &dyn Transport,
        url: &str,
        headers: &[(String, String)],
        serialized: &SerializedPayload,
        id: &str,
    ) -> Result<(Response, bool), ProbeError> {
        if let Some((revision, baseline)) = &self.delta_baseline {
            let body = serde_json::to_string(
                &json!({ "deviceId": id, "baseRevision": revision, "patch": stats_patch(baseline, &serialized.payload) }),
            )
            .unwrap_or_default();
            if body.len() < serialized.body.len() {
                let response = Self::post(transport, &format!("{url}/delta"), headers, &body)?;
                if !DELTA_RECOVERY_STATUSES.contains(&response.status) {
                    return Ok((response, true));
                }
                // A lost ACK, evicted baseline or downgraded Hub needs one full snapshot.
                self.delta_baseline = None;
            }
        }
        Ok((Self::post(transport, url, headers, &serialized.body)?, false))
    }

    /// Upload `summary` (the device record) to `endpoint`'s `/api/ingest`.
    pub fn upload(
        &mut self,
        transport: &dyn Transport,
        endpoint: &HubEndpoint,
        summary: &Value,
        options: &UploadOptions,
        logger: &dyn Fn(&str),
        now_ms: i64,
    ) -> Result<UploadOutcome, ProbeError> {
        let url = endpoint.endpoint("/api/ingest");
        let id = device_id(summary);
        let binding = (url.clone(), id.clone(), endpoint.secret.clone());
        if self.identity.as_ref() != Some(&binding) {
            self.reset_history(false);
            self.identity = Some(binding);
        }
        self.generation += 1;
        let generation = self.generation;
        let baseline_key = self
            .acknowledged
            .as_ref()
            .filter(|(_, at)| now_ms >= *at && now_ms - at < HISTORY_RECONCILE_MS)
            .map(|(k, _)| k.clone());
        let mut payload_options = PayloadOptions {
            sync_session_titles: options.sync_session_titles,
            session_title_sync_generation: options.session_title_sync_generation,
            paged_sessions: options.paged_sessions,
            ..Default::default()
        };
        // `postSyncPayload`: omit an already acknowledged History (legacy hubs).
        if self.delta_baseline.is_none()
            && let Some(key) = &baseline_key
            && summary.get("history").is_some()
            && &history_key(&history_for_upload(summary)) == key
        {
            payload_options.omit_history = true;
        }
        let headers = Self::headers(endpoint);
        let result = (|| {
            let mut serialized = serialize_sync_payload(summary, &payload_options);
            let (mut response, mut delta) = self.send_body(transport, &url, &headers, &serialized, &id)?;
            let mut retried = false;
            if response.status == 413 {
                let retry = serialize_sync_payload(summary, &legacy_retry_options(&payload_options));
                if retry.body != serialized.body {
                    serialized = retry;
                    logger(
                        "hub rejected the payload; retrying once within the legacy 1 MiB budget without model timing detail, additive History components or all-time projects",
                    );
                    (response, delta) = self.send_body(transport, &url, &headers, &serialized, &id)?;
                    retried = true;
                }
            }
            Ok::<_, ProbeError>((response, serialized, retried, delta))
        })();
        let (response, serialized, retried, delta) = match result {
            Ok(r) => r,
            Err(error) => {
                if generation == self.generation {
                    self.acknowledged = None;
                    self.delta_baseline = None;
                }
                return Err(error);
            }
        };
        // `remember(upload, ack)`.
        let ack = if response.ok() { json_body(&response) } else { None };
        if generation == self.generation {
            let ok = ack.as_ref().is_some_and(|a| a.get("ok") == Some(&Value::Bool(true)))
                && ack.as_ref().and_then(|a| a.get("deviceId")).and_then(Value::as_str) == Some(id.as_str());
            if !ok {
                self.acknowledged = None;
                self.delta_baseline = None;
            } else {
                let upload = ack.as_ref().and_then(|a| a.get("upload"));
                let revision = upload
                    .filter(|u| u.get("version") == Some(&json!(1)))
                    .and_then(|u| u.get("revision"))
                    .and_then(Value::as_str)
                    .filter(|r| !r.is_empty() && r.len() <= 128);
                self.delta_baseline = revision.map(|r| (r.to_string(), serialized.payload.clone()));
                if let Some(history) = serialized.payload.get("history") {
                    self.acknowledged = Some((history_key(history), now_ms));
                }
            }
        }
        Ok(UploadOutcome { response, payload: serialized.payload, retried, delta })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tm_limits::http::FixtureTransport;

    use super::*;
    use crate::delta::apply_stats_patch;

    const HUB: &str = "https://hub.invalid";

    fn ack(revision: &str) -> Value {
        json!({ "ok": true, "deviceId": "test", "upload": { "version": 1, "revision": revision } })
    }

    fn bodies(t: &FixtureTransport) -> Vec<(String, Value)> {
        t.requests
            .lock()
            .expect("lock")
            .iter()
            .map(|r| (r.url.clone(), serde_json::from_slice(r.body.as_deref().unwrap_or(b"null")).expect("json")))
            .collect()
    }

    #[test]
    fn negotiated_deltas_patch_the_acknowledged_body() {
        let t = FixtureTransport::new();
        let endpoint = HubEndpoint::new(HUB, Some("s3cret"));
        t.respond_json(&format!("{HUB}/api/ingest"), 200, &ack("r1"));
        t.respond_json(&format!("{HUB}/api/ingest/delta"), 200, &ack("r2"));
        let mut up = SyncUploader::new();
        let mut summary =
            json!({ "deviceId": "test", "today": { "clients": { "codex": 10 } }, "padding": "x".repeat(1024) });
        let first = up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 0).expect("first");
        assert!(!first.delta);
        assert!(up.has_delta_baseline());
        summary["today"]["clients"]["codex"] = json!(11);
        let second = up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 1).expect("second");
        assert!(second.delta);
        let sent = bodies(&t);
        assert_eq!(sent[1].0, format!("{HUB}/api/ingest/delta"));
        assert_eq!(sent[1].1["baseRevision"], "r1");
        let applied = apply_stats_patch(&sent[0].1, &sent[1].1["patch"]).expect("patch");
        assert_eq!(applied, second.payload);
        let headers = &t.requests.lock().expect("lock")[0].headers;
        assert!(headers.iter().any(|(k, v)| k == "authorization" && v == "Bearer s3cret"));
        assert!(headers.iter().any(|(k, v)| k == UPLOAD_HEADER && v == "1"));
        assert!(headers.iter().any(|(k, v)| k == HUB_RESPONSE_HEADER && v == "minimal"));
        assert!(format!("{endpoint:?}").contains("***") && !format!("{endpoint:?}").contains("s3cret"));
    }

    #[test]
    fn baseline_mismatch_recovers_with_one_full_snapshot() {
        let t = FixtureTransport::new();
        let endpoint = HubEndpoint::new(HUB, None);
        t.respond_json(&format!("{HUB}/api/ingest"), 200, &ack("r1"));
        t.respond_json(&format!("{HUB}/api/ingest/delta"), 409, &json!({ "error": "upload_baseline_mismatch" }));
        let mut up = SyncUploader::new();
        let mut summary = json!({ "deviceId": "test", "today": { "totalTokens": 1 }, "padding": "x".repeat(1024) });
        up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 0).expect("first");
        summary["today"]["totalTokens"] = json!(2);
        let out = up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 1).expect("second");
        assert!(!out.delta);
        let urls: Vec<String> = bodies(&t).into_iter().map(|(u, _)| u).collect();
        assert_eq!(urls, [format!("{HUB}/api/ingest"), format!("{HUB}/api/ingest/delta"), format!("{HUB}/api/ingest")]);
    }

    #[test]
    fn legacy_413_retries_once_within_reduced_budget() {
        let t = FixtureTransport::new();
        let url = format!("{HUB}/api/ingest");
        t.respond(&url, Ok(Response::new(413, Vec::new(), Vec::new())));
        t.respond_json(&url, 200, &json!({ "ok": true, "deviceId": "a" }));
        let logs = std::cell::RefCell::new(Vec::new());
        let summary = json!({ "deviceId": "a", "periodWindows": { "today": { "key": "2026-08-13" } },
            "history": { "daily": [{ "date": "2026-08-13", "tokens": 5, "cacheReadTokens": 5,
                "tokenComponentsAvailable": true, "perClient": {}, "perModel": {} }] },
            "allTime": { "totalTokens": 5, "projects": { "app": { "label": "App", "tokens": 5, "clients": {} } } } });
        let mut up = SyncUploader::new();
        let out = up
            .upload(
                t.as_ref(),
                &HubEndpoint::new(HUB, None),
                &summary,
                &UploadOptions::default(),
                &|m| logs.borrow_mut().push(m.to_string()),
                0,
            )
            .expect("upload");
        assert_eq!(out.response.status, 200);
        assert!(out.retried);
        let sent = bodies(&t);
        assert!(sent[0].1["allTime"].get("projects").is_some());
        assert!(sent[1].1["allTime"].get("projects").is_none());
        assert_eq!(sent[0].1["history"]["daily"][0]["tokenComponentsAvailable"], true);
        assert!(sent[1].1["history"]["daily"][0].get("tokenComponentsAvailable").is_none());
        assert_eq!(out.payload["allTimeProjectsOmitted"], true);
        assert_eq!(logs.borrow().len(), 1);
        assert!(!up.has_delta_baseline());
    }

    #[test]
    fn acknowledged_history_is_omitted_for_legacy_hubs_until_reconcile() {
        let t = Arc::new(FixtureTransport::default());
        let url = format!("{HUB}/api/ingest");
        t.respond_json(&url, 200, &json!({ "ok": true, "deviceId": "a" }));
        let summary = json!({ "deviceId": "a", "history": { "daily": [{ "date": "2026-11-05", "tokens": 10 }] } });
        let endpoint = HubEndpoint::new(HUB, None);
        let mut up = SyncUploader::new();
        up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 1_000).expect("1");
        up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 2_000).expect("2");
        up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 2_000 + HISTORY_RECONCILE_MS)
            .expect("3");
        let sent = bodies(&t);
        assert!(sent[0].1.get("history").is_some());
        assert!(sent[1].1.get("history").is_none());
        assert!(sent[2].1.get("history").is_some(), "History reconciles after 15 minutes");
        // A different destination resets the baseline.
        up.upload(
            t.as_ref(),
            &HubEndpoint::new(HUB, Some("other")),
            &summary,
            &UploadOptions::default(),
            &|_| {},
            2_001,
        )
        .expect("4");
        assert!(bodies(&t)[3].1.get("history").is_some());
    }

    #[test]
    fn transport_errors_drop_the_baseline() {
        let t = FixtureTransport::new();
        let endpoint = HubEndpoint::new(HUB, None);
        t.respond_json(&format!("{HUB}/api/ingest"), 200, &ack("r1"));
        let mut up = SyncUploader::new();
        let summary = json!({ "deviceId": "test", "padding": "x".repeat(512) });
        up.upload(t.as_ref(), &endpoint, &summary, &UploadOptions::default(), &|_| {}, 0).expect("ok");
        assert!(up.has_delta_baseline());
        let mut changed = summary.clone();
        changed["n"] = json!(1);
        // No fixture for /delta: the fixture transport fails like ECONNREFUSED.
        assert!(up.upload(t.as_ref(), &endpoint, &changed, &UploadOptions::default(), &|_| {}, 1).is_err());
        assert!(!up.has_delta_baseline());
    }
}
