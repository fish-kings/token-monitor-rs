//! M11 WP-Main: the Main inspector's keys that had no home in the settings
//! model (upstream `settings/viewPreferences.mts` normalizers and
//! `settings/defaults.mts` defaults), by upstream key name.
//!
//! | key | default | normalizer |
//! | --- | --- | --- |
//! | `showHomeLimitBars` | `false` | `parseBoolean` |
//! | `homeVendorColors` | `false` | `parseBoolean` |
//! | `homeSessionDisplayMode` | `compact` | `normalizeHomeSessionDisplayMode` |
//! | `showHomeLimitProviderNames` | `false` | `parseBoolean` |
//! | `homeLimitProviderOrder` | `''` | `homeLimitOrder` (default order → `''`) |
//! | `hiddenHomeLimitProviders` | `''` | `hiddenLimitProviders` |
//! | `homeLimitAccountCount` | `3` | `homeLimitAccountCount` (1–12) |
//! | `limitsHistoryOpenMode` | `hover` | `normalizeLimitsHistoryOpenMode` |
//! | `sessionTitlesEnabled` | `true` | `parseBoolean` |
//! | `sessionContextMetric` | `used` | `remaining` else `used` |

use serde_json::{Map, Value, json};
use tm_core::limits::catalog::{complete_order, is_plugin_limit_module_id, parse_limit_providers, provider_ids};

/// `HOME_LIMIT_ACCOUNT_COUNT_DEFAULT`
pub const HOME_LIMIT_ACCOUNT_COUNT_DEFAULT: usize = 3;
/// The `homeLimitAccountCount` input's `max`.
pub const HOME_LIMIT_ACCOUNT_COUNT_MAX: usize = 12;

#[derive(Debug, Clone, PartialEq)]
pub struct HomeSettings {
    pub show_home_limit_bars: bool,
    pub home_vendor_colors: bool,
    /// `compact` | `detailed`.
    pub home_session_display_mode: String,
    pub show_home_limit_provider_names: bool,
    /// Normalized full provider order, or empty (follow `limitProviders`).
    pub home_limit_provider_order: String,
    /// Comma list of provider ids hidden from Home's Limits module.
    pub hidden_home_limit_providers: String,
    pub home_limit_account_count: usize,
    /// `hover` | `click` | `off`.
    pub limits_history_open_mode: String,
    pub session_titles_enabled: bool,
    /// `used` | `remaining`.
    pub session_context_metric: String,
}

impl Default for HomeSettings {
    fn default() -> Self {
        HomeSettings {
            show_home_limit_bars: false,
            home_vendor_colors: false,
            home_session_display_mode: "compact".into(),
            show_home_limit_provider_names: false,
            home_limit_provider_order: String::new(),
            hidden_home_limit_providers: String::new(),
            home_limit_account_count: HOME_LIMIT_ACCOUNT_COUNT_DEFAULT,
            limits_history_open_mode: "hover".into(),
            session_titles_enabled: true,
            session_context_metric: "used".into(),
        }
    }
}

/// `parseBoolean(value, fallback)` (`shared/limits/collector.js`).
pub fn parse_boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().map(|n| n != 0.0).unwrap_or(fallback),
        Some(Value::String(s)) => match s.trim().to_lowercase().as_str() {
            "1" | "true" | "yes" | "on" => true,
            "0" | "false" | "no" | "off" => false,
            _ => fallback,
        },
        _ => fallback,
    }
}

/// `normalizeHomeSessionDisplayMode`
pub fn normalize_session_display_mode(value: &str) -> &'static str {
    if value == "detailed" { "detailed" } else { "compact" }
}

/// `normalizeLimitsHistoryOpenMode`: `hover` unless `click` / `off`.
pub fn normalize_history_open_mode(value: &str) -> &'static str {
    match value.trim().to_lowercase().as_str() {
        "click" => "click",
        "off" => "off",
        _ => "hover",
    }
}

