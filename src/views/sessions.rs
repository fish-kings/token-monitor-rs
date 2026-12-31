//! Sessions view, the session group page and Session Details (upstream
//! `renderer/sessionRows.js`, `sessionToolFilter.js`, `breakdownSearch.js`,
//! `sessionDetail.js` and the session parts of `renderer/app.js`:
//! `renderRows`, `updateRow`, `updateRowContext`, `updateRowLive`,
//! `renderSessionToolSubtotal`, `renderSessionPager`,
//! `renderSessionGroupDetail`, `sessionGroupRunNode`, `renderSessionDetail`,
//! `exchangeNode`, `turnNode`, `sessionDetailGhostNodes`).
//!
//! Pure presentation rules live in `tm_core::sessions`; transcript reading in
//! `tm_collector::session_detail`; live evidence (turn state, context,
//! prompt cache) in `tm_collector::session_activity`. This file draws them.
//!
//! `sessionContextMetric` and `sessionTitlesEnabled` are read from
//! `settings.home` (the Main inspector's Sessions rows, M11).

use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::session_context::{ContextPart, SessionContext, read_session_context};
use tm_collector::session_detail::{self as detail_api, DetailPeriod, ExchangeRow, SessionDetail, TurnRow};
use tm_core::session_live::{ActivityState, ContextReading, LiveFactsMap};
use tm_core::sessions::{self as rules, Clock, ListOptions, RowKind, SessionRow, SortOrder};
use tm_core::usage::{Period, Session, Totals};
use tm_core::{PeriodKind, catalog, format};

use crate::app::{DataState, TokenMonitor};
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::{empty_message, tabular_nums, vendor_fill};
use crate::views::limits::nodes::Entry;
use crate::views::limits::render::with_tooltip;
use crate::views::session_links::{
    CopiedLink, CountForm, FirstFit, Form, folder_room, line_with, models, short_subagent_count, subagent_count,
    trailing_folder, trailing_id,
};

/// How often the live evidence is re-read while a session surface is open.
const LIVE_READ_MS: u64 = 2000;
/// `SESSION_DETAIL_GHOST_ROWS`
const DETAIL_GHOST_ROWS: usize = 4;

/// The page Sessions is showing over its list (`state.openSession`): a
/// session's Details or a group page.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenSession {
    /// The `Period.sessions` key, or a group row's key.
    pub key: String,
    pub period: PeriodKind,
    /// A group page (`renderSessionGroupDetail`).
    pub group: bool,
    /// The page a member's Details returns to (`returnTo`): its group page,
    /// or the main session whose subagents folder it was opened from.
    pub return_to: Option<Box<OpenSession>>,
    /// A group run's model/time heading (`request.title`).
    pub heading: Option<String>,
    /// Named-group members follow the session's own title.
    pub title_follows: bool,
    /// A subagent counted inside the session it was opened from: the period
    /// has no row for it.
    pub nested: Option<Box<Session>>,
}

/// One Details transcript read (`state.openSession.detail`).
struct DetailLoad {
    key: String,
    period: PeriodKind,
    loading: bool,
    detail: Option<SessionDetail>,
    _task: Option<Task<()>>,
}

/// One transcript read (`readSessionDetailForPlatform`), for Session Details
/// and the Dashboard's session drawer.
pub(crate) struct TranscriptRequest {
    /// The accounting entry, when there is one.
    session: Option<Session>,
    client: String,
    id: String,
    period: DetailPeriod,
    listed_subagents: HashSet<String>,
    antigravity_roots: Vec<PathBuf>,
    /// `None`: demo data, which names no transcripts.
    tokscale: Option<Arc<tm_collector::Tokscale>>,
    roots: Option<tm_collector::session_activity::Roots>,
    home: Option<PathBuf>,
    data_dir: Option<PathBuf>,
}

impl TranscriptRequest {
    /// The conversation, and the subagents counted inside a Claude session.
    /// Reads the transcripts: never on the UI thread.
    pub(crate) fn read_detail(&self) -> SessionDetail {
        if self.tokscale.is_none() {
            return self.session.as_ref().map(demo_detail).unwrap_or_default();
        }
        let cost = self.session.as_ref().map_or(0.0, |s| s.totals.cost_usd);
        self.with_env(|env| detail_api::read_session_detail_with(env, &self.client, &self.id, &self.period, cost))
            .unwrap_or_default()
    }

    /// What fills the session's context window; `None` without a record of
    /// it. Reads the transcript: never on the UI thread.
    pub(crate) fn read_context(&self) -> Option<SessionContext> {
        if self.tokscale.is_none() {
            return self.session.as_ref().and_then(demo_context);
        }
        self.with_env(|env| read_session_context(env, &self.client, &self.id)).flatten()
    }

