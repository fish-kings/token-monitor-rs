//! Token Monitor collector.
//!
//! Drives the vendored `tokscale` scanner the same way upstream
//! `src/shared/collector.js` does for a full tick: one `--window` scan that
//! reports Today, Month and All Time, falling back to three serial scans for a
//! binary without windowed mode. The resident runtime ([`runtime`]) adds
//! file watching, Today-only delta ticks against the full-scan anchor and
//! the anchor's restart file.

pub mod anchor;
pub mod client_archive;
pub mod client_health;
pub mod codex_dots;
pub mod codex_native;
pub mod daily_archive;
pub mod delta;
pub mod graph;
pub mod hooks;
pub mod runtime;
pub mod session_activity;
pub mod session_detail;
pub mod session_metadata;
pub mod sources;
pub mod tokscale;
pub mod watch;

use anyhow::Result;
use chrono::{Datelike, Local};
use tm_core::UsageSummary;
use tm_core::usage::period_from_report;

pub use tokscale::Tokscale;

/// Upstream `DEFAULT_ALL_TIME_SINCE`.
pub const DEFAULT_ALL_TIME_SINCE: &str = "2024-01-01";

#[derive(Debug, Clone)]
pub struct CollectOptions {
    pub clients: Vec<String>,
    pub all_time_since: String,
    pub projects: bool,
    /// Report the 29 past days as `d<YYYY-MM-DD>` windows on full scans so
    /// the native ranges (Yesterday, This week, Last 7/30 days) can be
    /// composed (`nativeRangesEnabled`). Needs a `--window` scanner.
    pub native_ranges: bool,
    /// First day of the week for This week (0 = Sunday).
    pub week_starts_on: u32,
    /// `dailySessionSyncEnabled`: scan one more past day (30) and keep each
    /// past day's sessions (`dailySessionPastDays`) for daily fixed-range
    /// publication. Upstream turns it on in Hub client/host modes.
    pub daily_session_sync: bool,
}

impl Default for CollectOptions {
    fn default() -> Self {
        Self {
            clients: tm_core::catalog::default_client_ids().into_iter().map(String::from).collect(),
            all_time_since: DEFAULT_ALL_TIME_SINCE.into(),
            projects: true,
            native_ranges: false,
            week_starts_on: 1,
            daily_session_sync: false,
        }
    }
}

/// One full collection in the system calendar captured at its start.
pub fn collect_once(tokscale: &Tokscale, options: &CollectOptions) -> Result<UsageSummary> {
    let today = Local::now().date_naive();
    let today_key = today.format("%Y-%m-%d").to_string();
    let month_start = format!("{:04}-{:02}-01", today.year(), today.month());
    let windows = [
        ("today", today_key.as_str(), today_key.as_str()),
        ("month", month_start.as_str(), today_key.as_str()),
        ("allTime", options.all_time_since.as_str(), ""),
    ];
    let reports = tokscale.scan_windows(&windows, options)?;
    Ok(UsageSummary {
        today: period_from_report(&reports[0]),
        month: period_from_report(&reports[1]),
        all_time: period_from_report(&reports[2]),
        ..Default::default()
    })
}
pub mod archive;
pub mod pricing;
pub mod project_root;
pub mod scan_paths;
pub mod selfsync;
pub mod subprocess;
pub mod tokscale_config;
pub mod wsl;
