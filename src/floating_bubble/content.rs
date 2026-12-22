//! What the collapsed pill shows (`renderFloatingBubbleContent`): Σ for
//! `icon`, the tray text for text modes, and for the generated modes
//! (`bars*`, `limitsAllSessions`, `liveTokenRate`, `custom`) the generated
//! image (`trayDataUrlForMode`) drawn at the display's backing height
//! (`floatingBubbleBitmapHeight(devicePixelRatio, 24)`) in the theme's text
//! colours (`floatingBubbleGeneratedColors`), provider artwork in colour
//! with the contrast halo. Without an image the text (or Σ) stands in.

use std::sync::Arc;

use tm_core::UsageSummary;
use tm_core::limits::model::WindowKind;

use crate::app::TokenMonitor;
use crate::native::tray_compose::{self, ComposeOptions};
use crate::native::tray_image::{self, MarkStyle, TrayColors};
use crate::native::tray_layout::{self, LayoutStats, LiveRates, RateSample, ResolveOptions};
use crate::native::tray_text;

/// `BUBBLE_CONTENT_MIN_W`
pub const MIN_WIDTH: f64 = 34.0;
/// `BUBBLE_CONTENT_HEIGHT`
pub const HEIGHT: f64 = 34.0;
/// `BUBBLE_CONTENT_PAD_X`
pub const PAD_X: f64 = 10.0;
/// `BUBBLE_GENERATED_IMAGE_CSS_HEIGHT`
pub const IMAGE_HEIGHT: f64 = 24.0;
/// `LIVE_TOKEN_RATE_ACTIVE_MS` / `LIVE_TOKEN_RATE_CLEAR_MS`
const LIVE_ACTIVE_MS: i64 = 8000;
const LIVE_CLEAR_MS: i64 = 180_000;

#[derive(Debug, Clone, PartialEq)]
pub enum BubbleContent {
    /// `Σ`
    Icon,
    Text(String),
    /// A PNG drawn at [`IMAGE_HEIGHT`]; `width` is its CSS width there.
    Image {
        png: Arc<Vec<u8>>,
        width: f64,
    },
}

impl BubbleContent {
    /// `reportFloatingBubbleSize` for everything but text (text is measured
    /// by the view).
    pub fn fixed_width(&self) -> Option<f64> {
        match self {
            BubbleContent::Icon => Some(MIN_WIDTH),
            BubbleContent::Image { width, .. } => Some(MIN_WIDTH.max(width.ceil() + 8.0)),
            BubbleContent::Text(_) => None,
        }
    }
}

/// `max(MIN, ceil(scrollWidth) + PAD_X * 2)`; the span's own `0 2px` padding
/// is part of its scroll width.
pub fn text_width(measured: f64) -> f64 {
    MIN_WIDTH.max((measured + 4.0).ceil() + PAD_X * 2.0)
}

/// `floatingBubbleBitmapHeight(devicePixelRatio, 24)`
pub fn bitmap_height(scale: f32) -> u32 {
    let ratio = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    ((IMAGE_HEIGHT as f32 * ratio).round() as u32).max(1)
}

/// `floatingBubbleGeneratedColors()`: the theme text at 0.22 / 0.92.
pub fn generated_colors() -> TrayColors {
    let t = crate::theme::text();
    let rgb = ((t.r * 255.0).round() as u8, (t.g * 255.0).round() as u8, (t.b * 255.0).round() as u8);
    TrayColors {
        track: (rgb.0, rgb.1, rgb.2, 0.22),
        fill: (rgb.0, rgb.1, rgb.2, 0.92),
        text: (rgb.0, rgb.1, rgb.2, 0.92),
    }
}

/// `drawProviderImage(..., contrastHalo: true, templateColor: '')`: the
/// bubble keeps artwork in colour, haloed against the theme surface.
fn bubble_mark() -> MarkStyle {
    let halo = if crate::theme::is_light() { (0, 0, 0, 0.58) } else { (255, 255, 255, 0.82) };
    MarkStyle { ink: None, halo: Some(halo) }
}

/// The display live rate (`displayLiveTokenRateSamples`): the matched
/// output-token delta over model time, live for 8s, then shown idle (dimmed)
/// until 180s after its sample.
#[derive(Default)]
pub struct DisplayLiveRate {
    rate: crate::edge_dock::cells::LiveRate,
    last: Option<(f64, i64)>,
}

