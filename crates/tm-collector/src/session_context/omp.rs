//! OMP: the total is the last reply's, the window size the model's from OMP's
//! own configuration or model list.
//!
//! A session file is a tree like Claude's: the window is the way back from the
//! last reply to a compaction or a reset. A compaction names the first message
//! it kept. The system prompt is on record in subagents only, in their
//! `session_init`; the tool definitions never are.

use super::*;
use crate::session_metadata::common::{open_ro, row_text};

/// The system prompt's part of prompt and definitions: 53 % in subagents with
/// the usual tools, which record it.
const OMP_SYSTEM_SHARE: f64 = 0.5;

/// The last reply that says what is in the window.
struct Last {
    used: u64,
    provider: String,
    model: String,
    node: usize,
}

struct Session {
    transcript: Transcript,
    rates: &'static Rates,
    last: Option<Last>,
    /// Where each record is.
    places: HashMap<u64, usize>,
    /// The subagent's `session_init`, sent along in every window.
    init: Option<u64>,
    /// Tool calls that loaded a skill, and calls of a reply that is not sent.
    skills: HashSet<u64>,
    unsent: HashSet<u64>,
}

pub(super) fn read(home: &Path, path: &Path) -> Option<SessionContext> {
    let mut session = Session {
        transcript: Transcript::default(),
        rates: &OPENAI_RATES,
        last: None,
        places: HashMap::new(),
        init: None,
        skills: HashSet::new(),
        unsent: HashSet::new(),
    };
    each_line(path, |line, whole| {
        if !whole {
            session.transcript.push_long(line);
        } else if let Some(record) = parse(line) {
            session.push(&record);
        }
    })?;
    let last = session.last.take()?;
    let window = window_size(home, &last.provider, &last.model).filter(|window| *window > 0)?;
    Some(SessionContext::split(last.used, window, session.parts(&last)))
}

impl Session {
    fn push(&mut self, record: &Value) {
        let mut node =
            Node { id: id_of(record.get("id")), parent: id_of(record.get("parentId")), ..Default::default() };
        match text_of(record, "type") {
            "session_init" => {
                let tags = [("skills", Skills), ("repo-rules", Files)];
                let prompt = self.rates.sections(text_of(record, "systemPrompt"), SystemPrompt, &tags);
                node.sizes = prompt;
                node.sizes.add(SystemPrompt, -prompt.get(SystemPrompt));
                self.transcript.prompts.push(Prompt {
                    node: self.transcript.nodes.len(),
                    replies: 0,
                    system: prompt.get(SystemPrompt),
                    tools: None,
                });
                self.init = node.id;
            }
            "compaction" => {
                self.last = None;
                node.boundary = true;
                node.sizes = Sizes::of(Conversation, self.rates.text(text_of(record, "summary")));
                node.kept = self.kept(node.parent, id_of(record.get("firstKeptEntryId")));
                // The provider's own form, or the history as pictures.
                if record.get("preserveData").and_then(Value::as_object).is_some_and(|data| !data.is_empty()) {
                    node.sizes.add(Conversation, UNREADABLE);
                }
            }
            "reset_boundary" => {
                self.last = None;
                node.boundary = true;
                node.kept = self.init.into_iter().collect();
            }
            "branch_summary" => node.sizes = Sizes::of(Conversation, self.rates.text(text_of(record, "summary"))),
            "custom_message" => {
                let part = match text_of(record, "customType") {
                    "skill-prompt" => Skills,
                    "async-result" => ToolResults,
                    "advisor" | "handoff" => Conversation,
                    kind if kind.starts_with("irc:") => Conversation,
                    _ => SystemPrompt,
                };
                node.sizes = Sizes::of(part, record.get("content").map_or(0.0, |c| self.rates.content(c)));
            }
            "message" => {
                if let Some(message) = record.get("message") {
                    self.message(message, &mut node);
                }
            }
            "model_change" if matches!(text_of(record, "role"), "" | "default") => {
                self.rates = Rates::of_model(text_of(record, "model"));
            }
            "session" | "title" => return,
            _ => {}
        }
        if let Some(id) = node.id {
            self.places.insert(id, self.transcript.nodes.len());
        }
        self.transcript.nodes.push(node);
    }

