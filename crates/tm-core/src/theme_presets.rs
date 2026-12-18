//! Appearance data and colour math, ported from upstream
//! `renderer/themePresets.js`, `appearanceColorPicker.js` (HSV maths),
//! `glassRendering.js`, `shared/fontSettings.js` and the glass/depth rules of
//! `applyAppearanceSettings` in `renderer/app.js`. Pure functions only.

use std::collections::BTreeMap;

use serde_json::Value;

/// `INTERFACE_COLOR_KEYS`, in upstream order.
pub const INTERFACE_COLOR_KEYS: [&str; 5] = ["accent", "chart", "bg", "text", "muted"];
/// The colour grid order (`renderThemeColorGrid`).
pub const COLOR_GRID_KEYS: [&str; 5] = ["bg", "text", "muted", "accent", "chart"];
const LEGACY_THEME_CODE_KEYS: [&str; 4] = ["accent", "bg", "text", "muted"];
const THEME_CODE_KEYS: [&str; 5] = ["accent", "bg", "text", "muted", "chart"];

/// Saved colour overrides: interface key → `#rrggbb` (lower case).
pub type Overrides = BTreeMap<String, String>;

/// A full interface palette (0xRRGGBB values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemeColors {
    pub accent: u32,
    pub chart: u32,
    pub bg: u32,
    pub text: u32,
    pub muted: u32,
}

impl ThemeColors {
    pub fn get(&self, key: &str) -> Option<u32> {
        Some(match key {
            "accent" => self.accent,
            "chart" => self.chart,
            "bg" => self.bg,
            "text" => self.text,
            "muted" => self.muted,
            _ => return None,
        })
    }

    fn set(&mut self, key: &str, value: u32) {
        match key {
            "accent" => self.accent = value,
            "chart" => self.chart = value,
            "bg" => self.bg = value,
            "text" => self.text = value,
            "muted" => self.muted = value,
            _ => {}
        }
    }

    /// Every key as an overrides map.
    pub fn to_overrides(&self) -> Overrides {
        INTERFACE_COLOR_KEYS.iter().map(|k| (k.to_string(), hex(self.get(k).unwrap_or(0)))).collect()
    }
}

/// `DEFAULT_THEME` (mirrors the `:root` values in styles.css).
pub const DEFAULT_THEME: ThemeColors =
    ThemeColors { accent: 0xb7ead4, chart: 0x73bdf5, bg: 0x303438, text: 0xeef5fb, muted: 0xa3adbb };

/// Preset surface triplets (overlay / line / panel / sunken).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Surfaces {
    pub overlay: u32,
    pub line: u32,
    pub panel: u32,
    pub sunken: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThemePreset {
    pub id: &'static str,
    /// Chip dot colour (`swatch || colors.accent`).
    pub swatch: u32,
    pub colors: ThemeColors,
    pub surfaces: Option<Surfaces>,
}

/// `THEME_PRESETS`, in chip order.
pub const THEME_PRESETS: [ThemePreset; 3] = [
    ThemePreset {
        id: "light",
        swatch: 0xffffff,
        colors: ThemeColors { accent: 0x1f1e1c, chart: 0x73bdf5, bg: 0xffffff, text: 0x1f1e1c, muted: 0x54524e },
        surfaces: Some(Surfaces { overlay: 0x1f1e1c, line: 0x1f1e1c, panel: 0xffffff, sunken: 0xbfbfbf }),
    },
    ThemePreset {
        id: "dark",
        swatch: 0x121212,
        colors: ThemeColors { accent: 0xecebe8, chart: 0x73bdf5, bg: 0x121212, text: 0xecebe8, muted: 0xa3a19f },
        surfaces: Some(Surfaces { overlay: 0xecebe8, line: 0xecebe8, panel: 0x1e1e1e, sunken: 0x060606 }),
    },
    ThemePreset { id: "default", swatch: DEFAULT_THEME.accent, colors: DEFAULT_THEME, surfaces: None },
];

pub fn preset(id: &str) -> Option<&'static ThemePreset> {
    THEME_PRESETS.iter().find(|p| p.id == id)
}

