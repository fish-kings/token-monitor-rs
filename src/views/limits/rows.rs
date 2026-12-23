//! Provider rows (`renderer/limits/windowsView.js`): the head with its
//! mark, title, "Updated" meta line, per-row refresh control and plan
//! (`renderLimitProviderHead`, `:924–1077 limitRefreshControl`), solo rows,
//! account groups with their per-provider policies (`rowPolicy`,
//! `groupPolicy`, `accountTitle`, MiMo's and MiniMax's own groups,
//! WorkBuddy's combined total), and the pending ghost row that keeps the
//! last row shape (`:1231–1350`).
//!
//! Rows are built as [`RowModel`]s first (so pairing, hidden items and the
//! remembered shape work on data) and painted afterwards.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::limits::catalog::provider_label;
use tm_core::limits::display::mimo_product_label;
use tm_core::limits::scope::{ActiveProbe, probe_covers_row};
use tm_core::limits::usage_items::is_window_hidden;
use tm_core::limits::{LimitStatus, RefreshScope, WindowMetric};
use tm_limits::service::RefreshOutcome;

use super::forecast::{ForecastView, forecast_node};
use super::history::HistoryHooks;
use super::motion::{LimitMotion, provider_key};
use super::nodes::{Body, Ctx, Item, Windows, account_shape};
use super::owners::{extra_usage_items, history_window_visible, render_windows};
use super::present::{
    self, Account, account_title, default_title, mimo_account_groups, mimo_representatives, minimax_account_groups,
    third_party_plan_text, third_party_shared_family, third_party_visual, workbuddy_credit_totals,
};
use super::render::{Paint, ghost_bar, render_windows as paint_windows};
use super::{feathered_rule, provider_fill_id, provider_icon};
use crate::app::TokenMonitor;
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::theme;
use crate::ui::vendor_fill;

/// `SPIN_DELAY_MS` / `SPIN_MIN_MS` / `FAILURE_HOLD_MS`.
const SPIN_DELAY: Duration = Duration::from_millis(400);
const SPIN_MIN: Duration = Duration::from_millis(800);
const FAILURE_HOLD: Duration = Duration::from_millis(4000);

// ---------------------------------------------------------------------------
// Models
// ---------------------------------------------------------------------------

/// The mark beside a title (`renderLimitProviderMark`).
#[derive(Debug, Clone)]
pub(crate) struct Mark {
    pub id: String,
    pub color: Rgba,
}

/// `renderLimitProviderHead`.
#[derive(Debug, Clone)]
pub(crate) struct HeadModel {
    pub mark: Option<Mark>,
    pub title: String,
    /// The meta line (`limitProviderMeta`), when the row shows one.
    pub meta: Option<String>,
    /// The row the refresh button refreshes.
    pub refresh: Option<Account>,
    pub plan: String,
    pub account_row: bool,
    /// Pending ghost head: the meta line is a ghost bar.
    pub ghost_meta: bool,
    /// A ghost account title.
    pub ghost_title: bool,
    /// The ✓ on the account this device's Codex is signed into
    /// (`showActiveBadge`, `providers/codex/accountControl.js activeControl`).
    pub active: bool,
    /// M8c `decoratePlanWithSubscription`: the plan label's subscription card.
    pub subscription: Vec<super::nodes::Entry>,
}

/// `.limit-row` (or `.limit-account-row`).
#[derive(Debug, Clone)]
pub(crate) struct RowModel {
    pub key: String,
    pub head: Option<HeadModel>,
    pub windows: Option<Windows>,
    /// WorkBuddy's combined total, drawn between the head and the list.
    pub total: Option<Windows>,
    pub children: Vec<RowModel>,
    pub account_row: bool,
    pub group: bool,
    pub stale: bool,
    pub color: Rgba,
    pub forecast: bool,
    pub history: Option<Account>,
    pub pending: bool,
}

impl RowModel {
    fn new(key: String, color: Rgba) -> Self {
        RowModel {
            key,
            head: None,
            windows: None,
            total: None,
            children: Vec::new(),
            account_row: false,
            group: false,
            stale: false,
            color,
            forecast: false,
            history: None,
            pending: false,
        }
    }

    /// `limitRowShape`.
    pub(crate) fn shape(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.group {
            self.collect_accounts(&mut out);
        } else {
            out.push(self.windows.as_ref().map(account_shape).unwrap_or_default());
        }
        out.truncate(6);
        out
    }

    fn collect_accounts(&self, out: &mut Vec<String>) {
        for child in &self.children {
            if child.account_row {
                out.push(child.windows.as_ref().map(account_shape).unwrap_or_default());
            }
            child.collect_accounts(out);
        }
    }
}

/// Row options (`options` from a provider's `rowPolicy`).
#[derive(Debug, Clone, Default)]
struct RowOptions {
    account_row: bool,
    show_icon: Option<bool>,
    mark_id: Option<String>,
    color: Option<Rgba>,
    title: Option<String>,
    /// `Some("")` empties the plan cell; `None` uses `limitProviderPlan`.
    plan_text: Option<String>,
    hide_meta: bool,
}

/// What building rows reads.
pub(crate) struct Build<'a> {
    pub cx: Ctx<'a>,
    /// Remote device ids are named on the meta line in sync mode.
    pub local_device: Option<String>,
    pub sync_active: bool,
    /// Whether a refresh control is drawn (a running limits runtime).
    pub can_refresh: bool,
    /// The active Codex account key (read-only; `codexActiveAccount`).
    pub active_codex: Option<String>,
    /// M8c: recorded subscriptions for the plan-cell hover card.
    pub subscriptions: Option<&'a crate::subscriptions::limits_card::SubscriptionCards>,
}

