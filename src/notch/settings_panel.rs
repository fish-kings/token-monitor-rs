//! Settings → Window → Notch page: the `#notchFeature` rows (upstream
//! `index.html` + `syncPresenceControls` / `notch/pageSettings.js` in
//! `app.js`) regrouped into the cards `displaySettings.js` builds, with each
//! row's `data-reset-setting` button and the page chips' drag and
//! Option+arrow reordering.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::settings::{self as ns, NOTCH_BUILTIN_PAGES, NotchSettings};
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{
    OnAct, OnPick, SelectOption, inline_options, item_desc, item_title, note, settings_item, switch,
};
use crate::settings_panel::window::{CardRow, display_card};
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
    /// Slider bounds by id.
    static NOTCH_UI: std::cell::RefCell<std::collections::HashMap<&'static str, Bounds<Pixels>>> =
        std::cell::RefCell::default();
    /// Each page chip's focus (the keyboard reorder needs a focused chip).
    static NOTCH_FOCUS: std::cell::RefCell<std::collections::HashMap<String, FocusHandle>> =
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
        let mut control = inline_options(id, value, options(values), pick, cx);
        // `.inline-options.is-wrapping`: options wrap rather than clip.
        if ["notch-size"].contains(&id) {
            control = control.flex_wrap().flex_shrink(1.).min_w_0().max_w(relative(0.72)).justify_end();
        }
        settings_item(item_title(t(title), reset, cx), control, false)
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
                canvas(move |b, _, _| NOTCH_UI.with(|s| s.borrow_mut().insert(id, b)), |_, _, _, _| {})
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
                    if let Some(b) = NOTCH_UI.with(|s| s.borrow().get(id).copied()) {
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

    /// `#notchInput`, now the Notch page's hero switch.
    pub(crate) fn toggle_notch(&mut self, cx: &mut Context<Self>) {
        self.settings.notch.enabled = !self.settings.notch.enabled;
        self.notch_changed(cx);
    }

    /// The Notch tile's active summary (`activeSummary('notch')`).
    pub(crate) fn notch_summary(&self) -> String {
        let n = &self.settings.notch;
        let hover = if n.hover_action == "open" { "trayMenu.notchHoverOpen" } else { "trayMenu.notchHoverPeek" };
        let mut parts = vec![t(hover).to_string()];
        if n.summary_enabled {
            parts.push(t(&format!("settings.notch.summaryMode.{}", n.summary_mode)).to_string());
        }
        parts.join(" · ")
    }

    /// A notch switch row with its `data-reset-setting` button.
    #[allow(clippy::too_many_arguments)]
    fn notch_flag(
        &self,
        id: &'static str,
        reset_id: &'static str,
        title: &str,
        desc: Option<&str>,
        on: bool,
        default: bool,
        flag: Flag,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = div().flex().items_center().gap(px(2.)).min_w_0().child(div().min_w_0().child(t(title))).when(
            on != default,
            |el| {
                el.child(reset_button(reset_id).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    crate::settings_panel::controls::run_reset(this, window, cx, |this, _, cx| {
                        *flag(&mut this.settings.notch) = default;
                        this.notch_changed(cx);
                    })
                })))
            },
        );
        settings_item(
            title,
            switch(id, on, false).on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let value = flag(&mut this.settings.notch);
                *value = !*value;
                this.notch_changed(cx);
            })),
            false,
        )
        .when_some(desc, |el, desc| el.child(item_desc(t(desc))))
    }

    /// The Notch page's cards (`displaySettings.js` `SURFACES.notch.cards`):
    /// interaction & collapsed summary (its summary rows in a subblock that
    /// hides with "Show collapsed summary"), pages & quotas, appearance &
    /// gestures. Empty where the notch is unsupported (not macOS).
    pub(crate) fn render_notch_cards(&mut self, cx: &mut Context<Self>) -> Vec<Div> {
        if !ns::notch_supported() {
            return Vec::new();
        }
        let n = self.settings.notch.clone();
        // Interaction & collapsed summary
        let mut summary = vec![CardRow::Item(self.notch_radio(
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
        ))];
        // `#notchHoverDelayRow`: only while hovering opens. Its own reset
        // (`#resetNotchHoverDelayButton`, `settings.notch.resetHoverDelay`)
        // shows away from the 0 ms default; the value reads `0.3 s`.
        if n.hover_action == "open" {
            summary.push(CardRow::Item(self.notch_slider(
                "notch-hover-delay",
                "settings.notch.hoverDelay",
                n.hover_delay as f64,
                Range { min: 0.0, max: 600.0, step: 100.0 },
                format!("{:.1} s", n.hover_delay as f64 / 1000.0),
                (n.hover_delay != 0).then_some((
                    "reset-notch-hover-delay",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.hover_delay = 0;
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                |s, v| s.hover_delay = v as u64,
                cx,
            )));
        }
        summary.push(CardRow::Item(self.notch_flag(
            "notch-summary-switch",
            "reset-notch-summary",
            "settings.notch.showSummary",
            Some("settings.notch.showSummaryNote"),
            n.summary_enabled,
            true,
            |s| &mut s.summary_enabled,
            cx,
        )));
        if n.summary_enabled {
            let mut sub = vec![CardRow::Item(self.notch_summary_mode_row(&n, cx))];
            // `#notchComposerDetails`: the custom summary's composer.
            if n.summary_mode == "custom" {
                let composer = self.render_tray_composer(crate::settings_panel::tray_composer::Surface::Notch, cx);
                sub.push(CardRow::Block(div().child(composer)));
            }
            sub.push(CardRow::Item(self.notch_flag(
                "notch-hide-summary-full-screen-switch",
                "reset-notch-hide-summary-full-screen",
                "settings.notch.hideSummaryInFullScreen",
                Some("settings.notch.hideSummaryInFullScreenNote"),
                n.hide_summary_in_full_screen,
                true,
                |s| &mut s.hide_summary_in_full_screen,
                cx,
            )));
            summary.push(CardRow::Sub(sub));
        }

        // Pages & quotas
        let mut content = vec![
            CardRow::Block(self.notch_pages(&n, cx)),
            // `#notchItemsComposer`
            CardRow::Block(self.render_notch_items_composer(cx)),
        ];
        // `#notchRunningIndicatorRow`: hidden while the notch reports no
        // icon rings (`notchCapabilities.rings === false`).
        if notch_rings_capability() != Some(false) {
            content.push(CardRow::Item(self.notch_flag(
                "notch-running-indicator-switch",
                "reset-notch-running-indicator",
                "settings.notch.iconRings",
                None,
                n.running_indicator_enabled,
                false,
                |s| &mut s.running_indicator_enabled,
                cx,
            )));
        }
        content.push(CardRow::Item(self.notch_flag(
            "notch-warn-colors-switch",
            "reset-notch-warn-colors",
            "settings.notch.warnColors",
            None,
            n.warn_colors,
            false,
            |s| &mut s.warn_colors,
            cx,
        )));

        // Appearance & gestures
        let mut appearance = vec![
            CardRow::Item(self.notch_radio(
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
            )),
            CardRow::Item(self.notch_radio(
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
            )),
        ];
        if n.size == "custom" {
            appearance.push(CardRow::Item(self.notch_slider(
                "notch-custom-scale",
                "settings.edgeDock.customScale",
                n.custom_scale,
                Range { min: 0.75, max: 1.5, step: 0.05 },
                format!("{}%", (n.custom_scale * 100.0).round() as i64),
                (n.custom_scale != 1.0).then_some((
                    "reset-notch-custom-scale",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.custom_scale = 1.0;
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                |s, v| s.custom_scale = crate::edge_dock::geometry::normalize_custom_scale(Some(&serde_json::json!(v))),
                cx,
            )));
        }
        appearance.push(CardRow::Item(self.notch_style_row(&n, cx)));
        appearance.push(CardRow::Item(self.notch_flag(
            "notch-progressive-blur-switch",
            "reset-notch-progressive-blur",
            "settings.notch.progressiveBlur",
            None,
            n.progressive_blur,
            true,
            |s| &mut s.progressive_blur,
            cx,
        )));
        appearance.push(CardRow::Item(self.notch_flag(
            "notch-swipe-gestures-switch",
            "reset-notch-swipe-gestures",
            "settings.notch.swipeGestures",
            Some("settings.notch.swipeGesturesNote"),
            n.swipe_gestures,
            true,
            |s| &mut s.swipe_gestures,
            cx,
        )));
        appearance.push(CardRow::Item(self.notch_flag(
            "notch-haptic-switch",
            "reset-notch-haptic",
            "settings.edgeDock.haptic",
            None,
            n.haptic,
            true,
            |s| &mut s.haptic,
            cx,
        )));

        vec![
            display_card(t("settings.displayModes.group.notchSummary"), summary),
            display_card(t("settings.displayModes.group.notchContent"), content),
            display_card(t("settings.displayModes.group.notchAppearance"), appearance),
        ]
    }

    /// `notchPageSettings.entries(...)` ids, in display order.
    fn notch_page_ids(n: &NotchSettings) -> Vec<String> {
        let preferred = if n.page_order.is_empty() {
            NOTCH_BUILTIN_PAGES
                .iter()
                .map(|p| p.to_string())
                .chain(n.plugin_pages.iter().map(|r| format!("plugin:{r}")))
                .collect()
        } else {
            n.page_order.clone()
        };
        ns::order_pages(&NOTCH_BUILTIN_PAGES.map(String::from), &preferred)
    }

    /// `persistOrder`: `mergeNotchPageOrder(previous, displayed)`.
    fn persist_notch_page_order(&mut self, order: Vec<String>, cx: &mut Context<Self>) {
        let merged = merge_page_order(&self.settings.notch.page_order, &order);
        self.settings.notch.page_order = ns::normalize_page_order(Some(&serde_json::json!(merged)));
        self.notch_changed(cx);
    }

    /// `.notch-page-settings`: page chips (click to show or hide, drag or
    /// Option+arrow / Home / End to reorder) and the order reset.
    fn notch_pages(&self, n: &NotchSettings, cx: &mut Context<Self>) -> Div {
        let pages = Self::notch_page_ids(n);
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
        let count = pages.len();
        let chips =
            div().flex().flex_wrap().gap(px(6.)).children(pages.into_iter().enumerate().map(|(index, page)| {
                let checked = n.builtin_pages.contains(&page);
                let id = page.clone();
                let focus = NOTCH_FOCUS
                    .with(|f| f.borrow_mut().entry(page.clone()).or_insert_with(|| cx.focus_handle()).clone());
                let label = t(&format!("notch.tab.{page}"));
                let (key_page, drag_page) = (page.clone(), page.clone());
                div()
                    .id(SharedString::from(format!("notch-page-chip-{page}")))
                    .test_support()
                    .track_focus(&focus)
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_h(px(28.))
                    .pl(px(8.))
                    .pr(px(10.))
                    .rounded_full()
                    .border_1()
                    .cursor_pointer()
                    .text_size(theme::ts(11.))
                    .map(|el| {
                        if checked {
                            el.border_color(alpha(theme::accent_rgb(), 0.58))
                                .bg(alpha(theme::accent_rgb(), 0.1))
                                .text_color(theme::text())
                        } else {
                            el.border_color(theme::line())
                                .text_color(theme::muted())
                                .hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
                        }
                    })
                    .focus_visible(|s| s.border_color(theme::accent()))
                    .child(
                        svg()
                            .path(crate::assets::ui_icon("views", page_icon(&page)))
                            .size(px(14.))
                            .flex_none()
                            .text_color(if checked { theme::accent() } else { theme::muted() })
                            .when(!checked, |el| el.opacity(0.55)),
                    )
                    .child(div().truncate().child(label.clone()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(focus) = NOTCH_FOCUS.with(|f| f.borrow().get(&id).cloned()) {
                            window.focus(&focus, cx);
                        }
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
                    // The chip's keydown: Option+Left/Right moves one place,
                    // Option+Home/End to either end.
                    .on_key_down(cx.listener(move |this, event: &KeyDownEvent, _, cx| {
                        if !event.keystroke.modifiers.alt {
                            return;
                        }
                        let mut ids = Self::notch_page_ids(&this.settings.notch);
                        let Some(index) = ids.iter().position(|p| *p == key_page) else { return };
                        let target = match event.keystroke.key.as_str() {
                            "home" => 0,
                            "end" => ids.len() - 1,
                            "left" => index.saturating_sub(1),
                            "right" => (index + 1).min(ids.len() - 1),
                            _ => return,
                        };
                        cx.stop_propagation();
                        if target == index {
                            return;
                        }
                        let moved = ids.remove(index);
                        ids.insert(target, moved);
                        this.persist_notch_page_order(ids, cx);
                    }))
                    .when(count > 1, |el| {
                        el.on_drag(DraggedChip { page: drag_page, label }, |chip, _, _, cx| cx.new(|_| chip.clone()))
                            .drag_over::<DraggedChip>(|s, _, _, _| s.border_color(alpha(theme::accent_rgb(), 0.62)))
                            .on_drop(cx.listener(move |this, dragged: &DraggedChip, _, cx| {
                                let mut ids = Self::notch_page_ids(&this.settings.notch);
                                let Some(from) = ids.iter().position(|p| *p == dragged.page) else { return };
                                let moved = ids.remove(from);
                                ids.insert(index.min(ids.len()), moved);
                                this.persist_notch_page_order(ids, cx);
                            }))
                    })
            }));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(4.))
            .child(heading)
            .child(chips)
            .child(note(t("settings.notch.pagesNote")))
    }

    /// `#notchStyleInput`
    fn notch_style_row(&mut self, n: &NotchSettings, cx: &mut Context<Self>) -> Div {
        settings_item(
            item_title(
                t("settings.edgeDock.macBackdrop"),
                (n.style != "inherit").then_some((
                    "reset-notch-style",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.style = "inherit".into();
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                cx,
            ),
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
        )
    }

    /// `#notchSummaryModeInput`
    fn notch_summary_mode_row(&mut self, n: &NotchSettings, cx: &mut Context<Self>) -> Div {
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
        settings_item(
            item_title(
                t("settings.notch.summaryMode"),
                (n.summary_mode != "sessions").then_some((
                    "reset-notch-summary-mode",
                    (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                        this.settings.notch.summary_mode = "sessions".into();
                        this.notch_changed(cx);
                    }) as OnAct,
                )),
                cx,
            ),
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
        )
    }
}

/// `mergeNotchPageOrder(previous, displayed)`: the displayed ids take the
/// slots they held before; entries not on screen (plugin pages) keep theirs.
fn merge_page_order(previous: &[String], displayed: &[String]) -> Vec<String> {
    const MAX_NOTCH_PAGES: usize = 1024;
    let desired = ns::normalize_page_order(Some(&serde_json::json!(displayed)));
    let mut spare = (MAX_NOTCH_PAGES + NOTCH_BUILTIN_PAGES.len()).saturating_sub(desired.len()) as i64;
    let retained: Vec<String> = ns::normalize_page_order(Some(&serde_json::json!(previous)))
        .into_iter()
        .filter(|id| {
            desired.contains(id) || {
                spare -= 1;
                spare >= 0
            }
        })
        .collect();
    let mut index = 0;
    let mut out: Vec<String> = retained
        .into_iter()
        .map(|id| {
            if desired.contains(&id) {
                index += 1;
                desired[index - 1].clone()
            } else {
                id
            }
        })
        .collect();
    out.extend(desired[index..].iter().cloned());
    out
}

/// `notchCapabilities.rings`: 0 unknown, 1 rings, 2 none.
static NOTCH_RINGS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// `publishCapabilities(current)`: the notch draws icon rings only without
/// a camera gap (`geometry.gapWidth === 0`). The notch controller reports
/// it whenever its layout is computed.
pub(crate) fn set_notch_rings_capability(rings: bool) {
    NOTCH_RINGS.store(if rings { 1 } else { 2 }, std::sync::atomic::Ordering::Relaxed);
}

fn notch_rings_capability() -> Option<bool> {
    match NOTCH_RINGS.load(std::sync::atomic::Ordering::Relaxed) {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

/// A dragged page chip.
#[derive(Clone)]
struct DraggedChip {
    page: String,
    label: SharedString,
}

impl Render for DraggedChip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(10.))
            .py(px(5.))
            .rounded_full()
            .border_1()
            .border_color(alpha(theme::accent_rgb(), 0.58))
            .bg(alpha(theme::accent_rgb(), 0.1))
            .text_size(theme::ts(11.))
            .text_color(theme::text())
            .child(self.label.clone())
    }
}

type Flag = fn(&mut NotchSettings) -> &mut bool;

/// `.settings-reset-button` (same look as `controls::item_title`'s).
fn reset_button(id: &'static str) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(20.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .cursor_pointer()
        .text_color(theme::muted())
        .hover(|s| s.text_color(theme::text()))
        .child(svg().path(crate::assets::ui_icon("actions", "undo-2")).size(px(10.)).text_color(theme::muted()))
}

#[cfg(test)]
mod tests {
    use super::merge_page_order;

    #[::core::prelude::v1::test]
    fn page_order_merge_keeps_off_screen_slots() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let previous = s(&["limits", "plugin:acme/view", "home", "sessions", "breakdown"]);
        let displayed = s(&["home", "limits", "sessions", "breakdown"]);
        assert_eq!(
            merge_page_order(&previous, &displayed),
            s(&["home", "plugin:acme/view", "limits", "sessions", "breakdown"])
        );
        assert_eq!(merge_page_order(&[], &displayed), displayed);
    }
}
