//! Prompt-level Session Details (`src/shared/sessionDetail.js`
//! `readSessionDetail`, its Claude / Codex / Pi transcript parsers,
//! `groupEvents`, `filterExchangesByPeriod`, `distributeCost`,
//! `sumRealCost`, plus `renderer/sessionDetail.js` `exchangeRows`).
//!
//! A transcript is read once, read-only, line by line; a record over 16 MiB
//! fails the read (`line-too-large`) instead of dropping usage.
//!
//! Not ported in this pass: the CodeBuddy / WorkBuddy, OpenCode,
//! Antigravity, DSH and Reasonix readers (`readCodebuddyExtensionSessionDetail`,
//! `readOpenCodeSessionDetail`, `providers/antigravity|dsh|reasonix/
//! sessionDetail.js`), the Codex Dots ledger fallback and the WSL home
//! fallback; those sessions report "Transcript not found".

use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, TimeZone};
use serde_json::Value;

use crate::session_activity::{Roots, claude_session_files, codex_session_file, is_safe_session_id};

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
    obj.get("timestamp").and_then(Value::as_str).unwrap_or("").to_string()
}

/// `parseClaudeTranscriptLines`: resume replays (repeated `uuid`) and
/// content-block splits (repeated `message.id`) count once.
fn parse_claude(lines: &[Value]) -> Vec<Event> {
    let mut events: Vec<Event> = Vec::new();
    let mut seen = HashSet::new();
    let mut by_message: HashMap<String, usize> = HashMap::new();
    for obj in lines {
        if let Some(uuid) = obj.get("uuid").and_then(Value::as_str).filter(|u| !u.is_empty())
            && !seen.insert(uuid.to_string())
        {
            continue;
        }
        let message = obj.get("message").cloned().unwrap_or(Value::Null);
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
            let id = message.get("id").and_then(Value::as_str).filter(|i| !i.is_empty()).map(str::to_string);
            if let Some(id) = &id
                && let Some(&index) = by_message.get(id)
            {
                if let Event::Turn(turn) = &mut events[index] {
                    let mut all = turn.tools.clone();
                    all.extend(tools);
                    turn.tools = uniq(all);
                }
                continue;
            }
            let tokens = Tokens::new(
                num(u.get("input_tokens")),
                num(u.get("output_tokens")),
                num(u.get("cache_read_input_tokens")),
                num(u.get("cache_creation_input_tokens")),
                0,
            );
            if let Some(id) = id {
                by_message.insert(id, events.len());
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
    events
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

fn local_day(timestamp: &str) -> Option<(i32, u32, u32)> {
    let at = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?;
    let local = Local.from_utc_datetime(&at.naive_utc());
    Some((local.year(), local.month(), local.day()))
}

/// `withinPeriod`
fn within_period(timestamp: &str, period: &DetailPeriod, now: (i32, u32, u32)) -> bool {
    if *period == DetailPeriod::Total {
        return true;
    }
    let Some(day) = local_day(timestamp) else { return false };
    match period {
        DetailPeriod::Total => true,
        DetailPeriod::Today => day == now,
        DetailPeriod::Month => day.0 == now.0 && day.1 == now.1,
        DetailPeriod::Range(start, end) => {
            let key = format!("{:04}-{:02}-{:02}", day.0, day.1, day.2);
            key.as_str() >= start.as_str() && key.as_str() <= end.as_str()
        }
    }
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

/// `resolveSessionFile` for the clients this reader parses.
pub fn resolve_session_file(roots: &Roots, home: &Path, client: &str, id: &str) -> Option<PathBuf> {
    if !is_safe_session_id(id) {
        return None;
    }
    match client {
        "claude" => {
            let ids: HashSet<String> = [id.to_string()].into_iter().collect();
            claude_session_files(roots, &ids).remove(id)
        }
        "codex" => codex_session_file(roots, id).or_else(|| find_codex_by_name(&roots.codex_home, id)),
        "pi" => find_timestamped(&home.join(".pi/agent/sessions"), id),
        "omp" => find_timestamped(&home.join(".omp/agent/sessions"), id),
        "senpi" => find_timestamped(&home.join(".senpi/agent/sessions"), id),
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

/// `readSessionDetail`
pub fn read_session_detail(
    roots: &Roots,
    home: &Path,
    client: &str,
    session_id: &str,
    period: &DetailPeriod,
    session_cost: f64,
) -> SessionDetail {
    let Some(path) = resolve_session_file(roots, home, client, session_id) else {
        return SessionDetail::default();
    };
    read_session_detail_file(&path, client, period, session_cost)
}

/// [`read_session_detail`] for a resolved transcript.
pub fn read_session_detail_file(path: &Path, client: &str, period: &DetailPeriod, session_cost: f64) -> SessionDetail {
    let lines = match read_lines(path) {
        Ok(lines) => lines,
        Err("not-found") => return SessionDetail::default(),
        Err(error) => return SessionDetail { error: Some(error), ..Default::default() },
    };
    let pi = matches!(client, "pi" | "omp" | "senpi");
    let (events, canonical) = match client {
        "codex" => parse_codex(&lines),
        _ if pi => (parse_pi(&lines), String::new()),
        _ => (parse_claude(&lines), String::new()),
    };
    let now = Local::now();
    let mut exchanges = filter_by_period(group_events(events), period, (now.year(), now.month(), now.day()));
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
        token_data_unavailable: false,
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

    fn write(dir: &Path, name: &str, lines: &[Value]) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        path
    }

    fn temp(name: &str) -> PathBuf {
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
}
