//! Home overview (upstream `renderHome` and the `renderHome*Module`
//! functions in `renderer/app.js`, `homeOverview.js` and
//! `homeModulePreferences.js`; styles under `.home-panel` / `.home-module`).
//!
//! Ported modules: Tools, Models, Sessions, Devices. Limits (M5), Trends'
//! activity heatmap, Subscriptions (M8) and plugin modules are skipped until
//! their data exists; their place in the saved order is kept.

use std::collections::BTreeMap;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog;
use tm_core::device::{self, OsMark, UNATTRIBUTED_KEY, compact_tokens};
use tm_core::model_vendor;
use tm_core::usage::{Period, Session};

use crate::app::{DataState, TokenMonitor};
use crate::assets::brand_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::{tabular_nums, vendor_fill};
use crate::views::View;
use crate::views::devices::{local_device, now_ms, you_badge};

#[path = "home_limits.rs"]
mod home_limits;

const KNOWN_MODULES: [&str; 7] = ["limits", "tool", "model", "session", "device", "trends", "subscriptions"];
/// `RUNNING_WINDOW_MS` (`sessionLive.js`).
const RUNNING_WINDOW_MS: i64 = 10 * 60 * 1000;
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

/// `iconKindFor(…, 'tool')` on Home.
fn client_mark(client: &str, icons: bool) -> Mark {
    match catalog::client(client).filter(|_| icons) {
        Some(v) => Mark::Icon(brand_icon(v.icon)),
        None => Mark::Dot(neutral_mark()),
    }
}

/// `iconKindFor(…, 'model')`: the vendor mark, else Token Monitor's.
fn model_mark(model: &str, icons: bool) -> Mark {
    if !icons || model == "unknown" {
        return Mark::Dot(neutral_mark());
    }
    let icon = model_vendor::model_vendor_for(model)
        .and_then(model_vendor::vendor_mark)
        .map(|(icon, _)| icon)
        .unwrap_or("token-monitor");
    Mark::Icon(brand_icon(icon))
}

