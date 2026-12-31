//! DeepSeek Harness (`providers/dsh/sessionMetadata.js`, `sessionFiles.js`,
//! `paths.js`): one append-only JSONL log per session under
//! `<DSH_HOME|~/.dsh>/sessions/<encoded-cwd>/<session-id>/session(.vN).jsonl(.zstd)`,
//! the `.zstd` form a concatenation of independent frames whose torn tail
//! is skipped. The fold reads the title (`session/title`), the turn boundary
//! (`turn/start` / `turn/end`) and the context pair (`request/context` +
//! usage chunks). A changed file is re-folded in full (upstream resumes
//! append-only logs from an offset; the result is the same).

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use serde_json::Value;

use super::common::{env_nonempty, mtime_ms, should_read_context};
use super::latest_model::model_name;
use super::{Ctx, Due, ResolvedMeta};

/// `resolveDshSessionsDir`
pub fn sessions_root(home: &Path) -> PathBuf {
    env_nonempty("DSH_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".dsh")).join("sessions")
}

/// `isDshSessionLogName` → rank (`session.vN` beats `session`), `-1` = not a log.
fn log_rank(name: &str) -> i64 {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^session(?:\.v(\d+))?\.jsonl(?:\.zstd)?$").expect("regex"));
    match re.captures(name) {
        Some(c) => c.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0),
        None => -1,
    }
}

/// `dshSessionFiles`: every log two levels below the root, the preferred
/// generation of each directory first.
pub fn session_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() && depth < 2 {
                stack.push((entry.path(), depth + 1));
            } else if kind.is_file() && log_rank(&name) >= 0 {
                names.push(name);
            }
        }
        names.sort_by(|a, b| log_rank(b).cmp(&log_rank(a)).then_with(|| a.cmp(b)));
        out.extend(names.into_iter().map(|n| dir.join(n)));
    }
    out
}

/// The log's text: plain, or every complete zstd frame (a torn tail frame
/// contributes what decodes).
pub fn decode_text(path: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(path)?;
    if !path.to_string_lossy().ends_with(".jsonl.zstd") {
        return Ok(String::from_utf8_lossy(&bytes).into_owned());
    }
    let mut out = Vec::new();
    if let Ok(mut decoder) = zstd::stream::read::Decoder::new(&bytes[..]) {
        let mut buf = [0u8; 64 * 1024];
        loop {
            match decoder.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => break,
            }
        }
    }
    Ok(String::from_utf8_lossy(&out).into_owned())
}

/// Every JSON record of a log.
pub fn read_records(path: &Path) -> std::io::Result<Vec<Value>> {
    let text = decode_text(path)?;
    Ok(text.lines().filter_map(|l| serde_json::from_str::<Value>(l.trim()).ok()).collect())
}

/// `parseDshSessionHeader` (the first record) or the directory name.
fn header(records: &[Value], path: &Path) -> (String, Option<i64>, Option<String>) {
    if let Some(h) = records.first().filter(|h| h.get("type").and_then(Value::as_str) == Some("session"))
        && let Some(id) = h.get("id").and_then(Value::as_str)
    {
        return (
            id.to_string(),
            h.get("createdAt").and_then(Value::as_f64).map(|v| v as i64),
            h.get("cwd").and_then(Value::as_str).map(String::from),
        );
    }
    let dir = path.parent().and_then(Path::file_name).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (dir, None, None)
}

/// `foldDshSessionState`
#[derive(Debug, Clone, Default, PartialEq)]
pub struct DshState {
    pub title: String,
    pub context_window: u64,
    pub context_tokens: u64,
    pub turn_ended: Option<bool>,
    /// The model of the last reply with usage.
    pub latest_model: Option<String>,
}

fn positive(v: Option<&Value>) -> u64 {
    v.and_then(Value::as_f64).filter(|f| f.is_finite() && *f > 0.0).map_or(0, |f| f.round() as u64)
}

