//! Shared subscription widgets — port of upstream
//! `src/electron/renderer/subscriptionUi.js` + `subscriptionAppearance.js`
//! (brand tile, plan tag, cycle ring, share bar, runway, spend bars, fold)
//! with their `styles.css` measurements (`.subs-*`).

use std::sync::Arc;

use gpui_kit::prelude::*;
use gpui_kit::*;

#[cfg(feature = "driver")]
type Tappable = gpui_kit::base::test_support::Observed<Stateful<Div>>;
#[cfg(not(feature = "driver"))]
type Tappable = Stateful<Div>;
use tm_core::subscription::Subscription;

use crate::theme::{self, alpha, ts};

/// `.subs-tile` sizes (`--subs-tile-size`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TileSize {
    Xs,
    Sm,
    Md,
    Lg,
    Px(u32),
}

impl TileSize {
    pub fn px(self) -> f32 {
        match self {
            TileSize::Xs => 14.,
            TileSize::Sm => 20.,
            TileSize::Md => 28.,
            TileSize::Lg => 36.,
            TileSize::Px(n) => n as f32,
        }
    }
}

/// `color-mix(in srgb, a p%, b)` over opaque-ish colours.
pub fn mix(a: Rgba, p: f32, b: Rgba) -> Rgba {
    Rgba {
        r: a.r * p + b.r * (1. - p),
        g: a.g * p + b.g * (1. - p),
        b: a.b * p + b.b * (1. - p),
        a: a.a * p + b.a * (1. - p),
    }
}

type IconKey = (u64, Option<u32>);

thread_local! {
    static ICONS: std::cell::RefCell<std::collections::HashMap<IconKey, Arc<Image>>> = Default::default();
    static RAINBOW: std::cell::OnceCell<Arc<Image>> = const { std::cell::OnceCell::new() };
}

/// `box-shadow: inset 0 0 0 {width}px {color}`
pub fn inset_ring(color: Rgba, width: f32) -> BoxShadow {
    BoxShadow {
        color: color.into(),
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: true,
    }
}

/// The custom icon's PNG as an image (decoded once per data URL). `ink`
/// (`customIconMonochrome`) fills its shape with that colour, as upstream's
/// alpha mask does.
fn custom_icon_image(data_url: &str, ink: Option<u32>) -> Option<Arc<Image>> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    data_url.hash(&mut h);
    let key = (h.finish(), ink);
    if let Some(found) = ICONS.with(|c| c.borrow().get(&key).cloned()) {
        return Some(found);
    }
    let mut bytes =
        tm_core::subscription::decode_base64(data_url.strip_prefix(tm_core::subscription::PNG_DATA_PREFIX)?)?;
    if let Some(ink) = ink {
        bytes = inked_png(&bytes, ink)?;
    }
    let image = Arc::new(Image::from_bytes(ImageFormat::Png, bytes));
    ICONS.with(|c| c.borrow_mut().insert(key, image.clone()));
    Some(image)
}

/// The PNG with every pixel in `ink` (`0xRRGGBB`), as see-through as it was.
fn inked_png(bytes: &[u8], ink: u32) -> Option<Vec<u8>> {
    let mut icon = image::load_from_memory_with_format(bytes, image::ImageFormat::Png).ok()?.to_rgba8();
    let [_, r, g, b] = ink.to_be_bytes();
    for pixel in icon.pixels_mut() {
        pixel.0 = [r, g, b, pixel.0[3]];
    }
    png(icon)
}

fn png(image: image::RgbaImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(image)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .ok()?;
    Some(out)
}

/// `conic-gradient(#f43f5e, #f59e0b, #10b981, #06b6d4, #8b5cf6, #f43f5e)`:
/// the free colour's swatch. GPUI only has linear gradients.
pub fn rainbow() -> Arc<Image> {
    const STOPS: [u32; 6] = [0xf43f5e, 0xf59e0b, 0x10b981, 0x06b6d4, 0x8b5cf6, 0xf43f5e];
    const SIDE: u32 = 72;
    let draw = || {
        let icon = image::RgbaImage::from_fn(SIDE, SIDE, |x, y| {
            let at = |v: u32| v as f32 + 0.5 - SIDE as f32 / 2.;
            // Clockwise from the top.
            let turn = (at(x).atan2(-at(y)) / std::f32::consts::TAU).rem_euclid(1.) * 5.;
            let i = (turn as usize).min(4);
            let ([_, r0, g0, b0], [_, r1, g1, b1]) = (STOPS[i].to_be_bytes(), STOPS[i + 1].to_be_bytes());
            let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * (turn - i as f32)).round() as u8;
            image::Rgba([mix(r0, r1), mix(g0, g1), mix(b0, b1), 255])
        });
        Arc::new(Image::from_bytes(ImageFormat::Png, png(icon).unwrap_or_default()))
    };
    RAINBOW.with(|c| c.get_or_init(draw).clone())
}

