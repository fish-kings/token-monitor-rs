//! Ports of upstream `tests/shared/sessionUsageArchive*.test.js` and
//! `sessionDayArchive.test.js`.

use super::*;
use crate::UsageSummary;

const AT_MS: i64 = 1_783_598_400_000; // 2026-07-09T12:00:00Z

fn at() -> Stamp {
    Stamp::utc(AT_MS)
}
fn later() -> Stamp {
    at().plus_ms(1000)
}

fn session(client: &str, id: &str, tokens: u64) -> Session {
    let mut models = BTreeMap::new();
    if tokens > 0 {
        models.insert("m".to_string(), Totals { tokens, cost_usd: tokens as f64 / 100.0, ..Default::default() });
    }
    Session {
        client: client.into(),
        session_id: id.into(),
        totals: Totals { tokens, cost_usd: tokens as f64 / 100.0, ..Default::default() },
        models,
        ..Default::default()
    }
}

/// A period built the way `period_from_report` would (totals and maps).
fn period(sessions: &[Session]) -> Period {
    let mut p = Period::default();
    for s in sessions {
        let key = session_key(&s.client, &s.session_id).unwrap();
        add_archived_session(&mut p, &key, s);
    }
    p
}

fn one(tokens: Option<u64>, client: &str) -> Period {
    tokens.map(|t| period(&[session(client, "one", t)])).unwrap_or_default()
}

fn summary(tokens: Option<u64>, client: &str) -> UsageSummary {
    UsageSummary {
        today: one(tokens, client),
        month: one(tokens, client),
        all_time: one(tokens, client),
        ..Default::default()
    }
}

fn capture_summary(archive: &mut SessionArchive, kind: ScanKind, s: &UsageSummary, now: &Stamp) -> Changes {
    archive.capture(&ScanRecord::summary(kind, s), now)
}

/// What the app shows: the scan plus the replayed archive.
fn visible(archive: &SessionArchive, mut s: UsageSummary, now: &Stamp) -> UsageSummary {
    archive.project(ProjectTarget::summary(&mut s), now);
    s
}

/// Round-trip through the stored JSON, like a SQLite reload.
fn reload(archive: &SessionArchive) -> SessionArchive {
    let mut next = SessionArchive::from_json(&archive.to_json());
    next.pruned_day = archive.pruned_day.clone();
    next.pruned_month = archive.pruned_month.clone();
    next
}

fn tokens(archive: &SessionArchive, key: &str, kind: PeriodKind) -> Option<u64> {
    archive.sessions.get(key).and_then(|e| e.period(kind)).map(|s| s.totals.tokens)
}

#[test]
fn iso_helpers_round_trip() {
    assert_eq!(ms_to_iso(AT_MS), "2026-07-09T12:00:00.000Z");
    assert_eq!(iso_to_ms("2026-07-09T12:00:00.000Z"), Some(AT_MS));
    assert_eq!(iso_to_ms("2026-07-09T14:00:00+02:00"), Some(AT_MS));
    assert_eq!(iso_to_ms("2026-07-09T12:00:00.5Z"), Some(AT_MS + 500));
    assert_eq!(iso_to_ms("2026-07-09"), Some(AT_MS - 12 * 3_600_000));
    assert_eq!(iso_to_ms("nope"), None);
    assert_eq!(ms_to_iso(-1), "1969-12-31T23:59:59.999Z");
    assert_eq!(day_key_add_days("2026-03-01", -1), "2026-02-28");
    assert_eq!(day_key_add_days("2024-12-31", 1), "2025-01-01");
    assert_eq!(oldest_retained_day("2026-11-24"), "2026-10-25");
    assert!(is_day_key("2026-11-24") && !is_day_key("2026-11-2x"));
}

