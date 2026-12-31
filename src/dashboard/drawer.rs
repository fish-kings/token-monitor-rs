//! The drawer's body (`openDrawer` in `dashboard.js`): attribution
//! (`renderAttributionDrawer`), usage (`renderUsageDrawer`: workspaces and
//! machines), sessions (group members and their way back; subagents in a
//! folder under their main session, as on its page) and days, with the
//! in-drawer switchers (related rows, related sessions, group members, the
//! workspace axis) of the `els.drawerBody` click handlers.

use std::collections::{BTreeMap, BTreeSet};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::sessions::{SessionRow, TooltipEntry, model_label_from, model_tooltip_entries, name_by_project_or_id};

use super::context_window::{ContextWindow, pending_section};
use super::model::{self, AnatomyInput, Axis};
use super::overview::token_kind_color;
use super::ui::{self, SegItem, SegSize};
use super::work::{Overview, Workspace, share_text};
use super::{Drawer, compact, cost, long_date};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;
use crate::views::session_links::{LINE, models, session_heading, text_with_models, wrapped_with_models};
use crate::views::sessions::merge_subagent_rows;

/// What the drawer head and body show.
pub(super) struct DrawerContent {
    pub title: AnyElement,
    pub subtitle: AnyElement,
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

/// The key a session goes by in `Period.sessions`.
fn session_key(s: &tm_core::usage::Session) -> String {
    format!("{}:{}", s.client, s.session_id)
}

/// The list's row for `key`; a session that got subagents meanwhile is the
/// main one of its group.
fn top_row<'a>(sessions: &'a [SessionRow], key: &str) -> Option<&'a SessionRow> {
    let main = |s: &&SessionRow| s.folder_main().is_some_and(|m| m.key == key);
    sessions.iter().find(|s| s.key == key).or_else(|| sessions.iter().find(main))
}

/// The session whose transcript lists the subagents of a list row.
fn main_session(top: &SessionRow) -> Option<&SessionRow> {
    if top.group_rows.is_empty() { Some(top) } else { top.folder_main() }
}

/// A session with subagents, row by row. The rows add up to the total above
/// them, so what is counted inside the main session is taken out of its row.
#[derive(Default)]
struct Tree {
    /// What the main session used itself; a group can have several.
    mains: Vec<SessionRow>,
    /// Newest first.
    subagents: Vec<SessionRow>,
}

impl Tree {
    /// The tree of `s`: the list row `top`, or the main session in its group.
    /// `nested` are the subagents counted inside that main session. Without
    /// any subagents a single session has no rows.
    fn of(s: &SessionRow, top: &SessionRow, mut nested: Vec<SessionRow>) -> Self {
        // One the accounting has since listed is no longer inside.
        nested.retain(|n| top.group_rows.iter().all(|r| r.key != n.key));
        let role = |role: &'static str| s.group_rows.iter().filter(move |r| r.group_role == Some(role));
        let mains = if !s.group_rows.is_empty() {
            let holder = s.folder_main().map(|m| &m.key);
            role("main").map(|r| if Some(&r.key) == holder { without(r, &nested) } else { r.clone() }).collect()
        } else if nested.is_empty() {
            Vec::new()
        } else {
            vec![SessionRow { name: t("sessions.mainSession").to_string(), ..without(s, &nested) }]
        };
        Tree { mains, subagents: merge_subagent_rows(role("subagent").cloned().collect(), nested) }
    }

    fn rows(&self) -> impl Iterator<Item = &SessionRow> {
        self.mains.iter().chain(&self.subagents)
    }

    /// How many subagents `s` has: the folder's, once the transcript was
    /// `read`. Until then the folder can lack some, and the list's count holds.
    fn badge(&self, s: &SessionRow, read: bool) -> String {
        match self.subagents.len() {
            count if read && count > 0 => {
                t_with("sessions.subagentCount", &[("count", &count.to_string())]).to_string()
            }
            _ => group_badge(s),
        }
    }
}

/// `row` less what `nested` used inside it, models too. A running session's
/// transcript can be ahead of the last scan, so nothing goes below zero.
fn without(row: &SessionRow, nested: &[SessionRow]) -> SessionRow {
    if nested.is_empty() {
        return row.clone();
    }
    let value = row.value.saturating_sub(nested.iter().map(|n| n.value).sum());
    let mut model_tokens = row.model_tokens.clone();
    for (model, tokens) in nested.iter().flat_map(|n| &n.model_tokens) {
        if let Some(left) = model_tokens.get_mut(model) {
            *left = left.saturating_sub(*tokens);
        }
    }
    let latest = row.latest_model.as_deref();
    SessionRow {
        value,
        model_label: model_label_from(&model_tokens, latest),
        model_tooltip: model_tooltip_entries(&model_tokens, value, latest),
        model_tokens,
        cost: (row.cost - nested.iter().map(|n| n.cost).sum::<f64>()).max(0.),
        unpriced: row.unpriced.saturating_sub(nested.iter().map(|n| n.unpriced).sum()),
        ..row.clone()
    }
}

