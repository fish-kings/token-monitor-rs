//! The footer update pill and its card (upstream `renderAppUpdatePill`,
//! `renderAppUpdatePopover`, `buildAppUpdateReleaseHistoryNodes` in
//! `renderer/app.js`, `#appUpdatePill` / `#appUpdatePopover` in
//! `index.html`, `.update-pill*` / `.app-update-popover*` in `styles.css`).
//!
//! This build only checks (nothing downloads or installs), so the pill is
//! always in upstream's `release` status: the download glyph with its dot,
//! and a click opens the release page. Hovering opens the card (250ms) with
//! "vX is available", "You have vY", the release notes for the UI locale and
//! "Dismiss this version"; leaving closes it (150ms).

use std::time::Duration;

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::CURRENT_VERSION;
use super::release::{self, Latest};
use crate::app::TokenMonitor;
use crate::assets::ui_icon;
use crate::i18n::{t, t_with};
use crate::theme::{self, alpha};

/// `APP_UPDATE_CARD_OPEN_DELAY_MS` / `APP_UPDATE_CARD_CLOSE_DELAY_MS`.
const CARD_OPEN_DELAY_MS: u64 = 250;
const CARD_CLOSE_DELAY_MS: u64 = 150;

#[derive(Default)]
pub struct CardState {
    pub open: bool,
    timer: Option<Task<()>>,
}

impl TokenMonitor {
    /// The latest release when the notice shows (`showUpdateNotice`).
    pub(crate) fn update_notice(&self) -> Option<Latest> {
        let s = &self.settings.app_update;
        let latest = s.last_known_latest.as_ref()?;
        release::availability(CURRENT_VERSION, Some(latest), s.dismissed_version.as_deref())
            .show_update_notice
            .then(|| latest.clone())
    }

