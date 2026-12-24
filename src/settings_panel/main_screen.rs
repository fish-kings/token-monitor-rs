//! Main section (`#mainSettingsDetails`): the Main Screen master-detail pair
//! (view order and visibility in `#viewDisplayList`, the selected view's
//! settings in `#mainViewInspector`) and the Stats & currency card.
//!
//! View ordering follows `viewDisplayPreferences.js` and
//! `shownViewDisplayOrder` / `onViewDisplayReorder` in `app.js`. The
//! inspectors follow `MAIN_VIEW_SETTINGS` (`app.js:11989`): Home
//! (`main_home.rs`), Limits, Models, Projects, Sessions and Status. The
//! Stats & currency card carries the usage range buttons editor
//! (`#periodTabSettings`, `periodTabOrder`), the default usage range,
//! currency and exchange rate.

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::json;
use tm_core::PeriodKind;

use super::controls::{OnAct, SelectOption, inline_options, item_desc, item_title, note, settings_item, switch};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::settings::defaults;
use crate::theme::{self, alpha};
use crate::views::View;

#[path = "main_home.rs"]
mod home;

/// The Main section's per-visit UI state.
#[derive(Default)]
pub struct MainPanelState {
    /// `HOME_MODULE_SUBGROUPS` whose nested settings are open (kept across
    /// visits, like upstream's `state.home*SettingsExpanded`).
    pub home_expanded: Vec<&'static str>,
    /// `state.homeLimitProvidersOpen`: the Home limit providers sub-page.
    pub home_limit_providers_open: bool,
    /// The Home page's number fields (`homeModuleCounts`, `homeLimitAccountCount`).
    pub count_inputs: Vec<(&'static str, Entity<InputState>)>,
    /// `#periodTabsError` is showing.
    pub period_tabs_error: bool,
    /// Focus of each `.preference-order-handle` and shown period chip, so
    /// a keyboard move keeps focus on the moved item.
    pub focus: std::cell::RefCell<std::collections::HashMap<String, FocusHandle>>,
    pub subscriptions: Vec<Subscription>,
}

/// `PERIOD_TAB_OPTIONS`
const PERIOD_TAB_OPTIONS: [PeriodKind; 7] = [
    PeriodKind::Today,
    PeriodKind::Yesterday,
    PeriodKind::Week,
    PeriodKind::Last7,
    PeriodKind::Month,
    PeriodKind::Last30,
    PeriodKind::AllTime,
];
/// `MIN_PERIOD_TABS` / `MAX_PERIOD_TABS`
const MIN_PERIOD_TABS: usize = 3;
const MAX_PERIOD_TABS: usize = 6;
/// `SERVICE_STATUS_REFRESH_OPTIONS`
const SERVICE_STATUS_REFRESH_DEFAULT: u64 = 60_000;

/// `periodLabelKey(period)`: the range's full name.
fn period_label_key(period: PeriodKind) -> String {
    match period {
        PeriodKind::Today | PeriodKind::AllTime => format!("trayComposer.period.{}", period.id()),
        other => format!("periodRange.{}", other.id()),
    }
}

/// `VIEW_DISPLAY_OPTIONS` ids, in upstream default order.
pub const VIEW_IDS: [&str; 10] =
    ["home", "limits", "tool", "model", "project", "session", "device", "trends", "subscriptions", "status"];

pub fn view_id(view: View) -> &'static str {
    match view {
        View::Home => "home",
        View::Limits => "limits",
        View::Tools => "tool",
        View::Models => "model",
        View::Projects => "project",
        View::Sessions => "session",
        View::Devices => "device",
        View::Trends => "trends",
        View::Subscriptions => "subscriptions",
        View::Status => "status",
    }
}

pub fn view_for_id(id: &str) -> Option<View> {
    View::ALL.into_iter().find(|v| view_id(*v) == id)
}

/// `viewLabel`: `views.<id>`.
pub fn view_label(view: View) -> SharedString {
    t(&format!("views.{}", view_id(view)))
}

fn csv_ids(value: &str) -> impl Iterator<Item = String> + '_ {
    value.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty())
}

/// `normalizeViewDisplayOrder`: known ids from the saved order, then the rest.
pub fn normalize_view_order(value: &str) -> Vec<&'static str> {
    let mut order: Vec<&'static str> = Vec::new();
    for id in csv_ids(value) {
        if let Some(known) = VIEW_IDS.iter().find(|k| **k == id)
            && !order.contains(known)
        {
            order.push(known);
        }
    }
    for id in VIEW_IDS {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

/// `normalizeHiddenViews`: known ids; hiding every view hides none.
pub fn normalize_hidden_views(value: &str) -> Vec<&'static str> {
    let mut hidden: Vec<&'static str> = Vec::new();
    for id in csv_ids(value) {
        if let Some(known) = VIEW_IDS.iter().find(|k| **k == id)
            && !hidden.contains(known)
        {
            hidden.push(known);
        }
    }
    if hidden.len() >= VIEW_IDS.len() { Vec::new() } else { hidden }
}

/// `effectiveViewDisplayOrderValue`: a custom order always starts at Home.
pub fn effective_view_order(value: &str) -> Vec<&'static str> {
    let has_custom = csv_ids(value).next().is_some();
    let mut order = normalize_view_order(value);
    if has_custom && !csv_ids(value).any(|id| id == "home") {
        order.retain(|id| *id != "home");
        order.insert(0, "home");
    }
    order
}

/// `mergeSubsetOrder`: write a reordered subset back into its own slots.
pub fn merge_subset_order(full: &[&'static str], subset: &[&'static str]) -> Vec<&'static str> {
    let mut pending = subset.iter();
    full.iter().map(|id| if subset.contains(id) { *pending.next().unwrap_or(id) } else { *id }).collect()
}

/// `onViewDisplayReorder` on the shown list: the new full order value.
pub fn reorder_shown(full: &[&'static str], shown: &[&'static str], id: &str, target: usize) -> Option<String> {
    let from = shown.iter().position(|s| *s == id)?;
    let target = target.min(shown.len().saturating_sub(1));
    if from == target {
        return None;
    }
    let mut shown = shown.to_vec();
    let item = shown.remove(from);
    shown.insert(target, item);
    Some(merge_subset_order(full, &shown).join(","))
}

/// The row being dragged in `#viewDisplayList` (also its drag preview).
#[derive(Clone)]
pub(crate) struct DraggedView {
    view: View,
    label: SharedString,
}

