//! What fills a session's context window right now: system prompt, tools,
//! skills, files, tool results and conversation. Upstream has no such view.
//!
//! The window size and the occupied total are the tool's own numbers, read by
//! the same code as the context percentage ([`crate::session_activity`]). No
//! tool records a split, so the parts are worked out from the transcript:
//!
//! 1. Follow the conversation back from its last request to where the window
//!    starts (the first message, or the last compaction).
//! 2. Every request states how many tokens it sent. The difference between two
//!    requests is what was added in between, and a reply's own size is stated
//!    too, so only the rest of each difference is shared out by text length
//!    ([`Rates`]). An estimate never spreads beyond its own difference.
//! 3. The first request is shared out the same way. When the tool definitions
//!    are not on record they get what the recorded text does not explain.
//!
//! The parts add up to the stated total, and are marked as estimated.
//!
//! Claude and Codex transcripts hold enough for this. For the other tools the
//! system prompt and the tool definitions are not recorded, so only the total
//! is given, and only where the tool itself records the window size.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;

use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde_json::Value;

use crate::claude_window::{ClaudeWindow, claude_window};
use crate::session_activity::{
    ClaudeIndex, claude_apply_context, codex_context, current_usage, is_safe_session_id, read_claude_session_state,
    read_codex_session_state, token_count,
};
use crate::session_detail::{DetailEnv, resolve_session_file};
use crate::session_metadata::common::{env_nonempty, normalize_context, open_ro, row_f64, row_text, table_columns};
use crate::session_metadata::{Ctx, ResolvedMeta, antigravity, dsh, opencode, providers};

/// The same record limit as `session_detail`. A larger record is not kept in
/// memory; its size still shows in the next request's total.
const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;
/// How much of an over-long record is looked at to tell what it was.
const LONG_LINE_HEAD_BYTES: usize = 4096;
/// An image's size is not recorded; this is the usual one for a screenshot.
const IMAGE_TOKENS: f64 = 1200.0;
/// A tool loaded by name whose definition is not on record.
const LOADED_TOOL_TOKENS: f64 = 900.0;
/// How system prompt and tool definitions share their common rest when
/// neither is on record (5–17 % in sessions that record both).
const SYSTEM_SHARE: f64 = 0.12;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContextPart {
    /// The system prompt, and the notes the tool adds about the environment.
    SystemPrompt,
    /// Tool definitions, MCP instructions and the list of agent types.
    Tools,
    /// The list of skills.
    Skills,
    /// Instruction files (CLAUDE.md, AGENTS.md, memory) and attached files.
    Files,
    /// What tool calls returned.
    ToolResults,
    /// Prompts, replies, tool call arguments, thinking, compaction summaries.
    Conversation,
}

use ContextPart::{Conversation, Files, Skills, SystemPrompt, ToolResults, Tools};

const PARTS: [ContextPart; 6] = [SystemPrompt, Tools, Skills, Files, ToolResults, Conversation];

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionContext {
    /// The window size; 0 = unknown.
    pub window: u64,
    /// The model's own window, for a tool that measures against a smaller one
    /// (Claude Code compacts earlier); 0 = no such difference.
    pub model_window: u64,
    /// Tokens in the window, as the tool recorded them.
    pub used: u64,
    /// The parts above 0 in [`ContextPart`] order; they add up to `used`.
    /// Empty when this tool's records cannot be split.
    pub parts: Vec<(ContextPart, u64)>,
    /// Whether the parts rest on estimates.
    pub estimated: bool,
}

impl SessionContext {
    /// The room left in the window; `None` when its size is unknown.
    pub fn free(&self) -> Option<u64> {
        (self.window > 0).then(|| self.window.saturating_sub(self.used))
    }

    fn total_only((used, window): (u64, u64)) -> Option<Self> {
        (used > 0 && window > 0).then(|| Self { window, used, ..Default::default() })
    }

    fn split(used: u64, window: u64, sizes: Option<Sizes>) -> Self {
        let parts = sizes.map(|s| s.rounded_to(used)).unwrap_or_default();
        Self { window, used, estimated: !parts.is_empty(), parts, ..Default::default() }
    }
}

/// The session's context window as of its last request; `None` without a
/// record of it.
pub fn read_session_context(env: &DetailEnv<'_>, client: &str, session_id: &str) -> Option<SessionContext> {
    let native = read_native(env, client, session_id);
    if native.is_some() || !cfg!(windows) {
        return native;
    }
    read_wsl(env, client, session_id)
}

/// A session of a running WSL distro, as `read_session_detail_with` finds it.
#[cfg(windows)]
fn read_wsl(env: &DetailEnv<'_>, client: &str, id: &str) -> Option<SessionContext> {
    use crate::session_activity::Roots;
    let host = crate::wsl::RealHost::default();
    crate::wsl::wsl_usage_homes(&host)
        .into_iter()
        .map(std::path::PathBuf::from)
        .filter(|home| home != env.home)
        .find_map(|home| {
            let roots = Roots {
                codex_home: home.join(".codex"),
                claude_config: home.join(".claude"),
                t3_home: home.join(".t3"),
            };
            read_native(&DetailEnv { roots: &roots, home: &home, data_dir: None, ..*env }, client, id)
        })
}

#[cfg(not(windows))]
fn read_wsl(_: &DetailEnv<'_>, _: &str, _: &str) -> Option<SessionContext> {
    None
}

fn read_native(env: &DetailEnv<'_>, client: &str, id: &str) -> Option<SessionContext> {
    match client {
        "claude" => read_claude(&env.roots.claude_config, &resolve_session_file(env.roots, env.home, client, id)?),
        "codex" => match resolve_session_file(env.roots, env.home, client, id) {
            Some(path) => read_codex(&path),
            None => read_codex_dots(env, id),
        },
        "omp" => read_omp(env.home, &resolve_session_file(env.roots, env.home, client, id)?),
        "opencode" => read_opencode(env.home, id),
        "antigravity" | "catpaw" | "dsh" | "grok" | "workbuddy" => read_recorded(env, client, id),
        _ => None,
    }
}

// ------------------------------------------------------------------- sizes

/// Tokens per part.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct Sizes([f64; 6]);

impl Sizes {
    fn of(part: ContextPart, tokens: f64) -> Self {
        let mut sizes = Self::default();
        sizes.add(part, tokens);
        sizes
    }

    fn get(&self, part: ContextPart) -> f64 {
        self.0[part as usize]
    }

    fn add(&mut self, part: ContextPart, tokens: f64) {
        let slot = &mut self.0[part as usize];
        *slot = (*slot + tokens).max(0.0);
    }

    fn merge(&mut self, other: &Sizes) {
        for part in PARTS {
            self.add(part, other.get(part));
        }
    }

    fn sum(&self) -> f64 {
        self.0.iter().sum()
    }

    fn scaled(mut self, factor: f64) -> Self {
        self.0.iter_mut().for_each(|v| *v *= factor);
        self
    }

    /// Whole tokens that add up to `total` exactly (largest remainder first).
    fn rounded_to(&self, total: u64) -> Vec<(ContextPart, u64)> {
        let sum = self.sum();
        if total == 0 || !sum.is_finite() || sum <= 0.0 {
            return Vec::new();
        }
        let exact = self.scaled(total as f64 / sum);
        let mut whole: Vec<(ContextPart, u64)> = PARTS.iter().map(|p| (*p, exact.get(*p) as u64)).collect();
        let mut order: Vec<usize> = (0..whole.len()).collect();
        order.sort_by(|a, b| exact.0[*b].fract().total_cmp(&exact.0[*a].fract()));
        let mut rest = total.saturating_sub(whole.iter().map(|(_, n)| n).sum());
        for index in order {
            if rest > 0 && exact.0[index] > 0.0 {
                whole[index].1 += 1;
                rest -= 1;
            }
        }
        whole.retain(|(_, n)| *n > 0);
        whole
    }
}

/// Tokens by kind of text. Characters per token differ by a factor of three
/// between prose, code and Chinese, so a plain length would skew the shares.
struct Rates {
    /// A run of letters, and each of its letters from the sixth on.
    word: f64,
    letter: f64,
    digit: f64,
    mark: f64,
    line: f64,
    /// A Chinese, Japanese or Korean character.
    cjk: f64,
    /// Any other character outside ASCII.
    other: f64,
}

/// Fitted to the recorded token counts of 9 300 tool results. A window's first
/// request, which mixes all kinds of text, comes out within a few percent.
const CLAUDE_RATES: Rates = Rates { word: 1.4, letter: 0.43, digit: 0.8, mark: 0.7, line: 1.6, cjk: 1.2, other: 1.0 };
/// Typical of OpenAI's tokenizers; only the shares depend on them.
const OPENAI_RATES: Rates = Rates { word: 1.0, letter: 0.25, digit: 0.4, mark: 0.5, line: 0.6, cjk: 0.75, other: 0.8 };

impl Rates {
    fn text(&self, text: &str) -> f64 {
        let mut tokens = 0.0;
        let mut letters = 0usize;
        for byte in text.bytes() {
            if byte.is_ascii_alphabetic() {
                letters += 1;
                if letters == 1 {
                    tokens += self.word;
                } else if letters > 5 {
                    tokens += self.letter;
                }
                continue;
            }
            letters = 0;
            tokens += match byte {
                b'\n' => self.line,
                b'0'..=b'9' => self.digit,
                b'!'..=b'~' => self.mark,
                // The first byte of a character: U+3000–U+DFFF, U+F000–U+FFFF.
                0xE3..=0xED | 0xEF => self.cjk,
                0xC0.. => self.other,
                _ => 0.0,
            };
        }
        tokens
    }