#[test]
fn session_json_round_trips_and_reads_upstream_rows() {
    let mut s = session("claude", "abc", 0);
    s.totals = Totals { tokens: 1000, cost_usd: 1.25, cache_read: 600, cache_write: 100, output: 50, unpriced: 10 };
    s.models.insert(
        "a".into(),
        Totals { tokens: 700, cost_usd: 1.0, cache_read: 500, cache_write: 50, output: 30, unpriced: 0 },
    );
    s.models.insert(
        "b".into(),
        Totals { tokens: 300, cost_usd: 0.25, cache_read: 100, cache_write: 50, output: 20, unpriced: 10 },
    );
    s.providers.insert("anthropic".into(), 1000);
    s.title = "T".into();
    s.project_key = "p".into();
    s.project_path = "/x".into();
    s.first_active_ms = Some(AT_MS - 5000);
    s.last_active_ms = Some(AT_MS);
    s.message_count = 3;
    s.timed_output_tokens = 40;
    s.timed_duration_ms = 2000;
    assert_eq!(session_from_json(&session_to_json(&s), None).as_ref(), Some(&s));

    // An upstream legacy single-model row without model components.
    let upstream = json!({ "client": "Claude Code", "sessionId": " x ", "totalTokens": 100, "costUsd": 0.5,
        "cacheReadTokens": 60, "outputTokens": 10, "inputTokens": 30, "models": { "Opus": 100 },
        "lastUsedAt": "2026-07-09T12:00:00.000Z" });
    let parsed = session_from_json(&upstream, None).unwrap();
    assert_eq!((parsed.client.as_str(), parsed.session_id.as_str()), ("claude", "x"));
    assert_eq!(parsed.models["opus"].cache_read, 60);
    assert_eq!(parsed.models["opus"].output, 10);
    assert_eq!(parsed.last_active_ms, Some(AT_MS));
}

#[test]
fn captures_and_reapplies_missing_sessions_without_double_counting_live_ones() {
    let mut archive = SessionArchive::default();
    let s = UsageSummary {
        today: period(&[session("claude", "a", 10), session("codex", "b", 20)]),
        month: period(&[session("claude", "a", 10), session("codex", "b", 20)]),
        all_time: period(&[session("claude", "a", 10), session("codex", "b", 20)]),
        ..Default::default()
    };
    capture_summary(&mut archive, ScanKind::Full, &s, &at());
    // Only `a` is still live (with more usage); `b`'s source is gone.
    let live = summary(None, "claude");
    let mut live = live;
    for p in [&mut live.today, &mut live.month, &mut live.all_time] {
        *p = period(&[session("claude", "a", 15)]);
    }
    let shown = visible(&archive, live, &at());
    assert_eq!(shown.all_time.totals.tokens, 35);
    assert_eq!(shown.all_time.sessions["claude:a"].totals.tokens, 15);
    assert_eq!(shown.all_time.clients["codex"].tokens, 20);
    assert_eq!(shown.all_time.client_models["codex"]["m"].tokens, 20);
    assert_eq!(shown.today.totals.tokens, 35);
}

#[test]
fn a_lower_live_observation_replaces_the_whole_session_and_survives_absence() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let changes = capture_summary(&mut archive, ScanKind::Full, &summary(Some(20), "claude"), &later());
    assert!(changes.changed.contains("claude:one"));
    let archive = reload(&archive);
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::AllTime), Some(20));
    assert_eq!(visible(&archive, summary(None, "claude"), &later()).all_time.totals.tokens, 20);
}

#[test]
fn an_explicit_live_zero_is_committed_and_survives_reload_and_omission() {
    for kind in [ScanKind::Full, ScanKind::Watch, ScanKind::Partial] {
        let mut archive = SessionArchive::default();
        capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
        capture_summary(&mut archive, kind, &summary(Some(0), "claude"), &later());
        let archive = reload(&archive);
        for k in PeriodKind::ALL {
            assert_eq!(tokens(&archive, "claude:one", k), Some(0), "{kind:?} {k:?}");
        }
        assert_eq!(visible(&archive, summary(None, "claude"), &later()).all_time.totals.tokens, 0);
    }
}

#[test]
fn a_full_scan_clears_short_windows_only_for_identities_still_observed() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let mut current = summary(Some(20), "claude");
    current.today = Period::default();
    capture_summary(&mut archive, ScanKind::Full, &current, &later());
    let shown = visible(&archive, current.clone(), &later());
    assert_eq!(shown.today.totals.tokens, 0);
    assert_eq!(shown.all_time.totals.tokens, 20);
    let archive = reload(&archive);
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::Today), Some(0));
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::AllTime), Some(20));

    // The same empty Today in a partial or watch scan never clears.
    for kind in [ScanKind::Partial, ScanKind::Watch] {
        let mut archive = SessionArchive::default();
        capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
        capture_summary(&mut archive, kind, &current, &later());
        assert_eq!(tokens(&archive, "claude:one", PeriodKind::Today), Some(100), "{kind:?}");
    }
}

