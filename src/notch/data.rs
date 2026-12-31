//! What the notch shows (upstream `notch/data.js` `buildNotchData`,
//! `notch/panel.js` and the panel renderer's own models): the collapsed
//! summary and a snapshot of everything the open panel's pages draw.

use std::collections::BTreeMap;

use tm_core::limits::model::{LimitProvider, LimitStatus, LimitWindow, LimitsSummary, WindowKind};
use tm_core::sessions::{Clock, ListOptions, SortOrder};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary};

use super::settings::NotchSettings;
use crate::edge_dock::cells::remaining_severity;
use crate::native::tray_text;
use tm_core::session_live::{self, ActivityState, ContextReading, LiveFactsMap};

/// `NOTCH_WEEK_DAYS`
pub const NOTCH_WEEK_DAYS: i64 = 7;
/// `BREAKDOWN_ROWS`
pub const BREAKDOWN_ROWS: usize = 4;

/// `PANEL_METRICS`
pub mod panel_metrics {
    pub const BAND: f64 = 34.0;
    pub const PAGES: f64 = 176.0;
    pub const GAP: f64 = 6.0;
    pub const BOTTOM: f64 = 18.0;
}

/// `panelContentHeight({ attached, zoom })`
pub fn panel_content_height(attached: bool, zoom: f64) -> f64 {
    use panel_metrics as p;
    let rows = p::GAP + p::PAGES + p::BOTTOM;
    ((if attached { rows } else { p::BAND + rows }) * zoom).ceil()
}

// ------------------------------------------------------------------ summary

/// One collapsed-summary item (the resolved tray layout outputs the
/// renderer draws).
#[derive(Debug, Clone, PartialEq)]
pub enum SummaryItem {
    /// A mark: `app` (Σ), `?`, a provider or a client id. `limit` paints the
    /// provider's limits mark.
    Icon { provider: String, limit: bool },
    /// A reading, with an optional unit word (`notch.left` / `notch.used`).
    Text {
        text: String,
        unit: Option<&'static str>,
        alert: bool,
        available: bool,
        /// `measure`: the numeric fact behind the text, for rolls / counts.
        measure: Option<Measure>,
        /// `fontStyle` (`normal` | `condensed` | `menubar` | `compactMono`).
        font_style: &'static str,
    },
    /// Quota bars (`doubleBar`), with the mark of the provider they read.
    Bars { icon: Option<String>, rows: Vec<f64> },
    /// A two-line reading (`stack`): `(text, available)` rows, aligned left
    /// or right, beside an optional mark.
    Stack { icon: Option<String>, font_style: &'static str, left: bool, rows: Vec<(String, bool)> },
    /// A spacer or separator dot (`spacer`), `size` narrow | regular | wide.
    Spacer { dot: bool, size: &'static str },
    /// Live session activity.
    Activity { running: usize, waiting: usize, provider: String },
}

impl SummaryItem {
    /// A reading (anything but a standalone mark or spacer).
    pub fn is_reading(&self) -> bool {
        !matches!(self, SummaryItem::Icon { .. } | SummaryItem::Spacer { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub items: Vec<SummaryItem>,
    /// `sessionOnly`: the sessions mode's activity group.
    pub session_only: bool,
    /// `automatic`: `activity` / `alert` when the automatic mode picked one.
    pub automatic: Option<&'static str>,
}

/// A reading's numeric fact and how a counted value is formatted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    pub value: f64,
    /// `tokens` (compact), `tray` (the tray's compact tokens) or `percent`.
    pub kind: &'static str,
}

impl Measure {
    pub fn format(&self, value: f64) -> String {
        match self.kind {
            "percent" => format!("{}%", value.round()),
            "tray" => tray_text::format_compact_tray(value),
            _ => tokens_text(value),
        }
    }
}

/// `allocateNotchSummary(items, cameraGap)`: which items sit left and right
/// of the camera.
#[derive(Debug, Clone, PartialEq)]
pub struct Allocation {
    pub left: Vec<usize>,
    pub right: Vec<usize>,
    pub primary: Option<usize>,
    pub optional_right: bool,
}

pub fn allocate_summary(items: &[SummaryItem], camera_gap: bool) -> Allocation {
    let readings: Vec<usize> = items.iter().enumerate().filter(|(_, i)| i.is_reading()).map(|(i, _)| i).collect();
    let distributed = camera_gap && readings.len() > 1;
    let split = readings.first().map_or(items.len(), |r| r + usize::from(distributed));
    let mut left: Vec<usize> = (0..split.min(items.len())).collect();
    let mut right: Vec<usize> = (split.min(items.len())..items.len()).collect();
    if camera_gap {
        // Spacers never sit against the camera.
        while left.last().is_some_and(|i| matches!(items[*i], SummaryItem::Spacer { .. })) {
            left.pop();
        }
        while right.first().is_some_and(|i| matches!(items[*i], SummaryItem::Spacer { .. })) {
            right.remove(0);
        }
    }
    Allocation {
        left,
        right,
        primary: if distributed { readings.first().copied() } else { None },
        optional_right: distributed,
    }
}

/// One measured summary field for [`fit_summary_items`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct FitItem {
    pub width: f64,
    pub minimum: f64,
    pub spacer: bool,
}

/// `fitNotchSummaryItems`: which fields fit the budget, the primary first.
#[derive(Debug, Clone, PartialEq)]
pub struct Fitted {
    pub visible: Vec<usize>,
    pub widths: Vec<f64>,
    pub minimum: f64,
    pub overflow: bool,
}

pub fn fit_summary_items(
    items: &[FitItem],
    budget: f64,
    gap: f64,
    overflow_width: f64,
    primary: Option<usize>,
    optional: bool,
) -> Fitted {
    let first = items.iter().position(|i| !i.spacer);
    let required = primary.or(if optional { None } else { first });
    let limit = budget.max(0.0);
    let mut widths: Vec<f64> = items.iter().map(|i| i.width).collect();
    let mut visible: Vec<usize> = Vec::new();
    let width_for = |indices: &[usize], widths: &[f64]| {
        indices.iter().map(|i| widths[*i]).sum::<f64>() + indices.len().saturating_sub(1) as f64 * gap
    };
    if let Some(r) = required
        && items[r].minimum <= limit
    {
        widths[r] = widths[r].min(limit);
        visible.push(r);
    }
    for index in 0..items.len() {
        if Some(index) == required {
            continue;
        }
        let mut next = visible.clone();
        next.push(index);
        next.sort_unstable();
        if width_for(&next, &widths) > limit {
            break;
        }
        visible = next;
    }
    while visible.last().is_some_and(|i| items[*i].spacer) {
        visible.pop();
    }
    let ellipsis = visible.iter().any(|i| widths[*i] < items[*i].width);
    let omitted = items.iter().enumerate().any(|(i, item)| !item.spacer && !visible.contains(&i));
    let overflow = omitted
        && !ellipsis
        && width_for(&visible, &widths) + if visible.is_empty() { 0.0 } else { gap } + overflow_width <= limit;
    Fitted { minimum: required.map_or(0.0, |r| items[r].width), visible, widths, overflow }
}

// ------------------------------------------------------------------ panel

/// One session row the panel lists: a main session with its subagents.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionModel {
    /// The main session's key.
    pub key: String,
    pub client: String,
    pub title: String,
    pub model: String,
    pub cache_hit: String,
    pub age_short: String,
    pub last_ms: i64,
    pub tokens: u64,
    /// `sessionActivityState` (`tm_core::session_live`).
    pub state: ActivityState,
    /// `sessionContextForRow`: context headroom while not idle.
    pub context: Option<ContextReading>,
    /// `sessionPromptCacheForRow`: minutes of Claude prompt cache left.
    pub cache_minutes: Option<i64>,
    /// `sessionMembers`: the tool and state of each session in this row.
    pub members: Vec<(String, ActivityState)>,
}

impl SessionModel {
    pub fn running(&self) -> bool {
        self.state == ActivityState::Running
    }
    pub fn waiting(&self) -> bool {
        self.state == ActivityState::Waiting
    }
    /// Running or waiting (`notch-active`).
    pub fn live(&self) -> bool {
        self.state.is_live()
    }
}

/// A period's totals and its tool / model breakdown, largest first.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PeriodModel {
    pub available: bool,
    pub tokens: u64,
    pub cost_usd: f64,
    pub unpriced: u64,
    pub clients: Vec<(String, u64)>,
    pub models: Vec<(String, u64)>,
}

impl PeriodModel {
    fn from_period(period: &Period) -> Self {
        let sorted = |map: &BTreeMap<String, tm_core::usage::Totals>| {
            let mut rows: Vec<(String, u64)> =
                map.iter().filter(|(_, v)| v.tokens > 0).map(|(k, v)| (k.clone(), v.tokens)).collect();
            rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            rows
        };
        PeriodModel {
            available: true,
            tokens: period.totals.tokens,
            cost_usd: period.totals.cost_usd,
            unpriced: period.totals.unpriced,
            clients: sorted(&period.clients),
            models: sorted(&period.models),
        }
    }
}

/// One day of `notchWeek`.
#[derive(Debug, Clone, PartialEq)]
pub struct WeekDay {
    pub date: String,
    pub tokens: Option<u64>,
    pub cost_usd: Option<f64>,
    pub unpriced: u64,
    pub clients: Vec<(String, u64)>,
    pub today: bool,
}

/// `notchWeek`: the seven local days ending today.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Week {
    pub days: Vec<WeekDay>,
    pub complete: bool,
    pub available: bool,
}

