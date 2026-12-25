//! Settings → Subscriptions — upstream `#subscriptionsSettingsDetails`
//! (`renderSubscriptionSettings`: sync error, orphan notice, the add
//! toolbar with the ended toggle, a group label per service and a row per
//! record, the monthly total) and its collapsed summary.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::subscription::{self as model, Status};

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::subscriptions::editor::SheetStart;
use crate::subscriptions::sheet::control_focus;
use crate::subscriptions::text as st;
use crate::subscriptions::ui::{self as sui, TileSize};
use crate::theme::{self, alpha, ts};

impl TokenMonitor {
    /// `settingsSectionSummary('subscriptions')`
    pub(crate) fn subscriptions_settings_summary(&self) -> String {
        let list = &self.subscriptions.list;
        if list.is_empty() {
            return t("settings.subscriptions.summaryEmpty").to_string();
        }
        let today = model::today_string();
        let active: Vec<model::Subscription> = model::active_subscriptions(list, &today).into_iter().cloned().collect();
        let total = model::monthly_total_usd(&active, self.subscriptions.fx(), &today);
        t_with(
            "settings.subscriptions.summary",
            &[("count", &active.len().to_string()), ("total", &tm_core::currency::format_active(total))],
        )
        .to_string()
    }

    pub(crate) fn render_subscriptions_settings_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.sync_subscription_list();
        let today = model::today_string();
        let fx = self.subscriptions.fx();
        let list = self.subscriptions.list.clone();
        let icons = self.settings.show_tool_icons;
        let groups = model::group_subscriptions_by_service(&list, fx, &today);
        let ended_count = list.iter().filter(|s| model::subscription_status(s, &today) == Status::Ended).count();
        let show_ended = self.subscriptions.view.settings_show_ended;
        let accounts = self.subscription_accounts();
        let mut body = div().flex().flex_col().gap(px(6.));
        if let Some(key) = self.subscriptions.error {
            body = body.child(div().text_size(ts(10.)).text_color(theme::red()).child(t(key)));
        }
        let orphaned = self.subscriptions.snapshot.orphaned.len();
        if orphaned > 0 {
            let button = |id: &'static str, key: &'static str, icon: &'static str, adopt: bool| {
                div()
                    .id(id)
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(theme::line())
                    .text_size(ts(10.))
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.subscriptions.busy {
                            this.decide_orphaned_subscriptions(adopt, cx);
                        }
                    }))
                    .child(svg().path(crate::assets::ui_icon("actions", icon)).size(px(10.)).text_color(theme::text()))
                    .child(t(key))
            };
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(
                        div()
                            .text_size(ts(10.))
                            .text_color(theme::muted())
                            .child(t_with("settings.subscriptions.orphanNotice", &[("count", &orphaned.to_string())])),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .child(button(
                                "subscription-orphan-adopt",
                                "settings.subscriptions.orphanAdopt",
                                "plus",
                                true,
                            ))
                            .child(button(
                                "subscription-orphan-discard",
                                "settings.subscriptions.orphanDiscard",
                                "trash",
                                false,
                            )),
                    ),
            );
        }
        // Toolbar: add, and the ended toggle.
        let add = self.subscriptions.frame.opener("settings:add", cx);
        let ended_focus = control_focus("subscription-ended-toggle", cx);
        body = body.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .child(
                    div()
                        .id("subscription-add-toggle")
                        .test_support()
                        .role(Role::Button)
                        .relative()
                        .track_focus(&add)
                        .child(crate::ui::focus_outline(&add, 4.))
                        .flex()
                        .items_center()
                        .gap(px(6.))
                        .text_size(ts(11.))
                        .cursor_pointer()
                        .hover(|s| s.opacity(0.8))
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(None, None, window, cx)
                        }))
                        .child(
                            svg()
                                .path(crate::assets::ui_icon("actions", "plus"))
                                .size(px(12.))
                                .text_color(theme::text()),
                        )
                        .child(t("settings.subscriptions.add")),
                )
                .when(ended_count > 0, |el| {
                    el.child(
                        div()
                            .id("subscription-ended-toggle")
                            .test_support()
                            .flex()
                            .items_center()
                            .role(Role::Button)
                            .relative()
                            .track_focus(&ended_focus)
                            .child(crate::ui::focus_outline(&ended_focus, 7.))
                            .group("subscription-ended-toggle")
                            .gap(px(5.))
                            .px(px(9.))
                            .py(px(5.))
                            .border_1()
                            .border_color(theme::line())
                            .rounded(px(7.))
                            .text_size(ts(10.))
                            .text_color(if show_ended { theme::text() } else { theme::readable_muted() })
                            .when(show_ended, |el| el.bg(alpha(theme::overlay_rgb(), 0.07)))
                            .hover(|s| s.text_color(theme::text()).border_color(theme::line_strong()))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.subscriptions.view.settings_show_ended =
                                    !this.subscriptions.view.settings_show_ended;
                                cx.notify();
                            }))
                            .child(
                                svg()
                                    .path(crate::assets::ui_icon("actions", "archive"))
                                    .size(px(12.))
                                    .text_color(if show_ended { theme::text() } else { theme::readable_muted() })
                                    .group_hover("subscription-ended-toggle", |s| s.text_color(theme::text())),
                            )
                            .child(t_with("subscriptions.settings.endedCount", &[("count", &ended_count.to_string())])),
                    )
                }),
        );
        // `#subscriptionList`: the services in one box, a record per row.
        let mut rows: Vec<AnyElement> = Vec::new();
        for g in &groups {
            let records: Vec<&model::GroupRecord> =
                g.records.iter().filter(|r| r.status != Status::Ended || show_ended).collect();
            if records.is_empty() {
                continue;
            }
            let lead = g.records[0].subscription;
            let mut facts = vec![records.len().to_string()];
            if g.monthly_usd > 0. {
                facts.push(format!(
                    "{} / {}",
                    st::usd_text(fx, &st::display_currency(), g.monthly_usd, false),
                    t("settings.subscriptions.unitMonth")
                ));
            }
            let provider = lead.provider.clone();
            let name = lead.custom_name.clone();
            let first = rows.is_empty();
            let group_add = SharedString::from(format!("subscription-group-add-{}", g.key));
            rows.push(
                // `.subscription-group-label`
                div()
                    .flex()
                    .items_center()
                    .min_w_0()
                    .gap(px(8.))
                    .pt(px(8.))
                    .pr(px(8.))
                    .pb(px(6.))
                    .pl(px(10.))
                    .bg(alpha(theme::overlay_rgb(), 0.025))
                    .when(first, |el| el.rounded_t(px(10.)))
                    .when(!first, |el| el.border_t_1().border_color(theme::line()))
                    .child(sui::brand_tile(lead, TileSize::Sm, icons))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ts(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(st::service_label(lead)),
                    )
                    .child(div().text_size(ts(9.)).text_color(theme::muted()).child(facts.join(" · ")))
                    .child(sui::add_button(group_add.clone(), &control_focus(group_add, cx)).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            // A custom service's add keeps its name and look.
                            let start = SheetStart {
                                provider: provider.clone(),
                                custom_name: name.clone(),
                                ..Default::default()
                            };
                            this.start_subscription_sheet(start, window, cx);
                        },
                    )))
                    .into_any_element(),
            );
            for (at, r) in records.into_iter().enumerate() {
                let s = r.subscription;
                let account = if s.is_bound() { model::match_provider_account(s, &accounts) } else { None };
                let title = self.subscription_record_title(s, account, &today);
                let mut tags = Vec::new();
                if r.status == Status::TopUp && title != t("settings.subscriptions.kindTopUp").as_ref() {
                    tags.push(sui::plan_tag(t("settings.subscriptions.kindTopUp"), true));
                }
                if matches!(r.status, Status::Ended | Status::Scheduled) {
                    tags.push(
                        sui::plan_tag(t(&format!("subscriptions.status.{}", r.status.as_str())), false).opacity(0.8),
                    );
                }
                if !s.is_bound() && !s.is_custom() {
                    tags.push(sui::plan_tag(t("subscriptions.summary.unbound"), false));
                }
                let mut meta = vec![self.subscription_row_meta(s, account, &today)];
                let periods = model::subscription_periods(s).len();
                if periods > 1 {
                    meta.push(t_with("subscriptions.settings.periods", &[("count", &periods.to_string())]).to_string());
                }
                let rebind = s.is_bound() && model::needs_rebinding(s, &accounts);
                let plan = model::current_period(s, &today);
                let (amount, per) = if r.status == Status::TopUp {
                    (st::price_minor_text(&s.currency, model::top_up_total_minor(s)), String::new())
                } else {
                    let (cur, amt, iv, n) = plan
                        .map_or((s.currency.as_str(), s.amount_minor, s.interval, s.interval_count), |p| {
                            (p.currency.as_str(), p.amount(), p.interval, p.interval_count)
                        });
                    (st::price_minor_text(cur, amt), format!(" / {}", st::cadence_text(iv, n)))
                };
                let id = s.id.clone();
                let faded = matches!(r.status, Status::Ended | Status::Scheduled);
                let editing = self.subscriptions.editor.as_ref().is_some_and(|e| e.editing.as_ref() == Some(&s.id));
                let (focus, place) = self.subscriptions.frame.opener_row(format!("settings:{}", s.id), cx);
                rows.push(
                    div()
                        .id(SharedString::from(format!("subscription-row-{}", s.id)))
                        .test_support()
                        .role(Role::Button)
                        .aria_label(t_with("subscriptions.settings.editRecord", &[("record", &title)]))
                        .aria_expanded(editing)
                        .relative()
                        .track_focus(&focus)
                        .child(place)
                        // A short rule parts siblings, held off both edges.
                        .when(at > 0, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .left(px(10.))
                                    .right(px(10.))
                                    .h(px(1.))
                                    .bg(theme::row_divider()),
                            )
                        })
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .px(px(10.))
                        .py(px(7.))
                        .when(editing, |el| el.bg(alpha(theme::overlay_rgb(), 0.05)))
                        .cursor_pointer()
                        .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.03)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.open_subscription_sheet(Some(id.clone()), None, window, cx);
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .when(faded, |el| el.opacity(0.5))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .text_size(ts(11.))
                                        .child(div().min_w_0().truncate().child(title))
                                        .children(tags),
                                )
                                .child(
                                    div().truncate().text_size(ts(9.)).text_color(theme::muted()).child(
                                        meta.into_iter().filter(|m| !m.is_empty()).collect::<Vec<_>>().join(" · "),
                                    ),
                                )
                                .when(!s.note.is_empty(), |el| {
                                    el.child(
                                        div()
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
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_baseline()
                                .text_size(ts(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(amount)
                                .child(
                                    div()
                                        .text_size(ts(9.))
                                        .font_weight(FontWeight::NORMAL)
                                        .text_color(theme::muted())
                                        .child(per),
                                ),
                        )
                        .into_any_element(),
                );
            }
        }
        if !rows.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .overflow_hidden()
                    .rounded(px(10.))
                    .bg(alpha(theme::sunken_rgb(), 0.3))
                    .border_1()
                    .border_color(theme::line())
                    .children(rows),
            );
        }
        if !list.is_empty() {
            let total = st::usd_text(fx, &st::display_currency(), model::monthly_total_usd(&list, fx, &today), false);
            body = body.child(
                div()
                    .text_right()
                    .text_size(ts(11.))
                    .text_color(theme::text())
                    .child(t_with("settings.subscriptions.total", &[("total", &total)])),
            );
        }
        body.into_any_element()
    }

    /// `subscriptionRowMeta`: the plan when the title is the account, then
    /// when it starts, renews or ends (or a ledger's month and last entry).
    pub(crate) fn subscription_row_meta(
        &self,
        s: &model::Subscription,
        account: Option<&serde_json::Value>,
        today: &str,
    ) -> String {
        let plan = model::current_period(s, today).map_or(s.plan_name.clone(), |p| p.plan_name.clone());
        let label = self.subscription_account_label(s, account);
        let mut parts = Vec::new();
        if !label.is_empty() && !plan.is_empty() && label != plan {
            parts.push(plan);
        }
        if s.is_top_up() {
            parts.push(
                t_with(
                    "settings.subscriptions.topUpMonthMeta",
                    &[("total", &st::minor_text(&s.currency, model::top_up_month_minor(s, today)))],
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
            return parts.join(" · ");
        }
        let status = model::subscription_status(s, today);
        let shown = if status == Status::Scheduled {
            model::scheduled_start_date(s, today)
        } else {
            model::coverage_end_date(s, today)
        };
        if !shown.is_empty() {
            let key = match status {
                Status::Scheduled => "subscriptions.record.startsOn",
                Status::Ended => "subscriptions.record.endedOn",
                Status::Cancelling => "settings.subscriptions.endsOn",
                _ => "settings.subscriptions.renewsOn",
            };
            parts.push(t_with(key, &[("date", &st::short_date_text(&shown, today))]).to_string());
        }
        parts.join(" · ")
    }
}
