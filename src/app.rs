//! The main widget window (upstream `renderer/index.html` + `app.js`).
//!
//! Layout and measurements follow `renderer/styles.css`; the CSS selector a
//! block reproduces is named beside it so the two can be diffed.

use std::sync::Arc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::{Tokscale, collect_once};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary, demo, format};

use crate::assets::ui_icon;
use crate::settings::Settings;
use crate::settings_panel::{FullScan, SettingsPanelState};
use crate::theme::{self, alpha};
use crate::ui::tabular_nums;
use crate::views::View;
use crate::views::devices::DevicesState;
use crate::views::models::ModelsState;
use crate::views::projects::ProjectsState;
use crate::views::sessions::SessionsState;
use crate::views::tools::ToolsState;
use crate::views::trends::TrendsState;

/// `TOKEN_MONITOR_DEMO=1` skips scanner discovery and shows demo data.
pub(crate) fn demo_mode_requested() -> bool {
    std::env::var("TOKEN_MONITOR_DEMO").is_ok_and(|v| !v.is_empty() && v != "0")
}

pub(crate) enum DataState {
    Loading,
    Live,
    Demo,
}

pub struct TokenMonitor {
    pub(crate) settings: Settings,
    pub(crate) tokscale: Option<Arc<Tokscale>>,
    pub(crate) summary: UsageSummary,
    pub(crate) data: DataState,
    /// When the last collection succeeded (the local device's `updatedAt`).
    pub(crate) collected_at: Option<chrono::DateTime<chrono::Local>>,
    pub(crate) error: Option<SharedString>,
    pub(crate) period: PeriodKind,
    pub(crate) view: View,
    /// `state.homeReturnVisible`: the view was opened from a Home module.
    pub(crate) home_return_visible: bool,
    pub(crate) view_menu_open: bool,
    pub(crate) settings_open: bool,
    pub(crate) window_actions_visible: bool,
    // Per-view state, owned by the modules under `views/`.
    pub(crate) tools: ToolsState,
    pub(crate) models: ModelsState,
    pub(crate) sessions: SessionsState,
    pub(crate) projects: ProjectsState,
    pub(crate) devices: DevicesState,
    pub(crate) trends: TrendsState,
    pub(crate) settings_panel: SettingsPanelState,
    _collector: Task<()>,
}

impl TokenMonitor {
    pub fn new(settings: Settings, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tokscale = if demo_mode_requested() { None } else { Tokscale::locate().map(Arc::new) };
        let (summary, data) = match tokscale {
            Some(_) => (UsageSummary::default(), DataState::Loading),
            None => (demo::summary(), DataState::Demo),
        };
        let collector = match tokscale.clone() {
            Some(tokscale) => Self::spawn_collector(tokscale, &settings, cx),
            None => Task::ready(()),
        };
        crate::i18n::set_language(&settings.language);
        let projects = ProjectsState {
            share_by: if settings.project_breakdown_mode == "model" {
                tm_core::projects::ShareBy::Model
            } else {
                tm_core::projects::ShareBy::Tool
            },
            ..ProjectsState::default()
        };
        let mut this = Self {
            settings,
            tokscale,
            summary,
            data,
            collected_at: None,
            error: None,
            period: PeriodKind::Today,
            view: View::Tools,
            home_return_visible: false,
            view_menu_open: false,
            settings_open: false,
            window_actions_visible: false,
            tools: ToolsState::default(),
            models: ModelsState::default(),
            sessions: SessionsState::default(),
            projects,
            devices: DevicesState::default(),
            trends: TrendsState::default(),
            settings_panel: SettingsPanelState {
                exchange_rates: crate::settings::cached_exchange_rates(),
                ..SettingsPanelState::default()
            },
            _collector: collector,
        };
        this.apply_currency();
        this.ensure_view_visible();
        this
    }

    /// Restart the collection loop with the current settings (it collects
    /// immediately, then on the new schedule).
    pub(crate) fn restart_collector(&mut self, cx: &mut Context<Self>) {
        if let Some(tokscale) = self.tokscale.clone() {
            self._collector = Self::spawn_collector(tokscale, &self.settings, cx);
        }
    }