#[test]
fn today_only_and_missing_identities_never_clear_lifetime_or_unscanned_periods() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let today = one(Some(5), "claude");
    let scan = ScanRecord { today: Some(&today), ..ScanRecord::new(ScanKind::Partial) };
    archive.capture(&scan, &later());
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::Today), Some(5));
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::Month), Some(100));
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::AllTime), Some(100));
    assert_eq!(visible(&archive, summary(None, "claude"), &later()).all_time.totals.tokens, 100);
}

#[test]
fn an_incomplete_full_scan_cannot_turn_an_unscanned_period_into_zero() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let all_time = one(Some(20), "claude");
    archive.capture(&ScanRecord { all_time: Some(&all_time), ..ScanRecord::new(ScanKind::Full) }, &later());
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::Today), Some(100));
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::Month), Some(100));
    assert_eq!(tokens(&archive, "claude:one", PeriodKind::AllTime), Some(20));
}

#[test]
fn filtering_out_another_client_preserves_its_archive_even_when_ids_match() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let current = summary(Some(20), "codex");
    capture_summary(&mut archive, ScanKind::Full, &current, &later());
    let shown = visible(&archive, current, &later());
    assert_eq!(shown.all_time.totals.tokens, 120);
    assert_eq!(shown.all_time.sessions["claude:one"].totals.tokens, 100);
    assert_eq!(shown.all_time.sessions["codex:one"].totals.tokens, 20);
    assert_eq!(tokens(&reload(&archive), "claude:one", PeriodKind::AllTime), Some(100));
}

#[test]
fn watch_zero_rows_in_broader_periods_need_the_identity_in_today() {
    // (retained client, client in Today, expected month/allTime)
    for (retained, today_client, expected) in [("claude", "codex", 100), ("mimo", "micode", 0)] {
        let mut archive = SessionArchive::default();
        capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), retained), &at());
        let mut current = summary(Some(0), retained);
        current.today = one(Some(0), today_client);
        capture_summary(&mut archive, ScanKind::Watch, &current, &later());
        let key = format!("{retained}:one");
        assert_eq!(tokens(&archive, &key, PeriodKind::Month), Some(expected), "{retained}");
        assert_eq!(tokens(&archive, &key, PeriodKind::AllTime), Some(expected), "{retained}");
    }
}

#[test]
fn released_alias_keys_do_not_duplicate_a_current_session_or_its_peer() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "mimo"), &at());
    // SQLite may hold a literal alias row beside the canonical one.
    let alias = archive.sessions["mimo:one"].clone();
    archive.sessions.insert("micode:one".into(), alias);
    assert_eq!(visible(&archive, summary(Some(20), "mimo"), &later()).all_time.totals.tokens, 20);
    assert_eq!(visible(&archive, summary(None, "mimo"), &later()).all_time.totals.tokens, 100);
}

#[test]
fn alias_observations_choose_the_newest_whole_period_including_zero_in_either_order() {
    for zero in [false, true] {
        let mut a = SessionArchive::default();
        capture_summary(&mut a, ScanKind::Full, &summary(Some(100), "mimo"), &at());
        let old = a.sessions["mimo:one"].clone();
        let mut b = SessionArchive::default();
        capture_summary(&mut b, ScanKind::Full, &summary(Some(if zero { 0 } else { 20 }), "mimo"), &later());
        let recent = b.sessions["mimo:one"].clone();
        for reverse in [false, true] {
            let mut rows = [("micode:one", &old), ("mimo:one", &recent)];
            if reverse {
                rows.reverse();
            }
            // Literal map (the stored keys) and the normalized load path.
            let literal = SessionArchive {
                sessions: rows.iter().map(|(k, e)| (k.to_string(), (*e).clone())).collect(),
                ..Default::default()
            };
            let json = json!({ "sessions": rows.iter().map(|(k, e)| (k.to_string(), entry_to_json(e))).collect::<Map<_, _>>() });
            for archive in [literal, SessionArchive::from_json(&json)] {
                let shown = visible(&archive, summary(None, "mimo"), &later());
                assert_eq!(shown.all_time.totals.tokens, if zero { 0 } else { 20 });
                assert!((shown.all_time.totals.cost_usd - if zero { 0.0 } else { 0.2 }).abs() < 1e-9);
            }
        }
    }
}

