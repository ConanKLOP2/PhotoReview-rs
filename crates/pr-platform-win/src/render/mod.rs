//! `pr_platform_win::render`: the Direct2D renderer of `PhotoReview.Shell.Rendering`.
//!
//! The render TRAITS live in `pr_app::services::render`; this module is their Direct2D implementation.

pub mod device;
pub mod draw_context;
pub mod image_cache;
pub mod keep_alive;
pub mod surface;
pub mod text;
