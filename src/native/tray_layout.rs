//! Custom tray layouts (upstream `src/shared/trayLayout.js`): the saved
//! layout's normalization (`normalizeTrayLayout`, kept as JSON so settings
//! round-trip exactly) and its resolution against the live numbers
//! (`resolveTrayLayout`), shared by every surface that draws a layout — the
//! floating bubble's `custom` / `liveTokenRate` content today, the tray and
//! the notch summary once their composers use it.
//!
//! Also the composer's editing helpers (`appendTrayLayoutItem`,
//! `replaceTrayLayoutItem`, `accountOptions`, `sourceWindowOptions`, … and
//! `trayComposer.js`'s `duplicateTrayLayoutItem` / `moveTrayLayoutItemByKey`).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use tm_core::limits::display::{
    credits_amount, credits_currency, credits_meter_percent, format_compact_money, is_credits_window,
    mimo_product_label,
};
use tm_core::limits::model::{LimitProvider, LimitStatus, LimitWindow};
use tm_core::limits::scope::account_selection_key;
use tm_core::usage::Period;

pub const VERSION: u64 = 3;
pub const MAX_ITEMS: usize = 12;
const STYLE_IDS: [&str; 18] = [
    "appIcon",
    "providerIcon",
    "singleBar",
    "doubleBar",
    "doublePercent",
    "doubleReset",
    "doubleInfo",
    "percent",
    "percentReset",
    "reset",
    "tokens",
    "cost",
    "liveTokenRate",
    "account",
    "customText",
    "doubleCustomText",
    "spacer",
    "separatorDot",
];
const ITEM_TYPES: [&str; 6] = ["icon", "bars", "stack", "text", "spacer", "plugin"];
const ACCOUNT_MODES: [&str; 3] = ["lowest", "active", "specific"];
const VALUE_MODES: [&str; 2] = ["remaining", "used"];
const TEXT_METRICS: [&str; 8] =
    ["percent", "percentReset", "reset", "tokens", "cost", "liveTokenRate", "account", "custom"];
const INFO_METRICS: [&str; 6] = ["percent", "percentReset", "reset", "tokens", "cost", "liveTokenRate"];
const STACK_METRICS: [&str; 4] = ["percent", "reset", "mixed", "custom"];
const STACK_ALIGNMENTS: [&str; 2] = ["left", "right"];
const FONT_STYLES: [&str; 4] = ["normal", "condensed", "menubar", "compactMono"];
const ICON_AUTO_MODES: [&str; 4] = ["lowestLimit", "recent", "tokens", "cost"];
const BAR_ICON_MODES: [&str; 4] = ["app", "first", "second", "none"];
const SPACER_SIZES: [&str; 3] = ["narrow", "regular", "wide"];
const SPACER_VARIANTS: [&str; 2] = ["space", "dot"];
const COST_FORMATS: [&str; 2] = ["compact", "full"];
const USAGE_SCOPES: [&str; 2] = ["all", "recent"];
const PERIODS: [&str; 3] = ["today", "month", "allTime"];
const WINDOW_PRESETS: [&str; 6] = ["primary", "secondary", "session", "daily", "weekly", "billing"];
const LIVE_RATE_MODES: [&str; 2] = ["speed", "burn"];
const LIVE_RATE_SCOPES: [&str; 2] = ["all", "device"];

// ---------------------------------------------------------------------------
// JS value coercions
// ---------------------------------------------------------------------------

/// `String(value || '')`
fn js_string(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) | Some(Value::Bool(false)) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Bool(true)) => "true".into(),
        Some(Value::Number(n)) => {
            let f = n.as_f64().unwrap_or(0.0);
            if f == 0.0 {
                String::new()
            } else if f.fract() == 0.0 && f.abs() < 1e21 {
                format!("{}", f as i64)
            } else {
                format!("{f}")
            }
        }
        Some(Value::Array(a)) => a.iter().map(|v| js_string(Some(v))).collect::<Vec<_>>().join(","),
        Some(Value::Object(_)) => "[object Object]".into(),
    }
}

/// `clean(value, max)`: trimmed, at most `max` characters.
fn clean(value: Option<&Value>, max: usize) -> String {
    js_string(value).trim().chars().take(max).collect()
}

fn clean_str(value: &str, max: usize) -> String {
    value.trim().chars().take(max).collect()
}

/// `Number(value)` (NaN for `undefined` and objects).
fn js_number(value: Option<&Value>) -> f64 {
    match value {
        None => f64::NAN,
        Some(Value::Null) => 0.0,
        Some(Value::Bool(b)) => f64::from(u8::from(*b)),
        Some(Value::Number(n)) => n.as_f64().unwrap_or(f64::NAN),
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { 0.0 } else { t.parse().unwrap_or(f64::NAN) }
        }
        Some(Value::Array(a)) if a.is_empty() => 0.0,
        Some(Value::Array(a)) if a.len() == 1 => js_number(a.first()),
        Some(_) => f64::NAN,
    }
}

/// `finite(value)`
fn finite(value: Option<&Value>) -> Option<f64> {
    Some(js_number(value)).filter(|n| n.is_finite())
}

