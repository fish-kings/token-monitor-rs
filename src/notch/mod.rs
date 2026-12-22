//! MacBook notch panel (upstream `src/electron/notch/` +
//! `renderer/notch/`): a separate window that hugs the camera housing,
//! shows a compact summary in its ears, grows on hover and opens into a
//! fixed-height panel with Home, Limits, Sessions and Breakdown pages.
//! Pure geometry lives in [`geometry`], settings in [`settings`].

pub mod controller;
pub mod data;
pub mod geometry;
pub mod material;
pub mod screen;
pub mod settings;
pub mod view;
pub mod window;

pub use window::install;
pub mod blur;
pub mod composer;
pub mod native;
pub mod number_roll;
pub mod settings_panel;
