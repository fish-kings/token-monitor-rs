//! Token Monitor embedded Hub server: a wire-compatible port of upstream's
//! Node Hub (`src/hub/server.js` + `src/hub/sqliteStore.js`).
//!
//! ```no_run
//! use tm_hub::{Hub, HubConfig};
//! let handle = Hub::start(HubConfig { secret: "s3cret".into(), ..HubConfig::default() })?;
//! handle.ingest(&serde_json::json!({"deviceId": "mac", "today": {"totalTokens": 1}}))?;
//! handle.stop()?;
//! # anyhow::Ok(())
//! ```

mod hub;
mod json;
pub mod project_pages;
mod server;
pub mod store;
pub mod subscriptions;
pub mod sync_content;

pub use hub::{
    DEFAULT_DATA_FILE, DEFAULT_PORT, DEFAULT_STALE_AFTER_MS, Hub, HubConfig, HubError, current_hub_build,
    normalize_hub_host_https_url, resolve_bind_host,
};
pub use server::HubHandle;
pub use sync_content::TitlePolicyRequest;
