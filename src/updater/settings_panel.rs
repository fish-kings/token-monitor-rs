//! Settings → General → App Updates card (upstream `index.html`
//! `.app-update-settings` + `renderSettingsAppUpdateRow`) with the "What's
//! new" notes (`renderAppUpdateNotes`). The footer pill is `pill.rs`.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::release::{self, availability};
use super::{CURRENT_VERSION, UpdaterRuntime};
use crate::app::TokenMonitor;
use crate::i18n::{t, t_with};
use crate::settings_panel::controls::{item_desc, page_card, settings_item, switch};
use crate::theme::{self, alpha};

/// `compactAge(value)`
pub fn compact_age(value: &str, now: chrono::DateTime<chrono::Utc>) -> String {
    let Ok(at) = chrono::DateTime::parse_from_rfc3339(value) else { return String::new() };
    let diff = (now - at.with_timezone(&chrono::Utc)).num_milliseconds().max(0);
    if diff < 45_000 {
        return t("settings.age.justNow").to_string();
    }
    let minutes = (diff as f64 / 60_000.0).round() as i64;
    if minutes < 60 {
        return t_with("settings.age.minutesAgo", &[("minutes", &minutes.to_string())]).to_string();
    }
    let hours = (minutes as f64 / 60.0).round() as i64;
    if hours < 24 {
        return t_with("settings.age.hoursAgo", &[("hours", &hours.to_string())]).to_string();
    }
    t_with("settings.age.daysAgo", &[("days", &((hours as f64 / 24.0).round() as i64).to_string())]).to_string()
}

/// `.settings-actions button`
fn action_button(
    id: &'static str,
    label: SharedString,
    enabled: bool,
    primary: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id)
        .test_support()
        .flex()
        .flex_none()
        .items_center()
        .h(px(28.))
        .px(px(10.))
        .border_1()
        .rounded(px(7.))
        .text_size(theme::ts(11.))
        .bg(alpha(theme::overlay_rgb(), theme::control_alpha()))
        .map(|el| {
            if primary {
                el.border_color(alpha(theme::accent_rgb(), 0.5)).text_color(theme::accent())
            } else {
                el.border_color(theme::line()).text_color(theme::text())
            }
        })
        .when(!enabled, |el| el.opacity(0.38))
        .when(enabled, |el| {
            el.cursor_pointer().hover(|s| s.border_color(theme::line_strong()).bg(alpha(theme::overlay_rgb(), 0.072)))
        })
        .child(label)
}

impl TokenMonitor {
    /// `.app-update-settings`
    pub(crate) fn render_app_update_card(
        &mut self,
        cx: &mut Context<Self>,
    ) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
        let s = self.settings.app_update.clone();
        let (checking, last_error) =
            cx.try_global::<UpdaterRuntime>().map(|r| (r.checking, r.last_error.clone())).unwrap_or((false, None));
        let now = chrono::Utc::now();
        let latest = s.last_known_latest.clone();
        let avail = availability(CURRENT_VERSION, latest.as_ref(), s.dismissed_version.as_deref());
        let has_source = s.repo.is_some();