#[test]
fn day_and_month_windows_expire_while_all_time_stays() {
    let mut archive = SessionArchive::default();
    let eve = Stamp::new(AT_MS, "2026-08-31");
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "codex"), &eve);
    let next = Stamp::new(AT_MS + 120_000, "2026-09-01");
    let mut changes = Changes::default();
    archive.prune(&next, &mut changes);
    assert!(changes.changed.contains("codex:one"));
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Today), None);
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Month), None);
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::AllTime), Some(100));
    // The ended Today is the session's retained day.
    assert_eq!(archive.sessions["codex:one"].days["2026-08-31"].session.totals.tokens, 100);
    // A stale writer cannot restore the expired periods.
    capture_summary(
        &mut archive,
        ScanKind::Full,
        &summary(Some(125), "codex"),
        &Stamp::new(AT_MS + 60_000, "2026-08-31"),
    );
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Today), None);
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Month), None);
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::AllTime), Some(125));
}

#[test]
fn a_month_refresh_does_not_make_an_old_today_apply_to_a_new_day() {
    let mut archive = SessionArchive::default();
    let day1 = Stamp::new(AT_MS, "2026-07-09");
    capture_summary(&mut archive, ScanKind::Partial, &summary(Some(100), "claude"), &day1);
    let day2 = Stamp::new(AT_MS + 86_400_000, "2026-07-10");
    let month = one(Some(150), "claude");
    archive.capture(&ScanRecord { month: Some(&month), ..ScanRecord::new(ScanKind::Partial) }, &day2);
    let shown = visible(&archive, summary(None, "claude"), &day2);
    assert_eq!(shown.today.totals.tokens, 0);
    assert_eq!(shown.month.totals.tokens, 150);
    // Without pruning, a stale Today window still never applies on another day.
    let mut stale = SessionArchive::default();
    capture_summary(&mut stale, ScanKind::Partial, &summary(Some(100), "claude"), &day1);
    assert_eq!(visible(&stale, summary(None, "claude"), &day2).today.totals.tokens, 0);
}

#[test]
fn an_older_capture_cannot_overwrite_a_newer_snapshot() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "codex"), &at());
    let newer = one(Some(150), "codex");
    archive
        .capture(&ScanRecord { all_time: Some(&newer), ..ScanRecord::new(ScanKind::Partial) }, &at().plus_ms(120_000));
    let older = one(Some(125), "codex");
    let changes = archive
        .capture(&ScanRecord { all_time: Some(&older), ..ScanRecord::new(ScanKind::Partial) }, &at().plus_ms(60_000));
    assert!(changes.is_empty());
    let entry = &archive.sessions["codex:one"];
    assert_eq!(entry.period(PeriodKind::AllTime).unwrap().totals.tokens, 150);
    assert_eq!(entry.window(PeriodKind::AllTime).unwrap().captured_ms, AT_MS + 120_000);
}

#[test]
fn confirmed_zeros_reject_a_delayed_capture() {
    let minute = |m: i64| at().plus_ms(m * 60_000);
    let mut archive = SessionArchive::default();
    let initial = summary(Some(500), "codex");
    capture_summary(&mut archive, ScanKind::Full, &initial, &minute(0));
    let zero = UsageSummary {
        today: Period::default(),
        month: Period::default(),
        all_time: initial.all_time.clone(),
        ..Default::default()
    };
    capture_summary(&mut archive, ScanKind::Full, &zero, &minute(1));
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Today), Some(0));
    let confirmed = capture_summary(&mut archive, ScanKind::Full, &zero, &minute(3));
    assert!(confirmed.changed.is_empty());
    assert_eq!(confirmed.confirmed_zero.iter().collect::<Vec<_>>(), ["codex:one"]);
    // Confirming again at the same instant writes nothing.
    assert!(capture_summary(&mut archive, ScanKind::Full, &zero, &minute(3)).is_empty());
    let late = one(Some(200), "codex");
    let scan = ScanRecord { today: Some(&late), month: Some(&late), ..ScanRecord::new(ScanKind::Partial) };
    archive.capture(&scan, &minute(2));
    let archive_r = reload(&archive);
    for k in [PeriodKind::Today, PeriodKind::Month] {
        assert_eq!(tokens(&archive_r, "codex:one", k), Some(0));
        assert_eq!(archive_r.sessions["codex:one"].window(k).unwrap().captured_ms, minute(3).ms);
    }
    assert_eq!(tokens(&archive_r, "codex:one", PeriodKind::AllTime), Some(500));
    let newer = one(Some(300), "codex");
    archive.capture(
        &ScanRecord { today: Some(&newer), month: Some(&newer), ..ScanRecord::new(ScanKind::Partial) },
        &minute(4),
    );
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Today), Some(300));
    assert_eq!(tokens(&archive, "codex:one", PeriodKind::Month), Some(300));
}

