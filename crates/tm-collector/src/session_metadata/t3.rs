//! T3 Code (`src/shared/t3/sessionMetadata.js`, `t3/sessionIdentity.js`;
//! `sessionMetadata.js:392 applyT3SessionParents`).
//!
//! T3 runs Codex, Claude, Antigravity and ACP agents and keeps its own
//! thread catalog (`statev2.sqlite` / `state.sqlite`): display titles joined
//! to the native session by the provider thread's strong native reference
//! (or the legacy resume cursor), and subagent lineage (a child thread
//! forked from a parent thread's `subagent` node). Titles override the
//! native ones (`readT3SessionMeta`); lineage becomes parent links between
//! collected sessions (`readT3SessionRelationResult`).

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use tm_core::UsageSummary;

use super::common::{open_ro, row_f64, row_text, table_columns};
use crate::session_activity::Roots;

const QUERY_CHUNK_SIZE: usize = 400;
const DEFAULT_TITLES: [&str; 2] = ["new thread", "start a new conversation"];

/// `DRIVER_CLIENTS`
fn driver_client(driver: &str) -> Option<&'static str> {
    Some(match driver {
        "codex" => "codex",
        "claudeAgent" => "claude",
        "cursor" => "cursor",
        "opencode" => "opencode",
        "grok" => "grok",
        "muse" => "muse",
        "antigravity" => "antigravity",
        "kiro" => "kiro",
        _ => return None,
    })
}

/// `REGISTRY_CLIENTS`
fn registry_client(agent: &str) -> Option<&'static str> {
    Some(match agent {
        "codex-acp" => "codex",
        "claude-acp" => "claude",
        "cursor" => "cursor",
        "opencode" => "opencode",
        "grok-build" => "grok",
        "devin" => "devin",
        "amp-acp" => "amp",
        "cline" => "cline",
        "codebuddy-code" => "codebuddy",
        "factory-droid" => "droid",
        "github-copilot-cli" => "copilot",
        "kilo" => "kilo",
        "kimi" => "kimi",
        "minimax-code" => "mcode",
        "qwen-code" => "qwen",
        _ => return None,
    })
}

/// `supportsT3SessionClient`
pub fn supports_client(client: &str) -> bool {
    [
        "codex",
        "claude",
        "cursor",
        "opencode",
        "grok",
        "muse",
        "antigravity",
        "kiro",
        "devin",
        "amp",
        "cline",
        "codebuddy",
        "droid",
        "copilot",
        "kilo",
        "kimi",
        "mcode",
        "qwen",
    ]
    .contains(&client)
}

fn is_uuid(id: &str) -> bool {
    regex::Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").is_ok_and(|r| r.is_match(id))
}

/// `nativeAccountingId`
pub fn native_accounting_id(client: &str, value: &str) -> String {
    let id = value.trim();
    if id.is_empty() || id.len() > 512 || id.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return String::new();
    }
    if matches!(client, "codex" | "claude") && is_uuid(id) { id.to_lowercase() } else { id.to_string() }
}

