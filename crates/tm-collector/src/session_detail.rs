//! Prompt-level Session Details (`src/shared/sessionDetail.js`
//! `readSessionDetail`, its Claude / Codex / Pi transcript parsers,
//! `groupEvents`, `filterExchangesByPeriod`, `distributeCost`,
//! `sumRealCost`, plus `renderer/sessionDetail.js` `exchangeRows`).
//!
//! A transcript is read once, read-only, line by line; a record over 16 MiB
//! fails the read (`line-too-large`) instead of dropping usage.
//!
//! Readers: Claude, Codex (rollout, else the Codex Dots ledger), Pi / OMP /
//! Senpi, CodeBuddy / WorkBuddy (transcripts, else the CodeBuddy extension
//! store: `readCodebuddyExtensionSessionDetail`), OpenCode
//! (`readOpenCodeSessionDetail`), Antigravity and DSH
//! (`providers/antigravity|dsh/sessionDetail.js`), with the Windows WSL home
//! fallback of `sessionDetailResolver.js` (`resolveSessionDetailForPlatform`).
//! Upstream has none for Droid ([`droid`]), Grok ([`grok`]) and an Antigravity
//! session that is only in the scanner's cache ([`antigravity_cache`]).
//!
//! Reasonix branches (`providers/reasonix/sessionDetail.js`) open from the
//! native rows `session_metadata::reasonix` lists, by their session ref.

// Per-file caches keyed by fingerprint use nested tuple maps.
#![allow(clippy::type_complexity)]

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, TimeZone};
use serde_json::Value;
use tm_core::usage::{Session, Totals};

use crate::claude_replies::{self, Replies, Uses, reply_key};
use crate::session_activity::{
    Roots, claude_session_files, claude_subagent_files, claude_subagents_of, codex_session_file, is_safe_session_id,
};

mod antigravity_cache;
pub(crate) mod droid;
mod grok;

const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

/// One turn's token split (`makeTokens`): `reasoning` is a subset of output.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub reasoning: u64,
    pub total: u64,
}

impl Tokens {
    pub fn new(input: u64, output: u64, cache_read: u64, cache_write: u64, reasoning: u64) -> Self {
        Tokens { input, output, cache_read, cache_write, reasoning, total: input + output + cache_read + cache_write }
    }

    /// Buddy usage counts reasoning additively (`buddyUsageTokens`).
    fn buddy(t: &crate::session_metadata::buddy::BuddyTokens) -> Self {
        Tokens {
            input: t.input,
            output: t.output,
            cache_read: t.cache_read,
            cache_write: t.cache_write,
            reasoning: t.reasoning,
            total: t.total,
        }
    }

    /// A Claude reply's `usage`. `iterations` repeats these counters and is
    /// not read, as in the scan.
    pub(crate) fn claude(usage: &Value) -> Self {
        Tokens::new(
            num(usage.get("input_tokens")),
            num(usage.get("output_tokens")),
            num(usage.get("cache_read_input_tokens")),
            num(usage.get("cache_creation_input_tokens")),
            0,
        )
    }

    /// Raises each counter to the other record's where that one is higher.
    pub(crate) fn raise_to(&mut self, other: &Tokens) {
        *self = Tokens::new(
            self.input.max(other.input),
            self.output.max(other.output),
            self.cache_read.max(other.cache_read),
            self.cache_write.max(other.cache_write),
            self.reasoning.max(other.reasoning),
        );
    }

    fn add(&mut self, other: &Tokens) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.reasoning += other.reasoning;
        self.total += other.total;
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Event {
    Prompt { timestamp: String, text: String },
    Turn(Turn),
}

/// One usage-bearing record in an exchange.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Turn {
    /// Non-reply usage (`compaction-summary`, `tool-usage`, …).
    pub kind: Option<String>,
    pub timestamp: String,
    pub tokens: Tokens,
    pub tokens_available: bool,
    pub tools: Vec<String>,
    pub cost: f64,
    /// The request's model (Codex Dots ledger rows).
    pub model: String,
    pub unpriced: u64,
}

/// One prompt and the replies it produced.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Exchange {
    pub prompt_preview: String,
    pub started_at: String,
    pub ended_at: String,
    pub turn_count: usize,
    pub tools: Vec<String>,
    pub tokens: Tokens,
    pub tokens_available: bool,
    pub cost: f64,
    pub unpriced: u64,
    pub turns: Vec<Turn>,
}

/// `readSessionDetail`'s result.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SessionDetail {
    pub found: bool,
    /// `line-too-large` / `read-failed`
    pub error: Option<&'static str>,
    /// Codex's verified conversation id (the `session_meta` header).
    pub canonical_session_id: String,
    pub exchanges: Vec<Exchange>,
    /// The subagents whose usage the scan counts inside this Claude session,
    /// newest first. One with an accounting row of its own is not repeated.
    pub subagents: Vec<Session>,
    pub token_data_unavailable: bool,
}

/// The period a row was opened from (`withinPeriod`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetailPeriod {
    Total,
    Today,
    Month,
    /// Inclusive local days.
    Range(String, String),
}

fn uniq(tools: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    tools.into_iter().filter(|t| !t.is_empty() && seen.insert(t.clone())).collect()
}

fn num(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_f64().filter(|f| f.is_finite() && *f > 0.0).map_or(0, |f| f as u64),
        Some(Value::String(s)) => {
            s.trim().parse::<f64>().ok().filter(|f| f.is_finite() && *f > 0.0).map_or(0, |f| f as u64)
        }
        _ => 0,
    }
}

fn fnum(v: Option<&Value>) -> f64 {
    v.and_then(Value::as_f64).filter(|f| f.is_finite()).unwrap_or(0.0)
}

/// `cleanPromptText`: drop the long `[Image: source: …]` duplicates.
fn clean_prompt_text(text: &str) -> String {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"\[Image:[^\]]*\]").expect("regex"));
    re.replace_all(text, "").split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `isSyntheticClaudePrompt`
fn is_synthetic_claude_prompt(text: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let t = text.trim();
    if t.is_empty() {
        return false;
    }
    if t.starts_with("[Request interrupted") || t.starts_with("Base directory for this skill:") {
        return true;
    }
    RE.get_or_init(|| {
        regex::Regex::new(r"^</?(command-name|command-message|command-args|local-command-stdout|local-command-caveat|bash-input|bash-stdout|bash-stderr|system-reminder)\b").expect("regex")
    })
    .is_match(t)
}

/// `claudePromptText`
fn claude_prompt_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => {
            if is_synthetic_claude_prompt(s) {
                return None;
            }
            Some(clean_prompt_text(s)).filter(|t| !t.is_empty())
        }
        Value::Array(parts) => {
            let kind = |p: &Value| p.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            if parts.iter().any(|p| kind(p) == "tool_result") {
                return None;
            }
            let texts: Vec<String> = parts
                .iter()
                .filter(|p| kind(p) == "text")
                .map(|p| p.get("text").and_then(Value::as_str).unwrap_or("").to_string())
                .collect();
            if texts.iter().any(|t| is_synthetic_claude_prompt(t)) {
                return None;
            }
            let joined =
                texts.iter().map(|t| clean_prompt_text(t)).filter(|t| !t.is_empty()).collect::<Vec<_>>().join(" ");
            let joined = joined.split_whitespace().collect::<Vec<_>>().join(" ");
            if !joined.is_empty() {
                return Some(joined);
            }
            parts.iter().any(|p| kind(p) == "image").then(|| "[image]".to_string())
        }
        _ => None,
    }
}

fn ts(obj: &Value) -> String {
    str_of(obj, "timestamp").to_string()
}

/// A text field, empty when there is none.
fn str_of<'a>(value: &'a Value, field: &str) -> &'a str {
    value.get(field).and_then(Value::as_str).unwrap_or("")
}

/// A user's text without the reminders a tool adds; `None` when nothing else
/// is in it.
fn typed(text: &str) -> Option<String> {
    static REMINDER: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let reminder =
        REMINDER.get_or_init(|| regex::Regex::new(r"(?s)<system-reminder>.*?</system-reminder>").expect("regex"));
    let text = reminder.replace_all(text, " ");
    if is_synthetic_claude_prompt(&text) {
        return None;
    }
    Some(clean_prompt_text(&text)).filter(|text| !text.is_empty())
}

/// The tools called in a message's content blocks.
fn tool_names(content: Option<&Value>) -> Vec<String> {
    let blocks = content.and_then(Value::as_array).into_iter().flatten();
    let calls = blocks.filter(|block| matches!(str_of(block, "type"), "tool_use" | "tool_call" | "tool-call"));
    let name = |block| Some(str_of(block, "name")).filter(|name| !name.is_empty()).unwrap_or(str_of(block, "toolName"));
    uniq(calls.map(|block| name(block).trim().to_string()).collect())
}

/// One Claude transcript's events, and where each reply is among them.
#[derive(Default)]
struct ClaudeTranscript {
    events: Vec<Event>,
    /// `claude_replies::reply_key` to the index of its turn in `events`.
    replies: HashMap<String, usize>,
}

impl ClaudeTranscript {
    fn usage(&self) -> Replies {
        let turn = |index: &usize| match &self.events[*index] {
            Event::Turn(turn) => turn.tokens,
            Event::Prompt { .. } => Tokens::default(),
        };
        self.replies.iter().map(|(key, index)| (key.clone(), turn(index))).collect()
    }

    /// Leaves each reply's usage only in the transcript it is counted in.
    fn settle(&mut self, path: &Path, counted: &HashMap<&str, (&Path, Tokens)>) {
        for (key, index) in &self.replies {
            if let Some((owner, tokens)) = counted.get(key.as_str())
                && let Event::Turn(turn) = &mut self.events[*index]
            {
                turn.tokens = if *owner == path { *tokens } else { Tokens::default() };
            }
        }
    }
}

/// `parseClaudeTranscriptLines`: resume replays (repeated `uuid`) and
/// content-block splits (one reply over several records) count once.
///
/// Unlike upstream, a reply's usage is the highest of its records, not the
/// first: the first is written before the output is complete.
fn parse_claude(lines: &[Value]) -> ClaudeTranscript {
    let mut events: Vec<Event> = Vec::new();
    let mut seen = HashSet::new();
    let mut replies: HashMap<String, usize> = HashMap::new();
    for obj in lines {
        if let Some(uuid) = obj.get("uuid").and_then(Value::as_str).filter(|u| !u.is_empty())
            && !seen.insert(uuid)
        {
            continue;
        }
        let message = obj.get("message").unwrap_or(&Value::Null);
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "assistant"
            && let Some(u) = message.get("usage").filter(|u| !u.is_null())
        {
            let tools: Vec<String> = message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("tool_use"))
                .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_string))
                .collect();
            let tokens = Tokens::claude(u);
            let key = message
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(|id| reply_key(id, obj.get("requestId").and_then(Value::as_str)));
            if let Some(key) = &key
                && let Some(&index) = replies.get(key)
            {
                if let Event::Turn(turn) = &mut events[index] {
                    turn.tokens.raise_to(&tokens);
                    let mut all = std::mem::take(&mut turn.tools);
                    all.extend(tools);
                    turn.tools = uniq(all);
                }
                continue;
            }
            if let Some(key) = key {
                replies.insert(key, events.len());
            }
            events.push(Event::Turn(Turn {
                timestamp: ts(obj),
                tokens,
                tokens_available: true,
                tools: uniq(tools),
                ..Default::default()
            }));
        } else if kind == "user"
            && let Some(text) = claude_prompt_text(message.get("content"))
        {
            events.push(Event::Prompt { timestamp: ts(obj), text });
        }
    }
    ClaudeTranscript { events, replies }
}

