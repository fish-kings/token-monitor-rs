//! Settings → AI Tool Limits (upstream `#limitsSettingsDetails` in
//! `renderer/index.html`, `renderLimitProviderCheckboxesNow` and the
//! `.limit-provider-*` rules in `styles.css`): the provider list (enabled
//! group in display order, drag or move to reorder; disabled group
//! collapsed, with the devices that still read a disabled provider), each
//! provider's options (connection card, accounts, automatic accounts,
//! visible usage items, provider settings: `limits_options.rs`,
//! `limits_slots.rs`, `limits_custom.rs`), then the Updates (refresh
//! interval, refresh now) and Display (Show Source, Mask account emails,
//! bars show remaining / used) cards.
//!
//! Credentials are written only to the rewrite's own store
//! (`crate::views::limits::credential_store`: keychain service
//! `Token Monitor RS`, else `rs-credentials.json`), off the UI thread, and
//! never shown back: a stored field reads "Configured".
//!
//! Not offered (user decision 2026-12-24): in-app provider logins (Codex
//! managed login, Antigravity / WorkBuddy OAuth, Copilot device flow,
//! Cursor import); their panels keep only the manual-entry paths.

use std::collections::HashMap;

use serde_json::Value;

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::{provider_ids, provider_settings_label};
use tm_core::limits::schedule::LIMIT_REFRESH_VALUES;
use tm_core::limits::{LimitProvider, LimitStatus};

use super::collection::list_text_matches;
use super::controls::{SelectOption, group_header, inline_options, item_title, note, page_card, settings_item, switch};
use crate::app::TokenMonitor;
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::views::limits::{credential_fields, credential_path, credential_store, provider_icon};

#[path = "limits_custom.rs"]
mod custom;
#[path = "limits_options.rs"]
mod options;
#[path = "limits_slots.rs"]
mod slots;

/// The built-in provider registry, built once (declarations are static).
pub(super) fn limits_registry() -> &'static tm_limits::Registry {
    static REGISTRY: std::sync::OnceLock<tm_limits::Registry> = std::sync::OnceLock::new();
    REGISTRY.get_or_init(tm_limits::Registry::builtin)
}

/// Per-visit state of the Limits section.
#[derive(Default)]
pub struct LimitsPanelState {
    /// `#limitProviderSearchInput`
    pub search: Option<Entity<InputState>>,
    pub query: String,
    /// `state.limitProviderSettingsExpanded`
    pub expanded: Option<&'static str>,
    /// `limitProviderDisabledExpanded`
    pub disabled_expanded: bool,
    /// One masked input per credential field (by settings key).
    inputs: HashMap<&'static str, Entity<InputState>>,
    /// Whether a credential is stored, by settings key (never the value).
    presence: HashMap<&'static str, bool>,
    /// The last save/clear outcome per field: text and whether it failed.
    messages: HashMap<&'static str, (SharedString, bool)>,
    /// `<pendingKey>`: when a saved credential started waiting for its first
    /// reading (ms), by settings key.
    pending: HashMap<&'static str, i64>,
    /// Claude Web organizations the cookie can read
    /// (`renderClaudeOrganizationChoices`), and the one chosen in the form.
    claude_choices: Vec<tm_limits::providers::claude::OrganizationChoice>,
    claude_org: String,
    busy: Option<&'static str>,
    /// `state.antigravityQuotaSourcePending`: a source awaiting confirmation.
    pub(crate) antigravity_pending: Option<&'static str>,
    /// Saved-account and hand-built account panels.
    pub(crate) panels: slots::PanelsState,
    _subscriptions: Vec<Subscription>,
}

/// The provider a drag carries.
#[derive(Clone)]
pub(crate) struct DraggedProvider {
    id: &'static str,
}

impl Render for DraggedProvider {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // `.limit-provider-row.dragging`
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
            .text_color(theme::text())
            .child(provider_list_icon(self.id, theme::text()))
            .child(provider_settings_label(self.id))
    }
}

/// Whether a credential field resolves from the environment
/// (`envFallback` / `resolve`), the `source: 'env'` lane upstream reports.
pub(super) fn credential_env_present(provider: &str, key: &str) -> bool {
    let Some(field) =
        limits_registry().get(provider).and_then(|p| p.declaration().fields.iter().find(|f| f.key == key).cloned())
    else {
        return false;
    };
    let env: tm_limits::Env = std::env::vars().collect();
    field.env_fallback.iter().any(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
        || field.resolve.is_some_and(|resolve| !resolve(&env).trim().is_empty())
}

/// `t(primary)`, or `t(fallback)` when the primary key has no string.
pub(super) fn t_or(primary: &str, fallback: &str) -> SharedString {
    let text = t(primary);
    if text.as_ref() == primary { t(fallback) } else { text }
}

/// The leaf of a credential key (`deepseekApiKey` → `apiKey`).
fn field_leaf(provider: &str, key: &str) -> String {
    credential_path(provider, key).and_then(|p| p.segments().last().cloned()).unwrap_or_else(|| key.to_string())
}

/// Upper-cases the first letter (`apiKey` → `ApiKey`) for upstream's
/// `save<Field>` / `clear<Field>` keys.
fn capitalized(value: &str) -> String {
    let mut chars = value.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

/// The label a credential field reads under (`settings.<id>.<leaf>Label`,
/// else what kind of credential it is).
fn field_label(provider: &str, key: &str) -> SharedString {
    let leaf = field_leaf(provider, key);
    let lower = leaf.to_lowercase();
    let fallback = if lower.contains("apikey") {
        "settings.limits.capability.apiKey"
    } else if lower.contains("cookie") {
        "settings.limits.sources.manualWeb"
    } else {
        "settings.common.credentialKind"
    };
    t_or(&format!("settings.{provider}.{leaf}Label"), fallback)
}

/// `.settings-list-icon` for a limits provider: its brand mark, else a dot.
fn provider_list_icon(id: &str, color: Rgba) -> AnyElement {
    let icon = provider_icon(id);
    if icon != "token-monitor" {
        svg().path(brand_icon(icon)).size(px(14.)).flex_none().text_color(color).into_any_element()
    } else {
        div()
            .size(px(14.))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(6.)).rounded_full().bg(color))
            .into_any_element()
    }
}

/// `limitProviderStatusLabel` tone → colour (setup orange, warn yellow).
/// `.limit-provider-tag-<tone>` (`styles.css:3733–3748`).
fn status_tone(tone: crate::views::limits::present::StatusTone) -> Rgba {
    use crate::views::limits::present::StatusTone;
    match tone {
        StatusTone::Setup => theme::orange(),
        StatusTone::Sync => theme::blue(),
        StatusTone::Warn | StatusTone::Stale => theme::yellow(),
        StatusTone::Muted => theme::muted(),
        StatusTone::Ok => theme::success(),
    }
}

