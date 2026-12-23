//! Token Monitor CLI (`tm`): a port of upstream's `src/agent/` — the
//! headless Agent, the standalone Hub, Agent + Hub, the setup and settings
//! flows, diagnostics, the update check and the terminal dashboards.

pub mod agent;
pub mod brand;
pub mod cli;
pub mod config;
pub mod diagnostics;
pub mod edit_settings;
pub mod hub_cli;
pub mod lock;
pub mod preferences;
pub mod prompts;
pub mod roles;
pub mod scanner;
pub mod seed_clients;
pub mod settings;
pub mod setup;
pub mod title_sync;
pub mod tui;
pub mod update;
