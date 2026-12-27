//! Rust-only, no C# counterpart: whether a path a client names may be touched. The text of the path is checked before
//! any disk access; then the path and the listed folder are both resolved, so a junction or a symbolic link does not
//! lead outside.

use std::collections::HashMap;
use std::fmt;
use std::path::{Path, PathBuf};

use pr_core::abstractions::FileSystem;
use pr_core::catalog::types::is_supported_with;
use pr_core::text::untrusted::has_hidden_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use crate::tools::Refusal;

/// The longest path taken, in characters.
pub const MAX_PATH_CHARS: usize = 1024;

/// A path inside a listed folder, with backslashes and without a trailing one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardedPath(PathBuf);

impl GuardedPath {
    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

/// Why a path is refused. The messages never repeat it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardError {
    BadPath,
    OutsideFolders,
    NotFound,
    NotAPhoto,
}

impl GuardError {
    pub fn code(self) -> &'static str {
        match self {
            Self::BadPath => "bad_path",
            Self::OutsideFolders => "outside_folders",
            Self::NotFound => "not_found",
            Self::NotAPhoto => "not_a_photo",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::BadPath => {
                "The path must be a plain absolute path on a drive, such as D:\\Photos, without hidden characters, short \
(8.3) names or links below a listed folder."
            }
            Self::OutsideFolders => "The path is not inside a folder the user listed for assistant access.",
            Self::NotFound => "There is nothing to open at this path.",
            Self::NotAPhoto => "The file is not a supported photo.",
        }
    }
}

impl From<GuardError> for Refusal {
    fn from(error: GuardError) -> Self {
        Self::new(error.code(), error.message())
    }
}

pub struct Guard<'a> {
    file_system: &'a dyn FileSystem,
    folders: &'a [String],
}

impl fmt::Debug for Guard<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Guard").finish_non_exhaustive()
    }
}

impl<'a> Guard<'a> {
    pub fn new(file_system: &'a dyn FileSystem, folders: &'a [String]) -> Self {
        Self { file_system, folders }
    }

    /// Whether the text of `path` lies in a listed folder. No disk access.
    pub fn contains(&self, path: &str) -> bool {
        self.listed(path).is_ok()
    }

    /// # Errors
    /// See [`GuardError`].
    pub fn folder(&self, path: &str) -> Result<GuardedPath, GuardError> {
        let (path, listed) = self.openable(path)?;
        self.spelled_once(&path, &listed)?;
        if !self.file_system.directory_exists(Path::new(&path)) {
            return Err(GuardError::NotFound);
        }
        Ok(GuardedPath(PathBuf::from(path)))
    }

    /// # Errors
    /// See [`GuardError`].
    pub fn photo(&self, path: &str) -> Result<GuardedPath, GuardError> {
        let photo = self.member(path)?;
        if !self.file_system.file_exists(photo.as_path()) {
            return Err(GuardError::NotFound);
        }
        Ok(photo)
    }

    /// [`photo`](Self::photo) for a file that may be gone, as a member of a collection may be.
    ///
    /// # Errors
    /// See [`GuardError`].
    pub fn member(&self, path: &str) -> Result<GuardedPath, GuardError> {
        let (path, listed) = self.openable(path)?;
        self.spelled_once(&path, &listed)?;
        if !is_supported_with(&path, true, true) {
            return Err(GuardError::NotAPhoto);
        }
        Ok(GuardedPath(PathBuf::from(path)))
    }

    /// Whether a file read along with a photo, such as its sidecar, stays in the listed folders after its links are
    /// followed. It need not exist.
    pub fn leads_inside(&self, path: &str) -> bool {
        self.listed(path)
            .and_then(|(path, listed)| self.resolve_inside(&path, &listed))
            .is_ok()
    }

    /// [`listed`](Self::listed) for a path that a reply may repeat: one with hidden text could not be given back as
    /// it is.
    fn openable(&self, path: &str) -> Result<(String, Vec<&'a str>), GuardError> {
        if has_hidden_text(path) {
            return Err(GuardError::BadPath);
        }
        self.listed(path)
    }

    /// The normalized path and the listed folders its text lies in.
    fn listed(&self, path: &str) -> Result<(String, Vec<&'a str>), GuardError> {
        let path = normalize(path).ok_or(GuardError::BadPath)?;
        let folders: &'a [String] = self.folders;
        let listed: Vec<&str> = folders
            .iter()
            .map(String::as_str)
            .filter(|folder| within(&path, folder))
            .collect();
        if listed.is_empty() {
            return Err(GuardError::OutsideFolders);
        }
        Ok((path, listed))
    }

    /// Refuses a second spelling of a file: an 8.3 short name, or a link below a listed folder. Saved edits,
    /// collection members and sidecar names go by the spelling the app browses. A listed folder may be a link itself.
    fn spelled_once(&self, path: &str, listed: &[&str]) -> Result<(), GuardError> {
        if self.resolve_inside(path, listed)? {
            Ok(())
        } else {
            Err(GuardError::BadPath)
        }
    }