/// `discoverT3DbPaths`
pub fn db_paths(t3_home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    for dir in [t3_home.join("userdata"), t3_home.join("dev/userdata"), t3_home.join("dev")] {
        for name in ["statev2.sqlite", "state.sqlite"] {
            let p = dir.join(name);
            if p.is_file() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

fn clean_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `cleanT3Title`
pub fn clean_t3_title(value: &str) -> String {
    let chars: Vec<char> = clean_text(value).chars().collect();
    if chars.len() <= 96 {
        chars.into_iter().collect()
    } else {
        format!("{}…", chars[..95].iter().collect::<String>())
    }
}

/// `readT3SessionMeta`: session id → T3 title for `driver` (`codex` /
/// `claudeAgent`), the V2 projection authoritative over the legacy runtime.
pub fn read_t3_titles(
    roots: &Roots,
    driver: &str,
    ids: &HashSet<String>,
    candidates: impl Fn(&str) -> Vec<String>,
    clean: impl Fn(&str) -> String,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    if ids.is_empty() {
        return out;
    }
    let dbs = db_paths(&roots.t3_home);
    if dbs.is_empty() {
        return out;
    }
    let by_session: Vec<(String, Vec<String>)> = ids.iter().map(|id| (id.clone(), candidates(id))).collect();
    let mut all: Vec<String> = by_session.iter().flat_map(|(_, c)| c.clone()).collect();
    all.sort();
    all.dedup();
    let mut titles: HashMap<String, String> = HashMap::new();
    let mut v2_seen: HashSet<String> = HashSet::new();
    let mut legacy: HashMap<String, String> = HashMap::new();
    for db in dbs {
        let Some(conn) = open_ro(&db) else { continue };
        let tables: HashSet<String> = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'table'")
            .and_then(|mut s| s.query_map([], |r| r.get::<_, String>(0)).map(|r| r.flatten().collect()))
            .unwrap_or_default();
        // (authoritative, thread id expr, from, deleted, where, params, order)
        let mut queries: Vec<(bool, String, String, String, String, Vec<String>, String)> = Vec::new();
        let (v2t, v2p) = ("orchestration_v2_projection_threads", "orchestration_v2_projection_provider_threads");
        if tables.contains(v2t) && tables.contains(v2p) {
            let tc = table_columns(&conn, v2t);
            let pc = table_columns(&conn, v2p);
            if tc.contains("title") && pc.contains("payload_json") && (pc.contains("driver") || pc.contains("provider"))
            {
                let d = if pc.contains("driver") {
                    if pc.contains("provider") { "COALESCE(r.driver, r.provider)" } else { "r.driver" }
                } else {
                    "r.provider"
                };
                queries.push((
                    true,
                    "(CASE WHEN json_valid(r.payload_json) THEN json_extract(r.payload_json, '$.nativeThreadRef.nativeId') END)".into(),
                    format!("FROM {v2t} t JOIN {v2p} r ON r.thread_id = t.thread_id"),
                    if tc.contains("deleted_at") { "(t.deleted_at IS NOT NULL)".into() } else { "0".into() },
                    format!("{d} = ? AND "),
                    vec![driver.to_string()],
                    if tc.contains("updated_at") { " ORDER BY t.updated_at DESC, t.thread_id".into() } else { String::new() },
                ));
            }
        }
        if tables.contains("projection_threads") && tables.contains("provider_session_runtime") {
            let tc = table_columns(&conn, "projection_threads");
            let rc = table_columns(&conn, "provider_session_runtime");
            if tc.contains("title")
                && rc.contains("resume_cursor_json")
                && (driver == "codex" || rc.contains("provider_name"))
            {
                queries.push((
                    false,
                    if driver == "claudeAgent" {
                        "(CASE WHEN json_valid(r.resume_cursor_json) THEN json_extract(r.resume_cursor_json, '$.resume') END)".into()
                    } else {
                        "(json_extract(r.resume_cursor_json, '$.threadId'))".into()
                    },
                    "FROM projection_threads t JOIN provider_session_runtime r ON r.thread_id = t.thread_id".into(),
                    "0".into(),
                    format!(
                        "{}{}",
                        if tc.contains("deleted_at") { "t.deleted_at IS NULL AND " } else { "" },
                        if rc.contains("provider_name") { "r.provider_name = ? AND " } else { "" }
                    ),
                    if rc.contains("provider_name") { vec![driver.to_string()] } else { Vec::new() },
                    String::new(),
                ));
            }
        }
        for (authoritative, thread, from, deleted, filter, params, order) in queries {
            let wanted: Vec<&String> = all
                .iter()
                .filter(|id| !v2_seen.contains(*id) && (authoritative || !legacy.contains_key(*id)))
                .collect();
            if wanted.is_empty() {
                continue;
            }
            let sql = format!(
                "SELECT {thread}, t.title, {deleted} {from} WHERE {filter}{thread} IN (SELECT value FROM json_each(?)){order}"
            );
            let Ok(mut stmt) = conn.prepare(&sql) else { continue };
            let mut args: Vec<String> = params;
            args.push(serde_json::to_string(&wanted).unwrap_or_default());
            let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
                Ok((row_text(r, 0), row_text(r, 1), row_f64(r, 2).unwrap_or(0.0) != 0.0))
            }) else {
                continue;
            };
            for (thread_id, title, gone) in rows.flatten() {
                let thread_id = clean_text(&thread_id);
                if thread_id.is_empty() || v2_seen.contains(&thread_id) {
                    continue;
                }
                if authoritative {
                    v2_seen.insert(thread_id.clone());
                    if gone {
                        continue;
                    }
                } else if legacy.contains_key(&thread_id) {
                    continue;
                }
                let title = clean(&title);
                if title.is_empty() || DEFAULT_TITLES.contains(&title.to_lowercase().as_str()) {
                    continue;
                }
                if authoritative {
                    titles.insert(thread_id, title);
                } else {
                    legacy.insert(thread_id, title);
                }
            }
        }
    }
    for (thread, title) in legacy {
        if !v2_seen.contains(&thread) {
            titles.entry(thread).or_insert(title);
        }
    }
    for (id, cands) in by_session {
        if let Some(t) = cands.iter().find_map(|c| titles.get(c)) {
            out.insert(id, t.clone());
        }
    }
    out
}

/// One T3 relation fact (`readT3SessionRelationResult().facts`).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Fact {
    pub thread_id: String,
    pub parent_thread_id: String,
    pub parent_client: String,
    pub parent_native_id: String,
    /// Antigravity only: the thread title (`None` = not read; `Some("")` =
    /// read, unusable) and the store it came from (`titleStore`).
    pub title: Option<String>,
    pub title_store: Option<String>,
    pub context: Option<(u64, u64)>,
}

