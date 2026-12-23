//! In-window controls for M7a: the titlebar pin button (`#pinButton`) and
//! the footer's `.utility-actions` (Refresh + Settings, swapped by
//! `settingsInTitlebar` — `applyControlLayout`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::theme::{self, alpha};

/// `WINDOW_BEHAVIOR_ICONS`
fn behavior_icon(mode: &str) -> &'static str {
    match mode {
        "floating" => "⇧",
        "desktop" => "⇩",
        _ => "○",
    }
}

impl TokenMonitor {
    /// `#pinButton` (`syncWindowBehaviorControls`): the mode's glyph, accent
    /// while not `normal`; a click cycles floating → normal → desktop. (Its
    /// `buttonTitle` is an aria-label upstream, not a visible tooltip.)
    pub(crate) fn render_pin_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mode = self.settings.window.window_behavior.clone();
        let active = mode != "normal";
        div()
            .id("pin-button")
            .test_support()
            .w(px(34.))
            .h(px(28.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .rounded(px(7.))
            .text_size(px(14.))
            .cursor_pointer()
            .map(|el| {
                if active {
                    // `.icon-button.active`
                    el.border_color(alpha(theme::accent_rgb(), 0.58))
                        .bg(alpha(theme::accent_rgb(), 0.08))
                        .text_color(theme::accent())
                } else {
                    el.border_color(theme::line()).bg(theme::glass()).text_color(theme::text())
                }
            })
            .hover(|s| s.border_color(theme::line_strong()))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.cycle_window_behavior(window, cx)))
            .child(behavior_icon(&mode))
    }

    /// `#utilityActions`: the primary button in flow, the secondary one
    /// revealed 6px to its left on hover (always while Settings is open).
    pub(crate) fn render_utility_actions(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let swapped = self.settings.window.settings_in_titlebar;
        let reveal = self.native_utility_hovered() || self.settings_open;
        let settings = self.render_settings_button(cx);
        let refresh = self.render_refresh_button(cx);
        let (primary, secondary) = if swapped { (refresh, settings) } else { (settings, refresh) };
        div()
            .id("utility-actions")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.set_native_utility_hovered(*hovered);
                cx.notify();
            }))
            .child(primary)
            .when(reveal, |el| el.child(div().absolute().top_0().right(px(34. + 6.)).child(secondary)))
    }

    /// `.refresh-button`
    fn render_refresh_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.limits.probing > 0
            || (self.view == crate::views::View::Status && self.service_status_busy());
        div()
            .id("refresh-button")
            .test_support()
            .w(px(34.))
            .h(px(30.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .border_1()
            .rounded(px(7.))
            // `button:not(.is-refreshing, …)`: the state glow keeps its own edge.
            .map(|el| crate::native::glass_chrome::capsule(el, busy))
            .cursor_pointer()
            .border_color(theme::line())
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.refresh_now(cx)))
            .child(
                svg()
                    .path(ui_icon("actions", if busy { "spinner" } else { "refresh" }))
                    .size(px(14.))
                    .text_color(theme::text()),
            )
            .into_any_element()
    }

    /// `.icon-button.settings-icon-button`
    fn render_settings_button(&self, cx: &mut Context<Self>) -> AnyElement {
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
            .map(|el| crate::native::glass_chrome::capsule(el, false))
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
            .child(svg().path(ui_icon("actions", "settings")).size(px(13.)).text_color(if self.settings_open {
                theme::accent()
            } else {
                theme::text()
            }))
            .into_any_element()
    }
}
