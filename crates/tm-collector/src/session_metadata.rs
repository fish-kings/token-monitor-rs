//! Session metadata fold (`src/shared/sessionMetadata.js`
//! `applySessionMetadata` / `sessionMetadataMap` / `applyT3SessionParents`)
//! with every provider resolver of `SESSION_METADATA_RESOLVERS`:
//! Antigravity, CatPaw, Claude (transcript + Desktop / Cowork sidebar
//! titles), CodeBuddy (CLI + VS Code extension store), Codex, Cursor, Devin,
//! Droid, DSH, Grok, Kimi, OpenCode, WorkBuddy and ZCode, plus T3 Code
//! titles and parent threads ([`t3`]). An OMP subagent is titled by its task.
//!
//! Every collected session is decorated with what its own records say beyond
//! the accounting row: title, project path, activity bounds, latest model
//! ([`latest_model`], which upstream has for Claude, Codex and Grok only),
//! reasoning effort (Claude / Codex), session kind (Codex guardian reviews),
//! Codex native id, parent links, and for the providers the live readers do
//! not cover the turn boundary and context pair. The scan's own parent links
//! come from Tokscale's `sessions` list (`tm_core::usage`). A Claude session
//! also gets the number of subagents inside it ([`subagents`]).
//!
//! Runs as a [`CollectorHook`] before publication (and before the project
//! root and archive hooks), so project paths resolve to identities and the
//! archive captures `latestModel` / `reasoningEffort`. Reads are read-only
//! and cached per file / database fingerprint; a session is re-resolved when
//! its last use moved, while it is recent (turn state can change without new
//! usage), or on a full tick for earlier misses.

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tm_core::UsageSummary;
use tm_core::session_live::normalize_reasoning_effort;
use tm_core::sessions::is_reasoning_effort_client;
use tm_core::usage::{Period, normalize_latest_model};

use crate::runtime::{CollectorHook, TickInfo, TickKind};
use crate::session_activity::{
    Roots, claude_session_files, claude_subagent_files, claude_subagent_parent, codex_native_id, codex_session_file,
    is_safe_session_id, read_claude_session_state, read_codex_session_state,
};

pub mod antigravity;
pub mod buddy;
pub mod common;
pub mod cursor_chats;
pub mod dsh;
pub mod latest_model;
pub mod opencode;
pub mod providers;
pub mod reasonix;
pub(crate) mod subagents;
pub mod t3;

use common::{CONTEXT_READ_WINDOW_MS, should_read_context};

/// `TITLE_MAX_CODE_POINTS` (Codex).
const TITLE_MAX_CODE_POINTS: usize = 96;
/// `QUERY_CHUNK_SIZE`
const QUERY_CHUNK_SIZE: usize = 400;

/// What one resolver said about a session (`metadata.get(key)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedMeta {
    pub title: String,
    /// `titleOnly`: a catalog title, not evidence about activity.
    pub title_only: bool,
    /// `catalogOnly` (Antigravity): only title, turn and a missing project.
    pub catalog_only: bool,
    /// The model of the last reply, spelled as in the tool's record.
    /// `Some(None)`: the record explicitly carries no latest model.
    pub latest_model: Option<Option<String>>,
    pub reasoning_effort: Option<Option<String>>,
    pub session_kind: String,
    pub native_session_id: String,
    pub parent_session_id: String,
    /// A workspace path (resolved to a project identity downstream).
    pub project_path: String,
    pub started_ms: Option<i64>,
    pub last_used_ms: Option<i64>,
    /// `turnEnded` in three states (`None` = no evidence).
    pub turn_ended: Option<bool>,
    /// The context pair; `Some((0, 0))` clears an earlier reading.
    pub context: Option<(u64, u64)>,
    /// `catalogTitle`: `Some(None)` is an explicit "the catalog has none".
    pub catalog_title: Option<Option<String>>,
    /// `catalogTitleSource` (`{ native, t3 }`).
    pub catalog_source_native: Option<PathBuf>,
    pub catalog_source_t3: Option<String>,
    /// `catalogProjectResolved`
    pub catalog_project_resolved: bool,
    /// `t3ThreadRevoked`: T3 no longer owns the conversation.
    pub t3_thread_revoked: bool,
}

/// What a resolver reads beside the ids.
pub struct Ctx<'a> {
    pub roots: &'a Roots,
    pub home: &'a Path,
    pub now_ms: i64,
    /// Every session's latest use by key (`periods`), for recency gates.
    pub last_used: &'a HashMap<String, i64>,
    /// The previous resolution of each session (`context.metadata`).
    pub previous: &'a HashMap<String, ResolvedMeta>,
}

impl Ctx<'_> {
    /// Whether any period's row for `client:id` is recent enough to read
    /// its context (`shouldReadSessionContext` over `context.periods`).
    pub fn live(&self, client: &str, id: &str) -> bool {
        self.last_used.get(&format!("{client}:{id}")).is_some_and(|ms| should_read_context(*ms, self.now_ms))
    }
}

/// One due session: `(key, session id, last use)`.
pub type Due = (String, String, i64);

#[derive(Debug, Clone)]
struct Cached {
    last_used_ms: i64,
    meta: Option<ResolvedMeta>,
    /// Whether a resolver answered; `meta` may hold just the latest model.
    answered: bool,
    /// Whether the last reply was looked up for its model.
    model_read: bool,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Cached>,
    claude_files: HashMap<String, PathBuf>,
    omp_files: HashMap<String, PathBuf>,
    subagents: subagents::Known,
    /// Where [`latest_model`] found a session's records, by session key.
    reply_files: HashMap<String, PathBuf>,
}

