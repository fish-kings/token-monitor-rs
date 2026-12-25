//! Appearance settings: interface theme (presets, custom colours, follow
//! system), glass, depth, text size and fonts. Upstream keys and defaults
//! come from `settings/defaults.mts` + `settings/appearance.mts`; applying
//! them mirrors `applyAppearanceSettings` / `applyFontSettings` /
//! `applyThemeColors` in `renderer/app.js`.

use std::sync::{OnceLock, RwLock};

#[path = "appearance_extra.rs"]
pub mod extra;

use gpui_kit::component::{Theme, ThemeMode};
use gpui_kit::*;
use serde_json::{Map, Value};
use tm_core::theme_presets::{self as presets, Overrides, PaletteSlot, Scheme};

use crate::native::glass::{self, MaterialOptions, MaterialType, NativeMaterialState};
use crate::theme::{self, Tokens};

#[derive(Debug, Clone, PartialEq)]
pub struct AppearanceSettings {
    /// `themeColors`: the manual palette (only keys differing from Classic).
    pub theme_colors: Overrides,
    /// `themeBase`: the preset the manual palette started from.
    pub theme_base: String,
    /// `macGlassFollowSystem`: use the Light/Dark palettes by OS appearance.
    pub follow_system: bool,
    /// `macGlassLightColors` / `macGlassDarkColors`: edits on top of the
    /// Light/Dark presets while following the system.
    pub light_colors: Overrides,
    pub dark_colors: Overrides,
    /// `glassOpacity` (0–100)
    pub glass_opacity: f64,
    /// `glassBlur` (0–100, the "Depth" slider)
    pub glass_blur: f64,
    /// `systemGlass`: native blur behind the window, else transparent.
    pub system_glass: bool,
    /// `macBackdrop`: `vibrancy` | `liquid-glass` | `liquid-glass-clear`.
    pub mac_backdrop: String,
    /// `macGlassTint` / `macClearGlassTint` (0–100): each Liquid Glass
    /// style's native tint.
    pub mac_glass_tint: f64,
    pub mac_clear_glass_tint: f64,
    /// `windowsBackdrop`: `acrylic` | `accent` | `mica` | `mica-alt`.
    pub windows_backdrop: String,
    /// `textSize`: standard / larger / largest.
    pub text_size: String,
    /// `interfaceFontFamily` (CSS list, empty = app default).
    pub interface_font_family: String,
    /// `displayFontFamily` (CSS list, empty = follow interface).
    pub display_font_family: String,
    // Usage-display / title options upstream keeps with appearance. Read and
    // written so they round-trip; the views wire them up.
    /// `showCompactTotalTokens`
    pub show_compact_total_tokens: bool,
    /// `detailTokensUseCompactUnits`
    pub detail_tokens_use_compact_units: bool,
    /// `compactTokenUnits`: `western` | `localized`
    pub compact_token_units: String,
    /// `showLiveDot`
    pub show_live_dot: bool,
    /// `showLiveTokenRate`: the footer live-rate reading (M8d).
    pub show_live_token_rate: bool,
    /// `liveTokenRateScope`: `all` | `device`.
    pub live_token_rate_scope: String,
    /// `tokenRateMode`: `speed` (tok/s) | `burn` (TPM).
    pub token_rate_mode: String,
    /// `titleIconOnly`
    pub title_icon_only: bool,
    /// `backgroundImageOpacity` (0–100): the custom background image layer.
    pub background_image_opacity: f64,
    /// `reduceMotion`: `system` | `on` | `off` (`motionPreference.js`).
    pub reduce_motion: String,
    /// `tokenNumberAnimation`: `roll` | `count`.
    pub token_number_animation: String,
    /// `zoomFactor` (0.7–1.6): the main window's zoom (`clampZoom`).
    pub zoom_factor: f64,
    /// `vendorColors`: per-vendor colour overrides (`migrateVendorColors`).
    pub vendor_colors: Overrides,
    // Shell keys kept beside appearance so they round-trip with it (the
    // Settings UI for them is M11).
    /// `periodTabOrder`: the titlebar's custom range tabs (`fixedPeriodRanges`).
    pub period_tab_order: Vec<String>,
    /// `proxyUrl` / `noProxy` (`networkProxy.js`): the app-scoped proxy.
    pub proxy_url: String,
    pub no_proxy: String,
    /// `onboardingCompleted` / `onboardingVersion` (`onboardingState.mts`).
    pub onboarding_completed: bool,
    pub onboarding_version: u64,
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        Self {
            theme_colors: Overrides::new(),
            theme_base: "default".into(),
            follow_system: true,
            light_colors: Overrides::new(),
            dark_colors: Overrides::new(),
            glass_opacity: if cfg!(target_os = "linux") { 68.0 } else { 35.0 },
            glass_blur: 0.0,
            system_glass: true,
            mac_backdrop: glass::MAC_BACKDROP_VIBRANCY.into(),
            mac_glass_tint: 20.0,
            mac_clear_glass_tint: 35.0,
            windows_backdrop: glass::WINDOWS_BACKDROP_ACRYLIC.into(),
            text_size: "standard".into(),
            interface_font_family: String::new(),
            display_font_family: presets::DEFAULT_DISPLAY_FONT.into(),
            show_compact_total_tokens: false,
            detail_tokens_use_compact_units: false,
            compact_token_units: "western".into(),
            show_live_dot: true,
            show_live_token_rate: false,
            live_token_rate_scope: "all".into(),
            token_rate_mode: "speed".into(),
            title_icon_only: true,
            background_image_opacity: 28.0,
            reduce_motion: "system".into(),
            token_number_animation: "roll".into(),
            zoom_factor: 1.0,
            vendor_colors: Overrides::new(),
            period_tab_order: Vec::new(),
            proxy_url: String::new(),
            no_proxy: String::new(),
            onboarding_completed: false,
            onboarding_version: 0,
        }
    }
}

