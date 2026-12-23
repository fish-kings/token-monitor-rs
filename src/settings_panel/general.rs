//! General section (`#generalSettingsDetails`). Only the Preferences card's
//! language picker and start at login are ported here; app updates and the
//! Integrations card (Discord) come from their own modules. Proxy and About
//! belong to later milestones.

use gpui_kit::prelude::*;
use gpui_kit::*;

use super::controls::{SelectOption, group_header, item_title, page_card, settings_item};
use crate::app::TokenMonitor;
use crate::i18n::{self, LANGUAGES, t};
use crate::settings::defaults;

impl TokenMonitor {
    pub(crate) fn render_general_section(&mut self, cx: &mut Context<Self>) -> Div {
        let options = LANGUAGES
            .iter()
            .map(|l| SelectOption::new(l.code, if l.code == "auto" { t(l.label_key) } else { l.native.into() }))
            .collect();
        let language = self.settings.language.clone();
        let reset = (language != defaults::LANGUAGE).then_some((
            "reset-language",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_language_setting(defaults::LANGUAGE, window, cx)
            }) as super::controls::OnAct,
        ));
        let title = item_title(t("settings.language.label"), reset, cx);
        let select = self.render_select(
            "language-select",
            &language,
            options,
            |this, value, window, cx| this.set_language_setting(value, window, cx),
            cx,
        );
        // `.settings-subgroup.settings-page-card.settings-general-preferences`
        div()
            .flex()
            .flex_col()
            .pt(px(2.))
            .child(
                page_card()
                    .mt(px(6.))
                    .child(group_header(t("settings.general.preferences")))
                    .child(settings_item(title, select, false).mt(px(4.)))
                    .child(self.render_start_at_login(cx)),
            )
            // `.app-update-settings` (`src/updater/settings_panel.rs`).
            .child(self.render_app_update_card(cx))
            // M8d: Integrations (`src/discord_rpc/`).
            .child(self.render_integrations_card(cx).mt(px(10.)))
            // M8d: the About card's Diagnostics (`src/diagnostics/panel.rs`).
            .child(self.render_diagnostics_card(cx).mt(px(10.)))
    }

    /// `#startupGroup`: disabled (with its "packaged builds" note) where no
    /// login item can be registered (`loginItemSupported`).
    fn render_start_at_login(&mut self, cx: &mut Context<Self>) -> Div {
        let supported = crate::native::autostart::supported();
        let on = supported && self.settings.window.start_at_login;
        let reset = on.then_some((
            "reset-start-at-login",
            (|this: &mut TokenMonitor, window: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.set_start_at_login(false, window, cx)
            }) as super::controls::OnAct,
        ));
        let toggle = super::controls::switch("start-at-login-switch", on, !supported).when(supported, |el| {
            el.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.set_start_at_login(!on, window, cx)))
        });
        settings_item(item_title(t("settings.startup.startAtLogin"), reset, cx), toggle, true).child(
            super::controls::item_desc(t(if supported {
                "settings.startup.launchAtSignIn"
            } else {
                "settings.startup.available"
            })),
        )
    }

    /// `languageInput` change: apply and save.
    fn set_language_setting(&mut self, code: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.language = i18n::normalize_language(code).to_string();
        i18n::set_language(&self.settings.language);
        self.save_settings();
        self.language_changed(window, cx);
    }
}
