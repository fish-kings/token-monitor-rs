//! Per-provider "visible usage items" (`limits/usageItems.js`): the stable
//! identity of each row a provider's limits card draws, and the stored
//! hidden-item / remembered-history-window settings keyed by it.
//!
//! Keys are the exact JSON strings upstream stores (`JSON.stringify` of a
//! small array), so settings migrate between the apps unchanged.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::catalog;
use super::display::window_label;
use super::model::{LimitWindow, WindowKind, WindowMetric};

/// Rows that keep one identity however the payload carries them.
pub const USAGE_ITEM_IDS: [&str; 3] = ["credits", "spend", "resets"];
const MAX_HIDDEN_ITEMS: usize = 64;

/// The checklist names of the fixed items.
pub fn usage_item_label(id: &str) -> Option<&'static str> {
    match id {
        "credits" => Some("Balance"),
        "spend" => Some("Spend"),
        "resets" => Some("Resets"),
        _ => None,
    }
}

/// A JS number as JSON (integers without `.0`).
fn js_num(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 9e15 { json!(n as i64) } else { json!(n) }
}

/// `legacyLimitWindowKey`: `[kind, label, metric, additional]`.
pub fn legacy_window_key(w: &LimitWindow) -> String {
    json!([w.kind.as_str(), w.label, w.metric.map(WindowMetric::as_str).unwrap_or(""), w.additional]).to_string()
}

/// `limitWindowKey`: backend ids survive renames; cadence separates a
/// feature's primary and secondary windows.
pub fn window_key(w: &LimitWindow) -> String {
    let Some(limit_id) = w.limit_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return legacy_window_key(w);
    };
    let minutes = w.window_minutes.filter(|m| m.is_finite() && *m > 0.0).map(js_num).unwrap_or(Value::Null);
    json!(["id", limit_id, w.kind.as_str(), w.metric.map(WindowMetric::as_str).unwrap_or(""), w.additional, minutes])
        .to_string()
}

/// `limitWindowKeys`: current and legacy key, de-duplicated.
pub fn window_keys(w: &LimitWindow) -> Vec<String> {
    let mut keys = vec![window_key(w)];
    let legacy = legacy_window_key(w);
    if !keys.contains(&legacy) {
        keys.push(legacy);
    }
    keys
}

/// A parsed window key: enough of a window to name and re-key it.
fn parse_window_key(value: &str) -> Option<LimitWindow> {
    if value.encode_utf16().count() > 400 {
        return None;
    }
    let parts: Vec<Value> = serde_json::from_str::<Value>(value).ok()?.as_array()?.clone();
    let metric_of = |v: &Value| -> Option<Option<WindowMetric>> {
        let s = v.as_str()?;
        Some(if s.is_empty() { None } else { WindowMetric::parse(s).or(None) })
    };
    if parts.len() == 6 && parts[0] == "id" {
        let limit_id = parts[1].as_str().filter(|s| !s.trim().is_empty())?;
        let kind_text = parts[2].as_str().filter(|s| !s.is_empty())?;
        parts[3].as_str()?;
        let additional = parts[4].as_bool()?;
        let minutes = match &parts[5] {
            Value::Null => None,
            Value::Number(n) if n.as_f64().is_some_and(|m| m > 0.0) => n.as_f64(),
            _ => return None,
        };
        let mut w = LimitWindow::new(WindowKind::normalize(kind_text)?);
        w.limit_id = Some(limit_id.to_string());
        w.metric = metric_of(&parts[3])?;
        w.additional = additional;
        w.window_minutes = minutes;
        return Some(w);
    }
    if parts.len() != 4 {
        return None;
    }
    let kind_text = parts[0].as_str().filter(|s| !s.is_empty())?;
    let label = parts[1].as_str()?;
    let mut w = LimitWindow::new(WindowKind::normalize(kind_text)?);
    w.label = label.to_string();
    w.metric = metric_of(&parts[2])?;
    w.additional = parts[3].as_bool()?;
    Some(w)
}

/// `normalizeWindowKey`: a stored key in canonical form, or `""`.
pub fn normalize_window_key(value: &str) -> String {
    parse_window_key(value).map(|w| window_key(&w)).unwrap_or_default()
}

