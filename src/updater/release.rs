//! Pure update-check logic (upstream `src/shared/appUpdater.js` +
//! `renderer/appUpdatePresentation.js`): tag parsing, semver precedence, the
//! latest-release payload, error classification, cooldowns and availability.
//! Release-note extraction is not ported (no "What's new" card yet).

use chrono::{DateTime, Utc};
use serde_json::{Value, json};

/// `REQUEST_TIMEOUT_MS`
pub const REQUEST_TIMEOUT_MS: u64 = 10_000;
/// `APP_UPDATE_BACKGROUND_COOLDOWN_MS`
pub const BACKGROUND_COOLDOWN_MS: i64 = 2 * 60 * 60 * 1000;
/// `APP_UPDATE_POLL_INTERVAL_MS`
pub const POLL_INTERVAL_MS: u64 = 60 * 60 * 1000;
/// `APP_UPDATE_OUTDATED_COOLDOWN_MS`
pub const OUTDATED_COOLDOWN_MS: i64 = POLL_INTERVAL_MS as i64;
/// `APP_UPDATE_STARTUP_DELAY_MS`
pub const STARTUP_DELAY_MS: u64 = 15_000;
/// `APP_UPDATE_COOLDOWN_SLACK_MS`
const COOLDOWN_SLACK_MS: i64 = 60_000;

/// A parsed `MAJOR.MINOR.PATCH[-PRE][+BUILD]` (`semver.valid`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    core: [u64; 3],
    pre: Vec<String>,
}

fn numeric(part: &str) -> Option<u64> {
    let ok = !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()) && (part == "0" || !part.starts_with('0'));
    if ok { part.parse().ok() } else { None }
}

