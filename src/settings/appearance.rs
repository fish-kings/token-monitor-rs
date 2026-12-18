//! Appearance settings (theme preset, accent, glass, text scale, …).
//! Placeholder: owned by the M3 appearance work.

use serde_json::{Map, Value};

#[derive(Debug, Clone, Default)]
pub struct AppearanceSettings {}

impl AppearanceSettings {
    /// Read from the saved settings object (upstream key names).
    pub fn from_json(_saved: &Value) -> Self {
        Self::default()
    }

    /// Write this section's keys into the settings object being saved.
    pub fn write_json(&self, _out: &mut Map<String, Value>) {}
}
