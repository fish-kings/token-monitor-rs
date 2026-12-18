//! The settings panel (upstream `#settingsPanel`). Placeholder: owned by the
//! M3 settings work.

pub mod appearance;

use gpui_kit::*;

use crate::app::TokenMonitor;

impl TokenMonitor {
    /// Persist `self.settings` (see `settings::Settings::save`).
    pub(crate) fn save_settings(&mut self) {}

    /// The panel body shown while settings are open.
    pub(crate) fn render_settings_panel(&mut self, _cx: &mut Context<Self>) -> AnyElement {
        div().into_any_element()
    }
}