impl Render for DraggedView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // `.view-preference-row.dragging`
        div()
            .h(px(28.))
            .w(px(96.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(8.))
            .rounded(px(7.))
            .bg(alpha(theme::panel_rgb(), 0.96))
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.62))
            .text_size(theme::ts(11.))
            .font_family(theme::ui_font())
            .text_color(theme::text())
            .child(svg().path(self.view.icon()).size(px(13.)).flex_none().text_color(theme::text()))
            .child(div().min_w_0().truncate().child(self.label.clone()))
    }
}

impl TokenMonitor {
    /// `disabledViewIds`: features switched off.
    pub(crate) fn view_disabled(&self, view: View) -> bool {
        match view {
            View::Trends => !self.settings.history_enabled,
            View::Projects => !self.settings.collect.projects,
            // `limitViewAvailable()`: some provider is switched on.
            View::Limits => {
                !self.settings.limits_enabled
                    || self
                        .settings
                        .limit_providers
                        .as_deref()
                        .is_some_and(|l| tm_core::limits::catalog::parse_limit_providers(Some(l)).is_empty())
            }
            _ => false,
        }
    }

    /// Called when the panel opens (`resetMainViewSettings`), and to create
    /// the Home page's number fields, which need the window.
    pub(crate) fn open_main_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_panel.main.home_limit_providers_open = false;
        self.settings_panel.main.period_tabs_error = false;
        self.ensure_home_count_inputs(window, cx);
    }

    /// Every ported-or-planned view in the saved display order.
    pub(crate) fn ordered_views(&self) -> Vec<View> {
        effective_view_order(&self.settings.view_display_order).into_iter().filter_map(view_for_id).collect()
    }

    /// `visibleViewOrder`: the views the switcher lists.
    pub(crate) fn switcher_views(&self) -> Vec<View> {
        let hidden = normalize_hidden_views(&self.settings.hidden_views);
        let available: Vec<View> = self.ordered_views().into_iter().filter(|v| !self.view_disabled(*v)).collect();
        let visible: Vec<View> = available.iter().copied().filter(|v| !hidden.contains(&view_id(*v))).collect();
        if visible.is_empty() { available.into_iter().take(1).collect() } else { visible }
    }

    /// `visibleViewCount` and the number of views offered.
    pub(crate) fn view_counts(&self) -> (usize, usize) {
        let hidden = normalize_hidden_views(&self.settings.hidden_views);
        let total = View::ALL.len();
        let visible = View::ALL.iter().filter(|v| !hidden.contains(&view_id(**v)) && !self.view_disabled(**v)).count();
        (visible, total)
    }

    /// `preferredViewId`: leave a view the switcher no longer offers.
    pub(crate) fn ensure_view_visible(&mut self) {
        let views = self.switcher_views();
        if !views.contains(&self.view)
            && let Some(first) = views.first()
        {
            self.view = *first;
            self.home_return_visible = false;
        }
    }

    fn shown_view_ids(&self) -> (Vec<&'static str>, Vec<&'static str>) {
        let full = effective_view_order(&self.settings.view_display_order);
        let shown = self.switcher_views().into_iter().map(view_id).collect();
        (full, shown)
    }

    fn reorder_view(&mut self, view: View, target: usize, cx: &mut Context<Self>) {
        let (full, shown) = self.shown_view_ids();
        if let Some(order) = reorder_shown(&full, &shown, view_id(view), target) {
            self.settings.view_display_order = order;
            self.save_settings();
            cx.notify();
        }
    }

    /// `onMainViewVisibilityToggle`
    fn toggle_view_visibility(&mut self, view: View, cx: &mut Context<Self>) {
        let id = view_id(view);
        let mut hidden = normalize_hidden_views(&self.settings.hidden_views);
        if view == View::Projects && !self.settings.collect.projects {
            // `setProjectsEnabled(true)` also shows the view.
            hidden.retain(|h| *h != id);
            self.settings.hidden_views = hidden.join(",");
            self.set_projects_enabled(true, cx);
            return;
        }
        if hidden.contains(&id) {
            hidden.retain(|h| *h != id);
        } else {
            hidden.push(id);
        }
        self.settings.hidden_views = hidden.join(",");
        self.ensure_view_visible();
        self.save_settings();
        cx.notify();
    }

    fn set_projects_enabled(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.settings.collect.projects = enabled;
        self.ensure_view_visible();
        self.save_settings();
        self.restart_collector(cx);
        cx.notify();
    }

    pub(crate) fn render_main_section(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .pt(px(2.))
            .child(self.render_main_view_layout(cx))
            .child(self.render_stats_currency(cx).mt(px(10.)))
    }

    /// `.main-view-layout`: 96px nav + inspector.
    fn render_main_view_layout(&mut self, cx: &mut Context<Self>) -> Div {
        let views = self.ordered_views();
        let shown = self.switcher_views();
        let selected = self.settings_panel.main_view.filter(|v| views.contains(v)).unwrap_or(View::Home);
        let off: Vec<View> = views.iter().copied().filter(|v| !shown.contains(v)).collect();
        let has_custom_order = csv_ids(&self.settings.view_display_order).next().is_some();
        let count = shown.len();

        let shown_rows: Vec<AnyElement> = shown
            .iter()
            .enumerate()
            .map(|(index, view)| self.render_view_row(*view, selected, Some(index), count, cx))
            .collect();
        let off_rows: Vec<AnyElement> =
            off.iter().map(|view| self.render_view_row(*view, selected, None, count, cx)).collect();

        let nav = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .min_w_0()
            .child(div().id("view-display-list").flex().flex_col().gap(px(2.)).children(shown_rows))
            .when(!off_rows.is_empty(), |el| {
                el.child(
                    div()
                        .mt(px(6.))
                        .flex()
                        .flex_col()
                        .gap(px(2.))
                        .child(
                            // `.main-view-hidden-label`
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .pl(px(8.))
                                .pr(px(2.))
                                .pt(px(4.))
                                .pb(px(2.))
                                .text_size(theme::ts(9.))
                                .text_color(theme::muted())
                                .child(t("settings.views.hiddenGroup"))
                                .child(div().flex_1().h(px(1.)).bg(alpha(theme::line_rgb(), 0.14))),
                        )
                        .children(off_rows),
                )
            })
            .child(
                // `.main-view-nav-footer`
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(4.))
                    .pt(px(6.))
                    .pl(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .text_size(theme::ts(9.))
                            .line_height(relative(1.3))
                            .opacity(0.8)
                            .text_color(theme::muted())
                            .child(t("settings.views.dragHint")),
                    )
                    .child(tool_header_action("reset-view-order", !has_custom_order).when(has_custom_order, |el| {
                        el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.settings.view_display_order.clear();
                            this.save_settings();
                            cx.notify();
                        }))
                    })),
            );

        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .min_w_0()
            .child(div().w(px(96.)).flex_none().child(nav))
            .child(self.render_main_view_inspector(selected, &shown, cx))
    }

    /// `.view-preference-row`
    fn render_view_row(
        &self,
        view: View,
        selected: View,
        index: Option<usize>,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let current = view == selected;
        let orderable = index.is_some();
        let disabled = self.view_disabled(view);
        let label = view_label(view);
        let group = SharedString::from(format!("view-pref-{}", view_id(view)));
        let row = div()
            .id(SharedString::from(format!("view-pref-{}", view_id(view))))
            .test_support()
            .group(group.clone())
            .flex()
            .items_center()
            .min_w_0()
            .h(px(28.))
            .rounded(px(7.))
            .border_1()
            .map(|el| {
                if current {
                    el.border_color(transparent_black())
                        .bg(alpha(theme::accent_rgb(), 0.12))
                        .text_color(theme::accent())
                } else {
                    el.border_color(if orderable { transparent_black().into() } else { alpha(theme::line_rgb(), 0.16) })
                        .text_color(theme::muted())
                        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)).text_color(theme::text()))
                }
            })
            .child(
                // `.main-view-tab`
                div()
                    .id(SharedString::from(format!("main-view-tab-{}", view_id(view))))
                    .test_support()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .h_full()
                    .pl(px(8.))
                    .pr(px(2.))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // `selectMainSettingsView` also leaves a sub-page.
                        this.settings_panel.main_view = Some(view);
                        this.settings_panel.main.home_limit_providers_open = false;
                        cx.notify();
                    }))
                    .child(svg().path(view.icon()).size(px(13.)).flex_none().text_color(if current {
                        theme::accent()
                    } else {
                        theme::muted()
                    }))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .when((!orderable || disabled) && !current, |el| el.opacity(0.72))
                            .child(label.clone()),
                    ),
            );
        match index {
            Some(index) => {
                let dragged = DraggedView { view, label };
                row.on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedView>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                    .on_drop(cx.listener(move |this, dragged: &DraggedView, _, cx| {
                        this.reorder_view(dragged.view, index, cx);
                    }))
                    .child(
                        // `.preference-order-handle`, shown on hover or focus.
                        self.order_handle(OrderTarget::View(view), count, cx)
                            .w(px(18.))
                            .opacity(0.)
                            .when(count > 1, |el| el.group_hover(group, |s| s.opacity(0.78)).focus(|s| s.opacity(1.))),
                    )
                    .into_any_element()
            }
            None => row
                .when(!disabled || view == View::Projects, |el| {
                    el.child(
                        // `.main-view-add`
                        div()
                            .id(SharedString::from(format!("main-view-add-{}", view_id(view))))
                            .test_support()
                            .flex_none()
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(transparent_black())
                            .text_color(theme::muted())
                            .cursor_pointer()
                            .hover(|s| {
                                s.border_color(theme::line_strong())
                                    .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                                    .text_color(theme::text())
                            })
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_view_visibility(view, cx)),
                            )
                            .child(div().text_size(px(14.)).line_height(px(14.)).child("+")),
                    )
                })
                .into_any_element(),
        }
    }

    /// `#mainViewInspector`
    fn render_main_view_inspector(&mut self, view: View, shown: &[View], cx: &mut Context<Self>) -> Div {
        let inspector = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .pt(px(10.))
            .px(px(10.))
            .pb(px(6.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.13))
            .rounded(px(10.))
            .bg(alpha(theme::overlay_rgb(), 0.035));
        if view == View::Home && self.settings_panel.main.home_limit_providers_open {
            // `.main-view-inspector.is-subpage`
            return inspector.child(self.render_home_limit_provider_page(cx));
        }
        let off = !shown.contains(&view);
        let last_visible = !off && shown.len() == 1;
        let unavailable = matches!(view, View::Trends | View::Limits) && self.view_disabled(view);
        let status: Option<SharedString> = if unavailable {
            Some(t(if view == View::Trends { "home.historyDisabled" } else { "settings.views.limitsUnavailable" }))
        } else if last_visible {
            Some(t("settings.views.lastVisible"))
        } else if off {
            Some(t("settings.views.hiddenGroup"))
        } else {
            None
        };
        let locked = last_visible || unavailable;
        let header = div()
            .flex()
            .items_center()
            .gap(px(9.))
            .min_w_0()
            .mb(px(4.))
            .child(
                // `.main-view-badge`
                div()
                    .size(px(26.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .bg(alpha(theme::accent_rgb(), 0.12))
                    .child(svg().path(view.icon()).size(px(14.)).text_color(theme::accent())),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .gap(px(1.))
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(theme::ts(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(view_label(view)),
                    )
                    .when_some(status, |el, s| {
                        el.child(div().text_size(theme::ts(9.)).text_color(theme::muted()).child(s))
                    }),
            )
            .child(switch("main-view-visibility", !off, locked).when(!locked, |el| {
                el.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_view_visibility(view, cx)))
            }));

        // `.main-view-link` to Usage collection while Trends is unavailable.
        let trend_link = (view == View::Trends && unavailable).then(|| {
            div()
                .id("main-view-trend-collection-link")
                .test_support()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_h(px(28.))
                .mx(px(-4.))
                .px(px(4.))
                .rounded(px(6.))
                .text_size(theme::ts(11.))
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)).text_color(theme::accent()))
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.open_trend_collection_settings(window, cx)),
                )
                .child(div().flex_1().min_w_0().truncate().child(t("settings.collection.usageCollection")))
                .child(
                    svg()
                        .path(ui_icon("actions", "chevron-down"))
                        .size(px(9.))
                        .flex_none()
                        .text_color(theme::muted())
                        .with_transformation(Transformation::rotate(radians(-std::f32::consts::FRAC_PI_2))),
                )
        });
        let settings: Option<Div> = match view {
            View::Home => Some(self.render_home_settings_list(cx)),
            View::Limits => Some(self.render_limits_view_settings(cx)),
            View::Models => Some(self.render_model_view_settings(cx)),
            View::Projects => Some(self.render_project_view_settings(cx)),
            View::Sessions => Some(self.render_session_view_settings(cx)),
            View::Status => Some(self.render_service_provider_list(cx)),
            _ => None,
        };
        inspector
            .child(header)
            .children(trend_link)
            .children(settings.map(|s| s.border_t_1().border_color(theme::row_divider())))
    }

    /// `renderLimitsViewSettingsList`: the quota history card's open mode.
    fn render_limits_view_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let mode = crate::settings::home::normalize_history_open_mode(&self.settings.home.limits_history_open_mode);
        let reset: Option<(&'static str, OnAct)> = (mode != "hover").then_some((
            "reset-limits-history-open-mode",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_limits_history_open_mode("hover", cx)
            }) as OnAct,
        ));
        let options = [("hover", "openModeHover"), ("click", "openModeClick"), ("off", "openModeOff")]
            .into_iter()
            .map(|(value, key)| SelectOption::new(value, t(&format!("limits.history.{key}"))))
            .collect();
        let select = self
            .render_select(
                "limits-history-open-mode",
                mode,
                options,
                |this, value, _, cx| this.set_limits_history_open_mode(value, cx),
                cx,
            )
            .max_w(relative(1.));
        div().flex().flex_col().child(nested_item(item_title(t("limits.history.openMode"), reset, cx), select))
    }

    fn set_limits_history_open_mode(&mut self, value: &str, cx: &mut Context<Self>) {
        let mode = crate::settings::home::normalize_history_open_mode(value);
        self.settings.home.limits_history_open_mode = mode.into();
        self.limits.prefs = self.limits.prefs.with("limitsHistoryOpenMode", Some(json!(mode)));
        self.save_settings();
        cx.notify();
    }

    /// `renderSessionSettingsList`: titles and the context gauge's metric.
    fn render_session_view_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let titles = self.settings.home.session_titles_enabled;
        let titles_row = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .min_h(px(30.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(div().min_w_0().child(t("settings.session.showTitles")))
            .child(switch("session-titles-enabled", titles, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.settings.home.session_titles_enabled = !titles;
                    this.save_settings();
                    cx.notify();
                },
            )));
        let metric = if self.settings.home.context_shows_used() { "used" } else { "remaining" };
        let reset: Option<(&'static str, OnAct)> = (metric != "used").then_some((
            "reset-session-context-metric",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_session_context_metric("used", cx)
            }) as OnAct,
        ));
        let options = ["used", "remaining"]
            .into_iter()
            .map(|m| SelectOption::new(m, t(&format!("settings.session.contextMetric.{m}"))))
            .collect();
        let control = inline_options(
            "session-context-metric",
            metric,
            options,
            |this, value, _, cx| this.set_session_context_metric(value, cx),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .child(titles_row)
            .child(note(t("settings.session.showTitlesNote")))
            .child(settings_item(item_title(t("settings.session.contextMetric"), reset, cx), control, false))
    }

    fn set_session_context_metric(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.home.session_context_metric = if value == "remaining" { "remaining" } else { "used" }.into();
        self.save_settings();
        cx.notify();
    }

    /// `renderServiceProviderList`: note + reset, the re-check interval, and
    /// the providers (eye to show/hide, handle to reorder).
    fn render_service_provider_list(&mut self, cx: &mut Context<Self>) -> Div {
        use crate::service_status::prefs as sp;
        let order = self.settings.service_provider_display_order.clone();
        let hidden_csv = sp::normalize_hidden(&self.settings.hidden_service_providers);
        let hidden: Vec<&str> = hidden_csv.split(',').filter(|s| !s.is_empty()).collect();
        let providers = sp::normalize_order(&order);
        let has_custom = sp::has_custom_order(&order);
        let count = providers.len();
        let header = div()
            .mb(px(2.))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(note(t("serviceStatus.providersNote")).flex_1().min_w_0())
            .child(tool_header_action("reset-service-provider-order", !has_custom).when(has_custom, |el| {
                el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.settings.service_provider_display_order.clear();
                    this.save_settings();
                    cx.notify();
                }))
            }));
        let current = self.settings.service_status_refresh_ms;
        let reset: Option<(&'static str, OnAct)> = (current != SERVICE_STATUS_REFRESH_DEFAULT).then_some((
            "reset-service-status-refresh",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_service_status_refresh(SERVICE_STATUS_REFRESH_DEFAULT, cx)
            }) as OnAct,
        ));
        let options = crate::service_status::REFRESH_VALUES
            .iter()
            .map(|ms| {
                let label = if *ms == 0 {
                    t("serviceStatus.refreshManual")
                } else {
                    t_with("serviceStatus.refreshMinutes", &[("n", &(ms / 60_000).to_string())])
                };
                SelectOption::new(ms.to_string(), label)
            })
            .collect();
        let select = self.render_select(
            "service-status-refresh",
            &current.to_string(),
            options,
            |this, value, _, cx| this.set_service_status_refresh(value.parse().unwrap_or(0), cx),
            cx,
        );
        // `.status-provider-interval`
        let interval = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_w_0()
            .min_h(px(28.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(div().flex_1().min_w_0().child(item_title(t("serviceStatus.refreshEvery"), reset, cx)))
            .child(select);
        let rows: Vec<AnyElement> = providers
            .iter()
            .copied()
            .enumerate()
            .map(|(index, id)| {
                let is_hidden = hidden.contains(&id);
                let label: SharedString = crate::service_status::provider(id).map(|p| p.label).unwrap_or(id).into();
                let dragged = DraggedPref { kind: PrefKind::StatusProvider, id, label: label.clone() };
                // `.status-provider-row`
                div()
                    .id(SharedString::from(format!("status-provider-row-{id}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .min_w_0()
                    .min_h(px(24.))
                    .rounded(px(6.))
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedPref>(|s, d, _, _| {
                        if d.kind == PrefKind::StatusProvider { s.bg(alpha(theme::accent_rgb(), 0.06)) } else { s }
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedPref, _, cx| {
                        if dragged.kind == PrefKind::StatusProvider {
                            let next =
                                sp::reorder_order(&this.settings.service_provider_display_order, dragged.id, index);
                            if next != sp::normalize_order(&this.settings.service_provider_display_order).join(",") {
                                this.settings.service_provider_display_order = next;
                                this.save_settings();
                                cx.notify();
                            }
                        }
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .when(is_hidden, |el| el.opacity(0.45))
                            .child(label),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(4.))
                            .child(
                                eye_button(SharedString::from(format!("status-provider-eye-{id}")), is_hidden)
                                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                        this.toggle_service_provider(id, cx)
                                    })),
                            )
                            .child(
                                self.order_handle(OrderTarget::StatusProvider(id), count, cx)
                                    .when(count <= 1, |el| el.opacity(0.34)),
                            ),
                    )
                    .into_any_element()
            })
            .collect();
        div().flex().flex_col().min_w_0().child(header).child(interval).children(rows)
    }

    fn set_service_status_refresh(&mut self, ms: u64, cx: &mut Context<Self>) {
        self.settings.service_status_refresh_ms =
            if crate::service_status::REFRESH_VALUES.contains(&ms) { ms } else { SERVICE_STATUS_REFRESH_DEFAULT };
        self.save_settings();
        cx.notify();
    }

    /// `onServiceProviderVisibilityToggle`: showing one fetches it at once.
    fn toggle_service_provider(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let hidden_csv = crate::service_status::prefs::normalize_hidden(&self.settings.hidden_service_providers);
        let mut hidden: Vec<&str> = hidden_csv.split(',').filter(|s| !s.is_empty()).collect();
        let showing = hidden.contains(&id);
        if showing {
            hidden.retain(|h| *h != id);
        } else {
            hidden.push(id);
        }
        self.settings.hidden_service_providers = hidden.join(",");
        self.save_settings();
        if showing {
            self.refresh_service_status(true, cx);
        }
        cx.notify();
    }

    /// `renderModelViewSettingsList`: Model ranking.
    fn render_model_view_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let metric = self.settings.model_ranking_metric.clone();
        let reset: Option<(&'static str, OnAct)> = (metric != defaults::MODEL_RANKING_METRIC).then_some((
            "reset-model-ranking",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_model_ranking(defaults::MODEL_RANKING_METRIC, cx)
            }) as OnAct,
        ));
        let title = item_title(t("settings.modelRanking.label"), reset, cx);
        let options = vec![
            SelectOption::new("tokens", t("settings.modelRanking.tokens")),
            SelectOption::new("cost", t("settings.modelRanking.cost")),
        ];
        let control = inline_options(
            "model-ranking",
            &metric,
            options,
            |this, value, _, cx| this.set_model_ranking(value, cx),
            cx,
        );
        div().flex().flex_col().child(settings_item(title, control, false))
    }

    fn set_model_ranking(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.model_ranking_metric = if value == "cost" { "cost" } else { "tokens" }.into();
        self.save_settings();
        cx.notify();
    }

    /// `renderProjectSettingsList`: Enable project tracking.
    fn render_project_view_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let enabled = self.settings.collect.projects;
        div().flex().flex_col().child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(10.))
                .min_h(px(30.))
                .text_size(theme::ts(11.))
                .text_color(theme::text())
                .child(div().min_w_0().child(t("settings.views.enableProjects")))
                .child(
                    switch("projects-enabled", enabled, false).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.set_projects_enabled(!enabled, cx)),
                    ),
                ),
        )
    }

    // ------------------------------------------------------- stats & currency

    /// `.main-numbers-group`: Currency and its exchange rate.
    fn render_stats_currency(&mut self, cx: &mut Context<Self>) -> Div {
        let code = self.settings.currency.clone();
        let reset: Option<(&'static str, OnAct)> = (code != defaults::CURRENCY).then_some((
            "reset-currency",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_currency(defaults::CURRENCY, window, cx)
            }) as OnAct,
        ));
        let title = item_title(t("settings.currency.label"), reset, cx);
        let options = tm_core::currency::CURRENCIES
            .iter()
            .map(|c| SelectOption::new(c.code, t(&format!("settings.currency.{}", c.code.to_lowercase()))))
            .collect();
        let select = self.render_select(
            "currency-select",
            &code,
            options,
            |this, value, window, cx| this.set_currency(value, window, cx),
            cx,
        );

        let rate_row = (code != "USD").then(|| self.render_currency_rate(&code, cx));

        // `.period-default-setting`: `periodMonthModeInput`.
        let mode = self.settings.month_mode();
        let range_reset: Option<(&'static str, OnAct)> = (mode != tm_core::PeriodKind::Month).then_some((
            "reset-period-month-mode",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_default_usage_range(tm_core::PeriodKind::Month, cx)
            }) as OnAct,
        ));
        let range_title = item_title(t("periodRange.settingsTitle"), range_reset, cx);
        let range_options = tm_core::PeriodKind::MONTH_MODES
            .iter()
            .map(|k| SelectOption::new(k.id(), t(&format!("periodRange.{}", k.id()))))
            .collect();
        let range_select = self.render_select(
            "period-month-mode",
            mode.id(),
            range_options,
            |this, value, _, cx| this.set_default_usage_range(tm_core::PeriodKind::month_mode(value), cx),
            cx,
        );
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .px(px(12.))
            .py(px(8.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(12.))
            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.main.statsCurrency")))
            .child(self.render_period_tab_settings(cx))
            // The default range belongs to the legacy MONTH slot only.
            .when(self.settings.appearance.period_tab_order.is_empty(), |el| {
                el.child(
                    settings_item(range_title, range_select, false).child(item_desc(t("periodRange.settingsNote"))),
                )
            })
            .child(settings_item(title, select, false).mt(px(8.)))
            .children(rate_row)
    }

    /// `shownPeriodOrder()`: the custom tabs, else the legacy three.
    fn shown_period_order(&self) -> Vec<PeriodKind> {
        let custom = self.custom_period_tabs();
        if !custom.is_empty() {
            return custom;
        }
        let middle = if self.period.slot() == PeriodKind::Month { self.period } else { self.settings.month_mode() };
        vec![PeriodKind::Today, middle, PeriodKind::AllTime]
    }

    /// `savePeriodTabOrder(order)`: normalized (fewer than three restores the
    /// legacy tabs), then the selection follows (`setRendererSettings`).
    fn save_period_tab_order(&mut self, order: Vec<PeriodKind>, cx: &mut Context<Self>) {
        let restoring = !self.settings.appearance.period_tab_order.is_empty();
        let ids: Vec<&str> = order.iter().map(|p| p.id()).collect();
        self.settings.appearance.period_tab_order = crate::app::normalize_period_tab_order(Some(&json!(ids)));
        if self.settings.appearance.period_tab_order.is_empty() {
            if restoring && self.period.slot() == PeriodKind::Month {
                let default = self.settings.month_mode();
                if self.period != default {
                    self.period = default;
                    self.period_menu_open = false;
                }
            }
        } else {
            self.ensure_visible_period();
        }
        self.settings_panel.main.period_tabs_error = self.settings.save().is_err();
        cx.notify();
    }

    /// A chip click: show or hide the range.
    fn toggle_period_tab(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        let mut order = self.shown_period_order();
        let limit = if order.contains(&period) { MIN_PERIOD_TABS } else { MAX_PERIOD_TABS };
        if order.len() == limit {
            return;
        }
        if order.contains(&period) {
            order.retain(|p| *p != period);
        } else {
            order.push(period);
        }
        self.save_period_tab_order(order, cx);
    }

    /// A chip dropped on a shown chip: reorder, or insert one from below.
    fn drop_period_tab(&mut self, dragged: &DraggedPeriod, index: usize, cx: &mut Context<Self>) {
        let mut order = self.shown_period_order();
        match order.iter().position(|p| *p == dragged.period) {
            Some(from) => {
                if from == index {
                    return;
                }
                let item = order.remove(from);
                order.insert(index.min(order.len()), item);
            }
            None => {
                if order.len() >= MAX_PERIOD_TABS {
                    return;
                }
                order.insert(index.min(order.len()), dragged.period);
            }
        }
        self.save_period_tab_order(order, cx);
    }

    /// `#periodTabSettings`: the shown row (drag to reorder), the ranges not
    /// shown, the hint and the save error.
    fn render_period_tab_settings(&mut self, cx: &mut Context<Self>) -> Stateful<Div> {
        let order = self.shown_period_order();
        let custom = !self.settings.appearance.period_tab_order.is_empty();
        let available: Vec<PeriodKind> = PERIOD_TAB_OPTIONS.into_iter().filter(|p| !order.contains(p)).collect();
        // `.edge-dock-composer-heading`
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_h(px(22.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(div().min_w_0().truncate().child(t("periodRange.tabsTitle")))
            .when(custom, |el| {
                el.child(
                    div()
                        .id("reset-period-tabs")
                        .test_support()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(6.))
                        .text_size(theme::ts(10.))
                        .text_color(theme::accent())
                        .cursor_pointer()
                        .hover(|s| s.bg(alpha(theme::accent_rgb(), 0.12)))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_period_tab_order(Vec::new(), cx)))
                        .child(t("settings.edgeDock.reset")),
                )
            });
        let shown_count = order.len();
        let shown_chips: Vec<AnyElement> =
            order
                .iter()
                .copied()
                .enumerate()
                .map(|(index, period)| {
                    let locked = shown_count == MIN_PERIOD_TABS;
                    period_chip(period, true, locked)
                        .on_drag(DraggedPeriod { period, shown: true }, |d, _, _, cx| cx.new(|_| d.clone()))
                        .drag_over::<DraggedPeriod>(|s, _, _, _| s.border_color(theme::accent()))
                        .on_drop(cx.listener(move |this, dragged: &DraggedPeriod, _, cx| {
                            this.drop_period_tab(dragged, index, cx)
                        }))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_period_tab(period, cx)))
                        // Alt+ArrowLeft / Alt+ArrowRight move a shown chip
                        // (`app.js:11014–11027`); focus stays on it.
                        .track_focus(&self.main_focus(format!("period:{}", period.id()), cx))
                        .focus(|s| s.border_color(theme::accent()))
                        .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                            let offset: isize = match e.keystroke.key.as_str() {
                                "left" => -1,
                                "right" => 1,
                                _ => return,
                            };
                            if !e.keystroke.modifiers.alt {
                                return;
                            }
                            cx.stop_propagation();
                            let mut order = this.shown_period_order();
                            let Some(from) = order.iter().position(|p| *p == period) else { return };
                            let to = from as isize + offset;
                            if to < 0 || to as usize >= order.len() {
                                return;
                            }
                            let item = order.remove(from);
                            order.insert(to as usize, item);
                            this.save_period_tab_order(order, cx);
                            let key = format!("period:{}", period.id());
                            if let Some(f) = this.settings_panel.main.focus.borrow().get(&key) {
                                window.focus(f, cx);
                            }
                        }))
                        .into_any_element()
                })
                .collect();
        let available_chips: Vec<AnyElement> = available
            .iter()
            .copied()
            .map(|period| {
                let locked = shown_count == MAX_PERIOD_TABS;
                period_chip(period, false, locked)
                    .when(!locked, |el| {
                        el.on_drag(DraggedPeriod { period, shown: false }, |d, _, _, cx| cx.new(|_| d.clone()))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_period_tab(period, cx)))
                    .into_any_element()
            })
            .collect();
        // `.period-tab-list-shown`
        let shown = div()
            .id("shown-period-tabs")
            .flex()
            .flex_wrap()
            .gap(px(3.))
            .p(px(3.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(10.))
            .bg(alpha(theme::overlay_rgb(), 0.026))
            .on_drop(cx.listener(|this, dragged: &DraggedPeriod, _, cx| {
                // Dropped past the last chip: append one from below.
                if !dragged.shown {
                    let len = this.shown_period_order().len();
                    if !this.shown_period_order().contains(&dragged.period) {
                        this.drop_period_tab(dragged, len, cx);
                    }
                }
            }))
            .children(shown_chips);
        let available_list = div()
            .id("available-period-tabs")
            .flex()
            .flex_wrap()
            .gap(px(3.))
            .min_h(px(24.))
            .rounded(px(4.))
            .when(shown_count > MIN_PERIOD_TABS, |el| {
                el.drag_over::<DraggedPeriod>(
                    |s, d, _, _| {
                        if d.shown { s.border_1().border_color(theme::accent()) } else { s }
                    },
                )
            })
            .on_drop(cx.listener(|this, dragged: &DraggedPeriod, _, cx| {
                // A shown chip dropped below is hidden (keeping at least three).
                let order = this.shown_period_order();
                if dragged.shown && order.len() > MIN_PERIOD_TABS && order.contains(&dragged.period) {
                    let next = order.into_iter().filter(|p| *p != dragged.period).collect();
                    this.save_period_tab_order(next, cx);
                }
            }))
            .children(available_chips);
        div()
            .id("period-tab-settings")
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(8.))
            .pb(px(8.))
            .child(heading)
            .child(div().flex().child(shown))
            .child(available_list)
            .child(note(t("periodRange.tabsHint")))
            .when(self.settings_panel.main.period_tabs_error, |el| el.child(note(t("periodRange.tabsSaveFailed"))))
    }

    /// `#currencyRateRow`
    fn render_currency_rate(&mut self, code: &str, cx: &mut Context<Self>) -> Div {
        let manual = self.settings.currency_override(code).is_some();
        let (rate, live_date) = self.effective_currency_rate();
        let options = vec![
            SelectOption::new("auto", t("settings.currency.modeAuto")),
            SelectOption::new("manual", t("settings.currency.modeManual")),
        ];
        let mode = if manual { "manual" } else { "auto" };
        let control = inline_options(
            "currency-rate-mode",
            mode,
            options,
            |this, value, window, cx| this.set_currency_rate_mode(value == "manual", window, cx),
            cx,
        );
        let status: Option<SharedString> = (!manual).then(|| {
            let rate = tm_core::currency::format_rate(rate);
            match &live_date {
                Some(date) => {
                    t_with("settings.currency.rateLive", &[("rate", &rate), ("date", date.get(5..).unwrap_or(""))])
                }
                None => t_with("settings.currency.rateDefault", &[("rate", &rate)]),
            }
        });
        let row = settings_item(t("settings.currency.rateMode"), control, true)
            .children(status.map(|s| item_desc(s).font_features(crate::ui::tabular_nums())));
        let field = manual.then(|| {
            // `.currency-rate-manual-field`
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pb(px(4.))
                .text_size(theme::ts(11.))
                .text_color(theme::muted())
                .child("1 USD =")
                .child(
                    div()
                        .w(px(96.))
                        .px(px(8.))
                        .py(px(5.))
                        .border_1()
                        .border_color(theme::line())
                        .rounded(px(6.))
                        .bg(alpha(theme::sunken_rgb(), 0.48))
                        .text_color(theme::text())
                        .children(self.settings_panel.rate_input.as_ref().map(|input| {
                            gpui_kit::component::input::Input::new(input)
                                .appearance(false)
                                .bordered(false)
                                .text_size(theme::ts(11.))
                                .h(px(16.))
                                .px_0()
                                .py_0()
                        })),
                )
        });
        div().flex().flex_col().child(row).children(field)
    }

    /// Effective USD rate for the chosen currency and the live-rate date
    /// when the rate came from the cache (`currencyRatesEffective`).
    pub(crate) fn effective_currency_rate(&self) -> (f64, Option<String>) {
        let code = tm_core::currency::normalize(&self.settings.currency);
        let override_rate = self.settings.currency_override(code);
        let fetched = self
            .settings_panel
            .exchange_rates
            .as_ref()
            .and_then(|(rates, date)| rates.get(code).and_then(|v| v.as_f64()).map(|r| (r, date.clone())));
        let rate = tm_core::currency::effective_rate(code, override_rate, fetched.as_ref().map(|f| f.0));
        let live = (override_rate.is_none() && fetched.as_ref().is_some_and(|f| tm_core::currency::is_valid_rate(f.0)))
            .then(|| fetched.map(|f| f.1).unwrap_or_default());
        (rate, live)
    }

    /// Point cost formatting at the chosen currency.
    pub(crate) fn apply_currency(&self) {
        let (rate, _) = self.effective_currency_rate();
        tm_core::currency::set_active(&self.settings.currency, rate);
    }

    pub(crate) fn sync_rate_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (rate, _) = self.effective_currency_rate();
        if let Some(input) = self.settings_panel.rate_input.clone() {
            input.update(cx, |state, cx| state.set_value(tm_core::currency::format_rate(rate), window, cx));
        }
    }

    fn set_currency(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.currency = tm_core::currency::normalize(code).to_string();
        self.apply_currency();
        self.sync_rate_input(window, cx);
        self.save_settings();
        cx.notify();
    }

    /// `currencyRateModeAuto` / `currencyRateModeManual`
    fn set_currency_rate_mode(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.settings.currency.clone();
        if code == "USD" {
            return;
        }
        if manual {
            // Seed with the rate in effect, as shown.
            let (rate, _) = self.effective_currency_rate();
            let seed: f64 = tm_core::currency::format_rate(rate).parse().unwrap_or(1.0);
            self.settings.currency_rates.insert(code, serde_json::json!(seed));
        } else {
            self.settings.currency_rates.remove(&code);
        }
        self.apply_currency();
        self.sync_rate_input(window, cx);
        self.save_settings();
        cx.notify();
    }

    /// `currencyRateOverrideInput` change: a valid rate overrides, anything
    /// else reverts to auto.
    pub(crate) fn commit_currency_rate(&mut self, value: &str, cx: &mut Context<Self>) {
        let code = self.settings.currency.clone();
        if code == "USD" || self.settings.currency_override(&code).is_none() {
            return;
        }
        match value.trim().parse::<f64>() {
            Ok(rate) if tm_core::currency::is_valid_rate(rate) => {
                if self.settings.currency_override(&code) == Some(rate) {
                    return;
                }
                self.settings.currency_rates.insert(code, serde_json::json!(rate));
            }
            _ => {
                self.settings.currency_rates.remove(&code);
            }
        }
        self.apply_currency();
        self.save_settings();
        cx.notify();
    }
}

