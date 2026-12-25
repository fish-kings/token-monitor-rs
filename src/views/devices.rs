//! Devices view: usage per synced device (upstream `deviceRowsForPeriod`,
//! the device variant of `updateRow` and `renderDeviceAccordion` in
//! `renderer/app.js`).
//!
//! Until multi-device sync lands (M6) the list holds one record: this
//! machine with the current period's totals. Everything below works on a
//! `Vec<DeviceRecord>`, so remote devices slot in later.

use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog;
use tm_core::device::{self, DevicePeriod, DeviceRecord, DeviceTool, LocalDevice, OsMark, UNATTRIBUTED_KEY};
use tm_core::format;

use crate::app::{DataState, TokenMonitor};
use crate::assets::brand_icon;
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::{bar, empty_message, tabular_nums, vendor_fill};

/// `agentRuntime` the desktop app reports for itself.
const LOCAL_RUNTIME: &str = "electron-widget";

#[derive(Debug, Default)]
pub struct DevicesState {
    pub expanded_device: Option<String>,
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// This machine's identity. Detection runs commands, so it starts on a
/// background thread at first use and reads `None` until it is done.
pub(crate) fn local_device() -> Option<&'static LocalDevice> {
    static DEVICE: OnceLock<LocalDevice> = OnceLock::new();
    static STARTED: OnceLock<()> = OnceLock::new();
    if let Some(device) = DEVICE.get() {
        return Some(device);
    }
    STARTED.get_or_init(|| {
        std::thread::spawn(|| {
            let _ = DEVICE.set(LocalDevice::detect());
        });
    });
    DEVICE.get()
}

/// Client name in a device breakdown (`clientLabels`, Unclassified).
pub(crate) fn device_client_label(client: &str) -> String {
    if client == UNATTRIBUTED_KEY { t("dashboard.tooltip.unclassified").into() } else { catalog::client_label(client) }
}

impl TokenMonitor {
    /// Every device with its usage for the current period, most tokens first.
    pub(crate) fn device_records(&self) -> Vec<DeviceRecord> {
        if matches!(self.data, DataState::Loading) {
            return Vec::new();
        }
        if self.sync.active() {
            return self.synced_device_records();
        }
        let period = DevicePeriod::from_period(self.current_period());
        // The local record's `updatedAt`: when the last collection succeeded.
        let updated_at = self.collected_at.map(|at| at.timestamp_millis());
        let mut devices = Vec::new();
        if let Some(local) = local_device() {
            let mut record = local.record(self.settings.device_id.as_deref());
            record.agent_runtime = LOCAL_RUNTIME.into();
            record.agent_version = env!("CARGO_PKG_VERSION").into();
            record.updated_at_ms = updated_at;
            record.period = period;
            devices.push(record);
        }
        device::sort_devices(&mut devices);
        devices
    }

    /// `deviceRowsForPeriod` in a shared sync mode: every device of the
    /// aggregate (remote ones with their stale flag), most tokens first.
    fn synced_device_records(&self) -> Vec<DeviceRecord> {
        let name = match self.period {
            tm_core::PeriodKind::Today => "today",
            tm_core::PeriodKind::Month => "month",
            tm_core::PeriodKind::AllTime => "allTime",
            _ => "range",
        };
        let ranges = self.sync.range_devices.get(&self.period);
        let mut devices: Vec<DeviceRecord> = self
            .sync
            .device_rows()
            .iter()
            .map(|row| {
                let mut row = row.clone();
                if name == "range" {
                    let id = row["deviceId"].clone();
                    let period = ranges
                        .and_then(|rows| rows.iter().find(|r| r["deviceId"] == id))
                        .map(|r| r["period"].clone())
                        .unwrap_or_default();
                    row["periods"]["range"] = period;
                }
                tm_sync::aggregate::device_view_record(&row, name)
            })
            .collect();
        device::sort_devices(&mut devices);
        devices
    }

    /// `#breakdown` for the Devices view.
    pub(crate) fn render_devices(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_local_sync_record();
        let devices = self.device_records();
        if devices.is_empty() {
            return empty_message(t(match self.data {
                DataState::Loading => self.usage_pending_key(),
                _ => "home.noDevices",
            }));
        }
        let max = devices.iter().map(|d| d.period.total_tokens).max().unwrap_or(0).max(1);
        let local_id = self.settings.device_id.clone().or_else(|| local_device().map(|d| d.record(None).device_id));
        let now = now_ms();
        div()
            .id("breakdown")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .overflow_y_scroll()
            .pr(px(2.))
            .children(
                devices
                    .into_iter()
                    .map(|record| {
                        let local = local_id.as_deref() == Some(record.device_id.as_str());
                        self.render_device_row(record, local, max, now, cx)
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    /// `.row` (device variant): OS mark, name, "you" badge, tokens, cost, bar,
    /// and the device accordion.
    fn render_device_row(
        &self,
        record: DeviceRecord,
        local: bool,
        max: u64,
        now: i64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let id = record.device_id.clone();
        let expanded = self.devices.expanded_device.as_deref() == Some(id.as_str());
        let period = &record.period;
        let fraction = period.total_tokens as f32 / max as f32;
        let color = rgb(if record.stale { device::DEVICE_STALE_COLOR } else { device::DEVICE_ACCENT });
        let name_color = if record.stale { theme::muted() } else { theme::text() };
        // `.row-mark`: the OS mark, or a dot in the device colour.
        let mark = match OsMark::for_platform(&record.platform).filter(|_| icons) {
            Some(os) => svg()
                .path(SharedString::from(os.icon_path()))
                .size(px(12.))
                .flex_none()
                .text_color(name_color)
                .into_any_element(),
            None => div().size(px(8.)).mx(px(2.)).rounded_full().flex_none().bg(color).into_any_element(),
        };
        // `costEl`: an unpriced remainder reads "+ ?" or "—".
        let cost = if period.unpriced_tokens > 0 {
            if period.cost_usd > 0.0 { format!("{} + ?", format::usd(period.cost_usd)) } else { "—".into() }
        } else {
            format::usd(period.cost_usd)
        };
        let toggle_id = id.clone();

        div()
            .id(SharedString::from(format!("device-row-{id}")))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.devices.expanded_device = if this.devices.expanded_device.as_deref() == Some(toggle_id.as_str()) {
                    None
                } else {
                    Some(toggle_id.clone())
                };
                cx.notify();
            }))
            .child(
                // `.row-head`
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .text_size(theme::ts(12.))
                    .child(
                        // `.row-name` (+ `.row.local .row-name::after`)
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .text_color(name_color)
                            .child(mark)
                            .child(div().min_w_0().truncate().child(record.label()))
                            .when(local && !record.stale, |el| el.child(you_badge())),
                    )
                    .child(
                        // `.row-metrics`
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap(px(2.))
                            .flex_none()
                            .child(crate::shell::detail_token_toggle(
                                div().text_color(name_color).font_features(tabular_nums()).child(
                                    crate::shell::row_number(
                                        &format!("device:{id}"),
                                        period.total_tokens,
                                        theme::ts(12.),
                                    ),
                                ),
                                SharedString::from(format!("device-tokens-{id}")),
                            ))
                            .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(cost)),
                    ),
            )
            .child(bar(fraction, color))
            .when(expanded, |el| el.child(render_device_accordion(&record, now, icons)))
            .into_any_element()
    }
}

