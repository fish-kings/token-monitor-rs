//! The Overview's data (`buildScopedOverview` in `dashboardModel.js`) and
//! its lower band: the Sessions / Running / Workspaces / Devices card
//! (`renderWorkPanel`) and the Attribution card (`renderBreakdown`).

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::PeriodKind;
use tm_core::device::{DevicePeriod, DeviceRecord};
use tm_core::history::Summary;
use tm_core::session_live::ActivityState;
use tm_core::sessions::{Clock, ListOptions, SessionRow, SortOrder};
use tm_core::usage::{Period, Totals};

use super::model::{self, Anatomy, AnatomyInput, Axis, Metric, UsageRow};
use super::session_dates::{self, StartDate};
use super::ui::{self, SegItem, SegSize};
use super::{Drawer, compact, cost};
use crate::app::{DataState, TokenMonitor};
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::limits::nodes::Entry;
use crate::views::limits::render::with_tooltip;
use crate::views::session_links::{
    CountForm, FirstFit, Form, LINE, folder_room, models, session_line, short_subagent_count, subagent_count,
    text_with_models,
};

/// `accountingStatus`
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Accounting {
    #[default]
    Ready,
    /// Some of the period could not be read.
    Partial,
    Unavailable,
}

impl Accounting {
    /// `formatAccountingValue(status, text)`
    pub fn value(self, text: String) -> String {
        match self {
            Accounting::Ready => text,
            Accounting::Partial => format!("{text} · {}", t("dashboard.accounting.partial")),
            Accounting::Unavailable => "—".into(),
        }
    }
}

/// A synced device's `resolvedPeriod` status. Its Today or Month is null once
/// the window it covers has ended; a range is null without the device's
/// History (`ranges`: the range's rows, which leave out devices without any
/// usage).
fn synced_accounting(
    row: &serde_json::Value,
    name: &str,
    ranges: Option<&[serde_json::Value]>,
    now: i64,
) -> Accounting {
    let period = if name == "range" {
        let Some(rows) = ranges else { return Accounting::Unavailable };
        match rows.iter().find(|r| r["deviceId"] == row["deviceId"]) {
            Some(r) => &r["period"],
            None if row["periods"]["allTime"]["totalTokens"].as_f64().unwrap_or(0.) > 0. => {
                return Accounting::Unavailable;
            }
            None => return Accounting::Ready,
        }
    } else if tm_sync::aggregate::is_period_expired(row, name, now) {
        return Accounting::Unavailable;
    } else {
        &row["periods"][name]
    };
    match period.is_object() {
        true if period["accountingStatus"] == "partial" => Accounting::Partial,
        true => Accounting::Ready,
        false => Accounting::Unavailable,
    }
}

/// `activeWorkspace`: the project (or title) of a device's latest session.
fn active_workspace(sessions: &[&SessionRow]) -> String {
    let (mut newest, mut out) = (0, "");
    for s in sessions {
        let label = if s.project_label.is_empty() { s.name.trim() } else { s.project_label.trim() };
        if !label.is_empty() && (s.sort_time >= newest || out.is_empty()) {
            (newest, out) = (s.sort_time, label);
        }
    }
    out.to_string()
}

/// `deviceCardProject(sessions)`: the project of the latest session, live
/// ones first.
pub(super) fn card_project<'a>(sessions: impl IntoIterator<Item = &'a SessionRow>) -> String {
    let mut best: Option<(bool, i64, &str)> = None;
    for row in sessions {
        let members = if row.group_rows.is_empty() { std::slice::from_ref(row) } else { row.group_rows.as_slice() };
        for s in members.iter().filter(|s| !s.project_label.is_empty()) {
            let found = (live(s.activity_state), s.sort_time);
            if best.is_none_or(|(active, time, _)| found >= (active, time)) {
                best = Some((found.0, found.1, &s.project_label));
            }
        }
    }
    best.map(|b| b.2.to_string()).unwrap_or_default()
}

/// `projectRowsForPeriod`'s `unknownClientLabel`, which the Dashboard leaves
/// at its default in every language.
const UNKNOWN_CLIENT: &str = "Unknown";

/// A `buildFleetModel` machine.
#[derive(Debug, Clone)]
pub struct Machine {
    pub device_id: String,
    pub name: String,
    pub kind: tm_core::device::DeviceKind,
    pub is_local: bool,
    pub stale: bool,
    pub tokens: u64,
    pub cost: f64,
    pub share: f64,
    pub active_sessions: usize,
    /// `sessionCount`: the device's sessions in this period.
    pub session_count: usize,
    pub platform_label: String,
    pub period: DevicePeriod,
    pub accounting: Accounting,
    pub active_workspace: String,
    /// The flow card's project (`deviceCardProject`).
    pub card_project: String,
}

/// A `buildWorkspaceList` row.
#[derive(Debug, Clone)]
pub struct Workspace {
    pub key: String,
    pub name: String,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub share: f64,
    pub rel_width: f64,
    /// `(client, share)` marks, largest first.
    pub marks: Vec<(String, Option<f64>)>,
    /// Bar gradient stops (`clientGradient`).
    pub gradient: Vec<(Option<String>, f64)>,
    pub active_sessions: usize,
    pub devices: Vec<String>,
    /// `accordionRows`: tool shares (`None` key: unattributed).
    pub tool_shares: Vec<tm_core::projects::ProjectShare>,
    /// `modelTokens`: model shares.
    pub model_shares: Vec<tm_core::projects::ProjectShare>,
    /// `deviceTokens`: device id -> tokens.
    pub device_tokens: BTreeMap<String, u64>,
}

/// `buildScopedOverview` output for the selected device and period.
#[derive(Debug, Clone, Default)]
pub struct Overview {
    /// `hero.accountingStatus`: the selected device's, else the total's.
    pub accounting: Accounting,
    /// Whether the devices' shares account for the whole total.
    pub has_shares: bool,
    /// `activeMachine`: the device the overview is scoped to.
    pub selected_device: Option<String>,
    pub tokens: u64,
    pub cost: f64,
    pub unpriced: u64,
    pub anatomy: Anatomy,
    pub active_time_ms: Option<u64>,
    pub messages: Option<u64>,
    pub tools: Vec<UsageRow>,
    pub models: Vec<UsageRow>,
    pub sessions: Vec<SessionRow>,
    /// The start dates of `sessions` that share a title, by row key.
    pub start_dates: BTreeMap<String, StartDate>,
    /// `sessionSummary`: conversations when the list is complete.
    pub conversations: Option<usize>,
    pub workspaces: Vec<Workspace>,
    pub machines: Vec<Machine>,
    pub fleet_mode: bool,
    pub running: usize,
    pub summary: Summary,
    pub history_daily: Vec<tm_core::history::Day>,
}

fn now_ms() -> i64 {
    crate::views::devices::now_ms()
}

fn clock() -> Clock {
    Clock { now_ms: now_ms(), utc_offset_secs: chrono::Local::now().offset().local_minus_utc() }
}

fn live(state: ActivityState) -> bool {
    matches!(state, ActivityState::Running | ActivityState::Waiting)
}

