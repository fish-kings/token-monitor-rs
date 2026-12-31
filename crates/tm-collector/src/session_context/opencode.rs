//! OpenCode: the total is the last reply's tokens, the window size the model's
//! limit from OpenCode's own global configuration or model list ([`catalog`]).
//!
//! OpenCode 2 keeps a session in `session_message`, with the content of newer
//! replies in `session_part`. Its window starts at the last completed
//! compaction, which holds the summary and a shortened copy of the latest
//! messages. The skills, instruction files and tool catalog it was sent are in
//! `instruction_state`; the built-in prompt and the tool definitions are not
//! on record.
//!
//! OpenCode 1 keeps it in `message` and `part`, and records neither prompt nor
//! instructions. After a compaction the window holds the summary and the
//! messages from `tail_start_id` on. An old tool result it cleared stays in the
//! table, marked with the time. Both tables hold a session that OpenCode 2 took
//! over; until it goes on, the old ones say more.

use std::path::PathBuf;

use rusqlite::Connection;

use super::*;
use crate::session_metadata::common::{env_nonempty, normalize_context, open_ro, row_f64, row_text, table_columns};
use crate::session_metadata::opencode::db_paths;

mod catalog;

/// The built-in prompt's part of what `instruction_state` does not hold: about
/// 2 100 of 5 200 tokens in version 2.6.
const SYSTEM_SHARE_BESIDE_INSTRUCTIONS: f64 = 0.4;
/// How much of a tool result a compaction keeps, in characters.
const KEPT_RESULT_CHARS: usize = 1250;
const TOKEN_FIELDS: [&str; 5] = ["input", "output", "reasoning", "cache.read", "cache.write"];

/// The row that states what is in the window.
struct Last {
    compacted: bool,
    provider: String,
    model: String,
    used: f64,
    id: String,
    /// Whether it is a `session_message`.
    current: bool,
}

pub(super) fn read(home: &Path, id: &str) -> Option<SessionContext> {
    if id.is_empty() {
        return None;
    }
    let mut databases = db_paths(home);
    let (own, conn, last) = databases.iter().enumerate().find_map(|(i, db)| {
        let conn = open_ro(db)?;
        let last = last_reply(&conn, id)?;
        Some((i, conn, last))
    })?;
    // The model list beside the session goes first.
    databases[..=own].rotate_right(1);
    if last.compacted {
        return None; // nothing says how much the summary left
    }
    let (used, window) =
        normalize_context(last.used, window_size(home, &databases, &last.provider, &last.model)? as f64)?;
    let rates = Rates::of_model(&last.model);
    let parts = legacy_parts(&conn, id, &last, rates);
    let parts = parts.or_else(|| last.current.then(|| current_parts(&conn, id, &last, rates)).flatten());
    Some(SessionContext::split(used, window, parts))
}

fn has(conn: &Connection, table: &str, columns: &[&str]) -> bool {
    let known = table_columns(conn, table);
    columns.iter().all(|column| known.contains(*column))
}

fn token_columns() -> String {
    TOKEN_FIELDS.map(|field| format!("json_extract(data,'$.tokens.{field}')")).join(", ")
}

/// Input, output, reasoning, cache read and cache write.
fn tokens_at(row: &rusqlite::Row<'_>, at: usize) -> [f64; 5] {
    std::array::from_fn(|i| row_f64(row, at + i).unwrap_or(0.0).max(0.0))
}

/// The newest reply with a count, or the compaction that ended its window.
fn last_reply(conn: &Connection, id: &str) -> Option<Last> {
    let current = has(conn, "session_message", &["id", "session_id", "type", "seq", "data"]).then_some((
        true,
        "SELECT type = 'compaction', json_extract(data,'$.model.providerID'), json_extract(data,'$.model.id'), id, {tokens}
         FROM session_message WHERE session_id = ? AND type IN ('assistant','compaction') AND json_valid(data)
         ORDER BY seq DESC",
    ));
    let legacy = has(conn, "message", &["id", "session_id", "time_created", "data"]).then_some((
        false,
        "SELECT COALESCE(json_extract(data,'$.summary'), 0) = 1, json_extract(data,'$.providerID'), json_extract(data,'$.modelID'), id, {tokens}
         FROM message WHERE session_id = ? AND json_valid(data) AND json_extract(data,'$.role') = 'assistant'
         ORDER BY time_created DESC, id DESC",
    ));
    [current, legacy].into_iter().flatten().find_map(|(current, sql)| {
        let mut stmt = conn.prepare(&sql.replace("{tokens}", &token_columns())).ok()?;
        let rows = stmt.query_map([id], |r| {
            Ok(Last {
                compacted: row_f64(r, 0) == Some(1.0),
                provider: row_text(r, 1),
                model: row_text(r, 2),
                used: tokens_at(r, 4).iter().sum(),
                id: row_text(r, 3),
                current,
            })
        });
        rows.ok()?.flatten().find(|last| last.compacted || last.used > 0.0)
    })
}

/// A window's requests in the order they were sent.
struct Log {
    rates: &'static Rates,
    requests: Vec<Request>,
    /// When each was sent: milliseconds, or the place in the session.
    sent: Vec<i64>,
    /// What came after the last of them.
    open: Sizes,
    /// Tool results taken out later: when, their size, and the number of
    /// requests before they came.
    cleared: Vec<(i64, f64, usize)>,
}

impl Log {
    fn new(rates: &'static Rates) -> Self {
        Self { rates, requests: Vec::new(), sent: Vec::new(), open: Sizes::default(), cleared: Vec::new() }
    }

    fn add(&mut self, part: ContextPart, text: &str) {
        self.open.add(part, self.rates.text(text));
    }

    /// Text the user sent, or OpenCode in the user's place.
    fn note(&mut self, text: &str) {
        let note = text.trim_start().starts_with("<system-reminder>");
        self.add(if note { SystemPrompt } else { Conversation }, text);
    }