/// What a group's members have in common, said once above them.
#[derive(Default)]
struct Shared {
    project: String,
    model: String,
    /// Every model behind `model`, for all of the members.
    models: Vec<TooltipEntry>,
    day: String,
}

/// The model and the day of a member.
fn member_facts(row: &SessionRow) -> (String, Option<(String, String)>) {
    let model =
        if row.model_label.is_empty() { row.latest_model.clone().unwrap_or_default() } else { row.model_label.clone() };
    (model, member_day_time(row.sort_time))
}

/// Whether the labels of `a` and `b` stand for the same models: "opus +1"
/// can have another one behind it.
fn same_models(a: &SessionRow, b: &SessionRow) -> bool {
    let used = |row: &SessionRow| -> Vec<String> {
        row.model_tokens.iter().filter(|(_, t)| **t > 0).map(|(m, _)| m.clone()).collect()
    };
    member_facts(a).0 == member_facts(b).0 && used(a) == used(b)
}

/// The models of a group whose own row names none, such as the background
/// reviews: those of its members together.
fn members_models(rows: &[SessionRow]) -> Vec<TooltipEntry> {
    let mut tokens: BTreeMap<String, u64> = BTreeMap::new();
    for (model, n) in rows.iter().flat_map(|r| &r.model_tokens) {
        *tokens.entry(model.clone()).or_default() += n;
    }
    let latest = rows.first().and_then(|r| r.latest_model.as_deref());
    let latest = latest.filter(|l| rows.iter().all(|r| r.latest_model.as_deref() == Some(l)));
    model_tooltip_entries(&tokens, rows.iter().map(|r| r.value).sum(), latest)
}

impl Shared {
    /// What `rows`, the members of `s`, share.
    fn of<'a>(s: &SessionRow, rows: impl IntoIterator<Item = &'a SessionRow>) -> Self {
        let rows: Vec<&SessionRow> = rows.into_iter().collect();
        let day = |row: &SessionRow| member_facts(row).1.map(|(day, _)| day).unwrap_or_default();
        let Some(first) = rows.first() else {
            return Shared { project: s.project_label.clone(), ..Default::default() };
        };
        let model = if rows.iter().all(|r| same_models(r, first)) { member_facts(first).0 } else { String::new() };
        let models = if s.model_tooltip.is_empty() { members_models(&s.group_rows) } else { s.model_tooltip.clone() };
        let first_day = day(first);
        let day = if rows.iter().all(|r| day(r) == first_day) { first_day } else { String::new() };
        Shared { project: s.project_label.clone(), model, models, day }
    }

    /// What `row` says beside its title: the day, project and model it does
    /// not share.
    fn differs(&self, row: &SessionRow, title: Option<&str>) -> Vec<String> {
        let (model, at) = member_facts(row);
        let day = at.map(|(day, _)| day).unwrap_or_default();
        let mut out: Vec<String> = Vec::new();
        for (label, shared) in [(day, &self.day), (row.project_label.clone(), &self.project), (model, &self.model)] {
            if !label.is_empty() && label != *shared && Some(label.as_str()) != title && !out.contains(&label) {
                out.push(label);
            }
        }
        out
    }

    fn head(&self) -> Option<Div> {
        (!self.model.is_empty() || !self.day.is_empty()).then(|| {
            div()
                .flex()
                .justify_between()
                .items_baseline()
                .gap(px(10.))
                .mb(px(14.))
                .text_size(ts(12.))
                .font_weight(FontWeight(560.))
                .child(div().min_w_0().child(models("dash-drawer-shared-models".into(), &self.model, &self.models)))
                .child(
                    div()
                        .flex_none()
                        .text_size(ts(11.5))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(theme::readable_muted())
                        .child(self.day.clone()),
                )
        })
    }
}

/// The widths of a member list's two number columns.
#[derive(Clone, Copy)]
struct Columns {
    tokens: DefiniteLength,
    cost: DefiniteLength,
}

impl Columns {
    /// `.dash-member-columns`
    fn head(self) -> Div {
        div()
            .flex()
            .pb(px(9.))
            .text_size(ts(11.5))
            .text_color(theme::readable_muted())
            .child(div().flex_1().child(t("dashboard.sessions.lastActivity")))
            .child(self.tokens_cell(t("dashboard.heatmap.tokens").to_string()))
            .child(self.cost_cell(t("dashboard.hero.cost").to_string()))
    }

    fn tokens_cell(self, text: String) -> Div {
        div().w(self.tokens).flex_none().text_right().child(text)
    }

    fn cost_cell(self, text: String) -> Div {
        div().w(self.cost).flex_none().text_right().text_color(theme::readable_muted()).child(text)
    }
}

