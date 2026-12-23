//! M8d Status view (`renderServiceStatus` in renderer `app.js`, `.service-
//! status-*` in `styles.css`): one row per visible status provider (mark,
//! name, tone pill; incident headline; counts + "checked … ago"), clicking a
//! row opens the official page. A 1s ticker refreshes the "ago" labels and
//! re-checks after `serviceStatusRefreshMs` (0 = Manual).

use std::cell::RefCell;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::service_status::{self as ss, ProviderStatus, Snapshot, prefs};
use crate::theme::{self, alpha};
use crate::views::View;

#[derive(Default)]
struct StatusState {
    /// `state.serviceStatus`
    snapshot: Option<Snapshot>,
    /// `state.serviceStatusBusy`
    busy: bool,
    /// `state.serviceStatusTicker`
    ticker: Option<Task<()>>,
}

thread_local! {
    static STATE: RefCell<StatusState> = RefCell::new(StatusState::default());
}

fn with<R>(f: impl FnOnce(&mut StatusState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// The main process's `serviceStatusClient` (limits transport).
fn client() -> &'static ss::Client {
    static CLIENT: OnceLock<ss::Client> = OnceLock::new();
    CLIENT.get_or_init(|| ss::Client::new(Arc::new(tm_limits::http::HttpClient::for_env(&tm_limits::process_env()))))
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `formatAgo(ms)`
fn format_ago(ms: i64) -> SharedString {
    let (unit, n) = ss::ago_bucket(ms);
    t_with(&format!("serviceStatus.ago{unit}"), &[("n", &n.to_string())])
}

/// `serviceStatusLabel(status)`
fn status_label(status: &str) -> SharedString {
    t(match status {
        "ok" => "serviceStatus.ok",
        "degraded" => "serviceStatus.degraded",
        "outage" => "serviceStatus.outage",
        _ => "serviceStatus.unknown",
    })
}

/// `serviceStatusMeta(provider)`: counts, not names (the names overflow).
fn status_meta(p: &ProviderStatus) -> String {
    let mut parts: Vec<String> = Vec::new();
    let affected = ss::affected_component_names(&p.component_issues).len();
    if affected > 0 {
        parts.push(t_with("serviceStatus.components", &[("count", &affected.to_string())]).to_string());
    }
    if p.incident_count > 0 {
        parts.push(t_with("serviceStatus.incidents", &[("count", &p.incident_count.to_string())]).to_string());
    }
    if p.maintenance_count > 0 {
        parts.push(t_with("serviceStatus.maintenance", &[("count", &p.maintenance_count.to_string())]).to_string());
    }
    if !parts.is_empty() {
        return parts.join(" · ");
    }
    // "No ongoing issues" only reads true for a healthy provider.
    if p.status == "ok" { t("serviceStatus.noIssues").to_string() } else { String::new() }
}

/// A placeholder row before (or without) a check.
fn placeholder(p: &ss::Provider, busy: bool) -> ProviderStatus {
    ProviderStatus {
        description: t(if busy { "serviceStatus.loading" } else { "serviceStatus.notChecked" }).to_string(),
        error: None,
        ..ss::summarize::failed(p, "", "")
    }
}

impl TokenMonitor {
    /// `visibleServiceProviderIds()`
    fn visible_service_provider_ids(&self) -> Vec<&'static str> {
        prefs::visible_order(&self.settings.service_provider_display_order, &self.settings.hidden_service_providers)
    }

    /// `serviceStatusRows()`
    fn service_status_rows(&self) -> Vec<ProviderStatus> {
        let (snapshot, busy) = with(|s| (s.snapshot.clone(), s.busy));
        self.visible_service_provider_ids()
            .into_iter()
            .filter_map(ss::provider)
            .map(|p| {
                snapshot
                    .as_ref()
                    .and_then(|snap| snap.providers.iter().find(|r| r.id == p.id).cloned())
                    .unwrap_or_else(|| placeholder(p, busy))
            })
            .collect()
    }

    /// Whether a status check is in flight (the refresh button spins).
    pub(crate) fn service_status_busy(&self) -> bool {
        with(|s| s.busy)
    }

    /// `refreshServiceStatus({ force })`
    pub(crate) fn refresh_service_status(&mut self, force: bool, cx: &mut Context<Self>) {
        if with(|s| s.busy) {
            return;
        }
        let ids: Vec<String> = self.visible_service_provider_ids().into_iter().map(String::from).collect();
        with(|s| s.busy = true);
        cx.notify();
        let task = cx.background_executor().spawn({
            let ids = ids.clone();
            async move { client().get(force, Some(&ids), now_ms()) }
        });
        cx.spawn(async move |this, cx| {
            let snapshot = task.await;
            with(|s| {
                s.snapshot = Some(snapshot);
                s.busy = false;
            });
            let _ = this.update(cx, |this, cx| {
                cx.notify();
                // Providers shown while the check ran are fetched now.
                if this.visible_service_provider_ids().iter().any(|id| !ids.iter().any(|i| i == id)) {
                    this.refresh_service_status(true, cx);
                }
            });
        })
        .detach();
    }

    /// `refreshStatusViewManually()`: the refresh button on the Status view.
    pub(crate) fn refresh_status_view_manually(&mut self, cx: &mut Context<Self>) {
        self.refresh_service_status(true, cx);
    }

    /// `maybeFetchServiceStatus()`
    fn maybe_fetch_service_status(&mut self, cx: &mut Context<Self>) {
        if with(|s| s.busy) || self.visible_service_provider_ids().is_empty() {
            return;
        }
        let checked = with(|s| s.snapshot.as_ref().map(|snap| ss::parse_ms(&snap.checked_at)));
        let Some(checked) = checked else {
            self.refresh_service_status(false, cx);
            return;
        };
        // `serviceStatusRefreshMs`; 0 = Manual.
        let interval = self.settings.service_status_refresh_ms;
        if interval > 0 && now_ms() - checked >= interval as i64 {
            self.refresh_service_status(false, cx);
        }
    }

    /// `ensureServiceStatusTicker()`: a 1s tick while the view shows.
    fn ensure_service_status_ticker(&mut self, cx: &mut Context<Self>) {
        if with(|s| s.ticker.is_some()) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let alive = this.update(cx, |this, cx| {
                    // `onServiceStatusTick`
                    if this.view != View::Status || this.settings_open {
                        with(|s| s.ticker = None);
                        return false;
                    }
                    this.maybe_fetch_service_status(cx);
                    cx.notify();
                    true
                });
                if !matches!(alive, Ok(true)) {
                    break;
                }
            }
        });
        with(|s| s.ticker = Some(task));
        self.maybe_fetch_service_status(cx);
    }

    /// `#serviceStatusPanel` (`renderServiceStatus`).
    pub(crate) fn render_status(&mut self, cx: &mut Context<Self>) -> AnyElement {
        self.ensure_service_status_ticker(cx);
        let language = crate::i18n::resolved_language();
        let show_icons = self.settings.show_tool_icons;
        let now = now_ms();
        let rows: Vec<AnyElement> = self
            .service_status_rows()
            .iter()
            .map(|source| status_row(&ss::localize_provider(source, language), show_icons, now))
            .collect();
        let panel = div()
            .id("service-status-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .overflow_y_scroll()
            .pr(px(2.));
        if rows.is_empty() {
            // `.service-status-empty`
            return panel
                .child(
                    div()
                        .py(px(12.))
                        .text_size(theme::ts(11.))
                        .text_color(theme::muted())
                        .child(t("serviceStatus.allHidden")),
                )
                .into_any_element();
        }
        panel.children(rows).into_any_element()
    }
}

