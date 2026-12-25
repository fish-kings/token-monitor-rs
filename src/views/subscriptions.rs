//! The Subscriptions view and Home's Subscriptions module — port of
//! upstream `renderer/subscriptions/widgetView.js` + `widgetModel.js`
//! (hero in the total panel, MONTH / YEAR / TOTAL scope tabs in the title
//! bar, upcoming renewals with the 30-day runway, services as cards with an
//! account row per record, ended services folded, 12-month spend bars).

use std::collections::{BTreeMap, HashSet};

use gpui_kit::prelude::*;
use gpui_kit::*;
use serde_json::Value;
use tm_core::subscription::{self as model, ServiceGroup, Status, Subscription};

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::subscriptions::text as st;
use crate::subscriptions::ui::{self as sui, Ring, RunwayItem, TileSize};
use crate::theme::{self, alpha, ts};

/// `subscriptionScope`: what the hero answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Month,
    Year,
    All,
}

impl Scope {
    pub const ALL: [Scope; 3] = [Scope::Month, Scope::Year, Scope::All];
    pub fn id(self) -> &'static str {
        match self {
            Scope::Month => "month",
            Scope::Year => "year",
            Scope::All => "all",
        }
    }
    /// The tab's text (literal in upstream `index.html`).
    fn tab_label(self) -> &'static str {
        match self {
            Scope::Month => "MONTH",
            Scope::Year => "YEAR",
            Scope::All => "TOTAL",
        }
    }
}

/// Per-viewer state of the page (`endedOpen`, `showEnded`, scope).
#[derive(Default)]
pub struct ViewState {
    pub scope: Scope,
    pub ended_open: HashSet<String>,
    pub show_ended: bool,
    /// `state.subscriptionSettingsShowEnded`
    pub settings_show_ended: bool,
    pub scroll: ScrollHandle,
}

/// `widgetModel.overview`
pub struct Overview<'a> {
    pub groups: Vec<ServiceGroup<'a>>,
    pub since: String,
    pub paid: model::Paid,
    pub all: model::Paid,
    pub monthly_usd: f64,
    pub total_usd: f64,
    pub paying: Vec<(String, f64, &'a Subscription)>,
    pub live: usize,
    pub ledgers: usize,
    pub roi: Option<model::SubscriptionValue>,
}

/// The usage side of the value multiple (`{ monthClientCosts, monthly, daily }`).
pub struct Usage {
    pub month_client_costs: BTreeMap<String, f64>,
    pub monthly: Vec<(String, BTreeMap<String, f64>)>,
    pub daily: Vec<(String, BTreeMap<String, f64>)>,
}

fn provider_of(client: &str) -> String {
    tm_core::limits::catalog::provider_for_client(client).unwrap_or("").to_string()
}

/// `widgetModel.monthUsage`
pub fn month_usage(provider: &str, costs: &BTreeMap<String, f64>) -> Option<f64> {
    let id = provider.trim().to_lowercase();
    if id.is_empty() || model::is_custom_provider(&id) {
        return None;
    }
    let total: f64 = costs.iter().filter(|(c, _)| provider_of(c) == id).map(|(_, v)| *v).sum();
    (total > 0.).then_some(total)
}

/// `widgetModel.overview(list, today, scope, usage)`
pub fn overview<'a>(list: &'a [Subscription], today: &str, scope: Scope, usage: &Usage, fx: model::Fx) -> Overview<'a> {
    let groups = model::group_subscriptions_by_service(list, fx, today);
    let refs: Vec<&Subscription> = list.iter().collect();
    let since = model::first_paid_date(&refs, today);
    let all = model::paid_between(list, fx, if since.is_empty() { today } else { &since }, today, today);
    let paid = if scope == Scope::Year {
        model::paid_between(list, fx, &format!("{}-01-01", &today[..4.min(today.len())]), today, today)
    } else {
        all.clone()
    };
    let monthly_usd: f64 = groups.iter().map(|g| g.monthly_usd).sum();
    let total_usd = if scope == Scope::Month { monthly_usd } else { paid.total_usd };
    let group_usd = |g: &ServiceGroup| {
        if scope == Scope::Month { g.monthly_usd } else { paid.by_group.get(&g.key).copied().unwrap_or(0.) }
    };
    let mut paying: Vec<(String, f64, &Subscription)> = groups
        .iter()
        .filter(|g| group_usd(g) > 0.)
        .map(|g| (g.key.clone(), group_usd(g), g.records[0].subscription))
        .collect();
    paying.sort_by(|a, b| b.1.total_cmp(&a.1));
    let statuses: Vec<Status> = groups.iter().flat_map(|g| g.records.iter().map(|r| r.status)).collect();
    let live = statuses.iter().filter(|s| matches!(s, Status::Active | Status::Cancelling)).count();
    let ledgers = statuses.iter().filter(|s| **s == Status::TopUp).count();
    // A year's or lifetime's payments are never compared to one month of usage.
    let roi = if scope != Scope::Month && usage.monthly.is_empty() {
        None
    } else {
        let history = model::UsageHistory {
            month_client_costs: &usage.month_client_costs,
            monthly: &usage.monthly,
            daily: &usage.daily,
        };
        model::subscription_value(list, scope.id(), today, fx, &|provider, from| {
            model::provider_usage_usd(provider, from, today, &history, &provider_of)
        })
    };
    Overview { groups, since, paid, all, monthly_usd, total_usd, paying, live, ledgers, roi }
}

/// The page's record line pieces.
pub(crate) struct Detail {
    pub text: String,
    pub urgent: bool,
}

