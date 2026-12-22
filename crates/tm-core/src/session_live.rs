//! Live session activity (upstream `src/shared/sessionLive.js` +
//! `sessionActivityProviders.js`): whether a session is running, waiting
//! for the user, has just ended its turn or is idle, from its last use, the
//! transcript's turn boundary (`turnEnded`, Codex `waitingForInput`) and a
//! short-lived provider observation (`liveActivity`). Also the context
//! headroom and Claude prompt-cache readings the session rows share.
//!
//! The facts come from the transcript / registry readers in
//! `tm_collector::session_activity`; this module only decides.

use std::collections::BTreeMap;

/// `RUNNING_WINDOW_MS`: how recently a transcript must have moved.
pub const RUNNING_WINDOW_MS: i64 = 10 * 60 * 1000;
/// `LIVE_ACTIVITY_TTL_MS`: a provider observation's lease.
pub const LIVE_ACTIVITY_TTL_MS: i64 = 30_000;

/// `SESSION_ACTIVITY_CLIENTS`: clients with a live activity provider.
pub const SESSION_ACTIVITY_CLIENTS: [&str; 3] = ["claude", "codex", "antigravity"];

/// `isSessionActivityClient`
pub fn is_session_activity_client(client: &str) -> bool {
    SESSION_ACTIVITY_CLIENTS.contains(&client)
}

/// `sessionActivityState` result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ActivityState {
    Running,
    Waiting,
    Ended,
    #[default]
    Idle,
}

impl ActivityState {
    pub fn id(self) -> &'static str {
        match self {
            ActivityState::Running => "running",
            ActivityState::Waiting => "waiting",
            ActivityState::Ended => "ended",
            ActivityState::Idle => "idle",
        }
    }

    /// Running or waiting: the session is live.
    pub fn is_live(self) -> bool {
        matches!(self, ActivityState::Running | ActivityState::Waiting)
    }
}

/// A provider observation's state (`liveActivity.state`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObservedState {
    Running,
    Waiting,
    Idle,
    Unknown,
}

impl ObservedState {
    pub fn parse(value: &str) -> Option<Self> {
        Some(match value {
            "running" => ObservedState::Running,
            "waiting" => ObservedState::Waiting,
            "idle" => ObservedState::Idle,
            "unknown" => ObservedState::Unknown,
            _ => return None,
        })
    }
}

/// `liveActivity`: `{ state, observedAt }` (`normalizeLiveActivity`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LiveActivity {
    pub state: ObservedState,
    pub observed_at_ms: i64,
}

/// A session's activity facts beyond its accounting row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct LiveFacts {
    /// `turnEnded`: `Some(true)` after a completed / aborted turn,
    /// `Some(false)` when a new turn started, `None` without evidence.
    pub turn_ended: Option<bool>,
    /// Codex `waitingForInput`: an open `request_user_input` call.
    pub waiting_for_input: Option<bool>,
    pub live_activity: Option<LiveActivity>,
    /// Transcript context headroom (`contextTokens` / `contextWindow`).
    pub context_tokens: u64,
    pub context_window: u64,
    /// Claude prompt cache: `(observedAt, ttlSeconds)`.
    pub prompt_cache: Option<(i64, u32)>,
}

/// The session fields [`activity_state`] reads.
#[derive(Debug, Clone, Copy, Default)]
pub struct SessionRef<'a> {
    pub client: &'a str,
    pub session_id: &'a str,
    /// `lastUsedAt` in ms (0 = unknown).
    pub last_used_ms: i64,
    pub archived: bool,
    /// An Antigravity ACP display row (`native: true`).
    pub native: bool,
    /// `grokBotSession`, when the projection already decided it.
    pub grok_bot: Option<bool>,
    /// Model names with tokens, for the Grok bot check.
    pub models: &'a [&'a str],
}

/// `isGrokBotSession`
pub fn is_grok_bot_session(session: &SessionRef) -> bool {
    if session.client != "cursor" {
        return false;
    }
    if let Some(flag) = session.grok_bot {
        return flag;
    }
    let id = session.session_id.trim();
    id.strip_prefix("sand-subagent-").is_some_and(|rest| !rest.is_empty())
        || session.models.iter().any(|m| m.strip_prefix("grok-bot-").is_some_and(|rest| !rest.is_empty()))
}

