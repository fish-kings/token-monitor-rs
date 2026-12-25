//! Quota history card (upstream `electron/limits/historyController.js`,
//! `renderer/limits/history.js`, `historyView.js`, `history.css` and the
//! row hooks in `renderer/limits/windowsView.js`).
//!
//! Hovering a Limits row with a history reading (160 ms) — or clicking it —
//! opens a 310px card in its own non-activating pop-up window beside the
//! main window: the provider, a quota-window selector, the remaining (or
//! spent) trend of the current cycle with the even-use guide, and the daily
//! usage bars of the last 14 days. Leaving the row and the card closes it
//! after 600 ms; a clicked card stays until the row is clicked again, a
//! click elsewhere in the panel, or the main window moves or deactivates.
//!
//! Readings are recorded into `rs-limits-history.sqlite`
//! (`tm_limits::history`) on every limits snapshot; demo mode synthesizes
//! the history from `tm_core::limits::demo::demo_limit_history`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::provider_label;
use tm_core::limits::display::{format_money, window_label};
use tm_core::limits::util::now_ms;
use tm_core::limits::{LimitProvider, LimitWindow, WindowMetric};
use tm_limits::history::model::{Bucket, Distribution, distribution, history_readings};
use tm_limits::history::{
    HistoryOptions, HistoryQuery, HistoryRange, LimitsHistoryStore, Point as HistoryPoint, Rect, TrendBounds,
    WindowHistory, day_key, history_bounds, history_row_key, segments, trend_bounds,
};

use crate::app::TokenMonitor;
use crate::i18n::{resolved_language, t, t_with};
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;
use crate::views::View;

/// `currentHubStatsIdentity()` (main.js:2688-2691 over `effectiveHubConfig`,
/// main.js:2888-2900): the limits-history scope, `<hubMode>|<hub url>` with
/// one trailing slash dropped. Local and iCloud have no URL (`…|none`); Host
/// is its loopback address; Client its saved `hubUrl`.
pub(crate) fn hub_stats_identity(sync: &crate::settings::sync::SyncSettings) -> String {
    use crate::settings::sync::HubMode;
    let url = match sync.hub_mode {
        HubMode::Host => format!("http://127.0.0.1:{}", sync.hub_host_port),
        HubMode::Client => sync.hub_url.trim().to_string(),
        HubMode::Local | HubMode::Icloud => String::new(),
    };
    let url = if url.is_empty() { "none" } else { url.as_str() };
    format!("{}|{}", sync.hub_mode.id(), url.strip_suffix('/').unwrap_or(url))
}
/// `historyBounds`: card width before zoom.
const CARD_WIDTH: f32 = 310.;
/// The pointer must rest on a row this long before the card opens.
const HOVER_OPEN_MS: u64 = 160;
/// Leaving the row and the card closes it after this delay.
const LEAVE_CLOSE_MS: u64 = 600;
/// Days in the distribution and the cycle-less trend.
const RECENT_DAYS: i64 = 14;

/// History card state on `LimitsState` (`self.limits.history`).
#[derive(Default)]
pub struct HistoryState {
    store: Option<Arc<LimitsHistoryStore>>,
    card: Option<(AnyWindowHandle, Entity<HistoryCard>)>,
    /// The row whose card is open (`limitsHistoryActiveKey`).
    active: Option<String>,
    /// Opened by a click: stays open when the pointer leaves.
    activated: bool,
    /// The pointer is inside the card window.
    in_card: bool,
    /// The row under the pointer.
    hovered_row: Option<String>,
    /// Bumped on every open/hide so stale reads and windows are dropped.
    generation: u64,
    hover_task: Option<Task<()>>,
    close_task: Option<Task<()>>,
    read_task: Option<Task<()>>,
    /// Row bounds (window coordinates) by history key, from the last paint.
    row_bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// `limitsHistoryWindows`: the window last read per provider, seeded
    /// from settings on every open and saved on every pick.
    remembered: Rc<RefCell<HashMap<String, String>>>,
    owner_subscriptions: Vec<Subscription>,
}

/// What a Limits row needs to offer its history (built per render).
#[derive(Clone)]
pub(crate) struct HistoryHooks {
    owner: WeakEntity<TokenMonitor>,
    bounds: Rc<RefCell<HashMap<String, Bounds<Pixels>>>>,
    /// `limitsHistoryOpenMode` (`windowsView.js:1168–1195`).
    mode: crate::views::limits::prefs::HistoryOpenMode,
}

/// Whether a row has a reading the history card can show
/// (`windowsView.js`: a percentage, a credits balance or a spend amount).
pub(crate) fn has_history(provider: &LimitProvider) -> bool {
    provider.windows.iter().any(|w| {
        w.used_percent.is_some()
            || (w.metric == Some(WindowMetric::Credits) && w.remaining.is_some())
            || (w.metric == Some(WindowMetric::Spend) && w.used.is_some())
    })
}

