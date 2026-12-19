//! Outbound HTTP for limits providers: a blocking `reqwest` client (rustls,
//! native roots) with upstream's transport policy.
//!
//! - Proxy (`outboundFetch.js` + `electron/limits/fetch.js`): an explicitly
//!   configured env proxy wins (lowercase over uppercase, `ALL_PROXY` as the
//!   final fallback, `NO_PROXY`, shell quotes stripped, failing closed on an
//!   invalid URL); otherwise the OS proxy is followed (reqwest's
//!   `system-proxy`, the equivalent of Chromium's `net.fetch`).
//! - No cookie jar and no HTTP cache (`credentials: 'omit'`,
//!   `cache: 'no-store'`).
//! - `fetchJson` semantics (`providerHelpers.js`): 12 s per request,
//!   401 → `unauthorized`, 429 → `sourceRateLimited`, everything else
//!   `unavailable` with the HTTP status kept, Cloudflare challenge detection.
//! - Per-dispatch observation (`createProbeFetch`): HTTP error statuses,
//!   `Retry-After` and transport error codes reach the runtime's retry policy
//!   and diagnostic report.
//!
//! Requests check the dispatch's cancel token before they start and are
//! bounded by the dispatch deadline; a request already on the wire runs to
//! its own timeout and its answer is then discarded by the runtime's fences.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use tm_core::limits::LimitStatus;
use tm_core::limits::schedule::parse_retry_after;
use tm_core::limits::util::now_ms;

use crate::Env;
use crate::error::{ProbeError, SOURCE_CHALLENGE};
use crate::probe::{CancelToken, ProbeObserver};

/// `BROWSER_USER_AGENT` (`browserUserAgent.js`): only for web-session
/// providers that are refused unless they present as a browser.
pub const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

/// `BROWSER_CLIENT_HINTS`: sent with [`BROWSER_USER_AGENT`] (Cloudflare's
/// managed challenge also checks these).
pub const BROWSER_CLIENT_HINTS: [(&str, &str); 4] = [
    ("sec-ch-ua", "\"Chromium\";v=\"143\", \"Not_A Brand\";v=\"24\""),
    ("sec-ch-ua-mobile", "?0"),
    ("sec-ch-ua-platform", "\"macOS\""),
    ("Accept-Language", "en-US,en;q=0.9"),
];

/// `TOKEN_MONITOR_USER_AGENT`: the honest agent, and the client default.
pub fn token_monitor_user_agent() -> String {
    format!("token-monitor/{} (+https://github.com/Javis603/token-monitor)", env!("CARGO_PKG_VERSION"))
}

/// `fetchJson`'s default per-request timeout (`deps.fetchTimeoutMs`).
pub const DEFAULT_FETCH_TIMEOUT_MS: u64 = 12_000;

// ---------------------------------------------------------------------------
// Proxy resolution (`outboundFetch.js`)
// ---------------------------------------------------------------------------

/// `resolveProxyConfig`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash)]
pub struct ProxyConfig {
    pub http_proxy: String,
    pub https_proxy: String,
    pub no_proxy: String,
}

impl ProxyConfig {
    pub fn is_configured(&self) -> bool {
        !self.http_proxy.is_empty() || !self.https_proxy.is_empty()
    }
}

/// `cleanProxyUrl`: trim and strip one layer of shell quotes.
pub fn clean_proxy_url(value: &str) -> String {
    let raw = value.trim();
    let unquoted = if raw.len() >= 2
        && ((raw.starts_with('"') && raw.ends_with('"')) || (raw.starts_with('\'') && raw.ends_with('\'')))
    {
        raw[1..raw.len() - 1].trim()
    } else {
        raw
    };
    unquoted.to_string()
}

fn proxy_env_value(env: &Env, lower: &str, upper: &str) -> String {
    let lower = env.get(lower).map(|v| clean_proxy_url(v)).unwrap_or_default();
    if !lower.is_empty() {
        return lower;
    }
    env.get(upper).map(|v| clean_proxy_url(v)).unwrap_or_default()
}

