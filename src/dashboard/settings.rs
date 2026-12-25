//! Dashboard preferences: upstream `settings/defaults.mts` (`dashboard*`
//! keys) and `settings/dashboard.mts` (`readDashboardPreferences`,
//! `normalizeDashboardPatch`, `normalizeHeatmapMetric`,
//! `normalizeDashboardBackdrop`). Same JSON keys and value formats.

use serde_json::{Map, Value, json};

use crate::edge_dock::settings::parse_boolean;
use crate::settings::window::SavedBounds;

/// `PERIOD_TAB_OPTIONS` (`fixedPeriodRanges.js`), also the Dashboard's
/// `PERIODS` order.
pub const PERIODS: [&str; 7] = ["today", "yesterday", "week", "last7", "last30", "month", "allTime"];

#[derive(Debug, Clone, PartialEq)]
pub struct DashboardSettings {
    /// `dashboardHeatmapMetric`: `cost` | `tokens` | `None` (follow the
    /// app's metric).
    pub heatmap_metric: Option<String>,
    /// `dashboardStageView`: `flow` | `3d` | `2d`.
    pub stage_view: String,
    /// `dashboardBackdrop`: `inherit` | `solid` | a platform material.
    pub backdrop: String,
    /// `dashboardWindowBehavior`: `floating` | `normal` | `desktop`.
    pub window_behavior: String,
    /// `dashboardWindowBounds`: the main window's size while it shows the
    /// Dashboard (the in-window Dashboard keeps upstream's key).
    pub window_bounds: Option<SavedBounds>,
    /// `dashboardFlowMode`: `sync` | `stagger`.
    pub flow_mode: String,
    /// `dashboardShowFlowTooltips`
    pub show_flow_tooltips: bool,
    /// `dashboardRibbonMode`: `tools` | `tokens`.
    pub ribbon_mode: String,
    /// `dashboardFollowPeriodTabs`
    pub follow_period_tabs: bool,
    /// `dashboardVisiblePeriods` (empty = all).
    pub visible_periods: Vec<String>,
    /// `dashboardShowVelocity`
    pub show_velocity: bool,
    /// `dashboardShowQuotas`
    pub show_quotas: bool,
    /// `dashboardHighlightLowLimits`
    pub highlight_low_limits: bool,
    /// `dashboardQuotaProviderOrder`: comma-separated provider ids.
    pub quota_provider_order: String,
    /// `rsDashboardIpCheckIntervalMs` (rewrite only): how often the IP check
    /// tab checks while it shows; 0 = off.
    pub ip_check_interval_ms: u64,
}

impl Default for DashboardSettings {
    fn default() -> Self {
        Self {
            heatmap_metric: None,
            stage_view: "flow".into(),
            backdrop: "inherit".into(),
            window_behavior: "normal".into(),
            window_bounds: None,
            flow_mode: "sync".into(),
            show_flow_tooltips: true,
            ribbon_mode: "tools".into(),
            follow_period_tabs: false,
            visible_periods: Vec::new(),
            show_velocity: true,
            show_quotas: true,
            highlight_low_limits: true,
            quota_provider_order: String::new(),
            ip_check_interval_ms: crate::ip_check::DEFAULT_INTERVAL_MS,
        }
    }
}

/// `normalizeHeatmapMetric(value, fallback)`
pub fn normalize_heatmap_metric(value: &str, fallback: &str) -> &'static str {
    match value.trim() {
        "tokens" => "tokens",
        "cost" => "cost",
        _ if fallback == "tokens" => "tokens",
        _ => "cost",
    }
}

/// `normalizeDashboardBackdrop(value, platform)`
pub fn normalize_backdrop(value: Option<&Value>) -> String {
    let Some(Value::String(value)) = value else { return "inherit".into() };
    if value == "solid" {
        return value.clone();
    }
    let mac = ["vibrancy", "liquid-glass", "liquid-glass-clear"];
    let win = ["acrylic", "mica", "mica-alt", "accent"];
    if (cfg!(target_os = "macos") && mac.contains(&value.as_str()))
        || (cfg!(target_os = "windows") && win.contains(&value.as_str()))
    {
        return value.clone();
    }
    "inherit".into()
}

/// `normalizeDashboardPatch(...).dashboardVisiblePeriods`: known periods in
/// `PERIOD_TAB_OPTIONS` order.
pub fn normalize_visible_periods(value: &Value) -> Vec<String> {
    let Some(list) = value.as_array() else { return Vec::new() };
    PERIODS.iter().filter(|p| list.iter().any(|v| v.as_str() == Some(p))).map(|p| p.to_string()).collect()
}

