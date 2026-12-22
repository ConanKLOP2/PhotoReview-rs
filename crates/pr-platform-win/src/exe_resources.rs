//! Test helper (feature `test-support`): reads the Win32 resources of a built exe WITHOUT running it, the Rust twin of the `ReadEmbeddedManifest` helper of the C# `ShellAssemblyTests`
//! (`LoadLibraryEx(.., LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE)`, `FindResource`, `LoadResource`, `SizeofResource`).
//!
//! Not part of the production exe; `pr-shell`'s `tests/exe_resources.rs` uses it on `env!("CARGO_BIN_EXE_PhotoReviewRs")`. All `unsafe` of the exe checks is here (AGENTS.md).
use std::os::windows::ffi::OsStrExt;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::*;
use windows::core::PCWSTR;

use std::io;
use std::path::Path;
/// `RT_MANIFEST` resource type id.
pub const RT_MANIFEST: u16 = 24;
/// `CREATEPROCESS_MANIFEST_RESOURCE_ID`: the id of the process manifest.
pub const CREATEPROCESS_MANIFEST_RESOURCE_ID: u16 = 1;

/// A module loaded as a data file (never executed). `Drop` is `FreeLibrary`.
#[derive(Debug)]
pub struct ExeResources {
    module: isize,
}

impl ExeResources {
    /// `LoadLibraryExW(path, 0, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE)`; `Err(io::Error::last_os_error())` when it fails (message names the path).
    pub fn open(path: &Path) -> io::Result<ExeResources> {
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        if wide[..wide.len() - 1].contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in exe path"));
        }
        // SAFETY: The path is NUL-terminated; data-file flags prevent executing the module.
        let module = unsafe {
            LoadLibraryExW(
                PCWSTR(wide.as_ptr()),
                None,
                LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE,
            )
        }
        .map_err(|error| io::Error::other(format!("{}: {error}", path.display())))?;
        Ok(Self {
            module: module.0 as isize,
        })
    }

    /// The `RT_MANIFEST` resource 1 as UTF-8 text (a UTF-8 BOM is stripped); `None` when the exe has no manifest resource.
    pub fn manifest_xml(&self) -> Option<String> {
        let bytes = self.resource(RT_MANIFEST, CREATEPROCESS_MANIFEST_RESOURCE_ID)?;
        String::from_utf8(bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes).to_vec()).ok()
    }
}

impl Drop for ExeResources {
    /// `FreeLibrary(module)`.
    fn drop(&mut self) {
        // SAFETY: This module was loaded by open and is released exactly once.
        let _ = unsafe { FreeLibrary(HMODULE(self.module as *mut _)) };
    }
}

impl ExeResources {
    fn resource(&self, kind: u16, id: u16) -> Option<Vec<u8>> {
        let module = HMODULE(self.module as *mut _);
        // SAFETY: Numeric resource identifiers use MAKEINTRESOURCE encoding. The module remains loaded throughout the copy.
        unsafe {
            let resource = FindResourceW(
                Some(module),
                PCWSTR(id as usize as *const u16),
                PCWSTR(kind as usize as *const u16),
            );
            if resource.0.is_null() {
                return None;
            }
            let size = SizeofResource(Some(module), resource) as usize;
            if size == 0 {
                return None;
            }
            let loaded = LoadResource(Some(module), resource).ok()?;
            let data = LockResource(loaded);
            if data.is_null() {
                return None;
            }
            Some(std::slice::from_raw_parts(data as *const u8, size).to_vec())
        }
    }
}
