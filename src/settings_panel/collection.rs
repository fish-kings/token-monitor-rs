//! Collection section (`#toolsSettingsDetails`): the tracked tools list with
//! its search filter (`settingsListFilter.js`) and the Usage collection card.
//!
//! Each tracked tool has the eye (`hiddenClients`) and pin (`pinnedClients`)
//! buttons and drags to reorder (`clientDisplayOrder`), which the Tools view
//! applies (`tm_core::client_prefs`).
//!
//! Not ported here: the health drill-down, WSL, data retention, export and
//! model pricing.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::graph::HISTORY_INTERVAL_VALUES_MS;
use tm_core::catalog::{self, Vendor};
use tm_core::client_prefs;

use super::FullScan;
use super::controls::{
    OnAct, SelectOption, group_header, item_desc, item_title, note, page_card, settings_item, switch,
};
use super::main_screen::tool_header_action;
use crate::app::TokenMonitor;
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::settings::defaults;
use crate::theme::{self, alpha};

/// `KNOWN_CLIENTS`: every catalog client id, in display order.
pub fn known_clients() -> Vec<&'static str> {
    catalog::CLIENTS.iter().map(|v| v.id).collect()
}

/// The tracked-tools row being dragged (also its drag preview).
#[derive(Clone)]
pub(crate) struct DraggedClient {
    id: &'static str,
    label: &'static str,
}

impl Render for DraggedClient {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // `.tool-preference-row.dragging`
        let vendor = catalog::client(self.id);
        div()
            .h(px(30.))
            .w(px(200.))
            .px(px(8.))
            .flex()
            .items_center()
            .gap(px(7.))
            .rounded(px(6.))
            .bg(alpha(theme::panel_rgb(), 0.96))
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.62))
            .text_size(theme::ts(11.))
            .font_family(theme::ui_font())
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::text())
            .children(vendor.map(|v| list_icon(v, 14., theme::text())))
            .child(div().min_w_0().truncate().child(self.label))
    }
}

/// `normalizeListQuery` + `listTextMatches` over `${label} ${id}`.
pub fn list_text_matches(text: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || text.to_lowercase().contains(&query)
}

impl TokenMonitor {
    pub(crate) fn render_collection_section(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .pt(px(2.))
            .child(self.render_tool_preferences(cx))
            .child(self.render_usage_collection(cx).mt(px(10.)))
    }