thread_local! {
    /// The overview of the frame being drawn: several panels read it, and
    /// building it walks every session, so a frame computes it once.
    static FRAME_OVERVIEW: std::cell::RefCell<Option<Overview>> = const { std::cell::RefCell::new(None) };
}

/// Drops the frame's overview (actions between frames read fresh data).
pub(crate) fn end_overview_frame() {
    FRAME_OVERVIEW.with(|f| *f.borrow_mut() = None);
}

impl TokenMonitor {
    /// The device records for a Dashboard period (`buildFleetModel` input).
    fn dashboard_device_records(&self, kind: PeriodKind) -> Vec<(DeviceRecord, Accounting)> {
        if matches!(self.data, DataState::Loading) {
            return Vec::new();
        }
        if self.sync.active() {
            let name = match kind {
                PeriodKind::Today => "today",
                PeriodKind::Month => "month",
                PeriodKind::AllTime => "allTime",
                _ => "range",
            };
            let ranges = self.sync.range_devices.get(&kind);
            let now = now_ms();
            let mut statuses = BTreeMap::new();
            let mut devices: Vec<DeviceRecord> = self
                .sync
                .device_rows()
                .iter()
                .map(|row| {
                    let mut row = row.clone();
                    if name == "range" {
                        let id = row["deviceId"].clone();
                        row["periods"]["range"] = ranges
                            .and_then(|rows| rows.iter().find(|r| r["deviceId"] == id))
                            .map(|r| r["period"].clone())
                            .unwrap_or_default();
                    }
                    let accounting = synced_accounting(&row, name, ranges.map(Vec::as_slice), now);
                    if accounting == Accounting::Unavailable {
                        row["periods"][name] = serde_json::Value::Null;
                    }
                    let record = tm_sync::aggregate::device_view_record(&row, name);
                    statuses.insert(record.device_id.clone(), accounting);
                    record
                })
                .collect();
            tm_core::device::sort_devices(&mut devices);
            return devices
                .into_iter()
                .map(|d| {
                    let accounting = statuses.get(&d.device_id).copied().unwrap_or_default();
                    (d, accounting)
                })
                .collect();
        }
        let mut devices = Vec::new();
        if let Some(local) = crate::views::devices::local_device() {
            let mut record = local.record(self.settings.device_id.as_deref());
            record.updated_at_ms = self.collected_at.map(|at| at.timestamp_millis());
            let accounting = match self.dashboard_accounting(kind) {
                Some((period, accounting)) => {
                    record.period = DevicePeriod::from_period(period);
                    accounting
                }
                None => Accounting::Unavailable,
            };
            devices.push((record, accounting));
        }
        devices
    }

    /// A synced device's own period with its per-tool and per-model costs.
    fn synced_device_period(&self, id: &str, kind: PeriodKind) -> Option<Period> {
        let row = self.sync.device_rows().iter().find(|r| r["deviceId"] == id)?;
        let period = if kind.is_range() {
            &self.sync.range_devices.get(&kind)?.iter().find(|r| r["deviceId"] == id)?["period"]
        } else if tm_sync::aggregate::is_period_expired(row, kind.id(), now_ms()) {
            return None;
        } else {
            &row["periods"][kind.id()]
        };
        period.is_object().then(|| crate::sync::period::period_from_json(period))
    }

    /// Whether a synced range leaves out a device that has usage.
    pub(super) fn sync_range_uncovered(&self, kind: PeriodKind) -> bool {
        let rows = self.sync.range_devices.get(&kind).map(Vec::as_slice);
        let now = now_ms();
        self.sync.device_rows().iter().any(|r| synced_accounting(r, "range", rows, now) == Accounting::Unavailable)
    }

    /// `buildScopedOverview(options)` for the Dashboard's period and device.
    pub(crate) fn dashboard_overview(&self) -> Overview {
        if let Some(o) = FRAME_OVERVIEW.with(|f| f.borrow().clone()) {
            return o;
        }
        self.compute_dashboard_overview()
    }

    /// Computes the overview once for this frame and serves it to every
    /// panel drawn in it (until [`end_overview_frame`]).
    pub(crate) fn begin_overview_frame(&self) {
        let o = self.compute_dashboard_overview();
        FRAME_OVERVIEW.with(|f| *f.borrow_mut() = Some(o));
    }

