//! Collection section (`#toolsSettingsDetails`): the tracked tools list with
//! its search filter (`settingsListFilter.js`) and the Usage collection card.
//!
//! Not ported here: per-tool eye / pin / drag order (the Tools view does not
//! apply `hiddenClients`, `pinnedClients` or `clientDisplayOrder` yet), the
//! health drill-down, WSL, data retention, export and model pricing.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::graph::HISTORY_INTERVAL_VALUES_MS;
use tm_core::catalog::{self, Vendor};

use super::FullScan;
use super::controls::{
    OnAct, SelectOption, group_header, item_desc, item_title, note, page_card, settings_item, switch,
};
use crate::app::TokenMonitor;
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::settings::defaults;
use crate::theme::{self, alpha};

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
        // Tracked tools in the saved order, then the rest in catalog order.
        let mut tracked: Vec<&'static Vendor> = tracked_ids.iter().filter_map(|id| catalog::client(id)).collect();
        tracked.dedup_by_key(|v| v.id);
        let untracked: Vec<&'static Vendor> = catalog::CLIENTS.iter().filter(|v| !is_tracked(v.id)).collect();
        let any_match = tracked.iter().chain(untracked.iter()).any(|v| matches(v));

        let mut list: Vec<AnyElement> = Vec::new();
        let tracked_rows: Vec<AnyElement> =
            tracked.iter().filter(|v| matches(v)).map(|v| self.render_tool_pref_row(v, true, cx)).collect();
        let untracked_rows: Vec<AnyElement> =
            untracked.iter().filter(|v| matches(v)).map(|v| self.render_tool_pref_row(v, false, cx)).collect();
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

        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(note(t("settings.tools.note")))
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

    /// `.tool-preference-row`
    fn render_tool_pref_row(&self, vendor: &'static Vendor, tracked: bool, cx: &mut Context<Self>) -> AnyElement {
        let id = vendor.id;
        let has_data = self.summary.all_time.clients.get(id).is_some_and(|t| t.tokens > 0);
        let ink = if tracked { theme::text() } else { theme::muted() };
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
        div()
            .id(SharedString::from(format!("tool-pref-{id}")))
            .flex()
            .items_center()
            .gap(px(4.))
            .mx(px(-2.))
            .px(px(2.))
            .py(px(1.))
            .rounded(px(6.))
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
                            .child(vendor.label),
                    ),
            )
            .children(status)
            .child(div().ml(px(2.)).h(px(22.)).flex().items_center().child(
                switch(SharedString::from(format!("tool-track-{id}")), tracked, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_client_tracked(id, !tracked, cx)),
                ),
            ))
            .into_any_element()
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
