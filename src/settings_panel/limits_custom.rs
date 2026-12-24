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
//! `tm-limits/src/providers/cursor.rs`). MiniMax keys, MiMo cookies and
//! third-party profiles are checked against the provider before they are
//! stored, as upstream's save commands do.

use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Map, Value, json};
use tm_core::limits::util::hash_key;
use tm_core::limits::{LimitProvider, LimitStatus};

use super::super::controls::{note, switch};
use super::limits_registry;
use super::options::{account_row, action_button, slot_status, status_cell};
use super::slots::{PickFn, dyn_select, field_box};
use super::slots::{account_status, account_status_label};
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
    /// OpenCode: holds the detected key, which no longer resolves
    /// (`ambientStale`, `opencode/accountService.js:253`).
    pub ambient_stale: bool,
}

/// OpenCode's detected account (`hasAmbient`, `ambientKind`,
/// `ambientAccountKey`; `opencode/accountService.js getProfiles`).
#[derive(Debug, Clone, Default)]
pub(crate) struct OpencodeAmbient {
    /// `oauth` (an OpenCode OAuth login) or `file` (the key in auth.json).
    pub kind: &'static str,
    pub account_key: String,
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
    /// The profile read failed (`profileLoadFailed`).
    load_failed: bool,
    /// OpenCode's detected account, when this device has one.
    ambient: Option<OpencodeAmbient>,
    /// MiMo: the MiMo Desktop session's account key (`mimoDetectedAccount`).
    desktop_key: Option<String>,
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
                    ambient_stale: false,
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
                    ambient_stale: false,
                },
            }
        })
        .collect()
}