impl HistoryHooks {
    /// Hover, click and bounds tracking on a history-capable row.
    pub(crate) fn attach(&self, row: Stateful<Div>, provider: &LimitProvider) -> Stateful<Div> {
        use crate::views::limits::prefs::HistoryOpenMode;
        if !has_history(provider) || self.mode == HistoryOpenMode::Off {
            return row;
        }
        let click_only = self.mode == HistoryOpenMode::Click;
        let key = history_row_key(provider);
        let (hover_owner, click_owner) = (self.owner.clone(), self.owner.clone());
        let (hover_key, click_key, bounds_key) = (key.clone(), key.clone(), key);
        let bounds = self.bounds.clone();
        row.relative()
            .on_hover(move |hovered, window, cx| {
                let _ = hover_owner
                    .update(cx, |this, cx| this.limit_history_hover(&hover_key, *hovered, click_only, window, cx));
            })
            .on_click(move |_, window, cx| {
                let _ = click_owner.update(cx, |this, cx| this.limit_history_click(&click_key, window, cx));
            })
            .child(
                canvas(
                    move |b, _, _| {
                        bounds.borrow_mut().insert(bounds_key, b);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
    }
}

/// The card's data (`limitsHistoryPayload`).
#[derive(Clone)]
pub(crate) struct HistoryPayload {
    key: String,
    provider: String,
    label: String,
    account: String,
    windows: Vec<WindowHistory>,
    persistent: bool,
    updated_at: Option<i64>,
    color: Rgba,
}

impl HistoryState {
    /// `limitsHistoryActiveKey`: the row whose card is open.
    pub(crate) fn active_key(&self) -> Option<String> {
        self.card.as_ref().and(self.active.clone())
    }
}

impl TokenMonitor {
    pub(crate) fn limit_history_hooks(&self, cx: &Context<Self>) -> HistoryHooks {
        let bounds = self.limits.history.row_bounds.clone();
        bounds.borrow_mut().clear();
        HistoryHooks { owner: cx.entity().downgrade(), bounds, mode: self.limits.prefs.history_open_mode }
    }

    /// The history store, once a snapshot has been recorded (read by the
    /// edge dock's inline history, `edgeDock:readLimitHistory`).
    pub(crate) fn limit_history_store(&self) -> Option<Arc<LimitsHistoryStore>> {
        self.limits.history.store.clone()
    }

    /// Record a published snapshot (`getLimitsHistoryStore().record`) and
    /// refresh an open card.
    ///
    /// Called on every equivalent of a stats push (`sendPush`, main.js:3912-
    /// 3914: unguarded by `cachedHubStats` / `localOverlay`): limits
    /// snapshots, collector records and Hub stats.
    pub(crate) fn record_limit_history(&mut self, cx: &mut Context<Self>) {
        if crate::app::demo_mode_requested() || self.placeholder_data() {
            return;
        }
        let store = self.limits.history.store.get_or_insert_with(|| {
            let dir = crate::settings::shared_data_dir();
            let mut options = match dir.as_deref() {
                // The upstream file seeds an empty rs store, read-only.
                Some(dir) => HistoryOptions::in_dir(dir, Some(dir)),
                None => HistoryOptions::memory(),
            };
            options.on_error = Arc::new(|error| eprintln!("[limits-history] {error}"));
            Arc::new(LimitsHistoryStore::open(options))
        });
        let store = store.clone();
        // `record(currentHubStatsIdentity(), visibleStats.limits)`: the
        // displayed (aggregated) `stats.limits` under the current scope.
        store.record(&hub_stats_identity(&self.settings.sync), self.displayed_limits());
        // `limitsHistoryController?.refresh()`.
        if let Some(key) = self.limits.history.active.clone() {
            self.read_limit_history(key, None, cx);
        }
    }

    /// `pointerenter` / `pointerleave` on a row.
    fn limit_history_hover(
        &mut self,
        key: &str,
        hovered: bool,
        click_only: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.limits.history;
        if !hovered {
            if state.hovered_row.as_deref() == Some(key) {
                state.hovered_row = None;
            }
            state.hover_task = None;
            self.leave_limit_history(cx);
            return;
        }
        state.hovered_row = Some(key.to_string());
        if state.active.as_deref() == Some(key) {
            state.close_task = None;
            return;
        }
        // In click mode hovering only keeps an open card alive.
        if state.activated || click_only {
            return;
        }
        // Another row's card is open: switch at once; else wait 160 ms.
        if state.active.is_some() {
            self.open_limit_history(key.to_string(), false, window, cx);
            return;
        }
        let key = key.to_string();
        let window_handle = window.window_handle();
        state.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(HOVER_OPEN_MS)).await;
            let _ = window_handle.update(cx, |_, window, cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.limits.history.hovered_row.as_deref() == Some(&key) {
                        this.open_limit_history(key.clone(), false, window, cx);
                    }
                });
            });
        }));
    }

    fn limit_history_click(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.limits.history.hover_task = None;
        self.open_limit_history(key.to_string(), true, window, cx);
    }

    /// `leave()`: close after 600 ms unless the pointer is back on the row
    /// or in the card, or the card was opened by a click.
    fn leave_limit_history(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.limits.history;
        state.close_task = None;
        if state.active.is_none() || state.activated {
            return;
        }
        state.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(LEAVE_CLOSE_MS)).await;
            let _ = this.update(cx, |this, cx| {
                let state = &this.limits.history;
                let on_row = state.hovered_row.is_some() && state.hovered_row == state.active;
                if !state.activated && !state.in_card && !on_row {
                    this.hide_limit_history(cx);
                }
            });
        }));
    }

    /// `open(sender, request)`.
    fn open_limit_history(&mut self, key: String, interactive: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.view != View::Limits || self.settings_open {
            return;
        }
        let state = &mut self.limits.history;
        if state.active.as_deref() == Some(key.as_str()) && state.card.is_some() {
            state.close_task = None;
            if interactive {
                if state.activated {
                    self.hide_limit_history(cx);
                } else {
                    state.activated = true;
                }
            }
            return;
        }
        if !interactive && state.activated {
            return;
        }
        if state.owner_subscriptions.is_empty() {
            // Owner `move`/`resize`/`blur` dismiss the card.
            state.owner_subscriptions = vec![
                cx.observe_window_bounds(window, |this, _, cx| this.hide_limit_history(cx)),
                cx.observe_window_activation(window, |this, window, cx| {
                    if !window.is_window_active() {
                        this.hide_limit_history(cx);
                    }
                }),
                // Escape closes the card.
                cx.observe_keystrokes(|this, event, _, cx| {
                    if event.keystroke.key == "escape" && this.limits.history.card.is_some() {
                        this.hide_limit_history(cx);
                    }
                }),
            ];
        }
        let Some(row) = state.row_bounds.borrow().get(&key).copied() else { return };
        let owner = window.bounds();
        let work_area = window.display(cx).map(|d| d.visible_bounds()).unwrap_or(owner);
        let display_id = window.display(cx).map(|d| d.id());
        let rect = |b: Bounds<Pixels>| Rect {
            x: f32::from(b.origin.x) as f64,
            y: f32::from(b.origin.y) as f64,
            width: f32::from(b.size.width) as f64,
            height: f32::from(b.size.height) as f64,
        };
        let placement = Placement { owner: rect(owner), row: rect(row), work_area: rect(work_area), display_id };
        state.generation += 1;
        state.close_task = None;
        state.activated = interactive;
        self.read_limit_history(key, Some(placement), cx);
    }

    /// Read the payload for `key` (off the UI thread) and show it: in a new
    /// window at `placement`, or in the open card.
    fn read_limit_history(&mut self, key: String, placement: Option<Placement>, cx: &mut Context<Self>) {
        let Some(provider) = self.displayed_limits().providers.iter().find(|p| history_row_key(p) == key).cloned()
        else {
            if placement.is_none() {
                self.hide_limit_history(cx);
            }
            return;
        };
        let generation = self.limits.history.generation;
        let store = self.limits.history.store.clone();
        let demo = crate::app::demo_mode_requested() || matches!(self.data, crate::app::DataState::Demo);
        // `limitsHistoryPayload`: the scope is fixed when the read starts.
        let scope = hub_stats_identity(&self.settings.sync);
        let read_scope = scope.clone();
        let read = cx.background_spawn(async move {
            let now = now_ms();
            let query = match (&store, demo) {
                (Some(store), false) => store.query(&read_scope, &provider, None),
                _ => demo_query(&provider, now),
            };
            build_payload(&provider, &key, query)
        });
        self.limits.history.read_task = Some(cx.spawn(async move |this, cx| {
            let payload = read.await;
            let _ = this.update(cx, |this, cx| {
                if this.limits.history.generation != generation {
                    return;
                }
                // `scope !== currentHubStatsIdentity()` → null (main.js:2494).
                let payload = payload.filter(|_| hub_stats_identity(&this.settings.sync) == scope);
                match (payload, placement) {
                    (None, _) => this.hide_limit_history(cx),
                    (Some(payload), Some(placement)) => this.show_limit_history(payload, placement, cx),
                    (Some(payload), None) => {
                        if let Some((_, card)) = &this.limits.history.card {
                            card.update(cx, |card, cx| card.update_payload(payload, false, cx));
                        }
                    }
                }
            });
        }));
    }

    fn show_limit_history(&mut self, payload: HistoryPayload, placement: Placement, cx: &mut Context<Self>) {
        let state = &mut self.limits.history;
        // GPUI cannot move a window: a different row reopens the card.
        if let Some((handle, _)) = state.card.take() {
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
        state.active = Some(payload.key.clone());
        state.in_card = false;
        let generation = state.generation;
        // `preferredWindow: limitsHistoryWindow(settings.limitsHistoryWindows, …)`
        // (main.js:2519): the card reads the saved map.
        *state.remembered.borrow_mut() =
            self.settings.view_state.limits_history_windows.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let remembered = state.remembered.clone();
        let height = card_height(&payload, theme::text_scale()).max(250.);
        let work = placement.work_area;
        let mut bounds = history_bounds(placement.owner, placement.row, work, 1.0);
        bounds.width = CARD_WIDTH.min(work.width as f32 - 16.) as f64;
        bounds.height = (height as f64).min(work.height - 16.);
        // `limitsHistory:resize`: aligned 22px above the row, kept on screen.
        bounds.y = (work.y + 8.)
            .max((placement.owner.y + placement.row.y - 22.).min(work.y + work.height - bounds.height - 8.))
            .round();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds {
                origin: point(px(bounds.x as f32), px(bounds.y as f32)),
                size: size(px(bounds.width as f32), px(bounds.height as f32)),
            })),
            titlebar: None,
            focus: false,
            show: true,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            display_id: placement.display_id,
            window_background: WindowBackgroundAppearance::Transparent,
            ..Default::default()
        };
        let appearance = self.settings.appearance.clone();
        let owner = cx.entity().downgrade();
        let opening = gpui_kit::open_window(options, cx, move |window, cx| {
            appearance.install(window, cx);
            cx.new(|cx| HistoryCard::new(owner, payload, remembered, cx))
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let Ok((handle, card)) = opening.await else { return };
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.limits.history;
                if state.generation == generation && state.active.is_some() && state.card.is_none() {
                    state.card = Some((handle, card));
                } else {
                    let _ = handle.update(cx, |_, window, _| window.remove_window());
                }
            });
        })
        .detach();
    }

    /// `hide()`.
    pub(crate) fn hide_limit_history(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.limits.history;
        state.generation += 1;
        state.active = None;
        state.activated = false;
        state.in_card = false;
        state.hover_task = None;
        state.close_task = None;
        state.read_task = None;
        if let Some((handle, _)) = state.card.take() {
            cx.defer(move |cx| {
                let _ = handle.update(cx, |_, window, _| window.remove_window());
            });
        }
        cx.notify();
    }

    /// `pointerdown` outside a history row dismisses the card.
    pub(crate) fn limit_history_mouse_down(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let state = &self.limits.history;
        if state.active.is_none() {
            return;
        }
        if state.row_bounds.borrow().values().any(|b| b.contains(&position)) {
            return;
        }
        self.hide_limit_history(cx);
    }

    fn limit_history_card_hover(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.limits.history.in_card = hovered;
        if hovered {
            self.limits.history.close_task = None;
        } else {
            self.leave_limit_history(cx);
        }
    }
}