/// Lowercase variables win over uppercase; `ALL_PROXY` is the final
/// fallback; HTTPS falls back to the HTTP proxy.
pub fn resolve_proxy_config(env: &Env) -> ProxyConfig {
    let all = proxy_env_value(env, "all_proxy", "ALL_PROXY");
    let http = proxy_env_value(env, "http_proxy", "HTTP_PROXY");
    let http = if http.is_empty() { all } else { http };
    let https = proxy_env_value(env, "https_proxy", "HTTPS_PROXY");
    let https = if https.is_empty() { http.clone() } else { https };
    ProxyConfig { http_proxy: http, https_proxy: https, no_proxy: proxy_env_value(env, "no_proxy", "NO_PROXY") }
}

// ---------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------

/// How a client routes.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Route {
    /// Env proxy (explicit).
    Env(ProxyConfig),
    /// OS proxy settings (no env proxy configured).
    System,
    /// No proxy at all (tests, loopback).
    Direct,
}

/// A shared, connection-pooling HTTP client. Cheap to clone.
#[derive(Clone)]
pub struct HttpClient {
    client: Result<reqwest::blocking::Client, String>,
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClient").field("ok", &self.client.is_ok()).finish()
    }
}

fn build(route: &Route) -> Result<reqwest::blocking::Client, String> {
    let mut builder = reqwest::blocking::Client::builder()
        .user_agent(token_monitor_user_agent())
        .connect_timeout(Duration::from_millis(DEFAULT_FETCH_TIMEOUT_MS))
        .timeout(None::<Duration>);
    match route {
        Route::Direct => builder = builder.no_proxy(),
        Route::System => {}
        Route::Env(cfg) => {
            builder = builder.no_proxy();
            let no_proxy = reqwest::NoProxy::from_string(&cfg.no_proxy);
            if !cfg.http_proxy.is_empty() {
                let proxy = reqwest::Proxy::http(&cfg.http_proxy).map_err(|_| "invalid HTTP proxy".to_string())?;
                builder = builder.proxy(proxy.no_proxy(no_proxy.clone()));
            }
            if !cfg.https_proxy.is_empty() {
                let proxy = reqwest::Proxy::https(&cfg.https_proxy).map_err(|_| "invalid HTTPS proxy".to_string())?;
                builder = builder.proxy(proxy.no_proxy(no_proxy));
            }
        }
    }
    builder.build().map_err(|e| e.to_string())
}

fn cached(route: Route) -> HttpClient {
    // One client per route, so TLS sockets pool across ticks
    // (`getProxyAgent`'s cache).
    static CACHE: OnceLock<Mutex<HashMap<Route, HttpClient>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(route.clone()).or_insert_with(|| HttpClient { client: build(&route) }).clone()
}

impl HttpClient {
    /// The client for `env`: env proxy if configured, else the OS proxy.
    /// An invalid configured proxy fails closed (every request errors).
    pub fn for_env(env: &Env) -> Self {
        let cfg = resolve_proxy_config(env);
        cached(if cfg.is_configured() { Route::Env(cfg) } else { Route::System })
    }

    /// No proxy (unit tests against a loopback server).
    pub fn direct() -> Self {
        cached(Route::Direct)
    }
}

/// An outgoing request.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Request {
            method: reqwest::Method::GET,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: DEFAULT_FETCH_TIMEOUT_MS,
        }
    }

    pub fn post(url: impl Into<String>) -> Self {
        Request { method: reqwest::Method::POST, ..Self::get(url) }
    }

    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn headers<'a>(mut self, headers: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        self.headers.extend(headers.into_iter().map(|(k, v)| (k.to_string(), v.to_string())));
        self
    }

    /// The browser agent plus its client hints.
    pub fn browser(self) -> Self {
        self.header("User-Agent", BROWSER_USER_AGENT).headers(BROWSER_CLIENT_HINTS)
    }

    pub fn json_body(mut self, body: &Value) -> Self {
        self.body = Some(serde_json::to_vec(body).unwrap_or_default());
        self.header("Content-Type", "application/json")
    }

    pub fn body(mut self, body: impl Into<Vec<u8>>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn timeout_ms(mut self, ms: u64) -> Self {
        self.timeout_ms = ms;
        self
    }
}

