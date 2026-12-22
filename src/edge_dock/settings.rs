//! Edge dock settings: upstream `settings/defaults.mts` keys and
//! `normalizeEdgeDockPreferences` (`settings/desktopSurfaces.mts`), same JSON
//! keys and value formats.

use serde_json::{Map, Value, json};

use super::geometry::{self as g, Placement, Side};

/// `parseBoolean(value, fallback)` (`shared/limits/providerHelpers.js`).
pub fn parse_boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        None | Some(Value::Null) => fallback,
        Some(Value::String(s)) if s.is_empty() => fallback,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !["0", "false", "no", "off"].contains(&s.trim().to_lowercase().as_str()),
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(_) => true,
    }
}

/// `normalizeHistoryOpenMode`
pub fn normalize_history_open_mode(value: Option<&str>) -> &'static str {
    match value {
        Some("click") => "click",
        Some("off") => "off",
        _ => "hover",
    }
}

/// `normalizeEdgeDockBackdropMode` (`macBackdropMode.js`).
pub fn normalize_mac_backdrop(value: Option<&str>) -> &'static str {
    match value {
        Some("vibrancy") => "vibrancy",
        Some("liquid-glass") => "liquid-glass",
        Some("liquid-glass-clear") => "liquid-glass-clear",
        Some("transparent") => "transparent",
        _ => "inherit",
    }
}

/// `normalizeWindowsDockBackdropMode` (`windowsBackdropMode.js`).
pub fn normalize_windows_backdrop(value: Option<&str>) -> &'static str {
    match value {
        Some("transparent") => "transparent",
        Some("host-backdrop") => "host-backdrop",
        _ => "inherit",
    }
}

/// `items.js` limits.
const MAX_ITEMS: usize = 24;
const MAX_HIDDEN_ACCOUNTS: usize = 32;
/// `DEFAULT_LIMIT_COUNT`: automatic items show the first three providers.
pub const DEFAULT_LIMIT_COUNT: usize = 3;
/// `STAT_METRICS`
pub const STAT_METRICS: [&str; 10] =
    ["today", "yesterday", "week", "last7", "last30", "month", "allTime", "liveRate", "sessions", "cacheHit"];

fn normalize_item(raw: &Value) -> Option<Value> {
    let obj = raw.as_object()?;
    match obj.get("type").and_then(Value::as_str)? {
        "plugin" => {
            let r = obj.get("ref").and_then(Value::as_str)?.trim().to_lowercase();
            let (plugin, view) = r.split_once('/')?;
            (!plugin.is_empty() && !view.is_empty()).then(|| json!({ "type": "plugin", "ref": r }))
        }
        "limit" => {
            let provider = obj.get("provider").and_then(Value::as_str)?.trim().to_lowercase();
            if provider.is_empty() {
                return None;
            }
            let mut hidden: Vec<String> = Vec::new();
            for key in obj.get("hiddenAccounts").and_then(Value::as_array).into_iter().flatten() {
                let key = key.as_str().unwrap_or("").trim().to_string();
                if !key.is_empty() && key.chars().count() <= 200 && !hidden.contains(&key) {
                    hidden.push(key);
                }
            }
            hidden.truncate(MAX_HIDDEN_ACCOUNTS);
            let window_key =
                obj.get("windowKey").and_then(Value::as_str).filter(|k| k.len() <= 400).unwrap_or("").trim();
            let mode = obj.get("accountMode").and_then(Value::as_str);
            let account_mode = if provider == "thirdparty" && mode == Some("specific") {
                "specific"
            } else if provider == "codex" && mode != Some("lowest") {
                "active"
            } else {
                "lowest"
            };
            let mut item = json!({
                "type": "limit",
                "provider": provider,
                "hiddenAccounts": hidden,
                "showUsage": obj.get("showUsage") != Some(&Value::Bool(false)),
                "showSessions": obj.get("showSessions") != Some(&Value::Bool(false)),
                "windowKey": window_key,
                "accountMode": account_mode,
            });
            if provider == "thirdparty" {
                let key: String =
                    obj.get("accountKey").and_then(Value::as_str).unwrap_or("").trim().chars().take(200).collect();
                item["accountKey"] = json!(key);
            }
            Some(item)
        }
        "stat" => {
            let raw_metric = obj.get("metric").and_then(Value::as_str).unwrap_or("");
            let metric = match raw_metric {
                "todayTokens" | "todayCost" => "today",
                "monthTokens" | "monthCost" => "month",
                m => m,
            };
            if !STAT_METRICS.contains(&metric) {
                return None;
            }
            if metric == "sessions" {
                return Some(json!({
                    "type": "stat",
                    "metric": metric,
                    "runningOnly": obj.get("runningOnly") == Some(&Value::Bool(true)),
                    "groupBy": if obj.get("groupBy").and_then(Value::as_str) == Some("client") { "client" } else { "none" },
                    "cellDetail": if obj.get("cellDetail").and_then(Value::as_str) == Some("rate") { "rate" } else { "clients" },
                }));
            }
            Some(json!({ "type": "stat", "metric": metric }))
        }
        _ => None,
    }
}

