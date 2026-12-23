//! Session metadata fold (`src/shared/sessionMetadata.js`
//! `applySessionMetadata` / `sessionMetadataMap`, with the Claude and Codex
//! resolvers from `providers/claude/sessionMetadata.js` and
//! `providers/codex/sessionMetadata.js`).
//!
//! Every collected session is decorated with what its own records say beyond
//! the accounting row: the latest main-session model, the reasoning effort
//! (Claude / Codex), the session kind (Codex guardian reviews), the Codex
//! native id and the transcript title. The scan's own parent links come from
//! Tokscale's `sessions` list (`tm_core::usage`).
//!
//! Runs as a [`CollectorHook`] before publication, so the session archive
//! captures the fields it retains (`latestModel`, `reasoningEffort`). Reads
//! are read-only and cached: a session is re-read only when its last-use time
//! moved (its transcript grew) or on a full tick for earlier misses.
//!
//! Turn state, context headroom and prompt cache are live facts the views
//! read on their own cadence ([`crate::session_activity::read_live_facts`]).
//!
//! Not ported in this pass (their resolvers keep the scan's own title): the
//! Antigravity, CatPaw, CodeBuddy, Cursor, Devin, Droid, DSH, Grok, Kimi,
//! OpenCode, WorkBuddy and ZCode catalogs, Claude Desktop / Cowork sidebar
//! titles and T3 Code titles and parent threads (`t3/sessionMetadata.js`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tm_core::UsageSummary;
use tm_core::session_live::normalize_reasoning_effort;
use tm_core::sessions::is_reasoning_effort_client;
use tm_core::usage::{Period, normalize_latest_model};

use crate::runtime::{CollectorHook, TickInfo, TickKind};
use crate::session_activity::{
    Roots, claude_session_files, codex_native_id, codex_session_file, is_safe_session_id, read_claude_session_state,
    read_codex_session_state,
};

/// `shouldReadSessionContext`'s window: only a session that may still be
/// open has its transcript tail read for the model / effort reading.
const CONTEXT_WINDOW_MS: i64 = 24 * 60 * 60 * 1000;
/// `TITLE_MAX_CODE_POINTS` (Codex).
const TITLE_MAX_CODE_POINTS: usize = 96;
/// `QUERY_CHUNK_SIZE`
const QUERY_CHUNK_SIZE: usize = 400;

/// What one resolver said about a session (`metadata.get(key)`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ResolvedMeta {
    pub title: String,
    /// `Some(None)`: the record explicitly carries no latest model.
    pub latest_model: Option<Option<String>>,
    pub reasoning_effort: Option<Option<String>>,
    pub session_kind: String,
    pub native_session_id: String,
}

#[derive(Debug, Clone)]
struct Cached {
    last_used_ms: i64,
    meta: Option<ResolvedMeta>,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Cached>,
    claude_files: HashMap<String, PathBuf>,
}

/// The collector hook that folds session metadata into every period.
pub struct SessionMetadataHook {
    roots: Option<Roots>,
    state: Mutex<State>,
}

impl Default for SessionMetadataHook {
    fn default() -> Self {
        Self::new(Roots::from_env())
    }
}

impl SessionMetadataHook {
    pub fn new(roots: Option<Roots>) -> Self {
        Self { roots, state: Mutex::new(State::default()) }
    }