// Light-background surfaces (`LIGHT_*` in themePresets.js).
const LIGHT_OVERLAY_RGB: u32 = 0x0f1218;
const LIGHT_LINE_RGB: u32 = 0x181c24;
const LIGHT_PANEL_RGB: u32 = 0xffffff;
const LIGHT_SUNKEN_RGB: u32 = 0xbcc4ce;
const LIGHT_SUCCESS: u32 = 0x18794e;

// Dark `:root` defaults these fall back to.
pub const ROOT_OVERLAY_RGB: u32 = 0xffffff;
pub const ROOT_LINE_RGB: u32 = 0xe8eef4;
pub const ROOT_PANEL_RGB: u32 = 0x10151e;
pub const ROOT_SUNKEN_RGB: u32 = 0x04080d;
pub const ROOT_SUCCESS: u32 = 0xb7ead4;
pub const ROOT_NUMBER: u32 = 0xf3fbf7;
pub const ROOT_CHART_BAR: u32 = 0x6ab4f0;
/// `--chart-heat-1..4-rgb` defaults.
pub const ROOT_CHART_HEAT: [u32; 4] = [0x5aaaff, 0x78beff, 0x96d2ff, 0xb4e6ff];

/// `#rrggbb`
pub fn hex(value: u32) -> String {
    format!("#{:06x}", value & 0xffffff)
}

/// `isValidHex` + parse: `#` and six hex digits (surrounding space allowed).
pub fn parse_hex(value: &str) -> Option<u32> {
    let v = value.trim().strip_prefix('#')?;
    if v.len() != 6 || !v.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(v, 16).ok()
}

/// The colour picker's lenient parser (`parseHex`): the `#` is optional.
pub fn parse_hex_lenient(value: &str) -> Option<u32> {
    let v = value.trim();
    parse_hex(&format!("#{}", v.strip_prefix('#').unwrap_or(v)))
}

/// `normalizeOverrides`: keep valid hex entries for the allowed keys.
pub fn normalize_overrides(value: Option<&Value>, allowed: &[&str]) -> Overrides {
    let Some(Value::Object(map)) = value else { return Overrides::new() };
    map.iter()
        .filter(|(k, _)| allowed.contains(&k.as_str()))
        .filter_map(|(k, v)| v.as_str().and_then(parse_hex).map(|c| (k.clone(), hex(c))))
        .collect()
}

/// `mergeThemeColors`: defaults with valid overrides applied.
pub fn merge_theme_colors(overrides: &Overrides) -> ThemeColors {
    let mut colors = DEFAULT_THEME;
    for key in INTERFACE_COLOR_KEYS {
        if let Some(c) = overrides.get(key).and_then(|v| parse_hex(v)) {
            colors.set(key, c);
        }
    }
    colors
}

/// `normalizeThemeBase`
pub fn normalize_theme_base(value: Option<&str>) -> &'static str {
    THEME_PRESETS.iter().find(|p| Some(p.id) == value).map(|p| p.id).unwrap_or("default")
}

/// `defaultFollowSystemAppearance`: on unless a custom palette is saved.
pub fn default_follow_system(theme_colors: &Overrides) -> bool {
    theme_colors.is_empty()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Light,
    Dark,
}

/// Which saved palette is active (`themePaletteKey`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteSlot {
    /// `themeColors`: the manual palette.
    Manual,
    /// `macGlassLightColors`
    SystemLight,
    /// `macGlassDarkColors`
    SystemDark,
}

impl PaletteSlot {
    pub fn key(self) -> &'static str {
        match self {
            PaletteSlot::Manual => "themeColors",
            PaletteSlot::SystemLight => "macGlassLightColors",
            PaletteSlot::SystemDark => "macGlassDarkColors",
        }
    }

    /// The colours a per-colour reset restores (`themeBaseColors`).
    pub fn base_colors(self, theme_base: &str) -> ThemeColors {
        let id = match self {
            PaletteSlot::Manual => normalize_theme_base(Some(theme_base)),
            PaletteSlot::SystemLight => "light",
            PaletteSlot::SystemDark => "dark",
        };
        preset(id).map(|p| p.colors).unwrap_or(DEFAULT_THEME)
    }
}

