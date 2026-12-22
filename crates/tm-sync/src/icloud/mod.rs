//! iCloud Drive sync (M6c): a small, file-backed adapter. Each writer owns one
//! file per kind and readers reduce the valid files locally. Ports upstream
//! `src/electron/icloudSync.js` ([`store`]) and `icloudSyncRuntime.js`
//! ([`runtime`]).
//!
//! # Namespacing (never overwrite upstream's records)
//!
//! Upstream writes `iCloud Drive/Token Monitor/sync-v1/{devices,deletions,
//! subscriptions,fixed-ranges}`. The rewrite writes **only** to the sibling
//! `Token Monitor/rs-sync-v1/` with the same layout and document formats, and
//! keeps its revision ledger at `~/Library/Application Support/Token
//! Monitor/rs-icloud-revisions-<hash>.json`. Upstream's `sync-v1/devices`,
//! `sync-v1/deletions` and `sync-v1/fixed-ranges` are read read-only so a
//! mixed fleet still shows upstream Macs; upstream tombstones apply only to
//! upstream records. A rewrite tombstone for an upstream record is written to
//! the rewrite's own deletion snapshot with the extra field
//! `"namespace": "sync-v1"`. When one device id appears in both namespaces the
//! record with the newer `updatedAt` wins (ties prefer the rewrite's).
//! Upstream subscription snapshots are not read (subscriptions are M8).

mod documents;
mod fsio;
pub mod runtime;
pub mod store;

pub use documents::*;
pub use fsio::*;
pub use runtime::{IcloudSyncRuntime, RuntimeOptions, RuntimeStatus};
pub use store::{IcloudSyncStore, StoreOptions};

use crate::delta::MAX_JSON_BODY_BYTES;

/// `ICLOUD_SCHEMA_VERSION`.
pub const ICLOUD_SCHEMA_VERSION: u64 = 1;
/// `SUBSCRIPTION_SCHEMA_VERSION`: snapshots with plan history (v2).
pub const SUBSCRIPTION_SCHEMA_VERSION: u64 = 2;
/// `ICLOUD_SYNC_DIR`.
pub const ICLOUD_SYNC_DIR: &str = "Token Monitor";
/// The rewrite's writable namespace inside [`ICLOUD_SYNC_DIR`].
pub const RS_SYNC_VERSION_DIR: &str = "rs-sync-v1";
/// Upstream's `ICLOUD_SYNC_VERSION_DIR` (read-only for the rewrite).
pub const UPSTREAM_SYNC_VERSION_DIR: &str = "sync-v1";
/// `CONTENT_FIXED_RANGES`: content-addressed fixed-range pages.
pub const CONTENT_FIXED_RANGES: &str = "content-v1";
/// `MAX_DEVICE_ID_LENGTH`.
pub const MAX_DEVICE_ID_LENGTH: usize = 512;
/// `MAX_WRITER_ID_LENGTH`.
pub const MAX_WRITER_ID_LENGTH: usize = 512;
/// `MAX_ICLOUD_DOCUMENT_BYTES`: the Hub request limit.
pub const MAX_ICLOUD_DOCUMENT_BYTES: usize = MAX_JSON_BODY_BYTES;
/// `MAX_REVISION_LEDGER_BYTES`: room for one pending subscription snapshot.
pub const MAX_REVISION_LEDGER_BYTES: usize = 2 * MAX_JSON_BODY_BYTES;
/// `MAX_DELETIONS_PER_WRITER`.
pub const MAX_DELETIONS_PER_WRITER: usize = 512;
/// `DEFAULT_STALE_AFTER_MS`.
pub const DEFAULT_STALE_AFTER_MS: u64 = 10 * 60 * 1000;
/// `REVISION_LEDGER_SCHEMA_VERSION`.
pub const REVISION_LEDGER_SCHEMA_VERSION: u64 = 1;
/// `MAX_FIXED_RANGE_FILE_BYTES`.
pub const MAX_FIXED_RANGE_FILE_BYTES: usize = crate::fixed_range::FIXED_RANGE_PAGE_BYTES + 2048;

#[cfg(test)]
mod tests;
