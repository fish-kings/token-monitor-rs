//! Sessions list presentation: row labels, sort orders, search, the tool
//! filter strip, paging, the compact time labels, session metadata and the
//! subagent / background-review / Grok Bot grouping.
//!
//! Ports of upstream `renderer/sessionRows.js` (`sessionRowsForPeriod`,
//! `sessionListRows`, `groupSessionRows`, `groupSubagentRows`,
//! `subagentGroupRow`, `sessionSummaryRow`, `groupBackgroundReviewRows`,
//! `grokBotSessionIdsForMaps`, `sessionModelTooltipEntries`,
//! `filterSessionRows`, `sessionIdLabel`, `sessionToolSubtotal`,
//! `remoteSessionDevice`), `renderer/sessionToolFilter.js`,
//! `renderer/breakdownRenderPolicy.js` (`breakdownPage`, `rowWidth`) and the
//! label helpers in `src/shared/sessionLive.js` (`compactSessionTime`,
//! `sessionModelLabel`, `messageLabel`, `tokenRateLabel`, `cacheHitLabel`).
//! Synced sessions carry their `sourceDevice` from
//! `tm_sync::aggregate::project_session_device_stats`.
//!
//! Live state (running / waiting / ended, context headroom, prompt cache)
//! comes from [`crate::session_live`] facts the app reads beside the usage.
//! Not ported: `nativeSessions` / Reasonix display rows (upstream rows that
//! have no accounting entry; the rewrite has no such native source).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;

use crate::catalog;
use crate::format;
use crate::session_live::{self, ActivityState, ContextReading, LiveFacts, LiveFactsMap, SessionRef};
use crate::session_resume;
use crate::usage::{Period, Session, TokenBreakdown, Totals};

/// `SESSION_BREAKDOWN_PAGE_SIZE`
pub const PAGE_SIZE: usize = 100;

// ---------------------------------------------------------------- metadata

/// `sourceDevice` (`sessionDeviceSources.sourceLabel`): the synced device a
/// session's usage came from. Presentation only, never persisted.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SourceDevice {
    pub device_id: String,
    pub name: String,
    pub platform: String,
    pub device_kind: String,
    /// `{ ambiguous: true }`: several devices report the same session.
    pub ambiguous: bool,
}

/// Session facts beyond accounting (`applySessionMetadata`,
/// `applyTokscaleSessionMetadata`, `applyT3SessionParents`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionMeta {
    /// `latestModel`: the model of the newest main-session reply.
    pub latest_model: Option<String>,
    /// `reasoningEffort` (Claude / Codex only).
    pub reasoning_effort: Option<String>,
    /// `sessionKind` (`background-review` for Codex guardian runs).
    pub session_kind: String,
    /// Codex `nativeSessionId` (the rollout's `session_meta` id).
    pub native_session_id: String,
    /// `parentSessionId` / `parentClient` (empty = same client).
    pub parent_session_id: String,
    pub parent_client: String,
    /// Subagents whose usage in this period is already part of this session
    /// and that have no row of their own (0 = none, or not known: a synced
    /// session does not carry it).
    pub nested_subagents: u32,
    /// T3 Code's thread id and whether the parent link came from T3.
    pub t3_thread_id: String,
    pub t3_parent_link: bool,
    /// Synced provenance (`sourceDevice`).
    pub source_device: Option<SourceDevice>,
    /// `turnEnded` from a provider catalog / transcript the live readers do
    /// not cover (Cursor, OpenCode, DSH, CodeBuddy, Antigravity, …).
    pub turn_ended: Option<bool>,
    /// `contextTokens` / `contextWindow` from such a provider (0 = none).
    pub context_tokens: u64,
    pub context_window: u64,
    /// A native display row with no accounting entry (`native: true`,
    /// Reasonix's `listReasonixSessions`).
    pub native_row: bool,
    /// `sessionDetailAvailable` (Reasonix: the transcript has messages).
    pub detail_available: bool,
    /// `reasonixSessionRef`: the opaque handle Session Details reads by.
    pub session_ref: String,
    /// `tokenDataUnavailable`: no usage telemetry for the session.
    pub token_data_unavailable: bool,
}

impl SessionMeta {
    /// `addPeriodInto` for the metadata: keep what is set, fill the rest.
    pub fn fill_from(&mut self, other: &SessionMeta) {
        if self.latest_model.is_none() {
            self.latest_model.clone_from(&other.latest_model);
        }
        if self.reasoning_effort.is_none() {
            self.reasoning_effort.clone_from(&other.reasoning_effort);
        }
        for (field, value) in [
            (&mut self.session_kind, &other.session_kind),
            (&mut self.native_session_id, &other.native_session_id),
            (&mut self.t3_thread_id, &other.t3_thread_id),
        ] {
            if field.is_empty() {
                field.clone_from(value);
            }
        }
        if self.parent_session_id.is_empty() && !other.parent_session_id.is_empty() {
            self.parent_session_id.clone_from(&other.parent_session_id);
            self.parent_client.clone_from(&other.parent_client);
            self.t3_parent_link = other.t3_parent_link;
        }
        if self.source_device.is_none() {
            self.source_device.clone_from(&other.source_device);
        }
        if self.turn_ended.is_none() {
            self.turn_ended = other.turn_ended;
        }
        if self.context_window == 0 {
            self.context_tokens = other.context_tokens;
            self.context_window = other.context_window;
        }
        // Two readings of one session may name the same subagents: the larger
        // count, never their sum.
        self.nested_subagents = self.nested_subagents.max(other.nested_subagents);
    }

    /// The metadata of one `applyPeriodDelta` session: the fresh Today
    /// reading wins where it has one, the retained row keeps the rest.
    pub fn delta(base: &SessionMeta, fresh: &SessionMeta) -> SessionMeta {
        let mut out = fresh.clone();
        out.fill_from(base);
        out
    }
}

/// `isSessionReasoningEffortClient`
pub fn is_reasoning_effort_client(client: &str) -> bool {
    client == "codex" || client == "claude"
}

/// `isBackgroundReviewSession`
pub fn is_background_review(session: &Session) -> bool {
    session.meta.session_kind.trim() == "background-review"
}

/// `remoteSessionDevice`: a named source that is not this device.
pub fn remote_session_device<'a>(source: Option<&'a SourceDevice>, local_device_id: &str) -> Option<&'a SourceDevice> {
    source.filter(|s| {
        !local_device_id.is_empty() && !s.device_id.is_empty() && s.device_id != local_device_id && !s.name.is_empty()
    })
}

// ------------------------------------------------------------------ sorting

/// `state.sessionSort`: the total panel's sort toggle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SortOrder {
    /// `recent`
    #[default]
    Newest,
    /// `tokens`
    MostTokens,
}

impl SortOrder {
    pub fn toggled(self) -> Self {
        match self {
            SortOrder::Newest => SortOrder::MostTokens,
            SortOrder::MostTokens => SortOrder::Newest,
        }
    }

    /// `sortNewest` / `sortMostTokens` without the `↕ ` prefix (the toggle
    /// draws its own arrow icon).
    pub fn label(self) -> String {
        let text = match self {
            SortOrder::Newest => crate::l10n::tr("sortNewest", "↕ Newest", &[]),
            SortOrder::MostTokens => crate::l10n::tr("sortMostTokens", "↕ Most tokens", &[]),
        };
        text.trim_start_matches('↕').trim_start().to_string()
    }
}

// --------------------------------------------------------------------- rows

/// `row.kind`: a session, or a group summary (subagents, background reviews,
/// Grok Bot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RowKind {
    #[default]
    Session,
    Summary,
}

/// One line of a model tooltip (`sessionModelTooltipEntries`).
#[derive(Debug, Clone, PartialEq)]
pub enum TooltipEntry {
    /// `{ full }`: one spanning line.
    Full(String),
    /// `[model, tokens, share]`
    Row(String, String, String),
}

/// `sessionUsageMetrics`: raw counters, summed across a group before any
/// ratio is taken.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct UsageMetrics {
    pub message_count: u64,
    /// Non-cached input (cache writes included, like the Tool detail).
    pub input: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
    pub timed_output: u64,
    pub timed_duration_ms: u64,
}

impl UsageMetrics {
    fn of(session: &Session) -> Self {
        let b = TokenBreakdown::from_totals(&session.totals);
        let timed = session.timed_duration_ms;
        UsageMetrics {
            message_count: session.message_count,
            input: b.cache_miss,
            cache_read: b.cache_read,
            cache_write: session.totals.cache_write,
            output: b.output,
            timed_output: if timed > 0 { session.totals.output.min(session.timed_output_tokens) } else { 0 },
            timed_duration_ms: timed,
        }
    }

    fn add(&mut self, other: &UsageMetrics) {
        self.message_count += other.message_count;
        self.input += other.input;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.output += other.output;
        self.timed_output += other.timed_output;
        self.timed_duration_ms += other.timed_duration_ms;
    }

    /// `sessionCacheHitPercent`
    pub fn cache_hit_percent(&self) -> Option<f64> {
        if self.cache_read == 0 && self.cache_write == 0 {
            return None;
        }
        let input = self.input + self.cache_read;
        (input > 0).then(|| self.cache_read as f64 / input as f64 * 100.0)
    }

    /// `cacheHitLabel`
    pub fn cache_hit_label(&self) -> String {
        percent_label(self.cache_hit_percent())
    }

    /// `tokenRateLabel`
    pub fn token_rate_label(&self) -> String {
        let output = self.output.min(self.timed_output);
        let rate = if self.timed_duration_ms > 0 && output > 0 {
            (output as f64 * 1000.0 / self.timed_duration_ms as f64).round() as u64
        } else {
            0
        };
        if rate > 0 { format!("{} tok/s", format::number(rate)) } else { String::new() }
    }
}

fn percent_label(percent: Option<f64>) -> String {
    match percent {
        None => String::new(),
        Some(p) if p > 0.0 && p < 1.0 => "<1%".into(),
        Some(p) => format!("{}%", p.min(100.0).round() as i64),
    }
}

/// One row of the Sessions list (a session, or a group summary).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionRow {
    /// The `Period.sessions` key (`client:sessionId`) of a session row; a
    /// group row's `session-group:<id>`.
    pub key: String,
    pub kind: RowKind,
    pub client: String,
    pub client_label: String,
    /// `.row-title`
    pub name: String,
    /// `.row-subtitle` before `sessionSubtitleForDisplay`.
    pub subtitle: String,
    /// A subagent group's subtitle without its count (`subtitleIdentity`).
    pub subtitle_identity: String,
    /// `.row-activity` (empty when the subtitle already carries it).
    pub activity: String,
    /// `time · calls · cache · tok/s`
    pub activity_summary: String,
    pub activity_time: String,
    /// The session id label (`.row-detail`).
    pub detail: String,
    /// The title Session Details shows for a project-named row.
    pub detail_heading: Option<String>,
    /// The session's own title (after `sessionTitleForDisplay`).
    pub session_title: String,
    pub titled: bool,
    pub project_label: String,
    /// The session's folder; empty for a synced session (paths never leave
    /// their device), an archived one and one the scan knows no folder of.
    pub project_path: String,
    /// The session's id; empty for a group without a main session.
    pub session_id: String,
    /// The session is listed from its tool's own store (`meta.native_row`).
    pub native_row: bool,
    /// `sessionModelLabel` ([`model_label_from`]).
    pub model_label: String,
    pub model_tooltip: Vec<TooltipEntry>,
    /// Raw per-model tokens, so a group can rebuild its label and tooltip.
    pub model_tokens: BTreeMap<String, u64>,
    pub latest_model: Option<String>,
    pub reasoning_effort: Option<String>,
    pub usage: UsageMetrics,
    pub value: u64,
    pub cost: f64,
    pub unpriced: u64,
    /// Last (or first) activity in epoch ms; 0 when unknown.
    pub sort_time: i64,
    /// `${clientLabel} session ${detail}` (the row's accessible title).
    pub title: String,
    pub archived: bool,
    pub archived_label: String,
    pub activity_state: ActivityState,
    /// `context`: the headroom gauge while the session is not idle.
    pub context: Option<ContextReading>,
    /// `contextSnapshot`: the last reading, for the cache badge's tooltip.
    pub context_snapshot: Option<ContextReading>,
    /// `promptCache`: `(expiresAt, ttlSeconds, minutes left)`.
    pub prompt_cache: Option<(i64, u32, i64)>,
    pub source_device: Option<SourceDevice>,
    pub native_session_id: String,
    pub t3_thread_id: String,
    pub subagent: bool,
    pub subagent_label: String,
    /// The parent's period key (`client:sessionId`).
    pub parent_key: Option<String>,
    pub background_review: bool,
    pub grok_bot: bool,
    /// A group row's id (`sessionGroup`).
    pub session_group: Option<String>,
    pub subagent_group: bool,
    /// The subagents a click leads to: the members of a group, and those
    /// counted inside the main session (`nested_subagents`), which make no
    /// group of their own. A subagent has none: its main session lists them.
    pub subagent_count: usize,
    pub subagent_count_label: String,
    pub group_detail: String,
    /// A member's role in a subagent group (`main` / `subagent`).
    pub group_role: Option<&'static str>,
    pub group_rows: Vec<SessionRow>,
    /// `sessionDetailAvailable`, for the clients [`detail_available`] leaves
    /// out: set on Reasonix rows and Cursor chats (native `grok` rows) with a
    /// transcript, and on every session of Grok's own.
    pub session_detail_available: bool,
    /// `tokenDataUnavailable`
    pub token_data_unavailable: bool,
    /// `reasonixSessionRef`
    pub session_ref: String,
}

