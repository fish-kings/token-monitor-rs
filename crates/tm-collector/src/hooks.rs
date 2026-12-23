//! The usage transform as runtime hooks (upstream `usage/usageTransform.js`
//! and the decoration / WSL steps of `collectUsageOnce`):
//!
//! - [`WslHook`] merges running WSL distros' usage on full ticks and reuses
//!   the frozen snapshot between them (Windows only, opt-in);
//! - [`ProjectRootHook`] resolves linked worktrees to their repository;
//! - [`SessionArchiveHook`] captures every finished scan into
//!   `rs-session-usage-archive.sqlite` and replays retained sessions (deleted
//!   sources) into the published periods and native ranges, marking them
//!   `archived`;
//! - [`ScanPathsHook`] watches the custom scan paths.
//!
//! Register them in that order: WSL first (ranges are dropped when WSL has
//! usage, as `composeNativeRanges` does), then identities, then the archive.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use tm_core::archive::{ProjectTarget, RangeTarget, ScanKind, ScanRecord};
use tm_core::usage::{Period, period_has_usage};
use tm_core::{PeriodKind, UsageSummary};

use crate::archive::{SessionUsageArchive, UPSTREAM_FILE_NAME, archive_path, stamp_at, stamp_now};
use crate::project_root::ProjectRootResolver;
use crate::runtime::{CollectorHook, TickInfo, TickKind};
use crate::sources::{Policy, WatchRoots};
use crate::subprocess::CancelToken;
use crate::{CollectOptions, Tokscale};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn log(message: &str) {
    if std::env::var_os("TOKEN_MONITOR_COLLECTOR_LOG").is_some() {
        eprintln!("[collector] {message}");
    }
}

// ---------------------------------------------------------------- project roots

/// `projectIdentity`: a linked worktree's sessions take their repository's
/// identity and label (`rs-project-roots.json` remembers resolutions).
pub struct ProjectRootHook {
    resolver: ProjectRootResolver,
}

impl ProjectRootHook {
    pub fn in_data_dir(dir: &Path) -> Self {
        Self { resolver: ProjectRootResolver::in_data_dir(dir) }
    }

    fn apply(&self, summary: &mut UsageSummary) {
        for period in [&mut summary.today, &mut summary.month, &mut summary.all_time] {
            self.resolver.apply_to_period(period);
        }
        for period in summary.ranges.values_mut() {
            self.resolver.apply_to_period(period);
        }
    }
}

impl CollectorHook for ProjectRootHook {
    fn after_scan(&self, _tick: &TickInfo, summary: &mut UsageSummary) {
        self.apply(summary);
    }

    fn preview(&self, summary: &mut UsageSummary) {
        self.apply(summary);
    }
}

// ---------------------------------------------------------------- session archive

/// The session archive store plus replay (`createUsageTransform`). The store
/// opens lazily on the first tick (seeded once, read-only, from the
/// installed app's archive); a failed open or write leaves the tick
/// unprojected rather than failing it.
pub struct SessionArchiveHook {
    path: PathBuf,
    upstream: Option<PathBuf>,
    store: Mutex<Option<SessionUsageArchive>>,
    tracked: BTreeSet<String>,
    cursor_events: crate::archive::CursorUsageEvents,
    omp_root: PathBuf,
    /// `codexLocalSessionKeys`: sessions whose source keeps its own ledger.
    source_keys: Mutex<Option<SourceKeys>>,
    /// `usageTransform` `lastUpdate` (for the diagnostic report).
    last_update: Mutex<ArchiveUpdate>,
    /// Dry runs: an in-memory copy, never written back.
    read_only: bool,
}

/// The last capture's outcome (`{ at, durationMs, failureCode }`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ArchiveUpdate {
    /// Epoch ms of the last finished capture.
    pub at: Option<i64>,
    pub duration_ms: Option<u64>,
    /// `archive-write-failed` after a failed capture.
    pub failure_code: Option<&'static str>,
    /// Captures that failed (`onCaptureFailure`), ever.
    pub failures: u64,
}

type SourceKeys = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

fn omp_root() -> PathBuf {
    let home =
        std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    home.join(".omp").join("agent").join("sessions")
}