/// Where the card opens (screen coordinates).
#[derive(Clone, Copy)]
struct Placement {
    owner: Rect,
    row: Rect,
    work_area: Rect,
    display_id: Option<DisplayId>,
}

/// The demo history of a provider row (`TOKEN_MONITOR_DEMO=1`).
fn demo_query(provider: &LimitProvider, now: i64) -> HistoryQuery {
    let windows = tm_limits::history::identity::query_windows("demo", provider)
        .into_iter()
        .map(|w| {
            let seed = format!("{}|{}", provider.account_key, w.key);
            let basis = history_readings(&w.window).0.and_then(|r| r.basis);
            let points = tm_core::limits::demo::demo_limit_history(&seed, &w.window, now)
                .into_iter()
                .map(|r| HistoryPoint {
                    at: r.at,
                    value: r.used_percent,
                    unit: w.unit.clone(),
                    balance: w.balance,
                    basis: basis.clone(),
                    reset: Some(r.reset),
                    interval: r.interval,
                    ..HistoryPoint::default()
                })
                .collect();
            WindowHistory {
                key: w.key,
                window: w.window,
                unit: w.unit,
                balance: w.balance,
                points,
                distribution: None,
                summary_only: false,
            }
        })
        .collect();
    HistoryQuery { persistent: true, range: HistoryRange::today(now), detail_since: None, since: None, windows }
}