fn rgb_hex(color: Rgba) -> u32 {
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    byte(color.r) << 16 | byte(color.g) << 8 | byte(color.b)
}

fn tile_base(brand: Rgba, side: f32) -> Div {
    div()
        .flex_none()
        .size(px(side))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(side * 0.28))
        .bg(mix(brand, 0.24, alpha(theme::sunken_rgb(), 0.42)))
        .border_1()
        .border_color(Rgba { a: brand.a * 0.30, ..brand })
        .text_color(theme::text())
}

fn tile_initial(base: Div, side: f32, initial: String) -> AnyElement {
    base.text_size(px((side * 0.46).max(7.)))
        .font_weight(FontWeight::SEMIBOLD)
        .line_height(px(side))
        .child(initial)
        .into_any_element()
}

/// `.subs-tile.is-ink`: a tile with no brand of its own.
pub fn ink_tile(initial: &str, size: TileSize) -> AnyElement {
    tile_initial(tile_base(alpha(theme::overlay_rgb(), 0.62), size.px()), size.px(), initial.to_string())
}

/// `brandTile`: a service's glyph (tool icons on) or initial on a quiet
/// tint of its colour; a custom service's uploaded icon when it has one.
pub fn brand_tile(s: &Subscription, size: TileSize, icons: bool) -> AnyElement {
    let side = size.px();
    let base = tile_base(super::text::service_color(s), side);
    let ink = s.custom_icon_monochrome.then(|| rgb_hex(theme::text()));
    if s.is_custom()
        && !s.custom_icon.is_empty()
        && let Some(image) = custom_icon_image(&s.custom_icon, ink)
    {
        return base.child(img(image).size(px(side * 0.76))).into_any_element();
    }
    let icon = crate::views::limits::provider_icon(&s.provider);
    if icons && !s.is_custom() && icon != "token-monitor" {
        return base
            .child(svg().path(crate::assets::brand_icon(icon)).size(px(side * 0.56)).text_color(theme::text()))
            .into_any_element();
    }
    let label = super::text::service_label(s);
    let initial: String = label.chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
    tile_initial(base, side, initial)
}

/// `.subs-tag`: a plan / kind chip.
pub fn plan_tag(text: impl Into<SharedString>, topup: bool) -> Div {
    let color = if topup { theme::blue() } else { theme::readable_muted() };
    let border = if topup { alpha(theme::blue_rgb(), 0.3) } else { alpha(theme::line_rgb(), 0.16) };
    div()
        .flex_none()
        .max_w_full()
        .px(px(5.))
        .py(px(1.))
        .rounded(px(4.))
        .border_1()
        .border_color(border)
        .text_color(color)
        .text_size(ts(9.))
        .font_weight(FontWeight::MEDIUM)
        .line_height(relative(1.4))
        .whitespace_nowrap()
        .overflow_hidden()
        .text_ellipsis()
        .child(text.into())
}

/// The ring's state (`cycleRing` options).
#[derive(Clone, Default)]
pub struct Ring {
    pub fraction: f32,
    pub label: String,
    pub urgent: bool,
    pub quiet: bool,
    pub scheduled: bool,
    pub ended: bool,
    pub color: Option<Rgba>,
}

fn arc_path(center: Point<Pixels>, radius: f32, from: f32, to: f32, width: f32) -> Option<Path> {
    let steps = (((to - from).abs() / (std::f32::consts::PI * 2.)) * 48.).ceil().max(2.) as usize;
    let mut b = PathBuilder::stroke(px(width));
    for i in 0..=steps {
        let a = from + (to - from) * i as f32 / steps as f32;
        let p = point(center.x + px(radius * a.cos()), center.y + px(radius * a.sin()));
        if i == 0 { b.move_to(p) } else { b.line_to(p) }
    }
    b.build().ok()
}