/// `normalizeHistoryWindowKey`: a window key, or `[windowKey, currency]`
/// for money windows.
pub fn normalize_history_window_key(value: &str) -> String {
    let key = value.trim();
    if key.is_empty() || key.encode_utf16().count() > 400 {
        return String::new();
    }
    let window = normalize_window_key(key);
    if !window.is_empty() {
        return window;
    }
    let Ok(Value::Array(parts)) = serde_json::from_str::<Value>(key) else { return String::new() };
    if parts.len() != 2 {
        return String::new();
    }
    let (Some(inner), Some(currency)) = (parts[0].as_str(), parts[1].as_str()) else { return String::new() };
    let currency = currency.trim();
    if currency.is_empty() || currency.len() > 16 {
        return String::new();
    }
    let inner = normalize_window_key(inner);
    if inner.is_empty() { String::new() } else { json!([inner, currency]).to_string() }
}

/// `limitUsageItemId`: the item a window's row belongs to.
pub fn usage_item_id(w: &LimitWindow, provider: &str) -> String {
    let provider = provider.trim().to_lowercase();
    match (provider.as_str(), w.metric) {
        ("cline", Some(WindowMetric::Spend)) => return "credits".into(),
        ("claude", None) if w.kind == WindowKind::Billing && w.label == "Usage credits" => return "spend".into(),
        ("openrouter", None) if w.label == "Credits" => return "credits".into(),
        _ => {}
    }
    match w.metric {
        Some(m) => m.as_str().to_string(),
        None => window_key(w),
    }
}

/// `normalizeUsageItemId`.
pub fn normalize_usage_item_id(value: &str) -> String {
    let id = value.trim();
    if USAGE_ITEM_IDS.contains(&id) { id.to_string() } else { normalize_window_key(id) }
}

/// `usageItemFallbackLabel`.
pub fn usage_item_fallback_label(provider: &str, item_id: &str) -> String {
    if let Some(label) = usage_item_label(item_id) {
        return label.into();
    }
    let Some(w) = parse_window_key(item_id) else { return String::new() };
    let label = window_label(&provider.trim().to_lowercase(), &w, w.kind.as_str());
    match (&w.limit_id, w.additional) {
        (Some(id), true) => format!("{id} · {label}"),
        _ => label,
    }
}

fn provider_known(id: &str) -> bool {
    catalog::is_provider_id(id) || catalog::is_plugin_limit_module_id(id)
}

