//! Session usage archive: retention and replay rules.
//!
//! Port of upstream `src/shared/usage/sessionUsageArchive.js` (with the
//! primitives of `src/shared/archiveHelpers.js`). The archive keeps one entry
//! per canonical `client:sessionId` with the latest whole observation of that
//! session in Today, Month and All Time, plus up to 30 past days for native
//! ranges, so usage survives the deletion of its source files.
//!
//! This module is pure: persistence (SQLite) lives in `tm-collector`'s
//! `archive` module, which stores [`entry_to_json`] rows in the same schema
//! and JSON shape upstream uses.
//!
//! Rules (upstream `docs/architecture.md` "Session retention" /
//! "Archive replay"):
//! - a normal scanner row replaces the archived observation of the same
//!   identity and period, including lower counts and explicit zero; missing
//!   identities stay retained;
//! - only a completed three-period scan ([`ScanKind::Full`]) may clear
//!   Today/Month for identities still present in All Time;
//! - on watch ticks a zero-only broader-period row needs the same identity in
//!   Today;
//! - released client aliases contribute one latest whole-period observation;
//! - replay never adds a session the live period already lists, and never
//!   creates a period the scan omitted.
//!
//! Provider guards (upstream `providers/*/sessionGuard.js`,
//! `clientIdentitySplits.js`): Reasonix synthetic sessions are never kept or
//! replayed; Proma fork-era sessions are retained but not replayed; legacy
//! Cursor CSV rows and inherited Pi fork copies replay only while the
//! session that supersedes them is absent; a pre-split `pi` row defers to
//! the live `omp` copy of the same session id. The filesystem lookups the
//! links need (Cursor usage events, OMP session headers) live in
//! `tm-collector`'s store and are passed in.
//!
//! Sessions keep their `latestModel` / `reasoningEffort` settings; a
//! metadata miss on an unchanged observation retains the saved values
//! (`sessionWithRetainedSettings`).
//!
//! Unlike upstream, a row also keeps the parent link its own records gave it:
//! a tool that cleans up old transcripts takes the link with them, and an
//! archived subagent must still fold under its session.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use crate::PeriodKind;
use crate::usage::{Period, Session, Totals, normalize_client_name};

/// Daily Hub detail includes the 30th day before Today for 31-day months.
pub const SESSION_DAY_RETENTION: i64 = 31;
/// Upstream `CLIENT_IDENTITY_GENERATION`, written on new entries so the rows
/// look like upstream's.
pub const CLIENT_IDENTITY_GENERATION: i64 = 2;

// ---------------------------------------------------------------------------
// Identity splits and provider guards
// ---------------------------------------------------------------------------

/// `CLIENT_IDENTITY_SPLITS`: `(merged, split)`.
pub const CLIENT_IDENTITY_SPLITS: &[(&str, &str)] = &[("pi", "omp")];

/// `splitClientIdFor`: the split id of a merged client id.
pub fn split_client_id_for(client: &str) -> Option<&'static str> {
    let raw = client.trim().to_lowercase();
    CLIENT_IDENTITY_SPLITS.iter().find(|(m, _)| *m == raw).map(|(_, s)| *s)
}

/// `isPreSplitEntry`.
pub fn is_pre_split(generation: Option<i64>) -> bool {
    generation.is_none_or(|g| g < CLIENT_IDENTITY_GENERATION)
}

/// `isReasonixSyntheticSession` (`providers/reasonix/sessionGuard.js`).
pub fn is_reasonix_synthetic(client: &str, session_id: &str, key: &str) -> bool {
    let client = client.trim().to_lowercase();
    let id = session_id.trim().to_lowercase();
    let key = key.trim().to_lowercase();
    client == "reasonix"
        || client == "reasonix-stats"
        || id.starts_with("reasonix-stats:")
        || id.starts_with("reasonix:")
        || key.starts_with("reasonix:")
        || key.contains("reasonix-stats:")
}

/// `isForkEraPromaSession`: `<id>@<12 hex>` Proma sessions are retained, not
/// replayed.
pub fn is_fork_era_proma(client: &str, session_id: &str) -> bool {
    client == "proma"
        && session_id.split_once('@').is_some_and(|(head, tail)| {
            !head.is_empty()
                && !head.contains('@')
                && tail.len() == 12
                && tail.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        })
}

/// `legacyCursorEventTime`: a legacy CSV row's event time (ms) from its id
/// `cursor-<…>-<YYYY-MM-DDTHH:MM:SS[.fff]>[Z]`.
pub fn legacy_cursor_event_time(client: &str, session_id: &str) -> Option<i64> {
    if client.trim().to_lowercase() != "cursor" {
        return None;
    }
    static RE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?i)^cursor-.+?-(\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?)Z?$").expect("regex")
    });
    let caps = RE.captures(session_id.trim())?;
    iso_to_ms(&format!("{}Z", &caps[1]))
}

fn is_legacy_cursor_entry(entry: &Entry) -> bool {
    legacy_cursor_event_time(&entry.client, &entry.session_id).is_some()
}

// ---------------------------------------------------------------------------
// Clock and calendar keys
// ---------------------------------------------------------------------------

/// One instant with its local calendar keys. The archive's day/month buckets
/// are the user's local calendar (`localDay`/`localMonth` upstream); the
/// caller resolves them in its timezone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    /// Unix milliseconds.
    pub ms: i64,
    /// Local `YYYY-MM-DD`.
    pub day: String,
    /// Local `YYYY-MM`.
    pub month: String,
}

impl Stamp {
    pub fn new(ms: i64, day: impl Into<String>) -> Self {
        let day = day.into();
        let month = day.get(..7).unwrap_or_default().to_string();
        Self { ms, day, month }
    }

    /// A stamp whose calendar is UTC (tests, or callers without a timezone).
    pub fn utc(ms: i64) -> Self {
        Self::new(ms, ms_to_iso(ms)[..10].to_string())
    }

    /// The same calendar day, `delta_ms` later (keeps the day keys).
    pub fn plus_ms(&self, delta_ms: i64) -> Self {
        Self { ms: self.ms + delta_ms, ..self.clone() }
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { yoe + era * 400 + 1 } else { yoe + era * 400 }, m, d)
}

/// `new Date(ms).toISOString()`.
pub fn ms_to_iso(ms: i64) -> String {
    let days = ms.div_euclid(86_400_000);
    let rem = ms.rem_euclid(86_400_000);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}.{:03}Z",
        rem / 3_600_000,
        rem / 60_000 % 60,
        rem / 1000 % 60,
        rem % 1000
    )
}

/// `Date.parse` for the ISO-8601 forms the archive stores
/// (`YYYY-MM-DD[THH:MM[:SS[.fff]]][Z|±HH:MM]`; no zone reads as UTC).
pub fn iso_to_ms(value: &str) -> Option<i64> {
    let s = value.trim();
    let num = |a: usize, b: usize| -> Option<i64> {
        let part = s.get(a..b)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok())?
    };
    if s.len() < 10 || s.as_bytes()[4] != b'-' || s.as_bytes()[7] != b'-' {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let mut ms = days_from_civil(y, mo, d) * 86_400_000;
    let rest = &s[10..];
    if rest.is_empty() {
        return Some(ms);
    }
    let rest = rest.strip_prefix(['T', ' '])?;
    let r = rest.as_bytes();
    if r.len() < 5 || r[2] != b':' {
        return None;
    }
    let field = |a: usize, b: usize| -> Option<i64> {
        let part = rest.get(a..b)?;
        part.bytes().all(|c| c.is_ascii_digit()).then(|| part.parse().ok())?
    };
    ms += field(0, 2)? * 3_600_000 + field(3, 5)? * 60_000;
    let mut i = 5;
    if r.get(i) == Some(&b':') {
        ms += field(6, 8)? * 1000;
        i = 8;
        if r.get(i) == Some(&b'.') {
            let start = i + 1;
            let mut end = start;
            while end < r.len() && r[end].is_ascii_digit() {
                end += 1;
            }
            let frac = rest.get(start..end)?;
            if frac.is_empty() {
                return None;
            }
            let padded: String = frac.chars().chain("000".chars()).take(3).collect();
            ms += padded.parse::<i64>().ok()?;
            i = end;
        }
    }
    match &rest[i..] {
        "" | "Z" | "z" => Some(ms),
        zone => {
            let sign = match zone.as_bytes()[0] {
                b'+' => 1,
                b'-' => -1,
                _ => return None,
            };
            let digits: String = zone[1..].chars().filter(|c| *c != ':').collect();
            if digits.len() != 4 || !digits.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let offset = digits[..2].parse::<i64>().ok()? * 60 + digits[2..].parse::<i64>().ok()?;
            Some(ms - sign * offset * 60_000)
        }
    }
}

