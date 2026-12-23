//! Dashboard snapshots through ratatui's `TestBackend`.

use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

use super::agent_view::AgentState;
use super::hub_view::HubState;
use super::kit::{Palette, set_palette};
use super::model::{self, Event};
use super::*;

const NOW: i64 = 1_767_268_800_000; // 2026-01-01T12:00:00Z

fn record() -> serde_json::Value {
    json!({
        "deviceId": "studio-mac",
        "periodWindows": {"today": {"key": "2026-01-01"}, "month": {"key": "2026-01"}},
        "today": {"totalTokens": 1_234_567, "costUsd": 3.21, "cacheReadTokens": 800_000, "cacheWriteTokens": 100_000, "outputTokens": 34_567,
                  "clients": {"claude": 900_000, "codex": 300_000, "opencode": 34_567},
                  "models": {"claude-opus-4-5": 800_000, "gpt-5": 300_000, "claude-sonnet-4-5": 134_567}},
        "month": {"totalTokens": 45_000_000, "costUsd": 120.5, "clients": {"claude": 45_000_000}, "models": {"claude-opus-4-5": 45_000_000}},
        "allTime": {"totalTokens": 900_000_000, "costUsd": 2400.0, "clients": {"claude": 900_000_000}, "models": {}},
        "history": {
            "daily": (0..30).map(|i| json!({"date": format!("2025-12-{:02}", i + 2), "tokens": (i * 37 % 11 + 1) * 100_000, "messages": 10, "activeTimeMs": 600_000})).collect::<Vec<_>>(),
            "monthly": [{"month": "2025-12", "tokens": 30_000_000}]
        }
    })
}

fn agent_state() -> AgentState {
    let rec = record();
    AgentState {
        device: "studio-mac".into(),
        host: "127.0.0.1:17321".into(),
        events: vec![
            Event {
                time: "12:00:05".into(),
                message: "Synced to Hub".into(),
                icon: Some("✓".into()),
                color: Some(kit::MINT.into()),
                dim: false,
            },
            Event {
                time: "12:00:01".into(),
                message: "Claude  +1,200 tokens".into(),
                icon: Some("↑".into()),
                ..Event::default()
            },
            Event::message("Starting local scan"),
        ],
        usage: Some(model::summarize(&rec, None)),
        limits: Some(vec![
            model::LimitRow {
                label: "Claude".into(),
                color: Some("#cc7c5e".into()),
                window: "5h".into(),
                left: 72.0,
                resets_at: Some(NOW + 3_600_000),
            },
            model::LimitRow {
                label: "Codex".into(),
                color: Some("#49a3b0".into()),
                window: "Weekly".into(),
                left: 8.0,
                resets_at: Some(NOW + 90_000_000),
            },
        ]),
        trend: model::trend(rec.get("history"), "2026-01-01", &rec),
        synced: Some("12:00:05".into()),
        ..AgentState::default()
    }
}

fn hub_state() -> HubState {
    let stats = json!({
        "devices": [
            {"deviceId": "studio-mac", "platform": "darwin-arm64", "osName": "macOS", "osVersion": "26.1", "agentVersion": "0.1.0",
             "receivedAt": "2026-01-01T11:59:00Z", "periods": {"today": {"totalTokens": 1_234_567, "costUsd": 3.2, "clients": {"claude": 1_234_567}}}},
            {"deviceId": "linux-box", "platform": "linux-x64", "stale": true, "receivedAt": "2026-01-01T08:00:00Z",
             "periods": {"today": {"totalTokens": 400_000, "costUsd": 1.0, "clients": {"codex": 400_000}}}}
        ],
        "periods": {"today": {"totalTokens": 1_634_567, "costUsd": 4.2, "clients": {"claude": 1_234_567, "codex": 400_000}}}
    });
    let snapshot = model::hub_snapshot(&stats, NOW);
    HubState {
        devices: snapshot.devices,
        periods: snapshot.periods,
        trend: snapshot.trend,
        events: vec![Event {
            time: "11:58:00".into(),
            message: "Hub started".into(),
            icon: Some("✓".into()),
            color: Some(kit::MINT.into()),
            dim: false,
        }],
        authenticated: true,
        address: "0.0.0.0:17321".into(),
        url: "http://192.168.1.5:17321".into(),
        combined: true,
    }
}

