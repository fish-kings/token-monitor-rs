//! The menu-bar / system-tray item (upstream `src/electron/tray.js`).
//!
//! A left click toggles the window (`trayToggleAction`), a right click pops
//! up the menu from `buildTrayMenuTemplate`. The title is the tray text and
//! the image a template (bars, provider mark or the app mark), sized to the
//! menu bar's 20pt height (`DARWIN_TRAY_ICON_HEIGHT`).
//!
//! macOS uses `NSStatusItem`; on other platforms [`Tray::new`] returns `None`
//! for now.

/// What a tray click or menu item asks the app to do.
#[derive(Debug, Clone, PartialEq)]
pub enum TrayEvent {
    /// Left click on the item (`onToggle`).
    Toggle,
    Refresh,
    OpenView(String),
    OpenDashboard,
    SetTrayContent(String),
    SetPresentation(String),
    /// `onSetNotch(patch)`: one `notch*` key and its new value.
    SetNotch(&'static str, serde_json::Value),
    OpenSettings,
    /// The notch submenu's "Settings…": open on Window → Notch
    /// (`callback('onOpenSettings')('notch')`).
    OpenNotchSettings,
    Quit,
}

/// `getMenuState()`: what the menu shows when it opens.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenuState {
    pub refreshing: bool,
    /// `OPEN_VIEW_MENU_ITEMS` ids with `viewEnabled[id]`.
    pub views: Vec<(&'static str, bool)>,
    pub tray_content: String,
    /// `trayMode ? 'tray' : windowBehavior`
    pub presentation: String,
    pub version: String,
    /// The notch quick controls (`notchSupported` on macOS).
    pub notch: Option<NotchMenuState>,
    /// The Codex accounts as `(label, active)` (`codexItem`, shown with two
    /// or more). Read-only: the rewrite never switches Codex's own login.
    pub codex_accounts: Vec<(String, bool)>,
}

/// `codexItem`: the active account in the title, every account listed
/// (checked = active, disabled: no switching).
fn codex_menu(accounts: &[(String, bool)], t: &dyn Fn(&str) -> String) -> Option<MenuEntry> {
    if accounts.len() < 2 {
        return None;
    }
    let label = match accounts.iter().find(|(_, active)| *active) {
        Some((name, _)) => t("trayMenu.codexAccountCurrent").replace("{account}", name),
        None => t("trayMenu.codexAccount"),
    };
    Some(MenuEntry::Submenu {
        label,
        items: accounts
            .iter()
            .map(|(name, active)| MenuEntry::Item {
                label: name.clone(),
                enabled: false,
                checked: Some(*active),
                event: None,
                quit_key: false,
            })
            .collect(),
    })
}

/// `notchEnabled`, `notchHoverAction`, `notchSummaryEnabled`,
/// `notchHideSummaryInFullScreen` as the menu reads them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NotchMenuState {
    pub enabled: bool,
    pub hover_action: String,
    pub summary_enabled: bool,
    pub hide_summary_in_full_screen: bool,
}

/// The `Notch Panel` submenu (`notchItem`).
fn notch_menu(n: &NotchMenuState, t: &dyn Fn(&str) -> String) -> MenuEntry {
    let toggle = |key: &'static str, label: &str, checked: bool| MenuEntry::Item {
        label: t(label),
        enabled: true,
        checked: Some(checked),
        event: Some(TrayEvent::SetNotch(key, serde_json::Value::Bool(!checked))),
        quit_key: false,
    };
    let mut items = vec![toggle("notchEnabled", "trayMenu.notchShow", n.enabled), MenuEntry::Separator];
    for (value, label) in [("peek", "trayMenu.notchHoverPeek"), ("open", "trayMenu.notchHoverOpen")] {
        items.push(MenuEntry::Item {
            label: t(label),
            enabled: true,
            checked: Some(n.hover_action == value),
            event: Some(TrayEvent::SetNotch("notchHoverAction", serde_json::Value::from(value))),
            quit_key: false,
        });
    }
    items.extend([
        MenuEntry::Separator,
        toggle("notchSummaryEnabled", "settings.notch.showSummary", n.summary_enabled),
        toggle("notchHideSummaryInFullScreen", "settings.notch.hideSummaryInFullScreen", n.hide_summary_in_full_screen),
        MenuEntry::Separator,
        MenuEntry::Item {
            label: t("trayMenu.settings"),
            enabled: true,
            checked: None,
            event: Some(TrayEvent::OpenNotchSettings),
            quit_key: false,
        },
    ]);
    MenuEntry::Submenu { label: t("settings.notch.title"), items }
}

