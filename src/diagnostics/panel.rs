//! `renderer/diagnosticsPanel.js` + `.about-settings-diagnostics` /
//! `.diagnostic-*` (`styles.css`): the Diagnostics link opens the details —
//! Generate report, then Copy report / View report / Regenerate, the
//! privacy note, the status line and the monospace preview.
//!
//! Upstream nests this in the About card; the rest of About (identity,
//! star, website and issue links) is M11's settings work, so the link and
//! details sit in their own card for now.

use std::cell::RefCell;

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings_panel::controls::page_card;
use crate::theme::{self, alpha};

#[derive(Default)]
struct PanelState {
    busy: bool,
    details_open: bool,
    text: String,
    generated_at: String,
    preview_open: bool,
    status_key: &'static str,
    /// `success` | `error` | empty.
    status_tone: &'static str,
}

thread_local! {
    static STATE: RefCell<PanelState> = RefCell::new(PanelState::default());
}

fn with<R>(f: impl FnOnce(&mut PanelState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// `generatedTime()`: `toLocaleTimeString(locale, 2-digit h:m:s)`.
fn generated_time(iso: &str) -> String {
    let Some(ms) = super::js::parse_date(iso) else { return iso.to_string() };
    let Some(at) = chrono::DateTime::from_timestamp_millis(ms) else { return iso.to_string() };
    let local = at.with_timezone(&chrono::Local);
    let locale = crate::i18n::resolved_language();
    // en-US uses the 12-hour clock; the other app locales use 24-hour.
    if locale == "en" { local.format("%I:%M:%S %p").to_string() } else { local.format("%H:%M:%S").to_string() }
}

/// `statusText()`
fn status_text(s: &PanelState) -> String {
    if s.status_key.is_empty() {
        return String::new();
    }
    if s.status_key == "settings.about.diagnostics.generated" {
        return t_with(s.status_key, &[("time", &generated_time(&s.generated_at))]).to_string();
    }
    t(s.status_key).to_string()
}

/// `button` in `.diagnostic-actions` (10px); `link` = `.inline-link`.
fn action(id: &'static str, label: SharedString, link: bool, disabled: bool) -> Stateful<Div> {
    let el = div().id(id).flex_none().text_size(theme::ts(10.));
    let el = if link {
        el.text_color(theme::accent()).when(!disabled, |el| el.hover(|s| s.underline()))
    } else {
        el.px(px(9.))
            .min_h(px(24.))
            .flex()
            .items_center()
            .border_1()
            .border_color(theme::line())
            .rounded(px(7.))
            .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
            .text_color(theme::text())
            .when(!disabled, |el| {
                el.hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
            })
    };
    el.map(|el| if disabled { el.opacity(0.45) } else { el.cursor_pointer() }).child(label)
}

impl TokenMonitor {
    /// `ensureReport({ force, openPreview })`
    fn ensure_diagnostic_report(&mut self, force: bool, open_preview: bool, cx: &mut Context<Self>) {
        if with(|s| s.busy) {
            return;
        }
        if !force && with(|s| !s.text.is_empty()) {
            with(|s| {
                s.details_open = true;
                if open_preview {
                    s.preview_open = true;
                }
            });
            cx.notify();
            return;
        }
        with(|s| {
            s.details_open = true;
            s.busy = true;
            s.status_key = "settings.about.diagnostics.generating";
            s.status_tone = "";
        });
        cx.notify();
        let task = self.generate_diagnostic_report(cx);
        cx.spawn(async move |this, cx| {
            let report = task.await;
            // Driver builds only: `TOKEN_MONITOR_DIAGNOSTIC_DUMP=<file>`
            // receives the report text, so it can be checked without the
            // user's clipboard.
            #[cfg(feature = "driver")]
            if let Some(path) = std::env::var_os("TOKEN_MONITOR_DIAGNOSTIC_DUMP") {
                let _ = std::fs::write(path, &report.text);
            }
            with(|s| {
                s.busy = false;
                if report.text.is_empty() {
                    s.status_key = "settings.about.diagnostics.error";
                    s.status_tone = "error";
                } else {
                    s.text = report.text;
                    s.generated_at = report.generated_at;
                    s.preview_open = open_preview;
                    s.status_key = "settings.about.diagnostics.generated";
                    s.status_tone = "success";
                }
            });
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    /// `copyReport()`
    fn copy_diagnostic_report(&mut self, cx: &mut Context<Self>) {
        let text = with(|s| (!s.busy && !s.text.is_empty()).then(|| s.text.clone()));
        let Some(text) = text else { return };
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        with(|s| {
            s.status_key = "settings.about.diagnostics.copied";
            s.status_tone = "success";
        });
        cx.notify();
    }

    /// The Diagnostics link and its details.
    pub(crate) fn render_diagnostics_card(&mut self, cx: &mut Context<Self>) -> Div {
        let (busy, open, has_report, preview_open, status, tone, text) = with(|s| {
            (s.busy, s.details_open, !s.text.is_empty(), s.preview_open, status_text(s), s.status_tone, s.text.clone())
        });
        // `.about-settings-link-diagnostics`
        let toggle = div()
            .id("diagnostic-toggle")
            .test_support()
            .flex()
            .items_center()
            .gap(px(4.))
            .text_size(theme::ts(10.))
            .text_color(theme::accent())
            .map(|el| if busy { el.opacity(0.45) } else { el.cursor_pointer().hover(|s| s.underline()) })
            .child(
                svg()
                    .path(crate::assets::ui_icon("actions", "stethoscope"))
                    .size(px(11.))
                    .flex_none()
                    .text_color(theme::accent()),
            )
            .child(t("settings.about.diagnostics.toggle"))
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                // `toggleDetails()`
                with(|s| {
                    if s.busy {
                        return;
                    }
                    s.details_open = !s.details_open;
                    if !s.details_open {
                        s.preview_open = false;
                    }
                });
                cx.notify();
            }));
        let details = open.then(|| {
            let generate = (!has_report).then(|| {
                action(
                    "generate-diagnostic",
                    t(if busy {
                        "settings.about.diagnostics.generating"
                    } else {
                        "settings.about.diagnostics.generate"
                    }),
                    false,
                    busy,
                )
                .test_support()
                .when(!busy, |el| {
                    el.on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.ensure_diagnostic_report(false, true, cx)),
                    )
                })
            });
            let after =
                has_report.then(|| {
                    [
                        action("copy-diagnostic", t("settings.about.diagnostics.copy"), false, busy)
                            .test_support()
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_diagnostic_report(cx)))
                            })
                            .into_any_element(),
                        action(
                            "preview-diagnostic",
                            t(if preview_open {
                                "settings.about.diagnostics.hidePreview"
                            } else {
                                "settings.about.diagnostics.preview"
                            }),
                            true,
                            busy,
                        )
                        .test_support()
                        .when(!busy, |el| {
                            el.on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                with(|s| s.preview_open = !s.preview_open);
                                cx.notify();
                            }))
                        })
                        .into_any_element(),
                        action("regenerate-diagnostic", t("settings.about.diagnostics.regenerate"), true, busy)
                            .test_support()
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.ensure_diagnostic_report(true, true, cx)
                                }))
                            })
                            .into_any_element(),
                    ]
                });
            let preview = (preview_open && has_report).then(|| {
                // `.diagnostic-preview`
                div()
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .min_w_0()
                    .child(
                        div()
                            .text_size(theme::ts(9.))
                            .text_color(theme::muted())
                            .child(t("settings.about.diagnostics.previewTitle").to_uppercase()),
                    )
                    .child(
                        // `#diagnosticReportText`
                        div()
                            .id("diagnostic-report-text")
                            .test_support()
                            .max_h(px(260.))
                            .overflow_scroll()
                            .p(px(8.))
                            .border_1()
                            .border_color(alpha(theme::line_rgb(), 0.12))
                            .rounded(px(7.))
                            .bg(alpha(theme::overlay_rgb(), 0.18))
                            .text_color(theme::muted())
                            .font_family("Menlo")
                            .text_size(theme::ts(8.))
                            .line_height(relative(1.45))
                            .whitespace_nowrap()
                            .children(
                                text.lines()
                                    .map(|l| div().child(if l.is_empty() { " ".to_string() } else { l.to_string() })),
                            ),
                    )
            });
            // `.about-settings-diagnostics`
            div()
                .mt(px(11.))
                .pt(px(10.))
                .border_t_1()
                .border_color(alpha(theme::line_rgb(), 0.10))
                .flex()
                .flex_col()
                .gap(px(6.))
                .min_w_0()
                .child(
                    div()
                        .text_size(theme::ts(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(t("settings.about.diagnostics.title")),
                )
                .child(
                    div()
                        .text_size(theme::ts(10.))
                        .text_color(theme::muted())
                        .child(t("settings.about.diagnostics.description")),
                )
                .child(
                    // `.diagnostic-actions`
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap_x(px(12.))
                        .gap_y(px(6.))
                        .children(generate)
                        .children(after.into_iter().flatten()),
                )
                .child(
                    // `.diagnostic-privacy-note`
                    div()
                        .text_size(theme::ts(9.))
                        .line_height(relative(1.35))
                        .text_color(theme::muted())
                        .child(t("settings.about.diagnostics.privacy")),
                )
                .child(
                    // `.diagnostic-status`
                    div()
                        .id("diagnostic-status")
                        .test_support()
                        .min_h(px(13.))
                        .text_size(theme::ts(9.))
                        .text_color(match tone {
                            "success" => theme::success(),
                            "error" => theme::red(),
                            _ => theme::muted(),
                        })
                        .child(status),
                )
                .children(preview)
        });
        page_card()
            .child(div().flex().flex_wrap().items_center().gap_x(px(14.)).gap_y(px(6.)).child(toggle))
            .children(details)
    }
}
