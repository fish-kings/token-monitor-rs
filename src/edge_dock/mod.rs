//! Edge dock (upstream `src/electron/edgeDock/`): a slim rail of limit and
//! usage readouts docked to a screen edge, revealed by pushing the pointer to
//! the edge. Pure placement/intent logic lives in [`geometry`] and [`shapes`];
//! settings in [`settings`].

pub mod cells;
pub mod controller;
pub mod geometry;
pub mod inputs;
pub mod material;
pub mod motion;
pub mod native;
pub mod settings;
pub mod shapes;
pub mod view;
pub mod window;

pub use window::install;
pub mod composer;
pub mod history;
pub mod settings_panel;
