//! Tools view: usage per client (upstream `toolRowsForPeriod` and the tool
//! accordion in `renderer/app.js`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::format;
use tm_core::usage::{TokenBreakdown, Totals};
use tm_core::{catalog, client_prefs};

use crate::app::{DataState, TokenMonitor};
use crate::assets::brand_icon;
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::{tabular_nums, vendor_fill};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToolDetailMode {
    #[default]
    Tokens,
    Models,
}

#[derive(Debug, Default)]
pub struct ToolsState {
    pub expanded_client: Option<String>,
    pub detail_mode: ToolDetailMode,
}

impl TokenMonitor {
    /// `toolRowsForPeriod`: clients with usage minus `hiddenClients`,
    /// largest first, then `clientDisplayOrder` or `pinnedClients` applied.
    fn tool_rows(&self) -> Vec<(String, Totals)> {
        let known: Vec<&str> = catalog::CLIENTS.iter().map(|v| v.id).collect();
        let s = &self.settings;
        let mut rows: Vec<(String, Totals)> = self
            .current_period()
            .clients
            .iter()
            .filter(|(_, t)| t.tokens > 0 || t.cost_usd > 0.0)
            .map(|(id, t)| (id.clone(), t.clone()))
            .collect();
        rows.sort_by(|a, b| {
            b.1.tokens
                .cmp(&a.1.tokens)
                .then(b.1.cost_usd.total_cmp(&a.1.cost_usd))
                .then(catalog::display_index(&a.0).cmp(&catalog::display_index(&b.0)))
        });
        let rows = client_prefs::apply(rows, |r| r.0.as_str(), "", &s.hidden_clients, &known, "");
        client_prefs::apply(rows, |r| r.0.as_str(), &s.client_display_order, "", &known, &s.pinned_clients)
    }

    /// `.breakdown` for the Tools view.
    pub(crate) fn render_tools(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.tool_rows();
        if rows.is_empty() {
            let message = t(match self.data {
                DataState::Loading => "home.usageCollecting",
                _ => "home.noTools",
            });
            return div()
                .flex_1()
                .pt(px(12.))
                .text_size(theme::ts(11.))
                .text_color(theme::muted())
                .child(message)
                .into_any_element();
        }
        let max = rows.iter().map(|(_, t)| t.tokens).max().unwrap_or(0).max(1);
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
                rows.into_iter().map(|(id, totals)| self.render_tool_row(id, totals, max, cx)).collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    /// `.row` (tool variant) with its accordion.
    fn render_tool_row(&self, id: String, totals: Totals, max: u64, cx: &mut Context<Self>) -> AnyElement {
        let vendor = catalog::client(&id);
        let label = catalog::client_label(&id);
        let fill = vendor_fill(&id);
        let expanded = self.tools.expanded_client.as_deref() == Some(id.as_str());
        let fraction = (totals.tokens as f32 / max as f32).clamp(0.0, 1.0);
        let icon = vendor.map(|v| brand_icon(v.icon)).unwrap_or_else(|| brand_icon("token-monitor"));
        let toggle_id = id.clone();

        div()
            .id(SharedString::from(format!("tool-row-{id}")))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.tools.expanded_client = if this.tools.expanded_client.as_deref() == Some(toggle_id.as_str()) {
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
                        // `.row-name`
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .text_color(theme::text())
                            .child(if self.settings.show_tool_icons {
                                svg().path(icon).size(px(12.)).flex_none().text_color(theme::text()).into_any_element()
                            } else {
                                // `.row-mark.dot`
                                div().size(px(8.)).flex_none().rounded_full().bg(fill).into_any_element()
                            })
                            .child(div().min_w_0().truncate().child(label)),
                    )
                    .child(
                        // `.row-metrics`
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap(px(2.))
                            .flex_none()
                            .child(
                                div()
                                    .text_color(theme::text())
                                    .font_features(tabular_nums())
                                    .child(format::number(totals.tokens)),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .text_color(theme::muted())
                                    .child(format::cost_label(totals.cost_usd, totals.unpriced)),
                            ),
                    ),
            )
            .child(
                // `.bar` / `.bar-fill`
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(alpha(theme::sunken_rgb(), 0.46))
                    .child(div().h_full().w(relative(fraction)).rounded(px(3.)).bg(fill)),
            )
            .when(expanded, |el| el.child(self.render_tool_detail(&id, &totals)))
            .into_any_element()
    }