/// True for a `YYYY-MM-DD` key (`DAY_KEY_RE`).
pub fn is_day_key(key: &str) -> bool {
    let b = key.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter().enumerate().all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

/// `dayKeyAddDays`.
pub fn day_key_add_days(key: &str, delta: i64) -> String {
    let ms = iso_to_ms(key).unwrap_or(0);
    ms_to_iso(ms + delta * 86_400_000)[..10].to_string()
}

/// The oldest past day the archive keeps for `today` (`oldestRetainedDay`).
pub fn oldest_retained_day(today: &str) -> String {
    day_key_add_days(today, -(SESSION_DAY_RETENTION - 1))
}

// ---------------------------------------------------------------------------
// Model
// ---------------------------------------------------------------------------

/// Slot of an accounting period. Native ranges are never stored as
/// periods (their sessions live in `days`); callers pass `PeriodKind::ALL`.
fn period_index(kind: PeriodKind) -> usize {
    match kind {
        PeriodKind::Today => 0,
        PeriodKind::Month => 1,
        PeriodKind::AllTime => 2,
        range => unreachable!("the archive keeps no {range:?} period"),
    }
}

/// Upstream period name (`today`, `month`, `allTime`).
pub fn period_name(kind: PeriodKind) -> &'static str {
    match kind {
        PeriodKind::Today => "today",
        PeriodKind::Month => "month",
        other => other.id(),
    }
}

/// When a period observation was captured, and for Today/Month which local
/// calendar window it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub captured_ms: i64,
    pub day: Option<String>,
    pub month: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct DayObservation {
    pub captured_ms: i64,
    pub session: Session,
}

/// One retained session (`archive.sessions[key]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub client: String,
    pub session_id: String,
    pub captured_ms: i64,
    pub day: String,
    pub month: String,
    pub client_identity_generation: Option<i64>,
    /// Upstream legacy-row link (Cursor events / Pi forks): replay this row
    /// only when the named session is absent.
    pub superseded_by: Option<String>,
    windows: [Option<Window>; 3],
    periods: [Option<Session>; 3],
    /// Past local days → the latest observation of this session on that day.
    pub days: BTreeMap<String, DayObservation>,
}

impl Entry {
    fn new(client: &str, session_id: &str, now: &Stamp) -> Self {
        Self {
            client: client.to_string(),
            session_id: session_id.to_string(),
            captured_ms: now.ms,
            day: now.day.clone(),
            month: now.month.clone(),
            client_identity_generation: Some(CLIENT_IDENTITY_GENERATION),
            superseded_by: None,
            windows: Default::default(),
            periods: Default::default(),
            days: BTreeMap::new(),
        }
    }

    pub fn period(&self, kind: PeriodKind) -> Option<&Session> {
        if kind.is_range() {
            return None;
        }
        self.periods[period_index(kind)].as_ref()
    }

    pub fn window(&self, kind: PeriodKind) -> Option<&Window> {
        if kind.is_range() {
            return None;
        }
        self.windows[period_index(kind)].as_ref()
    }

    /// Record an observation directly (tests and imports). Ranges are ignored.
    pub fn set_period(&mut self, kind: PeriodKind, session: Session, window: Window) {
        if kind.is_range() {
            return;
        }
        self.periods[period_index(kind)] = Some(session);
        self.windows[period_index(kind)] = Some(window);
    }

    fn period_captured_ms(&self, kind: PeriodKind) -> i64 {
        self.window(kind).map(|w| w.captured_ms).unwrap_or(self.captured_ms)
    }

    /// No period and no retained day: a tombstone row.
    pub fn is_empty(&self) -> bool {
        self.periods.iter().all(Option::is_none) && self.days.is_empty()
    }

    /// Apply a later zero confirmation's clock to a Today/Month window
    /// (`zero_period_confirmations` on load).
    pub fn confirm_window(&mut self, kind: PeriodKind, captured_ms: i64) {
        if kind.is_range() {
            return;
        }
        if let Some(window) = self.windows[period_index(kind)].as_mut()
            && captured_ms > window.captured_ms
        {
            window.captured_ms = captured_ms;
        }
    }
}

/// The whole archive.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SessionArchive {
    pub sessions: BTreeMap<String, Entry>,
    /// Pruning frontiers: a stale snapshot never moves them backwards.
    pub pruned_day: Option<String>,
    pub pruned_month: Option<String>,
}

/// What one scan was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanKind {
    /// A completed collection of all three periods
    /// (`sessionUsageArchiveFullScan: true`): may clear Today/Month for
    /// identities still present in All Time, and drop past days the scan no
    /// longer reports for them.
    Full,
    /// An anchored watch tick (`sessionUsageArchiveFullScan: false`): a
    /// zero-only Month/All Time row needs the same identity in Today.
    Watch,
    /// Anything else (a progressive preview or a partial report): rows
    /// replace their own observations; nothing is cleared.
    Partial,
}

/// One scan's result, as handed to [`SessionArchive::capture`].
#[derive(Debug, Clone)]
pub struct ScanRecord<'a> {
    pub kind: ScanKind,
    pub today: Option<&'a Period>,
    pub month: Option<&'a Period>,
    pub all_time: Option<&'a Period>,
    /// Past local days → that day's sessions (full ticks of a collector that
    /// shows native ranges).
    pub native_range_days: Option<&'a BTreeMap<String, Period>>,
    /// Sessions whose source keeps its own ledger (`codexLocalSessionKeys`):
    /// never captured, never cleared.
    pub source_archived_keys: BTreeSet<String>,
}

impl<'a> ScanRecord<'a> {
    pub fn new(kind: ScanKind) -> Self {
        Self {
            kind,
            today: None,
            month: None,
            all_time: None,
            native_range_days: None,
            source_archived_keys: BTreeSet::new(),
        }
    }

    /// A three-period record of `summary`.
    pub fn summary(kind: ScanKind, summary: &'a crate::UsageSummary) -> Self {
        Self {
            today: Some(&summary.today),
            month: Some(&summary.month),
            all_time: Some(&summary.all_time),
            ..Self::new(kind)
        }
    }

    fn period(&self, kind: PeriodKind) -> Option<&'a Period> {
        match kind {
            PeriodKind::Today => self.today,
            PeriodKind::Month => self.month,
            PeriodKind::AllTime => self.all_time,
            _ => None,
        }
    }

    fn is_full(&self) -> bool {
        self.kind == ScanKind::Full && self.today.is_some() && self.month.is_some() && self.all_time.is_some()
    }
}

