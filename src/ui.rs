//! Small building blocks shared by the views.

use std::cell::Cell;
use std::rc::Rc;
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
    let input = Input::new(input)
        .appearance(false)
        .bordered(false)
        .text_size(theme::ts(11.))
        .text_color(theme::text())
        .px_0()
        .py_0();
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

/// `:focus-visible { outline: 2px solid var(--accent); outline-offset: 2px }`
/// around its `relative` parent of the given corner radius.
pub fn focus_outline(focus: &FocusHandle, radius: f32) -> impl IntoElement + use<> {
    focus_ring(focus, radius, 2., 2.)
}

/// `outline: {width}px solid var(--accent); outline-offset: {offset}px` while
/// `focus` is focused by the keyboard.
pub fn focus_ring(focus: &FocusHandle, radius: f32, width: f32, offset: f32) -> impl IntoElement + use<> {
    let focus = focus.clone();
    let out = width + offset;
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            if focus.is_focused(window) && window.last_input_was_keyboard() {
                window.paint_quad(quad(
                    bounds.dilate(px(out)),
                    px(radius + out),
                    transparent_black(),
                    px(width),
                    theme::accent(),
                    BorderStyle::Solid,
                ));
            }
        },
    )
    .absolute()
    .inset_0()
}

/// `align` of `popupPosition` (`selectControl.js`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PopupAlign {
    Center,
    End,
}

/// The room `popupPosition` has below and above the trigger `rect`.
fn popup_room(rect: Bounds<Pixels>, viewport: Size<Pixels>) -> (Pixels, Pixels) {
    const GAP_AND_GUTTER: Pixels = px(12.);
    ((viewport.height - rect.bottom() - GAP_AND_GUTTER).max(px(0.)), (rect.top() - GAP_AND_GUTTER).max(px(0.)))
}

/// `popupPosition`: the origin of a popup of `popup` size at the trigger
/// `rect`, 4px from it and 8px inside the window.
fn popup_origin(
    rect: Bounds<Pixels>,
    viewport: Size<Pixels>,
    popup: Size<Pixels>,
    align: PopupAlign,
    prefer_above: bool,
) -> Point<Pixels> {
    let (gap, gutter) = (px(4.), px(8.));
    let (below, above) = popup_room(rect, viewport);
    let opens_above = (prefer_above && above >= popup.height) || (popup.height > below && above > below);
    let left = match align {
        PopupAlign::Center => rect.left() + (rect.size.width - popup.width) / 2.,
        PopupAlign::End => rect.right() - popup.width,
    };
    let left = left.min(viewport.width - popup.width - gutter).max(gutter);
    point(left, if opens_above { rect.top() - gap - popup.height } else { rect.bottom() + gap })
}

type CloseFn = Box<dyn Fn(&mut Window, &mut App)>;

/// A popup drawn over everything at its trigger, which is this element's
/// `relative` parent (`popover` with `popupPosition`). It follows the trigger
/// and calls `close` once the trigger is scrolled out of view.
pub struct Floating {
    content: Option<Stateful<Div>>,
    width: f32,
    align: PopupAlign,
    prefer_above: bool,
    close: Option<CloseFn>,
    pinned: Option<Rc<Cell<Option<Point<Pixels>>>>>,
}

impl Floating {
    pub fn new(
        content: Stateful<Div>,
        width: f32,
        align: PopupAlign,
        prefer_above: bool,
        close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self { content: Some(content), width, align, prefer_above, close: Some(Box::new(close)), pinned: None }
    }

    /// Close it also when the trigger moves from where it was first drawn.
    pub fn pinned(mut self, at: Rc<Cell<Option<Point<Pixels>>>>) -> Self {
        self.pinned = Some(at);
        self
    }
}

impl Element for Floating {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        // The trigger's box.
        let style = Style { position: Position::Absolute, inset: Edges::<Length>::zero(), ..Style::default() };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        rect: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        let (Some(content), Some(close)) = (self.content.take(), self.close.take()) else { return };
        let moved = self.pinned.as_ref().is_some_and(|at| {
            let first = at.get().unwrap_or(rect.origin);
            at.set(Some(first));
            first != rect.origin
        });
        if moved || !window.content_mask().bounds.intersects(&rect) {
            window.defer(cx, close);
            return;
        }
        let viewport = window.viewport_size();
        let (below, above) = popup_room(rect, viewport);
        let width = px(self.width).min(viewport.width - px(16.));
        let mut popup = content.w(width).max_h(below.max(above)).overflow_y_scroll().test_support().into_any_element();
        let size = popup.layout_as_root(size(width.into(), AvailableSpace::MinContent), window, cx);
        let origin = popup_origin(rect, viewport, size, self.align, self.prefer_above);
        window.defer_draw(popup, origin, 2, None);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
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
    use gpui_kit::{Bounds, point, px, size};

    use super::{PopupAlign, menu_target_index, popup_origin};

    #[test]
    fn popups_open_where_they_fit() {
        let viewport = size(px(340.), px(650.));
        let at = |x: f32, y: f32| Bounds::new(point(px(x), px(y)), size(px(18.), px(18.)));
        let popup = size(px(280.), px(200.));
        // Below and right-aligned, kept 8px inside the window.
        assert_eq!(popup_origin(at(300., 100.), viewport, popup, PopupAlign::End, false), point(px(38.), px(122.)));
        assert_eq!(popup_origin(at(100., 100.), viewport, popup, PopupAlign::End, false), point(px(8.), px(122.)));
        // Too little room below.
        assert_eq!(popup_origin(at(300., 500.), viewport, popup, PopupAlign::End, false), point(px(38.), px(296.)));
        // Above when it fits there, else below.
        assert_eq!(popup_origin(at(161., 300.), viewport, popup, PopupAlign::Center, true), point(px(30.), px(96.)));
        assert_eq!(popup_origin(at(161., 100.), viewport, popup, PopupAlign::Center, true), point(px(30.), px(122.)));
    }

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
