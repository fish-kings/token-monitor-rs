//! Generated tray images (upstream `renderer/trayBars.js`, the bars /
//! provider-mark painters in `renderer/app.js` — `renderBarsIcon`,
//! `renderAllSessionsIcon`, `paintProviderImage`, `providerImageToPngDataUrl`
//! — and `trayProviderIcons.js`'s optical and badge layouts).
//!
//! Images are composed at upstream's 44px source height; the platform layer
//! shows them at the menu bar's 20pt (`DARWIN_TRAY_ICON_HEIGHT`).

use tiny_skia::{
    Color, FillRule, LineCap, LineJoin, Paint, PathBuilder, Pixmap, PremultipliedColorU8, Rect, Stroke, Transform,
};

use super::tray_text::{ConfiguredPick, Selection};

/// The renderer's source height for every tray bitmap.
pub const SOURCE_HEIGHT: u32 = 44;
/// `TRAY_PROVIDER_OPTICAL_RATIO`
const OPTICAL_RATIO: f32 = 0.78;
/// `TRAY_INK_ON_LIGHT_SURFACE` (macOS template images re-ink it).
const TRACK: Rgba = (0, 0, 0, 0.32);
const FILL: Rgba = (0, 0, 0, 1.0);

/// A canvas colour: rgb and alpha (0–1).
pub type Rgba = (u8, u8, u8, f32);

/// The `track` / `fill` / `text` colours a generated image is drawn in.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrayColors {
    pub track: Rgba,
    pub fill: Rgba,
    pub text: Rgba,
}

impl Default for TrayColors {
    fn default() -> Self {
        TrayColors { track: TRACK, fill: FILL, text: FILL }
    }
}

/// How a provider mark is painted (`drawProviderImage`'s `contrastHalo` and
/// `templateColor`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct MarkStyle {
    /// Re-ink the mark (`templateColor`); `None` keeps the artwork's colours.
    pub ink: Option<Rgba>,
    /// The halo's shadow colour (`providerContrastHalo`).
    pub halo: Option<Rgba>,
}

/// The bundled menu-bar mark (`assets/icons/tray-token-monitor.png`).
pub const APP_TRAY_PNG: &[u8] = include_bytes!("../../assets/tray/tray-token-monitor.png");

/// `trayBarFillWidth(percent, trackWidth)`
pub fn bar_fill_width(percent: Option<f64>, track_width: f64) -> Option<u32> {
    let p = percent.filter(|p| p.is_finite())?;
    let width = track_width.round().max(0.0);
    if width <= 0.0 {
        return None;
    }
    let clamped = p.clamp(0.0, 100.0);
    if clamped <= 0.0 {
        return Some(0);
    }
    Some(width.min((width * clamped / 100.0).round().max(1.0)) as u32)
}

/// `trayBarsLayout(height, { contentOnly })`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarsLayout {
    pub width: u32,
    pub height: u32,
    pub icon_size: u32,
    pub icon_y: u32,
    pub bars_x: u32,
    pub bars_width: u32,
    pub bar_height: u32,
    pub bar_gap: u32,
    pub bars_start_y: u32,
    pub radius: f32,
}

fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

pub fn bars_layout(height: u32, content_only: bool) -> BarsLayout {
    let h = height.max(16) as f64;
    let full_width = js_round(h * 2.06);
    let icon_size = if content_only { 0.0 } else { js_round(h) };
    let icon_y = if content_only { 0.0 } else { js_round((h - icon_size) / 2.0) };
    let inner_gap = js_round(h * 0.14);
    let full_bars_x = js_round(h) + inner_gap;
    let bars_width = (full_width - full_bars_x).max(1.0);
    let bar_height = js_round(h * 0.24);
    let bar_gap = js_round(h * 0.13);
    let bars_start_y = js_round((h - (bar_height * 2.0 + bar_gap)) / 2.0);
    BarsLayout {
        width: if content_only { bars_width } else { full_width } as u32,
        height: h as u32,
        icon_size: icon_size as u32,
        icon_y: icon_y as u32,
        bars_x: if content_only { 0.0 } else { full_bars_x } as u32,
        bars_width: bars_width as u32,
        bar_height: bar_height as u32,
        bar_gap: bar_gap as u32,
        bars_start_y: bars_start_y as u32,
        radius: bar_height as f32 / 2.0,
    }
}

