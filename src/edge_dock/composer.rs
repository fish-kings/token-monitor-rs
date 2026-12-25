//! The dock's item composer (upstream `renderer/edgeDock/composer.js` +
//! `composer.css`): a vertical miniature of the dock (drag to reorder, click
//! to configure, + to add) beside the selected item's options.

use std::cell::RefCell;

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};

use super::cells::{connected_providers, default_items};
use super::settings::{STAT_METRICS, item_id, normalize_items};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings_panel::controls::{SelectOption, inline_options, settings_item, switch};
use crate::theme::{self, alpha};
use tm_core::limits::model::{LimitProvider, LimitWindow, WindowKind};

/// `ui`: selection and the open add menu (kept outside the form, which
/// repaints on every settings save).
#[derive(Default)]
struct ComposerUi {
    selected: String,
    menu_open: bool,
}

thread_local! {
    static UI: RefCell<ComposerUi> = RefCell::default();
}

fn ui<R>(f: impl FnOnce(&mut ComposerUi) -> R) -> R {
    UI.with(|u| f(&mut u.borrow_mut()))
}

/// The action pseudo-item (`refreshItem`).
const REFRESH_ID: &str = "action:refresh";

#[derive(Clone)]
struct DraggedDockItem {
    id: String,
    label: SharedString,
}

impl Render for DraggedDockItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(8.))
            .bg(alpha(theme::overlay_rgb(), 0.16))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(self.label.clone())
    }
}

/// `itemLabel`
fn item_label(item: &Value) -> SharedString {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    match s("type") {
        "action" => t("settings.common.refresh"),
        "stat" => match s("metric") {
            "liveRate" => t("edgeDock.stat.liveRate"),
            "sessions" => t("edgeDock.sessions"),
            m => t(&format!("edgeDock.period.{m}")),
        },
        _ => tm_core::limits::catalog::provider_label(s("provider")).into(),
    }
}

/// `markFor`: the brand mark, the stat glyph, or the refresh glyph.
fn item_mark(item: &Value, small: bool) -> AnyElement {
    let size = if small { 13. } else { 16. };
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    match s("type") {
        "action" => div().text_size(px(size)).text_color(theme::text()).child("↻").into_any_element(),
        "stat" => {
            let glyph = match s("metric") {
                "liveRate" => t("edgeDock.statGlyph.liveRate"),
                "sessions" => t("edgeDock.statGlyph.sessions"),
                m => t(&format!("edgeDock.periodShort.{m}")),
            };
            div()
                .text_size(px(9.))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(px(9.))
                .text_color(theme::text())
                .max_w(px(34.))
                .overflow_hidden()
                .child(glyph)
                .into_any_element()
        }
        _ => {
            let provider = s("provider");
            let icon = crate::views::limits::provider_icon(provider);
            if icon != "token-monitor" {
                svg().path(crate::assets::brand_icon(icon)).size(px(size)).text_color(theme::text()).into_any_element()
            } else {
                div().size(px(8.)).rounded_full().bg(crate::views::limits::provider_color(provider)).into_any_element()
            }
        }
    }
}

fn id_for(item: &Value) -> String {
    if item.get("type").and_then(Value::as_str) == Some("action") { REFRESH_ID.into() } else { item_id(item) }
}

/// `antigravityQuotaWindow(window).groupLabel`: "<group> 5-hour" /
/// "<group> Weekly" windows belong to a model group.
pub(crate) fn antigravity_group_label(w: &LimitWindow) -> Option<String> {
    let label = w.label.trim();
    let lower = label.to_lowercase();
    let suffix = match w.kind {
        WindowKind::Session => " 5-hour",
        WindowKind::Weekly => " weekly",
        _ => return None,
    };
    if !lower.ends_with(suffix) {
        return None;
    }
    let group = label[..label.len() - suffix.len()].trim();
    (!group.is_empty()).then(|| group.to_string())
}

