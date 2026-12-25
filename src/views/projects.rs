//! Projects view: usage per workspace (upstream `projectRows.js`
//! `projectRowsForPeriod`, the project accordion in `updateRow` and the
//! `#projectBreakdownFooter` Tools/Models toggle in `renderer/app.js`).

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog;
use tm_core::model_vendor::{FALLBACK_MODEL_COLORS, stable_color};
use tm_core::projects::{ProjectRow, ShareBy, project_rollup_from_sessions, project_rows};

use crate::app::{DataState, TokenMonitor};
use crate::assets::ui_icon;
use crate::i18n::t;
use crate::theme::{self, alpha};
use crate::ui::{empty_message, tabular_nums, vendor_fill};
use crate::views::models::{row_cost_label, row_fraction};

#[derive(Debug, Default)]
pub struct ProjectsState {
    pub expanded_project: Option<String>,
    /// `settings.projectBreakdownMode` (seeded from settings, saved on change).
    pub share_by: ShareBy,
}

/// `shareColor` in `projectRowsForPeriod`.
fn share_color(share: Option<&str>, share_by: ShareBy, project_color: Rgba) -> Rgba {
    match (share, share_by) {
        (None, ShareBy::Model) => theme::muted(),
        (Some(model), ShareBy::Model) => match crate::settings::appearance::extra::model_paint(model) {
            catalog::BarPaint::Ink => theme::text(),
            catalog::BarPaint::Rgb(c) => rgb(c),
        },
        (Some(client), ShareBy::Tool) if catalog::vendor(client).is_some() => vendor_fill(client),
        _ => project_color,
    }
}

impl TokenMonitor {
    fn projects_rows(&self) -> Vec<ProjectRow> {
        let period = self.aliased_period();
        let rollup = project_rollup_from_sessions(&period.sessions);
        project_rows(&rollup, self.projects.share_by)
    }