/// `subscriptionRecordDetail`
pub(crate) fn record_detail(s: &Subscription, status: Status, today: &str) -> Detail {
    let mut parts = Vec::new();
    match status {
        Status::TopUp => {
            parts.push(
                t_with(
                    "settings.subscriptions.topUpMonthMeta",
                    &[("total", &st::price_minor_text(&s.currency, model::top_up_month_minor(s, today)))],
                )
                .to_string(),
            );
            if let Some(last) = model::last_top_up(s) {
                parts.push(
                    t_with(
                        "settings.subscriptions.topUpLastMeta",
                        &[("date", &st::short_date_text(&last.date, today))],
                    )
                    .to_string(),
                );
            }
            Detail { text: parts.join(" · "), urgent: false }
        }
        Status::Ended => {
            let stop = model::coverage_stop_date(s);
            if !stop.is_empty() {
                parts.push(
                    t_with("subscriptions.record.endedOn", &[("date", &st::short_date_text(&stop, today))]).to_string(),
                );
            }
            Detail { text: parts.join(" · "), urgent: false }
        }
        Status::Scheduled => Detail {
            text: t_with(
                "subscriptions.record.startsOn",
                &[("date", &st::short_date_text(&model::scheduled_start_date(s, today), today))],
            )
            .to_string(),
            urgent: false,
        },
        _ => {
            let end = model::coverage_end_date(s, today);
            let days = model::days_until_renewal(s, today);
            if !end.is_empty() {
                let key = if status == Status::Cancelling {
                    "settings.subscriptions.endsOn"
                } else {
                    "settings.subscriptions.renewsOn"
                };
                parts.push(t_with(key, &[("date", &st::short_date_text(&end, today))]).to_string());
            }
            Detail { text: parts.join(" · "), urgent: days.is_some_and(|d| d <= 3) }
        }
    }
}

/// `subscriptionRecordReading`: price in its own currency, and per what.
pub(crate) fn record_reading(s: &Subscription, status: Status, today: &str) -> (String, String) {
    if status == Status::TopUp {
        return (
            st::price_minor_text(&s.currency, model::top_up_total_minor(s)),
            t("subscriptions.record.topUpTotal").to_string(),
        );
    }
    let p = model::current_period(s, today);
    let (cur, amount, interval, count) = p
        .map_or((s.currency.as_str(), s.amount_minor, s.interval, s.interval_count), |p| {
            (p.currency.as_str(), p.amount(), p.interval, p.interval_count)
        });
    (st::price_minor_text(cur, amount), format!("/ {}", st::cadence_text(interval, count)))
}

/// The balance a top-up ledger reads (`subscriptionBalanceReading`).
pub(crate) struct Balance {
    pub text: String,
    pub fraction: Option<f32>,
    pub days: Option<i64>,
    /// `exhaustDate` when the balance is burning.
    pub exhaust_date: String,
}

pub(crate) fn balance_reading(
    s: &Subscription,
    account: Option<&Value>,
    today: &str,
    fx: model::Fx,
) -> Option<Balance> {
    let account = account?;
    let win = account
        .get("windows")?
        .as_array()?
        .iter()
        .find(|w| w.get("metric").and_then(Value::as_str) == Some("credits"))?;
    let balance = win
        .get("remaining")
        .or_else(|| win.get("amount"))
        .or_else(|| account.get("balance").and_then(|b| b.get("amount")))
        .and_then(Value::as_f64)?;
    let currency = win
        .get("currency")
        .and_then(Value::as_str)
        .or_else(|| account.get("balance").and_then(|b| b.get("currency")).and_then(Value::as_str))
        .unwrap_or(&s.currency)
        .to_string();
    let poured = model::top_up_credit_total_in_currency(s, &currency, fx);
    let projection = model::top_up_projection(s, Some(balance), today, &currency, fx);
    let money = model::is_money_currency(&currency, fx);
    Some(Balance {
        text: if money {
            st::units_text(&currency, balance)
        } else {
            format!("{} {currency}", st::group_thousands(&format!("{balance:.0}")))
        },
        fraction: (poured > 0. && money).then(|| (balance / poured).clamp(0., 1.) as f32),
        days: projection.as_ref().and_then(|p| p.days_remaining),
        exhaust_date: projection.filter(|p| p.daily_burn > 0.).map(|p| p.exhaust_date).unwrap_or_default(),
    })
}

/// `subscriptionCycleRing`
pub(crate) fn cycle_ring(
    s: &Subscription,
    status: Status,
    today: &str,
    balance: Option<&Balance>,
) -> Option<AnyElement> {
    let color = Some(st::service_color(s));
    let size = 22.;
    match status {
        Status::TopUp => Some(match balance.and_then(|b| b.fraction) {
            Some(f) => sui::cycle_ring(
                Ring {
                    fraction: f,
                    label: format!("{}%", (f * 100.).round()),
                    urgent: f < 0.2,
                    color,
                    ..Ring::default()
                },
                size,
            ),
            None => sui::cycle_ring(Ring { label: "—".into(), quiet: true, color, ..Ring::default() }, size),
        }),
        Status::Ended => Some(sui::cycle_ring(Ring { ended: true, color, ..Ring::default() }, size)),
        Status::Scheduled => {
            let start = model::scheduled_start_date(s, today);
            Some(sui::cycle_ring(
                Ring {
                    scheduled: true,
                    label: model::days_between(today, &start).unwrap_or(0).to_string(),
                    color,
                    ..Ring::default()
                },
                size,
            ))
        }
        _ => {
            let progress = model::current_cycle_progress(s, today)?;
            let days = model::days_until_renewal(s, today)?;
            Some(sui::cycle_ring(
                Ring {
                    fraction: progress.elapsed_days as f32 / progress.total_days as f32,
                    label: days.to_string(),
                    urgent: days <= 3,
                    color,
                    ..Ring::default()
                },
                size,
            ))
        }
    }
}