/// `antigravityGroupKey(window)`: `["group","<label>"]`, or empty.
pub(crate) fn antigravity_group_key(w: &LimitWindow) -> String {
    antigravity_group_label(w).map(|g| json!(["group", g]).to_string()).unwrap_or_default()
}

/// `antigravityGroupLabel(key)`: the group a stored key names, or empty.
pub(crate) fn antigravity_key_group(key: &str) -> String {
    if key.len() > 400 || !key.starts_with("[\"group\",") {
        return String::new();
    }
    match serde_json::from_str::<Value>(key) {
        Ok(Value::Array(parts)) if parts.len() == 2 => {
            parts[1].as_str().map(|g| g.trim().to_string()).unwrap_or_default()
        }
        _ => String::new(),
    }
}

/// `selectableLimitWindows(provider, settings)`: metered windows, minus
/// Codex's additional limits while those are hidden.
pub(crate) fn selectable_windows(p: &LimitProvider, show_codex_additional: bool) -> Vec<&LimitWindow> {
    p.windows
        .iter()
        .filter(|w| w.show_meter && !(p.provider == "codex" && w.additional && !show_codex_additional))
        .collect()
}

/// `selectedLimitWindow(provider, key)`: the one selectable window a pin
/// names (an ambiguous legacy key names none).
pub(crate) fn selected_window<'a>(
    p: &'a LimitProvider,
    key: &str,
    show_codex_additional: bool,
) -> Option<&'a LimitWindow> {
    let found: Vec<&LimitWindow> = selectable_windows(p, show_codex_additional)
        .into_iter()
        .filter(|w| tm_core::limits::usage_items::window_keys(w).iter().any(|k| k == key))
        .collect();
    (found.len() == 1).then(|| found[0])
}

/// The composer's `windowLabel(record, window)`: Codex's additional limits
/// by `codexAdditionalWindowLabel`, everything else by
/// `providerWindowLabel(record, window, 'Quota')`.
fn composer_window_label(p: &LimitProvider, w: &LimitWindow) -> String {
    if p.provider == "codex" && w.additional {
        let name = w.label.trim();
        let period = match w.kind {
            WindowKind::Daily => "Daily",
            WindowKind::Weekly => "Weekly",
            WindowKind::Billing => "Monthly",
            WindowKind::Session => "Session",
        };
        if name.is_empty() {
            return period.into();
        }
        let matching = p.windows.iter().filter(|c| c.additional && c.label.trim().eq_ignore_ascii_case(name)).count();
        let display =
            if name.eq_ignore_ascii_case("gpt-reserve") { "Luna Reserve".to_string() } else { name.to_string() };
        return if matching > 1 { format!("{display} · {period}") } else { display };
    }
    crate::views::limits::nodes::label_of(p, w, "Quota")
}

/// A `windowChoices` entry: its value, the stored keys it answers to, and
/// its label.
struct WindowChoice {
    value: String,
    keys: Vec<String>,
    label: String,
}

impl TokenMonitor {
    /// `effectiveItems`: the stored list, or the automatic default.
    fn dock_effective_items(&self) -> Vec<Value> {
        self.settings
            .edge_dock
            .items
            .clone()
            .unwrap_or_else(|| default_items(self.displayed_limits(), self.settings.limit_providers.as_deref()))
    }

    fn dock_persist_items(&mut self, items: Vec<Value>, cx: &mut Context<Self>) {
        self.settings.edge_dock.items = normalize_items(Some(&Value::Array(items)));
        self.save_settings();
        cx.notify();
    }

    fn dock_update_item(&mut self, id: &str, change: Value, cx: &mut Context<Self>) {
        let items = self
            .dock_effective_items()
            .into_iter()
            .map(|mut item| {
                if item_id(&item) == id
                    && let (Some(obj), Some(patch)) = (item.as_object_mut(), change.as_object())
                {
                    for (k, v) in patch {
                        obj.insert(k.clone(), v.clone());
                    }
                }
                item
            })
            .collect();
        self.dock_persist_items(items, cx);
    }