/// `limitsHistoryPayload`: the query plus the row's presentation.
fn build_payload(provider: &LimitProvider, key: &str, query: HistoryQuery) -> Option<HistoryPayload> {
    if query.windows.is_empty() {
        return None;
    }
    let account = [&provider.account_email, &provider.account_name, &provider.account_label]
        .into_iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("");
    let plan = provider.plan_label.trim();
    let account = match (account.is_empty(), plan.is_empty()) {
        (false, false) => format!("{account} · {plan}"),
        (false, true) => account.to_string(),
        (true, _) => plan.to_string(),
    };
    let id = provider.provider.as_str();
    Some(HistoryPayload {
        key: key.to_string(),
        provider: provider.provider.clone(),
        label: provider_label(id).to_string(),
        account,
        windows: query.windows,
        persistent: query.persistent,
        updated_at: provider.updated_at_ms(),
        color: super::provider_color(id),
    })
}

// ---------------------------------------------------------------------------
// Formatting (`Intl` with the app locale)
// ---------------------------------------------------------------------------

/// `Intl.NumberFormat(locale, { maximumFractionDigits: 2 })`.
fn number(value: f64) -> String {
    let locale = resolved_language();
    let (group, decimal) = match locale {
        "es" | "pt-BR" => (".", ","),
        _ => (",", "."),
    };
    let negative = value < 0.0;
    let rounded = (value.abs() * 100.0).round() / 100.0;
    let int = rounded.trunc() as u64;
    let frac = ((rounded - rounded.trunc()) * 100.0).round() as u64;
    let digits = int.to_string();
    // Spanish leaves four-digit numbers ungrouped.
    let grouped = if digits.len() > 3 && !(locale == "es" && digits.len() == 4) {
        let mut out = String::new();
        for (i, c) in digits.chars().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                out.push_str(group);
            }
            out.push(c);
        }
        out
    } else {
        digits
    };
    let mut text = if negative { format!("-{grouped}") } else { grouped };
    if frac > 0 {
        let f = format!("{frac:02}");
        text.push_str(decimal);
        text.push_str(f.trim_end_matches('0'));
    }
    text
}

fn local(at: i64) -> chrono::DateTime<chrono::Local> {
    use chrono::TimeZone;
    chrono::Local.timestamp_millis_opt(at).single().unwrap_or_default()
}

/// `{ month: 'numeric', day: 'numeric' }`.
fn month_day(at: i64) -> String {
    use chrono::Datelike;
    let d = local(at);
    match resolved_language() {
        "ko" => format!("{}. {}.", d.month(), d.day()),
        "es" | "pt-BR" => format!("{}/{}", d.day(), d.month()),
        _ => format!("{}/{}", d.month(), d.day()),
    }
}

/// `{ hour: '2-digit', minute: '2-digit' }`.
fn hour_minute(at: i64) -> String {
    use chrono::Timelike;
    let d = local(at);
    let (pm, hour12) = d.hour12();
    let twelve = format!("{hour12:02}:{:02}", d.minute());
    match resolved_language() {
        "en" => format!("{twelve} {}", if pm { "PM" } else { "AM" }),
        "zh-TW" => format!("{}{twelve}", if pm { "下午" } else { "上午" }),
        "ko" => format!("{} {twelve}", if pm { "오후" } else { "오전" }),
        _ => format!("{:02}:{:02}", d.hour(), d.minute()),
    }
}

/// `{ month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit' }`.
fn date_time(at: i64) -> String {
    let separator = match resolved_language() {
        "en" | "es" | "pt-BR" => ", ",
        _ => " ",
    };
    format!("{}{separator}{}", month_day(at), hour_minute(at))
}

// ---------------------------------------------------------------------------
// The card (`TokenMonitorLimitsHistoryView`)
// ---------------------------------------------------------------------------

/// `unit(entry)`.
fn unit(entry: &WindowHistory) -> String {
    if !entry.unit.is_empty() {
        return entry.unit.clone();
    }
    entry
        .points
        .last()
        .map(|p| p.unit.clone())
        .or_else(|| history_readings(&entry.window).0.map(|r| r.unit))
        .unwrap_or_else(|| "pp".into())
}

/// `amount(value, entry)`.
fn amount(value: f64, entry: &WindowHistory) -> String {
    let unit = unit(entry);
    if unit == "pp" { format!("{}%", number(value)) } else { format!("{} {unit}", number(value)) }
}

