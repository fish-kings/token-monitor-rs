//! Multi-device sync settings (upstream `settings/defaults.mts` hub keys,
//! `normalizeHubMode`, `normalizeHubPort`, `normalizeHubHostHttpsUrl` and
//! `normalizeSyncUploadIntervalMs` in `main.js`).
//!
//! Same JSON keys and values as upstream: `hubMode` (`local` | `client` |
//! `host` | `icloud`), `hubUrl`, `hubHostPort`, `hubHostHttpsUrl`,
//! `hubSyncSessionTitles`, `syncUploadIntervalMs`, `lastPostedDeviceId`,
//! `hubProfiles` / `activeHubProfileId` (`hubProfiles.js`), `icloudWriterId`,
//! `icloudRetiredDeviceIds`, `deviceIconOverrides` (`deviceIcons.js`).
//!
//! Two deliberate differences:
//! - The shared secrets (`secret`, `hubHostSecret`, each Hub profile's
//!   `secret`) never live in settings: they are kept in the rewrite's
//!   credential store (keychain service `Token Monitor RS`, see
//!   [`crate::sync::secrets`]).
//! - These keys are read from the rewrite's own `rs-settings.json` only,
//!   never from the upstream app's `settings.json`, so an upstream Hub
//!   connection is not silently adopted (the default is `local`).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

/// `HUB_DEFAULT_PORT`
pub const HUB_DEFAULT_PORT: u16 = 17321;

/// `hubMode`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HubMode {
    /// Local only (sync off).
    #[default]
    Local,
    /// Connect to a Hub.
    Client,
    /// Host a Hub on this device.
    Host,
    /// iCloud Drive (macOS only).
    Icloud,
}

impl HubMode {
    pub const ALL: [HubMode; 4] = [HubMode::Local, HubMode::Client, HubMode::Host, HubMode::Icloud];

    pub fn id(self) -> &'static str {
        match self {
            HubMode::Local => "local",
            HubMode::Client => "client",
            HubMode::Host => "host",
            HubMode::Icloud => "icloud",
        }
    }

    /// `#hubModeOptions` labels.
    pub fn label_key(self) -> &'static str {
        match self {
            HubMode::Local => "settings.sync.localOnly",
            HubMode::Client => "settings.sync.connectHub",
            HubMode::Host => "settings.sync.hostHub",
            HubMode::Icloud => "settings.sync.icloud",
        }
    }

    /// `SHARED_SYNC_MODES`: modes whose stats combine several devices.
    pub fn is_shared(self) -> bool {
        self != HubMode::Local
    }

    /// `normalizeHubMode(value, fallback, platform)`: iCloud is macOS only.
    pub fn normalize(value: &str, fallback: HubMode) -> HubMode {
        let v = value.trim();
        if v == "icloud" && !cfg!(target_os = "macos") {
            return if fallback == HubMode::Icloud { HubMode::Local } else { fallback };
        }
        HubMode::ALL.into_iter().find(|m| m.id() == v).unwrap_or(fallback)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SyncSettings {
    pub hub_mode: HubMode,
    /// `hubUrl`: the Hub to connect to in client mode.
    pub hub_url: String,
    /// `hubHostPort`
    pub hub_host_port: u16,
    /// `hubHostHttpsUrl`: HTTPS reverse-proxy address for Host mode. An
    /// invalid saved address stays as saved so Host startup fails closed.
    pub hub_host_https_url: String,
    /// `hubSyncSessionTitles`: the hosted Hub accepts session titles.
    pub hub_sync_session_titles: bool,
    /// `syncUploadIntervalMs`: 0 (live), 10, 20 or 30 minutes.
    pub sync_upload_interval_ms: u64,
    /// `lastPostedDeviceId`: the device id last uploaded to the current
    /// destination (cleared when the destination changes).
    pub last_posted_device_id: String,
    /// `hubProfiles` (the secret of each lives in the credential store).
    pub hub_profiles: Vec<HubProfile>,
    /// `activeHubProfileId`
    pub active_hub_profile_id: String,
    /// `icloudWriterId`: owns this Mac's iCloud deletion/subscription files.
    pub icloud_writer_id: String,
    /// `icloudRetiredDeviceIds`: former iCloud identities awaiting cleanup.
    pub icloud_retired_device_ids: Vec<String>,
    /// `deviceIconOverrides`: `{scope: {deviceId: kind}}` (`deviceIcons.js`).
    pub device_icon_overrides: BTreeMap<String, BTreeMap<String, String>>,
}

/// One saved Hub connection (`hubProfiles[]` without `secret`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubProfile {
    pub id: String,
    pub name: String,
    pub hub_url: String,
    pub device_id: String,
}

