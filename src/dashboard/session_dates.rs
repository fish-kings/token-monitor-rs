//! The start dates beside session titles that repeat. Going on with an old
//! conversation makes Claude Code open a new session under a copy of its
//! title, so several rows read the same. Upstream has no such date.

use std::collections::BTreeMap;

use tm_core::sessions::SessionRow;

use crate::edge_dock::history::month_day;
use crate::i18n::resolved_language;
use crate::views::limits::nodes::expiry_date_label;

/// When a session that shares its title started.
#[derive(Debug, Clone, PartialEq)]
pub struct StartDate {
    pub at: i64,
    /// `12/18`, or `12/18 11:18` when another of the same title has that day.
    pub label: String,
}

/// The dates to show, by row key: only rows whose tool and title another row
/// has too. `started` reads a session's start by its `Period.sessions` key.
pub fn start_dates(rows: &[SessionRow], started: impl Fn(&str) -> Option<i64>) -> BTreeMap<String, StartDate> {
    let mut titles: BTreeMap<(&str, &str), Vec<&SessionRow>> = BTreeMap::new();
    for row in rows {
        titles.entry((&row.client, &row.name)).or_default().push(row);
    }
    let mut out = BTreeMap::new();
    for same in titles.into_values().filter(|same| same.len() > 1) {
        let dated: Vec<(&SessionRow, i64, String)> =
            same.into_iter().filter_map(|row| row_start(row, &started).map(|at| (row, at, month_day(at)))).collect();
        for (row, at, day) in &dated {
            let shared = dated.iter().filter(|(_, _, other)| other == day).count() > 1;
            let label = if shared { expiry_date_label(*at) } else { day.clone() };
            out.insert(row.key.clone(), StartDate { at: *at, label });
        }
    }
    out
}

/// A row's start. A subagent group goes by its main session, whose title it
/// shows; any other group by its earliest member.
fn row_start(row: &SessionRow, started: impl Fn(&str) -> Option<i64>) -> Option<i64> {
    let start = |key: &str| started(key).filter(|at| *at > 0);
    if row.group_rows.is_empty() {
        return start(&row.key);
    }
    let main = row.group_rows.iter().filter(|m| m.group_role == Some("main")).filter_map(|m| start(&m.key)).min();
    main.or_else(|| row.group_rows.iter().filter_map(|m| start(&m.key)).min())
}

