//! The tracked-tools health drill-down (upstream `clientHealthPresentation.js`,
//! `clientSourceIpc.js`, `clientSourceObservations.js`, `clientRescanState.js`,
//! `qoderCollectionSettings.js` and `clientHealthPanel` / `clientHealthGroup` /
//! `clientHealthActions` in `app.js`), the Codex Dots rows and the WSL panel
//! (`renderWslPanel`, `wslStatusPresentation.js`).

#[cfg(test)]
use std::collections::BTreeMap;
use std::path::Path;

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};
use tm_collector::client_health::{self as ch, HealthEnv};
use tm_core::client_prefs;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};

/// `ANTIGRAVITY_ACP_SOURCE_ID`
const ACP: &str = ch::ANTIGRAVITY_ACP_SOURCE_ID;
/// `clientSources` caps the probed roots it returns.
const MAX_SOURCES: usize = 32;
/// `createClientRescanState({ failureMs })`
const FEEDBACK_MS: u64 = 3000;
/// A re-scan with no tick after this long reports failure.
const RESCAN_TIMEOUT_MS: u64 = 120_000;
/// `TOKEN_MONITOR_WSL_SQLITE_GUIDE_URL`
const WSL_SQLITE_GUIDE_URL: &str = "https://github.com/Javis603/token-monitor/blob/main/docs/wsl-sqlite-setup.md";

// ------------------------------------------------------------------ data

