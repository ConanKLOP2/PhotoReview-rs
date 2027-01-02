//! Rust-only (no C# counterpart): the folders shown last, `recent-folders.json`, shared by every window (see
//! [`json_store`](super::json_store) for the sharing and damage rules). Folder paths only.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::json_store::{JsonStore, StoreError};
use crate::abstractions::FileSystem;
use crate::text::eq_ignore_case;

/// The folders kept.
pub const MAX_RECENT_FOLDERS: usize = 10;
const VERSION: u64 = 1;
/// The list is read on the UI thread at start: it does not wait long for another window.
const LOCK_WAIT: Duration = Duration::from_millis(250);

#[derive(Default, Serialize, Deserialize)]
struct Document {
    #[serde(default)]
    folders: Vec<String>,
}

/// Puts `folder` first; another spelling of it (case) is dropped, and the list is cut to [`MAX_RECENT_FOLDERS`].
pub fn push_recent(folders: &mut Vec<String>, folder: &str) {
    remove_recent(folders, folder);
    folders.insert(0, folder.to_owned());
    folders.truncate(MAX_RECENT_FOLDERS);
}

pub fn remove_recent(folders: &mut Vec<String>, folder: &str) {
    folders.retain(|other| !eq_ignore_case(other, folder));
}

#[derive(Debug)]
pub struct RecentFoldersStore(JsonStore);

impl RecentFoldersStore {
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self(JsonStore::new(file_system, path, VERSION).with_lock_wait(LOCK_WAIT))
    }

    /// The newest first; empty without a file.
    pub fn load(&self) -> Result<Vec<String>, StoreError> {
        if !self.0.exists() {
            return Ok(Vec::new());
        }
        let mut folders = self.0.read_typed::<Document>()?.unwrap_or_default().folders;
        folders.truncate(MAX_RECENT_FOLDERS);
        Ok(folders)
    }

    pub fn push(&self, folder: &str) -> Result<(), StoreError> {
        self.0.update_typed(|document: &mut Document| {
            push_recent(&mut document.folders, folder);
            true
        })
    }

    pub fn remove(&self, folder: &str) -> Result<(), StoreError> {
        self.0.update_typed(|document: &mut Document| {
            remove_recent(&mut document.folders, folder);
            true
        })
    }

    pub fn clear(&self) -> Result<(), StoreError> {
        self.0.update_typed(|document: &mut Document| {
            document.folders.clear();
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_is_first_once_and_the_list_is_cut() {
        let mut folders = Vec::new();
        for number in 0..12 {
            push_recent(&mut folders, &format!("C:\\f{number}"));
        }
        assert_eq!(folders.len(), MAX_RECENT_FOLDERS);
        assert_eq!(folders[0], "C:\\f11");
        push_recent(&mut folders, "c:\\F5");
        assert_eq!(folders[0], "c:\\F5");
        assert_eq!(folders.iter().filter(|f| eq_ignore_case(f, "C:\\f5")).count(), 1);
    }
}
