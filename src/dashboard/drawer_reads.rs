//! What the session drawer reads from transcripts: what fills a session's
//! context window and the subagents counted inside a Claude session. The two
//! are read side by side off the UI thread, and only when the session changed;
//! until the next read ends the drawer keeps what the last one found.

use gpui_kit::*;
use tm_collector::session_context::SessionContext;
use tm_core::PeriodKind;
use tm_core::sessions::SessionRow;
use tm_core::usage::{Period, Session};

use crate::app::TokenMonitor;

/// The state of a session a read was started for.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Stamp {
    period: PeriodKind,
    tokens: u64,
    last_active: i64,
    /// The row's own reading of the window, which can move before the usage.
    context: u64,
}

struct SessionRead {
    key: String,
    stamp: Stamp,
    /// How many of its reads have not ended.
    running: u8,
    /// `None` until the first read ends.
    context: Option<Option<SessionContext>>,
    /// `None` until the first read ends.
    subagents: Option<Vec<Session>>,
    /// Dropped with the entry, so a closed drawer's results go nowhere.
    _tasks: Vec<Task<()>>,
}

#[derive(Default)]
pub struct DrawerReads {
    sessions: Vec<SessionRead>,
    /// The session whose subagents folder is unfolded; it stays so while one
    /// of its subagents is open.
    folder: Option<String>,
}

impl DrawerReads {
    fn get(&self, key: &str) -> Option<&SessionRead> {
        self.sessions.iter().find(|r| r.key == key)
    }

    /// The subagents counted inside session `key`, as far as they are read.
    pub fn subagents(&self, key: &str) -> &[Session] {
        self.get(key).and_then(|r| r.subagents.as_deref()).unwrap_or_default()
    }

    /// Whether [`Self::subagents`] is what the transcript of `key` lists, not
    /// just nothing yet.
    pub fn subagents_read(&self, key: &str) -> bool {
        self.get(key).is_some_and(|r| r.subagents.is_some())
    }

    /// What fills the context window of session `key`, as far as it is read.
    pub fn context(&self, key: &str) -> Option<&SessionContext> {
        self.get(key)?.context.as_ref()?.as_ref()
    }

    /// Whether the context window of `key` is being read for the first time.
    pub fn context_pending(&self, key: &str) -> bool {
        self.get(key).is_some_and(|r| r.context.is_none())
    }

    pub fn folder_open(&self, key: &str) -> bool {
        self.folder.as_deref() == Some(key)
    }

    pub fn toggle_folder(&mut self, key: &str) {
        self.folder = (!self.folder_open(key)).then(|| key.to_string());
    }

    /// Forgets every session but the drawer's: the main one, whose folder
    /// may be open, and the one shown.
    pub fn keep(&mut self, main: &str, shown: &str) {
        self.sessions.retain(|r| r.key == main || r.key == shown);
        self.folder.take_if(|key| key != main);
    }

    /// Whether to start `reads` reads of `key` now: not while one runs, and
    /// not twice for one state.
    fn begin(&mut self, key: &str, stamp: Stamp, reads: u8) -> bool {
        match self.sessions.iter_mut().find(|r| r.key == key) {
            Some(read) if read.running > 0 || read.stamp == stamp => return false,
            Some(read) => (read.stamp, read.running) = (stamp, reads),
            None => self.sessions.push(SessionRead {
                key: key.to_string(),
                stamp,
                running: reads,
                context: None,
                subagents: None,
                _tasks: Vec::new(),
            }),
        }
        true
    }

    fn set_context(&mut self, key: &str, context: Option<SessionContext>) {
        self.end(key, |read| read.context = Some(context));
    }

    fn set_subagents(&mut self, key: &str, subagents: Vec<Session>) {
        self.end(key, |read| read.subagents = Some(subagents));
    }

    /// Stores the result of one read, unless the drawer has moved on.
    fn end(&mut self, key: &str, store: impl FnOnce(&mut SessionRead)) {
        if let Some(read) = self.sessions.iter_mut().find(|r| r.key == key) {
            read.running = read.running.saturating_sub(1);
            store(read);
        }
    }
}

impl TokenMonitor {
    /// Whether the transcript of `s` is on this device (`isRemoteSession`).
    /// Synced owners are not final until the period's session pages are read
    /// (`ownershipPending`).
    pub(super) fn drawer_session_local(&self, s: &SessionRow) -> bool {
        let local = self.local_device_id().unwrap_or_default();
        let remote = match s.source_device.as_ref() {
            Some(d) if d.ambiguous => true,
            Some(d) if !d.device_id.is_empty() => local.is_empty() || d.device_id != local,
            Some(_) => true,
            None => self.sync.active(),
        };
        !remote && !self.synced_session_pages_pending(self.dashboard.period)
    }