impl DisplayLiveRate {
    pub fn observe(&mut self, usage: &UsageSummary, now_ms: i64) {
        let had = self.rate.reading(now_ms);
        self.rate.observe(usage, now_ms);
        match self.rate.reading(now_ms) {
            Some(r) if had != Some(r) => self.last = Some((r, now_ms)),
            Some(_) => {}
            // Live before, gone right after observing: a regression (a new
            // baseline) invalidates the retained reading too.
            None if had.is_some() => self.last = None,
            None => {}
        }
    }

    pub fn samples(&self, now_ms: i64) -> LiveRates {
        let sample = match (self.rate.reading(now_ms), self.last) {
            (Some(r), _) => Some(RateSample { speed: Some(r), burn: None, idle: false }),
            (None, Some((r, at))) if now_ms < at + LIVE_CLEAR_MS && now_ms >= at + LIVE_ACTIVE_MS => {
                Some(RateSample { speed: Some(r), burn: None, idle: true })
            }
            _ => None,
        };
        LiveRates { all: sample, device: sample }
    }
}

/// Whether the current content changes with the clock alone (live-rate
/// expiry, reset countdowns).
pub fn follows_clock(m: &TokenMonitor) -> bool {
    match m.settings.floating_bubble.content.as_str() {
        "liveTokenRate" => true,
        "custom" => {
            let layout = Some(&m.settings.floating_bubble.custom_layout);
            tray_layout::needs_clock(layout) || !tray_layout::live_token_rate_items(layout).is_empty()
        }
        _ => false,
    }
}

fn image(pixmap: Option<tiny_skia::Pixmap>, height: u32) -> Option<BubbleContent> {
    let pixmap = pixmap?;
    let png = tray_image::png(&pixmap)?;
    let width = pixmap.width() as f64 * IMAGE_HEIGHT / height.max(1) as f64;
    Some(BubbleContent::Image { png: Arc::new(png), width })
}

/// `trayDataUrlForMode(mode, height, colors, options)` for the generated
/// modes, shared by the bubble and the menu-bar tray.
#[allow(clippy::too_many_arguments)]
pub fn generated_pixmap(
    mode: &str,
    layout: &serde_json::Value,
    stats: &tray_text::TrayStats,
    text_options: &tray_text::TrayTextOptions,
    live: LiveRates,
    now_ms: i64,
    height: u32,
    colors: &TrayColors,
    compose: ComposeOptions,
    local_providers: &[tm_core::limits::model::LimitProvider],
) -> Option<tiny_skia::Pixmap> {
    let providers = stats.providers;
    let show_used = text_options.show_limit_used;
    let mark = compose.mark;
    match mode {
        "liveTokenRate" | "custom" => {
            let layout = if mode == "custom" { layout.clone() } else { tray_layout::live_token_rate_layout() };
            let layout_stats =
                LayoutStats { today: stats.today, month: stats.month, all_time: stats.all_time, providers };
            let has_mark = |id: &str| tray_image::has_mark(id);
            let mut active_account_keys = std::collections::BTreeMap::new();
            if let Some(key) = tray_layout::active_codex_key(local_providers, providers) {
                active_account_keys.insert("codex".to_string(), key);
            }
            let options = ResolveOptions {
                now_ms,
                active_account_keys,
                has_mark: &has_mark,
                live_rates: live,
                recent_provider: tray_layout::pick_recent_usage_provider(
                    &[stats.today, stats.month, stats.all_time],
                    &recent_native_sessions(),
                ),
            };
            let items = tray_layout::resolve_layout(Some(&layout), &layout_stats, &options);
            tray_compose::render_custom_layout(&items, height, colors, &compose)
        }
        "limitsAllSessions" => {
            let picks = tray_text::pick_configured_limit_providers(providers, text_options);
            tray_compose::render_limit_sessions(&picks, height, colors, &compose)
        }
        "barsAllSessions" => tray_image::all_sessions_icon_with(
            &tray_text::pick_configured_limit_providers(providers, text_options),
            show_used,
            height,
            colors,
            mark,
        ),
        "barsSession" => tray_text::pick_by_kind_priority(providers, &[WindowKind::Session, WindowKind::Weekly])
            .and_then(|s| tray_image::bars_icon_with(&s, show_used, height, colors, mark)),
        "barsWeekly" => tray_text::pick_worst_limit_provider(providers, Some(WindowKind::Weekly))
            .and_then(|(s, _)| tray_image::bars_icon_with(&s, show_used, height, colors, mark)),
        _ => tray_text::pick_worst_limit_provider(providers, None)
            .and_then(|(s, _)| tray_image::bars_icon_with(&s, show_used, height, colors, mark)),
    }
}

