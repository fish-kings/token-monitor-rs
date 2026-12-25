//! The Dashboard's Subscriptions tab — port of upstream
//! `renderer/dashboard/subscriptionsView.js`
//! (`createDashboardSubscriptionsController`): sync / orphan banners, the
//! overview card (KPI strip, Add, the monthly spend chart with Monthly avg /
//! Billed and 6M / 12M / All, legend highlight), the month calendar with
//! upcoming renewals or a picked day's events, and the service catalogue
//! (filter, sort, masonry cards with paid-vs-usage bars). Records open the
//! shared editor (`subscriptionsDrawer.js` mounts the same editor), drawn as
//! a drawer over the Dashboard.
//!
//! Layout reads the available width (not a fixed window size): the top row
//! stacks under 900 px and the catalogue takes as many 320 px columns as fit.

use std::collections::{BTreeMap, HashSet};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::subscription::{self as model, ChargeKind, ServiceGroup, Status, Subscription};

use super::ui;
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::subscriptions::text as st;
use crate::subscriptions::ui::{self as sui, TileSize};
use crate::theme::{self, alpha, ts};
use crate::views::subscriptions as vs;

/// `viewState` of the controller.
#[derive(Debug, Clone)]
pub struct DashState {
    /// `6 | 12 | 0 (all)`
    pub chart_months: u32,
    pub cashflow: bool,
    pub highlight: Option<String>,
    pub calendar_month: String,
    pub calendar_day: String,
    pub filter: &'static str,
    pub sort: &'static str,
    pub ended_open: HashSet<String>,
    pub hover_bar: Option<usize>,
}

impl Default for DashState {
    fn default() -> Self {
        DashState {
            chart_months: 6,
            cashflow: false,
            highlight: None,
            calendar_month: String::new(),
            calendar_day: String::new(),
            filter: "all",
            sort: "cost",
            ended_open: HashSet::new(),
            hover_bar: None,
        }
    }
}

const FILTERS: [&str; 5] = ["all", "active", "topup", "unbound", "ended"];

/// `groupMatches`
fn group_matches(g: &ServiceGroup, filter: &str) -> bool {
    match filter {
        "all" => !g.ended,
        "ended" => g.ended || g.records.iter().any(|r| r.status == Status::Ended),
        "topup" => g.records.iter().any(|r| r.status == Status::TopUp),
        "unbound" => g.records.iter().any(|r| !r.subscription.is_bound() && !r.subscription.is_custom()),
        _ => g.records.iter().any(|r| matches!(r.status, Status::Active | Status::Cancelling)),
    }
}

/// `monthsSince`: how far "All" reaches back.
fn months_since(since: &str, today: &str) -> i64 {
    if since.len() < 7 {
        return 6;
    }
    let y = |s: &str| s[..4].parse::<i64>().unwrap_or(0);
    let m = |s: &str| s[5..7].parse::<i64>().unwrap_or(0);
    ((y(today) - y(since)) * 12 + m(today) - m(since) + 1).clamp(6, 120)
}

/// `formatMonthLabel`: the short month name.
fn month_label(ym: &str) -> String {
    let month: u32 = ym.get(5..7).and_then(|m| m.parse().ok()).unwrap_or(1);
    let lang = crate::i18n::resolved_language();
    if lang.starts_with("zh") || lang.starts_with("ja") {
        return format!("{month}月");
    }
    if lang.starts_with("ko") {
        return format!("{month}월");
    }
    const EN: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    EN[(month.clamp(1, 12) - 1) as usize].to_string()
}

/// `weekdayLabels(locale, 1)`: Monday first.
fn weekday_labels() -> [&'static str; 7] {
    let lang = crate::i18n::resolved_language();
    if lang.starts_with("zh") {
        ["一", "二", "三", "四", "五", "六", "日"]
    } else if lang.starts_with("ja") {
        ["月", "火", "水", "木", "金", "土", "日"]
    } else if lang.starts_with("ko") {
        ["월", "화", "수", "목", "금", "토", "일"]
    } else {
        ["M", "T", "W", "T", "F", "S", "S"]
    }
}

/// A nice upper bound and 4 ticks for money.
fn nice_max(value: f64) -> f64 {
    if value <= 0. {
        return 1.;
    }
    let raw = value / 4.;
    let mag = 10f64.powf(raw.log10().floor());
    let step = [1., 2., 2.5, 5., 10.].iter().map(|m| m * mag).find(|s| *s >= raw).unwrap_or(10. * mag);
    step * 4.
}

/// `.dash-subs-kpi`
fn kpi(label: String, value: AnyElement, sub: String, first: bool) -> AnyElement {
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .min_w_0()
        .flex_1()
        .when(!first, |el| el.px(px(16.)).border_l_1().border_color(theme::row_divider()))
        .child(div().text_size(ts(10.)).text_color(theme::muted()).whitespace_nowrap().child(label.to_uppercase()))
        .child(value)
        .when(!sub.is_empty(), |el| {
            el.child(div().truncate().text_size(ts(10.5)).text_color(theme::muted()).child(sub))
        })
        .into_any_element()
}