/// `homeLimitAccountCount(value)`: truncated, clamped to 1–12; anything
/// that is not a number is the default.
pub fn normalize_account_count(value: Option<&Value>) -> usize {
    let number = match value {
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) if s.trim().is_empty() => Some(0.0),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(Value::Bool(b)) => Some(if *b { 1.0 } else { 0.0 }),
        // `Number(null)` is 0.
        Some(Value::Null) => Some(0.0),
        _ => None,
    };
    match number.filter(|n| n.is_finite()) {
        Some(n) => (n.trunc() as i64).clamp(1, HOME_LIMIT_ACCOUNT_COUNT_MAX as i64) as usize,
        None => HOME_LIMIT_ACCOUNT_COUNT_DEFAULT,
    }
}

fn raw_ids(value: &Value) -> Vec<String> {
    let items: Vec<String> = match value {
        Value::Array(list) => list.iter().map(|v| v.as_str().map(str::to_string).unwrap_or_default()).collect(),
        Value::String(s) => s.split(',').map(str::to_string).collect(),
        _ => Vec::new(),
    };
    items.into_iter().map(|s| s.trim().to_lowercase()).collect()
}

/// `normalizeLimitProviderOrder(value, desktopLimitProviders())`: known ids
/// in saved order, then the rest in catalog order.
pub fn normalize_limit_provider_order(value: &str) -> Vec<&'static str> {
    let saved: Vec<String> = value.split(',').map(str::to_string).collect();
    complete_order(parse_limit_providers(Some(&saved)), provider_ids())
}

/// `homeLimitOrder`: a normalized order, or `''` when it is the default.
pub fn normalize_home_limit_order(value: &Value) -> String {
    let order = normalize_limit_provider_order(&raw_ids(value).join(","));
    let default: Vec<&str> = provider_ids().collect();
    if order == default { String::new() } else { order.join(",") }
}

/// `hiddenLimitProviders`: known (or plugin) ids, once each.
pub fn normalize_hidden_limit_providers(value: &Value) -> String {
    let known: Vec<&str> = provider_ids().collect();
    let mut hidden: Vec<String> = Vec::new();
    for id in raw_ids(value) {
        if (known.contains(&id.as_str()) || is_plugin_limit_module_id(&id)) && !hidden.contains(&id) {
            hidden.push(id);
        }
    }
    hidden.join(",")
}

impl HomeSettings {
    pub fn from_json(saved: &Value) -> Self {
        let get = |key: &str| saved.get(key);
        let str_of = |key: &str| get(key).and_then(Value::as_str).unwrap_or("");
        let defaults = HomeSettings::default();
        HomeSettings {
            show_home_limit_bars: parse_boolean(get("showHomeLimitBars"), false),
            home_vendor_colors: parse_boolean(get("homeVendorColors"), false),
            home_session_display_mode: normalize_session_display_mode(str_of("homeSessionDisplayMode")).into(),
            show_home_limit_provider_names: parse_boolean(get("showHomeLimitProviderNames"), false),
            home_limit_provider_order: get("homeLimitProviderOrder")
                .map(normalize_home_limit_order)
                .unwrap_or(defaults.home_limit_provider_order),
            hidden_home_limit_providers: get("hiddenHomeLimitProviders")
                .map(normalize_hidden_limit_providers)
                .unwrap_or_default(),
            // `readViewPreferences` reads the saved value itself (absent →
            // `Number(undefined)` → default).
            home_limit_account_count: normalize_account_count(get("homeLimitAccountCount")),
            limits_history_open_mode: normalize_history_open_mode(str_of("limitsHistoryOpenMode")).into(),
            session_titles_enabled: parse_boolean(get("sessionTitlesEnabled"), true),
            session_context_metric: if str_of("sessionContextMetric").trim() == "remaining" {
                "remaining"
            } else {
                "used"
            }
            .into(),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("showHomeLimitBars".into(), json!(self.show_home_limit_bars));
        out.insert("homeVendorColors".into(), json!(self.home_vendor_colors));
        out.insert("homeSessionDisplayMode".into(), json!(self.home_session_display_mode));
        out.insert("showHomeLimitProviderNames".into(), json!(self.show_home_limit_provider_names));
        out.insert("homeLimitProviderOrder".into(), json!(self.home_limit_provider_order));
        out.insert("hiddenHomeLimitProviders".into(), json!(self.hidden_home_limit_providers));
        out.insert("homeLimitAccountCount".into(), json!(self.home_limit_account_count));
        out.insert("limitsHistoryOpenMode".into(), json!(self.limits_history_open_mode));
        out.insert("sessionTitlesEnabled".into(), json!(self.session_titles_enabled));
        out.insert("sessionContextMetric".into(), json!(self.session_context_metric));
    }

    /// `hiddenHomeLimitProviderSet()`
    pub fn hidden_limit_providers(&self) -> Vec<&'static str> {
        let hidden: Vec<&str> = self.hidden_home_limit_providers.split(',').map(str::trim).collect();
        provider_ids().filter(|id| hidden.contains(id)).collect()
    }