    fn compute_dashboard_overview(&self) -> Overview {
        let kind = self.dashboard.period;
        let local_id = self.local_device_id().unwrap_or_default();
        let records = self.dashboard_device_records(kind);
        let fleet_mode = records.len() > 1;
        let selected = if fleet_mode && self.dashboard.device != "all" {
            records.iter().find(|(r, _)| r.device_id == self.dashboard.device)
        } else {
            None
        };
        let aggregate = self.dashboard_accounting(kind).filter(|_| !matches!(self.data, DataState::Loading));
        let aggregate_status = aggregate.map_or(Accounting::Unavailable, |(_, a)| a);
        let aggregate = aggregate.map(|(p, _)| p);
        // `hero.accountingStatus`
        let accounting = selected.map_or(aggregate_status, |(_, a)| *a);
        let selected = selected.map(|(r, _)| r);
        let unavailable = aggregate.is_none();

        // The period the hero and attribution read.
        let scoped: Option<Period> = match selected {
            Some(machine) => {
                self.synced_device_period(&machine.device_id, kind).or_else(|| Some(device_period(&machine.period)))
            }
            None => aggregate.cloned(),
        };
        let tokens = scoped.as_ref().map(|p| p.totals.tokens).unwrap_or(0);
        let anatomy = match (selected, &scoped) {
            (Some(machine), _) => model::compute_token_anatomy(device_anatomy(&machine.period)),
            (None, Some(p)) => model::compute_token_anatomy(Some(AnatomyInput::from_totals(&p.totals))),
            (None, None) => model::compute_token_anatomy(None),
        };
        let tools = scoped.as_ref().map(|p| model::build_tool_rows(p, tokens)).unwrap_or_default();
        let models = scoped.as_ref().map(|p| model::build_model_rows(p, tokens)).unwrap_or_default();

        // Sessions in scope.
        let titles_enabled = self.settings.home.session_titles_enabled;
        let rows_of = |selected: Option<&DeviceRecord>| -> Vec<SessionRow> {
            let Some(period) = aggregate else { return Vec::new() };
            {
                let mut filtered = Period::default();
                for (key, s) in &period.sessions {
                    if let Some(machine) = selected {
                        let owner = s
                            .meta
                            .source_device
                            .as_ref()
                            .filter(|d| !d.ambiguous)
                            .map(|d| d.device_id.clone())
                            .unwrap_or_else(|| local_id.clone());
                        if owner != machine.device_id {
                            continue;
                        }
                    }
                    filtered.sessions.insert(key.clone(), s.clone());
                }
                self.fill_nested_subagents(kind, &mut filtered);
                let mut options = ListOptions::new(clock(), SortOrder::Newest);
                options.live = &self.sessions.live;
                options.history = vec![&self.summary.today, &self.summary.month, &self.summary.all_time];
                options.titles_enabled = titles_enabled;
                session_rows(&filtered, &options)
            }
        };
        let sessions = rows_of(selected);
        // The start in All Time, which no period changes.
        let all_time = [Some(&self.summary.all_time), self.synced_period(PeriodKind::AllTime), aggregate];
        // Without titles there is no repeated one to tell apart.
        let titled: &[SessionRow] = if titles_enabled { &sessions } else { &[] };
        let start_dates = session_dates::start_dates(titled, |key| {
            all_time.iter().flatten().find_map(|p| p.sessions.get(key)?.first_active_ms)
        });
        // `summarizeSessionRows`
        let mut by_client: BTreeMap<String, usize> = BTreeMap::new();
        let mut conversations = 0usize;
        for s in &sessions {
            if s.background_review || s.grok_bot {
                continue;
            }
            conversations += 1;
            let members: BTreeSet<&str> = if s.group_rows.is_empty() {
                [s.client.as_str()].into()
            } else {
                s.group_rows.iter().map(|m| m.client.as_str()).collect()
            };
            for c in members {
                *by_client.entry(c.to_string()).or_default() += 1;
            }
        }
        let complete = !unavailable && !(sessions.is_empty() && tokens > 0);
        let tools = if complete {
            tools
                .into_iter()
                .map(|mut r| {
                    r.session_count = by_client.get(&r.id).copied().filter(|c| *c > 0);
                    r
                })
                .collect()
        } else {
            tools
        };

        // Running sessions now, whatever period is selected.
        let running = if kind == PeriodKind::Today {
            sessions.iter().filter(|s| live(s.activity_state)).count()
        } else {
            let mut options = ListOptions::new(clock(), SortOrder::Newest);
            options.live = &self.sessions.live;
            tm_core::sessions::list_rows(&self.summary.today, &options)
                .iter()
                .filter(|s| live(s.activity_state))
                .count()
        };

        let workspaces =
            if unavailable { Vec::new() } else { self.dashboard_workspaces(aggregate, &sessions, selected) };

        // Machines with their shares.
        let fleet_tokens: u64 = records.iter().map(|(r, _)| r.period.total_tokens).sum();
        // The fleet keeps every device's sessions whatever is selected.
        let fleet_sessions = selected.map(|_| rows_of(None));
        let fleet_sessions = fleet_sessions.as_ref().unwrap_or(&sessions);
        let machines: Vec<Machine> = records
            .iter()
            .map(|(r, accounting)| {
                let owned: Vec<&SessionRow> = fleet_sessions
                    .iter()
                    .filter(|s| {
                        s.source_device.as_ref().map(|d| d.device_id.clone()).unwrap_or_else(|| local_id.clone())
                            == r.device_id
                    })
                    .collect();
                let active = owned.iter().filter(|s| live(s.activity_state)).count();
                Machine {
                    device_id: r.device_id.clone(),
                    name: r.label(),
                    kind: r.kind,
                    is_local: r.device_id == local_id || !fleet_mode,
                    stale: r.stale,
                    tokens: r.period.total_tokens,
                    cost: r.period.cost_usd,
                    share: if fleet_tokens > 0 { r.period.total_tokens as f64 / fleet_tokens as f64 } else { 0. },
                    active_sessions: active,
                    session_count: owned.len(),
                    platform_label: tm_core::device::platform_label(&r.platform, &r.os_name, &r.os_version),
                    period: r.period.clone(),
                    accounting: *accounting,
                    active_workspace: active_workspace(&owned),
                    card_project: card_project(owned),
                }
            })
            .collect();
        // `aggregateAccounting.hasShares`
        let aggregate_tokens = aggregate.map_or(0, |p| p.totals.tokens);
        let has_shares = aggregate_status == Accounting::Ready
            && aggregate_tokens > 0
            && machines.iter().all(|m| m.accounting == Accounting::Ready)
            && if machines.is_empty() { !self.sync.active() } else { fleet_tokens == aggregate_tokens };
        let selected_device = selected.map(|r| r.device_id.clone());

        // History: the hero's activity and the stat cards (`scopedHistory`).
        let history = self.trends.history.as_ref().filter(|_| self.settings.history_enabled);
        let today_key = tm_collector::graph::local_today_key();
        let (active_time_ms, messages) = match history {
            Some(h) if !unavailable && selected.is_none() => {
                let range = if kind == PeriodKind::AllTime {
                    None
                } else if kind.is_range() {
                    tm_core::ranges::range_for(kind, &today_key, self.week_starts_on)
                } else if kind == PeriodKind::Month {
                    Some((format!("{}-01", &today_key[..7]), today_key.clone()))
                } else {
                    Some((today_key.clone(), today_key.clone()))
                };
                let live_day = (self.summary.today.totals.tokens > 0).then(|| today_key.clone());
                let source = model::ActivitySource {
                    daily: &h.daily,
                    summary: Some((h.summary.active_time_ms, h.summary.messages)),
                    range,
                    empty: false,
                    live_usage_day: live_day,
                };
                model::summarize_hero_activity(&[source], kind.id())
            }
            _ => (None, None),
        };

        Overview {
            accounting,
            has_shares,
            selected_device,
            tokens,
            cost: scoped.as_ref().map(|p| p.totals.cost_usd.max(0.)).unwrap_or(0.),
            unpriced: scoped.as_ref().map(|p| p.totals.unpriced).unwrap_or(0),
            anatomy,
            active_time_ms,
            messages,
            tools,
            models,
            conversations: complete.then_some(conversations),
            sessions,
            start_dates,
            workspaces,
            machines,
            fleet_mode,
            running,
            summary: history.map(|h| h.summary.clone()).unwrap_or_default(),
            history_daily: if selected.is_none() {
                history.map(|h| h.daily.clone()).unwrap_or_default()
            } else {
                Vec::new()
            },
        }
    }

