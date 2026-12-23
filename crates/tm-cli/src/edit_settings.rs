//! `tm settings` (upstream `src/agent/editSettings.js`): edit individual
//! settings of the saved role. Nothing is written until "Save changes".

use serde_json::{Map, Value, json};
use tm_limits::http::Transport;

use crate::config::Env;
use crate::preferences::{SWITCHES, database_prompt, platform_switches, titles_prompt};
use crate::prompts::{Choice, Ui};
use crate::roles::{configure_role, hub_connection, infer_role, read_role, role_path};
use crate::settings::{read_settings, save_settings, settings_path};
use crate::setup::{choose_tools, prompt_connection};

fn state(value: Option<bool>) -> &'static str {
    if value == Some(true) { "On" } else { "Off" }
}

/// `stripVTControlCharacters(hint).replace(/\p{Cc}/gu, ' ')`.
fn sanitize(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // CSI / OSC sequences.
            match chars.peek() {
                Some('[') => {
                    chars.next();
                    for n in chars.by_ref() {
                        if ('@'..='~').contains(&n) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    while let Some(n) = chars.next() {
                        if n == '\u{7}' || (n == '\u{1b}' && chars.peek() == Some(&'\\')) {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        out.push(if c.is_control() { ' ' } else { c });
    }
    out
}

fn pad_end(value: &str, width: usize) -> String {
    let len = value.chars().count();
    if len >= width { value.to_string() } else { format!("{value}{}", " ".repeat(width - len)) }
}

/// `editSettings(env, ui)`.
pub fn edit_settings(env: &Env, ui: &mut dyn Ui, transport: &dyn Transport) -> anyhow::Result<bool> {
    let mut config = read_role(env)?;
    let role_saved = config.as_ref().and_then(|c| c.get("role")).and_then(Value::as_str).map(String::from);
    let mut remote = if role_saved.as_deref() == Some("hub") { None } else { read_settings(&settings_path(env))? };
    let role = role_saved.clone().or_else(|| infer_role(env, remote.as_ref(), None).map(String::from));
    let Some(role) = role.filter(|r| !(r == "agent" && remote.is_none())) else {
        return configure_role(config.as_ref(), remote.as_ref(), env, ui, transport);
    };
    // Never copy an environment credential into the saved profile.
    if config.is_none() && role == "hub" {
        config = Some(
            json!({"role": role, "hub": {"host": "0.0.0.0", "port": 17321, "secret": ""}})
                .as_object()
                .cloned()
                .unwrap_or_default(),
        );
    }
    let mut config = config.unwrap_or_default();
    if role == "both" && !config.contains_key("local") {
        let mut local = Map::new();
        if let Some(c) = remote.as_ref().and_then(|r| r.get("clients")) {
            local.insert("clients".into(), c.clone());
        }
        config.insert("local".into(), Value::Object(local));
    }
    let name = match role.as_str() {
        "agent" => "Agent",
        "hub" => "Hub",
        _ => "Agent + Hub",
    };
    ui.intro(&format!("{}  Settings  /  {name}", crate::brand::agent_title()));
    let mut keys: Vec<String> =
        ["SYNC_SESSION_TITLES", "DATA_FILE", "DEVICE_ID", "CLIENTS", "HUB_URL", "SECRET", "HOST", "PORT"]
            .iter()
            .map(|k| k.to_string())
            .collect();
    keys.extend(SWITCHES.iter().map(|s| s.3.to_string()));
    let overrides: Vec<String> =
        keys.iter().map(|k| format!("TOKEN_MONITOR_{k}")).filter(|k| env.contains_key(k)).collect();
    if !overrides.is_empty() {
        ui.warn(&format!("Environment overrides saved settings: {}", overrides.join(", ")));
    }
    let features = platform_switches();
    let mut dirty = false;
    let mut focus: Option<String> = None;
    let cancel = |ui: &mut dyn Ui| {
        ui.cancel("No changes saved.");
        Ok(false)
    };
    loop {
        // Views over the mutable state for this round.
        let hub = if role == "agent" { None } else { config.get("hub").and_then(Value::as_object).cloned() };
        let agent: Option<Map<String, Value>> = match role.as_str() {
            "both" => config.get("local").and_then(Value::as_object).cloned(),
            "agent" => remote.clone(),
            _ => None,
        };
        let identity_device = if role == "both" {
            config.get("deviceId").and_then(Value::as_str).unwrap_or("").to_string()
        } else {
            remote.as_ref().and_then(|r| r.get("deviceId")).and_then(Value::as_str).unwrap_or("").to_string()
        };
        let mut options: Vec<(String, String, String)> = Vec::new();
        if let Some(hub) = &hub {
            let host = hub.get("host").and_then(Value::as_str).unwrap_or("");
            let port = hub.get("port").map(|p| p.to_string()).unwrap_or_default();
            options.push(("network".into(), "Hub connection".into(), format!("{host}:{port}")));
            options.push((
                "receive".into(),
                "Allow title sync".into(),
                state(hub.get("syncSessionTitles").and_then(Value::as_bool)).into(),
            ));
            options.push((
                "database".into(),
                "Hub database".into(),
                hub.get("dataFile").and_then(Value::as_str).unwrap_or("Default").into(),
            ));
        } else {
            let url = remote.as_ref().and_then(|r| r.get("hubUrl")).and_then(Value::as_str).unwrap_or("");
            options.push(("destination".into(), "Hub connection".into(), url.into()));
        }
        if let Some(agent) = &agent {
            options.push(("device".into(), "Device ID".into(), identity_device.clone()));
            let tools = crate::settings::saved_clients(agent).map(|c| c.join(", ")).filter(|s| !s.is_empty());
            options.push(("tools".into(), "AI tools".into(), tools.unwrap_or_else(|| "Default".into())));
            options.push((
                "share".into(),
                "Share session titles".into(),
                state(agent.get("syncSessionTitles").and_then(Value::as_bool)).into(),
            ));
            for (key, label, fallback, _) in &features {
                let on = agent.get(*key).and_then(Value::as_bool).unwrap_or(*fallback);
                options.push((key.to_string(), label.to_string(), state(Some(on)).into()));
            }
        }
        let mut choices: Vec<Choice> =
            options.iter().map(|(v, l, h)| Choice::new(v, &format!("{}{}", pad_end(l, 26), sanitize(h)))).collect();
        if dirty {
            choices.insert(0, Choice::new("save", "Save changes"));
        }
        choices.push(Choice::new("exit", if dirty { "Discard changes" } else { "Exit" }));
        let Some(key) = ui.select("Edit settings", &choices, focus.as_deref(), Some(16)) else { return cancel(ui) };
        if key == "exit" {
            ui.outro(if dirty { "Changes discarded." } else { "No changes." });
            return Ok(true);
        }
        if key == "save" {
            break;
        }
        match key.as_str() {
            "network" => {
                let Some(next) = hub_connection(ui, hub.as_ref()) else { return cancel(ui) };
                let target = config.entry("hub").or_insert_with(|| json!({}));
                if let Some(h) = target.as_object_mut() {
                    h.extend(next);
                }
            }
            "destination" => {
                let Some((hub_url, secret)) = prompt_connection(ui, remote.as_ref(), transport) else {
                    return cancel(ui);
                };
                if let Some(r) = remote.as_mut() {
                    if r.get("hubUrl").and_then(Value::as_str) != Some(hub_url.as_str()) {
                        r.insert("syncSessionTitles".into(), json!(false));
                    }
                    r.insert("hubUrl".into(), json!(hub_url));
                    r.insert("secret".into(), json!(secret));
                }
            }
            "device" => {
                let current = identity_device.clone();
                let validate = |v: &str| {
                    if (if v.is_empty() { current.as_str() } else { v }).trim().is_empty() {
                        Some("Enter a device ID.".to_string())
                    } else {
                        None
                    }
                };
                let Some(id) = ui.text("Device ID", &current, &current, &validate) else { return cancel(ui) };
                let device = (if id.is_empty() { current.as_str() } else { id.as_str() }).trim().to_string();
                let agent_target = if role == "both" {
                    config.get_mut("local").and_then(Value::as_object_mut)
                } else {
                    remote.as_mut()
                };
                if device != current
                    && let Some(a) = agent_target
                {
                    a.insert("syncSessionTitles".into(), json!(false));
                }
                if role == "both" {
                    config.insert("deviceId".into(), json!(device));
                } else if let Some(r) = remote.as_mut() {
                    r.insert("deviceId".into(), json!(device));
                }
            }
            "tools" | "share" => {
                let target = if role == "both" {
                    config.get_mut("local").and_then(Value::as_object_mut)
                } else {
                    remote.as_mut()
                };
                let Some(target) = target else { return cancel(ui) };
                let ok = if key == "tools" { choose_tools(ui, target) } else { titles_prompt(ui, target, false) };
                if !ok {
                    return cancel(ui);
                }
            }
            "database" | "receive" => {
                let Some(h) = config.get_mut("hub").and_then(Value::as_object_mut) else { return cancel(ui) };
                let ok = if key == "database" { database_prompt(ui, h, env) } else { titles_prompt(ui, h, true) };
                if !ok {
                    return cancel(ui);
                }
            }
            other => {
                let fallback = features.iter().find(|(k, ..)| *k == other).map(|f| f.2).unwrap_or(false);
                let target = if role == "both" {
                    config.get_mut("local").and_then(Value::as_object_mut)
                } else {
                    remote.as_mut()
                };
                if let Some(t) = target {
                    let on = t.get(other).and_then(Value::as_bool).unwrap_or(fallback);
                    t.insert(other.to_string(), json!(!on));
                }
            }
        }
        dirty = true;
        focus = Some(key);
    }
    if role == "agent" {
        if let Some(r) = &remote {
            save_settings(&settings_path(env), r)?;
        }
    } else {
        save_settings(&role_path(env), &config)?;
    }
    ui.outro("Saved. Restart tm to apply changes.");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::{Answer, Scripted};

    #[test]
    fn toggles_a_switch_and_saves() {
        let dir = std::env::temp_dir().join(format!("tm-cli-edit-{}", uuid::Uuid::new_v4()));
        let env: Env = [("TOKEN_MONITOR_SHARED_DIR".to_string(), dir.display().to_string())].into();
        let saved = json!({"hubUrl": "http://hub", "secret": "", "deviceId": "d"}).as_object().cloned().unwrap();
        save_settings(&settings_path(&env), &saved).unwrap();
        let mut ui = Scripted::new(vec![Answer::Select("watch".into()), Answer::Select("save".into())]);
        let t = tm_limits::http::FixtureTransport::new();
        assert!(edit_settings(&env, &mut ui, t.as_ref()).unwrap());
        let read = read_settings(&settings_path(&env)).unwrap().unwrap();
        assert_eq!(read["watch"], json!(false));
        assert!(ui.transcript[0].starts_with("intro"));
        assert!(ui.transcript.iter().any(|l| l.contains("Watch for file changes    On")));
        assert_eq!(sanitize("a\u{1b}[31mb\tc"), "ab c");
        let _ = std::fs::remove_dir_all(dir);
    }
}
