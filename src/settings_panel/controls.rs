//! Building blocks of the settings panel, styled after upstream's
//! `.settings-panel` form rules in `renderer/styles.css`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::t;
use crate::theme::{self, alpha};

/// A change handler for a select or option group.
pub(crate) type OnPick = fn(&mut TokenMonitor, &str, &mut Window, &mut Context<TokenMonitor>);
/// A click handler without a value.
pub(crate) type OnAct = fn(&mut TokenMonitor, &mut Window, &mut Context<TokenMonitor>);

/// `createSettingReset`'s click (A:11471–11484): run the reset and, when its
/// settings write fails, `window.alert(t('settings.common.resetSettingFailed'))`.
pub(crate) fn run_reset(
    this: &mut TokenMonitor,
    window: &mut Window,
    cx: &mut Context<TokenMonitor>,
    reset: impl FnOnce(&mut TokenMonitor, &mut Window, &mut Context<TokenMonitor>),
) {
    let before = this.settings_panel.save_failures;
    reset(this, window, cx);
    if this.settings_panel.save_failures != before {
        // The alert has one button, so its answer is not awaited.
        drop(window.prompt(
            PromptLevel::Warning,
            &t("settings.common.resetSettingFailed"),
            None,
            &[PromptButton::Ok("OK".into())],
            cx,
        ));
    }
}

pub(crate) struct SelectOption {
    pub value: SharedString,
    pub label: SharedString,
    /// `data-select-description`: a second line under the label.
    pub description: Option<SharedString>,
}

impl SelectOption {
    pub fn new(value: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self { value: value.into(), label: label.into(), description: None }
    }

    pub fn described(mut self, description: impl Into<SharedString>) -> Self {
        self.description = Some(description.into());
        self
    }
}

/// `.settings-item`: title (and controls) on the first line, an optional
/// description wrapping to a full-width second line. `divided` draws the
/// `.settings-item + .settings-item` rule.
pub(crate) fn settings_item(title: impl IntoElement, control: impl IntoElement, divided: bool) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(12.))
        .gap_y(px(3.))
        .min_w_0()
        .min_h(px(32.))
        .py(px(5.))
        .text_size(theme::ts(11.))
        .text_color(theme::text())
        .when(divided, |el| el.border_t_1().border_color(theme::row_divider()))
        .child(div().flex_1().min_w_0().child(title))
        .child(control)
}

/// `.settings-item-desc` placed on its own line inside a `.settings-item`.
pub(crate) fn item_desc(text: impl Into<SharedString>) -> Div {
    div()
        .w_full()
        .pb(px(2.))
        .text_size(theme::ts(9.5))
        .line_height(relative(1.5))
        .text_color(theme::muted())
        .child(text.into())
}

/// `.settings-note`
pub(crate) fn note(text: impl Into<SharedString>) -> Div {
    div().text_size(theme::ts(10.)).line_height(relative(1.45)).text_color(theme::muted()).child(text.into())
}

/// `.settings-group-header` (uppercase, tracked).
pub(crate) fn group_header(text: impl Into<SharedString>) -> Div {
    div()
        .flex()
        .items_center()
        .justify_between()
        .text_size(theme::ts(9.))
        .opacity(0.9)
        .text_color(theme::muted())
        .child(text.into().to_uppercase())
}

/// `.settings-section-details-inner > .settings-page-card`
pub(crate) fn page_card() -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .px(px(10.))
        .py(px(8.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(12.))
        .bg(alpha(theme::panel_rgb(), 0.22))
}

