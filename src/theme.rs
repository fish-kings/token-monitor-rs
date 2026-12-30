//! Colour and type tokens from upstream `renderer/styles.css` `:root`.
//!
//! The active tokens live in a process-wide [`Tokens`] value so views can keep
//! calling plain functions (`theme::text()`, `theme::line_rgb()`); applying a
//! theme preset, accent or light mode means calling [`set_tokens`] and
//! re-rendering. The defaults are the upstream dark glass theme.

// Some tokens (chart ramp, palette colours) are not used by a view yet.
#![allow(dead_code)]

use std::sync::{LazyLock, RwLock};

use gpui_kit::{Pixels, Rgba, SharedString, px, rgb, rgba};

/// `rgba(var(--x-rgb), alpha)` with a 0xRRGGBB triplet.
pub fn alpha(triplet: u32, a: f32) -> Rgba {
    rgba((triplet << 8) | (a.clamp(0.0, 1.0) * 255.0).round() as u32)
}

/// Every themable value. Field names follow the upstream CSS variables.
#[derive(Debug, Clone, PartialEq)]
pub struct Tokens {
    pub glass_rgb: u32,
    pub overlay_rgb: u32,
    pub line_rgb: u32,
    pub panel_rgb: u32,
    pub sunken_rgb: u32,
    pub accent_rgb: u32,
    pub glass_alpha: f32,
    pub line_alpha: f32,
    pub line_strong_alpha: f32,
    pub control_alpha: f32,
    pub text: u32,
    pub muted: u32,
    pub readable_muted: u32,
    pub number: u32,
    pub success: u32,
    pub red: u32,
    pub orange: u32,
    pub yellow: u32,
    pub purple: u32,
    pub blue: u32,
    /// `--chart-rgb` (custom chart colour, else the default blue).
    pub chart_rgb: u32,
    /// `--chart-bar`
    pub chart_bar_rgb: u32,
    /// `--chart-heat-1..4-rgb`
    pub chart_heat: [u32; 4],
    /// `color-scheme: light` (a pale background flips the surfaces).
    pub light: bool,
    /// `--ui-text-scale`: multiplies every text size.
    pub text_scale: f32,
    pub ui_font: SharedString,
    pub display_font: SharedString,
}

impl Default for Tokens {
    fn default() -> Self {
        Self {
            glass_rgb: 0x303438,
            overlay_rgb: 0xffffff,
            line_rgb: 0xe8eef4,
            panel_rgb: 0x10151e,
            sunken_rgb: 0x04080d,
            accent_rgb: 0xb7ead4,
            glass_alpha: 0.68,
            line_alpha: 0.138,
            line_strong_alpha: 0.238,
            control_alpha: 0.049,
            text: 0xeef5fb,
            muted: 0xa3adbb,
            // color-mix(in srgb, var(--muted) 78%, var(--text))
            readable_muted: 0xb4bdc9,
            number: 0xf3fbf7,
            success: 0xb7ead4,
            red: 0xf47788,
            orange: 0xf4a073,
            yellow: 0xf1d973,
            purple: 0xb394f4,
            blue: 0x73bdf5,
            chart_rgb: 0x73bdf5,
            chart_bar_rgb: 0x6ab4f0,
            chart_heat: [0x5aaaff, 0x78beff, 0x96d2ff, 0xb4e6ff],
            light: false,
            text_scale: 1.0,
            // SF Mono has no public family name, so Menlo stands in for
            // `ui-monospace`.
            ui_font: "Menlo".into(),
            display_font: ".SystemUIFont".into(),
        }
    }
}

static TOKENS: LazyLock<RwLock<Tokens>> = LazyLock::new(|| RwLock::new(Tokens::default()));

/// The active tokens (a copy).
pub fn tokens() -> Tokens {
    TOKENS.read().unwrap().clone()
}

/// Replace the active tokens; callers re-render afterwards.
pub fn set_tokens(tokens: Tokens) {
    *TOKENS.write().unwrap() = tokens;
}

fn with<T>(f: impl FnOnce(&Tokens) -> T) -> T {
    f(&TOKENS.read().unwrap())
}

pub fn glass_rgb() -> u32 {
    with(|t| t.glass_rgb)
}
pub fn overlay_rgb() -> u32 {
    with(|t| t.overlay_rgb)
}
pub fn line_rgb() -> u32 {
    with(|t| t.line_rgb)
}
pub fn panel_rgb() -> u32 {
    with(|t| t.panel_rgb)
}
pub fn sunken_rgb() -> u32 {
    with(|t| t.sunken_rgb)
}
pub fn accent_rgb() -> u32 {
    with(|t| t.accent_rgb)
}
pub fn control_alpha() -> f32 {
    with(|t| t.control_alpha)
}
pub fn text_scale() -> f32 {
    with(|t| t.text_scale)
}
/// A text size or line height from upstream CSS (`rem`-based, so it follows
/// `--ui-text-scale`): `n` px at the standard text size.
pub fn ts(n: f32) -> Pixels {
    px(n * text_scale())
}
pub fn chart_rgb() -> u32 {
    with(|t| t.chart_rgb)
}
pub fn chart_bar_rgb() -> u32 {
    with(|t| t.chart_bar_rgb)
}
/// `--chart-heat-<level>-rgb`, level 1–4.
pub fn chart_heat_rgb(level: usize) -> u32 {
    with(|t| t.chart_heat[level.clamp(1, 4) - 1])
}
pub fn is_light() -> bool {
    with(|t| t.light)
}
pub fn ui_font() -> SharedString {
    with(|t| t.ui_font.clone())
}
pub fn display_font() -> SharedString {
    with(|t| t.display_font.clone())
}

