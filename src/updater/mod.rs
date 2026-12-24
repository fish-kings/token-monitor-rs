//! App updates (upstream `runAppUpdateCheck` in `main.js` +
//! `src/shared/appUpdater.js`): checks the **rewrite's own** GitHub releases
//! (`appUpdateRepo` / `TOKEN_MONITOR_RS_UPDATE_REPO`, default none → the card
//! says there is no update source). Never upstream's feed, and nothing is
//! downloaded or installed: an available version offers "View release".
//!
//! Upstream's `updateInstallQuit.js` (the quit/hand-off guard around an
//! installer taking over the process), electron-updater downloads and the
//! Windows signed-manifest provider have no counterpart: this build ships no
//! signed bundle or update feed of its own, so there is nothing to download
//! or hand off to. "Download updates automatically" is shown unavailable
//! (upstream's unsupported-build state) and the setting is kept as saved.

pub mod pill;
pub mod release;
pub mod settings;
pub mod settings_panel;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, SecondsFormat, Utc};
use gpui_kit::*;
use tm_limits::http::{Request, Transport};

use crate::app::TokenMonitor;
use release::{CheckResult, ErrorKind};
use settings::AppUpdateSettings;

/// The running version (`app.getVersion()`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Process-wide check state (`appUpdateCheckInFlight`, `appUpdateLastError`,
/// `appUpdateLastAttemptAt`) and the HTTP transport.
pub struct UpdaterRuntime {
    pub checking: bool,
    pub last_error: Option<(ErrorKind, String)>,
    pub last_attempt_at: Option<String>,
    transport: Arc<dyn Transport>,
}

impl Global for UpdaterRuntime {}

impl UpdaterRuntime {
    fn new(transport: Arc<dyn Transport>) -> Self {
        UpdaterRuntime { checking: false, last_error: None, last_attempt_at: None, transport }
    }
}

