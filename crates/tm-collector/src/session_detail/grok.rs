//! Grok's own records. Two generations of the CLI keep them apart:
//!
//! - `<sessions>/<workspace>/<id>/updates.jsonl`: a stream of updates. Chunks
//!   of the prompt and the reply, tool calls, and at the end of a turn
//!   `turn_completed` with the turn's `usage`.
//! - `<grok home>/agent-host/projects/<project>/agent-transcripts/<id>/<id>.jsonl`:
//!   prompts, replies and tool calls, without times or usage. The usage is in
//!   `agent-host/sessions/<id>/usage.json`, an entry per turn.
//!
//! In both, the usage is that of a whole turn, not of each reply in it, so a
//! turn with usage is one row. A turn without any stays, marked unavailable;
//! the scan's estimate from the size of the context is not repeated here.

use super::*;
use crate::session_metadata::common::{home_dir, json_time_ms, mtime_ms, read_json};
use crate::session_metadata::{cursor_chats, providers};

const MAX_JSON_BYTES: u64 = 16 * 1024 * 1024;

pub(super) fn read(home: &Path, id: &str, period: &DetailPeriod, session_cost: f64) -> Option<SessionDetail> {
    let id = id.trim();
    let id = id.strip_prefix("grok:").unwrap_or(id);
    if !is_safe_session_id(id) {
        return None;
    }
    let roots = session_roots(home);
    let mut events = Vec::new();
    for updates in roots.iter().flat_map(|root| updates_files(root, id)) {
        match read_lines(&updates) {
            Ok(lines) => events.extend(parse_updates(&lines, mtime_ms(&updates))),
            Err("not-found") => {}
            Err(error) => return Some(unreadable(error)),
        }
    }
    for host in roots.iter().filter_map(|root| Some(root.parent()?.join("agent-host"))) {
        match read_agent_host(&host, id) {
            Ok(found) => events.extend(found),
            Err(error) => return Some(unreadable(error)),
        }
    }
    if events.is_empty() {
        return None;
    }
    let mut detail = finish(events, period, session_cost, false);
    detail.token_data_unavailable =
        !detail.exchanges.is_empty() && detail.exchanges.iter().flat_map(|e| &e.turns).all(|t| !t.tokens_available);
    Some(detail)
}

/// The `sessions` directories. The environment is this machine's: it says
/// nothing about the home of a WSL distro.
fn session_roots(home: &Path) -> Vec<PathBuf> {
    let roots = if home_dir().is_some_and(|own| own == home) {
        providers::grok_roots(home)
    } else {
        vec![home.join(".grok/sessions")]
    };
    let mut seen = HashSet::new();
    roots.into_iter().filter(|r| seen.insert(std::fs::canonicalize(r).unwrap_or_else(|_| r.clone()))).collect()
}

/// `<root>/<workspace>/<id>/updates.jsonl`, in every workspace that has one.
fn updates_files(root: &Path, id: &str) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .map(|workspace| workspace.path().join(id).join("updates.jsonl"))
        .filter(|path| path.is_file())
        .collect();
    found.sort();
    found
}

/// A turn's or session's usage. `inputTokens` includes what came from the
/// cache and `outputTokens` the reasoning, unless `totalTokens` says that they
/// are not all there is. As the scan has it.
fn usage(value: &Value) -> Tokens {
    let field = |name: &str| num(value.get(name));
    let (input, output, total) = (field("inputTokens"), field("outputTokens"), field("totalTokens"));
    let (read, written, reasoning) =
        (field("cachedReadTokens"), field("cacheCreationTokens"), field("reasoningTokens"));
    if total == 0 || total == input + output {
        let read = read.min(input);
        Tokens::new(input - read, output, read, written, reasoning.min(output))
    } else {
        Tokens::new(input, output + reasoning, read, written, reasoning)
    }
}

/// The text the user typed; `None` for context that was sent along.
fn prompt_text(text: &str) -> Option<String> {
    static QUERY: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    const CONTEXT: [&str; 12] = [
        "<user_info",
        "<user_instructions",
        "<rules",
        "<environment_context",
        "<system-reminder",
        "<system_reminder",
        "<fork-context",
        "<resume-context",
        "<background_context",
        "<manually_attached_skills",
        "<timestamp",
        "<git_status",
    ];
    let query = QUERY.get_or_init(|| regex::Regex::new(r"(?s)<user_query>\s*(.*?)\s*</user_query>").expect("regex"));
    let queries: Vec<&str> = query.captures_iter(text).filter_map(|c| Some(c.get(1)?.as_str())).collect();
    if !queries.is_empty() {
        return Some(clean_prompt_text(&queries.join(" "))).filter(|text| !text.is_empty());
    }
    let start = text.trim_start();
    if CONTEXT.iter().any(|tag| start.starts_with(tag)) { None } else { typed(text) }
}

