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

use std::time::Duration;

use gpui_kit::*;
use tm_collector::Tokscale;
use tm_collector::collector_lock::{ClaimError, Owner, Role};
use tm_collector::vendored::{self, DOWNLOAD_TIMEOUT_MS, MAX_BYTES, Manifest, Status};
use tm_limits::http::{HttpClient, Redirect, Request, Transport};

use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::theme::{self, alpha};

/// The pinned scanner's download while the app has no scanner.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScannerFetch {
    #[default]
    Idle,
    Downloading,
    Failed,
}

impl ScannerFetch {
    /// Claim the one download slot: false while a download runs.
    fn begin(&mut self) -> bool {
        let free = *self != ScannerFetch::Downloading;
        *self = ScannerFetch::Downloading;
        free
    }

    /// What the empty usage surfaces say.
    fn message_key(self) -> &'static str {
        match self {
            ScannerFetch::Failed => "scanner.failed",
            _ => "scanner.downloading",
        }
    }
}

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
    /// Why there is no usage yet, while no scanner is installed.
    pub(crate) fn scanner_message_key(&self) -> Option<&'static str> {
        self.scanner_missing().then(|| self.scanner_fetch.message_key())
    }

    /// The empty text of a usage surface before the first collection.
    pub(crate) fn usage_pending_key(&self) -> &'static str {
        self.scanner_message_key().unwrap_or("home.usageCollecting")
    }

    /// The notice above the view: the download runs, or failed with a retry.
    pub(crate) fn render_scanner_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let title = self.scanner_message_key()?;
        let failed = self.scanner_fetch == ScannerFetch::Failed;
        let hint = if failed { "scanner.failedHint" } else { "scanner.downloadingHint" };
        let tone = if failed { theme::red() } else { theme::text() };
        let retry = failed.then(|| {
            div()
                .id("scanner-retry")
                .test_support()
                .role(gpui_kit::Role::Button)
                .aria_label(t("scanner.retry"))
                .flex_none()
                .px(px(10.))
                .py(px(5.))
                .border_1()
                .border_color(theme::line_strong())
                .rounded(px(7.))
                .bg(alpha(theme::overlay_rgb(), 0.06))
                .text_size(theme::ts(11.))
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.12)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.fetch_scanner_if_missing(cx)))
                .child(t("scanner.retry"))
        });
        let notice = div()
            .id("scanner-notice")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .px(px(10.))
            .py(px(8.))
            .border_1()
            .border_color(if failed { theme::line_strong() } else { theme::line() })
            .rounded(px(8.))
            .bg(alpha(theme::overlay_rgb(), 0.04))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .line_height(relative(1.35))
                    .child(
                        div()
                            .text_size(theme::ts(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tone)
                            .child(t(title)),
                    )
                    .child(div().text_size(theme::ts(10.)).text_color(theme::readable_muted()).child(t(hint))),
            )
            .children(retry);
        Some(notice.into_any_element())
    }

    /// No scanner at start-up, or Retry after a failure: fetch the pinned
    /// build in the background and start collecting when it lands.
    pub(crate) fn fetch_scanner_if_missing(&mut self, cx: &mut Context<Self>) {
        if !self.scanner_missing() || !self.scanner_fetch.begin() {
            return;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = cx.background_executor().spawn(async move { ensure_pinned() }).await;
            match result {
                Ok(scanner) => {
                    let _ = this.update(cx, |this, cx| this.go_live(scanner, cx));
                }
                Err(error) => {
                    eprintln!("[scanner] pinned tokscale unavailable: {error:#}");
                    let _ = this.update(cx, |this, cx| {
                        this.scanner_fetch = ScannerFetch::Failed;
                        cx.notify();
                    });
                }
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

#[cfg(test)]
mod tests {
    use super::ScannerFetch;

    #[::core::prelude::v1::test]
    fn one_download_at_a_time_and_a_retry_clears_the_failure() {
        let mut fetch = ScannerFetch::default();
        assert!(fetch.begin());
        assert!(!fetch.begin(), "no overlapping download");
        assert_eq!(fetch.message_key(), "scanner.downloading");
        fetch = ScannerFetch::Failed;
        assert_eq!(fetch.message_key(), "scanner.failed");
        assert!(fetch.begin(), "Retry after a failure");
        assert_eq!(fetch, ScannerFetch::Downloading);
    }

    #[::core::prelude::v1::test]
    fn every_locale_has_the_notice() {
        for locale in crate::i18n::LOCALES {
            let path = format!("{}/assets/locales/{locale}.json", env!("CARGO_MANIFEST_DIR"));
            let map: serde_json::Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
            for key in ["downloading", "downloadingHint", "failed", "failedHint", "retry"] {
                assert!(map[format!("scanner.{key}")].is_string(), "{locale}: scanner.{key}");
            }
        }
    }
}