fn label(provider: &str, window: &LimitWindow) -> String {
    window_label(provider, window, window.kind.as_str())
}

fn entry_distribution(entry: &WindowHistory, now: i64) -> Distribution {
    entry
        .distribution
        .clone()
        .unwrap_or_else(|| distribution(&entry.points, Default::default(), None, now, RECENT_DAYS))
}

/// The selected window: the saved preference, else Weekly, else the first.
fn initial_selection(payload: &HistoryPayload, preferred: Option<&String>) -> String {
    let windows = &payload.windows;
    windows
        .iter()
        .find(|w| Some(&w.key) == preferred)
        .or_else(|| windows.iter().find(|w| w.window.kind == tm_core::limits::WindowKind::Weekly))
        .or(windows.first())
        .map(|w| w.key.clone())
        .unwrap_or_default()
}

/// The quota line and balance of an entry.
fn quota_text(provider: &str, entry: &WindowHistory) -> String {
    let reading = history_readings(&entry.window).0;
    let value = match (&reading, unit(entry) == "pp") {
        (Some(r), true) => format!("{}% {}", (100.0 - r.value).round(), t("limits.history.remaining")),
        _ => format!(
            "{} {}",
            reading.map(|r| number(r.value)).unwrap_or_else(|| "NaN".into()),
            entry.window.currency.as_deref().unwrap_or("credits")
        ),
    };
    format!("{} · {value}", label(provider, &entry.window))
}

fn balance_text(entry: &WindowHistory) -> Option<String> {
    let w = &entry.window;
    let raw = if w.metric == Some(WindowMetric::Spend) { w.used } else { w.remaining };
    let money = matches!(w.metric, Some(WindowMetric::Credits | WindowMetric::Spend));
    let raw = raw.filter(|_| money && unit(entry) == "pp")?;
    let currency = Some(w.currency.as_deref().unwrap_or("credits"));
    let mut parts = vec![format_money(Some(raw), currency)];
    if let Some(limit) = w.limit.filter(|l| *l > 0.0) {
        parts.push(format_money(Some(limit), currency));
    }
    Some(parts.join(" / "))
}

/// Which trend points are drawn and whether the empty note shows.
fn shown_points(entry: &WindowHistory, bounds: TrendBounds) -> Vec<HistoryPoint> {
    entry.points.iter().filter(|p| p.at >= bounds.start && p.at <= bounds.end).cloned().collect()
}

/// The card's laid-out height for `payload` (every row has a fixed line
/// height, so it is known before the window opens). The tallest window's
/// layout, so switching windows keeps the card size.
fn card_height(payload: &HistoryPayload, scale: f32) -> f32 {
    let now = now_ms();
    let s = |n: f32| n * scale;
    let windows = payload.windows.len();
    payload
        .windows
        .iter()
        .map(|entry| {
            let bounds = trend_bounds(&entry.window, now, &payload.provider);
            let dist = entry_distribution(entry, now);
            let mut h = 2. + 24.; // border + padding
            h += s(16.) + 3.; // header
            if windows >= 2 {
                h += 7. + 2. + 8. + s(12.) + 2. + 7.;
            }
            h += 6. + s(13.2) + 8.; // quota
            if balance_text(entry).is_some() {
                h += -2. + s(12.) + 6.;
            }
            h += s(13.2) + 5. + 80.; // trend heading + plot
            if shown_points(entry, bounds).is_empty() {
                h += 40. + s(13.2);
            }
            h += 10. + 1. + 9. + s(13.2) + 8. + 52. + 1. + 5. + s(12.) + 8. + s(16.5); // distribution
            let lines = [!payload.persistent, entry.window.resets_at_ms().is_some(), dist.unallocated > 0.0]
                .into_iter()
                .filter(|v| *v)
                .count();
            h += 9. + 1. + 8. + lines as f32 * s(15.); // footer
            h
        })
        .fold(0., f32::max)
        .ceil()
}

pub(crate) struct HistoryCard {
    owner: WeakEntity<TokenMonitor>,
    payload: HistoryPayload,
    selected: String,
    hovered_bucket: Option<String>,
    remembered: Rc<RefCell<HashMap<String, String>>>,
    /// The size the material's silhouette was last painted at.
    painted: Option<(f64, f64, f64)>,
    _owner_observer: Option<Subscription>,
}

impl HistoryCard {
    fn new(
        owner: WeakEntity<TokenMonitor>,
        payload: HistoryPayload,
        remembered: Rc<RefCell<HashMap<String, String>>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // Leaving the Limits view (or opening Settings) closes the card.
        let observer = owner.upgrade().map(|entity| {
            cx.observe(&entity, |_, owner, cx| {
                let away = {
                    let owner = owner.read(cx);
                    owner.view != View::Limits || owner.settings_open
                };
                if away {
                    let owner = owner.downgrade();
                    cx.defer(move |cx| {
                        let _ = owner.update(cx, |this, cx| this.hide_limit_history(cx));
                    });
                }
            })
        });
        let selected = initial_selection(&payload, remembered.borrow().get(&payload.provider));
        HistoryCard {
            owner,
            payload,
            selected,
            hovered_bucket: None,
            remembered,
            painted: None,
            _owner_observer: observer,
        }
    }

    /// `update(next, { opening })`.
    fn update_payload(&mut self, next: HistoryPayload, opening: bool, cx: &mut Context<Self>) {
        let account_changed = next.key != self.payload.key;
        if opening || account_changed || !next.windows.iter().any(|w| w.key == self.selected) {
            self.selected = initial_selection(&next, self.remembered.borrow().get(&next.provider));
            self.hovered_bucket = None;
        }
        self.payload = next;
        cx.notify();
    }

