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
//! - Redirects (`fetch`'s `redirect` option) are a per-request
//!   [`Redirect`] policy: `Follow` (the default), `Manual` (the 3xx answer is
//!   returned as-is with its `Location` and every `Set-Cookie`, the Node
//!   `undici` behaviour upstream's main-process transports have) or `Error`
//!   (any redirect status fails the request like `fetch`'s network error).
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
// App-scoped proxy setting (`electron/networkProxy.js`)
// ---------------------------------------------------------------------------

/// `BLOCKING_PROXY_URL`: RFC 6761 `.invalid` never resolves, so an unusable
/// proxy setting blocks requests instead of going direct.
pub const BLOCKING_PROXY_URL: &str = "http://proxy.invalid:1";
/// `MAX_NO_PROXY_LENGTH`
pub const MAX_NO_PROXY_LENGTH: usize = 2000;
/// Chromium's implicit bypass rules (`isImplicitBypassHost`): local hosts
/// never go through the app proxy.
const IMPLICIT_BYPASS: &str = "localhost,127.0.0.0/8,169.254.0.0/16,::1,fe80::/10";

/// `effectiveAppProxy(settings)`: the single effective app proxy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AppProxy {
    pub url: String,
    pub invalid: bool,
    /// The supported bypass entries, canonical (`entry.key`).
    pub bypass: Vec<String>,
}

/// `parseProxyUrl`: `Ok(origin)` (empty for an empty setting) or the error
/// code the settings form shows.
pub fn parse_proxy_url(value: &str) -> Result<String, &'static str> {
    let raw = clean_proxy_url(value);
    if raw.is_empty() {
        return Ok(String::new());
    }
    // `127.0.0.1:7897` / `localhost:7897` are what proxy clients show.
    let has_scheme = raw.find("://").is_some_and(|i| {
        let scheme = &raw[..i];
        scheme.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    });
    let with_scheme = if has_scheme { raw.clone() } else { format!("http://{raw}") };
    let parsed = reqwest::Url::parse(&with_scheme).map_err(|_| "proxy_invalid_url")?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err("proxy_unsupported_scheme");
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err("proxy_credentials_unsupported");
    }
    let host = parsed.host_str().unwrap_or("");
    if host.is_empty()
        || (parsed.path() != "/" && !parsed.path().is_empty())
        || parsed.query().is_some()
        || parsed.fragment().is_some()
    {
        return Err("proxy_invalid_url");
    }
    let port = parsed.port().map(|p| format!(":{p}")).unwrap_or_default();
    Ok(format!("{}://{host}{port}", parsed.scheme()))
}

/// `proxyUrlError`
pub fn proxy_url_error(value: &str) -> &'static str {
    parse_proxy_url(value).err().unwrap_or("")
}

/// `normalizeProxyUrl`
pub fn normalize_proxy_url(value: &str) -> String {
    parse_proxy_url(value).unwrap_or_default()
}

fn canonical_ipv6(address: &str) -> Option<String> {
    let ip: std::net::Ipv6Addr = address.parse().ok()?;
    reqwest::Url::parse(&format!("http://[{ip}]/")).ok().and_then(|u| u.host_str().map(str::to_string))
}

fn host_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        })
}

/// A name the URL parser turns into an IP (`10.0.0`, `0xc0000201`).
fn url_host_is_ip(name: &str) -> bool {
    match reqwest::Url::parse(&format!("http://{name}/")) {
        Ok(url) => url.host_str().is_some_and(|h| h.starts_with('[') || h.parse::<std::net::Ipv4Addr>().is_ok()),
        Err(_) => true,
    }
}

