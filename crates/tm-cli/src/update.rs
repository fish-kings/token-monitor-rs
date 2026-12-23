//! `tm update` and the dashboards' update hint (upstream
//! `src/agent/update.js`). Upstream asks npm; the rewrite checks only its
//! own GitHub releases, exactly like the app's updater: the repository comes
//! from `TOKEN_MONITOR_RS_UPDATE_REPO` or `appUpdateRepo` in
//! `rs-settings.json`. Nothing is installed: there is no package manager to
//! hand the binary to, so `tm update` names the release to download.

use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tm_limits::http::{Request, Transport};

use crate::config::{Env, app_version, read_json, shared_data_dir};

/// `APP_UPDATE_STARTUP_DELAY_MS`
pub const STARTUP_DELAY_MS: u64 = 15_000;
/// `APP_UPDATE_POLL_INTERVAL_MS`
pub const POLL_INTERVAL_MS: u64 = 60 * 60 * 1000;
const BACKGROUND_COOLDOWN_MS: i64 = 2 * 60 * 60 * 1000;
const OUTDATED_COOLDOWN_MS: i64 = POLL_INTERVAL_MS as i64;
const COOLDOWN_SLACK_MS: i64 = 60_000;
const REQUEST_TIMEOUT_MS: u64 = 10_000;

/// A `MAJOR.MINOR.PATCH[-PRE][+BUILD]` version.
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
        let rest = match value.split_once('+') {
            Some((r, b)) if !b.is_empty() && b.split('.').all(|s| !s.is_empty()) => r,
            Some(_) => return None,
            None => value,
        };
        let (core, pre) = match rest.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (rest, None),
        };
        let nums: Vec<u64> = core.split('.').map(numeric).collect::<Option<_>>()?;
        let [a, b, c] = nums[..] else { return None };
        let pre: Vec<String> = match pre {
            Some(p) => {
                let ids: Vec<String> = p.split('.').map(String::from).collect();
                if ids.iter().any(|id| id.is_empty() || !id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-')) {
                    return None;
                }
                ids
            }
            None => Vec::new(),
        };
        Some(Version { core: [a, b, c], pre })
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
                    let order = match (a.parse::<u64>(), b.parse::<u64>()) {
                        (Ok(x), Ok(y)) => x.cmp(&y),
                        (Ok(_), Err(_)) => Less,
                        (Err(_), Ok(_)) => Greater,
                        (Err(_), Err(_)) => a.cmp(b),
                    };
                    if order != Equal {
                        return order;
                    }
                }
                self.pre.len().cmp(&other.pre.len())
            }
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// `semver.gt(a, b)`.
pub fn gt(a: &str, b: &str) -> bool {
    matches!((Version::parse(a), Version::parse(b)), (Some(a), Some(b)) if a > b)
}

/// A release tag (`v1.2.3` or `1.2.3`) as a version.
pub fn parse_tag(tag: &str) -> Option<String> {
    let value = tag.trim().strip_prefix('v').or_else(|| tag.trim().strip_prefix('V')).unwrap_or(tag.trim());
    Version::parse(value).map(|_| value.to_string())
}

