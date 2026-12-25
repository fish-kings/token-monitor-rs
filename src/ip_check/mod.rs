//! The IP check behind the Dashboard's "IP 检测" tab (a feature of this
//! rewrite; upstream has none): which address this Mac's requests leave from,
//! what is known about it, and the proxy they go through.
//!
//! Each check asks ping0.cc for the address and its Chinese location. The
//! details come from ip.net.coffee, and only when they are due
//! ([`IpCheck::wants_lookup`]). [`model`] reads and judges the answers; the
//! page is `dashboard/ip_check.rs`.

pub mod model;
pub mod regions;

use std::net::IpAddr;
use std::time::Duration;

use gpui_kit::Task;
use tm_limits::ProbeError;
use tm_limits::error::REQUEST_TIMEOUT;
use tm_limits::http::{
    FixtureTransport, HttpClient, ProxyInUse, ProxySource, RESPONSE_TOO_LARGE, Request, Response, Transport,
    UnusedProxy,
};

use model::{Chip, Geo, Lookup, LookupError, Text, Tone};

/// The choices of the interval select, in milliseconds; 0 is off.
pub const INTERVALS_MS: [u64; 6] = [10_000, 30_000, 60_000, 300_000, 600_000, 0];
pub const DEFAULT_INTERVAL_MS: u64 = 30_000;
/// The lookup is served with `max-age=600`.
const DETAILS_MAX_AGE_MS: i64 = 600_000;

const GEO_URL: &str = "https://ping0.cc/geo";
const GEO_HOST: &str = "ping0.cc";
const DETAILS_HOST: &str = "ip.net.coffee";
/// Says nothing about this app or its user.
const USER_AGENT: &str = "Mozilla/5.0";
const TIMEOUT_MS: u64 = 12_000;
/// The real answers are a few KiB.
const MAX_BODY: usize = 256 * 1024;

/// A saved interval; an unknown one is the default.
pub fn normalize_interval(ms: Option<u64>) -> u64 {
    ms.filter(|ms| INTERVALS_MS.contains(ms)).unwrap_or(DEFAULT_INTERVAL_MS)
}

fn lookup_url(ip: IpAddr) -> String {
    // `encodeURIComponent`
    format!("https://{DETAILS_HOST}/api/ip/lookup/{}", ip.to_string().replace(':', "%3A"))
}

fn radar_url(asn: u32) -> String {
    format!("https://{DETAILS_HOST}/api/ipv2/radar/{asn}")
}

// ---------------------------------------------------------------- requests

/// Why a request brought nothing.
#[derive(Debug, Clone, PartialEq)]
pub struct CheckError {
    pub host: &'static str,
    pub problem: Problem,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Problem {
    Timeout,
    /// No connection, with the platform's code when there is one.
    Network(String),
    Http(u16),
    /// Not the expected text or JSON, such as a challenge page.
    Unexpected,
    /// The configured proxy is invalid or of a kind this app cannot use.
    Proxy,
    Server(String),
}

impl CheckError {
    fn new(host: &'static str, problem: Problem) -> Self {
        Self { host, problem }
    }

    fn from_probe(host: &'static str, error: &ProbeError) -> Self {
        let problem = match error.code.as_str() {
            REQUEST_TIMEOUT => Problem::Timeout,
            "ERR_INVALID_PROXY" => Problem::Proxy,
            RESPONSE_TOO_LARGE => Problem::Unexpected,
            code => Problem::Network(code.to_string()),
        };
        Self::new(host, problem)
    }

