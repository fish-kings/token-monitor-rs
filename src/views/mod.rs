//! Main-window views. Each view lives in its own module as an
//! `impl TokenMonitor` block plus its own state struct, so views can be
//! developed independently. The shell (`app.rs`) calls the hooks below.

pub mod devices;
pub mod home;
pub mod models;
pub mod projects;
pub mod sessions;
pub mod tools;
pub mod trends;

use gpui_kit::*;

use crate::app::TokenMonitor;
use crate::assets::ui_icon;

/// The main views, in upstream default order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    Home,
    Tools,
    Models,
    Sessions,
    Projects,
    Devices,
    Limits,
    Trends,
    Subscriptions,
}

impl View {
    pub const ALL: [View; 9] = [
        View::Home,
        View::Tools,
        View::Models,
        View::Sessions,
        View::Projects,
        View::Devices,
        View::Limits,
        View::Trends,
        View::Subscriptions,
    ];

    pub fn label(self) -> &'static str {
        match self {
            View::Home => "Home",
            View::Tools => "Tools",
            View::Models => "Models",
            View::Sessions => "Sessions",
            View::Projects => "Projects",
            View::Devices => "Devices",
            View::Limits => "Limits",
            View::Trends => "Trends",
            View::Subscriptions => "Subscriptions",
        }
    }

    pub fn icon(self) -> SharedString {
        match self {
            View::Home => ui_icon("views", "home"),
            View::Tools => ui_icon("views", "tool"),
            View::Models => ui_icon("views", "model"),
            View::Sessions => ui_icon("views", "session"),
            View::Projects => ui_icon("views", "project"),
            View::Devices => ui_icon("views", "device"),
            View::Limits => ui_icon("views", "limits"),
            View::Trends => ui_icon("views", "trends"),
            View::Subscriptions => ui_icon("settings", "subscriptions"),
        }
    }

    pub fn milestone(self) -> Option<&'static str> {
        match self {
            View::Home
            | View::Tools
            | View::Models
            | View::Sessions
            | View::Projects
            | View::Devices
            | View::Trends => None,
            View::Limits => Some("M5"),
            View::Subscriptions => Some("M8"),
        }
    }
}

impl TokenMonitor {
    /// The view body between the total panel and the footer.
    pub(crate) fn render_view_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        match self.view {
            View::Home => self.render_home(cx),
            View::Tools => self.render_tools(cx),
            View::Models => self.render_models(cx),
            View::Sessions => self.render_sessions(cx),
            View::Projects => self.render_projects(cx),
            View::Devices => self.render_devices(cx),
            View::Trends => self.render_trends(cx),
            View::Limits | View::Subscriptions => self.render_placeholder(self.view).into_any_element(),
        }
    }

    /// Controls the view adds to the footer, between the view switcher and
    /// the settings button (e.g. Tools' Tokens/Models toggle).
    pub(crate) fn render_view_footer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.view {
            View::Tools => self.tools_footer(cx),
            View::Sessions => self.sessions_footer(cx),
            View::Projects => self.projects_footer(cx),
            _ => None,
        }
    }

    /// Controls on the right of the total cost line (Sessions' sort and
    /// search toggles).
    pub(crate) fn render_total_actions(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.view {
            View::Sessions => self.sessions_total_actions(cx),
            _ => None,
        }
    }

    /// Whether the TOTAL TOKENS panel is shown above the view body.
    pub(crate) fn view_shows_total(&self) -> bool {
        match self.view {
            View::Home => self.home_shows_total(),
            View::Sessions => self.sessions_shows_total(),
            _ => true,
        }
    }
}