    /// Full collection on the `collectionMode` schedule
    /// (`Settings::collection_period_ms`).
    fn spawn_collector(tokscale: Arc<Tokscale>, settings: &Settings, cx: &mut Context<Self>) -> Task<()> {
        let options = settings.collect.clone();
        let interval = Duration::from_millis(settings.collection_period_ms());
        cx.spawn(async move |this, cx| {
            loop {
                let tokscale = tokscale.clone();
                let options = options.clone();
                let result = cx.background_executor().spawn(async move { collect_once(&tokscale, &options) }).await;
                let alive = this
                    .update(cx, |this, cx| {
                        match result {
                            Ok(summary) => {
                                this.summary = summary;
                                this.data = DataState::Live;
                                this.collected_at = Some(chrono::Local::now());
                                this.error = None;
                            }
                            Err(error) => this.error = Some(format!("{error:#}").into()),
                        }
                        if this.settings_panel.full_scan == FullScan::Running {
                            this.settings_panel.full_scan =
                                if this.error.is_some() { FullScan::Failed } else { FullScan::Idle };
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
                cx.background_executor().timer(interval).await;
            }
        })
    }

    pub(crate) fn current_period(&self) -> &Period {
        self.summary.period(self.period)
    }

    /// `setBreakdown`: the Back to Home row shows only when a Home module
    /// opened the view.
    pub(crate) fn set_view(&mut self, view: View, from_home: bool, cx: &mut Context<Self>) {
        if view != self.view {
            self.home_return_visible = from_home && self.view == View::Home && view != View::Home;
            self.view = view;
        }
        self.view_menu_open = false;
        self.settings_open = false;
        cx.notify();
    }

    /// `#viewBackRow` / `.view-back-row` with `.back-home-button`.
    fn render_back_row(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div().flex().min_h(px(26.)).items_center().mt(px(-6.)).mb(px(-2.)).child(
            div()
                .id("back-home-button")
                .test_support()
                .group("back-home")
                .flex()
                .h(px(26.))
                .items_center()
                .gap(px(6.))
                .pr(px(6.))
                .rounded(px(6.))
                .text_size(px(11.))
                .text_color(theme::muted())
                .cursor_pointer()
                .hover(|s| s.text_color(theme::text()))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.set_view(View::Home, false, cx)))
                .child(
                    // `.back-home-icon`
                    svg()
                        .path(ui_icon("actions", "arrow-left"))
                        .size(px(12.))
                        .flex_none()
                        .ml(px(-2.))
                        .text_color(theme::muted())
                        .group_hover("back-home", |s| s.text_color(theme::text())),
                )
                .child("Back to Home"),
        )
    }

    fn set_period(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        self.period = period;
        cx.notify();
    }

    // ---------------------------------------------------------------- title

    /// `.titlebar`
    fn render_titlebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = matches!(self.data, DataState::Live) && self.error.is_none();
        let title = div()
            .flex()
            .flex_col()
            .child(
                // `.app-title` in its `title-icon-only` state: Σ plus the live dot.
                div()
                    .flex()
                    .items_end()
                    .text_size(px(16.))
                    .font_weight(FontWeight::BOLD)
                    .line_height(px(16.))
                    .text_color(theme::text())
                    .child("Σ")
                    .child(
                        // `.live-dot`
                        div().ml(px(5.)).mb(px(2.)).size(px(4.)).rounded_full().bg(if live {
                            theme::accent()
                        } else {
                            rgb(0x5b6471)
                        }),
                    ),
            )
            .when_some(self.error.clone(), |el, error| {
                // `.status.error`
                el.child(div().mt(px(4.)).text_size(px(11.)).text_color(theme::red()).truncate().child(error))
            });

        div()
            .id("titlebar")
            .relative()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .min_h(px(30.))
            .on_mouse_down(MouseButton::Left, |event, window, _| {
                if event.click_count == 2 {
                    window.titlebar_double_click();
                } else {
                    window.start_window_move();
                }
            })
            .child(title.min_w_0().flex_1())
            .child(self.render_title_controls(cx))
    }