pub(crate) fn paint(rgba: (u8, u8, u8, f32)) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color(Color::from_rgba8(rgba.0, rgba.1, rgba.2, (rgba.3 * 255.0).round() as u8));
    p.anti_alias = true;
    p
}

pub(crate) fn rounded_rect(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0);
    let k = 0.552_284_8 * r;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// One bar in `track` / `fill` colours, `percent` already mode-adjusted
/// (`drawBar` in `renderBarsIcon` / `renderCustomTrayItemCanvas`).
pub fn draw_bar_colored(
    pixmap: &mut Pixmap,
    layout: &BarsLayout,
    y: u32,
    percent: Option<f64>,
    track: Rgba,
    fill: Rgba,
) {
    let (x, w, h) = (layout.bars_x as f32, layout.bars_width as f32, layout.bar_height as f32);
    let Some(track_path) = rounded_rect(x, y as f32, w, h, layout.radius) else { return };
    pixmap.fill_path(&track_path, &paint(track), FillRule::Winding, Transform::identity(), None);
    let Some(fill_w) = bar_fill_width(percent, w as f64).filter(|w| *w > 0) else { return };
    let Some(mut mask) = tiny_skia::Mask::new(pixmap.width(), pixmap.height()) else { return };
    mask.fill_path(&track_path, FillRule::Winding, true, Transform::identity());
    if let Some(rect) = Rect::from_xywh(x, y as f32, fill_w as f32, h) {
        pixmap.fill_rect(rect, &paint(fill), Transform::identity(), Some(&mask));
    }
}

/// The provider's tray artwork file (`trayProviderIconSources` /
/// `vendorPresentation.trayIconFile`).
pub fn tray_icon_file(id: &str) -> String {
    match id {
        "claude" => "tray-claude".into(),
        "codex" | "chatgpt" => "tray-codex".into(),
        "claude-brand" => "claude".into(),
        _ => match tm_core::catalog::client(id) {
            Some(vendor) => vendor.icon.to_string(),
            None => crate::views::limits::provider_icon(id).to_string(),
        },
    }
}

fn load_svg(id: &str) -> Option<resvg::usvg::Tree> {
    use gpui_kit::AssetSource;
    let path = format!("icons/brands/{}.svg", tray_icon_file(id));
    let data = crate::assets::Assets.load(&path).ok().flatten()?;
    resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()
}

/// Alpha bounds of a pixmap (`providerImageOpticalSample`, threshold 12).
fn opaque_bounds(pixmap: &Pixmap) -> Option<(u32, u32, u32, u32)> {
    let (w, h) = (pixmap.width(), pixmap.height());
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0, 0);
    let mut any = false;
    for (i, px) in pixmap.pixels().iter().enumerate() {
        if px.alpha() <= 12 {
            continue;
        }
        let (x, y) = (i as u32 % w, i as u32 / w);
        any = true;
        min_x = min_x.min(x);
        min_y = min_y.min(y);
        max_x = max_x.max(x);
        max_y = max_y.max(y);
    }
    any.then_some((min_x, min_y, max_x - min_x + 1, max_y - min_y + 1))
}

/// Re-ink every pixel to `ink`, keeping coverage (`source-in` with the
/// template colour).
fn reink(pixmap: &mut Pixmap, ink: (u8, u8, u8)) {
    for px in pixmap.pixels_mut() {
        let a = px.alpha();
        let scale = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
        *px = PremultipliedColorU8::from_rgba(scale(ink.0), scale(ink.1), scale(ink.2), a).unwrap_or(*px);
    }
}

/// The mark rendered into a 128px sample: a provider's SVG, or the bundled
/// app mark for `app` (`sources.app = tray-token-monitor.png`).
fn mark_sample(id: &str) -> Option<Pixmap> {
    const SAMPLE: u32 = 128;
    let mut sample = Pixmap::new(SAMPLE, SAMPLE)?;
    if id == "app" {
        let png = Pixmap::decode_png(APP_TRAY_PNG).ok()?;
        let scale = SAMPLE as f32 / png.width().max(png.height()) as f32;
        let dx = (SAMPLE as f32 - png.width() as f32 * scale) / 2.0;
        let dy = (SAMPLE as f32 - png.height() as f32 * scale) / 2.0;
        let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        sample.draw_pixmap(0, 0, png.as_ref(), &paint, Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), None);
        return Some(sample);
    }
    let tree = load_svg(id)?;
    let tsize = tree.size();
    let scale = SAMPLE as f32 / tsize.width().max(tsize.height());
    let dx = (SAMPLE as f32 - tsize.width() * scale) / 2.0;
    let dy = (SAMPLE as f32 - tsize.height() * scale) / 2.0;
    resvg::render(&tree, Transform::from_row(scale, 0.0, 0.0, scale, dx, dy), &mut sample.as_mut());
    Some(sample)
}

