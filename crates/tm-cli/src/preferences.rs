//! Collection switches and their prompts (upstream `src/agent/preferences.js`).

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::config::{Env, shared_data_dir};
use crate::prompts::{Choice, Ui};

/// `[key, label, default, env suffix]`.
pub const SWITCHES: &[(&str, &str, bool, &str)] = &[
    ("watch", "Watch for file changes", true, "WATCH"),
    ("limits", "Collect usage limits", true, "LIMITS_ENABLED"),
    ("history", "Usage history", true, "HISTORY_ENABLED"),
    ("projects", "Project statistics", true, "PROJECTS_ENABLED"),
    ("sessionArchive", "Session usage archive", true, "SESSION_USAGE_ARCHIVE_ENABLED"),
    ("wslScan", "Scan WSL from Windows", false, "WSL_SCAN"),
];

/// The switches offered on this platform (WSL only on Windows).
pub fn platform_switches() -> Vec<&'static (&'static str, &'static str, bool, &'static str)> {
    SWITCHES.iter().filter(|(key, ..)| *key != "wslScan" || cfg!(windows)).collect()
}

/// Every catalog client id (`CLIENT_IDS`).
pub fn client_ids() -> Vec<&'static str> {
    tm_core::catalog::CLIENTS.iter().map(|c| c.id).collect()
}

/// `validPreferences(value)`.
pub fn valid_preferences(value: &Value) -> bool {
    let Some(obj) = value.as_object() else { return false };
    let booleans = SWITCHES.iter().map(|(k, ..)| *k).chain(["syncSessionTitles"]);
    let ids = client_ids();
    booleans.into_iter().all(|k| obj.get(k).is_none_or(Value::is_boolean))
        && obj.get("clients").is_none_or(|c| {
            c.as_array()
                .is_some_and(|a| !a.is_empty() && a.iter().all(|id| id.as_str().is_some_and(|id| ids.contains(&id))))
        })
}

/// `validDatabase(file)`: an absolute `.sqlite` path.
pub fn valid_database(file: &str) -> bool {
    Path::new(file).is_absolute() && file.ends_with(".sqlite") && !file.contains('\0')
}

/// `defaultDatabase(env)`: the rewrite's own `hub/rs-devices.sqlite` in the
/// shared data directory (upstream's `hub/devices.sqlite` is never opened).
pub fn default_database(env: &Env) -> PathBuf {
    shared_data_dir(env).join("hub").join("rs-devices.sqlite")
}

fn get_bool(target: &Map<String, Value>, key: &str) -> Option<bool> {
    target.get(key).and_then(Value::as_bool)
}

/// `databasePrompt(ui, hub, env)`.
pub fn database_prompt(ui: &mut dyn Ui, hub: &mut Map<String, Value>, env: &Env) -> bool {
    let fallback = default_database(env).display().to_string();
    ui.info("Use the full path to an existing or new .sqlite file. Stop the previous Hub first. No data is copied.");
    let current = hub.get("dataFile").and_then(Value::as_str).unwrap_or(&fallback).to_string();
    let validate = |v: &str| {
        if v.is_empty() || valid_database(v.trim()) {
            None
        } else {
            Some("Enter an absolute path ending in .sqlite.".into())
        }
    };
    let Some(value) = ui.text("Hub database", &current, &current, &validate) else { return false };
    let file = if value.trim().is_empty() { current } else { value.trim().to_string() };
    if file == fallback {
        hub.remove("dataFile");
    } else {
        hub.insert("dataFile".into(), Value::String(file));
    }
    true
}

/// `titlesPrompt(ui, target, server)`.
pub fn titles_prompt(ui: &mut dyn Ui, target: &mut Map<String, Value>, server: bool) -> bool {
    let message = if server {
        "Allow devices to sync session titles?"
    } else {
        "Share this device’s session titles with the Hub?"
    };
    let Some(enabled) = ui.confirm(message, get_bool(target, "syncSessionTitles").unwrap_or(false)) else {
        return false;
    };
    target.insert("syncSessionTitles".into(), Value::Bool(enabled));
    true
}

/// `preferencesPrompt(ui, agent, hub, env)`.
pub fn preferences_prompt(
    ui: &mut dyn Ui,
    mut agent: Option<&mut Map<String, Value>>,
    mut hub: Option<&mut Map<String, Value>>,
    env: &Env,
) -> bool {
    if env.contains_key("TOKEN_MONITOR_SYNC_SESSION_TITLES") {
        ui.warn("TOKEN_MONITOR_SYNC_SESSION_TITLES overrides the saved title choices.");
    }
    if hub.is_some() && env.get("TOKEN_MONITOR_DATA_FILE").is_some_and(|v| !v.is_empty()) {
        ui.warn("TOKEN_MONITOR_DATA_FILE overrides the saved database.");
    }
    if let Some(hub) = hub.as_deref_mut()
        && !titles_prompt(ui, hub, true)
    {
        return false;
    }
    if let Some(agent) = agent.as_deref_mut()
        && !titles_prompt(ui, agent, false)
    {
        return false;
    }
    let Some(advanced) = ui.confirm("Configure advanced settings?", false) else { return false };
    if !advanced {
        return true;
    }
    if let Some(agent) = agent {
        let options = platform_switches();
        let choices: Vec<Choice> = options.iter().map(|(value, label, ..)| Choice::new(value, label)).collect();
        let initial: Vec<String> = options
            .iter()
            .filter(|(key, _, fallback, _)| get_bool(agent, key).unwrap_or(*fallback))
            .map(|(key, ..)| key.to_string())
            .collect();
        let Some(selected) = ui.multiselect("Agent features", &choices, &initial, false, None) else { return false };
        for (key, ..) in options {
            agent.insert(key.to_string(), Value::Bool(selected.iter().any(|s| s == key)));
        }
    }
    match hub {
        Some(hub) => database_prompt(ui, hub, env),
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::prompts::{Answer, Scripted};

    #[test]
    fn validates_preferences() {
        assert!(valid_preferences(&json!({"watch": true, "clients": ["claude"]})));
        assert!(!valid_preferences(&json!({"watch": "yes"})));
        assert!(!valid_preferences(&json!({"clients": []})));
        assert!(!valid_preferences(&json!({"clients": ["nope"]})));
        assert!(valid_database("/tmp/a.sqlite"));
        assert!(!valid_database("a.sqlite"));
    }

    #[test]
    fn advanced_features_prompt() {
        let mut ui = Scripted::new(vec![
            Answer::Confirm(true),
            Answer::Confirm(true),
            Answer::Multi(vec!["watch".into(), "history".into()]),
        ]);
        let mut agent = Map::new();
        assert!(preferences_prompt(&mut ui, Some(&mut agent), None, &Env::new()));
        assert_eq!(agent.get("syncSessionTitles"), Some(&json!(true)));
        assert_eq!(agent.get("watch"), Some(&json!(true)));
        assert_eq!(agent.get("limits"), Some(&json!(false)));
    }
}
