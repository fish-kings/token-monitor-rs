//! Home overview (upstream `renderHome` and the `renderHome*Module`
//! functions in `renderer/app.js`, `homeOverview.js` and
//! `homeModulePreferences.js`; styles under `.home-panel` / `.home-module`).
//!
//! Ported modules: Tools, Models, Sessions, Devices, Limits, Trends
//! (`home_heatmap.rs`) and Subscriptions (M8c, `views/subscriptions.rs`).
//! Plugin modules are skipped until their data exists; their place in the
//! saved order is kept.

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog;
use tm_core::device::{self, OsMark, UNATTRIBUTED_KEY, compact_tokens};
use tm_core::model_vendor;
use tm_core::session_live::ActivityState;
use tm_core::usage::Period;

use crate::app::{DataState, TokenMonitor};
use crate::assets::brand_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::{tabular_nums, vendor_fill};
use crate::views::View;
use crate::views::devices::{local_device, now_ms, you_badge};

#[path = "home_heatmap.rs"]
mod home_heatmap;
#[path = "home_limits.rs"]
mod home_limits;

const KNOWN_MODULES: [&str; 7] = ["limits", "tool", "model", "session", "device", "trends", "subscriptions"];
/// `HOME_GHOST_ROWS`.
const GHOST_ROWS: usize = 3;

/// `normalizeHomeModuleOrder` + hidden filter (`homeModuleIds`).
fn home_module_ids(order: &str, hidden: &str) -> Vec<&'static str> {
    let split = |s: &str| s.split(',').map(|id| id.trim().to_lowercase()).collect::<Vec<_>>();
    let mut ids: Vec<&'static str> = Vec::new();
    for id in split(order) {
        if let Some(known) = KNOWN_MODULES.iter().find(|k| **k == id)
            && !ids.contains(known)
        {
            ids.push(known);
        }
    }
    for known in KNOWN_MODULES {
        if !ids.contains(&known) {
            ids.push(known);
        }
    }
    let hidden = split(hidden);
    // Hiding every known module is not a layout (`normalizeHiddenHomeModules`).
    let hidden_known = KNOWN_MODULES.iter().filter(|k| hidden.iter().any(|h| h == *k)).count();
    if hidden_known >= KNOWN_MODULES.len() {
        return ids;
    }
    ids.into_iter().filter(|id| !hidden.iter().any(|h| h == id)).collect()
}

/// One row of a split module (`homeSplitRow`).
struct SplitRow {
    key: String,
    name: String,
    value: u64,
    share: f64,
    mark: Mark,
}

enum Mark {
    Icon(SharedString),
    Dot(Rgba),
}

/// `formatPercent`.
fn percent(value: f64) -> String {
    format!("{}%", value.round() as i64)
}

