//! The hand-built Limits account panels (upstream `index.html:1039–1390`
//! and `limits/providerOwners/{opencode,cursor,mimo,minimax,thirdparty}.js`):
//!
//! - MiniMax keys (`minimaxApiKeys.js`): billing type, API region, API key;
//!   stored as `minimaxApiProfiles` at `providers.minimax.profiles`.
//! - OpenCode accounts (`opencode/accountService.js saveProfile`): named
//!   API-key / cookie profiles with the merge confirmation, the automatic
//!   account switch; stored at `providers.opencode.profiles`.
//! - Third-party API accounts (`thirdparty.js`): preset, scope, Base URL,
//!   credentials and the custom endpoint mapping; validated with the
//!   provider's `normalizeThirdPartyProfile`; `providers.thirdparty.profiles`.
//! - Xiaomi MiMo accounts (`mimo.js`): a pasted console Cookie per account;
//!   metadata in `mimoManagedAccounts`, the cookie at
//!   `providers.mimo.accounts.<id>.cookieHeader`.
//! - Cursor (`cursor.js`): the accounts tokscale holds (read only) with the
//!   per-account tracking switch (`cursorDisabledAccountIds`).
//!
//! Not ported: Cursor's manual token save (`auth.runCursorLogin` writes
//! tokscale's own credential file, another tool's login state) and the
//! Keychain switch (the provider has no Keychain lane, see
//! `tm-limits/src/providers/cursor.rs`); upstream probes a draft before
//! saving it, here the next refresh checks it.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Map, Value, json};
use tm_core::limits::util::hash_key;
use tm_core::limits::{LimitProvider, LimitStatus};

use super::super::controls::{item_title, note, settings_item, switch};
use super::limits_registry;
use super::options::{account_row, action_button, slot_status, status_cell};
use super::slots::{PickFn, dyn_select, field_box};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::views::limits::credential_store as store;

/// A row button's handler.
type RowAction = Rc<dyn Fn(&mut TokenMonitor, &mut Context<TokenMonitor>)>;

/// One saved profile, without secrets.
#[derive(Debug, Clone, Default)]
pub(crate) struct ProfileRow {
    /// The profile's key (MiniMax id, OpenCode / third-party name).
    pub id: String,
    pub enabled: bool,
    /// The key its readings carry, when it can be derived.
    pub account_key: String,
    /// Billing mode / adapter / credential kinds.
    pub detail: String,
    pub kinds: Vec<&'static str>,
}

/// A hand-built panel's state.
#[derive(Default)]
pub(crate) struct ProfilesPanel {
    pub(crate) loaded: bool,
    pub(crate) rows: Vec<ProfileRow>,
    add_open: bool,
    inputs: HashMap<&'static str, Entity<InputState>>,
    selects: HashMap<&'static str, String>,
    message: Option<(SharedString, bool)>,
    busy: bool,
    confirm_delete: Option<String>,
    /// OpenCode: the existing account a second credential would join.
    merge_into: Option<String>,
}

fn s(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string()
}

/// The public rows of a provider's stored profile map.
fn profile_rows(provider: &str, profiles: &Map<String, Value>) -> Vec<ProfileRow> {
    profiles
        .iter()
        .map(|(id, p)| {
            let enabled = p.get("enabled") != Some(&Value::Bool(false));
            match provider {
                "minimax" => ProfileRow {
                    id: id.clone(),
                    enabled,
                    account_key: hash_key(&["minimax", &s(p, "apiKey")]),
                    detail: s(p, "billingMode"),
                    kinds: vec!["api"],
                },
                "opencode" => {
                    let mut kinds = Vec::new();
                    if !s(p, "apiKey").is_empty() {
                        kinds.push("api");
                    }
                    if !s(p, "cookie").is_empty() {
                        kinds.push("cookie");
                    }
                    if p.get("useAmbientKey") == Some(&Value::Bool(true)) {
                        kinds.push("ambient");
                    }
                    ProfileRow {
                        id: id.clone(),
                        enabled: p.get("enabled") == Some(&Value::Bool(true)),
                        kinds,
                        ..Default::default()
                    }
                }
                _ => ProfileRow {
                    id: id.clone(),
                    enabled,
                    account_key: tm_limits::providers::thirdparty::third_party_account_key(id, p),
                    detail: s(p, "adapter"),
                    kinds: Vec::new(),
                },
            }
        })
        .collect()
}

/// `settings.thirdparty.invalidName`: 1–64 letters, numbers, spaces,
/// periods, underscores or hyphens.
fn valid_profile_name(name: &str) -> bool {
    let n = name.chars().count();
    (1..=64).contains(&n) && name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
}

/// Which inputs a hand-built add form needs.
fn panel_inputs(provider: &str) -> Vec<(&'static str, bool, &'static str)> {
    // (key, secret, placeholder key)
    match provider {
        "minimax" => vec![("apiKey", true, "settings.minimax.apiKeyPlaceholder")],
        "opencode" => vec![
            ("name", false, "settings.opencode.profileNamePlaceholder"),
            ("apiKey", true, "settings.opencode.apiKeyPlaceholder"),
            ("cookie", true, "settings.opencode.cookiePlaceholder"),
        ],
        "mimo" => vec![("cookie", true, "settings.mimo.cookiePlaceholder")],
        _ => vec![
            ("name", false, "settings.thirdparty.profileNamePlaceholder"),
            ("baseUrl", false, "settings.thirdparty.baseUrlPlaceholder"),
            ("accessToken", true, "settings.thirdparty.accessTokenPlaceholder"),
            ("refreshToken", true, "settings.thirdparty.refreshTokenPlaceholder"),
            ("userId", false, "settings.thirdparty.userIdPlaceholder"),
            ("apiKey", true, "settings.thirdparty.apiKeyPlaceholder"),
            ("endpointPath", false, "settings.thirdparty.endpointPathPlaceholder"),
            ("remainingPath", false, "settings.thirdparty.remainingPathPlaceholder"),
            ("usedPath", false, "settings.thirdparty.usedPathPlaceholder"),
            ("totalPath", false, "settings.thirdparty.totalPathPlaceholder"),
            ("divisor", false, ""),
            ("currency", false, "settings.thirdparty.currencyPlaceholder"),
        ],
    }
}

