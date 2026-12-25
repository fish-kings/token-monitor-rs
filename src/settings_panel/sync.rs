//! Multi-device Sync section (`#syncSettingsDetails`): the sync map with the
//! method picker, the target node for each mode (client connection status
//! and Hub build, hosted Hub status, addresses and shared secret, iCloud),
//! the connection / device form, the synced device list, and the upload
//! frequency (`syncHubModeUi`, `renderHubStatus`, `renderSyncPanel`,
//! `renderSyncPanelConnection`, `renderHubBuildStatus`, `renderHubAddresses`
//! in upstream `app.js`; `.sync-*` / `.hub-*` rules in `styles.css`).
//!
//! Secrets are never shown: the client secret field is a write-only masked
//! input with a "Configured" state, and the host secret shows masked with a
//! copy button. Hub profiles (`syncHubProfileControls`), the synced
//! device list's icon picker and Remove button, and Additional sync
//! (`syncContentForm.js`) are here too.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use super::controls::{SelectOption, item_desc, item_title, note, page_card, settings_item, switch};
use super::help::SYNC_TITLE_HELP;
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::settings::sync::{HubMode, SyncSettings};
use crate::sync::host::order_addresses;
use crate::sync::posted::forget_if_moved;
use crate::theme::{self, alpha};

/// `t` with `{name}` arguments.
fn tx(key: &str, args: &[(&str, &str)]) -> SharedString {
    t_with(key, args)
}

/// `STREAM_REASON_KEYS`
fn stream_reason_key(reason: &str) -> Option<&'static str> {
    Some(match reason {
        "disconnected" => "settings.sync.offline.disconnected",
        "dns" => "settings.sync.offline.dns",
        "network" => "settings.sync.offline.network",
        "refused" => "settings.sync.offline.refused",
        "server_error" => "settings.sync.offline.serverError",
        "timeout" => "settings.sync.offline.timeout",
        "unauthorized" => "settings.sync.offline.unauthorized",
        "unreachable" => "settings.sync.offline.unreachable",
        _ => return None,
    })
}

/// `#syncContentTitleHelpPopover`
fn sync_title_help(text: &impl Fn(&str) -> SharedString) -> Vec<AnyElement> {
    let code = |value: &'static str| {
        div()
            .mt(px(7.))
            .py(px(6.))
            .px(px(8.))
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.12))
            .rounded(px(4.))
            .bg(alpha(theme::overlay_rgb(), 0.04))
            .font_family("Menlo")
            .text_size(theme::ts(9.5))
            .line_height(relative(1.5))
            .text_color(theme::text())
            .child(value)
    };
    let term = |first: bool, title: SharedString, body: &str, value: Option<&'static str>| {
        let title = div()
            .when(!first, |el| el.mt(px(14.)))
            .text_size(theme::ts(10.5))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(relative(1.4))
            .child(title);
        let body = div().mt(px(5.)).text_color(theme::muted()).child(text(body)).children(value.map(code));
        div().child(title).child(body)
    };
    let node = t("settings.sync.hubBuild.targetNode");
    let worker = t("settings.sync.hubBuild.targetWorker");
    vec![
        div()
            .text_size(theme::ts(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .line_height(relative(1.4))
            .child(text("helpTitle"))
            .into_any_element(),
        div()
            .mt(px(12.))
            .child(term(true, text("helpDesktop"), "helpDesktopBody", None))
            .child(term(false, node, "helpNodeBody", Some("TOKEN_MONITOR_SYNC_SESSION_TITLES=1")))
            .child(term(false, worker, "helpWorkerBody", Some("TOKEN_MONITOR_SYNC_SESSION_TITLES")))
            .into_any_element(),
        div()
            .mt(px(12.))
            .pt(px(10.))
            .border_t_1()
            .border_color(alpha(theme::line_rgb(), 0.14))
            .text_size(theme::ts(9.5))
            .text_color(theme::muted())
            .child(text("helpAfter"))
            .into_any_element(),
    ]
}

/// `SYNC_UPLOAD_INTERVAL_KEYS`
fn interval_key(ms: u64) -> Option<&'static str> {
    match ms {
        600_000 => Some("settings.sync.uploadInterval.10m"),
        1_200_000 => Some("settings.sync.uploadInterval.20m"),
        1_800_000 => Some("settings.sync.uploadInterval.30m"),
        _ => None,
    }
}

/// `relativeAgeLabel(value)` for an ISO timestamp.
fn age_label(iso: &str, now: i64) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(at) => tm_core::device::relative_age_label((now - at.timestamp_millis()).max(0)),
        Err(_) => String::new(),
    }
}

/// `hubBuildPresentation.targetKey`
fn build_target_key(runtime: &str, deployment: Option<&str>) -> &'static str {
    match (runtime, deployment) {
        ("cloudflare-worker", _) => "settings.sync.hubBuild.targetWorker",
        ("node-hub", Some("app")) => "settings.sync.hubBuild.targetAppHosted",
        ("node-hub", Some("standalone")) => "settings.sync.hubBuild.targetStandalone",
        ("node-hub", _) => "settings.sync.hubBuild.targetNode",
        _ => "settings.sync.hubBuild.targetHub",
    }
}

/// Per-visit state of the Sync section.
#[derive(Default)]
pub struct SyncPanelState {
    pub hub_url: Option<Entity<InputState>>,
    pub secret: Option<Entity<InputState>>,
    pub device_id: Option<Entity<InputState>>,
    pub port: Option<Entity<InputState>>,
    pub https_url: Option<Entity<InputState>>,
    /// `#hubProfileNameInput`
    pub profile_name: Option<Entity<InputState>>,
    /// `hubProfileAdding`
    pub adding: bool,
    /// `clientConnectionEditing`
    pub editing: bool,
    /// `hubAddressesExpanded`
    pub addresses_expanded: bool,
    /// `#hubHttpsBody` open.
    pub https_open: bool,
    /// `#syncConnectionSaveError` / HTTPS address error.
    pub error: Option<SharedString>,
    /// The value just copied (feedback on the copy button).
    pub copied: Option<String>,
    /// The device whose icon picker is open.
    pub icon_menu: Option<String>,
    /// `#syncContentDetails` open.
    pub content_open: bool,
    /// The session-title privacy confirmation (`showDecision`) is open.
    pub content_confirm: bool,
    pub remove_confirm: RemoveConfirm,
    /// The window losing focus blurs the armed button.
    blur: Option<Subscription>,
    pub(crate) _subscriptions: Vec<Subscription>,
}

/// The Device ID the form saves. An emptied field is no rename in client mode
/// (`prepareHubProfilePatch`) and the hostname's ID elsewhere (`defaultDeviceId()`).
fn typed_device_id(typed: &str, current: Option<&str>, mode: HubMode, default: Option<&str>) -> Option<String> {
    match (typed.trim(), current) {
        ("", None) => None,
        ("", Some(current)) if mode == HubMode::Client => Some(current.to_string()),
        ("", Some(current)) => Some(default.unwrap_or(current).to_string()),
        (typed, _) => Some(typed.to_string()),
    }
}

/// `defaultDeviceId()`
fn local_device_name() -> Option<String> {
    crate::views::devices::local_device().map(|d| d.record(None).device_id)
}

/// The Remove button waiting for its second click (`data-confirm`).
#[derive(Default)]
pub struct RemoveConfirm {
    armed: Option<(String, u64)>,
    /// Tells one arming from the next, so each keeps its own deadline.
    serial: u64,
}

impl RemoveConfirm {
    fn is_armed(&self, id: &str) -> bool {
        self.armed.as_ref().is_some_and(|(armed, _)| armed == id)
    }

    /// A click on `id`'s button: `None` confirms, `Some` arms it and is what
    /// [`Self::expire`] takes three seconds later. A confirmed button stays
    /// armed until the removal ends.
    fn click(&mut self, id: &str) -> Option<u64> {
        if self.is_armed(id) {
            return None;
        }
        self.serial += 1;
        self.armed = Some((id.to_string(), self.serial));
        Some(self.serial)
    }

    fn expire(&mut self, serial: u64) -> bool {
        self.armed.take_if(|(_, armed)| *armed == serial).is_some()
    }

    pub fn reset(&mut self) -> bool {
        self.armed.take().is_some()
    }

    pub fn keep_if(&mut self, keep: impl FnOnce(&str) -> bool) {
        if self.armed.as_ref().is_some_and(|(id, _)| !keep(id)) {
            self.armed = None;
        }
    }
}

/// One row of the synced device list (`syncDevicePanel.deviceRows`).
struct PanelRow {
    key: String,
    name: String,
    platform: String,
    meta: String,
    synced_at: String,
    is_local: bool,
    stale: bool,
    /// `deviceKind` as the device reports it (`computer` when unknown).
    device_kind: String,
}

/// `HUB_PROFILE_ADD_VALUE`
const HUB_PROFILE_ADD_VALUE: &str = "__add__";

