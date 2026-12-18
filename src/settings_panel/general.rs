//! General section (`#generalSettingsDetails`). Only the Preferences card's
//! language picker is ported: start at login, app updates, Discord, proxy and
//! About belong to later milestones.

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
        div().flex().flex_col().pt(px(2.)).child(
            page_card()
                .mt(px(6.))
                .child(group_header(t("settings.general.preferences")))
                .child(settings_item(title, select, false).mt(px(4.))),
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