    fn json(&self, value: &Value) -> f64 {
        self.text(&value.to_string())
    }

    /// Message content: a string, or blocks with text and images.
    fn content(&self, value: &Value) -> f64 {
        match value {
            Value::Null => 0.0,
            Value::String(text) => self.text(text),
            Value::Array(blocks) => blocks.iter().map(|b| self.block(b)).sum(),
            other => self.json(other),
        }
    }

    fn block(&self, block: &Value) -> f64 {
        if let Some(text) = block.as_str().or_else(|| block.get("text")?.as_str()) {
            return self.text(text);
        }
        match text_of(block, "type") {
            "image" | "input_image" | "document" => IMAGE_TOKENS,
            "tool_reference" => 0.0,
            _ => self.json(block),
        }
    }
}

// ---------------------------------------------------------------- requests

/// One request to the model.
#[derive(Debug, Clone, Default)]
struct Request {
    /// The window it filled, as recorded.
    used: f64,
    /// What was added to the conversation since the previous request.
    added: Sizes,
    /// The system prompt and the tool definitions sent along, when recorded.
    system: Option<f64>,
    tools: Option<f64>,
    /// The reply's recorded size; `None` when only its text is known.
    output: Option<f64>,
    /// The part of it that was thinking.
    thinking: Option<f64>,
    /// The reply's size by its text, and results it carries itself.
    written: f64,
    results: f64,
}

/// The window's content while the requests are replayed.
struct Window {
    parts: Sizes,
    /// Thinking inside `Conversation`, the first thing a tool drops.
    thinking: f64,
}

impl Window {
    /// The first request of a window. `None` when the recorded text does not
    /// fit its total, so no split would be right.
    fn open(request: &Request, rate: f64) -> Option<Window> {
        let mut parts = request.added;
        parts.add(SystemPrompt, request.system.unwrap_or(0.0));
        parts.add(Tools, request.tools.unwrap_or(0.0));
        if request.system.is_some() && request.tools.is_some() {
            let factor = request.used / parts.sum();
            return (0.3..=3.0).contains(&factor).then(|| Window { parts: parts.scaled(factor), thinking: 0.0 });
        }
        // What is not on record is what the rest leaves over.
        let mut parts = parts.scaled(rate);
        let rest = request.used - parts.sum();
        if rest <= 0.0 {
            return None;
        }
        match (request.system, request.tools) {
            (Some(_), _) => parts.add(Tools, rest),
            (None, Some(_)) => parts.add(SystemPrompt, rest),
            (None, None) => {
                parts.add(SystemPrompt, rest * SYSTEM_SHARE);
                parts.add(Tools, rest * (1.0 - SYSTEM_SHARE));
            }
        }
        Some(Window { parts, thinking: 0.0 })
    }

    fn advance(&mut self, previous: &Request, request: &Request, rate: f64) {
        let mut added = request.added;
        let before = self.parts.sum();
        if request.used < before {
            // A tool can restart the window without writing a boundary.
            let base = request.system.unwrap_or_else(|| self.parts.get(SystemPrompt))
                + request.tools.unwrap_or_else(|| self.parts.get(Tools));
            let restarted = base + added.sum();
            let continued = before + previous.output.unwrap_or(previous.written) + added.sum();
            if (request.used - restarted).abs() < (request.used - continued).abs()
                && let Some(window) = Window::open(request, rate)
            {
                *self = window;
                return;
            }
        }
        if let (Some(old), Some(new)) = (previous.system, request.system) {
            self.parts.add(SystemPrompt, new - old);
        }
        if let (Some(old), Some(new)) = (previous.tools, request.tools) {
            self.parts.add(Tools, new - old);
        }
        match previous.output {
            Some(output) => {
                self.parts.add(Conversation, output);
                self.thinking += previous.thinking.unwrap_or((output - previous.written).max(0.0));
            }
            None => added.add(Conversation, previous.written),
        }
        added.add(ToolResults, previous.results);

        let expected = added.sum();
        let room = request.used - self.parts.sum();
        // An image can be much smaller or larger than assumed.
        let dropped = room <= 0.0 || (room < expected * 0.4 && expected - room > 1500.0);
        if dropped {
            self.parts.merge(&added);
            self.drop_tokens(expected - room);
        } else if room <= expected * 3.0 + 2000.0 {
            if expected > 0.0 {
                self.parts.merge(&added.scaled(room / expected));
            } else {
                self.parts.add(Conversation, room);
            }
        } else {
            // More than the new text explains: the whole window is counted
            // differently, as after a model change.
            self.parts.merge(&added);
            self.parts = self.parts.scaled(request.used / self.parts.sum());
        }
    }

    /// Takes out what the tool dropped from the window: thinking first, then
    /// old tool results.
    fn drop_tokens(&mut self, mut tokens: f64) {
        let thinking = tokens.min(self.thinking).min(self.parts.get(Conversation));
        self.thinking -= thinking;
        self.parts.add(Conversation, -thinking);
        tokens -= thinking;
        let results = tokens.min(self.parts.get(ToolResults));
        self.parts.add(ToolResults, -results);
        tokens -= results;
        let sum = self.parts.sum();
        if tokens > 0.0 && sum > tokens {
            self.parts = self.parts.scaled((sum - tokens) / sum);
        }
    }
}

/// Replays the requests of one window; the content at the last of them.
fn replay(requests: &[Request]) -> Option<Sizes> {
    let rate = measured_rate(requests);
    let mut window = Window::open(requests.first()?, rate)?;
    for pair in requests.windows(2) {
        window.advance(&pair[0], &pair[1], rate);
    }
    Some(window.parts)
}

/// Recorded over estimated size of what later requests added: how this model
/// counts compared to [`Rates`].
fn measured_rate(requests: &[Request]) -> f64 {
    let (mut recorded, mut estimated) = (0.0, 0.0);
    for pair in requests.windows(2) {
        let Some(output) = pair[0].output else { continue };
        let (grown, expected) = (pair[1].used - pair[0].used - output, pair[1].added.sum() + pair[0].results);
        if grown > expected * 0.4 && grown < expected * 3.0 {
            recorded += grown;
            estimated += expected;
        }
    }
    if estimated < 2000.0 { 1.0 } else { recorded / estimated }
}

// ----------------------------------------------------------------- records

/// A record without the fields that never reach the model and can be large.
#[derive(Clone, Copy, Default)]
struct Slim {
    /// The value may be an encoded file instead of text.
    encoded: bool,
}

const SKIPPED_FIELDS: [&str; 8] = [
    "toolUseResult",
    "wireToolInputs",
    "wireIngestContext",
    "renderedInHumanTurn",
    "serverClassifierContext",
    "hookInfos",
    "signature",
    "encrypted_content",
];
const ENCODED_FIELDS: [&str; 3] = ["data", "image_url", "url"];

impl<'de> DeserializeSeed<'de> for Slim {
    type Value = Value;
    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Slim {
    type Value = Value;
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSON value")
    }
    fn visit_unit<E>(self) -> Result<Value, E> {
        Ok(Value::Null)
    }
    fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
        Ok(v.into())
    }
    fn visit_str<E>(self, v: &str) -> Result<Value, E> {
        let file = self.encoded && v.len() > 4096 && !v.as_bytes()[..4096].contains(&b' ');
        Ok(if file { Value::Null } else { v.into() })
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
        let mut items = Vec::new();
        while let Some(item) = seq.next_element_seed(Slim::default())? {
            items.push(item);
        }
        Ok(Value::Array(items))
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Value, A::Error> {
        let mut fields = serde_json::Map::new();
        while let Some(key) = map.next_key::<String>()? {
            if SKIPPED_FIELDS.contains(&key.as_str()) {
                map.next_value::<IgnoredAny>()?;
            } else {
                let encoded = ENCODED_FIELDS.contains(&key.as_str());
                let value = map.next_value_seed(Slim { encoded })?;
                fields.insert(key, value);
            }
        }
        Ok(Value::Object(fields))
    }
}

fn parse(line: &[u8]) -> Option<Value> {
    let mut json = serde_json::Deserializer::from_slice(line);
    let value = Slim::default().deserialize(&mut json).ok()?;
    json.end().ok()?;
    value.is_object().then_some(value)
}

/// Streams a plain or zstd transcript line by line. `whole` is false for a
/// record over the limit, of which only the head is passed on.
fn each_line(path: &Path, mut each: impl FnMut(&[u8], bool)) -> Option<()> {
    let file = std::fs::File::open(path).ok()?;
    let mut reader: Box<dyn BufRead> = if path.to_string_lossy().ends_with(".zst") {
        Box::new(BufReader::new(zstd::stream::read::Decoder::new(file).ok()?))
    } else {
        Box::new(BufReader::with_capacity(256 * 1024, file))
    };
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.by_ref().take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return Some(()),
            Ok(_) => {}
        }
        if line.len() > MAX_LINE_BYTES && line.last() != Some(&b'\n') {
            each(&line[..LONG_LINE_HEAD_BYTES], false);
            if reader.skip_until(b'\n').is_err() {
                return Some(());
            }
            continue;
        }
        let line = line.trim_ascii();
        if !line.is_empty() {
            each(line, true);
        }
    }
}

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn list_of<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

/// A record id, kept as a hash: a transcript has tens of thousands of them.
fn id_of(value: Option<&Value>) -> Option<u64> {
    value.and_then(Value::as_str).filter(|id| !id.is_empty()).map(hash)
}