impl SessionRow {
    /// `sessionRowDetailAvailable`: clients whose transcripts Session Details
    /// can read.
    pub fn detail_available(&self) -> bool {
        self.kind == RowKind::Session
            && (detail_available(&self.client)
                || (matches!(self.client.as_str(), "reasonix" | "grok") && self.session_detail_available))
    }

    /// Whether the row opens a page: Session Details or a group page.
    pub fn interactive(&self) -> bool {
        self.session_group.is_some() || self.detail_available()
    }

    /// The main session a subagent group opens: its Details list the
    /// subagents in a folder above the conversation. `None` keeps the group
    /// page: several main rows, or a client whose transcripts cannot be read.
    pub fn folder_main(&self) -> Option<&SessionRow> {
        if !self.subagent_group {
            return None;
        }
        let mut mains = self.group_rows.iter().filter(|r| r.group_role == Some("main"));
        let main = mains.next()?;
        (mains.next().is_none() && main.detail_available()).then_some(main)
    }

    /// The command that opens the session again from the folder `path`, for
    /// its own tool. `None` when no command does: the id is all there is.
    pub fn resume_command(&self, path: &str) -> Option<String> {
        // Only the usage of an archived session is left.
        if self.archived {
            return None;
        }
        // Grok's native rows are the Cursor CLI's chats.
        let cursor = self.client == "grok" && self.native_row;
        let client = if cursor { session_resume::CURSOR } else { &self.client };
        session_resume::resume_command(client, &self.session_id, path)
    }

    /// `sessionSubtitleForDisplay`: a row that shows the tool's icon drops the
    /// tool name the icon already says.
    pub fn display_subtitle(&self, keep_client: bool) -> String {
        let text = if self.subagent_group { &self.subtitle_identity } else { &self.subtitle };
        subtitle_for_display(&self.client_label, text, keep_client)
    }

    /// `updateRow`: named sessions move the id into Details; a project-named
    /// or non-interactive row keeps it visible.
    pub fn shown_detail(&self) -> &str {
        if self.kind == RowKind::Session
            && self.detail_available()
            && !self.activity.is_empty()
            && self.detail_heading.is_none()
        {
            ""
        } else {
            &self.detail
        }
    }

    /// `sessionModelMetadataLabel`: model, then the reasoning effort.
    pub fn model_metadata_label(&self) -> String {
        [self.model_label.as_str(), self.shown_effort().unwrap_or("")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
    }

    /// `sessionReasoningEffortForRow`: the main row's effort.
    pub fn shown_effort(&self) -> Option<&str> {
        let main = self.group_rows.first().unwrap_or(self);
        if is_reasoning_effort_client(&main.client) { main.reasoning_effort.as_deref() } else { None }
    }

    /// The row whose live status the compact surfaces show (the group's
    /// main session).
    pub fn status_row(&self) -> &SessionRow {
        self.group_rows.first().unwrap_or(self)
    }

    /// `sessionMembers`: the sessions behind this row, itself without a group.
    pub fn members(&self) -> &[SessionRow] {
        if self.group_rows.is_empty() { std::slice::from_ref(self) } else { &self.group_rows }
    }

    fn haystack_fields(&self) -> [&str; 14] {
        [
            &self.name,
            &self.title,
            &self.detail,
            &self.subtitle,
            &self.subtitle_identity,
            &self.activity,
            &self.activity_summary,
            &self.client,
            &self.client_label,
            &self.model_label,
            &self.group_detail,
            &self.subagent_label,
            &self.subagent_count_label,
            &self.archived_label,
        ]
    }

    /// `sessionSearchHaystack`: every folded member's labels too.
    fn haystack(&self) -> String {
        let mut values: Vec<&str> = Vec::new();
        let members: Vec<&SessionRow> =
            if self.group_rows.is_empty() { vec![self] } else { self.group_rows.iter().collect() };
        for member in members {
            values.extend(member.haystack_fields().into_iter().map(str::trim).filter(|v| !v.is_empty()));
        }
        values.extend(self.haystack_fields().into_iter().map(str::trim).filter(|v| !v.is_empty()));
        values.join("\n").to_lowercase()
    }
}

/// `sessionRowDetailAvailable`: the clients whose sessions all open. Reasonix
/// and Grok go by the row ([`SessionRow::session_detail_available`]). Upstream
/// does not read Droid.
pub fn detail_available(client: &str) -> bool {
    matches!(
        client,
        "antigravity"
            | "claude"
            | "codebuddy"
            | "codex"
            | "droid"
            | "opencode"
            | "dsh"
            | "workbuddy"
            | "pi"
            | "omp"
            | "senpi"
    )
}

pub fn subtitle_for_display(client_label: &str, subtitle: &str, keep_client: bool) -> String {
    if !keep_client && !client_label.is_empty() {
        if subtitle == client_label {
            return String::new();
        }
        if let Some(rest) = subtitle.strip_prefix(&format!("{client_label} · ")) {
            return rest.to_string();
        }
    }
    subtitle.to_string()
}

/// The clock that labels times: now plus the local UTC offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Clock {
    pub now_ms: i64,
    pub utc_offset_secs: i32,
}

/// What a list projection reads beside the period.
pub struct ListOptions<'a> {
    pub clock: Clock,
    pub order: SortOrder,
    /// Live facts by session key.
    pub live: &'a LiveFactsMap,
    /// Other periods' sessions, for Grok Bot identity (`sourcePeriods`).
    pub history: Vec<&'a Period>,
    /// `sessionTitlesEnabled`: off, every session reads as if it had no title
    /// (`withoutSessionTitleStats`).
    pub titles_enabled: bool,
    /// `reasonixSessions`: native rows for this period (`nativeSessionRow`).
    pub native_sessions: Option<&'a BTreeMap<String, Session>>,
}

static NO_LIVE: OnceLock<LiveFactsMap> = OnceLock::new();

impl<'a> ListOptions<'a> {
    pub fn new(clock: Clock, order: SortOrder) -> Self {
        ListOptions {
            clock,
            order,
            live: NO_LIVE.get_or_init(LiveFactsMap::new),
            history: Vec::new(),
            titles_enabled: true,
            native_sessions: None,
        }
    }
}

/// The rows of the compact surfaces (notch, edge dock), sorted by the order of
/// `options`: subagents are part of their main session as in [`list_rows`].
/// Unlike there, background reviews and Grok Bot runs are rows of their own.
pub fn compact_rows(period: &Period, options: &ListOptions<'_>) -> Vec<SessionRow> {
    let grouped = group_subagent_rows(session_rows(period, options));
    let mut rows: Vec<SessionRow> = grouped.into_iter().map(project_named).collect();
    for row in rows.iter_mut().filter(|r| r.subagent_group && !r.titled && !r.project_label.is_empty()) {
        row.name.clone_from(&row.project_label);
    }
    if !options.titles_enabled {
        name_by_project_or_id(&mut rows, COMPACT_ID_CHARS);
    }
    sort_rows(&mut rows, options.order);
    rows
}

/// `sessionId.slice(0, 12)`: how much of an id names a session on the compact
/// surfaces.
const COMPACT_ID_CHARS: usize = 12;

/// Names untitled sessions, group members too, by their project or the start
/// of their id (`title || projectLabel || sessionId`): what every surface but
/// the Sessions list shows while titles are off. A subagent group goes by its
/// main session; the other groups keep their label.
pub fn name_by_project_or_id(rows: &mut [SessionRow], id_chars: usize) {
    for row in rows {
        name_by_project_or_id(&mut row.group_rows, id_chars);
        if row.titled || !(row.kind == RowKind::Session || row.subagent_group) {
            continue;
        }
        let id = || row.session_id.trim().chars().take(id_chars).collect::<String>();
        row.name = Some(row.project_label.clone()).filter(|p| !p.is_empty()).unwrap_or_else(id);
    }
}

/// `sessionListSnapshot().rows`: session rows grouped (subagents under their
/// parent, background reviews and Grok Bot runs into one row each), sorted,
/// then project naming for standalone rows.
pub fn list_rows(period: &Period, options: &ListOptions<'_>) -> Vec<SessionRow> {
    let rows = session_rows(period, options);
    let grouped = group_session_rows(rows, options);
    if !options.titles_enabled {
        return grouped;
    }
    grouped.into_iter().map(project_named).collect()
}

/// `sessionListRows`: a project identifies an untitled standalone row.
fn project_named(row: SessionRow) -> SessionRow {
    if row.kind != RowKind::Session || row.titled || row.project_label.is_empty() {
        return row;
    }
    SessionRow {
        name: row.project_label.clone(),
        subtitle: row.name.clone(),
        activity: row.subtitle.clone(),
        detail_heading: Some(row.name.clone()),
        ..row
    }
}

/// `nextSessionStatusChangeAt` over a period's sessions.
pub fn next_status_change_at(period: &Period, live: &LiveFactsMap, now_ms: i64) -> i64 {
    let mut models: Vec<Vec<&str>> = Vec::new();
    let sessions: Vec<(&String, &Session)> = period.sessions.iter().filter(|(_, s)| s.totals.tokens > 0).collect();
    for (_, s) in &sessions {
        models.push(s.models.iter().filter(|(_, t)| t.tokens > 0).map(|(m, _)| m.as_str()).collect());
    }
    let pairs: Vec<(SessionRef, LiveFacts)> = sessions
        .iter()
        .zip(&models)
        .map(|((key, s), m)| (session_ref(s, m), merged_facts(live.get(*key).copied(), s)))
        .collect();
    session_live::next_status_change_at(&pairs, now_ms)
}

/// The live facts for a session: the live readers' reading, completed by
/// the provider metadata's turn boundary and context pair.
pub fn merged_facts(live: Option<LiveFacts>, session: &Session) -> LiveFacts {
    let mut facts = live.unwrap_or_default();
    if facts.turn_ended.is_none() {
        facts.turn_ended = session.meta.turn_ended;
    }
    if (facts.context_tokens == 0 || facts.context_window == 0) && session.meta.context_window > 0 {
        facts.context_tokens = session.meta.context_tokens;
        facts.context_window = session.meta.context_window;
    }
    facts
}

/// The [`SessionRef`] of a session.
pub fn session_ref<'a>(session: &'a Session, models: &'a [&'a str]) -> SessionRef<'a> {
    SessionRef {
        client: &session.client,
        session_id: &session.session_id,
        last_used_ms: session.last_active_ms.or(session.first_active_ms).unwrap_or(0),
        archived: session.archived,
        models,
        ..Default::default()
    }
}

