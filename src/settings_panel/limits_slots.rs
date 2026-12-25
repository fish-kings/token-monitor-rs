//! Saved accounts of a Limits provider (upstream
//! `limits/accountSlotsPanel.js` `createPanel`, `electron/limits/
//! accountSlotService.js`, `accountSettings.js accountForm`): the account
//! rows (name with rename, plan, status; a menu with rename, replace
//! credential, pause/resume, move up/down and remove with confirmation),
//! the add/replace editor built from the provider's account form, and the
//! `＋ Add <provider> account` button.
//!
//! The forms are upstream's declarations (`providers/<id>/account.js`
//! `form`, normalized by `accountForm`), exported once to
//! `limits_forms.json` (functions dropped). Records persist in the
//! rewrite's credential store (`views/limits/credential_store.rs`); names
//! and order also go to `limitAccountPresentation` so the Limits view
//! shows them. A draft is normalized (`invalidFormat`) and probed before it
//! is stored, as upstream's slot service does. Other devices' accounts
//! (`remoteAccounts`) and the devices reading each account (`renderDevices`)
//! come from the synced device list.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::OnceLock;

use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::{Map, Value, json};
use tm_core::limits::util::hash_key;
use tm_core::limits::{LimitProvider, LimitStatus};
use tm_limits::account_slots::Values;
use tm_limits::accounts::AccountDeclaration;

use super::super::controls::note;
use super::limits_registry;
use super::options::action_button;
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::views::limits::credential_store::{self as store, PublicSlot, SaveRefusal};

/// Which account panel a provider shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PanelKind {
    /// Generic saved accounts (`accountSlots` without an owner).
    Slots,
    Minimax,
    Opencode,
    Thirdparty,
    Mimo,
    Cursor,
}

/// Which account panel a provider gets: a hand-built one, the generic
/// saved-accounts panel, or none (credential fields only).
pub(super) fn panel_kind(id: &str) -> Option<PanelKind> {
    match id {
        "minimax" => return Some(PanelKind::Minimax),
        "opencode" => return Some(PanelKind::Opencode),
        "thirdparty" => return Some(PanelKind::Thirdparty),
        "mimo" => return Some(PanelKind::Mimo),
        "cursor" => return Some(PanelKind::Cursor),
        _ => {}
    }
    let decl = limits_registry().get(id)?.declaration();
    // Claude's Web sessions are owner slots that the same panel lists
    // (`providerOwners/claude.js` over `legacyAccountList` / `accountSlotsPanel`).
    (decl.account_slots && (!decl.account_slot_owner || id == "claude") && form(id).is_some())
        .then_some(PanelKind::Slots)
}

#[path = "limits_claude.rs"]
mod claude;
#[path = "limits_shell.rs"]
pub(super) mod shell;

/// The account form declarations (`accountForm(entry)` per provider).
fn forms() -> &'static Map<String, Value> {
    static FORMS: OnceLock<Map<String, Value>> = OnceLock::new();
    FORMS.get_or_init(|| serde_json::from_str(include_str!("limits_forms.json")).unwrap_or_default())
}

/// A provider's account form, if it declares one.
pub(super) fn form(id: &str) -> Option<&'static Value> {
    forms().get(id).filter(|f| f["kind"] == "credential")
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("")
}

/// Edit state of the add / replace editor.
pub(crate) struct Editor {
    /// The slot being replaced (`None`: a new account).
    replacing: Option<String>,
    name: Entity<InputState>,
    inputs: HashMap<String, Entity<InputState>>,
    selects: HashMap<String, String>,
    /// `form.credentialChoice`: the chosen credential field.
    choice: Option<String>,
    verdict: Option<SharedString>,
    /// The replacement proved another account: offer `addDifferent`.
    different: bool,
}

/// One provider's saved-accounts panel.
#[derive(Default)]
pub(crate) struct SlotPanel {
    pub(crate) loaded: bool,
    pub(crate) slots: Vec<PublicSlot>,
    /// Accounts discovered in local logins with their remembered controls.
    pub(crate) ambient: Vec<store::PublicAmbient>,
    editor: Option<Editor>,
    renaming: Option<(String, Entity<InputState>)>,
    menu: Option<String>,
    confirm_remove: Option<String>,
    message: Option<SharedString>,
    busy: bool,
    /// Rows whose synced-device list is open (`item.devicesExpanded`).
    devices_expanded: std::collections::HashSet<String>,
}

/// One device that reads a slot's account (`renderDevices` members).
struct DeviceMember {
    device_id: String,
    reading: Option<LimitProvider>,
    local: bool,
}

/// Account panels by provider, plus the dynamic select popups.
#[derive(Default)]
pub(crate) struct PanelsState {
    pub(crate) slots: HashMap<&'static str, SlotPanel>,
    /// MiniMax / OpenCode / third-party / MiMo panels.
    pub(crate) profiles: HashMap<&'static str, super::custom::ProfilesPanel>,
    /// The open dynamic select (`<provider>:<field>`).
    pub(crate) open_select: Option<SharedString>,
    pub(crate) subscriptions: Vec<Subscription>,
}

/// A select whose options and handler are built at render time.
pub(super) type PickFn = Rc<dyn Fn(&mut TokenMonitor, &str, &mut Window, &mut Context<TokenMonitor>)>;

/// `.select-control-trigger` with its popup, for selects whose ids are
/// built per provider/field (the panel's `render_select` takes static ids).
pub(super) fn dyn_select(
    this: &TokenMonitor,
    id: SharedString,
    value: &str,
    options: Vec<(String, SharedString)>,
    on_pick: PickFn,
    cx: &mut Context<TokenMonitor>,
) -> AnyElement {
    let open = this.settings_panel.limits.panels.open_select.as_ref() == Some(&id);
    let label =
        options.iter().find(|(v, _)| v == value).map(|(_, l)| l.clone()).unwrap_or_else(|| value.to_string().into());
    let toggle_id = id.clone();
    let trigger = div()
        .id(id.clone())
        .test_support()
        .map(|el| crate::ui::popover_trigger(el, id.clone()))
        .flex()
        .items_center()
        .gap(px(7.))
        .min_w_0()
        .px(px(9.))
        .py(px(4.))
        .border_1()
        .rounded(px(7.))
        .text_size(theme::ts(10.5))
        .text_color(theme::text())
        .cursor_pointer()
        .border_color(if open { theme::line_strong() } else { theme::line() })
        .bg(alpha(theme::overlay_rgb(), if open { 0.08 } else { 0.05 }))
        .hover(|s| s.border_color(theme::line_strong()))
        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
            let panels = &mut this.settings_panel.limits.panels;
            panels.open_select =
                if panels.open_select.as_ref() == Some(&toggle_id) { None } else { Some(toggle_id.clone()) };
            cx.notify();
        }))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .child(svg().path(ui_icon("actions", "chevron-down")).size(px(11.)).flex_none().text_color(theme::muted()));
    let menu = open.then(|| {
        let current = value.to_string();
        deferred(
            anchored().snap_to_window_with_margin(px(8.)).child(
                div()
                    .id(SharedString::from(format!("{id}-menu")))
                    .occlude()
                    .mt(px(30.))
                    .p(px(4.))
                    .min_w(px(140.))
                    .max_h(px(300.))
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.22))
                    .rounded(px(7.))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .map(crate::native::glass_chrome::popup)
                    .text_size(theme::ts(11.))
                    .text_color(theme::text())
                    .map(|el| {
                        crate::ui::popover_outside(
                            el,
                            id.clone(),
                            cx.listener(|this, _, _, cx| {
                                this.settings_panel.limits.panels.open_select = None;
                                cx.notify();
                            }),
                        )
                    })
                    .children(options.into_iter().map(|(option, label)| {
                        let selected = option == current;
                        let pick = on_pick.clone();
                        div()
                            .id(SharedString::from(format!("{id}-option-{option}")))
                            .test_support()
                            .min_h(px(26.))
                            .flex()
                            .items_center()
                            .px(px(8.))
                            .rounded(px(5.))
                            .cursor_pointer()
                            .map(|el| {
                                if selected {
                                    el.bg(alpha(theme::accent_rgb(), 0.12)).text_color(theme::accent())
                                } else {
                                    el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                                }
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.settings_panel.limits.panels.open_select = None;
                                pick(this, &option, window, cx);
                                cx.notify();
                            }))
                            .child(label)
                    })),
            ),
        )
        .with_priority(2)
    });
    div().relative().flex_none().max_w(relative(0.62)).child(trigger).children(menu).into_any_element()
}

/// A bordered single-line field around an `Input`.
pub(super) fn field_box(input: Option<&Entity<InputState>>) -> Div {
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
        .children(input.map(|input| crate::ui::field_input(input, px(16.))))
}

