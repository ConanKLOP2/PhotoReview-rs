//! Port of `PhotoReview.Shell.Win32/Dialogs/Native/NativeControls.cs` (552 lines), split at class boundaries: [`basic`] (C# lines 1-252: combo and list box),
//! [`list_tree`] (254-498: `ListViewControl`), [`custom`] (500-552: progress, trackbar, button state).
//! Each type wraps the messages of ONE standard window class; the dark colours come from `chrome::DarkDialogChrome` and the `draw_item` / `custom_draw` helpers.

pub mod basic;
pub mod custom;
pub mod list_tree;
