//! Agent settings (upstream `src/agent/settings.js`): the saved Hub
//! destination, shared secret, device id and collection preferences.
//!
//! The rewrite saves `rs-agent-config.json`. Upstream's `agent-config.json`
//! is read once, read-only, as a seed (destination, device and preferences;
//! never its secret — upstream's stored credentials are not read).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::{Arg, Env, default_device_id, shared_data_dir};
use crate::preferences::{SWITCHES, valid_preferences};

pub const DEFAULT_HUB: &str = "http://127.0.0.1:17321";
pub const FILE_NAME: &str = "rs-agent-config.json";
pub const UPSTREAM_FILE_NAME: &str = "agent-config.json";

/// `settingsPath(env)`.
pub fn settings_path(env: &Env) -> PathBuf {
    shared_data_dir(env).join(FILE_NAME)
}

/// `URL.parse(value)` reduced to what the agent checks: scheme, userinfo,
/// host, port and path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedUrl {
    pub scheme: String,
    pub host: String,
    pub port: Option<u16>,
    pub path: String,
    pub has_userinfo: bool,
}

impl ParsedUrl {
    /// `url.host`: hostname plus a non-default port.
    pub fn host_with_port(&self) -> String {
        let default = if self.scheme == "https" { 443 } else { 80 };
        match self.port {
            Some(p) if p != default => format!("{}:{p}", self.host),
            _ => self.host.clone(),
        }
    }
}

pub fn parse_url(value: &str) -> Option<ParsedUrl> {
    let (scheme, rest) = value.split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if !["http", "https"].contains(&scheme.as_str()) {
        return None;
    }
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let close = inner.find(']')?;
        let host = format!("[{}]", inner[..close].to_ascii_lowercase());
        let after = &inner[close + 1..];
        let port = match after {
            "" | ":" => None,
            _ => Some(after.strip_prefix(':')?.parse::<u16>().ok()?),
        };
        (host, port)
    } else {
        match hostport.rsplit_once(':') {
            Some((h, "")) => (h.to_ascii_lowercase(), None),
            Some((h, p)) => (h.to_ascii_lowercase(), Some(p.parse::<u16>().ok()?)),
            None => (hostport.to_ascii_lowercase(), None),
        }
    };
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    let default = if scheme == "https" { 443 } else { 80 };
    let port = port.filter(|p| *p != default);
    let path = if tail.is_empty() { "/".to_string() } else { tail.to_string() };
    Some(ParsedUrl { scheme, host, port, path, has_userinfo: userinfo.is_some_and(|u| !u.is_empty() && u != ":") })
}

/// `normalizeHubUrl(value)`: an HTTP(S) URL without credentials, query,
/// fragment, whitespace or backslash; trailing slashes removed.
pub fn normalize_hub_url(value: &str) -> Option<String> {
    let lower = value.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return None;
    }
    if value.chars().any(|c| matches!(c, '?' | '#' | '\\') || c.is_whitespace()) {
        return None;
    }
    let url = parse_url(value)?;
    if url.has_userinfo {
        return None;
    }
    let port = url.port.map(|p| format!(":{p}")).unwrap_or_default();
    let href = format!("{}://{}{}{}", url.scheme, url.host, port, url.path);
    Some(href.trim_end_matches('/').to_string())
}

/// Saved agent settings (`version: 1` document).
pub type Saved = Map<String, Value>;

fn invalid(file: &Path) -> anyhow::Error {
    anyhow::anyhow!("Invalid agent settings in {}. Move the file aside and run setup again.", file.display())
}

/// `readSettings(file)`: `None` when missing; invalid content is an error
/// that never echoes the file (it may hold the secret).
pub fn read_settings(file: &Path) -> anyhow::Result<Option<Saved>> {
    let data = match std::fs::read_to_string(file) {
        Ok(d) => d,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let saved: Option<Saved> = serde_json::from_str::<Value>(&data).ok().and_then(|v| v.as_object().cloned());
    let Some(saved) = saved else { return Err(invalid(file)) };
    let ok = saved.get("version") == Some(&json!(1))
        && saved.get("hubUrl").and_then(Value::as_str).and_then(normalize_hub_url).is_some()
        && saved.get("secret").is_some_and(Value::is_string)
        && saved.get("deviceId").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty())
        && valid_preferences(&Value::Object(saved.clone()));
    if !ok {
        return Err(invalid(file));
    }
    Ok(Some(saved))
}

