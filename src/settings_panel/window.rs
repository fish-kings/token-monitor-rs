//! Window section (`#windowSettingsDetails`) as `displaySettings.js` lays it
//! out at runtime: a dock of display-surface tiles (Main / Edge / Notch /
//! Bubble / Tray, `.display-settings-dock`) over one page per surface. The
//! Main page holds window behaviour, "Keep above taskbar" (Windows) and the
//! global shortcut recorder; each other page has a hero card (title, intro or
//! active summary, help popover, enable switch) above the surface's rows
//! regrouped into titled cards.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controls::{
    OnAct, SelectOption, group_header, item_desc, item_title, note, page_card, settings_item, switch,
};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings::window::{
    TRAY_CONTENTS, format_window_toggle_shortcut, normalize_shortcut_key, normalize_window_toggle_shortcut,
};
use crate::theme::{self, alpha};

/// The `<option>`s of `#trayContentInput`, in its (not the menu's) order.
const TRAY_CONTENT_OPTIONS: [(&str, &str); 17] = [
    ("tokens", "settings.tray.tokensToday"),
    ("cost", "settings.tray.costToday"),
    ("both", "settings.tray.bothToday"),
    ("tokensMonth", "settings.tray.tokensMonth"),
    ("costMonth", "settings.tray.costMonth"),
    ("bothMonth", "settings.tray.bothMonth"),
    ("tokensAll", "settings.tray.tokensTotal"),
    ("costAll", "settings.tray.costTotal"),
    ("bothAll", "settings.tray.bothTotal"),
    ("limitsAllSessions", "settings.tray.limitsAllSessions"),
    ("liveTokenRate", "settings.tray.liveTokenRate"),
    ("barsSession", "settings.tray.barsSession"),
    ("barsWeekly", "settings.tray.barsWeekly"),
    ("barsAllSessions", "settings.tray.barsAllSessions"),
    ("bars", "settings.tray.barsWindow"),
    ("icon", "settings.tray.iconOnly"),
    ("custom", "settings.tray.custom"),
];

/// The Window section's panel state: the shortcut recorder
/// (`state.recordingWindowShortcut`, `state.windowShortcutInvalid`) and the
/// display-settings controller's `active` page and open help popover.
#[derive(Default)]
pub struct ShortcutRecorder {
    pub recording: bool,
    pub invalid: bool,
    pub focus: Option<FocusHandle>,
    /// `displaySettings.active`
    pub surface: DisplaySurface,
    /// The hero help popover that is open, if any.
    pub help_open: Option<DisplaySurface>,
    /// `helpPopover.js` `closeTimer`: the pointer left the "i" and the popover.
    pub help_close: Option<Task<()>>,
    /// Whether the pointer is on the "i" and on the popover.
    pub help_over: [bool; 2],
    /// The tile dock's focus (`wireArrows`).
    pub dock_focus: Option<FocusHandle>,
}

/// `SURFACES` (`displaySettings.js`).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum DisplaySurface {
    #[default]
    Main,
    EdgeDock,
    Notch,
    FloatingBubble,
    Tray,
}

impl DisplaySurface {
    pub const ALL: [DisplaySurface; 5] = [Self::Main, Self::EdgeDock, Self::Notch, Self::FloatingBubble, Self::Tray];

