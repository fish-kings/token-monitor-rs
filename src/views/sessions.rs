//! Sessions view and Session Details (upstream `renderer/sessionRows.js`,
//! `sessionToolFilter.js`, `breakdownSearch.js`, `sessionDetail.js` and the
//! session parts of `renderer/app.js`: `renderRows`, `updateRow`,
//! `renderSessionToolSubtotal`, `renderSessionPager`, `renderSessionDetail`).
//!
//! Pure presentation rules live in `tm_core::sessions`; this file draws them.

use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::sessions::{self as rules, Clock, SessionRow, SortOrder};
use tm_core::usage::Session;
use tm_core::{PeriodKind, catalog, format};

use crate::app::{DataState, TokenMonitor};
use crate::assets::{brand_icon, ui_icon};
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::ui::{empty_message, tabular_nums, vendor_fill};

/// The session Session Details is showing (`state.openSession`).
#[derive(Debug, Clone, PartialEq)]
pub struct OpenSession {
    pub key: String,
    pub period: PeriodKind,
}

#[derive(Default)]
pub struct SessionsState {
    /// `state.sessionSort`
    pub sort: SortOrder,
    /// `breakdownSearch` expanded state and committed query.
    pub search_open: bool,
    pub query: String,
    search_input: Option<Entity<InputState>>,
    _search_subscription: Option<Subscription>,
    /// `state.sessionToolFilter` (None = All).
    pub tool_filter: Option<String>,
    /// `state.sessionPage`
    pub page: usize,
    pub open_session: Option<OpenSession>,
    /// The id the copy button last copied (shows ✓ until the page changes).
    copied: Option<String>,
}

/// The local UTC offset for clock labels.
fn utc_offset_secs() -> i32 {
    chrono::Local::now().offset().local_minus_utc()
}

fn clock() -> Clock {
    let now_ms =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    Clock { now_ms, utc_offset_secs: utc_offset_secs() }
}

/// The rows the list shows, plus what the chrome around it needs.
struct ListModel {
    /// Rows after the tool filter and search, before paging.
    rows: Vec<SessionRow>,
    /// Tools offered by the filter strip (empty = hidden).
    tools: Vec<String>,
    /// Rows before search, for the subtotal fallback.
    tool_rows: Vec<SessionRow>,
}

impl TokenMonitor {
    fn sessions_open_session(&self) -> Option<(&OpenSession, Option<&Session>)> {
        let open = self.sessions.open_session.as_ref()?;
        Some((open, self.current_period().sessions.get(&open.key)))
    }

    /// `renderRows` for the session breakdown.
    fn sessions_list_model(&mut self) -> ListModel {
        let rows = rules::rows_for_period(&self.aliased_period(), clock(), self.sessions.sort);
        let tools = rules::tool_filter_clients(&rows);
        // `sessionToolFilter.render`: a filter whose tool left the list resets.
        if let Some(filter) = &self.sessions.tool_filter
            && !tools.contains(filter)
        {
            self.sessions.tool_filter = None;
            self.sessions.page = 0;
        }
        let tool_rows = rules::filter_by_tool(rows, self.sessions.tool_filter.as_deref());
        let query = if self.sessions.search_open { self.sessions.query.trim().to_string() } else { String::new() };
        let rows = rules::filter_by_query(tool_rows.clone(), &query);
        ListModel { rows, tools, tool_rows }
    }