#[test]
fn capture_does_not_churn_when_session_data_is_unchanged() {
    let mut archive = SessionArchive::default();
    let s = summary(Some(100), "claude");
    capture_summary(&mut archive, ScanKind::Full, &s, &at());
    let mut reloaded = reload(&archive);
    assert!(capture_summary(&mut reloaded, ScanKind::Full, &s, &later()).is_empty());
    assert_eq!(reloaded.sessions["claude:one"].captured_ms, AT_MS);
}

#[test]
fn replay_never_invents_a_period_the_preview_omitted() {
    let mut archive = SessionArchive::default();
    capture_summary(&mut archive, ScanKind::Full, &summary(Some(100), "claude"), &at());
    let mut today = Period::default();
    let projection = archive.project(ProjectTarget { today: Some(&mut today), ..Default::default() }, &later());
    assert_eq!(today.totals.tokens, 100);
    assert!(projection.today.contains("claude:one"));
    assert!(projection.all_time.is_empty());
}

#[test]
fn multi_model_sessions_replay_their_observed_model_components() {
    let mut s = session("claude", "mm", 0);
    s.totals = Totals { tokens: 100, cost_usd: 1.0, cache_read: 60, cache_write: 0, output: 20, unpriced: 0 };
    s.models.insert("a".into(), Totals { tokens: 70, cache_read: 50, output: 10, cost_usd: 0.7, ..Default::default() });
    s.models.insert("b".into(), Totals { tokens: 30, cache_read: 10, output: 10, cost_usd: 0.3, ..Default::default() });
    let p = period(std::slice::from_ref(&s));
    let mut archive = SessionArchive::default();
    archive.capture(&ScanRecord { all_time: Some(&p), ..ScanRecord::new(ScanKind::Partial) }, &at());
    let archive = reload(&archive);
    let mut target = Period::default();
    archive.project(ProjectTarget { all_time: Some(&mut target), ..Default::default() }, &later());
    assert_eq!(target.models["a"].cache_read, 50);
    assert_eq!(target.models["b"].output, 10);
    assert_eq!(target.totals.cache_read, 60);
}

#[test]
fn cursor_rows_archive_as_grok() {
    // Cursor merged into Grok (user decision): a Cursor row (even a legacy
    // CSV one) is archived under Grok, so no legacy Cursor link applies.
    let legacy = "cursor-acct-2026-11-01T10:00:00";
    let mut archive = SessionArchive::default();
    let s = UsageSummary { all_time: period(&[session("cursor", legacy, 100)]), ..Default::default() };
    capture_summary(&mut archive, ScanKind::Partial, &s, &at());
    assert!(archive.sessions.contains_key(&format!("grok:{legacy}")));
    assert!(!archive.sessions.keys().any(|k| k.starts_with("cursor:")));
    let changes = archive.link_legacy_cursor(&|_, _| vec!["conv".into()]);
    assert!(changes.changed.is_empty());
    assert_eq!(visible(&archive, UsageSummary::default(), &later()).all_time.clients["grok"].tokens, 100);
}

#[test]
fn provider_guards_and_pi_split() {
    let mut archive = SessionArchive::default();
    let s = UsageSummary {
        all_time: period(&[
            session("reasonix", "r1", 10),
            session("proma", "abc@0123456789ab", 20),
            session("pi", "shared", 30),
            session("pi", "gone", 7),
        ]),
        ..Default::default()
    };
    capture_summary(&mut archive, ScanKind::Partial, &s, &at());
    assert!(!archive.sessions.keys().any(|k| k.starts_with("reasonix:")));
    for e in archive.sessions.values_mut() {
        e.client_identity_generation = None; // pre-split rows
    }
    // Live omp copy of the same session id: the merged pi row is skipped;
    // proma fork-era rows are retained but never replayed.
    let live = UsageSummary { all_time: period(&[session("omp", "shared", 31)]), ..Default::default() };
    let out = visible(&archive, live, &later());
    assert_eq!(out.all_time.totals.tokens, 31 + 7);
    assert!(archive.sessions.contains_key("proma:abc@0123456789ab"));
    // Fork candidates: the pre-split row the scan reports under neither id.
    let all_time = period(&[session("omp", "shared", 31)]);
    assert_eq!(archive.legacy_pi_fork_candidates(&all_time, i64::MAX), vec!["gone".to_string()]);
    archive.set_pi_fork_parents(&BTreeMap::from([("gone".into(), "omp:shared".into())]));
    let reloaded = reload(&archive);
    assert_eq!(reloaded.sessions["pi:gone"].superseded_by.as_deref(), Some("omp:shared"));
    // A live All Time observation relabels the pre-split row.
    let pi_live = UsageSummary { all_time: period(&[session("pi", "gone", 8)]), ..Default::default() };
    capture_summary(&mut archive, ScanKind::Partial, &pi_live, &later());
    assert_eq!(archive.sessions["pi:gone"].client_identity_generation, Some(CLIENT_IDENTITY_GENERATION));
    assert_eq!(archive.sessions["pi:gone"].superseded_by, None);
}

