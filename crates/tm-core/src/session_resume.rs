//! Opening a session again in its own tool: the shell command the Sessions
//! list and the dashboard copy, and the short id they show. Upstream has
//! neither.
//!
//! The commands come from each tool's `--help` or official documentation.
//! Tools without one here (desktop apps, and those whose documentation names
//! no way to open a session by id) have no command: their id is copied as it
//! is.

use crate::sessions::session_ids;

/// How many characters of an id a row shows.
const SHORT_LEN: usize = 8;
/// Ids up to this long are shown whole.
const WHOLE_LEN: usize = 12;
/// Prefixes that say what an id is; the short id keeps them.
const ID_PREFIXES: [&str; 6] = ["ses_", "sess_", "session_", "session-", "agent-", "T-"];

/// `client` for the Cursor CLI's chats, which are listed as Grok sessions
/// (`catalog::MERGED_CLIENTS`).
pub const CURSOR: &str = "cursor";

/// The id a tool knows the session by: a Codex rollout's UUID, any other id
/// without our own prefix. Empty when the session has none.
pub fn tool_session_id(session_id: &str) -> String {
    let mut ids = session_ids(session_id);
    match ids.len() {
        0 => String::new(),
        1 => ids.remove(0),
        _ => session_id.trim().to_string(),
    }
}

/// The start of an id, enough to tell sessions apart in a list.
pub fn short_session_id(session_id: &str) -> String {
    let id = tool_session_id(session_id);
    let prefix = ID_PREFIXES.into_iter().find(|p| id.starts_with(p)).unwrap_or("");
    let rest = &id[prefix.len()..];
    if prefix.is_empty() && rest.chars().count() <= WHOLE_LEN {
        return id;
    }
    prefix.chars().chain(rest.chars().take(SHORT_LEN)).collect()
}

/// `path` when it is an absolute one, which is what can be copied and changed
/// into.
pub fn absolute_path(path: &str) -> Option<&str> {
    let bytes = path.as_bytes();
    let drive =
        bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    (path.starts_with('/') || path.starts_with("\\\\") || drive).then_some(path)
}

/// The command that opens `session_id` again, run from `path` when it is
/// known: Claude Code finds a session only in the folder it was started in,
/// and the other tools work in the current one.
pub fn resume_command(client: &str, session_id: &str, path: &str) -> Option<String> {
    let id = tool_session_id(session_id);
    let command = tool_command(client, &id)?;
    let path = absolute_path(path);
    let own = match client {
        // A Cursor chat without a folder is a subagent's.
        CURSOR => path.is_some(),
        // Cursor conversations counted as Grok usage have no folder, and their
        // ids are not the version 7 UUIDs that Grok makes.
        "grok" => path.is_some() || id.as_bytes()[14] == b'7',
        _ => true,
    };
    if !own {
        return None;
    }
    Some(match path {
        Some(path) => format!("cd {} && {command}", shell_quote(path)),
        None => command,
    })
}

/// The tool's own command for `id`.
fn tool_command(client: &str, id: &str) -> Option<String> {
    let uuid = is_uuid(id);
    let command = match client {
        // Its subagents (`agent-…`) belong to their session.
        "claude" if uuid => "claude --resume ",
        "codex" if uuid => "codex resume ",
        "opencode" if id.starts_with("ses_") => "opencode --session ",
        // Only the CLI's own conversations; the caller knows which those are.
        "antigravity" if uuid => "agy --conversation ",
        "droid" if uuid => "droid --resume ",
        "grok" if uuid => "grok --resume ",
        CURSOR if uuid => "cursor-agent --resume ",
        "omp" => "omp --resume=",
        "copilot" if uuid => "copilot --resume=",
        "gemini" if uuid => "gemini --resume ",
        "qwen" if uuid => "qwen --resume ",
        "kimi" => "kimi --session ",
        "pi" => "pi --session ",
        "senpi" => "senpi --session ",
        "codebuddy" => "codebuddy --resume ",
        "amp" if id.starts_with("T-") => "amp threads continue ",
        "goose" => "goose session --resume --session-id ",
        "hermes" => "hermes --resume ",
        // The editor extension's tasks have other ids and no command.
        "kilo" if id.starts_with("ses_") => "kilo --session ",
        "cline" if !id.bytes().all(|b| b.is_ascii_digit()) => "cline --id ",
        "commandcode" => "cmd --resume ",
        "mimo" => "mimo --session ",
        // The Kiro editor's sessions have other ids.
        "kiro" if uuid => "kiro-cli chat --resume-id ",
        "qoder" => "qoder --resume ",
        "reasonix" => "reasonix --resume ",
        "dsh" => "dsh tui --resume ",
        "devin" => "devin --resume ",
        "fx" => "fx --resume ",
        "mcode" => "mcode --session ",
        "mistral" => "vibe --resume ",
        "prime-agent" => "prime-agent --resume ",
        "jcode" => "jcode --resume ",
        "junie" => "junie --resume --session-id ",
        _ => return None,
    };
    is_argument(id).then(|| format!("{command}{}", shell_quote(id)))
}

