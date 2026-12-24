//! M11 S1: settings.json state outside the panel — `lastViewState`
//! (`main.js:1341–1357`, `floatingBubble.mts:24–73`), `limitsHistoryWindows`
//! (`main.js:2545–2556`, `usageItems.js:196–225`) and `windowMaximized`
//! (`windowState.js:28–105`, `main.js:6848–6862`). Each is restored at launch.

use gpui_kit::*;
use serde_json::{Map, Value, json};
use tm_core::PeriodKind;
use tm_core::limits::usage_items::{self, HistoryWindows};

use super::collection::parse_boolean;
use crate::app::TokenMonitor;
use crate::settings_panel::main_screen::{view_for_id, view_id};
use crate::views::View;

/// `INITIAL_RENDERER_PERIODS` (`floatingBubble.mts:24`).
const PERIODS: [&str; 7] = ["today", "month", "yesterday", "week", "last7", "last30", "allTime"];
/// `INITIAL_RENDERER_BREAKDOWNS` (`floatingBubble.mts:25`; plugin home
/// tokens are out of scope).
const BREAKDOWNS: [&str; 10] =
    ["home", "tool", "status", "device", "model", "project", "session", "limits", "trends", "subscriptions"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ViewStateSettings {
    /// `lastViewState.period` / `.breakdown` (default `today` / `home`).
    pub period: String,
    pub breakdown: String,
    /// `limitsHistoryWindows`: `{ providerId: historyWindowKey }`.
    pub limits_history_windows: HistoryWindows,
    /// `windowMaximized` (default off).
    pub window_maximized: bool,
}

impl Default for ViewStateSettings {
    fn default() -> Self {
        Self {
            period: "today".into(),
            breakdown: "home".into(),
            limits_history_windows: HistoryWindows::new(),
            window_maximized: false,
        }
    }
}

/// `normalizedInitialRendererValue(value, allowed, fallback)`.
fn normalized(value: Option<&Value>, allowed: &[&str], fallback: &str) -> String {
    let raw = value.and_then(Value::as_str).unwrap_or("").trim();
    if allowed.contains(&raw) { raw } else { fallback }.to_string()
}

/// `normalizeInitialRendererViewState(value)`.
pub fn normalize_view_state(value: Option<&Value>) -> (String, String) {
    let source = value.filter(|v| v.is_object());
    (
        normalized(source.and_then(|v| v.get("period")), &PERIODS, "today"),
        normalized(source.and_then(|v| v.get("breakdown")), &BREAKDOWNS, "home"),
    )
}

impl ViewStateSettings {
    /// `lastViewState` and `limitsHistoryWindows` from the merged settings;
    /// `windowMaximized` comes from `rs-settings.json` only, like
    /// `windowBounds` (see [`Self::maximized_from_overlay`]).
    pub fn from_json(saved: &Value) -> Self {
        let (period, breakdown) = normalize_view_state(saved.get("lastViewState"));
        Self {
            period,
            breakdown,
            limits_history_windows: usage_items::normalize_history_windows(
                saved.get("limitsHistoryWindows").unwrap_or(&Value::Null),
            ),
            window_maximized: false,
        }
    }

    /// `windowPreferences.mts:40`: `parseBoolean(current.windowMaximized, false)`.
    pub fn maximized_from_overlay(overlay: &Map<String, Value>) -> bool {
        parse_boolean(overlay.get("windowMaximized"), false)
    }

    pub fn write_json(&self, out: &mut Map<String, Value>) {
        out.insert("lastViewState".into(), json!({ "period": self.period, "breakdown": self.breakdown }));
        out.insert("limitsHistoryWindows".into(), json!(self.limits_history_windows));
        out.insert("windowMaximized".into(), json!(self.window_maximized));
    }

    /// The restored selection (`state.period` / `state.breakdown`, A:363).
    pub fn initial(&self) -> (PeriodKind, View) {
        (
            PeriodKind::from_id(&self.period).unwrap_or(PeriodKind::Today),
            view_for_id(&self.breakdown).unwrap_or(View::Home),
        )
    }
}

impl TokenMonitor {
    /// `publishViewState` → `updateRendererViewState` (`main.js:1345–1357`):
    /// a changed period or view is saved as `lastViewState`.
    pub(crate) fn publish_view_state(&mut self) {
        let (period, breakdown) = (self.period.id(), view_id(self.view));
        let state = &mut self.settings.view_state;
        if state.period == period && state.breakdown == breakdown {
            return;
        }
        state.period = period.to_string();
        state.breakdown = breakdown.to_string();
        if crate::native::driver_session() {
            return;
        }
        self.save_settings();
    }

    /// `rememberLimitsHistoryWindow` (`main.js:2549–2556`): presentation
    /// only; a write that fails keeps the previous value.
    pub(crate) fn remember_limits_history_window(&mut self, provider: &str, window_key: &str) {
        if usage_items::normalize_history_window_key(window_key).is_empty() {
            return;
        }
        let state = &mut self.settings.view_state;
        let next = usage_items::set_history_window(&state.limits_history_windows, provider, window_key);
        if next == state.limits_history_windows {
            return;
        }
        let previous = std::mem::replace(&mut state.limits_history_windows, next);
        if let Err(error) = self.settings.save() {
            eprintln!("[limits-history] remembering the window failed: {error}");
            self.settings.view_state.limits_history_windows = previous;
        }
    }

    /// `shouldTrackWindowMaximized` (`windowState.js:37–39`).
    fn tracks_window_maximized(&self) -> bool {
        !self.settings.window.tray_mode && !crate::floating_bubble::is_collapsed()
    }

    /// The `maximize` / `unmaximize` handlers (`main.js:6848–6862`): the
    /// pending bounds write stops while maximized (the normal bounds stay
    /// saved), and the flag is written when it changes.
    pub(crate) fn track_window_maximized(&mut self, window: &Window) {
        if crate::native::driver_session() || !self.tracks_window_maximized() || window.is_fullscreen() {
            return;
        }
        let maximized = window.is_maximized();
        if maximized {
            // `stopPersistBoundsTimer()`
            self.native.persist_bounds = None;
        }
        if self.settings.view_state.window_maximized != maximized {
            self.settings.view_state.window_maximized = maximized;
            self.save_settings();
        }
    }

    /// `restoreWindowMaximized` (`windowState.js:61–71`): never for a tray
    /// popover or a collapsed bubble.
    pub(crate) fn restore_window_maximized(&self, window: &Window) {
        if crate::native::driver_session()
            || !self.tracks_window_maximized()
            || !self.settings.view_state.window_maximized
            || window.is_maximized()
        {
            return;
        }
        window.zoom_window();
    }

    /// `suspendWindowMaximized` (`windowState.js:43–47`): entering tray mode
    /// drops the native maximized state but keeps `windowMaximized`.
    pub(crate) fn suspend_window_maximized(&self, window: &Window) {
        if window.is_maximized() {
            window.zoom_window();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn keys_round_trip_with_upstream_normalizers() {
        let d = ViewStateSettings::from_json(&json!({}));
        assert_eq!((d.period.as_str(), d.breakdown.as_str()), ("today", "home"));
        assert!(d.limits_history_windows.is_empty() && !d.window_maximized);
        let s = ViewStateSettings::from_json(&json!({
            "lastViewState": { "period": " last7 ", "breakdown": "bogus" },
            "limitsHistoryWindows": { "Claude": r#"["weekly","","",false]"#, "nope": r#"["weekly","","",false]"# }
        }));
        assert_eq!((s.period.as_str(), s.breakdown.as_str()), ("last7", "home"));
        assert_eq!(s.initial(), (PeriodKind::Last7, View::Home));
        assert_eq!(s.limits_history_windows.len(), 1);
        let mut out = Map::new();
        s.write_json(&mut out);
        assert_eq!(out["lastViewState"], json!({ "period": "last7", "breakdown": "home" }));
        assert_eq!(normalize_view_state(Some(&json!("x"))), ("today".into(), "home".into()));
        assert_eq!(normalize_view_state(Some(&json!({ "breakdown": "trends" }))).1, "trends");
        let overlay = json!({ "windowMaximized": true });
        assert!(ViewStateSettings::maximized_from_overlay(overlay.as_object().unwrap()));
        for id in BREAKDOWNS {
            assert!(view_for_id(id).is_some(), "{id}");
        }
    }
}