/// The way back to the row a member was opened from. A main session with its
/// own rows is itself a member: from there it goes on to the group.
fn back_button(top: Option<&SessionRow>, group: String, cx: &mut Context<TokenMonitor>) -> AnyElement {
    let label = top
        .and_then(|g| [&g.name, &g.project_label, &g.client_label].into_iter().find(|v| !v.is_empty()).cloned())
        .unwrap_or_default();
    let next = top.and_then(|top| Some((top.key.clone(), top.group_rows.iter().position(|r| r.key == group)?)));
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
            this.dashboard.drawer = Some(Drawer::Session { key: group.clone(), back: next.clone() });
            let offset = this.dashboard.drawer_group_scroll;
            this.dashboard.drawer_scroll.set_offset(offset);
            cx.notify();
        }))
        .child(div().truncate().child(match top {
            Some(top) => text_with_models("dash-drawer-back-models".into(), &format!("← {label}"), top),
            None => format!("← {label}").into_any_element(),
        }))
        .into_any_element()
}

/// The section a member list is.
fn member_section() -> Div {
    div().flex().flex_col().border_t_1().border_color(alpha(theme::line_rgb(), 0.12)).pt(px(16.))
}

/// One member: opens it, with a way back to `group`. The row of `group`
/// itself opens nothing: the drawer shows it already.
fn member_row(
    index: usize,
    row: &SessionRow,
    max: u64,
    shared: &Shared,
    columns: Columns,
    group: &str,
    cx: &mut Context<TokenMonitor>,
) -> AnyElement {
    let activity = member_facts(row).1.map(|(_, time)| time).unwrap_or_else(|| "—".into());
    let title = (row.name != shared.project && !row.name.is_empty()).then(|| row.name.clone());
    let meta = shared.differs(row, title.as_deref());
    let group_key = group.to_string();
    let member_key = row.key.clone();
    div()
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
        .when(row.key != group, |el| {
            el.cursor_pointer().hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.05))).on_click(cx.listener(
                move |this, _: &ClickEvent, _, cx| {
                    this.dashboard.drawer_group_scroll = this.dashboard.drawer_scroll.offset();
                    let next = Drawer::Session { key: member_key.clone(), back: Some((group_key.clone(), index)) };
                    this.switch_drawer(next, cx);
                },
            ))
        })
        .child(
            // `.dash-member-name`
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .children(title.map(|v| {
                    let id = format!("dash-drawer-member-{index}-title-models");
                    div().child(wrapped_with_models(id, &v, row))
                }))
                .when(!meta.is_empty(), |el| {
                    let id = format!("dash-drawer-member-{index}-models");
                    let meta = wrapped_with_models(id, &meta.join(" · "), row);
                    el.child(div().text_size(ts(11.)).text_color(theme::readable_muted()).child(meta))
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
                            div().flex_1().h(px(4.)).rounded_full().bg(alpha(theme::overlay_rgb(), 0.06)).child(
                                div()
                                    .h_full()
                                    .rounded_full()
                                    .w(relative(row.value as f32 / max as f32))
                                    .bg(theme::accent()),
                            ),
                        ),
                ),
        )
        .child(columns.tokens_cell(compact(row.value as f64)))
        .child(columns.cost_cell(cost(row.cost, row.unpriced)))
        .into_any_element()
}

