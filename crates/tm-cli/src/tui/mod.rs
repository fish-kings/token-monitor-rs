//! The terminal dashboards (upstream `src/agent/dashboard.mjs` and
//! `src/agent/tui/*`): the Agent view, the Hub view, Tab between them in
//! Agent + Hub, ← → / 1 2 3 periods, ↑ ↓ devices, b frame, c chart, q quit.
//! Drawn with ratatui on crossterm's alternate screen.

pub mod agent_view;
pub mod hub_view;
pub mod kit;
pub mod model;
pub mod parts;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use agent_view::AgentState;
use hub_view::{HubState, LocalAgent, order_devices, selected_device_id};
use kit::{Appearance, MINT, Spans, WARNING};
use model::{DeviceView, Event};
use ratatui::text::{Line, Span as RSpan};
use ratatui::widgets::Paragraph;
use serde_json::Value;

pub const VIEWS: [&str; 2] = ["Hub", "This device"];

/// `clock()`: local `HH:MM:SS`.
pub fn clock() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

/// Everything the App component holds.
#[derive(Debug, Clone, Default)]
pub struct AppState {
    pub agent: AgentState,
    pub hub: Option<HubState>,
    pub tab: usize,
    pub show_hub: bool,
    pub selection: Option<String>,
    pub appearance: Appearance,
}

impl AppState {
    fn combined(&self) -> bool {
        self.hub.as_ref().is_some_and(|h| h.combined)
    }

    /// `App`'s render: the Hub or the Agent view for this terminal size.
    pub fn render(&mut self, columns: usize, rows: usize, now: i64) -> Vec<Spans> {
        let selected =
            self.hub.as_ref().and_then(|h| selected_device_id(&h.devices, self.tab, self.selection.as_deref()));
        if selected != self.selection {
            self.selection = selected;
        }
        let views: Option<&[&str]> = self.combined().then_some(&VIEWS[..]);
        if self.show_hub
            && let Some(hub) = &self.hub
        {
            let agent = self.combined().then(|| LocalAgent {
                error: self.agent.sync_error.clone().or_else(|| self.agent.scan_error.clone()),
                synced: self.agent.synced.clone(),
                uploading: self.agent.uploading,
            });
            let local = self.combined().then_some(self.agent.device.as_str());
            return hub_view::hub_dashboard(
                hub,
                self.agent.latest.as_deref(),
                local,
                agent.as_ref(),
                columns,
                rows,
                self.tab,
                self.selection.as_deref(),
                views,
                now,
                self.appearance,
            );
        }
        agent_view::dashboard(&self.agent, columns, rows, self.tab, views, now, self.appearance)
    }

    /// `useInput`: returns `true` to quit.
    pub fn key(&mut self, code: crossterm::event::KeyCode, modifiers: crossterm::event::KeyModifiers) -> bool {
        use crossterm::event::{KeyCode, KeyModifiers};
        match code {
            KeyCode::Char('q') => return true,
            KeyCode::Char('c') if modifiers.contains(KeyModifiers::CONTROL) => return true,
            KeyCode::Char('b') => self.appearance.framed = !self.appearance.framed,
            KeyCode::Char('c') => self.appearance.outline = !self.appearance.outline,
            KeyCode::Tab | KeyCode::BackTab if self.combined() => self.show_hub = !self.show_hub,
            KeyCode::Up | KeyCode::Down if self.show_hub => {
                if let Some(hub) = &self.hub {
                    let devices = order_devices(&hub.devices, self.tab);
                    let index = devices.iter().position(|d| Some(&d.id) == self.selection.as_ref()).unwrap_or(0) as i64;
                    let next = (index + if code == KeyCode::Up { -1 } else { 1 }).clamp(0, devices.len() as i64 - 1);
                    if let Some(device) = devices.get(next.max(0) as usize) {
                        self.selection = Some(device.id.clone());
                    }
                }
            }
            KeyCode::Left => self.tab = (self.tab + 2) % 3,
            KeyCode::Right => self.tab = (self.tab + 1) % 3,
            KeyCode::Char(c @ '1'..='3') => self.tab = c as usize - '1' as usize,
            _ => {}
        }
        false
    }

