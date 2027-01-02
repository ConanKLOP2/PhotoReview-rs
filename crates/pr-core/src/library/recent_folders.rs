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

    /// The newest first; empty without a file. The changes write over a damaged file and leave a newer one.
    pub fn load(&self) -> Result<Vec<String>, StoreError> {
        if !self.0.exists() {
            return Ok(Vec::new());
        }
        let mut folders = self.0.read_typed::<Document>()?.unwrap_or_default().folders;
        folders.truncate(MAX_RECENT_FOLDERS);
        Ok(folders)
    }

    pub fn push(&self, folder: &str) -> Result<(), StoreError> {
        self.0.update_or_replace_typed(|document: &mut Document| {
            push_recent(&mut document.folders, folder);
            true
        })
    }

    pub fn remove(&self, folder: &str) -> Result<(), StoreError> {
        self.0.update_or_replace_typed(|document: &mut Document| {
            remove_recent(&mut document.folders, folder);
            true
        })
    }

    pub fn clear(&self) -> Result<(), StoreError> {
        self.0.update_or_replace_typed(|document: &mut Document| {
            document.folders.clear();
            true
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::physical::PhysicalFileSystem;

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

    #[test]
    fn a_damaged_file_is_written_over_and_a_newer_one_is_not() {
        let root = std::env::temp_dir().join(format!("pr-recent-folders-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("folder");
        let path = root.join("recent-folders.json");
        let store = RecentFoldersStore::new(Arc::new(PhysicalFileSystem), path.clone());

        std::fs::write(&path, "not json").expect("write");
        store.push("C:\\a").expect("written over");
        assert_eq!(store.load().expect("load"), ["C:\\a"]);

        let newer = r#"{"version":99,"folders":[]}"#;
        std::fs::write(&path, newer).expect("write");
        assert!(matches!(store.push("C:\\b"), Err(StoreError::Newer)));
        assert_eq!(std::fs::read_to_string(&path).expect("read"), newer);
        std::fs::remove_dir_all(&root).expect("clean up");
    }
}