/// The collector hook that folds session metadata into every period.
pub struct SessionMetadataHook {
    roots: Option<Roots>,
    home: Option<PathBuf>,
    state: Mutex<State>,
}

impl Default for SessionMetadataHook {
    fn default() -> Self {
        Self::new(Roots::from_env())
    }
}

impl SessionMetadataHook {
    pub fn new(roots: Option<Roots>) -> Self {
        Self { roots, home: common::home_dir(), state: Mutex::new(State::default()) }
    }

    /// A hook reading a specific home (tests, WSL distros).
    pub fn with_home(roots: Option<Roots>, home: PathBuf) -> Self {
        Self { roots, home: Some(home), state: Mutex::new(State::default()) }
    }

    /// `applySessionMetadata` over the summary's periods and ranges, then
    /// `applyT3SessionParents`.
    pub fn apply(&self, summary: &mut UsageSummary, now_ms: i64, retry_misses: bool) {
        let (Some(roots), Some(home)) = (&self.roots, &self.home) else { return };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let refs = session_refs(summary);
        let last_used: HashMap<String, i64> = refs.iter().map(|(k, (_, _, last))| (k.clone(), *last)).collect();
        let previous: HashMap<String, ResolvedMeta> =
            state.cache.iter().filter_map(|(k, c)| c.meta.clone().map(|m| (k.clone(), m))).collect();
        let ctx = Ctx { roots, home, now_ms, last_used: &last_used, previous: &previous };
        let undecided = latest_model::undecided(summary);
        let mut due: BTreeMap<String, Vec<Due>> = BTreeMap::new();
        for (key, (client, id, last)) in &refs {
            let recent = *last > 0 && now_ms - *last <= CONTEXT_READ_WINDOW_MS;
            let fresh = match state.cache.get(key) {
                Some(c) => {
                    let named = c.meta.as_ref().is_some_and(|m| m.latest_model.is_some());
                    let model = !undecided.contains(key) || (c.model_read && (named || !retry_misses));
                    c.last_used_ms == *last && !recent && (c.answered || !retry_misses) && model
                }
                None => false,
            };
            if !fresh && is_safe_session_id(id) {
                due.entry(client.clone()).or_default().push((key.clone(), id.clone(), *last));
            }
        }
        for (client, sessions) in due {
            let mut resolved = match client.as_str() {
                "claude" => resolve_claude(&ctx, &mut state.claude_files, &sessions),
                "codex" => resolve_codex(&ctx, &sessions),
                "antigravity" => antigravity::resolve(&ctx, &sessions),
                "catpaw" => providers::resolve_catpaw(&ctx, &sessions),
                "codebuddy" => buddy::resolve_codebuddy(&ctx, &sessions),
                "workbuddy" => buddy::resolve_workbuddy(&ctx, &sessions),
                "cursor" => providers::resolve_cursor(&ctx, &sessions),
                "devin" => providers::resolve_devin(&ctx, &sessions),
                "droid" => providers::resolve_droid(&ctx, &sessions),
                "dsh" => dsh::resolve(&ctx, &sessions),
                "grok" => {
                    // Cursor merged into Grok: former Cursor sessions keep
                    // their Cursor sidebar titles.
                    let mut found = providers::resolve_grok(&ctx, &sessions);
                    let rest: Vec<Due> = sessions.iter().filter(|(k, _, _)| !found.contains_key(k)).cloned().collect();
                    if !rest.is_empty() {
                        found.extend(providers::resolve_cursor(&ctx, &rest));
                    }
                    found
                }
                "kimi" => providers::resolve_kimi(&ctx, &sessions),
                "omp" => resolve_omp(&ctx, &mut state.omp_files, &sessions),
                "opencode" => opencode::resolve(&ctx, &sessions),
                "zcode" => providers::resolve_zcode(&ctx, &sessions),
                _ => HashMap::new(),
            };
            let unnamed: Vec<Due> = sessions
                .iter()
                .filter(|(key, _, _)| undecided.contains(key))
                .filter(|(key, _, _)| resolved.get(key).is_none_or(|m| m.latest_model.is_none()))
                .cloned()
                .collect();
            let mut models = latest_model::read(&ctx, &client, &unnamed, &mut state.reply_files);
            for (key, id, last) in sessions {
                // The id-timestamp fallback for sessions no resolver answered.
                let mut meta = resolved.remove(&key).or_else(|| {
                    timestamp_from_session_id(&id).map(|ms| ResolvedMeta {
                        started_ms: Some(ms),
                        last_used_ms: Some(ms),
                        ..Default::default()
                    })
                });
                let answered = meta.is_some();
                if let Some(model) = models.remove(&key) {
                    meta.get_or_insert_with(|| ResolvedMeta { title_only: true, ..Default::default() }).latest_model =
                        Some(Some(model));
                }
                let model_read = undecided.contains(&key);
                state.cache.insert(key, Cached { last_used_ms: last, meta, answered, model_read });
            }
        }
        let metadata: HashMap<&str, &ResolvedMeta> =
            state.cache.iter().filter_map(|(k, c)| c.meta.as_ref().map(|m| (k.as_str(), m))).collect();
        for period in [&mut summary.today, &mut summary.month, &mut summary.all_time] {
            apply_to_period(period, &metadata, false, now_ms);
        }
        // Past days take a session's identity, never its later turn state.
        for period in summary.ranges.values_mut() {
            apply_to_period(period, &metadata, true, now_ms);
        }
        drop(state);
        latest_model::infer(summary, &undecided);
        t3::apply_t3_session_parents(summary, roots);
    }
}

impl CollectorHook for SessionMetadataHook {
    fn after_scan(&self, tick: &TickInfo, summary: &mut UsageSummary) {
        let now = tick.collected_at.timestamp_millis();
        self.apply(summary, now, tick.kind == TickKind::Full);
    }