/// `.tool-header-action` with the ↺ glyph.
pub(crate) fn tool_header_action(id: &'static str, disabled: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(24.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .text_size(px(16.))
        .line_height(px(16.))
        .text_color(theme::muted())
        .map(|el| {
            if disabled {
                el.opacity(0.34)
            } else {
                el.cursor_pointer().hover(|s| {
                    s.border_color(theme::line_strong())
                        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                        .text_color(theme::text())
                })
            }
        })
        .child("↺")
}

/// What a `.preference-order-handle` reorders from the keyboard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OrderTarget {
    View(View),
    HomeModule(&'static str),
    HomeLimitProvider(&'static str),
    StatusProvider(&'static str),
}

impl OrderTarget {
    fn key(self) -> String {
        match self {
            OrderTarget::View(v) => format!("view:{}", view_id(v)),
            OrderTarget::HomeModule(id) => format!("homeModule:{id}"),
            OrderTarget::HomeLimitProvider(id) => format!("homeLimitProvider:{id}"),
            OrderTarget::StatusProvider(id) => format!("statusProvider:{id}"),
        }
    }
}

impl TokenMonitor {
    pub(crate) fn main_focus(&self, key: String, cx: &mut Context<Self>) -> FocusHandle {
        self.settings_panel.main.focus.borrow_mut().entry(key).or_insert_with(|| cx.focus_handle()).clone()
    }

    /// `createPreferenceOrderHandle`: the six-dot handle, focusable, with
    /// ArrowUp / ArrowDown / Home / End (`onPreferenceOrderKeydown`,
    /// `app.js:15386–15411`); disabled with a single row.
    pub(crate) fn order_handle(
        &self,
        target: OrderTarget,
        count: usize,
        cx: &mut Context<Self>,
    ) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        let key = target.key();
        let el = div()
            .id(SharedString::from(format!("order-handle-{key}")))
            .test_support()
            .flex()
            .flex_none()
            .w(px(22.))
            .h(px(22.))
            .items_center()
            .justify_center()
            .rounded(px(6.))
            .border_1()
            .border_color(transparent_black())
            .child(drag_dots());
        if count <= 1 {
            return el;
        }
        let focus = self.main_focus(key.clone(), cx);
        el.track_focus(&focus).cursor_grab().focus(|s| s.border_color(alpha(theme::accent_rgb(), 0.72))).on_key_down(
            cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                let key_name = e.keystroke.key.as_str();
                if !matches!(key_name, "up" | "down" | "home" | "end") || e.keystroke.modifiers.alt {
                    return;
                }
                cx.stop_propagation();
                this.keyboard_reorder(target, key_name, cx);
                if let Some(f) = this.settings_panel.main.focus.borrow().get(&key) {
                    window.focus(f, cx);
                }
            }),
        )
    }

    /// `onViewDisplayMove` / `onHomeModuleMove` / `onHomeLimitProviderMove` /
    /// `onServiceProviderMove` (Up/Down) and `onPreferenceReorder` to the
    /// first or last slot (Home/End).
    fn keyboard_reorder(&mut self, target: OrderTarget, key: &str, cx: &mut Context<Self>) {
        let step = |index: usize, len: usize| -> usize {
            match key {
                "up" => index.saturating_sub(1),
                "down" => (index + 1).min(len.saturating_sub(1)),
                "home" => 0,
                _ => len.saturating_sub(1),
            }
        };
        match target {
            OrderTarget::View(view) => {
                let (_, shown) = self.shown_view_ids();
                if let Some(from) = shown.iter().position(|v| *v == view_id(view)) {
                    self.reorder_view(view, step(from, shown.len()), cx);
                }
            }
            OrderTarget::HomeModule(id) => self.keyboard_home_module(id, &step, cx),
            OrderTarget::HomeLimitProvider(id) => self.keyboard_home_limit_provider(id, &step, cx),
            OrderTarget::StatusProvider(id) => {
                use crate::service_status::prefs as sp;
                let saved = self.settings.service_provider_display_order.clone();
                let order = sp::normalize_order(&saved);
                let Some(from) = order.iter().position(|p| *p == id) else { return };
                let next = match key {
                    "up" | "down" => sp::move_order(&saved, id, key == "up"),
                    _ => sp::reorder_order(&saved, id, step(from, order.len())),
                };
                if next != order.join(",") {
                    self.settings.service_provider_display_order = next;
                    self.save_settings();
                    cx.notify();
                }
            }
        }
    }
}