/// `credentialWord`: what the form's credential is called in the menu.
fn credential_word(form: &Value) -> &'static str {
    let keys: Vec<String> =
        form["fields"].as_array().into_iter().flatten().map(|f| text(&f["key"]).to_lowercase()).collect();
    if keys.iter().any(|k| k.contains("cookie")) {
        "Cookie"
    } else if keys.iter().any(|k| k.contains("apikey")) {
        "Key"
    } else if keys.iter().any(|k| k.contains("token")) {
        "Token"
    } else {
        "Key"
    }
}

/// A discovered account shown as an account row (`source: 'discovered'`).
fn ambient_slot(account: &store::PublicAmbient) -> PublicSlot {
    let name =
        [&account.account_email, &account.account_name].into_iter().find(|v| !v.is_empty()).cloned().unwrap_or_else(
            || {
                if account.source_name.is_empty() {
                    String::new()
                } else {
                    t_with("settings.slots.discoveredName", &[("source", &account.source_name)]).to_string()
                }
            },
        );
    PublicSlot {
        id: account.id.clone(),
        label: account.label.clone(),
        enabled: account.enabled,
        account_key: account.account_key.clone(),
        account_key_aliases: account.account_key_aliases.clone(),
        account_name: name,
        form_values: BTreeMap::new(),
        fingerprint: account.fingerprint.chars().skip(7).take(12).collect(),
        source: "discovered",
        source_name: account.source_name.clone(),
        ..Default::default()
    }
}

fn is_discovered(id: &str) -> bool {
    id.starts_with("discovered-")
}

/// `remote:<device>:<accountKey>` rows (`remoteAccounts`, SP:810–825).
fn is_remote(id: &str) -> bool {
    id.starts_with("remote:")
}

/// Whether a reading answers for a row (`slotOwner` / `readingOwner`).
fn slot_owns(provider: &str, slot: &PublicSlot, row: &LimitProvider) -> bool {
    let key = slot_key(provider, slot);
    row.account_key == key
        || slot.account_key_aliases.contains(&row.account_key)
        || row.account_key_aliases.contains(&key)
}

/// `accountStatus(slot, reading, providerEnabled, probing)` (SP:59–69).
pub(super) fn account_status(
    enabled: bool,
    reading: Option<&LimitProvider>,
    provider_enabled: bool,
    probing: bool,
) -> &'static str {
    if !enabled {
        return "paused";
    }
    if !provider_enabled {
        return "disabled";
    }
    match reading {
        Some(r) if r.status == LimitStatus::Disabled => "disabled",
        Some(r) if r.status == LimitStatus::Unauthorized => "invalid",
        Some(r) if r.status == LimitStatus::RateLimited => "limited",
        Some(r) if r.status == LimitStatus::SourceRateLimited => "usageApiLimited",
        Some(r) if r.stale => "stale",
        None if probing => "checking",
        None => "unavailable",
        Some(r) if r.status == LimitStatus::Ok => "connected",
        Some(_) => "unavailable",
    }
}

/// `credentialKind(slot, reading)` for a generated form (SP:172–180).
fn credential_kind(form: &Value, reading: Option<&LimitProvider>) -> &'static str {
    let keys: Vec<String> =
        form["fields"].as_array().into_iter().flatten().map(|f| text(&f["key"]).to_lowercase()).collect();
    let api = if keys.iter().any(|k| k.contains("apikey")) {
        "Key"
    } else if keys.iter().any(|k| k.contains("token")) {
        "Token"
    } else {
        ""
    };
    if reading.is_some_and(|r| r.source == "api") && !api.is_empty() { api } else { credential_word(form) }
}

/// `statusLabel(status, slot, reading)` (SP:181–190) and its `.slot-<status>`
/// tone, for a generated form.
fn account_status_text(status: &str, form: &Value, reading: Option<&LimitProvider>) -> (SharedString, Rgba) {
    account_status_label(status, credential_kind(form, reading), reading)
}

/// `statusLabel` with the row's `credentialKind` (`Cookie` / `Key` /
/// `Token` / `''`).
pub(super) fn account_status_label(status: &str, kind: &str, reading: Option<&LimitProvider>) -> (SharedString, Rgba) {
    let tone = match status {
        "connected" => theme::success(),
        "invalid" => theme::red(),
        "limited" | "usageApiLimited" | "stale" => theme::yellow(),
        _ => theme::muted(),
    };
    let text = match status {
        "disabled" | "limited" | "usageApiLimited" => t(&format!("settings.limits.status.{status}")),
        "invalid"
            if reading.is_some_and(|r| r.provider == "antigravity" && r.action_required == "accountVerification") =>
        {
            t("settings.antigravity.verificationRequired")
        }
        "invalid" => match kind {
            "Token" => t("settings.slots.fixToken"),
            "Cookie" => t("settings.slots.invalidCookie"),
            "Key" => t("settings.slots.invalidKey"),
            _ => t("settings.limits.status.signInAgain"),
        },
        other => t(&format!("settings.slots.{other}")),
    };
    (text, tone)
}

/// `new Intl.RelativeTimeFormat(lang, { numeric: 'auto' })` for the device
/// rows' "Updated …" (SP:924–930).
pub(super) fn relative_time(updated_ms: i64, now_ms: i64) -> String {
    let seconds = ((now_ms - updated_ms).max(0) as f64) / 1000.0;
    let (unit, divisor) = if seconds < 60.0 {
        ("second", 1.0)
    } else if seconds < 3600.0 {
        ("minute", 60.0)
    } else if seconds < 86_400.0 {
        ("hour", 3600.0)
    } else {
        ("day", 86_400.0)
    };
    let n = (seconds / divisor).floor() as i64;
    let locale = crate::i18n::resolved_language();
    if locale.starts_with("zh") {
        let traditional = locale != "zh-CN";
        return match (unit, n) {
            ("second", 0) => (if traditional { "現在" } else { "现在" }).into(),
            ("day", 1) => "昨天".into(),
            ("day", 2) => "前天".into(),
            _ => {
                let word = match unit {
                    "second" => {
                        if traditional {
                            "秒"
                        } else {
                            "秒钟"
                        }
                    }
                    "minute" => {
                        if traditional {
                            "分鐘"
                        } else {
                            "分钟"
                        }
                    }
                    "hour" => {
                        if traditional {
                            "小時"
                        } else {
                            "小时"
                        }
                    }
                    _ => "天",
                };
                if traditional { format!("{n} {word}前") } else { format!("{n}{word}前") }
            }
        };
    }
    match (unit, n) {
        ("second", 0) => "now".into(),
        ("day", 1) => "yesterday".into(),
        (unit, 1) => format!("1 {unit} ago"),
        (unit, n) => format!("{n} {unit}s ago"),
    }
}

/// The key a slot's readings carry: its resolved key, else the provisional
/// `hashKey(id, 'account-slot', 'slot:<id>')`.
fn slot_key(provider: &str, slot: &PublicSlot) -> String {
    if slot.account_key.is_empty() {
        hash_key(&[provider, "account-slot", &format!("slot:{}", slot.id)])
    } else {
        slot.account_key.clone()
    }
}

/// A step line: a key, or parts (keys and `{ code }` literals, possibly
/// chosen by a field's value).
fn step_text(step: &Value, selects: &HashMap<String, String>) -> String {
    match step {
        Value::String(key) => t(key).to_string(),
        Value::Array(parts) => parts
            .iter()
            .map(|part| match part {
                Value::String(key) => t(key).to_string(),
                Value::Object(o) => match o.get("code") {
                    Some(Value::String(code)) => code.clone(),
                    Some(Value::Object(by)) => {
                        let field = text(&by["byField"]);
                        let value = selects.get(field).cloned().unwrap_or_default();
                        by["values"]
                            .get(&value)
                            .or_else(|| by["values"].as_object().and_then(|m| m.values().next()))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_string()
                    }
                    _ => String::new(),
                },
                _ => String::new(),
            })
            .collect::<Vec<_>>()
            .join(" "),
        _ => String::new(),
    }
}

/// `forms.resolveOpenUrl`.
fn open_url(form: &Value, selects: &HashMap<String, String>, choice: Option<&str>) -> Option<String> {
    let spec = &form["openUrl"];
    if let Some(url) = spec["url"].as_str() {
        return Some(url.to_string());
    }
    let by = text(&spec["byField"]);
    let value = if form["credentialChoice"]["key"].as_str() == Some(by) {
        choice.map(str::to_string)
    } else {
        selects.get(by).cloned()
    };
    value
        .and_then(|v| spec["urls"].get(&v).and_then(Value::as_str).map(str::to_string))
        .or_else(|| spec["default"].as_str().map(str::to_string))
}

/// Whether a manual block applies (`whenCredential`, `when`).
fn block_visible(block: &Value, selects: &HashMap<String, String>, choice: Option<&str>) -> bool {
    if let Some(when) = block["whenCredential"].as_str()
        && choice.is_some_and(|c| c != when)
    {
        return false;
    }
    if let Some(when) = block["when"].as_object() {
        let field = when.get("field").and_then(Value::as_str).unwrap_or("");
        let value = selects.get(field).map(String::as_str).unwrap_or("");
        if !when.get("values").and_then(Value::as_array).is_some_and(|v| v.iter().any(|x| x.as_str() == Some(value))) {
            return false;
        }
    }
    true
}