/// Keys a mutation touched; persistence writes only these.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Changes {
    /// Entries whose payload changed (upsert the whole row).
    pub changed: BTreeSet<String>,
    /// Entries whose saved zero was confirmed later: only the Today/Month
    /// window clocks moved (`zero_period_confirmations`).
    pub confirmed_zero: BTreeSet<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.confirmed_zero.is_empty()
    }
}

/// Canonical archive key (`sessionKey`).
pub fn session_key(client: &str, session_id: &str) -> Option<String> {
    let client = normalize_client_name(client)?;
    let id = session_id.trim();
    (!id.is_empty()).then(|| format!("{client}:{id}"))
}

fn has_session_usage(session: &Session) -> bool {
    session.totals.tokens > 0 || session.totals.cost_usd > 0.0
}

fn add_totals(target: &mut Totals, source: &Totals) {
    target.tokens += source.tokens;
    target.cost_usd += source.cost_usd;
    target.cache_read += source.cache_read;
    target.cache_write += source.cache_write;
    target.output += source.output;
    target.unpriced += source.unpriced;
}

// ---------------------------------------------------------------------------
// Capture
// ---------------------------------------------------------------------------

impl SessionArchive {
    pub fn is_empty(&self) -> bool {
        self.sessions.is_empty()
    }

    /// Expire Today/Month observations of earlier windows and days older than
    /// the retention (`pruneExpiredSessionUsagePeriods`). An ended Today
    /// becomes that session's retained day.
    pub fn prune(&mut self, now: &Stamp, changes: &mut Changes) {
        let prune_day = self.pruned_day.as_ref().is_none_or(|d| *d < now.day);
        let prune_month = self.pruned_month.as_ref().is_none_or(|m| *m < now.month);
        if !prune_day && !prune_month {
            return;
        }
        let oldest = oldest_retained_day(&now.day);
        for (key, entry) in &mut self.sessions {
            let mut changed = false;
            if prune_day {
                let before = entry.days.len();
                entry.days.retain(|day, _| *day >= oldest);
                changed |= entry.days.len() != before;
            }
            let ti = period_index(PeriodKind::Today);
            if prune_day && entry.periods[ti].is_some() {
                let retained_day =
                    entry.windows[ti].as_ref().and_then(|w| w.day.clone()).unwrap_or_else(|| entry.day.clone());
                if retained_day.is_empty() || retained_day < now.day {
                    let session = entry.periods[ti].take().expect("checked");
                    let observed = entry.windows[ti].take().map(|w| w.captured_ms).unwrap_or(entry.captured_ms);
                    if !retained_day.is_empty() && retained_day >= oldest && has_session_usage(&session) {
                        let keep_existing =
                            entry.days.get(&retained_day).is_some_and(|kept| kept.captured_ms >= observed);
                        if !keep_existing {
                            entry.days.insert(retained_day, DayObservation { captured_ms: observed, session });
                        }
                    }
                    changed = true;
                }
            }
            let mi = period_index(PeriodKind::Month);
            if prune_month && entry.periods[mi].is_some() {
                let retained_month =
                    entry.windows[mi].as_ref().and_then(|w| w.month.clone()).unwrap_or_else(|| entry.month.clone());
                if retained_month.is_empty() || retained_month < now.month {
                    entry.periods[mi] = None;
                    entry.windows[mi] = None;
                    changed = true;
                }
            }
            if changed {
                changes.changed.insert(key.clone());
            }
        }
        if prune_day {
            self.pruned_day = Some(now.day.clone());
        }
        if prune_month {
            self.pruned_month = Some(now.month.clone());
        }
    }

    /// Record one scan (`updateSessionUsageArchive`), pruning first.
    pub fn capture(&mut self, scan: &ScanRecord<'_>, now: &Stamp) -> Changes {
        let mut changes = Changes::default();
        self.prune(now, &mut changes);
        let full = scan.is_full();
        let live_keys: Option<BTreeSet<String>> = full.then(|| {
            scan.all_time
                .map(|p| p.sessions.values().filter_map(|s| session_key(&s.client, &s.session_id)).collect())
                .unwrap_or_default()
        });
        let empty = Period::default();
        let watch_today = (scan.kind == ScanKind::Watch).then(|| scan.today.unwrap_or(&empty));

        for kind in PeriodKind::ALL {
            if kind == PeriodKind::Today && self.pruned_day.as_ref().is_some_and(|d| now.day < *d) {
                continue;
            }
            if kind == PeriodKind::Month && self.pruned_month.as_ref().is_some_and(|m| now.month < *m) {
                continue;
            }
            let period = scan.period(kind).unwrap_or(&empty);
            let pi = period_index(kind);
            let mut observations: Vec<Cow<'_, Session>> = period.sessions.values().map(Cow::Borrowed).collect();
            if let Some(live) = &live_keys
                && kind != PeriodKind::AllTime
            {
                for (key, entry) in &self.sessions {
                    let Some(identity) = session_key(&entry.client, &entry.session_id) else { continue };
                    if entry.periods[pi].is_none()
                        || !live.contains(&identity)
                        || period.sessions.contains_key(&identity)
                        || scan.source_archived_keys.contains(key)
                    {
                        continue;
                    }
                    observations.push(Cow::Owned(Session {
                        client: normalize_client_name(&entry.client).unwrap_or_else(|| entry.client.clone()),
                        session_id: entry.session_id.trim().to_string(),
                        ..Default::default()
                    }));
                }
            }
            for mut observation in observations {
                let has_usage = has_session_usage(&observation);
                if is_reasonix_synthetic(&observation.client, &observation.session_id, "") {
                    continue;
                }
                let Some(key) = session_key(&observation.client, &observation.session_id) else { continue };
                if scan.source_archived_keys.contains(&key) {
                    continue;
                }
                // An empty Today scan can leave zero rows in broader anchor
                // deltas. Only a still-identified Today row proves a watch zero.
                if let Some(today) = watch_today
                    && kind != PeriodKind::Today
                    && !has_usage
                    && !today.sessions.contains_key(&key)
                {
                    continue;
                }
                let window = self.sessions.get(&key).and_then(|e| e.windows[pi].clone());
                // Keep the newest event when collectors finish out of order.
                if window.as_ref().is_some_and(|w| w.captured_ms > now.ms) {
                    continue;
                }
                // A live All Time observation replaces the old merged
                // identity's complete usage: the row is post-split from now.
                if kind == PeriodKind::AllTime
                    && let Some(entry) = self.sessions.get_mut(&key)
                    && entry.client == "pi"
                    && is_pre_split(entry.client_identity_generation)
                {
                    entry.client_identity_generation = Some(CLIENT_IDENTITY_GENERATION);
                    if entry.superseded_by.as_deref().is_some_and(|b| b.starts_with("omp:")) {
                        entry.superseded_by = None;
                    }
                    changes.changed.insert(key.clone());
                }
                let same_window = match kind {
                    PeriodKind::Today => window.as_ref().and_then(|w| w.day.as_deref()) == Some(now.day.as_str()),
                    PeriodKind::Month => window.as_ref().and_then(|w| w.month.as_deref()) == Some(now.month.as_str()),
                    _ => true,
                };
                let previous = self.sessions.get(&key).and_then(|e| e.periods[pi].as_ref());
                if let Some(retained) = with_retained_settings(&observation, previous) {
                    observation = Cow::Owned(retained);
                }
                if same_window && previous == Some(observation.as_ref()) {
                    // A later confirmation is ordering evidence even when the
                    // saved zero is unchanged: persist its clock only.
                    if kind != PeriodKind::AllTime && !has_usage {
                        let entry = self.sessions.get_mut(&key).expect("previous exists");
                        if let Some(w) = entry.windows[pi].as_mut()
                            && w.captured_ms != now.ms
                        {
                            w.captured_ms = now.ms;
                            changes.confirmed_zero.insert(key);
                        }
                    }
                    continue;
                }
                let entry = self
                    .sessions
                    .entry(key.clone())
                    .or_insert_with(|| Entry::new(&observation.client, &observation.session_id, now));
                entry.client = observation.client.clone();
                entry.session_id = observation.session_id.clone();
                entry.captured_ms = now.ms;
                entry.day = now.day.clone();
                entry.month = now.month.clone();
                let mut stored = observation.into_owned();
                if let Some(client) = normalize_client_name(&stored.client) {
                    stored.client = client;
                }
                stored.meta = archived_meta(&stored);
                entry.periods[pi] = Some(stored);
                entry.windows[pi] = Some(Window {
                    captured_ms: now.ms,
                    day: (kind == PeriodKind::Today).then(|| now.day.clone()),
                    month: (kind == PeriodKind::Month).then(|| now.month.clone()),
                });
                changes.changed.insert(key);
            }
        }
        self.capture_days(scan, now, live_keys.as_ref(), &mut changes);
        changes
    }