    fn request(&mut self, tokens: [f64; 5], sent: i64) {
        let [input, output, thinking, cache_read, cache_write] = tokens;
        self.requests.push(Request {
            used: input + cache_read + cache_write,
            added: std::mem::take(&mut self.open),
            output: Some(output + thinking),
            thinking: Some(thinking),
            ..Default::default()
        });
        self.sent.push(sent);
    }

    /// Text of a reply: of the request just made, or of an earlier one whose
    /// count belongs to another window.
    fn wrote(&mut self, tokens: f64, counted: bool) {
        match self.requests.last_mut().filter(|_| counted) {
            Some(request) => request.written += tokens,
            None => self.open.add(Conversation, tokens),
        }
    }

    /// The parts at the last request, plus its reply. Requests before `base`
    /// were sent under another prompt: only what they said is still there.
    fn parts(mut self, total: f64, base: usize, system_share: f64) -> Option<Sizes> {
        for (time, tokens, came) in std::mem::take(&mut self.cleared) {
            match self.sent.iter().position(|sent| *sent >= time) {
                Some(request) if request > came => self.requests[request].cleared += tokens,
                Some(_) => self.requests[came].added.add(ToolResults, -tokens), // never sent
                None => {}
            }
        }
        drop_unsent_thinking(&mut self.requests);
        let rate = measured_rate(&self.requests);
        let mut earlier = Sizes::default();
        for request in self.requests.drain(..base) {
            earlier.merge(&request.added);
            earlier.add(ToolResults, -request.cleared);
            earlier.add(Conversation, request.written);
        }
        self.requests.first_mut()?.added.merge(&earlier);
        let reply = total - self.requests.last()?.used;
        let mut sizes = replay_at(&self.requests, rate, system_share).filter(|_| reply >= 0.0)?;
        sizes.add(Conversation, reply);
        Some(sizes)
    }
}

fn is_attached_file(mime: &str) -> bool {
    mime == "text/plain" || mime == "application/x-directory"
}

/// A loaded skill is shown with the skills, not with other results.
fn result_part(tool: &str) -> ContextPart {
    if tool == "skill" { Skills } else { ToolResults }
}

// --------------------------------------------------------------- version 2

struct Row {
    id: String,
    kind: String,
    seq: i64,
    data: Value,
}

fn current_parts(conn: &Connection, session: &str, last: &Last, rates: &'static Rates) -> Option<Sizes> {
    let seq_of = |id: &str| -> Option<i64> {
        let sql = "SELECT seq FROM session_message WHERE id = ? AND session_id = ?";
        conn.query_row(sql, [id, session], |r| r.get(0)).ok()
    };
    let end = seq_of(&last.id)?;
    let start = conn
        .query_row(
            "SELECT seq FROM session_message WHERE session_id = ?1 AND type = 'compaction' AND seq < ?2 AND json_valid(data)
               AND COALESCE(json_extract(data,'$.status'), 'completed') = 'completed'
             ORDER BY seq DESC LIMIT 1",
            rusqlite::params![session, end],
            |r| r.get(0),
        )
        .unwrap_or(0);
    // Without the table (before version 2.6) every reply holds its content.
    let mut content = conn.prepare("SELECT data FROM session_part WHERE message_id = ? ORDER BY ordinal").ok();
    let mut rows = |from: i64, to: i64| -> Option<Vec<Row>> {
        let mut stmt = conn
            .prepare(
                "SELECT id, type, seq, data FROM session_message WHERE session_id = ?1 AND seq >= ?2 AND seq <= ?3 ORDER BY seq",
            )
            .ok()?;
        let found = stmt.query_map(rusqlite::params![session, from, to], |r| {
            let (id, kind) = (row_text(r, 0), row_text(r, 1));
            let text = row_text(r, 3);
            // Attached files are the text of a prompt, encoded.
            let data = if kind == "user" { serde_json::from_str(&text).ok() } else { parse(text.as_bytes()) };
            Ok(Row { id, kind, seq: r.get(2)?, data: data.unwrap_or(Value::Null) })
        });
        let mut found: Vec<Row> = found.ok()?.flatten().collect();
        for row in found.iter_mut().filter(|row| row.kind == "assistant") {
            let Some(stmt) = &mut content else { break };
            let blocks = stmt.query_map([&row.id], |r| Ok(row_text(r, 0))).ok()?;
            let mut blocks: Vec<Value> = blocks.flatten().filter_map(|text| parse(text.as_bytes())).collect();
            if !blocks.is_empty() {
                blocks.extend(list_of(&row.data, "content").iter().cloned());
                row.data["content"] = blocks.into();
            }
        }
        Some(found)
    };

    let instructions = instructions(conn, session, rates);
    let mut log = Log::new(rates);
    for row in rows(start, end)? {
        match row.kind.as_str() {
            "compaction" if row.seq == start => {
                if row.data.pointer("/native/messages").is_some_and(|messages| !messages.is_null()) {
                    log.open.add(Conversation, UNREADABLE);
                }
                log.add(Conversation, text_of(&row.data, "summary"));
                let metadata = row.data.get("metadata").unwrap_or(&Value::Null);
                match seq_of(text_of(metadata, "keepID")) {
                    Some(kept) => rows(kept, start - 1)?.iter().for_each(|row| log.kept(row)),
                    None => log.add(Conversation, text_of(metadata, "recent")),
                }
            }
            "system" => {
                let metadata = row.data.get("metadata").unwrap_or(&Value::Null);
                if text_of(metadata, "notice") != "instructions" {
                    log.add(SystemPrompt, text_of(&row.data, "text"));
                } else if instructions.as_ref().is_none_or(|(epoch, _)| row.seq >= *epoch) {
                    let source = list_of(metadata, "instructionSources").first().and_then(Value::as_str);
                    log.add(instruction_part(source.unwrap_or("")), text_of(&row.data, "text"));
                }
            }
            "assistant" => {
                let tokens = TOKEN_FIELDS.map(|field| {
                    let pointer = format!("/tokens/{}", field.replace('.', "/"));
                    row.data.pointer(&pointer).and_then(Value::as_f64).unwrap_or(0.0).max(0.0)
                });
                let counted = tokens.iter().sum::<f64>() > 0.0;
                if counted {
                    log.request(tokens, row.seq);
                }
                log.reply(&row.data, counted);
            }
            _ => log.prompt(&row.kind, &row.data),
        }
    }
    // The first request with the recorded instructions.
    let base = instructions.and_then(|(epoch, sizes)| {
        let base = log.sent.iter().position(|sent| *sent >= epoch)?;
        log.requests[base].added.merge(&sizes);
        Some(base)
    });
    let system_share = if base.is_some() { SYSTEM_SHARE_BESIDE_INSTRUCTIONS } else { SYSTEM_SHARE };
    log.parts(last.used, base.unwrap_or(0), system_share)
}