impl SessionArchiveHook {
    /// `rs-session-usage-archive.sqlite` in `data_dir`, seeded from the
    /// upstream app's `session-usage-archive.sqlite` beside it.
    pub fn in_data_dir(data_dir: &Path, tracked: &[String]) -> Self {
        Self {
            path: archive_path(data_dir),
            upstream: Some(data_dir.join(UPSTREAM_FILE_NAME)),
            store: Mutex::new(None),
            tracked: tracked.iter().cloned().collect(),
            cursor_events: crate::archive::CursorUsageEvents::new(crate::archive::CursorUsageEvents::default_dir()),
            omp_root: omp_root(),
            source_keys: Mutex::new(None),
            last_update: Mutex::new(ArchiveUpdate::default()),
            read_only: false,
        }
    }

    /// An explicit store and optional read-only seed.
    pub fn with_paths(path: PathBuf, upstream: Option<PathBuf>, tracked: &[String]) -> Self {
        Self {
            path,
            upstream,
            store: Mutex::new(None),
            tracked: tracked.iter().cloned().collect(),
            cursor_events: crate::archive::CursorUsageEvents::new(crate::archive::CursorUsageEvents::default_dir()),
            omp_root: omp_root(),
            source_keys: Mutex::new(None),
            last_update: Mutex::new(ArchiveUpdate::default()),
            read_only: false,
        }
    }