    /// `buildWorkspaceList`: project rows with tool marks, live counts and
    /// the devices the work ran on.
    fn dashboard_workspaces(
        &self,
        aggregate: Option<&Period>,
        sessions: &[SessionRow],
        selected: Option<&DeviceRecord>,
    ) -> Vec<Workspace> {
        let Some(period) = aggregate else { return Vec::new() };
        let local_id = self.local_device_id().unwrap_or_default();
        let owner = |s: &tm_core::usage::Session| {
            s.meta
                .source_device
                .as_ref()
                .filter(|d| !d.ambiguous)
                .map(|d| d.device_id.clone())
                .unwrap_or_else(|| local_id.clone())
        };
        let scoped: Vec<(&String, &tm_core::usage::Session)> =
            period.sessions.iter().filter(|(_, s)| selected.is_none_or(|m| owner(s) == m.device_id)).collect();
        let rollup = tm_core::projects::project_rollup_from_sessions(scoped.iter().copied());
        let rows = tm_core::projects::project_rows(&rollup, tm_core::projects::ShareBy::Tool);
        let mut model_rows: BTreeMap<String, Vec<tm_core::projects::ProjectShare>> =
            tm_core::projects::project_rows(&rollup, tm_core::projects::ShareBy::Model)
                .into_iter()
                .map(|r| (r.key, r.shares))
                .collect();
        // `deviceTokens`: each owner's share of a workspace.
        let mut device_tokens: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
        for (_, s) in &scoped {
            let key = tm_core::projects::canonical_project_key(&s.project_label);
            if key.is_empty() {
                continue;
            }
            *device_tokens.entry(key).or_default().entry(owner(s)).or_default() += s.totals.tokens;
        }
        // Live counts and devices by canonical project key.
        let mut active: BTreeMap<String, usize> = BTreeMap::new();
        let mut devices: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        let mut keys: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for row in sessions {
            let members: Vec<&SessionRow> =
                if row.group_rows.is_empty() { vec![row] } else { row.group_rows.iter().collect() };
            let mut live_ws = BTreeSet::new();
            for m in members {
                let key = tm_core::projects::canonical_project_key(&m.project_label);
                if key.is_empty() {
                    continue;
                }
                keys.entry(key.clone()).or_default().push(m.key.clone());
                if let Some(d) = m.source_device.as_ref().filter(|d| !d.ambiguous && !d.name.is_empty()) {
                    devices.entry(key.clone()).or_default().insert(d.name.clone());
                }
                if live(m.activity_state) {
                    live_ws.insert(key);
                }
            }
            for k in live_ws {
                *active.entry(k).or_default() += 1;
            }
        }
        let max = rows.first().map(|r| r.value).filter(|v| *v > 0).unwrap_or(1) as f64;
        let total = rows.iter().map(|r| r.value).sum::<u64>().max(1) as f64;
        rows.into_iter()
            .map(|r| {
                let value = r.value as f64;
                let marks = r
                    .shares
                    .iter()
                    .filter_map(|s| s.key.clone().map(|k| (k, (value > 0.).then(|| s.value as f64 / value))))
                    .collect();
                Workspace {
                    name: r.name.clone(),
                    tokens: r.value,
                    cost: r.cost,
                    unpriced: r.unpriced_tokens,
                    share: value / total,
                    rel_width: value / max,
                    marks,
                    gradient: r.gradient.clone(),
                    active_sessions: active.get(&r.key).copied().unwrap_or(0),
                    devices: devices.get(&r.key).map(|d| d.iter().cloned().collect()).unwrap_or_default(),
                    tool_shares: r
                        .shares
                        .iter()
                        .cloned()
                        .map(|mut s| {
                            if s.key.is_none() {
                                s.name = UNKNOWN_CLIENT.into();
                            }
                            s
                        })
                        .collect(),
                    model_shares: model_rows.remove(&r.key).unwrap_or_default(),
                    device_tokens: device_tokens.remove(&r.key).unwrap_or_default(),
                    key: r.key,
                }
            })
            .collect()
    }