/// `readT3SessionRelationResult`
#[derive(Debug, Clone, Default)]
pub struct RelationResult {
    pub facts: HashMap<String, Fact>,
    pub ambiguous: HashSet<String>,
    /// Stores whose antigravity titles and historical ownership were read.
    pub completed_stores: HashSet<String>,
    pub ownership_complete: bool,
    /// A locked / busy store (`status: 'retryable'`): facts are withheld.
    pub retryable: bool,
}

/// `readT3IdentityBindings`: ACP registry instance → accounting client.
fn identity_bindings(db: &Path) -> HashMap<String, &'static str> {
    let mut out = HashMap::new();
    let Some(settings) = db.parent().and_then(|d| super::common::read_json(&d.join("settings.json"), 4 << 20)) else {
        return out;
    };
    for (id, instance) in settings.get("providerInstances").and_then(Value::as_object).into_iter().flatten() {
        let config = instance.get("config");
        if instance.get("driver").and_then(Value::as_str) != Some("acpRegistry")
            || !config.is_some_and(Value::is_object)
        {
            continue;
        }
        let config = config.expect("object");
        if config.get("source").is_some_and(|s| s.as_str() != Some("registry"))
            || config.get("commandPath").is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
            || config.get("commandArgs").and_then(Value::as_array).is_some_and(|a| !a.is_empty())
        {
            continue;
        }
        if let Some(client) = config.get("agentId").and_then(Value::as_str).and_then(registry_client) {
            out.insert(id.clone(), client);
        }
    }
    out
}

/// `readT3SessionRelations`: the facts alone.
pub fn read_t3_relations(roots: &Roots, native_ids: &HashSet<String>, antigravity: bool) -> HashMap<String, Fact> {
    read_t3_relation_result(roots, native_ids, antigravity).facts
}

