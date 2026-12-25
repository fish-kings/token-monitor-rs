//! Appearance section of the settings panel (upstream
//! `#appearanceSettingsDetails` in `index.html`; behaviour from
//! `renderThemePresetChips`, `renderThemeColorGrid`, the theme code handlers,
//! `appearanceColorPicker.js` and the glass/text/font controls in `app.js`).
//!
//! The section keeps its transient UI state (open accordions, the open
//! dropdown, the colour picker, text fields) in a thread-local: the app has
//! a single window and the section is rendered without a `Window`.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui_kit::base::ObservedElement;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::*;
use gpui_kit::*;
use tm_core::theme_presets::{self as presets, FontRole, Hsv, PaletteSlot, ThemeCodeError};

use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::t;
use crate::settings::appearance::{AppearanceSettings, applied_scheme};
use crate::settings_panel::controls::SelectOption;
use crate::theme::{self, alpha, ts};
use crate::ui::{Floating, PopupAlign, tabular_nums};

// ------------------------------------------------------------------ UI state

/// M8c: the picker opened for a custom subscription service's colour.
pub(crate) const SUBSCRIPTION_PICKER: &str = "subscription";

/// Whether the picker is open for the subscription editor.
pub(crate) fn subscription_picker_open() -> bool {
    ui(|u| u.picker.as_ref().is_some_and(|p| p.key == SUBSCRIPTION_PICKER))
}

/// The popover key of the picker for `key` (`crate::ui::popover_trigger`).
pub(crate) fn picker_popover(key: &str) -> SharedString {
    format!("color-picker-{key}").into()
}

/// The focus of the swatch `key`: a button with its own Tab stop.
pub(crate) fn swatch_focus(key: &'static str, cx: &mut App) -> FocusHandle {
    ui(|u| u.swatches.entry(key).or_insert_with(|| cx.focus_handle().tab_stop(true).tab_index(0)).clone())
}

/// One key press on the colour plane (`plane.addEventListener('keydown')`).
fn plane_key(mut hsv: Hsv, key: &str, shift: bool) -> Option<Hsv> {
    let (dx, dy) = match key {
        "left" => (-1., 0.),
        "right" => (1., 0.),
        "up" => (0., 1.),
        "down" => (0., -1.),
        _ => return None,
    };
    let step = if shift { 0.1 } else { 0.025 };
    hsv.saturation = (hsv.saturation + dx * step).clamp(0., 1.);
    hsv.value = (hsv.value + dy * step).clamp(0., 1.);
    Some(hsv)
}

/// One key press on the hue bar, a native range input from 0 to 359.
fn hue_key(hue: f64, key: &str) -> Option<f64> {
    let hue = hue.floor();
    let next = match key {
        "left" | "down" => hue - 1.,
        "right" | "up" => hue + 1.,
        // A tenth of the range.
        "pagedown" => (hue - 35.9).round(),
        "pageup" => (hue + 35.9).round(),
        "home" => 0.,
        "end" => 359.,
        _ => return None,
    };
    Some(next.clamp(0., 359.))
}

struct Picker {
    slot: PaletteSlot,
    key: &'static str,
    hsv: Hsv,
    hex_input: Entity<InputState>,
    invalid: bool,
    /// The colour plane, the hue bar and the swatch it opened from.
    plane: FocusHandle,
    hue: FocusHandle,
    trigger: FocusHandle,
    /// A Vendor Colours row (`key` is the vendor id), not a theme colour.
    vendor: bool,
}

