//! The drawer's body (`openDrawer` in `dashboard.js`): attribution
//! (`renderAttributionDrawer`), usage (`renderUsageDrawer`: workspaces and
//! machines), sessions (group members and their way back) and days, with the
//! in-drawer switchers (related rows, related sessions, group members, the
//! workspace axis) of the `els.drawerBody` click handlers.

use std::collections::BTreeSet;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::sessions::SessionRow;

use super::model::{self, AnatomyInput, Axis};
use super::overview::token_kind_color;
use super::ui::{self, SegItem, SegSize};
use super::work::{Overview, Workspace, share_text};
use super::{Drawer, compact, cost, long_date};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// What the drawer head and body show.
pub(super) struct DrawerContent {
    pub title: String,
    pub subtitle: String,
    pub icon: Option<AnyElement>,
    pub sections: Vec<AnyElement>,
}

/// One `drawerUsageBreakdown` row.
struct BdRow {
    label: String,
    tokens: u64,
    color: Rgba,
    /// A device row's kind icon (`usageRowIcon` for `deviceKind`).
    device_icon: Option<SharedString>,
    /// A linkable row (`data-related-kind`) opens this drawer.
    open: Option<Drawer>,
}

impl BdRow {
    fn new(label: String, tokens: u64, color: Rgba) -> Self {
        BdRow { label, tokens, color, device_icon: None, open: None }
    }
}

/// `formatHeroPercent(share)`
fn hero_percent(share: f64) -> String {
    let pct = share * 100.;
    if pct > 0. && pct < 1. { "<1%".into() } else { format!("{}%", pct.round()) }
}

/// `attributedTokens(session, periodKey, kind, id)`
fn attributed_tokens(s: &SessionRow, axis: Axis, id: &str) -> u64 {
    if !s.group_rows.is_empty() {
        return s.group_rows.iter().map(|m| attributed_tokens(m, axis, id)).sum();
    }
    match axis {
        Axis::Client => {
            if model::canonical_client(&s.client) == id {
                s.value
            } else {
                0
            }
        }
        Axis::Model => s.model_tokens.get(id).copied().unwrap_or(0),
    }
}

/// `sessionGroupBadgeLabel(s)`
pub(super) fn group_badge(s: &SessionRow) -> String {
    if s.subagent_count > 0 {
        return t_with("sessions.subagentCount", &[("count", &s.subagent_count.to_string())]).to_string();
    }
    let count = s.group_rows.len().to_string();
    if s.background_review && !s.group_rows.is_empty() {
        return t_with("sessions.backgroundReviewCount", &[("count", &count)]).to_string();
    }
    if s.grok_bot && !s.group_rows.is_empty() {
        return t_with("sessions.grokBotCount", &[("count", &count)]).to_string();
    }
    String::new()
}

/// `Intl.DateTimeFormat(locale, { month: 'short', day: 'numeric', year:
/// 'numeric' })` and `{ hour: '2-digit', minute: '2-digit', hourCycle: 'h23' }`.
fn member_day_time(ms: i64) -> Option<(String, String)> {
    use chrono::{Datelike, TimeZone};
    let at = chrono::Local.timestamp_millis_opt(ms).single().filter(|_| ms > 0)?;
    let day = if crate::i18n::current_language().starts_with("zh") {
        format!("{}年{}月{}日", at.year(), at.month(), at.day())
    } else {
        format!("{} {}, {}", at.format("%b"), at.day(), at.year())
    };
    Some((day, at.format("%H:%M").to_string()))
}

/// The summed `Period.sessions` totals of `members`, when every member has
/// them and they add up to `total` (`computeSessionGroupAnatomy`).
fn members_anatomy<'a>(
    period: &tm_core::usage::Period,
    members: impl IntoIterator<Item = &'a SessionRow>,
    total: u64,
) -> Option<model::Anatomy> {
    let mut sum = tm_core::usage::Totals::default();
    for m in members {
        if m.value == 0 {
            continue;
        }
        let totals = &period.sessions.get(&m.key)?.totals;
        if totals.cache_read + totals.cache_write + totals.output > totals.tokens || totals.tokens != m.value {
            return None;
        }
        sum.tokens += totals.tokens;
        sum.cache_read += totals.cache_read;
        sum.cache_write += totals.cache_write;
        sum.output += totals.output;
    }
    (sum.tokens > 0 && sum.tokens == total).then(|| model::compute_token_anatomy(Some(AnatomyInput::from_totals(&sum))))
}

impl TokenMonitor {
    /// Opens a drawer from inside the drawer, at the top of its body.
    fn switch_drawer(&mut self, next: Drawer, cx: &mut Context<Self>) {
        self.dashboard.drawer = Some(next);
        self.dashboard.drawer_scroll.set_offset(Point::default());
        cx.notify();
    }

