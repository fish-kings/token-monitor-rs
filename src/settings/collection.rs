//! M11 WP-Collection keys: `codexDotsVisible` and `customModelPricing`
//! (upstream `settings/defaults.mts`, normalized as in `main.js`), plus the
//! scanner environment the custom pricing needs.

use serde_json::{Map, Value, json};
use tm_collector::pricing;

#[derive(Debug, Clone)]
pub struct CollectionSettings {
    /// `codexDotsVisible` (default on): the Codex Dots ledger joins Codex's
    /// usage (`parseBoolean(merged.codexDotsVisible, true)`).
    pub codex_dots_visible: bool,
    /// `customModelPricing`, normalized (`normalizeCustomPricingSetting`).
    pub custom_model_pricing: Vec<pricing::CustomPricingEntry>,
}

impl Default for CollectionSettings {
    fn default() -> Self {
        Self { codex_dots_visible: true, custom_model_pricing: Vec::new() }
    }
}

/// `parseBoolean(value, fallback)`.
pub fn parse_boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => fallback,
        },
        Some(Value::Number(n)) => n.as_f64().map(|v| v != 0.0).unwrap_or(fallback),
        _ => fallback,
    }
}

impl CollectionSettings {
    pub fn from_json(saved: &Value) -> Self {
        Self {
            codex_dots_visible: parse_boolean(saved.get("codexDotsVisible"), true),
            custom_model_pricing: pricing::normalize_custom_pricing_setting(
                saved.get("customModelPricing").unwrap_or(&Value::Null),
            ),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("codexDotsVisible".into(), json!(self.codex_dots_visible));
        out.insert("customModelPricing".into(), self.pricing_value());
    }

    /// `customModelPricing` in its saved shape.
    pub fn pricing_value(&self) -> Value {
        pricing::custom_pricing_setting_value(&self.custom_model_pricing)
    }
}

/// Write the rewrite's custom pricing file for these settings and return the
/// scanner environment that makes tokscale read it (`regenerateTokscalePricing`).
/// Empty without overrides, or when the file could not be prepared.
pub fn custom_pricing_env(settings: &super::Settings) -> Vec<(String, String)> {
    let Some(data_dir) = super::shared_data_dir() else { return Vec::new() };
    let real = tm_collector::tokscale_config::tokscale_config_dir();
    match pricing::apply_rs_custom_pricing(&settings.collection.pricing_value(), &data_dir, &real) {
        Ok(Some(dir)) => vec![(pricing::CONFIG_DIR_ENV.to_string(), dir.to_string_lossy().into_owned())],
        Ok(None) => Vec::new(),
        Err(error) => {
            eprintln!("[pricing] failed to write the rewrite's custom pricing: {error}");
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn keys_round_trip_with_upstream_defaults() {
        let defaults = CollectionSettings::from_json(&json!({}));
        assert!(defaults.codex_dots_visible);
        assert!(defaults.custom_model_pricing.is_empty());
        let saved = json!({
            "codexDotsVisible": "off",
            "customModelPricing": [{ "modelId": " m ", "inputPerM": 1 }, { "modelId": "x", "cacheReadPerM": 1 }]
        });
        let settings = CollectionSettings::from_json(&saved);
        assert!(!settings.codex_dots_visible);
        assert_eq!(settings.custom_model_pricing.len(), 1);
        let mut out = Map::new();
        settings.write_json(&mut out);
        assert_eq!(out["codexDotsVisible"], json!(false));
        assert_eq!(out["customModelPricing"], json!([{ "modelId": "m", "inputPerM": 1.0 }]));
        assert!(parse_boolean(Some(&json!("maybe")), true));
    }
}
