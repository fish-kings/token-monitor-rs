//! Generated layout images (renderer `app.js` `renderCustomTrayLayout`,
//! `renderCustomTrayItemCanvas`, `renderLimitSessionsIcon`, and
//! `trayTypography.js`). Upstream draws them on a 2D canvas; here segments
//! are drawn into tiny-skia pixmaps, the canvas text through usvg's text
//! layout over the system fonts (advance-based widths, like `measureText`).

use std::sync::{Arc, OnceLock};

use resvg::usvg;
use tiny_skia::{FillRule, Pixmap, PixmapPaint, Transform};

use super::tray_image::{self, MarkStyle, Rgba, TrayColors, bars_layout, draw_bar_colored, has_mark, paint_mark};
use super::tray_layout::Resolved;
use super::tray_text::ConfiguredPick;

/// The canvas's `-apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif`.
const SANS: &str = "'SF Pro Text', 'SF Pro', 'System Font', '.SF NS', 'Helvetica Neue', Helvetica, sans-serif";
/// `ui-monospace, "SF Mono", Menlo, monospace`
const MONO: &str = "'SF Mono', '.SF NS Mono', Menlo, Monaco, monospace";

fn fontdb() -> Arc<usvg::fontdb::Database> {
    static DB: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
    DB.get_or_init(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        db.set_sans_serif_family("Helvetica Neue");
        db.set_monospace_family("Menlo");
        Arc::new(db)
    })
    .clone()
}

fn svg_options() -> usvg::Options<'static> {
    usvg::Options { fontdb: fontdb(), ..usvg::Options::default() }
}

/// A canvas font (`TokenMonitorTrayTypography.font` and the scales).
#[derive(Debug, Clone, Copy)]
pub struct TextFont {
    pub mono: bool,
    pub weight: u16,
    pub size: f32,
    pub h_scale: f32,
    pub space_scale: f32,
}

impl TextFont {
    /// `font(item, fontSize, defaultWeight)` + `horizontalScale` + `spaceScale`.
    pub fn for_style(style: &str, size: f32, default_weight: u16) -> Self {
        TextFont {
            mono: style == "compactMono",
            weight: match style {
                "menubar" => 700,
                "compactMono" => 600,
                _ => default_weight,
            },
            size,
            h_scale: match style {
                "condensed" => 0.86,
                "menubar" => 0.92,
                _ => 1.0,
            },
            space_scale: if style == "compactMono" { 0.55 } else { 1.0 },
        }
    }

    pub fn plain(size: f32, weight: u16) -> Self {
        TextFont { mono: false, weight, size, h_scale: 1.0, space_scale: 1.0 }
    }
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn text_element(text: &str, font: &TextFont, x: f32, y: f32, fill: Option<Rgba>) -> String {
    let fill = fill.map_or_else(
        || "fill=\"#000\"".to_string(),
        |c| format!("fill=\"rgb({},{},{})\" fill-opacity=\"{}\"", c.0, c.1, c.2, c.3),
    );
    format!(
        "<text x=\"{x}\" y=\"{y}\" xml:space=\"preserve\" font-family=\"{}\" font-weight=\"{}\" font-size=\"{}\" \
         dominant-baseline=\"central\" {fill}>{}</text>",
        if font.mono { MONO } else { SANS },
        font.weight,
        font.size,
        escape(text)
    )
}

/// `ctx.measureText(text).width` for one run.
fn measure_raw(text: &str, font: &TextFont) -> f32 {
    if text.is_empty() {
        return 0.0;
    }
    // Advances of leading/trailing spaces are kept by measuring between marks.
    let probe = format!("|{text}|");
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4000\" height=\"200\">{}{}</svg>",
        text_element(&probe, font, 0.0, 100.0, None),
        text_element("||", font, 0.0, 150.0, None)
    );
    let Ok(tree) = usvg::Tree::from_str(&svg, &svg_options()) else { return 0.0 };
    let widths: Vec<f32> = tree
        .root()
        .children()
        .iter()
        .filter_map(|n| match n {
            usvg::Node::Text(t) => Some(t.bounding_box().width()),
            _ => None,
        })
        .collect();
    match widths.as_slice() {
        [with, marks] => (with - marks).max(0.0),
        _ => 0.0,
    }
}

