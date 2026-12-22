//! The local native sessions (`stats.nativeSessions`, a local-only
//! presentation projection upstream builds beside the usage snapshot):
//! live Codex rollouts with no accounting row today, re-read every
//! `RENEW_INTERVAL_MS` off the main thread. Only their `(client,
//! lastMessageAt)` is published, for "most recently active tool"
//! (`pickRecentUsageActivity`). Claude / Antigravity native rows carry
//! only `lastUsedAt`, which that pick does not read, so they never count.

use std::collections::HashSet;
use std::sync::RwLock;
use std::time::Duration;

use gpui_kit::*;

use crate::app::TokenMonitor;

/// `RENEW_INTERVAL_MS`
const RENEW_INTERVAL_MS: u64 = 10_000;

static LATEST: RwLock<Vec<(String, i64)>> = RwLock::new(Vec::new());

/// The latest native sessions as `(client, lastMessageAt ms)`.
pub fn latest() -> Vec<(String, i64)> {
    LATEST.read().map(|l| l.clone()).unwrap_or_default()
}

/// Keep [`latest`] current for the app's lifetime.
pub fn install(monitor: &Entity<TokenMonitor>, cx: &mut App) {
    let weak = monitor.downgrade();
    cx.spawn(async move |cx| {
        loop {
            let Ok((known, custom)) = weak.update(cx, |m, _| {
                // `hasKnownSession(summary, 'codex', id, 'today', false)`
                let known: HashSet<String> = m
                    .summary
                    .today
                    .sessions
                    .values()
                    .filter(|s| s.client == "codex" && !s.archived)
                    .map(|s| s.session_id.clone())
                    .collect();
                let custom: Vec<String> =
                    tm_collector::scan_paths::normalize_custom_scan_paths(&m.settings.custom_scan_paths)
                        .into_iter()
                        .filter(|(client, _)| client == "codex")
                        .flat_map(|(_, dirs)| dirs)
                        .collect();
                (known, custom)
            }) else {
                break;
            };
            let found = cx
                .background_executor()
                .spawn(async move {
                    let Some(roots) = tm_collector::session_activity::Roots::from_env() else { return Vec::new() };
                    let where_ = tm_collector::codex_native::CodexNativeRoots::new(roots, &custom);
                    let now = chrono::Utc::now().timestamp_millis();
                    tm_collector::codex_native::read_codex_native_sessions(&where_, &known, now)
                })
                .await;
            if let Ok(mut latest) = LATEST.write() {
                *latest = found.into_iter().map(|s| ("codex".to_string(), s.last_used_ms)).collect();
            }
            cx.background_executor().timer(Duration::from_millis(RENEW_INTERVAL_MS)).await;
        }
    })
    .detach();
}