/// A buffered response.
#[derive(Debug, Clone)]
pub struct Response {
    pub status: u16,
    headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// A canned response (tests and fixtures).
    pub fn new(status: u16, headers: Vec<(String, String)>, body: impl Into<Vec<u8>>) -> Self {
        Response { status, headers, body: body.into() }
    }

    pub fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    /// Every value of a repeatable header (`Set-Cookie`), in order.
    pub fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers.iter().filter(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str()).collect()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Parse the body (`response.json()`); a malformed body is a `response`
    /// failure in the report.
    pub fn json(&self) -> Result<Value, ProbeError> {
        serde_json::from_slice(&self.body).map_err(|_| ProbeError::parse("response body is not JSON"))
    }
}

/// A transport that executes requests. The default is [`HttpClient`];
/// provider tests substitute canned responses.
pub trait Transport: Send + Sync {
    fn execute(&self, request: &Request, timeout: Duration) -> Result<Response, ProbeError>;
}

impl Transport for HttpClient {
    fn execute(&self, request: &Request, timeout: Duration) -> Result<Response, ProbeError> {
        let client = self
            .client
            .as_ref()
            .map_err(|_| ProbeError::unavailable("configured proxy is invalid").with_code("ERR_INVALID_PROXY"))?;
        let mut builder = client.request(request.method.clone(), &request.url).timeout(timeout);
        for (k, v) in &request.headers {
            builder = builder.header(k.as_str(), v.as_str());
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let response = builder.send().map_err(|e| transport_error(&e))?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect();
        let body = response.bytes().map_err(|e| transport_error(&e))?.to_vec();
        Ok(Response { status, headers, body })
    }
}

/// Canned responses keyed by URL (provider unit tests: no network).
#[derive(Default)]
pub struct FixtureTransport {
    responses: Mutex<HashMap<String, Vec<Result<Response, ProbeError>>>>,
    /// Every request seen, in order (method, url, headers).
    pub requests: Mutex<Vec<Request>>,
}

impl FixtureTransport {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Queue an answer for `url` (answers are consumed in order; the last
    /// one repeats).
    pub fn respond(&self, url: &str, response: Result<Response, ProbeError>) {
        self.responses.lock().unwrap_or_else(|e| e.into_inner()).entry(url.to_string()).or_default().push(response);
    }

    pub fn respond_json(&self, url: &str, status: u16, body: &Value) {
        self.respond(url, Ok(Response::new(status, Vec::new(), serde_json::to_vec(body).unwrap_or_default())));
    }
}

impl Transport for FixtureTransport {
    fn execute(&self, request: &Request, _timeout: Duration) -> Result<Response, ProbeError> {
        self.requests.lock().unwrap_or_else(|e| e.into_inner()).push(request.clone());
        let mut map = self.responses.lock().unwrap_or_else(|e| e.into_inner());
        match map.get_mut(&request.url) {
            Some(list) if list.len() > 1 => list.remove(0),
            Some(list) if list.len() == 1 => list[0].clone(),
            _ => Err(ProbeError::unavailable(format!("no fixture for {}", request.url)).with_code("ECONNREFUSED")),
        }
    }
}

/// The platform-style code of a transport error (`ECONNREFUSED`, …), so the
/// report can name it without the message.
fn transport_error(error: &reqwest::Error) -> ProbeError {
    if error.is_timeout() {
        return ProbeError::request_timeout("request timed out");
    }
    let mut code = String::new();
    let mut source: Option<&(dyn std::error::Error + 'static)> = std::error::Error::source(error);
    while let Some(err) = source {
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            code = match io.kind() {
                std::io::ErrorKind::ConnectionRefused => "ECONNREFUSED",
                std::io::ErrorKind::ConnectionReset => "ECONNRESET",
                std::io::ErrorKind::ConnectionAborted => "ECONNABORTED",
                std::io::ErrorKind::TimedOut => "ETIMEDOUT",
                std::io::ErrorKind::BrokenPipe => "EPIPE",
                std::io::ErrorKind::HostUnreachable => "EHOSTUNREACH",
                std::io::ErrorKind::NetworkUnreachable => "ENETUNREACH",
                std::io::ErrorKind::NetworkDown => "ENETDOWN",
                _ => "",
            }
            .to_string();
            if !code.is_empty() {
                break;
            }
        }
        let text = err.to_string().to_lowercase();
        if text.contains("dns error") || text.contains("failed to lookup address") {
            code = "ENOTFOUND".into();
            break;
        }
        if text.contains("certificate") {
            code = "CERT_INVALID".into();
            break;
        }
        source = err.source();
    }
    if code.is_empty() && error.is_connect() {
        code = "ECONNREFUSED".into();
    }
    ProbeError::unavailable("request failed").with_code(code)
}

// ---------------------------------------------------------------------------
// Per-dispatch wrapper (`createProbeFetch` + `fetchJson`)
// ---------------------------------------------------------------------------

/// Options for [`ProbeHttp::get_json`].
#[derive(Debug, Clone, Default)]
pub struct JsonOptions {
    /// Treat 403 (unless a Cloudflare challenge) as `unauthorized`.
    pub forbidden_is_unauthorized: bool,
    /// Override the 12 s request timeout.
    pub timeout_ms: Option<u64>,
}

/// The HTTP handle a provider receives: observes statuses, Retry-After
/// and transport errors for its dispatch, honours cancellation and the
/// dispatch deadline.
#[derive(Clone)]
pub struct ProbeHttp {
    transport: Arc<dyn Transport>,
    cancel: CancelToken,
    observer: Arc<ProbeObserver>,
    deadline: Option<Instant>,
}

impl ProbeHttp {
    pub fn new(
        transport: Arc<dyn Transport>,
        cancel: CancelToken,
        observer: Arc<ProbeObserver>,
        deadline: Option<Instant>,
    ) -> Self {
        ProbeHttp { transport, cancel, observer, deadline }
    }

