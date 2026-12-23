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
//! Slots left for the other M8 packages: the 3D stage view
//! (`activitySkyline3d.js`, M8b) and the Subscriptions tab
//! (`subscriptionsView.js`, M8c) call [`TokenMonitor::render_dashboard_skyline`]
//! and [`TokenMonitor::render_dashboard_subscriptions`]; the Live Velocity
//! card reads [`TokenMonitor::dashboard_live_rate`] (M8d live rate).

mod drawer;
pub mod model;
mod motion;
mod overview;
mod panel;
pub mod settings;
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
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::t;
use crate::theme::{self, ts};

pub use model::{Axis, Metric};

/// `state.tab`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Activity,
    Trends,
    Subscriptions,
}

impl Tab {
    pub const ALL: [Tab; 3] = [Tab::Activity, Tab::Trends, Tab::Subscriptions];

    fn id(self) -> &'static str {
        match self {
            Tab::Activity => "activity",
            Tab::Trends => "trends",
            Tab::Subscriptions => "subscriptions",
        }
    }

    fn label_key(self) -> &'static str {
        match self {
            Tab::Activity => "dashboard.tab.activity",
            Tab::Trends => "dashboard.tab.trends",
            Tab::Subscriptions => "dashboard.tab.subscriptions",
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
    /// A session row (its `Period.sessions` key). `back` is the group it
    /// was opened from and the member's index (`returnToGroup`,
    /// `memberIndex`).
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
    /// `state.rateMode`: `speed` (tok/s) or `burn` (TPM).
    pub rate_burn: bool,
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
    /// Each topology column's scroll offset (devices, workspaces, sessions).
    pub topology_scroll: [f32; 3],
    /// The Live Flow canvas width of the last frame (card layout).
    pub topology_width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The Trends chart's width and left edge of the last frame.
    pub chart_width: std::rc::Rc<std::cell::Cell<f32>>,
    pub chart_origin: std::rc::Rc<std::cell::Cell<Pixels>>,
    /// The stat capsule's width of the last frame (`balanceStatCards`).
    pub cards_width: std::rc::Rc<std::cell::Cell<f32>>,
    /// The 2D heatmap's grid origin, pitch and cell size of the last frame.
    pub heat_geometry: std::rc::Rc<std::cell::Cell<(Point<Pixels>, f32, f32)>>,
    /// The widget's size before the Dashboard took the window.
    pub return_size: Option<Size<Pixels>>,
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
    /// `renderedFixedCalendar`: the range period and local day last drawn.
    pub rendered_calendar: Option<(PeriodKind, String)>,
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
            rate_burn: false,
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
            topology_scroll: [0.; 3],
            topology_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            chart_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            chart_origin: std::rc::Rc::new(std::cell::Cell::new(px(0.))),
            cards_width: std::rc::Rc::new(std::cell::Cell::new(0.)),
            heat_geometry: std::rc::Rc::new(std::cell::Cell::new((Point::default(), 1., 1.))),
            return_size: None,
            motion_started: None,
            flow_epoch: std::time::Instant::now(),
            refreshing_until: None,
            quota_handle_focus: Default::default(),
            drawer_scroll: ScrollHandle::new(),
            drawer_group_scroll: Point::default(),
            rendered_calendar: None,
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

impl TokenMonitor {
    /// `dashboard:open` (`createDashboardWindow`): show the Dashboard in the
    /// main window at its saved (or default) size.
    pub(crate) fn open_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_main_window(window, cx);
        if self.dashboard.open {
            return;
        }
        self.view_menu_open = false;
        self.settings_open = false;
        self.dashboard.open = true;
        self.dashboard.motion_started = Some(std::time::Instant::now());
        // `state.motion = 'entry'`: bars, rows and the heatmap play in.
        motion::reset_all();
        self.dashboard.flow_epoch = std::time::Instant::now();
        // `populatePeriodSelect`: the current selection when visible, else
        // the default usage range or the first tab.
        let tabs = self.dashboard_period_tabs();
        if !tabs.contains(&self.dashboard.period) {
            let default = self.settings.month_mode();
            self.dashboard.period = if tabs.contains(&default) { default } else { tabs[0] };
        }
        self.dashboard.heatmap_metric = match self.settings.dashboard.heatmap_metric.as_deref() {
            Some("tokens") => Metric::Tokens,
            _ => Metric::Cost,
        };
        self.dashboard.return_size = Some(window.bounds().size);
        if !crate::native::driver_session() {
            let (w, h) = self
                .settings
                .dashboard
                .window_bounds
                .map(|b| (b.width.max(settings::MIN_WINDOW.0), b.height.max(settings::MIN_WINDOW.1)))
                .unwrap_or(settings::DEFAULT_WINDOW);
            // `restoredDashboardBounds`: never larger than the work area.
            let area = window.display(cx).map(|d| d.visible_bounds().size);
            let (w, h) = match area {
                Some(a) => (w.min(f64::from(a.width)), h.min(f64::from(a.height))),
                None => (w, h),
            };
            window.resize(size(px(w as f32), px(h as f32)));
        } else {
            window.resize(size(px(settings::DEFAULT_WINDOW.0 as f32), px(settings::DEFAULT_WINDOW.1 as f32)));
        }
        self.apply_dashboard_window(window, cx);
        cx.notify();
    }

    /// `dashboard:close`: back to the widget at its previous size.
    pub(crate) fn close_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.dashboard.open {
            return;
        }
        self.dashboard.open = false;
        self.dashboard.drawer = None;
        self.dashboard.settings_open = false;
        self.dashboard.device_menu_open = false;
        self.dashboard.hover = None;
        if let Some(size) = self.dashboard.return_size.take() {
            window.resize(size);
        }
        self.apply_dashboard_window(window, cx);
        cx.notify();
    }

    /// `dashboardPeriodTabs(settings)`
    pub(crate) fn dashboard_period_tabs(&self) -> Vec<PeriodKind> {
        let s = &self.settings.dashboard;
        if !s.follow_period_tabs {
            return s.period_choices().into_iter().filter_map(PeriodKind::from_id).collect();
        }
        let order = self.custom_period_tabs();
        if !order.is_empty() {
            return order;
        }
        vec![PeriodKind::Today, self.settings.month_mode(), PeriodKind::AllTime]
    }

    /// The accounting for a Dashboard period: the period, a native range for
    /// today's calendar, or the History-derived range (like
    /// `current_period`, for any period).
    pub(crate) fn dashboard_period(&self, kind: PeriodKind) -> Option<&Period> {
        if self.sync.active()
            && let Some(period) = self.synced_period(kind)
        {
            return Some(period);
        }
        if !kind.is_range() {
            return Some(self.summary.period(kind));
        }
        let today = tm_collector::graph::local_today_key();
        let expected = tm_core::ranges::range_for(kind, &today, self.week_starts_on);
        if expected.is_some() && self.summary.range_windows.get(&kind) == expected.as_ref() {
            return self.summary.range(kind);
        }
        self.range_fallback.get(&kind)
    }

    /// Live Velocity input (`desktopLiveRates`). The live token rate is M8d;
    /// until it lands there is no sample and the card shows its waiting
    /// state like upstream before the first sample.
    pub(crate) fn dashboard_live_rate(&self) -> Option<model_velocity::Velocity> {
        self.dashboard_live_velocity(self.dashboard.rate_burn)
    }

    /// The 3D stage view (`activitySkyline3d.js`, M8b). Empty until that
    /// package fills it in.
    pub(crate) fn render_dashboard_skyline(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// The Subscriptions tab (`subscriptionsView.js`, M8c). Empty until that
    /// package fills it in.
    pub(crate) fn render_dashboard_subscriptions(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// `#dashShell`
    pub(crate) fn render_dashboard(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_demo_history();
        motion::prune();
        let header = self.render_dashboard_header(window, cx);
        let pane = match self.dashboard.tab {
            Tab::Activity => self.render_dashboard_overview(window, cx),
            Tab::Trends => self.render_dashboard_trends(window, cx),
            Tab::Subscriptions => {
                self.render_dashboard_subscriptions(cx).unwrap_or_else(|| div().flex_1().into_any_element())
            }
        };
        let background = crate::shell::background_layer(
            self.settings.appearance.background_image_opacity,
            theme::glass_rgb(),
            px(14.),
        );
        let solid = self.settings.dashboard.backdrop == "solid";
        div()
            .id("dash-shell")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .rounded(px(14.))
            .bg(if solid {
                gpui_kit::rgb(theme::glass_rgb())
            } else {
                crate::settings::appearance::shell_background(theme::glass())
            })
            .font_family(theme::ui_font())
            .text_size(ts(11.))
            .line_height(relative(1.2))
            .text_color(theme::text())
            .children(background)
            .child(header)
            .child(
                // `.dash-stage`: the scrolling column.
                div().id("dash-stage").test_support().flex_1().min_h_0().overflow_y_scroll().child(
                    // `.dash-pane`
                    div()
                        .w_full()
                        .flex()
                        .flex_col()
                        .gap(px(14.))
                        .pt(px(5.))
                        .px(px(22.))
                        .pb(px(24.))
                        .max_w(px(1380.))
                        .mx_auto()
                        // `animateSectionReveal` on the first render of a tab.
                        .opacity(motion::reveal(self.dashboard.tab.id()))
                        .child(pane),
                ),
            )
            .children(self.render_dashboard_overlays(window, cx))
            .into_any_element()
    }

    /// `.dash-header`
    fn render_dashboard_header(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let draggable = crate::native::window_behavior::profile(&self.settings.dashboard.window_behavior).draggable;
        let tabs = self.dashboard_period_tabs();
        let period_off = self.dashboard.tab != Tab::Activity && self.dashboard.tab != Tab::Trends;
        let period_seg = ui::seg(
            "dash-period",
            tabs.iter()
                .map(|p| {
                    let p = *p;
                    let active = p == self.dashboard.period;
                    ui::SegItem::new(
                        SharedString::from(format!("dash-period-{}", p.id())),
                        t(&format!("dashboard.period.{}", p.id())),
                        active,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.dashboard.period != p {
                            this.dashboard.drawer = None;
                            this.dashboard.hover = None;
                            this.dashboard.period = p;
                            this.dashboard.motion_started = Some(std::time::Instant::now());
                            cx.notify();
                        }
                    }))
                })
                .collect(),
            ui::SegSize::Md,
        )
        .when(period_off, |el| el.opacity(0.).invisible());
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
                    .tab()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if this.dashboard.tab != tab {
                            this.dashboard.tab = tab;
                            motion::reset("reveal:");
                            this.dashboard.hover = None;
                            this.dashboard.drawer = None;
                            this.dashboard.motion_started = Some(std::time::Instant::now());
                            cx.notify();
                        }
                    }))
                })
                .collect(),
            ui::SegSize::Md,
        );
        let refreshing = self.dashboard.refreshing_until.is_some_and(|u| u > std::time::Instant::now());
        let actions = div()
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .child(
                ui::icon_button("dash-refresh")
                    .child(
                        svg()
                            .path(ui_icon("actions", if refreshing { "spinner" } else { "refresh" }))
                            .size(px(14.))
                            .text_color(theme::text()),
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.refresh_now(cx);
                        this.refresh_limits();
                        this.dashboard.refreshing_until =
                            Some(std::time::Instant::now() + std::time::Duration::from_millis(1400));
                        cx.spawn_in(window, async move |this, cx| {
                            cx.background_executor().timer(std::time::Duration::from_millis(1400)).await;
                            let _ = this.update(cx, |_, cx| cx.notify());
                        })
                        .detach();
                        cx.notify();
                    })),
            )
            .child(
                ui::icon_button("dash-settings-trigger")
                    .child(svg().path(ui_icon("actions", "settings")).size(px(14.)).text_color(theme::text()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dashboard.settings_open = !this.dashboard.settings_open;
                        this.dashboard.quota_order_open = false;
                        cx.notify();
                    })),
            )
            .child(ui::icon_button("dash-min").child("−").on_click(|_, window, _| window.minimize_window()))
            .child(
                ui::icon_button("dash-close")
                    .child("×")
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.close_dashboard(window, cx))),
            );

        let brand = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(
                svg()
                    .path(brand_icon("token-monitor"))
                    .size(px(14.))
                    .flex_none()
                    .opacity(0.9)
                    .text_color(theme::text()),
            )
            .children(self.render_dashboard_device_trigger(cx));
        div()
            .id("dash-header")
            .flex_none()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(9.))
            .px(px(22.))
            .on_mouse_down(MouseButton::Left, move |event, window, _| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                } else if draggable {
                    window.start_window_move();
                }
            })
            .child(div().flex_1().flex_basis(px(0.)).min_w_0().child(brand))
            .child(div().flex().items_center().gap(px(10.)).min_w_0().child(period_seg).child(tab_bar))
            .child(div().flex_1().flex_basis(px(0.)).flex().justify_end().child(actions))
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