pub fn palette_slot(follow_system: bool, scheme: Option<Scheme>) -> PaletteSlot {
    match (follow_system, scheme) {
        (true, Some(Scheme::Dark)) => PaletteSlot::SystemDark,
        (true, Some(Scheme::Light)) => PaletteSlot::SystemLight,
        _ => PaletteSlot::Manual,
    }
}

/// `themePalette`: the overrides for a slot. System slots start from the
/// light/dark preset.
pub fn slot_palette(slot: PaletteSlot, saved: &Overrides) -> Overrides {
    match slot {
        PaletteSlot::Manual => saved.clone(),
        PaletteSlot::SystemLight | PaletteSlot::SystemDark => {
            let id = if slot == PaletteSlot::SystemDark { "dark" } else { "light" };
            let mut out = preset(id).map(|p| p.colors.to_overrides()).unwrap_or_default();
            out.extend(saved.iter().map(|(k, v)| (k.clone(), v.clone())));
            out
        }
    }
}

/// `matchingThemePresetId`: the shipped palette these overrides equal.
pub fn matching_preset_id(overrides: &Overrides) -> Option<&'static str> {
    let resolved = merge_theme_colors(overrides);
    THEME_PRESETS.iter().find(|p| p.colors == resolved).map(|p| p.id)
}

/// `storedThemeColors`: only the keys that differ from Classic.
pub fn stored_theme_colors(colors: &ThemeColors) -> Overrides {
    INTERFACE_COLOR_KEYS
        .iter()
        .filter(|k| colors.get(k) != DEFAULT_THEME.get(k))
        .map(|k| (k.to_string(), hex(colors.get(k).unwrap_or(0))))
        .collect()
}

/// `encodeThemeCode`: `TM1-…` (four fields) unless the chart colour is custom.
pub fn encode_theme_code(overrides: &Overrides) -> String {
    let colors = merge_theme_colors(overrides);
    let custom_chart = colors.chart != DEFAULT_THEME.chart;
    let keys: &[&str] = if custom_chart { &THEME_CODE_KEYS } else { &LEGACY_THEME_CODE_KEYS };
    let fields: Vec<String> = keys.iter().map(|k| format!("{:06X}", colors.get(k).unwrap_or(0))).collect();
    format!("{}-{}", if custom_chart { "TM2" } else { "TM1" }, fields.join("-"))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThemeCodeError {
    Invalid,
    UnsupportedVersion,
}

/// `decodeThemeCode`: the colours and the canonical code.
pub fn decode_theme_code(value: &str) -> Result<(Overrides, String), ThemeCodeError> {
    let code = value.trim();
    // /^TM(\d+)(?:-|$)/i
    let version = code
        .get(..2)
        .filter(|p| p.eq_ignore_ascii_case("tm"))
        .map(|_| code[2..].chars().take_while(char::is_ascii_digit).collect::<String>())
        .filter(|digits| !digits.is_empty() && matches!(code[2 + digits.len()..].chars().next(), None | Some('-')));
    if let Some(v) = &version
        && v != "1"
        && v != "2"
    {
        return Err(ThemeCodeError::UnsupportedVersion);
    }
    let Some(version) = version else { return Err(ThemeCodeError::Invalid) };
    let keys: &[&str] = if version == "2" { &THEME_CODE_KEYS } else { &LEGACY_THEME_CODE_KEYS };
    let fields: Vec<&str> = code.split('-').collect();
    if fields.len() != keys.len() + 1
        || fields[1..].iter().any(|f| f.len() != 6 || !f.chars().all(|c| c.is_ascii_hexdigit()))
    {
        return Err(ThemeCodeError::Invalid);
    }
    let colors: Overrides =
        keys.iter().zip(&fields[1..]).map(|(k, f)| (k.to_string(), format!("#{}", f.to_ascii_lowercase()))).collect();
    let code = encode_theme_code(&colors);
    Ok((colors, code))
}

fn channels(c: u32) -> [u32; 3] {
    [(c >> 16) & 0xff, (c >> 8) & 0xff, c & 0xff]
}

fn from_channels([r, g, b]: [u32; 3]) -> u32 {
    (r << 16) | (g << 8) | b
}

/// `isLightHex`: perceived brightness above 0.6.
pub fn is_light(c: u32) -> bool {
    let [r, g, b] = channels(c);
    (0.299 * r as f64 + 0.587 * g as f64 + 0.114 * b as f64) / 255.0 > 0.6
}

/// `color-mix(in srgb, a p, b)`
pub fn mix(a: u32, b: u32, p: f64) -> u32 {
    let (ca, cb) = (channels(a), channels(b));
    from_channels([0, 1, 2].map(|i| (ca[i] as f64 * p + cb[i] as f64 * (1.0 - p)).round() as u32))
}

/// The resolved CSS custom properties (`themeCssVarEntries` applied over
/// the `:root` defaults).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ResolvedTheme {
    pub accent: u32,
    pub glass: u32,
    pub text: u32,
    pub number: u32,
    pub muted: u32,
    /// `--chart-rgb`
    pub chart: u32,
    /// `--chart-bar`
    pub chart_bar: u32,
    /// `--chart-heat-1..4-rgb`
    pub chart_heat: [u32; 4],
    pub overlay: u32,
    pub line: u32,
    pub panel: u32,
    pub sunken: u32,
    pub success: u32,
    /// `color-scheme: light`
    pub light: bool,
}