impl TokenMonitor {
    /// Which account panel a provider gets: a hand-built one, the generic
    /// saved-accounts panel, or none (credential fields only).
    pub(super) fn limit_account_panel_kind(&self, id: &str) -> Option<PanelKind> {
        panel_kind(id)
    }

    /// The account panel under a provider's options.
    pub(super) fn render_limit_account_panel(
        &self,
        id: &'static str,
        kind: PanelKind,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        match kind {
            PanelKind::Slots => Some(self.render_slot_panel(id, cx)),
            PanelKind::Minimax => Some(self.render_minimax_panel(cx)),
            PanelKind::Opencode => Some(self.render_opencode_panel(cx)),
            PanelKind::Thirdparty => Some(self.render_thirdparty_panel(cx)),
            PanelKind::Mimo => Some(self.render_mimo_panel(cx)),
            PanelKind::Cursor => Some(self.render_cursor_panel(cx)),
        }
    }

    /// Opening a provider's options loads its saved accounts.
    pub(super) fn prepare_limit_account_panel(&mut self, id: &'static str, cx: &mut Context<Self>) {
        match self.limit_account_panel_kind(id) {
            Some(PanelKind::Slots) => self.load_slots(id, cx),
            Some(PanelKind::Minimax | PanelKind::Opencode | PanelKind::Thirdparty) => self.load_profiles(id, cx),
            Some(PanelKind::Mimo) => self.load_mimo_presence(cx),
            _ => {}
        }
    }

    /// The row's account summary (`#<id>AccountStatus`, moved into the
    /// row's actions, `app.js:14359–14372, 14463`), or "Auto detect" for a
    /// provider with no account group that reads local logins
    /// (`app.js:14386–14392`).
    pub(super) fn limit_row_summary_text(&self, id: &'static str) -> Option<SharedString> {
        self.limit_row_summary(id)
    }

    /// The account status text of a provider's group.
    fn limit_row_summary(&self, id: &'static str) -> Option<SharedString> {
        let connected = |linked: usize, total: usize| {
            t_with("settings.slots.connectedCount", &[("linked", &linked.to_string()), ("total", &total.to_string())])
        };
        match self.limit_account_panel_kind(id) {
            Some(PanelKind::Slots) => {
                // `renderExternalProviderStatus` for generated forms (A:19239–19251);
                // Claude's list also holds the OAuth / CLI logins it reads
                // (`claudeAccountStatusText`, `providerOwners/claude.js:115–119`),
                // and so does Copilot's its CLI login (this app's own lane).
                let (mut linked, mut total) = self.slot_summary(id);
                if matches!(id, "claude" | "copilot") {
                    let (auto_linked, auto_total) = self.automatic_summary(id, &self.slot_represented_keys(id));
                    linked += auto_linked;
                    total += auto_total;
                }
                if total > 0 {
                    return Some(connected(linked, total));
                }
                let cli_setup = (id == "volcengine")
                    .then(|| {
                        self.local_limit_readings(id)
                            .into_iter()
                            .find(|r| r.source == "cli" && r.status == LimitStatus::NotConfigured && !r.stale)
                    })
                    .flatten();
                if let Some(row) = cli_setup {
                    return Some(t(crate::views::limits::present::provider_status_key(row, false).0));
                }
                let empty = form(id).map(|f| text(&f["emptyKey"]).to_string()).unwrap_or_default();
                (!empty.is_empty()).then(|| t(&empty))
            }
            Some(PanelKind::Cursor) => None,
            Some(_) => self.custom_panel_summary(id),
            None => {
                match id {
                    // Provider-owned lists (`providerOwners/{codex,antigravity,
                    // workbuddy}.js` `status.empty`): this build lists only the
                    // accounts read from local logins.
                    "codex" | "antigravity" | "workbuddy" => {
                        let (linked, total) = self.automatic_summary(id, &[]);
                        return Some(if total > 0 {
                            connected(linked, total)
                        } else {
                            t(&format!("settings.{id}.notConfigured"))
                        });
                    }
                    _ => {}
                }
                let decl = limits_registry().get(id)?.declaration();
                super::options::has_automatic_source(&decl.sources).then(|| t("settings.limits.connection.autoDetect"))
            }
        }
    }

    /// Saved, discovered and remote account rows of a provider.
    fn panel_rows(&self, id: &str) -> Vec<PublicSlot> {
        let mut rows = self.panel_local_rows(id);
        rows.extend(self.remote_slots(id));
        rows
    }