    fn current(&self) -> Option<&WindowHistory> {
        self.payload.windows.iter().find(|w| w.key == self.selected).or(self.payload.windows.first())
    }

    fn select(&mut self, key: String, cx: &mut Context<Self>) {
        // Clicking the visible fallback also replaces the saved preference.
        self.remembered.borrow_mut().insert(self.payload.provider.clone(), key.clone());
        // `limitsHistory:rememberWindow` → `rememberLimitsHistoryWindow`.
        let (provider, window_key) = (self.payload.provider.clone(), key.clone());
        let _ = self.owner.update(cx, |this, _| this.remember_limits_history_window(&provider, &window_key));
        if self.selected != key {
            self.selected = key;
            self.hovered_bucket = None;
            cx.notify();
        }
    }

    fn render_selector(&self, entry_key: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let windows = &self.payload.windows;
        if windows.len() < 2 {
            return None;
        }
        let provider = self.payload.provider.as_str();
        let buttons = windows.iter().enumerate().map(|(i, item)| {
            let text = label(provider, &item.window);
            let duplicate = windows.iter().any(|o| o.key != item.key && label(provider, &o.window) == text);
            let text = match (&item.window.currency, duplicate) {
                (Some(currency), true) => format!("{text} · {currency}"),
                _ => text,
            };
            let pressed = item.key == entry_key;
            let key = item.key.clone();
            div()
                .id(SharedString::from(format!("quota-history-window-{i}")))
                .test_support()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_center()
                .rounded(px(5.))
                .px(px(6.))
                .py(px(4.))
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .h(px(8.) + theme::ts(12.))
                .cursor_pointer()
                .text_color(if pressed { theme::text() } else { theme::muted() })
                .when(pressed, |el| el.bg(alpha(theme::overlay_rgb(), 0.12)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select(key.clone(), cx)))
                .child(text)
        });
        Some(
            div()
                .flex()
                .gap(px(3.))
                .my(px(7.))
                .p(px(2.))
                .rounded(px(7.))
                .bg(alpha(theme::overlay_rgb(), 0.06))
                .children(buttons)
                .into_any_element(),
        )
    }