/// Whether a mark exists for `id` (`trayProviderImages[id]`).
pub fn has_mark(id: &str) -> bool {
    !id.is_empty() && (id == "app" || load_svg(id).is_some())
}

/// `paintProviderImage`: the mark's drawn pixels fitted into `size` at the
/// optical ratio (Claude's wide mark keeps the full box), at (`x`, `y`).
/// `template` re-inks it black for a template image.
fn paint_provider(target: &mut Pixmap, id: &str, x: f32, y: f32, size: f32, template: bool) -> bool {
    let ink = template.then_some(FILL);
    paint_mark(target, id, x, y, size, MarkStyle { ink, halo: None })
}

/// `paintProviderImage` into a fresh pixmap the size of `target`.
fn painted_mark(target: &Pixmap, id: &str, x: f32, y: f32, size: f32, ink: Option<Rgba>) -> Option<Pixmap> {
    let mut sample = mark_sample(id)?;
    let (bx, by, bw, bh) = opaque_bounds(&sample)?;
    if let Some(ink) = ink {
        reink(&mut sample, (ink.0, ink.1, ink.2));
        if ink.3 < 1.0 {
            for px in sample.pixels_mut() {
                let f = |c: u8| (c as f32 * ink.3).round() as u8;
                *px = PremultipliedColorU8::from_rgba(f(px.red()), f(px.green()), f(px.blue()), f(px.alpha()))
                    .unwrap_or(*px);
            }
        }
    }
    // `trayProviderOpticalLayout`
    let ratio = if id == "claude" { 1.0 } else { OPTICAL_RATIO };
    let s = size * ratio / bw.max(bh) as f32;
    let (draw_w, draw_h) = (bw as f32 * s, bh as f32 * s);
    let ox = x + (size - draw_w) / 2.0 - bx as f32 * s;
    let oy = y + (size - draw_h) / 2.0 - by as f32 * s;
    let mut out = Pixmap::new(target.width(), target.height())?;
    let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, sample.as_ref(), &paint, Transform::from_row(s, 0.0, 0.0, s, ox, oy), None);
    Some(out)
}

/// `drawProviderImage(ctx, image, x, y, size, contrastHalo, templateColor)`:
/// with a halo the mark is first painted under a blurred shadow
/// (`shadowBlur = max(2, round(size * 0.1))`), then painted again.
pub fn paint_mark(target: &mut Pixmap, id: &str, x: f32, y: f32, size: f32, style: MarkStyle) -> bool {
    let Some(mark) = painted_mark(target, id, x, y, size, style.ink) else { return false };
    let paint = tiny_skia::PixmapPaint::default();
    if let Some(halo) = style.halo {
        let blur = 2f32.max((size * 0.1).round());
        if let Some(shadow) = shadow_of(&mark, halo, blur / 2.0) {
            target.draw_pixmap(0, 0, shadow.as_ref(), &paint, Transform::identity(), None);
        }
        target.draw_pixmap(0, 0, mark.as_ref(), &paint, Transform::identity(), None);
    }
    target.draw_pixmap(0, 0, mark.as_ref(), &paint, Transform::identity(), None);
    true
}

/// A canvas shadow: the coverage in `color`, Gaussian-blurred by `sigma`
/// (three box passes).
fn shadow_of(mark: &Pixmap, color: Rgba, sigma: f32) -> Option<Pixmap> {
    let (w, h) = (mark.width() as usize, mark.height() as usize);
    let mut alpha: Vec<f32> = mark.pixels().iter().map(|p| p.alpha() as f32 / 255.0).collect();
    // Box width for three passes (`sqrt(12σ²/n + 1)`).
    let r = (((12.0 * sigma * sigma / 3.0 + 1.0).sqrt() - 1.0) / 2.0).round().max(1.0) as usize;
    let mut tmp = vec![0.0f32; w * h];
    for _ in 0..3 {
        box_blur(&alpha, &mut tmp, w, h, r, true);
        box_blur(&tmp, &mut alpha, w, h, r, false);
    }
    let mut out = Pixmap::new(w as u32, h as u32)?;
    for (px, a) in out.pixels_mut().iter_mut().zip(alpha) {
        let a = (a * color.3).clamp(0.0, 1.0);
        let c = |v: u8| (v as f32 * a).round() as u8;
        *px = PremultipliedColorU8::from_rgba(c(color.0), c(color.1), c(color.2), (a * 255.0).round() as u8)
            .unwrap_or(*px);
    }
    Some(out)
}