impl Log {
    /// A message that is not from the model.
    fn prompt(&mut self, kind: &str, data: &Value) {
        match kind {
            "user" => {
                for skill in list_of(data, "skills") {
                    self.add(Skills, text_of(skill, "text"));
                }
                self.note(text_of(data, "text"));
                for file in list_of(data, "files") {
                    let encoded = text_of(file, "data");
                    if is_attached_file(text_of(file, "mime")) {
                        self.add(Files, &String::from_utf8_lossy(&decoded(encoded)));
                    } else {
                        self.open.add(Conversation, IMAGE_TOKENS);
                    }
                }
            }
            "synthetic" => self.note(text_of(data, "text")),
            "skill" => self.add(Skills, text_of(data, "text")),
            "shell" if data.pointer("/metadata/background") != Some(&Value::Bool(true)) => {
                self.add(Conversation, text_of(data, "command"));
                self.add(ToolResults, data.pointer("/output/output").and_then(Value::as_str).unwrap_or(""));
            }
            _ => {}
        }
    }

    fn reply(&mut self, data: &Value, counted: bool) {
        let mut blocks = list_of(data, "content");
        // Of a failed reply only finished tool calls are sent again.
        if data.pointer("/error/type").and_then(Value::as_str).is_some_and(|kind| kind != "aborted") {
            blocks = &blocks[..blocks.iter().rposition(|b| text_of(b, "type") == "tool").map_or(0, |i| i + 1)];
        }
        for block in blocks {
            let Some(state) = block.get("state") else {
                self.wrote(self.rates.text(text_of(block, "text")), counted);
                continue;
            };
            self.wrote(state.get("input").map_or(0.0, |input| self.rates.json(input)), counted);
            let part = result_part(text_of(block, "name"));
            for content in list_of(state, "content") {
                let file = text_of(content, "type") == "file";
                self.open.add(part, if file { IMAGE_TOKENS } else { self.rates.block(content) });
            }
            self.add(part, state.pointer("/error/message").and_then(Value::as_str).unwrap_or(""));
        }
    }

    /// A message as a compaction copies it: no thinking, short results.
    fn kept(&mut self, row: &Row) {
        for text in ["text", "command"] {
            self.add(Conversation, text_of(&row.data, text));
        }
        for block in list_of(&row.data, "content").iter().filter(|b| text_of(b, "type") != "reasoning") {
            self.add(Conversation, text_of(block, "text"));
            let Some(state) = block.get("state") else { continue };
            self.open.add(Conversation, state.get("input").map_or(0.0, |input| self.rates.json(input)));
            let result: String = list_of(state, "content")
                .iter()
                .flat_map(|c| text_of(c, "text").chars())
                .take(KEPT_RESULT_CHARS)
                .collect();
            self.add(Conversation, &result);
        }
    }
}

/// OpenCode's own grouping of what it puts in front of the messages.
fn instruction_part(key: &str) -> ContextPart {
    match key {
        "core/codemode" | "core/codemode-agents" | "core/mcp-guidance" => Tools,
        "core/skill-guidance" => Skills,
        "core/instructions" | "core/cwd-instructions" => Files,
        _ => SystemPrompt,
    }
}

/// The instructions on record, and the message they have applied from.
fn instructions(conn: &Connection, session: &str, rates: &Rates) -> Option<(i64, Sizes)> {
    let sql = "SELECT epoch_start, initial_values FROM instruction_state WHERE session_id = ?";
    let (epoch, values) = conn.query_row(sql, [session], |r| Ok((r.get::<_, i64>(0)?, row_text(r, 1)))).ok()?;
    let mut blob = conn.prepare("SELECT value FROM instruction_blob WHERE hash = ?").ok()?;
    let mut sizes = Sizes::default();
    for (key, hash) in serde_json::from_str::<Value>(&values).ok()?.as_object()? {
        let value = blob.query_row([hash.as_str()?], |r| Ok(row_text(r, 0))).ok()?;
        sizes.add(instruction_part(key), rates.text(&value));
    }
    Some((epoch, sizes))
}

