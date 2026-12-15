//! `pr_platform_win::shell_overlay`: the Win32 parts of the overlay HUD of `PhotoReview.Shell.Win32/Overlay` (the pure element tree is `pr_app::overlay`).
//! UI-thread code, `!Send`. `ShellOverlay` and its collaborators contain no `unsafe` (the OS is behind the `OverlayOs`, `OverlayTooltips` and `OverlayMenuHost` seams);
//! `native`, `tooltips` and `main_window` do, each with a `// SAFETY:` comment. ShellOverlayServices.cs (one DI registration) is retired: no DI container.

pub mod host;
pub mod main_window;
pub mod messages;
pub mod native;
pub mod overlay;
pub mod tooltips;