/// `codexPromptText`: the request after the IDE context block.
fn codex_prompt_text(raw: &str) -> String {
    let marker = "## My request for Codex:";
    match raw.find(marker) {
        Some(i) => clean_prompt_text(&raw[i + marker.len()..]),
        None => clean_prompt_text(raw),
    }
}

fn count_marker(count: usize, one: &str, many: &str) -> String {
    match count {
        0 => String::new(),
        1 => one.to_string(),
        n => format!("[{n} {many}]"),
    }
}

/// `codexResponseItemPrompt`
fn codex_response_item_prompt(payload: &Value) -> Option<String> {
    if payload.get("type").and_then(Value::as_str) != Some("message")
        || payload.get("role").and_then(Value::as_str) != Some("user")
    {
        return None;
    }
    let content: Vec<&Value> =
        payload.get("content").and_then(Value::as_array).map(|a| a.iter().collect()).unwrap_or_default();
    let kinds = payload
        .get("internal_chat_message_metadata_passthrough")
        .and_then(|m| m.get("content_item_kinds"))
        .and_then(Value::as_array);
    let selected: Vec<&Value> = content
        .iter()
        .enumerate()
        .filter(|(i, _)| kinds.is_none_or(|k| k.get(*i).and_then(Value::as_str).unwrap_or("").starts_with("user.")))
        .map(|(_, p)| *p)
        .collect();
    if kinds.is_some() && selected.is_empty() {
        return None;
    }
    let kind = |p: &Value| p.get("type").and_then(Value::as_str).unwrap_or("").to_string();
    let text = codex_prompt_text(
        &selected
            .iter()
            .filter(|p| kind(p) == "input_text")
            .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
            .collect::<Vec<_>>()
            .join("\n"),
    );
    let images = count_marker(selected.iter().filter(|p| kind(p) == "input_image").count(), "[image]", "images");
    let audio = count_marker(selected.iter().filter(|p| kind(p) == "input_audio").count(), "[audio]", "audio clips");
    let label = [images, audio, text].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
    (!label.is_empty()).then_some(label)
}

fn codex_tool_name(payload: &Value) -> String {
    ["name", "tool_name", "tool"]
        .iter()
        .find_map(|k| payload.get(*k).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or("")
        .to_string()
}

/// `parseCodexTranscriptData`
fn parse_codex(lines: &[Value]) -> (Vec<Event>, String) {
    #[derive(Clone)]
    struct Adjacent {
        response_item: bool,
        index: usize,
        text: String,
    }
    let uuid = regex::Regex::new(r"(?i)^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$").expect("regex");
    let mut events: Vec<Event> = Vec::new();
    let mut canonical = String::new();
    let mut saw_meta = false;
    let mut pending: Vec<String> = Vec::new();
    let mut adjacent: Option<Adjacent> = None;
    let mut previous_checkpoint: Option<String> = None;
    for obj in lines {
        let previous = adjacent.take();
        let empty = Value::Null;
        let payload = obj.get("payload").unwrap_or(&empty);
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "session_meta" && !saw_meta {
            saw_meta = true;
            let id = payload.get("id").and_then(Value::as_str).unwrap_or("").trim();
            if uuid.is_match(id) {
                canonical = id.to_string();
            }
        }
        if (kind == "response_item" && matches!(ptype, "function_call" | "custom_tool_call" | "tool_search_call"))
            || (kind == "event_msg" && ptype == "mcp_tool_call_end")
        {
            let name = codex_tool_name(payload);
            if !name.is_empty() {
                pending.push(name);
            }
        } else if kind == "event_msg" && ptype == "user_message" {
            let raw = payload.get("message").or_else(|| payload.get("text")).and_then(Value::as_str).unwrap_or("");
            let text = codex_prompt_text(raw);
            let images = payload.get("images").and_then(Value::as_array).map_or(0, Vec::len)
                + payload.get("local_images").and_then(Value::as_array).map_or(0, Vec::len);
            let marker = count_marker(images, "[image]", "images");
            let label = [marker, text].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            if !label.is_empty() {
                let prompt = Event::Prompt { timestamp: ts(obj), text: label.clone() };
                match &previous {
                    Some(p) if p.response_item && p.index + 1 == events.len() && p.text == label => {
                        events[p.index] = prompt;
                    }
                    _ => events.push(prompt),
                }
                adjacent = Some(Adjacent { response_item: false, index: events.len() - 1, text: label });
            }
        } else if kind == "response_item" {
            if let Some(label) = codex_response_item_prompt(payload) {
                let twin = previous
                    .as_ref()
                    .is_some_and(|p| !p.response_item && p.index + 1 == events.len() && p.text == label);
                if !twin {
                    events.push(Event::Prompt { timestamp: ts(obj), text: label.clone() });
                }
                adjacent = Some(Adjacent { response_item: true, index: events.len().saturating_sub(1), text: label });
            }
        } else if kind == "event_msg" && ptype == "token_count" {
            let Some(u) = payload.get("info").and_then(|i| i.get("last_token_usage")).filter(|u| !u.is_null()) else {
                continue;
            };
            let cache_read = num(u.get("cached_input_tokens"));
            let tokens = Tokens::new(
                num(u.get("input_tokens")).saturating_sub(cache_read),
                num(u.get("output_tokens")),
                cache_read,
                0,
                num(u.get("reasoning_output_tokens")),
            );
            if tokens.total == 0 {
                pending.clear();
                continue;
            }
            let timestamp = ts(obj);
            let cumulative = payload.get("info").and_then(|i| i.get("total_token_usage"));
            let total = cumulative.and_then(|c| c.get("total_tokens")).and_then(Value::as_u64).unwrap_or(0);
            let checkpoint = (!timestamp.is_empty() && total > 0).then(|| {
                let c = cumulative.expect("checked");
                format!(
                    "{timestamp}:{total}:{}:{}:{}:{}:{}:{}:{}:{}",
                    num(c.get("input_tokens")),
                    num(c.get("cached_input_tokens")),
                    num(c.get("output_tokens")),
                    num(c.get("reasoning_output_tokens")),
                    tokens.input,
                    tokens.cache_read,
                    tokens.output,
                    tokens.reasoning
                )
            });
            if checkpoint.is_some() && checkpoint == previous_checkpoint {
                continue;
            }
            previous_checkpoint = checkpoint;
            events.push(Event::Turn(Turn {
                timestamp,
                tokens,
                tokens_available: true,
                tools: uniq(std::mem::take(&mut pending)),
                ..Default::default()
            }));
        }
    }
    (events, canonical)
}

/// `piPromptText`
fn pi_prompt_text(content: Option<&Value>) -> Option<String> {
    match content? {
        Value::String(s) => Some(clean_prompt_text(s)).filter(|t| !t.is_empty()),
        Value::Array(parts) => {
            let kind = |p: &Value| p.get("type").and_then(Value::as_str).unwrap_or("").to_string();
            let text = parts
                .iter()
                .filter(|p| kind(p) == "text")
                .map(|p| p.get("text").and_then(Value::as_str).unwrap_or(""))
                .collect::<Vec<_>>()
                .join(" ");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                return Some(text);
            }
            let images = parts.iter().filter(|p| kind(p) == "image").count();
            (images > 0).then(|| count_marker(images, "[image]", "images"))
        }
        _ => None,
    }
}

/// `parsePiTranscriptLines` (Pi, OMP, Senpi): reported per-operation costs.
fn parse_pi(lines: &[Value]) -> Vec<Event> {
    let mut events = Vec::new();
    for obj in lines {
        let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
        let message = if kind == "message" { obj.get("message").cloned().unwrap_or(Value::Null) } else { Value::Null };
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        if role == "user" {
            if let Some(text) = pi_prompt_text(message.get("content")) {
                events.push(Event::Prompt { timestamp: ts(obj), text });
            }
            continue;
        }
        let (usage, turn_kind): (Option<&Value>, Option<&str>) = if role == "assistant" || role == "toolResult" {
            (message.get("usage"), (role == "toolResult").then_some("tool-usage"))
        } else if matches!(kind, "compaction" | "branch_summary" | "usage") {
            let t = match kind {
                "compaction" => "compaction-summary",
                "branch_summary" => "branch-summary",
                _ if obj.get("kind").and_then(Value::as_str) == Some("cache_warm") => "cache-warm",
                _ => "usage",
            };
            (obj.get("usage"), Some(t))
        } else {
            (None, None)
        };
        let Some(u) = usage.filter(|u| u.is_object()) else { continue };
        let tools: Vec<String> = if role == "assistant" {
            message
                .get("content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|p| p.get("type").and_then(Value::as_str) == Some("toolCall"))
                .filter_map(|p| p.get("name").and_then(Value::as_str).map(str::to_string))
                .collect()
        } else {
            Vec::new()
        };
        events.push(Event::Turn(Turn {
            kind: turn_kind.map(str::to_string),
            timestamp: ts(obj),
            tokens: Tokens::new(
                num(u.get("input")),
                num(u.get("output")),
                num(u.get("cacheRead")),
                num(u.get("cacheWrite")),
                num(u.get("reasoning").or_else(|| u.get("reasoningTokens"))),
            ),
            tokens_available: true,
            tools: uniq(tools),
            cost: fnum(u.get("cost").and_then(|c| c.get("total"))),
            ..Default::default()
        }));
    }
    events
}

const NON_REPLY: [&str; 6] =
    ["compaction-summary", "assistant-attempt", "branch-summary", "tool-usage", "cache-warm", "usage"];

fn finalize(ex: &mut Exchange) {
    ex.turn_count = ex.turns.iter().filter(|t| t.kind.as_deref().is_none_or(|k| !NON_REPLY.contains(&k))).count();
    ex.tools = uniq(ex.turns.iter().flat_map(|t| t.tools.clone()).collect());
    ex.tokens_available = ex.turns.iter().all(|t| t.tokens_available);
    ex.unpriced = ex.turns.iter().map(|t| t.unpriced).sum();
}

fn new_exchange(prompt: &str, timestamp: &str) -> Exchange {
    Exchange {
        prompt_preview: prompt.to_string(),
        started_at: timestamp.to_string(),
        ended_at: timestamp.to_string(),
        tokens_available: true,
        ..Default::default()
    }
}

/// `groupEvents`: every prompt opens an exchange; turns join the open one.
fn group_events(events: Vec<Event>) -> Vec<Exchange> {
    let mut exchanges: Vec<Exchange> = Vec::new();
    for event in events {
        match event {
            Event::Prompt { timestamp, text } => {
                if let Some(last) = exchanges.last_mut() {
                    finalize(last);
                }
                exchanges.push(new_exchange(&text, &timestamp));
            }
            Event::Turn(turn) => {
                if exchanges.is_empty() {
                    exchanges.push(new_exchange("", &turn.timestamp));
                }
                let current = exchanges.last_mut().expect("exchange");
                current.tokens.add(&turn.tokens);
                if !turn.timestamp.is_empty() && (current.started_at.is_empty() || turn.timestamp < current.started_at)
                {
                    current.started_at.clone_from(&turn.timestamp);
                }
                if !turn.timestamp.is_empty() && turn.timestamp > current.ended_at {
                    current.ended_at.clone_from(&turn.timestamp);
                }
                current.turns.push(turn);
            }
        }
    }
    if let Some(last) = exchanges.last_mut() {
        finalize(last);
    }
    exchanges
}

fn local_day(at_ms: i64) -> Option<(i32, u32, u32)> {
    let local = Local.timestamp_millis_opt(at_ms).single()?;
    Some((local.year(), local.month(), local.day()))
}

impl DetailPeriod {
    /// `withinPeriod`: whether something at `at_ms` belongs to this period,
    /// `now` being today.
    pub(crate) fn includes(&self, at_ms: Option<i64>, now: (i32, u32, u32)) -> bool {
        if *self == DetailPeriod::Total {
            return true;
        }
        let Some(day) = at_ms.and_then(local_day) else { return false };
        match self {
            DetailPeriod::Total => true,
            DetailPeriod::Today => day == now,
            DetailPeriod::Month => day.0 == now.0 && day.1 == now.1,
            DetailPeriod::Range(start, end) => {
                let key = format!("{:04}-{:02}-{:02}", day.0, day.1, day.2);
                key.as_str() >= start.as_str() && key.as_str() <= end.as_str()
            }
        }
    }
}

fn within_period(timestamp: &str, period: &DetailPeriod, now: (i32, u32, u32)) -> bool {
    period.includes(chrono::DateTime::parse_from_rfc3339(timestamp).ok().map(|at| at.timestamp_millis()), now)
}

/// `filterExchangesByPeriod`
fn filter_by_period(exchanges: Vec<Exchange>, period: &DetailPeriod, now: (i32, u32, u32)) -> Vec<Exchange> {
    let mut out = Vec::new();
    for ex in exchanges {
        let turns: Vec<Turn> = ex.turns.into_iter().filter(|t| within_period(&t.timestamp, period, now)).collect();
        if turns.is_empty() {
            continue;
        }
        let mut next = new_exchange(&ex.prompt_preview, &ex.started_at);
        for t in &turns {
            next.tokens.add(&t.tokens);
        }
        next.started_at =
            turns.iter().filter(|t| !t.timestamp.is_empty()).map(|t| t.timestamp.clone()).min().unwrap_or_default();
        next.ended_at = turns.iter().map(|t| t.timestamp.clone()).max().unwrap_or_default();
        next.turns = turns;
        finalize(&mut next);
        out.push(next);
    }
    out
}

/// `distributeCost`: the session subtotal split by tokens.
fn distribute_cost(exchanges: &mut [Exchange], session_cost: f64) {
    let total: u64 = exchanges.iter().map(|e| e.tokens.total).sum();
    for ex in exchanges.iter_mut() {
        ex.cost = if total > 0 { session_cost * ex.tokens.total as f64 / total as f64 } else { 0.0 };
        for t in &mut ex.turns {
            t.cost = if total > 0 { session_cost * t.tokens.total as f64 / total as f64 } else { 0.0 };
        }
    }
}

/// `readTranscriptLines` (plain or zstd), parsed; a record over 16 MiB is an
/// error.
fn read_lines(path: &Path) -> Result<Vec<Value>, &'static str> {
    let mut bytes = Vec::new();
    if path.to_string_lossy().ends_with(".zst") {
        let file = std::fs::File::open(path).map_err(|_| "not-found")?;
        let mut decoder = zstd::stream::read::Decoder::new(file).map_err(|_| "read-failed")?;
        decoder.read_to_end(&mut bytes).map_err(|_| "read-failed")?;
    } else {
        bytes = std::fs::read(path)
            .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { "not-found" } else { "read-failed" })?;
    }
    let mut out = Vec::new();
    for line in bytes.split(|b| *b == b'\n') {
        if line.len() > MAX_LINE_BYTES {
            return Err("line-too-large");
        }
        let trimmed = line.trim_ascii();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(value) = serde_json::from_slice::<Value>(trimmed) {
            out.push(value);
        }
    }
    Ok(out)
}

