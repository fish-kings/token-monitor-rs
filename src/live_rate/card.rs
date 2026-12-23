//! `renderer/liveRateCard.js` `render()`: the live-rate card shared by the
//! main window's footer popover and the edge dock's live-rate card
//! (`.live-rate-card` in `styles.css` / `edgeDock/dock.css`).
//!
//! Header (title + Live / Idle / Waiting status), overview (the figure that
//! toggles tok/s ↔ TPM, the other unit, the five-minute chart) and the
//! per-device / per-model rows.

use std::rc::Rc;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::Details;
use super::tracker::{self, HistoryPoint, TooltipEntry};
use crate::i18n::t;
use crate::theme::{self, alpha};

type Toggle = Rc<dyn Fn(&mut Window, &mut App)>;

/// The card contents, `s` = page scale (the dock scales its surfaces).
pub fn render(
    id: &'static str,
    details: &Details,
    history: &[HistoryPoint],
    now: i64,
    s: f32,
    on_toggle: impl Fn(&mut Window, &mut App) + 'static,
) -> Div {
    let toggle: Toggle = Rc::new(on_toggle);
    let burn = details.burn;
    let live = details.live;
    let status_key = if !details.has_sample {
        "edgeDock.rate.noSample"
    } else if live {
        "edgeDock.rate.live"
    } else {
        "edgeDock.rate.idle"
    };
    // `.live-rate-card-header`
    let header = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(3. * s))
        .min_w_0()
        .child(div().text_color(theme::muted()).child(t("edgeDock.stat.liveRate")))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(5. * s))
                .min_w_0()
                .max_w(relative(0.55))
                .text_size(px(10. * s))
                .text_color(theme::muted())
                .child(
                    div()
                        .size(px(5. * s))
                        .flex_none()
                        .rounded_full()
                        .map(|el| if live { el.bg(theme::success()) } else { el.bg(theme::muted()).opacity(0.5) }),
                )
                .child(div().truncate().child(t(status_key))),
        );

    // `.live-rate-figure` (a button: click switches the unit)
    let figure_toggle = toggle.clone();
    let figure = div()
        .id(SharedString::from(format!("{id}-figure")))
        .test_support()
        .relative()
        .flex()
        .items_baseline()
        .gap(px(6. * s))
        .mx(px(-6. * s))
        .my(px(-2. * s))
        .px(px(6. * s))
        .py(px(2. * s))
        .rounded(px(8. * s))
        .cursor_pointer()
        .hover(|el| el.bg(alpha(theme::overlay_rgb(), 0.07)))
        .group(SharedString::from(format!("{id}-figure")))
        .on_click(move |_, window, cx| figure_toggle(window, cx))
        .child(
            div()
                .font_family(theme::display_font())
                .text_size(px(if burn { 24. } else { 30. } * s))
                .font_weight(FontWeight::MEDIUM)
                .line_height(relative(1.05))
                .child(details.value.clone()),
        )
        .child(
            div()
                .text_color(theme::muted())
                .text_size(px(if burn { 11. } else { 13. } * s))
                .font_weight(FontWeight::SEMIBOLD)
                .line_height(relative(1.2))
                .child(details.unit.clone()),
        )
        .child(
            // `.live-rate-swap`: shown on hover.
            div()
                .absolute()
                .right(px(-12. * s))
                .top_0()
                .text_size(px(12. * s))
                .text_color(theme::muted())
                .invisible()
                .group_hover(SharedString::from(format!("{id}-figure")), |el| el.visible())
                .child("⇄"),
        );
    let headline = div()
        .flex()
        .flex_col()
        .gap(px(6. * s))
        .mt(px(-2. * s))
        .mb(px(2. * s))
        .when(!live, |el| el.text_color(theme::muted()))
        .child(figure)
        .when(!details.secondary.is_empty(), |el| {
            el.child(div().text_color(theme::muted()).line_height(relative(1.2)).child(details.secondary.clone()))
        });

    // `.live-rate-chart`
    let (points, _) = tracker::live_token_rate_chart(history, now, burn);
    let color = chart_color();
    let line = theme::line();
    let idle_dot = !live;
    let chart = div().min_w_0().h(px(52. * s)).when(!live, |el| el.opacity(0.7)).child(
        canvas(
            |_, _, _| {},
            move |bounds, _, window, _| {
                let w = f32::from(bounds.size.width);
                let h = f32::from(bounds.size.height);
                // `viewBox="-3 0 150 64"`, preserveAspectRatio meet: uniform
                // scale, centered.
                let k = (w / 150.).min(h / 64.);
                let ox = (w - 150. * k) / 2.;
                let oy = (h - 64. * k) / 2.;
                let at = |x: f64, y: f64| {
                    point(bounds.origin.x + px(ox + (x as f32 + 3.) * k), bounds.origin.y + px(oy + y as f32 * k))
                };
                let mut base = PathBuilder::stroke(px(1.));
                base.move_to(at(0., 59.));
                base.line_to(at(144., 59.));
                if let Ok(p) = base.build() {
                    window.paint_path(p, line);
                }
                if points.len() > 1 {
                    let mut path = PathBuilder::stroke(px(1.5));
                    for (i, p) in points.iter().enumerate() {
                        if i == 0 {
                            path.move_to(at(p.x, p.y));
                        } else {
                            path.line_to(at(p.x, p.y));
                        }
                    }
                    if let Ok(p) = path.build() {
                        window.paint_path(p, color);
                    }
                }
                if let Some(last) = points.last() {
                    let r = 2.3 * k;
                    let c = at(last.x, last.y);
                    let dot = color.opacity(if idle_dot { 0.55 } else { 1. });
                    window.paint_quad(
                        fill(Bounds::new(point(c.x - px(r), c.y - px(r)), size(px(2. * r), px(2. * r))), dot)
                            .corner_radii(px(r)),
                    );
                }
            },
        )
        .size_full(),
    );
    // `.live-rate-overview`: grid `minmax(0, 1fr) 42%`, gap 12px.
    let overview = div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(12. * s))
        .my(px(2. * s))
        .child(headline.flex_1().min_w_0())
        .child(chart.w(relative(0.42)).flex_none());

    let mut card = div()
        .flex()
        .flex_col()
        .gap(px(10. * s))
        .font_family(theme::ui_font())
        .text_size(px(11. * s))
        .line_height(relative(1.4))
        .text_color(theme::text())
        .child(header)
        .child(overview);
    if !details.entries.is_empty() {
        // `.live-rate-models`
        card = card.child(div().flex().flex_col().gap(px(8. * s)).min_h_0().children(details.entries.iter().map(
            |entry| {
                match entry {
                    TooltipEntry::Device { full, separated } => div()
                        .text_color(theme::muted())
                        .text_size(px(10. * s))
                        .when(*separated, |el| {
                            el.mt(px(2. * s)).pt(px(8. * s)).border_t_1().border_color(theme::row_divider())
                        })
                        .child(full.clone()),
                    TooltipEntry::Model(model, reading) => div()
                        .flex()
                        .items_center()
                        .gap(px(7. * s))
                        .child(model_icon(model, 12. * s))
                        .child(div().flex_1().min_w_0().truncate().child(model.clone()))
                        .child(div().flex_none().text_color(theme::muted()).whitespace_nowrap().child(reading.clone())),
                }
            },
        )));
    }
    card
}

/// `color-mix(in srgb, var(--text) 65%, var(--accent))`
pub fn chart_color() -> Rgba {
    let (a, b) = (theme::text(), theme::accent());
    Rgba { r: a.r * 0.65 + b.r * 0.35, g: a.g * 0.65 + b.g * 0.35, b: a.b * 0.65 + b.b * 0.35, a: 1. }
}

/// `row-icon row-icon-{modelVendorFor(model) || 'token-monitor'}`
pub fn model_icon(model: &str, size: f32) -> AnyElement {
    let vendor = tm_core::model_vendor::model_vendor_for(model);
    let (icon, color) = match vendor.and_then(|v| tm_core::model_vendor::vendor_mark(v).map(|(i, _)| (i, v))) {
        Some((icon, v)) => (icon, crate::ui::vendor_fill(v)),
        None => ("token-monitor", theme::text()),
    };
    svg().path(crate::assets::brand_icon(icon)).size(px(size)).flex_none().text_color(color).into_any_element()
}