// --- Native ranges (sessionDayArchive.test.js) ------------------------------

const TODAY: &str = "2026-11-24";

fn now() -> Stamp {
    Stamp::new(iso_to_ms("2026-11-24T12:00:00Z").unwrap(), TODAY)
}

fn day(offset: i64) -> String {
    day_key_add_days(TODAY, -offset)
}

fn row(id: &str, tokens: u64) -> Session {
    let mut s = session("claude", id, tokens);
    s.models = BTreeMap::from([(
        "claude-sonnet-4-5".to_string(),
        Totals { tokens, cost_usd: tokens as f64 / 100.0, ..Default::default() },
    )]);
    s
}

fn with(mut s: Session, title: &str, project: &str, label: &str) -> Session {
    s.title = title.into();
    s.project_key = project.into();
    s.project_label = label.into();
    s
}

fn full_tick(archive: &mut SessionArchive, all_time: Period, days: BTreeMap<String, Period>, at: &Stamp) -> Changes {
    let empty = Period::default();
    let scan = ScanRecord {
        today: Some(&empty),
        month: Some(&empty),
        all_time: Some(&all_time),
        native_range_days: Some(&days),
        ..ScanRecord::new(ScanKind::Full)
    };
    archive.capture(&scan, at)
}

fn days(pairs: Vec<(String, Period)>) -> BTreeMap<String, Period> {
    pairs.into_iter().collect()
}

fn last7(archive: &SessionArchive, live: &[Session], at: &Stamp) -> (Period, BTreeSet<String>) {
    let mut p = period(live);
    let mut ranges = [RangeTarget::new(day_key_add_days(&at.day, -6), at.day.clone(), &mut p)];
    archive.project_ranges(&mut ranges, None, at);
    let archived = std::mem::take(&mut ranges[0].archived);
    (p, archived)
}

#[test]
fn a_full_tick_keeps_each_past_day_of_every_scanned_session() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[with(row("kept", 30), "Kept session", "", "")]),
        days(vec![(day(1), period(&[row("kept", 10)])), (day(3), period(&[row("kept", 20)]))]),
        &now(),
    );
    let entry = &archive.sessions["claude:kept"];
    assert_eq!(entry.days.keys().cloned().collect::<Vec<_>>(), [day(3), day(1)]);
    assert_eq!(entry.days[&day(1)].session.totals.tokens, 10);
    assert_eq!(reload(&archive).sessions["claude:kept"].days[&day(3)].session.totals.tokens, 20);
}

#[test]
fn a_range_adds_back_a_gone_session_from_its_days_in_range_only() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[with(row("gone", 1000), "Deleted transcript", "p1", "Project")]),
        days(vec![(day(2), period(&[row("gone", 40)])), (day(10), period(&[row("gone", 900)]))]),
        &now(),
    );
    let (range, archived) = last7(&archive, &[row("live", 5)], &now());
    let restored = &range.sessions["claude:gone"];
    assert_eq!(restored.totals.tokens, 40);
    assert!(archived.contains("claude:gone"));
    assert_eq!(restored.title, "Deleted transcript");
    assert_eq!(restored.project_key, "p1");
    assert_eq!(range.totals.tokens, 45);
    assert_eq!(range.clients["claude"].tokens, 45);
}

#[test]
fn a_session_the_range_still_lists_keeps_its_scanned_row() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("live", 100)]), days(vec![(day(1), period(&[row("live", 60)]))]), &now());
    let (range, archived) = last7(&archive, &[row("live", 7)], &now());
    assert_eq!(range.totals.tokens, 7);
    assert!(archived.is_empty());
}