pub fn resolve_theme(overrides: &Overrides) -> ResolvedTheme {
    let get = |k: &str| overrides.get(k).and_then(|v| parse_hex(v));
    let bg = get("bg");
    let light = bg.is_some_and(is_light);
    let surfaces = bg.and_then(|bg| THEME_PRESETS.iter().find(|p| p.surfaces.is_some() && p.colors.bg == bg)?.surfaces);
    let custom_chart = get("chart").filter(|c| *c != DEFAULT_THEME.chart);
    let chart_heat = match custom_chart {
        Some(c) => [1, 2, 3, 4].map(|level| {
            let tint = (level - 1) as f64 * 0.18;
            from_channels(channels(c).map(|ch| (ch as f64 + (255.0 - ch as f64) * tint).round() as u32))
        }),
        None => ROOT_CHART_HEAT,
    };
    let pick =
        |surface: Option<u32>, light_value: u32, root: u32| surface.unwrap_or(if light { light_value } else { root });
    ResolvedTheme {
        accent: get("accent").unwrap_or(DEFAULT_THEME.accent),
        glass: bg.unwrap_or(DEFAULT_THEME.bg),
        text: get("text").unwrap_or(DEFAULT_THEME.text),
        number: get("text").unwrap_or(ROOT_NUMBER),
        muted: get("muted").unwrap_or(DEFAULT_THEME.muted),
        chart: custom_chart.unwrap_or(DEFAULT_THEME.chart),
        chart_bar: custom_chart.unwrap_or(ROOT_CHART_BAR),
        chart_heat,
        overlay: pick(surfaces.map(|s| s.overlay), LIGHT_OVERLAY_RGB, ROOT_OVERLAY_RGB),
        line: pick(surfaces.map(|s| s.line), LIGHT_LINE_RGB, ROOT_LINE_RGB),
        panel: pick(surfaces.map(|s| s.panel), LIGHT_PANEL_RGB, ROOT_PANEL_RGB),
        sunken: pick(surfaces.map(|s| s.sunken), LIGHT_SUNKEN_RGB, ROOT_SUNKEN_RGB),
        success: if light { LIGHT_SUCCESS } else { ROOT_SUCCESS },
        light,
    }
}

// ---------------------------------------------------------------- colour picker

/// Hue (0–360), saturation and value (0–1).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hsv {
    pub hue: f64,
    pub saturation: f64,
    pub value: f64,
}

/// `hexToHsv`
pub fn to_hsv(c: u32) -> Hsv {
    let [r, g, b] = channels(c).map(|ch| ch as f64 / 255.0);
    let value = r.max(g).max(b);
    let delta = value - r.min(g).min(b);
    let sector = if delta == 0.0 {
        0.0
    } else if value == r {
        (g - b) / delta
    } else if value == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    };
    Hsv { hue: (sector * 60.0 + 360.0) % 360.0, saturation: if value > 0.0 { delta / value } else { 0.0 }, value }
}