    fn with_env<R>(&self, read: impl FnOnce(&detail_api::DetailEnv<'_>) -> R) -> Option<R> {
        // Codex Dots requests are priced per model from the catalog.
        let cancel = tm_collector::subprocess::CancelToken::new();
        let price = |model: &str| {
            let tokscale = self.tokscale.as_ref()?;
            let p = tm_collector::pricing::lookup_model_pricing(tokscale, model, &cancel).ok()??;
            Some(tm_collector::codex_dots::Rates {
                input: p.input_cost_per_token,
                cache_read: p.cache_read_input_token_cost,
                cache_write: p.cache_creation_input_token_cost,
                output: p.output_cost_per_token,
            })
        };
        let reasonix_ref = self.session.as_ref().map(|s| s.meta.session_ref.as_str()).filter(|r| !r.is_empty());
        Some(read(&detail_api::DetailEnv {
            roots: self.roots.as_ref()?,
            home: self.home.as_deref()?,
            data_dir: self.data_dir.as_deref(),
            price: Some(&price),
            antigravity_roots: &self.antigravity_roots,
            reasonix_ref,
            listed_subagents: &self.listed_subagents,
        }))
    }
}

#[derive(Default)]
pub struct SessionsState {
    /// `state.sessionSort`
    pub sort: SortOrder,
    /// `breakdownSearch` expanded state and committed query.
    pub search_open: bool,
    pub query: String,
    search_input: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    /// `state.sessionToolFilter` (None = All).
    pub tool_filter: Option<String>,
    /// `state.sessionPage`
    pub page: usize,
    pub open_session: Option<OpenSession>,
    /// The id the copy button last copied (shows ✓ until the page changes).
    copied: Option<String>,
    /// The folder or id last copied from a row, here or on the dashboard.
    pub(crate) copied_link: CopiedLink,
    /// Live session evidence by key (shared with Home).
    pub live: Rc<LiveFactsMap>,
    live_reading: bool,
    live_read_at: Option<Instant>,
    /// The pending repaint for the next state change (`nextChangeAt`).
    status_wake: Option<(i64, Task<()>)>,
    detail: Option<DetailLoad>,
    /// `state.detailSort === 'tokens'`
    detail_by_tokens: bool,
    /// Expanded exchanges on the open Details page.
    expanded: HashSet<String>,
    /// Whether the open main session's subagents folder is unfolded; it stays
    /// so while one of its subagents is open.
    folder_open: bool,
    /// `reasonixSessionList` (`app.js:3649`): native Reasonix rows.
    reasonix: Option<ReasonixList>,
}

/// One `listReasonixSessions` read, keyed by All Time start and local day.
struct ReasonixList {
    key: String,
    sessions: Option<Rc<tm_collector::session_metadata::reasonix::NativeSessions>>,
    _task: Option<Task<()>>,
}

/// The local UTC offset for clock labels.
fn utc_offset_secs() -> i32 {
    chrono::Local::now().offset().local_minus_utc()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn clock() -> Clock {
    Clock { now_ms: now_ms(), utc_offset_secs: utc_offset_secs() }
}

/// The rows the list shows, plus what the chrome around it needs.
struct ListModel {
    /// Rows after the tool filter and search, before paging.
    rows: Vec<SessionRow>,
    /// Tools offered by the filter strip (empty = hidden).
    tools: Vec<String>,
    /// Rows before search, for the subtotal fallback.
    tool_rows: Vec<SessionRow>,
}

/// `setSessionTooltip`: the context size, then the cache estimate.
fn status_tooltip(context: Option<&ContextReading>, cache_minutes: Option<i64>) -> Vec<Entry> {
    let mut entries = Vec::new();
    if let Some(c) = context.filter(|c| c.context_tokens > 0 && c.context_window > 0) {
        entries.push(Entry::full(format!(
            "{} / {}",
            tm_core::device::compact_tokens(c.context_tokens),
            tm_core::device::compact_tokens(c.context_window)
        )));
    }
    if let Some(minutes) = cache_minutes {
        entries.push(Entry::full(t_with("session.cacheEstimateTooltip", &[("minutes", &minutes.to_string())])));
    }
    entries
}

impl TokenMonitor {
    /// Re-read live session evidence at most every [`LIVE_READ_MS`]
    /// (`refreshSessionActivity` + the transcript turn readers).
    pub(crate) fn refresh_session_live(&mut self, cx: &mut Context<Self>) {
        let state = &self.sessions;
        if state.live_reading || state.live_read_at.is_some_and(|at| at.elapsed() < Duration::from_millis(LIVE_READ_MS))
        {
            return;
        }
        // Demo data names no real transcripts.
        if self.tokscale.is_none() {
            return;
        }
        let Some(roots) = tm_collector::session_activity::Roots::from_env() else { return };
        let mut seen = HashSet::new();
        let queries: Vec<tm_collector::session_activity::SessionQuery> = [PeriodKind::Today, PeriodKind::Month]
            .into_iter()
            .chain(std::iter::once(self.period))
            .flat_map(|kind| self.summary.period(kind).sessions.iter())
            .filter(|(key, s)| {
                !s.archived
                    && tm_core::session_live::is_session_activity_client(&s.client)
                    && seen.insert((*key).clone())
            })
            .map(|(key, s)| tm_collector::session_activity::SessionQuery {
                key: key.clone(),
                client: s.client.clone(),
                session_id: s.session_id.clone(),
                last_used_ms: s.last_active_ms.or(s.first_active_ms).unwrap_or(0),
            })
            .collect();
        self.sessions.live_reading = true;
        self.sessions.live_read_at = Some(Instant::now());
        let now = now_ms();
        let task = cx
            .background_executor()
            .spawn(async move { tm_collector::session_activity::read_live_facts(&roots, &queries, now) });
        cx.spawn(async move |this, cx| {
            let facts = task.await;
            this.update(cx, |this, cx| {
                this.sessions.live_reading = false;
                if *this.sessions.live != facts {
                    this.sessions.live = Rc::new(facts);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Repaint when a session's state changes on its own (a running window
    /// or lease ends, a cache minute ticks: `nextSessionStatusChangeAt`),
    /// and keep the live evidence fresh while the surface is shown.
    pub(crate) fn schedule_session_status(&mut self, next_at: i64, cx: &mut Context<Self>) {
        let now = now_ms();
        let live_at = if self.tokscale.is_some() { now + LIVE_READ_MS as i64 } else { 0 };
        let at = [next_at, live_at].into_iter().filter(|v| *v > now).min().unwrap_or(0);
        if at == 0 {
            self.sessions.status_wake = None;
            return;
        }
        if self.sessions.status_wake.as_ref().is_some_and(|(pending, _)| *pending <= at && *pending > now) {
            return;
        }
        let delay = Duration::from_millis((at - now).max(16) as u64);
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            this.update(cx, |this, cx| {
                this.sessions.status_wake = None;
                cx.notify();
            })
            .ok();
        });
        self.sessions.status_wake = Some((at, task));
    }

    fn session_list_options(&self) -> ListOptions<'_> {
        let mut options = ListOptions::new(clock(), self.sessions.sort);
        options.live = &self.sessions.live;
        options.history = vec![&self.summary.today, &self.summary.month, &self.summary.all_time];
        options.titles_enabled = self.settings.home.session_titles_enabled;
        options
    }

    /// `renderRows` for the session breakdown.
    /// Whether Reasonix is a tracked client (`clientRowTracked('reasonix')`).
    fn reasonix_tracked(&self) -> bool {
        self.settings.collect.clients.iter().any(|c| c == "reasonix")
    }

    /// Whether Grok is tracked: its native rows are the former Cursor CLI
    /// chats (Cursor merged into Grok, user decision).
    fn grok_tracked(&self) -> bool {
        self.settings.collect.clients.iter().any(|c| c == "grok")
    }

    /// Whether any native row source is tracked.
    fn natives_tracked(&self) -> bool {
        self.reasonix_tracked() || self.grok_tracked()
    }

    /// `loadReasonixSessionList`: read Reasonix's native sessions once per
    /// All Time start and local day, while Sessions shows an accounting period.
    fn load_reasonix_list(&mut self, cx: &mut Context<Self>) {
        if !self.natives_tracked() || self.tokscale.is_none() {
            self.sessions.reasonix = None;
            return;
        }
        if self.period.is_range() || self.sessions.open_session.is_some() {
            return;
        }
        let since = self.settings.collect.all_time_since.clone();
        let (reasonix, grok) = (self.reasonix_tracked(), self.grok_tracked());
        let key = format!("{since}|{}|{reasonix}|{grok}", chrono::Local::now().date_naive());
        if self.sessions.reasonix.as_ref().is_some_and(|r| r.key == key) {
            return;
        }
        let Some(home) =
            std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(std::path::PathBuf::from)
        else {
            return;
        };
        let now = now_ms();
        let task = cx.background_executor().spawn(async move {
            use tm_collector::session_metadata::{cursor_chats, reasonix};
            let mut natives = if reasonix {
                reasonix::read_native_sessions(&home, &since, now)
            } else {
                reasonix::NativeSessions::default()
            };
            if grok {
                let chats = cursor_chats::read_native_sessions(&home, &since, now);
                natives.today.extend(chats.today);
                natives.month.extend(chats.month);
                natives.all_time.extend(chats.all_time);
            }
            natives
        });
        let key_owned = key.clone();
        let wait = cx.spawn(async move |this, cx| {
            let sessions = task.await;
            this.update(cx, |this, cx| {
                if let Some(list) = this.sessions.reasonix.as_mut()
                    && list.key == key_owned
                {
                    list.sessions = Some(Rc::new(sessions));
                    cx.notify();
                }
            })
            .ok();
        });
        self.sessions.reasonix = Some(ReasonixList { key, sessions: None, _task: Some(wait) });
    }

    /// The current period's native Reasonix rows.
    fn reasonix_sessions(&self) -> Option<Rc<tm_collector::session_metadata::reasonix::NativeSessions>> {
        self.natives_tracked().then(|| self.sessions.reasonix.as_ref()?.sessions.clone()).flatten()
    }

    fn native_for_period(
        natives: &tm_collector::session_metadata::reasonix::NativeSessions,
        period: PeriodKind,
    ) -> Option<&std::collections::BTreeMap<String, Session>> {
        match period {
            PeriodKind::Today => Some(&natives.today),
            PeriodKind::Month => Some(&natives.month),
            PeriodKind::AllTime => Some(&natives.all_time),
            _ => None,
        }
    }

    /// The accounting period the list reads.
    fn listed_period(&self) -> Period {
        let mut period = self.aliased_period().into_owned();
        self.fill_nested_subagents(self.period, &mut period);
        period
    }

    /// A synced period does not carry how many subagents are counted inside a
    /// session: this device's own reading of `kind` has it for its own.
    pub(crate) fn fill_nested_subagents(&self, kind: PeriodKind, period: &mut Period) {
        if !self.sync.active() {
            return;
        }
        let own = if kind.is_range() { self.native_range(kind) } else { Some(self.summary.period(kind)) };
        if let (Some(own), Some(device)) = (own, self.local_device_id()) {
            nested_subagents_from(own, &device, period);
        }
    }

    fn sessions_list_model(&mut self) -> ListModel {
        let period = self.listed_period();
        let natives = self.reasonix_sessions();
        let mut options = self.session_list_options();
        options.native_sessions = natives.as_deref().and_then(|n| Self::native_for_period(n, self.period));
        let rows = rules::list_rows(&period, &options);
        drop(options);
        let tools = rules::tool_filter_clients(&rows);
        // `sessionToolFilter.render`: a filter whose tool left the list resets.
        if let Some(filter) = &self.sessions.tool_filter
            && !tools.contains(filter)
        {
            self.sessions.tool_filter = None;
            self.sessions.page = 0;
        }
        let tool_rows = rules::filter_by_tool(rows, self.sessions.tool_filter.as_deref());
        let query = if self.sessions.search_open { self.sessions.query.trim().to_string() } else { String::new() };
        let rows = rules::filter_by_query(tool_rows.clone(), &query);
        ListModel { rows, tools, tool_rows }
    }

    pub(crate) fn render_sessions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.refresh_session_live(cx);
        self.load_reasonix_list(cx);
        let next = rules::next_status_change_at(self.current_period(), &self.sessions.live, now_ms());
        self.schedule_session_status(next, cx);
        if let Some(open) = self.sessions.open_session.clone() {
            return if open.group { self.render_session_group(&open, cx) } else { self.render_session_detail(cx) };
        }
        let model = self.sessions_list_model();
        let page = rules::page(model.rows.len(), self.sessions.page, rules::PAGE_SIZE);
        self.sessions.page = page.page;
        let query = self.sessions.query.trim().to_string();

        let list: AnyElement = if model.rows.is_empty() {
            if self.sessions.search_open && !query.is_empty() {
                self.render_search_empty(&query, cx)
            } else {
                empty_message(t(match self.data {
                    DataState::Loading => self.usage_pending_key(),
                    _ => "home.noSessions",
                }))
            }
        } else {
            let max = model.rows.iter().map(|r| r.value).max().unwrap_or(0);
            let visible = model.rows[page.range()].to_vec();
            // `.shell.session-mode .breakdown`
            div()
                .id("breakdown")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .overflow_y_scroll()
                .mt(px(-5.))
                .mx(px(-6.))
                .pt(px(5.))
                .pl(px(6.))
                .pr(px(8.))
                .children(
                    visible
                        .into_iter()
                        .enumerate()
                        .map(|(i, row)| self.render_session_row(page.start + i, row, max, None, cx))
                        .collect::<Vec<_>>(),
                )
                .into_any_element()
        };

        let subtotal = self
            .sessions
            .tool_filter
            .clone()
            .map(|client| self.render_tool_subtotal(&client, &model.tool_rows).into_any_element());

        div()
            .id("sessions")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(self.sessions.search_open, |el| el.child(self.render_search_host(cx)))
            .children(subtotal)
            .child(list)
            .when(!model.tools.is_empty(), |el| el.child(self.render_tool_filter(&model.tools, cx)))
            .when(page.paginated, |el| el.child(self.render_pager(page, cx)))
            .into_any_element()
    }

    /// Open a session's Details and start reading its transcript.
    fn open_session_detail(&mut self, open: OpenSession, cx: &mut Context<Self>) {
        self.sessions.copied = None;
        self.sessions.expanded.clear();
        let period = open.period;
        let key = open.key.clone();
        self.sessions.open_session = Some(open);
        self.load_session_detail(&key, period, cx);
        cx.notify();
    }

    /// What reading the transcript of `key` takes, gathered here so the read
    /// can run off the UI thread. `data` is the accounting `kind` shows and
    /// `session` the session's entry in it.
    pub(crate) fn transcript_request(
        &self,
        key: &str,
        kind: PeriodKind,
        data: &Period,
        session: Option<Session>,
    ) -> TranscriptRequest {
        let (client, id) = match &session {
            Some(s) => (s.client.clone(), s.session_id.clone()),
            None => {
                let (c, id) = key.split_once(':').unwrap_or(("", key));
                (c.to_string(), id.to_string())
            }
        };
        TranscriptRequest {
            client,
            id,
            period: match kind {
                PeriodKind::Today => DetailPeriod::Today,
                PeriodKind::Month => DetailPeriod::Month,
                PeriodKind::AllTime => DetailPeriod::Total,
                range => match self.summary.range_windows.get(&range) {
                    Some((start, end)) => DetailPeriod::Range(start.clone(), end.clone()),
                    None => DetailPeriod::Total,
                },
            },
            listed_subagents: [data, &self.summary.all_time]
                .into_iter()
                .flat_map(|p| p.sessions.values())
                .filter(|s| s.client == "claude" && s.session_id.starts_with("agent-"))
                .map(|s| s.session_id.clone())
                .collect(),
            antigravity_roots: tm_collector::scan_paths::normalize_custom_scan_paths(&self.settings.custom_scan_paths)
                .into_iter()
                .filter(|(client, _)| client == "antigravity")
                .flat_map(|(_, dirs)| dirs.into_iter().map(PathBuf::from))
                .collect(),
            tokscale: self.tokscale.clone(),
            roots: tm_collector::session_activity::Roots::from_env(),
            home: std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from),
            data_dir: crate::settings::shared_data_dir(),
            session,
        }
    }

    /// `openSessionDetail` → `readSessionDetailForPlatform` off the UI thread.
    fn load_session_detail(&mut self, key: &str, period: PeriodKind, cx: &mut Context<Self>) {
        let data = self.current_period();
        let session = data
            .sessions
            .get(key)
            .cloned()
            .or_else(|| {
                let natives = self.reasonix_sessions()?;
                Self::native_for_period(&natives, period)?.get(key).cloned()
            })
            .or_else(|| self.sessions.open_session.as_ref()?.nested.as_deref().cloned());
        let request = self.transcript_request(key, period, data, session);
        let task = cx.background_executor().spawn(async move { request.read_detail() });
        let key_owned = key.to_string();
        let wait = cx.spawn(async move |this, cx| {
            let detail = task.await;
            this.update(cx, |this, cx| {
                if let Some(load) = this.sessions.detail.as_mut()
                    && load.key == key_owned
                {
                    load.loading = false;
                    load.detail = Some(detail);
                    cx.notify();
                }
            })
            .ok();
        });
        self.sessions.detail =
            Some(DetailLoad { key: key.to_string(), period, loading: true, detail: None, _task: Some(wait) });
    }

    fn close_session_page(&mut self, cx: &mut Context<Self>) {
        self.sessions.copied = None;
        self.sessions.detail = None;
        self.sessions.expanded.clear();
        self.sessions.open_session = self.sessions.open_session.take().and_then(|o| o.return_to).map(|page| *page);
        cx.notify();
    }

    /// `.row.session-row` (and `.session-group-run` inside a group page or a
    /// subagents folder, with the page its Details return to).
    fn render_session_row(
        &self,
        index: usize,
        row: SessionRow,
        max: u64,
        group: Option<(&OpenSession, bool)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let interactive = row.interactive();
        let vendor = catalog::client(&row.client);
        let fill = vendor_fill(&row.client);
        let shows_icon = vendor.is_some() && self.settings.show_tool_icons;
        let fraction = rules::bar_fraction(row.value, max);
        let group_tag = group.map_or("session-row", |_| "session-group-run");
        let group_name: SharedString = format!("{group_tag}-{index}").into();
        let now = now_ms();

        // `.row-mark`: the tool's icon, or a coloured dot without one.
        let vendor = vendor.filter(|_| self.settings.show_tool_icons);
        let mark_size = px(if vendor.is_some() { 11. } else { 8. });
        let mark = match vendor {
            Some(v) => svg()
                .path(brand_icon(v.icon))
                .size(mark_size)
                .mt(px(2.))
                .flex_none()
                .text_color(theme::text())
                .into_any_element(),
            None => div().size(mark_size).mt(px(3.)).flex_none().rounded_full().bg(fill).into_any_element(),
        };
        // `.row-activity` / `.row-device` / `.row-detail` (`bindHoverMarquee`).
        let line = |key: &str, text: String| {
            crate::shell::marquee(format!("{group_tag}-{index}-{key}"), text)
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::muted())
                .min_w_0()
        };

        // `updateRow`'s model / effort metadata node inside the title or
        // subtitle (`sessionModelMetadataNode`).
        let metadata_label = row.model_metadata_label();
        let has_metadata = row.model_tooltip.len() > 1 || row.shown_effort().is_some();
        let subtitle_text = row.display_subtitle(!shows_icon);
        let subtitle_shows_model =
            has_metadata && !metadata_label.is_empty() && subtitle_text.ends_with(&metadata_label);
        let title_shows_model =
            has_metadata && !metadata_label.is_empty() && !subtitle_shows_model && row.name.ends_with(&metadata_label);
        let id_base = format!("{group_tag}-{index}");
        let with_metadata = |text: &str, id: &str| -> AnyElement {
            let start = text.len() - metadata_label.len();
            let model_el = models(format!("{id}-models"), &row.model_label, &row.model_tooltip);
            div()
                .flex()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(text[..start].to_string())
                .when(!row.model_label.is_empty(), |el| el.child(model_el))
                .when_some(row.shown_effort().map(str::to_string), |el, effort| {
                    el.when(!row.model_label.is_empty(), |el| el.child(" · ")).child(effort)
                })
                .into_any_element()
        };
        let title_el: AnyElement = if title_shows_model {
            div()
                .text_color(theme::text())
                .min_w_0()
                .child(with_metadata(&row.name, &format!("{id_base}-title")))
                .into_any_element()
        } else {
            // `.row-title` (`bindHoverMarquee`)
            crate::shell::marquee(format!("{id_base}-title"), row.name.clone())
                .text_color(theme::text())
                .into_any_element()
        };
        // The folder ends the second line and the id the third. A row that
        // spells its id out below has no second one: that line is the link.
        // The rows inside Session Details show neither.
        let links = group.is_none_or(|(page, _)| page.group);
        let detail = row.shown_detail().to_string();
        let folder = links.then(|| self.session_folder(&id_base, &row, cx)).flatten();
        let id_link = (links && detail.is_empty()).then(|| self.session_id(&id_base, &row, cx)).flatten();
        let (small, small_line) = (theme::ts(10.), theme::ts(12.));
        let has_count = !row.subagent_count_label.is_empty();
        let has_subtitle = !subtitle_text.is_empty() || has_count;
        let subtitle = |count: Option<AnyElement>, folder: Option<AnyElement>| {
            let text_el = if subtitle_shows_model {
                with_metadata(&subtitle_text, &format!("{id_base}-subtitle"))
            } else {
                // `.row-subtitle` / `.session-subtitle-identity` (`bindHoverMarquee`)
                crate::shell::marquee(format!("{id_base}-subtitle"), subtitle_text.clone()).min_w_0().into_any_element()
            };
            let folder = folder.map(|folder| trailing_folder(&row, folder, small, has_subtitle));
            line_with(small_line, div().flex().min_w_0().child(text_el).children(count), folder)
                .text_size(small)
                .text_color(theme::muted())
        };
        let sep = if subtitle_text.is_empty() { "" } else { " · " };
        let after_text = |count: AnyElement| div().flex().flex_none().child(sep).child(count).into_any_element();
        let subtitle_el: Option<AnyElement> = if folder.is_some() && has_count {
            // The folder's name is shown rather than the word "subagents".
            let folders = [folder, self.session_folder(&id_base, &row, cx)];
            let forms = [CountForm::Words, CountForm::Short].into_iter().zip(folders).map(|(form, folder)| {
                let count = || subagent_count(&row, form, small, theme::muted()).into_any_element();
                let shown = match form {
                    CountForm::Words => count(),
                    CountForm::Short => short_subagent_count(format!("{id_base}-count"), &row, small, theme::muted()),
                };
                let text = div().flex().whitespace_nowrap().text_size(small).child(subtitle_text.clone());
                Form {
                    text: text.child(after_text(count())).into_any_element(),
                    line: subtitle(Some(after_text(shown)), folder),
                }
            });
            Some(FirstFit::new(small_line, folder_room(&row, small, true), forms.collect()).into_any_element())
        } else {
            let count = || after_text(subagent_count(&row, CountForm::Words, small, theme::muted()).into_any_element());
            (has_subtitle || folder.is_some()).then(|| subtitle(has_count.then(count), folder).into_any_element())
        };
        // A confirmed remote source adds its own line (`.row-device`).
        let remote =
            rules::remote_session_device(row.source_device.as_ref(), &self.local_device_id().unwrap_or_default())
                .cloned();
        // `.row-detail`: the id, or how many runs a group has.
        let detail_el = (!detail.is_empty()).then(|| {
            if links {
                let text = crate::shell::marquee(format!("{id_base}-detail"), detail);
                self.session_id_line(&id_base, &row, text, cx)
            } else {
                line("detail", detail).into_any_element()
            }
        });

        // `.row-live`: a green dot while running, the attention mark while
        // waiting; quiet rows show nothing.
        let live_mark: Option<AnyElement> = match row.activity_state {
            ActivityState::Running => Some(
                div()
                    .absolute()
                    .top(px(8.))
                    .left(px(6.))
                    .size(px(8.))
                    .rounded_full()
                    .bg(theme::glass())
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(5.)).rounded_full().bg(theme::success()))
                    .into_any_element(),
            ),
            ActivityState::Waiting => Some(
                svg()
                    .absolute()
                    .top(px(6.))
                    .left(px(4.))
                    .size(px(10.))
                    .path(ui_icon("actions", "attention"))
                    .text_color(theme::orange())
                    .into_any_element(),
            ),
            _ => None,
        };

        // `.row-context`: the context gauge while the session is live, else
        // the prompt-cache estimate.
        let status = row.status_row();
        let cache_minutes = status.prompt_cache.map(|c| c.2);
        let gauge: Option<AnyElement> = match (status.context, cache_minutes) {
            (Some(context), _) => {
                let percent =
                    if self.settings.home.context_shows_used() { context.percent_used } else { context.percent_left };
                let tone = match context.tone {
                    "low" => Some(theme::orange()),
                    "caution" => Some(theme::yellow()),
                    _ => None,
                };
                let el = div()
                    .id(SharedString::from(format!("{id_base}-context")))
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap(px(4.))
                    .text_size(theme::ts(9.))
                    .line_height(theme::ts(9.9))
                    .text_color(tone.unwrap_or(theme::muted()))
                    .child(
                        div()
                            .w(px(20.))
                            .h(px(3.))
                            .flex_none()
                            .rounded(px(2.))
                            .overflow_hidden()
                            .bg(alpha(theme::sunken_rgb(), 0.46))
                            .child(
                                div()
                                    .h_full()
                                    .w(relative(percent as f32 / 100.))
                                    .rounded(px(2.))
                                    .bg(tone.unwrap_or(alpha(theme::line_rgb(), 0.55))),
                            ),
                    )
                    .child(
                        div().min_w(px(16.)).text_right().font_features(tabular_nums()).child(format!("{percent}%")),
                    );
                Some(with_tooltip(el, status_tooltip(Some(&context), cache_minutes), None, false).into_any_element())
            }
            (None, Some(minutes)) => {
                let el = div()
                    .id(SharedString::from(format!("{id_base}-cache")))
                    .text_size(theme::ts(9.))
                    .line_height(theme::ts(9.9))
                    .text_color(theme::muted())
                    .child(t_with("session.cacheEstimate", &[("minutes", &minutes.to_string())]));
                Some(
                    with_tooltip(el, status_tooltip(status.context_snapshot.as_ref(), Some(minutes)), None, false)
                        .into_any_element(),
                )
            }
            _ => None,
        };
        // `.row-activity`
        let has_id = id_link.is_some();
        let activity_el = (!row.activity.is_empty() || has_id).then(|| {
            let id_link = id_link.map(|id| trailing_id(id, !row.activity.is_empty()));
            line_with(small_line, line("activity", row.activity.clone()), id_link)
                .text_size(small)
                .text_color(theme::muted())
        });
        let device_el =
            remote.map(|device| line("device", device.name.clone()).line_height(theme::ts(12.)).into_any_element());
        // With an id the lines from the third on use the whole row: the
        // numbers leave the room below them empty unless there is a gauge.
        let mut lines: Vec<AnyElement> = activity_el.map(IntoElement::into_any_element).into_iter().collect();
        lines.extend(device_el);
        let below =
            if has_id && subtitle_el.is_some() && gauge.is_none() { std::mem::take(&mut lines) } else { Vec::new() };

        let key = row.key.clone();
        let session_group = row.session_group.clone();
        let folder_main = row.folder_main().map(|main| main.key.clone());
        let parent = group.map(|(page, named)| (page.clone(), named));
        let row_name = row.name.clone();
        let detail_available = row.detail_available();
        let _ = now;

        div()
            .id(SharedString::from(id_base.clone()))
            .test_support()
            .group(group_name.clone())
            .relative()
            .flex()
            .flex_col()
            .gap(px(5.))
            .pb(px(11.))
            .border_b_1()
            .border_color(theme::row_divider())
            .when(interactive, |el| {
                // `.row[role="button"]::before`: the hover wash.
                el.cursor_pointer()
                    .child(
                        div()
                            .absolute()
                            .top(px(-5.))
                            .left(px(-6.))
                            .right(px(-6.))
                            .bottom(px(3.))
                            .rounded(px(8.))
                            .group_hover(group_name.clone(), |s| s.bg(alpha(theme::overlay_rgb(), 0.06))),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let period = this.sessions.open_session.as_ref().map_or(this.period, |o| o.period);
                        if parent.is_none() {
                            this.sessions.folder_open = false;
                        }
                        // A session with subagents opens like any other; the
                        // subagents are a folder on its page.
                        if let Some(main) = &folder_main
                            && parent.is_none()
                        {
                            let open = OpenSession {
                                key: main.clone(),
                                period,
                                group: false,
                                return_to: None,
                                heading: None,
                                title_follows: false,
                                nested: None,
                            };
                            this.open_session_detail(open, cx);
                            return;
                        }
                        if session_group.is_some() && parent.is_none() {
                            this.sessions.copied = None;
                            this.sessions.open_session = Some(OpenSession {
                                key: key.clone(),
                                period,
                                group: true,
                                return_to: None,
                                heading: None,
                                title_follows: false,
                                nested: None,
                            });
                            cx.notify();
                            return;
                        }
                        if !detail_available {
                            return;
                        }
                        let (return_to, named) = match &parent {
                            Some((page, named)) => (Some(Box::new(page.clone())), *named),
                            None => (None, false),
                        };
                        let nested = this
                            .sessions
                            .detail
                            .as_ref()
                            .and_then(|load| load.detail.as_ref())
                            .and_then(|d| d.subagents.iter().find(|s| key == format!("{}:{}", s.client, s.session_id)))
                            .map(|s| Box::new(s.clone()));
                        this.open_session_detail(
                            OpenSession {
                                nested,
                                key: key.clone(),
                                period,
                                group: false,
                                return_to: return_to.clone(),
                                heading: return_to.as_ref().map(|_| row_name.clone()),
                                title_follows: named,
                            },
                            cx,
                        );
                    }))
            })
            .child(
                // `.row-head`
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .text_size(theme::ts(12.))
                    .child(
                        // `.row-name`
                        div()
                            .relative()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_start()
                            .gap(px(7.))
                            .child(mark)
                            .children(live_mark)
                            .child(
                                // `.row-label`
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(1.))
                                    .child(title_el)
                                    .children(subtitle_el)
                                    .children(lines)
                                    .children(detail_el.map(|el| {
                                        div()
                                            .flex()
                                            .flex_col()
                                            .min_w_0()
                                            .text_size(small)
                                            .line_height(small_line)
                                            .text_color(theme::muted())
                                            .opacity(0.84)
                                            .child(el)
                                    })),
                            ),
                    )
                    .child(
                        // `.row-metrics`
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .items_end()
                            .min_w(px(66.))
                            .gap(px(2.))
                            .child(crate::shell::detail_token_toggle(
                                div()
                                    .line_height(theme::ts(13.8))
                                    .text_color(theme::text())
                                    .font_features(tabular_nums())
                                    .child(crate::shell::row_number(
                                        &format!("session:{}", row.key),
                                        row.value,
                                        theme::ts(12.),
                                    )),
                                SharedString::from(format!("{id_base}-tokens")),
                            ))
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .line_height(theme::ts(11.))
                                    .text_color(theme::muted())
                                    .child(row_cost(row.cost, row.unpriced)),
                            )
                            .children(gauge),
                    ),
            )
            .when(!below.is_empty(), |el| {
                // Right below the head, not at the bar's distance, and under
                // the title: `.row-name`'s gap after the mark.
                let place = div().mt(px(-4.)).pl(mark_size + px(7.));
                el.child(place.flex().flex_col().gap(px(1.)).children(below))
            })
            .child(
                // `.shell.session-mode .bar`
                div()
                    .w_full()
                    .h(px(5.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(alpha(theme::sunken_rgb(), 0.46))
                    .child(div().h_full().w(relative(fraction)).rounded(px(3.)).bg(fill)),
            )
            .into_any_element()
    }

    /// `#sessionToolSubtotal`
    fn render_tool_subtotal(&self, client: &str, rows: &[SessionRow]) -> impl IntoElement + use<> {
        let subtotal = rules::tool_subtotal(self.current_period(), rows, client);
        div()
            .id("session-tool-subtotal")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .pt(px(2.))
            .pr(px(2.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .text_size(theme::ts(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_color(theme::readable_muted()).truncate().child(subtotal.label))
                    .when(!subtotal.share.is_empty(), |el| {
                        el.child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(subtotal.share))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_end()
                    .gap(px(2.))
                    .font_features(tabular_nums())
                    .child(div().text_color(theme::text()).child(crate::shell::detail_tokens(subtotal.tokens)))
                    .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(subtotal.cost_label)),
            )
    }

    /// `#sessionToolFilter`: All plus one button per tool in the list.
    fn render_tool_filter(&self, tools: &[String], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.sessions.tool_filter.clone();
        let button = |client: Option<String>, cx: &mut Context<Self>| {
            let pressed = current == client;
            let color = if pressed { theme::accent() } else { theme::muted() };
            let id = format!("session-tool-{}", client.as_deref().unwrap_or("all"));
            let icon = client.as_deref().and_then(catalog::client).map(|v| v.icon);
            let label =
                client.as_deref().map(catalog::client_label).unwrap_or_else(|| t("sessions.allTools").to_string());
            let target = client.clone();
            div()
                .id(SharedString::from(id))
                .test_support()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .min_w(px(26.))
                .h(px(28.))
                .px(px(4.))
                .rounded(px(4.))
                .text_size(theme::ts(10.))
                .text_color(color)
                .cursor_pointer()
                .hover(|s| if pressed { s } else { s.text_color(theme::text()) })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // Clicking the active tool again returns to All.
                    this.sessions.tool_filter = if this.sessions.tool_filter == target { None } else { target.clone() };
                    this.sessions.page = 0;
                    cx.notify();
                }))
                .map(|el| match icon {
                    Some(icon) => el.child(svg().path(brand_icon(icon)).size(px(13.)).text_color(color)),
                    None => el.child(label),
                })
        };
        let mut buttons = vec![button(None, cx)];
        for client in tools {
            buttons.push(button(Some(client.clone()), cx));
        }
        div()
            .id("session-tool-filter")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .py(px(3.))
            .px(px(22.))
            .overflow_x_scroll()
            .children(buttons)
    }

    /// `.session-pager`
    fn render_pager(&self, page: rules::Page, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, delta: isize, disabled: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .test_support()
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .opacity(if disabled { 0.28 } else { 0.72 })
                .when(!disabled, |el| {
                    el.cursor_pointer().hover(|s| s.opacity(1.)).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.sessions.page = this.sessions.page.saturating_add_signed(delta);
                            cx.notify();
                        },
                    ))
                })
                .child(
                    svg()
                        .path(ui_icon("actions", "arrow-left"))
                        .size(px(12.))
                        .text_color(theme::muted())
                        .when(delta > 0, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
                )
        };
        div().flex().flex_none().justify_center().h(px(24.)).mt(px(-6.)).child(
            div()
                .w(px(208.))
                .flex()
                .items_center()
                .child(button("session-page-previous", -1, page.page == 0, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_center()
                        .text_size(theme::ts(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .font_features(tabular_nums())
                        .text_color(theme::muted())
                        .opacity(0.78)
                        .truncate()
                        .child(page.label()),
                )
                .child(button("session-page-next", 1, page.page + 1 >= page.page_count, cx)),
        )
    }

    // ---------------------------------------------------------------- search

    /// The search field's placeholder after a language change.
    pub(crate) fn relocalize_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.sessions.search_input.clone() {
            input.update(cx, |state, cx| state.set_placeholder(t("sessions.search"), window, cx));
        }
    }

    fn toggle_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sessions.page = 0;
        if self.sessions.search_open {
            // `reset()`: closing clears the query.
            self.sessions.search_open = false;
            self.sessions.query.clear();
            if let Some(input) = &self.sessions.search_input {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            cx.notify();
            return;
        }
        self.sessions.search_open = true;
        let input = match &self.sessions.search_input {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("sessions.search")));
                self.sessions._search_subscription =
                    Some(cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.sessions.query = input.read(cx).value().to_string();
                            this.sessions.page = 0;
                            cx.notify();
                        }
                    }));
                self.sessions.search_input = Some(input.clone());
                input
            }
        };
        input.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn clear_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sessions.query.clear();
        self.sessions.page = 0;
        if let Some(input) = &self.sessions.search_input {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// `#sessionSearchHost` (open): the field sits right under the total.
    fn render_search_host(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let has_query = !self.sessions.query.is_empty();
        div().id("session-search-host").flex_none().h(px(30.)).mt(px(-8.)).mb(px(4.)).child(
            // `.session-search`
            div()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(9.))
                .pr(px(4.))
                .border_1()
                .border_color(alpha(theme::accent_rgb(), 0.45))
                .rounded(px(8.))
                .bg(alpha(theme::sunken_rgb(), 0.34))
                .child(svg().path(ui_icon("actions", "search")).size(px(12.)).flex_none().text_color(theme::muted()))
                .child(div().flex_1().min_w_0().text_size(theme::ts(11.)).text_color(theme::text()).children(
                    self.sessions.search_input.as_ref().map(|input| {
                        Input::new(input).appearance(false).bordered(false).text_size(theme::ts(11.)).px_0().py_0()
                    }),
                ))
                .when(has_query, |el| {
                    el.child(
                        div()
                            .id("session-search-clear")
                            .test_support()
                            .size(px(22.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| this.clear_session_search(window, cx)),
                            )
                            .child(svg().path(ui_icon("actions", "x")).size(px(10.)).text_color(theme::muted())),
                    )
                }),
        )
    }

    /// `.session-search-empty`
    fn render_search_empty(&self, query: &str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.))
            .py(px(14.))
            .px(px(2.))
            .text_color(theme::muted())
            .child(
                div()
                    .text_size(theme::ts(11.))
                    .line_height(theme::ts(16.))
                    .child(t_with("sessions.searchNoResults", &[("query", query)])),
            )
            .child(
                div()
                    .id("session-search-empty-clear")
                    .test_support()
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(alpha(theme::accent_rgb(), 0.24))
                    .rounded(px(6.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::accent())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::accent_rgb(), 0.08)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.clear_session_search(window, cx)))
                    .child(t("sessions.searchClear")),
            )
            .into_any_element()
    }

    // ---------------------------------------------------------------- pages

    /// `.detail-back`: the chevron and either the page heading or the
    /// destination it returns to.
    fn render_detail_back(&self, heading: String, back_label: String, cx: &mut Context<Self>) -> AnyElement {
        let titled = !heading.is_empty();
        div()
            .id("session-detail-back")
            .test_support()
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w_0()
            .when(titled, |el| el.flex_1())
            .text_color(theme::muted())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.close_session_page(cx)))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .flex_none()
                    .text_color(theme::muted())
                    .with_transformation(Transformation::rotate(percentage(0.25))),
            )
            .child(
                // `.detail-heading` (`bindHoverMarquee`)
                crate::shell::marquee("session-detail-heading", if titled { heading } else { back_label })
                    .flex_1()
                    .when(titled, |el| el.text_color(theme::text())),
            )
            .into_any_element()
    }

    /// The group row a page key names, from the current list.
    fn session_group_row(&self, key: &str) -> Option<SessionRow> {
        let period = self.listed_period();
        rules::list_rows(&period, &self.session_list_options()).into_iter().find(|r| r.key == key)
    }

    /// `renderSessionGroupDetail`
    fn render_session_group(&mut self, open: &OpenSession, cx: &mut Context<Self>) -> AnyElement {
        let Some(summary) = self.session_group_row(&open.key) else {
            // The group left the list: back to Sessions.
            self.sessions.open_session = None;
            return self.render_sessions(cx);
        };
        let label =
            if summary.name.is_empty() { t("sessions.backgroundReviews").to_string() } else { summary.name.clone() };
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .text_size(theme::ts(12.))
            .child(self.render_detail_back(label, String::new(), cx));
        let mut body = div()
            .id("session-detail")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(7.))
            .overflow_y_scroll()
            .mx(px(-6.))
            .pt(px(5.))
            .px(px(6.))
            .text_size(theme::ts(12.));
        let rows = summary.group_rows.clone();
        if rows.is_empty() {
            body = body.child(detail_note(t("detailEmpty").to_string()));
        } else {
            // `.session-group-overview`
            let count = if summary.subagent_group {
                t("dashboard.stat.totalTokens").to_string()
            } else if summary.group_detail.is_empty() {
                summary.detail.clone()
            } else {
                summary.group_detail.clone()
            };
            body = body.child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.))
                    .pt(px(4.))
                    .pb(px(6.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .child(div().min_w_0().truncate().child(count))
                    .child(div().flex_none().text_color(theme::text()).font_features(tabular_nums()).child(format!(
                        "{} · {}",
                        crate::shell::detail_tokens(summary.value),
                        format::cost_label(summary.cost, summary.unpriced)
                    ))),
            );
            let max = rows.iter().map(|r| r.value).max().unwrap_or(0).max(1);
            let named = summary.subagent_group || summary.session_group.as_deref() == Some("cursor-grok-bot");
            let run = |this: &Self, i: usize, row: SessionRow, cx: &mut Context<Self>| {
                this.render_session_row(i, group_run(row, &summary, named), max, Some((open, named)), cx)
            };
            let heading = |text: String, first: bool| {
                div()
                    .mt(px(if first { 0. } else { 8. }))
                    .mb(px(2.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .child(text)
            };
            if summary.subagent_group {
                let (main, children): (Vec<SessionRow>, Vec<SessionRow>) =
                    rows.into_iter().partition(|r| r.group_role == Some("main"));
                body = body.child(heading(t("sessions.mainSession").to_string(), true));
                let mut index = 0;
                for row in main {
                    body = body.child(run(self, index, row, cx));
                    index += 1;
                }
                if !children.is_empty() {
                    body = body.child(heading(format!("{} · {}", t("sessions.subagent"), children.len()), false));
                    for row in children {
                        body = body.child(run(self, index, row, cx));
                        index += 1;
                    }
                }
            } else {
                for (i, row) in rows.into_iter().enumerate() {
                    body = body.child(run(self, i, row, cx));
                }
            }
        }
        div().flex_1().min_h_0().flex().flex_col().gap(px(8.)).child(head).child(body).into_any_element()
    }

    fn sessions_open_session(&self) -> Option<(&OpenSession, Option<&Session>)> {
        let open = self.sessions.open_session.as_ref()?;
        Some((open, self.current_period().sessions.get(&open.key).or(open.nested.as_deref())))
    }

    /// `renderSessionDetail`: the head, the session id and source, then the
    /// transcript's exchanges (ghost rows while it is read).
    fn render_session_detail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some((open, session)) = self.sessions_open_session() else {
            return div().into_any_element();
        };
        let open = open.clone();
        let key = open.key.clone();
        let (client, raw_id) = match session {
            Some(s) => (s.client.clone(), s.session_id.clone()),
            None => {
                let (c, id) = key.split_once(':').unwrap_or(("", key.as_str()));
                (c.to_string(), id.to_string())
            }
        };
        let source = session.and_then(|s| s.meta.source_device.clone());
        // `sessionDetailTitle`: a group run keeps its heading unless it
        // follows the session.
        let title = match (&open.heading, open.title_follows) {
            (Some(heading), false) => heading.clone(),
            _ if !self.settings.home.session_titles_enabled => String::new(),
            _ => session.map(|s| rules::title_for_display(&s.client, &s.title)).unwrap_or_default(),
        };
        let back_label = match open.return_to.as_deref() {
            Some(page) if !page.group => t("sessions.mainSession").to_string(),
            Some(page) => self
                .session_group_row(&page.key)
                .map(|g| g.name)
                .unwrap_or_else(|| t("sessions.backgroundReviews").to_string()),
            None => t("views.session").to_string(),
        };
        // Reload when the period changed under an open page.
        if self.sessions.detail.as_ref().is_none_or(|d| d.key != key || d.period != open.period) {
            self.load_session_detail(&key, open.period, cx);
        }
        let load = self.sessions.detail.as_ref();
        let loading = load.is_some_and(|l| l.loading);
        let detail = load.and_then(|l| l.detail.clone());
        let canonical = detail.as_ref().filter(|d| d.found).map(|d| d.canonical_session_id.clone()).unwrap_or_default();
        let id_label = if client == "codex" && !canonical.is_empty() {
            canonical
        } else {
            rules::detail_id_label(&client, &raw_id)
        };
        let copied = self.sessions.copied.as_deref() == Some(id_label.as_str());
        let rows =
            detail.as_ref().map(|d| detail_api::exchange_rows(d, self.sessions.detail_by_tokens)).unwrap_or_default();

        let mut head = div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .text_size(theme::ts(12.))
            .child(self.render_detail_back(title, back_label, cx));
        if !loading && detail.as_ref().is_some_and(|d| d.found && d.error.is_none()) && !rows.is_empty() {
            // `.detail-sort`
            head = head.child(
                div()
                    .id("session-detail-sort")
                    .test_support()
                    .flex_none()
                    .px(px(8.))
                    .py(px(2.))
                    .my(px(-4.))
                    .border_1()
                    .border_color(alpha(theme::overlay_rgb(), 0.12))
                    .rounded(px(8.))
                    .text_size(theme::ts(11.))
                    .text_color(theme::muted())
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sessions.detail_by_tokens = !this.sessions.detail_by_tokens;
                        cx.notify();
                    }))
                    .child(if self.sessions.detail_by_tokens {
                        crate::i18n::t("sortMostTokens").to_string()
                    } else {
                        crate::i18n::t("sortNewest").to_string()
                    }),
            );
        }

        let mut body = div()
            .id("session-detail")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .text_size(theme::ts(12.));
        if !id_label.is_empty() {
            let copy_id = id_label.clone();
            body = body.child(
                // `.detail-session-id`
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .child(div().min_w_0().truncate().child(id_label.clone()))
                    .child(
                        div()
                            .id("session-detail-copy-id")
                            .test_support()
                            .flex_none()
                            .px(px(2.))
                            .opacity(0.72)
                            .cursor_pointer()
                            .hover(|s| s.opacity(1.).text_color(theme::text()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_id.clone()));
                                this.sessions.copied = Some(copy_id.clone());
                                cx.notify();
                            }))
                            .child(if copied { "✓" } else { "⧉" }),
                    ),
            );
        }
        // `.detail-session-source`: a remote device, this device, or unknown.
        let local_id = self.local_device_id().unwrap_or_default();
        if !local_id.is_empty() || source.is_some() {
            let remote = rules::remote_session_device(source.as_ref(), &local_id);
            let text = match (remote, &source) {
                (Some(device), _) => device.name.clone(),
                (None, Some(s)) if s.device_id == local_id => t("settings.sync.panel.thisDevice").to_string(),
                (None, None) => t("settings.sync.panel.thisDevice").to_string(),
                _ => t("session.sourceUnknown").to_string(),
            };
            // `sessionDeviceNode` names a remote device (`bindOverflow`).
            body = body.child(
                crate::shell::marquee("session-detail-source", text)
                    .text_size(theme::ts(10.))
                    .text_color(theme::readable_muted()),
            );
        }

        let subagents = self.subagent_rows(&key, detail.as_ref().map_or(&[], |d| &d.subagents));
        if !subagents.is_empty() {
            body = body.child(self.render_subagent_folder(&open, subagents, cx));
        }

        if loading || detail.is_none() {
            body = body.child(detail_ghosts());
        } else if let Some(error) = detail.as_ref().and_then(|d| d.error) {
            body = body.child(detail_note(
                t(if error == "line-too-large" { "detailRecordTooLarge" } else { "detailReadFailed" }).to_string(),
            ));
        } else if detail.as_ref().is_some_and(|d| !d.found) {
            body = body.child(detail_note(t("detailNotFound").to_string()));
        } else if rows.is_empty() {
            body = body.child(detail_note(t("detailEmpty").to_string()));
        } else {
            if detail.as_ref().is_some_and(|d| d.token_data_unavailable) {
                body = body.child(detail_note(t("detailTokenDataUnavailable").to_string()));
            }
            let max = rows.iter().map(|r| r.value).max().unwrap_or(0).max(1);
            for (i, row) in rows.into_iter().enumerate() {
                let expanded = self.sessions.expanded.contains(&row.key);
                body = body.child(self.render_exchange(i, row, max, expanded, cx));
            }
        }

        div().flex_1().min_h_0().flex().flex_col().gap(px(8.)).child(head).child(body).into_any_element()
    }

    /// The rows of the subagents folder on the Details of session `key`,
    /// newest first: the subagents with a row of their own in this period, and
    /// those the scan counts inside the session (`nested`).
    fn subagent_rows(&self, key: &str, nested: &[Session]) -> Vec<SessionRow> {
        let mut rows = Vec::new();
        let (client, id) = key.split_once(':').unwrap_or_default();
        let has_child =
            |s: &Session| s.meta.parent_session_id == id && (s.client == client || s.meta.parent_client == client);
        if self.current_period().sessions.values().any(has_child) {
            let period = self.aliased_period().into_owned();
            let group = rules::list_rows(&period, &self.session_list_options())
                .into_iter()
                .find(|row| row.folder_main().is_some_and(|main| main.key == key));
            if let Some(group) = group {
                let members = group.group_rows.iter().filter(|r| r.group_role == Some("subagent"));
                rows.extend(members.map(|row| group_run(row.clone(), &group, true)));
            }
        }
        merge_subagent_rows(rows, self.nested_subagent_rows(nested, true))
    }

    /// The rows of the subagents counted inside a session
    /// (`SessionDetail::subagents`), which no period lists.
    pub(crate) fn nested_subagent_rows(&self, nested: &[Session], aliased: bool) -> Vec<SessionRow> {
        if nested.is_empty() {
            return Vec::new();
        }
        let mut period = Period::default();
        for session in nested {
            period.sessions.insert(format!("{}:{}", session.client, session.session_id), session.clone());
        }
        if aliased {
            let resolver = self.model_alias_resolver();
            if resolver.is_active() {
                tm_core::model_alias::project_period(&mut period, &resolver);
            }
        }
        rules::list_rows(&period, &self.session_list_options())
    }

    /// The subagents of the open main session: one folder above its
    /// conversation. A subagent opens its own Details and returns here.
    fn render_subagent_folder(&self, open: &OpenSession, rows: Vec<SessionRow>, cx: &mut Context<Self>) -> AnyElement {
        let count = rows.len();
        let value: u64 = rows.iter().map(|r| r.value).sum();
        let cost: f64 = rows.iter().map(|r| r.cost).sum();
        let unpriced: u64 = rows.iter().map(|r| r.unpriced).sum();
        let expanded = self.sessions.folder_open;
        let max = rows.iter().map(|r| r.value).max().unwrap_or(0).max(1);
        let latest = rows.first().map(|r| r.activity_time.clone()).unwrap_or_default();
        div()
            .id("session-subagents")
            .flex()
            .flex_col()
            .flex_none()
            .py(px(6.))
            .border_b_1()
            .border_dashed()
            .border_color(theme::row_divider())
            .child(
                // Laid out like `.detail-ex-head`.
                div()
                    .id("session-subagents-head")
                    .test_support()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sessions.folder_open = !this.sessions.folder_open;
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(ui_icon("actions", "chevron-down"))
                            .size(px(12.))
                            .mt(px(2.))
                            .flex_none()
                            .text_color(theme::muted())
                            .when(!expanded, |s| s.with_transformation(Transformation::rotate(percentage(0.75)))),
                    )
                    .child(
                        svg()
                            .path(ui_icon("views", "project-row"))
                            .size(px(12.))
                            .mt(px(2.))
                            .flex_none()
                            .text_color(theme::muted()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .gap(px(2.))
                            .child(
                                div()
                                    .truncate()
                                    .text_color(theme::text())
                                    .child(format!("{} · {count}", t("sessions.subagent"))),
                            )
                            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(latest)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .items_end()
                            .font_features(tabular_nums())
                            .child(div().text_color(theme::text()).child(crate::shell::detail_tokens(value)))
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .text_color(theme::muted())
                                    .child(format::cost_label(cost, unpriced)),
                            ),
                    ),
            )
            .when(expanded, |el| {
                let members: Vec<AnyElement> = rows
                    .into_iter()
                    .enumerate()
                    .map(|(i, row)| self.render_session_row(i, row, max, Some((open, true)), cx))
                    .collect();
                el.child(
                    // Laid out like `.detail-turns`.
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(7.))
                        .mt(px(8.))
                        .ml(px(5.))
                        .pl(px(14.))
                        .border_l_2()
                        .border_color(alpha(theme::overlay_rgb(), 0.08))
                        .children(members),
                )
            })
            .into_any_element()
    }

    /// `exchangeNode`
    fn render_exchange(
        &self,
        index: usize,
        row: ExchangeRow,
        max: u64,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let key = row.key.clone();
        let fraction = rules::bar_fraction(row.value, max);
        let title = div()
            .flex()
            .min_w_0()
            .overflow_hidden()
            .whitespace_nowrap()
            .when(row.is_prompt, |el| {
                el.child(div().flex_none().text_color(rgb(0xbda5f5)).child(t("roleYou").to_string()))
                    .child(div().flex_none().text_color(theme::muted()).child(" › "))
            })
            // `.detail-ex-title` (`bindHoverMarquee`)
            .child(
                crate::shell::marquee(format!("session-exchange-{key}"), row.title.clone()).text_color(theme::text()),
            );
        let value = if row.tokens_available {
            crate::shell::detail_tokens(row.value)
        } else {
            t("detailTokenUnavailable").to_string()
        };
        let cost = if row.tokens_available { format::cost_label(row.cost, row.unpriced) } else { String::new() };
        div()
            .id(SharedString::from(format!("session-exchange-{index}")))
            .flex()
            .flex_col()
            .py(px(6.))
            .border_b_1()
            .border_dashed()
            .border_color(theme::row_divider())
            .child(
                // `.detail-ex-head`
                div()
                    .id(SharedString::from(format!("session-exchange-head-{index}")))
                    .test_support()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.sessions.expanded.remove(&key) {
                            this.sessions.expanded.insert(key.clone());
                        }
                        cx.notify();
                    }))
                    .child(
                        svg()
                            .path(ui_icon("actions", "chevron-down"))
                            .size(px(12.))
                            .mt(px(2.))
                            .flex_none()
                            .text_color(theme::muted())
                            .when(!expanded, |s| s.with_transformation(Transformation::rotate(percentage(0.75)))),
                    )
                    .child(
                        div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).child(title).child(
                            div().text_size(theme::ts(10.)).text_color(theme::muted()).child(row.subtitle.clone()),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .items_end()
                            .font_features(tabular_nums())
                            .child(div().text_color(theme::text()).child(value))
                            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(cost)),
                    ),
            )
            // Without tokens there is nothing to compare: an empty bar reads as 0.
            .when(row.tokens_available, |el| {
                el.child(
                    div()
                        .mt(px(4.))
                        .ml(px(20.))
                        .h(px(3.))
                        .rounded(px(3.))
                        .overflow_hidden()
                        .bg(alpha(theme::sunken_rgb(), 0.46))
                        .child(div().h_full().w(relative(fraction)).rounded(px(3.)).bg(theme::blue())),
                )
            })
            .when(expanded, |el| {
                // `.detail-turns`
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .mt(px(4.))
                        .mb(px(4.))
                        .ml(px(20.))
                        .pl(px(12.))
                        .border_l_2()
                        .border_color(alpha(theme::overlay_rgb(), 0.08))
                        .children(row.turns.into_iter().map(render_turn)),
                )
            })
            .into_any_element()
    }
}

