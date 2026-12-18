//! The main widget window (upstream `renderer/index.html` + `app.js`).
//!
//! Layout and measurements follow `renderer/styles.css`; the CSS selector a
//! block reproduces is named beside it so the two can be diffed.

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_collector::Tokscale;
use tm_collector::runtime::{CollectorEvent, CollectorHandle, RuntimeConfig, TickKind};
use tm_core::usage::Period;
use tm_core::{PeriodKind, UsageSummary, demo, format};

use crate::assets::ui_icon;
use crate::i18n::t;
use crate::settings::Settings;
use crate::settings_panel::{FullScan, SettingsPanelState};
use crate::theme::{self, alpha, ts};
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
    /// The resident collector runtime (watching, delta ticks, anchor).
    collector: Option<CollectorHandle>,
}

impl TokenMonitor {
    pub fn new(settings: Settings, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let tokscale = if demo_mode_requested() { None } else { Tokscale::locate().map(Arc::new) };
        let (summary, data) = match tokscale {
            Some(_) => (UsageSummary::default(), DataState::Loading),
            None => (demo::summary(), DataState::Demo),
        };
        let (collector_task, collector) = match tokscale.clone() {
            Some(tokscale) => {
                let (task, handle) = Self::spawn_collector(tokscale, &settings, None, false, cx);
                (task, Some(handle))
            }
            None => (Task::ready(()), None),
        };
        crate::i18n::set_language(&settings.language);
        crate::i18n::install_core_translator();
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
            _collector: collector_task,
            collector,
        };
        this.apply_currency();
        this.apply_compact_units();
        this.ensure_view_visible();
        this
    }

    /// `applySettingsTranslations`: everything rendered from translated
    /// text re-renders on the next frame; text fields keep their placeholder
    /// until told, and compact units depend on the locale.
    pub(crate) fn language_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.apply_compact_units();
        if let Some(input) = self.settings_panel.tool_search.clone() {
            input.update(cx, |state, cx| state.set_placeholder(t("settings.tools.search"), window, cx));
        }
        self.relocalize_session_search(window, cx);
        crate::settings_panel::appearance::relocalize_inputs(window, cx);
        cx.notify();
    }

    /// `effectiveCompactTokenUnits` + `currentLocale()` for every compact
    /// count (`tm_core::compact`); re-applied when the language or the
    /// units setting changes.
    pub(crate) fn apply_compact_units(&self) {
        tm_core::compact::set_active(
            tm_core::compact::Units::from_setting(&self.settings.appearance.compact_token_units),
            crate::i18n::resolved_language(),
        );
    }

    /// Restart the collector with the current settings. The predecessor is
    /// stopped and finishes its anchor write before the new one restores it;
    /// a running Settings → Full scan forces the first tick to be full.
    pub(crate) fn restart_collector(&mut self, cx: &mut Context<Self>) {
        if let Some(tokscale) = self.tokscale.clone() {
            let force_full = self.settings_panel.full_scan == FullScan::Running;
            let (task, handle) = Self::spawn_collector(tokscale, &self.settings, self.collector.take(), force_full, cx);
            self._collector = task;
            self.collector = Some(handle);
        }
    }

    /// Start the collector runtime (`tm_collector::runtime`) on the
    /// `collectionMode` schedule and publish its results: a cold-start
    /// preview from the saved anchor, then full and delta ticks.
    fn spawn_collector(
        tokscale: Arc<Tokscale>,
        settings: &Settings,
        predecessor: Option<CollectorHandle>,
        force_full_scan: bool,
        cx: &mut Context<Self>,
    ) -> (Task<()>, CollectorHandle) {
        let mut config =
            RuntimeConfig::new(settings.collect.clone(), &settings.collection_mode, settings.collection_interval_ms)
                .with_anchor_dir(crate::settings::shared_data_dir());
        config.force_full_scan = force_full_scan;
        let handle = CollectorHandle::start(tokscale, config, Vec::new(), predecessor);
        let events = handle.events();
        let task = cx.spawn(async move |this, cx| {
            while let Ok(event) = events.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        match event {
                            CollectorEvent::Preview { summary, full_scan_at } => {
                                if !matches!(this.data, DataState::Loading) {
                                    return;
                                }
                                this.summary = summary;
                                this.data = DataState::Live;
                                this.collected_at = full_scan_at;
                            }
                            CollectorEvent::Tick(report) => {
                                this.summary = report.summary;
                                this.data = DataState::Live;
                                this.collected_at = Some(report.collected_at);
                                this.error = None;
                                if report.kind == TickKind::Full && this.settings_panel.full_scan == FullScan::Running {
                                    this.settings_panel.full_scan = FullScan::Idle;
                                }
                            }
                            CollectorEvent::Error { reason, message } => {
                                if reason == "watch" {
                                    return;
                                }
                                this.error = Some(message.into());
                                if this.settings_panel.full_scan == FullScan::Running {
                                    this.settings_panel.full_scan = FullScan::Failed;
                                }
                            }
                            CollectorEvent::Watch(_) => return,
                        }
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        (task, handle)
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
                .text_size(ts(11.))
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
                .child(t("views.backHome")),
        )
    }

    fn set_period(&mut self, period: PeriodKind, cx: &mut Context<Self>) {
        self.period = period;
        cx.notify();
    }

    // ---------------------------------------------------------------- title

    /// `.app-title` font size: `clamp(13px, 4.5vw, 16px)` (not text-scaled).
    fn title_font_size(window: &Window) -> Pixels {
        (window.viewport_size().width * 0.045).clamp(px(13.), px(16.))
    }

    /// `updateTitleFit`: whether "Token Monitor" would truncate beside the
    /// period tabs, so the title collapses to Σ (`title-collapsed`).
    fn title_collapsed(window: &Window) -> bool {
        const TITLE: &str = "Token Monitor";
        let text = text_width(window, TITLE, font(theme::ui_font()).bold(), Self::title_font_size(window));
        // The title's share of `.titlebar`: the shell's 14px padding on each
        // side, the 12px gap and the 148px `.title-controls`.
        let container = window.viewport_size().width - px(14. * 2. + 12. + 148.);
        // `dotSpace` (live dot + margin) and the 4px buffer before clipping.
        let dot_space = px(4. + 5.);
        text + px(4.) > container - dot_space
    }

    /// `.titlebar`
    fn render_titlebar(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = matches!(self.data, DataState::Live) && self.error.is_none();
        let appearance = &self.settings.appearance;
        // `title-icon-only` (the setting) or `title-collapsed` (no room).
        let icon_only = appearance.title_icon_only || Self::title_collapsed(window);
        let size = Self::title_font_size(window);
        let title = div()
            .flex()
            .flex_col()
            .child(
                // `.app-title`: "Token Monitor" (or Σ) plus the live dot.
                div()
                    .flex()
                    .items_end()
                    .min_w_0()
                    .text_size(size)
                    .font_weight(FontWeight::BOLD)
                    .line_height(size)
                    .text_color(theme::text())
                    .child(if icon_only {
                        div().flex_none().child("Σ")
                    } else {
                        // `.app-title-text`
                        div().min_w_0().truncate().child("Token Monitor")
                    })
                    .when(appearance.show_live_dot, |el| {
                        el.child(
                            // `.live-dot`
                            div().flex_none().ml(px(5.)).mb(px(2.)).size(px(4.)).rounded_full().bg(if live {
                                theme::accent()
                            } else {
                                rgb(0x5b6471)
                            }),
                        )
                    }),
            )
            .when_some(self.error.clone(), |el, error| {
                // `.status.error`
                el.child(div().mt(px(4.)).text_size(ts(11.)).text_color(theme::red()).truncate().child(error))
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
                    .text_size(ts(9.))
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

    /// `fitTotalNumber`: the total's font size (46px, shrunk to as little as
    /// half so the digits and the compact chip fit the row without an
    /// ellipsis).
    fn total_font_size(window: &Window, number: &str, compact: Option<&str>) -> f32 {
        const BASE: f32 = 46.;
        let mut display = font(theme::display_font());
        display.weight = FontWeight::MEDIUM;
        display.features = tabular_nums();
        let natural = text_width(window, number, display, px(BASE));
        // `.shell` padding (14px each side) and `.total-panel` padding (2px).
        let mut available = window.viewport_size().width - px(14. * 2. + 2. * 2.);
        if let Some(chip) = compact {
            let mut chip_font = font(theme::ui_font());
            chip_font.weight = FontWeight::MEDIUM;
            available -= text_width(window, chip, chip_font, ts(13.)) + px(8.);
        }
        let scale = if natural > px(0.) && available > px(0.) { (available / natural).clamp(0.5, 1.) } else { 1. };
        if scale < 1. { (BASE * scale).floor() } else { BASE }
    }

    /// `.total-panel`
    fn render_total(&mut self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let actions = self.render_total_actions(cx);
        let period = self.current_period();
        let loading = matches!(self.data, DataState::Loading);
        let total = if loading { 0 } else { period.totals.tokens };
        // `updateTotalCompact`: `≈ 1.2M` beside the total once it has a unit.
        let compact = {
            let (units, locale) = tm_core::compact::active();
            (self.settings.appearance.show_compact_total_tokens && total >= tm_core::compact::threshold(units, &locale))
                .then(|| format!("≈ {}", tm_core::compact::format_tokens(total as f64, units, &locale)))
        };
        let number = format::number(total);
        let size = Self::total_font_size(window, &number, compact.as_deref());
        div()
            .flex()
            .flex_col()
            .px(px(2.))
            .pt(px(2.))
            .pb(px(12.))
            .child(
                // `.label-row` (upstream leaves this label untranslated).
                div().text_size(ts(11.)).text_color(theme::muted()).child("TOTAL TOKENS"),
            )
            .child(
                // `.total-number-row`
                div()
                    .mt(px(8.))
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        // `.total-number`
                        div()
                            .flex_shrink(1.)
                            .min_w_0()
                            .font_family(theme::display_font())
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(size))
                            .line_height(px(size * 1.05))
                            .text_color(theme::number())
                            .font_features(tabular_nums())
                            .truncate()
                            .child(number),
                    )
                    .children(compact.map(|text| {
                        // `.total-compact`
                        div()
                            .flex_none()
                            .text_size(ts(13.))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(theme::muted())
                            .whitespace_nowrap()
                            .child(text)
                    })),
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
                            .text_size(ts(12.))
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
            .text_size(ts(11.))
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
            .text_size(ts(11.))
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
                    .text_size(ts(11.))
                    .line_height(ts(14.))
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
                            .text_size(ts(11.))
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
                                el.child(div().text_size(ts(9.)).opacity(0.6).child(m))
                            })
                    })),
            ),
        )
    }
}

/// The rendered width of one line of `text`.
fn text_width(window: &Window, text: &str, font: Font, size: Pixels) -> Pixels {
    let run = TextRun {
        len: text.len(),
        font,
        color: theme::text().into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None).width
}

impl Render for TokenMonitor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body: AnyElement =
            if self.settings_open { self.render_settings_panel(cx) } else { self.render_view_body(cx) };
        let total =
            (!self.settings_open && self.view_shows_total()).then(|| self.render_total(window, cx).into_any_element());
        let back_row = (!self.settings_open && self.view != View::Home && self.home_return_visible)
            .then(|| self.render_back_row(cx).into_any_element());
        let titlebar = self.render_titlebar(window, cx).into_any_element();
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
            .text_size(ts(11.))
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
