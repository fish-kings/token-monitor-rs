//! `helpPopover.js`: an "i" button (`.settings-help-trigger`) whose text
//! opens over the panel on hover, focus or click.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::window::DisplaySurface;
use crate::app::TokenMonitor;
use crate::theme::{self, alpha};
use crate::ui::{Floating, PopupAlign};

pub(super) const MODEL_ALIAS_HELP: &str = "model-alias-grouping-help";
pub(super) const CUSTOM_PRICING_HELP: &str = "custom-pricing-help";
pub(super) const SYNC_TITLE_HELP: &str = "sync-content-title-help";

/// The one help popover that can be open (`active`).
#[derive(Default)]
pub struct HelpState {
    /// The open popover's trigger.
    open: Option<SharedString>,
    /// `closeTimer`: the pointer left the "i" and the popover.
    close: Option<Task<()>>,
    /// Whether the pointer is on the "i" and on the popover.
    over: [bool; 2],
    /// Where the "i" was when it opened: a scroll or a resize closes it.
    at: Rc<Cell<Option<Point<Pixels>>>>,
    focus: HashMap<SharedString, FocusHandle>,
}

/// The id of a display surface's "i".
pub(super) fn display_help(surface: DisplaySurface) -> SharedString {
    format!("display-help-trigger-{}", surface.id()).into()
}

impl TokenMonitor {
    /// The triggers' focus: focusing one opens it, leaving it closes it, and
    /// so does leaving the window.
    pub(super) fn open_help_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.settings_panel.help.focus.is_empty() {
            return;
        }
        let keys = DisplaySurface::ALL.map(display_help).into_iter();
        for key in keys.chain([MODEL_ALIAS_HELP.into(), CUSTOM_PRICING_HELP.into(), SYNC_TITLE_HELP.into()]) {
            let focus = cx.focus_handle().tab_stop(true).tab_index(0);
            let (opens, closes) = (key.clone(), key.clone());
            let subs = [
                cx.on_focus(&focus, window, move |this, _, cx| this.open_help(&opens, cx)),
                cx.on_blur(&focus, window, move |this, _, cx| {
                    this.close_help_of(&closes, cx);
                }),
            ];
            self.settings_panel._subscriptions.extend(subs);
            self.settings_panel.help.focus.insert(key, focus);
        }
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.close_help(cx);
            }
        });
        self.settings_panel._subscriptions.push(sub);
    }

    fn open_help(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        let help = &mut self.settings_panel.help;
        help.close = None;
        if help.open.as_ref() != Some(key) {
            help.open = Some(key.clone());
            help.over = [false; 2];
            help.at.set(None);
            cx.notify();
        }
    }

    /// Closes the help `key` when it is the open one.
    fn close_help_of(&mut self, key: &str, cx: &mut Context<Self>) {
        if self.settings_panel.help.open.as_ref().is_some_and(|k| k == key) {
            self.close_help(cx);
        }
    }

    /// `closeHelp` (`syncContentForm.js`).
    pub(crate) fn close_sync_title_help(&mut self, cx: &mut Context<Self>) {
        self.close_help_of(SYNC_TITLE_HELP, cx);
    }

    pub(crate) fn close_help(&mut self, cx: &mut Context<Self>) {
        let help = &mut self.settings_panel.help;
        help.close = None;
        if help.open.take().is_some() {
            cx.notify();
        }
    }

    /// `pointerenter` / `leave`: it closes 150ms after the pointer left both
    /// parts, unless its trigger has the focus.
    fn hover_help(&mut self, key: &SharedString, part: usize, hovered: bool, window: &Window, cx: &mut Context<Self>) {
        if hovered {
            self.open_help(key, cx);
        }
        let help = &mut self.settings_panel.help;
        if help.open.as_ref() != Some(key) {
            return;
        }
        help.over[part] = hovered;
        if help.over == [false; 2] && !help.focus.get(key).is_some_and(|f| f.is_focused(window)) {
            help.close = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(Duration::from_millis(150)).await;
                let _ = this.update(cx, |this, cx| this.close_help(cx));
            }));
        }
    }

    /// The "i" `key` and, while open, its popover around `content`. In the
    /// Models group (`.settings-model-controls`) it is a little smaller and
    /// opens centred above; on a display page it opens below, right-aligned.
    pub(super) fn render_help(
        &mut self,
        key: SharedString,
        label: SharedString,
        models: bool,
        content: impl FnOnce() -> Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> Div {
        let help = &self.settings_panel.help;
        let open = help.open.as_ref() == Some(&key);
        let focus = help.focus.get(&key).cloned();
        let circle = if models { 10. } else { 11. };
        let (hover, press) = (key.clone(), key.clone());
        let trigger = div()
            .id(key.clone())
            .test_support()
            .role(Role::Button)
            .aria_label(label)
            .relative()
            .size(px(18.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .text_size(px(if models { 7. } else { 8. }))
            .line_height(relative(1.))
            .text_color(if open { theme::text() } else { theme::muted() })
            .cursor_pointer()
            .hover(|s| s.text_color(theme::text()))
            .child(
                div()
                    .absolute()
                    .top(px((18. - circle) / 2.))
                    .left(px((18. - circle) / 2.))
                    .size(px(circle))
                    .rounded_full()
                    .border_1()
                    .border_color(alpha(theme::overlay_rgb(), if open { 0.9 } else { 0.5 })),
            )
            .child("i")
            .map(|el| crate::ui::popover_trigger(el, key.clone()))
            .when_some(focus, |el, focus| {
                let handle = focus.clone();
                el.track_focus(&focus)
                    .focus_visible(|s| s.border_1().border_color(theme::accent()))
                    // A press elsewhere takes the focus, but not one on the text.
                    .on_mouse_down_out(cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        if handle.is_focused(window) && !this.settings_panel.help.over[1] {
                            window.blur(cx);
                        }
                    }))
            })
            .on_hover(cx.listener(move |this, over: &bool, window, cx| this.hover_help(&hover, 0, *over, window, cx)))
            // A click opens it as the pointer does; it never closes it.
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.open_help(&press, cx)));
        let popover = open.then(|| {
            let this = cx.entity().downgrade();
            let close = move |_: &mut Window, cx: &mut App| {
                let _ = this.update(cx, |this, cx| this.close_help(cx));
            };
            let hover = key.clone();
            let body = div()
                .id(SharedString::from(format!("{key}-popover")))
                .occlude()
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
                .map(|el| crate::ui::popover_outside(el, key, cx.listener(|this, _, _, cx| this.close_help(cx))))
                .on_hover(
                    cx.listener(move |this, over: &bool, window, cx| this.hover_help(&hover, 1, *over, window, cx)),
                )
                .children(content());
            let align = if models { PopupAlign::Center } else { PopupAlign::End };
            Floating::new(body, 280., align, models, close).pinned(self.settings_panel.help.at.clone())
        });
        div().relative().flex_none().child(trigger).children(popover)
    }
}