    /// `.title-controls`: the period tabs, with the window buttons revealed
    /// over them from the corner hotspot.
    fn render_title_controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let index = PeriodKind::ALL.iter().position(|p| *p == self.period).unwrap_or(0);
        let tabs = div()
            .id("period-tabs")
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
            .children(PeriodKind::ALL.iter().enumerate().map(|(i, period)| {
                let period = *period;
                let active = i == index;
                div()
                    .id(("period-tab", i))
                    .test_support()
                    .flex_1()
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(6.))
                    .text_size(px(9.))
                    .text_color(if active { theme::accent() } else { theme::muted() })
                    .when(active, |el| {
                        // `.tab-indicator`
                        el.border_1().border_color(alpha(theme::line_rgb(), 0.13)).bg(alpha(theme::overlay_rgb(), 0.06))
                    })
                    .when(!active, |el| el.border_1().border_color(transparent_black()))
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.set_period(period, cx)))
                    .child(period.tab_label())
            }));

        div()
            .relative()
            .flex_shrink(1.)
            .min_w(px(100.))
            .w(px(148.))
            .h(px(30.))
            .flex()
            .items_center()
            .when(!self.settings_open, |el| el.child(tabs))
            .when(self.window_actions_visible || self.settings_open, |el| el.child(self.render_window_actions(cx)))
    }

    /// `.window-actions`: minimize and close. The pin button cycles window
    /// behaviours, which arrive with M7.
    fn render_window_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let button = |id: &'static str, glyph: &'static str| {
            div()
                .id(id)
                .w(px(34.))
                .h(px(28.))
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(theme::line())
                .rounded(px(7.))
                .bg(theme::glass())
                .text_size(px(14.))
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
                .child(glyph)
        };
        div()
            .id("window-actions")
            .absolute()
            .top_0()
            .right_0()
            .h(px(30.))
            .flex()
            .items_center()
            .justify_end()
            .gap(px(6.))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.window_actions_visible = *hovered;
                cx.notify();
            }))
            .child(button("min-button", "−").on_click(|_, window, _| window.minimize_window()))
            .child(button("close-button", "×").on_click(|_, window, _| window.remove_window()))
    }

    // ---------------------------------------------------------------- total

    /// `.total-panel`
    fn render_total(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = self.render_total_actions(cx);
        let period = self.current_period();
        let loading = matches!(self.data, DataState::Loading);
        div()
            .flex()
            .flex_col()
            .px(px(2.))
            .pt(px(2.))
            .pb(px(12.))
            .child(
                // `.label-row`
                div().text_size(px(11.)).text_color(theme::muted()).child("TOTAL TOKENS"),
            )
            .child(
                // `.total-number`
                div()
                    .mt(px(8.))
                    .font_family(theme::display_font())
                    .font_weight(FontWeight::MEDIUM)
                    .text_size(px(46.))
                    .line_height(px(48.3))
                    .text_color(theme::number())
                    .font_features(tabular_nums())
                    .truncate()
                    .child(if loading { "0".to_string() } else { format::number(period.totals.tokens) }),
            )
            .child(
                // `.total-cost-row`
                div()
                    .mt(px(6.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        // `.cost`
                        div()
                            .text_size(px(12.))
                            .text_color(theme::readable_muted())
                            .child(format::cost_label(period.totals.cost_usd, period.totals.unpriced)),
                    )
                    .children(actions),
            )
    }

    pub(crate) fn render_placeholder(&self, view: View) -> impl IntoElement + use<> {
        div()
            .flex_1()
            .pt(px(12.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .text_size(px(11.))
            .text_color(theme::muted())
            .child(format!("The {} view has not been ported yet.", view.label()))
            .child(format!("Planned for milestone {} (see docs/PORTING_PLAN.md).", view.milestone().unwrap_or("")))
    }

    // ---------------------------------------------------------------- footer

    /// `.footer`
    fn render_footer(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let view_footer = if self.settings_open { None } else { self.render_view_footer(cx) };
        div()
            .relative()
            .flex()
            .items_center()
            .gap(px(8.))
            .text_size(px(11.))
            .text_color(theme::muted())
            .child(self.render_view_switcher(cx))
            .children(view_footer)
            .child(
                // `.icon-button.settings-icon-button`
                div()
                    .id("settings-button")
                    .test_support()
                    .w(px(34.))
                    .h(px(30.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .border_1()
                    .rounded(px(7.))
                    .cursor_pointer()
                    .map(|el| {
                        if self.settings_open {
                            el.border_color(alpha(theme::accent_rgb(), 0.58)).bg(alpha(theme::accent_rgb(), 0.08))
                        } else {
                            el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                        }
                    })
                    .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.settings_open = !this.settings_open;
                        if this.settings_open {
                            this.view_menu_open = false;
                            this.open_settings_panel(window, cx);
                        } else {
                            this.settings_panel.open_select = None;
                        }
                        cx.notify();
                    }))
                    .child(
                        svg().path(ui_icon("actions", "settings")).size(px(13.)).text_color(if self.settings_open {
                            theme::accent()
                        } else {
                            theme::text()
                        }),
                    ),
            )
    }

    /// `.view-switcher`: current view plus a disclosure that opens the menu.
    fn render_view_switcher(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.view_menu_open;
        let segment = |id: &'static str| {
            div()
                .id(id)
                .h(px(30.))
                .flex()
                .items_center()
                .border_1()
                .cursor_pointer()
                .map(|el| {
                    if open {
                        el.border_color(alpha(theme::accent_rgb(), 0.24))
                            .bg(alpha(theme::accent_rgb(), 0.08))
                            .text_color(theme::text())
                    } else {
                        el.border_color(alpha(theme::line_rgb(), 0.18))
                            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                            .text_color(theme::muted())
                    }
                })
                .hover(|s| {
                    s.border_color(alpha(theme::accent_rgb(), 0.24))
                        .bg(alpha(theme::accent_rgb(), 0.08))
                        .text_color(theme::text())
                })
        };
        let current = segment("view-switcher-current")
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .px(px(8.))
            .rounded_l(px(7.))
            .border_r_0()
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                // The main button advances to the next ported view; with only
                // Tools ported it opens the menu instead.
                this.view_menu_open = !this.view_menu_open;
                cx.notify();
            }))
            .child(svg().path(self.view.icon()).size(px(15.)).flex_none().text_color(if open {
                theme::text()
            } else {
                theme::muted()
            }))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(11.))
                    .line_height(px(14.))
                    .child(crate::settings_panel::main_screen::view_label(self.view)),
            );
        let disclosure = segment("view-switcher-disclosure")
            .test_support()
            .w(px(24.))
            .flex_none()
            .justify_center()
            .rounded_r(px(7.))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.view_menu_open = !this.view_menu_open;
                cx.notify();
            }))
            .child(
                svg()
                    .path(ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .text_color(if open { theme::text() } else { theme::muted() })
                    .when(open, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
            );

        div()
            .relative()
            .flex()
            .items_center()
            .min_w_0()
            .max_w(px(150.))
            .mr_auto()
            .child(current)
            .child(disclosure)
            .when(open, |el| el.child(self.render_view_menu(cx)))
    }

    /// `.view-switcher-menu`
    fn render_view_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        deferred(
            div().absolute().left_0().bottom(px(36.)).child(
                div()
                    .id("view-menu")
                    // Clicks on the menu must not reach the view underneath.
                    .occlude()
                    .w(px(170.))
                    .p(px(4.))
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .rounded(px(11.))
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.18))
                    .bg(alpha(theme::glass_rgb(), 0.96))
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.view_menu_open = false;
                        cx.notify();
                    }))
                    .children(self.switcher_views().into_iter().map(|view| {
                        let current = view == self.view;
                        let ported = view.milestone().is_none();
                        div()
                            .id(SharedString::from(format!("view-{}", view.label())))
                            .test_support()
                            .h(px(28.))
                            .px(px(8.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .rounded(px(7.))
                            .text_size(px(11.))
                            .text_color(if current {
                                theme::accent()
                            } else if ported {
                                theme::text()
                            } else {
                                theme::muted()
                            })
                            .when(current, |el| el.bg(alpha(theme::accent_rgb(), 0.08)))
                            .cursor_pointer()
                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.set_view(view, false, cx);
                            }))
                            .child(svg().path(view.icon()).size(px(14.)).flex_none().text_color(if current {
                                theme::accent()
                            } else {
                                theme::muted()
                            }))
                            .child(div().flex_1().child(crate::settings_panel::main_screen::view_label(view)))
                            .when_some(view.milestone(), |el, m| {
                                el.child(div().text_size(px(9.)).opacity(0.6).child(m))
                            })
                    })),
            ),
        )
    }
}

