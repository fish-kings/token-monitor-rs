//! `tm` (upstream `src/agent/cli.js` as the installed full CLI): commands,
//! option validation, role resolution and the setup prompts.

use std::sync::Arc;

use crate::config::{Env, app_version, interactive, load_dot_env, process_env};
use crate::hub_cli::{Started, start_hub};

pub const HELP: &str = "Token Monitor CLI

Usage: tm [command] [options]

  agent      Start the Agent dashboard (plain logs outside a terminal)
  hub        Start the standalone Hub (see tm hub --help)
  settings   Edit individual settings for the saved role
  update     Check for a newer CLI release (--check only checks)
  setup      Choose the default role and configure it in a terminal
  doctor     Check local sources, scanner and Hub access without uploading
  run        Continuously collect and sync (never prompts)
  once       Upload one snapshot and exit
  preview    Print one JSON snapshot without uploading
  version    Print the version (also --version or -v)
  --help     Show this help

With no arguments, use the saved role or infer it from an unambiguous configuration.
In a terminal, setup opens when needed. Use run for plain logs or a background service.
Quit the desktop app before run, once or preview. Setup and doctor can run alongside it.
Options: --hub URL, --device ID, --clients CSV, --watch true|false, --sync-session-titles true|false, --once, --dry-run
For unattended use set TOKEN_MONITOR_HUB_URL and TOKEN_MONITOR_SECRET.
See the README for configuration and service examples.";

const BOOLEAN_OPTIONS: &[&str] = &[
    "watch",
    "limits",
    "limitsEnabled",
    "history",
    "historyEnabled",
    "syncSessionTitles",
    "sync-session-titles",
    "projects",
    "projectsEnabled",
    "sessionArchive",
    "sessionUsageArchiveEnabled",
    "wslScan",
    "wslScanEnabled",
    "opencode-local-limits",
    "opencodeLocalLimits",
    "opencodeLocalLimitsEnabled",
    "opencode-ambient",
    "opencodeAmbient",
    "opencodeAmbientEnabled",
];

const VALUE_OPTIONS: &[&str] = &[
    "hub",
    "hubUrl",
    "device",
    "deviceId",
    "secret",
    "clients",
    "interval",
    "intervalMs",
    "watchDebounceMs",
    "since",
    "allTimeSince",
    "timeoutMs",
    "allTimeTimeoutMs",
    "limitProviders",
    "limitsRefreshMs",
    "limitsRefreshMode",
];

/// The legacy flag parser ignores stray positionals; never let a misplaced
/// `preview` or `doctor` silently turn into a real upload.
pub fn validate_options(argv: &[String], has_command: bool) -> anyhow::Result<()> {
    let mut i = usize::from(has_command);
    while i < argv.len() {
        let token = &argv[i];
        let Some(body) = token.strip_prefix("--") else {
            anyhow::bail!("Put the command before options. Run tm --help.");
        };
        let (key, inline) = match body.split_once('=') {
            Some((k, v)) => (k, Some(v)),
            None => (body, None),
        };
        i += 1;
        if ["once", "dry-run", "dryRun"].contains(&key) {
            continue;
        }
        let is_value = VALUE_OPTIONS.contains(&key);
        let is_bool = BOOLEAN_OPTIONS.contains(&key);
        if !is_value && !is_bool {
            anyhow::bail!("Unknown option --{key}. Run tm --help.");
        }
        let value: Option<&str> = inline.or_else(|| argv.get(i).filter(|n| !n.starts_with("--")).map(String::as_str));
        // An explicit --secret= or --clients= can still clear a saved setting.
        if is_value
            && value.is_none_or(str::is_empty)
            && !(inline == Some("") && ["secret", "clients", "limitProviders"].contains(&key))
        {
            anyhow::bail!("Expected a value for --{key}. Run tm --help.");
        }
        if is_bool
            && let Some(v) = value
            && !["0", "1", "true", "false", "on", "off", "yes", "no"].contains(&v.trim().to_lowercase().as_str())
        {
            anyhow::bail!("Expected a boolean for --{key}. Put the command before options.");
        }
        if inline.is_none() && value.is_some() {
            i += 1;
        }
    }
    Ok(())
}

fn transport() -> Arc<dyn tm_limits::http::Transport> {
    tm_sync::client::default_transport()
}

