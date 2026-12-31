//! The Dashboard (upstream `renderer/dashboard/`: `dashboard.html`,
//! `dashboard.js`, `dashboard.css`, `dashboardModel.js`,
//! `topologyBeams.js`).
//!
//! User rule: the Dashboard renders inside the main window instead of
//! upstream's separate `BrowserWindow`. Opening it (Trends chart, view menu,
//! tray menu) resizes the main window to the Dashboard's bounds
//! (`dashboardWindowBounds`, default 1180×760) and swaps the widget for the
//! Dashboard; its × button returns to the widget at its previous size.
//!
//! The 3D stage view (`activitySkyline3d.js`) lives in `skyline.rs`. Slot
//! left for M8c: the Subscriptions tab (`subscriptionsView.js`) calls
//! [`TokenMonitor::render_dashboard_subscriptions`]; the Live Velocity
//! card reads [`TokenMonitor::dashboard_live_rate`] (M8d live rate).

mod context_window;
mod drawer;
mod drawer_reads;
mod flow_tip;
mod ip_check;
pub mod model;
mod motion;
mod overview;
mod panel;
mod session_dates;
pub mod settings;
mod skyline;
pub(crate) mod subscriptions;
mod sweep;
mod topology;
mod trends;
mod ui;
mod work;

use std::collections::BTreeSet;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::PeriodKind;
use tm_core::usage::Period;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::t;
use crate::ip_check::{Page, Trigger};
use crate::theme;

pub use model::{Axis, Metric};

/// `state.tab`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Activity,
    Trends,
    Subscriptions,
    /// Rewrite only: `ip_check.rs`.
    IpCheck,
}

impl Tab {
    pub const ALL: [Tab; 4] = [Tab::Activity, Tab::Trends, Tab::Subscriptions, Tab::IpCheck];

    fn id(self) -> &'static str {
        match self {
            Tab::Activity => "activity",
            Tab::Trends => "trends",
            Tab::Subscriptions => "subscriptions",
            Tab::IpCheck => "ip-check",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Tab::Activity => "dashboard.tab.activity",
            Tab::Trends => "dashboard.tab.trends",
            Tab::Subscriptions => "dashboard.tab.subscriptions",
            Tab::IpCheck => "dashboard.tab.ipCheck",
        }
    }
}

/// `RANGES`
pub const RANGES: [&str; 5] = ["7", "30", "90", "365", "all"];

/// What the drawer shows (`openDrawer(payload)`).
#[derive(Debug, Clone, PartialEq)]
pub enum Drawer {
    /// A tool or model attribution row.
    Attribution { kind: Axis, id: String },
    /// A session row (its `Period.sessions` key, or a subagent's counted
    /// inside the session it was opened from). `back` is the row it was
    /// opened from and the member's index (`returnToGroup`, `memberIndex`).
    Session { key: String, back: Option<(String, usize)> },
    /// A workspace row and its breakdown axis (`workspaceAxis`).
    Workspace { key: String, axis: Axis },
    /// A device row.
    Machine { id: String },
    /// A Daily Breakdown day.
    Day { date: String, axis: Axis },
}

impl Drawer {
    pub fn session(key: impl Into<String>) -> Self {
        Drawer::Session { key: key.into(), back: None }
    }

    pub fn workspace(key: impl Into<String>) -> Self {
        Drawer::Workspace { key: key.into(), axis: Axis::Client }
    }
}

/// `#dashTooltip` content: a head, `.tt-row`s (dot, name, value) and
/// `.tt-sub` notes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Tip {
    pub head: Option<String>,
    pub rows: Vec<(Option<Rgba>, String, String)>,
    pub subs: Vec<String>,
    /// A flow card's tooltip, rebuilt by every frame of the flow.
    pub flow: Option<flow_tip::FlowTip>,
}

