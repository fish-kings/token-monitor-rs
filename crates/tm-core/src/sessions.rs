//! Sessions list presentation: row labels, sort orders, search, the tool
//! filter strip, paging and the compact time labels.
//!
//! Ports of upstream `renderer/sessionRows.js` (`sessionRowsForPeriod`,
//! `sessionListRows`, `groupSessionRows` sort, `filterSessionRows`,
//! `sessionIdLabel`, `sessionToolSubtotal`), `renderer/sessionToolFilter.js`,
//! `renderer/breakdownRenderPolicy.js` (`breakdownPage`, `rowWidth`) and the
//! label helpers in `src/shared/sessionLive.js` (`compactSessionTime`,
//! `sessionModelLabel`, `messageLabel`, `tokenRateLabel`, `cacheHitLabel`).
//!
//! Not ported because the collector does not record the inputs yet: reasoning
//! effort, latest model, subagent / background-review / Grok Bot grouping,
//! running state and the context / prompt-cache gauges, and remote source
//! devices. Archived sessions (replayed from the session archive) lead their
//! activity line with "Archived".

use std::sync::OnceLock;

use regex::Regex;

use crate::catalog;
use crate::format;
use crate::usage::{Period, Session, TokenBreakdown, Totals};

/// `SESSION_BREAKDOWN_PAGE_SIZE`
pub const PAGE_SIZE: usize = 100;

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

/// One row of the Sessions list.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRow {
    /// The `Period.sessions` key (`client:sessionId`).
    pub key: String,
    pub client: String,
    pub client_label: String,
    /// `.row-title`
    pub name: String,
    /// `.row-subtitle` before `sessionSubtitleForDisplay`.
    pub subtitle: String,
    /// `.row-activity` (empty when the subtitle already carries it).
    pub activity: String,
    /// `time · calls · cache · tok/s`
    pub activity_summary: String,
    /// The session id label (`.row-detail`).
    pub detail: String,
    /// The title Session Details shows for a project-named row.
    pub detail_heading: Option<String>,
    /// The session's own title (after `sessionTitleForDisplay`).
    pub session_title: String,
    pub model_label: String,
    pub value: u64,
    pub cost: f64,
    pub unpriced: u64,
    /// Last (or first) activity in epoch ms; 0 when unknown.
    pub sort_time: i64,
    /// `${clientLabel} session ${detail}` (the row's accessible title).
    pub title: String,
}

impl SessionRow {
    /// `sessionRowDetailAvailable`: clients whose transcripts Session Details
    /// can read.
    pub fn detail_available(&self) -> bool {
        detail_available(&self.client)
    }

    /// `sessionSubtitleForDisplay`: a row that shows the tool's icon drops the
    /// tool name the icon already says.
    pub fn display_subtitle(&self, keep_client: bool) -> String {
        subtitle_for_display(&self.client_label, &self.subtitle, keep_client)
    }

    /// `updateRow`: named sessions move the id into Details; a project-named
    /// or non-interactive row keeps it visible.
    pub fn shown_detail(&self) -> &str {
        if self.detail_available() && !self.activity.is_empty() && self.detail_heading.is_none() {
            ""
        } else {
            &self.detail
        }
    }

    fn haystack(&self) -> String {
        [
            &self.name,
            &self.title,
            &self.detail,
            &self.subtitle,
            &self.activity,
            &self.activity_summary,
            &self.client,
            &self.client_label,
            &self.model_label,
        ]
        .iter()
        .filter(|v| !v.trim().is_empty())
        .map(|v| v.trim())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase()
    }
}

