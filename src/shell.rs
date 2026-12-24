//! Shell-wide display behaviours shared by the main window's views:
//!
//! - compact detail numbers + click-for-exact (`renderer/detailTokenDisplay.js`),
//! - row number motion (`renderer/rowNumberMotion.js` over
//!   `tokenNumberAnimation.js`, drawn by [`crate::notch::number_roll`]),
//! - the hover marquee for overflowing labels (`renderer/overflowText.js`),
//! - bar entry motion (`renderTrends`' `.trend-bar` grow-in),
//! - the custom background image (`electron/backgroundImage.js` +
//!   `.shell.has-custom-background::before`).
//!
//! Every animation here is gated by [`crate::theme::reduce_motion`].

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::notch::number_roll::{self, Rolls};

// ------------------------------------------------------------ detail tokens

/// `detailTokensUseCompactUnits` (mirrored from the settings each frame).
static DETAIL_COMPACT: AtomicBool = AtomicBool::new(false);
/// `transientExact`: lives only in memory, so a restart returns to the
/// persisted compact setting.
static TRANSIENT_EXACT: AtomicBool = AtomicBool::new(false);

pub fn set_detail_compact_enabled(on: bool) {
    DETAIL_COMPACT.store(on, Ordering::Relaxed);
}

/// `isDetailCompactEnabled()`
pub fn detail_compact_enabled() -> bool {
    DETAIL_COMPACT.load(Ordering::Relaxed)
}

/// `isCompactActive()`
pub fn detail_compact_active() -> bool {
    detail_compact_enabled() && !TRANSIENT_EXACT.load(Ordering::Relaxed)
}

/// `toggleTransientExact()`
pub fn toggle_transient_exact() -> bool {
    !TRANSIENT_EXACT.fetch_xor(true, Ordering::Relaxed)
}

/// `formatDetailTokens(value)`: exact (`1,234,567`) or compact units
/// (`1.2M` / `123.5万`) with the effective unit system and locale.
pub fn detail_tokens(value: u64) -> String {
    if !detail_compact_active() {
        return tm_core::format::number(value);
    }
    let (units, locale) = tm_core::compact::active();
    tm_core::compact::format_tokens(value as f64, units, &locale)
}

/// `decorateDetailTokenElement`: while compact units are enabled the number
/// is a button that flips every detail number between compact and exact
/// (`detail-token-toggle`, with the hint as its tooltip).
pub fn detail_token_toggle<E>(el: E, id: impl Into<ElementId>) -> AnyElement
where
    E: ParentElement + Styled + IntoElement + 'static,
{
    if !detail_compact_enabled() {
        return el.into_any_element();
    }
    let hint = if detail_compact_active() { "detail.tokens.clickForExact" } else { "detail.tokens.clickForCompact" };
    let hint: SharedString = crate::i18n::t(hint);
    div()
        .id(id)
        .cursor_pointer()
        .tooltip(move |_, cx| {
            let hint = hint.clone();
            cx.new(|_| HintTooltip(hint)).into()
        })
        .on_click(|_, window, cx| {
            cx.stop_propagation();
            toggle_transient_exact();
            // `refreshDetailTokenViews`: settle rolls, re-render.
            ROW_ROLLS.with(|r| *r.borrow_mut() = Rolls::default());
            window.refresh();
        })
        .child(el)
        .into_any_element()
}

/// The native-style `title` tooltip.
struct HintTooltip(SharedString);

impl Render for HintTooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(6.))
            .py(px(3.))
            .rounded(px(5.))
            .border_1()
            .border_color(crate::theme::line())
            .bg(crate::theme::alpha(crate::theme::glass_rgb(), 0.96))
            .text_size(px(11.))
            .text_color(crate::theme::text())
            .child(self.0.clone())
    }
}

// ------------------------------------------------------------ row numbers

thread_local! {
    /// `rowCounters`: per-row reading state, keyed by the row's number key.
    static ROW_ROLLS: RefCell<Rolls> = RefCell::new(Rolls::default());
    /// `tokenNumberAnimation` (`roll` | `count`).
    static NUMBER_MODE: RefCell<&'static str> = const { RefCell::new("roll") };
}

/// `rowCounters.animate`'s default counter duration.
pub const ROW_COUNT_MS: f64 = 420.0;

pub fn set_number_mode(value: &str) {
    let mode = number_roll::normalize(Some(value));
    NUMBER_MODE.with(|m| *m.borrow_mut() = mode);
}