    /// `.dash-work-col`
    pub(super) fn render_dashboard_work(&mut self, o: &Overview, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.dashboard.work_mode;
        let running: Vec<&SessionRow> = o.sessions.iter().filter(|s| live(s.activity_state)).collect();
        let title = match mode {
            "devices" => "dashboard.work.devices",
            "workspaces" => "dashboard.work.workspaces",
            _ => "dashboard.work.sessions",
        };
        let summary = if !running.is_empty() {
            t_with("dashboard.fleet.activeAgents", &[("count", &running.len().to_string())]).to_string()
        } else if o.fleet_mode {
            format!("{}/{}", o.machines.iter().filter(|m| !m.stale).count(), o.machines.len())
        } else if !o.sessions.is_empty() {
            o.sessions.len().to_string()
        } else {
            String::new()
        };
        let modes = [
            ("sessions", "dashboard.work.all"),
            ("running", "dashboard.work.running"),
            ("workspaces", "dashboard.work.workspaces"),
            ("devices", "dashboard.work.devices"),
        ];
        let seg = ui::seg(
            "dash-work-mode",
            modes
                .into_iter()
                .map(|(id, key)| {
                    SegItem::new(format!("dash-work-{id}"), t(key), mode == id).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.dashboard.work_mode = id;
                            cx.notify();
                        },
                    ))
                })
                .collect(),
            SegSize::Sm,
        );
        let icons = self.settings.show_tool_icons;
        let body: AnyElement = match mode {
            "devices" => {
                if o.machines.is_empty() {
                    ghost_list(t("dashboard.empty"))
                } else {
                    let selected = self.dashboard.device.clone();
                    let fleet = o.fleet_mode;
                    let keys = o.machines.iter().map(|m| m.device_id.clone()).collect();
                    motion_list(
                        "work-devices",
                        keys,
                        o.machines
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                let id = m.device_id.clone();
                                let mut sub = Vec::new();
                                if m.active_sessions > 0 {
                                    sub.push(
                                        t_with(
                                            "dashboard.fleet.activeAgents",
                                            &[("count", &m.active_sessions.to_string())],
                                        )
                                        .to_string(),
                                    );
                                }
                                if !m.platform_label.is_empty() {
                                    sub.push(m.platform_label.clone());
                                }
                                let rel = if o.fleet_mode { m.share.clamp(0.02, 1.) as f32 } else { 0. };
                                let pct =
                                    if o.fleet_mode { format!("{}%", (m.share * 100.).round()) } else { "—".into() };
                                work_row(SharedString::from(format!("dash-device-row-{i}")), i > 0)
                                    .when(selected == m.device_id, |el| el.bg(alpha(theme::accent_rgb(), 0.09)))
                                    .when(m.stale, |el| el.opacity(0.6))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        // Fleet: the first click scopes to the device,
                                        // the next opens its drawer.
                                        if fleet && this.dashboard.device != id {
                                            this.select_dashboard_device(&id, cx);
                                            return;
                                        }
                                        this.dashboard.drawer = Some(Drawer::Machine { id: id.clone() });
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .relative()
                                            .flex_none()
                                            .child(
                                                svg()
                                                    .path(m.kind.icon_path())
                                                    .size(px(14.))
                                                    .text_color(theme::text())
                                                    .opacity(0.78),
                                            )
                                            .child(
                                                div()
                                                    .absolute()
                                                    .right(px(-2.))
                                                    .bottom(px(-2.))
                                                    .size(px(6.))
                                                    .rounded_full()
                                                    .border(px(1.5))
                                                    .border_color(alpha(theme::glass_rgb(), 0.45))
                                                    .bg(if m.active_sessions > 0 {
                                                        theme::success()
                                                    } else {
                                                        theme::readable_muted()
                                                    })
                                                    .opacity(if m.active_sessions > 0 { 1. } else { 0.7 }),
                                            ),
                                    )
                                    .child(
                                        work_body()
                                            .child(work_title(m.name.clone()).when(m.is_local && o.fleet_mode, |el| {
                                                el.child(badge(t("dashboard.devices.you")))
                                            }))
                                            .child(work_sub().child(div().truncate().child(if sub.is_empty() {
                                                "—".to_string()
                                            } else {
                                                sub.join(" · ")
                                            })))
                                            .child(project_bar(
                                                &format!("dev/{}", m.device_id),
                                                rel,
                                                vec![(theme::accent(), 0.)],
                                            )),
                                    )
                                    .child(metrics(m.accounting.value(compact(m.tokens as f64)), pct))
                                    .into_any_element()
                            })
                            .collect(),
                    )
                }
            }
            "workspaces" => {
                if o.workspaces.is_empty() {
                    ghost_list(t("dashboard.work.emptyWorkspaces"))
                } else {
                    let visible: Vec<&Workspace> = o.workspaces.iter().take(12).collect();
                    let show_devices = visible.iter().flat_map(|w| w.devices.iter()).collect::<BTreeSet<_>>().len() > 1;
                    let keys = visible.iter().map(|w| w.key.clone()).collect();
                    motion_list(
                        "work-workspaces",
                        keys,
                        visible
                            .into_iter()
                            .enumerate()
                            .map(|(i, ws)| {
                                let key = ws.key.clone();
                                let stops: Vec<(Rgba, f32)> = ws
                                    .gradient
                                    .iter()
                                    .map(|(k, pos)| {
                                        (
                                            k.as_deref().map(ui::client_color).unwrap_or(theme::readable_muted()),
                                            *pos as f32,
                                        )
                                    })
                                    .collect();
                                div()
                                    .id(SharedString::from(format!("dash-ws-row-{i}")))
                                    .test_support()
                                    .relative()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .py(px(7.))
                                    .px(px(8.))
                                    .mx(px(-8.))
                                    .rounded(px(9.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)))
                                    .when(i > 0, |el| el.child(divider()))
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.dashboard.drawer = Some(Drawer::workspace(key.clone()));
                                        cx.notify();
                                    }))
                                    .child(
                                        line()
                                            .child(
                                                work_title(ws.name.clone())
                                                    .when(show_devices, |el| {
                                                        el.children(ws.devices.iter().take(2).map(|d| {
                                                            div()
                                                                .text_size(ts(10.))
                                                                .text_color(theme::readable_muted())
                                                                .font_weight(FontWeight::NORMAL)
                                                                .child(d.clone())
                                                        }))
                                                    })
                                                    .when(ws.active_sessions > 0, |el| {
                                                        el.child(live_chip(t_with(
                                                            "dashboard.fleet.activeAgents",
                                                            &[("count", &ws.active_sessions.to_string())],
                                                        )))
                                                    }),
                                            )
                                            .child(row_tokens(compact(ws.tokens as f64))),
                                    )
                                    .child(
                                        line()
                                            .child(work_sub().child(client_marks(&ws.marks, icons, true)))
                                            .child(row_cost(cost(ws.cost, ws.unpriced))),
                                    )
                                    .child(project_bar(&format!("ws/{}", ws.key), ws.rel_width as f32, stops))
                                    .into_any_element()
                            })
                            .collect(),
                    )
                }
            }
            _ => {
                let list: Vec<&SessionRow> =
                    if mode == "running" { running.clone() } else { o.sessions.iter().collect() };
                if list.is_empty() {
                    ghost_list(t(if mode == "running" {
                        "dashboard.work.emptyRunning"
                    } else {
                        "dashboard.work.emptySessions"
                    }))
                } else {
                    let list: Vec<&SessionRow> = list.into_iter().take(12).collect();
                    let keys = list.iter().map(|s| s.key.clone()).collect();
                    motion_list(
                        if mode == "running" { "work-running" } else { "work-sessions" },
                        keys,
                        list.into_iter()
                            .enumerate()
                            .map(|(i, s)| {
                                let key = s.key.clone();
                                self.render_dash_session_row(
                                    s,
                                    o.start_dates.get(&s.key),
                                    i,
                                    o.fleet_mode && self.dashboard.device == "all",
                                    icons,
                                    cx,
                                )
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.dashboard.drawer = Some(Drawer::session(key.clone()));
                                    cx.notify();
                                }))
                                .into_any_element()
                            })
                            .collect(),
                    )
                }
            }
        };
        ui::glass_card()
            .flex()
            .flex_col()
            .min_h(px(320.))
            .child(
                ui::section_head()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x(px(10.))
                            .min_w_0()
                            .child(ui::section_title(t(title)))
                            .child(ui::surface_sub(summary)),
                    )
                    .child(seg),
            )
            .child(body)
            .into_any_element()
    }

    /// `renderSessionRowsHtml` row.
    fn render_dash_session_row(
        &self,
        s: &SessionRow,
        started: Option<&StartDate>,
        index: usize,
        show_device: bool,
        icons: bool,
        cx: &mut Context<Self>,
    ) -> ui::IconButton {
        let row_id = format!("dash-session-row-{index}");
        let device: Vec<String> =
            s.source_device.as_ref().filter(|_| show_device).map(|d| d.name.clone()).into_iter().collect();
        let model =
            if s.model_label.is_empty() { s.latest_model.clone().unwrap_or_default() } else { s.model_label.clone() };
        let has_folder = s.project_label != s.name && self.session_folder(&row_id, s, cx).is_some();
        let mut sub = |badge: Option<Div>| {
            let folder = has_folder.then(|| self.session_folder(&row_id, s, cx)).flatten();
            let model = (!model.is_empty()).then(|| models(format!("{row_id}-models"), &model, &s.model_tooltip));
            let effort = s.shown_effort().map(str::to_string).into_iter().collect();
            let id = self.session_id(&row_id, s, cx);
            let line = session_line(ts(10.5 * LINE), device.clone(), folder, model, effort, id);
            work_sub().child(line).children(badge).children(session_status(s))
        };
        let sub = if s.subagent_count > 0 && has_folder {
            // The folder's name is shown rather than the word "subagents".
            let (size, color) = (ts(9.5), theme::readable_muted());
            let forms = [CountForm::Words, CountForm::Short].map(|form| {
                let count = || badge(subagent_count(s, form, size, color));
                let shown = match form {
                    CountForm::Words => count(),
                    CountForm::Short => badge(short_subagent_count(format!("{row_id}-count"), s, size, color)),
                };
                let device = div().whitespace_nowrap().child(device.concat());
                let text = work_sub().child(device).child(count()).children(session_status(s)).into_any_element();
                Form { text, line: sub(Some(shown)) }
            });
            let height = ts(10.5 * LINE).max(BADGE_HEIGHT);
            let room = folder_room(s, ts(10.5), !device.is_empty());
            FirstFit::new(height, room, forms.into()).shrinking().into_any_element()
        } else {
            let members = s.session_group.is_some() && s.group_rows.len() > 1;
            let count = if s.subagent_count > 0 {
                Some(s.subagent_count_label.clone())
            } else {
                members.then(|| s.group_rows.len().to_string())
            };
            sub(count.map(badge)).into_any_element()
        };
        let title = text_with_models(format!("{row_id}-title-models"), &s.name, s);
        work_row(SharedString::from(row_id), index > 0)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .flex_none()
                    .child(ui::client_mark(&s.client, 14., icons))
                    .children(state_glyph(s.activity_state)),
            )
            .child(work_body().child(work_title(title).children(started.map(|d| start_date(index, d)))).child(sub))
            .child(metrics(compact(s.value as f64), cost(s.cost, s.unpriced)))
    }

    /// `.dash-attribution-col` (`renderBreakdown`)
    pub(super) fn render_dashboard_attribution(&mut self, o: &Overview, cx: &mut Context<Self>) -> AnyElement {
        let mode = self.dashboard.breakdown_mode;
        let metric = self.dashboard.breakdown_metric;
        let icons = self.settings.show_tool_icons;
        let metric_seg = ui::seg(
            "dash-bd-metric",
            [(Metric::Tokens, "tokens"), (Metric::Cost, "cost")]
                .into_iter()
                .map(|(m, id)| {
                    SegItem::new(format!("dash-bd-metric-{id}"), t(&format!("dashboard.heatmap.{id}")), metric == m)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.dashboard.breakdown_metric = m;
                            cx.notify();
                        }))
                })
                .collect(),
            SegSize::Sm,
        );
        let mode_seg = ui::seg(
            "dash-bd-mode",
            [
                ("both", "dashboard.breakdown.all"),
                ("client", "dashboard.breakdown.tools"),
                ("model", "dashboard.breakdown.models"),
            ]
            .into_iter()
            .map(|(id, key)| {
                SegItem::new(format!("dash-bd-mode-{id}"), t(key), mode == id).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        this.dashboard.breakdown_mode = id;
                        cx.notify();
                    },
                ))
            })
            .collect(),
            SegSize::Sm,
        );
        let by_cost = metric == Metric::Cost;
        let sorted = |rows: &[UsageRow]| -> Vec<UsageRow> {
            let mut rows = rows.to_vec();
            if by_cost {
                rows.sort_by(|a, b| b.cost.total_cmp(&a.cost).then(b.tokens.cmp(&a.tokens)));
            }
            rows
        };
        let total_cost: f64 = o.tools.iter().map(|r| r.cost).sum();
        let group = |title: &'static str, kind: Axis, rows: Vec<UsageRow>, cx: &mut Context<Self>| -> AnyElement {
            let max_cost = rows.iter().map(|r| r.cost).fold(0f64, f64::max);
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .min_w_0()
                .when(mode == "both", |el| {
                    el.child(
                        div()
                            .mt(px(2.))
                            .mb(px(3.))
                            .text_size(ts(10.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::readable_muted())
                            .child(t(title).to_uppercase()),
                    )
                })
                .child({
                    // `renderBreakdown` + `animateListSnapshot` (dashboard.js:1250).
                    let rows: Vec<UsageRow> = rows.into_iter().take(if mode == "both" { 6 } else { 14 }).collect();
                    let list_key = format!("bd-{}", if kind == Axis::Client { "client" } else { "model" });
                    let keys: Vec<String> = rows.iter().map(|r| r.id.clone()).collect();
                    let motions = super::motion::list(&list_key, &keys);
                    let record_key = list_key.clone();
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .on_children_prepainted(move |bounds, _, _| {
                            super::motion::record_list(&record_key, keys.clone(), &bounds)
                        })
                        .children(rows.into_iter().enumerate().map(|(i, r)| {
                            let m = motions[i];
                            let id = r.id.clone();
                            let (fraction, share) = if by_cost {
                                (
                                    if max_cost > 0. { (r.cost / max_cost) as f32 } else { 0. },
                                    if total_cost > 0. { r.cost / total_cost } else { 0. },
                                )
                            } else {
                                (r.rel_width as f32, r.share)
                            };
                            let color =
                                if kind == Axis::Client { ui::client_color(&r.id) } else { ui::model_color(&r.id) };
                            let mark = if kind == Axis::Client {
                                ui::client_mark(&r.id, 13., icons)
                            } else {
                                ui::model_mark(&r.id, 13., icons)
                            };
                            let meta = r.session_count.map(|c| {
                                if c == 1 {
                                    t("dashboard.tools.sessionMetaOne").to_string()
                                } else {
                                    t_with("dashboard.tools.sessionMeta", &[("count", &c.to_string())]).to_string()
                                }
                            });
                            div()
                                .id(SharedString::from(format!(
                                    "dash-bd-{}-{i}",
                                    if kind == Axis::Client { "client" } else { "model" }
                                )))
                                .test_support()
                                .flex()
                                .items_center()
                                .gap(px(10.))
                                .py(px(7.))
                                .px(px(7.))
                                .mx(px(-7.))
                                .rounded(px(8.))
                                .overflow_hidden()
                                .text_size(ts(12.))
                                .relative()
                                .top(px(m.offset))
                                .opacity(m.opacity)
                                .cursor_pointer()
                                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.dashboard.drawer = Some(Drawer::Attribution { kind, id: id.clone() });
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(7.))
                                        // `.dash-breakdown .dash-bd-row[data-bd-kind]`:
                                        // `minmax(90px, 1.35fr) minmax(48px, 1fr) 82px 44px`
                                        // at every width (dashboard.css:2292).
                                        .flex_grow(1.35)
                                        .flex_shrink(1.)
                                        .flex_basis(px(0.))
                                        .min_w(px(90.))
                                        .whitespace_nowrap()
                                        .opacity(0.92)
                                        .overflow_hidden()
                                        .child(mark)
                                        .child(div().min_w_0().truncate().child(r.label.clone()))
                                        .children(meta.map(|m| {
                                            div()
                                                .flex_none()
                                                .text_size(ts(10.5))
                                                .text_color(theme::readable_muted())
                                                .font_features(tabular_nums())
                                                .child(m)
                                        })),
                                )
                                .child(
                                    div()
                                        .flex_grow(1.)
                                        .flex_shrink(1.)
                                        .flex_basis(px(0.))
                                        .min_w(px(48.))
                                        .h(px(5.))
                                        .rounded_full()
                                        .bg(alpha(theme::overlay_rgb(), 0.06))
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .h_full()
                                                .w(relative(super::motion::bar(
                                                    &format!("{list_key}/{}", r.id),
                                                    fraction.clamp(0., 1.),
                                                )))
                                                .rounded_full()
                                                .bg(ui::display_color(color)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w(px(82.))
                                        .flex_none()
                                        .text_right()
                                        .text_size(ts(11.5))
                                        .opacity(0.88)
                                        .font_features(tabular_nums())
                                        .whitespace_nowrap()
                                        .child(if by_cost {
                                            cost(r.cost, r.unpriced)
                                        } else {
                                            compact(r.tokens as f64)
                                        }),
                                )
                                .child(
                                    div()
                                        .w(px(44.))
                                        .flex_none()
                                        .text_right()
                                        .text_size(ts(11.))
                                        .opacity(0.72)
                                        .font_features(tabular_nums())
                                        .child(share_text(share)),
                                )
                        }))
                })
                .into_any_element()
        };
        let mut body = div().flex().flex_col().gap(px(12.)).min_w_0();
        let empty = o.tools.is_empty() && o.models.is_empty();
        if empty {
            body = body.child(ghost_list(SharedString::default()));
        } else {
            if mode != "model" && !o.tools.is_empty() {
                body = body.child(group("dashboard.breakdown.tools", Axis::Client, sorted(&o.tools), cx));
            }
            if mode != "client" && !o.models.is_empty() {
                body = body.child(group("dashboard.breakdown.models", Axis::Model, sorted(&o.models), cx));
            }
        }
        let summary = if o.accounting == Accounting::Unavailable || empty {
            String::new()
        } else if by_cost {
            cost(o.cost, o.unpriced)
        } else {
            compact(o.tokens as f64)
        };
        ui::glass_card()
            .flex()
            .flex_col()
            .min_h(px(320.))
            .child(
                ui::section_head()
                    .flex_wrap()
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x(px(10.))
                            .min_w_0()
                            .mr_auto()
                            .child(ui::section_title(t("dashboard.breakdown.title")))
                            .child(ui::surface_sub(summary)),
                    )
                    .child(metric_seg)
                    .child(mode_seg),
            )
            .child(body)
            .into_any_element()
    }
}