fn one_of(set: &[&str], value: &str) -> bool {
    set.contains(&value)
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn js_round(v: f64) -> f64 {
    (v + 0.5).floor()
}

// ---------------------------------------------------------------------------
// Normalization
// ---------------------------------------------------------------------------

/// `normalizeWindowSelector`
fn normalize_window_selector(value: Option<&Value>, fallback: &str) -> String {
    let selector = clean(value, 160);
    if one_of(&WINDOW_PRESETS, &selector) || is_exact_selector(&selector) { selector } else { fallback.into() }
}

/// `/^exact\|[^|]{1,24}\|.{0,120}$/`
fn is_exact_selector(selector: &str) -> bool {
    let Some(rest) = selector.strip_prefix("exact|") else { return false };
    let Some(bar) = rest.find('|') else { return false };
    let kind = &rest[..bar];
    let label = &rest[bar + 1..];
    let kind_len = kind.chars().count();
    (1..=24).contains(&kind_len) && label.chars().count() <= 120 && !label.contains('\n')
}

/// `windowKey(window)`
pub fn window_key(window: &LimitWindow) -> String {
    let kind = clean_str(window.kind.as_str(), 24);
    let kind = if kind.is_empty() { "other".to_string() } else { kind };
    format!("exact|{kind}|{}", clean_str(&window.label, 120))
}

/// `sourceDefaults(window)`
fn source_defaults(window: &str) -> Value {
    json!({ "provider": "auto", "accountMode": "lowest", "accountKey": "", "window": window, "valueMode": "remaining" })
}

#[derive(Default, Clone, Copy)]
struct CostDefaults {
    full: bool,
    auto_decimals: bool,
}

/// `normalizeCostDisplay(input, defaults)` as the two fields it sets.
fn normalize_cost_display(input: &Value, defaults: CostDefaults) -> (String, Value) {
    let format = clean(input.get("costFormat"), 24);
    let default_format = if defaults.full { "full" } else { "compact" };
    let default_decimals = if defaults.auto_decimals { json!("auto") } else { json!(2) };
    let raw = input.get("costDecimals");
    let decimals = match raw {
        Some(Value::String(s)) if s == "auto" => json!("auto"),
        None | Some(Value::Null) => default_decimals.clone(),
        Some(Value::String(s)) if s.is_empty() => default_decimals.clone(),
        other => match finite(other) {
            Some(n) => json!(js_round(n).clamp(0.0, 4.0) as i64),
            None => default_decimals.clone(),
        },
    };
    (if one_of(&COST_FORMATS, &format) { format } else { default_format.into() }, decimals)
}

fn insert_cost(map: &mut Map<String, Value>, input: &Value, defaults: CostDefaults) {
    let (format, decimals) = normalize_cost_display(input, defaults);
    map.insert("costFormat".into(), json!(format));
    map.insert("costDecimals".into(), decimals);
}

fn normalize_set(value: Option<&Value>, set: &[&str], fallback: &str) -> String {
    let v = clean(value, 24);
    if one_of(set, &v) { v } else { fallback.into() }
}

/// `normalizeSource(input, fallbackWindow)`
fn normalize_source(input: Option<&Value>, fallback_window: &str) -> Value {
    let empty = Value::Object(Map::new());
    let source = input.filter(|v| v.is_object()).unwrap_or(&empty);
    let raw_provider = clean(source.get("provider"), 80).to_lowercase();
    let provider = if raw_provider == "kilocode" { "kilo".to_string() } else { raw_provider };
    let mut map = Map::new();
    map.insert("provider".into(), json!(if provider.is_empty() { "auto".into() } else { provider }));
    map.insert("accountMode".into(), json!(normalize_set(source.get("accountMode"), &ACCOUNT_MODES, "lowest")));
    map.insert("accountKey".into(), json!(clean(source.get("accountKey"), 160)));
    map.insert("window".into(), json!(normalize_window_selector(source.get("window"), fallback_window)));
    map.insert("valueMode".into(), json!(normalize_set(source.get("valueMode"), &VALUE_MODES, "remaining")));
    if source.get("creditsDisplay").and_then(Value::as_str) == Some("percent") {
        map.insert("creditsDisplay".into(), json!("percent"));
    }
    Value::Object(map)
}

/// `infoRowDefaults(metric, window)`
fn info_row_defaults(metric: &str, window: &str) -> Value {
    let metric = if one_of(&INFO_METRICS, metric) { metric } else { "percent" };
    if metric == "liveTokenRate" {
        return json!({ "metric": "liveTokenRate", "rateMode": "speed", "rateScope": "all" });
    }
    let mut row = source_defaults(window).as_object().cloned().unwrap_or_default();
    row.insert("metric".into(), json!(metric));
    row.insert("period".into(), json!("today"));
    if metric == "cost" {
        row.insert("usageScope".into(), json!("all"));
        insert_cost(&mut row, &Value::Null, CostDefaults::default());
    } else if metric == "tokens" {
        row.insert("usageScope".into(), json!("all"));
    }
    Value::Object(row)
}

/// `normalizeInfoRow(input, fallbackMetric, fallbackWindow, options)`
fn normalize_info_row(input: &Value, fallback_metric: &str, fallback_window: &str, cost: CostDefaults) -> Value {
    let empty = Value::Object(Map::new());
    let row = if input.is_object() { input } else { &empty };
    let metric = clean(row.get("metric"), 24);
    let metric = if one_of(&INFO_METRICS, &metric) { metric } else { fallback_metric.to_string() };
    if metric == "liveTokenRate" {
        return json!({
            "metric": "liveTokenRate",
            "rateMode": normalize_set(row.get("rateMode"), &LIVE_RATE_MODES, "speed"),
            "rateScope": normalize_set(row.get("rateScope"), &LIVE_RATE_SCOPES, "all"),
        });
    }
    let mut map = normalize_source(Some(row), fallback_window).as_object().cloned().unwrap_or_default();
    map.insert("metric".into(), json!(metric));
    let period = str_of(row, "period");
    map.insert("period".into(), json!(if one_of(&PERIODS, period) { period } else { "today" }));
    if metric == "cost" {
        map.insert("usageScope".into(), json!(normalize_set(row.get("usageScope"), &USAGE_SCOPES, "all")));
        insert_cost(&mut map, row, cost);
    } else if metric == "tokens" {
        map.insert("usageScope".into(), json!(normalize_set(row.get("usageScope"), &USAGE_SCOPES, "all")));
    }
    Value::Object(map)
}

/// `normalizeBarIcon(value, rowCount)`
fn normalize_bar_icon(value: Option<&Value>, row_count: usize) -> String {
    let mode = clean(value, 24);
    if !one_of(&BAR_ICON_MODES, &mode) {
        return "first".into();
    }
    if mode == "second" && row_count < 2 { "first".into() } else { mode }
}

/// `createTrayLayoutItem(style, { idFactory: () => id })`
pub fn create_item(style: &str, id: &str) -> Value {
    let id = clean_str(id, 80);
    let id = if id.is_empty() { "item".to_string() } else { id };
    let style = if one_of(&STYLE_IDS, style) { style } else { "singleBar" };
    match style {
        "appIcon" | "providerIcon" => json!({
            "id": id, "type": "icon", "style": style,
            "icon": if style == "appIcon" { "app" } else { "provider" },
            "autoMode": "lowestLimit", "period": "today", "source": source_defaults("primary"),
        }),
        "singleBar" => {
            json!({ "id": id, "type": "bars", "style": style, "icon": "first", "rows": [source_defaults("primary")] })
        }
        "doubleBar" => json!({
            "id": id, "type": "bars", "style": style, "icon": "first",
            "rows": [source_defaults("primary"), source_defaults("secondary")],
        }),
        "doublePercent" | "doubleReset" => json!({
            "id": id, "type": "stack", "style": style,
            "metric": if style == "doubleReset" { "reset" } else { "percent" },
            "icon": "first", "fontStyle": "normal",
            "alignment": if style == "doubleReset" { "left" } else { "right" },
            "alignmentCustomized": false,
            "rows": [source_defaults("primary"), source_defaults("secondary")],
        }),
        "doubleInfo" => json!({
            "id": id, "type": "stack", "style": style, "metric": "mixed", "icon": "first",
            "fontStyle": "normal", "alignment": "left", "alignmentCustomized": false,
            "rows": [info_row_defaults("percent", "primary"), info_row_defaults("reset", "primary")],
        }),
        "doubleCustomText" => json!({
            "id": id, "type": "stack", "style": style, "metric": "custom", "icon": "none",
            "fontStyle": "normal", "alignment": "left", "alignmentCustomized": false, "lines": ["Text", "Text"],
        }),
        "customText" => {
            json!({ "id": id, "type": "text", "style": style, "metric": "custom", "fontStyle": "normal", "text": "Text" })
        }
        "liveTokenRate" => json!({
            "id": id, "type": "text", "style": style, "metric": "liveTokenRate",
            "rateMode": "speed", "rateScope": "all", "fontStyle": "normal",
        }),
        "spacer" | "separatorDot" => json!({
            "id": id, "type": "spacer", "style": style,
            "variant": if style == "separatorDot" { "dot" } else { "space" }, "size": "regular",
        }),
        metric => {
            let mut item = json!({
                "id": id, "type": "text", "style": style, "metric": metric, "fontStyle": "normal",
                "period": "today", "source": source_defaults("primary"),
            });
            let map = item.as_object_mut().expect("object");
            if metric == "cost" {
                map.insert("usageScope".into(), json!("all"));
                insert_cost(map, &Value::Null, CostDefaults { full: false, auto_decimals: true });
            } else if metric == "tokens" {
                map.insert("usageScope".into(), json!("all"));
            }
            item
        }
    }
}

/// `PLUGIN_REF_RE`: `<pluginId>/<viewId>`.
fn is_plugin_ref(value: &str) -> bool {
    let Some((plugin, view)) = value.split_once('/') else { return false };
    let plugin_ok = (2..=40).contains(&plugin.len())
        && plugin.chars().next().is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && plugin.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let view_ok = (1..=32).contains(&view.len())
        && view.chars().next().is_some_and(|c| c.is_ascii_lowercase())
        && view.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    plugin_ok && view_ok
}

fn rows_of(input: &Value, key: &str) -> Vec<Value> {
    input.get(key).and_then(Value::as_array).map(|a| a.iter().take(2).cloned().collect()).unwrap_or_default()
}

/// `normalizeItem(input, index, options)`
fn normalize_item(input: &Value, index: usize, cost: CostDefaults) -> Option<Value> {
    if !input.is_object() {
        return None;
    }
    let kind = clean(input.get("type"), 24);
    if !one_of(&ITEM_TYPES, &kind) {
        return None;
    }
    let input_style = str_of(input, "style");
    let input_metric = str_of(input, "metric");
    let style = if one_of(&STYLE_IDS, input_style) {
        input_style.to_string()
    } else {
        match kind.as_str() {
            "icon" => if str_of(input, "icon") == "provider" { "providerIcon" } else { "appIcon" }.into(),
            "bars" => if input.get("rows").and_then(Value::as_array).is_some_and(|r| r.len() > 1) {
                "doubleBar"
            } else {
                "singleBar"
            }
            .into(),
            "stack" => match input_metric {
                "custom" => "doubleCustomText",
                "mixed" => "doubleInfo",
                "reset" => "doubleReset",
                _ => "doublePercent",
            }
            .into(),
            "spacer" => if str_of(input, "variant") == "dot" { "separatorDot" } else { "spacer" }.into(),
            _ => if one_of(&TEXT_METRICS, input_metric) { input_metric } else { "percent" }.into(),
        }
    };
    let id = clean(input.get("id"), 80);
    let id = if id.is_empty() { format!("item-{}", index + 1) } else { id };
    match kind.as_str() {
        "plugin" => {
            let r = clean(input.get("ref"), 80).to_lowercase();
            is_plugin_ref(&r).then(|| json!({ "id": id, "type": "plugin", "style": "plugin", "ref": r }))
        }
        "icon" => {
            let period = str_of(input, "period");
            Some(json!({
                "id": id, "type": "icon", "style": style,
                "icon": if str_of(input, "icon") == "provider" { "provider" } else { "app" },
                "autoMode": normalize_set(input.get("autoMode"), &ICON_AUTO_MODES, "lowestLimit"),
                "period": if one_of(&PERIODS, period) { period } else { "today" },
                "source": normalize_source(input.get("source"), "primary"),
            }))
        }
        "bars" => {
            let rows: Vec<Value> = rows_of(input, "rows")
                .iter()
                .enumerate()
                .map(|(i, r)| normalize_source(Some(r), if i == 0 { "primary" } else { "secondary" }))
                .collect();
            let n = rows.len();
            Some(json!({
                "id": id, "type": "bars",
                "style": if n > 1 { "doubleBar" } else { "singleBar" },
                "icon": normalize_bar_icon(input.get("icon"), n),
                "rows": if rows.is_empty() { vec![source_defaults("primary")] } else { rows },
            }))
        }
        "stack" => {
            let metric = if one_of(&STACK_METRICS, input_metric) {
                input_metric.to_string()
            } else {
                match style.as_str() {
                    "doubleCustomText" => "custom",
                    "doubleInfo" => "mixed",
                    "doubleReset" => "reset",
                    _ => "percent",
                }
                .into()
            };
            let customized = input.get("alignmentCustomized") == Some(&Value::Bool(true));
            let default_alignment = if metric == "percent" { "right" } else { "left" };
            let align = str_of(input, "alignment");
            let alignment = if customized && one_of(&STACK_ALIGNMENTS, align) { align } else { default_alignment };
            let font = normalize_set(input.get("fontStyle"), &FONT_STYLES, "normal");
            if metric == "custom" {
                let mut lines: Vec<String> = rows_of(input, "lines").iter().map(|l| clean(Some(l), 40)).collect();
                while lines.len() < 2 {
                    lines.push("Text".into());
                }
                return Some(json!({
                    "id": id, "type": "stack", "style": "doubleCustomText", "metric": metric, "icon": "none",
                    "fontStyle": font, "alignment": alignment, "alignmentCustomized": customized, "lines": lines,
                }));
            }
            if metric == "mixed" {
                let mut rows: Vec<Value> = rows_of(input, "rows")
                    .iter()
                    .enumerate()
                    .map(|(i, r)| normalize_info_row(r, if i == 0 { "percent" } else { "reset" }, "primary", cost))
                    .collect();
                while rows.len() < 2 {
                    rows.push(info_row_defaults(if rows.is_empty() { "percent" } else { "reset" }, "primary"));
                }
                let n = rows.len();
                return Some(json!({
                    "id": id, "type": "stack", "style": "doubleInfo", "metric": metric,
                    "icon": normalize_bar_icon(input.get("icon"), n), "fontStyle": font,
                    "alignment": alignment, "alignmentCustomized": customized, "rows": rows,
                }));
            }
            let mut rows: Vec<Value> = rows_of(input, "rows")
                .iter()
                .enumerate()
                .map(|(i, r)| normalize_source(Some(r), if i == 0 { "primary" } else { "secondary" }))
                .collect();
            while rows.len() < 2 {
                rows.push(source_defaults(if rows.is_empty() { "primary" } else { "secondary" }));
            }
            let n = rows.len();
            Some(json!({
                "id": id, "type": "stack",
                "style": if metric == "reset" { "doubleReset" } else { "doublePercent" },
                "metric": metric, "icon": normalize_bar_icon(input.get("icon"), n), "fontStyle": font,
                "alignment": alignment, "alignmentCustomized": customized, "rows": rows,
            }))
        }
        "spacer" => {
            let v = clean(input.get("variant"), 24);
            let variant = if one_of(&SPACER_VARIANTS, &v) {
                v
            } else if style == "separatorDot" {
                "dot".into()
            } else {
                "space".into()
            };
            Some(json!({
                "id": id, "type": "spacer",
                "style": if variant == "dot" { "separatorDot" } else { "spacer" },
                "variant": variant, "size": normalize_set(input.get("size"), &SPACER_SIZES, "regular"),
            }))
        }
        _ => {
            let metric = if one_of(&TEXT_METRICS, input_metric) { input_metric } else { "percent" };
            let font = normalize_set(input.get("fontStyle"), &FONT_STYLES, "normal");
            if metric == "custom" || style == "customText" {
                return Some(json!({
                    "id": id, "type": "text", "style": "customText", "metric": "custom",
                    "fontStyle": font, "text": clean(input.get("text"), 40),
                }));
            }
            if metric == "liveTokenRate" || style == "liveTokenRate" {
                return Some(json!({
                    "id": id, "type": "text", "style": "liveTokenRate", "metric": "liveTokenRate",
                    "rateMode": normalize_set(input.get("rateMode"), &LIVE_RATE_MODES, "speed"),
                    "rateScope": normalize_set(input.get("rateScope"), &LIVE_RATE_SCOPES, "all"),
                    "fontStyle": font,
                }));
            }
            let period = str_of(input, "period");
            let mut item = json!({
                "id": id, "type": "text",
                "style": if one_of(&STYLE_IDS, &style) { style.as_str() } else { metric },
                "metric": metric, "fontStyle": font,
                "period": if one_of(&PERIODS, period) { period } else { "today" },
                "source": normalize_source(input.get("source"), "primary"),
            });
            let map = item.as_object_mut().expect("object");
            if metric == "cost" {
                map.insert("usageScope".into(), json!(normalize_set(input.get("usageScope"), &USAGE_SCOPES, "all")));
                insert_cost(map, input, cost);
            } else if metric == "tokens" {
                map.insert("usageScope".into(), json!(normalize_set(input.get("usageScope"), &USAGE_SCOPES, "all")));
            }
            Some(item)
        }
    }
}

/// `uniqueItemId(value, usedIds)`
fn unique_item_id(value: &str, used: &std::collections::HashSet<String>) -> String {
    let base = clean_str(value, 80);
    let base = if base.is_empty() { "item".to_string() } else { base };
    if !used.contains(&base) {
        return base;
    }
    let mut suffix = 2;
    loop {
        let ending = format!("-{suffix}");
        let keep = 80usize.saturating_sub(ending.chars().count());
        let candidate = format!("{}{ending}", base.chars().take(keep).collect::<String>());
        if !used.contains(&candidate) {
            return candidate;
        }
        suffix += 1;
    }
}

/// `createDefaultTrayLayout()`
pub fn default_layout() -> Value {
    json!({ "version": VERSION, "items": [create_item("appIcon", "app-icon")] })
}

/// `normalizeTrayLayout(input, fallback)`
pub fn normalize_layout(input: Option<&Value>) -> Value {
    normalize_with_fallback(input, &default_layout())
}

fn normalize_with_fallback(input: Option<&Value>, fallback: &Value) -> Value {
    let Some(input) = input.filter(|v| v.is_object()) else {
        return normalize_with_fallback(Some(fallback), &json!({ "version": VERSION, "items": [] }));
    };
    let version = finite(input.get("version"));
    let cost = if version.is_none_or(|v| v < 3.0) {
        CostDefaults { full: true, auto_decimals: true }
    } else {
        CostDefaults::default()
    };
    let mut items = Vec::new();
    let mut used = std::collections::HashSet::new();
    for candidate in input.get("items").and_then(Value::as_array).into_iter().flatten() {
        let Some(mut item) = normalize_item(candidate, items.len(), cost) else { continue };
        let id = unique_item_id(str_of(&item, "id"), &used);
        used.insert(id.clone());
        item["id"] = json!(id);
        items.push(item);
        if items.len() >= MAX_ITEMS {
            break;
        }
    }
    json!({ "version": VERSION, "items": items })
}

/// `liveTokenRateTrayLayout()` (renderer `app.js`): the app mark beside the
/// live rate.
pub fn live_token_rate_layout() -> Value {
    json!({
        "version": VERSION,
        "items": [create_item("appIcon", "live-rate-app-icon"), create_item("liveTokenRate", "live-rate-value")],
    })
}

/// `liveTokenRateItems(layout)`: the live-rate items and info rows.
pub fn live_token_rate_items(layout: Option<&Value>) -> Vec<Value> {
    let normalized = normalize_layout(layout);
    let mut out = Vec::new();
    for item in normalized["items"].as_array().into_iter().flatten() {
        if str_of(item, "metric") == "liveTokenRate" {
            out.push(item.clone());
        } else if str_of(item, "type") == "stack" && str_of(item, "metric") == "mixed" {
            for row in item["rows"].as_array().into_iter().flatten() {
                if str_of(row, "metric") == "liveTokenRate" {
                    out.push(row.clone());
                }
            }
        }
    }
    out
}

/// `trayLayoutNeedsClock(layout)`: reset countdowns tick every minute.
pub fn needs_clock(layout: Option<&Value>) -> bool {
    let normalized = normalize_layout(layout);
    normalized["items"].as_array().into_iter().flatten().any(|item| {
        let metric = str_of(item, "metric");
        match str_of(item, "type") {
            "text" => metric == "reset" || metric == "percentReset",
            "stack" if metric == "reset" => true,
            "stack" => {
                metric == "mixed"
                    && item["rows"].as_array().into_iter().flatten().any(|r| {
                        let m = str_of(r, "metric");
                        m == "reset" || m == "percentReset"
                    })
            }
            _ => false,
        }
    })
}

// ---------------------------------------------------------------------------
// Editing (the composer)
// ---------------------------------------------------------------------------

fn items_mut(layout: &mut Value) -> &mut Vec<Value> {
    if !layout["items"].is_array() {
        layout["items"] = json!([]);
    }
    layout["items"].as_array_mut().expect("items")
}

fn index_of(layout: &Value, id: &str) -> Option<usize> {
    layout["items"].as_array()?.iter().position(|i| str_of(i, "id") == id)
}

/// A fresh item id (`nextItemId`).
fn next_item_id() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("item-{}-{}", radix36(ms), radix36(n.wrapping_mul(2_654_435_761) % 2_176_782_336))
}