/// OpenCode's detected login (`getProfiles`: `hasAmbientKey ||
/// ambientKind === 'oauth'`, `ambientStale` per profile;
/// `opencode/accountService.js:240–270`).
fn opencode_ambient(profiles: &Map<String, Value>, rows: &mut [ProfileRow]) -> Option<OpencodeAmbient> {
    use tm_limits::providers::opencode as oc;
    let env: tm_limits::Env = std::env::vars().collect();
    let credentials = oc::read_go_credentials(&env);
    let key = credentials.api_key.clone();
    let identity = if key.is_empty() { String::new() } else { oc::go_api_identity(&key) };
    for row in rows.iter_mut() {
        if let Some(p) = profiles.get(&row.id) {
            row.ambient_stale = p.get("useAmbientKey") == Some(&Value::Bool(true))
                && oc::ambient_key_for(p, &key, &identity).is_empty();
        }
    }
    let has_key = !key.is_empty() && !oc::ambient_key_claimed(Some(profiles), &key, &identity);
    if !has_key && credentials.oauth.is_none() {
        return None;
    }
    Some(OpencodeAmbient {
        kind: if credentials.oauth.is_some() && key.is_empty() { "oauth" } else { "file" },
        account_key: if key.is_empty() { String::new() } else { hash_key(&["opencode", &identity]) },
    })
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

    /// Read a provider's stored profiles (rows only); OpenCode also reads
    /// its detected login (`goApi.readGoCredentials`, read only).
    pub(super) fn load_profiles(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration().clone()) else { return };
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store()?;
                    let (_, path) = store::profiles_path(id, &decl)?;
                    let map = match store.read_json(&path) {
                        Ok(v) => v.and_then(|v| v.into_inner().as_object().cloned()).unwrap_or_default(),
                        Err(_) => return None,
                    };
                    let mut rows = profile_rows(id, &map);
                    let ambient = (id == "opencode").then(|| opencode_ambient(&map, &mut rows)).flatten();
                    Some((rows, ambient))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.loaded = true;
                panel.load_failed = loaded.is_none();
                let (rows, ambient) = loaded.unwrap_or_default();
                panel.rows = rows;
                panel.ambient = ambient;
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
                    let mut rows = profile_rows(id, &map);
                    let ambient = (id == "opencode").then(|| opencode_ambient(&map, &mut rows)).flatten();
                    Ok((rows, ambient))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.busy = false;
                match result {
                    Ok((rows, ambient)) => {
                        panel.rows = rows;
                        panel.ambient = ambient;
                        panel.load_failed = false;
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

    /// The status a profile row shows: `accountStatus` and `statusLabel`
    /// (SP:59–69, 181–190) with the owner's `credentialKind`.
    fn profile_status(
        &self,
        provider: &str,
        enabled: bool,
        reading: Option<&LimitProvider>,
        kind: &'static str,
    ) -> (&'static str, SharedString, Rgba) {
        let provider_enabled = self.enabled_limit_ids().contains(&provider);
        let status = account_status(enabled, reading, provider_enabled, self.limits.probing > 0);
        let (text, tone) = account_status_label(status, kind, reading);
        let source = reading.map(crate::views::limits::present::source_label).unwrap_or_default();
        let text = if status == "connected" && !source.is_empty() { source.into() } else { text };
        (status, text, tone)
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
        status: (&'static str, SharedString, Rgba),
        toggle: Option<RowAction>,
        remove: Option<RowAction>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let (status_id, status, tone) = status;
        let confirming = self.profiles_panel(provider).and_then(|p| p.confirm_delete.as_ref()) == Some(&row.id);
        let rid = row.id.clone();
        let delete = remove.map(|remove| {
            action_button(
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
            }))
        });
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
            .child(super::options::status_cell_id(status_id, status, tone))
            .children(toggle.map(|toggle| {
                switch(SharedString::from(format!("limit-{provider}-enabled-{}", row.id)), enabled, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| toggle(this, cx)))
            }))
            .children(delete)
            .into_any_element()
    }

    /// The account status a hand-built panel puts on its provider row
    /// (`#<id>Status` / `#<id>AccountStatus`).
    pub(super) fn custom_panel_summary(&self, id: &'static str) -> Option<SharedString> {
        let connected = |linked: usize, total: usize| {
            t_with("settings.slots.connectedCount", &[("linked", &linked.to_string()), ("total", &total.to_string())])
        };
        let enabled = self.enabled_limit_ids().contains(&id);
        let probing = self.limits.probing > 0;
        let panel = self.profiles_panel(id);
        match id {
            // `updateMinimaxApiKeysStatus` (`minimax.js:18–31`).
            "minimax" => {
                if !enabled {
                    return Some(t("settings.limits.status.disabled"));
                }
                let local = self.local_limit_readings(id);
                let remote: Vec<&LimitProvider> = if self.sync.active() {
                    self.displayed_limits().providers.iter().filter(|p| p.provider == id).collect()
                } else {
                    Vec::new()
                };
                let rows = if local.is_empty() { remote } else { local };
                if let Some(record) = crate::views::limits::present::settings_record(id, &rows) {
                    return Some(t(crate::views::limits::present::provider_status_key(record, false).0));
                }
                let total = panel.map(|p| p.rows.len()).unwrap_or(0);
                Some(t(if total > 0 { "settings.common.checking" } else { "settings.minimax.statusNotSet" }))
            }
            // `renderMimoStatus` (`mimo.js:52–54`).
            "mimo" => {
                let rows = self.mimo_rows();
                if rows.is_empty() {
                    return Some(t("settings.mimo.notConfigured"));
                }
                let linked = rows
                    .iter()
                    .filter(|(a, _)| {
                        let on = a.get("enabled") != Some(&Value::Bool(false));
                        account_status(on, self.mimo_reading(&s(a, "accountKey")), enabled, probing) == "connected"
                    })
                    .count();
                Some(connected(linked, rows.len()))
            }
            // `opencodeCookieStatus` (`opencode.js:348–378`).
            "opencode" => {
                let panel = panel?;
                if panel.load_failed {
                    return Some(t("settings.opencode.connectFailed"));
                }
                let readings = self.local_limit_readings(id);
                let mut statuses: Vec<&'static str> = panel
                    .rows
                    .iter()
                    .map(|row| {
                        let reading =
                            readings.iter().copied().find(|r| r.account_name == row.id || r.account_label == row.id);
                        account_status(row.enabled, reading, enabled, probing)
                    })
                    .collect();
                if let Some(ambient) = &panel.ambient {
                    let reading = readings
                        .iter()
                        .copied()
                        .find(|r| !ambient.account_key.is_empty() && r.account_key == ambient.account_key);
                    statuses.push(account_status(self.limit_flag("opencodeAmbientEnabled"), reading, enabled, probing));
                }
                if statuses.is_empty() {
                    return Some(t("settings.opencode.statusNotSet"));
                }
                Some(connected(statuses.iter().filter(|s| **s == "connected").count(), statuses.len()))
            }
            // `status.text` of the named API profiles (`thirdparty.js:226–229`).
            "thirdparty" => {
                let rows = panel.map(|p| p.rows.clone()).unwrap_or_default();
                if rows.is_empty() {
                    return Some(t("settings.thirdparty.statusNotSet"));
                }
                if !enabled {
                    return Some(t_with("settings.thirdparty.nAccounts", &[("count", &rows.len().to_string())]));
                }
                let linked = rows
                    .iter()
                    .filter(|r| {
                        account_status(r.enabled, self.reading_for_key(id, &r.account_key), true, probing)
                            == "connected"
                    })
                    .count();
                Some(connected(linked, rows.len()))
            }
            _ => None,
        }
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
                    self.profile_status(id, row.enabled, self.reading_for_key(id, &row.account_key), "Key"),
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
                    Some(Rc::new(move |this, cx| {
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
                    })),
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

    /// `minimaxApiKeys.addKey` (`electron/providers/minimax/apiKeys.js:59–66`):
    /// `saveCredential` with the API lane probed first; a key the provider
    /// refuses is not stored (`minimaxKeyErrorText`, `minimax.js:33–40`).
    /// One profile per key (re-saving a key updates its billing and region).
    fn save_minimax_key(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = "minimax";
        let raw = self.profile_input(id, "apiKey", cx);
        let key = tm_limits::accounts::normalize_account_field("minimaxApiKey", &raw).unwrap_or_default();
        if key.trim().is_empty() {
            self.profiles_panel_mut(id).message = Some((t("settings.common.credentialRequired"), true));
            cx.notify();
            return;
        }
        let billing =
            tm_limits::providers::minimax::normalize_billing_mode(&self.select_value(id, "billingMode")).to_string();
        let region = tm_limits::providers::minimax::normalize_region_setting(&self.select_value(id, "apiRegion"));
        let activate = !self.enabled_limit_ids().contains(&id);
        let base = self.settings.limits_config().settings;
        self.commit_profiles(
            id,
            move |map| {
                let provider = limits_registry().get("minimax").ok_or("settings.common.unavailable")?;
                let env: tm_limits::Env = std::env::vars().collect();
                let api_region = tm_limits::providers::minimax::minimax_region(&region, "", &env).to_string();
                let mut draft = tm_limits::account_slots::Values::new();
                draft.insert("minimaxApiKey".into(), key.clone());
                draft.insert("minimaxBillingMode".into(), billing.clone());
                draft.insert("minimaxApiRegion".into(), api_region);
                let probe = store::probe_draft(provider, &base, &draft);
                if !probe.verdict().saves() {
                    return Err(match probe.status.as_str() {
                        "notConfigured" => "settings.minimax.statusNotSet",
                        "unauthorized" => "settings.minimax.statusInvalid",
                        _ => "settings.common.unavailable",
                    });
                }
                let existing = map.iter().find(|(_, p)| s(p, "apiKey") == key).map(|(k, _)| k.clone());
                let pid = existing.unwrap_or_else(store::random_id);
                map.insert(pid, json!({ "apiKey": key, "enabled": true, "billingMode": billing, "apiRegion": region }));
                Ok(())
            },
            cx,
            move |this, cx| {
                // Stored: the form closes and reopens empty (the draft stays
                // typed on a refusal, `minimax.js:105–111`).
                let panel = this.profiles_panel_mut(id);
                panel.add_open = false;
                panel.inputs.clear();
                if activate {
                    this.activate_limit_provider(id);
                }
                cx.notify();
            },
        );
        let _ = window;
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
                // The credentials this account holds (`opencode.js:241–250`); a
                // detected-key reference that no longer resolves says so.
                let mut detail = row
                    .kinds
                    .iter()
                    .map(|k| match *k {
                        "api" => t("settings.opencode.kindApi").to_string(),
                        "cookie" => t("settings.opencode.kindCookie").to_string(),
                        _ if row.ambient_stale => {
                            format!("{} · {}", t("settings.opencode.ambientName"), t("settings.opencode.needsRebind"))
                        }
                        _ => t("settings.opencode.ambientName").to_string(),
                    })
                    .collect::<Vec<_>>()
                    .join(" + ");
                let reading = readings.iter().copied().find(|r| r.account_name == row.id || r.account_label == row.id);
                // The profile's own check (`updateOpenCodeProfilesStatus`,
                // `opencode.js:535–557`): a refused credential is "Expired".
                if row.enabled && !row.ambient_stale && reading.is_some_and(|r| r.status == LimitStatus::Unauthorized) {
                    detail = format!("{detail} · {}", t("settings.opencode.statusExpired"));
                }
                let status = self.profile_status(id, row.enabled, reading, "");
                let (rid, rid2, enabled) = (row.id.clone(), row.id.clone(), row.enabled);
                self.profile_row(
                    id,
                    row,
                    row.id.clone(),
                    detail,
                    status,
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
                    Some(Rc::new(move |this, cx| {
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
                    })),
                    cx,
                )
            })
            .collect();
        // The detected account (`ambient:`, `opencode.js:367`): named after the
        // detection, switchable (`opencodeAmbientEnabled`), never deletable.
        let ambient_on = self.limit_flag("opencodeAmbientEnabled");
        let profile_names: Vec<String> =
            panel.map(|p| p.rows.iter().map(|r| r.id.clone()).collect()).unwrap_or_default();
        let ambient_row = panel.and_then(|p| p.ambient.clone()).map(|ambient| {
            let reading = readings.iter().copied().find(|r| {
                (!ambient.account_key.is_empty() && r.account_key == ambient.account_key)
                    || (ambient.account_key.is_empty()
                        && !profile_names.iter().any(|n| *n == r.account_name || *n == r.account_label))
            });
            let row = ProfileRow { id: "ambient".into(), enabled: ambient_on, ..Default::default() };
            let source = t(if ambient.kind == "oauth" {
                "settings.limits.sources.oauth"
            } else {
                "settings.limits.sources.file"
            });
            self.profile_row(
                id,
                &row,
                t("settings.opencode.ambientName").to_string(),
                source.to_string(),
                self.profile_status(id, ambient_on, reading, ""),
                Some(Rc::new(move |this, cx| {
                    this.set_limit_setting("opencodeAmbientEnabled", Value::Bool(!ambient_on), true, cx);
                    this.refresh_limit_provider("opencode", "settings");
                })),
                None,
                cx,
            )
        });
        let rows: Vec<AnyElement> = ambient_row.into_iter().chain(rows).collect();
        let open = panel.is_some_and(|p| p.add_open);
        let empty = Some(t("settings.opencode.emptyList"));
        let mut body = div().flex().flex_col().gap(px(8.)).child(list_frame(id, rows, empty));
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
                        // One button for both modes (`applyOpenCodeCredentialKind`,
                        // `opencode.js:605–614`).
                        action_button(
                            "limit-opencode-open",
                            t(if kind == "cookie" {
                                "settings.opencode.openBrowser"
                            } else {
                                "settings.opencode.openBrowserKeys"
                            }),
                        )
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
                    {
                        let reading = self.reading_for_key(id, &row.account_key);
                        let kind = match row.detail.as_str() {
                            NEWAPI_ACCOUNT_ADAPTER | SUB2API_ADAPTER => "Token",
                            NEWAPI_TOKEN_ADAPTER => "Key",
                            _ => "",
                        };
                        self.profile_status(id, row.enabled, reading, kind)
                    },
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
                    Some(Rc::new(move |this, cx| {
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
                    })),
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

    /// `thirdparty.saveProfile` (`electron/providers/thirdparty/accountService.js:107–198`):
    /// the field checks in upstream's order, then a 15 s check of the
    /// profile that surfaces token refusals; only a working profile is
    /// stored. Words: `thirdPartyProfileErrorText` (`thirdparty.js:155–176`).
    fn save_thirdparty_profile(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        use tm_limits::providers::thirdparty::*;
        let id = "thirdparty";
        let name = self.profile_input(id, "name", cx);
        let adapter = Self::thirdparty_adapter(&self.select_value(id, "platform"), &self.select_value(id, "mode"));
        let v = |key: &str| self.profile_input(id, key, cx);
        let custom = adapter == CUSTOM_BALANCE_ADAPTER;
        let base_url = normalize_base_url(&v("baseUrl"), !custom);
        let mut profile = json!({ "adapter": adapter, "baseUrl": base_url, "enabled": true });
        match adapter {
            NEWAPI_ACCOUNT_ADAPTER => {
                profile["accessToken"] = json!(v("accessToken"));
                profile["userId"] = json!(v("userId"));
            }
            NEWAPI_TOKEN_ADAPTER => profile["apiKey"] = json!(v("apiKey")),
            SUB2API_ADAPTER => {
                profile["accessToken"] = json!(v("accessToken"));
                if !v("refreshToken").is_empty() {
                    profile["refreshToken"] = json!(v("refreshToken"));
                }
            }
            _ => {
                for key in ["apiKey", "endpointPath", "remainingPath", "usedPath", "totalPath", "currency"] {
                    profile[key] = json!(v(key));
                }
                profile["authMode"] = json!(self.select_value(id, "authMode"));
                profile["divisor"] = v("divisor").parse::<f64>().map(|d| json!(d)).unwrap_or(json!(v("divisor")));
            }
        }
        let secret = |key: &str| tm_limits::accounts::normalize_secret_setting(&v(key));
        let currency = {
            let c = v("currency");
            let c = if c.is_empty() { "USD".to_string() } else { c.to_uppercase() };
            (3..=8).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_uppercase())
        };
        let json_path_ok = |key: &str| v(key).is_empty() || !normalize_custom_json_path(&v(key)).is_empty();
        let error = if !valid_profile_name(&name) {
            Some("settings.thirdparty.invalidName")
        } else if base_url.is_empty() {
            Some("settings.thirdparty.invalidBaseUrl")
        } else if adapter == SUB2API_ADAPTER && secret("accessToken").is_empty() {
            Some("settings.thirdparty.missingSub2ApiToken")
        } else if adapter == NEWAPI_ACCOUNT_ADAPTER && secret("accessToken").is_empty() {
            Some("settings.thirdparty.missingAccessToken")
        } else if (adapter == NEWAPI_TOKEN_ADAPTER || custom) && secret("apiKey").is_empty() {
            Some("settings.thirdparty.missingApiKey")
        } else if custom && normalize_custom_endpoint_path(&v("endpointPath")).is_empty() {
            Some("settings.thirdparty.invalidEndpointPath")
        } else if custom && !matches!(self.select_value(id, "authMode").as_str(), "" | "bearer" | "x-api-key") {
            Some("settings.thirdparty.invalidAuthMode")
        } else if custom
            && (normalize_custom_json_path(&v("remainingPath")).is_empty()
                || !json_path_ok("usedPath")
                || !json_path_ok("totalPath"))
        {
            Some("settings.thirdparty.invalidJsonPath")
        } else if custom && !currency {
            Some("settings.thirdparty.invalidCurrency")
        } else if custom && normalize_custom_divisor(Some(&json!(v("divisor")))).is_none() {
            Some("settings.thirdparty.invalidDivisor")
        } else if normalize_profile(&profile).is_none() {
            Some("settings.thirdparty.invalidCredential")
        } else {
            None
        };
        if let Some(key) = error {
            self.profiles_panel_mut(id).message = Some((t(key), true));
            cx.notify();
            return;
        }
        let _ = window;
        let activate = !self.enabled_limit_ids().contains(&id);
        let warning = std::sync::Arc::new(std::sync::Mutex::new(None::<&'static str>));
        let warned = warning.clone();
        self.commit_profiles(
            id,
            move |map| {
                let mut account = normalize_profile(&profile).ok_or("settings.thirdparty.invalidCredential")?;
                account.name = name.clone();
                let ctx = store::probe_context();
                let (result, enrichment) = probe_third_party_account(&account, &ctx);
                let sub2api = adapter == SUB2API_ADAPTER;
                let rejected = if sub2api {
                    "settings.thirdparty.sub2ApiCredentialRejected"
                } else {
                    "settings.thirdparty.invalidCredential"
                };
                let row = match result {
                    Ok(row) => row,
                    Err(e) if e.code == "ACCESS_TOKEN_LEGACY_RETIRED" => {
                        return Err("settings.thirdparty.legacyTokenRetired");
                    }
                    Err(e) if e.code == "ACCESS_TOKEN_SCOPE_DENIED" => return Err("settings.thirdparty.scopeDenied"),
                    Err(e) if e.provider_status() == LimitStatus::Unauthorized => return Err(rejected),
                    Err(_) => return Err("settings.thirdparty.unavailable"),
                };
                match row["status"].as_str() {
                    Some("ok") => {}
                    Some("unauthorized") => return Err(rejected),
                    _ => return Err("settings.thirdparty.unavailable"),
                }
                let mut stored = profile.clone();
                if sub2api && let Some(key) = row["accountKey"].as_str() {
                    stored["canonicalAccountKey"] = json!(key);
                }
                if enrichment.as_deref() == Some("ACCESS_TOKEN_SCOPE_DENIED")
                    && let Ok(mut w) = warned.lock()
                {
                    *w = Some("settings.thirdparty.missingUsageScope");
                }
                map.insert(name, stored);
                Ok(())
            },
            cx,
            move |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.add_open = false;
                panel.inputs.clear();
                // `newApiMissingUsageScope`: saved, with a warning line.
                if let Some(key) = warning.lock().ok().and_then(|w| *w) {
                    panel.message = Some((t(key), false));
                }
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

    /// Marks the panel loaded (cookies stay in the store) and reads the
    /// MiMo Desktop session's account key (`createMimoAccountMetadataReader`,
    /// `electron/providers/mimo/accountMetadata.js`): read only, the cookie
    /// never leaves the reader.
    pub(super) fn load_mimo_presence(&mut self, cx: &mut Context<Self>) {
        self.profiles_panel_mut("mimo").loaded = true;
        cx.spawn(async move |this, cx| {
            let key = cx
                .background_executor()
                .spawn(async move {
                    use tm_limits::providers::mimo;
                    let env: tm_limits::Env = std::env::vars().collect();
                    let read = mimo::read_desktop_session(&mimo::desktop_cookie_candidates(&env));
                    (read.ok && !read.user_id.trim().is_empty()).then(|| mimo::mimo_account_key("", &read.user_id))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.profiles_panel_mut("mimo").desktop_key = key;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn set_mimo_accounts(&mut self, accounts: Vec<Value>, cx: &mut Context<Self>) {
        self.set_limit_setting("mimoManagedAccounts", Value::Array(accounts), true, cx);
        self.refresh_limit_provider("mimo", "account-toggle");
    }

    /// `mimoAccountsForRenderer()` rows: the stored accounts, then the
    /// Desktop session unless an enabled stored account is the same one
    /// (`withDetectedMimoAccount`, `shared/providers/mimo/limits.js:466–471`).
    fn mimo_rows(&self) -> Vec<(Value, bool)> {
        let accounts = self.mimo_accounts();
        let detected = self.profiles_panel("mimo").and_then(|p| p.desktop_key.clone());
        let mut rows: Vec<(Value, bool)> = accounts.iter().cloned().map(|a| (a, true)).collect();
        if let Some(key) = detected
            && !accounts.iter().any(|a| s(a, "accountKey") == key && a.get("enabled") != Some(&Value::Bool(false)))
        {
            rows.push((json!({ "id": "mimo-local-session", "accountKey": key, "enabled": true }), false));
        }
        rows
    }

    /// The reading that answers for a MiMo row.
    fn mimo_reading(&self, key: &str) -> Option<&LimitProvider> {
        let rows: Vec<&LimitProvider> = self
            .local_limit_readings("mimo")
            .into_iter()
            .filter(|r| r.account_key == key || r.account_key_aliases.iter().any(|a| a == key))
            .collect();
        rows.iter().find(|r| r.status == LimitStatus::Ok).or(rows.first()).copied()
    }

    pub(super) fn render_mimo_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let id = "mimo";
        let presentation = self.limits.prefs.account_presentation.get(id).cloned().unwrap_or_default();
        let rows: Vec<AnyElement> = self
            .mimo_rows()
            .iter()
            .enumerate()
            .map(|(index, (account, removable))| {
                let row = ProfileRow {
                    id: s(account, "id"),
                    enabled: account.get("enabled") != Some(&Value::Bool(false)),
                    account_key: s(account, "accountKey"),
                    ..Default::default()
                };
                let key = tm_core::limits::scope::account_selection_key(id, &row.account_key, "");
                // `mimoSettingsAccountTitle` (`mimo.js:29–34`), under a chosen name.
                let email = s(account, "accountEmail");
                let name = presentation
                    .labels
                    .get(&key)
                    .cloned()
                    .filter(|l| !l.is_empty())
                    .or_else(|| Some(s(account, "label")).filter(|l| !l.is_empty()))
                    .unwrap_or_else(|| {
                        if !removable {
                            t("settings.mimo.desktopAccount").to_string()
                        } else if !email.is_empty() {
                            if self.limits.prefs.mask_emails {
                                crate::views::limits::present::mask_email_address(&email)
                            } else {
                                email.clone()
                            }
                        } else {
                            format!("Account {}", index + 1)
                        }
                    });
                let source =
                    t(if *removable { "settings.limits.sources.web" } else { "settings.limits.sources.desktop" });
                let reading = self.mimo_reading(&row.account_key);
                let kind = if reading.is_some_and(|r| r.source == "api") { "Key" } else { "" };
                let status = self.profile_status(id, row.enabled, reading, kind);
                let (rid, rid2, enabled) = (row.id.clone(), row.id.clone(), row.enabled);
                self.profile_row(
                    id,
                    &row,
                    name,
                    source.to_string(),
                    status,
                    removable.then(|| -> RowAction {
                        Rc::new(move |this, cx| {
                            let mut accounts = this.mimo_accounts();
                            for a in accounts.iter_mut().filter(|a| a["id"].as_str() == Some(rid.as_str())) {
                                a["enabled"] = json!(!enabled);
                            }
                            this.set_mimo_accounts(accounts, cx);
                        })
                    }),
                    removable
                        .then(|| -> RowAction { Rc::new(move |this, cx| this.remove_mimo_account(rid2.clone(), cx)) }),
                    cx,
                )
            })
            .collect();
        let panel = self.profiles_panel(id);
        let open = panel.is_some_and(|p| p.add_open);
        let busy = panel.is_some_and(|p| p.busy);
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
                                .on_click(|_, _, cx| cx.open_url(tm_limits::providers::mimo::MIMO_CONSOLE_URL)),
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
                            // "Checking account…" while the probe runs (`mimo.js:107–118`).
                            action_button(
                                "limit-mimo-save",
                                t(if busy { "settings.mimo.checking" } else { "settings.mimo.saveAccount" }),
                            )
                            .text_color(theme::accent())
                            .when(busy, |el| el.opacity(0.6))
                            .when(!busy, |el| {
                                el.on_click(
                                    cx.listener(|this, _: &ClickEvent, window, cx| this.save_mimo_account(window, cx)),
                                )
                            }),
                        ),
                    ),
            );
        }
        body.children(self.panel_message(id)).into_any_element()
    }

    /// `mimo.addAccount` (`electron/providers/mimo/accountService.js:103–145`):
    /// the required cookies, then a validation fetch of that one account;
    /// only an `ok` answer is stored (the Cookie in the store, the public
    /// metadata with the email it reported in `mimoManagedAccounts`).
    fn save_mimo_account(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = "mimo";
        let raw = self.profile_input(id, "cookie", cx);
        // `createMimoManagedAccount`: `serviceToken` and `userId` must be there.
        let missing = tm_limits::providers::mimo::missing_required_cookies(&raw);
        if !missing.is_empty() {
            let text = t_with("settings.mimo.missingCookies", &[("cookies", &missing.join(", "))]);
            self.profiles_panel_mut(id).message = Some((text, true));
            cx.notify();
            return;
        }
        let cookie = tm_limits::providers::mimo::normalize_mimo_cookie_header(&raw);
        let account_key = tm_limits::providers::mimo::mimo_account_key(&cookie, "");
        let existing = self.mimo_accounts().into_iter().find(|a| s(a, "accountKey") == account_key);
        let account_id =
            existing.as_ref().map(|a| s(a, "id")).unwrap_or_else(|| format!("mimo-{}", store::random_id()));
        let mut base = self.settings.limits_config().settings;
        self.profiles_panel_mut(id).busy = true;
        self.profiles_panel_mut(id).message = None;
        let _ = window;
        cx.notify();
        let (path_id, key) = (account_id.clone(), account_key.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let provider = limits_registry().get("mimo").ok_or("settings.mimo.addFailed")?;
                    base.insert(
                        "mimoManagedAccounts".into(),
                        json!([{ "id": path_id, "accountKey": key, "cookieHeader": cookie, "enabled": true }]),
                    );
                    let scope = tm_core::limits::scope::RefreshScope {
                        provider: "mimo".into(),
                        account_key: key.clone(),
                        ..Default::default()
                    };
                    let rows = store::probe_rows(provider, base, Some(scope));
                    let validation = rows
                        .ok()
                        .and_then(|rows| rows.into_iter().find(|r| r.get("removed") != Some(&Value::Bool(true))));
                    let status = validation.as_ref().and_then(|r| r["status"].as_str()).unwrap_or("");
                    if status != "ok" {
                        return Err(match status {
                            "unauthorized" => "settings.mimo.invalidCookie",
                            "sourceRateLimited" => "settings.mimo.validationRateLimited",
                            _ => "settings.mimo.validationUnavailable",
                        });
                    }
                    let email: String = validation
                        .as_ref()
                        .and_then(|r| r["accountEmail"].as_str())
                        .unwrap_or("")
                        .trim()
                        .chars()
                        .take(254)
                        .collect();
                    let store =
                        crate::views::limits::credential_store().ok_or("settings.mimo.credentialStorageUnavailable")?;
                    let path = store::mimo_cookie_path(&path_id).ok_or("settings.mimo.credentialStorageUnavailable")?;
                    store
                        .write(&path, &tm_limits::credentials::Secret::new(cookie))
                        .map_err(|_| "settings.mimo.credentialStorageUnavailable")?;
                    Ok(email)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.profiles_panel_mut(id);
                panel.busy = false;
                let email = match result {
                    Ok(email) => email,
                    Err(key) => {
                        panel.message = Some((t(key), true));
                        cx.notify();
                        return;
                    }
                };
                panel.add_open = false;
                panel.inputs.clear();
                let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
                let mut accounts = this.mimo_accounts();
                accounts.retain(|a| s(a, "accountKey") != account_key);
                let previous = existing.unwrap_or_else(|| json!({ "addedAt": now, "label": "", "enabled": true }));
                let mut record = previous.clone();
                record["id"] = json!(account_id);
                record["accountKey"] = json!(account_key);
                record["accountEmail"] = json!(email);
                record["updatedAt"] = json!(now);
                accounts.push(record);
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
