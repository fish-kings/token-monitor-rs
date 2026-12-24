//! Appearance keys added in M11: `zoomFactor` (window zoom + the Cmd/Ctrl
//! `=`/`-`/`0` shortcuts, `windowPreferences.mts` `clampZoom` and main.js
//! `setZoomFactor` / `handleZoomShortcut`) and `vendorColors` (the Vendor
//! Colours card, `appearance.mts` `migrateVendorColors`, renderer
//! `applyVendorColorOverrides` / `mergeVendorColors`).
//!
//! The vendor overrides are mirrored into a process-wide map whenever the
//! appearance is applied, so every colour consumer (rows, charts, notch,
//! limits history) reads them through [`vendor_override`] / [`model_paint`]
//! the way upstream's renderers share the mutated `clientColors` map.

use std::collections::BTreeMap;
use std::sync::{OnceLock, RwLock};

use gpui_kit::*;
use serde_json::{Map, Value};
use tm_core::catalog::{self, BarPaint};
use tm_core::theme_presets as presets;

use crate::app::TokenMonitor;

// ------------------------------------------------------------------ zoom

/// `ZOOM_LIMITS`
pub const ZOOM_MIN: f64 = 0.7;
pub const ZOOM_MAX: f64 = 1.6;
pub const ZOOM_STEP: f64 = 0.1;

/// `clampZoom(value)`: finite, 0.7–1.6, two decimals; anything else is 1.
pub fn clamp_zoom(value: Option<&Value>) -> f64 {
    let n = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::Null) => Some(0.0),
        _ => None,
    };
    match n.filter(|n| n.is_finite()) {
        Some(n) => clamp_zoom_f64(n),
        None => 1.0,
    }
}

pub fn clamp_zoom_f64(n: f64) -> f64 {
    if !n.is_finite() {
        return 1.0;
    }
    ((n * 100.0).round() / 100.0).clamp(ZOOM_MIN, ZOOM_MAX)
}

/// `handleZoomShortcut`: Cmd/Ctrl `=`/`+` and `-`/`_` step the zoom by 0.1,
/// `0` resets it (main window only).
pub fn install_zoom_shortcuts(monitor: &Entity<TokenMonitor>, window: &mut Window, cx: &mut App) {
    let main_id = window.window_handle().window_id();
    monitor.update(cx, |_, cx| {
        cx.observe_keystrokes(move |this: &mut TokenMonitor, event, window, cx| {
            if window.window_handle().window_id() != main_id {
                return;
            }
            let k = &event.keystroke;
            if !(k.modifiers.platform || k.modifiers.control) {
                return;
            }
            let current = this.settings.appearance.zoom_factor;
            let next = match k.key.as_str() {
                "=" | "+" => current + ZOOM_STEP,
                "-" | "_" => current - ZOOM_STEP,
                "0" => 1.0,
                _ => return,
            };
            this.set_zoom_factor(next, window, cx);
        })
        .detach();
    });
}

impl TokenMonitor {
    /// `setZoomFactor(value)`: store the clamped zoom, re-apply, save.
    pub(crate) fn set_zoom_factor(&mut self, value: f64, window: &mut Window, cx: &mut Context<Self>) {
        let next = clamp_zoom_f64(value);
        if next == self.settings.appearance.zoom_factor {
            return;
        }
        self.settings.appearance.zoom_factor = next;
        self.settings.appearance.apply(window, cx);
        self.save_settings();
        cx.notify();
    }
}

// ------------------------------------------------------------------ vendors

/// The vendor whose client mark keeps its own artwork colour
/// (`CLIENT_PRESENTATION`): an override paints the model vendor only.
const CLIENT_PRESENTATION: &[&str] = &["gemini"];

/// `migrateVendorColors(value)`: a plain object; `kilocode` → `kilo`,
/// `micode` → `mimo`. Values are kept when they are valid colours; ids are
/// filtered only where they are used (`normalizeOverrides(…, VENDOR_IDS)`),
/// so an override for a vendor this build does not list survives a save.
pub fn migrate_vendor_colors(value: Option<&Value>) -> presets::Overrides {
    let Some(Value::Object(map)) = value else { return presets::Overrides::new() };
    let mut colors: Map<String, Value> = map.clone();
    if !colors.contains_key("kilo")
        && let Some(v) = colors.get("kilocode").cloned()
    {
        colors.insert("kilo".into(), v);
    }
    colors.remove("kilocode");
    if !colors.contains_key("mimo")
        && let Some(v) = colors.get("micode").cloned()
    {
        colors.insert("mimo".into(), v);
    }
    colors.remove("micode");
    colors
        .iter()
        .filter_map(|(k, v)| v.as_str().and_then(presets::parse_hex).map(|c| (k.clone(), presets::hex(c))))
        .collect()
}

pub fn vendor_colors_json(colors: &presets::Overrides) -> Value {
    Value::Object(colors.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect())
}

/// `VENDOR_IDS`: the vendors with a brand colour, in picker order (tracked
/// clients first, then model vendors / limits providers).
pub fn vendor_ids() -> Vec<&'static str> {
    catalog::CLIENTS.iter().chain(catalog::VENDORS.iter()).filter(|v| v.color.is_some()).map(|v| v.id).collect()
}

/// `orderedVendorIds(BRAND_VENDOR_COLORS)`: the vendor ids, then `default`.
pub fn picker_ids() -> Vec<&'static str> {
    let mut ids = vendor_ids();
    ids.push("default");
    ids
}