    /// Fails when the links of `path` lead outside the listed folders. `true` when below one of them it goes by the
    /// names it was given with.
    fn resolve_inside(&self, path: &str, listed: &[&str]) -> Result<bool, GuardError> {
        let real = self
            .file_system
            .resolve_real_path(Path::new(path))
            .map_err(|_| GuardError::NotFound)?;
        let real = real.to_string_lossy();
        let mut inside = false;
        for folder in listed {
            let Ok(real_folder) = self.file_system.resolve_real_path(Path::new(folder)) else {
                continue;
            };
            let real_folder = real_folder.to_string_lossy();
            if within(&real, &real_folder) {
                if same_below(path, folder, &real, &real_folder) {
                    return Ok(true);
                }
                inside = true;
            }
        }
        if inside {
            Ok(false)
        } else {
            Err(GuardError::OutsideFolders)
        }
    }
}

/// Which collection members exist for a client: in a listed folder by their text, and in a folder whose links do not
/// lead outside. Each folder is resolved once. A file that is a link itself shows only its name in the listed folder.
#[derive(Debug)]
pub struct Members<'g, 'a> {
    guard: &'g Guard<'a>,
    folders: HashMap<String, bool>,
}

impl<'g, 'a> Members<'g, 'a> {
    pub fn new(guard: &'g Guard<'a>) -> Self {
        Self {
            guard,
            folders: HashMap::new(),
        }
    }

    pub fn shows(&mut self, member: &str) -> bool {
        if !self.guard.contains(member) {
            return false;
        }
        let Some(folder) = Path::new(member).parent().and_then(Path::to_str) else {
            return false;
        };
        let guard = self.guard;
        *self
            .folders
            .entry(ignore_case_key(folder))
            .or_insert_with(|| guard.leads_inside(folder))
    }
}

/// `path` as `X:\name\name`; `None` for anything that is not plainly that.
fn normalize(path: &str) -> Option<String> {
    if path.chars().count() > MAX_PATH_CHARS || path.chars().any(char::is_control) {
        return None;
    }
    let path = path.replace('/', "\\");
    // Also refuses every `\\` prefix (network and device paths) and relative paths.
    let [drive, b':', b'\\', ..] = path.as_bytes() else {
        return None;
    };
    if !drive.is_ascii_alphabetic() {
        return None;
    }
    // The three bytes matched above are ASCII.
    let (root, rest) = path.split_at_checked(3)?;
    let rest = rest.trim_end_matches('\\');
    if !rest.is_empty() && rest.split('\\').any(is_bad_name) {
        return None;
    }
    Some(format!("{root}{rest}"))
}

/// Windows drops trailing dots and spaces (so `.` and `..` are covered too), reads a colon as a stream and opens a
/// device for some names, whatever the folder.
fn is_bad_name(name: &str) -> bool {
    name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains([':', '<', '>', '"', '|', '?', '*'])
        || is_device(name)
}

fn is_device(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let stem = stem.to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") {
        return true;
    }
    stem.strip_prefix("COM")
        .or_else(|| stem.strip_prefix("LPT"))
        .is_some_and(|number| {
            let mut digits = number.chars();
            matches!(digits.next(), Some('0'..='9' | '¹' | '²' | '³')) && digits.next().is_none()
        })
}

fn names(path: &str) -> impl Iterator<Item = &str> {
    path.split(['\\', '/']).filter(|name| !name.is_empty())
}

/// Whether `typed` below `folder` and `real` below `real_folder` are the same names, ignoring case.
fn same_below(typed: &str, folder: &str, real: &str, real_folder: &str) -> bool {
    let mut typed = names(typed).skip(names(folder).count());
    let mut real = names(real).skip(names(real_folder).count());
    loop {
        match (typed.next(), real.next()) {
            (None, None) => return true,
            (Some(typed), Some(real)) if eq_ignore_case(typed, real) => {}
            _ => return false,
        }
    }
}

/// Whether `path` is `folder` or below it, comparing whole names ignoring case.
fn within(path: &str, folder: &str) -> bool {
    let mut own = names(path);
    names(folder).next().is_some()
        && names(folder).all(|name| own.next().is_some_and(|part| eq_ignore_case(part, name)))
}

#[cfg(test)]
mod tests {
    use super::same_below;

    #[test]
    fn only_the_names_below_the_folder_have_to_match() {
        let real = r"D:\Photos\Holiday 2024\scan.tif";
        for alias in [
            r"D:\Photos\HOLIDA~1\scan.tif",
            r"D:\Photos\Holiday 2024\SCAN~1.TIF",
            r"D:\Photos\Link\scan.tif",
            r"D:\Photos\scan.tif",
        ] {
            assert!(!same_below(alias, r"D:\Photos", real, r"D:\Photos"), "{alias}");
        }
        assert!(same_below(
            r"D:\PHOTOS\holiday 2024\scan.tif",
            r"D:\Photos",
            real,
            r"D:\Photos"
        ));
        // The listed folder is a short name or a link itself.
        assert!(same_below(
            r"C:\Users\LONGNA~1\Photos\a~b.jpg",
            r"C:\Users\LONGNA~1\Photos",
            r"E:\Store\a~b.jpg",
            r"E:\Store"
        ));
    }
}
