//! Port of `PhotoReview.Shell.Win32/Dialogs/Native/BenchmarkDialog.cs` (661 lines, baseline `d92d6aae`).
//!
//! The Win32 view of `BenchmarkPresenter` (WPF `BenchmarkWindow`): a MODELESS, resizable window with the folder and image-limit boxes, the profile list, Run / Quick check
//! / Cancel, a progress bar and status line, the sortable result grid and Open report / Open result folder / Close. The presenter owns every rule; the view copies values
//! into the controls. Tab, Esc and Enter reach `IsDialogMessage` through the shell loop's modeless filter.
//! `state.rs` holds the one `impl DialogContent`; its hooks delegate to inherent methods that `results.rs` and `run.rs` add to `BenchmarkContent`.

pub mod layout;
pub mod results;
pub mod run;
pub mod state;

pub use self::state::{BenchmarkContent, BenchmarkDialog, BenchmarkOptions, OpenInExplorerFn, PickFolderFn};