/// `BRAND_VENDOR_COLORS[id]` (the model vendor's colour for `gemini`).
pub fn brand_color(id: &str) -> u32 {
    if id == "default" {
        return catalog::DEFAULT_VENDOR_COLOR;
    }
    if id == "gemini" {
        return 0x4285f4;
    }
    catalog::vendor(id).and_then(|v| v.color).and_then(catalog::parse_hex).unwrap_or(catalog::DEFAULT_VENDOR_COLOR)
}

/// `vendorLabel(id)`: the vendor's own label, else the client's.
pub fn vendor_label(id: &str) -> String {
    match id {
        "gemini" => "Gemini".into(),
        _ => catalog::vendor(id).map(|v| v.label.to_string()).unwrap_or_else(|| {
            let mut c = id.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }),
    }
}

/// `currentVendorOverrides()`: the saved overrides restricted to listed ids.
pub fn normalized_overrides(saved: &presets::Overrides) -> presets::Overrides {
    let ids = picker_ids();
    saved.iter().filter(|(k, _)| ids.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn overrides_cell() -> &'static RwLock<BTreeMap<String, u32>> {
    static CELL: OnceLock<RwLock<BTreeMap<String, u32>>> = OnceLock::new();
    CELL.get_or_init(|| RwLock::new(BTreeMap::new()))
}

/// `applyVendorColorOverrides(overrides)`
pub fn apply_vendor_overrides(saved: &presets::Overrides) {
    let next: BTreeMap<String, u32> =
        normalized_overrides(saved).into_iter().filter_map(|(k, v)| presets::parse_hex(&v).map(|c| (k, c))).collect();
    let mut cell = overrides_cell().write().unwrap();
    if *cell != next {
        *cell = next;
    }
}

/// The user's colour for a client / vendor / provider id, if overridden.
/// `default` covers ids with no entry of their own.
pub fn vendor_override(id: &str) -> Option<u32> {
    lookup(&overrides_cell().read().unwrap(), id)
}

fn lookup(map: &BTreeMap<String, u32>, id: &str) -> Option<u32> {
    if CLIENT_PRESENTATION.contains(&id) && catalog::client(id).is_some() {
        return None;
    }
    let listed = catalog::vendor(id).is_some_and(|v| v.color.is_some());
    if listed { map.get(id).copied() } else { map.get("default").copied() }
}

/// The overridden model-vendor colour (`modelColors[vendor]`), which unlike
/// a client row also applies to `gemini`.
fn model_vendor_override(vendor: &str) -> Option<u32> {
    overrides_cell().read().unwrap().get(vendor).copied()
}

/// `modelColor(model)` with the vendor overrides applied.
pub fn model_paint(model: &str) -> BarPaint {
    tm_core::model_vendor::model_vendor_for(model)
        .and_then(model_vendor_override)
        .map(BarPaint::Rgb)
        .unwrap_or_else(|| tm_core::model_vendor::model_paint(model))
}

/// `clientColors[id]` as a paint, overrides applied.
pub fn client_paint(id: &str) -> BarPaint {
    if let Some(c) = vendor_override(id) {
        return BarPaint::Rgb(c);
    }
    catalog::vendor(id).map(|v| v.bar_paint()).unwrap_or(BarPaint::Rgb(catalog::DEFAULT_VENDOR_COLOR))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn zoom_is_clamped() {
        assert_eq!(clamp_zoom(None), 1.0);
        assert_eq!(clamp_zoom(Some(&json!("abc"))), 1.0);
        assert_eq!(clamp_zoom(Some(&json!(2))), 1.6);
        assert_eq!(clamp_zoom(Some(&json!(0.1))), 0.7);
        assert_eq!(clamp_zoom(Some(&json!(1.234))), 1.23);
        assert_eq!(clamp_zoom(Some(&json!("1.5"))), 1.5);
    }

    #[::core::prelude::v1::test]
    fn vendor_colors_migrate_and_apply() {
        let saved = migrate_vendor_colors(Some(&json!({
            "kilocode": "#FF0000", "micode": "#00ff00", "claude": "#123456", "bad": 3, "default": "#abcdef"
        })));
        assert_eq!(saved.get("kilo").map(String::as_str), Some("#ff0000"));
        assert_eq!(saved.get("mimo").map(String::as_str), Some("#00ff00"));
        assert!(!saved.contains_key("kilocode") && !saved.contains_key("bad"));
        let map: BTreeMap<String, u32> = normalized_overrides(&saved)
            .into_iter()
            .filter_map(|(k, v)| presets::parse_hex(&v).map(|c| (k, c)))
            .collect();
        assert_eq!(lookup(&map, "claude"), Some(0x123456));
        assert_eq!(lookup(&map, "not-a-vendor"), Some(0xabcdef));
        // The global map (other tests read it): only a vendor no test checks.
        let mut only = presets::Overrides::new();
        only.insert("senpi".into(), "#010203".into());
        apply_vendor_overrides(&only);
        assert!(matches!(client_paint("senpi"), BarPaint::Rgb(0x010203)));
        apply_vendor_overrides(&presets::Overrides::new());
        assert_eq!(vendor_override("senpi"), None);
        assert!(picker_ids().last() == Some(&"default"));
        assert_eq!(brand_color("claude"), 0xcc7c5e);
        assert_eq!(vendor_label("gemini"), "Gemini");
    }
}