/// `grokBotSessionIdsForMaps`: cursor conversation ids that are Grok Bot
/// runs in this period or any of `history`.
fn grok_bot_ids(period: &Period, history: &[&Period]) -> BTreeSet<String> {
    let is_bot = |key: &str, s: &Session| {
        let models: Vec<&str> = s.models.iter().filter(|(_, t)| t.tokens > 0).map(|(m, _)| m.as_str()).collect();
        let id = if s.session_id.trim().is_empty() {
            key.trim_start_matches("cursor:").to_string()
        } else {
            s.session_id.trim().to_string()
        };
        let reference = SessionRef { client: &s.client, session_id: &id, models: &models, ..Default::default() };
        session_live::is_grok_bot_session(&reference)
    };
    let mut candidates = BTreeSet::new();
    let mut bots = BTreeSet::new();
    for (key, s) in &period.sessions {
        if s.client != "cursor" {
            continue;
        }
        let id = if s.session_id.trim().is_empty() {
            key.trim_start_matches("cursor:").to_string()
        } else {
            s.session_id.trim().to_string()
        };
        if is_bot(key, s) {
            bots.insert(id.clone());
        }
        candidates.insert(id);
    }
    for id in candidates {
        if bots.contains(&id) {
            continue;
        }
        let key = format!("cursor:{id}");
        if history.iter().any(|p| p.sessions.get(&key).is_some_and(|s| is_bot(&key, s))) {
            bots.insert(id);
        }
    }
    bots
}

/// `sessionRowsForPeriod` without grouping.
fn session_rows(period: &Period, options: &ListOptions<'_>) -> Vec<SessionRow> {
    let bots = grok_bot_ids(period, &options.history);
    let mut rows: Vec<SessionRow> =
        period.sessions.iter().filter_map(|(key, session)| session_row(key, session, options, &bots)).collect();
    // `nativeSessionRow`: native rows the accounting does not list.
    for (key, session) in options.native_sessions.into_iter().flatten() {
        if rows.iter().any(|r| r.key == *key) {
            continue;
        }
        if let Some(row) = native_session_row(key, session, options) {
            rows.push(row);
        }
    }
    rows.sort_by(|a, b| {
        b.sort_time
            .cmp(&a.sort_time)
            .then(b.value.cmp(&a.value))
            .then(b.cost.total_cmp(&a.cost))
            .then(a.name.cmp(&b.name))
    });
    rows
}

fn join(parts: &[&str]) -> String {
    parts.iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" · ")
}

fn session_row(key: &str, session: &Session, options: &ListOptions<'_>, bots: &BTreeSet<String>) -> Option<SessionRow> {
    let value = session.totals.tokens;
    if value == 0 || session.client.trim().is_empty() {
        return None;
    }
    let clock = options.clock;
    let client = session.client.trim().to_string();
    let client_label = catalog::client_label(&client);
    let model_label = model_label(session);
    let effort = if is_reasoning_effort_client(&client) {
        session_live::normalize_reasoning_effort(session.meta.reasoning_effort.as_deref())
    } else {
        None
    };
    let title_parts = join(&[&client_label, &model_label, effort.as_deref().unwrap_or("")]);
    let session_title = if options.titles_enabled { title_for_display(&client, &session.title) } else { String::new() };
    let sort_time = session.last_active_ms.or(session.first_active_ms).unwrap_or(0);
    let archived = session.archived;
    let archived_label =
        if archived { crate::l10n::tr("session.archived", "Archived", &[]).to_string() } else { String::new() };
    let usage = UsageMetrics::of(session);
    let activity_time = sort_time_label(session, clock);
    let message = message_label(usage.message_count);
    let cache = usage.cache_hit_label();
    let rate = usage.token_rate_label();
    let activity_summary = join(&[&archived_label, &activity_time, &message, &cache, &rate]);

    let session_id = if session.session_id.is_empty() { key } else { &session.session_id };
    let background_review = is_background_review(session);
    let parent_id = session.meta.parent_session_id.trim();
    let parent_client =
        if session.meta.parent_client.trim().is_empty() { client.as_str() } else { session.meta.parent_client.trim() };
    let subagent = !parent_id.is_empty() && (parent_client != client || parent_id != session_id) && !background_review;
    let subagent_label =
        if subagent { crate::l10n::tr("sessions.subagent", "Subagent", &[]).to_string() } else { String::new() };
    let mut activity_parts: Vec<&str> = vec![&archived_label, &activity_time, &message, &cache, &rate];
    if subagent {
        activity_parts.insert(usize::from(archived), &subagent_label);
    }
    let activity_line = join(&activity_parts);

    let detail = session_id_label(session_id);
    let title =
        if detail.is_empty() { format!("{client_label} session") } else { format!("{client_label} session {detail}") };
    let titled = !session_title.is_empty();
    let models: Vec<&str> = session.models.iter().filter(|(_, t)| t.tokens > 0).map(|(m, _)| m.as_str()).collect();
    let reference = session_ref(session, &models);
    let facts = merged_facts(options.live.get(key).copied(), session);
    let activity_state = session_live::activity_state(&reference, &facts, clock.now_ms);
    let grok_bot = session_live::is_grok_bot_session(&reference)
        || (client == "cursor" && bots.contains(session_id.trim_start_matches("cursor:")));
    let context_snapshot = session_live::context_row(&facts);
    let subagent_count = if subagent { 0 } else { session.meta.nested_subagents as usize };
    Some(SessionRow {
        key: key.to_string(),
        kind: RowKind::Session,
        client: client.clone(),
        client_label,
        name: if titled { session_title.clone() } else { title_parts.clone() },
        subtitle: if titled { title_parts } else { activity_line.clone() },
        activity: if titled { activity_line } else { String::new() },
        activity_summary,
        activity_time,
        detail,
        session_title,
        titled,
        project_label: session.project_label.trim().to_string(),
        project_path: session.project_path.clone(),
        session_id: session_id.to_string(),
        native_row: session.meta.native_row || options.native_sessions.is_some_and(|n| n.contains_key(key)),
        model_tooltip: model_tooltip_entries(&model_tokens(session), value, session.meta.latest_model.as_deref()),
        model_tokens: model_tokens(session),
        model_label,
        latest_model: session.meta.latest_model.clone(),
        reasoning_effort: effort,
        usage,
        value,
        cost: session.totals.cost_usd,
        unpriced: session.totals.unpriced,
        sort_time,
        title,
        archived,
        archived_label,
        activity_state,
        context: if activity_state == ActivityState::Idle { None } else { context_snapshot },
        context_snapshot: if archived { None } else { context_snapshot },
        prompt_cache: session_live::prompt_cache_for_row(&reference, &facts, clock.now_ms),
        source_device: session.meta.source_device.clone(),
        native_session_id: session.meta.native_session_id.trim().to_string(),
        t3_thread_id: session.meta.t3_thread_id.trim().to_string(),
        subagent,
        subagent_label,
        parent_key: subagent.then(|| format!("{parent_client}:{parent_id}")),
        background_review,
        grok_bot,
        // Usage on record comes from Grok itself, whose records are read; the
        // Cursor chats listed under it have none (`native_session_row`).
        session_detail_available: client == "grok",
        subagent_count,
        subagent_count_label: subagent_count_label(subagent_count),
        ..Default::default()
    })
}

/// `nativeSessionRow` (`sessionRows.js:403`): a display row for a session
/// with no accounting entry. Reasonix rows lead with their own title.
fn native_session_row(key: &str, session: &Session, options: &ListOptions<'_>) -> Option<SessionRow> {
    let unavailable = session.meta.token_data_unavailable;
    let value = if unavailable { 0 } else { session.totals.tokens };
    let client = session.client.trim().to_string();
    // Grok's native rows are the former Cursor CLI chats (Cursor merged into
    // Grok, user decision): titled, detailed, without token data.
    let reasonix_detail = matches!(client.as_str(), "reasonix" | "grok") && session.meta.detail_available;
    if (value == 0 && !unavailable && !reasonix_detail) || client.is_empty() {
        return None;
    }
    let clock = options.clock;
    let client_label = catalog::client_label(&client);
    let model_label = model_label(session);
    let effort = if is_reasoning_effort_client(&client) {
        session_live::normalize_reasoning_effort(session.meta.reasoning_effort.as_deref())
    } else {
        None
    };
    let title_parts = join(&[&client_label, &model_label, effort.as_deref().unwrap_or("")]);
    let usage = if unavailable {
        UsageMetrics { message_count: session.message_count, ..Default::default() }
    } else {
        UsageMetrics::of(session)
    };
    let activity_time = sort_time_label(session, clock);
    let message = message_label(usage.message_count);
    let cache = if unavailable { String::new() } else { usage.cache_hit_label() };
    let rate = usage.token_rate_label();
    let parts = join(&[&activity_time, &message, &cache, &rate]);
    let session_title = if options.titles_enabled && matches!(client.as_str(), "reasonix" | "grok") {
        title_for_display(&client, &session.title)
    } else {
        String::new()
    };
    let titled = !session_title.is_empty();
    let session_id = if session.session_id.is_empty() { key } else { &session.session_id };
    let models: Vec<&str> = session.models.iter().filter(|(_, t)| t.tokens > 0).map(|(m, _)| m.as_str()).collect();
    let mut reference = session_ref(session, &models);
    reference.native = true;
    let facts = merged_facts(options.live.get(key).copied(), session);
    let activity_state = session_live::activity_state(&reference, &facts, clock.now_ms);
    let parent_id = session.meta.parent_session_id.trim();
    let parent_client =
        if session.meta.parent_client.trim().is_empty() { client.as_str() } else { session.meta.parent_client.trim() };
    let background_review = is_background_review(session);
    let subagent = !parent_id.is_empty() && (parent_client != client || parent_id != session_id) && !background_review;
    let detail = session_id_label(session_id);
    Some(SessionRow {
        key: key.to_string(),
        kind: RowKind::Session,
        name: if titled { session_title.clone() } else { title_parts.clone() },
        subtitle: if titled { title_parts } else { parts.clone() },
        activity: if titled { parts.clone() } else { String::new() },
        activity_summary: parts,
        activity_time,
        title: format!("{client_label} session {detail}"),
        detail,
        session_title,
        titled,
        model_tooltip: model_tooltip_entries(&model_tokens(session), value, session.meta.latest_model.as_deref()),
        model_tokens: model_tokens(session),
        model_label,
        latest_model: session.meta.latest_model.clone(),
        reasoning_effort: effort,
        usage,
        value,
        cost: if unavailable { 0.0 } else { session.totals.cost_usd },
        sort_time: session.last_active_ms.or(session.first_active_ms).unwrap_or(0),
        activity_state,
        context: session_live::context_for_row(&reference, &facts, clock.now_ms),
        client: client.clone(),
        client_label,
        source_device: session.meta.source_device.clone(),
        native_session_id: session.meta.native_session_id.clone(),
        t3_thread_id: session.meta.t3_thread_id.clone(),
        subagent,
        subagent_label: if subagent {
            crate::l10n::tr("sessions.subagent", "Subagent", &[]).to_string()
        } else {
            String::new()
        },
        parent_key: subagent.then(|| format!("{parent_client}:{parent_id}")),
        background_review,
        session_detail_available: session.meta.detail_available,
        project_label: session.project_label.trim().to_string(),
        project_path: session.project_path.clone(),
        session_id: session_id.to_string(),
        native_row: true,
        token_data_unavailable: unavailable,
        session_ref: session.meta.session_ref.clone(),
        ..Default::default()
    })
}

/// `subagentCountLabel`; empty without subagents.
fn subagent_count_label(count: usize) -> String {
    if count == 0 {
        return String::new();
    }
    crate::l10n::tr("sessions.subagentCount", "{count} subagents", &[("count", &count.to_string())])
}

fn model_tokens(session: &Session) -> BTreeMap<String, u64> {
    session.models.iter().map(|(m, t)| (m.clone(), t.tokens)).collect()
}

