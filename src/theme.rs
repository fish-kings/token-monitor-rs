//! Colour and type tokens from upstream `renderer/styles.css` `:root` (the
//! default dark glass theme). Theme presets and light mode arrive in M3.

use gpui_kit::{Rgba, rgb, rgba};

/// `rgba(var(--x-rgb), alpha)` with a 0xRRGGBB triplet.
pub fn alpha(triplet: u32, a: f32) -> Rgba {
    rgba((triplet << 8) | (a.clamp(0.0, 1.0) * 255.0).round() as u32)
}

pub const GLASS_RGB: u32 = 0x303438; // 48, 52, 56
pub const OVERLAY_RGB: u32 = 0xffffff;
pub const LINE_RGB: u32 = 0xe8eef4; // 232, 238, 244
pub const SUNKEN_RGB: u32 = 0x04080d; // 4, 8, 13
pub const ACCENT_RGB: u32 = 0xb7ead4;

pub const GLASS_ALPHA: f32 = 0.68;
pub const LINE_ALPHA: f32 = 0.138;
pub const LINE_STRONG_ALPHA: f32 = 0.238;
pub const CONTROL_ALPHA: f32 = 0.049;

pub fn text() -> Rgba {
    rgb(0xeef5fb)
}
pub fn muted() -> Rgba {
    rgb(0xa3adbb)
}
/// `color-mix(in srgb, var(--muted) 78%, var(--text))`
pub fn readable_muted() -> Rgba {
    rgb(0xb4bdc9)
}
pub fn accent() -> Rgba {
    rgb(ACCENT_RGB)
}
pub fn number() -> Rgba {
    rgb(0xf3fbf7)
}
pub fn red() -> Rgba {
    rgb(0xf47788)
}
pub fn line() -> Rgba {
    alpha(LINE_RGB, LINE_ALPHA)
}
pub fn line_strong() -> Rgba {
    alpha(LINE_RGB, LINE_STRONG_ALPHA)
}
pub fn row_divider() -> Rgba {
    alpha(LINE_RGB, 0.06)
}
pub fn glass() -> Rgba {
    alpha(GLASS_RGB, GLASS_ALPHA)
}

/// `font-family: var(--ui-font, ui-monospace, SFMono-Regular, Menlo, …)`.
/// SF Mono is not exposed under a public family name, so Menlo stands in.
pub const UI_FONT: &str = "Menlo";
/// `var(--display-font, -apple-system, …)` for the total.
pub const DISPLAY_FONT: &str = ".SystemUIFont";
