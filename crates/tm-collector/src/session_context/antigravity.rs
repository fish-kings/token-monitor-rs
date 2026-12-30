//! Antigravity: the conversation database has a record per request in
//! `gen_metadata`, and with it the size of every category as Antigravity counts
//! it itself.
//!
//! The field names come from the message definitions inside the program:
//!
//! ```text
//! CortexStepGeneratorMetadata
//!   2 step_indices: the steps the reply became
//!   1 chat_model . 9 chat_start_metadata . 10 context_window_metadata
//!       1 estimated_tokens_used   4 max_context_tokens
//!       3 token_breakdown
//!           2 total_tokens
//!           1 groups (repeated)
//!               1 name   2 type   4 num_tokens
//!               5 children (repeated)   1 name   3 num_tokens
//! ```
//!
//! The groups add up to `total_tokens` and `estimated_tokens_used`, a group's
//! children to the group, and from one request to the next the total grows by
//! the messages in between. It is Antigravity's own estimate: the model counted
//! about 30 % fewer input tokens (`chat_model.4.2`) for the same requests. It is
//! still the number to show, being the one `max_context_tokens` is held against.
//!
//! The breakdown was seen in the newest record of a conversation only; the ones
//! before it keep the total.

use super::*;
use crate::session_metadata::antigravity::{
    Field, MAX_RECORD_BYTES, conversation_db, int, msg, proto_fields, repeated, repeated_ints, text,
};
use crate::session_metadata::common::open_ro;

/// How many records without a count to pass over: replies that were not
/// requested from a model, requests that failed early.
const MAX_RECORDS: i64 = 50;
/// `CortexStepType`: a compaction, whose summary replaces the steps before it.
const CHECKPOINT: i64 = 23;

/// What the last request says about the window.
struct Reading {
    used: u64,
    window: u64,
    parts: Option<Sizes>,
}

/// The session list's reading (the status line's or T3 Code's) goes first where
/// there is one, so both show the same.
pub(super) fn read(env: &DetailEnv<'_>, id: &str) -> Option<SessionContext> {
    let listed = read_recorded(env, "antigravity", id);
    let Some(last) = last_request(env, id) else { return listed };
    let (used, window) = listed.map_or((last.used, last.window), |listed| (listed.used, listed.window));
    // The two count differently, but not by this much for the same content.
    let factor = used as f64 / last.used as f64;
    let parts = last.parts.filter(|_| (0.3..=3.0).contains(&factor));
    let context = SessionContext::split(used, window, parts);
    Some(SessionContext { estimated: context.estimated && used != last.used, ..context })
}

/// The newest request with a count; `None` when it is not what is in the window
/// now, or cannot be told.
fn last_request(env: &DetailEnv<'_>, id: &str) -> Option<Reading> {
    let conn = open_ro(&conversation_db(env.home, &env.roots.t3_home, id, env.antigravity_roots)?)?;
    let mut records = conn
        .prepare("SELECT CASE WHEN length(data) <= ? THEN data END FROM gen_metadata ORDER BY idx DESC LIMIT ?")
        .ok()?;
    let mut rows = records.query([MAX_RECORD_BYTES, MAX_RECORDS]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let data: Vec<u8> = row.get(0).ok()?;
        let record = proto_fields(Some(&data));
        if record.is_empty() {
            return None;
        }
        let count = msg(&msg(&msg(&record, 1), 9), 10);
        let Some(used) = int(&count, 1).filter(|used| *used > 0) else { continue };
        let window = int(&count, 4).filter(|window| *window > 0)?;
        let breakdown = match count.get(&3) {
            Some(Field::Bytes(bytes)) => Breakdown::of(bytes),
            _ => Breakdown::default(),
        };
        // The steps of the reply come after the ones that were sent.
        let replied = repeated_ints(&data, 2).into_iter().min();
        let sent = breakdown.last_step.max(replied.map(|first| first as i64 - 1));
        if compacted_after(&conn, sent.unwrap_or(-1))? {
            return None;
        }
        let parts = Some(breakdown.sizes).filter(|sizes| sizes.sum() == used as f64);
        return Some(Reading { used, window, parts });
    }
    None
}

