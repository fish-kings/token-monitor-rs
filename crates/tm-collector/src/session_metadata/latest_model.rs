//! The model of a session's last reply, for every tool whose resolver does
//! not say it on the way. Upstream has it for Claude, Codex and Grok only.
//!
//! The scan reports what each model used, not when. With one model there is
//! nothing to find out; for the others the last reply is looked up in the
//! tool's own records, newest first: a transcript is read from its end, a
//! database by its session index. A reply counts when it reports usage, so an
//! error without any does not; neither do compactions, subagents, or a switch
//! of model that nothing answered yet.
//!
//! A name is only taken over when it is one of the session's models as the
//! scan spells them ([`settle`]): any other would be listed as one more model.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::slice::from_ref;
use std::sync::{Mutex, OnceLock};

use rusqlite::Connection;
use serde_json::Value;
use tm_core::usage::{Period, Session, normalize_latest_model};
use tm_core::{PeriodKind, UsageSummary};

use super::common::{db_stamp, find_session_files, json_num, open_ro};
use super::{Ctx, Due, antigravity, buddy, opencode, providers};

/// How much of a transcript is read at a time.
const CHUNK_BYTES: u64 = 256 * 1024;

/// The clients whose resolver states the latest model itself, spelled as the
/// scan spells it.
pub fn is_stated(client: &str) -> bool {
    matches!(client, "claude" | "codex" | "grok")
}

/// The session's models with usage.
fn used_models(session: &Session) -> Vec<&str> {
    session.models.iter().filter(|(_, totals)| totals.tokens > 0).map(|(model, _)| model.as_str()).collect()
}

/// The session's model when it has just one. `unknown` is the scan's word for
/// usage without a model.
fn only_model(session: &Session) -> Option<&str> {
    match used_models(session)[..] {
        [model] if model != "unknown" => Some(model),
        _ => None,
    }
}

/// The sessions whose last model has to be looked up: several models in one
/// of the periods.
pub fn undecided(summary: &UsageSummary) -> HashSet<String> {
    [&summary.today, &summary.month, &summary.all_time]
        .into_iter()
        .flat_map(|period| &period.sessions)
        .filter(|(_, s)| !s.archived && !is_stated(&s.client) && used_models(s).len() > 1)
        .map(|(key, _)| key.clone())
        .collect()
}

/// Names the session's latest model: its only one, or the one the last reply
/// (`reply`, as the tool writes it) came from.
pub fn settle(session: &mut Session, reply: Option<&str>) {
    if session.archived || is_stated(&session.client) {
        return;
    }
    let model = only_model(session).or_else(|| spelled_as(reply?, &session.client, &used_models(session)));
    if let Some(model) = model.map(str::to_string) {
        session.meta.latest_model = Some(model);
    }
}

/// For the sessions no record answered: a period that reaches up to the last
/// use and lists one model names the last one.
pub fn infer(summary: &mut UsageSummary, undecided: &HashSet<String>) {
    let missing = |period: &Period, key: &str| period.sessions.get(key).is_some_and(|s| s.meta.latest_model.is_none());
    for key in undecided {
        if !missing(&summary.month, key) && !missing(&summary.all_time, key) {
            continue;
        }
        let today = summary.today.sessions.get(key);
        let past = summary.ranges.iter().filter(|(kind, _)| **kind != PeriodKind::Yesterday || today.is_none());
        let model = today
            .into_iter()
            .chain(past.filter_map(|(_, period)| period.sessions.get(key)))
            .chain(summary.month.sessions.get(key))
            .find_map(only_model)
            .map(str::to_string);
        let Some(model) = model else { continue };
        for period in [&mut summary.month, &mut summary.all_time] {
            if let Some(session) = period.sessions.get_mut(key)
                && session.meta.latest_model.is_none()
                && session.models.contains_key(&model)
            {
                session.meta.latest_model = Some(model.clone());
            }
        }
    }
}

/// The one of `models` that `reply` is, which the scan may spell without the
/// date, or with dashes for dots.
fn spelled_as<'a>(reply: &str, client: &str, models: &[&'a str]) -> Option<&'a str> {
    let reply = normalize_latest_model(reply, client)?;
    if let Some(model) = models.iter().find(|model| **model == reply) {
        return Some(*model);
    }
    let plain = plain_name(&reply);
    let mut same = models.iter().filter(|model| plain_name(model) == plain);
    same.next().filter(|_| same.next().is_none()).copied()
}