/// `findTimestampedSessionFiles`: `<id>.jsonl` or `<stamp>_<id>.jsonl`.
fn find_timestamped(root: &Path, id: &str) -> Option<PathBuf> {
    let exact = format!("{id}.jsonl");
    let suffix = format!("_{exact}");
    let mut stack = vec![root.to_path_buf()];
    let mut budget = 100_000usize;
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            budget = budget.checked_sub(1)?;
            let Ok(kind) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() && (name == exact || name.ends_with(&suffix)) {
                return Some(entry.path());
            }
        }
    }
    None
}

/// The file `<id>.jsonl` under `root` written last.
fn newest_named(root: &Path, id: &str) -> Option<PathBuf> {
    newest_files(root, &HashSet::from([id])).remove(id)
}

/// The file `<id>.jsonl` under `root` written last, for each of `ids`. A copy
/// that is still empty does not hide another one.
pub(crate) fn newest_files(root: &Path, ids: &HashSet<&str>) -> HashMap<String, PathBuf> {
    let mut newest: HashMap<String, ((bool, std::time::SystemTime), PathBuf)> = HashMap::new();
    let mut stack = vec![root.to_path_buf()];
    let mut budget = 100_000usize;
    'walk: while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            if budget == 0 {
                break 'walk;
            }
            budget -= 1;
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file()
                && let Some(id) = entry.file_name().to_string_lossy().strip_suffix(".jsonl")
                && ids.contains(id)
                && let Ok(meta) = entry.metadata()
            {
                let rank = (meta.len() > 0, meta.modified().unwrap_or(std::time::UNIX_EPOCH));
                if newest.get(id).is_none_or(|(best, _)| rank > *best) {
                    newest.insert(id.to_string(), (rank, entry.path()));
                }
            }
        }
    }
    newest.into_iter().map(|(id, (_, path))| (id, path)).collect()
}

/// `resolveSessionFile` for the clients this reader parses.
pub fn resolve_session_file(roots: &Roots, home: &Path, client: &str, id: &str) -> Option<PathBuf> {
    if !is_safe_session_id(id) {
        return None;
    }
    match client {
        "claude" => {
            let ids: HashSet<String> = [id.to_string()].into_iter().collect();
            claude_session_files(roots, &ids).remove(id).or_else(|| claude_subagent_files(roots, &ids).remove(id))
        }
        "codex" => codex_session_file(roots, id).or_else(|| find_codex_by_name(&roots.codex_home, id)),
        "pi" => find_timestamped(&home.join(".pi/agent/sessions"), id),
        "omp" => {
            let root = home.join(".omp/agent/sessions");
            find_timestamped(&root, id).or_else(|| {
                let ids = [id.to_string()].into_iter().collect();
                crate::archive::find_omp_session_files(&root, &ids).remove(id)
            })
        }
        "senpi" => find_timestamped(&home.join(".senpi/agent/sessions"), id),
        "droid" => newest_named(&home.join(".factory/sessions"), id),
        "codebuddy" => {
            let ids: HashSet<String> = [id.to_string()].into_iter().collect();
            crate::session_metadata::common::find_session_files(&home.join(".codebuddy/projects"), &ids).remove(id)
        }
        "workbuddy" => {
            [home.join(".workbuddy/projects"), home.join(".workbuddy-ai/projects")].into_iter().find_map(|root| {
                let ids: HashSet<String> = [id.to_string()].into_iter().collect();
                crate::session_metadata::common::find_session_files(&root, &ids).remove(id)
            })
        }
        _ => None,
    }
}

/// `findCodexSessionFiles`: a rollout whose name is the id, anywhere under
/// the sessions trees.
fn find_codex_by_name(codex_home: &Path, id: &str) -> Option<PathBuf> {
    let names = [format!("{id}.jsonl"), format!("{id}.jsonl.zst")];
    for root in [codex_home.join("sessions"), codex_home.join("archived_sessions")] {
        let mut stack = vec![root];
        let mut budget = 100_000usize;
        while let Some(dir) = stack.pop() {
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                budget = budget.checked_sub(1)?;
                let Ok(kind) = entry.file_type() else { continue };
                let name = entry.file_name().to_string_lossy().into_owned();
                if kind.is_dir() {
                    stack.push(entry.path());
                } else if names.contains(&name) {
                    return Some(entry.path());
                }
            }
        }
    }
    None
}

/// What a detail read needs beside the session.
pub struct DetailEnv<'a> {
    pub roots: &'a Roots,
    pub home: &'a Path,
    /// The app data directory (the Codex Dots ledger).
    pub data_dir: Option<&'a Path>,
    /// Per-model rates for Codex Dots requests (`priceLocalSessionDetail`).
    pub price: Option<&'a dyn Fn(&str) -> Option<crate::codex_dots::Rates>>,
    /// The custom Antigravity scan roots (`customScanPaths.antigravity`).
    pub antigravity_roots: &'a [PathBuf],
    /// A Reasonix row's `reasonixSessionRef`.
    pub reasonix_ref: Option<&'a str>,
    /// Ids of the Claude subagents with an accounting row of their own.
    pub listed_subagents: &'a HashSet<String>,
}

/// `readSessionDetail`
pub fn read_session_detail(
    roots: &Roots,
    home: &Path,
    client: &str,
    session_id: &str,
    period: &DetailPeriod,
    session_cost: f64,
) -> SessionDetail {
    let env = DetailEnv {
        roots,
        home,
        data_dir: None,
        price: None,
        antigravity_roots: &[],
        reasonix_ref: None,
        listed_subagents: &HashSet::new(),
    };
    read_session_detail_with(&env, client, session_id, period, session_cost)
}

/// `WSL_FALLBACK_CLIENTS`, and the clients only this app reads.
const WSL_FALLBACK_CLIENTS: [&str; 11] =
    ["antigravity", "claude", "codebuddy", "codex", "droid", "dsh", "grok", "omp", "pi", "senpi", "workbuddy"];

/// `resolveSessionDetailForPlatform`: the native home, then (Windows) every
/// running WSL distro's home holding client data, with no host env roots.
pub fn read_session_detail_with(
    env: &DetailEnv<'_>,
    client: &str,
    session_id: &str,
    period: &DetailPeriod,
    session_cost: f64,
) -> SessionDetail {
    let native = read_one(env, client, session_id, period, session_cost);
    if native.found || native.error.is_some() || !cfg!(windows) || !WSL_FALLBACK_CLIENTS.contains(&client) {
        return native;
    }
    wsl_fallback(env, client, session_id, period, session_cost).unwrap_or(native)
}

#[cfg(windows)]
fn wsl_fallback(
    env: &DetailEnv<'_>,
    client: &str,
    id: &str,
    period: &DetailPeriod,
    cost: f64,
) -> Option<SessionDetail> {
    let host = crate::wsl::RealHost::default();
    for home in crate::wsl::wsl_usage_homes(&host) {
        let home = PathBuf::from(home);
        if home == env.home {
            continue;
        }
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let scoped = DetailEnv {
            roots: &roots,
            home: &home,
            data_dir: None,
            price: None,
            antigravity_roots: &[],
            reasonix_ref: None,
            listed_subagents: env.listed_subagents,
        };
        let detail = read_one(&scoped, client, id, period, cost);
        if detail.found || detail.error.is_some() {
            return Some(detail);
        }
    }
    None
}

#[cfg(not(windows))]
fn wsl_fallback(_: &DetailEnv<'_>, _: &str, _: &str, _: &DetailPeriod, _: f64) -> Option<SessionDetail> {
    None
}

pub(crate) fn now_day() -> (i32, u32, u32) {
    let now = Local::now();
    (now.year(), now.month(), now.day())
}

fn iso_from_ms(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    chrono::DateTime::from_timestamp_millis(ms)
        .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .unwrap_or_default()
}

/// A finished detail: grouped, filtered and costed.
fn finish(events: Vec<Event>, period: &DetailPeriod, session_cost: f64, real_cost: bool) -> SessionDetail {
    let mut exchanges = filter_by_period(group_events(events), period, now_day());
    if real_cost {
        for ex in &mut exchanges {
            ex.cost = ex.turns.iter().map(|t| t.cost).sum();
        }
    } else {
        distribute_cost(&mut exchanges, session_cost);
    }
    SessionDetail { found: true, exchanges, ..Default::default() }
}

/// The detail of a session whose replies have no usage on record.
fn without_costs(events: Vec<Event>, period: &DetailPeriod) -> SessionDetail {
    SessionDetail { token_data_unavailable: true, ..finish(events, period, 0.0, true) }
}

