//! The Neural Flow tooltip (`showTopologyTooltip` in `dashboard.js`, the
//! `.tt-flow` styles in `dashboard.css`): its content and the popover, placed
//! by its card.

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{compact, ui};
use crate::i18n::t;
use crate::theme::{self, alpha, ts};
use crate::ui::tabular_nums;

/// `usageRowIcon(row)`
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SourceIcon {
    Device(&'static str),
    Swatch(Rgba),
}

/// A `.tt-flow-source` line; `share` is of the node's own tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    pub icon: SourceIcon,
    pub name: String,
    pub tokens: u64,
    pub share: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct FlowTip {
    pub head: String,
    /// `.tt-flow-meta`, joined with ` · `.
    pub meta: Vec<String>,
    /// `(compact tokens, cost)`, or `None` for unavailable accounting.
    pub amounts: Option<(String, String)>,
    pub sources: Vec<Source>,
    /// `.tt-flow-session`: the model with its effort, and the group badge.
    pub session: Vec<String>,
    /// `(displayPercent, tone)`
    pub context: Option<(u32, &'static str)>,
    /// The card in window coordinates.
    pub anchor: Bounds<Pixels>,
}

/// `shareText(share)`
fn share_text(share: f64) -> String {
    format!("{:.1}%", share * 100.)
}

/// `positionTooltip(card)`: centred 11px above the card, below it when that
/// is within 8px of the window's top; always 8px inside the window. The 8px
/// margin is the wrapper's padding.
pub fn render(tip: FlowTip, key: &str, window: &Window) -> AnyElement {
    let width = (f32::from(window.viewport_size().width) - 48.).min(236.);
    let muted = theme::readable_muted();
    let clamped = |text: String| div().w_full().line_clamp(2).text_ellipsis().child(text);
    let session = (!tip.session.is_empty()).then(|| {
        div()
            .flex()
            .flex_wrap()
            .items_baseline()
            .justify_between()
            .gap_x(px(12.))
            .gap_y(px(4.))
            .text_size(ts(11.))
            .children(
                tip.session
                    .into_iter()
                    .enumerate()
                    .map(|(i, label)| div().min_w_0().when(i > 0, |el| el.text_color(muted)).child(label)),
            )
    });
    let context = tip.context.map(|(percent, tone)| {
        let tone = match tone {
            "low" => Some(theme::orange()),
            "caution" => Some(theme::yellow()),
            _ => None,
        };
        div()
            .when(session.is_some(), |el| el.mt(px(7.)))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(ts(11.))
            .whitespace_nowrap()
            .text_color(tone.unwrap_or(theme::muted()))
            .child(div().flex_none().text_color(muted).child(t("dashboard.sessions.context")))
            .child(
                div().flex_1().h(px(3.)).rounded(px(2.)).overflow_hidden().bg(alpha(theme::overlay_rgb(), 0.18)).child(
                    div()
                        .h_full()
                        .w(relative((percent as f32 / 100.).clamp(0., 1.)))
                        .bg(tone.unwrap_or(alpha(theme::overlay_rgb(), 0.5))),
                ),
            )
            .child(div().flex_none().min_w(px(20.)).text_right().child(format!("{percent}%")))
    });
    let sources = tip.sources.into_iter().map(|row| {
        div()
            .flex()
            .items_center()
            .gap(px(7.))
            .min_h(px(21.))
            .child(match row.icon {
                SourceIcon::Device(icon) => svg()
                    .path(icon)
                    .size(px(13.))
                    .flex_none()
                    .text_color(theme::text())
                    .opacity(0.82)
                    .into_any_element(),
                SourceIcon::Swatch(color) => {
                    div().size(px(8.)).flex_none().rounded(px(2.)).bg(ui::display_color(color)).into_any_element()
                }
            })
            .child(div().flex_1().min_w_0().truncate().opacity(0.85).child(row.name))
            .child(div().flex_none().child(compact(row.tokens as f64)))
            .child(
                div()
                    .w(px(43.))
                    .flex_none()
                    .text_right()
                    .text_size(ts(11.))
                    .font_weight(FontWeight(450.))
                    .text_color(muted)
                    .child(share_text(row.share)),
            )
            .into_any_element()
    });
    let details: Vec<AnyElement> = session
        .map(IntoElement::into_any_element)
        .into_iter()
        .chain(context.map(IntoElement::into_any_element))
        .chain(sources)
        .collect();
    let amounts = div()
        .mt(px(8.))
        .flex()
        .flex_wrap()
        .items_baseline()
        .justify_between()
        .gap_x(px(10.))
        .gap_y(px(3.))
        .text_size(ts(12.))
        .font_weight(FontWeight(550.));
    let amounts = match tip.amounts {
        Some((tokens, cost)) => amounts
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(4.))
                    .child(div().text_size(ts(16.)).font_weight(FontWeight(610.)).child(tokens))
                    .child(
                        div()
                            .text_size(ts(11.))
                            .font_weight(FontWeight(450.))
                            .text_color(muted)
                            .child(t("dashboard.heatmap.tokens")),
                    ),
            )
            .child(div().child(cost)),
        None => amounts.child("—"),
    };
    let surface =
        super::panel::popup().rounded(px(11.)).bg(alpha(theme::glass_rgb(), 0.97)).py(px(11.)).px(px(13.)).child(
            div()
                .w(px(width))
                .flex()
                .flex_col()
                .text_size(ts(11.5))
                .line_height(relative(1.3))
                .font_features(tabular_nums())
                .child(
                    clamped(tip.head)
                        .mb(px(4.))
                        .text_size(ts(13.))
                        .line_height(relative(1.4))
                        .font_weight(FontWeight::SEMIBOLD),
                )
                .when(!tip.meta.is_empty(), |el| {
                    el.child(
                        clamped(tip.meta.join(" · "))
                            .text_size(ts(11.))
                            .font_weight(FontWeight(450.))
                            .text_color(muted),
                    )
                })
                .child(amounts)
                .when(!details.is_empty(), |el| {
                    el.child(
                        div()
                            .mt(px(8.))
                            .pt(px(7.))
                            .border_t_1()
                            .border_color(theme::row_divider())
                            .flex()
                            .flex_col()
                            .children(details),
                    )
                }),
        );
    let padded = div().p(px(8.)).child(surface);
    // `transition: opacity 130ms` from `@starting-style`.
    let shown = if theme::reduce_motion() {
        padded.into_any_element()
    } else {
        padded
            .with_animation(
                SharedString::from(format!("dash-flow-tip-{key}")),
                Animation::new(Duration::from_millis(130)).with_easing(ease_out_quint()),
                |el, p| el.opacity(p),
            )
            .into_any_element()
    };
    deferred(
        anchored()
            .anchor(Anchor::BottomCenter)
            .attach(tip.anchor, Anchor::TopCenter)
            .offset(point(px(0.), px(-3.)))
            .child(shown),
    )
    .with_priority(4)
    .into_any_element()
}