fn panel_selects(provider: &str) -> Vec<(&'static str, &'static str)> {
    match provider {
        "minimax" => vec![("billingMode", "token-plan"), ("apiRegion", "auto")],
        "opencode" => vec![("kind", "api")],
        "thirdparty" => vec![("platform", "newapi"), ("mode", "account"), ("authMode", "bearer")],
        _ => Vec::new(),
    }
}

/// The panel's account list frame.
fn list_frame(id: &str, rows: Vec<AnyElement>, empty: Option<SharedString>) -> AnyElement {
    if rows.is_empty() && empty.is_none() {
        return div().into_any_element();
    }
    div()
        .id(SharedString::from(format!("limit-accounts-{id}")))
        .flex()
        .flex_col()
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.13))
        .rounded(px(8.))
        .when(rows.is_empty(), |el| el.children(empty.map(|e| div().px(px(10.)).py(px(10.)).child(note(e)))))
        .children(rows)
        .into_any_element()
}

/// `.opencode-add-summary`: the `+ Add account` disclosure.
fn add_toggle(id: SharedString, label: SharedString, open: bool) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap(px(6.))
        .py(px(6.))
        .text_size(theme::ts(11.))
        .text_color(if open { theme::text() } else { theme::muted() })
        .cursor_pointer()
        .hover(|s| s.text_color(theme::text()))
        .child(svg().path(ui_icon("actions", "plus")).size(px(12.)).text_color(theme::muted()))
        .child(label)
}

fn steps(lines: Vec<String>) -> Div {
    div().flex().flex_col().text_size(theme::ts(10.)).line_height(relative(1.65)).text_color(theme::muted()).children(
        lines.into_iter().enumerate().map(|(i, line)| {
            div()
                .flex()
                .gap(px(4.))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{}.", i + 1)))
                .child(div().flex_1().min_w_0().child(line))
        }),
    )
}

fn labeled(label: SharedString, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(label))
        .child(control)
}

impl TokenMonitor {
    fn profiles_panel(&self, id: &str) -> Option<&ProfilesPanel> {
        self.settings_panel.limits.panels.profiles.get(id)
    }

    fn profiles_panel_mut(&mut self, id: &'static str) -> &mut ProfilesPanel {
        self.settings_panel.limits.panels.profiles.entry(id).or_default()
    }