/// `main(argv, fullCli)`. Returns the exit code.
pub fn main(argv: Vec<String>, env: &mut Env) -> anyhow::Result<i32> {
    let mut argv = argv;
    if (argv.len() == 1 && argv[0] == "version") || argv.iter().any(|a| a == "--version" || a == "-v") {
        println!("{}", app_version());
        return Ok(0);
    }
    let tty = interactive(env);
    if argv.first().map(String::as_str) == Some("settings") && !argv.iter().any(|a| a == "--help" || a == "-h") {
        if argv.len() != 1 || !tty {
            anyhow::bail!("Run tm settings in a terminal without options.");
        }
        load_dot_env(env);
        let mut ui = crate::prompts::Clack::new();
        return Ok(if crate::edit_settings::edit_settings(env, &mut ui, transport().as_ref())? { 0 } else { 130 });
    }
    if argv.first().map(String::as_str) == Some("update") {
        crate::update::update_cli(&argv[1..], env, transport().as_ref(), &mut |l| println!("{l}"))?;
        return Ok(0);
    }
    if argv.first().map(String::as_str) == Some("hub") {
        load_dot_env(env);
        return match start_hub(&argv[1..], None, env, transport())? {
            Started::Done(code) => Ok(code),
            _ => Ok(0),
        };
    }
    let explicit_agent = argv.first().map(String::as_str) == Some("agent");
    if explicit_agent {
        if argv.get(1).is_some_and(|a| !a.starts_with('-')) {
            anyhow::bail!("Use tm --help to see available commands.");
        }
        argv.remove(0);
    }
    if argv.iter().any(|a| a == "--help" || a == "-h") || argv.first().map(String::as_str) == Some("help") {
        println!("{HELP}");
        return Ok(0);
    }
    let command = argv.first().filter(|a| !a.starts_with("--")).cloned();
    if let Some(c) = &command
        && !["setup", "doctor", "run", "once", "preview"].contains(&c.as_str())
    {
        anyhow::bail!("Unknown command. Run tm --help.");
    }
    validate_options(&argv, command.is_some())?;
    if command.as_deref() == Some("setup") && (!tty || argv.len() > 1) {
        anyhow::bail!("Run setup in a terminal without options. For automation use environment variables.");
    }
    load_dot_env(env);
    let mut local_device: Option<String> = None;
    let command = command.as_deref();
    if command == Some("setup") || command == Some("doctor") || argv.is_empty() {
        let use_roles = !explicit_agent && command != Some("doctor");
        let config = if use_roles { crate::roles::read_role(env)? } else { None };
        let saved_role = config.as_ref().and_then(|c| c.get("role")).and_then(|r| r.as_str()).map(String::from);
        if argv.is_empty() && saved_role.as_deref() == Some("hub") {
            return hub(&[], None, env);
        }
        let file = crate::settings::settings_path(env);
        let saved = crate::settings::read_settings_or_seed(env)?;
        if command == Some("doctor") {
            let settings = crate::settings::resolve_settings(&crate::config::parse_args(&argv), env, saved.as_ref());
            return crate::diagnostics::doctor(&settings, env, transport().as_ref());
        }
        let needs_setup = crate::settings::read_settings(&file)?.is_none()
            && !env.contains_key("TOKEN_MONITOR_HUB_URL")
            && !env.contains_key("TOKEN_MONITOR_SECRET");
        if use_roles {
            let role = if command == Some("setup") {
                None
            } else {
                saved_role.clone().or_else(|| crate::roles::infer_role(env, saved.as_ref(), None).map(String::from))
            };
            match role.as_deref() {
                Some("hub") => return hub(&[], None, env),
                None => {
                    if !tty {
                        anyhow::bail!("Choose a role with tm setup or specify agent or hub.");
                    }
                    let mut ui = crate::prompts::Clack::new();
                    let ok = crate::roles::configure_role(
                        config.as_ref(),
                        saved.as_ref(),
                        env,
                        &mut ui,
                        transport().as_ref(),
                    )?;
                    return Ok(if ok { 0 } else { 130 });
                }
                _ => {}
            }
            if saved_role.as_deref() == Some("both") {
                local_device =
                    config.as_ref().and_then(|c| c.get("deviceId")).and_then(|d| d.as_str()).map(String::from);
            }
        }
        if local_device.is_none() && (command == Some("setup") || (tty && needs_setup)) {
            let mut ui = crate::prompts::Clack::new();
            let ok = crate::setup::setup(&file, saved.as_ref(), env, &mut ui, true, transport().as_ref())?;
            return Ok(if ok { 0 } else { 130 });
        }
    }
    crate::lock::claim_collector(env)?;
    let dashboard = argv.is_empty() && tty && env.get("TERM").map(String::as_str) != Some("dumb");
    let combined = match &local_device {
        Some(device) => match start_hub(&[], Some(device), env, transport())? {
            Started::Combined(c) => Some(c),
            Started::Done(code) => return Ok(code),
            Started::Help => return Ok(0),
        },
        None => None,
    };
    crate::agent::run(crate::agent::Launch { argv, env: env.clone(), combined, dashboard, transport: transport() })
}

fn hub(argv: &[String], local: Option<&str>, env: &Env) -> anyhow::Result<i32> {
    match start_hub(argv, local, env, transport())? {
        Started::Done(code) => Ok(code),
        _ => Ok(0),
    }
}

/// `run({fullCli: true})`.
pub fn run(argv: Vec<String>) -> i32 {
    let mut env = process_env();
    match main(argv, &mut env) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("tm: {error}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn option_validation_matches_upstream() {
        validate_options(&argv(&["run", "--hub", "http://x", "--watch", "false", "--once"]), true).unwrap();
        validate_options(&argv(&["--secret="]), false).unwrap();
        assert_eq!(
            validate_options(&argv(&["run", "preview"]), true).unwrap_err().to_string(),
            "Put the command before options. Run tm --help."
        );
        assert_eq!(
            validate_options(&argv(&["--bogus"]), false).unwrap_err().to_string(),
            "Unknown option --bogus. Run tm --help."
        );
        assert_eq!(
            validate_options(&argv(&["--hub"]), false).unwrap_err().to_string(),
            "Expected a value for --hub. Run tm --help."
        );
        assert_eq!(
            validate_options(&argv(&["--watch=maybe"]), false).unwrap_err().to_string(),
            "Expected a boolean for --watch. Put the command before options."
        );
    }

    #[test]
    fn unknown_command() {
        let mut env = Env::new();
        assert_eq!(main(argv(&["frobnicate"]), &mut env).unwrap_err().to_string(), "Unknown command. Run tm --help.");
        assert_eq!(
            main(argv(&["agent", "run"]), &mut env).unwrap_err().to_string(),
            "Use tm --help to see available commands."
        );
    }
}
