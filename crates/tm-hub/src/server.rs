//! HTTP transport — the `handleRequest` router, JSON/gzip responses, the
//! shared-secret gate, the SSE stream and the start/stop lifecycle of
//! upstream `src/hub/server.js` + `src/shared/http.js`.

use std::convert::Infallible;
use std::io::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::Response;
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use crate::hub::{Hub, HubConfig, HubError, current_hub_build, normalize_hub_host_https_url, resolve_bind_host};
use crate::json::{js_normalize, now_iso, truthy};
use tm_sync::content::TitlePolicyRequest;
use tm_sync::delta::{MAX_JSON_BODY_BYTES, UPLOAD_HEADER, UPLOAD_VERSION};
use tm_sync::fixed_range::{FIXED_RANGE_HEADER, FIXED_RANGE_VERSION};
use tm_sync::project_pages::project_page_response;
use tm_sync::protocol::{
    HUB_RESPONSE_HEADER, HUB_STREAM_HEADER, accepts_encoding, wants_delta_events, wants_freshness_events,
    wants_minimal_response,
};

/// `JSON_COMPRESSION_MIN_BYTES`: responses below 1 KiB are sent uncompressed.
const JSON_COMPRESSION_MIN_BYTES: usize = 1024;
const SHUTDOWN_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
const ALLOW_HEADERS: &str = "authorization,content-type,x-token-monitor-secret,x-token-monitor-response,x-token-monitor-stream,x-token-monitor-upload,x-token-monitor-fixed-ranges";

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").trim()
}

fn cors(builder: axum::http::response::Builder) -> axum::http::response::Builder {
    builder
        .header("access-control-allow-origin", "*")
        .header("access-control-allow-methods", "GET,POST,PUT,DELETE,OPTIONS")
        .header("access-control-allow-headers", ALLOW_HEADERS)
}

/// `sendJson`: gzip at ≥ 1 KiB when the client accepts it.
fn send_json(request_headers: &HeaderMap, status: u16, payload: &Value, close: bool) -> Response {
    let body = payload.to_string().into_bytes();
    let gzip = accepts_encoding(header_str(request_headers, "accept-encoding"), "gzip")
        && body.len() >= JSON_COMPRESSION_MIN_BYTES;
    let bytes = if gzip {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        let _ = encoder.write_all(&body);
        encoder.finish().unwrap_or(body)
    } else {
        body
    };
    let mut builder = cors(Response::builder().status(status))
        .header(header::CONTENT_TYPE, "application/json; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .header(header::CONTENT_LENGTH, bytes.len());
    if gzip {
        builder = builder.header(header::CONTENT_ENCODING, "gzip").header(header::VARY, "accept-encoding");
    }
    if close {
        builder = builder.header(header::CONNECTION, "close");
    }
    builder.body(Body::from(bytes)).unwrap_or_default()
}

fn send_text(status: u16, body: &'static str) -> Response {
    cors(Response::builder().status(status))
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(Body::from(body))
        .unwrap_or_default()
}

/// `requestSecret` + `timingSafeEqualText`: header-only, compared by digest.
fn is_authorized(headers: &HeaderMap, secret: &str) -> bool {
    if secret.is_empty() {
        return true;
    }
    let auth = header_str(headers, "authorization");
    let provided = if auth.len() >= 7 && auth[..7].eq_ignore_ascii_case("bearer ") {
        auth[7..].trim()
    } else {
        header_str(headers, "x-token-monitor-secret")
    };
    let a = crate::hub::sha256_hex(provided.as_bytes());
    let b = crate::hub::sha256_hex(secret.as_bytes());
    a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

enum BodyError {
    TooLarge,
    Invalid(String),
}

/// `readJsonBody`: the byte limit is enforced while reading.
async fn read_json_body(body: Body) -> Result<Value, BodyError> {
    let collected = Limited::new(body, MAX_JSON_BODY_BYTES).collect().await.map_err(|error| {
        if error.downcast_ref::<http_body_util::LengthLimitError>().is_some() {
            BodyError::TooLarge
        } else {
            BodyError::Invalid(error.to_string())
        }
    })?;
    let bytes = collected.to_bytes();
    let text = String::from_utf8_lossy(&bytes);
    if text.trim().is_empty() {
        return Ok(json!({}));
    }
    let mut value: Value =
        serde_json::from_str(&text).map_err(|e| BodyError::Invalid(format!("Invalid JSON body: {e}")))?;
    js_normalize(&mut value);
    Ok(value)
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        (percent_decode(key) == name).then(|| percent_decode(value))
    })
}

