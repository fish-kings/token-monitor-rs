//! The saved-accounts list the provider-owned panels share
//! (`renderer/limits/legacyAccountList.js` `create` over
//! `accountSlotsPanel.createPanel`): MiniMax keys, OpenCode accounts,
//! third-party API accounts and Xiaomi MiMo accounts draw their rows,
//! action menus and add editor with the same parts as the generated
//! saved-accounts panel.
//!
//! - A row: source icon, name (the shared rename, else the provider's
//!   name) with the rename pencil, a detail line, the status cell and the
//!   `⋯` menu. Rename and move need an account key (`permission`,
//!   `legacyAccountList.js:47–52`) and only change the shared
//!   presentation (`limitAccountPresentation`: labels, order).
//! - The provider's own commands (replace, pause / resume, open billing,
//!   remove) are menu items; removing asks once more.
//! - `.slot-add`: the full-width "+ Add {provider} account" button that
//!   toggles the provider's add form, drawn as the slot editor card
//!   (`mountEditor`: "Add {provider} account" title, the provider's nodes,
//!   Cancel beside its submit button).

use std::rc::Rc;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Value, json};

use super::super::options::action_button;
use super::field_box;
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};

/// A row command or the add / cancel handlers.
pub(crate) type ShellRun = Rc<dyn Fn(&mut TokenMonitor, &mut Window, &mut Context<TokenMonitor>)>;

/// One provider command in a row's menu.
pub(crate) struct ShellAction {
    pub key: &'static str,
    pub label: SharedString,
    /// Drawn red; the first click asks to confirm (`confirmRemove`).
    pub destructive: bool,
    pub run: ShellRun,
}

/// One account row of a provider-owned list.
pub(crate) struct ShellRow {
    pub id: String,
    /// The provider's name for the account (before the shared rename).
    pub name: String,
    pub detail: String,
    pub icon: Option<SharedString>,
    pub status_id: &'static str,
    pub status: SharedString,
    pub tone: Rgba,
    pub enabled: bool,
    /// The key its readings carry; rename and move need one.
    pub account_key: String,
    pub actions: Vec<ShellAction>,
}

impl TokenMonitor {
    fn shell_selection_key(id: &str, account_key: &str) -> String {
        tm_core::limits::scope::account_selection_key(id, account_key, "")
    }