impl Version {
    pub fn parse(value: &str) -> Option<Version> {
        let value = value.trim();
        let (rest, _build) = match value.split_once('+') {
            Some((r, b)) if !b.is_empty() && b.split('.').all(|s| !s.is_empty()) => (r, Some(b)),
            Some(_) => return None,
            None => (value, None),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (rest, None),
        };
        let nums: Vec<u64> = core.split('.').map(numeric).collect::<Option<_>>()?;
        let [a, b, c] = nums[..] else { return None };
        let pre = match pre {
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(str::to_string).collect();
                let valid = ids.iter().all(|id| {
                    !id.is_empty()
                        && id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
                        && (!id.chars().all(|ch| ch.is_ascii_digit()) || numeric(id).is_some())
                });
                if !valid {
                    return None;
                }
                ids
            }
            None => Vec::new(),
        };
        Some(Version { core: [a, b, c], pre })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        use std::cmp::Ordering::*;
        self.core.cmp(&other.core).then_with(|| match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Equal,
            (true, false) => Greater,
            (false, true) => Less,
            (false, false) => {
                for (a, b) in self.pre.iter().zip(&other.pre) {
                    let ord = match (numeric(a), numeric(b)) {
                        (Some(x), Some(y)) => x.cmp(&y),
                        (Some(_), None) => Less,
                        (None, Some(_)) => Greater,
                        (None, None) => a.cmp(b),
                    };
                    if ord != Equal {
                        return ord;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

/// `semver.gt(a, b)` on two strings (invalid → false).
pub fn gt(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a > b)
}

/// `parseTag(tag)`: strip a leading `v`, keep valid semver.
pub fn parse_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    let stripped = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed);
    Version::parse(stripped).map(|_| stripped.to_string())
}

/// The remembered latest release (`settings.appUpdate.lastKnownLatest`).
#[derive(Debug, Clone, PartialEq)]
pub struct Latest {
    pub version: String,
    pub tag: String,
    pub name: String,
    pub html_url: String,
    pub published_at: String,
}

impl Latest {
    pub fn to_json(&self) -> Value {
        json!({
            "version": self.version,
            "tag": self.tag,
            "name": self.name,
            "htmlUrl": self.html_url,
            "publishedAt": self.published_at,
        })
    }

    pub fn from_json(value: &Value) -> Option<Latest> {
        let s = |k: &str| value.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let version = parse_tag(&s("version"))?;
        Some(Latest { version, tag: s("tag"), name: s("name"), html_url: s("htmlUrl"), published_at: s("publishedAt") })
    }
}

/// `RELEASES_URL` for `owner/name`.
pub fn releases_url(repo: &str) -> String {
    format!("https://github.com/{repo}/releases")
}

/// `RELEASES_LATEST_URL`
pub fn latest_url(repo: &str) -> String {
    format!("{}/latest", releases_url(repo))
}

/// `encodeURIComponent` for a tag.
fn encode_component(value: &str) -> String {
    let mut out = String::new();
    for b in value.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `parseLatestReleasePayload(payload)` (GitHub's release JSON).
pub fn parse_latest_payload(payload: &Value, repo: &str) -> Option<Latest> {
    let tag = payload.get("tag_name").and_then(Value::as_str).unwrap_or("");
    let version = parse_tag(tag)?;
    let name = payload.get("name").and_then(Value::as_str).filter(|n| !n.trim().is_empty()).unwrap_or(tag);
    Some(Latest {
        version,
        tag: tag.to_string(),
        name: name.to_string(),
        html_url: format!("{}/tag/{}", releases_url(repo), encode_component(tag)),
        published_at: payload.get("published_at").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

/// `classifyAppUpdateError(error)` kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    RateLimited,
    Timeout,
    Network,
    GithubUnavailable,
    Metadata,
    Unknown,
}

/// `classifyAppUpdateError` over what a failed request tells us.
pub fn classify_error(status: Option<u16>, text: &str) -> ErrorKind {
    let hay = text.to_lowercase();
    let rate = hay.contains("rate limit") || hay.contains("ratelimit") || hay.contains("rate-limit");
    if status == Some(429) || rate {
        return ErrorKind::RateLimited;
    }
    if ["abort", "timeout", "timed out", "timedout", "etimedout", "timed_out"].iter().any(|k| hay.contains(k)) {
        return ErrorKind::Timeout;
    }
    let network = [
        "enotfound",
        "eai_again",
        "econnrefused",
        "econnreset",
        "fetch failed",
        "network",
        "socket hang up",
        "dns",
        "connect",
        "connection",
    ];
    if network.iter().any(|k| hay.contains(k)) {
        return ErrorKind::Network;
    }
    if status.is_some_and(|s| s >= 500) {
        return ErrorKind::GithubUnavailable;
    }
    if hay.contains("payload missing") || hay.contains("metadata missing") || hay.contains("invalid payload") {
        return ErrorKind::Metadata;
    }
    ErrorKind::Unknown
}

/// `appUpdateErrorMessageKey(kind)`
pub fn error_message_key(kind: ErrorKind) -> &'static str {
    match kind {
        ErrorKind::GithubUnavailable => "settings.appUpdate.githubUnavailable",
        ErrorKind::Metadata => "settings.appUpdate.metadataError",
        ErrorKind::RateLimited => "settings.appUpdate.rateLimited",
        ErrorKind::Timeout => "settings.appUpdate.timeout",
        ErrorKind::Network | ErrorKind::Unknown => "settings.appUpdate.githubError",
    }
}

/// `deriveAppUpdateAvailability` (no download phase: nothing installs here).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Availability {
    pub has_update: bool,
    pub dismissed: bool,
    pub show_update_notice: bool,
}

pub fn availability(current: &str, latest: Option<&Latest>, dismissed: Option<&str>) -> Availability {
    let has_update = latest.is_some_and(|l| gt(&l.version, current));
    let dismissed = has_update && latest.map(|l| l.version.as_str()) == dismissed;
    Availability { has_update, dismissed, show_update_notice: has_update && !dismissed }
}

/// `shouldSkipAppUpdateCheck`
pub fn should_skip(
    force: bool,
    last_checked_at: Option<&str>,
    latest: Option<&Latest>,
    dismissed: Option<&str>,
    current: &str,
    now: DateTime<Utc>,
) -> bool {
    if force {
        return false;
    }
    let Some(last) = last_checked_at.and_then(|s| DateTime::parse_from_rfc3339(s).ok()) else { return false };
    let a = availability(current, latest, dismissed);
    let cooldown = if a.has_update && !a.dismissed { OUTDATED_COOLDOWN_MS } else { BACKGROUND_COOLDOWN_MS };
    (now - last.with_timezone(&Utc)).num_milliseconds() < cooldown - COOLDOWN_SLACK_MS
}

/// The outcome of one check (`checkLatestRelease`'s result).
#[derive(Debug, Clone, PartialEq)]
pub enum CheckResult {
    Ok { newer: bool, latest: Latest },
    Failed { kind: ErrorKind, message: String },
}

/// `checkLatestRelease` after the request: status + body to a result.
pub fn check_from_response(status: u16, body: &[u8], current: &str, repo: &str) -> CheckResult {
    if !(200..300).contains(&status) {
        let message = format!("GitHub responded {status}");
        return CheckResult::Failed { kind: classify_error(Some(status), &message), message };
    }
    let Some(latest) = serde_json::from_slice::<Value>(body).ok().and_then(|p| parse_latest_payload(&p, repo)) else {
        return CheckResult::Failed { kind: ErrorKind::Metadata, message: "Release payload missing or invalid".into() };
    };
    let current = if Version::parse(current).is_some() { current } else { "0.0.0" };
    CheckResult::Ok { newer: gt(&latest.version, current), latest }
}

/// A configured release source: `owner/name` (GitHub's rules, loosely).
pub fn valid_repo(value: &str) -> bool {
    let mut parts = value.trim().split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    let ok = |s: &str| {
        !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(name) && name != "." && name != ".."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn semver_precedence() {
        assert!(gt("1.0.0", "1.0.0-rc.1"));
        assert!(gt("1.0.0-rc.10", "1.0.0-rc.2"));
        assert!(gt("1.0.0-beta", "1.0.0-alpha.1"));
        assert!(gt("0.10.0", "0.9.9"));
        assert!(!gt("1.0.0", "1.0.0+build.5"));
        assert!(!gt("01.0.0", "0.0.1"), "leading zeros are invalid");
        assert_eq!(parse_tag("v1.2.3"), Some("1.2.3".into()));
        assert_eq!(parse_tag("release-1"), None);
    }

    #[::core::prelude::v1::test]
    fn parses_github_release_fixture() {
        let body = json!({
            "tag_name": "v0.2.0", "name": " ", "published_at": "2026-12-01T00:00:00Z", "body": "notes"
        });
        let r = check_from_response(200, body.to_string().as_bytes(), "0.1.0", "me/token-monitor-rs");
        let CheckResult::Ok { newer, latest } = r else { panic!("{r:?}") };
        assert!(newer);
        assert_eq!(latest.name, "v0.2.0");
        assert_eq!(latest.html_url, "https://github.com/me/token-monitor-rs/releases/tag/v0.2.0");
        assert_eq!(Latest::from_json(&latest.to_json()), Some(latest));
        let r = check_from_response(200, br#"{"tag_name":"nightly"}"#, "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::Metadata, .. }));
        let r = check_from_response(503, b"", "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::GithubUnavailable, .. }));
        let r = check_from_response(429, b"", "0.1.0", "me/x");
        assert!(matches!(r, CheckResult::Failed { kind: ErrorKind::RateLimited, .. }));
        assert_eq!(classify_error(None, "operation timed out"), ErrorKind::Timeout);
        assert_eq!(classify_error(None, "error trying to connect: dns error"), ErrorKind::Network);
    }

    #[::core::prelude::v1::test]
    fn cooldowns_and_availability() {
        let now = DateTime::parse_from_rfc3339("2026-12-22T12:00:00Z").unwrap().with_timezone(&Utc);
        let newer = Latest {
            version: "0.2.0".into(),
            tag: "v0.2.0".into(),
            name: "v0.2.0".into(),
            html_url: String::new(),
            published_at: String::new(),
        };
        let a = availability("0.1.0", Some(&newer), None);
        assert!(a.has_update && a.show_update_notice);
        assert!(!availability("0.1.0", Some(&newer), Some("0.2.0")).show_update_notice);
        let ninety = "2026-12-22T10:30:00Z";
        // Up to date: a 2 h cooldown; an available update: 1 h.
        assert!(should_skip(false, Some(ninety), None, None, "0.1.0", now));
        assert!(!should_skip(false, Some(ninety), Some(&newer), None, "0.1.0", now));
        assert!(!should_skip(true, Some(ninety), None, None, "0.1.0", now));
        assert!(!should_skip(false, None, None, None, "0.1.0", now));
    }

    #[::core::prelude::v1::test]
    fn repo_validation() {
        assert!(valid_repo("someone/token-monitor-rs"));
        assert!(!valid_repo("someone"));
        assert!(!valid_repo("a/b/c"));
        assert!(!valid_repo("a/.."));
        assert!(!valid_repo("https://github.com/a/b"));
    }
}
