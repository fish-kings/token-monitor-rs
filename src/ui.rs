//! Small building blocks shared by the views.

use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::catalog::{self, BarPaint};

use crate::theme::{self, alpha};

/// `font-variant-numeric: tabular-nums`
pub fn tabular_nums() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// The bar colour for a client or vendor id (`vendorPresentation`).
pub fn vendor_fill(id: &str) -> Rgba {
    match crate::settings::appearance::extra::vendor_override(id)
        .map(BarPaint::Rgb)
        .or(catalog::vendor(id).map(|v| v.bar_paint()))
    {
        Some(BarPaint::Ink) => theme::text(),
        Some(BarPaint::Rgb(c)) => rgb(c),
        None => rgb(catalog::DEFAULT_VENDOR_COLOR),
    }
}

/// `.bar` / `.bar-fill`: a 6px track filled to `fraction`.
pub fn bar(fraction: f32, fill: impl Into<Hsla>) -> Div {
    div()
        .w_full()
        .h(px(6.))
        .rounded(px(3.))
        .overflow_hidden()
        .bg(alpha(theme::sunken_rgb(), 0.46))
        .child(div().h_full().w(relative(fraction.clamp(0.0, 1.0))).rounded(px(3.)).bg(fill.into()))
}

/// A muted one-line message in place of a list (`.breakdown` empty state).
pub fn empty_message(text: impl Into<SharedString>) -> AnyElement {
    div()
        .flex_1()
        .pt(px(12.))
        .text_size(theme::ts(11.))
        .text_color(theme::muted())
        .child(text.into())
        .into_any_element()
}

/// `.accordion-row`: label (+ optional percent) on the left, value right.
pub fn accordion_row(label: impl Into<SharedString>, value: impl Into<SharedString>, percent: Option<String>) -> Div {
    div()
        .flex()
        .justify_between()
        .items_baseline()
        .gap(px(12.))
        .text_size(theme::ts(11.))
        .line_height(theme::ts(14.85))
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .items_baseline()
                .gap(px(6.))
                .text_color(theme::muted())
                .child(div().min_w_0().truncate().child(label.into()))
                .when_some(percent, |el, p| el.child(div().text_size(theme::ts(10.)).opacity(0.6).child(p))),
        )
        .child(div().flex_none().text_color(theme::text()).opacity(0.85).child(value.into()))
}

/// `.row-accordion-inner` > `.accordion-content`
pub fn accordion() -> Div {
    div()
        .ml(px(4.))
        .pl(px(12.))
        .border_l_1()
        .border_color(alpha(theme::overlay_rgb(), 0.08))
        .flex()
        .flex_col()
        .gap(px(3.))
        .pt(px(5.))
        .pb(px(2.))
}

/// The bare text input of a field drawn by its container, `height` tall.
/// (`Input`'s own `h` only sizes a multi-line one; a single line keeps 32px.)
pub fn field_input(input: &Entity<InputState>, height: impl Into<Length> + Clone) -> Input {
    let input = Input::new(input).appearance(false).bordered(false).text_size(theme::ts(11.)).px_0().py_0();
    Styled::h(input, height)
}

thread_local! {
    /// The popover trigger under the latest press, and where the press was.
    static PRESSED_TRIGGER: std::cell::RefCell<Option<(SharedString, Point<Pixels>)>> = const { std::cell::RefCell::new(None) };
}

/// Marks the element that toggles the popover `key`: a press on it is not
/// "outside" the popover, so its click closes an open one
/// (`!trigger.contains(target) && !popup.contains(target)`).
pub fn popover_trigger<E: InteractiveElement>(el: E, key: impl Into<SharedString>) -> E {
    let key = key.into();
    el.capture_any_mouse_down(move |press, _, _| {
        PRESSED_TRIGGER.set(Some((key.clone(), press.position)));
    })
}

/// `on_mouse_down_out` for the popover `key`, sparing presses on its trigger.
/// The trigger paints first, being under the popover, so it saw the press.
pub fn popover_outside<E: InteractiveElement>(
    el: E,
    key: impl Into<SharedString>,
    close: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> E {
    let key = key.into();
    el.on_mouse_down_out(move |press, window, cx| {
        let on_trigger =
            PRESSED_TRIGGER.with_borrow(|t| t.as_ref().is_some_and(|(k, at)| *k == key && *at == press.position));
        if !on_trigger {
            close(press, window, cx);
        }
    })
}

/// `handlePeriodMenuNavigation`: the item a key moves a menu's focus to.
pub fn menu_target_index(key: &str, current: Option<usize>, count: usize) -> Option<usize> {
    let last = count.checked_sub(1)?;
    let current = current.unwrap_or(0).min(last);
    match key {
        "down" => Some((current + 1) % count),
        "up" => Some((current + last) % count),
        "home" => Some(0),
        "end" => Some(last),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::menu_target_index;

    #[test]
    fn menu_keys_wrap_around() {
        assert_eq!(menu_target_index("down", Some(2), 3), Some(0));
        assert_eq!(menu_target_index("up", Some(0), 3), Some(2));
        assert_eq!(menu_target_index("down", None, 3), Some(1));
        assert_eq!(menu_target_index("home", Some(2), 3), Some(0));
        assert_eq!(menu_target_index("end", Some(0), 3), Some(2));
        assert_eq!(menu_target_index("left", Some(0), 3), None);
        assert_eq!(menu_target_index("down", None, 0), None);
    }
}
