//! The saved CLI role (upstream `src/agent/roles.js`): Agent, Hub or
//! Agent + Hub, in the rewrite's `rs-cli-config.json`. Upstream's
//! `cli-config.json` is only read (never written) as a seed, and never for
//! its Hub secret.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::config::{Env, default_device_id, shared_data_dir};
use crate::preferences::{SWITCHES, default_database, preferences_prompt, valid_database, valid_preferences};
use crate::prompts::{Choice, Ui};
use crate::settings::{Saved, save_settings, settings_path};

pub const ROLES: [&str; 3] = ["agent", "hub", "both"];
pub const FILE_NAME: &str = "rs-cli-config.json";
pub const UPSTREAM_FILE_NAME: &str = "cli-config.json";

/// `rolePath(env)`.
pub fn role_path(env: &Env) -> PathBuf {
    shared_data_dir(env).join(FILE_NAME)
}

/// `inferRole(env, savedAgent, database)`: only for an unconfigured
/// launcher; `None` when ambiguous.
pub fn infer_role(env: &Env, saved_agent: Option<&Saved>, database: Option<&Path>) -> Option<&'static str> {
    let nonblank = |k: &str| env.get(k).is_some_and(|v| !v.trim().is_empty());
    let agent = saved_agent.is_some() || nonblank("TOKEN_MONITOR_HUB_URL");
    let explicit_hub =
        ["TOKEN_MONITOR_HOST", "TOKEN_MONITOR_PORT", "TOKEN_MONITOR_DATA_FILE"].iter().any(|k| nonblank(k));
    let default = default_database(env);
    let database = database.unwrap_or(&default);
    let hub = explicit_hub || std::fs::metadata(database).is_ok_and(|m| m.is_file() && m.len() > 0);
    if hub == agent {
        return None;
    }
    Some(if hub { "hub" } else { "agent" })
}

fn valid_role(saved: &Value) -> bool {
    let Some(obj) = saved.as_object() else { return false };
    let role = obj.get("role").and_then(Value::as_str).unwrap_or("");
    if obj.get("version") != Some(&json!(1)) || !ROLES.contains(&role) {
        return false;
    }
    let hub = obj.get("hub").filter(|h| h.is_object() || (!h.is_null() && **h != Value::Bool(false)));
    if role != "agent" && hub.is_none() {
        return false;
    }
    if role == "both" && !obj.get("deviceId").and_then(Value::as_str).is_some_and(|d| !d.trim().is_empty()) {
        return false;
    }
    if obj.get("local").is_some_and(|l| !valid_preferences(l)) {
        return false;
    }
    if let Some(hub) = hub {
        let Some(h) = hub.as_object() else { return false };
        if h.get("dataFile").is_some_and(|f| !f.as_str().is_some_and(valid_database))
            || h.get("syncSessionTitles").is_some_and(|v| !v.is_boolean())
            || !h.get("host").and_then(Value::as_str).is_some_and(|host| ["127.0.0.1", "0.0.0.0"].contains(&host))
            || !h.get("port").and_then(Value::as_i64).is_some_and(|p| (1..=65535).contains(&p))
            || !h.get("port").is_some_and(|p| p.is_i64() || p.is_u64())
            || !h.get("secret").is_some_and(Value::is_string)
        {
            return false;
        }
    }
    true
}

