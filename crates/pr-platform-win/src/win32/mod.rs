//! `pr_platform_win::win32`: the Win32 foundation that replaces `PhotoReview.Shell.Interop` (`Win32/*.cs`, `Shell/*.cs`; baseline `d92d6aae`).
//! The `windows` crate generates the declarations, so these modules hold only custom constants, layout aliases and thin wrappers.
//! Handles cross this module as `isize` (`structs::Hwnd` and friends), never as `windows::Win32::Foundation::HWND`.

pub mod activation_context;
pub mod api;
pub mod comctl;
pub mod control_constants;
pub mod dialog_chrome;
pub mod dialog_native;
pub mod high_contrast;
pub mod key_capture;
pub mod messages;
pub mod settings_native;
pub mod shell_native;
pub mod startup;
pub mod structs;
