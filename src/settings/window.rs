//! Window, tray and startup preferences (upstream `settings/windowPreferences.mts`,
//! `trayModeSettings.mts`, `windowBehavior.mts`, `windowShortcut.js` and the
//! `startAtLogin` / `windowBounds` / `settingsInTitlebar` keys).
//!
//! Keys and value formats are upstream's. `windowBounds` is read from the
//! rewrite's own `rs-settings.json` only: it describes where *this* app's
//! window was, and the upstream widget's position must not move it.

use serde_json::{Map, Value, json};

/// `WINDOW_BEHAVIOR_VALUES` (renderer) — the pin button's cycle order.
pub const WINDOW_BEHAVIORS: [&str; 3] = ["floating", "normal", "desktop"];

/// `trayContentValues` (`windowPreferences.mts`), in the menu's order.
pub const TRAY_CONTENTS: [&str; 17] = [
    "tokens",
    "cost",
    "both",
    "tokensMonth",
    "costMonth",
    "bothMonth",
    "tokensAll",
    "costAll",
    "bothAll",
    "limitsAllSessions",
    "liveTokenRate",
    "barsSession",
    "barsWeekly",
    "barsAllSessions",
    "bars",
    "icon",
    "custom",
];

/// A saved window rectangle (`windowBounds`), in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SavedBounds {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: f64,
    pub height: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct WindowSettings {
    /// `windowBehavior`: `floating` | `normal` | `desktop`.
    pub window_behavior: String,
    /// `keepAboveTaskbar` (Windows, floating only): re-assert the widget
    /// above the taskbar while they overlap (`windowsTaskbarZOrder.js`).
    pub keep_above_taskbar: bool,
    /// `showTrayIcon` (default on).
    pub show_tray_icon: bool,
    /// `trayMode`: tray-only popover (forced off without a tray icon).
    pub tray_mode: bool,
    /// `hideAppIcon`: no Dock / taskbar entry (forced off without a tray icon).
    pub hide_app_icon: bool,
    /// `trayContent`: one of [`TRAY_CONTENTS`].
    pub tray_content: String,
    /// `showTrayProviderBadge`
    pub show_tray_provider_badge: bool,
    /// `trayCustomLayout` (normalized; drawn by the `custom` content).
    pub tray_custom_layout: Value,
    /// `windowToggleShortcut`: a normalized accelerator, or empty (off).
    pub window_toggle_shortcut: String,
    /// `startAtLogin`
    pub start_at_login: bool,
    /// `windowBounds` (from `rs-settings.json` only).
    pub window_bounds: Option<SavedBounds>,
    /// `settingsInTitlebar`: swap the footer's Settings and Refresh buttons.
    pub settings_in_titlebar: bool,
}

impl Default for WindowSettings {
    fn default() -> Self {
        // `createDefaultSettings`: TOKEN_MONITOR_ALWAYS_ON_TOP=0 starts normal.
        let behavior =
            if std::env::var("TOKEN_MONITOR_ALWAYS_ON_TOP").as_deref() == Ok("0") { "normal" } else { "floating" };
        WindowSettings {
            window_behavior: behavior.into(),
            keep_above_taskbar: false,
            show_tray_icon: true,
            tray_mode: false,
            hide_app_icon: false,
            tray_content: "tokens".into(),
            show_tray_provider_badge: false,
            tray_custom_layout: crate::native::tray_layout::default_layout(),
            window_toggle_shortcut: String::new(),
            start_at_login: false,
            window_bounds: None,
            settings_in_titlebar: false,
        }
    }
}

/// `parseBoolean(value, fallback)` (`trayModeSettings.mts`).
pub fn parse_boolean(value: Option<&Value>, fallback: bool) -> bool {
    match value {
        Some(Value::Bool(b)) => *b,
        None | Some(Value::Null) => fallback,
        Some(Value::String(s)) if s.is_empty() => fallback,
        Some(other) => {
            let text = match other {
                Value::String(s) => s.trim().to_lowercase(),
                v => v.to_string().to_lowercase(),
            };
            if ["1", "true", "yes", "on"].contains(&text.as_str()) {
                true
            } else if ["0", "false", "no", "off"].contains(&text.as_str()) {
                false
            } else {
                fallback
            }
        }
    }
}

/// `normalizeWindowBehavior(value, fallback)`.
pub fn normalize_window_behavior(value: &str, fallback: &str) -> &'static str {
    let lower = value.trim().to_lowercase();
    WINDOW_BEHAVIORS
        .into_iter()
        .find(|m| *m == lower)
        .or_else(|| WINDOW_BEHAVIORS.into_iter().find(|m| *m == fallback.trim().to_lowercase()))
        .unwrap_or("floating")
}

/// `nextWindowBehavior(mode)`: the pin button's next mode.
pub fn next_window_behavior(mode: &str) -> &'static str {
    let index = WINDOW_BEHAVIORS.iter().position(|m| *m == mode);
    index.map(|i| WINDOW_BEHAVIORS[(i + 1) % WINDOW_BEHAVIORS.len()]).unwrap_or("floating")
}