/// One menu row (`buildTrayMenuTemplate` entries).
#[derive(Debug, Clone, PartialEq)]
pub enum MenuEntry {
    Item { label: String, enabled: bool, checked: Option<bool>, event: Option<TrayEvent>, quit_key: bool },
    Submenu { label: String, items: Vec<MenuEntry> },
    Separator,
}

/// `TRAY_CONTENT_MENU_ITEMS`
pub const TRAY_CONTENT_MENU_ITEMS: [(&str, &str); 17] = [
    ("tokens", "trayMenu.content.todayTokens"),
    ("cost", "trayMenu.content.todayCost"),
    ("both", "trayMenu.content.todayBoth"),
    ("tokensMonth", "trayMenu.content.tokensMonth"),
    ("costMonth", "trayMenu.content.costMonth"),
    ("bothMonth", "trayMenu.content.bothMonth"),
    ("tokensAll", "trayMenu.content.totalTokens"),
    ("costAll", "trayMenu.content.totalCost"),
    ("bothAll", "trayMenu.content.totalBoth"),
    ("limitsAllSessions", "trayMenu.content.aiToolLimits"),
    ("liveTokenRate", "trayMenu.content.liveTokenRate"),
    ("barsSession", "trayMenu.content.sessionLimitBar"),
    ("barsWeekly", "trayMenu.content.weeklyLimitBar"),
    ("barsAllSessions", "trayMenu.content.allToolsLimitBars"),
    ("bars", "trayMenu.content.lowestRemainingLimitBar"),
    ("icon", "trayMenu.content.appIconOnly"),
    ("custom", "trayMenu.content.custom"),
];

/// `WINDOW_PRESENTATION_MENU_ITEMS`
pub const WINDOW_PRESENTATION_MENU_ITEMS: [(&str, &str); 4] = [
    ("tray", "trayMenu.presentation.tray"),
    ("floating", "trayMenu.presentation.floating"),
    ("normal", "trayMenu.presentation.normal"),
    ("desktop", "trayMenu.presentation.desktop"),
];

/// `OPEN_VIEW_MENU_ITEMS`
pub const OPEN_VIEW_MENU_ITEMS: [(&str, &str); 6] = [
    ("home", "views.home"),
    ("project", "views.project"),
    ("session", "views.session"),
    ("limits", "views.limits"),
    ("trends", "views.trends"),
    ("status", "views.status"),
];

/// `buildTrayMenuTemplate` for the parts this app has (Codex account
/// switching, edge dock / notch quick controls and plugin rows join when
/// those features exist).
pub fn build_menu(state: &MenuState, t: &dyn Fn(&str) -> String, version: &dyn Fn(&str) -> String) -> Vec<MenuEntry> {
    let item = |label: String, event: TrayEvent| MenuEntry::Item {
        label,
        enabled: true,
        checked: None,
        event: Some(event),
        quit_key: false,
    };
    let radio = |label: String, checked: bool, event: TrayEvent| MenuEntry::Item {
        label,
        enabled: true,
        checked: Some(checked),
        event: Some(event),
        quit_key: false,
    };
    vec![
        MenuEntry::Item {
            label: t(if state.refreshing { "trayMenu.refreshing" } else { "trayMenu.refreshNow" }),
            enabled: !state.refreshing,
            checked: None,
            event: Some(TrayEvent::Refresh),
            quit_key: false,
        },
        MenuEntry::Submenu {
            label: t("trayMenu.openView"),
            items: OPEN_VIEW_MENU_ITEMS
                .iter()
                .map(|(id, key)| MenuEntry::Item {
                    label: t(key),
                    enabled: state.views.iter().find(|(v, _)| v == id).is_none_or(|(_, on)| *on),
                    checked: None,
                    event: Some(TrayEvent::OpenView(id.to_string())),
                    quit_key: false,
                })
                .collect(),
        },
        item(t("dashboard.menuLabel"), TrayEvent::OpenDashboard),
    ]
    .into_iter()
    .chain(codex_menu(&state.codex_accounts, t))
    .chain([
        MenuEntry::Separator,
        MenuEntry::Submenu {
            label: t("trayMenu.trayDisplay"),
            items: TRAY_CONTENT_MENU_ITEMS
                .iter()
                .map(|(v, key)| radio(t(key), state.tray_content == *v, TrayEvent::SetTrayContent(v.to_string())))
                .collect(),
        },
        MenuEntry::Submenu {
            label: t("trayMenu.windowPresentation"),
            items: WINDOW_PRESENTATION_MENU_ITEMS
                .iter()
                .map(|(v, key)| radio(t(key), state.presentation == *v, TrayEvent::SetPresentation(v.to_string())))
                .collect(),
        },
    ])
    .chain(state.notch.as_ref().filter(|_| cfg!(target_os = "macos")).map(|n| notch_menu(n, t)))
    .chain([
        MenuEntry::Separator,
        MenuEntry::Item { label: version(&state.version), enabled: false, checked: None, event: None, quit_key: false },
        item(t("trayMenu.settings"), TrayEvent::OpenSettings),
        MenuEntry::Item {
            label: t("trayMenu.quit"),
            enabled: true,
            checked: None,
            event: Some(TrayEvent::Quit),
            quit_key: cfg!(target_os = "macos"),
        },
    ])
    .collect()
}

