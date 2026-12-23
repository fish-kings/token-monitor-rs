//! Dashboard building blocks (`dashboard.css`): segmented controls with the
//! sliding pill, icon buttons, the hairline glass cards and section heads.

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SegSize {
    /// `.seg-btn`: 11px, `4px 10px`.
    Md,
    /// `.seg--sm`: 10px, `3px 8px`.
    Sm,
    /// `.seg--sm.seg--xs`: 9.5px, `2px 7px`.
    Xs,
}

type ClickHandler = Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>;

pub struct SegItem {
    id: SharedString,
    label: SharedString,
    active: bool,
    tab: bool,
    on_click: Option<ClickHandler>,
}

impl SegItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>, active: bool) -> Self {
        Self { id: id.into(), label: label.into(), active, tab: false, on_click: None }
    }

    /// `.dash-tab`: `4.5px 12px`.
    pub fn tab(mut self) -> Self {
        self.tab = true;
        self
    }

    pub fn on_click(mut self, f: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

/// `.seg` / `.dash-tabs` / `.dash-range-group`: a 2px-padded track with the
/// active button on the `.seg-indicator` pill.
pub fn seg(id: impl Into<ElementId>, items: Vec<SegItem>, size: SegSize) -> Stateful<Div> {
    let (font, py, px_) = match size {
        SegSize::Md => (11., 4., 10.),
        SegSize::Sm => (10., 3., 8.),
        SegSize::Xs => (9.5, 2., 7.),
    };
    let id: ElementId = id.into();
    let key = format!("{id:?}");
    let count = items.len();
    let active = items.iter().position(|i| i.active);
    // `syncSegIndicator`: the pill slides under the active button once the
    // buttons are measured; until then the button carries it.
    let pill = active.and_then(|i| super::motion::seg_indicator(&key, i));
    let bounds_key = key.clone();
    div()
        .on_children_prepainted(move |bounds, _, _| {
            super::motion::set_seg_bounds(&bounds_key, bounds.into_iter().skip(1).take(count).collect());
        })
        .id(id)
        .relative()
        .flex()
        .flex_none()
        .flex_wrap()
        .items_center()
        .gap(px(2.))
        .p(px(2.))
        .rounded(px(9.))
        .bg(alpha(theme::overlay_rgb(), 0.045))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.085))
        .child(match pill {
            // `.seg-indicator`, under the buttons.
            Some((left, width)) => div()
                .absolute()
                .top(px(2.))
                .bottom(px(2.))
                .left(px(2. + left))
                .w(px(width))
                .rounded(px(6.))
                .border_1()
                .border_color(alpha(theme::line_rgb(), 0.13))
                .bg(alpha(theme::overlay_rgb(), 0.11)),
            None => div().absolute().size_0(),
        })
        .children(items.into_iter().map(move |item| {
            let (py, px_) = if item.tab { (4.5, 12.) } else { (py, px_) };
            let mut button = div()
                .id(ElementId::Name(item.id.clone()))
                .test_support()
                .flex_none()
                .py(px(py))
                .px(px(px_))
                .rounded(px(6.))
                .border_1()
                .border_color(gpui_kit::transparent_black())
                .text_size(ts(font))
                .font_weight(FontWeight::MEDIUM)
                .whitespace_nowrap()
                .cursor_pointer()
                .child(item.label.clone());
            if item.active {
                button = button.text_color(theme::accent());
                if pill.is_none() {
                    // `.seg-indicator` under the active button.
                    button = button.bg(alpha(theme::overlay_rgb(), 0.11)).border_color(alpha(theme::line_rgb(), 0.13));
                }
            } else {
                button = button.opacity(0.62).hover(|s| s.opacity(0.92));
            }
            if let Some(handler) = item.on_click {
                button = button.on_click(handler);
            }
            button
        }))
}

/// What `.test_support()` wraps a button in (driver builds only).
#[cfg(feature = "driver")]
pub type IconButton = gpui_kit::base::test_support::Observed<Stateful<Div>>;
#[cfg(not(feature = "driver"))]
pub type IconButton = Stateful<Div>;

/// `.icon-button`: 26×26, radius 7.
pub fn icon_button(id: &'static str) -> IconButton {
    div()
        .id(id)
        .test_support()
        .size(px(26.))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(7.))
        .border_1()
        .border_color(gpui_kit::transparent_black())
        .bg(alpha(theme::overlay_rgb(), 0.055))
        .text_size(px(14.))
        .line_height(px(14.))
        .cursor_pointer()
        .hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.12)).border_color(alpha(theme::overlay_rgb(), 0.072)))
}

/// `.dash-glass-card`: radius 14, hairline border, `15px 18px`.
pub fn glass_card() -> Div {
    div()
        .relative()
        .min_w_0()
        .rounded(px(14.))
        .border_1()
        .border_color(card_border())
        .bg(card_bg())
        .py(px(15.))
        .px(px(18.))
}