fn hidden_item_list(raw: Option<&Value>) -> Vec<String> {
    let Some(Value::Array(list)) = raw else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    for v in list {
        let id = v.as_str().map(normalize_usage_item_id).unwrap_or_default();
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out.truncate(MAX_HIDDEN_ITEMS);
    out
}

/// `settings.limitProviderHiddenItems`: `{ providerId: [itemId, …] }`.
pub type HiddenItems = BTreeMap<String, Vec<String>>;

/// `normalizeLimitProviderHiddenItems` (from the stored JSON).
pub fn normalize_hidden_items(value: &Value) -> HiddenItems {
    let mut out = HiddenItems::new();
    let Some(map) = value.as_object() else { return out };
    for (key, raw) in map {
        let provider = key.trim().to_lowercase();
        if !provider_known(&provider) {
            continue;
        }
        let items = hidden_item_list(Some(raw));
        if !items.is_empty() {
            out.insert(provider, items);
        }
    }
    out
}

/// `hiddenUsageItemSet`.
pub fn hidden_item_set(value: &HiddenItems, provider: &str) -> Vec<String> {
    value.get(&provider.trim().to_lowercase()).cloned().unwrap_or_default()
}

/// `setUsageItemHidden`: the next setting value.
pub fn set_usage_item_hidden(value: &HiddenItems, provider: &str, item_id: &str, hidden: bool) -> HiddenItems {
    let provider = provider.trim().to_lowercase();
    let mut items = hidden_item_set(value, &provider);
    if hidden {
        if !items.iter().any(|i| i == item_id) {
            items.push(item_id.to_string());
        }
    } else {
        items.retain(|i| i != item_id);
    }
    let mut next = value.clone();
    next.insert(provider, items);
    normalize_hidden_items(&serde_json::to_value(next).unwrap_or(Value::Null))
}

/// `restoreUsageItemDefaults`.
pub fn restore_usage_item_defaults(value: &HiddenItems, provider: &str) -> HiddenItems {
    let mut next = value.clone();
    next.remove(&provider.trim().to_lowercase());
    next
}

/// `isLimitWindowHidden`.
pub fn is_window_hidden(value: &HiddenItems, provider: &str, w: &LimitWindow) -> bool {
    let hidden = hidden_item_set(value, provider);
    !hidden.is_empty() && hidden.contains(&usage_item_id(w, provider))
}

/// `settings.limitsHistoryWindows`: `{ providerId: historyWindowKey }`.
pub type HistoryWindows = BTreeMap<String, String>;

/// `normalizeLimitsHistoryWindows`.
pub fn normalize_history_windows(value: &Value) -> HistoryWindows {
    let mut out = HistoryWindows::new();
    let Some(map) = value.as_object() else { return out };
    for (key, raw) in map {
        let provider = key.trim().to_lowercase();
        if !provider_known(&provider) {
            continue;
        }
        let window = raw.as_str().map(normalize_history_window_key).unwrap_or_default();
        if !window.is_empty() {
            out.insert(provider, window);
        }
    }
    out
}

/// `setLimitsHistoryWindow`.
pub fn set_history_window(value: &HistoryWindows, provider: &str, window_key: &str) -> HistoryWindows {
    let provider = provider.trim().to_lowercase();
    let mut next = value.clone();
    let window = normalize_history_window_key(window_key);
    if window.is_empty() || !provider_known(&provider) {
        next.remove(&provider);
    } else {
        next.insert(provider, window);
    }
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(kind: WindowKind) -> LimitWindow {
        LimitWindow::new(kind)
    }

    #[test]
    fn keys_match_upstream_serialization() {
        let weekly = window(WindowKind::Weekly);
        assert_eq!(window_key(&weekly), r#"["weekly","","",false]"#);
        let mut codex = window(WindowKind::Session);
        codex.limit_id = Some("codex".into());
        codex.window_minutes = Some(300.0);
        assert_eq!(window_key(&codex), r#"["id","codex","session","",false,300]"#);
        assert_eq!(window_keys(&codex).len(), 2);
        assert_eq!(normalize_window_key(r#"["id","codex","session","",false,300]"#), window_key(&codex));
        assert_eq!(normalize_window_key(r#"["weekly", "", "", false]"#), r#"["weekly","","",false]"#);
        assert_eq!(normalize_window_key("[1,2]"), "");
        assert_eq!(
            normalize_history_window_key(r#"[" [\"billing\",\"Balance\",\"credits\",false] ", "USD"]"#),
            r#"["[\"billing\",\"Balance\",\"credits\",false]","USD"]"#
        );
    }

    #[test]
    fn item_ids_and_labels() {
        let mut spend = window(WindowKind::Billing);
        spend.label = "Usage credits".into();
        assert_eq!(usage_item_id(&spend, "claude"), "spend");
        spend.metric = Some(WindowMetric::Spend);
        assert_eq!(usage_item_id(&spend, "cline"), "credits");
        assert_eq!(usage_item_fallback_label("kimi", r#"["session","","",false]"#), "5-hour");
        assert_eq!(
            usage_item_fallback_label("codex", r#"["id","gpt-reserve","weekly","",true,null]"#),
            "gpt-reserve · Weekly"
        );
        assert_eq!(usage_item_fallback_label("codex", "resets"), "Resets");
    }

    #[test]
    fn hidden_item_settings() {
        let stored = json!({ "Claude": ["spend", "bogus", "spend", r#"["weekly","","",false]"#], "nope": ["spend"], "codex": [] });
        let hidden = normalize_hidden_items(&stored);
        assert_eq!(hidden.len(), 1);
        assert_eq!(hidden["claude"], ["spend", r#"["weekly","","",false]"#]);
        assert!(is_window_hidden(&hidden, "claude", &window(WindowKind::Weekly)));
        let next = set_usage_item_hidden(&hidden, "codex", "credits", true);
        assert_eq!(next["codex"], ["credits"]);
        let back = set_usage_item_hidden(&next, "codex", "credits", false);
        assert!(!back.contains_key("codex"));
        assert!(!restore_usage_item_defaults(&hidden, "claude").contains_key("claude"));
        let windows = normalize_history_windows(&json!({ "claude": r#"["weekly","","",false]"#, "codex": "junk" }));
        assert_eq!(windows.len(), 1);
        assert!(set_history_window(&windows, "claude", "").is_empty());
    }
}
