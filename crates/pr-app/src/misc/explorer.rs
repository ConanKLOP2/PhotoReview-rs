//! How `explorer.exe` is started, shared by C# `SettingsPresenter.TryStartExplorer` and `RecoveryDialog.StartExplorer`
//! (baseline `5e5a9ce5`). Rust-side hardening (SECURITY-REVIEW-2026-12-03, files-3): the program is named by its full path
//! under the Windows directory, because `std::process::Command` searches the application folder before the system folders
//! for a bare name. The argument string is the C# one, passed RAW (Explorer parses its own quotes).

use std::ffi::OsString;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;

/// Used only when neither environment variable names an absolute folder.
const DEFAULT_WINDOWS_DIRECTORY: &str = r"C:\Windows";

/// `<Windows directory>\explorer.exe`: the first ABSOLUTE value of `system_root` (`%SystemRoot%`) and `windir`, else
/// `C:\Windows`. An empty or relative value is never used (it would resolve against the working directory).
pub fn explorer_path(system_root: Option<OsString>, windir: Option<OsString>) -> PathBuf {
    [system_root, windir]
        .into_iter()
        .flatten()
        .map(PathBuf::from)
        .find(|folder| folder.is_absolute())
        .unwrap_or_else(|| PathBuf::from(DEFAULT_WINDOWS_DIRECTORY))
        .join("explorer.exe")
}

/// The command that starts the real Explorer with `arguments` verbatim; the caller spawns it.
pub fn explorer_command(arguments: &str) -> Command {
    let mut command = Command::new(explorer_path(
        std::env::var_os("SystemRoot"),
        std::env::var_os("windir"),
    ));
    command.raw_arg(arguments);
    command
}