/// The rows `buildSessionList` makes of `period`. While titles are off they
/// go by project, else by id (`title || projectLabel || sessionId`).
fn session_rows(period: &Period, options: &ListOptions<'_>) -> Vec<SessionRow> {
    let mut rows = tm_core::sessions::list_rows(period, options);
    if !options.titles_enabled {
        tm_core::sessions::name_by_project_or_id(&mut rows, usize::MAX);
    }
    rows
}

/// A device's accounting as a period (totals and per-client tokens).
pub(super) fn device_period(p: &DevicePeriod) -> Period {
    let mut period = Period {
        totals: Totals {
            tokens: p.total_tokens,
            cost_usd: p.cost_usd,
            unpriced: p.unpriced_tokens,
            ..Totals::default()
        },
        ..Period::default()
    };
    for (client, tokens) in &p.clients {
        period.clients.insert(client.clone(), Totals { tokens: *tokens, ..Totals::default() });
    }
    for (client, models) in &p.client_models {
        let map = period.client_models.entry(client.clone()).or_default();
        for (model, tokens) in models {
            map.insert(model.clone(), Totals { tokens: *tokens, ..Totals::default() });
            period.models.entry(model.clone()).or_default().tokens += tokens;
        }
    }
    period
}

/// A device's token components, when its record has them.
pub(super) fn device_anatomy(p: &DevicePeriod) -> Option<AnatomyInput> {
    p.has_token_components().then_some(AnatomyInput {
        total: p.total_tokens,
        cache_read: p.cache_read_tokens,
        cache_write: p.cache_write_tokens,
        output: p.output_tokens,
        unclassified: p.unclassified_tokens,
        input: p.input_tokens,
    })
}

