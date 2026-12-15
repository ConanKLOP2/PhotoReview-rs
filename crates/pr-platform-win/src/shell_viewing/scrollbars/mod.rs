//! The self-drawn scroll bars of the main window: `PhotoReview.Shell.Win32/Viewing/ScrollBars.cs`, split over four files by responsibility (`state`, `layout`, `input`, `paint`).
//!
//! One type, [`ShellScrollBars`], declared with ALL its fields in `state.rs`; the other files add `impl` blocks. The pure geometry is `pr_app::viewing::scrollbar_geometry`, the two OS calls are `shell_viewing::scrollbar_native`.

pub mod input;
pub mod layout;
pub mod paint;
pub mod state;

pub use state::{ScrollBarColors, ScrollBarOptions, ScrollBarPalette, ShellScrollBars, thumb_shape_for};