/// Repaint on the next ~frame while a Dashboard motion runs.
pub(crate) fn request_frame(cx: &mut Context<TokenMonitor>) {
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
        let _ = this.update(cx, |_, cx| cx.notify());
    })
    .detach();
}

/// The open Dashboard's `dashboardBackdrop` (`None` while it is closed).
static BACKDROP: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

fn set_backdrop(value: Option<String>) {
    if let Ok(mut b) = BACKDROP.write() {
        *b = value;
    }
}

/// `dashboardBackdrop === 'solid'` while the Dashboard is open.
pub(crate) fn backdrop_solid() -> bool {
    BACKDROP.read().ok().and_then(|b| b.clone()).as_deref() == Some("solid")
}

/// `dashboardMaterialSettings(source)`: the appearance the main window's
/// material follows while the Dashboard is open (`None` = the widget's own).
pub(crate) fn material_source(
    source: &crate::settings::appearance::AppearanceSettings,
) -> Option<crate::settings::appearance::AppearanceSettings> {
    let mode = BACKDROP.read().ok().and_then(|b| b.clone())?;
    let mut s = source.clone();
    match mode.as_str() {
        "inherit" => {}
        "solid" => s.system_glass = false,
        other if cfg!(target_os = "macos") => {
            s.system_glass = true;
            s.mac_backdrop = other.to_string();
        }
        other => {
            s.system_glass = true;
            s.windows_backdrop = other.to_string();
        }
    }
    Some(s)
}

impl TokenMonitor {
    /// `applyDashboardWindowBehavior` + `syncNativeMaterialVisibility` for
    /// the Dashboard (or back to the widget's when it closes).
    pub(crate) fn apply_dashboard_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.dashboard.open {
            set_backdrop(Some(self.settings.dashboard.backdrop.clone()));
            crate::native::window_behavior::apply_profile(
                window,
                crate::native::window_behavior::profile(&self.settings.dashboard.window_behavior),
            );
        } else {
            set_backdrop(None);
            self.apply_window_settings(window, cx);
        }
        crate::settings::appearance::AppearanceSettings::sync_current_material(window);
        window.refresh();
    }
}
