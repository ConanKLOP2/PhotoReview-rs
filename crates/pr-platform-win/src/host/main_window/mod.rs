//! `pr_platform_win::host::main_window`: the main window of the Win32 shell, `PhotoReview.Shell.Win32/ShellMainWindow*.cs` and `Windowing/*`.
//!
//! The C# `ShellMainWindow` is one `partial class` over many files. The Rust twin is one type pair, [`MainWindow`] (the owner handle, `Drop` = C# `Dispose`) over
//! `MainWindowInner` (all state, `Rc`-shared with the closures that the window events and the dispatcher call), and one `impl` block per C# file:
//!
//! | file | C# |
//! |---|---|
//! | `core` | `ShellMainWindow.cs` 1-226: options, fields, constructor, `RegisterFeatures`, `AttachRenderer`, `OpenInitialAsync` |
//! | `lifecycle` | `ShellMainWindow.cs` 226-452: forwarded open, layout and decode box, change fan-out, closing, closed, `Dispose` |
//! | `image_area` | Rust-only: the image area of the workspace layout (window adapter, offset drawing) |
//! | `frame` | `ShellMainWindow.Frame.cs`: `Present`, `RenderNow`, first-present events |
//! | `scrollbars` | `ShellMainWindow.ScrollBars.cs`: registration and drawing of the scroll bars |
//! | `viewing` | `ShellMainWindow.Viewing.cs`: composer, prefetcher, image changes, GPU cache retain and clear |
//! | `windowing` | `Windowing/*`: `ShellFullscreen`, `TitleBar`, the real `WindowOps`, `Win32MonitorLayout`, display change |
//!
//! The other `ShellMainWindow.*` files (Input, Menus, Overlay, KeepWarm) plug in through [`core::MainWindowFeature`] and the `pub(crate)` accessors of `core`.
//!
//! Thread affinity: UI thread only, `!Send`. Never call a method of this module that can render, close or re-enter (`apply_changes`, `render_now`, `apply_fullscreen`,
//! `close`) while a `RefCell` borrow of the view model or the viewer is held.

pub mod core;
pub mod frame;
pub mod image_area;
pub mod lifecycle;
pub mod lookup_pool;
pub(crate) mod modal_intents;
pub mod scrollbars;
pub mod viewing;
pub mod windowing;

// `self::` because a module named `core` would make a bare `core::` path ambiguous with the `core` crate (E0659).
pub use self::core::{MainWindow, MainWindowDeps, MainWindowOptions};