pub fn number_mode() -> &'static str {
    NUMBER_MODE.with(|m| *m.borrow())
}

/// Start a main-window frame (readings not drawn again are dropped at
/// [`end_rows_frame`]).
pub fn begin_rows_frame() {
    ROW_ROLLS.with(|r| r.borrow_mut().begin_frame());
}

/// End the frame; keeps frames coming while any row number still moves.
pub fn end_rows_frame(window: &mut Window) {
    let animating = ROW_ROLLS.with(|r| {
        let mut r = r.borrow_mut();
        r.end_frame();
        r.animating()
    });
    if animating || take_frame_request() {
        window.request_animation_frame();
    }
}

/// A reading drawn through the shared rolls: `count_ms` is the counter
/// duration (`animateNumber`'s 1000ms for the total, 420ms for rows).
pub fn rolled_number(
    key: &str,
    text: &str,
    value: Option<f64>,
    count_ms: f64,
    size: Pixels,
    format: &dyn Fn(f64) -> String,
) -> AnyElement {
    let animate = !crate::theme::reduce_motion();
    let mode = number_mode();
    let reading = ROW_ROLLS.with(|r| r.borrow_mut().reading(key, text, value, mode, count_ms, animate, format));
    number_roll::render(reading, f32::from(size))
}

/// A row number (`metrics.textContent = formatDetailTokens(value)`) that
/// rolls or counts to its new value (`rowCounters.animate`), at `size`.
pub fn row_number(key: &str, value: u64, size: Pixels) -> AnyElement {
    let text = detail_tokens(value);
    let animate = !crate::theme::reduce_motion();
    let mode = number_mode();
    let reading = ROW_ROLLS.with(|r| {
        r.borrow_mut().reading(key, &text, Some(value as f64), mode, ROW_COUNT_MS, animate, &|v| {
            detail_tokens(v.max(0.0).round() as u64)
        })
    });
    number_roll::render(reading, f32::from(size))
}

// ------------------------------------------------------------ marquee

/// `overflowText`'s hover delay before the label starts moving.
const MARQUEE_DELAY_MS: u64 = 240;

#[derive(Default, Clone, Copy)]
struct MarqueeState {
    hovered_at: Option<Instant>,
    outer: f32,
    inner: f32,
}

thread_local! {
    static MARQUEES: RefCell<std::collections::HashMap<SharedString, MarqueeState>> = RefCell::new(Default::default());
}

fn marquee_update(key: &SharedString, f: impl FnOnce(&mut MarqueeState)) {
    MARQUEES.with(|m| {
        let mut m = m.borrow_mut();
        if m.len() > 512 {
            m.retain(|_, s| s.hovered_at.is_some());
        }
        f(m.entry(key.clone()).or_default())
    });
}

/// `.has-overflow-fade`'s mask width.
const FADE_PX: f32 = 24.;
/// The fade is drawn as this many clipped copies of the label, each one
/// step more transparent (`mask-image: linear-gradient(to right, #000
/// calc(100% - 24px), transparent)` without knowing the background).
const FADE_STEPS: usize = 8;