    /// Reads what the drawer shows of `s` from its transcript, unless this
    /// state of it is read already. `session` is its accounting entry.
    pub(super) fn read_drawer_session(
        &mut self,
        s: &SessionRow,
        session: &Session,
        period: &Period,
        cx: &mut Context<Self>,
    ) {
        // An archived session's files are gone.
        if s.archived {
            return;
        }
        let kind = self.dashboard.period;
        let stamp = Stamp {
            period: kind,
            tokens: session.totals.tokens,
            last_active: session.last_active_ms.unwrap_or(0),
            context: s.context_snapshot.map_or(0, |c| c.context_tokens),
        };
        // Only Claude's scan counts subagents inside the session.
        let has_nested = s.client == "claude" && !s.subagent;
        if !self.dashboard.drawer_reads.begin(&s.key, stamp, 1 + u8::from(has_nested)) {
            return;
        }
        let request = std::sync::Arc::new(self.transcript_request(&s.key, kind, period, Some(session.clone())));
        let (key, read) = (s.key.clone(), request.clone());
        let mut tasks = vec![cx.spawn(async move |this, cx| {
            let context = cx.background_executor().spawn(async move { read.read_context() }).await;
            this.update(cx, |this, cx| {
                this.dashboard.drawer_reads.set_context(&key, context);
                cx.notify();
            })
            .ok();
        })];
        if has_nested {
            let key = s.key.clone();
            tasks.push(cx.spawn(async move |this, cx| {
                let detail = cx.background_executor().spawn(async move { request.read_detail() }).await;
                this.update(cx, |this, cx| {
                    this.dashboard.drawer_reads.set_subagents(&key, detail.subagents);
                    cx.notify();
                })
                .ok();
            }));
        }
        if let Some(read) = self.dashboard.drawer_reads.sessions.iter_mut().find(|r| r.key == s.key) {
            read._tasks = tasks;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stamp(tokens: u64) -> Stamp {
        Stamp { period: PeriodKind::Today, tokens, last_active: 1, context: 0 }
    }

    fn agent(id: &str) -> Session {
        Session { client: "claude".into(), session_id: id.into(), ..Default::default() }
    }

    #[::core::prelude::v1::test]
    fn one_state_is_read_once_and_a_refresh_keeps_the_old_result() {
        let mut reads = DrawerReads::default();
        assert!(reads.begin("claude:a", stamp(1), 2));
        assert!(!reads.begin("claude:a", stamp(1), 2), "running");
        assert!(!reads.begin("claude:a", stamp(2), 2), "one read at a time");
        assert!(reads.context_pending("claude:a"));
        reads.set_context("claude:a", Some(SessionContext { used: 7, ..Default::default() }));
        assert!(!reads.begin("claude:a", stamp(2), 2), "the subagents are still read");
        assert!(!reads.subagents_read("claude:a"));
        reads.set_subagents("claude:a", vec![agent("agent-1")]);
        assert!(!reads.begin("claude:a", stamp(1), 2), "nothing changed");
        assert!(reads.begin("claude:a", stamp(2), 2), "new activity");
        assert_eq!(reads.subagents("claude:a").len(), 1, "kept while it is read again");
        assert!(reads.subagents_read("claude:a"));
        assert_eq!(reads.context("claude:a").map(|c| c.used), Some(7));
        assert!(!reads.context_pending("claude:a"));
        reads.set_subagents("claude:a", vec![agent("agent-1"), agent("agent-2")]);
        assert_eq!(reads.subagents("claude:a").len(), 2);
    }

    #[::core::prelude::v1::test]
    fn another_drawer_drops_the_result_and_closes_the_folder() {
        let mut reads = DrawerReads::default();
        reads.begin("claude:a", stamp(1), 2);
        reads.toggle_folder("claude:a");
        reads.keep("claude:a", "claude:agent-1");
        assert!(reads.folder_open("claude:a"), "open while its subagent is shown");
        reads.keep("claude:b", "claude:b");
        assert!(!reads.folder_open("claude:a") && !reads.folder_open("claude:b"));
        reads.set_subagents("claude:a", vec![agent("agent-1")]);
        assert!(reads.subagents("claude:a").is_empty(), "a late result goes nowhere");
        assert!(reads.begin("claude:a", stamp(1), 2), "opened again, read again");
    }
}