impl TokenMonitor {
    /// The providers this build can read, in catalog order (a provider the
    /// runtime cannot probe would be a switch that does nothing).
    fn limit_settings_ids(&self) -> Vec<&'static str> {
        let registry = limits_registry();
        provider_ids().filter(|id| registry.contains(id)).collect()
    }

    /// The enabled providers in display order (`limitProviders`; unset
    /// means every provider).
    fn enabled_limit_ids(&self) -> Vec<&'static str> {
        let all = self.limit_settings_ids();
        match &self.settings.limit_providers {
            None => all,
            Some(_) => tm_core::limits::catalog::parse_limit_providers(self.settings.limit_providers.as_deref())
                .into_iter()
                .filter(|id| all.contains(id))
                .collect(),
        }
    }

    /// Called when the panel opens: the search field and stored-credential
    /// presence (read off the UI thread).
    pub(crate) fn open_limits_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let state = &mut self.settings_panel.limits;
        state.query.clear();
        state.expanded = None;
        state.antigravity_pending = None;
        state.disabled_expanded = false;
        state.messages.clear();
        if let Some(input) = state.search.clone() {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        } else {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("settings.limits.search")));
            let sub = cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    this.settings_panel.limits.query = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            self.settings_panel.limits._subscriptions.push(sub);
            self.settings_panel.limits.search = Some(input);
        }
        self.load_credential_presence(cx);
        // Every provider's account list, so each row's summary pill is right
        // before its options open (upstream loads them with the panel, A:4675).
        for id in self.limit_settings_ids() {
            self.prepare_limit_account_panel(id, cx);
        }
    }

    /// Which credential fields have a stored value (presence only).
    fn load_credential_presence(&mut self, cx: &mut Context<Self>) {
        let registry = limits_registry();
        let fields: Vec<(&'static str, &'static str)> =
            registry.iter().flat_map(|p| credential_fields(p).into_iter().map(move |k| (p.id(), k))).collect();
        cx.spawn(async move |this, cx| {
            let presence = cx
                .background_executor()
                .spawn(async move {
                    let store = credential_store();
                    fields
                        .into_iter()
                        .map(|(provider, key)| {
                            let stored = store
                                .zip(credential_path(provider, key))
                                .is_some_and(|(store, path)| store.is_present(&path));
                            (key, stored)
                        })
                        .collect::<HashMap<_, _>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.settings_panel.limits.presence = presence;
                cx.notify();
            });
        })
        .detach();
    }

    /// `settingsSectionSummary('limits')`: "{enabled} enabled · {refresh}".
    pub(crate) fn limits_settings_summary(&self) -> SharedString {
        let refresh = if self.settings.limits_refresh_mode == "adaptive" {
            t("settings.limits.refreshAdaptive")
        } else {
            let minutes = (self.settings.limits_refresh_ms as f64 / 60_000.0).round().max(1.0) as u64;
            t_with("settings.summary.minutes", &[("minutes", &minutes.to_string())])
        };
        let enabled = if self.settings.limits_enabled { self.enabled_limit_ids().len() } else { 0 };
        t_with("settings.summary.limits", &[("enabled", &enabled.to_string()), ("refresh", &refresh)])
    }

    pub(crate) fn render_limits_section(&mut self, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .pt(px(2.))
            .child(note(t("settings.limits.reorderNote")))
            .child(self.render_limit_provider_search())
            .child(self.render_limit_provider_list(cx))
            .child(self.render_limits_updates(cx).mt(px(10.)))
            .child(self.render_limits_display(cx).mt(px(10.)))
    }

    /// `.settings-list-search`
    fn render_limit_provider_search(&self) -> Div {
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
            .child(svg().path(ui_icon("actions", "search")).size(px(10.)).flex_none().text_color(theme::muted()))
            .child(div().flex_1().min_w_0().text_size(theme::ts(11.)).text_color(theme::text()).children(
                self.settings_panel.limits.search.as_ref().map(|input| {
                    Input::new(input)
                        .appearance(false)
                        .bordered(false)
                        .text_size(theme::ts(11.))
                        .h(px(16.))
                        .px_0()
                        .py_0()
                }),
            ))
    }

    /// `#limitProviderCheckboxes`: enabled group (ordered), then the
    /// collapsed disabled group (`renderSettingsListGroups`).
    fn render_limit_provider_list(&mut self, cx: &mut Context<Self>) -> Div {
        let query = self.settings_panel.limits.query.clone();
        let filtering = !query.trim().is_empty();
        let matches = |id: &str| {
            list_text_matches(
                &format!("{} {} {id}", provider_settings_label(id), tm_core::limits::catalog::provider_label(id)),
                &query,
            )
        };
        let enabled = self.enabled_limit_ids();
        let disabled: Vec<&'static str> =
            self.limit_settings_ids().into_iter().filter(|id| !enabled.contains(id)).collect();
        let orderable = !filtering && enabled.len() > 1;
        let any_match = enabled.iter().chain(disabled.iter()).any(|id| matches(id));
        let enabled_rows: Vec<AnyElement> = enabled
            .iter()
            .enumerate()
            .filter(|(_, id)| matches(id))
            .map(|(i, id)| self.render_limit_provider_row(id, true, orderable.then_some(i), enabled.len(), cx))
            .collect();
        let disabled_rows: Vec<AnyElement> = disabled
            .iter()
            .filter(|id| matches(id))
            .map(|id| self.render_limit_provider_row(id, false, None, 0, cx))
            .collect();
        let mut list: Vec<AnyElement> = Vec::new();
        if filtering || enabled.is_empty() || disabled.is_empty() {
            list.extend(enabled_rows);
            list.extend(disabled_rows);
        } else {
            list.push(
                div()
                    .pt(px(2.))
                    .text_size(theme::ts(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::readable_muted())
                    .child(t_with("settings.limits.group.enabled", &[("count", &enabled.len().to_string())]))
                    .into_any_element(),
            );
            list.extend(enabled_rows);
            list.push(self.render_disabled_toggle(&disabled, cx));
            if self.settings_panel.limits.disabled_expanded {
                list.extend(disabled_rows);
            }
        }
        if !any_match {
            list.push(note(t("settings.search.noMatches")).px(px(2.)).py(px(4.)).into_any_element());
        }
        div().mt(px(8.)).flex().flex_col().gap(px(6.)).children(list)
    }

    /// `.settings-list-group-toggle` for the Disabled group.
    fn render_disabled_toggle(&self, disabled: &[&'static str], cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.settings_panel.limits.disabled_expanded;
        div()
            .id("limit-provider-disabled-toggle")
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
                this.settings_panel.limits.disabled_expanded = !this.settings_panel.limits.disabled_expanded;
                cx.notify();
            }))
            .child(
                div()
                    .flex_none()
                    .text_size(theme::ts(9.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::readable_muted())
                    .child(t_with("settings.limits.group.disabled", &[("count", &disabled.len().to_string())])),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .pl(px(4.))
                    .when(expanded, |el| el.invisible())
                    .children(disabled.iter().take(5).map(|id| {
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
                            .child(div().size(px(10.)).child(provider_list_icon(id, theme::muted())))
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

    /// `.limit-provider-row`: chevron slot, icon and name, the status (a
    /// green dot when live, else the status phrase), the enabled switch;
    /// expandable credential options underneath.
    fn render_limit_provider_row(
        &self,
        id: &'static str,
        enabled: bool,
        index: Option<usize>,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let has_options = self.limit_provider_has_options(id, enabled);
        let expanded = has_options && self.settings_panel.limits.expanded == Some(id);
        let ink = if enabled { theme::text() } else { theme::muted() };
        // `limitProviderSettingsRecord(records, id)`, else a synthesized
        // `missingLimitProviderStatus()` row (`app.js:14267–14270`).
        let records: Vec<&LimitProvider> =
            self.displayed_limits().providers.iter().filter(|p| p.provider == id).collect();
        let picked = crate::views::limits::present::settings_record(id, &records).cloned();
        let no_synced = picked.is_none() && (self.sync.active() || !self.settings.sync.hub_url.trim().is_empty());
        let record: LimitProvider =
            picked.unwrap_or_else(|| LimitProvider::status_row(id, LimitStatus::NotConfigured, None));
        let status: Option<(AnyElement, bool)> = enabled.then_some(&record).and_then(|provider| {
            if provider.status == LimitStatus::Ok && !provider.stale {
                // `.limit-provider-status-dot`
                return Some((
                    div().size(px(6.)).flex_none().rounded_full().bg(theme::success()).into_any_element(),
                    false,
                ));
            }
            // An account group owns the configuration summary: no
            // "Not set up" beside it (`app.js:14324–14326`).
            if provider.status == LimitStatus::NotConfigured && !no_synced && self.limit_provider_has_account_group(id)
            {
                return None;
            }
            let (key, tone) = crate::views::limits::present::provider_status_key(provider, no_synced);
            let tone = status_tone(tone);
            // `.limit-provider-tag-status`: a dot in its tone, then the words.
            Some((
                div()
                    .flex()
                    .flex_shrink(1.)
                    .min_w_0()
                    .items_center()
                    .gap(px(5.))
                    .text_size(theme::ts(9.5))
                    .text_color(tone)
                    .child(div().size(px(6.)).flex_none().rounded_full().bg(tone))
                    .child(div().min_w_0().truncate().child(t(key)))
                    .into_any_element(),
                true,
            ))
        });
        // `.limit-provider-actions` (`styles.css:3439–3476`): at most 58 % of
        // the row; plain text; with a status phrase the summary pill hides
        // (`.has-status-tag`).
        let has_status_tag = status.as_ref().is_some_and(|(_, tag)| *tag);
        let pill = (enabled && !has_status_tag).then(|| self.limit_row_summary_text(id)).flatten();
        let actions = div()
            .flex()
            .flex_shrink(1.)
            .min_w_0()
            .max_w(relative(0.58))
            .items_center()
            .justify_end()
            .gap(px(5.))
            .children(status.map(|(el, _)| el))
            .children(pill.map(|text| {
                div()
                    .flex_shrink(1.)
                    .min_w_0()
                    .truncate()
                    .text_size(theme::ts(9.5))
                    .text_color(theme::muted())
                    .child(text)
            }));
        // Keyboard reorder upstream; here explicit up/down on hover.
        let group = SharedString::from(format!("limit-provider-{id}"));
        let mover = |dir: &'static str, target: usize, show: bool| {
            div()
                .id(SharedString::from(format!("limit-provider-move-{dir}-{id}")))
                .test_support()
                .size(px(18.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .opacity(0.)
                .when(show, |el| el.group_hover(group.clone(), |s| s.opacity(1.)))
                .when(!show, |el| el.invisible())
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), theme::control_alpha())))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.reorder_limit_provider(id, target, cx)))
                .child(
                    svg()
                        .path(ui_icon("actions", "chevron-down"))
                        .size(px(10.))
                        .text_color(theme::muted())
                        .when(dir == "up", |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
                )
        };
        let movers = index.map(|i| {
            div().flex().flex_none().child(mover("up", i.saturating_sub(1), i > 0)).child(mover(
                "down",
                i + 1,
                i + 1 < count,
            ))
        });
        let row = div()
            .id(SharedString::from(format!("limit-provider-{id}")))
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
            .text_size(theme::ts(11.))
            .child(
                // `.limit-provider-main`
                div()
                    .id(SharedString::from(format!("limit-provider-disclosure-{id}")))
                    .test_support()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(7.))
                    .min_w_0()
                    .min_h(px(28.))
                    .when(has_options, |el| {
                        el.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.toggle_limit_provider_options(id, window, cx)
                        }))
                    })
                    .child(div().w(px(12.)).flex_none().when(has_options, |el| {
                        el.child(
                            svg()
                                .path(ui_icon("actions", "chevron-down"))
                                .size(px(10.))
                                .text_color(theme::muted())
                                .when(!expanded, |s| s.with_transformation(Transformation::rotate(percentage(0.75)))),
                        )
                    }))
                    .child(provider_list_icon(id, ink))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(ink)
                            .child(provider_settings_label(id)),
                    )
                    .child(div().flex_1())
                    .child(actions),
            )
            .children((!enabled).then(|| self.render_limit_reading_devices(id)).flatten())
            .children(movers)
            .child(div().ml(px(2.)).h(px(22.)).flex().items_center().child(
                switch(SharedString::from(format!("limit-provider-enabled-{id}")), enabled, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| this.set_limit_provider_enabled(id, !enabled, cx)),
                ),
            ));
        let row = match index {
            Some(index) => row
                .cursor_grab()
                .on_drag(DraggedProvider { id }, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedProvider>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                .on_drop(cx.listener(move |this, dragged: &DraggedProvider, _, cx| {
                    this.reorder_limit_provider(dragged.id, index, cx);
                }))
                .into_any_element(),
            None => row.into_any_element(),
        };
        if !expanded {
            return row;
        }
        div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(row)
            .child(self.render_limit_provider_options(id, enabled, cx))
            .into_any_element()
    }

    /// `limitProviderAccountGroup(id)`: a node in `LIMIT_PROVIDER_ACCOUNT_NODES`
    /// (`app.js:105–115`) or a declared account form.
    fn limit_provider_has_account_group(&self, id: &str) -> bool {
        matches!(id, "codex" | "opencode" | "antigravity" | "mimo" | "workbuddy" | "minimax" | "thirdparty")
            || slots::form(id).is_some()
    }

    /// `hasOptions`: an account panel, provider settings, declared sources
    /// or (while enabled) usage items.
    fn limit_provider_has_options(&self, id: &'static str, enabled: bool) -> bool {
        let registry = limits_registry();
        let Some(provider) = registry.get(id) else { return false };
        !provider.declaration().sources.is_empty()
            || !credential_fields(provider).is_empty()
            || self.limit_account_panel_kind(id).is_some()
            || options::has_provider_settings(id)
            || (enabled && !self.limit_usage_item_rows(id).is_empty())
    }

    /// `.limit-provider-options-inner`: the connection card, the account
    /// panel (saved accounts, a hand-built panel, or the credential fields),
    /// the automatic account list, visible usage items, provider settings.
    fn render_limit_provider_options(&self, id: &'static str, enabled: bool, cx: &mut Context<Self>) -> AnyElement {
        let registry = limits_registry();
        let provider = registry.get(id);
        let fields = provider.map(credential_fields).unwrap_or_default();
        let sources = provider.map(|p| p.declaration().sources.clone()).unwrap_or_default();
        let intro = t_or(&format!("settings.{id}.note"), &format!("settings.limits.connection.{id}"));
        let intro = (!intro.starts_with("settings.")).then_some(intro);
        let panel = self.limit_account_panel_kind(id);
        let account_panel: Option<AnyElement> = match panel {
            Some(kind) => self.render_limit_account_panel(id, kind, cx),
            None if !fields.is_empty() => Some(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .children(if id == "claude" {
                        self.render_claude_accounts()
                    } else if options::automatic_list_shown(id) {
                        // Any other credential-field provider that also reads
                        // local logins keeps its automatic list.
                        self.render_automatic_accounts(id)
                    } else {
                        None
                    })
                    .children((id == "claude").then(|| self.render_claude_organization(cx)).flatten())
                    .children(intro.clone().map(note))
                    .children(fields.iter().map(|key| self.render_credential_field(id, key, cx)))
                    .into_any_element(),
            ),
            None => None,
        };
        let automatic = (account_panel.is_none() && options::has_automatic_source(&sources))
            .then(|| self.render_automatic_accounts(id))
            .flatten();
        let usage = if enabled { self.limit_usage_item_rows(id) } else { Vec::new() };
        let usage = (!usage.is_empty()).then(|| self.render_limit_usage_items(id, usage, cx));
        div()
            .id(SharedString::from(format!("limit-provider-options-{id}")))
            .flex()
            .flex_col()
            .gap(px(8.))
            .ml(px(19.))
            .mt(px(2.))
            .mb(px(6.))
            .px(px(10.))
            .py(px(8.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.13))
            .rounded(px(8.))
            .bg(alpha(theme::overlay_rgb(), 0.035))
            .children(self.render_limit_connection_card(id, cx))
            .children(account_panel)
            .children(automatic)
            .children(usage)
            .children(self.render_limit_provider_settings_list(id, cx))
            .into_any_element()
    }

    /// `#claudeAccountStatus`: `claudeAccountStatusText` over the list
    /// (`providerOwners/claude.js:115–119`), else the API-key status text.
    pub(super) fn claude_account_status(&self) -> SharedString {
        let web = self.claude_web_account();
        let (auto_linked, auto_total) = self.automatic_summary("claude", &[]);
        let web_linked = self
            .local_limit_readings("claude")
            .into_iter()
            .any(|r| r.source == "web" && r.status == LimitStatus::Ok && !r.stale);
        let total = auto_total + usize::from(web.is_some());
        if total > 0 {
            let linked = auto_linked + usize::from(web.is_some() && web_linked);
            return t_with(
                "settings.slots.connectedCount",
                &[("linked", &linked.to_string()), ("total", &total.to_string())],
            );
        }
        self.api_key_account_status_text("claude", "claudeWebCookie")
    }

    /// `apiKeyAccountStatusText(providerName, provider, configured, source,
    /// enabled)` (`app.js:19158–19194`) over `apiKeyAccountStatus`
    /// (`providerPresentation.js:298–310`), with "Checking…" while a save is
    /// waiting for its first reading (`pending`, A:19272–19283).
    fn api_key_account_status_text(&self, provider: &'static str, key: &'static str) -> SharedString {
        let state = &self.settings_panel.limits;
        let stored = state.presence.get(key).copied().unwrap_or(false);
        let env = !stored && credential_env_present(provider, key);
        let configured = stored || env;
        let enabled = self.enabled_limit_ids().contains(&provider);
        let since = state.pending.get(key).copied();
        let reading = self
            .local_limit_readings(provider)
            .into_iter()
            .rev()
            .find(|r| provider != "claude" || r.source == "web")
            .filter(|r| since.is_none_or(|since| r.updated_at_ms().is_some_and(|at| at >= since)));
        if enabled && since.is_some() && reading.is_none() {
            return t("settings.common.checking");
        }
        let status = if !configured {
            "notConfigured"
        } else if !enabled {
            "disabled"
        } else {
            match reading.map(|r| r.status) {
                None => "checking",
                Some(LimitStatus::Ok) => "linked",
                Some(LimitStatus::Unauthorized) => "invalid",
                Some(LimitStatus::RateLimited | LimitStatus::SourceRateLimited) => "limited",
                Some(LimitStatus::Unavailable) => "unavailable",
                Some(LimitStatus::Disabled) => "notChecked",
                Some(LimitStatus::NotConfigured) => "notConfigured",
                Some(LimitStatus::Error) => "error",
            }
        };
        match status {
            "linked" => t_or(
                &format!("settings.{provider}.{}", if env { "statusEnv" } else { "statusSet" }),
                "plugins.credentials.status.configured",
            ),
            "invalid" => t_or(&format!("settings.{provider}.statusInvalid"), "settings.common.error"),
            "notConfigured" => {
                t_or(&format!("settings.{provider}.statusNotSet"), "plugins.credentials.status.notConfigured")
            }
            "checking" => t("settings.common.checking"),
            "disabled" => t("settings.limits.status.disabled"),
            "limited" => t("settings.common.limited"),
            "unavailable" => t("settings.common.unavailable"),
            "notChecked" => t("settings.common.notChecked"),
            _ => t("settings.common.error"),
        }
    }

    /// `renderClaudeWebAccounts` (`providerOwners/claude.js:121–166`): the
    /// saved Web session (the legacy cookie, the one this build stores) and
    /// `claudeAutomaticAccounts`, the OAuth / CLI logins this device reads
    /// (`accountsFromReadings('claude', …)`, read only).
    fn render_claude_accounts(&self) -> Option<AnyElement> {
        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some((name, status, tone)) = self.claude_web_account() {
            rows.push(options::account_row(
                "limit-claude-web-account".into(),
                Some(options::source_icon(tm_limits::accounts::SourceKind::Web)),
                name,
                t(self.claude_web_source_key()).to_string(),
                status,
                tone,
            ));
        }
        rows.extend(self.automatic_account_rows("claude", &[]));
        (!rows.is_empty()).then(|| {
            div()
                .id("limit-accounts-claude")
                .flex()
                .flex_col()
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.13))
                .rounded(px(8.))
                .children(rows)
                .into_any_element()
        })
    }

    /// The source a saved Claude Web session reads under: the environment
    /// (`claudeWebLegacyCookieSource === 'env'`) or the pasted Web cookie.
    fn claude_web_source_key(&self) -> &'static str {
        if !self.settings_panel.limits.presence.get("claudeWebCookie").copied().unwrap_or(false)
            && credential_env_present("claude", "claudeWebCookie")
        {
            "settings.limits.sources.env"
        } else {
            "settings.limits.sources.web"
        }
    }

    /// The legacy Web account row (`id: 'legacy'`): its name, status and tone,
    /// or `None` when no Web session is configured.
    fn claude_web_account(&self) -> Option<(String, SharedString, Rgba)> {
        let stored = self.settings_panel.limits.presence.get("claudeWebCookie").copied().unwrap_or(false);
        if !stored && !credential_env_present("claude", "claudeWebCookie") {
            return None;
        }
        let reading = self.local_limit_readings("claude").into_iter().find(|r| r.source == "web");
        let name = reading
            .and_then(|r| {
                [&r.account_email, &r.account_name].into_iter().find(|v| !v.trim().is_empty()).map(|v| {
                    if self.limits.prefs.mask_emails && v.contains('@') {
                        crate::views::limits::present::mask_email_address(v)
                    } else {
                        v.trim().to_string()
                    }
                })
            })
            .unwrap_or_else(|| provider_settings_label("claude").to_string());
        let (status, tone) = match reading {
            Some(r) if r.status == LimitStatus::Unauthorized => (t("settings.slots.invalidCookie"), theme::red()),
            Some(r) => options::slot_status(r, true),
            None if self.limits.probing > 0 => (t("settings.slots.checking"), theme::muted()),
            None => (t("settings.slots.unavailable"), theme::muted()),
        };
        Some((name, status, tone))
    }

    /// One credential field: label and status, a masked input, Save / Clear.
    fn render_credential_field(&self, provider: &'static str, key: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let state = &self.settings_panel.limits;
        let stored = state.presence.get(key).copied().unwrap_or(false);
        let busy = state.busy == Some(key);
        let leaf = capitalized(&field_leaf(provider, key));
        let status = self.api_key_account_status_text(provider, key);
        let linked = status == t_or(&format!("settings.{provider}.statusSet"), "plugins.credentials.status.configured")
            || status == t_or(&format!("settings.{provider}.statusEnv"), "plugins.credentials.status.configured");
        let button = |id: String, label: SharedString, primary: bool| {
            div()
                .id(SharedString::from(id))
                .test_support()
                .flex_none()
                .px(px(9.))
                .py(px(4.))
                .border_1()
                .rounded(px(6.))
                .text_size(theme::ts(10.))
                .cursor_pointer()
                .map(|el| {
                    if primary {
                        el.border_color(alpha(theme::accent_rgb(), 0.4))
                            .bg(alpha(theme::accent_rgb(), 0.14))
                            .text_color(theme::accent())
                    } else {
                        el.border_color(theme::line()).text_color(theme::muted())
                    }
                })
                .hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
                .when(busy, |el| el.opacity(0.5))
                .child(label)
        };
        let save_label = t_or(&format!("settings.{provider}.save{leaf}"), "settings.common.save");
        let clear_label = t_or(&format!("settings.{provider}.clear{leaf}"), "devices.remove");
        // A "saved, not yet confirmed" notice retires once a reading newer
        // than the save arrives (`untilChecked`, A:19256–19262).
        let confirmed = state.pending.get(key).is_some_and(|since| {
            self.local_limit_readings(provider).iter().any(|r| r.updated_at_ms().is_some_and(|at| at >= *since))
        });
        let message = state.messages.get(key).cloned().filter(|(_, failed)| *failed || !confirmed);
        div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(theme::ts(10.5))
                    .text_color(theme::text())
                    .child(div().min_w_0().truncate().child(field_label(provider, key)))
                    .child(
                        div()
                            .flex_none()
                            .text_size(theme::ts(9.5))
                            .text_color(if linked { theme::success() } else { theme::muted() })
                            .child(status),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(4.))
                            .border_1()
                            .border_color(theme::line())
                            .rounded(px(6.))
                            .bg(alpha(theme::sunken_rgb(), 0.48))
                            .text_size(theme::ts(11.))
                            .children(state.inputs.get(key).map(|input| {
                                Input::new(input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(theme::ts(11.))
                                    .h(px(16.))
                                    .px_0()
                                    .py_0()
                            })),
                    )
                    .child(button(format!("limit-credential-save-{key}"), save_label, true).when(!busy, |el| {
                        el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.save_limit_credential(provider, key, window, cx)
                        }))
                    }))
                    .when(stored, |el| {
                        el.child(button(format!("limit-credential-clear-{key}"), clear_label, false).when(
                            !busy,
                            |el| {
                                el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.write_limit_credential(provider, key, None, window, cx)
                                }))
                            },
                        ))
                    }),
            )
            .children(message.map(|(text, failed)| {
                div()
                    .text_size(theme::ts(9.5))
                    .line_height(relative(1.4))
                    .text_color(if failed { theme::red() } else { theme::muted() })
                    .child(text)
            }))
            .into_any_element()
    }

    /// Open / close a provider's options; creates its credential inputs.
    fn toggle_limit_provider_options(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let opening = self.settings_panel.limits.expanded != Some(id);
        self.settings_panel.limits.expanded = opening.then_some(id);
        if id != "antigravity" {
            self.settings_panel.limits.antigravity_pending = None;
        }
        if opening {
            self.prepare_limit_account_panel(id, cx);
            if id == "claude" && self.settings_panel.limits.presence.get("claudeWebCookie").copied().unwrap_or(false) {
                self.load_claude_organizations(cx);
            }
            let registry = limits_registry();
            for key in registry.get(id).map(credential_fields).unwrap_or_default() {
                if self.settings_panel.limits.inputs.contains_key(key) {
                    continue;
                }
                let placeholder = t_or(&format!("settings.{id}.{}Placeholder", field_leaf(id, key)), "");
                let input = cx.new(|cx| {
                    let state = InputState::new(window, cx).masked(true);
                    if placeholder.is_empty() { state } else { state.placeholder(placeholder) }
                });
                let sub = cx.subscribe(&input, move |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        this.settings_panel.limits.messages.remove(key);
                        cx.notify();
                    }
                });
                self.settings_panel.limits._subscriptions.push(sub);
                self.settings_panel.limits.inputs.insert(key, input);
            }
        }
        cx.notify();
    }

    /// `saveAccountCredential` (`app.js:14507–14560`) over main's
    /// `saveCredential` (`electron/limits/credentialCommands.js:107–231`):
    /// the draft (`draftFor`: required / invalid format), Claude's
    /// organization discovery, the save-time probe, and only then the store.
    fn save_limit_credential(
        &mut self,
        provider: &'static str,
        key: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(input) = self.settings_panel.limits.inputs.get(key) else { return };
        let raw = input.read(cx).value().to_string();
        let name = provider_settings_label(provider).to_string();
        let form = slots::form(provider);
        let message_key = |kind: &str, fallback: &str| {
            form.and_then(|f| f["messages"][kind].as_str()).map(str::to_string).unwrap_or_else(|| fallback.to_string())
        };
        let refuse = |this: &mut Self, text: SharedString, cx: &mut Context<Self>| {
            this.settings_panel.limits.messages.insert(key, (text, true));
            cx.notify();
        };
        let value = match tm_limits::accounts::normalize_account_field(key, &raw) {
            Ok(v) if raw.trim().is_empty() || !v.trim().is_empty() => v.trim().to_string(),
            _ => {
                let text = t_with(
                    &message_key("invalidFormat", "settings.common.credentialInvalidFormat"),
                    &[("provider", &name)],
                );
                return refuse(self, text, cx);
            }
        };
        if value.is_empty() {
            let text = t_with(&message_key("required", "settings.common.credentialRequired"), &[("provider", &name)]);
            return refuse(self, text, cx);
        }
        let Some(path) = credential_path(provider, key) else { return };
        let selection_key = form.and_then(|f| f["discover"]["selection"].as_str()).map(str::to_string);
        let selection = selection_key
            .as_ref()
            .map(|_| {
                let draft = self.settings_panel.limits.claude_org.clone();
                if draft.is_empty() {
                    self.settings
                        .limits_provider_settings
                        .get("claudeWebOrganizationId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string()
                } else {
                    draft
                }
            })
            .unwrap_or_default();
        let discover = form.is_some_and(|f| f["discover"]["fn"] == "listClaudeWebOrganizations");
        let base = self.settings.limits_config().settings;
        let rejected_key = message_key("rejected", "settings.common.credentialRejected");
        self.settings_panel.limits.busy = Some(key);
        self.settings_panel.limits.messages.remove(key);
        let checked_since = chrono::Utc::now().timestamp_millis();
        cx.notify();
        enum Outcome {
            Saved { status: String, selection: String },
            SelectionRequired,
            Rejected,
            Failed(String),
        }
        cx.spawn_in(window, async move |this, cx| {
            let (outcome, choices) = cx
                .background_executor()
                .spawn(async move {
                    let mut candidate = value;
                    let mut selection = selection;
                    let mut choices = Vec::new();
                    if discover {
                        let renewed = std::cell::RefCell::new(String::new());
                        let ctx = credential_store::probe_context();
                        let on_renewed = |_: &str, next: &str| {
                            *renewed.borrow_mut() = next.to_string();
                            true
                        };
                        match tm_limits::providers::claude::list_claude_web_organizations(&ctx, &candidate, &on_renewed)
                        {
                            Err(e)
                                if !tm_limits::credentials::credential_verdict(e.provider_status().as_str())
                                    .saves() =>
                            {
                                return (Outcome::Rejected, choices);
                            }
                            Err(_) => {}
                            Ok(found) => choices = found,
                        }
                        if !choices.is_empty() {
                            if choices.len() == 1 && selection.is_empty() {
                                selection = choices[0].id.clone();
                            }
                            if !choices.iter().any(|c| c.id == selection) {
                                return (Outcome::SelectionRequired, choices);
                            }
                        }
                        let renewed = renewed.into_inner();
                        if !renewed.is_empty() {
                            candidate =
                                tm_limits::accounts::normalize_account_field(key, &renewed).unwrap_or(candidate);
                        }
                    }
                    let Some(entry) = limits_registry().get(provider) else {
                        return (Outcome::Failed(String::new()), choices);
                    };
                    let mut draft = tm_limits::account_slots::Values::new();
                    draft.insert(key.to_string(), candidate.clone());
                    if discover {
                        draft.insert("claudeWebOrganizationId".into(), selection.clone());
                    }
                    let probe = credential_store::probe_draft(entry, &base, &draft);
                    if !probe.verdict().saves() {
                        return (Outcome::Rejected, choices);
                    }
                    let Some(store) = credential_store() else {
                        return (Outcome::Failed("no credential store".into()), choices);
                    };
                    match store.write(&path, &tm_limits::credentials::Secret::new(candidate)) {
                        Ok(_) => (Outcome::Saved { status: probe.status, selection }, choices),
                        Err(error) => (Outcome::Failed(error.to_string()), choices),
                    }
                })
                .await;
            let _ = this.update_in(cx, |this, window, cx| {
                let state = &mut this.settings_panel.limits;
                state.busy = None;
                if !choices.is_empty() {
                    state.claude_choices = choices;
                }
                match outcome {
                    Outcome::Saved { status, selection } => {
                        state.presence.insert(key, true);
                        state.pending.insert(key, checked_since);
                        if let Some(input) = state.inputs.get(key).cloned() {
                            input.update(cx, |s, cx| s.set_value("", window, cx));
                        }
                        // `indeterminate`: saved; the next reading confirms it.
                        let verdict = tm_limits::credentials::credential_verdict(&status);
                        if verdict == tm_limits::credentials::CredentialVerdict::Indeterminate {
                            let throttled = status == "rateLimited" || status == "sourceRateLimited";
                            let note = t_with(
                                if throttled {
                                    "settings.common.credentialSavedRateLimited"
                                } else {
                                    "settings.common.credentialSavedUnconfirmed"
                                },
                                &[("provider", &name)],
                            );
                            state.messages.insert(key, (note, false));
                        }
                        if let Some(selection_key) = selection_key.filter(|_| !selection.is_empty()) {
                            state.claude_org.clear();
                            this.set_limit_setting(&selection_key, Value::String(selection), false, cx);
                        }
                        if !this.enabled_limit_ids().contains(&provider) || !this.settings.limits_enabled {
                            this.activate_limit_provider(provider);
                        }
                        this.refresh_limit_provider(provider, "credential-save");
                    }
                    Outcome::SelectionRequired => {
                        state.messages.insert(key, (t("settings.claude.organizationRequired"), false));
                    }
                    Outcome::Rejected => {
                        state.messages.insert(key, (t_with(&rejected_key, &[("provider", &name)]), true));
                    }
                    Outcome::Failed(error) => {
                        let message = t_or(&format!("settings.{provider}.saveFailed"), "settings.claude.saveFailed");
                        let error = if error.is_empty() { t("settings.common.error").to_string() } else { error };
                        state.messages.insert(key, (message.replace("{message}", &error).into(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `loadClaudeOrganizationChoices` (`providerOwners/claude.js:41–60`) over
    /// main's `listOrganizationChoices` (`credentialCommands.js:249–262`):
    /// the stored session's organizations, for the select.
    fn load_claude_organizations(&mut self, cx: &mut Context<Self>) {
        let selected = self
            .settings
            .limits_provider_settings
            .get("claudeWebOrganizationId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let store = credential_store()?;
                    let path = credential_path("claude", "claudeWebCookie")?;
                    let cookie = store.read(&path).ok().flatten()?;
                    let ctx = credential_store::probe_context();
                    let on_renewed = |_: &str, _: &str| false;
                    Some(tm_limits::providers::claude::list_claude_web_organizations(
                        &ctx,
                        cookie.expose(),
                        &on_renewed,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some(result) = result else { return };
                let state = &mut this.settings_panel.limits;
                match result {
                    Ok(choices) => {
                        let available = choices.iter().any(|c| c.id == selected);
                        if !available && (!selected.is_empty() || choices.len() > 1) {
                            let key = if selected.is_empty() {
                                "settings.claude.organizationSelect"
                            } else {
                                "settings.claude.organizationUnavailable"
                            };
                            state.messages.insert("claudeWebCookie", (t(key), false));
                        }
                        state.claude_choices = choices;
                    }
                    Err(_) => {
                        state.messages.insert("claudeWebCookie", (t("settings.claude.organizationLoadFailed"), false));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `#claudeWebOrganizationRow` (H, `renderClaudeOrganizationChoices`):
    /// shown once organizations are known; with a stored session and an
    /// empty cookie field a pick saves at once (`saveAccountFormSetting`,
    /// `app.js:14583–14592`).
    fn render_claude_organization(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let state = &self.settings_panel.limits;
        if state.claude_choices.is_empty() {
            return None;
        }
        let stored = self
            .settings
            .limits_provider_settings
            .get("claudeWebOrganizationId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let selected = if !state.claude_org.is_empty() { state.claude_org.clone() } else { stored.clone() };
        let value = if state.claude_choices.iter().any(|c| c.id == selected) {
            selected
        } else if selected.is_empty() && state.claude_choices.len() == 1 {
            state.claude_choices[0].id.clone()
        } else {
            String::new()
        };
        let mut options: Vec<(String, SharedString)> = vec![(String::new(), t("settings.claude.organizationChoose"))];
        options.extend(state.claude_choices.iter().map(|c| {
            let plan = {
                let mut chars = c.plan.chars();
                chars.next().map(|f| f.to_uppercase().chain(chars).collect::<String>()).unwrap_or_default()
            };
            let name = if c.name.is_empty() { c.id.clone() } else { c.name.clone() };
            let label = [name, plan].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
            (c.id.clone(), SharedString::from(label))
        }));
        let pick: slots::PickFn = std::rc::Rc::new(move |this, value, window, cx| {
            let typed = this
                .settings_panel
                .limits
                .inputs
                .get("claudeWebCookie")
                .is_some_and(|i| !i.read(cx).value().trim().is_empty());
            let stored = this.settings_panel.limits.presence.get("claudeWebCookie").copied().unwrap_or(false);
            this.settings_panel.limits.claude_org = value.to_string();
            if !value.is_empty() && stored && !typed {
                this.settings_panel.limits.claude_org.clear();
                this.settings_panel.limits.messages.remove("claudeWebCookie");
                this.set_limit_setting("claudeWebOrganizationId", Value::String(value.to_string()), true, cx);
                this.refresh_limit_provider("claude", "settings-change");
            }
            let _ = window;
            cx.notify();
        });
        Some(self.editor_row(
            t("settings.claude.organization"),
            slots::dyn_select(self, "limit-claude-organization".into(), &value, options, pick, cx),
        ))
    }

    /// Write (or remove, with `None`) one credential in the rewrite's own
    /// store on a background thread, then refresh that provider.
    fn write_limit_credential(
        &mut self,
        provider: &'static str,
        key: &'static str,
        value: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = credential_path(provider, key) else { return };
        if let Some(input) = self.settings_panel.limits.inputs.get(key).cloned() {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.settings_panel.limits.busy = Some(key);
        self.settings_panel.limits.messages.remove(key);
        let saving = value.is_some();
        if !saving {
            // `clearAccountCredential`: no pending check, no organizations.
            self.settings_panel.limits.pending.remove(key);
            if provider == "claude" {
                self.settings_panel.limits.claude_choices.clear();
                self.settings_panel.limits.claude_org.clear();
            }
        }
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let store = credential_store().ok_or_else(|| anyhow::anyhow!("no credential store"))?;
                    match value {
                        Some(value) => store.write(&path, &tm_limits::credentials::Secret::new(value)).map(|_| true),
                        None => store.remove(&path).map(|_| false),
                    }
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let state = &mut this.settings_panel.limits;
                state.busy = None;
                match result {
                    Ok(stored) => {
                        state.presence.insert(key, stored);
                        this.refresh_limit_provider(
                            provider,
                            if saving { "credential-save" } else { "credential-edit" },
                        );
                    }
                    Err(error) => {
                        // The error names the store, never the value.
                        let message = t_or(&format!("settings.{provider}.saveFailed"), "settings.claude.saveFailed");
                        let text = message.replace("{message}", &error.to_string());
                        state.messages.insert(key, (text.into(), true));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `onLimitProviderToggle`: enabling appends to the order, disabling
    /// drops the provider from it.
    fn set_limit_provider_enabled(&mut self, id: &'static str, on: bool, cx: &mut Context<Self>) {
        let mut list: Vec<String> = self.enabled_limit_ids().into_iter().map(String::from).collect();
        list.retain(|p| p != id);
        if on {
            list.push(id.into());
        }
        if self.settings_panel.limits.expanded == Some(id) && !on {
            self.settings_panel.limits.expanded = None;
        }
        self.settings.limit_providers = Some(list);
        self.save_settings();
        self.reconfigure_limits();
        cx.notify();
    }

    /// Move an enabled provider to `target` within the enabled order.
    fn reorder_limit_provider(&mut self, id: &str, target: usize, cx: &mut Context<Self>) {
        let mut list: Vec<String> = self.enabled_limit_ids().into_iter().map(String::from).collect();
        let Some(from) = list.iter().position(|p| p == id) else { return };
        let target = target.min(list.len().saturating_sub(1));
        if from == target {
            return;
        }
        let item = list.remove(from);
        list.insert(target, item);
        self.settings.limit_providers = Some(list);
        self.save_settings();
        self.reconfigure_limits();
        cx.notify();
    }

    /// Updates card: `#limitsRefreshInput` and Refresh now.
    fn render_limits_updates(&mut self, cx: &mut Context<Self>) -> Div {
        let value = if self.settings.limits_refresh_mode == "adaptive" {
            "adaptive".to_string()
        } else {
            self.settings.limits_refresh_ms.to_string()
        };
        let default = tm_core::limits::model::DEFAULT_LIMITS_REFRESH_MS;
        let changed = value != default.to_string();
        let reset: Option<(&'static str, super::controls::OnAct)> = changed.then_some((
            "reset-limits-refresh",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_limits_refresh(&tm_core::limits::model::DEFAULT_LIMITS_REFRESH_MS.to_string(), window, cx)
            }) as super::controls::OnAct,
        ));
        let mut options = vec![
            SelectOption::new("adaptive", t("settings.limits.refreshAdaptive"))
                .described(t("settings.limits.refreshAdaptiveNote")),
        ];
        options.extend(
            LIMIT_REFRESH_VALUES.iter().map(|ms| SelectOption::new(ms.to_string(), format!("{} min", ms / 60_000))),
        );
        let select = self.render_select(
            "limits-refresh",
            &value,
            options,
            |this, v, w, cx| this.set_limits_refresh(v, w, cx),
            cx,
        );
        let busy = self.limits.probing > 0;
        let refresh_now = div()
            .id("limits-refresh-now")
            .test_support()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(5.))
            .px(px(9.))
            .py(px(4.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(7.))
            .text_size(theme::ts(10.5))
            .text_color(theme::text())
            .cursor_pointer()
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .hover(|s| s.border_color(theme::line_strong()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.refresh_limits();
                cx.notify();
            }))
            .child(
                svg()
                    .path(ui_icon("actions", if busy { "spinner" } else { "refresh" }))
                    .size(px(11.))
                    .text_color(theme::muted()),
            )
            .child(t("settings.common.refresh"));
        page_card()
            .child(group_header(t("settings.limits.refreshGroup")))
            .child(settings_item(item_title(t("settings.limits.refresh"), reset, cx), select, false).mt(px(4.)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .pt(px(4.))
                    .border_t_1()
                    .border_color(theme::row_divider())
                    .child(refresh_now),
            )
    }

    fn set_limits_refresh(&mut self, value: &str, _: &mut Window, cx: &mut Context<Self>) {
        if value == "adaptive" {
            self.settings.limits_refresh_mode = "adaptive".into();
        } else {
            self.settings.limits_refresh_mode = "fixed".into();
            self.settings.limits_refresh_ms =
                tm_core::limits::schedule::normalize_limits_refresh_ms(value.parse().ok());
        }
        self.save_settings();
        self.reconfigure_limits();
        cx.notify();
    }

    /// Display card: Bars show (`showLimitUsed`).
    fn render_limits_display(&mut self, cx: &mut Context<Self>) -> Div {
        let used = self.settings.show_limit_used;
        let reset: Option<(&'static str, super::controls::OnAct)> = used.then_some((
            "reset-show-limit-used",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_show_limit_used(false, cx)
            }) as super::controls::OnAct,
        ));
        let options = vec![
            SelectOption::new("remaining", t("settings.limits.barsRemaining")),
            SelectOption::new("used", t("settings.limits.barsUsed")),
        ];
        let control = inline_options(
            "show-limit-used",
            if used { "used" } else { "remaining" },
            options,
            |this, value, _, cx| this.set_show_limit_used(value == "used", cx),
            cx,
        );
        let source = self.limit_flag("showLimitSource");
        let source_reset: Option<(&'static str, super::controls::OnAct)> = source.then_some((
            "reset-show-limit-source",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_limit_setting("showLimitSource", serde_json::Value::Bool(false), false, cx)
            }) as super::controls::OnAct,
        ));
        let mask = self.limit_flag("maskLimitAccountEmails");
        let source_switch =
            switch("show-limit-source", source, false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_limit_setting("showLimitSource", serde_json::Value::Bool(!source), false, cx)
            }));
        let mask_switch = switch("mask-limit-account-emails", mask, false).on_click(cx.listener(
            move |this, _: &ClickEvent, _, cx| {
                this.set_limit_setting("maskLimitAccountEmails", serde_json::Value::Bool(!mask), false, cx)
            },
        ));
        page_card()
            .child(group_header(t("settings.limits.displayGroup")))
            .child(
                settings_item(item_title(t("settings.limits.showSource"), source_reset, cx), source_switch, false)
                    .mt(px(4.)),
            )
            .child(settings_item(item_title(t("settings.limits.maskAccountEmails"), None, cx), mask_switch, true))
            .child(settings_item(item_title(t("settings.limits.barsShow"), reset, cx), control, true))
    }

    fn set_show_limit_used(&mut self, used: bool, cx: &mut Context<Self>) {
        self.settings.show_limit_used = used;
        self.save_settings();
        cx.notify();
    }
}