/// `trayTextRuns(ctx, text, item)`: words and blanks (blanks scaled).
fn runs(text: &str, font: &TextFont) -> Vec<(String, bool, f32)> {
    let mut out: Vec<(String, bool, f32)> = Vec::new();
    for ch in text.chars() {
        let blank = ch.is_whitespace();
        match out.last_mut() {
            Some((s, b, _)) if *b == blank => s.push(ch),
            _ => out.push((ch.to_string(), blank, 0.0)),
        }
    }
    if out.is_empty() {
        out.push((String::new(), false, 0.0));
    }
    for run in &mut out {
        run.2 = measure_raw(&run.0, font) * if run.1 { font.space_scale } else { 1.0 };
    }
    out
}

/// `measureTrayText(ctx, text, item, horizontalScale)`
pub fn measure(text: &str, font: &TextFont) -> f32 {
    if font.space_scale == 1.0 {
        return measure_raw(text, font) * font.h_scale;
    }
    runs(text, font).iter().map(|r| r.2).sum::<f32>() * font.h_scale
}

/// Canvas text alignment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Right,
}

/// `drawTrayText(ctx, text, x, y, item, horizontalScale)` with
/// `textBaseline = 'middle'`.
pub fn draw_text(pixmap: &mut Pixmap, text: &str, x: f32, y: f32, align: Align, font: &TextFont, color: Rgba) {
    let parts = runs(text, font);
    let raw: f32 = parts.iter().map(|r| r.2).sum();
    let start = if align == Align::Right { -raw } else { 0.0 };
    let mut cursor = start;
    let mut body = String::new();
    for (value, blank, width) in &parts {
        if !blank {
            body.push_str(&text_element(value, font, cursor, 0.0, Some(color)));
        }
        cursor += width;
    }
    let svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{}\" height=\"{}\"><g transform=\"translate({x} {y}) scale({} 1)\">{body}</g></svg>",
        pixmap.width(),
        pixmap.height(),
        font.h_scale
    );
    if let Ok(tree) = usvg::Tree::from_str(&svg, &svg_options()) {
        resvg::render(&tree, Transform::identity(), &mut pixmap.as_mut());
    }
}

/// One line of styled text as an image at `pixel_ratio` (for surfaces whose
/// text engine has no `scaleX` / word spacing: the notch's condensed,
/// menubar and compact-mono readings). Returns the pixmap; its logical
/// size is the pixel size over `pixel_ratio`.
pub fn text_pixmap(text: &str, font: &TextFont, color: Rgba, pixel_ratio: f32, line_height: f32) -> Option<Pixmap> {
    let scaled = TextFont { size: font.size * pixel_ratio, ..*font };
    let width = (measure(text, &scaled).ceil() + 2.0).max(1.0);
    let height = (line_height * pixel_ratio).ceil().max(1.0);
    let mut pixmap = Pixmap::new(width as u32, height as u32)?;
    draw_text(&mut pixmap, text, 1.0, height / 2.0, Align::Left, &scaled, color);
    Some(pixmap)
}

/// `drawTrayFallbackMark`: Σ for the app, else the id's first letter.
fn draw_fallback_mark(pixmap: &mut Pixmap, value: &str, x: f32, y: f32, size: f32, color: Rgba) {
    let mark = if value == "app" {
        "Σ".to_string()
    } else {
        let first = value.chars().next().map(|c| c.to_uppercase().to_string());
        first.unwrap_or_else(|| "?".into())
    };
    let font = TextFont::plain((size * 0.46).round(), 600);
    let width = measure(&mark, &font);
    draw_text(pixmap, &mark, x + size / 2.0 - width / 2.0, y + size / 2.0 + 1.0, Align::Left, &font, color);
}