#[derive(Default)]
struct Ui {
    colors_open: bool,
    advanced_open: bool,
    /// `#themeVendorGroup` expanded.
    vendors_open: bool,
    /// `backgroundImageBusy` / `backgroundImageError` (a failed import).
    background_busy: bool,
    background_error: bool,
    open_select: Option<&'static str>,
    picker: Option<Picker>,
    /// "Custom…" chosen for the interface / display font.
    custom_font: [bool; 2],
    font_inputs: [Option<Entity<InputState>>; 2],
    subscriptions: Vec<Subscription>,
    code_status: Option<(&'static str, bool)>,
    bounds: HashMap<&'static str, Bounds<Pixels>>,
    dragging: Option<&'static str>,
    /// The swatches' focus, by colour key.
    swatches: HashMap<&'static str, FocusHandle>,
}

thread_local! {
    static UI: RefCell<Ui> = RefCell::new(Ui::default());
}

fn ui<R>(f: impl FnOnce(&mut Ui) -> R) -> R {
    UI.with(|cell| f(&mut cell.borrow_mut()))
}

/// The drag payload of a slider, the colour plane or the hue bar.
#[derive(Clone)]
struct AreaDrag(&'static str);

struct DragGhost;

impl Render for DragGhost {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// The custom font fields' placeholder after a language change.
pub(crate) fn relocalize_inputs(window: &mut Window, cx: &mut App) {
    let inputs: Vec<Entity<InputState>> = ui(|u| u.font_inputs.iter().flatten().cloned().collect());
    for input in inputs {
        input.update(cx, |state, cx| state.set_placeholder(t("settings.appearance.fontPlaceholder"), window, cx));
    }
}

fn role_index(role: FontRole) -> usize {
    if role == FontRole::Interface { 0 } else { 1 }
}

fn appearance_defaults() -> AppearanceSettings {
    AppearanceSettings::default()
}

// ------------------------------------------------------------------ section

impl TokenMonitor {
    pub(crate) fn render_appearance_section(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // The appearance cards (`.settings-subgroup`): 6px above the first,
        // 10px below the last, inside the host's `.settings-section-details-inner`.
        div()
            .id("appearance-section")
            .flex()
            .flex_col()
            .gap(px(10.))
            .pt(px(6.))
            .pb(px(10.))
            .text_size(ts(11.))
            .child(self.render_appearance_theme(cx))
            .child(self.render_appearance_material(cx))
            .child(self.render_appearance_type(cx))
            .child(self.render_appearance_usage(cx))
            .child(self.render_appearance_motion(cx))
            .child(self.render_appearance_vendors(cx))
            .child(self.render_appearance_advanced(cx))
            .into_any_element()
    }

    /// Apply the edited appearance, persist it and re-render.
    fn appearance_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.appearance.apply(window, cx);
        self.save_settings();
        cx.notify();
    }

    /// Apply without saving (slider drags, picker previews).
    fn appearance_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.appearance.apply(window, cx);
        cx.notify();
    }

    // -------------------------------------------------------------- theme

    /// `.settings-theme-group`
    fn render_appearance_theme(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let active = a.active_preset();
        let colors_open = ui(|u| u.colors_open);
        let chips = std::iter::once(("system", None))
            .chain(presets::THEME_PRESETS.iter().map(|p| (p.id, Some(p.swatch))))
            .map(|(id, swatch)| {
                let selected = active == Some(id);
                let label = if id == "system" {
                    t("settings.appearance.followSystem")
                } else {
                    t(&format!("settings.appearance.preset.{id}"))
                };
                // `.theme-preset-chip`
                div()
                    .id(SharedString::from(format!("theme-preset-{id}")))
                    .test_support()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(7.))
                    .py(px(4.))
                    .border_1()
                    .rounded_full()
                    .text_size(ts(11.))
                    .cursor_pointer()
                    .map(|el| {
                        if selected {
                            el.border_color(alpha(theme::accent_rgb(), 0.58))
                                .bg(alpha(theme::accent_rgb(), 0.08))
                                .text_color(theme::accent())
                        } else {
                            el.border_color(theme::line())
                                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                                .text_color(theme::muted())
                                .hover(|s| s.border_color(theme::line_strong()).text_color(theme::text()))
                        }
                    })
                    .child(match swatch {
                        // `.theme-preset-system-icon`
                        None => svg()
                            .path(ui_icon("settings", "contrast"))
                            .size(px(14.))
                            .flex_none()
                            .text_color(theme::text())
                            .into_any_element(),
                        // `.theme-preset-dot`
                        Some(c) => div()
                            .size(px(10.))
                            .flex_none()
                            .rounded_full()
                            .border_1()
                            .border_color(rgba(0x00000040))
                            .bg(rgb(c))
                            .into_any_element(),
                    })
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        ui(|u| u.picker = None);
                        this.settings.appearance.select_preset(id);
                        this.appearance_changed(window, cx);
                    }))
            });

        card()
            .child(
                // `.settings-note-row`: header + reset all
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(group_header(t("settings.appearance.themeTitle")))
                    .child(header_action("theme-reset-all", "↺").on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            ui(|u| u.picker = None);
                            let a = &mut this.settings.appearance;
                            let slot = a.slot(applied_scheme());
                            let next = if slot == PaletteSlot::Manual {
                                presets::stored_theme_colors(&slot.base_colors(&a.theme_base))
                            } else {
                                Default::default()
                            };
                            a.commit_colors(slot, next);
                            this.appearance_changed(window, cx);
                        },
                    ))),
            )
            .child(div().mt(px(4.)).flex().flex_wrap().gap(px(4.)).children(chips))
            .child(
                // `.theme-color-accordion`
                div()
                    .mt(px(8.))
                    .pt(px(9.))
                    .border_t_1()
                    .border_color(theme::line())
                    .flex()
                    .flex_col()
                    .child(accordion_toggle(
                        "theme-colors-toggle",
                        t("settings.appearance.customizeTheme"),
                        colors_open,
                        cx.listener(|_, _: &ClickEvent, _, cx| {
                            ui(|u| {
                                u.colors_open = !u.colors_open;
                                u.picker = None;
                            });
                            cx.notify();
                        }),
                    ))
                    .when(colors_open, |el| {
                        el.child(self.render_appearance_color_grid(cx)).child(self.render_appearance_theme_code(cx))
                    }),
            )
    }

    /// `#themeColorGrid`
    fn render_appearance_color_grid(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let slot = a.slot(applied_scheme());
        let colors = presets::merge_theme_colors(&a.palette(slot));
        let base = slot.base_colors(&a.theme_base);
        let picker_key = ui(|u| u.picker.as_ref().filter(|p| !p.vendor).map(|p| p.key));
        div().mt(px(8.)).flex().flex_col().children(presets::COLOR_GRID_KEYS.iter().enumerate().map(|(i, &key)| {
            let value = colors.get(key).unwrap_or(0);
            let overridden = value != base.get(key).unwrap_or(0);
            let open = picker_key == Some(key);
            div().flex().flex_col().when(i > 0, |el| el.border_t_1().border_color(theme::row_divider())).child(
                // `.color-picker-row`
                div()
                    .min_h(px(32.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_color(theme::text())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .min_w_0()
                            .child(div().min_w_0().truncate().child(t(&format!("settings.appearance.color.{key}"))))
                            .when(overridden, |el| {
                                el.child(reset_button(SharedString::from(format!("theme-color-reset-{key}"))).on_click(
                                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        ui(|u| u.picker = None);
                                        let a = &mut this.settings.appearance;
                                        a.reset_color(a.slot(applied_scheme()), key);
                                        this.appearance_changed(window, cx);
                                    }),
                                ))
                            }),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_none()
                            .child(
                                swatch(
                                    SharedString::from(format!("theme-color-{key}")),
                                    key,
                                    t(&format!("settings.appearance.color.{key}")),
                                    value,
                                    open,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, click: &ClickEvent, window, cx| {
                                        this.appearance_toggle_color_picker(slot, key, value, click, window, cx);
                                    },
                                )),
                            )
                            .when(open, |el| el.child(self.render_appearance_color_picker(cx))),
                    ),
            )
        }))
    }

    pub(crate) fn appearance_toggle_color_picker(
        &mut self,
        slot: PaletteSlot,
        key: &'static str,
        value: u32,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.appearance_open_picker(slot, key, value, false, click, window, cx);
    }

    /// `open(next, keyboard)`: the plane takes the focus when a key opened
    /// it, else the swatch does.
    #[allow(clippy::too_many_arguments)]
    fn appearance_open_picker(
        &mut self,
        slot: PaletteSlot,
        key: &'static str,
        value: u32,
        vendor: bool,
        click: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ui(|u| u.picker.as_ref().is_some_and(|p| p.key == key && p.vendor == vendor)) {
            self.appearance_close_color_picker(cx);
            return;
        }
        self.appearance_close_color_picker(cx);
        let hex = presets::hex(value).to_uppercase();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(hex));
        let sub = cx.subscribe_in(&input, window, |this, input, event: &InputEvent, window, cx| match event {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                let parsed = presets::parse_hex_lenient(&text);
                ui(|u| {
                    if let Some(p) = &mut u.picker {
                        // appearanceColorPicker.js:244–249: `parseHex` failed (an
                        // empty field too) shows the invalid-HEX status.
                        p.invalid = parsed.is_none();
                        if let Some(c) = parsed {
                            p.hsv = presets::to_hsv(c);
                        }
                    }
                });
                if let Some(c) = parsed {
                    this.appearance_picker_set_color(c, false, window, cx);
                }
            }
            InputEvent::PressEnter { .. } => {
                this.save_settings();
                cx.notify();
            }
            _ => {}
        });
        let focus = || cx.focus_handle().tab_stop(true).tab_index(0);
        let (plane, hue) = (focus(), focus());
        let trigger = swatch_focus(key, cx);
        window.focus(if click.is_keyboard() { &plane } else { &trigger }, cx);
        ui(|u| {
            let hsv = presets::to_hsv(value);
            u.picker = Some(Picker { slot, key, hsv, hex_input: input, invalid: false, plane, hue, trigger, vendor });
            u.subscriptions.push(sub);
        });
        cx.notify();
    }

    /// Whether a picker was open.
    pub(crate) fn appearance_close_color_picker(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(p) = ui(|u| u.picker.take()) else { return false };
        // The picker commits on close (`commit()`); the subscription
        // editor's colour is written only by its Save.
        if p.key != SUBSCRIPTION_PICKER {
            self.save_settings();
        }
        cx.notify();
        true
    }

    /// Escape closes the picker and goes back to its swatch.
    pub(crate) fn appearance_escape_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(trigger) = ui(|u| u.picker.as_ref().map(|p| p.trigger.clone())) else { return false };
        window.focus(&trigger, cx);
        self.appearance_close_color_picker(cx)
    }

    /// `commit()`: the subscription editor's colour waits for its Save.
    fn appearance_picker_commit(&mut self, cx: &mut Context<Self>) {
        if !subscription_picker_open() {
            self.save_settings();
        }
        cx.notify();
    }

    /// `preview()` after a key press moved the colour.
    fn appearance_picker_step(&mut self, hsv: Hsv, window: &mut Window, cx: &mut Context<Self>) {
        ui(|u| {
            if let Some(p) = &mut u.picker {
                p.hsv = hsv;
                p.invalid = false;
            }
        });
        self.appearance_picker_set_color(presets::from_hsv(hsv), true, window, cx);
    }

    /// Set the picked colour; `sync_hex` rewrites the HEX field.
    fn appearance_picker_set_color(&mut self, color: u32, sync_hex: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((slot, key, input, vendor)) =
            ui(|u| u.picker.as_ref().map(|p| (p.slot, p.key, p.hex_input.clone(), p.vendor)))
        else {
            return;
        };
        if vendor {
            // `previewVendorColor` / `saveVendorColor` (saved on close).
            self.settings.appearance.vendor_colors.insert(key.into(), presets::hex(color));
            if sync_hex {
                input.update(cx, |state, cx| state.set_value(presets::hex(color).to_uppercase(), window, cx));
            }
            self.appearance_preview(window, cx);
            return;
        }
        if key == SUBSCRIPTION_PICKER {
            // M8c `subscriptionAppearance.js`: `preview: chooseColor`.
            if let Some(editor) = self.subscriptions.editor.as_mut() {
                editor.custom_color = presets::hex(color).to_lowercase();
            }
            if sync_hex {
                input.update(cx, |state, cx| state.set_value(presets::hex(color).to_uppercase(), window, cx));
            }
            cx.notify();
            return;
        }
        self.settings.appearance.set_color(slot, key, color);
        if sync_hex {
            input.update(cx, |state, cx| state.set_value(presets::hex(color).to_uppercase(), window, cx));
        }
        self.appearance_preview(window, cx);
    }

    /// `.appearance-color-picker`, over the page at its swatch (this
    /// element's `relative` parent). A press outside closes it.
    pub(crate) fn render_appearance_color_picker(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let Some((key, hsv, input, invalid, vendor, plane_focus, hue_focus)) = ui(|u| {
            u.picker
                .as_ref()
                .map(|p| (p.key, p.hsv, p.hex_input.clone(), p.invalid, p.vendor, p.plane.clone(), p.hue.clone()))
        }) else {
            return Empty.into_any_element();
        };
        let current = presets::from_hsv(hsv);
        let hue_color = presets::from_hsv(Hsv { hue: hsv.hue, saturation: 1.0, value: 1.0 });
        let plane = drag_area("picker-plane", cx, |this, x, y, window, cx| {
            let next = ui(|u| {
                let p = u.picker.as_mut()?;
                p.hsv.saturation = x as f64;
                p.hsv.value = 1.0 - y as f64;
                // `paint()` hides the error (appearanceColorPicker.js:111).
                p.invalid = false;
                Some(presets::from_hsv(p.hsv))
            });
            if let Some(c) = next {
                this.appearance_picker_set_color(c, true, window, cx);
            }
        })
        .relative()
        .h(px(100.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(7.))
        .overflow_hidden()
        .cursor_crosshair()
        .child(div().absolute().inset_0().rounded(px(6.)).bg(rgb(hue_color)))
        .child(div().absolute().inset_0().bg(linear_gradient(
            90.,
            linear_color_stop(rgb(0xffffff), 0.),
            linear_color_stop(rgba(0xffffff00), 1.),
        )))
        .child(div().absolute().inset_0().bg(linear_gradient(
            0.,
            linear_color_stop(rgb(0x000000), 0.),
            linear_color_stop(rgba(0x00000000), 1.),
        )))
        .child(
            div()
                .absolute()
                .left(relative(hsv.saturation as f32))
                .top(relative(1.0 - hsv.value as f32))
                .ml(px(-6.))
                .mt(px(-6.))
                .size(px(12.))
                .rounded_full()
                .border_2()
                .border_color(rgb(0xffffff))
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 1.),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    inset: false,
                }]),
        );
        let plane = div()
            .relative()
            .child(
                plane
                    .role(Role::Group)
                    .aria_label(t("settings.appearance.colorPlane"))
                    .track_focus(&plane_focus)
                    .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
                        if let Some(hsv) = plane_key(hsv, &ev.keystroke.key, ev.keystroke.modifiers.shift) {
                            cx.stop_propagation();
                            this.appearance_picker_step(hsv, window, cx);
                        }
                    }))
                    .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| {
                        if ["left", "right", "up", "down"].contains(&ev.keystroke.key.as_str()) {
                            this.appearance_picker_commit(cx);
                        }
                    })),
            )
            .child(crate::ui::focus_outline(&plane_focus, 7.));
        // `.appearance-color-hue`: six gradient segments for the hue wheel.
        let stops = [0xff0000, 0xffff00, 0x00ff00, 0x00ffff, 0x0000ff, 0xff00ff, 0xff0000];
        let hue = drag_area("picker-hue", cx, |this, x, _, window, cx| {
            let next = ui(|u| {
                let p = u.picker.as_mut()?;
                p.hsv.hue = (x as f64 * 359.0).floor();
                // `paint()` hides the error (appearanceColorPicker.js:111).
                p.invalid = false;
                Some(presets::from_hsv(p.hsv))
            });
            if let Some(c) = next {
                this.appearance_picker_set_color(c, true, window, cx);
            }
        })
        .role(Role::Slider)
        .aria_label(t("settings.appearance.colorHue"))
        .track_focus(&hue_focus)
        .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, window, cx| {
            if let Some(hue) = hue_key(hsv.hue, &ev.keystroke.key) {
                cx.stop_propagation();
                this.appearance_picker_step(Hsv { hue, ..hsv }, window, cx);
                this.appearance_picker_commit(cx);
            }
        }))
        .relative()
        .h(px(9.))
        .my(px(2.))
        .flex()
        .children(stops.windows(2).enumerate().map(|(i, w)| {
            div()
                .flex_1()
                .h_full()
                .when(i == 0, |el| el.rounded_l(px(8.)))
                .when(i == 5, |el| el.rounded_r(px(8.)))
                .bg(linear_gradient(90., linear_color_stop(rgb(w[0]), 0.), linear_color_stop(rgb(w[1]), 1.)))
        }))
        .child(
            div()
                .absolute()
                .top(px(-1.5))
                .left(relative(hsv.hue as f32 / 359.0))
                .ml(px(-6.))
                .size(px(12.))
                .rounded_full()
                .border_2()
                .border_color(rgb(0xffffff))
                .bg(rgb(hue_color))
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 1.),
                    offset: point(px(0.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(1.),
                    inset: false,
                }]),
        );
        let hue = hue.child(crate::ui::focus_outline(&hue_focus, 8.));
        let field = |label: &'static str, child: AnyElement, bad: bool| {
            div().flex().flex_col().gap(px(4.)).text_size(ts(10.)).text_color(theme::muted()).child(label).child(
                div()
                    .px(px(6.))
                    .py(px(5.))
                    .border_1()
                    .border_color(if bad { theme::red() } else { theme::line() })
                    .rounded(px(6.))
                    .bg(alpha(theme::sunken_rgb(), 0.48))
                    .text_color(theme::text())
                    .font_family("Menlo")
                    .text_size(ts(11.))
                    .child(child),
            )
        };
        let this = cx.entity().downgrade();
        let close = move |_: &mut Window, cx: &mut App| {
            let _ = this.update(cx, |this, cx| this.appearance_close_color_picker(cx));
        };
        // `.select-control-popup`-style surface.
        let popup = popup_surface()
            .id("appearance-color-picker")
            .occlude()
            .map(|el| {
                crate::ui::popover_outside(
                    el,
                    picker_popover(key),
                    cx.listener(|this, _, _, cx| {
                        this.appearance_close_color_picker(cx);
                    }),
                )
            })
            .p(px(10.))
            .flex()
            .flex_col()
            .gap(px(9.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(div().text_size(ts(12.)).font_weight(FontWeight::BOLD).text_color(theme::text()).child(
                        if key == SUBSCRIPTION_PICKER {
                            t("subscriptions.appearance.customColor")
                        } else if vendor {
                            vendor_name(key)
                        } else {
                            t(&format!("settings.appearance.color.{key}"))
                        },
                    ))
                    .child(
                        div()
                            .w(px(22.))
                            .h(px(16.))
                            .border_1()
                            .border_color(alpha(theme::line_rgb(), 0.18))
                            .rounded(px(3.))
                            .bg(rgb(current)),
                    ),
            )
            .child(plane)
            .child(hue)
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        field("HEX", crate::ui::field_input(&input, ts(14.)).into_any_element(), invalid)
                            .flex_1()
                            .min_w_0(),
                    )
                    .child(
                        field(
                            "RGB",
                            div()
                                .h(ts(14.))
                                .line_height(ts(14.))
                                .child(presets::rgb_triplet(current))
                                .into_any_element(),
                            false,
                        )
                        .flex_1()
                        .min_w_0(),
                    ),
            )
            // `#appearanceColorError` (styles.css:4176: red, .625rem).
            .when(invalid, |el| {
                el.child(div().text_size(ts(10.)).text_color(theme::red()).child(t("settings.appearance.invalidHex")))
            });
        Floating::new(popup, 292., PopupAlign::End, false, close).into_any_element()
    }

    /// `.theme-code-field`
    fn render_appearance_theme_code(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let code = presets::encode_theme_code(&a.palette(a.slot(applied_scheme())));
        let status = ui(|u| u.code_status);
        div()
            .mt(px(8.))
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(div().text_color(theme::muted()).child(t("settings.appearance.themeCodeLabel")))
            .child(
                // `.hub-secret-row`
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("theme-code")
                            .test_support()
                            .flex_1()
                            .min_w_0()
                            .px(px(8.))
                            .py(px(7.))
                            .border_1()
                            .border_color(theme::line())
                            .rounded(px(6.))
                            .bg(alpha(theme::sunken_rgb(), 0.48))
                            .font_family("Menlo")
                            .text_size(ts(10.))
                            .text_color(theme::text())
                            .truncate()
                            .child(code.clone()),
                    )
                    .child(icon_button("theme-code-copy", "⧉").on_click(cx.listener(
                        move |_, _: &ClickEvent, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
                            ui(|u| u.code_status = Some(("settings.appearance.themeCodeCopied", true)));
                            cx.notify();
                        },
                    )))
                    .child(icon_button("theme-code-apply", "⎘").on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let text = cx.read_from_clipboard().and_then(|item| item.text());
                            let status = match text.as_deref().map(presets::decode_theme_code) {
                                None => ("settings.appearance.themeCodeCopyFailed", false),
                                Some(Err(ThemeCodeError::UnsupportedVersion)) => {
                                    ("settings.appearance.themeCodeUnsupported", false)
                                }
                                Some(Err(ThemeCodeError::Invalid)) => ("settings.appearance.themeCodeInvalid", false),
                                Some(Ok((colors, _))) => {
                                    ui(|u| u.picker = None);
                                    let a = &mut this.settings.appearance;
                                    a.commit_colors(a.slot(applied_scheme()), colors);
                                    this.appearance_changed(window, cx);
                                    ("settings.appearance.themeCodeApplied", true)
                                }
                            };
                            ui(|u| u.code_status = Some(status));
                            cx.notify();
                        },
                    ))),
            )
            .child(note(t("settings.appearance.themeCodeNote")))
            .when_some(status, |el, (key, ok)| {
                el.child(
                    div()
                        .text_size(ts(10.))
                        .line_height(ts(13.5))
                        .text_color(if ok { theme::success() } else { theme::red() })
                        .child(t(key)),
                )
            })
    }

    // -------------------------------------------------------------- glass

    /// `.settings-appearance-material` (`applyAppearanceSettings`: the
    /// Windows / macOS glass style rows, the per-style native tint and the
    /// glass / depth controls the system takes over).
    fn render_appearance_material(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::native::glass::{self, MaterialType};
        let a = &self.settings.appearance;
        let d = appearance_defaults();
        let system_glass = a.system_glass;
        let options = [
            ("system", "settings.appearance.glassEffectSystem"),
            ("off", "settings.appearance.glassEffectTransparent"),
        ];
        let material = crate::settings::appearance::native_material();
        let native_managed = material.uses_native_material();
        let native_tint = material.kind == MaterialType::LiquidGlass;
        let mac = glass::mac_appearance_state(system_glass, &a.mac_backdrop, material.liquid_glass_supported);
        let windows_release = if cfg!(windows) { glass::os_release() } else { String::new() };
        let (applied, fallback) = crate::settings::appearance::windows_backdrop_state();
        let win = glass::windows_appearance_state(
            system_glass,
            &a.windows_backdrop,
            cfg!(windows),
            &windows_release,
            applied,
        );
        let mica = glass::supports_windows_mica(&windows_release);
        let mut windows_options = vec![
            SelectOption::new("acrylic", t("settings.appearance.windowsBackdropAcrylic")),
            SelectOption::new("accent", t("settings.appearance.windowsBackdropAccent"))
                .described(t("settings.appearance.windowsBackdropNote")),
        ];
        if mica {
            windows_options.push(
                SelectOption::new("mica", t("settings.appearance.windowsBackdropMica"))
                    .described(t("settings.appearance.windowsBackdropMicaNote")),
            );
            windows_options.push(
                SelectOption::new("mica-alt", t("settings.appearance.windowsBackdropMicaAlt"))
                    .described(t("settings.appearance.windowsBackdropMicaNote")),
            );
        }
        let accent_fallback = win.show_accent_note && fallback;
        let mac_options = vec![
            SelectOption::new("vibrancy", t("settings.appearance.macBackdropVibrancy")),
            SelectOption::new("liquid-glass", t("settings.appearance.macBackdropLiquidGlass")),
            SelectOption::new("liquid-glass-clear", t("settings.appearance.macBackdropLiquidGlassClear")),
        ];
        let windows_row = win.show_backdrop_control.then(|| {
            settings_row()
                .border_t_1()
                .child(row_title(t("settings.appearance.windowsBackdrop")))
                .child(self.render_select(
                    "windows-backdrop-select",
                    win.backdrop_mode,
                    windows_options,
                    |this, value, window, cx| {
                        this.settings.appearance.windows_backdrop =
                            glass::normalize_windows_backdrop_mode(Some(value)).into();
                        this.appearance_changed(window, cx);
                    },
                    cx,
                ))
                .when(accent_fallback, |el| {
                    el.child(row_desc(t("settings.appearance.windowsBackdropFallback")).text_color(theme::red()))
                })
        });
        let mac_row = mac.show_backdrop_control.then(|| {
            settings_row().border_t_1().child(row_title(t("settings.appearance.macBackdrop"))).child(
                self.render_select(
                    "mac-backdrop-select",
                    mac.backdrop_mode,
                    mac_options,
                    |this, value, window, cx| {
                        this.settings.appearance.mac_backdrop = glass::normalize_mac_backdrop_mode(Some(value)).into();
                        this.appearance_changed(window, cx);
                    },
                    cx,
                ),
            )
        });
        // `nativeGlassTintSettings`: only the active Liquid Glass style's tint shows.
        let tint_row =
            |this: &Self, id: &'static str, mode: &str, value: f64, cx: &mut Context<Self>| -> Option<AnyElement> {
                (native_tint && mac.backdrop_mode == mode).then(|| {
                    let default = glass::normalize_liquid_glass_tint(None, mode);
                    this.appearance_slider_row(
                        id,
                        t("settings.appearance.nativeTint"),
                        value,
                        value != default,
                        if id == "mac-glass-tint" {
                            |a: &mut AppearanceSettings, v| a.mac_glass_tint = v
                        } else {
                            |a: &mut AppearanceSettings, v| a.mac_clear_glass_tint = v
                        },
                        false,
                        Some(t("settings.appearance.nativeTintNote")),
                        cx,
                    )
                    .into_any_element()
                })
            };
        let regular_tint = tint_row(self, "mac-glass-tint", glass::MAC_BACKDROP_LIQUID_GLASS, a.mac_glass_tint, cx);
        let clear_tint =
            tint_row(self, "mac-clear-glass-tint", glass::MAC_BACKDROP_LIQUID_GLASS_CLEAR, a.mac_clear_glass_tint, cx);
        card().child(group_header(t("settings.appearance.group.material"))).child(
            div()
                .mt(px(4.))
                .flex()
                .flex_col()
                .child(settings_row().child(row_title(t("settings.appearance.systemGlass"))).child(
                    div().flex().items_center().gap(px(2.)).children(options.map(|(value, key)| {
                        let checked = (value == "system") == system_glass;
                        // `.inline-option`
                        div()
                            .id(SharedString::from(format!("system-glass-{value}")))
                            .test_support()
                            .px(px(10.))
                            .py(px(4.))
                            .rounded_full()
                            .text_size(ts(11.))
                            .cursor_pointer()
                            .map(|el| {
                                if checked {
                                    el.bg(alpha(theme::overlay_rgb(), 0.12)).text_color(theme::text())
                                } else {
                                    el.text_color(theme::muted()).hover(|s| s.text_color(theme::text()))
                                }
                            })
                            .child(t(key))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.settings.appearance.system_glass = value == "system";
                                this.appearance_changed(window, cx);
                            }))
                    })),
                ))
                .children(windows_row)
                .children(mac_row)
                // `#glassOpacityRow` hides while Liquid Glass supplies the tint.
                .when(!native_tint, |el| {
                    el.child(self.appearance_slider_row(
                        "glass",
                        t("settings.appearance.glass"),
                        a.glass_opacity,
                        a.glass_opacity != d.glass_opacity,
                        |a, v| a.glass_opacity = v,
                        native_managed,
                        native_managed.then(|| t("settings.appearance.nativeManaged")),
                        cx,
                    ))
                })
                .children(regular_tint)
                .children(clear_tint)
                .child(self.appearance_slider_row(
                    "depth",
                    t("settings.appearance.depth"),
                    a.glass_blur,
                    a.glass_blur != d.glass_blur,
                    |a, v| a.glass_blur = v,
                    native_managed,
                    native_managed.then(|| t("settings.appearance.nativeBlurManaged")),
                    cx,
                ))
                .child(self.render_appearance_background_image(cx))
                .when(crate::shell::background_image_state() == crate::shell::BackgroundState::Active, |el| {
                    let opacity = self.settings.appearance.background_image_opacity;
                    el.child(self.appearance_slider_row(
                        "background-image-opacity",
                        t("settings.appearance.backgroundImageOpacity"),
                        opacity,
                        opacity != d.background_image_opacity,
                        |a, v| a.background_image_opacity = v,
                        false,
                        None,
                        cx,
                    ))
                }),
        )
    }

    /// `.background-image-setting`: status line, Choose image… and Remove
    /// (`syncBackgroundImageStatus` / `changeBackgroundImage`).
    fn render_appearance_background_image(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        use crate::native::glass::MaterialType;
        use crate::shell::BackgroundState;
        let state = crate::shell::background_image_state();
        let (busy, failed) = ui(|u| (u.background_busy, u.background_error));
        let material = crate::settings::appearance::native_material();
        let active = state == BackgroundState::Active;
        let status = if failed || state == BackgroundState::Error {
            "settings.appearance.backgroundImageError"
        } else if active {
            if material.reduced_transparency || material.kind == MaterialType::Opaque {
                "settings.appearance.backgroundImageAccessibilityHidden"
            } else if material.kind == MaterialType::LiquidGlass {
                "settings.appearance.backgroundImageNativeOverlay"
            } else {
                "settings.appearance.backgroundImageActive"
            }
        } else {
            "settings.appearance.backgroundImageNone"
        };
        settings_row()
            .border_t_1()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(div().text_color(theme::text()).child(t("settings.appearance.backgroundImage")))
                    .child(
                        div()
                            .text_size(ts(9.5))
                            .line_height(ts(14.25))
                            .text_color(if failed { theme::red() } else { theme::muted() })
                            .child(t(status)),
                    ),
            )
            .child(
                // `.background-image-actions`
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        text_button("background-image-choose", t("settings.appearance.backgroundImageChoose"), busy)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.appearance_change_background_image(false, cx)
                            })),
                    )
                    .when(active, |el| {
                        el.child(
                            text_button("background-image-clear", t("settings.appearance.backgroundImageClear"), busy)
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.appearance_change_background_image(true, cx)
                                })),
                        )
                    }),
            )
    }

    /// `changeBackgroundImage(clear)`: pick a PNG/JPEG and import it, or
    /// remove the saved copy; one change at a time.
    fn appearance_change_background_image(&mut self, clear: bool, cx: &mut Context<Self>) {
        if ui(|u| std::mem::replace(&mut u.background_busy, true)) {
            return;
        }
        cx.notify();
        if clear {
            let ok = crate::shell::clear_background_image().is_ok();
            ui(|u| {
                u.background_busy = false;
                u.background_error = !ok;
            });
            cx.notify();
            return;
        }
        let paths =
            cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let picked = match paths.await {
                Ok(Ok(Some(paths))) => paths.into_iter().next(),
                _ => None,
            };
            let result = match picked {
                None => None,
                Some(path) if !crate::shell::is_background_image_path(&path) => Some(false),
                Some(path) => Some(
                    cx.background_executor()
                        .spawn(async move { crate::shell::import_background_image(&path).is_ok() })
                        .await,
                ),
            };
            let _ = this.update(cx, |_, cx| {
                crate::shell::invalidate_background_image();
                ui(|u| {
                    u.background_busy = false;
                    if let Some(ok) = result {
                        u.background_error = !ok;
                    }
                });
                cx.notify();
            });
        })
        .detach();
    }

    /// `.settings-slider-item`: title (+ reset), range (0–100), readout.
    #[allow(clippy::too_many_arguments)]
    fn appearance_slider_row(
        &self,
        id: &'static str,
        title: SharedString,
        value: f64,
        changed: bool,
        set: fn(&mut AppearanceSettings, f64),
        disabled: bool,
        desc: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // `<input type=range>`: 0–100 step 1, zoom 70–160 step 5.
        let (min, max, step) = if id == "zoom" { (70.0, 160.0, 5.0) } else { (0.0, 100.0, 1.0) };
        let fraction = ((value - min) / (max - min)).clamp(0.0, 1.0) as f32;
        let track = drag_area(id, cx, move |this, x, _, window, cx| {
            if disabled {
                return;
            }
            let v = min + ((x as f64 * (max - min)) / step).round() * step;
            set(&mut this.settings.appearance, v.clamp(min, max));
            this.appearance_preview(window, cx);
        })
        .when(disabled, |el| el.opacity(0.5))
        .relative()
        .flex_none()
        .w(relative(0.42))
        .h(px(20.))
        .cursor_pointer()
        .child(
            // Track: a thin faint→full accent line.
            div().absolute().left_0().right_0().top(px(9.)).h(px(2.)).rounded_full().bg(linear_gradient(
                90.,
                linear_color_stop(alpha(theme::accent_rgb(), 0.22), 0.),
                linear_color_stop(theme::accent(), 1.),
            )),
        )
        .child(
            div()
                .absolute()
                .top(px(3.5))
                .left(relative(fraction))
                .ml(px(-6.5 + 13.0 * (0.5 - fraction)))
                .size(px(13.))
                .rounded_full()
                .bg(theme::accent())
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.4),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(3.),
                    spread_radius: px(0.),
                    inset: false,
                }]),
        );
        let default = match id {
            "zoom" => 100.0,
            "background-image-opacity" => appearance_defaults().background_image_opacity,
            "glass" => appearance_defaults().glass_opacity,
            "mac-glass-tint" => appearance_defaults().mac_glass_tint,
            "mac-clear-glass-tint" => appearance_defaults().mac_clear_glass_tint,
            _ => appearance_defaults().glass_blur,
        };
        settings_row()
            .border_t_1()
            .child(div().flex_1().min_w_0().flex().items_center().gap(px(6.)).child(row_title(title).flex_none()).when(
                changed && !disabled,
                |el| {
                    el.child(reset_button(SharedString::from(format!("{id}-reset"))).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            set(&mut this.settings.appearance, default);
                            this.appearance_changed(window, cx);
                        },
                    )))
                },
            ))
            .child(track)
            .child(
                div()
                    .flex_none()
                    .min_w(px(24.))
                    .text_right()
                    .text_size(ts(10.5))
                    .text_color(theme::muted())
                    .font_features(tabular_nums())
                    .child(format!("{}", value.round() as i64)),
            )
            .children(desc.map(row_desc))
    }

    // -------------------------------------------------------------- text

    /// `.settings-appearance-type`
    fn render_appearance_type(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let sizes = presets::TEXT_SIZES.map(|(id, _)| {
            let key = format!("settings.appearance.textSize{}{}", id[..1].to_uppercase(), &id[1..]);
            (id, t(&key))
        });
        card().child(group_header(t("settings.appearance.group.type"))).child(
            div()
                .mt(px(4.))
                .flex()
                .flex_col()
                .child(
                    settings_row()
                        .child(row_title(t("settings.appearance.textSize")))
                        .child(self.appearance_select(
                            "text-size",
                            &a.text_size,
                            &sizes,
                            false,
                            |this, value, window, cx| {
                                this.settings.appearance.text_size = value.into();
                                this.appearance_changed(window, cx);
                            },
                            cx,
                        ))
                        .child(row_desc(t("settings.appearance.textSizeNote"))),
                )
                .child(self.appearance_slider_row(
                    "zoom",
                    t("settings.appearance.zoom"),
                    (a.zoom_factor * 100.0).round(),
                    a.zoom_factor != 1.0,
                    |a, v| a.zoom_factor = crate::settings::appearance::extra::clamp_zoom_f64(v / 100.0),
                    false,
                    None,
                    cx,
                ))
                .child(self.appearance_font_field(FontRole::Interface, cx))
                .child(self.appearance_font_field(FontRole::Display, cx)),
        )
    }

    /// `.settings-font-field`: preset select, then the custom family field.
    fn appearance_font_field(&mut self, role: FontRole, cx: &mut Context<Self>) -> impl IntoElement {
        let index = role_index(role);
        let a = &self.settings.appearance;
        let saved = if role == FontRole::Interface { &a.interface_font_family } else { &a.display_font_family };
        let custom_forced = ui(|u| u.custom_font[index]);
        let preset = if custom_forced { "custom" } else { presets::preset_for_font_family(saved, role) };
        // H:606–628: each option has `data-select-description`, and the
        // select draws it in `fontFamilyForPreset(value, '', role)`
        // (appSelects.js:23–29; `follow` and `custom` give '' = inherit).
        let presets_for_role: &[(&'static str, &str)] = if role == FontRole::Display {
            &[("follow", "Follow"), ("app", "App"), ("system", "System"), ("mono", "Mono"), ("custom", "Custom")]
        } else {
            &[("app", "App"), ("system", "System"), ("mono", "Mono"), ("custom", "Custom")]
        };
        let options: Vec<MetaOption> = presets_for_role
            .iter()
            .map(|(value, key)| {
                let css = presets::font_family_for_preset(value, "", role);
                let font = (!css.is_empty()).then(|| crate::settings::appearance::font_name(&css, cx));
                MetaOption {
                    value,
                    label: t(&format!("settings.appearance.fontPreset{key}")),
                    description: Some(t(&format!("settings.appearance.fontPreset{key}Desc"))),
                    font,
                }
            })
            .collect();
        // A:10275–10278: the reset shows while the family is not the default
        // ('' for Interface, `DEFAULT_DISPLAY_FONT` for Display).
        let default_family = if role == FontRole::Interface { "" } else { presets::DEFAULT_DISPLAY_FONT };
        let resettable = presets::normalize_font_family(saved) != default_family;
        let (id, label) = match role {
            FontRole::Interface => ("interface-font", t("settings.appearance.fontInterface")),
            FontRole::Display => ("display-font", t("settings.appearance.fontDisplay")),
        };
        let custom = preset == "custom";
        let input = ui(|u| u.font_inputs[index].clone());
        let saved_text = saved.clone();
        let font_preview: SharedString =
            if role == FontRole::Interface { theme::ui_font() } else { theme::display_font() };
        div()
            .py(px(4.))
            .border_t_1()
            .border_color(theme::row_divider())
            .flex()
            .flex_col()
            .gap(px(4.))
            .text_color(theme::muted())
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        // `.settings-reset-heading`
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(2.))
                            .text_color(theme::text())
                            .child(div().min_w_0().truncate().child(label))
                            .when(resettable, |el| {
                                el.child(reset_button(SharedString::from(format!("{id}-reset"))).on_click(cx.listener(
                                    move |this, _: &ClickEvent, window, cx| {
                                        this.appearance_reset_font(role, window, cx)
                                    },
                                )))
                            }),
                    )
                    .child(div().w(relative(0.57)).flex_none().child(self.appearance_select_meta(
                        id,
                        preset,
                        options,
                        true,
                        move |this, value, window, cx| this.appearance_pick_font_preset(role, value, window, cx),
                        cx,
                    ))),
            )
            .when(custom, |el| {
                el.child(
                    // `.settings-font-custom-row`
                    div()
                        .mt(px(2.))
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .text_size(ts(10.))
                        .child(t("settings.appearance.fontCustomLabel"))
                        .child(
                            div()
                                .id(SharedString::from(format!("{id}-input")))
                                .test_support()
                                .px(px(8.))
                                .py(px(7.))
                                .border_1()
                                .border_color(theme::line())
                                .rounded(px(6.))
                                .h(px(30.))
                                .flex()
                                .items_center()
                                .overflow_hidden()
                                .bg(alpha(theme::sunken_rgb(), 0.48))
                                .text_color(theme::text())
                                .text_size(ts(11.))
                                .map(|el| match input {
                                    Some(input) => el.child(crate::ui::field_input(&input, ts(14.))),
                                    // Created on first click (needs the window).
                                    None => el
                                        .cursor_text()
                                        .child(if saved_text.is_empty() {
                                            div()
                                                .text_color(theme::muted())
                                                .child(t("settings.appearance.fontPlaceholder"))
                                        } else {
                                            div().child(saved_text.clone())
                                        })
                                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                            this.appearance_ensure_font_input(role, window, cx);
                                        })),
                                }),
                        )
                        .child(
                            // `.settings-font-preview`
                            div()
                                .flex()
                                .items_baseline()
                                .gap(px(8.))
                                .min_h(px(28.))
                                .px(px(8.))
                                .py(px(4.))
                                .border_1()
                                .border_color(theme::line())
                                .rounded(px(6.))
                                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                                .child(div().text_size(ts(9.)).child(t("settings.appearance.fontPreview")))
                                .child(
                                    div()
                                        .text_size(ts(14.))
                                        .line_height(ts(16.8))
                                        .text_color(theme::text())
                                        .font_family(font_preview)
                                        .child("Aa 中文 0123"),
                                ),
                        ),
                )
            })
    }

    fn appearance_ensure_font_input(
        &mut self,
        role: FontRole,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let index = role_index(role);
        if let Some(input) = ui(|u| u.font_inputs[index].clone()) {
            input.update(cx, |state, cx| state.focus(window, cx));
            return input;
        }
        let a = &self.settings.appearance;
        let saved = if role == FontRole::Interface { &a.interface_font_family } else { &a.display_font_family };
        let initial =
            if presets::preset_for_font_family(saved, role) == "custom" { saved.clone() } else { String::new() };
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder(t("settings.appearance.fontPlaceholder")).default_value(initial)
        });
        let sub = cx.subscribe_in(&input, window, move |this, input, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::Change) {
                let family = presets::normalize_font_family(&input.read(cx).value());
                if family.is_empty() {
                    return;
                }
                let a = &mut this.settings.appearance;
                match role {
                    FontRole::Interface => a.interface_font_family = family,
                    FontRole::Display => a.display_font_family = family,
                }
                this.appearance_changed(window, cx);
            }
        });
        input.update(cx, |state, cx| state.focus(window, cx));
        ui(|u| {
            u.font_inputs[index] = Some(input.clone());
            u.subscriptions.push(sub);
        });
        cx.notify();
        input
    }

    /// `handleFontPresetChange`
    /// `resetInterfaceFont` / `resetDisplayFont` (A:10251–10264): preset back
    /// to App default, the custom field cleared, Interface saved as '' and
    /// Display as `DEFAULT_DISPLAY_FONT`.
    fn appearance_reset_font(&mut self, role: FontRole, window: &mut Window, cx: &mut Context<Self>) {
        let index = role_index(role);
        ui(|u| u.custom_font[index] = false);
        if let Some(input) = ui(|u| u.font_inputs[index].clone()) {
            input.update(cx, |state, cx| state.set_value("", window, cx));
        }
        let a = &mut self.settings.appearance;
        match role {
            FontRole::Interface => a.interface_font_family = String::new(),
            FontRole::Display => a.display_font_family = presets::DEFAULT_DISPLAY_FONT.to_string(),
        }
        self.appearance_changed(window, cx);
    }

    fn appearance_pick_font_preset(
        &mut self,
        role: FontRole,
        preset: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = role_index(role);
        ui(|u| u.custom_font[index] = preset == "custom");
        let family = if preset == "custom" {
            let input = self.appearance_ensure_font_input(role, window, cx);
            let family = presets::normalize_font_family(&input.read(cx).value());
            if family.is_empty() {
                cx.notify();
                return;
            }
            family
        } else {
            presets::font_family_for_preset(preset, "", role)
        };
        let a = &mut self.settings.appearance;
        match role {
            FontRole::Interface => a.interface_font_family = family,
            FontRole::Display => a.display_font_family = family,
        }
        self.appearance_changed(window, cx);
    }

    // -------------------------------------------------------------- usage

    /// `.settings-appearance-usage`: the compact total chip, compact detail
    /// tokens, (in Chinese, Japanese and Korean) the compact unit family, the
    /// live token rate and, in a shared sync mode, its scope.
    fn render_appearance_usage(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let scopes = [
            ("all", t("settings.appearance.liveTokenRateScopeAll")),
            ("device", t("settings.appearance.liveTokenRateScopeDevice")),
        ];
        // `liveRateHasScope`
        let has_scope = a.show_live_token_rate && self.settings.sync.hub_mode.is_shared();
        let localizable = tm_core::compact::supports_localized(crate::i18n::resolved_language());
        let units = [
            ("western", t("settings.appearance.compactTokenUnitsWestern")),
            ("localized", t("settings.appearance.compactTokenUnitsLocalized")),
        ];
        card().child(group_header(t("settings.appearance.group.usage"))).child(
            div()
                .mt(px(4.))
                .flex()
                .flex_col()
                .child(settings_row().child(row_title(t("settings.appearance.compactTotalTokens"))).child(
                    switch("compact-total-switch", a.show_compact_total_tokens).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            let a = &mut this.settings.appearance;
                            a.show_compact_total_tokens = !a.show_compact_total_tokens;
                            this.appearance_changed(window, cx);
                        },
                    )),
                ))
                .child(
                    settings_row()
                        .border_t_1()
                        .child(row_title(t("settings.appearance.detailCompactTokens")))
                        .child(switch("detail-compact-switch", a.detail_tokens_use_compact_units).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                let a = &mut this.settings.appearance;
                                a.detail_tokens_use_compact_units = !a.detail_tokens_use_compact_units;
                                crate::shell::set_detail_compact_enabled(a.detail_tokens_use_compact_units);
                                this.appearance_changed(window, cx);
                            }),
                        ))
                        .child(row_desc(t("settings.appearance.detailCompactTokensNote"))),
                )
                .when(localizable, |el| {
                    el.child(
                        settings_row().border_t_1().child(row_title(t("settings.appearance.compactTokenUnits"))).child(
                            self.appearance_select(
                                "compact-units",
                                &a.compact_token_units,
                                &units,
                                false,
                                |this, value, window, cx| {
                                    this.settings.appearance.compact_token_units = value.into();
                                    this.apply_compact_units();
                                    this.appearance_changed(window, cx);
                                },
                                cx,
                            ),
                        ),
                    )
                })
                .child(
                    settings_row()
                        .border_t_1()
                        .child(row_title(t("settings.appearance.liveTokenRate")))
                        .child(switch("live-token-rate-switch", a.show_live_token_rate).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                let a = &mut this.settings.appearance;
                                a.show_live_token_rate = !a.show_live_token_rate;
                                this.appearance_changed(window, cx);
                            },
                        )))
                        .child(row_desc(t("settings.appearance.liveTokenRateNote"))),
                )
                .when(has_scope, |el| {
                    el.child(
                        settings_row()
                            .border_t_1()
                            .child(row_title(t("settings.appearance.liveTokenRateScope")))
                            .child(self.appearance_select(
                                "live-rate-scope",
                                &a.live_token_rate_scope,
                                &scopes,
                                false,
                                |this, value, window, cx| {
                                    this.settings.appearance.live_token_rate_scope = value.into();
                                    this.appearance_changed(window, cx);
                                },
                                cx,
                            )),
                    )
                }),
        )
    }

    // -------------------------------------------------------------- motion

    /// `.settings-appearance-motion`: Reduce Motion (system / on / off) and
    /// the token number animation (`motionPreference.js`,
    /// `tokenNumberAnimation.js`).
    fn render_appearance_motion(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let a = &self.settings.appearance;
        let current = a.reduce_motion.clone();
        let options = [
            ("system", "settings.appearance.motion.system"),
            ("on", "settings.appearance.motion.on"),
            ("off", "settings.appearance.motion.off"),
        ];
        let animations = [
            ("roll", t("settings.appearance.tokenNumberAnimation.roll")),
            ("count", t("settings.appearance.tokenNumberAnimation.count")),
        ];
        card().child(group_header(t("settings.appearance.group.motion"))).child(
            div()
                .mt(px(4.))
                .flex()
                .flex_col()
                .child(
                    settings_row()
                        .child(row_title(t("settings.appearance.reduceMotion")))
                        .child(div().flex().items_center().gap(px(2.)).children(options.map(|(value, key)| {
                            inline_option(
                                SharedString::from(format!("reduce-motion-{value}")),
                                t(key),
                                current == value,
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.settings.appearance.reduce_motion = value.into();
                                    crate::theme::set_reduce_motion_preference(value);
                                    this.appearance_changed(window, cx);
                                },
                            ))
                        })))
                        .child(row_desc(t("settings.appearance.reduceMotionNote"))),
                )
                .child(
                    settings_row().border_t_1().child(row_title(t("settings.appearance.tokenNumberAnimation"))).child(
                        self.appearance_select(
                            "token-number-animation",
                            &a.token_number_animation,
                            &animations,
                            false,
                            |this, value, window, cx| {
                                this.settings.appearance.token_number_animation = value.into();
                                crate::shell::set_number_mode(value);
                                this.appearance_changed(window, cx);
                            },
                            cx,
                        ),
                    ),
                ),
        )
    }

    // -------------------------------------------------------------- vendors

    /// `#themeVendorGroup`: the Vendor Colours accordion (note, reset to
    /// brand, one swatch row per vendor + "Other tools").
    fn render_appearance_vendors(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = ui(|u| u.vendors_open);
        let picker_key = ui(|u| u.picker.as_ref().filter(|p| p.vendor).map(|p| p.key));
        let overrides =
            crate::settings::appearance::extra::normalized_overrides(&self.settings.appearance.vendor_colors);
        card()
            .child(accordion_toggle(
                "theme-vendor-toggle",
                t("settings.appearance.vendorTitle"),
                open,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    ui(|u| {
                        u.vendors_open = !u.vendors_open;
                        u.picker = None;
                    });
                    cx.notify();
                }),
            ))
            .when(open, |el| {
                let rows = crate::settings::appearance::extra::picker_ids()
                    .into_iter()
                    .enumerate()
                    .map(|(i, id)| {
                        let value = overrides
                            .get(id)
                            .and_then(|v| presets::parse_hex(v))
                            .unwrap_or_else(|| crate::settings::appearance::extra::brand_color(id));
                        let overridden = overrides.contains_key(id);
                        let open = picker_key == Some(id);
                        div()
                            .flex()
                            .flex_col()
                            .when(i > 0, |el| el.border_t_1().border_color(theme::row_divider()))
                            .child(
                                // `.vendor-color-row`
                                div()
                                    .min_h(px(32.))
                                    .flex()
                                    .items_center()
                                    .justify_between()
                                    .gap(px(8.))
                                    .text_color(theme::text())
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .gap(px(2.))
                                            .min_w_0()
                                            .child(div().min_w_0().truncate().child(vendor_name(id)))
                                            .when(overridden, |el| {
                                                el.child(
                                                    reset_button(SharedString::from(format!(
                                                        "vendor-color-reset-{id}"
                                                    )))
                                                    .on_click(
                                                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                                                            ui(|u| u.picker = None);
                                                            this.settings.appearance.vendor_colors.remove(id);
                                                            this.appearance_changed(window, cx);
                                                        }),
                                                    ),
                                                )
                                            }),
                                    )
                                    .child(
                                        div()
                                            .relative()
                                            .flex_none()
                                            .child(
                                                swatch(
                                                    SharedString::from(format!("vendor-color-{id}")),
                                                    id,
                                                    vendor_name(id),
                                                    value,
                                                    open,
                                                    cx,
                                                )
                                                .on_click(cx.listener(
                                                    move |this, click: &ClickEvent, window, cx| {
                                                        this.appearance_open_picker(
                                                            PaletteSlot::Manual,
                                                            id,
                                                            value,
                                                            true,
                                                            click,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                )),
                                            )
                                            .when(open, |el| el.child(self.render_appearance_color_picker(cx))),
                                    ),
                            )
                    })
                    .collect::<Vec<_>>();
                el.child(
                    div()
                        .mt(px(8.))
                        .flex()
                        .items_start()
                        .justify_between()
                        .gap(px(8.))
                        .child(note(t("settings.appearance.vendorNote")).flex_1().min_w_0())
                        .child(header_action("vendor-reset-all", "↺").on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                ui(|u| u.picker = None);
                                this.settings.appearance.vendor_colors.clear();
                                this.appearance_changed(window, cx);
                            },
                        ))),
                )
                .child(div().mt(px(4.)).flex().flex_col().children(rows))
            })
    }

    // -------------------------------------------------------------- advanced

    /// `#appearanceLegacyGroup`: Live Indicator, Tool Icons and Use Title
    /// Icon (Swap Settings & Refresh waits for the refresh button, M7).
    fn render_appearance_advanced(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = ui(|u| u.advanced_open);
        let icons = self.settings.show_tool_icons;
        let live_dot = self.settings.appearance.show_live_dot;
        let title_icon = self.settings.appearance.title_icon_only;
        // `settingsInTitlebar` (M7a).
        let swap = self.settings.window.settings_in_titlebar;
        card()
            .child(accordion_toggle(
                "appearance-advanced-toggle",
                t("settings.advanced.title"),
                open,
                cx.listener(|_, _: &ClickEvent, _, cx| {
                    ui(|u| u.advanced_open = !u.advanced_open);
                    cx.notify();
                }),
            ))
            .when(open, |el| {
                el.child(
                    settings_row().mt(px(8.)).child(row_title(t("settings.appearance.swapSettingsRefresh"))).child(
                        switch("swap-settings-refresh-switch", swap).on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                let w = &mut this.settings.window;
                                w.settings_in_titlebar = !w.settings_in_titlebar;
                                this.save_settings();
                                cx.notify();
                            },
                        )),
                    ),
                )
                .child(settings_row().border_t_1().child(row_title(t("settings.appearance.liveIndicator"))).child(
                    switch("live-dot-switch", live_dot).on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let a = &mut this.settings.appearance;
                        a.show_live_dot = !a.show_live_dot;
                        this.appearance_changed(window, cx);
                    })),
                ))
                .child(settings_row().border_t_1().child(row_title(t("settings.appearance.toolIcons"))).child(
                    switch("tool-icons-switch", icons).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.settings.show_tool_icons = !this.settings.show_tool_icons;
                        this.save_settings();
                        cx.notify();
                    })),
                ))
                .child(
                    settings_row().border_t_1().child(row_title(t("settings.appearance.titleIcon"))).child(
                        switch("title-icon-switch", title_icon).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                let a = &mut this.settings.appearance;
                                a.title_icon_only = !a.title_icon_only;
                                this.appearance_changed(window, cx);
                            },
                        )),
                    ),
                )
            })
    }

    // -------------------------------------------------------------- select

    /// A `.select-control-trigger` with its popup of options.
    fn appearance_select(
        &self,
        id: &'static str,
        value: &str,
        options: &[(&'static str, SharedString)],
        full: bool,
        on_pick: impl Fn(&mut Self, &'static str, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let options: Vec<MetaOption> = options
            .iter()
            .map(|(v, l)| MetaOption { value: v, label: l.clone(), description: None, font: None })
            .collect();
        self.appearance_select_meta(id, value, options, full, on_pick, cx)
    }

    /// The select with `getOptionMeta` (appSelects.js:23–29): a description
    /// line and, for the font presets, each option drawn in its own font.
    fn appearance_select_meta(
        &self,
        id: &'static str,
        value: &str,
        options: Vec<MetaOption>,
        full: bool,
        on_pick: impl Fn(&mut Self, &'static str, &mut Window, &mut Context<Self>) + Clone + 'static,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let has_descriptions = options.iter().any(|o| o.description.is_some());
        let open = ui(|u| u.open_select == Some(id));
        let label = options.iter().find(|o| o.value == value).map(|o| o.label.clone()).unwrap_or_default();
        let trigger = div()
            .id(SharedString::from(format!("{id}-select")))
            .test_support()
            .map(|el| crate::ui::popover_trigger(el, id))
            .flex()
            .items_center()
            .gap(px(7.))
            .px(px(9.))
            .py(px(5.))
            .border_1()
            .rounded(px(8.))
            .cursor_pointer()
            .text_color(theme::text())
            .text_size(ts(11.))
            .map(|el| {
                if open {
                    el.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.08))
                } else {
                    el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), 0.05))
                }
            })
            .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.08)))
            .child(div().flex_1().min_w_0().truncate().child(label))
            .child(svg().path(ui_icon("actions", "chevron-down")).size(px(12.)).flex_none().text_color(theme::muted()))
            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                ui(|u| {
                    u.open_select = if u.open_select == Some(id) { None } else { Some(id) };
                });
                cx.notify();
            }));
        let popup = open.then(|| {
            let items = options.into_iter().map(|option| {
                let v = option.value;
                let selected = v == value;
                let on_pick = on_pick.clone();
                // `.select-control-option`
                div()
                    .id(SharedString::from(format!("{id}-option-{v}")))
                    .test_support()
                    .min_h(px(26.))
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .justify_center()
                    .px(px(8.))
                    .py(px(if option.description.is_some() { 6. } else { 4. }))
                    .rounded(px(5.))
                    .map(crate::native::glass_chrome::menu_item)
                    .cursor_pointer()
                    .text_size(ts(11.))
                    .map(|el| {
                        if selected {
                            el.bg(alpha(theme::accent_rgb(), 0.12)).text_color(theme::accent())
                        } else {
                            el.text_color(theme::text()).hover(|s| s.bg(alpha(theme::overlay_rgb(), 0.07)))
                        }
                    })
                    .child(div().when_some(option.font.clone(), |el, f| el.font_family(f)).child(option.label.clone()))
                    .when_some(option.description.clone(), |el, d| {
                        // `.select-control-option-description`
                        el.child(
                            div().text_size(ts(9.5)).line_height(relative(1.45)).text_color(theme::muted()).child(d),
                        )
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        ui(|u| u.open_select = None);
                        on_pick(this, v, window, cx);
                        cx.notify();
                    }))
            });
            deferred(
                div().absolute().top_full().right_0().child(
                    popup_surface()
                        .map(crate::native::glass_chrome::menu_padding)
                        .id(SharedString::from(format!("{id}-popup")))
                        .occlude()
                        .mt(px(4.))
                        .min_w(px(150.))
                        .when(has_descriptions, |el| el.w(px(220.)))
                        .p(px(4.))
                        .flex()
                        .flex_col()
                        .children(items)
                        .map(|el| {
                            crate::ui::popover_outside(
                                el,
                                id,
                                cx.listener(move |_, _: &MouseDownEvent, _, cx| {
                                    ui(|u| {
                                        if u.open_select == Some(id) {
                                            u.open_select = None;
                                        }
                                    });
                                    cx.notify();
                                }),
                            )
                        }),
                ),
            )
            .with_priority(1)
        });
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_none()
            .map(|el| if full { el.w_full() } else { el.max_w(relative(0.58)).min_w(px(96.)) })
            .child(trigger)
            .children(popup)
    }
}