    /// `update(patch, event)`: a stream of identical uploads never
    /// displaces the last real change.
    pub fn push_event(&mut self, event: Event) {
        let event = Event { time: if event.time.is_empty() { clock() } else { event.time }, ..event };
        let events = &mut self.agent.events;
        let repeated = events.first().is_some_and(|e| e.message == event.message) && event.icon.as_deref() != Some("↑");
        let keep: Vec<Event> = events.iter().skip(usize::from(repeated)).take(2).cloned().collect();
        *events = std::iter::once(event).chain(keep).collect();
    }
}

fn warning(message: &str) -> Event {
    Event { message: message.into(), icon: Some("!".into()), color: Some(WARNING.into()), ..Event::default() }
}

/// Converts composed lines into a ratatui paragraph.
pub fn to_paragraph(lines: Vec<Spans>) -> Paragraph<'static> {
    Paragraph::new(
        lines
            .into_iter()
            .map(|l| Line::from(l.into_iter().map(|s| RSpan::styled(s.text, s.style)).collect::<Vec<_>>()))
            .collect::<Vec<_>>(),
    )
}

/// Draws `state` into a ratatui frame.
pub fn draw(frame: &mut ratatui::Frame<'_>, state: &mut AppState, now: i64) {
    let area = frame.area();
    let lines = state.render(area.width as usize, area.height as usize, now);
    frame.render_widget(to_paragraph(lines), area);
}

/// The Hub the dashboard observes.
pub struct HubInfo {
    pub hub: Arc<tm_hub::HubHandle>,
    pub port: u16,
    pub authenticated: bool,
    /// Agent + Hub: this device's id.
    pub device: Option<String>,
    pub bind_host: String,
}

/// A running dashboard (`startDashboard`'s handle).
pub struct Dashboard {
    state: Arc<Mutex<AppState>>,
    dirty: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    hub_listener: Mutex<Option<(Arc<tm_hub::HubHandle>, u64)>>,
}

/// A non-loopback IPv4 address other machines can reach.
fn reachable_ipv4() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    // No packet is sent: connecting a UDP socket only selects a route.
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then(|| ip.to_string())
}