/// `shareText(share)`
pub(super) fn share_text(share: f64) -> String {
    if !share.is_finite() || share <= 0. {
        return "—".into();
    }
    let pct = share * 100.;
    if pct < 0.1 {
        "<0.1%".into()
    } else if pct < 10. {
        format!("{pct:.1}%")
    } else {
        format!("{}%", pct.round())
    }
}

/// `.dash-session-row` / `.dash-device-row`: lead, body, metrics.
fn work_row(id: SharedString, divided: bool) -> ui::IconButton {
    div()
        .id(id)
        .test_support()
        .relative()
        .flex()
        .items_center()
        .gap(px(10.))
        .py(px(7.))
        .px(px(8.))
        .mx(px(-8.))
        .rounded(px(9.))
        .cursor_pointer()
        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)))
        .when(divided, |el| el.child(divider()))
}

/// `.dash-session-row + .dash-session-row::before`
fn divider() -> Div {
    div().absolute().top_0().left(px(8.)).right(px(8.)).h(px(1.)).bg(theme::row_divider())
}

fn work_body() -> Div {
    div().flex_1().min_w_0().flex().flex_col().gap(px(3.))
}

/// `.dash-session-title`
fn work_title(text: impl IntoElement) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(6.))
        .min_w_0()
        .text_size(ts(12.))
        .font_weight(FontWeight::MEDIUM)
        .child(div().min_w_0().truncate().child(text))
}

/// The start of a session whose title repeats, after the title.
fn start_date(index: usize, started: &StartDate) -> impl IntoElement + use<> {
    let note = t_with("dashboard.sessions.rsStartedAt", &[("time", &session_dates::full_date(started.at))]);
    let date = div()
        .id(SharedString::from(format!("dash-session-date-{index}")))
        .flex_none()
        .whitespace_nowrap()
        .text_size(ts(10.5))
        .font_weight(FontWeight::NORMAL)
        .text_color(theme::readable_muted())
        .font_features(tabular_nums())
        .child(started.label.clone());
    with_tooltip(date, vec![Entry::full(note)], None, false).test_support()
}

/// `.dash-session-sub`
fn work_sub() -> Div {
    div().flex().items_center().gap(px(5.)).min_w_0().text_size(ts(10.5)).text_color(theme::readable_muted())
}

/// `.dash-project-line`
fn line() -> Div {
    div().flex().items_center().justify_between().gap(px(10.)).min_w_0()
}

/// What a session's line ends with: how full its context window is, or how
/// long its prompt cache lasts.
fn session_status(s: &SessionRow) -> Option<Div> {
    let Some(c) = &s.context else {
        return s.prompt_cache.map(|(_, _, minutes)| {
            badge(t_with("session.cacheEstimate", &[("minutes", &minutes.to_string())]))
                .text_color(theme::success())
                .bg(alpha(0x34d399, 0.14))
        });
    };
    let filled = relative(super::motion::bar(&format!("ctx/{}", s.key), (c.percent_used.min(100) as f32) / 100.));
    let bar = div()
        .w(px(22.))
        .h(px(3.))
        .rounded_full()
        .bg(alpha(theme::overlay_rgb(), 0.1))
        .child(div().h_full().w(filled).rounded_full().bg(theme::readable_muted()));
    let percent = div().text_size(ts(10.)).child(format!("{}%", c.percent_used));
    Some(div().flex().items_center().gap(px(4.)).flex_none().child(bar).child(percent))
}

const BADGE_HEIGHT: Pixels = px(15.);

/// `.dash-session-badge`
fn badge(content: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(5.))
        .h(BADGE_HEIGHT)
        .rounded_full()
        .text_size(ts(9.5))
        .bg(alpha(theme::overlay_rgb(), 0.06))
        .child(content)
}

/// `.dash-live-chip`
fn live_chip(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(4.5))
        .pl(px(5.5))
        .pr(px(6.5))
        .py(px(1.))
        .rounded_full()
        .text_size(ts(9.5))
        .font_weight(FontWeight::MEDIUM)
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.11))
        .bg(alpha(theme::overlay_rgb(), 0.04))
        .child(div().size(px(4.5)).rounded_full().bg(theme::success()))
        .child(text.into())
}

fn row_tokens(text: String) -> Div {
    div().flex_none().text_size(ts(12.)).font_weight(FontWeight::SEMIBOLD).font_features(tabular_nums()).child(text)
}

fn row_cost(text: String) -> Div {
    div().flex_none().text_size(ts(10.5)).text_color(theme::readable_muted()).font_features(tabular_nums()).child(text)
}

/// `.dash-session-metrics`
fn metrics(tokens: String, cost: String) -> Div {
    div().flex().flex_col().items_end().gap(px(2.)).flex_none().child(row_tokens(tokens)).child(row_cost(cost))
}

/// A work-panel list with `animateListSnapshot` motion (dashboard.js:2286,
/// 2382, 2476): the container records row tops, each row slides / fades in
/// its own wrapper.
fn motion_list(list_key: &str, keys: Vec<String>, rows: Vec<AnyElement>) -> AnyElement {
    let motions = super::motion::list(list_key, &keys);
    let record_key = list_key.to_string();
    div()
        .flex()
        .flex_col()
        .on_children_prepainted(move |bounds, _, _| super::motion::record_list(&record_key, keys.clone(), &bounds))
        .children(
            rows.into_iter()
                .zip(motions)
                .map(|(row, m)| div().relative().top(px(m.offset)).opacity(m.opacity).child(row)),
        )
        .into_any_element()
}