fn rgba(hex: u32) -> Rgba {
    gpui_kit::rgb(hex)
}

/// `limitProviderColor`.
fn color_of(id: &str) -> Rgba {
    vendor_fill(provider_fill_id(id))
}

/// `limitAccountRowPolicy`.
fn row_policy(id: &str, p: &Account, grouped: bool, shared_family: Option<&str>) -> RowOptions {
    let mut o = RowOptions { show_icon: grouped.then_some(false), ..RowOptions::default() };
    let healthy = p.status == LimitStatus::Ok || p.stale;
    match id {
        "opencode" if grouped => {
            let label = p.account_label.trim();
            let legacy = p.account_name.trim().is_empty() && !label.is_empty() && label != "Go" && label != "Zen";
            if healthy && p.plan_label.trim().is_empty() && legacy {
                o.plan_text = Some(String::new());
            }
        }
        "openrouter" if grouped => {
            let name = p.account_name.trim();
            if healthy && p.plan_label.trim().is_empty() && !name.is_empty() && name == p.account_label.trim() {
                o.plan_text = Some(String::new());
            }
        }
        "thirdparty" => {
            let visual = third_party_visual(p);
            o.color = visual.map(|(c, _)| rgba(c));
            o.plan_text = third_party_plan_text(p);
            if grouped && shared_family.is_some() {
                o.show_icon = Some(false);
            } else {
                o.mark_id = Some(visual.map(|(_, m)| m).unwrap_or("thirdparty").to_string());
                o.show_icon = Some(true);
            }
        }
        "volcengine" if grouped => {
            if p.status == LimitStatus::Ok && !p.account_label.is_empty() {
                o.plan_text = Some(p.account_label.clone());
            }
        }
        "alibaba" | "stepfun" if grouped => {
            let key = match p.region.as_str() {
                "cn" => Some("planCn"),
                "intl" => Some("planIntl"),
                "cn-personal" => Some("planCnPersonal"),
                "intl-personal" => Some("planIntlPersonal"),
                _ => None,
            };
            let failing = p.status != LimitStatus::Ok && !p.stale;
            if let Some(key) = key.filter(|_| !failing) {
                o.plan_text = Some(t(&format!("settings.alibaba.{key}")).to_string());
            }
        }
        "muse" if !grouped && !p.source.is_empty() => {
            o.title = Some(if p.source == "cli" { "Muse Code" } else { "Muse" }.into());
        }
        _ => {}
    }
    o
}

/// `limitGroupCountText`.
fn group_count_text(id: &str, count: usize) -> String {
    if id == "muse" {
        return String::new();
    }
    let key =
        if id == "volcengine" { "settings.volcengine.nPlans".to_string() } else { format!("settings.{id}.nAccounts") };
    let count = count.to_string();
    let text = t_with(&key, &[("count", &count)]);
    if text.as_ref() == key {
        t_with("settings.limits.nAccounts", &[("count", &count)]).to_string()
    } else {
        text.to_string()
    }
}

