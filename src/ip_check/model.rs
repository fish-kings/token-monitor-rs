//! Reading the answers and judging them: the labels, thresholds and scores of
//! ip.net.coffee's own page (`ip-page.js` and its v2 layer), without its DOM.
//! Texts are message keys, so the rules hold in every language.

use std::net::IpAddr;

use gpui_kit::SharedString;
use serde_json::{Map, Value};

use super::regions;
use crate::i18n;

// ------------------------------------------------------------------ texts

/// A text to show: a message, or words from the server as they are.
#[derive(Debug, Clone, PartialEq)]
pub enum Text {
    Key(&'static str),
    With(&'static str, Vec<(&'static str, Text)>),
    Raw(String),
}

impl Text {
    pub fn show(&self) -> SharedString {
        self.show_in(i18n::resolved_language())
    }

    pub fn show_in(&self, locale: &str) -> SharedString {
        let translate = |key: &str, args: &[(&str, &str)]| i18n::translate(locale, key, args, None);
        match self {
            Text::Key(key) => translate(key, &[]),
            Text::With(key, args) => {
                let args: Vec<_> = args.iter().map(|(name, value)| (*name, value.show_in(locale))).collect();
                translate(key, &args.iter().map(|(name, value)| (*name, value.as_ref())).collect::<Vec<_>>())
            }
            Text::Raw(text) => text.clone().into(),
        }
    }
}

/// The colour family of a chip (`chip-ok`, `chip-warn`, …).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Info,
    Warn,
    /// Between a warning and an alarm (`中风险`, `机器偏多`).
    Alert,
    Bad,
    Neutral,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chip {
    pub text: Text,
    pub tone: Tone,
    /// Its ⓘ.
    pub tip: Option<Text>,
}

impl Chip {
    pub fn new(key: &'static str, tone: Tone) -> Self {
        Self { text: Text::Key(key), tone, tip: None }
    }
}

// ---------------------------------------------------------------- numbers

/// `parseFloat(text)`: the number a text starts with (`0.0015 (Low)`).
pub fn leading_number(text: &str) -> Option<f64> {
    let text = text.trim_start();
    let bytes = text.as_bytes();
    let digits = |from: usize| bytes[from..].iter().take_while(|b| b.is_ascii_digit()).count();
    let mut end = digits(0);
    if bytes.get(end) == Some(&b'.') {
        let decimals = digits(end + 1);
        if decimals > 0 {
            end += 1 + decimals;
        }
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) && end > 0 {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = digits((end + 1 + sign).min(bytes.len()));
        if exponent > 0 {
            end += 1 + sign + exponent;
        }
    }
    text[..end].parse().ok()
}

/// `value.toFixed(digits)`: unlike `format!`, a tie rounds up.
pub fn to_fixed(value: f64, digits: usize) -> String {
    let scale = 10f64.powi(digits as i32);
    let scaled = value.abs() * scale;
    // A tie needs a binary fraction of `digits + 1` places to be exact.
    let exact = (value * 2f64.powi(digits as i32 + 1)).fract() == 0.;
    if exact && scaled.fract() == 0.5 {
        return format!("{:.digits$}", (scaled + 0.5).trunc() / scale * value.signum());
    }
    format!("{value:.digits$}")
}

/// `roundHalfUp(x)`
fn round_half_up(x: f64) -> f64 {
    (x + 0.5).floor()
}

// ---------------------------------------------------------------- answers

/// `https://ping0.cc/geo`: IP, Chinese address, ASN, organisation, a line each.
#[derive(Debug, Clone, PartialEq)]
pub struct Geo {
    pub ip: IpAddr,
    /// As delivered: `美国 加利福尼亚州 洛杉矶 — DMIT`. May be empty.
    pub address: String,
    pub asn: Option<u32>,
}

/// `None` unless the first line is an address: a challenge page is not one.
pub fn parse_geo(body: &str) -> Option<Geo> {
    let mut lines = body.trim_start_matches('\u{feff}').trim_start().lines().map(str::trim);
    let ip = lines.next()?.parse().ok()?;
    let line = |text: Option<&str>| -> String {
        text.unwrap_or_default().chars().filter(|c| !c.is_control()).take(200).collect()
    };
    let address = line(lines.next());
    let asn = lines.next().and_then(parse_asn);
    Some(Geo { ip, address, asn })
}

fn parse_asn(text: &str) -> Option<u32> {
    let text = text.trim();
    let digits = text.get(..2).filter(|p| p.eq_ignore_ascii_case("as")).map_or(text, |_| &text[2..]);
    digits.trim().parse().ok().filter(|asn| *asn > 0)
}

/// `intelligence.threats[]`
#[derive(Debug, Clone, PartialEq)]
pub struct Threat {
    pub label: String,
    pub severity: String,
}

/// `/api/ip/lookup/<ip>`. Every field may be missing; an empty text counts
/// as missing.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lookup {
    pub is_bogon: bool,
    pub bogon_reason: Option<String>,
    pub bogon_rfc: Option<String>,
    pub is_public_service: bool,
    pub is_datacenter: bool,
    pub is_abuser: bool,
    pub is_mobile: bool,
    /// `Some(false)` is "not detected", `None` is "no data".
    pub is_vpn: Option<bool>,
    pub is_proxy: Option<bool>,
    pub is_tor: Option<bool>,
    pub is_crawler: Option<bool>,
    pub company_type: Option<String>,
    pub company_name: Option<String>,
    pub datacenter_name: Option<String>,
    pub isp: Option<String>,
    pub asn: Option<u32>,
    pub asname: Option<String>,
    pub as_organization: Option<String>,
    pub asn_kind: Option<String>,
    pub asn_tbps: Option<String>,
    pub asn_ipv4_count: Option<u64>,
    pub asn_allocated: Option<String>,
    pub country: Option<String>,
    pub country_code: String,
    pub registered_country: Option<String>,
    pub registered_country_code: String,
    pub rdns: Option<String>,
    pub rpki_status: Option<String>,
    pub trust_score: Option<f64>,
    pub abuser_score: Option<f64>,
    pub intel_company_type: Option<String>,
    pub intel_abuser_level: Option<String>,
    pub intel_abuser_score: Option<f64>,
    /// `rep_threat`, else `httpbl_threat` (0–255).
    pub honeypot: Option<f64>,
    pub threats: Vec<Threat>,
}