    pub(super) fn dashboard_drawer_content(&mut self, drawer: &Drawer, cx: &mut Context<Self>) -> DrawerContent {
        let o = self.dashboard_overview();
        let period = self.dashboard_period(self.dashboard.period).cloned().unwrap_or_default();
        let icons = self.settings.show_tool_icons;
        let mut c = DrawerContent { title: String::new(), subtitle: String::new(), icon: None, sections: Vec::new() };
        match drawer {
            Drawer::Attribution { kind, id } => self.attribution_drawer(&o, &period, *kind, id, icons, &mut c, cx),
            Drawer::Session { key, back } => self.session_drawer(&o, &period, key, back.as_ref(), icons, &mut c, cx),
            Drawer::Workspace { key, axis } => {
                if let Some(ws) = o.workspaces.iter().find(|w| &w.key == key) {
                    self.workspace_drawer(&o, &period, ws, *axis, &mut c, cx);
                }
            }
            Drawer::Machine { id } => self.machine_drawer(&o, id, &mut c, cx),
            Drawer::Day { date, axis } => self.day_drawer(date, *axis, &mut c),
        }
        c
    }

    /// `renderAttributionDrawer(kind, item)`
    #[allow(clippy::too_many_arguments)]
    fn attribution_drawer(
        &mut self,
        o: &Overview,
        period: &tm_core::usage::Period,
        axis: Axis,
        id: &str,
        icons: bool,
        c: &mut DrawerContent,
        cx: &mut Context<Self>,
    ) {
        let rows = if axis == Axis::Client { &o.tools } else { &o.models };
        let Some(item) = rows.iter().find(|r| r.id == id) else { return };
        c.title = item.label.clone();
        c.subtitle =
            t(if axis == Axis::Client { "dashboard.stack.client" } else { "dashboard.stack.model" }).to_string();
        c.icon =
            Some(if axis == Axis::Client { ui::client_mark(id, 16., icons) } else { ui::model_mark(id, 16., icons) });
        // `attributionAnatomy(period, kind, id)`
        let totals = if axis == Axis::Client {
            period.clients.iter().filter(|(k, _)| model::canonical_client(k) == id).fold(
                tm_core::usage::Totals::default(),
                |mut a, (_, t)| {
                    a.tokens += t.tokens;
                    a.cache_read += t.cache_read;
                    a.cache_write += t.cache_write;
                    a.output += t.output;
                    a
                },
            )
        } else {
            period.models.get(id).cloned().unwrap_or_default()
        };
        let anatomy = model::compute_token_anatomy(Some(AnatomyInput::from_totals(&totals)));
        let known = anatomy.total_tokens > anatomy.unclassified;
        let cache = anatomy.cache_hit_rate.filter(|_| anatomy.unclassified == 0);
        c.sections.push(usage_summary(
            compact(item.tokens as f64),
            cost(item.cost, item.unpriced),
            vec![
                (t("dashboard.breakdown.tokenShare").to_string(), Some(share_text(item.share))),
                (t("dashboard.hero.cacheHit").to_string(), cache.map(hero_percent)),
            ],
        ));
        if known {
            c.sections.push(composition(&anatomy));
        }
        // `relatedBreakdown(overview, kind, item).slice(0, 8)`, linked to
        // the other axis's drawer when that row exists.
        let other = if axis == Axis::Client { Axis::Model } else { Axis::Client };
        let related_ids: BTreeSet<&str> =
            (if other == Axis::Model { &o.models } else { &o.tools }).iter().map(|r| r.id.as_str()).collect();
        let mut linked: Vec<(String, String, u64, Rgba)> = if axis == Axis::Client {
            item.models.iter().map(|(m, t)| (m.clone(), m.clone(), *t, ui::model_color(m))).collect()
        } else {
            let mut v: Vec<(String, String, u64, Rgba)> = o
                .tools
                .iter()
                .filter_map(|tool| {
                    tool.models
                        .iter()
                        .find(|(m, _)| m == id)
                        .map(|(_, t)| (tool.id.clone(), tool.label.clone(), *t, ui::client_color(&tool.id)))
                })
                .collect();
            v.sort_by_key(|r| std::cmp::Reverse(r.2));
            v
        };
        linked.truncate(8);
        let related_rows = linked
            .into_iter()
            .map(|(rid, label, tokens, color)| {
                let open = related_ids.contains(rid.as_str()).then_some(Drawer::Attribution { kind: other, id: rid });
                BdRow { open, ..BdRow::new(label, tokens, color) }
            })
            .collect();
        let title = t(if other == Axis::Model { "dashboard.stack.model" } else { "dashboard.stack.client" });
        c.sections.push(self.usage_breakdown("dash-drawer-related", title, related_rows, item.tokens, None, cx));
        // `attributionSessions(overview, kind, id).slice(0, 6)`
        let mut sessions: Vec<(&SessionRow, u64)> = o
            .sessions
            .iter()
            .filter_map(|s| Some((s, attributed_tokens(s, axis, id))).filter(|(_, t)| *t > 0))
            .collect();
        sessions.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
        sessions.truncate(6);
        if !sessions.is_empty() {
            let buttons: Vec<AnyElement> = sessions
                .into_iter()
                .enumerate()
                .map(|(i, (s, tokens))| {
                    let key = s.key.clone();
                    div()
                        .id(("dash-related-session", i))
                        .test_support()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(14.))
                        .mx(px(-7.))
                        .px(px(7.))
                        .py(px(6.))
                        .min_h(px(31.))
                        .rounded(px(7.))
                        .text_size(ts(12.))
                        .when(i > 0, |el| el.border_t_1().border_color(theme::row_divider()))
                        .cursor_pointer()
                        .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.06)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.switch_drawer(Drawer::session(key.clone()), cx);
                        }))
                        .child(div().flex_1().min_w_0().truncate().child(s.name.clone()))
                        .child(div().font_features(tabular_nums()).opacity(0.88).child(compact(tokens as f64)))
                        .into_any_element()
                })
                .collect();
            c.sections.push(related_section(t("dashboard.breakdown.sessions"), None, buttons));
        }
    }

    /// The `session` branch of `openDrawer`: a group with its members, or a
    /// single session with its token composition.
    #[allow(clippy::too_many_arguments)]
    fn session_drawer(
        &mut self,
        o: &Overview,
        period: &tm_core::usage::Period,
        key: &str,
        back: Option<&(String, usize)>,
        icons: bool,
        c: &mut DrawerContent,
        cx: &mut Context<Self>,
    ) {
        let found = o
            .sessions
            .iter()
            .find(|s| s.key == key)
            .or_else(|| o.sessions.iter().flat_map(|s| s.group_rows.iter()).find(|m| m.key == key));
        let Some(s) = found.cloned() else { return };
        let is_group = !s.group_rows.is_empty();
        let device = s
            .source_device
            .as_ref()
            .filter(|d| !d.ambiguous && !d.device_id.is_empty())
            .map(|d| d.name.clone())
            .unwrap_or_default();
        c.title = s.name.clone();
        c.subtitle = [
            if s.background_review { String::new() } else { s.client_label.clone() },
            s.project_label.clone(),
            if is_group { group_badge(&s) } else { String::new() },
            device,
        ]
        .into_iter()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
        c.icon = Some(ui::client_mark(&s.client, 16., icons));
        // `.dash-drawer-back`: return to the group at its scroll position.
        if let Some((group_key, _)) = back {
            let group = o.sessions.iter().find(|g| &g.key == group_key);
            let label = group
                .map(|g| {
                    [&g.name, &g.project_label, &g.client_label]
                        .into_iter()
                        .find(|v| !v.is_empty())
                        .cloned()
                        .unwrap_or_default()
                })
                .unwrap_or_default();
            let group_key = group_key.clone();
            c.sections.push(
                div()
                    .id("dash-drawer-back")
                    .test_support()
                    .self_start()
                    .flex()
                    .items_center()
                    .gap(px(5.))
                    .max_w_full()
                    .px(px(10.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.12))
                    .bg(alpha(theme::overlay_rgb(), 0.045))
                    .text_size(ts(11.5))
                    .font_weight(FontWeight(550.))
                    .cursor_pointer()
                    .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.09)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.dashboard.drawer = Some(Drawer::session(group_key.clone()));
                        let top = this.dashboard.drawer_group_scroll;
                        this.dashboard.drawer_scroll.set_offset(top);
                        cx.notify();
                    }))
                    .child(div().truncate().child(format!("← {label}")))
                    .into_any_element(),
            );
        }
        c.sections.push(usage_summary(
            compact(s.value as f64),
            cost(s.cost, s.unpriced),
            vec![
                (
                    t("dashboard.sessions.context").to_string(),
                    s.context.as_ref().map(|r| format!("{}%", r.percent_used)),
                ),
                (
                    t("dashboard.sessions.cacheWarm").to_string(),
                    s.prompt_cache.map(|(_, _, minutes)| {
                        t_with("dashboard.sessions.cacheRemaining", &[("minutes", &minutes.to_string())]).to_string()
                    }),
                ),
            ],
        ));
        if is_group {
            if let Some(anatomy) = members_anatomy(period, &s.group_rows, s.value) {
                c.sections.push(composition(&anatomy));
            }
            c.sections.push(self.group_members(&s, cx));
            return;
        }
        // `loadSessionDrawerDetail`: local sessions only (`isRemoteSession`).
        let local = self.local_device_id().unwrap_or_default();
        let remote = match s.source_device.as_ref() {
            Some(d) if d.ambiguous => true,
            Some(d) if !d.device_id.is_empty() => local.is_empty() || d.device_id != local,
            Some(_) => true,
            None => self.sync.active(),
        };
        // Synced owners are not final until the period's session pages are
        // read (`ownershipPending`); the detail waits for them.
        let pending = self.synced_session_pages_pending(self.dashboard.period);
        if !remote
            && !pending
            && let Some(detail) = period.sessions.get(&s.key)
        {
            let anatomy = model::compute_token_anatomy(Some(AnatomyInput::from_totals(&detail.totals)));
            c.sections.push(composition(&anatomy));
        }
    }

    /// `drawerGroupMembers(session)`: one row per member (opens it, with a
    /// way back), the main session first in a subagent group.
    fn group_members(&mut self, s: &SessionRow, cx: &mut Context<Self>) -> AnyElement {
        let rows = &s.group_rows;
        let max = rows.iter().map(|r| r.value).max().unwrap_or(1).max(1);
        let model_of = |r: &SessionRow| {
            if r.model_label.is_empty() { r.latest_model.clone().unwrap_or_default() } else { r.model_label.clone() }
        };
        let common_model =
            if rows.iter().all(|r| model_of(r) == model_of(&rows[0])) { model_of(&rows[0]) } else { String::new() };
        let stamps: Vec<Option<(String, String)>> = rows.iter().map(|r| member_day_time(r.sort_time)).collect();
        let days: Vec<String> = stamps.iter().map(|d| d.as_ref().map(|d| d.0.clone()).unwrap_or_default()).collect();
        let common_day = if days.iter().all(|d| d == &days[0]) { days[0].clone() } else { String::new() };
        let accent = theme::accent();
        let mut main: Vec<AnyElement> = Vec::new();
        let mut members: Vec<AnyElement> = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            let activity = stamps[index].as_ref().map(|d| d.1.clone()).unwrap_or_else(|| "—".into());
            let title = (row.name != s.project_label && !row.name.is_empty()).then(|| row.name.clone());
            let mut meta: Vec<String> = Vec::new();
            for label in [
                if common_day.is_empty() { days[index].clone() } else { String::new() },
                if row.project_label != s.project_label { row.project_label.clone() } else { String::new() },
                if common_model.is_empty() { model_of(row) } else { String::new() },
            ] {
                if !label.is_empty() && Some(&label) != title.as_ref() && !meta.contains(&label) {
                    meta.push(label);
                }
            }
            let group_key = s.key.clone();
            let member_key = row.key.clone();
            let el = div()
                .id(("dash-drawer-member", index))
                .test_support()
                .flex()
                .items_baseline()
                .w_full()
                .min_h(px(36.))
                .py(px(6.))
                .border_t_1()
                .border_color(theme::row_divider())
                .text_size(ts(12.))
                .font_features(tabular_nums())
                .cursor_pointer()
                .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.05)))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.dashboard.drawer_group_scroll = this.dashboard.drawer_scroll.offset();
                    let next = Drawer::Session { key: member_key.clone(), back: Some((group_key.clone(), index)) };
                    this.switch_drawer(next, cx);
                }))
                .child(
                    // `.dash-member-name`
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .children(title.map(|v| div().child(v)))
                        .when(!meta.is_empty(), |el| {
                            el.child(
                                div().text_size(ts(11.)).text_color(theme::readable_muted()).child(meta.join(" · ")),
                            )
                        })
                        .child(
                            // `.dash-member-activity`
                            div()
                                .flex()
                                .items_center()
                                .gap(px(18.))
                                .text_size(ts(11.))
                                .text_color(theme::readable_muted())
                                .child(activity)
                                .child(
                                    div()
                                        .flex_1()
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(alpha(theme::overlay_rgb(), 0.06))
                                        .child(
                                            div()
                                                .h_full()
                                                .rounded_full()
                                                .w(relative(row.value as f32 / max as f32))
                                                .bg(accent),
                                        ),
                                ),
                        ),
                )
                .child(div().w(relative(0.2)).flex_none().text_right().child(compact(row.value as f64)))
                .child(
                    div()
                        .w(relative(0.24))
                        .flex_none()
                        .text_right()
                        .text_color(theme::readable_muted())
                        .child(cost(row.cost, row.unpriced)),
                )
                .into_any_element();
            if s.subagent_group && row.group_role == Some("main") {
                main.push(el);
            } else {
                members.push(el);
            }
        }
        let heading = (s.subagent_group && !members.is_empty()).then(|| {
            [
                t("sessions.subagent").to_string(),
                if s.subagent_count > 0 { s.subagent_count.to_string() } else { String::new() },
            ]
            .into_iter()
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join(" · ")
        });
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(alpha(theme::line_rgb(), 0.12))
            .pt(px(16.))
            .when(!common_model.is_empty() || !common_day.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .justify_between()
                        .items_baseline()
                        .gap(px(10.))
                        .mb(px(14.))
                        .text_size(ts(12.))
                        .font_weight(FontWeight(560.))
                        .child(div().min_w_0().child(common_model.clone()))
                        .child(
                            div()
                                .flex_none()
                                .text_size(ts(11.5))
                                .font_weight(FontWeight::NORMAL)
                                .text_color(theme::readable_muted())
                                .child(common_day.clone()),
                        ),
                )
            })
            .child(
                // `.dash-member-columns`
                div()
                    .flex()
                    .pb(px(9.))
                    .text_size(ts(11.5))
                    .text_color(theme::readable_muted())
                    .child(div().flex_1().child(t("dashboard.sessions.lastActivity")))
                    .child(div().w(relative(0.2)).flex_none().text_right().child(t("dashboard.heatmap.tokens")))
                    .child(div().w(relative(0.24)).flex_none().text_right().child(t("dashboard.hero.cost"))),
            )
            .children(main)
            .children(heading.map(|h| section_title(h).mt(px(14.))))
            .children(members)
            .into_any_element()
    }

    /// `workspaceUsageHtml(ws)`
    fn workspace_drawer(
        &mut self,
        o: &Overview,
        period: &tm_core::usage::Period,
        ws: &Workspace,
        axis: Axis,
        c: &mut DrawerContent,
        cx: &mut Context<Self>,
    ) {
        c.title = ws.name.clone();
        c.subtitle = t("dashboard.work.workspaces").to_string();
        c.icon = Some(
            svg()
                .path(crate::assets::ui_icon("views", "project-row"))
                .size(px(16.))
                .text_color(theme::text())
                .into_any_element(),
        );
        // `computeWorkspaceAnatomy(ws, sessions)`: every member of the
        // workspace, inside groups too.
        let members: Vec<&SessionRow> = o
            .sessions
            .iter()
            .flat_map(|s| if s.group_rows.is_empty() { vec![s] } else { s.group_rows.iter().collect() })
            .filter(|m| tm_core::projects::canonical_project_key(&m.project_label) == ws.key)
            .collect();
        let anatomy =
            if members.is_empty() || ws.tokens == 0 { None } else { members_anatomy(period, members, ws.tokens) };
        c.sections.push(usage_summary(
            compact(ws.tokens as f64),
            cost(ws.cost, ws.unpriced),
            vec![
                (t("dashboard.breakdown.tokenShare").to_string(), Some(share_text(ws.share))),
                (
                    t("dashboard.hero.cacheHit").to_string(),
                    anatomy.as_ref().and_then(|a| a.cache_hit_rate).map(hero_percent),
                ),
            ],
        ));
        if let Some(a) = &anatomy {
            c.sections.push(composition(a));
        }
        // `workspaceToolRows` / `workspaceModelRows`, then the remainder.
        let shares = if axis == Axis::Model { &ws.model_shares } else { &ws.tool_shares };
        let mut rows: Vec<BdRow> = shares
            .iter()
            .filter(|sh| sh.value > 0)
            .map(|sh| match (&sh.key, axis) {
                (Some(k), Axis::Model) => BdRow::new(k.clone(), sh.value, ui::model_color(k)),
                (Some(k), Axis::Client) => BdRow::new(sh.name.clone(), sh.value, ui::client_color(k)),
                (None, _) => BdRow::new(sh.name.clone(), sh.value, theme::muted()),
            })
            .collect();
        let missing = ws.tokens.saturating_sub(rows.iter().map(|r| r.tokens).sum());
        if missing > 0 {
            let key = if axis == Axis::Model { "projects.unknownModel" } else { "projects.unknownTool" };
            rows.push(BdRow::new(t(key).to_string(), missing, theme::muted()));
        }
        let switcher = ui::seg(
            "dash-workspace-axis",
            [Axis::Client, Axis::Model]
                .into_iter()
                .map(|a| {
                    let key = if a == Axis::Model { "dashboard.stack.model" } else { "dashboard.stack.client" };
                    let id = if a == Axis::Model { "dash-workspace-axis-model" } else { "dash-workspace-axis-client" };
                    SegItem::new(id, t(key), a == axis).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if let Some(Drawer::Workspace { axis, .. }) = this.dashboard.drawer.as_mut() {
                            *axis = a;
                            cx.notify();
                        }
                    }))
                })
                .collect(),
            SegSize::Sm,
        )
        .into_any_element();
        c.sections.push(self.usage_breakdown(
            "dash-drawer-ws",
            t("dashboard.breakdown.title"),
            rows,
            ws.tokens,
            Some(switcher),
            cx,
        ));
        // `workspaceDeviceRows(ws, machines)`: only when the device amounts
        // account for the whole workspace.
        let mut devices: Vec<BdRow> = o
            .machines
            .iter()
            .filter_map(|m| {
                let tokens = ws.device_tokens.get(&m.device_id).copied().unwrap_or(0);
                (tokens > 0).then(|| BdRow {
                    device_icon: Some(m.kind.icon_path().into()),
                    ..BdRow::new(m.name.clone(), tokens, theme::text())
                })
            })
            .collect();
        if devices.iter().map(|d| d.tokens).sum::<u64>() == ws.tokens {
            devices.sort_by_key(|d| std::cmp::Reverse(d.tokens));
            c.sections.push(self.usage_breakdown(
                "dash-drawer-devices",
                t("dashboard.work.devices"),
                devices,
                ws.tokens,
                None,
                cx,
            ));
        }
    }

    /// `machineUsageHtml(m)`
    fn machine_drawer(&mut self, o: &Overview, id: &str, c: &mut DrawerContent, cx: &mut Context<Self>) {
        let Some(m) = o.machines.iter().find(|m| m.device_id == id) else { return };
        c.title = m.name.clone();
        c.subtitle = if m.platform_label.is_empty() { m.device_id.clone() } else { m.platform_label.clone() };
        c.icon = Some(svg().path(m.kind.icon_path()).size(px(16.)).text_color(theme::text()).into_any_element());
        // `liveTokPerSec` from the Dashboard's per-device live readings.
        let live = self
            .desktop_live_rates(chrono::Utc::now().timestamp_millis())
            .dashboard
            .devices
            .get(&m.device_id)
            .and_then(|r| r.sample.as_ref())
            .filter(|s| !s.idle)
            .map(|s| s.speed)
            .unwrap_or(0.);
        c.sections.push(usage_summary(
            m.accounting.value(compact(m.tokens as f64)),
            m.accounting.value(cost(m.cost, m.period.unpriced_tokens)),
            vec![
                (t("dashboard.work.sessions").to_string(), Some(m.session_count.to_string())),
                if live > 0. {
                    (t("dashboard.hero.liveRate").to_string(), Some(format!("{} tok/s", live.round())))
                } else {
                    (t("dashboard.work.running").to_string(), Some(m.active_sessions.to_string()))
                },
            ],
        ));
        if m.accounting == super::work::Accounting::Unavailable {
            return;
        }
        let p = &m.period;
        if p.total_tokens == m.tokens && p.has_token_components() {
            let anatomy = model::compute_token_anatomy(Some(AnatomyInput {
                total: p.total_tokens,
                cache_read: p.cache_read_tokens,
                cache_write: p.cache_write_tokens,
                output: p.output_tokens,
                unclassified: p.unclassified_tokens,
                input: p.input_tokens,
            }));
            if anatomy.total_tokens > anatomy.unclassified {
                c.sections.push(composition(&anatomy));
            }
        }
        // `buildToolRows(period, [], m.tokens)`
        let tools = model::build_tool_rows(&super::work::device_period(p), m.tokens)
            .into_iter()
            .filter(|r| r.tokens > 0)
            .map(|r| BdRow::new(r.label.clone(), r.tokens, ui::client_color(&r.id)))
            .collect();
        c.sections.push(self.usage_breakdown(
            "dash-drawer-tools",
            t("dashboard.stack.client"),
            tools,
            m.tokens,
            None,
            cx,
        ));
    }

    /// The `day` branch of `openDrawer`: a stat grid and the day's split.
    fn day_drawer(&mut self, date: &str, axis: Axis, c: &mut DrawerContent) {
        c.title = long_date(date);
        c.subtitle = date.to_string();
        let Some(day) = self.trends.history.as_ref().and_then(|h| h.daily.iter().find(|d| d.date == date)).cloned()
        else {
            return;
        };
        c.sections.push(stat_grid(vec![
            (t("dashboard.hero.tokens").to_string(), compact(day.tokens as f64)),
            (t("dashboard.hero.cost").to_string(), cost(day.cost, day.unpriced)),
        ]));
        let mut rows: Vec<(String, u64, Rgba)> = model::trend_series_map(&day, axis)
            .into_iter()
            .map(|(id, b)| {
                if axis == Axis::Model {
                    (id.clone(), b.tokens, ui::model_color(&id))
                } else {
                    (model::client_label(&id), b.tokens, ui::client_color(&id))
                }
            })
            .filter(|r| r.1 > 0)
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        if rows.is_empty() {
            return;
        }
        let title = t(if axis == Axis::Model { "dashboard.stack.model" } else { "dashboard.stack.client" });
        c.sections.push(
            div()
                .flex()
                .flex_col()
                .child(section_title(title.to_string()))
                .children(rows.into_iter().map(|(label, tokens, color)| {
                    let share = if day.tokens > 0 { tokens as f32 / day.tokens as f32 } else { 0. };
                    bd_row_content(label, None, ui::display_color(color), share, compact(tokens as f64), String::new())
                        .min_h(px(29.))
                }))
                .into_any_element(),
        );
    }

    /// `drawerUsageBreakdown(key, rows, total, { workspaceAxis, relatedKind })`
    fn usage_breakdown(
        &mut self,
        id: &'static str,
        title: SharedString,
        rows: Vec<BdRow>,
        total: u64,
        switcher: Option<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if rows.is_empty() || total == 0 {
            return div().into_any_element();
        }
        let items = rows
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let share = row.tokens as f32 / total as f32;
                let linkable = row.open.is_some();
                // Linked rows carry no swatch; device rows show their kind.
                let icon = if linkable {
                    None
                } else if let Some(path) = row.device_icon.clone() {
                    Some(
                        svg()
                            .path(path)
                            .size(px(13.))
                            .flex_none()
                            .text_color(theme::text())
                            .opacity(0.82)
                            .into_any_element(),
                    )
                } else {
                    Some(ui::swatch(ui::display_color(row.color)).into_any_element())
                };
                let bar = if row.device_icon.is_some() { theme::text() } else { ui::display_color(row.color) };
                let content =
                    bd_row_content(row.label, icon, bar, share, compact(row.tokens as f64), share_text(share as f64));
                match row.open {
                    Some(next) => content
                        .id((id, i))
                        .test_support()
                        .mx(px(-7.))
                        .px(px(7.))
                        .min_h(px(31.))
                        .rounded(px(7.))
                        .cursor_pointer()
                        .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.06)))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.switch_drawer(next.clone(), cx)))
                        .into_any_element(),
                    None => content.min_h(px(31.)).into_any_element(),
                }
            })
            .collect();
        related_section(title, switcher, items)
    }
}