impl Build<'_> {
    /// `limitProviderMeta`: freshness, then source and device when shown.
    fn meta(&self, p: &Account) -> String {
        let device = self.remote_device(p);
        let device = device.filter(|_| self.cx.prefs.show_source);
        let freshness = super::freshness_text(p, self.cx.now);
        if p.stale {
            return [Some(freshness), device].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        }
        if p.status == LimitStatus::Ok {
            let mut parts = Vec::new();
            if self.cx.prefs.show_source {
                let source = present::source_label(p);
                if !source.is_empty() {
                    parts.push(source);
                }
            }
            parts.extend(device);
            return if parts.is_empty() { freshness } else { format!("{freshness} · {}", parts.join(" · ")) };
        }
        present::failure_label(p)
    }

    /// `limitProviderProvenance(…).selectedIsRemote` → its device label.
    fn remote_device(&self, p: &Account) -> Option<String> {
        let local = self.local_device.as_deref()?;
        let selected = p.source_device_id.trim();
        (self.sync_active && !selected.is_empty() && selected != local).then(|| selected.to_string())
    }

    fn head(&self, id: &str, label: &str, p: &Account, color: Rgba, o: &RowOptions) -> HeadModel {
        let title = o.title.clone().unwrap_or_else(|| label.to_string());
        let mark = (o.show_icon != Some(false))
            .then(|| Mark { id: o.mark_id.clone().unwrap_or_else(|| id.to_string()), color });
        let meta =
            (!o.hide_meta && (p.status == LimitStatus::Ok || p.stale)).then(|| self.meta(p)).filter(|m| !m.is_empty());
        let refresh = (meta.is_some() && self.can_refresh && self.remote_device(p).is_none()).then(|| p.clone());
        let subscription = self.subscriptions.map(|c| c.for_row(p, !o.account_row)).unwrap_or_default();
        HeadModel {
            subscription,
            mark,
            title,
            meta,
            refresh,
            plan: o.plan_text.clone().unwrap_or_else(|| present::provider_plan(p)),
            account_row: o.account_row,
            ghost_meta: false,
            ghost_title: false,
            // Only a grouped Codex row disambiguates (`showActiveBadge`).
            active: id == "codex"
                && o.account_row
                && !p.account_key.is_empty()
                && self.active_codex.as_deref() == Some(p.account_key.as_str()),
        }
    }

    /// Whether the row offers its history (`windowsView.js:1168`).
    fn history_of(&self, id: &str, p: &Account) -> Option<Account> {
        if self.cx.prefs.history_open_mode == super::prefs::HistoryOpenMode::Off {
            return None;
        }
        p.windows
            .iter()
            .any(|w| {
                !is_window_hidden(&self.cx.prefs.hidden_items, &p.provider, w)
                    && history_window_visible(&self.cx, id, w)
                    && (w.used_percent.is_some()
                        || (w.metric == Some(WindowMetric::Credits) && w.remaining.is_some())
                        || (w.metric == Some(WindowMetric::Spend) && w.used.is_some()))
            })
            .then(|| p.clone())
    }

    /// `renderLimitProviderRow`.
    fn row(&self, id: &str, label: &str, p: &Account, color: Rgba, o: &RowOptions) -> RowModel {
        let mut row = RowModel::new(provider_key(p), color);
        row.account_row = o.account_row;
        row.stale = p.stale;
        row.head = Some(self.head(id, label, p, color, o));
        row.windows = Some(render_windows(&self.cx, p, false));
        if !o.account_row && id == "codex" {
            row.forecast = self.cx.show_codex_forecast;
        }
        row.history = self.history_of(id, p);
        row
    }

    /// `limitAccountTitle` over `peers`.
    fn title(&self, id: &str, p: &Account, index: usize, peers: &[&Account]) -> String {
        account_title(id, p, index, peers, self.cx.prefs.mask_emails)
    }

    /// `renderLimitProviderSolo`.
    pub(crate) fn solo(&self, id: &str, p: &Account) -> Option<RowModel> {
        if id == "mimo" && !mimo_product_label(p).is_empty() {
            return self.mimo_group(id, &[p]);
        }
        let o = row_policy(id, p, false, None);
        let color = o.color.unwrap_or_else(|| color_of(id));
        Some(self.row(id, provider_label(id), p, color, &o))
    }

    /// `renderLimitProviderGroupFrame`.
    fn frame(&self, id: &str, providers: &[&Account], plan: String, mark_id: Option<String>) -> RowModel {
        let color = color_of(id);
        let mut row = RowModel::new(format!("group:{id}"), color);
        row.group = true;
        row.stale = providers.iter().any(|p| p.stale);
        let drawn: Vec<&tm_core::limits::model::LimitProvider> = providers.iter().map(|p| &p.row).collect();
        row.head = Some(HeadModel {
            subscription: self.subscriptions.map(|c| c.for_group_header(id, &drawn)).unwrap_or_default(),
            mark: Some(Mark { id: mark_id.unwrap_or_else(|| id.to_string()), color }),
            title: provider_label(id).to_string(),
            meta: None,
            refresh: None,
            plan,
            account_row: false,
            ghost_meta: false,
            ghost_title: false,
            active: false,
        });
        row
    }

    /// `renderLimitProviderGroup`.
    pub(crate) fn group(&self, id: &str, providers: &[&Account]) -> Option<RowModel> {
        let filtered: Vec<&Account> = if id == "muse" { filter_muse(providers) } else { providers.to_vec() };
        if filtered.len() == 1 {
            return self.solo(id, filtered[0]);
        }
        match id {
            "mimo" => return self.mimo_group(id, &filtered),
            "minimax" => {
                if let Some(row) = self.minimax_group(id, &filtered) {
                    return row;
                }
            }
            _ => {}
        }
        let shared = if id == "thirdparty" { third_party_shared_family(&filtered) } else { None };
        let mark_id = (id == "thirdparty").then(|| shared.unwrap_or("thirdparty").to_string());
        let mut row = self.frame(id, &filtered, group_count_text(id, filtered.len()), mark_id);
        if id == "workbuddy" || id == "trae" {
            row.total = self.workbuddy_total(&filtered);
        }
        for (index, p) in filtered.iter().enumerate() {
            let mut o = row_policy(id, p, true, shared);
            o.account_row = true;
            let color = o.color.unwrap_or_else(|| color_of(id));
            let title = self.title(id, p, index, &filtered);
            row.children.push(self.row(id, &title, p, color, &o));
        }
        row.forecast = id == "codex" && self.cx.show_codex_forecast;
        Some(row)
    }

    /// WorkBuddy's `decorateGroup`: a combined total over the complete pool.
    fn workbuddy_total(&self, providers: &[&Account]) -> Option<Windows> {
        if !self.cx.prefs.workbuddy_quota_total || providers.iter().any(|p| p.provider != "workbuddy") {
            return None;
        }
        // The total covers the complete known pool: every non-placeholder
        // identity must be one of the drawn rows.
        let complete = providers
            .iter()
            .filter(|p| !present::is_workbuddy_placeholder(p))
            .all(|p| !p.account_key.is_empty() && providers.iter().any(|d| d.account_key == p.account_key));
        if !complete {
            return None;
        }
        let totals = workbuddy_credit_totals(providers)?;
        if totals.len() != 1 || totals[0].currency.as_deref() != Some("CREDITS") {
            return None;
        }
        let mut combined = providers[0].row.clone();
        combined.account_key.clear();
        combined.account_name.clear();
        combined.account_email.clear();
        combined.account_label.clear();
        combined.windows = totals.clone();
        combined.balance = Some(tm_core::limits::ProviderBalance {
            amount: totals[0].remaining,
            currency: Some("CREDITS".into()),
            ..Default::default()
        });
        Some(render_windows(&self.cx, &combined, false))
    }

    /// `limitProviderUsageItems([provider])`.
    fn usage_items(&self, p: &Account) -> Vec<String> {
        let windows = render_windows(&self.cx, p, true);
        let mut ids: Vec<String> = Vec::new();
        fn collect(items: &[Item], ids: &mut Vec<String>) {
            for item in items {
                if let Some((id, _)) = &item.usage
                    && !ids.contains(id)
                {
                    ids.push(id.clone());
                }
                if let Body::Group { items, .. } = &item.body {
                    collect(items, ids);
                }
            }
        }
        collect(&windows.items, &mut ids);
        for (id, _) in extra_usage_items(p) {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        ids
    }

    /// MiMo's `renderMimoProviderGroup`: accounts, each with its Console and
    /// Desktop product rows.
    fn mimo_group(&self, id: &str, providers: &[&Account]) -> Option<RowModel> {
        let hidden = self.cx.prefs.hidden_set("mimo");
        let groups = mimo_account_groups(providers);
        let reps = mimo_representatives(&groups);
        let visible_groups: Vec<(usize, Vec<&Account>)> = groups
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let kept = group
                    .iter()
                    .copied()
                    .filter(|p| {
                        if hidden.is_empty() || p.status != LimitStatus::Ok || p.stale {
                            return true;
                        }
                        let items = self.usage_items(p);
                        items.is_empty() || items.iter().any(|i| !hidden.contains(i))
                    })
                    .collect::<Vec<_>>();
                (index, kept)
            })
            .filter(|(_, g)| !g.is_empty())
            .collect();
        let visible: Vec<&Account> = visible_groups.iter().flat_map(|(_, g)| g.iter().copied()).collect();
        if visible.is_empty() {
            return None;
        }
        let one_account = groups.len() == 1;
        let plan = if one_account { String::new() } else { group_count_text(id, visible_groups.len()) };
        let mut row = self.frame(id, &visible, plan, None);
        let products = |list: &[&Account]| -> Vec<RowModel> {
            list.iter()
                .enumerate()
                .map(|(index, p)| {
                    let mut o = row_policy("mimo", p, true, None);
                    o.account_row = true;
                    let product = mimo_product_label(p);
                    let title = if product == "Console" {
                        "Console".to_string()
                    } else if !product.is_empty() {
                        "Desktop".to_string()
                    } else if p.status != LimitStatus::Ok && !p.stale {
                        self.title("mimo", p, index, list)
                    } else {
                        String::new()
                    };
                    self.row("mimo", &title, p, color_of("mimo"), &o)
                })
                .collect()
        };
        if one_account && visible_groups.len() == 1 {
            row.children = products(&visible_groups[0].1);
        } else {
            for (index, list) in &visible_groups {
                let rep = reps[*index];
                let mut account = RowModel::new(provider_key(rep), color_of("mimo"));
                account.account_row = true;
                let o = RowOptions {
                    show_icon: Some(false),
                    account_row: true,
                    plan_text: Some(String::new()),
                    hide_meta: true,
                    ..RowOptions::default()
                };
                let title = default_title(rep, &reps, self.cx.prefs.mask_emails, *index);
                account.head = Some(self.head("mimo", &title, rep, color_of("mimo"), &o));
                account.children = products(list);
                row.children.push(account);
            }
        }
        Some(row)
    }

    /// MiniMax's `renderGroup`: an API row joins its Code row's account.
    fn minimax_group(&self, id: &str, providers: &[&Account]) -> Option<Option<RowModel>> {
        let groups = minimax_account_groups(providers);
        if groups.len() == 1 && providers.len() > 1 {
            return Some(self.minimax_account(provider_label(id), &groups[0], false));
        }
        if groups.iter().any(|g| g.len() > 1) {
            let reps: Vec<&Account> = groups.iter().map(|g| g[0]).collect();
            let accounts: Vec<RowModel> = groups
                .iter()
                .enumerate()
                .filter_map(|(i, g)| {
                    let title = default_title(reps[i], &reps, self.cx.prefs.mask_emails, i);
                    self.minimax_account(&title, g, true)
                })
                .collect();
            if accounts.is_empty() {
                return Some(None);
            }
            let mut row = self.frame(id, providers, group_count_text(id, accounts.len()), None);
            row.children = accounts;
            return Some(Some(row));
        }
        None
    }

    /// `renderMinimaxAccount`: the lead's row, its quota moved into a lane,
    /// then one lane per related row.
    fn minimax_account(&self, label: &str, providers: &[&Account], grouped: bool) -> Option<RowModel> {
        let (lead, rest) = providers.split_first()?;
        let hidden = self.cx.prefs.hidden_set("minimax");
        let fully_hidden = |p: &Account| {
            let items = self.usage_items(p);
            !items.is_empty() && items.iter().all(|i| hidden.contains(i))
        };
        let mut o = row_policy("minimax", lead, grouped, None);
        o.account_row = grouped;
        let mut row = self.row("minimax", label, lead, color_of("minimax"), &o);
        if rest.iter().any(|p| p.stale) {
            row.stale = true;
        }
        let mut lanes: Vec<(RowModel, bool)> = Vec::new();
        if rest.is_empty() {
            let empty = row.windows.as_ref().is_none_or(|w| w.items.is_empty()) && fully_hidden(lead);
            return (!empty).then_some(row);
        }
        if let Some(windows) = row.windows.take() {
            let mut lane = RowModel::new(format!("{}:lead", row.key), row.color);
            lane.account_row = true;
            let empty = windows.items.is_empty() && fully_hidden(lead);
            lane.windows = Some(windows);
            lanes.push((lane, empty));
        }
        for p in rest {
            let mut o = row_policy("minimax", p, true, None);
            o.account_row = true;
            let lane = self.row("minimax", "", p, color_of("minimax"), &o);
            let empty = lane.windows.as_ref().is_none_or(|w| w.items.is_empty()) && fully_hidden(p);
            lanes.push((lane, empty));
        }
        if lanes.iter().all(|(_, empty)| *empty) {
            return None;
        }
        row.children = lanes.into_iter().filter(|(_, empty)| !empty).map(|(lane, _)| lane).collect();
        Some(row)
    }

    /// `renderLimitProviderPending`: the mark and name over ghosts laid out
    /// like the row's last shape.
    pub(crate) fn pending(&self, id: &str, shape: Option<&Vec<String>>) -> RowModel {
        let accounts = super::nodes::normalize_shape(shape);
        let color = color_of(id);
        let ghost_windows = |shape: &str| -> Windows {
            let items = shape
                .chars()
                .map(|kind| {
                    let mut w = tm_core::limits::LimitWindow::new(tm_core::limits::WindowKind::Session);
                    w.show_meter = kind != 'n';
                    let mut item = super::nodes::window_node(&self.cx, id, "", &w, 1.0, Some(String::new()), "");
                    item.wide = kind != 'h';
                    item.usage = None;
                    item
                })
                .collect();
            Windows { items, single_column: false }
        };
        let head = |title: String, ghost_title: bool, meta: bool| HeadModel {
            subscription: Vec::new(),
            mark: (!ghost_title).then(|| Mark { id: id.to_string(), color }),
            title,
            meta: None,
            refresh: None,
            plan: String::new(),
            account_row: ghost_title,
            ghost_meta: meta,
            ghost_title,
            active: false,
        };
        let mut row = RowModel::new(format!("pending:{id}"), color);
        row.pending = true;
        if accounts.len() == 1 {
            row.head = Some(head(provider_label(id).to_string(), false, true));
            if !accounts[0].is_empty() {
                row.windows = Some(ghost_windows(&accounts[0]));
            }
            return row;
        }
        row.group = true;
        row.head = Some(head(provider_label(id).to_string(), false, false));
        for (i, shape) in accounts.iter().enumerate() {
            let mut account = RowModel::new(format!("pending:{id}:{i}"), color);
            account.account_row = true;
            account.pending = true;
            account.head = Some(head(String::new(), true, true));
            if !shape.is_empty() {
                account.windows = Some(ghost_windows(shape));
            }
            row.children.push(account);
        }
        row
    }
}

