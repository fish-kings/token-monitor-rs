//! Dashboard overlays: the device scope trigger and menu (`#dashDeviceScope`,
//! `#dashDeviceMenu`, `renderDeviceSelector`), the settings popover
//! (`#dashSettings`, `syncDashboardSettings`, the quota order subpage), the
//! slide-over drawer (`#dashDrawer`, `openDrawer`) and the tooltip
//! (`#dashTooltip`, `positionTooltip`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::PeriodKind;

use super::settings::PERIODS;
use super::ui::{self, SegItem, SegSize};
use super::work::Overview;
use super::{Drawer, compact};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// The popup surface (`.settings-help-popover`, `.dash-device-menu`).
fn popup() -> Div {
    div()
        .rounded(px(13.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.18))
        .bg(alpha(theme::glass_rgb(), 0.95))
        .shadow_lg()
        .text_color(theme::text())
        .map(crate::native::glass_chrome::popup)
}

/// The quota-order row being dragged, also its preview
/// (`.home-limit-provider-row.dragging`).
#[derive(Clone)]
pub(crate) struct DraggedQuota {
    id: String,
    label: SharedString,
}

impl Render for DraggedQuota {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(26.))
            .w(px(220.))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .bg(alpha(theme::panel_rgb(), 0.96))
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.62))
            .text_size(ts(11.))
            .font_family(theme::ui_font())
            .text_color(theme::text())
            .child(div().flex_1().min_w_0().truncate().child(self.label.clone()))
            .child(div().size(px(22.)).flex().items_center().justify_center().child(order_dots()))
    }
}

/// The handle's 2 x 3 dot grid (`.preference-order-handle::before`).
fn order_dots() -> Div {
    let dot = || div().size(px(2.3)).rounded_full().bg(theme::muted());
    let column = || div().flex().flex_col().gap(px(2.7)).child(dot()).child(dot()).child(dot());
    div().opacity(0.78).flex().gap(px(2.7)).child(column()).child(column())
}

impl TokenMonitor {
    /// `selectDashboardDevice(id)`
    pub(super) fn select_dashboard_device(&mut self, id: &str, cx: &mut Context<Self>) {
        self.dashboard.device = id.to_string();
        self.dashboard.device_menu_open = false;
        self.dashboard.drawer = None;
        self.dashboard.motion_started = Some(std::time::Instant::now());
        cx.notify();
    }

    /// Drop / key reorder (`applyDashboardQuotaOrder` +
    /// `saveDashboardQuotaOrder(order)`).
    fn reorder_dashboard_quota(&mut self, shown: &[String], id: &str, to: usize, cx: &mut Context<Self>) {
        let saved = self.settings.dashboard.quota_provider_order.clone();
        if let Some(next) = super::settings::reorder_quota_order(&saved, shown, id, to) {
            self.settings.dashboard.quota_provider_order = next;
            self.save_settings();
            cx.notify();
        }
    }