    /// `scheduleAppUpdatePopoverOpen` / `scheduleAppUpdatePopoverClose`.
    fn schedule_update_card(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.update_card.open == open {
            self.update_card.timer = None;
            return;
        }
        let delay = if open { CARD_OPEN_DELAY_MS } else { CARD_CLOSE_DELAY_MS };
        self.update_card.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(delay)).await;
            let _ = this.update(cx, |this, cx| {
                this.update_card.timer = None;
                this.update_card.open = open;
                cx.notify();
            });
        }));
    }

    /// `#appUpdatePill` (`.update-pill-action[data-status="release"]`).
    pub(crate) fn render_update_pill(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let Some(latest) = self.update_notice() else {
            self.update_card = CardState::default();
            return None;
        };
        let blue = theme::blue_rgb();
        let url = latest.html_url.clone();
        let label = t("settings.appUpdate.viewRelease");
        let pill = div()
            .id("app-update-pill")
            .test_support()
            .relative()
            .flex_none()
            .w(px(34.))
            .h(px(30.))
            .flex()
            .items_center()
            .justify_center()
            .border_1()
            .rounded(px(7.))
            .border_color(alpha(blue, 0.34))
            .bg(alpha(blue, 0.1))
            .text_color(theme::blue())
            .map(|el| crate::native::glass_chrome::capsule(el, false))
            .cursor_pointer()
            .hover(|s| s.bg(alpha(blue, 0.17)).border_color(alpha(blue, 0.52)))
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.schedule_update_card(*hovered, cx)))
            .on_click(move |_, _, cx| {
                if !url.is_empty() {
                    cx.open_url(&url);
                }
            })
            // `.update-pill-icon`
            .child(svg().path(ui_icon("actions", "download")).size(px(14.)).text_color(theme::blue()))
            // `.update-pill-badge` (available / release): a 5px dot top-right.
            .child(div().absolute().top(px(5.)).right(px(7.)).size(px(5.)).rounded_full().bg(theme::blue()))
            .child(div().absolute().size_0().overflow_hidden().child(label));
        let card = self.update_card.open.then(|| self.render_update_card(&latest, cx));
        Some(div().relative().flex_none().child(pill).children(card).into_any_element())
    }

    /// `#appUpdatePopover`: right-aligned with the pill, 8px above it,
    /// `min(320, viewport - 24)` wide, at most 440px tall.
    fn render_update_card(&self, latest: &Latest, cx: &mut Context<Self>) -> AnyElement {
        let version = latest.version.clone();
        let groups = release::release_note_groups_for_locale(&latest.release_notes, crate::i18n::resolved_language());
        let dismiss_version = version.clone();
        let header = div()
            .flex()
            .items_start()
            .gap(px(10.))
            .px(px(12.))
            .pt(px(12.))
            .when(groups.is_empty() && latest.html_url.is_empty(), |el| el.pb(px(12.)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .text_size(theme::ts(11.))
                            .line_height(relative(1.35))
                            .font_weight(FontWeight::BOLD)
                            .text_color(theme::text())
                            .child(t_with("settings.appUpdate.availableTitle", &[("version", &version)])),
                    )
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .line_height(relative(1.35))
                            .text_color(theme::muted())
                            .child(t_with("settings.appUpdate.currentVersion", &[("version", CURRENT_VERSION)])),
                    ),
            )
            .child(
                // `.app-update-popover-dismiss`
                div()
                    .id("app-update-dismiss")
                    .test_support()
                    .flex_none()
                    .text_size(theme::ts(9.5))
                    .text_color(theme::muted())
                    .cursor_pointer()
                    .hover(|s| s.text_color(theme::text()))
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.settings.app_update.dismissed_version = Some(dismiss_version.clone());
                        this.update_card = CardState::default();
                        this.save_settings();
                        cx.notify();
                    }))
                    .child(t("settings.appUpdate.dismiss")),
            );
        let full_url = latest.html_url.clone();
        let body = div()
            .id("app-update-popover-body")
            .flex()
            .flex_col()
            .gap(px(10.))
            .mt(px(10.))
            .px(px(12.))
            .pb(px(12.))
            .overflow_y_scroll()
            .children(groups.iter().map(|group| {
                // `.app-update-note-group`
                div()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(theme::ts(9.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .line_height(relative(1.35))
                            .text_color(theme::text())
                            .child(group.title.clone()),
                    )
                    .child(div().mt(px(3.)).flex().flex_col().gap(px(3.)).children(group.items.iter().map(|item| {
                        let (lead, body) = release::split_release_note_lead(item);
                        div()
                            .flex()
                            .gap(px(6.))
                            .pl(px(6.))
                            .line_height(relative(1.45))
                            .child(div().flex_none().child("•"))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .flex_wrap()
                                    .gap_x(px(4.))
                                    .children(lead.map(|l| {
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(theme::text())
                                            .child(l.to_string())
                                    }))
                                    .child(body.to_string()),
                            )
                    })))
            }))
            // A single release gets an explicit link after its notes.
            .when(!full_url.is_empty(), |el| {
                el.child(
                    div()
                        .id("app-update-release-full")
                        .text_color(theme::blue())
                        .cursor_pointer()
                        .hover(|s| s.text_color(theme::text()))
                        .on_click(move |_, _, cx| cx.open_url(&full_url))
                        .child(t("settings.appUpdate.viewFullRelease")),
                )
            });
        deferred(
            div().absolute().right_0().bottom(px(30. + 8.)).child(
                div()
                    .id("app-update-popover")
                    .occlude()
                    .w(px((self.viewport_width - 26.).clamp(120., 320.)))
                    .max_h(px(440.))
                    .flex()
                    .flex_col()
                    .border_1()
                    .border_color(alpha(theme::line_rgb(), 0.22))
                    .rounded(px(7.))
                    .bg(alpha(theme::glass_rgb(), 0.9))
                    .shadow_lg()
                    .map(crate::native::glass_chrome::popup)
                    .text_size(theme::ts(10.))
                    .text_color(theme::muted())
                    .on_hover(cx.listener(|this, hovered: &bool, _, cx| this.schedule_update_card(*hovered, cx)))
                    .child(header)
                    .child(body),
            ),
        )
        .into_any_element()
    }
}
