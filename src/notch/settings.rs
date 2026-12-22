//! Notch settings: upstream `notch/preferences.mts` normalizers and the
//! `notch*` branch of `normalizeNotchPreferences`
//! (`settings/desktopSurfaces.mts`), same JSON keys and value formats.

use serde_json::{Map, Value, json};

use crate::edge_dock::geometry as eg;
use crate::edge_dock::settings::{normalize_items, parse_boolean};

/// `NOTCH_HOVER_DELAYS`
pub const NOTCH_HOVER_DELAYS: [u64; 7] = [0, 100, 200, 300, 400, 500, 600];
/// `NOTCH_SUMMARY_MODES`
pub const NOTCH_SUMMARY_MODES: [&str; 4] = ["auto", "sessions", "tray", "custom"];
/// `NOTCH_BUILTIN_PAGES` (`shared/plugins/placements.js`).
pub const NOTCH_BUILTIN_PAGES: [&str; 4] = ["home", "limits", "sessions", "breakdown"];
/// `MAX_NOTCH_PAGES`
const MAX_NOTCH_PAGES: usize = 1024;

/// `normalizeNotchHoverAction`
pub fn normalize_hover_action(value: Option<&str>) -> &'static str {
    if value == Some("open") { "open" } else { "peek" }
}

/// `normalizeNotchHoverDelay`
pub fn normalize_hover_delay(value: Option<&Value>) -> u64 {
    let number = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok().or(Some(0.0)).filter(|_| !s.trim().is_empty()),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        Some(Value::Null) => Some(0.0),
        _ => None,
    };
    let Some(n) = number.filter(|n| n.is_finite()) else { return 0 };
    let stepped = (n / 100.0).round() * 100.0;
    NOTCH_HOVER_DELAYS.into_iter().find(|d| *d as f64 == stepped).unwrap_or(0)
}

/// `normalizeNotchStyle`
pub fn normalize_style(value: Option<&str>) -> &'static str {
    match value {
        Some("black") => "black",
        Some("vibrancy") => "vibrancy",
        Some("liquid-glass") => "liquid-glass",
        Some("liquid-glass-clear") => "liquid-glass-clear",
        _ => "inherit",
    }
}

/// `normalizeNotchShape`
pub fn normalize_shape(value: Option<&str>) -> &'static str {
    match value {
        Some("notch") => "notch",
        Some("pill") => "pill",
        _ => "auto",
    }
}

/// `notchSummaryMode`
pub fn normalize_summary_mode(value: Option<&str>) -> &'static str {
    NOTCH_SUMMARY_MODES.into_iter().find(|m| Some(*m) == value).unwrap_or("sessions")
}

/// `REF_RE`: `<pluginId>/<viewId>`.
fn is_ref(value: &str) -> bool {
    let Some((plugin, view)) = value.split_once('/') else { return false };
    let lower_digit = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    let rest = |s: &str| s.chars().all(|c| lower_digit(c) || c == '-');
    (2..=40).contains(&plugin.len())
        && plugin.chars().next().is_some_and(lower_digit)
        && rest(plugin)
        && (1..=32).contains(&view.len())
        && view.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && rest(view)
}

/// `normalizeNotchBuiltinPages`: a list keeps the known pages in their fixed
/// order; anything else is every page.
pub fn normalize_builtin_pages(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(list)) => NOTCH_BUILTIN_PAGES
            .iter()
            .filter(|p| list.iter().any(|v| v.as_str() == Some(**p)))
            .map(|p| p.to_string())
            .collect(),
        _ => NOTCH_BUILTIN_PAGES.iter().map(|p| p.to_string()).collect(),
    }
}

/// `normalizeNotchPageOrder`
pub fn normalize_page_order(value: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in value.and_then(Value::as_array).into_iter().flatten() {
        let Some(raw) = raw.as_str() else { continue };
        let id = raw.trim().to_lowercase();
        let known = NOTCH_BUILTIN_PAGES.contains(&id.as_str()) || id.strip_prefix("plugin:").is_some_and(is_ref);
        if !known || out.contains(&id) {
            continue;
        }
        out.push(id);
        if out.len() >= MAX_NOTCH_PAGES + NOTCH_BUILTIN_PAGES.len() {
            break;
        }
    }
    out
}

