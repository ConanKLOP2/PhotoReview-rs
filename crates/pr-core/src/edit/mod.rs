//! Rust-only quick edit and export (`docs/LIGHTROOM-PLAN.md`, stage E), no C# counterpart. The app keeps the recipes itself,
//! in `edits.json`; the photos are never changed.

pub mod export_name;
pub mod recipe;
pub mod store;