    /// Send one request. HTTP error statuses are returned as responses
    /// (like `fetch`), after being observed.
    pub fn send(&self, request: Request) -> Result<Response, ProbeError> {
        self.cancel.check()?;
        let mut timeout = Duration::from_millis(request.timeout_ms.max(1));
        if let Some(deadline) = self.deadline {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ProbeError::request_timeout("dispatch deadline reached"));
            }
            timeout = timeout.min(left);
        }
        let response = match self.transport.execute(&request, timeout) {
            Ok(r) => r,
            Err(error) => {
                // Observed here because a provider often rethrows its own
                // error without the transport cause.
                self.observer.transport_error(&error);
                return Err(error);
            }
        };
        self.cancel.check()?;
        if response.status >= 400 {
            self.observer.http_status(response.status);
            if let Some(after) = response.header("retry-after").and_then(|v| parse_retry_after(v, now_ms())) {
                self.observer.retry_after(after);
            }
        }
        Ok(response)
    }

    /// `fetchJson(url, headers, deps, options)`.
    pub fn get_json(&self, url: &str, headers: &[(&str, &str)], options: &JsonOptions) -> Result<Value, ProbeError> {
        let request = Request::get(url)
            .headers(headers.iter().copied())
            .timeout_ms(options.timeout_ms.unwrap_or(DEFAULT_FETCH_TIMEOUT_MS));
        self.json(request, options)
    }

    /// Send `request` and parse a JSON answer with `fetchJson`'s status
    /// mapping.
    pub fn json(&self, request: Request, options: &JsonOptions) -> Result<Value, ProbeError> {
        let response = self.send(request)?;
        check_response(&response, options)?;
        response.json()
    }
}

