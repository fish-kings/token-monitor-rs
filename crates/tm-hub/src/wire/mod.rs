//! Hub wire logic shared with the client side.
//!
//! `patch`, `upload` and the protocol helpers come from `tm_sync`; the
//! rest (record normalization/merge, Hub-side aggregation, History,
//! limits) is Hub-only and stays here; the server can switch to tm-sync's
//! versions without touching the HTTP layer.

pub mod history;
pub mod json;
pub mod limits;
pub mod patch;
pub mod protocol;
pub mod upload;
pub mod usage;