/// `hsvToHex`
pub fn from_hsv(hsv: Hsv) -> u32 {
    let hue = hsv.hue.clamp(0.0, 359.999);
    let (s, v) = (hsv.saturation.clamp(0.0, 1.0), hsv.value.clamp(0.0, 1.0));
    let chroma = v * s;
    let secondary = chroma * (1.0 - ((hue / 60.0) % 2.0 - 1.0).abs());
    let offset = v - chroma;
    let rgb = match (hue / 60.0).floor() as u32 {
        0 => [chroma, secondary, 0.0],
        1 => [secondary, chroma, 0.0],
        2 => [0.0, chroma, secondary],
        3 => [0.0, secondary, chroma],
        4 => [secondary, 0.0, chroma],
        _ => [chroma, 0.0, secondary],
    };
    from_channels(rgb.map(|ch| ((ch + offset) * 255.0).round() as u32))
}

/// `r, g, b` (the picker's RGB readout).
pub fn rgb_triplet(c: u32) -> String {
    let [r, g, b] = channels(c);
    format!("{r}, {g}, {b}")
}

// ---------------------------------------------------------------- glass

/// `renderedGlassOpacity` (0–1): `glassOpacity` percent, default 35. A
/// transparent window on macOS keeps at least 5%.
pub fn rendered_glass_opacity(glass_opacity: f64, system_glass: bool) -> f32 {
    let opacity = (if glass_opacity.is_finite() { glass_opacity } else { 35.0 }).clamp(0.0, 100.0) / 100.0;
    let floor = !system_glass && cfg!(target_os = "macos") && opacity < 0.05;
    if floor { 0.05 } else { opacity as f32 }
}

/// `--line-alpha`, `--line-strong-alpha`, `--control-alpha` from the Depth
/// slider (`glassBlur`, 0–100).
pub fn depth_alphas(glass_blur: f64) -> (f32, f32, f32) {
    let depth = (if glass_blur.is_finite() { glass_blur } else { 0.0 }).clamp(0.0, 100.0) / 100.0;
    ((0.1 + depth * 0.09) as f32, (0.18 + depth * 0.14) as f32, (0.03 + depth * 0.045) as f32)
}

// ---------------------------------------------------------------- fonts

pub const DEFAULT_INTERFACE_FONT: &str =
    "ui-monospace, SFMono-Regular, Menlo, Consolas, \"Liberation Mono\", monospace";
pub const DEFAULT_DISPLAY_FONT: &str =
    "-apple-system, BlinkMacSystemFont, \"SF Pro Display\", \"Segoe UI\", sans-serif";
pub const SYSTEM_UI_FONT: &str = "system-ui, -apple-system, BlinkMacSystemFont, \"Segoe UI\", sans-serif";
/// `FONT_PRESETS` (`app` is the empty string).
pub const FONT_PRESETS: [(&str, &str); 3] = [("app", ""), ("system", SYSTEM_UI_FONT), ("mono", DEFAULT_INTERFACE_FONT)];
pub const MAX_FONT_FAMILY_LENGTH: usize = 160;

/// `TEXT_SIZE_SCALES`
pub const TEXT_SIZES: [(&str, f32); 3] = [("standard", 1.0), ("larger", 1.1), ("largest", 1.2)];

pub fn normalize_text_size(value: Option<&str>) -> &'static str {
    TEXT_SIZES.iter().find(|(id, _)| Some(*id) == value).map(|(id, _)| *id).unwrap_or("standard")
}

pub fn text_scale_for_size(value: Option<&str>) -> f32 {
    let id = normalize_text_size(value);
    TEXT_SIZES.iter().find(|(i, _)| *i == id).map(|(_, s)| *s).unwrap_or(1.0)
}

/// `normalizeFontFamily`: trimmed, whitespace collapsed; empty when too long
/// or containing declaration/control characters.
pub fn normalize_font_family(value: &str) -> String {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() || normalized.chars().count() > MAX_FONT_FAMILY_LENGTH {
        return String::new();
    }
    if normalized.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}' || ";{}<>".contains(c)) {
        return String::new();
    }
    normalized
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontRole {
    Interface,
    Display,
}