/// One probed root (`clientSources` entry).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Source {
    pub id: String,
    pub dir: String,
    pub exists: bool,
    pub pending: bool,
    pub custom: bool,
    /// An exact-file source: reveal selects it instead of opening it.
    pub source_path: Option<String>,
    pub optional: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PathInfo {
    pub dir: String,
    pub exists: bool,
    pub pending: bool,
    pub custom: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Check {
    pub id: String,
    pub exists: bool,
    pub paths: Vec<PathInfo>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Collection {
    pub state: String,
    pub last_attempt: String,
    pub last_success: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CollectionGroup {
    Single(Collection),
    /// Qoder's grouped row: one entry per edition.
    Editions(Vec<(&'static str, Collection)>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Ok,
    Neutral,
    Warn,
    Muted,
    Setup,
}

impl Tone {
    pub fn color(self) -> Rgba {
        match self {
            Tone::Ok => theme::success(),
            Tone::Warn | Tone::Setup => theme::orange(),
            Tone::Neutral | Tone::Muted => theme::muted(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Note {
    pub code: String,
    pub group: &'static str,
    pub tone: Tone,
    pub client: Option<&'static str>,
}

/// `clientHealthDetail`: the three groups and their notes.
#[derive(Debug, Clone, PartialEq)]
pub struct Detail {
    pub overall: String,
    pub source_state: String,
    pub detected: i64,
    pub checked: i64,
    pub checks: Vec<Check>,
    pub collection: CollectionGroup,
    /// `today`, `month`, `allTime`: tokens and cost.
    pub periods: [(&'static str, u64, f64); 3],
    pub last_activity_day: String,
    pub notes: Vec<Note>,
}

/// `DIAGNOSTIC_TONES` / `DIAGNOSTIC_GROUPS`
fn diagnostic(code: &str) -> Option<(&'static str, Tone)> {
    Some(match code {
        "source-missing" => ("source", Tone::Muted),
        "no-usage-observed" => ("data", Tone::Muted),
        "wsl-detected-no-data" => ("data", Tone::Neutral),
        "sync-failed" | "sync-timeout" | "sync-spawn-failed" | "sync-exit-error" | "sync-lock-present" => {
            ("collection", Tone::Warn)
        }
        _ => return None,
    })
}

/// `healthFor`
pub fn health_entry<'a>(health: Option<&'a Value>, client: &str) -> Option<&'a Value> {
    health?.get("clients")?.as_object()?.get(&client.trim().to_lowercase())
}

/// `clientHealthCountsForTracked` (clientHealthPresentation.js:102–117): the
/// healthy / review / unavailable counts, only when they partition every
/// tracked tool (`waiting` + `attention` share "review"); `None` falls back to
/// the plain settings summary.
pub fn health_counts_for_tracked(health: Option<&Value>, tracked: &[String]) -> Option<(usize, usize, usize)> {
    health?.get("clients")?.as_object()?;
    let ids: std::collections::BTreeSet<String> =
        tracked.iter().map(|id| id.trim().to_lowercase()).filter(|id| !id.is_empty()).collect();
    let (mut healthy, mut review, mut unavailable) = (0, 0, 0);
    for id in &ids {
        match health_entry(health, id).and_then(|e| e.get("overall")).and_then(Value::as_str) {
            Some("healthy") => healthy += 1,
            Some("waiting" | "attention") => review += 1,
            Some("unavailable") => unavailable += 1,
            _ => return None,
        }
    }
    Some((healthy, review, unavailable))
}

/// `mergeSourceChecks`: canonical checks first (their state is the wire's),
/// local paths only explain them.
pub fn merge_source_checks(checks: &[(String, bool)], sources: &[Source]) -> Vec<Check> {
    let mut groups: Vec<Check> = Vec::new();
    let mut canonical: Vec<String> = Vec::new();
    for (id, exists) in checks {
        if id.is_empty() || groups.iter().any(|g| &g.id == id) {
            continue;
        }
        canonical.push(id.clone());
        groups.push(Check { id: id.clone(), exists: *exists, paths: Vec::new() });
    }
    for source in sources {
        if source.id.is_empty() {
            continue;
        }
        let index = match groups.iter().position(|g| g.id == source.id) {
            Some(i) => {
                if !canonical.contains(&source.id) {
                    groups[i].exists |= source.exists;
                }
                i
            }
            None => {
                groups.push(Check { id: source.id.clone(), exists: source.exists, paths: Vec::new() });
                groups.len() - 1
            }
        };
        if !source.dir.is_empty() {
            groups[index].paths.push(PathInfo {
                dir: source.dir.clone(),
                exists: source.exists,
                pending: source.pending,
                custom: source.custom,
            });
        }
    }
    groups
}

fn text_of(v: Option<&Value>) -> String {
    v.and_then(Value::as_str).unwrap_or("").to_string()
}

fn num_of(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_f64).unwrap_or(0.0) as i64
}

/// `clientHealthDetailFromEntry`
pub fn detail_from_entry(entry: &Value, usage: [(&'static str, u64, f64); 3], sources: &[Source]) -> Detail {
    let source = entry.get("source");
    let wire: Vec<(String, bool)> = source
        .and_then(|s| s.get("checks"))
        .and_then(Value::as_array)
        .map(|list| list.iter().map(|c| (text_of(c.get("id")), c.get("exists") == Some(&Value::Bool(true)))).collect())
        .unwrap_or_default();
    let acp = wire.iter().find(|(id, _)| id == ACP);
    let detected = num_of(source.and_then(|s| s.get("detectedCount"))) - i64::from(acp.is_some_and(|(_, e)| *e));
    let checked = num_of(source.and_then(|s| s.get("checkedCount"))) - i64::from(acp.is_some());
    let source_state = if acp.is_some() {
        if detected > 0 {
            "detected"
        } else if checked > 0 {
            "missing"
        } else {
            "unknown"
        }
        .to_string()
    } else {
        source.and_then(|s| s.get("state")).and_then(Value::as_str).unwrap_or("unknown").to_string()
    };
    let wire: Vec<(String, bool)> = wire.into_iter().filter(|(id, _)| id != ACP).collect();
    let collection = entry.get("collection");
    let data = entry.get("data");
    let overall = entry.get("overall").and_then(Value::as_str).unwrap_or("unknown").to_string();
    let quiet = overall == "unavailable";
    let notes = entry
        .get("diagnostics")
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|d| {
                    let code = text_of(d.get("code"));
                    let (group, tone) = diagnostic(&code)?;
                    if quiet && (code == "source-missing" || code == "no-usage-observed") {
                        return None;
                    }
                    Some(Note { code, group, tone, client: None })
                })
                .collect()
        })
        .unwrap_or_default();
    Detail {
        overall,
        source_state,
        detected,
        checked,
        checks: merge_source_checks(&wire, sources),
        collection: CollectionGroup::Single(Collection {
            state: collection.and_then(|c| c.get("state")).and_then(Value::as_str).unwrap_or("unknown").to_string(),
            last_attempt: text_of(collection.and_then(|c| c.get("lastAttemptAt"))),
            last_success: text_of(collection.and_then(|c| c.get("lastSuccessAt"))),
        }),
        periods: usage,
        last_activity_day: text_of(data.and_then(|d| d.get("lastActivityDay"))),
        notes,
    }
}

/// `clientHealthPlaceholderDetail`: no collector snapshot yet, so only the
/// local roots speak.
pub fn placeholder_detail(usage: [(&'static str, u64, f64); 3], sources: &[Source], collection_state: &str) -> Detail {
    let mut checks: Vec<(String, bool)> = Vec::new();
    for s in sources {
        let id = s.id.trim();
        if id.is_empty() {
            continue;
        }
        match checks.iter_mut().find(|(c, _)| c == id) {
            Some(found) => found.1 |= s.exists,
            None => checks.push((id.to_string(), s.exists)),
        }
    }
    let detected = checks.iter().filter(|(_, e)| *e).count();
    let state = if checks.is_empty() {
        "unknown"
    } else if detected > 0 {
        "detected"
    } else {
        "missing"
    };
    let mut source = json!({ "state": state, "detectedCount": detected, "checkedCount": checks.len() });
    if !checks.is_empty() {
        source["checks"] = Value::Array(checks.iter().map(|(id, e)| json!({ "id": id, "exists": e })).collect());
    }
    let entry = json!({
        "source": source,
        "collection": { "state": collection_state },
        "data": { "liveTokens": 0 },
        "overall": "unknown"
    });
    detail_from_entry(&entry, usage, sources)
}

/// `qoderDisplay.healthDetail`: both editions as one panel.
pub fn qoder_detail(editions: Vec<(&'static str, Detail)>) -> Detail {
    let mut base = editions[0].1.clone();
    let checked: i64 = editions.iter().map(|(_, d)| d.checked).sum();
    let detected: i64 = editions.iter().map(|(_, d)| d.detected).sum();
    base.checked = checked;
    base.detected = detected;
    base.source_state = if checked == 0 {
        "unknown"
    } else if detected > 0 {
        "detected"
    } else {
        "missing"
    }
    .into();
    base.checks = editions.iter().flat_map(|(_, d)| d.checks.clone()).collect();
    base.collection = CollectionGroup::Editions(
        editions
            .iter()
            .map(|(id, d)| match &d.collection {
                CollectionGroup::Single(c) => (*id, c.clone()),
                CollectionGroup::Editions(_) => (*id, Collection::default()),
            })
            .collect(),
    );
    for (i, period) in base.periods.iter_mut().enumerate() {
        period.1 = editions.iter().map(|(_, d)| d.periods[i].1).sum();
        period.2 = editions.iter().map(|(_, d)| d.periods[i].2).sum();
    }
    base.last_activity_day =
        editions.iter().map(|(_, d)| d.last_activity_day.clone()).filter(|d| !d.is_empty()).max().unwrap_or_default();
    base.notes = editions
        .iter()
        .flat_map(|(id, d)| d.notes.iter().map(move |n| Note { client: Some(*id), ..n.clone() }))
        .collect();
    base
}

/// `sourceRootExists`
fn root_exists(root: &ch::CheckRoot) -> bool {
    if let Some(file) = &root.source_path {
        return std::fs::metadata(file).is_ok_and(|m| m.is_file());
    }
    if root.id == "vscode-workspace-storage" {
        return std::fs::read_dir(&root.dir).is_ok_and(|it| {
            it.flatten().any(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.path().join("chatSessions").is_dir())
        });
    }
    root.dir.is_dir()
}

fn path_text(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// `clientDiagnosticRoots` for one client: every root with its existence;
/// Antigravity's IDE and CLI roots first.
pub fn diagnostic_roots(client: &str, env: &HealthEnv, custom: &[(String, Vec<String>)]) -> Vec<Source> {
    let roots = ch::client_source_roots(&[client.to_string()], env, custom);
    let mut out: Vec<Source> = Vec::new();
    if client == "antigravity" {
        for dir in ch::antigravity_data_roots(&env.home) {
            out.push(Source {
                id: "antigravity-ide-source".into(),
                exists: dir.is_dir(),
                dir: path_text(&dir),
                ..Source::default()
            });
        }
        let cli = ch::antigravity_cli_data_dir(env);
        out.push(Source {
            id: "antigravity-cli-data".into(),
            exists: cli.is_dir(),
            dir: path_text(&cli),
            ..Source::default()
        });
    }
    for root in roots.get(client).into_iter().flatten() {
        out.push(Source {
            id: root.id.to_string(),
            dir: path_text(root.source_path.as_ref().unwrap_or(&root.dir)),
            exists: root_exists(root),
            pending: false,
            custom: root.custom,
            source_path: root.source_path.as_ref().map(|p| path_text(p)),
            optional: root.optional,
        });
    }
    out
}

/// `clientSources(clientId)`: the visible roots (a missing optional root is
/// hidden), de-duplicated, ACP roots last, at most 32 others (custom kept).
pub fn client_sources(client: &str, env: &HealthEnv, custom: &[(String, Vec<String>)]) -> Vec<Source> {
    let mut seen: Vec<(String, String)> = Vec::new();
    let roots: Vec<Source> = diagnostic_roots(client, env, custom)
        .into_iter()
        .filter(|r| !(r.optional && !r.exists))
        .filter(|r| {
            let key = (r.id.clone(), r.dir.clone());
            if seen.contains(&key) {
                false
            } else {
                seen.push(key);
                true
            }
        })
        .collect();
    let automatic: Vec<Source> = roots.iter().filter(|r| r.id == ACP).cloned().collect();
    let all: Vec<Source> =
        if automatic.is_empty() { roots } else { roots.into_iter().filter(|r| r.id != ACP).collect() };
    let custom_roots: Vec<Source> = all.iter().filter(|r| r.custom).take(MAX_SOURCES).cloned().collect();
    let mut sources = if all.len() <= MAX_SOURCES {
        all
    } else {
        let mut kept: Vec<Source> =
            all.iter().filter(|r| !r.custom).take(MAX_SOURCES - custom_roots.len()).cloned().collect();
        kept.extend(custom_roots);
        kept
    };
    sources.extend(automatic);
    sources
}

/// `untrackedClientsWithData`: untracked tools with an existing local root
/// (or, with the WSL scan on, data in a running distro).
pub fn untracked_with_data(
    untracked: &[String],
    env: &HealthEnv,
    custom: &[(String, Vec<String>)],
    wsl: bool,
) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    let roots = ch::client_source_roots(untracked, env, custom);
    for client in untracked {
        if roots
            .get(client)
            .is_some_and(|list| list.iter().filter(|r| !(r.optional && !root_exists(r))).any(root_exists))
        {
            found.push(client.clone());
        }
    }
    let remaining: Vec<String> = untracked.iter().filter(|c| !found.contains(c)).cloned().collect();
    if wsl && cfg!(windows) && !remaining.is_empty() {
        for id in tm_collector::wsl::detect_wsl_clients(&tm_collector::wsl::RealHost, Some(&remaining)) {
            let id = id.trim().to_lowercase();
            if remaining.contains(&id) && !found.contains(&id) {
                found.push(id);
            }
        }
    }
    untracked.iter().filter(|c| found.contains(c)).cloned().collect()
}

/// `shouldShowSqliteHelp`
pub fn should_show_sqlite_help(state: &str, detected: &[String], with_data: &[String]) -> bool {
    matches!(state, "active" | "no-data")
        && detected.iter().any(|id| {
            let id = id.trim().to_lowercase();
            !id.is_empty() && !with_data.iter().any(|w| w.trim().eq_ignore_ascii_case(&id))
        })
}

/// `clientSourcesPanelIds`
pub fn panel_ids(client: &str) -> Vec<&'static str> {
    if client == "qoder" {
        client_prefs::QODER_IDS.to_vec()
    } else {
        tm_core::catalog::client(client).map(|v| vec![v.id]).unwrap_or_default()
    }
}

/// `relativeDayLabel`
fn relative_day(day: &str) -> SharedString {
    let today = chrono::Local::now().date_naive();
    let Ok(parsed) = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d") else { return day.to_string().into() };
    let days = (today - parsed).num_days();
    match days {
        0 => t("settings.tools.health.day.today"),
        1 => t("settings.tools.health.day.yesterday"),
        n if n > 1 => t_with("settings.tools.health.day.daysAgo", &[("n", &n.to_string())]),
        _ => day.to_string().into(),
    }
}

/// `formatAgo(now - stamp)`
fn ago(stamp: &str) -> SharedString {
    let then = chrono::DateTime::parse_from_rfc3339(stamp).map(|d| d.timestamp_millis()).ok();
    let now = chrono::Utc::now().timestamp_millis();
    let (unit, n) = crate::service_status::ago_bucket((now - then.unwrap_or(now)).max(0));
    t_with(&format!("serviceStatus.ago{unit}"), &[("n", &n.to_string())])
}

/// `friendlyPath`
fn friendly(dir: &str) -> String {
    let home = std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")).unwrap_or_default();
    let home = home.trim_end_matches(['/', '\\']);
    if home.is_empty() {
        return dir.to_string();
    }
    let windows = cfg!(windows);
    let (d, h) = if windows { (dir.to_lowercase(), home.to_lowercase()) } else { (dir.to_string(), home.to_string()) };
    if d == h {
        return "~".into();
    }
    if !d.starts_with(&h) {
        return dir.to_string();
    }
    match dir[home.len()..].chars().next() {
        Some('/') | Some('\\') => format!("~{}", &dir[home.len()..]),
        _ => dir.to_string(),
    }
}

// ------------------------------------------------------------------ state

/// `clientRescanState` entry.
#[derive(Debug, Clone, Default)]
pub struct Rescan {
    pub request: u64,
    pub pending: bool,
    pub feedback: String,
    /// `collected_at` when the request started: a later tick finishes it.
    since: Option<chrono::DateTime<chrono::Local>>,
    /// Set by the repair flow: what the lock repair did.
    repair: Option<&'static str>,
}

/// The probed sources of one client for one health snapshot.
#[derive(Debug, Clone, Default)]
pub struct SourceCache {
    key: String,
    sources: Vec<Source>,
}

impl TokenMonitor {
    fn custom_scan_list(&self) -> Vec<(String, Vec<String>)> {
        tm_collector::scan_paths::normalize_custom_scan_paths(&self.settings.custom_scan_paths)
    }

    fn client_tracked(&self, id: &str) -> bool {
        self.settings.collect.clients.iter().any(|c| c == id)
    }

    /// `clientSourcesIdentity`: a new health snapshot, tracking change or
    /// custom path re-probes.
    fn sources_key(&self, id: &str) -> String {
        let health = self.client_health.as_ref();
        let observed = if health_entry(health, id).is_some() {
            text_of(health.and_then(|h| h.get("observedAt")))
        } else {
            String::new()
        };
        format!("{id}|{observed}|{}|{}", self.client_tracked(id), self.settings.custom_scan_paths)
    }

    /// `loadClientSources`: probe the open row's roots off the UI thread.
    pub(super) fn ensure_client_sources(&mut self, row: &str, force: bool, cx: &mut Context<Self>) {
        for id in panel_ids(row) {
            let key = self.sources_key(id);
            let state = &mut self.settings_panel.collection;
            let fresh = state.sources.get(id).is_some_and(|c| c.key == key);
            if (!force && fresh) || state.sources_pending.get(id) == Some(&key) {
                continue;
            }
            state.sources_pending.insert(id.to_string(), key.clone());
            let custom = self.custom_scan_list();
            let task = cx.background_executor().spawn(async move {
                HealthEnv::current().map(|env| client_sources(id, &env, &custom)).unwrap_or_default()
            });
            cx.spawn(async move |this, cx| {
                let sources = task.await;
                let _ = this.update(cx, |this, cx| {
                    let state = &mut this.settings_panel.collection;
                    if state.sources_pending.get(id) == Some(&key) {
                        state.sources_pending.remove(id);
                        state.sources.insert(id.to_string(), SourceCache { key, sources });
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }

    /// `localClientSources`: the cached probe (marked pending while a newer
    /// one runs), plus the WSL marker.
    fn local_sources(&self, id: &str) -> Option<Vec<Source>> {
        let state = &self.settings_panel.collection;
        let mut sources = state.sources.get(id).map(|c| {
            let pending = state.sources_pending.contains_key(id) || c.key != self.sources_key(id);
            c.sources
                .iter()
                .map(|s| if pending { Source { exists: false, pending: true, ..s.clone() } } else { s.clone() })
                .collect::<Vec<_>>()
        });
        if self.wsl_status().is_some_and(|(_, detected, _)| detected.iter().any(|d| d == id)) {
            sources.get_or_insert_with(Vec::new).push(Source {
                id: "wsl-home".into(),
                exists: true,
                ..Source::default()
            });
        }
        sources
    }

    /// `clientPeriodUsage`
    fn period_usage(&self, id: &str) -> [(&'static str, u64, f64); 3] {
        let get = |p: &tm_core::usage::Period| p.clients.get(id).map(|t| (t.tokens, t.cost_usd)).unwrap_or((0, 0.0));
        let (a, b, c) = (get(&self.summary.today), get(&self.summary.month), get(&self.summary.all_time));
        [("today", a.0, a.1), ("month", b.0, b.1), ("allTime", c.0, c.1)]
    }

    /// `clientEditionHealthDetail`
    fn edition_detail(&self, id: &str) -> Detail {
        let usage = self.period_usage(id);
        let sources: Vec<Source> =
            self.local_sources(id).unwrap_or_default().into_iter().filter(|s| s.id != ACP).collect();
        match health_entry(self.client_health.as_ref(), id) {
            Some(entry) => detail_from_entry(entry, usage, &sources),
            None => placeholder_detail(usage, &sources, if self.client_tracked(id) { "waiting" } else { "notTracked" }),
        }
    }

    /// `clientHealthDetailFor`
    pub(super) fn client_detail(&self, row: &str) -> Detail {
        if row == "qoder" {
            qoder_detail(client_prefs::QODER_IDS.iter().map(|id| (*id, self.edition_detail(id))).collect())
        } else {
            self.edition_detail(row)
        }
    }

    /// `untrackedClientsWithData`, re-probed when the untracked set, the
    /// custom paths or the WSL switch change.
    pub(super) fn ensure_untracked_probe(&mut self, cx: &mut Context<Self>) {
        let untracked: Vec<String> =
            super::known_clients().into_iter().filter(|id| !self.client_tracked(id)).map(String::from).collect();
        let key =
            format!("{}|{}|{}", untracked.join(","), self.settings.custom_scan_paths, self.settings.wsl_scan_enabled);
        if self.settings_panel.collection.untracked_key == key {
            return;
        }
        self.settings_panel.collection.untracked_key = key.clone();
        let custom = self.custom_scan_list();
        let wsl = self.settings.wsl_scan_enabled;
        let task = cx.background_executor().spawn(async move {
            HealthEnv::current().map(|env| untracked_with_data(&untracked, &env, &custom, wsl)).unwrap_or_default()
        });
        cx.spawn(async move |this, cx| {
            let found = task.await;
            let _ = this.update(cx, |this, cx| {
                if this.settings_panel.collection.untracked_key == key {
                    this.settings_panel.collection.untracked_detected = found;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Finish re-scans whose tick has arrived.
    pub(super) fn settle_rescans(&mut self, cx: &mut Context<Self>) {
        let collected = self.collected_at;
        let done: Vec<(String, u64, Option<&'static str>)> = self
            .settings_panel
            .collection
            .rescans
            .iter()
            .filter(|(_, r)| r.pending && collected.is_some() && collected != r.since)
            .map(|(id, r)| (id.clone(), r.request, r.repair))
            .collect();
        for (id, request, repair) in done {
            let code = match repair {
                Some("not-found") => "rescanned",
                Some(_) => "repaired",
                None => "",
            };
            self.finish_rescan(&id, request, code, cx);
        }
    }

    /// `clientRescans.begin` + `rescanClient`: a Today tick targeted at this
    /// tool with its self-sync forced (`main.js:8360`, `collector.js:4016–4038`).
    fn begin_rescan(&mut self, id: &str, repair: Option<&'static str>, cx: &mut Context<Self>) {
        let state = &mut self.settings_panel.collection;
        state.rescan_seq += 1;
        let request = state.rescan_seq;
        state.rescans.insert(
            id.to_string(),
            Rescan { request, pending: true, feedback: String::new(), since: self.collected_at, repair },
        );
        let failed = match repair {
            Some("repaired") => "repaired-rescan-failed",
            _ => "rescan-failed",
        };
        match &self.collector {
            Some(collector) if self.client_tracked(id) => {
                // `rescanClient` → `refreshUsageClient(client, { forceSync: true })`.
                collector.refresh_client(id, true);
            }
            _ => {
                self.finish_rescan(id, request, failed, cx);
                return;
            }
        }
        let id = id.to_string();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(std::time::Duration::from_millis(RESCAN_TIMEOUT_MS)).await;
            let _ = this.update(cx, |this, cx| this.finish_rescan(&id, request, failed, cx));
        })
        .detach();
        cx.notify();
    }

    /// `clientRescans.finish`: feedback clears after three seconds.
    fn finish_rescan(&mut self, id: &str, request: u64, code: &'static str, cx: &mut Context<Self>) {
        let Some(entry) = self.settings_panel.collection.rescans.get_mut(id) else { return };
        if entry.request != request || !entry.pending {
            return;
        }
        entry.pending = false;
        entry.feedback = code.to_string();
        if !code.is_empty() {
            let id = id.to_string();
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(FEEDBACK_MS)).await;
                let _ = this.update(cx, |this, cx| {
                    if let Some(e) = this.settings_panel.collection.rescans.get_mut(&id)
                        && e.request == request
                    {
                        e.feedback.clear();
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        self.ensure_client_sources(id, true, cx);
        cx.notify();
    }

    /// `repairClientSyncLock`: confirm, remove a stale Antigravity lock, re-scan.
    fn repair_sync_lock(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t("settings.tools.health.repairConfirm"),
            None,
            &[
                PromptButton::Other(t("settings.tools.health.repairAndRescan")),
                PromptButton::Cancel(t("settings.common.cancel")),
            ],
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            let repair = cx
                .background_executor()
                .spawn(async {
                    tm_collector::selfsync::repair_antigravity_sync_lock(
                        &tm_collector::selfsync::antigravity_sync_lock_path(),
                    )
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if repair.ok() {
                    this.begin_rescan(id, Some(repair.id()), cx);
                } else {
                    let code = match repair.id() {
                        "owner-active" => "owner-active",
                        "unsafe-lock" => "unsafe-lock",
                        _ => "repair-failed",
                    };
                    let state = &mut this.settings_panel.collection;
                    state.rescan_seq += 1;
                    let request = state.rescan_seq;
                    state.rescans.insert(id.to_string(), Rescan { request, pending: true, ..Rescan::default() });
                    this.finish_rescan(id, request, code, cx);
                }
            });
        })
        .detach();
    }

    /// `revealClientSource`: the first existing root (an exact file is
    /// selected in its folder, a directory is opened).
    fn reveal_client_source(&self, id: &str, cx: &mut Context<Self>) {
        let Some(env) = HealthEnv::current() else { return };
        let roots = diagnostic_roots(id, &env, &self.custom_scan_list());
        let Some(target) = roots.into_iter().find(|r| r.exists) else { return };
        match target.source_path {
            Some(file) => cx.reveal_path(Path::new(&file)),
            None => cx.open_with_system(Path::new(&target.dir)),
        }
    }

    // -------------------------------------------------------------- WSL

    /// `localWslStatus()`: `(state, detected, withData)` on Windows once known.
    pub(super) fn wsl_status(&self) -> Option<(&'static str, Vec<String>, Vec<String>)> {
        if !cfg!(windows) {
            return None;
        }
        if !self.settings.wsl_scan_enabled {
            return Some(("disabled", Vec::new(), Vec::new()));
        }
        let probe = self.settings_panel.collection.wsl_probe?;
        if probe != "ok" {
            return Some((probe, Vec::new(), Vec::new()));
        }
        let observation = super::wsl_observation()?;
        let state = if observation.with_data.is_empty() { "no-data" } else { "active" };
        Some((state, observation.detected, observation.with_data))
    }

    /// `probeWslState` off the UI thread (Windows only).
    pub(super) fn probe_wsl(&mut self, cx: &mut Context<Self>) {
        if !cfg!(windows) || !self.settings.wsl_scan_enabled {
            return;
        }
        let task = cx
            .background_executor()
            .spawn(async { tm_collector::wsl::probe_wsl_state(&tm_collector::wsl::RealHost).id() });
        cx.spawn(async move |this, cx| {
            let state = task.await;
            let _ = this.update(cx, |this, cx| {
                this.settings_panel.collection.wsl_probe = Some(state);
                cx.notify();
            });
        })
        .detach();
    }

    /// `#wslPanel`
    pub(super) fn render_wsl_panel(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (state, detected, with_data) = self.wsl_status()?;
        let tone = match state {
            "active" => Tone::Ok,
            "no-data" | "not-running" => Tone::Neutral,
            _ => Tone::Muted,
        };
        let key = match state {
            "active" => "active",
            "no-data" => "noData",
            "not-running" => "notRunning",
            "not-installed" => "notInstalled",
            _ => "disabled",
        };
        let mut panel = div().mt(px(6.)).flex().flex_col().gap(px(4.)).child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .child(
                    div()
                        .text_size(theme::ts(11.))
                        .text_color(theme::muted())
                        .child(t("settings.collection.wslPanel.title")),
                )
                .child(status_chip(t(&format!("settings.collection.wslPanel.{key}")), tone)),
        );
        for id in &detected {
            let has = with_data.contains(id);
            let label = tm_core::catalog::client(id).map(|v| v.label.to_string()).unwrap_or_else(|| id.clone());
            panel = panel.child(
                div()
                    .pl(px(10.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .child(div().text_size(theme::ts(11.)).child(label))
                    .child(status_chip(
                        t(if has {
                            "settings.collection.wslPanel.hasData"
                        } else {
                            "settings.collection.wslPanel.noDataTag"
                        }),
                        if has { Tone::Ok } else { Tone::Neutral },
                    )),
            );
        }
        if should_show_sqlite_help(state, &detected, &with_data) {
            panel = panel.child(
                div()
                    .ml(px(10.))
                    .mt(px(2.))
                    .text_size(theme::ts(10.))
                    .line_height(relative(1.45))
                    .text_color(theme::muted())
                    .child(t("settings.collection.wslPanel.sqliteHelp"))
                    .child(
                        div()
                            .id("wsl-sqlite-guide")
                            .test_support()
                            .text_color(theme::accent())
                            .cursor_pointer()
                            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.open_url(WSL_SQLITE_GUIDE_URL)))
                            .child(t("settings.collection.wslPanel.setupGuide")),
                    ),
            );
        }
        Some(panel)
    }

    // -------------------------------------------------------------- panel

    /// `clientHealthPanel`: the groups, then one action row per edition.
    pub(super) fn render_health_panel(&self, row: &'static str, cx: &mut Context<Self>) -> Div {
        let detail = self.client_detail(row);
        let notes_for = |group: &str| detail.notes.iter().filter(|n| n.group == group).cloned().collect::<Vec<_>>();
        let mut groups = div().flex().flex_col().min_w_0();
        groups = groups.child(health_group(
            t("settings.tools.health.source"),
            false,
            self.render_source_body(row, &detail, notes_for("source"), cx),
        ));
        if row == "antigravity" {
            let acp: Vec<Source> = self
                .local_sources(row)
                .unwrap_or_default()
                .into_iter()
                .filter(|s| s.id == ACP && !s.dir.is_empty())
                .collect();
            if !acp.is_empty() {
                groups = groups.child(health_group(
                    t("settings.tools.health.autoDiscovery"),
                    true,
                    self.render_acp(acp, cx),
                ));
            }
        }
        groups = groups.child(health_group(
            t("settings.tools.health.sync"),
            true,
            self.render_collection_body(row, &detail, notes_for("collection"), cx),
        ));
        groups = groups.child(health_group(
            t("settings.tools.health.usage"),
            true,
            render_usage_body(&detail, notes_for("data")),
        ));
        let mut inner = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .px(px(8.))
            .pt(px(7.))
            .pb(px(6.))
            .rounded(px(6.))
            .bg(alpha(theme::line_rgb(), 0.05))
            .child(groups);
        for id in panel_ids(row) {
            let edition = if row == "qoder" { self.edition_detail(id) } else { detail.clone() };
            inner = inner.children(self.render_health_actions(id, row == "qoder", &edition, cx));
        }
        div().mt(px(2.)).mb(px(4.)).ml(px(18.)).child(inner)
    }

    /// The Source group body: summary, Add path, error, one chip per path.
    fn render_source_body(&self, row: &'static str, detail: &Detail, notes: Vec<Note>, cx: &mut Context<Self>) -> Div {
        let summary = t_with(
            &format!("settings.tools.health.source.{}", detail.source_state),
            &[("detected", &detail.detected.to_string()), ("checked", &detail.checked.to_string())],
        );
        let can_add = tm_collector::scan_paths::CUSTOM_SCAN_CLIENT_IDS.contains(&row);
        let add_label = if row == "qoder" {
            format!("{} · {}", t("settings.tools.health.addCustomSource"), t("settings.tools.qoder.global"))
        } else {
            t("settings.tools.health.addCustomSource").to_string()
        };
        let add = can_add.then(|| {
            div()
                .id(SharedString::from(format!("tool-health-add-source-{row}")))
                .test_support()
                .h(px(18.))
                .pl(px(4.))
                .pr(px(5.))
                .flex()
                .flex_none()
                .items_center()
                .gap(px(2.))
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.18))
                .rounded(px(5.))
                .text_size(theme::ts(9.))
                .text_color(theme::muted())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()).bg(alpha(theme::line_rgb(), 0.1)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.add_custom_scan_path(row, cx)))
                .child("+")
                .child(add_label)
        });
        let error = self
            .settings_panel
            .custom_path_errors
            .get(row)
            .map(|key| div().text_size(theme::ts(9.)).text_color(theme::orange()).child(t(key)));
        let mut chips = div().flex().flex_col().gap(px(3.)).min_w_0();
        for check in &detail.checks {
            let paths = if check.paths.is_empty() {
                vec![PathInfo { dir: String::new(), exists: check.exists, pending: false, custom: false }]
            } else {
                check.paths.clone()
            };
            for path in paths {
                let label = if path.dir.is_empty() { check.id.clone() } else { friendly(&path.dir) };
                let chip = div()
                    .min_w_0()
                    .px(px(4.))
                    .py(px(1.))
                    .border_1()
                    .rounded(px(4.))
                    .text_size(theme::ts(9.))
                    .line_height(relative(1.3))
                    .map(|el| {
                        if path.exists {
                            el.border_color(Rgba { a: 0.28, ..theme::success() }).text_color(theme::success())
                        } else {
                            el.border_color(alpha(theme::line_rgb(), 0.14)).text_color(theme::muted()).opacity(0.72)
                        }
                    })
                    .child(label);
                let remove = path.custom.then(|| {
                    let dir = path.dir.clone();
                    div()
                        .id(SharedString::from(format!("tool-health-remove-source-{row}-{}", path.dir)))
                        .size(px(16.))
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .rounded(px(4.))
                        .text_size(theme::ts(10.))
                        .text_color(theme::muted())
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::text()).bg(alpha(theme::line_rgb(), 0.1)))
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_custom_scan_path(row, &dir, cx)),
                        )
                        .child("×")
                });
                chips = chips.child(div().flex().items_center().gap(px(2.)).min_w_0().child(chip).children(remove));
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(px(3.))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(div().text_color(theme::text()).child(summary))
                    .children(add),
            )
            .children(error)
            .when(!detail.checks.is_empty(), |el| el.child(chips))
            .children(note_lines(notes))
    }

    /// `antigravityAcpSourceGroup`: a disclosure of the auto-discovered roots.
    fn render_acp(&self, sources: Vec<Source>, cx: &mut Context<Self>) -> Div {
        let open = self.settings_panel.collection.acp_open;
        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .id("tool-health-acp-toggle")
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .cursor_pointer()
                    .text_color(theme::text())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.settings_panel.collection.acp_open = !this.settings_panel.collection.acp_open;
                        cx.notify();
                    }))
                    .child("Antigravity ACP")
                    .child(
                        svg()
                            .path(ui_icon("actions", "chevron-down"))
                            .size(px(8.))
                            .text_color(theme::muted())
                            .when(!open, |s| s.with_transformation(Transformation::rotate(percentage(0.75)))),
                    ),
            )
            .when(open, |el| {
                el.children(sources.into_iter().map(|s| {
                    div()
                        .px(px(4.))
                        .py(px(1.))
                        .border_1()
                        .rounded(px(4.))
                        .text_size(theme::ts(9.))
                        .map(|el| {
                            if s.exists {
                                el.border_color(Rgba { a: 0.28, ..theme::success() }).text_color(theme::success())
                            } else {
                                el.border_color(alpha(theme::line_rgb(), 0.14)).text_color(theme::muted()).opacity(0.72)
                            }
                        })
                        .child(friendly(&s.dir))
                }))
            })
    }

    /// The Collection group body: the state (or Qoder's controls), Codex
    /// Dots, last attempt / success.
    fn render_collection_body(
        &self,
        row: &'static str,
        detail: &Detail,
        notes: Vec<Note>,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut body = div().flex().flex_col().gap(px(3.)).min_w_0();
        let mut stamps: Vec<(String, String)> = Vec::new();
        match &detail.collection {
            CollectionGroup::Single(c) => {
                body = body.child(
                    div().text_color(theme::text()).child(t(&format!("settings.tools.health.sync.{}", c.state))),
                );
                stamps.push((c.last_attempt.clone(), c.last_success.clone()));
            }
            CollectionGroup::Editions(editions) => body = body.child(self.render_qoder_controls(editions, cx)),
        }
        if row == "codex" {
            body = body.child(self.render_codex_dots(cx));
        }
        for (attempt, success) in stamps {
            if !attempt.is_empty() {
                body = body.child(meta(t_with("settings.tools.health.lastAttempt", &[("time", &ago(&attempt))])));
            }
            if !success.is_empty() {
                body = body.child(meta(t_with("settings.tools.health.lastSuccess", &[("time", &ago(&success))])));
            }
        }
        body.children(note_lines(notes))
    }

    /// `.codex-dots-settings`: `codexDotsEnabled`, `codexDotsVisible`, note.
    fn render_codex_dots(&self, cx: &mut Context<Self>) -> Div {
        let enabled = self.settings.codex_dots_enabled;
        let visible = self.settings.collection.codex_dots_visible;
        div()
            .mt(px(6.))
            .flex()
            .flex_col()
            .gap(px(2.))
            .child(mini_toggle_row("codex-dots-enabled", t("settings.tools.codexDots"), enabled).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    this.settings.codex_dots_enabled = !this.settings.codex_dots_enabled;
                    this.save_settings();
                    this.restart_collector(cx);
                    cx.notify();
                },
            )))
            .child(mini_toggle_row("codex-dots-visible", t("settings.tools.codexDotsVisible"), visible).on_click(
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.settings.collection.codex_dots_visible = !this.settings.collection.codex_dots_visible;
                    this.save_settings();
                    this.restart_collector(cx);
                    cx.notify();
                }),
            ))
            .child(meta(t("settings.tools.codexDotsNote")).mt(px(3.)))
    }

    /// `qoderCollectionSettings.create`
    fn render_qoder_controls(&self, editions: &[(&'static str, Collection)], cx: &mut Context<Self>) -> Div {
        let tracked: Vec<&str> = editions.iter().map(|(id, _)| *id).filter(|id| self.client_tracked(id)).collect();
        let mut states: Vec<&str> = Vec::new();
        for (id, c) in editions {
            if tracked.contains(id) && !states.contains(&c.state.as_str()) {
                states.push(&c.state);
            }
        }
        let known = super::known_clients();
        let hidden = client_prefs::normalize_selected(&self.settings.hidden_clients, &known);
        let pinned = client_prefs::normalize_selected(&self.settings.pinned_clients, &known);
        let mut body = div().flex().flex_col().gap(px(3.));
        if states.len() <= 1 {
            body =
                body.child(div().text_color(theme::text()).child(t(&format!(
                    "settings.tools.health.sync.{}",
                    states.first().copied().unwrap_or("notTracked")
                ))));
        }
        for (id, collection) in editions {
            let id: &'static str = id;
            let name: SharedString = if id == "qoder" { t("settings.tools.qoder.global") } else { "CN".into() };
            let on = tracked.contains(&id);
            let label: SharedString = if states.len() > 1 && on {
                format!("{name} · {}", t(&format!("settings.tools.health.sync.{}", collection.state))).into()
            } else {
                name
            };
            let is_hidden = hidden.iter().any(|h| h == id);
            let is_pinned = pinned.iter().any(|p| p == id);
            let line = div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div().flex_1().min_w_0().child(
                        mini_toggle_row(SharedString::from(format!("tool-track-enabled-{id}")), label, on).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.set_client_tracked(id, !on, cx)),
                        ),
                    ),
                )
                .child(
                    small_action(
                        format!("qoder-edition-visibility-{id}"),
                        ui_icon("actions", if is_hidden { "eye-off" } else { "eye" }),
                        false,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.settings.hidden_clients =
                            client_prefs::toggle_hidden(&this.settings.hidden_clients, &super::known_clients(), id);
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(small_action(format!("qoder-edition-pin-{id}"), ui_icon("actions", "pin"), is_pinned).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.settings.pinned_clients =
                            client_prefs::toggle_pinned(&this.settings.pinned_clients, &super::known_clients(), id);
                        this.settings.client_display_order.clear();
                        this.save_settings();
                        cx.notify();
                    }),
                ));
            let mut edition = div().flex().flex_col().gap(px(1.)).child(line);
            if !collection.last_attempt.is_empty() {
                edition = edition.child(meta(t_with(
                    "settings.tools.health.lastAttempt",
                    &[("time", &ago(&collection.last_attempt))],
                )));
            }
            if !collection.last_success.is_empty() {
                edition = edition.child(meta(t_with(
                    "settings.tools.health.lastSuccess",
                    &[("time", &ago(&collection.last_success))],
                )));
            }
            body = body.child(edition);
        }
        let separate = self.settings.separate_qoder_clients;
        body.child(mini_toggle_row("qoder-separate-display", t("settings.tools.qoder.separate"), separate).on_click(
            cx.listener(|this, _: &ClickEvent, _, cx| {
                this.settings.separate_qoder_clients = !this.settings.separate_qoder_clients;
                this.save_settings();
                cx.notify();
            }),
        ))
        .child(
            div()
                .text_size(theme::ts(10.))
                .line_height(relative(1.45))
                .text_color(theme::muted())
                .child(t("settings.tools.qoder.displayOnly")),
        )
    }

    /// `clientHealthActions`: re-scan (or repair), feedback, reveal.
    fn render_health_actions(
        &self,
        id: &'static str,
        qoder: bool,
        detail: &Detail,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let suffix = if qoder {
            format!(" · {}", if id == "qoder" { t("settings.tools.qoder.global") } else { "CN".into() })
        } else {
            String::new()
        };
        let lock_blocked = id == "antigravity" && detail.notes.iter().any(|n| n.code == "sync-lock-present");
        let rescan = self.settings_panel.collection.rescans.get(id).cloned().unwrap_or_default();
        let mut actions = div().flex().flex_wrap().gap(px(4.)).mt(px(1.));
        let mut any = false;
        if self.client_tracked(id) {
            any = true;
            if lock_blocked {
                let label = t(if rescan.pending {
                    "settings.tools.health.repairing"
                } else {
                    "settings.tools.health.repairAndRescan"
                });
                actions = actions.child(
                    action_button(format!("tool-health-repair-{id}"), format!("{label}{suffix}"), rescan.pending, true)
                        .when(!rescan.pending, |el| {
                            el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.repair_sync_lock(id, window, cx)
                            }))
                        }),
                );
            } else {
                actions = actions.child(
                    action_button(
                        format!("tool-health-rescan-{id}"),
                        format!("{}{suffix}", t("settings.tools.health.rescan")),
                        rescan.pending,
                        false,
                    )
                    .when(!rescan.pending, |el| {
                        el.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.begin_rescan(id, None, cx)))
                    }),
                );
            }
            if !rescan.feedback.is_empty() {
                let key = if rescan.feedback == "rescan-failed" {
                    "settings.tools.health.rescanFailed".to_string()
                } else {
                    format!("settings.tools.health.repairFeedback.{}", rescan.feedback)
                };
                actions = actions
                    .child(div().self_center().text_size(theme::ts(9.)).text_color(theme::orange()).child(t(&key)));
            }
        }
        if lock_blocked {
            any = true;
            actions = actions.child(
                action_button(
                    format!("tool-health-reveal-lock-{id}"),
                    format!("{}{suffix}", t("settings.tools.health.revealSyncLock")),
                    false,
                    false,
                )
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    let lock = tm_collector::selfsync::antigravity_sync_lock_path();
                    if lock.exists() {
                        cx.reveal_path(&lock);
                    }
                })),
            );
        } else if self.local_sources(id).is_some_and(|s| s.iter().any(|s| !s.dir.is_empty() && s.exists)) {
            any = true;
            actions = actions.child(
                action_button(
                    format!("tool-health-reveal-{id}"),
                    format!("{}{suffix}", t("settings.tools.health.reveal")),
                    false,
                    false,
                )
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.reveal_client_source(id, cx))),
            );
        }
        any.then_some(actions)
    }
}

