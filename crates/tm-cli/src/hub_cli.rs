//! `tm hub` and Agent + Hub (upstream `src/agent/hubCli.js` with
//! `src/hub/server.js` `standaloneOptions` / `runStandalone`), on the
//! rewrite's embedded Hub (tm-hub).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::Value;

use crate::agent::{Combined, STOP, install_signal_handlers};
use crate::config::Env;
use crate::preferences::default_database;

pub const HELP: &str = "Usage: tm hub [--host HOST] [--port PORT] [--dataFile PATH] [--plain]

Start the standalone Hub without scanning this device.
Without TOKEN_MONITOR_SECRET the Hub listens on localhost only.
Default port: 17321. Default database: hub/rs-devices.sqlite in the Token Monitor data directory.
Options: --persistIntervalMs MS, --staleAfterMs MS, --sync-session-titles true|false";

/// Parsed `tm hub` flags (`util.parseArgs`, strict).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HubFlags {
    pub plain: bool,
    pub host: Option<String>,
    pub port: Option<String>,
    pub data_file: Option<String>,
    pub secret: Option<String>,
    pub persist_interval_ms: Option<String>,
    pub stale_after_ms: Option<String>,
    pub sync_session_titles: Option<String>,
}

/// `parseArgs({args, options})`: unknown flags and missing values are
/// refused so a missing secret cannot become a literal "true".
pub fn parse_flags(argv: &[String]) -> anyhow::Result<HubFlags> {
    let mut flags = HubFlags::default();
    let mut i = 0;
    while i < argv.len() {
        let token = &argv[i];
        i += 1;
        let Some(body) = token.strip_prefix("--") else {
            anyhow::bail!("Unexpected argument '{token}'. This command does not take positional arguments");
        };
        let (key, inline) = match body.split_once('=') {
            Some((k, v)) => (k, Some(v.to_string())),
            None => (body, None),
        };
        if key == "plain" {
            if inline.is_some() {
                anyhow::bail!("Option '--plain' does not take an argument");
            }
            flags.plain = true;
            continue;
        }
        let slot = match key {
            "host" => &mut flags.host,
            "port" => &mut flags.port,
            "dataFile" => &mut flags.data_file,
            "secret" => &mut flags.secret,
            "persistIntervalMs" => &mut flags.persist_interval_ms,
            "staleAfterMs" => &mut flags.stale_after_ms,
            "syncSessionTitles" | "sync-session-titles" => &mut flags.sync_session_titles,
            _ => anyhow::bail!("Unknown option '--{key}'"),
        };
        let value = match inline {
            Some(v) => v,
            None => match argv.get(i) {
                Some(next) if !next.starts_with('-') => {
                    i += 1;
                    next.clone()
                }
                _ => anyhow::bail!("Option '--{key} <value>' argument missing"),
            },
        };
        *slot = Some(value);
    }
    Ok(flags)
}

/// `syncSessionTitlesEnabled(value)`.
pub fn sync_session_titles_enabled(value: Option<&str>) -> bool {
    value.is_some_and(|v| ["1", "true", "yes", "on"].contains(&v.trim().to_lowercase().as_str()))
}

/// The merged Hub arguments (`args` in `startHub`).
#[derive(Debug, Clone, Default)]
pub struct HubArgs {
    pub host: Option<String>,
    pub port: Option<String>,
    pub secret: Option<String>,
    pub data_file: Option<String>,
    pub persist_interval_ms: Option<String>,
    pub stale_after_ms: Option<String>,
    pub sync_session_titles: Option<String>,
}

