//! `ShellOverlay` of `PhotoReview.Shell.Win32/Overlay/ShellOverlay.cs`: the HUD of the shell (toolbar, status line, folder info, zoom indicator, capture-pair badge), its auto-hide, fades, buttons, Tools menu and tooltips.
//! One type, [`state::ShellOverlay`], in one `Rc`; each file (`state`, `layout`, `hit_test`, `autohide`, `input`, `paint`) adds an `impl ShellOverlay` block.
//! It knows neither `MainViewModel` nor an `HWND` and contains no `unsafe`; all but `state` are pure over injected seams.

pub mod autohide;
pub mod hit_test;
pub mod input;
pub mod layout;
pub mod paint;
pub mod state;