fn box_blur(src: &[f32], dst: &mut [f32], w: usize, h: usize, r: usize, horizontal: bool) {
    let (outer, inner) = if horizontal { (h, w) } else { (w, h) };
    let at = |o: usize, i: usize| if horizontal { o * w + i } else { i * w + o };
    let norm = 1.0 / (2 * r + 1) as f32;
    for o in 0..outer {
        let mut sum = 0.0;
        for k in 0..=r.min(inner.saturating_sub(1)) {
            sum += src[at(o, k)];
        }
        for i in 0..inner {
            dst[at(o, i)] = sum * norm;
            if i + r + 1 < inner {
                sum += src[at(o, i + r + 1)];
            }
            if i >= r {
                sum -= src[at(o, i - r)];
            }
        }
    }
}

/// `renderBarsIcon`: the provider mark beside its two bars (primary, then
/// secondary) — `None` without a selection.
pub fn bars_icon(selection: &Selection, show_used: bool) -> Option<Pixmap> {
    let template = MarkStyle { ink: Some(FILL), halo: None };
    bars_icon_with(selection, show_used, SOURCE_HEIGHT, &TrayColors::default(), template)
}

/// `renderBarsIcon(stats, height, picker, colors, options)`.
pub fn bars_icon_with(
    selection: &Selection,
    show_used: bool,
    height: u32,
    colors: &TrayColors,
    mark: MarkStyle,
) -> Option<Pixmap> {
    let layout = bars_layout(height, false);
    let mut pixmap = Pixmap::new(layout.width, layout.height)?;
    let id = selection.provider.provider.trim().to_lowercase();
    paint_mark(&mut pixmap, &id, 0.0, layout.icon_y as f32, layout.icon_size as f32, mark);
    let adjust = |p: Option<f64>| p.map(|p| if show_used { 100.0 - p } else { p });
    draw_bar_colored(
        &mut pixmap,
        &layout,
        layout.bars_start_y,
        adjust(selection.primary_percent),
        colors.track,
        colors.fill,
    );
    let second_y = layout.bars_start_y + layout.bar_height + layout.bar_gap;
    draw_bar_colored(&mut pixmap, &layout, second_y, adjust(selection.secondary_percent), colors.track, colors.fill);
    Some(pixmap)
}

/// `renderAllSessionsIcon`: one tool keeps its canonical pair (with its
/// mark); two tools draw bars only, one lane each.
pub fn all_sessions_icon(picks: &[ConfiguredPick], show_used: bool) -> Option<Pixmap> {
    let template = MarkStyle { ink: Some(FILL), halo: None };
    all_sessions_icon_with(picks, show_used, SOURCE_HEIGHT, &TrayColors::default(), template)
}

/// `renderAllSessionsIcon(stats, height, configOrder, colors, options)`.
pub fn all_sessions_icon_with(
    picks: &[ConfiguredPick],
    show_used: bool,
    height: u32,
    colors: &TrayColors,
    mark: MarkStyle,
) -> Option<Pixmap> {
    match picks {
        [] => None,
        [one] => bars_icon_with(&one.selection, show_used, height, colors, mark),
        [first, second, ..] => {
            let layout = bars_layout(height, true);
            let mut pixmap = Pixmap::new(layout.width, layout.height)?;
            let adjust = |p: Option<f64>| p.map(|p| if show_used { 100.0 - p } else { p });
            draw_bar_colored(
                &mut pixmap,
                &layout,
                layout.bars_start_y,
                adjust(first.remaining),
                colors.track,
                colors.fill,
            );
            let second_y = layout.bars_start_y + layout.bar_height + layout.bar_gap;
            draw_bar_colored(&mut pixmap, &layout, second_y, adjust(second.remaining), colors.track, colors.fill);
            Some(pixmap)
        }
    }
}

