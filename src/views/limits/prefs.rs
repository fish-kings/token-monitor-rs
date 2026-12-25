//! The display settings the Limits surfaces honour: read from the same
//! merged settings object the app loads (upstream `settings.json` overlaid
//! with `rs-settings.json`), by upstream key and with upstream's defaults.
//! The settings panel (`settings_panel/limits*.rs`) writes them through
//! `settings::limits` and refreshes this copy with [`LimitViewPrefs::with`];
//! saved account records (credential store) are projected in without their
//! secret values so the account order can see them.
//!
//! | key | upstream reader |
//! | --- | --- |
//! | `maskLimitAccountEmails` | `windowsView.js:1368 limitAccountEmailsMasked` |
//! | `showLimitSource` | `windowsView.js:866 limitProviderMeta` |
//! | `limitProviderHiddenItems` | `windowsView.js:778 renderProviderWindows` |
//! | `limitsHistoryOpenMode` | `windowsView.js:1168` |
//! | `codexResetForecastEnabled` | `providers/codex/windows.js renderCodexResetForecast` |
//! | `showCodexAdditionalLimits` | `providers/codex/windows.js renderWindows` |
//! | `claudePrepaidBalanceEnabled` | `providers/claude/windows.js claudeBalanceNode` |
//! | `workbuddyQuotaTotalEnabled` | `providers/workbuddy/windows.js` |
//! | `limitAccountPresentation` | `app.js:4689 desktopLimitRecords` |
//! | `showHomeLimitBars` | `app.js:7441 renderHomeLimitModule` |
//! | `reduceMotion` | `app.js:2314 prefersReducedMotion` |

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use tm_core::limits::usage_items::{HiddenItems, normalize_hidden_items};

/// `limitsHistoryOpenMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum HistoryOpenMode {
    #[default]
    Hover,
    Click,
    Off,
}

impl HistoryOpenMode {
    /// `normalizeLimitsHistoryOpenMode`: `hover` unless `click` / `off`.
    pub(crate) fn parse(value: Option<&str>) -> Self {
        match value.map(|v| v.trim().to_lowercase()).as_deref() {
            Some("click") => HistoryOpenMode::Click,
            Some("off") => HistoryOpenMode::Off,
            _ => HistoryOpenMode::Hover,
        }
    }
}

/// One provider's `limitAccountPresentation` entry: the user's account
/// order (selection keys) and names.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct AccountPresentation {
    pub order: Vec<String>,
    /// Selection key → label (an explicit empty label clears the name).
    pub labels: BTreeMap<String, String>,
}

/// The Limits view's display preferences.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct LimitViewPrefs {
    pub mask_emails: bool,
    pub show_source: bool,
    pub hidden_items: HiddenItems,
    pub history_open_mode: HistoryOpenMode,
    pub codex_reset_forecast: bool,
    pub show_codex_additional: bool,
    pub claude_prepaid_balance: bool,
    pub workbuddy_quota_total: bool,
    pub account_presentation: BTreeMap<String, AccountPresentation>,
    pub show_home_limit_bars: bool,
    /// `reduceMotion: 'on'` (`prefersReducedMotion`; the system setting is
    /// not read).
    pub reduce_motion: bool,
    /// `tokenNumberAnimation`: `roll` (default) or `count`.
    pub token_number_animation: Option<String>,
    /// The provider settings the account order reads saved slots from.
    pub raw: Map<String, Value>,
}

impl Default for LimitViewPrefs {
    fn default() -> Self {
        Self::from_json(&Map::new())
    }
}

fn account_presentation(value: Option<&Value>) -> BTreeMap<String, AccountPresentation> {
    let mut out = BTreeMap::new();
    let Some(map) = value.and_then(Value::as_object) else { return out };
    for (provider, entry) in map {
        let order = entry
            .get("order")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let labels = entry
            .get("labels")
            .and_then(Value::as_object)
            .map(|labels| {
                labels.iter().filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.trim().to_string()))).collect()
            })
            .unwrap_or_default();
        out.insert(provider.trim().to_lowercase(), AccountPresentation { order, labels });
    }
    out
}