/// History's daily rows the week reads (`historyPreview.daily`).
pub struct HistoryDays<'a> {
    pub days: &'a [tm_core::history::Day],
    pub complete: bool,
}

/// `notchWeek(stats, now, history)`
pub fn notch_week(today_key: &str, today: Option<&PeriodModel>, history: Option<&HistoryDays>) -> Week {
    let mut days = Vec::new();
    for offset in (0..NOTCH_WEEK_DAYS).rev() {
        let date = tm_core::history::day_key_add_days(today_key, -offset);
        let is_today = date == today_key;
        let day = if is_today && let Some(t) = today {
            Some(WeekDay {
                date: date.clone(),
                tokens: Some(t.tokens),
                cost_usd: Some(t.cost_usd),
                unpriced: t.unpriced,
                clients: t.clients.clone(),
                today: true,
            })
        } else {
            let found = history.and_then(|h| h.days.iter().find(|d| d.date.get(..10) == Some(date.as_str())));
            match (found, history) {
                (Some(d), _) => {
                    let mut clients: Vec<(String, u64)> =
                        d.per_client.iter().filter(|(_, b)| b.tokens > 0).map(|(c, b)| (c.clone(), b.tokens)).collect();
                    clients.sort_by_key(|c| std::cmp::Reverse(c.1));
                    Some(WeekDay {
                        date: date.clone(),
                        tokens: Some(d.tokens),
                        cost_usd: Some(d.cost),
                        unpriced: d.unpriced,
                        clients,
                        today: is_today,
                    })
                }
                (None, Some(h)) if h.complete => Some(WeekDay {
                    date: date.clone(),
                    tokens: Some(0),
                    cost_usd: Some(0.0),
                    unpriced: 0,
                    clients: Vec::new(),
                    today: is_today,
                }),
                _ => None,
            }
        };
        days.push(day.unwrap_or(WeekDay {
            date,
            tokens: None,
            cost_usd: None,
            unpriced: 0,
            clients: Vec::new(),
            today: is_today,
        }));
    }
    let available = days.iter().take(days.len() - 1).any(|d| d.tokens.is_some());
    Week { days, complete: history.is_some_and(|h| h.complete), available }
}

