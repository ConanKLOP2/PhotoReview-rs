//! `ImagePresenter` (C# `Coordinators/ImagePresenter.cs`), split into `state`, `zoom`, `present_a`, `present_b`, `missing`,
//! `compare_pair` and `photo_info`, one file per slice.

pub mod compare_pair;
pub mod detail;
pub mod missing;
pub mod photo_info;
pub mod present_a;
pub mod present_b;
pub mod rename;
pub mod state;
pub mod zoom;

pub use photo_info::PhotoInfo;
pub use state::{
    ImageChange, ImagePresenter, ImagePresenterDeps, PresentError, PresentRequest, PresenterChanges, PresenterEnv,
};
