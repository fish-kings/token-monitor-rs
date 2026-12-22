//! Update preferences: upstream's `appUpdate` block (`lastCheckedAt`,
//! `lastKnownLatest`, `dismissedVersion`) and `automaticAppUpdates`, plus the
//! rewrite's own release source `appUpdateRepo` (`owner/name` on GitHub).
//!
//! All of them are read from `rs-settings.json` only: upstream's block
//! describes upstream's releases, which must never surface as an update of
//! this app. `TOKEN_MONITOR_RS_UPDATE_REPO` overrides the saved source.

use serde_json::{Map, Value, json};

use super::release::{Latest, valid_repo};
use crate::settings::window::parse_boolean;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct AppUpdateSettings {
    /// `appUpdateRepo`: where releases are checked; `None` = no source.
    pub repo: Option<String>,
    /// `appUpdate.lastCheckedAt` (ISO).
    pub last_checked_at: Option<String>,
    /// `appUpdate.lastKnownLatest`
    pub last_known_latest: Option<Latest>,
    /// `appUpdate.dismissedVersion`
    pub dismissed_version: Option<String>,
    /// `automaticAppUpdates` (kept; there is no install path to act on it).
    pub automatic: bool,
}

impl AppUpdateSettings {
    /// From the `rs-settings.json` overlay.
    pub fn from_overlay(saved: &Map<String, Value>) -> Self {
        let block = saved.get("appUpdate").and_then(Value::as_object);
        let text = |k: &str| {
            block
                .and_then(|b| b.get(k))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
        };
        let env_repo = std::env::var("TOKEN_MONITOR_RS_UPDATE_REPO").ok();
        let repo = env_repo
            .or_else(|| saved.get("appUpdateRepo").and_then(Value::as_str).map(String::from))
            .map(|r| r.trim().to_string())
            .filter(|r| valid_repo(r));
        AppUpdateSettings {
            repo,
            last_checked_at: text("lastCheckedAt"),
            last_known_latest: block.and_then(|b| b.get("lastKnownLatest")).and_then(Latest::from_json),
            dismissed_version: text("dismissedVersion"),
            automatic: parse_boolean(saved.get("automaticAppUpdates"), false),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert(
            "appUpdate".into(),
            json!({
                "lastCheckedAt": self.last_checked_at,
                "lastKnownLatest": self.last_known_latest.as_ref().map(Latest::to_json),
                "dismissedVersion": self.dismissed_version,
            }),
        );
        out.insert("automaticAppUpdates".into(), json!(self.automatic));
        out.insert("appUpdateRepo".into(), json!(self.repo.clone().unwrap_or_default()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn round_trip_and_repo_validation() {
        let saved = json!({
            "appUpdateRepo": " me/token-monitor-rs ",
            "automaticAppUpdates": "yes",
            "appUpdate": {
                "lastCheckedAt": "2026-12-22T10:00:00.000Z",
                "lastKnownLatest": { "version": "0.2.0", "tag": "v0.2.0", "name": "v0.2.0", "htmlUrl": "u", "publishedAt": "" },
                "dismissedVersion": null
            }
        });
        let s = AppUpdateSettings::from_overlay(saved.as_object().unwrap());
        if std::env::var_os("TOKEN_MONITOR_RS_UPDATE_REPO").is_none() {
            assert_eq!(s.repo.as_deref(), Some("me/token-monitor-rs"));
        }
        assert!(s.automatic);
        assert_eq!(s.last_known_latest.as_ref().unwrap().version, "0.2.0");
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(AppUpdateSettings::from_overlay(&out), s);
        let bad = json!({ "appUpdateRepo": "https://github.com/x/y" });
        if std::env::var_os("TOKEN_MONITOR_RS_UPDATE_REPO").is_none() {
            assert_eq!(AppUpdateSettings::from_overlay(bad.as_object().unwrap()).repo, None);
        }
    }
}