/// `fetchJson`'s `!response.ok` branch.
pub fn check_response(response: &Response, options: &JsonOptions) -> Result<(), ProbeError> {
    if response.ok() {
        return Ok(());
    }
    let challenge = response.status == 403
        && response.header("cf-mitigated").is_some_and(|v| v.trim().eq_ignore_ascii_case("challenge"));
    let status =
        if response.status == 401 || (options.forbidden_is_unauthorized && response.status == 403 && !challenge) {
            LimitStatus::Unauthorized
        } else if response.status == 429 {
            LimitStatus::SourceRateLimited
        } else {
            LimitStatus::Unavailable
        };
    let mut error = ProbeError::new(status, format!("returned {}", response.status)).with_http_status(response.status);
    if challenge {
        error.code = SOURCE_CHALLENGE.into();
    }
    Err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{Read, Write};

    fn env(pairs: &[(&str, &str)]) -> Env {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn proxy_env_precedence() {
        let cfg = resolve_proxy_config(&env(&[
            ("HTTP_PROXY", "http://upper:1"),
            ("http_proxy", " 'http://lower:2' "),
            ("NO_PROXY", "localhost"),
        ]));
        assert_eq!(cfg.http_proxy, "http://lower:2");
        assert_eq!(cfg.https_proxy, "http://lower:2");
        assert_eq!(cfg.no_proxy, "localhost");
        let all = resolve_proxy_config(&env(&[("ALL_PROXY", "socks5://all:3"), ("HTTPS_PROXY", "http://s:4")]));
        assert_eq!((all.http_proxy.as_str(), all.https_proxy.as_str()), ("socks5://all:3", "http://s:4"));
        assert!(!resolve_proxy_config(&Env::new()).is_configured());
    }

    #[test]
    fn invalid_proxy_fails_closed() {
        let client = HttpClient::for_env(&env(&[("HTTPS_PROXY", "::not a url::")]));
        let err = client.execute(&Request::get("https://example.invalid/"), Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.code, "ERR_INVALID_PROXY");
    }

    #[test]
    fn json_status_mapping_and_observation() {
        let fixtures = FixtureTransport::new();
        fixtures.respond(
            "https://a.test/usage",
            Ok(Response::new(429, vec![("Retry-After".into(), "30".into())], b"{}".to_vec())),
        );
        fixtures.respond(
            "https://a.test/cf",
            Ok(Response::new(403, vec![("cf-mitigated".into(), "challenge".into())], Vec::new())),
        );
        fixtures.respond_json("https://a.test/ok", 200, &json!({ "used": 3 }));
        let observer = ProbeObserver::new();
        let http = ProbeHttp::new(fixtures.clone(), CancelToken::new(), observer.clone(), None);
        let opts = JsonOptions { forbidden_is_unauthorized: true, ..Default::default() };
        let e = http.get_json("https://a.test/usage", &[], &opts).unwrap_err();
        assert_eq!((e.status.as_str(), e.http_status), ("sourceRateLimited", Some(429)));
        let e = http.get_json("https://a.test/cf", &[], &opts).unwrap_err();
        assert_eq!((e.status.as_str(), e.code.as_str()), ("unavailable", SOURCE_CHALLENGE));
        assert_eq!(http.get_json("https://a.test/ok", &[("Authorization", "x")], &opts).unwrap()["used"], 3);
        let seen = observer.snapshot();
        assert_eq!(seen.http_statuses, vec![429, 403]);
        assert_eq!(seen.retry_after_ms, Some(30_000.0));
        let e = http.get_json("https://a.test/missing", &[], &opts).unwrap_err();
        assert_eq!(e.code, "ECONNREFUSED");
        assert_eq!(observer.snapshot().network_codes, vec!["ECONNREFUSED".to_string()]);
    }

    #[test]
    fn cancelled_dispatch_sends_nothing() {
        let fixtures = FixtureTransport::new();
        let cancel = CancelToken::new();
        cancel.cancel("superseded");
        let http = ProbeHttp::new(fixtures.clone(), cancel, ProbeObserver::new(), None);
        assert!(http.send(Request::get("https://a.test/")).unwrap_err().is_abort());
        assert!(fixtures.requests.lock().unwrap().is_empty());
    }

    #[test]
    fn real_client_against_loopback() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 2048];
            let n = stream.read(&mut buf).unwrap();
            let request = String::from_utf8_lossy(&buf[..n]).to_lowercase();
            assert!(request.contains("user-agent: token-monitor/"));
            stream
                .write_all(b"HTTP/1.1 503 Service Unavailable\r\nRetry-After: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}")
                .unwrap();
        });
        let observer = ProbeObserver::new();
        let http = ProbeHttp::new(Arc::new(HttpClient::direct()), CancelToken::new(), observer.clone(), None);
        let e = http.get_json(&format!("http://{addr}/x"), &[], &JsonOptions::default()).unwrap_err();
        server.join().unwrap();
        assert_eq!((e.status.as_str(), e.http_status), ("unavailable", Some(503)));
        assert_eq!(observer.snapshot().retry_after_ms, Some(2000.0));
    }
}
