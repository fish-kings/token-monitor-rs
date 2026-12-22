//! Window section (`#windowSettingsDetails`): display mode, the global
//! shortcut recorder, and the "Floating & Tray" presence group's tray
//! feature. (Edge Dock / floating bubble join the presence group with their
//! milestones; Windows-only "Keep above taskbar" is not offered on macOS.)

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controls::{OnAct, SelectOption, group_header, item_desc, item_title, note, settings_item, switch};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings::window::{
    TRAY_CONTENTS, format_window_toggle_shortcut, normalize_shortcut_key, normalize_window_toggle_shortcut,
};
use crate::theme::{self, alpha};

/// The `<option>`s of `#trayContentInput`, in its (not the menu's) order.
const TRAY_CONTENT_OPTIONS: [(&str, &str); 17] = [
    ("tokens", "settings.tray.tokensToday"),
    ("cost", "settings.tray.costToday"),
    ("both", "settings.tray.bothToday"),
    ("tokensMonth", "settings.tray.tokensMonth"),
    ("costMonth", "settings.tray.costMonth"),
    ("bothMonth", "settings.tray.bothMonth"),
    ("tokensAll", "settings.tray.tokensTotal"),
    ("costAll", "settings.tray.costTotal"),
    ("bothAll", "settings.tray.bothTotal"),
    ("limitsAllSessions", "settings.tray.limitsAllSessions"),
    ("liveTokenRate", "settings.tray.liveTokenRate"),
    ("barsSession", "settings.tray.barsSession"),
    ("barsWeekly", "settings.tray.barsWeekly"),
    ("barsAllSessions", "settings.tray.barsAllSessions"),
    ("bars", "settings.tray.barsWindow"),
    ("icon", "settings.tray.iconOnly"),
    ("custom", "settings.tray.custom"),
];

/// Shortcut recorder state (`state.recordingWindowShortcut`,
/// `state.windowShortcutInvalid`).
#[derive(Default)]
pub struct ShortcutRecorder {
    pub recording: bool,
    pub invalid: bool,
    pub focus: Option<FocusHandle>,
}

/// `windowToggleShortcutFromEvent`: `Ok(Some(shortcut))` records, `Ok(None)`
/// cancels, `Err(())` is invalid; `Some("")` clears.
pub fn shortcut_from_keystroke(keystroke: &Keystroke) -> Result<Option<String>, ()> {
    let key = keystroke.key.as_str();
    if key == "escape" {
        return Ok(None);
    }
    let m = &keystroke.modifiers;
    let mut modifiers = Vec::new();
    if m.platform {
        modifiers.push(if cfg!(target_os = "macos") { "CommandOrControl" } else { "Super" });
    }
    if m.control {
        modifiers.push(if cfg!(target_os = "macos") { "Control" } else { "CommandOrControl" });
    }
    if m.alt {
        modifiers.push("Alt");
    }
    if m.shift {
        modifiers.push("Shift");
    }
    if (key == "backspace" || key == "delete") && modifiers.is_empty() {
        return Ok(Some(String::new()));
    }
    let key = normalize_shortcut_key(key).ok_or(())?;
    let shortcut = normalize_window_toggle_shortcut(&format!("{}+{key}", modifiers.join("+")));
    if shortcut.is_empty() { Err(()) } else { Ok(Some(shortcut)) }
}

impl TokenMonitor {
    pub(crate) fn window_settings_summary(&self) -> SharedString {
        t(&format!("settings.windowBehavior.{}", self.settings.window.window_behavior))
    }

