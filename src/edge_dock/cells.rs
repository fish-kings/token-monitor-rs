//! The dock's cells (upstream `edgeDockCells` in `main.js` +
//! `renderer/edgeDock/presentation.js`): one cell per configured item
//! (`edgeDockItems`, or the first three connected limit providers in the
//! Limits order when automatic), each carrying its rail headline and the rows
//! its card lists.

use serde_json::Value;
use tm_core::limits::model::{LimitProvider, LimitWindow, LimitsSummary, WindowKind};
use tm_core::sessions::{Clock, ListOptions, SessionRow, SortOrder};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary};

use super::geometry::CellKind;
use super::settings::DEFAULT_LIMIT_COUNT;
use crate::i18n::{t, t_with};

/// `sessionLive.RUNNING_WINDOW_MS`
pub const RUNNING_WINDOW_MS: i64 = 10 * 60 * 1000;
/// `RECENT_SESSION_COUNT` / `SESSIONS_RECENT_COUNT`
const RECENT_SESSION_COUNT: usize = 3;
const SESSIONS_RECENT_COUNT: usize = 6;
/// `CELL_MARK_LIMIT`
pub const CELL_MARK_LIMIT: usize = 3;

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
    /// `data-limit-history`: the row's history key, when it has a reading.
    pub history_key: Option<String>,
    pub name: String,
    pub plan: String,
    pub windows: Vec<CardWindow>,
    /// M8c (`dock.js:688–705`): the plan label's subscription card rows.
    pub subscription: Vec<crate::views::limits::nodes::Entry>,
}

/// One session row on a card (`.edge-dock-session`): a main session with its
/// subagents.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionLine {
    pub client: String,
    pub title: String,
    /// `models · age`
    pub meta: String,
    pub tokens: String,
    pub running: bool,
    /// The tools at work in it, which may be a subagent's.
    pub running_clients: Vec<String>,
}

/// What a card shows below its head.
#[derive(Debug, Clone, PartialEq)]
pub enum CardBody {
    /// Accounts, then the provider's sessions and usage tiles.
    Provider,
    /// A usage period: total, cost and the per-tool rows.
    Usage { total: String, cost: String, rows: Vec<(String, String)> },
    /// The sessions timeline.
    Sessions,
    /// Live rate: `liveRateCard.describe()` plus the five-minute history.
    LiveRate { details: crate::live_rate::Details, history: Vec<crate::live_rate::tracker::HistoryPoint> },
    /// Cache hit: rate, hit and miss.
    CacheHit { rate: String, detail: String },
}

#[derive(Debug, Clone, PartialEq)]
pub struct DockCell {
    /// `limit:<provider>` / `stat:<metric>`.
    pub id: String,
    pub kind: CellKind,
    /// Provider id for limit cells; the metric for stat cells.
    pub provider: String,
    /// Card title (provider label or `statLabel`).
    pub label: String,
    /// Rail caption for stat cells (`statShortLabel`).
    pub short: String,
    /// The rail figure: `61%`, `--`, `185.7M`.
    pub value: String,
    /// Stat cost line, or the sessions cell's rate line.
    pub sub: String,
    /// The sessions cell's rate unit (`.edge-dock-cell-rate-unit`); empty
    /// for every other line.
    pub sub_unit: String,
    /// The sessions cell's rate line is idle (`.edge-dock-cell-rate.is-idle`).
    pub sub_idle: bool,
    /// Ring fill (remaining share, 0–100), limit cells only.
    pub remaining: Option<f64>,
    /// `remainingSeverity`: `ok`, `low`, `critical`, `unknown`.
    pub severity: &'static str,
    /// Stale / error ring, or an idle stat readout.
    pub dim: bool,
    pub accounts: Vec<CardAccount>,
    /// Usage tiles: (period label, tokens, cost).
    pub usage: Vec<(String, String, String)>,
    pub sessions: Vec<SessionLine>,
    /// Running sessions (the inner spinner / the sessions count).
    pub running: usize,
    /// Tools with work in flight, for the sessions cell's marks.
    pub running_clients: Vec<String>,
    pub body: CardBody,
}