fn read_one(env: &DetailEnv<'_>, client: &str, id: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    match client {
        "opencode" => return read_opencode(env.home, id, period),
        "antigravity" => return read_antigravity(env, id, period, session_cost),
        "dsh" => return read_dsh(env.home, id, period, session_cost),
        "reasonix" => return read_reasonix(env, id, period),
        "grok" => {
            return grok::read(env.home, id, period, session_cost)
                .or_else(|| read_cursor_chat(env.home, id, period))
                .unwrap_or_default();
        }
        _ => {}
    }
    if !is_safe_session_id(id) {
        return SessionDetail::default();
    }
    match resolve_session_file(env.roots, env.home, client, id) {
        Some(path) if client == "claude" => read_claude(env, &path, period, session_cost),
        Some(path) if client == "droid" => droid::read(&path, period),
        Some(path) => read_session_detail_file(&path, client, period, session_cost),
        None if client == "codebuddy" => read_codebuddy_extension(env.home, id, period, session_cost),
        None if client == "codex" => read_codex_dots(env, id, period).unwrap_or_default(),
        None => SessionDetail::default(),
    }
}

/// `readCodebuddyExtensionSessionDetail`: the request's user messages are
/// the prompts, its own usage the single turn.
fn read_codebuddy_extension(home: &Path, id: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    let ids: HashSet<String> = [id.to_string()].into_iter().collect();
    let Some(session) = crate::session_metadata::buddy::find_extension_sessions(home, &ids).remove(id) else {
        return SessionDetail::default();
    };
    let mut events = Vec::new();
    for entry in session.entries.iter().filter(|e| e.role == "user") {
        let prompt = clean_prompt_text(if entry.display_text.is_empty() { &entry.text } else { &entry.display_text });
        if !prompt.is_empty() {
            events.push(Event::Prompt { timestamp: buddy_timestamp(entry.created_at.as_ref()), text: prompt });
        }
    }
    let tokens = crate::session_metadata::buddy::buddy_usage_tokens(session.usage.as_ref());
    let timestamp = Some(buddy_timestamp(session.started_at.as_ref())).filter(|s| !s.is_empty()).unwrap_or_else(|| {
        session.entries.iter().map(|e| buddy_timestamp(e.created_at.as_ref())).max().unwrap_or_default()
    });
    events.push(Event::Turn(Turn {
        timestamp,
        tokens: tokens.as_ref().map(Tokens::buddy).unwrap_or_default(),
        tokens_available: tokens.is_some(),
        ..Default::default()
    }));
    finish(events, period, session_cost, false)
}

/// `codebuddyTimestamp`: epoch ms or ISO → ISO.
fn buddy_timestamp(value: Option<&Value>) -> String {
    match value {
        Some(Value::Number(n)) => iso_from_ms(n.as_f64().unwrap_or(0.0) as i64),
        Some(Value::String(s)) => match s.trim().parse::<f64>() {
            Ok(ms) if ms > 0.0 => iso_from_ms(ms as i64),
            _ => crate::session_metadata::common::iso_ms(s).map(iso_from_ms).unwrap_or_default(),
        },
        _ => String::new(),
    }
}

/// `parseCodebuddyTranscriptLines`: one turn per response `messageId`
/// (usage on the call or the message), ungrouped calls riding the next turn.
fn parse_codebuddy(lines: &[Value]) -> Vec<Event> {
    use crate::session_metadata::buddy::{is_user_prompt_record, message_id_of, usage_tokens, user_prompt_text};
    let mut events: Vec<Event> = Vec::new();
    let mut turns: HashMap<String, usize> = HashMap::new();
    let mut pending: Vec<String> = Vec::new();
    for entry in lines {
        if is_user_prompt_record(entry) {
            pending.clear();
            events.push(Event::Prompt {
                timestamp: buddy_timestamp(entry.get("timestamp")),
                text: user_prompt_text(entry),
            });
            continue;
        }
        let kind = entry.get("type").and_then(Value::as_str).unwrap_or("");
        let response = kind == "function_call"
            || (kind == "message" && entry.get("role").and_then(Value::as_str) == Some("assistant"));
        if !response {
            continue;
        }
        let tool =
            || entry.get("name").or_else(|| entry.get("tool_name")).and_then(Value::as_str).unwrap_or("").to_string();
        let message_id = message_id_of(entry);
        let usage = usage_tokens(entry);
        if message_id.is_empty() {
            if let Some(u) = usage {
                let mut tools = std::mem::take(&mut pending);
                if kind == "function_call" {
                    tools.push(tool());
                }
                events.push(Event::Turn(Turn {
                    timestamp: buddy_timestamp(entry.get("timestamp")),
                    tokens: Tokens::buddy(&u),
                    tokens_available: true,
                    tools: uniq(tools),
                    ..Default::default()
                }));
            } else if kind == "function_call" && !tool().is_empty() {
                pending.push(tool());
            }
            continue;
        }
        let index = *turns.entry(message_id).or_insert_with(|| {
            events.push(Event::Turn(Turn::default()));
            events.len() - 1
        });
        let Event::Turn(turn) = &mut events[index] else { continue };
        if turn.timestamp.is_empty() {
            turn.timestamp = buddy_timestamp(entry.get("timestamp"));
        }
        if kind == "function_call" && !tool().is_empty() {
            turn.tools.push(tool());
        }
        if let Some(u) = usage
            && (!turn.tokens_available || u.total >= turn.tokens.total)
        {
            turn.tokens = Tokens::buddy(&u);
            turn.tokens_available = true;
            let ts = buddy_timestamp(entry.get("timestamp"));
            if !ts.is_empty() {
                turn.timestamp = ts;
            }
        }
    }
    events
}

/// `readReasonixSessionDetail`: the replayed branch; Reasonix's session cost
/// belongs to its sidecar, so the exchanges carry none.
fn read_reasonix(env: &DetailEnv<'_>, id: &str, period: &DetailPeriod) -> SessionDetail {
    use crate::session_metadata::reasonix::{RxEvent, read_session_events};
    let Some(events) = read_session_events(env.home, id, env.reasonix_ref) else { return SessionDetail::default() };
    let events = events
        .into_iter()
        .map(|e| match e {
            RxEvent::Prompt { timestamp, text } => Event::Prompt { timestamp, text },
            RxEvent::Turn { timestamp, tokens: [i, o, cr, cw, r], available, tools } => Event::Turn(Turn {
                timestamp,
                tokens: Tokens::new(i, o, cr, cw, r),
                tokens_available: available,
                tools,
                ..Default::default()
            }),
        })
        .collect();
    let mut detail = finish(events, period, 0.0, true);
    detail.token_data_unavailable = !detail.exchanges.iter().all(|e| e.tokens_available);
    detail
}

/// A former Cursor CLI chat shown under Grok (Cursor merged into Grok, user
/// decision): its prompts and replies, no token data. A reply carries the
/// time of the prompt it answers (the store keeps no per-reply time).
fn read_cursor_chat(home: &Path, id: &str, period: &DetailPeriod) -> Option<SessionDetail> {
    use crate::session_metadata::cursor_chats::{ChatEvent, read_session_events};
    let mut at = String::new();
    let events = read_session_events(home, id)?
        .into_iter()
        .map(|e| match e {
            ChatEvent::Prompt { timestamp, text } => {
                at.clone_from(&timestamp);
                Event::Prompt { timestamp, text }
            }
            ChatEvent::Reply { tools } => {
                Event::Turn(Turn { timestamp: at.clone(), tokens_available: false, tools, ..Default::default() })
            }
        })
        .collect();
    Some(without_costs(events, period))
}

/// `readOpenCodeSessionDetail`: OpenCode's real per-message costs.
///
/// OpenCode records reasoning beside `output`, not inside it. The scan adds
/// the two up, so they are added here too and the page agrees with the
/// session list; upstream's `mapTokens` leaves reasoning out of both `output`
/// and the total.
fn read_opencode(home: &Path, id: &str, period: &DetailPeriod) -> SessionDetail {
    use crate::session_metadata::opencode::{OpenCodeEvent, read_session_events};
    let (found, events, _) = read_session_events(home, id);
    if !found {
        return SessionDetail::default();
    }
    let events = events
        .into_iter()
        .map(|e| match e {
            OpenCodeEvent::Prompt { timestamp_ms, text } => {
                Event::Prompt { timestamp: iso_from_ms(timestamp_ms), text }
            }
            OpenCodeEvent::Turn {
                timestamp_ms,
                kind,
                tokens: [input, output, reasoning, cache_read, cache_write],
                tools,
                cost,
            } => Event::Turn(Turn {
                kind,
                timestamp: iso_from_ms(timestamp_ms),
                tokens: Tokens::new(input, output + reasoning, cache_read, cache_write, reasoning),
                tokens_available: true,
                tools,
                cost,
                ..Default::default()
            }),
        })
        .collect();
    finish(events, period, 0.0, true)
}

/// Antigravity: decoded conversation steps, else the usage alone from the
/// scanner's cache; the session subtotal split by tokens; no token data at all
/// reads as unavailable.
fn read_antigravity(env: &DetailEnv<'_>, id: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    use crate::session_metadata::antigravity::{AgEvent, read_session_events};
    let recorded = match read_session_events(env.home, &env.roots.t3_home, id, env.antigravity_roots) {
        Ok(None) => antigravity_cache::read(env.home, id),
        recorded => recorded,
    };
    let events = match recorded {
        Ok(Some(events)) => events,
        Ok(None) => return SessionDetail::default(),
        Err(error) => return SessionDetail { error: Some(error), ..Default::default() },
    };
    let events = events
        .into_iter()
        .map(|e| match e {
            AgEvent::Prompt { timestamp, text } => Event::Prompt { timestamp, text },
            AgEvent::Turn { timestamp, usage_only, tokens: [i, o, cr, cw, r], tokens_available, .. } => {
                Event::Turn(Turn {
                    kind: usage_only.then(|| "usage".to_string()),
                    timestamp,
                    tokens: Tokens::new(i, o, cr, cw, r),
                    tokens_available,
                    ..Default::default()
                })
            }
        })
        .collect();
    let mut detail = finish(events, period, session_cost, false);
    detail.token_data_unavailable =
        !detail.exchanges.is_empty() && detail.exchanges.iter().all(|e| e.tokens.total == 0);
    detail
}