/// `normalizeNotchPluginPages` (`normalizeRefList`).
pub fn normalize_plugin_pages(value: Option<&Value>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for entry in value.and_then(Value::as_array).into_iter().flatten() {
        let r = match entry {
            Value::String(s) => s.trim().to_lowercase(),
            Value::Null => String::new(),
            other => other.to_string().trim().to_lowercase(),
        };
        if is_ref(&r) && !out.contains(&r) {
            out.push(r);
        }
        if out.len() >= MAX_NOTCH_PAGES {
            break;
        }
    }
    out
}

/// `orderNotchPages(available, order)`: the saved order first, then the rest
/// in their available order.
pub fn order_pages(available: &[String], order: &[String]) -> Vec<String> {
    let mut out: Vec<String> = order.iter().filter(|id| available.contains(id)).cloned().collect();
    for id in available {
        if !out.contains(id) {
            out.push(id.clone());
        }
    }
    out
}

/// Every `notch*` key, normalized.
#[derive(Debug, Clone, PartialEq)]
pub struct NotchSettings {
    pub enabled: bool,
    pub style: String,
    pub shape: String,
    pub size: String,
    pub custom_scale: f64,
    /// `notchItems` (limit providers for the panel; `None` = automatic).
    pub items: Option<Vec<Value>>,
    pub page_order: Vec<String>,
    pub builtin_pages: Vec<String>,
    pub plugin_pages: Vec<String>,
    pub running_indicator_enabled: bool,
    pub warn_colors: bool,
    pub hover_action: String,
    pub hover_delay: u64,
    pub swipe_gestures: bool,
    pub haptic: bool,
    pub progressive_blur: bool,
    pub hide_summary_in_full_screen: bool,
    pub refresh_enabled: bool,
    pub summary_mode: String,
    pub summary_enabled: bool,
    /// `notchCustomLayout`: kept as saved (the custom composer is not ported).
    pub custom_layout: Value,
    pub display_id: Option<String>,
    /// `tokenNumberAnimation` (an appearance key the notch reads; written
    /// by the appearance settings, never here).
    pub number_animation: &'static str,
}

impl Default for NotchSettings {
    fn default() -> Self {
        Self::from_json(&Map::new())
    }
}