    fn message(&mut self, message: &Value, node: &mut Node) {
        let content = message.get("content").unwrap_or(&Value::Null);
        let part = match text_of(message, "role") {
            "assistant" => return self.reply(message, node),
            "toolResult" => {
                let call = id_of(message.get("toolCallId")).unwrap_or_default();
                if self.unsent.contains(&call) {
                    return;
                }
                if self.skills.contains(&call) { Skills } else { ToolResults }
            }
            "bashExecution" | "pythonExecution" => {
                if message.get("excludeFromContext") != Some(&Value::Bool(true)) {
                    let texts = ["command", "code", "output"].map(|key| self.rates.text(text_of(message, key)));
                    node.sizes = Sizes::of(ToolResults, texts.iter().sum());
                }
                return;
            }
            "fileMention" => {
                node.sizes = Sizes::of(Files, message.get("files").map_or(0.0, |files| self.rates.json(files)));
                return;
            }
            "user" => Conversation,
            _ => SystemPrompt,
        };
        node.sizes = Sizes::of(part, self.rates.content(content));
    }

    fn reply(&mut self, message: &Value, node: &mut Node) {
        let usage = message.get("usage");
        let count = |key: &str| token_count(usage.and_then(|u| u.get(key))).unwrap_or(0);
        let sent = count("input") + count("cacheRead") + count("cacheWrite");
        let output = count("output");
        let failed = matches!(text_of(message, "stopReason"), "error" | "aborted");
        // A failed request leaves the window as it was.
        if sent + output > 0 && !failed {
            let (provider, model) = (text_of(message, "provider").to_string(), text_of(message, "model").to_string());
            self.last = Some(Last { used: sent + output, provider, model, node: self.transcript.nodes.len() });
        }
        let calls = list_of(message, "content").iter().filter(|block| text_of(block, "type") == "toolCall");
        if failed || message.get("retryRecovery").is_some() {
            self.unsent.extend(calls.filter_map(|call| id_of(call.get("id"))));
            return;
        }
        let mut written = 0.0;
        for block in list_of(message, "content") {
            written += match text_of(block, "type") {
                "thinking" => self.rates.text(text_of(block, "thinking")),
                "toolCall" => block.get("arguments").map_or(0.0, |arguments| self.rates.json(arguments)),
                _ => self.rates.block(block),
            };
        }
        for call in calls {
            let path = call.get("arguments").map_or("", |arguments| text_of(arguments, "path"));
            if path.starts_with("skill://") {
                self.skills.extend(id_of(call.get("id")));
            }
        }
        node.reply = Some(Reply {
            message: node.id.unwrap_or_default(),
            used: sent,
            output: Some(output as f64),
            thinking: Some(count("reasoningTokens") as f64),
            written,
            results: 0.0,
        });
    }

    /// The records a compaction kept: from the first one it names up to it.
    fn kept(&self, parent: Option<u64>, first: Option<u64>) -> Vec<u64> {
        let mut kept: Vec<u64> = self.init.into_iter().collect();
        let mut next = parent.filter(|_| first.is_some_and(|first| self.places.contains_key(&first)));
        while let Some(id) = next {
            kept.push(id);
            next = self.places.get(&id).and_then(|i| self.transcript.nodes[*i].parent);
            if Some(id) == first || kept.len() > self.places.len() {
                break;
            }
        }
        kept
    }

    fn parts(&self, last: &Last) -> Option<Sizes> {
        self.transcript.nodes[last.node].reply?;
        let (mut requests, _) = self.transcript.requests(last.node);
        let sent = requests.last()?.used;
        drop_unsent_thinking(&mut requests);
        let mut sizes = replay_at(&requests, measured_rate(&requests), OMP_SYSTEM_SHARE)?;
        // The last reply is counted whole, with its thinking.
        sizes.add(Conversation, last.used as f64 - sent);
        Some(sizes)
    }
}

