//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E1): quick-edit recipes. The app keeps them itself, in
//! `edits.json`; the photos are never changed.

pub mod recipe;
pub mod store;