/// `parseNoProxyEntry`: `None` for an empty part, `Some(Err)` unsupported,
/// `Some(Ok((host, port, ip)))`.
fn parse_no_proxy_entry(raw: &str) -> Option<Result<(String, String, bool), ()>> {
    let value = raw.trim().to_lowercase();
    if value.is_empty() {
        return None;
    }
    if value == "*" {
        return Some(Ok(("*".into(), String::new(), false)));
    }
    if value.parse::<std::net::Ipv6Addr>().is_ok() {
        return Some(canonical_ipv6(&value).map(|h| (h, String::new(), true)).ok_or(()));
    }
    let mut port = String::new();
    let rest: String;
    if let Some(inner) = value.strip_prefix('[') {
        let Some(close) = inner.find(']') else { return Some(Err(())) };
        let Some(host) = canonical_ipv6(&inner[..close]) else { return Some(Err(())) };
        let tail = &inner[close + 1..];
        if let Some(p) = tail.strip_prefix(':') {
            if p.is_empty() || !p.chars().all(|c| c.is_ascii_digit()) {
                return Some(Err(()));
            }
            port = p.to_string();
        } else if !tail.is_empty() {
            return Some(Err(()));
        }
        rest = host;
    } else {
        let mut host = value.as_str();
        if let Some(i) = host.rfind(':') {
            let p = &host[i + 1..];
            if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) && i > 0 {
                port = p.to_string();
                host = &host[..i];
            }
        }
        let host = host.strip_prefix("*.").or_else(|| host.strip_prefix('.')).unwrap_or(host);
        let ipv4 = host.parse::<std::net::Ipv4Addr>().is_ok();
        if !ipv4 && (!host_name_ok(host) || url_host_is_ip(host)) {
            return Some(Err(()));
        }
        rest = host.to_string();
    }
    if !port.is_empty() && !port.parse::<u32>().is_ok_and(|p| (1..=65535).contains(&p)) {
        return Some(Err(()));
    }
    let ip = rest.starts_with('[') || rest.parse::<std::net::Ipv4Addr>().is_ok();
    Some(Ok((rest, port, ip)))
}

/// `parsedNoProxyEntries`: canonical keys and whether any part was refused.
pub fn parsed_no_proxy_entries(value: &str) -> (Vec<String>, bool) {
    let mut keys: Vec<String> = Vec::new();
    let mut invalid = false;
    for part in value.split(|c: char| c.is_whitespace() || c == ',' || c == ';') {
        match parse_no_proxy_entry(part) {
            None => {}
            Some(Err(())) => invalid = true,
            Some(Ok((host, port, _))) => {
                let key = if port.is_empty() { host } else { format!("{host}:{port}") };
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
    }
    // undici honors `*` only as the entire value.
    if keys.iter().any(|k| k == "*") {
        keys = vec!["*".into()];
    }
    (keys, invalid)
}

/// `noProxyError`
pub fn no_proxy_error(value: &str) -> &'static str {
    let (keys, invalid) = parsed_no_proxy_entries(value);
    if invalid {
        "proxy_bypass_unsupported"
    } else if keys.join(",").len() > MAX_NO_PROXY_LENGTH {
        "proxy_bypass_too_long"
    } else {
        ""
    }
}

/// `normalizeNoProxy`: the supported entries in canonical form.
pub fn normalize_no_proxy(value: &str) -> Result<String, &'static str> {
    let joined = parsed_no_proxy_entries(value).0.join(",");
    if joined.len() > MAX_NO_PROXY_LENGTH { Err("proxy_bypass_too_long") } else { Ok(joined) }
}

/// `effectiveAppProxy(settings)`: `None` when the setting is empty (the
/// env/OS route applies unchanged); an unusable URL becomes the blocking proxy.
pub fn effective_app_proxy(proxy_url: &str, no_proxy: &str) -> Option<AppProxy> {
    let raw = clean_proxy_url(proxy_url);
    if raw.is_empty() {
        return None;
    }
    let (url, invalid) = match parse_proxy_url(&raw) {
        Ok(url) => (url, false),
        Err(_) => (BLOCKING_PROXY_URL.to_string(), true),
    };
    Some(AppProxy { url, invalid, bypass: parsed_no_proxy_entries(no_proxy).0 })
}

/// `networkProxySource(settings, env)`: `setting` | `invalid` |
/// `environment` | `system`.
pub fn network_proxy_source(proxy_url: &str, no_proxy: &str, env: &Env) -> &'static str {
    match effective_app_proxy(proxy_url, no_proxy) {
        Some(p) if p.invalid => "invalid",
        Some(_) => "setting",
        None if resolve_proxy_config(env).is_configured() => "environment",
        None => "system",
    }
}

static APP_PROXY: std::sync::RwLock<Option<AppProxy>> = std::sync::RwLock::new(None);

/// Apply the `proxyUrl` / `noProxy` settings to every [`HttpClient`] made by
/// [`HttpClient::for_env`] (read per request, like upstream's
/// `networkProxyRoute()`). Returns whether the route changed, so the caller
/// can re-poll limits over the new route (`queueLimitInvalidation`).
pub fn set_app_proxy(proxy_url: &str, no_proxy: &str) -> bool {
    let next = effective_app_proxy(proxy_url, no_proxy);
    let mut current = APP_PROXY.write().unwrap_or_else(|e| e.into_inner());
    let changed = *current != next;
    *current = next;
    changed
}

/// The route the app proxy setting imposes, if any.
fn app_route() -> Option<Route> {
    APP_PROXY.read().unwrap_or_else(|e| e.into_inner()).clone().map(route_of_setting)
}