/// Options shared by every generated surface.
#[derive(Debug, Clone, Copy, Default)]
pub struct ComposeOptions {
    pub mark: MarkStyle,
    /// `showProviderBadge` (custom layouts).
    pub show_provider_badge: bool,
    /// `spacerGuide`: dotted edges on an empty spacer (the composer gallery).
    pub spacer_guide: bool,
}

/// `drawCustomTrayProviderImage`: the mark, inset under a badge when asked.
fn draw_provider(pixmap: &mut Pixmap, provider: &str, x: f32, y: f32, size: f32, options: &ComposeOptions, text: Rgba) {
    let badge = options.show_provider_badge && provider != "app";
    let inset = if badge { 1f32.max((size * 0.07).round()) } else { 0.0 };
    paint_mark(pixmap, provider, x + inset, y + inset, size - inset * 2.0, options.mark);
    if badge {
        draw_badge(pixmap, x, y, size, options.mark.ink.unwrap_or(text));
    }
}

/// `drawCustomTrayProviderBadge`: a filled badge with the Σ cut out.
fn draw_badge(pixmap: &mut Pixmap, x: f32, y: f32, size: f32, color: Rgba) {
    // `trayProviderBadgeLayout(size)`
    let badge = (size * 0.43).round();
    let border = 2f32.max((size * 0.045).round());
    let edge = (border / 2.0).ceil();
    let (bx, by) = (x + size - badge - edge, y + size - badge - edge);
    let Some(rect) = tray_image::rounded_rect(bx, by, badge, badge, (badge * 0.28).round()) else { return };
    pixmap.fill_path(&rect, &tray_image::paint(color), FillRule::Winding, Transform::identity(), None);
    let stroke = tiny_skia::Stroke { width: border, ..Default::default() };
    pixmap.stroke_path(&rect, &tray_image::paint(color), &stroke, Transform::identity(), None);
    let mut pb = tiny_skia::PathBuilder::new();
    pb.move_to(bx + badge * 0.72, by + badge * 0.27);
    pb.line_to(bx + badge * 0.29, by + badge * 0.27);
    pb.line_to(bx + badge * 0.56, by + badge * 0.5);
    pb.line_to(bx + badge * 0.29, by + badge * 0.73);
    pb.line_to(bx + badge * 0.72, by + badge * 0.73);
    let Some(sigma) = pb.finish() else { return };
    let mut cut = tray_image::paint((0, 0, 0, 1.0));
    cut.blend_mode = tiny_skia::BlendMode::DestinationOut;
    let s = tiny_skia::Stroke {
        width: 1f32.max(badge * 0.13),
        line_cap: tiny_skia::LineCap::Round,
        line_join: tiny_skia::LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&sigma, &cut, &s, Transform::identity(), None);
}

/// `spacerWidth(item, height)`
fn spacer_width(variant: &str, size: &str, h: f32) -> u32 {
    let ratio = match (variant == "dot", size) {
        (true, "narrow") => 0.18,
        (true, "wide") => 0.34,
        (true, _) => 0.24,
        (false, "narrow") => 0.07,
        (false, "wide") => 0.27,
        (false, _) => 0.14,
    };
    2f32.max((h * ratio).round()) as u32
}

/// `iconGap(height)`
fn icon_gap(h: f32) -> f32 {
    2f32.max((h * 0.08).round())
}

