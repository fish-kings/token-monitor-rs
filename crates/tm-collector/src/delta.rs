//! One collection tick: a full windowed scan that rebuilds the anchor, or a
//! Today-only scan applied to it (`collectUsageOnce` in upstream
//! `collector.js`: the `anchorUsed` branch with its targeted partitions, the
//! omitted-client check and the all-client fallback).

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use chrono::Local;
use tm_core::UsageSummary;
use tm_core::usage::{
    Period, UNATTRIBUTED_USAGE_CLIENT, apply_period_delta, merge_periods, partitions_from_report, period_from_report,
    period_has_usage,
};

use crate::anchor::{Anchor, calendar_key, local_day_key};
use crate::{CollectOptions, Tokscale};

pub type Partitions = BTreeMap<String, Period>;

/// The calendar a tick captured before its first scan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickCalendar {
    pub day_key: String,
    pub month_start: String,
    pub calendar_key: String,
}

impl TickCalendar {
    pub fn capture(time_zone: &str) -> Self {
        let now = Local::now();
        let day_key = local_day_key(now);
        Self { month_start: format!("{}-01", &day_key[..7]), calendar_key: calendar_key(time_zone, now), day_key }
    }

    /// `assertCollectionCalendar`: a scan that straddled midnight or a zone
    /// change must not publish.
    pub fn assert_unchanged(&self, time_zone: &str) -> Result<()> {
        let now = Self::capture(time_zone);
        if now.day_key != self.day_key || now.calendar_key != self.calendar_key {
            bail!(CalendarChanged);
        }
        Ok(())
    }
}

#[derive(Debug)]
pub struct CalendarChanged;

impl std::fmt::Display for CalendarChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("System timezone changed during usage collection; retry the full scan")
    }
}

impl std::error::Error for CalendarChanged {}

/// A full tick's result: the summary and Today's client partitions.
pub struct FullScan {
    pub summary: UsageSummary,
    pub partitions: Partitions,
}

/// Today, Month and All Time from one `--window` scan (three serial scans on
/// older binaries), in the captured calendar.
pub fn full_scan(tokscale: &Tokscale, options: &CollectOptions, cal: &TickCalendar) -> Result<FullScan> {
    let windows = [
        ("today", cal.day_key.as_str(), cal.day_key.as_str()),
        ("month", cal.month_start.as_str(), cal.day_key.as_str()),
        ("allTime", options.all_time_since.as_str(), ""),
    ];
    let reports = tokscale.scan_windows(&windows, options)?;
    cal.assert_unchanged(tokscale.bucket_time_zone())?;
    let partitions = partitions_from_report(&reports[0]);
    Ok(FullScan {
        summary: UsageSummary {
            today: merge_periods(partitions.values()),
            month: period_from_report(&reports[1]),
            all_time: period_from_report(&reports[2]),
        },
        partitions,
    })
}

fn scan_today(
    tokscale: &Tokscale,
    options: &CollectOptions,
    clients: &[String],
    cal: &TickCalendar,
) -> Result<Partitions> {
    let scoped = CollectOptions { clients: clients.to_vec(), ..options.clone() };
    let reports = tokscale.scan_windows(&[("today", cal.day_key.as_str(), cal.day_key.as_str())], &scoped)?;
    cal.assert_unchanged(tokscale.bucket_time_zone())?;
    Ok(partitions_from_report(&reports[0]))
}

/// `canTargetTodayPartitions`
pub fn can_target(partitions: Option<&Partitions>, targets: &[String]) -> bool {
    if targets.is_empty() {
        return true;
    }
    partitions.is_some_and(|p| {
        !period_has_usage(p.get(UNATTRIBUTED_USAGE_CLIENT)) && targets.iter().all(|c| p.contains_key(c))
    })
}

/// `completeTodayPartitions`
pub fn complete_partitions(mut partitions: Partitions, clients: &[String]) -> Partitions {
    for client in clients {
        partitions.entry(client.clone()).or_default();
    }
    partitions
}

/// `replaceTodayPartitions`
pub fn replace_partitions(current: &Partitions, fresh: Partitions, targets: &[String]) -> Partitions {
    let mut next = current.clone();
    for client in targets {
        next.insert(client.clone(), Period::default());
    }
    next.extend(fresh);
    next
}

/// Whether a targeted union scan can be accepted as is
/// (`hasUnsafeTargetedResult` before the omitted-client check), and the
/// omitted targets that still need that check.
pub fn targeted_result_safety(fresh: &Partitions, current: &Partitions, targets: &[String]) -> (bool, Vec<String>) {
    let missing: Vec<String> = if targets.len() > 1 {
        targets.iter().filter(|c| !fresh.contains_key(*c)).cloned().collect()
    } else {
        Vec::new()
    };
    let all_missing = !missing.is_empty() && missing.len() == targets.len();
    let unsafe_result = period_has_usage(fresh.get(UNATTRIBUTED_USAGE_CLIENT))
        || fresh.keys().any(|c| c != UNATTRIBUTED_USAGE_CLIENT && !targets.contains(c))
        || all_missing
        || missing.iter().any(|c| period_has_usage(current.get(c)));
    (unsafe_result, missing)
}

