//! Settings → Window → presence group: the `#edgeDockFeature` block (upstream
//! `index.html` + `syncPresenceControls` in `app.js`), with the item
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

fn options(values: &[(&str, &str)]) -> Vec<SelectOption> {
    values.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect()
}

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
        if d.size == "custom" {
            body = body.child(self.dock_slider(
                "edge-dock-custom-scale",
                "settings.edgeDock.customScale",
                d.custom_scale,
                |s, v| s.custom_scale = v,
                cx,
            ));
        }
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
        if d.bubble_size == "custom" {
            body = body.child(self.dock_slider(
                "edge-dock-bubble-custom-scale",
                "settings.edgeDock.bubbleCustomScale",
                d.bubble_custom_scale,
                |s, v| s.bubble_custom_scale = v,
                cx,
            ));
        }
        body = body.child(self.dock_more_options(&d, cx));
        // `#edgeDockComposerRow`
        body = body.child(self.render_edge_dock_composer(cx));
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
    /// The sliders' painted bounds, and whether "More options" is open.
    static SLIDERS: std::cell::RefCell<(std::collections::HashMap<&'static str, Bounds<Pixels>>, bool)> =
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
                canvas(move |b, _, _| SLIDERS.with(|s| s.borrow_mut().0.insert(id, b)), |_, _, _, _| {})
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
                    if let Some(b) = SLIDERS.with(|s| s.borrow().0.get(id).copied()) {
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
            item_title(t(title), None, cx),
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

    /// `#edgeDockMoreOptionsGroup`: glass style and haptics.
    fn dock_more_options(&self, d: &super::settings::EdgeDockSettings, cx: &mut Context<Self>) -> Div {
        let open = SLIDERS.with(|s| s.borrow().1);
        let toggle = div()
            .id("edge-dock-more-options")
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .py(px(6.))
            .cursor_pointer()
            .text_color(theme::text())
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                SLIDERS.with(|s| {
                    let mut s = s.borrow_mut();
                    s.1 = !s.1;
                });
                cx.notify();
            }))
            .child(t("settings.edgeDock.moreOptions"))
            .child(
                svg()
                    .path(crate::assets::ui_icon("actions", "chevron-down"))
                    .size(px(12.))
                    .text_color(theme::muted())
                    .when(open, |el| el.with_transformation(Transformation::rotate(radians(std::f32::consts::PI)))),
            );
        let mut group = div().flex().flex_col().child(toggle);
        if !open {
            return group;
        }
        if cfg!(target_os = "macos") {
            group = group.child(settings_item(
                item_title(t("settings.edgeDock.macBackdrop"), None, cx),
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
            ));
            group = group.child(self.dock_toggle(
                "edge-dock-haptic-switch",
                t("settings.edgeDock.haptic"),
                d.haptic,
                |this, _, cx| {
                    this.settings.edge_dock.haptic = !this.settings.edge_dock.haptic;
                    this.edge_dock_changed(cx);
                },
                cx,
            ));
        } else if cfg!(target_os = "windows") {
            group = group.child(settings_item(
                item_title(t("settings.edgeDock.macBackdrop"), None, cx),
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
            ));
        }
        group
    }
}
