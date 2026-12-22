//! Device record uploads to `POST /api/ingest` (and `/api/ingest/delta`).
//!
//! Ports upstream `syncPayload.js` `postSyncPayload` and
//! `createSyncPayloadUploader`: one acknowledged wire baseline per
//! destination, JSON-Patch deltas when the Hub negotiated them
//! (`ack.upload = {version: 1, revision}`), one full snapshot to recover from
//! 400/404/405/409/413, the legacy 1 MiB retry after a 413, and History
//! omission while an acknowledged History is younger than 15 minutes.
//!
//! After an acknowledged ingest it also publishes the side channels the Hub
//! asks for: all-time project pages (`ack.allTimeProjectPages`), fixed-range
//! and daily-session pages (`ack.fixedRanges`, with page/index deltas and
//! batches when negotiated) and the compact-calendar ingest
//! (`/api/ingest/compact`). Records with native ranges carry
//! `x-token-monitor-fixed-ranges: 1`.

use serde_json::{Value, json};
use tm_limits::error::ProbeError;
use tm_limits::http::{Redirect, Request, Response, Transport};

use super::fixed_ranges::{RangeTitleOptions, upload_fixed_range_version};
use super::project_pages::send_project_pages;
use super::{HubEndpoint, json_body, send};
use crate::delta::MAX_JSON_BODY_BYTES;
use crate::delta::{UPLOAD_HEADER, UPLOAD_VERSION, js_string, stats_patch, truthy};
use crate::fixed_range::{FIXED_RANGE_HEADER, FIXED_RANGE_VERSION};
use crate::payload::history_for_sync;
use crate::payload::{
    HISTORY_RECONCILE_MS, PayloadOptions, SerializedPayload, history_for_upload, history_key, legacy_retry_options,
    serialize_sync_payload,
};
use crate::project_pages::{ProjectUpload, project_page_upload};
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
    acknowledged_fixed_range_at: Option<String>,
    fixed_range_baseline: Option<Vec<Value>>,
    project_baseline: Option<ProjectUpload>,
    generation: u64,
}

impl SyncUploader {
    pub fn new() -> Self {
        Self::default()
    }

    /// `upload.resetHistory({preserveDelta})`.
    pub fn reset_history(&mut self, preserve_delta: bool) {
        self.acknowledged = None;
        self.acknowledged_fixed_range_at = None;
        if !preserve_delta {
            self.delta_baseline = None;
            self.fixed_range_baseline = None;
            self.project_baseline = None;
        }
        self.generation += 1;
    }

    /// Whether the next upload can be a delta.
    pub fn has_delta_baseline(&self) -> bool {
        self.delta_baseline.is_some()
    }

    /// The caller's request headers (`postToHub`).
    fn base_headers(endpoint: &HubEndpoint) -> Vec<(String, String)> {
        let mut h = vec![
            ("content-type".to_string(), "application/json".to_string()),
            (HUB_RESPONSE_HEADER.to_string(), HUB_RESPONSE_MINIMAL.to_string()),
        ];
        h.extend(endpoint.auth_headers());
        h
    }

