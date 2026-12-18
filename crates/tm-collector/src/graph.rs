//! Daily usage history from `tokscale graph` (upstream `runTokscaleGraph` and
//! the history half of a collector tick in `src/shared/collector.js`).

use anyhow::Result;
use chrono::Local;
use serde_json::Value;
use tm_core::history::{self, History};

use crate::{CollectOptions, Tokscale};

/// Upstream `DEFAULT_HISTORY_INTERVAL_MS` (15 minutes).
pub const DEFAULT_HISTORY_INTERVAL_MS: u64 = 15 * 60 * 1000;
/// Allowed `historyIntervalMs` values (`HISTORY_INTERVAL_VALUES`).
pub const HISTORY_INTERVAL_VALUES_MS: [u64; 5] = [5 * 60_000, 10 * 60_000, 15 * 60_000, 30 * 60_000, 60 * 60_000];

/// `normalizeHistoryIntervalMs`
pub fn normalize_history_interval_ms(value: Option<u64>) -> u64 {
    value.filter(|v| HISTORY_INTERVAL_VALUES_MS.contains(v)).unwrap_or(DEFAULT_HISTORY_INTERVAL_MS)
}

/// The local calendar day key (`localTodayKey`).
pub fn local_today_key() -> String {
    Local::now().date_naive().format("%Y-%m-%d").to_string()
}

/// `tokscale --offline graph [--since D --until D] --bucket-timezone TZ
/// --client <filter> --no-spinner`. `day` limits the run to one day. Returns
/// `{ contributions: [] }` when no tracked client is scannable.
pub fn run_graph(tokscale: &Tokscale, clients: &[String], day: Option<&str>) -> Result<Value> {
    let time_zone = tokscale.bucket_time_zone().to_string();
    let json = tokscale.run_json_with_filter(clients, |filter| {
        let mut args: Vec<String> = vec!["--offline".into(), "graph".into()];
        if let Some(day) = day {
            args.extend(["--since".into(), day.into(), "--until".into(), day.into()]);
        }
        args.extend([
            "--bucket-timezone".into(),
            time_zone.clone(),
            "--client".into(),
            filter.to_string(),
            "--no-spinner".into(),
        ]);
        args
    })?;
    Ok(json.unwrap_or_else(|| serde_json::json!({ "contributions": [] })))
}

/// Full history for the tracked clients, normalized at `today_key`.
pub fn collect_history(tokscale: &Tokscale, options: &CollectOptions, today_key: &str) -> Result<History> {
    let raw = run_graph(tokscale, &options.clients, None)?;
    let graph = history::parse_graph(&raw);
    Ok(history::normalize_history(&graph, today_key, history::DEFAULT_CAP_DAYS))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interval_falls_back_to_default() {
        assert_eq!(normalize_history_interval_ms(Some(600_000)), 600_000);
        assert_eq!(normalize_history_interval_ms(Some(1234)), DEFAULT_HISTORY_INTERVAL_MS);
        assert_eq!(normalize_history_interval_ms(None), DEFAULT_HISTORY_INTERVAL_MS);
    }

    /// Runs the real scanner when one is installed.
    #[test]
    fn real_graph_parses() {
        let Some(tokscale) = Tokscale::locate() else {
            return;
        };
        let today = local_today_key();
        let history = collect_history(&tokscale, &CollectOptions::default(), &today).expect("graph run");
        let sum: u64 = history.daily_totals.iter().map(|d| d.tokens).sum();
        assert_eq!(sum, history.summary.total_tokens);
    }
}
