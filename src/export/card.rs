//! `.settings-export-block` (Settings → Collection): the auto-export
//! switch with its status pill, the folder row and frequency select while
//! on, and the manual export button (`styles.css` `.export-*`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::{DEFAULT_INTERVAL_MS, INTERVALS_MS, with};
use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{
    OnAct, SelectOption, group_header, item_title, note, page_card, settings_item, switch,
};
use crate::theme::{self, alpha};

/// A `.settings-actions` button.
fn action_button(
    id: &'static str,
    label: SharedString,
    enabled: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex_none()
        .min_h(px(27.))
        .px(px(10.))
        .flex()
        .items_center()
        .border_1()
        .border_color(theme::line())
        .rounded(px(7.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .text_size(theme::ts(11.))
        .text_color(theme::text())
        .map(|el| {
            if enabled {
                el.cursor_pointer()
                    .hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
            } else {
                el.opacity(0.5)
            }
        })
        .child(label)
}

impl TokenMonitor {
    pub(crate) fn render_data_export(&mut self, cx: &mut Context<Self>) -> Div {
        let on = self.settings.export_auto_enabled;
        let dir = self.settings.export_dir.clone();
        let toggle = switch("export-auto", on, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
            this.settings.export_auto_enabled = !this.settings.export_auto_enabled;
            this.save_settings();
            cx.notify();
        }));
        // `.export-status-pill` beside the title (`.settings-item-heading`).
        let active = on && !dir.is_empty();
        let pill = on.then(|| {
            let success = theme::success();
            div()
                .min_w_0()
                .px(px(5.))
                .py(px(1.))
                .border_1()
                .rounded_full()
                .text_size(theme::ts(9.))
                .line_height(relative(1.25))
                .truncate()
                .map(|el| {
                    if active {
                        el.border_color(Rgba { a: 0.5, ..success }).bg(Rgba { a: 0.08, ..success }).text_color(success)
                    } else {
                        el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), 0.045)).text_color(theme::muted())
                    }
                })
                .child(t(if active { "settings.export.statusActive" } else { "settings.export.statusNeedsFolder" }))
        });
        let heading = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_w_0()
            .child(div().flex_none().child(t("settings.export.autoLabel")))
            .children(pill);
        let details = on.then(|| {
            let pick = action_button("export-pick-dir", t("settings.export.pickDir"), true)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.pick_export_dir(cx)));
            let interval = self.settings.export_interval_ms;
            let reset: Option<(&'static str, OnAct)> = (interval != DEFAULT_INTERVAL_MS).then_some((
                "reset-export-interval",
                (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                    this.set_export_interval(DEFAULT_INTERVAL_MS, cx)
                }) as OnAct,
            ));
            let title = item_title(t("settings.export.interval"), reset, cx);
            let options = INTERVALS_MS
                .iter()
                .zip(["30s", "1m", "5m", "15m", "30m", "60m"])
                .map(|(ms, key)| SelectOption::new(ms.to_string(), t(&format!("settings.export.interval.{key}"))))
                .collect();
            let select = self.render_select(
                "export-interval",
                &interval.to_string(),
                options,
                |this, value, _, cx| this.set_export_interval(value.parse().unwrap_or(DEFAULT_INTERVAL_MS), cx),
                cx,
            );
            // `.export-auto-details`
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .child(
                    // `.export-dir-row`
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .min_w_0()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(theme::ts(11.))
                                .text_color(theme::muted())
                                .child(if dir.is_empty() {
                                    t("settings.export.noFolder").to_string()
                                } else {
                                    dir.clone()
                                }),
                        )
                        .child(pick),
                )
                .child(settings_item(title, select, false).min_h(px(34.)).py(px(3.)))
        });
        let (busy, label) = with(|e| {
            let label = e
                .manual_label
                .filter(|(_, at)| at.elapsed() < std::time::Duration::from_millis(1600))
                .map_or("settings.export.manualNow", |(k, _)| k);
            (e.manual_busy, label)
        });
        let manual = action_button("export-now", t(label), !busy)
            .when(!busy, |el| el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.export_now(cx))));
        let details_shown = details.is_some();
        page_card()
            .child(group_header(t("settings.export.title")))
            .child(settings_item(heading, toggle, false).mt(px(4.)).min_h(px(34.)).py(px(3.)))
            .children(details)
            .child(
                // `.export-manual-row`; a rule above it while details show.
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .when(details_shown, |el| el.mt(px(8.)).pt(px(5.)).border_t_1().border_color(theme::line()))
                    .child(note("CSV / JSON").flex_1().min_w_0())
                    .child(manual),
            )
    }

    /// `pickExportDir` → `exportDir`.
    fn pick_export_dir(&mut self, cx: &mut Context<Self>) {
        let picked =
            cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: None });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else { return };
            let Some(dir) = paths.into_iter().next() else { return };
            let _ = this.update(cx, |this, cx| {
                this.settings.export_dir = dir.to_string_lossy().into_owned();
                this.save_settings();
                cx.notify();
            });
        })
        .detach();
    }

    fn set_export_interval(&mut self, ms: u64, cx: &mut Context<Self>) {
        self.settings.export_interval_ms = ms;
        self.save_settings();
        cx.notify();
    }
}