/// `cycleRing`: the cycle as a ring with the days left inside.
pub fn cycle_ring(ring: Ring, size: f32) -> AnyElement {
    let label_color = if ring.urgent {
        theme::yellow()
    } else if ring.scheduled {
        theme::readable_muted()
    } else if ring.quiet {
        theme::muted()
    } else {
        theme::text()
    };
    let track = alpha(
        theme::line_rgb(),
        if ring.scheduled {
            0.32
        } else if ring.ended {
            0.22
        } else if ring.quiet {
            0.18
        } else {
            0.1
        },
    );
    let arc = if ring.urgent { theme::yellow() } else { ring.color.unwrap_or(theme::text()) };
    let fraction = ring.fraction.clamp(0., 1.);
    let scheduled = ring.scheduled;
    let len = ring.label.chars().count();
    let font = if len >= 4 {
        6.
    } else if len == 3 {
        7.
    } else {
        9.
    };
    div()
        .relative()
        .flex_none()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .child(
            canvas(
                |_, _, _| {},
                move |bounds, _, window, _| {
                    let r = f32::from(bounds.size.width) / 2. - 2.25;
                    let c = bounds.center();
                    let tau = std::f32::consts::PI * 2.;
                    let start = -std::f32::consts::FRAC_PI_2;
                    if scheduled {
                        // `stroke-dasharray: 2.2 2.4`
                        let step = 4.6 / r;
                        let mut a = 0.;
                        while a < tau {
                            if let Some(p) = arc_path(c, r, start + a, start + (a + 2.2 / r).min(tau), 2.25) {
                                window.paint_path(p, track);
                            }
                            a += step;
                        }
                    } else if let Some(p) = arc_path(c, r, 0., tau, 2.25) {
                        window.paint_path(p, track);
                    }
                    if fraction > 0.
                        && let Some(p) = arc_path(c, r, start, start + tau * fraction, 2.25)
                    {
                        window.paint_path(p, arc);
                    }
                },
            )
            .absolute()
            .inset_0(),
        )
        .map(|el| {
            if ring.ended {
                el.child(div().size(px(6.)).rounded(px(1.5)).bg(theme::readable_muted()))
            } else {
                el.child(
                    div()
                        .relative()
                        .text_size(px(font * theme::text_scale()))
                        .font_weight(FontWeight::SEMIBOLD)
                        .line_height(px(font))
                        .text_color(label_color)
                        .child(ring.label),
                )
            }
        })
        .into_any_element()
}

/// `.subs-share`: a 6px pill split by weight.
pub fn share_bar(segments: Vec<(f64, Rgba)>, height: f32) -> AnyElement {
    let total: f64 = segments.iter().map(|s| s.0).sum();
    div()
        .flex()
        .w_full()
        .h(px(height))
        .gap(px(2.))
        .overflow_hidden()
        .rounded_full()
        .bg(alpha(theme::overlay_rgb(), 0.05))
        .children(segments.into_iter().filter(|s| s.0 > 0.).map(|(w, c)| {
            div()
                .min_w(px(3.))
                .flex_basis(relative((w / total.max(1e-9)) as f32))
                .flex_shrink(1.)
                .h_full()
                .rounded(px(2.))
                .bg(c)
        }))
        .into_any_element()
}

/// One runway pin.
pub struct RunwayItem {
    pub days: i64,
    pub urgent: bool,
    pub tiles: Vec<AnyElement>,
}

/// `runway`: the next `horizon` days as a line, today at the left, a pin
/// per charge day, and the mid / end ticks below.
pub fn runway(items: Vec<RunwayItem>, horizon: i64, today_label: String, ticks: [(i64, String); 2]) -> AnyElement {
    let frac = |days: i64| (days as f32 / horizon.max(1) as f32).clamp(0., 1.);
    let pins = items.into_iter().map(move |item| {
        let f = frac(item.days);
        div().absolute().bottom(px(4.)).left(relative(f)).child(
            div().ml(px(-9.)).w(px(18.)).flex().flex_col().items_center().gap(px(3.)).children(item.tiles).child(
                div().w(px(1.)).h(px(5.)).bg(if item.urgent { theme::yellow() } else { alpha(theme::line_rgb(), 0.3) }),
            ),
        )
    });
    let tick = |left: f32, text: String, kind: u8| {
        div().absolute().top_0().left(relative(left)).whitespace_nowrap().child(match kind {
            0 => div().ml(px(-12.)).child(text),
            1 => div().flex().justify_center().w(px(0.)).child(div().flex_none().child(text)),
            _ => div().flex().justify_end().w(px(0.)).child(div().flex_none().mr(px(-12.)).child(text)),
        })
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .px(px(14.))
        .child(
            div()
                .relative()
                .h(px(30.))
                .child(div().absolute().left_0().right_0().bottom(px(4.)).h(px(1.)).bg(alpha(theme::line_rgb(), 0.18)))
                .child(div().absolute().left(px(-3.5)).bottom(px(1.)).size(px(7.)).rounded_full().bg(theme::text()))
                .children(pins),
        )
        .child(
            div()
                .relative()
                .h(px(11.))
                .text_size(ts(9.))
                .text_color(theme::muted())
                .child(tick(0., today_label, 0))
                .child(tick(frac(ticks[0].0), ticks[0].1.clone(), 1))
                .child(tick(frac(ticks[1].0), ticks[1].1.clone(), 2)),
        )
        .into_any_element()
}

/// One `spendBars` column.
pub struct SpendColumn {
    pub value: f64,
    pub value_text: String,
    pub label: String,
    pub current: bool,
    pub segments: Vec<(f64, Rgba)>,
}

/// `spendBars`: thin columns stacked by service.
pub fn spend_bars(columns: Vec<SpendColumn>, track_height: f32) -> AnyElement {
    let max = columns.iter().map(|c| c.value).fold(0., f64::max);
    div()
        .flex()
        .items_end()
        .gap(px(4.))
        .w_full()
        .children(columns.into_iter().map(move |c| {
            let h = if max > 0. { (c.value / max) as f32 * track_height } else { 0. };
            let total: f64 = c.segments.iter().map(|s| s.0).sum();
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(3.))
                .child(
                    div()
                        .h(px(10.))
                        .text_size(ts(7.))
                        .text_color(theme::muted())
                        .whitespace_nowrap()
                        .when(c.current, |el| el.child(c.value_text.clone())),
                )
                .child(
                    div().w_full().h(px(track_height)).flex().flex_col().justify_end().items_center().child(
                        div()
                            .w(relative(0.62))
                            .max_w(px(14.))
                            .h(px(h.max(if c.value > 0. { 1. } else { 0. })))
                            .rounded_t(px(2.))
                            .overflow_hidden()
                            .flex()
                            .flex_col_reverse()
                            .children(c.segments.iter().filter(|s| s.0 > 0.).map(|(w, color)| {
                                div().w_full().h(px(((*w / total.max(1e-9)) as f32 * h).max(1.))).bg(*color)
                            })),
                    ),
                )
                .child(
                    div()
                        .text_size(ts(8.))
                        .text_color(if c.current { theme::text() } else { theme::muted() })
                        .child(c.label),
                )
        }))
        .into_any_element()
}

