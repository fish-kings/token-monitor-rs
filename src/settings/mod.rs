//! Reads the settings the upstream app already saved, so the rewrite tracks
//! the same clients on the same schedule. Writing settings arrives with the
//! settings panel (M3).

use std::path::PathBuf;

use serde_json::Value;
pub mod appearance;

use tm_collector::{CollectOptions, DEFAULT_ALL_TIME_SINCE};

/// Upstream default `refreshMs`.
const DEFAULT_REFRESH_MS: u64 = 15_000;
/// `DEFAULT_HOME_MODULE_ORDER` (`homeModulePreferences.js`).
pub const DEFAULT_HOME_MODULE_ORDER: &str = "limits,tool,model,session,device,trends,subscriptions";
/// Default `hiddenHomeModules` (`homeModulePreferences.js` defaults).
pub const DEFAULT_HIDDEN_HOME_MODULES: &str = "tool,device";
/// `HOME_MODULE_COUNT_MAX`
const HOME_MODULE_COUNT_MAX: i64 = 50;
/// `HOME_MODULE_COUNT_DEFAULTS`
const HOME_MODULE_COUNT_DEFAULTS: [(&str, usize); 4] = [("tool", 5), ("model", 5), ("session", 5), ("device", 4)];

#[derive(Debug, Clone)]
pub struct Settings {
    pub collect: CollectOptions,
    pub refresh_ms: u64,
    /// `deviceId`: this machine's id in synced device lists (empty → derived).
    pub device_id: Option<String>,
    /// `showToolIcons` (default on): brand / OS marks on rows, else dots.
    pub show_tool_icons: bool,
    /// `homeModuleOrder`, comma-separated module ids (normalized by Home).
    pub home_module_order: String,
    /// `hiddenHomeModules`, comma-separated module ids.
    pub hidden_home_modules: String,
    /// `homeModuleCounts`, already normalized (`normalizeHomeModuleCounts`).
    pub home_module_counts: [(&'static str, usize); 4],
    pub appearance: appearance::AppearanceSettings,
    pub source: Option<PathBuf>,
}

/// `sharedDataDir()` in upstream `src/shared/config.js`.
pub fn shared_data_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from)?;
    Some(if cfg!(target_os = "macos") {
        home.join("Library/Application Support/Token Monitor")
    } else if cfg!(target_os = "windows") {
        std::env::var_os("APPDATA").map(PathBuf::from).unwrap_or(home.join("AppData/Roaming")).join("Token Monitor")
    } else {
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or(home.join(".config")).join("Token Monitor")
    })
}

impl Settings {
    pub fn load() -> Self {
        let path = shared_data_dir().map(|d| d.join("settings.json"));
        let saved = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok());
        let mut settings = Settings {
            collect: CollectOptions::default(),
            refresh_ms: DEFAULT_REFRESH_MS,
            device_id: None,
            show_tool_icons: true,
            home_module_order: DEFAULT_HOME_MODULE_ORDER.into(),
            hidden_home_modules: DEFAULT_HIDDEN_HOME_MODULES.into(),
            home_module_counts: HOME_MODULE_COUNT_DEFAULTS,
            appearance: appearance::AppearanceSettings::default(),
            source: None,
        };
        let Some(saved) = saved else { return settings };
        settings.source = path;
        if let Some(clients) = saved.get("clients").and_then(Value::as_str) {
            let list: Vec<String> =
                clients.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
            if !list.is_empty() {
                settings.collect.clients = list;
            }
        }
        settings.collect.all_time_since = saved
            .get("allTimeSince")
            .and_then(Value::as_str)
            .filter(|s| is_day_key(s))
            .unwrap_or(DEFAULT_ALL_TIME_SINCE)
            .to_string();
        if let Some(ms) = saved.get("refreshMs").and_then(Value::as_u64).filter(|ms| *ms >= 1_000) {
            settings.refresh_ms = ms;
        }
        if let Some(projects) = saved.get("projectsEnabled").and_then(Value::as_bool) {
            settings.collect.projects = projects;
        }
        settings.device_id =
            saved.get("deviceId").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        // `toolIconsEnabled`: on unless explicitly turned off.
        settings.show_tool_icons = saved.get("showToolIcons").and_then(Value::as_bool) != Some(false);
        if let Some(order) = saved.get("homeModuleOrder").and_then(id_list) {
            settings.home_module_order = order;
        }
        if let Some(hidden) = saved.get("hiddenHomeModules").and_then(id_list) {
            settings.hidden_home_modules = hidden;
        }
        settings.home_module_counts = normalize_home_module_counts(saved.get("homeModuleCounts"));
        settings.appearance = appearance::AppearanceSettings::from_json(&saved);
        settings
    }

    /// `homeModuleCount(settings, id)`; unknown ids get 5.
    pub fn home_module_count(&self, id: &str) -> usize {
        self.home_module_counts.iter().find(|(k, _)| *k == id).map(|(_, n)| *n).unwrap_or(5)
    }
}

/// A module id list saved as a comma-separated string or an array.
fn id_list(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.clone()),
        Value::Array(items) => Some(items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")),
        _ => None,
    }
}

/// `normalizeHomeModuleCounts`: numbers (or numeric strings) truncated and
/// clamped to 1–50, anything else falls back to the default.
fn normalize_home_module_counts(value: Option<&Value>) -> [(&'static str, usize); 4] {
    HOME_MODULE_COUNT_DEFAULTS.map(|(id, fallback)| {
        let count = value.filter(|v| v.is_object()).and_then(|v| v.get(id)).and_then(|raw| match raw {
            Value::Number(n) => n.as_f64(),
            Value::String(s) if !s.trim().is_empty() => s.trim().parse::<f64>().ok(),
            _ => None,
        });
        let count =
            count.filter(|n| n.is_finite()).map(|n| (n.trunc() as i64).clamp(1, HOME_MODULE_COUNT_MAX) as usize);
        (id, count.unwrap_or(fallback))
    })
}

fn is_day_key(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn home_module_counts_normalize() {
        let saved = serde_json::json!({ "tool": 0, "model": "12.9", "session": 99, "device": "x" });
        assert_eq!(
            normalize_home_module_counts(Some(&saved)),
            [("tool", 1), ("model", 12), ("session", 50), ("device", 4)]
        );
        assert_eq!(normalize_home_module_counts(None), HOME_MODULE_COUNT_DEFAULTS);
    }
}
