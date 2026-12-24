//! The shared native window material (A7.1).
//!
//! Ports upstream `macLiquidGlass.js` (Liquid Glass through AppKit's
//! `NSGlassEffectView`, macOS 26+), `macBackdropMode.js` (mode
//! normalisation and tint rules), `nativeMaterialVisibility.js` (the
//! per-window choice between Liquid Glass, the classic HUD vibrancy, opaque
//! and transparent), `edgeDock/macVibrancyMask.js` + `edgeDock/mask.js`
//! (clipping the vibrancy to a sculpted silhouette) and, behind
//! `cfg(windows)`, `windowsBackdrop.js` + `windowsBackdropMode.js` +
//! `renderer/windowsGlass.js` (Mica / Mica Alt / Acrylic through DWM, the
//! experimental Accent blur, and the release-based Acrylic fallback).
//!
//! The classic vibrancy reproduces what Electron's `setVibrancy('hud')`
//! builds (`native_window_mac.mm`): one `NSVisualEffectView` below the
//! content view, behind-window blending, the active state
//! (`visualEffectState: 'active'`), and on a frameless titled window the
//! 9pt rounded mask of `UpdateVibrancyRadii`.

use serde_json::Value;

use crate::edge_dock::shapes::{Cmd, to_polygons};

// ------------------------------------------------------------------ modes

pub const MAC_BACKDROP_LIQUID_GLASS: &str = "liquid-glass";
pub const MAC_BACKDROP_LIQUID_GLASS_CLEAR: &str = "liquid-glass-clear";
pub const MAC_BACKDROP_VIBRANCY: &str = "vibrancy";

/// `normalizeMacBackdropMode`: the classic vibrancy unless a Liquid Glass style.
pub fn normalize_mac_backdrop_mode(value: Option<&str>) -> &'static str {
    match value {
        Some(MAC_BACKDROP_LIQUID_GLASS) => MAC_BACKDROP_LIQUID_GLASS,
        Some(MAC_BACKDROP_LIQUID_GLASS_CLEAR) => MAC_BACKDROP_LIQUID_GLASS_CLEAR,
        _ => MAC_BACKDROP_VIBRANCY,
    }
}

/// `isLiquidGlassBackdrop`
pub fn is_liquid_glass_backdrop(value: &str) -> bool {
    value == MAC_BACKDROP_LIQUID_GLASS || value == MAC_BACKDROP_LIQUID_GLASS_CLEAR
}

/// `NSGlassEffectViewStyle`: Regular (0) or Clear (1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlassStyle {
    #[default]
    Regular,
    Clear,
}

/// `liquidGlassStyle`
pub fn liquid_glass_style(value: &str) -> GlassStyle {
    if value == MAC_BACKDROP_LIQUID_GLASS_CLEAR { GlassStyle::Clear } else { GlassStyle::Regular }
}

/// `normalizeLiquidGlassTint`: 0–100, default 35 (Clear) / 20 (Regular).
pub fn normalize_liquid_glass_tint(value: Option<&Value>, mode: &str) -> f64 {
    let fallback = if mode == MAC_BACKDROP_LIQUID_GLASS_CLEAR { 35.0 } else { 20.0 };
    let parsed = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) if !s.is_empty() => s.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        _ => None,
    };
    parsed.filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 100.0)).unwrap_or(fallback)
}

/// `liquidGlassTint(settings, mode)` as 0–1: each style keeps its own value
/// (`macGlassTint` / `macClearGlassTint`).
pub fn liquid_glass_tint(mac_glass_tint: f64, mac_clear_glass_tint: f64, mode: &str) -> f64 {
    let value = if mode == MAC_BACKDROP_LIQUID_GLASS_CLEAR { mac_clear_glass_tint } else { mac_glass_tint };
    normalize_liquid_glass_tint(Some(&Value::from(value)), mode) / 100.0
}

/// `normalizeEdgeDockBackdropMode`
pub fn normalize_edge_dock_backdrop_mode(value: Option<&str>) -> &'static str {
    match value {
        Some(MAC_BACKDROP_LIQUID_GLASS) => MAC_BACKDROP_LIQUID_GLASS,
        Some(MAC_BACKDROP_LIQUID_GLASS_CLEAR) => MAC_BACKDROP_LIQUID_GLASS_CLEAR,
        Some(MAC_BACKDROP_VIBRANCY) => MAC_BACKDROP_VIBRANCY,
        Some("transparent") => "transparent",
        _ => "inherit",
    }
}

/// `edgeDockBackdropMode`: the material the dock (or notch) draws when it
/// has one; `inherit` and `transparent` resolve to the widget's style.
pub fn edge_dock_backdrop_mode(mac_backdrop: &str, own: &str) -> &'static str {
    match normalize_edge_dock_backdrop_mode(Some(own)) {
        "inherit" | "transparent" => normalize_mac_backdrop_mode(Some(mac_backdrop)),
        other => other,
    }
}

/// `appearanceState` (macBackdropMode.js): the style select only exists
/// where Liquid Glass does.
#[derive(Debug, Clone, PartialEq)]
pub struct MacAppearanceState {
    pub show_backdrop_control: bool,
    pub backdrop_mode: &'static str,
}

pub fn mac_appearance_state(
    system_glass: bool,
    mac_backdrop: &str,
    liquid_glass_supported: bool,
) -> MacAppearanceState {
    MacAppearanceState {
        show_backdrop_control: liquid_glass_supported && system_glass,
        backdrop_mode: normalize_mac_backdrop_mode(Some(mac_backdrop)),
    }
}

/// `syncMacStyleSelect`: a saved Liquid Glass choice shows the Frosted
/// Glass the surface falls back to where Liquid Glass cannot be drawn.
pub fn visible_style_choice(style: &str, liquid_glass_available: bool) -> &str {
    if is_liquid_glass_backdrop(style) && !liquid_glass_available { MAC_BACKDROP_VIBRANCY } else { style }
}

pub const WINDOWS_BACKDROP_ACRYLIC: &str = "acrylic";
pub const WINDOWS_BACKDROP_ACCENT: &str = "accent";
pub const WINDOWS_BACKDROP_MICA: &str = "mica";
pub const WINDOWS_BACKDROP_MICA_ALT: &str = "mica-alt";

/// `normalizeWindowsBackdropMode`
pub fn normalize_windows_backdrop_mode(value: Option<&str>) -> &'static str {
    match value {
        Some(WINDOWS_BACKDROP_ACCENT) => WINDOWS_BACKDROP_ACCENT,
        Some(WINDOWS_BACKDROP_MICA) => WINDOWS_BACKDROP_MICA,
        Some(WINDOWS_BACKDROP_MICA_ALT) => WINDOWS_BACKDROP_MICA_ALT,
        _ => WINDOWS_BACKDROP_ACRYLIC,
    }
}

/// `supportsWindowsMica`: Windows 11 22H2 (build 22621) and later.
pub fn supports_windows_mica(os_release: &str) -> bool {
    os_release.split('.').nth(2).and_then(|b| b.trim().parse::<f64>().ok()).is_some_and(|b| b >= 22621.0)
}

/// `renderer/windowsGlass.js` `appearanceState`.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowsAppearanceState {
    pub show_backdrop_control: bool,
    pub show_accent_note: bool,
    pub square_corners: bool,
    pub backdrop_mode: &'static str,
}

pub fn windows_appearance_state(
    system_glass: bool,
    windows_backdrop: &str,
    is_windows: bool,
    os_release: &str,
    applied_backdrop: &str,
) -> WindowsAppearanceState {
    let backdrop_mode = normalize_windows_backdrop_mode(Some(windows_backdrop));
    let build = os_release.split('.').nth(2).and_then(|b| b.trim().parse::<f64>().ok()).unwrap_or(0.0);
    WindowsAppearanceState {
        show_backdrop_control: is_windows && system_glass,
        show_accent_note: is_windows && system_glass && backdrop_mode == WINDOWS_BACKDROP_ACCENT,
        // Rounded content leaves the rectangular host visible at the corners on Windows 10.
        square_corners: is_windows
            && build > 0.0
            && build < 22000.0
            && (applied_backdrop == WINDOWS_BACKDROP_ACCENT || applied_backdrop == WINDOWS_BACKDROP_ACRYLIC),
        backdrop_mode,
    }
}

// ------------------------------------------------------------------ state

/// `getNativeMaterialState().type`
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MaterialType {
    #[default]
    Transparent,
    Opaque,
    Vibrancy,
    LiquidGlass,
}

/// `appearance:nativeMaterial` payload.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NativeMaterialState {
    pub kind: MaterialType,
    pub dark_scheme: bool,
    pub reduced_transparency: bool,
    pub high_contrast: bool,
    pub fallback_reason: Option<String>,
    pub liquid_glass_supported: bool,
}

impl NativeMaterialState {
    /// `glassRendering.usesNativeMaterial`: the CSS glass controls are
    /// managed by the system.
    pub fn uses_native_material(&self) -> bool {
        self.kind == MaterialType::LiquidGlass || self.reduced_transparency
    }
}

/// A silhouette in top-down window points (`{ commands, width, height }`).
#[derive(Debug, Clone, PartialEq)]
pub struct GlassShape {
    pub commands: Vec<Cmd>,
    pub width: f64,
    pub height: f64,
}