    pub fn id(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::EdgeDock => "edgeDock",
            Self::Notch => "notch",
            Self::FloatingBubble => "floatingBubble",
            Self::Tray => "tray",
        }
    }

    /// `surface.short`: the tile label is `settings.displayModes.{short}`.
    fn short(self) -> &'static str {
        match self {
            Self::Main => "main",
            Self::EdgeDock => "edge",
            Self::Notch => "notch",
            Self::FloatingBubble => "bubble",
            Self::Tray => "tray",
        }
    }

    fn title_key(self) -> &'static str {
        match self {
            Self::Main => "settings.displayModes.main",
            Self::EdgeDock => "settings.display.edgeDock",
            Self::Notch => "settings.notch.title",
            Self::FloatingBubble => "settings.display.floatingBubble",
            Self::Tray => "settings.displayModes.trayTitle",
        }
    }

    fn intro_key(self) -> &'static str {
        match self {
            Self::Main => "",
            Self::EdgeDock => "settings.display.edgeDockNote",
            Self::Notch => "settings.displayModes.notchIntro",
            Self::FloatingBubble => "settings.display.floatingBubbleNote",
            Self::Tray => "settings.displayModes.trayIntro",
        }
    }

    /// `available(id)`: the notch is macOS-only, the edge dock macOS/Windows.
    pub fn available(self) -> bool {
        match self {
            Self::Notch => crate::notch::settings::notch_supported(),
            Self::EdgeDock => cfg!(any(target_os = "macos", target_os = "windows")),
            _ => true,
        }
    }
}

/// One child of a `.display-settings-card`.
pub(crate) enum CardRow {
    /// A `.settings-item`: a hairline above it unless it follows the header.
    Item(Div),
    /// A composer or other block (no rule of its own).
    Block(Div),
    /// `.display-settings-subblock`: rows that hide with their parent switch;
    /// every item inside carries the rule.
    Sub(Vec<CardRow>),
}

/// `.settings-subgroup.settings-page-card.display-settings-card` with its
/// `.settings-group-header`.
pub(crate) fn display_card(header: SharedString, rows: Vec<CardRow>) -> Div {
    let mut body = div().flex().flex_col().mt(px(4.)).min_w_0();
    let mut first = true;
    let divided = |el: Div| el.border_t_1().border_color(theme::row_divider());
    for row in rows {
        match row {
            CardRow::Item(item) => body = body.child(if first { item } else { divided(item) }),
            CardRow::Block(block) => body = body.child(block),
            CardRow::Sub(rows) => {
                let mut sub = div().flex().flex_col().min_w_0();
                for row in rows {
                    sub = match row {
                        CardRow::Item(item) => sub.child(divided(item)),
                        CardRow::Block(block) => sub.child(block),
                        CardRow::Sub(_) => sub,
                    };
                }
                body = body.child(sub);
            }
        }
        first = false;
    }
    page_card().child(group_header(header)).child(body)
}

/// `windowToggleShortcutFromEvent`: `Ok(Some(shortcut))` records, `Ok(None)`
/// cancels, `Err(())` is invalid; `Some("")` clears.
pub fn shortcut_from_keystroke(keystroke: &Keystroke) -> Result<Option<String>, ()> {
    let key = keystroke.key.as_str();
    if key == "escape" {
        return Ok(None);
    }
    let m = &keystroke.modifiers;
    let mut modifiers = Vec::new();
    if m.platform {
        modifiers.push(if cfg!(target_os = "macos") { "CommandOrControl" } else { "Super" });
    }
    if m.control {
        modifiers.push(if cfg!(target_os = "macos") { "Control" } else { "CommandOrControl" });
    }
    if m.alt {
        modifiers.push("Alt");
    }
    if m.shift {
        modifiers.push("Shift");
    }
    if (key == "backspace" || key == "delete") && modifiers.is_empty() {
        return Ok(Some(String::new()));
    }
    let key = normalize_shortcut_key(key).ok_or(())?;
    let shortcut = normalize_window_toggle_shortcut(&format!("{}+{key}", modifiers.join("+")));
    if shortcut.is_empty() { Err(()) } else { Ok(Some(shortcut)) }
}

impl TokenMonitor {
    pub(crate) fn window_settings_summary(&self) -> SharedString {
        t(&format!("settings.windowBehavior.{}", self.settings.window.window_behavior))
    }

    /// `open(id)`: switch the visible page; leaving Main stops recording.
    pub(crate) fn open_display_surface(&mut self, surface: DisplaySurface, cx: &mut Context<Self>) {
        if !surface.available() {
            return;
        }
        let state = &mut self.settings_panel.shortcut;
        state.help_open = None;
        if state.surface == DisplaySurface::Main && surface != DisplaySurface::Main {
            state.recording = false;
        }
        state.surface = surface;
        cx.notify();
    }