    pub(crate) fn render_projects(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.projects_rows();
        if rows.is_empty() {
            return empty_message(t(match self.data {
                DataState::Loading => self.usage_pending_key(),
                _ => "projects.empty",
            }));
        }
        let max = rows.iter().map(|r| r.value).max().unwrap_or(0);
        div()
            .id("breakdown")
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(10.))
            .overflow_y_scroll()
            .pr(px(2.))
            .children(rows.into_iter().map(|row| self.render_project_row(row, max, cx)).collect::<Vec<_>>())
            .into_any_element()
    }

    /// `.row` (project variant): folder mark, gradient bar, share accordion.
    fn render_project_row(&self, row: ProjectRow, max: u64, cx: &mut Context<Self>) -> AnyElement {
        let share_by = self.projects.share_by;
        let color = rgb(stable_color(&row.key, &FALLBACK_MODEL_COLORS));
        let has_accordion = !row.shares.is_empty();
        let expanded = has_accordion && self.projects.expanded_project.as_deref() == Some(row.key.as_str());
        let toggle_key = row.key.clone();

        // `.bar-fill` painted with `clientGradient`.
        let stops: Vec<(Rgba, f32)> =
            row.gradient.iter().map(|(key, pos)| (share_color(key.as_deref(), share_by, color), *pos as f32)).collect();
        let fill =
            div().h_full().w(relative(row_fraction(row.value, max))).rounded(px(3.)).overflow_hidden().flex().map(
                |el| {
                    if stops.is_empty() {
                        return el.bg(color);
                    }
                    el.children(stops.windows(2).filter(|w| w[1].1 > w[0].1).map(|w| {
                        let ((a, start), (b, end)) = (w[0], w[1]);
                        let segment = div().h_full().w(relative((end - start) / 100.0));
                        if a == b {
                            segment.bg(a)
                        } else {
                            segment.bg(linear_gradient(90., linear_color_stop(a, 0.), linear_color_stop(b, 1.)))
                        }
                    }))
                },
            );

        div()
            .id(SharedString::from(format!("project-row-{}", row.key)))
            .test_support()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(10.))
            .border_b_1()
            .border_color(theme::row_divider())
            .when(has_accordion, |el| {
                el.cursor_pointer().on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.projects.expanded_project =
                        if this.projects.expanded_project.as_deref() == Some(toggle_key.as_str()) {
                            None
                        } else {
                            Some(toggle_key.clone())
                        };
                    cx.notify();
                }))
            })
            .child(
                // `.row-head`
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .text_size(theme::ts(12.))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.))
                            .text_color(theme::text())
                            .child(if self.settings.show_tool_icons {
                                svg()
                                    .path(ui_icon("views", "project-row"))
                                    .size(px(12.))
                                    .flex_none()
                                    .text_color(theme::text())
                                    .into_any_element()
                            } else {
                                // `.row-mark.dot`
                                div().size(px(8.)).flex_none().rounded_full().bg(color).into_any_element()
                            })
                            .child(div().min_w_0().truncate().child(row.name.clone())),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .items_end()
                            .gap(px(2.))
                            .flex_none()
                            .child(crate::shell::detail_token_toggle(
                                div().text_color(theme::text()).font_features(tabular_nums()).child(
                                    crate::shell::row_number(
                                        &format!("project:{}", row.key),
                                        row.value,
                                        theme::ts(12.),
                                    ),
                                ),
                                SharedString::from(format!("project-tokens-{}", row.key)),
                            ))
                            .child(
                                div()
                                    .text_size(theme::ts(10.))
                                    .text_color(theme::muted())
                                    .child(row_cost_label(row.cost, row.unpriced_tokens)),
                            ),
                    ),
            )
            .child(
                // `.bar`
                div()
                    .w_full()
                    .h(px(6.))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(alpha(theme::sunken_rgb(), 0.46))
                    .child(fill),
            )
            .when(expanded, |el| el.child(project_share_accordion(&row, share_by, color)))
            .into_any_element()
    }

    pub(crate) fn projects_footer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // `renderProjectBreakdownFooter`: only while a row is open.
        let open = self.projects.expanded_project.clone()?;
        if !self.projects_rows().iter().any(|r| r.key == open && !r.shares.is_empty()) {
            return None;
        }
        self.footer_switch_fits().then(|| self.render_project_breakdown_footer(cx).into_any_element())
    }

    /// `#projectBreakdownFooter` (`.tool-detail-footer`): Tools / Models.
    fn render_project_breakdown_footer(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let option = |id: &'static str, label: SharedString, mode: ShareBy| {
            let pressed = self.projects.share_by == mode;
            div()
                .id(id)
                .test_support()
                .flex_1()
                .min_w_0()
                .h_full()
                // Upstream's 7px, given up to the label before it is shortened.
                .px(px(3.))
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::ts(10.))
                // GPUI clips rectangularly: the pressed fill follows the capsule.
                .when(crate::native::glass_chrome::active(), |el| {
                    if mode == ShareBy::Tool { el.rounded_l(px(999.)) } else { el.rounded_r(px(999.)) }
                })
                .cursor_pointer()
                .map(|el| {
                    if pressed {
                        el.bg(alpha(theme::overlay_rgb(), 0.08)).text_color(theme::text())
                    } else {
                        el.text_color(theme::muted())
                    }
                })
                .hover(|s| s.text_color(theme::text()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.projects.share_by = mode;
                    // `saveSettings({ projectBreakdownMode })`
                    this.settings.project_breakdown_mode = if mode == ShareBy::Model { "model" } else { "tool" }.into();
                    this.save_settings();
                    cx.notify();
                }))
                .child(div().min_w_0().truncate().child(label))
        };
        div()
            .flex()
            // It yields after the view switcher (`footer_switch_fits`).
            .flex_shrink(1.)
            .min_w_0()
            .w(px(104.))
            .h(px(30.))
            .overflow_hidden()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.18))
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .map(|el| crate::native::glass_chrome::capsule(el, false))
            .child(option("project-breakdown-tools", t("views.tool"), ShareBy::Tool))
            .child(option("project-breakdown-models", t("views.model"), ShareBy::Model))
    }
}

/// `.accordion-content.project-tool-breakdown`
fn project_share_accordion(row: &ProjectRow, share_by: ShareBy, project_color: Rgba) -> Div {
    div()
        .ml(px(4.))
        .pl(px(12.))
        .border_l_1()
        .border_color(alpha(theme::overlay_rgb(), 0.08))
        .flex()
        .flex_col()
        .gap(px(5.))
        .pt(px(5.))
        .pb(px(2.))
        .children(row.shares.iter().map(|share| {
            // `.accordion-row.project-tool-row`
            div()
                .flex()
                .justify_between()
                .items_center()
                .gap(px(12.))
                .text_size(theme::ts(11.))
                .line_height(theme::ts(14.85))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .gap(px(6.))
                        .text_color(theme::muted())
                        .child(
                            // `.project-tool-mark`
                            div().size(px(7.)).flex_none().rounded_full().bg(share_color(
                                share.key.as_deref(),
                                share_by,
                                project_color,
                            )),
                        )
                        .child(div().min_w_0().truncate().child(share.name.clone()))
                        .child(
                            div()
                                .flex_none()
                                .text_size(theme::ts(10.))
                                .opacity(0.6)
                                .child(format!("{}%", share.percent.round() as i64)),
                        ),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::text())
                        .opacity(0.85)
                        .font_features(tabular_nums())
                        .child(crate::shell::detail_tokens(share.value)),
                )
        }))
}
