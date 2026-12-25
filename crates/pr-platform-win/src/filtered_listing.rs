//! Rust-only: a listing in which the file system matches the pattern, for the `<name>.*` sidecar lookups of
//! [`pr_core::io::physical`]. On NTFS this seeks to the names instead of reading the whole folder. Nothing is cached.
//!
//! A missed name would leave a sidecar behind, so [`list_filtered`] answers `None` (read the whole folder) unless the
//! folder is on a fixed or removable drive, on a file system whose matching is known, and not case-sensitive.

use std::ffi::{OsString, c_void};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;

use pr_core::io::physical::FilteredEntries;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Storage::FileSystem::{
    FILE_CASE_SENSITIVE_INFO, FIND_FIRST_EX_LARGE_FETCH, FileCaseSensitiveInfo, FindClose, FindExInfoBasic,
    FindExSearchNameMatch, FindFirstFileExW, FindNextFileW, GetFileInformationByHandleEx, GetFinalPathNameByHandleW,
    GetVolumeInformationByHandleW, VOLUME_NAME_DOS, WIN32_FIND_DATAW,
};
use windows::core::PCWSTR;

use crate::recycle_bin_settings::{DriveType, query_drive_type};

const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_SHARE_ALL: u32 = 0x1 | 0x2 | 0x4;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 0x1;

/// The entries of `root` (a full drive-letter folder path) that the OS matches against `pattern`, 8.3 aliases included.
/// `None`: not handled, read the whole folder. An error after the first entry is returned, never a partial list.
pub fn list_filtered(root: &str, pattern: &str) -> Option<FilteredEntries> {
    // The extended form, so that neither a long path nor a trailing dot or space is rewritten on the way: the folder
    // that is checked is the folder that is searched.
    let folder = format!(r"\\?\{}\", root.trim_end_matches('\\'));
    if !is_local_drive(root) || !os_matching_is_trusted(&folder) {
        return None;
    }
    let search = format!("{folder}{pattern}");
    let search: Vec<u16> = search.encode_utf16().chain(std::iter::once(0)).collect();
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: `search` is a NUL-terminated UTF-16 string that outlives the call; `data` is a writable WIN32_FIND_DATAW,
    // the output type of FindExInfoBasic; no search filter is passed.
    let first = unsafe {
        FindFirstFileExW(
            PCWSTR(search.as_ptr()),
            FindExInfoBasic,
            (&raw mut data).cast::<c_void>(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        )
    };
    let find = match first {
        Ok(handle) => FindHandle(handle),
        Err(error) if error.code() == ERROR_FILE_NOT_FOUND.to_hresult() => return Some(Ok(Vec::new())),
        // Nothing was read: the full listing works or reports its own error.
        Err(_) => return None,
    };
    Some(read_matches(&find, data))
}

fn read_matches(find: &FindHandle, mut data: WIN32_FIND_DATAW) -> FilteredEntries {
    let mut found = Vec::new();
    loop {
        let length = data
            .cFileName
            .iter()
            .position(|&unit| unit == 0)
            .unwrap_or(data.cFileName.len());
        found.push((OsString::from_wide(&data.cFileName[..length]), data.dwFileAttributes));
        // SAFETY: `find` holds an open search handle and `data` is a writable WIN32_FIND_DATAW.
        match unsafe { FindNextFileW(find.0, &mut data) } {
            Ok(()) => {}
            Err(error) if error.code() == ERROR_NO_MORE_FILES.to_hresult() => return Ok(found),
            // The low word of an HRESULT made from a Win32 error is that error.
            Err(error) => return Err(io::Error::from_raw_os_error(error.code().0 & 0xFFFF)),
        }
    }
}

/// Closes a search handle of `FindFirstFileExW`.
struct FindHandle(HANDLE);

impl Drop for FindHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from FindFirstFileExW and is closed only here.
        let _ = unsafe { FindClose(self.0) };
    }
}

fn is_local_drive(drive_path: &str) -> bool {
    drive_path
        .get(..3)
        .and_then(query_drive_type)
        .is_some_and(|kind| matches!(kind, DriveType::Fixed | DriveType::Removable))
}

/// Whether the OS pattern matching of `folder` (extended form) finds everything the case-insensitive matcher would: a local
/// drive (also behind a link or junction, another server's matching is not trusted) and no case-sensitive folder.
fn os_matching_is_trusted(folder: &str) -> bool {
    let opened = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_ALL)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(folder);
    let Ok(folder) = opened else {
        return false;
    };
    final_drive_is_local(&folder) && matches_ignoring_case(&folder)
}

fn final_drive_is_local(folder: &File) -> bool {
    // Only the `\\?\X:\` start is needed, but a short buffer gets no text at all.
    let mut path = vec![0u16; 32_768];
    // SAFETY: `folder` owns a live handle for the call; the buffer is passed with its length.
    let length = unsafe { GetFinalPathNameByHandleW(HANDLE(folder.as_raw_handle()), &mut path, VOLUME_NAME_DOS) };
    let length = usize::try_from(length).unwrap_or(0);
    let Some(path) = path.get(..length) else {
        return false;
    };
    // A network target reads `\\?\UNC\...` and has no drive letter.
    let path = String::from_utf16_lossy(path);
    path.strip_prefix(r"\\?\")
        .is_some_and(|drive| drive.get(1..3) == Some(r":\") && is_local_drive(drive))
}

/// Whether the folder is on a file system whose matching is known and ignores case there.
fn matches_ignoring_case(folder: &File) -> bool {
    let handle = HANDLE(folder.as_raw_handle());
    let mut name = [0u16; 16];
    // SAFETY: `folder` owns a live handle for the call; the only output is the name buffer, passed as a slice.
    if unsafe { GetVolumeInformationByHandleW(handle, None, None, None, None, Some(&mut name)) }.is_err() {
        return false;
    }
    let length = name.iter().position(|&unit| unit == 0).unwrap_or(name.len());
    match String::from_utf16_lossy(&name[..length]).as_str() {
        // These have no case-sensitive folders.
        "FAT" | "FAT32" | "exFAT" => return true,
        "NTFS" | "ReFS" => {}
        _ => return false,
    }
    let mut info = FILE_CASE_SENSITIVE_INFO::default();
    // SAFETY: `folder` owns a live handle for the call; `info` is a writable FILE_CASE_SENSITIVE_INFO, the struct of
    // this information class, passed with its size.
    let queried = unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileCaseSensitiveInfo,
            (&raw mut info).cast::<c_void>(),
            size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
        )
    };
    queried.is_ok() && info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR == 0
}
