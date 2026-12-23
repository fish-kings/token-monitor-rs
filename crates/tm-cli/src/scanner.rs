//! The scanner the Agent collects with (upstream `cli.js:126-144`,
//! `diagnostics.js` `scannerVersion`): an installed tokscale, else the
//! pinned build downloaded, verified and cached by
//! `tm_collector::vendored` in the rewrite's `rs-scanner-cache`.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use tm_collector::Tokscale;
use tm_collector::vendored::{self, DOWNLOAD_TIMEOUT_MS, MAX_BYTES, Manifest, Status};
use tm_limits::http::{HttpClient, Redirect, Request, Transport};

use crate::config::{Env, shared_data_dir};

/// `downloadAsset(manifest, entry)`: follow redirects, 60 s, 50 MiB cap.
pub fn download_with(transport: &dyn Transport, url: &str) -> anyhow::Result<Vec<u8>> {
    let request = Request::get(url).redirect(Redirect::Follow).timeout_ms(DOWNLOAD_TIMEOUT_MS);
    let response = transport
        .execute(&request, Duration::from_millis(DOWNLOAD_TIMEOUT_MS))
        .map_err(|e| anyhow::anyhow!("Download failed: {} {url}", e.message))?;
    if !response.ok() {
        anyhow::bail!("Download failed: {} {url}", response.status);
    }
    let length: usize = response.header("content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if length > MAX_BYTES {
        anyhow::bail!("Asset too large: {length} bytes");
    }
    if response.body.len() > MAX_BYTES {
        anyhow::bail!("Asset too large: {} bytes", response.body.len());
    }
    Ok(response.body)
}

fn client(env: &Env) -> HttpClient {
    let env: tm_limits::Env = env.clone();
    HttpClient::for_env(&env)
}

/// The scanner for collection; downloads the pinned build when nothing is
/// installed. `dashboard` keeps stdout clean apart from a one-line
/// "Preparing scanner…" (`preparing`).
pub fn ensure_scanner(env: &Env, dashboard: bool) -> anyhow::Result<Arc<Tokscale>> {
    if let Some(found) = Tokscale::locate() {
        return Ok(Arc::new(found));
    }
    let columns = crossterm::terminal::size().map(|(c, _)| c).unwrap_or(0);
    let preparing = dashboard && columns >= 40;
    if preparing {
        print!("{}  /  Preparing scanner…", crate::brand::agent_title());
        let _ = std::io::stdout().flush();
    }
    let manifest = Manifest::builtin();
    let key = vendored::runtime_platform_key();
    let cache = vendored::cache_dir(&shared_data_dir(env));
    if !dashboard && let Some(entry) = manifest.entry(&key) {
        eprintln!(
            "Ensuring vendored tokscale ({}, source {}) for {key}...",
            manifest.release_tag,
            &manifest.commit[..12.min(manifest.commit.len())]
        );
        let _ = entry;
    }
    let http = client(env);
    let download = |url: &str| download_with(&http, url);
    let result = vendored::ensure(&manifest, &key, &cache, false, &download, &vendored::smoke_test);
    if preparing {
        print!("\r\x1b[2K");
        let _ = std::io::stdout().flush();
    }
    let ensured = result?;
    match (&ensured.status, ensured.bin) {
        (Status::Matched | Status::Installed(_), Some(bin)) => {
            if !dashboard {
                match &ensured.status {
                    Status::Installed(version) => {
                        eprintln!("Vendored tokscale ensured at {} ({version})", bin.display())
                    }
                    _ => eprintln!("Vendored tokscale already matches at {}; no download needed.", bin.display()),
                }
            }
            Ok(Arc::new(Tokscale::new(bin)))
        }
        _ => anyhow::bail!("No vendored tokscale asset for {key}. Install tokscale or set TOKSCALE_BIN."),
    }
}

/// `scannerVersion()` for `tm doctor` (never downloads).
pub fn scanner_version(env: &Env) -> anyhow::Result<String> {
    let bin = match Tokscale::locate() {
        Some(found) => found.path().to_path_buf(),
        None => {
            let cache = vendored::cache_dir(&shared_data_dir(env));
            let never = |_: &str| -> anyhow::Result<Vec<u8>> { anyhow::bail!("check only") };
            let ensured = vendored::ensure(
                &Manifest::builtin(),
                &vendored::runtime_platform_key(),
                &cache,
                true,
                &never,
                &vendored::smoke_test,
            )?;
            match (ensured.status, ensured.bin) {
                (Status::Missing, _) => {
                    return Ok("Not cached yet. The first scan downloads the verified build.".into());
                }
                (Status::Mismatch, _) => anyhow::bail!("Scanner checksum mismatch."),
                (_, Some(bin)) => bin,
                _ => anyhow::bail!("missing"),
            }
        }
    };
    let mut command = Tokscale::new(bin).command();
    command.arg("--version");
    let output = crate::agent::run_with_timeout(command, Duration::from_secs(5))?;
    if !output.status.success() {
        anyhow::bail!("scanner failed");
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use tm_limits::http::{FixtureTransport, Response};

    use super::*;

    #[test]
    fn download_rules() {
        let t = FixtureTransport::new();
        t.respond("http://fixture/a", Ok(Response::new(200, vec![], b"bytes".to_vec())));
        assert_eq!(download_with(t.as_ref(), "http://fixture/a").unwrap(), b"bytes");
        t.respond("http://fixture/b", Ok(Response::new(404, vec![], Vec::new())));
        assert_eq!(
            download_with(t.as_ref(), "http://fixture/b").unwrap_err().to_string(),
            "Download failed: 404 http://fixture/b"
        );
        t.respond(
            "http://fixture/c",
            Ok(Response::new(200, vec![("content-length".into(), (MAX_BYTES + 1).to_string())], Vec::new())),
        );
        assert!(download_with(t.as_ref(), "http://fixture/c").unwrap_err().to_string().starts_with("Asset too large"));
    }
}