/// `renderCustomTrayItemCanvas(item, height, colors, options)`
fn item_canvas(item: &Resolved, height: u32, colors: &TrayColors, options: &ComposeOptions) -> Option<Pixmap> {
    let h = height.max(16);
    let hf = h as f32;
    let text_color = colors.text;
    match item {
        Resolved::Spacer { variant, size } => {
            let mut canvas = Pixmap::new(spacer_width(variant, size, hf), h)?;
            if variant == "dot" {
                let r = 1f32.max(hf * 0.055);
                if let Some(circle) = tiny_skia::PathBuilder::from_circle(canvas.width() as f32 / 2.0, hf / 2.0, r) {
                    canvas.fill_path(
                        &circle,
                        &tray_image::paint(text_color),
                        FillRule::Winding,
                        Transform::identity(),
                        None,
                    );
                }
            } else if options.spacer_guide {
                // `setLineDash([1, 2])` at both edges, 20%–80% of the height.
                let w = canvas.width() as f32;
                let mut pb = tiny_skia::PathBuilder::new();
                pb.move_to(0.5, hf * 0.2);
                pb.line_to(0.5, hf * 0.8);
                pb.move_to(w - 0.5, hf * 0.2);
                pb.line_to(w - 0.5, hf * 0.8);
                if let Some(path) = pb.finish() {
                    let stroke = tiny_skia::Stroke {
                        width: 1.0,
                        dash: tiny_skia::StrokeDash::new(vec![1.0, 2.0], 0.0),
                        ..Default::default()
                    };
                    canvas.stroke_path(&path, &tray_image::paint(colors.track), &stroke, Transform::identity(), None);
                }
            }
            Some(canvas)
        }
        Resolved::Icon { .. } => {
            let mut canvas = Pixmap::new(h, h)?;
            let provider = item.provider().unwrap_or_else(|| "app".into());
            if has_mark(&provider) {
                draw_provider(&mut canvas, &provider, 0.0, 0.0, hf, options, text_color);
            } else {
                draw_fallback_mark(&mut canvas, &provider, 0.0, 0.0, hf, text_color);
            }
            Some(canvas)
        }
        Resolved::Bars { icon, rows } => {
            let show_icon = icon != "none";
            let layout = bars_layout(h, !show_icon);
            let mut canvas = Pixmap::new(layout.width, h)?;
            if show_icon {
                let provider = item.provider().unwrap_or_default();
                let (y, size) = (layout.icon_y as f32, layout.icon_size as f32);
                if has_mark(&provider) {
                    draw_provider(&mut canvas, &provider, 0.0, y, size, options, text_color);
                } else {
                    let label = if provider.is_empty() { "?" } else { provider.as_str() };
                    draw_fallback_mark(&mut canvas, label, 0.0, y, size, text_color);
                }
            }
            let shown = &rows[..rows.len().min(2)];
            let ys: Vec<u32> = if shown.len() > 1 {
                vec![layout.bars_start_y, layout.bars_start_y + layout.bar_height + layout.bar_gap]
            } else {
                vec![((hf - layout.bar_height as f32) / 2.0 + 0.5).floor() as u32]
            };
            for (row, y) in shown.iter().zip(ys) {
                draw_bar_colored(&mut canvas, &layout, y, row.percent, colors.track, colors.fill);
            }
            Some(canvas)
        }
        Resolved::Stack { icon, font_style, alignment, rows } => {
            let rows = &rows[..rows.len().min(2)];
            let show_icon = icon != "none";
            let provider = item.provider().unwrap_or_default();
            let gap = icon_gap(hf);
            let font = TextFont::for_style(font_style, 8f32.max((hf * 0.43).round()), 600);
            let text_width = rows
                .iter()
                .map(|r| measure(if r.text.is_empty() { "--" } else { &r.text }, &font))
                .fold(1.0f32, f32::max);
            let pad_x = 1f32.max((hf * 0.04).round());
            let width = text_width.ceil() + pad_x * 2.0 + if show_icon { hf + gap } else { 0.0 };
            let mut canvas = Pixmap::new(width as u32, h)?;
            let align = if alignment == "left" { Align::Left } else { Align::Right };
            let mut text_x = if align == Align::Right { width - pad_x } else { pad_x };
            if show_icon {
                if has_mark(&provider) {
                    draw_provider(&mut canvas, &provider, 0.0, 0.0, hf, options, text_color);
                } else {
                    let label = if provider.is_empty() { "?" } else { provider.as_str() };
                    draw_fallback_mark(&mut canvas, label, 0.0, 0.0, hf, text_color);
                }
                if align == Align::Left {
                    text_x += hf + gap;
                }
            }
            let offset = 1f32.max((hf * 0.025).round());
            for (index, row) in rows.iter().enumerate() {
                let color = if row.available { text_color } else { colors.track };
                let y = hf * if index == 0 { 0.28 } else { 0.72 } + offset;
                draw_text(
                    &mut canvas,
                    if row.text.is_empty() { "--" } else { &row.text },
                    text_x,
                    y,
                    align,
                    &font,
                    color,
                );
            }
            Some(canvas)
        }
        Resolved::Text { font_style, text, available, .. } => {
            let text = if text.is_empty() { "--" } else { text.as_str() };
            let font = TextFont::for_style(font_style, (hf * 0.68).round(), 500);
            let pad_x = 1f32.max((hf * 0.04).round());
            let width = 1f32.max(measure(text, &font).ceil() + pad_x * 2.0);
            let mut canvas = Pixmap::new(width as u32, h)?;
            let color = if *available { text_color } else { colors.track };
            draw_text(&mut canvas, text, pad_x, hf / 2.0 + 1.0, Align::Left, &font, color);
            Some(canvas)
        }
    }
}