/// `parseDshDetailRecords`: typed user prompts, replies / attempts /
/// compaction summaries with usage, a forked log's inherited prefix cut.
fn parse_dsh(records: &[Value]) -> Vec<Event> {
    let header_index = records.iter().position(|r| r.get("type").and_then(Value::as_str) == Some("session"));
    let header = header_index.map(|i| &records[i]);
    let legacy_seed = header.and_then(|h| h.get("seedLength")).filter(|v| !v.is_null()).and_then(Value::as_f64);
    let needs_tagged = legacy_seed.is_none() && header.and_then(|h| h.get("isSeeded")) == Some(&Value::Bool(true));
    let mut cut = legacy_seed;
    if needs_tagged {
        for r in records {
            if r.get("type").and_then(Value::as_str) == Some("session/end-seed")
                && r.get("data").and_then(|d| d.get("inherited")) == Some(&Value::Bool(true))
                && let Some(seq) = r.get("seq").and_then(Value::as_f64)
            {
                cut = Some(seq);
            }
        }
    }
    let num = |v: Option<&Value>| v.and_then(Value::as_f64).filter(|f| f.is_finite()).unwrap_or(0.0).max(0.0) as u64;
    let mut seen = HashSet::new();
    let mut events = Vec::new();
    for (i, record) in records.iter().enumerate() {
        let kind = record.get("type").and_then(Value::as_str).unwrap_or("");
        if kind == "session" {
            continue;
        }
        let seq = record.get("seq").and_then(Value::as_f64);
        let applies = header_index.is_some_and(|h| i > h);
        if applies && needs_tagged && cut.is_none() {
            continue;
        }
        if applies
            && let (Some(c), Some(s)) = (cut, seq)
            && s < c
        {
            continue;
        }
        let time = record.get("time").and_then(Value::as_f64).unwrap_or(0.0);
        if time <= 0.0 {
            continue;
        }
        let timestamp = iso_from_ms(time as i64);
        let data = record.get("data");
        if kind == "user/message" {
            if data.and_then(|d| d.get("source")).and_then(|s| s.get("kind")).and_then(Value::as_str) != Some("user") {
                continue;
            }
            let blocks: Vec<&Value> = data
                .and_then(|d| d.get("content"))
                .and_then(Value::as_array)
                .map(|a| a.iter().collect())
                .unwrap_or_default();
            let text = blocks
                .iter()
                .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
                .filter_map(|b| b.get("text").and_then(Value::as_str).map(str::trim))
                .filter(|t| !t.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            let images = blocks.iter().filter(|b| b.get("type").and_then(Value::as_str) == Some("image")).count();
            let marker = count_marker(images, "[image]", "images");
            let prompt = [marker, text].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ");
            if !prompt.is_empty() {
                events.push(Event::Prompt { timestamp, text: prompt });
            }
        } else if matches!(kind, "assistant/message" | "assistant/attempt" | "compaction/summary") {
            let summary = kind == "compaction/summary";
            let attempt = kind == "assistant/attempt";
            let usage = if !attempt && data.and_then(|d| d.get("usage")).is_some_and(|u| u.is_object()) {
                data.and_then(|d| d.get("usage")).cloned()
            } else {
                data.and_then(|d| d.get("stream")).and_then(Value::as_array).and_then(|s| {
                    s.iter()
                        .rev()
                        .find_map(|e| e.get("chunk").and_then(|c| c.get("usage")).filter(|u| u.is_object()).cloned())
                })
            };
            let Some(u) = usage else { continue };
            let tokens = Tokens::new(
                num(u.get("inputTokens")),
                num(u.get("outputTokens")),
                num(u.get("cacheReadTokens")),
                num(u.get("cacheWriteTokens")),
                num(u.get("reasoningTokens")),
            );
            if tokens.total == 0 {
                continue;
            }
            let message = data.and_then(|d| d.get("message"));
            let source = message.and_then(|m| m.get("source"));
            let message_id = message.and_then(|m| m.get("id")).and_then(Value::as_str).unwrap_or("").trim().to_string();
            let identity = if !message_id.is_empty() {
                format!("msg:{message_id}")
            } else if let Some(s) = seq {
                format!("seq:{s}")
            } else {
                format!("sid:{}", header.and_then(|h| h.get("id")).and_then(Value::as_str).unwrap_or(""))
            };
            let prefix = if summary {
                format!("summary:{identity}")
            } else if attempt {
                format!("attempt:{identity}")
            } else {
                identity
            };
            let text_of = |k: &str| source.and_then(|s| s.get(k)).and_then(Value::as_str).unwrap_or("").to_string();
            let dedup = format!(
                "{prefix}:{time}:{}:{}:{}:{}:{}:{}:{}",
                text_of("provider"),
                text_of("model"),
                tokens.input,
                tokens.output,
                tokens.cache_read,
                tokens.cache_write,
                tokens.reasoning
            );
            if !seen.insert(dedup) {
                continue;
            }
            let tools = if summary {
                Vec::new()
            } else {
                message
                    .and_then(|m| m.get("content"))
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter(|b| b.get("type").and_then(Value::as_str) == Some("tool-call"))
                    .filter_map(|b| b.get("name").and_then(Value::as_str).map(String::from))
                    .collect()
            };
            events.push(Event::Turn(Turn {
                kind: Some(
                    if summary {
                        "compaction-summary"
                    } else if attempt {
                        "assistant-attempt"
                    } else {
                        "reply"
                    }
                    .to_string(),
                ),
                timestamp,
                tokens,
                tokens_available: true,
                tools,
                ..Default::default()
            }));
        }
    }
    events
}

/// `readDshSessionDetail`
fn read_dsh(home: &Path, id: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    use crate::session_metadata::dsh;
    let root = dsh::sessions_root(home);
    let Some(path) = dsh::index_sessions(&root).remove(id) else { return SessionDetail::default() };
    match dsh::read_records(&path) {
        Ok(records) => finish(parse_dsh(&records), period, session_cost, false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => SessionDetail::default(),
        Err(_) => SessionDetail { error: Some("read-failed"), ..Default::default() },
    }
}

/// The Codex Dots fallback: a thread with no rollout but observed requests
/// in the local ledger (`usageSource: codex-dots-local`), each request a
/// model attempt, priced per model when rates are known, else unpriced.
fn read_codex_dots(env: &DetailEnv<'_>, id: &str, period: &DetailPeriod) -> Option<SessionDetail> {
    let dir = env.data_dir?;
    let store = crate::codex_dots::LedgerStore::with_paths(dir.join(crate::codex_dots::FILE_NAME), None);
    let rows: Vec<crate::codex_dots::LedgerRow> =
        store.rows().ok()?.into_iter().filter(|r| r.thread_id == id && !r.native_backed).collect();
    if rows.is_empty() {
        return None;
    }
    let mut prices: HashMap<String, Option<crate::codex_dots::Rates>> = HashMap::new();
    let events = rows
        .iter()
        .map(|r| {
            let model = if r.model.is_empty() { "unknown".to_string() } else { r.model.to_lowercase() };
            let rates = if model == "unknown" || prices.len() >= 16 && !prices.contains_key(&model) {
                None
            } else {
                *prices.entry(model.clone()).or_insert_with(|| env.price.and_then(|p| p(&model)))
            };
            let (cost, unpriced) = crate::codex_dots::estimated_cost(&r.usage, rates.as_ref());
            Event::Turn(Turn {
                kind: Some("assistant-attempt".into()),
                timestamp: r.observed_at.clone(),
                tokens: Tokens::new(
                    r.usage.input,
                    r.usage.output,
                    r.usage.cache_read,
                    r.usage.cache_write,
                    r.usage.reasoning,
                ),
                tokens_available: true,
                tools: Vec::new(),
                cost,
                model,
                unpriced,
            })
        })
        .collect();
    let mut detail = finish(events, period, 0.0, true);
    detail.canonical_session_id = id.to_string();
    Some(detail)
}

/// The detail of a transcript `read_lines` failed on.
fn unreadable(error: &'static str) -> SessionDetail {
    SessionDetail { error: (error != "not-found").then_some(error), ..Default::default() }
}

/// [`read_session_detail`] for a resolved transcript, on its own: replies a
/// Claude transcript shares with another one still count here.
pub fn read_session_detail_file(path: &Path, client: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    let lines = match read_lines(path) {
        Ok(lines) => lines,
        Err(error) => return unreadable(error),
    };
    let pi = matches!(client, "pi" | "omp" | "senpi");
    let (events, canonical) = match client {
        "codex" => parse_codex(&lines),
        "codebuddy" | "workbuddy" => (parse_codebuddy(&lines), String::new()),
        _ if pi => (parse_pi(&lines), String::new()),
        _ => (parse_claude(&lines).events, String::new()),
    };
    let mut exchanges = filter_by_period(group_events(events), period, now_day());
    let reported: f64 = if pi { exchanges.iter().flat_map(|e| &e.turns).map(|t| t.cost).sum() } else { 0.0 };
    if reported > 0.0 {
        for ex in &mut exchanges {
            ex.cost = ex.turns.iter().map(|t| t.cost).sum();
        }
    } else {
        distribute_cost(&mut exchanges, session_cost);
    }
    SessionDetail {
        found: true,
        error: None,
        canonical_session_id: canonical,
        exchanges,
        subagents: Vec::new(),
        token_data_unavailable: false,
    }
}

/// A Claude session with the subagents counted inside it: the session's cost
/// covers both, so it is split by tokens over the exchanges and them.
///
/// A reply that the scan counts in another transcript keeps its turn, with no
/// tokens (see [`crate::claude_replies`]).
fn read_claude(env: &DetailEnv<'_>, path: &Path, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    let files: Vec<(String, PathBuf)> = claude_subagents_of(&path.with_extension(""))
        .into_iter()
        .filter(|(id, _)| !env.listed_subagents.contains(id))
        .collect();
    let (main, subagents, candidates) = read_claude_files(env.roots, path, &files);
    let mut main = match main {
        Ok(main) => main,
        Err(error) => return unreadable(error),
    };
    let shown: Vec<(&Path, Replies)> = subagents
        .iter()
        .map(|subagent| (subagent.path, subagent.transcript.usage()))
        .chain([(path, main.usage())])
        .collect();
    let counted = claude_replies::settle(&shown, &candidates);
    main.settle(path, &counted);
    let mut subagents: Vec<Session> = subagents.into_iter().filter_map(|s| s.session(period, &counted)).collect();
    subagents.sort_by(|a, b| b.last_active_ms.cmp(&a.last_active_ms).then_with(|| a.session_id.cmp(&b.session_id)));
    let mut exchanges = filter_by_period(group_events(main.events), period, now_day());
    let main: u64 = exchanges.iter().map(|e| e.tokens.total).sum();
    let total = main + subagents.iter().map(|s| s.totals.tokens).sum::<u64>();
    let share = |tokens: u64| if total > 0 { session_cost * tokens as f64 / total as f64 } else { 0.0 };
    distribute_cost(&mut exchanges, share(main));
    for subagent in &mut subagents {
        let cost = share(subagent.totals.tokens);
        subagent.totals.cost_usd = cost;
        subagent.models.values_mut().for_each(|m| m.cost_usd = cost);
    }
    SessionDetail { found: true, exchanges, subagents, ..Default::default() }
}

/// A session's transcript, those of `files`, its subagents, and the ones
/// elsewhere that may share replies with them.
fn read_claude_files<'a>(
    roots: &Roots,
    path: &Path,
    files: &'a [(String, PathBuf)],
) -> (Result<ClaudeTranscript, &'static str>, Vec<ClaudeSubagent<'a>>, Vec<claude_replies::Candidate>) {
    // A session can hold hundreds of megabytes of subagent transcripts.
    std::thread::scope(|scope| {
        let main = scope.spawn(|| read_lines(path).map(|lines| parse_claude(&lines)));
        let candidates = scope.spawn(|| {
            let shown: Vec<PathBuf> = files.iter().map(|(_, file)| file.clone()).collect();
            claude_replies::candidates(roots, path, &shown)
        });
        let subagents = claude_replies::parallel(files, |(id, file)| ClaudeSubagent::read(id, file));
        (main.join().unwrap_or(Err("read-failed")), subagents, candidates.join().unwrap_or_default())
    })
}

/// When each subagent in `files` used tokens, those included that are only on
/// record in the transcript its reply was copied from. As slow as the details.
pub(crate) fn settled_uses(roots: &Roots, path: &Path, files: &[(String, PathBuf)]) -> HashMap<PathBuf, Uses> {
    let (main, subagents, candidates) = read_claude_files(roots, path, files);
    let main = main.unwrap_or_default();
    let shown: Vec<(&Path, Replies)> =
        subagents.iter().map(|s| (s.path, s.transcript.usage())).chain([(path, main.usage())]).collect();
    let counted = claude_replies::settle(&shown, &candidates);
    let mut found: HashMap<PathBuf, Uses> = HashMap::new();
    for subagent in subagents {
        let mut transcript = subagent.transcript;
        let uses = found.entry(subagent.path.to_path_buf()).or_default();
        for settled in [false, true] {
            if settled {
                transcript.settle(subagent.path, &counted);
            }
            for event in &transcript.events {
                if let Event::Turn(turn) = event
                    && turn.tokens.total > 0
                {
                    uses.add(crate::session_metadata::common::iso_ms(&turn.timestamp));
                }
            }
        }
    }
    found
}

/// A subagent's transcript, as far as its row needs it.
struct ClaudeSubagent<'a> {
    id: &'a str,
    path: &'a Path,
    transcript: ClaudeTranscript,
    model: Option<String>,
}

