//! The chrome restyle over Liquid Glass (upstream `styles.css`
//! `html.native-liquid-glass` rules, lines 8394-8440): with the window on
//! AppKit's glass, controls read as lensed edges of that one sheet —
//! capsule shapes with a specular top edge — and floating surfaces get a
//! softly lit, rounder card. Everything here is our own GPUI styling; only
//! the native glass layer under it needs macOS 26.

use gpui_kit::*;

use super::glass::MaterialType;
use crate::theme;

/// `html.native-liquid-glass`: the main window's material is Liquid Glass.
pub fn active() -> bool {
    crate::settings::appearance::native_material().kind == MaterialType::LiquidGlass
}

/// `--liquid-glass-specular`: reflected light, white on light themes too.
pub fn specular() -> Vec<BoxShadow> {
    let white = |a: f32| hsla(0., 0., 1., a);
    vec![
        BoxShadow {
            color: white(0.16),
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: true,
        },
        BoxShadow {
            color: white(0.035),
            offset: point(px(0.), px(-1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: true,
        },
    ]
}

/// `.tabs`, `.tab-indicator`, `.tool-detail-footer`, `#utilityActions
/// button`: a capsule, with the specular edge unless `plain` (a `.tab`, or a
/// refresh button showing its own state glow).
pub fn capsule<E: Styled>(el: E, plain: bool) -> E {
    if !active() {
        return el;
    }
    let el = el.rounded_full();
    if plain { el } else { el.shadow(specular()) }
}

/// `.view-switcher-current` / `.view-switcher-disclosure`: the two halves of
/// one capsule, each with the specular edge.
pub fn switcher_half<E: Styled>(el: E, left: bool) -> E {
    if !active() {
        return el;
    }
    let el = if left { el.rounded_l(px(999.)).pl(px(11.)) } else { el.w(px(28.)).pr(px(3.)).rounded_r(px(999.)) };
    el.shadow(specular())
}

/// `.tab-indicator { background: rgba(var(--overlay-rgb), 0.11) }`
pub fn tab_indicator_bg() -> Option<Rgba> {
    active().then(|| theme::alpha(theme::overlay_rgb(), 0.11))
}

/// `rgba(a)` drawn over `rgba(b)` (source-over).
fn over(top: (u32, f32), under: (u32, f32)) -> Rgba {
    let (t, ta) = (rgb(top.0), top.1);
    let (u, ua) = (rgb(under.0), under.1);
    let a = ta + ua * (1. - ta);
    let mix = |x: f32, y: f32| if a > 0. { (x * ta + y * ua * (1. - ta)) / a } else { 0. };
    Rgba { r: mix(t.r, u.r), g: mix(t.g, u.g), b: mix(t.b, u.b), a }
}

/// The floating surfaces (`.select-control-popup`, `.view-switcher-menu`,
/// `.appearance-color-picker`, …): a faint top-lit gradient over the glass
/// tint, 14px corners, a deep shadow plus the specular edge.
pub fn popup<E: Styled>(el: E) -> E {
    if !active() {
        return el;
    }
    let glass = (theme::glass_rgb(), 0.86);
    let overlay = theme::overlay_rgb();
    let top = over((overlay, 0.07), glass);
    let bottom = over((overlay, 0.02), glass);
    let mut shadows = vec![BoxShadow {
        color: hsla(0., 0., 0., 0.24),
        offset: point(px(0.), px(14.)),
        blur_radius: px(34.),
        spread_radius: px(0.),
        inset: false,
    }];
    shadows.extend(specular());
    el.border_color(theme::alpha(theme::line_rgb(), 0.16))
        .rounded(px(14.))
        .bg(linear_gradient(180., linear_color_stop(top, 0.), linear_color_stop(bottom, 1.)))
        .shadow(shadows)
}

/// `.plugin-menu`, `.select-control-popup`, `.view-switcher-menu { padding: 5px }`
pub fn menu_padding<E: Styled>(el: E) -> E {
    if active() { el.p(px(5.)) } else { el }
}

/// `.select-control-option`, `.view-switcher-menu-item { border-radius: 9px }`
pub fn menu_item<E: Styled>(el: E) -> E {
    if active() { el.rounded(px(9.)) } else { el }
}
