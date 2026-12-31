//! How many subagents a Claude session holds.
//!
//! The scan gives some subagents a row of their own and counts the usage of
//! the others in the session that started them. Session Details list those from
//! their transcripts, in `<session>/subagents`; the session list shows how many
//! there are. Both have to agree in every period, so the same rules apply: one
//! with a row of its own is left out, and so is one without usage in the
//! period.
//!
//! The transcripts can be hundreds of megabytes. Each is read once, and again
//! when it has changed; what is kept is only when it used tokens.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

use tm_core::usage::{Period, Session};
use tm_core::{PeriodKind, UsageSummary};

use crate::claude_replies::{Stamp, Uses, parallel, stamp};
use crate::session_activity::{Roots, claude_session_files, claude_subagents_of};
use crate::session_detail::{DetailPeriod, now_day, settled_uses};

/// What the transcripts said, by path.
#[derive(Default)]
pub(super) struct Known(HashMap<PathBuf, (Stamp, Uses)>);

impl Known {
    /// Sets `nested_subagents` of every Claude session whose transcript is in
    /// `files`, in each period.
    pub(super) fn count(&mut self, roots: &Roots, files: &HashMap<String, PathBuf>, summary: &mut UsageSummary) {
        let windows = summary.range_windows.clone();
        // A range without a window opens its details without one.
        let range = |kind: &PeriodKind| match windows.get(kind) {
            Some((start, end)) => DetailPeriod::Range(start.clone(), end.clone()),
            None => DetailPeriod::Total,
        };
        let rows = listed(&summary.all_time);
        let mut periods: Vec<(DetailPeriod, &mut Period)> = vec![
            (DetailPeriod::Today, &mut summary.today),
            (DetailPeriod::Month, &mut summary.month),
            (DetailPeriod::Total, &mut summary.all_time),
        ];
        periods.extend(summary.ranges.iter_mut().map(|(kind, period)| (range(kind), period)));

        let ids = mains(periods.iter().map(|(_, period)| &**period));
        let sessions: HashMap<String, Vec<(String, PathBuf)>> = ids
            .into_iter()
            .filter_map(|id| {
                let path = files.get(&id).filter(|path| path.is_file())?;
                Some((id, self.refresh(roots, path)))
            })
            .collect();
        let shown: HashSet<&PathBuf> = sessions.values().flatten().map(|(_, file)| file).collect();
        self.0.retain(|path, _| shown.contains(path));

        let now = now_day();
        for (window, period) in periods {
            let own = listed(period);
            for session in period.sessions.values_mut().filter(|s| is_main(s)) {
                let Some(subagents) = sessions.get(&session.session_id) else { continue };
                let inside = subagents.iter().filter(|(id, file)| {
                    !rows.contains(id)
                        && !own.contains(id)
                        && self.0.get(file).is_some_and(|(_, u)| u.within(&window, now))
                });
                session.meta.nested_subagents = inside.count() as u32;
            }
        }
    }

    /// The subagents of the session at `path`, each with its current uses
    /// known.
    fn refresh(&mut self, roots: &Roots, path: &Path) -> Vec<(String, PathBuf)> {
        let files = claude_subagents_of(&path.with_extension(""));
        let changed: Vec<(&PathBuf, Stamp)> = files
            .iter()
            .filter_map(|(_, file)| Some((file, stamp(&std::fs::metadata(file).ok()?))))
            .filter(|(file, stamp)| self.0.get(*file).is_none_or(|(known, _)| known != stamp))
            .collect();
        let mut read = parallel(&changed, |(file, stamp)| Some((*file, *stamp, Uses::read(file)?)));
        if read.iter().any(|(_, _, uses)| uses.unwritten) {
            let mut settled = settled_uses(roots, path, &files);
            for (file, _, uses) in read.iter_mut().filter(|(_, _, uses)| uses.unwritten) {
                *uses = settled.remove(*file).unwrap_or_else(|| std::mem::take(uses));
            }
        }
        self.0.extend(read.into_iter().map(|(file, stamp, uses)| (file.clone(), (stamp, uses))));
        files
    }
}

/// The same for the home of a WSL distro, whose scan `summary` is.
pub(crate) fn count_in_home(home: &Path, summary: &mut UsageSummary) {
    static KNOWN: LazyLock<Mutex<HashMap<PathBuf, Known>>> = LazyLock::new(Mutex::default);
    let ids = mains([&summary.today, &summary.month, &summary.all_time]);
    if ids.is_empty() {
        return;
    }
    let roots =
        Roots { codex_home: home.join(".codex"), claude_config: home.join(".claude"), t3_home: home.join(".t3") };
    let files = claude_session_files(&roots, &ids);
    let mut known = KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
    known.entry(home.to_path_buf()).or_default().count(&roots, &files, summary);
}