/// `tileStack`: up to `max` overlapping tiles plus `+N`.
pub fn tile_stack(tiles: Vec<AnyElement>, max: usize) -> AnyElement {
    let extra = tiles.len().saturating_sub(max);
    div()
        .flex()
        .items_center()
        .children(tiles.into_iter().take(max).enumerate().map(|(i, t)| div().when(i > 0, |el| el.ml(px(-4.))).child(t)))
        .when(extra > 0, |el| {
            el.child(div().ml(px(4.)).text_size(ts(9.)).text_color(theme::muted()).child(format!("+{extra}")))
        })
        .into_any_element()
}

/// `.subs-card`
pub fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .min_w_0()
        .rounded(px(12.))
        .bg(alpha(theme::overlay_rgb(), 0.035))
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.08))
}

/// `.subs-head`: a section title with meta and an optional action.
pub fn section_head(title: impl Into<SharedString>, meta: String, action: Option<AnyElement>) -> Div {
    div()
        .flex()
        .min_w_0()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .pt(px(8.))
        .child(
            div()
                .flex_none()
                .text_size(ts(10.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(title.into()),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .when(!meta.is_empty(), |el| {
                    el.child(div().min_w_0().truncate().text_size(ts(9.)).text_color(theme::muted()).child(meta))
                })
                .children(action),
        )
}

/// `.subscription-group-add`: the small round `+`.
pub fn add_button(id: impl Into<SharedString>, focus: &FocusHandle) -> Tappable {
    let id = id.into();
    div()
        .id(id.clone())
        .test_support()
        .role(Role::Button)
        .aria_label(crate::i18n::t("settings.subscriptions.add"))
        .group(id.clone())
        .relative()
        .track_focus(focus)
        .child(crate::ui::focus_ring(focus, 6., 2., 1.))
        .flex_none()
        .size(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .border_1()
        .border_color(theme::line())
        .hover(|s| s.border_color(theme::line_strong()))
        .cursor_pointer()
        .child(
            svg()
                .path(crate::assets::ui_icon("actions", "plus"))
                .size(px(11.))
                .text_color(theme::muted())
                .group_hover(id, |s| s.text_color(theme::text())),
        )
}

/// `monthTitle(locale, year, month)`: `December 2026`.
pub fn month_title(year: i32, month: u32) -> String {
    const EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let lang = crate::i18n::resolved_language();
    if lang.starts_with("zh") || lang.starts_with("ja") {
        format!("{year}年{month}月")
    } else if lang.starts_with("ko") {
        format!("{year}년 {month}월")
    } else {
        format!("{} {year}", EN[(month.clamp(1, 12) - 1) as usize])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn a_monochrome_icon_keeps_its_shape_in_the_ink() {
        let icon = image::RgbaImage::from_fn(2, 1, |x, _| image::Rgba([200, 10, 30, if x == 0 { 255 } else { 90 }]));
        let inked = inked_png(&png(icon).unwrap(), 0x112233).unwrap();
        let inked = image::load_from_memory(&inked).unwrap().to_rgba8();
        assert_eq!(inked.get_pixel(0, 0).0, [0x11, 0x22, 0x33, 255]);
        assert_eq!(inked.get_pixel(1, 0).0, [0x11, 0x22, 0x33, 90]);
        assert!(inked_png(b"no png", 0).is_none());
    }
}