/// `DEVICE_DELETE_CONFIRMATION_MS`
const DEVICE_DELETE_CONFIRMATION_MS: u64 = 3_000;
/// The icon picker's `choices`.
const DEVICE_ICON_CHOICES: [&str; 7] = ["desktop", "laptop", "mini", "workstation", "linux", "server", "cloud"];

/// `deviceRows(devices, {localDeviceId})`: this device first, then online
/// devices by most recent sync, then offline ones.
fn panel_rows(devices: &[Value], local_id: &str) -> Vec<PanelRow> {
    let s = |d: &Value, k: &str| d.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let mut rows: Vec<PanelRow> = devices
        .iter()
        .filter(|d| !s(d, "deviceId").is_empty())
        .map(|d| {
            let key = s(d, "deviceId");
            let is_local = !local_id.is_empty() && key == local_id;
            let record = tm_sync::aggregate::device_view_record(d, "today");
            let runtime = tm_core::device::runtime_label(&s(d, "agentRuntime"));
            let version = s(d, "agentVersion");
            let version = [runtime, if version.is_empty() { String::new() } else { format!("v{version}") }]
                .into_iter()
                .filter(|p| !p.is_empty())
                .collect::<Vec<_>>()
                .join(" ");
            let platform = tm_core::device::platform_label(&s(d, "platform"), &s(d, "osName"), &s(d, "osVersion"));
            let meta = [platform, version].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
            // `syncedAt`: the Hub's copy of this device when known.
            let synced_at = if is_local && d.get("hubReceivedAt").is_some() {
                s(d, "hubReceivedAt")
            } else {
                Some(s(d, "receivedAt")).filter(|v| !v.is_empty()).unwrap_or_else(|| s(d, "updatedAt"))
            };
            PanelRow {
                name: record.label(),
                platform: s(d, "platform"),
                meta,
                synced_at,
                is_local,
                stale: d.get("stale") == Some(&Value::Bool(true)),
                device_kind: tm_core::device::DeviceKind::normalize(&s(d, "deviceKind")).id().to_string(),
                key,
            }
        })
        .collect();
    let ts = |v: &str| chrono::DateTime::parse_from_rfc3339(v).map(|d| d.timestamp_millis()).unwrap_or(0);
    rows.sort_by(|a, b| {
        b.is_local
            .cmp(&a.is_local)
            .then(a.stale.cmp(&b.stale))
            .then(ts(&b.synced_at).cmp(&ts(&a.synced_at)))
            .then(a.key.cmp(&b.key))
    });
    rows
}

/// `.sync-node-icon` tinted with the node colour.
fn node_icon(path: SharedString, color: Rgba, dashed: bool) -> Div {
    div()
        .size(px(30.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .map(|el| {
            if dashed {
                el.border_1().border_dashed().border_color(alpha(theme::line_rgb(), 0.4))
            } else {
                el.bg(Rgba { a: 0.12, ..color }).border_1().border_color(Rgba { a: 0.3, ..color })
            }
        })
        .child(svg().path(path).size(px(15.)).text_color(if dashed { theme::muted() } else { color }))
}

/// `.sync-node`: icon column and text column.
fn sync_node(icon: Div, text: Div) -> Div {
    div().flex().items_start().gap(px(10.)).min_w_0().child(icon).child(text.flex_1().min_w_0())
}

fn node_title(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(theme::ts(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(relative(1.4))
        .text_color(theme::text())
        .child(text.into())
}

fn node_sub(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::ts(10.)).line_height(relative(1.45)).text_color(theme::muted()).child(text.into())
}

/// `.sync-map-form`: a full-width form under a divider.
fn map_form() -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(8.))
        .min_w_0()
        .mt(px(12.))
        .pt(px(12.))
        .border_t_1()
        .border_color(alpha(theme::line_rgb(), 0.08))
}

/// `.hub-status` (`ok` / `warning` / `error` tones).
fn hub_status(text: impl Into<SharedString>, tone: &str) -> Div {
    let (color, border) = match tone {
        "ok" => (theme::success(), Rgba { a: 0.32, ..theme::success() }),
        "warning" => (theme::orange(), Rgba { a: 0.4, ..theme::orange() }),
        "error" => (theme::red(), Rgba { a: 0.42, ..theme::red() }),
        _ => (theme::muted(), theme::line()),
    };
    div()
        .w_full()
        .px(px(8.))
        .py(px(6.))
        .border_1()
        .border_color(border)
        .rounded(px(6.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .text_size(theme::ts(10.))
        .line_height(relative(1.4))
        .text_color(color)
        .child(text.into())
}

/// A labelled text field (`.sync-map-form label` + input).
fn field(label: impl Into<SharedString>, input: Option<&Entity<InputState>>, trailing: Option<AnyElement>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .min_w_0()
        .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(label.into()))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .min_w_0()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(8.))
                        .py(px(5.))
                        .border_1()
                        .border_color(theme::line())
                        .rounded(px(6.))
                        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                        .children(input.map(|input| {
                            // `Styled::h`: the inherent `Input::h` only sizes multi-line inputs.
                            Styled::h(
                                Input::new(input)
                                    .appearance(false)
                                    .bordered(false)
                                    .text_size(theme::ts(11.))
                                    .px_0()
                                    .py_0(),
                                px(16.),
                            )
                        })),
                )
                .children(trailing),
        )
}

/// A small text button (`.settings-actions button`).
fn text_button(id: impl Into<SharedString>, label: impl Into<SharedString>, primary: bool) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .flex_none()
        .px(px(10.))
        .py(px(5.))
        .border_1()
        .rounded(px(6.))
        .text_size(theme::ts(10.5))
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
        .child(label.into())
}