/// `breakdownRows`: the top rows plus one remainder, so shares sum to the
/// total. `None` key is the "Other" row.
pub fn breakdown_rows(entries: &[(String, u64)], limit: usize) -> Vec<(Option<String>, u64)> {
    let rows: Vec<&(String, u64)> = entries.iter().filter(|e| e.1 > 0).collect();
    if rows.len() <= limit {
        return rows.into_iter().map(|(k, v)| (Some(k.clone()), *v)).collect();
    }
    let mut out: Vec<(Option<String>, u64)> = rows[..limit - 1].iter().map(|(k, v)| (Some(k.clone()), *v)).collect();
    out.push((None, rows[limit - 1..].iter().map(|e| e.1).sum()));
    out
}

/// One quota window in a limits column.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowModel {
    pub label: String,
    /// Remaining share (0–100), when metered.
    pub remaining: Option<f64>,
    /// A text reading in place of the number (`detail`, `unlimited`).
    pub detail: Option<String>,
    pub reset: String,
}

/// One limits column: a visible account of a provider.
#[derive(Debug, Clone, PartialEq)]
pub struct LimitColumn {
    pub key: String,
    pub provider: String,
    pub name: String,
    pub plan: String,
    /// The account title when the provider has several accounts.
    pub account: Option<String>,
    pub freshness: String,
    pub stale: bool,
    pub windows: Vec<WindowModel>,
    /// Status note when there is nothing to read.
    pub note: Option<String>,
}

/// `homeFuel`: a provider's first two readings.
#[derive(Debug, Clone, PartialEq)]
pub struct FuelItem {
    pub provider: String,
    pub readings: Vec<Option<f64>>,
}

/// Everything the open panel draws.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Panel {
    pub today: PeriodModel,
    pub month: PeriodModel,
    pub week: Week,
    pub sessions: Vec<SessionModel>,
    pub columns: Vec<LimitColumn>,
    pub fuel: Vec<FuelItem>,
    /// The `stat:liveRate` cell (the status reading).
    pub live_rate: PanelRate,
    pub pages: Vec<String>,
}

/// The panel's live-rate reading (`statCell('liveRate')`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct PanelRate {
    /// The reading in the active mode; `None` without a sample.
    pub rate: Option<f64>,
    pub idle: bool,
    /// `rateMode === 'burn'` (TPM).
    pub burn: bool,
}

/// The notch's whole input (`notchController.setData`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NotchData {
    pub summary: Option<Summary>,
    pub panel: Panel,
}

/// Everything the data is projected from.
pub struct NotchInputs<'a> {
    pub settings: &'a NotchSettings,
    pub usage: &'a UsageSummary,
    pub limits: &'a LimitsSummary,
    pub limits_enabled: bool,
    pub limit_providers: Option<&'a [String]>,
    pub show_used: bool,
    pub tray_content: &'a str,
    /// `trayCustomLayout`
    pub tray_custom_layout: &'a serde_json::Value,
    pub history: Option<HistoryDays<'a>>,
    /// The desktop reading (`desktopLiveRate`) for the panel.
    pub live_rate: PanelRate,
    /// The notch summary trackers' samples (`liveTokenRates`).
    pub summary_rates: crate::native::tray_layout::LiveRates,
    pub now_ms: i64,
    pub utc_offset_secs: i32,
    pub today_key: String,
    /// Live session evidence (`tm_collector::session_activity`).
    pub live: &'a LiveFactsMap,
    /// `sessionTitlesEnabled`
    pub titles_enabled: bool,
}

fn window_label(window: &LimitWindow) -> String {
    let label = window.label.trim();
    if !label.is_empty() {
        return label.to_string();
    }
    crate::i18n::t(match window.kind {
        WindowKind::Session => "home.limit.session",
        WindowKind::Daily => "home.limit.daily",
        WindowKind::Weekly => "home.limit.weekly",
        WindowKind::Billing => "home.limit.billing",
    })
    .to_string()
}

/// `limitWindows` + `orderedWindows`: metered windows, shortest cycle first.
fn ordered_windows(record: &LimitProvider) -> Vec<&LimitWindow> {
    let rank = |w: &LimitWindow| match w.kind {
        WindowKind::Session => 0,
        WindowKind::Daily => 1,
        WindowKind::Weekly => 2,
        WindowKind::Billing => 3,
    };
    let (mut lead, rest): (Vec<&LimitWindow>, Vec<&LimitWindow>) =
        record.windows.iter().filter(|w| w.show_meter || !w.reset_description.is_empty()).partition(|w| !w.additional);
    lead.sort_by_key(|w| rank(w));
    lead.into_iter().chain(rest).collect()
}

fn session_models(input: &NotchInputs) -> Vec<SessionModel> {
    let now_ms = input.now_ms;
    let mut options = ListOptions::new(Clock { now_ms, utc_offset_secs: input.utc_offset_secs }, SortOrder::Newest);
    options.live = input.live;
    options.titles_enabled = input.titles_enabled;
    tm_core::sessions::compact_rows(input.usage.period(PeriodKind::Month), &options)
        .into_iter()
        .map(|row| {
            let last = row.sort_time;
            SessionModel {
                key: row.status_row().key.clone(),
                cache_hit: row.usage.cache_hit_label(),
                age_short: if last > 0 { tm_core::sessions::age_short(last, now_ms) } else { String::new() },
                last_ms: last,
                tokens: row.value,
                state: row.activity_state,
                context: row.context,
                cache_minutes: row.prompt_cache.map(|c| c.2),
                members: row.members().iter().map(|m| (m.client.clone(), m.activity_state)).collect(),
                client: row.client,
                title: row.name,
                model: row.model_label,
            }
        })
        .collect()
}

/// `notchLimitItems` / `notchPanelItems`: the configured limit providers, or
/// every connected provider in the Limits order.
fn panel_providers(input: &NotchInputs) -> Vec<(String, Vec<String>)> {
    if let Some(items) = &input.settings.items {
        return items
            .iter()
            .filter(|i| i.get("type").and_then(|v| v.as_str()) == Some("limit"))
            .filter_map(|i| {
                let provider = i.get("provider")?.as_str()?.to_string();
                let hidden = i
                    .get("hiddenAccounts")
                    .and_then(|v| v.as_array())
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                Some((provider, hidden))
            })
            .collect();
    }
    if !input.limits_enabled {
        return Vec::new();
    }
    crate::edge_dock::cells::connected_providers(input.limits, input.limit_providers)
        .into_iter()
        .map(|p| (p.to_string(), Vec::new()))
        .collect()
}