    pub(crate) fn render_window_section(&mut self, cx: &mut Context<Self>) -> Div {
        let w = self.settings.window.clone();
        let behavior_options = ["floating", "normal", "desktop"]
            .into_iter()
            .map(|v| {
                let option = SelectOption::new(v, t(&format!("settings.windowBehavior.{v}")));
                if v == "desktop" { option.described(t("settings.display.windowBehaviorNote")) } else { option }
            })
            .collect();
        let reset_behavior = (w.window_behavior != "floating").then_some((
            "reset-window-behavior",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.window.window_behavior = "floating".into();
                this.window_settings_changed(window, cx);
            }) as OnAct,
        ));
        let behavior = settings_item(
            item_title(t("settings.display.windowBehavior"), reset_behavior, cx),
            self.render_select(
                "window-behavior-select",
                &w.window_behavior,
                behavior_options,
                |this, value, window, cx| {
                    this.settings.window.window_behavior = value.to_string();
                    this.window_settings_changed(window, cx);
                },
                cx,
            ),
            false,
        );

        div()
            .flex()
            .flex_col()
            .pt(px(2.))
            .child(
                // `.settings-subgroup.settings-window-group`
                div().flex().flex_col().mt(px(6.)).child(behavior).child(self.render_shortcut_item(cx)),
            )
            .child(
                // `.settings-subgroup.settings-presence-group`
                div()
                    .flex()
                    .flex_col()
                    .mt(px(10.))
                    .child(group_header(t("settings.display.presenceTitle")))
                    // `#edgeDockFeature` comes first, as upstream (`src/edge_dock/settings_panel.rs`).
                    .children(self.render_edge_dock_feature(cx).map(|f| f.mt(px(8.))))
                    .children(self.render_notch_feature(cx).map(|f| f.mt(px(8.)))) // `#notchFeature` (src/notch/settings_panel.rs)
                    .child(self.render_floating_bubble_feature(cx).mt(px(8.)))
                    .child(self.render_tray_feature(cx).mt(px(8.))),
            )
    }

    /// `.settings-shortcut-item`: the value pill is the record button.
    fn render_shortcut_item(&mut self, cx: &mut Context<Self>) -> Div {
        let shortcut = self.settings.window.window_toggle_shortcut.clone();
        let focus = self.settings_panel.shortcut.focus.get_or_insert_with(|| cx.focus_handle()).clone();
        let recorder = &self.settings_panel.shortcut;
        let (recording, invalid) = (recorder.recording, recorder.invalid);
        let status = self.native_shortcut_status(&shortcut);
        let display = format_window_toggle_shortcut(&shortcut, &t("settings.shortcut.record"));
        let note_text = if recording {
            t(if invalid {
                "settings.display.windowShortcutInvalid"
            } else {
                "settings.display.windowShortcutListening"
            })
        } else if shortcut.is_empty() || status == "registered" {
            t("settings.display.windowShortcutNote")
        } else {
            t_with("settings.display.windowShortcutConflict", &[("shortcut", &display)])
        };
        let error = (recording && invalid) || (!shortcut.is_empty() && status != "registered");
        let value = div()
            .id("window-shortcut-value")
            .test_support()
            .track_focus(&focus)
            .flex()
            .items_center()
            .justify_center()
            .min_w(px(44.))
            .h(px(30.))
            .px(px(9.))
            .border_1()
            .rounded(px(6.))
            .text_size(theme::ts(11.))
            .cursor_pointer()
            .map(|el| {
                if recording {
                    el.border_color(rgba(0x73bdf5b8)).text_color(theme::blue())
                } else {
                    el.border_color(theme::line()).text_color(theme::text())
                }
            })
            .bg(alpha(theme::overlay_rgb(), 0.052))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                let recorder = &mut this.settings_panel.shortcut;
                recorder.recording = true;
                recorder.invalid = false;
                if let Some(focus) = recorder.focus.clone() {
                    window.focus(&focus, cx);
                }
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if !this.settings_panel.shortcut.recording {
                    return;
                }
                cx.stop_propagation();
                match shortcut_from_keystroke(&event.keystroke) {
                    Ok(None) => this.settings_panel.shortcut.recording = false,
                    Ok(Some(shortcut)) => {
                        this.settings_panel.shortcut.recording = false;
                        this.settings.window.window_toggle_shortcut = shortcut;
                        this.window_settings_changed(window, cx);
                    }
                    Err(()) => this.settings_panel.shortcut.invalid = true,
                }
                cx.notify();
            }))
            .child(if recording { t("settings.shortcut.recording") } else { display.into() });
        let clear_enabled = !shortcut.is_empty() || recording;
        let clear = div()
            .id("window-shortcut-clear")
            .test_support()
            .flex()
            .items_center()
            .h(px(30.))
            .px(px(8.))
            .border_1()
            .border_color(theme::line())
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .when(!clear_enabled, |el| el.opacity(0.5))
            .when(clear_enabled, |el| {
                el.cursor_pointer().hover(|s| s.border_color(theme::line_strong())).on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| {
                        this.settings_panel.shortcut.recording = false;
                        this.settings.window.window_toggle_shortcut.clear();
                        this.window_settings_changed(window, cx);
                    },
                ))
            })
            .child(t("settings.shortcut.clear"));
        settings_item(
            div().child(t("settings.display.windowShortcut")),
            div().flex().gap(px(6.)).flex_none().child(value).child(clear),
            true,
        )
        .child(item_desc(note_text).when(error, |el| el.text_color(theme::red())))
    }

    /// The tray `.presence-feature`: its toggle and, while on, its options.
    fn render_tray_feature(&mut self, cx: &mut Context<Self>) -> Div {
        let w = self.settings.window.clone();
        let toggle_row = |id: &'static str, title: SharedString, on: bool, act: OnAct, cx: &mut Context<Self>| {
            settings_item(
                div().child(title),
                switch(id, on, false)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| act(this, window, cx))),
                false,
            )
        };
        let mut feature = div().flex().flex_col().child(toggle_row(
            "show-tray-icon-switch",
            t("settings.display.showTrayIcon"),
            w.show_tray_icon,
            |this, window, cx| {
                let s = &mut this.settings.window;
                s.show_tray_icon = !s.show_tray_icon;
                this.window_settings_changed(window, cx);
            },
            cx,
        ));
        if !w.show_tray_icon {
            return feature;
        }
        let options: Vec<SelectOption> =
            TRAY_CONTENT_OPTIONS.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect();
        debug_assert_eq!(options.len(), TRAY_CONTENTS.len());
        let reset_content = (w.tray_content != "tokens").then_some((
            "reset-tray-content",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.window.tray_content = "tokens".into();
                this.window_settings_changed(window, cx);
            }) as OnAct,
        ));
        let content = settings_item(
            item_title(t("settings.display.trayText"), reset_content, cx),
            self.render_select(
                "tray-content-select",
                &w.tray_content,
                options,
                |this, value, window, cx| {
                    this.settings.window.tray_content = value.to_string();
                    this.window_settings_changed(window, cx);
                },
                cx,
            ),
            false,
        );
        // `.presence-feature-body`
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pl(px(12.))
            .border_l_1()
            .border_color(alpha(theme::line_rgb(), 0.14))
            .child(content)
            // M7d: `#trayComposer`
            .child(self.render_tray_composer(super::tray_composer::Surface::Tray, cx))
            .child(toggle_row(
                "tray-provider-badge-switch",
                t("settings.display.trayProviderBadge"),
                w.show_tray_provider_badge,
                |this, window, cx| {
                    let s = &mut this.settings.window;
                    s.show_tray_provider_badge = !s.show_tray_provider_badge;
                    this.window_settings_changed(window, cx);
                },
                cx,
            ))
            .child(toggle_row(
                "tray-mode-switch",
                t("settings.display.trayMode"),
                w.tray_mode,
                |this, window, cx| {
                    let s = &mut this.settings.window;
                    s.tray_mode = !s.tray_mode;
                    let tray_mode = s.tray_mode;
                    this.window_settings_changed(window, cx);
                    if tray_mode {
                        // Entering tray mode keeps the popover open where the tray anchors it.
                        this.show_main_window(window, cx);
                    }
                },
                cx,
            ));
        if w.tray_mode {
            body = body.child(note(t("settings.display.trayNote")).pl(px(12.)));
        } else if cfg!(any(target_os = "macos", target_os = "windows")) {
            // `syncHideAppIconControl`: offered only without tray-only mode.
            body = body.child(toggle_row(
                "hide-app-icon-switch",
                t("settings.display.hideAppIcon"),
                w.hide_app_icon,
                |this, window, cx| {
                    let s = &mut this.settings.window;
                    s.hide_app_icon = !s.hide_app_icon;
                    this.window_settings_changed(window, cx);
                },
                cx,
            ));
            if w.hide_app_icon {
                body = body.child(note(t("settings.display.hideAppIconNote")).pl(px(12.)));
            }
        }
        feature = feature.child(body.mt(px(2.)));
        feature
    }
}