    /// Read-only replay for dry runs (`preview`, agent.js:170-177): the
    /// rewrite's archive (else the installed app's) is copied into memory;
    /// scans are captured and replayed there and no file is written.
    pub fn read_only_in_data_dir(data_dir: &Path, tracked: &[String]) -> Self {
        Self { read_only: true, ..Self::in_data_dir(data_dir, tracked) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `getArchiveState()`: (loaded, retained session count, last update).
    pub fn archive_state(&self) -> (bool, Option<usize>, ArchiveUpdate) {
        let update = lock(&self.last_update).clone();
        match lock(&self.store).as_ref() {
            Some(store) => (true, Some(store.archive().sessions.len()), update),
            None => (false, None, update),
        }
    }

    fn finish_capture(&self, started: std::time::Instant, failed: bool) {
        let mut u = lock(&self.last_update);
        u.at = Some(chrono::Utc::now().timestamp_millis());
        u.duration_ms = Some(started.elapsed().as_millis() as u64);
        u.failure_code = failed.then_some("archive-write-failed");
        u.failures += u64::from(failed);
    }

    /// Sessions another ledger owns (the Codex Dots hook's session keys):
    /// never captured, never cleared.
    pub fn set_source_keys(&self, keys: SourceKeys) {
        *lock(&self.source_keys) = Some(keys);
    }

    fn with_store<R>(&self, f: impl FnOnce(&mut SessionUsageArchive) -> R) -> Option<R> {
        let mut guard = lock(&self.store);
        if guard.is_none() {
            let opened = if self.read_only {
                let mut sources = vec![self.path.as_path()];
                sources.extend(self.upstream.as_deref());
                SessionUsageArchive::open_in_memory(&sources)
            } else {
                SessionUsageArchive::open_seeded(&self.path, self.upstream.as_deref())
            };
            match opened {
                Ok((store, seeded)) => {
                    if seeded > 0 {
                        log(&format!("session archive seeded with {seeded} sessions"));
                    }
                    *guard = Some(store);
                }
                Err(error) => {
                    log(&format!("session archive open failed: {error:#}"));
                    return None;
                }
            }
        }
        guard.as_mut().map(f)
    }

    /// Delete the retained data (`clear`): the store reopens empty (and is
    /// not re-seeded) on the next tick. Blocking.
    pub fn clear(&self) -> anyhow::Result<bool> {
        let mut guard = lock(&self.store);
        let store = match guard.take() {
            Some(store) => store,
            None => SessionUsageArchive::open(&self.path)?,
        };
        let removed = store.clear()?;
        // Reopen at once so the next tick does not re-seed from upstream.
        *guard = Some(SessionUsageArchive::open(&self.path)?);
        Ok(removed)
    }

    /// Replay retained sessions into the periods and the native ranges and
    /// mark what replay added `archived`.
    fn project(
        &self,
        store: &SessionUsageArchive,
        summary: &mut UsageSummary,
        now: &tm_core::archive::Stamp,
        fork_parents: &std::collections::BTreeMap<String, String>,
    ) {
        let projection = store.project_with(ProjectTarget::summary(summary), now, fork_parents);
        for kind in PeriodKind::ALL {
            let keys = projection.get(kind);
            if let Some(period) = summary.period_mut(kind) {
                mark_archived(period, keys);
            }
        }
        let windows = summary.range_windows.clone();
        let mut targets: Vec<RangeTarget<'_>> = summary
            .ranges
            .iter_mut()
            .filter_map(|(kind, period)| windows.get(kind).map(|(s, e)| RangeTarget::new(s.clone(), e.clone(), period)))
            .collect();
        if targets.is_empty() {
            return;
        }
        let tracked = (!self.tracked.is_empty()).then_some(&self.tracked);
        store.project_ranges(&mut targets, tracked, now);
        for target in targets {
            let keys = target.archived;
            mark_archived(target.period, &keys);
        }
    }
}

fn mark_archived(period: &mut Period, keys: &BTreeSet<String>) {
    for key in keys {
        if let Some(session) = period.sessions.get_mut(key) {
            session.archived = true;
        }
    }
}

impl CollectorHook for SessionArchiveHook {
    fn after_scan(&self, tick: &TickInfo, summary: &mut UsageSummary) {
        let now = stamp_at(&tick.collected_at);
        let kind = if tick.kind == TickKind::Full { ScanKind::Full } else { ScanKind::Watch };
        let started = std::time::Instant::now();
        self.with_store(|store| {
            let source_archived_keys =
                lock(&self.source_keys).as_ref().map(|f| f().into_iter().collect()).unwrap_or_default();
            let record = ScanRecord {
                native_range_days: tick.native_days.as_deref(),
                source_archived_keys,
                ..ScanRecord::summary(kind, summary)
            };
            if let Err(error) = store.capture(&record, &now) {
                // A failed write must not publish a half-updated projection.
                self.finish_capture(started, true);
                log(&format!("session archive write failed: {error:#}"));
                return;
            }
            self.finish_capture(started, false);
            let full = (kind == ScanKind::Full).then_some(&summary.all_time);
            let forks = match store.link_legacy_rows(full, now.ms, &self.cursor_events, &self.omp_root) {
                Ok(forks) => forks,
                Err(error) => {
                    log(&format!("session archive link failed: {error:#}"));
                    return;
                }
            };
            self.project(store, summary, &now, &forks);
        });
    }

    fn preview(&self, summary: &mut UsageSummary) {
        let now = stamp_now();
        self.with_store(|store| {
            let _ = store.refresh();
            self.project(store, summary, &now, &Default::default());
        });
    }
}

// ---------------------------------------------------------------- custom scan paths

/// Watch the custom scan paths (`TOKSCALE_EXTRA_DIRS` is set on the scanner
/// by the owner) with the custom-root policy.
pub struct ScanPathsHook {
    roots: Vec<(String, Vec<String>)>,
}

impl ScanPathsHook {
    pub fn new(value: &serde_json::Value) -> Self {
        Self { roots: crate::scan_paths::normalize_custom_scan_paths(value) }
    }

    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }
}

impl CollectorHook for ScanPathsHook {
    fn custom_scan_paths(&self) -> Option<Vec<(String, Vec<String>)>> {
        Some(self.roots.clone())
    }

    fn watch_roots(&self, roots: &mut WatchRoots) {
        for (client, dirs) in &self.roots {
            for dir in dirs {
                roots.add_root(client, PathBuf::from(dir), Policy::Custom);
            }
        }
    }
}

// ---------------------------------------------------------------- WSL

/// WSL usage (architecture.md "WSL"): scanned serially on full ticks, frozen
/// between them so watch ticks stay exact and never spawn `wsl.exe`.
pub struct WslHook {
    tokscale: Arc<Tokscale>,
    options: CollectOptions,
    frozen: Mutex<Option<UsageSummary>>,
    /// `wslStatus.detected` / `withData` of the last WSL scan.
    observation: Mutex<Option<crate::client_health::WslObservation>>,
    cancel: CancelToken,
}

impl WslHook {
    pub fn new(tokscale: Arc<Tokscale>, options: CollectOptions) -> Self {
        Self { tokscale, options, frozen: Mutex::new(None), observation: Mutex::new(None), cancel: CancelToken::new() }
    }
}

impl Drop for WslHook {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl CollectorHook for WslHook {
    fn wsl_observation(&self) -> Option<crate::client_health::WslObservation> {
        lock(&self.observation).clone()
    }