/// `standaloneOptions(args, defaultDatabase)`.
pub fn standalone_options(
    args: &HubArgs,
    default_db: &std::path::Path,
    env: &Env,
) -> anyhow::Result<tm_hub::HubConfig> {
    let pick = |a: &Option<String>, var: &str| {
        a.clone().filter(|v| !v.is_empty()).or_else(|| env.get(var).filter(|v| !v.is_empty()).cloned())
    };
    if args.persist_interval_ms.as_deref().is_some_and(|v| v.trim().is_empty()) {
        anyhow::bail!("--persistIntervalMs requires a numeric value");
    }
    let port_text = pick(&args.port, "TOKEN_MONITOR_PORT").unwrap_or_else(|| "17321".into());
    let port: u16 = port_text.trim().parse().map_err(|_| anyhow::anyhow!("Invalid port {port_text}"))?;
    let host = pick(&args.host, "TOKEN_MONITOR_HOST").unwrap_or_else(|| "0.0.0.0".into());
    let secret = pick(&args.secret, "TOKEN_MONITOR_SECRET").unwrap_or_default().trim().to_string();
    let stale = pick(&args.stale_after_ms, "TOKEN_MONITOR_STALE_AFTER_MS")
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(tm_hub::DEFAULT_STALE_AFTER_MS);
    let persist = args
        .persist_interval_ms
        .clone()
        .or_else(|| env.get("TOKEN_MONITOR_PERSIST_INTERVAL_MS").cloned())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(0);
    let data_file =
        pick(&args.data_file, "TOKEN_MONITOR_DATA_FILE").map(PathBuf::from).unwrap_or_else(|| default_db.to_path_buf());
    Ok(tm_hub::HubConfig {
        host,
        port,
        secret,
        data_path: data_file,
        https_url: String::new(),
        deployment: Some("standalone".into()),
        sync_session_titles: sync_session_titles_enabled(args.sync_session_titles.as_deref()),
        stale_after_ms: stale,
        persist_interval_ms: persist,
        ..tm_hub::HubConfig::default()
    })
}

fn open_hub(config: tm_hub::HubConfig) -> anyhow::Result<tm_hub::HubHandle> {
    if let Some(dir) = config.data_path.parent().filter(|d| !d.as_os_str().is_empty()) {
        crate::settings::create_private_dir(dir)?;
    }
    tm_hub::Hub::start(config)
}