/// One `.dash-bd-row`: name, share bar, value and share.
fn bd_row_content(label: String, icon: Option<AnyElement>, bar: Rgba, share: f32, value: String, pct: String) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .text_size(ts(12.))
        .child(
            div()
                .flex_grow(1.)
                .flex_basis(relative(0.))
                .flex_shrink(1.)
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(7.))
                .children(icon)
                .child(div().truncate().child(label)),
        )
        .child(
            div()
                .w(relative(0.26))
                .min_w(px(32.))
                .h(px(5.))
                .rounded_full()
                .bg(alpha(theme::overlay_rgb(), 0.06))
                .child(div().h_full().w(relative(share.clamp(0., 1.))).rounded_full().bg(bar)),
        )
        .child(div().w(px(58.)).flex_none().text_right().font_features(tabular_nums()).opacity(0.88).child(value))
        .child(div().w(px(44.)).flex_none().text_right().font_features(tabular_nums()).opacity(0.56).child(pct))
}

/// `drawerRelatedSection(key, body, switcher)`
fn related_section(title: SharedString, switcher: Option<AnyElement>, body: Vec<AnyElement>) -> AnyElement {
    if body.is_empty() {
        return div().into_any_element();
    }
    div()
        .flex()
        .flex_col()
        .border_t_1()
        .border_color(alpha(theme::line_rgb(), 0.12))
        .pt(px(16.))
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .flex_wrap()
                .gap(px(6.))
                .mb(px(6.))
                .child(section_title(title.to_string()).mb(px(0.)))
                .children(switcher),
        )
        .children(body)
        .into_any_element()
}