pub struct DashboardState {
    pub open: bool,
    pub tab: Tab,
    /// `state.periodKey`
    pub period: PeriodKind,
    /// `state.selectedDeviceId`
    pub device: String,
    pub device_menu_open: bool,
    pub settings_open: bool,
    pub quota_order_open: bool,
    /// `state.range`
    pub range: &'static str,
    /// `state.stackBy`
    pub stack_by: Axis,
    /// `state.mode`: Bars (`false`) or K-line.
    pub kline: bool,
    pub trend_metric: Metric,
    pub heatmap_metric: Metric,
    /// `state.breakdownMode`: `both` | `client` | `model`.
    pub breakdown_mode: &'static str,
    pub breakdown_metric: Metric,
    /// `state.workMode`: `sessions` | `running` | `workspaces` | `devices`.
    pub work_mode: &'static str,
    pub solo_key: Option<String>,
    pub trend_selection_client: BTreeSet<String>,
    pub trend_selection_model: BTreeSet<String>,
    pub trend_filter_open: bool,
    pub trend_filter_query: String,
    pub(crate) trend_filter_input: Option<Entity<gpui_kit::component::input::InputState>>,
    /// `state.ledgerPage`: (scope, index).
    pub ledger_page: Option<(String, usize)>,
    pub drawer: Option<Drawer>,
    /// The hovered target's id and its tooltip.
    pub hover: Option<(String, Tip)>,
    /// Pointer position of the tooltip anchor (window coordinates).
    pub hover_at: Point<Pixels>,
    /// The topology node under the pointer (`applyTopologyFocus`).
    pub topology_focus: Option<String>,
    /// Each flow card's focus handle (`tabindex="0"`).
    pub topology_handles: std::collections::HashMap<String, FocusHandle>,
    /// The card that had keyboard focus in the last frame.
    pub topology_key_focus: Option<String>,
    /// Whether a card had the focus in the last frame, visibly or not.
    pub topology_focused: bool,
    /// The card under the pointer.
    pub topology_hovered: Option<String>,
    /// `#dashDeviceTrigger`'s focus.
    pub device_trigger_focus: Option<FocusHandle>,
    /// The device menu items' focus, by device id.
    pub device_item_focus: std::collections::HashMap<String, FocusHandle>,
    /// `.dash-stage`'s scroller.
    pub stage_scroll: ScrollHandle,
    /// Its offset in the last frame.
    pub stage_scroll_seen: Pixels,
    /// The pending flow tooltip: when its 350ms delay ends, and the wake-up
    /// for it. Dropped to cancel it.
    pub topology_tip_timer: Option<(std::time::Instant, Task<()>)>,
    /// `state.flowTooltipWarmUntil`: a tooltip just closed by leaving its
    /// card, so the next card's opens at once.
    pub topology_tip_warm_until: Option<std::time::Instant>,
    /// Which scroller the current wheel gesture belongs to.
    pub topology_latch: topology::ScrollLatch,
    /// Each topology column's native scroller (devices, workspaces,
    /// sessions): `.dash-topo-col-scroll { overflow-y: auto }`.
    pub topology_scroll: [ScrollHandle; 3],
    /// Each column's offset after the last wheel event it handled.
    pub topology_scroll_seen: [std::rc::Rc<std::cell::Cell<f32>>; 3],
    /// The Live Flow canvas width of the last frame (card layout).
    pub topology_width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The flow canvas's window position, for the tooltip's anchor.
    pub topology_origin: std::rc::Rc<std::cell::Cell<Point<Pixels>>>,
    /// The Trends chart's width and left edge of the last frame.
    pub chart_width: std::rc::Rc<std::cell::Cell<f32>>,
    pub chart_origin: std::rc::Rc<std::cell::Cell<Pixels>>,
    /// The stat capsule's width of the last frame (`balanceStatCards`).
    pub cards_width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The 2D heatmap's grid origin, pitch and cell size of the last frame.
    pub heat_geometry: std::rc::Rc<std::cell::Cell<(Point<Pixels>, f32, f32)>>,
    /// Data motion start (`state.motion`), for bar/candle entry.
    pub motion_started: Option<std::time::Instant>,
    /// When the Live Flow animation clock started.
    pub flow_epoch: std::time::Instant,
    /// The refresh button's feedback (`setRefreshBtnState`).
    pub refreshing_until: Option<std::time::Instant>,
    /// Focus for each quota-order handle (keyboard reorder).
    pub quota_handle_focus: std::collections::HashMap<String, FocusHandle>,
    /// The drawer body's scroll, and the group's offset to return to
    /// (`groupScrollTop`).
    pub drawer_scroll: ScrollHandle,
    pub drawer_group_scroll: Point<Pixels>,
    /// What the session drawer read from transcripts.
    pub drawer_reads: drawer_reads::DrawerReads,
    /// `renderedFixedCalendar`: the range period and local day last drawn.
    pub rendered_calendar: Option<(PeriodKind, String)>,
    /// The IP check tab's results and its timer.
    pub ip_check: crate::ip_check::IpCheck,
}

