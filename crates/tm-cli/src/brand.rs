//! The CLI title (upstream `src/agent/brand.js`): the same Σ as the app
//! icon, bold where the terminal supports styling.

use crossterm::style::Stylize;

/// `agentTitle()`: bold `Σ Token Monitor` (plain under `NO_COLOR` or when
/// stdout is not a terminal, like Node's `styleText`).
pub fn agent_title() -> String {
    use std::io::IsTerminal;
    let plain = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty()) || !std::io::stdout().is_terminal();
    if plain { "Σ Token Monitor".to_string() } else { "Σ Token Monitor".bold().to_string() }
}

/// The text without styling (dashboards style it themselves).
pub const TITLE: &str = "Σ Token Monitor";