/// A composed tray image.
#[derive(Debug, Clone, PartialEq)]
pub struct TrayImage {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub template: bool,
}

pub use imp::Tray;

#[cfg(target_os = "macos")]
mod imp {
    use std::cell::RefCell;

    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, NSObject};
    use objc2::{AnyThread, DefinedClass, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
    use objc2_app_kit::{
        NSApplication, NSCellImagePosition, NSControlStateValueOff, NSControlStateValueOn, NSEventMask,
        NSEventModifierFlags, NSEventType, NSImage, NSMenu, NSMenuItem, NSStatusBar, NSStatusItem,
        NSVariableStatusItemLength,
    };
    use objc2_foundation::{NSData, NSRect, NSSize, NSString};

    use super::{MenuEntry, TrayEvent, TrayImage};

    /// `DARWIN_TRAY_ICON_HEIGHT`
    const ICON_HEIGHT: f64 = 20.0;

    pub struct TargetIvars {
        tx: async_channel::Sender<TrayEvent>,
        item: RefCell<Option<Retained<NSStatusItem>>>,
        menu: RefCell<Vec<MenuEntry>>,
        actions: RefCell<Vec<TrayEvent>>,
    }

    define_class!(
        // SAFETY: NSObject has no subclassing requirements; no Drop impl.
        #[unsafe(super(NSObject))]
        #[thread_kind = MainThreadOnly]
        #[name = "TokenMonitorRSTrayTarget"]
        #[ivars = TargetIvars]
        struct TrayTarget;

        impl TrayTarget {
            #[unsafe(method(statusItemClicked:))]
            fn status_item_clicked(&self, _sender: Option<&AnyObject>) {
                let mtm = MainThreadMarker::from(self);
                let event = NSApplication::sharedApplication(mtm).currentEvent();
                let right = event.is_some_and(|e| {
                    e.r#type() == NSEventType::RightMouseUp
                        || e.r#type() == NSEventType::RightMouseDown
                        || e.modifierFlags().contains(NSEventModifierFlags::Control)
                });
                if right {
                    self.pop_up_menu(mtm);
                } else {
                    let _ = self.ivars().tx.try_send(TrayEvent::Toggle);
                }
            }

            #[unsafe(method(menuItemChosen:))]
            fn menu_item_chosen(&self, sender: &NSMenuItem) {
                let index = sender.tag();
                let event = usize::try_from(index).ok().and_then(|i| self.ivars().actions.borrow().get(i).cloned());
                if let Some(event) = event {
                    let _ = self.ivars().tx.try_send(event);
                }
            }
        }
    );

    impl TrayTarget {
        fn new(mtm: MainThreadMarker, tx: async_channel::Sender<TrayEvent>) -> Retained<Self> {
            let this = Self::alloc(mtm).set_ivars(TargetIvars {
                tx,
                item: RefCell::new(None),
                menu: RefCell::new(Vec::new()),
                actions: RefCell::new(Vec::new()),
            });
            unsafe { msg_send![super(this), init] }
        }

        fn build(
            &self,
            mtm: MainThreadMarker,
            entries: &[MenuEntry],
            actions: &mut Vec<TrayEvent>,
        ) -> Retained<NSMenu> {
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(""));
            menu.setAutoenablesItems(false);
            for entry in entries {
                match entry {
                    MenuEntry::Separator => menu.addItem(&NSMenuItem::separatorItem(mtm)),
                    MenuEntry::Submenu { label, items } => {
                        let item = make_item(mtm, label, None, "");
                        let sub = self.build(mtm, items, actions);
                        item.setSubmenu(Some(&sub));
                        menu.addItem(&item);
                    }
                    MenuEntry::Item { label, enabled, checked, event, quit_key } => {
                        let action = event.as_ref().map(|_| sel!(menuItemChosen:));
                        let item = make_item(mtm, label, action, if *quit_key { "q" } else { "" });
                        if let Some(event) = event {
                            item.setTag(actions.len() as isize);
                            actions.push(event.clone());
                            unsafe { item.setTarget(Some(self)) };
                        }
                        item.setEnabled(*enabled);
                        if let Some(on) = checked {
                            item.setState(if *on { NSControlStateValueOn } else { NSControlStateValueOff });
                        }
                        menu.addItem(&item);
                    }
                }
            }
            menu
        }

        #[allow(deprecated)]
        fn pop_up_menu(&self, mtm: MainThreadMarker) {
            let entries = self.ivars().menu.borrow().clone();
            let mut actions = Vec::new();
            let menu = self.build(mtm, &entries, &mut actions);
            *self.ivars().actions.borrow_mut() = actions;
            let item = self.ivars().item.borrow().clone();
            if let Some(item) = item {
                item.popUpStatusItemMenu(&menu);
            }
        }
    }

    fn make_item(
        mtm: MainThreadMarker,
        label: &str,
        action: Option<objc2::runtime::Sel>,
        key: &str,
    ) -> Retained<NSMenuItem> {
        unsafe {
            NSMenuItem::initWithTitle_action_keyEquivalent(
                NSMenuItem::alloc(mtm),
                &NSString::from_str(label),
                action,
                &NSString::from_str(key),
            )
        }
    }

    /// The status item and its click/menu target.
    pub struct Tray {
        item: Retained<NSStatusItem>,
        target: Retained<TrayTarget>,
        applied: Option<(String, Option<TrayImage>)>,
    }

    impl Tray {
        /// `createTray`: the item starts with the app mark and no title.
        pub fn new(tx: async_channel::Sender<TrayEvent>) -> Option<Self> {
            let mtm = MainThreadMarker::new()?;
            let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
            let target = TrayTarget::new(mtm, tx);
            let button = item.button(mtm)?;
            unsafe {
                button.setTarget(Some(&target));
                button.setAction(Some(sel!(statusItemClicked:)));
            }
            button.sendActionOn(NSEventMask::LeftMouseUp | NSEventMask::RightMouseUp);
            button.setImagePosition(NSCellImagePosition::ImageLeft);
            *target.ivars().item.borrow_mut() = Some(item.clone());
            let mut tray = Tray { item, target, applied: None };
            tray.set_appearance("", None);
            Some(tray)
        }

        /// `tray.setTitle` / `tray.setImage`, skipped when unchanged
        /// (`appliedMacTrayAppearance`). `None` is the app mark.
        pub fn set_appearance(&mut self, title: &str, image: Option<TrayImage>) {
            let image = image.or_else(|| {
                Some(TrayImage {
                    png: super::super::tray_image::APP_TRAY_PNG.to_vec(),
                    width: 44,
                    height: 44,
                    template: true,
                })
            });
            if self.applied.as_ref().is_some_and(|(t, i)| t == title && *i == image) {
                return;
            }
            let Some(mtm) = MainThreadMarker::new() else { return };
            let Some(button) = self.item.button(mtm) else { return };
            if self.applied.as_ref().is_none_or(|(t, _)| t != title) {
                button.setTitle(&NSString::from_str(title));
            }
            if let Some(img) = image.as_ref() {
                let data = NSData::with_bytes(&img.png);
                if let Some(ns) = NSImage::initWithData(NSImage::alloc(), &data) {
                    let width = img.width as f64 * ICON_HEIGHT / img.height.max(1) as f64;
                    ns.setSize(NSSize::new(width, ICON_HEIGHT));
                    ns.setTemplate(img.template);
                    button.setImage(Some(&ns));
                }
            }
            self.applied = Some((title.to_string(), image));
        }

        /// The menu shown on the next right click.
        pub fn set_menu(&self, entries: Vec<MenuEntry>) {
            *self.target.ivars().menu.borrow_mut() = entries;
        }

        /// The item's frame in Cocoa screen coordinates (bottom-left origin):
        /// `tray.getBounds()`.
        pub fn frame(&self) -> Option<NSRect> {
            let mtm = MainThreadMarker::new()?;
            let window = self.item.button(mtm)?.window()?;
            Some(window.frame())
        }

        /// The current title (for logs).
        pub fn title(&self) -> String {
            self.applied.as_ref().map(|(t, _)| t.clone()).unwrap_or_default()
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            NSStatusBar::systemStatusBar().removeStatusItem(&self.item);
            *self.target.ivars().item.borrow_mut() = None;
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use super::{MenuEntry, TrayEvent, TrayImage};

    pub struct Tray;

    impl Tray {
        pub fn new(_: async_channel::Sender<TrayEvent>) -> Option<Self> {
            None
        }
        pub fn set_appearance(&mut self, _: &str, _: Option<TrayImage>) {}
        pub fn set_menu(&self, _: Vec<MenuEntry>) {}
        pub fn title(&self) -> String {
            String::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[::core::prelude::v1::test]
    fn menu_template_shape() {
        let state = MenuState {
            refreshing: false,
            views: vec![("status", false)],
            tray_content: "cost".into(),
            presentation: "tray".into(),
            version: "0.1.0".into(),
            notch: None,
            codex_accounts: Vec::new(),
        };
        let menu = build_menu(&state, &|k| k.to_string(), &|v| format!("v{v}"));
        assert_eq!(menu.len(), 10);
        // Two Codex accounts add the read-only account submenu after Dashboard.
        let codex = MenuState {
            codex_accounts: vec![("a@x.com".into(), false), ("b@x.com".into(), true)],
            ..Default::default()
        };
        let with_codex = build_menu(&codex, &|k| k.to_string(), &|v| v.to_string());
        let MenuEntry::Submenu { label, items } = &with_codex[3] else { panic!() };
        assert_eq!(label, "trayMenu.codexAccountCurrent");
        assert!(matches!(&items[1], MenuEntry::Item { checked: Some(true), enabled: false, event: None, .. }));
        let MenuEntry::Submenu { items, .. } = &menu[4] else { panic!() };
        assert_eq!(items.len(), 17);
        assert!(matches!(&items[1], MenuEntry::Item { checked: Some(true), .. }));
        let MenuEntry::Submenu { items, .. } = &menu[1] else { panic!() };
        assert!(matches!(&items[5], MenuEntry::Item { enabled: false, .. }));
        assert!(matches!(&menu[9], MenuEntry::Item { event: Some(TrayEvent::Quit), .. }));
    }

    // notchTrayMenu.test.js: the Notch submenu's rows and patches.
    #[::core::prelude::v1::test]
    fn notch_submenu() {
        let notch =
            NotchMenuState { enabled: false, hover_action: "open".into(), summary_enabled: true, ..Default::default() };
        let state = MenuState { notch: Some(notch), ..Default::default() };
        let menu = build_menu(&state, &|k| k.to_string(), &|v| v.to_string());
        if !cfg!(target_os = "macos") {
            return;
        }
        let MenuEntry::Submenu { label, items } = &menu[6] else { panic!() };
        assert_eq!(label, "settings.notch.title");
        assert_eq!(items.len(), 9);
        assert!(matches!(
            &items[0],
            MenuEntry::Item {
                checked: Some(false),
                event: Some(TrayEvent::SetNotch("notchEnabled", serde_json::Value::Bool(true))),
                ..
            }
        ));
        assert!(matches!(&items[3], MenuEntry::Item { checked: Some(true), .. }));
        assert!(matches!(
            &items[6],
            MenuEntry::Item {
                checked: Some(false),
                event: Some(TrayEvent::SetNotch("notchHideSummaryInFullScreen", serde_json::Value::Bool(true))),
                ..
            }
        ));
        assert!(matches!(&items[8], MenuEntry::Item { event: Some(TrayEvent::OpenNotchSettings), .. }));
    }
}