/// `DEVICE_KINDS` an icon override may name.
const DEVICE_ICON_KINDS: [&str; 8] =
    ["computer", "desktop", "laptop", "mini", "workstation", "linux", "server", "cloud"];

/// `normalizeDeviceIconOverrides`
pub fn normalize_device_icon_overrides(input: Option<&Value>) -> BTreeMap<String, BTreeMap<String, String>> {
    let Some(scopes) = input.and_then(Value::as_object) else { return BTreeMap::new() };
    scopes
        .iter()
        .take(128)
        .map(|(scope, values)| {
            let values = values
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(|(id, kind)| {
                    let kind = kind.as_str()?;
                    (id.len() <= 256 && DEVICE_ICON_KINDS.contains(&kind)).then(|| (id.clone(), kind.to_string()))
                })
                .take(256)
                .collect();
            (scope.clone(), values)
        })
        .collect()
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

/// `normalizeHubPort`: 1–65535, else the default.
pub fn normalize_hub_port(value: Option<&Value>) -> u16 {
    let n = tm_sync::interval::json_number(value);
    if n.is_finite() && n.fract() == 0.0 && (1.0..=65535.0).contains(&n) { n as u16 } else { HUB_DEFAULT_PORT }
}

impl Default for SyncSettings {
    /// `createDefaultSettings` hub keys (environment overrides included).
    fn default() -> Self {
        let env_hub_url = env("TOKEN_MONITOR_HUB_URL").unwrap_or_default();
        let port = env("TOKEN_MONITOR_PORT").and_then(|p| p.parse::<f64>().ok()).filter(|p| *p >= 1.0);
        SyncSettings {
            hub_mode: if env_hub_url.is_empty() { HubMode::Local } else { HubMode::Client },
            hub_url: env_hub_url,
            hub_host_port: port.map(|p| p.min(65535.0) as u16).unwrap_or(HUB_DEFAULT_PORT),
            hub_host_https_url: String::new(),
            hub_sync_session_titles: env("TOKEN_MONITOR_SYNC_SESSION_TITLES")
                .is_some_and(|v| ["1", "true", "yes", "on"].contains(&v.to_lowercase().as_str())),
            sync_upload_interval_ms: tm_sync::interval::normalize_interval_value(
                env("TOKEN_MONITOR_SYNC_UPLOAD_INTERVAL_MS").map(Value::String).as_ref(),
            ),
            last_posted_device_id: String::new(),
            hub_profiles: Vec::new(),
            active_hub_profile_id: String::new(),
            icloud_writer_id: String::new(),
            icloud_retired_device_ids: Vec::new(),
            device_icon_overrides: BTreeMap::new(),
        }
    }
}

impl SyncSettings {
    /// Read from `saved` (the rewrite's own overlay). A config saved before
    /// `hubMode` existed infers it from `hubUrl`.
    pub fn from_json(saved: &Map<String, Value>) -> Self {
        let mut s = SyncSettings::default();
        let str_of = |key: &str| saved.get(key).and_then(Value::as_str).map(str::to_string);
        if let Some(url) = str_of("hubUrl") {
            s.hub_url = url;
        }
        let mode = match saved.get("hubMode") {
            None if !s.hub_url.trim().is_empty() => "client".to_string(),
            None => s.hub_mode.id().to_string(),
            Some(v) => v.as_str().unwrap_or("").to_string(),
        };
        s.hub_mode = HubMode::normalize(&mode, HubMode::Local);
        if saved.contains_key("hubHostPort") {
            s.hub_host_port = normalize_hub_port(saved.get("hubHostPort"));
        }
        if let Some(url) = str_of("hubHostHttpsUrl") {
            s.hub_host_https_url = tm_hub::normalize_hub_host_https_url(&url).unwrap_or(url);
        }
        if let Some(Value::Bool(b)) = saved.get("hubSyncSessionTitles") {
            s.hub_sync_session_titles = *b;
        }
        if saved.contains_key("syncUploadIntervalMs") {
            s.sync_upload_interval_ms = tm_sync::interval::normalize_interval_value(saved.get("syncUploadIntervalMs"));
        }
        s.last_posted_device_id = str_of("lastPostedDeviceId").unwrap_or_default();
        s.hub_profiles = saved
            .get("hubProfiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|p| {
                let f = |k: &str| p.get(k).and_then(Value::as_str).map(str::to_string);
                Some(HubProfile { id: f("id")?, name: f("name")?, hub_url: f("hubUrl")?, device_id: f("deviceId")? })
            })
            .collect();
        let active = str_of("activeHubProfileId").unwrap_or_default();
        if s.hub_profiles.iter().any(|p| p.id == active) {
            s.active_hub_profile_id = active;
        }
        s.icloud_writer_id = str_of("icloudWriterId").unwrap_or_default();
        s.icloud_retired_device_ids = saved
            .get("icloudRetiredDeviceIds")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|id| !id.trim().is_empty())
            .map(str::to_string)
            .collect();
        s.device_icon_overrides = normalize_device_icon_overrides(saved.get("deviceIconOverrides"));
        s
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("hubMode".into(), json!(self.hub_mode.id()));
        out.insert("hubUrl".into(), json!(self.hub_url));
        out.insert("hubHostPort".into(), json!(self.hub_host_port));
        out.insert("hubHostHttpsUrl".into(), json!(self.hub_host_https_url));
        out.insert("hubSyncSessionTitles".into(), json!(self.hub_sync_session_titles));
        out.insert("syncUploadIntervalMs".into(), json!(self.sync_upload_interval_ms));
        out.insert("lastPostedDeviceId".into(), json!(self.last_posted_device_id));
        out.insert(
            "hubProfiles".into(),
            Value::Array(
                self.hub_profiles
                    .iter()
                    .map(|p| json!({ "id": p.id, "name": p.name, "hubUrl": p.hub_url, "deviceId": p.device_id }))
                    .collect(),
            ),
        );
        out.insert("activeHubProfileId".into(), json!(self.active_hub_profile_id));
        out.insert("icloudWriterId".into(), json!(self.icloud_writer_id));
        out.insert("icloudRetiredDeviceIds".into(), json!(self.icloud_retired_device_ids));
        out.insert("deviceIconOverrides".into(), json!(self.device_icon_overrides));
    }

    /// `deviceIconScope`: the shared destination the icon overrides belong
    /// to (`icloud`, the Hub URL, or `local`).
    pub fn device_icon_scope(&self) -> String {
        let url = match self.hub_mode {
            HubMode::Icloud => return "icloud".into(),
            HubMode::Host => format!("http://127.0.0.1:{}", self.hub_host_port),
            HubMode::Client => self.hub_url.trim().to_string(),
            HubMode::Local => String::new(),
        };
        let url = url.trim_end_matches('/').to_string();
        if url.is_empty() { "local".into() } else { url }
    }

    /// `deviceIconOverride(settings, deviceId)`: the saved kind or `auto`.
    pub fn device_icon_override(&self, device_id: &str) -> &str {
        self.device_icon_overrides
            .get(&self.device_icon_scope())
            .and_then(|values| values.get(device_id))
            .map(String::as_str)
            .unwrap_or("auto")
    }

    /// `deviceIconPatch`: save `kind` for `device_id` in the current scope
    /// (`auto` or the detected kind removes the override).
    pub fn set_device_icon(&mut self, device_id: &str, kind: &str, detected: &str) {
        let scope = self.device_icon_scope();
        let detected = if detected == "computer" || detected.is_empty() { "desktop" } else { detected };
        let values = self.device_icon_overrides.entry(scope).or_default();
        if kind == "auto" || kind == detected || !DEVICE_ICON_KINDS.contains(&kind) {
            values.remove(device_id);
        } else {
            values.insert(device_id.to_string(), kind.to_string());
        }
    }

    /// `hubBase`: origin + path without a trailing slash.
    pub fn hub_base(value: &str) -> String {
        let text = value.trim();
        text.trim_end_matches('/').to_string()
    }

    /// `prepareHubProfilePatch`'s `invalid_hub_url` check: `http(s)://host…`.
    pub fn valid_hub_url(value: &str) -> bool {
        let v = value.trim().to_lowercase();
        let rest = v.strip_prefix("http://").or_else(|| v.strip_prefix("https://"));
        rest.is_some_and(|r| {
            let host = r.split(['/', '?', '#']).next().unwrap_or("");
            !host.is_empty() && !host.contains(char::is_whitespace)
        })
    }

    /// `connectionEndpoint`: the URL's `host` (with port), or empty.
    pub fn endpoint_host(value: &str) -> String {
        if !Self::valid_hub_url(value) {
            return String::new();
        }
        let v = value.trim();
        let rest = v.split_once("://").map(|(_, r)| r).unwrap_or("");
        let host = rest.split(['/', '?', '#']).next().unwrap_or("");
        host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host).to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_and_round_trip() {
        let s = SyncSettings::from_json(&Map::new());
        assert_eq!(s.hub_mode, HubMode::Local);
        assert_eq!(s.hub_host_port, HUB_DEFAULT_PORT);
        assert_eq!(s.sync_upload_interval_ms, 0);
        let saved = json!({ "hubMode": "host", "hubHostPort": "18000", "syncUploadIntervalMs": 600000,
            "hubHostHttpsUrl": "https://Hub.Example.com/", "hubUrl": "http://a:1" });
        let s = SyncSettings::from_json(saved.as_object().unwrap());
        assert_eq!(s.hub_mode, HubMode::Host);
        assert_eq!(s.hub_host_port, 18000);
        assert_eq!(s.sync_upload_interval_ms, 600_000);
        assert_eq!(s.hub_host_https_url, "https://hub.example.com:443");
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(SyncSettings::from_json(&out), s);
        assert!(out.get("secret").is_none() && out.get("hubHostSecret").is_none());
    }

    #[::core::prelude::v1::test]
    fn legacy_mode_inference_and_validation() {
        let s = SyncSettings::from_json(json!({ "hubUrl": "http://hub:17321" }).as_object().unwrap());
        assert_eq!(s.hub_mode, HubMode::Client);
        let s = SyncSettings::from_json(json!({ "hubMode": "bogus", "syncUploadIntervalMs": 5 }).as_object().unwrap());
        assert_eq!(s.hub_mode, HubMode::Local);
        assert_eq!(s.sync_upload_interval_ms, 0);
        assert!(SyncSettings::valid_hub_url("https://hub.example:8787/"));
        assert!(!SyncSettings::valid_hub_url("ftp://x"));
        assert_eq!(SyncSettings::endpoint_host("http://Hub-Host:17321/api"), "hub-host:17321");
        assert_eq!(normalize_hub_port(Some(&json!(0))), HUB_DEFAULT_PORT);
    }
}