/// `normalizeTrayContent(value, fallback)`.
pub fn normalize_tray_content(value: &str) -> &'static str {
    let value = value.trim();
    TRAY_CONTENTS.into_iter().find(|c| *c == value).unwrap_or("tokens")
}

const MODIFIER_ORDER: [&str; 6] = ["CommandOrControl", "Command", "Control", "Alt", "Shift", "Super"];

fn normalize_modifier(value: &str) -> Option<&'static str> {
    Some(match value.trim().to_lowercase().as_str() {
        "cmdorctrl" | "cmdorcontrol" | "commandorcontrol" => "CommandOrControl",
        "command" | "cmd" => "Command",
        "ctrl" | "control" => "Control",
        "alt" | "option" => "Alt",
        "shift" => "Shift",
        "super" | "meta" => "Super",
        _ => return None,
    })
}

/// `normalizeKey` (`windowShortcut.js`).
pub fn normalize_shortcut_key(value: &str) -> Option<String> {
    let raw = value.trim();
    if raw.is_empty() && value != " " {
        return None;
    }
    let upper = raw.to_uppercase();
    if upper.len() == 1 && upper.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Some(upper);
    }
    if let Some(n) = upper.strip_prefix('F').and_then(|n| n.parse::<u8>().ok())
        && (1..=24).contains(&n)
        && !upper[1..].starts_with('0')
    {
        return Some(upper);
    }
    match raw.to_lowercase().as_str() {
        "space" | "" => Some("Space".into()),
        "tab" => Some("Tab".into()),
        "enter" | "return" => Some("Enter".into()),
        _ => None,
    }
}

/// `normalizeWindowToggleShortcut(value)`: modifiers in canonical order plus
/// one key, at least one primary modifier; anything else is off (`""`).
pub fn normalize_window_toggle_shortcut(value: &str) -> String {
    let source = value.trim();
    if source.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = source.split('+').map(str::trim).filter(|p| !p.is_empty()).collect();
    if parts.len() < 2 {
        return String::new();
    }
    let Some(key) = normalize_shortcut_key(parts[parts.len() - 1]) else { return String::new() };
    let found: Vec<&str> = parts[..parts.len() - 1].iter().filter_map(|p| normalize_modifier(p)).collect();
    let modifiers: Vec<&str> = MODIFIER_ORDER.into_iter().filter(|m| found.contains(m)).collect();
    if !modifiers.iter().any(|m| *m != "Shift") {
        return String::new();
    }
    let mut out = modifiers.join("+");
    out.push('+');
    out.push_str(&key);
    out
}

