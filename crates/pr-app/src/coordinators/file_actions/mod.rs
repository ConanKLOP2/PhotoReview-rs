//! `FileActionController` (C# `PhotoReview.App.Shared/Coordinators/FileActionController.cs`), split over four files:
//! `recycle` (owns the struct and the constructor), `actions`, `undo` and `move_copy`.

pub mod actions;
pub mod move_copy;
pub mod recycle;
pub mod undo;