/// Muse's `filterGroupProviders`: an empty Code lane is a placeholder once
/// the Web lane has a live reading.
fn filter_muse<'a>(providers: &[&'a Account]) -> Vec<&'a Account> {
    let live_web = providers.iter().any(|p| p.source == "web" && (p.status == LimitStatus::Ok || p.stale));
    if !live_web {
        return providers.to_vec();
    }
    providers
        .iter()
        .copied()
        .filter(|p| !(p.source == "cli" && p.status == LimitStatus::NotConfigured && !p.stale && p.windows.is_empty()))
        .collect()
}

// ---------------------------------------------------------------------------
// Per-row refresh (`limitRefreshControl`)
// ---------------------------------------------------------------------------

/// Why a user's refresh brought nothing back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RefreshFailure {
    Cooldown,
    Failed,
}

#[derive(Debug, Clone)]
struct Spin {
    since: Instant,
    shown_at: Option<Instant>,
}

#[derive(Debug, Clone)]
struct Failure {
    reason: RefreshFailure,
    settled_at: Instant,
    until: Option<Instant>,
}

/// Refresh-button state on `LimitsState`.
#[derive(Default)]
pub(crate) struct RefreshState {
    /// The limits runtime's probes in flight.
    pub probes: Vec<ActiveProbe>,
    /// Rows whose own button is waiting (`pendingAccountRefreshes`).
    pending: std::collections::HashSet<String>,
    spins: HashMap<String, Spin>,
    failures: HashMap<String, Failure>,
    /// The earliest moment a button changes on its own (`scheduleButtonSync`).
    pub next_sync: Option<Instant>,
}

