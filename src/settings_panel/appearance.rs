//! Appearance section of the settings panel. Placeholder: owned by the M3
//! appearance work.

use gpui_kit::*;

use crate::app::TokenMonitor;

impl TokenMonitor {
    pub(crate) fn render_appearance_section(&mut self, _cx: &mut Context<Self>) -> AnyElement {
        div().into_any_element()
    }
}
