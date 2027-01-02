//! Rust-only export (docs/LIGHTROOM-PLAN.md, E6): encode, then publish without ever overwriting.
//!
//! Publishing lets an [`ExportContent`] write itself into a temp file in the destination folder, checks the file
//! against a second writing, block by block, and renames it to the first free name. The source photo is never opened,
//! written or moved: its bytes come from the caller, and an export's destination is the `Export` sub-folder beside it or
//! a chosen folder that exists, always under a free name. Any failure or cancel removes the temp file and a folder this call created.
//! [`publish_new_file`] is that routine for any folder and naming, so merged pictures are published the same way.

use std::fmt;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use pr_core::abstractions::{AppendStream, FileSystem, ReadSeek};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::{
    MAX_EXPORT_ATTEMPTS, export_file_name, export_folder, export_stem_file_name, export_version_file_name, pattern_stem,
};
use pr_core::file_actions::companions::{jpeg_claims_stem, stem_is_claimed};
use pr_core::file_actions::errors::is_destination_exists;
use pr_core::sync::{CancelToken, Canceled};
use pr_core::time::DateTimeUtc;
use pr_imaging::pixels::PixelBuffer;

use crate::wic::cache_image::{self, EncodeError};
use crate::wic::export_exif::ExportExif;

/// The temp file is written and read back in blocks of at most this size, checking for a cancel before each.
const WRITE_BLOCK: usize = 64 * 1024;

/// Why an export produced no file.
#[derive(Debug)]
pub enum ExportError {
    Canceled,
    Encode(EncodeError),
    /// The content to publish is not a complete file: the encoder output is not a complete picture file, or the EXIF
    /// block could not be put into it.
    BadContent,
    /// The source path names no file in a folder, or its name is not valid Unicode.
    SourcePath,
    /// Every candidate name is taken.
    NoFreeName,
    /// The chosen folder is not there, is not a folder or is not a full path. Nothing was written anywhere else.
    FolderUnavailable(PathBuf),
    /// The file name pattern gives no file name.
    NamePattern,
    /// The temp file does not hold the bytes that were written.
    Verify,
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("The export was cancelled."),
            Self::Encode(error) => write!(f, "{error}"),
            Self::BadContent => f.write_str("The encoded image is not a complete picture file."),
            Self::SourcePath => f.write_str("No export name can be made from the photo's path."),
            Self::NoFreeName => f.write_str("No free file name is left in the Export folder."),
            Self::FolderUnavailable(folder) => write!(f, "The target folder is not available: {}", folder.display()),
            Self::NamePattern => f.write_str("The file name pattern gives no file name."),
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

/// A file to publish. It writes itself, so that a large one need not be built in memory.
pub trait ExportContent {
    /// The length of the file.
    fn byte_len(&self) -> u64;
    /// Writes the whole file. Every call gives the same bytes: a second one checks what the first wrote.
    fn write_to(&self, out: &mut dyn Write) -> io::Result<()>;
    /// Whether this is a whole file. One that is not is refused before anything is written.
    fn is_complete(&self) -> bool;
    /// The extension of the file's name, without the dot.
    fn extension(&self) -> &'static str;
}

/// A JPEG held in memory.
impl ExportContent for Vec<u8> {
    fn byte_len(&self) -> u64 {
        u64::try_from(self.len()).unwrap_or(u64::MAX)
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(self)
    }

    fn is_complete(&self) -> bool {
        is_complete_jpeg(self)
    }

    fn extension(&self) -> &'static str {
        ExportFormat::Jpeg.extension()
    }
}

/// Encodes upright sRGB `pixels` as a JPEG in memory and adds the capture date and camera EXIF of `exif` (read from the
/// original file), with orientation 1 and no GPS, and the XMP of its texts. Encoding to memory matters: [`cache_image::encode_jpeg`]
/// hides the failures of its output stream, and a `Vec` cannot fail.
pub fn encode_export_jpeg(pixels: &PixelBuffer, quality: i32, exif: &ExportExif) -> Result<Vec<u8>, ExportError> {
    let mut encoded = Vec::new();
    cache_image::encode_jpeg(pixels, &mut encoded, quality)?;
    if !is_complete_jpeg(&encoded) {
        return Err(ExportError::BadContent);
    }
    // A successful encode means both dimensions are positive.
    let width = u32::try_from(pixels.width()).map_err(|_| ExportError::BadContent)?;
    let height = u32::try_from(pixels.height()).map_err(|_| ExportError::BadContent)?;
    exif.insert_into(&encoded, width, height).ok_or(ExportError::BadContent)
}