    /// `ping0.cc：请求超时`
    pub fn text(&self) -> Text {
        let reason = match &self.problem {
            Problem::Timeout => Text::Key("ipCheck.error.timeout"),
            Problem::Network(code) if code.is_empty() => Text::Key("ipCheck.error.network"),
            Problem::Network(code) => Text::With("ipCheck.error.networkCode", vec![("code", Text::Raw(code.clone()))]),
            Problem::Http(status) => Text::With("ipCheck.error.http", vec![("status", Text::Raw(status.to_string()))]),
            Problem::Unexpected => Text::Key("ipCheck.error.unexpected"),
            Problem::Proxy => Text::Key("ipCheck.error.proxy"),
            Problem::Server(message) => Text::Raw(message.chars().take(160).collect()),
        };
        Text::With("ipCheck.error.at", vec![("host", Text::Raw(self.host.into())), ("reason", reason)])
    }
}

fn get(transport: &dyn Transport, host: &'static str, url: &str, accept: &str) -> Result<Response, CheckError> {
    let request = Request::get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", accept)
        .timeout_ms(TIMEOUT_MS)
        .max_body(MAX_BODY)
        .error_on_redirect();
    let response = transport
        .execute(&request, Duration::from_millis(TIMEOUT_MS))
        .map_err(|error| CheckError::from_probe(host, &error))?;
    if response.ok() { Ok(response) } else { Err(CheckError::new(host, Problem::Http(response.status))) }
}

pub fn fetch_geo(transport: &dyn Transport) -> Result<Geo, CheckError> {
    let response = get(transport, GEO_HOST, GEO_URL, "text/plain, */*")?;
    model::parse_geo(&response.text()).ok_or(CheckError::new(GEO_HOST, Problem::Unexpected))
}

fn json_error(error: LookupError) -> CheckError {
    CheckError::new(
        DETAILS_HOST,
        match error {
            LookupError::NotJson => Problem::Unexpected,
            LookupError::Server(message) => Problem::Server(message),
        },
    )
}

pub fn fetch_lookup(transport: &dyn Transport, ip: IpAddr) -> Result<Lookup, CheckError> {
    let response = get(transport, DETAILS_HOST, &lookup_url(ip), "application/json")?;
    model::parse_lookup(&response.body).map_err(json_error)
}

/// The network's human share in percent; `Ok(None)` when it has no figures.
pub fn fetch_radar(transport: &dyn Transport, asn: u32) -> Result<Option<f64>, CheckError> {
    let response = get(transport, DETAILS_HOST, &radar_url(asn), "application/json")?;
    model::parse_radar(&response.body).map_err(json_error)
}

/// The transport for one check and the proxy it uses. The demo's answers
/// come from a fixture and reach no network.
pub fn connect(demo: bool) -> (Box<dyn Transport>, ProxyInUse) {
    if demo {
        return (Box::new(demo_transport()), demo_proxy());
    }
    let (client, proxy) = HttpClient::one_shot(&tm_limits::process_env(), USER_AGENT, GEO_URL);
    (Box::new(client), proxy)
}

/// The 代理状态 chip and the 代理地址 beside it: the proxy these requests
/// take, or one that is on but that they do not take.
pub fn proxy_rows(proxy: &ProxyInUse) -> (Chip, Text) {
    let chip = |key, tone, tip| Chip { tip: Some(Text::Key(tip)), ..Chip::new(key, tone) };
    let address = |address: &Option<String>| Text::Raw(address.clone().unwrap_or_else(|| "-".into()));
    if proxy.unusable {
        return (chip("ipCheck.proxy.unusable", Tone::Bad, "ipCheck.proxy.unusable.tip"), address(&proxy.address));
    }
    if proxy.address.is_some() {
        let tip = match proxy.source {
            ProxySource::Setting => "ipCheck.proxy.source.setting",
            ProxySource::Environment => "ipCheck.proxy.source.env",
            ProxySource::System => "ipCheck.proxy.source.system",
        };
        return (chip("ipCheck.proxy.on", Tone::Ok, tip), address(&proxy.address));
    }
    let unused = |tip| chip("ipCheck.proxy.unused", Tone::Warn, tip);
    match &proxy.unused {
        Some(UnusedProxy::Bypassed(at)) => (unused("ipCheck.proxy.unused.bypassed"), Text::Raw(at.clone())),
        Some(UnusedProxy::Socks(at)) => (unused("ipCheck.proxy.unused.socks"), Text::Raw(at.clone())),
        Some(UnusedProxy::HttpOnly(at)) => (unused("ipCheck.proxy.unused.httpOnly"), Text::Raw(at.clone())),
        Some(UnusedProxy::Automatic) => (unused("ipCheck.proxy.unused.auto"), Text::Key("ipCheck.proxy.auto")),
        None => (Chip::new("ipCheck.proxy.off", Tone::Neutral), Text::Raw("-".into())),
    }
}

const DEMO_LOOKUP: &str = include_str!("fixture.json");
const DEMO_GEO: &str = "203.0.113.56\n美国 加利福尼亚州 洛杉矶 — EXAMPLE\nAS64500\nEXAMPLE-US-CA\n";
const DEMO_RADAR: &str = r#"{"asn":64500,"ok":true,"human":31.34,"bot":68.66}"#;

fn demo_transport() -> FixtureTransport {
    let fixture = FixtureTransport::default();
    let lookup = lookup_url(IpAddr::from([203, 0, 113, 56]));
    for (url, body) in [(GEO_URL, DEMO_GEO), (&lookup, DEMO_LOOKUP), (&radar_url(64500), DEMO_RADAR)] {
        fixture.respond(url, Ok(Response::new(200, Vec::new(), body)));
    }
    fixture
}

fn demo_proxy() -> ProxyInUse {
    let address = Some("127.0.0.1:7890".to_string());
    ProxyInUse { source: ProxySource::System, address, unusable: false, unused: None }
}

// ------------------------------------------------------------------- state

/// What is known about one address.
#[derive(Debug, Clone, PartialEq)]
pub struct Details {
    pub ip: IpAddr,
    /// The ASN ping0 named when they were fetched: a new one makes them old.
    geo_asn: Option<u32>,
    pub lookup: Lookup,
    /// The measured human share: not known yet, or `Some(None)` without
    /// figures (then it is estimated).
    pub radar: Option<Option<f64>>,
    radar_due: bool,
    fetched_at: i64,
}

/// A check in flight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    id: u64,
    manual: bool,
}