impl Default for DashboardState {
    fn default() -> Self {
        Self {
            open: false,
            tab: Tab::Activity,
            period: PeriodKind::Today,
            device: "all".into(),
            device_menu_open: false,
            settings_open: false,
            quota_order_open: false,
            range: "30",
            stack_by: Axis::Client,
            kline: false,
            trend_metric: Metric::Tokens,
            heatmap_metric: Metric::Cost,
            breakdown_mode: "both",
            breakdown_metric: Metric::Tokens,
            work_mode: "sessions",
            solo_key: None,
            trend_selection_client: BTreeSet::new(),
            trend_selection_model: BTreeSet::new(),
            trend_filter_open: false,
            trend_filter_query: String::new(),
            trend_filter_input: None,
            ledger_page: None,
            drawer: None,
            hover: None,
            hover_at: Point::default(),
            topology_focus: None,
            topology_handles: Default::default(),
            topology_key_focus: None,
            topology_focused: false,
            topology_hovered: None,
            device_trigger_focus: None,
            device_item_focus: Default::default(),
            stage_scroll: Default::default(),
            stage_scroll_seen: px(0.),
            topology_tip_timer: None,
            topology_tip_warm_until: None,
            topology_latch: Default::default(),
            topology_scroll: Default::default(),
            topology_scroll_seen: Default::default(),
            topology_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            topology_origin: Default::default(),
            chart_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            chart_origin: std::rc::Rc::new(std::cell::Cell::new(px(0.))),
            cards_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            heat_geometry: std::rc::Rc::new(std::cell::Cell::new((Point::default(), 1., 1.))),
            motion_started: None,
            flow_epoch: std::time::Instant::now(),
            refreshing_until: None,
            quota_handle_focus: Default::default(),
            drawer_scroll: ScrollHandle::new(),
            drawer_group_scroll: Point::default(),
            drawer_reads: Default::default(),
            rendered_calendar: None,
            ip_check: Default::default(),
        }
    }
}

impl DashboardState {
    pub fn trend_selection(&self) -> &BTreeSet<String> {
        match self.stack_by {
            Axis::Client => &self.trend_selection_client,
            Axis::Model => &self.trend_selection_model,
        }
    }

    pub fn trend_selection_mut(&mut self) -> &mut BTreeSet<String> {
        match self.stack_by {
            Axis::Client => &mut self.trend_selection_client,
            Axis::Model => &mut self.trend_selection_model,
        }
    }
}

/// `formatCompact(value)`
pub(crate) fn compact(value: f64) -> String {
    tm_core::compact::format(value)
}

/// A range the collector has no native record of: History, or today alone
/// (partial).
fn resolve_range<'a>(history: Option<&'a Period>, today: Option<&'a Period>) -> Option<(&'a Period, work::Accounting)> {
    history.map(|p| (p, work::Accounting::Ready)).or_else(|| today.map(|p| (p, work::Accounting::Partial)))
}

/// `formatExactTokens(value)`
pub(crate) fn exact(value: u64) -> String {
    tm_core::format::number(value)
}

/// `formatCost(usd, unpricedTokens)`
pub(crate) fn cost(usd: f64, unpriced: u64) -> String {
    if unpriced > 0 && usd <= 0. {
        return "—".into();
    }
    tm_core::currency::format_active(usd)
}

/// `formatCostCompact(usd, unpricedTokens)` (`formatCompactCurrencyFromUsd`):
/// the full amount below the compact unit threshold, else the currency
/// symbol and a compact figure.
pub(crate) fn cost_compact(usd: f64, unpriced: u64) -> String {
    if unpriced > 0 && usd <= 0. {
        return "—".into();
    }
    let (code, rate) = tm_core::currency::active();
    let amount = tm_core::currency::convert_usd(usd, rate);
    let (units, locale) = tm_core::compact::active();
    if !amount.is_finite() || amount.abs() < tm_core::compact::threshold(units, &locale) as f64 {
        return tm_core::currency::format_from_usd(usd, code, rate);
    }
    format!("{}{}", tm_core::currency::currency(code).symbol, tm_core::compact::format_tokens(amount, units, &locale))
}

/// `formatDurationCompact(ms)`
pub(crate) fn duration_compact(ms: u64) -> String {
    let total = (ms as f64 / 60_000.).round() as u64;
    let (h, m) = (total / 60, total % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m")
    } else {
        "0m".into()
    }
}