    fn preview(&self, summary: &mut UsageSummary) {
        self.apply(summary, chrono::Utc::now().timestamp_millis(), false);
    }

    /// The archive can add a row for a subagent, which then no longer counts
    /// as one inside its session.
    fn finish(&self, summary: &mut UsageSummary) {
        let Some(roots) = &self.roots else { return };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let State { claude_files, subagents, .. } = &mut *state;
        subagents.count(roots, claude_files, summary);
    }
}

/// `sessionRefsForPeriods`: every session once, with its latest use.
fn session_refs(summary: &UsageSummary) -> BTreeMap<String, (String, String, i64)> {
    let mut refs: BTreeMap<String, (String, String, i64)> = BTreeMap::new();
    let periods = [&summary.today, &summary.month, &summary.all_time].into_iter().chain(summary.ranges.values());
    for period in periods {
        for (key, s) in &period.sessions {
            if s.client.is_empty() || s.session_id.is_empty() || s.archived {
                continue;
            }
            let last = s.last_active_ms.or(s.first_active_ms).unwrap_or(0);
            let entry = refs.entry(key.clone()).or_insert_with(|| (s.client.clone(), s.session_id.clone(), last));
            entry.2 = entry.2.max(last);
        }
    }
    refs
}

/// `timestampFromSessionId`: a UTC ISO stamp, or a local `YYYY-MM-DDTHH-MM`
/// stamp inside the id.
pub fn timestamp_from_session_id(id: &str) -> Option<i64> {
    static ISO: std::sync::OnceLock<(regex::Regex, regex::Regex)> = std::sync::OnceLock::new();
    let (iso, local) = ISO.get_or_init(|| {
        (
            regex::Regex::new(r"\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z").expect("regex"),
            regex::Regex::new(r"(\d{4})-(\d{2})-(\d{2})T(\d{2})[:-](\d{2})(?:[:-](\d{2}))?").expect("regex"),
        )
    });
    if let Some(m) = iso.find(id) {
        return common::iso_ms(m.as_str());
    }
    let c = local.captures(id)?;
    let n = |i: usize| c.get(i).map_or(0, |m| m.as_str().parse::<u32>().unwrap_or(0));
    use chrono::TimeZone;
    chrono::Local.with_ymd_and_hms(n(1) as i32, n(2), n(3), n(4), n(5), n(6)).single().map(|d| d.timestamp_millis())
}

/// `lastJsonlTimestamp`: the newest record timestamp in the last 64 KiB,
/// else the file's mtime (cached by size + mtime).
pub fn last_jsonl_timestamp(path: &Path) -> Option<i64> {
    static CACHE: std::sync::OnceLock<Mutex<HashMap<PathBuf, (String, Option<i64>)>>> = std::sync::OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let key = format!("{}:{:?}", meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, v)) = cache.lock().ok()?.get(path)
        && *k == key
    {
        return *v;
    }
    let tail = read_tail(path, 64 * 1024);
    let mut value = None;
    for line in tail.lines().rev() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        let stamp = ["timestamp", "updatedAt", "updated_at", "createdAt", "created_at"]
            .iter()
            .find_map(|k| common::json_time_ms(v.get(*k)));
        if stamp.is_some() {
            value = stamp;
            break;
        }
    }
    let value = value.or_else(|| common::mtime_ms(path));
    if let Ok(mut c) = cache.lock() {
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(path.to_path_buf(), (key, value));
    }
    value
}

fn read_tail(path: &Path, bytes: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    if path.to_string_lossy().ends_with(".zst") {
        let Ok(file) = std::fs::File::open(path) else { return String::new() };
        let mut out = Vec::new();
        if let Ok(mut d) = zstd::stream::read::Decoder::new(file) {
            let _ = d.read_to_end(&mut out);
        }
        let start = out.len().saturating_sub(bytes as usize);
        return String::from_utf8_lossy(&out[start..]).into_owned();
    }
    let Ok(mut file) = std::fs::File::open(path) else { return String::new() };
    let size = file.metadata().map(|m| m.len()).unwrap_or(0);
    let start = size.saturating_sub(bytes);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    let _ = file.take(bytes).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

/// `projectPathFromJsonl`: the first `cwd` / project path in the first
/// 256 KiB (cached by size + mtime).
pub fn project_path_from_jsonl(path: &Path) -> String {
    use std::io::Read;
    static CACHE: std::sync::OnceLock<Mutex<HashMap<PathBuf, (String, String)>>> = std::sync::OnceLock::new();
    let Ok(meta) = std::fs::metadata(path) else { return String::new() };
    let key = format!("{}:{:?}", meta.len(), meta.modified().ok());
    let cache = CACHE.get_or_init(Default::default);
    if let Ok(c) = cache.lock()
        && let Some((k, v)) = c.get(path)
        && *k == key
    {
        return v.clone();
    }
    let mut buf = Vec::new();
    if path.to_string_lossy().ends_with(".zst") {
        if let Ok(file) = std::fs::File::open(path)
            && let Ok(d) = zstd::stream::read::Decoder::new(file)
        {
            let _ = d.take(256 * 1024).read_to_end(&mut buf);
        }
    } else if let Ok(file) = std::fs::File::open(path) {
        let _ = file.take(256 * 1024).read_to_end(&mut buf);
    }
    let text = String::from_utf8_lossy(&buf);
    let mut found = String::new();
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line.trim()) else { continue };
        let payload = v.get("payload").filter(|p| p.is_object()).unwrap_or(&v);
        if let Some(value) = ["cwd", "project_path", "projectPath", "workingDirectory", "working_directory"]
            .iter()
            .find_map(|k| payload.get(*k).and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty()))
        {
            found = value.to_string();
            break;
        }
    }
    if let Ok(mut c) = cache.lock() {
        if c.len() > 4096 {
            c.clear();
        }
        c.insert(path.to_path_buf(), (key, found.clone()));
    }
    found
}