/// What stays the same in every spelling of a (lowercase) model name: no
/// `kimi-code/`, `[1m]` or `-20260401`, and dashes between the words.
fn plain_name(model: &str) -> String {
    let model = model.strip_prefix("kimi-code/").or_else(|| model.strip_prefix("custom:")).unwrap_or(model);
    let mut plain = String::with_capacity(model.len());
    let mut bracket = false;
    for c in model.chars() {
        match c {
            '[' => bracket = true,
            ']' => bracket = false,
            _ if bracket => {}
            '.' | '-' | ' ' if plain.is_empty() || plain.ends_with('-') => {}
            '.' | '-' | ' ' => plain.push('-'),
            _ => plain.push(c),
        }
    }
    let name = plain.trim_end_matches('-');
    let dated = |date: &str| date.len() == 8 && date.bytes().all(|b| b.is_ascii_digit());
    name.rsplit_once('-').filter(|(_, date)| dated(date)).map_or(name, |(name, _)| name).to_string()
}

/// The model of the last reply of each session, as the tool writes it, by
/// session key. `files` keeps where a session's records were found.
pub fn read(
    ctx: &Ctx<'_>,
    client: &str,
    sessions: &[Due],
    files: &mut HashMap<String, PathBuf>,
) -> HashMap<String, String> {
    if sessions.is_empty() {
        return HashMap::new();
    }
    let home = ctx.home;
    match client {
        "opencode" => return from_databases(&opencode::db_paths(home), sessions, opencode::latest_model),
        "kilo" => return from_databases(&opencode::kilo_db_paths(home), sessions, opencode::latest_model),
        "mimo" => return from_databases(&opencode::mimo_db_paths(home), sessions, opencode::latest_model),
        "zcode" => return from_databases(&[providers::zcode_db(home)], sessions, providers::zcode_latest_model),
        "devin" => return from_databases(&providers::devin_db_paths(home), sessions, providers::devin_latest_model),
        _ => locate(ctx, client, sessions, files),
    }
    let found = sessions.iter().filter_map(|due| Some((due, files.get(&due.0)?)));
    let reply: fn(&Value) -> Option<&str> = match client {
        // One database per conversation.
        "antigravity" => {
            let ask = |(due, path)| from_databases(from_ref(path), from_ref(due), antigravity::latest_model);
            return found.flat_map(ask).collect();
        }
        "omp" | "pi" | "senpi" => pi_reply,
        "codebuddy" | "workbuddy" => buddy::reply_model,
        "droid" => droid_reply,
        "kimi" => kimi_reply,
        _ => return HashMap::new(),
    };
    let ask =
        |(due, path): (&Due, &PathBuf)| Some((due.0.clone(), cached(path, "", || last_answer(path, reply).ok())?));
    found.filter_map(ask).collect()
}

/// Finds the records of the sessions that have none yet, in one walk.
fn locate(ctx: &Ctx<'_>, client: &str, sessions: &[Due], files: &mut HashMap<String, PathBuf>) {
    let missing: Vec<&Due> =
        sessions.iter().filter(|(key, _, _)| !files.get(key).is_some_and(|path| path.is_file())).collect();
    if missing.is_empty() {
        return;
    }
    let ids: HashSet<String> = missing.iter().map(|(_, id, _)| id.clone()).collect();
    let pi_files = |folder: &str| {
        let ids: BTreeSet<String> = ids.iter().cloned().collect();
        crate::archive::find_omp_session_files(&ctx.home.join(folder), &ids).into_iter().collect()
    };
    let named_files = |folders: &[&str]| {
        let mut found = HashMap::new();
        for folder in folders.iter().rev() {
            found.extend(find_session_files(&ctx.home.join(folder), &ids));
        }
        found
    };
    let found: HashMap<String, PathBuf> = match client {
        "omp" => pi_files(".omp/agent/sessions"),
        "pi" => pi_files(".pi/agent/sessions"),
        "senpi" => pi_files(".senpi/agent/sessions"),
        "codebuddy" => named_files(&[".codebuddy/projects"]),
        "workbuddy" => named_files(&[".workbuddy/projects", ".workbuddy-ai/projects"]),
        "droid" => named_files(&[".factory/sessions"]),
        // Subagents write beside `main`, into the same session's usage.
        "kimi" => providers::kimi_session_files(ctx.home, "agents/main/wire.jsonl", |id| ids.contains(id)),
        "antigravity" => ids
            .iter()
            .filter_map(|id| Some((id.clone(), antigravity::conversation_db(ctx.home, &ctx.roots.t3_home, id, &[])?)))
            .collect(),
        _ => HashMap::new(),
    };
    for (key, id, _) in missing {
        if let Some(path) = found.get(id) {
            files.insert(key.clone(), path.clone());
        }
    }
}