    /// `renderToolDetailAccordion`
    fn render_tool_detail(&self, id: &str, totals: &Totals) -> impl IntoElement {
        let models = self.model_rows(id);
        let mode = if self.tools.detail_mode == ToolDetailMode::Models && !models.is_empty() {
            ToolDetailMode::Models
        } else {
            ToolDetailMode::Tokens
        };
        let mut rows: Vec<(SharedString, String, Option<f64>)> = Vec::new();
        match mode {
            ToolDetailMode::Tokens => {
                let parts = TokenBreakdown::from_totals(totals);
                let (hit, miss) = parts.input_percentages();
                rows.push((t("dashboard.tooltip.inputCacheHit"), format::number(parts.cache_read), Some(hit)));
                rows.push((t("dashboard.tooltip.inputCacheMiss"), format::number(parts.cache_miss), Some(miss)));
                rows.push((t("dashboard.tooltip.output"), format::number(parts.output), None));
            }
            ToolDetailMode::Models => {
                for (name, model_totals, percent) in models {
                    let metric = if model_totals.tokens > 0 {
                        format::number(model_totals.tokens)
                    } else {
                        format::usd(model_totals.cost_usd)
                    };
                    rows.push((name.into(), metric, (model_totals.tokens > 0).then_some(percent)));
                }
            }
        }

        // `.row-accordion-inner` > `.accordion-content`
        div()
            .ml(px(4.))
            .pl(px(12.))
            .border_l_1()
            .border_color(alpha(theme::overlay_rgb(), 0.08))
            .flex()
            .flex_col()
            .gap(px(3.))
            .pt(px(5.))
            .pb(px(2.))
            .children(rows.into_iter().map(|(label, value, percent)| {
                // `.accordion-row`
                div()
                    .flex()
                    .justify_between()
                    .items_baseline()
                    .gap(px(12.))
                    .text_size(theme::ts(11.))
                    .line_height(theme::ts(14.85))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_baseline()
                            .gap(px(6.))
                            .text_color(theme::muted())
                            .child(div().min_w_0().truncate().child(label))
                            .when_some(percent, |el, p| {
                                el.child(div().text_size(theme::ts(10.)).opacity(0.6).child(format::detail_percent(p)))
                            }),
                    )
                    .child(div().flex_none().text_color(theme::text()).opacity(0.85).child(value))
            }))
    }

    /// `toolDetails.modelRowsForTool`
    pub(crate) fn model_rows(&self, client: &str) -> Vec<(String, Totals, f64)> {
        let period = self.current_period();
        let total = period.clients.get(client).map(|t| t.tokens).unwrap_or(0);
        let mut rows: Vec<(String, Totals, f64)> = period
            .client_models
            .get(client)
            .map(|models| {
                models
                    .iter()
                    .map(|(name, t)| {
                        let pct = if total > 0 { (t.tokens as f64 / total as f64 * 100.0).min(100.0) } else { 0.0 };
                        (name.clone(), t.clone(), pct)
                    })
                    .collect()
            })
            .unwrap_or_default();
        rows.sort_by(|a, b| {
            b.1.tokens.cmp(&a.1.tokens).then(b.1.cost_usd.total_cmp(&a.1.cost_usd)).then(a.0.cmp(&b.0))
        });
        rows
    }

    pub(crate) fn tools_footer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let show = self.tools.expanded_client.as_ref().is_some_and(|c| !self.model_rows(c).is_empty());
        show.then(|| self.render_tool_detail_footer(cx).into_any_element())
    }

    /// `#toolDetailFooter`: Tokens / Models for the expanded tool row.
    fn render_tool_detail_footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let option = |id: &'static str, label: SharedString, mode: ToolDetailMode| {
            let pressed = self.tools.detail_mode == mode;
            div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w_0()
                .h_full()
                .px(px(7.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::ts(10.))
                .truncate()
                .cursor_pointer()
                .map(|el| {
                    if pressed {
                        el.bg(alpha(theme::overlay_rgb(), 0.08)).text_color(theme::text())
                    } else {
                        el.text_color(theme::muted())
                    }
                })
                .hover(|s| s.text_color(theme::text()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.tools.detail_mode = mode;
                    cx.notify();
                }))
                .child(label)
        };
        div()
            .flex()
            .flex_none()
            .w(px(104.))
            .h(px(30.))
            .overflow_hidden()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.18))
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .child(option("detail-tokens", t("dashboard.heatmap.tokens"), ToolDetailMode::Tokens))
            .child(option("detail-models", t("views.model"), ToolDetailMode::Models))
    }
}