fn iso(now: DateTime<Utc>) -> String {
    now.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// `checkLatestRelease(currentVersion)` against `repo` (blocking).
pub fn run_check(transport: &dyn Transport, repo: &str, current: &str) -> CheckResult {
    let request = Request::get(release::latest_url(repo))
        .header("Accept", "application/json")
        .header("User-Agent", format!("token-monitor-rs/{current}"))
        .timeout_ms(release::REQUEST_TIMEOUT_MS);
    match transport.execute(&request, Duration::from_millis(release::REQUEST_TIMEOUT_MS)) {
        Ok(response) => match release::check_from_response(response.status, &response.body, current, repo) {
            CheckResult::Ok { newer: true, mut latest } => {
                // `fullChangelog`: the notes of every release up to the latest.
                if let Some((history, truncated)) = read_release_history(transport, repo, current, &latest.version) {
                    latest.release_note_history = Some(history);
                    latest.release_history_truncated = truncated;
                }
                CheckResult::Ok { newer: true, latest }
            }
            other => other,
        },
        Err(err) => {
            let text = format!("{} {} {}", err.code, err.status, err.message);
            CheckResult::Failed { kind: release::classify_error(err.http_status, &text), message: err.message }
        }
    }
}

/// The releases between `current` and `latest` (blocking; a failed read
/// leaves the remembered history in place).
fn read_release_history(
    transport: &dyn Transport,
    repo: &str,
    current: &str,
    latest: &str,
) -> Option<(Vec<release::HistoryEntry>, bool)> {
    let request = Request::get(release::releases_api_url(repo))
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", format!("token-monitor-rs/{current}"))
        .timeout_ms(release::REQUEST_TIMEOUT_MS);
    let response = transport.execute(&request, Duration::from_millis(release::REQUEST_TIMEOUT_MS)).ok()?;
    if !response.ok() {
        return None;
    }
    let payload: serde_json::Value = serde_json::from_slice(&response.body).ok()?;
    release::history_from_payload(&payload, repo, current, latest)
}

/// `rememberSuccessfulAppUpdateCheck` / `resolveAppUpdateCheckError` /
/// `restoreDismissedAppUpdate`: fold a result into settings and runtime.
/// Returns whether the settings changed.
pub fn apply_result(
    settings: &mut AppUpdateSettings,
    runtime: &mut UpdaterRuntime,
    result: CheckResult,
    force: bool,
    now: DateTime<Utc>,
) -> bool {
    runtime.last_attempt_at = Some(iso(now));
    match result {
        CheckResult::Ok { newer, latest } => {
            settings.last_checked_at = Some(iso(now));
            if force && newer && settings.dismissed_version.as_deref() == Some(latest.version.as_str()) {
                settings.dismissed_version = None;
            }
            settings.last_known_latest = Some(release::merge_latest(settings.last_known_latest.as_ref(), latest));
            runtime.last_error = None;
            true
        }
        CheckResult::Failed { kind, message } => {
            // A background failure keeps the previous error (or none).
            if force {
                runtime.last_error = Some((kind, message.clone()));
            }
            eprintln!("[update] check failed ({kind:?}): {message}");
            false
        }
    }
}

impl TokenMonitor {
    /// `runAppUpdateCheck({ force, bypassCooldown })`.
    pub(crate) fn check_for_updates(&mut self, force: bool, bypass_cooldown: bool, cx: &mut Context<Self>) {
        let Some(repo) = self.settings.app_update.repo.clone() else { return };
        if !cx.has_global::<UpdaterRuntime>() || cx.global::<UpdaterRuntime>().checking {
            return;
        }
        let s = &self.settings.app_update;
        let now = Utc::now();
        if !bypass_cooldown
            && release::should_skip(
                force,
                s.last_checked_at.as_deref(),
                s.last_known_latest.as_ref(),
                s.dismissed_version.as_deref(),
                CURRENT_VERSION,
                now,
            )
        {
            return;
        }
        let runtime = cx.global_mut::<UpdaterRuntime>();
        runtime.checking = true;
        runtime.last_attempt_at = Some(iso(now));
        let transport = runtime.transport.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result =
                cx.background_executor().spawn(async move { run_check(&*transport, &repo, CURRENT_VERSION) }).await;
            this.update(cx, |this, cx| {
                let mut runtime = cx.remove_global::<UpdaterRuntime>();
                runtime.checking = false;
                if apply_result(&mut this.settings.app_update, &mut runtime, result, force, Utc::now()) {
                    this.save_settings();
                }
                cx.set_global(runtime);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// Start the updater (hook in `main.rs`): a launch check after
/// `APP_UPDATE_STARTUP_DELAY_MS` bypassing the cooldown, then the hourly
/// background check through it. Nothing runs without a release source or
/// under the driver.
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    let env = tm_limits::process_env();
    cx.set_global(UpdaterRuntime::new(Arc::new(tm_limits::http::HttpClient::for_env(&env))));
    if crate::native::driver_session() || monitor.read(cx).settings.app_update.repo.is_none() {
        return;
    }
    let weak = monitor.downgrade();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(release::STARTUP_DELAY_MS)).await;
        if weak.update(cx, |m, cx| m.check_for_updates(false, true, cx)).is_err() {
            return;
        }
        loop {
            cx.background_executor().timer(Duration::from_millis(release::POLL_INTERVAL_MS)).await;
            if weak.update(cx, |m, cx| m.check_for_updates(false, false, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tm_limits::http::FixtureTransport;

    #[::core::prelude::v1::test]
    fn check_uses_only_the_configured_repo_and_folds_results() {
        let fixture = FixtureTransport::new();
        let url = "https://github.com/me/token-monitor-rs/releases/latest";
        fixture.respond_json(url, 200, &json!({ "tag_name": "v9.0.0", "name": "Nine" }));
        let list = release::releases_api_url("me/token-monitor-rs");
        fixture.respond_json(
            &list,
            200,
            &json!([{ "tag_name": "v9.0.0" }, { "tag_name": "v8.0.0" }, { "tag_name": "v0.1.0" }]),
        );
        let result = run_check(&*fixture, "me/token-monitor-rs", "0.1.0");
        let CheckResult::Ok { latest, .. } = &result else { panic!("{result:?}") };
        let versions: Vec<_> =
            latest.release_note_history.iter().flatten().map(|e| e.version.as_str()).collect::<Vec<_>>();
        assert_eq!(versions, ["9.0.0", "8.0.0"], "the history between the running and the latest version");
        let requests = fixture.requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].url, url);
        assert_eq!(requests[1].url, list);
        assert!(requests[0].headers.iter().any(|(k, v)| k == "Accept" && v == "application/json"));
        drop(requests);
        let now = Utc::now();
        let mut settings = AppUpdateSettings { dismissed_version: Some("9.0.0".into()), ..Default::default() };
        let mut runtime = UpdaterRuntime::new(fixture.clone());
        assert!(apply_result(&mut settings, &mut runtime, result, true, now));
        assert_eq!(settings.last_known_latest.as_ref().unwrap().version, "9.0.0");
        assert_eq!(settings.dismissed_version, None, "a forced check restores a dismissed newer version");
        assert!(settings.last_checked_at.is_some());

        let down = FixtureTransport::new();
        down.respond_json(url, 500, &json!({}));
        let failed = run_check(&*down, "me/token-monitor-rs", "0.1.0");
        assert!(!apply_result(&mut settings, &mut runtime, failed.clone(), false, now));
        assert_eq!(runtime.last_error, None, "background failures stay quiet");
        apply_result(&mut settings, &mut runtime, failed, true, now);
        assert_eq!(runtime.last_error.as_ref().map(|e| e.0), Some(ErrorKind::GithubUnavailable));
        assert_eq!(settings.last_known_latest.as_ref().unwrap().version, "9.0.0", "last known kept");
    }
}