/// The date with its year and the time: `2026/12/18 11:18`.
pub fn full_date(at: i64) -> String {
    use chrono::{Datelike, TimeZone};
    let year = chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default().year();
    let (day, date_time) = (month_day(at), expiry_date_label(at));
    match resolved_language() {
        "en" | "es" | "pt-BR" => date_time.replacen(&day, &format!("{day}/{year}"), 1),
        "ko" => format!("{year}. {date_time}"),
        _ => format!("{year}/{date_time}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::set_language;

    /// Epoch ms of a local wall time, so the labels hold in every time zone.
    fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> i64 {
        use chrono::TimeZone;
        chrono::Local.with_ymd_and_hms(year, month, day, hour, minute, 0).unwrap().timestamp_millis()
    }

    fn row(client: &str, id: &str, name: &str) -> SessionRow {
        SessionRow { key: format!("{client}:{id}"), client: client.into(), name: name.into(), ..Default::default() }
    }

    fn labels(rows: &[SessionRow], starts: &[(&str, i64)]) -> Vec<(String, String)> {
        let starts: BTreeMap<&str, i64> = starts.iter().copied().collect();
        start_dates(rows, |key| starts.get(key).copied()).into_iter().map(|(key, d)| (key, d.label)).collect()
    }

    fn shown(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(k, l)| (k.to_string(), l.to_string())).collect()
    }

    #[test]
    fn only_repeated_titles_get_a_date() {
        set_language("zh-CN");
        let rows = [row("claude", "a", "Fix"), row("claude", "b", "Fix"), row("claude", "c", "Other")];
        let starts = [
            ("claude:a", local(2026, 12, 18, 11, 18)),
            ("claude:b", local(2026, 12, 24, 17, 10)),
            ("claude:c", local(2026, 12, 24, 12, 0)),
        ];
        assert_eq!(labels(&rows, &starts), shown(&[("claude:a", "12/18"), ("claude:b", "12/24")]));
        assert!(labels(&rows[1..], &starts).is_empty());
    }

    #[test]
    fn the_same_day_adds_the_time() {
        set_language("zh-CN");
        let rows = [row("claude", "a", "Fix"), row("claude", "b", "Fix"), row("claude", "c", "Fix")];
        let starts = [
            ("claude:a", local(2026, 12, 18, 11, 18)),
            ("claude:b", local(2026, 12, 24, 17, 10)),
            ("claude:c", local(2026, 12, 24, 12, 5)),
        ];
        assert_eq!(
            labels(&rows, &starts),
            shown(&[("claude:a", "12/18"), ("claude:b", "12/24 17:10"), ("claude:c", "12/24 12:05")])
        );
        // The label has no year, so the same day of another year counts.
        let starts = [("claude:a", local(2025, 12, 24, 11, 18)), ("claude:b", local(2026, 12, 24, 17, 10))];
        assert_eq!(labels(&rows, &starts), shown(&[("claude:a", "12/24 11:18"), ("claude:b", "12/24 17:10")]));
    }

    #[test]
    fn another_tool_with_the_title_does_not_count() {
        let rows = [row("claude", "a", "Fix"), row("codex", "b", "Fix")];
        let at = local(2026, 12, 18, 11, 18);
        assert!(labels(&rows, &[("claude:a", at), ("codex:b", at)]).is_empty());
    }

    #[test]
    fn an_unknown_start_shows_nothing() {
        set_language("zh-CN");
        let rows = [row("claude", "a", "Fix"), row("claude", "b", "Fix"), row("claude", "c", "Fix")];
        let starts = [("claude:a", local(2026, 12, 18, 11, 18)), ("claude:c", 0)];
        assert_eq!(labels(&rows, &starts), shown(&[("claude:a", "12/18")]));
        assert!(labels(&rows, &[]).is_empty());
    }

    #[test]
    fn a_group_starts_with_its_main_session() {
        set_language("zh-CN");
        let member = |id: &str, role| SessionRow { group_role: role, ..row("claude", id, "Fix") };
        let mut group = row("claude", "group", "Fix");
        group.group_rows = vec![member("main", Some("main")), member("sub", Some("subagent"))];
        let starts = [
            ("claude:main", local(2026, 12, 20, 12, 0)),
            ("claude:sub", local(2026, 12, 19, 12, 0)),
            ("claude:a", local(2026, 12, 18, 12, 0)),
        ];
        let rows = [group, row("claude", "a", "Fix")];
        assert_eq!(labels(&rows, &starts), shown(&[("claude:a", "12/18"), ("claude:group", "12/20")]));
        assert_eq!(labels(&rows, &starts[1..]), shown(&[("claude:a", "12/18"), ("claude:group", "12/19")]));
    }

    #[test]
    fn dates_follow_the_language() {
        let at = local(2026, 12, 18, 17, 8);
        for (language, day, day_time, full) in [
            ("en", "12/18", "12/18, 5:08 PM", "12/18/2026, 5:08 PM"),
            ("es", "18/12", "18/12, 17:08", "18/12/2026, 17:08"),
            ("ja", "12/18", "12/18 17:08", "2026/12/18 17:08"),
            ("ko", "12. 18.", "12. 18. 오후 5:08", "2026. 12. 18. 오후 5:08"),
            ("pt-BR", "18/12", "18/12, 17:08", "18/12/2026, 17:08"),
            ("zh-CN", "12/18", "12/18 17:08", "2026/12/18 17:08"),
            ("zh-TW", "12/18", "12/18 下午5:08", "2026/12/18 下午5:08"),
        ] {
            set_language(language);
            let rows = [row("claude", "a", "Fix"), row("claude", "b", "Fix")];
            let other = local(2026, 12, 24, 12, 0);
            assert_eq!(labels(&rows, &[("claude:a", at), ("claude:b", other)])[0].1, day, "{language}");
            assert_eq!(labels(&rows, &[("claude:a", at), ("claude:b", at)])[0].1, day_time, "{language}");
            assert_eq!(full_date(at), full, "{language}");
        }
    }
}
