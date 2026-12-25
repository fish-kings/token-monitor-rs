//! M8d Discord Rich Presence (`electron/discordRpc.js`): today's tokens,
//! cost and most-used tool as the Discord activity, over Discord's local
//! IPC socket only ([`ipc`]). A worker thread owns the connection:
//! reconnect every 30s while enabled, at most one activity per 15s.

pub mod ipc;

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{group_header, item_desc, item_title, page_card, settings_item, switch};

/// `CLIENT_ID`
const CLIENT_ID: &str = "1507034330436862062";
const GITHUB_URL: &str = "https://github.com/Javis603/token-monitor";
/// `UPDATE_MIN_INTERVAL_MS`
const UPDATE_MIN_INTERVAL: Duration = Duration::from_secs(15);
/// `RECONNECT_DELAY_MS`
const RECONNECT_DELAY: Duration = Duration::from_secs(30);

/// Today's figures the payload is built from (`stats.periods.today`).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Today {
    pub total_tokens: f64,
    /// Already formatted in the display currency.
    pub cost: String,
    pub top_client: Option<String>,
    /// Formatted compact tokens.
    pub tokens_text: String,
}

/// `topClient(today)`: the client with the most tokens (first on ties).
pub fn top_client(clients: &serde_json::Map<String, Value>) -> Option<String> {
    let mut best: Option<(&String, f64)> = None;
    for (id, v) in clients {
        let n = v.as_f64().unwrap_or(0.0);
        if n > 0.0 && best.is_none_or(|(_, b)| n > b) {
            best = Some((id, n));
        }
    }
    best.map(|(id, _)| id.clone())
}

/// `buildPayload(stats, currency, compactTokenUnits, locale)`
pub fn build_payload(today: &Today, start_timestamp: i64) -> Value {
    let mut payload = json!({
        "type": 0,
        "largeImageKey": "logo",
        "largeImageText": "Token Monitor",
        "startTimestamp": start_timestamp,
        "buttons": [{ "label": "View on GitHub", "url": GITHUB_URL }],
    });
    if today.total_tokens == 0.0 {
        payload["details"] = json!("Token Monitor");
        payload["state"] = json!("No usage today");
        return payload;
    }
    let known = today.top_client.as_deref().filter(|id| tm_core::catalog::client(id).is_some());
    let label = match (known, today.top_client.as_deref()) {
        (Some(id), _) => tm_core::catalog::client_label(id),
        (None, Some(id)) => id.to_string(),
        (None, None) => "Active".into(),
    };
    payload["details"] = json!(format!("{label} · {} tokens", today.tokens_text));
    payload["state"] = json!(format!("{} today", today.cost));
    if let Some(id) = known {
        payload["smallImageKey"] = json!(id);
        payload["smallImageText"] = json!(label);
    }
    payload
}

enum Command {
    Start,
    Stop,
    Update(Today),
}

fn commands() -> &'static Mutex<Sender<Command>> {
    static TX: OnceLock<Mutex<Sender<Command>>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = channel();
        std::thread::Builder::new().name("discord-rpc".into()).spawn(move || worker(rx)).ok();
        Mutex::new(tx)
    })
}

fn send(command: Command) {
    if let Ok(tx) = commands().lock() {
        let _ = tx.send(command);
    }
}