/// `sessionModelTooltipEntries`: every model behind the label, heaviest
/// first, with tokens and share, below the model the label names; tokens no
/// model claimed close the list.
///
/// Unlike upstream the first line is always there: without a known latest
/// model it names the most used one, and says that it is only that.
pub fn model_tooltip_entries(models: &BTreeMap<String, u64>, total: u64, latest: Option<&str>) -> Vec<TooltipEntry> {
    let mut entries: Vec<(&str, u64)> = models.iter().filter(|(_, t)| **t > 0).map(|(m, t)| (m.as_str(), *t)).collect();
    let latest = latest.map(str::trim).filter(|l| !l.is_empty());
    if entries.len() < 2 && latest.is_none_or(|l| entries.iter().all(|(m, _)| *m == l)) {
        return Vec::new();
    }
    entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
    let attributed: u64 = entries.iter().map(|(_, t)| t).sum();
    let denominator = total.max(attributed);
    let share = |tokens: u64| {
        let percent = if denominator > 0 { tokens as f64 / denominator as f64 * 100.0 } else { 0.0 };
        percent_label(Some(percent))
    };
    let named: Vec<&(&str, u64)> = entries.iter().filter(|(m, _)| !m.is_empty()).collect();
    let mut rows: Vec<TooltipEntry> =
        named.iter().map(|(m, t)| TooltipEntry::Row(m.to_string(), format::number(*t), share(*t))).collect();
    let lead = match latest {
        Some(latest) => Some((crate::l10n::tr("session.latestModel", "Last used", &[]), latest)),
        None => top_model(models).map(|top| (crate::l10n::tr("session.rsTopModel", "Most used", &[]), top)),
    };
    if let Some((label, model)) = lead {
        rows.insert(0, TooltipEntry::Full(format!("{label}: {model}")));
    }
    let unlabeled = attributed - named.iter().map(|(_, t)| t).sum::<u64>();
    let unattributed = unlabeled + total.saturating_sub(attributed);
    if unattributed > 0 {
        rows.push(TooltipEntry::Row(
            crate::l10n::tr("dashboard.tooltip.unclassified", "Unclassified", &[]).to_string(),
            format::number(unattributed),
            share(unattributed),
        ));
    }
    rows
}

/// `sessionConversationIdentity`
fn conversation_identity(row: &SessionRow) -> String {
    if !row.t3_thread_id.is_empty() {
        return format!("t3:{}", row.t3_thread_id);
    }
    if row.client == "codex" && !row.native_session_id.is_empty() {
        return format!("codex:{}", row.native_session_id);
    }
    format!("session:{}", row.key)
}

/// `groupSubagentRows`: a subagent folds under the visible session that
/// started it; background reviews and Grok Bot runs are never linked.
fn group_subagent_rows(rows: Vec<SessionRow>) -> Vec<SessionRow> {
    let eligible = |row: &SessionRow| row.kind == RowKind::Session && !row.background_review && !row.grok_bot;
    let mut identities = BTreeSet::new();
    let mut needs = false;
    for row in rows.iter().filter(|r| eligible(r)) {
        let id = conversation_identity(row);
        if row.parent_key.is_some() || identities.contains(&id) {
            needs = true;
            break;
        }
        identities.insert(id);
    }
    if !needs {
        return rows;
    }
    let by_key: BTreeMap<&str, &SessionRow> =
        rows.iter().filter(|r| eligible(r)).map(|r| (r.key.as_str(), r)).collect();
    let identity = conversation_identity;
    let mut aliases: BTreeMap<String, &SessionRow> = BTreeMap::new();
    for row in by_key.values() {
        let id = identity(row);
        match aliases.get(&id) {
            Some(previous) if previous.key <= row.key => {}
            _ => {
                aliases.insert(id, row);
            }
        }
    }
    struct Link {
        link: String,
        parent_key: String,
        subagent_label: String,
    }
    let mut parent_links: BTreeMap<String, Link> = BTreeMap::new();
    let mut conflicts: BTreeSet<String> = BTreeSet::new();
    for row in by_key.values() {
        let Some(parent_key) = &row.parent_key else { continue };
        let id = identity(row);
        let link = match by_key.get(parent_key.as_str()) {
            Some(parent) => identity(parent),
            None => format!("session:{parent_key}"),
        };
        if link == id {
            continue;
        }
        match parent_links.get(&id) {
            Some(existing) if existing.link != link => {
                conflicts.insert(id);
            }
            Some(_) => {}
            None => {
                parent_links.insert(
                    id,
                    Link { link, parent_key: parent_key.clone(), subagent_label: row.subagent_label.clone() },
                );
            }
        }
    }
    let canonical = |row: &'_ SessionRow| -> String {
        let id = identity(row);
        if conflicts.contains(&id) {
            row.key.clone()
        } else {
            aliases.get(&id).map_or(row.key.clone(), |r| r.key.clone())
        }
    };
    let root_of = |row: &SessionRow| -> String {
        let mut seen = BTreeSet::new();
        let mut current = canonical(row);
        loop {
            if seen.contains(&current) {
                break;
            }
            let Some(current_row) = by_key.get(current.as_str()) else { break };
            let id = identity(current_row);
            let parent_key = if conflicts.contains(&id) {
                current_row.parent_key.clone()
            } else {
                parent_links.get(&id).map(|l| l.parent_key.clone())
            };
            let Some(parent_key) = parent_key else { break };
            seen.insert(current.clone());
            let Some(parent) = by_key.get(parent_key.as_str()) else { break };
            let next = canonical(parent);
            if seen.contains(&next) {
                return canonical(row);
            }
            current = next;
        }
        current
    };
    let mut children: BTreeMap<String, Vec<SessionRow>> = BTreeMap::new();
    let mut grouped: BTreeSet<String> = BTreeSet::new();
    for row in by_key.values() {
        let root = root_of(row);
        if root == row.key {
            continue;
        }
        children.entry(root).or_default().push((*row).clone());
        grouped.insert(row.key.clone());
    }
    if grouped.is_empty() {
        return rows;
    }
    let root_info: BTreeMap<String, (bool, Option<String>)> = children
        .keys()
        .filter_map(|k| by_key.get(k.as_str()))
        .map(|row| {
            let id = identity(row);
            let split = conflicts.contains(&id);
            let label = if split { None } else { parent_links.get(&id).map(|l| l.subagent_label.clone()) };
            (row.key.clone(), (split, label))
        })
        .collect();
    rows.into_iter()
        .filter(|row| !grouped.contains(&row.key))
        .map(|row| match children.remove(&row.key) {
            Some(members) => {
                let (split, label) = root_info.get(&row.key).cloned().unwrap_or((false, None));
                subagent_group_row(row, members, split, label)
            }
            None => row,
        })
        .collect()
}

/// `subagentGroupRow`: the parent's own row with the group's totals.
fn subagent_group_row(
    parent: SessionRow,
    members: Vec<SessionRow>,
    split_identity: bool,
    root_subagent_label: Option<String>,
) -> SessionRow {
    let parent_identity = conversation_identity(&parent);
    let same = |row: &SessionRow| conversation_identity(row) == parent_identity;
    let mut all = vec![parent.clone()];
    all.extend(members);
    let (mut main, mut ordered): (Vec<SessionRow>, Vec<SessionRow>) = all.into_iter().partition(|r| same(r));
    main.sort_by_key(|r| std::cmp::Reverse(r.sort_time));
    ordered.sort_by_key(|r| std::cmp::Reverse(r.sort_time));
    // As many as the main session's folder lists: every row, also two of one
    // conversation, and those counted inside the main session.
    let subagent_count = ordered.len() + main.iter().map(|r| r.subagent_count).sum::<usize>();
    let group_rows: Vec<SessionRow> = main
        .into_iter()
        .map(|r| SessionRow { group_role: Some("main"), ..r })
        .chain(ordered.into_iter().map(|r| SessionRow { group_role: Some("subagent"), ..r }))
        .collect();
    let value: u64 = group_rows.iter().map(|r| r.value).sum();
    let cost: f64 = group_rows.iter().map(|r| r.cost).sum();
    let unpriced: u64 = group_rows.iter().map(|r| r.unpriced).sum();
    let activity_state = [ActivityState::Running, ActivityState::Waiting]
        .into_iter()
        .find(|s| group_rows.iter().any(|r| r.activity_state == *s))
        .unwrap_or(parent.activity_state);
    let count_label = subagent_count_label(subagent_count);
    let mut id = conversation_identity(&parent).trim_start_matches("session:").to_string();
    id = format!("subagents:{id}");
    if split_identity {
        id = format!("{id}:root:{}", urlencoding_component(&format!("session:{}", parent.key)));
    }
    let mut models: BTreeMap<String, u64> = BTreeMap::new();
    for row in &group_rows {
        for (model, tokens) in &row.model_tokens {
            *models.entry(model.clone()).or_default() += tokens;
        }
    }
    let display = group_rows[0].clone();
    let model_label = model_label_from(&models, display.latest_model.as_deref());
    let title_parts = join(&[
        if display.client_label.is_empty() { &display.client } else { &display.client_label },
        &model_label,
        display.shown_effort().unwrap_or(""),
    ]);
    let mut usage = UsageMetrics::default();
    for row in &group_rows {
        usage.add(&row.usage);
    }
    let latest = group_rows.iter().fold(&group_rows[0], |a, b| if b.sort_time > a.sort_time { b } else { a });
    let activity_time = latest.activity_time.clone();
    let archived_label =
        if group_rows.iter().all(|r| r.archived) { display.archived_label.clone() } else { String::new() };
    let message = message_label(usage.message_count);
    let cache = usage.cache_hit_label();
    let rate = usage.token_rate_label();
    let activity_summary = join(&[&archived_label, &activity_time, &message, &cache, &rate]);
    let root_label = root_subagent_label.unwrap_or_default();
    let mut parts: Vec<&str> = vec![&archived_label, &activity_time, &message, &cache, &rate];
    if !root_label.is_empty() {
        parts.insert(usize::from(!archived_label.is_empty()), &root_label);
    }
    let activity = join(&parts);
    let identity_line = if display.titled { title_parts.clone() } else { activity.clone() };
    let sort_time = group_rows.iter().map(|r| r.sort_time).max().unwrap_or(0);
    let model_tooltip = model_tooltip_entries(&models, value, display.latest_model.as_deref());
    let running_or_waiting = activity_state;
    SessionRow {
        key: format!("session-group:{id}"),
        kind: RowKind::Summary,
        name: if display.titled { display.name.clone() } else { title_parts.clone() },
        model_label,
        model_tooltip,
        model_tokens: models,
        subtitle: join(&[&identity_line, &count_label]),
        subtitle_identity: identity_line,
        activity: if display.titled { activity } else { String::new() },
        subagent_label: root_label,
        activity_summary,
        activity_time,
        usage,
        subagent_count_label: count_label.clone(),
        subagent_count,
        detail: if display.activity.is_empty() { display.detail.clone() } else { String::new() },
        group_detail: count_label,
        value,
        cost,
        unpriced,
        activity_state: running_or_waiting,
        sort_time,
        session_group: Some(id),
        subagent_group: true,
        archived_label,
        group_rows,
        detail_heading: None,
        parent_key: None,
        group_role: None,
        ..display
    }
}