impl<'a> ClaudeSubagent<'a> {
    fn read(id: &'a str, path: &'a Path) -> Option<Self> {
        let text = std::fs::read(path).ok()?;
        // Only replies carry usage; most of a transcript is tool output.
        let lines: Vec<Value> = String::from_utf8_lossy(&text)
            .lines()
            .filter(|line| line.contains("\"usage\""))
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let model = lines
            .iter()
            .rev()
            .filter_map(|line| line.get("message")?.get("model")?.as_str())
            .find(|model| !model.is_empty() && *model != "<synthetic>")
            .map(str::to_string);
        Some(ClaudeSubagent { id, path, transcript: parse_claude(&lines), model })
    }

    fn turns(&self, period: &DetailPeriod) -> impl Iterator<Item = &Turn> {
        let now = now_day();
        self.transcript.events.iter().filter_map(move |event| match event {
            Event::Turn(turn) if within_period(&turn.timestamp, period, now) => Some(turn),
            _ => None,
        })
    }

    /// Its row in `period`; `None` without any usage. One whose replies are
    /// all counted elsewhere still has a row.
    fn session(mut self, period: &DetailPeriod, counted: &HashMap<&str, (&Path, Tokens)>) -> Option<Session> {
        let used = self.turns(period).any(|turn| turn.tokens.total > 0);
        self.transcript.settle(self.path, counted);
        let mut tokens = Tokens::default();
        let mut times: Vec<i64> = Vec::new();
        let mut calls = 0;
        for turn in self.turns(period) {
            tokens.add(&turn.tokens);
            times.extend(crate::session_metadata::common::iso_ms(&turn.timestamp));
            calls += 1;
        }
        if !used && tokens.total == 0 {
            return None;
        }
        let totals = Totals {
            tokens: tokens.total,
            cache_read: tokens.cache_read,
            cache_write: tokens.cache_write,
            output: tokens.output,
            ..Default::default()
        };
        let (title, turn_ended) = crate::session_metadata::claude_subagent_task(self.id, self.path);
        Some(Session {
            client: "claude".into(),
            session_id: self.id.into(),
            title,
            models: self.model.map(|m| (m, totals.clone())).into_iter().collect(),
            totals,
            message_count: calls,
            first_active_ms: times.iter().min().copied(),
            last_active_ms: times.iter().max().copied(),
            meta: tm_core::sessions::SessionMeta { turn_ended, ..Default::default() },
            ..Default::default()
        })
    }
}

// ------------------------------------------------------------ presentation

/// `nonReplyLabels`
fn non_reply_label(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "compaction-summary" => "Compaction summary",
        "assistant-attempt" => "Model attempt",
        "branch-summary" => "Branch summary",
        "tool-usage" => "Tool usage",
        "cache-warm" => "Cache warming",
        "usage" => "Usage",
        _ => return None,
    })
}

/// One `.detail-turn` (`turnRow`).
#[derive(Debug, Clone, PartialEq)]
pub struct TurnRow {
    pub key: String,
    /// `Reply #N` or a non-reply label (the view prefixes `AI `).
    pub label: String,
    pub value: u64,
    pub tokens_available: bool,
    pub cost: f64,
    pub unpriced: u64,
    pub tokens: Tokens,
    /// `formatToolList`
    pub tools: String,
}

/// One `.detail-exchange` (`exchangeRows`).
#[derive(Debug, Clone, PartialEq)]
pub struct ExchangeRow {
    pub key: String,
    pub is_prompt: bool,
    pub title: String,
    pub subtitle: String,
    pub value: u64,
    pub tokens_available: bool,
    pub cost: f64,
    pub unpriced: u64,
    pub start_ms: i64,
    pub turns: Vec<TurnRow>,
}

fn time_ms(value: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(value).map(|d| d.timestamp_millis()).unwrap_or(0)
}

/// `compactTime` in local time.
fn compact_local(value: &str, now: chrono::DateTime<Local>) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(value) else { return String::new() };
    let at = Local.from_utc_datetime(&at.naive_utc());
    let time = format!("{:02}:{:02}", chrono::Timelike::hour(&at), chrono::Timelike::minute(&at));
    if at.date_naive() == now.date_naive() { time } else { format!("{:02}/{:02} {time}", at.month(), at.day()) }
}