/// `readT3SessionRelationResult`: `client:nativeId` → thread, parent thread
/// and parent native session (current provider threads and historical run
/// attempts), conflicts dropped, with the store status.
pub fn read_t3_relation_result(roots: &Roots, native_ids: &HashSet<String>, antigravity: bool) -> RelationResult {
    let mut out: HashMap<String, Fact> = HashMap::new();
    let mut ambiguous: HashSet<String> = HashSet::new();
    let mut completed_stores: HashSet<String> = HashSet::new();
    let mut ownership_read = false;
    let mut ownership_incomplete = false;
    let mut retryable = false;
    if native_ids.is_empty() {
        return RelationResult { ownership_complete: true, ..Default::default() };
    }
    let ids: Vec<&String> = native_ids.iter().collect();
    let uuids: Vec<String> = {
        let mut u: Vec<String> = ids.iter().filter(|i| is_uuid(i)).map(|i| i.to_lowercase()).collect();
        u.sort();
        u.dedup();
        u
    };
    let uuid_set: HashSet<&String> = uuids.iter().collect();
    let (nt, np, nn, ns) = (
        "orchestration_v2_projection_threads",
        "orchestration_v2_projection_provider_threads",
        "orchestration_v2_projection_nodes",
        "orchestration_v2_projection_subagents",
    );
    let json = |a: &str| format!("CASE WHEN json_valid({a}.payload_json) THEN {a}.payload_json ELSE '{{}}' END");
    let native = |a: &str, f: &str| format!("json_extract({}, '$.nativeThreadRef.{f}')", json(a));
    let na = "orchestration_v2_projection_run_attempts";
    for db in db_paths(&roots.t3_home) {
        let store = db.to_string_lossy().into_owned();
        let Some(conn) = open_ro(&db) else {
            ownership_incomplete = true;
            retryable = true;
            continue;
        };
        let tcols = table_columns(&conn, nt);
        let pcols = table_columns(&conn, np);
        if !["thread_id", "deleted_at", "payload_json"].iter().all(|c| tcols.contains(*c))
            || !["provider_thread_id", "thread_id", "driver", "payload_json"].iter().all(|c| pcols.contains(*c))
        {
            let any_table =
                conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' LIMIT 1", [], |_| Ok(())).is_ok();
            if any_table {
                ownership_incomplete = true;
            }
            continue;
        }
        let bindings = identity_bindings(&db);
        let instance = |a: &str| {
            let payload_id = format!("json_extract({}, '$.providerInstanceId')", json(a));
            if pcols.contains("provider_instance_id") {
                format!(
                    "(CASE WHEN {payload_id} IS NULL OR {payload_id} = {a}.provider_instance_id THEN {a}.provider_instance_id END)"
                )
            } else {
                payload_id
            }
        };
        let client_of = |driver: &str, inst: &str| {
            if driver == "acpRegistry" { bindings.get(inst).copied() } else { driver_client(driver) }
        };
        let read_title = antigravity && tcols.contains("title");
        let title_col = if read_title { ", t.title" } else { ", NULL" };
        let ctx_cols = if antigravity {
            let p = json("p");
            let tok = |f: &str| {
                format!(
                    "CASE WHEN json_type({p}, '$.contextUsage.{f}') = 'integer' THEN json_extract({p}, '$.contextUsage.{f}') END"
                )
            };
            format!(", {}, {}", tok("usedTokens"), tok("maxTokens"))
        } else {
            ", NULL, NULL".into()
        };
        let strong = format!("{} = p.driver AND {} = 'strong'", native("p", "driver"), native("p", "strength"));
        let sql = format!(
            "SELECT p.driver, {} , {}, p.thread_id{title_col}{ctx_cols}
             FROM {np} p CROSS JOIN {nt} t ON t.thread_id = p.thread_id
             WHERE ({} IN (SELECT value FROM json_each(?)) OR lower({}) IN (SELECT value FROM json_each(?)))
               AND t.deleted_at IS NULL AND {strong}",
            instance("p"),
            native("p", "nativeId"),
            native("p", "nativeId"),
            native("p", "nativeId")
        );
        let mut facts: HashMap<String, Fact> = HashMap::new();
        let mut conflicts: HashSet<String> = HashSet::new();
        type Row = (String, String, String, String, String, Option<f64>, Option<f64>, bool);
        let add = |row: Row, facts: &mut HashMap<String, Fact>, conflicts: &mut HashSet<String>| {
            let (driver, inst, nid, thread, title, used, max, historical) = row;
            let Some(client) = client_of(&driver, &inst) else { return };
            let id = native_accounting_id(client, &nid);
            // A historical Codex / Claude identity must be a UUID.
            if historical && matches!(client, "codex" | "claude") && !is_uuid(&id) {
                return;
            }
            let thread = clean_text(&thread);
            if id.is_empty()
                || thread.is_empty()
                || !(native_ids.contains(&id) || (matches!(client, "codex" | "claude") && uuid_set.contains(&id)))
            {
                return;
            }
            let key = format!("{client}:{id}");
            if conflicts.contains(&key) {
                return;
            }
            match facts.get(&key) {
                Some(f) if f.thread_id != thread => {
                    facts.remove(&key);
                    conflicts.insert(key);
                }
                Some(_) => {}
                None => {
                    let title = (client == "antigravity" && read_title).then(|| {
                        let t = clean_t3_title(&title);
                        if DEFAULT_TITLES.contains(&t.to_lowercase().as_str()) { String::new() } else { t }
                    });
                    let context = (driver == "antigravity" && !historical && antigravity).then(|| {
                        super::common::normalize_context(used.unwrap_or(0.0), max.unwrap_or(0.0)).unwrap_or((0, 0))
                    });
                    let title_store = title.as_ref().map(|_| store.clone());
                    facts.insert(key, Fact { thread_id: thread, title, title_store, context, ..Default::default() });
                }
            }
        };
        let args = [serde_json::to_string(&ids).unwrap_or_default(), serde_json::to_string(&uuids).unwrap_or_default()];
        match conn.prepare(&sql) {
            Ok(mut stmt) => {
                if let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok((
                        row_text(r, 0),
                        row_text(r, 1),
                        row_text(r, 2),
                        row_text(r, 3),
                        row_text(r, 4),
                        row_f64(r, 5),
                        row_f64(r, 6),
                        false,
                    ))
                }) {
                    for row in rows.flatten() {
                        add(row, &mut facts, &mut conflicts);
                    }
                }
            }
            Err(e) => {
                ownership_incomplete = true;
                if e.to_string().contains("locked") || e.to_string().contains("busy") {
                    retryable = true;
                }
                continue;
            }
        }
        let ncols = table_columns(&conn, nn);
        let acols = table_columns(&conn, na);
        let has_nodes =
            ["node_id", "thread_id", "root_node_id", "kind", "provider_thread_id"].iter().all(|c| ncols.contains(*c));
        let has_attempts = ["thread_id", "provider_thread_id", "root_node_id", "status", "payload_json"]
            .iter()
            .all(|c| acols.contains(*c));
        let historical_ownership = has_nodes && (acols.is_empty() || has_attempts);
        if !historical_ownership {
            ownership_incomplete = true;
        }
        if has_attempts && has_nodes {
            // Historical rollouts of a thread (`orchestration_v2_projection_run_attempts`).
            let aj = json("a");
            let history = format!(
                "SELECT p.driver, {}, json_extract({aj}, '$.nativeThreadId'), p.thread_id{title_col}, NULL, NULL
                 FROM {na} a
                 CROSS JOIN {np} p ON p.provider_thread_id = a.provider_thread_id AND p.thread_id = a.thread_id
                 CROSS JOIN {nt} t ON t.thread_id = p.thread_id
                 CROSS JOIN {nn} root ON root.node_id = a.root_node_id
                   AND root.thread_id = a.thread_id AND root.provider_thread_id = a.provider_thread_id AND root.kind = 'root_turn'
                 WHERE a.status IN ('running', 'completed', 'failed', 'interrupted', 'cancelled', 'superseded')
                   AND (json_extract({aj}, '$.nativeThreadId') IN (SELECT value FROM json_each(?))
                     OR lower(json_extract({aj}, '$.nativeThreadId')) IN (SELECT value FROM json_each(?)))
                   AND t.deleted_at IS NULL AND {strong}",
                instance("p")
            );
            if let Ok(mut stmt) = conn.prepare(&history)
                && let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(args.iter()), |r| {
                    Ok((
                        row_text(r, 0),
                        row_text(r, 1),
                        row_text(r, 2),
                        row_text(r, 3),
                        row_text(r, 4),
                        None,
                        None,
                        true,
                    ))
                })
            {
                for row in rows.flatten() {
                    add(row, &mut facts, &mut conflicts);
                }
            }
        }
        ownership_read = true;
        if antigravity && historical_ownership {
            completed_stores.insert(store.clone());
        }
        // Lineage: child thread forked from a parent's `subagent` node.
        if has_nodes {
            let scols = table_columns(&conn, ns);
            let has_tasks =
                ["subagent_id", "thread_id", "child_thread_id", "origin"].iter().all(|c| scols.contains(*c));
            let threads: Vec<String> = {
                let mut t: Vec<String> = facts.values().map(|f| f.thread_id.clone()).collect();
                t.sort();
                t.dedup();
                t
            };
            let mut links: HashMap<String, (String, String, String)> = HashMap::new();
            let mut conflicting: HashSet<String> = HashSet::new();
            for chunk in threads.chunks(QUERY_CHUNK_SIZE) {
                let tj = json("t");
                let tasks_join = if has_tasks {
                    format!("LEFT JOIN {ns} task ON task.subagent_id = n.node_id")
                } else {
                    String::new()
                };
                let tasks_filter = if has_tasks {
                    "AND (task.subagent_id IS NULL OR (task.thread_id = n.thread_id AND task.child_thread_id = cp.thread_id))
                     AND (initial.provider_thread_id IS NOT NULL OR (n.provider_thread_id IS NULL AND task.origin = 'app_owned' AND task.child_thread_id = cp.thread_id))"
                        .to_string()
                } else {
                    "AND initial.provider_thread_id IS NOT NULL".to_string()
                };
                let sql = format!(
                    "SELECT cp.thread_id, pp.thread_id, pp.driver, {}, {}
                     FROM {np} cp CROSS JOIN {nt} t ON cp.thread_id = t.thread_id
                     CROSS JOIN {nn} n ON n.node_id = json_extract({tj}, '$.forkedFrom.nodeId')
                       AND n.kind = 'subagent' AND n.thread_id = json_extract({tj}, '$.lineage.parentThreadId')
                     LEFT JOIN {np} initial ON initial.provider_thread_id = n.provider_thread_id AND initial.thread_id = cp.thread_id
                     {tasks_join}
                     JOIN {nn} root ON root.node_id = n.root_node_id AND root.kind = 'root_turn' AND root.thread_id = n.thread_id
                     JOIN {np} pp ON pp.provider_thread_id = root.provider_thread_id AND pp.thread_id = n.thread_id
                     JOIN {nt} parent ON parent.thread_id = pp.thread_id
                     WHERE t.deleted_at IS NULL AND parent.deleted_at IS NULL {tasks_filter}
                       AND json_extract({tj}, '$.lineage.relationshipToParent') = 'subagent'
                       AND json_extract({tj}, '$.forkedFrom.type') = 'node'
                       AND {} = cp.driver AND {} = 'strong' AND {} = pp.driver AND {} = 'strong'
                       AND cp.thread_id IN ({})",
                    instance("pp"),
                    native("pp", "nativeId"),
                    native("cp", "driver"),
                    native("cp", "strength"),
                    native("pp", "driver"),
                    native("pp", "strength"),
                    vec!["?"; chunk.len()].join(",")
                );
                let Ok(mut stmt) = conn.prepare(&sql) else { continue };
                let Ok(rows) = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((row_text(r, 0), row_text(r, 1), row_text(r, 2), row_text(r, 3), row_text(r, 4)))
                }) else {
                    continue;
                };
                for (child, parent_thread, driver, inst, pid) in rows.flatten() {
                    let Some(client) = client_of(&driver, &inst) else { continue };
                    let parent_native = native_accounting_id(client, &pid);
                    if parent_native.is_empty() || child == parent_thread {
                        continue;
                    }
                    let link = (parent_thread, client.to_string(), parent_native);
                    match links.get(&child) {
                        Some(previous) if *previous != link => {
                            conflicting.insert(child);
                        }
                        Some(_) => {}
                        None => {
                            links.insert(child, link);
                        }
                    }
                }
            }
            for fact in facts.values_mut() {
                if conflicting.contains(&fact.thread_id) {
                    continue;
                }
                if let Some((pt, pc, pn)) = links.get(&fact.thread_id) {
                    fact.parent_thread_id.clone_from(pt);
                    fact.parent_client.clone_from(pc);
                    fact.parent_native_id.clone_from(pn);
                }
            }
        }
        for key in conflicts {
            out.remove(&key);
            ambiguous.insert(key);
        }
        for (key, fact) in facts {
            if ambiguous.contains(&key) {
                continue;
            }
            match out.get(&key) {
                Some(prev) if prev.thread_id != fact.thread_id => {
                    out.remove(&key);
                    ambiguous.insert(key);
                }
                Some(prev) => {
                    let (title, title_store) = if prev.title_store.is_some() {
                        (prev.title.clone(), prev.title_store.clone())
                    } else {
                        (fact.title.clone(), fact.title_store.clone())
                    };
                    let merged = Fact { title, title_store, context: prev.context.or(fact.context), ..fact };
                    out.insert(key, merged);
                }
                None => {
                    out.insert(key, fact);
                }
            }
        }
    }
    RelationResult {
        facts: if retryable { HashMap::new() } else { out },
        ambiguous,
        completed_stores,
        ownership_complete: ownership_read && !ownership_incomplete,
        retryable,
    }
}

