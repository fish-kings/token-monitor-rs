//! Droid: `~/.factory/sessions/**/<id>.jsonl`, a `message` record per prompt,
//! reply and tool result.
//!
//! Droid counts tokens per session only (`tokenUsage` in `<id>.settings.json`),
//! so no reply has any to show. The first record is a `session_start` with the
//! session's title.

use std::io::{BufRead, BufReader};

use super::*;
use crate::session_metadata::common::json_time_ms;

/// How far [`opening`] looks; it stops at the first prompt.
const OPENING_BYTES: u64 = 4 * 1024 * 1024;
/// What Droid calls a session it has no title for.
const PLACEHOLDERS: [&str; 3] = ["New Session", "Untitled Session", "Untitled"];

/// What a record says about its session before the first reply.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Opening {
    /// Droid's title, or the first prompt where that is a placeholder.
    pub title: String,
    pub folder: String,
    pub started_ms: Option<i64>,
}

pub(crate) fn is_placeholder(title: &str) -> bool {
    PLACEHOLDERS.iter().any(|placeholder| title.trim().eq_ignore_ascii_case(placeholder))
}

/// `None` for a file that does not begin with a `session_start`.
pub(crate) fn opening(path: &Path) -> Option<Opening> {
    let mut lines = BufReader::new(std::fs::File::open(path).ok()?.take(OPENING_BYTES));
    let mut line = Vec::new();
    let mut found: Option<Opening> = None;
    let mut unnamed = false;
    while lines.read_until(b'\n', &mut line).ok()? > 0 {
        let record = serde_json::from_slice::<Value>(line.trim_ascii());
        line.clear();
        let Ok(record) = record else { continue };
        let opening = match &mut found {
            Some(opening) => opening,
            None if str_of(&record, "type") == "session_start" => {
                let titles = ["sessionTitle", "title"].map(|field| str_of(&record, field));
                let title = titles.iter().find_map(|title| typed(title).filter(|title| !is_placeholder(title)));
                unnamed = title.is_none() && titles.iter().any(|title| !title.trim().is_empty());
                found.insert(Opening {
                    title: title.unwrap_or_default(),
                    folder: str_of(&record, "cwd").trim().to_string(),
                    started_ms: None,
                })
            }
            None if str_of(&record, "type") == "message" => return None,
            None => continue,
        };
        opening.started_ms = opening.started_ms.or_else(|| json_time_ms(record.get("timestamp")));
        if unnamed && let Some(prompt) = asked(&record) {
            opening.title = prompt;
            unnamed = false;
        }
        if !unnamed && opening.started_ms.is_some() {
            break;
        }
    }
    found
}

pub(super) fn read(path: &Path, period: &DetailPeriod) -> SessionDetail {
    match read_lines(path) {
        Ok(lines) => without_costs(parse(&lines), period),
        Err(error) => unreadable(error),
    }
}

fn parse(lines: &[Value]) -> Vec<Event> {
    let mut events: Vec<Event> = Vec::new();
    let mut seen = HashSet::new();
    // A reply's `message.id` to its turn.
    let mut replies: HashMap<&str, usize> = HashMap::new();
    for record in lines {
        let Some(message) = record.get("message").filter(|_| str_of(record, "type") == "message") else { continue };
        let id = str_of(record, "id");
        if !id.is_empty() && !seen.insert(id) {
            continue;
        }
        let content = message.get("content");
        match str_of(message, "role") {
            "user" => {
                if let Some(text) = asked(record) {
                    events.push(Event::Prompt { timestamp: ts(record), text });
                }
            }
            "assistant" => {
                let tools = tool_names(content);
                let reply = str_of(message, "id");
                if let Some(&index) = replies.get(reply)
                    && let Event::Turn(turn) = &mut events[index]
                {
                    turn.tools = uniq(std::mem::take(&mut turn.tools).into_iter().chain(tools).collect());
                    continue;
                }
                if !reply.is_empty() {
                    replies.insert(reply, events.len());
                }
                events.push(Event::Turn(Turn { timestamp: ts(record), tools, ..Default::default() }));
            }
            _ => {}
        }
    }
    events
}