// ------------------------------------------------------------------ helpers

/// One `appearance_select_meta` option (`getOptionMeta`).
struct MetaOption {
    value: &'static str,
    label: SharedString,
    description: Option<SharedString>,
    font: Option<SharedString>,
}

/// A pointer area reporting the pointer as fractions (0–1) of its bounds on
/// press and drag; the settings are saved when the drag ends.
fn drag_area(
    id: &'static str,
    cx: &mut Context<TokenMonitor>,
    on_move: impl Fn(&mut TokenMonitor, f32, f32, &mut Window, &mut Context<TokenMonitor>) + Clone + 'static,
) -> ObservedElement<Stateful<Div>> {
    let fractions = |bounds: Bounds<Pixels>, position: Point<Pixels>| {
        let x = ((position.x - bounds.left()) / bounds.size.width.max(px(1.))).clamp(0.0, 1.0);
        let y = ((position.y - bounds.top()) / bounds.size.height.max(px(1.))).clamp(0.0, 1.0);
        (x, y)
    };
    let on_down = on_move.clone();
    div()
        .id(id)
        .test_support()
        .child(canvas(move |bounds, _, _| ui(|u| u.bounds.insert(id, bounds)), |_, _, _, _| {}).absolute().size_full())
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                let Some(bounds) = ui(|u| {
                    u.dragging = Some(id);
                    u.bounds.get(id).copied()
                }) else {
                    return;
                };
                let (x, y) = fractions(bounds, event.position);
                on_down(this, x, y, window, cx);
            }),
        )
        .on_drag(AreaDrag(id), |_, _, _, cx| cx.new(|_| DragGhost))
        .on_drag_move(cx.listener(move |this, event: &DragMoveEvent<AreaDrag>, window, cx| {
            if event.drag(cx).0 != id {
                return;
            }
            let (x, y) = fractions(event.bounds, event.event.position);
            on_move(this, x, y, window, cx);
        }))
        .on_mouse_up(MouseButton::Left, cx.listener(move |this, _: &MouseUpEvent, _, cx| end_drag(this, id, cx)))
        .on_mouse_up_out(MouseButton::Left, cx.listener(move |this, _: &MouseUpEvent, _, cx| end_drag(this, id, cx)))
}