/// `renderCustomTrayLayout(stats, layout, height, colors, options)` over an
/// already resolved layout: the segments side by side, `gap` apart.
pub fn render_custom_layout(
    items: &[Resolved],
    height: u32,
    colors: &TrayColors,
    options: &ComposeOptions,
) -> Option<Pixmap> {
    let segments: Vec<Pixmap> = items.iter().filter_map(|i| item_canvas(i, height, colors, options)).collect();
    if segments.is_empty() {
        return None;
    }
    let gap = 1f32.max((height as f32 * 0.03).round()) as u32;
    let width = segments.iter().map(Pixmap::width).sum::<u32>() + gap * (segments.len() as u32 - 1);
    let mut canvas = Pixmap::new(width.max(1), height.max(16))?;
    let mut x = 0;
    for segment in &segments {
        canvas.draw_pixmap(x as i32, 0, segment.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
        x += segment.width() + gap;
    }
    Some(canvas)
}

/// `renderLimitSessionsIcon(stats, height, configOrder, colors, options)`:
/// each configured provider's mark beside its percentages.
pub fn render_limit_sessions(
    picks: &[ConfiguredPick],
    height: u32,
    colors: &TrayColors,
    options: &ComposeOptions,
) -> Option<Pixmap> {
    if picks.is_empty() {
        return None;
    }
    let layout = bars_layout(height, false);
    let icon_size = layout.icon_size as f32;
    let hf = height as f32;
    let gap = 3f32.max((hf * 0.1).round());
    let separator = " · ";
    // `contentOnly ? 0 : layout.padX`, and `trayBarsLayout` pads by 0.
    let pad_x = 0.0;
    let font = TextFont::plain((hf * 0.68).round(), 500);
    // `formatPercent`: empty without a value, so such entries drop out.
    let format = super::tray_text::format_percent;
    let texts: Vec<(String, String)> = if picks.len() == 1 {
        let p = &picks[0];
        let text = [p.percent, p.secondary_percent]
            .into_iter()
            .flatten()
            .map(|v| format(Some(v)))
            .collect::<Vec<_>>()
            .join(separator);
        vec![(p.selection.provider.provider.trim().to_lowercase(), text)]
    } else {
        picks.iter().map(|p| (p.selection.provider.provider.trim().to_lowercase(), format(p.percent))).collect()
    };
    let entries: Vec<(String, String, bool, f32)> = texts
        .into_iter()
        .filter(|(_, t)| !t.is_empty())
        .map(|(id, text)| {
            let image = has_mark(&id);
            let w = measure(&text, &font).ceil() + if image { icon_size + gap } else { 0.0 };
            (id, text, image, w)
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    let sep_w = measure(separator, &font).ceil();
    let width = (pad_x * 2.0 + entries.iter().map(|e| e.3).sum::<f32>() + sep_w * (entries.len() as f32 - 1.0)).ceil();
    let mut canvas = Pixmap::new(width.max(1.0) as u32, height)?;
    let mut x = pad_x;
    let y = hf / 2.0 + 1.0;
    for (index, (id, text, image, _)) in entries.iter().enumerate() {
        if *image {
            paint_mark(&mut canvas, id, x, layout.icon_y as f32, icon_size, options.mark);
            x += icon_size + gap;
        }
        draw_text(&mut canvas, text, x, y, Align::Left, &font, colors.text);
        x += measure(text, &font).ceil();
        if index < entries.len() - 1 {
            draw_text(&mut canvas, separator, x, y, Align::Left, &font, colors.text);
            x += sep_w;
        }
    }
    Some(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::tray_layout::{Resolved, TextRow};

    #[::core::prelude::v1::test]
    fn text_measures_and_draws() {
        let font = TextFont::plain(32.0, 500);
        let narrow = measure("1", &font);
        let wide = measure("1 tok/s", &font);
        assert!(narrow > 5.0 && wide > narrow * 3.0, "{narrow} {wide}");
        // Condensed text is 86% as wide.
        let condensed = measure("1 tok/s", &TextFont::for_style("condensed", 32.0, 500));
        assert!((condensed - wide * 0.86).abs() < 0.5);
        let mut pixmap = Pixmap::new(200, 48).unwrap();
        draw_text(&mut pixmap, "42", 2.0, 25.0, Align::Left, &font, (255, 255, 255, 1.0));
        assert!(pixmap.pixels().iter().any(|p| p.alpha() > 200));
    }

    // trayTypography.js horizontalScale: condensed runs are 86% as wide.
    #[::core::prelude::v1::test]
    fn styled_run_images_keep_the_condensed_width() {
        let normal =
            text_pixmap("$1,502.72", &TextFont::for_style("normal", 12.0, 500), (255, 255, 255, 1.0), 2.0, 16.0)
                .unwrap();
        let condensed =
            text_pixmap("$1,502.72", &TextFont::for_style("condensed", 12.0, 500), (255, 255, 255, 1.0), 2.0, 16.0)
                .unwrap();
        let ratio = (condensed.width() - 2) as f32 / (normal.width() - 2) as f32;
        assert!((ratio - 0.86).abs() < 0.03, "{ratio}");
        assert!(condensed.pixels().iter().any(|p| p.alpha() > 200));
    }

    #[::core::prelude::v1::test]
    fn custom_layout_composes_segments() {
        let items = vec![
            Resolved::Icon { provider: "app".into() },
            Resolved::Text {
                font_style: "normal".into(),
                text: "42 tok/s".into(),
                available: true,
                metric: "liveTokenRate".into(),
            },
            Resolved::Spacer { variant: "dot".into(), size: "regular".into() },
            Resolved::Stack {
                icon: "none".into(),
                font_style: "compactMono".into(),
                alignment: "left".into(),
                rows: vec![
                    TextRow { available: true, text: "64%".into(), provider: String::new() },
                    TextRow { available: false, text: "--".into(), provider: String::new() },
                ],
            },
        ];
        let pixmap = render_custom_layout(&items, 48, &TrayColors::default(), &ComposeOptions::default()).unwrap();
        assert_eq!(pixmap.height(), 48);
        // Icon (48) + text + dot + stack, with 1px gaps.
        assert!(pixmap.width() > 48 + 60, "{}", pixmap.width());
    }
}