fn hash(id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    id.hash(&mut hasher);
    hasher.finish()
}

// ------------------------------------------------------------------ claude

/// One block of an assistant reply. Claude Code writes a reply as one record
/// per block, all with the same message id.
#[derive(Debug, Clone, Copy)]
struct Reply {
    message: u64,
    used: u64,
    output: Option<f64>,
    thinking: Option<f64>,
    written: f64,
    results: f64,
}

/// One transcript record with a place in the conversation.
#[derive(Debug, Default)]
struct Node {
    id: Option<u64>,
    parent: Option<u64>,
    sizes: Sizes,
    /// The size of an attachment that does not say what was sent.
    unsent: f64,
    unsent_part: Option<ContextPart>,
    /// Tools whose definitions this record brings into the window.
    loads: Vec<u64>,
    calls: Vec<u64>,
    answers: Vec<u64>,
    reply: Option<Reply>,
    /// A compaction, and the earlier records it kept.
    boundary: bool,
    kept: Vec<u64>,
}

/// A recorded system prompt. The definitions follow in a second record, after
/// the first reply.
#[derive(Debug, Clone, Copy)]
struct Prompt {
    node: usize,
    replies: usize,
    system: f64,
    tools: Option<f64>,
}

#[derive(Debug, Default)]
struct Transcript {
    nodes: Vec<Node>,
    prompts: Vec<Prompt>,
    /// Definitions of tools loaded on demand, by name.
    definitions: HashMap<u64, f64>,
    /// Attachments state what was sent (newer Claude Code versions).
    states_sent: bool,
    /// The session and the record a forked agent continues from.
    fork: Option<(String, u64)>,
    replies: usize,
    last_message: Option<u64>,
}

fn read_claude(config: &Path, path: &Path) -> Option<SessionContext> {
    let context = read_claude_session_state(path)?.context.filter(|c| c.used > 0)?;
    let ClaudeWindow { window, model } = claude_window(config, path, &context);
    Some(SessionContext { model_window: model, ..SessionContext::split(context.used, window, claude_parts(path)) })
}

fn claude_parts(path: &Path) -> Option<Sizes> {
    let transcript = Transcript::read(path)?;
    let end = transcript.nodes.iter().rposition(|n| n.reply.is_some_and(|r| r.used > 0))?;
    let (mut requests, _) = transcript.requests(end);
    // A fork starts with everything its parent had in the window.
    if let Some((session, last)) = &transcript.fork
        && !transcript.nodes[..=end].iter().any(|n| n.boundary)
        && let Some((earlier, open)) = parent_requests(path, session, *last)
        && let Some(first) = requests.first_mut()
    {
        first.added.merge(&open);
        requests.splice(0..0, earlier);
    }
    replay(&requests)
}

/// The requests of `<session>.jsonl` up to one record, from the transcript of
/// an agent in `<session>/subagents/**`.
fn parent_requests(agent: &Path, session: &str, last: u64) -> Option<(Vec<Request>, Sizes)> {
    if !is_safe_session_id(session) {
        return None;
    }
    let folder = agent.ancestors().find(|dir| dir.file_name().is_some_and(|name| name == "subagents"))?.parent()?;
    let parent = Transcript::read(&folder.with_file_name(format!("{session}.jsonl")))?;
    let end = parent.nodes.iter().rposition(|n| n.id == Some(last))?;
    Some(parent.requests(end))
}

impl Transcript {
    fn read(path: &Path) -> Option<Self> {
        let mut transcript = Self::default();
        each_line(path, |line, whole| {
            if !whole {
                transcript.push_long(line);
            } else if !is_side_record(line)
                && let Some(record) = parse(line)
            {
                transcript.push(&record);
            }
        })?;
        Some(transcript)
    }

    /// A record over the size limit. Its place comes from the file order, its
    /// size from the next request; only what it was has to be told.
    fn push_long(&mut self, head: &[u8]) {
        let head = String::from_utf8_lossy(head);
        let part = if head.contains("\"tool_result\"") { ToolResults } else { Conversation };
        self.nodes.push(Node { sizes: Sizes::of(part, IMAGE_TOKENS), ..Default::default() });
    }

    fn push(&mut self, record: &Value) {
        let mut node =
            Node { id: id_of(record.get("uuid")), parent: id_of(record.get("parentUuid")), ..Default::default() };
        match text_of(record, "type") {
            "user" => read_user(record, &mut node),
            "assistant" => {
                read_assistant(record, &mut node);
                if let Some(reply) = node.reply
                    && self.last_message.replace(reply.message) != Some(reply.message)
                {
                    self.replies += 1;
                }
            }
            "attachment" => self.read_attachment(record, &mut node),
            "system" if text_of(record, "subtype") == "compact_boundary" => {
                node.boundary = true;
                if let Some(kept) = record.get("compactMetadata").and_then(|m| m.get("preservedMessages")) {
                    let ids = Some(list_of(kept, "allUuids")).filter(|ids| !ids.is_empty());
                    let ids = ids.unwrap_or_else(|| list_of(kept, "uuids"));
                    node.kept = ids.iter().filter_map(|id| id_of(Some(id))).collect();
                }
            }
            "fork-context-ref" => {
                if let Some(last) = id_of(record.get("parentLastUuid")) {
                    self.fork = Some((text_of(record, "parentSessionId").to_string(), last));
                }
                return;
            }
            _ => {}
        }
        if node.id.is_some() {
            self.nodes.push(node);
        }
    }

    fn read_attachment(&mut self, record: &Value, node: &mut Node) {
        let Some(attachment) = record.get("attachment") else { return };
        let kind = text_of(attachment, "type");
        match kind {
            "prompt_snapshot" => {
                let system = list_of(attachment, "systemPrompt").iter().map(|t| CLAUDE_RATES.content(t)).sum();
                let tools = list_of(attachment, "tools");
                let tools: f64 = tools.iter().map(|t| CLAUDE_RATES.json(t.get("schema").unwrap_or(t))).sum();
                self.prompts.push(Prompt {
                    node: self.nodes.len(),
                    replies: self.replies,
                    system,
                    tools: (tools > 0.0).then_some(tools),
                });
                return;
            }
            "deferred_tools_record" => {
                for tool in list_of(attachment, "entries") {
                    let text = ["name", "description"].map(|key| CLAUDE_RATES.text(text_of(tool, key)));
                    let schema = tool.get("input_schema").map_or(0.0, |s| CLAUDE_RATES.json(s));
                    self.definitions.insert(hash(text_of(tool, "name")), text.iter().sum::<f64>() + schema);
                }
                return;
            }
            _ => {}
        }
        let part = attachment_part(kind);
        if record.get("rendered").is_some() {
            self.states_sent = true;
            for message in list_of(record, "rendered") {
                node.sizes.add(part, message.get("content").map_or(0.0, |c| CLAUDE_RATES.content(c)));
            }
        } else {
            node.unsent = attachment_text(attachment);
            node.unsent_part = Some(part);
        }
    }

    /// The requests of the window that `end` belongs to, and what was added
    /// after the last of them.
    fn requests(&self, end: usize) -> (Vec<Request>, Sizes) {
        let mut index: HashMap<u64, usize> = HashMap::with_capacity(end + 1);
        for (i, node) in self.nodes[..=end].iter().enumerate() {
            if let Some(id) = node.id {
                index.insert(id, i);
            }
        }
        // Back along the parents. A record that was never written breaks the
        // links; the one before it in the file is the next best.
        let mut chosen = vec![false; end + 1];
        let mut start = end;
        let mut next = Some(end);
        while let Some(i) = next.filter(|i| !chosen[*i]) {
            chosen[i] = true;
            start = start.min(i);
            let node = &self.nodes[i];
            next = match node.parent {
                _ if node.boundary => None,
                None if node.id.is_some() => None,
                parent => parent.and_then(|p| index.get(&p).copied()).or_else(|| i.checked_sub(1)),
            };
        }
        // Parallel tool calls branch off: only one of them is on the way back.
        let mut messages = HashSet::new();
        for i in (start..=end).filter(|i| chosen[*i]) {
            messages.extend(self.nodes[i].reply.map(|r| r.message));
        }
        let mut calls: HashSet<u64> = HashSet::new();
        for i in start..=end {
            chosen[i] |= self.nodes[i].reply.is_some_and(|r| messages.contains(&r.message));
            if chosen[i] {
                calls.extend(&self.nodes[i].calls);
            }
        }
        for i in start..=end {
            chosen[i] |= self.nodes[i].answers.iter().any(|id| calls.contains(id));
        }

        let mut open = Sizes::default();
        let mut kept = HashSet::new();
        for i in (start..=end).filter(|i| chosen[*i] && self.nodes[*i].boundary) {
            for i in self.nodes[i].kept.iter().filter_map(|id| index.get(id).copied()) {
                if kept.insert(i) && !chosen.get(i).copied().unwrap_or(false) {
                    open.merge(&self.content(i));
                }
            }
        }
        let mut requests: Vec<Request> = Vec::new();
        let mut message = None;
        for i in (start..=end).filter(|i| chosen[*i]) {
            let Some(reply) = self.nodes[i].reply.filter(|_| !kept.contains(&i)) else {
                open.merge(&self.content(i));
                continue;
            };
            if reply.used == 0 {
                continue; // written by Claude Code itself, never sent
            }
            if message.replace(reply.message) != Some(reply.message) {
                let (system, tools) = self.prompt_at(i);
                requests.push(Request {
                    used: reply.used as f64,
                    added: std::mem::take(&mut open),
                    system,
                    tools,
                    ..Default::default()
                });
            }
            if let Some(request) = requests.last_mut() {
                // Every block repeats the count; an unfinished one lacks it.
                request.output = reply.output.or(request.output);
                request.thinking = reply.thinking.or(request.thinking);
                request.written += reply.written;
                request.results += reply.results;
            }
        }
        (requests, open)
    }

