//! Rust-only, no C# counterpart: whether a path a client names may be touched. The text of the path is checked before
//! any disk access; then the path and the listed folder are both resolved, so a junction or a symbolic link does not
//! lead outside.

use std::fmt;
use std::path::{Path, PathBuf};

use pr_core::abstractions::FileSystem;
use pr_core::catalog::types::is_supported_with;
use pr_core::text::eq_ignore_case;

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
            Self::BadPath => "The path must be a plain absolute path on a drive, such as D:\\Photos.",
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

    /// Whether the text of `path` lies in a listed folder. No disk access: for filtering lists, not for opening.
    pub fn contains(&self, path: &str) -> bool {
        self.listed(path).is_ok()
    }

    /// # Errors
    /// See [`GuardError`].
    pub fn folder(&self, path: &str) -> Result<GuardedPath, GuardError> {
        let (path, listed) = self.listed(path)?;
        self.resolve_inside(&path, &listed)?;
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
        let (path, listed) = self.listed(path)?;
        self.resolve_inside(&path, &listed)?;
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

    fn resolve_inside(&self, path: &str, listed: &[&str]) -> Result<(), GuardError> {
        let real = self
            .file_system
            .resolve_real_path(Path::new(path))
            .map_err(|_| GuardError::NotFound)?;
        let real = real.to_string_lossy();
        let inside = listed.iter().any(|folder| {
            self.file_system
                .resolve_real_path(Path::new(folder))
                .is_ok_and(|folder| within(&real, &folder.to_string_lossy()))
        });
        if inside {
            Ok(())
        } else {
            Err(GuardError::OutsideFolders)
        }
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

/// Whether `path` is `folder` or below it, comparing whole names ignoring case.
fn within(path: &str, folder: &str) -> bool {
    fn names(path: &str) -> impl Iterator<Item = &str> {
        path.split(['\\', '/']).filter(|name| !name.is_empty())
    }
    let mut own = names(path);
    names(folder).next().is_some()
        && names(folder).all(|name| own.next().is_some_and(|part| eq_ignore_case(part, name)))
}