/// `read`'s answer for `id` in `source`, asked again once the file changed.
/// `None` from `read` is a failure, which is not kept.
fn cached(source: &Path, id: &str, read: impl FnOnce() -> Option<Option<String>>) -> Option<String> {
    type Answers = HashMap<(PathBuf, String), (String, Option<String>)>;
    static CACHE: OnceLock<Mutex<Answers>> = OnceLock::new();
    let stamp = db_stamp(source);
    if stamp.is_empty() {
        return None;
    }
    let key = (source.to_path_buf(), id.to_string());
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, model)) = cache.get(&key).filter(|(known, _)| *known == stamp) {
        return model.clone();
    }
    let model = read()?;
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(key, (stamp, model.clone()));
    model
}

/// Asks the databases in turn until one knows the session.
fn from_databases(
    databases: &[PathBuf],
    sessions: &[Due],
    latest: impl Fn(&Connection, &str) -> rusqlite::Result<Option<String>>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for database in databases {
        let mut conn = None;
        for (key, id, _) in sessions {
            if out.contains_key(key) {
                continue;
            }
            let model = cached(database, id, || {
                if conn.is_none() {
                    conn = open_ro(database);
                }
                latest(conn.as_ref()?, id).ok()
            });
            if let Some(model) = model {
                out.insert(key.clone(), model);
            }
        }
    }
    out
}

/// What `answer` says about the last record of a JSONL file it answers at all,
/// reading from the end.
fn last_answer(path: &Path, answer: impl Fn(&Value) -> Option<&str>) -> std::io::Result<Option<String>> {
    let parsed = |line: &[u8]| {
        let record = serde_json::from_slice::<Value>(line.trim_ascii()).ok()?;
        answer(&record).map(str::to_string)
    };
    let mut file = std::fs::File::open(path)?;
    let mut start = file.metadata()?.len();
    // The part of a line whose beginning is still to be read.
    let mut rest: Vec<u8> = Vec::new();
    while start > 0 {
        let size = CHUNK_BYTES.max(rest.len() as u64).min(start);
        start -= size;
        file.seek(SeekFrom::Start(start))?;
        let mut bytes = vec![0; size as usize];
        file.read_exact(&mut bytes)?;
        bytes.append(&mut rest);
        let mut end = bytes.len();
        while let Some(at) = bytes[..end].iter().rposition(|b| *b == b'\n') {
            if let Some(found) = parsed(&bytes[at + 1..end]) {
                return Ok(Some(found));
            }
            end = at;
        }
        bytes.truncate(end);
        rest = bytes;
    }
    Ok(parsed(&rest))
}

/// A model's name, unless there is none.
pub(super) fn model_name(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty() && *name != "<synthetic>")
}

fn has_tokens(usage: Option<&Value>, fields: &[&str]) -> bool {
    usage.is_some_and(|usage| fields.iter().any(|field| json_num(usage.get(*field)) > 0.0))
}

/// Pi, OMP and Senpi: the usage of compactions, summaries and tools is in
/// records of other kinds, that of subagents in files of their own.
fn pi_reply(record: &Value) -> Option<&str> {
    let message = record.get("message").filter(|_| record.get("type").and_then(Value::as_str) == Some("message"))?;
    let reply = message.get("role").and_then(Value::as_str) == Some("assistant")
        && has_tokens(message.get("usage"), &["input", "output", "cacheRead", "cacheWrite"]);
    model_name(message.get("model")).filter(|_| reply)
}

/// Droid keeps the usage per session, not per reply.
fn droid_reply(record: &Value) -> Option<&str> {
    let message = record.get("message").filter(|_| record.get("type").and_then(Value::as_str) == Some("message"))?;
    let reply = message.get("role").and_then(Value::as_str) == Some("assistant")
        && message.get("content").and_then(Value::as_array).is_some_and(|content| !content.is_empty());
    model_name(message.get("modelId")).filter(|_| reply)
}

