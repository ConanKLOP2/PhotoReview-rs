//! Rust-only process-wide DLL search hardening (SECURITY-REVIEW-2026-12-03, unsafe-supply-2). The C# app has no such call.
//!
//! Only the safe subset: `SetDllDirectoryW("")` takes the CURRENT DIRECTORY (with a double click or "Open with" usually the
//! photo folder) out of the DLL search order of this process, for our own loads and for the loads of in-process codecs and
//! shell extensions. `SetDefaultDllDirectories` is deliberately not used: it would also drop `PATH`, which third-party WIC
//! codecs and shell extensions of the file dialogs may rely on for their dependencies.
//!
//! Not covered: the application folder is still searched first. The vendored `libraw.dll` / `turbojpeg.dll` are loaded by
//! absolute path with explicit search flags and are not affected.

use std::io;

use windows::Win32::System::LibraryLoader::SetDllDirectoryW;
use windows::core::w;

/// Removes the current directory from the DLL search order of the process. Call it first thing at start-up. Idempotent.
pub fn remove_current_directory_from_dll_search() -> io::Result<()> {
    // SAFETY: the argument is a static NUL-terminated (empty) UTF-16 string; the call only changes loader settings.
    unsafe { SetDllDirectoryW(w!("")) }.map_err(io::Error::other)
}