/// `formatWindowToggleShortcut(shortcut, offLabel, platform)` for this platform.
pub fn format_window_toggle_shortcut(shortcut: &str, off_label: &str) -> String {
    let normalized = normalize_window_toggle_shortcut(shortcut);
    if normalized.is_empty() {
        return off_label.to_string();
    }
    let mac = cfg!(target_os = "macos");
    normalized
        .split('+')
        .map(|part| match part {
            "CommandOrControl" => {
                if mac {
                    "Cmd"
                } else {
                    "Ctrl"
                }
            }
            "Command" => "Cmd",
            "Control" => "Ctrl",
            "Alt" => {
                if mac {
                    "Option"
                } else {
                    "Alt"
                }
            }
            "Super" => {
                if cfg!(target_os = "windows") {
                    "Win"
                } else {
                    "Super"
                }
            }
            other => other,
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn finite(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// `windowBounds` as saved: width and height required, x/y optional.
pub fn bounds_from(saved: &Map<String, Value>) -> Option<SavedBounds> {
    let b = saved.get("windowBounds")?.as_object()?;
    Some(SavedBounds {
        x: finite(b.get("x")),
        y: finite(b.get("y")),
        width: finite(b.get("width"))?,
        height: finite(b.get("height"))?,
    })
}

impl WindowSettings {
    /// `readWindowPreferences` + `normalizeTrayContent` + `startAtLogin`.
    pub fn from_json(saved: &Value) -> Self {
        let mut s = WindowSettings::default();
        let get = |key: &str| saved.get(key);
        // Only a legacy file without an explicit mode falls back to alwaysOnTop.
        s.window_behavior = match (get("windowBehavior"), get("alwaysOnTop")) {
            (None, Some(on)) => if parse_boolean(Some(on), false) { "floating" } else { "normal" }.into(),
            (Some(mode), _) => normalize_window_behavior(mode.as_str().unwrap_or(""), &s.window_behavior).into(),
            (None, None) => s.window_behavior,
        };
        s.keep_above_taskbar = parse_boolean(get("keepAboveTaskbar"), false);
        // `normalizeTrayModeSettings`: no tray icon → no tray mode / hidden icon.
        s.show_tray_icon = parse_boolean(get("showTrayIcon"), true);
        s.tray_mode = s.show_tray_icon && parse_boolean(get("trayMode"), false);
        s.hide_app_icon = s.show_tray_icon && parse_boolean(get("hideAppIcon"), false);
        s.tray_content = normalize_tray_content(get("trayContent").and_then(Value::as_str).unwrap_or("")).into();
        s.show_tray_provider_badge = parse_boolean(get("showTrayProviderBadge"), false);
        s.tray_custom_layout = crate::native::tray_layout::normalize_layout(get("trayCustomLayout"));
        s.window_toggle_shortcut =
            normalize_window_toggle_shortcut(get("windowToggleShortcut").and_then(Value::as_str).unwrap_or(""));
        s.start_at_login = parse_boolean(get("startAtLogin"), false);
        s.settings_in_titlebar = get("settingsInTitlebar") == Some(&Value::Bool(true));
        s
    }

    /// Re-apply the tray guard after an edit (`normalizeTrayModeSettings`).
    /// Runs first in every `applyWindowSettings`, so it also hands the
    /// taskbar keeper its opt-in (`taskbarZOrderEnabled`).
    pub fn normalize(&mut self) {
        if !self.show_tray_icon {
            self.tray_mode = false;
            self.hide_app_icon = false;
        }
        crate::native::window_behavior::set_taskbar_keeper_enabled(self.taskbar_z_order_enabled());
    }

    /// `taskbarZOrderEnabled(settings)`: Windows, floating, opted in.
    pub fn taskbar_z_order_enabled(&self) -> bool {
        cfg!(target_os = "windows") && self.window_behavior == "floating" && self.keep_above_taskbar
    }

    /// `alwaysOnTop` follows the mode (`normalizeWindowBehaviorSettings`).
    pub fn always_on_top(&self) -> bool {
        self.window_behavior == "floating"
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("windowBehavior".into(), json!(self.window_behavior));
        out.insert("alwaysOnTop".into(), json!(self.always_on_top()));
        out.insert("keepAboveTaskbar".into(), json!(self.keep_above_taskbar));
        out.insert("showTrayIcon".into(), json!(self.show_tray_icon));
        out.insert("trayMode".into(), json!(self.tray_mode));
        out.insert("hideAppIcon".into(), json!(self.hide_app_icon));
        out.insert("trayContent".into(), json!(self.tray_content));
        out.insert("showTrayProviderBadge".into(), json!(self.show_tray_provider_badge));
        out.insert("trayCustomLayout".into(), self.tray_custom_layout.clone());
        out.insert("windowToggleShortcut".into(), json!(self.window_toggle_shortcut));
        out.insert("startAtLogin".into(), json!(self.start_at_login));
        out.insert("settingsInTitlebar".into(), json!(self.settings_in_titlebar));
        match &self.window_bounds {
            Some(b) => {
                let mut map = Map::new();
                if let (Some(x), Some(y)) = (b.x, b.y) {
                    map.insert("x".into(), json!(x.round() as i64));
                    map.insert("y".into(), json!(y.round() as i64));
                }
                map.insert("width".into(), json!(b.width.round() as i64));
                map.insert("height".into(), json!(b.height.round() as i64));
                out.insert("windowBounds".into(), Value::Object(map));
            }
            None => {
                out.insert("windowBounds".into(), Value::Null);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn tray_guard_and_legacy_always_on_top() {
        let s = WindowSettings::from_json(&json!({ "showTrayIcon": false, "trayMode": true, "hideAppIcon": "yes" }));
        assert!(!s.tray_mode && !s.hide_app_icon);
        let s = WindowSettings::from_json(&json!({ "alwaysOnTop": false }));
        assert_eq!(s.window_behavior, "normal");
        let s = WindowSettings::from_json(&json!({ "windowBehavior": "Desktop", "alwaysOnTop": true }));
        assert_eq!(s.window_behavior, "desktop");
        assert_eq!(next_window_behavior("desktop"), "floating");
        assert_eq!(normalize_tray_content("nope"), "tokens");
        let s = WindowSettings::from_json(&json!({ "keepAboveTaskbar": "on" }));
        assert!(s.keep_above_taskbar);
        assert!(!WindowSettings::default().keep_above_taskbar);
        // Only Windows re-asserts above the taskbar, and only while floating.
        assert_eq!(s.taskbar_z_order_enabled(), cfg!(target_os = "windows"));
        let s = WindowSettings::from_json(&json!({ "keepAboveTaskbar": true, "windowBehavior": "normal" }));
        assert!(!s.taskbar_z_order_enabled());
    }

    #[::core::prelude::v1::test]
    fn shortcut_normalization() {
        assert_eq!(normalize_window_toggle_shortcut("shift+cmd+k"), "Command+Shift+K");
        assert_eq!(normalize_window_toggle_shortcut("Alt+CmdOrCtrl+space"), "CommandOrControl+Alt+Space");
        assert_eq!(normalize_window_toggle_shortcut("Shift+K"), "");
        assert_eq!(normalize_window_toggle_shortcut("Ctrl+F13"), "Control+F13");
        assert_eq!(normalize_window_toggle_shortcut("Ctrl+F25"), "");
        assert_eq!(normalize_window_toggle_shortcut("K"), "");
    }
}
