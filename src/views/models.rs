//! Models view: usage per model (upstream `modelRowsForPeriod`, `iconKindFor`
//! for the `model` breakdown, and the token accordion from
//! `renderToolDetailAccordion` in `renderer/app.js`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog::BarPaint;
use tm_core::format;
use tm_core::model_alias::{self, AliasResolver};
use tm_core::model_vendor::{self, model_vendor_for, vendor_mark};
use tm_core::projects::locale_cmp;
use tm_core::usage::{Period, TokenBreakdown, Totals};

use crate::app::{DataState, TokenMonitor};
use crate::assets::brand_icon;
use crate::i18n::t;
use crate::theme;
use crate::ui::{accordion, accordion_row, bar, empty_message, tabular_nums, vendor_fill};

/// `usageAttributionRows.UNATTRIBUTED_KEY`: usage no model accounts for.
const UNATTRIBUTED_KEY: &str = "__unattributed";

#[derive(Debug, Default)]
pub struct ModelsState {
    pub expanded_model: Option<String>,
}

/// The row's mark (`iconKindFor(…, 'model')`).
enum ModelMark {
    Icon(&'static str),
    Dot,
}

struct ModelRow {
    key: String,
    name: String,
    totals: Totals,
    mark: ModelMark,
    fill: Rgba,
}

fn paint(paint: BarPaint) -> Rgba {
    match paint {
        BarPaint::Ink => theme::text(),
        BarPaint::Rgb(c) => rgb(c),
    }
}

/// `unknownModelSource`: Codex when the whole `unknown` bucket is Codex's.
fn unknown_model_source(period: &Period) -> Option<&'static str> {
    let total = period.models.get("unknown").map(|t| t.tokens).unwrap_or(0);
    if total == 0 {
        return None;
    }
    let codex = period.client_models.get("codex").and_then(|m| m.get("unknown")).map(|t| t.tokens);
    if codex != Some(total) {
        return None;
    }
    let others = period
        .client_models
        .iter()
        .any(|(client, models)| client != "codex" && models.get("unknown").is_some_and(|t| t.tokens > 0));
    (!others).then_some("codex")
}

/// `.row-cost`: compact unpriced form (`$x + ?` / `—`).
pub(crate) fn row_cost_label(cost: f64, unpriced: u64) -> String {
    if unpriced > 0 {
        if cost > 0.0 { format!("{} + ?", format::usd(cost)) } else { "—".into() }
    } else {
        format::usd(cost)
    }
}

/// `rowWidth`: 2% floor for any non-zero row.
pub(crate) fn row_fraction(value: u64, max: u64) -> f32 {
    if value == 0 || max == 0 {
        return 0.0;
    }
    (value as f32 / max as f32 * 100.0).clamp(2.0, 100.0) / 100.0
}

impl TokenMonitor {
    /// `effectiveRankingMetric(rows, metric) === 'cost'`.
    /// `modelAliases` / `modelAliasGrouping` from the saved settings
    /// (`rs-settings.json`, else the installed app's `settings.json`; read
    /// only, re-read when the file changes).
    fn model_alias_settings(&self) -> (serde_json::Value, String) {
        type Cached = Option<(std::path::PathBuf, Option<std::time::SystemTime>, serde_json::Value, String)>;
        static CACHE: std::sync::Mutex<Cached> = std::sync::Mutex::new(None);
        let path = [self.settings.rs_path.as_ref(), self.settings.source.as_ref()]
            .into_iter()
            .flatten()
            .find(|p| p.exists())
            .cloned();
        let Some(path) = path else { return (serde_json::Value::Null, "off".into()) };
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((p, t, aliases, grouping)) = cache.as_ref()
            && *p == path
            && *t == mtime
        {
            return (aliases.clone(), grouping.clone());
        }
        let saved: serde_json::Value =
            std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let aliases = saved.get("modelAliases").cloned().unwrap_or_default();
        let grouping =
            model_alias::normalize_grouping(saved.get("modelAliasGrouping").and_then(|v| v.as_str()).unwrap_or(""))
                .to_string();
        *cache = Some((path, mtime, aliases.clone(), grouping.clone()));
        (aliases, grouping)
    }