/// `sessionAgeShort`.
fn age_short(ms: i64, now: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let minutes = ((now - ms).max(0) as f64 / 60_000.0).round() as i64;
    if minutes < 1 {
        return "<1m".into();
    }
    if minutes < 60 {
        return format!("{minutes}m");
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 { format!("{hours}h") } else { format!("{}d", (hours as f64 / 24.0).round() as i64) }
}

/// `homeListMarkColor` with vendor colours off.
fn neutral_mark() -> Rgba {
    alpha(theme::overlay_rgb(), 0.5)
}

/// `homeNearBlackColor`: relative luminance under 0.12.
fn near_black(color: u32) -> bool {
    let [r, g, b] = [16, 8, 0].map(|shift| ((color >> shift) & 0xff) as f32 / 255.);
    0.2126 * r + 0.7152 * g + 0.0722 * b < 0.12
}

/// `homeListMarkColor(color)`: one neutral ink unless `homeVendorColors` is
/// on; then the vendor colour, near-black ones taking the theme ink
/// (`homeVendorRevealColor`).
fn home_mark_color(vendor: bool, paint: catalog::BarPaint) -> Rgba {
    if !vendor {
        return neutral_mark();
    }
    match paint {
        catalog::BarPaint::Rgb(c) if !near_black(c) => rgb(c),
        _ => alpha(theme::overlay_rgb(), 0.55),
    }
}

/// `clientColors[id]` as a paint.
fn client_paint(client: &str) -> catalog::BarPaint {
    crate::settings::appearance::extra::client_paint(client)
}

/// `iconKindFor(…, 'tool')` on Home.
fn client_mark(client: &str, icons: bool, vendor: bool) -> Mark {
    match catalog::client(client).filter(|_| icons) {
        Some(v) => Mark::Icon(brand_icon(v.icon)),
        None => Mark::Dot(home_mark_color(vendor, client_paint(client))),
    }
}

/// `iconKindFor(…, 'model')`: the vendor mark, else Token Monitor's.
fn model_mark(model: &str, icons: bool, vendor: bool) -> Mark {
    if !icons || model == "unknown" {
        return Mark::Dot(home_mark_color(vendor, crate::settings::appearance::extra::model_paint(model)));
    }
    let icon = model_vendor::model_vendor_for(model)
        .and_then(model_vendor::vendor_mark)
        .map(|(icon, _)| icon)
        .unwrap_or("token-monitor");
    Mark::Icon(brand_icon(icon))
}

/// `homeToolRows(homeToolSourceRows(period), period.totalTokens, count)`.
fn tool_rows(period: &Period, limit: usize, icons: bool, vendor: bool) -> Vec<SplitRow> {
    let total = period.totals.tokens;
    let mut rows: Vec<(String, u64)> =
        period.clients.iter().filter(|(_, t)| t.tokens > 0).map(|(k, t)| (k.clone(), t.tokens)).collect();
    let attributed: u64 = rows.iter().map(|r| r.1).sum();
    if total > attributed {
        rows.push((UNATTRIBUTED_KEY.into(), total - attributed));
    }
    let mut rows: Vec<SplitRow> = rows
        .into_iter()
        .map(|(key, value)| SplitRow {
            name: crate::views::devices::device_client_label(&key),
            mark: client_mark(&key, icons, vendor),
            key,
            value,
            share: 0.0,
        })
        .collect();
    rows.sort_by(|a, b| b.value.cmp(&a.value).then(a.name.cmp(&b.name)));
    rows.truncate(limit);
    with_shares(rows, total)
}

/// `homeModelRows(modelRowsForPeriod(period, 'tokens'), …)`.
fn model_rows(period: &Period, limit: usize, icons: bool, vendor: bool) -> Vec<SplitRow> {
    if period.models.is_empty() {
        return tool_rows(period, limit, icons, vendor);
    }
    let mut rows: Vec<SplitRow> = period
        .models
        .iter()
        .filter(|(_, t)| t.tokens > 0)
        .map(|(name, t)| SplitRow {
            key: name.clone(),
            name: name.clone(),
            value: t.tokens,
            share: 0.0,
            mark: model_mark(name, icons, vendor),
        })
        .collect();
    rows.sort_by(|a, b| b.value.cmp(&a.value).then(a.name.cmp(&b.name)));
    rows.truncate(limit);
    with_shares(rows, period.totals.tokens)
}

fn with_shares(mut rows: Vec<SplitRow>, total: u64) -> Vec<SplitRow> {
    let total = if total > 0 { total } else { rows.iter().map(|r| r.value).sum() };
    for row in &mut rows {
        row.share = if total > 0 { row.value as f64 / total as f64 } else { 0.0 };
    }
    rows
}

/// A Home session line (`recentSessionRows` → `sessionRowsFor`).
struct SessionRow {
    key: String,
    client: String,
    name: String,
    /// The Sessions list row (model label, effort, tooltip, live status).
    row: tm_core::sessions::SessionRow,
    value: u64,
    last_ms: i64,
    state: ActivityState,
    remote: Option<tm_core::sessions::SourceDevice>,
    /// Grok Bot summary: its record count.
    grok_count: Option<usize>,
}

impl SessionRow {
    fn live(&self) -> bool {
        matches!(self.state, ActivityState::Running | ActivityState::Waiting)
    }
}

impl TokenMonitor {
    /// `accountingSessionSources` + `groupedSessionRows` +
    /// `selectRecentSessionRows(includeRunningBeyondCap)`: Month and Today
    /// sessions by last use, grouped like the Sessions list, the cap plus any
    /// running or waiting beyond it.
    fn home_session_rows(&self, cap: usize, now: i64) -> Vec<SessionRow> {
        let mut sources = Period::default();
        for period in [&self.summary.month, &self.summary.today] {
            for (key, session) in &period.sessions {
                if tm_core::sessions::is_background_review(session)
                    || session.last_active_ms.or(session.first_active_ms).is_none()
                {
                    continue;
                }
                match sources.sessions.get(key) {
                    // A live row replaces an archived one, never the reverse.
                    Some(previous) if session.archived || !previous.archived => {}
                    _ => {
                        sources.sessions.insert(key.clone(), session.clone());
                    }
                }
            }
        }
        let clock =
            tm_core::sessions::Clock { now_ms: now, utc_offset_secs: chrono::Local::now().offset().local_minus_utc() };
        let mut options = tm_core::sessions::ListOptions::new(clock, tm_core::sessions::SortOrder::Newest);
        options.live = &self.sessions.live;
        options.history = vec![&self.summary.today, &self.summary.month, &self.summary.all_time];
        options.titles_enabled = false;
        let local = self.local_device_id().unwrap_or_default();
        let rows = tm_core::sessions::list_rows(&sources, &options);
        let name_of = |key: &str| {
            let s = sources.sessions.get(key);
            // `sessionTitlesEnabled: false` strips titles (`withoutSessionTitleStats`).
            let title = s
                .filter(|_| self.settings.home.session_titles_enabled)
                .map(|s| tm_core::sessions::title_for_display(&s.client, &s.title))
                .unwrap_or_default();
            let project = s.map(|s| s.project_label.trim().to_string()).unwrap_or_default();
            let id: String = s.map(|s| s.session_id.chars().take(12).collect()).unwrap_or_default();
            [title, project, id].into_iter().find(|v| !v.is_empty()).unwrap_or_else(|| "—".into())
        };
        rows.into_iter()
            .enumerate()
            .filter(|(i, r)| *i < cap || matches!(r.activity_state, ActivityState::Running | ActivityState::Waiting))
            .map(|(_, row)| {
                let main_key = row.group_rows.first().map_or(row.key.clone(), |m| m.key.clone());
                let named_group = row.session_group.is_some() && !row.subagent_group;
                let main = sources.sessions.get(&main_key);
                let remote = main
                    .and_then(|s| tm_core::sessions::remote_session_device(s.meta.source_device.as_ref(), &local))
                    .cloned()
                    // A synthetic group has a source only when every member shares it.
                    .filter(|d| {
                        !named_group
                            || row.group_rows.iter().all(|m| {
                                sources
                                    .sessions
                                    .get(&m.key)
                                    .and_then(|s| s.meta.source_device.as_ref())
                                    .map(|s| &s.device_id)
                                    == Some(&d.device_id)
                            })
                    });
                SessionRow {
                    key: row.key.clone(),
                    client: row.client.clone(),
                    name: if named_group { row.name.clone() } else { name_of(&main_key) },
                    value: row.value,
                    last_ms: row.sort_time,
                    state: row.activity_state,
                    remote,
                    grok_count: (row.session_group.as_deref() == Some("cursor-grok-bot"))
                        .then_some(row.group_rows.len()),
                    row,
                }
            })
            .collect()
    }

    /// `#homePanel`
    pub(crate) fn render_home(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let ids = home_module_ids(&self.settings.home_module_order, &self.settings.hidden_home_modules);
        let loading = matches!(self.data, DataState::Loading);
        let mut modules: Vec<AnyElement> = Vec::new();
        for id in &ids {
            let module = match *id {
                "tool" => Some(self.home_split_module("tool", "home.tools", View::Tools, loading, cx)),
                "model" => Some(self.home_split_module("model", "home.models", View::Models, loading, cx)),
                "session" => Some(self.home_session_module(loading, cx)),
                "device" => Some(self.home_device_module(loading, cx)),
                "limits" => Some(self.home_limits_module(loading && !self.scanner_missing(), cx)),
                "trends" => Some(self.home_trends_module(loading, cx)),
                // M8c `renderHomeSubscriptionsModule`: nothing until a record exists.
                "subscriptions" => self.render_home_subscriptions(3, cx).map(|(meta, body)| {
                    self.home_module_shell(
                        "subscriptions",
                        "home.subscriptions",
                        View::Subscriptions,
                        Some(meta),
                        body,
                        cx,
                    )
                }),
                _ => None,
            };
            modules.extend(module);
        }
        if ids.is_empty() {
            // `.home-empty`
            return div()
                .flex_1()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(6.))
                .child(div().text_size(theme::ts(12.)).text_color(theme::text()).child(t("home.emptyTitle")))
                .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(t("home.emptyBody")))
                .into_any_element();
        }
        div()
            .id("home-panel")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(12.))
            .overflow_y_scroll()
            .pr(px(2.))
            .children(modules)
            .into_any_element()
    }

    /// `homeModuleShell`: a clickable section that opens its view (`title`
    /// is the heading's i18n key).
    fn home_module_shell(
        &self,
        kind: &'static str,
        title: &'static str,
        view: View,
        meta: Option<String>,
        body: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.home_module_shell_with(kind, title, view, meta, None, body, cx)
    }

    /// `homeModuleShell` with an action after the meta (the Trends module's
    /// `.home-module-empty-action`).
    #[allow(clippy::too_many_arguments)]
    fn home_module_shell_with(
        &self,
        kind: &'static str,
        title: &'static str,
        view: View,
        meta: Option<String>,
        action: Option<AnyElement>,
        body: impl IntoElement,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(SharedString::from(format!("home-module-{kind}")))
            .test_support()
            .flex()
            .flex_col()
            .w_full()
            .min_w_0()
            .flex_none()
            .gap(px(7.))
            .pb(px(12.))
            .border_b_1()
            .border_color(theme::row_divider())
            .cursor_pointer()
            .hover(|s| s.opacity(0.94))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.set_view(view, true, cx);
            }))
            .child(
                // `.home-module-head`
                div()
                    .flex()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(theme::ts(11.))
                            .line_height(theme::ts(13.2))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(t(title).to_uppercase()),
                    )
                    .child(
                        // `.home-module-head-end`: meta, then the view's icon.
                        div()
                            .flex()
                            .min_w_0()
                            .items_center()
                            .gap(px(7.))
                            .when_some(meta, |el, meta| {
                                el.child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(theme::ts(10.))
                                        .line_height(theme::ts(12.))
                                        .text_color(theme::muted())
                                        .font_features(tabular_nums())
                                        .child(meta),
                                )
                            })
                            .children(action)
                            .child(
                                svg()
                                    .path(view.icon())
                                    .size(px(13.))
                                    .flex_none()
                                    .text_color(theme::muted())
                                    .opacity(0.8),
                            ),
                    ),
            )
            .child(body)
            .into_any_element()
    }

    /// An empty module keeps its shape: ghost rows, with the reason in the head.
    fn home_ghost_module(
        &self,
        kind: &'static str,
        title: &'static str,
        view: View,
        reason: &str,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let ghost = |width: f32, height: f32| {
            div().flex_none().w(px(width)).h(px(height)).rounded(px(4.)).bg(alpha(theme::line_rgb(), 0.09))
        };
        // The Detailed session setting gives every ghost its details line.
        let detailed = kind == "session" && self.settings.home.session_detailed();
        let rows =
            (0..count.min(GHOST_ROWS)).map(|i| {
                let line = list_row()
                    .child(mark_cell(
                        div().size(px(6.)).rounded_full().bg(alpha(theme::line_rgb(), 0.14)).into_any_element(),
                    ))
                    .child(div().flex_1().min_w_0().child(ghost(if i % 2 == 1 { 68. } else { 92. }, 7.)))
                    .child(div().min_w(px(42.)).flex().justify_end().child(ghost(34., 7.)))
                    .when(kind != "device" && !detailed, |el| {
                        el.child(div().min_w(px(31.)).flex().justify_end().child(ghost(24., 6.)))
                    });
                div().flex().flex_col().gap(px(2.)).child(line).when(detailed, |el| {
                    el.child(div().pl(px(34.)).child(ghost(if i % 2 == 1 { 80. } else { 110. }, 6.)))
                })
            });
        let body = module_body().children(rows);
        self.home_module_shell(kind, title, view, Some(reason.to_string()), body, cx)
    }

    /// `renderHomeToolModule` / `renderHomeModelModule`.
    fn home_split_module(
        &self,
        kind: &'static str,
        title: &'static str,
        view: View,
        loading: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let count = self.settings.home_module_count(kind);
        if loading {
            return self.home_ghost_module(kind, title, view, &t(self.usage_pending_key()), count, cx);
        }
        let period = self.aliased_period();
        let period = period.as_ref();
        let vendor = self.settings.home.home_vendor_colors;
        let rows = if kind == "tool" {
            tool_rows(period, count, icons, vendor)
        } else {
            model_rows(period, count, icons, vendor)
        };
        if rows.is_empty() {
            let reason = t(if kind == "tool" { "home.noTools" } else { "home.noModels" });
            return self.home_ghost_module(kind, title, view, &reason, count, cx);
        }
        let body = module_body().children(rows.into_iter().map(|row| {
            list_row()
                .id(SharedString::from(format!("home-{kind}-row-{}", row.key)))
                .child(mark_cell(render_mark(row.mark)))
                .child(list_name(row.name))
                .child(list_value(compact_tokens(row.value)))
                .child(list_aux(percent(row.share * 100.0)))
        }));
        self.home_module_shell(kind, title, view, None, body, cx)
    }

    /// `renderHomeDeviceModule`.
    fn home_device_module(&mut self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let count = self.settings.home_module_count("device");
        if loading {
            return self.home_ghost_module(
                "device",
                "home.devices",
                View::Devices,
                &t(self.usage_pending_key()),
                count,
                cx,
            );
        }
        self.ensure_local_sync_record();
        let local_id = self.settings.device_id.clone().or_else(|| local_device().map(|d| d.record(None).device_id));
        // `homeDeviceRows`: devices with usage, local and online first on ties.
        let mut all: Vec<_> =
            self.device_records().into_iter().filter(|d| d.period.total_tokens > 0).enumerate().collect();
        all.sort_by(|(ia, a), (ib, b)| {
            let la = local_id.as_deref() == Some(a.device_id.as_str());
            let lb = local_id.as_deref() == Some(b.device_id.as_str());
            b.period
                .total_tokens
                .cmp(&a.period.total_tokens)
                .then(lb.cmp(&la))
                .then(a.stale.cmp(&b.stale))
                .then(ia.cmp(ib))
        });
        if all.is_empty() {
            return self.home_ghost_module("device", "home.devices", View::Devices, &t("home.noDevices"), count, cx);
        }
        let total: u64 = all.iter().map(|(_, d)| d.period.total_tokens).sum();
        // A lone device owns 100%, which says nothing: shares need two.
        let has_share = all.len() > 1;
        let vendor_colors = self.settings.home.home_vendor_colors;
        let body = module_body().children(all.into_iter().take(count).map(|(_, d)| {
            let local = local_id.as_deref() == Some(d.device_id.as_str());
            let color = if d.stale { device::DEVICE_STALE_COLOR } else { device::DEVICE_ACCENT };
            let mark = match OsMark::for_platform(&d.platform).filter(|_| icons) {
                Some(os) => Mark::Icon(os.icon_path().into()),
                None => Mark::Dot(home_mark_color(vendor_colors, catalog::BarPaint::Rgb(color))),
            };
            let name_color = if d.stale { theme::muted() } else { theme::text() };
            list_row()
                .id(SharedString::from(format!("home-device-row-{}", d.device_id)))
                .child(mark_cell(render_mark(mark)).when(d.stale, |el| el.opacity(0.55)))
                .child(
                    // `.home-device-label`
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(5.))
                        .text_size(theme::ts(11.))
                        .line_height(theme::ts(13.2))
                        .text_color(name_color)
                        .child(div().min_w_0().truncate().child(d.label()))
                        .when(local, |el| el.child(you_badge())),
                )
                .child(list_value(compact_tokens(d.period.total_tokens)).text_color(name_color))
                .when(has_share, |el| {
                    el.child(list_aux(percent(if total > 0 {
                        d.period.total_tokens as f64 / total as f64 * 100.0
                    } else {
                        0.0
                    })))
                })
        }));
        self.home_module_shell("device", "home.devices", View::Devices, None, body, cx)
    }

    /// `renderHomeSessionModule` (compact layout): live sessions first with
    /// their details, then the recent ones one line each.
    fn home_session_module(&mut self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let count = self.settings.home_module_count("session");
        if loading {
            return self.home_ghost_module(
                "session",
                "home.sessions",
                View::Sessions,
                &t(self.usage_pending_key()),
                count,
                cx,
            );
        }
        let now = now_ms();
        self.refresh_session_live(cx);
        let mut merged = self.summary.month.clone();
        merged.add_period(&Period { sessions: self.summary.today.sessions.clone(), ..Default::default() });
        let next = tm_core::sessions::next_status_change_at(&merged, &self.sessions.live, now);
        self.schedule_session_status(next, cx);
        let rows = self.home_session_rows(count, now);
        if rows.is_empty() {
            return self.home_ghost_module(
                "session",
                "home.sessions",
                View::Sessions,
                &t("home.noSessions"),
                count,
                cx,
            );
        }
        let running = rows.iter().filter(|r| r.state == ActivityState::Running).count();
        let meta =
            (running > 0).then(|| t_with("home.runningSessions", &[("count", &running.to_string())]).to_string());
        // `homeSessionDisplayMode`: `compact` (default) leads with the live
        // rows and their details, the rest close the list one line each;
        // `detailed` keeps every row's details, in the order received.
        let detailed = self.settings.home.session_detailed();
        let ordered: Vec<SessionRow> = if detailed {
            rows
        } else {
            let (live, quiet): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.live());
            live.into_iter().chain(quiet).collect()
        };
        let mut children: Vec<AnyElement> = Vec::new();
        let mut previous_live = false;
        for (index, row) in ordered.into_iter().enumerate() {
            let live = row.live();
            let starts_recent = !(detailed || live) && index > 0 && previous_live;
            previous_live = live;
            if !(detailed || live) {
                children.push(self.home_session_compact_row(row, starts_recent, icons, now));
                continue;
            }
            let age = age_short(row.last_ms, now);
            let model = row.row.model_label.clone();
            let effort = row.row.shown_effort().map(str::to_string);
            let tooltip = row.row.model_tooltip.clone();
            let mut description: Vec<AnyElement> = Vec::new();
            if !model.is_empty() {
                let el = div().id(SharedString::from(format!("home-session-models-{index}"))).child(model.clone());
                let el = if tooltip.len() > 1 {
                    let entries = tooltip
                        .iter()
                        .map(|e| match e {
                            tm_core::sessions::TooltipEntry::Full(text) => {
                                crate::views::limits::nodes::Entry::full(text.clone())
                            }
                            tm_core::sessions::TooltipEntry::Row(a, b, c) => {
                                crate::views::limits::nodes::Entry::row(&[a, b, c])
                            }
                        })
                        .collect();
                    crate::views::limits::render::with_tooltip(el, entries, None, false)
                } else {
                    el
                };
                description.push(el.into_any_element());
            }
            let mut texts: Vec<String> = Vec::new();
            if let Some(effort) = effort {
                texts.push(effort);
            }
            if let Some(n) = row.grok_count {
                texts.push(t_with("sessions.grokBotCount", &[("count", &n.to_string())]).to_string());
            }
            if !age.is_empty() && age != "<1m" {
                texts.push(age);
            }
            for text in texts {
                if !description.is_empty() {
                    description.push(div().child(" · ").into_any_element());
                }
                description.push(div().child(text).into_any_element());
            }
            let status = home_session_status(&row.row, index, self.settings.home.context_shows_used());
            let device = row
                .remote
                .as_ref()
                // `sessionDeviceNode` (`bindOverflow`)
                .map(|d| {
                    crate::shell::marquee(format!("home-session-device-{}", row.key), d.name.clone())
                        .flex_none()
                        .max_w(px(90.))
                        .into_any_element()
                });
            children.push(
                div()
                    .id(SharedString::from(format!("home-session-row-{}", row.key)))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        list_row()
                            .gap(px(7.))
                            .child(mark_cell(render_mark(session_mark(&row.client, icons))))
                            .child(state_glyph(row.state))
                            // `.home-list-name` (`bindHoverMarquee`)
                            .child(session_list_name(&row.key, row.name))
                            .child(list_value(compact_tokens(row.value))),
                    )
                    .when(!description.is_empty() || status.is_some() || device.is_some(), |el| {
                        // `.home-session-meta`
                        el.child(
                            div()
                                .flex()
                                .min_w_0()
                                .items_center()
                                .gap(px(6.))
                                .pl(px(34.))
                                .text_size(theme::ts(10.))
                                .text_color(theme::readable_muted())
                                .children(device)
                                .child(
                                    div().flex().min_w_0().overflow_hidden().whitespace_nowrap().children(description),
                                )
                                .children(status),
                        )
                    })
                    .into_any_element(),
            );
        }
        self.home_session_module_shell(meta, children, cx)
    }

    fn home_session_module_shell(
        &self,
        meta: Option<String>,
        children: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        self.home_module_shell("session", "home.sessions", View::Sessions, meta, module_body().children(children), cx)
    }

    /// `.home-session-row.is-compact`: one line (name, device, age, tokens).
    fn home_session_compact_row(&self, row: SessionRow, starts_recent: bool, icons: bool, now: i64) -> AnyElement {
        {
            let line = list_row()
                .gap(px(7.))
                .child(mark_cell(render_mark(session_mark(&row.client, icons))))
                .child(state_glyph(row.state))
                .child(session_list_name(&row.key, row.name).text_color(theme::readable_muted()))
                .children(row.remote.as_ref().map(|d| {
                    crate::shell::marquee(format!("home-session-device-{}", row.key), d.name.clone())
                        .flex_none()
                        .max_w(px(80.))
                        .text_size(theme::ts(10.))
                        .text_color(theme::readable_muted())
                        .child(d.name.clone())
                }))
                .child(list_aux(age_short(row.last_ms, now)))
                .child(list_value(compact_tokens(row.value)).text_color(theme::readable_muted()));
            let line = line.id(SharedString::from(format!("home-session-row-{}", row.key)));
            if starts_recent {
                // `.home-session-row.starts-recent` with its "Recent" heading.
                return div()
                    .flex()
                    .flex_col()
                    .mt(px(4.))
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(theme::row_divider())
                    .child(
                        div()
                            .mb(px(2.))
                            .text_size(theme::ts(9.))
                            .line_height(theme::ts(10.8))
                            .text_color(theme::readable_muted())
                            .child(t("session.recent")),
                    )
                    .child(line)
                    .into_any_element();
            }
            line.into_any_element()
        }
    }
}