/// The page's state. Times are wall-clock milliseconds, so sleep counts.
#[derive(Default)]
pub struct IpCheck {
    /// The last answer from ping0, and when it came.
    pub geo: Option<(Geo, i64)>,
    pub proxy: Option<ProxyInUse>,
    pub details: Option<Details>,
    pub geo_error: Option<CheckError>,
    pub details_error: Option<CheckError>,
    /// When ping0 last answered or failed to.
    pub checked_at: Option<i64>,
    run: Option<Run>,
    last_id: u64,
    started_at: Option<i64>,
    /// The requests of the check in flight; dropping it sends no more.
    pub task: Option<Task<()>>,
    /// The timer while the tab shows.
    pub poller: Option<Task<()>>,
    /// The copy button pressed last, until its feedback ends.
    pub copied: Option<(&'static str, Task<()>)>,
}

impl IpCheck {
    pub fn checking(&self) -> bool {
        self.run.is_some()
    }

    /// A check the user asked for is running.
    pub fn checking_manually(&self) -> bool {
        self.run.is_some_and(|run| run.manual)
    }

    /// The details of the address shown; never those of another one.
    pub fn current_details(&self) -> Option<&Details> {
        let (geo, _) = self.geo.as_ref()?;
        self.details.as_ref().filter(|d| d.ip == geo.ip)
    }

    /// How long until the next automatic check; `None` when there is none.
    /// With the interval off, only a page with nothing on it checks.
    pub fn due_in(&self, interval_ms: u64, now: i64) -> Option<Duration> {
        let Some(started) = self.started_at else { return Some(Duration::ZERO) };
        if interval_ms == 0 {
            return None;
        }
        // A clock set back does not hold the next check up.
        let age = u64::try_from(now - started).unwrap_or(u64::MAX);
        Some(Duration::from_millis(interval_ms.saturating_sub(age)))
    }

    /// Starts a check and names it, unless one runs already. A manual check
    /// takes over from an automatic one.
    pub fn begin(&mut self, manual: bool, now: i64) -> Option<u64> {
        if self.run.is_some_and(|run| run.manual || !manual) {
            return None;
        }
        self.last_id += 1;
        self.run = Some(Run { id: self.last_id, manual });
        self.started_at = Some(now);
        Some(self.last_id)
    }

    fn is_current(&self, id: u64) -> bool {
        self.run.is_some_and(|run| run.id == id)
    }

    fn finish(&mut self) {
        self.run = None;
    }

    /// Whether the details of `geo` have to be fetched.
    fn wants_lookup(&self, geo: &Geo, manual: bool, now: i64) -> bool {
        let Some(d) = &self.details else { return true };
        manual
            || self.details_error.is_some()
            || d.ip != geo.ip
            || d.geo_asn != geo.asn
            || !(0..DETAILS_MAX_AGE_MS).contains(&(now - d.fetched_at))
    }

