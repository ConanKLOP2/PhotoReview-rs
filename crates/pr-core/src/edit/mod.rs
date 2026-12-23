//! Rust-only quick edit and export (`docs/LIGHTROOM-PLAN.md`, stage E). No C# counterpart.
//!
//! The app keeps the edit recipes itself, in `edits.json`; the photos are never changed.

pub mod export_name;
pub mod recipe;
pub mod store;
