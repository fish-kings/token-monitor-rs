//! The dock's cells (upstream `edgeDockCells` in `main.js` +
//! `renderer/edgeDock/presentation.js`, reduced): one cell per configured item
//! (`edgeDockItems`, or the first three limit providers when automatic), each
//! carrying its rail headline and the rows its card lists.

use serde_json::Value;
use tm_core::limits::model::{LimitProvider, LimitWindow, LimitsSummary, WindowKind};
use tm_core::{PeriodKind, UsageSummary};

use super::geometry::CellKind;
use super::settings::DEFAULT_LIMIT_COUNT;
use crate::i18n::t;

/// One quota row on a card.
#[derive(Debug, Clone, PartialEq)]
pub struct CardWindow {
    pub label: String,
    pub remaining: Option<f64>,
    pub reset: String,
}

/// One account on a provider card.
#[derive(Debug, Clone, PartialEq)]
pub struct CardAccount {
    pub name: String,
    pub plan: String,
    pub windows: Vec<CardWindow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DockCell {
    /// `limit:<provider>` / `stat:<metric>` / `plugin:<ref>`.
    pub id: String,
    pub kind: CellKind,
    /// Provider id for limit cells.
    pub provider: String,
    /// Stat caption (uppercase on the rail) or provider label.
    pub label: String,
    /// The rail figure: `61%`, `--`, `185.7M`.
    pub value: String,
    /// Stat cost line.
    pub sub: String,
    /// Ring fill (remaining share, 0–100), limit cells only.
    pub remaining: Option<f64>,
    /// `remainingSeverity`: `ok`, `low`, `critical`, `unknown`.
    pub severity: &'static str,
    pub dim: bool,
    pub accounts: Vec<CardAccount>,
    /// Card footer: (Today tokens, cost), (This month tokens, cost).
    pub usage: Vec<(String, String, String)>,
}

impl DockCell {
    /// The card's natural height in page units (`edgeDock:bubbleSize`).
    pub fn card_height(&self) -> f64 {
        let header = 52.0;
        match self.kind {
            CellKind::Stat => header + 64.0,
            CellKind::Provider => {
                let accounts: f64 = self
                    .accounts
                    .iter()
                    .map(|a| 46.0 + a.windows.len() as f64 * 50.0 + 10.0)
                    .sum::<f64>()
                    .max(if self.accounts.is_empty() { 40.0 } else { 0.0 });
                header + accounts + if self.usage.is_empty() { 0.0 } else { 84.0 } + 14.0
            }
        }
    }
}

/// `remainingSeverity`
pub fn remaining_severity(remaining: Option<f64>) -> &'static str {
    match remaining {
        None => "unknown",
        Some(r) if r <= 10.0 => "critical",
        Some(r) if r <= 25.0 => "low",
        Some(_) => "ok",
    }
}

fn window_remaining(window: &LimitWindow) -> Option<f64> {
    if !window.show_meter {
        return None;
    }
    window.remaining_percent.or_else(|| window.used_percent.map(|u| 100.0 - u)).map(|p| p.clamp(0.0, 100.0))
}

fn window_label(window: &LimitWindow) -> String {
    let label = window.label.trim();
    if !label.is_empty() {
        return label.to_string();
    }
    t(match window.kind {
        WindowKind::Session => "home.limit.session",
        WindowKind::Daily => "home.limit.daily",
        WindowKind::Weekly => "home.limit.weekly",
        WindowKind::Billing => "home.limit.billing",
    })
    .to_string()
}

fn usage_rows(usage: &UsageSummary) -> Vec<(String, String, String)> {
    let (units, locale) = tm_core::compact::active();
    [(PeriodKind::Today, "edgeDock.period.today"), (PeriodKind::Month, "edgeDock.period.month")]
        .into_iter()
        .map(|(kind, key)| {
            let p = usage.period(kind);
            (
                t(key).to_string(),
                tm_core::compact::format_tokens(p.totals.tokens as f64, units, &locale),
                tm_core::currency::format_active(p.totals.cost_usd),
            )
        })
        .collect()
}

fn limit_cell(provider: &str, limits: &LimitsSummary, usage: &UsageSummary, show_used: bool, now: i64) -> DockCell {
    let entries: Vec<&LimitProvider> = limits.providers.iter().filter(|p| p.provider == provider).collect();
    // The headline is the tightest metered window across visible accounts.
    let remaining =
        entries.iter().flat_map(|p| p.windows.iter()).filter_map(window_remaining).min_by(|a, b| a.total_cmp(b));
    let shown = remaining.map(|r| if show_used { 100.0 - r } else { r });
    let accounts = entries
        .iter()
        .enumerate()
        .map(|(i, p)| CardAccount {
            name: crate::views::limits::account_title(p, i),
            plan: crate::views::limits::provider_plan(p),
            windows: p
                .windows
                .iter()
                .filter(|w| w.show_meter)
                .map(|w| CardWindow {
                    label: window_label(w),
                    remaining: window_remaining(w),
                    reset: if w.resets_at.is_some() {
                        crate::views::limits::boundary_text(w, now)
                    } else {
                        w.reset_description.clone()
                    },
                })
                .collect(),
        })
        .collect();
    DockCell {
        id: format!("limit:{provider}"),
        kind: CellKind::Provider,
        provider: provider.to_string(),
        label: tm_core::limits::catalog::provider_label(provider).to_string(),
        value: shown.map_or("--".into(), |s| format!("{}%", s.round() as i64)),
        sub: String::new(),
        remaining,
        severity: remaining_severity(remaining),
        dim: entries.iter().all(|p| p.stale),
        accounts,
        usage: usage_rows(usage),
    }
}