    /// Takes ping0's answer. Returns whether to look the address up.
    pub fn geo_done(
        &mut self,
        id: u64,
        proxy: ProxyInUse,
        answer: Result<Geo, CheckError>,
        now: i64,
    ) -> Option<IpAddr> {
        let run = self.run.filter(|run| run.id == id)?;
        self.proxy = Some(proxy);
        self.checked_at = Some(now);
        match answer {
            Ok(geo) => {
                let lookup = self.wants_lookup(&geo, run.manual, now).then_some(geo.ip);
                if self.geo.as_ref().is_some_and(|(old, _)| old.ip != geo.ip) {
                    // It was about the other address.
                    self.details_error = None;
                }
                self.geo = Some((geo, now));
                self.geo_error = None;
                lookup
            }
            Err(error) => {
                self.geo_error = Some(error);
                self.finish();
                None
            }
        }
    }

    pub fn lookup_done(&mut self, id: u64, answer: Result<Lookup, CheckError>, now: i64) {
        let (true, Some((geo, _))) = (self.is_current(id), &self.geo) else { return };
        match answer {
            Ok(lookup) => {
                // Until its new figures come, a known network keeps the old ones.
                let known = self.details.take().filter(|d| d.lookup.asn == lookup.asn).and_then(|d| d.radar);
                let radar_due = lookup.asn.is_some();
                self.details = Some(Details {
                    ip: geo.ip,
                    geo_asn: geo.asn,
                    radar: if radar_due { known } else { Some(None) },
                    radar_due,
                    lookup,
                    fetched_at: now,
                });
                self.details_error = None;
            }
            Err(error) => self.details_error = Some(error),
        }
    }

    /// The network whose human share has to be fetched to complete check
    /// `id`, which ends here when there is none.
    pub fn radar_wanted(&mut self, id: u64) -> Option<u32> {
        if !self.is_current(id) {
            return None;
        }
        let asn = self.current_details().filter(|d| d.radar_due).and_then(|d| d.lookup.asn);
        if asn.is_none() || self.details_error.is_some() {
            self.finish();
            return None;
        }
        asn
    }

    pub fn radar_done(&mut self, id: u64, answer: Result<Option<f64>, CheckError>) {
        if !self.is_current(id) {
            return;
        }
        if let Some(d) = &mut self.details {
            match answer {
                Ok(human) => {
                    d.radar = Some(human);
                    d.radar_due = false;
                }
                // The estimate stands in; the next check asks again.
                Err(_) => d.radar = d.radar.or(Some(None)),
            }
        }
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEMO_IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 56));

    /// One whole check against `transport`, as the page runs it. Returns the
    /// URLs it asked for.
    fn check(state: &mut IpCheck, fixture: &FixtureTransport, manual: bool, now: i64) -> Vec<String> {
        fixture.requests.lock().unwrap().clear();
        let id = state.begin(manual, now).unwrap();
        if let Some(ip) = state.geo_done(id, demo_proxy(), fetch_geo(fixture), now) {
            state.lookup_done(id, fetch_lookup(fixture, ip), now);
        }
        if let Some(asn) = state.radar_wanted(id) {
            state.radar_done(id, fetch_radar(fixture, asn));
        }
        assert!(!state.checking());
        let seen = fixture.requests.lock().unwrap();
        for request in seen.iter() {
            assert_eq!(request.max_body, Some(MAX_BODY));
            let names: Vec<_> = request.headers.iter().map(|(name, _)| name.as_str()).collect();
            assert_eq!(names, ["User-Agent", "Accept"]);
        }
        seen.iter().map(|r| r.url.trim_start_matches("https://").to_string()).collect()
    }

    fn answer(url: &str, status: u16, body: &str) -> FixtureTransport {
        let fixture = FixtureTransport::default();
        fixture.respond(url, Ok(Response::new(status, Vec::new(), body)));
        fixture
    }

    const GEO: &str = "ping0.cc/geo";
    const LOOKUP: &str = "ip.net.coffee/api/ip/lookup/203.0.113.56";
    const RADAR: &str = "ip.net.coffee/api/ipv2/radar/64500";