    /// `#edgeDockComposer`
    pub(crate) fn render_edge_dock_composer(&mut self, cx: &mut Context<Self>) -> Div {
        let automatic = self.settings.edge_dock.items.is_none();
        let refresh = self.settings.edge_dock.refresh_enabled;
        let mut items = self.dock_effective_items();
        if refresh {
            items.push(json!({ "type": "action", "action": "refresh" }));
        }
        let ids: Vec<String> = items.iter().map(id_for).collect();
        let (selected, menu_open) = ui(|u| {
            if !u.selected.is_empty() && !ids.contains(&u.selected) {
                u.selected.clear();
            }
            if !u.menu_open
                && u.selected.is_empty()
                && let Some(first) = ids.first()
            {
                u.selected = first.clone();
            }
            (u.selected.clone(), u.menu_open)
        });

        // `.edge-dock-composer-heading`
        let mut actions = div().flex().items_center().gap(px(8.)).min_w_0().child(
            div()
                .truncate()
                .text_size(theme::ts(9.))
                .text_color(theme::muted())
                .child(t("settings.edgeDock.itemsHint")),
        );
        if !automatic || refresh {
            actions = actions.child(
                div()
                    .id("edge-dock-composer-reset")
                    .test_support()
                    .flex_none()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::accent())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::accent_rgb(), 0.12)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        ui(|u| *u = ComposerUi::default());
                        this.settings.edge_dock.items = None;
                        this.settings.edge_dock.refresh_enabled = false;
                        this.save_settings();
                        cx.notify();
                    }))
                    .child(t("settings.edgeDock.reset")),
            );
        }
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .min_h(px(22.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(t("settings.edgeDock.items"))
            .child(actions);

        // `.edge-dock-composer-rail`
        let count = items.len();
        let mut rail = div()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .py(px(10.))
            .w(px(50.))
            .flex_none()
            .rounded(px(25.))
            .bg(alpha(theme::sunken_rgb(), 0.42))
            .border_1()
            .border_color(theme::line());
        for (index, item) in items.iter().enumerate() {
            let id = id_for(item);
            let is_stat = item.get("type").and_then(Value::as_str) == Some("stat");
            let is_selected = id == selected;
            let label = item_label(item);
            let pick = id.clone();
            let mut button =
                div()
                    .id(SharedString::from(format!("edge-dock-composer-item-{id}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_center()
                    .map(|el| {
                        if is_stat { el.w(px(38.)).h(px(26.)).rounded(px(9.)) } else { el.size(px(34.)).rounded_full() }
                    })
                    .bg(alpha(theme::overlay_rgb(), if is_selected { 0.10 } else { 0.04 }))
                    .border_1()
                    .border_color(if is_selected { theme::accent() } else { alpha(theme::overlay_rgb(), 0.16) })
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        ui(|u| {
                            u.selected = pick.clone();
                            u.menu_open = false;
                        });
                        cx.notify();
                    }))
                    .child(item_mark(item, false));
            if count > 1 && id != REFRESH_ID {
                button = button
                    .on_drag(DraggedDockItem { id: id.clone(), label }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedDockItem>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                    .on_drop(cx.listener(move |this, dragged: &DraggedDockItem, _, cx| {
                        let mut list = this.dock_effective_items();
                        let Some(from) = list.iter().position(|i| item_id(i) == dragged.id) else { return };
                        let moved = list.remove(from);
                        list.insert(index.min(list.len()), moved);
                        this.dock_persist_items(list, cx);
                    }));
            }
            rail = rail.child(button);
        }
        rail = rail.child(
            div()
                .id("edge-dock-composer-add")
                .test_support()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(theme::line())
                .text_size(px(14.))
                .text_color(if menu_open { theme::accent() } else { theme::muted() })
                .when(menu_open, |el| el.bg(alpha(theme::accent_rgb(), 0.12)))
                .cursor_pointer()
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    ui(|u| {
                        u.menu_open = !u.menu_open;
                        if u.menu_open {
                            u.selected.clear();
                        }
                    });
                    cx.notify();
                }))
                .child("+"),
        );

        let detail =
            if menu_open { self.dock_add_menu(&items, cx) } else { self.dock_item_detail(&items, &selected, cx) };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(8.))
            .pb(px(4.))
            .min_w_0()
            .child(heading)
            .child(div().flex().items_start().gap(px(10.)).min_w_0().child(rail).child(detail))
    }

    /// `.edge-dock-composer-detail`
    fn dock_detail_pane() -> Div {
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .px(px(12.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(alpha(theme::overlay_rgb(), 0.04))
            .text_size(theme::ts(11.))
    }

    /// `addMenu`
    fn dock_add_menu(&mut self, items: &[Value], cx: &mut Context<Self>) -> Div {
        let present: Vec<String> = items.iter().map(id_for).collect();
        let added: Vec<String> =
            items.iter().filter_map(|i| i.get("provider").and_then(Value::as_str).map(str::to_string)).collect();
        let enabled = match &self.settings.limit_providers {
            Some(_) => tm_core::limits::catalog::parse_limit_providers(self.settings.limit_providers.as_deref()),
            None => connected_providers(self.displayed_limits(), None),
        };
        let limits: Vec<Value> = enabled
            .into_iter()
            .filter(|p| !tm_core::limits::catalog::is_model_list(p) && !added.iter().any(|a| a == p))
            .map(|provider| json!({ "type": "limit", "provider": provider, "hiddenAccounts": [], "showUsage": true, "windowKey": "" }))
            .collect();
        let usage: Vec<Value> = STAT_METRICS
            .iter()
            .filter(|m| **m != "sessions")
            .map(|m| json!({ "type": "stat", "metric": m }))
            .filter(|i| !present.contains(&item_id(i)))
            .collect();
        let sessions: Vec<Value> = if present.iter().any(|p| p == "stat:sessions") {
            Vec::new()
        } else {
            vec![json!({ "type": "stat", "metric": "sessions", "runningOnly": false, "groupBy": "none" })]
        };
        let actions: Vec<Value> = if self.settings.edge_dock.refresh_enabled {
            Vec::new()
        } else {
            vec![json!({ "type": "action", "action": "refresh" })]
        };
        let mut pane = Self::dock_detail_pane();
        let mut any = false;
        for (title, entries) in [
            ("settings.edgeDock.addLimits", limits),
            ("settings.edgeDock.addUsage", usage),
            ("settings.edgeDock.addSessions", sessions),
            ("settings.edgeDock.addActions", actions),
        ] {
            if entries.is_empty() {
                continue;
            }
            any = true;
            let mut group = div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(div().text_size(theme::ts(9.5)).text_color(theme::muted()).child(t(title)));
            for entry in entries {
                let id = id_for(&entry);
                let is_limit = entry.get("type").and_then(Value::as_str) == Some("limit");
                let label = item_label(&entry);
                group = group.child(
                    div()
                        .id(SharedString::from(format!("edge-dock-composer-add-{id}")))
                        .test_support()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .px(px(6.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .cursor_pointer()
                        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
                        .when(is_limit, |el| el.child(item_mark(&entry, true)))
                        .child(label)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            ui(|u| {
                                u.menu_open = false;
                                u.selected = id_for(&entry);
                            });
                            if entry.get("type").and_then(Value::as_str) == Some("action") {
                                this.settings.edge_dock.refresh_enabled = true;
                                this.save_settings();
                                cx.notify();
                            } else {
                                let mut list = this.dock_effective_items();
                                list.push(entry.clone());
                                this.dock_persist_items(list, cx);
                            }
                        })),
                );
            }
            pane = pane.child(group);
        }
        if !any {
            pane = pane.child(div().text_color(theme::muted()).child(t("settings.edgeDock.nothingToAdd")));
        }
        pane
    }

    fn dock_switch_row(
        &self,
        id: String,
        title: &str,
        on: bool,
        act: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        settings_item(
            div().child(t(title)),
            switch(SharedString::from(id), on, false)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| act(this, cx))),
            false,
        )
    }

    /// `detail(items)` for the selected item.
    fn dock_item_detail(&mut self, items: &[Value], selected: &str, cx: &mut Context<Self>) -> Div {
        let pane = Self::dock_detail_pane();
        let Some(item) = items.iter().find(|i| id_for(i) == selected).cloned() else {
            let hint = if self.settings.edge_dock.items.is_none() {
                "settings.edgeDock.automaticHint"
            } else if items.is_empty() {
                "settings.edgeDock.emptyHint"
            } else {
                "settings.edgeDock.selectHint"
            };
            return pane.child(div().text_color(theme::muted()).child(t(hint)));
        };
        let id = id_for(&item);
        let remove_id = id.clone();
        let head = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(theme::ts(12.))
            .child(item_mark(&item, true))
            .child(div().flex_1().min_w_0().truncate().child(item_label(&item)))
            .child(
                div()
                    .id("edge-dock-composer-remove")
                    .test_support()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(6.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        ui(|u| u.selected.clear());
                        if remove_id == REFRESH_ID {
                            this.settings.edge_dock.refresh_enabled = false;
                            this.save_settings();
                            cx.notify();
                        } else {
                            let list =
                                this.dock_effective_items().into_iter().filter(|i| item_id(i) != remove_id).collect();
                            this.dock_persist_items(list, cx);
                        }
                    }))
                    .child(t("settings.edgeDock.remove")),
            );
        let mut pane = pane.child(head);
        let note = |key: &str| div().text_color(theme::muted()).child(t(key));
        let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        match s("type").as_str() {
            "action" => return pane.child(note("settings.edgeDock.refreshNote")),
            "stat" if s("metric") == "sessions" => {
                let running_only = item.get("runningOnly") == Some(&Value::Bool(true));
                let i1 = id.clone();
                pane = pane.child(note("settings.edgeDock.statNote.sessions")).child(self.dock_switch_row(
                    "edge-dock-composer-running-only".into(),
                    "settings.edgeDock.runningOnly",
                    running_only,
                    move |this, cx| this.dock_update_item(&i1, json!({ "runningOnly": !running_only }), cx),
                    cx,
                ));
                let group = if s("groupBy") == "client" { "client" } else { "none" };
                let detail = if s("cellDetail") == "rate" { "rate" } else { "clients" };
                pane = pane
                    .child(settings_item(
                        div().child(t("settings.edgeDock.groupBy")),
                        inline_options(
                            "edge-dock-composer-group-by",
                            group,
                            vec![
                                SelectOption::new("none", t("settings.edgeDock.groupBy.none")),
                                SelectOption::new("client", t("settings.edgeDock.groupBy.client")),
                            ],
                            |this, value, _, cx| {
                                this.dock_update_item("stat:sessions", json!({ "groupBy": value }), cx)
                            },
                            cx,
                        ),
                        false,
                    ))
                    .child(settings_item(
                        div().child(t("settings.edgeDock.cellDetail")),
                        inline_options(
                            "edge-dock-composer-cell-detail",
                            detail,
                            vec![
                                SelectOption::new("clients", t("settings.edgeDock.cellDetail.clients")),
                                SelectOption::new("rate", t("settings.edgeDock.cellDetail.rate")),
                            ],
                            |this, value, _, cx| {
                                this.dock_update_item("stat:sessions", json!({ "cellDetail": value }), cx)
                            },
                            cx,
                        ),
                        false,
                    ));
                return pane;
            }
            "stat" => {
                let key = if s("metric") == "liveRate" {
                    "settings.edgeDock.statNote.liveRate"
                } else {
                    "settings.edgeDock.statNote.usage"
                };
                return pane.child(note(key));
            }
            _ => {}
        }
        let provider = s("provider");
        let show_usage = item.get("showUsage") != Some(&Value::Bool(false));
        let show_sessions = item.get("showSessions") != Some(&Value::Bool(false));
        let (i1, i2) = (id.clone(), id.clone());
        pane = pane
            .child(self.dock_switch_row(
                "edge-dock-composer-show-usage".into(),
                "settings.edgeDock.showUsage",
                show_usage,
                move |this, cx| this.dock_update_item(&i1, json!({ "showUsage": !show_usage }), cx),
                cx,
            ))
            .child(self.dock_switch_row(
                "edge-dock-composer-show-sessions".into(),
                "settings.edgeDock.showSessions",
                show_sessions,
                move |this, cx| this.dock_update_item(&i2, json!({ "showSessions": !show_sessions }), cx),
                cx,
            ));
        pane = pane.child(self.dock_window_row(&item, cx));
        if provider == "codex" {
            let mode = if s("accountMode") == "lowest" { "lowest" } else { "active" };
            pane = pane.child(settings_item(
                div().child(t("settings.edgeDock.limitValue")),
                inline_options(
                    "edge-dock-composer-account-mode",
                    mode,
                    vec![
                        SelectOption::new("active", t("trayComposer.account.active")),
                        SelectOption::new("lowest", t("trayComposer.account.lowest")),
                    ],
                    |this, value, _, cx| this.dock_update_item("limit:codex", json!({ "accountMode": value }), cx),
                    cx,
                ),
                false,
            ));
        }
        if provider == "thirdparty" {
            let mode = if s("accountMode") == "specific" { "specific" } else { "lowest" };
            pane = pane.child(settings_item(
                div().child(t("settings.edgeDock.limitValue")),
                inline_options(
                    "edge-dock-composer-thirdparty-mode",
                    mode,
                    vec![
                        SelectOption::new("lowest", t("trayComposer.account.lowest")),
                        SelectOption::new("specific", t("trayComposer.account.specific")),
                    ],
                    |this, value, _, cx| {
                        let mut change = json!({ "accountMode": value });
                        if value == "specific" {
                            let current =
                                this.dock_effective_items().into_iter().find(|i| item_id(i) == "limit:thirdparty");
                            let stored = current
                                .as_ref()
                                .and_then(|i| i.get("accountKey"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string();
                            let key = if stored.is_empty() {
                                current
                                    .as_ref()
                                    .and_then(|i| this.dock_headline_accounts(i).first().map(|(k, _)| k.clone()))
                                    .unwrap_or_default()
                            } else {
                                stored
                            };
                            change["accountKey"] = json!(key);
                        }
                        this.dock_update_item("limit:thirdparty", change, cx)
                    },
                    cx,
                ),
                false,
            ));
            if mode == "specific" {
                pane = pane.child(self.dock_account_row(&item, cx));
            }
        }
        // `.edge-dock-composer-accounts`: which accounts the cell shows.
        let accounts: Vec<(String, String, String)> = {
            let mut seen = Vec::new();
            self.displayed_limits()
                .providers
                .iter()
                .filter(|p| p.provider == provider && !p.account_key.is_empty())
                .enumerate()
                .filter(|(_, p)| {
                    let fresh = !seen.contains(&p.account_key);
                    seen.push(p.account_key.clone());
                    fresh
                })
                .map(|(i, p)| {
                    (
                        p.account_key.clone(),
                        crate::views::limits::account_title(p, i),
                        crate::views::limits::provider_plan(p),
                    )
                })
                .collect()
        };
        if accounts.len() > 1 {
            let hidden: Vec<String> = item
                .get("hiddenAccounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            let mut group = div().flex().flex_col().gap(px(4.)).child(
                div().text_size(theme::ts(9.5)).text_color(theme::muted()).child(t("settings.edgeDock.accounts")),
            );
            for (key, name, plan) in accounts {
                let shown = !hidden.contains(&key);
                let (item_key, hidden) = (id.clone(), hidden.clone());
                group = group.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            switch(SharedString::from(format!("edge-dock-composer-account-{key}")), shown, false)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let mut next = hidden.clone();
                                    if shown {
                                        next.push(key.clone());
                                    } else {
                                        next.retain(|k| *k != key);
                                    }
                                    this.dock_update_item(&item_key, json!({ "hiddenAccounts": next }), cx);
                                })),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .when(!plan.is_empty() && plan != name, |el| {
                            el.child(div().flex_none().text_color(theme::muted()).child(plan))
                        }),
                );
            }
            pane = pane.child(group);
        }
        pane
    }
}