fn end_drag(this: &mut TokenMonitor, id: &'static str, cx: &mut Context<TokenMonitor>) {
    if ui(|u| u.dragging.take_if(|d| *d == id)).is_some() {
        this.save_settings();
        cx.notify();
    }
}

/// `.settings-subgroup` as an appearance card.
fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .px(px(10.))
        .py(px(8.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(12.))
        .bg(alpha(theme::panel_rgb(), 0.22))
}

/// `.settings-group-header` (small uppercase label).
fn group_header(text: SharedString) -> Div {
    div().text_size(ts(9.)).text_color(theme::muted()).opacity(0.9).child(text.to_uppercase())
}

/// `.settings-item`; consecutive rows are separated by a hairline.
fn settings_row() -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x(px(12.))
        .gap_y(px(3.))
        .min_h(px(32.))
        .py(px(5.))
        .text_color(theme::text())
        .text_size(ts(11.))
        .border_color(theme::row_divider())
}

fn row_title(text: SharedString) -> Div {
    div().flex_1().min_w_0().text_color(theme::text()).child(text)
}

/// `.settings-item-desc`: a full-width second line.
fn row_desc(text: SharedString) -> Div {
    div().w_full().pb(px(2.)).text_size(ts(9.5)).line_height(ts(14.25)).text_color(theme::muted()).child(text)
}

