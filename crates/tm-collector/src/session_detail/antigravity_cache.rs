//! What the scanner's sync keeps of an Antigravity session without a
//! conversation database: `<config>/antigravity-cache/sessions/<id>-<hash>.jsonl`,
//! a `usage` record per request and nothing of the conversation.

use super::*;
use crate::session_metadata::antigravity::AgEvent;
use crate::session_metadata::common::{home_dir, json_time_ms, mtime_ms};

/// The scanner's configuration directory. The environment is this machine's:
/// it says nothing about the home of a WSL distro.
fn cache_dir(home: &Path) -> PathBuf {
    let config = if home_dir().is_some_and(|own| own == home) {
        crate::tokscale_config::tokscale_config_dir()
    } else {
        home.join(".config/tokscale")
    };
    config.join("antigravity-cache/sessions")
}

/// The session's requests as `usage_only` turns; `None` when nothing is
/// cached. A request in several files counts once, in the first by name.
pub(super) fn read(home: &Path, id: &str) -> Result<Option<Vec<AgEvent>>, &'static str> {
    if !is_safe_session_id(id) {
        return Ok(None);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(cache_dir(home))
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let rest = name.strip_prefix(id).and_then(|rest| rest.strip_suffix(".jsonl"));
            rest.is_some_and(|hash| hash.is_empty() || hash.starts_with('-'))
        })
        .map(|entry| entry.path())
        .collect();
    files.sort();
    let mut turns: Vec<(i64, Tokens)> = Vec::new();
    let mut seen = HashSet::new();
    for file in files {
        let lines = match read_lines(&file) {
            Ok(lines) => lines,
            Err("not-found") => continue,
            Err(error) => return Err(error),
        };
        let mut synced = mtime_ms(&file).unwrap_or(0);
        for record in &lines {
            let at = json_time_ms(record.get("timestamp"));
            if str_of(record, "type") == "session_meta" {
                synced = at.unwrap_or(synced);
            }
            let session = str_of(record, "sessionId");
            if str_of(record, "type") != "usage" || !(session.is_empty() || session == id) {
                continue;
            }
            let field = |name: &str| num(record.get(name));
            // Only version 2 of the record keeps the reasoning out of `output`.
            let reasoning = field("reasoning");
            let output = match field("v") {
                2 => field("output") + reasoning,
                _ => field("output").max(reasoning),
            };
            let tokens = Tokens::new(field("input"), output, field("cacheRead"), field("cacheWrite"), reasoning);
            let response = str_of(record, "responseId");
            if tokens.total > 0 && (response.is_empty() || seen.insert(response.to_string())) {
                turns.push((at.unwrap_or(synced), tokens));
            }
        }
    }
    turns.sort_by_key(|(at, _)| *at);
    let events: Vec<AgEvent> = turns
        .into_iter()
        .map(|(at, t)| AgEvent::Turn {
            timestamp: iso_from_ms(at),
            reply_text: String::new(),
            usage_only: true,
            tokens: [t.input, t.output, t.cache_read, t.cache_write, t.reasoning],
            tokens_available: true,
        })
        .collect();
    Ok(Some(events).filter(|events| !events.is_empty()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::tests::{claude_roots, temp, write};
    use super::*;

    const ID: &str = "11111111-2222-3333-4444-555555555555";
    /// 2025-03-01T04:00:00Z
    const DAY1: i64 = 1_740_801_600_000;
    const DAY2: i64 = DAY1 + 24 * 60 * 60 * 1000;

    fn usage(response: &str, at: Value, version: u64, [input, output, read, reasoning]: [u64; 4]) -> Value {
        json!({"type":"usage","v":version,"sessionId":ID,"responseId":response,"timestamp":at,"input":input,
            "output":output,"cacheRead":read,"cacheWrite":0,"reasoning":reasoning})
    }

    #[test]
    fn a_session_without_a_conversation_shows_the_usage_the_scanner_kept() {
        let home = temp("antigravity-cache");
        let folder = home.join(".config/tokscale/antigravity-cache/sessions");
        let open = |id: &str, period: &DetailPeriod| {
            read_session_detail(&claude_roots(&home), &home, "antigravity", id, period, 3.0)
        };
        assert!(!open(ID, &DetailPeriod::Total).found);
        let meta = json!({"type":"session_meta","version":1,"sessionId":ID,"timestamp":DAY2});
        let path = write(
            &folder,
            &format!("{ID}-aaaa.jsonl"),
            &[
                meta.clone(),
                usage("r1", json!(DAY1), 1, [100, 10, 50, 4]),
                usage("r2", Value::Null, 2, [100, 10, 0, 40]),
                usage("r3", json!(DAY1), 1, [0; 4]),
            ],
        );
        let mut damaged = std::fs::read_to_string(&path).unwrap();
        damaged.push_str("{\"type\":\"usage\",\"inp");
        std::fs::write(&path, damaged).unwrap();
        // Synced again: what is in both counts once.
        write(
            &folder,
            &format!("{ID}-bbbb.jsonl"),
            &[meta, usage("r1", json!(DAY1), 1, [100, 10, 50, 4]), usage("r4", json!(DAY2), 1, [5, 1, 0, 0])],
        );
        write(&folder, &format!("{ID}-cccc.jsonl"), &[]);
        write(&folder, &format!("{ID}0-aaaa.jsonl"), &[usage("r9", json!(DAY1), 1, [7, 7, 7, 7])]);

        let detail = open(ID, &DetailPeriod::Total);
        assert!(detail.found && !detail.token_data_unavailable);
        assert_eq!(detail.exchanges.len(), 1);
        let turns = &detail.exchanges[0].turns;
        let totals: Vec<(u64, u64)> = turns.iter().map(|t| (t.tokens.output, t.tokens.total)).collect();
        assert_eq!(totals, [(10, 160), (50, 150), (1, 6)]);
        assert!(turns.iter().all(|t| t.kind.as_deref() == Some("usage") && t.tokens_available));
        assert!((detail.exchanges[0].cost - 3.0).abs() < 1e-9);
        assert_eq!(exchange_rows(&detail, false)[0].turns[0].label, "Usage");

        let day = DetailPeriod::Range("2025-03-01".into(), "2025-03-01".into());
        assert_eq!(open(ID, &day).exchanges[0].tokens.total, 160);
        assert!(!open("other", &DetailPeriod::Total).found);
        let _ = std::fs::remove_dir_all(&home);
    }
}