/// `fileSessionMetadata`: bounds from the id and the transcript tail, the
/// project from the transcript's `cwd`.
pub fn file_session_metadata(id: &str, path: &Path) -> ResolvedMeta {
    let started = timestamp_from_session_id(id);
    ResolvedMeta {
        started_ms: started,
        last_used_ms: last_jsonl_timestamp(path).or(started),
        project_path: project_path_from_jsonl(path),
        ..Default::default()
    }
}

/// The per-session merge of `applySessionMetadata` (`identity_only` for the
/// past-day ranges: `PAST_DAY_IDENTITY_FIELDS`).
pub fn apply_to_period(period: &mut Period, metadata: &HashMap<&str, &ResolvedMeta>, identity_only: bool, now_ms: i64) {
    for (key, session) in period.sessions.iter_mut() {
        let meta = metadata.get(key.as_str());
        if !identity_only {
            latest_model::settle(session, meta.and_then(|m| m.latest_model.as_ref()?.as_deref()));
        }
        let Some(meta) = meta else { continue };
        if !meta.parent_session_id.is_empty()
            && meta.parent_session_id != session.session_id
            && session.meta.parent_session_id.is_empty()
        {
            session.meta.parent_session_id.clone_from(&meta.parent_session_id);
        }
        // An OMP task name only stands in for a title the scan did not give.
        if !meta.title.is_empty() && (session.client != "omp" || session.title.is_empty()) {
            session.title.clone_from(&meta.title);
        }
        if session.client == "codex" && !meta.native_session_id.is_empty() {
            session.meta.native_session_id.clone_from(&meta.native_session_id);
        }
        if identity_only {
            if !meta.session_kind.is_empty() {
                session.meta.session_kind.clone_from(&meta.session_kind);
            }
            if session.project_key.is_empty() && session.project_path.is_empty() && !meta.project_path.is_empty() {
                set_project(session, &meta.project_path);
            }
            continue;
        }
        if meta.title_only {
            continue;
        }
        if let Some(ms) = meta.last_used_ms
            && session.last_active_ms.is_none_or(|l| ms > l)
        {
            session.last_active_ms = Some(ms);
        }
        if let Some((tokens, window)) = meta.context {
            // A catalog context counts only while the session may be open.
            let last = session.last_active_ms.unwrap_or(0);
            let (tokens, window) =
                if !meta.catalog_only || should_read_context(last, now_ms) { (tokens, window) } else { (0, 0) };
            session.meta.context_tokens = tokens;
            session.meta.context_window = window;
        }
        if meta.t3_thread_revoked {
            session.meta.t3_thread_id.clear();
            if session.meta.t3_parent_link {
                session.meta.parent_session_id.clear();
                session.meta.parent_client.clear();
                session.meta.t3_parent_link = false;
            }
        }
        if meta.catalog_only {
            if meta.turn_ended.is_some() {
                session.meta.turn_ended = meta.turn_ended;
            }
            if session.project_key.is_empty() && session.project_path.is_empty() && !meta.project_path.is_empty() {
                set_project(session, &meta.project_path);
            }
            continue;
        }
        if let Some(ms) = meta.started_ms
            && session.first_active_ms.is_none_or(|f| ms < f)
        {
            session.first_active_ms = Some(ms);
        }
        // A scan-attributed project stays (`sessionsWithProject`).
        if session.project_key.is_empty() && session.project_path.is_empty() && !meta.project_path.is_empty() {
            set_project(session, &meta.project_path);
        }
        if !meta.session_kind.is_empty() {
            session.meta.session_kind.clone_from(&meta.session_kind);
        }
        if latest_model::is_stated(&session.client)
            && let Some(model) = &meta.latest_model
        {
            session.meta.latest_model = model.as_deref().and_then(|m| normalize_latest_model(m, &session.client));
        }
        if is_reasoning_effort_client(&session.client)
            && let Some(effort) = &meta.reasoning_effort
        {
            session.meta.reasoning_effort = normalize_reasoning_effort(effort.as_deref());
        }
        // Copied in all three states: `None` is a client with no boundary.
        session.meta.turn_ended = meta.turn_ended;
    }
}

/// `projectIdentity`: the path (the project-root hook turns it into the
/// identity hash) and its last segment as the label.
fn set_project(session: &mut tm_core::usage::Session, path: &str) {
    let spelled = path.trim().replace('\\', "/");
    let trimmed = spelled.trim_end_matches('/');
    session.project_path = path.trim().to_string();
    session.project_key =
        crate::project_root::hash_key(&["project", &crate::project_root::normalize_project_path(path)]);
    session.project_label =
        if trimmed.is_empty() { "/".into() } else { trimmed.rsplit('/').next().unwrap_or("").to_string() };
}

// ------------------------------------------------------------------ claude