/// `.icon-button` (copy, regenerate).
fn icon_button(id: impl Into<SharedString>, icon: SharedString, size: f32) -> Stateful<Div> {
    div()
        .id(ElementId::Name(id.into()))
        .size(px(size))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(theme::line())
        .rounded(px(6.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .cursor_pointer()
        .hover(|s| s.border_color(theme::line_strong()))
        .child(svg().path(icon).size(px(12.)).text_color(theme::muted()))
}

impl TokenMonitor {
    /// `syncSettingsSummary`: the method, plus online devices when synced.
    pub(crate) fn sync_settings_summary(&self) -> SharedString {
        let label = t(self.settings.sync.hub_mode.label_key());
        let rows = self.sync.device_rows();
        if !self.settings.sync.hub_mode.is_shared() || rows.is_empty() {
            return label;
        }
        let online = rows.iter().filter(|d| d.get("stale") != Some(&Value::Bool(true))).count();
        let count = t_with(
            "settings.sync.panel.onlineCount",
            &[("online", &online.to_string()), ("total", &rows.len().to_string())],
        );
        format!("{label} · {count}").into()
    }

    /// Called when the settings panel opens: fresh fields from the saved
    /// settings (the secret field always starts empty).
    pub(crate) fn open_sync_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let sync = self.settings.sync.clone();
        let device_id = self.settings.device_id.clone().unwrap_or_default();
        if self.settings_panel.sync.blur.is_none() {
            self.settings_panel.sync.blur = Some(cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.reset_device_remove(cx);
                }
            }));
        }
        let state = &mut self.settings_panel.sync;
        state.editing = false;
        state.error = None;
        state.copied = None;
        state.https_open = !sync.hub_host_https_url.is_empty();
        state.adding = false;
        let profile_name = sync
            .hub_profiles
            .iter()
            .find(|p| p.id == sync.active_hub_profile_id)
            .map(|p| p.name.clone())
            .unwrap_or_default();
        let values: [(&str, String, bool, String); 6] = [
            ("profile_name", profile_name, false, t("settings.sync.hubNamePlaceholder").to_string()),
            ("hub_url", sync.hub_url.clone(), false, "http://hub-host:17321".into()),
            ("secret", String::new(), true, t("settings.sync.secretPlaceholder").to_string()),
            ("device_id", device_id, false, t("settings.sync.deviceIdPlaceholder").to_string()),
            ("port", sync.hub_host_port.to_string(), false, String::new()),
            ("https_url", sync.hub_host_https_url.clone(), false, "https://hub.example.com".into()),
        ];
        for (name, value, masked, placeholder) in values {
            let slot = match name {
                "hub_url" => &mut state.hub_url,
                "secret" => &mut state.secret,
                "device_id" => &mut state.device_id,
                "port" => &mut state.port,
                "profile_name" => &mut state.profile_name,
                _ => &mut state.https_url,
            };
            match slot {
                Some(input) => input.update(cx, |s, cx| {
                    s.set_value(value, window, cx);
                    s.set_placeholder(placeholder, window, cx);
                }),
                None => {
                    let input = cx.new(|cx| {
                        InputState::new(window, cx).masked(masked).placeholder(placeholder).default_value(value)
                    });
                    let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| {
                        if matches!(event, InputEvent::PressEnter { .. }) {
                            this.save_sync_connection(window, cx);
                        }
                    });
                    state._subscriptions.push(sub);
                    *slot = Some(input);
                }
            }
        }
    }

    fn input_value(input: &Option<Entity<InputState>>, cx: &App) -> String {
        input.as_ref().map(|i| i.read(cx).value().trim().to_string()).unwrap_or_default()
    }

    /// `#hubModeOptions` change.
    fn set_hub_mode(&mut self, value: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let mode = HubMode::normalize(value, self.settings.sync.hub_mode);
        if mode == self.settings.sync.hub_mode {
            return;
        }
        let previous = (self.settings.sync.hub_mode, self.settings.device_id.clone());
        let before = self.settings.sync.clone();
        self.settings.sync.hub_mode = mode;
        forget_if_moved(&before, &mut self.settings.sync);
        self.settings_panel.sync.error = None;
        self.settings_panel.sync.editing = false;
        self.settings_panel.sync.adding = false;
        // Returning to client mode reconnects as the active Hub profile.
        let ops = if mode == HubMode::Client {
            crate::sync::profiles::on_enter_client(&mut self.settings.sync, &mut self.settings.device_id)
        } else {
            Vec::new()
        };
        self.retain_icloud_identity(previous.0, previous.1);
        self.save_settings();
        if ops.is_empty() { self.start_sync(cx) } else { self.apply_secret_ops(ops, cx) }
    }

    /// `#syncUploadIntervalInput` change.
    fn set_sync_upload_interval(&mut self, value: &str, _window: &mut Window, cx: &mut Context<Self>) {
        let ms = tm_sync::interval::normalize_interval_value(Some(&Value::String(value.into())));
        if ms == self.settings.sync.sync_upload_interval_ms {
            return;
        }
        self.settings.sync.sync_upload_interval_ms = ms;
        self.save_settings();
        if self.settings.sync.hub_mode == HubMode::Client {
            self.start_sync(cx);
        }
        cx.notify();
    }

    /// `changeHubProfile(action)`: select or remove a saved Hub.
    fn change_hub_profile(&mut self, action: crate::sync::profiles::ProfileAction, cx: &mut Context<Self>) {
        match crate::sync::profiles::apply(&mut self.settings.sync, &mut self.settings.device_id, action, None) {
            Ok(ops) => {
                self.settings_panel.sync.error = None;
                self.save_settings();
                self.apply_secret_ops(ops, cx);
            }
            Err(_) => self.settings_panel.sync.error = Some(t("settings.sync.saveFailed")),
        }
        cx.notify();
    }

    /// `#hubProfileSelect` change (`HUB_PROFILE_ADD_VALUE` begins an add).
    fn pick_hub_profile(&mut self, value: &str, window: &mut Window, cx: &mut Context<Self>) {
        if value == HUB_PROFILE_ADD_VALUE {
            // `beginHubProfileAdd`: an empty form for a new Hub.
            let state = &mut self.settings_panel.sync;
            state.adding = true;
            state.editing = true;
            for input in [&state.profile_name, &state.hub_url, &state.secret].into_iter().flatten() {
                input.update(cx, |s, cx| s.set_value("", window, cx));
            }
        } else if value != self.settings.sync.active_hub_profile_id {
            self.change_hub_profile(crate::sync::profiles::ProfileAction::Select(value.to_string()), cx);
            self.open_sync_settings(window, cx);
        }
        cx.notify();
    }

    /// `#saveSettingsButton`: the connection (client), the hosted Hub's
    /// port and HTTPS address (host) and the Device ID.
    fn save_sync_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.settings_panel.sync;
        let hub_url = Self::input_value(&panel.hub_url, cx);
        let secret = Self::input_value(&panel.secret, cx);
        let device_id = Self::input_value(&panel.device_id, cx);
        let port = Self::input_value(&panel.port, cx);
        let https = Self::input_value(&panel.https_url, cx);
        let profile_name = Self::input_value(&panel.profile_name, cx);
        let adding = panel.adding;
        let mode = self.settings.sync.hub_mode;
        let mut next = self.settings.sync.clone();
        if mode == HubMode::Client {
            if !hub_url.is_empty() && !SyncSettings::valid_hub_url(&hub_url) {
                self.settings_panel.sync.error = Some(t("settings.sync.saveFailed"));
                cx.notify();
                return;
            }
            next.hub_url = hub_url;
        }
        let previous = (self.settings.sync.hub_mode, self.settings.device_id.clone());
        if mode == HubMode::Host {
            next.hub_host_port = crate::settings::sync::normalize_hub_port(Some(&Value::String(port))).max(1);
            match tm_hub::normalize_hub_host_https_url(&https) {
                Ok(url) => next.hub_host_https_url = url,
                Err(message) => {
                    self.settings_panel.sync.error = Some(message.into());
                    cx.notify();
                    return;
                }
            }
        }
        let mut device_id =
            typed_device_id(&device_id, self.settings.device_id.as_deref(), mode, local_device_name().as_deref());
        // `prepareHubProfilePatch`: the connection is saved as a Hub profile.
        let mut ops = Vec::new();
        if mode == HubMode::Client {
            use crate::sync::profiles::{ProfileAction, apply};
            let action = if adding {
                ProfileAction::Add { name: profile_name }
            } else {
                ProfileAction::Save { name: profile_name }
            };
            match apply(&mut next, &mut device_id, action, (!secret.is_empty()).then(|| secret.clone())) {
                Ok(steps) => ops = steps,
                Err(_) => {
                    self.settings_panel.sync.error = Some(t("settings.sync.saveFailed"));
                    cx.notify();
                    return;
                }
            }
        }
        // A new Device ID alone keeps the old one for the cleanup.
        forget_if_moved(&self.settings.sync, &mut next);
        let changed = next != self.settings.sync || device_id != self.settings.device_id;
        self.settings.sync = next;
        self.settings.device_id = device_id;
        self.settings_panel.sync.error = None;
        self.settings_panel.sync.editing = false;
        self.settings_panel.sync.adding = false;
        self.retain_icloud_identity(previous.0, previous.1);
        self.save_settings();
        if let Some(input) = self.settings_panel.sync.secret.clone() {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if !ops.is_empty() {
            // Restarts the connection once the secrets are stored.
            self.apply_secret_ops(ops, cx);
        } else if changed {
            self.start_sync(cx);
        }
        cx.notify();
    }

    fn copy_text(&mut self, text: String, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
        self.settings_panel.sync.copied = Some(text);
        cx.notify();
    }

    pub(crate) fn render_sync_section(&mut self, cx: &mut Context<Self>) -> Div {
        let mode = self.settings.sync.hub_mode;
        let options = HubMode::ALL
            .into_iter()
            .filter(|m| *m != HubMode::Icloud || cfg!(target_os = "macos"))
            .map(|m| {
                let desc = match m {
                    HubMode::Local => "settings.sync.localOnlyDesc",
                    HubMode::Client => "settings.sync.connectHubDesc",
                    HubMode::Host => "settings.sync.hostHubDesc",
                    HubMode::Icloud => "settings.sync.icloudDesc",
                };
                SelectOption::new(m.id(), t(m.label_key())).described(t(desc))
            })
            .collect();
        let select = self.render_select(
            "hub-mode-select",
            mode.id(),
            options,
            |this, value, window, cx| this.set_hub_mode(value, window, cx),
            cx,
        );
        // `.sync-map-head`
        let head = div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mb(px(12.))
            .pb(px(12.))
            .border_b_1()
            .border_color(alpha(theme::line_rgb(), 0.08))
            .child(div().text_size(theme::ts(11.)).text_color(theme::muted()).child(t("settings.sync.mode")))
            .child(div().flex().child(select.max_w_full().flex_1()));
        let target = match mode {
            HubMode::Local => sync_node(
                node_icon(ui_icon("sync", "client"), theme::muted(), true),
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .pb(px(12.))
                    .child(node_title(t("settings.sync.noHub")))
                    .child(node_sub(t("settings.sync.localIntro"))),
            ),
            HubMode::Client => self.render_client_target(cx),
            HubMode::Host => self.render_host_target(cx),
            HubMode::Icloud => self.render_icloud_target(),
        };
        let form = self.render_device_form(mode, cx);
        let error = self.settings_panel.sync.error.clone().or_else(|| self.sync.save_error.map(t));
        let devices = mode.is_shared().then(|| self.render_sync_devices(cx));

        // `#syncMap.settings-page-card.sync-map`
        let map = page_card()
            .id("sync-map")
            .mt(px(6.))
            .px(px(12.))
            .pt(px(12.))
            .pb(px(0.))
            .child(head)
            .child(target)
            .child(form)
            .children(error.map(|e| div().mb(px(12.)).child(hub_status(e, "error"))))
            .children(devices);

        // `#syncThisDeviceCard`: the upload frequency (client mode).
        let interval = (mode == HubMode::Client).then(|| {
            let options = tm_sync::interval::SYNC_UPLOAD_INTERVAL_OPTIONS
                .iter()
                .map(|ms| {
                    SelectOption::new(
                        ms.to_string(),
                        t(interval_key(*ms).unwrap_or("settings.sync.uploadInterval.live")),
                    )
                })
                .collect();
            let value = self.settings.sync.sync_upload_interval_ms.to_string();
            let reset = (self.settings.sync.sync_upload_interval_ms != 0).then_some((
                "reset-sync-upload-interval",
                (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.set_sync_upload_interval("0", window, cx)
                }) as super::controls::OnAct,
            ));
            let title = item_title(t("settings.sync.uploadInterval"), reset, cx);
            let select = self.render_select(
                "sync-upload-interval",
                &value,
                options,
                |this, value, window, cx| this.set_sync_upload_interval(value, window, cx),
                cx,
            );
            page_card().mt(px(8.)).child(settings_item(title, select, false))
        });
        let content = self.render_sync_content(cx);
        div().flex().flex_col().pt(px(2.)).child(map).children(interval).child(content)
    }

    /// `syncContentForm.toggle(kind, enabled)`.
    fn toggle_sync_content(&mut self, kind: &'static str, enabled: bool, cx: &mut Context<Self>) {
        let identity = self.sync.content_status.as_ref().and_then(|s| s["identity"].as_str()).unwrap_or("").to_string();
        if !enabled {
            self.run_sync_content(move |c| c.configure(kind, false, &identity, false), cx);
        } else if kind == "sessionTitles" {
            // The privacy confirmation comes first.
            self.settings_panel.sync.content_confirm = true;
            self.close_sync_title_help(cx);
            cx.notify();
        }
    }

    /// `#syncContentGroup` (`syncContentForm.render`): what syncs on its own,
    /// the hosted Hub's title permission and this device's optional content.
    fn render_sync_content(&mut self, cx: &mut Context<Self>) -> Div {
        let mode = self.settings.sync.hub_mode;
        let shared = matches!(mode, HubMode::Client | HubMode::Host);
        let open = self.settings_panel.sync.content_open;
        let status = self.sync.content_status.clone().filter(|_| shared);
        let busy = self.sync.content_busy;
        let message = self.sync.content_message.clone();
        let flag = |k: &str| status.as_ref().is_some_and(|s| s[k] == Value::Bool(true));
        let enabled = |kind: &str| status.as_ref().is_some_and(|s| s["enabled"][kind] == Value::Bool(true));
        let connection_error = status.as_ref().and_then(|s| s["connectionError"].as_str()).unwrap_or("").to_string();
        let identity = status.as_ref().and_then(|s| s["identity"].as_str()).unwrap_or("").to_string();
        let available = flag("supported")
            && !identity.is_empty()
            && !["unreachable", "unsupported", "unauthorized", "hub_changed"].contains(&connection_error.as_str());
        let kinds = ["sessionTitles", "modelAliases", "customPricing"];
        let enabled_count = status.as_ref().map(|_| kinds.iter().filter(|k| enabled(k)).count());
        let cleanup_pending = flag("currentTitleCleanupPending");
        // `issue`: a request error, else the connection or sync error.
        let error_key = |e: &str| {
            if ["unsupported", "unreachable", "conflict", "cleanup_pending", "hub_changed", "unauthorized"].contains(&e)
            {
                e.to_string()
            } else {
                "unreachable".to_string()
            }
        };
        let sync_error = match &status {
            None => "checking".to_string(),
            Some(s) => s["error"].as_str().filter(|e| !e.is_empty()).map(error_key).unwrap_or_default(),
        };
        let issue = if !message.is_empty() {
            error_key(&message)
        } else if !shared {
            String::new()
        } else if !connection_error.is_empty() {
            connection_error.clone()
        } else if sync_error == "cleanup_pending" && !cleanup_pending {
            String::new()
        } else {
            sync_error
        };
        let text = |key: &str| t(&format!("settings.sync.content.{key}"));
        if !shared || status.is_none() || !flag("supported") || flag("serverTitlesEnabled") {
            self.close_sync_title_help(cx);
        }
        let summary = enabled_count.filter(|_| shared).map(|count| {
            div()
                .px(px(6.))
                .rounded_full()
                .bg(alpha(theme::overlay_rgb(), 0.08))
                .text_size(theme::ts(9.))
                .text_color(theme::muted())
                .child(t_with(
                    "settings.sync.content.enabledCount",
                    &[("count", &count.to_string()), ("total", &kinds.len().to_string())],
                ))
        });
        let header = div()
            .id("sync-content-toggle")
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .cursor_pointer()
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let state = &mut this.settings_panel.sync;
                state.content_open = !state.content_open;
                if state.content_open {
                    // `setExpanded(true)` refreshes the status.
                    this.run_sync_content(|c| c.status(true), cx);
                } else {
                    state.content_confirm = false;
                    this.close_sync_title_help(cx);
                }
                cx.notify();
            }))
            .child(text("title"))
            .child(
                div().flex().items_center().gap(px(6.)).children(summary).child(
                    svg()
                        .path(ui_icon("actions", "chevron-down"))
                        .size(px(12.))
                        .text_color(theme::muted())
                        .with_transformation(Transformation::rotate(radians(if open {
                            std::f32::consts::PI
                        } else {
                            0.
                        }))),
                ),
            );
        let mut body = div().flex().flex_col().gap(px(8.)).pt(px(8.));
        if open {
            if shared {
                // `#syncContentAutomatic`
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(3.))
                        .child(div().text_size(theme::ts(11.)).child(t("settings.sync.automatic.title")))
                        .children(["usage", "detail", "limits"].map(|k| {
                            div()
                                .flex()
                                .gap(px(6.))
                                .text_size(theme::ts(10.))
                                .text_color(theme::muted())
                                .child(div().flex_none().child("•"))
                                .child(div().flex_1().min_w_0().child(t(&format!("settings.sync.automatic.{k}"))))
                        })),
                );
            } else {
                body = body.child(note(text("localNote")));
            }
            if shared && enabled_count == Some(0) && available && issue.is_empty() {
                body = body.child(note(text("empty")));
            }
            if !issue.is_empty() && issue != "cleanup_pending" {
                let paused = enabled_count.unwrap_or(0) > 0
                    && issue == connection_error
                    && ["unreachable", "unsupported", "unauthorized", "hub_changed"].contains(&issue.as_str());
                let line = if paused {
                    t_with("settings.sync.content.paused", &[("reason", &text(&issue))]).to_string()
                } else {
                    text(&issue).to_string()
                };
                let retry = (shared && issue != "checking" && issue != "hostSaveFailed").then(|| {
                    text_button("sync-content-retry", text("retry"), false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.run_sync_content(|c| c.status(true), cx)),
                    )
                });
                body = body.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(8.))
                        .child(note(line).id("sync-content-status").test_support())
                        .children(retry),
                );
            }
            if shared {
                let mut options = div().flex().flex_col();
                if mode == HubMode::Host {
                    let on = self.settings.sync.hub_sync_session_titles;
                    let toggle = switch("sync-content-host-permission", on, busy).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            if this.sync.content_busy {
                                return;
                            }
                            this.settings.sync.hub_sync_session_titles = !this.settings.sync.hub_sync_session_titles;
                            this.save_settings();
                            let enabled = this.settings.sync.hub_sync_session_titles;
                            this.sync_content().receiver_permission_changed(enabled);
                            // The hosted Hub restarts with the new receiver policy.
                            this.start_sync(cx);
                        },
                    ));
                    options = options
                        .child(settings_item(text("hostPermission"), toggle, false).child(item_desc(text("hostNote"))));
                }
                let server_titles = flag("serverTitlesEnabled");
                for (index, kind) in kinds.into_iter().enumerate() {
                    let on = enabled(kind);
                    let disabled = busy
                        || identity.is_empty()
                        || (!on && (!available || (kind == "sessionTitles" && (!server_titles || cleanup_pending))));
                    let (title, desc) = match kind {
                        "sessionTitles" => (
                            "sessionTitles",
                            if status.is_some() && flag("supported") && !server_titles {
                                "titleUnavailable"
                            } else {
                                "titleNote"
                            },
                        ),
                        "modelAliases" => ("modelAliases", "aliasesNote"),
                        _ => ("customPricing", "pricingNote"),
                    };
                    let toggle = switch(SharedString::from(format!("sync-content-{kind}")), on, disabled).when(
                        !disabled,
                        |el| {
                            el.on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_sync_content(kind, !on, cx)),
                            )
                        },
                    );
                    // `#syncContentTitleHelp`: how to turn it on at the server.
                    let help = (desc == "titleUnavailable").then(|| {
                        let content = || sync_title_help(&text);
                        self.render_help(SYNC_TITLE_HELP.into(), text("helpLabel"), false, content, cx)
                    });
                    let heading = div().flex().items_center().gap(px(3.)).child(text(title)).children(help);
                    options = options.child(
                        settings_item(heading, toggle, index > 0 || mode == HubMode::Host).child(item_desc(text(desc))),
                    );
                }
                body = body.child(options);
                if self.settings_panel.sync.content_confirm {
                    // `showDecision('sessionTitles')`: the privacy warning.
                    let destination = status.as_ref().and_then(|s| s["destination"].as_str()).unwrap_or("").to_string();
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .p(px(10.))
                            .border_1()
                            .border_color(theme::line())
                            .rounded(px(8.))
                            .bg(alpha(theme::overlay_rgb(), 0.04))
                            .child(
                                div()
                                    .text_size(theme::ts(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(text("titleWarning")),
                            )
                            .child(note(t_with(
                                "settings.sync.content.titleWarningBody",
                                &[("destination", &destination)],
                            )))
                            .child(
                                div()
                                    .flex()
                                    .justify_end()
                                    .gap(px(6.))
                                    .child(
                                        text_button("sync-content-cancel", t("settings.common.cancel"), false)
                                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                                this.settings_panel.sync.content_confirm = false;
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        text_button("sync-content-confirm", text("enableTitles"), true)
                                            .test_support()
                                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                this.settings_panel.sync.content_confirm = false;
                                                let identity = identity.clone();
                                                this.run_sync_content(
                                                    move |c| c.configure("sessionTitles", true, &identity, true),
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    );
                }
                if cleanup_pending {
                    body = body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(note(text("cleanup_pending")).text_color(rgb(0xf4a073)))
                            .child(div().flex().justify_end().child(
                                text_button("sync-content-cleanup-retry", text("cleanupRetry"), false).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.run_sync_content(|c| c.retry_cleanup(), cx)
                                    }),
                                ),
                            )),
                    );
                }
            }
        }
        page_card().mt(px(8.)).child(header).when(open, |el| el.child(body))
    }

    /// `#syncPanelConnection` (client mode): signal, endpoint, state pill,
    /// last upload, build target, failure detail; the editor below it.
    fn render_client_target(&mut self, cx: &mut Context<Self>) -> Div {
        let settings = &self.settings.sync;
        let configured = !settings.hub_url.trim().is_empty();
        // `clientConnectionState`
        let failure = self.sync.stream_failure.as_ref().and_then(|f| {
            stream_reason_key(f.reason).map(|key| match &f.detail {
                Some(detail) => format!("{} ({detail})", t(key)),
                None => t(key).to_string(),
            })
        });
        let state = if !self.sync.active() {
            "notConfigured"
        } else if self.sync.stream_connected {
            "connected"
        } else if failure.is_some() {
            "disconnected"
        } else {
            "connecting"
        };
        let (signal, color) = match state {
            "connected" => ("linked", theme::success()),
            "connecting" => ("pending", rgb(0xf4a073)),
            "disconnected" => ("unlinked", rgb(0xf47788)),
            _ => ("unlinked", rgb(0xa3adbb)),
        };
        let endpoint = SyncSettings::endpoint_host(&settings.hub_url);
        let title = if endpoint.is_empty() { t("settings.sync.connectHub") } else { endpoint.into() };
        let now = crate::views::devices::now_ms();
        let upload = configured.then(|| {
            let local = self.local_device_id().unwrap_or_default();
            let row = self.sync.device_rows().iter().find(|d| d["deviceId"].as_str() == Some(local.as_str()));
            let synced = row
                .and_then(|d| d.get("hubReceivedAt"))
                .and_then(Value::as_str)
                .map(|at| age_label(at, now))
                .filter(|a| !a.is_empty());
            let uploaded = match synced {
                Some(age) => t_with("settings.sync.panel.lastUpload", &[("age", &age)]).to_string(),
                None => t("settings.sync.panel.notUploaded").to_string(),
            };
            match interval_key(settings.sync_upload_interval_ms) {
                Some(key) => format!("{uploaded} · {}", t(key)),
                None => uploaded,
            }
        });
        // `renderHubBuildStatus`
        let build = self.sync.build.as_ref().filter(|b| b.hub_url == SyncSettings::hub_base(&settings.hub_url));
        let presentation = build.and_then(|b| {
            let key = match b.status.as_str() {
                "current" => "settings.sync.hubBuild.current",
                "updateAvailable" | "legacy" => "settings.sync.hubBuild.updateAvailable",
                "remoteNewer" => "settings.sync.hubBuild.remoteNewer",
                "unknown" => "settings.sync.hubBuild.unknown",
                _ => return None,
            };
            let tone = match b.status.as_str() {
                "current" => "ok",
                "updateAvailable" | "legacy" => "warning",
                _ => "",
            };
            Some((key, build_target_key(&b.runtime, b.deployment.as_deref()), tone, b.runtime.clone()))
        });
        let target_label = presentation
            .as_ref()
            .filter(|(_, _, _, runtime)| runtime == "cloudflare-worker" || runtime == "node-hub")
            .map(|(_, target, _, _)| t(target));
        let notice = presentation
            .as_ref()
            .filter(|(_, _, tone, _)| *tone != "ok")
            .map(|(key, target, tone, _)| hub_status(t_with(key, &[("target", &t(target))]), tone));
        let editing = self.settings_panel.sync.editing || !configured;
        // `#hubProfilePicker`: names the connection while not editing.
        let picker = (!self.settings.sync.hub_profiles.is_empty() && !editing).then(|| {
            let mut options: Vec<SelectOption> = self
                .settings
                .sync
                .hub_profiles
                .iter()
                .map(|p| {
                    let endpoint = SyncSettings::endpoint_host(&p.hub_url);
                    let label = if p.name.is_empty() { endpoint.clone() } else { p.name.clone() };
                    let option = SelectOption::new(p.id.clone(), label);
                    if !p.name.is_empty() && p.name != endpoint { option.described(endpoint) } else { option }
                })
                .collect();
            options.push(SelectOption::new(HUB_PROFILE_ADD_VALUE, format!("{}…", t("settings.sync.addHub"))));
            let active = self.settings.sync.active_hub_profile_id.clone();
            self.render_select(
                "hub-profile-select",
                &active,
                options,
                |this, value, window, cx| this.pick_hub_profile(value, window, cx),
                cx,
            )
        });
        let text = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pt(px(1.))
            .map(|el| match picker {
                Some(picker) => el.child(div().flex().min_w_0().child(picker)),
                // `#syncConnectionEndpoint` (`bindHoverMarquee`)
                None => el.child(
                    crate::shell::marquee("sync-connection-endpoint", title)
                        .text_size(theme::ts(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(relative(1.4))
                        .text_color(theme::text()),
                ),
            })
            .child(
                // `.sync-node-meta`
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_x(px(6.))
                    .gap_y(px(2.))
                    .mt(px(1.))
                    .child(
                        div()
                            .id("sync-panel-state")
                            .test_support()
                            .flex_none()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded_full()
                            .bg(Rgba { a: 0.14, ..color })
                            .border_1()
                            .border_color(Rgba { a: 0.35, ..color })
                            .text_size(theme::ts(9.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::text())
                            .child(t(&format!("settings.sync.panel.{state}"))),
                    )
                    .children(upload.map(node_sub)),
            )
            .children(target_label.map(|l| div().text_size(theme::ts(9.)).text_color(theme::muted()).child(l)))
            .when_some(failure.filter(|_| state == "disconnected"), |el, f| {
                el.child(div().text_size(theme::ts(10.)).text_color(theme::red()).child(f))
            });
        // H:1508 `#syncConnectionEdit` carries the "Change connection" label, but
        // as a direct child of `.sync-node` it is drawn icon-only: styles.css
        // 2540–2551 (`font-size: 0`, 26×26, `margin: -1px -4px 0 0`, muted →
        // text on hover; the label is the aria-label only).
        let edit_button = (configured && !editing).then(|| {
            div()
                .id("sync-connection-edit")
                .test_support()
                .group("sync-connection-edit")
                .flex_none()
                .self_start()
                .size(px(26.))
                .mt(px(-1.))
                .mr(px(-4.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.settings_panel.sync.editing = true;
                    cx.notify();
                }))
                .child(
                    svg()
                        .path(ui_icon("actions", "pencil-line"))
                        .size(px(12.))
                        .text_color(theme::muted())
                        .group_hover("sync-connection-edit", |s| s.text_color(theme::text())),
                )
        });
        let node = sync_node(node_icon(ui_icon("sync", signal), color, false), text).children(edit_button);
        div().flex().flex_col().min_w_0().child(node).children(notice.map(|n| div().mt(px(8.)).pl(px(40.)).child(n)))
    }

    /// `#hubHostFields`: status, addresses, shared secret, port, HTTPS proxy.
    fn render_host_target(&mut self, cx: &mut Context<Self>) -> Div {
        let host = &self.sync.host;
        let port = self.settings.sync.hub_host_port;
        let (status, tone) = if let Some((code, message)) = &host.error {
            let code = if code == "EADDRINUSE" {
                t_with("settings.sync.portInUse", &[("port", &port.to_string())]).to_string()
            } else if code.is_empty() {
                // A:10409: `info.error.code || t('settings.common.error')`.
                t("settings.common.error").to_string()
            } else {
                code.clone()
            };
            (format!("{code} — {message}"), "error")
        } else if host.starting || (host.listening_port.is_none() && self.sync.running == HubMode::Host) {
            (t("settings.sync.starting").to_string(), "")
        } else if let Some(listening) = host.listening_port {
            let key =
                if host.https_url.is_empty() { "settings.sync.listening" } else { "settings.sync.listeningLoopback" };
            (tx(key, &[("port", &listening.to_string())]).to_string(), "ok")
        } else {
            (t("settings.sync.hubStopped").to_string(), "")
        };
        let color = match tone {
            "ok" => theme::success(),
            "error" => rgb(0xf47788),
            _ => rgb(0xa3adbb),
        };
        let node = sync_node(
            node_icon(ui_icon("sync", "host"), color, false),
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .pt(px(1.))
                .child(
                    node_title(status)
                        .id("hub-status-row")
                        .test_support()
                        .when(tone == "error", |el| el.text_color(theme::red())),
                )
                .child(node_sub(t("settings.sync.hostWarningShort"))),
        );

        // `renderHubAddresses`
        let listening = host.listening_port.filter(|_| host.error.is_none());
        let mut addresses = div().flex().flex_col().gap(px(5.)).min_w_0();
        let copied = self.settings_panel.sync.copied.clone();
        let address_row = |url: String, iface: String, index: usize, cx: &mut Context<Self>| {
            let copy = url.clone();
            let done = copied.as_deref() == Some(url.as_str());
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .px(px(7.))
                .py(px(5.))
                .border_1()
                .border_color(theme::line())
                .rounded(px(6.))
                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                .child(
                    div().flex_1().min_w_0().truncate().text_size(theme::ts(10.5)).text_color(theme::text()).child(url),
                )
                .when(!iface.is_empty(), |el| {
                    el.child(div().flex_none().text_size(theme::ts(9.5)).text_color(theme::muted()).child(iface))
                })
                .child(
                    icon_button(
                        format!("hub-address-copy-{index}"),
                        ui_icon(if done { "actions" } else { "sync" }, if done { "check" } else { "copy" }),
                        26.,
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.copy_text(copy.clone(), cx))),
                )
        };
        if let Some(port) = listening {
            let header =
                div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.sync.connectWith"));
            if !host.https_url.is_empty() {
                addresses = addresses.child(header).child(address_row(host.https_url.clone(), String::new(), 0, cx));
            } else if host.lan_addresses.is_empty() {
                addresses = addresses.child(
                    div()
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.4))
                        .text_color(theme::muted())
                        .child(t_with("settings.sync.noLanAddress", &[("port", &port.to_string())])),
                );
            } else {
                let ordered = order_addresses(&host.lan_addresses);
                let expanded = self.settings_panel.sync.addresses_expanded;
                addresses = addresses.child(header).child(address_row(
                    format!("http://{}:{port}", ordered[0].address),
                    ordered[0].interface.clone(),
                    0,
                    cx,
                ));
                let rest = ordered.len() - 1;
                if rest > 0 {
                    addresses = addresses.child(
                        div()
                            .id("hub-address-more")
                            .test_support()
                            .text_size(theme::ts(10.))
                            .text_color(theme::accent())
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme::text()))
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.settings_panel.sync.addresses_expanded =
                                    !this.settings_panel.sync.addresses_expanded;
                                cx.notify();
                            }))
                            .child(if expanded {
                                t("settings.sync.fewerAddresses")
                            } else {
                                t_with("settings.sync.moreAddresses", &[("count", &rest.to_string())])
                            }),
                    );
                    if expanded {
                        for (i, a) in ordered.iter().enumerate().skip(1) {
                            addresses = addresses.child(address_row(
                                format!("http://{}:{port}", a.address),
                                a.interface.clone(),
                                i,
                                cx,
                            ));
                        }
                    }
                }
            }
        }

        // `.sync-share-secret`: masked, with copy and regenerate.
        let secret = self.sync.host_secret.clone();
        let secret_copied = secret.as_ref().is_some_and(|s| copied.as_deref() == Some(s.expose()));
        let secret_field = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .min_w_0()
            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("settings.sync.sharedSecret")))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .id("hub-secret-display")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .px(px(8.))
                            .py(px(5.))
                            .border_1()
                            .border_color(theme::line())
                            .rounded(px(6.))
                            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                            .text_size(theme::ts(11.))
                            .text_color(theme::muted())
                            .child(if secret.is_some() {
                                "••••••••••••••••".to_string()
                            } else {
                                String::new()
                            }),
                    )
                    .when_some(secret, |el, secret| {
                        el.child(
                            icon_button(
                                "hub-secret-copy",
                                ui_icon(
                                    if secret_copied { "actions" } else { "sync" },
                                    if secret_copied { "check" } else { "copy" },
                                ),
                                30.,
                            )
                            .test_support()
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.copy_text(secret.expose().to_string(), cx)
                            })),
                        )
                    })
                    .child(
                        icon_button("hub-secret-regen", ui_icon("actions", "rotate-cw"), 30.)
                            .test_support()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.regenerate_host_secret(cx))),
                    ),
            );
        let port_field = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(10.))
            .text_size(theme::ts(10.))
            .text_color(theme::muted())
            .child(t("settings.sync.port"))
            .child(div().w(px(84.)).child(field("", self.settings_panel.sync.port.as_ref(), None).gap_0()));
        let has_https = !self.settings.sync.hub_host_https_url.is_empty() || !host.https_url.is_empty();
        let https_open = self.settings_panel.sync.https_open;
        let https = div()
            .flex()
            .flex_col()
            .min_w_0()
            .mt(px(4.))
            .pt(px(12.))
            .border_t_1()
            .border_color(alpha(theme::line_rgb(), 0.08))
            .child(
                div()
                    .id("hub-https-toggle")
                    .test_support()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .cursor_pointer()
                    .text_size(theme::ts(10.5))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::text())
                    .hover(|s| s.text_color(theme::blue()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.settings_panel.sync.https_open = !this.settings_panel.sync.https_open;
                        cx.notify();
                    }))
                    .child(tx("settings.sync.httpsProxyTitle", &[]))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .text_color(if has_https { theme::success() } else { theme::muted() })
                                    .child(tx(
                                        if has_https {
                                            "settings.sync.httpsProxyEnabled"
                                        } else {
                                            "settings.sync.httpsProxyOptional"
                                        },
                                        &[],
                                    )),
                            )
                            .child(
                                svg()
                                    .path(ui_icon("actions", "chevron-down"))
                                    .size(px(12.))
                                    .text_color(theme::muted())
                                    .when(https_open, |s| {
                                        s.with_transformation(Transformation::rotate(percentage(0.5)))
                                    }),
                            ),
                    ),
            )
            .when(https_open, |el| {
                el.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .pt(px(8.))
                        .child(field(
                            tx("settings.sync.httpsHubUrl", &[]),
                            self.settings_panel.sync.https_url.as_ref(),
                            None,
                        ))
                        .child(note(tx("settings.sync.httpsHubNote", &[]))),
                )
            });
        let share = map_form()
            .child(addresses)
            .child(secret_field)
            .child(port_field)
            .when(!has_https, |el| el.child(note(t("settings.sync.hostNote"))))
            .child(https);
        div().flex().flex_col().min_w_0().child(node).child(share)
    }

    /// `#icloudFields` (`renderIcloudStatus`): the iCloud runtime is not
    /// started yet, so the status waits.
    fn render_icloud_target(&self) -> Div {
        // `renderIcloudStatus`
        let supported = cfg!(target_os = "macos");
        let info = self.sync.icloud.as_ref();
        let state = info.map(|i| i.state.as_str()).unwrap_or("waiting");
        let key = if !supported {
            "settings.sync.icloudUnsupported"
        } else {
            match state {
                "available" => "settings.sync.icloudAvailable",
                "initializing" | "starting" => "settings.sync.icloudInitializing",
                "unavailable" => "settings.sync.icloudUnavailable",
                "error" => "settings.sync.icloudError",
                _ => "settings.sync.icloudWaiting",
            }
        };
        let (color, title_color) = match (supported, state) {
            (true, "available") => (theme::success(), theme::text()),
            (true, "error") => (rgb(0xf47788), theme::red()),
            _ => (rgb(0xa3adbb), theme::text()),
        };
        let root = info.map(|i| i.root.trim().to_string()).unwrap_or_default();
        let root_line = if root.is_empty() {
            t("settings.sync.icloudRootWaiting").to_string()
        } else {
            format!("{}: {root}", t("settings.sync.icloudRoot"))
        };
        sync_node(
            node_icon(ui_icon("sync", "icloud"), color, false),
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .pt(px(1.))
                .child(node_title(t(key)).id("icloud-status").test_support().text_color(title_color))
                .when(supported, |el| el.child(node_sub(root_line)))
                .child(node_sub(t("settings.sync.icloudNote"))),
        )
    }

    /// `#syncConnectionEditor` + `#syncDeviceSettings`: Hub URL and secret
    /// (client, while editing), Device ID and Save.
    fn render_device_form(&mut self, mode: HubMode, cx: &mut Context<Self>) -> Div {
        let configured = !self.settings.sync.hub_url.trim().is_empty();
        let editing = mode == HubMode::Client && (self.settings_panel.sync.editing || !configured);
        let secret_set = self.sync.client_secret_set == Some(true);
        let panel = &self.settings_panel.sync;
        let secret_status = div()
            .flex_none()
            .text_size(theme::ts(9.5))
            .text_color(if secret_set { theme::success() } else { theme::muted() })
            .child(t(if secret_set {
                "plugins.credentials.status.configured"
            } else {
                "plugins.credentials.status.notConfigured"
            }));
        let clear = (secret_set && editing).then(|| {
            text_button("sync-secret-clear", t("devices.remove"), false)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    use crate::sync::profiles::SecretOp;
                    let mut ops = vec![SecretOp::SetClient(None)];
                    let active = this.settings.sync.active_hub_profile_id.clone();
                    if !active.is_empty() {
                        ops.push(SecretOp::SetProfile(active, None));
                    }
                    this.apply_secret_ops(ops, cx);
                }))
                .into_any_element()
        });
        // `#secretPasteButton`: the clipboard's text, trimmed, into the field.
        let paste = icon_button("sync-secret-paste", ui_icon("sync", "copy"), 26.).test_support().on_click(
            cx.listener(|this, _: &ClickEvent, window, cx| {
                let text = cx.read_from_clipboard().and_then(|item| item.text()).unwrap_or_default();
                let text = text.trim().to_string();
                if text.is_empty() {
                    return;
                }
                if let Some(input) = this.settings_panel.sync.secret.clone() {
                    input.update(cx, |state, cx| state.set_value(text, window, cx));
                }
            }),
        );
        let trailing = div().flex().items_center().gap(px(6.)).child(paste).children(clear).into_any_element();
        let profiles = self.settings.sync.hub_profiles.len();
        let active = self.settings.sync.active_hub_profile_id.clone();
        let remove_hub = (editing && !panel.adding && profiles >= 2 && !active.is_empty()).then(|| {
            text_button("hub-profile-remove", t("settings.sync.removeHub"), false).test_support().on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.settings_panel.sync.editing = false;
                    this.change_hub_profile(crate::sync::profiles::ProfileAction::Delete(active.clone()), cx);
                },
            ))
        });
        let mut form = map_form().pb(px(12.));
        if editing {
            form = form
                .child(field(t("settings.sync.hubName"), panel.profile_name.as_ref(), None))
                .child(field(t("settings.sync.hubUrl"), panel.hub_url.as_ref(), None))
                .child(
                    field(t("settings.sync.secret"), panel.secret.as_ref(), Some(trailing))
                        .child(div().flex().justify_end().child(secret_status)),
                );
        }
        form =
            form.child(field(t("settings.sync.deviceId"), panel.device_id.as_ref(), None)).child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .children(remove_hub)
                    .when(editing && (configured || self.settings_panel.sync.adding), |el| {
                        el.child(text_button("sync-connection-cancel", t("settings.common.cancel"), false).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                // `cancelClientConnectionEdit`
                                this.settings_panel.sync.editing = false;
                                this.settings_panel.sync.adding = false;
                                this.open_sync_settings(window, cx);
                                cx.notify();
                            }),
                        ))
                    })
                    .child(text_button("sync-save-settings", t("settings.common.save"), true).test_support().on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.save_sync_connection(window, cx)),
                    )),
            );
        form
    }

    /// `resetDeviceDeleteConfirmation`
    fn reset_device_remove(&mut self, cx: &mut Context<Self>) {
        if self.settings_panel.sync.remove_confirm.reset() {
            cx.notify();
        }
    }

    /// `createDeviceRemoveButton`: the first click arms, the second removes;
    /// the confirmation lapses after three seconds.
    fn click_device_remove(&mut self, id: String, cx: &mut Context<Self>) {
        if self.sync.removing.contains(&id) {
            return;
        }
        if let Some(serial) = self.settings_panel.sync.remove_confirm.click(&id) {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(DEVICE_DELETE_CONFIRMATION_MS)).await;
                let _ = this.update(cx, |this, cx| {
                    if this.settings_panel.sync.remove_confirm.expire(serial) {
                        cx.notify();
                    }
                });
            })
            .detach();
        } else {
            self.remove_sync_device(id, cx);
        }
        cx.notify();
    }

    /// `saveDeviceIcon(deviceId, kind, detectedKind)`.
    fn save_device_icon(&mut self, id: &str, kind: &str, detected: &str, cx: &mut Context<Self>) {
        self.settings_panel.sync.icon_menu = None;
        self.settings.sync.set_device_icon(id, kind, detected);
        self.save_settings();
        cx.notify();
    }

    /// `.sync-device-icon-control`: the device-kind picker of one row.
    fn render_device_icon_picker(&self, row: &PanelRow, cx: &mut Context<Self>) -> AnyElement {
        let key = row.key.clone();
        let detected = row.device_kind.clone();
        let current = {
            let saved = self.settings.sync.device_icon_override(&key);
            let kind = if saved == "auto" { detected.as_str() } else { saved };
            tm_core::device::DeviceKind::normalize(kind).icon_kind()
        };
        let open = self.settings_panel.sync.icon_menu.as_deref() == Some(key.as_str());
        let trigger_key = key.clone();
        let trigger = div()
            .id(SharedString::from(format!("sync-device-icon-{key}")))
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, key.clone()))
            .flex()
            .items_center()
            .gap(px(3.))
            .w(px(36.))
            .min_h(px(24.))
            .p(px(4.))
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(theme::muted())
            .when(open, |el| el.bg(alpha(theme::overlay_rgb(), 0.08)))
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)).text_color(theme::text()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let menu = &mut this.settings_panel.sync.icon_menu;
                *menu = if menu.as_deref() == Some(trigger_key.as_str()) { None } else { Some(trigger_key.clone()) };
                cx.notify();
            }))
            .child(
                svg().path(SharedString::from(current.icon_path())).size(px(13.)).flex_none().text_color(theme::text()),
            )
            .child(svg().path(ui_icon("actions", "chevron-down")).size(px(10.)).flex_none());
        let menu = open.then(|| {
            let options = DEVICE_ICON_CHOICES.iter().map(|kind| {
                let kind_value = tm_core::device::DeviceKind::normalize(kind);
                let selected = kind_value == current;
                // `getOptionMeta.annotation`
                let annotation = if detected == "computer" {
                    (*kind == "desktop").then(|| t("devices.icon.default"))
                } else {
                    (*kind == detected).then(|| t("devices.icon.detected"))
                };
                let (id, picked, detected) = (key.clone(), kind.to_string(), detected.clone());
                div()
                    .id(SharedString::from(format!("sync-device-icon-{key}-option-{kind}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .min_h(px(26.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .map(|el| {
                        if selected {
                            el.bg(alpha(theme::accent_rgb(), 0.12)).text_color(theme::accent())
                        } else {
                            el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                        }
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.save_device_icon(&id, &picked, &detected, cx);
                    }))
                    .child(svg().path(SharedString::from(kind_value.icon_path())).size(px(13.)).flex_none())
                    .child(div().flex_1().min_w_0().child(t(&format!("devices.kind.{kind}"))))
                    .children(
                        annotation
                            .map(|a| div().flex_none().text_size(theme::ts(9.5)).text_color(theme::muted()).child(a)),
                    )
            });
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id(SharedString::from(format!("sync-device-icon-{key}-menu")))
                        .occlude()
                        // `align: 'end'`: the menu's right edge meets the trigger's.
                        .mt(px(28.))
                        .ml(px(-144.))
                        .p(px(4.))
                        .w(px(180.))
                        .flex()
                        .flex_col()
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.96))
                        .shadow_lg()
                        .text_size(theme::ts(11.))
                        .text_color(theme::text())
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                key.clone(),
                                cx.listener(|this, _, _, cx| {
                                    this.settings_panel.sync.icon_menu = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .children(options),
                ),
            )
            .with_priority(2)
        });
        div().relative().flex_none().ml_auto().child(trigger).children(menu).into_any_element()
    }

    /// `.device-delete-button` of a stale remote row.
    fn render_device_remove(&self, row: &PanelRow, cx: &mut Context<Self>) -> AnyElement {
        let key = row.key.clone();
        let armed = self.settings_panel.sync.remove_confirm.is_armed(&key);
        let busy = self.sync.removing.contains(&key);
        div()
            .id(SharedString::from(format!("sync-device-remove-{key}")))
            .test_support()
            .flex()
            .flex_none()
            .relative()
            .items_center()
            .min_h(px(24.))
            .px(px(6.))
            .py(px(3.))
            .rounded(px(4.))
            .text_size(theme::ts(10.))
            .line_height(relative(1.4))
            .map(|el| {
                if armed {
                    el.text_color(theme::red()).bg(alpha(theme::overlay_rgb(), 0.06))
                } else {
                    el.text_color(theme::muted())
                }
            })
            .when(busy, |el| el.opacity(0.55))
            .when(!busy, |el| {
                el.cursor_pointer()
                    .hover(|s| s.text_color(theme::red()).bg(alpha(theme::overlay_rgb(), 0.06)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.click_device_remove(key.clone(), cx)))
            })
            .when(armed && !busy, |el| {
                el.on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| this.reset_device_remove(cx)))
            })
            // `::after`: the confirmation's width is held from the start.
            .child(div().invisible().pl(px(17.)).child(t("devices.removeConfirm")))
            .child(
                div()
                    .absolute()
                    .right(px(6.))
                    .top_0()
                    .bottom_0()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .child(svg().path(ui_icon("actions", "trash")).size(px(12.)).flex_none().text_color(if armed {
                        theme::red()
                    } else {
                        theme::muted()
                    }))
                    .child(t(if armed { "devices.removeConfirm" } else { "devices.remove" })),
            )
            .into_any_element()
    }

    /// `#syncDevicePanel`: heading with the online count and one row per
    /// synced device, hanging off the map's rail.
    fn render_sync_devices(&self, cx: &mut Context<Self>) -> Div {
        let local = self.local_device_id().unwrap_or_default();
        let rows = if self.sync.active() { panel_rows(self.sync.device_rows(), &local) } else { Vec::new() };
        let online = rows.iter().filter(|r| !r.stale).count();
        let now = crate::views::devices::now_ms();
        let rail = alpha(theme::line_rgb(), 0.18);
        let heading = div()
            .flex()
            .items_baseline()
            .justify_between()
            .gap(px(8.))
            .pl(px(40.))
            .pb(px(4.))
            .text_size(theme::ts(9.5))
            .font_weight(FontWeight::MEDIUM)
            .text_color(theme::muted())
            .child(t("settings.sync.panel.devices"))
            .when(!rows.is_empty(), |el| {
                el.child(div().font_features(crate::ui::tabular_nums()).child(t_with(
                    "settings.sync.panel.onlineCount",
                    &[("online", &online.to_string()), ("total", &rows.len().to_string())],
                )))
            });
        let icons = self.settings.show_tool_icons;
        let count = rows.len();
        let list = div().flex().flex_col().min_w_0().when(rows.is_empty(), |el| {
            el.child(
                div()
                    .pl(px(40.))
                    .pt(px(4.))
                    .pb(px(12.))
                    .text_size(theme::ts(10.))
                    .line_height(relative(1.4))
                    .text_color(theme::muted())
                    .child(t(if self.sync.active() {
                        "settings.sync.panel.empty"
                    } else {
                        "settings.sync.panel.waiting"
                    })),
            )
        });
        let list = list.children(rows.into_iter().enumerate().map(|(index, row)| {
            let age = age_label(&row.synced_at, now);
            let synced =
                if age.is_empty() { String::new() } else { t_with("devices.synced", &[("age", &age)]).to_string() };
            let presence = if row.is_local && row.synced_at.is_empty() {
                t("settings.sync.panel.notUploaded").to_string()
            } else if row.stale {
                if age.is_empty() {
                    t("home.staleDevice").to_string()
                } else {
                    format!("{} · {synced}", t("home.staleDevice"))
                }
            } else {
                synced
            };
            let mark = match tm_core::device::OsMark::for_platform(&row.platform).filter(|_| icons) {
                Some(os) => svg()
                    .path(SharedString::from(os.icon_path()))
                    .size(px(12.))
                    .text_color(theme::text())
                    .opacity(if row.stale { 0.4 } else { 0.82 })
                    .into_any_element(),
                None => div().size(px(7.)).rounded_full().bg(alpha(theme::accent_rgb(), 0.85)).into_any_element(),
            };
            let picker = self.render_device_icon_picker(&row, cx);
            let remove = (row.stale && !row.is_local).then(|| self.render_device_remove(&row, cx));
            // The rail runs through the icon column, broken around the mark.
            let rail_col = div()
                .relative()
                .w(px(30.))
                .flex_none()
                .self_stretch()
                .flex()
                .justify_center()
                .child(div().absolute().top_0().h(px(4.)).w(px(1.)).bg(rail))
                .when(index + 1 < count, |el| el.child(div().absolute().top(px(24.)).bottom_0().w(px(1.)).bg(rail)))
                .child(div().mt(px(6.)).child(mark));
            div()
                .id(SharedString::from(format!("sync-device-row-{}", row.key)))
                .test_support()
                .flex()
                .gap(px(10.))
                .min_w_0()
                .py(px(6.))
                .child(rail_col)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .min_w_0()
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(theme::ts(11.))
                                        .text_color(if row.stale { theme::muted() } else { theme::text() })
                                        .child(row.name),
                                )
                                .when(row.is_local, |el| {
                                    el.child(
                                        div()
                                            .flex_none()
                                            .px(px(5.))
                                            .rounded_full()
                                            .bg(alpha(theme::accent_rgb(), 0.14))
                                            .text_size(theme::ts(9.))
                                            .font_weight(FontWeight::MEDIUM)
                                            .line_height(relative(1.6))
                                            .text_color(theme::accent())
                                            .child(t("settings.sync.panel.thisDevice")),
                                    )
                                })
                                .child(picker),
                        )
                        .child(
                            div()
                                .text_size(theme::ts(9.5))
                                .line_height(relative(1.4))
                                .text_color(theme::muted())
                                .child(row.meta),
                        )
                        .child(
                            // `.sync-device-presence`
                            div()
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .text_size(theme::ts(9.5))
                                .line_height(relative(1.4))
                                .text_color(theme::muted())
                                .child(div().size(px(6.)).flex_none().rounded_full().map(|el| {
                                    if row.stale {
                                        el.border_1().border_color(theme::muted())
                                    } else {
                                        el.bg(theme::success())
                                    }
                                }))
                                .child(div().flex_1().min_w_0().truncate().child(presence))
                                .children(remove),
                        ),
                )
        }));
        div().flex().flex_col().min_w_0().child(heading).child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn rows_put_this_device_first_then_online_by_recency() {
        let devices = vec![
            json!({"deviceId": "old", "stale": true, "receivedAt": "2026-12-20T00:00:00Z"}),
            json!({"deviceId": "b", "receivedAt": "2026-12-22T00:00:00Z"}),
            json!({"deviceId": "me", "receivedAt": "2026-12-22T00:00:01Z", "hubReceivedAt": null}),
            json!({"deviceId": "a", "receivedAt": "2026-12-22T00:01:00Z"}),
        ];
        let rows = panel_rows(&devices, "me");
        let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
        assert_eq!(keys, ["me", "a", "b", "old"]);
        assert!(rows[0].synced_at.is_empty(), "a local device the Hub has not seen is not uploaded");
    }

    /// Upstream `deviceDelete.test.js`: two clicks, one deadline per arming,
    /// and a confirmation that ends with its button.
    #[::core::prelude::v1::test]
    fn removal_needs_a_second_click_in_time() {
        let mut c = RemoveConfirm::default();
        let first = c.click("a").expect("arms");
        assert!(c.is_armed("a") && !c.is_armed("b"));
        assert_eq!(c.click("a"), None, "the second click confirms");
        assert!(c.is_armed("a"), "until the removal ends");
        assert!(c.reset() && !c.reset());
        // Armed again: the first deadline is not this one's.
        let second = c.click("a").expect("arms");
        assert!(!c.expire(first) && c.is_armed("a"));
        assert!(c.expire(second) && !c.is_armed("a"));
        // Another row's button takes over.
        c.click("a");
        assert!(c.click("b").is_some() && !c.is_armed("a"));
        c.keep_if(|id| id == "b");
        assert!(c.is_armed("b"));
        c.keep_if(|_| false);
        assert!(!c.is_armed("b"));
    }

    #[::core::prelude::v1::test]
    fn an_emptied_device_id_is_not_a_blank_rename() {
        let save = |typed, current, mode| typed_device_id(typed, current, mode, Some("host-name"));
        assert_eq!(save("new", Some("old"), HubMode::Client).as_deref(), Some("new"));
        assert_eq!(save("  ", Some("old"), HubMode::Client).as_deref(), Some("old"));
        assert_eq!(save("", Some("old"), HubMode::Host).as_deref(), Some("host-name"));
        assert_eq!(save("", None, HubMode::Client), None);
    }

    #[::core::prelude::v1::test]
    fn locale_keys_and_presentation() {
        // Present in every locale (no fallback table).
        for code in ["en", "zh-TW", "zh-CN", "ko", "ja", "es", "pt-BR"] {
            let text = std::fs::read_to_string(format!("assets/locales/{code}.json")).unwrap();
            let messages: Value = serde_json::from_str(&text).unwrap();
            for key in
                ["settings.sync.listeningLoopback", "settings.sync.httpsProxyTitle", "settings.sync.httpsHubNote"]
            {
                assert!(messages[key].is_string(), "{code} {key}");
            }
        }
        assert!(tx("settings.sync.listeningLoopback", &[("port", "1")]).contains('1'));
        assert_eq!(build_target_key("node-hub", Some("app")), "settings.sync.hubBuild.targetAppHosted");
        assert_eq!(stream_reason_key("server_error"), Some("settings.sync.offline.serverError"));
        assert_eq!(interval_key(600_000), Some("settings.sync.uploadInterval.10m"));
    }
}