// ----------------------------------------------------------- updates.jsonl

/// A turn while its updates are read.
#[derive(Default)]
struct Draft {
    prompt_index: Option<u64>,
    prompt: String,
    asked_at: String,
    /// The last sign of the reply; empty before the first one.
    replied_at: String,
    /// The tools called, by the updates that name them.
    tools: Vec<ToolCall>,
    done: bool,
    usage: Option<Tokens>,
}

struct ToolCall {
    id: String,
    name: String,
    /// How well `name` names the tool: its title is the last resort.
    rank: u8,
}

impl Draft {
    fn started(&self) -> bool {
        self.done || !self.replied_at.is_empty()
    }

    fn call(&mut self, update: &Value) {
        let id = str_of(update, "toolCallId");
        let Some((rank, name)) = tool_name(update) else { return };
        match self.tools.iter_mut().find(|call| !id.is_empty() && call.id == id) {
            Some(call) if rank > call.rank => (call.rank, call.name) = (rank, name),
            Some(_) => {}
            None => self.tools.push(ToolCall { id: id.to_string(), name, rank }),
        }
    }

    fn finish(self, events: &mut Vec<Event>) {
        let started = self.started();
        if let Some(text) = prompt_text(&self.prompt) {
            events.push(Event::Prompt { timestamp: self.asked_at.clone(), text });
        }
        if started {
            events.push(Event::Turn(Turn {
                timestamp: Some(self.replied_at).filter(|at| !at.is_empty()).unwrap_or(self.asked_at),
                tokens: self.usage.unwrap_or_default(),
                tokens_available: self.usage.is_some(),
                tools: uniq(self.tools.into_iter().map(|call| call.name).collect()),
                ..Default::default()
            }));
        }
    }
}

/// What a `tool_call` calls the tool, and how good a name that is.
fn tool_name(update: &Value) -> Option<(u8, String)> {
    let input = update.get("rawInput").unwrap_or(&Value::Null);
    let tool = update.get("_meta").and_then(|m| m.get("x.ai/tool")).unwrap_or(&Value::Null);
    let variant = str_of(input, "variant");
    // One tool that calls the others, those of MCP servers.
    let through = variant == "UseTool" || str_of(tool, "kind") == "use_tool";
    let called = if through { str_of(input, "tool_name") } else { "" };
    [(3, called), (2, str_of(tool, "name")), (1, variant), (0, str_of(update, "title"))]
        .into_iter()
        .map(|(rank, name)| (rank, name.trim()))
        .find(|(_, name)| !name.is_empty())
        .map(|(rank, name)| (rank, name.to_string()))
}

/// When an update was written: `agentTimestampMs`, else `timestamp` in
/// seconds, milliseconds or ISO 8601.
fn update_time(record: &Value, params: &Value) -> Option<i64> {
    let meta = params.get("_meta").and_then(|m| m.get("agentTimestampMs"));
    json_time_ms(meta)
        .or_else(|| json_time_ms(record.get("timestamp")).map(|t| if t < 100_000_000_000 { t * 1000 } else { t }))
}

