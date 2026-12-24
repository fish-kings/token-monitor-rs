//! The Main inspector's Home page (upstream `renderHomeSettingsList`,
//! `renderHomeLimitSettings`, `renderHomeLimitProviderList`,
//! `renderHomeModuleCountSettings`, `renderHomeSessionDisplaySetting`,
//! `renderHomeActivitySettings` and `homeModuleSummary`, `app.js:12147–12570`,
//! with the `.home-module-preference-row` / `.main-view-link` /
//! `.main-view-subpage` rules in `styles.css:9068–9400`).
//!
//! A child module of `main_screen` so it shares the inspector helpers.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::json;
use tm_core::limits::catalog::{parse_limit_providers, provider_ids, provider_settings_label};

use super::super::controls::{OnAct, SelectOption, item_title, note};
use super::{DraggedPref, OrderTarget, PrefKind, eye_button, merge_subset_order, nested_item, tool_header_action};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::settings::home::{
    HOME_LIMIT_ACCOUNT_COUNT_DEFAULT, HOME_LIMIT_ACCOUNT_COUNT_MAX, normalize_home_limit_order,
    normalize_limit_provider_order, normalize_session_display_mode,
};
use crate::settings::{DEFAULT_HOME_MODULE_ORDER, normalize_home_limit_display_mode};
use crate::theme::{self, alpha};

/// `HOME_MODULE_OPTIONS`: id and label key.
const HOME_MODULES: [(&str, &str); 7] = [
    ("limits", "home.limits"),
    ("tool", "home.tools"),
    ("model", "home.models"),
    ("session", "home.sessions"),
    ("device", "home.devices"),
    ("trends", "home.activity"),
    ("subscriptions", "home.subscriptions"),
];
/// `HOME_MODULE_SUBGROUPS`: modules whose row opens nested settings.
const HOME_MODULE_SUBGROUPS: [&str; 6] = ["limits", "trends", "tool", "model", "session", "device"];
/// `HOME_MODULE_COUNT_MAX`
const HOME_MODULE_COUNT_MAX: i64 = 50;
/// `HOME_MODULE_COUNT_DEFAULTS`
const COUNT_DEFAULTS: [(&str, usize); 4] = [("tool", 5), ("model", 5), ("session", 5), ("device", 4)];
/// The count input id for `homeLimitAccountCount`.
pub(super) const ACCOUNT_COUNT_ID: &str = "limitAccounts";
/// Every number field the Home page owns.
pub(super) const COUNT_INPUT_IDS: [&str; 5] = ["tool", "model", "session", "device", ACCOUNT_COUNT_ID];

fn known_module(id: &str) -> Option<&'static str> {
    HOME_MODULES.iter().map(|(k, _)| *k).find(|k| *k == id)
}

fn module_label(id: &str) -> SharedString {
    HOME_MODULES.iter().find(|(k, _)| *k == id).map(|(_, key)| t(key)).unwrap_or_else(|| id.to_string().into())
}

/// `isPluginModuleId`: placed plugin views (`plugin:<plugin>/<view>`).
fn is_plugin_module(id: &str) -> bool {
    let Some(rest) = id.strip_prefix("plugin:") else { return false };
    let Some((plugin, view)) = rest.split_once('/') else { return false };
    let ok = |s: &str, min: usize, max: usize| {
        s.len() >= min
            && s.len() <= max
            && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
            && s.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    };
    ok(plugin, 2, 40) && ok(view, 1, 32) && view.chars().next().is_some_and(|c| c.is_ascii_lowercase())
}

fn csv(value: &str) -> Vec<String> {
    value.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()).collect()
}

