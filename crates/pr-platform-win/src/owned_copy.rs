//! Rust-only (P-473): the copy and the removal behind the rollback of a copy, for
//! [`pr_core::io::physical::PhysicalFileSystem`]. `CopyFileExW` hands its progress routine the handle of the file it
//! created, so the identity comes from our own copy, and a copy is removed through the handle it was checked on.
//!
//! FAT and exFAT derive the index from the directory entry: a file that takes the same entry can get the same
//! identity there, which leaves size and write time to tell it apart.

use std::ffi::c_void;
use std::fs::{Metadata, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;

use pr_core::abstractions::FileIdentity;
use pr_core::io::physical::{OwnedCopy, install_owned_copy};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, COPYPROGRESSROUTINE_PROGRESS, CopyFileExW, DELETE,
    FILE_DISPOSITION_INFO, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FileDispositionInfo, GetFileInformationByHandle, LPPROGRESS_ROUTINE_CALLBACK_REASON, PROGRESS_QUIET,
    SetFileInformationByHandle,
};
use windows::core::PCWSTR;

use crate::file_replacer::io_error;

/// Gives `PhysicalFileSystem` the two operations. Process-wide; the first call wins.
pub fn install() {
    install_owned_copy(OwnedCopy {
        copy: copy_no_overwrite,
        remove: remove_if_ours,
    });
}

/// `CopyFileExW(.., COPY_FILE_FAIL_IF_EXISTS)` of two NUL-terminated paths, with the identity of the created file.
fn copy_no_overwrite(source: &[u16], destination: &[u16]) -> (io::Result<()>, Option<FileIdentity>) {
    if source.last() != Some(&0) || destination.last() != Some(&0) {
        return (Err(io::ErrorKind::InvalidInput.into()), None);
    }
    let mut identity: Option<FileIdentity> = None;
    // SAFETY: both buffers end with a NUL (checked above) and outlive the synchronous call; the data pointer is
    // `identity`, which lives for the whole call and is only touched by `on_progress` during it; no cancel flag.
    let copied = unsafe {
        CopyFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            Some(on_progress),
            Some((&raw mut identity).cast::<c_void>().cast_const()),
            None,
            COPY_FILE_FAIL_IF_EXISTS,
        )
    };
    (copied.map_err(|error| io_error(&error)), identity)
}

/// The progress routine of [`copy_no_overwrite`]: its first call names the destination handle, no other is needed.
#[allow(clippy::too_many_arguments)] // the signature is Win32's
// SAFETY: only `CopyFileExW` calls it, with the handles of its copy and the data pointer of `copy_no_overwrite`.
unsafe extern "system" fn on_progress(
    _total_size: i64,
    _total_copied: i64,
    _stream_size: i64,
    _stream_copied: i64,
    _stream: u32,
    _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
    _source: HANDLE,
    destination: HANDLE,
    data: *const c_void,
) -> COPYPROGRESSROUTINE_PROGRESS {
    let identity = identity_of(destination);
    // SAFETY: `data` is the `Option<FileIdentity>` that `copy_no_overwrite` passed, alive and not otherwise accessed
    // while `CopyFileExW` runs.
    unsafe { data.cast_mut().cast::<Option<FileIdentity>>().write(identity) };
    PROGRESS_QUIET
}

/// `None` when the file system gives no usable index.
fn identity_of(handle: HANDLE) -> Option<FileIdentity> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the callers pass a handle that is open for the whole call; `info` is a writable struct of this query.
    unsafe { GetFileInformationByHandle(handle, &mut info) }.ok()?;
    let index = (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow);
    (index != 0 && index != u64::MAX).then_some(FileIdentity {
        volume: u64::from(info.dwVolumeSerialNumber),
        index,
    })
}

/// See [`pr_core::io::physical::VerifiedRemoval`]. Writers are not admitted while the handle is open, so what was
/// checked is what goes. A link is opened itself, so it is never taken for the copy. A read-only file is not deleted,
/// as with `DeleteFileW`.
fn remove_if_ours(path: &Path, identity: FileIdentity, unchanged: &dyn Fn(&Metadata) -> bool) -> io::Result<bool> {
    let opened = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(true),
        Err(error) => return Err(error),
    };
    let handle = HANDLE(file.as_raw_handle());
    if identity_of(handle) != Some(identity) || !unchanged(&file.metadata()?) {
        return Ok(false);
    }
    let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: `file` owns a live handle with DELETE access; `disposition` is the struct of this information class,
    // passed with its size.
    unsafe {
        SetFileInformationByHandle(
            handle,
            FileDispositionInfo,
            (&raw const disposition).cast::<c_void>(),
            size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    }
    .map_err(|error| io_error(&error))?;
    Ok(true)
}