// ------------------------------------------------------------- window size

fn window_size(home: &Path, provider: &str, model: &str) -> Option<u64> {
    let agent = home.join(".omp/agent");
    let configured = std::fs::read_to_string(agent.join("models.yml")).ok();
    if let Some(window) = configured.and_then(|text| configured_window(&text, provider, model)) {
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
fn configured_window(text: &str, provider: &str, model: &str) -> Option<u64> {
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
    use serde_json::json;

    use super::super::tests::{Home, assert_near, part, words};
    use super::*;

    const MODELS: &str = "providers:\n  other:\n    models:\n      - id: m1\n        contextWindow: 5\n  local:\n    baseUrl: http://127.0.0.1:1\n    models:\n      - id: m0\n      - id: \"m1\" # main\n        name: M\n        contextWindow: 200000\n";

    fn entry(id: &str, parent: &str, mut record: Value) -> Value {
        record["id"] = json!(id);
        record["parentId"] = if parent.is_empty() { Value::Null } else { json!(parent) };
        record
    }

    fn said(id: &str, parent: &str, role: &str, text: &str) -> Value {
        entry(id, parent, json!({"type":"message","message":{"role":role,"content":[{"type":"text","text":text}]}}))
    }

    fn result(id: &str, parent: &str, call: &str, text: &str) -> Value {
        let mut record = said(id, parent, "toolResult", text);
        record["message"]["toolCallId"] = json!(call);
        record
    }

    /// A reply of `output` tokens, `thinking` among them, that calls `call`.
    fn reply(id: &str, parent: &str, sent: u64, output: u64, thinking: u64, call: &str, path: &str) -> Value {
        entry(
            id,
            parent,
            json!({"type":"message","message":{"role":"assistant","provider":"local","model":"m1","stopReason":"stop",
                "content":[{"type":"toolCall","id":call,"name":"read","arguments":{"path":path}}],
                "usage":{"input":sent - 1000,"output":output,"cacheRead":1000,"cacheWrite":0,"reasoningTokens":thinking}}}),
        )
    }

    fn read(name: &str, records: &[Value]) -> Option<SessionContext> {
        let home = Home::new(&format!("omp-{name}"));
        home.write(".omp/agent/models.yml", MODELS);
        let header = json!({"type":"session","id":"s1"});
        home.write_lines(".omp/agent/sessions/-srv/x_s1.jsonl", &[&[header], records].concat());
        home.read("omp", "s1")
    }

    #[test]
    fn the_total_comes_from_the_last_good_reply_and_the_configured_window() {
        let bare = |model: &str, input: u64, stop: &str| {
            json!({"type":"message","message":{"role":"assistant","provider":"local","model":model,"stopReason":stop,
                "usage":{"input":input,"output":500,"cacheRead":1000,"cacheWrite":0}}})
        };
        let context = read("total", &[bare("m1", 8000, "stop"), bare("m1", 0, "error")]).unwrap();
        assert_eq!((context.used, context.window), (9500, 200_000));
        // No window on record, or a compaction since the last reply.
        assert_eq!(read("no-window", &[bare("m0", 8000, "stop")]), None);
        assert_eq!(read("compacted", &[bare("m1", 8000, "stop"), json!({"type":"compaction"})]), None);
        // More text than the total has room for: the total only.
        let odd = read("odd", &[said("u1", "", "user", &words(9000)), reply("r1", "u1", 2000, 50, 0, "c1", "a")]);
        let odd = odd.unwrap();
        assert_eq!((odd.used, odd.parts.len(), odd.estimated), (2050, 0, false));
    }

    #[test]
    fn a_main_session_shares_prompt_and_tools_and_leaves_thinking_out() {
        let mut failed = reply("e1", "t1", 3000, 10, 0, "c9", "a");
        failed["message"]["stopReason"] = json!("error");
        let context = read(
            "main",
            &[
                said("u1", "", "user", &words(500)),
                reply("r1", "u1", 16_500, 2100, 2000, "c1", "src/a.rs"),
                result("t1", "r1", "c1", &words(4000)),
                failed,
                result("t9", "e1", "c9", &words(7000)),
                // A branch that was left.
                said("x1", "t1", "user", &words(3000)),
                reply("x2", "x1", 23_600, 100, 0, "c8", "b"),
                reply("r2", "t9", 20_600, 1300, 1200, "c2", "skill://review"),
                result("t2", "r2", "c2", &words(900)),
                reply("r3", "t2", 21_600, 700, 600, "", ""),
            ],
        )
        .unwrap();
        assert_eq!(context.used, 22_300);
        assert_near(part(&context, SystemPrompt), 8000, 0.03);
        assert_near(part(&context, Tools), 8000, 0.03);
        assert_near(part(&context, ToolResults), 4000, 0.03);
        assert_near(part(&context, Skills), 900, 0.03);
        // The prompt, two replies without their thinking, the last one whole.
        assert_near(part(&context, Conversation), 1400, 0.03);
    }

    #[test]
    fn a_subagent_records_its_prompt_and_a_compaction_what_it_kept() {
        let prompt = format!(
            "{}<skills>{}</skills>{}<repo-rules>{}</repo-rules>",
            words(3000),
            words(2000),
            words(1000),
            words(200)
        );
        let mut records = vec![
            entry("i1", "", json!({"type":"session_init","systemPrompt":prompt,"tools":["read"]})),
            said("u1", "i1", "user", &words(300)),
            reply("r1", "u1", 13_500, 100, 0, "c1", "a"),
            result("t1", "r1", "c1", &words(30_000)),
            reply("r2", "t1", 43_600, 100, 0, "c2", "b"),
            result("t2", "r2", "c2", &words(5000)),
        ];
        let context = read("subagent", &records).unwrap();
        assert_near(part(&context, SystemPrompt), 4000, 0.03);
        assert_near(part(&context, Skills), 2000, 0.03);
        assert_near(part(&context, Files), 200, 0.05);
        assert_near(part(&context, Tools), 7000, 0.03);
        assert_near(part(&context, ToolResults), 30_000, 0.03);

        let compaction = json!({"type":"compaction","summary":words(800),"firstKeptEntryId":"r2"});
        records.extend([
            entry("k1", "t2", compaction),
            entry("n1", "k1", json!({"type":"custom_message","customType":"async-result","content":words(400)})),
            entry("n2", "n1", json!({"type":"custom_message","customType":"skill-prompt","content":words(600)})),
            entry("n3", "n2", json!({"type":"custom_message","customType":"todo-error-reminder","content":words(50)})),
            reply("r3", "n3", 20_050, 100, 0, "", ""),
        ]);
        let context = read("kept", &records).unwrap();
        assert_near(part(&context, SystemPrompt), 4050, 0.03);
        assert_near(part(&context, Skills), 2600, 0.03);
        assert_near(part(&context, Tools), 7000, 0.03);
        assert_near(part(&context, ToolResults), 5400, 0.03);
        assert_near(part(&context, Conversation), 900, 0.05);

        // A reset keeps the prompt only; history kept as pictures has no size.
        records.extend([
            entry("z1", "r3", json!({"type":"reset_boundary"})),
            said("u4", "z1", "user", &words(100)),
            reply("r4", "u4", 13_300, 100, 0, "", ""),
        ]);
        let context = read("reset", &records).unwrap();
        assert_near(part(&context, Conversation), 200, 0.05);
        assert_near(part(&context, Skills), 2000, 0.03);
        records.extend([
            entry("k2", "r4", json!({"type":"compaction","summary":"","preserveData":{"snapcompact":{"frames":[1]}}})),
            reply("r5", "k2", 18_000, 100, 0, "", ""),
        ]);
        let context = read("pictures", &records).unwrap();
        assert_eq!((context.used, context.parts.len()), (18_100, 0));
    }
}