    #[::core::prelude::v1::test]
    fn a_check_fetches_only_what_is_due() {
        let fixture = demo_transport();
        let mut state = IpCheck::default();
        assert_eq!(check(&mut state, &fixture, false, 0), [GEO, LOOKUP, RADAR]);
        assert_eq!(state.current_details().unwrap().radar, Some(Some(31.34)));
        assert_eq!(check(&mut state, &fixture, false, 30_000), [GEO]);
        assert_eq!(check(&mut state, &fixture, false, 599_999), [GEO]);
        assert_eq!(check(&mut state, &fixture, false, 600_000), [GEO, LOOKUP, RADAR]);
        assert_eq!(check(&mut state, &fixture, true, 601_000), [GEO, LOOKUP, RADAR]);
        assert_eq!(check(&mut state, &fixture, false, 602_000), [GEO]);
        // The same address in another network.
        let moved = demo_transport();
        moved.respond(GEO_URL, Ok(Response::new(200, Vec::new(), "203.0.113.56\n美国\nAS64501")));
        assert_eq!(check(&mut state, &moved, false, 603_000), [GEO]);
        assert_eq!(check(&mut state, &moved, false, 604_000), [GEO, LOOKUP, RADAR]);
    }

    #[::core::prelude::v1::test]
    fn failures_keep_the_last_result() {
        let mut state = IpCheck::default();
        // Geo alone: the address shows, the lookup is tried again.
        let geo_only = answer(GEO_URL, 200, DEMO_GEO);
        assert_eq!(check(&mut state, &geo_only, false, 0), [GEO, LOOKUP]);
        assert_eq!(state.geo.as_ref().unwrap().0.ip, DEMO_IP);
        assert!(state.current_details().is_none());
        assert_eq!(state.details_error.as_ref().unwrap().host, DETAILS_HOST);
        assert_eq!(check(&mut state, &geo_only, false, 1), [GEO, LOOKUP]);
        assert_eq!(check(&mut state, &demo_transport(), false, 2), [GEO, LOOKUP, RADAR]);
        assert_eq!(state.details_error, None);
        // A challenge page instead of the address.
        let page = answer(GEO_URL, 200, "<!DOCTYPE html><title>Just a moment</title>");
        assert_eq!(check(&mut state, &page, false, 3), [GEO]);
        assert_eq!(state.geo_error, Some(CheckError::new(GEO_HOST, Problem::Unexpected)));
        assert!(state.current_details().is_some());
        assert_eq!((state.geo.as_ref().unwrap().1, state.checked_at), (2, Some(3)));
        // Details fail for the same address: the old ones stay.
        assert_eq!(check(&mut state, &geo_only, true, 4), [GEO, LOOKUP]);
        assert!(state.details_error.is_some() && state.current_details().is_some());
        // Another address: they are not its details.
        let other = answer(GEO_URL, 200, "198.51.100.7\n日本\nAS64502");
        assert_eq!(check(&mut state, &other, false, 5).len(), 2);
        assert!(state.current_details().is_none());
    }

