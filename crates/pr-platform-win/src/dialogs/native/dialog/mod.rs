//! Port of `PhotoReview.Shell.Win32/Dialogs/Native/NativeDialog.cs` (1459 lines), the base class of every native dialog: trait [`DialogContent`] for the hooks, handle [`NativeDialog`] (an `Rc` of the shared state) for the rest.
//! One `impl NativeDialog` block per file (`core`, `modal`, `dpi`, `layout`, `focus`, `events`, `tooltip`, `draw`, `result`), split on METHOD boundaries.
//! Do NOT write `core::` paths in this file: `core` is also the name of the first submodule (use `std::`).

pub mod core;
pub mod dpi;
pub mod draw;
pub mod events;
pub mod focus;
pub mod layout;
pub mod modal;
pub mod result;
pub mod tooltip;

pub use self::core::{
    DialogContent, DialogError, ID_CANCEL, ID_OK, ListItemText, NativeDialog, WS_DEFAULT_DIALOG, default_chrome,
};
pub use self::tooltip::ItemTipProvider;
