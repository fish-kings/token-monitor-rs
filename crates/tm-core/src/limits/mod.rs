//! AI tool limits (quota / balance) data model — the pure half of upstream
//! `src/shared/limits/*`. Collectors, scheduling timers, credentials and
//! history storage live in the `tm-limits` crate and build on these types.
//!
//! - [`model`]: the wire types ([`LimitsSummary`], [`LimitProvider`],
//!   [`LimitWindow`], balances, reset credits) and `normalize_*` from loose
//!   JSON (`core.js`), plus multi-device aggregation.
//! - [`catalog`]: provider ids/labels/order and product ids
//!   (`providers.js`, `products.js`).
//! - [`policy`]: per-provider observation policies (`providerPolicies.js`).
//! - [`display`]: window labels, money and window text
//!   (`windowLabels.js`, `balanceDisplay.js`, `windowText.js`).
//! - [`scope`]: refresh scopes and row matching (`accountScope.js`).
//! - [`schedule`]: reset boundaries, burn-rate urgency, retry backoff and
//!   refresh settings (`resetBoundary.js`, `burnRate.js`, `retryPolicy.js`).
//! - [`failure`]: redacted failure details (`failureDetail.js`).
//! - [`free_models`]: a provider that reads free models, not a quota (own).
//! - [`usage_items`]: card row identities and their settings (`usageItems.js`).
//! - [`util`]: JS-compatible coercions, ISO timestamps, `hash_key`.

pub mod catalog;
pub mod demo;
pub mod display;
pub mod failure;
pub mod free_models;
pub mod model;
pub mod policy;
pub mod schedule;
pub mod scope;
pub mod usage_items;
pub mod util;

pub use model::{
    LimitProvider, LimitStatus, LimitWindow, LimitsSummary, ProviderBalance, ResetCredits, WindowKind, WindowMetric,
    normalize_limit_provider, normalize_limit_window, normalize_limits_summary,
};
pub use scope::RefreshScope;