impl NotchSettings {
    /// Load-time `normalizeNotchPreferences(current)` over the defaults.
    pub fn from_json(saved: &Map<String, Value>) -> Self {
        let get = |k: &str| saved.get(k).filter(|v| !v.is_null());
        let s = |k: &str| saved.get(k).and_then(Value::as_str);
        NotchSettings {
            enabled: parse_boolean(get("notchEnabled"), false),
            style: normalize_style(s("notchStyle")).into(),
            shape: normalize_shape(s("notchShape")).into(),
            size: eg::normalize_size(s("notchSize")).into(),
            custom_scale: eg::normalize_custom_scale(get("notchCustomScale")),
            items: normalize_items(saved.get("notchItems")),
            page_order: normalize_page_order(get("notchPageOrder")),
            builtin_pages: normalize_builtin_pages(get("notchBuiltinPages")),
            plugin_pages: normalize_plugin_pages(saved.get("notchPluginPages")),
            running_indicator_enabled: parse_boolean(get("notchRunningIndicatorEnabled"), false),
            warn_colors: parse_boolean(get("notchWarnColors"), false),
            hover_action: normalize_hover_action(s("notchHoverAction")).into(),
            hover_delay: normalize_hover_delay(get("notchHoverDelay")),
            swipe_gestures: parse_boolean(get("notchSwipeGestures"), true),
            haptic: parse_boolean(get("notchHaptic"), true),
            progressive_blur: parse_boolean(get("notchProgressiveBlur"), true),
            hide_summary_in_full_screen: parse_boolean(get("notchHideSummaryInFullScreen"), true),
            refresh_enabled: parse_boolean(get("notchRefreshEnabled"), false),
            summary_mode: normalize_summary_mode(s("notchSummaryMode")).into(),
            summary_enabled: parse_boolean(get("notchSummaryEnabled"), true),
            custom_layout: get("notchCustomLayout").cloned().unwrap_or(Value::Null),
            display_id: eg::normalize_display_id(get("notchDisplayId")),
            number_animation: super::number_roll::normalize(s("tokenNumberAnimation")),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        let entries = [
            ("notchEnabled", json!(self.enabled)),
            ("notchStyle", json!(self.style)),
            ("notchShape", json!(self.shape)),
            ("notchSize", json!(self.size)),
            ("notchCustomScale", json!(self.custom_scale)),
            ("notchItems", json!(self.items)),
            ("notchPageOrder", json!(self.page_order)),
            ("notchBuiltinPages", json!(self.builtin_pages)),
            ("notchPluginPages", json!(self.plugin_pages)),
            ("notchRunningIndicatorEnabled", json!(self.running_indicator_enabled)),
            ("notchWarnColors", json!(self.warn_colors)),
            ("notchHoverAction", json!(self.hover_action)),
            ("notchHoverDelay", json!(self.hover_delay)),
            ("notchSwipeGestures", json!(self.swipe_gestures)),
            ("notchHaptic", json!(self.haptic)),
            ("notchProgressiveBlur", json!(self.progressive_blur)),
            ("notchHideSummaryInFullScreen", json!(self.hide_summary_in_full_screen)),
            ("notchRefreshEnabled", json!(self.refresh_enabled)),
            ("notchSummaryMode", json!(self.summary_mode)),
            ("notchSummaryEnabled", json!(self.summary_enabled)),
            ("notchDisplayId", json!(self.display_id)),
        ];
        for (k, v) in entries {
            out.insert(k.into(), v);
        }
        if !self.custom_layout.is_null() {
            out.insert("notchCustomLayout".into(), self.custom_layout.clone());
        }
    }

    /// `edgeDockScale({ edgeDockSize: notchSize, edgeDockCustomScale: notchCustomScale })`
    pub fn zoom(&self) -> f64 {
        eg::scale_for(&self.size, self.custom_scale)
    }

    /// The panel's pages (`syncPluginPages` without plugins): the chosen
    /// built-in pages in the saved order.
    pub fn pages(&self) -> Vec<String> {
        order_pages(&self.builtin_pages, &self.page_order)
    }
}

/// The notch is a macOS surface (`process.platform === 'darwin'`).
pub fn notch_supported() -> bool {
    cfg!(target_os = "macos")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_match_upstream() {
        let d = NotchSettings::default();
        assert!(!d.enabled && !d.running_indicator_enabled && !d.warn_colors && !d.refresh_enabled);
        assert!(d.swipe_gestures && d.haptic && d.progressive_blur && d.hide_summary_in_full_screen);
        assert!(d.summary_enabled);
        assert_eq!((d.style.as_str(), d.shape.as_str(), d.size.as_str()), ("inherit", "auto", "medium"));
        assert_eq!((d.hover_action.as_str(), d.hover_delay, d.summary_mode.as_str()), ("peek", 0, "sessions"));
        assert_eq!(d.builtin_pages, NOTCH_BUILTIN_PAGES.map(String::from));
        assert!(d.page_order.is_empty() && d.plugin_pages.is_empty() && d.items.is_none());
    }

    // notchPanel.test.js: missing or invalid modes default to sessions.
    #[::core::prelude::v1::test]
    fn normalizers() {
        assert_eq!(normalize_summary_mode(None), "sessions");
        assert_eq!(normalize_summary_mode(Some("bogus")), "sessions");
        assert_eq!(normalize_summary_mode(Some("tray")), "tray");
        assert_eq!(normalize_hover_action(Some("open")), "open");
        assert_eq!(normalize_hover_action(Some("x")), "peek");
        assert_eq!(normalize_hover_delay(Some(&json!(249))), 200);
        assert_eq!(normalize_hover_delay(Some(&json!(700))), 0);
        assert_eq!(normalize_hover_delay(Some(&json!("300"))), 300);
        assert_eq!(normalize_style(Some("liquid-glass-clear")), "liquid-glass-clear");
        assert_eq!(normalize_shape(Some("pill")), "pill");
        assert_eq!(
            normalize_page_order(Some(&json!(["Limits", "home", "home", "bogus", "plugin:acme/view", 3]))),
            vec!["limits", "home", "plugin:acme/view"]
        );
        assert_eq!(normalize_builtin_pages(Some(&json!(["sessions", "home"]))), vec!["home", "sessions"]);
        assert_eq!(
            order_pages(&["home".into(), "limits".into(), "sessions".into()], &["sessions".into(), "x".into()]),
            vec!["sessions", "home", "limits"]
        );
    }

    #[::core::prelude::v1::test]
    fn round_trip() {
        let mut saved = Map::new();
        saved.insert("notchEnabled".into(), json!(true));
        saved.insert("notchHoverAction".into(), json!("open"));
        saved.insert("notchHoverDelay".into(), json!(400));
        saved.insert("notchSummaryEnabled".into(), json!("off"));
        let s = NotchSettings::from_json(&saved);
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(NotchSettings::from_json(&out), s);
        assert_eq!(out["notchSummaryEnabled"], json!(false));
    }
}