    /// `.slot-panel` for a provider-owned list: rows in the shared order,
    /// the open add editor, the add button, and an empty note.
    pub(crate) fn render_account_shell(
        &self,
        id: &'static str,
        mut rows: Vec<ShellRow>,
        editor: Option<AnyElement>,
        on_add: ShellRun,
        empty: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let presentation = self.limits.prefs.account_presentation.get(id).cloned().unwrap_or_default();
        // `applyAccountOrder`: rows the shared order places come first, in it.
        let position = |row: &ShellRow| {
            (!row.account_key.is_empty())
                .then(|| presentation.order.iter().position(|k| *k == Self::shell_selection_key(id, &row.account_key)))
                .flatten()
                .unwrap_or(usize::MAX)
        };
        rows.sort_by_key(|row| position(row));
        let order: Vec<String> = rows
            .iter()
            .filter(|r| !r.account_key.is_empty())
            .map(|r| Self::shell_selection_key(id, &r.account_key))
            .collect();
        let label = tm_core::limits::catalog::provider_settings_label(id).to_string();
        let mut list: Vec<AnyElement> = Vec::new();
        if rows.is_empty()
            && editor.is_none()
            && let Some(empty) = empty
        {
            list.push(
                div()
                    .px(px(10.))
                    .py(px(10.))
                    .border_b_1()
                    .border_color(theme::row_divider())
                    .child(super::super::super::controls::note(empty))
                    .into_any_element(),
            );
        }
        for row in rows {
            let name = presentation
                .labels
                .get(&Self::shell_selection_key(id, &row.account_key))
                .filter(|_| !row.account_key.is_empty())
                .cloned()
                .filter(|l| !l.is_empty())
                .unwrap_or_else(|| row.name.clone());
            list.push(self.render_shell_row(id, row, name, &order, cx));
        }
        list.extend(editor);
        let add = div()
            .id(SharedString::from(format!("limit-slot-add-{id}")))
            .test_support()
            .mx(px(8.))
            .my(px(6.))
            .min_h(px(30.))
            .p(px(6.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .border_dashed()
            .border_color(theme::line())
            .rounded(px(7.))
            .text_size(theme::ts(11.))
            .text_color(theme::muted())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()).bg(alpha(theme::overlay_rgb(), 0.04)))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                on_add(this, window, cx);
                cx.notify();
            }))
            .child(t_with("settings.slots.add", &[("provider", &label)]));
        div()
            .id(SharedString::from(format!("limit-slots-{id}")))
            .flex()
            .flex_col()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.13))
            .rounded(px(8.))
            .children(list)
            .child(add)
            .into_any_element()
    }

    /// `.slot-editor.legacy-slot-editor`: "Add {provider} account", the
    /// provider's form, then its submit button with Cancel beside it.
    pub(crate) fn shell_editor(
        &self,
        id: &'static str,
        body: Vec<AnyElement>,
        submit: Vec<AnyElement>,
        on_cancel: ShellRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let label = tm_core::limits::catalog::provider_settings_label(id).to_string();
        div()
            .id(SharedString::from(format!("limit-slot-editor-{id}")))
            .px(px(12.))
            .py(px(14.))
            .border_b_1()
            .border_color(theme::row_divider())
            .flex()
            .flex_col()
            .gap(px(8.))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(
                div()
                    .mb(px(4.))
                    .text_size(theme::ts(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(t_with("settings.slots.addTitle", &[("provider", &label)])),
            )
            .children(body)
            .child(
                div().mt(px(4.)).flex().flex_wrap().gap(px(6.)).children(submit).child(
                    action_button(SharedString::from(format!("limit-slot-cancel-{id}")), t("settings.slots.cancel"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            on_cancel(this, window, cx);
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_shell_row(
        &self,
        id: &'static str,
        row: ShellRow,
        name: String,
        order: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = self.settings_panel.limits.panels.slots.get(id);
        let renaming =
            panel.and_then(|p| p.renaming.as_ref()).filter(|(rid, _)| *rid == row.id).map(|(_, i)| i.clone());
        let menu_open = panel.and_then(|p| p.menu.as_ref()) == Some(&row.id);
        let keyed = !row.account_key.is_empty();
        let name_line = match renaming {
            Some(input) => field_box(Some(&input)).into_any_element(),
            None => {
                let (rid, key, current) = (row.id.clone(), row.account_key.clone(), name.clone());
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .min_w_0()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .text_color(if row.enabled { theme::text() } else { theme::muted() })
                            .child(name),
                    )
                    .when(keyed, |el| {
                        el.child(
                            div()
                                .id(SharedString::from(format!("limit-slot-rename-{id}-{}", row.id)))
                                .test_support()
                                .size(px(16.))
                                .flex()
                                .flex_none()
                                .items_center()
                                .justify_center()
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(|s| s.bg(alpha(theme::overlay_rgb(), theme::control_alpha())))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.start_shell_rename(id, &rid, &key, &current, window, cx)
                                }))
                                .child(
                                    svg()
                                        .path(ui_icon("actions", "pencil-line"))
                                        .size(px(10.))
                                        .text_color(theme::muted()),
                                ),
                        )
                    })
                    .into_any_element()
            }
        };
        let copy = div().flex().flex_col().flex_1().min_w_0().child(name_line).when(!row.detail.is_empty(), |el| {
            el.child(div().text_size(theme::ts(9.5)).text_color(theme::muted()).truncate().child(row.detail.clone()))
        });
        let trigger = row.id.clone();
        let more = div()
            .id(SharedString::from(format!("limit-slot-menu-{id}-{}", row.id)))
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, format!("limit-slot-menu-{id}-{}", row.id)))
            .size(px(24.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .when(menu_open, |el| el.bg(alpha(theme::overlay_rgb(), 0.08)))
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), theme::control_alpha())))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                panel.menu = if panel.menu.as_ref() == Some(&trigger) { None } else { Some(trigger.clone()) };
                panel.confirm_remove = None;
                cx.notify();
            }))
            .child(svg().path(ui_icon("actions", "ellipsis")).size(px(12.)).text_color(theme::muted()));
        let row_id = row.id.clone();
        let status = super::super::options::status_cell_id(row.status_id, row.status.clone(), row.tone);
        let icon = row.icon.clone();
        let menu = menu_open.then(|| self.render_shell_menu(id, row, order, cx));
        div()
            .id(SharedString::from(format!("limit-slot-{id}-{row_id}")))
            .test_support()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_h(px(44.))
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(theme::row_divider())
            .child(
                div()
                    .w(px(20.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .children(icon.map(|path| svg().path(path).size(px(11.)).text_color(theme::muted()))),
            )
            .child(copy)
            .child(status)
            .child(div().relative().flex_none().child(more).children(menu))
            .into_any_element()
    }

    /// `TokenMonitorActionMenu` of a provider-owned row.
    fn render_shell_menu(
        &self,
        id: &'static str,
        row: ShellRow,
        order: &[String],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let confirming =
            self.settings_panel.limits.panels.slots.get(id).and_then(|p| p.confirm_remove.as_ref()) == Some(&row.id);
        let item = |key: &str, label: SharedString, destructive: bool| {
            div()
                .id(SharedString::from(format!("limit-slot-action-{key}-{id}-{}", row.id)))
                .test_support()
                .min_h(px(26.))
                .flex()
                .items_center()
                .px(px(8.))
                .rounded(px(5.))
                .cursor_pointer()
                .text_color(if destructive { theme::red() } else { theme::text() })
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                .child(label)
        };
        let separator = || div().my(px(3.)).h(px(1.)).bg(theme::row_divider());
        let keyed = !row.account_key.is_empty();
        let selection = Self::shell_selection_key(id, &row.account_key);
        let index = order.iter().position(|k| *k == selection);
        let mut items: Vec<AnyElement> = Vec::new();
        if keyed {
            let (rid, key, current) = (row.id.clone(), row.account_key.clone(), row.name.clone());
            items.push(
                item("rename", t("settings.slots.rename"), false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.close_slot_menu(id);
                        this.start_shell_rename(id, &rid, &key, &current, window, cx);
                    }))
                    .into_any_element(),
            );
        }
        let (plain, destructive): (Vec<ShellAction>, Vec<ShellAction>) =
            row.actions.into_iter().partition(|a| !a.destructive);
        for action in plain {
            let run = action.run.clone();
            items.push(
                item(action.key, action.label, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.close_slot_menu(id);
                        run(this, window, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        if let Some(index) = index.filter(|_| order.len() > 1) {
            if !items.is_empty() {
                items.push(separator().into_any_element());
            }
            for (up, key, label) in [(true, "up", "settings.slots.up"), (false, "down", "settings.slots.down")] {
                let target = if up { index.checked_sub(1) } else { (index + 1 < order.len()).then_some(index + 1) };
                let Some(target) = target else { continue };
                let mut next = order.to_vec();
                next.swap(index, target);
                items.push(
                    item(key, t(label), false)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.close_slot_menu(id);
                            let keys: Vec<Value> = next.iter().map(|k| json!(k)).collect();
                            this.edit_presentation(
                                id,
                                |group| {
                                    group.insert("order".into(), Value::Array(keys));
                                },
                                cx,
                            );
                            cx.notify();
                        }))
                        .into_any_element(),
                );
            }
        }
        if !destructive.is_empty() && !items.is_empty() {
            items.push(separator().into_any_element());
        }
        for action in destructive {
            let (run, rid) = (action.run.clone(), row.id.clone());
            items.push(
                item(action.key, if confirming { t("settings.slots.confirmRemove") } else { action.label }, true)
                    .when(confirming, |el| {
                        el.bg({
                            let mut c = theme::red();
                            c.a = 0.12;
                            c
                        })
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                        if panel.confirm_remove.as_ref() != Some(&rid) {
                            panel.confirm_remove = Some(rid.clone());
                            cx.notify();
                            return;
                        }
                        this.close_slot_menu(id);
                        run(this, window, cx);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        let rid = row.id.clone();
        deferred(
            anchored().snap_to_window_with_margin(px(8.)).child(
                div()
                    .id(SharedString::from(format!("limit-slot-menu-popup-{id}-{rid}")))
                    .occlude()
                    .mt(px(26.))
                    .p(px(4.))
                    .min_w(px(160.))
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.22))
                    .rounded(px(7.))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .map(crate::native::glass_chrome::popup)
                    .text_size(theme::ts(11.))
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            format!("limit-slot-menu-{id}-{rid}"),
                            cx.listener(move |this, _, _, cx| {
                                this.close_slot_menu(id);
                                cx.notify();
                            }),
                        )
                    })
                    .children(items),
            ),
        )
        .with_priority(2)
        .into_any_element()
    }

    /// Inline rename of a provider-owned row: Enter or leaving the field
    /// saves the shared label (`savePresentation(key, 'rename', value)`).
    fn start_shell_rename(
        &mut self,
        id: &'static str,
        row_id: &str,
        account_key: &str,
        current: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selection = Self::shell_selection_key(id, account_key);
        let saved = self
            .limits
            .prefs
            .account_presentation
            .get(id)
            .and_then(|p| p.labels.get(&selection).cloned())
            .unwrap_or_else(|| current.to_string());
        let input = cx
            .new(|cx| InputState::new(window, cx).placeholder(t("settings.slots.rename")).default_value(saved.clone()));
        input.update(cx, |s, cx| s.focus(window, cx));
        let rid = row_id.to_string();
        let sub = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                let label = tm_core::limits::model::normalize_account_label(input.read(cx).value().trim());
                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                if panel.renaming.as_ref().map(|(r, _)| r.as_str()) != Some(rid.as_str()) {
                    return;
                }
                panel.renaming = None;
                let key = selection.clone();
                this.edit_presentation(
                    id,
                    |group| {
                        let labels = group.entry("labels").or_insert_with(|| json!({}));
                        if let Some(map) = labels.as_object_mut() {
                            map.insert(key, json!(label));
                        }
                    },
                    cx,
                );
                cx.notify();
            }
        });
        let panels = &mut self.settings_panel.limits.panels;
        panels.subscriptions.push(sub);
        panels.slots.entry(id).or_default().renaming = Some((row_id.to_string(), input));
        cx.notify();
    }
}
