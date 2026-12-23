//! One collection tick: a full windowed scan that rebuilds the anchor, or a
//! Today-only scan applied to it (`collectUsageOnce` in upstream
//! `collector.js`: the `anchorUsed` branch with its targeted partitions, the
//! omitted-client check and the all-client fallback).

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use chrono::Local;
use tm_core::UsageSummary;
use tm_core::ranges::native_range_past_days;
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

/// A full tick's result: the summary, Today's client partitions and, when
/// native ranges are on and the scanner has day windows, the past days.
pub struct FullScan {
    pub summary: UsageSummary,
    pub partitions: Partitions,
    /// Past local day → that day's period (`nativeRangeDays`).
    pub days: Option<BTreeMap<String, Period>>,
}

/// Today, Month and All Time from one `--window` scan (three serial scans on
/// older binaries), in the captured calendar. With `native_ranges` the same
/// spawn also reports the 29 past days (`planScanWindows`); a binary without
/// `--window` never pays for them.
pub fn full_scan(tokscale: &Tokscale, options: &CollectOptions, cal: &TickCalendar) -> Result<FullScan> {
    let mut windows: Vec<(String, String, String)> = vec![
        ("today".into(), cal.day_key.clone(), cal.day_key.clone()),
        ("month".into(), cal.month_start.clone(), cal.day_key.clone()),
        ("allTime".into(), options.all_time_since.clone(), String::new()),
    ];
    // `nativeRangePastDays(todayKey, dailySync)`: daily publication needs one
    // more closed day so all 31 daily ranges can be published.
    let mut past_days = if options.native_ranges { native_range_past_days(&cal.day_key) } else { Vec::new() };
    if options.native_ranges && options.daily_session_sync {
        past_days.push(tm_core::history::day_key_add_days(&cal.day_key, -(past_days.len() as i64 + 1)));
    }
    windows.extend(past_days.iter().map(|day| (format!("d{day}"), day.clone(), day.clone())));
    let borrowed: Vec<(&str, &str, &str)> =
        windows.iter().map(|(n, s, u)| (n.as_str(), s.as_str(), u.as_str())).collect();
    let (reports, days) = match tokscale.try_scan_windows(&borrowed, options)? {
        Some(reports) => {
            let days = (!past_days.is_empty()).then(|| {
                past_days.iter().zip(&reports[3..]).map(|(d, r)| (d.clone(), period_from_report(r))).collect()
            });
            (reports, days)
        }
        None => (tokscale.scan_windows(&borrowed[..3], options)?, None),
    };
    cal.assert_unchanged(tokscale.bucket_time_zone())?;
    let partitions = partitions_from_report(&reports[0]);
    Ok(FullScan {
        summary: UsageSummary {
            today: merge_periods(partitions.values()),
            month: period_from_report(&reports[1]),
            all_time: period_from_report(&reports[2]),
            ..Default::default()
        },
        partitions,
        days,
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
    let mut month = apply_period_delta(&anchor.month, &today, &anchor.today);
    let mut all_time = apply_period_delta(&anchor.all_time, &today, &anchor.today);
    propagate_today_identity(&today, &mut [&mut month, &mut all_time]);
    Ok(DeltaScan { summary: UsageSummary { today, month, all_time, ..Default::default() }, partitions, scanned })
}

/// `sessionHasPeriodUsage`
fn has_period_usage(period: &Period, client: &str, session_id: &str) -> bool {
    period.sessions.get(&format!("{client}:{session_id}")).is_some_and(|s| s.totals.tokens > 0)
}

/// `propagateTodayProjects` on a watch tick: copy the fresh Today scan's
/// identity onto the same session in the delta-derived periods (which carry
/// the anchor's older reading). The fresh title is authoritative; a project
/// only fills a missing one; parent links are re-resolved per period; the
/// latest model / effort follow the newer observation.
pub fn propagate_today_identity(today: &Period, periods: &mut [&mut Period]) {
    for (key, session) in &today.sessions {
        for period in periods.iter_mut() {
            let parent_usage = |client: &str, id: &str| has_period_usage(period, client, id);
            let Some(target) = period.sessions.get(key) else { continue };
            let fresh_parent_client =
                if session.meta.parent_client.is_empty() { &session.client } else { &session.meta.parent_client };
            let target_parent_client =
                if target.meta.parent_client.is_empty() { &target.client } else { &target.meta.parent_client };
            let fresh_parent = &session.meta.parent_session_id;
            let target_parent = &target.meta.parent_session_id;
            let take_parent = !fresh_parent.is_empty()
                && ((target.meta.t3_parent_link
                    && !session.meta.t3_parent_link
                    && ((fresh_parent_client == target_parent_client && fresh_parent == target_parent)
                        || parent_usage(fresh_parent_client, fresh_parent)
                        || !parent_usage(target_parent_client, target_parent)))
                    || ((fresh_parent != target_parent || fresh_parent_client != target_parent_client)
                        && (target_parent.is_empty()
                            || (!parent_usage(target_parent_client, target_parent)
                                && parent_usage(fresh_parent_client, fresh_parent)))));
            let fresh_parent_client = fresh_parent_client.clone();
            let Some(target) = period.sessions.get_mut(key) else { continue };
            if !session.project_key.is_empty() && target.project_key.is_empty() {
                target.project_key.clone_from(&session.project_key);
                target.project_label.clone_from(&session.project_label);
                target.project_path.clone_from(&session.project_path);
            }
            if !session.title.is_empty() {
                target.title.clone_from(&session.title);
            }
            let (fresh, meta) = (&session.meta, &mut target.meta);
            if !fresh.session_kind.is_empty() && meta.session_kind.is_empty() {
                meta.session_kind.clone_from(&fresh.session_kind);
            }
            if !fresh.native_session_id.is_empty() {
                meta.native_session_id.clone_from(&fresh.native_session_id);
            }
            if !fresh.t3_thread_id.is_empty() && !meta.t3_parent_link {
                meta.t3_thread_id.clone_from(&fresh.t3_thread_id);
            }
            if take_parent {
                meta.parent_session_id.clone_from(&fresh.parent_session_id);
                meta.t3_parent_link = fresh.t3_parent_link;
                meta.parent_client =
                    if fresh_parent_client != target.client { fresh_parent_client } else { String::new() };
            }
            let fresh_at = session.last_active_ms.unwrap_or(0);
            let retained_at = target.last_active_ms.unwrap_or(0);
            if fresh_at >= retained_at {
                if fresh.latest_model.is_some() {
                    meta.latest_model.clone_from(&fresh.latest_model);
                } else if fresh_at > retained_at {
                    meta.latest_model = None;
                }
            }
            if tm_core::sessions::is_reasoning_effort_client(&session.client) {
                if fresh_at >= retained_at && fresh.reasoning_effort.is_some() {
                    meta.reasoning_effort.clone_from(&fresh.reasoning_effort);
                } else if fresh_at > retained_at {
                    meta.reasoning_effort = None;
                }
            }
            target.first_active_ms = match (target.first_active_ms, session.first_active_ms) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            target.last_active_ms = target.last_active_ms.max(session.last_active_ms);
        }
    }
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
    fn today_identity_reaches_the_derived_periods() {
        let fresh = period_from_report(&json!({
            "entries": [{ "client": "claude", "sessionId": "child", "input": 5 }],
            "sessions": [{ "client": "claude", "sessionId": "child", "title": "Renamed", "parentSessionId": "root",
                "lastActiveMs": 20 }]
        }));
        let mut month = period_from_report(&json!({
            "entries": [{ "client": "claude", "sessionId": "child", "input": 3 },
                        { "client": "claude", "sessionId": "root", "input": 9 }],
            "sessions": [{ "client": "claude", "sessionId": "child", "title": "Old", "lastActiveMs": 10 }]
        }));
        month.sessions.get_mut("claude:child").unwrap().meta.latest_model = Some("old-model".into());
        propagate_today_identity(&fresh, &mut [&mut month]);
        let child = &month.sessions["claude:child"];
        assert_eq!(child.title, "Renamed");
        assert_eq!(child.meta.parent_session_id, "root");
        assert_eq!(child.meta.latest_model, None, "a newer observation without a reading clears it");
        assert_eq!(child.last_active_ms, Some(20));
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