    /// What a record holds, a reply included.
    fn content(&self, i: usize) -> Sizes {
        let node = &self.nodes[i];
        let mut sizes = node.sizes;
        if let Some(part) = node.unsent_part.filter(|_| !self.states_sent) {
            sizes.add(part, node.unsent);
        }
        for tool in &node.loads {
            sizes.add(Tools, self.definitions.get(tool).copied().unwrap_or(LOADED_TOOL_TOKENS));
        }
        if let Some(reply) = &node.reply {
            sizes.add(Conversation, reply.written);
            sizes.add(ToolResults, reply.results);
        }
        sizes
    }

    /// The system prompt and tool definitions a request was sent with.
    fn prompt_at(&self, node: usize) -> (Option<f64>, Option<f64>) {
        let after = self.prompts.partition_point(|p| p.node <= node);
        let (earlier, later) = self.prompts.split_at(after);
        let Some(prompt) = earlier.last() else {
            let first = later.first();
            return (first.map(|p| p.system), later.iter().find_map(|p| p.tools));
        };
        let follow_up = later.first().filter(|p| p.replies <= prompt.replies + 1).and_then(|p| p.tools);
        let tools = prompt
            .tools
            .or(follow_up)
            .or_else(|| earlier.iter().rev().find_map(|p| p.tools))
            .or_else(|| later.iter().find_map(|p| p.tools));
        (Some(prompt.system), tools)
    }
}

/// Bookkeeping records (request logs, titles, file history) name their type
/// first and have no place in the conversation.
fn is_side_record(line: &[u8]) -> bool {
    let Some(rest) = line.strip_prefix(b"{\"type\":\"") else { return false };
    let kinds: [&[u8]; 5] = [b"user\"", b"assistant\"", b"attachment\"", b"system\"", b"fork-context-ref\""];
    !kinds.iter().any(|kind| rest.starts_with(kind))
}

fn read_user(record: &Value, node: &mut Node) {
    let Some(content) = record.get("message").and_then(|m| m.get("content")) else { return };
    // Text a tool call brought in, such as a skill's instructions.
    let from_tool = record.get("sourceToolUseID").is_some_and(Value::is_string);
    let mut text = |text: &str| {
        let part = if text.trim_start().starts_with("<system-reminder>") {
            SystemPrompt
        } else if from_tool {
            ToolResults
        } else {
            Conversation
        };
        node.sizes.add(part, CLAUDE_RATES.text(text));
    };
    if let Some(content) = content.as_str() {
        text(content);
    }
    for block in content.as_array().into_iter().flatten() {
        if let Some(content) = block.get("text").and_then(Value::as_str) {
            text(content);
        }
    }
    for block in content.as_array().into_iter().flatten() {
        match text_of(block, "type") {
            "text" => {}
            "tool_result" => {
                node.answers.extend(id_of(block.get("tool_use_id")));
                node.sizes.add(ToolResults, block.get("content").map_or(0.0, |c| CLAUDE_RATES.content(c)));
                let loaded = list_of(block, "content").iter().filter(|b| text_of(b, "type") == "tool_reference");
                node.loads.extend(loaded.map(|b| hash(text_of(b, "tool_name"))));
            }
            _ => node.sizes.add(Conversation, CLAUDE_RATES.block(block)),
        }
    }
}

fn read_assistant(record: &Value, node: &mut Node) {
    let Some(message) = record.get("message") else { return };
    let mut reply = Reply {
        message: id_of(message.get("id")).or(node.id).unwrap_or_default(),
        used: 0,
        output: None,
        thinking: None,
        written: 0.0,
        results: 0.0,
    };
    if let Some(usage) = message.get("usage") {
        let mut index = ClaudeIndex::default();
        claude_apply_context(&mut index, text_of(message, "model"), usage);
        reply.used = index.context.used;
        // Until the reply is complete the count is a placeholder.
        if message.get("stop_reason").is_some_and(Value::is_string) {
            let usage = current_usage(usage);
            reply.output = token_count(usage.get("output_tokens")).map(|n| n as f64);
            let details = usage.get("output_tokens_details");
            reply.thinking = token_count(details.and_then(|d| d.get("thinking_tokens"))).map(|n| n as f64);
        }
    }
    for block in list_of(message, "content") {
        match text_of(block, "type") {
            "text" => reply.written += CLAUDE_RATES.text(text_of(block, "text")),
            "thinking" => reply.written += CLAUDE_RATES.text(text_of(block, "thinking")),
            kind if kind.ends_with("tool_result") => {
                reply.results += block.get("content").map_or(0.0, |c| CLAUDE_RATES.content(c));
            }
            kind if kind.ends_with("tool_use") => {
                node.calls.extend(id_of(block.get("id")));
                reply.written += block.get("input").map_or(0.0, |input| CLAUDE_RATES.json(input));
            }
            _ => {}
        }
    }
    node.reply = Some(reply);
}

fn attachment_part(kind: &str) -> ContextPart {
    match kind {
        "skill_listing" => Skills,
        "deferred_tools_delta" | "agent_listing_delta" | "mcp_instructions_delta" => Tools,
        "instructions"
        | "nested_memory"
        | "relevant_memories"
        | "file"
        | "directory"
        | "compact_file_reference"
        | "already_read_file"
        | "pdf_reference"
        | "edited_text_file"
        | "edited_image_file"
        | "plan_file_reference"
        | "selected_lines_in_ide"
        | "mcp_resource" => Files,
        "queued_command" | "teammate_mailbox" | "invoked_skills" => Conversation,
        _ => SystemPrompt,
    }
}

/// The text of an attachment from a version that does not record what it sent.
fn attachment_text(attachment: &Value) -> f64 {
    fn strings(value: &Value) -> f64 {
        match value {
            Value::String(text) => CLAUDE_RATES.text(text),
            Value::Array(items) => items.iter().map(strings).sum(),
            Value::Object(fields) => fields.values().map(strings).sum(),
            _ => 0.0,
        }
    }
    const FIELDS: [&str; 10] = [
        "content",
        "snippet",
        "prompt",
        "text",
        "addedLines",
        "addedBlocks",
        "files",
        "memories",
        "context",
        "planContent",
    ];
    FIELDS.iter().filter_map(|key| attachment.get(*key)).map(strings).sum()
}

// ------------------------------------------------------------------- codex

fn read_codex(path: &Path) -> Option<SessionContext> {
    let state = read_codex_session_state(path);
    let (used, window) = (state.context_tokens, state.context_window);
    (used > 0 && window > 0).then(|| SessionContext::split(used, window, codex_parts(path)))
}

/// A thread seen only through the app server: its last recorded total.
fn read_codex_dots(env: &DetailEnv<'_>, id: &str) -> Option<SessionContext> {
    use crate::codex_dots::{FILE_NAME, LedgerStore};
    let rows = LedgerStore::with_paths(env.data_dir?.join(FILE_NAME), None).rows().ok()?;
    let row = rows.into_iter().rfind(|r| r.thread_id == id && !r.native_backed)?;
    SessionContext::total_only((row.context_tokens, row.context_window))
}

/// The rollout's items since the window started.
#[derive(Default)]
struct Rollout {
    requests: Vec<Request>,
    /// Items of the request being answered, and items that came after.
    sending: Sizes,
    open: Sizes,
    answering: bool,
    /// The session's base instructions, and whether they are an item too.
    base: Option<f64>,
    base_is_item: bool,
    /// The recorded tool definitions.
    tools: Option<f64>,
    last_total: Option<u64>,
}

fn codex_parts(path: &Path) -> Option<Sizes> {
    let mut rollout = Rollout::default();
    each_line(path, |line, whole| {
        if !whole {
            rollout.open.add(ToolResults, IMAGE_TOKENS);
        } else if let Some(record) = parse(line) {
            rollout.push(&record);
        }
    })?;
    // Codex counts the last reply as part of the window.
    let mut sizes = replay(&rollout.requests)?;
    sizes.add(Conversation, rollout.requests.last()?.output.unwrap_or(0.0));
    Some(sizes)
}

impl Rollout {
    fn push(&mut self, record: &Value) {
        let Some(payload) = record.get("payload") else { return };
        match text_of(record, "type") {
            "session_meta" => {
                let base = payload.get("base_instructions").and_then(|b| b.get("text").or(Some(b)));
                let base = base.and_then(Value::as_str).map(|text| OPENAI_RATES.text(text));
                self.base = self.base.or(base);
            }
            "response_item" => {
                if is_codex_output(payload) {
                    if !self.answering {
                        self.sending = std::mem::take(&mut self.open);
                        self.answering = true;
                    }
                } else {
                    let item = self.item(payload);
                    self.open.merge(&item);
                }
            }
            "compacted" => self.compact(payload),
            "event_msg" if text_of(payload, "type") == "token_count" => self.count(payload),
            _ => {}
        }
    }

    /// The window restarts with the summary, or the items Codex kept.
    fn compact(&mut self, payload: &Value) {
        let (base, tools) = (self.base, self.tools);
        *self = Rollout { base, last_total: self.last_total, ..Default::default() };
        for item in list_of(payload, "replacement_history") {
            let sizes = self.item(item);
            self.open.merge(&sizes);
        }
        if self.open == Sizes::default() {
            self.open.add(Conversation, OPENAI_RATES.text(text_of(payload, "message")));
        }
        self.tools = self.tools.or(tools);
    }