/// `providers/claude/sessionMetadata.js` `resolveSessionMetadata`: the
/// transcript's title (`custom-title` / `ai-title`), latest model, effort,
/// turn boundary and bounds, then the Desktop / Cowork sidebar title
/// (`readDesktopSessionMetadata`) and the T3 Code title.
fn resolve_claude(
    ctx: &Ctx<'_>,
    files: &mut HashMap<String, PathBuf>,
    sessions: &[Due],
) -> HashMap<String, ResolvedMeta> {
    let missing: HashSet<String> = sessions
        .iter()
        .filter(|(_, id, _)| !files.get(id).is_some_and(|p| p.is_file()))
        .map(|(_, id, _)| id.clone())
        .collect();
    if !missing.is_empty() {
        files.extend(claude_subagent_files(ctx.roots, &missing));
        files.extend(claude_session_files(ctx.roots, &missing));
    }
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(path) = files.get(id) else { continue };
        if let Some(parent) = claude_subagent_parent(ctx.roots, path) {
            out.insert(key.clone(), claude_subagent_metadata(id, path, parent));
            continue;
        }
        let Some(state) = read_claude_session_state(path) else { continue };
        let base = file_session_metadata(id, path);
        out.insert(
            key.clone(),
            ResolvedMeta {
                title: state.title,
                latest_model: state.latest_model.map(Some),
                reasoning_effort: state.reasoning_effort,
                ..base
            },
        );
    }
    // Desktop / Cowork sidebar titles: a Cowork title always wins, a Code
    // title only fills a session whose transcript named nothing.
    let ids: HashSet<String> = sessions.iter().map(|(_, id, _)| id.clone()).collect();
    let titled: HashSet<String> = sessions
        .iter()
        .filter(|(k, _, _)| out.get(k).is_some_and(|m| !m.title.is_empty()))
        .map(|(_, id, _)| id.clone())
        .collect();
    let desktop = providers::read_claude_desktop_titles(ctx.home, &ids, &titled);
    for (key, id, _) in sessions {
        let Some(entry) = desktop.get(id) else { continue };
        let meta = out.entry(key.clone()).or_insert_with(|| ResolvedMeta { title_only: true, ..Default::default() });
        if entry.cowork || meta.title.is_empty() {
            let title = crate::session_activity::clean_title(&entry.title);
            if !title.is_empty() {
                meta.title = title;
            }
        }
        if meta.project_path.is_empty()
            && let Some(folder) = entry.selected_folder.as_ref()
        {
            meta.project_path.clone_from(folder);
        }
    }
    // T3 Code's title supersedes Desktop and transcript titles.
    let t3 = t3::read_t3_titles(
        ctx.roots,
        "claudeAgent",
        &ids,
        |id| vec![id.to_string()],
        crate::session_activity::clean_title,
    );
    for (key, id, _) in sessions {
        if let Some(title) = t3.get(id) {
            let meta =
                out.entry(key.clone()).or_insert_with(|| ResolvedMeta { title_only: true, ..Default::default() });
            meta.title.clone_from(title);
        }
    }
    out
}

/// What a Claude subagent's `<id>.meta.json` says: its task, as a title, and
/// `Some(true)` once it finished.
pub(crate) fn claude_subagent_task(id: &str, path: &Path) -> (String, Option<bool>) {
    let meta: serde_json::Value = std::fs::read_to_string(path.with_file_name(format!("{id}.meta.json")))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    let description = meta.get("description").and_then(serde_json::Value::as_str).unwrap_or_default();
    let finished = meta.get("finished") == Some(&serde_json::Value::Bool(true));
    (crate::session_activity::clean_title(description), finished.then_some(true))
}

/// A Claude subagent with an accounting row of its own.
fn claude_subagent_metadata(id: &str, path: &Path, parent: String) -> ResolvedMeta {
    let (title, turn_ended) = claude_subagent_task(id, path);
    ResolvedMeta { title, turn_ended, parent_session_id: parent, ..file_session_metadata(id, path) }
}

// --------------------------------------------------------------------- omp

/// OMP subagents: `<project>/<main session>/<task>.jsonl` (nested ones a
/// folder deeper) names the task, which nothing else does. The scan covers
/// the rest, main sessions included.
fn resolve_omp(ctx: &Ctx<'_>, files: &mut HashMap<String, PathBuf>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let root = ctx.home.join(".omp/agent/sessions");
    let missing: BTreeSet<String> = sessions
        .iter()
        .filter(|(_, id, _)| !files.get(id).is_some_and(|p| p.is_file()))
        .map(|(_, id, _)| id.clone())
        .collect();
    if !missing.is_empty() {
        files.extend(crate::archive::find_omp_session_files(&root, &missing));
    }
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(path) = files.get(id) else { continue };
        let subagent = path.strip_prefix(&root).is_ok_and(|p| p.components().count() > 2);
        let task = path.file_stem().map(|s| s.to_string_lossy()).unwrap_or_default();
        if subagent && !task.is_empty() {
            let title = crate::session_activity::clean_title(&task);
            out.insert(key.clone(), ResolvedMeta { title, title_only: true, ..Default::default() });
        }
    }
    out
}

// ------------------------------------------------------------------- codex

/// `cleanSessionTitle`: attachments and the Lody tool suffix dropped, one
/// line, at most 96 code points.
pub fn clean_codex_title(value: &str) -> String {
    static ATTACH: std::sync::OnceLock<(regex::Regex, regex::Regex)> = std::sync::OnceLock::new();
    let (attachment, lody) = ATTACH.get_or_init(|| {
        (
            regex::Regex::new(r"(?i)\[@[^\]]+\]\(file://[^)]+\)").expect("regex"),
            regex::Regex::new(r"(?is)\s+Use the available Lody MCP tools when relevant.*$").expect("regex"),
        )
    });
    let text = attachment.replace_all(value, " ");
    let text = lody.replace(&text, " ");
    let clean = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = clean.chars().collect();
    if chars.len() <= TITLE_MAX_CODE_POINTS {
        clean
    } else {
        format!("{}…", chars[..TITLE_MAX_CODE_POINTS - 1].iter().collect::<String>())
    }
}