/// `written`: the file's own time, for updates without one.
///
/// Turns the user rewound stay: their tokens were used, and the scan counts
/// them.
fn parse_updates(lines: &[Value], written: Option<i64>) -> Vec<Event> {
    let mut events = Vec::new();
    let mut current: Option<Draft> = None;
    let mut completed = HashSet::new();
    let mut at = String::new();
    for record in lines {
        let params = record.get("params").filter(|p| p.is_object()).unwrap_or(record);
        let Some(update) = params.get("update") else { continue };
        if let Some(ms) = update_time(record, params).or(written.filter(|_| at.is_empty())) {
            at = iso_from_ms(ms);
        }
        let meta = update.get("_meta").unwrap_or(&Value::Null);
        let kind = str_of(update, "sessionUpdate");
        if kind == "user_message_chunk" {
            if meta.get("hostTurn").is_some_and(|host| !matches!(host, Value::Null | Value::Bool(false))) {
                continue;
            }
            let index = meta.get("promptIndex").and_then(Value::as_u64);
            let next = current.as_ref().is_some_and(|draft| {
                draft.started() || (!draft.prompt.is_empty() && index.is_some() && index != draft.prompt_index)
            });
            if next && let Some(draft) = current.take() {
                draft.finish(&mut events);
            }
            let draft = current.get_or_insert_with(|| Draft {
                prompt_index: index,
                asked_at: at.clone(),
                ..Default::default()
            });
            draft.prompt.push_str(chunk_text(update.get("content")));
            continue;
        }
        if !matches!(kind, "agent_message_chunk" | "tool_call" | "tool_call_update" | "turn_completed") {
            continue;
        }
        if kind == "turn_completed" {
            let id = str_of(update, "prompt_id");
            if !id.is_empty() && !completed.insert(id) {
                continue;
            }
        } else if kind == "tool_call_update" {
            // The end of a call can come after the turn; it is not a new one.
            if let Some(draft) = current.as_mut().filter(|draft| {
                let id = str_of(update, "toolCallId");
                draft.tools.iter().any(|call| call.id == id)
            }) {
                draft.call(update);
            }
            continue;
        }
        // More after the end of a turn: the program went on without a prompt.
        if current.as_ref().is_some_and(|draft| draft.done)
            && let Some(draft) = current.take()
        {
            draft.finish(&mut events);
        }
        let draft = current.get_or_insert_with(Draft::default);
        draft.replied_at.clone_from(&at);
        match kind {
            "tool_call" => draft.call(update),
            "turn_completed" => {
                draft.done = true;
                draft.usage = update.get("usage").map(usage).filter(|tokens| tokens.total > 0);
            }
            _ => {}
        }
    }
    if let Some(draft) = current {
        draft.finish(&mut events);
    }
    events
}

fn chunk_text(content: Option<&Value>) -> &str {
    match content {
        Some(Value::String(text)) => text,
        Some(block) => str_of(block, "text"),
        None => "",
    }
}

// -------------------------------------------------------------- agent-host

/// A prompt of the transcript, with the replies up to the next one.
#[derive(Default)]
struct Asked {
    prompt: Option<String>,
    /// To the minute; empty when the transcript has none.
    at: String,
    replies: Vec<Vec<String>>,
    usage: Vec<(String, Tokens)>,
}

fn read_agent_host(host: &Path, id: &str) -> Result<Vec<Event>, &'static str> {
    let folder = host.join("sessions").join(id);
    let mut asked = match newest_named(&host.join("projects"), id) {
        Some(transcript) => match read_lines(&transcript) {
            Ok(lines) => parse_transcript(&lines),
            Err("not-found") => Vec::new(),
            Err(error) => return Err(error),
        },
        None => Vec::new(),
    };
    let recorded = read_json(&folder.join("usage.json"), MAX_JSON_BYTES).unwrap_or_default();
    let mut first = Asked::default();
    for (number, at, tokens) in recorded_turns(&recorded) {
        let fits = |a: &Asked| a.at.is_empty() || at.is_empty() || a.at <= at;
        let numbered = number.checked_sub(1).filter(|n| asked.get(*n).is_some_and(fits));
        match numbered.or_else(|| asked.iter().rposition(fits)) {
            Some(index) => asked[index].usage.push((at, tokens)),
            None => first.usage.push((at, tokens)),
        }
    }
    let created = read_json(&folder.join("meta.json"), MAX_JSON_BYTES)
        .and_then(|meta| json_time_ms(meta.get("createdAtMs")))
        .map(iso_from_ms)
        .unwrap_or_default();
    let mut events = Vec::new();
    let mut last = created;
    for asked in std::iter::once(first).chain(asked) {
        asked.finish(&mut last, &mut events);
    }
    Ok(events)
}

impl Asked {
    /// `last`: the time of what came before, for what has none.
    fn finish(self, last: &mut String, events: &mut Vec<Event>) {
        if !self.at.is_empty() {
            last.clone_from(&self.at);
        } else if let Some((at, _)) = self.usage.first().filter(|(at, _)| !at.is_empty()) {
            last.clone_from(at);
        }
        if let Some(text) = self.prompt {
            events.push(Event::Prompt { timestamp: last.clone(), text });
        }
        if self.usage.is_empty() {
            events.extend(
                self.replies
                    .into_iter()
                    .map(|tools| Event::Turn(Turn { timestamp: last.clone(), tools, ..Default::default() })),
            );
            return;
        }
        let mut tools = uniq(self.replies.into_iter().flatten().collect());
        for (at, tokens) in self.usage {
            if !at.is_empty() {
                last.clone_from(&at);
            }
            events.push(Event::Turn(Turn {
                timestamp: last.clone(),
                tokens,
                tokens_available: true,
                tools: std::mem::take(&mut tools),
                ..Default::default()
            }));
        }
    }
}

