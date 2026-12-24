//! Settings → General → App Updates card (upstream `index.html`
//! `.app-update-settings` + `renderSettingsAppUpdateRow`) with the "What's
//! new" / "Changes since" notes (`renderAppUpdateNotes`,
//! `buildAppUpdateReleaseHistoryNodes`). The footer pill is `pill.rs`.
//!
//! The history (`lastKnownLatest.releaseNoteHistory`) is read with each
//! check that finds a newer release (`updater/mod.rs`) and kept in
//! `rs-settings.json`.

use std::cell::RefCell;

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
        // `.app-update-version-row`: the buttons drop below the version when
        // a locale's labels do not fit beside it.
        let version_row = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(12.))
            .gap_y(px(6.))
            .min_w_0()
            .min_h(px(32.))
            .py(px(5.))
            .child(heading.flex_1().min_w(px(150.)))
            .child(actions);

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
            .children(self.render_app_update_notes(latest.as_ref(), avail.has_update, cx))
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

/// `releaseNoteHistoryForLocale(latest, locale)`: the history, else the
/// latest release alone; each entry's groups for the UI locale.
pub fn history_for_locale<'a>(
    latest: &'a release::Latest,
    locale: &str,
) -> Vec<(&'a str, &'a str, &'a [release::NoteGroup])> {
    match latest.release_note_history.as_ref().filter(|h| !h.is_empty()) {
        Some(h) => h
            .iter()
            .map(|e| {
                (
                    e.version.as_str(),
                    e.html_url.as_str(),
                    release::release_note_groups_for_locale(&e.release_notes, locale),
                )
            })
            .collect(),
        None => vec![(
            latest.version.as_str(),
            latest.html_url.as_str(),
            release::release_note_groups_for_locale(&latest.release_notes, locale),
        )],
    }
}

/// The notes disclosure.
#[derive(Default)]
struct NotesState {
    expanded: bool,
    /// `state.appUpdateNotesPresentedVersion`
    presented_version: String,
}

thread_local! {
    static NOTES: RefCell<NotesState> = RefCell::new(NotesState::default());
}

fn with_notes<R>(f: impl FnOnce(&mut NotesState) -> R) -> R {
    NOTES.with(|s| f(&mut s.borrow_mut()))
}

/// `.app-update-release-link` (external-link mark after the label).
fn release_link(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    url: String,
    heading: bool,
) -> gpui_kit::base::ObservedElement<Stateful<Div>> {
    div()
        .id(id.into())
        .test_support()
        .flex()
        .items_center()
        .gap(px(4.))
        .cursor_pointer()
        .line_height(relative(1.35))
        .map(|el| {
            if heading {
                el.text_size(theme::ts(10.5)).font_weight(FontWeight::SEMIBOLD).text_color(theme::text())
            } else {
                el.text_size(theme::ts(9.5)).text_color(theme::muted()).underline()
            }
        })
        .hover(|s| s.text_color(theme::blue()))
        .child(label.into())
        .child(
            svg()
                .path(crate::assets::ui_icon("actions", "external-link"))
                .size(px(8.))
                .flex_none()
                .opacity(0.8)
                .text_color(theme::muted()),
        )
        .on_click(move |_, _, cx| cx.open_url(&url))
}

/// `buildAppUpdateNoteGroupNodes(groups)`
fn note_groups(groups: &[release::NoteGroup]) -> impl Iterator<Item = Div> + '_ {
    groups.iter().map(|group| {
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
            .children(group.items.iter().map(|item| {
                let (lead, body) = release::split_release_note_lead(item);
                div()
                    .mt(px(3.))
                    .flex()
                    .gap(px(6.))
                    .pl(px(6.))
                    .line_height(relative(1.45))
                    .text_color(theme::readable_muted())
                    .child(div().flex_none().child("•"))
                    .child({
                        // `<strong>lead</strong> body`, one wrapping run.
                        let text = match lead {
                            Some(l) => format!("{l} {body}"),
                            None => body.to_string(),
                        };
                        let bold = lead.map(|l| {
                            (
                                0..l.len(),
                                HighlightStyle {
                                    font_weight: Some(FontWeight::SEMIBOLD),
                                    color: Some(theme::text().into()),
                                    ..Default::default()
                                },
                            )
                        });
                        div().flex_1().min_w_0().child(StyledText::new(text).with_highlights(bold))
                    })
            }))
    })
}