/// The menu-bar image (`trayDataUrlForMode(mode, 44, undefined, { trayInk:
/// true })`): template ink, the custom layout's provider badge setting.
pub fn tray_generated_image(
    mode: &str,
    layout: &serde_json::Value,
    badge: bool,
    stats: &tray_text::TrayStats,
    text_options: &tray_text::TrayTextOptions,
    live: LiveRates,
    now_ms: i64,
) -> Option<tiny_skia::Pixmap> {
    let colors = TrayColors::default();
    let compose = ComposeOptions {
        mark: MarkStyle { ink: Some(colors.fill), halo: None },
        show_provider_badge: mode == "custom" && badge,
        spacer_guide: false,
    };
    generated_pixmap(
        mode,
        layout,
        stats,
        text_options,
        live,
        now_ms,
        tray_image::SOURCE_HEIGHT,
        &colors,
        compose,
        stats.providers,
    )
}

/// The latest native (not yet accounted) sessions, for "most recently
/// active tool" (`stats.nativeSessions`).
fn recent_native_sessions() -> Vec<(String, i64)> {
    crate::native::native_sessions::latest()
}

/// The bubble's generated image (`renderFloatingBubbleContent`).
fn generated_image(m: &TokenMonitor, mode: &str, height: u32, live: LiveRates, now_ms: i64) -> Option<BubbleContent> {
    let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
    let stats = tray_text::TrayStats {
        today: &m.summary.today,
        month: &m.summary.month,
        all_time: &m.summary.all_time,
        providers: &limits.providers,
    };
    let text_options = tray_text::TrayTextOptions {
        limit_providers: m.settings.limit_providers.clone(),
        show_limit_used: m.settings.show_limit_used,
    };
    let compose = ComposeOptions { mark: bubble_mark(), show_provider_badge: false, spacer_guide: false };
    let pixmap = generated_pixmap(
        mode,
        &m.settings.floating_bubble.custom_layout,
        &stats,
        &text_options,
        live,
        now_ms,
        height,
        &generated_colors(),
        compose,
        &m.limits.summary.providers,
    );
    image(pixmap, height)
}

pub fn bubble_content(m: &TokenMonitor, scale: f32, live: LiveRates, now_ms: i64) -> BubbleContent {
    let mode = m.settings.floating_bubble.content.as_str();
    if mode == "icon" {
        return BubbleContent::Icon;
    }
    let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
    let stats = tray_text::TrayStats {
        today: &m.summary.today,
        month: &m.summary.month,
        all_time: &m.summary.all_time,
        providers: &limits.providers,
    };
    let options = tray_text::TrayTextOptions {
        limit_providers: m.settings.limit_providers.clone(),
        show_limit_used: m.settings.show_limit_used,
    };
    let text = tray_text::format_tray_text(&stats, mode, &options);
    if tray_text::is_generated_mode(mode) {
        if let Some(image) = generated_image(m, mode, bitmap_height(scale), live, now_ms) {
            return image;
        }
        return if text.is_empty() { BubbleContent::Icon } else { BubbleContent::Text(text) };
    }
    BubbleContent::Text(if text.is_empty() { "0".into() } else { text })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn widths_follow_upstream() {
        assert_eq!(BubbleContent::Icon.fixed_width(), Some(34.0));
        assert_eq!(text_width(5.0), 34.0);
        assert_eq!(text_width(40.2), 65.0);
        let image = BubbleContent::Image { png: Arc::new(Vec::new()), width: 40.5 };
        assert_eq!(image.fixed_width(), Some(49.0));
        assert_eq!(bitmap_height(2.0), 48);
        assert_eq!(bitmap_height(1.25), 30);
    }

    #[::core::prelude::v1::test]
    fn tray_draws_custom_and_live_rate_templates() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let period = tm_core::usage::Period::default();
        let stats =
            tray_text::TrayStats { today: &period, month: &period, all_time: &period, providers: &summary.providers };
        let options = tray_text::TrayTextOptions::default();
        let layout = serde_json::json!({ "version": 3, "items": [
            tray_layout::create_item("providerIcon", "i"), tray_layout::create_item("doublePercent", "p"),
        ]});
        for mode in ["custom", "liveTokenRate", "limitsAllSessions"] {
            let image =
                tray_generated_image(mode, &layout, true, &stats, &options, LiveRates::default(), 1_700_000_000_000)
                    .unwrap_or_else(|| panic!("{mode}"));
            assert_eq!(image.height(), tray_image::SOURCE_HEIGHT);
            // Template ink: every drawn pixel is black.
            assert!(image.pixels().iter().filter(|p| p.alpha() > 0).all(|p| p.red() == 0 && p.green() == 0));
        }
    }
}