fn wait_for_stop(extra: Option<&std::sync::mpsc::Receiver<()>>) {
    loop {
        if STOP.load(Ordering::SeqCst) {
            return;
        }
        if let Some(rx) = extra
            && rx.try_recv().is_ok()
        {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `runStandalone(args, file)`: plain logs until SIGINT/SIGTERM.
pub fn run_standalone(config: tm_hub::HubConfig) -> anyhow::Result<i32> {
    let data_file = config.data_path.clone();
    let persist = config.persist_interval_ms;
    let secret_set = !config.secret.is_empty();
    install_signal_handlers();
    let hub = match open_hub(config) {
        Ok(h) => h,
        Err(error) => {
            eprintln!("Hub failed to start: {error:#}");
            return Ok(1);
        }
    };
    let addr = hub.local_addr();
    let bind_host = addr.ip().to_string();
    println!("Token Monitor hub listening on http://{}:{}", bind_host, addr.port());
    println!("Data file: {}", data_file.display());
    println!("Persistence interval: {persist}ms");
    if !secret_set {
        eprintln!(
            "Warning: TOKEN_MONITOR_SECRET is not set, so the hub is bound to {bind_host} (localhost only) to keep account identity off the network. Set a secret to accept connections from other devices."
        );
    }
    wait_for_stop(None);
    if let Err(error) = hub.stop() {
        eprintln!("Hub failed to stop: {error}");
        return Ok(1);
    }
    Ok(0)
}

/// What `startHub` leaves behind.
pub enum Started {
    /// The Hub ran (standalone or with its dashboard) and has stopped.
    Done(i32),
    /// Agent + Hub: the Hub runs for the Agent.
    Combined(Combined),
    Help,
}

/// `startHub(argv, localDevice)`.
pub fn start_hub(
    argv: &[String],
    local_device: Option<&str>,
    env: &Env,
    transport: Arc<dyn tm_limits::http::Transport>,
) -> anyhow::Result<Started> {
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        println!("{HELP}");
        return Ok(Started::Help);
    }
    let values = parse_flags(argv)?;
    let config = crate::roles::read_role(env)?;
    let saved = config.as_ref().and_then(|c| c.get("hub")).and_then(Value::as_object).cloned();
    let saved_str = |k: &str| {
        saved.as_ref().and_then(|s| s.get(k)).and_then(|v| match v {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            Value::Bool(b) => Some(b.to_string()),
            _ => None,
        })
    };
    let file = saved_str("dataFile").map(PathBuf::from).unwrap_or_else(|| default_database(env));
    let env_nonempty = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let args = HubArgs {
        host: values.host.clone().or_else(|| env_nonempty("TOKEN_MONITOR_HOST").or_else(|| saved_str("host"))),
        port: values.port.clone().or_else(|| env_nonempty("TOKEN_MONITOR_PORT").or_else(|| saved_str("port"))),
        secret: values
            .secret
            .clone()
            .or_else(|| env.get("TOKEN_MONITOR_SECRET").cloned().or_else(|| saved_str("secret"))),
        data_file: values.data_file.clone(),
        persist_interval_ms: values.persist_interval_ms.clone(),
        stale_after_ms: values.stale_after_ms.clone(),
        sync_session_titles: values
            .sync_session_titles
            .clone()
            .or_else(|| env.get("TOKEN_MONITOR_SYNC_SESSION_TITLES").cloned())
            .or_else(|| saved_str("syncSessionTitles")),
    };
    let interactive = crate::config::interactive(env) && env.get("TERM").map(String::as_str) != Some("dumb");
    let opts = match standalone_options(&args, &file, env) {
        Ok(o) => o,
        Err(error) => {
            eprintln!("Hub failed to start: {error}");
            return Ok(Started::Done(1));
        }
    };
    if local_device.is_none() && (values.plain || !interactive) {
        return run_standalone(opts).map(Started::Done);
    }
    if local_device.is_some() && !["127.0.0.1", "0.0.0.0", "localhost", "::", "::1"].contains(&opts.host.as_str()) {
        anyhow::bail!("Agent + Hub needs a loopback or wildcard host. Check TOKEN_MONITOR_HOST.");
    }
    let authenticated = !opts.secret.is_empty();
    let secret = opts.secret.clone();
    let hub = Arc::new(open_hub(opts)?);
    let addr = hub.local_addr();
    let host = if addr.is_ipv6() { "[::1]" } else { "127.0.0.1" };
    let bind_host = addr.ip().to_string();
    if let Some(device) = local_device {
        let local = config.as_ref().and_then(|c| c.get("local")).and_then(Value::as_object).cloned();
        return Ok(Started::Combined(Combined {
            hub,
            device: device.to_string(),
            local,
            hub_url: format!("http://{host}:{}", addr.port()),
            secret,
            port: addr.port(),
            authenticated,
            bind_host,
        }));
    }
    install_signal_handlers();
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx = std::sync::Mutex::new(tx);
    let view = crate::tui::Dashboard::start_hub(
        crate::tui::HubInfo { hub: hub.clone(), port: addr.port(), authenticated, device: None, bind_host },
        Arc::new(move || {
            let _ = tx.lock().unwrap_or_else(|e| e.into_inner()).send(());
        }),
    );
    let notify = view.clone();
    crate::update::watch_updates(Arc::new(move |latest| notify.update_available(latest)), env, transport);
    wait_for_stop(Some(&rx));
    view.close();
    if let Err(error) = hub.stop() {
        eprintln!("{error}");
        return Ok(Started::Done(1));
    }
    Ok(Started::Done(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn strict_flags() {
        let f = parse_flags(&argv(&["--port", "1234", "--plain", "--sync-session-titles=true"])).unwrap();
        assert_eq!(f.port.as_deref(), Some("1234"));
        assert!(f.plain);
        assert_eq!(f.sync_session_titles.as_deref(), Some("true"));
        assert!(parse_flags(&argv(&["--secret"])).unwrap_err().to_string().contains("argument missing"));
        assert!(parse_flags(&argv(&["--nope"])).unwrap_err().to_string().contains("Unknown option"));
    }

    #[test]
    fn standalone_defaults() {
        let env = Env::new();
        let o = standalone_options(&HubArgs::default(), std::path::Path::new("/tmp/x.sqlite"), &env).unwrap();
        assert_eq!((o.host.as_str(), o.port, o.secret.as_str()), ("0.0.0.0", 17321, ""));
        assert_eq!(o.deployment.as_deref(), Some("standalone"));
        let bad = HubArgs { persist_interval_ms: Some(" ".into()), ..HubArgs::default() };
        assert!(standalone_options(&bad, std::path::Path::new("/tmp/x.sqlite"), &env).is_err());
    }
}