fn limit_columns(input: &NotchInputs) -> (Vec<LimitColumn>, Vec<FuelItem>) {
    let mut columns = Vec::new();
    let mut fuel = Vec::new();
    for (provider, hidden) in panel_providers(input) {
        let records: Vec<&LimitProvider> = input
            .limits
            .providers
            .iter()
            .filter(|p| p.provider == provider && !hidden.contains(&p.account_key))
            .collect();
        let name = tm_core::limits::catalog::provider_label(&provider).to_string();
        // Fuel: the headline (first ok) account's first two readings.
        if let Some(head) = records.iter().find(|r| r.status == LimitStatus::Ok).or(records.first()) {
            let readings: Vec<Option<f64>> = ordered_windows(head)
                .into_iter()
                .take(2)
                .map(|w| tray_text::remaining_percent(w, head).map(f64::round))
                .collect();
            if !readings.is_empty() {
                fuel.push(FuelItem { provider: provider.clone(), readings });
            }
        }
        if records.is_empty() {
            columns.push(LimitColumn {
                key: provider.clone(),
                provider: provider.clone(),
                name,
                plan: String::new(),
                account: None,
                freshness: String::new(),
                stale: false,
                windows: Vec::new(),
                note: Some(crate::i18n::t("edgeDock.unavailable").to_string()),
            });
            continue;
        }
        let many = records.len() > 1;
        for (index, record) in records.iter().enumerate() {
            let usable = record.status == LimitStatus::Ok || record.stale;
            let windows: Vec<WindowModel> = if usable {
                ordered_windows(record)
                    .into_iter()
                    .map(|w| {
                        let remaining = tray_text::remaining_percent(w, record).map(f64::round);
                        let unlimited = w.detail.eq_ignore_ascii_case("unlimited");
                        WindowModel {
                            label: window_label(w),
                            remaining,
                            detail: if unlimited {
                                Some(crate::i18n::t("settings.thirdparty.unlimited").to_string())
                            } else if remaining.is_none() {
                                Some(w.detail.clone()).filter(|d| !d.is_empty())
                            } else {
                                None
                            },
                            reset: crate::views::limits::boundary_text(w, input.now_ms),
                        }
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let note = windows.is_empty().then(|| {
                crate::i18n::t(if record.stale { "settings.limits.status.stale" } else { "edgeDock.unavailable" })
                    .to_string()
            });
            columns.push(LimitColumn {
                key: format!(
                    "{provider}:{}",
                    if record.account_key.is_empty() { index.to_string() } else { record.account_key.clone() }
                ),
                provider: provider.clone(),
                name: name.clone(),
                plan: if usable { record.plan_label.trim().to_string() } else { String::new() },
                account: many.then(|| crate::views::limits::account_title(record, index)),
                freshness: if many {
                    if record.stale { "Stale".into() } else { String::new() }
                } else {
                    freshness(record, input.now_ms)
                },
                stale: record.stale,
                windows,
                note,
            });
        }
    }
    (columns, fuel)
}

/// `limitProviderFreshness(…).text`.
fn freshness(provider: &LimitProvider, now: i64) -> String {
    use crate::i18n::{t, t_with};
    let stale = t("settings.limits.status.stale");
    let Some(at) = provider.updated_at_ms() else {
        return if provider.stale { stale.to_string() } else { String::new() };
    };
    let diff = (now - at).max(0);
    let age = if diff < 45_000 {
        t("settings.age.justNow")
    } else {
        let minutes = (diff as f64 / 60_000.0).round() as i64;
        if minutes < 60 {
            t_with("settings.age.minutesAgo", &[("minutes", &minutes.to_string())])
        } else {
            let hours = (minutes as f64 / 60.0).round() as i64;
            if hours < 24 {
                t_with("settings.age.hoursAgo", &[("hours", &hours.to_string())])
            } else {
                t_with("settings.age.daysAgo", &[("days", &((hours as f64 / 24.0).round() as i64).to_string())])
            }
        }
    };
    if provider.stale {
        format!("{stale} · {age}")
    } else {
        t_with("settings.slots.deviceUpdated", &[("time", &age)]).to_string()
    }
}

fn tokens_text(value: f64) -> String {
    let (units, locale) = tm_core::compact::active();
    tm_core::compact::format_tokens(value, units, &locale)
}

/// `activitySummary`: running (and waiting) sessions with up to three marks.
fn activity_summary(sessions: &[SessionModel], session_only: bool) -> Option<Summary> {
    let (running, waiting, _) = session_live::activity_summary(sessions.iter().map(|s| (s.client.as_str(), s.state)));
    if running == 0 && waiting == 0 {
        return None;
    }
    // Waiting tools first, then running ones (`notchActivity`): the tools at
    // work, which may be a subagent's and not its main session's.
    let at_work = |state: ActivityState| {
        let rows = sessions.iter().filter(move |s| s.state == state);
        rows.flat_map(|s| &s.members).filter(move |m| m.1 == state).map(|m| m.0.to_lowercase())
    };
    let mut clients: Vec<String> = Vec::new();
    for id in at_work(ActivityState::Waiting).chain(at_work(ActivityState::Running)) {
        if !id.is_empty() && !clients.contains(&id) {
            clients.push(id);
        }
    }
    let mut items: Vec<SummaryItem> =
        clients.iter().take(3).map(|c| SummaryItem::Icon { provider: c.clone(), limit: false }).collect();
    items.push(SummaryItem::Activity { running, waiting, provider: clients.first().cloned().unwrap_or_default() });
    Some(Summary { items, session_only, automatic: Some("activity") })
}

/// `notchAlert`: the tightest critical quota.
fn alert_summary(input: &NotchInputs, columns: &[LimitColumn]) -> Option<Summary> {
    if !input.limits_enabled {
        return None;
    }
    let mut worst: Option<(&str, f64)> = None;
    for c in columns.iter().filter(|c| !c.stale) {
        let Some(r) = c.windows.iter().filter_map(|w| w.remaining).min_by(|a, b| a.total_cmp(b)) else { continue };
        if remaining_severity(Some(r)) != "critical" {
            continue;
        }
        if worst.is_none_or(|(_, w)| r < w) {
            worst = Some((&c.provider, r));
        }
    }
    let (provider, remaining) = worst?;
    let value = (if input.show_used { 100.0 - remaining } else { remaining }).round();
    Some(Summary {
        items: vec![
            SummaryItem::Icon { provider: provider.to_string(), limit: true },
            SummaryItem::Text {
                text: format!("{value}%"),
                unit: Some(if input.show_used { "used" } else { "left" }),
                alert: input.settings.warn_colors,
                available: true,
                measure: Some(Measure { value, kind: "percent" }),
                font_style: "normal",
            },
        ],
        session_only: false,
        automatic: Some("alert"),
    })
}

/// `automaticIdleLayout`: the app mark and today's tokens.
fn idle_summary(usage: &UsageSummary) -> Summary {
    Summary {
        items: vec![
            SummaryItem::Icon { provider: "app".into(), limit: false },
            SummaryItem::Text {
                text: tokens_text(usage.period(PeriodKind::Today).totals.tokens as f64),
                unit: None,
                alert: false,
                available: true,
                measure: Some(Measure { value: usage.period(PeriodKind::Today).totals.tokens as f64, kind: "tokens" }),
                font_style: "normal",
            },
        ],
        session_only: false,
        automatic: None,
    }
}

/// `summaryLayout` for the tray presets: the tray's own reading, beside the
/// mark the tray shows, or the tray's quota bars.
fn tray_summary(input: &NotchInputs) -> Summary {
    let mode = input.tray_content;
    let stats = tray_text::TrayStats {
        today: &input.usage.today,
        month: &input.usage.month,
        all_time: &input.usage.all_time,
        providers: &input.limits.providers,
    };
    let options = tray_text::TrayTextOptions {
        limit_providers: input.limit_providers.map(<[String]>::to_vec),
        show_limit_used: input.show_used,
    };
    if tray_text::is_bars_mode(mode) {
        let selection = match mode {
            "barsSession" => {
                tray_text::pick_by_kind_priority(stats.providers, &[WindowKind::Session, WindowKind::Weekly])
            }
            "barsWeekly" => {
                tray_text::pick_worst_limit_provider(stats.providers, Some(WindowKind::Weekly)).map(|(s, _)| s)
            }
            _ => tray_text::pick_worst_limit_provider(stats.providers, None).map(|(s, _)| s),
        };
        if let Some(s) = selection {
            let fill = |p: Option<f64>| {
                let p = p.unwrap_or(0.0);
                if input.show_used { 100.0 - p } else { p }
            };
            let mut rows = vec![fill(s.primary_percent)];
            if s.secondary_percent.is_some() {
                rows.push(fill(s.secondary_percent));
            }
            return Summary {
                items: vec![SummaryItem::Bars { icon: Some(s.provider.provider.clone()), rows }],
                session_only: false,
                automatic: None,
            };
        }
    }
    let text = tray_text::format_tray_text(&stats, mode, &options);
    let icon = match mode {
        "icon" | "liveTokenRate" => "app".to_string(),
        _ => tray_text::pick_usage_provider_id(&stats, mode).unwrap_or_else(|| "app".into()),
    };
    let mut items = vec![SummaryItem::Icon { provider: icon, limit: false }];
    if !text.is_empty() {
        // `numericMeasure`: the token presets carry their period's total.
        let tokens = match mode {
            "tokens" => Some(input.usage.today.totals.tokens),
            "tokensMonth" => Some(input.usage.month.totals.tokens),
            "tokensAll" => Some(input.usage.all_time.totals.tokens),
            _ => None,
        };
        let measure = tokens.map(|v| Measure { value: v as f64, kind: "tray" });
        items.push(SummaryItem::Text {
            text,
            unit: None,
            alert: false,
            available: true,
            measure,
            font_style: "normal",
        });
    } else if mode != "icon" {
        items.push(SummaryItem::Text {
            text: tokens_text(input.usage.today.totals.tokens as f64),
            unit: None,
            alert: false,
            available: true,
            measure: Some(Measure { value: input.usage.today.totals.tokens as f64, kind: "tokens" }),
            font_style: "normal",
        });
    }
    Summary { items, session_only: false, automatic: None }
}

fn static_font_style(style: &str) -> &'static str {
    match style {
        "condensed" => "condensed",
        "menubar" => "menubar",
        "compactMono" => "compactMono",
        _ => "normal",
    }
}

/// The live-rate items the summary requests (`notchDataFor`'s `rateItems`):
/// only an explicit tray or custom layout can.
pub fn summary_rate_items(
    settings: &NotchSettings,
    tray_content: &str,
    tray_custom_layout: &serde_json::Value,
) -> Vec<serde_json::Value> {
    use crate::native::tray_layout as tl;
    if !settings.summary_enabled {
        return Vec::new();
    }
    match settings.summary_mode.as_str() {
        "custom" => tl::live_token_rate_items(Some(&settings.custom_layout)),
        "tray" if tray_content == "custom" => tl::live_token_rate_items(Some(tray_custom_layout)),
        "tray" if tray_content == "liveTokenRate" => tl::live_token_rate_items(Some(&tl::live_token_rate_layout())),
        _ => Vec::new(),
    }
}

/// `resolveTrayLayout(layout, stats)` → summary items (custom layouts).
fn custom_summary(input: &NotchInputs, layout: &serde_json::Value) -> Option<Summary> {
    use crate::native::tray_layout::{self as tl, Resolved};
    let stats = tl::LayoutStats {
        today: &input.usage.today,
        month: &input.usage.month,
        all_time: &input.usage.all_time,
        providers: &input.limits.providers,
    };
    let has_mark = |id: &str| crate::native::tray_image::has_mark(id);
    let mut keys = std::collections::BTreeMap::new();
    if let Some(key) = tl::active_codex_key(&input.limits.providers, &input.limits.providers) {
        keys.insert("codex".to_string(), key);
    }
    let options = tl::ResolveOptions {
        now_ms: input.now_ms,
        active_account_keys: keys,
        has_mark: &has_mark,
        live_rates: input.summary_rates,
        recent_provider: tl::pick_recent_usage_provider(
            &[&input.usage.today, &input.usage.month, &input.usage.all_time],
            &crate::native::native_sessions::latest(),
        ),
    };
    let has_limits = |p: &str| input.limits.providers.iter().any(|r| r.provider == p);
    let items: Vec<SummaryItem> = tl::resolve_layout(Some(layout), &stats, &options)
        .into_iter()
        .map(|item| {
            // `output.iconProvider` for bars / stacks (`?` without one).
            let mark = item.provider().map(|p| if p.is_empty() { "?".to_string() } else { p });
            match item {
                Resolved::Icon { provider } => {
                    let limit = provider != "app" && has_limits(&provider);
                    SummaryItem::Icon { provider, limit }
                }
                Resolved::Bars { rows, .. } => {
                    SummaryItem::Bars { icon: mark, rows: rows.iter().map(|r| r.percent.unwrap_or(0.0)).collect() }
                }
                Resolved::Stack { font_style, alignment, rows, .. } => SummaryItem::Stack {
                    icon: mark,
                    font_style: static_font_style(&font_style),
                    left: alignment == "left",
                    rows: rows.into_iter().map(|r| (r.text, r.available)).collect(),
                },
                Resolved::Spacer { variant, size } => SummaryItem::Spacer {
                    dot: variant == "dot",
                    size: match size.as_str() {
                        "narrow" => "narrow",
                        "wide" => "wide",
                        _ => "regular",
                    },
                },
                Resolved::Text { font_style, text, available, .. } => SummaryItem::Text {
                    text,
                    unit: None,
                    alert: false,
                    available,
                    measure: None,
                    font_style: static_font_style(&font_style),
                },
            }
        })
        .collect();
    (!items.is_empty())
        .then_some(Summary { items, session_only: false, automatic: None })
        .or_else(|| Some(idle_summary(input.usage)))
}

/// `buildNotchData`
pub fn build_notch_data(input: &NotchInputs) -> NotchData {
    let sessions = session_models(input);
    let (columns, fuel) = limit_columns(input);
    let today = PeriodModel::from_period(input.usage.period(PeriodKind::Today));
    let month = PeriodModel::from_period(input.usage.period(PeriodKind::Month));
    let week = notch_week(&input.today_key, Some(&today), input.history.as_ref());
    let s = input.settings;
    let summary = if !s.summary_enabled {
        None
    } else {
        match s.summary_mode.as_str() {
            "sessions" => activity_summary(&sessions, true),
            "auto" => activity_summary(&sessions, false)
                .or_else(|| alert_summary(input, &columns))
                .or_else(|| Some(idle_summary(input.usage))),
            // `summaryLayout`: the tray's own custom layout in tray mode.
            "tray" if input.tray_content == "custom" => custom_summary(input, input.tray_custom_layout),
            // `summaryLayout`: the app icon and the live token rate.
            "tray" if input.tray_content == "liveTokenRate" => {
                custom_summary(input, &crate::native::tray_layout::live_token_rate_layout())
            }
            "tray" => Some(tray_summary(input)),
            // An explicitly empty custom layout reuses the idle shell.
            _ => custom_summary(input, &s.custom_layout),
        }
    };
    NotchData {
        summary,
        panel: Panel { today, month, week, sessions, columns, fuel, live_rate: input.live_rate, pages: s.pages() },
    }
}

/// `Intl.DateTimeFormat(locale, { weekday: 'narrow' })` for a `YYYY-MM-DD`.
pub fn weekday_narrow(date: &str) -> String {
    let Ok(d) = chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d") else { return String::new() };
    let index = chrono::Datelike::weekday(&d).num_days_from_monday() as usize;
    let lang = crate::i18n::resolved_language();
    let names: [&str; 7] = if lang.starts_with("zh") {
        ["一", "二", "三", "四", "五", "六", "日"]
    } else if lang.starts_with("ja") {
        ["月", "火", "水", "木", "金", "土", "日"]
    } else if lang.starts_with("ko") {
        ["월", "화", "수", "목", "금", "토", "일"]
    } else {
        ["M", "T", "W", "T", "F", "S", "S"]
    };
    names[index].to_string()
}

/// `Intl.DateTimeFormat(locale, { month: 'long' })` for a month 1–12.
pub fn month_long(month: u32) -> String {
    let lang = crate::i18n::resolved_language();
    if lang.starts_with("zh") || lang.starts_with("ja") {
        return format!("{month}月");
    }
    if lang.starts_with("ko") {
        return format!("{month}월");
    }
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    EN.get(month.saturating_sub(1) as usize).copied().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> SummaryItem {
        SummaryItem::Text {
            text: t.into(),
            unit: None,
            alert: false,
            available: true,
            measure: None,
            font_style: "normal",
        }
    }
    fn icon(p: &str) -> SummaryItem {
        SummaryItem::Icon { provider: p.into(), limit: false }
    }

    // notch/data.js: a custom layout resolves into summary items; spacers
    // never sit against the camera.
    #[::core::prelude::v1::test]
    fn custom_summary_resolves_the_layout() {
        use crate::native::tray_layout::create_item;
        let usage = UsageSummary::default();
        let limits = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let settings = NotchSettings {
            summary_mode: "custom".into(),
            custom_layout: serde_json::json!({ "version": 3, "items": [
                create_item("appIcon", "a"), create_item("separatorDot", "d"), create_item("doublePercent", "p"),
                create_item("singleBar", "b"), create_item("customText", "t"),
            ]}),
            ..NotchSettings::default()
        };
        let live = LiveFactsMap::new();
        let tray_layout = serde_json::Value::Null;
        let input = NotchInputs {
            settings: &settings,
            usage: &usage,
            limits: &limits,
            limits_enabled: true,
            limit_providers: None,
            show_used: false,
            tray_content: "tokens",
            tray_custom_layout: &tray_layout,
            history: None,
            live_rate: PanelRate::default(),
            summary_rates: Default::default(),
            now_ms: 1_700_000_000_000,
            utc_offset_secs: 0,
            today_key: "2023-11-14".into(),
            live: &live,
            titles_enabled: true,
        };
        let summary = build_notch_data(&input).summary.expect("summary");
        assert!(matches!(&summary.items[0], SummaryItem::Icon { provider, .. } if provider == "app"));
        assert_eq!(summary.items[1], SummaryItem::Spacer { dot: true, size: "regular" });
        let SummaryItem::Stack { icon, left, rows, .. } = &summary.items[2] else { panic!("stack") };
        assert!(icon.is_some() && !left && rows.len() == 2 && rows[0].0.ends_with('%'));
        assert!(matches!(&summary.items[3], SummaryItem::Bars { icon: Some(_), rows } if rows.len() == 1));
        assert!(matches!(&summary.items[4], SummaryItem::Text { text, .. } if text == "Text"));
        // Distributed after the first reading (the stack).
        let alloc = allocate_summary(&summary.items, true);
        assert_eq!((alloc.left.clone(), alloc.right.clone()), (vec![0, 1, 2], vec![3, 4]));
        // A spacer that would sit against the camera is dropped.
        let spaced = vec![
            SummaryItem::Icon { provider: "app".into(), limit: false },
            text("1"),
            SummaryItem::Spacer { dot: false, size: "regular" },
            text("2"),
        ];
        let alloc = allocate_summary(&spaced, true);
        assert_eq!((alloc.left, alloc.right), (vec![0, 1], vec![3]));
    }

    #[::core::prelude::v1::test]
    fn panel_height_is_fixed() {
        assert_eq!(panel_content_height(true, 1.0), 200.0);
        assert_eq!(panel_content_height(false, 1.0), 234.0);
        assert_eq!(panel_content_height(false, 1.25), 293.0);
    }

    // notchPanel.test.js: breakdown retains other rows that reconcile to the total.
    #[::core::prelude::v1::test]
    fn breakdown_folds_overflow_into_other() {
        let rows: Vec<(String, u64)> = [("a", 50), ("b", 30), ("c", 10), ("d", 6), ("e", 4), ("z", 0)]
            .iter()
            .map(|(k, v)| (k.to_string(), *v))
            .collect();
        let out = breakdown_rows(&rows, BREAKDOWN_ROWS);
        assert_eq!(out.len(), 4);
        assert_eq!(out[3], (None, 10));
        assert_eq!(out.iter().map(|r| r.1).sum::<u64>(), 100);
        assert_eq!(breakdown_rows(&rows[..4], 4).len(), 4);
    }

    #[::core::prelude::v1::test]
    fn allocation_keeps_marks_left_and_splits_readings_at_the_camera() {
        let items = vec![icon("claude"), text("1"), text("2"), text("3")];
        let a = allocate_summary(&items, true);
        assert_eq!((a.left, a.right, a.primary, a.optional_right), (vec![0, 1], vec![2, 3], Some(1), true));
        let a = allocate_summary(&items, false);
        assert_eq!((a.left, a.right, a.primary), (vec![0], vec![1, 2, 3], None));
        let a = allocate_summary(&[icon("a"), icon("b")], true);
        assert_eq!((a.left.len(), a.right.len()), (2, 0));
    }

    #[::core::prelude::v1::test]
    fn fitting_reserves_the_primary_then_follows_order() {
        let item = |w: f64| FitItem { width: w, minimum: w.min(10.0), spacer: false };
        let fitted = fit_summary_items(&[item(20.0), item(30.0), item(40.0)], 60.0, 6.0, 8.0, Some(1), false);
        assert_eq!(fitted.visible, vec![0, 1]);
        assert!(!fitted.overflow);
        let fitted = fit_summary_items(&[item(20.0), item(30.0), item(40.0)], 40.0, 6.0, 8.0, None, false);
        assert_eq!(fitted.visible, vec![0]);
        assert!(fitted.overflow);
        let fitted = fit_summary_items(&[item(50.0)], 20.0, 6.0, 8.0, None, false);
        assert_eq!((fitted.visible.clone(), fitted.widths[0]), (vec![0], 20.0));
    }

    // notchPanel.test.js: week uses local dates and History; today follows the live period.
    #[::core::prelude::v1::test]
    fn week_reads_history_by_date_and_today_live() {
        let day = |date: &str, tokens: u64| tm_core::history::Day {
            date: date.into(),
            tokens,
            cost: tokens as f64 / 100.0,
            ..Default::default()
        };
        let history = vec![day("2026-12-16", 10), day("2026-12-20", 30), day("2026-12-22", 999), day("2026-12-23", 7)];
        let today = PeriodModel { available: true, tokens: 50, ..Default::default() };
        let h = HistoryDays { days: &history, complete: false };
        let week = notch_week("2026-12-22", Some(&today), Some(&h));
        assert_eq!(week.days.len(), 7);
        assert_eq!(week.days[0].date, "2026-12-16");
        assert_eq!(week.days[0].tokens, Some(10));
        assert_eq!(week.days[1].tokens, None);
        assert_eq!(week.days[4].tokens, Some(30));
        assert_eq!(week.days[6].tokens, Some(50));
        assert!(week.days[6].today && week.available && !week.complete);
        let complete = HistoryDays { days: &history, complete: true };
        assert_eq!(notch_week("2026-12-22", Some(&today), Some(&complete)).days[1].tokens, Some(0));
        assert!(!notch_week("2026-12-22", Some(&today), None).available);
    }

    /// The panel lists main sessions: their subagents are part of them.
    #[::core::prelude::v1::test]
    fn subagents_belong_to_their_main_session() {
        use tm_core::session_live::LiveFacts;
        use tm_core::usage::{Session, Totals};
        const NOW: i64 = 1_700_000_000_000;
        const HOUR: i64 = 3_600_000;
        let session = |client: &str, id: &str, parent: &str, tokens: u64, ago: i64| {
            let totals = Totals { tokens, cache_read: tokens / 2, ..Default::default() };
            Session {
                client: client.into(),
                session_id: id.into(),
                title: format!("Title of {id}"),
                last_active_ms: Some(NOW - ago),
                models: BTreeMap::from([("model-a".to_string(), totals.clone())]),
                totals,
                meta: tm_core::sessions::SessionMeta { parent_session_id: parent.into(), ..Default::default() },
                ..Default::default()
            }
        };
        let mut other_tool = session("claude", "helper", "chat", 5, 2 * HOUR);
        other_tool.meta.parent_client = "opencode".into();
        let mut review = session("codex", "review", "", 3, 4 * HOUR);
        review.meta.session_kind = "background-review".into();
        let review_2 =
            Session { session_id: "review-2".into(), last_active_ms: Some(NOW - 5 * HOUR), ..review.clone() };
        let mut usage = UsageSummary::default();
        for s in [
            session("claude", "main", "", 100, HOUR),
            session("claude", "agent-1", "main", 20, 60_000),
            session("claude", "agent-2", "main", 10, 2 * HOUR),
            session("opencode", "chat", "", 50, 2 * HOUR),
            other_tool,
            session("codex", "alone", "not-this-month", 7, 3 * HOUR),
            review,
            review_2,
        ] {
            usage.month.sessions.insert(format!("{}:{}", s.client, s.session_id), s);
        }
        let live = LiveFactsMap::from([(
            "claude:agent-1".to_string(),
            LiveFacts { context_tokens: 50, context_window: 100, ..Default::default() },
        )]);
        let ended = LiveFactsMap::from([(
            "opencode:chat".to_string(),
            LiveFacts { turn_ended: Some(true), ..Default::default() },
        )]);
        let limits = LimitsSummary::default();
        let settings = NotchSettings::default();
        let tray_layout = serde_json::Value::Null;
        let mut input = NotchInputs {
            settings: &settings,
            usage: &usage,
            limits: &limits,
            limits_enabled: false,
            limit_providers: None,
            show_used: false,
            tray_content: "tokens",
            tray_custom_layout: &tray_layout,
            history: None,
            live_rate: PanelRate::default(),
            summary_rates: Default::default(),
            now_ms: NOW,
            utc_offset_secs: 0,
            today_key: "2023-11-14".into(),
            live: &live,
            titles_enabled: true,
        };
        let rows = session_models(&input);
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        // A subagent stands alone without its main session; reviews are not
        // folded here.
        assert_eq!(keys, ["claude:main", "opencode:chat", "codex:alone", "codex:review", "codex:review-2"]);
        let main = &rows[0];
        assert_eq!((main.tokens, main.last_ms, main.title.as_str()), (130, NOW - 60_000, "Title of main"));
        assert_eq!((main.age_short.as_str(), main.cache_hit.as_str()), ("1m", "50%"));
        assert!(main.running(), "its subagent runs");
        assert_eq!(main.context, None, "the subagent's window is not the main session's");
        let summary = activity_summary(&rows, true).unwrap();
        assert_eq!(
            summary.items,
            [icon("claude"), SummaryItem::Activity { running: 1, waiting: 0, provider: "claude".into() }]
        );

        // The mark is the tool at work, the subagent's.
        input.now_ms = NOW - 2 * HOUR + 60_000;
        input.live = &ended;
        let rows = session_models(&input);
        let chat = rows.iter().find(|r| r.key == "opencode:chat").unwrap();
        assert!(chat.running());
        assert_eq!(activity_summary(std::slice::from_ref(chat), true).unwrap().items[0], icon("claude"));

        // Hidden titles: no project here, so the start of the id.
        input.titles_enabled = false;
        let rows = session_models(&input);
        assert!(rows.iter().all(|r| !r.title.contains("Title")));
        assert_eq!(rows.iter().find(|r| r.key == "codex:alone").unwrap().title, "alone");
    }

    // notchPanel.test.js: sessions-only stays quiet without live work.
    #[::core::prelude::v1::test]
    fn sessions_summary_is_quiet_without_running_work() {
        let row = |client: &str, running: bool| SessionModel {
            state: if running { ActivityState::Running } else { ActivityState::Idle },
            context: None,
            cache_minutes: None,
            key: client.into(),
            client: client.into(),
            title: String::new(),
            model: String::new(),
            cache_hit: String::new(),
            age_short: String::new(),
            last_ms: 0,
            tokens: 1,
            members: vec![(client.into(), if running { ActivityState::Running } else { ActivityState::Idle })],
        };
        assert!(activity_summary(&[row("codex", false)], true).is_none());
        let s = activity_summary(&[row("codex", true), row("claude", true), row("codex", true)], true).unwrap();
        assert!(s.session_only);
        assert_eq!(s.items.len(), 3);
        assert_eq!(s.items[2], SummaryItem::Activity { running: 3, waiting: 0, provider: "codex".into() });
        // notchSessionSummary.test.js: a waiting tool leads and is counted.
        let mut waiting = row("claude", false);
        waiting.state = ActivityState::Waiting;
        waiting.members[0].1 = ActivityState::Waiting;
        let s = activity_summary(&[row("codex", true), waiting.clone()], true).unwrap();
        assert_eq!(s.items[0], icon("claude"));
        assert_eq!(s.items[2], SummaryItem::Activity { running: 1, waiting: 1, provider: "claude".into() });
        let only = activity_summary(&[waiting], false).unwrap();
        assert_eq!(
            only.items.last(),
            Some(&SummaryItem::Activity { running: 0, waiting: 1, provider: "claude".into() })
        );
    }
}
