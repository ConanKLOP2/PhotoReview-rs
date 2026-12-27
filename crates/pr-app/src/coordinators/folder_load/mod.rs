//! `FolderLoadCoordinator` (C# `PhotoReview.App.Shared/Coordinators/FolderLoadCoordinator.cs`), split over four files:
//! `state`, `load`, `reload` and `skipped`. The struct is defined once, in `state`. `listing` (Rust-only) lists a folder
//! without the coordinator.

mod listing;
pub mod load;
pub mod reload;
pub mod skipped;
pub mod state;

pub use listing::{FolderListing, list_folder_photos};