/// The subagents folder's row: how many, when the last one was active, and
/// what they used together.
fn folder_head(rows: &[SessionRow], open: bool, columns: Columns) -> ui::IconButton {
    let icon = |group: &str, name: &str| {
        svg()
            .path(crate::assets::ui_icon(group, name))
            .size(px(12.))
            .mt(px(3.))
            .flex_none()
            .text_color(theme::readable_muted())
    };
    let latest = rows.first().map(|r| r.activity_time.clone()).unwrap_or_default();
    div()
        .id("dash-drawer-subagents")
        .test_support()
        .flex()
        .items_start()
        .w_full()
        .min_h(px(36.))
        .py(px(6.))
        .border_t_1()
        .border_color(theme::row_divider())
        .text_size(ts(12.))
        .font_features(tabular_nums())
        .cursor_pointer()
        .hover(|st| st.bg(alpha(theme::overlay_rgb(), 0.05)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .items_start()
                .gap(px(7.))
                .child(
                    icon("actions", "chevron-down")
                        .when(!open, |el| el.with_transformation(Transformation::rotate(percentage(0.75)))),
                )
                .child(icon("views", "project-row"))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(div().truncate().child(format!("{} · {}", t("sessions.subagent"), rows.len())))
                        .child(div().text_size(ts(11.)).text_color(theme::readable_muted()).child(latest)),
                ),
        )
        .child(columns.tokens_cell(compact(rows.iter().map(|r| r.value).sum::<u64>() as f64)))
        .child(columns.cost_cell(cost(rows.iter().map(|r| r.cost).sum(), rows.iter().map(|r| r.unpriced).sum())))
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
        let mut c = DrawerContent {
            title: Empty.into_any_element(),
            subtitle: Empty.into_any_element(),
            icon: None,
            sections: Vec::new(),
        };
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
        c.title = item.label.clone().into_any_element();
        c.subtitle =
            t(if axis == Axis::Client { "dashboard.stack.client" } else { "dashboard.stack.model" }).into_any_element();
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
                        .child(div().flex_1().min_w_0().truncate().child(text_with_models(
                            format!("dash-related-session-{i}-models"),
                            &s.name,
                            s,
                        )))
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
        let listed = match back {
            None => top_row(&o.sessions, key),
            Some(_) => o.sessions.iter().find(|s| s.key == key),
        };
        let listed = listed.or_else(|| o.sessions.iter().flat_map(|s| &s.group_rows).find(|m| m.key == key));
        // The row the drawer was opened from, and the main session its
        // subagents belong to: the one whose transcript lists them.
        let top = back.map_or(listed, |(from, _)| top_row(&o.sessions, from));
        let main = top.and_then(main_session);
        if let Some(main) = main
            && let Some(session) = period.sessions.get(&main.key)
            && self.drawer_session_local(main)
        {
            self.read_drawer_session(main, session, period, cx);
        }
        let nested = main.map(|main| self.nested_rows(main)).unwrap_or_default();
        // `.dash-drawer-back`: return to the group at its scroll position.
        if let Some((group_key, _)) = back {
            c.sections.push(back_button(top, group_key.clone(), cx));
        }
        let Some(s) = listed.or_else(|| nested.iter().find(|r| r.key == key)).cloned() else { return };
        let main_key = main.map_or("", |m| m.key.as_str());
        self.dashboard.drawer_reads.keep(main_key, &s.key);
        let is_group = !s.group_rows.is_empty();
        let tree = top
            .filter(|_| back.is_none() || s.key == main_key)
            .map(|top| Tree::of(&s, top, nested))
            .unwrap_or_default();
        let device = s
            .source_device
            .as_ref()
            .filter(|d| !d.ambiguous && !d.device_id.is_empty())
            .map(|d| d.name.clone())
            .unwrap_or_default();
        c.title = text_with_models("dash-drawer-title-models".into(), &s.name, &s);
        let known = |mut parts: Vec<String>| {
            parts.retain(|p| !p.is_empty());
            parts
        };
        let client = if s.background_review { String::new() } else { s.client_label.clone() };
        let members = tree.badge(&s, self.dashboard.drawer_reads.subagents_read(main_key));
        let folder = self.session_folder("dash-drawer-session", &s, cx);
        let id = self.session_id("dash-drawer-session", &s, cx);
        c.subtitle = session_heading(ts(11. * LINE), known(vec![client]), folder, known(vec![members, device]), id)
            .into_any_element();
        c.icon = Some(ui::client_mark(&s.client, 16., icons));
        // The session's own usage: a member's is in the period, or in the
        // transcript of the main session it is counted inside.
        let session = if is_group || !self.drawer_session_local(&s) {
            None
        } else {
            let nested = self.dashboard.drawer_reads.subagents(main_key);
            period.sessions.get(&s.key).or_else(|| nested.iter().find(|n| session_key(n) == s.key)).cloned()
        };
        if let Some(session) = &session {
            self.read_drawer_session(&s, session, period, cx);
        }
        // A session with subagents shows the main one's window; the other
        // groups have none.
        let window_key = if is_group { main_key } else { &s.key };
        let reading = self.dashboard.drawer_reads.context_pending(window_key);
        let window = (!is_group || s.subagent_group)
            .then(|| {
                let read = self.dashboard.drawer_reads.context(window_key);
                ContextWindow::of(read, s.context.or(s.context_snapshot))
            })
            .flatten();
        c.sections.push(usage_summary(
            compact(s.value as f64),
            cost(s.cost, s.unpriced),
            vec![
                (
                    t("dashboard.sessions.context").to_string(),
                    s.context.as_ref().map(|r| {
                        let read = window.as_ref().and_then(ContextWindow::percent_used);
                        format!("{}%", read.unwrap_or(r.percent_used))
                    }),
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
        } else if let Some(session) = &session {
            // `loadSessionDrawerDetail`: local sessions only.
            let anatomy = model::compute_token_anatomy(Some(AnatomyInput::from_totals(&session.totals)));
            c.sections.push(composition(&anatomy));
        }
        c.sections.extend(match pending_section(&s.client).filter(|_| reading) {
            None => window.map(|w| w.section()),
            pending => pending,
        });
        if s.subagent_group || !tree.subagents.is_empty() {
            c.sections.push(self.subagent_tree(&s, tree, cx));
        } else if is_group {
            c.sections.push(self.group_members(&s, cx));
        }
    }

    /// The subagents counted inside `main`, as far as its transcript is read.
    /// No period lists them, so they take what the scan knows of `main`.
    fn nested_rows(&self, main: &SessionRow) -> Vec<SessionRow> {
        let nested = self.dashboard.drawer_reads.subagents(&main.key);
        let mut rows: Vec<SessionRow> = self
            .nested_subagent_rows(nested, false)
            .into_iter()
            .map(|row| SessionRow {
                subagent: true,
                project_label: main.project_label.clone(),
                project_path: self.session_path(main).to_string(),
                source_device: main.source_device.clone(),
                ..row
            })
            .collect();
        if !self.settings.home.session_titles_enabled {
            name_by_project_or_id(&mut rows, usize::MAX);
        }
        rows
    }

    /// `drawerGroupMembers(session)`: one row per member (opens it, with a
    /// way back).
    fn group_members(&mut self, s: &SessionRow, cx: &mut Context<Self>) -> AnyElement {
        let rows = &s.group_rows;
        let max = rows.iter().map(|r| r.value).max().unwrap_or(1).max(1);
        let shared = Shared::of(s, &s.group_rows);
        let columns = Columns { tokens: relative(0.2), cost: relative(0.24) };
        member_section()
            .children(shared.head())
            .child(columns.head())
            .children(rows.iter().enumerate().map(|(i, row)| member_row(i, row, max, &shared, columns, &s.key, cx)))
            .into_any_element()
    }

    /// A session with subagents: the main session, then a folder of them,
    /// folded until it is clicked.
    fn subagent_tree(&mut self, s: &SessionRow, tree: Tree, cx: &mut Context<Self>) -> AnyElement {
        let shared = if s.group_rows.is_empty() { Shared::of(s, tree.rows()) } else { Shared::of(s, &s.group_rows) };
        // The folder indents its rows, so the columns keep a fixed width.
        let columns = Columns { tokens: ts(75.).into(), cost: ts(90.).into() };
        let max = tree.rows().map(|r| r.value).max().unwrap_or(1).max(1);
        let Tree { mains, subagents } = tree;
        let first = mains.len();
        let main_rows: Vec<AnyElement> =
            mains.iter().enumerate().map(|(i, row)| member_row(i, row, max, &shared, columns, &s.key, cx)).collect();
        let folder = (!subagents.is_empty()).then(|| {
            let folder_key = main_session(s).map_or(&s.key, |m| &m.key).clone();
            let open = self.dashboard.drawer_reads.folder_open(&folder_key);
            let max = subagents.iter().map(|r| r.value).max().unwrap_or(1).max(1);
            let head =
                folder_head(&subagents, open, columns).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.dashboard.drawer_reads.toggle_folder(&folder_key);
                    cx.notify();
                }));
            div().flex().flex_col().child(head).when(open, |el| {
                el.child(
                    // Laid out like the folder on the session's own page.
                    div()
                        .flex()
                        .flex_col()
                        .mb(px(6.))
                        .ml(px(5.))
                        .pl(px(14.))
                        .border_l_2()
                        .border_color(alpha(theme::overlay_rgb(), 0.08))
                        .children(
                            subagents
                                .iter()
                                .enumerate()
                                .map(|(i, row)| member_row(first + i, row, max, &shared, columns, &s.key, cx)),
                        ),
                )
            })
        });
        member_section()
            .children(shared.head())
            .child(columns.head())
            .children(main_rows)
            .children(folder)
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
        c.title = ws.name.clone().into_any_element();
        c.subtitle = t("dashboard.work.workspaces").into_any_element();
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
                (None, Axis::Model) => BdRow::new(sh.name.clone(), sh.value, theme::muted()),
                // `accordionRows`: the project's own colour.
                (None, Axis::Client) => BdRow::new(sh.name.clone(), sh.value, rgb(0x73bdf5)),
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
        c.title = m.name.clone().into_any_element();
        c.subtitle =
            if m.platform_label.is_empty() { m.device_id.clone() } else { m.platform_label.clone() }.into_any_element();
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
        if p.total_tokens == m.tokens
            && let Some(input) = super::work::device_anatomy(p)
        {
            let anatomy = model::compute_token_anatomy(Some(input));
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
        c.title = long_date(date).into_any_element();
        c.subtitle = date.to_string().into_any_element();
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

/// One part of a whole: its bar segment and its legend line.
pub(super) struct CompositionItem {
    pub label: SharedString,
    pub color: Rgba,
    /// The edge of a part too pale to stand out.
    pub outline: Option<Rgba>,
    /// `None` while it is still read.
    pub tokens: Option<u64>,
    pub share: String,
}

/// `drawerTokenComposition(segments)`
fn composition(anatomy: &model::Anatomy) -> AnyElement {
    if anatomy.segments.is_empty() {
        return div().into_any_element();
    }
    let items = anatomy
        .segments
        .iter()
        .map(|s| CompositionItem {
            label: t(s.label_key),
            color: token_kind_color(s.key),
            outline: None,
            tokens: Some(s.tokens),
            share: format!("{:.1}%", s.share * 100.),
        })
        .collect();
    composition_section(section_title(t("dashboard.anatomy.title").to_string()), items)
}

/// `head`, one bar of every item and a legend line each. A part keeps a
/// visible sliver of the bar however small it is.
pub(super) fn composition_section(head: Div, items: Vec<CompositionItem>) -> AnyElement {
    let total: f32 = items.iter().filter_map(|s| s.tokens).map(|n| n as f32).sum::<f32>().max(1.);
    let pending = items.iter().all(|s| s.tokens.is_none());
    let outlined = |el: Div, line: Option<Rgba>| el.when_some(line, |el, line| el.border_1().border_color(line));
    div()
        .flex()
        .flex_col()
        .child(head)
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
                .when(pending, |el| el.bg(alpha(theme::line_rgb(), 0.08)))
                .children(items.iter().filter_map(|s| Some((s, s.tokens.filter(|n| *n > 0)?))).map(|(s, tokens)| {
                    let segment = div()
                        .h_full()
                        .min_w(px(3.))
                        .rounded(px(2.))
                        .flex_basis(relative(tokens as f32 / total))
                        .flex_grow(1.)
                        .bg(s.color);
                    outlined(segment, s.outline)
                })),
        )
        .children(items.into_iter().map(|s| {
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
                        .child(outlined(ui::swatch(s.color), s.outline))
                        .child(s.label),
                )
                .child(match s.tokens {
                    Some(n) => {
                        div().font_features(tabular_nums()).font_weight(FontWeight(530.)).child(compact(n as f64))
                    }
                    None => ui::ghost_bar(34., 8.),
                })
                .child(
                    div()
                        .w(px(45.))
                        .text_right()
                        .text_size(ts(11.5))
                        .font_features(tabular_nums())
                        .text_color(theme::readable_muted())
                        .child(s.share),
                )
        }))
        .into_any_element()
}