/// `.tool-health-group`: a 58px title column and the body.
fn health_group(title: SharedString, divided: bool, body: Div) -> Div {
    div()
        .flex()
        .gap(px(8.))
        .min_w_0()
        .py(px(5.))
        .text_size(theme::ts(10.))
        .line_height(relative(1.35))
        .when(divided, |el| el.border_t_1().border_color(theme::row_divider()))
        .child(
            div()
                .min_w(px(58.))
                .whitespace_nowrap()
                .flex_none()
                .text_color(theme::muted())
                .font_weight(FontWeight::MEDIUM)
                .child(title),
        )
        .child(body.flex_1())
}

/// The Usage group body: three period cells, last activity, notes.
fn render_usage_body(detail: &Detail, notes: Vec<Note>) -> Div {
    let cells = detail.periods.iter().enumerate().map(|(i, (period, tokens, cost))| {
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .gap(px(1.))
            .when(i > 0, |el| el.items_end())
            .child(
                div()
                    .text_size(theme::ts(9.))
                    .text_color(theme::muted())
                    .child(t(&format!("trayComposer.period.{period}"))),
            )
            .child(
                div()
                    .text_size(theme::ts(12.))
                    .text_color(theme::text())
                    .font_features(crate::ui::tabular_nums())
                    .child(tm_core::compact::format(*tokens as f64)),
            )
            .when(*cost > 0.0, |el| {
                el.child(div().text_size(theme::ts(9.)).text_color(theme::muted()).child(tm_core::format::usd(*cost)))
            })
    });
    let activity = (!detail.last_activity_day.is_empty()).then(|| {
        meta(t_with(
            "settings.tools.health.lastActivityValue",
            &[("relative", &relative_day(&detail.last_activity_day)), ("day", &detail.last_activity_day)],
        ))
    });
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .min_w_0()
        .child(div().flex().children(cells))
        .children(activity)
        .children(note_lines(notes))
}