/// The subagents of one session, newest first: those with a row of their own
/// and those counted inside it. One the accounting has since listed is not
/// repeated.
pub(crate) fn merge_subagent_rows(mut listed: Vec<SessionRow>, nested: Vec<SessionRow>) -> Vec<SessionRow> {
    let keys: HashSet<String> = listed.iter().map(|r| r.key.clone()).collect();
    listed.extend(nested.into_iter().filter(|r| !keys.contains(&r.key)));
    listed.sort_by_key(|row| std::cmp::Reverse(row.sort_time));
    listed
}

/// Gives the sessions of `device` in the synced `period` the count of the
/// subagents inside them, which only its `own` reading has. A session several
/// devices report has none: its Details cannot tell whose they are.
fn nested_subagents_from(own: &Period, device: &str, period: &mut Period) {
    for (key, session) in &mut period.sessions {
        let local = session.meta.source_device.as_ref().is_some_and(|d| !d.ambiguous && d.device_id == device);
        if local && let Some(own) = own.sessions.get(key) {
            session.meta.nested_subagents = own.meta.nested_subagents;
        }
    }
}

/// `sessionGroupRunNode`'s member presentation.
fn group_run(row: SessionRow, summary: &SessionRow, named: bool) -> SessionRow {
    let title = if named {
        row.name.clone()
    } else {
        let parts = [row.model_metadata_label(), rules::compact_time(row.sort_time, clock())];
        let joined = parts.into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
        if joined.is_empty() { t("sessions.backgroundReviews").to_string() } else { joined }
    };
    let mut member = SessionRow { name: title, ..row };
    if summary.subagent_group {
        member.subtitle = [member.client_label.clone(), member.model_metadata_label()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
        member.activity = member.activity_summary.clone();
    }
    member.kind = RowKind::Session;
    member
}

/// `turnNode`
fn render_turn(turn: TurnRow) -> AnyElement {
    let tk = turn.tokens;
    let cache = tk.cache_read + tk.cache_write;
    let mut split = format!(
        "in {} · out {} · cache {}",
        crate::shell::detail_tokens(tk.input),
        crate::shell::detail_tokens(tk.output),
        crate::shell::detail_tokens(cache)
    );
    if tk.reasoning > 0 {
        split.push_str(&format!(" · reason {}", crate::shell::detail_tokens(tk.reasoning)));
    }
    let available = turn.tokens_available;
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(8.))
        .py(px(4.))
        .child(
            div()
                .flex()
                .flex_col()
                .min_w_0()
                .gap(px(1.))
                .child(div().text_color(theme::muted()).child(format!("AI {}", turn.label)))
                .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(if available {
                    split
                } else {
                    t("detailTokenUnavailable").to_string()
                }))
                .when(!turn.tools.is_empty(), |el| {
                    el.child(
                        div().text_size(theme::ts(10.)).text_color(theme::muted()).child(format!("⊢ {}", turn.tools)),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .items_end()
                .font_features(tabular_nums())
                .child(div().text_color(theme::text()).child(if available {
                    crate::shell::detail_tokens(turn.value)
                } else {
                    t("detailTokenUnavailable").to_string()
                }))
                .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(if available {
                    format::cost_label(turn.cost, turn.unpriced)
                } else {
                    String::new()
                })),
        )
        .into_any_element()
}

/// `.detail-note`
fn detail_note(text: String) -> AnyElement {
    div().py(px(16.)).px(px(4.)).text_center().text_color(theme::muted()).child(text).into_any_element()
}

/// `sessionDetailGhostNodes`: the loading line over ghost exchanges.
fn detail_ghosts() -> AnyElement {
    let bar = |w: f32, h: f32| div().w(px(w)).h(px(h)).rounded(px(3.)).bg(alpha(theme::line_rgb(), 0.10));
    let mut list = div().flex().flex_col().mt(px(6.));
    for _ in 0..DETAIL_GHOST_ROWS {
        list = list.child(
            div()
                .flex()
                .flex_col()
                .py(px(6.))
                .border_b_1()
                .border_dashed()
                .border_color(theme::row_divider())
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .child(div().size(px(12.)).flex_none().opacity(0.35))
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .gap(px(6.))
                                .py(px(2.))
                                .child(bar(150., 9.))
                                .child(bar(90., 7.)),
                        )
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .items_end()
                                .gap(px(6.))
                                .py(px(2.))
                                .child(bar(44., 9.))
                                .child(bar(30., 7.)),
                        ),
                )
                .child(div().mt(px(4.)).ml(px(20.)).h(px(3.)).rounded(px(3.)).bg(alpha(theme::line_rgb(), 0.06))),
        );
    }
    div()
        .flex()
        .flex_col()
        .child(div().py(px(8.)).text_size(theme::ts(11.)).text_color(theme::muted()).child(t("detailLoading")))
        .child(list)
        .into_any_element()
}