    fn render_trend(&self, entry: &WindowHistory, now: i64) -> AnyElement {
        let provider = self.payload.provider.as_str();
        let bounds = trend_bounds(&entry.window, now, provider);
        let shown = shown_points(entry, bounds);
        let money = unit(entry) != "pp";
        let max = if money {
            let primary = history_readings(&entry.window).0.map(|r| r.value).unwrap_or(0.0);
            shown.iter().map(|p| p.value).fold(primary.max(1.0), f64::max) * 1.08
        } else {
            100.0
        };
        let guide = !money && bounds.cycle;
        let accent = self.payload.color;
        let segments = segments(&shown);
        let (left, top, bottom) = (26_f32, 10_f32, 58_f32);
        let span = (bounds.end - bounds.start).max(1) as f32;
        let y_of = move |value: f64| bottom - (value.max(0.0) / max) as f32 * (bottom - top);
        let label_text = |value: f64| if money { number(value) } else { format!("{}%", number(value)) };
        let date_format = |at: i64| {
            if bounds.end - bounds.start < 86_400_000 { hour_minute(at) } else { month_day(at) }
        };
        let axis_label = |text: String, top: f32| {
            div()
                .absolute()
                .top(px(top))
                .text_size(px(10.))
                .line_height(px(12.))
                .whitespace_nowrap()
                .text_color(theme::muted())
                .child(text)
        };
        let plot = canvas(
            |_, _, _| {},
            move |b, _, window, _| {
                let width = f32::from(b.size.width);
                let right = width - 5.;
                let x_of = |at: i64| left + (at - bounds.start) as f32 / span * (right - left);
                let at = |x: f32, y: f32| point(b.origin.x + px(x), b.origin.y + px(y));
                for value in [max, max / 2.0, 0.0] {
                    let y = y_of(value).round() - 0.5;
                    window.paint_quad(fill(
                        Bounds { origin: at(left, y), size: size(px(right - left), px(1.)) },
                        theme::line(),
                    ));
                }
                if guide {
                    let mut path = PathBuilder::stroke(px(1.)).dash_array(&[px(3.), px(4.)]);
                    path.move_to(at(x_of(bounds.start), y_of(100.0)));
                    path.line_to(at(x_of(bounds.end), y_of(0.0)));
                    if let Ok(path) = path.build() {
                        window.paint_path(path, Rgba { a: accent.a * 0.35, ..accent });
                    }
                }
                for segment in &segments {
                    let y_point = |p: &HistoryPoint| y_of(if money { p.value } else { 100.0 - p.value });
                    let mut path = PathBuilder::stroke(px(1.5));
                    if let [only] = segment.as_slice() {
                        let (x, y) = (x_of(only.at), y_point(only));
                        path.move_to(at((x - 1.5).max(left), y));
                        path.line_to(at((x + 1.5).min(right), y));
                    } else {
                        for (i, p) in segment.iter().enumerate() {
                            let target = at(x_of(p.at), y_point(p));
                            if i == 0 { path.move_to(target) } else { path.line_to(target) }
                        }
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, accent);
                    }
                }
            },
        )
        .absolute()
        .size_full();
        // SVG text baselines (`y + 4`, `77`) as box tops for a 10px font.
        div()
            .relative()
            .mt(px(5.))
            .h(px(80.))
            .w_full()
            .flex_none()
            .child(plot)
            .child(axis_label(label_text(max), y_of(max) + 4. - 10.).left_0())
            .child(axis_label(label_text(0.0), y_of(0.0) + 4. - 10.).left_0())
            .child(axis_label(date_format(bounds.start), 67.).left(px(left)))
            .child(axis_label(date_format(bounds.end), 67.).right(px(5.)))
            .into_any_element()
    }

    fn render_distribution(&self, entry: &WindowHistory, now: i64, cx: &mut Context<Self>) -> AnyElement {
        let result = entry_distribution(entry, now);
        let peak = result.buckets.iter().map(|b| b.value.unwrap_or(0.0)).fold(1.0, f64::max);
        let magnitude = 10f64.powi(peak.log10().floor() as i32);
        let ceiling = [1.0, 2.0, 5.0, 10.0].into_iter().find(|v| v * magnitude >= peak).unwrap_or(10.0) * magnitude;
        let accent = self.payload.color;
        let hovered = self.hovered_bucket.as_ref().filter(|k| result.buckets.iter().any(|b| &b.key == *k));
        let today_key = day_key(now);
        let reading = |bucket: Option<&Bucket>, is_today: bool| {
            let value = match bucket.and_then(|b| b.value) {
                Some(v) => amount(v, entry),
                None => t("limits.history.insufficient").to_string(),
            };
            let when = if is_today {
                t("limits.history.today").to_string()
            } else {
                bucket.map(|b| month_day(b.at)).unwrap_or_default()
            };
            format!("{when} · {value}")
        };
        let reading_text = match hovered.and_then(|k| result.buckets.iter().find(|b| &b.key == k)) {
            Some(bucket) => reading(Some(bucket), false),
            None => reading(result.buckets.iter().find(|b| b.key == today_key), true),
        };
        let bars = result.buckets.iter().enumerate().map(|(i, bucket)| {
            let is_hovered = hovered == Some(&bucket.key);
            let key = bucket.key.clone();
            div()
                .id(SharedString::from(format!("quota-history-bar-{i}")))
                .test_support()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .items_end()
                .justify_center()
                .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                    if *hovered {
                        this.hovered_bucket = Some(key.clone());
                        cx.notify();
                    }
                }))
                .when_some(bucket.value, |el, value| {
                    el.child(
                        div()
                            .w_full()
                            .max_w(px(10.))
                            .min_h(px(2.))
                            .h(relative((value / ceiling).clamp(0.0, 1.0) as f32))
                            .rounded_t(px(3.))
                            .bg(accent)
                            .opacity(if is_hovered { 1.0 } else { 0.6 }),
                    )
                })
        });
        let first = result.buckets.first().map(|b| month_day(b.at)).unwrap_or_default();
        let last = result.buckets.last().map(|b| month_day(b.at)).unwrap_or_default();
        let muted_row = |text: String| {
            div().text_size(theme::ts(10.)).line_height(theme::ts(12.)).text_color(theme::muted()).child(text)
        };
        div()
            .flex()
            .flex_col()
            .flex_none()
            .mt(px(10.))
            .pt(px(9.))
            .border_t_1()
            .border_color(theme::line())
            .child(self.heading(
                t("limits.history.distribution").to_string(),
                t_with("limits.history.lastDays", &[("count", &RECENT_DAYS.to_string())]).to_string(),
            ))
            .child(
                div()
                    .id("quota-history-bars")
                    .mt(px(8.))
                    .h(px(53.))
                    .flex()
                    .gap(px(3.))
                    .border_b_1()
                    .border_color(theme::line())
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                        if !*hovered {
                            this.hovered_bucket = None;
                            cx.notify();
                        }
                    }))
                    .children(bars),
            )
            .child(
                div()
                    .flex()
                    .justify_between()
                    .mt(px(5.))
                    .mb(px(8.))
                    .h(theme::ts(12.))
                    .child(muted_row(first))
                    .child(muted_row(last)),
            )
            .child(
                // `.quota-history-reading`
                div()
                    .id("quota-history-reading")
                    .test_support()
                    .h(theme::ts(16.5))
                    .line_height(theme::ts(16.5))
                    .truncate()
                    .font_features(tabular_nums())
                    .child(reading_text),
            )
            .into_any_element()
    }

    /// `.quota-history-heading`: a title with a muted note on the right.
    fn heading(&self, title: String, note: String) -> Div {
        div()
            .flex()
            .justify_between()
            .items_center()
            .gap(px(6.))
            .h(theme::ts(13.2))
            .child(div().font_weight(FontWeight::MEDIUM).line_height(theme::ts(13.2)).truncate().child(title))
            .child(
                div()
                    .flex_none()
                    .text_size(theme::ts(10.))
                    .line_height(theme::ts(12.))
                    .text_color(theme::muted())
                    .child(note),
            )
    }
}