    /// `captureSessionDays`: keep each past day's newest observation of every
    /// session; a session the full scan still reports, but no longer on a
    /// scanned day, loses that day.
    fn capture_days(
        &mut self,
        scan: &ScanRecord<'_>,
        now: &Stamp,
        live: Option<&BTreeSet<String>>,
        changes: &mut Changes,
    ) {
        let Some(days) = scan.native_range_days else { return };
        let oldest = oldest_retained_day(&now.day);
        let scanned: Vec<&String> = days.keys().filter(|d| is_day_key(d) && **d >= oldest && **d < now.day).collect();
        let mut seen: BTreeMap<&String, BTreeSet<String>> = BTreeMap::new();
        for day in &scanned {
            let seen_day = seen.entry(day).or_default();
            for observation in days[*day].sessions.values() {
                if !has_session_usage(observation)
                    || is_reasonix_synthetic(&observation.client, &observation.session_id, "")
                {
                    continue;
                }
                let Some(key) = session_key(&observation.client, &observation.session_id) else { continue };
                seen_day.insert(key.clone());
                if scan.source_archived_keys.contains(&key) {
                    continue;
                }
                let previous = self.sessions.get(&key).and_then(|e| e.days.get(*day));
                if previous.is_some_and(|p| p.captured_ms > now.ms || p.session == *observation) {
                    continue;
                }
                let entry = self
                    .sessions
                    .entry(key.clone())
                    .or_insert_with(|| Entry::new(&observation.client, &observation.session_id, now));
                let mut session = observation.clone();
                if let Some(client) = normalize_client_name(&session.client) {
                    session.client = client;
                }
                entry.days.insert((*day).clone(), DayObservation { captured_ms: now.ms, session });
                changes.changed.insert(key);
            }
        }
        let Some(live) = live else { return };
        for (key, entry) in &mut self.sessions {
            if entry.days.is_empty()
                || !session_key(&entry.client, &entry.session_id).is_some_and(|k| live.contains(&k))
            {
                continue;
            }
            for day in &scanned {
                let drop =
                    entry.days.get(*day).is_some_and(|kept| !seen[day].contains(key) && kept.captured_ms <= now.ms);
                if drop {
                    entry.days.remove(*day);
                    changes.changed.insert(key.clone());
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Replay
// ---------------------------------------------------------------------------

/// The periods a summary has; `None` is a period the scan omitted (a
/// progressive preview), which replay never creates.
#[derive(Debug, Default)]
pub struct ProjectTarget<'a> {
    pub today: Option<&'a mut Period>,
    pub month: Option<&'a mut Period>,
    pub all_time: Option<&'a mut Period>,
}

impl<'a> ProjectTarget<'a> {
    pub fn summary(summary: &'a mut crate::UsageSummary) -> Self {
        Self { today: Some(&mut summary.today), month: Some(&mut summary.month), all_time: Some(&mut summary.all_time) }
    }
}

/// Archived keys that replay added, per period (upstream marks these rows
/// `archived: true`; the Rust `Session` has no such field).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Projection {
    pub today: BTreeSet<String>,
    pub month: BTreeSet<String>,
    pub all_time: BTreeSet<String>,
}

impl Projection {
    /// Keys replayed into an accounting period (ranges: see [`RangeTarget`]).
    pub fn get(&self, kind: PeriodKind) -> &BTreeSet<String> {
        match kind {
            PeriodKind::Today => &self.today,
            PeriodKind::Month => &self.month,
            _ => &self.all_time,
        }
    }
    fn get_mut(&mut self, kind: PeriodKind) -> &mut BTreeSet<String> {
        match kind {
            PeriodKind::Today => &mut self.today,
            PeriodKind::Month => &mut self.month,
            _ => &mut self.all_time,
        }
    }
}

/// A native range (Yesterday, Last 7 days, …) and its scanned period.
#[derive(Debug)]
pub struct RangeTarget<'a> {
    /// Inclusive local day keys.
    pub start: String,
    pub end: String,
    pub period: &'a mut Period,
    /// Keys replay added to this range.
    pub archived: BTreeSet<String>,
}

impl<'a> RangeTarget<'a> {
    pub fn new(start: impl Into<String>, end: impl Into<String>, period: &'a mut Period) -> Self {
        Self { start: start.into(), end: end.into(), period, archived: BTreeSet::new() }
    }
}

fn should_apply(kind: PeriodKind, entry: &Entry, now: &Stamp) -> bool {
    match kind {
        PeriodKind::Today => entry.window(kind).and_then(|w| w.day.as_deref()).unwrap_or(&entry.day) == now.day,
        PeriodKind::Month => entry.window(kind).and_then(|w| w.month.as_deref()).unwrap_or(&entry.month) == now.month,
        PeriodKind::AllTime => true,
        _ => false,
    }
}

/// `sessionWithRetainedSettings`: a title/catalog miss on an unchanged
/// observation is not a new turn, so the saved `latestModel` /
/// `reasoningEffort` stay; a newer observation is never filled.
pub fn with_retained_settings(session: &Session, previous: Option<&Session>) -> Option<Session> {
    let previous = previous?;
    let at = session.last_active_ms?;
    if previous.last_active_ms != Some(at) {
        return None;
    }
    let model = session.meta.latest_model.is_none() && previous.meta.latest_model.is_some();
    let effort = crate::sessions::is_reasoning_effort_client(&session.client)
        && session.meta.reasoning_effort.is_none()
        && previous.meta.reasoning_effort.is_some();
    if !model && !effort {
        return None;
    }
    let mut out = session.clone();
    if model {
        out.meta.latest_model.clone_from(&previous.meta.latest_model);
    }
    if effort {
        out.meta.reasoning_effort.clone_from(&previous.meta.reasoning_effort);
    }
    Some(out)
}

/// The metadata an archive row keeps (`latestModel`, `reasoningEffort`,
/// `sessionKind`) and its own parent link; T3 links and provenance are
/// re-derived on every scan.
fn archived_meta(session: &Session) -> crate::sessions::SessionMeta {
    crate::sessions::SessionMeta {
        latest_model: session.meta.latest_model.clone(),
        reasoning_effort: if crate::sessions::is_reasoning_effort_client(&session.client) {
            session.meta.reasoning_effort.clone()
        } else {
            None
        },
        session_kind: session.meta.session_kind.clone(),
        parent_session_id: own_parent(session).to_string(),
        ..Default::default()
    }
}

/// The parent link a session's own records gave it: same client, not T3's.
fn own_parent(session: &Session) -> &str {
    let meta = &session.meta;
    if meta.t3_parent_link || !meta.parent_client.is_empty() { "" } else { &meta.parent_session_id }
}

/// Add one archived session to a period (`addArchivedSession`).
fn add_archived_session(period: &mut Period, key: &str, session: &Session) -> bool {
    if let Some(live) = period.sessions.get_mut(key) {
        if let Some(retained) = with_retained_settings(live, Some(session)) {
            *live = retained;
        }
        return false;
    }
    if is_reasonix_synthetic(&session.client, &session.session_id, "") {
        return false;
    }
    add_totals(&mut period.totals, &session.totals);
    if has_session_usage(session) {
        add_totals(period.clients.entry(session.client.clone()).or_default(), &session.totals);
    }
    for (model, totals) in &session.models {
        if totals.tokens == 0 && totals.cost_usd <= 0.0 {
            continue;
        }
        add_totals(period.models.entry(model.clone()).or_default(), totals);
        add_totals(
            period.client_models.entry(session.client.clone()).or_default().entry(model.clone()).or_default(),
            totals,
        );
    }
    period.sessions.insert(key.to_string(), session.clone());
    true
}

struct Retained {
    target: usize,
    key: String,
    archive_key: String,
    session: Session,
    superseded_by: Option<String>,
    observed_ms: i64,
    /// Keyed under a merged id (`splitClientIdFor(session.client)`).
    merged: bool,
    /// The entry's session id (fork-parent lookup and split-id check).
    session_id: String,
}

/// One whole latest observation per target and canonical key
/// (`selectRetainedRow`): a released alias never adds the same ID twice, and
/// a newer zero cannot resurrect an older alias's usage.
fn select_retained(rows: &mut BTreeMap<(usize, String), Retained>, row: Retained) {
    let slot = (row.target, row.key.clone());
    if let Some(previous) = rows.get(&slot)
        && (previous.observed_ms > row.observed_ms
            || previous.observed_ms == row.observed_ms && previous.archive_key == previous.key)
    {
        return;
    }
    rows.insert(slot, row);
}

/// `isLiveUnderSplitId`: the merged row's session is live under the split id.
fn is_live_under_split_id(period: &Period, row: &Retained) -> bool {
    let Some(split) = split_client_id_for(&row.session.client) else { return false };
    let id =
        if row.session.session_id.trim().is_empty() { row.session_id.trim() } else { row.session.session_id.trim() };
    !id.is_empty() && period.sessions.contains_key(&format!("{split}:{id}"))
}

/// `replayRetainedRows`: merged-id rows replay after every other row (and
/// never on top of a live split-id copy); superseded legacy rows replay last,
/// only when their replacement is absent. Returns the added (target, key)
/// pairs.
fn replay(
    rows: BTreeMap<(usize, String), Retained>,
    periods: &mut [&mut Period],
    fork_parents: &BTreeMap<String, String>,
) -> Vec<(usize, String)> {
    let mut added = Vec::new();
    let mut superseded = Vec::new();
    let mut merged = Vec::new();
    for row in rows.into_values() {
        if !has_session_usage(&row.session) {
            continue;
        }
        if row.merged {
            merged.push(row);
            continue;
        }
        if row.superseded_by.is_some() {
            superseded.push(row);
            continue;
        }
        if add_archived_session(periods[row.target], &row.key, &row.session) {
            added.push((row.target, row.key));
        }
    }
    for mut row in merged {
        if periods[row.target].sessions.contains_key(&row.archive_key)
            || is_live_under_split_id(periods[row.target], &row)
        {
            continue;
        }
        if row.superseded_by.is_none() {
            row.superseded_by = fork_parents.get(&row.session_id).cloned();
        }
        if row.superseded_by.is_some() {
            superseded.push(row);
            continue;
        }
        if add_archived_session(periods[row.target], &row.key, &row.session) {
            added.push((row.target, row.key));
        }
    }
    for row in superseded {
        let by = row.superseded_by.as_deref().unwrap_or_default();
        if !periods[row.target].sessions.contains_key(by)
            && add_archived_session(periods[row.target], &row.key, &row.session)
        {
            added.push((row.target, row.key));
        }
    }
    added
}

/// `mergeSession` for one session's rows on several days.
fn merge_session(target: &mut Session, source: &Session) {
    add_totals(&mut target.totals, &source.totals);
    target.message_count += source.message_count;
    target.timed_output_tokens += source.timed_output_tokens;
    target.timed_duration_ms += source.timed_duration_ms;
    for (model, totals) in &source.models {
        add_totals(target.models.entry(model.clone()).or_default(), totals);
    }
    for (provider, tokens) in &source.providers {
        *target.providers.entry(provider.clone()).or_default() += tokens;
    }
    target.first_active_ms = match (target.first_active_ms, source.first_active_ms) {
        (Some(a), Some(b)) => Some(a.min(b)),
        (a, b) => a.or(b),
    };
    target.last_active_ms = target.last_active_ms.max(source.last_active_ms);
    for (field, value) in [
        (&mut target.title, &source.title),
        (&mut target.project_key, &source.project_key),
        (&mut target.project_label, &source.project_label),
        (&mut target.project_path, &source.project_path),
        (&mut target.meta.parent_session_id, &source.meta.parent_session_id),
    ] {
        if field.is_empty() {
            field.clone_from(value);
        }
    }
}

/// `sessionForRange`: the session's retained days in the window, plus its
/// retained Today when the window ends today; title and project from All Time.
fn session_for_range(entry: &Entry, start: &str, end: &str, now: &Stamp) -> Option<(Session, i64)> {
    let today = now.day.as_str();
    let mut rows: Vec<(&Session, i64)> = entry
        .days
        .iter()
        .filter(|(day, _)| day.as_str() >= start && day.as_str() <= end && day.as_str() < today)
        .map(|(_, obs)| (&obs.session, obs.captured_ms))
        .collect();
    if start <= today
        && today <= end
        && let Some(session) = entry.period(PeriodKind::Today)
        && should_apply(PeriodKind::Today, entry, now)
    {
        rows.push((session, entry.period_captured_ms(PeriodKind::Today)));
    }
    let (first, rest) = rows.split_first()?;
    let mut session = first.0.clone();
    for (row, _) in rest {
        merge_session(&mut session, row);
    }
    let observed = rows.iter().map(|(_, at)| *at).max().unwrap_or(0);
    if let Some(all_time) = entry.period(PeriodKind::AllTime) {
        if !all_time.title.is_empty() {
            session.title.clone_from(&all_time.title);
        }
        if session.meta.parent_session_id.is_empty() {
            session.meta.parent_session_id.clone_from(&all_time.meta.parent_session_id);
        }
        // All Time's project is authoritative, including no project.
        session.project_key.clone_from(&all_time.project_key);
        session.project_label.clone_from(&all_time.project_label);
        session.project_path.clone_from(&all_time.project_path);
    }
    Some((session, observed))
}

impl SessionArchive {
    /// Replay retained sessions into the scanned periods
    /// (`applySessionUsageArchive`). A session the period already lists keeps
    /// its live row; Today/Month observations apply only in their recorded
    /// local window; omitted periods stay omitted.
    pub fn project(&self, target: ProjectTarget<'_>, now: &Stamp) -> Projection {
        self.project_with(target, now, &BTreeMap::new())
    }

    /// [`SessionArchive::project`] with the inherited Pi fork parents
    /// (`legacyPiForkParents`: archived session id → live `omp:` key).
    pub fn project_with(
        &self,
        target: ProjectTarget<'_>,
        now: &Stamp,
        fork_parents: &BTreeMap<String, String>,
    ) -> Projection {
        let ProjectTarget { mut today, mut month, mut all_time } = target;
        // `filterReasonixSyntheticSessions` on the live periods.
        for period in [today.as_deref_mut(), month.as_deref_mut(), all_time.as_deref_mut()].into_iter().flatten() {
            period.sessions.retain(|key, s| !is_reasonix_synthetic(&s.client, &s.session_id, key));
        }
        let slots: [Option<&mut Period>; 3] = [today, month, all_time];
        let present: Vec<PeriodKind> =
            PeriodKind::ALL.into_iter().filter(|k| slots[period_index(*k)].is_some()).collect();
        let mut periods: Vec<&mut Period> = slots.into_iter().flatten().collect();
        let mut rows = BTreeMap::new();
        for (archive_key, entry) in &self.sessions {
            // Retained, not replayed (`providers/proma/sessionGuard.js`).
            if is_fork_era_proma(&entry.client, &entry.session_id) {
                continue;
            }
            for (target, kind) in present.iter().enumerate() {
                let Some(session) = entry.period(*kind) else { continue };
                if !should_apply(*kind, entry, now) {
                    continue;
                }
                let key = session_key(&session.client, &session.session_id)
                    .or_else(|| session_key(&entry.client, &entry.session_id))
                    .unwrap_or_else(|| archive_key.clone());
                if periods[target].sessions.contains_key(&key) {
                    continue;
                }
                select_retained(
                    &mut rows,
                    Retained {
                        target,
                        key,
                        archive_key: archive_key.clone(),
                        session: session.clone(),
                        superseded_by: entry.superseded_by.clone(),
                        observed_ms: entry.period_captured_ms(*kind),
                        merged: split_client_id_for(if session.client.is_empty() {
                            &entry.client
                        } else {
                            &session.client
                        })
                        .is_some(),
                        session_id: entry.session_id.clone(),
                    },
                );
            }
        }
        let mut projection = Projection::default();
        for (target, key) in replay(rows, &mut periods, fork_parents) {
            projection.get_mut(present[target]).insert(key);
        }
        projection
    }

    /// Replay retained days into native ranges (`applySessionDayArchive`). A
    /// client outside `active_clients` (when given) keeps its archive but
    /// never fills the ranges.
    pub fn project_ranges(
        &self,
        ranges: &mut [RangeTarget<'_>],
        active_clients: Option<&BTreeSet<String>>,
        now: &Stamp,
    ) {
        let tracked: Option<BTreeSet<String>> =
            active_clients.map(|set| set.iter().filter_map(|c| normalize_client_name(c)).collect());
        let candidates: Vec<(String, &String, &Entry)> = self
            .sessions
            .iter()
            .filter(|(_, e)| !e.days.is_empty() || e.period(PeriodKind::Today).is_some())
            .filter(|(_, e)| !is_fork_era_proma(&e.client, &e.session_id))
            .filter(|(_, e)| {
                tracked
                    .as_ref()
                    .is_none_or(|t| t.is_empty() || normalize_client_name(&e.client).is_some_and(|c| t.contains(&c)))
            })
            .map(|(k, e)| (session_key(&e.client, &e.session_id).unwrap_or_else(|| k.clone()), k, e))
            .collect();
        let mut rows = BTreeMap::new();
        for (target, range) in ranges.iter().enumerate() {
            if range.start.is_empty() || range.end.is_empty() {
                continue;
            }
            for (key, archive_key, entry) in &candidates {
                if range.period.sessions.contains_key(key) {
                    continue;
                }
                let Some((session, observed_ms)) = session_for_range(entry, &range.start, &range.end, now) else {
                    continue;
                };
                select_retained(
                    &mut rows,
                    Retained {
                        target,
                        key: key.clone(),
                        archive_key: (*archive_key).clone(),
                        session,
                        superseded_by: entry.superseded_by.clone(),
                        observed_ms,
                        merged: split_client_id_for(&entry.client).is_some(),
                        session_id: entry.session_id.clone(),
                    },
                );
            }
        }
        let mut periods: Vec<&mut Period> = ranges.iter_mut().map(|r| &mut *r.period).collect();
        let added = replay(rows, &mut periods, &BTreeMap::new());
        for (target, key) in added {
            ranges[target].archived.insert(key);
        }
    }
}

// ---------------------------------------------------------------------------
// Legacy links (Cursor CSV events, inherited Pi forks)
// ---------------------------------------------------------------------------

impl SessionArchive {
    /// `linkLegacyCursorEvents`: link every unlinked legacy Cursor CSV row to
    /// the one conversation whose event has the same time and total tokens.
    /// `sessions_at(time_ms, total_tokens)` answers from the Cursor cache.
    pub fn link_legacy_cursor(&mut self, sessions_at: &dyn Fn(i64, u64) -> Vec<String>) -> Changes {
        let mut changes = Changes::default();
        for (key, entry) in &mut self.sessions {
            if entry.superseded_by.is_some() || !is_legacy_cursor_entry(entry) {
                continue;
            }
            // `legacyCursorLookup`.
            let first = entry.periods.iter().flatten().next();
            let Some(time) = first.and_then(|s| legacy_cursor_event_time(&s.client, &s.session_id)) else { continue };
            let total = entry.periods.iter().flatten().map(|s| s.totals.tokens).max().unwrap_or(0);
            if total == 0 {
                continue;
            }
            let ids = sessions_at(time, total);
            if let [id] = ids.as_slice()
                && let Some(by) = session_key("cursor", id)
            {
                entry.superseded_by = Some(by);
                changes.changed.insert(key.clone());
            }
        }
        changes
    }

    /// Whether any row still waits for a Cursor link (skip the cache read).
    pub fn has_unlinked_legacy_cursor(&self) -> bool {
        self.sessions.values().any(|e| e.superseded_by.is_none() && is_legacy_cursor_entry(e))
    }

    /// `legacyPiForkParents` candidates: pre-split `pi` rows of a full scan
    /// that the scan no longer reports under either id (and not captured
    /// after it). Empty when the scan has no `omp` session.
    pub fn legacy_pi_fork_candidates(&self, all_time: &Period, scan_ms: i64) -> Vec<String> {
        if !all_time.sessions.values().any(|s| s.client == "omp") {
            return Vec::new();
        }
        self.sessions
            .values()
            .filter(|e| {
                e.client == "pi"
                    && is_pre_split(e.client_identity_generation)
                    && e.superseded_by.is_none()
                    && e.period_captured_ms(PeriodKind::AllTime) <= scan_ms
                    && !all_time.sessions.contains_key(&format!("pi:{}", e.session_id))
                    && !all_time.sessions.contains_key(&format!("omp:{}", e.session_id))
            })
            .map(|e| e.session_id.clone())
            .collect()
    }

    /// Record resolved fork parents (`archive.sessions[pi:id].supersededBy`).
    pub fn set_pi_fork_parents(&mut self, parents: &BTreeMap<String, String>) -> Changes {
        let mut changes = Changes::default();
        for (id, parent) in parents {
            let Some(key) = session_key("pi", id) else { continue };
            if let Some(entry) = self.sessions.get_mut(&key) {
                entry.superseded_by = Some(parent.clone());
                changes.changed.insert(key);
            }
        }
        changes
    }
}

// ---------------------------------------------------------------------------
// JSON (upstream row shape)
// ---------------------------------------------------------------------------

fn num(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().filter(|v| v.is_finite()).unwrap_or(0.0),
        _ => 0.0,
    }
}

fn uint(value: Option<&Value>) -> u64 {
    num(value).max(0.0).round() as u64
}

fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).map(|s| s.trim().to_string()).unwrap_or_default()
}