/// `shortDate(key)`: `M/D`.
pub(crate) fn short_date(key: &str) -> String {
    tm_core::history::trend_short_label(key, false)
}

/// `longDate(key)`: `Jan 5` (`1月5日` in Chinese).
pub(crate) fn long_date(key: &str) -> String {
    let Ok(date) = chrono::NaiveDate::parse_from_str(key.get(..10).unwrap_or(key), "%Y-%m-%d") else {
        return key.to_string();
    };
    use chrono::Datelike;
    if crate::i18n::current_language().starts_with("zh") {
        return format!("{}月{}日", date.month(), date.day());
    }
    format!("{} {}", date.format("%b"), date.day())
}

/// `monthLabel(ym)`
pub(crate) fn month_label(ym: &str) -> String {
    let month: u32 = ym.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1);
    if crate::i18n::current_language().starts_with("zh") {
        return format!("{month}月");
    }
    chrono::NaiveDate::from_ymd_opt(2000, month, 1).map(|d| d.format("%b").to_string()).unwrap_or_default()
}

/// The window-level Escape and Tab (main window only).
pub fn install_escape(monitor: &Entity<TokenMonitor>, window: &mut Window, cx: &mut App) {
    let main_id = window.window_handle().window_id();
    monitor.update(cx, |_, cx| {
        cx.observe_keystrokes(move |this: &mut TokenMonitor, event, window, cx| {
            if window.window_handle().window_id() != main_id {
                return;
            }
            match event.keystroke.key.as_str() {
                "escape" => this.window_escape(window, cx),
                "tab" => this.period_menu_tab(event.keystroke.modifiers.shift, window, cx),
                _ => {}
            }
        })
        .detach();
    });
}

