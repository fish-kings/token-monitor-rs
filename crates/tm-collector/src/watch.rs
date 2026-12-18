//! File watching: the notify-backed host, its polling / interval fallbacks,
//! and the pure scheduling pieces the runtime drives.
//!
//! Ports upstream `usage/watchBatch.js` ([`WatchBatch`]), the debounce of
//! `scheduleTick` in `collector.js` ([`Debounce`]) and the host selection of
//! `watcherHost.js` / `watchPolicy.openWatch` ([`open_watch`]): native events
//! by default, 2 s polling when the kernel refuses watch descriptors (sticky),
//! and no watcher at all — interval collection — when polling is forbidden or
//! would cover more than [`WATCH_POLLING_ENTRY_LIMIT`] entries.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use notify::{Config, Event, EventKind, EventKindMask, PollWatcher, RecommendedWatcher, RecursiveMode, Watcher};

use crate::sources::watch_entries_exceed;

/// Upstream `WATCH_POLLING_ENTRY_LIMIT`.
pub const WATCH_POLLING_ENTRY_LIMIT: usize = 20_000;
/// Polling cadence when native events are unavailable ("polling 2s").
pub const WATCH_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Upstream default `watchDebounceMs`.
pub const WATCH_DEBOUNCE: Duration = Duration::from_millis(1500);
/// Upstream `WATCH_MAX_WAIT_MS`: the far end of the 3–5 s update contract.
pub const WATCH_MAX_WAIT: Duration = Duration::from_millis(5000);

/// `createWatchBatch`: pending activity by client. An empty client list
/// means "all clients", so unattributed activity waits for a full-coverage
/// scan.
#[derive(Debug, Default, Clone)]
pub struct WatchBatch {
    pending: BTreeSet<String>,
    all: bool,
}

impl WatchBatch {
    pub fn record(&mut self, clients: &[String]) {
        if clients.is_empty() {
            self.all = true;
        } else {
            self.pending.extend(clients.iter().cloned());
        }
    }

    pub fn has_activity(&self) -> bool {
        self.all || !self.pending.is_empty()
    }

    /// Clients to scan; empty means all.
    pub fn targets(&self, additional: &[String]) -> Vec<String> {
        if self.all {
            return Vec::new();
        }
        let mut out: BTreeSet<String> = self.pending.clone();
        out.extend(additional.iter().cloned());
        out.into_iter().collect()
    }

    /// Remove the work a starting scan covers, so a later write to the same
    /// client survives. Returns whether anything was claimed (the scan must
    /// restore it if it fails).
    pub fn claim(&mut self, clients: &[String]) -> bool {
        if clients.is_empty() {
            let claimed = self.has_activity();
            self.pending.clear();
            self.all = false;
            return claimed;
        }
        let mut claimed = false;
        for client in clients {
            claimed |= self.pending.remove(client);
        }
        claimed
    }
}

/// The Live debounce (`scheduleTick`): every event re-arms the timer, but
/// the first event of a run pins a deadline `max_wait` away so a storm
/// faster than the debounce still ticks. Time behind an in-flight tick does
/// not count toward that ceiling, and a timer firing during a tick re-arms
/// instead of queueing — there is deliberately no cooldown above the debounce.
#[derive(Debug, Clone)]
pub struct Debounce {
    pub debounce: Duration,
    pub max_wait: Duration,
    deadline: Option<Instant>,
    due: Option<Instant>,
}

impl Debounce {
    pub fn new(debounce: Duration, max_wait: Duration) -> Self {
        // Floored at the debounce, as upstream.
        Self { debounce, max_wait: max_wait.max(debounce), deadline: None, due: None }
    }

    /// When the timer fires, if armed.
    pub fn due(&self) -> Option<Instant> {
        self.due
    }

    pub fn on_event(&mut self, now: Instant, tick_in_flight: bool) {
        if tick_in_flight {
            self.deadline = None;
        } else if self.deadline.is_none() {
            self.deadline = Some(now + self.max_wait);
        }
        let delay = match self.deadline {
            None => self.debounce,
            Some(deadline) => self.debounce.min(deadline.saturating_duration_since(now)).max(Duration::from_millis(1)),
        };
        self.due = Some(now + delay);
    }

