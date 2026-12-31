//! Which transcript a Claude reply is counted in.
//!
//! A forked session starts with a copy of the replies it continues from, and
//! a subagent can start with the reply that launched it. Nothing marks a copy:
//! it only has the same reply and request ids. The scan counts such a reply
//! once, in the first transcript by path, and takes the highest value each
//! counter has in any of the copies (a fork can write zeros for a reply whose
//! usage is still in the original). Session Details follow the same rule, or
//! their totals would not match the session list.
//!
//! Reading every transcript for this would take too long. A copy is one run of
//! replies at the start of the file it was copied to, so two transcripts share
//! replies only if the first reply of one is in the other. The first replies
//! are cheap to read, and only the files they point to are read in full.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use serde_json::Value;

use crate::session_activity::{Roots, claude_probe_dirs, is_claude_probe_project};
use crate::session_detail::{DetailPeriod, Tokens};

/// The usage of each reply in one transcript, by [`reply_key`].
pub(crate) type Replies = HashMap<String, Tokens>;

/// How far a file's modification time may trail the replies in it.
const CLOCK_SLACK_MS: i64 = 60 * 1000;
const QUARTER_MS: i64 = 15 * 60 * 1000;
const MAX_FIRST_REPLIES: usize = 20_000;
const MAX_REPLY_MAPS: usize = 16;

/// The identity the scan counts a reply by.
pub(crate) fn reply_key(id: &str, request_id: Option<&str>) -> String {
    format!("{id}:{}", request_id.unwrap_or_default())
}

#[derive(serde::Deserialize)]
struct Record {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<Message>,
}

#[derive(serde::Deserialize)]
struct Message {
    id: Option<String>,
    model: Option<String>,
    usage: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
struct Reply {
    key: String,
    /// `None` without a readable timestamp.
    at_ms: Option<i64>,
    tokens: Tokens,
}

/// The reply a transcript line records, if it is one.
fn parse_reply(line: &[u8]) -> Option<Reply> {
    let record: Record = serde_json::from_slice(line).ok()?;
    let message = record.message.filter(|_| record.kind.as_deref() == Some("assistant"))?;
    let id = message.id.filter(|id| !id.is_empty())?;
    Some(Reply {
        key: reply_key(&id, record.request_id.as_deref()),
        at_ms: record.timestamp.as_deref().and_then(crate::session_metadata::common::iso_ms),
        tokens: Tokens::claude(&message.usage?),
    })
}

/// The lines of a transcript that can record a reply.
fn usage_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let hit = USAGE.find_at(bytes, at)?;
        let start = bytes[at..hit.start()].iter().rposition(|b| *b == b'\n').map_or(at, |n| at + n + 1);
        let end = bytes[hit.end()..].iter().position(|b| *b == b'\n').map_or(bytes.len(), |n| hit.end() + n);
        at = end;
        Some(&bytes[start..end])
    })
}

/// Only replies carry usage; most of a transcript is tool output.
static USAGE: LazyLock<regex::bytes::Regex> = LazyLock::new(|| regex::bytes::Regex::new("\"usage\"").expect("regex"));

pub(crate) type Stamp = (u64, Option<SystemTime>);

/// Values read from files, kept until the file changes. In memory only.
struct Cache<T>(LazyLock<Mutex<HashMap<PathBuf, (Stamp, T)>>>);

impl<T: Clone> Cache<T> {
    const fn new() -> Self {
        Cache(LazyLock::new(Mutex::default))
    }

    fn get(&self, file: &Transcript, limit: usize, read: impl FnOnce(&Path) -> std::io::Result<T>) -> Option<T> {
        let lock = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((stamp, value)) = lock().get(&file.path)
            && *stamp == file.stamp
        {
            return Some(value.clone());
        }
        let value = read(&file.path).ok()?;
        let mut entries = lock();
        if entries.len() >= limit {
            entries.clear();
        }
        entries.insert(file.path.clone(), (file.stamp, value.clone()));
        Some(value)
    }
}

/// The first reply in a transcript.
fn first_reply(file: &Transcript) -> Option<Reply> {
    static CACHE: Cache<Option<Reply>> = Cache::new();
    CACHE.get(file, MAX_FIRST_REPLIES, |path| {
        let mut reader = BufReader::with_capacity(64 * 1024, std::fs::File::open(path)?);
        let mut line = Vec::new();
        while reader.read_until(b'\n', &mut line)? > 0 {
            if USAGE.is_match(&line)
                && let Some(reply) = parse_reply(&line)
            {
                return Ok(Some(reply));
            }
            line.clear();
        }
        Ok(None)
    })?
}

/// Every reply in a transcript.
fn all_replies(file: &Transcript) -> Option<Arc<Replies>> {
    static CACHE: Cache<Arc<Replies>> = Cache::new();
    CACHE.get(file, MAX_REPLY_MAPS, |path| {
        let bytes = std::fs::read(path)?;
        let mut replies = Replies::new();
        for reply in usage_lines(&bytes).filter_map(parse_reply) {
            replies.entry(reply.key).or_default().raise_to(&reply.tokens);
        }
        Ok(Arc::new(replies))
    })
}