/// `.settings-item-title` with the `.settings-reset-button` beside it when
/// the value differs from its default (`data-reset-setting`).
pub(crate) fn item_title(
    title: impl Into<SharedString>,
    reset: Option<(&'static str, OnAct)>,
    cx: &mut Context<TokenMonitor>,
) -> Div {
    div().flex().items_center().gap(px(2.)).min_w_0().child(div().min_w_0().child(title.into())).when_some(
        reset,
        |el, (id, on_reset)| {
            el.child(
                div()
                    .id(id)
                    .test_support()
                    .size(px(20.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_color(theme::muted())
                    .hover(|s| s.text_color(theme::text()))
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| run_reset(this, window, cx, on_reset)),
                    )
                    .child(svg().path(ui_icon("actions", "undo-2")).size(px(10.)).text_color(theme::muted())),
            )
        },
    )
}

/// `.settings-switch` (34 × 20 pill with a 14px knob).
pub(crate) fn switch(
    id: impl Into<ElementId>,
    on: bool,
    disabled: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id.into())
        .test_support()
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .rounded_full()
        .border_1()
        .map(|el| {
            if on {
                el.border_color(alpha(theme::accent_rgb(), 0.5)).bg(alpha(theme::accent_rgb(), 0.88))
            } else {
                el.border_color(alpha(theme::line_rgb(), 0.16)).bg(alpha(theme::sunken_rgb(), 0.55))
            }
        })
        .when(disabled, |el| el.opacity(0.4))
        .when(!disabled, |el| el.cursor_pointer())
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 16. } else { 2. }))
                .size(px(14.))
                .rounded_full()
                .shadow_sm()
                .bg(if on { rgb(theme::panel_rgb()) } else { theme::muted() }),
        )
}

/// `.inline-options` radio pills.
pub(crate) fn inline_options(
    id: &'static str,
    value: &str,
    options: Vec<SelectOption>,
    on_pick: OnPick,
    cx: &mut Context<TokenMonitor>,
) -> Div {
    div().flex().items_center().flex_none().children(options.into_iter().map(|option| {
        let checked = option.value.as_ref() == value;
        let picked = option.value.clone();
        div()
            .id(SharedString::from(format!("{id}-{}", option.value)))
            .test_support()
            .px(px(10.))
            .py(px(4.))
            .rounded_full()
            .text_size(theme::ts(11.))
            .cursor_pointer()
            .map(|el| {
                if checked {
                    el.bg(alpha(theme::overlay_rgb(), 0.12)).text_color(theme::text())
                } else {
                    el.text_color(theme::muted()).hover(|s| s.text_color(theme::text()))
                }
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| on_pick(this, &picked, window, cx)))
            .child(option.label)
    }))
}

/// A trigger's bounds and the window's height.
type SelectPlace = Rc<Cell<(Bounds<Pixels>, Pixels)>>;

thread_local! {
    /// Where each select's trigger was last laid out, and the window's height.
    static SELECT_BOUNDS: RefCell<HashMap<&'static str, SelectPlace>> = RefCell::default();
}

/// `popupPosition`: whether a select's popup opens above its trigger, which
/// it does only when it does not fit below and there is more room above, and
/// how tall it may be.
fn popup_side(top: f32, bottom: f32, window_height: f32, height: f32) -> (bool, f32) {
    let (gap, gutter) = (4., 8.);
    let below = (window_height - bottom - gap - gutter).max(0.);
    let above = (top - gap - gutter).max(0.);
    let opens_above = height > below && above > below;
    (opens_above, if opens_above { above } else { below }.min(320.))
}

impl TokenMonitor {
    /// `.select-control-trigger` with its `.select-control-popup`.
    pub(crate) fn render_select(
        &self,
        id: &'static str,
        value: &str,
        options: Vec<SelectOption>,
        on_pick: OnPick,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.render_select_look(id, value, options, on_pick, false, cx)
    }

    /// The select in a row of the subscription sheet (`.subs-sheet-row >
    /// .select-control-trigger`): no frame until hovered, and a Tab stop with
    /// the arrow keys.
    pub(crate) fn render_row_select(
        &self,
        id: &'static str,
        value: &str,
        options: Vec<SelectOption>,
        on_pick: OnPick,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.render_select_look(id, value, options, on_pick, true, cx).max_w_full()
    }

