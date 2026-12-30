//! WorkBuddy: total and window size are in its database, the transcript is
//! one of CodeBuddy's. A record per block of a reply, of which the last states
//! the count; no system prompt and no tool definitions. The notes in front of
//! a prompt are on record, marked by tags. After a compaction the window
//! starts at the summary. When a request fails, the tool calls it was to answer
//! are not sent again.

use super::*;

/// The parts of the request that filled `used` tokens.
pub(super) fn parts(path: &Path, used: u64) -> Option<Sizes> {
    let mut transcript = Transcript::default();
    let mut counts: HashMap<u64, Reply> = HashMap::new();
    let mut unsent = HashSet::new();
    each_line(path, |line, whole| {
        if !whole {
            transcript.push_long(line);
        } else if let Some(record) = parse(line) {
            if record.pointer("/providerData/error").is_some() {
                unsent.extend(forget_calls(&mut transcript.nodes));
            }
            let node = node(&record);
            if let Some(reply) = node.reply.filter(|reply| reply.used > 0) {
                counts.insert(reply.message, reply);
            }
            if node.id.is_some() {
                transcript.nodes.push(node);
            }
        }
    })?;
    // Every block of a reply belongs to the same request.
    for reply in transcript.nodes.iter_mut().filter_map(|node| node.reply.as_mut()) {
        if let Some(count) = counts.get(&reply.message) {
            *reply = Reply { written: reply.written, ..*count };
        }
        if unsent.contains(&reply.message) {
            *reply = Reply { output: Some(0.0), thinking: Some(0.0), written: 0.0, ..*reply };
        }
    }
    let end = transcript.nodes.iter().rposition(|node| node.reply.is_some_and(|reply| reply.used == used))?;
    let (mut requests, _) = transcript.requests(end);
    drop_unsent_thinking(&mut requests);
    replay(&requests)
}

/// Empties the results at the end of the transcript, and names the reply that
/// asked for them.
fn forget_calls(nodes: &mut [Node]) -> Option<u64> {
    let mut asked = None;
    for node in nodes.iter_mut().rev() {
        if let Some(reply) = node.reply {
            return asked.map(|()| reply.message);
        }
        if node.answers.is_empty() {
            return None;
        }
        node.sizes = Sizes::default();
        asked = Some(());
    }
    None
}

fn node(record: &Value) -> Node {
    const RATES: Rates = OPENAI_RATES;
    let provider = record.get("providerData").unwrap_or(&Value::Null);
    let is = |flag: &str| provider.get(flag) == Some(&Value::Bool(true));
    let mut node = Node {
        id: id_of(record.get("id")),
        parent: id_of(record.get("parentId")),
        boundary: is("isCompacted") || is("isSummary"),
        ..Default::default()
    };
    // Kept in the file, but not part of the conversation.
    if is("skipRun") || is("isCompactInternal") || is("isSubAgent") || text_of(provider, "agent") == "compact" {
        return node;
    }
    let kind = text_of(record, "type");
    let written = match kind {
        "message" if text_of(record, "role") == "user" => {
            for block in list_of(record, "content") {
                node.sizes.merge(&match text_of(block, "type") {
                    "image_blob_ref" => Sizes::of(Conversation, IMAGE_TOKENS),
                    _ => prompt(text_of(block, "text"), &RATES),
                });
            }
            return node;
        }
        "function_call_result" => {
            let part = if text_of(record, "name") == "Skill" { Skills } else { ToolResults };
            let result = match record.get("output") {
                Some(output @ Value::Object(_)) => RATES.block(output),
                Some(output) => RATES.content(output),
                None => 0.0,
            };
            node.answers.extend(id_of(record.get("callId")));
            node.sizes = Sizes::of(part, result);
            return node;
        }
        "message" => record.get("content").map_or(0.0, |content| RATES.content(content)),
        "reasoning" => record.get("rawContent").map_or(0.0, |content| RATES.content(content)),
        "function_call" => {
            node.calls.extend(id_of(record.get("callId")));
            RATES.text(text_of(record, "arguments"))
        }
        _ => return node,
    };
    let Some(message) = id_of(provider.get("messageId")) else { return node };
    let usage = record.get("message").and_then(|m| m.get("usage"));
    let count = |key: &str| token_count(usage.and_then(|u| u.get(key)));
    let thinking = provider.get("rawUsage").and_then(|u| u.get("completion_thinking_tokens"));
    node.reply = Some(Reply {
        message,
        used: count("input_tokens").unwrap_or(0),
        output: count("output_tokens").map(|n| n as f64),
        thinking: token_count(thinking).map(|n| n as f64),
        written,
        results: 0.0,
    });
    node
}

