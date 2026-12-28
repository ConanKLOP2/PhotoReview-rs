//! Rust-only destination names of exports (docs/LIGHTROOM-PLAN.md, E6) and merged pictures. Pure: no I/O.
//!
//! An export goes to `Export` beside the photo as `<stem>.jpg`, then `<stem> (2).jpg`, `<stem> (3).jpg` and so on, with
//! the extension of its format. A stored version of the edits is exported there as `<stem> v2.jpg` (the number is its
//! id), numbered the same way.
//! A merged picture goes to `Merged` beside its reference photo as `<stem>-blend.jpg`, `<stem>-pano.jpg` or
//! `<stem>-hdr.dng`, numbered the same way.
//! Never overwriting is the job of the publish step, which tries these names in order.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Name of the folder, beside the photo, that receives exports.
pub const EXPORT_FOLDER: &str = "Export";

/// Name of the folder, beside the reference photo, that receives merged pictures.
pub const MERGED_FOLDER: &str = "Merged";

/// How a picture was merged from several photos; it names the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeKind {
    /// Exposure fusion of bracketed shots.
    Blend,
    Panorama,
    /// Merge of a RAW bracket to a linear DNG.
    Hdr,
}

/// How many names are tried before an export or a merge gives up.
pub const MAX_EXPORT_ATTEMPTS: u32 = 10_000;

/// NTFS limit of one path segment, in UTF-16 units.
const MAX_NAME_UTF16: usize = 255;

/// `<folder of source>\Export`; `None` when `source` names no file or has no folder.
#[must_use]
pub fn export_folder(source: &Path) -> Option<PathBuf> {
    folder_beside(source, EXPORT_FOLDER)
}

/// `<folder of reference>\Merged`; `None` when `reference` names no file or has no folder.
#[must_use]
pub fn merged_folder(reference: &Path) -> Option<PathBuf> {
    folder_beside(reference, MERGED_FOLDER)
}

fn folder_beside(photo: &Path, name: &str) -> Option<PathBuf> {
    photo.file_name()?;
    let parent = photo.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    Some(parent.join(name))
}

/// The file name of attempt `attempt` (1 = `<stem>.<extension>`, n >= 2 = `<stem> (n).<extension>`); `extension` has
/// no dot and is ASCII. The stem is cut, on a character boundary, so that the whole name fits a path segment. `None` for
/// attempt 0 or a source without a Unicode stem.
#[must_use]
pub fn export_file_name(source: &Path, extension: &str, attempt: u32) -> Option<String> {
    numbered_name(source, "", extension, attempt)
}

/// As [`export_file_name`], for the stored version `version` of the edits: `<stem> v2.jpg`, then `<stem> v2 (n).jpg`.
#[must_use]
pub fn export_version_file_name(source: &Path, version: u64, extension: &str, attempt: u32) -> Option<String> {
    numbered_name(source, &format!(" v{version}"), extension, attempt)
}

/// As [`export_file_name`], for the picture merged with `source` as its reference photo: `<stem>-blend.jpg`, then
/// `<stem>-blend (n).jpg` (`-pano` for a panorama, `-hdr` and `.dng` for an HDR merge).
#[must_use]
pub fn merged_file_name(source: &Path, kind: MergeKind, attempt: u32) -> Option<String> {
    let (tag, extension) = match kind {
        MergeKind::Blend => ("-blend", "jpg"),
        MergeKind::Panorama => ("-pano", "jpg"),
        MergeKind::Hdr => ("-hdr", "dng"),
    };
    numbered_name(source, tag, extension, attempt)
}

fn numbered_name(source: &Path, tag: &str, extension: &str, attempt: u32) -> Option<String> {
    let suffix = match attempt {
        0 => return None,
        1 => format!("{tag}.{extension}"),
        n => format!("{tag} ({n}).{extension}"),
    };
    let mut stem = source.file_stem().and_then(OsStr::to_str)?.to_owned();
    // The suffix is ASCII: its byte length is its UTF-16 length.
    let room = MAX_NAME_UTF16.saturating_sub(suffix.len());
    let mut units = stem.encode_utf16().count();
    while units > room {
        let removed = stem.pop()?;
        units = units.saturating_sub(removed.len_utf16());
    }
    stem.push_str(&suffix);
    Some(stem)
}