    pub(crate) fn render_sessions(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if self.sessions.open_session.is_some() {
            return self.render_session_detail(cx);
        }
        let model = self.sessions_list_model();
        let page = rules::page(model.rows.len(), self.sessions.page, rules::PAGE_SIZE);
        self.sessions.page = page.page;
        let query = self.sessions.query.trim().to_string();

        let list: AnyElement = if model.rows.is_empty() {
            if self.sessions.search_open && !query.is_empty() {
                self.render_search_empty(&query, cx)
            } else {
                empty_message(t(match self.data {
                    DataState::Loading => "home.usageCollecting",
                    _ => "home.noSessions",
                }))
            }
        } else {
            let max = model.rows.iter().map(|r| r.value).max().unwrap_or(0);
            let visible = model.rows[page.range()].to_vec();
            // `.shell.session-mode .breakdown`
            div()
                .id("breakdown")
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .gap(px(4.))
                .overflow_y_scroll()
                .mt(px(-5.))
                .mx(px(-6.))
                .pt(px(5.))
                .pl(px(6.))
                .pr(px(8.))
                .children(
                    visible
                        .into_iter()
                        .enumerate()
                        .map(|(i, row)| self.render_session_row(page.start + i, row, max, cx))
                        .collect::<Vec<_>>(),
                )
                .into_any_element()
        };

        let subtotal = self
            .sessions
            .tool_filter
            .clone()
            .map(|client| self.render_tool_subtotal(&client, &model.tool_rows).into_any_element());

        div()
            .id("sessions")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .when(self.sessions.search_open, |el| el.child(self.render_search_host(cx)))
            .children(subtotal)
            .child(list)
            .when(!model.tools.is_empty(), |el| el.child(self.render_tool_filter(&model.tools, cx)))
            .when(page.paginated, |el| el.child(self.render_pager(page, cx)))
            .into_any_element()
    }