/// `normalizeHomeModuleOrder(value, HOME_MODULE_OPTIONS)` without plugins:
/// known ids in saved order, then the rest in default order.
pub(super) fn normalize_module_order(value: &str) -> Vec<&'static str> {
    let raw = if value.trim().is_empty() { DEFAULT_HOME_MODULE_ORDER } else { value };
    let mut order: Vec<&'static str> = Vec::new();
    for id in csv(raw) {
        if let Some(known) = known_module(&id)
            && !order.contains(&known)
        {
            order.push(known);
        }
    }
    for (id, _) in HOME_MODULES {
        if !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

/// The saved order with the built-ins rewritten to `next`, placed plugin
/// views kept in their slots (a reorder never drops a placement).
pub(super) fn merge_module_order(saved: &str, next: &[&'static str]) -> String {
    let mut pending = next.iter();
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for id in csv(saved) {
        if seen.contains(&id) {
            continue;
        }
        seen.push(id.clone());
        if is_plugin_module(&id) {
            out.push(id);
        } else if known_module(&id).is_some()
            && let Some(item) = pending.next()
        {
            out.push(item.to_string());
        }
    }
    out.extend(pending.map(|s| s.to_string()));
    out.join(",")
}

/// `normalizeHiddenHomeModules`: known (and plugin) ids once; hiding every
/// known module hides none.
pub(super) fn normalize_hidden_modules(value: &str) -> Vec<String> {
    let mut hidden: Vec<String> = Vec::new();
    for id in csv(value) {
        if (known_module(&id).is_some() || is_plugin_module(&id)) && !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    let known_hidden = hidden.iter().filter(|id| known_module(id).is_some()).count();
    if known_hidden >= HOME_MODULES.len() {
        hidden.into_iter().filter(|id| is_plugin_module(id)).collect()
    } else {
        hidden
    }
}

/// `normalizeHomeModuleCounts({ [id]: value })[id]`: a number truncated and
/// clamped to 1–50, anything else the default.
pub(super) fn normalize_count(id: &str, value: &str) -> usize {
    let fallback = COUNT_DEFAULTS.iter().find(|(k, _)| *k == id).map(|(_, n)| *n).unwrap_or(5);
    match value.trim().parse::<f64>() {
        Ok(n) if n.is_finite() && !value.trim().is_empty() => {
            (n.trunc() as i64).clamp(1, HOME_MODULE_COUNT_MAX) as usize
        }
        _ => fallback,
    }
}

fn count_default(id: &str) -> usize {
    if id == ACCOUNT_COUNT_ID {
        return HOME_LIMIT_ACCOUNT_COUNT_DEFAULT;
    }
    COUNT_DEFAULTS.iter().find(|(k, _)| *k == id).map(|(_, n)| *n).unwrap_or(5)
}

/// Per-id reset handlers (`addRenderedSettingReset(…, 'homeModuleCounts', id)`).
fn count_reset(id: &'static str) -> OnAct {
    match id {
        "tool" => |this, window, cx| this.set_home_count("tool", count_default("tool"), window, cx),
        "model" => |this, window, cx| this.set_home_count("model", count_default("model"), window, cx),
        "session" => |this, window, cx| this.set_home_count("session", count_default("session"), window, cx),
        "device" => |this, window, cx| this.set_home_count("device", count_default("device"), window, cx),
        _ => |this, window, cx| this.set_home_count(ACCOUNT_COUNT_ID, HOME_LIMIT_ACCOUNT_COUNT_DEFAULT, window, cx),
    }
}

/// `.main-view-link::after` / `.home-module-disclosure::after`: the 9px
/// chevron, pointing right unless `open`.
fn chevron(open: bool, color: Rgba) -> Svg {
    svg()
        .path(ui_icon("actions", "chevron-down"))
        .size(px(9.))
        .flex_none()
        .text_color(color)
        .when(!open, |el| el.with_transformation(Transformation::rotate(radians(-std::f32::consts::FRAC_PI_2))))
}

impl TokenMonitor {
    /// Create the number fields (they need the window) and sync them.
    pub(super) fn ensure_home_count_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_panel.main.count_inputs.is_empty() {
            for id in COUNT_INPUT_IDS {
                let input = cx.new(|cx| InputState::new(window, cx));
                let sub = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
                    // A number input's `change`: Enter or leaving the field.
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        let value = input.read(cx).value().to_string();
                        this.commit_home_count(id, &value, window, cx);
                    }
                });
                self.settings_panel.main.subscriptions.push(sub);
                self.settings_panel.main.count_inputs.push((id, input));
            }
        }
        self.sync_home_count_inputs(window, cx);
    }

    fn home_count_value(&self, id: &str) -> usize {
        if id == ACCOUNT_COUNT_ID {
            self.settings.home.home_limit_account_count
        } else {
            self.settings.home_module_count(id)
        }
    }

    pub(super) fn sync_home_count_inputs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let inputs = self.settings_panel.main.count_inputs.clone();
        for (id, input) in inputs {
            let value = self.home_count_value(id).to_string();
            if input.read(cx).value() != value.as_str() {
                input.update(cx, |state, cx| state.set_value(value, window, cx));
            }
        }
    }

    fn commit_home_count(&mut self, id: &'static str, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        let count = if id == ACCOUNT_COUNT_ID {
            crate::settings::home::normalize_account_count(Some(&json!(value.trim())))
        } else {
            normalize_count(id, value)
        };
        self.set_home_count(id, count, window, cx);
    }

    fn set_home_count(&mut self, id: &'static str, count: usize, window: &mut Window, cx: &mut Context<Self>) {
        if id == ACCOUNT_COUNT_ID {
            self.settings.home.home_limit_account_count = count.clamp(1, HOME_LIMIT_ACCOUNT_COUNT_MAX);
        } else if let Some(slot) = self.settings.home_module_counts.iter_mut().find(|(k, _)| *k == id) {
            slot.1 = count;
        }
        self.save_settings();
        self.sync_home_count_inputs(window, cx);
        cx.notify();
    }

    /// The number field of a count row (`input[type=number]`, 64 × 20).
    fn home_count_field(&self, id: &'static str) -> impl IntoElement + use<> {
        let input = self.settings_panel.main.count_inputs.iter().find(|(k, _)| *k == id).map(|(_, i)| i.clone());
        div()
            .id(SharedString::from(format!("home-count-{id}")))
            .test_support()
            .flex_none()
            .w(px(64.))
            .h(px(20.))
            .px(px(8.))
            .flex()
            .items_center()
            .border_1()
            .border_color(theme::line())
            .rounded(px(6.))
            .bg(alpha(theme::sunken_rgb(), 0.48))
            .text_color(theme::text())
            .children(input.map(|input| {
                Input::new(&input)
                    .appearance(false)
                    .bordered(false)
                    .text_size(theme::ts(11.))
                    .text_align(TextAlign::Right)
                    .h(px(15.))
                    .px_0()
                    .py_0()
            }))
    }

    // ------------------------------------------------------------ modules

    fn toggle_home_subgroup(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let expanded = &mut self.settings_panel.main.home_expanded;
        if let Some(i) = expanded.iter().position(|e| *e == id) {
            expanded.remove(i);
        } else {
            expanded.push(id);
        }
        cx.notify();
    }

    /// `onHomeModuleVisibilityToggle`
    fn toggle_home_module(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let mut hidden = normalize_hidden_modules(&self.settings.hidden_home_modules);
        if let Some(i) = hidden.iter().position(|h| h == id) {
            hidden.remove(i);
        } else {
            hidden.push(id.to_string());
        }
        self.settings.hidden_home_modules = hidden.join(",");
        self.save_settings();
        cx.notify();
    }

    /// `onHomeModuleReorder`
    fn reorder_home_module(&mut self, id: &'static str, target: usize, cx: &mut Context<Self>) {
        let mut order = normalize_module_order(&self.settings.home_module_order);
        let Some(from) = order.iter().position(|m| *m == id) else { return };
        let target = target.min(order.len() - 1);
        if from == target {
            return;
        }
        let item = order.remove(from);
        order.insert(target, item);
        let saved = if self.settings.home_module_order.trim().is_empty() {
            DEFAULT_HOME_MODULE_ORDER.to_string()
        } else {
            self.settings.home_module_order.clone()
        };
        self.settings.home_module_order = merge_module_order(&saved, &order);
        self.save_settings();
        cx.notify();
    }

    /// `resetHomeModuleOrder`: the default order, placed plugin views after it.
    fn reset_home_module_order(&mut self, cx: &mut Context<Self>) {
        let plugins: Vec<String> =
            csv(&self.settings.home_module_order).into_iter().filter(|id| is_plugin_module(id)).collect();
        let mut order = vec![DEFAULT_HOME_MODULE_ORDER.to_string()];
        order.extend(plugins);
        self.settings.home_module_order = order.join(",");
        self.save_settings();
        cx.notify();
    }

    /// `homeModuleSummary(id)`
    fn home_module_summary(&self, id: &str) -> Option<SharedString> {
        match id {
            "limits" => {
                let mode = normalize_home_limit_display_mode(&self.settings.home_limit_display_mode);
                Some(t(&format!("settings.home.limitDisplayMode.{}", if mode == "rows" { "default" } else { mode })))
            }
            "trends" => Some(t(if self.settings.heatmap_metric == "tokens" {
                "dashboard.heatmap.tokens"
            } else {
                "dashboard.heatmap.cost"
            })),
            "tool" | "model" | "session" | "device" => {
                Some(t_with("settings.home.itemCountValue", &[("n", &self.settings.home_module_count(id).to_string())]))
            }
            _ => None,
        }
    }

    /// `#homeSettingsList`: the module list, then Vendor colours.
    pub(super) fn render_home_settings_list(&mut self, cx: &mut Context<Self>) -> Div {
        let modules = normalize_module_order(&self.settings.home_module_order);
        let hidden = normalize_hidden_modules(&self.settings.hidden_home_modules);
        let has_custom_order = modules.join(",") != DEFAULT_HOME_MODULE_ORDER;
        let count = modules.len();
        // `.home-settings-header`
        let header = div()
            .mt(px(6.))
            .min_h(px(22.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .child(div().text_size(theme::ts(9.)).text_color(theme::muted()).child(t("settings.home.modules")))
            .child(
                tool_header_action("reset-home-module-order", !has_custom_order)
                    .size(px(22.))
                    .text_size(px(14.))
                    .when(has_custom_order, |el| {
                        el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reset_home_module_order(cx)))
                    }),
            );
        let mut list = div().id("home-settings-list").flex().flex_col().min_w_0().child(header);
        for (index, id) in modules.iter().copied().enumerate() {
            let is_hidden = hidden.iter().any(|h| h == id);
            list = list.child(self.render_home_module_row(id, index, count, is_hidden, cx));
            if HOME_MODULE_SUBGROUPS.contains(&id) && self.settings_panel.main.home_expanded.contains(&id) {
                let inner = match id {
                    "limits" => self.render_home_limit_settings(cx),
                    "trends" => self.render_home_activity_settings(cx),
                    _ => self.render_home_count_settings(id, cx),
                };
                list = list.child(
                    // `.settings-nested-list .settings-nested-list`
                    inner.mb(px(4.)).pl(px(8.)).border_l_1().border_color(alpha(theme::line_rgb(), 0.14)),
                );
            }
        }
        // `#homeSettingsFooter`: Home is monochrome unless this brings back
        // each provider's colour.
        let vendor = self.settings.home.home_vendor_colors;
        let reset: Option<(&'static str, OnAct)> = vendor.then_some((
            "reset-home-vendor-colors",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.home.home_vendor_colors = false;
                this.save_settings();
                cx.notify();
            }) as OnAct,
        ));
        let footer = nested_item(
            item_title(t("settings.home.vendorColors"), reset, cx),
            super::super::controls::switch("home-vendor-colors", vendor, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.settings.home.home_vendor_colors = !vendor;
                    this.save_settings();
                    cx.notify();
                },
            )),
        );
        div().flex().flex_col().min_w_0().child(list).child(footer)
    }

    /// `.home-module-preference-row`
    fn render_home_module_row(
        &self,
        id: &'static str,
        index: usize,
        count: usize,
        is_hidden: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = module_label(id);
        let subgroup = HOME_MODULE_SUBGROUPS.contains(&id);
        let expanded = self.settings_panel.main.home_expanded.contains(&id);
        let group = SharedString::from(format!("home-module-{id}"));
        let summary = self.home_module_summary(id);
        // `.home-module-disclosure` / `.home-module-static`
        let main = div()
            .id(SharedString::from(format!("home-module-disclosure-{id}")))
            .test_support()
            .flex()
            .flex_1()
            .min_w_0()
            .min_h(px(34.))
            .py(px(2.))
            .gap(px(5.))
            .items_center()
            .rounded(px(6.))
            .child(
                div()
                    .w(px(9.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .when(subgroup, |el| el.child(chevron(expanded, theme::muted()))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        // `.tool-preference-name`
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .when(is_hidden, |el| el.opacity(0.58))
                            .child(label.clone()),
                    )
                    .when_some(summary, |el, s| {
                        // `.home-module-meta`
                        el.child(
                            div().min_w_0().truncate().text_size(theme::ts(9.)).text_color(theme::muted()).child(s),
                        )
                    }),
            )
            .when(subgroup, |el| {
                el.cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_home_subgroup(id, cx)))
            });
        let dragged = DraggedPref { kind: PrefKind::HomeModule, id, label };
        div()
            .id(SharedString::from(format!("home-module-row-{id}")))
            .group(group.clone())
            .flex()
            .items_center()
            .min_w_0()
            .min_h(px(36.))
            .when(index > 0, |el| el.border_t_1().border_color(theme::row_divider()))
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .drag_over::<DraggedPref>(|s, d, _, _| {
                if d.kind == PrefKind::HomeModule { s.bg(alpha(theme::accent_rgb(), 0.06)) } else { s }
            })
            .on_drop(cx.listener(move |this, dragged: &DraggedPref, _, cx| {
                if dragged.kind == PrefKind::HomeModule
                    && let Some(known) = known_module(dragged.id)
                {
                    this.reorder_home_module(known, index, cx);
                }
            }))
            .child(main)
            .child(
                // `.tool-preference-actions`: handle, then the switch.
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        self.order_handle(OrderTarget::HomeModule(id), count, cx)
                            .w(px(18.))
                            .opacity(0.)
                            .when(count > 1, |el| el.group_hover(group, |s| s.opacity(1.)).focus(|s| s.opacity(1.))),
                    )
                    .child(
                        super::super::controls::switch(
                            SharedString::from(format!("home-module-show-{id}")),
                            !is_hidden,
                            false,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_home_module(id, cx))),
                    ),
            )
            .into_any_element()
    }

    // ------------------------------------------------------------- counts

    /// `renderHomeModuleCountSettings(id)` (+ the session note and display).
    fn render_home_count_settings(&mut self, id: &'static str, cx: &mut Context<Self>) -> Div {
        let value = self.settings.home_module_count(id);
        let reset = (value != count_default(id)).then(|| (reset_id(id), count_reset(id)));
        let row = nested_item(item_title(t("settings.home.itemCount"), reset, cx), self.home_count_field(id));
        let mut wrap = div().flex().flex_col().min_w_0().child(row);
        if id == "session" {
            wrap = wrap
                .child(note(t("settings.home.sessionCountNote")).mt(px(6.)))
                .child(self.render_home_session_display(cx));
        }
        wrap
    }

    /// `renderHomeSessionDisplaySetting`
    fn render_home_session_display(&mut self, cx: &mut Context<Self>) -> Div {
        let mode = normalize_session_display_mode(&self.settings.home.home_session_display_mode);
        let reset: Option<(&'static str, OnAct)> = (mode != "compact").then_some((
            "reset-home-session-display",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_home_session_display("compact", cx)
            }) as OnAct,
        ));
        let options = ["compact", "detailed"]
            .into_iter()
            .map(|m| SelectOption::new(m, t(&format!("settings.home.sessionDisplayMode.{m}"))))
            .collect();
        let select = self
            .render_select(
                "home-session-display",
                mode,
                options,
                |this, v, _, cx| this.set_home_session_display(v, cx),
                cx,
            )
            .max_w(relative(1.));
        nested_item(item_title(t("settings.home.sessionDisplayMode"), reset, cx), select).mt(px(6.))
    }

    fn set_home_session_display(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.home.home_session_display_mode = normalize_session_display_mode(value).into();
        self.save_settings();
        cx.notify();
    }

    // ----------------------------------------------------------- activity

    /// `renderHomeActivitySettings`: heatmap colour, active days, trend tokens.
    fn render_home_activity_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let metric = if self.settings.heatmap_metric == "tokens" { "tokens" } else { "cost" };
        let metric_reset: Option<(&'static str, OnAct)> = (metric != "cost").then_some((
            "reset-heatmap-metric",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_heatmap_metric("cost", cx)
            }) as OnAct,
        ));
        let metric_select = self
            .render_select(
                "home-heatmap-metric",
                metric,
                vec![
                    SelectOption::new("tokens", t("dashboard.heatmap.tokens")),
                    SelectOption::new("cost", t("dashboard.heatmap.cost")),
                ],
                |this, v, _, cx| this.set_heatmap_metric(v, cx),
                cx,
            )
            .max_w(relative(1.));
        let window = if self.settings.home_active_days_window == "year" { "year" } else { "all" };
        let window_reset: Option<(&'static str, OnAct)> = (window != "all").then_some((
            "reset-home-active-days",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_active_days_window("all", cx)
            }) as OnAct,
        ));
        let window_select = self
            .render_select(
                "home-active-days",
                window,
                ["all", "year"]
                    .into_iter()
                    .map(|m| SelectOption::new(m, t(&format!("settings.home.activeDaysWindow.{m}"))))
                    .collect(),
                |this, v, _, cx| this.set_active_days_window(v, cx),
                cx,
            )
            .max_w(relative(1.));
        let exact = self.settings.show_exact_home_trend_tokens;
        let tokens_reset: Option<(&'static str, OnAct)> = exact.then_some((
            "reset-home-trend-tokens",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_trend_tokens("compact", cx)
            }) as OnAct,
        ));
        let tokens_select = self
            .render_select(
                "home-trend-tokens",
                if exact { "exact" } else { "compact" },
                ["compact", "exact"]
                    .into_iter()
                    .map(|m| SelectOption::new(m, t(&format!("settings.home.trendTokens.{m}"))))
                    .collect(),
                |this, v, _, cx| this.set_trend_tokens(v, cx),
                cx,
            )
            .max_w(relative(1.));
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(nested_item(item_title(t("settings.home.heatmapColor"), metric_reset, cx), metric_select))
            .child(
                nested_item(item_title(t("settings.home.activeDaysWindow"), window_reset, cx), window_select)
                    .mt(px(6.)),
            )
            .child(nested_item(item_title(t("settings.home.trendTokens"), tokens_reset, cx), tokens_select).mt(px(6.)))
    }

    fn set_heatmap_metric(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.heatmap_metric = if value == "tokens" { "tokens" } else { "cost" }.into();
        self.save_settings();
        cx.notify();
    }

    fn set_active_days_window(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.home_active_days_window = if value == "year" { "year" } else { "all" }.into();
        self.save_settings();
        cx.notify();
    }

    fn set_trend_tokens(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.show_exact_home_trend_tokens = value == "exact";
        self.save_settings();
        cx.notify();
    }

    // ------------------------------------------------------------- limits

    /// `enabledLimitProviderSet()` over the providers this build can read.
    fn home_enabled_limit_ids(&self) -> Vec<&'static str> {
        if !self.settings.limits_enabled {
            return Vec::new();
        }
        let registry = tm_limits::Registry::builtin();
        parse_limit_providers(self.settings.limit_providers.as_deref())
            .into_iter()
            .filter(|id| registry.contains(id))
            .collect()
    }

    /// `homeLimitProviderOrderValue()`: the Home order, else the Limits order.
    fn home_limit_order_base(&self) -> Vec<&'static str> {
        if self.settings.home.home_limit_provider_order.is_empty() {
            let limits_order = parse_limit_providers(self.settings.limit_providers.as_deref());
            normalize_limit_provider_order(&limits_order.join(","))
        } else {
            normalize_limit_provider_order(&self.settings.home.home_limit_provider_order)
        }
    }

    /// `homeLimitProviders()`: enabled providers in the Home order.
    fn home_limit_providers(&self) -> Vec<&'static str> {
        let enabled = self.home_enabled_limit_ids();
        self.home_limit_order_base().into_iter().filter(|id| enabled.contains(id)).collect()
    }

    /// `renderHomeLimitSettings`: display, low-limit hint, provider names,
    /// account count and the provider-list link.
    fn render_home_limit_settings(&mut self, cx: &mut Context<Self>) -> Div {
        let stored = normalize_home_limit_display_mode(&self.settings.home_limit_display_mode);
        // `rows` is not offered while it is the recommendation.
        let value = if stored == "rows" { "default" } else { stored };
        let display_reset: Option<(&'static str, OnAct)> = (value != "default").then_some((
            "reset-home-limit-display",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_home_limit_display_mode("default", cx)
            }) as OnAct,
        ));
        let options = ["default", "text", "bars"]
            .into_iter()
            .map(|mode| SelectOption::new(mode, t(&format!("settings.home.limitDisplayMode.{mode}"))))
            .collect();
        let display = self
            .render_select(
                "home-limit-display",
                value,
                options,
                |this, v, _, cx| this.set_home_limit_display_mode(v, cx),
                cx,
            )
            .max_w(relative(1.));

        let bars = self.settings.home.show_home_limit_bars;
        let bars_reset: Option<(&'static str, OnAct)> = bars.then_some((
            "reset-home-limit-bars",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_home_limit_bars(false, cx)
            }) as OnAct,
        ));
        let bars_row = nested_item(
            item_title(t("settings.home.showLimitBars"), bars_reset, cx),
            super::super::controls::switch("home-limit-bars", bars, false)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_home_limit_bars(!bars, cx))),
        );

        // Provider names are required while tool icons are hidden.
        let required = !self.settings.show_tool_icons;
        let names_saved = self.settings.home.show_home_limit_provider_names;
        let names_on = required || names_saved;
        let names_reset: Option<(&'static str, OnAct)> = names_saved.then_some((
            "reset-home-limit-provider-names",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_home_limit_provider_names(false, cx)
            }) as OnAct,
        ));
        let names_title = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .min_w_0()
            .child(item_title(t("settings.home.showLimitProviderNames"), names_reset, cx))
            .when(required, |el| {
                // `.home-limit-provider-names-reason`
                el.child(
                    div()
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.3))
                        .text_color(theme::muted())
                        .child(t("settings.home.providerNamesRequiredWithoutIcons")),
                )
            });
        let names_row = nested_item(
            names_title,
            super::super::controls::switch("home-limit-provider-names", names_on, required).when(!required, |el| {
                el.on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_home_limit_provider_names(!names_on, cx)),
                )
            }),
        );

        let accounts = self.settings.home.home_limit_account_count;
        let count_reset = (accounts != HOME_LIMIT_ACCOUNT_COUNT_DEFAULT)
            .then(|| (reset_id(ACCOUNT_COUNT_ID), count_reset(ACCOUNT_COUNT_ID)));
        let count_row = nested_item(
            item_title(t("settings.home.limitAccountCount"), count_reset, cx),
            self.home_count_field(ACCOUNT_COUNT_ID),
        );

        let hidden = self.settings.home.hidden_limit_providers();
        let shown = self.home_limit_providers().into_iter().filter(|id| !hidden.contains(id)).count();
        // `.main-view-link.home-limit-providers-link`
        let link = div()
            .id("home-limit-providers-link")
            .test_support()
            .group("home-limit-providers-link")
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .min_h(px(28.))
            .mx(px(-4.))
            .px(px(4.))
            .rounded(px(6.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)).text_color(theme::accent()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.settings_panel.main.home_limit_providers_open = true;
                cx.notify();
            }))
            .child(div().flex_1().min_w_0().truncate().child(t("settings.home.limitProviders")))
            .child(
                div()
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .font_features(crate::ui::tabular_nums())
                    .child(shown.to_string()),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(theme::muted())
                    .group_hover("home-limit-providers-link", |s| s.text_color(theme::accent()))
                    .child(
                        svg()
                            .path(ui_icon("actions", "chevron-down"))
                            .size(px(9.))
                            .text_color(theme::muted())
                            .with_transformation(Transformation::rotate(radians(-std::f32::consts::FRAC_PI_2))),
                    ),
            );
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(nested_item(item_title(t("settings.home.limitDisplayMode"), display_reset, cx), display))
            .child(bars_row.mt(px(6.)))
            .child(names_row.mt(px(6.)))
            .child(count_row.mt(px(6.)))
            .child(link.mt(px(6.)))
    }

    fn set_home_limit_display_mode(&mut self, value: &str, cx: &mut Context<Self>) {
        self.settings.home_limit_display_mode = normalize_home_limit_display_mode(value).into();
        self.save_settings();
        cx.notify();
    }

    fn set_home_limit_bars(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.home.show_home_limit_bars = on;
        self.limits.prefs = self.limits.prefs.with("showHomeLimitBars", Some(json!(on)));
        self.save_settings();
        cx.notify();
    }

    fn set_home_limit_provider_names(&mut self, on: bool, cx: &mut Context<Self>) {
        self.settings.home.show_home_limit_provider_names = on;
        self.save_settings();
        cx.notify();
    }

    /// `onHomeLimitProviderVisibilityToggle`
    fn toggle_home_limit_provider(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let mut hidden: Vec<String> = csv(&self.settings.home.hidden_home_limit_providers)
            .into_iter()
            .filter(|h| provider_ids().any(|k| k == h) || tm_core::limits::catalog::is_plugin_limit_module_id(h))
            .collect();
        if let Some(i) = hidden.iter().position(|h| h == id) {
            hidden.remove(i);
        } else {
            hidden.push(id.to_string());
        }
        self.settings.home.hidden_home_limit_providers =
            crate::settings::home::normalize_hidden_limit_providers(&json!(hidden.join(",")));
        self.save_settings();
        cx.notify();
    }

    /// `onHomeLimitProviderReorder`: the shown rows reorder; providers that
    /// are switched off keep their slots in the saved order.
    fn reorder_home_limit_provider(&mut self, id: &'static str, target: usize, cx: &mut Context<Self>) {
        let full = self.home_limit_order_base();
        let mut shown = self.home_limit_providers();
        let Some(from) = shown.iter().position(|p| *p == id) else { return };
        let target = target.min(shown.len().saturating_sub(1));
        if from == target {
            return;
        }
        let item = shown.remove(from);
        shown.insert(target, item);
        let merged = merge_subset_order(&full, &shown);
        self.settings.home.home_limit_provider_order = normalize_home_limit_order(&json!(merged.join(",")));
        self.save_settings();
        cx.notify();
    }

    /// Keyboard on a module handle: `moveHomeModuleOrder` (Up/Down) or
    /// `reorderHomeModuleOrder` to the first/last slot (Home/End).
    pub(super) fn keyboard_home_module(
        &mut self,
        id: &'static str,
        step: &dyn Fn(usize, usize) -> usize,
        cx: &mut Context<Self>,
    ) {
        let order = normalize_module_order(&self.settings.home_module_order);
        if let Some(from) = order.iter().position(|m| *m == id) {
            self.reorder_home_module(id, step(from, order.len()), cx);
        }
    }

    /// Keyboard on a Home limit provider handle: `moveLimitProvider` /
    /// `reorderLimitProvider` over the whole saved order
    /// (`onHomeLimitProviderMove` / `onHomeLimitProviderReorder`).
    pub(super) fn keyboard_home_limit_provider(
        &mut self,
        id: &'static str,
        step: &dyn Fn(usize, usize) -> usize,
        cx: &mut Context<Self>,
    ) {
        let mut order = self.home_limit_order_base();
        let Some(from) = order.iter().position(|p| *p == id) else { return };
        let to = step(from, order.len());
        if to == from {
            return;
        }
        let item = order.remove(from);
        order.insert(to, item);
        self.settings.home.home_limit_provider_order = normalize_home_limit_order(&json!(order.join(",")));
        self.save_settings();
        cx.notify();
    }

    /// `renderHomeLimitProviderList`: the inspector's sub-page.
    pub(super) fn render_home_limit_provider_page(&mut self, cx: &mut Context<Self>) -> Div {
        let providers = self.home_limit_providers();
        let hidden = self.settings.home.hidden_limit_providers();
        let has_custom_order = !self.settings.home.home_limit_provider_order.is_empty();
        let count = providers.len();
        // `.main-view-back`
        let back = div()
            .id("home-limit-providers-back")
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(28.))
            .px(px(8.))
            .py(px(4.))
            .mt(px(-4.))
            .mb(px(6.))
            .ml(px(-6.))
            .rounded(px(6.))
            .border_1()
            .border_color(transparent_black())
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.09)))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.settings_panel.main.home_limit_providers_open = false;
                cx.notify();
            }))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .flex_none()
                    .text_color(theme::text())
                    .with_transformation(Transformation::rotate(radians(std::f32::consts::FRAC_PI_2))),
            )
            .child(t("views.home"));
        let title = div()
            .mb(px(4.))
            .text_size(theme::ts(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(t("settings.home.limitProviders"));
        // `.settings-note-row.home-limit-provider-header`
        let header = div()
            .mb(px(1.))
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(note(t("settings.home.limitProvidersNote")).flex_1().min_w_0())
            .child(tool_header_action("reset-home-limit-provider-order", !has_custom_order).when(
                has_custom_order,
                |el| {
                    el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.settings.home.home_limit_provider_order.clear();
                        this.save_settings();
                        cx.notify();
                    }))
                },
            ));
        let rows: Vec<AnyElement> = providers
            .iter()
            .copied()
            .enumerate()
            .map(|(index, id)| {
                let is_hidden = hidden.contains(&id);
                let label: SharedString = provider_settings_label(id).into();
                let group = SharedString::from(format!("home-limit-provider-{id}"));
                let dragged = DraggedPref { kind: PrefKind::HomeLimitProvider, id, label: label.clone() };
                div()
                    .id(SharedString::from(format!("home-limit-provider-row-{id}")))
                    .test_support()
                    .group(group.clone())
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .min_w_0()
                    .mx(px(-2.))
                    .px(px(2.))
                    .py(px(1.))
                    .rounded(px(6.))
                    .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedPref>(|s, d, _, _| {
                        if d.kind == PrefKind::HomeLimitProvider { s.bg(alpha(theme::accent_rgb(), 0.06)) } else { s }
                    })
                    .on_drop(cx.listener(move |this, dragged: &DraggedPref, _, cx| {
                        if dragged.kind == PrefKind::HomeLimitProvider {
                            this.reorder_home_limit_provider(dragged.id, index, cx);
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
                            .when(is_hidden, |el| el.opacity(0.58))
                            .child(label),
                    )
                    .child(eye_button(SharedString::from(format!("home-limit-provider-eye-{id}")), is_hidden).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_home_limit_provider(id, cx)),
                    ))
                    .child(
                        self.order_handle(OrderTarget::HomeLimitProvider(id), count, cx)
                            .when(count <= 1, |el| el.opacity(0.34)),
                    )
                    .into_any_element()
            })
            .collect();
        div().flex().flex_col().min_w_0().child(div().flex().child(back)).child(title).child(
            div().id("home-limit-provider-list").flex().flex_col().gap(px(0.)).min_w_0().child(header).children(rows),
        )
    }
}

