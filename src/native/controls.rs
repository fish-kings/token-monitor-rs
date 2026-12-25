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
    /// `--footer-disclosure-width` opens with it, so nothing in the footer is
    /// ever under the translucent button; `beside` is whether something was
    /// there and needs time to move (`--footer-secondary-reveal-delay`).
    pub(crate) fn render_utility_actions(&mut self, beside: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let swapped = self.settings.window.settings_in_titlebar;
        let target = self.native_utility_hovered() || self.settings_open;
        let (room, shown, slide) = self.native.utility_motion(target, beside);
        let settings = self.render_settings_button(cx);
        let refresh = self.render_refresh_button(cx);
        let (primary, secondary) = if swapped { (refresh, settings) } else { (settings, refresh) };
        div()
            .id("utility-actions")
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .pl(px((34. + 6.) * room))
            // Entering reveals; leaving is the whole group's (`render_footer`).
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                if *hovered {
                    this.set_native_utility_hovered(true);
                    cx.notify();
                }
            }))
            .child(primary)
            .when(shown > 0., |el| {
                // `opacity 0 → 1`, `translateX(8px) → none`
                let right = 34. + 6. - 8. * (1. - slide);
                el.child(div().absolute().top_0().right(px(right)).opacity(shown).child(secondary))
            })
    }

    /// Whether the footer has room for `.tool-detail-footer` (Tokens / Models,
    /// Tools / Models).
    ///
    /// As upstream, it keeps its 104px and the view switcher shrinks, down to
    /// its icon here; only then, or beside the update button (`flex-shrink:
    /// 1`, styles.css:7884), does the switch shrink, its labels ending in an
    /// ellipsis. The room of the revealed action counts too: upstream lays
    /// that button over the switch instead.
    pub(crate) fn footer_switch_fits(&self) -> bool {
        let (revealed, moving) = self.native.utility_reveal;
        let open = self.native.utility_hovered || revealed || moving.is_some();
        footer_switch_fits(self.viewport_width, self.update_notice().is_some(), open)
    }

    /// `.refresh-button`
    fn render_refresh_button(&self, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.limits.probing > 0 || (self.view == crate::views::View::Status && self.service_status_busy());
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

impl super::NativeState {
    /// The secondary footer action's reveal: how far its room is open, its
    /// opacity and its slide, each 0–1 (styles.css 608-660, 8507-8568).
    fn utility_motion(&mut self, target: bool, beside: bool) -> (f32, f32, f32) {
        let (was, _) = self.utility_reveal;
        if was != target {
            self.utility_reveal = (target, (!theme::reduce_motion()).then(std::time::Instant::now));
        }
        let Some(at) = self.utility_reveal.1 else { return reveal_at(target, beside, f32::MAX) };
        let ms = at.elapsed().as_secs_f32() * 1000.;
        if ms >= REVEAL_DELAY_MS + REVEAL_SLIDE_MS {
            self.utility_reveal.1 = None;
        } else {
            crate::shell::request_frame();
        }
        reveal_at(target, beside, ms)
    }
}

/// `.view-switcher` reduced to its icon and its chevron.
pub(crate) fn view_switcher_min() -> f32 {
    if crate::native::glass_chrome::active() { 11. + 15. + 8. + 28. + 3. } else { 8. + 15. + 8. + 24. + 3. }
}

/// The switch gets what the switcher's icon, the gaps and the buttons leave;
/// below 56px not even "模…" fits.
fn footer_switch_fits(viewport: f32, pill: bool, open: bool) -> bool {
    let buttons = 34. + if pill { 34. + 6. } else { 0. } + if open { 34. + 6. } else { 0. };
    viewport - 28. - 2. * 8. - buttons - view_switcher_min() >= 56.
}

const REVEAL_FADE_MS: f32 = 160.;
const REVEAL_SLIDE_MS: f32 = 180.;
const REVEAL_DELAY_MS: f32 = 180.;

/// (room, opacity, slide) `ms` after the reveal turned to `target`. The room
/// opens first when something has to move out of the way.
fn reveal_at(target: bool, beside: bool, ms: f32) -> (f32, f32, f32) {
    let slide = |ms: f32| crate::shell::cubic_bezier(0.22, 1., 0.36, 1., (ms / REVEAL_SLIDE_MS).clamp(0., 1.));
    let fade = |ms: f32| crate::shell::cubic_bezier(0.25, 0.1, 0.25, 1., (ms / REVEAL_FADE_MS).clamp(0., 1.));
    if !target {
        return (1. - slide(ms), 1. - fade(ms), 1. - slide(ms));
    }
    let later = if beside { ms - REVEAL_DELAY_MS } else { ms };
    (if beside { slide(ms) } else { 1. }, fade(later), slide(later))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn the_footer_switch_goes_only_beside_both_buttons() {
        assert!(footer_switch_fits(240., false, true));
        assert!(footer_switch_fits(240., true, false));
        assert!(!footer_switch_fits(240., true, true));
        assert!(footer_switch_fits(280., true, true));
    }

    #[::core::prelude::v1::test]
    fn the_room_opens_before_the_button_shows() {
        // Nothing beside it: the fade starts at once.
        assert!(reveal_at(true, false, 80.).1 > 0.);
        // A neighbour first moves its 40px, then the button fades in.
        let (room, shown, _) = reveal_at(true, true, 180.);
        assert!(room > 0.999 && shown < 0.001, "{room} {shown}");
        assert!(reveal_at(true, true, 170.).1 < 0.001);
        for beside in [false, true] {
            let (room, shown, slide) = reveal_at(true, beside, 400.);
            assert!(room > 0.999 && shown > 0.999 && slide > 0.999);
            let (room, shown, _) = reveal_at(false, beside, 400.);
            assert!(room < 0.001 && shown < 0.001);
        }
    }
}
