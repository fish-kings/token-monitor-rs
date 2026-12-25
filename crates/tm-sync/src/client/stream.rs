//! The `GET /api/stats/stream` SSE client.
//!
//! Ports upstream `src/electron/sseEventReader.js` (`createSseBlockReader`,
//! `parseSseBlock`) and the stream loop of `main.js` `startStatsStream`:
//! `accept: text/event-stream`, `x-token-monitor-stream: 4` (delta frames),
//! `authorization: Bearer <secret>`, a 15 s bound on opening, a 90 s
//! activity timeout (hubs send a heartbeat every 30 s), a private
//! [`StatsStreamReceiver`] baseline per connection, and a reconnect 3 s after
//! any failure, EOF or revision mismatch (which then starts from a full
//! snapshot). Every connection takes the route in force when it opens.

use std::pin::pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::HubEndpoint;
use super::build_status::{FailureInput, StreamFailure, classify_stream_failure};
use crate::delta::StatsStreamReceiver;
use crate::protocol::{HUB_STREAM_HEADER, HUB_STREAM_VERSION};

pub const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
pub const STREAM_ACTIVITY_TIMEOUT: Duration = Duration::from_secs(90);
pub const STREAM_RETRY_DELAY: Duration = Duration::from_secs(3);
const POLL_SLICE: Duration = Duration::from_millis(200);

/// `createSseBlockReader`: splits text into blank-line-terminated blocks.
#[derive(Debug, Default, Clone)]
pub struct SseBlockReader {
    pending: String,
}

impl SseBlockReader {
    pub fn new() -> Self {
        Self::default()
    }

    /// The blocks `text` completes, without their trailing blank line.
    pub fn push(&mut self, text: &str) -> Vec<String> {
        self.pending.push_str(&text.replace("\r\n", "\n"));
        let mut blocks = Vec::new();
        while let Some(index) = self.pending.find("\n\n") {
            let block = self.pending[..index].to_string();
            self.pending.drain(..index + 2);
            blocks.push(block);
        }
        blocks
    }
}

/// One parsed SSE event.
#[derive(Debug, Clone, PartialEq)]
pub struct SseEvent {
    pub event: String,
    pub data: Value,
}

/// `parseSseBlock`: `None` for comments/heartbeats or unparsable data.
pub fn parse_sse_block(block: &str) -> Option<SseEvent> {
    let mut event = "message".to_string();
    let mut data = Vec::new();
    for line in block.split('\n') {
        if line.is_empty() || line.starts_with(':') {
            continue;
        }
        if let Some(rest) = line.strip_prefix("event:") {
            event = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("data:") {
            data.push(rest.trim());
        }
    }
    if data.is_empty() {
        return None;
    }
    serde_json::from_str(&data.join("\n")).ok().map(|data| SseEvent { event, data })
}

/// What the stream reports to its owner.
#[derive(Debug, Clone, PartialEq)]
pub enum StreamUpdate {
    /// Connected (the response opened).
    Connected,
    /// The connection's current stats after a snapshot/stats/delta/freshness
    /// event, with the event's `reason`.
    Stats { stats: Value, reason: String, at: Option<String> },
    /// Any other event, passed through (`sendPush`).
    Event(SseEvent),
    /// Offline, with the classified reason; a retry follows.
    Offline(StreamFailure),
}

/// Feeds decoded text to the receiver; `Err` means reconnect.
#[derive(Debug, Default)]
pub struct StreamDecoder {
    blocks: SseBlockReader,
    receiver: StatsStreamReceiver,
    utf8: Vec<u8>,
}

impl StreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Bytes in, updates out. A revision mismatch or invalid frame is an
    /// error: the caller must reconnect for a full snapshot.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Result<Vec<StreamUpdate>, crate::delta::PatchError> {
        self.utf8.extend_from_slice(bytes);
        let valid = match std::str::from_utf8(&self.utf8) {
            Ok(_) => self.utf8.len(),
            Err(e) => e.valid_up_to(),
        };
        let text = String::from_utf8_lossy(&self.utf8[..valid]).into_owned();
        self.utf8.drain(..valid);
        let mut out = Vec::new();
        for block in self.blocks.push(&text) {
            let Some(parsed) = parse_sse_block(&block) else { continue };
            if matches!(parsed.event.as_str(), "snapshot" | "stats" | "freshness" | "delta") {
                let reason = parsed.data.get("reason").and_then(Value::as_str).unwrap_or("ingest").to_string();
                let at = parsed.data.get("at").and_then(Value::as_str).map(String::from);
                if let Some(stats) = self.receiver.receive(&parsed.event, &parsed.data)? {
                    out.push(StreamUpdate::Stats { stats: stats.clone(), reason, at });
                }
            } else {
                out.push(StreamUpdate::Event(parsed));
            }
        }
        Ok(out)
    }
}