/// When the replies of one transcript used tokens.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Uses {
    /// In quarters of an hour since 1970, which no time zone splits between
    /// two days.
    quarters: BTreeSet<i64>,
    /// Whether one that used tokens has no readable time.
    undated: bool,
    /// Whether a reply is there without its usage, which another transcript
    /// may still have.
    pub(crate) unwritten: bool,
}

impl Uses {
    /// As [`crate::session_detail`] reads the transcript: a reply has the time
    /// of its first record.
    pub(crate) fn read(path: &Path) -> Option<Self> {
        let bytes = std::fs::read(path).ok()?;
        let mut uses = Uses::default();
        let mut replies: HashMap<String, (Option<i64>, bool)> = HashMap::new();
        for line in usage_lines(&bytes) {
            let Ok(record) = serde_json::from_slice::<Record>(line) else { continue };
            let Some(message) = record.message.filter(|_| record.kind.as_deref() == Some("assistant")) else {
                continue;
            };
            let Some(usage) = message.usage else { continue };
            let used = Tokens::claude(&usage).total > 0;
            let at_ms = record.timestamp.as_deref().and_then(crate::session_metadata::common::iso_ms);
            match message.id.filter(|id| !id.is_empty()) {
                // Claude Code's own messages never had a request.
                Some(_) if message.model.as_deref() == Some("<synthetic>") && !used => {}
                Some(id) => {
                    let reply = replies.entry(reply_key(&id, record.request_id.as_deref())).or_insert((at_ms, false));
                    reply.1 |= used;
                }
                None if used => uses.add(at_ms),
                None => {}
            }
        }
        for (at_ms, used) in replies.into_values() {
            if used {
                uses.add(at_ms);
            } else {
                uses.unwritten = true;
            }
        }
        Some(uses)
    }

    pub(crate) fn add(&mut self, at_ms: Option<i64>) {
        match at_ms {
            Some(ms) => drop(self.quarters.insert(ms.div_euclid(QUARTER_MS))),
            None => self.undated = true,
        }
    }

    /// Whether any of them is in `period`.
    pub(crate) fn within(&self, period: &DetailPeriod, now: (i32, u32, u32)) -> bool {
        if *period == DetailPeriod::Total {
            return self.undated || !self.quarters.is_empty();
        }
        self.quarters.iter().any(|quarter| period.includes(Some(quarter * QUARTER_MS), now))
    }
}

#[derive(Clone)]
struct Transcript {
    path: PathBuf,
    stamp: Stamp,
}

pub(crate) fn stamp(meta: &std::fs::Metadata) -> Stamp {
    (meta.len(), meta.modified().ok())
}

impl Transcript {
    fn new(path: PathBuf, meta: &std::fs::Metadata) -> Self {
        Transcript { path, stamp: stamp(meta) }
    }

    /// Whether the file was still being written at `at_ms`.
    fn written_after(&self, at_ms: Option<i64>) -> bool {
        let written = self.stamp.1.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
        match (written, at_ms) {
            (Some(written), Some(at)) => written.as_millis() as i64 + CLOCK_SLACK_MS >= at,
            _ => true,
        }
    }
}

/// Every transcript the scan reads under the Claude config directory,
/// subagents included. Links are skipped, as the scan does.
fn transcripts(roots: &Roots) -> Vec<Transcript> {
    fn walk(dir: &Path, depth: usize, budget: &mut usize, skip: &dyn Fn(&str) -> bool, found: &mut Vec<Transcript>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            if *budget == 0 {
                return;
            }
            *budget -= 1;
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                if depth < 8 && !skip(&name) {
                    walk(&entry.path(), depth + 1, budget, &|_| false, found);
                }
            } else if kind.is_file()
                && name.ends_with(".jsonl")
                && let Ok(meta) = entry.metadata()
            {
                found.push(Transcript::new(entry.path(), &meta));
            }
        }
    }
    let probes = claude_probe_dirs();
    let mut found = Vec::new();
    let mut budget = 100_000;
    let probe = |name: &str| is_claude_probe_project(name, &probes);
    walk(&roots.claude_config.join("projects"), 0, &mut budget, &probe, &mut found);
    walk(&roots.claude_config.join("transcripts"), 0, &mut budget, &|_| false, &mut found);
    found
}

/// `work` over `items` on a few threads, in no particular order.
pub(crate) fn parallel<'a, T: Sync, R: Send>(items: &'a [T], work: impl Fn(&'a T) -> Option<R> + Sync) -> Vec<R> {
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get()).min(4).min(items.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope| {
        let run = || {
            let mut out = Vec::new();
            while let Some(item) = items.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                out.extend(work(item));
            }
            out
        };
        let handles: Vec<_> = (0..workers).map(|_| scope.spawn(run)).collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    })
}

/// A transcript outside the opened session that may hold some of its replies.
pub(crate) struct Candidate {
    file: Transcript,
    first: Reply,
    /// Read already: the opened transcript's first reply is in it.
    replies: Option<Arc<Replies>>,
}