fn reset_id(id: &str) -> &'static str {
    match id {
        "tool" => "reset-home-count-tool",
        "model" => "reset-home-count-model",
        "session" => "reset-home-count-session",
        "device" => "reset-home-count-device",
        _ => "reset-home-limit-account-count",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn module_order_keeps_plugins_and_hidden_normalizes() {
        assert_eq!(normalize_module_order("").join(","), DEFAULT_HOME_MODULE_ORDER);
        assert_eq!(normalize_module_order("trends,limits,x")[..2], ["trends", "limits"]);
        let saved = "limits,plugin:abc/view,tool,model,session,device,trends,subscriptions";
        let next = ["tool", "limits", "model", "session", "device", "trends", "subscriptions"];
        assert_eq!(
            merge_module_order(saved, &next),
            "tool,plugin:abc/view,limits,model,session,device,trends,subscriptions"
        );
        let all = HOME_MODULES.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(",");
        assert!(normalize_hidden_modules(&all).is_empty());
        assert_eq!(normalize_hidden_modules("Tool, bogus,tool,device"), vec!["tool", "device"]);
        assert_eq!(normalize_count("tool", "99"), 50);
        assert_eq!(normalize_count("device", "x"), 4);
        assert_eq!(normalize_count("model", "2.9"), 2);
    }
}