fn iso_or_empty(ms: Option<i64>) -> Value {
    Value::String(ms.map(ms_to_iso).unwrap_or_default())
}

/// A session in upstream's archived JSON shape (`normalizeSession` fields),
/// plus the Rust-only `projectPath` and `modelUnpricedTokens`.
pub fn session_to_json(session: &Session) -> Value {
    let t = &session.totals;
    let input = t.tokens.saturating_sub(t.cache_read + t.cache_write + t.output);
    let mut models = Map::new();
    let mut model_costs = Map::new();
    let mut components = Map::new();
    let mut model_unpriced = Map::new();
    for (model, m) in &session.models {
        models.insert(model.clone(), json!(m.tokens));
        if m.cost_usd != 0.0 {
            model_costs.insert(model.clone(), json!(m.cost_usd));
        }
        if m.unpriced > 0 {
            model_unpriced.insert(model.clone(), json!(m.unpriced));
        }
        components.insert(
            model.clone(),
            json!({
                "totalTokens": m.tokens,
                "inputTokens": m.tokens.saturating_sub(m.cache_read + m.cache_write + m.output),
                "cacheReadTokens": m.cache_read,
                "cacheWriteTokens": m.cache_write,
                "outputTokens": m.output,
            }),
        );
    }
    let mut out = json!({
        "client": session.client,
        "sessionId": session.session_id,
        "totalTokens": t.tokens,
        "costUsd": t.cost_usd,
        "messageCount": session.message_count,
        "inputTokens": input,
        "outputTokens": t.output,
        "cacheReadTokens": t.cache_read,
        "cacheWriteTokens": t.cache_write,
        "reasoningTokens": 0,
        "timedOutputTokens": session.timed_output_tokens,
        "timedDurationMs": session.timed_duration_ms,
        "startedAt": iso_or_empty(session.first_active_ms),
        "lastUsedAt": iso_or_empty(session.last_active_ms),
        "contextTokens": 0,
        "contextWindow": 0,
        "projectId": session.project_key,
        "projectLabel": session.project_label,
        "title": session.title,
        "sessionKind": session.meta.session_kind,
        "models": models,
        "modelCosts": model_costs,
        "providers": session.providers,
        "modelTokenComponents": components,
    });
    let obj = out.as_object_mut().expect("object");
    if t.unpriced > 0 {
        obj.insert("unpricedTokens".into(), json!(t.unpriced));
    }
    if !model_unpriced.is_empty() {
        obj.insert("modelUnpricedTokens".into(), Value::Object(model_unpriced));
    }
    if !session.project_path.is_empty() {
        obj.insert("projectPath".into(), json!(session.project_path));
    }
    if let Some(model) = &session.meta.latest_model {
        obj.insert("latestModel".into(), json!(model));
    }
    if crate::sessions::is_reasoning_effort_client(&session.client)
        && let Some(effort) = &session.meta.reasoning_effort
    {
        obj.insert("reasoningEffort".into(), json!(effort));
    }
    if !own_parent(session).is_empty() {
        obj.insert("parentSessionId".into(), json!(own_parent(session)));
    }
    out
}

