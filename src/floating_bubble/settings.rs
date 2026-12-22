//! Floating-bubble preferences (upstream `settings/defaults.mts` +
//! `windowPreferences.mts`): `floatingBubbleEnabled`, `floatingBubbleTrigger`,
//! `floatingBubbleContent`, `floatingBubbleCustomLayout` and
//! `floatingBubbleBounds`.
//!
//! `floatingBubbleBounds` is read from the rewrite's own `rs-settings.json`
//! only, like `windowBounds`. `floatingBubbleCustomLayout` is normalized
//! like upstream (`normalizeTrayLayout`) and drawn by the `custom` content.

use serde_json::{Map, Value, json};

use super::geometry::Rect;
use crate::native::tray_layout;
use crate::settings::window::{TRAY_CONTENTS, parse_boolean};

#[derive(Debug, Clone, PartialEq)]
pub struct FloatingBubbleSettings {
    /// `floatingBubbleEnabled` (default off; legacy `edgeDrawerEnabled`).
    pub enabled: bool,
    /// `floatingBubbleTrigger`: `click` | `hover`.
    pub trigger: String,
    /// `floatingBubbleContent`: a tray content value, default `icon`.
    pub content: String,
    /// `floatingBubbleCustomLayout` (normalized; default: the app mark).
    pub custom_layout: Value,
    /// `floatingBubbleBounds`: the collapsed bubble's last rectangle.
    pub bounds: Option<Rect>,
}

impl Default for FloatingBubbleSettings {
    fn default() -> Self {
        FloatingBubbleSettings {
            enabled: false,
            trigger: "click".into(),
            content: "icon".into(),
            custom_layout: tray_layout::default_layout(),
            bounds: None,
        }
    }
}

/// `normalizeTrayContent(value, 'icon')`.
pub fn normalize_content(value: &str) -> &'static str {
    let value = value.trim();
    TRAY_CONTENTS.into_iter().find(|c| *c == value).unwrap_or("icon")
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `floatingBubbleBounds` as saved (all four fields required).
pub fn bounds_from(saved: &Map<String, Value>) -> Option<Rect> {
    let b = saved.get("floatingBubbleBounds")?.as_object()?;
    Some(Rect::new(finite(b.get("x"))?, finite(b.get("y"))?, finite(b.get("width"))?, finite(b.get("height"))?))
}

impl FloatingBubbleSettings {
    /// `readWindowPreferences` (bounds are set by the loader).
    pub fn from_json(saved: &Value) -> Self {
        let get = |key: &str| saved.get(key);
        let enabled_source = get("floatingBubbleEnabled").or_else(|| get("edgeDrawerEnabled"));
        FloatingBubbleSettings {
            enabled: parse_boolean(enabled_source, false),
            trigger: if get("floatingBubbleTrigger").and_then(Value::as_str) == Some("hover") {
                "hover".into()
            } else {
                "click".into()
            },
            content: normalize_content(get("floatingBubbleContent").and_then(Value::as_str).unwrap_or("")).into(),
            custom_layout: tray_layout::normalize_layout(get("floatingBubbleCustomLayout")),
            bounds: None,
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("floatingBubbleEnabled".into(), json!(self.enabled));
        out.insert("floatingBubbleTrigger".into(), json!(self.trigger));
        out.insert("floatingBubbleContent".into(), json!(self.content));
        out.insert("floatingBubbleCustomLayout".into(), self.custom_layout.clone());
        out.insert(
            "floatingBubbleBounds".into(),
            match &self.bounds {
                Some(b) => json!({
                    "x": b.x.round() as i64,
                    "y": b.y.round() as i64,
                    "width": b.width.round() as i64,
                    "height": b.height.round() as i64,
                }),
                None => Value::Null,
            },
        );
    }

    pub fn hover(&self) -> bool {
        self.trigger == "hover"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_and_normalization() {
        let s = FloatingBubbleSettings::from_json(&json!({}));
        assert_eq!(s, FloatingBubbleSettings::default());
        let s = FloatingBubbleSettings::from_json(&json!({
            "edgeDrawerEnabled": "yes", "floatingBubbleTrigger": "HOVER", "floatingBubbleContent": "nope"
        }));
        assert!(s.enabled);
        assert_eq!(s.trigger, "click");
        assert_eq!(s.content, "icon");
        let s = FloatingBubbleSettings::from_json(&json!({
            "floatingBubbleEnabled": false, "edgeDrawerEnabled": true, "floatingBubbleContent": "costMonth"
        }));
        assert!(!s.enabled);
        assert_eq!(s.content, "costMonth");
    }

    #[::core::prelude::v1::test]
    fn bounds_round_trip() {
        let mut s = FloatingBubbleSettings { bounds: Some(Rect::new(1.4, 2.6, 34.0, 34.0)), ..Default::default() };
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(bounds_from(&out), Some(Rect::new(1.0, 3.0, 34.0, 34.0)));
        s.bounds = None;
        s.write_json(&mut out);
        assert_eq!(bounds_from(&out), None);
    }
}