fn route_of_setting(proxy: AppProxy) -> Route {
    // `outboundRouteForSettings`: an env carrying only the setting.
    Route::App(ProxyConfig { http_proxy: proxy.url.clone(), https_proxy: proxy.url, no_proxy: proxy.bypass.join(",") })
}

// ---------------------------------------------------------------------------
// The proxy requests really use
// ---------------------------------------------------------------------------

/// Where the proxy (or its absence) comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxySource {
    /// The app's own `proxyUrl` setting.
    Setting,
    /// `HTTPS_PROXY` / `HTTP_PROXY` / `ALL_PROXY`.
    Environment,
    /// The OS proxy settings.
    System,
}

/// A proxy that is switched on but that a request does not go through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UnusedProxy {
    /// The bypass list covers the host.
    Bypassed(String),
    /// The OS has only a SOCKS proxy on, which reqwest's system proxy ignores.
    Socks(String),
    /// The OS proxies plain HTTP only; this request is HTTPS.
    HttpOnly(String),
    /// Automatic configuration (PAC or auto-discovery), which is not evaluated.
    Automatic,
}

/// The proxy one request takes. Addresses are `host:port` only, never the
/// user or password of a proxy URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyInUse {
    pub source: ProxySource,
    /// The proxy the request goes through.
    pub address: Option<String>,
    /// The configured proxy cannot work: a bad URL, or a scheme this client
    /// has no support for (SOCKS). Requests fail rather than go direct.
    pub unusable: bool,
    pub unused: Option<UnusedProxy>,
}

/// `host:port` of a proxy URL, without its credentials.
pub fn proxy_address(url: &str) -> Option<String> {
    let raw = clean_proxy_url(url);
    let with_scheme = if raw.contains("://") { raw } else { format!("http://{raw}") };
    let url = reqwest::Url::parse(&with_scheme).ok()?;
    let host = url.host_str().filter(|h| !h.is_empty())?;
    let port = url.port_or_known_default().or_else(|| url.scheme().starts_with("socks").then_some(1080));
    Some(match port {
        Some(port) => format!("{host}:{port}"),
        None => host.to_string(),
    })
}

/// What the OS has switched on, from `scutil --proxy`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxy {
    pub http: Option<String>,
    pub https: Option<String>,
    pub socks: Option<String>,
    /// PAC or auto-discovery.
    pub automatic: bool,
}

/// The proxy `route` sends a request for `url` through, decided by the same
/// matcher reqwest uses.
fn proxy_in_use(route: &Route, url: &str, system: &dyn Fn() -> SystemProxy) -> ProxyInUse {
    use hyper_util::client::proxy::matcher::Matcher;
    let direct = |source| ProxyInUse { source, address: None, unusable: false, unused: None };
    let Ok(uri) = url.parse::<http::Uri>() else { return direct(ProxySource::System) };
    let https = uri.scheme_str() == Some("https");
    match route {
        Route::Direct => direct(ProxySource::System),
        Route::App(cfg) | Route::Env(cfg) => {
            let app = matches!(route, Route::App(_));
            let mut out = direct(if app { ProxySource::Setting } else { ProxySource::Environment });
            let proxy = if https { &cfg.https_proxy } else { &cfg.http_proxy };
            if proxy.is_empty() {
                return out;
            }
            let rules = if app { app_bypass(&cfg.no_proxy) } else { cfg.no_proxy.clone() };
            // Any valid proxy: only the bypass rules decide here.
            let bypassed = Matcher::builder().all("http://proxy.invalid:1").no(rules).build().intercept(&uri).is_none();
            let address = proxy_address(proxy);
            let http = reqwest::Url::parse(proxy).map(|u| matches!(u.scheme(), "http" | "https"));
            // `127.0.0.1:7890` without a scheme is an HTTP proxy.
            let supported = http.unwrap_or(false) || !proxy.contains("://");
            if address.is_none() || proxy == BLOCKING_PROXY_URL {
                // An invalid URL fails every request, bypassed or not.
                out.unusable = true;
            } else if bypassed {
                out.unused = address.map(UnusedProxy::Bypassed);
            } else {
                out.unusable = !supported;
                out.address = address;
            }
            out
        }
        Route::System => {
            let mut out = direct(ProxySource::System);
            if let Some(proxy) = Matcher::from_system().intercept(&uri) {
                out.address = proxy_address(&proxy.uri().to_string());
                return out;
            }
            out.unused = system_unused(&system(), https);
            out
        }
    }
}