/// A demo conversation for `TOKEN_MONITOR_DEMO` (no transcripts exist):
/// the session's tokens split over three prompts, each one reply per model.
fn demo_detail(session: &Session) -> SessionDetail {
    use detail_api::{Exchange, Tokens, Turn};
    let last = session.last_active_ms.unwrap_or(0);
    let iso = |ms: i64| {
        chrono::DateTime::from_timestamp_millis(ms)
            .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
            .unwrap_or_default()
    };
    let prompts =
        ["Plan the change and list the files it touches", "Implement it and run the tests", "Fix the failing test"];
    let shares = [0.2, 0.5, 0.3];
    let t = &session.totals;
    let mut exchanges = Vec::new();
    for (i, (prompt, share)) in prompts.iter().zip(shares).enumerate() {
        let part = |v: u64| (v as f64 * share).round() as u64;
        let tokens = Tokens::new(
            part(t.tokens.saturating_sub(t.cache_read + t.cache_write + t.output)),
            part(t.output),
            part(t.cache_read),
            part(t.cache_write),
            0,
        );
        let at = iso(last - (prompts.len() - i) as i64 * 7 * 60_000);
        let turns: Vec<Turn> = (0..(i + 2))
            .map(|n| {
                let div = (i + 2) as u64;
                Turn {
                    timestamp: at.clone(),
                    tokens: Tokens::new(
                        tokens.input / div,
                        tokens.output / div,
                        tokens.cache_read / div,
                        tokens.cache_write / div,
                        0,
                    ),
                    tokens_available: true,
                    tools: if n == 0 { vec!["Read".into(), "Grep".into()] } else { vec!["Edit".into()] },
                    cost: t.cost_usd * share / div as f64,
                    ..Default::default()
                }
            })
            .collect();
        exchanges.push(Exchange {
            prompt_preview: prompt.to_string(),
            started_at: at.clone(),
            ended_at: at,
            turn_count: turns.len(),
            tools: vec!["Read".into(), "Grep".into(), "Edit".into()],
            tokens,
            tokens_available: true,
            cost: t.cost_usd * share,
            unpriced: 0,
            turns,
        });
    }
    SessionDetail { found: true, exchanges, subagents: demo_subagents(session), ..Default::default() }
}

