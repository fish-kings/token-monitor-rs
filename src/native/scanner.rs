//! The scanner fallback and the collector lock (M9 follow-up).
//!
//! - When no tokscale binary is installed, the pinned build from upstream's
//!   manifest is downloaded, SHA-256 verified, smoke-tested and cached in
//!   `rs-scanner-cache` (`tm_collector::vendored`, shared with the `tm`
//!   CLI); collection starts once it is in place.
//! - `claimCollector('widget')` (upstream `main.js` `app.whenReady`): the app
//!   holds `rs-collector-lock.sqlite` with `BEGIN EXCLUSIVE`, so it and a
//!   running `tm` Agent never collect at the same time; when the Agent
//!   holds it, the app explains why and exits.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use tm_collector::Tokscale;
use tm_collector::collector_lock::{ClaimError, Owner, Role};
use tm_collector::vendored::{self, DOWNLOAD_TIMEOUT_MS, MAX_BYTES, Manifest, Status};
use tm_limits::http::{HttpClient, Redirect, Request, Transport};

use crate::app::{DataState, TokenMonitor};
use crate::i18n::t;

/// `downloadAsset`: follow redirects, 60 s, 50 MiB cap.
fn download(transport: &dyn Transport, url: &str) -> anyhow::Result<Vec<u8>> {
    let request = Request::get(url).redirect(Redirect::Follow).timeout_ms(DOWNLOAD_TIMEOUT_MS);
    let response = transport
        .execute(&request, Duration::from_millis(DOWNLOAD_TIMEOUT_MS))
        .map_err(|e| anyhow::anyhow!("Download failed: {} {url}", e.message))?;
    if !response.ok() {
        anyhow::bail!("Download failed: {} {url}", response.status);
    }
    let length: usize = response.header("content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if length > MAX_BYTES || response.body.len() > MAX_BYTES {
        anyhow::bail!("Asset too large: {} bytes", length.max(response.body.len()));
    }
    Ok(response.body)
}

/// Download (or reuse) the pinned scanner; blocking.
fn ensure_pinned() -> anyhow::Result<Tokscale> {
    let dir = crate::settings::shared_data_dir().ok_or_else(|| anyhow::anyhow!("no data directory"))?;
    let http = HttpClient::for_env(&tm_limits::process_env());
    let fetch = |url: &str| download(&http, url);
    let key = vendored::runtime_platform_key();
    let ensured =
        vendored::ensure(&Manifest::builtin(), &key, &vendored::cache_dir(&dir), false, &fetch, &vendored::smoke_test)?;
    match (ensured.status, ensured.bin) {
        (Status::Matched | Status::Installed(_), Some(bin)) => Ok(Tokscale::new(bin)),
        _ => anyhow::bail!("No vendored tokscale asset for {key}"),
    }
}

/// An installed scanner, else the verified cached build (no network).
pub(crate) fn locate() -> Option<Tokscale> {
    Tokscale::locate_or_cached(crate::settings::shared_data_dir().as_deref())
}

impl TokenMonitor {
    /// No scanner at start-up: fetch the pinned build in the background and
    /// switch from the placeholder data to live collection when it lands.
    pub(crate) fn fetch_scanner_if_missing(&mut self, cx: &mut Context<Self>) {
        if self.tokscale.is_some() || crate::app::demo_mode_requested() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { ensure_pinned() }).await;
            match result {
                Ok(scanner) => {
                    let _ = this.update(cx, |this, cx| {
                        if this.tokscale.is_some() {
                            return;
                        }
                        this.tokscale = Some(Arc::new(scanner));
                        this.summary = Default::default();
                        this.data = DataState::Loading;
                        this.trends.history = None;
                        this.usage_revision += 1;
                        this.restart_collector(cx);
                        cx.notify();
                    });
                }
                Err(error) => eprintln!("[scanner] pinned tokscale unavailable: {error:#}"),
            }
        })
        .detach();
    }
}

/// `claimCollector('widget')` in the shared data directory. `Err` carries
/// the message to show before exiting.
pub(crate) fn claim_collector() -> Result<(), String> {
    let Some(dir) = crate::settings::shared_data_dir() else { return Ok(()) };
    let mut dirs = vec![dir];
    if let Some(custom) = std::env::var_os("TOKEN_MONITOR_SHARED_DIR").filter(|v| !v.is_empty()) {
        dirs.push(custom.into());
    }
    match tm_collector::collector_lock::claim(Role::Widget, &dirs) {
        Ok(()) => Ok(()),
        Err(ClaimError::Busy(Owner::Agent)) => Err(t("startup.agentBusy").to_string()),
        Err(ClaimError::Busy(_)) => Err(t("startup.collectorBusy").to_string()),
        Err(other) => Err(other.to_string()),
    }
}

/// `dialog.showErrorBox(APP_NAME, message); app.exit(1)`.
pub(crate) fn show_busy_and_quit(message: String, cx: &mut App) {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(None, size(px(1.), px(1.)), cx))),
        titlebar: None,
        show: true,
        focus: true,
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |window, cx| {
        let answer =
            window.prompt(PromptLevel::Critical, "Token Monitor", Some(&message), &[PromptButton::Ok("OK".into())], cx);
        cx.spawn(async move |cx| {
            let _ = answer.await;
            cx.update(|cx| cx.quit());
        })
        .detach();
        cx.new(|_| EmptyView)
    })
    .detach_and_log_err(cx);
    cx.activate(true);
}

struct EmptyView;

impl Render for EmptyView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}