/// `itemId`
pub fn item_id(item: &Value) -> String {
    let s = |k: &str| item.get(k).and_then(Value::as_str).unwrap_or("");
    match s("type") {
        "limit" => format!("limit:{}", s("provider")),
        "stat" => format!("stat:{}", s("metric")),
        "plugin" => format!("plugin:{}", s("ref")),
        _ => String::new(),
    }
}

/// `normalizeEdgeDockItems`: null stays automatic; a list is cleaned and
/// de-duplicated (an empty list is a valid explicit choice).
pub fn normalize_items(value: Option<&Value>) -> Option<Vec<Value>> {
    let list = value?.as_array()?;
    let mut seen = Vec::new();
    let mut items = Vec::new();
    for raw in list {
        let Some(item) = normalize_item(raw) else { continue };
        let id = item_id(&item);
        if seen.contains(&id) {
            continue;
        }
        seen.push(id);
        items.push(item);
        if items.len() >= MAX_ITEMS {
            break;
        }
    }
    Some(items)
}

/// Every `edgeDock*` key, normalized.
#[derive(Debug, Clone, PartialEq)]
pub struct EdgeDockSettings {
    pub enabled: bool,
    pub all_displays: bool,
    pub refresh_enabled: bool,
    pub running_indicator_enabled: bool,
    pub mode: String,
    pub haptic: bool,
    pub trigger_range: String,
    pub warn_colors: bool,
    pub history_open_mode: String,
    pub mac_backdrop: String,
    pub windows_backdrop: String,
    pub size: String,
    pub bubble_size: String,
    pub bubble_custom_scale: f64,
    pub custom_scale: f64,
    pub side: Side,
    pub all_displays_side: Option<Side>,
    pub display_placements: Vec<(String, Placement)>,
    pub floating_x: Option<f64>,
    /// `edgeDockOffset`: `None` is the saved `null` (resolves to 0.3).
    pub offset: Option<f64>,
    pub display_id: Option<String>,
    pub items: Option<Vec<Value>>,
}

impl Default for EdgeDockSettings {
    fn default() -> Self {
        Self::from_json(&Map::new())
    }
}