/// What the owner asks of the worker.
#[derive(Default)]
struct Control {
    stop: AtomicBool,
    restarts: AtomicU64,
}

impl Control {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Whether the connection opened at restart count `seen` must end.
    fn interrupted(&self, seen: u64) -> bool {
        self.stopped() || self.restarts.load(Ordering::SeqCst) != seen
    }
}

/// A running stream; stops (and joins) on drop.
pub struct StatsStream {
    control: Arc<Control>,
    worker: Option<JoinHandle<()>>,
}

impl StatsStream {
    /// Connect to `endpoint`'s stream and keep reconnecting until stopped.
    pub fn start(endpoint: HubEndpoint, on_update: impl FnMut(StreamUpdate) + Send + 'static) -> Self {
        let control = Arc::new(Control::default());
        let shared = control.clone();
        let worker = std::thread::Builder::new()
            .name("tm-sync-stream".into())
            .spawn(move || run_stream(endpoint, &shared, on_update))
            .ok();
        StatsStream { control, worker }
    }

    /// `startStatsStream()` on a running stream (the proxy setting changed):
    /// drop the connection, or the wait for the next one, and connect again
    /// at once over the current route. Reports no `Offline`.
    pub fn restart(&self) {
        self.control.restarts.fetch_add(1, Ordering::SeqCst);
    }

    pub fn stop(&mut self) {
        self.control.stop.store(true, Ordering::SeqCst);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for StatsStream {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The client for `endpoint`'s stream, routed like [`super::route::HubTransport`].
fn async_client(endpoint: &HubEndpoint, env: &tm_limits::Env) -> Result<reqwest::Client, String> {
    let builder = reqwest::Client::builder()
        .user_agent(tm_limits::http::token_monitor_user_agent())
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(STREAM_OPEN_TIMEOUT);
    if super::route::is_private_network_hub(&endpoint.url) {
        return builder.no_proxy().build().map_err(|e| e.to_string());
    }
    tm_limits::http::async_client(env, builder)
}

fn error_code(error: &reqwest::Error) -> Option<&'static str> {
    if error.is_timeout() {
        return Some("ETIMEDOUT");
    }
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            match io.kind() {
                std::io::ErrorKind::ConnectionRefused => return Some("ECONNREFUSED"),
                std::io::ErrorKind::TimedOut => return Some("ETIMEDOUT"),
                std::io::ErrorKind::HostUnreachable => return Some("EHOSTUNREACH"),
                std::io::ErrorKind::NetworkUnreachable => return Some("ENETUNREACH"),
                std::io::ErrorKind::ConnectionReset => return Some("ECONNRESET"),
                _ => {}
            }
        }
        let text = err.to_string().to_lowercase();
        if text.contains("dns error") || text.contains("failed to lookup address") {
            return Some("ENOTFOUND");
        }
        source = err.source();
    }
    error.is_connect().then_some("ECONNREFUSED")
}

fn sleep_unless(interrupted: &dyn Fn() -> bool, total: Duration) {
    let until = Instant::now() + total;
    while !interrupted() && Instant::now() < until {
        std::thread::sleep(POLL_SLICE.min(until.saturating_duration_since(Instant::now())));
    }
}