fn percent_decode(value: &str) -> String {
    let bytes = value.replace('+', " ").into_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn error_response(headers: &HeaderMap, error: HubError) -> Response {
    match error {
        HubError::Stopping => send_json(headers, 503, &json!({"error": "hub_stopping"}), true),
        HubError::DeviceIdRequired => send_json(headers, 400, &json!({"error": "deviceId_required"}), false),
        HubError::BadRequest(message) => {
            send_json(headers, 400, &json!({"error": "bad_request", "message": message}), false)
        }
        HubError::Stale(current) => {
            let mut body = json!({"error": "stale_write"});
            for (k, v) in current.as_object().into_iter().flatten() {
                body[k] = v.clone();
            }
            send_json(headers, 409, &body, false)
        }
        HubError::Forbidden(code, message) => {
            send_json(headers, 403, &json!({"error": code, "message": message}), false)
        }
        HubError::Upload(e) => send_json(headers, e.status, &json!({"error": e.code}), e.status == 413),
        HubError::Storage(e) => {
            send_json(headers, 500, &json!({"error": "internal_error", "message": format!("{e:#}")}), false)
        }
    }
}

fn too_large(headers: &HeaderMap, with_message: bool) -> Response {
    let body = if with_message {
        json!({"error": "payload_too_large", "message": "Request body too large"})
    } else {
        json!({"error": "payload_too_large"})
    };
    send_json(headers, 413, &body, true)
}

fn with_ok(value: Value) -> Value {
    let mut out = json!({"ok": true});
    for (k, v) in value.as_object().into_iter().flatten() {
        out[k] = v.clone();
    }
    out
}

/// `handleRequest`
async fn handle(State(hub): State<Hub>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let headers = parts.headers;
    let method = parts.method;
    // Existing sockets can finish their headers after admission closed.
    if hub.is_stopping() {
        return send_json(&headers, 503, &json!({"error": "hub_stopping"}), true);
    }
    if method == Method::OPTIONS {
        return send_text(204, "");
    }
    let path = parts.uri.path().to_string();
    let query = parts.uri.query().unwrap_or("").to_string();
    let config = hub.config();

    if path == "/api/health" {
        let mut health = json!({"ok": true, "role": "hub", "runtime": "node-hub"});
        if let Some(deployment) = &config.deployment {
            health["deployment"] = json!(deployment);
        }
        health["version"] = json!(1);
        health["hubBuild"] = current_hub_build();
        health["deviceCount"] = json!(hub.device_count());
        health["secretRequired"] = json!(!config.secret.is_empty());
        health["now"] = json!(now_iso());
        return send_json(&headers, 200, &health, false);
    }

    if !is_authorized(&headers, &config.secret) {
        return send_json(&headers, 401, &json!({"error": "unauthorized"}), false);
    }

    if path == "/api/all-time-projects" {
        let id = query_param(&query, "deviceId").unwrap_or_default();
        if id.is_empty() {
            return send_json(&headers, 400, &json!({"error": "deviceId_required"}), false);
        }
        if method == Method::PUT {
            let payload = match read_json_body(body).await {
                Ok(p) => p,
                Err(BodyError::TooLarge) => {
                    return send_json(&headers, 413, &json!({"error": "payload_too_large"}), false);
                }
                Err(BodyError::Invalid(_)) => {
                    return send_json(&headers, 400, &json!({"error": "invalid_json"}), false);
                }
            };
            return match hub.accept_project_page(&id, &payload) {
                Ok((200, complete)) => send_json(&headers, 200, &json!({"complete": complete}), false),
                Ok((status, _)) => send_json(&headers, status, &json!({"error": "project_page_rejected"}), false),
                Err(error) => error_response(&headers, error),
            };
        }
        if method == Method::GET {
            let snapshot = hub.get_project_pages(&id);
            let page = query_param(&query, "page");
            let revision = query_param(&query, "revision");
            return match project_page_response(snapshot.as_ref(), revision.as_deref(), page.as_deref()) {
                (200, Some(Value::Number(n))) => {
                    let rows = snapshot.as_ref().and_then(|s| s["pages"].get(n.as_u64().unwrap_or(0) as usize));
                    send_json(&headers, 200, &json!({"rows": rows.cloned().unwrap_or_else(|| json!([]))}), false)
                }
                (200, Some(body)) => send_json(&headers, 200, &body, false),
                (status, _) => send_json(&headers, status, &json!({"error": "project_page_unavailable"}), false),
            };
        }
    }

    if path == "/api/fixed-ranges" {
        let device_id = query_param(&query, "deviceId").unwrap_or_default();
        if device_id.is_empty() {
            return send_json(&headers, 400, &json!({"error": "deviceId_required"}), false);
        }
        if method == Method::PUT {
            let payload = match read_json_body(body).await {
                Ok(p) => p,
                Err(BodyError::TooLarge) => {
                    return send_json(&headers, 413, &json!({"error": "payload_too_large"}), false);
                }
                Err(BodyError::Invalid(_)) => {
                    return send_json(&headers, 400, &json!({"error": "bad_fixed_range_page"}), false);
                }
            };
            return match hub.accept_fixed_range(&device_id, &payload) {
                Ok((200, complete)) => send_json(&headers, 200, &json!({"complete": complete}), false),
                Ok((status, _)) => {
                    let error = if status == 409 { "fixed_range_revision_mismatch" } else { "bad_fixed_range_page" };
                    send_json(&headers, status, &json!({ "error": error }), false)
                }
                Err(_) => send_json(&headers, 400, &json!({"error": "bad_fixed_range_page"}), false),
            };
        }
        if method == Method::GET {
            let daily = query_param(&query, "daily").as_deref() == Some("1");
            let revision = query_param(&query, "revision");
            let page = query_param(&query, "page");
            let (status, body) = hub.fixed_range_response(&device_id, daily, revision.as_deref(), page.as_deref());
            return send_json(&headers, status, &body, false);
        }
    }

    if method == Method::GET && path == "/api/sync/content" {
        return send_json(&headers, 200, &hub.get_sync_content(), false);
    }
    let settings_kind = path
        .strip_prefix("/api/sync/settings/")
        .filter(|k| ["modelAliases", "customPricing", "limitAccountPresentation"].contains(k))
        .map(str::to_string);
    if let Some(kind) = &settings_kind
        && method == Method::GET
    {
        return match hub.get_sync_settings(kind) {
            Ok(doc) => send_json(&headers, 200, &with_ok(doc), false),
            Err(error) => error_response(&headers, error),
        };
    }
    let title_device =
        path.strip_prefix("/api/sync/titles/").filter(|id| !id.is_empty() && !id.contains('/')).map(percent_decode);
    if method == Method::PUT && (settings_kind.is_some() || title_device.is_some()) {
        let payload = match read_json_body(body).await {
            Ok(p) => p,
            Err(BodyError::TooLarge) => return too_large(&headers, false),
            Err(BodyError::Invalid(message)) => {
                return send_json(&headers, 400, &json!({"error": "bad_request", "message": message}), false);
            }
        };
        let result = if let Some(kind) = &settings_kind {
            hub.set_sync_settings(kind, &payload)
        } else {
            TitlePolicyRequest::parse(&payload)
                .map_err(HubError::from)
                .and_then(|request| hub.set_sync_title_policy(title_device.as_deref().unwrap_or(""), &request))
        };
        return match result {
            Ok(doc) => send_json(&headers, 200, &with_ok(doc), false),
            Err(error) => error_response(&headers, error),
        };
    }

    if method == Method::GET && path == "/api/stats" {
        return send_json(&headers, 200, &hub.get_stats(), false);
    }
    if method == Method::GET && path == "/api/devices" {
        return send_json(&headers, 200, &hub.get_devices(), false);
    }
    if method == Method::GET && path == "/api/history" {
        return send_json(&headers, 200, &hub.get_history(), false);
    }
    if method == Method::GET && path == "/api/stats/stream" {
        return stream_response(&hub, &headers);
    }

    if method == Method::POST && ["/api/ingest", "/api/ingest/delta", "/api/ingest/compact"].contains(&path.as_str()) {
        return ingest_response(&hub, &headers, &path, body).await;
    }

    if method == Method::GET && path == "/api/subscriptions" {
        return send_json(&headers, 200, &with_ok(hub.get_subscriptions()), false);
    }
    if method == Method::PUT && path == "/api/subscriptions" {
        return send_json(
            &headers,
            426,
            &json!({"error": "client_outdated", "message": "update Token Monitor on this device to edit subscriptions"}),
            false,
        );
    }
    if method == Method::PUT && path == "/api/v2/subscriptions" {
        let payload = match read_json_body(body).await {
            Ok(p) => p,
            Err(BodyError::TooLarge) => return too_large(&headers, true),
            Err(BodyError::Invalid(message)) => {
                return send_json(&headers, 400, &json!({"error": "bad_request", "message": message}), false);
            }
        };
        return match hub.set_subscriptions(payload.get("subscriptions"), payload.get("baseUpdatedAt")) {
            Ok(doc) => send_json(&headers, 200, &with_ok(doc), false),
            Err(error) => error_response(&headers, error),
        };
    }

    if method == Method::DELETE
        && let Some(raw) = path.strip_prefix("/api/devices/")
    {
        let device_id = percent_decode(raw);
        return match hub.delete_device(&device_id) {
            Ok(()) => send_json(&headers, 200, &json!({"ok": true, "deviceId": device_id}), false),
            Err(error) => error_response(&headers, error),
        };
    }

    send_json(&headers, 404, &json!({"error": "not_found"}), false)
}

async fn ingest_response(hub: &Hub, headers: &HeaderMap, path: &str, body: Body) -> Response {
    let incoming = match read_json_body(body).await {
        Ok(p) => p,
        Err(BodyError::TooLarge) => return too_large(headers, true),
        Err(BodyError::Invalid(message)) => {
            return send_json(headers, 400, &json!({"error": "bad_request", "message": message}), false);
        }
    };
    let compact = path == "/api/ingest/compact";
    let delta = compact || path == "/api/ingest/delta";
    let mut state = hub.lock();
    if state.stopping {
        return send_json(headers, 503, &json!({"error": "hub_stopping"}), true);
    }
    let payload = if delta {
        match hub.prepare_upload(&state, &incoming) {
            Ok(p) => p,
            Err(error) => return error_response(headers, error),
        }
    } else {
        incoming
    };
    if compact {
        // A History-only restore needs this device's current daily
        // publication (`/api/ingest/compact`).
        let device_id = payload.get("deviceId").map(tm_sync::delta::js_string).unwrap_or_default();
        let day = payload.pointer("/periodWindows/today/key").and_then(Value::as_str).unwrap_or("");
        let published = hub.fixed_ranges_locked(&state, &device_id);
        if !published.is_some_and(|p| {
            p.get("observedAt") == payload.get("updatedAt")
                && p["ranges"].as_object().is_some_and(|r| r.contains_key(day))
        }) {
            return send_json(headers, 409, &json!({"error": "fixed_range_revision_mismatch"}), false);
        }
    }
    let record = match hub.ingest_record(&mut state, &payload, compact) {
        Ok(record) => record,
        Err(error) => return error_response(headers, error),
    };
    let device_id = record.get("deviceId").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let upload = (!compact && (delta || header_str(headers, UPLOAD_HEADER) == UPLOAD_VERSION))
        .then(|| hub.commit_upload(&mut state, &device_id, &payload))
        .flatten();
    let mut response = json!({"ok": true, "deviceId": device_id});
    if header_str(headers, FIXED_RANGE_HEADER) == FIXED_RANGE_VERSION {
        for key in ["fixedRanges", "fixedRangeDelta", "fixedRangeBatch", "fixedRangeIndexDelta", "dailySessionRanges"] {
            response[key] = json!(1);
        }
        response["fixedRangeRevision"] =
            hub.fixed_ranges_locked(&state, &device_id).map_or(Value::Null, |s| s["revision"].clone());
    }
    if record.get("allTimeProjectsRevision").is_some_and(|v| truthy(Some(v))) {
        response["allTimeProjectPages"] = json!(1);
        response["allTimeProjectsRevision"] = hub.project_revision_for(&state, &device_id);
    }
    if let Some(upload) = upload {
        response["upload"] = upload;
    }
    let history = payload.get("history");
    if !compact
        && history.and_then(|h| h.get("dailyTotalsOmitted")).and_then(Value::as_f64).is_some_and(|n| n > 0.0)
        && history.and_then(|h| h.get("dailyTotalsRevision")).is_some_and(|v| truthy(Some(v)))
        && history.and_then(|h| h.get("dailyTotalsRevision"))
            == record.get("history").and_then(|h| h.get("dailyTotalsRevision"))
        && record.get("history").and_then(|h| h.pointer("/summary/activeDaysComplete")) == Some(&Value::Bool(true))
    {
        response["historyCalendarRetained"] = json!(true);
    }
    if !wants_minimal_response(header_str(headers, HUB_RESPONSE_HEADER)) {
        response["stats"] = hub.stats_for_response(&state);
    }
    hub.after_ingest(state);
    send_json(headers, 200, &response, false)
}

/// Removes the subscriber when the response body is dropped (client gone
/// or stream ended).
struct StreamGuard {
    hub: std::sync::Weak<crate::hub::Inner>,
    id: u64,
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if let Some(hub) = Hub::from_weak(&self.hub) {
            hub.remove_sse_client(self.id);
        }
    }
}