/// `homeToolRows(homeToolSourceRows(period), period.totalTokens, count)`.
fn tool_rows(period: &Period, limit: usize, icons: bool) -> Vec<SplitRow> {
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
            mark: client_mark(&key, icons),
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
fn model_rows(period: &Period, limit: usize, icons: bool) -> Vec<SplitRow> {
    if period.models.is_empty() {
        return tool_rows(period, limit, icons);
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
            mark: model_mark(name, icons),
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

/// A Home session line (`recentSessionRows`, without live-transcript state).
struct SessionRow {
    key: String,
    client: String,
    name: String,
    model: String,
    value: u64,
    last_ms: i64,
    running: bool,
}

impl TokenMonitor {
    /// `accountingSessionSources` + `selectRecentSessionRows`: Month and
    /// Today sessions by last use, the cap plus any running beyond it.
    fn home_session_rows(&self, cap: usize, now: i64) -> Vec<SessionRow> {
        let mut by_key: BTreeMap<&str, &Session> = BTreeMap::new();
        for period in [&self.summary.month, &self.summary.today] {
            for (key, session) in &period.sessions {
                if session.last_active_ms.or(session.first_active_ms).is_some() {
                    by_key.entry(key.as_str()).or_insert(session);
                }
            }
        }
        let mut rows: Vec<SessionRow> = by_key
            .into_iter()
            .map(|(key, s)| {
                let last_ms = s.last_active_ms.or(s.first_active_ms).unwrap_or(0);
                let name = [s.title.trim(), s.project_label.trim()]
                    .into_iter()
                    .find(|v| !v.is_empty())
                    .map(String::from)
                    .unwrap_or_else(|| {
                        let id: String = s.session_id.chars().take(12).collect();
                        if id.is_empty() { "—".into() } else { id }
                    });
                SessionRow {
                    key: key.to_string(),
                    client: s.client.clone(),
                    name,
                    model: s.top_model().unwrap_or_default().to_string(),
                    value: s.totals.tokens,
                    last_ms,
                    running: now - last_ms <= RUNNING_WINDOW_MS,
                }
            })
            .collect();
        rows.sort_by_key(|a| std::cmp::Reverse(a.last_ms));
        rows.into_iter().enumerate().filter(|(i, r)| *i < cap || r.running).map(|(_, r)| r).collect()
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
                "limits" => Some(self.home_limits_module(loading, cx)),
                // Limits (M5), Trends' heatmap and Subscriptions (M8) are not
                // ported yet.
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
        let rows = (0..count.min(GHOST_ROWS)).map(|i| {
            list_row()
                .child(mark_cell(
                    div().size(px(6.)).rounded_full().bg(alpha(theme::line_rgb(), 0.14)).into_any_element(),
                ))
                .child(div().flex_1().min_w_0().child(ghost(if i % 2 == 1 { 68. } else { 92. }, 7.)))
                .child(div().min_w(px(42.)).flex().justify_end().child(ghost(34., 7.)))
                .when(kind != "device", |el| el.child(div().min_w(px(31.)).flex().justify_end().child(ghost(24., 6.))))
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
            return self.home_ghost_module(kind, title, view, &t("home.usageCollecting"), count, cx);
        }
        let period = self.aliased_period();
        let period = period.as_ref();
        let rows = if kind == "tool" { tool_rows(period, count, icons) } else { model_rows(period, count, icons) };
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
                &t("home.usageCollecting"),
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
        let body = module_body().children(all.into_iter().take(count).map(|(_, d)| {
            let local = local_id.as_deref() == Some(d.device_id.as_str());
            let color = rgb(if d.stale { device::DEVICE_STALE_COLOR } else { device::DEVICE_ACCENT });
            let mark = match OsMark::for_platform(&d.platform).filter(|_| icons) {
                Some(os) => Mark::Icon(os.icon_path().into()),
                None => Mark::Dot(if d.stale { color } else { neutral_mark() }),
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
    fn home_session_module(&self, loading: bool, cx: &mut Context<Self>) -> AnyElement {
        let icons = self.settings.show_tool_icons;
        let count = self.settings.home_module_count("session");
        if loading {
            return self.home_ghost_module(
                "session",
                "home.sessions",
                View::Sessions,
                &t("home.usageCollecting"),
                count,
                cx,
            );
        }
        let now = now_ms();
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
        let running = rows.iter().filter(|r| r.running).count();
        let meta =
            (running > 0).then(|| t_with("home.runningSessions", &[("count", &running.to_string())]).to_string());
        let (live, quiet): (Vec<_>, Vec<_>) = rows.into_iter().partition(|r| r.running);
        let has_live = !live.is_empty();
        let mut children: Vec<AnyElement> = Vec::new();
        for row in live {
            let age = age_short(row.last_ms, now);
            let details: Vec<String> = [row.model.clone(), if age != "<1m" { age } else { String::new() }]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect();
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
                            .child(state_glyph(true))
                            .child(list_name(row.name))
                            .child(list_value(compact_tokens(row.value))),
                    )
                    .when(!details.is_empty(), |el| {
                        // `.home-session-meta`
                        el.child(
                            div()
                                .pl(px(17.))
                                .text_size(theme::ts(10.))
                                .text_color(theme::readable_muted())
                                .min_w_0()
                                .truncate()
                                .child(details.join(" · ")),
                        )
                    })
                    .into_any_element(),
            );
        }
        for (index, row) in quiet.into_iter().enumerate() {
            let starts_recent = has_live && index == 0;
            let line = list_row()
                .gap(px(7.))
                .child(mark_cell(render_mark(session_mark(&row.client, icons))))
                .child(state_glyph(false))
                .child(list_name(row.name).text_color(theme::readable_muted()))
                .child(list_aux(age_short(row.last_ms, now)))
                .child(list_value(compact_tokens(row.value)).text_color(theme::readable_muted()));
            let line = line.id(SharedString::from(format!("home-session-row-{}", row.key)));
            if starts_recent {
                // `.home-session-row.starts-recent` with its "Recent" heading.
                children.push(
                    div()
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
                        .into_any_element(),
                );
            } else {
                children.push(line.into_any_element());
            }
        }
        self.home_module_shell("session", "home.sessions", View::Sessions, meta, module_body().children(children), cx)
    }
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

/// `.home-session-state`: a ring while running, a faint dot when idle.
fn state_glyph(running: bool) -> Div {
    let cell = div().size(px(10.)).flex_none().flex().items_center().justify_center();
    if running {
        cell.child(div().size(px(9.)).rounded_full().border(px(1.5)).border_color(theme::text()))
    } else {
        cell.child(div().size(px(5.)).rounded_full().bg(alpha(theme::overlay_rgb(), 0.22)))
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