/// `sessionStatusNode` with the `home-session` prefix: the context gauge
/// while live, else the prompt-cache estimate (each with its tooltip).
fn home_session_status(row: &tm_core::sessions::SessionRow, index: usize, show_used: bool) -> Option<AnyElement> {
    use crate::views::limits::nodes::Entry;
    let status = row.status_row();
    let cache = status.prompt_cache.map(|c| c.2);
    let tooltip = |context: Option<&tm_core::session_live::ContextReading>| {
        let mut entries = Vec::new();
        if let Some(c) = context.filter(|c| c.context_tokens > 0 && c.context_window > 0) {
            entries.push(Entry::full(format!(
                "{} / {}",
                compact_tokens(c.context_tokens),
                compact_tokens(c.context_window)
            )));
        }
        if let Some(m) = cache {
            entries.push(Entry::full(t_with("session.cacheEstimateTooltip", &[("minutes", &m.to_string())])));
        }
        entries
    };
    if let Some(context) = status.context {
        // `sessionContextMetric`
        let percent = if show_used { context.percent_used } else { context.percent_left };
        let tone = match context.tone {
            "low" => Some(theme::orange()),
            "caution" => Some(theme::yellow()),
            _ => None,
        };
        let el = div()
            .id(SharedString::from(format!("home-session-context-{index}")))
            .ml_auto()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .text_color(tone.unwrap_or(theme::muted()))
            .child(
                div()
                    .w(px(16.))
                    .h(px(3.))
                    .rounded(px(2.))
                    .overflow_hidden()
                    .bg(alpha(theme::overlay_rgb(), 0.18))
                    .child(
                        div()
                            .h_full()
                            .w(relative(percent as f32 / 100.))
                            .bg(tone.unwrap_or(alpha(theme::overlay_rgb(), 0.5))),
                    ),
            )
            .child(div().min_w(px(16.)).text_right().font_features(tabular_nums()).child(format!("{percent}%")));
        return Some(
            crate::views::limits::render::with_tooltip(el, tooltip(Some(&context)), None, false).into_any_element(),
        );
    }
    let minutes = cache?;
    let el = div()
        .id(SharedString::from(format!("home-session-cache-{index}")))
        .ml_auto()
        .flex_none()
        .text_color(theme::muted())
        .child(t_with("session.cacheEstimate", &[("minutes", &minutes.to_string())]));
    Some(
        crate::views::limits::render::with_tooltip(el, tooltip(status.context_snapshot.as_ref()), None, false)
            .into_any_element(),
    )
}