/// `.dash-project-bar` with a gradient fill (`barBackground`); the fill
/// grows from its old width (`.dash-project-bar-fill`).
fn project_bar(key: &str, fraction: f32, stops: Vec<(Rgba, f32)>) -> Div {
    let fraction = super::motion::bar(key, fraction.clamp(0., 1.));
    let fill = div().h_full().w(relative(fraction)).rounded_full().overflow_hidden().flex();
    let fill = if stops.len() <= 1 {
        fill.bg(stops.first().map(|s| s.0).unwrap_or(theme::accent()))
    } else {
        // Hard stops: each share takes its slice of the bar.
        let mut segs = Vec::new();
        for (i, (color, start)) in stops.iter().enumerate() {
            let end = stops.get(i + 1).map(|s| s.1).unwrap_or(100.);
            segs.push(div().h_full().w(relative(((end - start) / 100.).max(0.))).bg(*color));
        }
        fill.children(segs)
    };
    div()
        .mt(px(1.))
        .w_full()
        .h(px(3.5))
        .rounded_full()
        .bg(alpha(theme::overlay_rgb(), 0.06))
        .overflow_hidden()
        .child(fill)
}

/// `clientMarksHtml(marks, { shares })`: up to three marks, then `+N`.
pub(super) fn client_marks(marks: &[(String, Option<f64>)], icons: bool, shares: bool) -> Div {
    let extra = marks.len().saturating_sub(3);
    div()
        .flex()
        .items_center()
        .gap(px(if shares { 7. } else { 4. }))
        .min_w_0()
        .children(marks.iter().take(3).map(|(id, share)| {
            div().flex().items_center().gap(px(3.)).flex_none().child(ui::client_mark(id, 11., icons)).when(
                shares,
                |el| {
                    el.children(share.map(|s| {
                        div().text_size(ts(10.)).font_features(tabular_nums()).child(format!("{}%", (s * 100.).round()))
                    }))
                },
            )
        }))
        .when(extra > 0, |el| el.child(div().text_size(ts(10.)).child(format!("+{extra}"))))
}

/// `sessionStateIconHtml(activityState)`
fn state_glyph(state: ActivityState) -> Option<AnyElement> {
    match state {
        ActivityState::Running => Some(
            svg()
                .path(crate::assets::ui_icon("actions", "spinner"))
                .size(px(10.))
                .text_color(theme::text())
                .opacity(0.8)
                .into_any_element(),
        ),
        ActivityState::Waiting => Some(
            svg()
                .path(crate::assets::ui_icon("actions", "circle-pause"))
                .size(px(10.))
                .text_color(theme::yellow())
                .into_any_element(),
        ),
        _ => None,
    }
}

/// `ghostListHtml(kind)` with the reason in place of rows.
fn ghost_list(reason: SharedString) -> AnyElement {
    div()
        .relative()
        .flex()
        .flex_col()
        .children((0..4).map(|i| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(7.))
                .min_h(px(46.))
                .opacity(1. - i as f32 * 0.18)
                .child(ui::ghost_bar(14., 14.))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .child(ui::ghost_bar(120., 9.))
                        .child(ui::ghost_bar(80., 7.)),
                )
                .child(ui::ghost_bar(38., 9.))
        }))
        .when(!reason.is_empty(), |el| {
            el.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(ts(11.5))
                    .text_color(theme::readable_muted())
                    .child(reason),
            )
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn hidden_titles_leave_the_project_or_the_id() {
        use tm_core::usage::{Session, Totals};
        let session = |id: &str, project: &str, parent: &str| Session {
            client: "claude".into(),
            session_id: id.into(),
            title: "Secret plan".into(),
            project_label: project.into(),
            totals: Totals { tokens: 10, ..Default::default() },
            last_active_ms: Some(if parent.is_empty() { 50 } else { 40 }),
            meta: tm_core::sessions::SessionMeta { parent_session_id: parent.into(), ..Default::default() },
            ..Default::default()
        };
        let id = "4f9fbdae-1a90-47b0-a8ef-8e7a23c18bdf";
        let mut period = Period::default();
        for s in [session("main", "app", ""), session("agent-1", "", "main"), session(id, "", "")] {
            period.sessions.insert(format!("claude:{}", s.session_id), s);
        }
        let mut options =
            ListOptions::new(tm_core::sessions::Clock { now_ms: 100, utc_offset_secs: 0 }, SortOrder::Newest);
        let names = |rows: &[SessionRow]| {
            let mut names: Vec<String> = rows.iter().map(|r| r.name.clone()).collect();
            names.sort();
            names
        };
        assert_eq!(names(&session_rows(&period, &options)), ["Secret plan"; 2]);
        options.titles_enabled = false;
        let rows = session_rows(&period, &options);
        assert_eq!(names(&rows), [id, "app"]);
        let group = rows.iter().find(|r| r.subagent_group).unwrap();
        assert_eq!(names(&group.group_rows), ["agent-1", "app"]);
        assert_eq!(active_workspace(&rows.iter().collect::<Vec<_>>()), id, "no title on the device card either");
    }

    #[::core::prelude::v1::test]
    fn synced_accounting_status() {
        let now = 1_800_000_000_000;
        let row = |ends: i64, all: u64| {
            json!({
                "deviceId": "a",
                "periodWindows": { "today": { "endsAt": iso(ends) } },
                "periods": { "today": { "totalTokens": 5 }, "allTime": { "totalTokens": all } },
            })
        };
        fn iso(ms: i64) -> String {
            chrono::DateTime::from_timestamp_millis(ms).unwrap().to_rfc3339()
        }
        assert_eq!(synced_accounting(&row(now + 1000, 9), "today", None, now), Accounting::Ready);
        assert_eq!(synced_accounting(&row(now - 1000, 9), "today", None, now), Accounting::Unavailable);
        assert_eq!(synced_accounting(&row(now - 1000, 9), "allTime", None, now), Accounting::Ready);
        // Ranges: no History, no row, no usage, partial.
        assert_eq!(synced_accounting(&row(0, 9), "range", None, now), Accounting::Unavailable);
        assert_eq!(synced_accounting(&row(0, 9), "range", Some(&[]), now), Accounting::Unavailable);
        assert_eq!(synced_accounting(&row(0, 0), "range", Some(&[]), now), Accounting::Ready);
        let rows = [json!({ "deviceId": "a", "period": { "accountingStatus": "partial" } })];
        assert_eq!(synced_accounting(&row(0, 9), "range", Some(&rows), now), Accounting::Partial);
    }

    #[::core::prelude::v1::test]
    fn active_workspace_is_the_latest_session() {
        let s = |project: &str, name: &str, at: i64| SessionRow {
            project_label: project.into(),
            name: name.into(),
            sort_time: at,
            ..Default::default()
        };
        let rows = [s("old", "", 1), s("", "titled", 9), s("mid", "", 5)];
        assert_eq!(active_workspace(&rows.iter().collect::<Vec<_>>()), "titled");
        assert_eq!(active_workspace(&[]), "");
        // The card's project skips untitled sessions and prefers live ones.
        assert_eq!(card_project(&rows), "mid");
        let mut rows = rows;
        rows[0].activity_state = ActivityState::Running;
        assert_eq!(card_project(&rows), "old");
    }
}