        // `appUpdateStatusPresentation`
        let display_version = latest.as_ref().map(|l| l.version.clone()).unwrap_or_default();
        let available = !display_version.is_empty() && avail.has_update;
        let status_key = if display_version.is_empty() {
            ""
        } else if last_error.is_some() {
            "settings.appUpdate.lastKnownShort"
        } else if !avail.has_update && display_version == CURRENT_VERSION {
            "settings.appUpdate.upToDateShort"
        } else {
            ""
        };
        let pill_text: SharedString = if !has_source {
            t("settings.common.notChecked")
        } else if !display_version.is_empty() {
            if status_key == "settings.appUpdate.upToDateShort" {
                t(status_key)
            } else if !status_key.is_empty() {
                t_with(
                    "settings.appUpdate.latestWithStatus",
                    &[("version", &display_version), ("status", &t(status_key))],
                )
            } else if available {
                t_with("settings.appUpdate.availableShort", &[("version", &display_version)])
            } else {
                format!("{} v{display_version}", t("settings.appUpdate.latest")).into()
            }
        } else if last_error.is_some() {
            t("settings.appUpdate.unavailable")
        } else if s.last_checked_at.is_some() {
            t("settings.appUpdate.upToDate")
        } else {
            t("settings.common.notChecked")
        };
        let pill = div()
            .id("app-update-latest")
            .test_support()
            .flex_none()
            .px(px(5.))
            .py(px(1.))
            .border_1()
            .rounded_full()
            .text_size(theme::ts(9.))
            .line_height(relative(1.25))
            .whitespace_nowrap()
            .map(|el| {
                if available {
                    el.border_color(alpha(theme::accent_rgb(), 0.45))
                        .bg(alpha(theme::accent_rgb(), 0.1))
                        .text_color(theme::accent())
                } else {
                    el.border_color(theme::line()).bg(alpha(theme::overlay_rgb(), 0.045)).text_color(theme::muted())
                }
            })
            .child(pill_text);
        let installed = div()
            .text_size(theme::ts(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text())
            .child(format!("v{CURRENT_VERSION}"));
        let checked_at = s
            .last_checked_at
            .as_deref()
            .filter(|_| last_error.is_none())
            .map(|at| t_with("settings.appUpdate.lastChecked", &[("age", &compact_age(at, now))]));
        let heading = div()
            .flex()
            .flex_col()
            .min_w_0()
            .child(div().flex().items_center().gap(px(6.)).min_w_0().child(installed).child(pill))
            .children(checked_at.map(item_desc));

        // `appUpdateActionMode`: no install support, so a newer release offers
        // its page.
        let release_url = latest.as_ref().map(|l| l.html_url.clone()).filter(|u| !u.is_empty());
        let view_release = (avail.has_update && release_url.is_some()).then(|| {
            let url = release_url.clone().unwrap_or_default();
            action_button("app-update-view-release", t("settings.appUpdate.viewRelease"), true, false)
                .on_click(move |_, _, cx| cx.open_url(&url))
        });
        let check_enabled = has_source && !checking;
        let check = action_button(
            "app-update-check",
            t(if checking { "settings.appUpdate.checking" } else { "settings.appUpdate.check" }),
            check_enabled,
            false,
        )
        .when(check_enabled, |el| {
            el.on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.check_for_updates(true, false, cx)))
        });
        let actions = div().flex().flex_wrap().justify_end().gap(px(6.)).ml_auto().child(check).children(view_release);
        let version_row = settings_item(heading, actions, false).flex_wrap();

        // `automaticAppUpdateControlState`: no install support in this build.
        let automatic = settings_item(
            div().child(t("settings.appUpdate.automatic")),
            switch("automatic-app-updates-switch", false, true),
            true,
        )
        .child(item_desc(t("settings.appUpdate.automaticUnsupported")));

        let message: Option<(SharedString, bool)> = if !has_source {
            // The rewrite's own "no release source" state (a rewrite-only key).
            Some((t("settings.appUpdate.noSource"), false))
        } else if let Some((kind, _)) = &last_error {
            let error = t(release::error_message_key(*kind));
            let age = s.last_checked_at.as_deref().map(|at| compact_age(at, now)).unwrap_or_default();
            Some((
                if age.is_empty() {
                    error
                } else {
                    t_with("settings.appUpdate.errorWithLastSuccess", &[("error", &error), ("age", &age)])
                },
                true,
            ))
        } else {
            None
        };
        // `.settings-group-header.maintenance-header`: title left, source right.
        let header = div()
            .flex()
            .items_center()
            .justify_between()
            .min_h(px(14.))
            .text_size(theme::ts(9.))
            .opacity(0.9)
            .text_color(theme::muted())
            .child(t("settings.appUpdate.title").to_uppercase())
            .child(t("settings.appUpdate.source").to_uppercase());
        page_card()
            .id("app-update-settings")
            .test_support()
            .mt(px(10.))
            .child(header)
            .child(version_row.mt(px(4.)))
            .child(automatic)
            .children(self.render_app_update_notes(latest.as_ref(), avail.has_update))
            .children(message.map(|(text, error)| {
                div()
                    .id("app-update-message")
                    .test_support()
                    .mt(px(6.))
                    .text_size(theme::ts(10.))
                    .line_height(relative(1.45))
                    .text_color(if error { theme::red() } else { theme::muted() })
                    .child(text)
            }))
    }
}

impl TokenMonitor {
    /// `renderAppUpdateNotes`: "What's new in vX" with the release's notes
    /// for the UI locale, shown while that release is newer.
    fn render_app_update_notes(&self, latest: Option<&release::Latest>, has_update: bool) -> Option<AnyElement> {
        let latest = latest.filter(|_| has_update)?;
        let groups = release::release_note_groups_for_locale(&latest.release_notes, crate::i18n::resolved_language());
        if groups.is_empty() {
            return None;
        }
        let title = t_with("settings.appUpdate.whatsNew", &[("version", &latest.version)]);
        Some(
            div()
                .id("app-update-notes")
                .test_support()
                .mt(px(8.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .text_size(theme::ts(10.))
                .text_color(theme::muted())
                .child(
                    div()
                        .text_size(theme::ts(10.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme::text())
                        .child(title),
                )
                .children(groups.iter().map(|group| {
                    div()
                        .flex()
                        .flex_col()
                        .child(
                            div()
                                .text_size(theme::ts(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(group.title.clone()),
                        )
                        .children(group.items.iter().map(|item| {
                            let (lead, body) = release::split_release_note_lead(item);
                            div()
                                .mt(px(3.))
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
                        }))
                }))
                .into_any_element(),
        )
    }
}
