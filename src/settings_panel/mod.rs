//! The settings panel (upstream `#settingsPanel` in `renderer/index.html`,
//! the `.settings-*` rules in `styles.css` and the section logic in `app.js`).
//!
//! Collapsible section cards, one open at a time (`setSettingsSectionExpanded`),
//! each with its icon, title and a summary on the right. Sections whose
//! features arrive in later milestones and Plugins
//! (not ported) are not rendered.

pub mod appearance;
mod collection;
pub(crate) use collection::register_wsl_hook;
pub(crate) mod controls;
mod general;
mod help;
mod limits;
pub(crate) mod main_screen;
mod sync;
pub(crate) mod tray_composer;
pub(crate) mod window;

use gpui_kit::component::input::InputState;
use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};
use crate::views::View;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Section {
    General,
    Main,
    Window,
    Appearance,
    Collection,
    Limits,
    /// M8c (`src/subscriptions/settings_section.rs`).
    Subscriptions,
    Sync,
}

impl Section {
    /// Upstream order (`SETTINGS_SECTION_IDS`, rendered sections only).
    const ALL: [Section; 8] = [
        Section::General,
        Section::Main,
        Section::Window,
        Section::Appearance,
        Section::Collection,
        Section::Limits,
        Section::Subscriptions,
        Section::Sync,
    ];

    /// `data-settings-section`
    fn id(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Main => "main",
            Section::Window => "window",
            Section::Appearance => "appearance",
            Section::Collection => "tools",
            Section::Limits => "limits",
            Section::Subscriptions => "subscriptions",
            Section::Sync => "sync",
        }
    }

    fn title_key(self) -> &'static str {
        match self {
            Section::General => "settings.sections.general",
            Section::Main => "settings.sections.main",
            Section::Window => "settings.sections.window",
            Section::Appearance => "settings.appearance.title",
            Section::Collection => "settings.sections.collection",
            Section::Limits => "settings.limits.title",
            Section::Subscriptions => "settings.subscriptions.title",
            Section::Sync => "settings.sync.title",
        }
    }

    /// `.settings-section-icon-*` (under `assets/icons/ui/settings/`).
    fn icon(self) -> &'static str {
        match self {
            Section::General => "general",
            Section::Main => "main",
            Section::Window => "window",
            Section::Appearance => "appearance",
            Section::Collection => "collection",
            Section::Limits => "limits",
            Section::Subscriptions => "subscriptions",
            Section::Sync => "sync",
        }
    }
}

/// `#fullUsageScanButton` / `#fullUsageScanStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FullScan {
    #[default]
    Idle,
    Running,
    Failed,
    Unavailable,
}

#[derive(Default)]
pub struct SettingsPanelState {
    /// `state.settingsSections`: the one expanded section.
    pub expanded: Option<Section>,
    /// The select whose popup is open.
    pub open_select: Option<&'static str>,
    /// The option the arrow keys are on in an open row select.
    pub select_cursor: usize,
    pub select_scroll: ScrollHandle,
    /// `state.mainSettingsView`: the view in the Main inspector.
    pub main_view: Option<View>,
    /// `#clientDisplaySearchInput`
    pub tool_search: Option<Entity<InputState>>,
    pub tool_query: String,
    /// `state.clientDisplayUntrackedExpanded`
    pub untracked_expanded: bool,
    pub full_scan: FullScan,
    /// `#currencyRateOverrideInput`
    pub rate_input: Option<Entity<InputState>>,
    /// The upstream app's cached live rates (`exchange-rates.json`) and date.
    pub exchange_rates: Option<(serde_json::Map<String, serde_json::Value>, String)>,
    /// The tool whose health drill-down (custom sources) is open.
    pub health_open: Option<&'static str>,
    /// `state.customScanPathErrors`: tool → i18n key.
    pub custom_path_errors: std::collections::BTreeMap<String, &'static str>,
    /// Clearing the session archive is running / failed.
    pub archive_clearing: bool,
    pub archive_clear_failed: bool,
    /// The Limits section's per-visit state.
    pub limits: limits::LimitsPanelState,
    /// The Sync section's fields and per-visit state.
    pub sync: sync::SyncPanelState,
    /// The "i" popovers (`help.rs`).
    pub help: help::HelpState,
    /// The Window section's shortcut recorder.
    pub shortcut: window::ShortcutRecorder,
    /// The Main section's per-visit state (`main_screen.rs`).
    pub main: main_screen::MainPanelState,
    /// The Collection section's per-visit state (`collection.rs`).
    pub collection: collection::CollectionPanelState,
    /// The General section's per-visit state (`general.rs`).
    pub general: general::GeneralPanelState,
    /// `.settings-panel` scroll, and `anchorSettingsScroll`'s pin of the
    /// trend-collection switch (until the deadline) with its focus ring.
    pub scroll: ScrollHandle,
    pub trend_anchor: Option<std::time::Instant>,
    pub trend_focus: Option<FocusHandle>,
    /// Failed settings writes, so a reset can tell its own save failed
    /// (`controls::run_reset`).
    pub save_failures: u64,
    pub(crate) _subscriptions: Vec<Subscription>,
}