    /// `.row.session-row`
    fn render_session_row(&self, index: usize, row: SessionRow, max: u64, cx: &mut Context<Self>) -> AnyElement {
        let interactive = row.detail_available();
        let vendor = catalog::client(&row.client);
        let fill = vendor_fill(&row.client);
        let subtitle = row.display_subtitle(vendor.is_none());
        let detail = row.shown_detail().to_string();
        let fraction = rules::bar_fraction(row.value, max);
        let key = row.key.clone();
        let group: SharedString = format!("session-row-{index}").into();

        // `.row-mark`: the tool's icon, or a coloured dot without one.
        let mark = match vendor.filter(|_| self.settings.show_tool_icons) {
            Some(v) => svg()
                .path(brand_icon(v.icon))
                .size(px(11.))
                .mt(px(2.))
                .flex_none()
                .text_color(theme::text())
                .into_any_element(),
            None => div().size(px(8.)).mt(px(3.)).flex_none().rounded_full().bg(fill).into_any_element(),
        };
        let line = |text: String| {
            div()
                .text_size(theme::ts(10.))
                .line_height(theme::ts(12.))
                .text_color(theme::muted())
                .truncate()
                .child(text)
        };

        div()
            .id(SharedString::from(format!("session-row-{index}")))
            .test_support()
            .group(group.clone())
            .relative()
            .flex()
            .flex_col()
            .gap(px(5.))
            .pb(px(11.))
            .border_b_1()
            .border_color(theme::row_divider())
            .when(interactive, |el| {
                // `.row[role="button"]::before`: the hover wash.
                el.cursor_pointer()
                    .child(
                        div()
                            .absolute()
                            .top(px(-5.))
                            .left(px(-6.))
                            .right(px(-6.))
                            .bottom(px(3.))
                            .rounded(px(8.))
                            .group_hover(group.clone(), |s| s.bg(alpha(theme::overlay_rgb(), 0.06))),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.sessions.open_session = Some(OpenSession { key: key.clone(), period: this.period });
                        this.sessions.copied = None;
                        cx.notify();
                    }))
            })
            .child(
                // `.row-head`
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .text_size(theme::ts(12.))
                    .child(
                        // `.row-name`
                        div().flex().flex_1().min_w_0().items_start().gap(px(7.)).child(mark).child(
                            // `.row-label`
                            div()
                                .flex()
                                .flex_col()
                                .flex_1()
                                .min_w_0()
                                .gap(px(1.))
                                .child(div().text_color(theme::text()).truncate().child(row.name.clone()))
                                .when(!subtitle.is_empty(), |el| el.child(line(subtitle)))
                                .when(!row.activity.is_empty(), |el| el.child(line(row.activity.clone())))
                                .when(!detail.is_empty(), |el| el.child(line(detail).opacity(0.84))),
                        ),
                    )
                    .child(
                        // `.row-metrics`
                        div()
                            .flex()
                            .flex_col()
                            .flex_none()
                            .items_end()
                            .min_w(px(66.))
                            .gap(px(2.))
                            .child(
                                div()
                                    .line_height(theme::ts(13.8))
                                    .text_color(theme::text())
                                    .font_features(tabular_nums())
                                    .child(format::number(row.value)),
                            )
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .line_height(theme::ts(11.))
                                    .text_color(theme::muted())
                                    .child(row_cost(row.cost, row.unpriced)),
                            ),
                    ),
            )
            .child(
                // `.shell.session-mode .bar`
                div()
                    .w_full()
                    .h(px(5.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(alpha(theme::sunken_rgb(), 0.46))
                    .child(div().h_full().w(relative(fraction)).rounded(px(3.)).bg(fill)),
            )
            .into_any_element()
    }

    /// `#sessionToolSubtotal`
    fn render_tool_subtotal(&self, client: &str, rows: &[SessionRow]) -> impl IntoElement + use<> {
        let subtotal = rules::tool_subtotal(self.current_period(), rows, client);
        div()
            .id("session-tool-subtotal")
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .pt(px(2.))
            .pr(px(2.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .text_size(theme::ts(12.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .gap(px(2.))
                    .child(div().text_color(theme::readable_muted()).truncate().child(subtotal.label))
                    .when(!subtotal.share.is_empty(), |el| {
                        el.child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(subtotal.share))
                    }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .items_end()
                    .gap(px(2.))
                    .font_features(tabular_nums())
                    .child(div().text_color(theme::text()).child(format::number(subtotal.tokens)))
                    .child(div().text_size(theme::ts(10.)).text_color(theme::muted()).child(subtotal.cost_label)),
            )
    }

    /// `#sessionToolFilter`: All plus one button per tool in the list.
    fn render_tool_filter(&self, tools: &[String], cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let current = self.sessions.tool_filter.clone();
        let button = |client: Option<String>, cx: &mut Context<Self>| {
            let pressed = current == client;
            let color = if pressed { theme::accent() } else { theme::muted() };
            let id = format!("session-tool-{}", client.as_deref().unwrap_or("all"));
            let icon = client.as_deref().and_then(catalog::client).map(|v| v.icon);
            let label =
                client.as_deref().map(catalog::client_label).unwrap_or_else(|| t("sessions.allTools").to_string());
            let target = client.clone();
            div()
                .id(SharedString::from(id))
                .test_support()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .min_w(px(26.))
                .h(px(28.))
                .px(px(4.))
                .rounded(px(4.))
                .text_size(theme::ts(10.))
                .text_color(color)
                .cursor_pointer()
                .hover(|s| if pressed { s } else { s.text_color(theme::text()) })
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    // Clicking the active tool again returns to All.
                    this.sessions.tool_filter = if this.sessions.tool_filter == target { None } else { target.clone() };
                    this.sessions.page = 0;
                    cx.notify();
                }))
                .map(|el| match icon {
                    Some(icon) => el.child(svg().path(brand_icon(icon)).size(px(13.)).text_color(color)),
                    None => el.child(label),
                })
        };
        let mut buttons = vec![button(None, cx)];
        for client in tools {
            buttons.push(button(Some(client.clone()), cx));
        }
        div()
            .id("session-tool-filter")
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .py(px(3.))
            .px(px(22.))
            .overflow_x_scroll()
            .children(buttons)
    }

    /// `.session-pager`
    fn render_pager(&self, page: rules::Page, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let button = |id: &'static str, delta: isize, disabled: bool, cx: &mut Context<Self>| {
            div()
                .id(id)
                .test_support()
                .size(px(24.))
                .flex()
                .items_center()
                .justify_center()
                .opacity(if disabled { 0.28 } else { 0.72 })
                .when(!disabled, |el| {
                    el.cursor_pointer().hover(|s| s.opacity(1.)).on_click(cx.listener(
                        move |this, _: &ClickEvent, _, cx| {
                            this.sessions.page = this.sessions.page.saturating_add_signed(delta);
                            cx.notify();
                        },
                    ))
                })
                .child(
                    svg()
                        .path(ui_icon("actions", "arrow-left"))
                        .size(px(12.))
                        .text_color(theme::muted())
                        .when(delta > 0, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
                )
        };
        div().flex().flex_none().justify_center().h(px(24.)).mt(px(-6.)).child(
            div()
                .w(px(208.))
                .flex()
                .items_center()
                .child(button("session-page-previous", -1, page.page == 0, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_center()
                        .text_size(theme::ts(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .font_features(tabular_nums())
                        .text_color(theme::muted())
                        .opacity(0.78)
                        .truncate()
                        .child(page.label()),
                )
                .child(button("session-page-next", 1, page.page + 1 >= page.page_count, cx)),
        )
    }

    // ---------------------------------------------------------------- search

    /// The search field's placeholder after a language change.
    pub(crate) fn relocalize_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(input) = self.sessions.search_input.clone() {
            input.update(cx, |state, cx| state.set_placeholder(t("sessions.search"), window, cx));
        }
    }

    fn toggle_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sessions.page = 0;
        if self.sessions.search_open {
            // `reset()`: closing clears the query.
            self.sessions.search_open = false;
            self.sessions.query.clear();
            if let Some(input) = &self.sessions.search_input {
                input.update(cx, |state, cx| state.set_value("", window, cx));
            }
            cx.notify();
            return;
        }
        self.sessions.search_open = true;
        let input = match &self.sessions.search_input {
            Some(input) => input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("sessions.search")));
                self.sessions._search_subscription =
                    Some(cx.subscribe(&input, |this, input, event: &InputEvent, cx| {
                        if matches!(event, InputEvent::Change) {
                            this.sessions.query = input.read(cx).value().to_string();
                            this.sessions.page = 0;
                            cx.notify();
                        }
                    }));
                self.sessions.search_input = Some(input.clone());
                input
            }
        };
        input.update(cx, |state, cx| state.focus(window, cx));
        cx.notify();
    }

    fn clear_session_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sessions.query.clear();
        self.sessions.page = 0;
        if let Some(input) = &self.sessions.search_input {
            input.update(cx, |state, cx| {
                state.set_value("", window, cx);
                state.focus(window, cx);
            });
        }
        cx.notify();
    }

    /// `#sessionSearchHost` (open): the field sits right under the total.
    fn render_search_host(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let has_query = !self.sessions.query.is_empty();
        div().id("session-search-host").flex_none().h(px(30.)).mt(px(-8.)).mb(px(4.)).child(
            // `.session-search`
            div()
                .h(px(30.))
                .flex()
                .items_center()
                .gap(px(6.))
                .pl(px(9.))
                .pr(px(4.))
                .border_1()
                .border_color(alpha(theme::accent_rgb(), 0.45))
                .rounded(px(8.))
                .bg(alpha(theme::sunken_rgb(), 0.34))
                .child(svg().path(ui_icon("actions", "search")).size(px(12.)).flex_none().text_color(theme::muted()))
                .child(div().flex_1().min_w_0().text_size(theme::ts(11.)).text_color(theme::text()).children(
                    self.sessions.search_input.as_ref().map(|input| {
                        Input::new(input).appearance(false).bordered(false).text_size(theme::ts(11.)).px_0().py_0()
                    }),
                ))
                .when(has_query, |el| {
                    el.child(
                        div()
                            .id("session-search-clear")
                            .test_support()
                            .size(px(22.))
                            .flex()
                            .flex_none()
                            .items_center()
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| this.clear_session_search(window, cx)),
                            )
                            .child(svg().path(ui_icon("actions", "x")).size(px(10.)).text_color(theme::muted())),
                    )
                }),
        )
    }

    /// `.session-search-empty`
    fn render_search_empty(&self, query: &str, cx: &mut Context<Self>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(8.))
            .py(px(14.))
            .px(px(2.))
            .text_color(theme::muted())
            .child(
                div()
                    .text_size(theme::ts(11.))
                    .line_height(theme::ts(16.))
                    .child(t_with("sessions.searchNoResults", &[("query", query)])),
            )
            .child(
                div()
                    .id("session-search-empty-clear")
                    .test_support()
                    .h(px(24.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .border_1()
                    .border_color(alpha(theme::accent_rgb(), 0.24))
                    .rounded(px(6.))
                    .text_size(theme::ts(10.))
                    .text_color(theme::accent())
                    .cursor_pointer()
                    .hover(|s| s.bg(alpha(theme::accent_rgb(), 0.08)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.clear_session_search(window, cx)))
                    .child(t("sessions.searchClear")),
            )
            .into_any_element()
    }

    // ---------------------------------------------------------------- detail

    /// `renderSessionDetail`: the head, the session id and source, then the
    /// session's models (transcript exchanges need the session reader).
    fn render_session_detail(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some((open, session)) = self.sessions_open_session() else {
            return div().into_any_element();
        };
        let key = open.key.clone();
        let (client, raw_id) = match session {
            Some(s) => (s.client.clone(), s.session_id.clone()),
            None => {
                let (c, id) = key.split_once(':').unwrap_or(("", key.as_str()));
                (c.to_string(), id.to_string())
            }
        };
        let title = session.map(|s| rules::title_for_display(&s.client, &s.title)).unwrap_or_default();
        let id_label = rules::detail_id_label(&client, &raw_id);
        let lines = session.map(rules::model_lines).unwrap_or_default();
        let copied = self.sessions.copied.as_deref() == Some(id_label.as_str());

        // `.detail-head` > `.detail-back`
        let back = div()
            .id("session-detail-back")
            .test_support()
            .flex()
            .items_center()
            .gap(px(4.))
            .min_w_0()
            .when(!title.is_empty(), |el| el.flex_1())
            .text_color(theme::muted())
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.sessions.open_session = None;
                this.sessions.copied = None;
                cx.notify();
            }))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .flex_none()
                    .text_color(theme::muted())
                    .with_transformation(Transformation::rotate(percentage(0.25))),
            )
            .child(div().flex_1().min_w_0().truncate().child(if title.is_empty() {
                t("views.session").to_string()
            } else {
                title
            }));
        let head =
            div().flex().flex_none().items_center().justify_between().gap(px(8.)).text_size(theme::ts(12.)).child(back);

        let mut body = div()
            .id("session-detail")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(6.))
            .overflow_y_scroll()
            .text_size(theme::ts(12.));
        if !id_label.is_empty() {
            let copy_id = id_label.clone();
            body = body.child(
                // `.detail-session-id`
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .child(div().min_w_0().truncate().child(id_label.clone()))
                    .child(
                        div()
                            .id("session-detail-copy-id")
                            .test_support()
                            .flex_none()
                            .px(px(2.))
                            .opacity(0.72)
                            .cursor_pointer()
                            .hover(|s| s.opacity(1.).text_color(theme::text()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_id.clone()));
                                this.sessions.copied = Some(copy_id.clone());
                                cx.notify();
                            }))
                            .child(if copied { "✓" } else { "⧉" }),
                    ),
            );
        }
        // `.detail-session-source`: everything we collect is this machine's.
        body = body.child(
            div()
                .text_size(theme::ts(10.))
                .text_color(theme::readable_muted())
                .child(t("settings.sync.panel.thisDevice")),
        );

        if session.is_none() || lines.is_empty() {
            // `detailEmpty`
            body = body
                .child(div().py(px(16.)).px(px(4.)).text_center().text_color(theme::muted()).child(t("detailEmpty")));
        } else {
            let max = lines.iter().map(|l| l.tokens).max().unwrap_or(0);
            let fill = theme::blue(); // `--blue`
            for line in lines {
                let fraction = rules::bar_fraction(line.tokens, max);
                // `.detail-exchange`
                body = body.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .py(px(6.))
                        .border_b_1()
                        .border_dashed()
                        .border_color(theme::row_divider())
                        .child(
                            div()
                                .flex()
                                .items_start()
                                .gap(px(8.))
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.))
                                        .child(div().text_color(theme::text()).truncate().child(line.model))
                                        .child(
                                            div()
                                                .text_size(theme::ts(10.))
                                                .text_color(theme::muted())
                                                .child(line.split),
                                        ),
                                )
                                .child(
                                    div()
                                        .flex()
                                        .flex_col()
                                        .flex_none()
                                        .items_end()
                                        .font_features(tabular_nums())
                                        .child(div().text_color(theme::text()).child(format::number(line.tokens)))
                                        .child(
                                            div()
                                                .text_size(theme::ts(10.))
                                                .text_color(theme::muted())
                                                .child(line.cost_label),
                                        ),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded(px(3.))
                                .overflow_hidden()
                                .bg(alpha(theme::sunken_rgb(), 0.46))
                                .child(div().h_full().w(relative(fraction)).rounded(px(3.)).bg(fill)),
                        ),
                );
            }
        }

        div().flex_1().min_h_0().flex().flex_col().gap(px(8.)).child(head).child(body).into_any_element()
    }
}