    /// `openSettingsPanel('notch')`: expand the Window section on a page (the
    /// notch menu's "Settings…" entry).
    pub(crate) fn open_settings_on_display_surface(
        &mut self,
        surface: DisplaySurface,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.settings_open {
            self.settings_open = true;
            self.open_settings_panel(window, cx);
        }
        self.settings_panel.expanded = Some(super::Section::Window);
        self.open_display_surface(surface, cx);
    }

    fn surface_enabled(&self, surface: DisplaySurface) -> bool {
        match surface {
            DisplaySurface::Main => true,
            DisplaySurface::EdgeDock => self.settings.edge_dock.enabled,
            DisplaySurface::Notch => self.settings.notch.enabled,
            DisplaySurface::FloatingBubble => self.settings.floating_bubble.enabled,
            DisplaySurface::Tray => self.settings.window.show_tray_icon,
        }
    }

    /// `activeSummary(id)`
    fn surface_summary(&self, surface: DisplaySurface) -> String {
        match surface {
            DisplaySurface::Main => String::new(),
            DisplaySurface::EdgeDock => self.edge_dock_summary(),
            DisplaySurface::Notch => self.notch_summary(),
            DisplaySurface::FloatingBubble => self.floating_bubble_summary(),
            DisplaySurface::Tray => {
                let w = &self.settings.window;
                let mut parts = Vec::new();
                if let Some((_, key)) = TRAY_CONTENT_OPTIONS.iter().find(|(v, _)| *v == w.tray_content) {
                    parts.push(t(key).to_string());
                }
                if w.tray_mode {
                    parts.push(t("settings.display.trayMode").to_string());
                }
                parts.join(" · ")
            }
        }
    }

    fn toggle_surface(&mut self, surface: DisplaySurface, window: &mut Window, cx: &mut Context<Self>) {
        match surface {
            DisplaySurface::Main => {}
            DisplaySurface::EdgeDock => self.toggle_edge_dock(cx),
            DisplaySurface::Notch => self.toggle_notch(cx),
            DisplaySurface::FloatingBubble => self.toggle_floating_bubble(cx),
            DisplaySurface::Tray => {
                let s = &mut self.settings.window;
                s.show_tray_icon = !s.show_tray_icon;
                self.window_settings_changed(window, cx);
            }
        }
    }

    pub(crate) fn render_window_section(&mut self, cx: &mut Context<Self>) -> Div {
        // `sync()`: an unavailable page falls back to Main.
        if !self.settings_panel.shortcut.surface.available() {
            self.settings_panel.shortcut.surface = DisplaySurface::Main;
        }
        let active = self.settings_panel.shortcut.surface;
        let page = match active {
            DisplaySurface::Main => self.render_main_display_page(cx),
            surface => self.render_surface_page(surface, cx),
        };
        // `.display-settings`
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .min_w_0()
            .mt(px(6.))
            .mb(px(10.))
            .child(self.render_display_dock(active, cx))
            .child(page)
    }