impl DockCell {
    /// The card's natural height in page units (`edgeDock:bubbleSize`).
    pub fn card_height(&self) -> f64 {
        let head = 12.0 + 20.0 + 10.0;
        let sessions = if self.sessions.is_empty() { 0.0 } else { 24.0 + self.sessions.len() as f64 * 40.0 + 10.0 };
        let body = match &self.body {
            CardBody::Provider => {
                let accounts: f64 = self.accounts.iter().map(|a| 26.0 + a.windows.len() as f64 * 50.0 + 10.0).sum();
                let usage = if self.usage.is_empty() { 0.0 } else { 82.0 };
                accounts.max(if self.accounts.is_empty() { 30.0 } else { 0.0 }) + sessions + usage
            }
            CardBody::Usage { rows, .. } => 56.0 + rows.len() as f64 * 22.0 + 10.0,
            CardBody::Sessions => sessions.max(40.0),
            // Header, overview + chart, then one row per device/model.
            CardBody::LiveRate { details, .. } => 104.0 + details.entries.len() as f64 * 22.0,
            CardBody::CacheHit { .. } => 84.0,
        };
        head + body + 10.0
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

/// Everything the cells are projected from.
pub struct CellInputs<'a> {
    pub items: Option<&'a [Value]>,
    pub limits: &'a LimitsSummary,
    pub usage: &'a UsageSummary,
    /// `limitProviders` (enabled set, in order; `None` = every provider).
    pub limit_providers: Option<&'a [String]>,
    pub show_used: bool,
    pub now_ms: i64,
    pub utc_offset_secs: i32,
    /// The desktop live-rate sample (`desktopLiveRate.sample`).
    pub live_rate: Option<&'a crate::live_rate::tracker::Sample>,
    /// `tokenRateMode === 'burn'` (TPM).
    pub rate_burn: bool,
    /// `desktopLiveRate.history`
    pub rate_history: &'a [crate::live_rate::tracker::HistoryPoint],
    /// M8c: the widget's subscription records, for the plan hover card.
    pub subscriptions: Option<&'a crate::subscriptions::limits_card::SubscriptionCards>,
    /// `sessionTitlesEnabled`
    pub titles_enabled: bool,
}

impl CellInputs<'_> {
    fn tokens(&self, value: f64) -> String {
        let (units, locale) = tm_core::compact::active();
        tm_core::compact::format_tokens(value, units, &locale)
    }

    fn money(&self, usd: f64) -> String {
        tm_core::currency::format_active(usd)
    }

    fn period(&self, metric: &str) -> Option<&Period> {
        let kind = match metric {
            "today" => PeriodKind::Today,
            "month" => PeriodKind::Month,
            "allTime" => PeriodKind::AllTime,
            "yesterday" => PeriodKind::Yesterday,
            "week" => PeriodKind::Week,
            "last7" => PeriodKind::Last7,
            "last30" => PeriodKind::Last30,
            _ => return None,
        };
        // Fixed ranges stay unknown until the collector (or History) has them.
        match kind {
            PeriodKind::Today | PeriodKind::Month | PeriodKind::AllTime => Some(self.usage.period(kind)),
            k => self.usage.ranges.get(&k),
        }
    }

    /// `formatRate`
    fn rate(&self, value: f64) -> String {
        let v = value.max(0.0);
        if v > 0.0 && v < 0.1 {
            "<0.1".into()
        } else if v > 0.0 && v < 1.0 {
            format!("{:.1}", v)
        } else {
            self.tokens(v.round())
        }
    }

    /// Every main session, newest first, with its running state (month detail).
    fn session_rows(&self) -> Vec<SessionLine> {
        let clock = Clock { now_ms: self.now_ms, utc_offset_secs: self.utc_offset_secs };
        let mut options = ListOptions::new(clock, SortOrder::Newest);
        options.titles_enabled = self.titles_enabled;
        let rows = tm_core::sessions::compact_rows(self.usage.period(PeriodKind::Month), &options);
        rows.into_iter().map(|row| self.session_line(row)).collect()
    }

    fn session_line(&self, row: SessionRow) -> SessionLine {
        let last = row.sort_time;
        let recent = |m: &&SessionRow| !m.archived && m.sort_time > 0 && self.now_ms - m.sort_time <= RUNNING_WINDOW_MS;
        let running_clients: Vec<String> = row.members().iter().filter(recent).map(|m| m.client.clone()).collect();
        let age = if last > 0 { tm_core::sessions::age_short(last, self.now_ms) } else { String::new() };
        let meta = [row.model_label, age].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>();
        SessionLine {
            client: row.client,
            title: row.name,
            meta: meta.join(" · "),
            tokens: self.tokens(row.value as f64),
            running: !running_clients.is_empty(),
            running_clients,
        }
    }
}