impl TokenMonitor {
    /// `windowChoices(item)`: Antigravity's model groups first, then every
    /// selectable window of the item's visible accounts. A row hidden from
    /// the provider's card is not offered, unless it is the current pin.
    fn dock_window_choices(&self, item: &Value) -> Vec<WindowChoice> {
        let provider = item.get("provider").and_then(Value::as_str).unwrap_or("");
        let pinned = item.get("windowKey").and_then(Value::as_str).unwrap_or("");
        let hidden: Vec<&str> = item
            .get("hiddenAccounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let prefs = &self.limits.prefs;
        let mut groups: Vec<WindowChoice> = Vec::new();
        let mut choices: Vec<WindowChoice> = Vec::new();
        for record in &self.displayed_limits().providers {
            if record.provider != provider
                || (!record.account_key.is_empty() && hidden.contains(&record.account_key.as_str()))
            {
                continue;
            }
            for w in selectable_windows(record, prefs.show_codex_additional) {
                let hidden_window = tm_core::limits::usage_items::is_window_hidden(&prefs.hidden_items, provider, w);
                if provider == "antigravity" {
                    let group = antigravity_group_key(w);
                    if !group.is_empty()
                        && (!hidden_window || group == pinned)
                        && !groups.iter().any(|g| g.value == group)
                    {
                        let label = antigravity_key_group(&group);
                        groups.push(WindowChoice {
                            value: group.clone(),
                            keys: vec![group],
                            label: t_with("settings.edgeDock.window.group", &[("group", &label)]).to_string(),
                        });
                    }
                }
                let key = tm_core::limits::usage_items::window_key(w);
                if key.is_empty() || choices.iter().any(|c| c.value == key) {
                    continue;
                }
                let keys = tm_core::limits::usage_items::window_keys(w);
                if hidden_window && !keys.iter().any(|k| k == pinned) {
                    continue;
                }
                choices.push(WindowChoice { value: key, keys, label: composer_window_label(record, w) });
            }
        }
        groups.extend(choices);
        groups
    }

    /// `windowRow(item)`: which quota the rail cell headlines.
    fn dock_window_row(&mut self, item: &Value, cx: &mut Context<Self>) -> Div {
        let provider = item.get("provider").and_then(Value::as_str).unwrap_or("");
        let pinned = item.get("windowKey").and_then(Value::as_str).unwrap_or("").to_string();
        let mut choices = vec![WindowChoice {
            value: String::new(),
            keys: Vec::new(),
            label: t("settings.edgeDock.window.auto").to_string(),
        }];
        choices.extend(self.dock_window_choices(item));
        let matching: Vec<&WindowChoice> =
            if pinned.is_empty() { Vec::new() } else { choices.iter().filter(|c| c.keys.contains(&pinned)).collect() };
        let selected = if matching.len() == 1 { matching[0].value.clone() } else { pinned.clone() };
        if !pinned.is_empty() && matching.len() != 1 {
            let group = antigravity_key_group(&pinned);
            let label = if group.is_empty() {
                t("settings.edgeDock.window.unavailable")
            } else {
                t_with("settings.edgeDock.window.groupUnavailable", &[("group", &group)])
            };
            choices.push(WindowChoice { value: pinned.clone(), keys: Vec::new(), label: label.to_string() });
        }
        let title = if provider == "antigravity" { "settings.edgeDock.limitValue" } else { "settings.edgeDock.window" };
        settings_item(
            div().child(t(title)),
            self.render_select(
                "edge-dock-composer-window",
                &selected,
                choices.into_iter().map(|c| SelectOption::new(c.value, c.label)).collect(),
                |this, value, _, cx| {
                    let id = ui(|u| u.selected.clone());
                    this.dock_update_item(&id, json!({ "windowKey": value }), cx);
                },
                cx,
            ),
            false,
        )
    }

    /// `headlineAccountChoices(item)`: the item's visible accounts, as
    /// `(accountKey, label)`.
    fn dock_headline_accounts(&self, item: &Value) -> Vec<(String, String)> {
        let provider = item.get("provider").and_then(Value::as_str).unwrap_or("");
        let hidden: Vec<&str> = item
            .get("hiddenAccounts")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let mask = self.limits.prefs.mask_emails;
        let mut seen: Vec<String> = Vec::new();
        self.displayed_limits()
            .providers
            .iter()
            .filter(|p| {
                p.provider == provider && !p.account_key.is_empty() && !hidden.contains(&p.account_key.as_str())
            })
            .filter(|p| {
                let fresh = !seen.contains(&p.account_key);
                seen.push(p.account_key.clone());
                fresh
            })
            .map(|p| {
                let email = if mask {
                    crate::views::limits::present::mask_email_address(&p.account_email)
                } else {
                    p.account_email.clone()
                };
                let label = [p.account_name.clone(), email, p.plan_label.clone()]
                    .into_iter()
                    .find(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| tm_core::limits::catalog::provider_label(provider).to_string());
                (p.account_key.clone(), label)
            })
            .collect()
    }

    /// `accountRow(item)`: the third-party account a `specific` cell follows.
    fn dock_account_row(&mut self, item: &Value, cx: &mut Context<Self>) -> Div {
        let current = item.get("accountKey").and_then(Value::as_str).unwrap_or("").to_string();
        let accounts = self.dock_headline_accounts(item);
        let mut options: Vec<SelectOption> = Vec::new();
        if !accounts.iter().any(|(k, _)| *k == current) {
            options.push(SelectOption::new(current.clone(), t("trayComposer.account.none")));
        }
        options.extend(accounts.into_iter().map(|(k, label)| SelectOption::new(k, label)));
        settings_item(
            div().child(t("trayComposer.account.specificLabel")),
            self.render_select(
                "edge-dock-composer-account",
                &current,
                options,
                |this, value, _, cx| {
                    let id = ui(|u| u.selected.clone());
                    this.dock_update_item(&id, json!({ "accountKey": value }), cx);
                },
                cx,
            ),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn antigravity_groups_round_trip() {
        let l = tm_core::limits::model::LimitsSummary::from_value(&json!({ "providers": [{
            "provider": "antigravity", "status": "ok", "windows": [
                { "kind": "weekly", "label": "Gemini Pro Weekly", "usedPercent": 10 },
                { "kind": "daily", "label": "Gemini Pro Weekly", "usedPercent": 10 }
            ]
        }] }));
        // Windows come back in kind order: daily, then weekly.
        let w = &l.providers[0].windows;
        let (daily, weekly) = (&w[0], &w[1]);
        assert_eq!(antigravity_group_label(weekly).as_deref(), Some("Gemini Pro"));
        let key = antigravity_group_key(weekly);
        assert_eq!(key, r#"["group","Gemini Pro"]"#);
        assert_eq!(antigravity_key_group(&key), "Gemini Pro");
        assert_eq!(antigravity_key_group(r#"["id","x"]"#), "");
        assert_eq!(antigravity_group_key(daily), "");
        let pin = tm_core::limits::usage_items::window_key(weekly);
        assert!(selected_window(&l.providers[0], &pin, true).is_some());
    }
}
