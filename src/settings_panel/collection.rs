//! Collection section (`#toolsSettingsDetails`): the tracked tools list with
//! its search filter (`settingsListFilter.js`) and the Usage collection card.
//!
//! Each tracked tool has the eye (`hiddenClients`) and pin (`pinnedClients`)
//! buttons and drags to reorder (`clientDisplayOrder`), which the Tools view
//! applies (`tm_core::client_prefs`).
//!
//! Every row opens the health drill-down (`health`: source probes and custom
//! scan paths, collection state with Qoder's per-edition controls and Codex
//! Dots, usage, notes, re-scan / repair / reveal). Qoder and Qoder CN share
//! one row (`qoderDisplay`). The status pill follows `clientStatusTag`
//! (attention overrides it; untracked rows say Has data / Detected). The
//! Data retention card toggles and clears the session archive; the WSL card
//! and its panel exist on Windows only; the Models & pricing card is
//! `models`; the export card is `crate::export::card`.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::graph::HISTORY_INTERVAL_VALUES_MS;
use tm_core::catalog::{self, Vendor};
use tm_core::client_prefs;

pub(super) mod health;
mod models;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, Weak};

use tm_collector::hooks::WslHook;
use tm_collector::runtime::CollectorHook;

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

/// The Collection section's per-visit state.
#[derive(Default)]
pub struct CollectionPanelState {
    /// `state.clientRescans`
    rescans: BTreeMap<String, health::Rescan>,
    rescan_seq: u64,
    /// `state.clientSources`: per client, the probe for one snapshot.
    sources: BTreeMap<String, health::SourceCache>,
    /// Probes in flight (client → key).
    sources_pending: BTreeMap<String, String>,
    /// `state.untrackedWithData` and the key it was probed for.
    untracked_detected: Vec<String>,
    untracked_key: String,
    /// `antigravityAcpDisclosureOpen`
    acp_open: bool,
    /// `probeWslState` (Windows): `ok`, `not-running`, `not-installed`.
    wsl_probe: Option<&'static str>,
    /// Model aliases and custom pricing (`models`).
    models: models::ModelsState,
}

/// The running collector's WSL hook, for the WSL panel's detected /
/// with-data lists (`wslStatus`).
static WSL_HOOK: Mutex<Option<Weak<WslHook>>> = Mutex::new(None);

/// Remember the WSL hook the collector runs with.
pub(crate) fn register_wsl_hook(hook: Arc<WslHook>) -> Arc<dyn CollectorHook> {
    *WSL_HOOK.lock().unwrap_or_else(|e| e.into_inner()) = Some(Arc::downgrade(&hook));
    hook
}

fn wsl_observation() -> Option<tm_collector::client_health::WslObservation> {
    let hook = WSL_HOOK.lock().unwrap_or_else(|e| e.into_inner()).as_ref()?.upgrade()?;
    hook.wsl_observation()
}