/// Which nested Main list a dragged row belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PrefKind {
    HomeModule,
    HomeLimitProvider,
    StatusProvider,
}

/// A row being dragged in a nested Main list (also its drag preview).
#[derive(Clone)]
pub(crate) struct DraggedPref {
    pub kind: PrefKind,
    pub id: &'static str,
    pub label: SharedString,
}

impl Render for DraggedPref {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // `.home-module-preference-row.dragging`
        div()
            .h(px(26.))
            .w(px(140.))
            .px(px(8.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(alpha(theme::panel_rgb(), 0.96))
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.62))
            .text_size(theme::ts(11.))
            .font_family(theme::ui_font())
            .text_color(theme::text())
            .child(div().min_w_0().truncate().child(self.label.clone()))
    }
}

/// A usage range chip being dragged (`periodTabDrag` / native drag).
#[derive(Clone)]
pub(crate) struct DraggedPeriod {
    period: PeriodKind,
    /// Dragged from the shown row (else from the ranges not shown).
    shown: bool,
}

impl Render for DraggedPeriod {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(24.))
            .min_w(px(30.))
            .px(px(5.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_full()
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.62))
            .bg(alpha(theme::panel_rgb(), 0.96))
            .text_size(theme::ts(9.))
            .font_family(theme::ui_font())
            .text_color(theme::text())
            .child(self.period.tab_label())
    }
}