impl EdgeDockSettings {
    /// Load-time `normalizeEdgeDockPreferences(current)` over the defaults.
    pub fn from_json(saved: &Map<String, Value>) -> Self {
        let get = |k: &str| saved.get(k).filter(|v| !v.is_null());
        let s = |k: &str| saved.get(k).and_then(Value::as_str);
        EdgeDockSettings {
            enabled: parse_boolean(get("edgeDockEnabled"), false),
            all_displays: parse_boolean(get("edgeDockAllDisplays"), false),
            refresh_enabled: parse_boolean(get("edgeDockRefreshEnabled"), false),
            running_indicator_enabled: parse_boolean(get("edgeDockRunningIndicatorEnabled"), true),
            mode: g::normalize_mode(s("edgeDockMode")).into(),
            haptic: parse_boolean(get("edgeDockHaptic"), true),
            trigger_range: g::normalize_trigger_range(s("edgeDockTriggerRange")).into(),
            warn_colors: parse_boolean(get("edgeDockWarnColors"), false),
            history_open_mode: normalize_history_open_mode(s("edgeDockHistoryOpenMode")).into(),
            mac_backdrop: normalize_mac_backdrop(s("edgeDockMacBackdrop")).into(),
            windows_backdrop: normalize_windows_backdrop(s("edgeDockWindowsBackdrop")).into(),
            size: g::normalize_size(s("edgeDockSize")).into(),
            bubble_size: g::normalize_bubble_size(s("edgeDockBubbleSize")).into(),
            bubble_custom_scale: g::normalize_custom_scale(get("edgeDockBubbleCustomScale")),
            custom_scale: g::normalize_custom_scale(get("edgeDockCustomScale")),
            side: Side::normalize(s("edgeDockSide")),
            all_displays_side: get("edgeDockAllDisplaysSide").map(|v| Side::normalize(v.as_str())),
            display_placements: g::normalize_display_placements(get("edgeDockDisplayPlacements")),
            floating_x: g::normalize_floating_x(get("edgeDockFloatingX")),
            offset: get("edgeDockOffset").map(|v| g::normalize_offset(Some(v))),
            display_id: g::normalize_display_id(get("edgeDockDisplayId")),
            items: normalize_items(get("edgeDockItems")),
        }
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        let placements: Map<String, Value> = self
            .display_placements
            .iter()
            .map(|(id, p)| (id.clone(), json!({ "side": p.side.id(), "offset": p.offset, "floatingX": p.floating_x })))
            .collect();
        let entries = [
            ("edgeDockEnabled", json!(self.enabled)),
            ("edgeDockAllDisplays", json!(self.all_displays)),
            ("edgeDockRefreshEnabled", json!(self.refresh_enabled)),
            ("edgeDockRunningIndicatorEnabled", json!(self.running_indicator_enabled)),
            ("edgeDockMode", json!(self.mode)),
            ("edgeDockHaptic", json!(self.haptic)),
            ("edgeDockTriggerRange", json!(self.trigger_range)),
            ("edgeDockWarnColors", json!(self.warn_colors)),
            ("edgeDockHistoryOpenMode", json!(self.history_open_mode)),
            ("edgeDockMacBackdrop", json!(self.mac_backdrop)),
            ("edgeDockWindowsBackdrop", json!(self.windows_backdrop)),
            ("edgeDockSize", json!(self.size)),
            ("edgeDockBubbleSize", json!(self.bubble_size)),
            ("edgeDockBubbleCustomScale", json!(self.bubble_custom_scale)),
            ("edgeDockCustomScale", json!(self.custom_scale)),
            ("edgeDockSide", json!(self.side.id())),
            ("edgeDockAllDisplaysSide", json!(self.all_displays_side.map(Side::id))),
            ("edgeDockDisplayPlacements", Value::Object(placements)),
            ("edgeDockFloatingX", json!(self.floating_x)),
            ("edgeDockOffset", json!(self.offset)),
            ("edgeDockDisplayId", json!(self.display_id)),
            ("edgeDockItems", json!(self.items)),
        ];
        for (k, v) in entries {
            out.insert(k.into(), v);
        }
    }

    /// `edgeDockSideForMode`
    pub fn side_for_mode(&self, all_displays: bool) -> Side {
        if all_displays { self.all_displays_side.unwrap_or(self.side) } else { self.side }
    }

    /// `sideChange` + the side branch of `normalizeEdgeDockPreferences`:
    /// choosing an edge re-docks a floating single display; in all-displays
    /// mode it only changes the fallback.
    pub fn choose_side(&mut self, side: Side) {
        if self.all_displays {
            self.all_displays_side = Some(side);
        } else {
            self.side = side;
            self.floating_x = None;
        }
    }

    /// `edgeDockScale`
    pub fn scale(&self) -> f64 {
        g::scale_for(&self.size, self.custom_scale)
    }

    /// `edgeDockBubbleScale`
    pub fn bubble_scale(&self, rail_scale: f64) -> f64 {
        g::bubble_scale_for(&self.bubble_size, self.bubble_custom_scale, rail_scale)
    }