impl LimitViewPrefs {
    /// Read the keys from a merged settings object.
    pub(crate) fn from_json(saved: &Map<String, Value>) -> Self {
        let flag = |key: &str| saved.get(key).and_then(Value::as_bool);
        LimitViewPrefs {
            mask_emails: flag("maskLimitAccountEmails") == Some(true),
            show_source: flag("showLimitSource") == Some(true),
            hidden_items: normalize_hidden_items(saved.get("limitProviderHiddenItems").unwrap_or(&Value::Null)),
            history_open_mode: HistoryOpenMode::parse(saved.get("limitsHistoryOpenMode").and_then(Value::as_str)),
            codex_reset_forecast: flag("codexResetForecastEnabled") == Some(true),
            show_codex_additional: flag("showCodexAdditionalLimits") != Some(false),
            claude_prepaid_balance: flag("claudePrepaidBalanceEnabled") != Some(false),
            workbuddy_quota_total: flag("workbuddyQuotaTotalEnabled") == Some(true),
            account_presentation: account_presentation(saved.get("limitAccountPresentation")),
            show_home_limit_bars: flag("showHomeLimitBars") == Some(true),
            reduce_motion: saved.get("reduceMotion").and_then(Value::as_str) == Some("on"),
            token_number_animation: saved.get("tokenNumberAnimation").and_then(Value::as_str).map(str::to_string),
            raw: saved.clone(),
        }
    }

    /// Upstream `settings.json` overlaid with `rs-settings.json` (the same
    /// merge `Settings::load_from` does), read only.
    pub(crate) fn load() -> Self {
        let Some(dir) = crate::settings::shared_data_dir() else { return Self::default() };

        let read = |name: &str| -> Map<String, Value> {
            std::fs::read(dir.join(name))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .and_then(|v| match v {
                    Value::Object(map) => Some(map),
                    _ => None,
                })
                .unwrap_or_default()
        };
        let mut merged = read(crate::settings::UPSTREAM_FILE);
        // The sign-in upstream saw is its own to remember.
        merged.remove(crate::settings::limits::ANTIGRAVITY_LOCAL_ACCOUNT);
        for (key, value) in read(crate::settings::RS_FILE) {
            merged.insert(key, value);
        }
        Self::from_json(&merged)
    }

    /// The settings panel's write path: the same keys re-read with `key`
    /// set to `value` (or removed with `None`), so the Limits surfaces follow
    /// a change without reloading the settings files.
    pub(crate) fn with(&self, key: &str, value: Option<Value>) -> Self {
        let mut raw = self.raw.clone();
        match value {
            Some(value) => raw.insert(key.to_string(), value),
            None => raw.remove(key),
        };
        Self::from_json(&raw)
    }

    /// `hiddenUsageItemSet(limitProviderHiddenItems, provider)`.
    pub(crate) fn hidden_set(&self, provider: &str) -> Vec<String> {
        tm_core::limits::usage_items::hidden_item_set(&self.hidden_items, provider)
    }
}

#[cfg(test)]
mod tests {
    use super::{HistoryOpenMode, LimitViewPrefs};
    use serde_json::json;

    #[::core::prelude::v1::test]
    fn defaults_follow_upstream() {
        let prefs = LimitViewPrefs::default();
        assert!(!prefs.mask_emails && !prefs.show_source && !prefs.codex_reset_forecast);
        assert!(prefs.show_codex_additional && prefs.claude_prepaid_balance);
        assert_eq!(prefs.history_open_mode, HistoryOpenMode::Hover);
        let saved = json!({
            "maskLimitAccountEmails": true,
            "limitsHistoryOpenMode": "off",
            "limitProviderHiddenItems": { "claude": ["spend"] },
            "limitAccountPresentation": { "codex": { "order": ["codex|a"], "labels": { "codex|a": "Work" } } }
        });
        let prefs = LimitViewPrefs::from_json(saved.as_object().unwrap());
        assert!(prefs.mask_emails);
        assert_eq!(prefs.history_open_mode, HistoryOpenMode::Off);
        assert_eq!(prefs.hidden_set("claude"), vec!["spend".to_string()]);
        assert_eq!(prefs.account_presentation["codex"].labels["codex|a"], "Work");
    }
}