    /// The alias resolver for the shown data (`aliasPlan`: explicit aliases
    /// plus those inferred from the summary's model ids).
    pub(crate) fn model_alias_resolver(&self) -> AliasResolver {
        let (aliases, grouping) = self.model_alias_settings();
        let ids = if grouping == "off" { Vec::new() } else { model_alias::summary_model_ids(&self.summary) };
        let mut ids = ids;
        if grouping != "off" {
            let mut set: std::collections::BTreeSet<String> = ids.drain(..).collect();
            model_alias::period_model_ids(self.current_period(), &mut set);
            ids = set.into_iter().collect();
        }
        AliasResolver::from_settings(&aliases, &grouping, &ids)
    }

    /// The current period with model aliases applied (`projectModelAliasStats`).
    pub(crate) fn aliased_period(&self) -> std::borrow::Cow<'_, Period> {
        let resolver = self.model_alias_resolver();
        let period = self.current_period();
        if !resolver.is_active() {
            return std::borrow::Cow::Borrowed(period);
        }
        let mut owned = period.clone();
        model_alias::project_period(&mut owned, &resolver);
        std::borrow::Cow::Owned(owned)
    }

    fn models_rank_by_cost(&self, rows: &[(String, Totals)]) -> bool {
        self.settings.model_ranking_metric == "cost"
            && rows.iter().any(|(k, t)| k != UNATTRIBUTED_KEY && t.cost_usd > 0.0)
    }

    /// `modelRowsForPeriod` ranked by the Model ranking setting
    /// (`rankRowsWithValues`).
    fn models_rows(&self) -> Vec<ModelRow> {
        let period = self.aliased_period();
        let period = period.as_ref();
        let mut rows: Vec<(String, Totals)> = period
            .models
            .iter()
            .filter(|(_, t)| t.tokens > 0 || t.cost_usd > 0.0 || t.unpriced > 0)
            .map(|(k, t)| (k.clone(), t.clone()))
            .collect();
        // `attributionRows`: the remainder of the period total.
        let tokens: u64 = rows.iter().map(|r| r.1.tokens).sum();
        let cost: f64 = rows.iter().map(|r| r.1.cost_usd.max(0.0)).sum();
        let unpriced: u64 = rows.iter().map(|r| r.1.unpriced).sum();
        let rest = Totals {
            tokens: period.totals.tokens.saturating_sub(tokens),
            cost_usd: (((period.totals.cost_usd - cost) * 1e6).round() / 1e6).max(0.0),
            unpriced: period.totals.unpriced.saturating_sub(unpriced),
            ..Default::default()
        };
        if rest.tokens > 0 || rest.cost_usd > 0.0 || rest.unpriced > 0 {
            rows.push((UNATTRIBUTED_KEY.into(), rest));
        }
        // `rankRowsWithValues(rows, settings.modelRankingMetric)`: cost only
        // when some attributed row has a known cost.
        let by_cost = self.models_rank_by_cost(&rows);
        rows.sort_by(|a, b| {
            let cost = if by_cost { b.1.cost_usd.total_cmp(&a.1.cost_usd) } else { std::cmp::Ordering::Equal };
            cost.then(b.1.tokens.cmp(&a.1.tokens)).then_with(|| locale_cmp(&a.0, &b.0))
        });

        let unknown_source = unknown_model_source(period);
        rows.into_iter()
            .map(|(key, totals)| {
                let (mark, fill) = if key == "unknown" {
                    match unknown_source {
                        Some(client) => (ModelMark::Icon("codex"), vendor_fill(client)),
                        None => (ModelMark::Dot, theme::muted()),
                    }
                } else {
                    match model_vendor_for(&key).and_then(vendor_mark) {
                        Some((icon, p)) => (ModelMark::Icon(icon), paint(p)),
                        None => (ModelMark::Icon("token-monitor"), paint(model_vendor::model_paint(&key))),
                    }
                };
                let name =
                    if key == UNATTRIBUTED_KEY { t("dashboard.tooltip.unclassified").to_string() } else { key.clone() };
                ModelRow { key, name, totals, mark, fill }
            })
            .collect()
    }

    pub(crate) fn render_models(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.models_rows();
        if rows.is_empty() {
            // Usage that no model accounts for falls back to the tool rows.
            if self.current_period().totals.tokens > 0 {
                return self.render_tools(cx);
            }
            return empty_message(t(match self.data {
                DataState::Loading => "home.usageCollecting",
                _ => "home.noModels",
            }));
        }
        // `barValue`: the ranking metric (cost in micro-dollars).
        let by_cost = self.settings.model_ranking_metric == "cost"
            && rows.iter().any(|r| r.key != UNATTRIBUTED_KEY && r.totals.cost_usd > 0.0);
        let bar_value = move |t: &Totals| if by_cost { (t.cost_usd.max(0.0) * 1e6) as u64 } else { t.tokens };
        let max = rows.iter().map(|r| bar_value(&r.totals)).max().unwrap_or(0);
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
                rows.into_iter()
                    .map(|row| {
                        let value = bar_value(&row.totals);
                        self.render_model_row(row, value, max, cx)
                    })
                    .collect::<Vec<_>>(),
            )
            .into_any_element()
    }

    /// `.row` (model variant) with its token accordion.
    fn render_model_row(&self, row: ModelRow, value: u64, max: u64, cx: &mut Context<Self>) -> AnyElement {
        let has_accordion = row.totals.tokens > 0;
        let expanded = has_accordion && self.models.expanded_model.as_deref() == Some(row.key.as_str());
        let toggle_key = row.key.clone();
        let mark = match row.mark {
            ModelMark::Icon(icon) if self.settings.show_tool_icons => {
                svg().path(brand_icon(icon)).size(px(12.)).flex_none().text_color(theme::text()).into_any_element()
            }
            ModelMark::Icon(_) | ModelMark::Dot => {
                div().size(px(8.)).flex_none().rounded_full().bg(row.fill).into_any_element()
            }
        };

        div()
            .id(SharedString::from(format!("model-row-{}", row.key)))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .when(has_accordion, |el| {
                el.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.models.expanded_model = if this.models.expanded_model.as_deref() == Some(toggle_key.as_str()) {
                        None
                    } else {
                        Some(toggle_key.clone())
                    };
                    cx.notify();
                }))
            })
            .child(
                // `.row-head`
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .text_size(theme::ts(12.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .text_color(theme::text())
                            .child(mark)
                            .child(div().min_w_0().truncate().child(row.name)),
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
                                    .child(format::number(row.totals.tokens)),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .text_color(theme::muted())
                                    .child(row_cost_label(row.totals.cost_usd, row.totals.unpriced)),
                            ),
                    ),
            )
            .child(bar(row_fraction(value, max), row.fill))
            .when(expanded, |el| el.child(model_token_accordion(&row.totals)))
            .into_any_element()
    }
}

/// `renderToolDetailAccordion` in tokens mode.
fn model_token_accordion(totals: &Totals) -> Div {
    let parts = TokenBreakdown::from_totals(totals);
    let (hit, miss) = parts.input_percentages();
    accordion()
        .child(accordion_row(
            t("dashboard.tooltip.inputCacheHit"),
            format::number(parts.cache_read),
            Some(format::detail_percent(hit)),
        ))
        .child(accordion_row(
            t("dashboard.tooltip.inputCacheMiss"),
            format::number(parts.cache_miss),
            Some(format::detail_percent(miss)),
        ))
        .child(accordion_row(t("dashboard.tooltip.output"), format::number(parts.output), None))
        .when(parts.unclassified > 0, |el| {
            el.child(accordion_row(t("dashboard.tooltip.unclassified"), format::number(parts.unclassified), None))
        })
}