fn radix36(mut v: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if v == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while v > 0 {
        out.push(DIGITS[(v % 36) as usize]);
        v /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// `replaceTrayLayoutItem(layout, itemId, patch)`: shallow-merge `patch`
/// into the item and renormalize it.
pub fn replace_item(layout: &Value, id: &str, patch: &Value) -> Value {
    let mut normalized = normalize_layout(Some(layout));
    let Some(index) = index_of(&normalized, id) else { return normalized };
    let mut merged = normalized["items"][index].as_object().cloned().unwrap_or_default();
    if let Some(p) = patch.as_object() {
        for (k, v) in p {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged.insert("id".into(), json!(id));
    if let Some(next) = normalize_item(&Value::Object(merged), index, CostDefaults::default()) {
        items_mut(&mut normalized)[index] = next;
    }
    normalized
}

/// `removeTrayLayoutItem(layout, itemId)`
pub fn remove_item(layout: &Value, id: &str) -> Value {
    let mut normalized = normalize_layout(Some(layout));
    items_mut(&mut normalized).retain(|i| str_of(i, "id") != id);
    normalized
}

/// `appendTrayLayoutItem(layout, style)` (a plugin `ref` is not offered:
/// the rewrite has no plugin views).
pub fn append_item(layout: &Value, style: &str) -> Value {
    let mut normalized = normalize_layout(Some(layout));
    if normalized["items"].as_array().map_or(0, Vec::len) >= MAX_ITEMS {
        return normalized;
    }
    let item = create_item(style, &next_item_id());
    items_mut(&mut normalized).push(item);
    // Ids stay unique (`normalizeTrayLayout` on the next read).
    normalize_layout(Some(&normalized))
}

/// `moveTrayLayoutItem(layout, itemId, targetIndex)`
pub fn move_item(layout: &Value, id: &str, target: usize) -> Value {
    let mut normalized = normalize_layout(Some(layout));
    let Some(from) = index_of(&normalized, id) else { return normalized };
    let items = items_mut(&mut normalized);
    let item = items.remove(from);
    let to = target.min(items.len());
    items.insert(to, item);
    normalized
}

/// `duplicateTrayLayoutItem(layoutApi, layout, itemId)`
pub fn duplicate_item(layout: &Value, id: &str) -> Value {
    let current = normalize_layout(Some(layout));
    let Some(index) = index_of(&current, id) else { return current };
    let count = current["items"].as_array().map_or(0, Vec::len);
    if count >= MAX_ITEMS {
        return current;
    }
    let item = current["items"][index].clone();
    let appended = append_item(&current, str_of(&item, "style"));
    let Some(new_id) = appended["items"].get(count).map(|i| str_of(i, "id").to_string()) else { return current };
    let mut patch = item;
    patch["id"] = json!(new_id);
    replace_item(&appended, &new_id, &patch)
}

/// `moveTrayLayoutItemByKey`: ArrowLeft / ArrowRight by one slot.
pub fn move_item_by_key(layout: &Value, id: &str, left: bool) -> Option<Value> {
    let current = normalize_layout(Some(layout));
    let index = index_of(&current, id)?;
    let len = current["items"].as_array().map_or(0, Vec::len);
    let next = if left { index.checked_sub(1)? } else { (index + 1 < len).then_some(index + 1)? };
    Some(move_item(&current, id, next))
}

/// `providerOptions(stats)`: the usable providers, once each.
pub fn provider_options(stats: &LayoutStats) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for p in stats.providers.iter().filter(|p| usable(p)) {
        let id = provider_id(p);
        if !id.is_empty() && !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// `selectionKey(provider)`
fn selection_key(p: &LimitProvider) -> String {
    account_selection_key(&provider_id(p), &p.account_key, &p.region)
}

/// One `accountOptions` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct AccountOption {
    pub value: String,
    pub label: String,
    pub provider: String,
}

/// `accountOptions(stats, provider)`
pub fn account_options(stats: &LayoutStats, provider: &str) -> Vec<AccountOption> {
    let id = clean_str(provider, 80).to_lowercase();
    let rows: Vec<&LimitProvider> = stats.providers.iter().filter(|p| usable(p) && provider_id(p) == id).collect();
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for p in &rows {
        let label = account_label(p, &rows);
        let key = selection_key(p);
        let key = if key.is_empty() { format!("{id}:{label}") } else { key };
        if !seen.insert(key.clone()) {
            continue;
        }
        out.push(AccountOption { value: key, label, provider: id.clone() });
    }
    out
}

/// One `sourceWindowOptions` entry.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowOption {
    pub value: String,
    pub kind: String,
    pub label: String,
    pub credits: bool,
}

/// `windowOptions(stats, provider, accountKey)`
fn window_options(stats: &LayoutStats, provider: &str, account_key: &str) -> Vec<WindowOption> {
    let id = clean_str(provider, 80).to_lowercase();
    let key = clean_str(account_key, 160);
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for p in stats.providers.iter().filter(|p| usable(p)) {
        if !id.is_empty() && id != "auto" && provider_id(p) != id {
            continue;
        }
        if !key.is_empty() && selection_key(p) != key && clean_str(&p.account_key, 160) != key {
            continue;
        }
        for w in &p.windows {
            if !w.show_meter || window_percent(p, w).is_none() {
                continue;
            }
            let value = window_key(w);
            if !seen.insert(value.clone()) {
                continue;
            }
            out.push(WindowOption {
                value,
                kind: clean_str(w.kind.as_str(), 24),
                label: clean_str(&w.label, 120),
                credits: is_credits_window(w),
            });
        }
    }
    out
}

/// `sourceWindowOptions(stats, source)`
pub fn source_window_options(stats: &LayoutStats, source: &Value, options: &ResolveOptions) -> Vec<WindowOption> {
    let normalized = normalize_source(Some(source), "primary");
    let with_window = |w: &str| {
        let mut s = normalized.clone();
        s["window"] = json!(w);
        s
    };
    let window_of = |sel: &Selection| &stats.providers[sel.provider_index].windows[sel.window_index];
    if str_of(&normalized, "provider") != "auto" {
        let account =
            if str_of(&normalized, "accountMode") == "specific" { str_of(&normalized, "accountKey") } else { "" };
        let selected_key = select_source(stats, &normalized, options).map(|s| window_key(window_of(&s)));
        let mut out: Vec<WindowOption> = window_options(stats, str_of(&normalized, "provider"), account)
            .into_iter()
            .filter(|e| select_source(stats, &with_window(&e.value), options).is_some())
            .collect();
        out.sort_by_key(|e| Some(&e.value) != selected_key.as_ref());
        return out;
    }
    let mut selectors = vec![str_of(&normalized, "window").to_string()];
    for s in ["primary", "secondary", "session", "weekly", "billing"] {
        if !selectors.iter().any(|x| x == s) {
            selectors.push(s.into());
        }
    }
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for selector in selectors {
        let Some(sel) = select_source(stats, &with_window(&selector), options) else { continue };
        let record = &stats.providers[sel.provider_index];
        let window = window_of(&sel);
        let identity = format!("{}|{}|{}", sel.provider, selection_key(record), window_key(window));
        if !seen.insert(identity) {
            continue;
        }
        out.push(WindowOption {
            value: selector,
            kind: clean_str(window.kind.as_str(), 24),
            label: clean_str(&window.label, 120),
            credits: is_credits_window(window),
        });
    }
    out
}

// ---------------------------------------------------------------------------
// Resolution
// ---------------------------------------------------------------------------

/// One live-rate reading (`createLiveTokenRateGroupTracker().getSample()`).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RateSample {
    /// tok/s
    pub speed: Option<f64>,
    /// tokens per minute
    pub burn: Option<f64>,
    /// The reading has expired but is still shown dimmed.
    pub idle: bool,
}

/// `displayLiveTokenRateSamples()`: `{ all, device }`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LiveRates {
    pub all: Option<RateSample>,
    pub device: Option<RateSample>,
}

/// What a layout reads (`statsForTrayComposer()` / `desktopSurfaceStats()`).
pub struct LayoutStats<'a> {
    pub today: &'a Period,
    pub month: &'a Period,
    pub all_time: &'a Period,
    pub providers: &'a [LimitProvider],
}

