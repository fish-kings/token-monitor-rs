//! Demo usage shown when no scanner is available. Client totals and costs
//! match the upstream README's Tools view screenshot (MONTH) so the two can be
//! compared side by side; Claude's cache/output split is the screenshot's too.
//! The other splits, the model names and the Today/All Time scaling are
//! illustrative.

use crate::UsageSummary;
use crate::usage::{Period, Session, Totals};

/// `(client, tokens, cost, cache_read, output, top model)`
const MONTH: &[(&str, u64, f64, u64, u64, &str)] = &[
    ("claude", 5_899_810_962, 11596.65, 5_191_833_650, 294_990_550, "claude-fable-5-2"),
    ("codex", 4_149_760_054, 3053.55, 3_734_784_048, 124_492_801, "gpt-6.2-astra"),
    ("antigravity", 2_706_490_597, 2143.54, 2_327_581_913, 81_194_717, "gemini-4-neon"),
    ("grok", 1_383_268_511, 896.35, 1_175_778_234, 41_498_055, "cursor-auto"),
    ("opencode", 591_415_924, 194.17, 508_617_694, 17_742_477, "deepseek-v4.1-flash"),
    ("kimi", 467_067_040, 201.78, 401_677_654, 14_012_011, "kimi-k3"),
    ("copilot", 451_069_011, 237.72, 387_919_349, 13_532_070, "claude-sonnet-5"),
    ("amp", 99_366_459, 107.31, 85_455_154, 2_980_993, "claude-sonnet-5"),
];

fn period(scale: f64) -> Period {
    let mut p = Period::default();
    for &(client, tokens, cost, cache_read, output, model) in MONTH {
        let s = |v: u64| (v as f64 * scale).round() as u64;
        let totals = Totals {
            tokens: s(tokens),
            cost_usd: cost * scale,
            cache_read: s(cache_read),
            output: s(output),
            ..Default::default()
        };
        p.totals.tokens += totals.tokens;
        p.totals.cost_usd += totals.cost_usd;
        p.totals.cache_read += totals.cache_read;
        p.totals.output += totals.output;
        p.client_models.entry(client.into()).or_default().insert(model.into(), totals.clone());
        let m = p.models.entry(model.into()).or_default();
        m.tokens += totals.tokens;
        m.cost_usd += totals.cost_usd;
        m.cache_read += totals.cache_read;
        m.output += totals.output;
        p.clients.insert(client.into(), totals);
    }
    p
}

pub fn summary() -> UsageSummary {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    summary_at(now_ms)
}

// ---------------------------------------------------------------- sessions

