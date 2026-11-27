//! Folder Orbit desktop preview (Slice 3–5): disk list, explicit Scan and
//! Choose Folder…, progress, Cancel, logical-size result, sunburst and ranked
//! list with drill-down, keyboard navigation, and context actions.
//!
//! `actions`, `chart`, `model` and `volume` are portable. Everything
//! OS-specific sits behind [`volume::VolumeProvider`] and
//! [`model::FolderPicker`]; the only `unsafe` code is in the macOS adapter.

pub mod actions;
pub mod chart;
pub mod geometry;
pub mod issues;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod model;
pub mod nav;
#[cfg(feature = "egui-ui")]
pub mod ui;
pub mod volume;