struct StreamState {
    rx: mpsc::UnboundedReceiver<Bytes>,
    queued: Arc<AtomicUsize>,
    blocked: Arc<AtomicBool>,
    guard: StreamGuard,
}

fn stream_response(hub: &Hub, headers: &HeaderMap) -> Response {
    let stream_header = header_str(headers, HUB_STREAM_HEADER);
    let Some((id, rx, queued, blocked)) =
        hub.add_sse_client(wants_freshness_events(stream_header), wants_delta_events(stream_header))
    else {
        return send_json(headers, 503, &json!({"error": "hub_stopping"}), true);
    };
    let state = StreamState { rx, queued, blocked, guard: StreamGuard { hub: Arc::downgrade(&hub.inner), id } };
    let stream = futures_util::stream::unfold(state, |mut state| async move {
        let chunk = state.rx.recv().await?;
        let remaining = state.queued.fetch_sub(chunk.len(), Ordering::SeqCst) - chunk.len();
        if remaining == 0
            && state.blocked.load(Ordering::SeqCst)
            && let Some(hub) = Hub::from_weak(&state.guard.hub)
        {
            hub.on_drain(state.guard.id);
        }
        Some((Ok::<Bytes, Infallible>(chunk), state))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .header(header::CACHE_CONTROL, "no-cache, no-transform")
        .header(header::CONNECTION, HeaderValue::from_static("keep-alive"))
        .header("x-accel-buffering", "no")
        .body(Body::from_stream(stream))
        .unwrap_or_default()
}

/// A running Hub listener.
pub struct HubHandle {
    hub: Hub,
    addr: SocketAddr,
    advertised_url: String,
    server: Mutex<Option<(oneshot::Sender<()>, tokio::task::JoinHandle<()>)>>,
}

impl std::ops::Deref for HubHandle {
    type Target = Hub;
    fn deref(&self) -> &Hub {
        &self.hub
    }
}

impl Hub {
    /// Opens the store and starts listening. With an HTTPS address the
    /// listener is loopback-only and only that address is advertised; a
    /// malformed address refuses to start.
    pub fn start(config: HubConfig) -> Result<HubHandle> {
        let https_url = normalize_hub_host_https_url(&config.https_url).map_err(anyhow::Error::msg)?;
        let mut config = config;
        if !https_url.is_empty() {
            config.host = "127.0.0.1".into();
        }
        config.https_url = https_url;
        Hub::open(config)?.listen()
    }

    /// Starts the HTTP listener for an opened Hub.
    pub fn listen(self) -> Result<HubHandle> {
        let config = self.config().clone();
        let bind_host = resolve_bind_host(&config.host, &config.secret);
        let host = if bind_host == "localhost" { "127.0.0.1".to_string() } else { bind_host };
        let port = config.port;
        let handle = self.inner.handle.clone();
        let listener = handle
            .block_on(async move { tokio::net::TcpListener::bind((host.as_str(), port)).await })
            .context("bind Hub listener")?;
        let addr = listener.local_addr()?;
        let app = axum::Router::new().fallback(handle_any).with_state(self.clone());
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let task = handle.spawn(async move {
            let server = axum::serve(listener, app).with_graceful_shutdown(async move {
                let _ = stop_rx.await;
            });
            if let Err(error) = server.await {
                eprintln!("Hub server error: {error}");
            }
        });
        let advertised_url =
            if config.https_url.is_empty() { format!("http://{addr}") } else { config.https_url.clone() };
        Ok(HubHandle { hub: self, addr, advertised_url, server: Mutex::new(Some((stop_tx, task))) })
    }
}

async fn handle_any(state: State<Hub>, request: Request) -> Response {
    handle(state, request).await
}

impl HubHandle {
    pub fn hub(&self) -> &Hub {
        &self.hub
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.addr
    }

    /// The address clients should pair with: the HTTPS proxy address when
    /// configured, otherwise the direct listener.
    pub fn advertised_url(&self) -> &str {
        &self.advertised_url
    }

    /// `stop()`: close admission → end SSE streams → flush → drain admitted
    /// requests (force-closed after five seconds) → flush again → close the
    /// store. Must not be called from inside the Hub's own runtime.
    pub fn stop(&self) -> Result<()> {
        let server = self.server.lock().unwrap_or_else(|e| e.into_inner()).take();
        self.hub.begin_stop();
        let first_flush = {
            let mut state = self.hub.lock();
            self.hub.flush_pending(&mut state)
        };
        if let Err(error) = &first_flush {
            eprintln!("Hub failed to save before draining requests: {error:#}");
        }
        if let Some((stop_tx, mut task)) = server {
            let _ = stop_tx.send(());
            let handle = self.hub.inner.handle.clone();
            handle.block_on(async {
                if tokio::time::timeout(SHUTDOWN_DRAIN_TIMEOUT, &mut task).await.is_err() {
                    task.abort();
                }
            });
        }
        let mut state = self.hub.lock();
        self.hub.flush_pending(&mut state)?;
        self.hub.close_store(&mut state);
        Ok(())
    }
}

impl Drop for HubHandle {
    fn drop(&mut self) {
        if self.server.lock().map(|s| s.is_some()).unwrap_or(false) {
            let _ = self.stop();
        }
    }
}
