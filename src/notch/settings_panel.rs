//! Settings → Window → presence group: the `#notchFeature` block (upstream
//! `index.html` + `syncPresenceControls` / `notch/pageSettings.js` in
//! `app.js`). The limits item composer (`notchItemsComposer`), the custom
//! summary composer and chip drag-reordering are not ported.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::settings::{self as ns, NOTCH_BUILTIN_PAGES, NotchSettings};
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{
    OnAct, OnPick, SelectOption, inline_options, item_desc, item_title, note, settings_item, switch,
};
use crate::theme::{self, alpha};

fn options(values: &[(&str, &str)]) -> Vec<SelectOption> {
    values.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect()
}

/// The notch tab icons (`BUILTIN_ICONS`).
fn page_icon(page: &str) -> &'static str {
    match page {
        "limits" => "limits",
        "sessions" => "session",
        "breakdown" => "model",
        _ => "home",
    }
}

#[derive(Clone)]
struct SliderDrag(&'static str);

struct SliderGhost;
impl Render for SliderGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

thread_local! {
    /// Slider bounds by id, and whether "More options" is open.
    static NOTCH_UI: std::cell::RefCell<(std::collections::HashMap<&'static str, Bounds<Pixels>>, bool)> =
        std::cell::RefCell::default();
}

/// A `type="range"` slider's stepped value.
#[derive(Clone, Copy)]
struct Range {
    min: f64,
    max: f64,
    step: f64,
}

impl Range {
    fn at(self, fraction: f32) -> f64 {
        let raw = self.min + f64::from(fraction.clamp(0.0, 1.0)) * (self.max - self.min);
        ((raw / self.step).round() * self.step).clamp(self.min, self.max)
    }
    fn fraction(self, value: f64) -> f32 {
        ((value - self.min) / (self.max - self.min)).clamp(0.0, 1.0) as f32
    }
}

impl TokenMonitor {
    /// Persist and push a notch setting (the notch observes this entity).
    fn notch_changed(&mut self, cx: &mut Context<Self>) {
        self.save_settings();
        cx.notify();
    }

    fn notch_toggle(&self, id: &'static str, title: SharedString, on: bool, act: OnAct, cx: &mut Context<Self>) -> Div {
        settings_item(
            div().child(title),
            switch(id, on, false).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| act(this, window, cx))),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn notch_radio(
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

    /// `.settings-slider-item`: saved when released.
    #[allow(clippy::too_many_arguments)]
    fn notch_slider(
        &self,
        id: &'static str,
        title: &str,
        value: f64,
        range: Range,
        label: String,
        reset: Option<(&'static str, OnAct)>,
        set: fn(&mut NotchSettings, f64),
        cx: &mut Context<Self>,
    ) -> Div {
        let fraction = range.fraction(value);
        let apply = move |this: &mut TokenMonitor, x: f32, cx: &mut Context<TokenMonitor>| {
            set(&mut this.settings.notch, range.at(x));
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
                canvas(move |b, _, _| NOTCH_UI.with(|s| s.borrow_mut().0.insert(id, b)), |_, _, _, _| {})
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
                    if let Some(b) = NOTCH_UI.with(|s| s.borrow().0.get(id).copied()) {
                        apply(this, frac(b, e.position), cx);
                    }
                }),
            )
            .on_drag(SliderDrag(id), |_, _, _, cx| cx.new(|_| SliderGhost))
            .on_drag_move(cx.listener(move |this, e: &DragMoveEvent<SliderDrag>, _, cx| {
                if e.drag(cx).0 == id {
                    apply(this, frac(e.bounds, e.event.position), cx);
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.notch_changed(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _: &MouseUpEvent, _, cx| this.notch_changed(cx)));
        settings_item(
            item_title(t(title), reset, cx),
            div().flex().items_center().gap(px(8.)).w(relative(0.6)).justify_end().child(track).child(
                div().min_w(px(34.)).text_right().text_size(theme::ts(10.5)).text_color(theme::muted()).child(label),
            ),
            false,
        )
    }

    /// `#notchFeature`; `None` where the notch is unsupported (not macOS).
    pub(crate) fn render_notch_feature(&mut self, cx: &mut Context<Self>) -> Option<Div> {
        if !ns::notch_supported() {
            return None;
        }
        let n = self.settings.notch.clone();
        let feature = div().flex().flex_col().child(self.notch_toggle(
            "notch-switch",
            t("settings.notch.title"),
            n.enabled,
            |this, _, cx| {
                this.settings.notch.enabled = !this.settings.notch.enabled;
                this.notch_changed(cx);
            },
            cx,
        ));
        if !n.enabled {
            return Some(feature);
        }
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pl(px(12.))
            .border_l_1()
            .border_color(alpha(theme::line_rgb(), 0.14))
            .child(note(t("settings.notch.note")))
            .child(self.notch_radio(
                "notch-hover-action",
                "settings.notch.hoverAction",
                &n.hover_action,
                &[("peek", "settings.notch.hoverAction.peek"), ("open", "settings.notch.hoverAction.open")],
                (n.hover_action != "peek").then_some((
                    "reset-notch-hover-action",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.hover_action = "peek".into();
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                |this, value, _, cx| {
                    this.settings.notch.hover_action = ns::normalize_hover_action(Some(value)).into();
                    this.notch_changed(cx);
                },
                cx,
            ));
        // `#notchHoverDelayRow`: only while hovering opens.
        if n.hover_action == "open" {
            body = body.child(self.notch_slider(
                "notch-hover-delay",
                "settings.notch.hoverDelay",
                n.hover_delay as f64,
                Range { min: 0.0, max: 600.0, step: 100.0 },
                format!("{} ms", n.hover_delay),
                (n.hover_delay != 0).then_some((
                    "reset-notch-hover-delay",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.hover_delay = 0;
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                |s, v| s.hover_delay = v as u64,
                cx,
            ));
        }
        body = body.child(self.notch_radio(
            "notch-shape",
            "settings.notch.shape",
            &n.shape,
            &[
                ("auto", "settings.notch.shape.auto"),
                ("notch", "settings.notch.shape.notch"),
                ("pill", "settings.notch.shape.pill"),
            ],
            (n.shape != "auto").then_some((
                "reset-notch-shape",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.notch.shape = "auto".into();
                    this.notch_changed(cx);
                }) as OnAct,
            )),
            |this, value, _, cx| {
                this.settings.notch.shape = ns::normalize_shape(Some(value)).into();
                this.notch_changed(cx);
            },
            cx,
        ));
        body = body.child(self.notch_radio(
            "notch-size",
            "settings.edgeDock.size",
            &n.size,
            &[
                ("small", "settings.edgeDock.size.small"),
                ("medium", "settings.edgeDock.size.medium"),
                ("large", "settings.edgeDock.size.large"),
                ("custom", "settings.edgeDock.size.custom"),
            ],
            (n.size != "medium").then_some((
                "reset-notch-size",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.settings.notch.size = "medium".into();
                    this.notch_changed(cx);
                }) as OnAct,
            )),
            |this, value, _, cx| {
                this.settings.notch.size = crate::edge_dock::geometry::normalize_size(Some(value)).into();
                this.notch_changed(cx);
            },
            cx,
        ));
        if n.size == "custom" {
            body = body.child(self.notch_slider(
                "notch-custom-scale",
                "settings.edgeDock.customScale",
                n.custom_scale,
                Range { min: 0.75, max: 1.5, step: 0.05 },
                format!("{}%", (n.custom_scale * 100.0).round() as i64),
                None,
                |s, v| s.custom_scale = crate::edge_dock::geometry::normalize_custom_scale(Some(&serde_json::json!(v))),
                cx,
            ));
        }
        body = body
            .child(self.notch_pages(&n, cx))
            .child(self.notch_more_options(&n, cx))
            // `#notchItemsComposer`
            .child(self.render_notch_items_composer(cx));
        Some(feature.child(body))
    }

    /// `.notch-page-settings`: page chips (click to show or hide) and the
    /// order reset.
    fn notch_pages(&self, n: &NotchSettings, cx: &mut Context<Self>) -> Div {
        let pages = ns::order_pages(&NOTCH_BUILTIN_PAGES.map(String::from), &n.page_order);
        let custom_order = !n.page_order.is_empty();
        let heading = div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(8.))
            .pt(px(6.))
            .text_size(theme::ts(11.))
            .text_color(theme::muted())
            .child(t("settings.notch.pages"))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().text_size(theme::ts(10.)).child(t("settings.notch.pagesHint")))
                    .when(custom_order, |el| {
                        el.child(
                            div()
                                .id("reset-notch-page-order")
                                .test_support()
                                .cursor_pointer()
                                .text_color(theme::accent())
                                .child(t("settings.edgeDock.reset"))
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.settings.notch.page_order.clear();
                                    this.notch_changed(cx);
                                })),
                        )
                    }),
            );
        let chips = div().flex().flex_wrap().gap(px(6.)).children(pages.into_iter().map(|page| {
            let checked = n.builtin_pages.contains(&page);
            let id = page.clone();
            div()
                .id(SharedString::from(format!("notch-page-chip-{page}")))
                .test_support()
                .flex()
                .items_center()
                .gap(px(5.))
                .px(px(9.))
                .py(px(4.))
                .rounded_full()
                .border_1()
                .cursor_pointer()
                .text_size(theme::ts(11.))
                .map(|el| {
                    if checked {
                        el.border_color(alpha(theme::accent_rgb(), 0.5))
                            .bg(alpha(theme::accent_rgb(), 0.14))
                            .text_color(theme::text())
                    } else {
                        el.border_color(theme::line()).text_color(theme::muted())
                    }
                })
                .child(
                    svg()
                        .path(crate::assets::ui_icon("views", page_icon(&page)))
                        .size(px(12.))
                        .text_color(if checked { theme::text() } else { theme::muted() }),
                )
                .child(t(&format!("notch.tab.{page}")))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let chosen = &mut this.settings.notch.builtin_pages;
                    if chosen.contains(&id) {
                        chosen.retain(|p| *p != id);
                    } else {
                        chosen.push(id.clone());
                    }
                    let list = serde_json::json!(chosen.clone());
                    *chosen = ns::normalize_builtin_pages(Some(&list));
                    this.notch_changed(cx);
                }))
        }));
        div().flex().flex_col().gap(px(6.)).child(heading).child(chips).child(note(t("settings.notch.pagesNote")))
    }

    /// `#notchMoreOptionsGroup`
    fn notch_more_options(&mut self, n: &NotchSettings, cx: &mut Context<Self>) -> Div {
        let open = NOTCH_UI.with(|s| s.borrow().1);
        let toggle = div()
            .id("notch-more-options")
            .test_support()
            .flex()
            .items_center()
            .justify_between()
            .py(px(6.))
            .cursor_pointer()
            .text_color(theme::text())
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                NOTCH_UI.with(|s| {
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
        group = group.child(settings_item(
            item_title(t("settings.edgeDock.macBackdrop"), None, cx),
            self.render_select(
                "notch-style-select",
                crate::native::glass::visible_style_choice(&n.style, crate::native::glass::liquid_glass_supported()),
                options(&[
                    ("inherit", "settings.edgeDock.macBackdropInherit"),
                    ("black", "settings.notch.black"),
                    ("vibrancy", "settings.appearance.macBackdropVibrancy"),
                    ("liquid-glass", "settings.appearance.macBackdropLiquidGlass"),
                    ("liquid-glass-clear", "settings.appearance.macBackdropLiquidGlassClear"),
                ])
                .into_iter()
                .filter(|o| {
                    crate::native::glass::liquid_glass_supported()
                        || !crate::native::glass::is_liquid_glass_backdrop(&o.value)
                })
                .collect(),
                |this, value, _, cx| {
                    this.settings.notch.style = ns::normalize_style(Some(value)).into();
                    this.notch_changed(cx);
                },
                cx,
            ),
            false,
        ));
        type Flag = fn(&mut NotchSettings) -> &mut bool;
        let flags: [(&'static str, &str, Option<&str>, bool, Flag); 7] = [
            ("notch-progressive-blur-switch", "settings.notch.progressiveBlur", None, n.progressive_blur, |s| {
                &mut s.progressive_blur
            }),
            (
                "notch-summary-switch",
                "settings.notch.showSummary",
                Some("settings.notch.showSummaryNote"),
                n.summary_enabled,
                |s| &mut s.summary_enabled,
            ),
            (
                "notch-hide-summary-full-screen-switch",
                "settings.notch.hideSummaryInFullScreen",
                Some("settings.notch.hideSummaryInFullScreenNote"),
                n.hide_summary_in_full_screen,
                |s| &mut s.hide_summary_in_full_screen,
            ),
            ("notch-running-indicator-switch", "settings.notch.iconRings", None, n.running_indicator_enabled, |s| {
                &mut s.running_indicator_enabled
            }),
            ("notch-warn-colors-switch", "settings.notch.warnColors", None, n.warn_colors, |s| &mut s.warn_colors),
            ("notch-haptic-switch", "settings.edgeDock.haptic", None, n.haptic, |s| &mut s.haptic),
            (
                "notch-swipe-gestures-switch",
                "settings.notch.swipeGestures",
                Some("settings.notch.swipeGesturesNote"),
                n.swipe_gestures,
                |s| &mut s.swipe_gestures,
            ),
        ];
        for (id, title, desc, on, flag) in flags {
            group = group.child(settings_item(
                div().child(t(title)),
                switch(id, on, false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    let value = flag(&mut this.settings.notch);
                    *value = !*value;
                    this.notch_changed(cx);
                })),
                false,
            ));
            if let Some(desc) = desc {
                group = group.child(item_desc(t(desc)));
            }
        }
        let modes = vec![
            SelectOption::new("sessions", t("settings.notch.summaryMode.sessions"))
                .described(t("settings.notch.summaryMode.sessionsNote")),
            SelectOption::new("auto", t("settings.notch.summaryMode.auto"))
                .described(t("settings.notch.summaryModeNote")),
            SelectOption::new("tray", t("settings.notch.summaryMode.tray"))
                .described(t("settings.notch.summaryMode.trayNote")),
            SelectOption::new("custom", t("settings.notch.summaryMode.custom"))
                .described(t("settings.notch.summaryMode.customNote")),
        ];
        let group = group.child(settings_item(
            item_title(t("settings.notch.summaryMode"), None, cx),
            self.render_select(
                "notch-summary-mode-select",
                &n.summary_mode,
                modes,
                |this, value, _, cx| {
                    this.settings.notch.summary_mode = ns::normalize_summary_mode(Some(value)).into();
                    this.notch_changed(cx);
                },
                cx,
            ),
            false,
        ));
        // `#notchComposerDetails`: the custom summary's composer.
        if n.summary_mode == "custom" {
            let composer = self.render_tray_composer(crate::settings_panel::tray_composer::Surface::Notch, cx);
            return group.child(composer);
        }
        group
    }
}