    fn render_select_look(
        &self,
        id: &'static str,
        value: &str,
        options: Vec<SelectOption>,
        on_pick: OnPick,
        row: bool,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        use crate::subscriptions::sheet::{control_focus, either};
        let open = self.settings_panel.open_select == Some(id);
        let label = options
            .iter()
            .find(|o| o.value.as_ref() == value)
            .map(|o| o.label.clone())
            .unwrap_or_else(|| SharedString::from(value.to_string()));
        let has_descriptions = options.iter().any(|o| o.description.is_some());
        let at = options.iter().position(|o| o.value.as_ref() == value).unwrap_or(0);
        let count = options.len();
        let cursor = self.settings_panel.select_cursor.min(count.saturating_sub(1));
        let under_cursor = options.get(cursor).map(|o| o.value.clone()).filter(|_| open && row);
        let focus = row.then(|| control_focus(id, cx));
        let place = SELECT_BOUNDS.with_borrow_mut(|all| all.entry(id).or_default().clone());
        let seen = place.clone();
        let trigger = div()
            .id(id)
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, id))
            .flex()
            .items_center()
            .gap(px(7.))
            .min_w_0()
            .border_1()
            .text_color(theme::text())
            .cursor_pointer()
            .map(|el| {
                if row {
                    el.px(px(5.)).h(px(either(28., 30.))).rounded(px(6.)).text_size(theme::ts(either(12., 12.5)))
                } else {
                    el.px(px(9.)).py(px(5.)).rounded(px(8.)).text_size(theme::ts(11.))
                }
            })
            .when_some(focus, |el, focus| {
                el.role(Role::ComboBox)
                    .aria_expanded(open)
                    .track_focus(&focus)
                    .focus_visible(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.05)))
                    .on_key_down(cx.listener(move |this, key: &KeyDownEvent, _, cx| {
                        let next = match key.keystroke.key.as_str() {
                            "down" if open => cursor + 1,
                            "up" if open => cursor.saturating_sub(1),
                            "home" if open => 0,
                            "end" if open => count - 1,
                            "down" | "up" => {
                                this.settings_panel.open_select = Some(id);
                                at
                            }
                            _ => return,
                        };
                        cx.stop_propagation();
                        this.settings_panel.select_cursor = next.min(count - 1);
                        this.settings_panel.select_scroll.scroll_to_item(next.min(count - 1));
                        cx.notify();
                    }))
            })
            .map(|el| {
                if row {
                    if open {
                        el.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.05))
                    } else {
                        el.border_color(transparent_black())
                    }
                } else if open {
                    el.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.08))
                } else {
                    el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), 0.05))
                }
            })
            .hover(move |s| {
                if row {
                    s.bg(alpha(theme::overlay_rgb(), 0.05))
                } else {
                    s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.08))
                }
            })
            .on_click(cx.listener(move |this, click: &ClickEvent, window, cx| {
                let was_open = this.settings_panel.open_select == Some(id);
                this.settings_panel.open_select = if was_open { None } else { Some(id) };
                this.settings_panel.select_cursor = at;
                // Enter in the open list picks the option the arrows are on.
                if let Some(picked) = under_cursor.as_ref().filter(|_| was_open && click.is_keyboard()) {
                    on_pick(this, picked, window, cx);
                }
                cx.notify();
            }))
            .relative()
            .child(
                canvas(move |bounds, window, _| seen.set((bounds, window.viewport_size().height)), |_, _, _, _| {})
                    .absolute()
                    .inset(px(-1.)),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(svg().path(ui_icon("actions", "chevron-down")).size(px(12.)).flex_none().text_color(theme::muted()));

        let menu = open.then(|| {
            let current = value.to_string();
            let (trigger, window_height) = place.get();
            let natural = options.iter().map(|o| if o.description.is_some() { 60. } else { 26. }).sum::<f32>() + 10.;
            let (above, max_height) =
                popup_side(f32::from(trigger.top()), f32::from(trigger.bottom()), f32::from(window_height), natural);
            // `appSelects.js`: these two are left-aligned inside their cards.
            let start = matches!(id, "hub-profile-select" | "antigravity-quota-source");
            let anchor = match (above, start) {
                (true, true) => Anchor::BottomLeft,
                (true, false) => Anchor::BottomRight,
                (false, true) => Anchor::TopLeft,
                (false, false) => Anchor::TopRight,
            };
            let x = if start { trigger.left() } else { trigger.right() };
            let y = if above { trigger.top() - px(4.) } else { trigger.bottom() + px(4.) };
            deferred(
                anchored().anchor(anchor).position(point(x, y)).snap_to_window_with_margin(px(8.)).child(
                    div()
                        .id(SharedString::from(format!("{id}-menu")))
                        .occlude()
                        .p(px(4.))
                        .when(has_descriptions, |el| el.w(px(220.)))
                        .when(!has_descriptions, |el| el.min_w(trigger.size.width))
                        .max_h(px(max_height))
                        .overflow_y_scroll()
                        .when(row, |el| el.track_scroll(&self.settings_panel.select_scroll))
                        .flex()
                        .flex_col()
                        .border_1()
                        .border_color(alpha(theme::line_rgb(), 0.22))
                        .rounded(px(7.))
                        .bg(alpha(theme::glass_rgb(), 0.96))
                        .shadow_lg()
                        .map(crate::native::glass_chrome::popup)
                        .map(crate::native::glass_chrome::menu_padding)
                        .text_size(theme::ts(11.))
                        .line_height(relative(1.4))
                        .text_color(theme::text())
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                id,
                                cx.listener(|this, _, _, cx| {
                                    this.settings_panel.open_select = None;
                                    cx.notify();
                                }),
                            )
                        })
                        .children(options.into_iter().enumerate().map(|(i, option)| {
                            let selected = option.value.as_ref() == current;
                            let picked = option.value.clone();
                            div()
                                .id(SharedString::from(format!("{id}-option-{}", option.value)))
                                .test_support()
                                .flex()
                                .flex_col()
                                .gap(px(3.))
                                .min_h(px(26.))
                                .justify_center()
                                .px(px(8.))
                                .py(px(if option.description.is_some() { 6. } else { 4. }))
                                .rounded(px(5.))
                                .map(crate::native::glass_chrome::menu_item)
                                .cursor_pointer()
                                .map(|el| {
                                    if selected {
                                        el.bg(alpha(theme::accent_rgb(), 0.12)).text_color(theme::accent())
                                    } else {
                                        el.when(row && i == cursor, |el| el.bg(alpha(theme::overlay_rgb(), 0.07)))
                                            .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                                    }
                                })
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.settings_panel.open_select = None;
                                    on_pick(this, &picked, window, cx);
                                    cx.notify();
                                }))
                                .child(div().child(option.label))
                                .when_some(option.description, |el, d| {
                                    el.child(
                                        div()
                                            .text_size(theme::ts(9.5))
                                            .line_height(relative(1.45))
                                            .text_color(theme::muted())
                                            .child(d),
                                    )
                                })
                        })),
                ),
            )
            .with_priority(2)
        });

        div()
            .id(SharedString::from(format!("{id}-host")))
            .relative()
            .flex_none()
            .max_w(relative(0.58))
            .child(trigger)
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::popup_side;

    #[test]
    fn a_popup_opens_where_it_fits() {
        assert_eq!(popup_side(100., 128., 900., 600.), (false, 320.));
        assert_eq!(popup_side(546., 574., 900., 600.), (true, 320.));
        assert_eq!(popup_side(546., 574., 900., 62.), (false, 314.));
        assert_eq!(popup_side(100., 128., 300., 600.), (false, 160.));
    }
}