    /// Read a provider's stored profiles (rows only).
    pub(super) fn load_profiles(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration().clone()) else { return };
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store()?;
                    let (_, path) = store::profiles_path(id, &decl)?;
                    let map = store
                        .read_json(&path)
                        .ok()
                        .flatten()
                        .and_then(|v| v.into_inner().as_object().cloned())
                        .unwrap_or_default();
                    Some(profile_rows(id, &map))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.loaded = true;
                panel.rows = rows.unwrap_or_default();
                cx.notify();
            });
        })
        .detach();
    }

    /// Edit the stored profile map off the UI thread (an `Err` message key
    /// refuses the edit), then refresh the rows and the provider.
    fn commit_profiles(
        &mut self,
        id: &'static str,
        edit: impl FnOnce(&mut Map<String, Value>) -> Result<(), &'static str> + Send + 'static,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut TokenMonitor, &mut Context<TokenMonitor>) + 'static,
    ) {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration().clone()) else { return };
        self.profiles_panel_mut(id).busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store().ok_or("settings.slots.failed")?;
                    let (_, path) = store::profiles_path(id, &decl).ok_or("settings.slots.failed")?;
                    let mut map = store
                        .read_json(&path)
                        .ok()
                        .flatten()
                        .and_then(|v| v.into_inner().as_object().cloned())
                        .unwrap_or_default();
                    edit(&mut map)?;
                    let written = if map.is_empty() {
                        store.remove(&path).map(|_| ())
                    } else {
                        store
                            .write_json(&path, &tm_limits::credentials::SecretJson::new(Value::Object(map.clone())))
                            .map(|_| ())
                    };
                    written.map_err(|_| "settings.slots.failed")?;
                    Ok(profile_rows(id, &map))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.busy = false;
                match result {
                    Ok(rows) => {
                        panel.rows = rows;
                        panel.message = None;
                        this.reconfigure_limits();
                        this.refresh_limit_provider(id, "profile-save");
                        done(this, cx);
                    }
                    Err(key) => panel.message = Some((t(key), true)),
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Open / close an add form, creating its inputs.
    fn toggle_profile_add(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let open = !self.profiles_panel(id).is_some_and(|p| p.add_open);
        if open && self.profiles_panel(id).is_none_or(|p| p.inputs.is_empty()) {
            let mut inputs = HashMap::new();
            for (key, secret, placeholder) in panel_inputs(id) {
                let placeholder = if placeholder.is_empty() { SharedString::default() } else { t(placeholder) };
                let default = match key {
                    "endpointPath" => Some("/user/balance"),
                    "divisor" => Some("1"),
                    "currency" => Some("USD"),
                    _ => None,
                };
                let input = cx.new(|cx| {
                    let mut state = InputState::new(window, cx);
                    if secret {
                        state = state.masked(true);
                    }
                    if !placeholder.is_empty() {
                        state = state.placeholder(placeholder.clone());
                    }
                    if let Some(v) = default {
                        state = state.default_value(v);
                    }
                    state
                });
                inputs.insert(key, input);
            }
            let panel = self.profiles_panel_mut(id);
            panel.inputs = inputs;
            panel.selects = panel_selects(id).into_iter().map(|(k, v)| (k, v.to_string())).collect();
        }
        let panel = self.profiles_panel_mut(id);
        panel.add_open = open;
        panel.message = None;
        panel.merge_into = None;
        cx.notify();
    }

    fn profile_input(&self, id: &str, key: &str, cx: &App) -> String {
        self.profiles_panel(id)
            .and_then(|p| p.inputs.get(key))
            .map(|i| i.read(cx).value().trim().to_string())
            .unwrap_or_default()
    }

    fn select_value(&self, id: &str, key: &str) -> String {
        self.profiles_panel(id).and_then(|p| p.selects.get(key).cloned()).unwrap_or_default()
    }

    fn clear_inputs(&mut self, id: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        let inputs: Vec<(&'static str, Entity<InputState>)> = self
            .profiles_panel(id)
            .map(|p| p.inputs.iter().map(|(k, v)| (*k, v.clone())).collect())
            .unwrap_or_default();
        for (key, input) in inputs {
            let value = match key {
                "endpointPath" => "/user/balance",
                "divisor" => "1",
                "currency" => "USD",
                _ => "",
            };
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn panel_select(
        &self,
        id: &'static str,
        key: &'static str,
        options: Vec<(&str, &str)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let value = self.select_value(id, key);
        let options: Vec<(String, SharedString)> = options.into_iter().map(|(v, l)| (v.to_string(), t(l))).collect();
        let pick: PickFn = Rc::new(move |this, value, _, cx| {
            this.profiles_panel_mut(id).selects.insert(key, value.to_string());
            cx.notify();
        });
        dyn_select(self, format!("limit-{id}-{key}").into(), &value, options, pick, cx)
    }

    fn panel_input(&self, id: &str, key: &str) -> Div {
        field_box(self.profiles_panel(id).and_then(|p| p.inputs.get(key)))
    }

    fn panel_message(&self, id: &str) -> Option<Div> {
        self.profiles_panel(id).and_then(|p| p.message.clone()).map(|(text, failed)| {
            div()
                .text_size(theme::ts(10.))
                .line_height(relative(1.45))
                .text_color(if failed { theme::red() } else { theme::muted() })
                .child(text)
        })
    }

    fn reading_for_key(&self, provider: &str, key: &str) -> Option<&LimitProvider> {
        (!key.is_empty())
            .then(|| {
                self.limits.summary.providers.iter().find(|p| {
                    p.provider == provider && (p.account_key == key || p.account_key_aliases.iter().any(|a| a == key))
                })
            })
            .flatten()
    }

    /// A profile row: name, detail, status, an enable switch and Delete
    /// (click again to confirm).
    #[allow(clippy::too_many_arguments)]
    fn profile_row(
        &self,
        provider: &'static str,
        row: &ProfileRow,
        name: String,
        detail: String,
        reading: Option<&LimitProvider>,
        toggle: Option<RowAction>,
        remove: RowAction,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (status, tone) = match reading {
            _ if !row.enabled => (t("settings.slots.paused"), theme::muted()),
            Some(r) => slot_status(r, true),
            None if self.limits.probing > 0 => (t("settings.slots.checking"), theme::muted()),
            None => (t("settings.slots.unavailable"), theme::muted()),
        };
        let confirming = self.profiles_panel(provider).and_then(|p| p.confirm_delete.as_ref()) == Some(&row.id);
        let rid = row.id.clone();
        let delete = action_button(
            SharedString::from(format!("limit-{provider}-delete-{}", row.id)),
            t(if confirming { "settings.slots.confirmRemove" } else { "settings.slots.remove" }),
        )
        .text_color(theme::red())
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            let panel = this.profiles_panel_mut(provider);
            if panel.confirm_delete.as_ref() != Some(&rid) {
                panel.confirm_delete = Some(rid.clone());
                cx.notify();
                return;
            }
            panel.confirm_delete = None;
            remove(this, cx);
        }));
        let enabled = row.enabled;
        div()
            .id(SharedString::from(format!("limit-{provider}-row-{}", row.id)))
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
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(theme::ts(11.))
                            .text_color(if enabled { theme::text() } else { theme::muted() })
                            .truncate()
                            .child(name),
                    )
                    .when(!detail.is_empty(), |el| {
                        el.child(div().text_size(theme::ts(9.5)).text_color(theme::muted()).truncate().child(detail))
                    }),
            )
            .child(status_cell(status, tone))
            .children(toggle.map(|toggle| {
                switch(SharedString::from(format!("limit-{provider}-enabled-{}", row.id)), enabled, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| toggle(this, cx)))
            }))
            .child(delete)
            .into_any_element()
    }

    // ----- MiniMax -------------------------------------------------------

    /// `minimaxBillingUrl`.
    fn minimax_billing_url(billing: &str, region: &str) -> String {
        let origin = if region == "cn" { "https://platform.minimaxi.com" } else { "https://platform.minimax.io" };
        format!("{origin}/user-center/payment/{}", if billing == "api" { "balance" } else { "token-plan" })
    }

    pub(super) fn render_minimax_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "minimax";
        let panel = self.profiles_panel(id);
        let rows: Vec<AnyElement> = panel
            .map(|p| p.rows.clone())
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(index, row)| {
                let name =
                    t_with("settings.minimax.accountFallback", &[("number", &(index + 1).to_string())]).to_string();
                let detail = t(if row.detail == "api" {
                    "settings.minimax.billingApi"
                } else {
                    "settings.minimax.billingTokenPlan"
                })
                .to_string();
                let (rid, rid2, enabled) = (row.id.clone(), row.id.clone(), row.enabled);
                self.profile_row(
                    id,
                    row,
                    name,
                    detail,
                    self.reading_for_key(id, &row.account_key),
                    Some(Rc::new(move |this, cx| {
                        let target = rid.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                if let Some(p) = map.get_mut(&target) {
                                    p["enabled"] = json!(!enabled);
                                }
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    })),
                    Rc::new(move |this, cx| {
                        let target = rid2.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                map.remove(&target);
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    }),
                    cx,
                )
            })
            .collect();
        let open = panel.is_some_and(|p| p.add_open);
        let mut body = div().flex().flex_col().gap(px(8.)).child(note(t("settings.minimax.note")));
        body = body.child(list_frame(id, rows, None));
        body =
            body.child(add_toggle("limit-minimax-add".into(), t("settings.thirdparty.addProfile"), open).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_profile_add("minimax", window, cx)),
            ));
        if open {
            let billing = self.select_value(id, "billingMode");
            let region = self.select_value(id, "apiRegion");
            let url = Self::minimax_billing_url(&billing, &region);
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div().flex().child(
                            action_button("limit-minimax-open", t("settings.minimax.openBrowser"))
                                .on_click(move |_, _, cx| cx.open_url(&url)),
                        ),
                    )
                    .child(self.editor_row(
                        t("settings.minimax.billingMode"),
                        self.panel_select(
                            id,
                            "billingMode",
                            vec![
                                ("token-plan", "settings.minimax.billingTokenPlan"),
                                ("api", "settings.minimax.billingApi"),
                            ],
                            cx,
                        ),
                    ))
                    .child(self.editor_row(
                        t("settings.minimax.apiRegion"),
                        self.panel_select(
                            id,
                            "apiRegion",
                            vec![
                                ("auto", "settings.minimax.regionAuto"),
                                ("cn", "settings.minimax.regionCn"),
                                ("intl", "settings.minimax.regionIntl"),
                            ],
                            cx,
                        ),
                    ))
                    .child(labeled(
                        t("settings.limits.capability.apiKey"),
                        div().flex().child(self.panel_input(id, "apiKey")),
                    ))
                    .child(
                        div().flex().child(
                            action_button("limit-minimax-save", t("settings.minimax.saveApiKey"))
                                .text_color(theme::accent())
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| this.save_minimax_key(window, cx)),
                                ),
                        ),
                    ),
            );
        }
        body.children(self.panel_message(id)).into_any_element()
    }

    /// `minimaxApiKeys.addKey`: one profile per key (re-saving a key
    /// updates its billing type and region).
    fn save_minimax_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = "minimax";
        let key = self.profile_input(id, "apiKey", cx);
        if key.is_empty() {
            self.profiles_panel_mut(id).message = Some((t("settings.common.credentialRequired"), true));
            cx.notify();
            return;
        }
        let billing =
            tm_limits::providers::minimax::normalize_billing_mode(&self.select_value(id, "billingMode")).to_string();
        let region = tm_limits::providers::minimax::normalize_region_setting(&self.select_value(id, "apiRegion"));
        self.clear_inputs(id, window, cx);
        let activate = !self.enabled_limit_ids().contains(&id);
        self.commit_profiles(
            id,
            move |map| {
                let existing = map.iter().find(|(_, p)| s(p, "apiKey") == key).map(|(k, _)| k.clone());
                let pid = existing.unwrap_or_else(store::random_id);
                map.insert(pid, json!({ "apiKey": key, "enabled": true, "billingMode": billing, "apiRegion": region }));
                Ok(())
            },
            cx,
            move |this, cx| {
                this.profiles_panel_mut(id).add_open = false;
                if activate {
                    this.activate_limit_provider(id);
                }
                cx.notify();
            },
        );
    }

    /// A saved credential turns collection on for its provider
    /// (`providerSelectionIncluding`, `limitsEnabled: true`).
    pub(super) fn activate_limit_provider(&mut self, id: &'static str) {
        let mut list: Vec<String> = self.enabled_limit_ids().into_iter().map(String::from).collect();
        if !list.iter().any(|p| p == id) {
            list.push(id.into());
        }
        self.settings.limit_providers = Some(list);
        self.settings.limits_enabled = true;
        self.save_settings();
        self.reconfigure_limits();
    }

    // ----- OpenCode ------------------------------------------------------

    pub(super) fn render_opencode_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "opencode";
        let panel = self.profiles_panel(id);
        let readings = self.local_limit_readings(id);
        let rows: Vec<AnyElement> = panel
            .map(|p| p.rows.clone())
            .unwrap_or_default()
            .iter()
            .map(|row| {
                let detail = row
                    .kinds
                    .iter()
                    .map(|k| {
                        t(match *k {
                            "api" => "settings.opencode.kindApi",
                            "cookie" => "settings.opencode.kindCookie",
                            _ => "settings.opencode.ambientDetail",
                        })
                        .to_string()
                    })
                    .collect::<Vec<_>>()
                    .join(" + ");
                let reading = readings.iter().copied().find(|r| r.account_name == row.id || r.account_label == row.id);
                let (rid, rid2, enabled) = (row.id.clone(), row.id.clone(), row.enabled);
                self.profile_row(
                    id,
                    row,
                    row.id.clone(),
                    detail,
                    reading,
                    Some(Rc::new(move |this, cx| {
                        let target = rid.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                if let Some(p) = map.get_mut(&target) {
                                    p["enabled"] = json!(!enabled);
                                }
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    })),
                    Rc::new(move |this, cx| {
                        let target = rid2.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                map.remove(&target);
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    }),
                    cx,
                )
            })
            .collect();
        // The automatic account (`opencodeAmbientEnabled`).
        let ambient = self.limit_flag("opencodeAmbientEnabled");
        let ambient_row = settings_item(
            item_title(t("settings.opencode.ambientName"), None, cx),
            switch("limit-opencode-ambient", ambient, false).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.set_limit_setting("opencodeAmbientEnabled", Value::Bool(!ambient), true, cx);
                    this.refresh_limit_provider("opencode", "settings");
                },
            )),
            false,
        );
        let open = panel.is_some_and(|p| p.add_open);
        let empty = Some(t("settings.opencode.emptyList"));
        let mut body = div().flex().flex_col().gap(px(8.)).child(ambient_row).child(list_frame(id, rows, empty));
        body =
            body.child(add_toggle("limit-opencode-add".into(), t("settings.opencode.addProfile"), open).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_profile_add("opencode", window, cx)),
            ));
        if open {
            let kind = self.select_value(id, "kind");
            let merge = panel.and_then(|p| p.merge_into.clone());
            let mut form = div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(note(t("settings.opencode.accountsNote")))
                .child(
                    div().flex().child(
                        action_button("limit-opencode-open", t("settings.opencode.openBrowserKeys"))
                            .on_click(|_, _, cx| cx.open_url("https://opencode.ai/auth")),
                    ),
                )
                .child(self.editor_row(
                    t("settings.opencode.credentialKind"),
                    self.panel_select(
                        id,
                        "kind",
                        vec![("api", "settings.opencode.kindApi"), ("cookie", "settings.opencode.kindCookie")],
                        cx,
                    ),
                ))
                .child(labeled(t("settings.opencode.profileName"), div().flex().child(self.panel_input(id, "name"))));
            if kind == "cookie" {
                form = form
                    .child(steps(vec![
                        format!(
                            "{} opencode.ai/console {}",
                            t("settings.opencode.step1Before"),
                            t("settings.opencode.step1After")
                        ),
                        t("settings.opencode.step2").to_string(),
                        format!(
                            "{} __Host-console_session {}",
                            t("settings.opencode.step3Before"),
                            t("settings.opencode.step3After")
                        ),
                        t("settings.opencode.step4").to_string(),
                    ]))
                    .child(div().flex().child(self.panel_input(id, "cookie")));
            } else {
                form = form
                    .child(note(t("settings.opencode.apiHint")))
                    .child(div().flex().child(self.panel_input(id, "apiKey")));
            }
            let mut actions = div().flex().flex_wrap().gap(px(6.)).child(
                action_button("limit-opencode-save", t("settings.opencode.saveProfile"))
                    .text_color(theme::accent())
                    .on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.save_opencode_profile(false, window, cx)),
                    ),
            );
            if let Some(name) = merge {
                actions = actions.child(
                    action_button("limit-opencode-merge", t_with("settings.opencode.mergeInto", &[("name", &name)]))
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.save_opencode_profile(true, window, cx)
                            }),
                        ),
                );
            }
            body = body.child(form.child(actions));
        }
        body.children(self.panel_message(id)).into_any_element()
    }

    /// `saveProfile(name, raw, kind, { merge })`: a second credential under
    /// an existing name needs the explicit merge.
    fn save_opencode_profile(&mut self, merge: bool, window: &mut Window, cx: &mut Context<Self>) {
        let id = "opencode";
        let name = self.profile_input(id, "name", cx);
        let kind = self.select_value(id, "kind");
        let field = if kind == "cookie" { "cookie" } else { "apiKey" };
        let raw = self.profile_input(id, field, cx);
        let fail = |this: &mut Self, key: &str, cx: &mut Context<Self>| {
            this.profiles_panel_mut(id).message = Some((t(key), true));
            cx.notify();
        };
        if name.is_empty() {
            return fail(self, "settings.opencode.nameRequired", cx);
        }
        if raw.is_empty() {
            return fail(self, "settings.common.credentialRequired", cx);
        }
        let value = if field == "cookie" && !raw.contains('=') { format!("__Host-console_session={raw}") } else { raw };
        // A different credential already saved under this name: confirm.
        let existing = self.profiles_panel(id).and_then(|p| p.rows.iter().find(|r| r.id == name)).cloned();
        let other = if field == "cookie" { "api" } else { "cookie" };
        if let Some(row) = &existing {
            if row.kinds.contains(&if field == "cookie" { "cookie" } else { "api" }) {
                let kind_label =
                    t(if field == "cookie" { "settings.opencode.kindCookie" } else { "settings.opencode.kindApi" });
                self.profiles_panel_mut(id).message =
                    Some((t_with("settings.opencode.credentialConflict", &[("kind", &kind_label)]), true));
                cx.notify();
                return;
            }
            if (row.kinds.contains(&other) || row.kinds.contains(&"ambient")) && !merge {
                self.profiles_panel_mut(id).merge_into = Some(name);
                cx.notify();
                return;
            }
        }
        self.clear_inputs(id, window, cx);
        let activate = !self.enabled_limit_ids().contains(&id);
        self.commit_profiles(
            id,
            move |map| {
                let entry = map.entry(name).or_insert_with(|| json!({ "enabled": true }));
                entry[field] = json!(value);
                entry["enabled"] = json!(true);
                Ok(())
            },
            cx,
            move |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.add_open = false;
                panel.merge_into = None;
                if activate {
                    this.activate_limit_provider(id);
                }
                cx.notify();
            },
        );
    }

    // ----- Third-party ---------------------------------------------------

    /// `thirdpartyModeHint` text for the preset and scope.
    fn thirdparty_hint(platform: &str, mode: &str) -> &'static str {
        match (platform, mode) {
            ("sub2api", _) => "settings.thirdparty.hintSub2Api",
            ("custom", _) => "settings.thirdparty.hintCustom",
            (_, "token") => "settings.thirdparty.hintNewApiToken",
            _ => "settings.thirdparty.hintNewApiAccount",
        }
    }

    fn thirdparty_adapter(platform: &str, mode: &str) -> &'static str {
        use tm_limits::providers::thirdparty::*;
        match (platform, mode) {
            ("sub2api", _) => SUB2API_ADAPTER,
            ("custom", _) => CUSTOM_BALANCE_ADAPTER,
            (_, "token") => NEWAPI_TOKEN_ADAPTER,
            _ => NEWAPI_ACCOUNT_ADAPTER,
        }
    }

    pub(super) fn render_thirdparty_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "thirdparty";
        let panel = self.profiles_panel(id);
        let rows: Vec<AnyElement> = panel
            .map(|p| p.rows.clone())
            .unwrap_or_default()
            .iter()
            .map(|row| {
                use tm_limits::providers::thirdparty::*;
                let detail = t(match row.detail.as_str() {
                    NEWAPI_ACCOUNT_ADAPTER => "settings.thirdparty.detailNewApiAccount",
                    NEWAPI_TOKEN_ADAPTER => "settings.thirdparty.detailNewApiKey",
                    SUB2API_ADAPTER => "settings.thirdparty.detailSub2Api",
                    _ => "settings.thirdparty.detailCustom",
                })
                .to_string();
                let rid = row.id.clone();
                let rid2 = row.id.clone();
                let enabled = row.enabled;
                self.profile_row(
                    id,
                    row,
                    row.id.clone(),
                    detail,
                    self.reading_for_key(id, &row.account_key),
                    Some(Rc::new(move |this, cx| {
                        let target = rid.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                if let Some(p) = map.get_mut(&target) {
                                    p["enabled"] = json!(!enabled);
                                }
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    })),
                    Rc::new(move |this, cx| {
                        let target = rid2.clone();
                        this.commit_profiles(
                            id,
                            move |map| {
                                map.remove(&target);
                                Ok(())
                            },
                            cx,
                            |_, _| {},
                        );
                    }),
                    cx,
                )
            })
            .collect();
        let open = panel.is_some_and(|p| p.add_open);
        let mut body =
            div().flex().flex_col().gap(px(8.)).child(list_frame(id, rows, Some(t("settings.thirdparty.emptyList"))));
        body =
            body.child(add_toggle("limit-thirdparty-add".into(), t("settings.thirdparty.addProfile"), open).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_profile_add("thirdparty", window, cx)),
            ));
        if open {
            let platform = self.select_value(id, "platform");
            let mode = self.select_value(id, "mode");
            let base = self.profile_input(id, "baseUrl", cx);
            let input = |key: &str, label: &str| labeled(t(label), div().flex().child(self.panel_input(id, key)));
            let mut form =
                div().flex().flex_col().gap(px(8.)).child(note(t("settings.thirdparty.note"))).child(self.editor_row(
                    t("settings.thirdparty.preset"),
                    self.panel_select(
                        id,
                        "platform",
                        vec![
                            ("newapi", "settings.thirdparty.presetNewApi"),
                            ("sub2api", "settings.thirdparty.presetSub2Api"),
                            ("custom", "settings.thirdparty.presetCustom"),
                        ],
                        cx,
                    ),
                ));
            if platform == "newapi" {
                form = form.child(self.editor_row(
                    t("settings.thirdparty.scope"),
                    self.panel_select(
                        id,
                        "mode",
                        vec![
                            ("account", "settings.thirdparty.scopeAccount"),
                            ("token", "settings.thirdparty.scopeApiKey"),
                        ],
                        cx,
                    ),
                ));
            }
            form = form
                .child(note(t(Self::thirdparty_hint(&platform, &mode))))
                .child(input("name", "settings.thirdparty.profileName"))
                .child(input("baseUrl", "settings.thirdparty.baseUrl"));
            if base.to_lowercase().starts_with("http://") {
                form = form.child(note(t("settings.thirdparty.httpWarning")).text_color(theme::yellow()));
            }
            match Self::thirdparty_adapter(&platform, &mode) {
                tm_limits::providers::thirdparty::SUB2API_ADAPTER => {
                    form = form
                        .child(steps(
                            (1..=4).map(|n| t(&format!("settings.thirdparty.sub2ApiStep{n}")).to_string()).collect(),
                        ))
                        .child(input("accessToken", "settings.thirdparty.accessToken"))
                        .child(input("refreshToken", "settings.thirdparty.refreshToken"));
                }
                tm_limits::providers::thirdparty::NEWAPI_ACCOUNT_ADAPTER => {
                    form = form
                        .child(input("accessToken", "settings.thirdparty.accessToken"))
                        .child(input("userId", "settings.thirdparty.userId"));
                }
                tm_limits::providers::thirdparty::NEWAPI_TOKEN_ADAPTER => {
                    form = form.child(input("apiKey", "settings.thirdparty.apiKey"));
                }
                _ => {
                    form = form
                        .child(input("apiKey", "settings.thirdparty.apiKey"))
                        .child(input("endpointPath", "settings.thirdparty.endpointPath"))
                        .child(self.editor_row(
                            t("settings.thirdparty.authMode"),
                            self.panel_select(
                                id,
                                "authMode",
                                vec![
                                    ("bearer", "settings.thirdparty.authBearer"),
                                    ("x-api-key", "settings.thirdparty.authXApiKey"),
                                ],
                                cx,
                            ),
                        ))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .text_size(theme::ts(10.5))
                                .child(t("settings.thirdparty.responseMapping"))
                                .child(
                                    div()
                                        .text_size(theme::ts(9.5))
                                        .text_color(theme::muted())
                                        .child(t("settings.thirdparty.responseMappingHint")),
                                ),
                        )
                        .child(input("remainingPath", "settings.thirdparty.remainingPath"))
                        .child(input("usedPath", "settings.thirdparty.usedPath"))
                        .child(input("totalPath", "settings.thirdparty.totalPath"))
                        .child(input("divisor", "settings.thirdparty.divisor"))
                        .child(input("currency", "settings.thirdparty.currency"));
                }
            }
            form = form.child(
                div().flex().child(
                    action_button("limit-thirdparty-save", t("settings.thirdparty.saveProfile"))
                        .text_color(theme::accent())
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| this.save_thirdparty_profile(window, cx)),
                        ),
                ),
            );
            body = body.child(form);
        }
        body.children(self.panel_message(id)).into_any_element()
    }

    /// `thirdparty.saveProfile`: validated by the provider's own
    /// normalizer; the message names the first missing piece.
    fn save_thirdparty_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use tm_limits::providers::thirdparty::*;
        let id = "thirdparty";
        let name = self.profile_input(id, "name", cx);
        let adapter = Self::thirdparty_adapter(&self.select_value(id, "platform"), &self.select_value(id, "mode"));
        let v = |key: &str| self.profile_input(id, key, cx);
        let mut profile = json!({ "adapter": adapter, "baseUrl": v("baseUrl"), "enabled": true });
        let missing = match adapter {
            NEWAPI_ACCOUNT_ADAPTER => {
                profile["accessToken"] = json!(v("accessToken"));
                profile["userId"] = json!(v("userId"));
                v("accessToken").is_empty().then_some("settings.thirdparty.missingAccessToken")
            }
            NEWAPI_TOKEN_ADAPTER => {
                profile["apiKey"] = json!(v("apiKey"));
                v("apiKey").is_empty().then_some("settings.thirdparty.missingApiKey")
            }
            SUB2API_ADAPTER => {
                profile["accessToken"] = json!(v("accessToken"));
                if !v("refreshToken").is_empty() {
                    profile["refreshToken"] = json!(v("refreshToken"));
                }
                v("accessToken").is_empty().then_some("settings.thirdparty.missingSub2ApiToken")
            }
            _ => {
                for key in ["apiKey", "endpointPath", "remainingPath", "usedPath", "totalPath", "currency"] {
                    profile[key] = json!(v(key));
                }
                profile["authMode"] = json!(self.select_value(id, "authMode"));
                profile["divisor"] = v("divisor").parse::<f64>().map(|d| json!(d)).unwrap_or(json!(v("divisor")));
                v("apiKey").is_empty().then_some("settings.thirdparty.missingApiKey")
            }
        };
        let error = if !valid_profile_name(&name) {
            Some("settings.thirdparty.invalidName")
        } else if missing.is_some() {
            missing
        } else if normalize_profile(&profile).is_none() {
            Some(if v("baseUrl").is_empty() || !v("baseUrl").contains("://") {
                "settings.thirdparty.invalidBaseUrl"
            } else if adapter == CUSTOM_BALANCE_ADAPTER {
                "settings.thirdparty.invalidJsonPath"
            } else {
                "settings.thirdparty.invalidBaseUrl"
            })
        } else {
            None
        };
        if let Some(key) = error {
            self.profiles_panel_mut(id).message = Some((t(key), true));
            cx.notify();
            return;
        }
        self.clear_inputs(id, window, cx);
        let activate = !self.enabled_limit_ids().contains(&id);
        self.commit_profiles(
            id,
            move |map| {
                map.insert(name, profile);
                Ok(())
            },
            cx,
            move |this, cx| {
                this.profiles_panel_mut(id).add_open = false;
                if activate {
                    this.activate_limit_provider(id);
                }
                cx.notify();
            },
        );
    }

    // ----- Xiaomi MiMo ---------------------------------------------------

    /// MiMo's account metadata (`mimoManagedAccounts`).
    fn mimo_accounts(&self) -> Vec<Value> {
        self.settings
            .limits_provider_settings
            .get("mimoManagedAccounts")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    /// Marks the panel loaded (cookies stay in the store).
    pub(super) fn load_mimo_presence(&mut self, cx: &mut Context<Self>) {
        self.profiles_panel_mut("mimo").loaded = true;
        cx.notify();
    }

    fn set_mimo_accounts(&mut self, accounts: Vec<Value>, cx: &mut Context<Self>) {
        self.set_limit_setting("mimoManagedAccounts", Value::Array(accounts), true, cx);
        self.refresh_limit_provider("mimo", "account-toggle");
    }

    pub(super) fn render_mimo_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "mimo";
        let accounts = self.mimo_accounts();
        let rows: Vec<AnyElement> = accounts
            .iter()
            .map(|account| {
                let row = ProfileRow {
                    id: s(account, "id"),
                    enabled: account.get("enabled") != Some(&Value::Bool(false)),
                    account_key: s(account, "accountKey"),
                    ..Default::default()
                };
                let name = Some(s(account, "label"))
                    .filter(|l| !l.is_empty())
                    .unwrap_or_else(|| t("settings.mimo.unnamedAccount").to_string());
                let (rid, rid2, enabled) = (row.id.clone(), row.id.clone(), row.enabled);
                self.profile_row(
                    id,
                    &row,
                    name,
                    String::new(),
                    self.reading_for_key(id, &row.account_key),
                    Some(Rc::new(move |this, cx| {
                        let mut accounts = this.mimo_accounts();
                        for a in accounts.iter_mut().filter(|a| a["id"].as_str() == Some(rid.as_str())) {
                            a["enabled"] = json!(!enabled);
                        }
                        this.set_mimo_accounts(accounts, cx);
                    })),
                    Rc::new(move |this, cx| this.remove_mimo_account(rid2.clone(), cx)),
                    cx,
                )
            })
            .collect();
        let panel = self.profiles_panel(id);
        let open = panel.is_some_and(|p| p.add_open);
        let mut body =
            div().flex().flex_col().gap(px(8.)).child(list_frame(id, rows, Some(t("settings.mimo.emptyList"))));
        body = body.child(
            add_toggle("limit-mimo-add".into(), t("settings.mimo.addAccount"), open)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_profile_add("mimo", window, cx))),
        );
        if open {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .child(
                        div().flex().child(
                            action_button("limit-mimo-open", t("settings.mimo.openConsole"))
                                .on_click(|_, _, cx| cx.open_url("https://platform.xiaomimimo.com/#/console/balance")),
                        ),
                    )
                    .child(steps(vec![
                        t("settings.mimo.step1").to_string(),
                        t("settings.mimo.step2").to_string(),
                        format!("{} balance{}", t("settings.mimo.step3Before"), t("settings.mimo.step3After")),
                        t("settings.mimo.step4").to_string(),
                    ]))
                    .child(div().flex().child(self.panel_input(id, "cookie")))
                    .child(
                        div().flex().child(
                            action_button("limit-mimo-save", t("settings.mimo.saveAccount"))
                                .text_color(theme::accent())
                                .on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| this.save_mimo_account(window, cx)),
                                ),
                        ),
                    ),
            );
        }
        body.children(self.panel_message(id)).into_any_element()
    }

    /// `mimo.addAccount`: the Cookie goes to the store, the account's
    /// public metadata to `mimoManagedAccounts`.
    fn save_mimo_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = "mimo";
        let cookie = tm_limits::providers::mimo::normalize_mimo_cookie_header(&self.profile_input(id, "cookie", cx));
        if cookie.is_empty() {
            self.profiles_panel_mut(id).message = Some((t("settings.common.credentialRequired"), true));
            cx.notify();
            return;
        }
        let account_key = tm_limits::providers::mimo::mimo_account_key(&cookie, "");
        if self.mimo_accounts().iter().any(|a| a["accountKey"].as_str() == Some(account_key.as_str())) {
            self.profiles_panel_mut(id).message = Some((t("settings.slots.duplicate"), true));
            cx.notify();
            return;
        }
        self.clear_inputs(id, window, cx);
        let account_id = store::random_id();
        let path_id = account_id.clone();
        self.profiles_panel_mut(id).busy = true;
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store()?;
                    let path = store::mimo_cookie_path(&path_id)?;
                    store.write(&path, &tm_limits::credentials::Secret::new(cookie)).ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.busy = false;
                if saved.is_none() {
                    panel.message = Some((t("settings.mimo.credentialStorageUnavailable"), true));
                    cx.notify();
                    return;
                }
                panel.add_open = false;
                let mut accounts = this.mimo_accounts();
                accounts.push(json!({ "id": account_id, "accountKey": account_key, "label": "", "enabled": true }));
                if !this.enabled_limit_ids().contains(&id) {
                    this.activate_limit_provider(id);
                }
                this.set_mimo_accounts(accounts, cx);
            });
        })
        .detach();
    }

    fn remove_mimo_account(&mut self, account_id: String, cx: &mut Context<Self>) {
        let mut accounts = self.mimo_accounts();
        accounts.retain(|a| a["id"].as_str() != Some(account_id.as_str()));
        self.set_mimo_accounts(accounts, cx);
        cx.background_spawn(async move {
            if let Some(store) = crate::views::limits::credential_store() {
                let _ = store.remove_account("mimo", &account_id);
            }
        })
        .detach();
    }

    // ----- Cursor --------------------------------------------------------

    pub(super) fn render_cursor_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "cursor";
        let disabled: Vec<String> = self
            .settings
            .limits_provider_settings
            .get("cursorDisabledAccountIds")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let readings = self.local_limit_readings(id);
        let rows: Vec<AnyElement> = readings
            .iter()
            .filter(|r| !r.account_key.is_empty())
            .enumerate()
            .map(|(index, r)| {
                let name = if !r.account_email.is_empty() {
                    if self.limits.prefs.mask_emails {
                        crate::views::limits::present::mask_email_address(&r.account_email)
                    } else {
                        r.account_email.clone()
                    }
                } else if !r.account_label.is_empty() {
                    r.account_label.clone()
                } else {
                    t("settings.cursor.unnamedAccount").to_string()
                };
                let (status, tone) = slot_status(r, r.status != LimitStatus::Disabled);
                account_row(
                    SharedString::from(format!("limit-cursor-account-{index}")),
                    Some(ui_icon("sources", "monitor")),
                    name,
                    r.plan_label.clone(),
                    status,
                    tone,
                )
            })
            .collect();
        let disabled_rows = disabled.iter().map(|account| {
            let account_id = account.clone();
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_h(px(36.))
                .px(px(10.))
                .border_b_1()
                .border_color(theme::row_divider())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::ts(11.))
                        .text_color(theme::muted())
                        .child(account.clone()),
                )
                .child(status_cell(t("settings.cursor.disabled"), theme::muted()))
                .child(switch(SharedString::from(format!("limit-cursor-enable-{account}")), false, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let mut list: Vec<Value> = this
                            .settings
                            .limits_provider_settings
                            .get("cursorDisabledAccountIds")
                            .and_then(Value::as_array)
                            .cloned()
                            .unwrap_or_default();
                        list.retain(|v| v.as_str() != Some(account_id.as_str()));
                        this.set_limit_setting("cursorDisabledAccountIds", Value::Array(list), true, cx);
                        this.refresh_limit_provider("cursor", "account-toggle");
                    }),
                ))
                .into_any_element()
        });
        let mut all: Vec<AnyElement> = rows;
        all.extend(disabled_rows);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(note(t("settings.cursor.accountsNote")))
            .child(list_frame(id, all, Some(t("settings.cursor.empty"))))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn profile_rows_hide_secrets_and_derive_keys() {
        let profiles =
            json!({ "a1": { "apiKey": "sk-cp-1", "enabled": true, "billingMode": "api", "apiRegion": "cn" } });
        let rows = profile_rows("minimax", profiles.as_object().unwrap());
        assert_eq!(rows[0].account_key, hash_key(&["minimax", "sk-cp-1"]));
        assert_eq!(rows[0].detail, "api");
        let profiles = json!({ "work": { "apiKey": "k", "cookie": "c", "enabled": true } });
        assert_eq!(profile_rows("opencode", profiles.as_object().unwrap())[0].kinds, vec!["api", "cookie"]);
        assert!(valid_profile_name("work 1"));
        assert!(!valid_profile_name(""));
        assert!(!valid_profile_name("a/b"));
    }
}
