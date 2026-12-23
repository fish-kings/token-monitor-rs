//! `tm doctor` and the setup checks (upstream `src/agent/diagnostics.js`):
//! detected local sources, the Hub health + authorization probe and the
//! scanner version. Nothing is uploaded.

use std::time::Duration;

use tm_limits::http::{Redirect, Request, Transport};

use crate::config::Env;
use crate::settings::{Resolved, normalize_hub_url};

/// `detectedTools(csv)`: labels of the tracked tools with a local source.
pub fn detected_tools(csv: &str) -> Vec<String> {
    let clients: Vec<String> = csv.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
    let Some(env) = tm_collector::client_health::HealthEnv::current() else { return Vec::new() };
    let checks = tm_collector::client_health::client_source_checks(&clients, &env, &[], &[]);
    // Upstream iterates the checks object in the tracked order.
    clients
        .iter()
        .filter(|id| checks.get(*id).is_some_and(|list| list.iter().any(|c| c.exists)))
        .map(|id| tm_core::catalog::client(id).map(|c| c.label.to_string()).unwrap_or_else(|| id.clone()))
        .collect()
}

const CHECK_TIMEOUT_MS: u64 = 10_000;

fn get(transport: &dyn Transport, url: &str, secret: Option<&str>) -> Result<tm_limits::http::Response, ()> {
    let mut request = Request::get(url).redirect(Redirect::Error).timeout_ms(CHECK_TIMEOUT_MS);
    if let Some(secret) = secret.filter(|s| !s.is_empty()) {
        request = request.header("authorization", format!("Bearer {secret}"));
    }
    transport.execute(&request, Duration::from_millis(CHECK_TIMEOUT_MS)).map_err(|_| ())
}

/// `checkHub({hubUrl, secret})`.
pub fn check_hub(transport: &dyn Transport, hub_url: &str, secret: &str) -> anyhow::Result<()> {
    let Some(base) = normalize_hub_url(hub_url) else {
        anyhow::bail!("Use an HTTP(S) Hub URL without credentials, query or fragment.");
    };
    let healthy = get(transport, &format!("{base}/api/health"), None)
        .ok()
        .filter(|r| r.ok())
        .and_then(|r| r.json().ok())
        .is_some_and(|info| {
            info.get("ok") == Some(&serde_json::json!(true)) && info.get("role") == Some(&serde_json::json!("hub"))
        });
    if !healthy {
        anyhow::bail!("Cannot verify Token Monitor Hub. Check the URL, network and TLS certificate.");
    }
    // Health is public. Only the second, read-only request tests authorization.
    let mut response = get(transport, &format!("{base}/api/sync/content"), Some(secret))
        .map_err(|_| anyhow::anyhow!("Cannot check Hub access. Check the network and Hub address."))?;
    if response.status == 404 {
        // Older Hubs predate the small capability response.
        response = get(transport, &format!("{base}/api/devices"), Some(secret))
            .map_err(|_| anyhow::anyhow!("Cannot check Hub access. Check the network and Hub address."))?;
    }
    if [401, 403].contains(&response.status) {
        anyhow::bail!("Hub rejected access. Check the shared secret.");
    }
    if !response.ok() || !response.header("content-type").is_some_and(|c| c.contains("application/json")) {
        anyhow::bail!("Unexpected Hub response (HTTP {}). Check the Hub configuration.", response.status);
    }
    Ok(())
}

/// `scannerVersion()`: the located scanner's `--version`.
pub fn scanner_version() -> anyhow::Result<String> {
    let scanner = tm_collector::Tokscale::locate().ok_or_else(|| anyhow::anyhow!("missing"))?;
    let mut command = scanner.command();
    command.arg("--version");
    let output = crate::agent::run_with_timeout(command, Duration::from_secs(5))?;
    if !output.status.success() {
        anyhow::bail!("scanner failed");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// `doctor(settings)`: prints the report; returns the exit code.
pub fn doctor(settings: &Resolved, env: &Env, transport: &dyn Transport) -> anyhow::Result<i32> {
    use std::io::IsTerminal;
    if std::io::stdout().is_terminal() {
        println!("{}  Agent diagnostics\n", crate::brand::agent_title());
    }
    println!("{}  ·  Device {}", runtime_name(), settings.device_id);
    println!(
        "Hub {}  ·  Secret {}",
        normalize_hub_url(&settings.hub_url).unwrap_or_else(|| "(invalid URL)".into()),
        if settings.secret.is_empty() { "unset" } else { "set" }
    );
    let csv = match &settings.selected_clients {
        Some(list) => list.join(","),
        None => crate::seed_clients::seed_agent_clients(
            &crate::seed_clients::clients_csv_for_setting(settings.clients.as_deref()),
            env,
            false,
        ),
    };
    let tools = detected_tools(&csv);
    println!(
        "Local sources: {}",
        if tools.is_empty() { "none detected for tracked tools".to_string() } else { tools.join(", ") }
    );
    let mut failed = false;
    match scanner_version() {
        Ok(version) => println!("Scanner: {version}"),
        Err(_) => {
            failed = true;
            eprintln!("Scanner unavailable. Install the tokscale scanner or set TOKSCALE_BIN, then rerun tm doctor.");
        }
    }
    check_hub(transport, &settings.hub_url, &settings.secret)?;
    println!("Hub access verified. No usage uploaded.");
    Ok(if failed { 1 } else { 0 })
}

/// Upstream prints `Node <version>`; the rewrite names its own runtime.
fn runtime_name() -> String {
    format!("tm {}", crate::config::app_version())
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tm_limits::http::{FixtureTransport, Response};

    use super::*;

    #[test]
    fn hub_checks() {
        let t = FixtureTransport::new();
        t.respond_json("http://hub/api/health", 200, &json!({"ok": true, "role": "hub"}));
        t.respond(
            "http://hub/api/sync/content",
            Ok(Response::new(401, vec![("content-type".into(), "application/json".into())], b"{}".to_vec())),
        );
        let err = check_hub(t.as_ref(), "http://hub", "bad").unwrap_err().to_string();
        assert_eq!(err, "Hub rejected access. Check the shared secret.");
        assert!(check_hub(t.as_ref(), "ftp://hub", "").unwrap_err().to_string().starts_with("Use an HTTP(S)"));
        let t = FixtureTransport::new();
        t.respond_json("http://hub/api/health", 200, &json!({"ok": true, "role": "hub"}));
        t.respond(
            "http://hub/api/sync/content",
            Ok(Response::new(200, vec![("content-type".into(), "application/json".into())], b"{}".to_vec())),
        );
        check_hub(t.as_ref(), "http://hub/", "s").unwrap();
    }
}