/// Whether a compaction followed step `sent`; `None` when that cannot be told.
fn compacted_after(conn: &rusqlite::Connection, sent: i64) -> Option<bool> {
    let mut steps = conn
        .prepare(
            "SELECT CASE WHEN length(step_payload) <= ? THEN step_payload END
             FROM steps WHERE step_type = ? AND idx > ?",
        )
        .ok()?;
    let mut rows = steps.query([MAX_RECORD_BYTES, CHECKPOINT, sent]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let payload: Option<Vec<u8>> = row.get(0).ok()?;
        // `checkpoint.intent_only`: notes what the user wants, replaces nothing.
        if int(&msg(&proto_fields(payload.as_deref()), 30), 9) != Some(1) {
            return Some(true);
        }
    }
    Some(false)
}

#[derive(Default)]
struct Breakdown {
    sizes: Sizes,
    /// The last step among the messages sent.
    last_step: Option<i64>,
}

impl Breakdown {
    fn of(bytes: &[u8]) -> Self {
        let mut all = Self::default();
        for group in repeated(bytes, 1) {
            let fields = proto_fields(Some(group));
            let tokens = int(&fields, 4).unwrap_or(0) as f64;
            // `TokenType`
            let part = match int(&fields, 2) {
                // Tools, MCP tools, subagents, plugins on offer.
                Some(2 | 4 | 6 | 9) => Tools,
                // Rules: GEMINI.md, AGENTS.md and the like.
                Some(3) => Files,
                // Skills, and the other procedures to call by name: workflows, flows.
                Some(5 | 8 | 10) => Skills,
                Some(7) => {
                    all.add_messages(group, tokens);
                    continue;
                }
                // The system prompt, and what a later version may add to it.
                _ => SystemPrompt,
            };
            all.sizes.add(part, tokens);
        }
        all
    }

    /// The chat messages, each named after its step: `3: GENERIC`.
    fn add_messages(&mut self, group: &[u8], tokens: f64) {
        let mut messages = Sizes::default();
        for child in repeated(group, 5) {
            let child = proto_fields(Some(child));
            let name = text(&child, 1);
            let step = name.split_once(": ").and_then(|(index, kind)| Some((index.parse::<i64>().ok()?, kind)));
            self.last_step = self.last_step.max(step.map(|(index, _)| index));
            messages.add(step.map_or(Conversation, |(_, kind)| step_part(kind)), int(&child, 3).unwrap_or(0) as f64);
        }
        let rest = tokens - messages.sum();
        if rest < 0.0 {
            messages = Sizes::of(Conversation, tokens);
        }
        messages.add(Conversation, rest.max(0.0));
        self.sizes.merge(&messages);
    }
}