/// The settings list's row ids: Qoder CN folds onto the Qoder row.
fn row_ids(order: &[String]) -> Vec<String> {
    client_prefs::qoder_display_preference(&order.join(","), false)
        .split(',')
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

/// `qoderDisplay.orderCommit`: the drop decided on grouped rows, persisted
/// with both real ids.
fn qoder_order_commit(order: &[String], order_value: &str, pinned_value: &str, id: &str) -> (String, String) {
    let known = known_clients();
    let group_known: Vec<&str> = known.iter().copied().filter(|c| *c != "qodercn").collect();
    let fold = |v: &str| client_prefs::qoder_display_preference(v, false);
    let grouped: Vec<String> = fold(&order.join(",")).split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    let id = if id == "qodercn" { "qoder" } else { id };
    let (next_order, next_pinned) =
        client_prefs::order_commit(&grouped, &group_known, &fold(order_value), &fold(pinned_value), id);
    if next_pinned.is_empty() {
        let expanded: Vec<String> = next_order.split(',').filter(|s| !s.is_empty()).map(String::from).collect();
        return (client_prefs::qoder_expand_order(&expanded).join(","), String::new());
    }
    // A pin reshuffle: restore the original pin members of each group.
    let pinned = client_prefs::normalize_selected(pinned_value, &known);
    let members: Vec<String> = next_pinned
        .split(',')
        .flat_map(|group| {
            pinned.iter().filter(move |p| (if p.as_str() == "qodercn" { "qoder" } else { p.as_str() }) == group)
        })
        .cloned()
        .collect();
    (order_value.to_string(), members.join(","))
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
    /// Called when the settings panel opens.
    pub(crate) fn open_collection_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_panel.collection.untracked_key.clear();
        self.probe_wsl(cx);
        self.open_models_settings(window, cx);
    }

    pub(crate) fn render_collection_section(&mut self, cx: &mut Context<Self>) -> Div {
        self.settle_rescans(cx);
        self.ensure_untracked_probe(cx);
        if let Some(open) = self.settings_panel.health_open {
            self.ensure_client_sources(open, false, cx);
        }
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .pt(px(2.))
            .child(self.render_tool_preferences(cx))
            .child(self.render_usage_collection(cx).mt(px(10.)))
            .children(cfg!(windows).then(|| self.render_wsl_card(cx).mt(px(10.))))
            .child(self.render_data_retention(cx).mt(px(10.)))
            // M8d: `.settings-export-block`.
            .child(self.render_data_export(cx).mt(px(10.)))
            .child(self.render_models_card(cx).mt(px(10.)))
    }

    /// `#wslScanRow` (Windows only): `wslScanEnabled`.
    fn render_wsl_card(&mut self, cx: &mut Context<Self>) -> Div {
        let on = self.settings.wsl_scan_enabled;
        let toggle = switch("wsl-scan", on, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.settings.wsl_scan_enabled = !this.settings.wsl_scan_enabled;
            this.save_settings();
            this.restart_collector(cx);
            this.probe_wsl(cx);
            cx.notify();
        }));
        let panel = self.render_wsl_panel(cx);
        page_card()
            .child(group_header("WSL"))
            .child(
                settings_item(t("settings.collection.wslScan"), toggle, false)
                    .mt(px(4.))
                    .min_h(px(34.))
                    .py(px(3.))
                    .child(item_desc(t("settings.collection.wslScanDesc"))),
            )
            .children(panel)
    }

    /// `.session-archive-settings`: `sessionUsageArchiveEnabled`, the
    /// retained count and Clear retained data.
    fn render_data_retention(&mut self, cx: &mut Context<Self>) -> Div {
        let on = self.settings.session_archive_enabled;
        let toggle = switch("session-usage-archive", on, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.settings.session_archive_enabled = !this.settings.session_archive_enabled;
            this.save_settings();
            this.restart_collector(cx);
            cx.notify();
        }));
        // `archivedSessionCount`: distinct archived sessions across periods.
        let mut archived = std::collections::BTreeSet::new();
        for period in [&self.summary.today, &self.summary.month, &self.summary.all_time] {
            for (key, session) in &period.sessions {
                if session.archived {
                    archived.insert(key.clone());
                }
            }
        }
        let count = archived.len().to_string();
        let status = if self.settings_panel.archive_clear_failed {
            t("settings.collection.sessionArchiveFailed")
        } else if !on {
            t("settings.collection.sessionArchivePaused")
        } else if archived.is_empty() {
            t("settings.collection.sessionArchiveEmpty")
        } else {
            t_with("settings.collection.sessionArchiveActiveCount", &[("count", &count)])
        };
        let clearing = self.settings_panel.archive_clearing;
        // `.session-archive-clear`: muted until hovered, then red.
        let red = rgba(0xf4778800);
        let clear = div()
            .id("clear-session-usage-archive")
            .test_support()
            .flex_none()
            .min_h(px(26.))
            .px(px(7.))
            .flex()
            .items_center()
            .border_1()
            .border_color(transparent_black())
            .rounded(px(6.))
            .text_size(theme::ts(10.))
            .text_color(theme::muted())
            .map(|el| {
                if clearing {
                    el.opacity(0.38)
                } else {
                    el.cursor_pointer()
                        .hover(|s| {
                            s.border_color(Rgba { a: 0.28, ..red }).bg(Rgba { a: 0.06, ..red }).text_color(theme::red())
                        })
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.confirm_clear_archive(window, cx)),
                        )
                }
            })
            .child(t("settings.collection.sessionArchiveClear"));
        page_card()
            .child(group_header(t("settings.collection.dataRetention")))
            .child(
                settings_item(t("settings.collection.sessionArchiveToggle"), toggle, false)
                    .mt(px(4.))
                    .min_h(px(34.))
                    .py(px(3.))
                    .child(item_desc(t("settings.collection.sessionArchiveDesc"))),
            )
            .child(
                // `.session-archive-footer`
                div()
                    .mt(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(note(status).flex_1().min_w_0())
                    .child(clear),
            )
    }

    /// `clearSessionUsageArchiveButton`: confirm, delete the archive off the
    /// UI thread, then rescan so the published periods drop retained rows.
    fn confirm_clear_archive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answer = window.prompt(
            PromptLevel::Warning,
            &t("settings.collection.sessionArchiveConfirm"),
            None,
            &[
                PromptButton::Other(t("settings.collection.sessionArchiveClear")),
                PromptButton::Cancel(t("settings.common.cancel")),
            ],
            cx,
        );
        let hook = self.archive_hook.clone();
        let path = crate::settings::shared_data_dir().map(|d| tm_collector::archive::archive_path(&d));
        cx.spawn(async move |this, cx| {
            if answer.await.ok() != Some(0) {
                return;
            }
            let _ = this.update(cx, |this, cx| {
                this.settings_panel.archive_clearing = true;
                cx.notify();
            });
            let result = cx
                .background_executor()
                .spawn(async move {
                    match (hook, path) {
                        (Some(hook), _) => hook.clear().map(|_| ()),
                        (None, Some(path)) => tm_collector::archive::SessionUsageArchive::open(&path)
                            .and_then(|store| store.clear())
                            .map(|_| ()),
                        (None, None) => Ok(()),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.settings_panel.archive_clearing = false;
                this.settings_panel.archive_clear_failed = result.is_err();
                if let Some(collector) = &this.collector {
                    collector.refresh(true);
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `.settings-tools-subgroup`
    fn render_tool_preferences(&mut self, cx: &mut Context<Self>) -> Div {
        let query = self.settings_panel.tool_query.clone();
        let filtering = !query.trim().is_empty();
        let tracked_ids = self.settings.collect.clients.clone();
        // `clientRowTracked`: Qoder's row counts when either edition is.
        let is_tracked = |id: &str| {
            if id == "qoder" {
                let (all, mixed) = client_prefs::qoder_tracking_state(&tracked_ids);
                all || mixed
            } else {
                tracked_ids.iter().any(|c| c == id)
            }
        };
        let qoder_text = format!("Qoder Qoder CN qodercn {}", t("settings.tools.qoder.global"));
        let matches = |v: &Vendor| {
            let text = if v.id == "qoder" { qoder_text.clone() } else { format!("{} {}", v.label, v.id) };
            list_text_matches(&text, &query)
        };
        // `toolPreferenceRows`: every tool in display order (custom order, or
        // pinned first then catalog order), split into tracked and not.
        let ordered: Vec<&'static Vendor> =
            row_ids(&self.client_display_ids()).iter().filter_map(|id| catalog::client(id)).collect();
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
        let qoder = id == "qoder";
        let members = health::panel_ids(id);
        // Every row has the disclosure: tracked tools read the health
        // snapshot, the others an on-demand source view.
        let health_open = self.settings_panel.health_open == Some(id);
        let known = known_clients();
        let hidden_set = client_prefs::normalize_selected(&self.settings.hidden_clients, &known);
        let pinned_set = client_prefs::normalize_selected(&self.settings.pinned_clients, &known);
        let hidden = members.iter().all(|m| hidden_set.iter().any(|h| h == m));
        let pinned = members.iter().any(|m| pinned_set.iter().any(|p| p == m));
        let (qoder_all, qoder_mixed) = client_prefs::qoder_tracking_state(&self.settings.collect.clients);
        let ink = if tracked { theme::text() } else { theme::muted() };
        let group = SharedString::from(format!("tool-pref-{id}"));
        let status = self.client_status_tag(id, tracked, qoder_mixed).map(|(key, tone)| {
            // A healthy client is a dot; every other state keeps its words.
            if tone == health::Tone::Ok && key != "settings.tools.qoder.partial" {
                div().size(px(6.)).flex_none().rounded_full().bg(theme::success()).into_any_element()
            } else {
                div()
                    .flex_none()
                    .max_w(px(if tracked { 96. } else { 132. }))
                    .truncate()
                    .ml(px(2.))
                    .text_size(theme::ts(9.5))
                    .text_color(tone.color())
                    .when(tone == health::Tone::Muted, |el| el.opacity(0.72))
                    .child(t(key))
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
                        // `onClientVisibilityToggle` / `onQoderPreferenceToggle`
                        this.settings.hidden_clients = if qoder {
                            toggle_group(&this.settings.hidden_clients, true)
                        } else {
                            client_prefs::toggle_hidden(&this.settings.hidden_clients, &known_clients(), id)
                        };
                        this.save_settings();
                        cx.notify();
                    })),
                )
                .child(action(format!("tool-pin-{id}"), ui_icon("actions", "pin"), pinned, true).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        // `onClientPinnedToggle`: pins replace a custom order.
                        this.settings.pinned_clients = if qoder {
                            toggle_group(&this.settings.pinned_clients, false)
                        } else {
                            client_prefs::toggle_pinned(&this.settings.pinned_clients, &known_clients(), id)
                        };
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
                    .id(SharedString::from(format!("tool-health-{id}")))
                    .test_support()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let open = this.settings_panel.health_open == Some(id);
                        this.settings_panel.health_open = if open { None } else { Some(id) };
                        if !open {
                            // `setClientHealthExpanded(id, { refreshPlaceholder })`
                            let force =
                                id == "antigravity" || health::health_entry(this.client_health.as_ref(), id).is_none();
                            this.ensure_client_sources(id, force, cx);
                        }
                        cx.notify();
                    }))
                    .child(div().w(px(12.)).flex_none().map(|el| {
                        // `.tool-health-disclosure`
                        el.child(
                            svg()
                                .path(ui_icon("actions", "chevron-down"))
                                .size(px(10.))
                                .text_color(theme::muted())
                                .when(!health_open, |s| {
                                    s.with_transformation(Transformation::rotate(percentage(0.75)))
                                }),
                        )
                    }))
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
            .child(
                div().ml(px(2.)).h(px(22.)).flex().items_center().child(
                    // Qoder: on when both editions are tracked (mixed reads half on).
                    switch(
                        SharedString::from(format!("tool-track-{id}")),
                        if qoder { qoder_all } else { tracked },
                        false,
                    )
                    .when(qoder && qoder_mixed, |el| el.opacity(0.7))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if qoder {
                            // `onQoderTrackingToggle`
                            let (all, _) = client_prefs::qoder_tracking_state(&this.settings.collect.clients);
                            let mut clients = client_prefs::qoder_set_tracked(&this.settings.collect.clients, !all);
                            clients.sort_by_key(|c| catalog::display_index(c));
                            this.settings.collect.clients = clients;
                            this.save_settings();
                            this.restart_collector(cx);
                            cx.notify();
                        } else {
                            this.set_client_tracked(id, !tracked, cx)
                        }
                    })),
                ),
            );
        let row = match index {
            Some(index) => row
                .cursor_grab()
                .on_drag(DraggedClient { id, label: vendor.label }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedClient>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                .on_drop(cx.listener(move |this, dragged: &DraggedClient, _, cx| {
                    this.reorder_client(dragged.id, index, cx);
                }))
                .into_any_element(),
            None => row.into_any_element(),
        };
        if !health_open {
            return row;
        }
        div().flex().flex_col().min_w_0().child(row).child(self.render_health_panel(id, cx)).into_any_element()
    }

    /// The row's status: `attention` first, Qoder's partial / all, then
    /// `clientStatusTag`; untracked rows say Has data / Detected.
    fn client_status_tag(&self, id: &str, tracked: bool, qoder_mixed: bool) -> Option<(&'static str, health::Tone)> {
        use health::Tone;
        let members = health::panel_ids(id);
        if !tracked {
            let usage = |m: &str| {
                [&self.summary.today, &self.summary.month, &self.summary.all_time]
                    .iter()
                    .any(|p| p.clients.get(m).is_some_and(|t| t.tokens > 0 || t.cost_usd > 0.0))
            };
            if members.iter().any(|m| usage(m)) {
                return Some(("settings.tools.status.hasData", Tone::Neutral));
            }
            let detected = &self.settings_panel.collection.untracked_detected;
            if members.iter().any(|m| detected.iter().any(|d| d == m)) {
                return Some(("settings.tools.status.detected", Tone::Muted));
            }
            return None;
        }
        let health = self.client_health.as_ref();
        let attention = members.iter().any(|m| {
            self.settings.collect.clients.iter().any(|c| c == m)
                && health::health_entry(health, m).and_then(|e| e.get("overall")).and_then(|o| o.as_str())
                    == Some("attention")
        });
        if attention {
            return Some(("settings.tools.status.attention", Tone::Warn));
        }
        if id == "qoder" {
            return Some((
                if qoder_mixed { "settings.tools.qoder.partial" } else { "settings.tools.qoder.all" },
                Tone::Ok,
            ));
        }
        match self.client_status.get(id).copied().unwrap_or("waiting") {
            "active" => Some(("settings.tools.status.active", Tone::Ok)),
            // Antigravity's cache appears only once the app has been opened.
            "missing" if id == "antigravity" => Some(("settings.tools.status.openApp", Tone::Setup)),
            "missing" => Some(("settings.tools.status.missing", Tone::Muted)),
            "waiting" => Some(("settings.tools.status.waiting", Tone::Neutral)),
            _ => None,
        }
    }

    /// `addCustomScanPath`: pick a folder, append it, track the tool.
    fn add_custom_scan_path(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(t("settings.tools.health.addCustomSource")),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let dir = dir.to_string_lossy().into_owned();
            let _ = this.update(cx, |this, cx| {
                this.mutate_custom_scan_paths(
                    id,
                    |current| (!current.contains(&dir)).then(|| [current.to_vec(), vec![dir.clone()]].concat()),
                    true,
                    cx,
                );
            });
        })
        .detach();
    }

    fn remove_custom_scan_path(&mut self, id: &'static str, dir: &str, cx: &mut Context<Self>) {
        self.mutate_custom_scan_paths(
            id,
            |current| {
                let remaining: Vec<String> = current.iter().filter(|d| *d != dir).cloned().collect();
                (remaining.len() != current.len()).then_some(remaining)
            },
            false,
            cx,
        );
    }

    /// `mutateCustomScanPaths`: validate against the limits, save, restart.
    fn mutate_custom_scan_paths(
        &mut self,
        id: &'static str,
        mutation: impl FnOnce(&[String]) -> Option<Vec<String>>,
        enable_client: bool,
        cx: &mut Context<Self>,
    ) {
        use serde_json::Value;
        let current: Vec<String> = self
            .settings
            .custom_scan_paths
            .get(id)
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect())
            .unwrap_or_default();
        let Some(next) = mutation(&current) else { return };
        let mut value = self.settings.custom_scan_paths.as_object().cloned().unwrap_or_default();
        if next.is_empty() {
            value.remove(id);
        } else {
            value.insert(id.to_string(), Value::Array(next.into_iter().map(Value::String).collect()));
        }
        let value = Value::Object(value);
        match tm_collector::scan_paths::custom_scan_path_limit_error(&value) {
            "" => {}
            limit => {
                let key = if limit == tm_collector::scan_paths::LIMIT_ERROR_PER_CLIENT {
                    "settings.tools.health.customSourcePerClientLimit"
                } else {
                    "settings.tools.health.customSourceGlobalLimit"
                };
                self.settings_panel.custom_path_errors.insert(id.to_string(), key);
                cx.notify();
                return;
            }
        }
        let normalized = tm_collector::scan_paths::normalized_value(&value);
        if normalized.get(id) != value.get(id) && value.get(id).is_some() {
            // A path the normaliser rejects (relative, contains a comma, …).
            self.settings_panel.custom_path_errors.insert(id.to_string(), "settings.tools.health.customSourceError");
            cx.notify();
            return;
        }
        self.settings_panel.custom_path_errors.remove(id);
        self.settings.custom_scan_paths = normalized;
        if enable_client && !self.settings.collect.clients.iter().any(|c| c == id) {
            self.set_client_tracked(id, true, cx);
            return;
        }
        self.save_settings();
        self.restart_collector(cx);
        cx.notify();
    }

    /// A tracked row dropped onto the row at `target` (its place in the
    /// tracked group): the drop becomes a pin reshuffle or an explicit order
    /// (`clientPreferenceRowDrag.mirrorOrder` + `clientDisplayOrderCommit`).
    fn reorder_client(&mut self, id: &str, target: usize, cx: &mut Context<Self>) {
        let full = row_ids(&self.client_display_ids());
        let clients = &self.settings.collect.clients;
        let tracked: Vec<String> = full
            .iter()
            .filter(|c| {
                if c.as_str() == "qoder" {
                    client_prefs::QODER_IDS.iter().any(|q| clients.iter().any(|t| t == q))
                } else {
                    clients.iter().any(|t| t == *c)
                }
            })
            .cloned()
            .collect();
        let Some(from) = tracked.iter().position(|c| c == id) else { return };
        let target = target.min(tracked.len().saturating_sub(1));
        if from == target {
            return;
        }
        let mut moved = tracked;
        let item = moved.remove(from);
        moved.insert(target, item);
        let merged = client_prefs::merge_subset_order(&full, &moved);
        let (order, pinned) =
            qoder_order_commit(&merged, &self.settings.client_display_order, &self.settings.pinned_clients, id);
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
                if !this.settings.history_enabled {
                    this.trends.history = None;
                    this.usage_revision += 1;
                }
                this.save_settings();
                this.restart_collector(cx);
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
                // A:11584–11586: `settings.collection.trendIntervalMinutes` per option.
                .map(|ms| {
                    let n = (ms / 60_000).to_string();
                    SelectOption::new(ms.to_string(), t_with("settings.collection.trendIntervalMinutes", &[("n", &n)]))
                })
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
                settings_item(
                    t("settings.collection.collectTrends"),
                    self.trend_switch_anchor(trends_switch, cx),
                    false,
                )
                .min_h(px(34.))
                .py(px(3.)),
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
        self.restart_collector(cx);
        cx.notify();
    }

    /// `#fullUsageScanButton`: a full scan of every window with forced
    /// self-syncs and a History reconciliation, on the running collector.
    fn start_full_scan(&mut self, cx: &mut Context<Self>) {
        match &self.collector {
            None => self.settings_panel.full_scan = FullScan::Unavailable,
            Some(collector) => {
                self.settings_panel.full_scan = FullScan::Running;
                collector.refresh(true);
            }
        }
        cx.notify();
    }
}