/// `(session, subagent id, task, model, share of the session's tokens,
/// minutes before its last activity)`: demo subagents counted inside their
/// session.
const DEMO_SUBAGENTS: [(&str, &str, &str, &str, f64, i64); 3] = [
    (
        "329ae81f-4df1-4631-a8ce-4095bd74bc1b",
        "agent-3d92c0aa",
        "Find cart hydration warnings",
        "claude-sonnet-5",
        0.015,
        6,
    ),
    (
        "4f9fbdae-1a90-47b0-a8ef-8e7a23c18bdf",
        "agent-c41b7e90",
        "List every caller of the calendar state",
        "claude-sonnet-5",
        0.08,
        4,
    ),
    (
        "4f9fbdae-1a90-47b0-a8ef-8e7a23c18bdf",
        "agent-19fe5d37",
        "Check time zone edge cases",
        "claude-haiku-5",
        0.03,
        11,
    ),
];

fn demo_subagents(session: &Session) -> Vec<Session> {
    DEMO_SUBAGENTS
        .iter()
        .filter(|row| session.client == "claude" && row.0 == session.session_id)
        .map(|&(_, id, task, model, share, before)| {
            let part = |v: u64| (v as f64 * share).round() as u64;
            let totals = Totals {
                tokens: part(session.totals.tokens),
                cache_read: part(session.totals.cache_read),
                cache_write: part(session.totals.cache_write),
                output: part(session.totals.output),
                cost_usd: session.totals.cost_usd * share,
                ..Default::default()
            };
            Session {
                client: session.client.clone(),
                session_id: id.into(),
                title: task.into(),
                models: [(model.to_string(), totals.clone())].into(),
                totals,
                message_count: 12,
                last_active_ms: session.last_active_ms.map(|ms| ms - before * 60_000),
                ..Default::default()
            }
        })
        .collect()
}

