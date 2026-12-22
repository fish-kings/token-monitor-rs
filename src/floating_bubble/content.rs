//! What the collapsed pill shows (`renderFloatingBubbleContent`): Σ for
//! `icon`, the tray text for text modes, and the generated limit bars for
//! bar modes, tinted with the theme's text colour
//! (`floatingBubbleGeneratedColors`). Modes whose generated image is not
//! ported (`liveTokenRate`, `custom`) fall back to their text or Σ, as
//! upstream does while no image is available.

use std::sync::Arc;

use tm_core::limits::model::WindowKind;

use crate::app::TokenMonitor;
use crate::native::{tray_image, tray_text};

/// `BUBBLE_CONTENT_MIN_W`
pub const MIN_WIDTH: f64 = 34.0;
/// `BUBBLE_CONTENT_HEIGHT`
pub const HEIGHT: f64 = 34.0;
/// `BUBBLE_CONTENT_PAD_X`
pub const PAD_X: f64 = 10.0;
/// `BUBBLE_GENERATED_IMAGE_CSS_HEIGHT`
pub const IMAGE_HEIGHT: f64 = 24.0;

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

/// Re-colour a template image: keep its alpha, take `rgb`, at 0.92 opacity
/// (`fill`/`text` colours; tracks keep their lower template alpha).
fn tint(pixmap: &mut tiny_skia::Pixmap, rgb: (f32, f32, f32)) {
    for px in pixmap.pixels_mut() {
        let a = px.alpha() as f32 / 255.0 * 0.92;
        let c = |v: f32| (v * a * 255.0).round().clamp(0.0, 255.0) as u8;
        let alpha = (a * 255.0).round() as u8;
        if let Some(p) = tiny_skia::PremultipliedColorU8::from_rgba(c(rgb.0), c(rgb.1), c(rgb.2), alpha) {
            *px = p;
        }
    }
}

pub fn bubble_content(m: &TokenMonitor) -> BubbleContent {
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
    if tray_text::is_bars_mode(mode) {
        let show_used = options.show_limit_used;
        let pixmap = match mode {
            "barsAllSessions" => tray_image::all_sessions_icon(
                &tray_text::pick_configured_limit_providers(stats.providers, &options),
                show_used,
            ),
            "barsSession" => {
                tray_text::pick_by_kind_priority(stats.providers, &[WindowKind::Session, WindowKind::Weekly])
                    .and_then(|s| tray_image::bars_icon(&s, show_used))
            }
            "barsWeekly" => tray_text::pick_worst_limit_provider(stats.providers, Some(WindowKind::Weekly))
                .and_then(|(s, _)| tray_image::bars_icon(&s, show_used)),
            _ => tray_text::pick_worst_limit_provider(stats.providers, None)
                .and_then(|(s, _)| tray_image::bars_icon(&s, show_used)),
        };
        if let Some(mut pixmap) = pixmap {
            let text = crate::theme::text();
            tint(&mut pixmap, (text.r, text.g, text.b));
            if let Some(png) = tray_image::png(&pixmap) {
                let width = pixmap.width() as f64 * IMAGE_HEIGHT / pixmap.height().max(1) as f64;
                return BubbleContent::Image { png: Arc::new(png), width };
            }
        }
    }
    let text = tray_text::format_tray_text(&stats, mode, &options);
    if !text.is_empty() {
        return BubbleContent::Text(text);
    }
    if tray_text::is_generated_mode(mode) { BubbleContent::Icon } else { BubbleContent::Text("0".into()) }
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
    }
}
