//! Small building blocks shared by the views.

use std::sync::Arc;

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