/// `canReplaceLiveActivity`: a newer, non-future observation wins.
pub fn can_replace_live_activity(previous: Option<&LiveActivity>, next: &LiveActivity, now_ms: i64) -> bool {
    let incoming = next.observed_at_ms;
    let prior = previous.map_or(0, |p| p.observed_at_ms);
    incoming > 0 && incoming <= now_ms && (prior > now_ms || incoming >= prior)
}

/// `liveActivityExpiryAt`: when the observation's lease ends (0 = none).
pub fn live_activity_expiry_at(session: &SessionRef, facts: &LiveFacts, now_ms: i64) -> i64 {
    if !is_session_activity_client(session.client) || session.archived {
        return 0;
    }
    let Some(reading) = facts.live_activity else { return 0 };
    if reading.state == ObservedState::Unknown || reading.observed_at_ms <= 0 {
        return 0;
    }
    if reading.observed_at_ms > now_ms || reading.observed_at_ms + LIVE_ACTIVITY_TTL_MS <= now_ms {
        return 0;
    }
    reading.observed_at_ms + LIVE_ACTIVITY_TTL_MS
}

/// `sessionActivityState(session, now)`:
///
/// - running: the transcript moved recently and no turn end after it
/// - waiting: Codex asked the user (or a live observation says so)
/// - ended: the transcript said the turn finished (within the window)
/// - idle: quiet for longer than the window
pub fn activity_state(session: &SessionRef, facts: &LiveFacts, now_ms: i64) -> ActivityState {
    if session.archived {
        return ActivityState::Idle;
    }
    if live_activity_expiry_at(session, facts, now_ms) > 0
        && let Some(reading) = facts.live_activity
    {
        return match reading.state {
            ObservedState::Running => ActivityState::Running,
            ObservedState::Waiting => ActivityState::Waiting,
            _ => ActivityState::Idle,
        };
    }
    if session.client == "antigravity" && session.native {
        return ActivityState::Idle;
    }
    let last = session.last_used_ms;
    if last <= 0 {
        return ActivityState::Idle;
    }
    let recent = now_ms - last <= RUNNING_WINDOW_MS;
    if facts.turn_ended == Some(true) {
        return if recent { ActivityState::Ended } else { ActivityState::Idle };
    }
    if is_grok_bot_session(session) && facts.turn_ended != Some(false) {
        return ActivityState::Idle;
    }
    if recent && session.client == "codex" && facts.waiting_for_input == Some(true) {
        return ActivityState::Waiting;
    }
    if recent { ActivityState::Running } else { ActivityState::Idle }
}

/// `isRunningSession`
pub fn is_running(session: &SessionRef, facts: &LiveFacts, now_ms: i64) -> bool {
    activity_state(session, facts, now_ms) == ActivityState::Running
}

/// `sessionContextWindow` reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextReading {
    pub context_tokens: u64,
    pub context_window: u64,
    pub percent_left: u32,
    pub percent_used: u32,
    /// `contextTone`: `low`, `caution` or empty.
    pub tone: &'static str,
}

/// `CONTEXT_TONES`
pub const CONTEXT_TONES: [(&str, u32); 2] = [("low", 10), ("caution", 30)];

/// `contextTone`
pub fn context_tone(percent_left: u32) -> &'static str {
    CONTEXT_TONES.iter().find(|(_, max)| percent_left <= *max).map_or("", |(tone, _)| tone)
}

/// `sessionContextRow`
pub fn context_row(facts: &LiveFacts) -> Option<ContextReading> {
    let (tokens, window) = (facts.context_tokens, facts.context_window);
    if tokens == 0 || window == 0 {
        return None;
    }
    let left = (((window as f64 - tokens as f64) / window as f64) * 100.0).round().max(0.0) as u32;
    Some(ContextReading {
        context_tokens: tokens,
        context_window: window,
        percent_left: left,
        percent_used: 100u32.saturating_sub(left),
        tone: context_tone(left),
    })
}