    /// `.display-settings-dock`: one tile per available surface; Left/Right,
    /// Home and End move between them (`wireArrows`).
    fn render_display_dock(&mut self, active: DisplaySurface, cx: &mut Context<Self>) -> Stateful<Div> {
        let focus = self.settings_panel.shortcut.dock_focus.get_or_insert_with(|| cx.focus_handle()).clone();
        let surfaces: Vec<DisplaySurface> = DisplaySurface::ALL.into_iter().filter(|s| s.available()).collect();
        let edge_left = self.settings.edge_dock.side == crate::edge_dock::geometry::Side::Left;
        let tiles: Vec<_> = surfaces
            .iter()
            .map(|&surface| {
                let selected = surface == active;
                let enabled = (surface != DisplaySurface::Main).then(|| self.surface_enabled(surface));
                let focus = focus.clone();
                div()
                    .id(SharedString::from(format!("display-tab-{}", surface.id())))
                    .test_support()
                    .relative()
                    .flex()
                    .flex_col()
                    .items_center()
                    .gap(px(5.))
                    .flex_1()
                    .flex_basis(px(0.))
                    .min_w_0()
                    .px(px(3.))
                    .pt(px(7.))
                    .pb(px(6.))
                    .border_1()
                    .rounded(px(10.))
                    .text_size(theme::ts(10.))
                    .line_height(relative(1.2))
                    .cursor_pointer()
                    .map(|el| {
                        if selected {
                            el.border_color(alpha(theme::accent_rgb(), 0.55))
                                .bg(alpha(theme::accent_rgb(), 0.12))
                                .text_color(theme::text())
                                .font_weight(FontWeight::MEDIUM)
                        } else {
                            el.border_color(alpha(theme::line_rgb(), 0.18))
                                .bg(alpha(theme::panel_rgb(), 0.2))
                                .text_color(theme::muted())
                                .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.06)).text_color(theme::text()))
                        }
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&focus, cx);
                        this.open_display_surface(surface, cx);
                    }))
                    .when_some(enabled, |el, enabled| el.child(tile_dot(enabled)))
                    .child(tile_thumb(surface, selected, edge_left))
                    .child(
                        div().max_w_full().truncate().child(t(&format!("settings.displayModes.{}", surface.short()))),
                    )
            })
            .collect();
        div()
            .id("display-settings-dock")
            .track_focus(&focus)
            .flex()
            .gap(px(5.))
            .min_w_0()
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                let index = surfaces.iter().position(|s| *s == this.settings_panel.shortcut.surface).unwrap_or(0);
                let len = surfaces.len();
                let next = match event.keystroke.key.as_str() {
                    "left" => (index + len - 1) % len,
                    "right" => (index + 1) % len,
                    "home" => 0,
                    "end" => len - 1,
                    _ => return,
                };
                cx.stop_propagation();
                this.open_display_surface(surfaces[next], cx);
            }))
            .children(tiles)
    }

    /// The Main page: one card holding `.settings-window-group`.
    fn render_main_display_page(&mut self, cx: &mut Context<Self>) -> Div {
        let w = self.settings.window.clone();
        let behavior_options = ["floating", "normal", "desktop"]
            .into_iter()
            .map(|v| {
                let option = SelectOption::new(v, t(&format!("settings.windowBehavior.{v}")));
                if v == "desktop" { option.described(t("settings.display.windowBehaviorNote")) } else { option }
            })
            .collect();
        let reset_behavior = (w.window_behavior != "floating").then_some((
            "reset-window-behavior",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.window.window_behavior = "floating".into();
                this.window_settings_changed(window, cx);
            }) as OnAct,
        ));
        let behavior = settings_item(
            item_title(t("settings.display.windowBehavior"), reset_behavior, cx),
            self.render_select(
                "window-behavior-select",
                &w.window_behavior,
                behavior_options,
                |this, value, window, cx| {
                    this.settings.window.window_behavior = value.to_string();
                    this.window_settings_changed(window, cx);
                },
                cx,
            ),
            false,
        );
        let mut rows = vec![CardRow::Item(behavior)];
        // `#keepAboveTaskbarRow`: Windows, and only while floating above apps.
        if cfg!(target_os = "windows") && w.window_behavior == "floating" {
            let reset = w.keep_above_taskbar.then_some((
                "reset-keep-above-taskbar",
                (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.window.keep_above_taskbar = false;
                    this.window_settings_changed(window, cx);
                }) as OnAct,
            ));
            rows.push(CardRow::Item(
                settings_item(
                    item_title(t("settings.display.keepAboveTaskbar"), reset, cx),
                    switch("keep-above-taskbar-switch", w.keep_above_taskbar, false).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let s = &mut this.settings.window;
                            s.keep_above_taskbar = !s.keep_above_taskbar;
                            this.window_settings_changed(window, cx);
                        },
                    )),
                    false,
                )
                .child(item_desc(t("settings.display.keepAboveTaskbarNote"))),
            ));
        }
        rows.push(CardRow::Item(self.render_shortcut_item(cx)));
        div().flex().flex_col().gap(px(8.)).min_w_0().child(display_card(t(DisplaySurface::Main.title_key()), rows))
    }

    /// A toggleable surface's page: `.display-settings-hero` above
    /// `.display-settings-cards` (dimmed while the surface is off).
    fn render_surface_page(&mut self, surface: DisplaySurface, cx: &mut Context<Self>) -> Div {
        let enabled = self.surface_enabled(surface);
        let summary = if enabled { self.surface_summary(surface) } else { String::new() };
        let sub: SharedString = if enabled && !summary.is_empty() { summary.into() } else { t(surface.intro_key()) };
        let help_open = enabled && self.settings_panel.shortcut.help_open == Some(surface);
        let mut title_row = div().flex().items_center().gap(px(4.)).min_w_0().child(
            div()
                .text_size(theme::ts(12.5))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(relative(1.3))
                .text_color(theme::text())
                .child(t(surface.title_key())),
        );
        if enabled {
            title_row = title_row.child(self.render_hero_help(surface, help_open, cx));
        }
        let hero = page_card()
            .bg(alpha(theme::panel_rgb(), 0.32))
            .flex_row()
            .items_start()
            .justify_between()
            .gap(px(10.))
            .child(div().flex().flex_col().gap(px(2.)).flex_1().min_w_0().child(title_row).child(
                div().text_size(theme::ts(10.)).line_height(relative(1.45)).text_color(theme::muted()).child(sub),
            ))
            .child(div().flex_none().mt(px(2.)).child(
                switch(SharedString::from(format!("display-switch-{}", surface.id())), enabled, false).on_click(
                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.settings_panel.shortcut.help_open = None;
                        this.toggle_surface(surface, window, cx);
                    }),
                ),
            ));
        let cards = match surface {
            DisplaySurface::Main => Vec::new(),
            DisplaySurface::EdgeDock => self.render_edge_dock_cards(cx),
            DisplaySurface::Notch => self.render_notch_cards(cx),
            DisplaySurface::FloatingBubble => self.render_floating_bubble_cards(cx),
            DisplaySurface::Tray => self.render_tray_cards(cx),
        };
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .min_w_0()
            .child(hero)
            .child(div().flex().flex_col().gap(px(8.)).min_w_0().when(!enabled, |el| el.opacity(0.55)).children(cards))
    }

    /// `helpPopover.js` `open` / `leave`: it closes 150ms after the pointer
    /// left both the trigger and the popover.
    fn hover_hero_help(&mut self, surface: DisplaySurface, part: usize, hovered: bool, cx: &mut Context<Self>) {
        let state = &mut self.settings_panel.shortcut;
        if state.help_open.is_none() {
            state.help_over = [false; 2];
        }
        state.help_over[part] = hovered;
        state.help_close = None;
        if hovered {
            state.help_open = Some(surface);
            cx.notify();
        } else if state.help_open.is_some() && state.help_over == [false; 2] {
            state.help_close = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_millis(150)).await;
                let _ = this.update(cx, |this, cx| {
                    this.settings_panel.shortcut.help_open = None;
                    cx.notify();
                });
            }));
        }
    }

    /// `.display-settings-hero-help`: an "i" that opens the intro as a
    /// `.settings-help-popover`.
    fn render_hero_help(&mut self, surface: DisplaySurface, open: bool, cx: &mut Context<Self>) -> Div {
        let trigger = div()
            .id(SharedString::from(format!("display-help-trigger-{}", surface.id())))
            .test_support()
            .relative()
            .size(px(18.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(8.))
            .text_color(if open { theme::text() } else { theme::muted() })
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .child(
                div()
                    .absolute()
                    .top(px(3.5))
                    .left(px(3.5))
                    .size(px(11.))
                    .rounded_full()
                    .border_1()
                    .border_color(alpha(theme::overlay_rgb(), if open { 0.9 } else { 0.5 })),
            )
            .child("i")
            .map(|el| crate::ui::popover_trigger(el, "display-help"))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| this.hover_hero_help(surface, 0, *hovered, cx)))
            // A click opens it as the pointer does; it never closes it.
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.hover_hero_help(surface, 0, true, cx)));
        let popover = open.then(|| {
            deferred(
                anchored().snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id(SharedString::from(format!("display-help-popover-{}", surface.id())))
                        .occlude()
                        .mt(px(22.))
                        .w(px(280.))
                        .p(px(12.))
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.96))
                        .shadow_lg()
                        .map(crate::native::glass_chrome::popup)
                        .text_size(theme::ts(10.))
                        .line_height(relative(1.6))
                        .text_color(theme::text())
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                "display-help",
                                cx.listener(|this, _, _, cx| {
                                    this.settings_panel.shortcut.help_open = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                            this.hover_hero_help(surface, 1, *hovered, cx)
                        }))
                        .child(t(surface.intro_key())),
                ),
            )
            .with_priority(2)
        });
        div().relative().flex_none().child(trigger).children(popover)
    }

    /// `.settings-shortcut-item`: the value pill is the record button.
    fn render_shortcut_item(&mut self, cx: &mut Context<Self>) -> Div {
        let shortcut = self.settings.window.window_toggle_shortcut.clone();
        let focus = self.settings_panel.shortcut.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        let recorder = &self.settings_panel.shortcut;
        let (recording, invalid) = (recorder.recording, recorder.invalid);
        let status = self.native_shortcut_status(&shortcut);
        let display = format_window_toggle_shortcut(&shortcut, &t("settings.shortcut.record"));
        let note_text = if recording {
            t(if invalid {
                "settings.display.windowShortcutInvalid"
            } else {
                "settings.display.windowShortcutListening"
            })
        } else if shortcut.is_empty() || status == "registered" {
            t("settings.display.windowShortcutNote")
        } else {
            t_with("settings.display.windowShortcutConflict", &[("shortcut", &display)])
        };
        let error = (recording && invalid) || (!shortcut.is_empty() && status != "registered");
        let value = div()
            .id("window-shortcut-value")
            .test_support()
            .track_focus(&focus)
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(44.))
            .h(px(30.))
            .px(px(9.))
            .border_1()
            .rounded(px(6.))
            .text_size(theme::ts(11.))
            .cursor_pointer()
            .map(|el| {
                if recording {
                    el.border_color(rgba(0x73bdf5b8)).text_color(theme::blue())
                } else {
                    el.border_color(theme::line()).text_color(theme::text())
                }
            })
            .bg(alpha(theme::overlay_rgb(), 0.052))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let recorder = &mut this.settings_panel.shortcut;
                recorder.recording = true;
                recorder.invalid = false;
                if let Some(focus) = recorder.focus.clone() {
                    window.focus(&focus, cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !this.settings_panel.shortcut.recording {
                    return;
                }
                cx.stop_propagation();
                match shortcut_from_keystroke(&event.keystroke) {
                    Ok(None) => this.settings_panel.shortcut.recording = false,
                    Ok(Some(shortcut)) => {
                        this.settings_panel.shortcut.recording = false;
                        this.settings.window.window_toggle_shortcut = shortcut;
                        this.window_settings_changed(window, cx);
                    }
                    Err(()) => this.settings_panel.shortcut.invalid = true,
                }
                cx.notify();
            }))
            .child(if recording { t("settings.shortcut.recording") } else { display.into() });
        let clear_enabled = !shortcut.is_empty() || recording;
        let clear = div()
            .id("window-shortcut-clear")
            .test_support()
            .flex()
            .items_center()
            .h(px(30.))
            .px(px(8.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .when(!clear_enabled, |el| el.opacity(0.5))
            .when(clear_enabled, |el| {
                el.cursor_pointer().hover(|s| s.border_color(theme::line_strong())).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.settings_panel.shortcut.recording = false;
                        this.settings.window.window_toggle_shortcut.clear();
                        this.window_settings_changed(window, cx);
                    },
                ))
            })
            .child(t("settings.shortcut.clear"));
        settings_item(
            div().child(t("settings.display.windowShortcut")),
            div().flex().gap(px(6.)).flex_none().child(value).child(clear),
            true,
        )
        .child(item_desc(note_text).when(error, |el| el.text_color(theme::red())))
    }

    /// The Tray page's cards (`SURFACES.tray.cards`): content (text,
    /// composer, provider badge) and window & taskbar/Dock (tray-only mode
    /// and its note, hide app icon and its note).
    fn render_tray_cards(&mut self, cx: &mut Context<Self>) -> Vec<Div> {
        let w = self.settings.window.clone();
        let toggle_row = |id: &'static str,
                          title: SharedString,
                          on: bool,
                          reset: Option<(&'static str, OnAct)>,
                          act: OnAct,
                          cx: &mut Context<Self>| {
            settings_item(
                item_title(title, reset, cx),
                switch(id, on, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| act(this, window, cx))),
                false,
            )
        };
        let options: Vec<SelectOption> =
            TRAY_CONTENT_OPTIONS.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect();
        debug_assert_eq!(options.len(), TRAY_CONTENTS.len());
        let reset_content = (w.tray_content != "tokens").then_some((
            "reset-tray-content",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.window.tray_content = "tokens".into();
                this.window_settings_changed(window, cx);
            }) as OnAct,
        ));
        let content = settings_item(
            item_title(t("settings.display.trayText"), reset_content, cx),
            self.render_select(
                "tray-content-select",
                &w.tray_content,
                options,
                |this, value, window, cx| {
                    this.settings.window.tray_content = value.to_string();
                    this.window_settings_changed(window, cx);
                },
                cx,
            ),
            false,
        );
        // M7d: `#trayComposer`
        let composer = self.render_tray_composer(super::tray_composer::Surface::Tray, cx);
        let badge = toggle_row(
            "tray-provider-badge-switch",
            t("settings.display.trayProviderBadge"),
            w.show_tray_provider_badge,
            w.show_tray_provider_badge.then_some((
                "reset-tray-provider-badge",
                (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.window.show_tray_provider_badge = false;
                    this.window_settings_changed(window, cx);
                }) as OnAct,
            )),
            |this, window, cx| {
                let s = &mut this.settings.window;
                s.show_tray_provider_badge = !s.show_tray_provider_badge;
                this.window_settings_changed(window, cx);
            },
            cx,
        );
        let display = vec![CardRow::Item(content), CardRow::Block(div().child(composer)), CardRow::Item(badge)];

        let mut window_rows = vec![CardRow::Item(toggle_row(
            "tray-mode-switch",
            t("settings.display.trayMode"),
            w.tray_mode,
            None,
            |this, window, cx| {
                let s = &mut this.settings.window;
                s.tray_mode = !s.tray_mode;
                let tray_mode = s.tray_mode;
                this.window_settings_changed(window, cx);
                if tray_mode {
                    // Entering tray mode keeps the popover open where the tray anchors it.
                    this.show_main_window(window, cx);
                }
            },
            cx,
        ))];
        // `#trayOptions`
        if w.tray_mode {
            window_rows.push(CardRow::Block(note(t("settings.display.trayNote")).pl(px(12.)).pb(px(4.))));
        }
        // `syncHideAppIconControl`: offered only with a tray icon and without
        // tray-only mode, on Windows and macOS.
        if cfg!(any(target_os = "macos", target_os = "windows")) && w.show_tray_icon && !w.tray_mode {
            window_rows.push(CardRow::Item(toggle_row(
                "hide-app-icon-switch",
                t("settings.display.hideAppIcon"),
                w.hide_app_icon,
                w.hide_app_icon.then_some((
                    "reset-hide-app-icon",
                    (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.window.hide_app_icon = false;
                        this.window_settings_changed(window, cx);
                    }) as OnAct,
                )),
                |this, window, cx| {
                    let s = &mut this.settings.window;
                    s.hide_app_icon = !s.hide_app_icon;
                    this.window_settings_changed(window, cx);
                },
                cx,
            )));
            // `#hideAppIconOptions`
            if w.hide_app_icon {
                window_rows.push(CardRow::Block(note(t("settings.display.hideAppIconNote")).pl(px(12.)).pb(px(4.))));
            }
        }
        vec![
            display_card(t("settings.displayModes.group.trayDisplay"), display),
            display_card(t("settings.displayModes.group.trayWindow"), window_rows),
        ]
    }
}