/// Why an OS proxy that is on is not the one a direct request took.
fn system_unused(system: &SystemProxy, https: bool) -> Option<UnusedProxy> {
    let own = if https { &system.https } else { &system.http };
    own.clone().map(UnusedProxy::Bypassed).or_else(|| system.socks.clone().map(UnusedProxy::Socks)).or_else(|| {
        if system.automatic {
            return Some(UnusedProxy::Automatic);
        }
        system.http.clone().filter(|_| https).map(UnusedProxy::HttpOnly)
    })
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
    /// The `proxyUrl` setting (`AppProxyAgent`): env proxy variables ignored,
    /// local hosts direct.
    App(ProxyConfig),
}

/// The route without an app proxy setting: env proxy if configured, else the
/// OS proxy.
fn env_route(env: &Env) -> Route {
    let cfg = resolve_proxy_config(env);
    if cfg.is_configured() { Route::Env(cfg) } else { Route::System }
}

/// The route of a request made now: app setting, else env, else OS.
fn current_route(env: &Env) -> Route {
    app_route().unwrap_or_else(|| env_route(env))
}

/// Chromium's implicit bypass plus the setting's own entries.
fn app_bypass(no_proxy: &str) -> String {
    if no_proxy.is_empty() { IMPLICIT_BYPASS.to_string() } else { format!("{IMPLICIT_BYPASS},{no_proxy}") }
}

type BuiltClient = Result<reqwest::blocking::Client, String>;

/// A shared, connection-pooling HTTP client. Cheap to clone.
///
/// reqwest's redirect policy is per client, so a second client that never
/// follows redirects (same route and TLS) is built on first use for
/// `Manual`/`Error` requests.
#[derive(Clone)]
pub struct HttpClient {
    route: Route,
    client: BuiltClient,
    no_redirect: Arc<OnceLock<BuiltClient>>,
}

impl std::fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpClient").field("ok", &self.client.is_ok()).finish()
    }
}

fn build(route: &Route, follow: bool) -> BuiltClient {
    build_from(reqwest::blocking::Client::builder().user_agent(token_monitor_user_agent()), route, follow)
}

fn build_from(builder: reqwest::blocking::ClientBuilder, route: &Route, follow: bool) -> BuiltClient {
    let policy = if follow { reqwest::redirect::Policy::default() } else { reqwest::redirect::Policy::none() };
    let mut builder = builder
        .redirect(policy)
        .connect_timeout(Duration::from_millis(DEFAULT_FETCH_TIMEOUT_MS))
        .timeout(None::<Duration>);
    if let Some(proxies) = route_proxies(route)? {
        builder = proxies.into_iter().fold(builder.no_proxy(), |b, proxy| b.proxy(proxy));
    }
    builder.build().map_err(|e| e.to_string())
}

/// The proxies `route` names, in place of any other; `None` leaves the client
/// on the OS proxy.
fn route_proxies(route: &Route) -> Result<Option<Vec<reqwest::Proxy>>, String> {
    let (cfg, rules) = match route {
        Route::System => return Ok(None),
        Route::Direct => return Ok(Some(Vec::new())),
        Route::Env(cfg) => (cfg, cfg.no_proxy.clone()),
        Route::App(cfg) => (cfg, app_bypass(&cfg.no_proxy)),
    };
    let no_proxy = reqwest::NoProxy::from_string(&rules);
    let mut proxies = Vec::new();
    if !cfg.http_proxy.is_empty() {
        let proxy = reqwest::Proxy::http(&cfg.http_proxy).map_err(|_| "invalid HTTP proxy".to_string())?;
        proxies.push(proxy.no_proxy(no_proxy.clone()));
    }
    if !cfg.https_proxy.is_empty() {
        let proxy = reqwest::Proxy::https(&cfg.https_proxy).map_err(|_| "invalid HTTPS proxy".to_string())?;
        proxies.push(proxy.no_proxy(no_proxy));
    }
    Ok(Some(proxies))
}

/// An async client on the route every [`HttpClient::for_env`] request takes
/// right now: the app proxy setting, else the env, else the OS. For streams,
/// which build one client per connection.
pub fn async_client(env: &Env, builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
    build_async(&current_route(env), builder)
}

fn build_async(route: &Route, mut builder: reqwest::ClientBuilder) -> Result<reqwest::Client, String> {
    if let Some(proxies) = route_proxies(route)? {
        builder = proxies.into_iter().fold(builder.no_proxy(), |b, proxy| b.proxy(proxy));
    }
    builder.build().map_err(|e| e.to_string())
}

