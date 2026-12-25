//! Rust-only JPEG export (docs/LIGHTROOM-PLAN.md, E6): encode to memory, then publish without ever overwriting.
//!
//! Publishing writes a temp file in the destination folder, reads it back, and renames it to the first free name. The
//! source photo is never opened, written or moved: its bytes come from the caller, and an export's destination is
//! always in the `Export` sub-folder beside it. Any failure or cancel removes the temp file and a folder this call
//! created.
//! [`publish_new_file`] is that routine for any folder and naming, so merged pictures are published the same way.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use pr_core::abstractions::{AppendStream, FileSystem};
use pr_core::edit::export_name::{MAX_EXPORT_ATTEMPTS, export_file_name, export_folder, export_version_file_name};
use pr_core::file_actions::errors::is_destination_exists;
use pr_core::sync::{CancelToken, Canceled};
use pr_imaging::pixels::PixelBuffer;

use crate::wic::cache_image::{self, EncodeError};
use crate::wic::export_exif::{ExportExif, insert_exif};

/// The temp file is written in blocks of this size, checking for a cancel before each.
const WRITE_BLOCK: usize = 64 * 1024;

/// Why an export produced no file.
#[derive(Debug)]
pub enum ExportError {
    Canceled,
    Encode(EncodeError),
    /// The encoder output is not a complete JPEG, or the EXIF block could not be put into it.
    BadJpeg,
    /// The source path names no file in a folder, or its name is not valid Unicode.
    SourcePath,
    /// Every candidate name is taken.
    NoFreeName,
    /// The temp file does not hold the bytes that were written.
    Verify,
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("The export was cancelled."),
            Self::Encode(error) => write!(f, "{error}"),
            Self::BadJpeg => f.write_str("The encoded image is not a complete JPEG."),
            Self::SourcePath => f.write_str("No export name can be made from the photo's path."),
            Self::NoFreeName => f.write_str("No free file name is left in the Export folder."),
            Self::Verify => f.write_str("The written file differs from the encoded image."),
            Self::Io(error) => write!(f, "Writing the export failed: {error}"),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<EncodeError> for ExportError {
    fn from(error: EncodeError) -> Self {
        Self::Encode(error)
    }
}

impl From<Canceled> for ExportError {
    fn from(_: Canceled) -> Self {
        Self::Canceled
    }
}

fn is_complete_jpeg(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xD8]) && bytes.ends_with(&[0xFF, 0xD9])
}

/// Encodes upright sRGB `pixels` as a JPEG in memory and adds the capture date and camera EXIF of `exif` (read from the
/// original file), with orientation 1 and no GPS. Encoding to memory matters: [`cache_image::encode_jpeg`]
/// hides the failures of its output stream, and a `Vec` cannot fail.
pub fn encode_export_jpeg(pixels: &PixelBuffer, quality: i32, exif: &ExportExif) -> Result<Vec<u8>, ExportError> {
    let mut encoded = Vec::new();
    cache_image::encode_jpeg(pixels, &mut encoded, quality)?;
    if !is_complete_jpeg(&encoded) {
        return Err(ExportError::BadJpeg);
    }
    // A successful encode means both dimensions are positive.
    let width = u32::try_from(pixels.width()).map_err(|_| ExportError::BadJpeg)?;
    let height = u32::try_from(pixels.height()).map_err(|_| ExportError::BadJpeg)?;
    insert_exif(&encoded, &exif.block(width, height)).ok_or(ExportError::BadJpeg)
}

/// Publishes `jpeg` as a new file in the `Export` folder beside `source` and returns its path. An existing file or
/// folder is never replaced: the next name (` (2)`, ` (3)`, ...) is tried instead. The folder of `source` must still
/// exist: it is never created again.
pub fn publish_export(
    file_system: &dyn FileSystem,
    source: &Path,
    jpeg: &[u8],
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let folder = export_folder(source).ok_or(ExportError::SourcePath)?;
    publish_new_file(
        file_system,
        &folder,
        &|attempt| export_file_name(source, attempt),
        jpeg,
        cancel,
    )
}

/// [`publish_export`] for the stored version `version` of the edits: the names are `<stem> v2.jpg`, `<stem> v2 (2).jpg`.
pub fn publish_version_export(
    file_system: &dyn FileSystem,
    source: &Path,
    version: u64,
    jpeg: &[u8],
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let folder = export_folder(source).ok_or(ExportError::SourcePath)?;
    publish_new_file(
        file_system,
        &folder,
        &|attempt| export_version_file_name(source, version, attempt),
        jpeg,
        cancel,
    )
}