/// `owner/name` (GitHub's rules, loosely).
pub fn valid_repo(value: &str) -> bool {
    let mut parts = value.trim().split('/');
    let (Some(owner), Some(name), None) = (parts.next(), parts.next(), parts.next()) else { return false };
    let ok = |s: &str| {
        !s.is_empty() && s.len() <= 100 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    ok(owner) && ok(name) && name != "." && name != ".."
}

/// The release source: env override, else the app's saved `appUpdateRepo`.
pub fn release_repo(env: &Env) -> Option<String> {
    env.get("TOKEN_MONITOR_RS_UPDATE_REPO")
        .cloned()
        .or_else(|| {
            read_json(&shared_data_dir(env).join("rs-settings.json"))
                .and_then(|s| s.get("appUpdateRepo").and_then(Value::as_str).map(String::from))
        })
        .map(|r| r.trim().to_string())
        .filter(|r| valid_repo(r))
}

/// The newest release.
#[derive(Debug, Clone, PartialEq)]
pub struct Latest {
    pub version: String,
    pub html_url: String,
}

/// `latestRelease()`: `GET https://github.com/<repo>/releases/latest` as JSON.
pub fn latest_release(transport: &dyn Transport, repo: &str) -> anyhow::Result<Latest> {
    let url = format!("https://github.com/{repo}/releases/latest");
    let request = Request::get(&url)
        .header("Accept", "application/json")
        .header("User-Agent", format!("token-monitor-rs-cli/{}", app_version()))
        .timeout_ms(REQUEST_TIMEOUT_MS);
    let response = transport
        .execute(&request, Duration::from_millis(REQUEST_TIMEOUT_MS))
        .map_err(|_| anyhow::anyhow!("Cannot check for updates. Check your network connection."))?;
    if response.status == 404 {
        anyhow::bail!("No public release found for {repo} on GitHub.");
    }
    if !response.ok() {
        anyhow::bail!("Cannot check for updates. GitHub responded {}.", response.status);
    }
    let payload: Value = serde_json::from_slice(&response.body)
        .map_err(|_| anyhow::anyhow!("Unexpected release metadata. Check {repo}."))?;
    let tag = payload.get("tag_name").and_then(Value::as_str).unwrap_or("");
    let version = parse_tag(tag).ok_or_else(|| anyhow::anyhow!("Unexpected release metadata. Check {repo}."))?;
    Ok(Latest { version, html_url: format!("https://github.com/{repo}/releases/tag/{tag}") })
}

/// `updateCli(args)`.
pub fn update_cli(
    args: &[String],
    env: &Env,
    transport: &dyn Transport,
    log: &mut dyn FnMut(&str),
) -> anyhow::Result<()> {
    let usage = "Usage: tm update [--check]";
    if args.iter().any(|a| a == "--help" || a == "-h") {
        log(&format!("{usage}\nCheck GitHub releases for a newer CLI. Use --check to only check."));
        return Ok(());
    }
    if !args.is_empty() && (args.len() != 1 || args[0] != "--check") {
        anyhow::bail!("{usage}");
    }
    let Some(repo) = release_repo(env) else {
        anyhow::bail!("No release source configured. Set TOKEN_MONITOR_RS_UPDATE_REPO to owner/name.");
    };
    let latest = latest_release(transport, &repo)?;
    let version = app_version();
    if !gt(&latest.version, version) {
        log(&format!("Token Monitor CLI {version} is up to date."));
        return Ok(());
    }
    log(&format!("Token Monitor CLI {version} → {}", latest.version));
    if args.first().map(String::as_str) == Some("--check") {
        return Ok(());
    }
    log(&format!(
        "Download {} and replace this tm binary. Restart any running Agent and Hub processes.",
        latest.html_url
    ));
    Ok(())
}

/// `shouldSkipAppUpdateCheck({lastCheckedAt, latest, currentVersion})`.
fn should_skip(last_checked_ms: Option<i64>, latest: Option<&str>, current: &str, now_ms: i64) -> bool {
    let Some(last) = last_checked_ms else { return false };
    let outdated = latest.is_some_and(|l| gt(l, current));
    let cooldown = if outdated { OUTDATED_COOLDOWN_MS } else { BACKGROUND_COOLDOWN_MS };
    now_ms - last < cooldown - COOLDOWN_SLACK_MS
}

/// `watchUpdates(notify)`: one check shortly after launch, then hourly
/// (subject to the app's cooldowns). Quiet offline. `notify(Some(v))` shows
/// the hint, `notify(None)` clears it.
pub fn watch_updates(notify: Arc<dyn Fn(Option<String>) + Send + Sync>, env: &Env, transport: Arc<dyn Transport>) {
    if env.get("TOKEN_MONITOR_UPDATE_CHECK").map(String::as_str) == Some("0")
        || env.get("NO_UPDATE_NOTIFIER").is_some_and(|v| !v.is_empty())
    {
        return;
    }
    let Some(repo) = release_repo(env) else { return };
    let _ = std::thread::Builder::new().name("tm-update-check".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(STARTUP_DELAY_MS));
        let mut last_checked: Option<i64> = None;
        let mut latest: Option<String> = None;
        loop {
            let now = chrono::Utc::now().timestamp_millis();
            if !should_skip(last_checked, latest.as_deref(), app_version(), now)
                && let Ok(release) = latest_release(transport.as_ref(), &repo)
            {
                last_checked = Some(now);
                let newer = gt(&release.version, app_version());
                latest = Some(release.version.clone());
                notify(newer.then_some(release.version));
            }
            std::thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
        }
    });
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tm_limits::http::FixtureTransport;

    use super::*;

    #[test]
    fn checks_only_the_configured_repo() {
        let env: Env = [("TOKEN_MONITOR_RS_UPDATE_REPO".to_string(), "me/token-monitor-rs".to_string())].into();
        let t = FixtureTransport::new();
        t.respond_json("https://github.com/me/token-monitor-rs/releases/latest", 200, &json!({"tag_name": "v99.0.0"}));
        let mut lines = Vec::new();
        update_cli(&["--check".into()], &env, t.as_ref(), &mut |l| lines.push(l.to_string())).unwrap();
        assert_eq!(lines, vec![format!("Token Monitor CLI {} → 99.0.0", app_version())]);
        assert!(update_cli(&["--bad".into()], &env, t.as_ref(), &mut |_| {}).is_err());
        assert!(gt("1.0.0", "1.0.0-rc.1") && !gt("0.1.0", "0.1.0"));
        assert!(should_skip(Some(0), None, "0.1.0", 1000));
        assert!(!should_skip(None, None, "0.1.0", 1000));
    }
}