/// `.settings-note`
fn note(text: SharedString) -> Div {
    div().text_size(ts(10.)).line_height(ts(14.5)).text_color(theme::muted()).child(text)
}

/// `.cursor-settings-toggle`: label + chevron.
fn accordion_toggle(
    id: &'static str,
    label: SharedString,
    open: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .cursor_pointer()
        .text_size(ts(11.))
        .line_height(ts(14.85))
        .text_color(theme::muted())
        .hover(|s| s.text_color(theme::text()))
        .child(label)
        .child(
            svg()
                .path(ui_icon("actions", "chevron-down"))
                .size(px(12.))
                .flex_none()
                .text_color(theme::muted())
                .with_transformation(Transformation::rotate(radians(if open { std::f32::consts::PI } else { 0. }))),
        )
        .on_click(on_click)
}

/// A Vendor Colours row label (`vendorLabel`, `vendorDefault`).
fn vendor_name(id: &str) -> SharedString {
    if id == "default" {
        t("settings.appearance.vendorDefault")
    } else {
        crate::settings::appearance::extra::vendor_label(id).into()
    }
}

/// `.color-picker-swatch`: it opens the picker for `key`.
fn swatch(
    id: SharedString,
    key: &'static str,
    label: SharedString,
    value: u32,
    open: bool,
    cx: &mut App,
) -> ObservedElement<Stateful<Div>> {
    let focus = swatch_focus(key, cx);
    div()
        .id(id)
        .test_support()
        .role(Role::Button)
        .aria_label(label)
        .aria_expanded(open)
        .map(|el| crate::ui::popover_trigger(el, picker_popover(key)))
        .relative()
        .track_focus(&focus)
        .child(crate::ui::focus_outline(&focus, 6.))
        .flex_none()
        .w(px(32.))
        .h(px(24.))
        .p(px(3.))
        .border_1()
        .rounded(px(6.))
        .cursor_pointer()
        .border_color(if open { theme::line_strong() } else { theme::line() })
        .hover(|s| s.border_color(theme::line_strong()))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .child(div().size_full().border_1().border_color(alpha(theme::line_rgb(), 0.18)).rounded(px(3.)).bg(rgb(value)))
}