/// The notch's camera cap (`notchGlassGeometry` + progress).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HardwareShade {
    pub cap_end: f64,
    pub fade_end: f64,
    pub progress: f64,
}

/// `NOTCH_GLASS_PROFILE` / `notchGlassGeometry(cameraHeight, bodyHeight)`.
pub fn notch_glass_geometry(camera_height: f64, body_height: f64) -> (f64, f64, f64, f64) {
    let camera = if camera_height.is_finite() { camera_height.max(0.0) } else { 0.0 };
    let body = if body_height.is_finite() { body_height.max(0.0) } else { 0.0 };
    (camera + body * 0.24, camera + body * (0.24 + 0.50), camera, camera + body)
}

/// The hardware scrim's stop alphas at `progress` (`notch.css` stops and
/// `macLiquidGlass.js` `setColors:`), and its stop offsets.
pub fn hardware_shade_stops(progress: f64) -> [(f64, f64); 4] {
    let p = progress.clamp(0.0, 1.0);
    [(0.0, 1.0), (0.35, 1.0 - p * 0.36), (0.72, 1.0 - p * 0.68), (1.0, 1.0 - p * 0.77)]
}

/// `glass.update({...})` (macLiquidGlass.js).
#[derive(Debug, Clone, PartialEq)]
pub struct GlassUpdate {
    pub dark: bool,
    pub radius: f64,
    pub shape: Option<GlassShape>,
    pub hardware_shade: Option<HardwareShade>,
    pub visible: bool,
    pub style: GlassStyle,
    pub tint_opacity: Option<f64>,
    pub tint_background: Option<String>,
}

impl Default for GlassUpdate {
    fn default() -> Self {
        GlassUpdate {
            dark: true,
            radius: 14.0,
            shape: None,
            hardware_shade: None,
            visible: true,
            style: GlassStyle::Regular,
            tint_opacity: None,
            tint_background: None,
        }
    }
}

/// The effective tint (0–1) and its colour (`update()`'s tint rules).
pub fn resolve_tint(style: GlassStyle, tint_opacity: Option<f64>, tint_background: Option<&str>) -> (f64, String) {
    let tint = match tint_opacity.filter(|t| t.is_finite()) {
        Some(t) => t.clamp(0.0, 1.0),
        None if style == GlassStyle::Clear => 0.35,
        None => 0.0,
    };
    let valid = |s: &str| s.len() == 7 && s.starts_with('#') && s[1..].chars().all(|c| c.is_ascii_hexdigit());
    let background = match tint_background {
        Some(bg) if tint > 0.0 && style == GlassStyle::Regular && valid(bg) => bg.to_string(),
        _ => "#000000".to_string(),
    };
    (tint, background)
}

/// `syncNativeMaterialVisibility(win, options)` options.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialOptions {
    pub enabled: bool,
    pub opaque: bool,
    pub liquid_glass: bool,
    pub style: GlassStyle,
    pub tint_opacity: Option<f64>,
    pub tint_background: Option<String>,
    pub dark_scheme: bool,
    pub reduced_transparency: bool,
    pub high_contrast: bool,
    pub dark: bool,
    pub radius: f64,
    pub shape: Option<GlassShape>,
}

impl Default for MaterialOptions {
    fn default() -> Self {
        MaterialOptions {
            enabled: false,
            opaque: false,
            liquid_glass: false,
            style: GlassStyle::Regular,
            tint_opacity: None,
            tint_background: None,
            dark_scheme: true,
            reduced_transparency: false,
            high_contrast: false,
            dark: true,
            radius: 14.0,
            shape: None,
        }
    }
}

/// The material type a sync settles on (`type` in syncNativeMaterialVisibility).
pub fn material_type(enabled: bool, opaque: bool, reduced_transparency: bool, glass: bool) -> MaterialType {
    if opaque || reduced_transparency {
        MaterialType::Opaque
    } else if !enabled {
        MaterialType::Transparent
    } else if glass {
        MaterialType::LiquidGlass
    } else {
        MaterialType::Vibrancy
    }
}

// ------------------------------------------------------------------ mask

const SUBSAMPLES: usize = 8;

/// `rasterizeMask(polygons, width, height, scale)`: an 8× vertically
/// supersampled coverage mask, BGRA with only alpha written, at device scale.
/// Uses the reference (every span, sorted) path; upstream's fast path is
/// byte-identical to it.
pub fn rasterize_mask(polygons: &[Vec<(f64, f64)>], width: f64, height: f64, scale: f64) -> (Vec<u8>, usize, usize) {
    let pw = ((width * scale).round() as i64).max(1) as usize;
    let ph = ((height * scale).round() as i64).max(1) as usize;
    let mut buffer = vec![0u8; pw * ph * 4];
    let mut edges: Vec<(f64, f64, f64, f64)> = Vec::new();
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for polygon in polygons {
        for i in 0..polygon.len() {
            let (x1, y1) = polygon[i];
            let (x2, y2) = polygon[(i + 1) % polygon.len()];
            if y1 == y2 {
                continue;
            }
            let (sy1, sy2) = (y1 * scale, y2 * scale);
            min_y = min_y.min(sy1).min(sy2);
            max_y = max_y.max(sy1).max(sy2);
            edges.push((x1 * scale, sy1, x2 * scale, sy2));
        }
    }
    if edges.is_empty() {
        return (buffer, pw, ph);
    }
    let mut coverage = vec![0f32; pw];
    let mut crossings: Vec<f64> = Vec::with_capacity(edges.len());
    for row in 0..ph {
        let r = row as f64;
        if r + 1.0 <= min_y || r >= max_y {
            continue;
        }
        coverage.fill(0.0);
        for sample in 0..SUBSAMPLES {
            let y = r + (sample as f64 + 0.5) / SUBSAMPLES as f64;
            crossings.clear();
            for &(x1, y1, x2, y2) in &edges {
                if (y1 <= y && y2 > y) || (y2 <= y && y1 > y) {
                    crossings.push(x1 + ((y - y1) / (y2 - y1)) * (x2 - x1));
                }
            }
            crossings.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
            let mut i = 0;
            while i + 1 < crossings.len() {
                add_span(&mut coverage, crossings[i].max(0.0), crossings[i + 1].min(pw as f64), pw);
                i += 2;
            }
        }
        let offset = row * pw * 4;
        for (column, c) in coverage.iter().enumerate() {
            buffer[offset + column * 4 + 3] = (c.min(1.0) * 255.0).round() as u8;
        }
    }
    (buffer, pw, ph)
}

fn add_span(coverage: &mut [f32], start: f64, end: f64, pw: usize) {
    if end.partial_cmp(&start) != Some(std::cmp::Ordering::Greater) {
        return;
    }
    let first = start.floor().max(0.0) as usize;
    let last = (pw - 1).min(end.floor().max(0.0) as usize);
    for (column, c) in coverage.iter_mut().enumerate().take(last + 1).skip(first) {
        let col = column as f64;
        let overlap = end.min(col + 1.0) - start.max(col);
        if overlap > 0.0 {
            *c += (overlap / SUBSAMPLES as f64) as f32;
        }
    }
}

/// `maskCardMaterial` / the notch's `applyShapeMask`: the silhouette as a mask bitmap.
pub fn shape_mask(commands: &[Cmd], width: f64, height: f64, scale: f64) -> (Vec<u8>, usize, usize) {
    rasterize_mask(&to_polygons(commands, 24), width, height, scale)
}

// ------------------------------------------------------------------ platform

/// The Darwin major version (`Number.parseInt(os.release(), 10)`).
#[cfg(unix)]
pub fn os_release() -> String {
    unsafe {
        let mut name: libc::utsname = std::mem::zeroed();
        if libc::uname(&mut name) != 0 {
            return String::new();
        }
        std::ffi::CStr::from_ptr(name.release.as_ptr()).to_string_lossy().into_owned()
    }
}

/// `os.release()` on Windows: `major.minor.build` from `RtlGetVersion`.
#[cfg(windows)]
pub fn os_release() -> String {
    win::release()
}

#[cfg(not(any(unix, windows)))]
pub fn os_release() -> String {
    String::new()
}

/// `Number.parseInt(os.release(), 10) >= 25` on macOS (macOS 26+): where
/// `NSGlassEffectView` exists. The class itself is still probed on creation.
pub fn liquid_glass_supported() -> bool {
    cfg!(target_os = "macos") && os_release().split('.').next().and_then(|m| m.parse::<u32>().ok()).unwrap_or(0) >= 25
}

/// Every window's root surface stays clear, as upstream's transparent
/// `BrowserWindow`s (`transparent: true`, `backgroundColor: '#00000000'`).
///
/// GPUI Kit's component root paints the library theme's opaque background
/// (white in light mode, neutral-950 in dark) over the whole window, which
/// covered the shaped surfaces' transparent surroundings (the notch canvas,
/// the dock's shoulders, the pill) and the native material below them. Each
/// surface paints and rounds its own fill. Install it before the first
/// window's root is created (from that window's build closure); idempotent.
pub fn install_transparent_roots(cx: &mut gpui_kit::App) {
    struct Installed;
    impl gpui_kit::Global for Installed {}
    if cx.has_global::<Installed>() {
        return;
    }
    cx.set_global(Installed);
    cx.observe_new::<gpui_kit::base::Root>(|root, _, _| clear_root_background(root)).detach();
}

