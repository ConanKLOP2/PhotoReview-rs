//! Thin executable package above `pr-app` and `pr-platform-win`: `pr-platform-win` depends on `pr-app`, so everything that names both lives here.
//! Port target: the composition root of `PhotoReview.App`.

pub mod composition;

/// Composition root, production dialog adapter and start-up: see `startup/mod.rs`.
#[cfg(windows)]
pub mod startup;

/// Phase 0 UI spike (docs/adr/R0001): Win32 window + Direct2D viewer used to measure switch time.
#[cfg(all(windows, feature = "ui-spike"))]
pub mod spike;

/// Process entry point: the Rust `Program.cs`. `main.rs` is a three-line call into it.
#[cfg(windows)]
pub mod entry;
