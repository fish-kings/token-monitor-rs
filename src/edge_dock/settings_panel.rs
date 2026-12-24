//! Settings → Window → Edge page: the `#edgeDockFeature` rows (upstream
//! `index.html` + `syncPresenceControls` in `app.js`) regrouped into the
//! cards `displaySettings.js` builds at runtime, with each row's
//! `data-reset-setting` button.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::geometry::Side;
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{
    OnAct, OnPick, SelectOption, inline_options, item_desc, item_title, settings_item, switch,
};
use crate::settings_panel::window::{CardRow, display_card};
use crate::theme::{self, alpha};

fn options(values: &[(&str, &str)]) -> Vec<SelectOption> {
    values.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect()
}

/// A `data-reset-setting` button that restores one dock key.
fn dock_reset(id: &'static str, differs: bool, act: OnAct) -> Option<(&'static str, OnAct)> {
    differs.then_some((id, act))
}

impl TokenMonitor {
    /// Persist and push a dock setting (the dock observes this entity).
    fn edge_dock_changed(&mut self, cx: &mut Context<Self>) {
        self.save_settings();
        cx.notify();
    }

    /// `#edgeDockInput`, now the Edge page's hero switch.
    pub(crate) fn toggle_edge_dock(&mut self, cx: &mut Context<Self>) {
        self.settings.edge_dock.enabled = !self.settings.edge_dock.enabled;
        self.edge_dock_changed(cx);
    }

    /// The Edge tile's active summary (`activeSummary('edgeDock')`).
    pub(crate) fn edge_dock_summary(&self) -> String {
        let d = &self.settings.edge_dock;
        let mut parts = vec![t(&format!("settings.edgeDock.mode.{}", d.mode)).to_string()];
        if d.all_displays || d.floating_x.is_none() {
            parts.push(t(&format!("settings.edgeDockSide.{}", d.side.id())).to_string());
        }
        parts.join(" · ")
    }