/// `providerImageToPngDataUrl(img, 44, showBadge)`: a provider's standalone
/// tray icon — a monochrome template mark, or with `badge` the artwork in
/// colour under the blue Σ badge (`trayProviderBadgeLayout`).
pub fn provider_icon(id: &str, badge: bool) -> Option<Pixmap> {
    let icon_size = SOURCE_HEIGHT;
    let mut pixmap = Pixmap::new(icon_size, icon_size)?;
    let inset = if badge { 1f32.max((icon_size as f32 * 0.07).round()) } else { 0.0 };
    let size = icon_size as f32 - inset * 2.0;
    if !paint_provider(&mut pixmap, id, inset, inset, size, !badge) {
        return None;
    }
    if !badge {
        return Some(pixmap);
    }
    let badge_size = (icon_size as f32 * 0.43).round();
    let border = 2f32.max((icon_size as f32 * 0.045).round());
    let edge = (border / 2.0).ceil();
    let (x, y) = (icon_size as f32 - badge_size - edge, icon_size as f32 - badge_size - edge);
    let rect = rounded_rect(x, y, badge_size, badge_size, (badge_size * 0.28).round())?;
    pixmap.fill_path(&rect, &paint((0x16, 0x88, 0xf8, 1.0)), FillRule::Winding, Transform::identity(), None);
    let white = paint((255, 255, 255, 1.0));
    pixmap.stroke_path(&rect, &white, &Stroke { width: border, ..Default::default() }, Transform::identity(), None);
    // The Σ mark as geometry.
    let (left, right) = (x + badge_size * 0.29, x + badge_size * 0.72);
    let (top, middle, bottom) = (y + badge_size * 0.27, y + badge_size * 0.5, y + badge_size * 0.73);
    let mut pb = PathBuilder::new();
    pb.move_to(right, top);
    pb.line_to(left, top);
    pb.line_to(x + badge_size * 0.56, middle);
    pb.line_to(left, bottom);
    pb.line_to(right, bottom);
    let sigma = pb.finish()?;
    let stroke = Stroke {
        width: 2f32.max(badge_size * 0.13),
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Default::default()
    };
    pixmap.stroke_path(&sigma, &white, &stroke, Transform::identity(), None);
    Some(pixmap)
}

/// PNG bytes for the platform layer.
pub fn png(pixmap: &Pixmap) -> Option<Vec<u8>> {
    pixmap.encode_png().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn layout_matches_upstream_at_44() {
        let l = bars_layout(44, false);
        // width 91, icon 44, bars at 44+6=50, 41 wide, bars 11px, gap 6.
        assert_eq!((l.width, l.icon_size, l.bars_x, l.bars_width), (91, 44, 50, 41));
        assert_eq!((l.bar_height, l.bar_gap, l.bars_start_y), (11, 6, committed_start()));
        let c = bars_layout(44, true);
        assert_eq!((c.width, c.bars_x), (41, 0));
        assert_eq!(bar_fill_width(Some(0.4), 41.0), Some(1));
        assert_eq!(bar_fill_width(Some(0.0), 41.0), Some(0));
        assert_eq!(bar_fill_width(Some(50.0), 41.0), Some(21));
    }

    fn committed_start() -> u32 {
        // round((44 - (11 * 2 + 6)) / 2) = 8
        8
    }

    #[::core::prelude::v1::test]
    fn bars_and_badge_render() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let (selection, _) = super::super::tray_text::pick_worst_limit_provider(&summary.providers, None).unwrap();
        let img = bars_icon(&selection, false).unwrap();
        assert_eq!((img.width(), img.height()), (91, 44));
        // The provider mark drew something in the icon box.
        assert!(img.pixels()[..].iter().any(|p| p.alpha() > 0));
        assert!(provider_icon("claude", true).is_some());
        assert!(png(&img).is_some_and(|b| b.starts_with(b"\x89PNG")));
        // `TM_TRAY_DUMP=<dir>` writes the images for a visual check.
        if let Some(dir) = std::env::var_os("TM_TRAY_DUMP") {
            let dir = std::path::PathBuf::from(dir);
            std::fs::write(dir.join("bars.png"), png(&img).unwrap()).unwrap();
            std::fs::write(dir.join("claude-badge.png"), png(&provider_icon("claude", true).unwrap()).unwrap())
                .unwrap();
            std::fs::write(dir.join("codex.png"), png(&provider_icon("codex", false).unwrap()).unwrap()).unwrap();
        }
    }
}