/// `threadIdCandidates`: the raw id plus every UUID inside it.
pub fn thread_id_candidates(session_id: &str) -> Vec<String> {
    static UUID: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let raw = session_id.trim();
    if raw.is_empty() {
        return Vec::new();
    }
    let re = UUID.get_or_init(|| {
        regex::Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").expect("regex")
    });
    let mut out = vec![raw.to_string()];
    for m in re.find_iter(raw) {
        if !out.iter().any(|c| c == m.as_str()) {
            out.push(m.as_str().to_string());
        }
    }
    out
}

/// `versionedDbFiles`: `state_<n>.sqlite`, newest version first.
fn versioned_db_files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let re = regex::Regex::new(r"^state_(\d+)\.sqlite$").expect("regex");
    let mut files: Vec<(u64, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            let version = re.captures(&name)?[1].parse().ok()?;
            Some((version, e.path()))
        })
        .collect();
    files.sort_by_key(|a| std::cmp::Reverse(a.0));
    files.into_iter().map(|(_, p)| p).collect()
}

/// `isBackgroundReview`
fn is_background_review(thread_source: &str, source: &str) -> bool {
    let thread_source = thread_source.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    if thread_source == "user" {
        return false;
    }
    if thread_source == "guardian_review" {
        return true;
    }
    regex::Regex::new(r#"(?i)"other"\s*:\s*"guardian""#).is_ok_and(|r| r.is_match(source))
}

/// `readSessionMeta`: Codex's thread catalog (`threads` in
/// `state_<n>.sqlite`): title (`name`, then `title`), model, effort and the
/// guardian-review kind.
fn read_codex_threads(
    codex_home: &Path,
    session_ids: &[String],
    generated: &mut HashSet<String>,
) -> HashMap<String, ResolvedMeta> {
    let mut out = HashMap::new();
    if session_ids.is_empty() {
        return out;
    }
    let candidates: Vec<(String, Vec<String>)> =
        session_ids.iter().map(|id| (id.clone(), thread_id_candidates(id))).collect();
    let mut all: Vec<String> = candidates.iter().flat_map(|(_, c)| c.clone()).collect();
    all.sort();
    all.dedup();
    let mut by_thread: HashMap<String, ResolvedMeta> = HashMap::new();
    let dbs = versioned_db_files(codex_home).into_iter().chain(versioned_db_files(&codex_home.join("sqlite")));
    for db in dbs {
        let Ok(conn) = rusqlite::Connection::open_with_flags(
            &db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) else {
            continue;
        };
        let Ok(mut stmt) = conn.prepare("PRAGMA table_info(threads)") else { continue };
        let columns: HashSet<String> = match stmt.query_map([], |row| row.get::<_, String>(1)) {
            Ok(rows) => rows.flatten().collect(),
            Err(_) => continue,
        };
        drop(stmt);
        if !columns.contains("id") {
            continue;
        }
        let select = |name: &str| {
            if columns.contains(name) { format!("COALESCE({name}, '') AS {name}") } else { format!("'' AS {name}") }
        };
        let fields = ["name", "title", "thread_source", "source", "model", "reasoning_effort"];
        let projection = fields.iter().map(|f| select(f)).collect::<Vec<_>>().join(", ");
        for chunk in all.chunks(QUERY_CHUNK_SIZE) {
            let chunk: Vec<&String> = chunk.iter().filter(|id| !by_thread.contains_key(*id)).collect();
            if chunk.is_empty() {
                continue;
            }
            let placeholders = vec!["?"; chunk.len()].join(",");
            let sql = format!("SELECT id, {projection} FROM threads WHERE id IN ({placeholders})");
            let Ok(mut stmt) = conn.prepare(&sql) else { continue };
            let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |row| {
                let text = |i: usize| -> String {
                    match row.get_ref(i) {
                        Ok(rusqlite::types::ValueRef::Text(t)) => String::from_utf8_lossy(t).into_owned(),
                        Ok(rusqlite::types::ValueRef::Integer(n)) => n.to_string(),
                        _ => String::new(),
                    }
                };
                Ok((text(0), text(1), text(2), text(3), text(4), text(5), text(6)))
            });
            let Ok(rows) = rows else { continue };
            for (id, name, title, thread_source, source, model, effort) in rows.flatten() {
                if id.is_empty() || by_thread.contains_key(&id) {
                    continue;
                }
                if is_background_review(&thread_source, &source) {
                    by_thread
                        .insert(id, ResolvedMeta { session_kind: "background-review".into(), ..Default::default() });
                    continue;
                }
                // `preview` / `first_user_message` are content, never titles.
                let is_generated = !clean_codex_title(&name).is_empty();
                let title = [name, title].iter().map(|v| clean_codex_title(v)).find(|t| !t.is_empty());
                if is_generated {
                    generated.insert(id.clone());
                }
                let model = normalize_latest_model(&model, "codex");
                let effort = normalize_reasoning_effort(Some(&effort));
                if title.is_none() && model.is_none() && effort.is_none() {
                    continue;
                }
                by_thread.insert(
                    id,
                    ResolvedMeta {
                        title: title.unwrap_or_default(),
                        latest_model: model.map(Some),
                        reasoning_effort: effort.map(Some),
                        ..Default::default()
                    },
                );
            }
        }
    }
    let generated_threads = std::mem::take(generated);
    for (id, cands) in candidates {
        if let Some((thread, meta)) = cands.iter().find_map(|c| by_thread.get(c).map(|m| (c, m))) {
            if generated_threads.contains(thread) && meta.session_kind.is_empty() {
                generated.insert(id.clone());
            }
            out.insert(id, meta.clone());
        }
    }
    out
}