/// Parse an archived session (ours or upstream's). `None` without a
/// recognizable client and session id.
pub fn session_from_json(value: &Value, fallback_key: Option<&str>) -> Option<Session> {
    let obj = value.as_object()?;
    let raw_client =
        ["client", "source", "platform", "agent", "tool"].iter().map(|k| text(obj.get(*k))).find(|s| !s.is_empty())?;
    let client = normalize_client_name(&raw_client)?;
    let session_id = ["sessionId", "session_id", "session", "conversationId", "threadId"]
        .iter()
        .map(|k| text(obj.get(*k)))
        .find(|s| !s.is_empty())
        .or_else(|| fallback_key.map(|k| k.split_once(':').map(|(_, id)| id).unwrap_or(k).trim().to_string()))
        .filter(|s| !s.is_empty())?;
    let cache_read = uint(obj.get("cacheReadTokens"));
    let cache_write = uint(obj.get("cacheWriteTokens"));
    let output = uint(obj.get("outputTokens"));
    let input = uint(obj.get("inputTokens"));
    let tokens = match obj.get("totalTokens") {
        Some(v) if !v.is_null() => uint(Some(v)),
        _ => input + output + cache_read + cache_write,
    };
    let totals = Totals {
        tokens,
        cost_usd: num(obj.get("costUsd")),
        cache_read,
        cache_write,
        output,
        unpriced: uint(obj.get("unpricedTokens")).min(tokens),
    };
    let map = |key: &str| obj.get(key).and_then(Value::as_object);
    let mut names: BTreeSet<&String> = BTreeSet::new();
    for key in ["models", "modelCosts", "modelTokenComponents"] {
        if let Some(m) = map(key) {
            names.extend(m.keys());
        }
    }
    let single = map("models").is_some_and(|m| m.values().filter(|v| num(Some(v)) > 0.0).count() == 1);
    let mut models = BTreeMap::new();
    for name in names {
        let model_name = name.trim().to_lowercase();
        if model_name.is_empty() {
            continue;
        }
        let tokens = uint(map("models").and_then(|m| m.get(name)));
        let mut m = Totals {
            tokens,
            cost_usd: num(map("modelCosts").and_then(|m| m.get(name))),
            unpriced: uint(map("modelUnpricedTokens").and_then(|m| m.get(name))),
            ..Default::default()
        };
        if let Some(c) = map("modelTokenComponents").and_then(|m| m.get(name)).and_then(Value::as_object) {
            m.cache_read = uint(c.get("cacheReadTokens"));
            m.cache_write = uint(c.get("cacheWriteTokens"));
            m.output = uint(c.get("outputTokens"));
        } else if single && tokens > 0 {
            // Legacy single-model rows: the session's components are the model's.
            m.cache_read = cache_read.min(tokens);
            m.cache_write = cache_write.min(tokens - m.cache_read);
            m.output = output.min(tokens - m.cache_read - m.cache_write);
        }
        let slot: &mut Totals = models.entry(model_name).or_default();
        add_totals(slot, &m);
    }
    let providers = map("providers")
        .map(|m| {
            m.iter().map(|(k, v)| (k.trim().to_lowercase(), uint(Some(v)))).filter(|(k, _)| !k.is_empty()).collect()
        })
        .unwrap_or_default();
    let when = |key: &str| obj.get(key).and_then(Value::as_str).and_then(iso_to_ms);
    let reasoning_effort = if crate::sessions::is_reasoning_effort_client(&client) {
        crate::session_live::normalize_reasoning_effort(obj.get("reasoningEffort").and_then(Value::as_str))
    } else {
        None
    };
    Some(Session {
        client,
        session_id,
        title: text(obj.get("title")),
        project_key: text(obj.get("projectId")),
        project_label: text(obj.get("projectLabel")),
        project_path: text(obj.get("projectPath")),
        totals,
        message_count: uint(obj.get("messageCount")),
        models,
        providers,
        first_active_ms: when("startedAt"),
        last_active_ms: when("lastUsedAt"),
        timed_output_tokens: uint(obj.get("timedOutputTokens")),
        timed_duration_ms: uint(obj.get("timedDurationMs")),
        archived: false,
        meta: crate::sessions::SessionMeta {
            latest_model: obj
                .get("latestModel")
                .and_then(Value::as_str)
                .filter(|m| m.len() <= 256)
                .map(|m| m.trim().to_string())
                .filter(|m| !m.is_empty()),
            reasoning_effort,
            session_kind: text(obj.get("sessionKind")),
            parent_session_id: text(obj.get("parentSessionId")),
            ..Default::default()
        },
    })
}

