//! Main-window views. Each view lives in its own module as an
//! `impl TokenMonitor` block plus its own state struct, so views can be
//! developed independently. The shell (`app.rs`) calls the hooks below.

pub mod devices;
pub mod home;
pub mod limits;
pub mod models;
pub mod projects;
pub mod session_links;
pub mod sessions;
pub mod status;
pub mod subscriptions;
pub mod tools;
pub mod trends;

use gpui_kit::*;

use crate::app::{RangeSource, TokenMonitor};
use crate::assets::ui_icon;
use crate::i18n::t;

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
    /// M8d: official service status pages.
    Status,
}

impl View {
    pub const ALL: [View; 10] = [
        View::Home,
        View::Tools,
        View::Models,
        View::Sessions,
        View::Projects,
        View::Devices,
        View::Limits,
        View::Trends,
        View::Subscriptions,
        View::Status,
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
            View::Status => "Status",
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
            View::Status => ui_icon("views", "status"),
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
            | View::Limits
            | View::Trends
            | View::Subscriptions
            | View::Status => None,
        }
    }
}

impl TokenMonitor {
    /// The view body between the total panel and the footer.
    pub(crate) fn render_view_body(&mut self, cx: &mut Context<Self>) -> AnyElement {
        if let Some(key) = self.period_message_key() {
            return render_period_message(t(key));
        }
        match self.view {
            View::Home => self.render_home(cx),
            View::Tools => self.render_tools(cx),
            View::Models => self.render_models(cx),
            View::Sessions => self.render_sessions(cx),
            View::Projects => self.render_projects(cx),
            View::Devices => self.render_devices(cx),
            View::Trends => self.render_trends(cx),
            View::Limits => self.render_limits(cx),
            View::Subscriptions => self.render_subscriptions(cx),
            View::Status => self.render_status(cx),
        }
    }

    /// `fixedPeriodMessageKey`: why the selected range cannot be shown in
    /// this view (Limits and Subscriptions read nothing from the range).
    pub(crate) fn period_message_key(&self) -> Option<&'static str> {
        if matches!(self.view, View::Limits | View::Subscriptions | View::Status) {
            return None;
        }
        match self.range_source() {
            RangeSource::Native => None,
            // History has totals, tools and models, but no sessions/projects.
            RangeSource::History => match self.view {
                View::Sessions => Some("periodRange.sessionUnavailable"),
                View::Projects => Some("periodRange.projectUnavailable"),
                _ => None,
            },
            RangeSource::Loading if self.scanner_missing() => self.scanner_message_key(),
            RangeSource::Loading => Some(match self.view {
                View::Sessions => "periodRange.sessionLoading",
                View::Projects => "periodRange.projectLoading",
                _ => "periodRange.loading",
            }),
            RangeSource::HistoryDisabled => Some(match self.view {
                View::Sessions => "periodRange.sessionUnavailable",
                View::Projects => "periodRange.projectUnavailable",
                _ => "periodRange.historyDisabled",
            }),
            RangeSource::Unavailable => Some(match self.view {
                View::Sessions => "periodRange.sessionUnavailable",
                View::Projects => "periodRange.projectUnavailable",
                _ => "periodRange.historyUnavailable",
            }),
        }
    }

    /// Controls the view adds to the footer, between the view switcher and
    /// the settings button (e.g. Tools' Tokens/Models toggle).
    pub(crate) fn render_view_footer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.period_message_key().is_some() {
            return None;
        }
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
        if self.period_message_key().is_some() {
            return None;
        }
        match self.view {
            View::Sessions => self.sessions_total_actions(cx),
            _ => None,
        }
    }

    /// Whether the TOTAL TOKENS panel is shown above the view body.
    pub(crate) fn view_shows_total(&self) -> bool {
        if self.period_message_key().is_some() {
            return true;
        }
        match self.view {
            View::Home => self.home_shows_total(),
            View::Sessions => self.sessions_shows_total(),
            _ => true,
        }
    }
}

/// `.fixed-period-message`: centred muted text in place of the view.
fn render_period_message(message: SharedString) -> AnyElement {
    div()
        .id("fixed-period-message")
        .flex_1()
        .min_h_0()
        .flex()
        .items_center()
        .justify_center()
        .px(px(24.))
        .pb(px(12.))
        .text_size(crate::theme::ts(11.))
        .line_height(relative(1.55))
        .text_color(crate::theme::muted())
        .text_center()
        .child(message)
        .into_any_element()
}