/// `button.subs-row`: hovering a row that opens underlines its name.
pub(crate) const ROW: &str = "subs-row";

/// `.subs-row-main`
pub(crate) fn row_text(name: String, sub: String, tags: Vec<Div>, urgent: bool, name_size: f32, bold: bool) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .flex_1()
        .gap(px(2.))
        .child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .text_size(ts(name_size))
                .text_color(theme::text())
                .when(bold, |el| el.font_weight(FontWeight::SEMIBOLD))
                .child(
                    div()
                        .id("subs-row-name")
                        .min_w_0()
                        .truncate()
                        .child(name)
                        .group_hover(ROW, |s| s.underline().text_decoration_color(alpha(theme::overlay_rgb(), 0.3))),
                )
                .children(tags),
        )
        .when(!sub.is_empty(), |el| {
            el.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ts(9.))
                    .text_color(if urgent { theme::yellow() } else { theme::muted() })
                    .child(sub),
            )
        })
}

/// `.subs-row-reading`
pub(crate) fn reading(value: String, aux: String, urgent: bool, value_size: f32, inline: bool) -> Div {
    div()
        .flex_none()
        .flex()
        .when(inline, |el| el.items_baseline().gap(px(3.)))
        .when(!inline, |el| el.flex_col().items_end().gap(px(2.)))
        .child(
            div()
                .text_size(ts(value_size))
                .font_weight(if inline { FontWeight::MEDIUM } else { FontWeight::SEMIBOLD })
                .text_color(theme::text())
                .whitespace_nowrap()
                .child(value),
        )
        .when(!aux.is_empty(), |el| {
            el.child(
                div()
                    .text_size(ts(9.))
                    .text_color(if urgent { theme::yellow() } else { theme::muted() })
                    .whitespace_nowrap()
                    .child(aux),
            )
        })
}

impl TokenMonitor {
    pub(crate) fn subscription_usage(&self) -> Usage {
        let month = if self.sync.active() {
            self.synced_period(tm_core::PeriodKind::Month).unwrap_or(self.summary.period(tm_core::PeriodKind::Month))
        } else {
            self.summary.period(tm_core::PeriodKind::Month)
        };
        let month_client_costs = month.clients.iter().map(|(k, v)| (k.clone(), v.cost_usd)).collect();
        let per = |m: &tm_core::history::BucketMap| m.iter().map(|(k, b)| (k.clone(), b.cost)).collect();
        let (monthly, daily) = match &self.trends.history {
            Some(h) => (
                h.monthly.iter().map(|m| (m.month.clone(), per(&m.per_client))).collect(),
                h.daily.iter().map(|d| (d.date.clone(), per(&d.per_client))).collect(),
            ),
            None => (Vec::new(), Vec::new()),
        };
        Usage { month_client_costs, monthly, daily }
    }

    pub(crate) fn subs_total_text(&self, usd: f64) -> String {
        st::usd_text(self.subscriptions.fx(), &st::display_currency(), usd, true)
    }