/// `encodeURIComponent` for the split-root group id.
fn urlencoding_component(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `sessionSummaryRow`: a named group of runs (background reviews, Grok Bot).
fn session_summary_row(
    rows: Vec<SessionRow>,
    id: &str,
    client: &str,
    label: String,
    count_label: String,
    subtitle: impl Fn(&str, u64) -> String,
    clock: Clock,
) -> SessionRow {
    let value = rows.iter().map(|r| r.value).sum();
    let cost = rows.iter().map(|r| r.cost).sum();
    let unpriced = rows.iter().map(|r| r.unpriced).sum();
    let mut ordered = rows;
    ordered.sort_by_key(|r| std::cmp::Reverse(r.sort_time));
    let sort_time = ordered.first().map_or(0, |r| r.sort_time);
    let latest_value = ordered.first().map_or(0, |r| r.value);
    let latest_time = compact_time(sort_time, clock);
    SessionRow {
        key: format!("session-group:{id}"),
        kind: RowKind::Summary,
        name: label,
        subtitle: subtitle(&latest_time, latest_value),
        detail: count_label,
        value,
        cost,
        unpriced,
        client: client.to_string(),
        client_label: catalog::client_label(client),
        sort_time,
        session_group: Some(id.to_string()),
        group_rows: ordered,
        ..Default::default()
    }
}

/// `groupSessionRows`
fn group_session_rows(rows: Vec<SessionRow>, options: &ListOptions<'_>) -> Vec<SessionRow> {
    let (bots, primary): (Vec<SessionRow>, Vec<SessionRow>) = rows.into_iter().partition(|r| r.grok_bot);
    let grouped = group_subagent_rows(primary);
    let (reviews, mut grouped): (Vec<SessionRow>, Vec<SessionRow>) =
        grouped.into_iter().partition(|r| r.background_review);
    let clock = options.clock;
    if !reviews.is_empty() {
        let count = reviews.len().to_string();
        grouped.push(session_summary_row(
            reviews,
            "codex-auto-review",
            "codex",
            crate::l10n::tr("sessions.backgroundReviews", "Codex Auto Review", &[]).to_string(),
            crate::l10n::tr("sessions.backgroundReviewCount", "{count} background runs", &[("count", &count)]),
            |time, value| {
                let latest = if time.is_empty() {
                    String::new()
                } else {
                    crate::l10n::tr("sessions.backgroundReviewLatest", "Latest {time}", &[("time", time)])
                };
                let tokens = if value > 0 { format::number(value) } else { String::new() };
                join(&[&latest, &tokens])
            },
            clock,
        ));
    }
    if !bots.is_empty() {
        let count = bots.len().to_string();
        grouped.push(session_summary_row(
            bots,
            "cursor-grok-bot",
            "cursor",
            crate::l10n::tr("sessions.grokBot", "Grok Bot", &[]).to_string(),
            crate::l10n::tr("sessions.grokBotCount", "{count} activity records", &[("count", &count)]),
            |time, _| {
                if time.is_empty() {
                    String::new()
                } else {
                    crate::l10n::tr("sessions.backgroundReviewLatest", "Latest {time}", &[("time", time)])
                }
            },
            clock,
        ));
    }
    sort_rows(&mut grouped, options.order);
    grouped
}

fn sort_time_label(session: &Session, clock: Clock) -> String {
    session.last_active_ms.or(session.first_active_ms).map(|ms| compact_time(ms, clock)).unwrap_or_default()
}

/// `groupSessionRows` order: newest first (ties by tokens), or most tokens
/// first (ties by recency); then cost and name.
pub fn sort_rows(rows: &mut [SessionRow], order: SortOrder) {
    rows.sort_by(|a, b| {
        let recent = b.sort_time.cmp(&a.sort_time);
        let tokens = b.value.cmp(&a.value);
        match order {
            SortOrder::Newest => recent.then(tokens),
            SortOrder::MostTokens => tokens.then(recent),
        }
        .then(b.cost.total_cmp(&a.cost))
        .then_with(|| a.name.cmp(&b.name))
    });
}

/// `filterSessionRows`: every whitespace-separated term must appear in the
/// labels a row prints.
pub fn filter_by_query(rows: Vec<SessionRow>, query: &str) -> Vec<SessionRow> {
    let terms: Vec<String> = query.trim().to_lowercase().split_whitespace().map(str::to_string).collect();
    if terms.is_empty() {
        return rows;
    }
    rows.into_iter()
        .filter(|row| {
            let haystack = row.haystack();
            terms.iter().all(|term| haystack.contains(term.as_str()))
        })
        .collect()
}

/// `sessionToolFilter.filterRows`
pub fn filter_by_tool(rows: Vec<SessionRow>, client: Option<&str>) -> Vec<SessionRow> {
    match client {
        Some(client) if !client.is_empty() => {
            rows.into_iter().filter(|r| r.client == client || r.group_rows.iter().any(|m| m.client == client)).collect()
        }
        _ => rows,
    }
}

/// The tools the filter strip offers, in catalog order (unknown ids first, as
/// upstream's `order.get(id) ?? -1`). Empty when fewer than two tools are
/// present: the strip is hidden then.
pub fn tool_filter_clients(rows: &[SessionRow]) -> Vec<String> {
    let mut clients: Vec<String> = rows
        .iter()
        .flat_map(|r| std::iter::once(&r.client).chain(r.group_rows.iter().map(|m| &m.client)))
        .filter(|c| !c.is_empty())
        .cloned()
        .collect();
    clients.sort();
    clients.dedup();
    clients.sort_by(|a, b| {
        let index = |id: &str| match catalog::display_index(id) {
            usize::MAX => -1i64,
            i => i as i64,
        };
        index(a).cmp(&index(b)).then_with(|| a.cmp(b))
    });
    if clients.len() < 2 { Vec::new() } else { clients }
}

/// `sessionToolSubtotal` from the period's own per-client totals.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSubtotal {
    /// `{tool} subtotal`
    pub label: String,
    /// `{percent} of total` (empty without a period total).
    pub share: String,
    pub tokens: u64,
    pub cost_label: String,
}

pub fn tool_subtotal(period: &Period, rows: &[SessionRow], client: &str) -> ToolSubtotal {
    let totals = period.clients.get(client).cloned().unwrap_or_else(|| {
        let mut t = Totals::default();
        for row in rows {
            let members: Vec<&SessionRow> =
                if row.kind == RowKind::Summary { row.group_rows.iter().collect() } else { vec![row] };
            for member in members.into_iter().filter(|m| m.kind == RowKind::Session && m.client == client) {
                t.tokens += member.value;
                t.cost_usd += member.cost;
                t.unpriced += member.unpriced;
            }
        }
        t
    });
    let total = period.totals.tokens;
    let share = if total > 0 {
        let share = totals.tokens as f64 / total as f64;
        let percent = if share > 0.0 && share < 0.005 {
            "<1%".to_string()
        } else {
            format!("{}%", (share * 100.0).round() as i64)
        };
        crate::l10n::tr("sessions.toolSubtotalShare", "{percent} of total", &[("percent", &percent)])
    } else {
        String::new()
    };
    ToolSubtotal {
        label: crate::l10n::tr("sessions.toolSubtotal", "{tool} subtotal", &[("tool", &catalog::client_label(client))]),
        share,
        tokens: totals.tokens,
        cost_label: format::cost_label(totals.cost_usd, totals.unpriced),
    }
}

/// `breakdownPage` for the session list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Page {
    pub page: usize,
    pub page_count: usize,
    /// 1-based first row shown (0 when empty).
    pub start: usize,
    pub end: usize,
    pub total: usize,
    pub paginated: bool,
}

impl Page {
    pub fn range(&self) -> std::ops::Range<usize> {
        if self.total == 0 { 0..0 } else { self.start - 1..self.end }
    }

    /// `sessions.pageRange`
    pub fn label(&self) -> String {
        crate::l10n::tr(
            "sessions.pageRange",
            "{start}–{end} of {total}",
            &[("start", &self.start.to_string()), ("end", &self.end.to_string()), ("total", &self.total.to_string())],
        )
    }
}

pub fn page(total: usize, requested: usize, page_size: usize) -> Page {
    let page_size = page_size.max(1);
    if total <= page_size {
        return Page { page: 0, page_count: 1, start: usize::from(total > 0), end: total, total, paginated: false };
    }
    let page_count = total.div_ceil(page_size);
    let page = requested.min(page_count - 1);
    let offset = page * page_size;
    Page { page, page_count, start: offset + 1, end: total.min(offset + page_size), total, paginated: true }
}

/// `barScaleMax` + `rowWidth`: share of the widest bar, with a 2% floor for
/// any non-zero value.
pub fn bar_fraction(value: u64, max: u64) -> f32 {
    if value == 0 || max == 0 {
        return 0.0;
    }
    (value as f32 / max as f32 * 100.0).clamp(2.0, 100.0) / 100.0
}

// ------------------------------------------------------------------ labels

/// `sessionModelLabel` of a session ([`model_label_from`]).
pub fn model_label(session: &Session) -> String {
    let models: BTreeMap<String, u64> = session.models.iter().map(|(m, t)| (m.clone(), t.tokens)).collect();
    model_label_from(&models, session.meta.latest_model.as_deref())
}

/// The latest model, else the most used one, and `+N` for the others.
///
/// Upstream says "N models" when it does not know the latest of several, as
/// for an archived session. The user chose one style for every row instead;
/// the tooltip says which of the two the label names.
pub fn model_label_from(models: &BTreeMap<String, u64>, latest: Option<&str>) -> String {
    let latest = latest.map(str::trim).filter(|l| !l.is_empty());
    let Some(lead) = latest.or_else(|| top_model(models)) else { return String::new() };
    let others = models.iter().filter(|(m, t)| **t > 0 && m.as_str() != lead).count();
    if others > 0 { format!("{lead} +{others}") } else { lead.to_string() }
}

/// The named model with the most tokens; of several, the first by name.
fn top_model(models: &BTreeMap<String, u64>) -> Option<&str> {
    let named = models.iter().filter(|(m, t)| !m.is_empty() && **t > 0);
    named.max_by(|a, b| a.1.cmp(b.1).then_with(|| b.0.cmp(a.0))).map(|(m, _)| m.as_str())
}

/// `messageLabel`: Tokscale's usage-bearing replies, shown as calls.
pub fn message_label(count: u64) -> String {
    match count {
        0 => String::new(),
        1 => "1 call".into(),
        n => format!("{} calls", format::number(n)),
    }
}

/// `sessionCacheHitPercent`: none when the session reports no cache traffic.
pub fn cache_hit_percent(session: &Session) -> Option<f64> {
    let t = &session.totals;
    if t.cache_read == 0 && t.cache_write == 0 {
        return None;
    }
    let b = TokenBreakdown::from_totals(t);
    let input = b.cache_read + b.cache_miss;
    (input > 0).then(|| b.cache_read as f64 / input as f64 * 100.0)
}

/// `cacheHitLabel`
pub fn cache_hit_label(session: &Session) -> String {
    match cache_hit_percent(session) {
        None => String::new(),
        Some(p) if p > 0.0 && p < 1.0 => "<1%".into(),
        Some(p) => format!("{}%", p.min(100.0).round() as i64),
    }
}

/// `sessionTokenRate`: timed output (never more than the output) per second.
pub fn token_rate(session: &Session) -> f64 {
    let output = session.totals.output.min(session.timed_output_tokens);
    if session.timed_duration_ms > 0 && output > 0 {
        output as f64 * 1000.0 / session.timed_duration_ms as f64
    } else {
        0.0
    }
}

/// `tokenRateLabel`
pub fn token_rate_label(session: &Session) -> String {
    let rate = token_rate(session).round() as u64;
    if rate > 0 { format!("{} tok/s", format::number(rate)) } else { String::new() }
}

fn uuid_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i)[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}").unwrap())
}

/// `sessionIds`: the display ids inside a raw session id.
pub fn session_ids(id: &str) -> Vec<String> {
    static ROLLOUT: OnceLock<Regex> = OnceLock::new();
    static STAMP: OnceLock<Regex> = OnceLock::new();
    let trimmed = id.trim();
    let raw =
        if trimmed.len() >= 9 && trimmed[..9].eq_ignore_ascii_case("reasonix:") { &trimmed[9..] } else { trimmed };
    if raw.is_empty() || raw.to_lowercase().starts_with("reasonix-stats:") {
        return Vec::new();
    }
    let uuids: Vec<String> = uuid_re().find_iter(raw).map(|m| m.as_str().to_string()).collect();
    if uuids.len() > 1 {
        return uuids;
    }
    let rollout =
        ROLLOUT.get_or_init(|| Regex::new(r"^rollout-\d{4}-\d{2}-\d{2}T\d{2}[:-]\d{2}[:-]\d{2}-(.+)$").unwrap());
    if let Some(caps) = rollout.captures(raw) {
        return vec![uuids.into_iter().next().unwrap_or_else(|| caps[1].to_string())];
    }
    let stamp = STAMP.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}[:-]\d{2}").unwrap());
    if stamp.is_match(raw) {
        return Vec::new();
    }
    vec![raw.to_string()]
}