/// `providers/codex/sessionMetadata.js` `resolveSessionMetadata`: the thread
/// catalog, then the rollout (native id; while the session may still be
/// open, the newest turn's model and effort win over the catalog).
fn resolve_codex(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    let ids: Vec<String> = sessions.iter().map(|(_, id, _)| id.clone()).collect();
    let mut generated: HashSet<String> = HashSet::new();
    let threads = read_codex_threads(&ctx.roots.codex_home, &ids, &mut generated);
    // T3 replaces a prompt-derived `title`, never a Codex-generated `name`.
    let t3_wanted: HashSet<String> = ids
        .iter()
        .filter(|id| !(threads.get(*id).is_some_and(|m| !m.title.is_empty()) && generated.contains(*id)))
        .cloned()
        .collect();
    let t3 = t3::read_t3_titles(ctx.roots, "codex", &t3_wanted, thread_id_candidates, clean_codex_title);
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let mut meta = threads.get(id).cloned();
        if let Some(title) = t3.get(id)
            && meta.as_ref().is_none_or(|m| m.title != *title)
        {
            meta.get_or_insert_with(ResolvedMeta::default).title.clone_from(title);
        }
        if let Some(path) = codex_session_file(ctx.roots, id) {
            let previous = meta.take().unwrap_or_default();
            let file = file_session_metadata(id, &path);
            let mut m = ResolvedMeta { title: previous.title.clone(), ..file };
            m.latest_model = previous.latest_model.clone();
            m.reasoning_effort = previous.reasoning_effort.clone();
            m.session_kind = previous.session_kind.clone();
            if let Some(native) = codex_native_id(&path) {
                m.native_session_id = native;
            }
            if should_read_context(m.last_used_ms.unwrap_or(0), ctx.now_ms) {
                let state = read_codex_session_state(&path);
                if let Some(effort) = state.reasoning_effort {
                    m.reasoning_effort = Some(effort);
                }
                if let Some(model) = state.latest_model {
                    m.latest_model = Some(model);
                }
                m.turn_ended = state.turn_ended;
                if state.context_window > 0 && state.context_tokens > 0 {
                    m.context = Some((state.context_tokens, state.context_window));
                }
            }
            meta = Some(m);
        }
        if let Some(meta) = meta {
            out.insert(key.clone(), meta);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_core::usage::{Session, Totals};

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-meta-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn session(client: &str, id: &str, last: i64) -> Session {
        Session {
            client: client.into(),
            session_id: id.into(),
            totals: Totals { tokens: 10, ..Default::default() },
            last_active_ms: Some(last),
            ..Default::default()
        }
    }

    #[test]
    fn codex_titles_and_candidates() {
        assert_eq!(clean_codex_title("Fix [@a.rs](file:///x/a.rs)  now"), "Fix now");
        assert_eq!(clean_codex_title("Do it Use the available Lody MCP tools when relevant blah"), "Do it");
        let long = "x".repeat(120);
        assert_eq!(clean_codex_title(&long).chars().count(), 96);
        let uuid = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let id = format!("rollout-2026-12-18T19-55-00-{uuid}");
        assert_eq!(thread_id_candidates(&id), vec![id.clone(), uuid.to_string()]);
        assert!(is_background_review("guardian_review", ""));
        assert!(is_background_review("", r#"{"other": "guardian"}"#));
        assert!(!is_background_review("user", r#"{"other": "guardian"}"#));
    }

    #[test]
    fn claude_subagents_name_their_parent_and_task() {
        let home = temp_dir("subagent");
        let claude = home.join(".claude");
        let project = claude.join("projects").join("-tmp-x");
        let subagents = project.join("root/subagents");
        let nested = subagents.join("workflows/wf_1");
        std::fs::create_dir_all(&nested).unwrap();
        let line = |v: serde_json::Value| format!("{v}\n");
        std::fs::write(project.join("root.jsonl"), line(serde_json::json!({"type":"ai-title","aiTitle":"Main"})))
            .unwrap();
        let reply =
            line(serde_json::json!({"type":"assistant","isSidechain":true,"cwd":"/tmp/x","message":{"model":"m"}}));
        std::fs::write(subagents.join("agent-a1.jsonl"), &reply).unwrap();
        std::fs::write(
            subagents.join("agent-a1.meta.json"),
            r#"{"description":"Package  the widget","finished":true}"#,
        )
        .unwrap();
        std::fs::write(nested.join("agent-b2.jsonl"), &reply).unwrap();

        let roots = Roots { codex_home: home.join(".codex"), claude_config: claude.clone(), t3_home: home.join(".t3") };
        let hook = SessionMetadataHook::with_home(Some(roots), home.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let mut summary = UsageSummary::default();
        for id in ["root", "agent-a1", "agent-b2", "agent-gone"] {
            let s = session("claude", id, now);
            summary
                .ranges
                .entry(tm_core::PeriodKind::Week)
                .or_default()
                .sessions
                .insert(format!("claude:{id}"), s.clone());
            summary.month.sessions.insert(format!("claude:{id}"), s);
        }
        hook.apply(&mut summary, now, true);
        let of = |id: &str| &summary.month.sessions[&format!("claude:{id}")];
        assert_eq!(of("root").title, "Main");
        assert_eq!(of("root").meta.parent_session_id, "");
        assert_eq!(of("agent-a1").title, "Package the widget");
        assert_eq!(of("agent-a1").meta.parent_session_id, "root");
        assert_eq!(of("agent-a1").meta.turn_ended, Some(true));
        assert_eq!(of("agent-b2").meta.parent_session_id, "root", "nested folders belong to the same session");
        assert_eq!(of("agent-b2").title, "", "no .meta.json, no title");
        assert_eq!(of("agent-b2").meta.turn_ended, None);
        assert_eq!(of("agent-gone").meta.parent_session_id, "");
        let week = &summary.ranges[&tm_core::PeriodKind::Week].sessions["claude:agent-a1"];
        assert_eq!(week.meta.parent_session_id, "root", "past-day ranges fold too");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn omp_subagents_are_titled_by_their_task() {
        let home = temp_dir("omp-task");
        let project = home.join(".omp/agent/sessions/-tmp-x");
        let folder = project.join("2026-12-18T10-00-00-000Z_main-1");
        std::fs::create_dir_all(folder.join("PortParser")).unwrap();
        let write = |path: PathBuf, id: &str| {
            let lines = [serde_json::json!({"type":"title","title":""}), serde_json::json!({"type":"session","id":id})];
            std::fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        };
        write(project.join("2026-12-18T10-00-00-000Z_main-1.jsonl"), "main-1");
        write(folder.join("PortParser.jsonl"), "sub-1");
        write(folder.join("PortParser/Lexer.jsonl"), "sub-2");
        write(folder.join("ReviewParser.jsonl"), "sub-3");

        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let hook = SessionMetadataHook::with_home(Some(roots), home.clone());
        let now = chrono::Utc::now().timestamp_millis();
        let mut summary = UsageSummary::default();
        for id in ["main-1", "sub-1", "sub-2", "sub-3", "gone"] {
            let mut s = session("omp", id, now);
            s.meta.turn_ended = Some(true);
            if id == "sub-3" {
                s.title = "Titled by the scan".into();
            }
            summary.month.sessions.insert(format!("omp:{id}"), s);
        }
        hook.apply(&mut summary, now, true);
        let of = |id: &str| &summary.month.sessions[&format!("omp:{id}")];
        assert_eq!(of("main-1").title, "", "a main session's file name is not a title");
        assert_eq!(of("sub-1").title, "PortParser");
        assert_eq!(of("sub-2").title, "Lexer", "nested subagents too");
        assert_eq!(of("sub-3").title, "Titled by the scan");
        assert_eq!(of("gone").title, "");
        assert_eq!(of("sub-1").meta.turn_ended, Some(true), "a title says nothing about activity");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn claude_and_codex_resolvers_fold_metadata() {
        let home = temp_dir("fold");
        let claude = home.join(".claude");
        let codex = home.join(".codex");
        let project = claude.join("projects").join("-tmp-x");
        std::fs::create_dir_all(&project).unwrap();
        let lines = [
            serde_json::json!({"type":"user","message":{"role":"user","content":"hi"}}),
            serde_json::json!({"type":"assistant","effort":"high","message":{"model":"claude-opus-4-5","stop_reason":"end_turn","usage":{"input_tokens":5}}}),
            serde_json::json!({"type":"assistant","isSidechain":true,"message":{"model":"claude-haiku-4-5","stop_reason":"end_turn"}}),
            serde_json::json!({"type":"ai-title","aiTitle":"Refactor   the  parser"}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(project.join("c1.jsonl"), text).unwrap();

        let uuid = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let rollout = format!("rollout-2026-12-18T19-55-00-{uuid}");
        let day = codex.join("sessions/2026/12/18");
        std::fs::create_dir_all(&day).unwrap();
        let codex_lines = [
            serde_json::json!({"type":"session_meta","payload":{"id":uuid}}),
            serde_json::json!({"type":"turn_context","payload":{"model":"gpt-5.5","effort":"medium"}}),
        ];
        let text: String = codex_lines.iter().map(|l| format!("{l}\n")).collect();
        std::fs::write(day.join(format!("{rollout}.jsonl")), text).unwrap();
        let conn = rusqlite::Connection::open(codex.join("state_5.sqlite")).unwrap();
        conn.execute_batch(&format!(
            "CREATE TABLE threads (id TEXT, name TEXT, title TEXT, thread_source TEXT, source TEXT, model TEXT, reasoning_effort TEXT);
             INSERT INTO threads VALUES ('{uuid}', 'Ship the release', 'first message', 'user', '', 'gpt-5', 'low');
             INSERT INTO threads VALUES ('rev-1', '', '', 'guardian_review', '', '', '');"
        ))
        .unwrap();
        drop(conn);

        let roots = Roots { codex_home: codex.clone(), claude_config: claude.clone(), t3_home: home.join(".t3") };
        let hook = SessionMetadataHook::new(Some(roots));
        let now = chrono::Utc::now().timestamp_millis();
        let mut summary = UsageSummary::default();
        for s in [session("claude", "c1", now), session("codex", &rollout, now - 1000), session("codex", "rev-1", 0)] {
            summary.month.sessions.insert(format!("{}:{}", s.client, s.session_id), s);
        }
        hook.apply(&mut summary, now, true);
        let c = &summary.month.sessions["claude:c1"];
        assert_eq!(c.title, "Refactor the parser");
        assert_eq!(c.meta.latest_model.as_deref(), Some("claude-opus-4-5"), "sidechain replies never count");
        assert_eq!(c.meta.reasoning_effort.as_deref(), Some("high"));
        let x = &summary.month.sessions[&format!("codex:{rollout}")];
        assert_eq!(x.title, "Ship the release");
        assert_eq!(x.meta.native_session_id, uuid);
        assert_eq!(x.meta.latest_model.as_deref(), Some("gpt-5.5"), "the open rollout beats the catalog");
        assert_eq!(x.meta.reasoning_effort.as_deref(), Some("medium"));
        assert_eq!(summary.month.sessions["codex:rev-1"].meta.session_kind, "background-review");
        let _ = std::fs::remove_dir_all(&home);
    }
}