/// `.display-settings-tile-dot`: green with a glow while the surface is on.
fn tile_dot(enabled: bool) -> Div {
    div().absolute().top(px(4.)).right(px(4.)).size(px(5.)).rounded_full().map(|el| {
        if enabled {
            let glow: Hsla = theme::success().into();
            el.bg(theme::success()).shadow(vec![BoxShadow {
                color: glow.opacity(0.55),
                offset: point(px(0.), px(0.)),
                blur_radius: px(6.),
                spread_radius: px(0.),
                inset: false,
            }])
        } else {
            el.bg(alpha(theme::line_rgb(), 0.32))
        }
    })
}

/// `.display-settings-thumb`: a 34×22 miniature screen whose mark shows
/// where the surface lives (the menu-bar strip moves to the bottom on
/// Windows and is gone on Linux).
fn tile_thumb(surface: DisplaySurface, selected: bool, edge_left: bool) -> Div {
    let windows = cfg!(target_os = "windows");
    let linux = cfg!(target_os = "linux");
    let mark =
        div().absolute().map(|el| if selected { el.bg(theme::accent()) } else { el.bg(theme::text()).opacity(0.68) });
    // Positions are inside the 1px border (a 32×20 box).
    let mark = match surface {
        DisplaySurface::Main => mark.top(px(6.)).bottom(px(4.)).left(px(7.)).right(px(7.)).rounded(px(2.)),
        DisplaySurface::EdgeDock => {
            let m = mark.w(px(4.)).h(px(14.)).top(px(5.));
            if edge_left {
                m.left_0().rounded_tr(px(2.)).rounded_br(px(2.))
            } else {
                m.right_0().rounded_tl(px(2.)).rounded_bl(px(2.))
            }
        }
        DisplaySurface::Notch => mark.w(px(15.)).h(px(5.)).top_0().left(px(9.)).rounded_bl(px(3.)).rounded_br(px(3.)),
        DisplaySurface::FloatingBubble => mark.w(px(13.)).h(px(5.)).left(px(9.5)).top(px(7.5)).rounded(px(4.)),
        DisplaySurface::Tray => {
            if linux {
                mark.size(px(6.)).left(px(13.)).top(px(7.)).rounded(px(1.5))
            } else {
                let m = mark.w(px(11.)).h(px(2.)).right(px(2.5)).rounded(px(1.));
                if windows { m.bottom(px(0.5)) } else { m.top(px(0.5)) }
            }
        }
    };
    let strip = (!linux).then(|| {
        let s = div().absolute().left_0().right_0().h(px(3.)).bg(alpha(theme::line_rgb(), 0.16));
        if windows { s.bottom_0() } else { s.top_0() }
    });
    div()
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(22.))
        .border_1()
        .rounded(px(4.))
        .overflow_hidden()
        .map(|el| {
            if selected {
                el.border_color(alpha(theme::accent_rgb(), 0.55)).bg(alpha(theme::accent_rgb(), 0.08))
            } else {
                el.border_color(alpha(theme::line_rgb(), 0.34)).bg(alpha(theme::line_rgb(), 0.06))
            }
        })
        .children(strip)
        .child(mark)
}