/// `motionPreference.normalize`
pub fn normalize_reduce_motion(value: Option<&str>) -> &'static str {
    match value.map(str::trim) {
        Some("on") => "on",
        Some("off") => "off",
        _ => "system",
    }
}

fn percent(value: Option<&Value>, fallback: f64) -> f64 {
    let n = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse().ok(),
        _ => None,
    };
    n.filter(|n| n.is_finite()).map(|n| n.clamp(0.0, 100.0)).unwrap_or(fallback)
}

fn overrides_json(o: &Overrides) -> Value {
    Value::Object(o.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
}

impl AppearanceSettings {
    /// Read from the saved settings object (upstream key names).
    pub fn from_json(saved: &Value) -> Self {
        let d = Self::default();
        let colors = |key: &str| presets::normalize_overrides(saved.get(key), &presets::INTERFACE_COLOR_KEYS);
        let theme_colors = colors("themeColors");
        let bool_or = |key: &str, fallback: bool| saved.get(key).and_then(Value::as_bool).unwrap_or(fallback);
        let str_of = |key: &str| saved.get(key).and_then(Value::as_str);
        Self {
            follow_system: bool_or("macGlassFollowSystem", presets::default_follow_system(&theme_colors)),
            theme_base: presets::normalize_theme_base(str_of("themeBase")).into(),
            theme_colors,
            light_colors: colors("macGlassLightColors"),
            dark_colors: colors("macGlassDarkColors"),
            glass_opacity: percent(saved.get("glassOpacity"), d.glass_opacity),
            glass_blur: percent(saved.get("glassBlur"), d.glass_blur),
            system_glass: bool_or("systemGlass", true),
            mac_backdrop: glass::normalize_mac_backdrop_mode(str_of("macBackdrop")).into(),
            mac_glass_tint: glass::normalize_liquid_glass_tint(
                saved.get("macGlassTint"),
                glass::MAC_BACKDROP_LIQUID_GLASS,
            ),
            mac_clear_glass_tint: glass::normalize_liquid_glass_tint(
                saved.get("macClearGlassTint"),
                glass::MAC_BACKDROP_LIQUID_GLASS_CLEAR,
            ),
            windows_backdrop: glass::normalize_windows_backdrop_mode(str_of("windowsBackdrop")).into(),
            text_size: presets::normalize_text_size(str_of("textSize")).into(),
            interface_font_family: presets::normalize_font_family(str_of("interfaceFontFamily").unwrap_or("")),
            display_font_family: match str_of("displayFontFamily") {
                Some(s) => presets::normalize_font_family(s),
                None => d.display_font_family,
            },
            show_compact_total_tokens: bool_or("showCompactTotalTokens", false),
            detail_tokens_use_compact_units: bool_or("detailTokensUseCompactUnits", false),
            compact_token_units: if str_of("compactTokenUnits") == Some("localized") { "localized" } else { "western" }
                .into(),
            show_live_dot: bool_or("showLiveDot", true),
            show_live_token_rate: bool_or("showLiveTokenRate", false),
            live_token_rate_scope: if str_of("liveTokenRateScope") == Some("device") { "device" } else { "all" }.into(),
            token_rate_mode: if str_of("tokenRateMode") == Some("burn") { "burn" } else { "speed" }.into(),
            title_icon_only: bool_or("titleIconOnly", true),
            background_image_opacity: percent(saved.get("backgroundImageOpacity"), 28.0),
            reduce_motion: normalize_reduce_motion(str_of("reduceMotion")).into(),
            token_number_animation: crate::notch::number_roll::normalize(str_of("tokenNumberAnimation")).into(),
            zoom_factor: extra::clamp_zoom(saved.get("zoomFactor")),
            vendor_colors: extra::migrate_vendor_colors(saved.get("vendorColors")),
            period_tab_order: crate::app::normalize_period_tab_order(saved.get("periodTabOrder")),
            proxy_url: str_of("proxyUrl").unwrap_or("").to_string(),
            no_proxy: str_of("noProxy").unwrap_or("").to_string(),
            onboarding_completed: bool_or("onboardingCompleted", false),
            onboarding_version: saved.get("onboardingVersion").and_then(Value::as_u64).unwrap_or(0),
        }
    }

    /// Write this section's keys into the settings object being saved.
    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("themeColors".into(), overrides_json(&self.theme_colors));
        out.insert("themeBase".into(), self.theme_base.clone().into());
        out.insert("macGlassFollowSystem".into(), self.follow_system.into());
        out.insert("macGlassLightColors".into(), overrides_json(&self.light_colors));
        out.insert("macGlassDarkColors".into(), overrides_json(&self.dark_colors));
        out.insert("glassOpacity".into(), json_number(self.glass_opacity));
        out.insert("glassBlur".into(), json_number(self.glass_blur));
        out.insert("systemGlass".into(), self.system_glass.into());
        out.insert("macBackdrop".into(), self.mac_backdrop.clone().into());
        out.insert("macGlassTint".into(), json_number(self.mac_glass_tint));
        out.insert("macClearGlassTint".into(), json_number(self.mac_clear_glass_tint));
        out.insert("windowsBackdrop".into(), self.windows_backdrop.clone().into());
        out.insert("textSize".into(), self.text_size.clone().into());
        out.insert("interfaceFontFamily".into(), self.interface_font_family.clone().into());
        out.insert("displayFontFamily".into(), self.display_font_family.clone().into());
        out.insert("showCompactTotalTokens".into(), self.show_compact_total_tokens.into());
        out.insert("detailTokensUseCompactUnits".into(), self.detail_tokens_use_compact_units.into());
        out.insert("compactTokenUnits".into(), self.compact_token_units.clone().into());
        out.insert("showLiveDot".into(), self.show_live_dot.into());
        out.insert("showLiveTokenRate".into(), self.show_live_token_rate.into());
        out.insert("liveTokenRateScope".into(), self.live_token_rate_scope.clone().into());
        out.insert("tokenRateMode".into(), self.token_rate_mode.clone().into());
        out.insert("titleIconOnly".into(), self.title_icon_only.into());
        out.insert("backgroundImageOpacity".into(), json_number(self.background_image_opacity));
        out.insert("reduceMotion".into(), self.reduce_motion.clone().into());
        out.insert("tokenNumberAnimation".into(), self.token_number_animation.clone().into());
        out.insert("zoomFactor".into(), json_number(self.zoom_factor));
        out.insert("vendorColors".into(), extra::vendor_colors_json(&self.vendor_colors));
        out.insert("periodTabOrder".into(), self.period_tab_order.clone().into());
        out.insert("proxyUrl".into(), self.proxy_url.clone().into());
        out.insert("noProxy".into(), self.no_proxy.clone().into());
        out.insert("onboardingCompleted".into(), self.onboarding_completed.into());
        out.insert("onboardingVersion".into(), self.onboarding_version.into());
    }

    // ------------------------------------------------------------ palettes

    /// The active palette slot for an OS appearance (`themePaletteKey`).
    pub fn slot(&self, scheme: Scheme) -> PaletteSlot {
        presets::palette_slot(self.follow_system, Some(scheme))
    }

    /// The saved overrides of a slot.
    pub fn saved(&self, slot: PaletteSlot) -> &Overrides {
        match slot {
            PaletteSlot::Manual => &self.theme_colors,
            PaletteSlot::SystemLight => &self.light_colors,
            PaletteSlot::SystemDark => &self.dark_colors,
        }
    }

    pub fn saved_mut(&mut self, slot: PaletteSlot) -> &mut Overrides {
        match slot {
            PaletteSlot::Manual => &mut self.theme_colors,
            PaletteSlot::SystemLight => &mut self.light_colors,
            PaletteSlot::SystemDark => &mut self.dark_colors,
        }
    }

    /// `themePalette(settings, slot)`
    pub fn palette(&self, slot: PaletteSlot) -> Overrides {
        presets::slot_palette(slot, self.saved(slot))
    }

    /// `commitThemeColors`: store a slot's overrides; a manual palette equal
    /// to a built-in theme becomes that theme.
    pub fn commit_colors(&mut self, slot: PaletteSlot, overrides: Overrides) {
        if slot == PaletteSlot::Manual
            && let Some(id) = presets::matching_preset_id(&overrides)
        {
            self.theme_base = id.into();
        }
        *self.saved_mut(slot) = overrides;
    }

    /// `selectThemePreset`
    pub fn select_preset(&mut self, id: &str) {
        if id == "system" {
            self.follow_system = true;
            return;
        }
        let Some(preset) = presets::preset(id) else { return };
        self.follow_system = false;
        self.theme_base = preset.id.into();
        self.theme_colors = presets::stored_theme_colors(&preset.colors);
    }

    /// `resetThemeColor`
    pub fn reset_color(&mut self, slot: PaletteSlot, key: &str) {
        let mut rest = self.saved(slot).clone();
        rest.remove(key);
        let next = if slot == PaletteSlot::Manual {
            let mut colors = presets::merge_theme_colors(&rest);
            let base = slot.base_colors(&self.theme_base);
            let mut map = colors.to_overrides();
            map.insert(key.into(), presets::hex(base.get(key).unwrap_or(0)));
            colors = presets::merge_theme_colors(&map);
            presets::stored_theme_colors(&colors)
        } else {
            rest
        };
        self.commit_colors(slot, next);
    }

    /// Set one colour of a slot (`saveThemeColor`).
    pub fn set_color(&mut self, slot: PaletteSlot, key: &str, value: u32) {
        let mut next = self.saved(slot).clone();
        next.insert(key.into(), presets::hex(value));
        self.commit_colors(slot, next);
    }

    /// The highlighted preset chip (`renderThemePresetChips`).
    pub fn active_preset(&self) -> Option<&'static str> {
        if self.follow_system { Some("system") } else { presets::matching_preset_id(&self.theme_colors) }
    }

    /// `appearanceSummary()`: the preset or "Custom", plus the number of
    /// custom vendor colours (`settings.summary.appearance`).
    pub fn summary(&self, scheme: Scheme) -> SharedString {
        let theme = match presets::matching_preset_id(&self.palette(self.slot(scheme))) {
            Some(id) => crate::i18n::t(&format!("settings.appearance.preset.{id}")),
            None => crate::i18n::t("settings.appearance.custom"),
        };
        let vendors = extra::normalized_overrides(&self.vendor_colors).len();
        if vendors > 0 {
            crate::i18n::t_with("settings.summary.appearance", &[("theme", &theme), ("vendors", &vendors.to_string())])
        } else {
            theme
        }
    }

    // ------------------------------------------------------------ apply

    /// The theme tokens these settings produce under an OS appearance.
    pub fn tokens(&self, scheme: Scheme, cx: &App) -> Tokens {
        let resolved = presets::resolve_theme(&self.palette(self.slot(scheme)));
        let (line_alpha, line_strong_alpha, control_alpha) = presets::depth_alphas(self.glass_blur);
        let (ui_font, display_font) =
            presets::resolve_effective_fonts(&self.interface_font_family, &self.display_font_family);
        Tokens {
            glass_rgb: resolved.glass,
            overlay_rgb: resolved.overlay,
            line_rgb: resolved.line,
            panel_rgb: resolved.panel,
            sunken_rgb: resolved.sunken,
            accent_rgb: resolved.accent,
            glass_alpha: presets::rendered_glass_opacity(self.glass_opacity, self.system_glass),
            line_alpha,
            line_strong_alpha,
            control_alpha,
            text: resolved.text,
            muted: resolved.muted,
            readable_muted: presets::mix(resolved.muted, resolved.text, 0.78),
            number: resolved.number,
            success: resolved.success,
            chart_rgb: resolved.chart,
            chart_bar_rgb: resolved.chart_bar,
            chart_heat: resolved.chart_heat,
            light: resolved.light,
            // `webContents.setZoomFactor`: GPUI has no runtime UI scale, so the
            // zoom scales the rem-based type (`ts`) on top of the text size.
            text_scale: presets::text_scale_for_size(Some(&self.text_size)) * self.zoom_factor as f32,
            ui_font: font_name(&ui_font, cx),
            display_font: font_name(&display_font, cx),
            ..Tokens::default()
        }
    }

    /// Compute the tokens for the window's OS appearance, install them and
    /// the window material, and re-render.
    pub fn apply(&self, window: &mut Window, cx: &mut App) {
        let scheme = scheme_of(window.appearance());
        *applied_scheme_cell().write().unwrap() = scheme;
        let tokens = self.tokens(scheme, cx);
        let tokens = self.material_tokens(tokens, &material_cell().read().unwrap().clone());
        let light = tokens.light;
        theme::set_tokens(tokens);
        extra::apply_vendor_overrides(&self.vendor_colors);
        *current().write().unwrap() = Some(self.clone());
        // The native material replaces GPUI's own blur (`applyNativeMaterial`).
        window.set_background_appearance(WindowBackgroundAppearance::Transparent);
        let material = self.sync_native_material(scheme, window);
        if material != *material_cell().read().unwrap() {
            *material_cell().write().unwrap() = material.clone();
            // `usesNativeMaterial`: Liquid Glass / Reduce Transparency own the
            // depth (`depth = 32`) and the shell's fill.
            let mut tokens = theme::tokens();
            tokens = self.material_tokens(tokens, &material);
            theme::set_tokens(tokens);
        }
        // Library components (text fields) follow the light/dark surface.
        let mode = if light { ThemeMode::Light } else { ThemeMode::Dark };
        if Theme::global(cx).mode != mode {
            Theme::change(mode, None, cx);
        }
        window.refresh();
    }

    /// The palette background a native tint follows (`palette.bg`).
    pub fn palette_bg(&self, scheme: Scheme) -> u32 {
        let palette = self.palette(self.slot(scheme));
        palette.get("bg").and_then(|v| presets::parse_hex(v)).unwrap_or(0x121212)
    }

    /// `nativeMaterialOptions(source)` for the main window.
    pub fn material_options(&self, scheme: Scheme) -> MaterialOptions {
        let bg = self.palette_bg(scheme);
        MaterialOptions {
            enabled: self.system_glass,
            opaque: false,
            liquid_glass: glass::is_liquid_glass_backdrop(&self.mac_backdrop),
            style: glass::liquid_glass_style(&self.mac_backdrop),
            tint_opacity: Some(self.liquid_glass_tint(&self.mac_backdrop)),
            tint_background: Some(presets::hex(bg)),
            dark_scheme: scheme == Scheme::Dark,
            reduced_transparency: glass::reduce_transparency(),
            high_contrast: glass::high_contrast(),
            dark: !presets::is_light(bg),
            radius: if crate::floating_bubble::is_collapsed() { 17.0 } else { 14.0 },
            shape: None,
        }
    }

    /// `liquidGlassTint(settings, mode)` (0–1).
    pub fn liquid_glass_tint(&self, mode: &str) -> f64 {
        glass::liquid_glass_tint(self.mac_glass_tint, self.mac_clear_glass_tint, mode)
    }

    /// `applyNativeMaterial()` for the main window: the macOS material and
    /// the Windows backdrop.
    fn sync_native_material(&self, scheme: Scheme, window: &mut Window) -> NativeMaterialState {
        let options = self.material_options(scheme);
        #[cfg_attr(not(feature = "driver"), allow(unused_mut))]
        let mut state = glass::sync_window_material(window, &options);
        // Driver builds: `TOKEN_MONITOR_FORCE_LIQUID_GLASS=1` publishes a Liquid
        // Glass material where AppKit has none (macOS < 26), so the chrome
        // restyle over it can be verified; the native glass layer is not drawn.
        #[cfg(feature = "driver")]
        if std::env::var_os("TOKEN_MONITOR_FORCE_LIQUID_GLASS").is_some()
            && state.kind == MaterialType::Vibrancy
            && glass::is_liquid_glass_backdrop(&self.mac_backdrop)
        {
            state.kind = MaterialType::LiquidGlass;
            state.liquid_glass_supported = true;
        }
        #[cfg(windows)]
        if let Some(applied) = glass::sync_windows_backdrop(window, source.system_glass, &source.windows_backdrop) {
            *windows_backdrop_cell().write().unwrap() =
                (if applied.fallback { glass::WINDOWS_BACKDROP_ACRYLIC } else { applied.mode }, applied.fallback);
        }
        state
    }

    /// Re-sync the material without recomputing the palette (shown,
    /// restored, hidden, minimized, focus changes).
    pub fn sync_current_material(window: &mut Window) {
        let settings = current().read().unwrap().clone();
        if let Some(settings) = settings {
            settings.sync_material(window);
        }
    }

    fn sync_material(&self, window: &mut Window) {
        let material = self.sync_native_material(applied_scheme(), window);
        if material != *material_cell().read().unwrap() {
            *material_cell().write().unwrap() = material.clone();
            theme::set_tokens(self.material_tokens(theme::tokens(), &material));
            window.refresh();
        }
    }

    /// `applyAppearanceSettings`: a system-managed material fixes the depth.
    fn material_tokens(&self, mut tokens: Tokens, material: &NativeMaterialState) -> Tokens {
        let blur = if material.uses_native_material() { 32.0 } else { self.glass_blur };
        let (line_alpha, line_strong_alpha, control_alpha) = presets::depth_alphas(blur);
        tokens.line_alpha = line_alpha;
        tokens.line_strong_alpha = line_strong_alpha;
        tokens.control_alpha = control_alpha;
        tokens
    }

    /// Apply at startup and re-apply whenever the OS appearance changes
    /// ("Follow system").
    pub fn install(&self, window: &mut Window, cx: &mut App) {
        self.apply(window, cx);
        window
            .observe_window_appearance(|window, cx| {
                let settings = current().read().unwrap().clone();
                if let Some(settings) = settings {
                    settings.apply(window, cx);
                }
            })
            .detach();
    }
}