/// `.tool-health-note-line`
fn note_lines(notes: Vec<Note>) -> Vec<Div> {
    notes
        .into_iter()
        .map(|n| {
            let prefix = match n.client {
                Some("qoder") => format!("{}: ", t("settings.tools.qoder.global")),
                Some(_) => "CN: ".into(),
                None => String::new(),
            };
            div()
                .text_size(theme::ts(10.))
                .line_height(relative(1.4))
                .text_color(match n.tone {
                    Tone::Neutral => theme::text(),
                    tone => tone.color(),
                })
                .when(n.tone == Tone::Neutral, |el| el.opacity(0.86))
                .child(format!("{prefix}{}", t(&format!("settings.tools.health.code.{}", n.code))))
        })
        .collect()
}

/// `.tool-health-group-meta`
fn meta(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::ts(9.))
        .text_color(theme::muted())
        .font_features(crate::ui::tabular_nums())
        .child(text.into())
}

/// `.tool-status-tag` chip (the WSL panel keeps the chrome).
pub fn status_chip(text: SharedString, tone: Tone) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .border_1()
        .rounded(px(5.))
        .text_size(theme::ts(9.))
        .line_height(relative(1.2))
        .text_color(tone.color())
        .border_color(match tone {
            Tone::Ok => Rgba { a: 0.28, ..theme::success() },
            Tone::Warn => Rgba { a: 0.42, ..theme::orange() },
            Tone::Setup => Rgba { a: 0.32, ..theme::orange() },
            Tone::Neutral => alpha(theme::line_rgb(), 0.2),
            Tone::Muted => alpha(theme::line_rgb(), 0.13),
        })
        .when(tone == Tone::Muted, |el| el.opacity(0.72))
        .child(text)
}

