//! Dashboard overlays: the device scope trigger and menu (`#dashDeviceScope`,
//! `#dashDeviceMenu`, `renderDeviceSelector`), the settings popover
//! (`#dashSettings`, `syncDashboardSettings`, the quota order subpage), the
//! slide-over drawer (`#dashDrawer`, `openDrawer`) and the tooltip
//! (`#dashTooltip`, `positionTooltip`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::PeriodKind;

use super::model::{self, AnatomyInput, Axis};
use super::overview::token_kind_color;
use super::settings::PERIODS;
use super::ui::{self, SegItem, SegSize};
use super::work::{Overview, share_text};
use super::{Drawer, compact, cost, exact, long_date};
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

impl TokenMonitor {
    /// `#dashDeviceTrigger`: shown in fleet mode (more than one device).
    pub(super) fn render_dashboard_device_trigger(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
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
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // `selectDashboardDevice`
                    this.dashboard.device = pick.clone();
                    this.dashboard.device_menu_open = false;
                    this.dashboard.drawer = None;
                    this.dashboard.motion_started = Some(std::time::Instant::now());
                    cx.notify();
                }))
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
            let select = |id: &'static str,
                          label: SharedString,
                          options: Vec<(&'static str, SharedString)>,
                          current: String,
                          apply: fn(&mut TokenMonitor, &str),
                          cx: &mut Context<Self>| {
                div().flex().flex_col().gap(px(5.)).child(label).child(ui::seg(
                    id,
                    options
                        .into_iter()
                        .map(|(v, l)| {
                            SegItem::new(format!("{id}-{v}"), l, current == v).on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    apply(this, v);
                                    this.save_settings();
                                    this.apply_dashboard_window(window, cx);
                                    cx.notify();
                                },
                            ))
                        })
                        .collect(),
                    SegSize::Sm,
                ))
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
                            |this, v| this.settings.dashboard.ribbon_mode = v.into(),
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
                            |this, v| this.settings.dashboard.flow_mode = v.into(),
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
                            |this, v| this.settings.dashboard.window_behavior = v.into(),
                            cx,
                        ))
                        .child(select(
                            "dash-backdrop",
                            t("dashboard.settings.backdrop"),
                            backdrops,
                            s.backdrop.clone(),
                            |this, v| this.settings.dashboard.backdrop = v.into(),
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

    /// `#dashQuotaOrder`: least remaining first, or a custom order moved
    /// up / down (`dashboardQuotaProviderOrder`).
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
            .children(providers.iter().enumerate().map(|(i, id)| {
                let mv = |delta: i32, providers: Vec<String>| {
                    move |this: &mut TokenMonitor, _: &ClickEvent, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        let mut list = providers.clone();
                        let j = i as i32 + delta;
                        if j < 0 || j as usize >= list.len() {
                            return;
                        }
                        list.swap(i, j as usize);
                        this.settings.dashboard.quota_provider_order = list.join(",");
                        this.save_settings();
                        cx.notify();
                    }
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(5.))
                    .px(px(6.))
                    .rounded(px(7.))
                    .bg(alpha(theme::overlay_rgb(), 0.04))
                    .child(div().flex_1().child(tm_core::limits::catalog::provider_label(id).to_string()))
                    .child(
                        div()
                            .id(("dash-quota-up", i))
                            .px(px(4.))
                            .cursor_pointer()
                            .when(i == 0, |el| el.opacity(0.3))
                            .on_click(cx.listener(mv(-1, providers.clone())))
                            .child("↑"),
                    )
                    .child(
                        div()
                            .id(("dash-quota-down", i))
                            .px(px(4.))
                            .cursor_pointer()
                            .when(i + 1 == count, |el| el.opacity(0.3))
                            .on_click(cx.listener(mv(1, providers.clone())))
                            .child("↓"),
                    )
            }))
            .into_any_element()
    }

    /// `#dashDrawer` (`openDrawer` → attribution / usage / session / day).
    fn render_drawer(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(drawer) = self.dashboard.drawer.clone() else { return div().into_any_element() };
        let o = self.dashboard_overview();
        let kind = self.dashboard.period;
        let period = self.dashboard_period(kind).cloned().unwrap_or_default();
        let icons = self.settings.show_tool_icons;
        let mut title = String::new();
        let mut subtitle = String::new();
        let mut icon: Option<AnyElement> = None;
        let mut sections: Vec<AnyElement> = Vec::new();
        match &drawer {
            Drawer::Attribution { kind: axis, id } => {
                let rows = if *axis == Axis::Client { &o.tools } else { &o.models };
                let row = rows.iter().find(|r| &r.id == id);
                title = row.map(|r| r.label.clone()).unwrap_or_else(|| id.clone());
                subtitle =
                    t(if *axis == Axis::Client { "dashboard.breakdown.tools" } else { "dashboard.breakdown.models" })
                        .to_string();
                icon = Some(if *axis == Axis::Client {
                    ui::client_mark(id, 16., icons)
                } else {
                    ui::model_mark(id, 16., icons)
                });
                if let Some(r) = row {
                    sections.push(usage_summary(
                        r.tokens,
                        r.cost,
                        r.unpriced,
                        vec![(t("dashboard.breakdown.tokenShare").to_string(), share_text(r.share))],
                    ));
                }
                // `attributionAnatomy(period, kind, id)`
                let totals = if *axis == Axis::Client {
                    period.clients.iter().filter(|(k, _)| model::canonical_client(k) == id).fold(
                        None,
                        |acc: Option<tm_core::usage::Totals>, (_, t)| {
                            let mut a = acc.unwrap_or_default();
                            a.tokens += t.tokens;
                            a.cache_read += t.cache_read;
                            a.cache_write += t.cache_write;
                            a.output += t.output;
                            Some(a)
                        },
                    )
                } else {
                    period.models.get(id).cloned()
                };
                if let Some(tt) = totals {
                    sections.push(composition(&model::compute_token_anatomy(Some(AnatomyInput::from_totals(&tt)))));
                }
                // Related: models of a tool / tools of a model, then sessions.
                let related: Vec<(String, u64, Rgba)> = if *axis == Axis::Client {
                    row.map(|r| r.models.iter().map(|(m, t)| (m.clone(), *t, ui::model_color(m))).collect())
                        .unwrap_or_default()
                } else {
                    let mut v: Vec<(String, u64, Rgba)> = period
                        .client_models
                        .iter()
                        .filter_map(|(c, ms)| {
                            ms.get(id).map(|t| (model::client_label(c), t.tokens, ui::client_color(c)))
                        })
                        .filter(|r| r.1 > 0)
                        .collect();
                    v.sort_by_key(|r| std::cmp::Reverse(r.1));
                    v
                };
                let total = row.map(|r| r.tokens).unwrap_or(0);
                if !related.is_empty() {
                    sections.push(breakdown_section(
                        t(if *axis == Axis::Client {
                            "dashboard.breakdown.models"
                        } else {
                            "dashboard.breakdown.tools"
                        })
                        .to_string(),
                        related,
                        total,
                    ));
                }
                let sessions: Vec<(String, u64, Rgba)> = o
                    .sessions
                    .iter()
                    .filter(|s| {
                        if *axis == Axis::Client {
                            model::canonical_client(&s.client) == id
                        } else {
                            s.model_tokens.contains_key(id)
                        }
                    })
                    .take(12)
                    .map(|s| (s.name.clone(), s.value, ui::client_color(&s.client)))
                    .collect();
                if !sessions.is_empty() {
                    sections.push(breakdown_section(t("dashboard.breakdown.sessions").to_string(), sessions, total));
                }
            }
            Drawer::Session { key } => {
                let row = o
                    .sessions
                    .iter()
                    .find(|s| &s.key == key)
                    .or_else(|| o.sessions.iter().flat_map(|s| s.group_rows.iter()).find(|m| &m.key == key));
                if let Some(s) = row {
                    title = s.name.clone();
                    subtitle = [s.client_label.clone(), s.project_label.clone()]
                        .into_iter()
                        .filter(|p| !p.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    icon = Some(ui::client_mark(&s.client, 16., icons));
                    sections.push(usage_summary(
                        s.value,
                        s.cost,
                        s.unpriced,
                        vec![
                            (t("dashboard.sessions.lastActivity").to_string(), s.activity_time.clone()),
                            (t("sessions.detail.model").to_string(), s.model_label.clone()),
                            (t("dashboard.hero.cacheHit").to_string(), s.usage.cache_hit_label()),
                            (t("dashboard.hero.liveRate").to_string(), s.usage.token_rate_label()),
                        ]
                        .into_iter()
                        .filter(|(_, v)| !v.is_empty())
                        .collect(),
                    ));
                    if let Some(session) = period.sessions.get(&s.key) {
                        sections.push(composition(&model::compute_token_anatomy(Some(AnatomyInput::from_totals(
                            &session.totals,
                        )))));
                        let mut models: Vec<(String, u64, Rgba)> =
                            session.models.iter().map(|(m, t)| (m.clone(), t.tokens, ui::model_color(m))).collect();
                        models.sort_by_key(|r| std::cmp::Reverse(r.1));
                        sections.push(breakdown_section(t("dashboard.breakdown.models").to_string(), models, s.value));
                    }
                    if !s.group_rows.is_empty() {
                        let members = s
                            .group_rows
                            .iter()
                            .map(|m| (m.name.clone(), m.value, ui::client_color(&m.client)))
                            .collect();
                        sections.push(breakdown_section(
                            t("dashboard.breakdown.sessions").to_string(),
                            members,
                            s.value,
                        ));
                    }
                }
            }
            Drawer::Workspace { key } => {
                if let Some(ws) = o.workspaces.iter().find(|w| &w.key == key) {
                    title = ws.name.clone();
                    subtitle = t("dashboard.work.workspaces").to_string();
                    icon = Some(
                        svg()
                            .path(crate::assets::ui_icon("views", "project-row"))
                            .size(px(16.))
                            .text_color(theme::text())
                            .into_any_element(),
                    );
                    sections.push(usage_summary(
                        ws.tokens,
                        ws.cost,
                        ws.unpriced,
                        vec![(t("dashboard.breakdown.share").to_string(), share_text(ws.share))],
                    ));
                    let tools = ws
                        .marks
                        .iter()
                        .map(|(c, s)| {
                            (model::client_label(c), (s.unwrap_or(0.) * ws.tokens as f64) as u64, ui::client_color(c))
                        })
                        .collect();
                    sections.push(breakdown_section(t("dashboard.breakdown.tools").to_string(), tools, ws.tokens));
                    let sessions = o
                        .sessions
                        .iter()
                        .filter(|s| tm_core::projects::canonical_project_key(&s.project_label) == *key)
                        .take(12)
                        .map(|s| (s.name.clone(), s.value, ui::client_color(&s.client)))
                        .collect();
                    sections.push(breakdown_section(
                        t("dashboard.breakdown.sessions").to_string(),
                        sessions,
                        ws.tokens,
                    ));
                }
            }
            Drawer::Machine { id } => {
                if let Some(m) = o.machines.iter().find(|m| &m.device_id == id) {
                    title = m.name.clone();
                    subtitle = m.platform_label.clone();
                    icon =
                        Some(svg().path(m.kind.icon_path()).size(px(16.)).text_color(theme::text()).into_any_element());
                    sections.push(usage_summary(
                        m.tokens,
                        m.cost,
                        m.period.unpriced_tokens,
                        vec![(
                            t("dashboard.breakdown.share").to_string(),
                            if o.fleet_mode { share_text(m.share) } else { "—".into() },
                        )],
                    ));
                    let mut tools: Vec<(String, u64, Rgba)> = m
                        .period
                        .clients
                        .iter()
                        .map(|(c, t)| (model::client_label(c), *t, ui::client_color(c)))
                        .collect();
                    tools.sort_by_key(|r| std::cmp::Reverse(r.1));
                    sections.push(breakdown_section(t("dashboard.breakdown.tools").to_string(), tools, m.tokens));
                }
            }
            Drawer::Day { date, axis } => {
                title = long_date(date);
                subtitle = date.clone();
                if let Some(day) =
                    self.trends.history.as_ref().and_then(|h| h.daily.iter().find(|d| &d.date == date)).cloned()
                {
                    sections.push(usage_summary(day.tokens, day.cost, day.unpriced, Vec::new()));
                    sections.push(composition(&model::compute_token_anatomy(Some(AnatomyInput::from_day(&day)))));
                    let mut rows: Vec<(String, u64, Rgba)> = model::trend_series_map(&day, *axis)
                        .into_iter()
                        .map(|(id, b)| {
                            if *axis == Axis::Model {
                                (id.clone(), b.tokens, ui::model_color(&id))
                            } else {
                                (model::client_label(&id), b.tokens, ui::client_color(&id))
                            }
                        })
                        .filter(|r| r.1 > 0)
                        .collect();
                    rows.sort_by_key(|r| std::cmp::Reverse(r.1));
                    sections.push(breakdown_section(
                        t(if *axis == Axis::Model {
                            "dashboard.breakdown.models"
                        } else {
                            "dashboard.breakdown.tools"
                        })
                        .to_string(),
                        rows,
                        day.tokens,
                    ));
                }
            }
        }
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

/// `drawerUsageSummary(tokens, cost, details)`
fn usage_summary(tokens: u64, usd: f64, unpriced: u64, details: Vec<(String, String)>) -> AnyElement {
    let cell = |icon: &str, label: SharedString, value: String| {
        div()
            .flex_1()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .text_size(ts(10.5))
                    .text_color(theme::readable_muted())
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("views", icon))
                            .size(px(12.))
                            .text_color(theme::readable_muted()),
                    )
                    .child(label),
            )
            .child(
                div()
                    .font_family(theme::display_font())
                    .text_size(ts(if value.len() > 10 { 17. } else { 21. }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_features(tabular_nums())
                    .child(value),
            )
    };
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(11.))
        .border_1()
        .border_color(ui::card_border())
        .bg(ui::card_bg())
        .child(div().flex().gap(px(12.)).child(cell("tool", t("dashboard.heatmap.tokens"), exact(tokens))).child(cell(
            "limits",
            t("dashboard.hero.cost"),
            cost(usd, unpriced),
        )))
        .when(!details.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_x(px(14.))
                    .gap_y(px(4.))
                    .text_size(ts(10.5))
                    .text_color(theme::readable_muted())
                    .children(details.into_iter().map(|(k, v)| {
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(k)
                            .child(div().text_color(theme::text()).font_weight(FontWeight::SEMIBOLD).child(v))
                    })),
            )
        })
        .into_any_element()
}