/// `presetForFontFamily`
pub fn preset_for_font_family(value: &str, role: FontRole) -> &'static str {
    let normalized = normalize_font_family(value);
    if role == FontRole::Display && normalized == DEFAULT_DISPLAY_FONT {
        return "app";
    }
    for (preset, family) in FONT_PRESETS {
        if role == FontRole::Display && preset == "app" {
            continue;
        }
        if normalized == family {
            return preset;
        }
    }
    if !normalized.is_empty() {
        "custom"
    } else if role == FontRole::Display {
        "follow"
    } else {
        "app"
    }
}

/// `fontFamilyForPreset`
pub fn font_family_for_preset(preset: &str, custom: &str, role: FontRole) -> String {
    match preset {
        "custom" => normalize_font_family(custom),
        "follow" => String::new(),
        "app" if role == FontRole::Display => DEFAULT_DISPLAY_FONT.to_string(),
        _ => FONT_PRESETS.iter().find(|(p, _)| *p == preset).map(|(_, f)| f.to_string()).unwrap_or_default(),
    }
}

/// `resolveEffectiveFontSettings` (no Windows Han prefix): the CSS
/// font-family lists for `--ui-font` and `--display-font`.
pub fn resolve_effective_fonts(interface: &str, display: &str) -> (String, String) {
    let interface = Some(normalize_font_family(interface))
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| DEFAULT_INTERFACE_FONT.to_string());
    let display_pref = normalize_font_family(display);
    let display = if display_pref.is_empty() { interface.clone() } else { display_pref };
    (interface, display)
}