/// `updateRow`'s `.row-cost`: an unpriced remainder reads `+ ?`.
fn row_cost(cost: f64, unpriced: u64) -> String {
    if unpriced > 0 {
        if cost > 0.0 { format!("{} + ?", format::usd(cost)) } else { "—".into() }
    } else {
        format::usd(cost)
    }
}

impl TokenMonitor {
    pub(crate) fn sessions_footer(&mut self, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// `#sessionSortToggle` + `#sessionSearchToggle` on the total cost row;
    /// both hide while Session Details is open.
    pub(crate) fn sessions_total_actions(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.sessions.open_session.is_some() {
            return None;
        }
        let search_open = self.sessions.search_open;
        let sort = div()
            .id("session-sort-toggle")
            .test_support()
            .h(px(28.))
            .my(px(-7.))
            .px(px(7.))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .rounded(px(7.))
            .text_size(theme::ts(11.))
            .text_color(theme::muted())
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)).text_color(theme::text()))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.sessions.sort = this.sessions.sort.toggled();
                this.sessions.page = 0;
                cx.notify();
            }))
            .child(svg().path(ui_icon("actions", "arrow-up-down")).size(px(13.)).text_color(theme::muted()))
            .child(self.sessions.sort.label());
        let search = div()
            .id("session-search-toggle")
            .test_support()
            .size(px(28.))
            .my(px(-7.))
            .ml(px(-4.))
            .mr(px(-4.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(7.))
            .cursor_pointer()
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.08)))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.toggle_session_search(window, cx)))
            .child(svg().path(ui_icon("actions", "search")).size(px(13.)).text_color(if search_open {
                theme::accent()
            } else {
                theme::muted()
            }));
        Some(div().flex().flex_none().items_center().ml_auto().child(sort).child(search).into_any_element())
    }

    pub(crate) fn sessions_shows_total(&self) -> bool {
        // Session Details keeps the TOTAL TOKENS panel above its head.
        true
    }
}