fn kpi_value(text: String, unit: Option<String>, good: bool) -> AnyElement {
    let lead = unit.is_some();
    div()
        .flex()
        .items_baseline()
        .min_w_0()
        .text_size(ts(if lead { 32. } else { 22. }))
        .when(lead, |el| el.font_family(theme::display_font()).line_height(relative(1.)))
        .font_weight(FontWeight::SEMIBOLD)
        .when(!lead, |el| el.line_height(relative(1.15)))
        .text_color(if good {
            theme::success()
        } else if lead {
            theme::number()
        } else {
            theme::text()
        })
        .child(div().truncate().child(text))
        .children(
            unit.map(|u| div().text_size(ts(12.)).font_weight(FontWeight::NORMAL).text_color(theme::muted()).child(u)),
        )
        .into_any_element()
}

/// `.dash-subs-add`
fn add_button(id: &'static str, label: SharedString, quiet: bool, icon: &'static str) -> ui::IconButton {
    div()
        .id(id)
        .test_support()
        .role(Role::Button)
        .flex_none()
        .h(px(28.))
        .px(px(12.))
        .flex()
        .items_center()
        .gap(px(6.))
        .rounded(px(8.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.18))
        .text_size(ts(11.))
        .text_color(if quiet { theme::muted() } else { theme::text() })
        .cursor_pointer()
        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
        .child(svg().path(crate::assets::ui_icon("actions", icon)).size(px(11.)).text_color(theme::text()))
        .child(label)
}