/// The native ids a session can be known by in T3 (`candidates`).
fn session_candidates(s: &tm_core::usage::Session) -> Vec<String> {
    if s.client != "codex" {
        return Some(native_accounting_id(&s.client, &s.session_id)).filter(|i| !i.is_empty()).into_iter().collect();
    }
    if !s.meta.native_session_id.is_empty() {
        return Some(native_accounting_id("codex", &s.meta.native_session_id))
            .filter(|i| !i.is_empty())
            .into_iter()
            .collect();
    }
    let uuid = regex::Regex::new(r"(?i)[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}").expect("regex");
    let found: HashSet<String> = uuid.find_iter(&s.session_id).map(|m| m.as_str().to_lowercase()).collect();
    if found.len() > 1 {
        return Vec::new();
    }
    let mut out: Vec<String> = super::thread_id_candidates(&s.session_id)
        .iter()
        .map(|c| native_accounting_id("codex", c))
        .filter(|c| !c.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `applyT3SessionParents`: T3 thread ids, and a parent link (`t3ParentLink`)
/// for every child whose parent thread names a collected session. Native
/// links (Codex reviews, the scan's own parents) take precedence.
pub fn apply_t3_session_parents(summary: &mut UsageSummary, roots: &Roots) {
    if db_paths(&roots.t3_home).is_empty() {
        return;
    }
    let mut native: HashSet<String> = HashSet::new();
    let periods = [&summary.today, &summary.month, &summary.all_time];
    for period in periods {
        for s in period.sessions.values().filter(|s| supports_client(&s.client) && !s.session_id.is_empty()) {
            native.extend(session_candidates(s));
        }
    }
    if native.is_empty() {
        return;
    }
    let facts = read_t3_relations(roots, &native, false);
    if facts.is_empty() {
        return;
    }
    let link_of = |s: &tm_core::usage::Session| -> Option<Fact> {
        let matches: Vec<&Fact> =
            session_candidates(s).iter().filter_map(|id| facts.get(&format!("{}:{id}", s.client))).collect();
        let first = matches.first()?;
        matches.iter().all(|f| f.thread_id == first.thread_id).then(|| (*first).clone())
    };
    for period in [&mut summary.today, &mut summary.month, &mut summary.all_time] {
        // Parent indexes: native ids and T3 threads of this period's sessions.
        let mut by_native: HashMap<String, (String, String)> = HashMap::new();
        let mut by_thread: HashMap<String, (String, String)> = HashMap::new();
        let mut links: Vec<(String, Fact)> = Vec::new();
        for (key, s) in &period.sessions {
            if !supports_client(&s.client) {
                continue;
            }
            for id in session_candidates(s) {
                by_native.entry(format!("{}:{id}", s.client)).or_insert((s.client.clone(), s.session_id.clone()));
            }
            if let Some(fact) = link_of(s) {
                by_thread.entry(fact.thread_id.clone()).or_insert((s.client.clone(), s.session_id.clone()));
                links.push((key.clone(), fact));
            }
        }
        for (key, fact) in links {
            let parent = by_native
                .get(&format!("{}:{}", fact.parent_client, fact.parent_native_id))
                .or_else(|| by_thread.get(&fact.parent_thread_id))
                .cloned();
            let Some(s) = period.sessions.get_mut(&key) else { continue };
            s.meta.t3_thread_id.clone_from(&fact.thread_id);
            if fact.parent_native_id.is_empty() || (!s.meta.parent_session_id.is_empty() && !s.meta.t3_parent_link) {
                continue;
            }
            let Some((parent_client, parent_id)) = parent else { continue };
            if parent_client == s.client && parent_id == s.session_id {
                continue;
            }
            s.meta.parent_session_id = parent_id;
            s.meta.parent_client = if parent_client != s.client { parent_client } else { String::new() };
            s.meta.t3_parent_link = true;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_parent_links() {
        let home = std::env::temp_dir().join(format!("tm-t3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let dir = home.join(".t3/userdata");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = rusqlite::Connection::open(dir.join("statev2.sqlite")).unwrap();
        let p = |native: &str, driver: &str| {
            format!(r#"{{"nativeThreadRef":{{"nativeId":"{native}","driver":"{driver}","strength":"strong"}}}}"#)
        };
        conn.execute_batch(&format!(
            r#"CREATE TABLE orchestration_v2_projection_threads (thread_id TEXT, title TEXT, deleted_at TEXT, payload_json TEXT, updated_at TEXT);
               CREATE TABLE orchestration_v2_projection_provider_threads (provider_thread_id TEXT, thread_id TEXT, driver TEXT, payload_json TEXT);
               CREATE TABLE orchestration_v2_projection_nodes (node_id TEXT, thread_id TEXT, root_node_id TEXT, kind TEXT, provider_thread_id TEXT);
               INSERT INTO orchestration_v2_projection_threads VALUES ('T1', 'Parent work', NULL, '{{}}', '2');
               INSERT INTO orchestration_v2_projection_threads VALUES ('T2', 'Child', NULL, '{{"lineage":{{"parentThreadId":"T1","relationshipToParent":"subagent"}},"forkedFrom":{{"type":"node","nodeId":"N2"}}}}', '1');
               INSERT INTO orchestration_v2_projection_provider_threads VALUES ('P1', 'T1', 'claudeAgent', '{}');
               INSERT INTO orchestration_v2_projection_provider_threads VALUES ('P2', 'T2', 'claudeAgent', '{}');
               INSERT INTO orchestration_v2_projection_nodes VALUES ('R1', 'T1', 'R1', 'root_turn', 'P1');
               INSERT INTO orchestration_v2_projection_nodes VALUES ('N2', 'T1', 'R1', 'subagent', 'P2');"#,
            p("parent-id", "claudeAgent"),
            p("child-id", "claudeAgent")
        ))
        .unwrap();
        drop(conn);
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let ids: HashSet<String> = ["parent-id".to_string()].into_iter().collect();
        let titles = read_t3_titles(&roots, "claudeAgent", &ids, |i| vec![i.to_string()], clean_t3_title);
        assert_eq!(titles["parent-id"], "Parent work");
        let mut summary = UsageSummary::default();
        for id in ["parent-id", "child-id"] {
            summary.month.sessions.insert(
                format!("claude:{id}"),
                tm_core::usage::Session { client: "claude".into(), session_id: id.into(), ..Default::default() },
            );
        }
        apply_t3_session_parents(&mut summary, &roots);
        let child = &summary.month.sessions["claude:child-id"];
        assert_eq!(child.meta.parent_session_id, "parent-id");
        assert!(child.meta.t3_parent_link);
        assert_eq!(child.meta.t3_thread_id, "T2");
        let _ = std::fs::remove_dir_all(&home);
    }
}