/// The rewrite's settings, else a read-only seed from upstream's file
/// (without its secret).
pub fn read_settings_or_seed(env: &Env) -> anyhow::Result<Option<Saved>> {
    let file = settings_path(env);
    if let Some(saved) = read_settings(&file)? {
        return Ok(Some(saved));
    }
    Ok(read_upstream_seed(&shared_data_dir(env).join(UPSTREAM_FILE_NAME)))
}

/// Upstream's `agent-config.json` as a seed: only when valid, and with the
/// secret dropped.
pub fn read_upstream_seed(file: &Path) -> Option<Saved> {
    let mut saved = read_settings(file).ok()??;
    saved.insert("secret".into(), json!(""));
    // Title consent was given for upstream's sender, not this one.
    saved.remove("syncSessionTitles");
    Some(saved)
}

/// `saveSettings(file, settings)`: `{version: 1, ...settings}`, written to a
/// unique temp file (0600) and renamed over the destination.
pub fn save_settings(file: &Path, settings: &Saved) -> anyhow::Result<()> {
    if let Some(dir) = file.parent() {
        create_private_dir(dir)?;
    }
    let mut doc = Map::new();
    doc.insert("version".into(), json!(1));
    for (k, v) in settings {
        if k != "version" {
            doc.insert(k.clone(), v.clone());
        }
    }
    let temp = PathBuf::from(format!("{}.{}", file.display(), uuid::Uuid::new_v4()));
    let result = (|| -> anyhow::Result<()> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&temp)?;
        use std::io::Write;
        handle.write_all(format!("{}\n", serde_json::to_string_pretty(&Value::Object(doc))?).as_bytes())?;
        handle.sync_all()?;
        std::fs::rename(&temp, file)?;
        Ok(())
    })();
    let _ = std::fs::remove_file(&temp);
    result
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// `resolveSettings(args, env, saved)`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Resolved {
    pub hub_url: String,
    pub secret: String,
    pub device_id: String,
    /// `--clients` / `TOKEN_MONITOR_CLIENTS` (an explicit CSV, may be empty).
    pub clients: Option<String>,
    /// Saved switches (and title consent for the same Hub and device).
    pub preferences: Map<String, Value>,
    /// The wizard's selection when no CSV override is set.
    pub selected_clients: Option<Vec<String>>,
}

fn arg_truthy(args: &std::collections::BTreeMap<String, Arg>, key: &str) -> Option<String> {
    match args.get(key) {
        Some(Arg::Value(v)) if !v.is_empty() => Some(v.clone()),
        Some(Arg::Flag) => Some("true".into()),
        _ => None,
    }
}