fn render(state: &mut AppState, w: u16, h: u16) -> String {
    let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
    terminal.draw(|f| draw(f, state, NOW)).unwrap();
    let buffer = terminal.backend().buffer().clone();
    let mut out = String::new();
    for y in 0..h {
        let mut line = String::new();
        for x in 0..w {
            line.push_str(buffer[(x, y)].symbol());
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

#[test]
fn agent_panels_snapshot() {
    set_palette(Palette::rich());
    let mut state = AppState { agent: agent_state(), ..AppState::default() };
    let screen = render(&mut state, 100, 34);
    if std::env::var_os("TM_SNAPSHOT").is_some() {
        println!("{screen}");
    }
    assert!(screen.contains("Σ Token Monitor"), "{screen}");
    assert!(screen.contains("● Synced 12:00"), "{screen}");
    assert!(screen.contains("╭─ Total tokens"), "{screen}");
    assert!(screen.contains("1,234,567"), "{screen}");
    assert!(screen.contains("Cache read"), "{screen}");
    assert!(screen.contains("╭─ AI Tools"), "{screen}");
    assert!(screen.contains("Claude Opus 4.5"), "{screen}");
    assert!(screen.contains("Last 30 days"), "{screen}");
    assert!(screen.contains("╭─ Limits"), "{screen}");
    assert!(screen.contains("studio-mac → 127.0.0.1:17321"), "{screen}");
    assert!(screen.contains("q quit"), "{screen}");
    // Each line fits the terminal.
    assert!(screen.lines().all(|l| unicode_width::UnicodeWidthStr::width(l) <= 100));
    // `b` drops the frame without moving the data.
    state.key(crossterm::event::KeyCode::Char('b'), crossterm::event::KeyModifiers::NONE);
    let unframed = render(&mut state, 100, 34);
    assert!(!unframed.contains('╭'));
    let row_of = |s: &str, needle: &str| s.lines().position(|l| l.contains(needle));
    assert_eq!(row_of(&screen, "1,234,567"), row_of(&unframed, "1,234,567"));
}

#[test]
fn agent_compact_and_tiny_layouts() {
    set_palette(Palette::rich());
    let mut state = AppState { agent: agent_state(), ..AppState::default() };
    let compact = render(&mut state, 50, 18);
    if std::env::var_os("TM_SNAPSHOT").is_some() {
        println!("{compact}");
    }
    assert!(compact.contains("Today  1,234,567 tokens"), "{compact}");
    assert!(compact.contains("Top models"), "{compact}");
    assert!(compact.contains("Recent activity"), "{compact}");
    let tiny = render(&mut state, 30, 6);
    assert!(tiny.contains("● Synced"), "{tiny}");
    assert!(tiny.contains("Resize to 38×9"), "{tiny}");
}

#[test]
fn hub_view_and_tab_switch() {
    set_palette(Palette::rich());
    let mut state = AppState { agent: agent_state(), hub: Some(hub_state()), show_hub: true, ..AppState::default() };
    let screen = render(&mut state, 110, 30);
    if std::env::var_os("TM_SNAPSHOT").is_some() {
        println!("{screen}");
    }
    assert!(screen.contains(" Hub "), "{screen}");
    assert!(screen.contains("This device"), "{screen}");
    assert!(screen.contains("● Listening 0.0.0.0:17321"), "{screen}");
    assert!(screen.contains("╭─ All devices"), "{screen}");
    assert!(screen.contains("╭─ Devices"), "{screen}");
    assert!(screen.contains("❯ ● studio-mac"), "{screen}");
    assert!(screen.contains("◐ linux-box"), "{screen}");
    assert!(screen.contains("tab this device"), "{screen}");
    // ↓ selects the next device; Tab shows this device's Agent view.
    state.key(crossterm::event::KeyCode::Down, crossterm::event::KeyModifiers::NONE);
    assert_eq!(state.selection.as_deref(), Some("linux-box"));
    state.key(crossterm::event::KeyCode::Tab, crossterm::event::KeyModifiers::NONE);
    let agent = render(&mut state, 110, 30);
    assert!(agent.contains("╭─ Total tokens"), "{agent}");
    assert!(agent.contains("tab hub"), "{agent}");
    // ← → change the period; q quits.
    state.key(crossterm::event::KeyCode::Right, crossterm::event::KeyModifiers::NONE);
    assert_eq!(state.tab, 1);
    assert!(state.key(crossterm::event::KeyCode::Char('q'), crossterm::event::KeyModifiers::NONE));
}

#[test]
fn events_keep_the_last_real_change() {
    let mut state = AppState::default();
    state.push_event(Event::message("Synced to Hub"));
    state.push_event(Event::message("Synced to Hub"));
    assert_eq!(state.agent.events.len(), 1);
    for i in 0..5 {
        state.push_event(Event::message(&format!("e{i}")));
    }
    assert_eq!(state.agent.events.len(), 3);
    assert_eq!(state.agent.events[0].message, "e4");
}