    fn after_scan(&self, tick: &TickInfo, summary: &mut UsageSummary) {
        if tick.kind == TickKind::Full || lock(&self.frozen).is_none() {
            let host = crate::wsl::RealHost;
            match crate::wsl::collect_wsl_usage(
                &self.tokscale,
                &host,
                &self.options,
                &self.options.clients,
                &self.cancel,
            ) {
                Ok(usage) => {
                    for (home, error) in &usage.failures {
                        log(&format!("WSL scan of {home} failed: {error}"));
                    }
                    let with_data = usage
                        .summary
                        .all_time
                        .clients
                        .iter()
                        .filter(|(_, t)| t.tokens > 0)
                        .map(|(c, _)| c.clone())
                        .collect();
                    *lock(&self.observation) =
                        Some(crate::client_health::WslObservation { detected: usage.detected.clone(), with_data });
                    *lock(&self.frozen) = Some(usage.summary);
                }
                Err(error) => log(&format!("WSL scan failed: {error}")),
            }
        }
        let frozen = lock(&self.frozen);
        let Some(wsl) = frozen.as_ref() else { return };
        summary.today.add_period(&wsl.today);
        summary.month.add_period(&wsl.month);
        summary.all_time.add_period(&wsl.all_time);
        // WSL has no day windows: ranges cannot include it exactly.
        if period_has_usage(Some(&wsl.all_time)) {
            summary.ranges.clear();
            summary.range_windows.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Local;
    use serde_json::json;
    use tm_core::usage::period_from_report;

    fn period(rows: &[(&str, u64)]) -> Period {
        let entries: Vec<_> =
            rows.iter().map(|(id, tokens)| json!({ "client": "claude", "sessionId": id, "input": tokens })).collect();
        period_from_report(&json!({ "entries": entries }))
    }

    fn tick(kind: TickKind) -> TickInfo {
        TickInfo {
            kind,
            reason: "test".into(),
            targets: Vec::new(),
            day_key: String::new(),
            calendar_key: String::new(),
            explicit_full: false,
            collected_at: Local::now(),
            native_days: None,
        }
    }

    #[test]
    fn archive_hook_replays_deleted_sessions_as_archived() {
        let dir = std::env::temp_dir().join(format!("tm-hooks-archive-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hook = SessionArchiveHook::with_paths(archive_path(&dir), None, &["claude".to_string()]);
        let both = period(&[("a", 10), ("b", 20)]);
        let mut first = UsageSummary { today: both.clone(), month: both.clone(), all_time: both, ..Default::default() };
        hook.after_scan(&tick(TickKind::Full), &mut first);
        assert!(first.all_time.sessions.values().all(|s| !s.archived));
        // `b`'s source file is deleted: the next full scan no longer lists it.
        let only_a = period(&[("a", 15)]);
        let mut second =
            UsageSummary { today: only_a.clone(), month: only_a.clone(), all_time: only_a, ..Default::default() };
        hook.after_scan(&tick(TickKind::Full), &mut second);
        let b = &second.all_time.sessions["claude:b"];
        assert!(b.archived);
        assert_eq!(b.totals.tokens, 20);
        assert_eq!(second.all_time.totals.tokens, 35);
        assert!(!second.all_time.sessions["claude:a"].archived);
        assert!(hook.path().is_file());
        // Clearing drops the retained row.
        assert!(hook.clear().unwrap());
        let only_a = period(&[("a", 15)]);
        let mut third =
            UsageSummary { today: only_a.clone(), month: only_a.clone(), all_time: only_a, ..Default::default() };
        hook.after_scan(&tick(TickKind::Full), &mut third);
        assert!(!third.all_time.sessions.contains_key("claude:b"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