impl TokenMonitor {
    /// Upstream keeps the TOTAL TOKENS panel above Home (no `.home-mode`
    /// rule hides it).
    pub(crate) fn home_shows_total(&self) -> bool {
        true
    }
}

/// `iconKindFor(…, 'session')`: the client icon, else a dot in its colour.
fn session_mark(client: &str, icons: bool) -> Mark {
    match catalog::client(client).filter(|_| icons) {
        Some(v) => Mark::Icon(brand_icon(v.icon)),
        None => Mark::Dot(vendor_fill(client)),
    }
}

/// `.home-session-state` (`sessionStateMarkup`): an open ring while
/// running, the closed ring with a tick once the turn ended, two orange bars
/// while waiting for the user, a faint dot when idle.
fn state_glyph(state: ActivityState) -> Div {
    let cell = div().size(px(10.)).mt(px(1.)).flex_none().relative().flex().items_center().justify_center();
    match state {
        ActivityState::Running => cell.child(
            div()
                .size(px(8.5))
                .rounded_full()
                // The open ring: three sides drawn, the gap on the right.
                .border_t(px(1.5))
                .border_l(px(1.5))
                .border_b(px(1.5))
                .border_color(theme::text()),
        ),
        ActivityState::Ended => cell.child(
            div()
                .size(px(8.5))
                .rounded_full()
                .border(px(1.5))
                .border_color(theme::muted())
                .flex()
                .items_center()
                .justify_center()
                .child(svg().path(crate::assets::ui_icon("actions", "check")).size(px(6.)).text_color(theme::muted())),
        ),
        ActivityState::Waiting => cell
            .gap(px(2.5))
            .child(div().w(px(1.8)).h(px(7.)).rounded(px(1.)).bg(theme::orange()))
            .child(div().w(px(1.8)).h(px(7.)).rounded(px(1.)).bg(theme::orange())),
        ActivityState::Idle => cell.child(div().size(px(5.)).rounded_full().bg(alpha(theme::overlay_rgb(), 0.22))),
    }
}

