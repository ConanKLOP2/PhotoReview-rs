//! Rust-only quick edit and export (`docs/LIGHTROOM-PLAN.md`, stage E). No C# counterpart.
//!
//! The app keeps the edit recipes itself, in `edits.json`, and the presets in `presets.json`; the photos are never
//! changed.

// The store and the presets read and write through it once they keep the new values.
#[allow(dead_code)]
mod develop_json;
pub mod export_name;
pub mod preset;
pub mod recipe;
pub mod store;