pub fn resolve_settings(args: &std::collections::BTreeMap<String, Arg>, env: &Env, saved: Option<&Saved>) -> Resolved {
    let env_nonempty = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let explicit_hub = arg_truthy(args, "hub")
        .or_else(|| arg_truthy(args, "hubUrl"))
        .or_else(|| env_nonempty("TOKEN_MONITOR_HUB_URL"));
    let saved_url = saved.and_then(|s| s.get("hubUrl")).and_then(Value::as_str).filter(|s| !s.is_empty());
    let hub_url = explicit_hub
        .or_else(|| saved_url.map(String::from))
        .unwrap_or_else(|| DEFAULT_HUB.to_string())
        .trim_end_matches('/')
        .to_string();
    // Never forward a saved credential to a different destination.
    let same_hub = saved.is_some_and(|s| {
        normalize_hub_url(&hub_url) == s.get("hubUrl").and_then(Value::as_str).and_then(normalize_hub_url)
    });
    let secret = match args.get("secret") {
        Some(Arg::Value(v)) => v.clone(),
        Some(Arg::Flag) => "true".into(),
        None => env.get("TOKEN_MONITOR_SECRET").cloned().unwrap_or_else(|| {
            if same_hub {
                saved.and_then(|s| s.get("secret")).and_then(Value::as_str).unwrap_or("").to_string()
            } else {
                String::new()
            }
        }),
    }
    .trim()
    .to_string();
    let device_id = arg_truthy(args, "device")
        .or_else(|| arg_truthy(args, "deviceId"))
        .or_else(|| env_nonempty("TOKEN_MONITOR_DEVICE_ID"))
        .or_else(|| {
            saved.and_then(|s| s.get("deviceId")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from)
        })
        .unwrap_or_else(default_device_id);
    let clients = match args.get("clients") {
        Some(Arg::Value(v)) => Some(v.clone()),
        Some(Arg::Flag) => Some("true".into()),
        None => env.get("TOKEN_MONITOR_CLIENTS").cloned(),
    };
    let mut preferences = Map::new();
    for (key, ..) in SWITCHES {
        if let Some(v) = saved.and_then(|s| s.get(*key)).filter(|v| !v.is_null()) {
            preferences.insert(key.to_string(), v.clone());
        }
    }
    if same_hub
        && saved.and_then(|s| s.get("deviceId")).and_then(Value::as_str) == Some(device_id.as_str())
        && saved.and_then(|s| s.get("syncSessionTitles")) == Some(&Value::Bool(true))
    {
        preferences.insert("syncSessionTitles".into(), Value::Bool(true));
    }
    let selected_clients = if clients.is_none() { saved.and_then(saved_clients) } else { None };
    Resolved { hub_url, secret, device_id, clients, preferences, selected_clients }
}

/// The saved `clients` array.
pub fn saved_clients(saved: &Saved) -> Option<Vec<String>> {
    saved
        .get("clients")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(String::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_args;

    #[test]
    fn hub_url_normalization() {
        assert_eq!(normalize_hub_url("http://127.0.0.1:17321/"), Some("http://127.0.0.1:17321".into()));
        assert_eq!(normalize_hub_url("HTTPS://Hub.Example:443/base/"), Some("https://hub.example/base".into()));
        assert_eq!(normalize_hub_url("http://u:p@hub"), None);
        assert_eq!(normalize_hub_url("http://hub/?q"), None);
        assert_eq!(normalize_hub_url("ftp://hub"), None);
        assert_eq!(normalize_hub_url("http://[::1]:8080"), Some("http://[::1]:8080".into()));
    }

    #[test]
    fn saved_secret_only_for_the_same_hub() {
        let saved: Saved = serde_json::from_value(json!({
            "version": 1, "hubUrl": "http://hub:1", "secret": "s", "deviceId": "mac", "syncSessionTitles": true, "watch": false
        }))
        .unwrap();
        let env = Env::new();
        let r = resolve_settings(&parse_args(&[]), &env, Some(&saved));
        assert_eq!((r.secret.as_str(), r.device_id.as_str()), ("s", "mac"));
        assert_eq!(r.preferences.get("syncSessionTitles"), Some(&json!(true)));
        assert_eq!(r.preferences.get("watch"), Some(&json!(false)));
        let other = resolve_settings(&parse_args(&["--hub".into(), "http://other".into()]), &env, Some(&saved));
        assert_eq!(other.secret, "");
        assert!(!other.preferences.contains_key("syncSessionTitles"));
    }

    #[test]
    fn save_and_read_round_trip() {
        let dir = std::env::temp_dir().join(format!("tm-cli-settings-{}", uuid::Uuid::new_v4()));
        let file = dir.join(FILE_NAME);
        let saved: Saved =
            serde_json::from_value(json!({"hubUrl": "http://hub", "secret": "", "deviceId": "d"})).unwrap();
        save_settings(&file, &saved).unwrap();
        let read = read_settings(&file).unwrap().unwrap();
        assert_eq!(read.get("version"), Some(&json!(1)));
        std::fs::write(&file, "{bad").unwrap();
        let err = read_settings(&file).unwrap_err().to_string();
        assert!(err.contains("Invalid agent settings"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