/// `.tab.period-tab-chip` with its full-name tooltip.
fn period_chip(period: PeriodKind, shown: bool, locked: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    let el = div()
        .id(SharedString::from(format!("period-tab-chip-{}", period.id())))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .min_w(px(30.))
        .h(px(24.))
        .px(px(5.))
        .rounded_full()
        .border_1()
        .border_color(theme::line())
        .text_size(theme::ts(9.))
        .whitespace_nowrap()
        .map(|el| {
            if shown {
                el.bg(alpha(theme::overlay_rgb(), 0.08)).text_color(theme::text()).cursor_grab()
            } else {
                el.text_color(theme::muted())
                    .when(!locked, |el| el.cursor_grab().hover(|s| s.text_color(theme::text())))
            }
        })
        .child(period.tab_label());
    crate::views::limits::render::with_tooltip(
        el,
        vec![crate::views::limits::nodes::Entry::full(t(&period_label_key(period)).to_string())],
        None,
        false,
    )
    .test_support()
}

/// A nested `.settings-item` (`.settings-nested-list > .settings-item`:
/// 24px rows with 2px padding).
pub(crate) fn nested_item(title: impl IntoElement, control: impl IntoElement) -> Div {
    settings_item(title, control, false).min_h(px(24.)).py(px(2.))
}