/// What one button shows.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ButtonState {
    pub busy: bool,
    pub failure: Option<RefreshFailure>,
}

impl RefreshState {
    fn schedule(&mut self, at: Instant) {
        if self.next_sync.is_none_or(|n| at < n) {
            self.next_sync = Some(at);
        }
    }

    fn refreshing(&self, key: &str, row: &Account) -> bool {
        self.pending.contains(key) || self.probes.iter().any(|p| probe_covers_row(p, row))
    }

    /// `limitRowSpinning` + `limitRowFailure`, evaluated at paint time.
    pub(crate) fn button(&mut self, row: &Account) -> ButtonState {
        let key = provider_key(row);
        let now = Instant::now();
        let busy = if self.refreshing(&key, row) {
            let pending = self.pending.contains(&key);
            let spin = self.spins.entry(key.clone()).or_insert(Spin { since: now, shown_at: None });
            if spin.shown_at.is_none() && pending {
                spin.shown_at = Some(now);
            }
            if spin.shown_at.is_none() {
                if now.duration_since(spin.since) >= SPIN_DELAY {
                    spin.shown_at = Some(now);
                } else {
                    let at = spin.since + SPIN_DELAY;
                    self.schedule(at);
                }
            }
            self.spins.get(&key).is_some_and(|s| s.shown_at.is_some())
        } else if let Some(shown) = self.spins.get(&key).and_then(|s| s.shown_at)
            && now.duration_since(shown) < SPIN_MIN
        {
            self.schedule(shown + SPIN_MIN);
            true
        } else {
            self.spins.remove(&key);
            false
        };
        let failure = if busy { None } else { self.failure(&key, now) };
        ButtonState { busy, failure }
    }