    #[::core::prelude::v1::test]
    fn without_figures_the_share_is_estimated() {
        let with_radar = |status, body: &str| {
            let fixture = FixtureTransport::default();
            fixture.respond(GEO_URL, Ok(Response::new(200, Vec::new(), DEMO_GEO)));
            fixture.respond(&lookup_url(DEMO_IP), Ok(Response::new(200, Vec::new(), DEMO_LOOKUP)));
            fixture.respond(&radar_url(64500), Ok(Response::new(status, Vec::new(), body)));
            fixture
        };
        // "No figures" is an answer; a failure is asked again.
        let mut state = IpCheck::default();
        assert_eq!(check(&mut state, &with_radar(200, r#"{"ok":false}"#), false, 0).len(), 3);
        assert_eq!(state.current_details().unwrap().radar, Some(None));
        assert_eq!(check(&mut state, &demo_transport(), false, 1), [GEO]);
        let mut state = IpCheck::default();
        assert_eq!(check(&mut state, &with_radar(502, ""), false, 0).len(), 3);
        assert_eq!(state.current_details().unwrap().radar, Some(None));
        assert_eq!(check(&mut state, &demo_transport(), false, 1), [GEO, RADAR]);
        assert_eq!(state.current_details().unwrap().radar, Some(Some(31.34)));
    }

    #[::core::prelude::v1::test]
    fn checks_do_not_overlap() {
        let mut state = IpCheck::default();
        let geo = || fetch_geo(&demo_transport());
        let first = state.begin(false, 0).unwrap();
        assert_eq!(state.begin(false, 1), None);
        // A press takes over; the old answer is dropped.
        let manual = state.begin(true, 2).unwrap();
        assert_eq!(state.begin(true, 3), None);
        assert_eq!(state.geo_done(first, demo_proxy(), geo(), 4), None);
        assert!(state.geo.is_none() && state.proxy.is_none() && state.checking());
        state.lookup_done(first, fetch_lookup(&demo_transport(), DEMO_IP), 4);
        assert_eq!((state.details.is_none(), state.radar_wanted(first)), (true, None));
        assert_eq!(state.geo_done(manual, demo_proxy(), geo(), 5), Some(DEMO_IP));
    }

    #[::core::prelude::v1::test]
    fn proxy_state_and_address() {
        let rows = |address: Option<&str>, unusable, unused| {
            let address = address.map(str::to_string);
            let (chip, at) = proxy_rows(&ProxyInUse { source: ProxySource::System, address, unusable, unused });
            (chip.text.show_in("zh-CN").to_string(), at.show_in("zh-CN").to_string(), chip.tip.is_some())
        };
        let shown = |state: &str, at: &str, tip| (state.to_string(), at.to_string(), tip);
        assert_eq!(rows(Some("127.0.0.1:7890"), false, None), shown("开启", "127.0.0.1:7890", true));
        assert_eq!(rows(None, false, None), shown("未开启", "-", false));
        assert_eq!(rows(Some("127.0.0.1:1080"), true, None), shown("无法使用", "127.0.0.1:1080", true));
        let socks = Some(UnusedProxy::Socks("127.0.0.1:1080".into()));
        assert_eq!(rows(None, false, socks), shown("开启 · 未使用", "127.0.0.1:1080", true));
        let automatic = Some(UnusedProxy::Automatic);
        assert_eq!(rows(None, false, automatic), shown("开启 · 未使用", "自动配置 (PAC)", true));
    }

    #[::core::prelude::v1::test]
    fn when_the_next_check_is_due() {
        let mut state = IpCheck::default();
        let ms = Duration::from_millis;
        // Nothing yet: opening the page checks, whatever the interval.
        assert_eq!((state.due_in(30_000, 5), state.due_in(0, 5)), (Some(ms(0)), Some(ms(0))));
        state.begin(false, 1_000);
        assert_eq!(state.due_in(30_000, 11_000), Some(ms(20_000)));
        assert_eq!(state.due_in(10_000, 11_000), Some(ms(0)));
        assert_eq!(state.due_in(10_000, 999_000), Some(ms(0)));
        assert_eq!(state.due_in(10_000, 0), Some(ms(0)));
        assert_eq!(state.due_in(0, 999_000), None);
        assert_eq!([None, Some(0), Some(60_000), Some(7)].map(normalize_interval), [30_000, 0, 60_000, 30_000]);
    }

    #[::core::prelude::v1::test]
    fn errors_name_the_host_and_the_reason() {
        let text = |problem| CheckError::new(GEO_HOST, problem).text().show_in("zh-CN").to_string();
        assert_eq!(text(Problem::Timeout), "ping0.cc：请求超时");
        assert_eq!(text(Problem::Http(503)), "ping0.cc：服务器返回 HTTP 503");
        assert_eq!(text(Problem::Network("ECONNREFUSED".into())), "ping0.cc：网络连接失败 (ECONNREFUSED)");
        let refused = ProbeError::unavailable("x").with_code("ERR_INVALID_PROXY");
        assert_eq!(CheckError::from_probe(GEO_HOST, &refused).problem, Problem::Proxy);
        let page = fetch_geo(&answer(GEO_URL, 302, "")).unwrap_err();
        assert_eq!(page.problem, Problem::Network(String::new()));
        assert_eq!(lookup_url("2001:db8::1".parse().unwrap()), "https://ip.net.coffee/api/ip/lookup/2001%3Adb8%3A%3A1");
    }
}
