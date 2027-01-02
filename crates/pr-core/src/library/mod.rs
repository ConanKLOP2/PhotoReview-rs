//! Rust-only (no C# counterpart): the library of `docs/LIGHTROOM-PLAN.md`. Filtering and sorting of the photos of the
//! open folder (L1, pure: nothing there reads a file), the query model of saved filters (pure too) and their store,
//! the collection store (L7), the stored results and the spending record of the photo analysis and the index of library
//! folders; the log of what the assistant server changed.

pub mod analysis_results;
pub mod analysis_spending;
pub mod assistant_log;
pub mod collections;
pub mod index;
pub mod json_store;
pub mod kept_view;
pub mod meta;
pub mod query;
pub mod recent_folders;
pub mod searches;
pub mod stacks;
pub mod view;