fn windows_backdrop_cell() -> &'static RwLock<(&'static str, bool)> {
    static STATE: OnceLock<RwLock<(&'static str, bool)>> = OnceLock::new();
    STATE.get_or_init(|| RwLock::new(("transparent", false)))
}

/// The main window's `windowsAppliedBackdrop` and `windowsBackdropFallback`.
pub fn windows_backdrop_state() -> (&'static str, bool) {
    *windows_backdrop_cell().read().unwrap()
}

fn material_cell() -> &'static RwLock<NativeMaterialState> {
    static MATERIAL: OnceLock<RwLock<NativeMaterialState>> = OnceLock::new();
    MATERIAL.get_or_init(|| RwLock::new(NativeMaterialState::default()))
}

/// The main window's material (`appearance:nativeMaterial`).
pub fn native_material() -> NativeMaterialState {
    material_cell().read().unwrap().clone()
}

/// `.shell` background: clear over Liquid Glass, opaque glass under
/// Reduce Transparency or an opaque material (`styles.css`).
pub fn shell_background(glass: Rgba) -> Rgba {
    let m = native_material();
    match m.kind {
        MaterialType::LiquidGlass if !m.reduced_transparency => Rgba { a: 0.0, ..glass },
        _ if m.reduced_transparency || m.kind == MaterialType::Opaque => Rgba { a: 1.0, ..glass },
        _ => glass,
    }
}

