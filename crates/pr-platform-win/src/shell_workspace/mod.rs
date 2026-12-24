//! Rust-only (no C# counterpart): the frame of the workspace layout and the layout switch button in the main window
//! (ADR-D-2026-12-24, plan sections 1.3 to 1.6, step W5). `pr_app::workspace` says what is where; this module draws it,
//! takes its mouse input and moves the image area.

pub mod feature;
pub mod input;
pub mod pace;
pub mod paint;
pub mod thumbs;
