//! Rust-only (`docs/LIGHTROOM-PLAN.md`, R2): [`FileReplacer`] over `ReplaceFileW`, which keeps the replaced file's
//! ACL, creation time, attributes and alternate data streams.

use std::io;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use pr_core::abstractions::FileReplacer;
use windows::Win32::Storage::FileSystem::{REPLACE_FILE_FLAGS, ReplaceFileW};
use windows_core::PCWSTR;

#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsFileReplacer;

/// NUL-terminated absolute path, in the `\\?\` form when it is too long for the classic one.
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let full = std::path::absolute(path)?;
    let mut units: Vec<u16> = full.as_os_str().encode_wide().collect();
    if units.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path holds a NUL"));
    }
    let starts = |prefix: &str| units.starts_with(&prefix.encode_utf16().collect::<Vec<_>>());
    if units.len() >= 248 && !starts(r"\\?\") && !starts(r"\\.\") {
        let (prefix, skip) = if starts(r"\\") { (r"\\?\UNC\", 2) } else { (r"\\?\", 0) };
        units = prefix.encode_utf16().chain(units.into_iter().skip(skip)).collect();
    }
    units.push(0);
    Ok(units)
}

/// The Win32 code of an `HRESULT_FROM_WIN32` failure, so callers see the usual `raw_os_error`.
pub(crate) fn io_error(error: &windows_core::Error) -> io::Error {
    let code = error.code().0 as u32;
    if code >> 16 == 0x8007 {
        io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        io::Error::other(error.to_string())
    }
}

impl FileReplacer for WindowsFileReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        let target = wide(target)?;
        let replacement = wide(replacement)?;
        let displaced = wide(displaced)?;
        // SAFETY: the three buffers are NUL-terminated UTF-16 that outlive the call; the two reserved pointers are null.
        // No flag ignores a merge or ACL error: metadata that cannot be kept fails the call.
        unsafe {
            ReplaceFileW(
                PCWSTR(target.as_ptr()),
                PCWSTR(replacement.as_ptr()),
                PCWSTR(displaced.as_ptr()),
                REPLACE_FILE_FLAGS(0),
                None,
                None,
            )
        }
        .map_err(|error| io_error(&error))
    }
}