    fn failure(&mut self, key: &str, now: Instant) -> Option<RefreshFailure> {
        let f = self.failures.get_mut(key)?;
        if f.until.is_none() {
            if now.duration_since(f.settled_at) > SPIN_MIN + FAILURE_HOLD {
                self.failures.remove(key);
                return None;
            }
            f.until = Some(now + FAILURE_HOLD);
        }
        let until = f.until?;
        if now >= until {
            self.failures.remove(key);
            return None;
        }
        let reason = f.reason;
        self.schedule(until);
        Some(reason)
    }

    /// Start a row's refresh (`limitRefreshControl`'s press handler):
    /// the row key to settle later, or `None` while its spinner still shows.
    pub(crate) fn begin(&mut self, row: &Account) -> Option<String> {
        let key = provider_key(row);
        if self.pending.contains(&key) || self.button(row).busy {
            return None;
        }
        self.failures.remove(&key);
        self.pending.insert(key.clone());
        Some(key)
    }

    /// The runtime's answer to a click (`limitRefreshOutcome`): `None` when
    /// the request was lost (the service stopped) reads as `failed`, like
    /// upstream's rejected promise.
    pub(crate) fn settle(&mut self, key: &str, outcome: Option<&RefreshOutcome>) {
        let reason = match outcome {
            Some(RefreshOutcome::Ok) => None,
            Some(RefreshOutcome::Cooldown { .. }) => Some(RefreshFailure::Cooldown),
            Some(RefreshOutcome::Unavailable | RefreshOutcome::Failed { .. }) | None => Some(RefreshFailure::Failed),
        };
        if let Some(reason) = reason {
            self.failures.insert(key.to_string(), Failure { reason, settled_at: Instant::now(), until: None });
        }
        self.pending.remove(key);
    }

    /// Whether a spinner turns (the view keeps painting).
    pub(crate) fn spinning(&self) -> bool {
        !self.pending.is_empty() || self.spins.values().any(|s| s.shown_at.is_some())
    }
}

/// `limitAccountRefreshScope`: an account scope for providers that refresh
/// one account at a time, else the provider.
pub(crate) fn refresh_scope(row: &Account) -> RefreshScope {
    static REGISTRY: std::sync::OnceLock<tm_limits::Registry> = std::sync::OnceLock::new();
    let registry = REGISTRY.get_or_init(tm_limits::Registry::builtin);
    let provider = row.provider.trim().to_string();
    let mut scope = RefreshScope::provider(&provider);
    let Some(decl) = registry.get(&provider).map(|p| p.declaration()) else { return scope };
    if !decl.account_refresh && !(decl.account_slots && !decl.account_slot_owner) {
        return scope;
    }
    if row.account_key.trim().is_empty() {
        return scope;
    }
    scope.account_key = row.account_key.trim().into();
    scope.account_email = row.account_email.trim().to_lowercase();
    scope.account_name = row.account_name.trim().into();
    scope.account_label = row.account_label.trim().into();
    scope.source_detail = row.source_detail.trim().into();
    if provider == "alibaba" && !row.region.trim().is_empty() {
        scope.region = row.region.trim().to_lowercase();
    }
    scope
}

// ---------------------------------------------------------------------------
// Painting
// ---------------------------------------------------------------------------

/// What painting rows reads.
pub(crate) struct PaintRows<'a> {
    pub icons: bool,
    pub hooks: &'a HistoryHooks,
    pub motion: &'a mut LimitMotion,
    pub refresh: &'a mut RefreshState,
    pub forecast: &'a ForecastView,
    pub owner: WeakEntity<TokenMonitor>,
    pub spin_angle: f32,
    pub history_active: Option<String>,
}

/// `renderLimitProviderMark`.
fn mark_node(mark: &Mark, icons: bool, size: f32) -> AnyElement {
    let icon = match mark.id.as_str() {
        "newapi" | "sub2api" | "thirdparty" => mark.id.clone(),
        id => provider_icon(id).to_string(),
    };
    if icons && icon != "token-monitor" {
        svg().path(brand_icon(&icon)).size(px(size)).flex_none().text_color(theme::text()).into_any_element()
    } else {
        div().size(px(8.)).flex_none().rounded_full().bg(mark.color).into_any_element()
    }
}