    /// `applySessionMetadata` over the summary's periods and ranges.
    pub fn apply(&self, summary: &mut UsageSummary, now_ms: i64, retry_misses: bool) {
        let Some(roots) = &self.roots else { return };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let refs = session_refs(summary);
        let mut due: BTreeMap<String, Vec<(String, String, i64)>> = BTreeMap::new();
        for (key, (client, id, last)) in &refs {
            let fresh = match state.cache.get(key) {
                Some(c) => c.last_used_ms == *last && (c.meta.is_some() || !retry_misses),
                None => false,
            };
            if !fresh && is_safe_session_id(id) {
                due.entry(client.clone()).or_default().push((key.clone(), id.clone(), *last));
            }
        }
        for (client, sessions) in due {
            let resolved = match client.as_str() {
                "claude" => resolve_claude(roots, &mut state.claude_files, &sessions, retry_misses),
                "codex" => resolve_codex(roots, &sessions, now_ms),
                _ => HashMap::new(),
            };
            for (key, _, last) in sessions {
                let meta = resolved.get(&key).cloned();
                state.cache.insert(key, Cached { last_used_ms: last, meta });
            }
        }
        let metadata: HashMap<&str, &ResolvedMeta> =
            state.cache.iter().filter_map(|(k, c)| c.meta.as_ref().map(|m| (k.as_str(), m))).collect();
        for period in [&mut summary.today, &mut summary.month, &mut summary.all_time] {
            apply_to_period(period, &metadata, false);
        }
        // Past days take a session's identity, never its later turn state.
        for period in summary.ranges.values_mut() {
            apply_to_period(period, &metadata, true);
        }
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

/// The per-session merge of `applySessionMetadata` (`identity_only` for the
/// past-day ranges: `PAST_DAY_IDENTITY_FIELDS`).
pub fn apply_to_period(period: &mut Period, metadata: &HashMap<&str, &ResolvedMeta>, identity_only: bool) {
    for (key, session) in period.sessions.iter_mut() {
        let Some(meta) = metadata.get(key.as_str()) else { continue };
        if !meta.title.is_empty() {
            session.title.clone_from(&meta.title);
        }
        if session.client == "codex" && !meta.native_session_id.is_empty() {
            session.meta.native_session_id.clone_from(&meta.native_session_id);
        }
        if !meta.session_kind.is_empty() {
            session.meta.session_kind.clone_from(&meta.session_kind);
        }
        if identity_only {
            continue;
        }
        if let Some(model) = &meta.latest_model {
            session.meta.latest_model = model.as_deref().and_then(|m| normalize_latest_model(m, &session.client));
        }
        if is_reasoning_effort_client(&session.client)
            && let Some(effort) = &meta.reasoning_effort
        {
            session.meta.reasoning_effort = normalize_reasoning_effort(effort.as_deref());
        }
    }
}

// ------------------------------------------------------------------ claude

/// `providers/claude/sessionMetadata.js` `resolveSessionMetadata`: the
/// transcript's title (`custom-title` / `ai-title`), latest model and effort.
fn resolve_claude(
    roots: &Roots,
    files: &mut HashMap<String, PathBuf>,
    sessions: &[(String, String, i64)],
    retry_misses: bool,
) -> HashMap<String, ResolvedMeta> {
    let missing: HashSet<String> = sessions
        .iter()
        .filter(|(_, id, _)| !files.get(id).is_some_and(|p| p.is_file()))
        .map(|(_, id, _)| id.clone())
        .collect();
    if !missing.is_empty() {
        let _ = retry_misses;
        for (id, path) in claude_session_files(roots, &missing) {
            files.insert(id, path);
        }
    }
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(path) = files.get(id) else { continue };
        let Some(state) = read_claude_session_state(path) else { continue };
        out.insert(
            key.clone(),
            ResolvedMeta {
                title: state.title,
                latest_model: state.latest_model.map(Some),
                reasoning_effort: state.reasoning_effort,
                ..Default::default()
            },
        );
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
fn read_codex_threads(codex_home: &Path, session_ids: &[String]) -> HashMap<String, ResolvedMeta> {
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
                let title = [name, title].iter().map(|v| clean_codex_title(v)).find(|t| !t.is_empty());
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
    for (id, cands) in candidates {
        if let Some(meta) = cands.iter().find_map(|c| by_thread.get(c)) {
            out.insert(id, meta.clone());
        }
    }
    out
}

/// `providers/codex/sessionMetadata.js` `resolveSessionMetadata`: the thread
/// catalog, then the rollout (native id; while the session may still be
/// open, the newest turn's model and effort win over the catalog).
fn resolve_codex(roots: &Roots, sessions: &[(String, String, i64)], now_ms: i64) -> HashMap<String, ResolvedMeta> {
    let ids: Vec<String> = sessions.iter().map(|(_, id, _)| id.clone()).collect();
    let threads = read_codex_threads(&roots.codex_home, &ids);
    let mut out = HashMap::new();
    for (key, id, last) in sessions {
        let mut meta = threads.get(id).cloned();
        if let Some(path) = codex_session_file(roots, id) {
            let m = meta.get_or_insert_with(ResolvedMeta::default);
            if let Some(native) = codex_native_id(&path) {
                m.native_session_id = native;
            }
            if *last > 0 && now_ms - *last <= CONTEXT_WINDOW_MS {
                let state = read_codex_session_state(&path);
                if let Some(effort) = state.reasoning_effort {
                    m.reasoning_effort = Some(effort);
                }
                if let Some(model) = state.latest_model {
                    m.latest_model = Some(model);
                }
            }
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
        let now = 1_800_000_000_000;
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
