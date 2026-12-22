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
//! copy button. Hub profiles and Additional sync (sync content) are not
//! ported yet.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;

use super::controls::{SelectOption, item_title, note, page_card, settings_item};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{resolved_language, t, t_with};
use crate::settings::sync::{HubMode, SyncSettings};
use crate::sync::host::order_addresses;
use crate::theme::{self, alpha};

/// Keys upstream adds at the top of its dictionaries, which the extracted
/// locale files do not carry yet: `(key, [(locale, text)])`.
const EXTRA_KEYS: &[(&str, [&str; 7])] = &[
    (
        "settings.sync.httpsProxyTitle",
        [
            "HTTPS reverse proxy",
            "HTTPS 反向代理",
            "HTTPS 反向代理",
            "HTTPS 역방향 프록시",
            "HTTPS リバースプロキシ",
            "Proxy inverso HTTPS",
            "Proxy reverso HTTPS",
        ],
    ),
    ("settings.sync.httpsProxyOptional", ["Optional", "選填", "选填", "선택 사항", "任意", "Opcional", "Opcional"]),
    ("settings.sync.httpsProxyEnabled", ["Enabled", "已啟用", "已启用", "사용 중", "有効", "Activado", "Ativado"]),
    (
        "settings.sync.httpsHubUrl",
        [
            "HTTPS address",
            "HTTPS 位址",
            "HTTPS 地址",
            "HTTPS 주소",
            "HTTPS アドレス",
            "Dirección HTTPS",
            "Endereço HTTPS",
        ],
    ),
    (
        "settings.sync.httpsHubNote",
        [
            "Enter the HTTPS address of a reverse proxy on this computer. Forward it to the Hub’s local port. Leave this blank for direct LAN access.",
            "輸入這部電腦上反向代理的 HTTPS 位址，並將代理轉送至 Hub 的本機連接埠。留空可直接透過區域網路連線。",
            "输入此电脑上反向代理的 HTTPS 地址，并将代理转发到 Hub 的本机端口。留空可通过局域网直接连接。",
            "이 컴퓨터에서 실행하는 역방향 프록시의 HTTPS 주소를 입력하고 Hub의 로컬 포트로 전달하세요. LAN으로 직접 연결하려면 비워 두세요.",
            "このコンピューター上のリバースプロキシの HTTPS アドレスを入力し、Hub のローカルポートへ転送してください。LAN から直接接続する場合は空欄にします。",
            "Introduce la dirección HTTPS de un proxy inverso en este equipo y reenvía el tráfico al puerto local del Hub. Déjala en blanco para el acceso directo por LAN.",
            "Informe o endereço HTTPS de um proxy reverso neste computador e encaminhe o tráfego para a porta local do Hub. Deixe em branco para acesso direto pela rede local.",
        ],
    ),
    (
        "settings.sync.listeningLoopback",
        [
            "Hub listening locally on port {port}",
            "Hub 在本機連接埠 {port} 監聽",
            "Hub 正在本机端口 {port} 监听",
            "Hub가 로컬 포트 {port}에서 수신 중",
            "Hub はローカルポート {port} で待ち受けています",
            "Hub a la escucha en el puerto local {port}",
            "Hub ouvindo na porta local {port}",
        ],
    ),
];