/// The model of a reply with usage, which is in the message or in the last
/// chunk that has one; attempts and compactions are records of other kinds.
fn reply_model(event: &Value) -> Option<&str> {
    let data = event.get("data").filter(|_| event.get("type").and_then(Value::as_str) == Some("assistant/message"))?;
    let chunks = data.get("stream").and_then(Value::as_array).into_iter().flatten().rev();
    let usage = std::iter::once(data.get("usage"))
        .chain(chunks.map(|entry| entry.pointer("/chunk/usage")))
        .flatten()
        .find(|usage| usage.is_object())?;
    let used = ["inputTokens", "outputTokens", "cacheReadTokens", "cacheWriteTokens"]
        .iter()
        .any(|field| positive(usage.get(*field)) > 0);
    model_name(data.pointer("/message/source/model")).filter(|_| used)
}

pub fn fold_state(records: &[Value]) -> DshState {
    let mut s = DshState::default();
    for event in records {
        if let Some(model) = reply_model(event) {
            s.latest_model = Some(model.to_string());
        }
        let data = event.get("data");
        match event.get("type").and_then(Value::as_str) {
            Some("session/title") => {
                if let Some(t) = data.and_then(|d| d.get("title")).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                    s.title = t.to_string();
                }
                continue;
            }
            Some("turn/end") => {
                s.turn_ended = Some(true);
                continue;
            }
            Some("turn/start") => {
                s.turn_ended = Some(false);
                continue;
            }
            Some("request/context") => {
                s.context_window = positive(data.and_then(|d| d.get("contextWindow")));
                s.context_tokens = 0;
                continue;
            }
            _ => {}
        }
        let chunk = data.and_then(|d| d.get("chunk"));
        if chunk.and_then(|c| c.get("type")).and_then(Value::as_str) != Some("usage") {
            continue;
        }
        let usage = chunk.and_then(|c| c.get("usage"));
        let occupied =
            positive(usage.and_then(|u| u.get("inputTokens"))) + positive(usage.and_then(|u| u.get("outputTokens")));
        if occupied > 0 {
            s.context_tokens = occupied;
        }
    }
    s
}

#[derive(Debug, Clone)]
struct Entry {
    path: PathBuf,
    created: Option<i64>,
    cwd: Option<String>,
    stamp: String,
    state: DshState,
}

fn stat_key(path: &Path) -> String {
    std::fs::metadata(path).map(|m| format!("{}:{:?}", m.len(), m.modified().ok())).unwrap_or_default()
}

/// `indexDshSessionHeaders`: session id → its preferred log.
pub fn index_sessions(root: &Path) -> HashMap<String, PathBuf> {
    let mut index = HashMap::new();
    for path in session_files(root) {
        let records = read_head(&path);
        let (id, _, _) = header(&records, &path);
        index.entry(id).or_insert(path);
    }
    index
}

fn read_head(path: &Path) -> Vec<Value> {
    // The header is the first record; decoding the head of the file is enough
    // for plain logs, the first frame for zstd ones.
    if path.to_string_lossy().ends_with(".zstd") {
        let Ok(file) = std::fs::File::open(path) else { return Vec::new() };
        let mut buf = Vec::new();
        if let Ok(d) = zstd::stream::read::Decoder::new(file) {
            let _ = d.take(64 * 1024).read_to_end(&mut buf);
        }
        return String::from_utf8_lossy(&buf)
            .lines()
            .take(1)
            .filter_map(|l| serde_json::from_str(l.trim()).ok())
            .collect();
    }
    let Ok(file) = std::fs::File::open(path) else { return Vec::new() };
    let mut buf = Vec::new();
    let _ = file.take(64 * 1024).read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).lines().take(1).filter_map(|l| serde_json::from_str(l.trim()).ok()).collect()
}

