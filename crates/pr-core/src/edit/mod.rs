//! Rust-only quick edit and export (`docs/LIGHTROOM-PLAN.md`, stage E). No C# counterpart.
//!
//! The app keeps the edit recipes and their versions itself, in `edits.json`, the presets in `presets.json`, the export
//! options in `export.json` and local adjustments in `edit-locals`; the photos are never changed.

mod develop_json;
pub mod export_format;
pub mod export_name;
pub mod export_settings;
pub mod local;
pub mod local_store;
pub mod preset;
pub mod recipe;
pub mod srgb_icc;
pub mod store;
pub mod versions;