    /// `#dashDeviceTrigger`: shown in fleet mode (more than one device).
    pub(super) fn render_dashboard_device_trigger(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // `renderDeviceSelector`: hidden without devices; one device shows
        // its name and opens its drawer.
        let o = self.dashboard_overview();
        if !o.fleet_mode {
            let m = o.machines.first()?.clone();
            return Some(
                div()
                    .id("dash-device-trigger")
                    .test_support()
                    .ml(px(2.))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h(px(26.))
                    .max_w(px(240.))
                    .px(px(7.))
                    .rounded(px(6.))
                    .text_size(ts(11.))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.09)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.dashboard.drawer = Some(Drawer::Machine { id: m.device_id.clone() });
                        cx.notify();
                    }))
                    .child(svg().path(m.kind.icon_path()).size(px(12.)).flex_none().text_color(theme::text()))
                    .child(div().truncate().child(m.name.clone()))
                    .into_any_element(),
            );
        }
        let devices = self.dashboard_overview_machines();
        if devices.len() < 2 {
            return None;
        }
        let selected = devices.iter().find(|m| m.0 == self.dashboard.device);
        let label = selected.map(|m| m.1.clone()).unwrap_or_else(|| t("dashboard.fleet.all").to_string());
        let open = self.dashboard.device_menu_open;
        Some(
            div()
                .id("dash-device-trigger")
                .test_support()
                .ml(px(2.))
                .flex()
                .items_center()
                .gap(px(6.))
                .h(px(26.))
                .max_w(px(240.))
                .px(px(7.))
                .rounded(px(6.))
                .text_size(ts(11.))
                .cursor_pointer()
                .when(open, |el| el.bg(alpha(theme::overlay_rgb(), 0.09)))
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.09)))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.dashboard.device_menu_open = !this.dashboard.device_menu_open;
                    cx.notify();
                }))
                .child(
                    svg()
                        .path(selected.map(|m| m.2).unwrap_or("icons/ui/sources/monitor.svg"))
                        .size(px(12.))
                        .flex_none()
                        .text_color(theme::text()),
                )
                .child(div().truncate().child(label))
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .size(px(10.))
                        .flex_none()
                        .opacity(0.65)
                        .text_color(theme::text()),
                )
                .into_any_element(),
        )
    }

    /// `(id, name, icon, tokens, share, sub)` of each device for the scope.
    fn dashboard_overview_machines(&self) -> Vec<(String, String, &'static str, u64, f64, String)> {
        let o = self.dashboard_overview_machines_only();
        o.into_iter().map(|m| (m.device_id, m.name, m.kind.icon_path(), m.tokens, m.share, m.platform_label)).collect()
    }

    fn dashboard_overview_machines_only(&self) -> Vec<super::work::Machine> {
        let o: Overview = self.dashboard_overview();
        if o.fleet_mode { o.machines } else { Vec::new() }
    }

    /// Every overlay above the stage.
    pub(super) fn render_dashboard_overlays(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        // `revalidateSyncedPeriodOnRender`: a range period's session and
        // workspace drawers close when its calendar day turns over.
        let kind = self.dashboard.period;
        let previous = self.dashboard.rendered_calendar.take();
        if kind.is_range() {
            let day = tm_collector::graph::local_today_key();
            if previous.as_ref().is_some_and(|(k, d)| *k == kind && *d != day)
                && matches!(self.dashboard.drawer, Some(Drawer::Session { .. } | Drawer::Workspace { .. }))
            {
                self.dashboard.drawer = None;
            }
            self.dashboard.rendered_calendar = Some((kind, day));
        }
        if self.dashboard.device_menu_open {
            out.push(self.render_device_menu(cx));
        }
        if self.dashboard.settings_open {
            out.push(self.render_dashboard_settings(cx));
        }
        if self.dashboard.drawer.is_some() {
            out.push(self.render_drawer(window, cx));
        }
        if let Some((_, tip)) = self.dashboard.hover.clone() {
            out.push(render_tooltip(tip, self.dashboard.hover_at, window));
        }
        out
    }

    /// `#dashDeviceMenu` (`renderDeviceMenu`).
    fn render_device_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let machines = self.dashboard_overview_machines();
        let total: u64 = machines.iter().map(|m| m.3).sum();
        let selected = self.dashboard.device.clone();
        let item = |id: String,
                    name: String,
                    sub: Option<String>,
                    icon: Option<&'static str>,
                    tokens: u64,
                    share: Option<f64>,
                    cx: &mut Context<Self>| {
            let chosen = selected == id;
            let pick = id.clone();
            div()
                .id(SharedString::from(format!("dash-device-{id}")))
                .test_support()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(6.))
                .px(px(8.))
                .rounded(px(8.))
                .text_size(ts(11.5))
                .cursor_pointer()
                .when(chosen, |el| el.bg(alpha(theme::accent_rgb(), 0.13)).text_color(theme::accent()))
                .when(!chosen, |el| el.hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07))))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.select_dashboard_device(&pick, cx)))
                .children(icon.map(|i| svg().path(i).size(px(14.)).flex_none().text_color(theme::text())))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(1.))
                        .child(div().truncate().font_weight(FontWeight::MEDIUM).child(name))
                        .children(
                            sub.filter(|s| !s.is_empty()).map(|s| {
                                div().truncate().text_size(ts(10.)).text_color(theme::readable_muted()).child(s)
                            }),
                        ),
                )
                .child(
                    div().text_size(ts(11.)).font_features(tabular_nums()).opacity(0.9).child(compact(tokens as f64)),
                )
                .child(
                    div()
                        .min_w(px(28.))
                        .text_right()
                        .text_size(ts(10.))
                        .text_color(theme::readable_muted())
                        .font_features(tabular_nums())
                        .child(share.map(|s| format!("{}%", (s * 100.).round())).unwrap_or_default()),
                )
        };
        let all = item(
            "all".into(),
            t("dashboard.fleet.all").to_string(),
            Some(t_with("dashboard.fleet.machineCount", &[("count", &machines.len().to_string())]).to_string()),
            None,
            total,
            None,
            cx,
        );
        let rows: Vec<_> = machines
            .into_iter()
            .map(|(id, name, icon, tokens, share, sub)| item(id, name, Some(sub), Some(icon), tokens, Some(share), cx))
            .collect();
        deferred(
            div().absolute().top(px(40.)).left(px(40.)).child(
                popup()
                    .id("dash-device-menu")
                    .occlude()
                    .min_w(px(248.))
                    .max_w(px(318.))
                    .p(px(5.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.dashboard.device_menu_open = false;
                        cx.notify();
                    }))
                    .child(all)
                    .child(div().h(px(1.)).mx(px(6.)).my(px(3.)).bg(alpha(theme::line_rgb(), 0.12)))
                    .children(rows),
            ),
        )
        .with_priority(3)
        .into_any_element()
    }

    /// `#dashSettings`
    fn render_dashboard_settings(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let s = self.settings.dashboard.clone();
        let body: AnyElement = if self.dashboard.quota_order_open {
            self.render_quota_order(cx)
        } else {
            let follow = s.follow_period_tabs;
            let displayed: Vec<String> = if follow {
                self.dashboard_period_tabs().iter().map(|p| p.id().to_string()).collect()
            } else {
                s.period_choices().into_iter().map(String::from).collect()
            };
            let visible = s.period_choices();
            let chips = div().flex().flex_wrap().gap(px(5.)).children(PERIODS.iter().map(|p| {
                let p: &'static str = p;
                let selected = displayed.iter().any(|d| d == p);
                let disabled = follow || (selected && visible.len() == 1);
                div()
                    .id(SharedString::from(format!("dash-period-choice-{p}")))
                    .test_support()
                    .py(px(4.))
                    .px(px(9.))
                    .rounded(px(7.))
                    .border_1()
                    .text_size(ts(11.))
                    .border_color(if selected { alpha(theme::accent_rgb(), 0.4) } else { theme::line() })
                    .bg(if selected { alpha(theme::accent_rgb(), 0.12) } else { alpha(theme::overlay_rgb(), 0.03) })
                    .text_color(if selected { theme::accent() } else { theme::text() })
                    .when(disabled, |el| el.opacity(0.5))
                    .when(!disabled, |el| el.cursor_pointer())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if disabled {
                            return;
                        }
                        let d = &mut this.settings.dashboard;
                        let mut list: Vec<String> = d.period_choices().into_iter().map(String::from).collect();
                        if let Some(i) = list.iter().position(|x| x == p) {
                            list.remove(i);
                        } else {
                            list.push(p.to_string());
                        }
                        d.visible_periods = super::settings::normalize_visible_periods(&serde_json::json!(list));
                        if d.visible_periods.len() == PERIODS.len() {
                            d.visible_periods.clear();
                        }
                        this.save_settings();
                        let tabs = this.dashboard_period_tabs();
                        if !tabs.contains(&this.dashboard.period) {
                            this.dashboard.period = tabs.first().copied().unwrap_or(PeriodKind::Today);
                        }
                        cx.notify();
                    }))
                    .child(t(&format!("dashboard.period.{p}")))
            }));
            let toggle = |id: &'static str,
                          label: SharedString,
                          on: bool,
                          apply: fn(&mut super::settings::DashboardSettings, bool),
                          cx: &mut Context<Self>| {
                settings_row(label).child(switch(id, on).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    apply(&mut this.settings.dashboard, !on);
                    this.save_settings();
                    let tabs = this.dashboard_period_tabs();
                    if !tabs.contains(&this.dashboard.period) {
                        this.dashboard.period = tabs.first().copied().unwrap_or(PeriodKind::Today);
                    }
                    cx.notify();
                })))
            };
            // `<select>` rows (`dashboardSelectControls` → `selectControl.js`).
            let select = |id: &'static str,
                          label: SharedString,
                          options: Vec<(&'static str, SharedString)>,
                          current: String,
                          apply: crate::settings_panel::controls::OnPick,
                          cx: &mut Context<Self>| {
                settings_row(label).child(
                    self.render_select(
                        id,
                        &current,
                        options
                            .into_iter()
                            .map(|(v, l)| crate::settings_panel::controls::SelectOption {
                                value: v.into(),
                                label: l,
                                description: None,
                            })
                            .collect(),
                        apply,
                        cx,
                    )
                    .max_w(px(170.)),
                )
            };
            // `renderDashboardBackdrop`
            let mut backdrops: Vec<(&'static str, SharedString)> = vec![
                ("inherit", t("settings.edgeDock.macBackdropInherit")),
                ("solid", t("dashboard.settings.backdropSolid")),
            ];
            if cfg!(target_os = "macos") {
                backdrops.push(("vibrancy", t("settings.appearance.macBackdropVibrancy")));
                if crate::settings::appearance::native_material().liquid_glass_supported {
                    backdrops.push(("liquid-glass", t("settings.appearance.macBackdropLiquidGlass")));
                    backdrops.push(("liquid-glass-clear", t("settings.appearance.macBackdropLiquidGlassClear")));
                }
            } else if cfg!(target_os = "windows") {
                backdrops.push(("acrylic", t("settings.appearance.windowsBackdropAcrylic")));
                backdrops.push(("mica", t("settings.appearance.windowsBackdropMica")));
                backdrops.push(("mica-alt", t("settings.appearance.windowsBackdropMicaAlt")));
                backdrops.push(("accent", t("settings.appearance.windowsBackdropAccent")));
            }
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .child(div().text_size(ts(13.)).font_weight(FontWeight::SEMIBOLD).child(t("dashboard.settings.title")))
                .child(
                    group(t("periodRange.tabsTitle"))
                        .child(toggle(
                            "dash-follow-periods",
                            t("dashboard.settings.followPeriods"),
                            follow,
                            |d, v| d.follow_period_tabs = v,
                            cx,
                        ))
                        .child(chips),
                )
                .child(
                    group(t("dashboard.tab.activity"))
                        .child(toggle(
                            "dash-show-velocity",
                            t("dashboard.velocity.title"),
                            s.show_velocity,
                            |d, v| d.show_velocity = v,
                            cx,
                        ))
                        .child(toggle(
                            "dash-show-quotas",
                            t("home.limits"),
                            s.show_quotas,
                            |d, v| d.show_quotas = v,
                            cx,
                        ))
                        .child(toggle(
                            "dash-highlight-low",
                            t("settings.home.showLimitBars"),
                            s.highlight_low_limits,
                            |d, v| d.highlight_low_limits = v,
                            cx,
                        ))
                        .child(
                            div()
                                .id("dash-quota-order-open")
                                .test_support()
                                .py(px(4.))
                                .text_size(ts(11.5))
                                .text_color(theme::accent())
                                .cursor_pointer()
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.dashboard.quota_order_open = true;
                                    cx.notify();
                                }))
                                .child(format!("{} ›", t("dashboard.settings.quotaOrder"))),
                        )
                        .child(select(
                            "dash-ribbon-mode",
                            t("dashboard.settings.ribbonMode"),
                            vec![
                                ("tools", t("dashboard.settings.ribbonTools")),
                                ("tokens", t("dashboard.settings.ribbonTokens")),
                            ],
                            s.ribbon_mode.clone(),
                            |this, v, window, cx| {
                                this.settings.dashboard.ribbon_mode = v.into();
                                dashboard_setting_saved(this, window, cx);
                            },
                            cx,
                        ))
                        .child(select(
                            "dash-flow-mode",
                            t("dashboard.settings.flowMode"),
                            vec![
                                ("sync", t("dashboard.settings.flowModeSync")),
                                ("stagger", t("dashboard.settings.flowModeStagger")),
                            ],
                            s.flow_mode.clone(),
                            |this, v, window, cx| {
                                this.settings.dashboard.flow_mode = v.into();
                                dashboard_setting_saved(this, window, cx);
                            },
                            cx,
                        ))
                        .child(toggle(
                            "dash-flow-tooltips",
                            t("dashboard.settings.flowTooltips"),
                            s.show_flow_tooltips,
                            |d, v| d.show_flow_tooltips = v,
                            cx,
                        )),
                )
                .child(
                    group(t("settings.appearance.title"))
                        .child(select(
                            "dash-window-behavior",
                            t("settings.display.windowBehavior"),
                            vec![
                                ("floating", t("settings.windowBehavior.floating")),
                                ("normal", t("settings.windowBehavior.normal")),
                                ("desktop", t("settings.windowBehavior.desktop")),
                            ],
                            s.window_behavior.clone(),
                            |this, v, window, cx| {
                                this.settings.dashboard.window_behavior = v.into();
                                dashboard_setting_saved(this, window, cx);
                            },
                            cx,
                        ))
                        .child(select(
                            "dash-backdrop",
                            t("dashboard.settings.backdrop"),
                            backdrops,
                            s.backdrop.clone(),
                            |this, v, window, cx| {
                                this.settings.dashboard.backdrop = v.into();
                                dashboard_setting_saved(this, window, cx);
                            },
                            cx,
                        )),
                )
                .child(div().child(ui::seg(
                    "dash-open-app-settings",
                    vec![SegItem::new("dash-open-app-settings-btn", t("dashboard.settings.openApp"), false).on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            // `dashboard:openAppSettings`: back to the widget's settings.
                            this.close_dashboard(window, cx);
                            this.open_settings_panel(window, cx);
                        }),
                    )],
                    SegSize::Md,
                )))
                .into_any_element()
        };
        deferred(
            div().absolute().top(px(44.)).right(px(22.)).child(
                popup()
                    .id("dash-settings")
                    .occlude()
                    .w(px(330.))
                    .max_h(px(600.))
                    .overflow_y_scroll()
                    .p(px(14.))
                    .text_size(ts(11.5))
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.dashboard.settings_open = false;
                        this.dashboard.quota_order_open = false;
                        cx.notify();
                    }))
                    .child(body),
            ),
        )
        .with_priority(3)
        .into_any_element()
    }

    /// `#dashQuotaOrder`: least remaining first, or a custom order dragged
    /// into place (`dashboardQuotaProviderOrder`).
    fn render_quota_order(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let order = self.settings.dashboard.quota_provider_order.clone();
        let providers: Vec<String> = {
            let ordered = crate::views::limits::ordered_limit_providers(
                self.displayed_limits(),
                self.settings.limit_providers.as_deref(),
            );
            let mut ids: Vec<String> = ordered.iter().map(|(id, _)| id.to_string()).collect();
            let custom: Vec<&str> = order.split(',').filter(|s| !s.is_empty()).collect();
            if !custom.is_empty() {
                ids.sort_by_key(|id| custom.iter().position(|c| c == id).unwrap_or(usize::MAX));
            }
            ids
        };
        let count = providers.len();
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .id("dash-quota-order-back")
                    .text_size(ts(11.))
                    .text_color(theme::accent())
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.dashboard.quota_order_open = false;
                        cx.notify();
                    }))
                    .child(format!("‹ {}", t("dashboard.settings.title"))),
            )
            .child(div().text_size(ts(13.)).font_weight(FontWeight::SEMIBOLD).child(t("dashboard.settings.quotaOrder")))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_1()
                            .text_size(ts(10.5))
                            .text_color(theme::readable_muted())
                            .child(t("dashboard.settings.quotaOrderHint")),
                    )
                    .child(
                        div()
                            .id("dash-quota-order-reset")
                            .test_support()
                            .px(px(6.))
                            .when(order.is_empty(), |el| el.opacity(0.4))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.settings.dashboard.quota_provider_order.clear();
                                this.save_settings();
                                cx.notify();
                            }))
                            .child("↺"),
                    ),
            )
            .child(
                // `#dashQuotaOrderList`: drag a row (or its handle with
                // ArrowUp / ArrowDown / Home / End) to reorder.
                div().flex().flex_col().gap(px(2.)).children(providers.iter().enumerate().map(|(i, id)| {
                    let label: SharedString = tm_core::limits::catalog::provider_label(id).to_string().into();
                    let focus = self
                        .dashboard
                        .quota_handle_focus
                        .entry(id.clone())
                        .or_insert_with(|| cx.focus_handle())
                        .clone();
                    let key_id = id.clone();
                    let key_list = providers.clone();
                    let row = div()
                        .id(SharedString::from(format!("dash-quota-row-{id}")))
                        .test_support()
                        .group("dash-quota-row")
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .mx(px(-2.))
                        .px(px(2.))
                        .py(px(1.))
                        .min_h(px(26.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(transparent_black())
                        .child(div().flex_1().min_w_0().truncate().text_size(ts(11.)).child(label.clone()))
                        .child(
                            // `.preference-order-handle`
                            div()
                                .id(SharedString::from(format!("dash-quota-handle-{id}")))
                                .test_support()
                                .track_focus(&focus)
                                .flex_none()
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(6.))
                                .border_1()
                                .border_color(transparent_black())
                                .text_color(theme::muted())
                                .when(count < 2, |el| el.opacity(0.34))
                                .when(count > 1, |el| {
                                    el.cursor_grab()
                                        .hover(|s| {
                                            s.border_color(theme::line_strong())
                                                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                                                .text_color(theme::text())
                                        })
                                        .focus(|s| {
                                            s.border_color(alpha(theme::accent_rgb(), 0.5))
                                                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                                                .text_color(theme::text())
                                        })
                                })
                                .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                                    let from = i;
                                    let last = key_list.len().saturating_sub(1);
                                    let to = match e.keystroke.key.as_str() {
                                        "up" => from.checked_sub(1),
                                        "down" => Some(from + 1).filter(|&j| j <= last),
                                        "home" => Some(0),
                                        "end" => Some(last),
                                        _ => return,
                                    };
                                    cx.stop_propagation();
                                    let Some(to) = to else { return };
                                    this.reorder_dashboard_quota(&key_list, &key_id, to, cx);
                                    if let Some(f) = this.dashboard.quota_handle_focus.get(&key_id) {
                                        window.focus(f, cx);
                                    }
                                }))
                                .child(order_dots()),
                        );
                    if count < 2 {
                        return row.into_any_element();
                    }
                    let list = providers.clone();
                    row.cursor_grab()
                        .on_drag(DraggedQuota { id: id.clone(), label }, |dragged, _, _, cx| {
                            cx.new(|_| dragged.clone())
                        })
                        .drag_over::<DraggedQuota>(|s, _, _, _| {
                            s.border_color(alpha(theme::accent_rgb(), 0.62)).bg(alpha(theme::panel_rgb(), 0.96))
                        })
                        .on_drop(cx.listener(move |this, dragged: &DraggedQuota, _, cx| {
                            this.reorder_dashboard_quota(&list, &dragged.id, i, cx);
                        }))
                        .into_any_element()
                })),
            )
            .into_any_element()
    }

    /// `#dashDrawer` (`openDrawer` → attribution / usage / session / day).
    fn render_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(drawer) = self.dashboard.drawer.clone() else { return div().into_any_element() };
        let super::drawer::DrawerContent { title, subtitle, icon, sections } =
            self.dashboard_drawer_content(&drawer, cx);
        let _ = window;
        deferred(
            div()
                .absolute()
                .inset_0()
                .child(
                    // `.dash-drawer-scrim`
                    div().id("dash-drawer-scrim").absolute().inset_0().bg(alpha(0x000000, 0.08)).on_click(cx.listener(
                        |this, _: &ClickEvent, _, cx| {
                            this.dashboard.drawer = None;
                            cx.notify();
                        },
                    )),
                )
                .child(
                    popup()
                        .id("dash-drawer")
                        .test_support()
                        .occlude()
                        .absolute()
                        .top(px(48.))
                        .right(px(14.))
                        .bottom(px(14.))
                        .w(px(410.))
                        .rounded(px(14.))
                        .flex()
                        .flex_col()
                        .overflow_hidden()
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .justify_between()
                                .gap(px(10.))
                                .pt(px(16.))
                                .px(px(18.))
                                .pb(px(10.))
                                .child(
                                    div().flex().items_center().gap(px(10.)).min_w_0().children(icon).child(
                                        div()
                                            .min_w_0()
                                            .flex()
                                            .flex_col()
                                            .gap(px(2.))
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(ts(14.))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .child(title),
                                            )
                                            .child(
                                                div()
                                                    .truncate()
                                                    .text_size(ts(11.))
                                                    .text_color(theme::readable_muted())
                                                    .child(subtitle),
                                            ),
                                    ),
                                )
                                .child(ui::icon_button("dash-drawer-close").child("×").on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| {
                                        this.dashboard.drawer = None;
                                        cx.notify();
                                    },
                                ))),
                        )
                        .child(
                            div()
                                .id("dash-drawer-body")
                                .track_scroll(&self.dashboard.drawer_scroll)
                                .flex_1()
                                .min_h_0()
                                .overflow_y_scroll()
                                .px(px(18.))
                                .pb(px(18.))
                                .flex()
                                .flex_col()
                                .gap(px(14.))
                                .children(sections),
                        ),
                ),
        )
        .with_priority(2)
        .into_any_element()
    }
}