fn parse_transcript(lines: &[Value]) -> Vec<Asked> {
    let mut asked: Vec<Asked> = Vec::new();
    for record in lines {
        let message = record.get("message").unwrap_or(record);
        let content = message.get("content");
        let role = Some(str_of(record, "role")).filter(|role| !role.is_empty()).unwrap_or(str_of(message, "role"));
        match role {
            "user" => {
                let text = cursor_chats::content_text(content.unwrap_or(&Value::Null));
                if let Some(prompt) = prompt_text(&text) {
                    let at = cursor_chats::prompt_time(&text).unwrap_or_default();
                    asked.push(Asked { prompt: Some(prompt), at, ..Default::default() });
                }
            }
            "assistant" => {
                if asked.is_empty() {
                    asked.push(Asked::default());
                }
                asked.last_mut().expect("asked").replies.push(tool_names(content));
            }
            _ => {}
        }
    }
    asked
}

/// The turns in `usage.json`: number, end and usage. The scan counts what the
/// session's own total has beyond them as well, so it is one more.
fn recorded_turns(recorded: &Value) -> Vec<(usize, String, Tokens)> {
    let time = |value: Option<&Value>| json_time_ms(value).map(iso_from_ms).unwrap_or_default();
    let mut turns: Vec<(usize, String, Tokens)> = recorded
        .get("turns")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|turn| (num(turn.get("turnNumber")) as usize, time(turn.get("endedAt")), usage(turn)))
        .filter(|(_, _, tokens)| tokens.total > 0)
        .collect();
    turns.sort_by(|a, b| a.1.cmp(&b.1).then(a.0.cmp(&b.0)));
    let session = recorded.get("session").map(usage).unwrap_or_default();
    let mut counted = Tokens::default();
    turns.iter().for_each(|(_, _, tokens)| counted.add(tokens));
    let rest = Tokens::new(
        session.input.saturating_sub(counted.input),
        session.output.saturating_sub(counted.output),
        session.cache_read.saturating_sub(counted.cache_read),
        session.cache_write.saturating_sub(counted.cache_write),
        session.reasoning.saturating_sub(counted.reasoning),
    );
    if rest.total > 0 {
        turns.push((0, time(recorded.get("updatedAt")), rest));
    }
    turns
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{claude_roots, temp, write};
    use super::*;

    const DAY1: &str = "2025-03-01T04:10:00.000Z";
    const DAY2: &str = "2025-03-02T04:10:00.000Z";

    fn open(home: &Path, id: &str, period: &DetailPeriod) -> SessionDetail {
        read_session_detail(&claude_roots(home), home, "grok", id, period, 4.0)
    }

    fn prompts(detail: &SessionDetail) -> Vec<&str> {
        detail.exchanges.iter().map(|e| e.prompt_preview.as_str()).collect()
    }

    fn totals(detail: &SessionDetail) -> Vec<Vec<u64>> {
        detail.exchanges.iter().map(|e| e.turns.iter().map(|t| t.tokens.total).collect()).collect()
    }

    fn used(input: u64, output: u64, read: u64) -> Value {
        json!({"inputTokens":input,"outputTokens":output,"totalTokens":input + output,"cachedReadTokens":read,
            "reasoningTokens":1,"cacheCreationTokens":0})
    }

    fn update(at: &str, update: Value) -> Value {
        json!({"timestamp":at,"method":"session/update","params":{"sessionId":"s1","update":update}})
    }

    fn asked(at: &str, index: u64, text: &str) -> Value {
        let content = json!({"type":"text","text":text});
        update(at, json!({"sessionUpdate":"user_message_chunk","content":content,"_meta":{"promptIndex":index}}))
    }

    fn said(at: &str) -> Value {
        update(at, json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"ok"}}))
    }

    fn ended(at: &str, prompt: &str, usage: Value) -> Value {
        update(at, json!({"sessionUpdate":"turn_completed","prompt_id":prompt,"usage":usage}))
    }

    #[test]
    fn usage_is_read_as_the_scan_reads_it() {
        let read = |mut value: Value, total: Value| {
            value["totalTokens"] = total;
            value["reasoningTokens"] = json!(20);
            usage(&value)
        };
        let inside = Tokens::new(600, 50, 400, 0, 20);
        assert_eq!(read(used(1000, 50, 400), json!(1050)), inside);
        assert_eq!(read(used(1000, 50, 400), Value::Null), inside);
        assert_eq!(read(used(1000, 50, 400), json!(1470)), Tokens::new(1000, 70, 400, 0, 20));
        assert_eq!(read(used(100, 5, 400), json!(105)), Tokens::new(0, 5, 100, 0, 5));
    }

    #[test]
    fn a_grok_session_opens_from_its_updates() {
        let home = temp("grok-updates");
        let call = json!({"sessionUpdate":"tool_call","toolCallId":"c1","title":"Read a file","rawInput":{}});
        let named = json!({"sessionUpdate":"tool_call_update","toolCallId":"c1","status":"completed",
            "_meta":{"x.ai/tool":{"name":"read_file"}}});
        let mcp = json!({"sessionUpdate":"tool_call","toolCallId":"c2","title":"MCP",
            "rawInput":{"variant":"UseTool","tool_name":"docs__search"}});
        let host = json!({"sessionUpdate":"user_message_chunk","content":{"type":"text","text":"tick"},
            "_meta":{"hostTurn":true}});
        let path = write(
            &home.join(".grok/sessions/%2Ftmp%2Fx/s1"),
            "updates.jsonl",
            &[
                asked(DAY1, 0, "<user_info>OS: mac</user_info>"),
                asked(DAY1, 0, "<user_query>\nFirst  one\n</user_query>"),
                said(DAY1),
                update(DAY1, call),
                update(DAY1, named),
                update(DAY1, mcp),
                ended(DAY1, "p1", used(100, 10, 40)),
                ended(DAY1, "p1", used(100, 10, 40)),
                update(DAY1, host),
                said(DAY1),
                ended(DAY1, "p2", used(20, 2, 0)),
                asked(DAY2, 1, "Second"),
                said(DAY2),
                ended(DAY2, "p3", Value::Null),
                asked(DAY2, 2, "<system-reminder>note</system-reminder>"),
                asked(DAY2, 3, "Unanswered"),
            ],
        );
        let mut damaged = std::fs::read_to_string(&path).unwrap();
        damaged.insert_str(0, "not json\n[]\n{\"params\":{\"update\":7}}\n");
        damaged.push_str("{\"params\":");
        std::fs::write(&path, damaged).unwrap();
        write(&home.join(".grok/sessions/%2Ftmp%2Fy/s1"), "updates.jsonl", &[]);

        let detail = open(&home, "s1", &DetailPeriod::Total);
        assert!(detail.found && !detail.token_data_unavailable);
        assert_eq!(prompts(&detail), ["First one", "Second"]);
        assert_eq!(totals(&detail), [vec![110, 22], vec![0]]);
        let first = &detail.exchanges[0];
        assert_eq!(first.tools, ["read_file", "docs__search"]);
        assert_eq!(first.turns[0].tokens, Tokens::new(60, 10, 40, 0, 1));
        assert!((first.cost - 4.0).abs() < 1e-9);
        assert!(!detail.exchanges[1].tokens_available, "a turn without usage says so");

        let day = DetailPeriod::Range("2025-03-02".into(), "2025-03-02".into());
        let second = open(&home, "s1", &day);
        assert_eq!(prompts(&second), ["Second"]);
        assert!(second.token_data_unavailable);
        assert!(!open(&home, "gone", &DetailPeriod::Total).found);
        assert!(!open(&home, "..", &DetailPeriod::Total).found);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn update_times_come_in_several_forms() {
        let time = |record: Value| update_time(&record, record.get("params").unwrap_or(&Value::Null));
        assert_eq!(time(json!({"timestamp":1_740_802_200})), Some(1_740_802_200_000));
        assert_eq!(time(json!({"timestamp":1_740_802_200_123_i64})), Some(1_740_802_200_123));
        assert_eq!(time(json!({"timestamp":DAY1})), Some(1_740_802_200_000));
        let own = json!({"timestamp":1_740_802_200,"params":{"_meta":{"agentTimestampMs":1_740_800_000_000_i64}}});
        assert_eq!(time(own), Some(1_740_800_000_000));
        let events = parse_updates(&[json!({"params":{"update":{"sessionUpdate":"turn_completed"}}})], Some(1000));
        assert!(matches!(&events[..], [Event::Turn(turn)] if turn.timestamp == "1970-01-01T00:00:01.000Z"));
    }

    fn transcript(home: &Path, id: &str, lines: &[Value]) -> PathBuf {
        let folder = home.join(".grok/agent-host/projects/tmp-x/agent-transcripts").join(id);
        write(&folder, &format!("{id}.jsonl"), lines)
    }

    fn turn(number: u64, at: &str, mut usage: Value) -> Value {
        usage["turnNumber"] = json!(number);
        usage["endedAt"] = json!(at);
        usage
    }

    fn usage_file(home: &Path, id: &str, turns: &[Value], session: Value) {
        let recorded = json!({"sessionId":id,"turns":turns,"session":session,"updatedAt":DAY2});
        write(&home.join(".grok/agent-host/sessions").join(id), "usage.json", &[recorded]);
    }

    fn line(role: &str, blocks: Value) -> Value {
        json!({"role":role,"message":{"content":blocks}})
    }

    fn query(time: &str, text: &str) -> Value {
        let text = format!("<timestamp>{time}</timestamp>\n<user_query>\n{text}\n</user_query>");
        line("user", json!([{"type":"text","text":text}]))
    }

    #[test]
    fn an_agent_host_session_joins_its_transcript_and_its_usage() {
        let home = temp("grok-host");
        let first = "Saturday, Mar 1, 2025, 4:05 AM (UTC)";
        let path = transcript(
            &home,
            "s1",
            &[
                line("user", json!([{"type":"text","text":"<user_info>mac</user_info>"}])),
                query(first, "One"),
                line("assistant", json!([{"type":"text","text":"a"},{"type":"tool_use","name":"Shell","input":{}}])),
                line("user", json!([{"type":"tool_result","content":"x"}])),
                line("assistant", json!([{"type":"tool_use","name":"Read","input":{}}])),
                // Stopped before the first request was done.
                query(first, "Two"),
                query("Saturday, Mar 1, 2025, 11:59 PM (UTC-4)", "Three"),
                line("assistant", json!([{"type":"text","text":"c"}])),
            ],
        );
        let mut damaged = std::fs::read_to_string(&path).unwrap();
        damaged.push_str("{\"role\":\"assis");
        std::fs::write(&path, damaged).unwrap();
        transcript(&home.join("other"), "s1", &[]);
        let turns = [turn(1, DAY1, used(100, 10, 0)), turn(3, DAY2, used(50, 5, 0))];
        usage_file(&home, "s1", &turns, used(170, 16, 0));

        let detail = open(&home, "s1", &DetailPeriod::Total);
        assert!(detail.found && !detail.token_data_unavailable);
        assert_eq!(prompts(&detail), ["One", "Three"]);
        assert_eq!(totals(&detail), [vec![110], vec![55, 21]], "what the session has beyond its turns comes last");
        assert_eq!(detail.exchanges[0].turns[0].tools, ["Shell", "Read"]);
        assert_eq!(detail.exchanges[0].turns[0].timestamp, DAY1);
        let day = DetailPeriod::Range("2025-03-01".into(), "2025-03-01".into());
        assert_eq!(prompts(&open(&home, "s1", &day)), ["One"]);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn an_agent_host_session_opens_with_only_one_of_the_two() {
        let home = temp("grok-half");
        transcript(&home, "s1", &[]);
        usage_file(&home, "s1", &[turn(1, DAY1, used(100, 10, 0))], used(100, 10, 0));
        let detail = open(&home, "s1", &DetailPeriod::Total);
        assert_eq!((prompts(&detail), totals(&detail)), (vec![""], vec![vec![110]]));

        let asked = query("Saturday, Mar 1, 2025, 4:05 AM (UTC)", "Hello");
        let reply = |tool: &str| line("assistant", json!([{"type":"tool_use","name":tool}]));
        transcript(&home, "s2", &[asked, reply("Shell"), reply("Read")]);
        let detail = open(&home, "s2", &DetailPeriod::Total);
        assert!(detail.found && detail.token_data_unavailable);
        assert_eq!(detail.exchanges[0].turns.len(), 2, "a row per reply when no usage joins them");
        assert_eq!(detail.exchanges[0].turns[1].timestamp, "2025-03-01T04:05:00.000Z");

        transcript(&home, "s3", &[]);
        assert!(!open(&home, "s3", &DetailPeriod::Total).found, "never used");
        let _ = std::fs::remove_dir_all(&home);
    }
}