pub struct DeltaScan {
    pub summary: UsageSummary,
    pub partitions: Partitions,
    /// The clients actually scanned (empty: all).
    pub scanned: Vec<String>,
}

/// A watch / anchored tick: scan Today only — just `targets` when the
/// partitions allow it, else every client — and derive Month and All Time
/// with [`apply_period_delta`] against the anchor.
pub fn delta_scan(
    tokscale: &Tokscale,
    options: &CollectOptions,
    cal: &TickCalendar,
    anchor: &Anchor,
    partitions: Option<&Partitions>,
    targets: &[String],
) -> Result<DeltaScan> {
    let current = partitions.filter(|_| !targets.is_empty() && can_target(partitions, targets));
    let next = match current {
        Some(current) => {
            let mut fresh = scan_today(tokscale, options, targets, cal)?;
            let (mut unsafe_result, missing) = targeted_result_safety(&fresh, current, targets);
            // A union can hide cross-attribution: verify omitted, previously
            // empty targets are still empty before accepting it.
            if !unsafe_result && !missing.is_empty() {
                let check = scan_today(tokscale, options, &missing, cal)?;
                unsafe_result = check.values().any(|p| period_has_usage(Some(p)));
            }
            if unsafe_result {
                // Rebuild every partition; merging a retry into the union
                // could double count.
                (
                    complete_partitions(scan_today(tokscale, options, &options.clients, cal)?, &options.clients),
                    Vec::new(),
                )
            } else {
                fresh.remove(UNATTRIBUTED_USAGE_CLIENT);
                (replace_partitions(current, fresh, targets), targets.to_vec())
            }
        }
        None => {
            (complete_partitions(scan_today(tokscale, options, &options.clients, cal)?, &options.clients), Vec::new())
        }
    };
    let (partitions, scanned) = next;
    let today = merge_periods(partitions.values());
    let month = apply_period_delta(&anchor.month, &today, &anchor.today);
    let all_time = apply_period_delta(&anchor.all_time, &today, &anchor.today);
    Ok(DeltaScan { summary: UsageSummary { today, month, all_time }, partitions, scanned })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn part(client: &str, tokens: u64) -> Period {
        period_from_report(&json!({ "entries": [{ "client": client, "sessionId": "s", "input": tokens }] }))
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn targeting_needs_complete_attributed_partitions() {
        let mut p = Partitions::new();
        p.insert("claude".into(), part("claude", 5));
        assert!(can_target(None, &[]));
        assert!(!can_target(None, &v(&["claude"])));
        assert!(can_target(Some(&p), &v(&["claude"])));
        assert!(!can_target(Some(&p), &v(&["codex"])));
        p.insert(UNATTRIBUTED_USAGE_CLIENT.into(), part("x", 1));
        assert!(!can_target(Some(&p), &v(&["claude"])));
    }

    #[test]
    fn replace_clears_targets_and_keeps_others() {
        let mut current = Partitions::new();
        current.insert("claude".into(), part("claude", 5));
        current.insert("codex".into(), part("codex", 7));
        let mut fresh = Partitions::new();
        fresh.insert("claude".into(), part("claude", 9));
        let next = replace_partitions(&current, fresh, &v(&["claude", "gemini"]));
        assert_eq!(next["claude"].totals.tokens, 9);
        assert_eq!(next["codex"].totals.tokens, 7);
        assert_eq!(next["gemini"].totals.tokens, 0);
        let done = complete_partitions(Partitions::new(), &v(&["a", "b"]));
        assert_eq!(done.len(), 2);
    }

    #[test]
    fn union_safety_follows_upstream_rules() {
        let targets = v(&["claude", "codex"]);
        let mut current = Partitions::new();
        current.insert("claude".into(), part("claude", 5));
        current.insert("codex".into(), Period::default());
        let mut fresh = Partitions::new();
        fresh.insert("claude".into(), part("claude", 6));
        // codex omitted but was empty: safe pending the omitted-client check.
        assert_eq!(targeted_result_safety(&fresh, &current, &targets), (false, v(&["codex"])));
        // An omitted client that had usage today is unsafe.
        current.insert("codex".into(), part("codex", 3));
        assert!(targeted_result_safety(&fresh, &current, &targets).0);
        // A non-target client in the result is unexpected attribution.
        let mut stray = fresh.clone();
        stray.insert("codex".into(), part("codex", 3));
        stray.insert("gemini".into(), part("gemini", 1));
        assert!(targeted_result_safety(&stray, &current, &targets).0);
        // Every target missing.
        let mut empty = Partitions::new();
        empty.insert(UNATTRIBUTED_USAGE_CLIENT.into(), Period::default());
        assert!(targeted_result_safety(&empty, &current, &targets).0);
        // A single target is never "missing".
        assert_eq!(targeted_result_safety(&empty, &current, &v(&["claude"])), (false, vec![]));
    }
}
