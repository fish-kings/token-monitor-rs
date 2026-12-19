//! Built-in limits providers: one file per provider (`<id>.rs`), one
//! registration line per provider below, in catalog order. See the crate
//! README ("Adding a provider").

use std::sync::Arc;

use crate::provider::LimitsProvider;

/// A scriptable provider for runtime tests (never registered).
pub mod fake;
/// Shared provider helpers (`limits/providerHelpers.js`).
pub mod helpers;

// Provider modules (one line each, catalog order):
pub mod claude;
pub mod codex;

/// Every built-in provider.
pub fn builtin() -> Vec<Arc<dyn LimitsProvider>> {
    vec![
        // Registrations (one line each, catalog order):
        Arc::new(claude::ClaudeLimits::new()),
        Arc::new(codex::CodexLimits::new()),
    ]
}