/// The transcripts that may share replies with the opened one, or with the
/// `subagents` shown inside it.
pub(crate) fn candidates(roots: &Roots, opened: &Path, subagents: &[PathBuf]) -> Vec<Candidate> {
    let shown: HashSet<&Path> = subagents.iter().map(PathBuf::as_path).chain([opened]).collect();
    let (shown, others): (Vec<_>, Vec<_>) =
        transcripts(roots).into_iter().partition(|file| shown.contains(file.path.as_path()));
    let firsts = parallel(&shown, |file| Some((file.path == opened, first_reply(file)?)));
    let Some(start) = firsts.iter().map(|(_, first)| first.at_ms).min() else { return Vec::new() };
    let first = firsts.iter().find_map(|(is_opened, first)| is_opened.then_some(first));
    let others: Vec<Transcript> = others.into_iter().filter(|file| file.written_after(start)).collect();
    parallel(&others, |file| {
        let theirs = first_reply(file)?;
        // Copied from the middle of a session that was running at the time.
        let replies = first
            .filter(|ours| file.written_after(ours.at_ms))
            .filter(|ours| theirs.at_ms.zip(ours.at_ms).is_none_or(|(a, b)| a <= b + CLOCK_SLACK_MS))
            .and_then(|ours| all_replies(file).filter(|replies| replies.contains_key(&ours.key)));
        Some(Candidate { file: file.clone(), first: theirs, replies })
    })
}

/// The transcript each reply of `shown` is counted in, and its usage.
pub(crate) fn settle<'a>(
    shown: &'a [(&'a Path, Replies)],
    candidates: &'a [Candidate],
) -> HashMap<&'a str, (&'a Path, Tokens)> {
    let ours: HashSet<&str> = shown.iter().flat_map(|(_, replies)| replies.keys()).map(String::as_str).collect();
    let sharing: Vec<&Candidate> =
        candidates.iter().filter(|c| c.replies.is_some() || ours.contains(c.first.key.as_str())).collect();
    let read = parallel(&sharing, |c| {
        let replies = c.replies.clone().or_else(|| all_replies(&c.file))?;
        Some((c.file.path.as_path(), replies))
    });
    let mut copies: Vec<(&Path, &Replies)> = shown.iter().map(|(path, replies)| (*path, replies)).collect();
    copies.extend(read.iter().map(|(path, replies)| (*path, &**replies)));
    // By path component, not by text: `<session>/subagents/…` comes before
    // `<session>.jsonl`.
    copies.sort_by(|a, b| a.0.cmp(b.0));
    let mut counted: HashMap<&str, (&Path, Tokens)> = HashMap::with_capacity(ours.len());
    for (path, replies) in copies {
        for (key, tokens) in replies {
            if let Some(key) = ours.get(key.as_str()) {
                counted.entry(key).or_insert((path, Tokens::default())).1.raise_to(tokens);
            }
        }
    }
    counted
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_transcripts_that_can_share_replies_are_read_in_full() {
        let home = std::env::temp_dir().join(format!("tm-claude-replies-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let projects = home.join("projects");
        let write = |name: &str, replies: &[(&str, u32)]| {
            let path = projects.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let line = |(id, minute): &(&str, u32)| {
                let message = json!({"id":id,"usage":{"output_tokens":1}});
                let record =
                    json!({"type":"assistant","timestamp":format!("2025-03-01T04:{minute:02}:00Z"),"message":message});
                format!("{}\n{record}\n", json!({"type":"user","message":{"content":"\"usage\""}}))
            };
            std::fs::write(&path, replies.iter().map(line).collect::<String>()).unwrap();
            path
        };
        let opened = write("p/opened.jsonl", &[("a", 20), ("b", 21)]);
        write("p/original.jsonl", &[("x", 1), ("a", 20)]);
        write("p/fork.jsonl", &[("b", 21), ("y", 30)]);
        write("q/earlier.jsonl", &[("e", 2)]);
        write("q/later/subagents/agent-l.jsonl", &[("l", 40)]);
        write("q/no-replies.jsonl", &[]);
        let roots = Roots { codex_home: home.clone(), claude_config: home.clone(), t3_home: home.clone() };
        let mut found = candidates(&roots, &opened, &[]);
        found.sort_by(|a, b| a.file.path.cmp(&b.file.path));
        let seen: Vec<(String, bool)> = found
            .iter()
            .map(|c| (c.file.path.file_stem().unwrap().to_string_lossy().into_owned(), c.replies.is_some()))
            .collect();
        let expected = [("fork", false), ("original", true), ("earlier", false), ("agent-l", false)];
        assert_eq!(seen, expected.map(|(name, read)| (name.to_string(), read)));

        let ours: Replies =
            all_replies(&Transcript::new(opened.clone(), &opened.metadata().unwrap())).unwrap().as_ref().clone();
        let shown = [(opened.as_path(), ours)];
        let counted = settle(&shown, &found);
        let owner =
            |id: &str| counted[reply_key(id, None).as_str()].0.file_stem().unwrap().to_string_lossy().into_owned();
        assert_eq!((owner("a").as_str(), owner("b").as_str(), counted.len()), ("opened", "fork", 2));
        let _ = std::fs::remove_dir_all(&home);
    }
}