/// `sessionRowDetailAvailable` (Reasonix needs a per-session flag we do not
/// collect, so it stays closed).
pub fn detail_available(client: &str) -> bool {
    matches!(
        client,
        "antigravity" | "claude" | "codebuddy" | "codex" | "opencode" | "dsh" | "workbuddy" | "pi" | "omp" | "senpi"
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

/// `sessionRowsForPeriod` + `sessionListRows` (titles on), sorted by `order`.
pub fn rows_for_period(period: &Period, clock: Clock, order: SortOrder) -> Vec<SessionRow> {
    let mut rows: Vec<SessionRow> =
        period.sessions.iter().filter_map(|(key, session)| session_row(key, session, clock)).collect();
    sort_rows(&mut rows, order);
    rows
}

fn session_row(key: &str, session: &Session, clock: Clock) -> Option<SessionRow> {
    let value = session.totals.tokens;
    if value == 0 || session.client.trim().is_empty() {
        return None;
    }
    let client = session.client.trim().to_string();
    let client_label = catalog::client_label(&client);
    let model_label = model_label(session);
    let title_parts = [client_label.as_str(), model_label.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    let session_title = title_for_display(&client, &session.title);
    let sort_time = session.last_active_ms.or(session.first_active_ms).unwrap_or(0);
    let archived_label =
        if session.archived { crate::l10n::tr("session.archived", "Archived", &[]).to_string() } else { String::new() };
    let activity_summary = [
        archived_label,
        sort_time_label(session, clock),
        message_label(session.message_count),
        cache_hit_label(session),
        token_rate_label(session),
    ]
    .into_iter()
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let detail = session_id_label(if session.session_id.is_empty() { key } else { &session.session_id });
    let title =
        if detail.is_empty() { format!("{client_label} session") } else { format!("{client_label} session {detail}") };

    let titled = !session_title.is_empty();
    let project = session.project_label.trim();
    let (name, subtitle, activity, detail_heading) = if titled {
        (session_title.clone(), title_parts, activity_summary.clone(), None)
    } else if !project.is_empty() {
        // `sessionListRows`: a project identifies an untitled row.
        (project.to_string(), title_parts.clone(), activity_summary.clone(), Some(title_parts))
    } else {
        (title_parts, activity_summary.clone(), String::new(), None)
    };
    Some(SessionRow {
        key: key.to_string(),
        client,
        client_label,
        name,
        subtitle,
        activity,
        activity_summary,
        detail,
        detail_heading,
        session_title,
        model_label,
        value,
        cost: session.totals.cost_usd,
        unpriced: session.totals.unpriced,
        sort_time,
        title,
    })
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
        Some(client) if !client.is_empty() => rows.into_iter().filter(|r| r.client == client).collect(),
        _ => rows,
    }
}

/// The tools the filter strip offers, in catalog order (unknown ids first, as
/// upstream's `order.get(id) ?? -1`). Empty when fewer than two tools are
/// present: the strip is hidden then.
pub fn tool_filter_clients(rows: &[SessionRow]) -> Vec<String> {
    let mut clients: Vec<String> = rows.iter().map(|r| r.client.clone()).collect();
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
        for row in rows.iter().filter(|r| r.client == client) {
            t.tokens += row.value;
            t.cost_usd += row.cost;
            t.unpriced += row.unpriced;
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

/// `sessionModelLabel` (no latest-model data yet): the single model, or
/// "N models".
pub fn model_label(session: &Session) -> String {
    let models: Vec<&String> = session.models.iter().filter(|(_, t)| t.tokens > 0).map(|(m, _)| m).collect();
    match models.len() {
        0 => String::new(),
        1 => models[0].clone(),
        n => format!("{n} models"),
    }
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
    fn model_label_counts_models() {
        let mut s = session("claude", "x", 10, NOW);
        assert_eq!(model_label(&s), "model-a");
        s.models.insert("model-b".into(), Totals { tokens: 3, ..Default::default() });
        s.models.insert("model-c".into(), Totals::default());
        assert_eq!(model_label(&s), "2 models");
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
        let bare = session("cursor", "b", 100, NOW - 2 * HOUR);
        let rows = rows_for_period(&period(vec![titled, project, bare]), clock(), SortOrder::Newest);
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

        assert_eq!(rows[2].name, "Cursor · model-a");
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
        let newest = rows_for_period(&p, clock(), SortOrder::Newest);
        assert_eq!(ids(&newest), ["new-small", "mid", "old-big"]);
        let tokens = rows_for_period(&p, clock(), SortOrder::MostTokens);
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
        let rows = rows_for_period(&demo.today, clock(), SortOrder::Newest);
        assert_eq!(rows[0].name, "Migrate checkout to server actions");
        assert_eq!(rows[0].activity, "19:55 · 85 calls · 93% · 141 tok/s");
        let audit = rows.iter().find(|r| r.client == "cursor").unwrap();
        assert_eq!(audit.shown_detail(), "audit-warehouse-schema");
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