/// One archive row's `entry_json`.
pub fn entry_to_json(entry: &Entry) -> Value {
    let mut windows = Map::new();
    let mut periods = Map::new();
    for kind in PeriodKind::ALL {
        let i = period_index(kind);
        if let (Some(session), Some(window)) = (&entry.periods[i], &entry.windows[i]) {
            let mut w = Map::new();
            w.insert("capturedAt".into(), json!(ms_to_iso(window.captured_ms)));
            if let Some(day) = &window.day {
                w.insert("day".into(), json!(day));
            }
            if let Some(month) = &window.month {
                w.insert("month".into(), json!(month));
            }
            windows.insert(period_name(kind).into(), Value::Object(w));
            periods.insert(period_name(kind).into(), session_to_json(session));
        }
    }
    let mut out = Map::new();
    out.insert("client".into(), json!(entry.client));
    out.insert("sessionId".into(), json!(entry.session_id));
    out.insert("capturedAt".into(), json!(ms_to_iso(entry.captured_ms)));
    out.insert("day".into(), json!(entry.day));
    out.insert("month".into(), json!(entry.month));
    if let Some(generation) = entry.client_identity_generation {
        out.insert("clientIdentityGeneration".into(), json!(generation));
    }
    if let Some(by) = &entry.superseded_by {
        out.insert("supersededBy".into(), json!(by));
    }
    out.insert("periodWindows".into(), Value::Object(windows));
    out.insert("periods".into(), Value::Object(periods));
    if !entry.days.is_empty() {
        let days: Map<String, Value> = entry
            .days
            .iter()
            .map(|(day, obs)| {
                (
                    day.clone(),
                    json!({ "capturedAt": ms_to_iso(obs.captured_ms), "session": session_to_json(&obs.session) }),
                )
            })
            .collect();
        out.insert("days".into(), Value::Object(days));
    }
    Value::Object(out)
}