/// `.row.local .row-name::after` / `.home-device-badge`: the "you" tag.
pub(crate) fn you_badge() -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .py(px(1.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.13))
        .rounded(px(5.))
        .text_color(theme::muted())
        .text_size(theme::ts(9.))
        .line_height(theme::ts(9.))
        .child("YOU")
}

/// A 9px tool mark (`.device-tool-mark`): the client icon, or a dot.
fn tool_mark(client: &str, icons: bool) -> AnyElement {
    match catalog::client(client).filter(|_| icons) {
        Some(vendor) => {
            svg().path(brand_icon(vendor.icon)).size(px(9.)).flex_none().text_color(theme::text()).into_any_element()
        }
        None => div()
            .size(px(9.))
            .flex_none()
            .rounded_full()
            .bg(if client == UNATTRIBUTED_KEY { rgb(device::DEVICE_ACCENT) } else { vendor_fill(client) })
            .into_any_element(),
    }
}

/// `renderDeviceAccordion`: tools with their models, then the meta line.
fn render_device_accordion(record: &DeviceRecord, now: i64, icons: bool) -> impl IntoElement {
    let tools = device::device_breakdown(&record.period, device_client_label);
    let meta = record.meta_parts(now);
    let empty_text = t(if record.period.total_tokens > 0 { "devices.detailsUnavailable" } else { "home.noTools" });

    // `.row-accordion-inner` > `.accordion-content.device-breakdown`
    div()
        .ml(px(4.))
        .pl(px(12.))
        .border_l_1()
        .border_color(alpha(theme::overlay_rgb(), 0.08))
        .flex()
        .flex_col()
        .gap(px(6.))
        .pt(px(5.))
        .pb(px(2.))
        .when(tools.is_empty(), |el| {
            el.child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(empty_text))
        })
        .children(tools.into_iter().enumerate().map(|(index, tool)| render_device_tool(tool, index > 0, icons)))
        .when(!meta.is_empty(), |el| {
            // `.device-meta`
            el.child(
                div()
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(theme::row_divider())
                    .text_size(theme::ts(9.))
                    .line_height(theme::ts(12.15))
                    .text_color(theme::muted())
                    .child(meta.join(" · ")),
            )
        })
}

/// `.device-tool`: head (mark, name, share, exact tokens) and model list.
fn render_device_tool(tool: DeviceTool, divided: bool, icons: bool) -> impl IntoElement {
    let name = device_client_label(&tool.client);
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .when(divided, |el| el.pt(px(6.)).border_t_1().border_color(theme::row_divider()))
        .child(
            // `.device-tool-head`
            div()
                .flex()
                .min_w_0()
                .items_baseline()
                .justify_between()
                .gap(px(12.))
                .text_size(theme::ts(11.))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .text_color(theme::muted())
                        .child(tool_mark(&tool.client, icons))
                        .child(div().min_w_0().truncate().child(name))
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme::ts(10.))
                                .opacity(0.6)
                                .child(format!("{}%", tool.percent.round() as i64)),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::text())
                        .opacity(0.85)
                        .font_features(tabular_nums())
                        .child(crate::shell::detail_tokens(tool.value)),
                ),
        )
        .when(!tool.models.is_empty(), |el| {
            // `.device-model-list`
            el.child(div().flex().flex_col().gap(px(2.)).pl(px(15.)).children(tool.models.into_iter().map(
                |(model, value)| {
                    // `.device-model-row`
                    div()
                        .flex()
                        .min_w_0()
                        .items_baseline()
                        .justify_between()
                        .gap(px(10.))
                        .text_size(theme::ts(10.))
                        .line_height(theme::ts(13.))
                        .text_color(theme::muted())
                        .child(div().min_w_0().truncate().child(model))
                        .child(
                            div()
                                .flex_none()
                                .opacity(0.62)
                                .font_features(tabular_nums())
                                .child(device::compact_tokens(value)),
                        )
                },
            )))
        })
}