/// `--dash-card-border`
pub fn card_border() -> Rgba {
    if theme::is_light() { alpha(theme::line_rgb(), 0.085) } else { alpha(theme::line_rgb(), 0.068) }
}

/// `--dash-card-bg`
pub fn card_bg() -> Rgba {
    if theme::is_light() { alpha(theme::overlay_rgb(), 0.0208) } else { alpha(theme::overlay_rgb(), 0.0117) }
}

/// `.dash-section-head`
pub fn section_head() -> Div {
    div().flex().items_center().justify_between().gap(px(10.)).mb(px(11.))
}

/// `.dash-section-title`
pub fn section_title(text: impl Into<SharedString>) -> Div {
    div().text_size(ts(12.)).font_weight(FontWeight::SEMIBOLD).opacity(0.92).child(text.into())
}

/// `.dash-section-label`
pub fn section_label(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(ts(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::readable_muted())
        .child(text.into().to_uppercase())
}

/// `.dash-surface-sub`
pub fn surface_sub(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(ts(11.))
        .text_color(theme::readable_muted())
        .font_features(tabular_nums())
        .whitespace_nowrap()
        .truncate()
        .child(text.into())
}

/// `.dash-bd-swatch`: an 8px rounded square.
pub fn swatch(color: impl Into<Hsla>) -> Div {
    div().size(px(8.)).flex_none().rounded(px(2.)).bg(color.into())
}

/// `.ghost-bar`: a static placeholder bar.
pub fn ghost_bar(w: f32, h: f32) -> Div {
    div().w(px(w)).h(px(h)).flex_none().rounded(px(3.)).bg(alpha(theme::line_rgb(), 0.08))
}

/// `.dash-quotas-empty`
pub fn empty_note(text: impl Into<SharedString>) -> Div {
    div()
        .py(px(18.))
        .px(px(6.))
        .text_center()
        .text_size(ts(11.5))
        .text_color(theme::readable_muted())
        .child(text.into())
}

/// `displayColor(hex)`: a near-white swatch on a light theme (or near-black
/// on dark) takes the text colour so it stays visible.
pub fn display_color(color: Rgba) -> Rgba {
    let luma = 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    if (theme::is_light() && luma > 0.92) || (!theme::is_light() && luma < 0.08) {
        return theme::text();
    }
    color
}

/// `clientColor(id)`
pub fn client_color(id: &str) -> Rgba {
    crate::ui::vendor_fill(id)
}

/// `modelColor(model)`
pub fn model_color(model: &str) -> Rgba {
    match tm_core::model_vendor::model_paint(model) {
        tm_core::catalog::BarPaint::Ink => theme::text(),
        tm_core::catalog::BarPaint::Rgb(c) => rgb(c),
    }
}

/// `.row-icon` brand mark for a client (13px) or a coloured dot.
pub fn client_mark(id: &str, size: f32, icons: bool) -> AnyElement {
    if icons && tm_core::catalog::client(id).is_some() {
        let icon = tm_core::catalog::client(id).map(|v| v.icon).unwrap_or(id);
        return svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(theme::text())
            .opacity(0.78)
            .into_any_element();
    }
    swatch(display_color(client_color(id))).into_any_element()
}

/// A model's vendor mark, or its colour swatch.
pub fn model_mark(model: &str, size: f32, icons: bool) -> AnyElement {
    let vendor = tm_core::model_vendor::model_vendor_for(model);
    if icons && let Some((icon, _)) = vendor.and_then(tm_core::model_vendor::vendor_mark) {
        return svg()
            .path(crate::assets::brand_icon(icon))
            .size(px(size))
            .flex_none()
            .text_color(theme::text())
            .opacity(0.78)
            .into_any_element();
    }
    swatch(display_color(model_color(model))).into_any_element()
}

/// Paint one line of chart text (`<text class="axis-label">`) at `origin`
/// (its top-left; `align` anchors it like SVG `text-anchor`).
pub fn paint_text(
    window: &mut Window,
    cx: &mut App,
    text: &str,
    origin: Point<Pixels>,
    size: Pixels,
    color: Rgba,
    align: TextAlign,
) {
    if text.is_empty() {
        return;
    }
    let run = TextRun {
        len: text.len(),
        font: Font { family: theme::ui_font(), ..Font::default() },
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window.text_system().shape_line(SharedString::from(text.to_string()), size, &[run], None);
    let x = match align {
        TextAlign::Left => origin.x,
        TextAlign::Center => origin.x - shaped.width / 2.,
        TextAlign::Right => origin.x - shaped.width,
    };
    let _ = shaped.paint(point(x, origin.y), size * 1.2, TextAlign::Left, None, window, cx);
}
