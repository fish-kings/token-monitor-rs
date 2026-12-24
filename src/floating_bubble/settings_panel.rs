//! Settings → Window → Bubble page: the floating-bubble rows (upstream
//! `index.html` `#floatingBubbleOptions`) in the card `displaySettings.js`
//! builds, with the custom-layout composer (`#floatingBubbleComposer`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{OnAct, SelectOption, inline_options, item_title, settings_item};
use crate::settings_panel::window::{CardRow, display_card};

/// `#floatingBubbleContentInput`'s `<option>`s, in its order.
const CONTENT_OPTIONS: [(&str, &str); 17] = [
    ("icon", "settings.tray.iconOnly"),
    ("tokens", "settings.tray.tokensToday"),
    ("cost", "settings.tray.costToday"),
    ("both", "settings.tray.bothToday"),
    ("tokensMonth", "settings.tray.tokensMonth"),
    ("costMonth", "settings.tray.costMonth"),
    ("bothMonth", "settings.tray.bothMonth"),
    ("tokensAll", "settings.tray.tokensTotal"),
    ("costAll", "settings.tray.costTotal"),
    ("bothAll", "settings.tray.bothTotal"),
    ("limitsAllSessions", "settings.tray.limitsAllSessions"),
    ("liveTokenRate", "settings.tray.liveTokenRate"),
    ("barsSession", "settings.tray.barsSession"),
    ("barsWeekly", "settings.tray.barsWeekly"),
    ("barsAllSessions", "settings.tray.barsAllSessions"),
    ("bars", "settings.tray.barsWindow"),
    ("custom", "settings.tray.custom"),
];

impl TokenMonitor {
    /// Persist a bubble setting; the controller observes this entity.
    fn floating_bubble_changed(&mut self, cx: &mut Context<Self>) {
        self.save_settings();
        cx.notify();
    }

    /// `#floatingBubbleInput`, now the Bubble page's hero switch.
    pub(crate) fn toggle_floating_bubble(&mut self, cx: &mut Context<Self>) {
        let s = &mut self.settings.floating_bubble;
        s.enabled = !s.enabled;
        self.floating_bubble_changed(cx);
    }

    /// The Bubble tile's active summary (`activeSummary('floatingBubble')`):
    /// the trigger and the content select's label.
    pub(crate) fn floating_bubble_summary(&self) -> String {
        let b = &self.settings.floating_bubble;
        let trigger = if b.trigger == "hover" { "hover" } else { "click" };
        let mut parts = vec![t(&format!("settings.floatingBubbleTrigger.{trigger}")).to_string()];
        if let Some((_, key)) = CONTENT_OPTIONS.iter().find(|(v, _)| *v == b.content) {
            parts.push(t(key).to_string());
        }
        parts.join(" · ")
    }

    /// The Bubble page's card (`SURFACES.floatingBubble.cards`): display &
    /// trigger.
    pub(crate) fn render_floating_bubble_cards(&mut self, cx: &mut Context<Self>) -> Vec<Div> {
        let b = self.settings.floating_bubble.clone();
        let reset_trigger = (b.trigger != "click").then_some((
            "reset-floating-bubble-trigger",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.floating_bubble.trigger = "click".into();
                this.floating_bubble_changed(cx);
            }) as OnAct,
        ));
        let trigger = settings_item(
            item_title(t("settings.display.floatingBubbleTrigger"), reset_trigger, cx),
            inline_options(
                "floating-bubble-trigger",
                &b.trigger,
                vec![
                    SelectOption::new("click", t("settings.floatingBubbleTrigger.click")),
                    SelectOption::new("hover", t("settings.floatingBubbleTrigger.hover")),
                ],
                |this, value, _, cx| {
                    this.settings.floating_bubble.trigger = value.to_string();
                    this.floating_bubble_changed(cx);
                },
                cx,
            ),
            false,
        );
        let reset_content = (b.content != "icon").then_some((
            "reset-floating-bubble-content",
            (|this: &mut TokenMonitor, _: &mut Window, cx: &mut Context<TokenMonitor>| {
                this.settings.floating_bubble.content = "icon".into();
                this.floating_bubble_changed(cx);
            }) as OnAct,
        ));
        let content = settings_item(
            item_title(t("settings.display.floatingBubbleContent"), reset_content, cx),
            self.render_select(
                "floating-bubble-content-select",
                &b.content,
                CONTENT_OPTIONS.iter().map(|(v, key)| SelectOption::new(*v, t(key))).collect(),
                |this, value, _, cx| {
                    this.settings.floating_bubble.content = value.to_string();
                    this.floating_bubble_changed(cx);
                },
                cx,
            ),
            false,
        );
        let composer = self.render_tray_composer(crate::settings_panel::tray_composer::Surface::FloatingBubble, cx);
        vec![display_card(
            t("settings.displayModes.group.bubbleDisplay"),
            // `#floatingBubbleComposer`
            vec![CardRow::Item(trigger), CardRow::Item(content), CardRow::Block(div().child(composer))],
        )]
    }
}
