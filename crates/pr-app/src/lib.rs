//! Port target: `PhotoReview.App` (composition root, windows, view models). UI framework: docs/adr/R0001.

// The in-crate presenter tests include the shared fakes of `tests/support`, which name the crate as an outside user does.
#[cfg(test)]
extern crate self as pr_app;

pub mod coordinators;
pub mod input;
pub mod localization;
pub mod menus;
pub mod misc;
pub mod overlay;
pub mod presenters;
pub mod services;
pub mod startup;
pub mod theme;
pub mod video;
pub mod viewing;
pub mod viewmodels;
pub mod viewport;
pub mod windowing;
pub mod workspace;