impl LayoutStats<'_> {
    fn period(&self, key: &str) -> &Period {
        match key {
            "month" => self.month,
            "allTime" => self.all_time,
            _ => self.today,
        }
    }
}

/// `resolveTrayLayout` options.
pub struct ResolveOptions<'a> {
    pub now_ms: i64,
    /// `activeAccountKeys` (`{ codex: key }` when an active Codex account is known).
    pub active_account_keys: BTreeMap<String, String>,
    /// `availableProviderIds` (the loaded tray marks).
    pub has_mark: &'a dyn Fn(&str) -> bool,
    pub live_rates: LiveRates,
    /// `stats.localRecentUsageActivity.provider`
    pub recent_provider: Option<String>,
}

/// A resolved selection (`selectSource`).
#[derive(Debug, Clone)]
pub struct Selection {
    pub provider: String,
    pub provider_index: usize,
    pub window_index: usize,
    pub remaining: Option<f64>,
    pub percent: Option<f64>,
    pub money_text: String,
    pub credits_percent: bool,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BarRow {
    pub available: bool,
    pub percent: Option<f64>,
    pub provider: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TextRow {
    pub available: bool,
    pub text: String,
    pub provider: String,
}

/// A resolved, drawable item.
#[derive(Debug, Clone, PartialEq)]
pub enum Resolved {
    Icon { provider: String },
    Bars { icon: String, rows: Vec<BarRow> },
    Stack { icon: String, font_style: String, alignment: String, rows: Vec<TextRow> },
    Text { font_style: String, text: String, available: bool, metric: String },
    Spacer { variant: String, size: String },
}

impl Resolved {
    /// `customTrayItemProvider(item)`: the mark an item draws, if any.
    pub fn provider(&self) -> Option<String> {
        match self {
            Resolved::Icon { provider } => Some(if provider.is_empty() { "app".into() } else { provider.clone() }),
            Resolved::Bars { icon, rows } => {
                mark_for(icon, &rows.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>())
            }
            Resolved::Stack { icon, rows, .. } => {
                mark_for(icon, &rows.iter().map(|r| r.provider.as_str()).collect::<Vec<_>>())
            }
            _ => None,
        }
    }
}

fn mark_for(icon: &str, providers: &[&str]) -> Option<String> {
    match icon {
        "none" => None,
        "app" => Some("app".into()),
        _ => Some(preferred_row_provider(providers, if icon == "second" { 1 } else { 0 })),
    }
}

/// `preferredRowProvider(rows, preferredIndex)` over the first two rows.
pub fn preferred_row_provider(providers: &[&str], preferred: usize) -> String {
    let rows = &providers[..providers.len().min(2)];
    let norm = |p: &str| clean_str(p, 80).to_lowercase();
    rows.get(preferred)
        .map(|p| norm(p))
        .filter(|p| !p.is_empty())
        .or_else(|| rows.iter().map(|p| norm(p)).find(|p| !p.is_empty()))
        .unwrap_or_default()
}

fn provider_id(p: &LimitProvider) -> String {
    clean_str(&p.provider, 80).to_lowercase()
}

fn usable(p: &LimitProvider) -> bool {
    p.status == LimitStatus::Ok && !p.stale && !tm_core::limits::catalog::is_model_list(&p.provider)
}

fn clamp_percent(v: Option<f64>) -> Option<f64> {
    v.filter(|v| v.is_finite()).map(|v| v.clamp(0.0, 100.0))
}

/// `displayPercent(window, valueMode)`
pub fn display_percent(window: &LimitWindow, value_mode: &str) -> Option<f64> {
    let remaining = clamp_percent(window.remaining_percent);
    let used = clamp_percent(window.used_percent);
    if value_mode == "used" {
        return remaining.map(|r| 100.0 - r).or(used);
    }
    remaining.or(used.map(|u| 100.0 - u))
}

/// `windowPercent(provider, window)`
fn window_percent(provider: &LimitProvider, window: &LimitWindow) -> Option<f64> {
    if is_credits_window(window) {
        credits_meter_percent(provider, window, true)
    } else {
        display_percent(window, "remaining")
    }
}

/// `meteredWindows(provider)` as indices.
fn metered_windows(provider: &LimitProvider) -> Vec<usize> {
    let codex = provider_id(provider) == "codex";
    provider
        .windows
        .iter()
        .enumerate()
        .filter(|(_, w)| w.show_meter && !(codex && w.additional) && window_percent(provider, w).is_some())
        .map(|(i, _)| i)
        .collect()
}

/// `preferredWindow(provider, kind)`
fn preferred_window(provider: &LimitProvider, kind: Option<&str>) -> Option<usize> {
    let windows: Vec<usize> = metered_windows(provider)
        .into_iter()
        .filter(|i| kind.is_none_or(|k| provider.windows[*i].kind.as_str() == k))
        .collect();
    if windows.len() < 2 {
        return windows.first().copied();
    }
    let canonical: &[&str] = match kind {
        Some("weekly") => &["", "weekly"],
        Some("billing") => &["", "total"],
        _ => &[""],
    };
    windows
        .iter()
        .copied()
        .find(|i| canonical.contains(&clean_str(&provider.windows[*i].label, 160).to_lowercase().as_str()))
        .or_else(|| {
            let mut pick: Option<usize> = None;
            for i in &windows {
                let lower = match pick {
                    None => true,
                    Some(p) => js_lt(
                        window_percent(provider, &provider.windows[*i]),
                        window_percent(provider, &provider.windows[p]),
                    ),
                };
                if lower {
                    pick = Some(*i);
                }
            }
            pick
        })
}

/// `a < b` with JS null coercion (null → 0).
fn js_lt(a: Option<f64>, b: Option<f64>) -> bool {
    a.unwrap_or(0.0) < b.unwrap_or(0.0)
}

/// `selectWindow(provider, selector)`
fn select_window(provider: &LimitProvider, selector: &str) -> Option<usize> {
    let normalized = normalize_window_selector(Some(&json!(selector)), "primary");
    if normalized.starts_with("exact|") {
        return metered_windows(provider).into_iter().find(|i| window_key(&provider.windows[*i]) == normalized);
    }
    if matches!(normalized.as_str(), "session" | "daily" | "weekly" | "billing") {
        return preferred_window(provider, Some(&normalized));
    }
    let primary = preferred_window(provider, Some("session"))
        .or_else(|| preferred_window(provider, Some("daily")))
        .or_else(|| preferred_window(provider, Some("weekly")))
        .or_else(|| preferred_window(provider, Some("billing")))
        .or_else(|| metered_windows(provider).first().copied());
    if normalized == "secondary" {
        let primary = primary?;
        return metered_windows(provider).into_iter().find(|i| *i != primary);
    }
    primary
}

/// `activeAccountCandidate(provider, options)`
fn active_account_candidate(provider: &LimitProvider, options: &ResolveOptions) -> bool {
    let id = provider_id(provider);
    if let Some(key) = options.active_account_keys.get(&id).map(|k| clean_str(k, 160)).filter(|k| !k.is_empty()) {
        return clean_str(&provider.account_key, 160) == key;
    }
    if id != "codex" {
        return true;
    }
    clean_str(&provider.source_detail, 160).to_lowercase() != "managed"
}

/// `selectSource(stats, source, options)`
pub fn select_source(stats: &LayoutStats, source: &Value, options: &ResolveOptions) -> Option<Selection> {
    let normalized = normalize_source(Some(source), "primary");
    let wanted = str_of(&normalized, "provider");
    let mode = str_of(&normalized, "accountMode");
    let key = str_of(&normalized, "accountKey");
    let value_mode = str_of(&normalized, "valueMode");
    let mut selected: Option<Selection> = None;
    for (index, provider) in stats.providers.iter().enumerate() {
        if !usable(provider) {
            continue;
        }
        if wanted != "auto" && provider_id(provider) != wanted {
            continue;
        }
        if mode == "active" && !active_account_candidate(provider, options) {
            continue;
        }
        if mode == "specific"
            && account_selection_key(&provider_id(provider), &provider.account_key, &provider.region) != key
            && clean_str(&provider.account_key, 160) != key
        {
            continue;
        }
        let Some(wi) = select_window(provider, str_of(&normalized, "window")) else { continue };
        let window = &provider.windows[wi];
        let remaining = window_percent(provider, window);
        if selected.as_ref().is_none_or(|s| js_lt(remaining, s.remaining)) {
            let credits = is_credits_window(window);
            let (units, locale) = tm_core::compact::active();
            selected = Some(Selection {
                provider: provider_id(provider),
                provider_index: index,
                window_index: wi,
                remaining,
                percent: if credits {
                    if value_mode == "used" { remaining.map(|r| 100.0 - r) } else { remaining }
                } else {
                    display_percent(window, value_mode)
                },
                money_text: if credits {
                    format_compact_money(
                        credits_amount(provider, Some(window)),
                        Some(&credits_currency(provider, Some(window))),
                        units,
                        &locale,
                    )
                } else {
                    String::new()
                },
                credits_percent: str_of(&normalized, "creditsDisplay") == "percent",
                resets_at: window.resets_at.clone(),
            });
        }
    }
    selected
}

/// `formatPercent(value)`
fn format_percent(value: Option<f64>) -> String {
    match clamp_percent(value) {
        Some(p) => format!("{}%", js_round(p) as i64),
        None => "--".into(),
    }
}

/// `formatSelectionHeadline(selection)`
fn format_headline(selection: Option<&Selection>) -> String {
    let Some(s) = selection else { return "--".into() };
    let credits_percent = !s.money_text.is_empty() && s.credits_percent && s.percent.is_some();
    if credits_percent || s.money_text.is_empty() { format_percent(s.percent) } else { s.money_text.clone() }
}

/// `formatResetCountdown(value, nowMs)`
pub fn format_reset_countdown(value: Option<&str>, now_ms: i64) -> String {
    let Some(reset) = value.and_then(|v| chrono::DateTime::parse_from_rfc3339(v.trim()).ok()) else {
        return String::new();
    };
    let remaining = ((reset.timestamp_millis() - now_ms) as f64 / 60000.0).ceil().max(0.0) as i64;
    if remaining < 60 {
        return format!("{remaining}m");
    }
    let hours = remaining / 60;
    let minutes = remaining % 60;
    if hours < 24 {
        return format!("{hours}h {minutes:02}m");
    }
    format!("{}d {}h", hours / 24, hours % 24)
}

/// `formatCompactNumber(value, options)` (tray style).
fn format_compact_number(value: f64) -> String {
    super::tray_text::format_compact_tray(value)
}

/// `formatCompactCurrencyFromUsd(value, currency, units, locale, { compact, fractionDigits })`
pub fn format_cost(value: f64, cost_format: &str, decimals: &Value) -> String {
    use tm_core::compact::{Units, effective_units, threshold};
    let (code, rate) = tm_core::currency::active();
    let currency = tm_core::currency::currency(code);
    let amount = tm_core::currency::convert_usd(value, rate);
    let (units, locale) = tm_core::compact::active();
    let digits: Option<usize> = match decimals {
        Value::String(s) if s == "auto" || s.is_empty() => None,
        Value::Null => None,
        other => finite(Some(other)).map(|n| js_round(n).clamp(0.0, 4.0) as usize),
    };
    if cost_format == "full" || !amount.is_finite() || amount.abs() < threshold(units, &locale) as f64 {
        let digits = digits.unwrap_or(currency.fraction_digits as usize);
        return format!(
            "{}{}",
            currency.symbol,
            group_thousands(&format!("{:.digits$}", if amount == 0.0 { 0.0 } else { amount }))
        );
    }
    let effective = effective_units(units, &locale);
    let table: Vec<(f64, String)> = match effective {
        Units::Western => vec![(1e3, "K".into()), (1e6, "M".into()), (1e9, "B".into())],
        Units::Localized => {
            let sample = tm_core::compact::format_tokens(1e8, Units::Localized, &locale);
            let big: String = sample.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.').into();
            let small_sample = tm_core::compact::format_tokens(1e4, Units::Localized, &locale);
            let small: String = small_sample.trim_start_matches(|c: char| c.is_ascii_digit() || c == '.').into();
            vec![(1e4, small), (1e8, big)]
        }
    };
    let abs = amount.abs();
    let Some(mut index) = table.iter().rposition(|(d, _)| abs >= *d) else {
        return format!("{}{amount}", currency.symbol);
    };
    let scaled = |i: usize| {
        let v = amount / table[i].0;
        let d = digits.unwrap_or(if effective == Units::Localized { if v.abs() < 10.0 { 2 } else { 1 } } else { 1 });
        format!("{v:.d$}")
    };
    let mut display = scaled(index);
    let boundary = if effective == Units::Localized { 10_000.0 } else { 1_000.0 };
    if display.parse::<f64>().unwrap_or(0.0).abs() >= boundary && index < table.len() - 1 {
        index += 1;
        display = scaled(index);
    }
    if digits.is_none() && display.contains('.') {
        display = display.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    format!("{}{display}{}", currency.symbol, table[index].1)
}

/// `Intl.NumberFormat('en-US')` grouping of a fixed-point string.
fn group_thousands(fixed: &str) -> String {
    let (sign, rest) = fixed.strip_prefix('-').map(|r| ("-", r)).unwrap_or(("", fixed));
    let (int, frac) = rest.split_once('.').map(|(i, f)| (i, Some(f))).unwrap_or((rest, None));
    let mut grouped = String::new();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (int.len() - i) % 3 == 0 {
            grouped.push(',');
        }
        grouped.push(c);
    }
    match frac {
        Some(f) => format!("{sign}{grouped}.{f}"),
        None => format!("{sign}{grouped}"),
    }
}

/// `formatLiveTokenRate(value)` (renderer `app.js`).
pub fn format_live_rate(value: f64) -> String {
    let rate = if value.is_finite() { value.max(0.0) } else { 0.0 };
    if rate > 0.0 && rate < 0.1 {
        return "<0.1".into();
    }
    if rate > 0.0 && rate < 1.0 {
        let text = format!("{rate:.1}");
        return text.trim_end_matches('0').trim_end_matches('.').to_string();
    }
    tm_core::compact::format(rate)
}

/// `accountLabel(provider, siblings)` (no translator: the bubble draws the
/// English Alibaba plan names, as upstream's resolver does).
fn account_label(provider: &LimitProvider, siblings: &[&LimitProvider]) -> String {
    let id = provider_id(provider);
    if id == "alibaba" && !provider.region.is_empty() {
        let plan = if provider.region.ends_with("-personal") { "Personal" } else { "Team" };
        let site = if provider.region.starts_with("intl") { "International" } else { "China mainland" };
        let name = [&provider.account_name, &provider.account_email]
            .into_iter()
            .map(|s| clean_str(s, 160))
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        return [name, format!("{site} · {plan}")]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · ");
    }
    let email = clean_str(&provider.account_email, 160);
    let name = clean_str(&provider.account_name, 160);
    let product = if id == "mimo" { mimo_product_label(provider).to_string() } else { String::new() };
    if !product.is_empty() {
        let rows: Vec<&LimitProvider> = siblings.iter().copied().filter(|r| provider_id(r) == id).collect();
        if !rows.is_empty() && mimo_account_groups(&rows) == 1 {
            return product;
        }
        return [email, name, product].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ");
    }
    let label = [&email, &name, &provider.account_label, &provider.plan_label, &provider.account_key]
        .into_iter()
        .find(|s| !s.is_empty())
        .map(|s| clean_str(s, 160))
        .unwrap_or_default();
    if label.is_empty() { id } else { label }
}

/// `mimoAccountGroups(providers).length`
fn mimo_account_groups(providers: &[&LimitProvider]) -> usize {
    let mut keys = std::collections::HashSet::new();
    for (index, provider) in providers.iter().enumerate() {
        let name = provider.account_name.trim();
        let suffix = mimo_suffix(name);
        let email = provider.account_email.trim().to_lowercase();
        let key = if let Some(s) = suffix {
            format!("suffix:{}", s.to_lowercase())
        } else if !email.is_empty() {
            format!("email:{email}")
        } else if !name.is_empty() {
            format!("name:{}", name.to_lowercase())
        } else {
            format!(
                "row:{}",
                if provider.account_key.is_empty() { index.to_string() } else { provider.account_key.clone() }
            )
        };
        keys.insert(key);
    }
    keys.len()
}

/// `/(?:^|\s(?:·\s)?)(MiMo [a-f0-9]{7})$/i`
fn mimo_suffix(name: &str) -> Option<&str> {
    let chars: Vec<(usize, char)> = name.char_indices().collect();
    if chars.len() < 12 {
        return None;
    }
    let start = chars[chars.len() - 12].0;
    let tail = &name[start..];
    let ok = tail[..5].eq_ignore_ascii_case("mimo ") && tail[5..].chars().all(|c| c.is_ascii_hexdigit());
    if !ok {
        return None;
    }
    let before = &name[..start];
    (before.is_empty() || before.ends_with(char::is_whitespace)).then_some(tail)
}

/// `pickRecentUsageActivity(stats).provider` over the local periods'
/// sessions (`lastUsedAt || startedAt`) and the native sessions
/// (`lastMessageAt || createdAt || startedAt`, given as `(client, ms)`);
/// ties go to the alphabetically first client.
pub fn pick_recent_usage_provider(periods: &[&Period], native: &[(String, i64)]) -> Option<String> {
    let mut latest: Option<(String, i64)> = None;
    let mut consider = |client: &str, at: i64| {
        let client = client.trim().to_lowercase();
        if client.is_empty() || at <= 0 {
            return;
        }
        let newer = match &latest {
            None => true,
            Some((c, t)) => at > *t || (at == *t && client < *c),
        };
        if newer {
            latest = Some((client, at));
        }
    };
    for period in periods {
        for session in period.sessions.values() {
            consider(&session.client, session.last_active_ms.or(session.first_active_ms).unwrap_or(0));
        }
    }
    for (client, at) in native {
        consider(client, *at);
    }
    latest.map(|(c, _)| c)
}

/// The active Codex account key for `activeAccountKeys`
/// (`renderCustomTrayLayout`): the selected account (`codexActiveAccount`,
/// which follows the local live login) or the detected one
/// (`localLiveCodexProvider`), when the stats hold a Codex row for it.
/// `local` is this device's limits; a live login is a Codex row that is ok
/// and not a managed account (`isCodexLiveAccount`).
pub fn active_codex_key(local: &[LimitProvider], providers: &[LimitProvider]) -> Option<String> {
    let live = local.iter().find(|p| {
        p.provider.trim().eq_ignore_ascii_case("codex")
            && p.status == LimitStatus::Ok
            && !p.source_detail.trim().eq_ignore_ascii_case("managed")
    })?;
    let key = live.account_key.trim().to_string();
    (!key.is_empty() && providers.iter().any(|p| provider_id(p) == "codex" && p.account_key == key)).then_some(key)
}

/// `pickUsageProviderId(stats, metric, period, availableIconIds)`
fn pick_usage_provider(period: &Period, metric: &str, has_mark: &dyn Fn(&str) -> bool) -> Option<String> {
    let top = |value: &dyn Fn(&tm_core::usage::Totals) -> f64| {
        let mut top: Option<(&String, f64)> = None;
        for (client, totals) in &period.clients {
            let v = value(totals);
            if v.is_finite() && v > 0.0 && top.is_none_or(|(_, t)| v > t) {
                top = Some((client, v));
            }
        }
        top.map(|(c, _)| c.clone())
    };
    let cost = if metric == "cost" { top(&|t| t.cost_usd) } else { None };
    let client = cost.or_else(|| top(&|t| t.tokens as f64))?;
    has_mark(&client).then_some(client)
}

/// `inactivePluginSource(source, stats)`: plugin limit modules are not part
/// of the rewrite, so a plugin source is always inactive.
fn inactive_plugin_source(source: &Value) -> bool {
    str_of(source, "provider").starts_with("plugin:")
}

struct TextResolution {
    available: bool,
    text: String,
    provider: String,
    omit: bool,
}

/// `resolveTextItem(item, stats, options, recentProvider)`
fn resolve_text(item: &Value, stats: &LayoutStats, options: &ResolveOptions, recent: Option<&str>) -> TextResolution {
    let metric = str_of(item, "metric");
    if metric == "liveTokenRate" {
        let scope = normalize_set(item.get("rateScope"), &LIVE_RATE_SCOPES, "all");
        let sample = if scope == "device" { options.live_rates.device } else { options.live_rates.all };
        let mode = normalize_set(item.get("rateMode"), &LIVE_RATE_MODES, "speed");
        let rate = sample.and_then(|s| if mode == "burn" { s.burn } else { s.speed }).filter(|r| r.is_finite());
        let text = format!(
            "{} {}",
            rate.map(format_live_rate).unwrap_or_else(|| "—".into()),
            if mode == "burn" { "TPM" } else { "tok/s" }
        );
        return TextResolution {
            available: sample.is_some_and(|s| !s.idle),
            text,
            provider: "app".into(),
            omit: false,
        };
    }
    if metric == "custom" {
        let text = clean(item.get("text"), 40);
        let available = !text.is_empty();
        return TextResolution {
            available,
            text: if available { text } else { "--".into() },
            provider: String::new(),
            omit: false,
        };
    }
    if metric == "tokens" || metric == "cost" {
        let period = stats.period(str_of(item, "period"));
        let recent_scope = normalize_set(item.get("usageScope"), &USAGE_SCOPES, "all") == "recent";
        let (provider, value) = if !recent_scope {
            (String::new(), if metric == "tokens" { period.total_tokens() as f64 } else { period.totals.cost_usd })
        } else {
            let Some(p) = recent else {
                return TextResolution { available: false, text: "--".into(), provider: String::new(), omit: false };
            };
            let totals = period.clients.get(p);
            let v = if metric == "tokens" {
                totals.map(|t| t.tokens as f64).unwrap_or(0.0)
            } else {
                totals.map(|t| t.cost_usd).unwrap_or(0.0)
            };
            (p.to_string(), v)
        };
        let text = if metric == "tokens" {
            format_compact_number(value)
        } else {
            let decimals = item.get("costDecimals").cloned().unwrap_or(json!(2));
            format_cost(value, str_of(item, "costFormat"), &decimals)
        };
        return TextResolution { available: true, text, provider, omit: false };
    }
    let source = item.get("source").cloned().unwrap_or(Value::Null);
    if inactive_plugin_source(&normalize_source(Some(&source), "primary")) {
        return TextResolution { available: false, text: "--".into(), provider: String::new(), omit: true };
    }
    let Some(selection) = select_source(stats, &source, options) else {
        return TextResolution { available: false, text: "--".into(), provider: String::new(), omit: false };
    };
    let reset = format_reset_countdown(selection.resets_at.as_deref(), options.now_ms);
    let headline = format_headline(Some(&selection));
    let text = match metric {
        "percent" => headline,
        "percentReset" => [headline, reset].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · "),
        "reset" => {
            if reset.is_empty() {
                "--".into()
            } else {
                reset
            }
        }
        _ => {
            let record = &stats.providers[selection.provider_index];
            let siblings: Vec<&LimitProvider> = stats.providers.iter().filter(|p| usable(p)).collect();
            let label = account_label(record, &siblings);
            if label.is_empty() { selection.provider.clone() } else { label }
        }
    };
    let available = !text.is_empty() && text != "--";
    TextResolution {
        available,
        text: if text.is_empty() { "--".into() } else { text },
        provider: selection.provider,
        omit: false,
    }
}

/// `resolveTrayLayout(layout, stats, options)`, then the renderer's filter
/// (`!item.omit && (item.type !== 'plugin' || item.available)`). Plugin
/// views are never active in the rewrite, so plugin items drop out.
pub fn resolve_layout(layout: Option<&Value>, stats: &LayoutStats, options: &ResolveOptions) -> Vec<Resolved> {
    let normalized = normalize_layout(layout);
    let items: Vec<Value> = normalized["items"].as_array().cloned().unwrap_or_default();
    let uses_recent = items.iter().any(|item| match str_of(item, "type") {
        "icon" => str_of(item, "autoMode") == "recent",
        "text" => str_of(item, "usageScope") == "recent",
        "stack" => {
            str_of(item, "metric") == "mixed"
                && item["rows"].as_array().into_iter().flatten().any(|r| str_of(r, "usageScope") == "recent")
        }
        _ => false,
    });
    let recent = if uses_recent { options.recent_provider.clone() } else { None };
    let recent_icon = recent.clone().filter(|p| (options.has_mark)(p));
    let mut out = Vec::new();
    for item in &items {
        match str_of(item, "type") {
            "icon" => {
                if str_of(item, "icon") == "app" {
                    out.push(Resolved::Icon { provider: "app".into() });
                    continue;
                }
                let source = &item["source"];
                let fixed = str_of(source, "provider");
                if fixed != "auto" && !fixed.is_empty() {
                    if !inactive_plugin_source(source) {
                        out.push(Resolved::Icon { provider: fixed.into() });
                    }
                    continue;
                }
                let auto = str_of(item, "autoMode");
                let provider = match auto {
                    "recent" => recent_icon.clone(),
                    "tokens" | "cost" => {
                        pick_usage_provider(stats.period(str_of(item, "period")), auto, options.has_mark)
                    }
                    _ => select_source(stats, source, options).map(|s| s.provider),
                };
                out.push(Resolved::Icon { provider: provider.unwrap_or_else(|| "app".into()) });
            }
            "bars" => {
                let rows: Vec<BarRow> = item["rows"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|s| !inactive_plugin_source(s))
                    .map(|source| {
                        let selection = select_source(stats, source, options);
                        BarRow {
                            available: selection.is_some(),
                            percent: selection.as_ref().and_then(|s| s.percent),
                            provider: selection.map(|s| s.provider).unwrap_or_default(),
                        }
                    })
                    .collect();
                if !rows.is_empty() {
                    out.push(Resolved::Bars { icon: str_of(item, "icon").into(), rows });
                }
            }
            "stack" => {
                let metric = str_of(item, "metric");
                let rows: Vec<TextRow> = if metric == "custom" {
                    item["lines"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|l| {
                            let text = l.as_str().unwrap_or("").to_string();
                            TextRow {
                                available: !text.is_empty(),
                                text: if text.is_empty() { "--".into() } else { text },
                                provider: String::new(),
                            }
                        })
                        .collect()
                } else if metric == "mixed" {
                    item["rows"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|source| {
                            let mut row = source.clone();
                            if let Some(map) = row.as_object_mut() {
                                map.insert("source".into(), source.clone());
                            }
                            let r = resolve_text(&row, stats, options, recent.as_deref());
                            (!r.omit).then_some(TextRow { available: r.available, text: r.text, provider: r.provider })
                        })
                        .collect()
                } else {
                    item["rows"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter(|s| !inactive_plugin_source(s))
                        .map(|source| {
                            let selection = select_source(stats, source, options);
                            let text = match &selection {
                                None => "--".to_string(),
                                Some(s) if metric == "reset" => {
                                    let r = format_reset_countdown(s.resets_at.as_deref(), options.now_ms);
                                    if r.is_empty() { "--".into() } else { r }
                                }
                                Some(s) => format_headline(Some(s)),
                            };
                            TextRow {
                                available: selection.is_some() && text != "--",
                                text,
                                provider: selection.map(|s| s.provider).unwrap_or_default(),
                            }
                        })
                        .collect()
                };
                let omit = metric != "custom" && rows.is_empty();
                if !omit {
                    out.push(Resolved::Stack {
                        icon: str_of(item, "icon").into(),
                        font_style: str_of(item, "fontStyle").into(),
                        alignment: str_of(item, "alignment").into(),
                        rows,
                    });
                }
            }
            "spacer" => out
                .push(Resolved::Spacer { variant: str_of(item, "variant").into(), size: str_of(item, "size").into() }),
            // `pluginViews` is empty: the view is never active.
            "plugin" => {}
            _ => {
                let r = resolve_text(item, stats, options, recent.as_deref());
                if !r.omit {
                    out.push(Resolved::Text {
                        font_style: str_of(item, "fontStyle").into(),
                        text: r.text,
                        available: r.available,
                        metric: str_of(item, "metric").into(),
                    });
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn normalizes_like_upstream() {
        assert_eq!(normalize_layout(None), default_layout());
        let layout = normalize_layout(Some(&json!({
            "items": [
                { "type": "text", "metric": "cost", "id": "a" },
                { "type": "text", "metric": "custom", "text": "  Hi  ", "id": "a" },
                { "type": "bars", "rows": [{ "provider": "KiloCode", "window": "exact|weekly|" }, {}, {}] },
                { "type": "stack", "metric": "mixed", "rows": [{ "metric": "liveTokenRate", "rateMode": "burn" }] },
                { "type": "nope" },
                { "type": "plugin", "ref": "Bad Ref" },
            ]
        })));
        let items = layout["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        // Pre-v3 layouts keep the full, auto-decimal cost.
        assert_eq!(items[0]["costFormat"], "full");
        assert_eq!(items[0]["costDecimals"], "auto");
        assert_eq!(items[1]["id"], "a-2");
        assert_eq!(items[1]["text"], "Hi");
        assert_eq!(items[2]["style"], "doubleBar");
        assert_eq!(items[2]["rows"][0]["provider"], "kilo");
        assert_eq!(items[2]["rows"][0]["window"], "exact|weekly|");
        assert_eq!(items[2]["rows"][1]["window"], "secondary");
        assert_eq!(items[3]["rows"][0], json!({ "metric": "liveTokenRate", "rateMode": "burn", "rateScope": "all" }));
        assert_eq!(items[3]["rows"][1]["metric"], "reset");
        assert_eq!(live_token_rate_items(Some(&layout)).len(), 1);
        assert!(needs_clock(Some(&layout)));
    }

    #[::core::prelude::v1::test]
    fn reset_countdown_and_costs() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap().timestamp_millis();
        assert_eq!(format_reset_countdown(Some("2026-01-01T00:30:20Z"), now), "31m");
        assert_eq!(format_reset_countdown(Some("2026-01-01T03:07:00Z"), now), "3h 07m");
        assert_eq!(format_reset_countdown(Some("2026-01-03T02:00:00Z"), now), "2d 2h");
        tm_core::currency::set_active("USD", 1.0);
        tm_core::compact::set_active(tm_core::compact::Units::Western, "en");
        assert_eq!(format_cost(1502.72, "full", &json!("auto")), "$1,502.72");
        assert_eq!(format_cost(1502.72, "compact", &json!("auto")), "$1.5K");
        assert_eq!(format_cost(1502.72, "compact", &json!(2)), "$1.50K");
        assert_eq!(format_cost(12.3, "compact", &json!(2)), "$12.30");
        assert_eq!(format_live_rate(0.05), "<0.1");
        assert_eq!(format_live_rate(0.46), "0.5");
        assert_eq!(format_live_rate(42.4), "42");
    }

    #[::core::prelude::v1::test]
    fn resolves_sources_and_live_rate() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let period = Period::default();
        let stats = LayoutStats { today: &period, month: &period, all_time: &period, providers: &summary.providers };
        let has_mark = |_: &str| true;
        let options = ResolveOptions {
            now_ms: 1_700_000_000_000,
            active_account_keys: BTreeMap::new(),
            has_mark: &has_mark,
            live_rates: LiveRates {
                all: Some(RateSample { speed: Some(42.0), burn: None, idle: false }),
                device: None,
            },
            recent_provider: None,
        };
        let items = resolve_layout(Some(&live_token_rate_layout()), &stats, &options);
        assert_eq!(items[0], Resolved::Icon { provider: "app".into() });
        assert_eq!(
            items[1],
            Resolved::Text {
                font_style: "normal".into(),
                text: "42 tok/s".into(),
                available: true,
                metric: "liveTokenRate".into()
            }
        );
        let bars = resolve_layout(
            Some(&json!({ "version": 3, "items": [create_item("doubleBar", "b"), create_item("percent", "p")] })),
            &stats,
            &options,
        );
        let Resolved::Bars { rows, .. } = &bars[0] else { panic!("bars") };
        assert!(rows[0].available && rows[0].percent.is_some());
        assert!(!rows[0].provider.is_empty());
        let Resolved::Text { text, available, .. } = &bars[1] else { panic!("text") };
        assert!(*available && text.ends_with('%'), "{text}");
    }
}

#[cfg(test)]
mod editing_tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn edits_follow_upstream() {
        let base = json!({ "version": 3, "items": [create_item("appIcon", "a"), create_item("percent", "b")] });
        let appended = append_item(&base, "separatorDot");
        let items = appended["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        assert_eq!(items[2]["variant"], "dot");
        let moved = move_item(&appended, "a", 2);
        assert_eq!(moved["items"][2]["id"], "a");
        assert!(move_item_by_key(&moved, "a", false).is_none());
        let left = move_item_by_key(&moved, "a", true).unwrap();
        assert_eq!(left["items"][1]["id"], "a");
        let replaced = replace_item(&left, "b", &json!({ "fontStyle": "condensed", "metric": "reset" }));
        let b = replaced["items"].as_array().unwrap().iter().find(|i| i["id"] == "b").unwrap().clone();
        assert_eq!((b["fontStyle"].as_str(), b["metric"].as_str()), (Some("condensed"), Some("reset")));
        let dup = duplicate_item(&replaced, "b");
        let copies: Vec<&Value> = dup["items"].as_array().unwrap().iter().filter(|i| i["metric"] == "reset").collect();
        assert_eq!(copies.len(), 2);
        assert_ne!(copies[0]["id"], copies[1]["id"]);
        assert_eq!(remove_item(&dup, "b")["items"].as_array().unwrap().len(), 3);
        let mut full = base.clone();
        for _ in 0..20 {
            full = append_item(&full, "spacer");
        }
        assert_eq!(full["items"].as_array().unwrap().len(), MAX_ITEMS);
    }

    #[::core::prelude::v1::test]
    fn options_and_recent() {
        let summary = tm_core::limits::demo::demo_limits_summary(1_700_000_000_000);
        let period = Period::default();
        let stats = LayoutStats { today: &period, month: &period, all_time: &period, providers: &summary.providers };
        let ids = provider_options(&stats);
        assert!(!ids.is_empty());
        let accounts = account_options(&stats, &ids[0]);
        assert!(!accounts.is_empty() && !accounts[0].label.is_empty());
        let has_mark = |_: &str| true;
        let options = ResolveOptions {
            now_ms: 1_700_000_000_000,
            active_account_keys: BTreeMap::new(),
            has_mark: &has_mark,
            live_rates: LiveRates::default(),
            recent_provider: None,
        };
        let windows = source_window_options(&stats, &json!({ "provider": ids[0] }), &options);
        assert!(!windows.is_empty());
        let auto = source_window_options(&stats, &json!({ "provider": "auto" }), &options);
        assert_eq!(auto[0].value, "primary");
        // Native sessions count by their message time.
        assert_eq!(pick_recent_usage_provider(&[&period], &[("codex".into(), 5)]), Some("codex".into()));
    }
}