#[test]
fn a_live_session_no_longer_reported_on_a_day_loses_that_day() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[row("moved", 50)]),
        days(vec![(day(1), period(&[row("moved", 20)])), (day(2), period(&[row("moved", 30)]))]),
        &now(),
    );
    full_tick(
        &mut archive,
        period(&[row("moved", 50)]),
        days(vec![(day(1), period(&[row("moved", 50)])), (day(2), Period::default())]),
        &now().plus_ms(60_000),
    );
    let entry = &archive.sessions["claude:moved"];
    assert_eq!(entry.days.keys().cloned().collect::<Vec<_>>(), [day(1)]);
    assert_eq!(entry.days[&day(1)].session.totals.tokens, 50);
}

#[test]
fn a_session_missing_from_the_whole_scan_keeps_its_days() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("gone", 20)]), days(vec![(day(1), period(&[row("gone", 20)]))]), &now());
    full_tick(&mut archive, Period::default(), days(vec![(day(1), Period::default())]), &now().plus_ms(60_000));
    assert_eq!(archive.sessions["claude:gone"].days[&day(1)].session.totals.tokens, 20);
}

#[test]
fn an_older_capture_never_replaces_a_newer_day() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[row("s", 9)]),
        days(vec![(day(1), period(&[row("s", 9)]))]),
        &now().plus_ms(60_000),
    );
    full_tick(&mut archive, period(&[row("s", 4)]), days(vec![(day(1), period(&[row("s", 4)]))]), &now());
    assert_eq!(archive.sessions["claude:s"].days[&day(1)].session.totals.tokens, 9);
}

#[test]
fn the_31_day_archive_prunes_only_days_outside_the_daily_window() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[row("s", 35)]),
        days(vec![
            (day(30), period(&[row("s", 5)])),
            (day(29), period(&[row("s", 10)])),
            (day(1), period(&[row("s", 20)])),
            (day(31), period(&[row("s", 99)])),
        ]),
        &now(),
    );
    assert_eq!(archive.sessions["claude:s"].days.keys().cloned().collect::<Vec<_>>(), [day(30), day(29), day(1)]);
    let tomorrow = Stamp::new(now().ms + 86_400_000, "2026-11-25");
    archive.prune(&tomorrow, &mut Changes::default());
    assert_eq!(archive.sessions["claude:s"].days.keys().cloned().collect::<Vec<_>>(), [day(29), day(1)]);
}

#[test]
fn watch_ticks_without_past_days_leave_the_retained_days_alone() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("s", 30)]), days(vec![(day(1), period(&[row("s", 30)]))]), &now());
    let other = period(&[row("other", 1)]);
    let s = UsageSummary { today: other.clone(), month: other.clone(), all_time: other, ..Default::default() };
    capture_summary(&mut archive, ScanKind::Watch, &s, &now().plus_ms(60_000));
    assert_eq!(archive.sessions["claude:s"].days[&day(1)].session.totals.tokens, 30);
}

#[test]
fn a_today_that_ends_becomes_a_retained_day() {
    let mut archive = SessionArchive::default();
    let p = period(&[row("same-day", 10)]);
    let s = UsageSummary { today: p.clone(), month: p.clone(), all_time: p, ..Default::default() };
    capture_summary(&mut archive, ScanKind::Watch, &s, &now());
    let tomorrow = Stamp::new(now().ms + 86_400_000, "2026-11-25");
    archive.prune(&tomorrow, &mut Changes::default());
    assert!(archive.sessions["claude:same-day"].period(PeriodKind::Today).is_none());
    let (range, _) = last7(&archive, &[], &tomorrow);
    assert_eq!(range.sessions["claude:same-day"].totals.tokens, 10);
}

#[test]
fn an_archived_subagent_keeps_its_own_parent_link() {
    let child = |id: &str, t3: bool| {
        let mut s = row(id, 40);
        s.meta.parent_session_id = "root".into();
        s.meta.t3_parent_link = t3;
        s
    };
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[row("root", 100), child("kid", false), child("t3-kid", true)]),
        // The day was captured before the link was known.
        days(vec![(day(1), period(&[row("kid", 40)]))]),
        &now(),
    );
    let archive = reload(&archive);
    let shown = visible(&archive, UsageSummary::default(), &now());
    let parent = |p: &Period, key: &str| p.sessions[key].meta.parent_session_id.clone();
    assert_eq!(parent(&shown.all_time, "claude:kid"), "root");
    assert_eq!(parent(&shown.all_time, "claude:root"), "");
    assert_eq!(parent(&shown.all_time, "claude:t3-kid"), "", "T3 can revoke its links");
    let (range, _) = last7(&archive, &[], &now());
    assert_eq!(parent(&range, "claude:kid"), "root");
}

