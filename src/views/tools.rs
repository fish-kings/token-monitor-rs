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

/// `qoderDisplay.groupRows`: Qoder and Qoder CN as one `qoder` row at the
/// first edition's position, values summed.
fn group_qoder_rows(rows: Vec<(String, Totals)>, separate: bool) -> Vec<(String, Totals)> {
    if separate || !rows.iter().any(|r| client_prefs::is_qoder(&r.0)) {
        return rows;
    }
    let mut group = Totals::default();
    for (_, t) in rows.iter().filter(|r| client_prefs::is_qoder(&r.0)) {
        group.tokens += t.tokens;
        group.cost_usd += t.cost_usd;
        group.cache_read += t.cache_read;
        group.cache_write += t.cache_write;
        group.output += t.output;
        group.unpriced += t.unpriced;
    }
    let mut inserted = false;
    let mut out = Vec::new();
    for row in rows {
        if !client_prefs::is_qoder(&row.0) {
            out.push(row);
        } else if !inserted {
            inserted = true;
            out.push(("qoder".to_string(), group.clone()));
        }
    }
    out
}

impl TokenMonitor {
    /// `separateQoderClients` (default off: Qoder and Qoder CN share a row).
    fn separate_qoder(&self) -> bool {
        self.settings.separate_qoder_clients
    }

    /// `toolRowsForPeriod`: clients with usage minus `hiddenClients`,
    /// Qoder editions grouped (`qoderDisplay.groupRows`), largest first, then
    /// `clientDisplayOrder` or `pinnedClients` applied.
    fn tool_rows(&self) -> Vec<(String, Totals)> {
        let known: Vec<&str> = catalog::CLIENTS.iter().map(|v| v.id).collect();
        let s = &self.settings;
        let separate = self.separate_qoder();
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
        let mut rows = group_qoder_rows(rows, separate);
        rows.sort_by_key(|a| std::cmp::Reverse(a.1.tokens));
        client_prefs::apply(
            rows,
            |r| r.0.as_str(),
            &client_prefs::qoder_display_preference(&s.client_display_order, separate),
            "",
            &known,
            &client_prefs::qoder_display_preference(&s.pinned_clients, separate),
        )
    }

    /// `.breakdown` for the Tools view.
    pub(crate) fn render_tools(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.tool_rows();
        if rows.is_empty() {
            let message = t(match self.data {
                DataState::Loading => self.usage_pending_key(),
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
                            .child(crate::shell::detail_token_toggle(
                                div().text_color(theme::text()).font_features(tabular_nums()).child(
                                    crate::shell::row_number(&format!("tool:{id}"), totals.tokens, theme::ts(12.)),
                                ),
                                SharedString::from(format!("tool-tokens-{id}")),
                            ))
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
                rows.push((
                    t("dashboard.tooltip.inputCacheHit"),
                    crate::shell::detail_tokens(parts.cache_read),
                    Some(hit),
                ));
                rows.push((
                    t("dashboard.tooltip.inputCacheMiss"),
                    crate::shell::detail_tokens(parts.cache_miss),
                    Some(miss),
                ));
                rows.push((t("dashboard.tooltip.output"), crate::shell::detail_tokens(parts.output), None));
            }
            ToolDetailMode::Models => {
                for (name, model_totals, percent) in models {
                    let metric = if model_totals.tokens > 0 {
                        crate::shell::detail_tokens(model_totals.tokens)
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
        let period = self.aliased_period();
        // The grouped Qoder row lists both editions' models.
        let members: Vec<&str> =
            if client == "qoder" && !self.separate_qoder() { client_prefs::QODER_IDS.to_vec() } else { vec![client] };
        let total: u64 = members.iter().filter_map(|c| period.clients.get(*c)).map(|t| t.tokens).sum();
        let mut merged: std::collections::BTreeMap<String, Totals> = std::collections::BTreeMap::new();
        for member in &members {
            for (model, t) in period.client_models.get(*member).into_iter().flatten() {
                let row = merged.entry(model.clone()).or_default();
                row.tokens += t.tokens;
                row.cost_usd += t.cost_usd;
                row.cache_read += t.cache_read;
                row.cache_write += t.cache_write;
                row.output += t.output;
                row.unpriced += t.unpriced;
            }
        }
        let mut rows: Vec<(String, Totals, f64)> = Some(&merged)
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
        (show && self.footer_switch_fits()).then(|| self.render_tool_detail_footer(cx).into_any_element())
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
                // Upstream's 7px, given up to the label before it is shortened.
                .px(px(3.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::ts(10.))
                // GPUI clips rectangularly: the pressed fill follows the capsule.
                .when(crate::native::glass_chrome::active(), |el| {
                    if mode == ToolDetailMode::Tokens { el.rounded_l(px(999.)) } else { el.rounded_r(px(999.)) }
                })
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
                .child(div().min_w_0().truncate().child(label))
        };
        div()
            .flex()
            // It yields after the view switcher (`footer_switch_fits`).
            .flex_shrink(1.)
            .min_w_0()
            .w(px(104.))
            .h(px(30.))
            .overflow_hidden()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.18))
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .map(|el| crate::native::glass_chrome::capsule(el, false))
            .child(option("detail-tokens", t("dashboard.heatmap.tokens"), ToolDetailMode::Tokens))
            .child(option("detail-models", t("views.model"), ToolDetailMode::Models))
    }
}