/// `desktopProviderPreference(order, parseLimitProviders)`: lower-cased,
/// unique, comma-joined ids.
pub fn normalize_provider_order(value: &str) -> String {
    let mut out: Vec<String> = Vec::new();
    for id in value.split(',').map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty()) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out.join(",")
}

/// `saveDashboardQuotaOrder(order)` after a drop: moves `dragged` to
/// `target` within the `shown` rows, then writes that subset order back into
/// the saved order (`mergeSubsetOrder(full, order)`, where `full` is the saved
/// ids followed by any shown id not yet saved). `None` when nothing moves.
pub fn reorder_quota_order(saved: &str, shown: &[String], dragged: &str, target: usize) -> Option<String> {
    let from = shown.iter().position(|id| id == dragged)?;
    let target = target.min(shown.len().saturating_sub(1));
    if from == target {
        return None;
    }
    let mut order = shown.to_vec();
    let id = order.remove(from);
    order.insert(target, id);
    let mut full: Vec<String> = saved.split(',').filter(|s| !s.is_empty()).map(str::to_string).collect();
    for id in &order {
        if !full.contains(id) {
            full.push(id.clone());
        }
    }
    let mut pending = order.iter();
    let merged: Vec<String> = full
        .iter()
        .map(|id| if order.contains(id) { pending.next().cloned().unwrap_or_default() } else { id.clone() })
        .collect();
    Some(merged.join(","))
}

