//! Tray text and limit picks (upstream `src/shared/trayText.js`).
//!
//! Pure functions over the usage periods and the limits snapshot, shared by
//! the menu-bar title and the generated tray images.

use tm_core::limits::display::{credits_meter_percent, is_credits_window, spend_window};
use tm_core::limits::model::{LimitProvider, LimitStatus, LimitWindow, WindowKind};
use tm_core::usage::Period;

/// What the tray reads (`stats.periods.*` and `stats.limits.providers`).
pub struct TrayStats<'a> {
    pub today: &'a Period,
    pub month: &'a Period,
    pub all_time: &'a Period,
    pub providers: &'a [LimitProvider],
}

/// `formatTrayText` options.
#[derive(Default, Clone)]
pub struct TrayTextOptions {
    /// `limitProviderOrder` / `limitProviders` (`None` = every provider).
    pub limit_providers: Option<Vec<String>>,
    pub show_limit_used: bool,
}

/// `BARS_TRAY_ICON_MODES`
pub fn is_bars_mode(mode: &str) -> bool {
    matches!(mode, "bars" | "barsSession" | "barsWeekly" | "barsAllSessions")
}

/// `isGeneratedTrayIconMode`
pub fn is_generated_mode(mode: &str) -> bool {
    matches!(mode, "limitsAllSessions" | "liveTokenRate" | "custom") || is_bars_mode(mode)
}

/// `formatCompactNumber(value, { style: 'tray' })`: western units keep two
/// decimals for billions and trailing zeros (`1.20M`… `1.2M`, `225.44M`).
pub fn format_compact_tray(value: f64) -> String {
    use tm_core::compact::{Units, active, effective_units, format_tokens};
    let (units, locale) = active();
    if effective_units(units, &locale) == Units::Localized {
        return format_tokens(value, Units::Localized, &locale);
    }
    let num = value.round();
    let table = [(1e3, "K"), (1e6, "M"), (1e9, "B")];
    let Some(mut index) = table.iter().rposition(|(d, _)| num.abs() >= *d) else {
        return format!("{num}");
    };
    let scaled = |i: usize| {
        let digits = if i == 2 { 2 } else { 1 };
        format!("{:.digits$}", num / table[i].0)
    };
    let mut display = scaled(index);
    if display.parse::<f64>().unwrap_or(0.0).abs() >= 1000.0 && index < table.len() - 1 {
        index += 1;
        display = scaled(index);
    }
    format!("{display}{}", table[index].1)
}

/// `limitFillPercent(remaining, used, showUsed)`
fn limit_fill_percent(remaining: Option<f64>, used: Option<f64>, show_used: bool) -> Option<f64> {
    if show_used {
        remaining.map(|r| 100.0 - r).or(used)
    } else {
        remaining.or(used.map(|u| 100.0 - u))
    }
}

/// `formatPercent`
pub fn format_percent(value: Option<f64>) -> String {
    match value {
        Some(v) if v.is_finite() => format!("{}%", v.clamp(0.0, 100.0).round() as i64),
        _ => String::new(),
    }
}

/// `remainingPercent(window, provider)`: credits windows derive one.
pub fn remaining_percent(window: &LimitWindow, provider: &LimitProvider) -> Option<f64> {
    if is_credits_window(window) {
        credits_meter_percent(provider, window, true)
    } else {
        limit_fill_percent(window.remaining_percent, window.used_percent, false)
    }
}

fn metered_windows<'a>(provider: &'a LimitProvider, kind: Option<WindowKind>) -> Vec<&'a LimitWindow> {
    let codex = provider.provider.trim().eq_ignore_ascii_case("codex");
    provider
        .windows
        .iter()
        .filter(|w| {
            w.show_meter
                && kind.is_none_or(|k| w.kind == k)
                && !(codex && w.additional)
                && remaining_percent(w, provider).is_some()
        })
        .collect()
}