/// `sessionIdLabel`
pub fn session_id_label(id: &str) -> String {
    session_ids(id).join(" · ")
}

/// `sessionDetailIdLabel` without a transcript: Codex shows one id or none.
pub fn detail_id_label(client: &str, id: &str) -> String {
    if client != "codex" {
        return session_id_label(id);
    }
    let ids = session_ids(id);
    if ids.len() == 1 { ids[0].clone() } else { String::new() }
}

/// `sessionTitleForDisplay`: OMP prefixes its titles with a private-use icon.
pub fn title_for_display(client: &str, title: &str) -> String {
    static OMP: OnceLock<Regex> = OnceLock::new();
    let title = title.trim();
    if client != "omp" {
        return title.to_string();
    }
    let re = OMP.get_or_init(|| {
        Regex::new(r"^[\x{E000}-\x{F8FF}\x{F0000}-\x{FFFFD}\x{100000}-\x{10FFFD}] ([A-Z0-9]{1,6}: \S)").unwrap()
    });
    re.replace(title, "$1").into_owned()
}

// -------------------------------------------------------------------- time

/// Days since 1970-01-01 → (year, month 1–12, day).
pub(crate) fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

struct LocalTime {
    date: (i64, u32, u32),
    hour: i64,
    minute: i64,
}

fn local(ms: i64, offset_secs: i32) -> LocalTime {
    let secs = ms.div_euclid(1000) + offset_secs as i64;
    let days = secs.div_euclid(86_400);
    let of_day = secs.rem_euclid(86_400);
    LocalTime { date: civil_from_days(days), hour: of_day / 3600, minute: of_day % 3600 / 60 }
}

/// `compactSessionTime`: `HH:MM` today, `MM/DD HH:MM` otherwise.
pub fn compact_time(ms: i64, clock: Clock) -> String {
    if ms <= 0 {
        return String::new();
    }
    let t = local(ms, clock.utc_offset_secs);
    let now = local(clock.now_ms, clock.utc_offset_secs);
    let time = format!("{:02}:{:02}", t.hour, t.minute);
    if t.date == now.date { time } else { format!("{:02}/{:02} {time}", t.date.1, t.date.2) }
}

/// `sessionAgeShort`: `<1m`, `28m`, `3h`, `2d`.
pub fn age_short(ms: i64, now_ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let minutes = ((now_ms - ms).max(0) as f64 / 60_000.0).round() as i64;
    if minutes < 1 {
        return "<1m".into();
    }
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 {
        return format!("{hours}h");
    }
    format!("{}d", (hours as f64 / 24.0).round() as i64)
}

// ---------------------------------------------------------- detail summary

/// One per-model line on the Session Details page (`detail-turn` split).
#[derive(Debug, Clone, PartialEq)]
pub struct ModelLine {
    pub model: String,
    /// `in X · out Y · cache Z`
    pub split: String,
    pub tokens: u64,
    pub cost_label: String,
}

