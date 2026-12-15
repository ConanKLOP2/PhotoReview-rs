//! Entry point of `PhotoReviewRs.exe`: the Rust `Program.cs` (`PhotoReview.Shell.Win32/Program.cs`, 16 lines, baseline `d92d6aae`).
//!
//! The whole start-up sequence is `pr_shell::startup::run::ShellStartup::run`; this file only picks the Windows GUI subsystem (C# `OutputType` `WinExe`: no console window, `--smoke`
//! prints nothing) and calls `pr_shell::entry::main_entry`, which never returns (it ends with `std::process::exit(code)`).
//!
//! The binary lives in `pr-shell`, not in `pr-app`: `pr-app` cannot depend on `pr-platform-win` or `pr-shell` (layering).
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(windows)]
fn main() {
    pr_shell::entry::main_entry()
}

/// PhotoReviewRs is a Windows application (Win32 + Direct2D); on another OS the binary only says so, so `cargo check` of the workspace still builds there.
#[cfg(not(windows))]
fn main() {
    eprintln!("PhotoReviewRs runs on Windows only.");
    std::process::exit(2);
}