fn json_number(n: f64) -> Value {
    if n.fract() == 0.0 { Value::from(n as i64) } else { Value::from(n) }
}

/// The settings last applied (read back by the appearance observer).
fn current() -> &'static RwLock<Option<AppearanceSettings>> {
    static CURRENT: OnceLock<RwLock<Option<AppearanceSettings>>> = OnceLock::new();
    CURRENT.get_or_init(|| RwLock::new(None))
}

fn applied_scheme_cell() -> &'static RwLock<Scheme> {
    static SCHEME: OnceLock<RwLock<Scheme>> = OnceLock::new();
    SCHEME.get_or_init(|| RwLock::new(Scheme::Dark))
}

/// The OS appearance the current tokens were computed for.
pub fn applied_scheme() -> Scheme {
    *applied_scheme_cell().read().unwrap()
}

pub fn scheme_of(appearance: WindowAppearance) -> Scheme {
    match appearance {
        WindowAppearance::Dark | WindowAppearance::VibrantDark => Scheme::Dark,
        _ => Scheme::Light,
    }
}

/// Map a CSS font-family list to a family GPUI can load: CSS generic and
/// system aliases map to the macOS faces, other names must be installed.
pub(crate) fn font_name(css: &str, cx: &App) -> SharedString {
    static INSTALLED: OnceLock<Vec<String>> = OnceLock::new();
    for family in presets::font_family_list(css) {
        match family.to_ascii_lowercase().as_str() {
            // SF Mono has no public family name; Menlo stands in.
            "ui-monospace" | "sfmono-regular" | "sf mono" | "monospace" => return "Menlo".into(),
            "-apple-system" | "blinkmacsystemfont" | "system-ui" | "sf pro display" | "sf pro" | "sf pro text"
            | "sans-serif" => return ".SystemUIFont".into(),
            "serif" => return "Times".into(),
            _ => {}
        }
        let installed = INSTALLED.get_or_init(|| cx.text_system().all_font_names());
        if let Some(name) = installed.iter().find(|n| n.eq_ignore_ascii_case(&family)) {
            return name.clone().into();
        }
    }
    ".SystemUIFont".into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn reads_and_writes_upstream_keys() {
        let saved = json!({
            "themeColors": { "accent": "#FF0000", "bogus": "#000000" },
            "glassOpacity": 150, "glassBlur": "20", "textSize": "larger",
            "displayFontFamily": "", "systemGlass": false
        });
        let a = AppearanceSettings::from_json(&saved);
        // A custom palette without the saved flag means a manual theme.
        assert!(!a.follow_system);
        assert_eq!(a.theme_colors.get("accent").map(String::as_str), Some("#ff0000"));
        assert_eq!((a.glass_opacity, a.glass_blur), (100.0, 20.0));
        assert_eq!(a.text_size, "larger");
        assert_eq!(a.display_font_family, "");
        let mut out = Map::new();
        a.write_json(&mut out);
        assert_eq!(AppearanceSettings::from_json(&Value::Object(out)), a);
        let d = AppearanceSettings::from_json(&json!({}));
        assert_eq!(d, AppearanceSettings::default());
    }

    #[::core::prelude::v1::test]
    fn presets_and_resets() {
        let mut a = AppearanceSettings::default();
        assert_eq!(a.active_preset(), Some("system"));
        a.select_preset("light");
        assert_eq!(a.active_preset(), Some("light"));
        assert_eq!(a.theme_base, "light");
        a.set_color(PaletteSlot::Manual, "accent", 0xff0000);
        assert_eq!(a.active_preset(), None);
        a.reset_color(PaletteSlot::Manual, "accent");
        assert_eq!(a.active_preset(), Some("light"));
        a.select_preset("system");
        a.set_color(PaletteSlot::SystemDark, "accent", 0x00ff00);
        assert_eq!(a.palette(PaletteSlot::SystemDark).get("bg").map(String::as_str), Some("#121212"));
        a.reset_color(PaletteSlot::SystemDark, "accent");
        assert!(a.dark_colors.is_empty());
    }
}