/// By the name of a step's type (`CortexStepType`). Most types are a tool's
/// call and result, `GENERIC` for the newer tools.
fn step_part(kind: &str) -> ContextPart {
    match kind {
        "USER_INPUT" | "PLANNER_RESPONSE" | "CHECKPOINT" | "CONVERSATION_HISTORY" => Conversation,
        "SYSTEM_MESSAGE" | "EPHEMERAL_MESSAGE" | "ERROR_MESSAGE" => SystemPrompt,
        "DIRECTORY_RULES" | "KNOWLEDGE_ARTIFACTS" | "KI_INSERTION" | "RETRIEVE_MEMORY" => Files,
        _ => ToolResults,
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use super::super::tests::{Home, part};
    use super::*;
    use crate::session_metadata::antigravity::tests::{field_bytes, field_int};

    const ID: &str = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";

    fn message(write: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
        let mut out = Vec::new();
        write(&mut out);
        out
    }

    fn group(kind: u64, tokens: u64, children: &[(&str, u64)]) -> Vec<u8> {
        message(|out| {
            field_bytes(1, b"Some name", out);
            field_int(2, kind, out);
            field_int(4, tokens, out);
            for (name, tokens) in children {
                let child = message(|out| {
                    field_bytes(1, name.as_bytes(), out);
                    field_int(3, *tokens, out);
                });
                field_bytes(5, &child, out);
            }
        })
    }

    /// A `gen_metadata` record; no groups: without a breakdown.
    fn request(used: u64, window: u64, replied: &[u8], groups: &[Vec<u8>]) -> Vec<u8> {
        let count = message(|out| {
            field_int(1, used, out);
            if !groups.is_empty() {
                let breakdown = message(|out| {
                    groups.iter().for_each(|group| field_bytes(1, group, out));
                    field_int(2, used, out);
                });
                field_bytes(3, &breakdown, out);
            }
            if window > 0 {
                field_int(4, window, out);
            }
        });
        let start = message(|out| field_bytes(10, &count, out));
        let model = message(|out| field_bytes(9, &start, out));
        message(|out| {
            if !replied.is_empty() {
                field_bytes(2, replied, out);
            }
            field_bytes(1, &model, out);
        })
    }

    /// The fixed groups are 1 000 tokens, with every known type.
    fn groups(messages: &[(&str, u64)]) -> Vec<Vec<u8>> {
        let chat = messages.iter().map(|m| m.1).sum();
        let mut groups: Vec<Vec<u8>> =
            [(1, 300), (2, 250), (3, 40), (4, 100), (5, 80), (6, 60), (8, 30), (9, 70), (10, 20), (11, 50)]
                .map(|(kind, tokens)| group(kind, tokens, &[("whole", tokens)]))
                .to_vec();
        groups.push(group(7, chat, messages));
        groups
    }

    fn last() -> Vec<u8> {
        let messages = [
            ("0: USER_INPUT", 157),
            ("2: PLANNER_RESPONSE", 110),
            ("3: GENERIC", 583),
            ("4: RUN_COMMAND", 100),
            ("5: DIRECTORY_RULES", 30),
            ("6: SYSTEM_MESSAGE", 15),
            ("no step", 5),
        ];
        request(2_000, 512_000, &[7, 8], &groups(&messages))
    }

    fn checkpoint(intent_only: bool) -> Vec<u8> {
        let checkpoint = message(|out| field_int(9, intent_only.into(), out));
        message(|out| field_bytes(30, &checkpoint, out))
    }

    fn store(home: &Home, requests: &[Vec<u8>], checkpoints: &[(i64, Vec<u8>)]) -> Connection {
        let dir = home.0.join(".gemini/antigravity/conversations");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join(format!("{ID}.db"))).unwrap();
        conn.execute_batch(
            "CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
             CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, step_payload BLOB);",
        )
        .unwrap();
        for (idx, data) in requests.iter().enumerate() {
            conn.execute("INSERT INTO gen_metadata VALUES (?, ?)", rusqlite::params![idx as i64, data]).unwrap();
        }
        for (idx, payload) in checkpoints {
            conn.execute("INSERT INTO steps VALUES (?, 23, ?)", rusqlite::params![idx, payload]).unwrap();
        }
        conn
    }

    fn read_of(name: &str, requests: &[Vec<u8>], checkpoints: &[(i64, Vec<u8>)]) -> Option<SessionContext> {
        let home = Home::new(&format!("antigravity-{name}"));
        store(&home, requests, checkpoints);
        home.read("antigravity", ID)
    }

    /// The status line's reading, which the session list shows.
    fn list_reading(home: &Home, used: u64, window: u64) {
        let dir = home.0.join(".gemini/antigravity-cli");
        std::fs::create_dir_all(&dir).unwrap();
        let conn = Connection::open(dir.join("token-monitor-context.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS context_readings (session_id TEXT PRIMARY KEY, used INTEGER, capacity INTEGER, observed_at INTEGER)",
        )
        .unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        conn.execute(
            "INSERT OR REPLACE INTO context_readings VALUES (?, ?, ?, ?)",
            rusqlite::params![ID, used as i64, window as i64, now],
        )
        .unwrap();
    }

    #[test]
    fn the_last_requests_own_categories() {
        let older = request(900, 256_000, &[2], &[group(1, 900, &[])]);
        let context = read_of("last", &[older, last()], &[]).unwrap();
        assert_eq!((context.used, context.window, context.estimated), (2_000, 512_000, false));
        assert_eq!(
            context.parts,
            [
                (SystemPrompt, 300 + 50 + 15),
                (Tools, 250 + 100 + 60 + 70),
                (Skills, 80 + 30 + 20),
                (Files, 40 + 30),
                (ToolResults, 583 + 100),
                (Conversation, 157 + 110 + 5),
            ]
        );
    }

    #[test]
    fn messages_that_do_not_add_up_to_their_group() {
        let chat = |tokens| {
            let messages = [("0: USER_INPUT", 100), ("1: GENERIC", 300)];
            let used = 200 + tokens;
            let context = read_of(
                "messages",
                &[request(used, 512_000, &[2], &[group(1, 200, &[]), group(7, tokens, &messages)])],
                &[],
            );
            context.unwrap().parts
        };
        assert_eq!(chat(450), [(SystemPrompt, 200), (ToolResults, 300), (Conversation, 150)]);
        assert_eq!(chat(350), [(SystemPrompt, 200), (Conversation, 350)]);
    }

    #[test]
    fn without_a_matching_breakdown_only_the_total() {
        let context = read_of("total", &[last(), request(2_500, 512_000, &[9], &[])], &[]).unwrap();
        assert_eq!((context.used, context.window, context.parts.len()), (2_500, 512_000, 0));
        let context = read_of("other-sum", &[request(2_500, 512_000, &[9], &[group(1, 900, &[])])], &[]).unwrap();
        assert_eq!((context.used, context.estimated, context.parts.len()), (2_500, false, 0));
    }

    #[test]
    fn records_without_a_reading_give_what_the_list_has() {
        let no_count = message(|out| field_bytes(7, b"\x08\x01", out));
        assert_eq!(read_of("empty", &[], &[]), None);
        assert_eq!(read_of("old", std::slice::from_ref(&no_count), &[]), None);
        assert_eq!(read_of("no-window", &[last(), request(2_500, 0, &[9], &[])], &[]), None);
        assert_eq!(read_of("damaged", &[last(), last()[..40].to_vec()], &[]), None);
        assert_eq!(read_of("oversized", &[last(), vec![0; MAX_RECORD_BYTES as usize + 1]], &[]), None);
        // One that was not a request is passed over.
        assert_eq!(read_of("injected", &[last(), no_count], &[]).unwrap().used, 2_000);

        let home = Home::new("antigravity-listed");
        store(&home, &[], &[]);
        list_reading(&home, 31_457, 1_048_576);
        let context = home.read("antigravity", ID).unwrap();
        assert_eq!((context.used, context.window, context.parts.len()), (31_457, 1_048_576, 0));
    }

    #[test]
    fn a_compaction_ends_the_window_of_the_requests_before_it() {
        let whole = |context: Option<SessionContext>| context.map(|c| (c.used, c.parts.len()));
        // The last step sent is 6, the reply became 7 and 8.
        assert_eq!(whole(read_of("before", &[last()], &[(6, checkpoint(false))])), Some((2_000, 6)));
        assert_eq!(whole(read_of("after", &[last()], &[(9, checkpoint(false))])), None);
        assert_eq!(whole(read_of("written", &[last()], &[(7, checkpoint(false))])), None, "by this request");
        assert_eq!(whole(read_of("intent", &[last()], &[(9, checkpoint(true))])), Some((2_000, 6)));
        assert_eq!(whole(read_of("unreadable", &[last()], &[(9, vec![0xff])])), None);
        let next = request(700, 512_000, &[10], &[]);
        assert_eq!(whole(read_of("next", &[last(), next], &[(9, checkpoint(false))])), Some((700, 0)));
    }

    #[test]
    fn the_total_is_the_session_lists() {
        let home = Home::new("antigravity-list");
        store(&home, &[last()], &[]);
        list_reading(&home, 3_000, 1_048_576);
        let context = home.read("antigravity", ID).unwrap();
        assert_eq!((context.used, context.window, context.estimated), (3_000, 1_048_576, true));
        assert_eq!((part(&context, Skills), part(&context, Conversation)), (195, 408));
        // The same count: nothing to adjust.
        list_reading(&home, 2_000, 1_048_576);
        let context = home.read("antigravity", ID).unwrap();
        assert_eq!((context.used, context.window, context.estimated), (2_000, 1_048_576, false));
        assert_eq!(part(&context, Conversation), 272);
        // Too far apart to be the same content.
        list_reading(&home, 60_000, 1_048_576);
        let context = home.read("antigravity", ID).unwrap();
        assert_eq!((context.used, context.parts.len()), (60_000, 0));
    }
}