/// Publishes `content` as a new file in the `Export` folder beside `source` and returns its path. An existing file or
/// folder is never replaced: the next name (` (2)`, ` (3)`, ...) is tried instead. The folder of `source` must still
/// exist: it is never created again.
pub fn publish_export(
    file_system: &dyn FileSystem,
    source: &Path,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let folder = export_folder(source).ok_or(ExportError::SourcePath)?;
    let extension = content.extension();
    publish_new_file(
        file_system,
        &folder,
        &|attempt| export_file_name(source, extension, attempt),
        content,
        cancel,
    )
}

/// [`publish_export`] for the stored version `version` of the edits: the names are `<stem> v2.jpg`, `<stem> v2 (2).jpg`.
pub fn publish_version_export(
    file_system: &dyn FileSystem,
    source: &Path,
    version: u64,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let folder = export_folder(source).ok_or(ExportError::SourcePath)?;
    let extension = content.extension();
    publish_new_file(
        file_system,
        &folder,
        &|attempt| export_version_file_name(source, version, extension, attempt),
        content,
        cancel,
    )
}

/// Where an export goes when it is not `Export` beside the photo under the photo's name.
#[derive(Debug, Clone, Copy, Default)]
pub struct PublishTarget<'a> {
    /// A folder that exists, as a full path; it is never created.
    pub folder: Option<&'a Path>,
    /// A file name pattern ([`pr_core::edit::export_name::pattern_stem`]).
    pub name_pattern: Option<&'a str>,
    /// What `{date}` of the pattern stands for.
    pub date: Option<&'a str>,
    /// What `{n}` of the pattern stands for; `None`: 1.
    pub number: Option<usize>,
}

/// [`publish_export`], or [`publish_version_export`] with `version`, into `target`. Nothing is ever replaced, also when
/// the folder is that of the photo.
pub fn publish_export_to(
    file_system: &dyn FileSystem,
    source: &Path,
    target: PublishTarget<'_>,
    version: Option<u64>,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let stem = match target.name_pattern {
        Some(pattern) => Some(
            pattern_stem(source, pattern, target.number.unwrap_or(1), target.date).ok_or(ExportError::NamePattern)?,
        ),
        None => None,
    };
    let extension = content.extension();
    let names = |attempt| match (&stem, version) {
        (Some(stem), _) => export_stem_file_name(stem, version, extension, attempt),
        (None, Some(version)) => export_version_file_name(source, version, extension, attempt),
        (None, None) => export_file_name(source, extension, attempt),
    };
    match target.folder {
        None => {
            let folder = export_folder(source).ok_or(ExportError::SourcePath)?;
            publish_new_file(file_system, &folder, &names, content, cancel)
        }
        Some(folder) => publish_in_existing(file_system, folder, &names, content, cancel),
    }
}

/// Whether `folder` can take an export that chose it.
#[must_use]
pub fn is_available_folder(file_system: &dyn FileSystem, folder: &Path) -> bool {
    folder.is_absolute() && file_system.directory_exists(folder)
}

/// [`publish_new_file`] into a folder that must be there already.
fn publish_in_existing(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    let unavailable = || ExportError::FolderUnavailable(folder.to_path_buf());
    if !content.is_complete() {
        return Err(ExportError::BadContent);
    }
    if names(1).is_none() {
        return Err(ExportError::SourcePath);
    }
    cancel.check()?;
    if !is_available_folder(file_system, folder) {
        return Err(unavailable());
    }
    publish_in(file_system, folder, names, content, cancel, None).map_err(|error| match error {
        // The folder went away while the file was written.
        ExportError::Io(_) if !file_system.directory_exists(folder) => unavailable(),
        other => other,
    })
}

