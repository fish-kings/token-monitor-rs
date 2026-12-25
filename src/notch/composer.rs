//! Settings → Notch → Limits composer (`#notchItemsComposer`, upstream
//! `renderer/edgeDock/composer.js` with `itemsKey === 'notchItems'`): a
//! horizontal rail of the limit providers the panel shows (drag to reorder,
//! click to select, + to add), the refresh action, and the selected item's
//! options (Codex account to show, accounts to include).

use std::cell::RefCell;

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};

use crate::app::TokenMonitor;
use crate::edge_dock::settings::item_id;
use crate::i18n::t;
use crate::settings_panel::controls::{SelectOption, inline_options, settings_item};
use crate::theme::{self, alpha};

/// The refresh action's rail id (`refreshItem`).
const REFRESH_ID: &str = "action:refresh";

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

#[derive(Clone)]
struct DraggedLimit {
    id: String,
    label: SharedString,
}

impl Render for DraggedLimit {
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

fn provider_of(item: &Value) -> &str {
    item.get("provider").and_then(Value::as_str).unwrap_or("")
}

/// `markFor(item)`: the provider's limits mark.
fn mark(provider: &str, size: f32) -> AnyElement {
    let icon = crate::views::limits::provider_icon(provider);
    if icon != "token-monitor" {
        svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(theme::text())
            .into_any_element()
    } else {
        div()
            .size(px(size * 0.6))
            .flex_none()
            .rounded_full()
            .bg(crate::views::limits::provider_color(provider))
            .into_any_element()
    }
}

/// A limit item as the menu adds it (`{ type: 'limit', provider, … }`).
fn limit_item(provider: &str) -> Value {
    json!({ "type": "limit", "provider": provider, "hiddenAccounts": [], "showUsage": true, "windowKey": "" })
}

impl TokenMonitor {
    /// `storedItems()`: the saved limit items, `None` while automatic.
    fn notch_stored_items(&self) -> Option<Vec<Value>> {
        self.settings.notch.items.as_ref().map(|items| {
            items.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("limit")).cloned().collect()
        })
    }

    /// `effectiveItems()`: the stored list, or the automatic default
    /// materialized from the connected providers.
    fn notch_effective_items(&self) -> Vec<Value> {
        self.notch_stored_items().unwrap_or_else(|| {
            let limits =
                Some(self.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&self.limits.summary);
            crate::edge_dock::cells::connected_providers(limits, self.settings.limit_providers.as_deref())
                .into_iter()
                .map(|p| {
                    json!({ "type": "limit", "provider": p, "hiddenAccounts": [], "showSessions": false,
                        "windowKey": "", "accountMode": if p == "codex" { "active" } else { "lowest" } })
                })
                .collect()
        })
    }

    fn notch_persist_items(&mut self, items: Vec<Value>, cx: &mut Context<Self>) {
        self.settings.notch.items = Some(items);
        self.save_settings();
        cx.notify();
    }

    fn notch_update_item(
        &mut self,
        id: &str,
        change: impl Fn(&mut serde_json::Map<String, Value>),
        cx: &mut Context<Self>,
    ) {
        let items = self
            .notch_effective_items()
            .into_iter()
            .map(|mut item| {
                if item_id(&item) == id
                    && let Some(map) = item.as_object_mut()
                {
                    change(map);
                }
                item
            })
            .collect();
        self.notch_persist_items(items, cx);
    }

    /// `accountsFor(provider)`: distinct accounts with a key.
    fn notch_accounts(&self, provider: &str) -> Vec<tm_core::limits::model::LimitProvider> {
        let limits = Some(self.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&self.limits.summary);
        let mut seen = Vec::new();
        limits
            .providers
            .iter()
            .filter(|r| r.provider.eq_ignore_ascii_case(provider) && !r.account_key.is_empty())
            .filter(|r| {
                let key = tm_core::limits::scope::account_selection_key(&r.provider, &r.account_key, &r.region);
                if seen.contains(&key) {
                    return false;
                }
                seen.push(key);
                true
            })
            .cloned()
            .collect()
    }

