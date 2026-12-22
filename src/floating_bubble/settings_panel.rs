//! Settings → Window → presence group: the floating-bubble
//! `.presence-feature` (upstream `index.html` `#floatingBubbleInput` /
//! `#floatingBubbleOptions`), with the custom-layout composer
//! (`#floatingBubbleComposer`).

use gpui_kit::prelude::*;
use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::i18n::t;
use crate::settings_panel::controls::{OnAct, SelectOption, inline_options, item_title, note, settings_item, switch};
use crate::theme::{self, alpha};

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

    /// The floating-bubble `.presence-feature`: its toggle and, while on,
    /// its options.
    pub(crate) fn render_floating_bubble_feature(&mut self, cx: &mut Context<Self>) -> Div {
        let b = self.settings.floating_bubble.clone();
        let toggle = settings_item(
            div().child(t("settings.display.floatingBubble")),
            switch("floating-bubble-switch", b.enabled, false).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                let s = &mut this.settings.floating_bubble;
                s.enabled = !s.enabled;
                this.floating_bubble_changed(cx);
            })),
            false,
        );
        let feature = div().flex().flex_col().child(toggle);
        if !b.enabled {
            return feature;
        }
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
        // `.presence-feature-body`
        let body = div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .pl(px(12.))
            .border_l_1()
            .border_color(alpha(theme::line_rgb(), 0.14))
            .child(note(t("settings.display.floatingBubbleNote")))
            .child(trigger)
            .child(content)
            // `#floatingBubbleComposer`
            .child(self.render_tray_composer(crate::settings_panel::tray_composer::Surface::FloatingBubble, cx));
        feature.child(body.mt(px(2.)))
    }
}