/// Publishes `content` as a new file in `folder` and returns its path. Temp files a crash left there long ago are
/// removed on the way. `names` gives the file name of each attempt, from
/// 1; the first free one is used, and an existing file or folder is never replaced. `folder` is created when missing,
/// but never its parent. Any failure or cancel removes the temp file and a folder this call created.
///
/// [`ExportError::SourcePath`] when `names` has no name to give.
pub fn publish_new_file(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    if !content.is_complete() {
        return Err(ExportError::BadContent);
    }
    if names(1).is_none() {
        return Err(ExportError::SourcePath);
    }
    cancel.check()?;
    let mut created = !file_system.directory_exists(folder);
    create_output_folder(file_system, folder)?;
    let result = publish_in(file_system, folder, names, content, cancel, Some(&mut created));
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

/// A temp file older than this was left behind by a run that ended without removing it.
const STALE_TEMP: Duration = Duration::from_secs(24 * 60 * 60);

/// The nanoseconds since 1970 in a name exactly as [`temp_name`] makes it; `None` for any other name.
fn temp_nanos(name: &str) -> Option<u128> {
    let number = |text: &str| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let mut parts = name.strip_prefix(".export-")?.strip_suffix(".tmp")?.split('-');
    let (process, nanos, next) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || !number(process) || !number(nanos) || !number(next) {
        return None;
    }
    nanos.parse().ok()
}

/// Removes the temp files that a crash left in `folder`: only names of our own shape, whose name and last write are both
/// older than [`STALE_TEMP`]. One that is still open for writing cannot be deleted. Best effort: nothing is reported.
fn sweep_stale_temps(file_system: &dyn FileSystem, folder: &Path) {
    let Some(cutoff) = SystemTime::now().checked_sub(STALE_TEMP) else {
        return;
    };
    let (Ok(since_epoch), Some(written_before)) =
        (cutoff.duration_since(UNIX_EPOCH), DateTimeUtc::from_system_time(cutoff))
    else {
        return;
    };
    let Ok(files) = file_system.enumerate_files(folder, ".export-*.tmp") else {
        return;
    };
    for file in files {
        let made = file.file_name().and_then(|name| name.to_str()).and_then(temp_nanos);
        if made.is_some_and(|made| made < since_epoch.as_nanos())
            && file_system
                .get_file_stat(&file)
                .is_some_and(|stat| stat.last_write_utc.ticks() < written_before.ticks())
        {
            let _ = file_system.delete(&file);
        }
    }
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
    content: &dyn ExportContent,
    cancel: &CancelToken,
    created: Option<&mut bool>,
) -> Result<PathBuf, ExportError> {
    sweep_stale_temps(file_system, folder);
    // A folder that is never made is one the user chose: a JPEG there need not be of the same photo.
    let chosen = created.is_none();
    let temp = folder.join(temp_name());
    // Not ours if it is already there: fail without touching it.
    if file_system.file_exists(&temp) {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists).into());
    }
    let result = open_temp(file_system, folder, &temp, created)
        .map_err(ExportError::from)
        .and_then(|stream| write_temp(file_system, stream, &temp, content, cancel))
        .and_then(|()| rename_to_free_name(file_system, folder, names, &temp, chosen, cancel));
    if result.is_err() {
        // Best effort: the original error is the one to report.
        let _ = file_system.delete(&temp);
    }
    result
}

/// Opens the temp file. `created` is `None` for a folder that is never made. Another export or merge that created the folder and then failed removes it while it is still
/// empty, possibly right before this open: make it again, once. `created` then records that this call owns it.
fn open_temp(
    file_system: &dyn FileSystem,
    folder: &Path,
    temp: &Path,
    created: Option<&mut bool>,
) -> io::Result<Box<dyn AppendStream>> {
    match (file_system.open_append(temp, true), created) {
        (Err(error), Some(created)) if error.kind() == io::ErrorKind::NotFound => {
            create_output_folder(file_system, folder)?;
            *created = true;
            file_system.open_append(temp, true)
        }
        (opened, _) => opened,
    }
}

/// Writes, flushes to disk and reads back the temp file.
fn write_temp(
    file_system: &dyn FileSystem,
    mut stream: Box<dyn AppendStream>,
    temp: &Path,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    write_content(&mut stream, content, cancel)?;
    stream.flush()?;
    if let Some(file) = stream.as_file_mut() {
        file.sync_all()?;
    }
    drop(stream);
    verify_content(file_system.open_read_shared(temp, WRITE_BLOCK)?, content, cancel)
}

fn write_content(out: &mut dyn Write, content: &dyn ExportContent, cancel: &CancelToken) -> Result<(), ExportError> {
    let mut writer = BlockWriter {
        out,
        cancel,
        block: Vec::with_capacity(WRITE_BLOCK),
        canceled: false,
        failure: None,
    };
    let written = content.write_to(&mut writer).and_then(|()| writer.write_block());
    if writer.canceled {
        return Err(ExportError::Canceled);
    }
    if let Err(error) = written {
        cancel.check()?;
        // The error of the file, when there is one, however the content passed it on.
        return Err(writer.failure.unwrap_or(error).into());
    }
    Ok(())
}