/// `sessionContextForRow`: only while the session is not idle.
pub fn context_for_row(session: &SessionRef, facts: &LiveFacts, now_ms: i64) -> Option<ContextReading> {
    if activity_state(session, facts, now_ms) == ActivityState::Idle {
        return None;
    }
    context_row(facts)
}

/// `sessionPromptCacheForRow`: `(expiresAt, ttlSeconds, minutes left)`.
pub fn prompt_cache_for_row(session: &SessionRef, facts: &LiveFacts, now_ms: i64) -> Option<(i64, u32, i64)> {
    if session.archived || session.client != "claude" {
        return None;
    }
    let (observed, ttl) = facts.prompt_cache?;
    if observed <= 0 || ![300, 1800, 3600].contains(&ttl) || observed > now_ms {
        return None;
    }
    let expires = observed + i64::from(ttl) * 1000;
    if expires <= now_ms {
        return None;
    }
    Some((expires, ttl, (expires - now_ms + 59_999) / 60_000))
}

/// `nextSessionStatusChangeAt`: the next moment any session's reading
/// changes on its own (0 = none).
pub fn next_status_change_at(sessions: &[(SessionRef, LiveFacts)], now_ms: i64) -> i64 {
    let mut next = 0;
    let mut take = |at: i64| {
        if at > 0 && (next == 0 || at < next) {
            next = at;
        }
    };
    for (session, facts) in sessions {
        if let Some((expires, _, minutes)) = prompt_cache_for_row(session, facts, now_ms) {
            take(expires - (minutes - 1) * 60_000);
        }
        if session.archived {
            continue;
        }
        take(live_activity_expiry_at(session, facts, now_ms));
        let last = session.last_used_ms;
        let expiry = last + RUNNING_WINDOW_MS + 1;
        if last > 0 && expiry > now_ms {
            take(expiry);
        }
    }
    next
}

/// `normalizeReasoningEffort`
pub fn normalize_reasoning_effort(value: Option<&str>) -> Option<String> {
    let effort = value?.trim();
    let valid = !effort.is_empty()
        && effort.len() <= 32
        && effort.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && effort.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    (valid && !effort.eq_ignore_ascii_case("unknown")).then(|| effort.to_string())
}

/// `runningSessionSummary` / `waitingSessionSummary` over many rows:
/// `(running count, waiting count, running clients in row order)`.
pub fn activity_summary<'a>(states: impl IntoIterator<Item = (&'a str, ActivityState)>) -> (usize, usize, Vec<String>) {
    let (mut running, mut waiting) = (0, 0);
    let mut clients: Vec<String> = Vec::new();
    for (client, state) in states {
        match state {
            ActivityState::Running => {
                running += 1;
                let id = client.to_lowercase();
                if !id.is_empty() && !clients.contains(&id) {
                    clients.push(id);
                }
            }
            ActivityState::Waiting => waiting += 1,
            _ => {}
        }
    }
    (running, waiting, clients)
}

/// Live facts by session key (`client:sessionId`).
pub type LiveFactsMap = BTreeMap<String, LiveFacts>;

#[cfg(test)]
mod tests {
    use super::*;