impl TokenMonitor {
    /// The tab (`controller.render`).
    pub(crate) fn render_dashboard_subscriptions_tab(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.sync_subscription_list();
        let today = model::today_string();
        let fx = self.subscriptions.fx();
        let list = self.subscriptions.list.clone();
        let accounts = self.subscription_accounts();
        let groups = model::group_subscriptions_by_service(&list, fx, &today);
        let upcoming = model::upcoming_charges(&list, &today, 30);
        let refs: Vec<&Subscription> = list.iter().collect();
        let since = model::first_paid_date(&refs, &today);
        let year = model::paid_between(&list, fx, &format!("{}-01-01", &today[..4]), &today, &today);
        let all = model::paid_between(&list, fx, if since.is_empty() { &today } else { &since }, &today, &today);
        let multi = self.multi_account_ids(&groups, &accounts);
        // Size-independent: the pane's width, not a fixed window size.
        let width = f32::from(window.viewport_size().width).min(1380.) - 44.;
        let mut column = div().flex().flex_col().gap(px(14.));

        if let Some(key) = self.subscriptions.error {
            column = column.child(ui::glass_card().text_size(ts(11.)).text_color(theme::red()).child(t(key)));
        }
        let orphans = self.subscriptions.snapshot.orphaned.len();
        if orphans > 0 {
            column = column.child(
                ui::glass_card()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(12.))
                    .text_size(ts(11.))
                    .child(
                        div()
                            .flex_1()
                            .child(t_with("settings.subscriptions.orphanNotice", &[("count", &orphans.to_string())])),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                add_button(
                                    "dash-subs-orphan-adopt",
                                    t("settings.subscriptions.orphanAdopt"),
                                    false,
                                    "plus",
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| this.decide_orphaned_subscriptions(true, cx),
                                )),
                            )
                            .child(
                                add_button(
                                    "dash-subs-orphan-discard",
                                    t("settings.subscriptions.orphanDiscard"),
                                    true,
                                    "trash",
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| this.decide_orphaned_subscriptions(false, cx),
                                )),
                            ),
                    ),
            );
        }

        // ---- overview: KPIs, add, chart
        let usage = self.subscription_usage();
        let monthly_usd: f64 = groups.iter().map(|g| g.monthly_usd).sum();
        let value_for = |scope: vs::Scope| {
            let o = vs::overview(&list, &today, scope, &usage, fx);
            o.roi
        };
        let month_roi = value_for(vs::Scope::Month);
        let year_roi = value_for(vs::Scope::Year);
        let money = |usd: f64| st::usd_text(fx, &st::display_currency(), usd, true);
        let mut kpis: Vec<AnyElement> = vec![
            kpi(
                t("subscriptions.hero.monthlySpend").to_string(),
                kpi_value(money(monthly_usd), Some(format!(" / {}", t("settings.subscriptions.unitMonth"))), false),
                t_with("subscriptions.hero.annualized", &[("total", &money(monthly_usd * 12.))]).to_string(),
                true,
            ),
            kpi(
                t("subscriptions.dashboard.yearToDate").to_string(),
                kpi_value(money(year.total_usd), None, false),
                t_with("subscriptions.dashboard.yearToDateSub", &[("year", &today[..4])]).to_string(),
                false,
            ),
        ];
        if since.len() >= 7 {
            kpis.push(kpi(
                t("subscriptions.dashboard.lifetime").to_string(),
                kpi_value(money(all.total_usd), None, false),
                t_with(
                    "subscriptions.hero.paidSince",
                    &[(
                        "date",
                        &sui::month_title(since[..4].parse().unwrap_or(2026), since[5..7].parse().unwrap_or(1)),
                    )],
                )
                .to_string(),
                false,
            ));
        }
        if let Some(roi) = year_roi.as_ref().or(month_roi.as_ref()) {
            kpis.push(kpi(
                t("subscriptions.hero.usageValue").to_string(),
                kpi_value(money(roi.usage_usd), None, false),
                if year_roi.is_some() {
                    t_with("subscriptions.dashboard.usageValueSub", &[("year", &today[..4])]).to_string()
                } else {
                    t("subscriptions.dashboard.usageValueMonthSub").to_string()
                },
                false,
            ));
            kpis.push(kpi(
                t("subscriptions.hero.valueMultiple").to_string(),
                kpi_value(format!("{:.1}×", roi.multiple), None, roi.multiple >= 1.),
                match (&year_roi, &month_roi) {
                    (Some(_), Some(m)) => t_with(
                        "subscriptions.dashboard.valueMultipleSub",
                        &[("multiple", &format!("{:.1}×", m.multiple))],
                    )
                    .to_string(),
                    _ => String::new(),
                },
                false,
            ));
        }
        // The monthly figure leads on its own line; the rest share the next.
        let mut kpi_iter = kpis.into_iter();
        let lead = kpi_iter.next();
        let strip = div().flex().flex_col().gap(px(14.)).flex_1().min_w_0().children(lead).child(
            div().flex().min_w_0().children(kpi_iter.enumerate().map(|(i, k)| {
                if i == 0 { div().flex_1().min_w_0().ml(px(-16.)).border_l_0().child(k).into_any_element() } else { k }
            })),
        );
        let add = self.subscriptions.frame.opener("dash:add", cx);
        let overview = ui::glass_card()
            .flex()
            .flex_col()
            .gap(px(18.))
            .min_w_0()
            .flex_1()
            .child(
                div().flex().items_start().justify_between().gap(px(16.)).child(strip).child(
                    add_button("dash-subs-add", t("settings.subscriptions.add"), false, "plus")
                        .track_focus(&add)
                        .child(crate::ui::focus_outline(&add, 7.))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(None, None, window, cx)
                        })),
                ),
            )
            .child(self.render_dash_subs_chart(&list, &groups, &today, &since, cx));
        let calendar = self.render_dash_subs_calendar(&list, &upcoming, &today, &accounts, &multi, cx);
        let stacked = width < 900.;
        column = column.child(
            div()
                .flex()
                .when(stacked, |el| el.flex_col())
                .gap(px(14.))
                .items_stretch()
                .child(overview)
                .child(div().when(!stacked, |el| el.w(px(340.)).flex_none()).flex().flex_col().child(calendar)),
        );

        // ---- catalogue
        let live = groups.iter().filter(|g| !g.ended).count();
        let mut catalog_head =
            div().flex().flex_wrap().items_center().justify_between().gap(px(10.)).pt(px(4.)).px(px(2.)).child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(10.))
                    .child(ui::section_title(t("subscriptions.view.services")))
                    .child(ui::surface_sub(t_with(
                        "subscriptions.view.servicesMeta",
                        &[("services", &live.to_string()), ("records", &list.len().to_string())],
                    ))),
            );
        if list.is_empty() {
            let callout = ui::glass_card()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(6.))
                .flex_1()
                .child(div().text_size(ts(12.)).font_weight(FontWeight::SEMIBOLD).child(t("subscriptions.empty.title")))
                .child(
                    div()
                        .text_size(ts(10.))
                        .text_color(theme::muted())
                        .text_center()
                        .child(t("subscriptions.empty.body")),
                )
                .child(
                    add_button("dash-subs-empty-add", t("settings.subscriptions.add"), false, "plus")
                        .track_focus(&add)
                        .child(crate::ui::focus_outline(&add, 7.))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(None, None, window, cx)
                        })),
                );
            column = column.child(
                div().flex().flex_col().gap(px(12.)).child(catalog_head).child(
                    div()
                        .flex()
                        .gap(px(14.))
                        .child(div().flex_1().child(vs::ghost_card(2)))
                        .child(callout)
                        .child(div().flex_1().child(vs::ghost_card(2))),
                ),
            );
            return column.into_any_element();
        }
        let dash = self.subscriptions.dash.clone();
        let counts: BTreeMap<&str, usize> =
            FILTERS.iter().map(|f| (*f, groups.iter().filter(|g| group_matches(g, f)).count())).collect();
        let filter = if dash.filter != "all" && counts.get(dash.filter).copied().unwrap_or(0) == 0 {
            "all"
        } else {
            dash.filter
        };
        let filter_seg = ui::seg(
            "dash-subs-filter",
            FILTERS
                .iter()
                .filter(|f| **f == "all" || counts[*f] > 0)
                .map(|f| {
                    let f = *f;
                    let label = if f == "all" {
                        t("subscriptions.dashboard.filterAll").to_string()
                    } else {
                        format!("{} {}", t(&format!("subscriptions.dashboard.filter.{f}")), counts[f])
                    };
                    ui::SegItem::new(SharedString::from(format!("dash-subs-filter-{f}")), label, f == filter).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.subscriptions.dash.filter = f;
                            cx.notify();
                        }),
                    )
                })
                .collect(),
            ui::SegSize::Sm,
        );
        let sort_seg = ui::seg(
            "dash-subs-sort",
            [
                ("cost", "subscriptions.dashboard.sortCost"),
                ("next", "subscriptions.dashboard.sortNext"),
                ("name", "subscriptions.dashboard.sortName"),
            ]
            .into_iter()
            .map(|(v, key)| {
                ui::SegItem::new(SharedString::from(format!("dash-subs-sort-{v}")), t(key), v == dash.sort).on_click(
                    cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.subscriptions.dash.sort = v;
                        cx.notify();
                    }),
                )
            })
            .collect(),
            ui::SegSize::Sm,
        );
        catalog_head = catalog_head.child(div().flex().flex_wrap().gap(px(8.)).child(filter_seg).child(sort_seg));
        let mut shown: Vec<&ServiceGroup> = groups.iter().filter(|g| group_matches(g, filter)).collect();
        match dash.sort {
            "name" => shown.sort_by_key(|g| st::service_label(g.records[0].subscription).to_lowercase()),
            "next" => {
                let next = |g: &ServiceGroup| {
                    g.records
                        .iter()
                        .map(|r| model::next_charge_date(r.subscription, &today))
                        .filter(|d| !d.is_empty())
                        .min()
                        .unwrap_or_else(|| "9999-12-31".into())
                };
                shown.sort_by_key(|g| next(g));
            }
            _ => {}
        }
        // `columns: 3 320px`: as many 320 px columns as fit, up to three.
        let cols = (((width + 14.) / (320. + 14.)).floor() as usize).clamp(1, 3);
        let mut columns: Vec<Vec<AnyElement>> = (0..cols).map(|_| Vec::new()).collect();
        let mut heights = vec![0usize; cols];
        for g in shown {
            let i = (0..cols).min_by_key(|i| heights[*i]).unwrap_or(0);
            heights[i] += 2 + g.records.len();
            let paid = all.by_group.get(&g.key).copied().unwrap_or(0.);
            columns[i].push(self.render_dash_service_card(g, &accounts, &today, paid, filter == "ended", cx));
        }
        column = column.child(div().flex().flex_col().gap(px(12.)).child(catalog_head).child(
            div().flex().items_start().gap(px(14.)).children(
                columns.into_iter().map(|c| div().flex_1().min_w_0().flex().flex_col().gap(px(14.)).children(c)),
            ),
        ));
        column.into_any_element()
    }

    /// `renderChart` + `drawChart`: stacked monthly bars with a money axis.
    fn render_dash_subs_chart(
        &mut self,
        list: &[Subscription],
        groups: &[ServiceGroup],
        today: &str,
        since: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fx = self.subscriptions.fx();
        let dash = self.subscriptions.dash.clone();
        let money = |usd: f64| st::usd_text(fx, &st::display_currency(), usd, true);
        let months = if list.is_empty() {
            12
        } else if dash.chart_months == 0 {
            months_since(since, today)
        } else {
            i64::from(dash.chart_months)
        };
        let history = model::monthly_spend_history(list, fx, months, today);
        let colors: BTreeMap<String, Rgba> =
            groups.iter().map(|g| (g.key.clone(), st::service_color(g.records[0].subscription))).collect();
        let ink = alpha(theme::overlay_rgb(), 0.55);
        let chart_key = |k: &str| if k.starts_with("custom:") { k.to_lowercase() } else { k.to_string() };
        // Bars: per month, (key, usd) segments.
        let bars: Vec<(String, Vec<(String, f64)>)> = history
            .iter()
            .map(|b| {
                let segs = if dash.cashflow {
                    if b.cashflow_usd > 0. { vec![("cashflow".to_string(), b.cashflow_usd)] } else { Vec::new() }
                } else {
                    let mut m: Vec<(String, f64)> = Vec::new();
                    for (k, usd) in &b.by_provider {
                        let key = chart_key(k);
                        match m.iter_mut().find(|(x, _)| *x == key) {
                            Some(slot) => slot.1 += usd,
                            None => m.push((key, *usd)),
                        }
                    }
                    m
                };
                (b.month.clone(), segs)
            })
            .collect();
        let max = bars.iter().map(|(_, s)| s.iter().map(|x| x.1).sum::<f64>()).fold(0., f64::max);
        let top = nice_max(max);
        let crosses = history.first().map(|b| &b.month[..4]) != history.last().map(|b| &b.month[..4]);
        let dense = history.len() > 12;
        let changes: BTreeMap<String, Vec<String>> = {
            let first = history.first().map(|b| b.month.clone()).unwrap_or_default();
            let mut marks: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for s in list {
                for (i, p) in model::subscription_periods(s).iter().enumerate() {
                    let m = p.start_date[..7].to_string();
                    if i == 0 || m < first {
                        continue;
                    }
                    let label = [st::service_label(s), p.plan_name.clone()]
                        .into_iter()
                        .filter(|x| !x.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ");
                    marks.entry(m).or_default().push(label);
                }
            }
            marks
        };
        let highlight = dash.highlight.clone();
        let hover = dash.hover_bar;
        let plot_h = 312. - 30. - 12.;
        let gap_frac = if dense {
            0.3
        } else if history.len() > 6 {
            0.45
        } else {
            0.55
        };
        let empty = list.is_empty();
        let ghost = [0.22, 0.34, 0.3, 0.44, 0.38, 0.52, 0.46, 0.58, 0.52, 0.62, 0.54, 0.44];
        let axis = div()
            .w(px(64.))
            .flex_none()
            .h(px(plot_h))
            .mt(px(12.))
            .flex()
            .flex_col()
            .justify_between()
            .items_end()
            .pr(px(8.))
            .text_size(ts(10.))
            .text_color(theme::muted())
            .when(!empty, |el| el.children((0..=4).rev().map(|i| div().child(money(top * i as f64 / 4.)))));
        let columns = bars.iter().enumerate().map(|(i, (month, segs))| {
            let total: f64 = segs.iter().map(|s| s.1).sum();
            let m: u32 = month[5..7].parse().unwrap_or(1);
            let label = if dense && !(m - 1).is_multiple_of(3) {
                String::new()
            } else if m == 1 && crosses {
                month[..4].to_string()
            } else {
                month_label(month)
            };
            let h = if empty { plot_h * ghost[i % ghost.len()] } else { (total / top) as f32 * plot_h };
            let mark = changes.contains_key(month);
            div()
                .id(("dash-subs-bar", i))
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .items_center()
                .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                    this.subscriptions.dash.hover_bar = if *on { Some(i) } else { None };
                    cx.notify();
                }))
                .child(
                    div().h(px(plot_h)).mt(px(12.)).w_full().flex().flex_col().justify_end().items_center().child(
                        div()
                            .w(relative(1. - gap_frac as f32))
                            .h(px(h.max(if total > 0. || empty { 1. } else { 0. })))
                            .rounded_t(px(3.))
                            .overflow_hidden()
                            .flex()
                            .flex_col_reverse()
                            .when(empty, |el| el.bg(alpha(theme::overlay_rgb(), 0.06)).rounded(px(3.)))
                            .when(!empty, |el| {
                                el.children(segs.iter().map(|(key, usd)| {
                                    let color =
                                        if key == "cashflow" { ink } else { colors.get(key).copied().unwrap_or(ink) };
                                    let dim = highlight.as_ref().is_some_and(|hk| hk != key);
                                    div()
                                        .w_full()
                                        .h(px(((*usd / total.max(1e-9)) as f32 * h).max(1.)))
                                        .bg(color)
                                        .when(dim, |el| el.opacity(0.25))
                                }))
                            }),
                    ),
                )
                .child(
                    div()
                        .h(px(30.))
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(2.))
                        .child(div().h(px(5.)).child(if mark && !empty {
                            div()
                                .size(px(4.5))
                                .mt(px(1.))
                                .rounded_full()
                                .bg(alpha(theme::line_rgb(), 0.62))
                                .into_any_element()
                        } else {
                            div().into_any_element()
                        }))
                        .child(div().text_size(ts(10.)).text_color(theme::muted()).whitespace_nowrap().child(label)),
                )
        });
        let tooltip = hover.filter(|_| !empty).and_then(|i| bars.get(i)).map(|(month, segs)| {
            let total: f64 = segs.iter().map(|s| s.1).sum();
            let label_of = |key: &str| {
                if key == "cashflow" {
                    t("subscriptions.chart.cashflow").to_string()
                } else {
                    groups
                        .iter()
                        .find(|g| g.key == key)
                        .map(|g| st::service_label(g.records[0].subscription))
                        .unwrap_or_else(|| key.to_string())
                }
            };
            let y: i32 = month[..4].parse().unwrap_or(2026);
            let m: u32 = month[5..7].parse().unwrap_or(1);
            div()
                .absolute()
                .top(px(4.))
                .right(px(4.))
                .p(px(8.))
                .rounded(px(8.))
                .bg(alpha(theme::glass_rgb(), 0.96))
                .border_1()
                .border_color(theme::line())
                .flex()
                .flex_col()
                .gap(px(3.))
                .text_size(ts(10.5))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(format!(
                    "{} · {}",
                    sui::month_title(y, m),
                    money(total)
                )))
                .children(segs.iter().rev().filter(|s| s.1 > 0.).map(|(key, usd)| {
                    let color = if key == "cashflow" { ink } else { colors.get(key).copied().unwrap_or(ink) };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .child(div().size(px(7.)).rounded_full().bg(color))
                        .child(div().flex_1().child(label_of(key)))
                        .child(money(*usd))
                }))
                .children(changes.get(month).into_iter().flatten().map(|plan| {
                    div().text_color(theme::muted()).child(t_with("subscriptions.chart.planChange", &[("plan", plan)]))
                }))
        });
        let plot = div()
            .relative()
            .h(px(312.))
            .flex()
            .child(axis)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .gap(px(0.))
                    // Grid lines.
                    .child(
                        div()
                            .absolute()
                            .left_0()
                            .right_0()
                            .top(px(12.))
                            .h(px(plot_h))
                            .flex()
                            .flex_col()
                            .justify_between()
                            .children((0..=4).map(|i| {
                                div().h(px(1.)).w_full().bg(alpha(theme::line_rgb(), if i == 4 { 0.16 } else { 0.06 }))
                            })),
                    )
                    .children(columns),
            )
            .children(tooltip);
        let mut head =
            div().flex().items_center().justify_between().gap(px(12.)).child(
                div().text_size(ts(11.)).text_color(theme::readable_muted()).child(t("subscriptions.chart.title")),
            );
        if !empty {
            let mode = ui::seg(
                "dash-subs-chart-mode",
                vec![
                    ui::SegItem::new("dash-subs-mode-amortized", t("subscriptions.chart.amortized"), !dash.cashflow)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.subscriptions.dash.cashflow = false;
                            cx.notify();
                        })),
                    ui::SegItem::new("dash-subs-mode-cashflow", t("subscriptions.chart.cashflow"), dash.cashflow)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.subscriptions.dash.cashflow = true;
                            cx.notify();
                        })),
                ],
                ui::SegSize::Md,
            );
            let range = ui::seg(
                "dash-subs-chart-range",
                [6u32, 12, 0]
                    .into_iter()
                    .map(|m| {
                        let label = if m == 0 {
                            t("subscriptions.chart.all").to_string()
                        } else {
                            t_with("subscriptions.chart.months", &[("count", &m.to_string())]).to_string()
                        };
                        ui::SegItem::new(
                            SharedString::from(format!("dash-subs-range-{m}")),
                            label,
                            dash.chart_months == m,
                        )
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.subscriptions.dash.chart_months = m;
                            cx.notify();
                        }))
                    })
                    .collect(),
                ui::SegSize::Md,
            );
            head = head.child(div().flex().flex_wrap().justify_end().gap(px(8.)).child(mode).child(range));
        }
        // Legend: every service with a bar in the range.
        let stacked: HashSet<String> = if dash.cashflow {
            HashSet::new()
        } else {
            history
                .iter()
                .flat_map(|b| b.by_provider.iter().filter(|(_, u)| **u > 0.).map(|(k, _)| chart_key(k)))
                .collect()
        };
        let legend = div()
            .flex()
            .flex_wrap()
            .gap_x(px(8.))
            .gap_y(px(3.))
            .min_h(px(20.))
            .text_size(ts(10.5))
            .text_color(theme::readable_muted())
            .children(groups.iter().filter(|g| stacked.contains(&g.key)).map(|g| {
                let key = g.key.clone();
                let on = dash.highlight.as_deref() == Some(g.key.as_str());
                let icons = self.settings.show_tool_icons;
                div()
                    .id(SharedString::from(format!("dash-subs-legend-{}", g.key)))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .px(px(6.))
                    .py(px(3.))
                    .rounded(px(6.))
                    .when(on, |el| el.bg(alpha(theme::overlay_rgb(), 0.1)))
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.05)))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        let d = &mut this.subscriptions.dash;
                        d.highlight =
                            if d.highlight.as_deref() == Some(key.as_str()) { None } else { Some(key.clone()) };
                        cx.notify();
                    }))
                    .child(sui::brand_tile(g.records[0].subscription, TileSize::Xs, icons))
                    .child(st::service_label(g.records[0].subscription))
            }));
        div().flex().flex_col().gap(px(12.)).child(head).child(plot).child(legend).into_any_element()
    }

    /// `renderCalendarCard`: a month of charges beside the next ones.
    fn render_dash_subs_calendar(
        &mut self,
        list: &[Subscription],
        upcoming: &[model::UpcomingCharge],
        today: &str,
        accounts: &[serde_json::Value],
        multi: &HashSet<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let fx = self.subscriptions.fx();
        let dash = self.subscriptions.dash.clone();
        let month = if dash.calendar_month.is_empty() { today[..7].to_string() } else { dash.calendar_month.clone() };
        let year: i32 = month[..4].parse().unwrap_or(2026);
        let mon: u32 = month[5..7].parse().unwrap_or(1);
        let last = model::days_in_month(year, mon);
        let from = format!("{month}-01");
        let to = format!("{month}-{last:02}");
        let events = model::charges_between(list, &from, &to, today);
        let mut by_day: BTreeMap<String, Vec<&model::ChargeEvent>> = BTreeMap::new();
        for e in &events {
            by_day.entry(e.date.clone()).or_default().push(e);
        }
        let step = |delta: i64| {
            move |this: &mut TokenMonitor, _: &ClickEvent, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                let base = if this.subscriptions.dash.calendar_month.is_empty() {
                    model::today_string()[..7].to_string()
                } else {
                    this.subscriptions.dash.calendar_month.clone()
                };
                let shifted = model::add_months_str(&format!("{base}-01"), delta);
                this.subscriptions.dash.calendar_month = shifted[..7].to_string();
                this.subscriptions.dash.calendar_day.clear();
                cx.notify();
            }
        };
        let nav_button = |id: &'static str, icon_rot: bool| {
            div()
                .id(id)
                .test_support()
                .size(px(22.))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(6.))
                .cursor_pointer()
                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                .child(
                    svg()
                        .path(crate::assets::ui_icon("actions", "chevron-down"))
                        .size(px(10.))
                        .text_color(theme::muted())
                        .with_transformation(Transformation::rotate(gpui_kit::radians(if icon_rot {
                            -std::f32::consts::FRAC_PI_2
                        } else {
                            std::f32::consts::FRAC_PI_2
                        }))),
                )
        };
        let first = chrono::NaiveDate::from_ymd_opt(year, mon, 1).unwrap_or_default();
        let lead = chrono::Datelike::weekday(&first).num_days_from_monday() as usize;
        let cells = (lead + last as usize).div_ceil(7) * 7;
        let mut grid = div().flex().flex_col().gap(px(3.)).child(
            div().flex().gap(px(3.)).children(weekday_labels().into_iter().map(|w| {
                div().flex_1().pb(px(2.)).text_size(ts(9.)).text_color(theme::muted()).text_center().child(w)
            })),
        );
        let selected = dash.calendar_day.clone();
        for week in 0..cells / 7 {
            let mut row = div().flex().gap(px(3.));
            for col in 0..7 {
                let index = week * 7 + col;
                let day = index as i64 - lead as i64 + 1;
                if day < 1 || day > i64::from(last) {
                    row = row.child(div().flex_1().min_h(px(40.)));
                    continue;
                }
                let date = format!("{month}-{day:02}");
                let marks = by_day.get(&date);
                let has = marks.is_some_and(|m| !m.is_empty());
                let is_today = date == today;
                let picked = date == selected;
                let d = date.clone();
                row = row.child(
                    div()
                        .id(SharedString::from(format!("dash-subs-cal-{date}")))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .min_h(px(40.))
                        .flex()
                        .flex_col()
                        .justify_between()
                        .gap(px(3.))
                        .px(px(5.))
                        .py(px(4.))
                        .rounded(px(6.))
                        .bg(alpha(theme::overlay_rgb(), if picked { 0.08 } else { 0.025 }))
                        .when(date.as_str() < today, |el| el.opacity(0.45))
                        .when(is_today, |el| el.border_1().border_color(alpha(theme::line_rgb(), 0.5)))
                        .when(has, |el| {
                            el.cursor_pointer().hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07))).on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    let dd = &mut this.subscriptions.dash.calendar_day;
                                    *dd = if *dd == d { String::new() } else { d.clone() };
                                    cx.notify();
                                }),
                            )
                        })
                        .child(
                            div()
                                .text_size(ts(9.))
                                .text_color(if is_today { theme::text() } else { theme::readable_muted() })
                                .when(is_today, |el| el.font_weight(FontWeight::BOLD))
                                .child(day.to_string()),
                        )
                        .children(marks.filter(|m| !m.is_empty()).map(|m| {
                            sui::tile_stack(
                                m.iter().map(|e| sui::brand_tile(e.subscription, TileSize::Px(16), icons)).collect(),
                                3,
                            )
                        })),
                );
            }
            grid = grid.child(row);
        }
        let month_total: f64 = events
            .iter()
            .filter(|e| e.kind != ChargeKind::Ends)
            .map(|e| model::amount_usd(e.amount_minor, &e.currency, fx))
            .sum();
        let money = |usd: f64| st::usd_text(fx, &st::display_currency(), usd, true);
        let (list_title, list_meta, rows): (String, String, Vec<AnyElement>) =
            match by_day.get(&selected).filter(|_| !selected.is_empty()) {
                Some(day_events) => (
                    st::day_text(&selected),
                    String::new(),
                    day_events
                        .iter()
                        .map(|e| {
                            let s = e.subscription;
                            let kind = match e.kind {
                                ChargeKind::TopUp => t("settings.subscriptions.kindTopUp"),
                                ChargeKind::Ends => t("subscriptions.upcoming.ends"),
                                _ if e.projected => t("subscriptions.dashboard.projected"),
                                _ => t("subscriptions.dashboard.charged"),
                            }
                            .to_string();
                            let (title, sub) = self.dash_charge_labels(s, kind, accounts, multi);
                            let plan =
                                if e.kind == ChargeKind::TopUp { s.plan_name.clone() } else { e.plan_name.clone() };
                            let tags = if !plan.is_empty() && plan != title {
                                vec![sui::plan_tag(plan, false)]
                            } else {
                                Vec::new()
                            };
                            let value = if e.kind == ChargeKind::Ends {
                                "—".to_string()
                            } else {
                                st::price_minor_text(&e.currency, e.amount_minor)
                            };
                            let id = s.id.clone();
                            let key = format!("dash:{}@{}", s.id, e.date);
                            let (focus, place) = self.subscriptions.frame.opener_row(key, cx);
                            div()
                                .id(SharedString::from(format!("dash-subs-day-{}-{}", s.id, e.date)))
                                .group(crate::views::subscriptions::ROW)
                                .role(Role::Button)
                                .relative()
                                .track_focus(&focus)
                                .child(place)
                                .flex()
                                .items_center()
                                .gap(px(9.))
                                .py(px(7.))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.open_subscription_sheet(Some(id.clone()), None, window, cx)
                                }))
                                .child(sui::brand_tile(s, TileSize::Sm, icons))
                                .child(vs::row_text(title, sub, tags, false, 11., false))
                                .child(vs::reading(value, String::new(), false, 12., false))
                                .into_any_element()
                        })
                        .collect(),
                ),
                None => (
                    t("subscriptions.upcoming.title").to_string(),
                    t_with("subscriptions.dashboard.monthTotal", &[("total", &money(month_total))]).to_string(),
                    if upcoming.is_empty() {
                        vec![
                            div()
                                .text_size(ts(11.))
                                .text_color(theme::readable_muted())
                                .child(t("subscriptions.upcoming.empty"))
                                .into_any_element(),
                        ]
                    } else {
                        upcoming.iter().map(|item| self.upcoming_row(item, accounts, multi, true, cx)).collect()
                    },
                ),
            };
        ui::glass_card()
            .flex()
            .flex_col()
            .gap(px(12.))
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div().text_size(ts(13.)).font_weight(FontWeight::SEMIBOLD).child(sui::month_title(year, mon)),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(2.))
                            .child(nav_button("dash-subs-cal-prev", false).on_click(cx.listener(step(-1))))
                            .child(nav_button("dash-subs-cal-next", true).on_click(cx.listener(step(1)))),
                    ),
            )
            .child(grid)
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.))
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(theme::row_divider())
                    .child(div().text_size(ts(10.)).font_weight(FontWeight::SEMIBOLD).child(list_title))
                    .child(div().text_size(ts(9.)).text_color(theme::muted()).child(list_meta)),
            )
            .child(
                div().flex().flex_col().children(
                    rows.into_iter().enumerate().map(|(i, r)| {
                        div().when(i > 0, |el| el.border_t_1().border_color(theme::row_divider())).child(r)
                    }),
                ),
            )
            .into_any_element()
    }

    /// `chargeRowLabels`
    fn dash_charge_labels(
        &self,
        s: &Subscription,
        base: String,
        accounts: &[serde_json::Value],
        multi: &HashSet<String>,
    ) -> (String, String) {
        let service = st::service_label(s);
        let bound = s.is_bound();
        let named_unbound = !bound && !s.custom_account_name.is_empty() && !s.is_custom();
        if !named_unbound && !multi.contains(&s.id) {
            return (service, base);
        }
        let account = if bound { model::match_provider_account(s, accounts) } else { None };
        let mut label = self.subscription_account_label(s, account);
        if label.is_empty() {
            label = s.note.trim().to_string();
        }
        if label.is_empty() || label == service {
            return (service, base);
        }
        let sub = [service, base].into_iter().filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ");
        (label, sub)
    }

    /// `renderServiceCard`
    fn render_dash_service_card(
        &self,
        g: &ServiceGroup,
        accounts: &[serde_json::Value],
        today: &str,
        paid: f64,
        ended_filter: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fx = self.subscriptions.fx();
        let icons = self.settings.show_tool_icons;
        let money = |usd: f64| st::usd_text(fx, &st::display_currency(), usd, true);
        let lead = g.records[0].subscription;
        let count = self.account_count(g, accounts);
        let mut facts = Vec::new();
        if count > 1 {
            facts.push(t_with("subscriptions.group.accounts", &[("count", &count.to_string())]).to_string());
        }
        if g.records.len() > count {
            facts.push(
                t_with("subscriptions.dashboard.records", &[("count", &g.records.len().to_string())]).to_string(),
            );
        }
        if paid > 0. {
            facts.push(t_with("subscriptions.group.paidTotal", &[("total", &money(paid))]).to_string());
        }
        let usage = self.subscription_usage();
        let provider_usage = if g.ended {
            None
        } else {
            let history = model::UsageHistory {
                month_client_costs: &usage.month_client_costs,
                monthly: &usage.monthly,
                daily: &usage.daily,
            };
            model::provider_usage_usd(&g.provider, &format!("{}-01", &today[..7]), today, &history, &|c| {
                tm_core::limits::catalog::provider_for_client(c).unwrap_or("").to_string()
            })
        };
        let mut card = sui::card()
            .id(SharedString::from(format!("dash-subs-service-{}", g.key)))
            .test_support()
            .overflow_hidden()
            .pb(px(4.))
            .when(g.ended, |el| el.opacity(0.7))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .child(sui::brand_tile(lead, TileSize::Lg, icons))
                    .child(vs::row_text(st::service_label(lead), facts.join(" · "), Vec::new(), false, 12., true))
                    .when(g.monthly_usd > 0., |el| {
                        el.child(vs::reading(
                            money(g.monthly_usd),
                            format!("/ {}", t("settings.subscriptions.unitMonth")),
                            false,
                            13.,
                            false,
                        ))
                    }),
            );
        if let Some(usage) = provider_usage.filter(|_| g.monthly_usd > 0.)
            && let Some(multiple) = model::value_multiple(g.monthly_usd, usage)
        {
            let fill = (g.monthly_usd / usage.max(g.monthly_usd) * 100.).clamp(3., 100.) as f32 / 100.;
            card = card.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(12.))
                    .pb(px(6.))
                    .child(
                        div()
                            .h(px(4.))
                            .w_full()
                            .rounded_full()
                            .bg(alpha(theme::overlay_rgb(), 0.06))
                            .child(div().h_full().w(relative(fill)).rounded_full().bg(st::service_color(lead))),
                    )
                    .child(
                        div()
                            .flex()
                            .justify_between()
                            .text_size(ts(10.5))
                            .text_color(theme::muted())
                            .child(t_with(
                                "subscriptions.dashboard.paidVsUsage",
                                &[("paid", &money(g.monthly_usd)), ("usage", &money(usage))],
                            ))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if multiple >= 1. { theme::success() } else { theme::text() })
                                    .child(format!("{multiple:.1}×")),
                            ),
                    ),
            );
        }
        let ended: Vec<&model::GroupRecord> =
            if g.ended { Vec::new() } else { g.records.iter().filter(|r| r.status == Status::Ended).collect() };
        for r in g.records.iter().filter(|r| !ended.iter().any(|e| e.subscription.id == r.subscription.id)) {
            card = card.child(self.account_row(r, accounts, today, true, cx));
        }
        if !ended.is_empty() {
            let open = ended_filter || self.subscriptions.dash.ended_open.contains(&g.key);
            let key = g.key.clone();
            card = card.child(vs::fold_toggle(
                SharedString::from(format!("dash-subs-fold-{}", g.key)),
                t_with("subscriptions.view.endedServices", &[("count", &ended.len().to_string())]).to_string(),
                None,
                open,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let set = &mut this.subscriptions.dash.ended_open;
                    if !set.remove(&key) {
                        set.insert(key.clone());
                    }
                    cx.notify();
                }),
            ));
            if open {
                for r in ended {
                    card = card.child(self.account_row(r, accounts, today, true, cx));
                }
            }
        }
        card.into_any_element()
    }
}