/// `drawerTokenComposition(segments)`
fn composition(anatomy: &model::Anatomy) -> AnyElement {
    if anatomy.segments.is_empty() {
        return div().into_any_element();
    }
    let total: f32 = anatomy.segments.iter().map(|s| s.tokens as f32).sum::<f32>().max(1.);
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(section_title(t("dashboard.anatomy.title").to_string()))
        .child(div().flex().w_full().h(px(6.5)).gap(px(2.)).rounded_full().overflow_hidden().children(
            anatomy.segments.iter().map(|s| {
                div()
                    .h_full()
                    .min_w(px(3.))
                    .rounded(px(2.))
                    .flex_basis(relative(s.tokens as f32 / total))
                    .flex_grow(1.)
                    .bg(token_kind_color(s.key))
            }),
        ))
        .children(anatomy.segments.iter().map(|s| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .text_size(ts(11.5))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(ui::swatch(token_kind_color(s.key)))
                        .child(t(s.label_key)),
                )
                .child(div().font_features(tabular_nums()).opacity(0.88).child(compact(s.tokens as f64)))
                .child(
                    div()
                        .w(px(44.))
                        .text_right()
                        .font_features(tabular_nums())
                        .opacity(0.56)
                        .child(format!("{:.1}%", s.share * 100.)),
                )
        }))
        .into_any_element()
}