    fn dock_toggle(
        &self,
        id: &'static str,
        title: SharedString,
        on: bool,
        reset: Option<(&'static str, OnAct)>,
        act: OnAct,
        cx: &mut Context<Self>,
    ) -> Div {
        settings_item(
            item_title(title, reset, cx),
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
        let mut control = inline_options(id, value, options(values), pick, cx);
        // `.inline-options.is-wrapping`: options wrap rather than clip.
        if ["edge-dock-trigger-range", "edge-dock-size", "edge-dock-bubble-size"].contains(&id) {
            control = control.flex_wrap().flex_shrink(1.).min_w_0().max_w(relative(0.72)).justify_end();
        }
        settings_item(item_title(t(title), reset, cx), control, false)
    }

    /// The Edge page's cards (`displaySettings.js` `SURFACES.edgeDock.cards`):
    /// visibility & position, items & indicators, size & appearance. They
    /// stay on screen (dimmed by the page) while the dock is off.
    pub(crate) fn render_edge_dock_cards(&mut self, cx: &mut Context<Self>) -> Vec<Div> {
        let d = self.settings.edge_dock.clone();
        let floating = !d.all_displays && d.floating_x.is_some();
        // Visibility & position
        let mut placement = vec![CardRow::Item(self.dock_radio(
            "edge-dock-mode",
            "settings.edgeDock.mode",
            &d.mode,
            &[
                ("autoHide", "settings.edgeDock.mode.autoHide"),
                ("always", "settings.edgeDock.mode.always"),
                ("alwaysExceptFullScreen", "settings.edgeDock.mode.alwaysExceptFullScreen"),
            ],
            dock_reset("reset-edge-dock-mode", d.mode != "autoHide", |this, _, cx| {
                this.settings.edge_dock.mode = "autoHide".into();
                this.edge_dock_changed(cx);
            }),
            |this, value, _, cx| {
                this.settings.edge_dock.mode = super::geometry::normalize_mode(Some(value)).into();
                this.edge_dock_changed(cx);
            },
            cx,
        ))];
        if d.mode != "always" && !floating {
            placement.push(CardRow::Item(self.dock_radio(
                "edge-dock-trigger-range",
                "settings.edgeDock.triggerRange",
                &d.trigger_range,
                &[("rail", "settings.edgeDock.triggerRange.rail"), ("handle", "settings.edgeDock.triggerRange.handle")],
                dock_reset("reset-edge-dock-trigger-range", d.trigger_range != "rail", |this, _, cx| {
                    this.settings.edge_dock.trigger_range = "rail".into();
                    this.edge_dock_changed(cx);
                }),
                |this, value, _, cx| {
                    this.settings.edge_dock.trigger_range =
                        super::geometry::normalize_trigger_range(Some(value)).into();
                    this.edge_dock_changed(cx);
                },
                cx,
            )));
        }
        placement.push(CardRow::Item(
            self.dock_toggle(
                "edge-dock-all-displays-switch",
                t("settings.display.edgeDockAllDisplays"),
                d.all_displays,
                dock_reset("reset-edge-dock-all-displays", d.all_displays, |this, _, cx| {
                    this.settings.edge_dock.all_displays = false;
                    this.edge_dock_changed(cx);
                }),
                |this, _, cx| {
                    this.settings.edge_dock.all_displays = !this.settings.edge_dock.all_displays;
                    this.edge_dock_changed(cx);
                },
                cx,
            )
            .child(item_desc(t("settings.display.edgeDockAllDisplaysNote"))),
        ));
        // A floating rail checks neither edge (`syncPresenceControls`); its
        // reset reads "floating" (`setupSettingResets`).
        let side = if floating { "" } else { d.side_for_mode(d.all_displays).id() };
        let side_reset_value = if floating { "floating" } else { d.side.id() };
        placement.push(CardRow::Item(self.dock_radio(
            "edge-dock-side",
            "settings.display.edgeDockSide",
            side,
            &[("left", "settings.edgeDockSide.left"), ("right", "settings.edgeDockSide.right")],
            dock_reset("reset-edge-dock-side", side_reset_value != "right", |this, _, cx| {
                this.settings.edge_dock.choose_side(Side::Right);
                this.edge_dock_changed(cx);
            }),
            |this, value, _, cx| {
                this.settings.edge_dock.choose_side(Side::normalize(Some(value)));
                this.edge_dock_changed(cx);
            },
            cx,
        )));

        // Items & indicators
        let history = settings_item(
            item_title(
                t("settings.edgeDock.quotaHistory"),
                dock_reset("reset-edge-dock-history", d.history_open_mode != "hover", |this, _, cx| {
                    this.settings.edge_dock.history_open_mode = "hover".into();
                    this.edge_dock_changed(cx);
                }),
                cx,
            ),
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
        let items = vec![
            CardRow::Block(self.render_edge_dock_composer(cx)),
            CardRow::Item(history),
            CardRow::Item(self.dock_toggle(
                "edge-dock-warn-colors-switch",
                t("settings.edgeDock.warnColors"),
                d.warn_colors,
                dock_reset("reset-edge-dock-warn-colors", d.warn_colors, |this, _, cx| {
                    this.settings.edge_dock.warn_colors = false;
                    this.edge_dock_changed(cx);
                }),
                |this, _, cx| {
                    this.settings.edge_dock.warn_colors = !this.settings.edge_dock.warn_colors;
                    this.edge_dock_changed(cx);
                },
                cx,
            )),
            CardRow::Item(self.dock_toggle(
                "edge-dock-running-indicator-switch",
                t("settings.edgeDock.runningIndicator"),
                d.running_indicator_enabled,
                dock_reset("reset-edge-dock-running-indicator", !d.running_indicator_enabled, |this, _, cx| {
                    this.settings.edge_dock.running_indicator_enabled = true;
                    this.edge_dock_changed(cx);
                }),
                |this, _, cx| {
                    let s = &mut this.settings.edge_dock;
                    s.running_indicator_enabled = !s.running_indicator_enabled;
                    this.edge_dock_changed(cx);
                },
                cx,
            )),
        ];

        // Size & appearance
        let sizes = [
            ("small", "settings.edgeDock.size.small"),
            ("medium", "settings.edgeDock.size.medium"),
            ("large", "settings.edgeDock.size.large"),
            ("custom", "settings.edgeDock.size.custom"),
        ];
        let mut sizing = vec![CardRow::Item(self.dock_radio(
            "edge-dock-size",
            "settings.edgeDock.size",
            &d.size,
            &sizes,
            dock_reset("reset-edge-dock-size", d.size != "medium", |this, _, cx| {
                this.settings.edge_dock.size = "medium".into();
                this.edge_dock_changed(cx);
            }),
            |this, value, _, cx| {
                this.settings.edge_dock.size = super::geometry::normalize_size(Some(value)).into();
                this.edge_dock_changed(cx);
            },
            cx,
        ))];
        if d.size == "custom" {
            sizing.push(CardRow::Item(self.dock_slider(
                "edge-dock-custom-scale",
                "settings.edgeDock.customScale",
                d.custom_scale,
                dock_reset("reset-edge-dock-custom-scale", d.custom_scale != 1.0, |this, _, cx| {
                    this.settings.edge_dock.custom_scale = 1.0;
                    this.edge_dock_changed(cx);
                }),
                |s, v| s.custom_scale = v,
                cx,
            )));
        }
        let mut bubble_sizes = vec![("inherit", "settings.edgeDock.bubbleSize.inherit")];
        bubble_sizes.extend(sizes);
        sizing.push(CardRow::Item(self.dock_radio(
            "edge-dock-bubble-size",
            "settings.edgeDock.bubbleSize",
            &d.bubble_size,
            &bubble_sizes,
            dock_reset("reset-edge-dock-bubble-size", d.bubble_size != "inherit", |this, _, cx| {
                this.settings.edge_dock.bubble_size = "inherit".into();
                this.edge_dock_changed(cx);
            }),
            |this, value, _, cx| {
                this.settings.edge_dock.bubble_size = super::geometry::normalize_bubble_size(Some(value)).into();
                this.edge_dock_changed(cx);
            },
            cx,
        )));
        if d.bubble_size == "custom" {
            sizing.push(CardRow::Item(self.dock_slider(
                "edge-dock-bubble-custom-scale",
                "settings.edgeDock.bubbleCustomScale",
                d.bubble_custom_scale,
                dock_reset("reset-edge-dock-bubble-custom-scale", d.bubble_custom_scale != 1.0, |this, _, cx| {
                    this.settings.edge_dock.bubble_custom_scale = 1.0;
                    this.edge_dock_changed(cx);
                }),
                |s, v| s.bubble_custom_scale = v,
                cx,
            )));
        }
        sizing.extend(self.dock_appearance_rows(&d, cx));

        vec![
            display_card(t("settings.displayModes.group.placement"), placement),
            display_card(t("settings.displayModes.group.items"), items),
            display_card(t("settings.displayModes.group.sizingAppearance"), sizing),
        ]
    }
}

/// `.settings-slider-item` drag payload.
#[derive(Clone)]
struct ScaleDrag(&'static str);

struct ScaleGhost;
impl Render for ScaleGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

thread_local! {
    /// The sliders' painted bounds.
    static SLIDERS: std::cell::RefCell<std::collections::HashMap<&'static str, Bounds<Pixels>>> =
        std::cell::RefCell::default();
}

/// Slider fraction → scale, stepped like `type="range" min=75 max=150 step=5`.
fn scale_at(fraction: f32) -> f64 {
    let raw = 75.0 + f64::from(fraction.clamp(0.0, 1.0)) * 75.0;
    super::geometry::normalize_custom_scale(Some(&serde_json::json!(raw / 100.0)))
}

impl TokenMonitor {
    /// `#edgeDockCustomScaleRow`: a 75–150% range; saved when released.
    fn dock_slider(
        &self,
        id: &'static str,
        title: &str,
        value: f64,
        reset: Option<(&'static str, OnAct)>,
        set: fn(&mut super::settings::EdgeDockSettings, f64),
        cx: &mut Context<Self>,
    ) -> Div {
        let fraction = ((value - 0.75) / 0.75).clamp(0.0, 1.0) as f32;
        let apply = move |this: &mut TokenMonitor, x: f32, cx: &mut Context<TokenMonitor>| {
            set(&mut this.settings.edge_dock, scale_at(x));
            cx.notify();
        };
        let frac = |b: Bounds<Pixels>, p: gpui_kit::Point<Pixels>| {
            ((p.x - b.left()) / b.size.width.max(px(1.))).clamp(0.0, 1.0)
        };
        let track = div()
            .id(id)
            .test_support()
            .relative()
            .flex_none()
            .w(relative(0.42))
            .h(px(20.))
            .cursor_pointer()
            .child(
                canvas(move |b, _, _| SLIDERS.with(|s| s.borrow_mut().insert(id, b)), |_, _, _, _| {})
                    .absolute()
                    .size_full(),
            )
            .child(div().absolute().left_0().right_0().top(px(9.)).h(px(2.)).rounded_full().bg(linear_gradient(
                90.,
                linear_color_stop(alpha(theme::accent_rgb(), 0.22), 0.),
                linear_color_stop(theme::accent(), 1.),
            )))
            .child(
                div()
                    .absolute()
                    .top(px(3.5))
                    .left(relative(fraction))
                    .ml(px(-6.5 + 13.0 * (0.5 - fraction)))
                    .size(px(13.))
                    .rounded_full()
                    .bg(theme::accent()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                    if let Some(b) = SLIDERS.with(|s| s.borrow().get(id).copied()) {
                        apply(this, frac(b, e.position), cx);
                    }
                }),
            )
            .on_drag(ScaleDrag(id), |_, _, _, cx| cx.new(|_| ScaleGhost))
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<ScaleDrag>, _, cx| {
                if e.drag(cx).0 == id {
                    apply(this, frac(e.bounds, e.event.position), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.edge_dock_changed(cx)))
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.edge_dock_changed(cx)),
            );
        settings_item(
            item_title(t(title), reset, cx),
            div().flex().items_center().gap(px(8.)).w(relative(0.6)).justify_end().child(track).child(
                div()
                    .min_w(px(34.))
                    .text_right()
                    .text_size(theme::ts(10.5))
                    .text_color(theme::muted())
                    .child(format!("{}%", (value * 100.0).round() as i64)),
            ),
            false,
        )
    }

    /// `#edgeDockMoreOptionsGroup`'s rows, flattened into the Size &
    /// appearance card as `collectControlPool` does: glass style (macOS or
    /// Windows) and haptics (macOS).
    fn dock_appearance_rows(&self, d: &super::settings::EdgeDockSettings, cx: &mut Context<Self>) -> Vec<CardRow> {
        let mut rows = Vec::new();
        if cfg!(target_os = "windows") {
            rows.push(CardRow::Item(settings_item(
                item_title(
                    t("settings.edgeDock.macBackdrop"),
                    dock_reset("reset-edge-dock-windows-backdrop", d.windows_backdrop != "inherit", |this, _, cx| {
                        this.settings.edge_dock.windows_backdrop = "inherit".into();
                        this.edge_dock_changed(cx);
                    }),
                    cx,
                ),
                self.render_select(
                    "edge-dock-windows-backdrop-select",
                    &d.windows_backdrop,
                    options(&[
                        ("inherit", "settings.edgeDock.macBackdropInherit"),
                        ("host-backdrop", "settings.appearance.glassEffectSystem"),
                        ("transparent", "settings.appearance.glassEffectTransparent"),
                    ]),
                    |this, value, _, cx| {
                        this.settings.edge_dock.windows_backdrop =
                            super::settings::normalize_windows_backdrop(Some(value)).into();
                        this.edge_dock_changed(cx);
                    },
                    cx,
                ),
                false,
            )));
        }
        if cfg!(target_os = "macos") {
            rows.push(CardRow::Item(settings_item(
                item_title(
                    t("settings.edgeDock.macBackdrop"),
                    dock_reset("reset-edge-dock-mac-backdrop", d.mac_backdrop != "inherit", |this, _, cx| {
                        this.settings.edge_dock.mac_backdrop = "inherit".into();
                        this.edge_dock_changed(cx);
                    }),
                    cx,
                ),
                self.render_select(
                    "edge-dock-mac-backdrop-select",
                    crate::native::glass::visible_style_choice(
                        &d.mac_backdrop,
                        crate::native::glass::liquid_glass_supported(),
                    ),
                    options(&[
                        ("inherit", "settings.edgeDock.macBackdropInherit"),
                        ("vibrancy", "settings.appearance.macBackdropVibrancy"),
                        ("liquid-glass", "settings.appearance.macBackdropLiquidGlass"),
                        ("liquid-glass-clear", "settings.appearance.macBackdropLiquidGlassClear"),
                        ("transparent", "settings.appearance.glassEffectTransparent"),
                    ])
                    .into_iter()
                    .filter(|o| {
                        crate::native::glass::liquid_glass_supported()
                            || !crate::native::glass::is_liquid_glass_backdrop(&o.value)
                    })
                    .collect(),
                    |this, value, _, cx| {
                        this.settings.edge_dock.mac_backdrop =
                            super::settings::normalize_mac_backdrop(Some(value)).into();
                        this.edge_dock_changed(cx);
                    },
                    cx,
                ),
                false,
            )));
            rows.push(CardRow::Item(self.dock_toggle(
                "edge-dock-haptic-switch",
                t("settings.edgeDock.haptic"),
                d.haptic,
                dock_reset("reset-edge-dock-haptic", !d.haptic, |this, _, cx| {
                    this.settings.edge_dock.haptic = true;
                    this.edge_dock_changed(cx);
                }),
                |this, _, cx| {
                    this.settings.edge_dock.haptic = !this.settings.edge_dock.haptic;
                    this.edge_dock_changed(cx);
                },
                cx,
            )));
        }
        rows
    }
}