impl Dashboard {
    /// `startDashboard({deviceId, hubUrl, authenticated, quit, hubInfo})`.
    pub fn start(
        device_id: &str,
        hub_url: &str,
        authenticated: bool,
        hub_info: Option<HubInfo>,
        quit: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Dashboard> {
        let mut app = AppState {
            agent: AgentState {
                device: model::printable(device_id),
                host: crate::settings::parse_url(hub_url)
                    .map(|u| u.host_with_port())
                    .unwrap_or_else(|| "Invalid Hub URL".into()),
                events: vec![Event { time: clock(), message: "Starting local scan".into(), ..Event::default() }],
                ..AgentState::default()
            },
            ..AppState::default()
        };
        app.show_hub = hub_info.is_some();
        let state = Arc::new(Mutex::new(app));
        let dirty = Arc::new(AtomicBool::new(true));
        let closed = Arc::new(AtomicBool::new(false));
        let dashboard = Arc::new(Dashboard {
            state: state.clone(),
            dirty: dirty.clone(),
            closed: closed.clone(),
            thread: Mutex::new(None),
            hub_listener: Mutex::new(None),
        });
        if let Some(info) = hub_info {
            dashboard.observe_hub(info);
        }
        if !authenticated {
            dashboard.update(|_| {}, Some(warning("No shared secret · sending without authentication")));
        }
        let thread = std::thread::Builder::new()
            .name("tm-dashboard".into())
            .spawn(move || run_terminal(state, dirty, closed, quit))
            .expect("spawn dashboard");
        *dashboard.thread.lock().unwrap_or_else(|e| e.into_inner()) = Some(thread);
        dashboard
    }

    /// `startHubDashboard(hubInfo, quit)`.
    pub fn start_hub(info: HubInfo, quit: Arc<dyn Fn() + Send + Sync>) -> Arc<Dashboard> {
        Dashboard::start("", "", true, Some(info), quit)
    }

    /// `observeHub(info, update)`.
    fn observe_hub(self: &Arc<Self>, info: HubInfo) {
        let host = if info.bind_host.contains(':') { format!("[{}]", info.bind_host) } else { info.bind_host.clone() };
        let reachable = (["0.0.0.0", "::"].contains(&info.bind_host.as_str())).then(reachable_ipv4).flatten();
        let address = model::printable(&format!("{host}:{}", info.port));
        let url = format!("http://{}:{}", reachable.unwrap_or_else(|| host.clone()), info.port);
        let started = Event {
            time: clock(),
            message: "Hub started".into(),
            icon: Some("✓".into()),
            color: Some(MINT.into()),
            dim: false,
        };
        let base = HubState {
            events: vec![started],
            authenticated: info.authenticated,
            address,
            url,
            combined: info.device.is_some(),
            ..HubState::default()
        };
        let previous: Arc<Mutex<Option<Vec<DeviceView>>>> = Arc::new(Mutex::new(None));
        let refresh = {
            let me = Arc::downgrade(self);
            let base = base.clone();
            move |stats: &Value| {
                let Some(me) = me.upgrade() else { return };
                let snapshot = model::hub_snapshot(stats, chrono::Utc::now().timestamp_millis());
                let mut prev = previous.lock().unwrap_or_else(|e| e.into_inner());
                me.update(
                    |app| {
                        let mut hub = app.hub.take().unwrap_or_else(|| base.clone());
                        if let Some(before) = prev.as_ref() {
                            let news: Vec<Event> = model::hub_events(before, &snapshot.devices)
                                .into_iter()
                                .map(|e| Event { time: clock(), color: e.color.clone().or(Some(MINT.into())), ..e })
                                .collect();
                            hub.events = news.into_iter().chain(hub.events.clone()).take(3).collect();
                        }
                        hub.devices = snapshot.devices.clone();
                        hub.periods = snapshot.periods.clone();
                        hub.trend = snapshot.trend.clone();
                        app.hub = Some(hub);
                    },
                    None,
                );
                *prev = Some(snapshot.devices);
            }
        };
        let refresh = Arc::new(refresh);
        refresh(&info.hub.get_stats());
        let listener = {
            let refresh = refresh.clone();
            info.hub.on_stats(move |stats, _, _| refresh(stats))
        };
        *self.hub_listener.lock().unwrap_or_else(|e| e.into_inner()) = Some((info.hub.clone(), listener));
        // Relative times and idle devices change without any upload.
        let hub = Arc::downgrade(&info.hub);
        let closed = self.closed.clone();
        let _ = std::thread::Builder::new().name("tm-hub-refresh".into()).spawn(move || {
            let mut last = Instant::now();
            while !closed.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(250));
                if last.elapsed() >= Duration::from_secs(60) {
                    last = Instant::now();
                    match hub.upgrade() {
                        Some(hub) => refresh(&hub.get_stats()),
                        None => break,
                    }
                }
            }
        });
    }

    fn update(&self, patch: impl FnOnce(&mut AppState), event: Option<Event>) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        patch(&mut state);
        if let Some(event) = event {
            state.push_event(event);
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    /// `record(record, meta)`: quotas ride every record; usage only on scans.
    pub fn record(
        &self,
        record: &Value,
        summary: Option<&tm_core::UsageSummary>,
        limits: Option<&tm_core::limits::LimitsSummary>,
        usage: bool,
    ) {
        let limit_rows = model::limit_rows(limits);
        if !usage {
            self.update(|app| app.agent.limits = Some(limit_rows), None);
            return;
        }
        let next = model::summarize(record, summary);
        let day = record
            .pointer("/periodWindows/today/key")
            .and_then(Value::as_str)
            .map(String::from)
            .unwrap_or_else(|| model::local_day(chrono::Local::now()));
        let trend = model::trend(record.get("history"), &day, record);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let previous = state.agent.usage.as_ref().and_then(|u| u[0].clone());
        let event = model::usage_event(previous.as_ref(), next[0].as_ref());
        state.agent.usage = Some(next);
        state.agent.limits = Some(limit_rows);
        state.agent.scan_error = None;
        state.agent.trend = trend;
        if let Some(event) = event {
            state.push_event(event);
        }
        self.dirty.store(true, Ordering::Relaxed);
    }

    pub fn update_available(&self, latest: Option<String>) {
        self.update(|app| app.agent.latest = latest, None);
    }

    pub fn uploading(&self) {
        self.update(|app| app.agent.uploading = true, None);
    }

    pub fn synced(&self) {
        self.update(
            |app| {
                app.agent.uploading = false;
                app.agent.synced = Some(clock());
                app.agent.sync_error = None;
            },
            Some(Event {
                message: "Synced to Hub".into(),
                icon: Some("✓".into()),
                color: Some(MINT.into()),
                ..Event::default()
            }),
        );
    }

    /// `error(error, reason)`.
    pub fn error(&self, message: &str, reason: &str) {
        match reason {
            "sink" => {
                let code = message
                    .strip_prefix("Hub responded ")
                    .and_then(|r| r.get(..3))
                    .filter(|c| c.chars().all(|d| d.is_ascii_digit()));
                let detail = if matches!(code, Some("401") | Some("403")) { "Check secret" } else { "Check Hub" };
                let head = code.map(|c| format!("HTTP {c}")).unwrap_or_else(|| "Sync failed".into());
                self.update(
                    |app| {
                        app.agent.uploading = false;
                        app.agent.sync_error = Some("Sync failed".into());
                    },
                    Some(warning(&format!("{head} · {detail}"))),
                );
            }
            "usage" => self.update(
                |app| app.agent.scan_error = Some("Scan failed".into()),
                Some(warning("Scan failed · use agent run for details")),
            ),
            _ => self.update(|_| {}, Some(warning("Runtime warning · use agent run for details"))),
        }
    }

    pub fn warn(&self, message: &str) {
        self.update(|_| {}, Some(warning(&model::printable(message))));
    }

    /// `close()`: restore the terminal.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some((hub, id)) = self.hub_listener.lock().unwrap_or_else(|e| e.into_inner()).take() {
            hub.off_stats(id);
        }
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }

    /// A snapshot of the state (tests).
    pub fn state(&self) -> AppState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
    }
}

