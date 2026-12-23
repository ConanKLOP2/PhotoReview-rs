//! Rust-only export destination names (docs/LIGHTROOM-PLAN.md, E6). Pure: no I/O.
//!
//! An export goes to `Export` beside the photo as `<stem>.jpg`, then `<stem> (2).jpg`, `<stem> (3).jpg` and so on.
//! Never overwriting is the job of the publish step, which tries these names in order.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// Name of the folder, beside the photo, that receives exports.
pub const EXPORT_FOLDER: &str = "Export";

/// How many names are tried before an export gives up.
pub const MAX_EXPORT_ATTEMPTS: u32 = 10_000;

/// NTFS limit of one path segment, in UTF-16 units.
const MAX_NAME_UTF16: usize = 255;

/// `<folder of source>\Export`; `None` when `source` names no file or has no folder.
#[must_use]
pub fn export_folder(source: &Path) -> Option<PathBuf> {
    source.file_name()?;
    let parent = source.parent().filter(|parent| !parent.as_os_str().is_empty())?;
    Some(parent.join(EXPORT_FOLDER))
}

/// The file name of attempt `attempt` (1 = `<stem>.jpg`, n >= 2 = `<stem> (n).jpg`). The stem is cut, on a character
/// boundary, so that the whole name fits a path segment. `None` for attempt 0 or a source without a Unicode stem.
#[must_use]
pub fn export_file_name(source: &Path, attempt: u32) -> Option<String> {
    let suffix = match attempt {
        0 => return None,
        1 => ".jpg".to_owned(),
        n => format!(" ({n}).jpg"),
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