fn clear_root_background(root: &mut gpui_kit::base::Root) {
    use gpui_kit::Styled as _;
    root.style().background = Some(gpui_kit::transparent_black().into());
}

#[cfg(target_os = "macos")]
pub use mac::{ShapedMaterial, high_contrast, reduce_transparency, set_window_shape, sync_window_material};

#[cfg(not(target_os = "macos"))]
pub use inert::{ShapedMaterial, high_contrast, reduce_transparency, set_window_shape, sync_window_material};

#[cfg(windows)]
pub use win::{WindowsBackdrop, sync_windows_backdrop, windows_applied_backdrop, windows_backdrop_fallback};

#[cfg(target_os = "macos")]
mod mac {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::{CStr, c_void};

    use objc2::encode::{Encode, Encoding, RefEncode};
    use objc2::msg_send;
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool, Sel};
    use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::*;

    #[repr(C)]
    struct CGPath {
        _private: [u8; 0],
    }
    // SAFETY: opaque Core Graphics types, referenced by pointer only.
    unsafe impl RefEncode for CGPath {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGPath", &[]));
    }
    #[repr(C)]
    struct CGColor {
        _private: [u8; 0],
    }
    unsafe impl RefEncode for CGColor {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGColor", &[]));
    }
    #[repr(C)]
    struct CGImage {
        _private: [u8; 0],
    }
    unsafe impl RefEncode for CGImage {
        const ENCODING_REF: Encoding = Encoding::Pointer(&Encoding::Struct("CGImage", &[]));
    }

    /// `NSEdgeInsets`
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct EdgeInsets {
        top: f64,
        left: f64,
        bottom: f64,
        right: f64,
    }
    unsafe impl Encode for EdgeInsets {
        const ENCODING: Encoding =
            Encoding::Struct("NSEdgeInsets", &[Encoding::Double, Encoding::Double, Encoding::Double, Encoding::Double]);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGPathCreateMutable() -> *mut CGPath;
        fn CGPathMoveToPoint(path: *mut CGPath, m: *const c_void, x: f64, y: f64);
        fn CGPathAddLineToPoint(path: *mut CGPath, m: *const c_void, x: f64, y: f64);
        fn CGPathAddCurveToPoint(
            path: *mut CGPath,
            m: *const c_void,
            cp1x: f64,
            cp1y: f64,
            cp2x: f64,
            cp2y: f64,
            x: f64,
            y: f64,
        );
        fn CGPathCloseSubpath(path: *mut CGPath);
        fn CGPathRelease(path: *mut CGPath);
        fn CGDataProviderCreateWithCFData(data: *const c_void) -> *mut c_void;
        fn CGColorSpaceCreateDeviceRGB() -> *mut c_void;
        #[allow(clippy::too_many_arguments)]
        fn CGImageCreate(
            width: usize,
            height: usize,
            bits_per_component: usize,
            bits_per_pixel: usize,
            bytes_per_row: usize,
            space: *mut c_void,
            bitmap_info: u32,
            provider: *mut c_void,
            decode: *const f64,
            should_interpolate: bool,
            intent: i32,
        ) -> *mut CGImage;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFDataCreate(alloc: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
        fn CFRelease(value: *const c_void);
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_msgSend();
    }

    fn sel(name: &CStr) -> Sel {
        Sel::register(name)
    }

    // Private selectors are probed before use and their argument types are
    // not published, so they go through `objc_msgSend` directly rather than
    // `msg_send!` (whose debug encoding check needs the declared types).
    unsafe fn send_word(target: *mut AnyObject, name: &CStr, value: usize) {
        let f: unsafe extern "C" fn(*mut AnyObject, Sel, usize) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        unsafe { f(target, sel(name), value) }
    }

    unsafe fn send_flag(target: *mut AnyObject, name: &CStr) -> bool {
        let f: unsafe extern "C" fn(*mut AnyObject, Sel) -> u8 =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        unsafe { f(target, sel(name)) != 0 }
    }

    unsafe fn send_pointer(target: *mut AnyObject, name: &CStr, value: *const c_void) {
        let f: unsafe extern "C" fn(*mut AnyObject, Sel, *const c_void) =
            unsafe { std::mem::transmute(objc_msgSend as unsafe extern "C" fn()) };
        unsafe { f(target, sel(name), value) }
    }

    fn instances_respond(class: &AnyClass, name: &CStr) -> bool {
        let ok: Bool = unsafe { msg_send![class, instancesRespondToSelector: sel(name)] };
        ok.as_bool()
    }

    fn ptr(o: &Retained<AnyObject>) -> *mut AnyObject {
        &**o as *const AnyObject as *mut AnyObject
    }

    /// The `NSWindow` and its content view behind a GPUI window.
    pub(super) fn window_parts(window: &gpui_kit::Window) -> Option<(Retained<AnyObject>, Retained<AnyObject>)> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(appkit) = handle.as_raw() else { return None };
        unsafe {
            let view = appkit.ns_view.as_ptr() as *mut AnyObject;
            let win: *mut AnyObject = msg_send![view, window];
            let win = Retained::retain(win)?;
            let content: *mut AnyObject = msg_send![&*win, contentView];
            Some((win, Retained::retain(content)?))
        }
    }

    fn is_main_thread() -> bool {
        let on: Bool = unsafe { msg_send![objc2::class!(NSThread), isMainThread] };
        on.as_bool()
    }

    /// `NSWorkspace.accessibilityDisplayShouldReduceTransparency`
    /// (`nativeTheme.prefersReducedTransparency`).
    pub fn reduce_transparency() -> bool {
        unsafe {
            let ws: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return false;
            }
            let on: Bool = msg_send![ws, accessibilityDisplayShouldReduceTransparency];
            on.as_bool()
        }
    }

    /// `nativeTheme.shouldUseHighContrastColors` (Increase Contrast).
    pub fn high_contrast() -> bool {
        unsafe {
            let ws: *mut AnyObject = msg_send![objc2::class!(NSWorkspace), sharedWorkspace];
            if ws.is_null() {
                return false;
            }
            let on: Bool = msg_send![ws, accessibilityDisplayShouldIncreaseContrast];
            on.as_bool()
        }
    }

    fn srgb(opacity: f64, background: &str) -> *mut AnyObject {
        let rgb = u32::from_str_radix(background.trim_start_matches('#'), 16).unwrap_or(0);
        let c = |v: u32| f64::from(v) / 255.0;
        unsafe {
            msg_send![objc2::class!(NSColor), colorWithSRGBRed: c(rgb >> 16), green: c((rgb >> 8) & 255), blue: c(rgb & 255), alpha: opacity]
        }
    }

    fn appearance(dark: bool) -> *mut AnyObject {
        let name = NSString::from_str(if dark { "NSAppearanceNameDarkAqua" } else { "NSAppearanceNameAqua" });
        unsafe { msg_send![objc2::class!(NSAppearance), appearanceNamed: &*name] }
    }

    fn without_animation(f: impl FnOnce()) {
        unsafe {
            let _: () = msg_send![objc2::class!(CATransaction), begin];
            let _: () = msg_send![objc2::class!(CATransaction), setDisableActions: true];
        }
        f();
        unsafe {
            let _: () = msg_send![objc2::class!(CATransaction), commit];
        }
    }

    fn has_shadow(window: *mut AnyObject) -> bool {
        let on: Bool = unsafe { msg_send![window, hasShadow] };
        on.as_bool()
    }

    // ------------------------------------------------------------ Liquid Glass

    struct Api {
        class: &'static AnyClass,
        supports_path: bool,
        supports_subdued: bool,
        supports_force_main: bool,
    }

    /// `loadApi()`: `NSGlassEffectView` and its probed private setters.
    fn api() -> Option<Api> {
        let class = AnyClass::get(c"NSGlassEffectView")?;
        let window = AnyClass::get(c"NSWindow")?;
        Some(Api {
            class,
            // AppKit exposes only a corner radius publicly; the shape setter
            // is the one the system's own glass uses for arbitrary outlines.
            supports_path: instances_respond(class, c"_setPath:"),
            supports_subdued: instances_respond(class, c"set_subduedState:"),
            supports_force_main: instances_respond(window, c"_setForceMainAppearance:")
                && instances_respond(window, c"_forceMainAppearance"),
        })
    }

    /// `createMacLiquidGlass(win, { shaped })`: an `NSGlassEffectView` behind
    /// the content view, retained for the window's lifetime.
    pub struct LiquidGlass {
        api: Api,
        window: Retained<AnyObject>,
        glass: Retained<AnyObject>,
        shade: Option<Retained<AnyObject>>,
        shade_mask: Option<Retained<AnyObject>>,
        last_shade: Option<String>,
        shade_active: bool,
        original_force_main: bool,
        forced_main: bool,
        last_style: GlassStyle,
        last_tint: f64,
        last_tint_background: String,
        last_dark: Option<bool>,
        last_radius: Option<f64>,
        last_shape: Option<String>,
        last_visible: Option<bool>,
        disposed: bool,
        /// `hardwareShade`: a shaped glass can carry the notch's camera cap.
        pub hardware_shade: bool,
    }

    impl LiquidGlass {
        fn create_in(win: Retained<AnyObject>, original: Retained<AnyObject>, shaped: bool) -> Result<Self, String> {
            let api = api().ok_or("NSGlassEffectView unavailable")?;
            if shaped && !api.supports_path {
                return Err("NSGlassEffectView cannot take a custom shape".into());
            }
            if !is_main_thread() {
                return Err("AppKit requires the main thread".into());
            }
            unsafe {
                let bounds: NSRect = msg_send![&*original, bounds];
                let alloc: *mut AnyObject = msg_send![api.class, alloc];
                let glass: *mut AnyObject = msg_send![alloc, init];
                let glass = Retained::from_raw(glass).ok_or("NSGlassEffectView initialization failed")?;
                if shaped {
                    let _: () = msg_send![&*glass, setWantsLayer: true];
                }
                let _: () = msg_send![&*glass, setFrame: bounds];
                // width + height sizable
                let _: () = msg_send![&*glass, setAutoresizingMask: 2usize | 16];
                send_word(ptr(&glass), c"setStyle:", 0); // NSGlassEffectViewStyleRegular
                // The subdued state drops the focused window's brightening wash.
                if api.supports_subdued {
                    send_word(ptr(&glass), c"set_subduedState:", 1);
                }
                let _: () = msg_send![&*original, addSubview: &*glass, positioned: -1isize, relativeTo: std::ptr::null::<AnyObject>()];
                let original_force_main = api.supports_force_main && send_flag(ptr(&win), c"_forceMainAppearance");
                Ok(LiquidGlass {
                    api,
                    window: win,
                    glass,
                    shade: None,
                    shade_mask: None,
                    last_shade: None,
                    shade_active: false,
                    original_force_main,
                    forced_main: false,
                    last_style: GlassStyle::Regular,
                    last_tint: 0.0,
                    last_tint_background: "#000000".into(),
                    last_dark: None,
                    last_radius: None,
                    last_shape: None,
                    last_visible: None,
                    disposed: false,
                    hardware_shade: shaped,
                })
            }
        }

        fn sync_force_main(&mut self, force: bool) {
            if !self.api.supports_force_main || self.original_force_main || force == self.forced_main {
                return;
            }
            unsafe { send_word(ptr(&self.window), c"_setForceMainAppearance:", usize::from(force)) };
            self.forced_main = force;
        }

        /// `update({...})`
        pub fn update(&mut self, u: &GlassUpdate) -> Result<(), String> {
            if self.disposed {
                return Ok(());
            }
            let glass = ptr(&self.glass);
            unsafe {
                if u.style != self.last_style {
                    send_word(glass, c"setStyle:", usize::from(u.style == GlassStyle::Clear));
                    // Subduing Clear would replace its sharp backdrop with a heavy blur.
                    if self.api.supports_subdued {
                        send_word(glass, c"set_subduedState:", usize::from(u.style != GlassStyle::Clear));
                    }
                    self.last_style = u.style;
                }
                let (tint, background) = resolve_tint(u.style, u.tint_opacity, u.tint_background.as_deref());
                // Tinted Regular glass keeps Clear's appearance policy, so an
                // inactive panel does not fade its tint.
                self.sync_force_main(u.style == GlassStyle::Clear || tint > 0.0);
                if tint != self.last_tint || background != self.last_tint_background {
                    let color = if tint > 0.0 { srgb(tint, &background) } else { std::ptr::null_mut() };
                    let _: () = msg_send![glass, setTintColor: color];
                    self.last_tint = tint;
                    self.last_tint_background = background;
                }
                if Some(u.visible) != self.last_visible {
                    let _: () = msg_send![glass, setHidden: !u.visible];
                    if let Some(shade) = &self.shade {
                        let _: () = msg_send![&**shade, setHidden: !(u.visible && self.shade_active)];
                    }
                    self.last_visible = Some(u.visible);
                }
                if Some(u.dark) != self.last_dark {
                    let _: () = msg_send![glass, setAppearance: appearance(u.dark)];
                    self.last_dark = Some(u.dark);
                }
            }
            if let Some(shape) = &u.shape {
                let key = format!("{:?}|{}|{}", shape.commands, shape.width, shape.height);
                let shade_key = format!("{:?}|{}", u.hardware_shade, shape.height);
                let mut result = Ok(());
                without_animation(|| {
                    result = self.commit_shape(shape, u, &key, &shade_key);
                });
                result?;
                self.last_shape = Some(key);
                self.last_shade = Some(shade_key);
                self.shade_active = u.hardware_shade.is_some();
            } else if Some(u.radius) != self.last_radius {
                unsafe {
                    let _: () = msg_send![glass, setCornerRadius: u.radius];
                }
                self.last_radius = Some(u.radius);
            }
            Ok(())
        }

        fn commit_shape(
            &mut self,
            shape: &GlassShape,
            u: &GlassUpdate,
            key: &str,
            shade_key: &str,
        ) -> Result<(), String> {
            let glass = ptr(&self.glass);
            unsafe {
                if u.hardware_shade.is_some() && self.shade.is_none() {
                    // A layer of the glass, so the native path and the camera
                    // scrim commit in one transaction.
                    let backing: *mut AnyObject = msg_send![glass, layer];
                    if backing.is_null() {
                        return Err("Native camera shade backing unavailable".into());
                    }
                    let shade: *mut AnyObject = msg_send![objc2::class!(CAGradientLayer), layer];
                    let mask: *mut AnyObject = msg_send![objc2::class!(CAShapeLayer), layer];
                    let (Some(shade), Some(mask)) = (Retained::retain(shade), Retained::retain(mask)) else {
                        return Err("Native camera shade unavailable".into());
                    };
                    let _: () = msg_send![&*shade, setMask: &*mask];
                    let _: () = msg_send![&*shade, setStartPoint: NSPoint::new(0.0, 1.0)];
                    let _: () = msg_send![&*shade, setEndPoint: NSPoint::new(0.0, 0.0)];
                    let _: () = msg_send![backing, addSublayer: &*shade];
                    let _: () = msg_send![&*shade, setZPosition: 1.0f64];
                    self.shade = Some(shade);
                    self.shade_mask = Some(mask);
                    self.last_shape = None;
                }
                if let Some(shade) = &self.shade {
                    let shade = ptr(shade);
                    let _: () = msg_send![shade, setHidden: !(u.hardware_shade.is_some() && u.visible)];
                    let frame = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(shape.width, shape.height));
                    let _: () = msg_send![shade, setFrame: frame];
                    if let Some(h) = u.hardware_shade
                        && self.last_shade.as_deref() != Some(shade_key)
                    {
                        let colors: *mut AnyObject = msg_send![objc2::class!(NSMutableArray), array];
                        let locations: *mut AnyObject = msg_send![objc2::class!(NSMutableArray), array];
                        for (stop, alpha) in hardware_shade_stops(h.progress) {
                            let color = srgb(alpha, "#000000");
                            let cg: *mut CGColor = msg_send![color, CGColor];
                            let _: () = msg_send![colors, addObject: cg as *mut AnyObject];
                            let at = ((h.cap_end + (h.fade_end - h.cap_end) * stop) / shape.height).clamp(0.0, 1.0);
                            let number: *mut AnyObject = msg_send![objc2::class!(NSNumber), numberWithDouble: at];
                            let _: () = msg_send![locations, addObject: number];
                        }
                        let _: () = msg_send![shade, setColors: colors];
                        let _: () = msg_send![shade, setLocations: locations];
                    }
                }
                if self.last_shape.as_deref() != Some(key) {
                    let refresh_shadow = has_shadow(ptr(&self.window));
                    let mask = self.shade_mask.as_ref().map(ptr);
                    self.set_path(&shape.commands, shape.height, mask, refresh_shadow);
                }
            }
            Ok(())
        }

        /// `setPath`: top-down commands into the bottom-up layer space.
        fn set_path(&self, commands: &[Cmd], height: f64, mask: Option<*mut AnyObject>, refresh_shadow: bool) {
            unsafe {
                let path = CGPathCreateMutable();
                let n = std::ptr::null();
                for c in commands {
                    match *c {
                        Cmd::M(x, y) => CGPathMoveToPoint(path, n, x, height - y),
                        Cmd::L(x, y) => CGPathAddLineToPoint(path, n, x, height - y),
                        Cmd::C(a, b, c2, d, e, f) => {
                            CGPathAddCurveToPoint(path, n, a, height - b, c2, height - d, e, height - f)
                        }
                        Cmd::Z => CGPathCloseSubpath(path),
                    }
                }
                send_pointer(ptr(&self.glass), c"_setPath:", path as *const c_void);
                if let Some(mask) = mask {
                    let _: () = msg_send![mask, setPath: path];
                }
                CGPathRelease(path);
                if refresh_shadow {
                    let _: () = msg_send![&*self.window, invalidateShadow];
                }
            }
        }

        /// `dispose()`: only our own background view is removed.
        pub fn dispose(&mut self) {
            if self.disposed {
                return;
            }
            self.disposed = true;
            self.sync_force_main(false);
            unsafe {
                if let Some(shade) = &self.shade {
                    let _: () = msg_send![&**shade, removeFromSuperlayer];
                }
                let _: () = msg_send![&*self.glass, removeFromSuperview];
            }
        }
    }

    impl Drop for LiquidGlass {
        fn drop(&mut self) {
            self.dispose();
        }
    }

    // ------------------------------------------------------------ vibrancy

    /// Electron's `setVibrancy('hud')` with `visualEffectState: 'active'`:
    /// an effect view under the content view, rounded to 9pt on a frameless
    /// titled window (`UpdateVibrancyRadii`).
    fn attach_vibrancy(window: *mut AnyObject, content: *mut AnyObject) -> Option<Retained<AnyObject>> {
        unsafe {
            let bounds: NSRect = msg_send![content, bounds];
            let alloc: *mut AnyObject = msg_send![objc2::class!(NSVisualEffectView), alloc];
            let view: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
            let view = Retained::from_raw(view)?;
            let _: () = msg_send![&*view, setAutoresizingMask: 2usize | 16];
            let _: () = msg_send![&*view, setBlendingMode: 0isize]; // behind window
            let _: () = msg_send![&*view, setState: 1isize]; // active
            let _: () =
                msg_send![content, addSubview: &*view, positioned: -1isize, relativeTo: std::ptr::null::<AnyObject>()];
            update_vibrancy_radii(window, ptr(&view));
            let _: () = msg_send![&*view, setMaterial: 13isize]; // NSVisualEffectMaterialHUDWindow
            Some(view)
        }
    }

    fn update_vibrancy_radii(window: *mut AnyObject, view: *mut AnyObject) {
        let style: usize = unsafe { msg_send![window, styleMask] };
        // NSWindowStyleMaskTitled; `roundedCorners: false` windows lack it.
        if style & 1 == 0 {
            return;
        }
        let radius: f64 = if style & (1 << 14) != 0 { 0.0 } else { 9.0 };
        let dimension = 2.0 * radius + 1.0;
        let block = block2::RcBlock::new(move |rect: NSRect| -> Bool {
            unsafe {
                let path: *mut AnyObject = msg_send![objc2::class!(NSBezierPath), bezierPathWithRoundedRect: rect, xRadius: radius, yRadius: radius];
                let _: () = msg_send![path, fill];
            }
            Bool::YES
        });
        unsafe {
            let image: *mut AnyObject = msg_send![objc2::class!(NSImage), imageWithSize: NSSize::new(dimension, dimension), flipped: false, drawingHandler: &*block];
            if image.is_null() {
                return;
            }
            let insets = EdgeInsets { top: radius, left: radius, bottom: radius, right: radius };
            let _: () = msg_send![image, setCapInsets: insets];
            let _: () = msg_send![image, setResizingMode: 1isize]; // stretch
            let _: () = msg_send![view, setMaskImage: image];
        }
    }

    fn remove_view(view: &Retained<AnyObject>) {
        unsafe {
            let _: () = msg_send![&**view, removeFromSuperview];
        }
    }

    fn effect_views(view: *mut AnyObject, found: &mut Vec<*mut AnyObject>) {
        unsafe {
            let class = objc2::class!(NSVisualEffectView);
            let kind: Bool = msg_send![view, isKindOfClass: class];
            if kind.as_bool() {
                found.push(view);
            }
            let subviews: *mut AnyObject = msg_send![view, subviews];
            let count: usize = if subviews.is_null() { 0 } else { msg_send![subviews, count] };
            for i in 0..count {
                let child: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                effect_views(child, found);
            }
        }
    }

    /// `applyVibrancyMask`: every effect view in the window takes the BGRA
    /// alpha bitmap (device scale) laid out at `width`×`height` points.
    fn apply_vibrancy_mask(window: *mut AnyObject, mask: &(Vec<u8>, usize, usize), width: f64, height: f64) -> bool {
        let (buffer, pw, ph) = mask;
        if buffer.len() < pw * ph * 4 || !(width > 0.0 && height > 0.0) || !width.is_finite() || !height.is_finite() {
            return false;
        }
        unsafe {
            let content: *mut AnyObject = msg_send![window, contentView];
            if content.is_null() {
                return false;
            }
            let frame_view: *mut AnyObject = msg_send![content, superview];
            let mut views = Vec::new();
            effect_views(if frame_view.is_null() { content } else { frame_view }, &mut views);
            if views.is_empty() {
                return false;
            }
            let data = CFDataCreate(std::ptr::null(), buffer.as_ptr(), (pw * ph * 4) as isize);
            if data.is_null() {
                return false;
            }
            let provider = CGDataProviderCreateWithCFData(data);
            let space = CGColorSpaceCreateDeviceRGB();
            let image = if provider.is_null() || space.is_null() {
                std::ptr::null_mut()
            } else {
                // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little
                CGImageCreate(*pw, *ph, 8, 32, pw * 4, space, 8194, provider, std::ptr::null(), false, 0)
            };
            let ns_image = if image.is_null() {
                std::ptr::null_mut()
            } else {
                let alloc: *mut AnyObject = msg_send![objc2::class!(NSImage), alloc];
                let img: *mut AnyObject = msg_send![alloc, initWithCGImage: image, size: NSSize::new(width, height)];
                img
            };
            for owned in [image as *const c_void, space as *const c_void, provider as *const c_void, data] {
                if !owned.is_null() {
                    CFRelease(owned);
                }
            }
            let Some(ns_image) = Retained::from_raw(ns_image) else { return false };
            for view in views {
                let _: () = msg_send![view, setMaskImage: &*ns_image];
            }
            if has_shadow(window) {
                let _: () = msg_send![window, invalidateShadow];
            }
            true
        }
    }

    /// `TOKEN_MONITOR_GLASS_DEBUG=1`: the material views under a window's
    /// frame view (class, material, state, mask), for verifying the
    /// fallback without screen recording.
    pub(super) fn debug_dump(label: &str, window: *mut AnyObject) {
        if std::env::var_os("TOKEN_MONITOR_GLASS_DEBUG").is_none() {
            return;
        }
        unsafe {
            let content: *mut AnyObject = msg_send![window, contentView];
            if content.is_null() {
                return;
            }
            let number: isize = msg_send![window, windowNumber];
            let shadow = has_shadow(window);
            let subviews: *mut AnyObject = msg_send![content, subviews];
            let count: usize = if subviews.is_null() { 0 } else { msg_send![subviews, count] };
            let mut parts = Vec::new();
            for i in 0..count {
                let view: *mut AnyObject = msg_send![subviews, objectAtIndex: i];
                let name = CStr::from_ptr(objc2::ffi::object_getClassName(view as *const _)).to_string_lossy();
                let kind: Bool = msg_send![view, isKindOfClass: objc2::class!(NSVisualEffectView)];
                if kind.as_bool() {
                    let material: isize = msg_send![view, material];
                    let state: isize = msg_send![view, state];
                    let blending: isize = msg_send![view, blendingMode];
                    let mask: *mut AnyObject = msg_send![view, maskImage];
                    let size: NSSize = if mask.is_null() { NSSize::new(0.0, 0.0) } else { msg_send![mask, size] };
                    let frame: NSRect = msg_send![view, frame];
                    parts.push(format!(
                        "{name}(material={material} state={state} blending={blending} mask={}x{} frame={}x{})",
                        size.width, size.height, frame.size.width, frame.size.height
                    ));
                } else {
                    parts.push(name.into_owned());
                }
            }
            eprintln!("[glass] {label} window={number} shadow={shadow} content subviews: [{}]", parts.join(", "));
        }
    }

    // ------------------------------------------------------------ per window

    /// One window's entry in `nativeMaterialVisibility.js`.
    pub struct NativeMaterial {
        window: Retained<AnyObject>,
        content: Retained<AnyObject>,
        glass: Option<LiquidGlass>,
        failed: Option<String>,
        vibrancy: Option<Retained<AnyObject>>,
        state: Option<NativeMaterialState>,
        shaped: bool,
        /// A retained card's painted silhouette (`paintedShape`) and the
        /// display scale its mask is rasterized at.
        painted: Option<(GlassShape, f64)>,
        /// `rectangularFallback`: the mask failed, the card stays rectangular.
        rectangular: bool,
        /// The mask last committed (shape key + effect view).
        masked: Option<(String, usize)>,
        last_options: Option<MaterialOptions>,
    }

    impl NativeMaterial {
        pub fn of(window: &gpui_kit::Window) -> Option<NativeMaterial> {
            let (window, content) = window_parts(window)?;
            Some(NativeMaterial {
                window,
                content,
                glass: None,
                failed: None,
                vibrancy: None,
                state: None,
                shaped: false,
                painted: None,
                rectangular: false,
                masked: None,
                last_options: None,
            })
        }

        fn set_vibrancy(&mut self, on: bool) {
            match (on, self.vibrancy.is_some()) {
                (true, false) => self.vibrancy = attach_vibrancy(ptr(&self.window), ptr(&self.content)),
                (false, true) => {
                    if let Some(v) = self.vibrancy.take() {
                        remove_view(&v);
                    }
                }
                _ => {}
            }
        }

        fn dispose_glass(&mut self) {
            if let Some(mut glass) = self.glass.take() {
                glass.dispose();
            }
        }

        fn visible(&self) -> bool {
            unsafe {
                let visible: Bool = msg_send![&*self.window, isVisible];
                let mini: Bool = msg_send![&*self.window, isMiniaturized];
                visible.as_bool() && !mini.as_bool()
            }
        }

        /// `syncNativeMaterialVisibility(win, options)` (darwin).
        pub fn sync(&mut self, options: &MaterialOptions) -> NativeMaterialState {
            self.last_options = Some(options.clone());
            let mut o = options.clone();
            if o.shape.is_none() && !self.rectangular {
                o.shape = self.painted.as_ref().map(|p| p.0.clone());
            }
            let state = self.sync_shape(&o);
            // `syncMaterial`: a shaped card masks its vibrancy; a failed mask
            // keeps the small rectangular fallback.
            if let (Some(shape), Some(view)) = (o.shape.as_ref(), self.vibrancy.as_ref())
                && state.kind == MaterialType::Vibrancy
            {
                let scale = self.painted.as_ref().map_or(2.0, |p| p.1);
                let key =
                    (format!("{:?}|{}|{}|{scale}", shape.commands, shape.width, shape.height), ptr(view) as usize);
                if self.masked.as_ref() != Some(&key) {
                    if self.mask(shape, scale) {
                        self.masked = Some(key);
                    } else {
                        self.rectangular = true;
                        self.masked = None;
                        let mut plain = o.clone();
                        plain.shape = None;
                        return self.sync_shape(&plain);
                    }
                }
            }
            state
        }

        /// A retained card's silhouette changed (`paintFrame`).
        pub fn set_painted_shape(&mut self, shape: Option<GlassShape>, scale: f64) -> NativeMaterialState {
            self.painted = shape.map(|s| (s, scale));
            match self.last_options.clone() {
                Some(o) => self.sync(&o),
                None => self.state(),
            }
        }

        fn sync_shape(&mut self, o: &MaterialOptions) -> NativeMaterialState {
            // Reduce Transparency replaces only the system material.
            let reduced = o.enabled && o.reduced_transparency;
            let visible = self.visible();
            let wants_glass = o.enabled && !o.opaque && !reduced && o.liquid_glass;
            let supported = liquid_glass_supported();
            if self.shaped != o.shape.is_some() {
                // A rectangular fallback must not retain the previous path/mask.
                self.dispose_glass();
                self.set_vibrancy(false);
                self.shaped = o.shape.is_some();
            }
            if wants_glass && supported && self.failed.is_none() {
                self.set_vibrancy(false);
                let result = match self.glass.as_mut() {
                    Some(g) => Ok(g),
                    None => LiquidGlass::create_in(self.window.clone(), self.content.clone(), o.shape.is_some())
                        .map(|g| self.glass.insert(g)),
                }
                .and_then(|g| {
                    g.update(&GlassUpdate {
                        dark: o.dark,
                        radius: o.radius,
                        shape: o.shape.clone(),
                        hardware_shade: None,
                        visible: true,
                        style: o.style,
                        tint_opacity: o.tint_opacity,
                        tint_background: o.tint_background.clone(),
                    })
                });
                if let Err(error) = result {
                    eprintln!("[native-material] Liquid Glass unavailable: {error}");
                    self.failed = Some(error);
                    self.dispose_glass();
                }
            } else if self.glass.is_some() {
                self.dispose_glass();
            }
            let kind = material_type(o.enabled, o.opaque, reduced, self.glass.is_some());
            let had_vibrancy = self.vibrancy.is_some();
            // Shaped retained cards keep their material between dismissals.
            self.set_vibrancy(kind == MaterialType::Vibrancy && (visible || o.shape.is_some()));
            let state = NativeMaterialState {
                kind,
                dark_scheme: o.dark_scheme,
                reduced_transparency: reduced,
                high_contrast: o.high_contrast,
                fallback_reason: self.failed.clone(),
                liquid_glass_supported: supported,
            };
            if self.state.as_ref() != Some(&state) || had_vibrancy != self.vibrancy.is_some() {
                debug_dump(&format!("{:?} visible={visible}", state.kind), ptr(&self.window));
            }
            self.state = Some(state.clone());
            state
        }

        /// The vibrancy's silhouette (`applyShapeMask` after a sync that
        /// settled on vibrancy).
        pub fn mask(&self, shape: &GlassShape, scale: f64) -> bool {
            self.vibrancy.is_some()
                && apply_vibrancy_mask(
                    ptr(&self.window),
                    &shape_mask(&shape.commands, shape.width, shape.height, scale),
                    shape.width,
                    shape.height,
                )
        }

        pub fn state(&self) -> NativeMaterialState {
            self.state.clone().unwrap_or_default()
        }
    }

    impl Drop for NativeMaterial {
        fn drop(&mut self) {
            self.dispose_glass();
        }
    }

    thread_local! {
        static WINDOWS: RefCell<HashMap<gpui_kit::WindowId, NativeMaterial>> = RefCell::new(HashMap::new());
    }

    /// `syncNativeMaterialVisibility` keyed by window (upstream's WeakMap).
    pub fn sync_window_material(window: &gpui_kit::Window, options: &MaterialOptions) -> NativeMaterialState {
        let id = gpui_kit::Window::window_handle(window).window_id();
        WINDOWS.with(|w| {
            let mut map = w.borrow_mut();
            let entry = match map.entry(id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => match NativeMaterial::of(window) {
                    Some(m) => e.insert(m),
                    None => return NativeMaterialState::default(),
                },
            };
            let m = entry;
            m.sync(options)
        })
    }

    /// A retained card's painted silhouette (`paintedShape`), applied with
    /// the window's last material options.
    pub fn set_window_shape(window: &gpui_kit::Window, shape: Option<GlassShape>, scale: f64) -> NativeMaterialState {
        let id = gpui_kit::Window::window_handle(window).window_id();
        WINDOWS.with(|w| {
            let mut map = w.borrow_mut();
            let entry = match map.entry(id) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => match NativeMaterial::of(window) {
                    Some(m) => e.insert(m),
                    None => return NativeMaterialState::default(),
                },
            };
            let m = entry;
            m.set_painted_shape(shape, scale)
        })
    }

    // ------------------------------------------------------------ shaped

    /// A sculpted surface's material (the edge dock's and the notch's
    /// windows): the classic vibrancy clipped by a mask, or shaped Liquid
    /// Glass that takes the outline itself.
    pub struct ShapedMaterial {
        window: Retained<AnyObject>,
        content: Retained<AnyObject>,
        vibrancy: Option<Retained<AnyObject>>,
        glass: Option<LiquidGlass>,
    }

    impl ShapedMaterial {
        pub fn of(window: &gpui_kit::Window) -> Option<ShapedMaterial> {
            let (window, content) = window_parts(window)?;
            Some(ShapedMaterial { window, content, vibrancy: None, glass: None })
        }

        /// `win.setVibrancy('hud' | null)` (no rounded mask: these windows
        /// are created with `roundedCorners: false`).
        pub fn set_vibrancy(&mut self, on: bool) {
            match (on, self.vibrancy.is_some()) {
                (true, false) => self.vibrancy = attach_vibrancy(ptr(&self.window), ptr(&self.content)),
                (false, true) => {
                    if let Some(v) = self.vibrancy.take() {
                        remove_view(&v);
                    }
                }
                _ => {}
            }
        }

        /// `createGlass(win)` → `createMacLiquidGlass(win, { shaped: true })`.
        pub fn create_glass(&mut self) -> Result<(), String> {
            if self.glass.is_none() {
                self.glass = Some(LiquidGlass::create_in(self.window.clone(), self.content.clone(), true)?);
            }
            Ok(())
        }

        pub fn glass(&mut self) -> Option<&mut LiquidGlass> {
            self.glass.as_mut()
        }

        pub fn has_glass(&self) -> bool {
            self.glass.is_some()
        }

        pub fn dispose_glass(&mut self) {
            if let Some(mut g) = self.glass.take() {
                g.dispose();
            }
        }

        /// `applyShapeMask(win, commands, width, height, display)`.
        pub fn mask(&self, commands: &[Cmd], width: f64, height: f64, scale: f64) -> bool {
            let ok = apply_vibrancy_mask(ptr(&self.window), &shape_mask(commands, width, height, scale), width, height);
            debug_dump("shaped", ptr(&self.window));
            ok
        }

        /// [`Self::mask`] once the window's queued frame change has landed
        /// (both go through [`crate::edge_dock::native::on_main_later`], in
        /// order): an `NSVisualEffectView` whose mask image is smaller than
        /// the view does not clip to it, so a mask committed for the next
        /// frame inside the window's previous, taller bounds showed a bare
        /// material slab below the card. Upstream applies bounds and mask
        /// together (`positionSurface`). `failed` is raised if it fails.
        pub fn mask_after_frame(
            &self,
            commands: &[Cmd],
            width: f64,
            height: f64,
            scale: f64,
            failed: std::rc::Rc<std::cell::Cell<bool>>,
        ) {
            let mask = shape_mask(commands, width, height, scale);
            let window = self.window.clone();
            crate::edge_dock::native::on_main_later(Box::new(move || {
                if !apply_vibrancy_mask(ptr(&window), &mask, width, height) {
                    failed.set(true);
                }
                debug_dump("shaped", ptr(&window));
            }));
        }

        /// `win.setHasShadow(on)`
        pub fn set_has_shadow(&self, on: bool) {
            if has_shadow(ptr(&self.window)) != on {
                unsafe {
                    let _: () = msg_send![&*self.window, setHasShadow: on];
                }
            }
        }
    }

    impl Drop for ShapedMaterial {
        fn drop(&mut self) {
            self.dispose_glass();
            self.set_vibrancy(false);
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod inert {
    use super::*;

    pub fn reduce_transparency() -> bool {
        false
    }
    pub fn high_contrast() -> bool {
        false
    }

    pub struct LiquidGlass {
        pub hardware_shade: bool,
    }
    impl LiquidGlass {
        pub fn update(&mut self, _: &GlassUpdate) -> Result<(), String> {
            Ok(())
        }
        pub fn dispose(&mut self) {}
    }

    /// Other platforms publish a transparent material (the Windows backdrop
    /// is [`super::WindowsBackdrop`]).
    pub struct NativeMaterial;
    impl NativeMaterial {
        pub fn of(_: &gpui_kit::Window) -> Option<NativeMaterial> {
            Some(NativeMaterial)
        }
        pub fn sync(&mut self, o: &MaterialOptions) -> NativeMaterialState {
            NativeMaterialState { dark_scheme: o.dark_scheme, ..Default::default() }
        }
        pub fn mask(&self, _: &GlassShape, _: f64) -> bool {
            false
        }
        pub fn state(&self) -> NativeMaterialState {
            NativeMaterialState::default()
        }
    }

    pub fn sync_window_material(_: &gpui_kit::Window, o: &MaterialOptions) -> NativeMaterialState {
        NativeMaterialState { dark_scheme: o.dark_scheme, ..Default::default() }
    }
    pub fn set_window_shape(_: &gpui_kit::Window, _: Option<GlassShape>, _: f64) -> NativeMaterialState {
        NativeMaterialState::default()
    }

    pub struct ShapedMaterial;
    impl ShapedMaterial {
        pub fn of(_: &gpui_kit::Window) -> Option<ShapedMaterial> {
            None
        }
        pub fn set_vibrancy(&mut self, _: bool) {}
        pub fn create_glass(&mut self) -> Result<(), String> {
            Err("NSGlassEffectView unavailable".into())
        }
        pub fn glass(&mut self) -> Option<&mut LiquidGlass> {
            None
        }
        pub fn has_glass(&self) -> bool {
            false
        }
        pub fn dispose_glass(&mut self) {}
        pub fn mask(&self, _: &[Cmd], _: f64, _: f64, _: f64) -> bool {
            false
        }
        pub fn mask_after_frame(&self, _: &[Cmd], _: f64, _: f64, _: f64, failed: std::rc::Rc<std::cell::Cell<bool>>) {
            failed.set(true);
        }
        pub fn set_has_shadow(&self, _: bool) {}
    }
}

/// `windowsBackdrop.js` (Windows only; compile-checked, unverified here).
#[cfg(windows)]
mod win {
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::ffi::c_void;

    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    use super::*;

    type Hwnd = isize;

    /// `DEFAULT_ACCENT_ARGB`
    pub const DEFAULT_ACCENT_ARGB: u32 = 0x3a23_2323;
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: i32 = 4;
    const DWM_BB_ENABLE: u32 = 0x1;
    const DWM_BB_BLURREGION: u32 = 0x2;
    const DWM_BB_TRANSITIONONMAXIMIZED: u32 = 0x4;
    const DWMWA_SYSTEMBACKDROP_TYPE: u32 = 38;
    // DWM_SYSTEMBACKDROP_TYPE: Electron's 'none' / 'mica' / 'acrylic' / 'tabbed'.
    const DWMSBT_NONE: u32 = 1;
    const DWMSBT_MAINWINDOW: u32 = 2;
    const DWMSBT_TRANSIENTWINDOW: u32 = 3;
    const DWMSBT_TABBEDWINDOW: u32 = 4;

    #[repr(C)]
    struct AccentPolicy {
        accent_state: i32,
        accent_flags: i32,
        gradient_color: u32,
        animation_id: i32,
    }
    #[repr(C)]
    struct CompositionData {
        attrib: u32,
        data: *mut c_void,
        size: usize,
    }
    #[repr(C)]
    struct BlurBehind {
        flags: u32,
        enable: i32,
        region: *mut c_void,
        transition_on_maximized: i32,
    }
    #[repr(C)]
    struct Margins {
        left: i32,
        right: i32,
        top: i32,
        bottom: i32,
    }
    #[repr(C)]
    struct OsVersionInfo {
        size: u32,
        major: u32,
        minor: u32,
        build: u32,
        platform: u32,
        csd: [u16; 128],
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowCompositionAttribute(hwnd: Hwnd, data: *const CompositionData) -> i32;
    }
    #[link(name = "dwmapi")]
    unsafe extern "system" {
        fn DwmEnableBlurBehindWindow(hwnd: Hwnd, blur: *const BlurBehind) -> i32;
        fn DwmExtendFrameIntoClientArea(hwnd: Hwnd, margins: *const Margins) -> i32;
        fn DwmSetWindowAttribute(hwnd: Hwnd, attribute: u32, value: *const c_void, size: u32) -> i32;
    }
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn CreateRectRgn(left: i32, top: i32, right: i32, bottom: i32) -> *mut c_void;
        fn DeleteObject(object: *mut c_void) -> i32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn RtlGetVersion(info: *mut OsVersionInfo) -> i32;
    }

    pub fn release() -> String {
        let mut info = OsVersionInfo {
            size: std::mem::size_of::<OsVersionInfo>() as u32,
            major: 0,
            minor: 0,
            build: 0,
            platform: 0,
            csd: [0; 128],
        };
        if unsafe { RtlGetVersion(&mut info) } != 0 {
            return String::new();
        }
        format!("{}.{}.{}", info.major, info.minor, info.build)
    }

    fn hwnd_of(window: &gpui_kit::Window) -> Option<Hwnd> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::Win32(h) = handle.as_raw() else { return None };
        Some(h.hwnd.get())
    }

    fn set_policy(hwnd: Hwnd, state: i32, argb: u32) -> bool {
        let mut accent = AccentPolicy { accent_state: state, accent_flags: 0, gradient_color: argb, animation_id: 0 };
        let data = CompositionData {
            attrib: WCA_ACCENT_POLICY,
            data: &mut accent as *mut AccentPolicy as *mut c_void,
            size: std::mem::size_of::<AccentPolicy>(),
        };
        unsafe { SetWindowCompositionAttribute(hwnd, &data) != 0 }
    }

    /// `createAccentApi().apply`: AccentBlurBehind.
    fn apply_accent(hwnd: Hwnd, argb: u32) -> bool {
        unsafe {
            let region = CreateRectRgn(0, 0, -1, -1);
            if region.is_null() {
                return false;
            }
            let blur = BlurBehind {
                flags: DWM_BB_ENABLE | DWM_BB_BLURREGION | DWM_BB_TRANSITIONONMAXIMIZED,
                enable: 1,
                region,
                transition_on_maximized: 1,
            };
            let ok = DwmEnableBlurBehindWindow(hwnd, &blur) >= 0
                && DwmExtendFrameIntoClientArea(hwnd, &Margins { left: -1, right: -1, top: -1, bottom: -1 }) >= 0
                && set_policy(hwnd, ACCENT_ENABLE_ACRYLICBLURBEHIND, argb);
            DeleteObject(region);
            ok
        }
    }

    /// `createAccentApi().clear`
    fn clear_accent(hwnd: Hwnd) -> bool {
        unsafe {
            let policy = set_policy(hwnd, 0, 0);
            let blur = DwmEnableBlurBehindWindow(
                hwnd,
                &BlurBehind {
                    flags: DWM_BB_ENABLE,
                    enable: 0,
                    region: std::ptr::null_mut(),
                    transition_on_maximized: 0,
                },
            );
            let frame = DwmExtendFrameIntoClientArea(hwnd, &Margins { left: 0, right: 0, top: 0, bottom: 0 });
            policy && blur >= 0 && frame >= 0
        }
    }

    /// `win.setBackgroundMaterial(material)`
    fn set_background_material(hwnd: Hwnd, material: &str) {
        let value = match material {
            "mica" => DWMSBT_MAINWINDOW,
            "acrylic" => DWMSBT_TRANSIENTWINDOW,
            "tabbed" => DWMSBT_TABBEDWINDOW,
            _ => DWMSBT_NONE,
        };
        unsafe {
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                &value as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    pub struct WindowsBackdrop {
        pub mode: &'static str,
        pub fallback: bool,
        pub accent_cleanup_pending: bool,
    }

    thread_local! {
        static STATES: RefCell<HashMap<gpui_kit::WindowId, WindowsBackdrop>> = RefCell::new(HashMap::new());
    }

    /// `syncWindowsBackdrop(win, { enabled, mode })`. The GPUI window must
    /// already be transparent (`setBackgroundColor('#00000000')`).
    pub fn sync_windows_backdrop(window: &mut gpui_kit::Window, enabled: bool, mode: &str) -> Option<WindowsBackdrop> {
        let hwnd = hwnd_of(window)?;
        let id = gpui_kit::Window::window_handle(window).window_id();
        let mut wanted = if enabled { normalize_windows_backdrop_mode(Some(mode)) } else { "transparent" };
        // Keep the saved preference; builds without Mica use Acrylic.
        if (wanted == WINDOWS_BACKDROP_MICA || wanted == WINDOWS_BACKDROP_MICA_ALT)
            && !supports_windows_mica(&release())
        {
            wanted = WINDOWS_BACKDROP_ACRYLIC;
        }
        let previous = STATES.with(|s| s.borrow().get(&id).cloned());
        if let Some(p) = &previous
            && p.mode == wanted
            && !p.accent_cleanup_pending
        {
            return previous;
        }
        if previous.as_ref().is_some_and(|p| p.mode == WINDOWS_BACKDROP_ACCENT || p.accent_cleanup_pending)
            && !clear_accent(hwnd)
        {
            eprintln!("[window] Accent cleanup failed; retaining the current material until the next sync");
            let state = WindowsBackdrop { accent_cleanup_pending: true, ..previous.clone()? };
            STATES.with(|s| s.borrow_mut().insert(id, state.clone()));
            return Some(state);
        }
        let mut fallback = false;
        let mut accent_cleanup_pending = false;
        if wanted == WINDOWS_BACKDROP_ACCENT {
            set_background_material(hwnd, "none");
            window.set_background_appearance(gpui_kit::WindowBackgroundAppearance::Transparent);
            if !apply_accent(hwnd, DEFAULT_ACCENT_ARGB) {
                accent_cleanup_pending = !clear_accent(hwnd);
                set_background_material(hwnd, "acrylic");
                eprintln!("[window] AccentBlurBehind unavailable; falling back to Acrylic");
                fallback = true;
            }
        } else if wanted != "transparent" {
            // Electron calls the Mica Alt backdrop "tabbed".
            set_background_material(hwnd, if wanted == WINDOWS_BACKDROP_MICA_ALT { "tabbed" } else { wanted });
        } else {
            set_background_material(hwnd, "none");
            window.set_background_appearance(gpui_kit::WindowBackgroundAppearance::Transparent);
        }
        let state = WindowsBackdrop { mode: wanted, fallback, accent_cleanup_pending };
        STATES.with(|s| s.borrow_mut().insert(id, state.clone()));
        Some(state)
    }

    /// `windowsAppliedBackdrop(win)`
    pub fn windows_applied_backdrop(window: &gpui_kit::Window) -> &'static str {
        let id = gpui_kit::Window::window_handle(window).window_id();
        STATES.with(|s| {
            s.borrow()
                .get(&id)
                .map(|p| if p.fallback { WINDOWS_BACKDROP_ACRYLIC } else { p.mode })
                .unwrap_or("transparent")
        })
    }

    /// `windowsBackdropFallback(win)`
    pub fn windows_backdrop_fallback(window: &gpui_kit::Window) -> bool {
        let id = gpui_kit::Window::window_handle(window).window_id();
        STATES.with(|s| s.borrow().get(&id).is_some_and(|p| p.fallback))
    }

    impl WindowsBackdrop {
        /// `refreshWindowsBackdrop(win)`: re-apply a system material after a reveal.
        pub fn refresh(window: &mut gpui_kit::Window) -> bool {
            let Some(hwnd) = hwnd_of(window) else { return false };
            let material = match windows_applied_backdrop(window) {
                "mica-alt" => "tabbed",
                "mica" => "mica",
                "acrylic" => "acrylic",
                _ => return false,
            };
            set_background_material(hwnd, "none");
            window.set_background_appearance(gpui_kit::WindowBackgroundAppearance::Transparent);
            set_background_material(hwnd, material);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    // macBackdropMode.test.js
    #[::core::prelude::v1::test]
    fn mac_backdrop_modes() {
        assert_eq!(normalize_mac_backdrop_mode(Some("liquid-glass")), "liquid-glass");
        assert_eq!(normalize_mac_backdrop_mode(Some("bogus")), "vibrancy");
        assert_eq!(normalize_mac_backdrop_mode(None), "vibrancy");
        assert_eq!(liquid_glass_style("liquid-glass-clear"), GlassStyle::Clear);
        assert_eq!(liquid_glass_style("vibrancy"), GlassStyle::Regular);
        assert_eq!(normalize_liquid_glass_tint(None, "liquid-glass"), 20.0);
        assert_eq!(normalize_liquid_glass_tint(Some(&json!("")), "liquid-glass-clear"), 35.0);
        assert_eq!(normalize_liquid_glass_tint(Some(&json!(150)), "liquid-glass"), 100.0);
        assert_eq!(normalize_liquid_glass_tint(Some(&json!("12")), "liquid-glass"), 12.0);
        assert_eq!(liquid_glass_tint(20.0, 50.0, "liquid-glass-clear"), 0.5);
        assert_eq!(liquid_glass_tint(20.0, 50.0, "liquid-glass"), 0.2);
        assert_eq!(normalize_edge_dock_backdrop_mode(Some("transparent")), "transparent");
        assert_eq!(normalize_edge_dock_backdrop_mode(Some("black")), "inherit");
        assert_eq!(edge_dock_backdrop_mode("liquid-glass", "inherit"), "liquid-glass");
        assert_eq!(edge_dock_backdrop_mode("liquid-glass", "transparent"), "liquid-glass");
        assert_eq!(edge_dock_backdrop_mode("liquid-glass", "vibrancy"), "vibrancy");
        assert_eq!(edge_dock_backdrop_mode("x", "black"), "vibrancy");
        let s = mac_appearance_state(true, "liquid-glass", false);
        assert!(!s.show_backdrop_control);
        assert_eq!(s.backdrop_mode, "liquid-glass");
        assert!(mac_appearance_state(true, "x", true).show_backdrop_control);
        assert!(!mac_appearance_state(false, "x", true).show_backdrop_control);
        assert_eq!(visible_style_choice("liquid-glass", false), "vibrancy");
        assert_eq!(visible_style_choice("liquid-glass", true), "liquid-glass");
    }

    // windowsBackdropMode.test.js / windowsGlass.test.js
    #[::core::prelude::v1::test]
    fn windows_backdrop_modes() {
        assert_eq!(normalize_windows_backdrop_mode(Some("mica-alt")), "mica-alt");
        assert_eq!(normalize_windows_backdrop_mode(Some("tabbed")), "acrylic");
        assert!(supports_windows_mica("10.0.22621"));
        assert!(!supports_windows_mica("10.0.22000"));
        assert!(!supports_windows_mica(""));
        let s = windows_appearance_state(true, "accent", true, "10.0.19045", "accent");
        assert!(s.show_backdrop_control && s.show_accent_note && s.square_corners);
        let s = windows_appearance_state(true, "mica", true, "10.0.22631", "mica");
        assert!(!s.show_accent_note && !s.square_corners);
        assert!(!windows_appearance_state(false, "mica", true, "", "").show_backdrop_control);
    }

    // nativeMaterialVisibility.test.js: the type a sync settles on.
    #[::core::prelude::v1::test]
    fn material_types() {
        assert_eq!(material_type(true, false, false, false), MaterialType::Vibrancy);
        assert_eq!(material_type(true, false, false, true), MaterialType::LiquidGlass);
        assert_eq!(material_type(false, false, false, false), MaterialType::Transparent);
        assert_eq!(material_type(true, true, false, false), MaterialType::Opaque);
        assert_eq!(material_type(true, false, true, false), MaterialType::Opaque);
        let state = NativeMaterialState { kind: MaterialType::Vibrancy, ..Default::default() };
        assert!(!state.uses_native_material());
        let state = NativeMaterialState { reduced_transparency: true, ..Default::default() };
        assert!(state.uses_native_material());
    }

    // macLiquidGlass.test.js: tint rules.
    #[::core::prelude::v1::test]
    fn tint_rules() {
        assert_eq!(resolve_tint(GlassStyle::Clear, None, None), (0.35, "#000000".into()));
        assert_eq!(resolve_tint(GlassStyle::Regular, None, Some("#ffffff")), (0.0, "#000000".into()));
        assert_eq!(resolve_tint(GlassStyle::Regular, Some(0.2), Some("#F0F0F0")), (0.2, "#F0F0F0".into()));
        assert_eq!(resolve_tint(GlassStyle::Clear, Some(0.4), Some("#ffffff")), (0.4, "#000000".into()));
        assert_eq!(resolve_tint(GlassStyle::Regular, Some(3.0), Some("bad")), (1.0, "#000000".into()));
        let stops = hardware_shade_stops(1.0);
        assert_eq!(stops[0], (0.0, 1.0));
        assert!((stops[3].1 - 0.23).abs() < 1e-9);
        assert_eq!(notch_glass_geometry(32.0, 100.0), (56.0, 106.0, 32.0, 132.0));
    }

    // mask.test.js: full coverage inside, zero outside, partial at edges.
    #[::core::prelude::v1::test]
    fn rasterizes_masks() {
        let square = vec![vec![(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)]];
        let (buf, w, h) = rasterize_mask(&square, 4.0, 4.0, 1.0);
        assert_eq!((w, h), (4, 4));
        let a = |x: usize, y: usize| buf[(y * w + x) * 4 + 3];
        assert_eq!(a(1, 1), 255);
        assert_eq!(a(2, 2), 255);
        assert_eq!(a(0, 0), 0);
        assert_eq!(a(3, 3), 0);
        let half = vec![vec![(0.5, 0.0), (2.0, 0.0), (2.0, 2.0), (0.5, 2.0)]];
        let (buf, w, _) = rasterize_mask(&half, 2.0, 2.0, 1.0);
        assert_eq!(buf[3], 128);
        assert_eq!(buf[(w + 1) * 4 + 3], 255);
        let (buf, w, h) = rasterize_mask(&square, 4.0, 4.0, 2.0);
        assert_eq!((w, h), (8, 8));
        assert_eq!(buf[(3 * w + 3) * 4 + 3], 255);
        assert!(buf.chunks(4).all(|p| p[0] == 0 && p[1] == 0 && p[2] == 0));
    }
}