    /// The title bar's MONTH / YEAR / TOTAL tabs on this view
    /// (`syncSubscriptionScopeTabs`).
    pub(crate) fn render_subscription_scope_tabs(&mut self, width: f32, cx: &mut Context<Self>) -> AnyElement {
        let index = Scope::ALL.iter().position(|s| *s == self.subscriptions.view.scope).unwrap_or(0);
        let cell = (width - 6. - 2. * 2.) / 3.;
        div()
            .id("subscription-scope-tabs")
            .relative()
            .flex()
            .gap(px(2.))
            .p(px(3.))
            .w_full()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.09))
            .rounded(px(10.))
            .bg(alpha(theme::overlay_rgb(), 0.026))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .absolute()
                    .top(px(3.))
                    .bottom(px(3.))
                    .left(px(3. + index as f32 * (cell + 2.)))
                    .w(px(cell))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.13))
                    .bg(crate::native::glass_chrome::tab_indicator_bg().unwrap_or(alpha(theme::overlay_rgb(), 0.06))),
            )
            .children(Scope::ALL.iter().enumerate().map(|(i, scope)| {
                let scope = *scope;
                let active = i == index;
                div()
                    .id(("subscription-scope", i))
                    .test_support()
                    .relative()
                    .flex_1()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(if width < 148. { ts(9.).min(px(cell / 3.1)) } else { ts(9.) })
                    .text_color(if active { theme::accent() } else { theme::muted() })
                    .when(!active, |el| el.hover(|s| s.text_color(theme::text())))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.subscriptions.view.scope = scope;
                        cx.notify();
                    }))
                    .child(scope.tab_label())
            }))
            .into_any_element()
    }

    /// The hero pinned where TOTAL TOKENS sits (`subscriptionHero` summary).
    pub(crate) fn render_subscriptions_total(&mut self, _cx: &mut Context<Self>) -> AnyElement {
        self.sync_subscription_list();
        let today = model::today_string();
        let usage = self.subscription_usage();
        let fx = self.subscriptions.fx();
        let scope = self.subscriptions.view.scope;
        let list = &self.subscriptions.list;
        let o = overview(list, &today, scope, &usage, fx);
        let icons = self.settings.show_tool_icons;
        let year: i32 = today[..4].parse().unwrap_or(2026);
        let month: u32 = today[5..7].parse().unwrap_or(1);
        let eyebrow_key = match scope {
            Scope::Month => "subscriptions.hero.monthlySpend",
            Scope::Year => "subscriptions.dashboard.yearToDate",
            Scope::All => "subscriptions.dashboard.lifetime",
        };
        let sub = match scope {
            Scope::Month => [
                t_with("subscriptions.hero.annualized", &[("total", &self.subs_total_text(o.monthly_usd * 12.))])
                    .to_string(),
                t_with("subscriptions.hero.liveCount", &[("count", &o.live.to_string())]).to_string(),
                if o.ledgers > 0 {
                    t_with("subscriptions.hero.ledgerCount", &[("count", &o.ledgers.to_string())]).to_string()
                } else {
                    String::new()
                },
            ],
            _ => [
                if scope == Scope::Year {
                    t_with("subscriptions.dashboard.yearToDateSub", &[("year", &year.to_string())]).to_string()
                } else if o.since.len() >= 7 {
                    let y: i32 = o.since[..4].parse().unwrap_or(year);
                    let m: u32 = o.since[5..7].parse().unwrap_or(1);
                    t_with("subscriptions.hero.paidSince", &[("date", &sui::month_title(y, m))]).to_string()
                } else {
                    String::new()
                },
                t_with("subscriptions.hero.paymentCount", &[("count", &o.paid.count.to_string())]).to_string(),
                String::new(),
            ],
        }
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        let amount = self.subs_total_text(o.total_usd);
        let paying_n = o.paying.len();
        let legend: Vec<AnyElement> = o
            .paying
            .iter()
            .take(4)
            .map(|(_, usd, s)| {
                div()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .whitespace_nowrap()
                    .child(sui::brand_tile(s, TileSize::Xs, icons))
                    .child(self.subs_total_text(*usd))
                    .into_any_element()
            })
            .collect();
        let share: Vec<(f64, Rgba)> = o.paying.iter().map(|(_, usd, s)| (*usd, st::service_color(s))).collect();
        div()
            .id("subscription-total-panel")
            .test_support()
            .flex()
            .flex_col()
            .gap(px(10.))
            .px(px(2.))
            .pt(px(2.))
            .pb(px(6.))
            .child(
                div()
                    .flex()
                    .min_w_0()
                    .items_baseline()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(ts(9.))
                    .text_color(theme::muted())
                    .child(t(eyebrow_key).to_uppercase())
                    .when(scope == Scope::Month, |el| el.child(sui::month_title(year, month))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(5.))
                            .child(
                                div()
                                    .font_family(theme::display_font())
                                    .text_size(px(32.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .line_height(px(32.))
                                    .text_color(theme::number())
                                    .whitespace_nowrap()
                                    // `subscriptionFigure`: counted or rolled on a scope switch.
                                    .child(crate::shell::rolled_number(
                                        "subscriptions-total",
                                        &amount,
                                        Some(o.total_usd),
                                        1000.,
                                        px(32.),
                                        &|v| st::usd_text(fx, &st::display_currency(), v, true),
                                    )),
                            )
                            .when(scope == Scope::Month, |el| {
                                el.child(
                                    div()
                                        .text_size(ts(11.))
                                        .text_color(theme::muted())
                                        .child(format!("/ {}", t("settings.subscriptions.unitMonth"))),
                                )
                            }),
                    )
                    .child(div().truncate().text_size(ts(10.)).text_color(theme::muted()).child(sub)),
            )
            .when(paying_n > 0, |el| {
                el.child(sui::share_bar(share, 6.)).child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_x(px(11.))
                        .gap_y(px(5.))
                        .text_size(ts(9.))
                        .text_color(theme::text())
                        .children(legend)
                        .when(paying_n > 4, |el| {
                            el.child(div().text_color(theme::muted()).child(format!("+{}", paying_n - 4)))
                        }),
                )
            })
            .into_any_element()
    }

    /// One `subscriptionUpcomingRow`.
    pub(crate) fn upcoming_row(
        &self,
        item: &model::UpcomingCharge,
        accounts: &[Value],
        multi: &HashSet<String>,
        interactive: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = item.subscription;
        let today = model::today_string();
        let icons = self.settings.show_tool_icons;
        let day = st::day_text(&item.date);
        let service = st::service_label(s);
        let bound = s.is_bound();
        let named_unbound = !bound && !s.custom_account_name.is_empty() && !s.is_custom();
        let (title, sub) = if !named_unbound && !multi.contains(&s.id) {
            (service.clone(), day.clone())
        } else {
            let account = if bound { model::match_provider_account(s, accounts) } else { None };
            let mut label = self.subscription_account_label(s, account);
            if label.is_empty() {
                label = s.note.trim().to_string();
            }
            if label.is_empty() || label == service {
                (service.clone(), day.clone())
            } else {
                (
                    label,
                    [service.clone(), day.clone()]
                        .into_iter()
                        .filter(|p| !p.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · "),
                )
            }
        };
        let tags = if !item.plan_name.is_empty() && item.plan_name != title {
            vec![sui::plan_tag(item.plan_name.clone(), false)]
        } else {
            Vec::new()
        };
        let value = if item.ends {
            t("subscriptions.upcoming.ends").to_string()
        } else {
            st::price_minor_text(&item.currency, item.amount_minor)
        };
        let id = s.id.clone();
        let _ = today;
        let opener = interactive.then(|| {
            let key = format!("{}:{}@{}", self.sheet_surface(), s.id, item.date);
            self.subscriptions.frame.opener_row(key, cx)
        });
        div()
            .id(SharedString::from(format!("subs-upcoming-{}-{}", s.id, item.date)))
            .test_support()
            .flex()
            .items_center()
            .gap(px(9.))
            .w_full()
            .py(px(7.))
            .child(sui::brand_tile(s, TileSize::Sm, icons))
            .child(row_text(title, sub, tags, false, 11., false))
            .child(reading(value, st::days_text(item.days), item.days <= 3, 12., false))
            .when_some(opener, |el, (focus, place)| {
                el.role(Role::Button).group(ROW).relative().track_focus(&focus).child(place).cursor_pointer().on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_subscription_sheet(Some(id.clone()), None, window, cx);
                    }),
                )
            })
            .into_any_element()
    }

    /// `subscriptionRunway`
    pub(crate) fn runway(&self, items: &[model::UpcomingCharge], today: &str) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let horizon = 30;
        let mid = (horizon as f64 / 2.).round() as i64;
        sui::runway(
            items
                .iter()
                .map(|i| RunwayItem {
                    days: i.days,
                    urgent: i.days <= 3,
                    tiles: vec![sui::brand_tile(i.subscription, TileSize::Px(18), icons)],
                })
                .collect(),
            horizon,
            t("subscriptions.editor.today").to_string(),
            [
                (mid, st::short_date_text(&model::shift_days_str(today, mid), today)),
                (horizon, st::short_date_text(&model::shift_days_str(today, horizon), today)),
            ],
        )
    }

    /// `indexAccounts`: records whose service lists several accounts.
    pub(crate) fn multi_account_ids(&self, groups: &[ServiceGroup], accounts: &[Value]) -> HashSet<String> {
        let mut out = HashSet::new();
        for g in groups {
            let mut bound: Vec<String> = Vec::new();
            let mut unbound = 0;
            for r in &g.records {
                if r.subscription.is_bound() {
                    let key = model::match_provider_account(r.subscription, accounts)
                        .and_then(|a| a.get("accountKey").and_then(Value::as_str).map(str::to_string))
                        .unwrap_or_else(|| {
                            let b = &r.subscription.binding;
                            format!("{}|{}|{}", b.account_key, b.account_email, b.profile_name)
                        });
                    if !bound.contains(&key) {
                        bound.push(key);
                    }
                } else {
                    unbound += 1;
                }
            }
            if bound.len() + unbound > 1 {
                out.extend(g.records.iter().map(|r| r.subscription.id.clone()));
            }
        }
        out
    }

    pub(crate) fn account_count(&self, g: &ServiceGroup, accounts: &[Value]) -> usize {
        let mut bound: Vec<String> = Vec::new();
        let mut unbound = 0;
        for r in &g.records {
            if r.subscription.is_bound() {
                let b = &r.subscription.binding;
                let key = model::match_provider_account(r.subscription, accounts)
                    .and_then(|a| a.get("accountKey").and_then(Value::as_str).map(str::to_string))
                    .unwrap_or_else(|| format!("{}|{}|{}", b.account_key, b.account_email, b.profile_name));
                if !bound.contains(&key) {
                    bound.push(key);
                }
            } else {
                unbound += 1;
            }
        }
        bound.len() + unbound
    }

    /// `subscriptionAccountRow`
    pub(crate) fn account_row(
        &self,
        r: &model::GroupRecord,
        accounts: &[Value],
        today: &str,
        dash: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let s = r.subscription;
        let status = r.status;
        let account = if s.is_bound() { model::match_provider_account(s, accounts) } else { None };
        let unbound = !s.is_bound() && !s.is_custom();
        let title = self.subscription_record_title(s, account, today);
        let plan_name = model::current_period(s, today).map_or(s.plan_name.clone(), |p| p.plan_name.clone());
        let mut tags = Vec::new();
        if !plan_name.is_empty() && plan_name != title {
            tags.push(sui::plan_tag(plan_name, false));
        }
        let kind_top_up = t("settings.subscriptions.kindTopUp").to_string();
        if status == Status::TopUp && title != kind_top_up {
            tags.push(sui::plan_tag(kind_top_up, true));
        }
        if unbound {
            tags.push(sui::plan_tag(t("subscriptions.summary.unbound"), false));
        }
        let detail = record_detail(s, status, today);
        let fx = self.subscriptions.fx();
        let balance = if status == Status::TopUp { balance_reading(s, account, today, fx) } else { None };
        let detail_text = match &balance {
            // The Dashboard reads a ledger's month and its forecast.
            Some(b) if dash => {
                let mut parts = vec![
                    t_with(
                        "settings.subscriptions.topUpMonthMeta",
                        &[("total", &st::price_minor_text(&s.currency, model::top_up_month_minor(s, today)))],
                    )
                    .to_string(),
                ];
                let mut forecast = format!("{} {}", t("subscription.tooltip.balance"), b.text);
                if !b.exhaust_date.is_empty() {
                    forecast.push_str(&format!(
                        " · {} {}",
                        t("subscription.tooltip.exhausts"),
                        st::short_date_text(&b.exhaust_date, today)
                    ));
                }
                parts.push(forecast);
                parts.join(" · ")
            }
            Some(b) => [
                t_with("subscriptions.record.balance", &[("balance", &b.text)]).to_string(),
                b.days.map_or(String::new(), |d| {
                    t_with("subscriptions.record.lastsDays", &[("days", &d.to_string())]).to_string()
                }),
            ]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
            None => detail.text.clone(),
        };
        let (value, aux) = record_reading(s, status, today);
        let ring = cycle_ring(s, status, today, balance.as_ref());
        let id = s.id.clone();
        let faded = matches!(status, Status::Ended | Status::Scheduled);
        let surface = if dash { "dash" } else { "page" };
        let (focus, place) = self.subscriptions.frame.opener_row(format!("{surface}:{}", s.id), cx);
        div()
            .id(SharedString::from(format!("subs-acc-{}", s.id)))
            .test_support()
            .group(ROW)
            .role(Role::Button)
            .relative()
            .track_focus(&focus)
            .child(place)
            .flex()
            .items_center()
            .gap(px(9.))
            .px(px(12.))
            .py(px(7.))
            .when(faded, |el| el.opacity(0.5))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.open_subscription_sheet(Some(id.clone()), None, window, cx);
            }))
            .child({
                let rebind = dash && s.is_bound() && model::needs_rebinding(s, accounts);
                let text = if dash && !s.note.is_empty() {
                    [detail_text.clone(), s.note.clone()]
                        .into_iter()
                        .filter(|p| !p.is_empty())
                        .collect::<Vec<_>>()
                        .join(" · ")
                } else {
                    detail_text
                };
                row_text(title, text, tags, detail.urgent && balance.is_none(), 11., false)
                    .when(!dash && !s.note.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(ts(9.))
                                .text_color(theme::muted())
                                .child(s.note.clone()),
                        )
                    })
                    .when(rebind, |el| {
                        el.child(
                            div()
                                .text_size(ts(9.))
                                .text_color(theme::yellow())
                                .child(t("settings.subscriptions.needsRebind")),
                        )
                    })
            })
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .child(reading(value, aux, false, 11., true))
                    .child(ring.unwrap_or_else(|| div().size(px(22.)).into_any_element())),
            )
            .into_any_element()
    }

    /// `subscriptionServiceCard`
    fn service_card(
        &self,
        g: &ServiceGroup,
        accounts: &[Value],
        today: &str,
        usage: &Usage,
        paid_usd: f64,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let lead = g.records[0].subscription;
        let icons = self.settings.show_tool_icons;
        let mut facts = Vec::new();
        let count = self.account_count(g, accounts);
        if count > 1 {
            facts.push(t_with("subscriptions.group.accounts", &[("count", &count.to_string())]).to_string());
        }
        let multiple = if g.ended {
            None
        } else {
            month_usage(&g.provider, &usage.month_client_costs).and_then(|u| model::value_multiple(g.monthly_usd, u))
        };
        if let Some(m) = multiple {
            facts.push(t_with("subscriptions.group.value", &[("multiple", &format!("{m:.1}"))]).to_string());
        }
        if paid_usd > 0. && g.monthly_usd > 0. {
            facts.push(
                t_with("subscriptions.group.paidTotal", &[("total", &self.subs_total_text(paid_usd))]).to_string(),
            );
        }
        let head_reading = if g.monthly_usd > 0. {
            Some(reading(
                self.subs_total_text(g.monthly_usd),
                format!("/ {}", t("settings.subscriptions.unitMonth")),
                false,
                13.,
                false,
            ))
        } else if paid_usd > 0. {
            Some(reading(
                self.subs_total_text(paid_usd),
                t("subscriptions.group.paidLabel").to_string(),
                false,
                13.,
                false,
            ))
        } else {
            None
        };
        let ended: Vec<&model::GroupRecord> =
            if g.ended { Vec::new() } else { g.records.iter().filter(|r| r.status == Status::Ended).collect() };
        let open = self.subscriptions.view.ended_open.contains(&g.key);
        let key = g.key.clone();
        let mut card = sui::card().id(SharedString::from(format!("subs-service-{}", g.key))).overflow_hidden().child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(12.))
                .pt(px(10.))
                .pb(px(6.))
                .child(sui::brand_tile(lead, TileSize::Md, icons))
                .child(row_text(st::service_label(lead), facts.join(" · "), Vec::new(), false, 12., true))
                .children(head_reading),
        );
        for r in g.records.iter().filter(|r| !ended.iter().any(|e| e.subscription.id == r.subscription.id)) {
            card = card.child(self.account_row(r, accounts, today, false, cx));
        }
        if !ended.is_empty() {
            card = card.child(fold_toggle(
                SharedString::from(format!("subs-acc-fold-{}", g.key)),
                t_with("subscriptions.view.endedServices", &[("count", &ended.len().to_string())]).to_string(),
                None,
                open,
                cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.subscriptions.view.ended_open.remove(&key) {
                        this.subscriptions.view.ended_open.insert(key.clone());
                    }
                    cx.notify();
                }),
            ));
            if open {
                for r in &ended {
                    card = card.child(self.account_row(r, accounts, today, false, cx));
                }
            }
        }
        card.pb(px(4.)).into_any_element()
    }

    /// `subscriptionSpendBars`: the last twelve months stacked by service.
    fn spend_bars(&self, list: &[Subscription], groups: &[ServiceGroup], today: &str, height: f32) -> AnyElement {
        let fx = self.subscriptions.fx();
        let colors: BTreeMap<String, Rgba> =
            groups.iter().map(|g| (g.key.clone(), st::service_color(g.records[0].subscription))).collect();
        let history = model::monthly_spend_history(list, fx, 12, today);
        let n = history.len();
        sui::spend_bars(
            history
                .into_iter()
                .enumerate()
                .map(|(i, b)| sui::SpendColumn {
                    value: b.total_usd,
                    value_text: if b.total_usd > 0. { self.subs_total_text(b.total_usd) } else { String::new() },
                    label: b.month[5..7].trim_start_matches('0').to_string(),
                    current: i + 1 == n,
                    segments: b
                        .by_provider
                        .iter()
                        .map(|(k, usd)| {
                            let key = if k.starts_with("custom:") { k.to_lowercase() } else { k.clone() };
                            (*usd, colors.get(&key).copied().unwrap_or(theme::muted()))
                        })
                        .collect(),
                })
                .collect(),
            height,
        )
    }

    /// The page body (`renderPanel`).
    pub(crate) fn render_subscriptions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_subscription_list();
        let today = model::today_string();
        let usage = self.subscription_usage();
        let fx = self.subscriptions.fx();
        let scope = self.subscriptions.view.scope;
        let list = self.subscriptions.list.clone();
        let o = overview(&list, &today, scope, &usage, fx);
        // The scroller holds one column so its sections keep their height.
        let scroller = div()
            .id("subscriptions-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.subscriptions.view.scroll)
            .pr(px(2.));
        let panel = div().flex().flex_col().gap(px(8.)).pb(px(8.));
        let mut panel = panel.children(self.render_orphan_notice(cx));
        let add = self.subscriptions.frame.opener("page:add", cx);
        if list.is_empty() {
            return panel
                .child(
                    sui::card()
                        .items_center()
                        .gap(px(6.))
                        .px(px(16.))
                        .py(px(18.))
                        .child(
                            div()
                                .text_size(ts(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(t("subscriptions.empty.title")),
                        )
                        .child(
                            div()
                                .text_size(ts(10.))
                                .text_color(theme::muted())
                                .text_center()
                                .child(t("subscriptions.empty.body")),
                        )
                        .child(
                            div()
                                .id("subscriptions-empty-add")
                                .test_support()
                                .role(Role::Button)
                                .relative()
                                .track_focus(&add)
                                .child(crate::ui::focus_outline(&add, 7.))
                                .mt(px(6.))
                                .flex()
                                .items_center()
                                .gap(px(5.))
                                .px(px(10.))
                                .py(px(5.))
                                .rounded(px(7.))
                                .border_1()
                                .border_color(theme::line())
                                .text_size(ts(10.))
                                .cursor_pointer()
                                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.open_subscription_sheet(None, None, window, cx);
                                }))
                                .child(
                                    svg()
                                        .path(crate::assets::ui_icon("actions", "plus"))
                                        .size(px(10.))
                                        .text_color(theme::text()),
                                )
                                .child(t("settings.subscriptions.add")),
                        ),
                )
                .child(sui::section_head(t("subscriptions.view.services"), String::new(), None).opacity(0.5))
                .child(ghost_card(2))
                .child(ghost_card(1))
                .map(|panel| scroller.child(panel))
                .into_any_element();
        }
        let accounts = self.subscription_accounts();
        let multi = self.multi_account_ids(&o.groups, &accounts);
        if let Some(roi) = &o.roi {
            panel = panel.child(
                div()
                    .flex()
                    .items_end()
                    .justify_between()
                    .gap(px(10.))
                    .pt(px(2.))
                    .pb(px(6.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .min_w_0()
                            .text_size(ts(9.))
                            .text_color(theme::muted())
                            .child(t("subscriptions.hero.usageValue"))
                            .child(
                                div()
                                    .text_size(ts(11.))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(theme::text())
                                    .child(self.subs_total_text(roi.usage_usd)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap(px(2.))
                            .text_size(ts(9.))
                            .text_color(theme::muted())
                            .child(
                                div()
                                    .text_size(ts(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(if roi.multiple >= 1. { theme::success() } else { theme::text() })
                                    .child(format!("{:.1}×", roi.multiple)),
                            )
                            .child(t("subscriptions.hero.valueMultiple")),
                    ),
            );
        }
        let upcoming = model::upcoming_charges(&list, &today, 30);
        if !upcoming.is_empty() {
            let total = self.subs_total_text(model::upcoming_charges_usd(&list, fx, &today, 30));
            panel = panel
                .child(sui::section_head(
                    t("subscriptions.upcoming.title"),
                    t_with("subscriptions.upcoming.next30", &[("total", &total)]).to_string(),
                    None,
                ))
                .child(div().flex().flex_col().gap(px(4.)).pt(px(4.)).child(self.runway(&upcoming, &today)).children(
                    upcoming.iter().take(3).enumerate().map(|(i, item)| {
                        div()
                            .when(i == 0, |el| el.mt(px(4.)))
                            .border_t_1()
                            .border_color(alpha(theme::line_rgb(), 0.06))
                            .child(self.upcoming_row(item, &accounts, &multi, true, cx))
                    }),
                ));
        }
        let live: Vec<&ServiceGroup> = o.groups.iter().filter(|g| !g.ended).collect();
        let ended: Vec<&ServiceGroup> = o.groups.iter().filter(|g| g.ended).collect();
        let add = sui::add_button("subscriptions-add", &add)
            .on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.open_subscription_sheet(None, None, window, cx)),
            )
            .into_any_element();
        panel = panel.child(sui::section_head(
            t("subscriptions.view.services"),
            t_with(
                "subscriptions.view.servicesMeta",
                &[("services", &live.len().to_string()), ("records", &list.len().to_string())],
            )
            .to_string(),
            Some(add),
        ));
        for g in &live {
            let paid = o.all.by_group.get(&g.key).copied().unwrap_or(0.);
            panel = panel.child(self.service_card(g, &accounts, &today, &usage, paid, cx));
        }
        if !ended.is_empty() {
            let icons = self.settings.show_tool_icons;
            let open = self.subscriptions.view.show_ended;
            panel = panel.child(fold_toggle(
                "subs-services-fold".into(),
                t_with("subscriptions.view.endedServices", &[("count", &ended.len().to_string())]).to_string(),
                Some(sui::tile_stack(
                    ended.iter().map(|g| sui::brand_tile(g.records[0].subscription, TileSize::Xs, icons)).collect(),
                    4,
                )),
                open,
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.subscriptions.view.show_ended = !this.subscriptions.view.show_ended;
                    cx.notify();
                }),
            ));
            if open {
                for g in &ended {
                    let paid = o.all.by_group.get(&g.key).copied().unwrap_or(0.);
                    panel = panel.child(self.service_card(g, &accounts, &today, &usage, paid, cx));
                }
            }
        }
        panel = panel
            .child(sui::section_head(
                t("subscriptions.chart.title"),
                t_with("subscriptions.chart.months", &[("count", "12")]).to_string(),
                None,
            ))
            .child(div().pt(px(4.)).pb(px(4.)).child(self.spend_bars(&list, &o.groups, &today, 64.)));
        scroller.child(panel).into_any_element()
    }

    /// `subscriptionsOrphaned` notice: local records the shared list lacks.
    fn render_orphan_notice(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let orphaned = &self.subscriptions.snapshot.orphaned;
        if orphaned.is_empty() && self.subscriptions.error.is_none() {
            return None;
        }
        let busy = self.subscriptions.busy;
        let button = |id: &'static str, key: &'static str, adopt: bool| {
            div()
                .id(id)
                .test_support()
                .px(px(9.))
                .py(px(4.))
                .rounded(px(6.))
                .border_1()
                .border_color(theme::line())
                .text_size(ts(10.))
                .when(!busy, |el| el.cursor_pointer().hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06))))
                .when(busy, |el| el.opacity(0.5))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    if !this.subscriptions.busy {
                        this.decide_orphaned_subscriptions(adopt, cx);
                    }
                }))
                .child(t(key))
        };
        Some(
            sui::card()
                .gap(px(6.))
                .px(px(12.))
                .py(px(10.))
                .when(!orphaned.is_empty(), |el| {
                    el.child(div().text_size(ts(10.)).text_color(theme::text()).child(t_with(
                        "settings.subscriptions.orphanNotice",
                        &[("count", &orphaned.len().to_string())],
                    )))
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(button("subscriptions-orphans-adopt", "settings.subscriptions.orphanAdopt", true))
                            .child(button(
                                "subscriptions-orphans-discard",
                                "settings.subscriptions.orphanDiscard",
                                false,
                            )),
                    )
                })
                .when_some(self.subscriptions.error, |el, key| {
                    el.child(div().text_size(ts(10.)).text_color(theme::red()).child(t(key)))
                })
                .into_any_element(),
        )
    }

    /// Home's Subscriptions module (`renderHome`): nothing until a record
    /// exists; the module links to the page and its rows are not buttons.
    pub(crate) fn render_home_subscriptions(
        &mut self,
        count: usize,
        cx: &mut Context<Self>,
    ) -> Option<(String, AnyElement)> {
        self.sync_subscription_list();
        let list = self.subscriptions.list.clone();
        if list.is_empty() {
            return None;
        }
        let today = model::today_string();
        let fx = self.subscriptions.fx();
        let monthly = model::monthly_total_usd(&list, fx, &today);
        let meta = format!("{} / {}", self.subs_total_text(monthly), t("settings.subscriptions.unitMonth"));
        let upcoming = model::upcoming_charges(&list, &today, 30);
        if upcoming.is_empty() {
            return Some((
                meta,
                div()
                    .py(px(7.))
                    .text_size(ts(9.))
                    .text_color(theme::muted())
                    .child(t("subscriptions.upcoming.empty"))
                    .into_any_element(),
            ));
        }
        let accounts = self.subscription_accounts();
        let groups = model::group_subscriptions_by_service(&list, fx, &today);
        let multi = self.multi_account_ids(&groups, &accounts);
        let body = div()
            .flex()
            .flex_col()
            .child(div().pt(px(4.)).pb(px(2.)).child(self.runway(&upcoming, &today)))
            .children(upcoming.iter().take(count).map(|item| self.upcoming_row(item, &accounts, &multi, false, cx)))
            .into_any_element();
        Some((meta, body))
    }
}