/// `exchangeRows`: newest first, or most tokens first.
pub fn exchange_rows(detail: &SessionDetail, by_tokens: bool) -> Vec<ExchangeRow> {
    let now = Local::now();
    let mut occurrences: HashMap<String, usize> = HashMap::new();
    let mut rows: Vec<ExchangeRow> = detail
        .exchanges
        .iter()
        .map(|ex| {
            let identity = serde_json::json!([ex.started_at, ex.prompt_preview]).to_string();
            let n = occurrences.entry(identity.clone()).or_default();
            let occurrence = *n;
            *n += 1;
            let turns = ex.turn_count;
            let tools = ex.tools.len();
            let subtitle = [
                compact_local(&ex.started_at, now),
                format!("{turns} turn{}", if turns == 1 { "" } else { "s" }),
                if tools > 0 { format!("{tools} tool{}", if tools == 1 { "" } else { "s" }) } else { String::new() },
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
            let mut reply = 0;
            let turn_rows = ex
                .turns
                .iter()
                .enumerate()
                .map(|(i, t)| {
                    let label = match t.kind.as_deref().and_then(non_reply_label) {
                        Some(label) => label.to_string(),
                        None => {
                            reply += 1;
                            format!("Reply #{reply}")
                        }
                    };
                    TurnRow {
                        key: format!("turn:{i}"),
                        label,
                        value: t.tokens.total,
                        tokens_available: t.tokens_available,
                        cost: t.cost,
                        unpriced: t.unpriced,
                        tokens: t.tokens,
                        tools: uniq(t.tools.clone()).join(" · "),
                    }
                })
                .collect();
            ExchangeRow {
                key: format!("exchange:{identity}:{occurrence}"),
                is_prompt: !ex.prompt_preview.is_empty(),
                title: if ex.prompt_preview.is_empty() { "(session start)".into() } else { ex.prompt_preview.clone() },
                subtitle,
                value: ex.tokens.total,
                tokens_available: ex.tokens_available,
                cost: ex.cost,
                unpriced: ex.unpriced,
                start_ms: time_ms(&ex.started_at),
                turns: turn_rows,
            }
        })
        .collect();
    if by_tokens {
        rows.sort_by(|a, b| b.value.cmp(&a.value).then(b.start_ms.cmp(&a.start_ms)));
    } else {
        rows.sort_by(|a, b| b.start_ms.cmp(&a.start_ms).then(b.value.cmp(&a.value)));
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn write(dir: &Path, name: &str, lines: &[Value]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        path
    }

    pub(super) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tm-detail-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn claude_exchanges_dedupe_replays_and_blocks() {
        let dir = temp("claude");
        let path = write(
            &dir,
            "s.jsonl",
            &[
                json!({"type":"user","uuid":"u1","timestamp":"2026-12-18T10:00:00Z","message":{"content":"Fix the bug [Image: source: /x.png]"}}),
                json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-18T10:00:05Z","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":5,"cache_read_input_tokens":100},"content":[{"type":"tool_use","name":"Read"}]}}),
                json!({"type":"assistant","uuid":"a2","timestamp":"2026-12-18T10:00:06Z","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"tool_use","name":"Edit"}]}}),
                json!({"type":"assistant","uuid":"a1","timestamp":"2026-12-18T10:00:05Z","message":{"id":"m9","usage":{"input_tokens":999}}}),
                json!({"type":"user","uuid":"u2","message":{"content":[{"type":"tool_result"}]}}),
                json!({"type":"user","uuid":"u3","timestamp":"2026-12-18T11:00:00Z","message":{"content":"<command-name>/clear</command-name>"}}),
                json!({"type":"user","uuid":"u4","timestamp":"2026-12-18T12:00:00Z","message":{"content":"Second"}}),
                json!({"type":"assistant","uuid":"a3","timestamp":"2026-12-18T12:00:03Z","message":{"id":"m2","usage":{"input_tokens":1,"output_tokens":1,"cache_creation_input_tokens":8}}}),
            ],
        );
        let detail = read_session_detail_file(&path, "claude", &DetailPeriod::Total, 1.25);
        assert!(detail.found);
        assert_eq!(detail.exchanges.len(), 2);
        let first = &detail.exchanges[0];
        assert_eq!(first.prompt_preview, "Fix the bug");
        assert_eq!(first.turns.len(), 1);
        assert_eq!(first.turns[0].tools, vec!["Read", "Edit"]);
        assert_eq!(first.tokens.total, 115);
        let rows = exchange_rows(&detail, false);
        assert_eq!(rows[0].title, "Second");
        assert_eq!(rows[1].turns[0].label, "Reply #1");
        assert!(rows[1].subtitle.ends_with("1 turn · 2 tools"));
        assert!((rows[0].cost + rows[1].cost - 1.25).abs() < 1e-9);
        let by_tokens = exchange_rows(&detail, true);
        assert_eq!(by_tokens[0].title, "Fix the bug");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn claude_subagent_details_open_from_the_subagents_folder() {
        let home = temp("claude-subagent");
        let project = home.join(".claude/projects/-tmp-x");
        write(&project, "root.jsonl", &[json!({"type":"user","uuid":"u0","message":{"content":"Main prompt"}})]);
        write(
            &project.join("root/subagents"),
            "agent-a1.jsonl",
            &[
                json!({"type":"user","isSidechain":true,"uuid":"u1","timestamp":"2026-12-18T10:00:00Z","message":{"content":"Do the task"}}),
                json!({"type":"assistant","isSidechain":true,"uuid":"a1","timestamp":"2026-12-18T10:00:05Z","message":{"id":"m1","usage":{"input_tokens":10,"output_tokens":5}}}),
            ],
        );
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let read = |id: &str| read_session_detail(&roots, &home, "claude", id, &DetailPeriod::Total, 1.0);
        let detail = read("agent-a1");
        assert!(detail.found);
        assert_eq!(detail.exchanges.len(), 1);
        assert_eq!(detail.exchanges[0].prompt_preview, "Do the task");
        assert_eq!(detail.exchanges[0].tokens.total, 15);
        assert!(!read("agent-gone").found);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_claude_session_lists_the_subagents_counted_inside_it() {
        let home = temp("claude-nested");
        let project = home.join(".claude/projects/-tmp-x");
        let reply = |uuid: &str, day: &str, tokens: u64| {
            json!({"type":"assistant","uuid":uuid,"timestamp":format!("2026-12-{day}T10:00:00Z"),
                "message":{"id":uuid,"model":"claude-opus-5-6","usage":{"input_tokens":tokens,"output_tokens":0}}})
        };
        write(&project, "root.jsonl", &[reply("m", "18", 100)]);
        let folder = project.join("root/subagents");
        write(&folder, "agent-old.jsonl", &[reply("o", "10", 700)]);
        // A content-block split counts once; tool output is not usage.
        write(
            &folder,
            "agent-in.jsonl",
            &[reply("i", "18", 300), reply("i", "18", 300), json!({"type":"user","message":{"content":"x"}})],
        );
        write(&folder, "agent-own.jsonl", &[reply("w", "18", 900)]);
        std::fs::write(folder.join("agent-in.meta.json"), r#"{"description":"Port the parser"}"#).unwrap();
        #[cfg(unix)]
        {
            // Another session's subagent, linked here by a resume.
            write(&project.join("other/subagents"), "agent-link.jsonl", &[reply("l", "18", 500)]);
            std::os::unix::fs::symlink(
                project.join("other/subagents/agent-link.jsonl"),
                folder.join("agent-link.jsonl"),
            )
            .unwrap();
        }

        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let listed: HashSet<String> = ["agent-own".to_string()].into();
        let env = DetailEnv {
            roots: &roots,
            home: &home,
            data_dir: None,
            price: None,
            antigravity_roots: &[],
            reasonix_ref: None,
            listed_subagents: &listed,
        };
        let days = DetailPeriod::Range("2026-12-17".into(), "2026-12-19".into());
        let detail = read_session_detail_with(&env, "claude", "root", &days, 4.0);
        let ids: Vec<&str> = detail.subagents.iter().map(|s| s.session_id.as_str()).collect();
        assert_eq!(ids, ["agent-in"], "not one with its own row, nor one outside the period");
        let nested = &detail.subagents[0];
        assert_eq!((nested.title.as_str(), nested.totals.tokens, nested.message_count), ("Port the parser", 300, 1));
        assert!(nested.models.contains_key("claude-opus-5-6"));
        assert!((nested.totals.cost_usd - 3.0).abs() < 1e-9, "the session's cost covers its subagents");
        assert!((detail.exchanges[0].cost - 1.0).abs() < 1e-9);
        let all = read_session_detail_with(&env, "claude", "root", &DetailPeriod::Total, 4.0);
        assert_eq!(all.subagents.len(), 2);
        assert_eq!(all.subagents[0].session_id, "agent-in", "newest first");
        let _ = std::fs::remove_dir_all(&home);
    }

    pub(super) fn claude_roots(home: &Path) -> Roots {
        Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") }
    }

    fn asked(day: u32, minute: u32, text: &str) -> Value {
        json!({"type":"user","timestamp":format!("2025-03-{day:02}T04:{minute:02}:00Z"),"message":{"content":text}})
    }

    /// One record of a reply: input, output, cache read, cache write.
    fn said(id: &str, day: u32, minute: u32, usage: [u64; 4]) -> Value {
        let [input, output, read, write] = usage;
        json!({"type":"assistant","requestId":format!("req-{id}"),
            "timestamp":format!("2025-03-{day:02}T04:{minute:02}:00Z"),
            "message":{"id":id,"model":"claude-opus-5-6","content":[{"type":"tool_use","name":format!("Tool-{id}")}],
                "usage":{"input_tokens":input,"output_tokens":output,
                    "cache_read_input_tokens":read,"cache_creation_input_tokens":write}}})
    }

    fn turn_totals(detail: &SessionDetail) -> Vec<Vec<u64>> {
        detail.exchanges.iter().map(|ex| ex.turns.iter().map(|t| t.tokens.total).collect()).collect()
    }

    #[test]
    fn a_claude_reply_counts_the_highest_usage_of_its_records() {
        let dir = temp("claude-records");
        let mut last = said("a", 1, 3, [2, 40, 100, 5]);
        last["message"]["content"][0]["name"] = json!("Edit");
        let path = write(
            &dir,
            "s.jsonl",
            &[
                asked(1, 0, "Go"),
                said("a", 1, 1, [2, 1, 100, 0]),
                said("a", 1, 2, [2, 90, 100, 5]),
                said("b", 1, 2, [1, 1, 0, 0]),
                last,
            ],
        );
        let detail = read_session_detail_file(&path, "claude", &DetailPeriod::Total, 1.0);
        assert_eq!(turn_totals(&detail), [[197, 2]]);
        let turn = &detail.exchanges[0].turns[0];
        assert_eq!(turn.tokens, Tokens::new(2, 90, 100, 5, 0));
        assert_eq!(turn.tools, ["Tool-a", "Edit"]);
        assert_eq!(turn.timestamp, "2025-03-01T04:01:00Z", "the first record's time");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `m-origin` was forked twice, and `z-late` is a copy with nothing new.
    #[test]
    fn claude_forks_count_a_shared_reply_in_the_first_transcript_only() {
        let home = temp("claude-forks");
        let project = home.join(".claude/projects/-tmp-x");
        let origin = [
            asked(1, 0, "First"),
            said("r1", 1, 1, [0, 10, 0, 0]),
            asked(2, 0, "Second"),
            said("r2", 2, 1, [0, 20, 0, 0]),
            said("r3", 2, 2, [0, 30, 0, 0]),
        ];
        write(
            &project,
            "m-origin.jsonl",
            &[&origin[..], &[asked(3, 0, "Stay"), said("r4", 3, 1, [0, 40, 0, 0])]].concat(),
        );
        // Forked from the middle. The copy of r2 has its usage in `iterations` only.
        let mut hollow = said("r2", 2, 1, [0; 4]);
        hollow["message"]["usage"]["iterations"] = json!([{"type":"message","input_tokens":0,"output_tokens":20}]);
        write(
            &project,
            "a-fork.jsonl",
            &[asked(2, 0, "Second"), hollow, origin[4].clone(), asked(4, 0, "Leave"), said("f1", 4, 1, [0, 500, 0, 0])],
        );
        write(&project, "z-late.jsonl", &origin);
        // Running at the same time, with nothing in common.
        write(&project, "b-other.jsonl", &[said("o1", 1, 0, [0, 7, 0, 0]), said("o2", 4, 1, [0, 7, 0, 0])]);

        let roots = claude_roots(&home);
        let read = |id: &str, period: &DetailPeriod| read_session_detail(&roots, &home, "claude", id, period, 8.0);
        let fork = read("a-fork", &DetailPeriod::Total);
        assert_eq!(turn_totals(&fork), [vec![20, 30], vec![500]], "first by path; r2 as its original has it");

        let kept = read("m-origin", &DetailPeriod::Total);
        assert_eq!(turn_totals(&kept), [vec![10], vec![0, 0], vec![40]]);
        let shared = &kept.exchanges[1];
        assert_eq!((shared.prompt_preview.as_str(), shared.turn_count), ("Second", 2));
        assert_eq!(shared.tools, ["Tool-r2", "Tool-r3"]);
        assert!(shared.tokens_available && !kept.token_data_unavailable);
        let costs: Vec<f64> = kept.exchanges.iter().map(|e| e.cost).collect();
        assert!((costs[0] - 1.6).abs() < 1e-9 && costs[1] == 0.0 && (costs[2] - 6.4).abs() < 1e-9, "{costs:?}");

        let late = read("z-late", &DetailPeriod::Total);
        assert!(late.found && late.error.is_none());
        assert_eq!(turn_totals(&late), [vec![0], vec![0, 0]], "all of it is counted elsewhere");
        assert_eq!(exchange_rows(&late, false).len(), 2);
        assert!(late.exchanges.iter().all(|e| e.cost == 0.0));

        let day = DetailPeriod::Range("2025-03-02".into(), "2025-03-02".into());
        assert_eq!(turn_totals(&read("m-origin", &day)), [[0, 0]], "still listed in the period");
        assert_eq!(turn_totals(&read("a-fork", &day)), [[20, 30]]);
        assert_eq!(turn_totals(&read("b-other", &DetailPeriod::Total)), [[7, 7]]);

        // A transcript that has changed is read again.
        std::fs::remove_file(project.join("a-fork.jsonl")).unwrap();
        assert_eq!(turn_totals(&read("m-origin", &DetailPeriod::Total)), [vec![10], vec![20, 30], vec![40]]);
        write(&project, "0-new.jsonl", &origin[..2]);
        assert_eq!(turn_totals(&read("m-origin", &DetailPeriod::Total))[0], [0]);
        write(&project, "0-new.jsonl", &origin[..4]);
        assert_eq!(turn_totals(&read("m-origin", &DetailPeriod::Total)), [vec![0], vec![0, 30], vec![40]]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_reply_a_claude_subagent_starts_with_is_counted_there() {
        let home = temp("claude-replay");
        let project = home.join(".claude/projects/-tmp-x");
        write(
            &project,
            "root.jsonl",
            &[
                asked(1, 0, "Go"),
                said("m1", 1, 1, [0, 100, 0, 0]),
                said("m2", 1, 5, [0, 200, 0, 0]),
                said("m3", 1, 9, [0, 400, 0, 0]),
            ],
        );
        let folder = project.join("root/subagents");
        write(&folder, "agent-in.jsonl", &[said("m2", 1, 6, [0, 200, 0, 0]), said("s1", 1, 7, [0, 50, 0, 0])]);
        write(&folder, "agent-own.jsonl", &[said("m3", 1, 9, [0, 400, 0, 0]), said("s2", 1, 10, [0, 30, 0, 0])]);
        // A fork took the rest of this one's replies.
        write(&folder, "agent-taken.jsonl", &[said("s3", 1, 11, [0, 60, 0, 0])]);
        write(
            &home.join(".claude/projects/-tmp-a/x/subagents"),
            "agent-first.jsonl",
            &[said("s3", 1, 11, [0, 60, 0, 0])],
        );

        let roots = claude_roots(&home);
        let listed: HashSet<String> = ["agent-own".to_string()].into();
        let env = DetailEnv {
            roots: &roots,
            home: &home,
            data_dir: None,
            price: None,
            antigravity_roots: &[],
            reasonix_ref: None,
            listed_subagents: &listed,
        };
        let detail = read_session_detail_with(&env, "claude", "root", &DetailPeriod::Total, 3.5);
        assert_eq!(turn_totals(&detail), [[100, 0, 0]], "one counted in the folder, one in its own row");
        let nested: Vec<(&str, u64, u64)> = detail
            .subagents
            .iter()
            .map(|s| (s.session_id.as_str(), s.totals.tokens, (s.totals.cost_usd * 100.0).round() as u64))
            .collect();
        assert_eq!(nested, [("agent-taken", 0, 0), ("agent-in", 250, 250)]);
        assert!((detail.exchanges[0].cost - 1.0).abs() < 1e-9);
        let own = read_session_detail_with(&env, "claude", "agent-own", &DetailPeriod::Total, 1.0);
        assert_eq!(turn_totals(&own), [[400, 30]]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codex_prompts_tokens_and_twins() {
        let dir = temp("codex");
        let uuid = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
        let path = write(
            &dir,
            "r.jsonl",
            &[
                json!({"type":"session_meta","payload":{"id":uuid}}),
                json!({"type":"response_item","timestamp":"2026-12-18T10:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"ctx ## My request for Codex: ship it"}]}}),
                json!({"type":"event_msg","timestamp":"2026-12-18T10:00:00Z","payload":{"type":"user_message","message":"ship it"}}),
                json!({"type":"response_item","payload":{"type":"function_call","name":"shell"}}),
                json!({"type":"event_msg","timestamp":"2026-12-18T10:00:09Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":20,"reasoning_output_tokens":5},"total_token_usage":{"total_tokens":120}}}}),
                json!({"type":"event_msg","timestamp":"2026-12-18T10:00:09Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":100,"cached_input_tokens":60,"output_tokens":20,"reasoning_output_tokens":5},"total_token_usage":{"total_tokens":120}}}}),
            ],
        );
        let detail = read_session_detail_file(&path, "codex", &DetailPeriod::Total, 0.0);
        assert_eq!(detail.canonical_session_id, uuid);
        assert_eq!(detail.exchanges.len(), 1, "the response_item twin is one prompt");
        let ex = &detail.exchanges[0];
        assert_eq!(ex.prompt_preview, "ship it");
        assert_eq!(ex.turns.len(), 1, "a repeated checkpoint counts once");
        assert_eq!(ex.tokens, Tokens::new(40, 20, 60, 0, 5));
        assert_eq!(ex.tools, vec!["shell"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn pi_reported_costs_and_non_reply_labels() {
        let dir = temp("pi");
        let path = write(
            &dir,
            "2026_s1.jsonl",
            &[
                json!({"type":"message","timestamp":"2026-12-18T10:00:00Z","message":{"role":"user","content":[{"type":"image"},{"type":"image"}]}}),
                json!({"type":"message","timestamp":"2026-12-18T10:00:01Z","message":{"role":"assistant","usage":{"input":3,"output":2,"cost":{"total":0.5}},"content":[{"type":"toolCall","name":"bash"}]}}),
                json!({"type":"compaction","timestamp":"2026-12-18T10:00:02Z","usage":{"input":1,"output":1,"cost":{"total":0.25}}}),
            ],
        );
        let detail = read_session_detail_file(&path, "pi", &DetailPeriod::Total, 9.0);
        let ex = &detail.exchanges[0];
        assert_eq!(ex.prompt_preview, "[2 images]");
        assert_eq!(ex.turn_count, 1);
        assert!((ex.cost - 0.75).abs() < 1e-9);
        let rows = exchange_rows(&detail, false);
        assert_eq!(rows[0].turns[1].label, "Compaction summary");
        assert_eq!(find_timestamped(&dir, "s1"), Some(path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn omp_subagents_open_by_the_id_in_their_header() {
        let home = temp("omp-subagent");
        let project = home.join(".omp/agent/sessions/-tmp-x");
        let transcript = |id: &str, prompt: &str, input: u64| {
            [
                json!({"type":"title","title":"Any"}),
                json!({"type":"session","id":id,"cwd":"/tmp/x","timestamp":"2026-12-18T10:00:00Z"}),
                json!({"type":"message","timestamp":"2026-12-18T10:00:01Z","message":{"role":"user","content":[{"type":"text","text":prompt}]}}),
                json!({"type":"message","timestamp":"2026-12-18T10:00:05Z","message":{"role":"assistant","usage":{"input":input,"output":5},"content":[{"type":"toolCall","name":"read"}]}}),
            ]
        };
        let main = write(&project, "2026-12-18T10-00-00-000Z_main-1.jsonl", &transcript("main-1", "Main prompt", 100));
        let folder = main.with_extension("");
        let task = write(&folder, "PortParser.jsonl", &transcript("sub-1", "Port the parser", 10));
        write(&folder, "ReviewParser.jsonl", &transcript("sub-2", "Review the parser", 20));
        let nested = write(&folder.join("PortParser"), "Lexer.jsonl", &transcript("sub-3", "Only the lexer", 30));

        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        let file = |id: &str| resolve_session_file(&roots, &home, "omp", id);
        assert_eq!(file("main-1"), Some(main), "a main session is found by its file name");
        assert_eq!(file("sub-1"), Some(task));
        assert_eq!(file("sub-3"), Some(nested));
        assert_eq!(file("gone"), None);

        let read = |id: &str| read_session_detail(&roots, &home, "omp", id, &DetailPeriod::Total, 1.0);
        for (id, prompt, tokens) in
            [("main-1", "Main prompt", 105), ("sub-1", "Port the parser", 15), ("sub-2", "Review the parser", 25)]
        {
            let detail = read(id);
            assert!(detail.found, "{id}");
            assert_eq!(detail.exchanges.len(), 1);
            assert_eq!(detail.exchanges[0].prompt_preview, prompt);
            assert_eq!(detail.exchanges[0].tokens.total, tokens);
            assert_eq!(detail.exchanges[0].tools, ["read"]);
        }
        assert!(!read("gone").found);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn codebuddy_turns_group_by_message_id() {
        let dir = temp("buddy");
        let path = write(
            &dir,
            "b.jsonl",
            &[
                json!({"type":"message","role":"user","content":"<user_query>fix it</user_query>","timestamp":1_766_000_000_000_i64}),
                json!({"type":"function_call","name":"read","providerData":{"messageId":"r1","usage":{"input_tokens":10,"output_tokens":2}}}),
                json!({"type":"message","role":"assistant","providerData":{"messageId":"r1"}}),
                json!({"type":"function_call","name":"grep"}),
                json!({"type":"message","role":"assistant","providerData":{"usage":{"input_tokens":1,"output_tokens":1,"completion_thinking_tokens":3}}}),
            ],
        );
        let detail = read_session_detail_file(&path, "workbuddy", &DetailPeriod::Total, 0.0);
        let ex = &detail.exchanges[0];
        assert_eq!(ex.prompt_preview, "fix it");
        assert_eq!(ex.turns.len(), 2);
        assert_eq!(ex.turns[0].tools, vec!["read"]);
        assert_eq!(ex.turns[1].tools, vec!["grep"]);
        assert_eq!(ex.turns[1].tokens.total, 5, "Buddy reasoning is additive");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dsh_detail_cuts_the_inherited_prefix() {
        let records = vec![
            json!({"type":"session","id":"c","isSeeded":true}),
            json!({"type":"user/message","seq":1,"time":1000,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"parent prompt"}]}}),
            json!({"type":"session/end-seed","seq":2,"data":{"inherited":true}}),
            json!({"type":"user/message","seq":3,"time":2000,"data":{"source":{"kind":"agent-instructions"},"content":[{"type":"text","text":"AGENTS"}]}}),
            json!({"type":"user/message","seq":4,"time":3000,"data":{"source":{"kind":"user"},"content":[{"type":"text","text":"child prompt"},{"type":"image"}]}}),
            json!({"type":"assistant/message","seq":5,"time":4000,"data":{"usage":{"inputTokens":7,"outputTokens":3},"message":{"id":"m","content":[{"type":"tool-call","name":"edit"}]}}}),
            json!({"type":"assistant/message","seq":6,"time":4000,"data":{"usage":{"inputTokens":7,"outputTokens":3},"message":{"id":"m"}}}),
        ];
        let events = parse_dsh(&records);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0], Event::Prompt { timestamp: iso_from_ms(3000), text: "[image] child prompt".into() });
        assert!(matches!(&events[1], Event::Turn(t) if t.tokens.total == 10 && t.tools == vec!["edit".to_string()]));
    }

    /// Session `s1` read from an `opencode.db` holding `schema`; `None` when
    /// the host points OpenCode's data elsewhere.
    fn opencode_detail(name: &str, schema: &str) -> Option<SessionDetail> {
        if ["XDG_DATA_HOME", "OPENCODE_DB"].iter().any(|k| std::env::var_os(k).is_some()) {
            return None;
        }
        let home = temp(name);
        let data = home.join(".local/share/opencode");
        std::fs::create_dir_all(&data).unwrap();
        rusqlite::Connection::open(data.join("opencode.db")).unwrap().execute_batch(schema).unwrap();
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        // The scan's cost is not used: OpenCode reports its own.
        let detail = read_session_detail(&roots, &home, "opencode", "s1", &DetailPeriod::Total, 99.0);
        let _ = std::fs::remove_dir_all(&home);
        assert!(detail.found);
        Some(detail)
    }

    /// Output, reasoning and total.
    fn split(t: &Tokens) -> [u64; 3] {
        assert_eq!(t.total, t.input + t.output + t.cache_read + t.cache_write);
        [t.output, t.reasoning, t.total]
    }

    fn turn_splits(ex: &Exchange) -> Vec<[u64; 3]> {
        ex.turns.iter().map(|t| split(&t.tokens)).collect()
    }

    #[test]
    fn opencode_reasoning_counts_as_output_in_the_current_schema() {
        let Some(d) = opencode_detail(
            "opencode-v2",
            r#"CREATE TABLE session_v2 (id TEXT);
               CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT, time_created INTEGER);
               CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               INSERT INTO session_v2 VALUES ('s1');
               INSERT INTO session_message VALUES
                 ('u1', 's1', 'user', 1, '{"text":"first"}', 1000),
                 ('a1', 's1', 'assistant', 2, '{"cost":0.5,"tokens":{"input":100,"output":8,"reasoning":34,"cache":{"read":20,"write":3}}}', 2000),
                 ('c1', 's1', 'compaction', 3, '{}', 4000),
                 ('c2', 's1', 'compaction', 4, '{"cost":0.125,"tokens":{"input":7,"output":2,"reasoning":5,"cache":{"read":0,"write":0}}}', 6000),
                 ('u2', 's1', 'user', 5, '{"text":"second"}', 7000),
                 ('a2', 's1', 'assistant', 6, '{"cost":0.25,"tokens":{"input":10,"output":4,"reasoning":0,"cache":{"read":1,"write":0}}}', 8000);
               INSERT INTO message VALUES
                 ('a1', 's1', '{"role":"assistant"}', 2000),
                 ('task', 's1', '{"role":"user"}', 2500),
                 ('sub', 's1', '{"role":"assistant","parentID":"task","cost":1,"tokens":{"input":30,"output":6,"reasoning":9,"cache":{"read":0,"write":0}}}', 3000),
                 ('sum', 's1', '{"role":"assistant","parentID":"c1","summary":true,"cost":2,"tokens":{"input":40,"output":1,"reasoning":11,"cache":{"read":0,"write":0}}}', 5000);
               INSERT INTO part VALUES
                 ('p1', 'task', 's1', '{"type":"subtask"}', 2500),
                 ('p2', 'sub', 's1', '{"type":"tool","tool":"task"}', 3000);"#,
        ) else {
            return;
        };
        assert_eq!(d.exchanges.len(), 2);
        let first = &d.exchanges[0];
        assert_eq!(
            turn_splits(first),
            [[42, 34, 165], [15, 9, 45], [12, 11, 52], [7, 5, 14]],
            "the reply, the migrated subtask, the migrated summary, the compaction"
        );
        assert_eq!(split(&first.tokens), [76, 59, 276]);
        assert_eq!(first.cost, 3.625, "OpenCode's own cost");
        let second = &d.exchanges[1];
        assert_eq!(turn_splits(second), [[4, 0, 15]], "nothing to add without reasoning");
        assert_eq!((split(&second.tokens), second.cost), ([4, 0, 15], 0.25));
    }

    #[test]
    fn opencode_reasoning_counts_as_output_in_the_legacy_schema() {
        let schema = |reasoning: &str| {
            format!(
                r#"CREATE TABLE session (id TEXT);
                   CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
                   CREATE TABLE part (id TEXT, message_id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
                   INSERT INTO session VALUES ('s1');
                   INSERT INTO message VALUES
                     ('m1', 's1', '{{"role":"user"}}', 1000),
                     ('m2', 's1', '{{"role":"assistant","cost":0.5,"tokens":{{"input":100,"output":8{reasoning},"cache":{{"read":20,"write":3}}}}}}', 2000),
                     ('m3', 's1', '{{"role":"assistant","cost":0.25,"tokens":{{"input":10,"output":4,"cache":{{"read":1,"write":0}}}}}}', 3000);"#
            )
        };
        let Some(d) = opencode_detail("opencode-v1", &schema(r#","reasoning":34"#)) else { return };
        assert_eq!(d.exchanges.len(), 1);
        assert_eq!(turn_splits(&d.exchanges[0]), [[42, 34, 165], [4, 0, 15]]);
        assert_eq!(split(&d.exchanges[0].tokens), [46, 34, 180]);
        assert_eq!(d.exchanges[0].cost, 0.75);

        let plain = opencode_detail("opencode-v1-plain", &schema("")).unwrap();
        assert_eq!(turn_splits(&plain.exchanges[0]), [[8, 0, 131], [4, 0, 15]], "unchanged without reasoning");
        assert_eq!(split(&plain.exchanges[0].tokens), [12, 0, 146]);
        assert_eq!(plain.exchanges[0].cost, 0.75);
    }

    #[test]
    fn opencode_and_missing_clients() {
        let home = temp("none");
        std::fs::create_dir_all(&home).unwrap();
        let roots =
            Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
        for client in ["opencode", "antigravity", "dsh", "codebuddy", "workbuddy", "codex"] {
            let d = read_session_detail(
                &roots,
                &home,
                client,
                "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b",
                &DetailPeriod::Total,
                0.0,
            );
            assert!(!d.found && d.error.is_none(), "{client}");
        }
        let _ = std::fs::remove_dir_all(&home);
    }
}