/// `d.error && !d.cidr`: the server's own words.
#[derive(Debug, Clone, PartialEq)]
pub enum LookupError {
    NotJson,
    Server(String),
}

fn text(map: &Map<String, Value>, key: &str) -> Option<String> {
    let text = match map.get(key)? {
        Value::String(s) => s.chars().filter(|c| !c.is_control()).collect::<String>(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn number(map: &Map<String, Value>, key: &str) -> Option<f64> {
    match map.get(key)? {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
    .filter(|n| n.is_finite())
}

fn flag(map: &Map<String, Value>, key: &str) -> Option<bool> {
    match map.get(key)? {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_f64().map(|n| n != 0.),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

pub fn parse_lookup(body: &[u8]) -> Result<Lookup, LookupError> {
    let Ok(Value::Object(d)) = serde_json::from_slice::<Value>(body) else { return Err(LookupError::NotJson) };
    if let (Some(error), None) = (text(&d, "error"), text(&d, "cidr")) {
        return Err(LookupError::Server(error));
    }
    let none = Map::new();
    let intel = d.get("intelligence").and_then(Value::as_object).unwrap_or(&none);
    let on = |key: &str| flag(&d, key).unwrap_or(false);
    let threats = intel.get("threats").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
    Ok(Lookup {
        is_bogon: on("is_bogon"),
        bogon_reason: text(&d, "bogon_reason"),
        bogon_rfc: text(&d, "bogon_rfc"),
        is_public_service: on("is_public_service"),
        is_datacenter: on("is_datacenter"),
        is_abuser: on("is_abuser"),
        is_mobile: on("is_mobile"),
        is_vpn: flag(&d, "is_vpn"),
        is_proxy: flag(&d, "is_proxy"),
        is_tor: flag(&d, "is_tor"),
        is_crawler: flag(&d, "is_crawler"),
        company_type: text(&d, "company_type"),
        company_name: text(&d, "company_name"),
        datacenter_name: text(&d, "datacenter_name"),
        isp: text(&d, "isp"),
        asn: text(&d, "asn").as_deref().and_then(parse_asn),
        asname: text(&d, "asname"),
        as_organization: text(&d, "asOrganization"),
        asn_kind: text(&d, "asn_kind"),
        asn_tbps: text(&d, "asn_tbps"),
        asn_ipv4_count: number(&d, "asn_ipv4_count").filter(|n| *n >= 1.).map(|n| n as u64),
        asn_allocated: text(&d, "asn_allocated"),
        country: text(&d, "country"),
        country_code: text(&d, "countryCode").unwrap_or_default().to_uppercase(),
        registered_country: text(&d, "registered_country"),
        registered_country_code: text(&d, "registered_country_code").unwrap_or_default().to_uppercase(),
        rdns: text(&d, "rdns"),
        rpki_status: text(&d, "rpki_status"),
        trust_score: number(&d, "trust_score"),
        abuser_score: text(&d, "abuser_score").as_deref().and_then(leading_number),
        intel_company_type: text(intel, "company_type"),
        intel_abuser_level: text(intel, "abuser_level"),
        intel_abuser_score: text(intel, "abuser_score_raw").as_deref().and_then(leading_number),
        honeypot: match text(intel, "rep_threat") {
            Some(_) => number(intel, "rep_threat"),
            None => number(intel, "httpbl_threat"),
        },
        threats: threats
            .iter()
            .filter_map(Value::as_object)
            .filter_map(|t| {
                Some(Threat { label: text(t, "label")?, severity: text(t, "severity").unwrap_or_default() })
            })
            .collect(),
    })
}

/// `/api/ipv2/radar/<asn>`: the human share in percent. `Ok(None)` when the
/// server has no numbers for this network.
pub fn parse_radar(body: &[u8]) -> Result<Option<f64>, LookupError> {
    let Ok(Value::Object(d)) = serde_json::from_slice::<Value>(body) else { return Err(LookupError::NotJson) };
    let human = number(&d, "human").filter(|h| (0. ..=100.).contains(h));
    Ok(human.filter(|_| flag(&d, "ok") == Some(true)))
}

// ------------------------------------------------------------------ rules

/// `tierOf(score)`
pub fn tier_of(score: Option<f64>) -> Chip {
    match score {
        None => Chip { text: Text::Raw("-".into()), tone: Tone::Neutral, tip: None },
        Some(s) if s >= 95. => Chip::new("ipCheck.tier.pristine", Tone::Ok),
        Some(s) if s >= 80. => Chip::new("ipCheck.tier.pure", Tone::Ok),
        Some(s) if s >= 50. => Chip::new("ipCheck.tier.good", Tone::Info),
        Some(s) if s >= 25. => Chip::new("ipCheck.tier.neutral", Tone::Warn),
        Some(_) => Chip::new("ipCheck.tier.suspicious", Tone::Bad),
    }
}

/// `abuserLevelLabel(level, score)`; the flag is its `risk`-free "very pure".
fn abuse_level(level: Option<&str>, score: Option<f64>) -> Chip {
    const VERY_HIGH: (&str, Tone) = ("ipCheck.level.veryHigh", Tone::Bad);
    const HIGH: (&str, Tone) = ("ipCheck.level.high", Tone::Bad);
    const MEDIUM: (&str, Tone) = ("ipCheck.level.medium", Tone::Alert);
    const PURE: (&str, Tone) = ("ipCheck.tier.pure", Tone::Ok);
    let (key, tone) = if let Some(n) = score {
        match n {
            n if n > 0.25 => VERY_HIGH,
            n if n > 0.05 => HIGH,
            n if n > 0.025 => MEDIUM,
            n if n > 0.01 => ("ipCheck.level.low", Tone::Warn),
            n if n > 0.003 => PURE,
            _ => ("ipCheck.tier.pristine", Tone::Ok),
        }
    } else {
        match level.unwrap_or_default().to_lowercase().as_str() {
            "very_high" | "veryhigh" => VERY_HIGH,
            "high" => HIGH,
            "elevated" => MEDIUM,
            "low" => PURE,
            _ => return Chip { text: Text::Raw("-".into()), tone: Tone::Neutral, tip: None },
        }
    };
    Chip::new(key, tone)
}

/// `httpblLevelLabel(raw)`: its label, colour and whether it is a risk.
fn honeypot_level(raw: Option<f64>) -> (&'static str, Tone, bool) {
    match raw {
        Some(v) if v > 100. => ("ipCheck.level.veryHigh", Tone::Bad, true),
        Some(v) if v > 50. => ("ipCheck.level.high", Tone::Bad, true),
        Some(v) if v > 25. => ("ipCheck.level.medium", Tone::Alert, true),
        Some(v) if v > 2. => ("ipCheck.level.low", Tone::Warn, true),
        Some(v) if v > 0. => ("ipCheck.level.veryLow", Tone::Ok, true),
        _ => ("ipCheck.tier.pure", Tone::Ok, false),
    }
}

/// `normalizeHttpblThreat(raw)`: 0–255 as 0–10.
fn normalize_honeypot(raw: f64) -> String {
    to_fixed((raw / 25.5).clamp(0., 10.), 2)
}

/// The number after `httpBL 威胁值` / `信誉 威胁值` in a threat's label.
fn honeypot_threat(label: &str) -> Option<f64> {
    let rest = match label.get(..6) {
        Some(head) if head.eq_ignore_ascii_case("httpBL") => &label[6..],
        _ => label.strip_prefix("信誉")?,
    };
    let digits = rest.trim_start().strip_prefix("威胁值")?.trim_start();
    let end = digits.find(|c: char| !c.is_ascii_digit()).unwrap_or(digits.len());
    digits[..end].parse().ok()
}

/// One of the three scene ratings.
#[derive(Debug, Clone, PartialEq)]
pub struct Scene {
    pub name: &'static str,
    /// 0–10.
    pub score: u8,
    /// The region has no access: no score at all.
    pub blocked: bool,
    pub verdict: &'static str,
    pub tip: Option<Text>,
}

/// The 场景评估 row.
#[derive(Debug, Clone, PartialEq)]
pub enum Scenes {
    /// `IPv6 地址暂不评估`
    Ipv6,
    /// TikTok, social media, AI apps.
    Rated(Box<[Scene; 3]>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SceneKind {
    Tiktok,
    Social,
    Ai,
}

impl SceneKind {
    /// `REGION`: (blocked, partial).
    fn regions(self) -> (&'static [&'static str], &'static [&'static str]) {
        match self {
            SceneKind::Tiktok => (&["CN", "HK", "IN", "IR", "AF", "KP", "JO", "SO", "SN", "KG", "UZ"], &[]),
            SceneKind::Social => (&["CN", "IR", "KP", "TM"], &["RU", "MM"]),
            SceneKind::Ai => (&["CN", "RU", "BY", "IR", "KP", "CU", "SY", "AF"], &["HK", "MO", "VE", "MM"]),
        }
    }

    /// `NOTE`
    fn note(self, cc: &str) -> Option<&'static str> {
        Some(match (self, cc) {
            (SceneKind::Tiktok, "HK") => "ipCheck.note.tiktok.hk",
            (SceneKind::Tiktok, "CN") => "ipCheck.note.tiktok.cn",
            (SceneKind::Tiktok, "IN") => "ipCheck.note.tiktok.in",
            (SceneKind::Social, "RU") => "ipCheck.note.social.ru",
            (SceneKind::Social, "MM") => "ipCheck.note.social.mm",
            (SceneKind::Social, "CN") => "ipCheck.note.social.cn",
            (SceneKind::Ai, "HK") => "ipCheck.note.ai.hk",
            (SceneKind::Ai, "MO") => "ipCheck.note.ai.mo",
            (SceneKind::Ai, "CN") => "ipCheck.note.ai.cn",
            (SceneKind::Ai, "VE") => "ipCheck.note.ai.ve",
            (SceneKind::Ai, "MM") => "ipCheck.note.ai.mm",
            _ => return None,
        })
    }
}

/// The human share of the traffic, in percent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Human {
    pub percent: f64,
    /// Guessed from the network type, not measured.
    pub estimated: bool,
}

impl Human {
    pub fn human_label(&self) -> String {
        format!("{}%", to_fixed(self.percent, 1))
    }

    pub fn bot_label(&self) -> String {
        format!("{}%", to_fixed(100. - self.percent, 1))
    }
}

/// The badge beside the human/bot bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Traffic {
    Service,
    Crawler,
    Human,
    Mixed,
    Bot,
}

/// `ASN 自报类型`
#[derive(Debug, Clone, PartialEq)]
pub struct AsnKind {
    pub raw: String,
    pub name: Option<&'static str>,
    pub residential: bool,
    /// The network calls itself residential or an ISP, the address is a
    /// data centre's.
    pub conflict: Option<Text>,
}

impl Lookup {
    fn crawler(&self) -> bool {
        self.is_crawler == Some(true)
    }

    fn vpn_like(&self) -> bool {
        [self.is_proxy, self.is_vpn, self.is_tor].contains(&Some(true))
    }

    /// `ccZh2(d.countryCode, d.country)`
    pub fn country_name(&self, locale: &str) -> String {
        regions::name(&self.country_code, self.country.as_deref().unwrap_or_default(), locale)
    }

    /// 原生 IP / 广播 IP; `None` when either country is unknown.
    pub fn nativity(&self, locale: &str) -> Option<Chip> {
        if self.is_public_service || self.country_code.is_empty() || self.registered_country_code.is_empty() {
            return None;
        }
        if self.country_code == self.registered_country_code {
            return Some(Chip::new("ipCheck.native", Tone::Ok));
        }
        let registered = self.registered_country.as_deref().unwrap_or_default();
        let registered = regions::name(&self.registered_country_code, registered, locale);
        Some(Chip {
            text: Text::With("ipCheck.broadcast", vec![("country", Text::Raw(registered.clone()))]),
            tone: Tone::Warn,
            tip: Some(Text::With(
                "ipCheck.broadcast.tip",
                vec![("registered", Text::Raw(registered)), ("country", Text::Raw(self.country_name(locale)))],
            )),
        })
    }

    /// The 标记 chips.
    pub fn marks(&self) -> Vec<Chip> {
        let is = |value: &Option<String>, kind: &str| value.as_deref() == Some(kind);
        let hosting = self.is_datacenter
            || is(&self.asn_kind, "hosting")
            || is(&self.asn_kind, "cdn")
            || is(&self.company_type, "hosting")
            || is(&self.intel_company_type, "hosting");
        let mut out = vec![if self.is_public_service {
            Chip::new("ipCheck.mark.anycast", Tone::Info)
        } else if hosting {
            Chip::new("ipCheck.mark.datacenter", Tone::Warn)
        } else {
            Chip::new("ipCheck.mark.residential", Tone::Ok)
        }];
        let others = [
            (self.is_vpn == Some(true), "ipCheck.mark.vpn", Tone::Warn),
            (self.is_proxy == Some(true), "ipCheck.mark.proxy", Tone::Warn),
            (self.is_tor == Some(true), "ipCheck.mark.tor", Tone::Bad),
            (self.crawler(), "ipCheck.mark.crawler", Tone::Info),
            (self.is_abuser, "ipCheck.mark.abuse", Tone::Warn),
            (self.is_mobile, "ipCheck.mark.mobile", Tone::Info),
        ];
        out.extend(others.into_iter().filter(|(on, ..)| *on).map(|(_, key, tone)| Chip::new(key, tone)));
        out
    }

    /// `formatCompanyType(d.company_type)`, with `（Mobile）` on a mobile ISP.
    /// The names are the site's own, English in every language.
    pub fn company_type_label(&self) -> String {
        let raw = self.company_type.as_deref().unwrap_or_default().to_lowercase();
        match raw.as_str() {
            "" => "-".into(),
            "isp" if self.is_mobile => "ISP (Mobile)".into(),
            "isp" => "ISP".into(),
            "anycast_dns" => "Anycast DNS".into(),
            // `_raw.charAt(0).toUpperCase()` also covers the rest of `_map`.
            _ => {
                let mut chars = raw.chars();
                chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
            }
        }
    }

    /// `humanAdjust(human ?? humanEstimate(d), d)`; `measured` is Radar's.
    pub fn human_share(&self, measured: Option<f64>) -> Human {
        let is = |value: &Option<String>, kind: &str| value.as_deref().is_some_and(|v| v.eq_ignore_ascii_case(kind));
        let hosting = is(&self.company_type, "hosting") || is(&self.asn_kind, "hosting") || is(&self.asn_kind, "cdn");
        let mut h = measured.unwrap_or(if self.is_public_service {
            2.
        } else if self.crawler() {
            6.
        } else if self.is_mobile || is(&self.asn_kind, "mobile") {
            93.
        } else if self.is_datacenter || hosting {
            18.
        } else if is(&self.company_type, "business") {
            65.
        } else {
            88.
        });
        if self.is_tor == Some(true) {
            h *= 0.4;
        } else if self.is_proxy == Some(true) || self.is_vpn == Some(true) {
            h *= 0.6;
        }
        if self.crawler() {
            h = h.min(h * 0.3 + 2.);
        }
        if self.is_abuser {
            h -= 5.;
        }
        Human { percent: h.clamp(1., 99.), estimated: measured.is_none() }
    }

    /// The badge (`syncHumanPill`): it follows the bar, except for the two
    /// that name what the address is.
    pub fn traffic(&self, human: Human) -> Traffic {
        if self.is_public_service {
            Traffic::Service
        } else if self.crawler() {
            Traffic::Crawler
        } else if human.percent >= 55. {
            Traffic::Human
        } else if human.percent >= 40. {
            Traffic::Mixed
        } else {
            Traffic::Bot
        }
    }

    /// `sceneScores(d)` as the cards show it; `None` leaves the row out.
    pub fn scenes(&self, ip: IpAddr, locale: &str) -> Option<Scenes> {
        if self.is_public_service {
            return None;
        }
        if ip.is_ipv6() {
            return Some(Scenes::Ipv6);
        }
        let base = round_half_up(self.trust_score? / 10.);
        let rate = |name, kind| self.scene(name, kind, base, locale);
        Some(Scenes::Rated(Box::new([
            rate("ipCheck.scene.tiktok", SceneKind::Tiktok),
            rate("ipCheck.scene.social", SceneKind::Social),
            rate("ipCheck.scene.ai", SceneKind::Ai),
        ])))
    }

    /// `calc(kind)`
    fn scene(&self, name: &'static str, kind: SceneKind, base: f64, locale: &str) -> Scene {
        let ai = kind == SceneKind::Ai;
        let cc = self.country_code.as_str();
        let known = !cc.is_empty() && !self.registered_country_code.is_empty();
        let native = known && cc == self.registered_country_code;
        let broadcast = known && !native;
        let is = |value: &Option<String>, what: &str| value.as_deref() == Some(what);
        let datacenter = self.is_datacenter
            || is(&self.company_type, "hosting")
            || is(&self.asn_kind, "hosting")
            || is(&self.asn_kind, "cdn");
        let human = !datacenter && !self.crawler() && !self.is_public_service;
        let abuse: f64 = match self.intel_abuser_score.or(self.abuser_score) {
            Some(n) if n > 0.05 => 2.,
            Some(n) if n > 0.025 => 1.,
            Some(n) if n > 0.01 => 0.5,
            Some(_) => 0.,
            None => match self.intel_abuser_level.as_deref().unwrap_or_default().to_lowercase().as_str() {
                "high" | "very_high" | "veryhigh" => 2.,
                "elevated" => 1.,
                _ => 0.,
            },
        };
        let honeypot = match self.honeypot {
            Some(v) if v > 25. => 2.,
            Some(v) if v > 0. => 1.,
            _ => 0.,
        };
        let terms = [
            (native, 0.5),
            (human, 0.5),
            (is(&self.company_type, "business"), -0.5),
            (datacenter, -2.),
            (broadcast, -1.),
            (!ai && datacenter, -1.),
            (self.vpn_like(), if ai { -2. } else { -3. }),
            (self.is_abuser, if ai { -0.5 } else { -1. }),
            (self.crawler(), -0.5),
        ];
        let sum: f64 = terms.iter().filter(|(on, _)| *on).map(|(_, points)| points).sum();
        let mut score = round_half_up(base + sum - abuse - honeypot).clamp(0., 10.);
        if self.is_abuser || abuse > 0. || honeypot > 0. || self.crawler() || self.vpn_like() {
            score = score.min(9.);
        }

        let (blocked, partial) = kind.regions();
        let note = |general: &'static str| match kind.note(cc) {
            Some(key) => Text::Key(key),
            None => Text::With(general, vec![("country", Text::Raw(regions::name(cc, "", locale)))]),
        };
        if blocked.contains(&cc) {
            let tip = Some(note("ipCheck.note.blocked"));
            return Scene { name, score: 0, blocked: true, verdict: "ipCheck.verdict.blocked", tip };
        }
        let partial = partial.contains(&cc);
        if partial {
            score = score.min(5.);
        }
        let (verdict, tip) = if partial {
            ("ipCheck.verdict.partial", Some(note("ipCheck.note.partial")))
        } else if score >= 10. {
            ("ipCheck.verdict.best", None)
        } else if score >= 8. {
            ("ipCheck.verdict.recommended", None)
        } else if score >= 5. && ai {
            ("ipCheck.verdict.worthTrying", Some(Text::Key("ipCheck.verdict.worthTrying.tip")))
        } else if score >= 5. {
            ("ipCheck.verdict.usable", Some(Text::Key("ipCheck.verdict.usable.tip")))
        } else {
            ("ipCheck.verdict.notRecommended", None)
        };
        Scene { name, score: score as u8, blocked: false, verdict, tip }
    }

    // `ASN归属`, `企业信息`, `服务商`: (shown, hover text) or `-`.

    pub fn asn_owner(&self) -> (Text, Text) {
        let organisation = self.as_organization.as_ref().or(self.company_name.as_ref());
        (or_dash(self.asname.as_ref().or(organisation)), or_dash(organisation))
    }

    pub fn company(&self) -> Text {
        match self.datacenter_name.as_ref().or(self.company_name.as_ref()) {
            None if self.is_datacenter => Text::Key("ipCheck.unknownDatacenter"),
            name => or_dash(name),
        }
    }

    pub fn provider(&self) -> Text {
        let names = [&self.isp, &self.company_name, &self.as_organization, &self.datacenter_name];
        or_dash(names.into_iter().flatten().next())
    }

    pub fn asn_kind(&self) -> Option<AsnKind> {
        let raw = self.asn_kind.clone()?;
        let kind = raw.to_lowercase();
        let name = match kind.as_str() {
            "hosting" => Some("ipCheck.kind.hosting"),
            "mobile" => Some("ipCheck.kind.mobile"),
            "residential" => Some("ipCheck.kind.residential"),
            "backbone" => Some("ipCheck.kind.backbone"),
            "isp" => Some("ipCheck.kind.isp"),
            "cdn" => Some("ipCheck.kind.cdn"),
            "business" => Some("ipCheck.kind.business"),
            "mixed" => Some("ipCheck.kind.mixed"),
            "unknown" => Some("ipCheck.kind.unknown"),
            _ => None,
        };
        let conflict = self.is_datacenter && (kind.contains("residential") || kind.contains("isp"));
        Some(AsnKind {
            name,
            residential: !conflict && kind == "residential",
            conflict: conflict.then(|| Text::With("ipCheck.kind.conflict", vec![("kind", Text::Raw(raw.clone()))])),
            raw,
        })
    }

    /// 风险标记
    pub fn threat_chips(&self) -> Vec<Chip> {
        if self.threats.is_empty() {
            return vec![Chip::new("ipCheck.noThreats", Tone::Ok)];
        }
        let chip = |threat: &Threat| {
            if let Some(raw) = honeypot_threat(&threat.label) {
                let (level, tone, _) = honeypot_level(Some(raw));
                return Chip {
                    text: Text::With("ipCheck.honeypotThreat", vec![("level", Text::Key(level))]),
                    tone,
                    tip: None,
                };
            }
            let tone = match threat.severity.as_str() {
                "bad" => Tone::Bad,
                "warn" => Tone::Warn,
                "info" => Tone::Info,
                _ => Tone::Ok,
            };
            Chip { text: Text::Raw(threat.label.clone()), tone, tip: None }
        };
        self.threats.iter().map(chip).collect()
    }

    /// 滥用等级
    pub fn abuse_chip(&self) -> Chip {
        let score = self.intel_abuser_score;
        let mut chip = abuse_level(self.intel_abuser_level.as_deref(), score);
        // Listed threats and a clean score do not go together.
        if score.is_some_and(|s| s <= 0.025) && !self.threats.is_empty() {
            chip = Chip::new("ipCheck.level.low", Tone::Warn);
        }
        if self.is_mobile
            && let Text::Key(level @ ("ipCheck.level.low" | "ipCheck.level.medium")) = chip.text
        {
            chip.tip = Some(Text::With("ipCheck.abuse.mobileTip", vec![("level", Text::Key(level))]));
        }
        chip
    }

    /// HTTP 蜜罐黑名单
    pub fn honeypot_chip(&self) -> Chip {
        match (honeypot_level(self.honeypot), self.honeypot) {
            ((level, tone, true), Some(raw)) => Chip {
                text: Text::With(
                    "ipCheck.honeypotScore",
                    vec![("level", Text::Key(level)), ("score", Text::Raw(normalize_honeypot(raw)))],
                ),
                tone,
                tip: None,
            },
            ((level, tone, _), _) => Chip::new(level, tone),
        }
    }

    /// RPKI 状态; an unknown status has no row.
    pub fn rpki_chip(&self) -> Option<Chip> {
        Some(match self.rpki_status.as_deref()?.to_lowercase().as_str() {
            "valid" => Chip { text: Text::Raw("✓ Valid".into()), tone: Tone::Ok, tip: None },
            "invalid" => Chip {
                text: Text::Raw("✗ Invalid".into()),
                tone: Tone::Bad,
                tip: Some(Text::Key("ipCheck.rpki.invalidTip")),
            },
            "notfound" => Chip::new("ipCheck.rpki.notFound", Tone::Neutral),
            _ => return None,
        })
    }
}

fn or_dash(text: Option<&String>) -> Text {
    Text::Raw(text.cloned().unwrap_or_else(|| "-".into()))
}

/// `_deepChip(detected, severity)`; `None` is 暂无数据.
pub fn detection(detected: Option<bool>, severity: Tone) -> Option<Chip> {
    Some(match detected? {
        true => Chip::new("ipCheck.detected", severity),
        false => Chip::new("ipCheck.notDetected", Tone::Ok),
    })
}

/// 84, or 84.5.
pub fn score_label(score: Option<f64>) -> String {
    score.map_or_else(|| "-".into(), |s| s.to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const V4: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(203, 0, 113, 56));

    fn zh(text: &Text) -> String {
        text.show_in("zh-CN").to_string()
    }

    fn sample() -> Value {
        serde_json::from_str(include_str!("fixture.json")).unwrap()
    }

    fn lookup(value: &Value) -> Lookup {
        parse_lookup(value.to_string().as_bytes()).unwrap()
    }

    /// The sample with some fields replaced (`null` removes nothing: the
    /// server sends it).
    fn with(changes: Value) -> Lookup {
        let mut value = sample();
        for (key, change) in changes.as_object().unwrap() {
            value[key] = change.clone();
        }
        lookup(&value)
    }

    fn scores(d: &Lookup) -> [u8; 3] {
        match d.scenes(V4, "zh-CN") {
            Some(Scenes::Rated(scenes)) => scenes.map(|s| s.score),
            other => panic!("{other:?}"),
        }
    }

    fn scene(d: &Lookup, i: usize) -> Scene {
        match d.scenes(V4, "zh-CN") {
            Some(Scenes::Rated(scenes)) => scenes[i].clone(),
            other => panic!("{other:?}"),
        }
    }

    #[::core::prelude::v1::test]
    fn the_sample_reads_like_the_site() {
        let d = lookup(&sample());
        assert_eq!((score_label(d.trust_score), zh(&tier_of(d.trust_score).text)), ("84".into(), "纯净".into()));
        assert_eq!(scores(&d), [6, 6, 7]);
        assert_eq!([0, 1, 2].map(|i| zh(&Text::Key(scene(&d, i).verdict))), ["可用", "可用", "可以尝试"]);
        assert_eq!(zh(&scene(&d, 2).tip.unwrap()), "GPT和Gemini可用，Claude不建议使用");
        let human = d.human_share(parse_radar(br#"{"asn":64500,"ok":true,"human":31.34,"bot":68.66}"#).unwrap());
        assert_eq!((human.human_label(), human.bot_label()), ("31.3%".into(), "68.7%".into()));
        assert!(!human.estimated && d.traffic(human) == Traffic::Bot);
        assert_eq!(zh(&d.abuse_chip().text), "极度纯净");
        assert_eq!(zh(&d.honeypot_chip().text), "纯净");
        assert_eq!(zh(&d.threat_chips()[0].text), "未发现明显威胁");
        assert_eq!(zh(&d.rpki_chip().unwrap().text), "✓ Valid");
        assert_eq!(d.marks().iter().map(|c| zh(&c.text)).collect::<Vec<_>>(), ["机房IP"]);
        assert_eq!(zh(&d.nativity("zh-CN").unwrap().text), "原生 IP");
        assert_eq!(d.country_name("zh-CN"), "美国");
        assert_eq!(d.company_type_label(), "Hosting");
        assert_eq!(tm_core::format::number(d.asn_ipv4_count.unwrap()), "91,136");
        let kind = d.asn_kind().unwrap();
        assert_eq!((kind.raw.as_str(), zh(&Text::Key(kind.name.unwrap()))), ("backbone", "骨干网".into()));
        assert!(kind.conflict.is_none());
        assert_eq!((zh(&d.asn_owner().0), zh(&d.asn_owner().1)), ("EXAMPLE".into(), "Example Cloud Services".into()));
        assert_eq!((zh(&d.company()), zh(&d.provider())), ("cloud.example".into(), "EXAMPLE".into()));
        for detected in [d.is_vpn, d.is_proxy, d.is_tor, d.is_crawler] {
            assert_eq!(zh(&detection(detected, Tone::Bad).unwrap().text), "未检测到");
        }
    }

    #[::core::prelude::v1::test]
    fn geo_takes_text_only() {
        let geo = parse_geo("203.0.113.56\n美国 加利福尼亚州 洛杉矶 — DMIT\nAS64500\nEXAMPLE-US\n").unwrap();
        assert_eq!((geo.ip, geo.address.as_str(), geo.asn), (V4, "美国 加利福尼亚州 洛杉矶 — DMIT", Some(64500)));
        assert_eq!(parse_geo("2001:db8::1\r\n日本 东京\r\n").unwrap().address, "日本 东京");
        assert_eq!(parse_geo("203.0.113.56").unwrap(), Geo { ip: V4, address: String::new(), asn: None });
        assert_eq!(parse_geo("<!DOCTYPE html>\n<html><body>203.0.113.56</body></html>"), None);
        assert_eq!(parse_geo(""), None);
        assert_eq!(parse_geo("999.0.0.1\nx"), None);
    }

    #[::core::prelude::v1::test]
    fn missing_and_odd_fields_are_tolerated() {
        for body in [&b"{}"[..], br#"{"intelligence":null,"trust_score":null,"is_vpn":null,"asn":null}"#] {
            let d = parse_lookup(body).unwrap();
            assert_eq!(d, Lookup::default());
            assert_eq!(d.scenes(V4, "zh-CN"), None);
            assert_eq!((score_label(d.trust_score).as_str(), tier_of(d.trust_score).tone), ("-", Tone::Neutral));
            assert_eq!(detection(d.is_vpn, Tone::Warn), None);
            assert_eq!((d.nativity("zh-CN"), d.rpki_chip(), d.asn_kind()), (None, None, None));
            assert_eq!([zh(&d.company()), zh(&d.provider()), zh(&d.asn_owner().0)], ["-", "-", "-"]);
            assert_eq!((d.company_type_label(), zh(&d.abuse_chip().text)), ("-".into(), "-".into()));
        }
        // Numbers as texts, flags as numbers, an ASN with its prefix.
        let d =
            parse_lookup(br#"{"trust_score":"84.5","asn":"AS906","is_tor":1,"rdns":7,"asn_ipv4_count":"12"}"#).unwrap();
        assert_eq!((d.trust_score, d.asn, d.is_tor, d.asn_ipv4_count), (Some(84.5), Some(906), Some(true), Some(12)));
        assert_eq!(d.rdns.as_deref(), Some("7"));
        assert_eq!(parse_lookup(b"<html>"), Err(LookupError::NotJson));
        assert_eq!(parse_lookup(b"[]"), Err(LookupError::NotJson));
        assert_eq!(parse_lookup(br#"{"error":"rate limited"}"#), Err(LookupError::Server("rate limited".into())));
        assert!(parse_lookup(br#"{"error":"partial","cidr":"203.0.113.0/24"}"#).is_ok());
        assert_eq!(parse_radar(br#"{"ok":false,"human":31}"#), Ok(None));
        assert_eq!(parse_radar(br#"{"ok":true}"#), Ok(None));
        assert_eq!(parse_radar(b"502"), Err(LookupError::NotJson));
    }

    #[::core::prelude::v1::test]
    fn tiers() {
        let tier = |s: f64| zh(&tier_of(Some(s)).text);
        assert_eq!([95., 94.9, 80., 79.9].map(tier), ["极度纯净", "纯净", "纯净", "良好"]);
        assert_eq!([50., 49.9, 25., 24.9, 0.].map(tier), ["良好", "中性", "中性", "可疑", "可疑"]);
    }

    #[::core::prelude::v1::test]
    fn abuse_levels() {
        let label = |raw: &str| zh(&with(json!({"intelligence": {"abuser_score_raw": raw}})).abuse_chip().text);
        assert_eq!(["0.003 (x)", "0.0031", "0.01", "0.0101"].map(label), ["极度纯净", "纯净", "纯净", "低风险"]);
        assert_eq!(["0.025", "0.0251", "0.05", "0.0501"].map(label), ["低风险", "中风险", "中风险", "高风险"]);
        assert_eq!(["0.25", "0.2501"].map(label), ["高风险", "极高风险"]);
        let level = |level: &str| zh(&with(json!({"intelligence": {"abuser_level": level}})).abuse_chip().text);
        assert_eq!(["low", "elevated", "HIGH", "very_high"].map(level), ["纯净", "中风险", "高风险", "极高风险"]);
        // Listed threats turn a clean score into a low risk, not a bad one.
        let listed = |raw: &str| {
            let intel = json!({"abuser_score_raw": raw, "threats": [{"label": "VPN", "severity": "warn"}]});
            zh(&with(json!({ "intelligence": intel })).abuse_chip().text)
        };
        assert_eq!(["0.0015", "0.025", "0.06"].map(listed), ["低风险", "低风险", "高风险"]);
        let mobile = with(json!({"is_mobile": true, "intelligence": {"abuser_score_raw": "0.02"}}));
        assert!(zh(&mobile.abuse_chip().tip.unwrap()).contains("出现低风险提示"));
    }

    #[::core::prelude::v1::test]
    fn honeypot_levels() {
        let label = |raw: f64| zh(&with(json!({"intelligence": {"rep_threat": raw}})).honeypot_chip().text);
        assert_eq!([0., 2., 3.].map(label), ["纯净", "极低风险 · 0.08 / 10", "低风险 · 0.12 / 10"]);
        assert_eq!([25., 26., 51.].map(label), ["低风险 · 0.98 / 10", "中风险 · 1.02 / 10", "高风险 · 2.00 / 10"]);
        assert_eq!(
            [100., 101., 400.].map(label),
            ["高风险 · 3.92 / 10", "极高风险 · 3.96 / 10", "极高风险 · 10.00 / 10"]
        );
        let older = with(json!({"intelligence": {"rep_threat": null, "httpbl_threat": "30"}}));
        assert_eq!(zh(&older.honeypot_chip().text), "中风险 · 1.18 / 10");
        let threats = json!([
            {"label": "httpBL 威胁值 30", "severity": "bad"}, {"label": "信誉威胁值7"}, {"label": "Tor 出口", "severity": "bad"}
        ]);
        let chips = with(json!({"intelligence": {"threats": threats}})).threat_chips();
        let shown: Vec<_> = chips.iter().map(|c| (zh(&c.text), c.tone)).collect();
        let want = [("蜜罐 中风险", Tone::Alert), ("蜜罐 低风险", Tone::Warn), ("Tor 出口", Tone::Bad)];
        assert_eq!(shown, want.map(|(text, tone)| (text.to_string(), tone)));
    }

    #[::core::prelude::v1::test]
    fn scene_scores() {
        let home = json!({"is_datacenter": false, "company_type": "isp", "asn_kind": "isp", "trust_score": 95});
        // Clean home broadband: 10 + 0.5 + 0.5, capped at 10.
        assert_eq!(scores(&with(home.clone())), [10, 10, 10]);
        let changed = |changes: Value| {
            let mut all = home.clone();
            all.as_object_mut().unwrap().extend(changes.as_object().unwrap().clone());
            with(all)
        };
        // Any risk holds it at 9.
        assert_eq!(scores(&changed(json!({"intelligence": {"abuser_score_raw": "0.011"}}))), [9, 9, 9]);
        assert_eq!(scores(&changed(json!({"is_vpn": true}))), [8, 8, 9]);
        // 10 + 0.5 + 0.5 − 2 (score) − 2 (honeypot).
        let intel = json!({"abuser_level": "high", "rep_threat": 26});
        assert_eq!(scores(&changed(json!({"abuser_score": null, "intelligence": intel}))), [7, 7, 7]);
        // The outer score stands in for a missing inner one.
        assert_eq!(scores(&changed(json!({"abuser_score": "0.06", "intelligence": {}}))), [9, 9, 9]);
        // Broadcast loses the native half and one more: 10 + 0.5 − 1.
        assert_eq!(scores(&changed(json!({"registered_country_code": "de"}))), [10, 10, 10]);
        assert_eq!(scores(&changed(json!({"registered_country_code": "de", "trust_score": 84}))), [8, 8, 8]);
        assert_eq!(scores(&with(json!({"trust_score": 0, "is_tor": true, "is_abuser": true}))), [0, 0, 0]);
        let worst = scene(&with(json!({"trust_score": 40})), 0);
        assert_eq!((worst.score, zh(&Text::Key(worst.verdict)), worst.tip), (2, "不推荐".into(), None));
    }

    #[::core::prelude::v1::test]
    fn scene_regions() {
        let at = |cc: &str| with(json!({"countryCode": cc, "registered_country_code": cc}));
        let seen = |cc: &str, i: usize| {
            let s = scene(&at(cc), i);
            (s.score, s.blocked, zh(&Text::Key(s.verdict)), s.tip.map(|t| zh(&t)).unwrap_or_default())
        };
        let blocked = |note: &str| (0, true, "地区不可用".to_string(), note.to_string());
        assert_eq!(seen("hk", 0), blocked("香港：TikTok 2020 年起退出，不可用"));
        assert_eq!(seen("cn", 2), blocked("中国大陆：ChatGPT ✗ · Claude ✗ · Gemini ✗"));
        assert_eq!(seen("jo", 0), blocked("约旦：该地区不可用"));
        assert_eq!(seen("ru", 2), blocked("俄罗斯：该地区不可用"));
        let partial = |note: &str| (5, false, "部分可用".to_string(), note.to_string());
        assert_eq!(seen("hk", 2), partial("香港：ChatGPT ✗ · Claude ✗ · Gemini ✓"));
        assert_eq!(seen("ru", 1), partial("俄罗斯：Instagram / Facebook / X 封锁，YouTube 限速"));
        assert_eq!(seen("ve", 2), partial("委内瑞拉：仅 Gemini 可用"));
        let v6: IpAddr = "2001:db8::1".parse().unwrap();
        assert_eq!(at("us").scenes(v6, "zh-CN"), Some(Scenes::Ipv6));
        assert_eq!(with(json!({"is_public_service": true})).scenes(v6, "zh-CN"), None);
    }

    #[::core::prelude::v1::test]
    fn marks_and_nativity() {
        let marks = |changes| with(changes).marks().iter().map(|c| zh(&c.text)).collect::<Vec<_>>();
        let home = json!({"is_datacenter": false, "company_type": "isp", "asn_kind": "isp", "is_mobile": true});
        assert_eq!(marks(home), ["家庭住宅IP", "移动网络"]);
        let inner = json!({"is_datacenter": false, "company_type": "isp", "asn_kind": "isp", "intelligence": {"company_type": "hosting"}});
        assert_eq!(marks(inner), ["机房IP"]);
        let all = json!({"is_public_service": true, "is_vpn": true, "is_proxy": true, "is_tor": true, "is_crawler": true, "is_abuser": true});
        assert_eq!(marks(all), ["任播 DNS", "VPN", "Proxy", "Tor", "Crawler", "历史滥用"]);
        let moved = with(json!({"registered_country_code": "de", "registered_country": "Germany"}));
        let chip = moved.nativity("zh-CN").unwrap();
        assert_eq!((zh(&chip.text), chip.tone), ("广播 IP (德国)".into(), Tone::Warn));
        assert!(zh(&chip.tip.unwrap()).starts_with("IP 注册在德国、归属地为美国"));
        assert_eq!(moved.nativity("en").unwrap().text.show_in("en"), "Broadcast IP (Germany)");
    }

    #[::core::prelude::v1::test]
    fn human_share() {
        let share = |changes, measured| {
            let d = with(changes);
            let human = d.human_share(measured);
            (human.human_label(), human.estimated, d.traffic(human))
        };
        assert_eq!(share(json!({}), None), ("18.0%".into(), true, Traffic::Bot));
        let home = json!({"is_datacenter": false, "company_type": "isp", "asn_kind": "isp"});
        assert_eq!(share(home.clone(), None), ("88.0%".into(), true, Traffic::Human));
        assert_eq!(share(home.clone(), Some(55.)).2, Traffic::Human);
        assert_eq!(share(home.clone(), Some(54.9)).2, Traffic::Mixed);
        assert_eq!(share(home.clone(), Some(40.)).2, Traffic::Mixed);
        assert_eq!(share(home, Some(39.9)).2, Traffic::Bot);
        assert_eq!(share(json!({"is_vpn": true}), Some(50.)).0, "30.0%");
        assert_eq!(share(json!({"is_tor": true, "is_vpn": true}), Some(50.)).0, "20.0%");
        assert_eq!(share(json!({"is_crawler": true}), Some(50.)), ("17.0%".into(), false, Traffic::Crawler));
        assert_eq!(share(json!({"is_abuser": true}), Some(3.)).0, "1.0%");
        assert_eq!(share(json!({"is_public_service": true}), None), ("2.0%".into(), true, Traffic::Service));
    }

    #[::core::prelude::v1::test]
    fn network_names() {
        let kind = with(json!({"asn_kind": "residential"})).asn_kind().unwrap();
        assert!(!kind.residential && zh(&kind.conflict.unwrap()).starts_with("ASN 自报为 residential"));
        let home = with(json!({"asn_kind": "Residential", "is_datacenter": false})).asn_kind().unwrap();
        assert!(home.residential && home.conflict.is_none() && home.name == Some("ipCheck.kind.residential"));
        assert_eq!(with(json!({"asn_kind": "satellite"})).asn_kind().unwrap().name, None);
        let bare = json!({"datacenter_name": null, "company_name": null, "isp": " ", "asname": ""});
        assert_eq!(zh(&with(bare.clone()).company()), "未知机房");
        assert_eq!(zh(&with(bare.clone()).provider()), "Example Cloud Services");
        assert_eq!(zh(&with(bare).asn_owner().0), "Example Cloud Services");
        let label = |changes| with(changes).company_type_label();
        assert_eq!(label(json!({"company_type": "isp", "is_mobile": true})), "ISP (Mobile)");
        assert_eq!(label(json!({"company_type": "anycast_dns"})), "Anycast DNS");
        assert_eq!(label(json!({"company_type": "education"})), "Education");
        let rpki = |status: &str| with(json!({"rpki_status": status})).rpki_chip().map(|c| (zh(&c.text), c.tone));
        assert_eq!(rpki("INVALID"), Some(("✗ Invalid".into(), Tone::Bad)));
        assert_eq!(rpki("notfound"), Some(("NotFound（未声明）".into(), Tone::Neutral)));
        assert_eq!(rpki("pending"), None);
        assert_eq!(zh(&detection(Some(true), Tone::Bad).unwrap().text), "已检测到");
    }

    #[::core::prelude::v1::test]
    fn numbers_as_javascript_writes_them() {
        assert_eq!([31.25, 31.35, 1.45, 68.66].map(|v| to_fixed(v, 1)), ["31.3", "31.4", "1.4", "68.7"]);
        assert_eq!(to_fixed(0.125, 2), "0.13");
        assert_eq!(leading_number(" 0.0015 (Low)"), Some(0.0015));
        assert_eq!(
            (leading_number("7."), leading_number("1e-7"), leading_number(".5x")),
            (Some(7.), Some(1e-7), Some(0.5))
        );
        assert_eq!((leading_number("Low"), leading_number("")), (None, None));
    }
}