impl Render for HistoryCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // `paintFrame` → `syncMaterial`: the native material takes the
        // card's rounded silhouette (radius 14).
        let size = window.viewport_size();
        let (w, h) = (f64::from(f32::from(size.width)), f64::from(f32::from(size.height)));
        let scale = f64::from(window.scale_factor());
        if self.painted != Some((w, h, scale)) {
            self.painted = Some((w, h, scale));
            let shape = crate::native::glass::GlassShape {
                commands: crate::edge_dock::shapes::card_commands(w, h, 0.0, 14.0),
                width: w,
                height: h,
            };
            crate::native::glass::set_window_shape(window, Some(shape), scale);
        }
        let now = now_ms();
        let owner = self.owner.clone();
        let card = div()
            .id("quota-history")
            .test_support()
            .size_full()
            .overflow_hidden()
            .flex()
            .flex_col()
            .p(px(12.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(14.))
            .bg(theme::glass())
            .font_family(theme::ui_font())
            .text_size(theme::ts(11.))
            .line_height(relative(1.2))
            .text_color(theme::text())
            .on_hover(move |hovered, _, cx| {
                let _ = owner.update(cx, |this, cx| this.limit_history_card_hover(*hovered, cx));
            });
        let Some(entry) = self.current().cloned() else { return card };
        let provider = self.payload.provider.clone();
        let bounds = trend_bounds(&entry.window, now, &provider);
        let spent = unit(&entry) != "pp" && !entry.balance;
        let trend_heading = match (bounds.cycle, spent) {
            (true, true) => t("limits.history.trendSpent"),
            (true, false) => t("limits.history.trend"),
            (false, true) => t_with("limits.history.trendSpentRecent", &[("count", &RECENT_DAYS.to_string())]),
            (false, false) => t_with("limits.history.trendRecent", &[("count", &RECENT_DAYS.to_string())]),
        };
        let updated = self.payload.updated_at.map(date_time).unwrap_or_default();
        let empty = shown_points(&entry, bounds).is_empty();
        let dist = entry_distribution(&entry, now);
        let footer_lines: Vec<String> = [
            (!self.payload.persistent).then(|| t("limits.history.persistenceError").to_string()),
            entry.window.resets_at_ms().map(|at| t_with("limits.history.resetAt", &[("time", &date_time(at))]).into()),
            (dist.unallocated > 0.0).then(|| {
                t_with("limits.history.unallocated", &[("amount", &amount(dist.unallocated, &entry))]).to_string()
            }),
        ]
        .into_iter()
        .flatten()
        .collect();
        let selector = self.render_selector(&entry.key, cx);
        let trend = self.render_trend(&entry, now);
        let distribution = self.render_distribution(&entry, now, cx);
        card.child(
            // `header`: the provider title, the account on the right.
            div()
                .flex()
                .items_end()
                .gap(px(10.))
                .mb(px(3.))
                .h(theme::ts(16.))
                .child(
                    div()
                        .flex_none()
                        .max_w(relative(0.6))
                        .truncate()
                        .text_size(theme::ts(13.))
                        .line_height(theme::ts(16.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.payload.label.clone()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_right()
                        .text_size(theme::ts(10.))
                        .line_height(theme::ts(14.))
                        .text_color(theme::muted())
                        .child(self.payload.account.clone()),
                ),
        )
        .children(selector)
        .child(
            // `.quota-history-quota`
            div()
                .id("quota-history-quota")
                .test_support()
                .mt(px(6.))
                .mb(px(8.))
                .h(theme::ts(13.2))
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(quota_text(&provider, &entry)),
        )
        .when_some(balance_text(&entry), |el, balance| {
            el.child(
                div()
                    .mt(px(-2.))
                    .mb(px(6.))
                    .h(theme::ts(12.))
                    .text_size(theme::ts(10.))
                    .line_height(theme::ts(12.))
                    .text_color(theme::muted())
                    .child(balance),
            )
        })
        .child(self.heading(trend_heading.to_string(), updated))
        .child(trend)
        .when(empty, |el| {
            el.child(
                div()
                    .py(px(20.))
                    .line_height(theme::ts(13.2))
                    .text_color(theme::muted())
                    .child(t("limits.history.empty")),
            )
        })
        .child(distribution)
        .child(
            // `footer`
            div()
                .flex()
                .flex_col()
                .flex_none()
                .mt(px(9.))
                .pt(px(8.))
                .border_t_1()
                .border_color(theme::line())
                .text_size(theme::ts(10.))
                .line_height(theme::ts(15.))
                .text_color(theme::muted())
                .children(footer_lines.into_iter().map(|line| div().h(theme::ts(15.)).truncate().child(line))),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{HistoryPayload, build_payload, card_height, demo_query, number};
    use tm_core::limits::demo::demo_limits_summary;
    use tm_core::limits::util::now_ms;
    use tm_limits::history::history_row_key;

    /// `currentHubStatsIdentity()`: the scope follows the sync mode, so a
    /// card read after switching sync on or off reads that mode's history.
    #[test]
    fn history_scope_follows_the_hub_mode() {
        use crate::settings::sync::{HubMode, SyncSettings};
        let mut sync =
            SyncSettings { hub_url: "https://hub.example.com/".into(), hub_host_port: 8787, ..Default::default() };
        let scope = |sync: &SyncSettings| super::hub_stats_identity(sync);
        sync.hub_mode = HubMode::Local;
        assert_eq!(scope(&sync), "local|none");
        sync.hub_mode = HubMode::Client;
        assert_eq!(scope(&sync), "client|https://hub.example.com");
        sync.hub_url = "  ".into();
        assert_eq!(scope(&sync), "client|none");
        sync.hub_mode = HubMode::Host;
        assert_eq!(scope(&sync), "host|http://127.0.0.1:8787");
        sync.hub_mode = HubMode::Icloud;
        assert_eq!(scope(&sync), "icloud|none");
    }

    fn payloads() -> Vec<HistoryPayload> {
        let now = now_ms();
        demo_limits_summary(now)
            .providers
            .iter()
            .filter_map(|p| build_payload(p, &history_row_key(p), demo_query(p, now)))
            .collect()
    }

    #[::core::prelude::v1::test]
    fn demo_rows_have_history_with_points() {
        let payloads = payloads();
        // Every provider with a percentage window (the Gemini error row has none).
        assert_eq!(payloads.len(), 6);
        let claude = &payloads[0];
        assert_eq!(claude.label, "Claude");
        assert_eq!(claude.account, "claude@example.com · Max");
        assert_eq!(claude.windows.len(), 2);
        assert!(claude.windows.iter().all(|w| !w.points.is_empty()));
    }

    #[::core::prelude::v1::test]
    fn card_height_follows_the_layout() {
        for payload in payloads() {
            let h = card_height(&payload, 1.0);
            assert!((300.0..=420.0).contains(&h), "{} {h}", payload.provider);
        }
    }

    #[::core::prelude::v1::test]
    fn numbers_keep_two_fraction_digits() {
        assert_eq!(number(59.0), "59");
        let text = number(12.345);
        assert!(text.starts_with("12") && text.ends_with("35") && text.len() == 5, "{text}");
    }
}