#[test]
fn a_restored_range_row_takes_the_title_and_project_of_all_time() {
    let mut archive = SessionArchive::default();
    full_tick(
        &mut archive,
        period(&[with(row("renamed", 50), "Renamed in T3", "p1", "Right project")]),
        days(vec![(day(1), period(&[with(row("renamed", 50), "Transcript title", "p0", "Raw project")]))]),
        &now(),
    );
    let (range, _) = last7(&archive, &[], &now());
    let restored = &range.sessions["claude:renamed"];
    assert_eq!(restored.title, "Renamed in T3");
    assert_eq!(restored.project_key, "p1");
    assert_eq!(restored.project_label, "Right project");
}

#[test]
fn a_client_that_is_no_longer_tracked_does_not_fill_the_ranges() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("gone", 40)]), days(vec![(day(1), period(&[row("gone", 40)]))]), &now());
    for (clients, expected) in [(vec!["codex"], None), (vec!["claude", "codex"], Some(40))] {
        let tracked: BTreeSet<String> = clients.into_iter().map(String::from).collect();
        let mut p = Period::default();
        let mut ranges = [RangeTarget::new(day(6), TODAY, &mut p)];
        archive.project_ranges(&mut ranges, Some(&tracked), &now());
        assert_eq!(p.sessions.get("claude:gone").map(|s| s.totals.tokens), expected);
    }
}

#[test]
fn a_day_the_scan_still_reports_for_a_source_archived_session_is_kept() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("ledger", 20)]), days(vec![(day(1), period(&[row("ledger", 20)]))]), &now());
    let all_time = period(&[row("ledger", 25)]);
    let d = days(vec![(day(1), period(&[row("ledger", 25)]))]);
    let empty = Period::default();
    let scan = ScanRecord {
        today: Some(&empty),
        month: Some(&empty),
        all_time: Some(&all_time),
        native_range_days: Some(&d),
        source_archived_keys: BTreeSet::from(["claude:ledger".to_string()]),
        ..ScanRecord::new(ScanKind::Full)
    };
    archive.capture(&scan, &now().plus_ms(60_000));
    let entry = &archive.sessions["claude:ledger"];
    assert_eq!(entry.days[&day(1)].session.totals.tokens, 20);
    assert_eq!(entry.period(PeriodKind::AllTime).unwrap().totals.tokens, 20);
}

#[test]
fn a_released_alias_beside_its_canonical_row_restores_only_the_newest_in_a_range() {
    let entry = |client: &str, tokens: u64, captured: i64| {
        let mut e = Entry::new(client, "abc", &Stamp::new(captured, TODAY));
        e.set_period(
            PeriodKind::Today,
            session(client, "abc", tokens),
            Window { captured_ms: captured, day: Some(TODAY.into()), month: None },
        );
        e
    };
    let archive = SessionArchive {
        sessions: BTreeMap::from([
            ("micode:abc".to_string(), entry("micode", 100, now().ms - 60_000)),
            ("mimo:abc".to_string(), entry("mimo", 150, now().ms)),
        ]),
        ..Default::default()
    };
    let (range, _) = last7(&archive, &[], &now());
    assert_eq!(range.sessions.len(), 1);
    assert_eq!(range.sessions["mimo:abc"].totals.tokens, 150);
}

#[test]
fn yesterday_restores_from_its_one_retained_day_never_from_today() {
    let mut archive = SessionArchive::default();
    full_tick(&mut archive, period(&[row("gone", 70)]), days(vec![(day(1), period(&[row("gone", 30)]))]), &now());
    let s = UsageSummary {
        today: period(&[row("gone", 40)]),
        month: period(&[row("gone", 70)]),
        all_time: period(&[row("gone", 70)]),
        ..Default::default()
    };
    capture_summary(&mut archive, ScanKind::Watch, &s, &now());
    let (mut yesterday, mut week) = (Period::default(), Period::default());
    let mut ranges = [RangeTarget::new(day(1), day(1), &mut yesterday), RangeTarget::new(day(6), TODAY, &mut week)];
    archive.project_ranges(&mut ranges, None, &now());
    assert_eq!(yesterday.sessions["claude:gone"].totals.tokens, 30);
    assert_eq!(week.sessions["claude:gone"].totals.tokens, 70);
}