impl TokenMonitor {
    /// `dashboard:open`: the Dashboard becomes the main window's view (user
    /// rule: a normal view, same window and chrome as the others).
    pub(crate) fn open_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_main_window(window, cx);
        self.view_menu_open = false;
        self.settings_open = false;
        if self.dashboard.open {
            cx.notify();
            return;
        }
        self.dashboard.open = true;
        self.dashboard.motion_started = Some(std::time::Instant::now());
        // `state.motion = 'entry'`: bars, rows and the heatmap play in.
        motion::reset_all();
        self.dashboard.flow_epoch = std::time::Instant::now();
        // The Dashboard follows the main window's period tabs.
        self.dashboard.period = self.period;
        self.dashboard.heatmap_metric = match self.settings.dashboard.heatmap_metric.as_deref() {
            Some("tokens") => Metric::Tokens,
            _ => Metric::Cost,
        };
        cx.notify();
    }

    /// Leaves the Dashboard view (another view was picked).
    pub(crate) fn close_dashboard(&mut self) {
        if !self.dashboard.open {
            return;
        }
        self.dashboard.open = false;
        self.dashboard.ip_check.show(None);
        self.dashboard.drawer = None;
        self.dashboard.drawer_reads = Default::default();
        self.dashboard.settings_open = false;
        self.dashboard.device_menu_open = false;
        self.dashboard.hover = None;
    }

    /// The Dashboard window's Escape (dashboard.js:6251), then the light
    /// dismissal of its `popover="auto"` panels, which closing a drawer
    /// prevents. A select menu keeps the key to itself (`selectControl.js`), as
    /// the calendar and the colour picker (`window_escape`) do.
    pub(crate) fn dashboard_escape(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dashboard.open || self.settings_open {
            return;
        }
        cx.notify();
        if self.settings_panel.open_select.take().is_some() {
            return;
        }
        // `rowDragController.js`: it aborts a quota row's drag, not the panel.
        let dragged = cx.stop_active_drag(window);
        // The subscription sheet is a drawer here.
        if self.subscriptions.editor.is_some() {
            self.close_subscription_sheet(cx);
        } else if self.dashboard.drawer.take().is_none() && !dragged {
            self.dashboard.settings_open = false;
            self.dashboard.quota_order_open = false;
            if self.dashboard.trend_filter_open {
                self.close_trend_filter(window, cx);
            }
        }
        if std::mem::take(&mut self.dashboard.device_menu_open) {
            self.focus_device_trigger(window, cx);
        }
        self.dashboard.escape_hover();
    }

    /// The accounting for a Dashboard period: the period, a native range for
    /// today's calendar, or the History-derived range (like
    /// `current_period`, for any period).
    pub(crate) fn dashboard_period(&self, kind: PeriodKind) -> Option<&Period> {
        self.dashboard_accounting(kind).map(|(period, _)| period)
    }

    /// `resolvePeriodData` with its `accountingStatus`; `None` is
    /// `unavailable`.
    pub(crate) fn dashboard_accounting(&self, kind: PeriodKind) -> Option<(&Period, work::Accounting)> {
        use work::Accounting;
        if self.sync.active() {
            // Without every device's History a synced range has no total.
            let period = self.synced_period(kind)?;
            // A published range without some device's record is partial.
            let partial = kind.is_range() && self.sync_range_uncovered(kind);
            return Some((period, if partial { Accounting::Partial } else { Accounting::Ready }));
        }
        if !kind.is_range() {
            return Some((self.summary.period(kind), Accounting::Ready));
        }
        let today = tm_collector::graph::local_today_key();
        let expected = tm_core::ranges::range_for(kind, &today, self.week_starts_on);
        if expected.is_some()
            && self.summary.range_windows.get(&kind) == expected.as_ref()
            && let Some(period) = self.summary.range(kind)
        {
            return Some((period, Accounting::Ready));
        }
        resolve_range(self.range_fallback.get(&kind), self.range_partial.get(&kind))
    }

    /// Live Velocity input (`desktopLiveRates`): the shared live token rate
    /// (`dashboard_live_velocity`) in the saved `tokenRateMode`
    /// (`state.rateMode`, dashboard.js:5366).
    pub(crate) fn dashboard_live_rate(&self) -> Option<model_velocity::Velocity> {
        self.dashboard_live_velocity(self.token_rate_burn())
    }

    /// The Subscriptions tab (`subscriptionsView.js`, M8c: `subscriptions.rs`).
    pub(crate) fn render_dashboard_subscriptions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        Some(self.render_dashboard_subscriptions_tab(window, cx))
    }

    /// `#dashShell`
    /// The Dashboard view body: its header, then the scrolling pane, with
    /// its overlays (drawer, settings, tooltip) over the body.
    pub(crate) fn render_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_demo_history();
        motion::prune();
        // The period comes from the main window's tabs.
        if self.dashboard.period != self.period {
            self.dashboard.period = self.period;
            self.dashboard.drawer = None;
            self.dashboard.hover = None;
            self.dashboard.motion_started = Some(std::time::Instant::now());
        }
        self.dashboard.follow_stage_scroll();
        // Every panel of this frame reads one overview.
        self.begin_overview_frame();
        self.poll_ip(window, cx);
        let header = self.render_dashboard_header(window, cx);
        let pane = match self.dashboard.tab {
            Tab::Activity => self.render_dashboard_overview(window, cx),
            Tab::Trends => self.render_dashboard_trends(window, cx),
            Tab::Subscriptions => {
                self.render_dashboard_subscriptions(window, cx).unwrap_or_else(|| div().flex_1().into_any_element())
            }
            Tab::IpCheck => self.render_dashboard_ip_check(cx),
        };
        let body = div()
            .id("dash-view")
            .relative()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(header)
            .child(
                // `.dash-stage`: the scrolling column.
                div()
                    .id("dash-stage")
                    .test_support()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.dashboard.stage_scroll)
                    // A wheel no topology column took scrolls the page, and
                    // the rest of its gesture does too.
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                        this.dashboard.topology_latch.page(event, std::time::Instant::now());
                    }))
                    .child(
                        // `.dash-pane`
                        div()
                            .w_full()
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .pb(px(6.))
                            // `animateSectionReveal` on the first render of a tab.
                            .opacity(motion::reveal(self.dashboard.tab.id()))
                            .child(pane),
                    ),
            )
            .children(self.render_dashboard_overlays(window, cx))
            .map(|el| {
                // Keep rendering while a motion tween moves.
                if motion::take_pending() {
                    request_frame(cx);
                }
                el
            })
            .into_any_element();
        // Listeners between frames read fresh data.
        work::end_overview_frame();
        body
    }

    /// Whether the view is narrower than upstream's one-column breakpoint
    /// (`@media (max-width: 960px)`: the bands stack).
    pub(crate) fn dashboard_narrow(&self) -> bool {
        self.viewport_width <= 960.
    }

    /// `.dash-header` inside the view: the device scope, the
    /// Overview / Trends / Subscriptions tabs, refresh and settings (the
    /// period tabs and window buttons are the main window's).
    fn render_dashboard_header(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab_bar = ui::seg(
            "dash-tabs",
            Tab::ALL
                .into_iter()
                .map(|tab| {
                    ui::SegItem::new(
                        SharedString::from(format!("dash-tab-{}", tab.id())),
                        t(tab.label_key()),
                        tab == self.dashboard.tab,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.dashboard.tab != tab {
                            this.dashboard.tab = tab;
                            motion::reset("reveal:");
                            this.dashboard.hover = None;
                            this.dashboard.drawer = None;
                            this.settings_panel.open_select = None;
                            this.dashboard.motion_started = Some(std::time::Instant::now());
                            cx.notify();
                        }
                    }))
                })
                .collect(),
            ui::SegSize::Sm,
        )
        // In the narrowest windows the tabs take a second line.
        .max_w_full()
        .flex_wrap();
        let refreshing = if self.dashboard.tab == Tab::IpCheck {
            self.dashboard.ip_check.checking_manually()
        } else {
            self.dashboard.refreshing_until.is_some_and(|u| u > std::time::Instant::now())
        };
        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .child(
                ui::icon_button("dash-refresh")
                    .child(
                        svg()
                            .path(ui_icon("actions", if refreshing { "spinner" } else { "refresh" }))
                            .size(px(13.))
                            .text_color(theme::text()),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        if this.dashboard.tab == Tab::IpCheck {
                            this.check_ip(Trigger::Manual(Page::Tab), cx);
                            return;
                        }
                        if this.dashboard.tab == Tab::Activity {
                            this.check_ip(Trigger::Manual(Page::Overview), cx);
                        }
                        this.refresh_now(cx);
                        this.refresh_limits();
                        this.dashboard.refreshing_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_millis(1400));
                        cx.spawn(async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_millis(1400)).await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                        cx.notify();
                    })),
            )
            .child(
                ui::icon_button("dash-settings-trigger")
                    .map(|el| crate::ui::popover_trigger(el, "dash-settings"))
                    // Sliders, not upstream's gear: the footer's gear opens the
                    // app's Settings (user decision).
                    .child(svg().path(ui_icon("settings", "general")).size(px(13.)).text_color(theme::text()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dashboard.settings_open = !this.dashboard.settings_open;
                        this.dashboard.quota_order_open = false;
                        cx.notify();
                    })),
            );
        let device = self.render_dashboard_device_trigger(window, cx);
        div()
            .id("dash-header")
            .flex_none()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .flex_1()
                    // Room for "All Fleet"; with less, the tabs and buttons
                    // move to a line of their own.
                    .min_w(px(if device.is_some() { 110. } else { 0. }))
                    .flex()
                    .items_center()
                    .children(device),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_end()
                    .gap(px(6.))
                    .max_w_full()
                    .child(tab_bar)
                    .child(actions),
            )
            .into_any_element()
    }
}