fn head_node(head: &HeadModel, id: &str, group: &SharedString, stale: bool, ctx: &mut PaintRows) -> AnyElement {
    let name_color = if stale { theme::muted() } else { theme::text() };
    let name = div()
        .flex()
        .min_w_0()
        .items_center()
        .gap(px(8.))
        .text_size(theme::ts(if head.account_row { 11. } else { 12. }))
        .line_height(theme::ts(if head.account_row { 13.2 } else { 14.4 }))
        .text_color(name_color)
        .children(head.mark.as_ref().map(|m| mark_node(m, ctx.icons, 12.)))
        .when(head.ghost_title, |el| el.child(ghost_bar(92., 7., 1.)))
        .when(!head.title.is_empty() && !head.active, |el| {
            el.child(div().min_w_0().truncate().child(head.title.clone()))
        })
        .when(head.active, |el| el.child(active_zone(&head.title, id)));
    let meta = if head.ghost_meta {
        Some(div().h(theme::ts(12.)).flex().items_center().child(ghost_bar(48., 6., 1.)).into_any_element())
    } else {
        head.meta.as_ref().map(|text| meta_node(text, head.refresh.as_ref(), id, group, ctx))
    };
    let has_title = !head.title.is_empty() || head.ghost_title || head.mark.is_some();
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(if head.account_row { 10. } else { 8. }))
        .child(
            div().flex().flex_col().flex_1().min_w_0().gap(px(2.)).when(has_title, |el| el.child(name)).children(meta),
        )
        .when(!head.plan.is_empty(), |el| {
            let plan = div()
                .id(SharedString::from(format!("{id}-plan")))
                .flex_none()
                .max_w(relative(0.42))
                .truncate()
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::muted())
                .child(head.plan.clone());
            // M8c `decoratePlanWithSubscription`: a recorded subscription's
            // card opens over the plan label (`.subscription-plan-trigger`).
            if head.subscription.is_empty() {
                el.child(plan)
            } else {
                el.child(super::render::with_tooltip(
                    plan.hover(|s| s.text_color(theme::text())),
                    head.subscription.clone(),
                    None,
                    false,
                ))
            }
        })
        .into_any_element()
}

/// `activeControl` (`.limit-account-active-zone`): the title, the ✓ and,
/// on hover, the "Local" hint beside it. Read-only: no switching.
fn active_zone(title: &str, id: &str) -> AnyElement {
    let group = SharedString::from(format!("{id}-active"));
    div()
        .id(SharedString::from(format!("{id}-active")))
        .test_support()
        .group(group.clone())
        .relative()
        .flex()
        .min_w_0()
        .max_w_full()
        .items_center()
        .gap(px(8.))
        .child(div().min_w_0().truncate().child(title.to_string()))
        .child(
            // `.limit-live-badge`
            div()
                .flex_none()
                .size(px(14.))
                .ml(px(-6.))
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme::accent())
                .text_size(px(10.))
                .line_height(px(10.))
                .font_weight(FontWeight::BOLD)
                .child("\u{2713}"),
        )
        .child(
            // `.limit-account-active-popover`
            div()
                .absolute()
                .left(relative(1.))
                .ml(px(2.))
                .top(px(-4.))
                .px(px(6.))
                .rounded(px(6.))
                .bg(theme::alpha(theme::overlay_rgb(), 0.075))
                .text_color(theme::muted())
                .text_size(theme::ts(9.))
                .line_height(px(22.))
                .whitespace_nowrap()
                .opacity(0.)
                .group_hover(group, |s| s.opacity(1.))
                .child(t("limits.codex.activeAccountHint")),
        )
        .into_any_element()
}

/// `.limit-meta` with its refresh control (`.limit-meta.has-refresh`).
fn meta_node(text: &str, refresh: Option<&Account>, id: &str, group: &SharedString, ctx: &mut PaintRows) -> AnyElement {
    let base = div().min_w_0().text_size(theme::ts(10.)).line_height(theme::ts(12.)).text_color(theme::muted());
    let Some(row) = refresh else { return base.truncate().child(text.to_string()).into_any_element() };
    let state = ctx.refresh.button(row);
    let failure_color = match state.failure {
        Some(RefreshFailure::Cooldown) => theme::orange(),
        _ => theme::red(),
    };
    let icon = if state.busy { "spinner" } else { "rotate-cw" };
    let mut glyph = svg().path(ui_icon("actions", icon)).size(theme::ts(8.5)).text_color(if state.failure.is_some() {
        failure_color
    } else {
        theme::muted()
    });
    if state.busy {
        glyph = glyph.with_transformation(Transformation::rotate(radians(ctx.spin_angle)));
    }
    let owner = ctx.owner.clone();
    let clicked = row.clone();
    let visible = state.busy || state.failure.is_some();
    let button = div()
        .id(SharedString::from(format!("{id}-refresh")))
        .test_support()
        .size(theme::ts(14.))
        .my(theme::ts(-2.))
        .mx(theme::ts(-2.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(3.))
        .when(!state.busy, |el| el.cursor_pointer())
        .opacity(if visible { 1. } else { 0. })
        .group_hover(group.clone(), |s| s.opacity(1.))
        .hover(|s| s.text_color(theme::text()))
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            let row = clicked.clone();
            let _ = owner.update(cx, |this, cx| this.refresh_limit_row(&row, cx));
        })
        .child(glyph);
    let status = state.failure.map(|f| {
        let key = match f {
            RefreshFailure::Cooldown => "limits.refreshAccountCooldown",
            RefreshFailure::Failed => "limits.refreshAccountFailed",
        };
        div().min_w_0().truncate().text_color(failure_color).child(t(key))
    });
    base.flex()
        .items_center()
        .gap(theme::ts(6.))
        .child(div().min_w_0().truncate().child(text.to_string()))
        .child(button)
        .children(status)
        .into_any_element()
}