/// `.inline-option` (a radio pill).
fn inline_option(id: SharedString, label: SharedString, checked: bool) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .px(px(10.))
        .py(px(4.))
        .rounded_full()
        .text_size(ts(11.))
        .cursor_pointer()
        .map(|el| {
            if checked {
                el.bg(alpha(theme::overlay_rgb(), 0.12)).text_color(theme::text())
            } else {
                el.text_color(theme::muted()).hover(|s| s.text_color(theme::text()))
            }
        })
        .child(label)
}

/// A settings text button (`.background-image-actions button`).
fn text_button(id: &'static str, label: SharedString, disabled: bool) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex_none()
        .min_h(px(26.))
        .flex()
        .items_center()
        .px(px(7.))
        .py(px(4.))
        .border_1()
        .border_color(theme::line())
        .rounded(px(6.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .text_size(ts(11.))
        .text_color(theme::text())
        .map(|el| {
            if disabled { el.opacity(0.5) } else { el.cursor_pointer().hover(|s| s.border_color(theme::line_strong())) }
        })
        .child(label)
}

/// `.tool-header-action`: a 24px glyph button.
fn header_action(id: &'static str, glyph: &'static str) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(24.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(transparent_black())
        .rounded(px(6.))
        .cursor_pointer()
        .text_size(px(16.))
        .text_color(theme::muted())
        .hover(|s| {
            s.border_color(theme::line_strong())
                .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
                .text_color(theme::text())
        })
        .child(glyph)
}

/// `.hub-secret-row .icon-button`
fn icon_button(id: &'static str, glyph: &'static str) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .size(px(30.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(theme::line())
        .rounded(px(7.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .cursor_pointer()
        .text_size(px(13.))
        .text_color(theme::text())
        .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
        .child(glyph)
}

/// `.settings-reset-button`: the undo mark.
fn reset_button(id: SharedString) -> ObservedElement<Stateful<Div>> {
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
        .child(svg().path(ui_icon("actions", "undo-2")).size(px(10.)).text_color(theme::muted()))
}

/// The iOS-style switch (`.checkbox-label > input[type=checkbox]`).
fn switch(id: &'static str, on: bool) -> ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .relative()
        .flex_none()
        .w(px(34.))
        .h(px(20.))
        .border_1()
        .rounded_full()
        .cursor_pointer()
        .map(|el| {
            if on {
                el.border_color(alpha(theme::accent_rgb(), 0.5)).bg(alpha(theme::accent_rgb(), 0.88))
            } else {
                el.border_color(alpha(theme::line_rgb(), 0.16)).bg(alpha(theme::sunken_rgb(), 0.55))
            }
        })
        .child(
            div()
                .absolute()
                .top(px(2.))
                .left(px(if on { 16. } else { 2. }))
                .size(px(14.))
                .rounded_full()
                .bg(if on { rgb(theme::panel_rgb()) } else { theme::muted() })
                .shadow(vec![BoxShadow {
                    color: hsla(0., 0., 0., 0.35),
                    offset: point(px(0.), px(1.)),
                    blur_radius: px(2.),
                    spread_radius: px(0.),
                    inset: false,
                }]),
        )
}

/// The shared popup surface (`.select-control-popup`, `.appearance-color-picker`).
fn popup_surface() -> Div {
    div()
        .border_1()
        .border_color(alpha(theme::line_rgb(), 0.22))
        .rounded(px(7.))
        .bg(alpha(theme::glass_rgb(), 0.96))
        .shadow(vec![BoxShadow {
            color: hsla(0., 0., 0., 0.2),
            offset: point(px(0.), px(10.)),
            blur_radius: px(28.),
            spread_radius: px(0.),
            inset: false,
        }])
        .map(crate::native::glass_chrome::popup)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn picker_keys_step_and_stop_at_the_edges() {
        let at = Hsv { hue: 200., saturation: 0.5, value: 0.95 };
        let step = |key: &str, shift: bool| plane_key(at, key, shift).map(|h| (h.saturation, h.value));
        assert_eq!(step("left", false), Some((0.475, 0.95)));
        assert_eq!(step("right", true), Some((0.6, 0.95)));
        assert_eq!(step("up", true), Some((0.5, 1.)));
        assert_eq!(step("tab", false), None);
        assert_eq!(hue_key(200.7, "right"), Some(201.));
        assert_eq!(hue_key(0., "left"), Some(0.));
        assert_eq!(hue_key(359., "up"), Some(359.));
        assert_eq!(hue_key(10., "end"), Some(359.));
        assert_eq!(hue_key(10., "pageup"), Some(46.));
        assert_eq!(hue_key(10., "enter"), None);
    }
}