/// `readRole(env)`: the rewrite's role, else upstream's as a read-only seed
/// (with its Hub secret dropped). Invalid files never echo their content.
pub fn read_role(env: &Env) -> anyhow::Result<Option<Map<String, Value>>> {
    let path = role_path(env);
    match std::fs::read_to_string(&path) {
        Ok(data) => {
            let saved = serde_json::from_str::<Value>(&data).ok();
            match saved {
                Some(v) if valid_role(&v) => Ok(v.as_object().cloned()),
                _ => anyhow::bail!("Invalid {FILE_NAME}. Move it aside and run tm setup."),
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(read_upstream_seed(env)),
        Err(e) => Err(e.into()),
    }
}

fn read_upstream_seed(env: &Env) -> Option<Map<String, Value>> {
    let data = std::fs::read_to_string(shared_data_dir(env).join(UPSTREAM_FILE_NAME)).ok()?;
    let value = serde_json::from_str::<Value>(&data).ok().filter(valid_role)?;
    let mut seed = value.as_object()?.clone();
    if let Some(hub) = seed.get_mut("hub").and_then(Value::as_object_mut) {
        hub.insert("secret".into(), json!(""));
        // Upstream's database belongs to upstream's Hub.
        hub.remove("dataFile");
    }
    Some(seed)
}

fn obj(value: Option<&Value>) -> Option<Map<String, Value>> {
    value.and_then(Value::as_object).cloned()
}

/// `hubConnection(ui, old)`.
pub fn hub_connection(ui: &mut dyn Ui, old: Option<&Map<String, Value>>) -> Option<Map<String, Value>> {
    let old_host =
        old.and_then(|o| o.get("host")).and_then(Value::as_str).filter(|h| !h.is_empty()).unwrap_or("127.0.0.1");
    let host = ui.select(
        "Who can connect?",
        &[
            Choice::new("127.0.0.1", "This machine only"),
            Choice::new("0.0.0.0", "Other devices").hint("All IPv4 interfaces · use a trusted network or HTTPS proxy"),
        ],
        Some(old_host),
        None,
    )?;
    let default_port =
        old.and_then(|o| o.get("port")).and_then(Value::as_i64).filter(|p| *p != 0).unwrap_or(17321).to_string();
    let validate = |v: &str| {
        let v = if v.is_empty() { default_port.as_str() } else { v };
        let ok = !v.is_empty()
            && v.chars().all(|c| c.is_ascii_digit())
            && v.parse::<u64>().is_ok_and(|p| p > 0 && p <= 65535);
        if ok { None } else { Some("Enter a port from 1 to 65535.".to_string()) }
    };
    let port = ui.text("Hub port", &default_port, &default_port, &validate)?;
    let port: i64 = (if port.is_empty() { default_port.as_str() } else { port.as_str() }).parse().unwrap_or(17321);
    let local = host == "127.0.0.1";
    let saved_secret = old.and_then(|o| o.get("secret")).and_then(Value::as_str).unwrap_or("").to_string();
    let mut connection = old.cloned().unwrap_or_default();
    connection.insert("host".into(), json!(host));
    connection.insert("port".into(), json!(port));
    connection.insert("secret".into(), json!(saved_secret));
    if local && !saved_secret.is_empty() {
        let action = ui.select(
            "Hub secret",
            &[
                Choice::new("keep", "Keep saved secret"),
                Choice::new("replace", "Replace saved secret"),
                Choice::new("remove", "Remove saved secret"),
            ],
            Some("keep"),
            None,
        )?;
        if action == "keep" {
            return Some(connection);
        }
        if action == "remove" {
            connection.insert("secret".into(), json!(""));
            return Some(connection);
        }
    }
    let optional = local && saved_secret.is_empty();
    let keep_on_blank = !local && !saved_secret.is_empty();
    let mut message = if local { "New Hub secret" } else { "Hub secret (required)" };
    if optional {
        message = "Hub secret (optional, press Enter to skip)";
    }
    if keep_on_blank {
        message = "Hub secret (Enter to keep saved secret)";
    }
    let validate = |v: &str| {
        if !v.trim().is_empty() || optional || keep_on_blank {
            None
        } else {
            Some("Enter a shared secret.".to_string())
        }
    };
    let password = ui.password(message, &validate)?;
    let secret = if !password.trim().is_empty() {
        password.trim().to_string()
    } else if keep_on_blank {
        saved_secret
    } else {
        String::new()
    };
    connection.insert("secret".into(), json!(secret));
    Some(connection)
}

/// `configureRole(previous, agent, env, ui)`.
pub fn configure_role(
    previous: Option<&Map<String, Value>>,
    agent: Option<&Saved>,
    env: &Env,
    ui: &mut dyn Ui,
    transport: &dyn tm_limits::http::Transport,
) -> anyhow::Result<bool> {
    let cancel = |ui: &mut dyn Ui| {
        ui.cancel("No changes saved.");
        Ok(false)
    };
    ui.intro(&format!("{}  Setup", crate::brand::agent_title()));
    let initial = previous.and_then(|p| p.get("role")).and_then(Value::as_str).unwrap_or("agent");
    let Some(role) = ui.select(
        "How would you like to use Token Monitor?",
        &[
            Choice::new("agent", "Agent").hint("Sync this device to a Hub"),
            Choice::new("hub", "Hub").hint("Receive usage from other devices"),
            Choice::new("both", "Agent + Hub").hint("Host a Hub and track this device"),
        ],
        Some(initial),
        None,
    ) else {
        return cancel(ui);
    };
    let mut config = previous.cloned().unwrap_or_default();
    config.insert("role".into(), json!(role));
    if role == "agent" {
        if !crate::setup::setup(&settings_path(env), agent, env, ui, false, transport)? {
            return Ok(false);
        }
    } else {
        let old = obj(previous.and_then(|p| p.get("hub")));
        let Some(mut hub) = hub_connection(ui, old.as_ref()) else { return cancel(ui) };
        let mut local: Option<Map<String, Value>> = None;
        if role == "both" {
            let device = previous
                .and_then(|p| p.get("deviceId"))
                .and_then(Value::as_str)
                .filter(|d| !d.is_empty())
                .or_else(|| agent.and_then(|a| a.get("deviceId")).and_then(Value::as_str).filter(|d| !d.is_empty()))
                .map(String::from)
                .unwrap_or_else(default_device_id);
            let validate = |v: &str| {
                if (if v.is_empty() { device.as_str() } else { v }).trim().is_empty() {
                    Some("Enter a device ID.".to_string())
                } else {
                    None
                }
            };
            let Some(id) = ui.text("Local device ID", &device, &device, &validate) else { return cancel(ui) };
            let device_id = (if id.is_empty() { device.as_str() } else { id.as_str() }).trim().to_string();
            config.insert("deviceId".into(), json!(device_id));
            let mut prefs = match obj(previous.and_then(|p| p.get("local"))) {
                Some(l) => l,
                None => {
                    // Keep collection choices. The remote connection and
                    // title consent belong to the old Hub.
                    let mut l = Map::new();
                    if let Some(c) = agent.and_then(|a| a.get("clients")) {
                        l.insert("clients".into(), c.clone());
                    }
                    for (key, ..) in SWITCHES {
                        if let Some(v) = agent.and_then(|a| a.get(*key)) {
                            l.insert(key.to_string(), v.clone());
                        }
                    }
                    l
                }
            };
            if previous.and_then(|p| p.get("deviceId")).and_then(Value::as_str) != Some(device_id.as_str()) {
                prefs.insert("syncSessionTitles".into(), json!(false));
            }
            if !crate::setup::choose_tools(ui, &mut prefs) {
                return cancel(ui);
            }
            local = Some(prefs);
        }
        if !preferences_prompt(ui, local.as_mut(), Some(&mut hub), env) {
            return cancel(ui);
        }
        let host = hub.get("host").and_then(Value::as_str).unwrap_or("").to_string();
        let port = hub.get("port").and_then(Value::as_i64).unwrap_or(0);
        if hub.get("secret").and_then(Value::as_str).is_some_and(|s| !s.is_empty()) {
            ui.warn(&format!("Hub secret is stored in plain text in {}", role_path(env).display()));
        }
        if env.get("TOKEN_MONITOR_HOST").is_some_and(|v| !v.is_empty())
            || env.get("TOKEN_MONITOR_PORT").is_some_and(|v| !v.is_empty())
            || env.contains_key("TOKEN_MONITOR_SECRET")
        {
            ui.warn("Hub environment variables override saved values.");
        }
        let name = if role == "both" { "Agent + Hub" } else { "Hub" };
        match ui.confirm(&format!("Save {name} on {host}:{port}?"), true) {
            Some(true) => {}
            _ => return cancel(ui),
        }
        config.insert("hub".into(), Value::Object(hub));
        if let Some(local) = local {
            config.insert("local".into(), Value::Object(local));
        }
    }
    save_settings(&role_path(env), &config)?;
    if role != "agent" {
        ui.outro("Saved. Run tm to start.");
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prompts::{Answer, Scripted};

    fn temp_env() -> (Env, PathBuf) {
        let dir = std::env::temp_dir().join(format!("tm-cli-roles-{}", uuid::Uuid::new_v4()));
        let env: Env = [("TOKEN_MONITOR_SHARED_DIR".to_string(), dir.display().to_string())].into();
        (env, dir)
    }

    #[test]
    fn infers_only_unambiguous_roles() {
        let (mut env, dir) = temp_env();
        assert_eq!(infer_role(&env, None, None), None);
        env.insert("TOKEN_MONITOR_HUB_URL".into(), "http://hub".into());
        assert_eq!(infer_role(&env, None, None), Some("agent"));
        env.insert("TOKEN_MONITOR_PORT".into(), "1".into());
        assert_eq!(infer_role(&env, None, None), None);
        env.remove("TOKEN_MONITOR_HUB_URL");
        assert_eq!(infer_role(&env, None, None), Some("hub"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn configures_a_hub_role() {
        let (env, dir) = temp_env();
        let mut ui = Scripted::new(vec![
            Answer::Select("hub".into()),
            Answer::Select("0.0.0.0".into()),
            Answer::Text("18000".into()),
            Answer::Text("s3cret".into()),
            Answer::Confirm(false),
            Answer::Confirm(false),
            Answer::Confirm(true),
        ]);
        let t = tm_limits::http::FixtureTransport::new();
        assert!(configure_role(None, None, &env, &mut ui, t.as_ref()).unwrap());
        let saved = read_role(&env).unwrap().unwrap();
        assert_eq!(saved["role"], json!("hub"));
        assert_eq!(saved["hub"]["port"], json!(18000));
        assert_eq!(saved["hub"]["syncSessionTitles"], json!(false));
        assert!(ui.transcript.iter().any(|l| l.starts_with("warn Hub secret is stored in plain text")));
        assert!(ui.transcript.iter().any(|l| l == "confirm Save Hub on 0.0.0.0:18000? initial=true"));
        std::fs::write(role_path(&env), "{\"secret\": \"leak\"").unwrap();
        let err = read_role(&env).unwrap_err().to_string();
        assert!(!err.contains("leak"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