impl TokenMonitor {
    /// Persist `self.settings` (`rs-settings.json`, see `Settings::save`).
    pub(crate) fn save_settings(&mut self) {
        if let Err(error) = self.settings.save() {
            self.settings_panel.save_failures += 1;
            self.error = Some(format!("Could not save settings: {error}").into());
        }
    }

    /// Called when the panel opens: resets per-visit UI state (upstream
    /// `resetMainViewSettings` / `resetSettingsListSearch`) and creates the
    /// text fields, which need the window.
    pub(crate) fn open_settings_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_panel.main_view = None;
        self.settings_panel.open_select = None;
        self.settings_panel.untracked_expanded = false;
        self.settings_panel.tool_query.clear();
        self.settings_panel.exchange_rates = crate::settings::cached_exchange_rates();
        self.apply_currency();
        if self.settings_panel.tool_search.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx).placeholder(t("settings.tools.search")));
            let sub = cx.subscribe(&input, |this, input, event: &gpui_kit::component::input::InputEvent, cx| {
                if matches!(event, gpui_kit::component::input::InputEvent::Change) {
                    this.settings_panel.tool_query = input.read(cx).value().to_string();
                    cx.notify();
                }
            });
            self.settings_panel._subscriptions.push(sub);
            self.settings_panel.tool_search = Some(input);
        } else if let Some(input) = self.settings_panel.tool_search.clone() {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        if self.settings_panel.rate_input.is_none() {
            let input = cx.new(|cx| InputState::new(window, cx));
            let sub = cx.subscribe(&input, |this, input, event: &gpui_kit::component::input::InputEvent, cx| {
                use gpui_kit::component::input::InputEvent;
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    let value = input.read(cx).value().to_string();
                    this.commit_currency_rate(&value, cx);
                }
            });
            self.settings_panel._subscriptions.push(sub);
            self.settings_panel.rate_input = Some(input);
        }
        self.sync_rate_input(window, cx);
        self.open_limits_settings(window, cx);
        self.open_sync_settings(window, cx);
        self.open_main_settings(window, cx);
        self.open_collection_settings(window, cx);
        self.open_general_settings(window, cx);
        self.open_help_settings(window, cx);
    }

    fn toggle_section(&mut self, section: Section, cx: &mut Context<Self>) {
        self.settings_panel.open_select = None;
        self.settings_panel.expanded = if self.settings_panel.expanded == Some(section) { None } else { Some(section) };
        cx.notify();
    }

    /// `settingsSectionSummary(section)`
    fn section_summary(&self, section: Section) -> SharedString {
        match section {
            Section::General => self.general_settings_summary(),
            Section::Main => {
                let (visible, total) = self.view_counts();
                t_with("settings.summary.views", &[("visible", &visible.to_string()), ("total", &total.to_string())])
            }
            Section::Window => self.window_settings_summary(),
            Section::Appearance => self.settings.appearance.summary(crate::settings::appearance::applied_scheme()),
            Section::Collection => {
                // settingsSectionSummary('tools') (A:1019–1024): health counts first.
                if let Some((healthy, review, unavailable)) = collection::health::health_counts_for_tracked(
                    self.client_health.as_ref(),
                    &self.settings.collect.clients,
                ) {
                    return t_with(
                        "settings.summary.toolsHealth",
                        &[
                            ("healthy", &healthy.to_string()),
                            ("review", &review.to_string()),
                            ("unavailable", &unavailable.to_string()),
                        ],
                    );
                }
                let tracked = self.settings.collect.clients.len();
                let count = |csv: &str| csv.split(',').filter(|s| !s.trim().is_empty()).count();
                let visible = tm_core::catalog::CLIENTS.len().saturating_sub(count(&self.settings.hidden_clients));
                let pinned = count(&self.settings.pinned_clients);
                t_with(
                    "settings.summary.tools",
                    &[
                        ("tracked", &tracked.to_string()),
                        ("visible", &visible.to_string()),
                        ("pinned", &pinned.to_string()),
                    ],
                )
            }
            Section::Limits => self.limits_settings_summary(),
            Section::Subscriptions => self.subscriptions_settings_summary().into(),
            Section::Sync => self.sync_settings_summary(),
        }
    }

    /// The panel body shown while settings are open.
    pub(crate) fn render_settings_panel(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let last = Section::ALL.len() - 1;
        let mut cards = Vec::new();
        for (index, section) in Section::ALL.into_iter().enumerate() {
            cards.push(self.render_section(section, index == 0, index == last, cx));
        }
        // `.settings-panel`: scrolls, scrollbar hidden.
        div()
            .id("settings-panel")
            .test_support()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.settings_panel.scroll)
            .pt(px(2.))
            .pb(px(4.))
            .flex()
            .flex_col()
            .children(cards)
            .into_any_element()
    }

    /// `.settings-collapsible-group` with its `.settings-section-toggle`.
    fn render_section(&mut self, section: Section, first: bool, last: bool, cx: &mut Context<Self>) -> AnyElement {
        let expanded = self.settings_panel.expanded == Some(section);
        let summary = self.section_summary(section);
        let group = SharedString::from(format!("settings-section-{}", section.id()));
        let toggle = div()
            .id(SharedString::from(format!("settings-section-{}", section.id())))
            .test_support()
            .group(group.clone())
            .flex()
            .items_center()
            .gap(px(10.))
            .min_h(px(40.))
            .px(px(11.))
            .py(px(9.))
            .cursor_pointer()
            .text_color(theme::muted())
            .hover(|s| s.bg(alpha(theme::overlay_rgb(), theme::control_alpha())).text_color(theme::text()))
            .when(expanded, |el| el.border_b_1().border_color(alpha(theme::line_rgb(), 0.08)))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_section(section, cx)))
            .child(
                // `.settings-section-heading`
                div()
                    .flex()
                    .flex_none()
                    .max_w(relative(0.7))
                    .items_center()
                    .gap(px(8.))
                    .text_size(theme::ts(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::text())
                    .child(svg().path(ui_icon("settings", section.icon())).size(px(15.)).flex_none().map(|s| {
                        if expanded {
                            s.text_color(theme::accent())
                        } else {
                            s.text_color(theme::muted())
                                .opacity(0.85)
                                .group_hover(group.clone(), |s| s.text_color(theme::text()).opacity(1.))
                        }
                    }))
                    .child(div().min_w_0().truncate().child(t(section.title_key()))),
            )
            .child(
                // `.settings-section-meta`
                div()
                    .flex()
                    .flex_1()
                    .min_w(px(12.))
                    .items_center()
                    .justify_end()
                    .gap(px(5.))
                    .child(
                        div()
                            .min_w_0()
                            .max_w(px(150.))
                            .truncate()
                            .text_size(theme::ts(9.5))
                            .line_height(relative(1.25))
                            .text_color(theme::readable_muted())
                            .child(summary),
                    )
                    .child(
                        svg()
                            .path(ui_icon("actions", "chevron-down"))
                            .size(px(12.))
                            .flex_none()
                            .text_color(theme::muted())
                            .when(expanded, |s| s.with_transformation(Transformation::rotate(percentage(0.5)))),
                    ),
            );

        let body = expanded.then(|| {
            let content = match section {
                Section::General => self.render_general_section(cx),
                Section::Main => self.render_main_section(cx),
                Section::Window => self.render_window_section(cx),
                Section::Appearance => div().child(self.render_appearance_section(cx)),
                Section::Collection => self.render_collection_section(cx),
                Section::Limits => self.render_limits_section(cx),
                Section::Subscriptions => div().child(self.render_subscriptions_settings_section(cx)),
                Section::Sync => self.render_sync_section(cx),
            };
            // `.settings-section-details-inner`
            div().flex().flex_col().min_w_0().px(px(11.)).pt(px(2.)).pb(px(10.)).child(content)
        });

        div()
            .flex()
            .flex_none()
            .flex_col()
            .min_w_0()
            .border_1()
            .border_color(alpha(theme::line_rgb(), 0.10))
            .when(!first, |el| el.border_t_0())
            .when(first, |el| el.rounded_t(px(12.)))
            .when(last, |el| el.rounded_b(px(12.)))
            .overflow_hidden()
            .bg(alpha(theme::panel_rgb(), if expanded { 0.55 } else { 0.35 }))
            .when(!first, |el| {
                // `box-shadow: inset 0 1px 0 rgba(line, .07)` between cards.
                el.child(div().h(px(1.)).bg(alpha(theme::line_rgb(), 0.07)))
            })
            .child(toggle)
            .children(body)
            .into_any_element()
    }
}