fn cached(route: Route) -> HttpClient {
    // One client per route, so TLS sockets pool across ticks
    // (`getProxyAgent`'s cache).
    static CACHE: OnceLock<Mutex<HashMap<Route, HttpClient>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut map = cache.lock().unwrap_or_else(|e| e.into_inner());
    map.entry(route.clone())
        .or_insert_with(|| HttpClient {
            client: build(&route, true),
            route: route.clone(),
            no_redirect: Arc::new(OnceLock::new()),
        })
        .clone()
}

impl HttpClient {
    /// The client for `env`: env proxy if configured, else the OS proxy.
    /// An invalid configured proxy fails closed (every request errors).
    pub fn for_env(env: &Env) -> Self {
        cached(env_route(env))
    }

    /// A client for one round of requests that has to see the route as it is
    /// now, and the [`ProxyInUse`] those requests take to `url`: same
    /// precedence as every other client (app setting, else env, else OS).
    ///
    /// A cached client reads the OS proxy once, when it is built, and keeps
    /// its tunnels open, so after the user switches the proxy (or its exit
    /// node) it goes on using the old way out. This one is built fresh and
    /// pools nothing. It never follows a redirect and names only
    /// `user_agent`, to the proxy too.
    pub fn one_shot(env: &Env, user_agent: &str, url: &str) -> (Self, ProxyInUse) {
        let route = current_route(env);
        let proxy = proxy_in_use(&route, url, &crate::cli_env::read_system_proxy);
        let builder = reqwest::blocking::Client::builder().user_agent(user_agent).pool_max_idle_per_host(0);
        let client = build_from(builder, &route, false);
        let no_redirect = Arc::new(OnceLock::from(client.clone()));
        (HttpClient { route, client, no_redirect }, proxy)
    }

    /// No proxy (unit tests against a loopback server).
    pub fn direct() -> Self {
        cached(Route::Direct)
    }

    fn client_for(&self, redirect: Redirect) -> &BuiltClient {
        match redirect {
            Redirect::Follow => &self.client,
            Redirect::Manual | Redirect::Error => self.no_redirect.get_or_init(|| build(&self.route, false)),
        }
    }
}

/// `fetch`'s `redirect` option.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Redirect {
    /// `'follow'`: walk redirects (a 3xx without `Location` is returned).
    #[default]
    Follow,
    /// `'manual'`: return the 3xx answer itself, with its `Location` and all
    /// `Set-Cookie` headers.
    Manual,
    /// `'error'`: a redirect status fails the request (`TypeError: fetch
    /// failed`, cause "unexpected redirect").
    Error,
}

/// `fetch`'s redirect statuses (`301 302 303 307 308`).
pub fn is_redirect_status(status: u16) -> bool {
    matches!(status, 301 | 302 | 303 | 307 | 308)
}

/// The network error `redirect: 'error'` raises (no platform code).
fn unexpected_redirect() -> ProbeError {
    ProbeError::unavailable("unexpected redirect")
}

/// An outgoing request.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: reqwest::Method,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    pub timeout_ms: u64,
    pub redirect: Redirect,
    /// Fail instead of buffering a body longer than this many bytes.
    pub max_body: Option<usize>,
}

impl Request {
    pub fn get(url: impl Into<String>) -> Self {
        Request {
            method: reqwest::Method::GET,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            timeout_ms: DEFAULT_FETCH_TIMEOUT_MS,
            redirect: Redirect::Follow,
            max_body: None,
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

    pub fn max_body(mut self, bytes: usize) -> Self {
        self.max_body = Some(bytes);
        self
    }

    /// Set the redirect policy (`redirect:`).
    pub fn redirect(mut self, redirect: Redirect) -> Self {
        self.redirect = redirect;
        self
    }

    /// `redirect: 'manual'`.
    pub fn manual_redirect(self) -> Self {
        self.redirect(Redirect::Manual)
    }

    /// `redirect: 'error'`.
    pub fn error_on_redirect(self) -> Self {
        self.redirect(Redirect::Error)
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
        // The app proxy setting overrides the env / OS route per request.
        if self.route != Route::Direct
            && let Some(app) = app_route()
            && app != self.route
        {
            return cached(app).execute(request, timeout);
        }
        let client = self
            .client_for(request.redirect)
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
        if request.redirect == Redirect::Error && is_redirect_status(status) {
            return Err(unexpected_redirect());
        }
        let headers = response
            .headers()
            .iter()
            .map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned()))
            .collect();
        let body = match request.max_body {
            None => response.bytes().map_err(|e| transport_error(&e))?.to_vec(),
            Some(cap) => read_capped(response, cap)?,
        };
        Ok(Response { status, headers, body })
    }
}

