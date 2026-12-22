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

/// `trayDataUrlForMode(mode, bitmapHeight, colors, { contentOnly,
/// providerContrastHalo: true, showProviderBadge: false, layout })`
fn generated_image(m: &TokenMonitor, mode: &str, height: u32, live: LiveRates, now_ms: i64) -> Option<BubbleContent> {
    let colors = generated_colors();
    let mark = bubble_mark();
    let limits = Some(m.displayed_limits()).filter(|l| !l.providers.is_empty()).unwrap_or(&m.limits.summary);
    let providers = &limits.providers;
    let text_options = tray_text::TrayTextOptions {
        limit_providers: m.settings.limit_providers.clone(),
        show_limit_used: m.settings.show_limit_used,
    };
    let show_used = text_options.show_limit_used;
    let pixmap = match mode {
        "liveTokenRate" | "custom" => {
            let layout = if mode == "custom" {
                m.settings.floating_bubble.custom_layout.clone()
            } else {
                tray_layout::live_token_rate_layout()
            };
            let summary = &m.summary;
            let stats =
                LayoutStats { today: &summary.today, month: &summary.month, all_time: &summary.all_time, providers };
            let has_mark = |id: &str| tray_image::has_mark(id);
            let options = ResolveOptions {
                now_ms,
                active_account_keys: Default::default(),
                has_mark: &has_mark,
                live_rates: live,
                recent_provider: tray_layout::pick_recent_usage_provider(&[
                    &summary.today,
                    &summary.month,
                    &summary.all_time,
                ]),
            };
            let items = tray_layout::resolve_layout(Some(&layout), &stats, &options);
            let compose = ComposeOptions { mark, show_provider_badge: false };
            tray_compose::render_custom_layout(&items, height, &colors, &compose)
        }
        "limitsAllSessions" => {
            let picks = tray_text::pick_configured_limit_providers(providers, &text_options);
            let compose = ComposeOptions { mark, show_provider_badge: false };
            tray_compose::render_limit_sessions(&picks, height, &colors, &compose)
        }
        "barsAllSessions" => tray_image::all_sessions_icon_with(
            &tray_text::pick_configured_limit_providers(providers, &text_options),
            show_used,
            height,
            &colors,
            mark,
        ),
        "barsSession" => tray_text::pick_by_kind_priority(providers, &[WindowKind::Session, WindowKind::Weekly])
            .and_then(|s| tray_image::bars_icon_with(&s, show_used, height, &colors, mark)),
        "barsWeekly" => tray_text::pick_worst_limit_provider(providers, Some(WindowKind::Weekly))
            .and_then(|(s, _)| tray_image::bars_icon_with(&s, show_used, height, &colors, mark)),
        _ => tray_text::pick_worst_limit_provider(providers, None)
            .and_then(|(s, _)| tray_image::bars_icon_with(&s, show_used, height, &colors, mark)),
    };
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
}