/// `.dash-drawer-section-title`
pub(super) fn section_title(text: String) -> Div {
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

    fn session(id: &str, parent: &str, tokens: u64, at: i64) -> tm_core::usage::Session {
        tm_core::usage::Session {
            client: "claude".into(),
            session_id: id.into(),
            totals: tm_core::usage::Totals { tokens, cost_usd: tokens as f64, ..Default::default() },
            last_active_ms: Some(at),
            meta: tm_core::sessions::SessionMeta { parent_session_id: parent.into(), ..Default::default() },
            ..Default::default()
        }
    }

    fn list(sessions: &[tm_core::usage::Session]) -> Vec<SessionRow> {
        use tm_core::sessions::{Clock, ListOptions, SortOrder, list_rows};
        let sessions = sessions.iter().map(|s| (session_key(s), s.clone())).collect();
        let period = tm_core::usage::Period { sessions, ..Default::default() };
        list_rows(&period, &ListOptions::new(Clock { now_ms: 100, utc_offset_secs: 0 }, SortOrder::Newest))
    }

    fn keys(rows: &[SessionRow]) -> Vec<&str> {
        rows.iter().map(|r| r.key.as_str()).collect()
    }

    fn total(rows: &[SessionRow]) -> (u64, f64) {
        (rows.iter().map(|r| r.value).sum(), rows.iter().map(|r| r.cost).sum())
    }

    /// The rows of the tree add up to what the drawer says on top.
    fn assert_adds_up(s: &SessionRow, tree: &Tree) {
        let (mains, folder) = (total(&tree.mains), total(&tree.subagents));
        assert_eq!(mains.0 + folder.0, s.value);
        assert!((mains.1 + folder.1 - s.cost).abs() < 1e-9, "{} + {} != {}", mains.1, folder.1, s.cost);
    }

    #[::core::prelude::v1::test]
    fn a_group_takes_what_is_counted_inside_out_of_its_main_row() {
        let rows = list(&[session("main", "", 100, 9), session("agent-1", "main", 20, 5), session("other", "", 1, 1)]);
        let top = top_row(&rows, "claude:main").expect("the group its main session leads");
        assert!(top.subagent_group);
        assert_eq!((top.value, top.cost), (120, 120.));
        assert_eq!(main_session(top).map(|m| m.key.as_str()), Some("claude:main"));
        // Nothing is counted inside the main session: its row is the list's.
        let tree = Tree::of(top, top, Vec::new());
        assert_eq!(keys(&tree.subagents), ["claude:agent-1"]);
        assert_eq!(tree.mains, top.group_rows[..1]);
        assert_adds_up(top, &tree);
        // `agent-1` got a row of its own after the transcript was read.
        let nested = list(&[session("agent-1", "", 20, 5), session("agent-2", "", 30, 7)]);
        let tree = Tree::of(top, top, nested.clone());
        assert_eq!(keys(&tree.subagents), ["claude:agent-2", "claude:agent-1"], "newest first, each once");
        assert_eq!(keys(&tree.mains), ["claude:main"]);
        assert_eq!(total(&tree.mains), (70, 70.), "less `agent-2`, not `agent-1`");
        assert_adds_up(top, &tree);
        // The main session's own page says the same of what is inside it.
        let main = main_session(top).unwrap();
        let page = Tree::of(main, top, nested);
        assert_eq!(keys(&page.subagents), ["claude:agent-2"]);
        assert_eq!(total(&page.mains), total(&tree.mains));
        assert_adds_up(main, &page);
    }

    #[::core::prelude::v1::test]
    fn a_session_without_a_group_has_a_main_row_and_a_folder_too() {
        let rows = list(&[session("main", "", 100, 9)]);
        let top = top_row(&rows, "claude:main").unwrap();
        assert!(!top.subagent_group);
        assert_eq!(main_session(top).map(|m| m.key.as_str()), Some("claude:main"));
        let none = Tree::of(top, top, Vec::new());
        assert_eq!(none.rows().count(), 0, "no subagents, or not read yet");
        let tree = Tree::of(top, top, list(&[session("agent-2", "", 30, 7), session("agent-3", "", 25, 8)]));
        assert_eq!(keys(&tree.subagents), ["claude:agent-3", "claude:agent-2"]);
        assert_eq!(keys(&tree.mains), [top.key.as_str()], "the row of the drawer itself");
        assert_eq!(tree.mains[0].name, t("sessions.mainSession").to_string());
        assert_eq!(total(&tree.mains), (45, 45.));
        assert_eq!(tree.mains[0].sort_time, top.sort_time);
        assert_adds_up(top, &tree);
    }

    #[::core::prelude::v1::test]
    fn the_heading_counts_the_same_before_and_after_the_read() {
        // The number alone: other tests switch the language.
        let count = |label: String| label.chars().filter(char::is_ascii_digit).collect::<String>().parse().unwrap_or(0);
        let mut main = session("main", "", 100, 9);
        main.meta.nested_subagents = 2;
        let inside = || list(&[session("agent-2", "", 30, 7), session("agent-3", "", 25, 8)]);
        for listed in [vec![], vec![session("agent-1", "main", 20, 5)]] {
            let expected = 2 + listed.len();
            let rows = list(&[vec![main.clone()], listed].concat());
            let top = top_row(&rows, "claude:main").unwrap();
            assert_eq!((top.subagent_count, count(top.subagent_count_label.clone())), (expected, expected));
            assert_eq!(count(Tree::of(top, top, Vec::new()).badge(top, false)), expected);
            assert_eq!(count(Tree::of(top, top, inside()).badge(top, true)), expected);
            // The main session of the group has a page of its own.
            let page = main_session(top).unwrap();
            assert_eq!(count(Tree::of(page, top, Vec::new()).badge(page, false)), 2);
            assert_eq!(count(Tree::of(page, top, inside()).badge(page, true)), 2);
        }
        let rows = list(&[session("main", "", 100, 9)]);
        assert_eq!(Tree::of(&rows[0], &rows[0], Vec::new()).badge(&rows[0], true), "");
    }

    #[::core::prelude::v1::test]
    fn a_main_row_never_goes_below_zero() {
        // The transcript is ahead of the list's total.
        let rows = list(&[session("main", "", 100, 9)]);
        let tree = Tree::of(&rows[0], &rows[0], list(&[session("agent-2", "", 130, 7)]));
        assert_eq!(total(&tree.mains), (0, 0.));
        assert_eq!(total(&tree.subagents), (130, 130.));
        // An unpriced session stays unpriced: its cost reads as a dash.
        let mut main = session("main", "", 100, 9);
        (main.totals.cost_usd, main.totals.unpriced) = (0., 100);
        let mut agent = session("agent-2", "", 30, 7);
        agent.totals.cost_usd = 0.;
        let rows = list(&[main]);
        let tree = Tree::of(&rows[0], &rows[0], list(&[agent]));
        let row = &tree.mains[0];
        assert_eq!((row.value, cost(row.cost, row.unpriced)), (70, cost(rows[0].cost, rows[0].unpriced)));
        assert_eq!(cost(row.cost, row.unpriced), "—");
    }

    #[::core::prelude::v1::test]
    fn tools_that_list_every_subagent_keep_their_main_rows() {
        for client in ["opencode", "omp", "codex"] {
            let of = |s| tm_core::usage::Session { client: client.into(), ..s };
            let rows = list(&[of(session("main", "", 100, 9)), of(session("kid", "main", 20, 5))]);
            let tree = Tree::of(&rows[0], &rows[0], Vec::new());
            assert_eq!((tree.mains.as_slice(), tree.subagents.as_slice()), rows[0].group_rows.split_at(1), "{client}");
            assert_adds_up(&rows[0], &tree);
        }
        // Other groups have members, not a tree.
        let mut reviews = row("session-group:reviews", "codex", 30, &[]);
        reviews.background_review = true;
        reviews.group_rows = vec![row("a", "codex", 10, &[]), row("b", "codex", 20, &[])];
        assert_eq!(Tree::of(&reviews, &reviews, Vec::new()).rows().count(), 0);
        assert!(main_session(&reviews).is_none());
    }

    #[::core::prelude::v1::test]
    fn members_say_what_they_do_not_share() {
        let mut group = row("g", "claude", 30, &[]);
        let member = |model: &str| SessionRow { model_label: model.into(), ..row("a", "claude", 1, &[]) };
        group.project_label = "p".into();
        group.group_rows = vec![member("m1"), member("m1")];
        let shared = Shared::of(&group, &group.group_rows);
        assert_eq!((shared.model.as_str(), shared.day.as_str()), ("m1", ""));
        assert!(shared.differs(&member("m1"), None).is_empty());
        assert_eq!(shared.differs(&SessionRow { project_label: "q".into(), ..member("m2") }, None), ["q", "m2"]);
        assert_eq!(shared.differs(&member("m2"), Some("m2")), Vec::<String>::new(), "the title says it");
        group.group_rows = vec![member("m1"), member("m2")];
        assert_eq!(Shared::of(&group, &group.group_rows).model, "");
    }

    #[::core::prelude::v1::test]
    fn a_main_row_leaves_out_the_models_used_inside_it() {
        let of = |mut s: tm_core::usage::Session, models: &[(&str, u64)], latest: Option<&str>| {
            let totals = |tokens| tm_core::usage::Totals { tokens, ..Default::default() };
            s.models = models.iter().map(|(m, t)| (m.to_string(), totals(*t))).collect();
            s.meta.latest_model = latest.map(Into::into);
            s
        };
        let main = of(session("main", "", 100, 9), &[("haiku", 30), ("opus", 70)], Some("opus"));
        let rows = list(&[main]);
        assert_eq!((rows[0].model_label.as_str(), rows[0].model_tooltip.len()), ("opus +1", 3));
        let nested = list(&[of(session("agent-2", "", 30, 7), &[("haiku", 30)], None)]);
        let tree = Tree::of(&rows[0], &rows[0], nested);
        assert_eq!((tree.mains[0].model_label.as_str(), tree.mains[0].model_tooltip.len()), ("opus", 0));
        // One that used the main session's model too leaves the rest of it.
        let nested = list(&[of(session("agent-2", "", 20, 7), &[("haiku", 10), ("opus", 10)], None)]);
        let main = &Tree::of(&rows[0], &rows[0], nested).mains[0];
        assert_eq!((main.value, main.model_label.as_str()), (80, "opus +1"));
        let row = |m: &str, t: &str, p: &str| TooltipEntry::Row(m.into(), t.into(), p.into());
        assert_eq!(main.model_tooltip[1..], [row("opus", "60", "75%"), row("haiku", "20", "25%")]);
    }

    #[::core::prelude::v1::test]
    fn members_share_a_label_only_for_the_same_models() {
        let member = |key: &str, other: &str, latest: Option<&str>| SessionRow {
            model_label: "opus +1".into(),
            latest_model: latest.map(Into::into),
            ..row(key, "codex", 100, &[("opus", 80), (other, 20)])
        };
        let mut group = row("session-group:reviews", "codex", 200, &[]);
        group.group_rows = vec![member("a", "haiku", Some("opus")), member("b", "haiku", Some("opus"))];
        let shared = Shared::of(&group, &group.group_rows);
        assert_eq!(shared.model, "opus +1");
        assert_eq!(shared.models[0], TooltipEntry::Full("Last used: opus".into()));
        assert_eq!(shared.models[1], TooltipEntry::Row("opus".into(), "160".into(), "80%".into()));
        // Not all of them say which model was the last.
        group.group_rows[1].latest_model = None;
        let shared = Shared::of(&group, &group.group_rows);
        assert_eq!(shared.models[0], TooltipEntry::Full("Most used: opus".into()));
        // "+1" is another model in each: every row lists its own.
        group.group_rows[1] = member("b", "sonnet", Some("opus"));
        let shared = Shared::of(&group, &group.group_rows);
        assert_eq!(shared.model, "");
        assert_eq!(shared.differs(&group.group_rows[1], None), ["opus +1"]);
    }

    #[::core::prelude::v1::test]
    fn hero_percent_rounds() {
        assert_eq!(hero_percent(0.004), "<1%");
        assert_eq!(hero_percent(0.926), "93%");
    }
}