    /// The timer fired. True when a tick should start now; false when it
    /// re-armed behind an in-flight tick.
    pub fn on_timer(&mut self, now: Instant, tick_in_flight: bool) -> bool {
        self.due = None;
        if tick_in_flight {
            self.on_event(now, true);
            return false;
        }
        self.deadline = None;
        true
    }

    pub fn cancel(&mut self) {
        self.due = None;
        self.deadline = None;
    }
}

/// One filesystem notification, already reduced to what attribution needs.
#[derive(Debug, Clone)]
pub enum WatchSignal {
    Paths { paths: Vec<PathBuf>, removed: bool },
    Error { message: String, descriptors_exhausted: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WatchBackend {
    Native,
    Polling,
}

/// Why no watcher could be opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchRefusal {
    /// `watch-polling-limit`: polling would cover too many entries.
    PollingLimit,
    /// `watch-polling-unavailable`: polling needed but forbidden.
    PollingUnavailable,
    /// Native watching failed for another reason.
    Failed(String),
}

pub struct WatchHost {
    _watcher: Box<dyn Watcher + Send>,
    pub backend: WatchBackend,
    pub dirs: Vec<PathBuf>,
}

/// `TOKEN_MONITOR_WATCH_POLLING` / `CHOKIDAR_USEPOLLING`
/// (`resolveWatchUsePolling`): `Some(true)` forces polling, `Some(false)`
/// forbids it.
pub fn polling_env_override() -> Option<bool> {
    let parse = |raw: String| {
        let lower = raw.trim().to_lowercase();
        (!lower.is_empty()).then(|| !["0", "false", "no", "off"].contains(&lower.as_str()))
    };
    std::env::var("CHOKIDAR_USEPOLLING")
        .ok()
        .and_then(parse)
        .or_else(|| std::env::var("TOKEN_MONITOR_WATCH_POLLING").ok().and_then(parse))
}

fn descriptor_error(error: &notify::Error) -> bool {
    match &error.kind {
        notify::ErrorKind::MaxFilesWatch => true,
        // ENOSPC, EMFILE, ENFILE (`WATCH_DESCRIPTOR_ERROR_CODES`).
        notify::ErrorKind::Io(io) => matches!(io.raw_os_error(), Some(28) | Some(24) | Some(23)),
        _ => false,
    }
}

fn event_kinds() -> EventKindMask {
    EventKindMask::CREATE | EventKindMask::REMOVE | EventKindMask::MODIFY_DATA | EventKindMask::MODIFY_NAME
}

fn signal_for(result: notify::Result<Event>) -> Option<WatchSignal> {
    match result {
        Ok(event) => {
            if matches!(event.kind, EventKind::Access(_) | EventKind::Modify(notify::event::ModifyKind::Metadata(_))) {
                return None;
            }
            if event.paths.is_empty() {
                return None;
            }
            Some(WatchSignal::Paths { removed: matches!(event.kind, EventKind::Remove(_)), paths: event.paths })
        }
        Err(error) => {
            Some(WatchSignal::Error { descriptors_exhausted: descriptor_error(&error), message: error.to_string() })
        }
    }
}

/// `openWatch`: a native recursive watcher over `dirs`, or a 2 s poller when
/// `use_polling` is set (or native watching ran out of descriptors). Polling
/// is admitted only when the trees stay under `entry_limit`.
pub fn open_watch(
    dirs: &[PathBuf],
    use_polling: bool,
    entry_limit: usize,
    sink: impl Fn(WatchSignal) + Send + Clone + 'static,
) -> Result<WatchHost, WatchRefusal> {
    let polling_forbidden = polling_env_override() == Some(false);
    let use_polling = use_polling || polling_env_override() == Some(true);
    if !use_polling {
        let native_sink = sink.clone();
        let config = Config::default().with_event_kinds(event_kinds());
        let opened = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                if let Some(signal) = signal_for(result) {
                    native_sink(signal);
                }
            },
            config,
        )
        .and_then(|mut watcher| {
            for dir in dirs {
                watcher.watch(dir, RecursiveMode::Recursive)?;
            }
            Ok(watcher)
        });
        match opened {
            Ok(watcher) => {
                return Ok(WatchHost {
                    _watcher: Box::new(watcher),
                    backend: WatchBackend::Native,
                    dirs: dirs.to_vec(),
                });
            }
            Err(error) if descriptor_error(&error) && !polling_forbidden => {}
            Err(error) => return Err(WatchRefusal::Failed(error.to_string())),
        }
    }
    if polling_forbidden {
        return Err(WatchRefusal::PollingUnavailable);
    }
    if watch_entries_exceed(dirs, entry_limit) {
        return Err(WatchRefusal::PollingLimit);
    }
    let config = Config::default().with_event_kinds(event_kinds()).with_poll_interval(WATCH_POLL_INTERVAL);
    let mut watcher = PollWatcher::new(
        move |result: notify::Result<Event>| {
            if let Some(signal) = signal_for(result) {
                sink(signal);
            }
        },
        config,
    )
    .map_err(|e| WatchRefusal::Failed(e.to_string()))?;
    for dir in dirs {
        watcher.watch(dir, RecursiveMode::Recursive).map_err(|e| WatchRefusal::Failed(e.to_string()))?;
    }
    Ok(WatchHost { _watcher: Box::new(watcher), backend: WatchBackend::Polling, dirs: dirs.to_vec() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn batch_tracks_clients_and_all() {
        let mut b = WatchBatch::default();
        assert!(!b.has_activity());
        b.record(&v(&["claude"]));
        b.record(&v(&["codex"]));
        assert_eq!(b.targets(&v(&["cursor"])), v(&["claude", "codex", "cursor"]));
        // Claiming one client leaves the other pending.
        assert!(b.claim(&v(&["claude"])));
        assert_eq!(b.targets(&[]), v(&["codex"]));
        assert!(!b.claim(&v(&["claude"])));
        b.record(&[]);
        assert!(b.targets(&v(&["codex"])).is_empty());
        assert!(b.claim(&[]));
        assert!(!b.has_activity());
    }

    #[test]
    fn debounce_rearms_but_honours_the_ceiling() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut d = Debounce::new(ms(1500), ms(5000));
        d.on_event(t0, false);
        assert_eq!(d.due(), Some(t0 + ms(1500)));
        // A steady stream every second keeps pushing the timer…
        for i in 1..=3 {
            d.on_event(t0 + ms(i * 1000), false);
        }
        assert_eq!(d.due(), Some(t0 + ms(4500)));
        // …but never past the deadline pinned by the first event.
        d.on_event(t0 + ms(4000), false);
        assert_eq!(d.due(), Some(t0 + ms(5000)));
        assert!(d.on_timer(t0 + ms(5000), false));
        assert_eq!(d.due(), None);
    }

    #[test]
    fn debounce_waits_out_an_in_flight_tick() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut d = Debounce::new(ms(1500), ms(5000));
        d.on_event(t0, true);
        assert_eq!(d.due(), Some(t0 + ms(1500)));
        // Still scanning: re-arm a full debounce, no ceiling.
        assert!(!d.on_timer(t0 + ms(1500), true));
        assert_eq!(d.due(), Some(t0 + ms(3000)));
        assert!(d.on_timer(t0 + ms(3000), false));
        // The next run starts its own ceiling.
        d.on_event(t0 + ms(9000), false);
        assert_eq!(d.due(), Some(t0 + ms(10_500)));
    }

    #[test]
    fn ceiling_is_floored_at_the_debounce() {
        let d = Debounce::new(Duration::from_millis(2000), Duration::from_millis(500));
        assert_eq!(d.max_wait, Duration::from_millis(2000));
    }
}