    fn session(client: &'static str, last: i64) -> SessionRef<'static> {
        SessionRef { client, session_id: "s1", last_used_ms: last, ..Default::default() }
    }

    const NOW: i64 = 1_800_000_000_000;

    #[test]
    fn transcript_states() {
        let s = session("claude", NOW - 60_000);
        assert_eq!(activity_state(&s, &LiveFacts::default(), NOW), ActivityState::Running);
        let ended = LiveFacts { turn_ended: Some(true), ..Default::default() };
        assert_eq!(activity_state(&s, &ended, NOW), ActivityState::Ended);
        let old = session("claude", NOW - RUNNING_WINDOW_MS - 1);
        assert_eq!(activity_state(&old, &ended, NOW), ActivityState::Idle);
        assert_eq!(activity_state(&old, &LiveFacts::default(), NOW), ActivityState::Idle);
        let waiting = LiveFacts { waiting_for_input: Some(true), ..Default::default() };
        assert_eq!(activity_state(&s, &waiting, NOW), ActivityState::Running, "only Codex waits");
        assert_eq!(activity_state(&session("codex", NOW - 1000), &waiting, NOW), ActivityState::Waiting);
        let archived = SessionRef { archived: true, ..s };
        assert_eq!(activity_state(&archived, &LiveFacts::default(), NOW), ActivityState::Idle);
    }

    #[test]
    fn live_observations_lease_for_thirty_seconds() {
        let s = session("codex", NOW - RUNNING_WINDOW_MS * 2);
        let facts = |state, at| LiveFacts {
            live_activity: Some(LiveActivity { state, observed_at_ms: at }),
            ..Default::default()
        };
        assert_eq!(activity_state(&s, &facts(ObservedState::Waiting, NOW - 1000), NOW), ActivityState::Waiting);
        assert_eq!(activity_state(&s, &facts(ObservedState::Running, NOW - 1000), NOW), ActivityState::Running);
        assert_eq!(activity_state(&s, &facts(ObservedState::Running, NOW - 30_000), NOW), ActivityState::Idle);
        assert_eq!(activity_state(&s, &facts(ObservedState::Running, NOW + 5), NOW), ActivityState::Idle);
        assert_eq!(activity_state(&s, &facts(ObservedState::Unknown, NOW), NOW), ActivityState::Idle);
        let cursor = SessionRef { client: "cursor", ..s };
        assert_eq!(live_activity_expiry_at(&cursor, &facts(ObservedState::Running, NOW), NOW), 0);
        let prev = LiveActivity { state: ObservedState::Idle, observed_at_ms: NOW - 10 };
        let next = LiveActivity { state: ObservedState::Running, observed_at_ms: NOW };
        assert!(can_replace_live_activity(Some(&prev), &next, NOW));
        assert!(!can_replace_live_activity(Some(&next), &prev, NOW));
    }

    #[test]
    fn grok_bots_need_an_open_turn() {
        let models = ["grok-bot-1"];
        let bot = SessionRef { client: "cursor", models: &models, last_used_ms: NOW - 10, ..Default::default() };
        assert_eq!(activity_state(&bot, &LiveFacts::default(), NOW), ActivityState::Idle);
        let open = LiveFacts { turn_ended: Some(false), ..Default::default() };
        assert_eq!(activity_state(&bot, &open, NOW), ActivityState::Running);
        let sand =
            SessionRef { client: "cursor", session_id: "sand-subagent-x", last_used_ms: NOW, ..Default::default() };
        assert!(is_grok_bot_session(&sand));
    }

    #[test]
    fn context_and_prompt_cache() {
        let f = LiveFacts { context_tokens: 95, context_window: 100, ..Default::default() };
        let r = context_row(&f).unwrap();
        assert_eq!((r.percent_left, r.percent_used, r.tone), (5, 95, "low"));
        assert_eq!(context_tone(30), "caution");
        assert_eq!(context_tone(31), "");
        let s = session("claude", NOW);
        let cache = LiveFacts { prompt_cache: Some((NOW - 60_000, 300)), ..Default::default() };
        assert_eq!(prompt_cache_for_row(&s, &cache, NOW), Some((NOW + 240_000, 300, 4)));
        assert_eq!(prompt_cache_for_row(&session("codex", NOW), &cache, NOW), None);
        let next = next_status_change_at(&[(s, cache)], NOW);
        assert_eq!(next, NOW + 240_000 - 3 * 60_000);
    }

    #[test]
    fn effort_and_summary() {
        assert_eq!(normalize_reasoning_effort(Some(" high ")), Some("high".into()));
        assert_eq!(normalize_reasoning_effort(Some("unknown")), None);
        assert_eq!(normalize_reasoning_effort(Some("1x")), None);
        let (r, w, c) = activity_summary([
            ("Codex", ActivityState::Running),
            ("claude", ActivityState::Waiting),
            ("codex", ActivityState::Running),
            ("claude", ActivityState::Ended),
        ]);
        assert_eq!((r, w, c), (2, 1, vec!["codex".to_string()]));
    }
}