    fn count(&mut self, payload: &Value) {
        let Some(info) = payload.get("info") else { return };
        let Some((total, _)) = codex_context(info) else { return };
        let session = info.get("total_token_usage").and_then(|u| token_count(u.get("total_tokens")));
        // The same count is written again when only the rate limits changed.
        if !self.answering && session.is_some() && session == self.last_total {
            return;
        }
        self.last_total = session;
        let last = info.get("last_token_usage");
        let field = |key: &str| token_count(last.and_then(|u| u.get(key))).unwrap_or(0) as f64;
        let output = field("output_tokens").min(total as f64);
        let added = if std::mem::take(&mut self.answering) { &mut self.sending } else { &mut self.open };
        let mut added = std::mem::take(added);
        // The definitions are an item; the first request states them apart.
        let tools = self.tools.filter(|_| self.requests.is_empty()).inspect(|tools| added.add(Tools, -tools));
        self.requests.push(Request {
            used: total as f64 - output,
            added,
            system: if self.base_is_item { Some(0.0) } else { self.base },
            tools,
            output: Some(output),
            thinking: Some(field("reasoning_output_tokens")),
            ..Default::default()
        });
    }

    fn item(&mut self, item: &Value) -> Sizes {
        let mut sizes = Sizes::default();
        match text_of(item, "type") {
            "message" => {
                let kinds = item.get("internal_chat_message_metadata_passthrough");
                let kinds = kinds.map_or(&[][..], |m| list_of(m, "content_item_kinds"));
                for (i, block) in list_of(item, "content").iter().enumerate() {
                    let kind = kinds.get(i).and_then(Value::as_str).unwrap_or("");
                    self.base_is_item |= kind == "model.base_instructions";
                    sizes.add(
                        codex_part(kind, text_of(item, "role"), text_of(block, "text")),
                        OPENAI_RATES.block(block),
                    );
                }
            }
            "additional_tools" => {
                let tools = item.get("tools").map_or(0.0, |t| OPENAI_RATES.json(t));
                if self.requests.is_empty() {
                    self.tools = Some(self.tools.unwrap_or(0.0) + tools);
                }
                sizes.add(Tools, tools);
            }
            "tool_search_output" => sizes.add(Tools, item.get("tools").map_or(0.0, |t| OPENAI_RATES.json(t))),
            "compaction" | "compaction_summary" | "context_compaction" => sizes.add(Conversation, IMAGE_TOKENS),
            kind if kind.ends_with("_output") => {
                sizes.add(ToolResults, item.get("output").map_or(0.0, |o| OPENAI_RATES.content(o)));
            }
            _ => {}
        }
        sizes
    }
}

/// Items the model wrote; their size is the request's recorded output.
fn is_codex_output(item: &Value) -> bool {
    let kind = text_of(item, "type");
    kind == "reasoning" || kind.ends_with("_call") || (kind == "message" && text_of(item, "role") == "assistant")
}

/// By the recorded kind of a message block; older versions record none, so
/// then by the tag it opens with.
fn codex_part(kind: &str, role: &str, text: &str) -> ContextPart {
    let text = text.trim_start();
    let opens = |tags: &[&str]| kind.is_empty() && tags.iter().any(|tag| text.starts_with(tag));
    if kind.contains("skills") || opens(&["<skills_instructions>"]) {
        Skills
    } else if kind.starts_with("tools.") || kind.starts_with("mcp") || opens(&["<tools>", "<apps_instructions>"]) {
        Tools
    } else if kind.starts_with("agents_md")
        || kind.starts_with("memor")
        || opens(&["# AGENTS.md instructions", "<user_instructions>", "<INSTRUCTIONS>"])
    {
        Files
    } else if kind.starts_with("user.") || kind.starts_with("images.") {
        Conversation
    } else if !kind.is_empty()
        || role != "user"
        || opens(&["<environment_context>", "<permissions instructions>", "<turn_aborted>"])
    {
        SystemPrompt
    } else {
        Conversation
    }
}

// ------------------------------------------------------------- other tools

/// Tools that record their total and window themselves, read by the same
/// resolvers that give the session list its context percentage.
fn read_recorded(env: &DetailEnv<'_>, client: &str, id: &str) -> Option<SessionContext> {
    let key = format!("{client}:{id}");
    let now_ms = chrono::Utc::now().timestamp_millis();
    // The resolvers skip sessions that look idle; this one was asked for.
    let last_used = HashMap::from([(key.clone(), now_ms)]);
    let previous: HashMap<String, ResolvedMeta> = HashMap::new();
    let ctx = Ctx { roots: env.roots, home: env.home, now_ms, last_used: &last_used, previous: &previous };
    let session = [(key.clone(), id.to_string(), now_ms)];
    let mut found = match client {
        "antigravity" => antigravity::resolve(&ctx, &session),
        "catpaw" => providers::resolve_catpaw(&ctx, &session),
        "dsh" => dsh::resolve(&ctx, &session),
        "grok" => providers::resolve_grok(&ctx, &session),
        "workbuddy" => crate::session_metadata::buddy::resolve_workbuddy(&ctx, &session),
        _ => return None,
    };
    SessionContext::total_only(found.remove(&key)?.context?)
}

/// OpenCode: the last reply's tokens, and the model's limit from OpenCode's
/// own configuration or model list.
fn read_opencode(home: &Path, id: &str) -> Option<SessionContext> {
    if id.is_empty() {
        return None;
    }
    let (compacted, provider, model, used) = opencode::db_paths(home).iter().find_map(|db| {
        let conn = open_ro(db)?;
        let has = |table: &str, columns: &[&str]| {
            let known = table_columns(&conn, table);
            columns.iter().all(|c| known.contains(*c))
        };
        // Newest first: replies, and the compactions that end their window.
        let current = has("session_message", &["session_id", "type", "seq", "data"]).then_some(
            "SELECT type = 'compaction', json_extract(data,'$.model.providerID'), json_extract(data,'$.model.id'), {tokens}
             FROM session_message WHERE session_id = ? AND type IN ('assistant','compaction') AND json_valid(data)
             ORDER BY seq DESC",
        );
        let legacy = has("message", &["id", "session_id", "time_created", "data"]).then_some(
            "SELECT COALESCE(json_extract(data,'$.summary'), 0) = 1, json_extract(data,'$.providerID'), json_extract(data,'$.modelID'), {tokens}
             FROM message WHERE session_id = ? AND json_valid(data) AND json_extract(data,'$.role') = 'assistant'
             ORDER BY time_created DESC, id DESC",
        );
        let tokens = ["input", "output", "reasoning", "cache.read", "cache.write"]
            .map(|field| format!("json_extract(data,'$.tokens.{field}')"))
            .join(", ");
        [current, legacy].into_iter().flatten().find_map(|sql| {
            let mut stmt = conn.prepare(&sql.replace("{tokens}", &tokens)).ok()?;
            let rows = stmt.query_map([id], |r| {
                let used: f64 = (3..8).map(|i| row_f64(r, i).unwrap_or(0.0).max(0.0)).sum();
                Ok((row_f64(r, 0) == Some(1.0), row_text(r, 1), row_text(r, 2), used))
            });
            rows.ok()?.flatten().find(|(compacted, _, _, used)| *compacted || *used > 0.0)
        })
    })?;
    if compacted {
        return None; // nothing says how much the summary left
    }
    SessionContext::total_only(normalize_context(used, opencode_window(home, &provider, &model)? as f64)?)
}

fn opencode_window(home: &Path, provider: &str, model: &str) -> Option<u64> {
    let dir = |variable: &str, default: &str| {
        env_nonempty(variable).map_or_else(|| home.join(default), std::path::PathBuf::from).join("opencode")
    };
    let limit = ["limit", "context"];
    let config = dir("XDG_CONFIG_HOME", ".config").join("opencode.json");
    let models = dir("XDG_CACHE_HOME", ".cache").join("models.json");
    let configured = ["provider", provider, "models", model].into_iter().chain(limit).collect::<Vec<_>>();
    let listed = [provider, "models", model].into_iter().chain(limit).collect::<Vec<_>>();
    json_number_at(&config, &configured).or_else(|| json_number_at(&models, &listed))
}

/// One number from a large JSON file, without building the rest of it.
fn json_number_at(path: &Path, keys: &[&str]) -> Option<u64> {
    struct At<'a>(&'a [&'a str]);
    impl<'de> DeserializeSeed<'de> for At<'_> {
        type Value = Option<u64>;
        fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
            if self.0.is_empty() {
                let value = <Value as serde::Deserialize>::deserialize(deserializer)?;
                return Ok(value.as_u64().filter(|n| *n > 0));
            }
            deserializer.deserialize_map(self)
        }
    }
    impl<'de> Visitor<'de> for At<'_> {
        type Value = Option<u64>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("an object")
        }
        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut found = None;
            while let Some(key) = map.next_key::<String>()? {
                if key == self.0[0] {
                    found = map.next_value_seed(At(&self.0[1..]))?;
                } else {
                    map.next_value::<IgnoredAny>()?;
                }
            }
            Ok(found)
        }
    }
    let bytes = std::fs::read(path).ok()?;
    At(keys).deserialize(&mut serde_json::Deserializer::from_slice(&bytes)).ok()?
}