/// The ids of the Claude sessions that can hold subagents.
fn mains<'a>(periods: impl IntoIterator<Item = &'a Period>) -> HashSet<String> {
    let sessions = periods.into_iter().flat_map(|period| period.sessions.values());
    sessions.filter(|s| is_main(s)).map(|s| s.session_id.clone()).collect()
}

fn is_main(session: &Session) -> bool {
    session.client == "claude" && !session.archived && !is_subagent(&session.session_id)
}

fn is_subagent(id: &str) -> bool {
    id.starts_with("agent-")
}

/// The subagents with a row of their own.
fn listed(period: &Period) -> HashSet<String> {
    let rows = period.sessions.values().filter(|s| s.client == "claude" && is_subagent(&s.session_id));
    rows.map(|s| s.session_id.clone()).collect()
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, Local, NaiveTime, TimeZone};
    use serde_json::{Value, json};

    use super::super::SessionMetadataHook;
    use super::*;
    use crate::runtime::CollectorHook;
    use crate::session_detail::{DetailEnv, read_session_detail_with};

    struct Home {
        dir: PathBuf,
        roots: Roots,
    }

    impl Home {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("tm-nested-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let roots =
                Roots { codex_home: dir.join(".codex"), claude_config: dir.join(".claude"), t3_home: dir.join(".t3") };
            Self { dir, roots }
        }

        fn write(&self, name: &str, lines: &[Value]) {
            let path = self.dir.join(".claude/projects/-tmp-x").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, lines.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
        }

        fn hook(&self) -> SessionMetadataHook {
            SessionMetadataHook::with_home(Some(self.roots.clone()), self.dir.clone())
        }

        /// How many subagents the details of `id` list.
        fn opened(&self, summary: &UsageSummary, kind: PeriodKind, id: &str) -> u32 {
            let period = summary.period(kind);
            let listed = listed(period).into_iter().chain(listed(&summary.all_time)).collect();
            let env = DetailEnv {
                roots: &self.roots,
                home: &self.dir,
                data_dir: None,
                price: None,
                antigravity_roots: &[],
                reasonix_ref: None,
                listed_subagents: &listed,
            };
            let window = match kind {
                PeriodKind::Today => DetailPeriod::Today,
                PeriodKind::Month => DetailPeriod::Month,
                PeriodKind::AllTime => DetailPeriod::Total,
                range => {
                    let (start, end) = summary.range_windows[&range].clone();
                    DetailPeriod::Range(start, end)
                }
            };
            read_session_detail_with(&env, "claude", id, &window, 1.0).subagents.len() as u32
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Noon, `days` ago.
    fn at(days: i64) -> chrono::DateTime<Local> {
        let day = Local::now().date_naive() - Duration::days(days);
        Local.from_local_datetime(&day.and_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap())).earliest().unwrap()
    }

    fn reply(id: &str, days: i64, tokens: u64) -> Value {
        json!({"type":"assistant","requestId":"r","timestamp":at(days).to_utc().to_rfc3339(),
            "message":{"id":id,"model":"claude-opus-5-6","usage":{"input_tokens":tokens,"output_tokens":0}}})
    }

    fn period(ids: &[&str]) -> Period {
        let mut period = Period::default();
        for id in ids {
            let row = Session {
                client: "claude".into(),
                session_id: id.to_string(),
                last_active_ms: Some(at(0).timestamp_millis()),
                ..Default::default()
            };
            period.sessions.insert(format!("claude:{id}"), row);
        }
        period
    }

    /// `ids` in every period, `own` with a row in All Time only.
    fn summary(ids: &[&str], own: &[&str]) -> UsageSummary {
        let day = at(1).format("%Y-%m-%d").to_string();
        UsageSummary {
            today: period(ids),
            month: period(ids),
            all_time: period(&[ids, own].concat()),
            ranges: [(PeriodKind::Yesterday, period(ids))].into(),
            range_windows: [(PeriodKind::Yesterday, (day.clone(), day))].into(),
        }
    }

    fn collect(hook: &SessionMetadataHook, summary: &UsageSummary) -> UsageSummary {
        let mut summary = summary.clone();
        hook.apply(&mut summary, chrono::Utc::now().timestamp_millis(), false);
        hook.finish(&mut summary);
        summary
    }

    const KINDS: [PeriodKind; 4] = [PeriodKind::Today, PeriodKind::Yesterday, PeriodKind::Month, PeriodKind::AllTime];

    /// The counts of `id` in [`KINDS`], each the same as its details have.
    fn counts(home: &Home, summary: &UsageSummary, id: &str) -> [u32; 4] {
        KINDS.map(|kind| {
            let count = summary.period(kind).sessions[&format!("claude:{id}")].meta.nested_subagents;
            assert_eq!(count, home.opened(summary, kind, id), "{kind:?}");
            count
        })
    }

    #[test]
    fn a_session_counts_the_subagents_its_details_list() {
        let home = Home::new("mixed");
        home.write("root.jsonl", &[reply("m1", 0, 100), reply("m2", 0, 200)]);
        home.write("alone.jsonl", &[reply("a1", 0, 100)]);
        let in_root = |name: &str, lines: &[Value]| home.write(&format!("root/subagents/{name}.jsonl"), lines);
        in_root("agent-today", &[reply("t1", 0, 5), reply("t1", 0, 9)]);
        in_root("deeper/agent-both", &[reply("b1", 1, 5), reply("b2", 0, 5)]);
        in_root("agent-old", &[reply("o1", 40, 5)]);
        in_root("agent-own", &[reply("w1", 0, 5)]);
        let mut synthetic = reply("s1", 0, 0);
        synthetic["message"]["model"] = json!("<synthetic>");
        in_root("agent-failed", &[json!({"type":"user","message":{"content":"\"usage\""}}), synthetic]);
        in_root("agent-empty", &[]);
        // Its only reply is counted in a transcript that comes first. The
        // details still list it.
        in_root("agent-taken", &[reply("k1", 1, 5)]);
        home.write("a/subagents/agent-first.jsonl", &[reply("k1", 1, 5)]);
        // Written without usage, which the original has.
        in_root("agent-hollow", &[reply("m2", 0, 0)]);

        let hook = home.hook();
        let scanned = summary(&["root", "alone", "gone"], &["agent-own"]);
        let first = collect(&hook, &scanned);
        let month = u32::from(at(1).format("%m").to_string() == at(0).format("%m").to_string());
        assert_eq!(counts(&home, &first, "root"), [3, 2, 3 + month, 5]);
        assert_eq!(counts(&home, &first, "alone"), [0; 4]);
        assert_eq!(counts(&home, &first, "gone"), [0; 4]);
        assert!(first.all_time.sessions["claude:agent-own"].meta.nested_subagents == 0);

        // The next scan starts from rows without the count.
        assert_eq!(counts(&home, &collect(&hook, &scanned), "root"), [3, 2, 3 + month, 5]);

        // Changed, removed and new transcripts, between two scans.
        in_root("agent-old", &[reply("o1", 40, 5), reply("o2", 0, 5)]);
        in_root("agent-new", &[reply("n1", 0, 5)]);
        std::fs::remove_file(home.dir.join(".claude/projects/-tmp-x/root/subagents/agent-today.jsonl")).unwrap();
        assert_eq!(counts(&home, &collect(&hook, &scanned), "root"), [4, 2, 4 + month, 5]);
    }

    #[test]
    fn rows_the_archive_adds_are_left_out() {
        let home = Home::new("archive");
        home.write("root.jsonl", &[reply("m1", 0, 100)]);
        home.write("root/subagents/agent-a.jsonl", &[reply("a1", 0, 5)]);
        home.write("root/subagents/agent-b.jsonl", &[reply("b1", 0, 5)]);
        let hook = home.hook();
        let mut found = summary(&["root"], &[]);
        hook.apply(&mut found, chrono::Utc::now().timestamp_millis(), false);
        let mut kept = period(&["agent-a", "old"]);
        kept.sessions.values_mut().for_each(|session| session.archived = true);
        found.all_time.sessions.extend(kept.sessions);
        hook.finish(&mut found);
        assert_eq!(counts(&home, &found, "root"), [1, 0, 1, 1]);
        assert_eq!(found.all_time.sessions["claude:old"].meta.nested_subagents, 0);
    }

    #[test]
    fn the_home_of_a_wsl_distro_is_counted_by_itself() {
        let home = Home::new("wsl");
        home.write("root.jsonl", &[reply("m1", 0, 100)]);
        home.write("root/subagents/agent-a.jsonl", &[reply("a1", 0, 5)]);
        let mut found = summary(&["root"], &[]);
        count_in_home(&home.dir, &mut found);
        assert_eq!(counts(&home, &found, "root"), [1, 0, 1, 1]);
    }
}