/// `(client, session id, title, project, model, tokens, cost, calls,
/// cache-hit %, tok/s, minutes ago)`. The first rows match the upstream
/// Sessions screenshot (DAY); the rest fill Month and All Time.
type DemoSession = (&'static str, &'static str, &'static str, &'static str, &'static str, u64, f64, u64, u64, u64, i64);

const DAY_MINUTES: i64 = 24 * 60;

const SESSIONS: &[DemoSession] = &[
    (
        "claude",
        "329ae81f-4df1-4631-a8ce-4095bd74bc1b",
        "Migrate checkout to server actions",
        "checkout-web",
        "claude-fable-5-2",
        237_936_685,
        513.94,
        85,
        93,
        141,
        0,
    ),
    (
        "codex",
        "rollout-2026-12-18T19-12-04-0199b2c4-5e1f-7a20-9c3d-4b5a6f7e8d90",
        "Fix checkout snapshot tests",
        "checkout-web",
        "gpt-6.2-astra",
        208_314_469,
        187.50,
        84,
        92,
        105,
        1,
    ),
    (
        "antigravity",
        "286da724-0180-4ada-aa9c-4ed4c5be9f9a",
        "Profile Android cold starts",
        "android-app",
        "gemini-4-neon",
        106_817_254,
        84.60,
        40,
        93,
        77,
        2,
    ),
    (
        "grok",
        "0193f7b4-cd5d-71d3-a385-afdc7f2cc583",
        "Audit warehouse schema",
        "warehouse",
        "grok-4.7",
        54_222_300,
        35.14,
        19,
        93,
        44,
        3,
    ),
    (
        "opencode",
        "ses_4b6942587b49784285dae29282",
        "Verify checkout rollback",
        "checkout-web",
        "deepseek-v4.1-flash",
        30_476_257,
        10.97,
        11,
        93,
        25,
        14,
    ),
    (
        "claude",
        "4f9fbdae-1a90-47b0-a8ef-8e7a23c18bdf",
        "Refactor billing calendar state",
        "billing",
        "claude-sonnet-5",
        84_200_000,
        92.40,
        38,
        92,
        73,
        18,
    ),
    (
        "codex",
        "rollout-2026-12-18T18-47-26-4c90089e-44dd-7a95-a0f5-92a98eaacf9a",
        "Optimize SQLite archive replay",
        "token-monitor",
        "gpt-6.2-astra",
        97_872_000,
        88.10,
        52,
        91,
        96,
        26,
    ),
    (
        "kimi",
        "99a9af4a-32d0-4884-ae7b-8f641fefc500",
        "",
        "token-monitor-rs",
        "kimi-k3",
        12_400_000,
        5.10,
        60,
        86,
        38,
        41,
    ),
    ("copilot", "c6653611-4690-4998-afed-15f521dc211e", "", "", "claude-sonnet-5", 8_013_500, 4.22, 23, 88, 0, 95),
    (
        "amp",
        "T-c4ee37f4-ce4c-4b44-aaa6-9231edcd9eb6",
        "Draft release notes",
        "token-monitor",
        "claude-sonnet-5",
        2_104_000,
        2.31,
        9,
        84,
        52,
        180,
    ),
    // Earlier this month.
    (
        "claude",
        "73d0b8b6-7576-4ba8-a1fd-1498b12b19c4",
        "Port the sessions view to GPUI",
        "token-monitor-rs",
        "claude-fable-5-2",
        412_880_310,
        802.17,
        164,
        94,
        132,
        DAY_MINUTES + 75,
    ),
    // Today's session of the same title goes on with this one.
    (
        "claude",
        "b15493af-8887-4a31-abf7-5657f7776705",
        "Refactor billing calendar state",
        "billing",
        "claude-sonnet-5",
        52_640_000,
        57.80,
        31,
        91,
        74,
        DAY_MINUTES + 260,
    ),
    (
        "codex",
        "rollout-2026-12-16T09-41-55-0199a8e1-2b3c-7d4e-8f50-61728394a5b6",
        "Harden collector retries",
        "token-monitor",
        "gpt-6.2-astra",
        296_402_118,
        241.35,
        120,
        92,
        110,
        2 * DAY_MINUTES + 310,
    ),
    (
        "antigravity",
        "df530a54-b4a7-4782-a092-ada02c726e39",
        "Trace gesture jank on Pixel",
        "android-app",
        "gemini-4-neon",
        188_220_904,
        151.02,
        71,
        91,
        69,
        3 * DAY_MINUTES + 40,
    ),
    (
        "grok",
        "0193e0cd-e3bc-7ca2-a914-2c44ca1b1d74",
        "",
        "warehouse",
        "cursor-auto",
        96_115_300,
        61.80,
        44,
        89,
        0,
        4 * DAY_MINUTES + 500,
    ),
    (
        "opencode",
        "ses_05ff68d36cac484feb5a6c1df0",
        "Batch CSV export",
        "billing",
        "deepseek-v4.1-flash",
        61_930_441,
        21.40,
        27,
        92,
        31,
        5 * DAY_MINUTES + 120,
    ),
    (
        "kimi",
        "0f4f3be8-4687-4c32-aa24-cd4ff2a2b166",
        "Summarize incident timeline",
        "",
        "kimi-k3",
        33_870_002,
        14.61,
        18,
        87,
        41,
        6 * DAY_MINUTES + 15,
    ),
    (
        "copilot",
        "12a04a05-bc89-407b-adc5-67fdf6cb51fb",
        "",
        "android-app",
        "claude-sonnet-5",
        21_660_880,
        11.42,
        35,
        90,
        0,
        8 * DAY_MINUTES + 60,
    ),
    (
        "claude",
        "fc9161cf-71b1-48dd-af71-a971bcd46726",
        "Retry billing webhooks",
        "billing",
        "claude-sonnet-5",
        140_552_000,
        151.60,
        66,
        93,
        70,
        9 * DAY_MINUTES + 200,
    ),
    // Older (All Time only).
    (
        "claude",
        "b22348fc-3647-487d-a3de-1dee64f07726",
        "Initial widget shell",
        "token-monitor",
        "claude-fable-5-2",
        690_402_377,
        1311.20,
        240,
        94,
        120,
        45 * DAY_MINUTES,
    ),
    (
        "codex",
        "rollout-2026-09-02T14-03-11-01989f00-aaaa-7bbb-8ccc-0d1e2f3a4b5c",
        "Tokscale report parser",
        "token-monitor",
        "gpt-6.2-astra",
        355_000_210,
        280.44,
        131,
        91,
        99,
        107 * DAY_MINUTES,
    ),
    (
        "antigravity",
        "b2ea9ac3-22fa-4f26-a123-43816fcf0c26",
        "Android onboarding flow",
        "android-app",
        "gemini-4-neon",
        244_810_905,
        190.70,
        90,
        90,
        72,
        140 * DAY_MINUTES,
    ),
    (
        "opencode",
        "ses_9703bdddfcb77a6df86c7f693f",
        "SQLite WAL tuning",
        "warehouse",
        "deepseek-v4.1-flash",
        80_310_007,
        26.11,
        30,
        92,
        28,
        201 * DAY_MINUTES,
    ),
];

/// Claude subagents of the first session (`parentSessionId`), so the
/// Sessions list and the Dashboard show a subagent group.
const SUBAGENTS: &[DemoSession] = &[
    (
        "claude",
        "agent-7f3a9c21",
        "Map checkout routes to server actions",
        "checkout-web",
        "claude-fable-5-2",
        18_402_311,
        31.62,
        14,
        91,
        152,
        0,
    ),
    (
        "claude",
        "agent-b81e04d6",
        "Review form error handling",
        "checkout-web",
        "claude-sonnet-5",
        6_915_740,
        7.48,
        9,
        88,
        118,
        3,
    ),
];

/// The session the [`SUBAGENTS`] belong to.
const SUBAGENT_PARENT: &str = "329ae81f-4df1-4631-a8ce-4095bd74bc1b";

/// Demo sessions with subagents counted inside them, and how many
/// ([`SessionMeta::nested_subagents`](crate::sessions::SessionMeta)): what
/// their Details list beside the [`SUBAGENTS`].
const NESTED_SUBAGENTS: &[(&str, u32)] = &[(SUBAGENT_PARENT, 1), ("4f9fbdae-1a90-47b0-a8ef-8e7a23c18bdf", 2)];

/// Sessions that used a second model: `(session id, the second model, its
/// share in percent, the model used last)`. No last model is what is left of
/// a session whose tool never said which one it was.
const SECOND_MODELS: &[(&str, &str, u64, Option<&str>)] = &[
    (SUBAGENT_PARENT, "claude-sonnet-5", 18, Some("claude-fable-5-2")),
    ("agent-b81e04d6", "claude-haiku-5", 30, Some("claude-haiku-5")),
    ("ses_4b6942587b49784285dae29282", "kimi-k3", 36, Some("kimi-k3")),
    ("c6653611-4690-4998-afed-15f521dc211e", "gpt-6.2-astra", 12, None),
    ("T-c4ee37f4-ce4c-4b44-aaa6-9231edcd9eb6", "gpt-6.2-astra", 41, None),
];

fn demo_session(row: &DemoSession, now_ms: i64) -> Session {
    let &(client, id, title, project, model, tokens, cost, calls, cache, rate, ago) = row;
    let output = tokens / 80;
    let totals =
        Totals { tokens, cost_usd: cost, cache_read: (tokens - output) * cache / 100, output, ..Default::default() };
    let last = now_ms - ago * 60_000;
    let mut session = Session {
        client: client.into(),
        session_id: id.into(),
        title: title.into(),
        project_key: project.into(),
        project_label: project.into(),
        project_path: if project.is_empty() { String::new() } else { format!("/Users/demo/Projects/{project}") },
        totals: totals.clone(),
        message_count: calls,
        first_active_ms: Some(last - (calls as i64) * 45_000),
        last_active_ms: Some(last),
        timed_output_tokens: if rate > 0 { output } else { 0 },
        timed_duration_ms: (output * 1000).checked_div(rate).unwrap_or(0),
        ..Default::default()
    };
    session.meta.nested_subagents = NESTED_SUBAGENTS.iter().find(|nested| nested.0 == id).map_or(0, |nested| nested.1);
    match SECOND_MODELS.iter().find(|second| second.0 == id) {
        Some(&(_, second, percent, latest)) => {
            let part = share(&totals, percent);
            session.models.insert(model.into(), less(&totals, &part));
            session.models.insert(second.into(), part);
            session.meta.latest_model = latest.map(Into::into);
        }
        None => {
            session.models.insert(model.into(), totals);
        }
    }
    session
}

/// `percent` of what a demo session used.
fn share(totals: &Totals, percent: u64) -> Totals {
    let of = |v: u64| v * percent / 100;
    Totals {
        tokens: of(totals.tokens),
        cost_usd: totals.cost_usd * percent as f64 / 100.,
        cache_read: of(totals.cache_read),
        output: of(totals.output),
        ..Default::default()
    }
}

/// `totals` without `part`.
fn less(totals: &Totals, part: &Totals) -> Totals {
    Totals {
        tokens: totals.tokens - part.tokens,
        cost_usd: totals.cost_usd - part.cost_usd,
        cache_read: totals.cache_read - part.cache_read,
        output: totals.output - part.output,
        ..Default::default()
    }
}

/// Adds the demo sessions active in each period: Today, this calendar month
/// (local time is approximated by UTC here) and everything for All Time.
fn add_sessions(summary: &mut UsageSummary, now_ms: i64) {
    let day_of_month = crate::sessions::civil_from_days(now_ms.div_euclid(86_400_000)).2 as i64;
    let minutes_today = now_ms.div_euclid(60_000).rem_euclid(DAY_MINUTES);
    let subagents = SUBAGENTS.iter().map(|row| {
        let mut session = demo_session(row, now_ms);
        session.meta.parent_session_id = SUBAGENT_PARENT.into();
        (row, session)
    });
    for (row, session) in SESSIONS.iter().map(|row| (row, demo_session(row, now_ms))).chain(subagents) {
        let key = format!("{}:{}", session.client, session.session_id);
        let ago = row.10;
        if ago <= minutes_today {
            summary.today.sessions.insert(key.clone(), session.clone());
        }
        if ago <= minutes_today + (day_of_month - 1) * DAY_MINUTES {
            summary.month.sessions.insert(key.clone(), session.clone());
        }
        summary.all_time.sessions.insert(key, session);
    }
}

/// [`summary`] with demo sessions timed relative to `now_ms`.
pub fn summary_at(now_ms: i64) -> UsageSummary {
    let mut summary =
        UsageSummary { today: period(0.0764), month: period(1.0), all_time: period(3.42), ..Default::default() };
    add_sessions(&mut summary, now_ms);
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sessions::model_label;

    #[test]
    fn sessions_use_one_model_or_several() {
        let summary = summary_at(1_766_000_000_000);
        let sessions: Vec<&Session> = summary.all_time.sessions.values().collect();
        for (id, ..) in SECOND_MODELS {
            assert!(sessions.iter().any(|s| s.session_id == *id), "{id}");
        }
        // The models of a session add up to it.
        for s in &sessions {
            assert_eq!(s.models.values().map(|t| t.tokens).sum::<u64>(), s.totals.tokens, "{}", s.session_id);
        }
        let label = |id: &str| model_label(sessions.iter().find(|s| s.session_id == id).unwrap());
        assert_eq!(label(SUBAGENT_PARENT), "claude-fable-5-2 +1");
        assert_eq!(label("ses_4b6942587b49784285dae29282"), "kimi-k3 +1", "the last one, not the most used");
        assert_eq!(label("T-c4ee37f4-ce4c-4b44-aaa6-9231edcd9eb6"), "claude-sonnet-5 +1");
        assert_eq!(label("agent-7f3a9c21"), "claude-fable-5-2");
    }
}