    /// `mutate(provider, 'discovered-…', 'rename' | 'enabled')`: the
    /// remembered controls of a discovered account, in the store.
    fn commit_ambient(
        &mut self,
        id: &'static str,
        account_id: &str,
        label: Option<String>,
        enabled: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some(panel) = self.settings_panel.limits.panels.slots.get_mut(id) else { return };
        let Some(account) = panel.ambient.iter_mut().find(|a| a.id == account_id) else { return };
        let snapshot = account.clone();
        if let Some(label) = &label {
            account.label = label.clone();
        }
        if let Some(enabled) = enabled {
            account.enabled = enabled;
        }
        panel.busy = true;
        cx.spawn(async move |this, cx| {
            let saved = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store()?;
                    let mut map = store::read_ambient(store, id);
                    store::edit_ambient(&mut map, &snapshot, label.as_deref(), enabled);
                    store::write_ambient(store, id, map).ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                panel.busy = false;
                if saved.is_none() {
                    panel.message = Some(t("settings.slots.failed"));
                } else {
                    this.reconfigure_limits();
                    if enabled.is_some() {
                        this.refresh_limit_provider(id, "settings-change");
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// The reading that answers for a saved account.
    fn slot_reading(&self, id: &str, slot: &PublicSlot) -> Option<&LimitProvider> {
        let key = slot_key(id, slot);
        self.limits.summary.providers.iter().filter(|p| p.provider == id).find(|p| {
            p.account_key == key
                || slot.account_key_aliases.contains(&p.account_key)
                || p.account_key_aliases.contains(&key)
        })
    }

    /// The aggregate readings (`state.stats.limits.providers`), with other
    /// devices' rows when sync is on.
    fn remote_readings(&self, id: &str) -> Vec<&LimitProvider> {
        if !self.sync.active() {
            return Vec::new();
        }
        self.displayed_limits().providers.iter().filter(|p| p.provider == id).collect()
    }

    /// `remoteAccounts()` (SP:810–825): another device's accounts no local
    /// row owns, listed so they can be named and ordered here.
    fn remote_slots(&self, id: &str) -> Vec<PublicSlot> {
        let local = self.settings.device_id.clone().unwrap_or_default();
        let owners: Vec<PublicSlot> = self.panel_local_rows(id);
        let labels = self.limits.prefs.account_presentation.get(id).map(|p| p.labels.clone()).unwrap_or_default();
        let mut out: Vec<PublicSlot> = Vec::new();
        for row in self.remote_readings(id) {
            let device = row.source_device_id.trim();
            if row.account_key.is_empty() || device.is_empty() || device == local {
                continue;
            }
            if owners.iter().any(|slot| slot_owns(id, slot, row)) {
                continue;
            }
            let variant = if id == "alibaba" { format!(":{}", row.region) } else { String::new() };
            let slot_id = format!("remote:{device}:{}{variant}", row.account_key);
            if out.iter().any(|s| s.id == slot_id) {
                continue;
            }
            let key = tm_core::limits::scope::account_selection_key(id, &row.account_key, "");
            out.push(PublicSlot {
                id: slot_id,
                label: labels.get(&key).cloned().unwrap_or_default(),
                enabled: true,
                account_key: row.account_key.clone(),
                account_key_aliases: row.account_key_aliases.clone(),
                account_name: row.account_name.clone(),
                fingerprint: crate::views::limits::present::stable_fingerprint(row).chars().take(12).collect(),
                source: "remote",
                source_device_id: device.to_string(),
                ..Default::default()
            });
        }
        out
    }

    /// Saved and discovered rows (the owners remote rows are checked against).
    fn panel_local_rows(&self, id: &str) -> Vec<PublicSlot> {
        let mut rows: Vec<PublicSlot> = self
            .settings_panel
            .limits
            .panels
            .slots
            .get(id)
            .map(|p| p.slots.iter().cloned().chain(p.ambient.iter().map(ambient_slot)).collect())
            .unwrap_or_default();
        if id == "claude" {
            rows.extend(self.claude_env_row(&rows));
        }
        rows
    }

    /// The keys the panel's own rows answer for (automatic rows skip them).
    fn slot_represented_keys(&self, id: &str) -> Vec<String> {
        self.panel_rows(id)
            .iter()
            .flat_map(|s| {
                let mut keys = vec![slot_key(id, s)];
                keys.extend(self.row_reading(id, s).map(|r| r.account_key.clone()));
                keys.extend(s.account_key_aliases.iter().cloned());
                keys
            })
            .collect()
    }

    /// `accountReading(slot)`: a remote row's own device reading, else the
    /// local one.
    fn row_reading(&self, id: &str, slot: &PublicSlot) -> Option<&LimitProvider> {
        if slot.source == "remote" {
            return self.remote_readings(id).into_iter().find(|r| {
                r.source_device_id == slot.source_device_id
                    && r.account_key == slot.account_key
                    && (id != "alibaba" || slot.id.ends_with(&format!(":{}", r.region)))
            });
        }
        self.slot_reading(id, slot)
    }

    /// `rowStatus(slot, reading)`.
    fn row_status(&self, id: &str, slot: &PublicSlot, provider_enabled: bool) -> &'static str {
        let reading = self.row_reading(id, slot);
        account_status(slot.enabled, reading, slot.source == "remote" || provider_enabled, self.limits.probing > 0)
    }

    /// The panel's `summary()`: `(linked, total)` over saved, discovered and
    /// remote rows (SP:1094–1099).
    fn slot_summary(&self, id: &'static str) -> (usize, usize) {
        let enabled = self.enabled_limit_ids().contains(&id);
        let rows = self.panel_rows(id);
        let linked = rows.iter().filter(|s| self.row_status(id, s, enabled) == "connected").count();
        (linked, rows.len())
    }

    /// Read the provider's saved accounts (moving a fixed-lane credential
    /// into the list first, as upstream's `migrateAccountSlots` does).
    fn load_slots(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration().clone()) else { return };
        let organization = self
            .settings
            .limits_provider_settings
            .get("claudeWebOrganizationId")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store()?;
                    let migrated = if decl.id == "claude" {
                        store::migrate_claude_legacy(store, &organization).unwrap_or(false)
                    } else {
                        store::migrate_fixed_lane(store, &decl).unwrap_or(false)
                    };
                    let records = store::read_slots(store, decl.id);
                    let ambient_map = store::read_ambient(store, decl.id);
                    let ambient = limits_registry()
                        .get(decl.id)
                        .map(|p| store::discover_ambient(p, &ambient_map, &records))
                        .unwrap_or_default();
                    Some((
                        store::public_slots(&decl, &records),
                        store::redacted_records(&decl, &records),
                        migrated,
                        ambient,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let Some((slots, redacted, migrated, ambient)) = loaded else { return };
                this.apply_slots(id, slots, redacted);
                this.settings_panel.limits.panels.slots.entry(id).or_default().ambient = ambient;
                if migrated {
                    this.settings_panel.limits.presence.retain(|key, _| !key.starts_with(id));
                    this.refresh_limit_provider(id, "settings-change");
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn apply_slots(&mut self, id: &'static str, slots: Vec<PublicSlot>, redacted: Value) {
        let panel = self.settings_panel.limits.panels.slots.entry(id).or_default();
        panel.loaded = true;
        panel.slots = slots;
        if let Some(decl) = limits_registry().get(id).map(|p| p.declaration()) {
            self.limits.prefs = self.limits.prefs.with(&decl.account_slot_key(), Some(redacted));
        }
    }

    /// Run a slot-record edit in the store off the UI thread, then refresh
    /// the panel and (when `refresh`) the provider.
    fn commit_slots(
        &mut self,
        id: &'static str,
        refresh: bool,
        edit: impl FnOnce(&AccountDeclaration, Vec<Value>) -> Result<(Vec<Value>, Option<String>), SaveRefusal>
        + Send
        + 'static,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut TokenMonitor, Result<Option<String>, SaveRefusal>, &mut Context<TokenMonitor>) + 'static,
    ) {
        let Some(decl) = limits_registry().get(id).map(|p| p.declaration().clone()) else { return };
        self.settings_panel.limits.panels.slots.entry(id).or_default().busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move {
                    let store = crate::views::limits::credential_store().ok_or(None)?;
                    let records = store::read_slots(store, decl.id);
                    let (next, status) = edit(&decl, records).map_err(Some)?;
                    store::write_slots(store, decl.id, next.clone()).map_err(|_| None)?;
                    Ok::<_, Option<SaveRefusal>>((
                        store::public_slots(&decl, &next),
                        store::redacted_records(&decl, &next),
                        status,
                    ))
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                panel.busy = false;
                match result {
                    Ok((slots, redacted, status)) => {
                        panel.message = None;
                        this.apply_slots(id, slots, redacted);
                        this.reconfigure_limits();
                        if refresh {
                            this.refresh_limit_provider(id, "settings-change");
                        }
                        done(this, Ok(status), cx);
                    }
                    Err(Some(refusal)) => done(this, Err(refusal), cx),
                    Err(None) => {
                        panel.message = Some(t("settings.slots.failed"));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// `limitAccountPresentation[provider]` with one change applied.
    fn edit_presentation(&mut self, id: &str, edit: impl FnOnce(&mut Map<String, Value>), cx: &mut Context<Self>) {
        let mut all = self
            .settings
            .limits_provider_settings
            .get("limitAccountPresentation")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        let mut group = all.get(id).and_then(Value::as_object).cloned().unwrap_or_default();
        edit(&mut group);
        all.insert(id.to_string(), Value::Object(group));
        self.set_limit_setting("limitAccountPresentation", Value::Object(all), false, cx);
    }

    /// `.slot-panel`.
    fn render_slot_panel(&self, id: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let Some(form) = form(id) else { return div().into_any_element() };
        let label = tm_core::limits::catalog::provider_settings_label(id).to_string();
        let panel = self.settings_panel.limits.panels.slots.get(id);
        let presentation = self.limits.prefs.account_presentation.get(id).cloned().unwrap_or_default();
        let provider_enabled = self.enabled_limit_ids().contains(&id);
        let editor_owner: Option<Option<String>> = panel.and_then(|p| p.editor.as_ref()).map(|e| e.replacing.clone());
        let mut list: Vec<AnyElement> = Vec::new();
        // Saved, discovered and other devices' accounts (`activeAccounts`).
        let rows = self.panel_rows(id);
        let count = rows.len();
        for (index, slot) in rows.iter().enumerate() {
            list.push(self.render_slot_row(id, form, slot, index, count, &presentation, provider_enabled, cx));
            if editor_owner.as_ref() == Some(&Some(slot.id.clone())) {
                list.push(self.render_slot_editor(id, form, &label, cx));
            }
        }
        // Accounts this device reads from local logins (environment rows),
        // not owned by a saved or discovered account.
        let represented = self.slot_represented_keys(id);
        list.extend(self.automatic_account_rows(id, &represented));
        if editor_owner == Some(None) {
            list.push(self.render_slot_editor(id, form, &label, cx));
        }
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
                let open_new = this
                    .settings_panel
                    .limits
                    .panels
                    .slots
                    .get(id)
                    .and_then(|p| p.editor.as_ref())
                    .is_some_and(|e| e.replacing.is_none());
                if open_new {
                    this.close_slot_editor(id);
                } else {
                    this.open_slot_editor(id, None, window, cx);
                }
                cx.notify();
            }))
            .child(t_with("settings.slots.add", &[("provider", &label)]));
        let message = panel.and_then(|p| p.message.clone());
        let access = self
            .automatic_accounts(id, &represented)
            .iter()
            .any(|r| r.action_required == "keychainAccess")
            .then(|| t("settings.copilot.rsKeychainNote"));
        div()
            .flex()
            .flex_col()
            .child(
                div()
                    .id(SharedString::from(format!("limit-slots-{id}")))
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.13))
                    .rounded(px(8.))
                    .children(list)
                    .child(add),
            )
            .children(message.map(|m| note(m).mt(px(4.))))
            .children(access.map(|m| note(m).mt(px(4.))))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    fn render_slot_row(
        &self,
        id: &'static str,
        form: &Value,
        slot: &PublicSlot,
        index: usize,
        count: usize,
        presentation: &crate::views::limits::prefs::AccountPresentation,
        provider_enabled: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = self.settings_panel.limits.panels.slots.get(id);
        let reading = self.row_reading(id, slot);
        let key = tm_core::limits::scope::account_selection_key(id, &slot_key(id, slot), "");
        let mask = self.limits.prefs.mask_emails;
        let name = presentation
            .labels
            .get(&key)
            .cloned()
            .filter(|l| !l.is_empty())
            .or_else(|| (!slot.label.is_empty()).then(|| slot.label.clone()))
            .or_else(|| {
                reading
                    .map(|r| r.account_email.clone())
                    .filter(|e| !e.is_empty())
                    .map(|e| if mask { crate::views::limits::present::mask_email_address(&e) } else { e })
            })
            .or_else(|| reading.map(|r| r.account_name.clone()).filter(|n| !n.is_empty()))
            .or_else(|| (!slot.account_name.is_empty()).then(|| slot.account_name.clone()))
            .unwrap_or_else(|| t_with("settings.slots.account", &[("fingerprint", &slot.fingerprint)]).to_string());
        let plan = reading.map(|r| r.plan_label.trim().to_string()).filter(|p| !p.is_empty() && *p != name);
        let word = credential_word(form);
        let status_id =
            account_status(slot.enabled, reading, slot.source == "remote" || provider_enabled, self.limits.probing > 0);
        let (status_text, tone) = account_status_text(status_id, form, reading);
        // `.slot-status`: a connected row names its lane instead (SP:1043–1045).
        let source = reading.map(crate::views::limits::present::source_label).unwrap_or_default();
        let status: SharedString =
            if status_id == "connected" && !source.is_empty() { source.clone().into() } else { status_text };
        let invalid = status_id == "invalid" && slot.source.is_empty();
        let renaming =
            panel.and_then(|p| p.renaming.as_ref()).filter(|(sid, _)| *sid == slot.id).map(|(_, i)| i.clone());
        let slot_id = slot.id.clone();
        let menu_open = panel.and_then(|p| p.menu.as_ref()) == Some(&slot.id);
        let icon = reading
            .and_then(|r| {
                limits_registry().get(id).and_then(|p| super::options::source_for_reading(&p.declaration().sources, r))
            })
            .map(|s| super::options::source_icon(s.kind));
        let name_line = match renaming {
            Some(input) => field_box(Some(&input)).into_any_element(),
            None => {
                let sid = slot_id.clone();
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
                            .text_color(if slot.enabled { theme::text() } else { theme::muted() })
                            .child(name.clone()),
                    )
                    .child(
                        div()
                            .id(SharedString::from(format!("limit-slot-rename-{id}-{}", slot.id)))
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
                                this.start_slot_rename(id, &sid, window, cx)
                            }))
                            .child(
                                svg().path(ui_icon("actions", "pencil-line")).size(px(10.)).text_color(theme::muted()),
                            ),
                    )
                    .into_any_element()
            }
        };
        let fix_id = slot_id.clone();
        let copy = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .child(name_line)
            .children(plan.map(|p| div().text_size(theme::ts(9.5)).text_color(theme::muted()).truncate().child(p)))
            .when(invalid, |el| {
                el.child(
                    div()
                        .id(SharedString::from(format!("limit-slot-fix-{id}-{}", slot.id)))
                        .test_support()
                        .mt(px(4.))
                        .text_size(theme::ts(10.))
                        .text_color(theme::accent())
                        .cursor_pointer()
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_slot_editor(id, Some(fix_id.clone()), window, cx)
                        }))
                        .child(t("settings.slots.replaceTitle")),
                )
            });
        let trigger_id = slot_id.clone();
        let more = div()
            .id(SharedString::from(format!("limit-slot-menu-{id}-{}", slot.id)))
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, format!("limit-slot-menu-{id}-{}", slot.id)))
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
                panel.menu = if panel.menu.as_ref() == Some(&trigger_id) { None } else { Some(trigger_id.clone()) };
                panel.confirm_remove = None;
                cx.notify();
            }))
            .child(svg().path(ui_icon("actions", "ellipsis")).size(px(12.)).text_color(theme::muted()));
        let menu = menu_open.then(|| self.render_slot_menu(id, slot, word, index, count, cx));
        let devices_open = panel.is_some_and(|p| p.devices_expanded.contains(&slot.id));
        let line = div()
            .id(SharedString::from(format!("limit-slot-{id}-{}", slot.id)))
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
            .child(super::options::status_cell_id(status_id, status, tone).when(devices_open, |el| el.invisible()))
            .child(div().relative().flex_none().child(more).children(menu));
        let devices = self.render_slot_devices(id, form, slot, reading, status_id, &source, devices_open, cx);
        match devices {
            None => line.into_any_element(),
            Some(devices) => div()
                .flex()
                .flex_col()
                .border_b_1()
                .border_color(theme::row_divider())
                .child(line.border_b_0())
                .child(div().pl(px(38.)).pr(px(10.)).pb(px(6.)).mt(px(-4.)).child(devices))
                .into_any_element(),
        }
    }

    /// `renderDevices(item, slot, reading, status, source)` (SP:850–935):
    /// the other devices that read this account, as a line of device
    /// tokens (a toggle when several), and, opened, one row per device with
    /// its status, "Updated …" and "Current quota source".
    #[allow(clippy::too_many_arguments)]
    fn render_slot_devices(
        &self,
        id: &'static str,
        form: &Value,
        slot: &PublicSlot,
        reading: Option<&LimitProvider>,
        status_id: &'static str,
        source: &str,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let members = self.slot_device_members(id, slot, reading);
        if members.is_empty() {
            return None;
        }
        let multiple = members.len() > 1;
        let devices = self.sync.device_rows();
        let device_json = |device_id: &str| devices.iter().find(|d| d["deviceId"].as_str() == Some(device_id));
        let token = |member: &DeviceMember| {
            let device = device_json(&member.device_id);
            let name = if member.local {
                t("settings.sync.panel.thisDevice").to_string()
            } else {
                device.map(crate::live_rate::tracker::device_label).unwrap_or_else(|| member.device_id.clone())
            };
            let detected = device.and_then(|d| d["deviceKind"].as_str()).unwrap_or("desktop");
            let saved = self.settings.sync.device_icon_override(&member.device_id);
            let kind = if saved == "auto" || saved.is_empty() { detected } else { saved };
            let icon = tm_core::device::DeviceKind::normalize(kind).icon_path();
            div()
                .flex()
                .items_center()
                .gap(px(4.))
                .min_w_0()
                .child(svg().path(SharedString::from(icon)).size(px(10.)).flex_none().text_color(theme::muted()))
                .child(div().min_w_0().truncate().child(name))
        };
        let slot_id = slot.id.clone();
        let summary = div()
            .id(SharedString::from(format!("limit-slot-devices-{id}-{}", slot.id)))
            .test_support()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .mt(px(4.))
            .text_size(theme::ts(9.5))
            .line_height(relative(1.4))
            .text_color(theme::muted())
            .children(members.iter().map(&token))
            .when(multiple, |el| {
                el.cursor_pointer().hover(|s| s.text_color(theme::text())).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                        if !panel.devices_expanded.remove(&slot_id) {
                            panel.devices_expanded.insert(slot_id.clone());
                        }
                        cx.notify();
                    },
                ))
            });
        let mut out = div().flex().flex_col().child(summary);
        if multiple && expanded {
            let now = chrono::Utc::now().timestamp_millis();
            let selected = self.remote_readings(id).into_iter().find(|r| slot_owns(id, slot, r)).cloned();
            let mut list = div().flex().flex_col().mt(px(8.));
            for member in &members {
                let member_status =
                    if member.local { status_id } else { account_status(true, member.reading.as_ref(), true, false) };
                let member_source = if member.local {
                    source.to_string()
                } else {
                    member.reading.as_ref().map(crate::views::limits::present::source_label).unwrap_or_default()
                };
                let (text, tone) = account_status_text(member_status, form, member.reading.as_ref());
                let shown: SharedString =
                    if member_status == "connected" && !member_source.is_empty() { member_source.into() } else { text };
                let time =
                    member.reading.as_ref().and_then(|r| r.updated_at_ms()).map(|at| {
                        t_with("settings.slots.deviceUpdated", &[("time", &relative_time(at, now))]).to_string()
                    });
                let current = selected.as_ref().is_some_and(|sel| {
                    sel.source_device_id == member.device_id
                        && sel.status == LimitStatus::Ok
                        && !sel.stale
                        && !member.reading.as_ref().is_some_and(|r| r.stale)
                });
                let note_text = [time, current.then(|| t("settings.slots.quotaSource").to_string())]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · ");
                let fix = member.local && slot.source.is_empty() && slot.enabled && member_status == "invalid";
                let fix_id = slot.id.clone();
                list = list.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .py(px(8.))
                        .border_t_1()
                        .border_color(theme::row_divider())
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .justify_between()
                                .gap(px(8.))
                                .child(div().min_w_0().text_size(theme::ts(10.)).child(token(member)))
                                .child(super::options::status_cell_id(member_status, shown, tone)),
                        )
                        .when(!note_text.is_empty(), |el| {
                            el.child(
                                div()
                                    .text_size(theme::ts(9.5))
                                    .line_height(relative(1.4))
                                    .text_color(theme::muted())
                                    .child(note_text),
                            )
                        })
                        .when(fix, |el| {
                            el.child(
                                div()
                                    .id(SharedString::from(format!("limit-slot-device-fix-{id}-{}", slot.id)))
                                    .test_support()
                                    .text_size(theme::ts(10.))
                                    .text_color(theme::accent())
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        this.open_slot_editor(id, Some(fix_id.clone()), window, cx)
                                    }))
                                    .child(t("settings.slots.replaceTitle")),
                            )
                        }),
                );
            }
            out = out.child(list);
        }
        Some(out.into_any_element())
    }

    /// The members `renderDevices` lists: other devices' observations of
    /// this account (from their own reading lists, then the aggregate),
    /// led by this device when it reads the account too.
    fn slot_device_members(&self, id: &str, slot: &PublicSlot, reading: Option<&LimitProvider>) -> Vec<DeviceMember> {
        if !self.sync.active() {
            return Vec::new();
        }
        let local = self.settings.device_id.clone().unwrap_or_default();
        let owners = if slot.source == "remote" { vec![slot.clone()] } else { self.panel_local_rows(id) };
        let matches = |row: &LimitProvider| {
            row.provider == id
                && !row.account_key.is_empty()
                && owners.iter().find(|o| slot_owns(id, o, row)).is_some_and(|o| o.id == slot.id)
        };
        let mut observed: Vec<(String, LimitProvider)> = Vec::new();
        for device in self.sync.device_rows() {
            let device_id = device["deviceId"].as_str().unwrap_or("").trim().to_string();
            if device_id.is_empty() || device_id == local {
                continue;
            }
            let rows: Vec<LimitProvider> = device["limits"]["providers"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| r["removed"] != Value::Bool(true))
                .filter_map(tm_core::limits::model::normalize_limit_provider)
                .filter(|r| matches(r))
                .collect();
            let candidate = rows
                .iter()
                .find(|r| reading.is_some_and(|reading| reading.source == r.source))
                .or_else(|| rows.first())
                .cloned();
            if let Some(mut candidate) = candidate {
                candidate.stale = candidate.stale || device["stale"] == Value::Bool(true);
                observed.push((device_id, candidate));
            }
        }
        for row in self.remote_readings(id) {
            let device = row.source_device_id.trim();
            if !device.is_empty() && device != local && matches(row) && !observed.iter().any(|(d, _)| d == device) {
                observed.push((device.to_string(), row.clone()));
            }
        }
        let mut members = Vec::new();
        if slot.source != "remote" && !observed.is_empty() {
            members.push(DeviceMember { device_id: local, reading: reading.cloned(), local: true });
        }
        members.extend(observed.into_iter().map(|(device_id, r)| DeviceMember {
            device_id,
            reading: Some(r),
            local: false,
        }));
        members
    }

    /// The row's action menu (`TokenMonitorActionMenu`).
    fn render_slot_menu(
        &self,
        id: &'static str,
        slot: &PublicSlot,
        word: &str,
        index: usize,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let confirming =
            self.settings_panel.limits.panels.slots.get(id).and_then(|p| p.confirm_remove.as_ref()) == Some(&slot.id);
        let item = |key: &str, label: SharedString, destructive: bool| {
            div()
                .id(SharedString::from(format!("limit-slot-action-{key}-{id}-{}", slot.id)))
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
        let sid = slot.id.clone();
        let (s1, s2, s3, s4, s5, s6) = (sid.clone(), sid.clone(), sid.clone(), sid.clone(), sid.clone(), sid.clone());
        let enabled = slot.enabled;
        let discovered = is_discovered(&slot.id);
        // Another device's account, or a session from the environment
        // (`canPause: false`, `removable: false`, no replace).
        let remote = slot.source == "remote" || slot.source == "environment";
        let menu_note = |key: &str, args: &[(&str, &str)]| {
            div()
                .px(px(8.))
                .py(px(5.))
                .max_w(px(220.))
                .text_size(theme::ts(9.5))
                .line_height(relative(1.4))
                .text_color(theme::muted())
                .child(t_with(key, args))
        };
        deferred(
            anchored().snap_to_window_with_margin(px(8.)).child(
                div()
                    .id(SharedString::from(format!("limit-slot-menu-popup-{id}-{sid}")))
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
                            format!("limit-slot-menu-{id}-{sid}"),
                            cx.listener(move |this, _, _, cx| {
                                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                                panel.menu = None;
                                panel.confirm_remove = None;
                                cx.notify();
                            }),
                        )
                    })
                    .child(item("rename", t("settings.slots.rename"), false).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.close_slot_menu(id);
                            this.start_slot_rename(id, &s1, window, cx);
                        },
                    )))
                    .when(!discovered && !remote, |el| {
                        el.child(item("replace", t(&format!("settings.slots.replace{word}")), false).on_click(
                            cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.close_slot_menu(id);
                                this.open_slot_editor(id, Some(s2.clone()), window, cx);
                            }),
                        ))
                    })
                    .when(!remote, |el| {
                        el.child(
                            item(
                                "pause",
                                t(if enabled { "settings.slots.pause" } else { "settings.slots.resume" }),
                                false,
                            )
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.close_slot_menu(id);
                                let target = s3.clone();
                                if is_discovered(&target) {
                                    this.commit_ambient(id, &target, None, Some(!enabled), cx);
                                    return;
                                }
                                this.commit_slots(
                                    id,
                                    true,
                                    move |_, mut records| {
                                        store::edit_slot(&mut records, &target, |r| r["enabled"] = json!(!enabled));
                                        Ok((records, None))
                                    },
                                    cx,
                                    |_, _, _| {},
                                );
                            })),
                        )
                    })
                    .when(!remote, |el| el.child(separator()))
                    .when(index > 0, |el| {
                        el.child(item("up", t("settings.slots.up"), false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.close_slot_menu(id);
                                this.move_slot(id, &s4, true, cx);
                            },
                        )))
                    })
                    .when(index + 1 < count, |el| {
                        el.child(item("down", t("settings.slots.down"), false).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.close_slot_menu(id);
                                this.move_slot(id, &s5, false, cx);
                            },
                        )))
                    })
                    .when(!discovered && !remote, |el| el.child(separator()))
                    .when(!discovered && !remote, |el| {
                        el.child(
                            item(
                                "remove",
                                t(if confirming { "settings.slots.confirmRemove" } else { "settings.slots.remove" }),
                                true,
                            )
                            .when(confirming, |el| {
                                el.bg({
                                    let mut c = theme::red();
                                    c.a = 0.12;
                                    c
                                })
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                                if panel.confirm_remove.as_ref() != Some(&s6) {
                                    panel.confirm_remove = Some(s6.clone());
                                    cx.notify();
                                    return;
                                }
                                this.close_slot_menu(id);
                                let target = s6.clone();
                                this.commit_slots(
                                    id,
                                    true,
                                    move |_, mut records| {
                                        records
                                            .retain(|r| r.get("id").and_then(Value::as_str) != Some(target.as_str()));
                                        Ok((records, None))
                                    },
                                    cx,
                                    |_, _, _| {},
                                );
                            })),
                        )
                    })
                    // `slot-remote-note` (SP:727–729) and the discovered
                    // account's note (SP:1065–1068).
                    .when(slot.source == "remote", |el| el.child(menu_note("settings.slots.remoteNote", &[])))
                    .when(slot.source == "environment", |el| el.child(menu_note("settings.slots.environment", &[])))
                    .when(discovered, |el| {
                        el.child(menu_note("settings.slots.discovered", &[("source", &slot.source_name)]))
                    }),
            ),
        )
        .with_priority(2)
        .into_any_element()
    }

    fn close_slot_menu(&mut self, id: &'static str) {
        let panel = self.settings_panel.limits.panels.slots.entry(id).or_default();
        panel.menu = None;
        panel.confirm_remove = None;
    }

    /// `move(id, 'up' | 'down')`: the saved order and the shared
    /// presentation order.
    fn move_slot(&mut self, id: &'static str, slot_id: &str, up: bool, cx: &mut Context<Self>) {
        let mut order: Vec<PublicSlot> = self.panel_rows(id);
        let Some(index) = order.iter().position(|s| s.id == slot_id) else { return };
        let target = if up { index.checked_sub(1) } else { (index + 1 < order.len()).then_some(index + 1) };
        let Some(target) = target else { return };
        order.swap(index, target);
        let keys: Vec<Value> = order
            .iter()
            .map(|s| json!(tm_core::limits::scope::account_selection_key(id, &slot_key(id, s), "")))
            .collect();
        self.edit_presentation(
            id,
            |group| {
                group.insert("order".into(), Value::Array(keys));
            },
            cx,
        );
        let ids: Vec<String> = order.iter().map(|s| s.id.clone()).collect();
        self.commit_slots(
            id,
            false,
            move |_, records| {
                let mut sorted = records.clone();
                sorted.sort_by_key(|r| {
                    r.get("id")
                        .and_then(Value::as_str)
                        .and_then(|i| ids.iter().position(|x| x == i))
                        .unwrap_or(usize::MAX)
                });
                Ok((sorted, None))
            },
            cx,
            |_, _, _| {},
        );
    }

    /// Inline rename (`editLabel`): Enter saves, Escape cancels.
    fn start_slot_rename(&mut self, id: &'static str, slot_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(slot) = self.panel_rows(id).into_iter().find(|s| s.id == slot_id) else {
            return;
        };
        let key = tm_core::limits::scope::account_selection_key(id, &slot_key(id, &slot), "");
        let current = self
            .limits
            .prefs
            .account_presentation
            .get(id)
            .and_then(|p| p.labels.get(&key).cloned())
            .unwrap_or_else(|| slot.label.clone());
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("settings.slots.rename")).default_value(current.clone())
        });
        input.update(cx, |s, cx| s.focus(window, cx));
        let sid = slot_id.to_string();
        let sub = cx.subscribe(&input, move |this, input, event: &InputEvent, cx| match event {
            InputEvent::PressEnter { .. } => {
                let label = input.read(cx).value().trim().to_string();
                this.finish_slot_rename(id, &sid, Some(label), cx);
            }
            InputEvent::Blur => {
                let label = input.read(cx).value().trim().to_string();
                this.finish_slot_rename(id, &sid, Some(label), cx);
            }
            _ => {}
        });
        let panels = &mut self.settings_panel.limits.panels;
        panels.subscriptions.push(sub);
        panels.slots.entry(id).or_default().renaming = Some((slot_id.to_string(), input));
        cx.notify();
    }

    fn finish_slot_rename(&mut self, id: &'static str, slot_id: &str, label: Option<String>, cx: &mut Context<Self>) {
        let panel = self.settings_panel.limits.panels.slots.entry(id).or_default();
        if panel.renaming.as_ref().map(|(s, _)| s.as_str()) != Some(slot_id) {
            return;
        }
        panel.renaming = None;
        let Some(label) = label.map(|l| tm_core::limits::model::normalize_account_label(&l)) else {
            cx.notify();
            return;
        };
        let Some(slot) = self.panel_rows(id).into_iter().find(|s| s.id == slot_id) else { return };
        if slot.label == label {
            cx.notify();
            return;
        }
        let key = tm_core::limits::scope::account_selection_key(id, &slot_key(id, &slot), "");
        self.edit_presentation(
            id,
            |group| {
                let labels = group.entry("labels").or_insert_with(|| json!({}));
                if let Some(map) = labels.as_object_mut() {
                    map.insert(key.clone(), json!(label));
                }
            },
            cx,
        );
        if is_discovered(slot_id) {
            self.commit_ambient(id, slot_id, Some(label), None, cx);
            return;
        }
        if is_remote(slot_id) || slot.source == "environment" {
            // Another device's account (or the environment's session): only
            // its shared name changes here.
            cx.notify();
            return;
        }
        let target = slot_id.to_string();
        let saved = label.clone();
        self.commit_slots(
            id,
            false,
            move |_, mut records| {
                store::edit_slot(&mut records, &target, |r| {
                    r["label"] = json!(saved);
                    r["localLabel"] = json!(saved);
                });
                Ok((records, None))
            },
            cx,
            |_, _, _| {},
        );
    }

    fn close_slot_editor(&mut self, id: &'static str) {
        if let Some(panel) = self.settings_panel.limits.panels.slots.get_mut(id) {
            panel.editor = None;
        }
    }

    /// `openEditor(slot)`: the account form with fresh (masked) inputs.
    fn open_slot_editor(
        &mut self,
        id: &'static str,
        replacing: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = form(id) else { return };
        let mut inputs = HashMap::new();
        let mut selects = HashMap::new();
        let existing = replacing.as_ref().and_then(|sid| {
            self.settings_panel.limits.panels.slots.get(id).and_then(|p| p.slots.iter().find(|s| &s.id == sid)).cloned()
        });
        for field in form["fields"].as_array().into_iter().flatten() {
            let key = text(&field["key"]).to_string();
            // New Volcengine accounts use one credential set per slot.
            if replacing.is_none() && id == "volcengine" && key.starts_with("volcengineAgent") {
                continue;
            }
            if field["input"] == "select" {
                let initial = existing
                    .as_ref()
                    .and_then(|s| s.form_values.get(&key).cloned())
                    .or_else(|| field["options"][0]["value"].as_str().map(str::to_string))
                    .unwrap_or_default();
                selects.insert(key, initial);
                continue;
            }
            let secret = field["secret"] != Value::Bool(false);
            let placeholder = field["placeholderKey"]
                .as_str()
                .map(t)
                .or_else(|| field["placeholder"].as_str().map(|p| SharedString::from(p.to_string())));
            let initial = existing.as_ref().and_then(|s| s.form_values.get(&key).cloned()).filter(|_| !secret);
            let input = cx.new(|cx| {
                let mut state = InputState::new(window, cx);
                if secret {
                    state = state.masked(true);
                }
                if let Some(p) = placeholder.clone() {
                    state = state.placeholder(p);
                }
                if let Some(v) = initial.clone() {
                    state = state.default_value(v);
                }
                state
            });
            inputs.insert(key, input);
        }
        if id == "claude" {
            // `editClaudeWebAccount`: the saved account's own organization, or
            // none until a new session's are discovered.
            let org = existing.as_ref().and_then(|s| s.form_values.get("claudeWebOrganizationId").cloned());
            self.settings_panel.limits.claude_choices = org
                .filter(|o| !o.is_empty())
                .map(|o| {
                    let name = existing.as_ref().map(|s| s.account_name.clone()).filter(|n| !n.is_empty());
                    vec![tm_limits::providers::claude::OrganizationChoice {
                        name: name.unwrap_or_else(|| o.clone()),
                        id: o,
                        plan: String::new(),
                    }]
                })
                .unwrap_or_default();
        }
        let name = cx.new(|cx| InputState::new(window, cx).placeholder(t("settings.slots.optionalName")));
        let choice = form["credentialChoice"]["fields"][0].as_str().map(str::to_string);
        let panel = self.settings_panel.limits.panels.slots.entry(id).or_default();
        panel.editor = Some(Editor { replacing, name, inputs, selects, choice, verdict: None, different: false });
        panel.message = None;
        cx.notify();
    }

    /// `.slot-editor`: title, optional name, the form's blocks (notes,
    /// steps, fields), Open / Save, the verdict line.
    fn render_slot_editor(&self, id: &'static str, form: &Value, label: &str, cx: &mut Context<Self>) -> AnyElement {
        let Some(editor) = self.settings_panel.limits.panels.slots.get(id).and_then(|p| p.editor.as_ref()) else {
            return div().into_any_element();
        };
        let replacing = editor.replacing.is_some();
        let choice = editor.choice.clone();
        let selects = editor.selects.clone();
        let fields: BTreeMap<String, &Value> =
            form["fields"].as_array().into_iter().flatten().map(|f| (text(&f["key"]).to_string(), f)).collect();
        let mut body: Vec<AnyElement> = Vec::new();
        let title = t_with(
            if replacing { "settings.slots.replaceTitle" } else { "settings.slots.addTitle" },
            &[("provider", label)],
        );
        body.push(
            div()
                .mb(px(12.))
                .text_size(theme::ts(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title)
                .into_any_element(),
        );
        if !replacing && id != "claude" {
            body.push(div().mb(px(12.)).flex().child(field_box(Some(&editor.name))).into_any_element());
        }
        // `form.credentialChoice`: which credential this account uses.
        if let Some(spec) = form["credentialChoice"].as_object() {
            let options: Vec<(String, SharedString)> = spec
                .get("fields")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|key| {
                    let field = fields.get(key);
                    let label_key = field
                        .and_then(|f| f["labelKey"].as_str().or(f["ariaLabelKey"].as_str()))
                        .unwrap_or("settings.limits.capability.apiKey");
                    (key.to_string(), t(label_key))
                })
                .collect();
            let pick: PickFn = Rc::new(move |this, value, _, cx| {
                if let Some(editor) =
                    this.settings_panel.limits.panels.slots.get_mut(id).and_then(|p| p.editor.as_mut())
                {
                    editor.choice = Some(value.to_string());
                }
                cx.notify();
            });
            body.push(self.editor_row(
                t(spec.get("labelKey").and_then(Value::as_str).unwrap_or("settings.common.credentialKind")),
                dyn_select(
                    self,
                    format!("limit-slot-choice-{id}").into(),
                    choice.as_deref().unwrap_or(""),
                    options,
                    pick,
                    cx,
                ),
            ));
        }
        let blocks: Vec<&Value> = form["top"]
            .as_array()
            .into_iter()
            .flatten()
            .chain(form["manual"].as_array().into_iter().flatten())
            .collect();
        for block in blocks {
            if !block_visible(block, &selects, choice.as_deref()) {
                continue;
            }
            if let Some(key) = block["note"].as_str() {
                body.push(note(t(key)).my(px(10.)).line_height(relative(1.65)).into_any_element());
            } else if let Some(steps) = block["steps"].as_array() {
                let lines = steps.iter().enumerate().map(|(i, step)| {
                    div()
                        .flex()
                        .gap(px(4.))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(format!("{}.", i + 1)))
                        .child(div().flex_1().min_w_0().child(step_text(step, &selects)))
                });
                body.push(
                    div()
                        .my(px(10.))
                        .flex()
                        .flex_col()
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.65))
                        .text_color(theme::muted())
                        .children(lines)
                        .into_any_element(),
                );
            } else if let Some(key) = block["field"].as_str()
                && let Some(field) = fields.get(key)
            {
                if id == "claude" && key == "claudeWebOrganizationId" {
                    body.extend(self.claude_organization_row(&selects, cx));
                } else if field["input"] == "select" {
                    let options: Vec<(String, SharedString)> = field["options"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|o| {
                            (
                                text(&o["value"]).to_string(),
                                o["labelKey"].as_str().map(t).unwrap_or_else(|| text(&o["label"]).to_string().into()),
                            )
                        })
                        .collect();
                    let field_key = key.to_string();
                    let pick: PickFn = Rc::new(move |this, value, _, cx| {
                        if let Some(editor) =
                            this.settings_panel.limits.panels.slots.get_mut(id).and_then(|p| p.editor.as_mut())
                        {
                            editor.selects.insert(field_key.clone(), value.to_string());
                        }
                        cx.notify();
                    });
                    let value = selects.get(key).cloned().unwrap_or_default();
                    body.push(self.editor_row(
                        t(field["labelKey"].as_str().unwrap_or("settings.common.credentialKind")),
                        dyn_select(self, format!("limit-slot-field-{id}-{key}").into(), &value, options, pick, cx),
                    ));
                } else if let Some(input) = editor.inputs.get(key) {
                    let label = field["labelKey"].as_str().map(t);
                    body.push(
                        div()
                            .my(px(6.))
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .children(
                                label.map(|l| div().text_size(theme::ts(10.5)).text_color(theme::text()).child(l)),
                            )
                            .child(div().flex().child(field_box(Some(input))))
                            .into_any_element(),
                    );
                }
            }
        }
        let url = open_url(form, &selects, choice.as_deref());
        let open_key = form["openKey"].as_str().unwrap_or("settings.limits.sources.details");
        let save_key = form["saveKey"].as_str().unwrap_or("settings.common.save");
        let mut actions = div().mt(px(12.)).flex().flex_wrap().gap(px(6.));
        if let Some(url) = url {
            actions = actions.child(
                action_button(SharedString::from(format!("limit-slot-open-{id}")), t(open_key))
                    .on_click(move |_, _, cx| cx.open_url(&url)),
            );
        }
        let busy = self.settings_panel.limits.panels.slots.get(id).is_some_and(|p| p.busy);
        actions = actions
            .child(
                action_button(SharedString::from(format!("limit-slot-save-{id}")), t(save_key))
                    .border_color(alpha(theme::accent_rgb(), 0.4))
                    .bg(alpha(theme::accent_rgb(), 0.14))
                    .text_color(theme::accent())
                    .when(busy, |el| el.opacity(0.5))
                    .when(!busy, |el| {
                        el.on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.submit_slot_editor(id, false, cx)),
                        )
                    }),
            )
            .child(
                action_button(SharedString::from(format!("limit-slot-cancel-{id}")), t("settings.slots.cancel"))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.close_slot_editor(id);
                        cx.notify();
                    })),
            );
        body.push(actions.into_any_element());
        if let Some(verdict) = editor.verdict.clone() {
            body.push(
                div().mt(px(6.)).text_size(theme::ts(10.)).text_color(theme::red()).child(verdict).into_any_element(),
            );
        }
        if editor.different {
            body.push(
                div()
                    .mt(px(6.))
                    .flex()
                    .child(
                        action_button(
                            SharedString::from(format!("limit-slot-add-different-{id}")),
                            t("settings.slots.addDifferent"),
                        )
                        .when(!busy, |el| {
                            el.on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.submit_slot_editor(id, true, cx)),
                            )
                        }),
                    )
                    .into_any_element(),
            );
        }
        div()
            .id(SharedString::from(format!("limit-slot-editor-{id}")))
            .px(px(12.))
            .py(px(14.))
            .border_b_1()
            .border_color(theme::row_divider())
            .flex()
            .flex_col()
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .children(body)
            .into_any_element()
    }

    /// `.settings-row`: a label and a control on one line.
    pub(super) fn editor_row(&self, label: SharedString, control: AnyElement) -> AnyElement {
        div()
            .my(px(8.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .child(div().min_w_0().text_size(theme::ts(10.5)).child(label))
            .child(control)
            .into_any_element()
    }

    /// Save the editor's draft (`add` / `replace`): the provider checks
    /// it first (`saveCredential`'s probe with `deps.probe`), a rejected
    /// credential is not saved, an unanswered check saves with a note.
    /// `as_new` adds a replacement that proved another account as its own
    /// account (`addDifferent`).
    fn submit_slot_editor(&mut self, id: &'static str, as_new: bool, cx: &mut Context<Self>) {
        if id == "claude" {
            return self.submit_claude_editor(as_new, cx);
        }
        let Some(editor) = self.settings_panel.limits.panels.slots.get(id).and_then(|p| p.editor.as_ref()) else {
            return;
        };
        let mut values = Values::new();
        let choice = editor.choice.clone();
        let choice_fields: Vec<String> = form(id)
            .and_then(|f| f["credentialChoice"]["fields"].as_array())
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        for (key, input) in &editor.inputs {
            // Only the chosen credential is submitted (`whenCredential`).
            if choice_fields.contains(key) && choice.as_ref() != Some(key) {
                continue;
            }
            values.insert(key.clone(), input.read(cx).value().to_string());
        }
        for (key, value) in &editor.selects {
            values.insert(key.clone(), value.clone());
        }
        let replacing = if as_new { None } else { editor.replacing.clone() };
        let label = editor.name.read(cx).value().trim().to_string();
        let provider_label = tm_core::limits::catalog::provider_settings_label(id).to_string();
        let activate = !self.enabled_limit_ids().contains(&id);
        // The probe sees this app's non-secret provider settings plus the draft.
        let base = self.settings.limits_config().settings;
        if let Some(editor) = self.settings_panel.limits.panels.slots.get_mut(id).and_then(|p| p.editor.as_mut()) {
            editor.verdict = None;
            editor.different = false;
        }
        self.commit_slots(
            id,
            true,
            move |decl, records| {
                let draft = store::draft_values(decl, &records, &values, replacing.as_deref())?;
                let provider = limits_registry().get(decl.id).ok_or(SaveRefusal::NotFound)?;
                let probe = store::probe_draft(provider, &base, &draft);
                if !probe.verdict().saves() {
                    return Err(SaveRefusal::Rejected(store::rejected_status(&probe.status)));
                }
                let next = store::save_slot(decl, records, &draft, replacing.as_deref(), &label, Some(&probe))?;
                Ok((next, Some(probe.status)))
            },
            cx,
            move |this, result, cx| {
                let panel = this.settings_panel.limits.panels.slots.entry(id).or_default();
                match result {
                    Ok(status) => {
                        panel.editor = None;
                        let valid = status.as_deref().map(tm_limits::credentials::credential_verdict)
                            == Some(tm_limits::credentials::CredentialVerdict::Valid);
                        panel.message = (!valid).then(|| {
                            t_with("settings.common.credentialSavedUnconfirmed", &[("provider", &provider_label)])
                        });
                        // A saved credential turns collection on for its provider.
                        if activate {
                            this.activate_limit_provider(id);
                        }
                    }
                    Err(refusal) => {
                        // The slot editor words refusals with the shared keys,
                        // not the form's `messages` (SP:427–428).
                        let mut different = false;
                        let verdict = match refusal {
                            SaveRefusal::Required => {
                                t_with("settings.common.credentialRequired", &[("provider", &provider_label)])
                            }
                            SaveRefusal::InvalidFormat => {
                                t_with("settings.common.credentialInvalidFormat", &[("provider", &provider_label)])
                            }
                            SaveRefusal::Rejected(_) => {
                                t_with("settings.common.credentialRejected", &[("provider", &provider_label)])
                            }
                            SaveRefusal::Duplicate => t("settings.slots.duplicate"),
                            SaveRefusal::DifferentAccount => {
                                different = true;
                                t("settings.slots.differentAccount")
                            }
                            SaveRefusal::SlotLimit => t_with(
                                "settings.slots.slotLimit",
                                &[("limit", &tm_limits::account_slots::MAX_ACCOUNT_SLOTS.to_string())],
                            ),
                            SaveRefusal::NotFound => t("settings.slots.failed"),
                        };
                        if let Some(editor) = panel.editor.as_mut() {
                            editor.verdict = Some(verdict);
                            editor.different = different;
                        }
                    }
                }
                cx.notify();
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn forms_load_and_resolve_urls() {
        let zai = form("zai").expect("zai form");
        let mut selects = HashMap::new();
        selects.insert("zaiApiRegion".to_string(), "bigmodel-cn".to_string());
        assert_eq!(open_url(zai, &selects, None).as_deref(), Some("https://bigmodel.cn/coding-plan/personal/usage"));
        assert_eq!(credential_word(form("mistral").unwrap()), "Cookie");
        assert_eq!(credential_word(form("openrouter").unwrap()), "Key");
        assert!(form("antigravity").is_none(), "custom forms are hand-built");
        let qoder = form("qoder").unwrap();
        selects.insert("qoderSite".to_string(), "cn".to_string());
        let step = &qoder["manual"][1]["steps"][0];
        assert!(step_text(step, &selects).contains("qoder.com.cn/account/usage"));
    }
}
