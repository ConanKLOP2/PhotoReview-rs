//! Rust-only destination names of exports (docs/LIGHTROOM-PLAN.md, E6) and merged pictures. Pure: no I/O.
//!
//! An export goes to `Export` beside the photo as `<stem>.jpg`, then `<stem> (2).jpg`, `<stem> (3).jpg` and so on, with
//! the extension of its format. A stored version of the edits is exported there as `<stem> v2.jpg` (the number is its
//! id), numbered the same way.
//! A merged picture goes to `Merged` beside its reference photo as `<stem>-blend.jpg`, `<stem>-pano.jpg` or
//! `<stem>-hdr.dng`, numbered the same way.
//! Never overwriting is the job of the publish step, which tries these names in order.
//!
//! A file name pattern ([`pattern_stem`]) replaces the stem; a chosen folder replaces `Export`. The numbering stays.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::file_actions::rename::RenameNamePolicy;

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
    let stem = source.file_stem().and_then(OsStr::to_str)?;
    numbered_stem(stem, tag, extension, attempt)
}

/// [`export_file_name`] for a stem that is already chosen ([`pattern_stem`]); `version` as in
/// [`export_version_file_name`].
#[must_use]
pub fn export_stem_file_name(stem: &str, version: Option<u64>, extension: &str, attempt: u32) -> Option<String> {
    let tag = version.map(|version| format!(" v{version}")).unwrap_or_default();
    numbered_stem(stem, &tag, extension, attempt)
}

fn numbered_stem(stem: &str, tag: &str, extension: &str, attempt: u32) -> Option<String> {
    let suffix = match attempt {
        0 => return None,
        1 => format!("{tag}.{extension}"),
        n => format!("{tag} ({n}).{extension}"),
    };
    let mut stem = stem.to_owned();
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

/// The tokens of a file name pattern: the photo's name, the number of the photo in this export and the day it was taken.
pub const NAME_TOKEN: &str = "{name}";
pub const SEQUENCE_TOKEN: &str = "{n}";
pub const DATE_TOKEN: &str = "{date}";

/// What `{date}` gives for a photo whose file has no capture date.
pub const NO_DATE: &str = "no-date";

/// The most characters of a file name pattern.
pub const MAX_PATTERN: usize = 200;

/// Whether `pattern` can name files: not blank, at most [`MAX_PATTERN`] characters, only the tokens above in braces, no
/// character a Windows file name cannot hold, and something left that is not a dot or a space.
#[must_use]
pub fn is_name_pattern(pattern: &str) -> bool {
    let literal = [NAME_TOKEN, SEQUENCE_TOKEN, DATE_TOKEN]
        .iter()
        .fold(pattern.to_owned(), |rest, token| rest.replace(token, "x"));
    pattern.chars().count() <= MAX_PATTERN
        && !literal
            .chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '{' | '}'))
        && literal.chars().any(|c| c != '.' && c != ' ')
}

/// `pattern` with `{n}` written as `number`, at least three digits long.
#[must_use]
pub fn with_sequence(pattern: &str, number: usize) -> String {
    pattern.replace(SEQUENCE_TOKEN, &format!("{number:03}"))
}

/// The stem `pattern` gives the export of `source`, number `number` of its run, taken on `date` (`YYYY-MM-DD`). The
/// pattern is the one the user typed: its length is limited before `{n}` is written, however long the number. Dots and
/// spaces at the end are dropped and a device name gets a `_` before it. `None` when `pattern` is not one
/// ([`is_name_pattern`]), when it asks for a name the source does not have, or when nothing is left.
#[must_use]
pub fn pattern_stem(source: &Path, pattern: &str, number: usize, date: Option<&str>) -> Option<String> {
    if !is_name_pattern(pattern) {
        return None;
    }
    let mut stem = with_sequence(pattern, number).replace(DATE_TOKEN, date.unwrap_or(NO_DATE));
    // Last, so that braces in the photo's own name stay as they are.
    if stem.contains(NAME_TOKEN) {
        stem = stem.replace(NAME_TOKEN, source.file_stem().and_then(OsStr::to_str)?);
    }
    let stem = stem.trim_end_matches(['.', ' ']);
    if stem.is_empty() {
        return None;
    }
    Some(if RenameNamePolicy::is_reserved_device_name(stem) {
        format!("_{stem}")
    } else {
        stem.to_owned()
    })
}