/// A prompt, with the notes WorkBuddy puts in front of it.
fn prompt(text: &str, rates: &Rates) -> Sizes {
    let notes = if text.starts_with("<system-reminder") { text.rfind("</system-reminder>").unwrap_or(0) } else { 0 };
    let (notes, said) = text.split_at(notes);
    let tags = [("project_guidance", Files), ("attached_files", Files), ("manually_attached_skills", Skills)];
    let mut sizes = rates.sections(notes, SystemPrompt, &tags);
    sizes.add(Conversation, rates.text(said));
    sizes
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{Home, assert_near, part, words};
    use super::*;

    fn record(id: &str, parent: &str, kind: &str, message: &str, mut fields: Value) -> Value {
        fields["id"] = json!(id);
        fields["parentId"] = if parent.is_empty() { Value::Null } else { json!(parent) };
        fields["type"] = json!(kind);
        if !message.is_empty() {
            fields["providerData"]["messageId"] = json!(message);
        }
        fields
    }

    fn user(id: &str, parent: &str, text: &str) -> Value {
        let content = json!([{"type":"input_text","text":text}]);
        record(id, parent, "message", "", json!({"role":"user","content":content}))
    }

    /// A tool call; the last block of a reply states the count.
    fn call(id: &str, parent: &str, message: &str, count: Option<(u64, u64)>) -> Value {
        let mut fields = json!({"name":"Bash","callId":format!("call-{id}"),"arguments":"{}"});
        if let Some((input, output)) = count {
            fields["message"] = json!({"usage":{"input_tokens":input,"output_tokens":output}});
            fields["providerData"] = json!({"rawUsage":{"completion_thinking_tokens":0}});
        }
        record(id, parent, "function_call", message, fields)
    }

    fn result(id: &str, parent: &str, call: &str, tool: &str, text: &str) -> Value {
        let output = json!({"type":"text","text":text});
        record(
            id,
            parent,
            "function_call_result",
            "",
            json!({"name":tool,"callId":format!("call-{call}"),"output":output}),
        )
    }

    fn read(name: &str, used: u64, records: &[Value]) -> SessionContext {
        let home = Home::new(&format!("workbuddy-{name}"));
        home.write_lines(".workbuddy/projects/-srv/w1.jsonl", records);
        let db = rusqlite::Connection::open(home.0.join(".workbuddy/workbuddy.db")).unwrap();
        db.execute_batch("CREATE TABLE session_usage (session_id TEXT, used INTEGER, size INTEGER)").unwrap();
        db.execute("INSERT INTO session_usage VALUES ('w1', ?, 300000)", [used as i64]).unwrap();
        let context = home.read("workbuddy", "w1").unwrap();
        assert_eq!((context.used, context.window), (used, 300_000));
        context
    }

    fn session() -> Vec<Value> {
        let notes = format!(
            "<system-reminder data-role=\"user-context\">{}<project_guidance>{}</project_guidance></system-reminder>",
            words(2000),
            words(700)
        );
        vec![
            user("u1", "", &format!("{notes}\n<user_query>{}</user_query>", words(300))),
            // Two calls of one reply, each followed by its result.
            call("f1", "u1", "m1", None),
            result("t1", "f1", "f1", "Bash", &words(1000)),
            call("f2", "f1", "m1", Some((33_000, 200))),
            result("t2", "f2", "f2", "Skill", &words(3000)),
            call("f3", "f2", "m2", Some((37_200, 100))),
        ]
    }

    #[test]
    fn a_transcript_is_split_up_to_the_request_the_database_names() {
        let context = read("split", 37_200, &session());
        assert_near(part(&context, SystemPrompt) + part(&context, Tools), 32_000, 0.02);
        assert_near(part(&context, Files), 700, 0.05);
        assert_near(part(&context, ToolResults), 1000, 0.03);
        assert_near(part(&context, Skills), 3000, 0.03);
        assert_near(part(&context, Conversation), 500, 0.08);
        // The database names a request the transcript does not have.
        assert_eq!(read("other", 40_000, &session()).parts, []);
    }

    #[test]
    fn a_failed_request_and_a_compaction() {
        let mut records = session();
        let error = json!({"role":"assistant","content":[],"providerData":{"skipRun":true,"error":{"message":"x"}}});
        records.extend([
            result("t3", "f3", "f3", "Bash", &words(9000)),
            record("e1", "t3", "message", "", error),
            user("u2", "e1", &words(400)),
            call("f4", "u2", "m3", Some((37_600, 50))),
        ]);
        let context = read("failed", 37_600, &records);
        assert_near(part(&context, ToolResults), 1000, 0.03);
        assert_near(part(&context, Conversation), 900, 0.08);

        let mut summary = user("k1", "f4", &words(1500));
        summary["providerData"] = json!({"isSummary":true});
        records.extend([summary, call("f5", "k1", "m4", Some((31_500, 50)))]);
        let context = read("compacted", 31_500, &records);
        assert_near(part(&context, Conversation), 1500, 0.03);
        assert_eq!(part(&context, ToolResults), 0);
    }
}