/// Lets the content write itself again and compares that with `file`, which must end where the content does.
fn verify_content(
    file: Box<dyn ReadSeek>,
    content: &dyn ExportContent,
    cancel: &CancelToken,
) -> Result<(), ExportError> {
    let mut reader = CompareWriter {
        file,
        cancel,
        block: vec![0; WRITE_BLOCK],
        compared: 0,
        canceled: false,
        differs: false,
        failure: None,
    };
    let compared = content.write_to(&mut reader);
    if reader.canceled {
        return Err(ExportError::Canceled);
    }
    if reader.differs {
        return Err(ExportError::Verify);
    }
    if let Some(error) = reader.failure.take() {
        return Err(error.into());
    }
    if let Err(error) = compared {
        cancel.check()?;
        return Err(error.into());
    }
    if reader.compared != content.byte_len() {
        return Err(ExportError::Verify);
    }
    match reader.file.read_exact(&mut [0]) {
        Ok(()) => Err(ExportError::Verify),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// What a content gets when its writer stops it; the writer's flags say why. Never `Interrupted`, which `write_all`
/// retries for ever.
fn stopped() -> io::Error {
    io::Error::other("The export stopped.")
}

/// Collects what a content writes into blocks of [`WRITE_BLOCK`] bytes.
struct BlockWriter<'a> {
    out: &'a mut dyn Write,
    cancel: &'a CancelToken,
    block: Vec<u8>,
    canceled: bool,
    failure: Option<io::Error>,
}

impl BlockWriter<'_> {
    fn write_block(&mut self) -> io::Result<()> {
        self.canceled |= self.cancel.is_canceled();
        if self.canceled || self.failure.is_some() {
            return Err(stopped());
        }
        if let Err(error) = self.out.write_all(&self.block) {
            self.failure = Some(error);
            return Err(stopped());
        }
        self.block.clear();
        Ok(())
    }
}

impl Write for BlockWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.block.len() == WRITE_BLOCK {
            self.write_block()?;
        }
        let taken = data.len().min(WRITE_BLOCK - self.block.len());
        self.block.extend_from_slice(&data[..taken]);
        Ok(taken)
    }

    /// Nothing to do: the last block is written, and the file flushed, after the content is done.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Compares what a content writes with the bytes of `file`, a block at a time.
struct CompareWriter<'a> {
    file: Box<dyn ReadSeek>,
    cancel: &'a CancelToken,
    block: Vec<u8>,
    compared: u64,
    canceled: bool,
    differs: bool,
    failure: Option<io::Error>,
}

impl Write for CompareWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.canceled |= self.cancel.is_canceled();
        if self.canceled || self.differs || self.failure.is_some() {
            return Err(stopped());
        }
        let length = data.len().min(self.block.len());
        match self.file.read_exact(&mut self.block[..length]) {
            Ok(()) if self.block[..length] == data[..length] => {
                self.compared = self.compared.saturating_add(u64::try_from(length).unwrap_or(u64::MAX));
                return Ok(length);
            }
            Ok(()) => self.differs = true,
            // The file is shorter than the content.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => self.differs = true,
            Err(error) => self.failure = Some(error),
        }
        Err(stopped())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Renames the temp file to the first free name. [`FileSystem::move_file`] never overwrites, so a name taken
/// between the check and the rename moves on to the next one. A name whose base name belongs to a RAW or a sidecar in
/// the folder ([`stem_is_claimed`]) is taken too; in a `chosen` folder so is the name of a RAW or DNG beside a JPEG
/// ([`jpeg_claims_stem`]). The `Export` folder keeps the JPEG and the DNG of a photo together.
fn rename_to_free_name(
    file_system: &dyn FileSystem,
    folder: &Path,
    names: &dyn Fn(u32) -> Option<String>,
    temp: &Path,
    chosen: bool,
    cancel: &CancelToken,
) -> Result<PathBuf, ExportError> {
    for attempt in 1..=MAX_EXPORT_ATTEMPTS {
        cancel.check()?;
        let name = names(attempt).ok_or(ExportError::SourcePath)?;
        let target = folder.join(name);
        if file_system.file_exists(&target)
            || file_system.directory_exists(&target)
            || stem_is_claimed(file_system, &target)?
            || (chosen && jpeg_claims_stem(file_system, &target)?)
        {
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

/// Errors of the file itself cannot be injected through the file system fakes: they are given to the two halves here.
#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom};

    use super::*;

    struct FullTarget;

    impl Write for FullTarget {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("target failure"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct UnreadableFile;

    impl Read for UnreadableFile {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("read failure"))
        }
    }

    impl Seek for UnreadableFile {
        fn seek(&mut self, _: SeekFrom) -> io::Result<u64> {
            Ok(0)
        }
    }

    #[test]
    fn a_failed_write_of_the_file_is_reported_with_its_own_error() {
        // Longer than a block: the content sees the failure. Shorter: only the last block does.
        for length in [WRITE_BLOCK * 2 + 1, 16] {
            let result = write_content(&mut FullTarget, &vec![0u8; length], &CancelToken::new());

            assert!(
                matches!(&result, Err(ExportError::Io(error)) if error.to_string() == "target failure"),
                "{length}: {result:?}"
            );
        }
    }

    #[test]
    fn a_failed_read_of_the_file_is_reported_with_its_own_error() {
        let result = verify_content(Box::new(UnreadableFile), &vec![0u8; 16], &CancelToken::new());

        assert!(
            matches!(&result, Err(ExportError::Io(error)) if error.to_string() == "read failure"),
            "{result:?}"
        );
    }
}