    /// `.settings-tools-subgroup`
    fn render_tool_preferences(&mut self, cx: &mut Context<Self>) -> Div {
        let query = self.settings_panel.tool_query.clone();
        let filtering = !query.trim().is_empty();
        let tracked_ids = self.settings.collect.clients.clone();
        let is_tracked = |id: &str| tracked_ids.iter().any(|c| c == id);
        let matches = |v: &Vendor| list_text_matches(&format!("{} {}", v.label, v.id), &query);
        // `toolPreferenceRows`: every tool in display order (custom order, or
        // pinned first then catalog order), split into tracked and not.
        let ordered: Vec<&'static Vendor> =
            self.client_display_ids().iter().filter_map(|id| catalog::client(id)).collect();
        let tracked: Vec<&'static Vendor> = ordered.iter().copied().filter(|v| is_tracked(v.id)).collect();
        let untracked: Vec<&'static Vendor> = ordered.iter().copied().filter(|v| !is_tracked(v.id)).collect();
        let any_match = ordered.iter().any(|v| matches(v));
        // Reordering is off while filtering: a filtered list is only part of the order.
        let orderable = !filtering && tracked.len() > 1;

        let mut list: Vec<AnyElement> = Vec::new();
        let tracked_rows: Vec<AnyElement> = tracked
            .iter()
            .enumerate()
            .filter(|(_, v)| matches(v))
            .map(|(i, v)| self.render_tool_pref_row(v, true, orderable.then_some(i), cx))
            .collect();
        let untracked_rows: Vec<AnyElement> =
            untracked.iter().filter(|v| matches(v)).map(|v| self.render_tool_pref_row(v, false, None, cx)).collect();
        // `renderSettingsListGroups`: flat while filtering or one side is empty.
        if filtering || tracked.is_empty() || untracked.is_empty() {
            list.extend(tracked_rows);
            list.extend(untracked_rows);
        } else {
            list.push(
                div()
                    .pt(px(2.))
                    .text_size(theme::ts(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::readable_muted())
                    .child(t_with("settings.tools.group.tracked", &[("count", &tracked.len().to_string())]))
                    .into_any_element(),
            );
            list.extend(tracked_rows);
            list.push(self.render_untracked_toggle(&untracked, cx));
            if self.settings_panel.untracked_expanded {
                list.extend(untracked_rows);
            }
        }
        if !any_match {
            list.push(note(t("settings.search.noMatches")).px(px(2.)).py(px(4.)).into_any_element());
        }

        let known = known_clients();
        let resettable = client_prefs::has_custom_order(&self.settings.client_display_order)
            || !client_prefs::normalize_selected(&self.settings.pinned_clients, &known).is_empty();
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(
                // `.settings-note-row` with `#resetClientDisplayOrderButton`
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_w_0()
                    .child(note(t("settings.tools.note")).flex_1().min_w_0())
                    .child(tool_header_action("reset-client-order", !resettable).when(resettable, |el| {
                        el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            // `resetClientDisplayOrder`
                            this.settings.client_display_order.clear();
                            this.settings.pinned_clients.clear();
                            this.save_settings();
                            cx.notify();
                        }))
                    })),
            )
            .child(
                // `.settings-list-search`
                div()
                    .mt(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .pl(px(8.))
                    .pr(px(9.))
                    .py(px(5.))
                    .border_1()
                    .border_color(theme::line())
                    .rounded(px(6.))
                    .bg(alpha(theme::sunken_rgb(), 0.48))
                    .child(
                        svg().path(ui_icon("actions", "search")).size(px(10.)).flex_none().text_color(theme::muted()),
                    )
                    .child(div().flex_1().min_w_0().text_size(theme::ts(11.)).text_color(theme::text()).children(
                        self.settings_panel.tool_search.as_ref().map(|input| {
                            gpui_kit::component::input::Input::new(input)
                                .appearance(false)
                                .bordered(false)
                                .text_size(theme::ts(11.))
                                .h(px(16.))
                                .px_0()
                                .py_0()
                        }),
                    )),
            )
            .child(div().id("client-display-list").mt(px(8.)).flex().flex_col().gap(px(6.)).children(list))
    }

    /// Every catalog client in the tracked-tools list's display order.
    fn client_display_ids(&self) -> Vec<String> {
        client_prefs::ordered_clients(
            &known_clients(),
            &self.settings.client_display_order,
            &self.settings.pinned_clients,
        )
    }

    /// `.settings-list-group-toggle` for the Not tracked group.
    fn render_untracked_toggle(&self, untracked: &[&'static Vendor], cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.settings_panel.untracked_expanded;
        div()
            .id("client-untracked-toggle")
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(28.))
            .mx(px(-2.))
            .px(px(2.))
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), theme::control_alpha())))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.settings_panel.untracked_expanded = !this.settings_panel.untracked_expanded;
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .text_size(theme::ts(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::readable_muted())
                    .child(t_with("settings.tools.group.untracked", &[("count", &untracked.len().to_string())])),
            )
            .child(
                // `.settings-list-group-icons`
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .pl(px(4.))
                    .when(expanded, |el| el.invisible())
                    .children(untracked.iter().take(5).map(|v| {
                        div()
                            .size(px(18.))
                            .flex_none()
                            .ml(px(-4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded_full()
                            .bg(rgb(theme::panel_rgb()))
                            .border_1()
                            .border_color(alpha(theme::line_rgb(), 0.16))
                            .child(list_icon(v, 10., theme::muted()))
                    })),
            )
            .child(div().flex_none().text_size(theme::ts(9.5)).text_color(theme::muted()).child(t(if expanded {
                "settings.list.group.collapse"
            } else {
                "settings.list.group.showAll"
            })))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .flex_none()
                    .text_color(theme::muted())
                    .when(expanded, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
            )
            .into_any_element()
    }

    /// `.tool-preference-row`: icon and name, then the eye / pin (tracked
    /// tools; shown on hover unless set), the status and the Track switch.
    /// Tracked rows drag to reorder (`index` is the row's place in the
    /// tracked group, `None` when it cannot move).
    fn render_tool_pref_row(
        &self,
        vendor: &'static Vendor,
        tracked: bool,
        index: Option<usize>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = vendor.id;
        let known = known_clients();
        let hidden = client_prefs::normalize_selected(&self.settings.hidden_clients, &known).iter().any(|h| h == id);
        let pinned = client_prefs::normalize_selected(&self.settings.pinned_clients, &known).iter().any(|p| p == id);
        let has_data = self.summary.all_time.clients.get(id).is_some_and(|t| t.tokens > 0);
        let ink = if tracked { theme::text() } else { theme::muted() };
        let group = SharedString::from(format!("tool-pref-{id}"));
        // `clientStatusTag`: a dot while collecting, words otherwise.
        let status: Option<AnyElement> = tracked.then(|| {
            if has_data {
                div().size(px(6.)).flex_none().rounded_full().bg(theme::success()).into_any_element()
            } else {
                div()
                    .flex_none()
                    .max_w(px(96.))
                    .truncate()
                    .ml(px(2.))
                    .text_size(theme::ts(9.5))
                    .text_color(theme::muted())
                    .child(t("settings.tools.status.waiting"))
                    .into_any_element()
            }
        });
        // `.tool-visibility-button` / `.tool-pin-button`: 22px with a 13px
        // glyph. Out of the way until the row is hovered unless set (hidden /
        // pinned), so the state reads at a glance; the slot always stays.
        let action = |action_id: String, icon: SharedString, set: bool, pin: bool| {
            let pinned_look = pin && set;
            div()
                .id(SharedString::from(action_id))
                .test_support()
                .size(px(22.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .border_1()
                .rounded(px(6.))
                .cursor_pointer()
                .map(|el| {
                    if pinned_look {
                        el.border_color(alpha(theme::accent_rgb(), 0.28)).bg(alpha(theme::accent_rgb(), 0.06))
                    } else {
                        el.border_color(transparent_black())
                    }
                })
                .when(!set, |el| el.opacity(0.).group_hover(group.clone(), |s| s.opacity(1.)))
                .map(|el| {
                    if pin {
                        el.hover(|s| {
                            s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                        })
                    } else if set {
                        el.hover(|s| s.border_color(theme::line_strong()))
                    } else {
                        el.hover(|s| {
                            s.border_color(alpha(theme::accent_rgb(), 0.28)).bg(alpha(theme::accent_rgb(), 0.06))
                        })
                    }
                })
                .child(svg().path(icon).size(px(13.)).text_color(if pinned_look {
                    theme::accent()
                } else {
                    theme::muted()
                }))
        };
        let actions = tracked.then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .child(
                    // Hidden reads as the muted eye-off; shown is an accent eye on hover.
                    action(
                        format!("tool-visibility-{id}"),
                        ui_icon("actions", if hidden { "eye-off" } else { "eye" }),
                        hidden,
                        false,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        // `onClientVisibilityToggle`
                        this.settings.hidden_clients =
                            client_prefs::toggle_hidden(&this.settings.hidden_clients, &known_clients(), id);
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(action(format!("tool-pin-{id}"), ui_icon("actions", "pin"), pinned, true).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        // `onClientPinnedToggle`: pins replace a custom order.
                        this.settings.pinned_clients =
                            client_prefs::toggle_pinned(&this.settings.pinned_clients, &known_clients(), id);
                        this.settings.client_display_order.clear();
                        this.save_settings();
                        cx.notify();
                    },
                )))
        });
        let row = div()
            .id(SharedString::from(format!("tool-pref-{id}")))
            .test_support()
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(4.))
            .mx(px(-2.))
            .px(px(2.))
            .py(px(1.))
            .rounded(px(6.))
            .border_1()
            .border_color(transparent_black())
            .min_w_0()
            .child(
                // `.tool-preference-main`: chevron slot, icon, name.
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .min_h(px(28.))
                    .child(div().w(px(12.)).flex_none())
                    .child(list_icon(vendor, 14., ink))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink)
                            .when(hidden && tracked, |el| el.opacity(0.58))
                            .child(vendor.label),
                    ),
            )
            .children(actions)
            .children(status)
            .child(div().ml(px(2.)).h(px(22.)).flex().items_center().child(
                switch(SharedString::from(format!("tool-track-{id}")), tracked, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_client_tracked(id, !tracked, cx)),
                ),
            ));
        match index {
            Some(index) => row
                .cursor_grab()
                .on_drag(DraggedClient { id, label: vendor.label }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedClient>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                .on_drop(cx.listener(move |this, dragged: &DraggedClient, _, cx| {
                    this.reorder_client(dragged.id, index, cx);
                }))
                .into_any_element(),
            None => row.into_any_element(),
        }
    }

    /// A tracked row dropped onto the row at `target` (its place in the
    /// tracked group): the drop becomes a pin reshuffle or an explicit order
    /// (`clientPreferenceRowDrag.mirrorOrder` + `clientDisplayOrderCommit`).
    fn reorder_client(&mut self, id: &str, target: usize, cx: &mut Context<Self>) {
        let full = self.client_display_ids();
        let tracked: Vec<String> =
            full.iter().filter(|c| self.settings.collect.clients.iter().any(|t| t == *c)).cloned().collect();
        let Some(from) = tracked.iter().position(|c| c == id) else { return };
        let target = target.min(tracked.len().saturating_sub(1));
        if from == target {
            return;
        }
        let mut moved = tracked;
        let item = moved.remove(from);
        moved.insert(target, item);
        let merged = client_prefs::merge_subset_order(&full, &moved);
        let (order, pinned) = client_prefs::order_commit(
            &merged,
            &known_clients(),
            &self.settings.client_display_order,
            &self.settings.pinned_clients,
            id,
        );
        self.settings.client_display_order = order;
        self.settings.pinned_clients = pinned;
        self.save_settings();
        cx.notify();
    }

    /// `onToolTrackingToggle`: the tracked list in display order.
    fn set_client_tracked(&mut self, id: &str, tracked: bool, cx: &mut Context<Self>) {
        let mut clients = self.settings.collect.clients.clone();
        clients.retain(|c| c != id);
        if tracked {
            clients.push(id.to_string());
        }
        // Keep catalog order so the saved CSV reads like upstream's.
        clients.sort_by_key(|c| catalog::display_index(c));
        self.settings.collect.clients = clients;
        self.save_settings();
        self.restart_collector(cx);
        self.restart_trends_history();
        cx.notify();
    }

    /// `.usage-collection-settings`
    fn render_usage_collection(&mut self, cx: &mut Context<Self>) -> Div {
        let cadence = match self.settings.collection_mode.as_str() {
            "interval" => self.settings.collection_interval_ms.to_string(),
            mode => mode.to_string(),
        };
        let cadence_reset: Option<(&'static str, OnAct)> = (self.settings.collection_mode != defaults::COLLECTION_MODE)
            .then_some((
                "reset-collection-mode",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.set_collection_cadence(defaults::COLLECTION_MODE, cx)
                }) as OnAct,
            ));
        let interval_desc = t("settings.collection.mode.intervalDesc");
        let cadence_options = vec![
            SelectOption::new("live", t("settings.collection.mode.live"))
                .described(t("settings.collection.mode.liveDesc")),
            SelectOption::new("smart", t("settings.collection.mode.smart"))
                .described(t("settings.collection.mode.smartDesc")),
            SelectOption::new("300000", t("settings.collection.interval.5m")).described(interval_desc.clone()),
            SelectOption::new("900000", t("settings.collection.interval.15m")).described(interval_desc.clone()),
            SelectOption::new("1800000", t("settings.collection.interval.30m")).described(interval_desc),
        ];
        let cadence_title = item_title(t("settings.collection.cadence"), cadence_reset, cx);
        let cadence_select = self.render_select(
            "collection-cadence",
            &cadence,
            cadence_options,
            |this, value, _, cx| this.set_collection_cadence(value, cx),
            cx,
        );

        let history = self.settings.history_enabled;
        let trends_switch =
            switch("trend-collection", history, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.settings.history_enabled = !this.settings.history_enabled;
                this.ensure_view_visible();
                this.save_settings();
                this.restart_trends_history();
                cx.notify();
            }));
        let interval_row = history.then(|| {
            let reset: Option<(&'static str, OnAct)> =
                (self.settings.history_interval_ms != defaults::HISTORY_INTERVAL_MS).then_some((
                    "reset-history-interval",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.set_history_interval(defaults::HISTORY_INTERVAL_MS, cx)
                    }) as OnAct,
                ));
            let title = item_title(t("settings.collection.trendInterval"), reset, cx);
            let options = HISTORY_INTERVAL_VALUES_MS
                .iter()
                .map(|ms| SelectOption::new(ms.to_string(), format!("{}m", ms / 60_000)))
                .collect();
            let select = self.render_select(
                "trend-interval",
                &self.settings.history_interval_ms.to_string(),
                options,
                |this, value, _, cx| {
                    this.set_history_interval(value.parse().unwrap_or(defaults::HISTORY_INTERVAL_MS), cx)
                },
                cx,
            );
            settings_item(title, select, false).min_h(px(34.)).py(px(3.))
        });

        let scanning = self.settings_panel.full_scan == FullScan::Running;
        let scan_status = match self.settings_panel.full_scan {
            FullScan::Failed => Some(t("settings.fullScan.failed")),
            FullScan::Unavailable => Some(t("settings.fullScan.unavailable")),
            _ => None,
        };
        let scan_button = div()
            .id("full-usage-scan")
            .test_support()
            .flex_none()
            .min_h(px(27.))
            .px(px(10.))
            .flex()
            .items_center()
            .border_1()
            .border_color(theme::line())
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .map(|el| {
                if scanning {
                    el.opacity(0.5)
                } else {
                    el.cursor_pointer()
                        .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_full_scan(cx)))
                }
            })
            .child(t(if scanning { "settings.fullScan.running" } else { "settings.fullScan.start" }));

        page_card()
            .child(group_header(t("settings.collection.usageCollection")))
            .child(settings_item(cadence_title, cadence_select, false).mt(px(4.)).min_h(px(34.)).py(px(3.)))
            .child(
                settings_item(t("settings.collection.collectTrends"), trends_switch, false).min_h(px(34.)).py(px(3.)),
            )
            .children(interval_row)
            .child(
                settings_item(t("settings.fullScan.title"), scan_button, false)
                    .mt(px(8.))
                    .min_h(px(34.))
                    .py(px(3.))
                    .child(item_desc(t("settings.fullScan.desc")))
                    .children(scan_status.map(item_desc)),
            )
    }

    /// `collectionCadenceInput` change (`live`, `smart` or an interval).
    fn set_collection_cadence(&mut self, value: &str, cx: &mut Context<Self>) {
        match value {
            "live" | "smart" => self.settings.collection_mode = value.into(),
            ms => {
                if let Ok(ms) = ms.parse::<u64>()
                    && crate::settings::COLLECTION_INTERVALS_MS.contains(&ms)
                {
                    self.settings.collection_mode = "interval".into();
                    self.settings.collection_interval_ms = ms;
                }
            }
        }
        self.save_settings();
        self.restart_collector(cx);
        cx.notify();
    }

    fn set_history_interval(&mut self, ms: u64, cx: &mut Context<Self>) {
        self.settings.history_interval_ms = tm_collector::graph::normalize_history_interval_ms(Some(ms));
        self.save_settings();
        self.restart_trends_history();
        cx.notify();
    }

    /// `#fullUsageScanButton`: collect now and refetch history.
    fn start_full_scan(&mut self, cx: &mut Context<Self>) {
        if self.tokscale.is_none() {
            self.settings_panel.full_scan = FullScan::Unavailable;
        } else {
            self.settings_panel.full_scan = FullScan::Running;
            self.restart_collector(cx);
            self.restart_trends_history();
        }
        cx.notify();
    }
}

/// `.settings-list-icon`: the brand mark in one colour, else the initial.
fn list_icon(vendor: &Vendor, size: f32, color: Rgba) -> AnyElement {
    if vendor.icon.is_empty() {
        return div()
            .size(px(size))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.24))
            .text_size(px(8.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::muted())
            .child(vendor.label.chars().next().unwrap_or('?').to_uppercase().to_string())
            .into_any_element();
    }
    svg().path(brand_icon(vendor.icon)).size(px(size)).flex_none().text_color(color).into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn list_filter_matches_substrings() {
        assert!(list_text_matches("Claude claude", "  CLAU "));
        assert!(list_text_matches("Hermes Agent hermes", ""));
        assert!(!list_text_matches("Codex codex", "claude"));
    }
}