/// OMP: the last reply's total, and the model's window from OMP's own
/// configuration or model list.
fn read_omp(home: &Path, path: &Path) -> Option<SessionContext> {
    let mut last = None;
    each_line(path, |line, whole| {
        let Some(record) = whole.then(|| parse(line)).flatten() else { return };
        match text_of(&record, "type") {
            "compaction" | "reset_boundary" => last = None,
            "message" => {
                let Some(message) = record.get("message").filter(|m| text_of(m, "role") == "assistant") else { return };
                let usage = message.get("usage");
                let used: u64 = ["input", "output", "cacheRead", "cacheWrite"]
                    .iter()
                    .filter_map(|key| token_count(usage.and_then(|u| u.get(*key))))
                    .sum();
                // A failed request leaves the window as it was.
                if used > 0 && !matches!(text_of(message, "stopReason"), "error" | "aborted") {
                    last =
                        Some((used, text_of(message, "provider").to_string(), text_of(message, "model").to_string()));
                }
            }
            _ => {}
        }
    })?;
    let (used, provider, model) = last?;
    SessionContext::total_only((used, omp_window(home, &provider, &model)?))
}

fn omp_window(home: &Path, provider: &str, model: &str) -> Option<u64> {
    let agent = home.join(".omp/agent");
    let configured = std::fs::read_to_string(agent.join("models.yml")).ok();
    if let Some(window) = configured.and_then(|text| omp_configured_window(&text, provider, model)) {
        return Some(window);
    }
    let conn = open_ro(&agent.join("models.db"))?;
    let mut stmt = conn.prepare("SELECT models FROM model_cache").ok()?;
    let lists = stmt.query_map([], |r| Ok(row_text(r, 0))).ok()?;
    lists.flatten().find_map(|list| {
        let models: Vec<Value> = serde_json::from_str(&list).ok()?;
        let entry = models.iter().find(|m| text_of(m, "id") == model && text_of(m, "provider") == provider)?;
        token_count(entry.get("contextWindow")).filter(|n| *n > 0)
    })
}