/// Paint a row model (`.limit-row`, `.limit-row-group`, `.limit-account-row`).
pub(crate) fn paint_row(row: &RowModel, id: &str, ctx: &mut PaintRows) -> AnyElement {
    let group_name = SharedString::from(format!("limit-row-hover-{id}"));
    let element_id = SharedString::from(id.to_string());
    let mut el = div().id(element_id).flex().flex_col().min_w_0().group(group_name.clone());
    if !row.account_row {
        el = el
            .gap(px(if row.group { 8. } else { 10. }))
            .pb(px(if row.forecast { 7. } else { 13. }))
            .border_b_1()
            .border_color(theme::row_divider());
    } else {
        el = el.gap(px(10.));
    }
    let history_active = row
        .history
        .as_ref()
        .is_some_and(|a| ctx.history_active.as_deref() == Some(tm_limits::history::history_row_key(a).as_str()));
    if let Some(account) = &row.history {
        el = ctx.hooks.attach(el, account);
    }
    if let Some(head) = &row.head {
        el = el.child(head_node(head, id, &group_name, row.stale, ctx));
    }
    let mut paint = Paint {
        color: row.color,
        account_row: row.account_row,
        stale: row.stale,
        id: format!("{id}-w"),
        row_key: row.key.clone(),
        motion: ctx.motion,
        ghost: row.pending,
        history_group: row.history.is_some().then(|| group_name.clone()),
        history_active,
    };
    if let Some(windows) = &row.windows {
        el = el.children(paint_windows(windows, &mut paint));
    }
    if let Some(total) = &row.total {
        paint.id = format!("{id}-total");
        paint.row_key = format!("{}:total", row.key);
        el = el.children(paint_windows(total, &mut paint));
    }
    if !row.children.is_empty() {
        let children: Vec<AnyElement> = row
            .children
            .iter()
            .enumerate()
            .map(|(i, child)| {
                let node = paint_row(child, &format!("{id}-{i}"), ctx);
                // `.limit-account-row + .limit-account-row`: a feathered rule
                // in the gap above.
                div()
                    .flex()
                    .flex_col()
                    .relative()
                    .when(i > 0 && child.account_row, |el| el.mt(px(10.)).pt(px(10.)).child(feathered_rule()))
                    .child(node)
                    .into_any_element()
            })
            .collect();
        el = el.child(div().flex().flex_col().children(children));
    }
    if row.forecast {
        el = el.children(forecast_node(ctx.forecast, id, ctx.owner.clone()));
    }
    el.into_any_element()
}

/// Row keys for remembered shapes.
pub(crate) fn shapes_of(rows: &[(String, RowModel)]) -> Vec<(String, Vec<String>)> {
    rows.iter()
        .filter(|(_, r)| !r.pending)
        .map(|(id, r)| (id.clone(), r.shape()))
        .filter(|(_, s)| s.iter().any(|a| !a.is_empty()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::views::limits::prefs::LimitViewPrefs;
    use serde_json::json;

    fn account(value: serde_json::Value) -> Account {
        Account::new(tm_core::limits::model::normalize_limit_provider(&value).unwrap())
    }

    #[::core::prelude::v1::test]
    fn groups_and_shapes() {
        let prefs = LimitViewPrefs::default();
        let build = Build {
            cx: Ctx { prefs: &prefs, used: false, now: 0, show_codex_forecast: true },
            local_device: None,
            sync_active: false,
            can_refresh: true,
            active_codex: Some("b".into()),
            subscriptions: None,
        };
        let a = account(json!({ "provider": "codex", "status": "ok", "accountKey": "a", "accountEmail": "a@x.co",
            "windows": [{ "kind": "weekly", "usedPercent": 40 }] }));
        let b = account(json!({ "provider": "codex", "status": "ok", "accountKey": "b", "accountEmail": "b@x.co",
            "windows": [{ "kind": "session", "usedPercent": 10 }, { "kind": "weekly", "usedPercent": 20 }] }));
        let row = build.group("codex", &[&a, &b]).unwrap();
        assert!(row.group && row.forecast);
        assert_eq!(row.children.len(), 2);
        assert!(!row.children[0].head.as_ref().unwrap().active && row.children[1].head.as_ref().unwrap().active);
        assert_eq!(row.head.as_ref().unwrap().plan, group_count_text("codex", 2));
        assert_eq!(row.shape(), vec!["w".to_string(), "hh".to_string()]);
        let pending = build.pending("codex", Some(&row.shape()));
        assert_eq!(pending.children.len(), 2);
        assert_eq!(pending.shape(), vec!["w".to_string(), "hh".to_string()]);
    }

    #[::core::prelude::v1::test]
    fn refresh_outcomes() {
        let row = account(json!({ "provider": "claude", "status": "ok", "accountKey": "k" }));
        let mut state = RefreshState::default();
        let key = state.begin(&row).expect("starts");
        assert!(state.button(&row).busy);
        assert!(state.begin(&row).is_none());
        // The probe ran: no failure, the spinner serves its minimum.
        state.settle(&key, Some(&RefreshOutcome::Ok));
        assert!(state.pending.is_empty() && state.failures.is_empty());
        // A deferred refresh reports the cooldown, a lost one fails.
        state.settle(&key, Some(&RefreshOutcome::Cooldown { retry_at: String::new() }));
        assert_eq!(state.failures[&key].reason, RefreshFailure::Cooldown);
        state.settle(&key, None);
        assert_eq!(state.failures[&key].reason, RefreshFailure::Failed);
        state.settle(&key, Some(&RefreshOutcome::Unavailable));
        assert_eq!(state.failures[&key].reason, RefreshFailure::Failed);
    }
}