/// A demo context window: split for the tools whose records allow it, the
/// total alone for one tool, nothing for the rest.
fn demo_context(session: &Session) -> Option<SessionContext> {
    use ContextPart::*;
    let split = |window: u64, parts: &[(ContextPart, u64)]| SessionContext {
        window,
        used: parts.iter().map(|p| p.1).sum(),
        parts: parts.to_vec(),
        estimated: true,
        ..Default::default()
    };
    // Claude Code compacts before the model's window is full.
    let compacted = |context: SessionContext| SessionContext { model_window: 1_000_000, ..context };
    let total = |window, used| SessionContext { window, used, ..Default::default() };
    match session.client.as_str() {
        "claude" if session.session_id.starts_with("agent-") => Some(split(
            200_000,
            &[(SystemPrompt, 3_100), (Tools, 4_200), (Files, 1_900), (ToolResults, 38_400), (Conversation, 12_700)],
        )),
        "claude" => Some(compacted(split(
            400_000,
            &[
                (SystemPrompt, 7_600),
                (Tools, 5_800),
                (Skills, 482),
                (Files, 7_200),
                (ToolResults, 160_000),
                (Conversation, 61_200),
            ],
        ))),
        "codex" => Some(split(
            400_000,
            &[(SystemPrompt, 9_400), (Tools, 6_100), (Files, 3_300), (ToolResults, 118_000), (Conversation, 42_600)],
        )),
        "opencode" => Some(split(
            128_000,
            &[
                (SystemPrompt, 1_900),
                (Tools, 5_000),
                (Skills, 2_100),
                (Files, 1_500),
                (ToolResults, 62_400),
                (Conversation, 18_800),
            ],
        )),
        // Its categories are on record, not estimated.
        "antigravity" => Some(SessionContext {
            estimated: false,
            ..split(
                512_000,
                &[
                    (SystemPrompt, 5_400),
                    (Tools, 13_900),
                    (Skills, 3_500),
                    (Files, 2_600),
                    (ToolResults, 131_200),
                    (Conversation, 57_700),
                ],
            )
        }),
        // One with the total only.
        "grok" => Some(total(256_000, 96_300)),
        _ => None,
    }
}