/// `providers.<provider>.models[id = model].contextWindow` from `models.yml`.
/// Reads the block layout OMP documents; any other layout finds nothing.
fn omp_configured_window(text: &str, provider: &str, model: &str) -> Option<u64> {
    let clean = |value: &str| value.trim().trim_matches(['"', '\'']).to_string();
    let (mut in_providers, mut provider_indent) = (false, None);
    let (mut current_provider, mut id, mut window) = (String::new(), String::new(), None);
    for line in text.lines() {
        let line = line.split(" #").next().unwrap_or("").trim_end();
        let body = line.trim_start();
        if body.is_empty() || body.starts_with('#') {
            continue;
        }
        let indent = line.len() - body.len();
        let item = body.strip_prefix("- ");
        let Some((key, value)) = item.unwrap_or(body).split_once(':') else { continue };
        let key = clean(key);
        if indent == 0 {
            in_providers = key == "providers";
        } else if in_providers && item.is_none() && indent <= *provider_indent.get_or_insert(indent) {
            current_provider = key;
            (id, window) = (String::new(), None);
            continue;
        }
        if !in_providers || current_provider != provider {
            continue;
        }
        if item.is_some() {
            (id, window) = (String::new(), None);
        }
        match key.as_str() {
            "id" => id = clean(value),
            "contextWindow" => window = clean(value).replace('_', "").parse::<u64>().ok().filter(|n| *n > 0),
            _ => {}
        }
        if id == model && window.is_some() {
            return window;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use serde_json::json;

    use super::*;
    use crate::session_activity::Roots;

    /// A home directory of its own, removed at the end.
    struct Home(PathBuf);

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tm-context-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        fn write(&self, path: &str, text: &str) {
            let path = self.0.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }

        fn write_lines(&self, path: &str, records: &[Value]) {
            self.write(path, &records.iter().map(|r| format!("{r}\n")).collect::<String>());
        }

        /// A Claude session with this transcript.
        fn claude(&self, id: &str, records: &[Value]) -> SessionContext {
            self.write_lines(&format!(".claude/projects/-srv-app/{id}.jsonl"), records);
            self.read("claude", id).unwrap()
        }

        fn read(&self, client: &str, id: &str) -> Option<SessionContext> {
            let roots = Roots {
                codex_home: self.0.join(".codex"),
                claude_config: self.0.join(".claude"),
                t3_home: self.0.join(".t3"),
            };
            let env = DetailEnv {
                roots: &roots,
                home: &self.0,
                data_dir: None,
                price: None,
                antigravity_roots: &[],
                reasonix_ref: None,
                listed_subagents: &HashSet::new(),
            };
            let context = read_session_context(&env, client, id)?;
            let sum: u64 = context.parts.iter().map(|(_, n)| n).sum();
            assert!(context.parts.is_empty() || sum == context.used, "parts {sum}, used {}", context.used);
            assert!(context.parts.iter().all(|(_, n)| *n > 0));
            assert!(context.parts.is_sorted_by_key(|(part, _)| *part as usize));
            assert_eq!(context.estimated, !context.parts.is_empty());
            Some(context)
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn part(context: &SessionContext, part: ContextPart) -> u64 {
        context.parts.iter().find(|(p, _)| *p == part).map_or(0, |(_, n)| *n)
    }

    #[track_caller]
    fn assert_near(actual: u64, expected: u64, tolerance: f64) {
        let off = (actual as f64 - expected as f64).abs();
        assert!(off <= expected as f64 * tolerance, "{actual} is not within {tolerance} of {expected}");
    }

    /// About `tokens` tokens of made-up prose, by Claude's rates.
    fn prose(tokens: usize) -> String {
        "alpha ".repeat((tokens as f64 / CLAUDE_RATES.word) as usize)
    }

    fn linked(id: &str, parent: &str, mut record: Value) -> Value {
        record["uuid"] = json!(id);
        record["parentUuid"] = if parent.is_empty() { Value::Null } else { json!(parent) };
        record
    }

    fn user(id: &str, parent: &str, text: &str) -> Value {
        linked(id, parent, json!({"type":"user","message":{"role":"user","content":text}}))
    }

    fn result(id: &str, parent: &str, call: &str, text: &str) -> Value {
        let block = json!({"type":"tool_result","tool_use_id":call,"content":[{"type":"text","text":text}]});
        linked(id, parent, json!({"type":"user","message":{"role":"user","content":[block]}}))
    }

    /// A reply to a request that filled `used` tokens; it calls tool `call`.
    fn reply(id: &str, parent: &str, used: u64, output: u64, call: &str) -> Value {
        let content = if call.is_empty() {
            json!([{"type":"text","text":"done"}])
        } else {
            json!([{"type":"tool_use","id":call,"name":"Read","input":{"path":"a"}}])
        };
        let usage = json!({"input_tokens":2,"cache_creation_input_tokens":100,"cache_read_input_tokens":used - 102,
            "output_tokens":output,"output_tokens_details":{"thinking_tokens":0}});
        linked(
            id,
            parent,
            json!({"type":"assistant","message":{"id":format!("msg-{id}"),"role":"assistant","model":"claude-opus-5-5",
                "content":content,"stop_reason":"end_turn","usage":usage}}),
        )
    }

    fn attachment(id: &str, parent: &str, kind: &str, text: &str) -> Value {
        linked(id, parent, json!({"type":"attachment","attachment":{"type":kind},"rendered":[{"content":text}]}))
    }

    fn prompt(id: &str, parent: &str, system: &str, tools: Option<&str>) -> Value {
        let mut attachment = json!({"type":"prompt_snapshot","systemPrompt":[system]});
        if let Some(tools) = tools {
            attachment["tools"] = json!([{"name":"Read","description":"","schema":{"description":tools}}]);
        }
        linked(id, parent, json!({"type":"attachment","attachment":attachment}))
    }

    /// 2 000 system, 10 000 tools, 3 000 skills, 1 000 files, 500 prompt.
    fn opening(tools: bool) -> Vec<Value> {
        let definitions = prose(10_000);
        vec![
            json!({"type":"mode","mode":"default"}),
            user("u1", "", &prose(500)),
            attachment("a1", "u1", "skill_listing", &prose(3000)),
            attachment("a2", "a1", "instructions", &prose(1000)),
            prompt("a3", "a2", &prose(2000), None),
            reply("r1", "a3", 16_500, 200, "c1"),
            prompt("a4", "r1", &prose(2000), tools.then_some(definitions.as_str())),
        ]
    }

    #[test]
    fn a_claude_window_is_the_one_claude_code_compacts_at() {
        let home = Home::new("claude-window");
        let mut last = reply("r2", "a4", 21_000, 700, "");
        last["version"] = json!("2.1.358");
        let mut records = opening(true);
        records.push(last);
        let context = home.claude("s1", &records);
        assert_eq!((context.used, context.window, context.model_window), (21_000, 400_000, 1_000_000));
        assert_eq!(context.free(), Some(379_000));
        // The session list reads the same window.
        let roots = Roots {
            codex_home: home.0.join(".codex"),
            claude_config: home.0.join(".claude"),
            t3_home: home.0.join(".t3"),
        };
        let now_ms = 1_800_000_000_000;
        let query = crate::session_activity::SessionQuery {
            key: "claude:s1".into(),
            client: "claude".into(),
            session_id: "s1".into(),
            last_used_ms: now_ms - 1000,
        };
        let facts = crate::session_activity::read_live_facts(&roots, &[query], now_ms);
        assert_eq!((facts["claude:s1"].context_tokens, facts["claude:s1"].context_window), (21_000, 400_000));
    }

    #[test]
    fn a_claude_session_is_split_by_what_was_sent() {
        let home = Home::new("claude");
        let mut records = opening(true);
        records.extend([
            result("t1", "a4", "c1", &prose(4000)),
            attachment("a5", "t1", "critical_system_reminder", &prose(300)),
            reply("r2", "a5", 21_000, 700, ""),
        ]);
        let context = home.claude("s1", &records);
        assert_eq!((context.used, context.window), (21_000, 1_000_000));
        assert_eq!(context.free(), Some(979_000));
        assert_near(part(&context, SystemPrompt), 2300, 0.03);
        assert_near(part(&context, Tools), 10_000, 0.03);
        assert_near(part(&context, Skills), 3000, 0.03);
        assert_near(part(&context, Files), 1000, 0.03);
        assert_near(part(&context, ToolResults), 4000, 0.03);
        // The prompt and the first reply; the last one is not sent yet.
        assert_near(part(&context, Conversation), 700, 0.03);
    }

    #[test]
    fn unrecorded_tool_definitions_get_what_the_text_leaves_over() {
        let home = Home::new("no-tools");
        let context = home.claude("system-only", &opening(false));
        assert_near(part(&context, SystemPrompt), 2000, 0.03);
        assert_near(part(&context, Tools), 10_000, 0.03);
        assert_near(part(&context, Skills), 3000, 0.03);

        // Neither prompt nor definitions: both are shown, in a usual ratio.
        let bare = home.claude(
            "bare",
            &[
                user("u1", "", &prose(500)),
                reply("r1", "u1", 12_500, 200, "c1"),
                result("t1", "r1", "c1", &prose(6000)),
                reply("r2", "t1", 18_700, 100, ""),
            ],
        );
        assert_near(part(&bare, SystemPrompt) + part(&bare, Tools), 12_000, 0.02);
        assert!(part(&bare, SystemPrompt) > 0 && part(&bare, Tools) > part(&bare, SystemPrompt));
        assert_near(part(&bare, ToolResults), 6000, 0.02);
        assert_near(part(&bare, Conversation), 700, 0.05);

        // Text that cannot fit the recorded total: the total only.
        let context = home.claude("odd", &[user("u1", "", &prose(9000)), reply("r1", "u1", 1000, 5, "")]);
        assert_eq!((context.used, context.parts.len(), context.estimated), (1000, 0, false));
    }

    #[test]
    fn a_compaction_leaves_the_summary_and_the_kept_messages() {
        let home = Home::new("compact");
        let mut records = opening(true);
        records.extend([
            result("t1", "a4", "c1", &prose(300_000)),
            reply("r2", "t1", 316_700, 400, "c2"),
            result("t2", "r2", "c2", &prose(2000)),
        ]);
        let boundary = json!({"type":"system","subtype":"compact_boundary","logicalParentUuid":"t2",
            "compactMetadata":{"preTokens":319_000,"preservedMessages":{"uuids":["t2"],"allUuids":["r2","t2"]}}});
        records.push(linked("b1", "", boundary));
        let compacted = records.clone();
        records.extend([
            linked(
                "u2",
                "b1",
                json!({"type":"user","isCompactSummary":true,"message":{"role":"user","content":prose(1500)}}),
            ),
            prompt("a6", "u2", &prose(2000), None),
            reply("r3", "a6", 15_500, 100, ""),
        ]);
        let context = home.claude("s1", &records);
        assert_eq!(context.used, 15_500);
        assert_near(part(&context, ToolResults), 2000, 0.03);
        assert_near(part(&context, Conversation), 1500, 0.03);
        assert_near(part(&context, Tools), 10_000, 0.03);
        assert_eq!((part(&context, Skills), part(&context, Files)), (0, 0), "not sent again");

        // Compacted, and nothing sent since: no reading, as in the session list.
        home.write_lines(".claude/projects/-srv-app/s2.jsonl", &compacted);
        assert_eq!(home.read("claude", "s2"), None);
    }

    #[test]
    fn only_the_current_branch_counts() {
        let home = Home::new("branches");
        let mut records = opening(true);
        // One reply of two parallel calls, a record per block.
        let mut second = reply("r1b", "r1", 16_500, 200, "c1b");
        second["message"]["id"] = json!("msg-r1");
        records.extend([
            second,
            result("t1", "r1", "c1", &prose(4000)),
            result("t1b", "r1b", "c1b", &prose(5000)),
            // A rewound attempt.
            user("x1", "t1b", &prose(50_000)),
            reply("x2", "x1", 75_900, 900, ""),
            reply("r2", "t1b", 25_700, 100, ""),
        ]);
        let context = home.claude("s1", &records);
        assert_near(part(&context, ToolResults), 9000, 0.03);
        assert_near(part(&context, Conversation), 700, 0.03);
    }

    #[test]
    fn dropped_thinking_and_a_restarted_window() {
        let home = Home::new("dropped");
        let mut records = opening(true);
        let mut thinking = reply("r2", "t1", 20_700, 8000, "");
        thinking["message"]["usage"]["output_tokens_details"]["thinking_tokens"] = json!(7000);
        records.extend([
            result("t1", "a4", "c1", &prose(4000)),
            thinking,
            user("u2", "r2", &prose(1000)),
            // 20 700 + 8 000 + 1 000 without the 7 000 of thinking.
            reply("r3", "u2", 22_700, 100, ""),
        ]);
        let context = home.claude("s1", &records);
        assert_near(part(&context, ToolResults), 4000, 0.03);
        assert_near(part(&context, Conversation), 2700, 0.05);

        // An agent resumed with a fresh window, without a boundary record.
        records.extend([
            user("u3", "r3", &prose(600)),
            attachment("a9", "u3", "skill_listing", &prose(3000)),
            reply("r4", "a9", 15_600, 100, ""),
        ]);
        let context = home.claude("s2", &records);
        assert_eq!(part(&context, ToolResults), 0);
        assert_near(part(&context, Conversation), 600, 0.03);
        assert_near(part(&context, Skills), 3000, 0.03);
    }

    #[test]
    fn a_subagent_has_a_window_of_its_own_and_a_fork_starts_with_its_parents() {
        let home = Home::new("subagent");
        let mut main = opening(true);
        main.extend([result("t1", "a4", "c1", &prose(4000)), reply("r2", "t1", 20_700, 300, "c2")]);
        home.claude("main", &main);
        let folder = ".claude/projects/-srv-app/main/subagents";
        home.write_lines(
            &format!("{folder}/agent-1.jsonl"),
            &[
                user("s1", "", &prose(400)),
                prompt("s2", "s1", &prose(800), None),
                reply("s3", "s2", 6200, 50, "k1"),
                prompt("s4", "s3", &prose(800), Some(&prose(5000))),
                result("s5", "s4", "k1", &prose(2000)),
                reply("s6", "s5", 8250, 10, ""),
            ],
        );
        let own = home.read("claude", "agent-1").unwrap();
        assert_eq!(own.used, 8250);
        assert_near(part(&own, Tools), 5000, 0.03);
        assert_near(part(&own, ToolResults), 2000, 0.03);

        home.write_lines(
            &format!("{folder}/agent-2.jsonl"),
            &[
                json!({"type":"fork-context-ref","parentSessionId":"main","parentLastUuid":"t1"}),
                reply("f1", "", 20_700, 300, "k1"),
                user("f2", "f1", &prose(1000)),
                reply("f3", "f2", 22_000, 10, ""),
            ],
        );
        let fork = home.read("claude", "agent-2").unwrap();
        assert_near(part(&fork, ToolResults), 4000, 0.03);
        assert_near(part(&fork, Skills), 3000, 0.03);
        assert_near(part(&fork, Conversation), 2000, 0.03);
    }

    #[test]
    fn chinese_text_weighs_more_than_its_length() {
        let home = Home::new("chinese");
        let mut records = opening(true);
        // As many characters each; together 6 000 tokens.
        records.extend([
            result("t1", "a4", "c1", &"数据".repeat(2000)),
            user("u2", "t1", &"alpha ".repeat(4000 / 6)),
            reply("r2", "u2", 22_700, 100, ""),
        ]);
        let context = home.claude("s1", &records);
        let (results, talk) = (part(&context, ToolResults), part(&context, Conversation) - 700);
        assert_near(results + talk, 6000, 0.02);
        assert!(results > 4 * talk, "{results} and {talk}");
    }

    #[test]
    fn damaged_records_are_passed_over() {
        let home = Home::new("damaged");
        let file = |id: &str| format!(".claude/projects/-srv-app/{id}.jsonl");
        home.write(&file("empty"), "");
        home.write(&file("noise"), "{\n[]\n\u{0}\n{\"type\":\"assistant\"}\n{\"type\":\"user\",\"uuid\":5}\n");
        assert_eq!(home.read("claude", "empty"), None);
        assert_eq!(home.read("claude", "noise"), None);
        assert_eq!(home.read("claude", "missing"), None);
        assert_eq!(home.read("claude", "../escape"), None);

        // Odd fields, a cut line, and a parent that was never written.
        let mut text: String = opening(true).iter().map(|r| format!("{r}\n")).collect();
        for record in [
            linked("z1", "a4", json!({"type":"user","message":{"content":7}})),
            linked("z2", "z1", json!({"type":"attachment","attachment":[]})),
            linked("z3", "z2", json!({"type":"assistant","message":{"usage":"?","content":{}}})),
            result("t1", "gone", "c1", &prose(4000)),
        ] {
            text += &format!("{record}\n");
        }
        text += "{\"type\":\"user\",\"uuid\":\"cut\n";
        text += &format!("{}\n", reply("r2", "t1", 20_700, 100, ""));
        home.write(&file("odd"), &text);
        let context = home.read("claude", "odd").unwrap();
        assert_near(part(&context, ToolResults), 4000, 0.03);
        assert_near(part(&context, Skills), 3000, 0.03);
    }

    #[test]
    fn a_record_over_the_limit_is_not_kept() {
        let home = Home::new("long");
        let long = home.0.join("long.jsonl");
        let mut bytes = b"{\"tool_result\":\"".to_vec();
        bytes.resize(MAX_LINE_BYTES + 100, b'x');
        bytes.extend_from_slice(b"\n{}\n");
        std::fs::write(&long, bytes).unwrap();
        let mut lines = Vec::new();
        each_line(&long, |line, whole| lines.push((line.len(), whole))).unwrap();
        assert_eq!(lines, [(LONG_LINE_HEAD_BYTES, false), (2, true)]);
    }

    fn token_count_event(input: u64, output: u64, session: u64) -> Value {
        json!({"type":"event_msg","payload":{"type":"token_count","info":{
            "last_token_usage":{"input_tokens":input,"output_tokens":output,"reasoning_output_tokens":0,"total_tokens":input + output},
            "total_token_usage":{"total_tokens":session},"model_context_window":258_400}}})
    }

    fn item(payload: Value) -> Value {
        json!({"type":"response_item","payload":payload})
    }

    fn message(role: &str, blocks: &[(&str, &str)]) -> Value {
        let content: Vec<Value> = blocks.iter().map(|(_, text)| json!({"type":"input_text","text":text})).collect();
        let kinds: Vec<&str> = blocks.iter().map(|(kind, _)| *kind).collect();
        item(json!({"type":"message","role":role,"content":content,
            "internal_chat_message_metadata_passthrough":{"content_item_kinds":kinds}}))
    }

    #[test]
    fn a_codex_rollout_is_split_and_includes_the_last_reply() {
        let home = Home::new("codex");
        let words = |tokens: usize| "alpha ".repeat(tokens);
        let id = "rollout-2026-12-18T10-00-00-0000";
        let path = format!(".codex/sessions/2026/12/18/{id}.jsonl");
        let call = |id: &str| item(json!({"type":"function_call","name":"exec","call_id":id,"arguments":"{}"}));
        let output = |id: &str, text: &str| item(json!({"type":"function_call_output","call_id":id,"output":text}));
        let mut records = vec![
            json!({"type":"session_meta","payload":{"id":"n1","base_instructions":{"text":words(4000)}}}),
            item(json!({"type":"additional_tools","tools":[{"name":"exec","description":words(6000)}]})),
            message("developer", &[("model.base_instructions", &words(4000))]),
            message(
                "developer",
                &[("host_skills.instructions", &words(500)), ("permissions.instructions", &words(300))],
            ),
            message(
                "user",
                &[("agents_md.instructions", &words(1000)), ("environments.environment_context", &words(200))],
            ),
            message("user", &[("user.text", &words(100))]),
            call("c1"),
            // Written before the count of the request that asked for it.
            output("c1", &words(3000)),
            token_count_event(12_100, 50, 12_150),
            token_count_event(12_100, 50, 12_150),
            message("assistant", &[("unknown", "done")]),
            token_count_event(15_150, 400, 27_700),
        ];
        home.write_lines(&path, &records);
        let context = home.read("codex", id).unwrap();
        assert_eq!((context.used, context.window), (15_550, 258_400));
        assert_near(part(&context, SystemPrompt), 4500, 0.03);
        assert_near(part(&context, Tools), 6000, 0.03);
        assert_near(part(&context, Skills), 500, 0.03);
        assert_near(part(&context, Files), 1000, 0.03);
        assert_near(part(&context, ToolResults), 3000, 0.03);
        assert_near(part(&context, Conversation), 550, 0.03);

        // An older rollout: base instructions in the header, no definitions.
        let old: Vec<Value> = records.iter().filter(|r| r["payload"]["type"] != "additional_tools").cloned().collect();
        home.write_lines(&path, &[&old[..1], &old[2..]].concat());
        let context = home.read("codex", id).unwrap();
        assert_near(part(&context, SystemPrompt), 4500, 0.03);
        assert_near(part(&context, Tools), 6000, 0.03);

        // Compacted: the summary replaces everything but prompt and tools.
        records.extend([
            json!({"type":"compacted","payload":{"message":words(800)}}),
            message("user", &[("user.text", &words(100))]),
            message("assistant", &[("unknown", "done")]),
            token_count_event(10_900, 20, 38_620),
        ]);
        home.write_lines(&path, &records);
        let context = home.read("codex", id).unwrap();
        assert_eq!((context.used, part(&context, ToolResults)), (10_920, 0));
        assert_near(part(&context, Conversation), 920, 0.03);
        assert_near(part(&context, Tools), 6000, 0.03);
    }

    #[test]
    fn codex_blocks_without_a_kind_go_by_their_tag() {
        assert_eq!(codex_part("", "user", "fix the build"), Conversation);
        assert_eq!(codex_part("", "user", "<environment_context>"), SystemPrompt);
        assert_eq!(codex_part("", "user", "# AGENTS.md instructions for /srv"), Files);
        assert_eq!(codex_part("", "developer", "<skills_instructions>"), Skills);
        assert_eq!(codex_part("", "developer", "Be brief."), SystemPrompt);
        assert_eq!(codex_part("exec.command_sessions", "developer", ""), SystemPrompt);
    }

    #[test]
    fn tools_without_recorded_prompts_give_the_total_only() {
        let home = Home::new("totals");
        let reply = |model: &str, input: u64, stop: &str| {
            json!({"type":"message","message":{"role":"assistant","provider":"local","model":model,"stopReason":stop,
                "usage":{"input":input,"output":500,"cacheRead":1000,"cacheWrite":0}}})
        };
        let folder = ".omp/agent/sessions/-srv";
        let header = |id: &str| json!({"type":"session","id":id});
        home.write(
            ".omp/agent/models.yml",
            "providers:\n  other:\n    models:\n      - id: m1\n        contextWindow: 5\n  local:\n    baseUrl: http://127.0.0.1:1\n    models:\n      - id: m0\n      - id: \"m1\" # main\n        name: M\n        contextWindow: 200000\n",
        );
        home.write_lines(
            &format!("{folder}/x_o1.jsonl"),
            &[header("o1"), reply("m1", 8000, "stop"), reply("m1", 0, "error")],
        );
        let context = home.read("omp", "o1").unwrap();
        assert_eq!(context, SessionContext { window: 200_000, used: 9500, ..Default::default() });
        // No window on record, or a compaction since the last reply.
        home.write_lines(&format!("{folder}/x_o2.jsonl"), &[header("o2"), reply("m0", 8000, "stop")]);
        home.write_lines(
            &format!("{folder}/x_o3.jsonl"),
            &[header("o3"), reply("m1", 8000, "stop"), json!({"type":"compaction"})],
        );
        assert_eq!((home.read("omp", "o2"), home.read("omp", "o3")), (None, None));

        assert_eq!(home.read("kimi", "k1"), None);
        assert_eq!(home.read("workbuddy", "w1"), None);
        assert_eq!(home.read("codex", "rollout-2026-01-01T00-00-00-0"), None);
        assert_eq!(SessionContext { used: 5, ..Default::default() }.free(), None);
        assert_eq!(SessionContext { used: 5, window: 3, ..Default::default() }.free(), Some(0));
    }

    #[test]
    fn opencode_reads_the_last_reply_and_the_models_limit() {
        // Set on the host, these would point the reader elsewhere.
        if ["OPENCODE_DB", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"]
            .iter()
            .any(|k| env_nonempty(k).is_some())
        {
            return;
        }
        let home = Home::new("opencode");
        home.write(
            ".cache/opencode/models.json",
            r#"{"p":{"models":{"m":{"id":"m","limit":{"context":128000}}}},"q":1}"#,
        );
        home.write(".local/share/opencode/keep", "");
        let conn = rusqlite::Connection::open(home.0.join(".local/share/opencode/opencode.db")).unwrap();
        conn.execute_batch(
            r#"CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               INSERT INTO message VALUES ('m1','s1','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":900,"output":50,"reasoning":20,"cache":{"read":3000,"write":30}}}',1);
               INSERT INTO message VALUES ('m2','s1','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":0,"output":0}}',2);
               INSERT INTO message VALUES ('m1','s2','{"role":"assistant","providerID":"p","modelID":"gone","tokens":{"input":900}}',1);
               INSERT INTO message VALUES ('m1','s3','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":900}}',1);
               INSERT INTO message VALUES ('m2','s3','{"role":"assistant","summary":true,"providerID":"p","modelID":"m","tokens":{"input":900}}',2);"#,
        )
        .unwrap();
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!((context.used, context.window, context.parts.len()), (4000, 128_000, 0));
        assert_eq!(home.read("opencode", "s2"), None, "no window on record");
        assert_eq!(home.read("opencode", "s3"), None, "compacted");
    }

    #[test]
    fn rounding_keeps_the_total() {
        let sizes = Sizes([1.0, 1.0, 1.0, 0.0, 0.2, 1e-9]);
        for total in [1, 2, 3, 10, 1001] {
            let parts = sizes.rounded_to(total);
            assert_eq!(parts.iter().map(|(_, n)| n).sum::<u64>(), total);
            assert!(parts.iter().all(|(part, n)| *part != Files && *n > 0));
        }
        assert!(Sizes::default().rounded_to(5).is_empty());
    }
}