/// `.checkbox-label.codex-dots-setting`: label and a 28 × 16 switch.
fn mini_toggle_row(
    id: impl Into<SharedString>,
    label: SharedString,
    on: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(ElementId::Name(id.into()))
        .test_support()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .min_h(px(24.))
        .cursor_pointer()
        .text_color(theme::text())
        .child(div().min_w_0().child(label))
        .child(
            div()
                .relative()
                .flex_none()
                .w(px(28.))
                .h(px(16.))
                .rounded_full()
                .border_1()
                .map(|el| {
                    if on {
                        el.border_color(alpha(theme::accent_rgb(), 0.5)).bg(alpha(theme::accent_rgb(), 0.88))
                    } else {
                        el.border_color(alpha(theme::line_rgb(), 0.16)).bg(alpha(theme::sunken_rgb(), 0.55))
                    }
                })
                .child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(px(if on { 14. } else { 2. }))
                        .size(px(10.))
                        .rounded_full()
                        .bg(if on { rgb(theme::panel_rgb()) } else { theme::muted() }),
                ),
        )
}

/// `.tool-visibility-button` / `.tool-pin-button` inside Qoder's controls.
fn small_action(id: String, icon: SharedString, set: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(SharedString::from(id))
        .test_support()
        .size(px(22.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .rounded(px(6.))
        .cursor_pointer()
        .map(|el| {
            if set {
                el.border_color(alpha(theme::accent_rgb(), 0.28)).bg(alpha(theme::accent_rgb(), 0.06))
            } else {
                el.border_color(transparent_black())
            }
        })
        .hover(|s| s.border_color(theme::line_strong()))
        .child(svg().path(icon).size(px(13.)).text_color(if set { theme::accent() } else { theme::muted() }))
}

/// `.tool-health-action`
fn action_button(
    id: String,
    label: String,
    disabled: bool,
    repair: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    let orange = theme::orange();
    div()
        .id(SharedString::from(id))
        .test_support()
        .px(px(7.))
        .py(px(2.))
        .border_1()
        .rounded(px(5.))
        .text_size(theme::ts(9.))
        .line_height(relative(1.4))
        .map(|el| {
            if repair {
                el.border_color(Rgba { a: 0.48, ..orange }).text_color(orange)
            } else {
                el.border_color(alpha(theme::line_rgb(), 0.16)).text_color(theme::muted())
            }
        })
        .map(|el| {
            if disabled {
                el.opacity(0.55)
            } else {
                el.cursor_pointer()
                    .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.42)).text_color(theme::text()))
            }
        })
        .child(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    const USAGE: [(&str, u64, f64); 3] = [("today", 1, 0.0), ("month", 2, 0.5), ("allTime", 3, 1.0)];

    #[::core::prelude::v1::test]
    fn entry_groups_and_notes_follow_upstream() {
        let entry = json!({
            "source": { "state": "missing", "detectedCount": 1, "checkedCount": 3,
                "checks": [{ "id": "a", "exists": false }, { "id": ACP, "exists": true }, { "id": "b", "exists": false }] },
            "collection": { "state": "failed", "lastAttemptAt": "2026-01-01T00:00:00.000Z" },
            "data": { "liveTokens": 0, "lastActivityDay": "2026-01-01" },
            "diagnostics": [{ "code": "source-missing" }, { "code": "sync-failed" }, { "code": "other" }],
            "overall": "attention"
        });
        let sources = vec![
            Source { id: "a".into(), dir: "/x/a".into(), exists: true, ..Source::default() },
            Source { id: "c".into(), dir: "/x/c".into(), exists: true, custom: true, ..Source::default() },
        ];
        let d = detail_from_entry(&entry, USAGE, &sources);
        assert_eq!((d.detected, d.checked, d.source_state.as_str()), (0, 2, "missing"));
        assert_eq!(d.checks.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert!(!d.checks[0].exists, "canonical state wins over the local path");
        assert!(d.checks[2].exists && d.checks[2].paths[0].custom);
        assert_eq!(d.notes.len(), 2);
        assert_eq!(d.notes[1].tone, Tone::Warn);
        let quiet = detail_from_entry(
            &json!({ "overall": "unavailable", "diagnostics": [{ "code": "source-missing" }] }),
            USAGE,
            &[],
        );
        assert!(quiet.notes.is_empty());
    }

    #[::core::prelude::v1::test]
    fn placeholder_and_qoder_merge() {
        let sources = vec![
            Source { id: "q".into(), dir: "/q1".into(), exists: false, ..Source::default() },
            Source { id: "q".into(), dir: "/q2".into(), exists: true, ..Source::default() },
        ];
        let p = placeholder_detail(USAGE, &sources, "notTracked");
        assert_eq!((p.detected, p.checked, p.source_state.as_str()), (1, 1, "detected"));
        assert_eq!(p.checks[0].paths.len(), 2);
        assert_eq!(
            p.collection,
            CollectionGroup::Single(Collection { state: "notTracked".into(), ..Collection::default() })
        );
        let empty = placeholder_detail(USAGE, &[], "waiting");
        let merged = qoder_detail(vec![("qoder", p), ("qodercn", empty)]);
        assert_eq!(merged.periods[2].1, 6);
        assert!(matches!(merged.collection, CollectionGroup::Editions(ref e) if e.len() == 2));
        assert_eq!(merged.source_state, "detected");
    }

    #[::core::prelude::v1::test]
    fn health_counts_partition_tracked_tools() {
        let health = json!({ "clients": {
            "claude": { "overall": "healthy" }, "codex": { "overall": "waiting" },
            "gemini": { "overall": "attention" }, "qwen": { "overall": "unavailable" },
            "kimi": { "overall": "unknown" }
        }});
        let ids = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            health_counts_for_tracked(Some(&health), &ids(&["Claude", "codex", "gemini", "qwen"])),
            Some((1, 2, 1))
        );
        assert_eq!(health_counts_for_tracked(Some(&health), &ids(&["claude", "kimi"])), None);
        assert_eq!(health_counts_for_tracked(Some(&health), &ids(&["claude", "missing"])), None);
        assert_eq!(health_counts_for_tracked(None, &ids(&["claude"])), None);
        assert_eq!(health_counts_for_tracked(Some(&health), &[]), Some((0, 0, 0)));
    }

    #[::core::prelude::v1::test]
    fn sqlite_help_and_paths() {
        assert!(should_show_sqlite_help("no-data", &["hermes".into()], &[]));
        assert!(!should_show_sqlite_help("active", &["hermes".into()], &["Hermes".into()]));
        assert!(!should_show_sqlite_help("not-running", &["hermes".into()], &[]));
        assert_eq!(panel_ids("qoder"), ["qoder", "qodercn"]);
    }

    #[::core::prelude::v1::test]
    fn client_sources_hide_missing_optional_roots() {
        let home = std::env::temp_dir().join(format!("tm-health-panel-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("extra")).unwrap();
        let env = HealthEnv {
            home: home.clone(),
            vars: BTreeMap::new(),
            platform: tm_collector::tokscale_config::Platform::host(),
            cwd: home.clone(),
        };
        let custom = vec![("claude".to_string(), vec![home.join("extra").to_string_lossy().into_owned()])];
        let all = diagnostic_roots("claude", &env, &custom);
        let visible = client_sources("claude", &env, &custom);
        assert!(visible.len() <= all.len());
        assert!(visible.iter().all(|s| !(s.optional && !s.exists)));
        assert!(visible.iter().any(|s| s.custom && s.exists));
        let _ = std::fs::remove_dir_all(&home);
    }
}
