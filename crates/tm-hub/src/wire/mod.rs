//! Hub wire logic shared with the client side.
//!
//! These modules duplicate pieces `tm-sync` is porting at the same time
//! (`tm_sync::protocol`, `tm_sync::delta`, `tm_sync::aggregate`); they are
//! kept behind this one module so the server can switch to tm-sync's
//! versions without touching the HTTP layer.

pub mod history;
pub mod json;
pub mod limits;
pub mod patch;
pub mod protocol;
pub mod upload;
pub mod usage;