/// Running first, then the newest quiet rows up to `cap` (`recentSessionsFor`).
fn recent(rows: Vec<SessionLine>, cap: usize, running_only: bool) -> Vec<SessionLine> {
    let (running, quiet): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.running);
    if running_only {
        return running;
    }
    let room = cap.saturating_sub(running.len());
    running.into_iter().chain(quiet.into_iter().take(room)).collect()
}

fn running_clients(rows: &[SessionLine]) -> Vec<String> {
    let mut clients: Vec<String> = Vec::new();
    for client in rows.iter().flat_map(|r| &r.running_clients) {
        if !clients.contains(client) {
            clients.push(client.clone());
        }
    }
    clients
}

/// `periodUsageFor`: a provider's own clients in one period.
fn provider_usage(period: &Period, provider: &str) -> Option<(u64, f64)> {
    let mut seen = false;
    let (mut tokens, mut cost) = (0, 0.0);
    for (client, totals) in &period.clients {
        if tm_core::limits::catalog::provider_for_client(client) == Some(provider) {
            seen = true;
            tokens += totals.tokens;
            cost += totals.cost_usd;
        }
    }
    seen.then_some((tokens, cost))
}

fn limit_cell(item: &Value, input: &CellInputs, sessions: &[SessionLine]) -> DockCell {
    let provider = item.get("provider").and_then(Value::as_str).unwrap_or("");
    let hidden: Vec<&str> =
        item.get("hiddenAccounts").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
    let entries: Vec<&LimitProvider> = input
        .limits
        .providers
        .iter()
        .filter(|p| p.provider == provider && !hidden.contains(&p.account_key.as_str()))
        .collect();
    // Codex follows the first (local) account unless asked for the lowest;
    // a third-party `specific` item follows its chosen account; every other
    // provider headlines its tightest visible account.
    let mode = item.get("accountMode").and_then(Value::as_str);
    let active_only = provider == "codex" && mode != Some("lowest");
    let specific = (provider == "thirdparty" && mode == Some("specific"))
        .then(|| item.get("accountKey").and_then(Value::as_str).unwrap_or(""));
    let headline_entries: Vec<&LimitProvider> = match specific {
        Some(key) => entries.iter().copied().filter(|p| p.account_key == key).collect(),
        None if active_only => entries[..entries.len().min(1)].to_vec(),
        None => entries.clone(),
    };
    // `accountSummary`: a pinned window (`windowKey`) headlines that window
    // alone; an Antigravity group pin keeps the group's windows.
    let pinned = item.get("windowKey").and_then(Value::as_str).unwrap_or("");
    let group = if provider == "antigravity" && !super::composer::antigravity_key_group(pinned).is_empty() {
        pinned
    } else {
        ""
    };
    let remaining = headline_entries
        .iter()
        .flat_map(|p| -> Vec<&LimitWindow> {
            if !group.is_empty() {
                p.windows.iter().filter(|w| super::composer::antigravity_group_key(w) == group).collect()
            } else if !pinned.is_empty() {
                let ok = p.status == tm_core::limits::model::LimitStatus::Ok && !p.stale;
                super::composer::selected_window(p, pinned, true).filter(|_| ok).into_iter().collect()
            } else {
                p.windows.iter().collect()
            }
        })
        .filter_map(window_remaining)
        .min_by(|a, b| a.total_cmp(b));
    let shown = remaining.map(|r| if input.show_used { 100.0 - r } else { r });
    let now = input.now_ms;
    let accounts = entries
        .iter()
        .enumerate()
        .map(|(i, p)| CardAccount {
            history_key: crate::views::limits::history::has_history(p).then(|| tm_limits::history::history_row_key(p)),
            name: crate::views::limits::account_title(p, i),
            plan: crate::views::limits::provider_plan(p),
            // `subscriptionCardForRow`: a lone account stands for the
            // provider and carries its rollup.
            subscription: input
                .subscriptions
                .filter(|_| !crate::views::limits::provider_plan(p).is_empty())
                .map(|c| c.for_row(p, entries.len() == 1))
                .unwrap_or_default(),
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
    let own: Vec<SessionLine> = sessions
        .iter()
        .filter(|s| tm_core::limits::catalog::provider_for_client(&s.client) == Some(provider))
        .cloned()
        .collect();
    let running = own.iter().filter(|s| s.running).count();
    let show_sessions = item.get("showSessions") != Some(&Value::Bool(false));
    let show_usage = item.get("showUsage") != Some(&Value::Bool(false));
    let usage = if show_usage {
        [(PeriodKind::Today, "edgeDock.period.today"), (PeriodKind::Month, "edgeDock.period.month")]
            .into_iter()
            .filter_map(|(kind, key)| {
                let (tokens, cost) = provider_usage(input.usage.period(kind), provider)?;
                Some((t(key).to_string(), input.tokens(tokens as f64), input.money(cost)))
            })
            .collect()
    } else {
        Vec::new()
    };
    DockCell {
        id: format!("limit:{provider}"),
        kind: CellKind::Provider,
        provider: provider.to_string(),
        label: tm_core::limits::catalog::provider_label(provider).to_string(),
        short: String::new(),
        value: shown.map_or("--".into(), |s| format!("{}%", s.round() as i64)),
        sub: String::new(),
        sub_unit: String::new(),
        sub_idle: false,
        remaining,
        severity: remaining_severity(remaining),
        dim: !entries.is_empty() && entries.iter().all(|p| p.stale),
        accounts,
        usage,
        sessions: if show_sessions { recent(own, RECENT_SESSION_COUNT, false) } else { Vec::new() },
        running,
        running_clients: Vec::new(),
        body: CardBody::Provider,
    }
}

fn stat_cell(item: &Value, input: &CellInputs, sessions: &[SessionLine]) -> DockCell {
    let metric = item.get("metric").and_then(Value::as_str).unwrap_or("");
    let mut cell = DockCell {
        id: format!("stat:{metric}"),
        kind: CellKind::Stat,
        provider: metric.to_string(),
        label: match metric {
            "liveRate" => t("edgeDock.stat.liveRate").to_string(),
            "sessions" => t("edgeDock.sessions").to_string(),
            m => t(&format!("edgeDock.period.{m}")).to_string(),
        },
        short: match metric {
            "liveRate" => rate_unit(input.rate_burn),
            "sessions" => t("edgeDock.statGlyph.sessions").to_string(),
            m => t(&format!("edgeDock.periodShort.{m}")).to_string(),
        },
        value: "—".into(),
        sub: String::new(),
        sub_unit: String::new(),
        sub_idle: false,
        remaining: None,
        severity: "ok",
        dim: false,
        accounts: Vec::new(),
        usage: Vec::new(),
        sessions: Vec::new(),
        running: 0,
        running_clients: Vec::new(),
        body: CardBody::Sessions,
    };
    match metric {
        "liveRate" => {
            let sample = input.live_rate;
            cell.dim = sample.is_none_or(|s| s.idle);
            cell.value = sample.map_or("—".into(), |s| input.rate(s.value(input.rate_burn)));
            cell.body = CardBody::LiveRate {
                details: crate::live_rate::describe(sample, input.rate_burn),
                history: input.rate_history.to_vec(),
            };
        }
        "sessions" => {
            let running_only = item.get("runningOnly") == Some(&Value::Bool(true));
            let rows: Vec<SessionLine> = sessions.to_vec();
            cell.running = rows.iter().filter(|r| r.running).count();
            cell.running_clients = running_clients(&rows);
            cell.dim = cell.running == 0;
            cell.value = cell.running.to_string();
            if item.get("cellDetail").and_then(Value::as_str) == Some("rate") {
                let sample = input.live_rate;
                cell.sub_idle = sample.is_none_or(|s| s.idle);
                cell.sub = sample.map_or("—".into(), |s| input.rate(s.value(input.rate_burn)));
                cell.sub_unit = rate_unit(input.rate_burn);
            }
            let mut list = recent(rows, SESSIONS_RECENT_COUNT, running_only);
            // `groupBy: client`: the same rows, gathered by tool.
            if item.get("groupBy").and_then(Value::as_str) == Some("client") {
                let mut groups: Vec<(String, Vec<SessionLine>)> = Vec::new();
                for row in list {
                    match groups.iter_mut().find(|(c, _)| *c == row.client) {
                        Some((_, g)) => g.push(row),
                        None => groups.push((row.client.clone(), vec![row])),
                    }
                }
                list = groups.into_iter().flat_map(|(_, g)| g).collect();
            }
            cell.sessions = list;
        }
        "cacheHit" => {
            let p = input.usage.period(PeriodKind::Today);
            let total = p.totals.tokens;
            let hit = p.totals.cache_read.min(total);
            let output = p.totals.output.min(total - hit);
            let miss = total - hit - output;
            let measured = hit + miss;
            let rate = (measured > 0).then(|| hit as f64 / measured as f64 * 100.0);
            cell.dim = rate.is_none();
            cell.value = rate.map_or("—".into(), |r| {
                if r > 0.0 && r < 0.1 { "<0.1%".into() } else { format!("{}%", (r * 10.0).round() / 10.0) }
            });
            cell.body = CardBody::CacheHit {
                rate: cell.value.clone(),
                detail: if rate.is_some() {
                    t_with(
                        "edgeDock.cacheHit.detail",
                        &[("hit", &input.tokens(hit as f64)), ("miss", &input.tokens(miss as f64))],
                    )
                    .to_string()
                } else {
                    t("edgeDock.cacheHit.unavailable").to_string()
                },
            };
        }
        m => match input.period(m) {
            Some(p) => {
                cell.value = input.tokens(p.totals.tokens as f64);
                cell.sub = input.money(p.totals.cost_usd);
                let mut rows: Vec<(&String, u64)> = p.clients.iter().map(|(c, v)| (c, v.tokens)).collect();
                rows.sort_by_key(|r| std::cmp::Reverse(r.1));
                cell.body = CardBody::Usage {
                    total: tm_core::format::number(p.totals.tokens),
                    cost: cell.sub.clone(),
                    rows: rows
                        .into_iter()
                        .filter(|(_, v)| *v > 0)
                        .map(|(c, v)| {
                            let label = tm_core::catalog::client(c).map_or(c.to_string(), |v| v.label.to_string());
                            (label, input.tokens(v as f64))
                        })
                        .collect(),
                };
            }
            None => {
                cell.dim = true;
                cell.body = CardBody::Usage {
                    total: "—".into(),
                    cost: t("edgeDock.periodUnavailable").to_string(),
                    rows: Vec::new(),
                };
            }
        },
    }
    cell
}

/// `connectedLimitProviders`: providers with a reading, in the Limits order.
/// A model list has no quota to show in a dock or notch cell.
pub fn connected_providers(limits: &LimitsSummary, selection: Option<&[String]>) -> Vec<&'static str> {
    tm_core::limits::catalog::parse_limit_providers(selection)
        .into_iter()
        .filter(|id| !tm_core::limits::catalog::is_model_list(id))
        .filter(|id| limits.providers.iter().any(|p| p.provider == *id))
        .collect()
}

/// `defaultEdgeDockItems`: the first three connected providers.
pub fn default_items(limits: &LimitsSummary, selection: Option<&[String]>) -> Vec<Value> {
    connected_providers(limits, selection)
        .into_iter()
        .take(DEFAULT_LIMIT_COUNT)
        .map(|provider| {
            serde_json::json!({
                "type": "limit", "provider": provider, "hiddenAccounts": [], "showUsage": true,
                "showSessions": true, "windowKey": "",
                "accountMode": if provider == "codex" { "active" } else { "lowest" },
            })
        })
        .collect()
}

/// The cells for the configured items (`edgeDockItems`; `None` = automatic).
pub fn build_cells(input: &CellInputs) -> Vec<DockCell> {
    let items = match input.items {
        Some(items) => items.to_vec(),
        None => default_items(input.limits, input.limit_providers),
    };
    let sessions = input.session_rows();
    items
        .iter()
        .filter_map(|item| match item.get("type").and_then(Value::as_str)? {
            "limit" => Some(limit_cell(item, input, &sessions)),
            "stat" => Some(stat_cell(item, input, &sessions)),
            // Plugin cells need the plugin runtime (not ported).
            _ => None,
        })
        .collect()
}

/// `edgeDock.rate.burnUnit` / `edgeDock.rate.speedUnit`
fn rate_unit(burn: bool) -> String {
    t(if burn { "edgeDock.rate.burnUnit" } else { "edgeDock.rate.speedUnit" }).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn limits() -> LimitsSummary {
        let providers: Vec<Value> = ["kimi", "codex", "codex", "claude", "grok"]
            .iter()
            .enumerate()
            .map(|(i, id)| {
                serde_json::json!({ "provider": id, "accountKey": format!("a{i}"), "status": "ok", "windows": [
                { "kind": "session", "usedPercent": 60 - i as i64 * 10 }, { "kind": "weekly", "usedPercent": 30 }
            ] })
            })
            .collect();
        LimitsSummary::from_value(&serde_json::json!({ "providers": providers }))
    }

    fn input<'a>(limits: &'a LimitsSummary, usage: &'a UsageSummary, items: Option<&'a [Value]>) -> CellInputs<'a> {
        CellInputs {
            items,
            limits,
            usage,
            limit_providers: None,
            show_used: false,
            now_ms: 0,
            utc_offset_secs: 0,
            live_rate: None,
            rate_burn: false,
            rate_history: &[],
            subscriptions: None,
            titles_enabled: true,
        }
    }

    #[::core::prelude::v1::test]
    fn severity_thresholds_match_upstream() {
        assert_eq!(remaining_severity(None), "unknown");
        assert_eq!(remaining_severity(Some(10.0)), "critical");
        assert_eq!(remaining_severity(Some(25.0)), "low");
        assert_eq!(remaining_severity(Some(26.0)), "ok");
    }

    #[::core::prelude::v1::test]
    fn automatic_items_follow_the_limits_order_capped_at_three() {
        let (l, u) = (limits(), UsageSummary::default());
        let ids: Vec<String> = build_cells(&input(&l, &u, None)).into_iter().map(|c| c.id).collect();
        let order = tm_core::limits::catalog::parse_limit_providers(None);
        let mut expected: Vec<&str> =
            order.into_iter().filter(|p| ["kimi", "codex", "claude", "grok"].contains(p)).collect();
        expected.truncate(3);
        assert_eq!(ids, expected.iter().map(|p| format!("limit:{p}")).collect::<Vec<_>>());
        let only = ["grok".to_string(), "kimi".to_string()];
        let mut i = input(&l, &u, None);
        i.limit_providers = Some(&only);
        let ids: Vec<String> = build_cells(&i).into_iter().map(|c| c.id).collect();
        assert_eq!(ids, ["limit:grok", "limit:kimi"]);
        assert!(build_cells(&input(&l, &u, Some(&[]))).is_empty());
    }

    #[::core::prelude::v1::test]
    fn a_pinned_window_headlines_that_window() {
        let (l, u) = (limits(), UsageSummary::default());
        // kimi: session 60% used (40 left), weekly 30% used (70 left).
        let weekly = tm_core::limits::usage_items::window_key(&l.providers[0].windows[1]);
        let pinned = [serde_json::json!({ "type": "limit", "provider": "kimi", "windowKey": weekly })];
        let cell = &build_cells(&input(&l, &u, Some(&pinned)))[0];
        assert_eq!((cell.value.as_str(), cell.remaining), ("70%", Some(70.0)));
        // A pin no window answers to shows no reading.
        let gone = [serde_json::json!({ "type": "limit", "provider": "kimi", "windowKey": "[\"nope\"]" })];
        assert_eq!(build_cells(&input(&l, &u, Some(&gone)))[0].value, "--");
    }

    #[::core::prelude::v1::test]
    fn codex_headlines_the_active_account_unless_lowest() {
        let (l, u) = (limits(), UsageSummary::default());
        let active = [serde_json::json!({ "type": "limit", "provider": "codex", "accountMode": "active" })];
        assert_eq!(build_cells(&input(&l, &u, Some(&active)))[0].value, "50%");
        let lowest = [serde_json::json!({ "type": "limit", "provider": "codex", "accountMode": "lowest" })];
        assert_eq!(build_cells(&input(&l, &u, Some(&lowest)))[0].value, "50%");
        // A hidden account leaves the headline and the card.
        let hidden = [serde_json::json!({ "type": "limit", "provider": "codex", "hiddenAccounts": ["a1"] })];
        let cell = &build_cells(&input(&l, &u, Some(&hidden)))[0];
        assert_eq!(cell.accounts.len(), 1);
        assert_eq!(cell.value, "60%");
    }

    /// The cards list main sessions: their subagents are part of them.
    #[::core::prelude::v1::test]
    fn subagents_belong_to_their_main_session() {
        use tm_core::usage::{Session, Totals};
        const NOW: i64 = 1_700_000_000_000;
        const HOUR: i64 = 3_600_000;
        let session = |client: &str, id: &str, parent: &str, tokens: u64, ago: i64| Session {
            client: client.into(),
            session_id: id.into(),
            title: format!("Title of {id}"),
            project_label: if id == "main" { "app".into() } else { String::new() },
            last_active_ms: Some(NOW - ago),
            totals: Totals { tokens, ..Default::default() },
            models: [("model-a".to_string(), Totals { tokens, ..Default::default() })].into(),
            meta: tm_core::sessions::SessionMeta { parent_session_id: parent.into(), ..Default::default() },
            ..Default::default()
        };
        let mut helper = session("codex", "helper", "main", 40, 60_000);
        helper.meta.parent_client = "claude".into();
        let mut review = session("codex", "review", "", 3, 4 * HOUR);
        review.meta.session_kind = "background-review".into();
        let review_2 =
            Session { session_id: "review-2".into(), last_active_ms: Some(NOW - 5 * HOUR), ..review.clone() };
        let mut u = UsageSummary::default();
        for s in [
            session("claude", "main", "", 100, HOUR),
            helper,
            session("claude", "agent-1", "main", 60, 2 * HOUR),
            session("codex", "0199a1b2-c3d4-7e5f", "not-this-month", 7, 3 * HOUR),
            review,
            review_2,
        ] {
            u.month.sessions.insert(format!("{}:{}", s.client, s.session_id), s);
        }
        let l = limits();
        let items = [
            serde_json::json!({ "type": "stat", "metric": "sessions" }),
            serde_json::json!({ "type": "limit", "provider": "claude" }),
            serde_json::json!({ "type": "limit", "provider": "codex" }),
        ];
        let mut i = input(&l, &u, Some(&items));
        i.now_ms = NOW;
        let titles = |cell: &DockCell| cell.sessions.iter().map(|s| s.title.clone()).collect::<Vec<_>>();
        let cells = build_cells(&i);
        // A subagent stands alone without its main session; reviews are not
        // folded here.
        assert_eq!(cells[0].sessions.len(), 4);
        assert_eq!(titles(&cells[0])[..2], ["Title of main", "Title of 0199a1b2-c3d4-7e5f"]);
        let main = &cells[0].sessions[0];
        assert_eq!((main.client.as_str(), main.tokens.as_str(), main.meta.as_str()), ("claude", "200", "model-a · 1m"));
        // One session runs, though it is the subagent's tool that works.
        assert!(main.running);
        assert_eq!((cells[0].value.as_str(), cells[0].running), ("1", 1));
        assert_eq!(cells[0].running_clients, ["codex"]);
        // It is on the card of its main session's tool.
        assert_eq!((titles(&cells[1]), cells[1].running), (vec!["Title of main".to_string()], 1));
        assert_eq!((cells[2].sessions.len(), cells[2].running), (3, 0));

        i.titles_enabled = false;
        assert_eq!(titles(&build_cells(&i)[0]), ["app", "0199a1b2-c3d", "review", "review-2"]);
    }

    #[::core::prelude::v1::test]
    fn live_rate_cell_follows_mode_and_idle() {
        let (l, u) = (limits(), UsageSummary::default());
        let items = [serde_json::json!({ "type": "stat", "metric": "liveRate" })];
        let sample = crate::live_rate::tracker::Sample {
            speed: 42.0,
            burn: 9000.0,
            sampled_at: 0,
            devices: vec![],
            device_count: 1,
            revision: 1,
            expires_at: 0,
            idle: false,
        };
        let mut i = input(&l, &u, Some(&items));
        assert!(build_cells(&i)[0].dim, "no sample reads idle");
        i.live_rate = Some(&sample);
        assert_eq!(build_cells(&i)[0].value, "42");
        i.rate_burn = true;
        let cell = &build_cells(&i)[0];
        assert!(!cell.dim);
        assert_eq!(cell.short, t("edgeDock.rate.burnUnit"));
    }
}
