//! `tm setup` for the Agent (upstream `src/agent/setup.js`).

use std::path::Path;

use serde_json::{Map, Value, json};
use tm_limits::http::Transport;

use crate::config::{Env, default_device_id};
use crate::diagnostics::{check_hub, detected_tools};
use crate::preferences::{client_ids, preferences_prompt};
use crate::prompts::{Choice, Ui};
use crate::settings::{DEFAULT_HUB, Saved, normalize_hub_url, parse_url, save_settings};

/// `promptConnection(ui, saved)`: the Hub URL and secret, verified against
/// the Hub before returning.
pub fn prompt_connection(
    ui: &mut dyn Ui,
    saved: Option<&Map<String, Value>>,
    transport: &dyn Transport,
) -> Option<(String, String)> {
    let mut default_url = saved
        .and_then(|s| s.get("hubUrl"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_HUB)
        .to_string();
    loop {
        let fallback = default_url.clone();
        let validate = move |v: &str| {
            let value = if v.is_empty() { fallback.as_str() } else { v };
            if normalize_hub_url(value.trim()).is_some() {
                None
            } else {
                Some("Enter an HTTP(S) URL without credentials, query or fragment.".to_string())
            }
        };
        let input = ui.text("Hub URL", &default_url, &default_url, &validate)?;
        let hub_url = normalize_hub_url(input.trim())?;
        let host = parse_url(&hub_url).map(|u| u.host).unwrap_or_default();
        if hub_url.starts_with("http://") && !["localhost", "127.0.0.1", "[::1]"].contains(&host.as_str()) {
            let proceed = ui.confirm("HTTP sends the secret and usage unencrypted. Continue?", false)?;
            if !proceed {
                return None;
            }
        }
        let previous = saved
            .filter(|s| s.get("hubUrl").and_then(Value::as_str) == Some(hub_url.as_str()))
            .and_then(|s| s.get("secret"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let message = if previous.is_some() {
            "Shared secret (Enter to keep saved secret)"
        } else {
            "Shared secret (leave empty for a local Hub without authentication)"
        };
        let password = ui.password(message, &|_| None)?;
        let secret =
            if password.trim().is_empty() { previous.unwrap_or_default() } else { password.trim().to_string() };
        ui.spinner_start("Checking Hub access");
        match check_hub(transport, &hub_url, &secret) {
            Ok(()) => ui.spinner_stop("Hub access verified", 0),
            Err(error) => {
                ui.spinner_stop(&error.to_string(), 1);
                let retry = ui.confirm("Edit connection details and retry?", true)?;
                if !retry {
                    return None;
                }
                default_url = hub_url;
                continue;
            }
        }
        return Some((hub_url, secret));
    }
}

/// `chooseTools(ui, saved)`: default tools (`clients` removed) or a choice.
pub fn choose_tools(ui: &mut dyn Ui, saved: &mut Map<String, Value>) -> bool {
    let detected = detected_tools(&client_ids().join(","));
    ui.info(&format!(
        "Local sources: {}",
        if detected.is_empty() { "none detected yet".to_string() } else { detected.join(", ") }
    ));
    let has_custom = saved.get("clients").is_some_and(|c| !c.is_null());
    let Some(mode) = ui.select(
        "Which AI tools should this device track?",
        &[
            Choice::new("default", "Default tools").hint("includes future defaults"),
            Choice::new("custom", "Choose tools"),
        ],
        Some(if has_custom { "custom" } else { "default" }),
        None,
    ) else {
        return false;
    };
    if mode == "custom" {
        let options: Vec<Choice> = tm_core::catalog::CLIENTS
            .iter()
            .map(|c| {
                let choice = Choice::new(c.id, c.label);
                if detected.iter().any(|d| d == c.label) { choice.hint("detected") } else { choice }
            })
            .collect();
        let initial: Vec<String> = crate::settings::saved_clients(saved).unwrap_or_default();
        let Some(clients) = ui.multiselect("Select tools", &options, &initial, true, Some(10)) else { return false };
        saved.insert("clients".into(), json!(clients));
    } else {
        // `saved.clients = undefined`: JSON.stringify drops it.
        saved.remove("clients");
    }
    true
}

/// `setup(file, saved, env, ui, showTitle)`.
pub fn setup(
    file: &Path,
    saved: Option<&Saved>,
    env: &Env,
    ui: &mut dyn Ui,
    show_title: bool,
    transport: &dyn Transport,
) -> anyhow::Result<bool> {
    if show_title {
        ui.intro(&format!("{}  Agent setup", crate::brand::agent_title()));
    }
    let overrides: Vec<String> = ["HUB_URL", "SECRET", "DEVICE_ID", "CLIENTS"]
        .iter()
        .map(|k| format!("TOKEN_MONITOR_{k}"))
        .filter(|k| {
            env.get(k).is_some_and(|v| !v.is_empty())
                || (["TOKEN_MONITOR_CLIENTS", "TOKEN_MONITOR_SECRET"].contains(&k.as_str()) && env.contains_key(k))
        })
        .collect();
    if !overrides.is_empty() {
        ui.warn(&format!(
            "Environment or .env overrides take priority when running: {}. Setup only tests and saves the values entered here.",
            overrides.join(", ")
        ));
    }
    let cancel = |ui: &mut dyn Ui| {
        ui.cancel("No changes saved.");
        Ok(false)
    };
    let Some((hub_url, secret)) = prompt_connection(ui, saved, transport) else { return cancel(ui) };
    let device = saved
        .and_then(|s| s.get("deviceId"))
        .and_then(Value::as_str)
        .filter(|d| !d.is_empty())
        .map(String::from)
        .unwrap_or_else(default_device_id);
    let validate = |v: &str| {
        if (if v.is_empty() { device.as_str() } else { v }).trim().is_empty() {
            Some("Enter a device ID.".to_string())
        } else {
            None
        }
    };
    let Some(device_id) = ui.text("Unique device ID", &device, &device, &validate) else { return cancel(ui) };
    let device_id = device_id.trim().to_string();
    let mut draft = saved.cloned().unwrap_or_default();
    draft.insert("hubUrl".into(), json!(hub_url));
    draft.insert("secret".into(), json!(secret));
    draft.insert("deviceId".into(), json!(device_id));
    let saved_url = saved.and_then(|s| s.get("hubUrl")).and_then(Value::as_str);
    let saved_device = saved.and_then(|s| s.get("deviceId")).and_then(Value::as_str);
    if saved_url != Some(hub_url.as_str()) || saved_device != Some(device_id.as_str()) {
        draft.insert("syncSessionTitles".into(), json!(false));
    }
    if !choose_tools(ui, &mut draft) || !preferences_prompt(ui, Some(&mut draft), None, env) {
        return cancel(ui);
    }
    let clients = crate::settings::saved_clients(&draft);
    let tools = match &clients {
        Some(c) => c.join(", "),
        None => format!("Default tools ({})", tm_core::catalog::default_client_ids().len()),
    };
    let titles = if draft.get("syncSessionTitles") == Some(&Value::Bool(true)) { "On" } else { "Off" };
    ui.note(
        &[
            hub_url.clone(),
            device_id.clone(),
            tools,
            format!("Share titles: {titles}"),
            file.display().to_string(),
            "The shared secret is stored in plain text. Keep this file private.".to_string(),
        ]
        .join("\n"),
        "Review settings",
    );
    match ui.confirm("Save Agent settings?", true) {
        Some(true) => {}
        _ => return cancel(ui),
    }
    save_settings(file, &draft)?;
    ui.outro("Saved. Run tm to open the dashboard and sync, or tm preview to inspect usage without uploading.");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use tm_limits::http::FixtureTransport;

    use super::*;
    use crate::prompts::{Answer, Scripted};

    #[test]
    fn agent_setup_saves_after_a_verified_hub() {
        let dir = std::env::temp_dir().join(format!("tm-cli-setup-{}", uuid::Uuid::new_v4()));
        let file = dir.join(crate::settings::FILE_NAME);
        let t = FixtureTransport::new();
        t.respond_json("http://127.0.0.1:9/api/health", 200, &json!({"ok": true, "role": "hub"}));
        t.respond(
            "http://127.0.0.1:9/api/sync/content",
            Ok(tm_limits::http::Response::new(
                200,
                vec![("content-type".into(), "application/json".into())],
                b"{}".to_vec(),
            )),
        );
        let mut ui = Scripted::new(vec![
            Answer::Text("http://127.0.0.1:9/".into()),
            Answer::Text("pw".into()),
            Answer::Text("laptop".into()),
            Answer::Select("custom".into()),
            Answer::Multi(vec!["claude".into(), "codex".into()]),
            Answer::Confirm(true),
            Answer::Confirm(false),
            Answer::Confirm(true),
        ]);
        assert!(setup(&file, None, &Env::new(), &mut ui, true, t.as_ref()).unwrap());
        let saved = crate::settings::read_settings(&file).unwrap().unwrap();
        assert_eq!(saved["hubUrl"], json!("http://127.0.0.1:9"));
        assert_eq!(saved["deviceId"], json!("laptop"));
        assert_eq!(saved["clients"], json!(["claude", "codex"]));
        assert_eq!(saved["syncSessionTitles"], json!(true));
        assert!(ui.transcript.iter().any(|l| l == "spinner-stop 0 Hub access verified"));
        let _ = std::fs::remove_dir_all(dir);
    }
}