/// The families of a CSS font-family list, unquoted.
pub fn font_family_list(css: &str) -> Vec<String> {
    css.split(',')
        .map(|f| f.trim().trim_matches(|c| c == '"' || c == '\'').trim().to_string())
        .filter(|f| !f.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ov(pairs: &[(&str, &str)]) -> Overrides {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn overrides_normalize() {
        let saved = json!({ "accent": " #ABCDEF ", "bg": "red", "text": "#12345", "nope": "#000000" });
        assert_eq!(normalize_overrides(Some(&saved), &INTERFACE_COLOR_KEYS), ov(&[("accent", "#abcdef")]));
        assert!(normalize_overrides(Some(&json!("x")), &INTERFACE_COLOR_KEYS).is_empty());
    }

    #[test]
    fn presets_and_slots() {
        assert_eq!(matching_preset_id(&Overrides::new()), Some("default"));
        assert_eq!(matching_preset_id(&preset("light").unwrap().colors.to_overrides()), Some("light"));
        assert_eq!(matching_preset_id(&ov(&[("accent", "#ff0000")])), None);
        assert_eq!(stored_theme_colors(&DEFAULT_THEME), Overrides::new());
        assert_eq!(stored_theme_colors(&preset("dark").unwrap().colors).len(), 4);
        assert_eq!(palette_slot(true, Some(Scheme::Dark)), PaletteSlot::SystemDark);
        assert_eq!(palette_slot(false, Some(Scheme::Dark)), PaletteSlot::Manual);
        assert_eq!(palette_slot(true, None), PaletteSlot::Manual);
        let dark = slot_palette(PaletteSlot::SystemDark, &ov(&[("accent", "#ff0000")]));
        assert_eq!(dark.get("bg").map(String::as_str), Some("#121212"));
        assert_eq!(dark.get("accent").map(String::as_str), Some("#ff0000"));
        assert_eq!(normalize_theme_base(Some("bogus")), "default");
        assert!(default_follow_system(&Overrides::new()));
        assert!(!default_follow_system(&ov(&[("bg", "#000000")])));
    }

    #[test]
    fn theme_codes_round_trip() {
        assert_eq!(encode_theme_code(&Overrides::new()), "TM1-B7EAD4-303438-EEF5FB-A3ADBB");
        let custom = ov(&[("chart", "#ff8800")]);
        let code = encode_theme_code(&custom);
        assert_eq!(code, "TM2-B7EAD4-303438-EEF5FB-A3ADBB-FF8800");
        let (colors, canonical) = decode_theme_code(&code.to_lowercase()).unwrap();
        assert_eq!(canonical, code);
        assert_eq!(colors.get("chart").map(String::as_str), Some("#ff8800"));
        assert_eq!(decode_theme_code("TM3-000000"), Err(ThemeCodeError::UnsupportedVersion));
        assert_eq!(decode_theme_code("TM1-00"), Err(ThemeCodeError::Invalid));
        assert_eq!(decode_theme_code("hello"), Err(ThemeCodeError::Invalid));
        assert_eq!(decode_theme_code("TM12x"), Err(ThemeCodeError::Invalid));
    }

    #[test]
    fn resolves_css_vars() {
        let root = resolve_theme(&Overrides::new());
        assert_eq!((root.glass, root.overlay, root.number, root.chart_bar), (0x303438, 0xffffff, 0xf3fbf7, 0x6ab4f0));
        assert!(!root.light);
        let light = resolve_theme(&preset("light").unwrap().colors.to_overrides());
        assert!(light.light);
        assert_eq!(
            (light.overlay, light.sunken, light.success, light.number),
            (0x1f1e1c, 0xbfbfbf, 0x18794e, 0x1f1e1c)
        );
        // A custom pale background uses the generic light surfaces.
        let pale = resolve_theme(&ov(&[("bg", "#f0f0f0")]));
        assert_eq!((pale.overlay, pale.panel), (0x0f1218, 0xffffff));
        let chart = resolve_theme(&ov(&[("chart", "#000000")]));
        assert_eq!(chart.chart_heat, [0x000000, 0x2e2e2e, 0x5c5c5c, 0x8a8a8a]);
        assert_eq!(chart.chart_bar, 0x000000);
        assert_eq!(mix(DEFAULT_THEME.muted, DEFAULT_THEME.text, 0.78), 0xb4bdc9);
    }

    #[test]
    fn hsv_round_trip() {
        for c in [0x000000, 0xffffff, 0xb7ead4, 0x73bdf5, 0xff0000, 0x00ff00, 0x0000ff, 0x123456] {
            assert_eq!(from_hsv(to_hsv(c)), c, "{c:06x}");
        }
        assert_eq!(parse_hex_lenient("abcdef"), Some(0xabcdef));
        assert_eq!(rgb_triplet(0x0a0b0c), "10, 11, 12");
    }

    #[test]
    fn glass_and_depth() {
        assert_eq!(rendered_glass_opacity(35.0, true), 0.35);
        assert_eq!(rendered_glass_opacity(250.0, true), 1.0);
        assert_eq!(depth_alphas(0.0), (0.1, 0.18, 0.03));
    }

    #[test]
    fn font_settings() {
        assert_eq!(text_scale_for_size(Some("larger")), 1.1);
        assert_eq!(text_scale_for_size(Some("huge")), 1.0);
        assert_eq!(normalize_font_family("  Fira   Code "), "Fira Code");
        assert_eq!(normalize_font_family("a; b"), "");
        assert_eq!(preset_for_font_family("", FontRole::Interface), "app");
        assert_eq!(preset_for_font_family("", FontRole::Display), "follow");
        assert_eq!(preset_for_font_family(DEFAULT_DISPLAY_FONT, FontRole::Display), "app");
        assert_eq!(preset_for_font_family(SYSTEM_UI_FONT, FontRole::Interface), "system");
        assert_eq!(preset_for_font_family("Inter", FontRole::Interface), "custom");
        assert_eq!(font_family_for_preset("app", "", FontRole::Display), DEFAULT_DISPLAY_FONT);
        assert_eq!(font_family_for_preset("app", "", FontRole::Interface), "");
        assert_eq!(font_family_for_preset("custom", " Inter ", FontRole::Interface), "Inter");
        let (ui, display) = resolve_effective_fonts("", "");
        assert_eq!((ui.as_str(), display.as_str()), (DEFAULT_INTERFACE_FONT, DEFAULT_INTERFACE_FONT));
        assert_eq!(font_family_list("\"SF Pro\", Menlo"), vec!["SF Pro", "Menlo"]);
    }
}