/// `drawerUsageBreakdown`: rows with a share bar.
fn breakdown_section(title: String, rows: Vec<(String, u64, Rgba)>, total: u64) -> AnyElement {
    if rows.is_empty() {
        return div().into_any_element();
    }
    let max = rows.iter().map(|r| r.1).max().unwrap_or(1).max(1);
    div()
        .flex()
        .flex_col()
        .gap(px(2.))
        .child(section_title(title))
        .children(rows.into_iter().map(|(label, tokens, color)| {
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .py(px(5.))
                .text_size(ts(11.5))
                .child(
                    div()
                        .w(relative(0.42))
                        .min_w_0()
                        .flex()
                        .items_center()
                        .gap(px(7.))
                        .child(ui::swatch(ui::display_color(color)))
                        .child(div().truncate().child(label)),
                )
                .child(div().flex_1().h(px(5.)).rounded_full().bg(alpha(theme::overlay_rgb(), 0.06)).child(
                    div().h_full().w(relative(tokens as f32 / max as f32)).rounded_full().bg(ui::display_color(color)),
                ))
                .child(
                    div()
                        .w(px(56.))
                        .text_right()
                        .font_features(tabular_nums())
                        .opacity(0.88)
                        .child(compact(tokens as f64)),
                )
                .child(
                    div()
                        .w(px(40.))
                        .text_right()
                        .font_features(tabular_nums())
                        .opacity(0.56)
                        .child(share_text(if total > 0 { tokens as f64 / total as f64 } else { 0. })),
                )
        }))
        .into_any_element()
}

/// `.dash-drawer-section-title`
fn section_title(text: String) -> Div {
    div()
        .text_size(ts(10.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::readable_muted())
        .mb(px(2.))
        .child(text.to_uppercase())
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