/// `updateRow`'s `.row-cost`: an unpriced remainder reads `+ ?`.
fn row_cost(cost: f64, unpriced: u64) -> String {
    if unpriced > 0 {
        if cost > 0.0 { format!("{} + ?", format::usd(cost)) } else { "—".into() }
    } else {
        format::usd(cost)
    }
}

impl TokenMonitor {
    pub(crate) fn sessions_footer(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// `#sessionSortToggle` + `#sessionSearchToggle` on the total cost row;
    /// both hide while Session Details or a group page is open.
    pub(crate) fn sessions_total_actions(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.sessions.open_session.is_some() {
            return None;
        }
        let search_open = self.sessions.search_open;
        let sort = div()
            .id("session-sort-toggle")
            .test_support()
            .h(px(28.))
            .my(px(-7.))
            .px(px(7.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .rounded(px(7.))
            .text_size(theme::ts(11.))
            .text_color(theme::muted())
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)).text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.sessions.sort = this.sessions.sort.toggled();
                this.sessions.page = 0;
                cx.notify();
            }))
            .child(svg().path(ui_icon("actions", "arrow-up-down")).size(px(13.)).text_color(theme::muted()))
            .child(self.sessions.sort.label());
        let search = div()
            .id("session-search-toggle")
            .test_support()
            .size(px(28.))
            .my(px(-7.))
            .ml(px(-4.))
            .mr(px(-4.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_session_search(window, cx)))
            .child(svg().path(ui_icon("actions", "search")).size(px(13.)).text_color(if search_open {
                theme::accent()
            } else {
                theme::muted()
            }));
        Some(div().flex().flex_none().items_center().ml_auto().child(sort).child(search).into_any_element())
    }

    pub(crate) fn sessions_shows_total(&self) -> bool {
        // Session Details keeps the TOTAL TOKENS panel above its head.
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::sessions::SourceDevice;

    /// The demo's folder holds as many subagents as its row says.
    #[::core::prelude::v1::test]
    fn demo_folders_match_the_list() {
        let summary = tm_core::demo::summary_at(1_766_000_000_000);
        let sessions = &summary.all_time.sessions;
        assert!(sessions.values().any(|s| s.meta.nested_subagents > 0));
        for (key, session) in sessions {
            assert_eq!(demo_subagents(session).len(), session.meta.nested_subagents as usize, "{key}");
        }
    }

    /// A synced period says nothing about the subagents inside a session; the
    /// device's own reading does, for the sessions that are its own.
    #[::core::prelude::v1::test]
    fn a_synced_period_takes_the_count_from_this_device() {
        let session = |id: &str, device: Option<(&str, bool)>, nested: u32| {
            let mut s = Session { client: "claude".into(), session_id: id.into(), ..Default::default() };
            s.totals.tokens = 10;
            s.meta.nested_subagents = nested;
            s.meta.source_device =
                device.map(|(id, ambiguous)| SourceDevice { device_id: id.into(), ambiguous, ..Default::default() });
            (format!("claude:{id}"), s)
        };
        let period = |sessions: Vec<(String, Session)>| Period {
            sessions: sessions.into_iter().collect(),
            ..Default::default()
        };
        let ids = ["mine", "theirs", "both", "listed"];
        let own = period(ids.map(|id| session(id, None, 2)).to_vec());
        let mut synced = period(vec![
            session("mine", Some(("a", false)), 0),
            session("theirs", Some(("b", false)), 0),
            session("both", Some(("", true)), 0),
            session("listed", Some(("a", false)), 0),
        ]);
        let (key, mut agent) = session("agent-1", Some(("a", false)), 0);
        agent.meta.parent_session_id = "listed".into();
        synced.sessions.insert(key, agent);
        nested_subagents_from(&own, "a", &mut synced);
        let rows = rules::list_rows(&synced, &ListOptions::new(clock(), SortOrder::Newest));
        let count = |id: &str| rows.iter().find(|r| r.session_id == id).unwrap().subagent_count;
        assert_eq!(ids.map(count), [2, 0, 0, 3]);
    }
}