/// `foldSection` toggle row.
pub(crate) fn fold_toggle(
    id: SharedString,
    label: String,
    lead: Option<AnyElement>,
    open: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .gap(px(6.))
        .px(px(12.))
        .py(px(6.))
        .text_size(ts(9.))
        .text_color(theme::muted())
        .cursor_pointer()
        .hover(|s| s.text_color(theme::text()))
        .on_click(on_click)
        .children(lead)
        .child(div().flex_1().child(label))
        .child(
            svg()
                .path(crate::assets::ui_icon("actions", "chevron-down"))
                .size(px(10.))
                .text_color(theme::muted())
                .when(open, |el| {
                    el.with_transformation(Transformation::rotate(gpui_kit::radians(std::f32::consts::PI)))
                }),
        )
        .into_any_element()
}

/// `ghostServiceCard`: the empty state's placeholder.
pub(crate) fn ghost_card(rows: usize) -> AnyElement {
    let bar = |w: f32| div().h(px(7.)).w(px(w)).rounded(px(3.)).bg(alpha(theme::overlay_rgb(), 0.07));
    sui::card()
        .opacity(0.5)
        .gap(px(8.))
        .px(px(12.))
        .py(px(10.))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(10.))
                .child(div().size(px(28.)).rounded(px(8.)).bg(alpha(theme::overlay_rgb(), 0.07)))
                .child(div().flex().flex_col().gap(px(4.)).child(bar(80.)).child(bar(120.))),
        )
        .children((0..rows).map(move |_| div().flex().justify_between().child(bar(110.)).child(bar(36.))))
        .into_any_element()
}