/// `.home-module-body`
fn module_body() -> Div {
    div().flex().flex_col().min_w_0().gap(px(6.))
}

/// `.home-list-row`
fn list_row() -> Div {
    div().flex().min_w_0().items_center().gap(px(8.))
}

/// The 10px mark column.
fn mark_cell(mark: AnyElement) -> Div {
    div().w(px(10.)).flex_none().flex().items_center().justify_center().child(mark)
}

/// `.home-list-mark` (dot) or `.home-list-mark.row-icon`.
fn render_mark(mark: Mark) -> AnyElement {
    match mark {
        Mark::Icon(path) => svg().path(path).size(px(10.)).flex_none().text_color(theme::text()).into_any_element(),
        Mark::Dot(color) => div().size(px(6.)).rounded_full().bg(color).into_any_element(),
    }
}

/// `.home-list-name` in a `.home-session-row`: the hover marquee.
fn session_list_name(key: &str, name: impl Into<SharedString>) -> Stateful<Div> {
    crate::shell::marquee(format!("home-session-name-{key}"), name)
        .flex_1()
        .text_size(theme::ts(11.))
        .line_height(theme::ts(13.2))
        .text_color(theme::text())
}

/// `.home-list-name`
fn list_name(name: impl Into<SharedString>) -> Div {
    div()
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(theme::ts(11.))
        .line_height(theme::ts(13.2))
        .text_color(theme::text())
        .child(name.into())
}

