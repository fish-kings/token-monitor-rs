//! Main section (`#mainSettingsDetails`): the Main Screen master-detail pair
//! (view order and visibility in `#viewDisplayList`, the selected view's
//! settings in `#mainViewInspector`) and the Stats & currency card.
//!
//! View ordering follows `viewDisplayPreferences.js` and
//! `shownViewDisplayOrder` / `onViewDisplayReorder` in `app.js`. The default
//! usage range (`periodMonthModeInput`) is offered; custom period tab
//! layouts (`periodTabOrder`) are not ported yet.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controls::{OnAct, SelectOption, inline_options, item_desc, item_title, settings_item, switch};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings::defaults;
use crate::theme::{self, alpha};
use crate::views::View;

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
            _ => false,
        }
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
                        this.settings_panel.main_view = Some(view);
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
                        // `.preference-order-handle`, shown on hover.
                        div()
                            .flex_none()
                            .w(px(18.))
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .opacity(0.)
                            .when(count > 1, |el| el.group_hover(group, |s| s.opacity(0.78)))
                            .child(drag_dots()),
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
        let off = !shown.contains(&view);
        let last_visible = !off && shown.len() == 1;
        let unavailable = view == View::Trends && self.view_disabled(view);
        let status: Option<SharedString> = if unavailable {
            Some(t("home.historyDisabled"))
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

        let settings: Option<Div> = match view {
            View::Models => Some(self.render_model_view_settings(cx)),
            View::Projects => Some(self.render_project_view_settings(cx)),
            View::Home => Some(self.render_home_limit_settings(cx)),
            _ => None,
        };
        div()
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
            .bg(alpha(theme::overlay_rgb(), 0.035))
            .child(header)
            .children(settings.map(|s| s.border_t_1().border_color(theme::row_divider())))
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
            .child(
                settings_item(range_title, range_select, false)
                    .mt(px(8.))
                    .child(item_desc(t("periodRange.settingsNote"))),
            )
            .child(settings_item(title, select, false).mt(px(8.)))
            .children(rate_row)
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