impl Render for TokenMonitor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement =
            if self.settings_open { self.render_settings_panel(cx) } else { self.render_view_body(cx) };
        let total = (!self.settings_open && self.view_shows_total()).then(|| self.render_total(cx).into_any_element());
        let back_row = (!self.settings_open && self.view != View::Home && self.home_return_visible)
            .then(|| self.render_back_row(cx).into_any_element());
        let titlebar = self.render_titlebar(cx).into_any_element();
        let footer = self.render_footer(cx).into_any_element();

        // `.shell`
        div()
            .id("shell")
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .pt(px(12.))
            .px(px(14.))
            .pb(px(14.))
            .overflow_hidden()
            .rounded(px(14.))
            .bg(theme::glass())
            .font_family(theme::ui_font())
            .text_size(px(11.))
            .line_height(relative(1.2))
            .text_color(theme::text())
            .child(titlebar)
            .children(total)
            .children(back_row)
            .child(body)
            .child(footer)
            .child(
                // `.actions-hotspot`: the top-right corner reveals the window buttons.
                div().id("actions-hotspot").absolute().top_0().right_0().w(px(14.)).h(px(12.)).on_hover(cx.listener(
                    |this, hovered: &bool, _, cx| {
                        if *hovered {
                            this.window_actions_visible = true;
                            cx.notify();
                        }
                    },
                )),
            )
    }
}