    /// Persist a drop (`onPlacementChange` in `main.js`): per display in
    /// all-displays mode, else the single placement and its display.
    pub fn apply_placement(&mut self, placement: Placement, display_id: Option<String>, all_displays: bool) {
        if all_displays {
            if let Some(id) = display_id {
                self.display_placements.retain(|(k, _)| *k != id);
                self.display_placements.push((id, placement));
            }
        } else {
            self.side = placement.side;
            self.offset = Some(placement.offset);
            self.floating_x = placement.floating_x;
            self.display_id = display_id;
        }
    }
}

/// `canUseEdgeDock`: opt-in, macOS and Windows only.
pub fn can_use_edge_dock(settings: &EdgeDockSettings) -> bool {
    cfg!(any(target_os = "macos", target_os = "windows")) && settings.enabled
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn defaults_match_upstream() {
        let d = EdgeDockSettings::default();
        assert!(!d.enabled && !d.all_displays && !d.refresh_enabled && d.running_indicator_enabled);
        assert_eq!((d.mode.as_str(), d.trigger_range.as_str()), ("autoHide", "rail"));
        assert!(d.haptic && !d.warn_colors);
        assert_eq!(d.history_open_mode, "hover");
        assert_eq!((d.mac_backdrop.as_str(), d.windows_backdrop.as_str()), ("inherit", "inherit"));
        assert_eq!((d.size.as_str(), d.bubble_size.as_str()), ("medium", "inherit"));
        assert_eq!((d.custom_scale, d.bubble_custom_scale), (1.0, 1.0));
        assert_eq!(d.side, Side::Right);
        assert_eq!((d.all_displays_side, d.floating_x, d.offset), (None, None, None));
        assert!(d.display_id.is_none() && d.items.is_none() && d.display_placements.is_empty());
    }

    #[::core::prelude::v1::test]
    fn edge_dock_is_opt_in() {
        let mut s = EdgeDockSettings::default();
        assert!(!can_use_edge_dock(&s));
        s.enabled = true;
        assert_eq!(can_use_edge_dock(&s), cfg!(any(target_os = "macos", target_os = "windows")));
    }

    #[::core::prelude::v1::test]
    fn round_trips_through_json() {
        let mut map = Map::new();
        map.insert("edgeDockEnabled".into(), json!("on"));
        map.insert("edgeDockMode".into(), json!("always"));
        map.insert("edgeDockOffset".into(), json!("0.5"));
        map.insert("edgeDockDisplayId".into(), json!(69733378));
        map.insert("edgeDockItems".into(), json!([{ "type": "stat", "metric": "todayCost" }, { "type": "stat", "metric": "today" }, { "type": "limit", "provider": "Codex" }]));
        let s = EdgeDockSettings::from_json(&map);
        assert!(s.enabled);
        assert_eq!(s.offset, Some(0.5));
        assert_eq!(s.display_id.as_deref(), Some("69733378"));
        let items = s.items.clone().unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[1]["accountMode"], "active");
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(EdgeDockSettings::from_json(&out), s);
    }

    #[::core::prelude::v1::test]
    fn item_settings_normalize_to_null_for_automatic() {
        assert_eq!(normalize_items(None), None);
        assert_eq!(normalize_items(Some(&json!(null))), None);
        assert_eq!(normalize_items(Some(&json!("x"))), None);
        assert_eq!(normalize_items(Some(&json!([]))), Some(vec![]));
        let items = normalize_items(Some(&json!([{ "type": "stat", "metric": "bogus" }, { "type": "x" }]))).unwrap();
        assert!(items.is_empty());
    }

    #[::core::prelude::v1::test]
    fn choosing_side_redocks_single_display_only() {
        let mut s = EdgeDockSettings { floating_x: Some(0.4), ..Default::default() };
        s.choose_side(Side::Left);
        assert_eq!((s.side, s.floating_x), (Side::Left, None));
        let mut all = EdgeDockSettings { all_displays: true, floating_x: Some(0.4), ..Default::default() };
        all.choose_side(Side::Left);
        assert_eq!((all.side, all.all_displays_side, all.floating_x), (Side::Right, Some(Side::Left), Some(0.4)));
    }
}