/// `CANONICAL_KIND_LABELS`
fn canonical_label(kind: WindowKind, label: &str) -> bool {
    let label = label.trim().to_lowercase();
    let set: &[&str] = match kind {
        WindowKind::Session => &["", "session", "5-hour", "5h"],
        WindowKind::Daily => &["", "daily"],
        WindowKind::Weekly => &["", "weekly"],
        WindowKind::Billing => &["", "total", "monthly"],
    };
    set.contains(&label.as_str())
}

fn lowest<'a>(provider: &LimitProvider, windows: impl Iterator<Item = &'a LimitWindow>) -> Option<&'a LimitWindow> {
    windows.fold(None, |pick: Option<&LimitWindow>, w| match pick {
        Some(p) if remaining_percent(w, provider) >= remaining_percent(p, provider) => Some(p),
        _ => Some(w),
    })
}

/// `preferredWindow(provider, kind)`
fn preferred_window(provider: &LimitProvider, kind: WindowKind) -> Option<&LimitWindow> {
    let windows = metered_windows(provider, Some(kind));
    if windows.len() < 2 {
        return windows.first().copied();
    }
    windows.iter().find(|w| canonical_label(kind, &w.label)).copied().or_else(|| lowest(provider, windows.into_iter()))
}

/// `gatingWindow(provider, kind)`
fn gating_window(provider: &LimitProvider, kind: WindowKind) -> Option<&LimitWindow> {
    metered_windows(provider, Some(kind)).into_iter().filter(|w| !w.additional).find(|w| canonical_label(kind, &w.label))
}

/// `compactLimitSelection(provider)`
/// (`exhausted` / `tightest_percent` feed the warn-colour surfaces.)
#[derive(Clone)]
#[allow(dead_code)]
pub struct Selection<'a> {
    pub provider: &'a LimitProvider,
    pub primary: &'a LimitWindow,
    pub secondary: Option<&'a LimitWindow>,
    pub exhausted: bool,
    pub tightest_percent: Option<f64>,
    pub primary_percent: Option<f64>,
    pub secondary_percent: Option<f64>,
}

pub fn compact_limit_selection(provider: &LimitProvider) -> Option<Selection<'_>> {
    if provider.status != LimitStatus::Ok || provider.stale {
        return None;
    }
    let session = preferred_window(provider, WindowKind::Session);
    let daily = preferred_window(provider, WindowKind::Daily);
    let weekly = preferred_window(provider, WindowKind::Weekly);
    let billing = preferred_window(provider, WindowKind::Billing);
    let primary = session.or(daily).or(weekly).or(billing)?;
    let secondary = if session.is_some() {
        daily.or(weekly)
    } else if daily.is_some() {
        weekly
    } else {
        None
    };
    let spend = spend_window(provider);
    let exhausted = WindowKind::ORDER
        .into_iter()
        .filter_map(|k| gating_window(provider, k))
        .filter(|w| w.metric.is_none() && spend.is_none_or(|s| !std::ptr::eq(s, *w)))
        .any(|w| remaining_percent(w, provider) == Some(0.0));
    let tightest_percent = provider
        .windows
        .iter()
        .filter(|w| w.show_meter)
        .filter_map(|w| remaining_percent(w, provider))
        .fold(None, |low: Option<f64>, r| Some(low.map_or(r, |l| l.min(r))));
    Some(Selection {
        provider,
        primary,
        secondary,
        exhausted,
        tightest_percent,
        primary_percent: remaining_percent(primary, provider),
        secondary_percent: secondary.and_then(|w| remaining_percent(w, provider)),
    })
}