/// The session's models, heaviest first, with the turn rows' token split
/// (cache folds reads and writes so the parts sum to the total).
pub fn model_lines(session: &Session) -> Vec<ModelLine> {
    let mut models: Vec<(&String, &Totals)> = session.models.iter().filter(|(_, t)| t.tokens > 0).collect();
    models.sort_by(|a, b| b.1.tokens.cmp(&a.1.tokens).then_with(|| a.0.cmp(b.0)));
    models
        .into_iter()
        .map(|(model, t)| {
            let cache = t.cache_read + t.cache_write;
            let output = t.output.min(t.tokens.saturating_sub(cache));
            let input = t.tokens.saturating_sub(cache + output);
            ModelLine {
                model: model.clone(),
                split: format!(
                    "in {} · out {} · cache {}",
                    format::number(input),
                    format::number(output),
                    format::number(cache)
                ),
                tokens: t.tokens,
                cost_label: format::cost_label(t.cost_usd, t.unpriced),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOUR: i64 = 3_600_000;
    // 2026-12-18 19:55:00 UTC
    const NOW: i64 = 1_797_623_700_000;

    fn clock() -> Clock {
        Clock { now_ms: NOW, utc_offset_secs: 0 }
    }

    fn session(client: &str, id: &str, tokens: u64, last: i64) -> Session {
        let mut s = Session {
            client: client.into(),
            session_id: id.into(),
            totals: Totals { tokens, cost_usd: tokens as f64 / 1e6, ..Default::default() },
            last_active_ms: Some(last),
            ..Default::default()
        };
        s.models.insert("model-a".into(), s.totals.clone());
        s
    }

    fn period(sessions: Vec<Session>) -> Period {
        let mut p = Period::default();
        for s in sessions {
            p.totals.tokens += s.totals.tokens;
            p.clients.entry(s.client.clone()).or_default().tokens += s.totals.tokens;
            p.sessions.insert(format!("{}:{}", s.client, s.session_id), s);
        }
        p
    }

    #[test]
    fn compact_time_shows_date_only_for_other_days() {
        assert_eq!(compact_time(NOW, clock()), "19:55");
        assert_eq!(compact_time(NOW - 20 * HOUR, clock()), "12/17 23:55");
        // +08:00 moves 19:55 UTC past midnight on the 19th.
        let east = Clock { now_ms: NOW, utc_offset_secs: 8 * 3600 };
        assert_eq!(compact_time(NOW, east), "03:55");
        assert_eq!(compact_time(NOW - 5 * HOUR, east), "12/18 22:55");
        assert_eq!(compact_time(0, clock()), "");
    }

    #[test]
    fn civil_dates_round_trip() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_805), (2026, 12, 18));
        assert_eq!(civil_from_days(-1), (1969, 12, 31));
    }

    #[test]
    fn labels_match_session_live() {
        assert_eq!(message_label(0), "");
        assert_eq!(message_label(1), "1 call");
        assert_eq!(message_label(1234), "1,234 calls");
        let mut s = session("claude", "x", 1000, NOW);
        assert_eq!(cache_hit_label(&s), "", "no cache traffic → no reading");
        s.totals.cache_read = 930;
        s.totals.output = 0;
        assert_eq!(cache_hit_label(&s), "93%");
        s.totals.cache_read = 5;
        assert_eq!(cache_hit_label(&s), "<1%");
        s.totals.output = 500;
        s.timed_output_tokens = 1410;
        s.timed_duration_ms = 10_000;
        // Timed output is clamped to the session's output.
        assert_eq!(token_rate_label(&s), "50 tok/s");
        s.timed_duration_ms = 0;
        assert_eq!(token_rate_label(&s), "");
        assert_eq!(age_short(NOW - 20_000, NOW), "<1m");
        assert_eq!(age_short(NOW - 28 * 60_000, NOW), "28m");
        assert_eq!(age_short(NOW - 3 * HOUR, NOW), "3h");
        assert_eq!(age_short(NOW - 50 * HOUR, NOW), "2d");
    }

    #[test]
    fn model_label_counts_the_other_models() {
        let mut s = session("claude", "x", 10, NOW);
        assert_eq!(model_label(&s), "model-a");
        s.models.insert("model-b".into(), Totals { tokens: 3, ..Default::default() });
        s.models.insert("model-c".into(), Totals::default());
        assert_eq!(model_label(&s), "model-a +1");
        s.models.insert("model-b".into(), Totals { tokens: 30, ..Default::default() });
        assert_eq!(model_label(&s), "model-b +1");
        s.meta.latest_model = Some("model-a".into());
        assert_eq!(model_label(&s), "model-a +1");
    }

    #[test]
    fn a_label_and_its_tooltip_name_the_same_model() {
        let of = |models: &[(&str, u64)], latest: Option<&str>| {
            let models: BTreeMap<String, u64> = models.iter().map(|(m, t)| (m.to_string(), *t)).collect();
            let total = models.values().sum();
            let lead = match model_tooltip_entries(&models, total, latest).into_iter().next() {
                Some(TooltipEntry::Full(text)) => text,
                None => String::new(),
                Some(row) => panic!("{row:?} leads"),
            };
            (model_label_from(&models, latest), lead)
        };
        let pair = |label: &str, lead: &str| (label.to_string(), lead.to_string());
        let several = [("model-a", 5), ("model-b", 90), ("model-c", 5)];
        assert_eq!(of(&several, Some("model-a")), pair("model-a +2", "Last used: model-a"));
        // Not known: the most used one, which is not said to be the last.
        assert_eq!(of(&several, None), pair("model-b +2", "Most used: model-b"));
        assert_eq!(of(&several, Some(" ")), pair("model-b +2", "Most used: model-b"));
        // Of equals the first by name.
        assert_eq!(of(&[("z", 7), ("b", 7), ("a", 1)], None), pair("b +2", "Most used: b"));
        // A single model says it all.
        assert_eq!(of(&[("model-a", 5)], Some("model-a")), pair("model-a", ""));
        assert_eq!(of(&[("model-a", 5)], None), pair("model-a", ""));
        // Tokens without a model's name are never what the label names.
        assert_eq!(of(&[("", 9), ("model-a", 5)], None), pair("model-a +1", "Most used: model-a"));
        assert_eq!(of(&[("", 9)], None), pair("", ""));
        assert_eq!(of(&[], None), pair("", ""));
    }

    #[test]
    fn a_group_names_its_main_session_s_latest_model() {
        let with = |mut s: Session, model: &str, tokens: u64| {
            s.models = [(model.to_string(), Totals { tokens, ..Default::default() })].into();
            s
        };
        let mut parent = with(session("claude", "root", 50, NOW), "model-b", 50);
        let kid = with(child("claude", "kid", "root", 200, NOW), "model-a", 200);
        let group = |parent: &Session| {
            let sessions = period(vec![parent.clone(), kid.clone()]);
            let rows = list_rows(&sessions, &ListOptions::new(clock(), SortOrder::Newest));
            (rows[0].model_label.clone(), rows[0].model_tooltip.clone())
        };
        let (label, tooltip) = group(&parent);
        assert_eq!(label, "model-a +1");
        assert_eq!(tooltip[0], TooltipEntry::Full("Most used: model-a".into()));
        assert_eq!(tooltip[1], TooltipEntry::Row("model-a".into(), "200".into(), "80%".into()));
        parent.meta.latest_model = Some("model-b".into());
        let (label, tooltip) = group(&parent);
        assert_eq!(label, "model-b +1");
        assert_eq!(tooltip[0], TooltipEntry::Full("Last used: model-b".into()));
        assert_eq!(tooltip.len(), 3);
    }

    #[test]
    fn session_ids_follow_upstream() {
        let uuid = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        assert_eq!(session_id_label("audit-warehouse-schema"), "audit-warehouse-schema");
        assert_eq!(session_id_label(&format!("rollout-2026-12-18T19-55-00-{uuid}")), uuid);
        assert_eq!(session_id_label("rollout-2026-12-18T19:55:00-abc"), "abc");
        assert_eq!(session_id_label("2026-12-18T19:55:00.jsonl"), "");
        assert_eq!(session_id_label("reasonix:abc"), "abc");
        assert_eq!(session_id_label("reasonix-stats:abc"), "");
        let two = format!("{uuid}-{uuid}");
        assert_eq!(session_id_label(&two), format!("{uuid} · {uuid}"));
        assert_eq!(detail_id_label("codex", &two), "");
        assert_eq!(title_for_display("omp", "\u{E001} AB1: Fix it"), "AB1: Fix it");
        assert_eq!(title_for_display("claude", "\u{E001} AB1: Fix it"), "\u{E001} AB1: Fix it");
    }

    #[test]
    fn rows_name_titled_project_and_bare_sessions() {
        let mut titled = session("claude", "t", 300, NOW);
        titled.title = "Migrate checkout".into();
        titled.message_count = 85;
        let mut project = session("codex", "p", 200, NOW - HOUR);
        project.project_label = "token-monitor".into();
        let bare = session("gemini", "b", 100, NOW - 2 * HOUR);
        let rows = list_rows(&period(vec![titled, project, bare]), &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!(rows.len(), 3);

        assert_eq!(rows[0].name, "Migrate checkout");
        assert_eq!(rows[0].subtitle, "Claude · model-a");
        assert_eq!(rows[0].display_subtitle(false), "model-a");
        assert_eq!(rows[0].activity, "19:55 · 85 calls");
        assert_eq!(rows[0].shown_detail(), "", "named detail-capable rows hide their id");

        assert_eq!(rows[1].name, "token-monitor");
        assert_eq!(rows[1].display_subtitle(false), "model-a");
        assert_eq!(rows[1].detail_heading.as_deref(), Some("Codex · model-a"));
        assert_eq!(rows[1].shown_detail(), "p");

        assert_eq!(rows[2].name, "Gemini CLI · model-a");
        assert_eq!(rows[2].subtitle, "17:55");
        assert_eq!(rows[2].activity, "");
        assert_eq!(rows[2].shown_detail(), "b");
    }

    #[test]
    fn sort_orders_and_filters() {
        let p = period(vec![
            session("claude", "old-big", 900, NOW - 3 * HOUR),
            session("codex", "new-small", 100, NOW),
            session("claude", "mid", 500, NOW - HOUR),
        ]);
        let ids = |rows: &[SessionRow]| rows.iter().map(|r| r.detail.clone()).collect::<Vec<_>>();
        let newest = list_rows(&p, &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!(ids(&newest), ["new-small", "mid", "old-big"]);
        let tokens = list_rows(&p, &ListOptions::new(clock(), SortOrder::MostTokens));
        assert_eq!(ids(&tokens), ["old-big", "mid", "new-small"]);
        assert_eq!(SortOrder::Newest.toggled(), SortOrder::MostTokens);

        assert_eq!(tool_filter_clients(&newest), ["claude", "codex"]);
        let claude = filter_by_tool(newest.clone(), Some("claude"));
        assert_eq!(ids(&claude), ["mid", "old-big"]);
        assert_eq!(tool_filter_clients(&claude), Vec::<String>::new());

        assert_eq!(ids(&filter_by_query(newest.clone(), "  CODEX ")), ["new-small"]);
        assert_eq!(ids(&filter_by_query(newest.clone(), "claude big")), ["old-big"]);
        assert_eq!(filter_by_query(newest.clone(), "claude nope").len(), 0);
        assert_eq!(filter_by_query(newest, "").len(), 3);

        let sub = tool_subtotal(&p, &claude, "claude");
        assert_eq!(sub.label, "Claude subtotal");
        assert_eq!(sub.tokens, 1400);
        assert_eq!(sub.share, "93% of total");
    }

    #[test]
    fn pages_like_breakdown_page() {
        let small = page(3, 5, PAGE_SIZE);
        assert!(!small.paginated);
        assert_eq!(small.range(), 0..3);
        let empty = page(0, 0, PAGE_SIZE);
        assert_eq!((empty.start, empty.end), (0, 0));
        assert_eq!(empty.range(), 0..0);
        let big = page(250, 9, PAGE_SIZE);
        assert_eq!((big.page, big.page_count, big.start, big.end), (2, 3, 201, 250));
        assert_eq!(big.label(), "201–250 of 250");
        assert_eq!(big.range(), 200..250);
    }

    #[test]
    fn bar_fraction_has_a_floor() {
        assert_eq!(bar_fraction(0, 10), 0.0);
        assert_eq!(bar_fraction(1, 1000), 0.02);
        assert_eq!(bar_fraction(500, 1000), 0.5);
    }

    #[test]
    fn demo_sessions_fill_every_period() {
        let demo = crate::demo::summary_at(NOW);
        let (today, month, all) = (&demo.today.sessions, &demo.month.sessions, &demo.all_time.sessions);
        assert!(today.len() >= 8 && month.len() > today.len() && all.len() > month.len());
        assert!(today.keys().all(|k| month.contains_key(k)) && month.keys().all(|k| all.contains_key(k)));
        let rows = list_rows(&demo.today, &ListOptions::new(clock(), SortOrder::Newest));
        let audit = rows.iter().find(|r| r.client == "grok").unwrap();
        assert_eq!((audit.shown_detail(), audit.detail_available()), ("", true));
        // The two demo subagents fold under their parent, which counts one
        // more inside itself.
        assert_eq!(rows.len(), today.len() - 2);
        let group = rows.iter().find(|r| r.subagent_group).expect("demo subagent group");
        assert_eq!(group.name, "Migrate checkout to server actions");
        assert_eq!(group.key, "session-group:subagents:claude:329ae81f-4df1-4631-a8ce-4095bd74bc1b");
        assert_eq!((group.group_rows.len(), group.subagent_count), (3, 3));
        assert_eq!(group.group_rows[0].group_role, Some("main"));
        assert_eq!(group.group_rows[0].activity, "19:55 · 85 calls · 93% · 141 tok/s");
    }

    fn child(client: &str, id: &str, parent: &str, tokens: u64, last: i64) -> Session {
        let mut s = session(client, id, tokens, last);
        s.meta.parent_session_id = parent.into();
        s
    }

    #[test]
    fn latest_model_and_effort_label_rows() {
        let mut s = session("claude", "x", 100, NOW);
        s.models.insert("model-b".into(), Totals { tokens: 40, ..Default::default() });
        s.meta.latest_model = Some("model-b".into());
        s.meta.reasoning_effort = Some("high".into());
        assert_eq!(model_label(&s), "model-b +1");
        let rows = list_rows(&period(vec![s]), &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!(rows[0].name, "Claude · model-b +1 · high");
        assert_eq!(rows[0].model_metadata_label(), "model-b +1 · high");
        // Latest first, then heaviest; no claimed model closes the list.
        assert_eq!(rows[0].model_tooltip[0], TooltipEntry::Full("Last used: model-b".into()));
        assert_eq!(rows[0].model_tooltip[1], TooltipEntry::Row("model-a".into(), "100".into(), "71%".into()));
        let mut cursor = session("cursor", "c", 10, NOW);
        cursor.meta.reasoning_effort = Some("high".into());
        let rows = list_rows(&period(vec![cursor]), &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!(rows[0].shown_effort(), None, "effort is a Claude / Codex setting");
    }

    #[test]
    fn subagents_fold_under_their_parent() {
        let parent = session("claude", "root", 500, NOW - HOUR);
        let kid = child("claude", "kid", "root", 200, NOW);
        let orphan = child("claude", "lost", "gone", 50, NOW - 2 * HOUR);
        let other = session("codex", "solo", 100, NOW - 3 * HOUR);
        let rows = list_rows(&period(vec![parent, kid, orphan, other]), &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!(rows.len(), 3);
        let group = &rows[0];
        assert_eq!(group.kind, RowKind::Summary);
        assert_eq!(group.key, "session-group:subagents:claude:root");
        assert!(group.subagent_group);
        assert_eq!(group.value, 700);
        assert_eq!(group.sort_time, NOW, "a group sorts by its newest member");
        assert_eq!(group.subagent_count_label, "1 subagents");
        assert_eq!(group.group_rows.len(), 2);
        assert_eq!(group.group_rows[0].group_role, Some("main"));
        assert_eq!(group.group_rows[1].key, "claude:kid");
        assert!(group.interactive());
        assert_eq!(group.folder_main().map(|r| r.key.as_str()), Some("claude:root"));
        assert_eq!(rows.iter().filter(|r| r.folder_main().is_some()).count(), 1);
        // The orphan stays a row of its own, labelled as a subagent.
        let lost = rows.iter().find(|r| r.key == "claude:lost").unwrap();
        assert!(lost.subagent);
        assert!(lost.subtitle.starts_with("Subagent · "), "{}", lost.subtitle);
        // Search finds a folded child through its group.
        assert_eq!(filter_by_query(rows.clone(), "kid").len(), 1);
        assert_eq!(filter_by_tool(rows.clone(), Some("claude")).len(), 2);
        let sub = tool_subtotal(&Period::default(), &rows, "claude");
        assert_eq!(sub.tokens, 750);
    }

    #[test]
    fn a_row_counts_every_subagent_its_folder_lists() {
        let nested = |mut s: Session, count: u32| {
            s.meta.nested_subagents = count;
            s
        };
        let kids = |parent: &str| {
            [
                child("claude", &format!("{parent}-k1"), parent, 20, NOW),
                child("claude", &format!("{parent}-k2"), parent, 10, NOW),
            ]
        };
        let mut sessions = vec![
            session("claude", "none", 100, NOW),
            session("claude", "listed", 100, NOW),
            nested(session("claude", "inside", 100, NOW), 3),
            nested(session("claude", "both", 100, NOW), 3),
        ];
        sessions.extend(kids("listed"));
        // What a subagent counts inside itself is in no folder.
        sessions.extend(kids("both").map(|kid| nested(kid, 5)));
        for titles_enabled in [true, false] {
            let options = ListOptions { titles_enabled, ..ListOptions::new(clock(), SortOrder::Newest) };
            let rows = list_rows(&period(sessions.clone()), &options);
            assert_eq!(rows.len(), 4);
            let of = |id: &str| rows.iter().find(|r| r.session_id == id).unwrap();
            let count = |id: &str| (of(id).subagent_count, of(id).subagent_count_label.as_str());
            assert_eq!(count("none"), (0, ""));
            assert_eq!(count("listed"), (2, "2 subagents"));
            assert_eq!(count("inside"), (3, "3 subagents"));
            assert_eq!(count("both"), (5, "5 subagents"));
            // Without rows of their own there is no group: the row opens
            // its session, and says the rest as before.
            let inside = of("inside");
            assert_eq!((inside.kind, inside.key.as_str()), (RowKind::Session, "claude:inside"));
            assert_eq!(inside.display_subtitle(true), inside.subtitle);
            let members = &of("both").group_rows;
            assert_eq!(members.iter().map(|r| r.subagent_count).collect::<Vec<_>>(), [3, 0, 0]);
            assert_eq!(filter_by_query(rows.clone(), "subagents").len(), 3);
        }
        // A subagent without its main session in the period is no folder.
        let lost = nested(child("claude", "lost", "gone", 50, NOW), 2);
        let rows = list_rows(&period(vec![lost]), &ListOptions::new(clock(), SortOrder::Newest));
        assert_eq!((rows[0].subagent, rows[0].subagent_count), (true, 0));
    }

    #[test]
    fn hidden_titles_leave_no_trace() {
        let titled = |mut s: Session, project: &str| {
            s.title = "Secret plan".into();
            s.project_label = project.into();
            s
        };
        let root = titled(session("claude", "0199a1b2-c3d4-7e5f", 100, NOW), "app");
        let kid = titled(child("claude", "agent-7f3a9c21d0", "0199a1b2-c3d4-7e5f", 20, NOW), "");
        let solo = titled(session("codex", "0288b2c3-d4e5-8f60", 50, NOW - HOUR), "");
        let mut native = titled(session("grok", "chat", 0, NOW - 2 * HOUR), "site");
        native.meta.detail_available = true;
        let natives = BTreeMap::from([("grok:chat".to_string(), native)]);
        let p = period(vec![root, kid, solo]);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.native_sessions = Some(&natives);
        options.titles_enabled = false;

        // The Sessions list keeps the tool and model.
        let mut rows = list_rows(&p, &options);
        let names = |rows: &[SessionRow]| rows.iter().map(|r| r.name.clone()).collect::<Vec<_>>();
        assert_eq!(names(&rows), ["Claude · model-a", "Codex · model-a", "Grok Build"]);
        assert!(filter_by_query(rows.clone(), "secret").is_empty());
        assert!(rows.iter().flat_map(|r| &r.group_rows).all(|m| m.session_title.is_empty() && !m.titled));

        // The Dashboard names the project, else the id.
        name_by_project_or_id(&mut rows, usize::MAX);
        assert_eq!(names(&rows), ["app", "0288b2c3-d4e5-8f60", "site"]);
        assert_eq!(names(&rows[0].group_rows), ["app", "agent-7f3a9c21d0"]);

        // The compact surfaces cut the id.
        assert_eq!(names(&compact_rows(&p, &options))[..2], ["app", "0288b2c3-d4e"]);
        options.titles_enabled = true;
        assert_eq!(names(&compact_rows(&p, &options)), ["Secret plan"; 3]);
    }

    #[test]
    fn compact_rows_fold_subagents_only() {
        let mut root = session("claude", "root", 500, NOW - HOUR);
        root.project_label = "app".into();
        let kid = child("claude", "kid", "root", 200, NOW);
        let orphan = child("codex", "lost", "gone", 50, NOW - 2 * HOUR);
        let mut reviews = [session("codex", "rev", 30, NOW - 3 * HOUR), session("codex", "rev2", 20, NOW - 4 * HOUR)];
        reviews.iter_mut().for_each(|r| r.meta.session_kind = "background-review".into());
        let bot = session("cursor", "sand-subagent-1", 40, NOW - 5 * HOUR);
        let bot2 = session("cursor", "sand-subagent-2", 40, NOW - 6 * HOUR);
        let p = period([vec![root, kid, orphan, bot, bot2], reviews.to_vec()].concat());
        let live = LiveFactsMap::from([(
            "claude:root".to_string(),
            LiveFacts { context_tokens: 75, context_window: 100, turn_ended: Some(true), ..Default::default() },
        )]);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.live = &live;
        let rows = compact_rows(&p, &options);
        let keys: Vec<&str> = rows.iter().map(|r| r.status_row().key.as_str()).collect();
        let expected = ["claude:root", "codex:lost", "codex:rev", "codex:rev2", "cursor:sand-subagent-1"];
        assert_eq!(keys[..5], expected);
        assert_eq!(rows.len(), 6);

        // The main session's row, as the Sessions list has it.
        let listed = list_rows(&p, &options).into_iter().find(|r| r.subagent_group).unwrap();
        let group = &rows[0];
        assert_eq!((group.value, group.cost), (listed.value, listed.cost));
        assert_eq!((group.value, group.sort_time), (700, NOW));
        assert_eq!(group.activity_state, ActivityState::Running, "its subagent is at work");
        assert_eq!(group.context, listed.context);
        assert_eq!(group.name, "app", "an untitled one goes by its project");
        assert!(rows[1].subagent, "its main session has no usage in the period");
        assert!(rows[2..4].iter().all(|r| r.name == "Codex · model-a"));
    }

    #[test]
    fn rows_open_their_own_session_again() {
        const ROOT: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let at = |mut s: Session, path: &str| {
            s.project_path = path.into();
            s
        };
        let root = at(session("claude", ROOT, 500, NOW - HOUR), "/srv/app");
        let kid = at(child("claude", "agent-7f3a9c21", ROOT, 200, NOW), "/srv/app");
        let mut review = at(session("codex", "rev", 30, NOW - 2 * HOUR), "/srv/app");
        review.meta.session_kind = "background-review".into();
        let mut review2 = review.clone();
        review2.session_id = "rev2".into();
        let mut chat = at(session("grok", ROOT, 0, NOW - 3 * HOUR), "/srv/app");
        chat.meta.native_row = true;
        chat.meta.detail_available = true;
        let natives = BTreeMap::from([(format!("grok:{ROOT}"), chat)]);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.native_sessions = Some(&natives);
        let rows = list_rows(&period(vec![root, kid, review, review2]), &options);

        // A group stands for its main session.
        let group = &rows[0];
        assert!(group.subagent_group);
        assert_eq!((group.session_id.as_str(), group.project_path.as_str()), (ROOT, "/srv/app"));
        let command = format!("cd /srv/app && claude --resume {ROOT}");
        assert_eq!(group.resume_command(&group.project_path), Some(command));
        let kid = &group.group_rows[1];
        assert_eq!((kid.session_id.as_str(), kid.resume_command("/srv/app")), ("agent-7f3a9c21", None));
        // The reviews are no session.
        let reviews = rows.iter().find(|r| r.kind == RowKind::Summary && !r.subagent_group).unwrap();
        assert_eq!((reviews.session_id.as_str(), reviews.project_path.as_str()), ("", ""));
        assert_eq!(reviews.resume_command("/srv/app"), None);
        // A row from the Cursor CLI's chats opens there, not in Grok.
        let chat = rows.iter().find(|r| r.client == "grok").unwrap();
        assert_eq!(chat.resume_command("/srv/app"), Some(format!("cd /srv/app && cursor-agent --resume {ROOT}")));
        // An archived session has no files left to open.
        let archived = SessionRow { archived: true, ..group.clone() };
        assert_eq!(archived.resume_command("/srv/app"), None);
    }

    #[test]
    fn a_group_without_readable_transcripts_keeps_its_page() {
        let rows = list_rows(
            &period(vec![session("zcode", "root", 500, NOW), child("zcode", "kid", "root", 200, NOW)]),
            &ListOptions::new(clock(), SortOrder::Newest),
        );
        assert!(rows[0].subagent_group && rows[0].interactive());
        assert_eq!(rows[0].folder_main(), None);
    }

    #[test]
    fn reviews_and_grok_bots_get_one_row_each() {
        let mut review = session("codex", "rev", 30, NOW - HOUR);
        review.meta.session_kind = "background-review".into();
        let mut review2 = session("codex", "rev2", 20, NOW);
        review2.meta.session_kind = "background-review".into();
        let bot = session("cursor", "sand-subagent-1", 40, NOW - 2 * HOUR);
        let mut bot_model = session("cursor", "b2", 10, NOW - 3 * HOUR);
        bot_model.models.insert("grok-bot-x".into(), Totals { tokens: 10, ..Default::default() });
        let rows = list_rows(
            &period(vec![review, review2, bot, bot_model, session("claude", "c", 5, NOW - 4 * HOUR)]),
            &ListOptions::new(clock(), SortOrder::Newest),
        );
        let reviews = rows.iter().find(|r| r.key == "session-group:codex-auto-review").unwrap();
        assert_eq!(reviews.name, "Codex Auto Review");
        assert_eq!(reviews.detail, "2 background runs");
        assert_eq!(reviews.subtitle, "Latest 19:55 · 20", "the newest run's tokens");
        assert_eq!(reviews.value, 50);
        let bots = rows.iter().find(|r| r.key == "session-group:cursor-grok-bot").unwrap();
        assert_eq!(bots.detail, "2 activity records");
        assert_eq!(rows.len(), 3);
    }

    #[test]
    fn live_facts_drive_state_and_gauges() {
        let s = session("claude", "x", 10, NOW - 60_000);
        let mut live = LiveFactsMap::new();
        live.insert(
            "claude:x".into(),
            LiveFacts {
                context_tokens: 75,
                context_window: 100,
                prompt_cache: Some((NOW - 60_000, 300)),
                ..Default::default()
            },
        );
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.live = &live;
        let p = period(vec![s]);
        let row = &list_rows(&p, &options)[0];
        assert_eq!(row.activity_state, ActivityState::Running);
        assert_eq!(row.context.map(|c| c.percent_used), Some(75));
        assert_eq!(row.prompt_cache.map(|c| c.2), Some(4));
        live.get_mut("claude:x").unwrap().turn_ended = Some(true);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.live = &live;
        assert_eq!(list_rows(&p, &options)[0].activity_state, ActivityState::Ended);
        assert!(next_status_change_at(&p, &live, NOW) > NOW);
    }

    #[test]
    fn remote_devices_need_a_named_other_device() {
        let dev = SourceDevice { device_id: "m1".into(), name: "M1".into(), ..Default::default() };
        assert!(remote_session_device(Some(&dev), "me").is_some());
        assert!(remote_session_device(Some(&dev), "m1").is_none());
        assert!(remote_session_device(Some(&dev), "").is_none());
    }

    #[test]
    fn archive_keeps_latest_model_and_effort() {
        let mut s = session("codex", "x", 10, NOW);
        s.meta.latest_model = Some("gpt-5.5".into());
        s.meta.reasoning_effort = Some("high".into());
        let json = crate::archive::session_to_json(&s);
        assert_eq!(json["latestModel"], "gpt-5.5");
        assert_eq!(json["reasoningEffort"], "high");
        let back = crate::archive::session_from_json(&json, None).unwrap();
        assert_eq!(back.meta.latest_model.as_deref(), Some("gpt-5.5"));
        assert_eq!(back.meta.reasoning_effort.as_deref(), Some("high"));
        // A metadata miss on the same observation keeps the saved settings…
        let miss = session("codex", "x", 10, NOW);
        let kept = crate::archive::with_retained_settings(&miss, Some(&back)).unwrap();
        assert_eq!(kept.meta.reasoning_effort.as_deref(), Some("high"));
        // …a newer observation is never filled.
        let newer = session("codex", "x", 10, NOW + 1);
        assert!(crate::archive::with_retained_settings(&newer, Some(&back)).is_none());
    }

    #[test]
    fn native_reasonix_rows_join_the_list() {
        let mut native = session("reasonix", "reasonix:br-1", 120, NOW);
        native.title = "Refactor".into();
        native.meta.native_row = true;
        native.meta.detail_available = true;
        native.message_count = 2;
        let mut natives = BTreeMap::new();
        natives.insert("reasonix:br-1".to_string(), native);
        let p = period(vec![session("claude", "c", 50, NOW - HOUR)]);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.native_sessions = Some(&natives);
        let rows = list_rows(&p, &options);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].name, "Refactor");
        assert_eq!(rows[0].activity, "19:55 · 2 calls");
        assert!(rows[0].detail_available(), "a Reasonix row with a transcript opens Details");
        let mut closed = rows[0].clone();
        closed.session_detail_available = false;
        assert!(!closed.detail_available());
    }

    #[test]
    fn rows_open_when_their_client_s_records_are_read() {
        let mut archived = session("droid", "old", 10, NOW);
        archived.archived = true;
        let p = period(vec![
            session("droid", "d", 10, NOW),
            archived,
            session("grok", "g", 10, NOW),
            child("grok", "g-sub", "g", 10, NOW),
            session("cursor", "c", 10, NOW),
            session("reasonix", "r", 10, NOW),
        ]);
        let chat = |id: &str, readable: bool| {
            let mut s = session("grok", id, 0, NOW);
            (s.meta.native_row, s.meta.detail_available, s.meta.token_data_unavailable) = (true, readable, true);
            (format!("grok:{id}"), s)
        };
        let natives = BTreeMap::from([chat("chat", true), chat("empty", false)]);
        let mut options = ListOptions::new(clock(), SortOrder::Newest);
        options.native_sessions = Some(&natives);
        let rows = list_rows(&p, &options);
        let row = |id: &str| rows.iter().find(|r| r.session_id == id).unwrap();
        for (id, opens) in [("d", true), ("old", true), ("chat", true), ("empty", false), ("c", false), ("r", false)] {
            assert_eq!((row(id).detail_available(), row(id).interactive()), (opens, opens), "{id}");
        }
        // Grok's own sessions, one with subagents too: it opens its main one.
        let group = row("g");
        assert_eq!(group.folder_main().map(|m| m.key.as_str()), Some("grok:g"));
        assert!(group.group_rows.iter().all(SessionRow::detail_available));
        assert!(detail_available("droid") && !detail_available("grok") && !detail_available("cursor"));
    }

    #[test]
    fn model_lines_split_tokens() {
        let mut s = session("claude", "x", 0, NOW);
        s.models.clear();
        s.models.insert(
            "a".into(),
            Totals {
                tokens: 3_052_800,
                cache_read: 3_000_000,
                cache_write: 26_000,
                output: 7_200,
                cost_usd: 15.08,
                ..Default::default()
            },
        );
        s.models.insert("b".into(), Totals { tokens: 10, ..Default::default() });
        let lines = model_lines(&s);
        assert_eq!(lines[0].model, "a");
        assert_eq!(lines[0].split, "in 19,600 · out 7,200 · cache 3,026,000");
        assert_eq!(lines[0].cost_label, "$15.08");
        assert_eq!(lines[1].model, "b");
    }
}