/// `.tool-visibility-button`: eye while shown, eye-off while hidden.
pub(crate) fn eye_button(id: SharedString, hidden: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(22.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(transparent_black())
        .cursor_pointer()
        .map(|el| {
            if hidden {
                el.text_color(theme::muted()).hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
            } else {
                el.text_color(theme::accent())
                    .hover(|s| s.border_color(alpha(theme::accent_rgb(), 0.28)).bg(alpha(theme::accent_rgb(), 0.06)))
            }
        })
        .child(
            svg()
                .path(ui_icon("actions", if hidden { "eye-off" } else { "eye" }))
                .size(px(13.))
                .text_color(if hidden { theme::muted() } else { theme::accent() }),
        )
}

/// The handle's 2 × 3 dot grid (`.preference-order-handle::before`).
fn drag_dots() -> Div {
    let dot = || div().size(px(2.3)).rounded_full().bg(theme::muted());
    let column = || div().flex().flex_col().gap(px(2.7)).child(dot()).child(dot()).child(dot());
    div().flex().gap(px(2.7)).child(column()).child(column())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn view_order_and_hidden_normalize() {
        assert_eq!(normalize_view_order("")[..3], ["home", "limits", "tool"]);
        assert_eq!(normalize_view_order("Model, bogus,model,tool")[..3], ["model", "tool", "home"]);
        assert_eq!(effective_view_order("model,tool")[..3], ["home", "model", "tool"]);
        assert_eq!(normalize_hidden_views("status, device,x"), vec!["status", "device"]);
        assert!(normalize_hidden_views(&VIEW_IDS.join(",")).is_empty());
    }

    #[::core::prelude::v1::test]
    fn reorder_keeps_hidden_slots() {
        let full = normalize_view_order("");
        let shown = ["home", "tool", "model", "session"];
        let order = reorder_shown(&full, &shown, "session", 1).unwrap();
        assert_eq!(order, "home,limits,session,tool,project,model,device,trends,subscriptions,status");
        assert_eq!(reorder_shown(&full, &shown, "tool", 1), None);
    }
}