/// `t` with [`EXTRA_KEYS`] as the fallback.
fn tx(key: &str, args: &[(&str, &str)]) -> SharedString {
    let text = t_with(key, args);
    if text.as_ref() != key {
        return text;
    }
    let Some((_, texts)) = EXTRA_KEYS.iter().find(|(k, _)| *k == key) else { return text };
    let index =
        ["en", "zh-TW", "zh-CN", "ko", "ja", "es", "pt-BR"].iter().position(|l| *l == resolved_language()).unwrap_or(0);
    let mut out = texts[index].to_string();
    for (name, value) in args {
        out = out.replace(&format!("{{{name}}}"), value);
    }
    out.into()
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
    pub(crate) _subscriptions: Vec<Subscription>,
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
}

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
            let mut record = tm_sync::aggregate::device_view_record(d, "today");
            record.display_name = s(d, "displayName");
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
        let state = &mut self.settings_panel.sync;
        state.editing = false;
        state.error = None;
        state.copied = None;
        state.https_open = !sync.hub_host_https_url.is_empty();
        let values: [(&str, String, bool, String); 5] = [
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
        self.settings.sync.hub_mode = mode;
        // `lastPostedDeviceId` names a device on the previous destination.
        self.settings.sync.last_posted_device_id.clear();
        self.settings_panel.sync.error = None;
        self.settings_panel.sync.editing = false;
        self.save_settings();
        self.start_sync(cx);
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

    /// `#saveSettingsButton`: the connection (client), the hosted Hub's
    /// port and HTTPS address (host) and the Device ID.
    fn save_sync_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = &self.settings_panel.sync;
        let hub_url = Self::input_value(&panel.hub_url, cx);
        let secret = Self::input_value(&panel.secret, cx);
        let device_id = Self::input_value(&panel.device_id, cx);
        let port = Self::input_value(&panel.port, cx);
        let https = Self::input_value(&panel.https_url, cx);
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
        let device_id = (!device_id.is_empty()).then_some(device_id);
        let destination_changed = SyncSettings::hub_base(&next.hub_url)
            != SyncSettings::hub_base(&self.settings.sync.hub_url)
            || device_id != self.settings.device_id;
        if destination_changed {
            next.last_posted_device_id.clear();
        }
        let changed = next != self.settings.sync || device_id != self.settings.device_id;
        self.settings.sync = next;
        self.settings.device_id = device_id;
        self.settings_panel.sync.error = None;
        self.settings_panel.sync.editing = false;
        self.save_settings();
        if let Some(input) = self.settings_panel.sync.secret.clone() {
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        if !secret.is_empty() && mode == HubMode::Client {
            // Restarts the connection once the secret is stored.
            self.save_hub_secret(Some(secret), cx);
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
        let devices = mode.is_shared().then(|| self.render_sync_devices());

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
        div().flex().flex_col().pt(px(2.)).child(map).children(interval)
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
        let text = div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .pt(px(1.))
            .child(node_title(title))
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
        let edit_button = (configured && !editing).then(|| {
            div()
                .id("sync-connection-edit")
                .test_support()
                .flex_none()
                .size(px(26.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.settings_panel.sync.editing = true;
                    cx.notify();
                }))
                .child(svg().path(ui_icon("actions", "pencil-line")).size(px(12.)).text_color(theme::muted()))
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
        let supported = cfg!(target_os = "macos");
        let status = t(if supported { "settings.sync.icloudWaiting" } else { "settings.sync.icloudUnsupported" });
        sync_node(
            node_icon(ui_icon("sync", "icloud"), rgb(0xa3adbb), false),
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .pt(px(1.))
                .child(node_title(status))
                .when(supported, |el| el.child(node_sub(t("settings.sync.icloudRootWaiting"))))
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
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.save_hub_secret(None, cx)))
                .into_any_element()
        });
        let mut form = map_form().pb(px(12.));
        if editing {
            form = form.child(field(t("settings.sync.hubUrl"), panel.hub_url.as_ref(), None)).child(
                field(t("settings.sync.secret"), panel.secret.as_ref(), clear)
                    .child(div().flex().justify_end().child(secret_status)),
            );
        }
        form =
            form.child(field(t("settings.sync.deviceId"), panel.device_id.as_ref(), None)).child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .when(editing && configured, |el| {
                        el.child(text_button("sync-connection-cancel", t("settings.common.cancel"), false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.settings_panel.sync.editing = false;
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

    /// `#syncDevicePanel`: heading with the online count and one row per
    /// synced device, hanging off the map's rail.
    fn render_sync_devices(&self) -> Div {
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
                                }),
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
                                .child(presence),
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

    #[::core::prelude::v1::test]
    fn extra_keys_and_presentation() {
        assert_eq!(tx("settings.sync.listeningLoopback", &[("port", "1")]), "Hub listening locally on port 1");
        assert_eq!(build_target_key("node-hub", Some("app")), "settings.sync.hubBuild.targetAppHosted");
        assert_eq!(stream_reason_key("server_error"), Some("settings.sync.offline.serverError"));
        assert_eq!(interval_key(600_000), Some("settings.sync.uploadInterval.10m"));
    }
}