    /// `#notchItemsComposer`
    pub(crate) fn render_notch_items_composer(&mut self, cx: &mut Context<Self>) -> Div {
        let items = self.notch_effective_items();
        let automatic = self.notch_stored_items().is_none();
        let refresh = self.settings.notch.refresh_enabled;
        let mut ids: Vec<String> = items.iter().map(item_id).collect();
        if refresh {
            ids.push(REFRESH_ID.into());
        }
        let (selected, menu_open) = ui(|u| {
            if !u.selected.is_empty() && !ids.contains(&u.selected) {
                u.selected.clear();
            }
            (u.selected.clone(), u.menu_open)
        });
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(6.))
            .text_size(theme::ts(11.))
            .text_color(theme::muted())
            .child(t("notch.tab.limits"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_size(theme::ts(10.)).child(t("settings.edgeDock.itemsHint")))
                    .when(!automatic || refresh, |el| {
                        el.child(
                            div()
                                .id("notch-items-reset")
                                .test_support()
                                .cursor_pointer()
                                .text_color(theme::accent())
                                .child(t("settings.edgeDock.reset"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    ui(|u| {
                                        u.selected.clear();
                                        u.menu_open = false;
                                    });
                                    this.settings.notch.items = None;
                                    this.settings.notch.refresh_enabled = false;
                                    this.save_settings();
                                    cx.notify();
                                })),
                        )
                    }),
            );
        let chip = |id: SharedString, selected: bool| {
            div()
                .id(id)
                .test_support()
                .size(px(34.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(10.))
                .border_1()
                .cursor_pointer()
                .border_color(if selected { alpha(theme::accent_rgb(), 0.62) } else { theme::line() })
                .bg(if selected { alpha(theme::accent_rgb(), 0.14) } else { alpha(theme::overlay_rgb(), 0.05) })
        };
        let mut rail = div().id("notch-items-rail").flex().items_center().gap(px(6.)).overflow_x_scroll().py(px(4.));
        let count = items.len();
        for (index, item) in items.iter().enumerate() {
            let id = item_id(item);
            let provider = provider_of(item).to_string();
            let label: SharedString = tm_core::limits::catalog::provider_label(&provider).to_string().into();
            let pick = id.clone();
            let mut el = chip(format!("notch-item-{id}").into(), selected == id).child(mark(&provider, 16.)).on_click(
                cx.listener(move |_, _: &ClickEvent, _, cx| {
                    // `limitsOnly`: clicking the selected item deselects it.
                    ui(|u| {
                        u.selected = if u.selected == pick { String::new() } else { pick.clone() };
                        u.menu_open = false;
                    });
                    cx.notify();
                }),
            );
            if count > 1 {
                el = el
                    .on_drag(DraggedLimit { id: id.clone(), label }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    .drag_over::<DraggedLimit>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                    .on_drop(cx.listener(move |this, dragged: &DraggedLimit, _, cx| {
                        let mut list = this.notch_effective_items();
                        let Some(from) = list.iter().position(|i| item_id(i) == dragged.id) else { return };
                        let moved = list.remove(from);
                        list.insert(index.min(list.len()), moved);
                        this.notch_persist_items(list, cx);
                    }));
            }
            rail = rail.child(el);
        }
        if refresh {
            rail = rail.child(
                chip("notch-item-refresh".into(), selected == REFRESH_ID)
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("actions", "rotate-cw"))
                            .size(px(14.))
                            .text_color(theme::text()),
                    )
                    .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                        ui(|u| {
                            u.selected = if u.selected == REFRESH_ID { String::new() } else { REFRESH_ID.into() };
                            u.menu_open = false;
                        });
                        cx.notify();
                    })),
            );
        }
        rail = rail.child(
            chip("notch-items-add".into(), menu_open).child(div().text_size(theme::ts(16.)).child("+")).on_click(
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    ui(|u| {
                        u.menu_open = !u.menu_open;
                        if u.menu_open {
                            u.selected.clear();
                        }
                    });
                    cx.notify();
                }),
            ),
        );
        let detail = self.notch_composer_detail(&items, &selected, menu_open, automatic, cx);
        div().flex().flex_col().gap(px(6.)).child(heading).child(rail).child(detail)
    }

    fn notch_composer_detail(
        &self,
        items: &[Value],
        selected: &str,
        menu_open: bool,
        automatic: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let hint = |key: &str| div().text_size(theme::ts(11.)).text_color(theme::muted()).child(t(key));
        let pane = div().flex().flex_col().gap(px(4.)).p(px(8.)).rounded(px(10.)).bg(alpha(theme::overlay_rgb(), 0.04));
        if menu_open {
            return pane.child(self.notch_add_menu(items, cx));
        }
        if selected == REFRESH_ID {
            return pane.child(self.notch_detail_head(None, cx)).child(hint("settings.notch.refreshNote"));
        }
        let Some(item) = items.iter().find(|i| item_id(i) == selected) else {
            let key = if automatic {
                "settings.notch.limitsHint"
            } else if items.is_empty() {
                "settings.edgeDock.emptyHint"
            } else {
                "settings.edgeDock.selectHint"
            };
            return pane.child(hint(key));
        };
        let provider = provider_of(item).to_string();
        let mut pane = pane.child(self.notch_detail_head(Some(item), cx));
        if provider == "codex" {
            let mode =
                if item.get("accountMode").and_then(Value::as_str) == Some("lowest") { "lowest" } else { "active" };
            pane = pane.child(settings_item(
                div().child(t("settings.notch.accountTitle")),
                inline_options(
                    "notch-item-account-mode",
                    mode,
                    vec![
                        SelectOption::new("active", t("trayComposer.account.active")),
                        SelectOption::new("lowest", t("trayComposer.account.lowest")),
                    ],
                    |this, value, _, cx| {
                        let value = value.to_string();
                        let id = ui(|u| u.selected.clone());
                        this.notch_update_item(
                            &id,
                            |m| {
                                m.insert("accountMode".into(), json!(value));
                            },
                            cx,
                        );
                    },
                    cx,
                ),
                false,
            ));
        }
        let accounts = self.notch_accounts(&provider);
        if accounts.len() > 1 {
            let hidden: Vec<String> = item
                .get("hiddenAccounts")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
            let mut group = div().flex().flex_col().gap(px(2.)).pt(px(4.)).child(
                div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.edgeDock.accounts")),
            );
            for (i, account) in accounts.iter().enumerate() {
                let key = tm_core::limits::scope::account_selection_key(
                    &account.provider,
                    &account.account_key,
                    &account.region,
                );
                let shown = !hidden.contains(&key) && !hidden.contains(&account.account_key);
                let name = crate::views::limits::account_title(account, i);
                let plan = account.plan_label.trim().to_string();
                let (toggle_key, raw_key) = (key.clone(), account.account_key.clone());
                group = group.child(
                    div()
                        .id(SharedString::from(format!("notch-item-account-{i}")))
                        .test_support()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .py(px(3.))
                        .cursor_pointer()
                        .text_size(theme::ts(11.))
                        .child(
                            div()
                                .size(px(13.))
                                .flex_none()
                                .rounded(px(3.))
                                .border_1()
                                .border_color(theme::line_strong())
                                .when(shown, |el| el.bg(theme::accent())),
                        )
                        .child(div().flex_1().min_w_0().truncate().child(name.clone()))
                        .when(!plan.is_empty() && plan != name, |el| {
                            el.child(div().text_color(theme::muted()).child(plan))
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            let id = ui(|u| u.selected.clone());
                            let (toggle_key, raw_key) = (toggle_key.clone(), raw_key.clone());
                            this.notch_update_item(
                                &id,
                                move |m| {
                                    let mut next: Vec<String> = m
                                        .get("hiddenAccounts")
                                        .and_then(Value::as_array)
                                        .into_iter()
                                        .flatten()
                                        .filter_map(|v| v.as_str().map(str::to_string))
                                        .collect();
                                    if shown {
                                        next.push(toggle_key.clone());
                                    } else {
                                        next.retain(|k| *k != toggle_key && *k != raw_key);
                                    }
                                    m.insert("hiddenAccounts".into(), json!(next));
                                },
                                cx,
                            );
                        })),
                );
            }
            pane = pane.child(group);
        }
        pane
    }

    fn notch_detail_head(&self, item: Option<&Value>, cx: &mut Context<Self>) -> Div {
        let (mark_el, label) = match item {
            Some(item) => {
                let provider = provider_of(item);
                (mark(provider, 13.), tm_core::limits::catalog::provider_label(provider).to_string())
            }
            None => (
                svg()
                    .path(crate::assets::ui_icon("actions", "rotate-cw"))
                    .size(px(13.))
                    .text_color(theme::text())
                    .into_any_element(),
                t("settings.common.refresh").to_string(),
            ),
        };
        let remove_id = item.map(item_id);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(mark_el)
            .child(div().flex_1().text_size(theme::ts(12.)).child(label))
            .child(
                div()
                    .id("notch-item-remove")
                    .test_support()
                    .cursor_pointer()
                    .text_size(theme::ts(11.))
                    .text_color(theme::red())
                    .child(t("settings.edgeDock.remove"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        ui(|u| u.selected.clear());
                        match &remove_id {
                            Some(id) => {
                                let items =
                                    this.notch_effective_items().into_iter().filter(|i| item_id(i) != *id).collect();
                                this.notch_persist_items(items, cx);
                            }
                            None => {
                                this.settings.notch.refresh_enabled = false;
                                this.save_settings();
                                cx.notify();
                            }
                        }
                    })),
            )
    }

    /// `addMenu(items)`: enabled limits providers not yet listed, and the
    /// refresh action.
    fn notch_add_menu(&self, items: &[Value], cx: &mut Context<Self>) -> Div {
        let present: Vec<&str> = items.iter().map(provider_of).collect();
        let addable: Vec<&'static str> =
            tm_core::limits::catalog::parse_limit_providers(self.settings.limit_providers.as_deref())
                .into_iter()
                .filter(|p| !tm_core::limits::catalog::is_model_list(p) && !present.contains(p))
                .collect();
        let option = |id: String, child: AnyElement| {
            div()
                .id(SharedString::from(id))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(6.))
                .cursor_pointer()
                .text_size(theme::ts(11.))
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                .child(child)
        };
        let title = |key: &str| div().pt(px(4.)).text_size(theme::ts(10.)).text_color(theme::muted()).child(t(key));
        let mut menu = div().flex().flex_col().gap(px(2.));
        let any = !addable.is_empty() || !self.settings.notch.refresh_enabled;
        if !addable.is_empty() {
            menu = menu.child(title("settings.edgeDock.addLimits"));
            for provider in addable {
                let label = tm_core::limits::catalog::provider_label(provider).to_string();
                menu = menu.child(
                    option(
                        format!("notch-items-add-{provider}"),
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(mark(provider, 13.))
                            .child(label)
                            .into_any_element(),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let item = limit_item(provider);
                        ui(|u| {
                            u.menu_open = false;
                            u.selected = item_id(&item);
                        });
                        let mut list = this.notch_effective_items();
                        list.push(item);
                        this.notch_persist_items(list, cx);
                    })),
                );
            }
        }
        if !self.settings.notch.refresh_enabled {
            menu = menu.child(title("settings.edgeDock.addActions")).child(
                option("notch-items-add-refresh".into(), div().child(t("settings.common.refresh")).into_any_element())
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        ui(|u| {
                            u.menu_open = false;
                            u.selected = REFRESH_ID.into();
                        });
                        this.settings.notch.refresh_enabled = true;
                        this.save_settings();
                        cx.notify();
                    })),
            );
        }
        if !any {
            menu = menu.child(
                div().text_size(theme::ts(11.)).text_color(theme::muted()).child(t("settings.edgeDock.nothingToAdd")),
            );
        }
        menu
    }
}