fn read_capped(response: reqwest::blocking::Response, cap: usize) -> Result<Vec<u8>, ProbeError> {
    use std::io::Read;
    let mut body = Vec::new();
    response.take(cap as u64 + 1).read_to_end(&mut body).map_err(|e| {
        // reqwest wraps its own error in the io::Error.
        match e.get_ref().and_then(|inner| inner.downcast_ref::<reqwest::Error>()) {
            Some(inner) => transport_error(inner),
            None if e.kind() == std::io::ErrorKind::TimedOut => ProbeError::request_timeout("request timed out"),
            None => ProbeError::unavailable("reading the response failed"),
        }
    })?;
    if body.len() > cap {
        return Err(ProbeError::unavailable("response too large").with_code(RESPONSE_TOO_LARGE));
    }
    Ok(body)
}

/// The code of a body over [`Request::max_body`].
pub const RESPONSE_TOO_LARGE: &str = "ERR_RESPONSE_TOO_LARGE";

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
        let answer = match map.get_mut(&request.url) {
            Some(list) if list.len() > 1 => list.remove(0),
            Some(list) if list.len() == 1 => list[0].clone(),
            _ => Err(ProbeError::unavailable(format!("no fixture for {}", request.url)).with_code("ECONNREFUSED")),
        };
        // `redirect: 'error'` is honoured here too, so providers' redirect
        // handling is exercised the way the real client behaves.
        match answer {
            Ok(r) if request.redirect == Redirect::Error && is_redirect_status(r.status) => Err(unexpected_redirect()),
            other => other,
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
    fn app_proxy_setting_parsing() {
        assert_eq!(parse_proxy_url("127.0.0.1:7897"), Ok("http://127.0.0.1:7897".into()));
        assert_eq!(parse_proxy_url(" 'https://proxy.example:8443/' "), Ok("https://proxy.example:8443".into()));
        assert_eq!(parse_proxy_url("socks5://h:1"), Err("proxy_unsupported_scheme"));
        assert_eq!(parse_proxy_url("http://u:p@h:1"), Err("proxy_credentials_unsupported"));
        assert_eq!(parse_proxy_url("http://h:1/path"), Err("proxy_invalid_url"));
        assert_eq!(parse_proxy_url(""), Ok(String::new()));
        let (keys, invalid) =
            parsed_no_proxy_entries("*.Example.com, .corp:8080; 10.0.0.1 [2001:0db8::0:1] example.com");
        assert_eq!(keys, vec!["example.com", "corp:8080", "10.0.0.1", "[2001:db8::1]"]);
        assert!(!invalid);
        assert!(parsed_no_proxy_entries("10.0.0.0/8").1, "CIDR is refused");
        assert!(parsed_no_proxy_entries("10.0.0").1, "a name that parses as an IP is refused");
        assert_eq!(parsed_no_proxy_entries("a.com,*").0, vec!["*"]);
        assert_eq!(no_proxy_error("<local>"), "proxy_bypass_unsupported");
        assert!(effective_app_proxy("", "x").is_none());
        let bad = effective_app_proxy("ftp://x", "").unwrap();
        assert!(bad.invalid && bad.url == BLOCKING_PROXY_URL);
        assert_eq!(network_proxy_source("", "", &env(&[("HTTPS_PROXY", "http://e:1")])), "environment");
        assert_eq!(network_proxy_source("h:1", "", &Env::new()), "setting");
    }

    #[test]
    fn invalid_proxy_fails_closed() {
        let client = HttpClient::for_env(&env(&[("HTTPS_PROXY", "::not a url::")]));
        let err = client.execute(&Request::get("https://example.invalid/"), Duration::from_secs(1)).unwrap_err();
        assert_eq!(err.code, "ERR_INVALID_PROXY");
    }

    /// Loopback only: `hub.example` resolves to a local listener, the blocking
    /// proxy's name to a closed local port.
    #[test]
    fn an_async_client_follows_the_setting_and_fails_closed() {
        const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let get = |setting: (&str, &str), url: &str, port: u16| {
            let route = route_of_setting(effective_app_proxy(setting.0, setting.1).unwrap());
            let builder = reqwest::Client::builder()
                .resolve("hub.example", ([127, 0, 0, 1], port).into())
                .resolve("proxy.invalid", ([127, 0, 0, 1], 1).into());
            let client = build_async(&route, builder).unwrap();
            runtime.block_on(client.get(url).send()).map(|r| r.status().as_u16())
        };
        let port_of = |base: &str| base.rsplit(':').next().unwrap().parse::<u16>().unwrap();
        // Remote through the proxy; the bypass list and local hosts direct.
        let (proxy, seen) = redirect_server(vec![("http://hub.example:9/a", OK)], 1);
        assert_eq!(get((&proxy, ""), "http://hub.example:9/a", 9).unwrap(), 200);
        assert_eq!(seen.join().unwrap(), ["GET http://hub.example:9/a HTTP/1.1"]);
        let (hub, seen) = redirect_server(vec![("/b", OK)], 2);
        let port = port_of(&hub);
        let dead = "http://127.0.0.1:1";
        assert_eq!(get((dead, "hub.example"), &format!("http://hub.example:{port}/b"), port).unwrap(), 200);
        assert_eq!(get((dead, ""), &format!("{hub}/b"), port).unwrap(), 200);
        assert_eq!(seen.join().unwrap().len(), 2);
        // An invalid setting blocks: the listener is up, and never asked.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(get(("ftp://x", ""), &format!("http://hub.example:{port}/c"), port).is_err());
        assert!(listener.accept().is_err(), "an invalid proxy setting went direct");
    }

    #[test]
    fn proxy_in_use_follows_the_route() {
        let off = || SystemProxy::default();
        let url = "https://ping0.cc/geo";
        let cfg = |https: &str, no: &str| ProxyConfig {
            http_proxy: String::new(),
            https_proxy: https.into(),
            no_proxy: no.into(),
        };
        // Credentials never leave the URL.
        let p = proxy_in_use(&Route::Env(cfg("http://user:p%40ss@proxy.test:8080", "")), url, &off);
        assert_eq!((p.source, p.address.as_deref()), (ProxySource::Environment, Some("proxy.test:8080")));
        assert!(!p.unusable && p.unused.is_none() && !format!("{p:?}").contains("user"));
        let p = proxy_in_use(&Route::App(cfg("http://127.0.0.1:10808", "")), url, &off);
        assert_eq!((p.source, p.address.as_deref()), (ProxySource::Setting, Some("127.0.0.1:10808")));
        assert_eq!(proxy_in_use(&Route::Env(cfg("127.0.0.1:7890", "")), url, &off).address.unwrap(), "127.0.0.1:7890");
        // A bypassed host goes direct.
        let p = proxy_in_use(&Route::App(cfg("http://127.0.0.1:1080", "ping0.cc")), url, &off);
        assert_eq!((p.address, p.unused), (None, Some(UnusedProxy::Bypassed("127.0.0.1:1080".into()))));
        // SOCKS from the environment is taken, and fails: no `socks` feature.
        let p = proxy_in_use(&Route::Env(cfg("socks5h://u:p@127.0.0.1", "")), url, &off);
        assert_eq!((p.address.as_deref(), p.unusable), (Some("127.0.0.1:1080"), true));
        // An invalid setting blocks.
        let p = proxy_in_use(&Route::App(cfg(BLOCKING_PROXY_URL, "")), url, &off);
        assert_eq!((p.address, p.unusable), (None, true));
        // HTTPS requests skip a proxy for plain HTTP only.
        let only_http = ProxyConfig { http_proxy: "http://h:1".into(), ..Default::default() };
        assert_eq!(proxy_in_use(&Route::Env(only_http), url, &off).address, None);
    }

    #[test]
    fn an_unused_system_proxy_is_named() {
        let on = |s: &str| Some(s.to_string());
        assert_eq!(system_unused(&SystemProxy::default(), true), None);
        let socks = SystemProxy { socks: on("127.0.0.1:1080"), automatic: true, ..Default::default() };
        assert_eq!(system_unused(&socks, true), Some(UnusedProxy::Socks("127.0.0.1:1080".into())));
        let pac = SystemProxy { automatic: true, ..Default::default() };
        assert_eq!(system_unused(&pac, true), Some(UnusedProxy::Automatic));
        let http = SystemProxy { http: on("127.0.0.1:80"), ..Default::default() };
        assert_eq!(system_unused(&http, true), Some(UnusedProxy::HttpOnly("127.0.0.1:80".into())));
        let https = SystemProxy { https: on("127.0.0.1:81"), ..Default::default() };
        assert_eq!(system_unused(&https, true), Some(UnusedProxy::Bypassed("127.0.0.1:81".into())));
    }

    #[test]
    fn proxy_addresses_drop_everything_else() {
        assert_eq!(proxy_address("http://u:p@[::1]:7890/path?token=x").as_deref(), Some("[::1]:7890"));
        assert_eq!(proxy_address("https://proxy.test").as_deref(), Some("proxy.test:443"));
        assert_eq!(proxy_address("'socks5://127.0.0.1:1080'").as_deref(), Some("127.0.0.1:1080"));
        assert_eq!(proxy_address("u:p@proxy.test:3128").as_deref(), Some("proxy.test:3128"));
        assert_eq!(proxy_address("::not a url::"), None);
    }

    #[test]
    fn a_long_body_is_refused() {
        const BODY: &str = "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nabcdef";
        let (base, server) = redirect_server(vec![("/b", BODY)], 2);
        let client = HttpClient::direct();
        let get = |cap| client.execute(&Request::get(format!("{base}/b")).max_body(cap), Duration::from_secs(5));
        assert_eq!(get(6).unwrap().text(), "abcdef");
        assert_eq!(get(5).unwrap_err().code, RESPONSE_TOO_LARGE);
        server.join().unwrap();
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
    /// A loopback server answering each path from `routes` (one request per
    /// connection); returns its base URL and the request lines it saw.
    fn redirect_server(
        routes: Vec<(&'static str, &'static str)>,
        connections: usize,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let mut seen = Vec::new();
            for _ in 0..connections {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let line = request.lines().next().unwrap_or("").to_string();
                let path = line.split(' ').nth(1).unwrap_or("").to_string();
                let answer = routes
                    .iter()
                    .find(|(p, _)| *p == path)
                    .map(|(_, a)| *a)
                    .unwrap_or("HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                stream.write_all(answer.as_bytes()).unwrap();
                seen.push(line);
            }
            seen
        });
        (base, handle)
    }

    const REDIRECT: &str = "HTTP/1.1 302 Found\r\nLocation: /final\r\nSet-Cookie: a=1; Path=/\r\nSet-Cookie: b=2; HttpOnly\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const FINAL: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";

    #[test]
    fn redirect_follow_walks_to_target() {
        let (base, server) = redirect_server(vec![("/start", REDIRECT), ("/final", FINAL)], 2);
        let client = HttpClient::direct();
        let r = client.execute(&Request::get(format!("{base}/start")), Duration::from_secs(5)).unwrap();
        assert_eq!((r.status, r.text().as_str()), (200, "ok"));
        let seen = server.join().unwrap();
        assert_eq!(seen, vec!["GET /start HTTP/1.1".to_string(), "GET /final HTTP/1.1".to_string()]);
    }

    #[test]
    fn redirect_manual_returns_hop_with_location_and_cookies() {
        let (base, server) = redirect_server(vec![("/start", REDIRECT)], 1);
        let client = HttpClient::direct();
        let request = Request::get(format!("{base}/start")).manual_redirect();
        let r = client.execute(&request, Duration::from_secs(5)).unwrap();
        assert_eq!(r.status, 302);
        assert_eq!(r.header("location"), Some("/final"));
        assert_eq!(r.header_values("set-cookie"), vec!["a=1; Path=/", "b=2; HttpOnly"]);
        assert_eq!(server.join().unwrap().len(), 1);
        // The follow client is still the default afterwards.
        let (base, server) = redirect_server(vec![("/start", REDIRECT), ("/final", FINAL)], 2);
        assert_eq!(client.execute(&Request::get(format!("{base}/start")), Duration::from_secs(5)).unwrap().status, 200);
        server.join().unwrap();
    }

    #[test]
    fn redirect_error_fails_and_non_redirects_pass() {
        let (base, server) = redirect_server(vec![("/start", REDIRECT), ("/final", FINAL)], 2);
        let observer = ProbeObserver::new();
        let http = ProbeHttp::new(Arc::new(HttpClient::direct()), CancelToken::new(), observer.clone(), None);
        let e = http.send(Request::get(format!("{base}/start")).error_on_redirect()).unwrap_err();
        assert_eq!((e.status.as_str(), e.code.as_str()), ("unavailable", ""));
        assert!(observer.snapshot().http_statuses.is_empty());
        let r = http.send(Request::get(format!("{base}/final")).error_on_redirect()).unwrap();
        assert_eq!(r.status, 200);
        server.join().unwrap();
    }

    #[test]
    fn fixture_transport_honours_redirect_error() {
        let fixtures = FixtureTransport::new();
        fixtures
            .respond("https://a.test/r", Ok(Response::new(307, vec![("Location".into(), "/x".into())], Vec::new())));
        let r = fixtures.execute(&Request::get("https://a.test/r").manual_redirect(), Duration::from_secs(1)).unwrap();
        assert_eq!(r.status, 307);
        let e = fixtures.execute(&Request::get("https://a.test/r").error_on_redirect(), Duration::from_secs(1));
        assert_eq!(e.unwrap_err().message, "unexpected redirect");
    }
}