/// Publishes `jpeg` as a new file in `folder` and returns its path. `names` gives the file name of each attempt, from
/// 1; the first free one is used, and an existing file or folder is never replaced. `folder` is created when missing,
/// but never its parent. Any failure or cancel removes the temp file and a folder this call created.
///
/// [`ExportError::SourcePath`] when `names` has no name to give.
pub fn publish_new_file(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    jpeg: &[u8],
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    if !is_complete_jpeg(jpeg) {
        return Err(ExportError::BadJpeg);
    }
    if names(1).is_none() {
        return Err(ExportError::SourcePath);
    }
    cancel.check()?;
    let mut created = !file_system.directory_exists(folder);
    create_output_folder(file_system, folder)?;
    let result = publish_in(file_system, folder, names, jpeg, cancel, &mut created);
    if result.is_err() && created {
        // Only removes an empty folder; best effort.
        file_system.try_delete_empty_directory(folder);
    }
    result
}

/// Creates the destination folder but never its parent: when the photo's folder is gone (renamed or deleted), fail
/// instead of rebuilding it.
fn create_output_folder(file_system: &dyn FileSystem, folder: &Path) -> io::Result<()> {
    if !folder
        .parent()
        .is_some_and(|parent| file_system.directory_exists(parent))
    {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The folder of the photo no longer exists.",
        ));
    }
    file_system.create_directory(folder)
}

fn temp_name() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".export-{}-{nanos}-{next}.tmp", std::process::id())
}

fn publish_in(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    jpeg: &[u8],
    cancel: &CancelToken,
    created: &mut bool,
) -> Result<PathBuf, ExportError> {
    let temp = folder.join(temp_name());
    // Not ours if it is already there: fail without touching it.
    if file_system.file_exists(&temp) {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    let result = open_temp(file_system, folder, &temp, created)
        .map_err(ExportError::from)
        .and_then(|stream| write_temp(file_system, stream, &temp, jpeg, cancel))
        .and_then(|()| rename_to_free_name(file_system, folder, names, &temp, cancel));
    if result.is_err() {
        // Best effort: the original error is the one to report.
        let _ = file_system.delete(&temp);
    }
    result
}

/// Opens the temp file. Another export or merge that created the folder and then failed removes it while it is still
/// empty, possibly right before this open: make it again, once. `created` then records that this call owns it.
fn open_temp(
    file_system: &dyn FileSystem,
    folder: &Path,
    temp: &Path,
    created: &mut bool,
) -> io::Result<Box<dyn AppendStream>> {
    match file_system.open_append(temp, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            create_output_folder(file_system, folder)?;
            *created = true;
            file_system.open_append(temp, true)
        }
        opened => opened,
    }
}

/// Writes, flushes to disk and reads back the temp file.
fn write_temp(
    file_system: &dyn FileSystem,
    mut stream: Box<dyn AppendStream>,
    temp: &Path,
    jpeg: &[u8],
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    for block in jpeg.chunks(WRITE_BLOCK) {
        cancel.check()?;
        io::Write::write_all(&mut stream, block)?;
    }
    io::Write::flush(&mut stream)?;
    if let Some(file) = stream.as_file_mut() {
        file.sync_all()?;
    }
    drop(stream);

    let mut written = Vec::with_capacity(jpeg.len());
    let mut reader = file_system.open_read_shared(temp, WRITE_BLOCK)?;
    io::Read::read_to_end(&mut reader, &mut written)?;
    if written != jpeg {
        return Err(ExportError::Verify);
    }
    Ok(())
}

/// Renames the temp file to the first free name. [`FileSystem::move_file`] never overwrites, so a name taken
/// between the check and the rename moves on to the next one.
fn rename_to_free_name(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    temp: &Path,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    for attempt in 1..=MAX_EXPORT_ATTEMPTS {
        cancel.check()?;
        let name = names(attempt).ok_or(ExportError::SourcePath)?;
        let target = folder.join(name);
        if file_system.file_exists(&target) || file_system.directory_exists(&target) {
            continue;
        }
        match file_system.move_file(temp, &target) {
            Ok(()) => return Ok(target),
            Err(error) if is_destination_exists(&error) || file_system.file_exists(&target) => {}
            Err(error) => return Err(error.into()),
        }
    }
    Err(ExportError::NoFreeName)
}