/// `onQoderPreferenceToggle`: both editions hidden / pinned together
/// (`hidden`: remove when both are set; pins: remove when either is).
fn toggle_group(value: &str, hidden: bool) -> String {
    let known = known_clients();
    let mut set = client_prefs::normalize_selected(value, &known);
    let has = |s: &Vec<String>, id: &str| s.iter().any(|x| x == id);
    let remove = if hidden {
        client_prefs::QODER_IDS.iter().all(|id| has(&set, id))
    } else {
        client_prefs::QODER_IDS.iter().any(|id| has(&set, id))
    };
    for id in client_prefs::QODER_IDS {
        set.retain(|x| x != id);
        if !remove {
            set.push(id.to_string());
        }
    }
    set.join(",")
}

/// `.settings-list-icon`: the brand mark in one colour, else the initial.
pub(super) fn list_icon(vendor: &Vendor, size: f32, color: Rgba) -> AnyElement {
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

/// `SETTINGS_SCROLL_ANCHOR_MS`
const SCROLL_ANCHOR_MS: u64 = 360;

impl TokenMonitor {
    /// `openTrendCollectionSettings()`: open Settings with the Tools
    /// (Collection) section expanded, pin the trend-collection switch 14px
    /// below the panel top while the layout settles (`anchorSettingsScroll`)
    /// and focus it (its `:focus-visible` ring).
    pub(crate) fn open_trend_collection_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_open {
            self.view_menu_open = false;
            self.settings_open = true;
            self.open_settings_panel(window, cx);
        }
        self.settings_panel.expanded = Some(super::Section::Collection);
        self.settings_panel.trend_anchor =
            Some(std::time::Instant::now() + std::time::Duration::from_millis(SCROLL_ANCHOR_MS));
        let focus = self.settings_panel.trend_focus.get_or_insert_with(|| cx.focus_handle()).clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The trend-collection switch wrapped with its focus ring and the
    /// scroll anchor.
    fn trend_switch_anchor(&mut self, switch: impl IntoElement, cx: &mut Context<Self>) -> Stateful<Div> {
        let focus = self.settings_panel.trend_focus.get_or_insert_with(|| cx.focus_handle()).clone();
        let scroll = self.settings_panel.scroll.clone();
        let deadline = self.settings_panel.trend_anchor;
        div()
            .on_children_prepainted(move |bounds, window, _| {
                let Some(deadline) = deadline else { return };
                let Some(anchor) = bounds.first() else { return };
                let panel = scroll.bounds();
                let drift = anchor.top() - panel.top() - px(14.);
                if f32::from(drift).abs() > 0.5 {
                    let offset = scroll.offset();
                    // `panel.scrollTop += drift`, kept inside the content.
                    let max = scroll.max_offset().y;
                    scroll.set_offset(point(offset.x, (offset.y - drift).max(-max).min(px(0.))));
                }
                if !crate::theme::reduce_motion() && std::time::Instant::now() < deadline {
                    window.request_animation_frame();
                } else if f32::from(drift).abs() > 0.5 {
                    // One more frame so the last correction lands.
                    window.request_animation_frame();
                }
            })
            .id("trend-collection-anchor")
            .track_focus(&focus)
            // `outline: 1px solid rgba(115, 189, 245, 0.72); outline-offset: 2px`
            .m(px(-3.))
            .p(px(2.))
            .border_1()
            .rounded_full()
            .border_color(gpui_kit::transparent_black())
            .focus(|s| s.border_color(gpui_kit::rgba(0x73bdf5b8)))
            .child(switch)
    }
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

    #[::core::prelude::v1::test]
    fn qoder_rows_fold_and_group_preferences() {
        assert_eq!(row_ids(&["codex".into(), "qodercn".into(), "qoder".into()]), ["codex", "qoder"]);
        assert_eq!(toggle_group("codex", true), "codex,qoder,qodercn");
        assert_eq!(toggle_group("codex,qoder,qodercn", true), "codex");
        assert_eq!(toggle_group("qodercn", false), "");
        // An explicit order keeps both real ids together.
        let order: Vec<String> = ["qoder", "claude"].iter().map(|s| s.to_string()).collect();
        let (o, p) = qoder_order_commit(&order, "", "", "qoder");
        assert!(o.starts_with("qoder,qodercn,claude"), "{o}");
        assert!(p.is_empty());
    }
}