/// Standard base64.
fn decoded(text: &str) -> Vec<u8> {
    let (mut out, mut bits, mut count) = (Vec::with_capacity(text.len() / 4 * 3), 0u32, 0);
    for byte in text.bytes() {
        let digit = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = bits << 6 | u32::from(digit);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    out
}

// --------------------------------------------------------------- version 1

struct Message {
    id: String,
    user: bool,
    parent: String,
    summary: bool,
    finished: bool,
    error: String,
    tokens: [f64; 5],
    created: i64,
}

/// `None` when the last reply is not in the old tables.
fn legacy_parts(conn: &Connection, session: &str, last: &Last, rates: &'static Rates) -> Option<Sizes> {
    if !has(conn, "message", &["id", "session_id", "time_created", "data"])
        || !has(conn, "part", &["id", "message_id", "data"])
    {
        return None;
    }
    if last.current {
        let known = "SELECT 1 FROM message WHERE id = ? AND session_id = ?";
        conn.query_row(known, [&last.id, session], |_| Ok(())).ok()?;
    }
    let sql = format!(
        "SELECT id, json_extract(data,'$.role') = 'user', json_extract(data,'$.parentID'), json_type(data,'$.summary') = 'true',
                json_extract(data,'$.finish') IS NOT NULL, json_extract(data,'$.error.name'), time_created, {}
         FROM message WHERE session_id = ? AND json_valid(data) ORDER BY time_created, id",
        token_columns()
    );
    let mut stmt = conn.prepare(&sql).ok()?;
    let messages = stmt.query_map([session], |r| {
        let flag = |i| row_f64(r, i) == Some(1.0);
        Ok(Message {
            id: row_text(r, 0),
            user: flag(1),
            parent: row_text(r, 2),
            summary: flag(3),
            finished: flag(4),
            error: row_text(r, 5),
            created: row_f64(r, 6).unwrap_or(0.0) as i64,
            tokens: tokens_at(r, 7),
        })
    });
    let messages: Vec<Message> = messages.ok()?.flatten().collect();
    let place = |id: &str| messages.iter().position(|m| m.id == id);
    let end = place(&last.id)?;

    let mut stmt = conn.prepare("SELECT data FROM part WHERE message_id = ? ORDER BY id").ok()?;
    let mut parts = |message: &Message| -> Vec<Value> {
        let rows = stmt.query_map([&message.id], |r| Ok(row_text(r, 0)));
        rows.map(|rows| rows.flatten().filter_map(|text| parse(text.as_bytes())).collect()).unwrap_or_default()
    };
    let mut log = Log::new(rates);
    let mut from = 0;
    let summary = messages[..end].iter().rposition(|m| m.summary && m.finished && m.error.is_empty());
    if let Some(summary) = summary {
        from = summary + 1;
        log.message(&messages[summary], &parts(&messages[summary]), false);
        // The messages before it that were kept as they are.
        if let Some(request) = place(&messages[summary].parent) {
            let request_parts = parts(&messages[request]);
            let tail = request_parts.iter().map(|part| text_of(part, "tail_start_id")).find(|id| !id.is_empty());
            match tail.map(|id| messages.get(place(id)?..request)) {
                Some(Some(kept)) => kept.iter().for_each(|message| log.message(message, &parts(message), false)),
                Some(None) => log.open.add(Conversation, UNREADABLE),
                None => {}
            }
        }
    }
    for message in messages[from..=end].iter().filter(|m| !m.summary) {
        log.message(message, &parts(message), true);
    }
    log.parts(last.used, 0, SYSTEM_SHARE)
}

impl Log {
    /// `counted` is false for a message whose count belongs to another window.
    fn message(&mut self, message: &Message, parts: &[Value], counted: bool) {
        if message.user {
            let files = parts.iter().any(|p| text_of(p, "type") == "file" && is_attached_file(text_of(p, "mime")));
            for part in parts {
                match text_of(part, "type") {
                    "text" if part.get("ignored") == Some(&Value::Bool(true)) => {}
                    // OpenCode reads an attached file into a text of its own.
                    "text" if files && part.get("synthetic") == Some(&Value::Bool(true)) => {
                        self.add(Files, text_of(part, "text"));
                    }
                    "text" => self.note(text_of(part, "text")),
                    "file" if !is_attached_file(text_of(part, "mime")) => self.open.add(Conversation, IMAGE_TOKENS),
                    _ => {}
                }
            }
            return;
        }
        let counted = counted && message.tokens.iter().sum::<f64>() > 0.0;
        if counted {
            self.request(message.tokens, message.created);
        }
        // A failed reply is not sent again, an interrupted one is.
        if !matches!(message.error.as_str(), "" | "MessageAbortedError") {
            return;
        }
        for part in parts {
            match text_of(part, "type") {
                "text" | "reasoning" => self.wrote(self.rates.text(text_of(part, "text")), counted),
                "tool" => {
                    let Some(state) = part.get("state") else { continue };
                    self.wrote(state.get("input").map_or(0.0, |input| self.rates.json(input)), counted);
                    let result = self.rates.text(text_of(state, "output"))
                        + self.rates.text(text_of(state, "error"))
                        + IMAGE_TOKENS * list_of(state, "attachments").len() as f64;
                    match state.pointer("/time/compacted").and_then(Value::as_i64) {
                        Some(time) => {
                            self.open.add(ToolResults, result);
                            self.cleared.push((time, result, self.requests.len()));
                        }
                        None => self.open.add(result_part(text_of(part, "tool")), result),
                    }
                }
                _ => {}
            }
        }
    }
}

// ------------------------------------------------------------- window size

/// The user's configuration, the model list in the database, then the file that
/// had it before version 2.6.
fn window_size(home: &Path, databases: &[PathBuf], provider: &str, model: &str) -> Option<u64> {
    let dir = |variable: &str, default: &str| {
        env_nonempty(variable).map_or_else(|| home.join(default), std::path::PathBuf::from).join("opencode")
    };
    let limit = [provider, "models", model, "limit", "context"];
    let config = dir("XDG_CONFIG_HOME", ".config");
    // OpenCode reads both files, and what the .jsonc one states applies last.
    let configured = ["opencode.jsonc", "opencode.json"].iter().find_map(|file| {
        let text = plain_json(&std::fs::read(config.join(file)).ok()?);
        // Version 2 calls it `providers` and prefers that to the older name.
        ["providers", "provider"].iter().find_map(|key| json_number_at(&text, &[&[*key], &limit[..]].concat()))
    });
    configured.or_else(|| catalog::window(databases, provider, model)).or_else(|| {
        let models = std::fs::read(dir("XDG_CACHE_HOME", ".cache").join("models.json")).ok()?;
        json_number_at(&models, &limit)
    })
}

/// JSON without the comments and trailing commas a configuration may have.
fn plain_json(text: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(text.len());
    // Where the last comma is, while only comments and space followed it.
    let mut comma = None;
    let mut at = 0;
    while let Some(&byte) = text.get(at) {
        let rest = &text[at..];
        let length = if rest.starts_with(b"//") {
            rest.iter().position(|b| matches!(b, b'\n' | b'\r')).unwrap_or(rest.len())
        } else if rest.starts_with(b"/*") {
            rest[2..].windows(2).position(|end| end == b"*/").map_or(rest.len(), |end| end + 4)
        } else {
            0
        };
        if length > 0 {
            out.push(b' ');
            at += length;
            continue;
        }
        let mut end = 1;
        match byte {
            b'"' => {
                comma = None;
                while rest.get(end).is_some_and(|b| *b != b'"') {
                    end += if rest[end] == b'\\' { 2 } else { 1 };
                }
                end = rest.len().min(end + 1);
            }
            b',' => comma = Some(out.len()),
            b'}' | b']' => {
                if let Some(comma) = comma.take() {
                    out[comma] = b' ';
                }
            }
            _ if byte.is_ascii_whitespace() => {}
            _ => comma = None,
        }
        out.extend(&rest[..end]);
        at += end;
    }
    out
}

/// One number from a large JSON text, without building the rest of it.
fn json_number_at(text: &[u8], keys: &[&str]) -> Option<u64> {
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
    At(keys).deserialize(&mut serde_json::Deserializer::from_slice(text)).ok()?
}

#[cfg(test)]
mod tests {
    use rusqlite::params;
    use serde_json::json;

    use super::super::tests::{Home, assert_near, part, words};
    use super::*;

    /// A home with an `opencode.db`; `None` when the host points OpenCode's
    /// folders elsewhere.
    fn store(name: &str, tables: &str) -> Option<(Home, Connection)> {
        if ["OPENCODE_DB", "XDG_DATA_HOME", "XDG_CONFIG_HOME", "XDG_CACHE_HOME"]
            .iter()
            .any(|k| env_nonempty(k).is_some())
        {
            return None;
        }
        let home = Home::new(&format!("opencode-{name}"));
        home.write(
            ".cache/opencode/models.json",
            r#"{"p":{"models":{"m":{"id":"m","limit":{"context":128000}}}},"q":1}"#,
        );
        home.write(".local/share/opencode/keep", "");
        let conn = Connection::open(home.0.join(".local/share/opencode/opencode.db")).unwrap();
        conn.execute_batch(tables).unwrap();
        Some((home, conn))
    }

    const OLD: &str = "CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
        CREATE TABLE part (id TEXT, message_id TEXT, data TEXT);";
    const NEW: &str = "CREATE TABLE session_message (id TEXT, session_id TEXT, type TEXT, seq INTEGER, data TEXT);
        CREATE TABLE session_part (message_id TEXT, ordinal INTEGER, data TEXT);
        CREATE TABLE instruction_state (session_id TEXT, epoch_start INTEGER, initial_values TEXT);
        CREATE TABLE instruction_blob (hash TEXT, value TEXT);";

    /// The next message of version 1, sent at `time`.
    fn old(conn: &Connection, session: &str, time: i64, data: Value, parts: &[Value]) {
        let id = format!("{session}-{time:03}");
        conn.execute("INSERT INTO message VALUES (?, ?, ?, ?)", params![id, session, data.to_string(), time]).unwrap();
        for (i, part) in parts.iter().enumerate() {
            let row = params![format!("{id}-{i:02}"), id, part.to_string()];
            conn.execute("INSERT INTO part VALUES (?, ?, ?)", row).unwrap();
        }
    }

    /// The next message of version 2.
    fn new(conn: &Connection, session: &str, seq: i64, kind: &str, data: Value) {
        let row = params![format!("{session}-{seq:03}"), session, kind, seq, data.to_string()];
        conn.execute("INSERT INTO session_message VALUES (?, ?, ?, ?, ?)", row).unwrap();
    }

    fn tokens(sent: u64, output: u64, reasoning: u64) -> Value {
        json!({"input":sent - 1000,"output":output,"reasoning":reasoning,"cache":{"read":1000,"write":0}})
    }

    fn old_reply(sent: u64, output: u64) -> Value {
        json!({"role":"assistant","providerID":"p","modelID":"m","finish":"stop","tokens":tokens(sent, output, 0)})
    }

    fn text(tokens: usize) -> Value {
        json!({"type":"text","text":words(tokens)})
    }

    fn old_tool(name: &str, tokens: usize) -> Value {
        json!({"type":"tool","tool":name,"state":{"status":"completed","input":{},"output":words(tokens),"time":{"start":1}}})
    }

    fn new_reply(sent: u64, output: u64, content: Value) -> Value {
        json!({"model":{"providerID":"p","id":"m"},"tokens":tokens(sent, output, 0),"content":content})
    }

    fn new_tool(name: &str, tokens: usize) -> Value {
        json!({"type":"tool","name":name,"state":{"status":"completed","input":{},"content":[text(tokens)]}})
    }

    #[test]
    fn the_total_comes_from_the_last_reply_and_the_models_limit() {
        let Some((home, conn)) = store(
            "total",
            r#"CREATE TABLE message (id TEXT, session_id TEXT, data TEXT, time_created INTEGER);
               INSERT INTO message VALUES ('m1','s1','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":900,"output":50,"reasoning":20,"cache":{"read":3000,"write":30}}}',1);
               INSERT INTO message VALUES ('m2','s1','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":0,"output":0}}',2);
               INSERT INTO message VALUES ('m1','s2','{"role":"assistant","providerID":"p","modelID":"gone","tokens":{"input":900}}',1);
               INSERT INTO message VALUES ('m1','s3','{"role":"assistant","providerID":"p","modelID":"m","tokens":{"input":900}}',1);
               INSERT INTO message VALUES ('m2','s3','{"role":"assistant","summary":true,"providerID":"p","modelID":"m","tokens":{"input":900}}',2);"#,
        ) else {
            return;
        };
        drop(conn);
        // No table with the content: the total only.
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!((context.used, context.window, context.parts.len()), (4000, 128_000, 0));
        assert_eq!(home.read("opencode", "s2"), None, "no window on record");
        assert_eq!(home.read("opencode", "s3"), None, "compacted");
    }

    #[test]
    fn comments_and_trailing_commas_leave_plain_json() {
        let plain = |text: &str| {
            let plain = String::from_utf8(plain_json(text.as_bytes())).unwrap();
            serde_json::from_str::<Value>(&plain).ok()
        };
        let text = r#"// first
            {/* a, "b": */ "url": "https://x//y", // "url": 1,
             "quote": "\"//, /* ]", "slash": "\\", /* { */ "数据": ["/*", 1, /**/ 2 , // last
             ], "deep": {"a": {"b": 1,},}/***/,
            } // end"#;
        let expected =
            json!({"url":"https://x//y","quote":"\"//, /* ]","slash":"\\","数据":["/*",1,2],"deep":{"a":{"b":1}}});
        assert_eq!(plain(text), Some(expected.clone()));
        assert_eq!(plain(&expected.to_string()), Some(expected));
        assert_eq!(plain("{\"a\":1,//\r\"b\":2}"), Some(json!({"a":1,"b":2})));
        for broken in ["", "{\"a\":1,,}", "{\"a\":1/**/2}", "{\"a", "{\"a\\", "{\"a\":1 /* }", "{\"a\":1 / }", "/"] {
            assert_eq!(plain(broken), None, "{broken}");
        }
    }

    #[test]
    fn the_window_comes_from_either_configuration_file() {
        let Some((home, _conn)) = store("configuration", OLD) else { return };
        let window = |json: Option<&str>, jsonc: Option<&str>| {
            for (file, text) in [("opencode.json", json), ("opencode.jsonc", jsonc)] {
                let file = format!(".config/opencode/{file}");
                match text {
                    Some(text) => home.write(&file, text),
                    None => drop(std::fs::remove_file(home.0.join(&file))),
                }
            }
            window_size(&home.0, &[], "p", "m")
        };
        let set = |key: &str, tokens: u64| {
            format!(
                r#"{{ // mine
                    "{key}": {{"p": {{"options": {{"baseURL": "https://x//y"}}, "models": {{"m": {{"limit": {{"context": {tokens}, /* k */}},}}}}}}}},
                }}"#
            )
        };
        let (old, new) = (set("provider", 1000), set("provider", 2000));
        assert_eq!(window(None, None), Some(128_000), "the model list");
        assert_eq!(window(Some(&old), None), Some(1000), "comments are fine in either");
        assert_eq!(window(None, Some(&new)), Some(2000));
        assert_eq!(window(Some(&old), Some(&new)), Some(2000), "the .jsonc one applies last");
        assert_eq!(window(Some(&old), Some(r#"{"$schema": "https://x"}"#)), Some(1000), "it does not say");
        let output_only = r#"{"provider":{"p":{"models":{"m":{"limit":{"output":9}}}}}}"#;
        assert_eq!(window(Some(&old), Some(output_only)), Some(1000));

        // The name since version 2.
        let providers = set("providers", 3000);
        assert_eq!(window(None, Some(&providers)), Some(3000));
        let both = r#"{"provider":{"p":{"models":{"m":{"limit":{"context":1}}}}},"providers":{"p":{"models":{"m":{"limit":{"context":2}}}}}}"#;
        assert_eq!(window(Some(both), None), Some(2));

        // A damaged file says nothing.
        let cut = &new[..new.len() - 60];
        assert_eq!(window(None, Some(cut)), Some(128_000));
        assert_eq!(window(Some(&old), Some(cut)), Some(1000));
        assert_eq!(window(Some("[]"), Some("")), Some(128_000));
    }

    #[test]
    fn the_window_comes_from_the_database_before_the_file() {
        use super::catalog::tests::{list, put};
        let Some((home, conn)) = store("catalog", OLD) else { return };
        let window = |id: &str| read(&home.0, id).map(|context| context.window);
        old(&conn, "s1", 1, old_reply(12_000, 100), &[]);
        assert_eq!(window("s1"), Some(128_000), "no model list in the database");
        put(&conn, "v9", Some("a"), &list(&[("m", 200_000)]), 1);
        assert_eq!(window("s1"), Some(200_000), "the file has another number");
        put(&conn, "v9", Some("b"), &list(&[("new", 300_000)]), 2);
        assert_eq!(window("s1"), Some(128_000), "only the file has the model");

        // Each session goes by the list in its own database, then the others'.
        let beta = Connection::open(home.0.join(".local/share/opencode/opencode-beta.db")).unwrap();
        beta.execute_batch(OLD).unwrap();
        put(&beta, "v9", Some("c"), &list(&[("m", 400_000)]), 1);
        old(&beta, "s2", 1, old_reply(12_000, 100), &[]);
        assert_eq!((window("s1"), window("s2")), (Some(400_000), Some(400_000)));
        put(&conn, "v9", Some("d"), &list(&[("m", 500_000)]), 3);
        assert_eq!((window("s1"), window("s2")), (Some(500_000), Some(400_000)));

        home.write(
            ".config/opencode/opencode.json",
            r#"{"provider":{"p":{"models":{"m":{"limit":{"context":64000}}}}}}"#,
        );
        assert_eq!((window("s1"), window("s2")), (Some(64_000), Some(64_000)), "the user's own number");
    }

    #[test]
    fn a_version_1_session_is_split() {
        let Some((home, conn)) = store("old", OLD) else { return };
        let file = json!({"type":"file","mime":"text/plain","url":"file:///srv/a"});
        let read = json!({"type":"text","synthetic":true,"text":words(700)});
        let ignored = json!({"type":"text","ignored":true,"text":words(5000)});
        old(&conn, "s1", 1, json!({"role":"user"}), &[text(300), file, read, ignored]);
        old(&conn, "s1", 2, old_reply(12_000, 100), &[text(60), old_tool("bash", 4000), old_tool("skill", 900)]);
        // A request that failed is not sent again, an interrupted one is.
        let failed = json!({"role":"assistant","error":{"name":"APIError"},"tokens":{"input":0}});
        old(&conn, "s1", 3, failed, &[text(8000)]);
        let interrupted = json!({"role":"assistant","error":{"name":"MessageAbortedError"},"tokens":{"input":0}});
        old(&conn, "s1", 4, interrupted, &[text(200)]);
        old(&conn, "s1", 5, old_reply(17_200, 300), &[text(200), old_tool("bash", 9000)]);
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!((context.used, context.window), (17_500, 128_000));
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 11_000, 0.02);
        assert_near(part(&context, Files), 700, 0.03);
        assert_near(part(&context, Skills), 900, 0.03);
        assert_near(part(&context, ToolResults), 4000, 0.03);
        // Prompt, first reply, interrupted reply, and the last one.
        assert_near(part(&context, Conversation), 900, 0.03);

        // Text that cannot fit the recorded total: the total only.
        old(&conn, "s2", 1, json!({"role":"user"}), &[text(9000)]);
        old(&conn, "s2", 2, old_reply(2000, 5), &[]);
        let odd = home.read("opencode", "s2").unwrap();
        assert_eq!((odd.used, odd.parts.len(), odd.estimated), (2005, 0, false));
    }

    #[test]
    fn a_version_1_compaction_keeps_the_messages_it_names() {
        let Some((home, conn)) = store("old-compaction", OLD) else { return };
        for (session, tail) in [("s1", "s1-003"), ("lost", "gone")] {
            old(&conn, session, 1, json!({"role":"user"}), &[text(300)]);
            old(&conn, session, 2, old_reply(11_300, 100), &[old_tool("bash", 60_000)]);
            old(&conn, session, 3, old_reply(71_400, 100), &[old_tool("bash", 2000)]);
            let compaction = json!({"type":"compaction","auto":true,"tail_start_id":tail});
            old(&conn, session, 4, json!({"role":"user"}), &[compaction]);
            let summary = json!({"role":"assistant","summary":true,"finish":"stop","parentID":format!("{session}-004"),
                "providerID":"p","modelID":"m","tokens":tokens(72_000, 800, 0)});
            old(&conn, session, 5, summary, &[text(800)]);
            old(&conn, session, 6, json!({"role":"user"}), &[text(50)]);
            old(&conn, session, 7, old_reply(13_850, 100), &[]);
        }
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!(context.used, 13_950);
        assert_near(part(&context, ToolResults), 2000, 0.03);
        assert_near(part(&context, Conversation), 950, 0.03);
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 11_000, 0.02);
        // What it kept cannot be found.
        assert_eq!(home.read("opencode", "lost").unwrap().parts, []);
    }

    #[test]
    fn a_cleared_tool_result_leaves_the_window() {
        let Some((home, conn)) = store("cleared", OLD) else { return };
        let mut cleared = old_tool("read", 30_000);
        cleared["state"]["time"]["compacted"] = json!(35);
        old(&conn, "s1", 10, json!({"role":"user"}), &[text(300)]);
        old(&conn, "s1", 20, old_reply(11_300, 100), &[cleared]);
        old(&conn, "s1", 30, old_reply(41_400, 100), &[old_tool("bash", 5000)]);
        old(&conn, "s1", 40, old_reply(16_500, 100), &[]);
        let context = home.read("opencode", "s1").unwrap();
        assert_near(part(&context, ToolResults), 5000, 0.03);
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 11_000, 0.02);
        assert_near(part(&context, Conversation), 600, 0.05);

        // Cleared before it was ever sent.
        let mut early = old_tool("read", 30_000);
        early["state"]["time"]["compacted"] = json!(25);
        old(&conn, "s2", 10, json!({"role":"user"}), &[text(300)]);
        old(&conn, "s2", 20, old_reply(11_300, 100), &[early, old_tool("bash", 4000)]);
        old(&conn, "s2", 30, old_reply(15_400, 100), &[]);
        assert_near(part(&home.read("opencode", "s2").unwrap(), ToolResults), 4000, 0.03);
    }

    /// Skills, instruction files, tool catalog and environment, sent since
    /// message `epoch`.
    fn instruct(conn: &Connection, session: &str, epoch: i64) {
        let mut hashes = json!({});
        for (key, tokens) in
            [("core/skill-guidance", 2000), ("core/instructions", 800), ("core/codemode", 2500), ("core/date", 50)]
        {
            hashes[key] = json!(key);
            let value = json!(words(tokens)).to_string();
            conn.execute("INSERT INTO instruction_blob VALUES (?, ?)", params![key, value]).unwrap();
        }
        let row = params![session, epoch, hashes.to_string()];
        conn.execute("INSERT INTO instruction_state VALUES (?, ?, ?)", row).unwrap();
    }

    #[test]
    fn a_version_2_session_is_split_with_its_instructions() {
        let Some((home, conn)) = store("new", NEW) else { return };
        instruct(&conn, "s1", 1);
        let file = json!({"mime":"text/plain","data":"YWxwaGEg".repeat(400)});
        let skill = json!({"name":"review","text":words(300)});
        new(&conn, "s1", 2, "user", json!({"text":words(200),"files":[file],"skills":[skill]}));
        // Content in a table of its own, as newer versions store it.
        new(&conn, "s1", 3, "assistant", new_reply(11_250, 100, json!([])));
        for (i, block) in [text(60), new_tool("shell", 3000), new_tool("skill", 700)].iter().enumerate() {
            let row = params!["s1-003", i as i64, block.to_string()];
            conn.execute("INSERT INTO session_part VALUES (?, ?, ?)", row).unwrap();
        }
        let notice = json!({"notice":"instructions","instructionSources":["core/skill-guidance"]});
        new(&conn, "s1", 4, "system", json!({"text":words(100),"metadata":notice}));
        new(&conn, "s1", 5, "synthetic", json!({"text":words(50)}));
        new(&conn, "s1", 6, "shell", json!({"command":"ls","output":{"output":words(400)}}));
        new(&conn, "s1", 7, "assistant", new_reply(15_600, 200, json!([text(180), new_tool("shell", 9000)])));
        new(&conn, "s1", 8, "idle", json!({}));
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!((context.used, context.window), (15_800, 128_000));
        assert_near(part(&context, Skills), 2000 + 300 + 700 + 100, 0.03);
        assert_near(part(&context, Files), 800 + 400, 0.03);
        assert_near(part(&context, ToolResults), 3400, 0.03);
        assert_near(part(&context, Conversation), 200 + 100 + 50 + 200, 0.05);
        // 5 000 are not on record: the built-in prompt and the definitions.
        assert_near(part(&context, SystemPrompt), 50 + 2000, 0.05);
        assert_near(part(&context, Tools), 2500 + 3000, 0.05);
    }

    #[test]
    fn a_version_2_compaction_starts_a_window() {
        let Some((home, conn)) = store("new-compaction", NEW) else { return };
        for session in ["recent", "kept", "native"] {
            new(&conn, session, 1, "user", json!({"text":words(300)}));
            new(&conn, session, 2, "assistant", new_reply(11_300, 100, json!([new_tool("shell", 60_000)])));
            new(&conn, session, 3, "assistant", new_reply(71_400, 100, json!([text(100), new_tool("shell", 5000)])));
            let data = match session {
                "recent" => json!({"status":"completed","summary":words(800),"metadata":{"recent":words(400)}}),
                "kept" => json!({"status":"completed","summary":words(800),"metadata":{"keepID":"kept-003"}}),
                _ => json!({"status":"completed","summary":"","native":{"messages":[{}]}}),
            };
            new(&conn, session, 4, "compaction", data);
            new(&conn, session, 5, "compaction", json!({"status":"failed"}));
            new(&conn, session, 6, "user", json!({"text":words(50)}));
            new(&conn, session, 7, "assistant", new_reply(12_250, 100, json!([])));
        }
        let context = home.read("opencode", "recent").unwrap();
        assert_near(part(&context, Conversation), 1350, 0.03);
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 11_000, 0.02);
        assert_eq!(part(&context, ToolResults), 0);
        // The copy holds 1 250 characters of the result, about 210 words.
        let context = home.read("opencode", "kept").unwrap();
        assert_near(part(&context, Conversation), 800 + 100 + 210 + 50 + 100, 0.03);
        assert_eq!(home.read("opencode", "native").unwrap().parts, [], "in a form only the provider reads");
    }

    #[test]
    fn a_session_taken_over_by_version_2() {
        let Some((home, conn)) = store("taken-over", &format!("{OLD}{NEW}")) else { return };
        // The old tables have the cleared result, the new one a placeholder.
        let mut cleared = old_tool("read", 30_000);
        cleared["state"]["time"]["compacted"] = json!(4);
        for (time, data, parts) in [
            (1, json!({"role":"user"}), vec![text(300)]),
            (2, old_reply(11_300, 100), vec![cleared]),
            (3, old_reply(41_400, 100), vec![old_tool("bash", 5000)]),
            (5, old_reply(16_500, 100), vec![old_tool("bash", 1000)]),
        ] {
            old(&conn, "s1", time, data, &parts);
        }
        let placeholder =
            json!({"type":"tool","name":"read","state":{"input":{},"content":[{"type":"text","text":"[cleared]"}]}});
        new(&conn, "s1", 1, "user", json!({"text":words(300)}));
        new(&conn, "s1", 2, "assistant", new_reply(11_300, 100, json!([placeholder])));
        new(&conn, "s1", 3, "assistant", new_reply(41_400, 100, json!([new_tool("bash", 5000)])));
        new(&conn, "s1", 5, "assistant", new_reply(16_500, 100, json!([new_tool("bash", 1000)])));
        let context = home.read("opencode", "s1").unwrap();
        assert_near(part(&context, ToolResults), 5000, 0.03);
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 11_000, 0.02);

        // It goes on in version 2, with another prompt and other tools.
        instruct(&conn, "s1", 6);
        new(&conn, "s1", 7, "user", json!({"text":words(150)}));
        new(&conn, "s1", 8, "assistant", new_reply(16_750, 100, json!([])));
        let context = home.read("opencode", "s1").unwrap();
        assert_eq!(context.used, 16_850);
        assert_near(part(&context, ToolResults), 6000, 0.03);
        assert_near(part(&context, Skills), 2000, 0.03);
        assert_near(part(&context, Files), 800, 0.03);
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 7500, 0.05);
    }

    #[test]
    fn forks_and_subagents_have_a_window_of_their_own() {
        let Some((home, conn)) = store("family", NEW) else { return };
        for (session, results) in [("main", 4000), ("fork", 4000), ("kid", 500)] {
            new(&conn, session, 1, "user", json!({"text":words(300)}));
            new(&conn, session, 2, "assistant", new_reply(11_300, 100, json!([new_tool("shell", results)])));
        }
        // The fork copied the messages, then went its own way.
        new(&conn, "main", 3, "assistant", new_reply(15_400, 100, json!([new_tool("subagent", 700)])));
        new(&conn, "main", 4, "assistant", new_reply(16_200, 100, json!([])));
        new(&conn, "fork", 3, "assistant", new_reply(15_400, 100, json!([])));
        new(&conn, "kid", 3, "assistant", new_reply(11_900, 50, json!([])));
        let results = |session: &str| part(&home.read("opencode", session).unwrap(), ToolResults);
        assert_near(results("main"), 4700, 0.03);
        assert_near(results("fork"), 4000, 0.03);
        assert_near(results("kid"), 500, 0.03);
        assert_eq!(home.read("opencode", "kid").unwrap().used, 11_950);
    }

    #[test]
    fn base64_is_decoded() {
        assert_eq!(decoded("YWxwaGE="), b"alpha");
        assert_eq!(decoded("5pWw5o2u"), "数据".as_bytes());
        assert_eq!(decoded(""), b"");
    }
}