/// `bindHoverMarquee(element)` (upstream `overflowText.js`, enabled in the
/// Sessions view, session detail and Home's session rows): a single-line
/// label clipped at its box (`text-overflow: clip`) whose overflowing end
/// fades out over 24px; hovering slides it left to its end after 240ms at
/// a readable 100 px/s (`duration = max(240, distance * 10)`), and leaving
/// puts it back. Reduce Motion keeps it still (the fade stays).
pub fn marquee(key: impl Into<SharedString>, text: impl Into<SharedString>) -> Stateful<Div> {
    let key: SharedString = key.into();
    let text: SharedString = text.into();
    let state = MARQUEES.with(|m| m.borrow().get(&key).copied().unwrap_or_default());
    let distance = (state.inner - state.outer).max(0.);
    let offset = match state.hovered_at {
        Some(at) if distance > 1. && !crate::theme::reduce_motion() => {
            let elapsed = at.elapsed().as_millis() as f32 - MARQUEE_DELAY_MS as f32;
            let duration = (distance * 10.).max(240.);
            let progress = (elapsed / duration).clamp(0., 1.);
            if progress < 1. {
                request_frame();
            }
            distance * progress
        }
        _ => 0.,
    };
    // `has-overflow-fade`: more text past the right edge.
    let fade = state.outer > FADE_PX && distance - offset > 1.;
    let visible = if fade {
        state.outer - FADE_PX
    } else if state.outer > 0. {
        state.outer
    } else {
        1e6
    };
    let (k1, k2, k3) = (key.clone(), key.clone(), key.clone());
    let copy = |from: f32, width: f32, measure: bool| {
        div().absolute().top_0().left(px(from)).h_full().w(px(width)).overflow_hidden().child(
            div().absolute().top_0().left(px(-offset - from)).whitespace_nowrap().child(text.clone()).when(
                measure,
                |el| {
                    let k3 = k3.clone();
                    el.child(
                        canvas(
                            move |bounds, window, _| {
                                let w = f32::from(bounds.size.width);
                                let mut changed = false;
                                marquee_update(&k3, |s| {
                                    changed = (s.inner - w).abs() > 0.5;
                                    s.inner = w;
                                });
                                if changed {
                                    window.request_animation_frame();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                },
            ),
        )
    };
    let step = FADE_PX / FADE_STEPS as f32;
    div()
        .id(ElementId::Name(format!("marquee-{key}").into()))
        .relative()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .on_hover(move |hovered, window, _| {
            marquee_update(&k1, |s| s.hovered_at = hovered.then(Instant::now));
            window.refresh();
        })
        .child(
            canvas(
                move |bounds, window, _| {
                    let w = f32::from(bounds.size.width);
                    let mut changed = false;
                    marquee_update(&k2, |s| {
                        changed = (s.outer - w).abs() > 0.5;
                        s.outer = w;
                    });
                    if changed {
                        window.request_animation_frame();
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_full(),
        )
        // An invisible in-flow copy gives the label its natural size (so it
        // shrinks like a truncated label) and its line height.
        .child(div().opacity(0.).child(text.clone()))
        .child(copy(0., visible, true))
        .children((0..FADE_STEPS).filter(|_| fade).map(|i| {
            let opacity = 1. - (i as f32 + 0.5) / FADE_STEPS as f32;
            copy(visible + i as f32 * step, step, false).opacity(opacity)
        }))
}

// ------------------------------------------------------------ bar entry

thread_local! {
    /// A view asked for another frame while rendering (the shell's render
    /// turns it into `window.request_animation_frame()`).
    static FRAME_REQUESTED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn request_frame() {
    FRAME_REQUESTED.with(|f| f.set(true));
}

pub fn take_frame_request() -> bool {
    FRAME_REQUESTED.with(|f| f.replace(false))
}

/// `animateTrendBarsFrom`'s bar motion: 420ms, `cubic-bezier(0.22, 1, 0.36,
/// 1)`, after `delay_ms`. Returns the eased progress (1 when settled or with
/// Reduce Motion) and asks for frames while moving.
pub fn bar_progress(started: Instant, delay_ms: f32, duration_ms: f32) -> f32 {
    if crate::theme::reduce_motion() {
        return 1.;
    }
    let elapsed = started.elapsed().as_secs_f32() * 1000. - delay_ms;
    let t = (elapsed / duration_ms).clamp(0., 1.);
    if t < 1. {
        request_frame();
    }
    cubic_bezier(0.22, 1.0, 0.36, 1.0, t)
}

/// CSS `cubic-bezier(x1, y1, x2, y2)` at `t` (Newton on x, then y).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let bez = |a: f32, b: f32, s: f32| 3. * a * s * (1. - s).powi(2) + 3. * b * s * s * (1. - s) + s * s * s;
    let mut s = t;
    for _ in 0..12 {
        let x = bez(x1, x2, s) - t;
        let dx = 3. * x1 * (1. - s).powi(2) + 6. * (x2 - x1) * s * (1. - s) + 3. * (1. - x2) * s * s;
        if dx.abs() < 1e-6 {
            break;
        }
        s = (s - x / dx).clamp(0., 1.);
    }
    bez(y1, y2, s)
}

// ------------------------------------------------------------ background image

/// The rewrite's copy of upstream `background-image.png` (never upstream's file).
pub const BACKGROUND_FILE: &str = "rs-background-image";
/// `MAX_SOURCE_BYTES` / `MAX_SAVED_BYTES`
const MAX_SOURCE_BYTES: u64 = 12 * 1024 * 1024;
const MAX_SAVED_BYTES: u64 = 8 * 1024 * 1024;

/// `backgroundImagePath(userDataPath)`
pub fn background_image_path() -> Option<PathBuf> {
    crate::settings::shared_data_dir().map(|d| d.join(BACKGROUND_FILE))
}

fn sniff_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some(ImageFormat::Jpeg)
    } else if bytes.starts_with(b"GIF8") {
        Some(ImageFormat::Gif)
    } else if bytes.len() > 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some(ImageFormat::Webp)
    } else if bytes.starts_with(b"BM") {
        Some(ImageFormat::Bmp)
    } else {
        None
    }
}

/// `readRegularImage`: a regular, non-empty file within `limit`.
fn read_regular(path: &std::path::Path, limit: u64) -> std::io::Result<Vec<u8>> {
    let meta = std::fs::symlink_metadata(path)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > limit {
        return Err(std::io::Error::other("Image file is too large or invalid"));
    }
    std::fs::read(path)
}

/// `MAX_EDGE`: imports are scaled to fit 2000×2000.
const MAX_EDGE: u32 = 2000;

/// `nativeImage.createFromBuffer` → `resize` (fit `MAX_EDGE`) → `toPNG()`.
pub fn convert_background_image(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    let image = image::load_from_memory(bytes).map_err(|_| std::io::Error::other("Image format is not supported"))?;
    let (width, height) = (image.width(), image.height());
    if width == 0 || height == 0 {
        return Err(std::io::Error::other("Image dimensions are invalid"));
    }
    let image = if width > MAX_EDGE || height > MAX_EDGE {
        let scale = (MAX_EDGE as f64 / width as f64).min(MAX_EDGE as f64 / height as f64);
        let (w, h) = (((width as f64 * scale).round() as u32).max(1), ((height as f64 * scale).round() as u32).max(1));
        image.resize_exact(w, h, image::imageops::FilterType::Triangle)
    } else {
        image
    };
    let mut png = Vec::new();
    image
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    if png.is_empty() || png.len() as u64 > MAX_SAVED_BYTES {
        return Err(std::io::Error::other("Image is too large after conversion"));
    }
    Ok(png)
}

/// `importBackgroundImage(sourcePath)`: read (≤ 12 MB), decode, fit
/// 2000px, store as PNG atomically beside the other `rs-*` files
/// (Settings → Appearance → Choose image…).
pub fn import_background_image(source: &std::path::Path) -> std::io::Result<()> {
    let bytes = read_regular(source, MAX_SOURCE_BYTES)?;
    let png = convert_background_image(&bytes)?;
    let destination = background_image_path().ok_or_else(|| std::io::Error::other("no data directory"))?;
    let temporary = destination.with_file_name(format!(".{BACKGROUND_FILE}-{}", std::process::id()));
    std::fs::write(&temporary, &png)?;
    let result = std::fs::rename(&temporary, &destination);
    let _ = std::fs::remove_file(&temporary);
    invalidate_background_image();
    result
}

/// `clearBackgroundImage()`
pub fn clear_background_image() -> std::io::Result<()> {
    if let Some(path) = background_image_path() {
        match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    invalidate_background_image();
    Ok(())
}

/// The decoded background image and the file mtime it came from.
type LoadedBackground = (Option<std::time::SystemTime>, Option<Arc<Image>>);

thread_local! {
    /// `loadBackgroundImage()`: the decoded image keyed by file mtime.
    static BACKGROUND: RefCell<Option<LoadedBackground>> = const { RefCell::new(None) };
    static BACKGROUND_CHECKED: RefCell<Option<Instant>> = const { RefCell::new(None) };
}

/// Re-read the saved image on the next frame (call on the UI thread: the
/// decoded image is cached per thread).
pub fn invalidate_background_image() {
    BACKGROUND_CHECKED.with(|c| *c.borrow_mut() = None);
}

/// The saved image, re-read when the file changes (checked every 2s).
pub fn background_image() -> Option<Arc<Image>> {
    let due = BACKGROUND_CHECKED.with(|c| c.borrow().is_none_or(|at| at.elapsed() > Duration::from_secs(2)));
    if due {
        BACKGROUND_CHECKED.with(|c| *c.borrow_mut() = Some(Instant::now()));
        let path = background_image_path();
        let mtime = path.as_ref().and_then(|p| std::fs::metadata(p).ok()).and_then(|m| m.modified().ok());
        let stale = BACKGROUND.with(|b| b.borrow().as_ref().is_none_or(|(at, _)| *at != mtime));
        if stale {
            let image = path
                .filter(|_| mtime.is_some())
                .and_then(|p| read_regular(&p, MAX_SAVED_BYTES).ok())
                .and_then(|bytes| sniff_format(&bytes).map(|f| Arc::new(Image::from_bytes(f, bytes))));
            BACKGROUND.with(|b| *b.borrow_mut() = Some((mtime, image)));
        }
    }
    BACKGROUND.with(|b| b.borrow().as_ref().and_then(|(_, i)| i.clone()))
}

/// `backgroundImageActive` / `backgroundImageError` for the Settings row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundState {
    None,
    Active,
    /// A saved file that could not be read or decoded.
    Error,
}

/// The saved image's state (`syncBackgroundImageStatus`).
pub fn background_image_state() -> BackgroundState {
    if background_image().is_some() {
        return BackgroundState::Active;
    }
    let saved = BACKGROUND.with(|b| b.borrow().as_ref().is_some_and(|(at, _)| at.is_some()));
    if saved { BackgroundState::Error } else { BackgroundState::None }
}

/// The background image extensions the picker accepts (`filters`).
pub fn is_background_image_path(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| ["png", "jpg", "jpeg"].contains(&e.to_ascii_lowercase().as_str()))
}

/// `.shell.has-custom-background::before`: the image is its own layer over
/// the glass (`background-size: cover`, an 18% glass wash, the
/// `backgroundImageOpacity` alpha); hidden under Reduce Transparency.
pub fn background_layer(opacity: f64, glass_rgb: u32, radius: Pixels) -> Option<AnyElement> {
    let image = background_image()?;
    // Hidden under Reduce Transparency and over an opaque material
    // (`backgroundImageAccessibilityHidden`).
    let material = crate::settings::appearance::native_material();
    if crate::notch::blur::reduce_transparency()
        || material.reduced_transparency
        || material.kind == crate::native::glass::MaterialType::Opaque
    {
        return None;
    }
    let alpha = (opacity.clamp(0.0, 100.0) / 100.0) as f32;
    Some(
        div()
            .absolute()
            .inset_0()
            .rounded(radius)
            .overflow_hidden()
            .opacity(alpha)
            .child(img(ImageSource::Image(image)).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
            .child(div().absolute().inset_0().bg(crate::theme::alpha(glass_rgb, 0.18)))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn detail_tokens_compact_and_exact() {
        set_detail_compact_enabled(false);
        assert_eq!(detail_tokens(1_234_567), "1,234,567");
        set_detail_compact_enabled(true);
        tm_core::compact::set_active(tm_core::compact::Units::Western, "en");
        assert_eq!(detail_tokens(1_234_567), "1.2M");
        toggle_transient_exact();
        assert_eq!(detail_tokens(1_234_567), "1,234,567");
        toggle_transient_exact();
        set_detail_compact_enabled(false);
    }

    #[::core::prelude::v1::test]
    fn easing_ends() {
        let e = |t| cubic_bezier(0.22, 1.0, 0.36, 1.0, t);
        assert!(e(0.0).abs() < 1e-3);
        assert!((e(1.0) - 1.0).abs() < 1e-3);
        assert!(e(0.3) > 0.6, "fast start");
    }

    #[::core::prelude::v1::test]
    fn background_is_capped_at_2000px() {
        let big = image::DynamicImage::new_rgb8(4000, 1000);
        let mut bytes = Vec::new();
        big.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
        let png = convert_background_image(&bytes).unwrap();
        let back = image::load_from_memory(&png).unwrap();
        assert_eq!((back.width(), back.height()), (2000, 500));
        assert!(convert_background_image(b"not an image").is_err());
    }

    #[::core::prelude::v1::test]
    fn picker_extensions() {
        assert!(is_background_image_path(std::path::Path::new("/a/b.PNG")));
        assert!(is_background_image_path(std::path::Path::new("x.jpeg")));
        assert!(!is_background_image_path(std::path::Path::new("x.gif")));
    }

    #[::core::prelude::v1::test]
    fn sniffs_formats() {
        assert!(matches!(sniff_format(b"\x89PNG\r\n\x1a\nxx"), Some(ImageFormat::Png)));
        assert!(sniff_format(b"hello").is_none());
    }
}