pub fn text() -> Rgba {
    rgb(with(|t| t.text))
}
pub fn muted() -> Rgba {
    rgb(with(|t| t.muted))
}
pub fn readable_muted() -> Rgba {
    rgb(with(|t| t.readable_muted))
}
pub fn accent() -> Rgba {
    rgb(accent_rgb())
}
pub fn number() -> Rgba {
    rgb(with(|t| t.number))
}
pub fn success() -> Rgba {
    rgb(with(|t| t.success))
}
pub fn red() -> Rgba {
    rgb(with(|t| t.red))
}
pub fn orange() -> Rgba {
    rgb(with(|t| t.orange))
}
pub fn yellow() -> Rgba {
    rgb(with(|t| t.yellow))
}
pub fn purple() -> Rgba {
    rgb(with(|t| t.purple))
}
pub fn blue() -> Rgba {
    rgb(with(|t| t.blue))
}
/// `--blue-rgb`
pub fn blue_rgb() -> u32 {
    with(|t| t.blue)
}
pub fn line() -> Rgba {
    with(|t| alpha(t.line_rgb, t.line_alpha))
}
pub fn line_strong() -> Rgba {
    with(|t| alpha(t.line_rgb, t.line_strong_alpha))
}
pub fn row_divider() -> Rgba {
    alpha(line_rgb(), 0.06)
}
pub fn glass() -> Rgba {
    with(|t| alpha(t.glass_rgb, t.glass_alpha))
}
pub fn chart() -> Rgba {
    rgb(chart_rgb())
}
pub fn chart_bar() -> Rgba {
    rgb(chart_bar_rgb())
}

// ---------------------------------------------------------------- context window

/// What fills a session's context window (rewrite only), in the order the bar
/// shows it: neighbours stay apart for colour-blind readers too, on the dark
/// glass and on white.
fn context_part(dark: u32, light: u32) -> Rgba {
    rgb(if is_light() { light } else { dark })
}
pub fn context_system_prompt() -> Rgba {
    context_part(0x9477dd, 0x7049c4)
}
pub fn context_tools() -> Rgba {
    context_part(0x35c9c2, 0x1f9c96)
}
pub fn context_skills() -> Rgba {
    context_part(0x6e819e, 0x4f668c)
}
pub fn context_files() -> Rgba {
    context_part(0x6fc97b, 0x1d7d34)
}
pub fn context_tool_results() -> Rgba {
    context_part(0xd66919, 0xe28247)
}
pub fn context_conversation() -> Rgba {
    context_part(0x52a9fe, 0x1f7dcf)
}
/// The free space, with [`context_free_line`] around it.
pub fn context_free() -> Rgba {
    alpha(overlay_rgb(), if is_light() { 0.08 } else { 0.2 })
}
pub fn context_free_line() -> Rgba {
    alpha(line_rgb(), if is_light() { 0.24 } else { 0.34 })
}

// ---------------------------------------------------------------- motion

/// `reduceMotion` (`system` | `on` | `off`), set from the settings.
static REDUCE_MOTION: RwLock<&'static str> = RwLock::new("system");

/// Apply the `reduceMotion` setting (`applyReduceMotion`).
pub fn set_reduce_motion_preference(value: &str) {
    let next = crate::settings::appearance::normalize_reduce_motion(Some(value));
    *REDUCE_MOTION.write().unwrap_or_else(|e| e.into_inner()) = next;
}

pub fn reduce_motion_preference() -> &'static str {
    *REDUCE_MOTION.read().unwrap_or_else(|e| e.into_inner())
}

/// `motionPreference.shouldReduceMotion(value, systemReduced)`.
pub fn should_reduce_motion(preference: &str, system_reduced: bool) -> bool {
    match crate::settings::appearance::normalize_reduce_motion(Some(preference)) {
        "on" => true,
        "off" => false,
        _ => system_reduced,
    }
}

/// `prefersReducedMotion()`: the setting, else System Settings →
/// Accessibility → Reduce motion. Gates every animation (number rolls, bar
/// entries, the tab indicator, marquees, the notch and edge dock motion).
pub fn reduce_motion() -> bool {
    let preference = reduce_motion_preference();
    match preference {
        "on" => true,
        "off" => false,
        _ => crate::notch::native::prefers_reduced_motion(),
    }
}