impl DashboardSettings {
    /// `readDashboardPreferences(saved, defaults, platform)` plus the bounds.
    pub fn from_json(saved: &Map<String, Value>) -> Self {
        let d = Self::default();
        let str_of = |key: &str| saved.get(key).and_then(Value::as_str);
        let heatmap_metric = match saved.get("dashboardHeatmapMetric") {
            None | Some(Value::Null) => None,
            Some(v) => Some(normalize_heatmap_metric(v.as_str().unwrap_or(""), "cost").to_string()),
        };
        let stage_view = match str_of("dashboardStageView") {
            Some(v @ ("2d" | "3d")) => v.to_string(),
            _ => "flow".into(),
        };
        // Only a saved file can predate the backdrop selector.
        let backdrop = match saved.get("dashboardBackdrop") {
            None | Some(Value::Null) => {
                if saved.get("dashboardFlat") == Some(&Value::Bool(true)) {
                    "solid".into()
                } else {
                    "inherit".into()
                }
            }
            v => normalize_backdrop(v),
        };
        let window_behavior = crate::settings::window::normalize_window_behavior(
            str_of("dashboardWindowBehavior").unwrap_or("normal"),
            "normal",
        )
        .to_string();
        let window_bounds = saved.get("dashboardWindowBounds").and_then(Value::as_object).and_then(|b| {
            let f = |k: &str| b.get(k).and_then(Value::as_f64).filter(|v| v.is_finite());
            Some(SavedBounds { x: f("x"), y: f("y"), width: f("width")?, height: f("height")? })
        });
        Self {
            heatmap_metric,
            stage_view,
            backdrop,
            window_behavior,
            window_bounds,
            flow_mode: if str_of("dashboardFlowMode") == Some("stagger") { "stagger" } else { "sync" }.into(),
            show_flow_tooltips: parse_boolean(saved.get("dashboardShowFlowTooltips"), d.show_flow_tooltips),
            ribbon_mode: if str_of("dashboardRibbonMode") == Some("tokens") { "tokens" } else { "tools" }.into(),
            follow_period_tabs: parse_boolean(saved.get("dashboardFollowPeriodTabs"), d.follow_period_tabs),
            visible_periods: saved.get("dashboardVisiblePeriods").map(normalize_visible_periods).unwrap_or_default(),
            show_velocity: parse_boolean(saved.get("dashboardShowVelocity"), d.show_velocity),
            show_quotas: parse_boolean(saved.get("dashboardShowQuotas"), d.show_quotas),
            highlight_low_limits: parse_boolean(saved.get("dashboardHighlightLowLimits"), d.highlight_low_limits),
            quota_provider_order: normalize_provider_order(str_of("dashboardQuotaProviderOrder").unwrap_or("")),
            ip_check_interval_ms: crate::ip_check::normalize_interval(
                saved.get("rsDashboardIpCheckIntervalMs").and_then(Value::as_u64),
            ),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("dashboardHeatmapMetric".into(), json!(self.heatmap_metric));
        out.insert("dashboardStageView".into(), json!(self.stage_view));
        out.insert("dashboardBackdrop".into(), json!(self.backdrop));
        out.insert("dashboardWindowBehavior".into(), json!(self.window_behavior));
        out.insert(
            "dashboardWindowBounds".into(),
            match &self.window_bounds {
                Some(b) => {
                    let mut m = Map::new();
                    if let Some(x) = b.x {
                        m.insert("x".into(), json!(x));
                    }
                    if let Some(y) = b.y {
                        m.insert("y".into(), json!(y));
                    }
                    m.insert("width".into(), json!(b.width));
                    m.insert("height".into(), json!(b.height));
                    Value::Object(m)
                }
                None => Value::Null,
            },
        );
        out.insert("dashboardFlowMode".into(), json!(self.flow_mode));
        out.insert("dashboardShowFlowTooltips".into(), json!(self.show_flow_tooltips));
        out.insert("dashboardRibbonMode".into(), json!(self.ribbon_mode));
        out.insert("dashboardFollowPeriodTabs".into(), json!(self.follow_period_tabs));
        out.insert("dashboardVisiblePeriods".into(), json!(self.visible_periods));
        out.insert("dashboardShowVelocity".into(), json!(self.show_velocity));
        out.insert("dashboardShowQuotas".into(), json!(self.show_quotas));
        out.insert("dashboardHighlightLowLimits".into(), json!(self.highlight_low_limits));
        out.insert("dashboardQuotaProviderOrder".into(), json!(self.quota_provider_order));
        out.insert("rsDashboardIpCheckIntervalMs".into(), json!(self.ip_check_interval_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_and_round_trip() {
        let d = DashboardSettings::from_json(&Map::new());
        assert_eq!(d, DashboardSettings::default());
        let mut saved = Map::new();
        saved.insert("dashboardStageView".into(), json!("3d"));
        saved.insert("dashboardFlowMode".into(), json!("stagger"));
        saved.insert("dashboardRibbonMode".into(), json!("tokens"));
        saved.insert("dashboardVisiblePeriods".into(), json!(["month", "today", "bogus"]));
        saved.insert("dashboardShowVelocity".into(), json!("off"));
        saved.insert("dashboardHeatmapMetric".into(), json!("tokens"));
        saved.insert("dashboardQuotaProviderOrder".into(), json!("Codex, claude,codex"));
        saved.insert("dashboardWindowBounds".into(), json!({ "width": 900, "height": 600 }));
        let s = DashboardSettings::from_json(&saved);
        assert_eq!(s.stage_view, "3d");
        assert_eq!(s.flow_mode, "stagger");
        assert_eq!(s.ribbon_mode, "tokens");
        assert_eq!(s.visible_periods, vec!["today", "month"]);
        assert!(!s.show_velocity);
        assert_eq!(s.heatmap_metric.as_deref(), Some("tokens"));
        assert_eq!(s.quota_provider_order, "codex,claude");
        assert_eq!(s.window_bounds.map(|b| b.width), Some(900.));
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(DashboardSettings::from_json(&out), s);
    }

    #[::core::prelude::v1::test]
    fn ip_check_interval() {
        let read = |value: Value| {
            let saved = Map::from_iter([("rsDashboardIpCheckIntervalMs".to_string(), value)]);
            let settings = DashboardSettings::from_json(&saved);
            let mut out = Map::new();
            settings.write_json(&mut out);
            assert_eq!(DashboardSettings::from_json(&out), settings);
            settings.ip_check_interval_ms
        };
        assert_eq!([json!(10_000), json!(0), json!(600_000)].map(read), [10_000, 0, 600_000]);
        assert_eq!([json!(1), json!("60000"), json!(null), json!(-5)].map(read), [30_000; 4]);
    }

    #[::core::prelude::v1::test]
    fn legacy_flat_backdrop() {
        let mut saved = Map::new();
        saved.insert("dashboardFlat".into(), json!(true));
        assert_eq!(DashboardSettings::from_json(&saved).backdrop, "solid");
        saved.insert("dashboardBackdrop".into(), json!("bogus"));
        assert_eq!(DashboardSettings::from_json(&saved).backdrop, "inherit");
        assert_eq!(normalize_heatmap_metric("x", "tokens"), "tokens");
    }

    #[::core::prelude::v1::test]
    fn quota_order_drop_merges_subset() {
        let shown: Vec<String> = ["claude", "codex", "cursor"].map(String::from).to_vec();
        // Fresh order: the shown rows become the saved order.
        assert_eq!(reorder_quota_order("", &shown, "cursor", 0).as_deref(), Some("cursor,claude,codex"));
        // Hidden saved ids keep their slots.
        assert_eq!(
            reorder_quota_order("zai,claude,kimi,codex,cursor", &shown, "claude", 2).as_deref(),
            Some("zai,codex,kimi,cursor,claude")
        );
        assert_eq!(reorder_quota_order("", &shown, "codex", 1), None);
        assert_eq!(reorder_quota_order("", &shown, "nope", 0), None);
    }
}
