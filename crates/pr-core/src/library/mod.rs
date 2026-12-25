//! Rust-only (no C# counterpart): the library of `docs/LIGHTROOM-PLAN.md`. Filtering and sorting of the photos of the
//! open folder (L1, pure: nothing there reads a file), the query model of saved filters (pure too), the collection
//! store (L7) and the index of library folders.
//! open folder (L1, pure: nothing there reads a file), the query model of saved filters (pure too) and the collection
//! store (L7).

pub mod collections;
pub mod index;
pub mod json_store;
pub mod meta;
pub mod query;
pub mod view;