/// `pickWorstLimitProvider(stats, { kind })`: the selection whose chosen
/// window has the least left.
pub fn pick_worst_limit_provider<'a>(
    providers: &'a [LimitProvider],
    kind: Option<WindowKind>,
) -> Option<(Selection<'a>, f64)> {
    let mut worst: Option<(Selection<'a>, f64)> = None;
    for provider in providers {
        let Some(selection) = compact_limit_selection(provider) else { continue };
        let selected = match kind {
            Some(k) => preferred_window(provider, k),
            None => lowest(provider, [Some(selection.primary), selection.secondary].into_iter().flatten()),
        };
        let Some(remaining) = selected.and_then(|w| remaining_percent(w, provider)) else { continue };
        if worst.as_ref().is_none_or(|(_, r)| remaining < *r) {
            worst = Some((selection, remaining));
        }
    }
    worst
}

/// `pickLimitProviderByKindPriority(stats, kinds)`
pub fn pick_by_kind_priority<'a>(providers: &'a [LimitProvider], kinds: &[WindowKind]) -> Option<Selection<'a>> {
    kinds.iter().find_map(|k| pick_worst_limit_provider(providers, Some(*k)).map(|(s, _)| s))
}

/// One `pickConfiguredLimitProviders` result.
pub struct ConfiguredPick<'a> {
    pub selection: Selection<'a>,
    pub remaining: Option<f64>,
    /// Mode-adjusted (remaining, or used with `showLimitUsed`).
    pub percent: Option<f64>,
    pub secondary_percent: Option<f64>,
}

fn kind_rank(kind: WindowKind) -> usize {
    WindowKind::ORDER.iter().position(|k| *k == kind).unwrap_or(usize::MAX)
}

/// `pickConfiguredLimitProviders(stats, options)`: the first two providers in
/// the configured order with a usable selection.
pub fn pick_configured_limit_providers<'a>(
    providers: &'a [LimitProvider],
    options: &TrayTextOptions,
) -> Vec<ConfiguredPick<'a>> {
    let norm = |s: &str| s.trim().to_lowercase();
    let mut stats_order: Vec<String> = Vec::new();
    for p in providers {
        let id = norm(&p.provider);
        if !id.is_empty() && !stats_order.contains(&id) {
            stats_order.push(id);
        }
    }
    let enabled: Option<Vec<String>> =
        options.limit_providers.as_ref().map(|l| l.iter().map(|s| norm(s)).filter(|s| !s.is_empty()).collect());
    let mut order: Vec<String> = Vec::new();
    for id in enabled.iter().flatten().chain(stats_order.iter()) {
        if stats_order.contains(id) && !order.contains(id) && enabled.as_ref().is_none_or(|e| e.contains(id)) {
            order.push(id.clone());
        }
    }
    let show_used = options.show_limit_used;
    let mut picks = Vec::new();
    for id in order {
        let mut pick: Option<ConfiguredPick<'a>> = None;
        for provider in providers.iter().filter(|p| norm(&p.provider) == id) {
            let Some(selection) = compact_limit_selection(provider) else { continue };
            let mode_percent = |w: Option<&LimitWindow>| -> Option<f64> {
                let w = w?;
                if !is_credits_window(w) {
                    return limit_fill_percent(w.remaining_percent, w.used_percent, show_used);
                }
                let left = remaining_percent(w, provider)?;
                Some(if show_used { 100.0 - left } else { left })
            };
            let remaining = remaining_percent(selection.primary, provider);
            let candidate = ConfiguredPick {
                percent: mode_percent(Some(selection.primary)),
                secondary_percent: mode_percent(selection.secondary),
                remaining,
                selection,
            };
            let better = match &pick {
                None => true,
                Some(p) => {
                    let (c, r) = (kind_rank(candidate.selection.primary.kind), kind_rank(p.selection.primary.kind));
                    c < r || (c == r && candidate.remaining < p.remaining)
                }
            };
            if better {
                pick = Some(candidate);
            }
        }
        if let Some(p) = pick {
            picks.push(p);
            if picks.len() == 2 {
                break;
            }
        }
    }
    picks
}

/// `formatConfiguredSessionLimits`
pub fn format_configured_session_limits(providers: &[LimitProvider], options: &TrayTextOptions) -> String {
    let picks = pick_configured_limit_providers(providers, options);
    let parts: Vec<String> = match picks.as_slice() {
        [] => return String::new(),
        [one] => vec![format_percent(one.percent), format_percent(one.secondary_percent)],
        many => many.iter().map(|p| format_percent(p.percent)).collect(),
    };
    parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}