/// The prompt in a record, if it is one.
fn asked(record: &Value) -> Option<String> {
    let message = record.get("message").filter(|_| str_of(record, "type") == "message")?;
    let shown = str_of(message, "role") == "user" && str_of(message, "visibility") != "llm_only";
    shown.then(|| prompt(message.get("content"))).flatten()
}

/// What the user typed: the text blocks, without the reminders Droid adds to
/// them. `None` for a tool result.
fn prompt(content: Option<&Value>) -> Option<String> {
    let blocks = match content? {
        Value::String(text) => return typed(text),
        Value::Array(blocks) => blocks,
        _ => return None,
    };
    if blocks.iter().any(|block| str_of(block, "type") == "tool_result") {
        return None;
    }
    let texts: Vec<String> =
        blocks.iter().filter(|b| str_of(b, "type") == "text").filter_map(|b| typed(str_of(b, "text"))).collect();
    if !texts.is_empty() {
        return Some(texts.join(" "));
    }
    blocks.iter().any(|block| str_of(block, "type") == "image").then(|| "[image]".to_string())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{claude_roots, temp, write};
    use super::*;

    fn message(id: &str, day: u32, role: &str, content: Value) -> Value {
        json!({"type":"message","id":id,"timestamp":format!("2025-03-{day:02}T04:00:00.000Z"),
            "message":{"id":format!("m-{id}"),"role":role,"content":content}})
    }

    fn text(text: &str) -> Value {
        json!({"type":"text","text":text})
    }

    fn open(home: &Path, id: &str, period: &DetailPeriod) -> SessionDetail {
        read_session_detail(&claude_roots(home), home, "droid", id, period, 2.0)
    }

    #[test]
    fn a_droid_session_shows_prompts_replies_and_tools_without_tokens() {
        let home = temp("droid");
        let folder = home.join(".factory/sessions/-tmp-x");
        let reminder = "<system-reminder>\nToday is Monday\n</system-reminder>";
        let call = |name: &str| json!([{"type":"tool_use","id":"t","name":name,"input":{}}]);
        let result = json!([{"type":"tool_result","tool_use_id":"t","content":"done"}, text("seen")]);
        let mut internal = message("7", 2, "user", json!([text("Only the model sees this")]));
        internal["message"]["visibility"] = json!("llm_only");
        let path = write(
            &folder,
            "s1.jsonl",
            &[
                json!({"type":"session_start","id":"s1","title":"New"}),
                message("1", 1, "user", json!([text(reminder), text("Fix  the bug")])),
                message("2", 1, "assistant", call("Grep")),
                message("3", 1, "user", result),
                json!({"type":"todo_state","id":"x","timestamp":"2025-03-01T04:00:00Z","todos":{"todos":[]}}),
                message("4", 1, "assistant", call("Edit")),
                message("4", 1, "assistant", call("Edit")),
                message("5", 2, "user", json!([text(reminder)])),
                internal,
                message("6", 2, "user", json!([text(&format!("{reminder} And then"))])),
                message("8", 2, "assistant", json!([text("Done")])),
            ],
        );
        let mut damaged = std::fs::read_to_string(&path).unwrap();
        damaged.insert_str(0, "{\"type\":\"message\",\n[]\n\n");
        damaged.push_str("{\"type\":\"mess");
        std::fs::write(&path, damaged).unwrap();
        // A copy elsewhere that was never written to.
        write(&home.join(".factory/sessions"), "s1.jsonl", &[]);
        write(&home.join(".factory/sessions"), "empty.jsonl", &[]);

        let detail = open(&home, "s1", &DetailPeriod::Total);
        assert!(detail.found && detail.token_data_unavailable && detail.error.is_none());
        let prompts: Vec<&str> = detail.exchanges.iter().map(|e| e.prompt_preview.as_str()).collect();
        assert_eq!(prompts, ["Fix the bug", "And then"]);
        let first = &detail.exchanges[0];
        assert_eq!((first.turn_count, first.tools.clone()), (2, vec!["Grep".to_string(), "Edit".to_string()]));
        assert!(!first.tokens_available && first.cost == 0.0);
        assert_eq!(first.turns[1].timestamp, "2025-03-01T04:00:00.000Z");

        let day = DetailPeriod::Range("2025-03-02".into(), "2025-03-02".into());
        let second = open(&home, "s1", &day);
        assert_eq!(second.exchanges.len(), 1);
        assert_eq!(second.exchanges[0].prompt_preview, "And then");

        let empty = open(&home, "empty", &DetailPeriod::Total);
        assert!(empty.found && empty.exchanges.is_empty());
        assert!(!open(&home, "gone", &DetailPeriod::Total).found);
        assert!(!open(&home, "../s1", &DetailPeriod::Total).found);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn a_droid_record_opens_with_its_title() {
        let home = temp("droid-opening");
        let reminder = "<system-reminder>\nToday is Monday\n</system-reminder>";
        let ask = |day: u32, words: &str| message(&day.to_string(), day, "user", json!([text(reminder), text(words)]));
        let read = |records: &[Value]| opening(&write(&home, "s.jsonl", records));
        let title = |start: Value| {
            let reply = message("8", 1, "assistant", json!([text("Hello")]));
            let internal = message("9", 1, "user", json!([text(reminder)]));
            read(&[start, reply, internal, ask(2, "Fix  the\nbug"), ask(3, "Then this")]).unwrap().title
        };
        let start = |title: &str| json!({"type":"session_start","id":"s","title":title});
        assert_eq!(title(start(&format!("{reminder}Tidy\n  up"))), "Tidy up");
        for placeholder in ["New Session", " new session ", "Untitled", "<system-reminder>\nToday is..."] {
            assert_eq!(title(start(placeholder)), "Fix the bug", "{placeholder}");
        }
        assert_eq!(title(start("")), "");
        assert_eq!(title(json!({"type":"session_start","title":"Fix the...","sessionTitle":"Bug fix"})), "Bug fix");
        assert_eq!(
            title(json!({"type":"session_start","title":"Fix the...","sessionTitle":"New Session"})),
            "Fix the..."
        );

        let found = read(&[json!({"type":"session_start","title":"New Session","cwd":"/srv/app"})]).unwrap();
        assert_eq!(found, Opening { folder: "/srv/app".into(), ..Default::default() });
        let found = read(&[start("Named"), ask(1, "Hi"), ask(2, "Ho")]).unwrap();
        assert_eq!(found.started_ms, Some(1_740_801_600_000));

        assert_eq!(read(&[]), None);
        assert_eq!(read(&[ask(1, "Hi"), start("Late")]), None);
        std::fs::write(home.join("s.jsonl"), b"{\"type\":\"session_start\",\"title\":\"Cut\n\xff\xfe\n[]\n").unwrap();
        assert_eq!(opening(&home.join("s.jsonl")), None);
        assert_eq!(opening(&home.join("gone.jsonl")), None);
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Blocks of one reply can be written one record at a time.
    #[test]
    fn a_droid_reply_in_several_records_is_one_turn() {
        let mut second = message("2", 1, "assistant", json!([{"type":"tool_use","name":"Read"}]));
        second["message"]["id"] = json!("m-1");
        let events = parse(&[message("1", 1, "assistant", json!([text("Let me look")])), second]);
        assert_eq!(events.len(), 1);
        assert!(matches!(&events[0], Event::Turn(turn) if turn.tools == ["Read"]));
    }
}