/// `.service-status-row`
fn status_row(p: &ProviderStatus, show_icons: bool, now: i64) -> AnyElement {
    let url = p.page_url.clone();
    let (pill_border, pill_text) = match p.status.as_str() {
        "ok" => (Rgba { a: 0.28, ..theme::success() }, theme::success()),
        "degraded" => (rgba(0xf1d97352), theme::yellow()),
        "outage" => (rgba(0xf477886b), theme::red()),
        _ => (alpha(theme::line_rgb(), 0.14), theme::muted()),
    };
    let headline = ss::status_headline(p);
    let meta = status_meta(p);
    let checked = (!p.checked_at.is_empty()).then(|| format_ago(now - ss::parse_ms(&p.checked_at)));
    let meta_line = match (meta.is_empty(), checked) {
        (_, None) => meta,
        (true, Some(c)) => c.to_string(),
        (false, Some(c)) => format!("{meta} · {c}"),
    };
    // Upstream's `aria-description` (open-page hint + affected names) has
    // no GPUI counterpart; the meta line carries the affected count.
    div()
        .id(SharedString::from(format!("service-status-row-{}", p.id)))
        .test_support()
        .flex()
        .flex_col()
        .w_full()
        .min_w_0()
        .gap(px(5.))
        .pb(px(12.))
        .border_b_1()
        .border_color(theme::row_divider())
        .cursor_pointer()
        .on_click(move |_, _, cx| cx.open_url(&url))
        .child(
            // `.service-status-head`
            div()
                .flex()
                .min_w_0()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .child(
                    div()
                        .flex()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .when(show_icons, |el| {
                            let icon = crate::views::limits::provider_icon(ss::icon_id(&p.id));
                            el.child(
                                svg()
                                    .path(crate::assets::brand_icon(icon))
                                    .size(px(14.))
                                    .flex_none()
                                    .text_color(theme::text()),
                            )
                        })
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::ts(12.))
                                .font_weight(FontWeight(650.))
                                .text_color(theme::text())
                                .child(p.label.clone()),
                        ),
                )
                .child(
                    // `.service-status-pill`
                    div()
                        .flex_none()
                        .px(px(6.))
                        .py(px(2.))
                        .border_1()
                        .border_color(pill_border)
                        .rounded(px(6.))
                        .text_size(theme::ts(9.))
                        .line_height(relative(1.1))
                        .text_color(pill_text)
                        .child(status_label(&p.status)),
                ),
        )
        .child(
            div()
                .truncate()
                .text_size(theme::ts(11.))
                .line_height(relative(1.25))
                .text_color(theme::text())
                .child(if headline.is_empty() { t("serviceStatus.unknown").to_string() } else { headline }),
        )
        .child(
            div()
                .truncate()
                .text_size(theme::ts(10.))
                .line_height(relative(1.2))
                .text_color(theme::muted())
                .child(meta_line),
        )
        .into_any_element()
}