fn run_stream(endpoint: HubEndpoint, control: &Control, mut on_update: impl FnMut(StreamUpdate)) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread().enable_all().build() else { return };
    while !control.stopped() {
        let seen = control.restarts.load(Ordering::SeqCst);
        let interrupted = || control.interrupted(seen);
        let failure = runtime.block_on(connect_once(&endpoint, &interrupted, &mut on_update));
        if interrupted() {
            continue;
        }
        on_update(StreamUpdate::Offline(failure));
        sleep_unless(&interrupted, STREAM_RETRY_DELAY);
    }
}

/// One connection; returns why it ended.
async fn connect_once(
    endpoint: &HubEndpoint,
    interrupted: &dyn Fn() -> bool,
    on_update: &mut impl FnMut(StreamUpdate),
) -> StreamFailure {
    let network = |code: Option<&str>, message: Option<&str>| {
        classify_stream_failure(&FailureInput { error_code: code, message, ..Default::default() })
    };
    let client = match async_client(endpoint, &std::env::vars().collect()) {
        Ok(c) => c,
        Err(message) => return network(None, Some(&message)),
    };
    let mut request = client
        .get(endpoint.endpoint("/api/stats/stream"))
        .header("accept", "text/event-stream")
        .header(HUB_STREAM_HEADER, HUB_STREAM_VERSION);
    for (k, v) in endpoint.auth_headers() {
        request = request.header(k, v);
    }
    let opened = Instant::now();
    let mut send = pin!(request.send());
    let mut response = loop {
        if interrupted() {
            return network(None, Some("stopped"));
        }
        match tokio::time::timeout(POLL_SLICE, &mut send).await {
            Ok(Ok(r)) => break r,
            Ok(Err(e)) => return network(error_code(&e), Some("request failed")),
            Err(_) if opened.elapsed() >= STREAM_OPEN_TIMEOUT => return network(Some("ETIMEDOUT"), None),
            Err(_) => {}
        }
    };
    if !response.status().is_success() {
        return classify_stream_failure(&FailureInput {
            status: Some(response.status().as_u16()),
            ..Default::default()
        });
    }
    on_update(StreamUpdate::Connected);
    let mut decoder = StreamDecoder::new();
    let mut last_activity = Instant::now();
    loop {
        if interrupted() {
            return network(None, Some("stopped"));
        }
        match tokio::time::timeout(POLL_SLICE, response.chunk()).await {
            Ok(Ok(Some(bytes))) => {
                if !bytes.is_empty() {
                    last_activity = Instant::now();
                }
                match decoder.push_bytes(&bytes) {
                    Ok(updates) => updates.into_iter().for_each(&mut *on_update),
                    // A dropped/reordered delta: reconnect for a full snapshot.
                    Err(e) => return network(None, Some(e.0)),
                }
            }
            Ok(Ok(None)) => return classify_stream_failure(&FailureInput { eof: true, ..Default::default() }),
            Ok(Err(e)) => return network(error_code(&e), Some("stream failed")),
            Err(_) if last_activity.elapsed() >= STREAM_ACTIVITY_TIMEOUT => return network(Some("ETIMEDOUT"), None),
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::sync::mpsc::channel;

    use serde_json::json;

    use super::*;
    use crate::delta::stats_patch;
    use crate::protocol::encode_sse_event;

    #[test]
    fn block_reader_handles_split_frames() {
        let mut r = SseBlockReader::new();
        assert!(r.push("event: stats\ndata: {\"a\"").is_empty());
        assert_eq!(r.push(":1}\n"), Vec::<String>::new());
        assert_eq!(r.push("\n: heartbeat\n\n"), ["event: stats\ndata: {\"a\":1}", ": heartbeat"]);
        assert_eq!(
            parse_sse_block("event: stats\ndata: {\"a\":1}"),
            Some(SseEvent { event: "stats".into(), data: json!({"a": 1}) })
        );
        assert_eq!(parse_sse_block(": heartbeat"), None);
        assert_eq!(parse_sse_block("data: not json"), None);
        assert_eq!(parse_sse_block("data: 1").map(|e| e.event), Some("message".into()));
    }

    #[test]
    fn decoder_applies_snapshot_then_delta_across_utf8_splits() {
        let before = json!({ "periods": { "today": { "totalTokens": 1 } }, "label": "中文", "devices": [] });
        let after = json!({ "periods": { "today": { "totalTokens": 2 } }, "label": "中文", "devices": [] });
        let mut text =
            encode_sse_event("stats", &json!({ "type": "stats", "reason": "ingest", "stats": before, "revision": 1 }));
        text.push_str(&encode_sse_event(
            "delta",
            &json!({ "type": "delta", "reason": "ingest", "baseRevision": 1, "revision": 2, "patch": stats_patch(&before, &after) }),
        ));
        let bytes = text.as_bytes();
        let mut d = StreamDecoder::new();
        let mut updates = Vec::new();
        for chunk in bytes.chunks(7) {
            updates.extend(d.push_bytes(chunk).expect("decode"));
        }
        let stats: Vec<&Value> = updates
            .iter()
            .filter_map(|u| if let StreamUpdate::Stats { stats, .. } = u { Some(stats) } else { None })
            .collect();
        assert_eq!(stats, [&before, &after]);
        let bad = encode_sse_event("delta", &json!({ "baseRevision": 5, "revision": 6, "patch": [] }));
        assert!(d.push_bytes(bad.as_bytes()).is_err());
    }

    /// Loopback only: a one-shot SSE server.
    #[test]
    fn stream_connects_with_headers_and_reports_eof() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let (seen_tx, seen_rx) = channel();
        std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(socket.try_clone().expect("clone"));
            let mut head = Vec::new();
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).expect("line");
                if line == "\r\n" || line.is_empty() {
                    break;
                }
                head.push(line.trim().to_lowercase());
            }
            let _ = seen_tx.send(head);
            let body = encode_sse_event("snapshot", &json!({ "stats": { "devices": [] }, "revision": 1 }));
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).expect("write");
        });
        let endpoint = HubEndpoint::new(&format!("http://127.0.0.1:{port}"), Some("pw"));
        let (tx, rx) = channel();
        let mut stream = StatsStream::start(endpoint, move |u| {
            let _ = tx.send(u);
        });
        let head = seen_rx.recv_timeout(Duration::from_secs(10)).expect("request");
        assert!(head.iter().any(|h| h == "x-token-monitor-stream: 4"));
        assert!(head.iter().any(|h| h == "authorization: bearer pw"));
        assert!(head.iter().any(|h| h == "accept: text/event-stream"));
        let mut got = Vec::new();
        while let Ok(u) = rx.recv_timeout(Duration::from_secs(10)) {
            let offline = matches!(u, StreamUpdate::Offline(_));
            got.push(u);
            if offline {
                break;
            }
        }
        stream.stop();
        assert_eq!(got[0], StreamUpdate::Connected);
        assert!(matches!(&got[1], StreamUpdate::Stats { stats, .. } if stats == &json!({ "devices": [] })));
        assert_eq!(got[2], StreamUpdate::Offline(StreamFailure { reason: "disconnected", detail: None }));
    }

    /// Loopback only: the request for the public address ends at the proxy.
    #[test]
    fn a_local_hub_streams_past_an_env_proxy() {
        use super::super::route::tests::{line_server, proxy_env};
        let (hub, hub_saw) = line_server();
        let (proxy, proxy_saw) = line_server();
        let env = proxy_env(&proxy);
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
        let get = |base: &str| {
            let endpoint = HubEndpoint::new(base, None);
            let client = async_client(&endpoint, &env).expect("client");
            runtime.block_on(client.get(endpoint.endpoint("/s")).send()).expect("answer");
        };
        get(&hub);
        assert_eq!(hub_saw.try_recv().as_deref(), Ok("GET /s HTTP/1.1"));
        assert!(proxy_saw.try_recv().is_err(), "the proxy saw a request for a local Hub");
        get("http://192.0.2.1:17321");
        assert_eq!(proxy_saw.try_recv().as_deref(), Ok("GET http://192.0.2.1:17321/s HTTP/1.1"));
    }
}
