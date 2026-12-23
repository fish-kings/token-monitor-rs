//! Token Monitor limits runtime (upstream `src/shared/limits/runtime.js`,
//! `registry.js`, `collector.js`, account slots, outbound transport,
//! `credentialStore.js`, `electron/limits/history*`).
//! The data model lives in `tm_core::limits`. See `README.md` for the
//! provider contract.

// `ProbeError` carries several optional diagnostic fields; it is returned
// only on the cold failure path, so its size is not worth boxing.
#![allow(clippy::result_large_err)]

pub mod account_slots;
pub mod accounts;
pub mod cli_env;
pub mod codex_forecast;
pub mod collector;
pub mod credentials;
pub mod error;
pub mod history;
pub mod http;
pub mod probe;
pub mod provider;
pub mod providers;
pub mod registry;
pub mod runtime;
pub mod service;
pub mod slot_fetcher;

/// Environment variables as a provider sees them.
pub type Env = std::collections::BTreeMap<String, String>;

/// The process environment.
pub fn process_env() -> Env {
    std::env::vars().collect()
}

pub use error::ProbeError;
pub use provider::{LimitsProvider, ProbeContext, ProbeOptions};
pub use registry::Registry;
pub use runtime::{LimitsConfig, LimitsRuntime};
pub use service::{LimitsService, LimitsUpdate, ServiceOptions};
