//! Token Monitor multi-device sync (M6a): the Hub wire contract and the
//! desktop client.
//!
//! Pure modules shared with the Hub server (no HTTP; depend on this crate
//! with `default-features = false`):
//! - [`protocol`]: headers, content keys, freshness events, SSE fan-out
//!   (`hubProtocol.js`).
//! - [`delta`]: RFC 6902 stats patches, the stream receiver and upload
//!   baselines (`hubDelta.js`, `uploadDelta.js`).
//! - [`payload`]: the upload payload and its byte-budget ladder
//!   (`syncPayload.js`).
//! - [`record`]: the local device record from tm-core's usage snapshot.
//! - [`normalize`] — `normalizePeriod`/`normalizeSession`/`mergeSession`,
//!   Tokscale row extraction, live activity, `addPeriodInto` (`usage.js`).
//! - [`aggregate`]: `normalizeDeviceRecord`, `aggregateDevices`, period
//!   expiry, session device sources.
//! - [`merge`]: `mergeDeviceRecord`/`mergeSyncDeviceRecord` (untracked-client
//!   preservation, limits-only updates), `restoreDeviceHistory`.
//! - [`history`]: `aggregateHistory`, `mergeHistories`, `historyPreview` and
//!   the History revisions (`history.js`).
//! - [`limits`]: `aggregateLimits`, `mergeDeviceLimits`,
//!   `projectLimitPlanLabels` over tm-core's limits model.
//! - [`fixed_range`], [`fixed_range_pages`], [`fixed_range_uploads`]:
//!   fixed-range encoding, client pages and Hub staging.
//! - [`project_pages`]: all-time project pages (client + Hub staging).
//! - [`synced_fixed_period`]: synced fixed-range / paged-session periods.
//! - [`content`]: shared sync settings and title policy (`syncContent.js`).
//! - [`interval`]: upload interval / staleness rules (`syncUploadInterval.js`).
//! - [`build_info`]: hub build identity and comparison.
//! - [`client_health`]: the receiving-side `clientHealth` validator.
//!
//! The desktop client runtime ([`client`]: uploader with side channels,
//! scheduler, SSE stream, build probe, sync-content runtime and credentials,
//! title negotiator) is behind the default `client` feature.

pub mod aggregate;
pub mod build_info;
pub mod client_health;
pub mod content;
pub mod delta;
pub mod fixed_range;
pub mod fixed_range_pages;
pub mod fixed_range_uploads;
pub mod history;
pub mod icloud;
pub mod interval;
pub mod limits;
pub mod merge;
pub mod normalize;
pub mod payload;
pub mod project_pages;
pub mod protocol;
pub mod record;
pub mod synced_fixed_period;

#[cfg(test)]
mod test_fixtures;

#[cfg(feature = "client")]
pub mod client;