    /// The ingest headers: base + upload version (+ fixed ranges).
    fn headers(endpoint: &HubEndpoint, summary: &Value) -> Vec<(String, String)> {
        let mut h = Self::base_headers(endpoint);
        h.push((UPLOAD_HEADER.to_string(), UPLOAD_VERSION.to_string()));
        if summary.get("nativeRanges").is_some_and(truthy) {
            h.push((FIXED_RANGE_HEADER.to_string(), FIXED_RANGE_VERSION.to_string()));
        }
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
        let projects = project_page_upload(summary);
        let mut payload_options = PayloadOptions {
            sync_session_titles: options.sync_session_titles,
            session_title_sync_generation: options.session_title_sync_generation,
            paged_sessions: options.paged_sessions,
            all_time_projects_revision: projects.as_ref().map(|p| p.revision.clone()),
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
        let headers = Self::headers(endpoint, summary);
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
        let mut outcome = UploadOutcome { response, payload: serialized.payload, retried, delta };
        let base_headers = Self::base_headers(endpoint);
        let ack_ok = ack.as_ref().is_some_and(|a| {
            a.get("ok") == Some(&Value::Bool(true)) && a.get("deviceId").and_then(Value::as_str) == Some(id.as_str())
        });
        let ack_field = |k: &str| ack.as_ref().and_then(|a| a.get(k));
        let flag = |k: &str| ack_field(k) == Some(&json!(1));
        // All-time project pages.
        if let Some(projects) = projects.as_ref().filter(|p| {
            ack_ok
                && generation == self.generation
                && flag("allTimeProjectPages")
                && ack_field("allTimeProjectsRevision").and_then(Value::as_str) != Some(p.revision.as_str())
                && outcome.payload.get("allTimeProjectsRevision").and_then(Value::as_str) == Some(p.revision.as_str())
        }) {
            match send_project_pages(
                transport,
                &endpoint.url,
                &id,
                projects,
                &base_headers,
                self.project_baseline.as_ref(),
            ) {
                Ok(()) if generation == self.generation => self.project_baseline = Some(projects.clone()),
                Ok(()) => {}
                Err(e) => logger(&format!("all-time project upload deferred: {}", e.message)),
            }
        }
        // Fixed ranges / daily session ranges.
        let daily = flag("dailySessionRanges") && summary.get("dailySessionPeriods").is_some_and(truthy);
        let mut fixed_range_record = summary.clone();
        if !daily && let Some(m) = fixed_range_record.as_object_mut() {
            m.shift_remove("dailySessionPeriods");
        }
        let fixed_range_at = serde_json::to_string(&json!([
            summary.get("updatedAt").cloned().unwrap_or(Value::Null),
            options.session_title_sync_generation,
            summary.get("projectsEnabled") != Some(&Value::Bool(false)),
            summary.get("nativeRangeWindows").cloned().unwrap_or(Value::Null),
            daily
        ]))
        .unwrap_or_default();
        let baseline_revision =
            self.fixed_range_baseline.as_ref().and_then(|b| b.first()).and_then(|p| p.get("revision")).cloned();
        let confirmed = self.acknowledged_fixed_range_at.as_deref() == Some(fixed_range_at.as_str())
            && ack_field("fixedRangeRevision").is_none_or(|r| Some(r) == baseline_revision.as_ref());
        let mut ready = confirmed;
        if generation == self.generation
            && ack_ok
            && flag("fixedRanges")
            && summary.get("deviceId").and_then(Value::as_str) == Some(id.as_str())
            && summary.get("nativeRanges").is_some_and(truthy)
            && !confirmed
        {
            let titles = RangeTitleOptions {
                sync_session_titles: options.sync_session_titles,
                session_title_sync_generation: options.session_title_sync_generation,
            };
            let previous = if flag("fixedRangeDelta") {
                self.fixed_range_baseline.clone().unwrap_or_default()
            } else {
                Vec::new()
            };
            let result = (|| {
                let mut committed = upload_fixed_range_version(
                    transport,
                    &endpoint.url,
                    &fixed_range_record,
                    &base_headers,
                    titles,
                    &previous,
                    flag("fixedRangeBatch"),
                    flag("fixedRangeIndexDelta"),
                )?;
                if committed.is_none() && daily {
                    ready = false;
                    let mut plain = summary.clone();
                    if let Some(m) = plain.as_object_mut() {
                        m.shift_remove("dailySessionPeriods");
                    }
                    committed = upload_fixed_range_version(
                        transport,
                        &endpoint.url,
                        &plain,
                        &base_headers,
                        titles,
                        &[],
                        false,
                        false,
                    )?;
                } else if committed.is_some() {
                    ready = true;
                }
                Ok::<_, ProbeError>(committed)
            })();
            match result {
                Ok(committed) => {
                    if committed.is_some() && generation == self.generation {
                        self.acknowledged_fixed_range_at =
                            if daily && !ready { None } else { Some(fixed_range_at.clone()) };
                        self.fixed_range_baseline = if flag("fixedRangeDelta") { committed.clone() } else { None };
                    }
                    if !ready {
                        let detail = if daily && committed.is_some() { "daily session ranges" } else { "fixed ranges" };
                        logger(&format!("fixed range upload deferred: could not publish {detail}"));
                    }
                }
                Err(e) => logger(&format!("fixed range upload deferred: {}", e.message)),
            }
        }
        // Compact-calendar ingest: restore the omitted all-time daily totals.
        let omitted = outcome
            .payload
            .get("history")
            .and_then(|h| h.get("dailyTotalsOmitted"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        if daily
            && ready
            && self.delta_baseline.is_some()
            && ack_field("historyCalendarRetained") != Some(&Value::Bool(true))
            && omitted > 0.0
            && generation == self.generation
        {
            let original =
                history_for_sync(summary.get("history").unwrap_or(&Value::Null), summary.get("periodWindows"));
            let complete = original.get("summary").and_then(|s| s.get("activeDaysComplete")).is_some_and(truthy);
            if complete && original.get("dailyTotals").is_some_and(Value::is_array) {
                let mut compact = outcome.payload.clone();
                for name in ["today", "month"] {
                    if let Some(m) = compact.get_mut(name).and_then(Value::as_object_mut) {
                        m.shift_remove("sessions");
                    }
                }
                if let Some(h) = compact.get_mut("history").and_then(Value::as_object_mut) {
                    h.shift_remove("dailyTotalsOmitted");
                    h.insert("dailyTotals".into(), original["dailyTotals"].clone());
                }
                compact["history"]["summary"]["activeDaysComplete"] = json!(true);
                let (revision, baseline) = self.delta_baseline.clone().expect("baseline");
                let body = serde_json::to_string(&json!({ "deviceId": id, "baseRevision": revision,
                    "patch": stats_patch(&baseline, &compact) }))
                .unwrap_or_default();
                if body.len() > MAX_JSON_BODY_BYTES {
                    logger("compact ingest deferred: History calendar patch exceeds the Hub upload limit");
                } else {
                    let mut h = base_headers.clone();
                    h.push((FIXED_RANGE_HEADER.to_string(), FIXED_RANGE_VERSION.to_string()));
                    match Self::post(transport, &format!("{url}/compact"), &h, &body) {
                        Ok(r) if r.ok() => outcome.response = r,
                        Ok(r) => logger(&format!("compact ingest deferred: Hub returned {}", r.status)),
                        Err(e) => logger(&format!("compact ingest deferred: {}", e.message)),
                    }
                }
            }
        }
        Ok(outcome)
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

    #[test]
    fn side_channels_follow_the_ack() {
        let t = FixtureTransport::new();
        let endpoint = HubEndpoint::new(HUB, None);
        let mut summary = crate::test_fixtures::device();
        summary["allTime"] =
            json!({ "totalTokens": 1, "projects": { "app": { "label": "App".repeat(4000), "tokens": 1 } } });
        let projects = project_page_upload(&summary).expect("projects");
        t.respond_json(
            &format!("{HUB}/api/ingest"),
            200,
            &json!({ "ok": true, "deviceId": "dev",
            "allTimeProjectPages": 1, "fixedRanges": 1 }),
        );
        t.respond_json(
            &format!("{HUB}/api/all-time-projects?deviceId=dev"),
            200,
            &json!({ "ok": true, "complete": true }),
        );
        t.respond_json(&format!("{HUB}/api/fixed-ranges?deviceId=dev"), 200, &json!({ "ok": true, "complete": true }));
        let mut up = SyncUploader::new();
        // A tight budget forces the project rollup out of the inline payload.
        let logs = std::cell::RefCell::new(Vec::<String>::new());
        let opts = UploadOptions::default();
        let out = up
            .upload(t.as_ref(), &endpoint, &summary, &opts, &|m| logs.borrow_mut().push(m.into()), 0)
            .expect("upload");
        assert!(logs.borrow().is_empty(), "{:?}", logs.borrow());
        let requests = t.requests.lock().expect("lock").clone();
        assert!(requests[0].headers.iter().any(|(k, v)| k == FIXED_RANGE_HEADER && v == "1"));
        let urls: Vec<&str> = requests.iter().map(|r| r.url.as_str()).collect();
        assert!(urls.contains(&"https://hub.invalid/api/fixed-ranges?deviceId=dev"), "{urls:?}");
        if out.payload.get("allTimeProjectsRevision").and_then(Value::as_str) == Some(projects.revision.as_str()) {
            assert!(urls.contains(&"https://hub.invalid/api/all-time-projects?deviceId=dev"));
        }
        // Confirmed fixed ranges are not re-sent for the same observation.
        let before = t.requests.lock().expect("lock").len();
        up.upload(t.as_ref(), &endpoint, &summary, &opts, &|_| {}, 1).expect("again");
        let after: Vec<String> = t.requests.lock().expect("lock")[before..].iter().map(|r| r.url.clone()).collect();
        assert!(!after.iter().any(|u| u.contains("fixed-ranges")), "{after:?}");
    }
}