/// Kimi writes the usage of a turn on its own; that of other scopes is not
/// counted by the scan.
fn kimi_reply(record: &Value) -> Option<&str> {
    let turn = record.get("type").and_then(Value::as_str) == Some("usage.record")
        && record.get("usageScope").and_then(Value::as_str) == Some("turn")
        && has_tokens(record.get("usage"), &["inputOther", "output", "inputCacheRead", "inputCacheCreation"]);
    model_name(record.get("model")).filter(|_| turn)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tm_core::usage::Totals;

    use super::super::{Roots, SessionMetadataHook};
    use super::*;

    const NOW: i64 = 1_797_000_000_000;

    fn temp_home(name: &str) -> PathBuf {
        let home = std::env::temp_dir().join(format!("tm-latest-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(&home).unwrap();
        home
    }

    fn write(home: &Path, path: &str, lines: &[Value]) {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, lines.iter().map(|line| format!("{line}\n")).collect::<String>()).unwrap();
    }

    fn database(home: &Path, path: &str, schema: &str) -> Connection {
        let path = home.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(schema).unwrap();
        conn
    }

    fn session(client: &str, id: &str, models: &[&str]) -> Session {
        let used = Totals { tokens: 10, ..Default::default() };
        Session {
            client: client.into(),
            session_id: id.into(),
            totals: used.clone(),
            last_active_ms: Some(NOW - 90 * 86_400_000),
            models: models.iter().map(|model| (model.to_string(), used.clone())).collect(),
            ..Default::default()
        }
    }

    fn hook(home: &Path) -> SessionMetadataHook {
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        SessionMetadataHook::with_home(Some(roots), home.to_path_buf())
    }

    /// What the hook names the last model of one session with these models.
    fn latest(home: &Path, client: &str, id: &str, models: &[&str]) -> Option<String> {
        let mut summary = UsageSummary::default();
        let key = format!("{client}:{id}");
        summary.all_time.sessions.insert(key.clone(), session(client, id, models));
        hook(home).apply(&mut summary, NOW, true);
        summary.all_time.sessions[&key].meta.latest_model.clone()
    }

    fn is(model: &str) -> Option<String> {
        Some(model.to_string())
    }

    #[test]
    fn names_are_taken_over_as_the_scan_spells_them() {
        let of = |reply: &str, client: &str, models: &[&'static str]| spelled_as(reply, client, models);
        assert_eq!(of("GLM-5.3", "omp", &["glm-5.3", "swe-2"]), Some("glm-5.3"));
        assert_eq!(of("claude-opus-4.5-20251101", "opencode", &["claude-opus-4-5", "b"]), Some("claude-opus-4-5"));
        assert_eq!(of("kimi-code/k3", "kimi", &["k3", "k2"]), Some("k3"));
        assert_eq!(of("custom:GLM-5.3-[Z.AI]-0", "droid", &["glm-5-3-0", "b"]), Some("glm-5-3-0"));
        assert_eq!(
            of("us.anthropic.claude-x-20260401[1m]", "droid", &["us-anthropic-claude-x"]),
            Some("us-anthropic-claude-x")
        );
        assert_eq!(of("m[1m]", "omp", &["m", "m[1m]"]), Some("m[1m]"), "the exact name comes first");
        assert_eq!(of("m.1", "omp", &["m-1", "m-1[1m]"]), None, "two that fit are none");
        assert_eq!(of("other", "omp", &["a", "b"]), None);
        assert_eq!(of("", "omp", &["a", "b"]), None);
    }

    #[test]
    fn one_model_needs_no_record() {
        let home = temp_home("one");
        for client in ["hermes", "opencode", "gemini", "droid", "omp"] {
            assert_eq!(latest(&home, client, "s1", &["only-model"]), is("only-model"), "{client}");
        }
        assert_eq!(latest(&home, "gemini", "s1", &["a", "b"]), None);
        assert_eq!(latest(&home, "hermes", "s1", &["unknown"]), None, "usage without a model");
        assert_eq!(latest(&home, "claude", "s1", &["claude-a"]), None, "Claude's own reader decides");
        // A model the scan lists without usage is not one the session used.
        let mut summary = UsageSummary::default();
        let mut s = session("hermes", "s1", &["a", "b"]);
        s.models.get_mut("b").unwrap().tokens = 0;
        summary.today.sessions.insert("hermes:s1".into(), s);
        // What the archive kept is not touched.
        let mut old = session("hermes", "s2", &["a"]);
        old.archived = true;
        old.meta.latest_model = is("kept");
        summary.today.sessions.insert("hermes:s2".into(), old);
        hook(&home).apply(&mut summary, NOW, true);
        assert_eq!(summary.today.sessions["hermes:s1"].meta.latest_model, is("a"));
        assert_eq!(summary.today.sessions["hermes:s2"].meta.latest_model, is("kept"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn today_tells_the_longer_periods() {
        let home = temp_home("infer");
        let key = "gemini:s1".to_string();
        let mut summary = UsageSummary::default();
        summary.today.sessions.insert(key.clone(), session("gemini", "s1", &["b"]));
        summary.month.sessions.insert(key.clone(), session("gemini", "s1", &["a", "b"]));
        summary.all_time.sessions.insert(key.clone(), session("gemini", "s1", &["a", "b", "c"]));
        // Yesterday says nothing about a session used today.
        summary
            .ranges
            .entry(PeriodKind::Yesterday)
            .or_default()
            .sessions
            .insert(key.clone(), session("gemini", "s1", &["a"]));
        hook(&home).apply(&mut summary, NOW, true);
        for period in [&summary.today, &summary.month, &summary.all_time] {
            assert_eq!(period.sessions[&key].meta.latest_model, is("b"));
        }
        // Without today, a day with two models leaves the month undecided.
        summary.today.sessions.clear();
        summary.month.sessions.insert(key.clone(), session("gemini", "s1", &["a", "b"]));
        summary.ranges.clear();
        hook(&home).apply(&mut summary, NOW, true);
        assert_eq!(summary.month.sessions[&key].meta.latest_model, None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_second_model_is_looked_up_when_it_appears() {
        let home = temp_home("second");
        let reply =
            |model: &str| json!({"type":"message","message":{"role":"assistant","model":model,"usage":{"input":5}}});
        let head = json!({"type":"session","id":"s1"});
        let path = ".omp/agent/sessions/-tmp-x/2026-12-18T10-00-00-000Z_s1.jsonl";
        write(&home, path, &[head.clone(), reply("a")]);
        let hook = hook(&home);
        let run = |models: &[&str], full: bool| {
            let mut summary = UsageSummary::default();
            summary.month.sessions.insert("omp:s1".into(), session("omp", "s1", models));
            hook.apply(&mut summary, NOW, full);
            summary.month.sessions["omp:s1"].meta.latest_model.clone()
        };
        assert_eq!(run(&["a"], true), is("a"));
        write(&home, path, &[head.clone(), reply("a"), reply("b")]);
        assert_eq!(run(&["a", "b"], false), is("b"), "the same last use, but more to decide");
        // Records that went away do not take the model with them.
        std::fs::remove_dir_all(home.join(".omp")).unwrap();
        assert_eq!(run(&["a", "b"], false), is("b"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn records_are_read_from_the_end() {
        let home = temp_home("tail");
        let path = home.join("t.jsonl");
        let read = |text: &[u8]| {
            std::fs::write(&path, text).unwrap();
            last_answer(&path, |record| record.get("model").and_then(Value::as_str)).unwrap()
        };
        assert_eq!(read(b""), None);
        assert_eq!(read(b"{\"model\":\"a\"}"), is("a"), "the first line, without an end");
        assert_eq!(read(b"{\"model\":\"a\"}\n{\"model\":\"b\"}\r\n\n{\"mod"), is("b"), "a line cut short is skipped");
        assert_eq!(read(b"\xff\xfe\n{\"model\":1}\nnull\n"), None);
        // Lines longer than what is read at a time, and one across the cut.
        let long = "x".repeat(CHUNK_BYTES as usize * 3);
        assert_eq!(read(format!("{{\"model\":\"a\"}}\n{{\"pad\":\"{long}\"}}\n").as_bytes()), is("a"));
        assert_eq!(read(format!("{{\"model\":\"a\"}}\n{{\"pad\":\"{long}\",\"model\":\"b\"}}\n").as_bytes()), is("b"));
        for pad in CHUNK_BYTES as usize - 20..CHUNK_BYTES as usize + 4 {
            let text = format!("{{\"model\":\"a\"}}\n{{\"pad\":\"{}\"}}", "x".repeat(pad - 10));
            assert_eq!(read(text.as_bytes()), is("a"), "{pad}");
        }
        assert_eq!(model_name(Some(&json!("<synthetic>"))), None);
        assert_eq!(model_name(Some(&json!("  "))), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn pi_forms_name_the_last_reply_with_usage() {
        let home = temp_home("pi");
        let reply = |model: &str, tokens: u64, stop: &str| {
            json!({"type":"message","message":{"role":"assistant","model":model,"stopReason":stop,
                "usage":{"input":tokens,"output":0,"cacheRead":0,"cacheWrite":0}}})
        };
        for (client, folder) in [("omp", ".omp"), ("pi", ".pi"), ("senpi", ".senpi")] {
            let file = |id: &str, lines: &[Value]| {
                let mut all = vec![json!({"type":"session","id":id})];
                all.extend_from_slice(lines);
                write(&home, &format!("{folder}/agent/sessions/-tmp-x/2026-12-18T10-00-00-000Z_{id}.jsonl"), &all);
            };
            file("back", &[reply("A", 5, "stop"), reply("b", 5, "stop"), reply("A", 5, "stop")]);
            file(
                "tail",
                &[
                    reply("a", 5, "stop"),
                    reply("b", 5, "toolUse"),
                    reply("c", 0, "error"),
                    json!({"type":"compaction","model":"a","usage":{"input":9}}),
                    json!({"type":"message","message":{"role":"toolResult","model":"a","usage":{"input":9}}}),
                    json!({"type":"model_change","model":"p/a"}),
                ],
            );
            file("other", &[reply("nowhere", 5, "stop")]);
            assert_eq!(latest(&home, client, "back", &["a", "b"]), is("a"), "{client}");
            assert_eq!(latest(&home, client, "tail", &["a", "b", "c"]), is("b"), "{client}");
            assert_eq!(latest(&home, client, "other", &["a", "b"]), None, "a name the scan does not have");
            assert_eq!(latest(&home, client, "gone", &["a", "b"]), None);
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn buddies_name_the_last_reply_with_usage() {
        let home = temp_home("buddy");
        let record = |kind: &str, provider: Value| json!({"type":kind,"role":"assistant","providerData":provider});
        let usage = json!({"inputTokens":5,"outputTokens":1,"totalTokens":6});
        let reply = |kind: &str, model: &str| record(kind, json!({"model":model,"usage":usage}));
        for (client, folder) in
            [("codebuddy", ".codebuddy"), ("workbuddy", ".workbuddy"), ("workbuddy", ".workbuddy-ai")]
        {
            let file = |id: &str, lines: &[Value]| write(&home, &format!("{folder}/projects/-tmp-x/{id}.jsonl"), lines);
            file(
                "s1",
                &[
                    reply("message", "a"),
                    reply("function_call", "Kimi-K3"),
                    record("message", json!({"error":"x","skipRun":true})),
                    record("message", json!({"model":"a","usage":usage,"isSummary":true})),
                    json!({"type":"message","role":"user","providerData":{"model":"a"}}),
                ],
            );
            file("s2", &[reply("message", "b"), record("message", json!({"requestModelId":"a","usage":usage}))]);
            assert_eq!(latest(&home, client, "s1", &["a", "kimi-k3"]), is("kimi-k3"), "{folder}");
            assert_eq!(latest(&home, client, "s2", &["a", "b"]), is("a"), "{folder}");
            std::fs::remove_dir_all(home.join(folder)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn droid_names_the_last_message_with_a_model() {
        let home = temp_home("droid");
        let reply = |model: &str, content: Value| json!({"type":"message","message":{"role":"assistant","modelId":model,"content":content}});
        let said = json!([{"type":"text","text":"x"}]);
        write(
            &home,
            ".factory/sessions/-tmp-x/s1.jsonl",
            &[
                json!({"type":"session_start","id":"s1"}),
                reply("claude-opus-5", said.clone()),
                reply("custom:GLM-5.3-[Z.AI]-0", said.clone()),
                reply("claude-opus-5", json!([])),
                json!({"type":"message","message":{"role":"user","content":said}}),
            ],
        );
        assert_eq!(latest(&home, "droid", "s1", &["claude-opus-5", "glm-5-3-0"]), is("glm-5-3-0"));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn kimi_names_the_main_agents_last_turn() {
        let home = temp_home("kimi");
        let usage = |model: &str, scope: &str, tokens: u64| json!({"type":"usage.record","model":model,"usageScope":scope,"usage":{"inputOther":tokens,"output":0}});
        let folder = ".kimi-code/sessions/wd_x/session_1";
        write(
            &home,
            &format!("{folder}/agents/main/wire.jsonl"),
            &[
                usage("kimi-code/k2", "turn", 5),
                usage("kimi-code/k3", "turn", 5),
                usage("kimi-code/k2", "session", 5),
                usage("kimi-code/k2", "turn", 0),
            ],
        );
        write(&home, &format!("{folder}/agents/agent-0/wire.jsonl"), &[usage("kimi-code/sub", "turn", 5)]);
        assert_eq!(latest(&home, "kimi", "session_1", &["k2", "k3", "sub"]), is("k3"));
        let _ = std::fs::remove_dir_all(&home);
    }

    /// `(model, agent, tokens, more)` as an OpenCode v2 or v1 reply.
    fn opencode_reply(v2: bool, model: &str, agent: &str, tokens: u64, more: Value) -> Value {
        let mut data = json!({"role":"assistant","agent":agent,"time":{"created":1},
            "tokens":{"input":tokens,"output":0,"reasoning":0,"cache":{"read":0,"write":0}}});
        match v2 {
            true => data["model"] = json!({"id":model,"providerID":"p"}),
            false => data["modelID"] = json!(model),
        }
        data.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        data
    }

    const OPENCODE_V1: &str = "CREATE TABLE session(id TEXT PRIMARY KEY, title TEXT, directory TEXT, parent_id TEXT, time_created INTEGER, time_updated INTEGER);
        CREATE TABLE message(id TEXT PRIMARY KEY, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);
        CREATE TABLE part(id TEXT PRIMARY KEY, message_id TEXT, session_id TEXT, time_created INTEGER, time_updated INTEGER, data TEXT);";

    #[test]
    fn opencode_names_the_last_reply_with_usage() {
        if std::env::var_os("XDG_DATA_HOME").is_some() || std::env::var_os("OPENCODE_DB").is_some() {
            return;
        }
        let home = temp_home("opencode");
        let conn = database(
            &home,
            ".local/share/opencode/opencode.db",
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, title TEXT, directory TEXT, parent_id TEXT, time_created INTEGER, time_updated INTEGER);
             CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, time_created INTEGER, time_updated INTEGER, data TEXT);",
        );
        let v2 = |model: &str, agent: &str, tokens: u64, more: Value| {
            ("assistant", opencode_reply(true, model, agent, tokens, more).to_string())
        };
        let put = |id: &str, rows: &[(&str, String)]| {
            conn.execute("INSERT INTO session_v2 VALUES(?,'t','/tmp/x',NULL,1,1)", [id]).unwrap();
            for (seq, (kind, data)) in rows.iter().enumerate() {
                conn.execute(
                    "INSERT INTO session_message VALUES(?,?,?,?,1,1,?)",
                    rusqlite::params![format!("{id}-{}", 100 - seq), id, kind, seq as i64, data],
                )
                .unwrap();
            }
        };
        let build = |model: &str| v2(model, "build", 5, json!({}));
        put("back", &[build("a"), build("b"), build("a")]);
        put(
            "tail",
            &[
                build("a"),
                build("Claude-Opus-4.5"),
                v2("c", "build", 0, json!({"error":{"name":"APIError"}})),
                v2("a", "compaction", 5, json!({})),
                v2("a", "title", 5, json!({})),
                ("user", json!({"model":{"id":"a"}}).to_string()),
                ("assistant", "{broken".into()),
            ],
        );
        assert_eq!(latest(&home, "opencode", "back", &["a", "b"]), is("a"));
        assert_eq!(latest(&home, "opencode", "tail", &["a", "claude-opus-4-5", "c"]), is("claude-opus-4-5"));
        assert_eq!(latest(&home, "opencode", "gone", &["a", "b"]), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn opencodes_forks_and_legacy_tables_are_read_too() {
        if std::env::var_os("XDG_DATA_HOME").is_some() || std::env::var_os("OPENCODE_DB").is_some() {
            return;
        }
        let home = temp_home("opencode-v1");
        for (client, path) in [
            ("opencode", ".local/share/opencode/opencode.db"),
            ("kilo", ".local/share/kilo/kilo.db"),
            ("mimo", ".local/share/mimocode/mimocode.db"),
            ("mimo", "Library/Application Support/orca/mimocode-hooks/shared/data/mimocode.db"),
        ] {
            let conn = database(&home, path, OPENCODE_V1);
            conn.execute("INSERT INTO session VALUES('s1','t','/tmp/x',NULL,1,1)", []).unwrap();
            let v1 = |model: &str, tokens: u64, more: Value| opencode_reply(false, model, "build", tokens, more);
            let rows = [
                v1("a", 5, json!({})),
                v1("b", 5, json!({})),
                v1("c", 0, json!({"error":{"name":"APIError"}})),
                v1("a", 5, json!({"summary":true})),
                json!({"role":"user"}),
                v1("a", 5, json!({"parentID":"m4"})),
            ];
            for (n, data) in rows.iter().enumerate() {
                conn.execute(
                    "INSERT INTO message VALUES(?,'s1',?,?,?)",
                    rusqlite::params![format!("m{n}"), n as i64, n as i64, data.to_string()],
                )
                .unwrap();
            }
            conn.execute("INSERT INTO part VALUES('p1','m4','s1',1,1,'{\"type\":\"subtask\"}')", []).unwrap();
            assert_eq!(latest(&home, client, "s1", &["a", "b", "c"]), is("b"), "{path}");
            drop(conn);
            std::fs::remove_file(home.join(path)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn zcode_and_devin_name_the_last_request_with_usage() {
        if std::env::var_os("XDG_DATA_HOME").is_some() {
            return;
        }
        let home = temp_home("zcode");
        let conn = database(
            &home,
            ".zcode/cli/db/db.sqlite",
            "CREATE TABLE session(id TEXT PRIMARY KEY, title TEXT, parent_id TEXT);
             CREATE TABLE model_usage(id TEXT PRIMARY KEY, session_id TEXT, model_id TEXT, agent TEXT, started_at INTEGER, completed_at INTEGER,
               input_tokens INTEGER, output_tokens INTEGER, reasoning_tokens INTEGER, cache_read_input_tokens INTEGER, cache_creation_input_tokens INTEGER);",
        );
        for (n, (model, agent, tokens)) in
            [("a", "main", 5), ("GLM-5.3", "main", 5), ("a", "main", 0), ("a", "compaction", 5), ("", "main", 5)]
                .iter()
                .enumerate()
        {
            conn.execute(
                "INSERT INTO model_usage VALUES(?,'s1',?,?,?,?,?,0,0,0,0)",
                rusqlite::params![format!("u{n}"), model, agent, n as i64, n as i64, tokens],
            )
            .unwrap();
        }
        assert_eq!(latest(&home, "zcode", "s1", &["a", "glm-5.3"]), is("glm-5.3"));

        let conn = database(
            &home,
            ".local/share/devin/cli/sessions.db",
            "CREATE TABLE sessions(id TEXT PRIMARY KEY, title TEXT, working_directory TEXT, model TEXT, created_at INTEGER, last_activity_at INTEGER);
             CREATE TABLE message_nodes(row_id INTEGER PRIMARY KEY, session_id TEXT, node_id INTEGER, parent_node_id INTEGER, chat_message TEXT, created_at INTEGER);
             INSERT INTO sessions VALUES('s1','t','/tmp/x','Base',1,1), ('s2','t','/tmp/x','Base',1,1);",
        );
        let put = |id: &str, role: &str, model: Option<&str>, tokens: u64| {
            let message = json!({"role":role,"metadata":{"generation_model":model,"metrics":{"input_tokens":tokens}}});
            conn.execute(
                "INSERT INTO message_nodes(session_id, chat_message) VALUES(?,?)",
                rusqlite::params![id, message.to_string()],
            )
            .unwrap();
        };
        put("s1", "assistant", Some("a"), 5);
        put("s1", "assistant", Some("SWE-2"), 5);
        put("s1", "assistant", Some("a"), 0);
        put("s1", "user", Some("a"), 5);
        conn.execute("INSERT INTO message_nodes(session_id, chat_message) VALUES('s1','{broken')", []).unwrap();
        put("s2", "assistant", Some("a"), 5);
        put("s2", "assistant", None, 5);
        assert_eq!(latest(&home, "devin", "s1", &["a", "swe-2"]), is("swe-2"));
        assert_eq!(latest(&home, "devin", "s2", &["a", "base"]), is("base"), "the session's own model");
        let bare = json!({"role":"assistant","metadata":{"generation_model":"c","num_tokens":5}});
        conn.execute("INSERT INTO message_nodes(session_id, chat_message) VALUES('s2',?)", [bare.to_string()]).unwrap();
        assert_eq!(latest(&home, "devin", "s2", &["a", "base", "c"]), is("c"), "no metrics");
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn antigravity_names_the_last_request_with_usage() {
        let home = temp_home("antigravity");
        let id = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let conn = database(
            &home,
            &format!(".gemini/antigravity/conversations/{id}.db"),
            "CREATE TABLE gen_metadata(idx INTEGER PRIMARY KEY, data BLOB);",
        );
        for (n, data) in [
            antigravity::tests::generation("gemini-4-carbon", 5),
            antigravity::tests::generation("gemini-4-hydrogen", 5),
            antigravity::tests::generation("gemini-4-carbon", 0),
            antigravity::tests::generation("", 5),
            vec![0xff; 12],
        ]
        .iter()
        .enumerate()
        {
            conn.execute("INSERT INTO gen_metadata VALUES(?,?)", rusqlite::params![n as i64, data]).unwrap();
        }
        assert_eq!(
            latest(&home, "antigravity", id, &["gemini-4-carbon", "gemini-4-hydrogen"]),
            is("gemini-4-hydrogen")
        );
        let _ = std::fs::remove_dir_all(&home);
    }
}