/// Parse one stored row (`normalizeSessionUsageArchive` for a single entry).
/// `None` when nothing usable remains (a tombstone).
pub fn entry_from_json(raw_key: &str, value: &Value) -> Option<Entry> {
    let raw = value.as_object()?;
    if is_reasonix_synthetic(&text(raw.get("client")), &text(raw.get("sessionId").or(raw.get("session_id"))), raw_key) {
        return None;
    }
    let captured_ms = raw.get("capturedAt").and_then(Value::as_str).and_then(iso_to_ms).unwrap_or(0);
    let day = text(raw.get("day"));
    let month = text(raw.get("month"));
    let mut entry = Entry {
        client: String::new(),
        session_id: String::new(),
        captured_ms,
        day: day.clone(),
        month: if month.is_empty() { day.get(..7).unwrap_or_default().to_string() } else { month },
        client_identity_generation: raw.get("clientIdentityGeneration").and_then(Value::as_i64),
        superseded_by: None,
        windows: Default::default(),
        periods: Default::default(),
        days: BTreeMap::new(),
    };
    if let Some(days) = raw.get("days").and_then(Value::as_object) {
        for (day, obs) in days {
            if !is_day_key(day) {
                continue;
            }
            let Some(session) = obs.get("session").and_then(|s| session_from_json(s, Some(raw_key))) else { continue };
            if !has_session_usage(&session) || is_reasonix_synthetic(&session.client, &session.session_id, raw_key) {
                continue;
            }
            let at = obs.get("capturedAt").and_then(Value::as_str).and_then(iso_to_ms).unwrap_or(captured_ms);
            entry.client.clone_from(&session.client);
            entry.session_id.clone_from(&session.session_id);
            entry.days.insert(day.clone(), DayObservation { captured_ms: at, session });
        }
    }
    let periods = raw.get("periods").and_then(Value::as_object).unwrap_or(raw);
    let windows = raw.get("periodWindows").and_then(Value::as_object);
    for kind in PeriodKind::ALL {
        let name = period_name(kind);
        let Some(source) = periods.get(name) else { continue };
        let Some(session) = session_from_json(source, Some(raw_key)) else { continue };
        if is_reasonix_synthetic(&session.client, &session.session_id, raw_key) {
            continue;
        }
        let explicit_zero = source.get("totalTokens").and_then(Value::as_f64) == Some(0.0);
        if !has_session_usage(&session) && !explicit_zero {
            continue;
        }
        let w = windows.and_then(|w| w.get(name)).and_then(Value::as_object);
        let at = w.and_then(|w| w.get("capturedAt")).and_then(Value::as_str).and_then(iso_to_ms).unwrap_or(captured_ms);
        let window = Window {
            captured_ms: at,
            day: (kind == PeriodKind::Today).then(|| {
                let d = text(w.and_then(|w| w.get("day")));
                if d.is_empty() { entry.day.clone() } else { d }
            }),
            month: (kind == PeriodKind::Month).then(|| {
                let m = text(w.and_then(|w| w.get("month")));
                if m.is_empty() { entry.month.clone() } else { m }
            }),
        };
        entry.client.clone_from(&session.client);
        entry.session_id.clone_from(&session.session_id);
        let i = period_index(kind);
        entry.periods[i] = Some(session);
        entry.windows[i] = Some(window);
    }
    if entry.client.is_empty() || entry.session_id.is_empty() || entry.is_empty() {
        return None;
    }
    // Only the two legacy links survive normalization.
    if let Some(by) = raw.get("supersededBy").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        if is_legacy_cursor_entry(&entry) {
            entry.superseded_by = session_key("cursor", by.strip_prefix("cursor:").unwrap_or(by));
        }
        if entry.client == "pi"
            && is_pre_split(entry.client_identity_generation)
            && let Some(id) = by.strip_prefix("omp:")
            && let Some(parent) = session_key("omp", id)
        {
            entry.superseded_by = Some(parent);
        }
    }
    Some(entry)
}

impl SessionArchive {
    /// Insert a parsed row under its canonical key. A released client alias
    /// (e.g. `micode:` beside `mimo:`) shares the canonical key: keep the
    /// newest whole observation per period and day, the canonical row winning
    /// ties (`normalizeSessionUsageArchive`).
    pub fn insert_row(&mut self, raw_key: &str, entry: Entry) -> String {
        let key = session_key(&entry.client, &entry.session_id).unwrap_or_else(|| raw_key.to_string());
        let Some(previous) = self.sessions.get_mut(&key) else {
            self.sessions.insert(key.clone(), entry);
            return key;
        };
        let canonical = raw_key == key;
        for kind in PeriodKind::ALL {
            let i = period_index(kind);
            let Some(session) = entry.periods[i].clone() else { continue };
            let before = previous.period_captured_ms(kind);
            let after = entry.period_captured_ms(kind);
            if previous.periods[i].is_some() && (before > after || before == after && !canonical) {
                continue;
            }
            previous.periods[i] = Some(session);
            previous.windows[i] = entry.windows[i].clone();
        }
        for (day, obs) in &entry.days {
            if previous.days.get(day).is_some_and(|kept| {
                kept.captured_ms > obs.captured_ms || kept.captured_ms == obs.captured_ms && !canonical
            }) {
                continue;
            }
            previous.days.insert(day.clone(), obs.clone());
        }
        if entry.captured_ms > previous.captured_ms {
            previous.captured_ms = entry.captured_ms;
            previous.day.clone_from(&entry.day);
            previous.month.clone_from(&entry.month);
        }
        key
    }

    /// Parse upstream's legacy JSON shape (`{ version, sessions: { … } }`).
    pub fn from_json(value: &Value) -> Self {
        let mut archive = Self::default();
        let source = value.get("sessions").and_then(Value::as_object).or_else(|| value.as_object());
        for (key, raw) in source.into_iter().flatten() {
            if let Some(entry) = entry_from_json(key, raw) {
                archive.insert_row(key, entry);
            }
        }
        archive
    }

    /// `{ version: 1, sessions: { … } }`.
    pub fn to_json(&self) -> Value {
        let sessions: Map<String, Value> = self.sessions.iter().map(|(k, e)| (k.clone(), entry_to_json(e))).collect();
        json!({ "version": 1, "sessions": sessions })
    }
}

#[cfg(test)]
mod tests;
