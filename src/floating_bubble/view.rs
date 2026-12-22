//! The pill (`#floatingBubbleTab` + `.floating-bubble-tab` CSS): a 34px-high
//! rounded glass tab showing Σ, the tray text or the limit bars. Press and
//! drag moves it (4px threshold); a click without movement expands the
//! widget; with the hover trigger, resting on it peeks the widget.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::content::{self, BubbleContent};
use super::geometry::{DragOffset, Point as BubblePoint};
use super::{BUBBLE_RADIUS, Drag, FloatingBubble};
use crate::theme;

/// The drag threshold (`Math.hypot(totalDx, totalDy) < 4`).
const DRAG_THRESHOLD: f32 = 4.0;

pub struct BubbleView {
    bubble: Entity<FloatingBubble>,
    /// The last content size reported to the controller.
    reported: Option<(f64, f64)>,
    glass: Option<bool>,
    /// Where the press started, in this window's coordinates.
    down_at: Option<gpui_kit::Point<Pixels>>,
    _observe: Subscription,
}

impl BubbleView {
    pub fn new(bubble: Entity<FloatingBubble>, cx: &mut Context<Self>) -> Self {
        let observe = cx.observe(&bubble, |_, _, cx| cx.notify());
        BubbleView { bubble, reported: None, glass: None, down_at: None, _observe: observe }
    }

    fn report_size(&mut self, width: f64, cx: &mut Context<Self>) {
        let size = (width, content::HEIGHT);
        if self.reported == Some(size) {
            return;
        }
        self.reported = Some(size);
        let bubble = self.bubble.clone();
        cx.defer(move |cx| bubble.update(cx, |b, cx| b.set_content_size(size.0, size.1, cx)));
    }

    /// `floatingBubblePointerOffset`: the grab point as a ratio of the pill.
    fn offset(position: gpui_kit::Point<Pixels>, window: &Window) -> DragOffset {
        let size = window.viewport_size();
        let (w, h) = (f64::from(f32::from(size.width)), f64::from(f32::from(size.height)));
        let x = f64::from(f32::from(position.x)).clamp(0.0, w);
        let y = f64::from(f32::from(position.y)).clamp(0.0, h);
        DragOffset { ratio_x: if w > 0.0 { x / w } else { 0.5 }, ratio_y: if h > 0.0 { y / h } else { 0.5 } }
    }
}

impl Render for BubbleView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let monitor_glass = self.bubble.read(cx).native_glass(cx);
        if self.glass != Some(monitor_glass) {
            self.glass = Some(monitor_glass);
            window.set_background_appearance(if monitor_glass {
                WindowBackgroundAppearance::Blurred
            } else {
                WindowBackgroundAppearance::Transparent
            });
        }
        let content = self.bubble.read(cx).content.clone();
        let dragging = self.bubble.read(cx).drag.is_some_and(|d| d.moved);
        let font = Font { family: theme::ui_font(), weight: FontWeight::BOLD, ..Font::default() };
        let width = match &content {
            BubbleContent::Text(text) => {
                let run = TextRun {
                    len: text.len(),
                    font: font.clone(),
                    color: theme::number().into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window.text_system().shape_line(text.clone().into(), px(13.), &[run], None);
                content::text_width(f64::from(f32::from(shaped.width)))
            }
            other => other.fixed_width().unwrap_or(content::MIN_WIDTH),
        };
        self.report_size(width, cx);

        let glass = theme::glass();
        let fill = if monitor_glass { glass } else { Rgba { a: glass.a.max(0.9), ..glass } };
        let inner: AnyElement = match content {
            BubbleContent::Icon => div().px(px(2.)).child("Σ").into_any_element(),
            BubbleContent::Text(text) => {
                div().px(px(2.)).whitespace_nowrap().overflow_hidden().child(text).into_any_element()
            }
            BubbleContent::Image { png, width } => {
                img(std::sync::Arc::new(Image::from_bytes(ImageFormat::Png, (*png).clone())))
                    .h(px(content::IMAGE_HEIGHT as f32))
                    .w(px(width as f32))
                    .into_any_element()
            }
        };
        let bubble = self.bubble.clone();
        div()
            .id("floating-bubble-tab")
            .test_support()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .rounded(px(BUBBLE_RADIUS as f32))
            .bg(fill)
            .text_color(theme::number())
            .hover(|s| s.text_color(theme::text()))
            .font(font)
            .text_size(px(13.))
            .line_height(px(13.))
            .cursor(if dragging { CursorStyle::ClosedHand } else { CursorStyle::OpenHand })
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                let hovered = *hovered;
                this.bubble.update(cx, |b, cx| b.set_hovered(hovered, cx));
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.down_at = Some(e.position);
                    let offset = Self::offset(e.position, window);
                    let start = super::native::cursor();
                    this.bubble.update(cx, |b, _| {
                        b.hover_reveal_cancel();
                        b.drag = Some(Drag { start, offset, moved: false });
                    });
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some(down) = this.down_at else { return };
                if e.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let bubble = this.bubble.clone();
                let local = e.position - down;
                let cursor = super::native::cursor();
                bubble.update(cx, |b, cx| {
                    let Some(mut drag) = b.drag else { return };
                    let travelled = f32::hypot(f32::from(local.x), f32::from(local.y))
                        .max(((cursor.x - drag.start.x).hypot(cursor.y - drag.start.y)) as f32);
                    if !drag.moved && travelled < DRAG_THRESHOLD {
                        return;
                    }
                    drag.moved = true;
                    b.drag = Some(drag);
                    b.drag_to(BubblePoint { x: cursor.x, y: cursor.y }, drag.offset, cx);
                });
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, _: &MouseUpEvent, _, cx| {
                    this.down_at = None;
                    bubble.update(cx, |b, cx| match b.drag.take() {
                        Some(Drag { moved: false, .. }) => b.request_expand(true, cx),
                        Some(_) => b.drag_finished(cx),
                        None => {}
                    });
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.down_at = None;
                    this.bubble.update(cx, |b, cx| {
                        if b.drag.take().is_some_and(|d| d.moved) {
                            b.drag_finished(cx);
                        }
                    });
                }),
            )
            .child(inner)
    }
}