/// `formatTrayText(stats, contentMode, currency, options)`; costs use the
/// active display currency.
pub fn format_tray_text(stats: &TrayStats, mode: &str, options: &TrayTextOptions) -> String {
    if matches!(mode, "icon" | "liveTokenRate" | "custom") {
        return String::new();
    }
    if mode == "limitsAllSessions" {
        return format_configured_session_limits(stats.providers, options);
    }
    if is_bars_mode(mode) && pick_worst_limit_provider(stats.providers, None).is_some() {
        return String::new();
    }
    let cost = |p: &Period| tm_core::currency::format_active(p.totals.cost_usd);
    let tokens = |p: &Period| format_compact_tray(p.totals.tokens as f64);
    match mode {
        "cost" => cost(stats.today),
        "costMonth" => cost(stats.month),
        "costAll" => cost(stats.all_time),
        "tokensMonth" => tokens(stats.month),
        "tokensAll" => tokens(stats.all_time),
        "bothMonth" => format!("{} · {}", tokens(stats.month), cost(stats.month)),
        "bothAll" => format!("{} · {}", tokens(stats.all_time), cost(stats.all_time)),
        "both" => format!("{} · {}", tokens(stats.today), cost(stats.today)),
        _ => tokens(stats.today),
    }
}

/// `trayUsagePeriod(contentMode)`
fn usage_period<'a>(stats: &TrayStats<'a>, mode: &str) -> Option<&'a Period> {
    match mode {
        "tokensAll" | "costAll" | "bothAll" => Some(stats.all_time),
        "tokensMonth" | "costMonth" | "bothMonth" => Some(stats.month),
        "tokens" | "cost" | "both" => Some(stats.today),
        _ => None,
    }
}

/// `pickUsageTrayIconId` / `pickUsageProviderId`: the client with the most
/// tokens (cost modes: the most cost) in the mode's period.
pub fn pick_usage_provider_id(stats: &TrayStats, mode: &str) -> Option<String> {
    let period = usage_period(stats, mode)?;
    let by_cost = matches!(mode, "cost" | "costMonth" | "costAll");
    let top = |metric: &dyn Fn(&tm_core::usage::Totals) -> f64| {
        let mut top: Option<(&String, f64)> = None;
        for (client, totals) in &period.clients {
            let v = metric(totals);
            if v.is_finite() && v > 0.0 && top.is_none_or(|(_, t)| v > t) {
                top = Some((client, v));
            }
        }
        top.map(|(c, _)| c.clone())
    };
    let cost_client = if by_cost { top(&|t| t.cost_usd) } else { None };
    cost_client.or_else(|| top(&|t| t.tokens as f64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn compact_tray_style_keeps_trailing_zeros() {
        tm_core::compact::set_active(tm_core::compact::Units::Western, "en");
        assert_eq!(format_compact_tray(1_200_000.0), "1.2M");
        assert_eq!(format_compact_tray(225_437_666.0), "225.4M");
        assert_eq!(format_compact_tray(2_000_000_000.0), "2.00B");
        assert_eq!(format_compact_tray(1_000.0), "1.0K");
        assert_eq!(format_compact_tray(999_960.0), "1.0M");
        assert_eq!(format_compact_tray(512.0), "512");
    }

    fn demo_providers() -> Vec<LimitProvider> {
        tm_core::limits::demo::demo_limits_summary(1_700_000_000_000).providers
    }

    #[::core::prelude::v1::test]
    fn limits_text_and_worst_pick() {
        let providers = demo_providers();
        let text = format_configured_session_limits(&providers, &TrayTextOptions::default());
        assert!(text.contains('%'), "{text}");
        assert!(pick_worst_limit_provider(&providers, None).is_some());
    }
}