/// `.dash-settings-group`
fn group(title: SharedString) -> Div {
    div().flex().flex_col().gap(px(6.)).pt(px(8.)).border_t_1().border_color(theme::row_divider()).child(
        div()
            .text_size(ts(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::readable_muted())
            .child(title.to_uppercase()),
    )
}

/// `.settings-item`
fn settings_row(label: SharedString) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(10.))
        .min_h(px(24.))
        .child(div().flex_1().min_w_0().child(label))
}

/// A checkbox-style toggle (`<input type="checkbox">` rendered as a switch).
fn switch(id: &'static str, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .w(px(28.))
        .h(px(16.))
        .flex_none()
        .rounded_full()
        .p(px(2.))
        .flex()
        .when(on, |el| el.justify_end())
        .bg(if on { theme::accent() } else { alpha(theme::overlay_rgb(), 0.18) })
        .cursor_pointer()
        .child(div().size(px(12.)).rounded_full().bg(gpui_kit::white()))
}

/// `#dashTooltip` at the pointer (above it, flipped inside the window).
fn render_tooltip(tip: super::Tip, at: Point<Pixels>, window: &Window) -> AnyElement {
    let viewport = window.viewport_size();
    let width = 220.;
    let x = (f32::from(at.x) + 12.).min(f32::from(viewport.width) - width - 8.).max(8.);
    let rows = tip.rows.len() + tip.head.is_some() as usize + tip.subs.len();
    let height = rows as f32 * 18. + 14.;
    let y = if f32::from(at.y) - height - 12. > 8. { f32::from(at.y) - height - 12. } else { f32::from(at.y) + 16. };
    deferred(
        div().absolute().left(px(x)).top(px(y)).child(
            popup()
                .rounded(px(9.))
                .max_w(px(width + 80.))
                .py(px(7.))
                .px(px(10.))
                .flex()
                .flex_col()
                .gap(px(3.))
                .text_size(ts(11.))
                .children(tip.head.map(|h| div().font_weight(FontWeight::SEMIBOLD).child(h)))
                .children(tip.rows.into_iter().map(|(dot, name, val)| {
                    div()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .children(dot.map(|c| div().size(px(7.)).rounded(px(2.)).bg(c)))
                        .child(div().flex_1().text_color(theme::readable_muted()).child(name))
                        .child(div().font_features(tabular_nums()).child(val))
                }))
                .children(
                    tip.subs.into_iter().map(|s| div().text_size(ts(10.)).text_color(theme::readable_muted()).child(s)),
                ),
        ),
    )
    .with_priority(4)
    .into_any_element()
}

/// Save a Dashboard setting edit and apply it to the open window.
fn dashboard_setting_saved(this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>) {
    this.save_settings();
    this.apply_dashboard_window(window, cx);
    cx.notify();
}