fn stat_cell(metric: &str, usage: &UsageSummary) -> DockCell {
    let kind = match metric {
        "today" => Some(PeriodKind::Today),
        "month" => Some(PeriodKind::Month),
        "allTime" => Some(PeriodKind::AllTime),
        "yesterday" => Some(PeriodKind::Yesterday),
        "week" => Some(PeriodKind::Week),
        "last7" => Some(PeriodKind::Last7),
        "last30" => Some(PeriodKind::Last30),
        _ => None,
    };
    let short = match metric {
        "liveRate" => t("edgeDock.statGlyph.liveRate").to_string(),
        "sessions" => t("edgeDock.sessions").to_string(),
        m => t(&format!("edgeDock.periodShort.{m}")).to_string(),
    };
    let (value, sub) = match kind.filter(|k| {
        *k == PeriodKind::Today || *k == PeriodKind::Month || usage.ranges.contains_key(k) || *k == PeriodKind::AllTime
    }) {
        Some(k) => {
            let (units, locale) = tm_core::compact::active();
            let p = usage.period(k);
            (
                tm_core::compact::format_tokens(p.totals.tokens as f64, units, &locale),
                tm_core::currency::format_active(p.totals.cost_usd),
            )
        }
        None => ("—".to_string(), String::new()),
    };
    DockCell {
        id: format!("stat:{metric}"),
        kind: CellKind::Stat,
        provider: String::new(),
        label: short,
        value,
        sub,
        remaining: None,
        severity: "ok",
        dim: false,
        accounts: Vec::new(),
        usage: usage_rows(usage),
    }
}

/// The cells for the configured items (`edgeDockItems`; `None` = automatic).
pub fn build_cells(
    items: Option<&[Value]>,
    limits: &LimitsSummary,
    usage: &UsageSummary,
    show_used: bool,
    now: i64,
) -> Vec<DockCell> {
    match items {
        None => {
            let mut ids: Vec<&str> = Vec::new();
            for p in &limits.providers {
                if !ids.contains(&p.provider.as_str()) {
                    ids.push(&p.provider);
                }
            }
            ids.into_iter().take(DEFAULT_LIMIT_COUNT).map(|id| limit_cell(id, limits, usage, show_used, now)).collect()
        }
        Some(items) => items
            .iter()
            .filter_map(|item| match item.get("type").and_then(Value::as_str)? {
                "limit" => Some(limit_cell(item.get("provider")?.as_str()?, limits, usage, show_used, now)),
                "stat" => Some(stat_cell(item.get("metric")?.as_str()?, usage)),
                // Plugin cells need the plugin runtime (not ported).
                _ => None,
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn severity_thresholds_match_upstream() {
        assert_eq!(remaining_severity(None), "unknown");
        assert_eq!(remaining_severity(Some(10.0)), "critical");
        assert_eq!(remaining_severity(Some(25.0)), "low");
        assert_eq!(remaining_severity(Some(26.0)), "ok");
    }

    #[::core::prelude::v1::test]
    fn automatic_items_take_the_first_three_providers() {
        let providers: Vec<Value> = ["claude", "codex", "codex", "cursor", "kimi"]
            .iter()
            .enumerate()
            .map(|(i, id)| {
                serde_json::json!({ "provider": id, "accountKey": format!("a{i}"), "status": "ok", "windows": [
                { "kind": "session", "usedPercent": 60 }, { "kind": "weekly", "usedPercent": 30 }
            ] })
            })
            .collect();
        let limits = LimitsSummary::from_value(&serde_json::json!({ "providers": providers }));
        let cells = build_cells(None, &limits, &UsageSummary::default(), false, 0);
        let ids: Vec<_> = cells.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["limit:claude", "limit:codex", "limit:cursor"]);
        assert_eq!(cells[0].value, "40%");
        assert_eq!(cells[0].remaining, Some(40.0));
        assert_eq!(build_cells(None, &limits, &UsageSummary::default(), true, 0)[0].value, "60%");
        assert!(build_cells(Some(&[]), &limits, &UsageSummary::default(), false, 0).is_empty());
    }
}