/// `buildLiveVelocityModel` output the card draws (M8d feeds it).
pub mod model_velocity {
    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct VelocityModel {
        pub id: String,
        pub value: f64,
        pub device: Option<String>,
    }

    #[derive(Debug, Clone, Default, PartialEq)]
    pub struct Velocity {
        pub has_sample: bool,
        pub idle: bool,
        pub primary_value: f64,
        pub secondary_value: Option<f64>,
        /// Spark points `(x 0..144, y 0..59)`.
        pub points: Vec<(f32, f32)>,
        pub models: Vec<VelocityModel>,
    }
}

/// Draw the next display frame while a Dashboard motion runs (upstream's
/// `requestAnimationFrame`): the shell turns it into
/// `window.request_animation_frame()`, paced by the display link. (A
/// 16ms timer after each render added the render time to every frame and
/// drifted against vsync, so the flow and column scrolling stuttered.)
pub(crate) fn request_frame(_cx: &mut Context<TokenMonitor>) {
    crate::shell::request_frame();
}

#[cfg(test)]
mod period_tests {
    use super::*;

    /// A local device never reads as unavailable for a range today is in,
    /// including before its History has loaded.
    #[::core::prelude::v1::test]
    fn range_accounting() {
        let (history, today) = (Period::default(), Period::default());
        let status = |h, t| resolve_range(h, t).map(|(_, a)| a);
        assert_eq!(status(Some(&history), Some(&today)), Some(work::Accounting::Ready));
        assert_eq!(status(None, Some(&today)), Some(work::Accounting::Partial));
        assert_eq!(status(None, None), None);
    }
}