impl TokenMonitor {
    /// `renderAppUpdateNotes`: the disclosure titled "What's new in vX" (one
    /// release) or "Changes since vCurrent" (several), opened by itself the
    /// first time a newer version is presented.
    fn render_app_update_notes(
        &mut self,
        latest: Option<&release::Latest>,
        has_update: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let latest = release::latest_for_current_version(latest.filter(|l| !l.version.is_empty())?, CURRENT_VERSION);
        let latest = &latest;
        let locale = crate::i18n::resolved_language();
        let all = history_for_locale(latest, locale);
        // `buildAppUpdateReleaseHistoryNodes`
        let total = all.len();
        let entries: Vec<_> = all.iter().filter(|(_, _, groups)| total > 1 || !groups.is_empty()).cloned().collect();
        let show_versions = entries.len() > 1;
        let mut nodes: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(index, (version, url, groups))| {
                // `.app-update-release`
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .min_w_0()
                    .when(index > 0, |el| el.pt(px(10.)).border_t_1().border_color(theme::row_divider()))
                    .when(show_versions, |el| {
                        let label = format!("v{version}");
                        el.child(if url.is_empty() {
                            div()
                                .text_size(theme::ts(10.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(theme::text())
                                .child(label)
                                .into_any_element()
                        } else {
                            div()
                                .flex()
                                .child(release_link(
                                    SharedString::from(format!("app-update-release-{version}")),
                                    label,
                                    url.to_string(),
                                    true,
                                ))
                                .into_any_element()
                        })
                    })
                    .children(note_groups(groups))
                    .into_any_element()
            })
            .collect();
        if total == 1 && !all[0].1.is_empty() {
            nodes.push(
                div()
                    .pt(px(4.))
                    .flex()
                    .child(release_link(
                        "app-update-release-full",
                        t("settings.appUpdate.viewFullRelease"),
                        all[0].1.to_string(),
                        false,
                    ))
                    .into_any_element(),
            );
        }
        if !nodes.is_empty()
            && latest.release_history_truncated
            && let Some(repo) = self.settings.app_update.repo.as_deref()
        {
            nodes.push(
                div()
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(theme::row_divider())
                    .flex()
                    .child(release_link(
                        "app-update-release-older",
                        t("settings.appUpdate.olderReleases"),
                        release::releases_url(repo),
                        false,
                    ))
                    .into_any_element(),
            );
        }
        if nodes.is_empty() {
            with_notes(|n| n.expanded = false);
            return None;
        }
        let title = if entries.len() > 1 {
            t_with("settings.appUpdate.changesSince", &[("version", CURRENT_VERSION)])
        } else {
            t_with("settings.appUpdate.whatsNew", &[("version", &latest.version)])
        };
        let expanded = with_notes(|n| {
            if has_update && n.presented_version != latest.version {
                n.expanded = true;
                n.presented_version = latest.version.clone();
            }
            n.expanded
        });
        // `.app-update-notes-toggle`
        let toggle = div()
            .id("app-update-notes-toggle")
            .test_support()
            .flex()
            .items_center()
            .gap(px(5.))
            .py(px(5.))
            .cursor_pointer()
            .text_size(theme::ts(10.))
            .text_color(theme::muted())
            .hover(|s| s.text_color(theme::blue()))
            .child(
                svg()
                    .path(crate::assets::ui_icon("actions", "chevron-down"))
                    .size(px(10.))
                    .flex_none()
                    .text_color(theme::muted())
                    .with_transformation(Transformation::rotate(if expanded {
                        radians(0.)
                    } else {
                        radians(-std::f32::consts::FRAC_PI_2)
                    })),
            )
            .child(title)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                with_notes(|n| n.expanded = !n.expanded);
                cx.notify();
            }));
        Some(
            div()
                .id("app-update-notes")
                .test_support()
                .mt(px(4.))
                .flex()
                .flex_col()
                .min_w_0()
                .text_size(theme::ts(10.))
                .text_color(theme::muted())
                .child(toggle)
                .when(expanded, |el| {
                    // `.app-update-notes-content` > `.app-update-notes-body`
                    el.child(div().pt(px(4.)).pb(px(2.)).flex().flex_col().gap(px(7.)).min_w_0().children(nodes))
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use release::HistoryEntry;

    #[::core::prelude::v1::test]
    fn locale_history_falls_back_to_the_latest_release() {
        let latest = release::Latest {
            version: "0.9.0".into(),
            tag: "v0.9.0".into(),
            name: "v0.9.0".into(),
            html_url: "u".into(),
            published_at: String::new(),
            ..Default::default()
        };
        let one = history_for_locale(&latest, "en");
        assert_eq!(one.len(), 1);
        assert_eq!(one[0].0, "0.9.0");
        let with_history = release::Latest {
            release_note_history: Some(vec![
                HistoryEntry { version: "0.9.0".into(), html_url: "a".into(), release_notes: Vec::new() },
                HistoryEntry { version: "0.8.0".into(), html_url: "b".into(), release_notes: Vec::new() },
            ]),
            ..latest.clone()
        };
        assert_eq!(history_for_locale(&with_history, "zh-CN").len(), 2);
    }
}