/// `drawerStatGrid(pairs)`
fn stat_grid(pairs: Vec<(String, String)>) -> AnyElement {
    div()
        .flex()
        .gap(px(10.))
        .children(pairs.into_iter().map(|(k, v)| {
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(3.))
                .px(px(10.))
                .py(px(8.))
                .rounded(px(9.))
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.1))
                .bg(alpha(theme::overlay_rgb(), 0.035))
                .child(div().text_size(ts(10.)).text_color(theme::readable_muted()).child(k.to_uppercase()))
                .child(div().text_size(ts(15.)).font_weight(FontWeight(650.)).font_features(tabular_nums()).child(v))
        }))
        .into_any_element()
}

/// `drawerUsageSummary(tokens, cost, details)`: two totals, then the
/// details that have a value.
fn usage_summary(tokens: String, cost_text: String, details: Vec<(String, Option<String>)>) -> AnyElement {
    let cell = |icon: &str, label: SharedString, value: String, first: bool| {
        let long = value.chars().count() > 10;
        // `costHtml`: the currency prefix in a smaller muted run.
        let split = value.find(|ch: char| ch.is_ascii_digit() || ch == '-').filter(|i| *i > 0);
        let strong = match split {
            Some(i) => div()
                .flex()
                .items_baseline()
                .child(
                    div()
                        .mr(px(3.))
                        .text_size(ts(if long { 12. } else { 16. }))
                        .text_color(theme::readable_muted())
                        .child(value[..i].to_string()),
                )
                .child(value[i..].to_string()),
            None => div().child(value),
        };
        div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(7.))
            .when(!first, |el| el.pl(px(16.)).border_l_1().border_color(alpha(theme::line_rgb(), 0.12)))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(ts(12.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(theme::readable_muted())
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("views", icon))
                            .size(px(14.))
                            .opacity(0.85)
                            .text_color(theme::readable_muted()),
                    )
                    .child(label),
            )
            .child(
                strong
                    .text_size(ts(if long { 17. } else { 23. }))
                    .font_weight(FontWeight(620.))
                    .font_features(tabular_nums())
                    .line_height(relative(1.17)),
            )
    };
    let details: Vec<(String, String)> = details.into_iter().filter_map(|(k, v)| v.map(|v| (k, v))).collect();
    let only = details.len() == 1;
    div()
        .flex()
        .flex_col()
        .px(px(16.))
        .pt(px(15.))
        .pb(px(14.))
        .rounded(px(13.))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.12))
        .bg(alpha(theme::overlay_rgb(), 0.048))
        .font_features(tabular_nums())
        .child(div().flex().child(cell("tool", t("dashboard.heatmap.tokens"), tokens, true)).child(cell(
            "limits",
            t("dashboard.hero.cost"),
            cost_text,
            false,
        )))
        .when(!details.is_empty(), |el| {
            el.child(
                div()
                    .flex()
                    .mt(px(14.))
                    .pt(px(11.))
                    .border_t_1()
                    .border_color(alpha(theme::line_rgb(), 0.12))
                    .children(details.into_iter().enumerate().map(|(i, (k, v))| {
                        div()
                            .when(!only, |el| el.flex_1())
                            .min_w_0()
                            .flex()
                            .flex_wrap()
                            .items_baseline()
                            .gap_x(px(8.))
                            .gap_y(px(3.))
                            .when(i > 0, |el| el.pl(px(16.)))
                            .text_size(ts(11.5))
                            .text_color(theme::readable_muted())
                            .child(k)
                            .child(
                                div()
                                    .text_size(ts(12.))
                                    .font_weight(FontWeight(590.))
                                    .text_color(theme::text())
                                    .child(v),
                            )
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
        .child(section_title(t("dashboard.anatomy.title").to_string()))
        .child(
            div()
                .flex()
                .w_full()
                .h(px(6.5))
                .mt(px(6.))
                .mb(px(10.))
                .gap(px(2.))
                .rounded_full()
                .overflow_hidden()
                .children(anatomy.segments.iter().map(|s| {
                    div()
                        .h_full()
                        .min_w(px(3.))
                        .rounded(px(2.))
                        .flex_basis(relative(s.tokens as f32 / total))
                        .flex_grow(1.)
                        .bg(token_kind_color(s.key))
                })),
        )
        .children(anatomy.segments.iter().map(|s| {
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .min_h(px(29.))
                .text_size(ts(12.))
                .child(
                    div()
                        .flex_1()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(ui::swatch(token_kind_color(s.key)))
                        .child(t(s.label_key)),
                )
                .child(
                    div().font_features(tabular_nums()).font_weight(FontWeight(530.)).child(compact(s.tokens as f64)),
                )
                .child(
                    div()
                        .w(px(45.))
                        .text_right()
                        .text_size(ts(11.5))
                        .font_features(tabular_nums())
                        .text_color(theme::readable_muted())
                        .child(format!("{:.1}%", s.share * 100.)),
                )
        }))
        .into_any_element()
}

/// `.dash-drawer-section-title`
fn section_title(text: String) -> Div {
    div()
        .text_size(ts(10.5))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::readable_muted())
        .mb(px(6.))
        .child(text.to_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(key: &str, client: &str, value: u64, models: &[(&str, u64)]) -> SessionRow {
        SessionRow {
            key: key.into(),
            client: client.into(),
            value,
            model_tokens: models.iter().map(|(m, t)| (m.to_string(), *t)).collect(),
            ..Default::default()
        }
    }

    #[::core::prelude::v1::test]
    fn attributed_tokens_sum_group_members() {
        let mut group = row("g", "claude", 30, &[]);
        group.group_rows = vec![row("a", "claude", 10, &[("m1", 10)]), row("b", "codex", 20, &[("m1", 5), ("m2", 15)])];
        assert_eq!(attributed_tokens(&group, Axis::Client, "claude"), 10);
        assert_eq!(attributed_tokens(&group, Axis::Model, "m1"), 15);
        assert_eq!(attributed_tokens(&row("c", "codex", 7, &[]), Axis::Client, "codex"), 7);
    }

    #[::core::prelude::v1::test]
    fn members_anatomy_requires_matching_totals() {
        let mut period = tm_core::usage::Period::default();
        let s = tm_core::usage::Session {
            totals: tm_core::usage::Totals { tokens: 100, cache_read: 60, output: 10, ..Default::default() },
            ..Default::default()
        };
        period.sessions.insert("a".into(), s);
        let a = row("a", "claude", 100, &[]);
        let anatomy = members_anatomy(&period, [&a], 100).expect("anatomy");
        assert_eq!(anatomy.cache_read, 60);
        assert!(members_anatomy(&period, [&a], 120).is_none());
        let missing = row("b", "claude", 5, &[]);
        assert!(members_anatomy(&period, [&a, &missing], 105).is_none());
    }

    #[::core::prelude::v1::test]
    fn hero_percent_rounds() {
        assert_eq!(hero_percent(0.004), "<1%");
        assert_eq!(hero_percent(0.926), "93%");
    }
}