/// The worker: `startDiscordRpc` / `stopDiscordRpc` / `updateDiscordRpc`.
fn worker(rx: Receiver<Command>) {
    let mut stopped = true;
    let mut client: Option<ipc::Client> = None;
    let mut latest = Today::default();
    let mut pending: Option<Value> = None;
    let mut start_timestamp = 0i64;
    let mut last_sent: Option<Instant> = None;
    let mut reconnect_at: Option<Instant> = None;
    let now_ms = || chrono::Utc::now().timestamp_millis();
    loop {
        // Commands, or a short wait while idle.
        let timeout = if client.is_some() { Duration::from_millis(1) } else { Duration::from_millis(250) };
        match rx.recv_timeout(timeout) {
            Ok(Command::Start) if stopped => {
                stopped = false;
                reconnect_at = Some(Instant::now());
            }
            Ok(Command::Start) => {}
            Ok(Command::Stop) => {
                stopped = true;
                reconnect_at = None;
                pending = None;
                last_sent = None;
                start_timestamp = 0;
                if let Some(mut c) = client.take() {
                    let _ = c.clear_activity();
                    c.close();
                }
            }
            Ok(Command::Update(today)) => {
                latest = today;
                if !stopped {
                    pending = Some(build_payload(&latest, start_timestamp));
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if stopped {
            continue;
        }
        // `connect()` / `scheduleReconnect()`
        if client.is_none() && reconnect_at.is_some_and(|at| Instant::now() >= at) {
            reconnect_at = None;
            let mut c = ipc::Client::new(CLIENT_ID);
            match c.login() {
                Ok(()) => {
                    // `ready`: a fresh session timestamp and an immediate flush.
                    start_timestamp = now_ms();
                    pending = Some(build_payload(&latest, start_timestamp));
                    last_sent = None;
                    client = Some(c);
                }
                Err(error) => {
                    eprintln!("[discord-rpc] connect failed: {error}");
                    reconnect_at = Some(Instant::now() + RECONNECT_DELAY);
                }
            }
        }
        let Some(c) = client.as_mut() else { continue };
        for event in c.poll() {
            match event {
                ipc::Event::RequestFailed(message) => eprintln!("[discord-rpc] setActivity failed: {message}"),
                ipc::Event::Disconnected => {}
            }
        }
        if !c.is_ready() {
            client = None;
            reconnect_at = Some(Instant::now() + RECONNECT_DELAY);
            continue;
        }
        // `scheduleFlush()`: at most one activity per 15s.
        if pending.is_some() && last_sent.is_none_or(|at| at.elapsed() >= UPDATE_MIN_INTERVAL) {
            let payload = pending.take().unwrap_or_default();
            last_sent = Some(Instant::now());
            if let Err(error) = c.set_activity(&payload, now_ms()) {
                eprintln!("[discord-rpc] setActivity failed: {error}");
            }
        }
    }
}

/// What the main thread last told the worker.
#[derive(Default)]
struct Sent {
    enabled: bool,
    today: Option<Today>,
}

thread_local! {
    static SENT: std::cell::RefCell<Sent> = std::cell::RefCell::new(Sent::default());
}

impl TokenMonitor {
    /// `updateDiscordRpcDisplay(stats)`: today's displayed figures.
    fn discord_today(&self) -> Today {
        let today = self
            .sync
            .stats
            .as_ref()
            .filter(|_| self.sync.active())
            .and_then(|s| s.pointer("/periods/today"))
            .filter(|p| p.is_object())
            .cloned()
            .unwrap_or_else(|| tm_sync::record::period_json(&self.summary.today, false));
        let total = today.get("totalTokens").and_then(Value::as_f64).unwrap_or(0.0);
        let cost = today.get("costUsd").and_then(Value::as_f64).unwrap_or(0.0);
        let (units, locale) = tm_core::compact::active();
        Today {
            total_tokens: total,
            cost: tm_core::currency::format_active(cost),
            top_client: today.get("clients").and_then(Value::as_object).and_then(top_client),
            tokens_text: tm_core::compact::format_tokens(total, units, &locale),
        }
    }

    /// On the stats clock: start/stop with `discordRpcEnabled` and push
    /// changed figures (the worker throttles).
    pub(crate) fn tick_discord_rpc(&mut self) {
        let enabled = self.settings.discord_rpc_enabled && !crate::native::driver_session();
        let was = SENT.with(|s| s.borrow().enabled);
        if enabled != was {
            send(if enabled { Command::Start } else { Command::Stop });
            SENT.with(|s| {
                let mut s = s.borrow_mut();
                s.enabled = enabled;
                s.today = None;
            });
        }
        if !enabled || self.placeholder_data() && !self.sync.active() {
            return;
        }
        let today = self.discord_today();
        if SENT.with(|s| s.borrow().today.as_ref() != Some(&today)) {
            SENT.with(|s| s.borrow_mut().today = Some(today.clone()));
            send(Command::Update(today));
        }
    }

    /// Settings → General → Integrations (`discordRpcInput`).
    pub(crate) fn render_integrations_card(&mut self, cx: &mut Context<Self>) -> Div {
        let on = self.settings.discord_rpc_enabled;
        let reset = on.then_some((
            "reset-discord-rpc",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.discord_rpc_enabled = false;
                this.save_settings();
                cx.notify();
            }) as crate::settings_panel::controls::OnAct,
        ));
        let toggle = switch("discord-rpc", on, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.settings.discord_rpc_enabled = !this.settings.discord_rpc_enabled;
            this.save_settings();
            this.tick_discord_rpc();
            cx.notify();
        }));
        page_card().child(group_header(t("settings.integrations.title"))).child(
            settings_item(item_title(t("settings.integrations.discord"), reset, cx), toggle, false)
                .mt(px(4.))
                .child(item_desc(t("settings.integrations.discordDescription"))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn payload_follows_upstream() {
        let idle = build_payload(&Today::default(), 7);
        assert_eq!((idle["details"].as_str(), idle["state"].as_str()), (Some("Token Monitor"), Some("No usage today")));
        assert_eq!(idle["startTimestamp"], 7);
        let today = Today {
            total_tokens: 1_200_000.0,
            cost: "$3.10".into(),
            top_client: Some("claude".into()),
            tokens_text: "1.2M".into(),
        };
        let p = build_payload(&today, 1);
        assert_eq!(p["details"], format!("{} · 1.2M tokens", tm_core::catalog::client_label("claude")));
        assert_eq!(p["state"], "$3.10 today");
        assert_eq!(p["smallImageKey"], "claude");
        let unknown = build_payload(&Today { top_client: Some("mystery".into()), ..today }, 1);
        assert!(unknown["details"].as_str().unwrap().starts_with("mystery · "));
        assert!(unknown.get("smallImageKey").is_none());
        let clients = serde_json::json!({ "a": 1, "b": 5, "c": 5, "d": 0 });
        assert_eq!(top_client(clients.as_object().unwrap()).as_deref(), Some("b"));
    }
}