/// Whether `id` can stand as a command's argument. A leading `-` would be read
/// as an option, quoted or not; `agent-…` is a subagent, which no tool opens.
fn is_argument(id: &str) -> bool {
    !id.is_empty()
        && id != "unknown"
        && !id.starts_with('-')
        && !id.starts_with("agent-")
        && !id.chars().any(char::is_control)
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
}

/// `text` as one word of a POSIX shell, single-quoted unless it is plain.
fn shell_quote(text: &str) -> String {
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_alphanumeric() || b"/._-+@".contains(&b)) {
        return text.to_string();
    }
    format!("'{}'", text.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const UUID: &str = "0199b2c4-5e1f-7a20-9c3d-4b5a6f7e8d90";

    fn command(client: &str, id: &str) -> Option<String> {
        resume_command(client, id, "")
    }

    #[test]
    fn every_tool_has_its_own_command() {
        for (client, id, expected) in [
            ("claude", UUID, format!("claude --resume {UUID}")),
            ("codex", UUID, format!("codex resume {UUID}")),
            ("opencode", "ses_4f1aB2", "opencode --session ses_4f1aB2".into()),
            ("antigravity", UUID, format!("agy --conversation {UUID}")),
            ("droid", UUID, format!("droid --resume {UUID}")),
            ("grok", UUID, format!("grok --resume {UUID}")),
            ("omp", UUID, format!("omp --resume={UUID}")),
            ("copilot", UUID, format!("copilot --resume={UUID}")),
            ("gemini", UUID, format!("gemini --resume {UUID}")),
            ("qwen", UUID, format!("qwen --resume {UUID}")),
            ("kimi", UUID, format!("kimi --session {UUID}")),
            ("pi", UUID, format!("pi --session {UUID}")),
            ("senpi", UUID, format!("senpi --session {UUID}")),
            ("codebuddy", UUID, format!("codebuddy --resume {UUID}")),
            ("amp", "T-0199b2c4", "amp threads continue T-0199b2c4".into()),
            ("goose", "20251108_2", "goose session --resume --session-id 20251108_2".into()),
            ("hermes", "20251108_101500_ab12cd", "hermes --resume 20251108_101500_ab12cd".into()),
            ("kilo", "ses_4f1aB2", "kilo --session ses_4f1aB2".into()),
            ("cline", "1765_ab", "cline --id 1765_ab".into()),
            ("commandcode", UUID, format!("cmd --resume {UUID}")),
            ("mimo", "ses_4f1aB2", "mimo --session ses_4f1aB2".into()),
            ("kiro", UUID, format!("kiro-cli chat --resume-id {UUID}")),
            ("qoder", UUID, format!("qoder --resume {UUID}")),
            ("reasonix", "reasonix:code-1", "reasonix --resume code-1".into()),
            ("dsh", UUID, format!("dsh tui --resume {UUID}")),
            ("devin", "brisk-otter", "devin --resume brisk-otter".into()),
            ("fx", UUID, format!("fx --resume {UUID}")),
            ("mcode", UUID, format!("mcode --session {UUID}")),
            ("mistral", UUID, format!("vibe --resume {UUID}")),
            ("prime-agent", UUID, format!("prime-agent --resume {UUID}")),
            ("jcode", "session_fox_1", "jcode --resume session_fox_1".into()),
            ("junie", "251209-172932-1ze8", "junie --resume --session-id 251209-172932-1ze8".into()),
        ] {
            assert_eq!(command(client, id), Some(expected), "{client}");
        }
    }

    #[test]
    fn tools_without_a_command_have_none() {
        for client in [
            "workbuddy",
            "zed",
            "cherrystudio",
            "lmstudio",
            "unsloth",
            "proma",
            "catpaw",
            "openclaw",
            "muse",
            "zcode",
            "qodercn",
            "opencodereview",
            "",
        ] {
            assert_eq!(command(client, UUID), None, "{client}");
        }
    }

    #[test]
    fn cursor_chats_do_not_open_as_grok_sessions() {
        let v4 = "09645c1b-1e4b-4c73-8218-f7dd143eaaab";
        assert_eq!(command("grok", v4), None);
        // Grok's clients can choose the id; such a session has its folder.
        assert_eq!(resume_command("grok", v4, "/srv/app"), Some(format!("cd /srv/app && grok --resume {v4}")));
        assert_eq!(resume_command(CURSOR, v4, "/srv/app"), Some(format!("cd /srv/app && cursor-agent --resume {v4}")));
        assert_eq!(command(CURSOR, v4), None, "a subagent's chat has no folder");
    }

    #[test]
    fn a_codex_rollout_gives_its_uuid() {
        let rollout = format!("rollout-2026-12-18T19-12-04-{UUID}");
        assert_eq!(tool_session_id(&rollout), UUID);
        assert_eq!(command("codex", &rollout), Some(format!("codex resume {UUID}")));
        assert_eq!(command("codex", "rollout-2026-12-18T19-12-04-broken"), None);
    }

    #[test]
    fn the_command_starts_in_the_folder() {
        let run = |path: &str| resume_command("claude", UUID, path).unwrap();
        let resume = format!("claude --resume {UUID}");
        assert_eq!(run("/srv/app-1/my.repo_x"), format!("cd /srv/app-1/my.repo_x && {resume}"));
        assert_eq!(run("/srv/my app"), format!("cd '/srv/my app' && {resume}"));
        assert_eq!(run("/srv/it's"), format!(r"cd '/srv/it'\''s' && {resume}"));
        assert_eq!(run("/srv/$HOME`id`"), format!("cd '/srv/$HOME`id`' && {resume}"));
        assert_eq!(run("/srv/a;b&&c"), format!("cd '/srv/a;b&&c' && {resume}"));
        assert_eq!(run("/srv/项目"), format!("cd '/srv/项目' && {resume}"));
        // Without a folder to change into, the tool's command alone.
        assert_eq!(run(""), resume);
        assert_eq!(run("app"), resume);
        assert_eq!(run("~/app"), resume);
    }

    /// What `sh` makes of the quoted text is the text.
    #[cfg(unix)]
    #[test]
    fn a_shell_reads_the_quoted_text_back() {
        for text in ["/srv/app", "/srv/my app", "/srv/it's", "/srv/$HOME `id` \"x\" \\ !! *", "/srv/项目\n二"] {
            let script = format!("printf %s {}", shell_quote(text));
            let out = std::process::Command::new("/bin/sh").args(["-c", &script]).output().unwrap();
            assert_eq!(String::from_utf8(out.stdout).unwrap(), text);
        }
    }

    #[test]
    fn odd_ids_are_quoted_or_refused() {
        assert_eq!(command("kimi", "a b;rm -rf $HOME"), Some("kimi --session 'a b;rm -rf $HOME'".into()));
        assert_eq!(command("omp", "x'y"), Some(r"omp --resume='x'\''y'".into()));
        assert_eq!(command("opencode", "ses_$(id)"), Some("opencode --session 'ses_$(id)'".into()));
        for id in ["", "  ", "unknown", "--yolo", "-c", "a\nb", "agent-7f3a9c21"] {
            assert_eq!(command("kimi", id), None, "{id:?}");
        }
        for id in ["agent-7f3a9c21", "fix-login", "--continue", &UUID[1..]] {
            assert_eq!(command("claude", id), None, "{id:?}");
        }
        // The ids of the tools' editors, which their commands do not know.
        assert_eq!(command("kilo", UUID), None);
        assert_eq!(command("cline", "1765432100000"), None);
        assert_eq!(command("kiro", "workspace/chat"), None);
    }

    #[test]
    fn short_ids() {
        let short = |id: &str| short_session_id(id);
        assert_eq!(short(UUID), "0199b2c4");
        assert_eq!(short(&format!("rollout-2026-12-18T19-12-04-{UUID}")), "0199b2c4");
        assert_eq!(short("ses_4f1aB2c3D4e5F6"), "ses_4f1aB2c3");
        assert_eq!(short("agent-7f3a9c21d0e4"), "agent-7f3a9c21");
        assert_eq!(short("20251108_2"), "20251108_2");
        assert_eq!(short("reasonix:a-very-long-name"), "a-very-l");
        assert_eq!(short("一二三四五六七八九十一二三"), "一二三四五六七八");
        assert_eq!(short(""), "");
    }

    #[test]
    fn absolute_paths() {
        for path in ["/", "/srv/app", "C:\\work", "C:/work", "\\\\host\\share"] {
            assert_eq!(absolute_path(path), Some(path));
        }
        for path in ["", "app", "./app", "~/app", "C:", "C:app"] {
            assert_eq!(absolute_path(path), None, "{path}");
        }
    }
}