/// `.home-list-value`
fn list_value(value: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .min_w(px(42.))
        .flex()
        .justify_end()
        .text_size(theme::ts(11.))
        .line_height(theme::ts(11.))
        .text_color(theme::text())
        .font_features(tabular_nums())
        .child(value.into())
}

/// `.home-list-aux`
fn list_aux(value: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .min_w(px(31.))
        .flex()
        .justify_end()
        .text_size(theme::ts(10.))
        .line_height(theme::ts(10.))
        .text_color(theme::readable_muted())
        .font_features(tabular_nums())
        .child(value.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{DEFAULT_HIDDEN_HOME_MODULES, DEFAULT_HOME_MODULE_ORDER};

    #[::core::prelude::v1::test]
    fn module_order_and_hidden() {
        assert_eq!(
            home_module_ids(DEFAULT_HOME_MODULE_ORDER, DEFAULT_HIDDEN_HOME_MODULES),
            ["limits", "model", "session", "trends", "subscriptions"]
        );
        assert_eq!(
            home_module_ids("device,bogus,tool", ""),
            ["device", "tool", "limits", "model", "session", "trends", "subscriptions"]
        );
        assert_eq!(home_module_ids(DEFAULT_HOME_MODULE_ORDER, &KNOWN_MODULES.join(",")).len(), 7);
    }

    #[::core::prelude::v1::test]
    fn short_ages() {
        assert_eq!(age_short(1_000, 20_000), "<1m");
        assert_eq!(age_short(0, 20_000), "");
        assert_eq!(age_short(1, 3 * 3_600_000), "3h");
    }
}