fn run_terminal(
    state: Arc<Mutex<AppState>>,
    dirty: Arc<AtomicBool>,
    closed: Arc<AtomicBool>,
    quit: Arc<dyn Fn() + Send + Sync>,
) {
    use crossterm::event::{self, Event as TermEvent, KeyEventKind};
    use crossterm::terminal::{EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode};
    let mut stdout = std::io::stdout();
    let _ = enable_raw_mode();
    let _ = crossterm::execute!(stdout, EnterAlternateScreen, crossterm::cursor::Hide);
    let backend = ratatui::backend::CrosstermBackend::new(std::io::stdout());
    let Ok(mut terminal) = ratatui::Terminal::new(backend) else { return };
    let mut last_draw = Instant::now() - Duration::from_secs(10);
    let mut quitting = false;
    while !closed.load(Ordering::Relaxed) {
        if dirty.swap(false, Ordering::Relaxed) || last_draw.elapsed() >= Duration::from_secs(1) {
            let mut app = state.lock().unwrap_or_else(|e| e.into_inner());
            let now = chrono::Utc::now().timestamp_millis();
            let _ = terminal.draw(|frame| draw(frame, &mut app, now));
            last_draw = Instant::now();
        }
        if event::poll(Duration::from_millis(100)).unwrap_or(false) {
            match event::read() {
                Ok(TermEvent::Key(key)) if key.kind != KeyEventKind::Release => {
                    let stop = state.lock().unwrap_or_else(|e| e.into_inner()).key(key.code, key.modifiers);
                    dirty.store(true, Ordering::Relaxed);
                    if stop && !quitting {
                        quitting = true;
                        let quit = quit.clone();
                        std::thread::spawn(move || quit());
                    }
                }
                Ok(TermEvent::Resize(..)) => {
                    let _ = terminal.clear();
                    dirty.store(true, Ordering::Relaxed);
                }
                _ => {}
            }
        }
    }
    let _ = terminal.clear();
    let _ = crossterm::execute!(std::io::stdout(), LeaveAlternateScreen, crossterm::cursor::Show);
    let _ = disable_raw_mode();
}

#[cfg(test)]
mod tests;
