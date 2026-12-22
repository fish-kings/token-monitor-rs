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
//! - [`aggregate`]: `aggregateDevices`, period expiry, session device sources.
//! - [`fixed_range`]: fixed-range index/page encoding (`fixedRangeSync.js`).
//! - [`content`]: shared sync settings and title policy (`syncContent.js`).
//! - [`interval`]: upload interval / staleness rules (`syncUploadInterval.js`).
//! - [`build_info`]: hub build identity and comparison.
//!
//! The desktop client runtime ([`client`]: uploader, scheduler, SSE stream,
//! build probe) is behind the default `client` feature.

pub mod aggregate;
pub mod build_info;
pub mod content;
pub mod delta;
pub mod fixed_range;
pub mod interval;
pub mod payload;
pub mod protocol;
pub mod record;

#[cfg(feature = "client")]
pub mod client;