/// DSH sessions: workspace (`cwd`), bounds (header `createdAt`, file mtime),
/// title, turn boundary, and the context pair while live.
pub fn resolve(ctx: &Ctx<'_>, sessions: &[Due]) -> HashMap<String, ResolvedMeta> {
    static CACHE: OnceLock<Mutex<HashMap<String, Entry>>> = OnceLock::new();
    let root = sessions_root(ctx.home);
    let key_of = |id: &str| format!("{}\u{0}{id}", root.display());
    let mut cache = CACHE.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if sessions.iter().any(|(_, id, _)| !cache.contains_key(&key_of(id))) {
        for (id, path) in index_sessions(&root) {
            cache.entry(key_of(&id)).or_insert(Entry {
                path,
                created: None,
                cwd: None,
                stamp: String::new(),
                state: DshState::default(),
            });
        }
    }
    let mut out = HashMap::new();
    for (key, id, _) in sessions {
        let Some(entry) = cache.get_mut(&key_of(id)) else { continue };
        // A newer generation in the same directory takes over.
        if let Some(dir) = entry.path.parent()
            && let Some(preferred) = session_files(dir).into_iter().find(|p| p.parent() == Some(dir))
            && preferred != entry.path
        {
            entry.path = preferred;
            entry.stamp.clear();
        }
        let stamp = stat_key(&entry.path);
        if stamp.is_empty() {
            continue;
        }
        if stamp != entry.stamp {
            if let Ok(records) = read_records(&entry.path) {
                let (_, created, cwd) = header(&records, &entry.path);
                entry.created = created.or(entry.created);
                entry.cwd = cwd.or(entry.cwd.take());
                entry.state = fold_state(&records);
            }
            entry.stamp = stamp;
        }
        let last = mtime_ms(&entry.path);
        let started = entry.created.filter(|v| *v > 0).or(last);
        if started.is_none() && last.is_none() {
            continue;
        }
        let live = should_read_context(last.or(started).unwrap_or(0), ctx.now_ms);
        out.insert(
            key.clone(),
            ResolvedMeta {
                title: entry.state.title.clone(),
                project_path: entry.cwd.clone().unwrap_or_default(),
                started_ms: started,
                last_used_ms: last.or(started),
                latest_model: entry.state.latest_model.clone().map(Some),
                turn_ended: entry.state.turn_ended,
                context: live.then_some((entry.state.context_tokens, entry.state.context_window)),
                ..Default::default()
            },
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folds_title_turn_and_context() {
        let dir = std::env::temp_dir().join(format!("tm-dsh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let sdir = dir.join("sessions/proj/abc");
        std::fs::create_dir_all(&sdir).unwrap();
        let lines = [
            serde_json::json!({"type":"session","id":"abc","createdAt":1000,"cwd":"/w"}),
            serde_json::json!({"type":"session/title","data":{"title":"DSH work"}}),
            serde_json::json!({"type":"turn/start"}),
            serde_json::json!({"type":"request/context","data":{"contextWindow":1000}}),
            serde_json::json!({"type":"x","data":{"chunk":{"type":"usage","usage":{"inputTokens":300,"outputTokens":20}}}}),
            serde_json::json!({"type":"turn/end"}),
        ];
        let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
        let compressed = zstd::encode_all(text.as_bytes(), 3).unwrap();
        std::fs::write(sdir.join("session.jsonl.zstd"), compressed).unwrap();
        let index = index_sessions(&dir.join("sessions"));
        assert!(index.contains_key("abc"));
        let records = read_records(&index["abc"]).unwrap();
        let s = fold_state(&records);
        assert_eq!(
            s,
            DshState {
                title: "DSH work".into(),
                context_window: 1000,
                context_tokens: 320,
                turn_ended: Some(true),
                ..Default::default()
            }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_last_reply_with_usage_names_the_model() {
        let reply = |model: &str, tokens: u64| {
            serde_json::json!({"type":"assistant/message",
                "data":{"message":{"source":{"provider":"p","model":model}},"usage":{"inputTokens":tokens}}})
        };
        let streamed = serde_json::json!({"type":"assistant/message","data":{
            "message":{"source":{"model":"b"}},"stream":[{"chunk":{"type":"usage","usage":{"outputTokens":3}}},{"chunk":{"type":"end"}}]}});
        let attempt = serde_json::json!({"type":"assistant/attempt",
            "data":{"message":{"source":{"model":"a"}},"usage":{"inputTokens":9}}});
        let latest = |records: &[Value]| fold_state(records).latest_model;
        assert_eq!(latest(&[reply("a", 5), reply("b", 5), reply("a", 5)]).as_deref(), Some("a"));
        assert_eq!(latest(&[reply("a", 5), streamed, attempt, reply("a", 0)]).as_deref(), Some("b"));
        assert_eq!(latest(&[reply("", 5), serde_json::json!({"type":"assistant/message"})]), None);
    }
}