    /// `showHomeLimitProviderNames === true || showToolIcons === false`.
    pub fn provider_names_shown(&self, tool_icons: bool) -> bool {
        self.show_home_limit_provider_names || !tool_icons
    }

    pub fn session_detailed(&self) -> bool {
        self.home_session_display_mode == "detailed"
    }

    pub fn context_shows_used(&self) -> bool {
        self.session_context_metric != "remaining"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_and_normalizers_follow_upstream() {
        let d = HomeSettings::from_json(&json!({}));
        assert_eq!(d, HomeSettings::default());
        let s = HomeSettings::from_json(&json!({
            "showHomeLimitBars": "yes",
            "homeVendorColors": true,
            "homeSessionDisplayMode": "detailed",
            "homeLimitAccountCount": "40.7",
            "limitsHistoryOpenMode": " Click ",
            "sessionTitlesEnabled": "off",
            "sessionContextMetric": "remaining",
            "hiddenHomeLimitProviders": "Claude, bogus,claude,codex",
        }));
        assert!(s.show_home_limit_bars && s.home_vendor_colors && s.session_detailed());
        assert_eq!(s.home_limit_account_count, 12);
        assert_eq!(s.limits_history_open_mode, "click");
        assert!(!s.session_titles_enabled && !s.context_shows_used());
        assert_eq!(s.hidden_home_limit_providers, "claude,codex");
        assert_eq!(normalize_account_count(Some(&json!(0))), 1);
        assert_eq!(normalize_account_count(Some(&json!("x"))), 3);
        assert_eq!(normalize_account_count(None), 3);
    }

    /// An order saved before OpenCode Free existed keeps its own order; the
    /// new provider joins OpenCode.
    #[::core::prelude::v1::test]
    fn an_older_home_order_takes_the_model_list_beside_opencode() {
        let old: Vec<&str> = tm_core::limits::catalog::quota_provider_ids().collect();
        assert_eq!(normalize_home_limit_order(&json!(old.join(","))), "", "the old default is the new default");
        let mut moved = old.clone();
        moved.rotate_left(2);
        let order = normalize_limit_provider_order(&moved.join(","));
        assert_eq!(order[..2], ["opencode", "opencodefree"]);
        assert_eq!(order.iter().copied().filter(|id| *id != "opencodefree").collect::<Vec<_>>(), moved);
    }

    #[::core::prelude::v1::test]
    fn home_limit_order_drops_the_default() {
        let default: Vec<&str> = provider_ids().collect();
        assert_eq!(normalize_home_limit_order(&json!(default.join(","))), "");
        assert_eq!(normalize_home_limit_order(&json!("")), "");
        let moved = normalize_home_limit_order(&json!(default[1]));
        assert!(moved.starts_with(&format!("{},{}", default[1], default[0])));
    }
}
