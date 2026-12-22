//! Settings → Window → presence group: the `#edgeDockFeature` block (upstream
//! `index.html` + `syncPresenceControls` in `app.js`). The item composer
//! (`edgeDockComposer`) and the custom-size sliders are not ported yet.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::geometry::Side;
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{
    OnAct, OnPick, SelectOption, inline_options, item_desc, item_title, note, settings_item, switch,
};
use crate::theme::{self, alpha};

// Hooked into the Window section's presence group by the lead
// (`settings_panel/window.rs`, after the tray feature).
#[allow(dead_code)]
fn options(values: &[(&str, &str)]) -> Vec<SelectOption> {
    values.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect()
}

#[allow(dead_code)]
impl TokenMonitor {
    /// Persist and push a dock setting (the dock observes this entity).
    fn edge_dock_changed(&mut self, cx: &mut Context<Self>) {
        self.save_settings();
        cx.notify();
    }

    fn dock_toggle(&self, id: &'static str, title: SharedString, on: bool, act: OnAct, cx: &mut Context<Self>) -> Div {
        settings_item(
            div().child(title),
            switch(id, on, false).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| act(this, window, cx))),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn dock_radio(
        &self,
        id: &'static str,
        title: &str,
        value: &str,
        values: &[(&str, &str)],
        reset: Option<(&'static str, OnAct)>,
        pick: OnPick,
        cx: &mut Context<Self>,
    ) -> Div {
        settings_item(item_title(t(title), reset, cx), inline_options(id, value, options(values), pick, cx), false)
    }

    /// `#edgeDockFeature`; `None` where the dock is unsupported.
    pub(crate) fn render_edge_dock_feature(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !cfg!(any(target_os = "macos", target_os = "windows")) {
            return None;
        }
        let d = self.settings.edge_dock.clone();
        let mut feature = div().flex().flex_col().child(self.dock_toggle(
            "edge-dock-switch",
            t("settings.display.edgeDock"),
            d.enabled,
            |this, _, cx| {
                this.settings.edge_dock.enabled = !this.settings.edge_dock.enabled;
                this.edge_dock_changed(cx);
            },
            cx,
        ));
        if !d.enabled {
            return Some(feature);
        }
        let floating = !d.all_displays && d.floating_x.is_some();
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pl(px(12.))
            .border_l_1()
            .border_color(alpha(theme::line_rgb(), 0.14))
            .child(note(t("settings.display.edgeDockNote")))
            .child(self.dock_radio(
                "edge-dock-mode",
                "settings.edgeDock.mode",
                &d.mode,
                &[
                    ("autoHide", "settings.edgeDock.mode.autoHide"),
                    ("always", "settings.edgeDock.mode.always"),
                    ("alwaysExceptFullScreen", "settings.edgeDock.mode.alwaysExceptFullScreen"),
                ],
                (d.mode != "autoHide").then_some((
                    "reset-edge-dock-mode",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.edge_dock.mode = "autoHide".into();
                        this.edge_dock_changed(cx);
                    }) as OnAct,
                )),
                |this, value, _, cx| {
                    this.settings.edge_dock.mode = super::geometry::normalize_mode(Some(value)).into();
                    this.edge_dock_changed(cx);
                },
                cx,
            ));
        if d.mode != "always" && !floating {
            body = body.child(self.dock_radio(
                "edge-dock-trigger-range",
                "settings.edgeDock.triggerRange",
                &d.trigger_range,
                &[("rail", "settings.edgeDock.triggerRange.rail"), ("handle", "settings.edgeDock.triggerRange.handle")],
                (d.trigger_range != "rail").then_some((
                    "reset-edge-dock-trigger-range",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.edge_dock.trigger_range = "rail".into();
                        this.edge_dock_changed(cx);
                    }) as OnAct,
                )),
                |this, value, _, cx| {
                    this.settings.edge_dock.trigger_range =
                        super::geometry::normalize_trigger_range(Some(value)).into();
                    this.edge_dock_changed(cx);
                },
                cx,
            ));
        }
        body = body
            .child(self.dock_toggle(
                "edge-dock-all-displays-switch",
                t("settings.display.edgeDockAllDisplays"),
                d.all_displays,
                |this, _, cx| {
                    this.settings.edge_dock.all_displays = !this.settings.edge_dock.all_displays;
                    this.edge_dock_changed(cx);
                },
                cx,
            ))
            .child(item_desc(t("settings.display.edgeDockAllDisplaysNote")));
        // A floating rail checks neither edge (`syncPresenceControls`).
        let side = if floating { "" } else { d.side_for_mode(d.all_displays).id() };
        body = body.child(self.dock_radio(
            "edge-dock-side",
            "settings.display.edgeDockSide",
            side,
            &[("left", "settings.edgeDockSide.left"), ("right", "settings.edgeDockSide.right")],
            None,
            |this, value, _, cx| {
                this.settings.edge_dock.choose_side(Side::normalize(Some(value)));
                this.edge_dock_changed(cx);
            },
            cx,
        ));
        let sizes = [
            ("small", "settings.edgeDock.size.small"),
            ("medium", "settings.edgeDock.size.medium"),
            ("large", "settings.edgeDock.size.large"),
            ("custom", "settings.edgeDock.size.custom"),
        ];
        body = body.child(self.dock_radio(
            "edge-dock-size",
            "settings.edgeDock.size",
            &d.size,
            &sizes,
            (d.size != "medium").then_some((
                "reset-edge-dock-size",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.edge_dock.size = "medium".into();
                    this.edge_dock_changed(cx);
                }) as OnAct,
            )),
            |this, value, _, cx| {
                this.settings.edge_dock.size = super::geometry::normalize_size(Some(value)).into();
                this.edge_dock_changed(cx);
            },
            cx,
        ));
        let mut bubble_sizes = vec![("inherit", "settings.edgeDock.bubbleSize.inherit")];
        bubble_sizes.extend(sizes);
        body = body.child(self.dock_radio(
            "edge-dock-bubble-size",
            "settings.edgeDock.bubbleSize",
            &d.bubble_size,
            &bubble_sizes,
            (d.bubble_size != "inherit").then_some((
                "reset-edge-dock-bubble-size",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.edge_dock.bubble_size = "inherit".into();
                    this.edge_dock_changed(cx);
                }) as OnAct,
            )),
            |this, value, _, cx| {
                this.settings.edge_dock.bubble_size = super::geometry::normalize_bubble_size(Some(value)).into();
                this.edge_dock_changed(cx);
            },
            cx,
        ));
        if cfg!(target_os = "macos") {
            body = body.child(self.dock_toggle(
                "edge-dock-haptic-switch",
                t("settings.edgeDock.haptic"),
                d.haptic,
                |this, _, cx| {
                    this.settings.edge_dock.haptic = !this.settings.edge_dock.haptic;
                    this.edge_dock_changed(cx);
                },
                cx,
            ));
        }
        // `#edgeDockComposerRow` (the composer itself is not ported yet).
        let history = settings_item(
            item_title(t("settings.edgeDock.quotaHistory"), None, cx),
            self.render_select(
                "edge-dock-history-select",
                &d.history_open_mode,
                options(&[
                    ("hover", "limits.history.openModeHover"),
                    ("click", "limits.history.openModeClick"),
                    ("off", "settings.edgeDock.quotaHistoryOff"),
                ]),
                |this, value, _, cx| {
                    this.settings.edge_dock.history_open_mode =
                        super::settings::normalize_history_open_mode(Some(value)).into();
                    this.edge_dock_changed(cx);
                },
                cx,
            ),
            false,
        );
        body = body
            .child(history)
            .child(self.dock_toggle(
                "edge-dock-warn-colors-switch",
                t("settings.edgeDock.warnColors"),
                d.warn_colors,
                |this, _, cx| {
                    this.settings.edge_dock.warn_colors = !this.settings.edge_dock.warn_colors;
                    this.edge_dock_changed(cx);
                },
                cx,
            ))
            .child(self.dock_toggle(
                "edge-dock-running-indicator-switch",
                t("settings.edgeDock.runningIndicator"),
                d.running_indicator_enabled,
                |this, _, cx| {
                    let s = &mut this.settings.edge_dock;
                    s.running_indicator_enabled = !s.running_indicator_enabled;
                    this.edge_dock_changed(cx);
                },
                cx,
            ));
        feature = feature.child(body);
        Some(feature)
    }
}
